# matcha ERD

One central db (`~/.matcha/matcha.db`), one init per machine. Projects
are inferred from cwd. A repo may opt into in-project storage
(`<git-root>/.matcha/memory.db`) instead — see `src/config.rs`.

```mermaid
erDiagram
    projects ||--o{ project_refs : "refs"
    projects ||--o{ entries : "project"
    projects ||--o{ tasks : "project"
    projects ||--o{ findings : "project"
    projects ||--o{ chunks : "project"
    projects ||--o{ indexed_files : "project"
    projects ||--o{ agents : "project"
    projects ||--o{ evaluations : "project"
    findings ||--o{ findings : "superseded_by"
    skills ||--o{ skills : "superseded_by"
    skills ||--o{ skill_versions : "skill_id"
    agents ||--o{ agents : "superseded_by"
    agents ||--o{ agent_versions : "agent_id"
    agents ||--o{ evaluations : "agent_id (pinned, no FK)"
    entries ||--o{ row_vecs : "sidecar"
    memories ||--o{ row_vecs : "sidecar"
    findings ||--o{ row_vecs : "sidecar"
    chunks ||--o{ row_vecs : "sidecar"
    skills ||--o{ row_vecs : "sidecar"
    agents ||--o{ row_vecs : "sidecar"

    projects {
        TEXT id PK
        TEXT name
        TEXT root
        TEXT remote
        TEXT created_at
    }
    project_refs {
        TEXT project_id FK
        TEXT kind
        TEXT value
    }
    entries {
        INTEGER id PK
        TEXT kind
        TEXT title
        TEXT content
        TEXT tags
        TEXT metadata
        TEXT project
        F8_BLOB embedding
        TEXT created_at
        TEXT updated_at
    }
    memories {
        INTEGER id PK
        TEXT category
        TEXT content
        TEXT project
        TEXT source
        F8_BLOB embedding
        TEXT created_at
        TEXT last_retrieved
        INTEGER retrieval_count
    }
    findings {
        INTEGER id PK
        TEXT title
        TEXT body
        TEXT evidence
        TEXT project
        TEXT status
        INTEGER superseded_by
        F8_BLOB embedding
        TEXT created_at
        TEXT updated_at
    }
    tasks {
        INTEGER id PK
        TEXT description
        TEXT project
        TEXT status
        TEXT tags
        INTEGER priority
        TEXT started_at
        TEXT finished_at
        TEXT session_id "attribution v3"
        TEXT agent "attribution v3"
    }
    chunks {
        INTEGER id PK
        TEXT chunk_key "UNIQUE (project, chunk_key)"
        TEXT path
        TEXT kind
        TEXT name
        TEXT signature
        TEXT doc
        INTEGER start_line
        INTEGER end_line
        TEXT project
        F8_BLOB embedding
    }
    indexed_files {
        TEXT path
        TEXT project
        TEXT hash
        TEXT indexed_at
    }
    skills {
        INTEGER id PK
        TEXT name "UNIQUE"
        TEXT title
        TEXT body
        TEXT evidence
        TEXT status
        INTEGER current_version
        INTEGER superseded_by
        F8_BLOB embedding
        TEXT created_at
        TEXT updated_at
    }
    skill_versions {
        INTEGER id PK
        INTEGER skill_id FK
        INTEGER version
        TEXT log_id "UNIQUE"
        TEXT title
        TEXT body
        TEXT evidence
        TEXT status
        TEXT created_at
    }
    agents {
        INTEGER id PK
        TEXT name "UNIQUE"
        TEXT title
        TEXT body
        TEXT kind "persona|evaluator"
        TEXT rubric "evaluator only"
        TEXT evidence
        TEXT model_hint
        TEXT mode "primary|subagent|all"
        TEXT permissions "harness-neutral intent"
        INTEGER max_steps
        TEXT project "NULL = central"
        TEXT status
        INTEGER current_version
        INTEGER superseded_by
        F8_BLOB embedding
        TEXT created_at
        TEXT updated_at
    }
    agent_versions {
        INTEGER id PK
        INTEGER agent_id FK
        INTEGER version
        TEXT log_id "UNIQUE"
        TEXT title
        TEXT body
        TEXT kind
        TEXT rubric
        TEXT evidence
        TEXT model_hint
        TEXT mode
        TEXT permissions
        INTEGER max_steps
        TEXT status
        TEXT created_at
    }
    evaluations {
        INTEGER id PK
        INTEGER agent_id "no FK - survives forget"
        TEXT agent_name
        INTEGER agent_version "pinned"
        TEXT log_id "pinned"
        TEXT subject
        TEXT subject_ref
        TEXT verdict
        TEXT summary
        TEXT project
        TEXT session_id
        TEXT agent "the runner"
        TEXT created_at
    }
    meta {
        TEXT key PK
        TEXT value
    }
    row_vecs {
        TEXT entity PK
        INTEGER row_id PK
        TEXT provider PK
        TEXT model PK
        INTEGER dim
        F8_BLOB embedding
        TEXT created_at
    }
```

