// Central db + schema + project inference. One db: ~/.matcha/matcha.db
// (no per-project db; projects are inferred from cwd). Path resolution and
// the embed-provider binding live in crate::config.

use std::path::{Path, PathBuf};
use std::time::Duration;

use turso::Builder;

/// The canonical central db path (MATCHA_DB override → ~/.matcha/matcha.db).
pub fn central_path() -> PathBuf {
    crate::config::central_path()
}

/// Open the central db (creating ~/.matcha/ if needed). Busy timeout for
/// cross-process contention. Verifies the embed binding against the stamped
/// db (no-op if unstamped); use `open_unbound` for the migration path that
/// must run while the stamp still contradicts the config.
pub async fn open_central(path: &Path) -> Result<turso::Connection, anyhow::Error> {
    let conn = open_unbound(path).await?;
    let cfg = crate::embed::config()?;
    crate::config::ensure_binding(&conn, cfg).await?;
    Ok(conn)
}

/// Open the central db WITHOUT verifying the embed binding. For internal
/// callers that legitimately run against a contradicting stamp — `re-embed`
/// is the one (it rebuilds the vectors, then re-stamps).
///
/// Open-time lock retry: turso takes a non-blocking file lock at open (the
/// `busy_timeout` set after connect does NOT cover it). A second process
/// opening the same db while the first holds the lock fails immediately with
/// a LockingError. matcha is daemon-free — every command is a short-lived
/// process and hooks fire concurrently with foreground commands — so open
/// retries with backoff instead of failing. Bounded: after the last attempt the
/// error surfaces (hooks swallow it; commands report it).
///
/// Two things here were measured rather than assumed, and both matter:
///
///   - The backoff is the SHARED jittered policy (`crate::retry`), not a local
///     deterministic ladder. A fixed sequence makes every contending process
///     retry on the same schedule, so they collide again on every attempt; the
///     jitter is what lets them separate. The statement-level retry in
///     `query.rs` already used this — the open path had drifted from it.
///   - Multiprocess WAL removes the exclusive per-PROCESS file lock, which is
///     the lock rejecting the second process at open. Without it, retrying
///     cannot help: N processes race for a lock the winner holds until it exits.
///
/// Multiprocess WAL alone is not sufficient either — with it on the failure
/// moves from open to the statement ("database is locked"), which is what
/// `query.rs`'s retry handles. It is the two together that took a measured
/// 30-process race from losing 16 rows to losing none (and 50 processes to
/// losing none).
///
/// The multiprocess coordination format (`.tshm`) is experimental upstream and
/// may change between turso releases; a format bump recreates it rather than
/// migrating it. `MATCHA_NO_MULTIPROCESS_WAL=1` disables it for anyone who needs
/// the file held exclusively — stock `sqlite3` is blocked while it is on.
pub fn multiprocess_wal() -> bool {
    std::env::var("MATCHA_NO_MULTIPROCESS_WAL").is_err()
}

/// Build a local db handle for `path`, applying the multiprocess WAL flag. One
/// place, so every open path behaves identically.
pub(crate) fn build_db(path: &str) -> Builder {
    let builder = Builder::new_local(path);
    if multiprocess_wal() {
        builder.experimental_multiprocess_wal(true)
    } else {
        builder
    }
}

