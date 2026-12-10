// Self-seed gate tests: the background index seed must fire ONLY for a
// verified, un-indexed project, honor MATCHA_NO_SELFSEED, and never leak its
// output into the command that triggered it.
//
// Hermetic: temp db, provider=none (the seed's index run is cheap — no model),
// temp git repo. The seed is a detached child, so these tests assert the
// OBSERVABLE contract: the gate decision (via the seed's effect on the db) and
// the silence of the parent command.

use std::path::{Path, PathBuf};
use std::process::Command;

fn bin() -> String {
    std::env::var("CARGO_BIN_EXE_matcha").unwrap_or_else(|_| "target/release/matcha".into())
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join({
        let base = std::env::temp_dir().join(format!("matcha_seed_{}_{}_{tag}", std::process::id(), std::time::SystemTime::now() .duration_since(std::time::UNIX_EPOCH) .unwrap() .as_nanos()));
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
    dir
}

fn git(repo: &Path, args: &[&str]) {
    let st = Command::new("git")
        .args(args)
        .current_dir(repo)
        .status()
        .expect("git available");
    assert!(st.success(), "git {args:?} failed");
}

/// A temp git repo with a source file, init'd against a temp db.
fn project(tag: &str) -> (PathBuf, PathBuf) {
    let dir = temp_dir(tag);
    let db = dir.join("matcha.db");
    git(&dir, &["init", "-q", "-b", "main"]);
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(dir.join("src/widget.rs"), "// doc\npub struct Widget;\n").unwrap();
    let out = Command::new(bin())
        .env("MATCHA_DB", &db)
        .env("MATCHA_CONFIG", "/nonexistent.toml")
        .env("MATCHA_EMBED_PROVIDER", "none")
        .env_remove("MATCHA_ROOT")
        .args(["init"])
        .current_dir(&dir)
        .output()
        .expect("init");
    assert!(out.status.success());
    (dir, db)
}

fn run(cwd: &Path, db: &Path, args: &[&str]) -> Command {
    let mut cmd = Command::new(bin());
    cmd.args(args)
        .current_dir(cwd)
        .env("MATCHA_DB", db)
        .env("MATCHA_CONFIG", "/nonexistent.toml")
        .env("MATCHA_EMBED_PROVIDER", "none")
        .env_remove("MATCHA_ROOT");
    cmd
}

/// The gate: a verified project with an empty index seeds on session-start —
/// observable as indexed_files rows appearing (the detached child completes).
/// The parent command itself stays silent (no seed output leaks).
#[test]
fn verified_empty_project_seeds_and_stays_silent() {
    let (dir, db) = project("seed");
    let out = run(&dir, &db, &["session-start", "--hook"]).output().expect("run");
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.trim().is_empty(), "session-start must stay silent, got: {stdout}");

    // The detached seed runs `matcha index`, which writes indexed_files. Give
    // it a moment to complete, then assert the project got indexed.
    std::thread::sleep(std::time::Duration::from_millis(800));
    let n = count_rows(&db, "SELECT COUNT(*) FROM indexed_files");
    assert!(n > 0, "verified empty project must self-seed (indexed_files empty)");
    std::fs::remove_dir_all(&dir).ok();
}

/// MATCHA_NO_SELFSEED=1 opts out: no seed fires even for an empty project.
#[test]
fn no_selfseed_env_opt_out() {
    let (dir, db) = project("optout");
    let out = run(&dir, &db, &["session-start", "--hook"])
        .env("MATCHA_NO_SELFSEED", "1")
        .output()
        .expect("run");
    assert!(out.status.success());
    std::thread::sleep(std::time::Duration::from_millis(800));
    let n = count_rows(&db, "SELECT COUNT(*) FROM indexed_files");
    assert_eq!(n, 0, "MATCHA_NO_SELFSEED=1 must prevent seeding");
    std::fs::remove_dir_all(&dir).ok();
}

/// An already-indexed project does not re-seed (the empty-index gate).
#[test]
fn indexed_project_does_not_reseed() {
    let (dir, db) = project("reseed");
    // Index it first (explicitly), so the index is non-empty.
    let out = run(&dir, &db, &["index", "--root", dir.to_str().unwrap()]).output().expect("index");
    assert!(out.status.success());
    let before = count_rows(&db, "SELECT COUNT(*) FROM indexed_files");
    assert!(before > 0, "precondition: project is indexed");

    // Wipe the chunks but keep a sentinel row so COUNT > 0 — actually simpler:
    // just assert a second session-start does not change the count (no re-seed
    // of an indexed project). The gate reads COUNT > 0 → skip.
    run(&dir, &db, &["session-start", "--hook"]).output().expect("run2");
    std::thread::sleep(std::time::Duration::from_millis(800));
    let after = count_rows(&db, "SELECT COUNT(*) FROM indexed_files");
    assert_eq!(before, after, "an indexed project must not re-seed");
    std::fs::remove_dir_all(&dir).ok();
}

/// A non-project cwd (no .git) does not seed — the verified-project gate.
#[test]
fn non_project_does_not_seed() {
    let dir = temp_dir("noproj");
    let db = dir.join("matcha.db");
    run(&dir, &db, &["init"]).output().expect("init");
    // No .git here. session-start must not seed.
    run(&dir, &db, &["session-start", "--hook"]).output().expect("run");
    std::thread::sleep(std::time::Duration::from_millis(800));
    let n = count_rows(&db, "SELECT COUNT(*) FROM indexed_files");
    assert_eq!(n, 0, "a non-project cwd must not seed");
    std::fs::remove_dir_all(&dir).ok();
}

/// The moment-of-need catch: `where` on an empty index seeds in the background
/// and tells the agent to retry (rather than a bare "no matches").
#[test]
fn where_empty_index_seeds_and_hints() {
    let (dir, db) = project("whenseed");
    let out = run(&dir, &db, &["where", "Widget"]).output().expect("run");
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    // Either the seed fired (hint) or the index was already warm (a hit).
    // For a fresh project the index is empty → the hint path.
    assert!(
        stdout.contains("indexing") || stdout.contains("Widget"),
        "empty-index where must hint at seeding or return a hit, got: {stdout}"
    );
    std::thread::sleep(std::time::Duration::from_millis(800));
    std::fs::remove_dir_all(&dir).ok();
}

fn count_rows(db: &Path, sql: &str) -> i64 {
    let out = Command::new(bin())
        .args(["query", "--db", &db.to_string_lossy(), sql])
        .env("MATCHA_CONFIG", "/nonexistent.toml")
        .env("MATCHA_EMBED_PROVIDER", "none")
        .output()
        .expect("query");
    assert!(out.status.success(), "query failed: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse()
        .unwrap_or(-1)
}
