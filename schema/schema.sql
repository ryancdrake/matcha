-- matcha central schema — applied by `matcha init`. Idempotent (IF NOT EXISTS).
-- Keep semicolons out of this file; the loader splits on ";" and trims.

CREATE TABLE IF NOT EXISTS meta (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

-- Project registry: the project's identity. `id` is a UUIDv7 surrogate — the
-- key every other row references. `name` is the human label, `root` the local
-- checkout, `remote` the origin URL. A project is NOT identified by its name
-- (two dirs can share one) nor by its path alone (a clone moves); the
-- registry maps any of those to one stable id via project_refs.
CREATE TABLE IF NOT EXISTS projects (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    root TEXT,
    remote TEXT,
    created_at TEXT NOT NULL DEFAULT (datetime('now'))
);
CREATE INDEX IF NOT EXISTS projects_name ON projects (name);

-- Project references: every (remote, root) that resolves to one project. A
-- clone at a new path, a second remote, or a renamed dir all add a ref row
-- pointing at the same project id — so identity survives moves and forks
-- without ever losing the original name/root/remote data.
CREATE TABLE IF NOT EXISTS project_refs (
    project_id TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('remote', 'root')),
    value TEXT NOT NULL,
    PRIMARY KEY (kind, value),
    FOREIGN KEY (project_id) REFERENCES projects(id)
);
CREATE INDEX IF NOT EXISTS project_refs_project ON project_refs (project_id);

CREATE TABLE IF NOT EXISTS entries (
    id INTEGER PRIMARY KEY,
    kind TEXT NOT NULL CHECK (kind IN ('plan', 'decision', 'message', 'code', 'reference')),
    title TEXT NOT NULL,
    content TEXT NOT NULL,
    tags TEXT,
    metadata TEXT,
    project TEXT NOT NULL,
    -- Who wrote this (attribution): session groups the rows one agent session
    -- opens; agent names the worker. Nullable — rows written before
    -- attribution exist (and manual `matcha store`) carry none.
    session_id TEXT,
    agent TEXT,
    embedding F8_BLOB(384),
    created_at TEXT NOT NULL DEFAULT (datetime('now')),
    updated_at TEXT NOT NULL DEFAULT (datetime('now'))
);

