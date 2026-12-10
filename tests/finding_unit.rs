// findings add/supersede/history/chain tests against a temp central db.

use matcha::db;
use matcha::finding;

fn temp_db() -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "matcha_finding_{}_{}_{:?}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos(),
        std::thread::current().id()
    ));
    dir.join("matcha.db")
}

#[tokio::test(flavor = "current_thread")]
async fn add_and_recall() {
    let path = temp_db();
    let conn = db::open_central(&path).await.unwrap();
    db::init(&conn).await.unwrap();

    // add two findings
    let f1 = finding::add(&conn, "proj", "title-1", "body-1", "{\"file\":\"a.rs\",\"line\":1}", "active", None).await.unwrap();
    let f2 = finding::add(&conn, "proj", "title-2", "body-2", "{\"file\":\"b.rs\",\"line\":2}", "active", None).await.unwrap();
    assert_eq!(f1, 1);
    assert_eq!(f2, 2);

    // supersede f1 by f2
    finding::supersede(&conn, f1, f2, "superseded").await.unwrap();

    // recall should exclude superseded f1
    let active = finding::list(&conn, Some("active"), Some("proj"), 10).await.unwrap();
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].id, f2);

    // history chain: f1 -> f2
    let chain = finding::superseded_chain(&conn, f1).await.unwrap();
    assert_eq!(chain.len(), 2);
    assert_eq!(chain[0].id, f1);
    assert_eq!(chain[1].id, f2);

    // supersede nonexistent superseded_by must fail
    let err = finding::supersede(&conn, f2, 999, "superseded").await.unwrap_err();
    assert!(err.to_string().contains("not found"));

    // A cross-project supersede is refused: chains must stay within one
    // project, or one project's chain would leak into another's recall.
    let other = finding::add(&conn, "other-proj", "t3", "b3", "{\"file\":\"c.rs\"}", "active", None).await.unwrap();
    let err = finding::supersede(&conn, f1, other, "superseded").await.unwrap_err();
    assert!(
        err.to_string().contains("cannot be superseded"),
        "a cross-project chain must be refused: {err}"
    );
    // And the same-project supersede still works after that refusal.
    finding::supersede(&conn, f1, f2, "superseded").await.unwrap();

    // invalid status must fail
    let err = finding::add(&conn, "proj", "t", "b", "{}", "bogus", None).await.unwrap_err();
    assert!(err.to_string().contains("status"));

    // invalid evidence JSON must fail
    let err = finding::add(&conn, "proj", "t", "b", "not-json", "active", None).await.unwrap_err();
    assert!(err.to_string().contains("JSON"));
}

