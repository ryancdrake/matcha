# matcha schema

One central db — `~/.matcha/matcha.db` (WAL mode) — one init per machine.
Projects are inferred from the cwd; rows live in the db keyed by `name`.

A repo may opt into in-project storage instead: when the git root carries a
`.matcha/` directory (or `MATCHA_PROJECT_DB` is set), matcha uses
`<git-root>/.matcha/memory.db` rather than the central db. That is strictly
opt-in — the db file must exist to be used — and lets a repo share memories,
context and the code index with every clone through git. See
`src/config.rs::project_db_path`.

Schema DDL lives in **git-tracked SQL files** (`schema/schema.sql`,
`schema/wipe.sql`), not inline Rust constants. The Rust layer reads them with
`include_str!` and splits on `;` (comment lines stripped). Schema changes show
up in the diff.

## Tables

### projects
| column | type | notes |
|---|---|---|
| id | TEXT PRIMARY KEY | UUIDv7 surrogate — the key every row references |
| name | TEXT NOT NULL | human label (inferred from cwd) |
| root | TEXT | local checkout path |
| remote | TEXT | origin URL |
| created_at | TEXT NOT NULL | `datetime('now')` |

### project_refs
| column | type | notes |
|---|---|---|
| project_id | TEXT NOT NULL | FK to `projects(id)` |
| kind | TEXT NOT NULL | CHECK: `remote`, `root` |
| value | TEXT NOT NULL | the remote URL or root path |

### entries
| column | type | notes |
|---|---|---|
| id | INTEGER PRIMARY KEY | |
| kind | TEXT NOT NULL | CHECK: `plan`, `decision`, `message`, `code`, `reference` |
| title | TEXT NOT NULL | |
| content | TEXT NOT NULL | |
| tags | TEXT | comma-separated |
| metadata | TEXT | free-form JSON |
| project | TEXT NOT NULL | inferred project name |
| embedding | F8_BLOB(384) | nullable until embedded |
| created_at | TEXT NOT NULL | |
| updated_at | TEXT NOT NULL | |

### memories
| column | type | notes |
|---|---|---|
| id | INTEGER PRIMARY KEY | |
| category | TEXT NOT NULL | CHECK: `correction`, `insight`, `user`, `discovery` |
| content | TEXT NOT NULL | |
| project | TEXT | nullable — may be cross-project |
| source | TEXT | |
| embedding | F8_BLOB(384) | nullable until embedded |
| created_at | TEXT NOT NULL | |
| last_retrieved | TEXT | |
| retrieval_count | INTEGER NOT NULL | default 0 |

### findings
| column | type | notes |
|---|---|---|
| id | INTEGER PRIMARY KEY | |
| title | TEXT NOT NULL | |
| body | TEXT NOT NULL | |
| evidence | TEXT NOT NULL | JSON (`{"file":..., "line":...}`) |
| project | TEXT NOT NULL | |
| status | TEXT NOT NULL | CHECK: `active`, `superseded`, `verified` |
| superseded_by | INTEGER | FK → findings(id), nullable |
| embedding | F8_BLOB(384) | nullable until embedded |
| created_at | TEXT NOT NULL | |
| updated_at | TEXT NOT NULL | |

Recall excludes `status = 'superseded'`. `superseded_by` records the chain of
superseded-by replacements.

### tasks
| column | type | notes |
|---|---|---|
| id | INTEGER PRIMARY KEY | |
| description | TEXT NOT NULL | |
| project | TEXT NOT NULL | |
| status | TEXT NOT NULL | CHECK: `in_progress`, `completed`, `abandoned` |
| tags | TEXT | comma-separated |
| priority | INTEGER NOT NULL | default 0 |
| started_at | TEXT NOT NULL | |
| finished_at | TEXT | |
| session_id | TEXT | agent-status attribution (schema v3): which session opened the row |
| agent | TEXT | agent-status attribution (schema v3): who is working it (e.g. a subagent type) |

`session_id`/`agent` are the read side of `matcha status`: workers bracket
work with `task start --session <id> --agent <name>` / `task done`, and the
main model can see open work from the db instead of an agent's prose. Both
are nullable (rows written before attribution exist).

### chunks
| column | type | notes |
|---|---|---|
| id | INTEGER PRIMARY KEY | |
| chunk_key | TEXT NOT NULL UNIQUE | `path::kind::name` — stable across edits |
| path | TEXT NOT NULL | relative to root |
| kind | TEXT NOT NULL | e.g. `func`, `type`, `class`, `method`, `macro`, `section`, `table`, `view` |
| name | TEXT NOT NULL | e.g. `Widget`, `Widget.hello`, `Details` |
| signature | TEXT | one-line signature, capped 300 bytes |
| doc | TEXT | cleaned comment/docstring, capped 800 bytes |
| start_line | INTEGER NOT NULL | |
| end_line | INTEGER NOT NULL | |
| project | TEXT NOT NULL | |
| embedding | F8_BLOB(384) | nullable |