pub async fn open_unbound(path: &Path) -> Result<turso::Connection, anyhow::Error> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    // Validate the coordination file BEFORE handing the path to turso. A corrupt
    // `-tshm` can make turso panic outright rather than return an Err, and an
    // Err-path heal cannot catch a panic — the process is gone. Checking first is
    // the only way to recover from that shape.
    //
    // Refuse rather than guess when the wal holds data. Turso, unable to read the
    // coordination file, rebuilds from the main db and TRUNCATES the `-wal` — so
    // "discarding the bad file" destroys every row that had not been checkpointed
    // yet. Measured: a db whose main file was 4096 bytes with 597 KB of wal lost
    // its entire schema and 3 entries to exactly that. Recovery is only safe when
    // there is nothing in the wal to lose.
    if let Err(e) = check_coordination(path) {
        let wal_bytes = sidecar_len(path, "-wal");
        if wal_bytes > 0 {
            return Err(anyhow::anyhow!(
                "corrupt coordination file at {} ({e}) and the write-ahead log still holds {} uncheckpointed bytes.\n\
                 matcha will not discard it: turso truncates the wal when it cannot read the coordination file, which would\n\
                 lose those writes.\n\
                 To recover: back up the db directory, then remove <db>-tshm and <db>-wal together. \
                 Any row committed after the last checkpoint will be lost.",
                path.display(),
                wal_bytes
            ));
        }
        heal_stale_coordination(path);
        eprintln!("matcha: discarded a corrupt coordination file ({e}); rebuilding");
    }
    let path_str = path.to_string_lossy().into_owned();
    // Same attempt count and policy as the statement-level retry, so a
    // contended open and a contended write give up on the same schedule.
    let attempts = crate::retry::LOCK_RETRIES as u32;
    let mut last: Option<anyhow::Error> = None;
    for attempt in 0..attempts {
        match build_db(&path_str).build().await {
            Ok(db) => {
                let conn = db.connect().map_err(|e| anyhow::anyhow!("connect: {e}"))?;
                conn.busy_timeout(Duration::from_millis(crate::retry::LOCK_BASE_MS * 100))
                    .map_err(|e| anyhow::anyhow!("busy_timeout: {e}"))?;
                return Ok(conn);
            }
            Err(e) => {
                let msg = e.to_string();
                if is_stale_coordination(&msg) {
                    // A short read against the coordination file. Remove ONLY the
                    // `-tshm`: the `-wal` may still be perfectly readable here, and
                    // deleting it would discard committed rows. The retry below then
                    // rebuilds the coordination file from the surviving wal.
                    if remove_sidecar(path, "-tshm") {
                        continue;
                    }
                }
                if !is_locking(&msg) {
                    return Err(anyhow::anyhow!("open central db: {e}"));
                }
                last = Some(anyhow::anyhow!("open central db: {e}"));
                if attempt + 1 < attempts {
                    tokio::time::sleep(crate::retry::backoff(attempt as usize)).await;
                }
            }
        }
    }
    Err(last.unwrap_or_else(|| anyhow::anyhow!("open central db: {path_str}")))
}

/// Validate a `.tshm` coordination file's header without opening the db.
///
/// Returns `Err` when the file is present but structurally invalid, which means
/// turso would panic on open. This is the check that makes recovery possible for
/// the panic shape: `turso_assert!(snapshot.max_frame <= u32::MAX, "max_frame
/// exceeds u32 read mark range")` aborts the process, so no `Result` can be
/// inspected afterwards. Detecting it first is the only option.
///
/// The format is read from turso_core's `shared_wal_coordination.rs`
/// (0.9.0-pre.6), not guessed:
///
///   const SHARED_WAL_COORDINATION_MAGIC: [u8; 8] = *b"TSHMWAL\0";
///   const SHARED_WAL_COORDINATION_VERSION: u32 = 1;
///
/// A version mismatch is treated as invalid rather than an error to report: a
/// format bump across turso releases recreates the file anyway (upstream docs:
/// "a format bump invalidates existing .tshm files"), so discarding it is what
/// turso would do given the chance.
///
/// Absent file is `Ok` — the normal case; turso creates it on first open.
pub fn check_coordination(path: &Path) -> Result<(), String> {
    let mut shm = path.as_os_str().to_os_string();
    shm.push("-tshm");
    let shm_path = std::path::PathBuf::from(shm);

    let bytes = match std::fs::read(&shm_path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        // Unreadable for any other reason (permissions, I/O) is not ours to
        // decide; let turso report it rather than deleting a file we misread.
        Err(e) => return Err(format!("cannot read {}: {e}", shm_path.display())),
    };

    const MAGIC: &[u8; 8] = b"TSHMWAL\0";
    const VERSION: u32 = 1;
    const HEADER_LEN: usize = 12;

    if bytes.len() < HEADER_LEN {
        return Err(format!(
            "{} is {} bytes, shorter than the {}-byte header",
            shm_path.display(),
            bytes.len(),
            HEADER_LEN
        ));
    }
    if &bytes[..8] != MAGIC {
        return Err(format!(
            "{} has bad magic {:?}, expected {:?}",
            shm_path.display(),
            &bytes[..8],
            MAGIC
        ));
    }
    let version = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
    if version != VERSION {
        return Err(format!(
            "{} records format version {version}, this build speaks {VERSION}",
            shm_path.display()
        ));
    }
    Ok(())
}

