// In-project storage tests: the db-resolution order (explicit env →
// in-project `.matcha/memory.db` → central) and the opt-in semantics.
// Hermetic: every db is a temp file; the cwd is moved into a temp git repo
// so `project_root` resolves deterministically.

use matcha::{config, db};

static ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// A temp dir that is also a git repo (so project_root stops there).
fn temp_repo(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join({
        let base = std::env::temp_dir().join(format!("matcha_store_{}_{}_{tag}", std::process::id(), std::time::SystemTime::now() .duration_since(std::time::UNIX_EPOCH) .unwrap() .as_nanos()));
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
    std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(&dir)
        .status()
        .ok();
    // Resolve the temp dir: macOS hands out /var/folders/... (a symlink) but
    // a process's cwd comes back canonicalized (/private/var/...), so path
    // comparisons in the tests must be against the canonical form.
    dir.canonicalize().unwrap()
}

fn clear_env() {
    std::env::remove_var("MATCHA_PROJECT_DB");
    std::env::remove_var("MATCHA_DB");
    std::env::remove_var("MATCHA_CONFIG");
    std::env::set_var("MATCHA_EMBED_PROVIDER", "none");
}

#[tokio::test(flavor = "current_thread")]
async fn central_is_default() {
    let _g = ENV_LOCK.lock().await;
    clear_env();
    let repo = temp_repo("central");
    std::env::set_var("MATCHA_DB", repo.join("central.db"));
    // No .matcha/ dir and no MATCHA_PROJECT_DB → central (the MATCHA_DB we set).
    let p = config::central_path();
    assert_eq!(p, repo.join("central.db"), "expected central db, got {p:?}");
    assert!(config::project_db_path().is_none(), "no .matcha dir → no project db");
    std::fs::remove_dir_all(&repo).ok();
}

#[tokio::test(flavor = "current_thread")]
async fn project_db_when_matcha_dir_exists() {
    let _g = ENV_LOCK.lock().await;
    clear_env();
    let repo = temp_repo("proj");
    std::env::set_var("MATCHA_DB", repo.join("central.db"));
    // Opt in: create .matcha/ in the repo root.
    std::fs::create_dir_all(repo.join(".matcha")).unwrap();
    // central_path must resolve from cwd, so move there.
    let prev = std::env::current_dir().unwrap();
    std::env::set_current_dir(&repo).unwrap();

    let p = config::central_path();
    assert_eq!(
        p,
        repo.join(".matcha").join("memory.db"),
        "expected in-project db, got {p:?}"
    );
    assert!(config::project_db_path().is_some());

    // init creates the db file inside .matcha/.
    let conn = db::open_central(&p).await.unwrap();
    db::init(&conn).await.unwrap();
    assert!(repo.join(".matcha").join("memory.db").exists());

    std::env::set_current_dir(prev).unwrap();
    std::fs::remove_dir_all(&repo).ok();
}

#[tokio::test(flavor = "current_thread")]
async fn explicit_project_db_wins() {
    let _g = ENV_LOCK.lock().await;
    clear_env();
    let repo = temp_repo("explicit");
    std::env::set_var("MATCHA_DB", repo.join("central.db"));
    std::fs::create_dir_all(repo.join(".matcha")).unwrap();
    let explicit = repo.join("elsewhere.db");
    std::env::set_var("MATCHA_PROJECT_DB", &explicit);
    let prev = std::env::current_dir().unwrap();
    std::env::set_current_dir(&repo).unwrap();

    let p = config::central_path();
    assert_eq!(p, explicit, "MATCHA_PROJECT_DB must win over in-project, got {p:?}");

    std::env::set_current_dir(prev).unwrap();
    std::fs::remove_dir_all(&repo).ok();
}

#[tokio::test(flavor = "current_thread")]
async fn project_db_is_isolated_from_central() {
    let _g = ENV_LOCK.lock().await;
    clear_env();
    let repo = temp_repo("isolate");
    let central = repo.join("central.db");
    std::env::set_var("MATCHA_DB", &central);
    std::fs::create_dir_all(repo.join(".matcha")).unwrap();
    let prev = std::env::current_dir().unwrap();
    std::env::set_current_dir(&repo).unwrap();

    // Write to the project db.
    let proj = config::central_path();
    let conn = db::open_central(&proj).await.unwrap();
    db::init(&conn).await.unwrap();
    db::ensure_project(&conn, "projonly", "").await.unwrap();

    // The central db must NOT have the project row.
    let cconn = db::open_central(&central).await.unwrap();
    db::init(&cconn).await.unwrap();
    let n: i64 = matcha::query::query(
        &cconn,
        "SELECT COUNT(*) FROM projects WHERE name = 'projonly'",
        vec![],
        |row| matcha::row::col_i64(row, 0),
    )
    .await
    .unwrap()[0];
    assert_eq!(n, 0, "project db write leaked into central");

    std::env::set_current_dir(prev).unwrap();
    std::fs::remove_dir_all(&repo).ok();
}
