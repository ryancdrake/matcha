# Encapsulated memories — design

Goal: a project's memory state should be **one portable thing** — exportable,
importable, diffable, and scopable — and the ways agents are *restricted*
should inform how a memory store contains itself.

**Status: capsule export/import implemented** (`matcha capsule`); the scoping
and restriction layers below are design.

## What shipped: the memory capsule

`matcha capsule export` writes one JSON file holding everything matcha knows
about a project:

```json
{
  "format": 1,
  "kind": "matcha-memory-capsule",
  "project": "myproj",
  "exported_at": "2026-12-05T…Z",
  "counts": {"entries": 12, "memories": 4, "findings": 3, "tasks": 2, "skills": 1,
             "agents": 2, "agent_versions": 4, "evaluations": 2, "chunks": 40},
  "entries": […], "memories": […], "findings": […], "tasks": […],
  "skills": […], "skill_versions": […],
  "agents": […], "agent_versions": […], "evaluations": […],
  "chunks": […]
}
```

Properties:

- **Portable** — one JSON file, no db internals; readable by any tool.
- **Reproducible** — rows ordered by id/key; deterministic serialization.
- **Vector-free by design** — embeddings are provider-specific and
  incomparable across machines. `capsule import` leaves vectors NULL; the
  active provider re-embeds on `backfill` (and the sidecar makes provider
  switches cheap). This mirrors the Hindsight import rule: *text migrates,
  vectors do not*.
- **Idempotent** — every entity re-imports on its natural key, so importing
  the same capsule twice adds nothing:

  | entity | natural key | notes |
  |---|---|---|
  | entries | (project, title, content) | |
  | memories | (project, content) | retrieval signals (count, last_retrieved) travel |
  | findings | (project, title, body) | supersede chains rebuilt (below) |
  | tasks | (project, description) | |
  | skills | name (UNIQUE) | existing skills keep their id |
  | skill_versions | log_id (UNIQUE, UUIDv7) | skill_id remapped to the target's id |
  | agents | name (UNIQUE) | existing agents keep their id |
  | agent_versions | log_id (UNIQUE, UUIDv7) | agent_id remapped to the target's id |
  | evaluations | (project, subject, created_at, verdict) | agent_id remapped (below) |
  | chunks | chunk_key (UNIQUE) | |

  Finding supersede chains are the one non-trivial part: the capsule's source
  ids are remapped to the target's ids before `superseded_by` is wired (a
  blind copy would point at whatever row happens to hold that id in the
  target db). Chains are wired in a second pass, so forward-pointing chains
  (f1 → f2 with a higher id) survive; a pointer to a finding outside the
  capsule is left NULL rather than guessed.

  Evaluations use the same remap discipline, and it is load-bearing in a way
  the findings chain is not: `evaluations.agent_id` has **no foreign key**
  (deliberately — an evaluation must outlive the persona it was run with), so
  nothing in the schema would stop a blind copy from pointing a run at an
  unrelated agent that happens to occupy that id. The import remaps through
  the same `agent_id → target id` map the version log uses. An evaluation
  whose agent did not travel keeps `agent_id = NULL` and stays readable
  through its denormalized `agent_name`/`log_id`.
- **NULL-faithful** — optional columns (tags, metadata, evidence,
  finished_at, …) stay NULL across a round-trip; no invented empties.
- **Clean replace** — `--yes` deletes the project's rows first (skills and
  their version logs, agents and their version logs included) for a
  from-scratch re-import. Evaluations are an exception: only the capsule's
  *own* rows are removed, by their natural key, so a replace re-imports the
  persona without erasing runs the project recorded for other subjects.
  Wiping them would make `--yes` destructive of history rather than of state.
- **Scope travels by column, not by name** — agents have a `project` column,
  so the export filter is `WHERE project = ?`. Skills, which have no such
  column, still use the name-prefix heuristic. A central agent (`project IS
  NULL`) is shared and does **not** travel: importing it must not silently
  scope it to a project the source never associated it with.

```sh
matcha capsule export --out myproj.capsule.json   # from the project dir
matcha capsule import myproj.capsule.json         # idempotent upsert
matcha capsule import myproj.capsule.json --yes   # or: replace the project
matcha backfill                                    # embed under the active provider
```


## Scoping: per-project memory environments

Today every row carries a `project` column (inferred from cwd) and the
central db is one file. A "memory environment" is the natural next layer:

- **Per-project capsules** (shipped) move one project's state between
  machines or into/out of a sandbox.
- **A project-scoped view** — `matcha page`, `ctx`, and `session-start` are
  already project-scoped; the missing piece is a *write* scope: an agent
  working in project A should not accidentally write into project B's rows.
  Design: a `MATCHA_PROJECT` env override + a `--project` flag on every
  write command (read commands already scope by cwd). Low risk, high value.
- **Environment export of the whole db** — for "give this agent a fresh
  brain for project X", export a capsule and import into a scratch db
  (`MATCHA_DB=/tmp/x.db`). Already possible; document as the recipe.

## Restriction models (survey)

How should a memory store *contain* an agent? Three open-source models
surveyed; matcha's position at the end.

### AgentFS (tursodatabase/agentfs) — filesystem restriction

Copy-on-write isolation: the agent runs in a sandbox (FUSE + user namespaces
on Linux, NFS + sandbox-exec on macOS) where the host tree is read-only and
writes land in a SQLite-backed delta layer. Everything — files, state, tool
calls — lives in one SQLite file: auditable, snapshotable, shareable.

**What matcha takes from it:** the *single-file, SQLite-backed, auditable*
posture. matcha's central db is already that shape (one turso file, WAL,
plain-tools readable). The capsule is matcha's equivalent of an AgentFS
snapshot: a portable, inspectable unit of agent state. What matcha does
*not* do is enforce the sandbox — that's the harness's job (agentfs run,
containers, namespaces). matcha stays a store, not a jailer.

### Harness permission systems — tool restriction

Claude Code / OpenCode / Codex all gate tool calls (file writes, bash,
network) behind user-approved permissions. The memory layer's analogue:
**write-scope enforcement** — which project's rows may a given session write
to? Design: `MATCHA_PROJECT` + per-command `--project`, with the db recording
the writing project on every row (already does, via `project` column).
Audit: `entries.metadata` can carry `{"session_id": …}` (turn retention
already does).

### Sandboxing the store itself — path restriction

The cheapest containment is the one matcha already has: the db is a file the
OS sandboxes. `MATCHA_DB` points an agent at a scratch db; the agent cannot
see or touch the production db at all. For stronger isolation, run the agent
under agentfs/bwrap/docker with `~/.matcha` read-only except a per-session
db path. matcha's job is to make that trivial (env overrides, deterministic
paths, no hidden state outside `~/.matcha/`).

## Position

matcha is a **store, not a sandbox**:

1. It contains itself the way AgentFS contains an agent — one inspectable
   file, auditable rows, portable snapshots (capsules).
2. It defers enforcement to the harness/OS (permissions, namespaces,
   containers), because a memory layer that tries to jail the agent is a
   memory layer that fails open.
3. It makes restriction cheap: `MATCHA_DB` + `MATCHA_PROJECT` give a
   per-session, per-project scope with zero infrastructure.

## Roadmap

- `MATCHA_PROJECT` write-scope + `--project` on write commands.
- Capsule signing (optional): sha256 of the bundle in a trailer, for
  tamper-evident sharing.