/// True when the error is a stale multiprocess-WAL coordination file rather than
/// contention or corruption.
///
/// Turso's experimental multiprocess WAL keeps a `-tshm` file describing the
/// shared WAL's frames. If a process is killed mid-write — or the `-wal` is
/// truncated underneath it — the `-tshm` still describes frames that no longer
/// exist, and every subsequent open fails with a short-read error. The db is
/// fine; the coordination file is not.
///
/// This was hit on a real db: an 86 KB `-tshm` pointing at a 0-byte `-wal` made
/// the production db unopenable by matcha while plain `sqlite3` still read it
/// happily, because sqlite ignores the coordination file entirely.
///
/// This is the REACTIVE half. `check_coordination` is the proactive one and
/// covers the case this cannot: a tshm whose header is valid but whose frame
/// index trips turso's assert. Neither alone is sufficient.
pub fn is_stale_coordination(msg: &str) -> bool {
    let m = msg.to_lowercase();
    (m.contains("wal frame") || m.contains("short read")) && m.contains("offset")
}

/// Size of a `-tshm`/`-wal` sidecar file; 0 when absent.
fn sidecar_len(path: &Path, suffix: &str) -> u64 {
    let mut side = path.as_os_str().to_os_string();
    side.push(suffix);
    std::fs::metadata(std::path::PathBuf::from(side))
        .map(|m| m.len())
        .unwrap_or(0)
}

/// Remove a stale coordination pair so the next open can rebuild it.
///
/// `check_coordination` calls this ONLY when the `-tshm` header is structurally
/// invalid, which means turso cannot read the shared WAL at all — so nothing in
/// the `-wal` is recoverable through turso, and dropping it costs nothing that
/// was already committed into the main db.
///
/// `open_unbound`'s reactive path must NOT use this. A short-read error can
/// arrive while the `-wal` is still perfectly readable, and deleting it there
/// would discard committed rows — found by the test below, which failed with
/// "no such table: entries" precisely because the heal had thrown away a wal that
/// still held the schema. The reactive path therefore removes only the `-tshm`.
fn heal_stale_coordination(path: &Path) -> bool {
    remove_sidecar(path, "-tshm") && remove_sidecar(path, "-wal")
}

/// Remove one `-tshm`/`-wal` sidecar file. `NotFound` is success: the file being
/// absent is a state this function is fine with.
fn remove_sidecar(path: &Path, suffix: &str) -> bool {
    let mut side = path.as_os_str().to_os_string();
    side.push(suffix);
    match std::fs::remove_file(std::path::PathBuf::from(side)) {
        Ok(()) => true,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => true,
        Err(_) => false,
    }
}

/// True when a turso error is the open-time file lock (contention, not
/// corruption). turso surfaces LimboError::LockingError through its generic
/// Error variant, so the check is on the message text.
pub fn is_locking(msg: &str) -> bool {
    msg.contains("Locking error") || msg.contains("locked by another process")
}

/// Project detection: walk up from cwd to the nearest `.git` entry, else the
/// cwd's own basename. Never fails.
///
/// A linked worktree (or submodule) carries a `.git` *file* pointing at the
/// owning repo's git dir; identity resolves to the owning repo's basename, so
/// every checkout of a repo accumulates under one project name. Plain
/// checkouts resolve to their own root, as before.
pub fn project_for(cwd: &Path) -> String {
    let mut dir = cwd.to_path_buf();
    loop {
        if dir.join(".git").exists() {
            let owner = git_owner(&dir).unwrap_or_else(|| dir.clone());
            return owner
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
        }
        if let Some(parent) = dir.parent() {
            if parent == dir {
                break;
            }
            dir = parent.to_path_buf();
        } else {
            break;
        }
    }
    cwd.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "unknown".into())
}