## Relationships

- `projects` — the identity registry: a UUIDv7 `id` every row references, with
  `name`, `root` and `remote` preserved. `project_refs` maps every remote/root
  that resolves to one project, so a clone at a new path (or a second remote)
  resolves to the same id without losing the original data.
- `entries.project`, `tasks.project`, `findings.project`, `chunks.project`,
  `indexed_files.project` — project name (inferred from cwd). No FK constraint
  declared; consistency is enforced by `ensure_project` at insert time.
- `memories.project` — nullable; may be cross-project.
- `findings.superseded_by` — FK to `findings(id)`; recall excludes
  `status = 'superseded'` rows only.
- `skills.superseded_by` — FK to `skills(id)`; recall excludes `status = 'superseded'` rows only.
- `skill_versions.skill_id` — FK to `skills(id)`; each `update` appends a version with a UUIDv7 `log_id`.
- `agents.project` — nullable, and the whole scoping design: NULL is central, a
  value is project-scoped. Renderers and the export filter both read this column.
- `agents.superseded_by` — FK to `agents(id)`.
- `agent_versions.agent_id` — FK to `agents(id)`; each `update` appends a version.
- `evaluations.agent_id` — **no FK on purpose.** `forget agents` deletes the
  agent and its version log but leaves evaluations intact, because an evaluation
  records what happened and outlives the agent. `agent_version` and `log_id` pin
  the rubric that was in force, so a closed run keeps resolving it.
- `evaluations.agent` is the *runner*; `evaluations.agent_name` is the *evaluated*
  agent. They are different things and `eval start` takes the latter as `--name`.
- `meta` — `schema_version` plus the stamped embedding binding.
- `chunks.chunk_key` — UNIQUE per (project, chunk_key); identity survives edits
  (`path::kind::name`) and two projects with the same relative path no longer
  collide.
- `indexed_files` — UNIQUE per (project, path); hash gates re-indexing.
- `row_vecs` — the embedding sidecar: one row per (entity, row, provider,
  model). Every main-table vector write is recorded here; `re-embed --mode
  promote` reads it back. Orphan rows (main row gone) are pruned by `forget`
  (per row) and `re-embed` (sweep).

## Indices

`entries_kind`, `entries_project`, `entries_created`, `memories_category`,
`memories_project`, `findings_project`, `findings_status`, `tasks_project`,
`tasks_status`, `chunks_path`, `chunks_project`, `indexed_files_project`,
`projects_name`, `project_refs_project`,
`skills_name`, `skills_status`, `skill_versions_skill`, `skill_versions_log`,
`agents_name`, `agents_status`, `agents_kind`, `agents_project`,
`agent_versions_agent`, `agent_versions_log`,
`evaluations_agent`, `evaluations_project`, `evaluations_subject`,
`evaluations_verdict`,
`row_vecs_provider`.
