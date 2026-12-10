# matcha agents

An agent is a row in the `agents` table: a name, a body, and enough structure for
a harness to materialize it and for matcha to remember what happened when it ran.

This is distinct from a **skill**, which is content loaded *into* a context. A
skill is text a model reads; an agent is a persona written *out* into a harness's
native artifact. Same store, different direction.

```
skill  → read into context   (matcha skill history --id N)
agent  → rendered into a file (matcha agent render --format opencode)
```

## Persona vs evaluator

`kind` is the one column that changes what a row can express:

- **`persona`** — instructions for a harness to run as. No rubric.
- **`evaluator`** — a persona *plus* a rubric, the thing a verdict is judged
  against. Evaluators are what `eval` records verdicts about.

`--rubric` must be a JSON **object**, not an array — `{"checklist":["..."]}`,
not `[{"id":"R1"}]`. An array is rejected with a usage error rather than stored
and silently mis-rendered.

The renderer reads `kind`, and a rubric is carried in every format — a
persona that happens to carry one keeps it as a `## Rubric` section rather
than having it dropped. What a renderer cannot express degrades to prose
(see the honesty rules below), not to silence.

## The store/render boundary

The db is the source of truth. Harness files are derived and disposable —
regenerate them at any time with `agent render`. Nothing reads back from a
harness directory.

Five formats:

| format | project-scoped | central |
|---|---|---|
| `generic` | `~/.config/matcha/agents/<name>.agent.md` | same |
| `opencode` | `.opencode/agents/<name>.md` | `~/.config/opencode/agents/<name>.md` |
| `claude` | `.claude/agents/<name>.md` | `~/.claude/agents/<name>.md` |
| `codex` | `.codex/agents/<name>.toml` | `~/.codex/agents/<name>.toml` |
| `hermes` | `~/.config/matcha/hermes/<name>.yaml` (fragment) | same |

The target depends on the agent's scope: a central agent renders to the home
directory, a project-scoped one to the project.

`generic` always goes to `~/.config/matcha/agents/`, never the cwd. A
project-scoped `.matcha/` directory makes matcha resolve an in-project db, so
writing one into the cwd would silently change which db the *next* command
opens. `generic` has no harness to install into — it is a portable prompt — so
the user's config dir costs nothing and cannot perturb db resolution.

`hermes` is a fragment to merge into `config.yaml` under
`agent.personalities.<name>` — Hermes has no agents directory to write into.

Two honesty rules govern every renderer:

1. **A harness that cannot express something gets no field that looks like it
   works.** Codex agent files have no `permissions` key, so none is emitted;
   Claude's `tools:` list is exclusive, so matcha's additive allow-list is not
   mapped onto it.
2. **The intent still must not vanish.** What a renderer cannot express
   degrades to prose in the body, so the information survives even when the
   mechanism does not.

Verified end to end, an agent with `mode: primary`, `max_steps: 12` and
`permissions: {allow:[read], deny:[exec]}` renders to OpenCode as real
frontmatter:

```yaml
description: Reviewer
mode: primary
steps: 12
permissions:
  - { action: "exec", resource: "*", effect: deny }
  - { action: "read", resource: "*", effect: allow }
```

The same agent renders to Codex with **no** permissions key — instead the intent
appears as prose inside `developer_instructions`, which is the degradation rule
doing its job.

Render is idempotent per format: re-rendering produces a byte-identical file.

## Permissions are intent, not syntax

`permissions` is stored harness-neutrally as JSON. Each renderer maps it to that
harness's shape, or drops it to prose. Adding a sixth harness must never require
a schema migration — if it does, the storage format has leaked.

## Scope: the `project` column

Scope is a column, not a mechanism.

- `project IS NULL` → **central**. Available everywhere.
- `project = 'foo'` → scoped to project `foo`.

That is the entire design. `agent list --global` is `WHERE project IS NULL`.
Capsule export filters on this column: **central agents deliberately do not
travel** with a project, because they are not the project's to carry.

## The eval loop

The eval commands record what happened. **Nothing in this path runs a model.**

```bash
# 1. Record intent. The run has not happened yet.
matcha eval start --name reviewer --subject src/db.rs

# 2. Run the agent in whatever harness you use. matcha prints the invocation
#    and does not execute it.
matcha agent render --name reviewer --format opencode

# 3. Close the loop with the outcome.
matcha eval record --id 1 --verdict fail --summary "missed the lock retry" --finding 42
```

`eval start` prints the harness invocation the run should carry out. `eval record`
closes it. Between those two, the row is `pending`-shaped: only `subject`,
`verdict` and `created_at` are NOT NULL for a reason — a run can be recorded
before it finishes.

Three deliberate omissions:

- **No computed score.** A verdict is `pass|fail|warn` and a summary. matcha does
  not invent a number to rank agents by.
- **No `--provider`.** matcha does not call a model, so it has no provider to
  name.
- **No subprocess.** No code path in `eval` spawns a harness.

`eval start` takes `--name` for the *evaluated* agent and `--agent` for the
*runner*. They are different things; `--agent` already meant "runner" elsewhere
in matcha, so the evaluated agent did not get to reuse the flag.

## Pinning: why a closed run keeps its rubric

An evaluation pins `agent_version` and `log_id` at `eval start`. Update the agent
to v2 and a run closed at v1 still resolves the v1 rubric — the verdict records
what was judged, not what the agent looks like now.

## Findings link to evaluations

A finding links to an evaluation by merging `{"eval_id":N}` into
`findings.evidence`. No migration, no join table, and the link survives a capsule
round-trip — `evidence` already carries file/line pointers, so this rides the
existing path.

`evaluations.agent_id` has **no foreign key**. `forget agents` deletes the agent
and its version log and leaves evaluations intact: an evaluation is a record of
what happened, and it outlives the agent it was about.

## CLI

```bash
matcha agent add --name N --title T --body B --evidence JSON \
    [--kind persona|evaluator] [--rubric JSON] [--model-hint H] \
    [--mode primary|subagent|all] [--permissions JSON] [--max-steps N] \
    [--project P] [--status active]
matcha agent list [--global]
matcha agent show --name N | --id N
matcha agent history --id N
matcha agent update --id N [--title T] [--body B] [--rubric JSON] ...
matcha agent supersede --id N --superseded-by M [--status verified]
matcha agent render --name N | --id N [--format F] [--out PATH]

matcha eval start --name AGENT --subject S [--subject-ref JSON] [--session ID] [--agent RUNNER] [--project P]
matcha eval record --id N --verdict pass|fail|warn [--summary S] [--finding IDS]
matcha eval list
matcha eval show --id N
```

`agent update` appends a row to `agent_versions`; `agent history` reads that log
back. Every version carries a UUIDv7 `log_id`, so the log is time-sortable.

## MCP

The registry is reachable over MCP alongside the skill catalog: `agent_list`,
`agent_show`, `agent_search`, and a `matcha://agents/<name>` resource per active
agent. See [mcp.md](mcp.md).