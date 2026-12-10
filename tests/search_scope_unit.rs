// Search scoping: `matcha search` must never bleed entries from another
// project into a query. The central db holds every project's rows, so the
// project filter is the isolation boundary — without it, one project's
// entries surface in another's search (the verified bleed this guards).
//
// Hermetic: temp db, provider=none (LIKE fallback path, no model), real
// binary, isolated cwd via MATCHA_ROOT-free git fixtures.

use std::path::PathBuf;
use std::process::Command;

fn bin() -> String {
    std::env::var("CARGO_BIN_EXE_matcha").unwrap_or_else(|_| "target/release/matcha".into())
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join({
        let base = std::env::temp_dir().join(format!("matcha_scope_{}_{}_{tag}", std::process::id(), std::time::SystemTime::now() .duration_since(std::time::UNIX_EPOCH) .unwrap() .as_nanos()));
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

/// A git repo fixture (so project_for resolves to the repo's name).
fn repo(tag: &str) -> PathBuf {
    let dir = temp_dir(tag);
    let st = Command::new("git")
        .args(["init", "-q", "-b", "main"])
        .current_dir(&dir)
        .status()
        .expect("git available");
    assert!(st.success());
    dir
}

fn run(cwd: &std::path::Path, db: &std::path::Path, args: &[&str]) -> String {
    let out = Command::new(bin())
        .args(args)
        .current_dir(cwd)
        .env("MATCHA_DB", db)
        .env("MATCHA_CONFIG", "/nonexistent.toml")
        .env("MATCHA_EMBED_PROVIDER", "none")
        .env_remove("MATCHA_ROOT")
        .env_remove("MATCHA_PROJECT_DB")
        .output()
        .expect("run matcha");
    assert!(out.status.success(), "matcha {} failed: {}", args.join(" "), String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).to_string()
}

/// Two projects in one central db: a search from project A must return only
/// A's entries, never B's — and the other direction too.
#[test]
fn search_does_not_bleed_across_projects() {
    let a = repo("projA");
    let b = repo("projB");
    let db = temp_dir("db").join("matcha.db");

    // Init + one entry per project, both containing the shared token "widget".
    run(&a, &db, &["init"]);
    run(&a, &db, &["store", "--kind", "reference", "--title", "A widget note", "alpha-only widget detail"]);
    run(&b, &db, &["store", "--kind", "reference", "--title", "B widget note", "beta-only widget detail"]);

    // From A: the alpha entry, never the beta one.
    let out = run(&a, &db, &["search", "widget"]);
    assert!(out.contains("alpha-only"), "A's own entry must surface: {out}");
    assert!(!out.contains("beta-only"), "B's entry must NOT bleed into A: {out}");

    // From B: the beta entry, never the alpha one.
    let out = run(&b, &db, &["search", "widget"]);
    assert!(out.contains("beta-only"), "B's own entry must surface: {out}");
    assert!(!out.contains("alpha-only"), "A's entry must NOT bleed into B: {out}");
}

/// --project overrides the cwd-derived project: query another project's
/// entries explicitly (the escape hatch for cross-project inspection).
/// Storage uses explicit --project names so the assertion is deterministic
/// (the cwd-derived name is the random temp-dir basename).
#[test]
fn project_flag_targets_another_project() {
    // Build the two projects by NAME (store --project), not by cwd: the
    // fixture repos have random temp-dir names, and the contract under test
    // is the --project override, which must work regardless of what the
    // cwd resolves to.
    let a = repo("projA2");
    let db = temp_dir("db2").join("matcha.db");

    run(&a, &db, &["init"]);
    run(&a, &db, &["store", "--project", "alpha", "--kind", "reference", "--title", "A note", "gamma widget"]);
    run(&a, &db, &["store", "--project", "beta", "--kind", "reference", "--title", "B note", "delta widget"]);

    // From any cwd, explicitly targeting "beta": beta's entry, not alpha's.
    let out = run(&a, &db, &["search", "--project", "beta", "widget"]);
    assert!(out.contains("delta widget"), "targeted project must surface: {out}");
    assert!(!out.contains("gamma"), "alpha's entry must not leak via --project: {out}");

    // And the default (no --project) resolves to the cwd's project and sees
    // neither: the fixture repo is not named alpha or beta. This is the
    // scoping contract — a search never falls back to "everything".
    let out = run(&a, &db, &["search", "widget"]);
    assert!(out.contains("(no results)"), "unscoped search must not see other projects: {out}");
}
