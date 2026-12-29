---
name: matcha
description: Query and build matcha's local memory — cross-project memories, project entries, evidence-bearing findings, code-symbol index. Use when the user asks what's known/stored/remembered about a project, wants to store a decision or lesson, asks to find a code symbol, or mentions matcha, memory, findings, or the code index. Triggers: matcha, recall, remember, findings, what do we know, store this, code symbol, where is.
---

# matcha — local memory for coding agents

matcha is a local, daemon-free memory layer. One central db (`~/.matcha/matcha.db`),
no accounts, no cloud, no LLM synthesis. The binary is `~/.matcha/bin/matcha`
(override with `$MATCHA`). Project is inferred from cwd: the git repo's name
(a linked worktree resolves to its owning repo, so all checkouts share one
identity); a repo with a `.matcha/` dir uses an in-project db instead.

## Code navigation: prefer `where` over grep

When you need to find code, use `matcha where` — not grep. It queries the
index (tree-sitter for functions, types, and methods across 10 languages;
a pure-Rust heading walker for markdown sections) and returns `file:line` for
the definition, merging exact-name matches with a semantic query. Going
straight to the symbol keeps grep's partial matches out of your context; you
read the real code, not a spray of lines.

```bash
matcha where "parse_config"            # exact symbol name
matcha where "how are retries handled"  # semantic query
matcha index --root <project-dir>      # (re)build the index for a project
```

The index is per-project and hash-gated (incremental). `MATCHA_ROOT` pins the
project regardless of cwd. The index guard refuses roots with no git
repository — a stray `matcha index` in your home directory cannot sweep it
into the db.

The index seeds itself: when a session starts in a verified project (a git
repo, or an explicit `MATCHA_ROOT`) whose index is empty, matcha spawns a
background `matcha index` and the first `where` may say "indexing in the
background — retry in a moment". You do not need to run `index` by hand for a
normal project. If you are NOT in a project (no git repo) and want the index,
ask the user which directory to index and pass it explicitly:
`matcha index --root <dir>` — never index a directory the user has not
confirmed. Set `MATCHA_NO_SELFSEED=1` to keep indexing strictly manual.

The index stays fresh on its own: an edit hook reindexes each file you touch,
and turn-end reconciles the whole changed-set (git's changed files, or an
mtime walk when there is no git) — so renames, moves, and external edits are
picked up without you running anything. `matcha index --changed` does that
reconciliation on demand if you ever need it.

## Recall (read)

```bash
matcha recall "query"                 # cross-project memories (semantic)
matcha search "query"                 # project entries (semantic, cwd-scoped)
matcha finding recall "query"         # active, evidence-bearing findings
matcha where "symbol or description"  # code symbols (tree-sitter index)
matcha page                           # deterministic curated page (findings+tasks+entries)
matcha ctx "query"                    # all three stores merged (ambient recall)
```

All recall commands take `--k N` (max results) and `--max-d D` (cosine-distance
ceiling; lower = stricter). `matcha query "<sql>"` is the escape hatch.

## Store (write)

```bash
matcha store --kind decision --title "t" --tags a,b "content"   # project entry
matcha remember --category insight --source "session" "content" # cross-project memory
matcha finding add --title t --body b --evidence '{"file":"src/x.rs","line":42}' "content"
matcha task start "description" --priority 2 --session <id> --agent <name>  # work item
matcha task done <id>       # or: matcha task abandon <id>
```

Kinds: `plan|decision|message|code|reference`. Memory categories:
`correction|insight|user|discovery`. Findings require `--evidence` (JSON) and
carry a status (`active|superseded|verified`) + `superseded_by` chain; recall
excludes superseded rows.

## Agent-status (who is doing what)

```bash
matcha status                          # everything in flight, grouped by agent/session
matcha status --session <id>           # just this session's open work
matcha status --agent explorer         # just one agent's
```