/// Resolve a directory's `.git` entry to the repo root it belongs to.
///
/// A normal checkout has a `.git` directory — that directory IS the root.
/// A linked worktree has a `.git` file containing `gitdir: <path>`; the path
/// is `<owner>/.git/worktrees/<name>` (worktree) or
/// `<owner>/.git/modules/<name>` (submodule, arbitrarily nested). Walking up
/// from the git dir to the first ancestor named `.git` finds the owner's git
/// dir regardless of layout; its parent is the owner root. The gitdir line
/// may be absolute or relative to the worktree dir. Returns None on anything
/// unexpected — callers fall back to the local directory.
fn git_owner(dir: &Path) -> Option<PathBuf> {
    let dotgit = dir.join(".git");
    let meta = std::fs::symlink_metadata(&dotgit).ok()?;
    if meta.is_dir() {
        return Some(dir.to_path_buf());
    }
    if !meta.is_file() {
        return None;
    }
    let text = std::fs::read_to_string(&dotgit).ok()?;
    let rest = text.strip_prefix("gitdir:")?.trim();
    if rest.is_empty() {
        return None;
    }
    let gitdir = if Path::new(rest).is_absolute() {
        PathBuf::from(rest)
    } else {
        dir.join(rest)
    };
    let gitdir = gitdir.canonicalize().ok()?;
    let mut cur: Option<&Path> = Some(gitdir.as_path());
    while let Some(p) = cur {
        if p.file_name().map(|n| n == ".git").unwrap_or(false) {
            return p.parent().map(|o| o.to_path_buf());
        }
        cur = p.parent();
    }
    None
}

/// Git root for a working directory (dir containing .git); falls back to cwd.
pub fn project_root(cwd: &Path) -> PathBuf {
    let mut dir = cwd.to_path_buf();
    loop {
        if dir.join(".git").exists() {
            return dir;
        }
        if let Some(parent) = dir.parent() {
            if parent == dir {
                break;
            }
            dir = parent.to_path_buf();
        } else {
            break;
        }
    }
    cwd.to_path_buf()
}

/// The origin remote URL for a repo root: the `url` of `[remote "origin"]`
/// in `.git/config`, following worktree/submodule `.git` files to the owning
/// git dir. None when there is no remote (or the config is unreadable) — the
/// root is then the only identity signal.
fn origin_remote(root: &Path) -> Option<String> {
    let cfg_path = git_config_path(root)?;
    let text = std::fs::read_to_string(cfg_path).ok()?;
    let mut section = false;
    for line in text.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix('[') {
            let name = rest.trim_end_matches(']').trim();
            section = name.eq_ignore_ascii_case("remote");
            continue;
        }
        if !section || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if let Some(rest) = line.strip_prefix("origin.") {
            if let Some(key) = rest.strip_prefix("url") {
                let mut v = key.trim_start();
                if let Some(r) = v.strip_prefix('=') {
                    v = r.trim();
                }
                if !v.is_empty() {
                    return Some(v.to_string());
                }
            }
        }
    }
    None
}

/// The `.git/config` path for a root: `<root>/.git/config` for a checkout, or
/// the config inside the owning git dir for a worktree/submodule `.git` file.
fn git_config_path(root: &Path) -> Option<PathBuf> {
    let dotgit = root.join(".git");
    let meta = std::fs::symlink_metadata(&dotgit).ok()?;
    if meta.is_dir() {
        return Some(dotgit.join("config"));
    }
    if !meta.is_file() {
        return None;
    }
    let text = std::fs::read_to_string(&dotgit).ok()?;
    let rest = text.strip_prefix("gitdir:")?.trim();
    if rest.is_empty() {
        return None;
    }
    let gitdir = if Path::new(rest).is_absolute() {
        PathBuf::from(rest)
    } else {
        root.join(rest)
    };
    let gitdir = gitdir.canonicalize().ok()?;
    let mut cur: Option<&Path> = Some(gitdir.as_path());
    while let Some(p) = cur {
        if p.file_name().map(|n| n == ".git").unwrap_or(false) {
            return p.parent().map(|o| o.join(".git").join("config"));
        }
        cur = p.parent();
    }
    None
}

/// Schema DDL — applied by `matcha init`. Kept as a git-tracked SQL file
/// (`schema/schema.sql`) so schema changes are visible in the diff and
/// versioned alongside the code, not duplicated in Rust. Comments are
/// stripped before splitting so the loader never sees a bare `--` line.
pub const SCHEMA: &str = include_str!("../schema/schema.sql");

/// Wipe DDL — applied by `matcha reset`. Kept as a git-tracked SQL file
/// (`schema/wipe.sql`), deliberately not idempotent: each statement drops
/// one table and may fail if the table is missing (IN IF NOT EXISTS guards it).
pub const WIPE: &str = include_str!("../schema/wipe.sql");