### indexed_files
| column | type | notes |
|---|---|---|
| path | TEXT PRIMARY KEY | relative to root |
| project | TEXT NOT NULL | |
| hash | TEXT NOT NULL | sha256[:16] of content — gates re-indexing |
| indexed_at | TEXT NOT NULL | |

### skills
| column | type | notes |
|---|---|---|
| id | INTEGER PRIMARY KEY | |
| name | TEXT NOT NULL UNIQUE | skill name (e.g. `matcha`) |
| title | TEXT NOT NULL | |
| body | TEXT NOT NULL | |
| evidence | TEXT NOT NULL | JSON (`{"file":..., "line":...}`) |
| status | TEXT NOT NULL | CHECK: `active`, `superseded`, `verified` |
| current_version | INTEGER NOT NULL | version of the current render (1 on first add) |
| superseded_by | INTEGER | FK → skills(id), nullable |
| embedding | F8_BLOB(384) | nullable until embedded |
| created_at | TEXT NOT NULL | |
| updated_at | TEXT NOT NULL | |

Recall excludes `status = 'superseded'`. `superseded_by` records the chain of
superseded-by replacements. The current row is the render target; each `update`
appends a version.

### skill_versions
| column | type | notes |
|---|---|---|
| id | INTEGER PRIMARY KEY | |
| skill_id | INTEGER NOT NULL | FK → skills(id) |
| version | INTEGER NOT NULL | 1 on add, N+1 on each update |
| log_id | TEXT NOT NULL UNIQUE | UUIDv7 — time-sortable log identity, unique |
| title | TEXT NOT NULL | |
| body | TEXT NOT NULL | |
| evidence | TEXT NOT NULL | JSON |
| status | TEXT NOT NULL | CHECK: `active`, `superseded`, `verified` |
| created_at | TEXT NOT NULL | |

### agents

| column | type | notes |
|---|---|---|
| id | INTEGER PRIMARY KEY | |
| name | TEXT NOT NULL UNIQUE | agent name, referenced by `evaluations` and the harness render |
| title | TEXT NOT NULL | |
| body | TEXT NOT NULL | the persona/evaluator instructions |
| kind | TEXT NOT NULL | CHECK: `persona`, `evaluator`; default `persona` |
| rubric | TEXT | evaluator only — what a verdict is judged against |
| evidence | TEXT NOT NULL | JSON (`{"file":..., "line":...}`) |
| model_hint | TEXT | preferred model; harnesses that cannot express it drop it |
| mode | TEXT | CHECK: `primary`, `subagent`, `all`; default `subagent` |
| permissions | TEXT | harness-neutral intent, mapped by each renderer |
| max_steps | INTEGER | |
| project | TEXT | nullable — NULL means central, not project-scoped |
| status | TEXT NOT NULL | CHECK: `active`, `superseded`, `verified`; default `active` |
| current_version | INTEGER NOT NULL | default 1 on first add |
| superseded_by | INTEGER | FK → agents(id), nullable |
| embedding | F8_BLOB(384) | nullable until embedded |
| created_at | TEXT NOT NULL | |
| updated_at | TEXT NOT NULL | |

The `project` column is the whole scoping design: NULL is central, a value is
scoped. Renderers read `kind` to decide what a row can express — a `persona` has
no rubric, and `mode` maps to OpenCode only.

### agent_versions
| column | type | notes |
|---|---|---|
| id | INTEGER PRIMARY KEY | |
| agent_id | INTEGER NOT NULL | FK → agents(id) |
| version | INTEGER NOT NULL | 1 on add, N+1 on each update |
| log_id | TEXT NOT NULL UNIQUE | UUIDv7 — time-sortable log identity |
| title | TEXT NOT NULL | |
| body | TEXT NOT NULL | |
| kind | TEXT NOT NULL | |
| rubric | TEXT | |
| evidence | TEXT NOT NULL | JSON |
| model_hint | TEXT | |
| mode | TEXT | |
| permissions | TEXT | |
| max_steps | INTEGER | |
| status | TEXT NOT NULL | |
| created_at | TEXT NOT NULL | |

An evaluation pins `agent_version` (and `log_id`), so a closed run keeps
resolving the rubric that was in force when it ran, even after the agent moves on.

### evaluations