Workers (subagents, harness sessions) bracket work with `task start
--session <id> --agent <name>` / `task done`. The state lives in the db, so
the main model can check open work with `matcha status` instead of trusting
whatever an agent returned in its reply.

Every write command prints the id of the row it created (`stored 42`,
`remembered 7`, `finding 3 stored`, `task 9 started`, `agent 2 stored`,
`skill 5 stored`). Capture it and verify by id lookup — the orchestrator
pattern: a subagent records, the parent confirms the exact row landed:

```bash
matcha query "SELECT id, title FROM entries WHERE id = 42"
```

## Lifecycle

```bash
matcha forget <entries|memories|findings|tasks|skills> --id N  # hard delete
matcha finding supersede --id N --superseded-by M              # durable replace
matcha gc --vacuum [--prune-days N]                             # WAL checkpoint / prune
matcha backfill                                                 # re-embed NULL rows
matcha doctor                                                   # self-check: config, db, binding, hooks
```

Prefer `supersede` over `forget` for findings/skills — it keeps the history.
`forget` is the escape hatch for genuinely wrong rows.

`matcha doctor` also reports **retention health**: how many turns have actually
been captured, and a warning when a db has seen sessions but retained nothing.
Retention is silent by design (a memory layer must never break a turn), so that
warning is the only signal that an adapter stopped delivering text. If it warns,
check the harness plugin, not the binary.

## Skills (the registry)

```bash
matcha skill add --name n --title t --body b --evidence '{"file":"docs/x.md"}'
matcha skill list [--status active] [--k 20]
matcha skill history --id N              # version log (UUIDv7)
matcha skill update --id N --title t --body b --evidence J   # append a version
matcha skill supersede --id N --superseded-by M
matcha skill render --name n --out SKILL.md  # write a harness-ready SKILL.md
```

Skills are versioned (UUIDv7 log) with the same status/supersede discipline as
findings. `matcha mcp` exposes the catalog over MCP so a huge skill set costs
minimal context: the agent lists and loads on demand instead of carrying every
skill in its prompt.

## Agents (personas)

A skill is knowledge loaded *into* context; an agent is a persona materialized
*into* a harness. Different field set, same versioning discipline.

```bash
matcha agent add --name reviewer --title "Diff reviewer" --kind evaluator \
  --body "Review the diff. Do not edit files." --evidence '{"file":"docs/rubric.md"}' \
  [--rubric JSON] [--permissions JSON] [--mode primary|subagent|all] \
  [--model-hint h] [--max-steps N] [--project p]
matcha agent list [--status active] [--kind evaluator] [--global]
matcha agent show --name reviewer
matcha agent render --name reviewer --format opencode|claude|codex|hermes
```

Scope is the nullable `project` column: NULL = central (a shared reviewer), a
value = project-scoped. `--global` is sugar for `project IS NULL`.

`agent render` writes the artifact the harness actually reads. Where it lands
depends on scope — a central agent renders into the home directory, a
project-scoped one into the project:

| format | project-scoped | central |
|---|---|---|
| `opencode` | `.opencode/agents/<name>.md` | `~/.config/opencode/agents/<name>.md` |
| `claude` | `.claude/agents/<name>.md` | `~/.claude/agents/<name>.md` |
| `codex` | `.codex/agents/<name>.toml` | `~/.codex/agents/<name>.toml` |
| `generic` | `~/.config/matcha/agents/<name>.agent.md` | same |
| `hermes` | a fragment to merge into `config.yaml` | same |

`generic` never writes into the cwd: a `.matcha/` directory there makes matcha
resolve an in-project db, so rendering there would change which db the next
command opens.

Permissions are stored as harness-neutral intent and each renderer maps them;
where a harness cannot express something (Codex agent files cannot override the
sandbox) the intent degrades to instructions prose rather than a field that
looks enforced and is not.

`--model-hint` becomes the harness's own model key where it has one — OpenCode
frontmatter carries `model: <hint>`, so a live `opencode run --agent <name>`
uses the model the registry says.

