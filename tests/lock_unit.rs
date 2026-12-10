// Open-time lock retry: turso takes a non-blocking file lock at open and the
// busy_timeout set after connect does NOT cover it, so a second process
// opening the same db while the first holds the lock fails immediately.
// matcha is daemon-free (short-lived processes, hooks concurrent with
// foreground commands), so open_unbound retries the lock with backoff.
// These tests pin the retry predicate and prove concurrent opens succeed.

use std::path::PathBuf;
use matcha::db;

fn temp_db(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join({
        let base = std::env::temp_dir().join(format!("matcha_lock_{}_{}_{tag}", std::process::id(), std::time::SystemTime::now() .duration_since(std::time::UNIX_EPOCH) .unwrap() .as_nanos()));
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
    dir.join("memory.db")
}

#[test]
fn locking_error_predicate() {
    // The two shapes turso surfaces for the open-time lock (LimboError::
    // LockingError routed through the generic Error variant).
    assert!(db::is_locking("Locking error: Failed locking file. File is locked by another process"));
    assert!(db::is_locking("Failed locking file. File is locked by another process"));
    // Anything else must NOT retry (corruption, missing schema, etc.).
    assert!(!db::is_locking("no such table: entries"));
    assert!(!db::is_locking("database disk image is malformed"));
    assert!(!db::is_locking(""));
}

#[tokio::test(flavor = "current_thread")]
async fn concurrent_opens_all_succeed() {
    // Spawn N processes that open the same db at once and write; with the
    // retry in place every open eventually acquires the lock and succeeds.
    // Without it, the non-blocking open fails immediately under contention.
    let path = temp_db("concurrent");
    let bin = std::env::var("CARGO_BIN_EXE_matcha").unwrap_or_else(|_| "target/release/matcha".into());

    // Initialize first (single process, no contention).
    let init = std::process::Command::new(&bin)
        .args(["init"])
        .env("MATCHA_DB", &path)
        .env("MATCHA_CONFIG", "/nonexistent.toml")
        .env("MATCHA_EMBED_PROVIDER", "none")
        .output()
        .unwrap();
    assert!(init.status.success(), "init failed");

    // Fire 6 concurrent writers; each must exit 0.
    let mut children = Vec::new();
    for i in 0..6 {
        let child = std::process::Command::new(&bin)
            .args([
                "query",
                &format!(
                    "INSERT INTO entries (kind, title, content, tags, project) VALUES ('reference', 'row-{i}', 'concurrent open test row {i}', '', 'lockproj')"
                ),
            ])
            .env("MATCHA_DB", &path)
            .env("MATCHA_CONFIG", "/nonexistent.toml")
            .env("MATCHA_EMBED_PROVIDER", "none")
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        children.push(child);
    }
    let mut failures = 0;
    for child in children {
        let out = child.wait_with_output().unwrap();
        if !out.status.success() {
            failures += 1;
            eprintln!("child failed: {}", String::from_utf8_lossy(&out.stderr));
        }
    }
    assert_eq!(failures, 0, "{failures}/6 concurrent opens failed");

    // All 6 rows present.
    let count = std::process::Command::new(&bin)
        .args(["query", "SELECT COUNT(*) FROM entries WHERE project = 'lockproj'"])
        .env("MATCHA_DB", &path)
        .env("MATCHA_CONFIG", "/nonexistent.toml")
        .env("MATCHA_EMBED_PROVIDER", "none")
        .output()
        .unwrap();
    let n: i64 = String::from_utf8_lossy(&count.stdout).trim().parse().unwrap_or(-1);
    assert_eq!(n, 6, "expected 6 rows, got {n}");

    std::fs::remove_dir_all(path.parent().unwrap()).ok();
}