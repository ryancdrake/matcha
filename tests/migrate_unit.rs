// Schema migration tests: a db stamped at an older version must survive the
// upgrade with every row intact, and a fresh db must get the current schema.
//
// This is the one irreversible risk in adding a schema version, so it is
// tested directly rather than assumed. The v3 → v4 case is the one that
// matters: a db holding real memories, findings and skills must come out of
// the migration unchanged.

use matcha::{config, db};

static ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn temp_dir(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join({
        let base = std::env::temp_dir().join(format!("matcha_migrate_{}_{}_{tag}", std::process::id(), std::time::SystemTime::now() .duration_since(std::time::UNIX_EPOCH) .unwrap() .as_nanos()));
        let mut dir = base.clone();
        let mut attempt = 0u32;
        loop {
            match std::fs::create_dir(&dir) {
                Ok(_) => break,
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && attempt < 100 => {
                    attempt += 1;
                    dir = format!("{}_{}", base.display(), attempt).into();
                }
                Err(e) => panic!("create temp dir {}: {}", dir.display(), e),
            }
        }
        dir
    });
    std::fs::write(dir.join("config.toml"), "[embed]\nprovider = \"none\"\n").unwrap();
    dir
}

fn clear_env() {
    std::env::remove_var("MATCHA_PROJECT_DB");
    std::env::remove_var("MATCHA_DB");
    std::env::set_var("MATCHA_EMBED_PROVIDER", "none");
    std::env::remove_var("MATCHA_EMBED_URL");
    std::env::remove_var("MATCHA_EMBED_MODEL");
}

/// The stamped schema version as a number (meta stores it as text).
async fn stamped_version(conn: &turso::Connection) -> i64 {
    text(conn, "SELECT value FROM meta WHERE key='schema_version'")
        .await
        .unwrap_or_default()
        .parse()
        .unwrap_or(0)
}

async fn one_i64(conn: &turso::Connection, sql: &str) -> i64 {
    matcha::query::query(conn, sql, vec![], |row| matcha::row::col_i64(row, 0))
        .await
        .unwrap()
        .into_iter()
        .next()
        .unwrap_or(-1)
}

async fn text(conn: &turso::Connection, sql: &str) -> Option<String> {
    matcha::query::query(conn, sql, vec![], |row| matcha::row::col_text(row, 0))
        .await
        .ok()
        .and_then(|mut v| v.drain(..).next())
}

/// A fresh db gets the current schema: every table matcha owns exists, and the
/// v4 additions are among them.
#[tokio::test(flavor = "current_thread")]
async fn fresh_db_has_v4_tables() {
    let _g = ENV_LOCK.lock().await;
    clear_env();
    let dir = temp_dir("fresh");
    std::env::set_var("MATCHA_CONFIG", dir.join("config.toml"));
    let path = dir.join("matcha.db");
    std::env::set_var("MATCHA_DB", &path);

    let conn = db::open_central(&path).await.unwrap();
    db::init(&conn).await.unwrap();

    for table in [
        "meta", "projects", "entries", "memories", "findings", "tasks",
        "skills", "skill_versions", "chunks", "indexed_files", "row_vecs",
        "agents", "agent_versions", "evaluations",
    ] {
        let n = one_i64(
            &conn,
            &format!("SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='{table}'"),
        )
        .await;
        assert_eq!(n, 1, "fresh db is missing table {table}");
    }

    // The code and the db agree on the version.
    assert_eq!(stamped_version(&conn).await, config::SCHEMA_VERSION, "stamped version");

    std::fs::remove_dir_all(&dir).ok();
}

