// skills add/list/history/update/supersede/render tests against a temp central db.

use matcha::db;
use matcha::skill;

fn temp_db() -> std::path::PathBuf {
    let dir = std::env::temp_dir().join({
        let base = std::env::temp_dir().join(format!("matcha_skill_test_{}_{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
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
    dir.join("matcha.db")
}

#[tokio::test(flavor = "current_thread")]
async fn add_and_list() {
    let path = temp_db();
    let conn = db::open_central(&path).await.unwrap();
    db::init(&conn).await.unwrap();

    let f1 = skill::add(&conn, "skill-1", "title-1", "body-1", "{\"file\":\"a.md\",\"line\":1}", "active", None).await.unwrap();
    let f2 = skill::add(&conn, "skill-2", "title-2", "body-2", "{\"file\":\"b.md\",\"line\":2}", "active", None).await.unwrap();
    assert_eq!(f1, 1);
    assert_eq!(f2, 2);

    // list active skills
    let active = skill::list(&conn, Some("active"), 10).await.unwrap();
    assert_eq!(active.len(), 2);
}

#[tokio::test(flavor = "current_thread")]
async fn add_duplicate_fails() {
    let path = temp_db();
    let conn = db::open_central(&path).await.unwrap();
    db::init(&conn).await.unwrap();
    let f1 = skill::add(&conn, "dup", "t1", "b1", "{}", "active", None).await.unwrap();
    assert_eq!(f1, 1);
    let err = skill::add(&conn, "dup", "t2", "b2", "{}", "active", None).await.unwrap_err();
    assert!(err.to_string().contains("already exists"));
}

#[tokio::test(flavor = "current_thread")]
async fn update_appends_version_log() {
    let path = temp_db();
    let conn = db::open_central(&path).await.unwrap();
    db::init(&conn).await.unwrap();

    let id = skill::add(&conn, "iter", "v1 title", "v1 body", "{\"file\":\"a\"}", "active", None).await.unwrap();
    let s = skill::history(&conn, id).await.unwrap().unwrap();
    assert_eq!(s.current_version, 1);

    let new = skill::update(&conn, id, "v2 title", "v2 body", "{\"file\":\"b\"}").await.unwrap();
    assert_eq!(new, 2);

    let s2 = skill::history(&conn, id).await.unwrap().unwrap();
    assert_eq!(s2.current_version, 2);
    assert_eq!(s2.title, "v2 title");

    let versions = skill::versions(&conn, id).await.unwrap();
    assert_eq!(versions.len(), 2);
    assert_eq!(versions[0].version, 1);
    assert_eq!(versions[1].version, 2);
    assert_eq!(versions[0].title, "v1 title");
    assert_eq!(versions[1].title, "v2 title");
    // log_ids distinct (UUIDv7)
    assert_ne!(versions[0].log_id, versions[1].log_id);
    assert!(version_is_uuidv7(&versions[0].log_id));
}

/// The version bump and the version-log insert are ONE unit (the same
/// contract `agent update` upholds): a failure in the log INSERT must roll
/// back the bump, never leave a current_version with no history row behind
/// it. A trigger aborts the INSERT mid-transaction — a real constraint
/// failure on a real write, not a mock.
#[tokio::test(flavor = "current_thread")]
async fn update_is_atomic_between_bump_and_log() {
    let path = temp_db();
    let conn = db::open_central(&path).await.unwrap();
    db::init(&conn).await.unwrap();

    let id = skill::add(&conn, "atomic", "v1 title", "v1 body", "{\"file\":\"a\"}", "active", None)
        .await
        .unwrap();

    matcha::query::execute(
        &conn,
        "CREATE TRIGGER block_log BEFORE INSERT ON skill_versions \
         BEGIN SELECT RAISE(ABORT, 'injected log failure'); END",
        vec![],
    )
    .await
    .expect("CREATE TRIGGER must be supported");

    let err = skill::update(&conn, id, "v2 title", "v2 body", "{\"file\":\"b\"}")
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("injected log failure"),
        "the trigger failure must surface: {err}"
    );

    // The bump rolled back: still v1, log unchanged.
    let s = skill::history(&conn, id).await.unwrap().unwrap();
    assert_eq!(s.current_version, 1, "a failed update must not bump the version");
    assert_eq!(s.body, "v1 body", "the body must not change");
    let versions = skill::versions(&conn, id).await.unwrap();
    assert_eq!(versions.len(), 1, "the log must keep only v1");

    // The trigger comes off, and the update now lands whole.
    matcha::query::execute(&conn, "DROP TRIGGER block_log", vec![])
        .await
        .unwrap();
    let v = skill::update(&conn, id, "v2 title", "v2 body", "{\"file\":\"b\"}")
        .await
        .unwrap();
    assert_eq!(v, 2);
    let versions = skill::versions(&conn, id).await.unwrap();
    assert_eq!(versions.len(), 2, "the successful update appends its log row");
    assert_eq!(versions[1].version, 2);
    assert_eq!(versions[1].title, "v2 title");
}

#[tokio::test(flavor = "current_thread")]
async fn supersede_chain() {
    let path = temp_db();
    let conn = db::open_central(&path).await.unwrap();
    db::init(&conn).await.unwrap();

    let s1 = skill::add(&conn, "chain-1", "t", "b", "{}", "active", None).await.unwrap();
    let s2 = skill::add(&conn, "chain-2", "t2", "b2", "{}", "active", None).await.unwrap();
    skill::supersede(&conn, s1, s2, "superseded").await.unwrap();

    // supersede nonexistent superseded_by must fail
    let err = skill::supersede(&conn, s1, 999, "superseded").await.unwrap_err();
    assert!(err.to_string().contains("not found"));

    // superseded chain from s1
    let chain = skill::superseded_chain(&conn, s1).await.unwrap();
    assert_eq!(chain.len(), 2);
    assert_eq!(chain[0].id, s1);
    assert_eq!(chain[1].id, s2);

    // invalid status must fail
    let err = skill::supersede(&conn, s2, s1, "bogus").await.unwrap_err();
    assert!(err.to_string().contains("status"));
}

#[tokio::test(flavor = "current_thread")]
async fn render_is_deterministic() {
    let path = temp_db();
    let conn = db::open_central(&path).await.unwrap();
    db::init(&conn).await.unwrap();

    let id = skill::add(&conn, "render", "render title", "render body", "{\"file\":\"a\"}", "active", None).await.unwrap();
    let versions = skill::versions(&conn, id).await.unwrap();
    let s = skill::history(&conn, id).await.unwrap().unwrap();
    let md = skill::render_skill_md(&s, &versions);
    assert!(md.contains("name: render"));
    assert!(md.contains("render title"));
    assert!(md.contains("Version log (UUIDv7)"));
    assert!(md.contains("log "));
    assert!(md.contains("**Status:** active"));

    // render twice: same output (deterministic)
    let md2 = skill::render_skill_md(&s, &versions);
    assert_eq!(md, md2);
}

fn version_is_uuidv7(log_id: &str) -> bool {
    // UUIDv7 layout: xxxxxxxx-xxxx-7xxx-xxxx-xxxxxxxxxxxx
    // version digit is the first character of the third part.
    if log_id.len() != 36 {
        return false;
    }
    let parts: Vec<&str> = log_id.split('-').collect();
    if parts.len() != 5 {
        return false;
    }
    let ver_part = parts[2];
    if ver_part.len() != 4 {
        return false;
    }
    ver_part.starts_with('7')
}