| column | type | notes |
|---|---|---|
| id | INTEGER PRIMARY KEY | |
| agent_id | INTEGER | **no FK** — see below |
| agent_name | TEXT | the evaluated agent, as recorded at `eval start` |
| agent_version | INTEGER | the pinned version |
| log_id | TEXT | the pinned version's log identity |
| subject | TEXT NOT NULL | what was evaluated (a file, a diff, a task) |
| subject_ref | TEXT | |
| verdict | TEXT NOT NULL | |
| summary | TEXT | |
| project | TEXT | |
| session_id | TEXT | harness session the run happened in |
| agent | TEXT | the runner agent, distinct from the evaluated one |
| created_at | TEXT NOT NULL | |

Only `subject`, `verdict` and `created_at` are NOT NULL: a row records *intent*
(`eval start`) and may sit with no verdict until `eval record` closes it.

`agent_id` deliberately has no foreign key. `forget agents` deletes the agent and
its version log but leaves evaluations intact — an evaluation is a record of what
happened, and it outlives the agent it was about. Findings link to an evaluation
by merging `{"eval_id":N}` into `findings.evidence`, which keeps the link
surviving a capsule round-trip without a join table.

### meta

| column | type | notes |
|---|---|---|
| key | TEXT PRIMARY KEY | |
| value | TEXT NOT NULL | |

Holds `schema_version` plus the resolved embedding binding (`embed_provider`,
`embed_model`, `embed_dim`). The binding is stamped once and guards writes
against a provider change.

### row_vecs (embedding sidecar)
| column | type | notes |
|---|---|---|
| entity | TEXT NOT NULL | `entries` \| `memories` \| `findings` \| `chunks` \| `skills` \| `agents` |
| row_id | INTEGER NOT NULL | the row's id in `entity` |
| provider | TEXT NOT NULL | `bundled` \| `http` |
| model | TEXT NOT NULL | model id (bundled: `all-MiniLM-L6-v2`) |
| dim | INTEGER NOT NULL | the vector's actual dim (ground truth) |
| embedding | F8_BLOB | the encoded vector (any dim) |
| created_at | TEXT NOT NULL | |

Primary key `(entity, row_id, provider, model)` — one vector per row per
provider identity. Every write to a main table records its vector here
(provenance); `matcha re-embed --mode promote` restores a provider's vectors
from the sidecar without recomputing. See src/sidecar.rs.

### Indexes

`entries_kind`, `entries_project`, `entries_created`, `memories_category`,
`memories_project`, `findings_project`, `findings_status`, `tasks_project`,
`tasks_status`, `chunks_path`, `chunks_project`, `indexed_files_project`,
`skills_name`, `skills_status`, `skill_versions_skill`, `skill_versions_log`,
`agents_name`, `agents_status`, `agents_kind`, `agents_project`,
`agent_versions_agent`, `agent_versions_log`, `evaluations_agent`,
`evaluations_project`, `evaluations_verdict`, `evaluations_subject`,
`row_vecs_provider`.

## F8_BLOB

`embedding` columns are `F8_BLOB` — turso's vector blob type, serialized via
`vector8('[...]')` from a JSON float array. The main tables declare
`F8_BLOB(384)` (the bundled model's dim); the sidecar declares bare
`F8_BLOB` so vectors of any dim coexist. Turso enforces dim consistency at
query time (mixed-dim distance is an error), and the binding guard enforces
it at write time. Embeddings are written only by the binary; never by hand.
`vector_distance_cos(embedding, vector8(?1))` is used for ranking.

## Migrations

The db is at **schema version 5**. `schema_version` in the `meta` table gates
migrations (src/db.rs `MIGRATIONS`).
A db at version N runs every migration with target > N; statements are
idempotent so re-runs are safe. v1 = baseline; v2 = the embedding sidecar
(`row_vecs` + self-heal seeding from the stamped binding); v3 = task
attribution; v4 = the agents registry (`agents`, `agent_versions`,
`evaluations`); v5 = project identity (`projects` becomes a UUIDv7-keyed
registry with `project_refs`, and the index tables key on
`(project, chunk_key)` / `(project, path)`).

## Retry policy

All db access runs through `query.rs` with busy/lock retries: 8 attempts,
15 ms base backoff capped 60 s, full jitter. The open path in `db.rs` retries
with the same shared policy rather than its own ladder, and opens with a
1500 ms busy timeout; WAL mode is set in `matcha init`.

Several matcha processes may write the same db at once. Turso's exclusive
per-PROCESS file lock is turned off at open via `experimental_multiprocess_wal`;
`MATCHA_NO_MULTIPROCESS_WAL=1` restores single-process behaviour. MVCC is
rejected: it resolves conflicts at COMMIT, while this db's contention happens at
open. See [Concurrency](../skills/matcha/SKILL.md).

## `matcha reset`

`reset` does `DROP TABLE IF EXISTS` + re-apply schema. CLI gate: requires
`--yes` (destructive, never auto-run). Not hook-facing.