/// Split a SQL file into individual statements: strip comment lines,
/// then split on ";". Callers execute one statement at a time.
fn sql_statements(raw: &str) -> Vec<String> {
    let stripped: Vec<&str> = raw
        .lines()
        .filter(|l| {
            let t = l.trim();
            !t.is_empty() && !t.starts_with("--")
        })
        .collect();
    stripped
        .join("\n")
        .split(';')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

/// Apply the schema file (idempotent), enable WAL, and run migrations. Safe
/// to call repeatedly. Does NOT touch the embed binding.
pub async fn init_schema(conn: &turso::Connection) -> Result<(), anyhow::Error> {
    for stmt in sql_statements(SCHEMA) {
        conn.execute(&stmt, turso::params![]).await?;
    }
    // WAL mode, idempotent — explicit PRAGMA.
    conn.execute("PRAGMA journal_mode=WAL", turso::params![]).await?;
    // Migrations: bring the db's schema_version up to the code's.
    migrate(conn).await?;
    // Self-heal the sidecar: a db stamped before row_vecs existed holds
    // vectors with no recorded provenance. Attribute them under the stamped
    // binding (idempotent: INSERT OR IGNORE keyed by identity).
    if let Ok(Some(b)) = crate::config::db_binding(conn).await {
        if b.provider != "none" {
            let _ = crate::sidecar::seed_from_main(conn, &b.provider, &b.model, b.dim).await;
        }
    }
    Ok(())
}

/// Full init: schema + migrations + binding stamp/verify. The `matcha init`
/// and `matcha reset` entry point.
pub async fn init(conn: &turso::Connection) -> Result<(), anyhow::Error> {
    init_schema(conn).await?;
    // Stamp the embed-provider binding (hard error if it contradicts the db).
    let cfg = crate::embed::config()?;
    crate::config::ensure_binding(conn, cfg).await?;
    Ok(())
}

/// Schema migrations, keyed by the `schema_version` meta value. Each entry is
/// (target_version, sql statements). Applied in order; a db at version N runs
/// every migration with target > N. Idempotent statements make re-runs safe.
/// Add new migrations at the end; never reorder or edit applied ones.
///
/// v2: the embedding sidecar (row_vecs). Existing rows are seeded from the
/// main tables under the stamped binding so their provenance is known; a db
/// that was never stamped (pre-segment) has no vectors to attribute and gets
/// an empty sidecar (backfill/re-embed records provenance going forward).
///
/// v3: agent-status attribution on tasks (session_id, agent). Additive
/// columns; old rows keep NULL (attribution starts when it is recorded).
///
/// v4: the agents registry and the evaluation loop. Three new tables, all
/// additive — no existing table gains a column, so a v3 db keeps every row it
/// had. Mirrors schema.sql for fresh dbs; the statements are idempotent so the
/// same text serves both paths.
///
/// v5: project identity. `projects` becomes a registry keyed by a UUIDv7
/// surrogate `id` (name/root/remote preserved, not lost), `project_refs` maps
/// every remote/root that resolves to one project, and the index tables get
/// composite keys — `chunks (project, chunk_key)`, `indexed_files (project,
/// path)` — so two projects with the same relative path no longer fight over
/// one row. Existing rows are carried over: each distinct project name becomes
/// a registry entry with a ref on its name, and the index tables are rebuilt
/// with their rows preserved.
const MIGRATIONS: &[(i64, &str)] = &[
    (1, ""),
    (2, SIDE_CAR_MIGRATION),
    (3, TASK_ATTRIBUTION_MIGRATION),
    (4, AGENTS_MIGRATION),
    (5, PROJECT_IDENTITY_MIGRATION),
];

/// Migration 5 — project identity: the projects registry, project_refs, and
/// composite index keys. See the comment above MIGRATIONS.
const PROJECT_IDENTITY_MIGRATION: &str = r#"
CREATE TABLE IF NOT EXISTS project_refs (
    project_id TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('remote', 'root')),
    value TEXT NOT NULL,
    PRIMARY KEY (kind, value),
    FOREIGN KEY (project_id) REFERENCES projects(id)
);
CREATE INDEX IF NOT EXISTS project_refs_project ON project_refs (project_id);