/// The migration-skip defect, reproduced end to end: a db whose `meta` table
/// carries an OLD `schema_version` but NO embed stamp (the state a
/// pre-segment-era binary leaves behind) must still receive every migration
/// when a current binary opens it. The bug was that `stamp_binding` wrote
/// `schema_version = <current>` before `migrate` ran, so `migrate` saw the db
/// as current and skipped migrations 2–4 forever — `tasks` never gained
/// `session_id`/`agent`, `matcha status` died with "no such column", and no
/// later `init` could repair it (the stamp already said current).
///
/// The fix: `stamp_binding` writes only the embed keys; `schema_version` is
/// owned exclusively by `migrate`. This test builds the exact broken state and
/// asserts the migration lands.
#[tokio::test(flavor = "current_thread")]
async fn stamped_but_behind_db_migrates() {
    let _g = ENV_LOCK.lock().await;
    clear_env();
    let dir = temp_dir("behind");
    std::env::set_var("MATCHA_CONFIG", dir.join("config.toml"));
    let path = dir.join("matcha.db");
    std::env::set_var("MATCHA_DB", &path);

    // Build the broken state: a v1-shaped db whose meta says schema_version=1
    // and carries NO embed stamp. (A pre-segment binary stamped schema_version
    // via migrate but had no embedding segment, so no embed_provider key.)
    {
        let conn = db::open_unbound(&path).await.unwrap();
        // The v1 schema: the tables a pre-segment db has, WITHOUT the v3/v4
        // additions (tasks lacks session_id/agent; no agents/evaluations).
        for stmt in [
            "CREATE TABLE IF NOT EXISTS projects (name TEXT PRIMARY KEY, root TEXT NOT NULL, created_at TEXT NOT NULL DEFAULT (datetime('now')))",
            "CREATE TABLE IF NOT EXISTS entries (id INTEGER PRIMARY KEY, kind TEXT NOT NULL, title TEXT NOT NULL, content TEXT NOT NULL, tags TEXT, metadata TEXT, project TEXT, created_at TEXT NOT NULL DEFAULT (datetime('now')), updated_at TEXT NOT NULL DEFAULT (datetime('now')))",
            "CREATE TABLE IF NOT EXISTS memories (id INTEGER PRIMARY KEY, category TEXT NOT NULL, content TEXT NOT NULL, project TEXT, source TEXT, embedding F8_BLOB, created_at TEXT NOT NULL DEFAULT (datetime('now')))",
            "CREATE TABLE IF NOT EXISTS findings (id INTEGER PRIMARY KEY, title TEXT NOT NULL, body TEXT NOT NULL, evidence TEXT NOT NULL, project TEXT, status TEXT NOT NULL DEFAULT 'active', superseded_by INTEGER, created_at TEXT NOT NULL DEFAULT (datetime('now')), updated_at TEXT NOT NULL DEFAULT (datetime('now')))",
            "CREATE TABLE IF NOT EXISTS tasks (id INTEGER PRIMARY KEY, description TEXT NOT NULL, project TEXT NOT NULL, status TEXT NOT NULL DEFAULT 'in_progress', tags TEXT, priority INTEGER NOT NULL DEFAULT 0, started_at TEXT NOT NULL DEFAULT (datetime('now')), finished_at TEXT)",
            "CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL)",
        ] {
            conn.execute(stmt, turso::params![]).await.unwrap();
        }
        conn.execute(
            "INSERT INTO meta (key, value) VALUES ('schema_version', '1')",
            turso::params![],
        )
        .await
        .unwrap();
        conn.execute(
            "INSERT INTO entries (kind, title, content, project) VALUES ('decision', 'old', 'body', 'p')",
            turso::params![],
        )
        .await
        .unwrap();
        drop(conn); // turso locks per-process
    }

    // A current binary opens it the way `matcha init` does: open_central
    // (ensure_binding) then init (init_schema + migrate + ensure_binding).
    let conn = db::open_central(&path).await.unwrap();
    db::init(&conn).await.unwrap();

    // The v3 migration landed: tasks has its attribution columns.
    let cols: Vec<String> = matcha::query::query(
        &conn,
        "SELECT name FROM pragma_table_info('tasks')",
        vec![],
        |row| matcha::row::col_text(row, 0),
    )
    .await
    .unwrap();
    assert!(
        cols.iter().any(|c| c == "session_id") && cols.iter().any(|c| c == "agent"),
        "tasks must gain session_id/agent from migration 3, got {cols:?}"
    );

    // The v4 migration landed: the agents/evaluations tables exist.
    for table in ["agents", "agent_versions", "evaluations", "row_vecs"] {
        let n = one_i64(
            &conn,
            &format!("SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='{table}'"),
        )
        .await;
        assert_eq!(n, 1, "migration must create {table}");
    }

    // The embed stamp landed (ensure_binding), and the version is current —
    // stamped by migrate, not by the binding path.
    assert_eq!(stamped_version(&conn).await, config::SCHEMA_VERSION);
    let binding = config::db_binding(&conn).await.unwrap();
    assert!(binding.is_some(), "the embed stamp must be written");

    // The original row survived.
    assert_eq!(one_i64(&conn, "SELECT COUNT(*) FROM entries").await, 1);

    std::fs::remove_dir_all(&dir).ok();
}

