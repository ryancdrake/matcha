// The subagent-API contract (the agentctx pattern): a subagent records
// through the CLI, captures the printed id, and the parent verifies by id
// lookup. Every write command prints its row id; `task start`'s attribution
// flags make the row attributable to a named agent; `status` is the read
// side that groups in-flight work by that agent.
//
// This is the real consumer path, not a re-implementation: every step runs
// the actual binary against a temp db, exactly as an orchestrator would.

use std::process::Command;

fn bin() -> String {
    std::env::var("CARGO_BIN_EXE_matcha").unwrap_or_else(|_| "target/release/matcha".into())
}

/// A hermetic environment: temp config (provider=none, no model download),
/// temp db, and a scratch cwd so project inference doesn't pick up the repo
/// under test. Returns (db, config, cwd).
fn hermetic(tag: &str) -> (std::path::PathBuf, std::path::PathBuf, std::path::PathBuf) {
    let dir = std::env::temp_dir().join({
        let base = std::env::temp_dir().join(format!("matcha_subapi_{}_{}_{tag}", std::process::id(), std::time::SystemTime::now() .duration_since(std::time::UNIX_EPOCH) .unwrap() .as_nanos()));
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
    let cfg = dir.join("config.toml");
    std::fs::write(&cfg, "[embed]\nprovider = \"none\"\n").unwrap();
    let db = dir.join("matcha.db");
    let cwd = dir.join("work");
    std::fs::create_dir_all(&cwd).unwrap();
    (db, cfg, cwd)
}

/// Run matcha in the hermetic env. `project` pins the write scope so the
/// test doesn't depend on the scratch dir's inferred name.
fn run(
    db: &std::path::Path,
    cfg: &std::path::Path,
    cwd: &std::path::Path,
    args: &[&str],
) -> std::process::Output {
    let mut cmd = Command::new(bin());
    cmd.current_dir(cwd);
    cmd.env("MATCHA_DB", db);
    cmd.env("MATCHA_CONFIG", cfg);
    cmd.env_remove("MATCHA_EMBED_URL");
    cmd.env_remove("MATCHA_EMBED_MODEL");
    cmd.args(args);
    cmd.output().expect("run matcha")
}

/// The first whitespace-separated token that is a number: the id a write
/// command prints. `stored 42` → "42"; `task 7 started` → "7".
fn printed_id(stdout: &str) -> String {
    stdout
        .split_whitespace()
        .find(|t| t.parse::<i64>().is_ok())
        .unwrap_or_else(|| panic!("no id in write output: {stdout:?}"))
        .to_string()
}

#[test]
fn subagent_records_then_parent_verifies_by_id() {
    let (db, cfg, cwd) = hermetic("flow");

    // 1. init (once per db).
    let init = run(&db, &cfg, &cwd, &["init"]);
    assert!(init.status.success(), "init failed: {}", String::from_utf8_lossy(&init.stderr));

    // 2. A subagent records through every write command. Each must print its
    //    id — that is the contract the orchestrator verifies against.
    let entry = run(&db, &cfg, &cwd, &[
        "store", "--kind", "decision", "--title", "subapi entry",
        "--project", "subapiproj", "the subagent's decision",
    ]);
    assert!(entry.status.success(), "store failed: {}", String::from_utf8_lossy(&entry.stderr));
    let entry_id = printed_id(&String::from_utf8_lossy(&entry.stdout));

    let mem = run(&db, &cfg, &cwd, &[
        "remember", "--category", "insight", "--project", "subapiproj",
        "the subagent's lesson",
    ]);
    assert!(mem.status.success(), "remember failed: {}", String::from_utf8_lossy(&mem.stderr));
    let mem_id = printed_id(&String::from_utf8_lossy(&mem.stdout));

    let finding = run(&db, &cfg, &cwd, &[
        "finding", "add", "--title", "subapi finding", "--body", "b",
        "--evidence", "{\"file\":\"x.rs\",\"line\":1}", "--project", "subapiproj",
    ]);
    assert!(finding.status.success(), "finding add failed: {}", String::from_utf8_lossy(&finding.stderr));
    let finding_id = printed_id(&String::from_utf8_lossy(&finding.stdout));

    let task = run(&db, &cfg, &cwd, &[
        "task", "start", "the subagent's work item",
        "--agent", "explorer", "--session", "ses-subapi", "--project", "subapiproj",
    ]);
    assert!(task.status.success(), "task start failed: {}", String::from_utf8_lossy(&task.stderr));
    let task_id = printed_id(&String::from_utf8_lossy(&task.stdout));

    // 3. The parent verifies each by id lookup. `query` is the escape hatch;
    //    the WHERE id = <printed> shape is the whole point: the id the write
    //    command printed must select exactly that row.
    for (table, id, expect) in [
        ("entries", &entry_id, "the subagent's decision"),
        ("memories", &mem_id, "the subagent's lesson"),
        ("findings", &finding_id, "subapi finding"),
        ("tasks", &task_id, "the subagent's work item"),
    ] {
        let col = match table {
            "entries" => "content",
            "memories" => "content",
            "findings" => "title",
            _ => "description",
        };
        let out = run(&db, &cfg, &cwd, &[
            "query", &format!("SELECT {col} FROM {table} WHERE id = {id}"),
        ]);
        assert!(out.status.success(), "query {table} {id} failed: {}", String::from_utf8_lossy(&out.stderr));
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(text.contains(expect), "id lookup {table} {id} must return {expect:?}, got:\n{text}");
    }

    // 4. The read side: `status` groups the task by its attributed agent.
    let status = run(&db, &cfg, &cwd, &["status", "--project", "subapiproj", "--agent", "explorer"]);
    assert!(status.status.success(), "status failed: {}", String::from_utf8_lossy(&status.stderr));
    let text = String::from_utf8_lossy(&status.stdout);
    assert!(text.contains("@explorer"), "status must group by agent:\n{text}");
    assert!(text.contains(&format!("[{task_id}]")), "status must show the task id:\n{text}");
    assert!(text.contains("the subagent's work item"), "status must show the task:\n{text}");

    std::fs::remove_dir_all(hermetic_dir(&db)).ok();
}

/// The directory holding the temp db (for cleanup).
fn hermetic_dir(db: &std::path::Path) -> std::path::PathBuf {
    db.parent().unwrap().to_path_buf()
}