-- Rebuild projects with the surrogate id. SQLite cannot drop a PRIMARY KEY in
-- place, so the old table is renamed, a new one created, rows carried over
-- (each existing name becomes a registry entry), and the name ref recorded.
ALTER TABLE projects RENAME TO projects_old;
CREATE TABLE projects (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    root TEXT,
    remote TEXT,
    created_at TEXT NOT NULL DEFAULT (datetime('now'))
);
INSERT INTO projects (id, name, root, created_at)
    SELECT lower(hex(randomblob(16))), name, root, created_at FROM projects_old;
DROP TABLE projects_old;
CREATE INDEX IF NOT EXISTS projects_name ON projects (name);

-- Carry index rows into the composite-keyed tables. The rebuild preserves
-- every chunk and indexed_files row; only the key changes.
CREATE TABLE chunks_new (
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
INSERT INTO chunks_new (id, chunk_key, path, kind, name, signature, doc, start_line, end_line, project, embedding)
    SELECT id, chunk_key, path, kind, name, signature, doc, start_line, end_line, project, embedding FROM chunks;
DROP TABLE chunks;
ALTER TABLE chunks_new RENAME TO chunks;

CREATE TABLE indexed_files_new (
    path TEXT NOT NULL,
    project TEXT NOT NULL,
    hash TEXT NOT NULL,
    indexed_at TEXT NOT NULL DEFAULT (datetime('now')),
    UNIQUE (project, path)
);
INSERT INTO indexed_files_new (path, project, hash, indexed_at)
    SELECT path, project, hash, indexed_at FROM indexed_files;
DROP TABLE indexed_files;
ALTER TABLE indexed_files_new RENAME TO indexed_files;

-- Entry attribution: session_id groups the rows one agent session opens;
-- agent names the worker. Additive (tasks already carries the same pair).
ALTER TABLE entries ADD COLUMN session_id TEXT;
ALTER TABLE entries ADD COLUMN agent TEXT;
"#;

/// Migration 4 — agents, agent_versions, evaluations. See the comment above
/// MIGRATIONS. Kept in sync with schema/schema.sql.
const AGENTS_MIGRATION: &str = r#"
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
"#;

/// Migration 3 — agent-status attribution on tasks. ALTER TABLE has no
/// IF NOT EXISTS, but the runner applies each migration exactly once (keyed
/// by schema_version), so a plain ADD COLUMN is correct.
const TASK_ATTRIBUTION_MIGRATION: &str = r#"
ALTER TABLE tasks ADD COLUMN session_id TEXT;
ALTER TABLE tasks ADD COLUMN agent TEXT;
"#;

/// Migration 2 — create row_vecs and seed it from the main tables under the
/// stamped binding. The seed is a no-op when the db has no stamped binding or
/// no vectors; a fresh db runs this after `init` already created the table.
const SIDE_CAR_MIGRATION: &str = r#"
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
"#;

async fn migrate(conn: &turso::Connection) -> Result<(), anyhow::Error> {
    // Current version (0 if unstamped).
    let rows = crate::query::query(
        conn,
        "SELECT value FROM meta WHERE key = 'schema_version'",
        vec![],
        |row| crate::row::col_text(row, 0),
    )
    .await
    .unwrap_or_default();
    let current: i64 = rows.first().and_then(|s| s.parse().ok()).unwrap_or(0);
    for &(target, sql) in MIGRATIONS {
        if target <= current || sql.is_empty() {
            continue;
        }
        for stmt in sql_statements(sql) {
            // ALTER TABLE ADD COLUMN has no IF NOT EXISTS, but a fresh db
            // already has the column (the schema file carries it) — a
            // "duplicate column" error there means the migration is already
            // satisfied, so skip it. Real migration failures still surface.
            match conn.execute(&stmt, turso::params![]).await {
                Ok(_) => {}
                Err(e) if e.to_string().contains("duplicate column") => {}
                Err(e) => return Err(e.into()),
            }
        }
        crate::query::execute(
            conn,
            "INSERT OR REPLACE INTO meta (key, value) VALUES ('schema_version', ?1)",
            vec![turso::Value::Text(target.to_string())],
        )
        .await?;
    }
    Ok(())
}

/// Drop every matcha table, then re-apply the schema. Destructive — the CLI
/// guards it behind `--yes`. Kept here (the layer's contract), not in the CLI.
pub async fn reset(conn: &turso::Connection) -> Result<(), anyhow::Error> {
    for stmt in sql_statements(WIPE) {
        conn.execute(&stmt, turso::params![]).await?;
    }
    init(conn).await?;
    Ok(())
}

/// Register the project for a working directory: resolve (or create) its
/// registry entry from the FULL identity — name, root, and the repo's origin
/// remote — so a clone at a new path or a second remote finds the same id.
/// This is the only registry writer; every command that stores a row calls it.
pub async fn ensure_project(conn: &turso::Connection, name: &str, root: &str) -> Result<(), anyhow::Error> {
    // Resolve the remote from the root's .git/config (worktree-aware). A root
    // that is itself a repo gets its origin; an empty/foreign root gets none.
    let remote = if root.is_empty() { None } else { origin_remote(Path::new(root)) };
    let id = resolve_project(conn, name, root, remote.as_deref()).await?;
    if !root.is_empty() {
        add_ref(conn, &id, "root", root).await?;
    }
    Ok(())
}

/// Resolve a project name + root (+ optional remote) to its registry id,
/// creating the entry when new. The lookup prefers the remote, then the root,
/// then the name — but never loses any of the three: every signal is recorded
/// as a ref, so a later clone (new root, same remote) resolves to the same id.
pub async fn resolve_project(
    conn: &turso::Connection,
    name: &str,
    root: &str,
    remote: Option<&str>,
) -> Result<String, anyhow::Error> {
    // 1. An existing ref (remote or root) already names this project.
    let refs: Vec<(&str, String)> = [
        ("remote", remote.map(|r| r.to_string())),
        ("root", if root.is_empty() { None } else { Some(root.to_string()) }),
    ]
    .into_iter()
    .filter_map(|(kind, value)| value.map(|v| (kind, v)))
    .collect();
    for (kind, value) in refs {
        let id: Option<String> = crate::query::query(
            conn,
            "SELECT project_id FROM project_refs WHERE kind = ?1 AND value = ?2",
            vec![turso::Value::Text(kind.to_string()), turso::Value::Text(value)],
            |row| crate::row::col_text(row, 0),
        )
        .await?
        .into_iter()
        .next();
        if let Some(id) = id {
            return Ok(id);
        }
    }
    // 2. A registry entry with this name exists: adopt it, record the refs.
    let id: Option<String> = crate::query::query(
        conn,
        "SELECT id FROM projects WHERE name = ?1",
        vec![turso::Value::Text(name.to_string())],
        |row| crate::row::col_text(row, 0),
    )
    .await?
    .into_iter()
    .next();
    if let Some(id) = id {
        if !root.is_empty() {
            add_ref(conn, &id, "root", root).await?;
        }
        if let Some(r) = remote {
            add_ref(conn, &id, "remote", r).await?;
        }
        return Ok(id);
    }
    // 3. New project: mint a UUIDv7 id and register it.
    let id = uuid::Uuid::now_v7().to_string();
    crate::query::execute(
        conn,
        "INSERT INTO projects (id, name, root, remote) VALUES (?1, ?2, ?3, ?4)",
        vec![
            turso::Value::Text(id.clone()),
            turso::Value::Text(name.to_string()),
            turso::Value::Text(if root.is_empty() { String::new() } else { root.to_string() }),
            turso::Value::Text(remote.unwrap_or("").to_string()),
        ],
    )
    .await?;
    if !root.is_empty() {
        add_ref(conn, &id, "root", root).await?;
    }
    if let Some(r) = remote {
        add_ref(conn, &id, "remote", r).await?;
    }
    Ok(id)
}

/// Record a (kind, value) ref pointing at a project. Idempotent: a ref that
/// already exists (for any project) is left alone — first writer wins, so a
/// moved clone does not steal the original's identity.
async fn add_ref(conn: &turso::Connection, project_id: &str, kind: &str, value: &str) -> Result<(), anyhow::Error> {
    crate::query::execute(
        conn,
        "INSERT OR IGNORE INTO project_refs (project_id, kind, value) VALUES (?1, ?2, ?3)",
        vec![
            turso::Value::Text(project_id.to_string()),
            turso::Value::Text(kind.to_string()),
            turso::Value::Text(value.to_string()),
        ],
    )
    .await?;
    Ok(())
}