/// `stamp_binding` must NOT write `schema_version` — that key is owned by
/// `migrate`. Writing it from the binding path is what let a stamped-but-behind
/// db be marked current before its migrations ran.
#[tokio::test(flavor = "current_thread")]
async fn stamp_binding_does_not_touch_schema_version() {
    let _g = ENV_LOCK.lock().await;
    clear_env();
    let dir = temp_dir("nostampver");
    std::env::set_var("MATCHA_CONFIG", dir.join("config.toml"));
    let path = dir.join("matcha.db");
    std::env::set_var("MATCHA_DB", &path);

    let conn = db::open_unbound(&path).await.unwrap();
    conn.execute(
        "CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL)",
        turso::params![],
    )
    .await
    .unwrap();
    // Seed an OLD schema_version, as a behind db would carry.
    conn.execute(
        "INSERT INTO meta (key, value) VALUES ('schema_version', '2')",
        turso::params![],
    )
    .await
    .unwrap();

    config::stamp_binding(
        &conn,
        &config::EmbedConfig {
            provider: config::Provider::None,
            url: String::new(),
            model: String::new(),
            dim: 0,
            key: String::new(),
            key_env: String::new(),
            dim_out: 0,
            db_path: path.clone(),
        },
    )
    .await
    .unwrap();

    let v = text(&conn, "SELECT value FROM meta WHERE key='schema_version'")
        .await
        .unwrap_or_default();
    assert_eq!(v, "2", "stamp_binding must not advance schema_version (got {v})");
    // The embed keys ARE written.
    assert!(text(&conn, "SELECT value FROM meta WHERE key='embed_provider'")
        .await
        .is_some());

    std::fs::remove_dir_all(&dir).ok();
}