/// The task lifecycle through the REAL command: start → done → status gone
/// from the in-progress set. An earlier version inserted/updated with raw SQL
/// and asserted on its own rows, which tested turso and nothing about
/// `task start`/`task done` (no tasks module exists — the SQL lives inline in
/// task_cmd.rs). Driven through the binary so the command path, attribution
/// flags and output shape are all covered. Seeding goes through the binary too:
/// turso locks the db file per-process, so the test must not hold a connection
/// while a subprocess opens the same db.
#[tokio::test(flavor = "current_thread")]
async fn task_lifecycle() {
    let dir = std::env::temp_dir().join({
        let base = std::env::temp_dir().join(format!("matcha_task_{}_{}", std::process::id(), std::time::SystemTime::now() .duration_since(std::time::UNIX_EPOCH) .unwrap() .as_nanos()));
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
    let path = dir.join("matcha.db");

    let q = |args: &[&str]| {
        std::process::Command::new(std::env::var("CARGO_BIN_EXE_matcha").unwrap_or_else(|_| "target/release/matcha".into()))
            .args(args)
            .env("MATCHA_DB", &path)
            .env("MATCHA_CONFIG", "/nonexistent.toml")
            .env("MATCHA_EMBED_PROVIDER", "none")
            .output()
            .unwrap()
    };
    assert!(q(&["init"]).status.success());

    // task start prints "task N started" and records the attribution flags.
    let start = q(&["task", "start", "do the thing", "--tags", "todo", "--priority", "2",
                    "--agent", "explorer", "--session", "ses1", "--project", "proj"]);
    assert!(start.status.success(), "task start failed: {}", String::from_utf8_lossy(&start.stderr));
    let out = String::from_utf8_lossy(&start.stdout);
    let id: i64 = out.split_whitespace().nth(1).unwrap().parse().expect("task id");
    assert_eq!(out.trim(), format!("task {id} started"));

    // The row carries the attribution.
    let row = q(&["query", &format!("SELECT status, agent, session_id, tags, priority FROM tasks WHERE id = {id}")]);
    let text = String::from_utf8_lossy(&row.stdout);
    assert!(text.contains("in_progress | explorer | ses1 | todo | 2"), "attribution: {text}");

    // task done closes it and stamps finished_at.
    let done = q(&["task", "done", &id.to_string()]);
    assert!(done.status.success(), "task done failed: {}", String::from_utf8_lossy(&done.stderr));
    let out = String::from_utf8_lossy(&done.stdout);
    assert!(out.trim().starts_with(&format!("task {id} ")), "done output: {out}");
    let row = q(&["query", &format!("SELECT status FROM tasks WHERE id = {id}")]);
    assert!(String::from_utf8_lossy(&row.stdout).contains("completed"));

    // status no longer shows it (read side of the lifecycle).
    let status = q(&["status", "--project", "proj"]);
    let text = String::from_utf8_lossy(&status.stdout);
    assert!(!text.contains("do the thing"), "completed task must leave status:\n{text}");

    // task done on a nonexistent id fails loudly.
    let missing = q(&["task", "done", "9999"]);
    assert!(!missing.status.success(), "done on missing id must fail");

    std::fs::remove_dir_all(&dir).ok();
}

#[tokio::test(flavor = "current_thread")]
async fn query_cli_rows() {
    // The query escape hatch's CLI path: rows printed " | "-joined, one per
    // line; empty results print "(no rows)". Driven through the binary so arg
    // parsing and the output shape are covered too. Seeding also goes through
    // the binary: turso local mode locks the db file per-process, so the test
    // must not hold a connection while a subprocess opens the same db.
    let dir = std::env::temp_dir().join(format!(
        "matcha_qcli_{}_{}_{:?}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos(),
        std::thread::current().id()
    ));
    let path = dir.join("matcha.db");

    let q = |args: &[&str]| {
        std::process::Command::new(std::env::var("CARGO_BIN_EXE_matcha").unwrap_or_else(|_| "target/release/matcha".into()))
            .args(args)
            .env("MATCHA_DB", &path)
            .env("MATCHA_CONFIG", "/nonexistent.toml")
            .env("MATCHA_EMBED_PROVIDER", "none")
            .output()
            .unwrap()
    };
    let init = q(&["init"]);
    assert!(init.status.success(), "init failed: {}", String::from_utf8_lossy(&init.stderr));
    let seed = q(&["query", "INSERT INTO entries (kind, title, content, tags, project) VALUES ('reference', 't1', 'c1', '', 'proj')"]);
    assert!(seed.status.success(), "seed failed: {}", String::from_utf8_lossy(&seed.stderr));

    let out = q(&["query", "SELECT title, kind FROM entries"]);
    assert!(out.status.success(), "query failed: {}", String::from_utf8_lossy(&out.stderr));
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("t1 | reference"), "row shape: {text}");

    // Empty result set → the honest marker.
    let out = q(&["query", "SELECT title FROM entries WHERE title = 'nope'"]);
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("(no rows)"), "empty result: {text}");

    std::fs::remove_dir_all(&dir).ok();
}

#[tokio::test(flavor = "current_thread")]
async fn page_smoke() {
    let path = temp_db();
    let conn = db::open_central(&path).await.unwrap();
    db::init(&conn).await.unwrap();
    matcha::db::ensure_project(&conn, "proj", "/somewhere").await.unwrap();

    // Seed one row of each kind the page renders, so the assertions check
    // the page actually carries content — not just its headers.
    matcha::finding::add(&conn, "proj", "page-finding", "finding body", "{\"file\":\"x.rs\"}", "active", None).await.unwrap();
    matcha::query::execute(&conn, "INSERT INTO tasks (description, project, tags, priority) VALUES ('page-task', 'proj', 'wip', 0)", vec![]).await.unwrap();
    matcha::query::execute(&conn, "INSERT INTO entries (kind, title, content, tags, project) VALUES ('decision', 'page-entry', 'entry body', '', 'proj')", vec![]).await.unwrap();

    let out = matcha::page::build_page(&conn, "proj", 10, 5, 5).await.unwrap();
    // Headers the page promises.
    for header in ["# matcha", "## Active findings", "## Work in flight", "## Recent entries"] {
        assert!(out.contains(header), "missing {header:?} in:\n{out}");
    }
    // The seeded rows must actually appear.
    assert!(out.contains("page-finding"), "finding missing:\n{out}");
    assert!(out.contains("page-task"), "task missing:\n{out}");
    assert!(out.contains("page-entry"), "entry missing:\n{out}");
}