CREATE TABLE IF NOT EXISTS memories (
    id INTEGER PRIMARY KEY,
    category TEXT NOT NULL CHECK (category IN ('correction', 'insight', 'user', 'discovery')),
    content TEXT NOT NULL,
    project TEXT,
    source TEXT,
    embedding F8_BLOB(384),
    created_at TEXT NOT NULL DEFAULT (datetime('now')),
    last_retrieved TEXT,
    retrieval_count INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE IF NOT EXISTS findings (
    id INTEGER PRIMARY KEY,
    title TEXT NOT NULL,
    body TEXT NOT NULL,
    evidence TEXT NOT NULL,
    project TEXT NOT NULL,
    status TEXT NOT NULL CHECK (status IN ('active', 'superseded', 'verified')),
    superseded_by INTEGER,
    embedding F8_BLOB(384),
    created_at TEXT NOT NULL DEFAULT (datetime('now')),
    updated_at TEXT NOT NULL DEFAULT (datetime('now')),
    FOREIGN KEY (superseded_by) REFERENCES findings(id)
);

CREATE TABLE IF NOT EXISTS tasks (
    id INTEGER PRIMARY KEY,
    description TEXT NOT NULL,
    project TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'in_progress' CHECK (status IN ('in_progress', 'completed', 'abandoned')),
    tags TEXT,
    priority INTEGER NOT NULL DEFAULT 0,
    started_at TEXT NOT NULL DEFAULT (datetime('now')),
    finished_at TEXT,
    -- Who is working this (agent-status attribution; see docs/hooks.md).
    -- session_id groups the rows one agent session opens; agent names the
    -- worker (e.g. a subagent type) so `matcha status` can show what each
    -- agent has in flight. Nullable: rows written before attribution exist.
    session_id TEXT,
    agent TEXT
);

CREATE TABLE IF NOT EXISTS chunks (
    id INTEGER PRIMARY KEY,
    chunk_key TEXT NOT NULL,
    path TEXT NOT NULL,
    kind TEXT NOT NULL,
    name TEXT NOT NULL,
    signature TEXT,
    doc TEXT,
    start_line INTEGER NOT NULL,
    end_line INTEGER NOT NULL,
    project TEXT NOT NULL,
    embedding F8_BLOB(384),
    UNIQUE (project, chunk_key)
);

CREATE TABLE IF NOT EXISTS indexed_files (
    path TEXT NOT NULL,
    project TEXT NOT NULL,
    hash TEXT NOT NULL,
    indexed_at TEXT NOT NULL DEFAULT (datetime('now')),
    UNIQUE (project, path)
);

CREATE INDEX IF NOT EXISTS entries_kind ON entries (kind);
CREATE INDEX IF NOT EXISTS entries_project ON entries (project);
CREATE INDEX IF NOT EXISTS entries_created ON entries (created_at);
CREATE INDEX IF NOT EXISTS memories_category ON memories (category);
CREATE INDEX IF NOT EXISTS memories_project ON memories (project);
CREATE INDEX IF NOT EXISTS findings_project ON findings (project);
CREATE INDEX IF NOT EXISTS findings_status ON findings (status);
CREATE INDEX IF NOT EXISTS tasks_project ON tasks (project);
CREATE INDEX IF NOT EXISTS tasks_status ON tasks (status);
CREATE INDEX IF NOT EXISTS chunks_path ON chunks (path);
CREATE INDEX IF NOT EXISTS chunks_project ON chunks (project);
CREATE INDEX IF NOT EXISTS indexed_files_project ON indexed_files (project);

CREATE TABLE IF NOT EXISTS skills (
    id INTEGER PRIMARY KEY,
    name TEXT NOT NULL UNIQUE,
    title TEXT NOT NULL,
    body TEXT NOT NULL,
    evidence TEXT NOT NULL,
    status TEXT NOT NULL CHECK (status IN ('active', 'superseded', 'verified')) DEFAULT 'active',
    current_version INTEGER NOT NULL DEFAULT 1,
    superseded_by INTEGER,
    embedding F8_BLOB(384),
    created_at TEXT NOT NULL DEFAULT (datetime('now')),
    updated_at TEXT NOT NULL DEFAULT (datetime('now')),
    FOREIGN KEY (superseded_by) REFERENCES skills(id)
);

CREATE TABLE IF NOT EXISTS skill_versions (
    id INTEGER PRIMARY KEY,
    skill_id INTEGER NOT NULL,
    version INTEGER NOT NULL,
    log_id TEXT NOT NULL UNIQUE,
    title TEXT NOT NULL,
    body TEXT NOT NULL,
    evidence TEXT NOT NULL,
    status TEXT NOT NULL CHECK (status IN ('active', 'superseded', 'verified')) DEFAULT 'active',
    created_at TEXT NOT NULL DEFAULT (datetime('now')),
    FOREIGN KEY (skill_id) REFERENCES skills(id)
);

CREATE INDEX IF NOT EXISTS skills_name ON skills (name);
CREATE INDEX IF NOT EXISTS skills_status ON skills (status);
CREATE INDEX IF NOT EXISTS skill_versions_skill ON skill_versions (skill_id);
CREATE INDEX IF NOT EXISTS skill_versions_log ON skill_versions (log_id);

-- Agents: versioned persona artifacts (scaffolded pre-prompts, evaluator
-- rubrics, role configs) with the same evidence + supersede discipline as
-- skills. A skill is knowledge loaded INTO context; an agent is a persona
-- materialized INTO a harness. `project` is nullable: NULL = central/global
-- (shared reviewer, standard evaluator), a value = project-scoped (a repo's
-- test-case auditor). Same convention as memories.
CREATE TABLE IF NOT EXISTS agents (
    id INTEGER PRIMARY KEY,
    name TEXT NOT NULL UNIQUE,
    title TEXT NOT NULL,
    body TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('persona', 'evaluator')) DEFAULT 'persona',
    rubric TEXT,
    evidence TEXT NOT NULL,
    model_hint TEXT,
    mode TEXT CHECK (mode IN ('primary', 'subagent', 'all')) DEFAULT 'subagent',
    permissions TEXT,
    max_steps INTEGER,
    project TEXT,
    status TEXT NOT NULL CHECK (status IN ('active', 'superseded', 'verified')) DEFAULT 'active',
    current_version INTEGER NOT NULL DEFAULT 1,
    superseded_by INTEGER,
    embedding F8_BLOB(384),
    created_at TEXT NOT NULL DEFAULT (datetime('now')),
    updated_at TEXT NOT NULL DEFAULT (datetime('now')),
    FOREIGN KEY (superseded_by) REFERENCES agents(id)
);