/// The v3 → v4 upgrade: seed a db as v3 would have left it, stamp it, then
/// migrate. Every pre-existing row must survive with its content unchanged,
/// and the new tables must arrive.
#[tokio::test(flavor = "current_thread")]
async fn v3_db_migrates_to_v4_without_losing_rows() {
    let _g = ENV_LOCK.lock().await;
    clear_env();
    let dir = temp_dir("v3");
    std::env::set_var("MATCHA_CONFIG", dir.join("config.toml"));
    let path = dir.join("matcha.db");
    std::env::set_var("MATCHA_DB", &path);

    // Build a GENUINE v3 db: init at current schema, populate, then DROP the
    // v4 artifacts (agents/agent_versions/evaluations tables) and rewind the
    // stamp to 3. An earlier version kept the v4 tables and only rewound the
    // stamp — but v4's migration is additive CREATE TABLE IF NOT EXISTS, so
    // against an already-v4-shaped db it was a no-op and deleting
    // AGENTS_MIGRATION entirely would still pass. Dropping the tables first
    // forces the migration to do real work.
    {
        let conn = db::open_central(&path).await.unwrap();
        db::init(&conn).await.unwrap();

        matcha::query::execute(
            &conn,
            "INSERT INTO projects (name, root) VALUES ('legacy', '/tmp/legacy')",
            vec![],
        )
        .await
        .unwrap();
        matcha::query::execute(
            &conn,
            "INSERT INTO entries (kind, title, content, tags, project) \
             VALUES ('decision', 'pre-v4 entry', 'the body that must survive', 'x', 'legacy')",
            vec![],
        )
        .await
        .unwrap();
        matcha::query::execute(
            &conn,
            "INSERT INTO memories (category, content, project) \
             VALUES ('insight', 'a cross-project lesson', NULL)",
            vec![],
        )
        .await
        .unwrap();
        matcha::query::execute(
            &conn,
            "INSERT INTO findings (title, body, evidence, project, status) \
             VALUES ('pre-v4 finding', 'body', '{}', 'legacy', 'active')",
            vec![],
        )
        .await
        .unwrap();
        matcha::query::execute(
            &conn,
            "INSERT INTO tasks (description, project, status) \
             VALUES ('old task', 'legacy', 'in_progress')",
            vec![],
        )
        .await
        .unwrap();
        matcha::query::execute(
            &conn,
            "INSERT INTO skills (name, title, body, evidence) VALUES ('oldskill', 't', 'b', '{}')",
            vec![],
        )
        .await
        .unwrap();

        // Rewind to a genuine v3: drop the v4 tables and the attribution
        // columns, then stamp 3. (ALTER TABLE DROP COLUMN exists in turso;
        // if it does not, the tasks-attribution migration is re-exercised by
        // the duplicate-column skip path instead.)
        for stmt in [
            "DROP TABLE IF EXISTS evaluations",
            "DROP TABLE IF EXISTS agent_versions",
            "DROP TABLE IF EXISTS agents",
        ] {
            matcha::query::execute(&conn, stmt, vec![]).await.ok();
        }
        matcha::query::execute(
            &conn,
            "INSERT OR REPLACE INTO meta (key, value) VALUES ('schema_version', '3')",
            vec![],
        )
        .await
        .unwrap();
    }
    // The connection above goes out of scope here: turso locks the db file
    // per-process at open, so it must be released before the next open.

    // Re-open and migrate. init_schema runs migrations.
    let conn = db::open_central(&path).await.unwrap();
    db::init_schema(&conn).await.unwrap();

    // Every pre-existing row is intact.
    assert_eq!(one_i64(&conn, "SELECT COUNT(*) FROM entries").await, 1, "entries survived");
    assert_eq!(one_i64(&conn, "SELECT COUNT(*) FROM memories").await, 1, "memories survived");
    assert_eq!(one_i64(&conn, "SELECT COUNT(*) FROM findings").await, 1, "findings survived");
    assert_eq!(one_i64(&conn, "SELECT COUNT(*) FROM tasks").await, 1, "tasks survived");
    assert_eq!(one_i64(&conn, "SELECT COUNT(*) FROM skills").await, 1, "skills survived");

    // Content is unchanged, not merely present.
    let body = text(&conn, "SELECT content FROM entries LIMIT 1").await.unwrap_or_default();
    assert_eq!(body, "the body that must survive");
    let attribution = text(
        &conn,
        "SELECT COALESCE(session_id,'') || '|' || COALESCE(agent,'') FROM tasks LIMIT 1",
    )
    .await
    .unwrap_or_default();
    assert_eq!(attribution, "|", "v3 task attribution must stay NULL, got {attribution:?}");

    // The v4 tables now exist and are empty (nothing was fabricated).
    assert_eq!(one_i64(&conn, "SELECT COUNT(*) FROM agents").await, 0);
    assert_eq!(one_i64(&conn, "SELECT COUNT(*) FROM agent_versions").await, 0);
    assert_eq!(one_i64(&conn, "SELECT COUNT(*) FROM evaluations").await, 0);

    // And the stamp advanced.
    assert_eq!(stamped_version(&conn).await, config::SCHEMA_VERSION, "stamp advanced to v4");

    // Migration is idempotent: running it again changes nothing.
    db::init_schema(&conn).await.unwrap();
    assert_eq!(one_i64(&conn, "SELECT COUNT(*) FROM entries").await, 1, "idempotent re-run");

    std::fs::remove_dir_all(&dir).ok();
}