## The evaluation loop

```bash
matcha eval start --name reviewer --subject "diff: src/db.rs"   # records `pending`
matcha eval record --id N --verdict pass|fail|warn [--summary s] [--finding 1,2]
matcha eval list [--agent reviewer] [--verdict fail]
matcha eval show --id N        # run + the rubric it was pinned to + findings
```

matcha **records intent and outcome; it never runs the agent.** `eval start`
writes a `pending` row pinned to an exact agent version and log_id and prints
the harness invocation; the harness runs the agent; `eval record` closes it.

`eval start --name` is the **evaluated** agent; `--agent` is the **runner**.
They are different things, and `--agent` already meant "runner" everywhere else
in matcha, so the evaluated agent does not reuse the flag. `evaluations` stores
both (`agent_name` and `agent`).
The pin is why a verdict stays meaningful: revising the agent afterwards does
not rewrite what the run was measured against. Findings link through their
evidence (`{"eval_id":N}` merged in, never replacing the file/line pointers).
A run closes once — re-measuring means starting a new run.

Deleting an agent (`forget agents`) removes the persona and its version log but
leaves every evaluation intact: a run is a historical record of something that
happened.

## Encapsulation (capsules)

```bash
matcha capsule export --out proj.capsule.json   # one project's whole memory state
matcha capsule import proj.capsule.json         # idempotent upsert (--yes replaces)
```

A capsule is one deterministic JSON file: entries, memories, findings (+
supersede chains), tasks, skills (+ version logs), agents (+ version logs),
evaluations, chunks. Vectors are never included — the import re-embeds under
the active provider. Re-importing the same capsule adds nothing. See
docs/encapsulation.md.

## Embedding providers

The vectorization segment is pluggable (`~/.matcha/config.toml` `[embed]`, or
`MATCHA_EMBED_*` env):

- `bundled` (default): all-MiniLM-L6-v2, 384-dim, in-process, no network.
- `http`: any OpenAI-compatible `/v1/embeddings` endpoint (llama.cpp, Ollama,
  vLLM, OpenAI…), any dim. Set `url`, `model`, optional `dim` (0 = probe),
  `key_env`.
- `none`: no vectors; everything falls back to LIKE.

The db records its vectors' provider/model/dim at init. Switching providers on
an existing db is a hard error until you `matcha re-embed` (vectors from
different models/dims are incomparable).

## Isolation

`MATCHA_DB=/path/to.db` runs against a different db (demos, tests). The hook
contract is stdin JSON `{hook_event_name, session_id, cwd, extra}`; every
failure path exits 0 silently (never-block).

## Concurrency

Several matcha processes may write the same db at once (a session plus its
hooks, say). This works because turso's exclusive per-PROCESS file lock is
turned off at open (`experimental_multiprocess_wal`) and contended opens and
writes both retry with jittered backoff. Both halves are needed: the lock alone
rejects a second process at open, and without jitter the retries collide on the
same schedule.

The multiprocess coordination format is experimental upstream, so
`MATCHA_NO_MULTIPROCESS_WAL=1` restores the old single-writer behaviour. Note
that while multiprocess WAL is on, stock `sqlite3` cannot open the file until
the last matcha process exits.

A corrupt coordination file (`-tshm`) is checked before turso opens, because a
bad one can make turso panic rather than return an error. What matcha does then
depends on whether the write-ahead log still holds uncheckpointed bytes:

- **wal empty** → the file is discarded and rebuilt, with a line on stderr.
- **wal non-empty** → matcha **refuses to open** and says so. Turso truncates
  the wal when it cannot read the coordination file, so "recovering" would
  discard every row committed since the last checkpoint. Measured: a db whose
  main file was 4 KB with 597 KB of wal lost its entire schema that way.

If you hit the refusal, back up the db directory, then remove `<db>-tshm` and
`<db>-wal` together — rows after the last checkpoint will be lost.