CREATE TABLE IF NOT EXISTS agent_versions (
    id INTEGER PRIMARY KEY,
    agent_id INTEGER NOT NULL,
    version INTEGER NOT NULL,
    log_id TEXT NOT NULL UNIQUE,
    title TEXT NOT NULL,
    body TEXT NOT NULL,
    kind TEXT NOT NULL,
    rubric TEXT,
    evidence TEXT NOT NULL,
    model_hint TEXT,
    mode TEXT,
    permissions TEXT,
    max_steps INTEGER,
    status TEXT NOT NULL,
    created_at TEXT NOT NULL DEFAULT (datetime('now')),
    FOREIGN KEY (agent_id) REFERENCES agents(id)
);

-- The evaluation loop's outcome channel: one row per run of one agent version
-- against one subject. The harness runs the agent; matcha records the intent
-- and the outcome. Findings carry the detail (evidence + status + supersede);
-- this row links the run to them.
--
-- `agent_id` is deliberately NOT a foreign key. An evaluation is a historical
-- record that something happened; it must survive retirement of the persona it
-- was run with. `agent_name` and `log_id` are denormalized so a row stays
-- readable and traceable after its agent is gone.
CREATE TABLE IF NOT EXISTS evaluations (
    id INTEGER PRIMARY KEY,
    agent_id INTEGER,
    agent_name TEXT,
    agent_version INTEGER,
    log_id TEXT,
    subject TEXT NOT NULL,
    subject_ref TEXT,
    verdict TEXT NOT NULL CHECK (verdict IN ('pass', 'fail', 'warn', 'pending')) DEFAULT 'pending',
    summary TEXT,
    project TEXT,
    session_id TEXT,
    agent TEXT,
    created_at TEXT NOT NULL DEFAULT (datetime('now'))
);

CREATE INDEX IF NOT EXISTS agents_name ON agents (name);
CREATE INDEX IF NOT EXISTS agents_status ON agents (status);
CREATE INDEX IF NOT EXISTS agents_kind ON agents (kind);
CREATE INDEX IF NOT EXISTS agents_project ON agents (project);
CREATE INDEX IF NOT EXISTS agent_versions_agent ON agent_versions (agent_id);
CREATE INDEX IF NOT EXISTS agent_versions_log ON agent_versions (log_id);
CREATE INDEX IF NOT EXISTS evaluations_agent ON evaluations (agent_id);
CREATE INDEX IF NOT EXISTS evaluations_project ON evaluations (project);
CREATE INDEX IF NOT EXISTS evaluations_verdict ON evaluations (verdict);
CREATE INDEX IF NOT EXISTS evaluations_subject ON evaluations (subject);

-- Embedding sidecar: vectors keyed by (entity, row, provider, model) so
-- vectors from multiple providers coexist. The main tables hold the ACTIVE
-- binding only; row_vecs is the full history. `matcha re-embed --mode promote`
-- copies a provider's vectors back into the main tables without recomputing.
-- embedding is untyped F8_BLOB: turso accepts any dim and rejects mixed-dim
-- queries, which is the enforcement we want (see src/sidecar.rs).
CREATE TABLE IF NOT EXISTS row_vecs (
    entity TEXT NOT NULL,
    row_id INTEGER NOT NULL,
    provider TEXT NOT NULL,
    model TEXT NOT NULL,
    dim INTEGER NOT NULL,
    embedding F8_BLOB,
    created_at TEXT NOT NULL DEFAULT (datetime('now')),
    PRIMARY KEY (entity, row_id, provider, model)
);

CREATE INDEX IF NOT EXISTS row_vecs_provider ON row_vecs (provider, model);