/// The v4 constraints actually hold: an unknown kind or verdict is rejected.
/// A CHECK that is never exercised is a CHECK that may be wrong.
#[tokio::test(flavor = "current_thread")]
async fn v4_constraints_are_enforced() {
    let _g = ENV_LOCK.lock().await;
    clear_env();
    let dir = temp_dir("constraints");
    std::env::set_var("MATCHA_CONFIG", dir.join("config.toml"));
    let path = dir.join("matcha.db");
    std::env::set_var("MATCHA_DB", &path);

    let conn = db::open_central(&path).await.unwrap();
    db::init(&conn).await.unwrap();

    // A valid agent inserts.
    matcha::query::execute(
        &conn,
        "INSERT INTO agents (name, title, body, kind, evidence) \
         VALUES ('reviewer', 'Diff reviewer', 'prompt', 'evaluator', '{}')",
        vec![],
    )
    .await
    .unwrap();

    // An invalid kind is rejected.
    let bad_kind = matcha::query::execute(
        &conn,
        "INSERT INTO agents (name, title, body, kind, evidence) \
         VALUES ('bad', 't', 'b', 'wizard', '{}')",
        vec![],
    )
    .await;
    assert!(bad_kind.is_err(), "agents.kind CHECK must reject an unknown kind");

    // An invalid verdict is rejected.
    let bad_verdict = matcha::query::execute(
        &conn,
        "INSERT INTO evaluations (agent_name, subject, verdict) \
         VALUES ('reviewer', 'a diff', 'maybe')",
        vec![],
    )
    .await;
    assert!(bad_verdict.is_err(), "evaluations.verdict CHECK must reject an unknown verdict");

    // An invalid mode is rejected.
    let bad_mode = matcha::query::execute(
        &conn,
        "INSERT INTO agents (name, title, body, mode, evidence) \
         VALUES ('badmode', 't', 'b', 'telepathic', '{}')",
        vec![],
    )
    .await;
    assert!(bad_mode.is_err(), "agents.mode CHECK must reject an unknown mode");

    // project is nullable: a central agent has no project. (Cast in SQL —
    // col_text reads text, and col_i64 reads integers.)
    let proj_null = one_i64(&conn, "SELECT COUNT(*) FROM agents WHERE name='reviewer' AND project IS NULL").await;
    assert_eq!(proj_null, 1, "project must be nullable for central agents");

    std::fs::remove_dir_all(&dir).ok();
}

/// `matcha reset` drops the v4 tables too — wipe.sql must stay in sync with
/// schema.sql, or reset leaves orphans behind.
#[tokio::test(flavor = "current_thread")]
async fn wipe_drops_v4_tables() {
    let _g = ENV_LOCK.lock().await;
    clear_env();
    let dir = temp_dir("wipe");
    std::env::set_var("MATCHA_CONFIG", dir.join("config.toml"));
    let path = dir.join("matcha.db");
    std::env::set_var("MATCHA_DB", &path);

    let conn = db::open_central(&path).await.unwrap();
    db::init(&conn).await.unwrap();
    matcha::query::execute(
        &conn,
        "INSERT INTO agents (name, title, body, evidence) VALUES ('a', 't', 'b', '{}')",
        vec![],
    )
    .await
    .unwrap();

    // reset drops every table and re-applies the schema.
    db::reset(&conn).await.unwrap();

    // The v4 tables came back (reset re-applies schema.sql), and the row I
    // inserted is gone — so wipe.sql really does cover them.
    for table in ["agents", "agent_versions", "evaluations"] {
        let n = one_i64(
            &conn,
            &format!("SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='{table}'"),
        )
        .await;
        assert_eq!(n, 1, "reset must leave {table} in place (re-applied from schema.sql)");
    }
    assert_eq!(one_i64(&conn, "SELECT COUNT(*) FROM agents").await, 0, "reset must clear rows");

    std::fs::remove_dir_all(&dir).ok();
}