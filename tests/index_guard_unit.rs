// Index root-safety guard: `matcha index` must refuse to walk a home
// directory, `/`, or a non-project tree into the memory db. The danger is
// silent: project_root() falls back to cwd when no .git is found, so
// `cd ~ && matcha index` used to sweep the entire home directory.
//
// Hermetic: temp dbs, provider=none, no real tree is ever indexed — the
// guard fires before any read or write.

use std::path::PathBuf;
use std::process::Command;

fn bin() -> String {
    std::env::var("CARGO_BIN_EXE_matcha").unwrap_or_else(|_| "target/release/matcha".into())
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join({
        let base = std::env::temp_dir().join(format!("matcha_guard_{}_{}_{tag}", std::process::id(), std::time::SystemTime::now() .duration_since(std::time::UNIX_EPOCH) .unwrap() .as_nanos()));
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

/// A hermetic env: temp db, provider none, MATCHA_ROOT cleared.
fn hermetic(db: &std::path::Path) -> Command {
    let mut cmd = Command::new(bin());
    cmd.env("MATCHA_DB", db)
        .env("MATCHA_CONFIG", "/nonexistent.toml")
        .env("MATCHA_EMBED_PROVIDER", "none")
        .env_remove("MATCHA_ROOT")
        .env_remove("MATCHA_PROJECT_DB");
    cmd
}

/// The home directory (and `/`) must be refused, whether inferred from cwd or
/// passed explicitly as --root.
#[test]
fn refuses_home_and_root() {
    let home = std::env::var("HOME").expect("HOME set");
    let db = temp_dir("db").join("matcha.db");
    hermetic(&db).arg("init").output().expect("init");

    // cd ~ && matcha index (no --root): the exact danger case.
    let out = hermetic(&db)
        .current_dir(&home)
        .args(["index"])
        .output()
        .expect("run index at ~");
    assert!(!out.status.success(), "index at ~ must fail");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("refusing"), "expected a refusal, got: {err}");

    // Explicit --root ~ must also be refused (defense in depth).
    let out = hermetic(&db)
        .args(["index", "--root", &home])
        .output()
        .expect("run index --root ~");
    assert!(!out.status.success(), "index --root ~ must fail");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("refusing"), "expected a refusal, got: {err}");

    // `/` is never a project.
    let out = hermetic(&db)
        .args(["index", "--root", "/"])
        .output()
        .expect("run index --root /");
    assert!(!out.status.success(), "index --root / must fail");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("refusing"), "expected a refusal, got: {err}");
}

/// A non-project directory (no .git anywhere up the tree) is refused unless an
/// explicit --root points at it — that is the deliberate escape hatch.
#[test]
fn refuses_non_project_and_allows_explicit_root() {
    let dir = temp_dir("noproj");
    let db = dir.join("matcha.db");
    hermetic(&db).arg("init").output().expect("init");

    // A plain temp dir (no .git): the guard must refuse.
    let out = hermetic(&db)
        .current_dir(&dir)
        .args(["index"])
        .output()
        .expect("run index in non-project dir");
    assert!(!out.status.success(), "index in a non-project dir must fail");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("refusing"), "expected a refusal, got: {err}");

    // Same dir, but an explicit --root makes it a deliberate choice: allowed.
    let proj = dir.join("proj");
    std::fs::create_dir_all(proj.join("src")).unwrap();
    std::fs::write(proj.join("src/widget.rs"), "pub struct Widget;\n").unwrap();
    let out = hermetic(&db)
        .current_dir(&dir)
        .args(["index", "--root", proj.to_str().unwrap()])
        .output()
        .expect("run index --root proj");
    assert!(out.status.success(), "explicit --root must be allowed: {}", String::from_utf8_lossy(&out.stderr));
    let ok = String::from_utf8_lossy(&out.stdout);
    assert!(ok.contains("indexed"), "expected index output, got: {ok}");
}

/// MATCHA_ROOT pins the index regardless of cwd: an agent running from a
/// scratch directory still targets its project, and the guard applies to the
/// resolved root.
#[test]
fn matcha_root_env_pins_the_project() {
    let dir = temp_dir("envroot");
    let db = dir.join("matcha.db");
    hermetic(&db).arg("init").output().expect("init");

    let proj = dir.join("proj");
    std::fs::create_dir_all(proj.join("src")).unwrap();
    std::fs::write(proj.join("src/widget.rs"), "pub struct Widget;\n").unwrap();

    // cwd is a non-project dir; MATCHA_ROOT points at the project.
    let out = hermetic(&db)
        .env("MATCHA_ROOT", &proj)
        .current_dir(&dir)
        .args(["index"])
        .output()
        .expect("run index with MATCHA_ROOT");
    assert!(out.status.success(), "MATCHA_ROOT must pin the root: {}", String::from_utf8_lossy(&out.stderr));

    // An explicit MATCHA_ROOT to a plain dir is a deliberate choice: allowed
    // (the guard only blocks the filesystem roots and sensitive dirs).
    let out = hermetic(&db)
        .env("MATCHA_ROOT", &dir)
        .current_dir(&dir)
        .args(["index"])
        .output()
        .expect("run index with plain MATCHA_ROOT");
    assert!(out.status.success(), "explicit MATCHA_ROOT must be allowed: {}", String::from_utf8_lossy(&out.stderr));
}
