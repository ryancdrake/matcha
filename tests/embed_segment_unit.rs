// Embedding-provider segment tests: config resolution, binding stamp/guard,
// and the store→recall roundtrip. These run WITHOUT the bundled model (the
// model load is skipped when provider = none), so they are hermetic.
//
// Env-var tests share the process environment, so they hold a mutex to avoid
// leaking MATCHA_CONFIG / MATCHA_EMBED_* into each other.

use matcha::config::{self, Provider};
use matcha::db;

static ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn temp_dir(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join({
        let base = std::env::temp_dir().join(format!("matcha_seg_{}_{}_{tag}", std::process::id(), std::time::SystemTime::now() .duration_since(std::time::UNIX_EPOCH) .unwrap() .as_nanos()));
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

fn temp_db(name: &str) -> std::path::PathBuf {
    temp_dir(name).join(format!("{name}.db"))
}

fn temp_config(name: &str) -> std::path::PathBuf {
    temp_dir(name).join(format!("{name}.toml"))
}

/// Config precedence: env beats file beats defaults.
#[tokio::test(flavor = "current_thread")]
async fn config_precedence() {
    let _guard = ENV_LOCK.lock().await;
    let cfg_path = temp_config("precedence");
    std::fs::write(
        &cfg_path,
        "[embed]\nprovider = \"http\"\nurl = \"http://file/v1\"\nmodel = \"file-model\"\n",
    )
    .unwrap();
    std::env::set_var("MATCHA_CONFIG", &cfg_path);
    std::env::remove_var("MATCHA_EMBED_PROVIDER");
    std::env::remove_var("MATCHA_EMBED_URL");
    std::env::remove_var("MATCHA_EMBED_MODEL");

    // File config resolves.
    let cfg = config::EmbedConfig::resolve(std::path::Path::new("/unused")).unwrap();
    assert_eq!(cfg.provider, Provider::Http);
    assert_eq!(cfg.url, "http://file/v1");
    assert_eq!(cfg.model, "file-model");

    // Env overrides file.
    std::env::set_var("MATCHA_EMBED_PROVIDER", "none");
    let cfg = config::EmbedConfig::resolve(std::path::Path::new("/unused")).unwrap();
    assert_eq!(cfg.provider, Provider::None);
    std::env::remove_var("MATCHA_EMBED_PROVIDER");

    // Unknown provider errors.
    std::env::set_var("MATCHA_EMBED_PROVIDER", "bogus");
    let err = config::EmbedConfig::resolve(std::path::Path::new("/unused")).unwrap_err();
    assert!(err.to_string().contains("unknown embed provider"));
    std::env::remove_var("MATCHA_EMBED_PROVIDER");
    std::env::remove_var("MATCHA_CONFIG");
}

/// http provider requires url + model.
#[tokio::test(flavor = "current_thread")]
async fn http_requires_url_and_model() {
    let _guard = ENV_LOCK.lock().await;
    let cfg_path = temp_config("httpreq");
    std::fs::write(&cfg_path, "[embed]\nprovider = \"http\"\n").unwrap();
    std::env::set_var("MATCHA_CONFIG", &cfg_path);
    std::env::remove_var("MATCHA_EMBED_URL");
    std::env::remove_var("MATCHA_EMBED_MODEL");
    let err = config::EmbedConfig::resolve(std::path::Path::new("/unused")).unwrap_err();
    assert!(err.to_string().contains("requires a url"));
    std::env::set_var("MATCHA_EMBED_URL", "http://x/v1");
    let err = config::EmbedConfig::resolve(std::path::Path::new("/unused")).unwrap_err();
    assert!(err.to_string().contains("requires a model"));
    std::env::remove_var("MATCHA_CONFIG");
    std::env::remove_var("MATCHA_EMBED_URL");
}

/// Binding: stamp on init, reject a contradicting config, accept a matching one.
#[tokio::test(flavor = "current_thread")]
async fn binding_stamp_and_guard() {
    let _guard = ENV_LOCK.lock().await;
    let path = temp_db("binding");
    let _ = std::fs::remove_file(&path);
    let cfg_path = temp_config("binding");
    std::fs::write(&cfg_path, "[embed]\nprovider = \"none\"\n").unwrap();
    std::env::set_var("MATCHA_CONFIG", &cfg_path);
    std::env::set_var("MATCHA_EMBED_PROVIDER", "none");

    let conn = db::open_central(&path).await.unwrap();
    db::init(&conn).await.unwrap();

    // Stamped as none.
    let b = config::db_binding(&conn).await.unwrap().unwrap();
    assert_eq!(b.provider, "none");

    // A bundled config now contradicts → error.
    std::env::set_var("MATCHA_EMBED_PROVIDER", "bundled");
    let cfg = config::EmbedConfig::resolve(&path).unwrap();
    let err = config::ensure_binding(&conn, &cfg).await.unwrap_err();
    assert!(err.to_string().contains("incomparable"), "got: {err}");

    // Matching config → ok.
    std::env::set_var("MATCHA_EMBED_PROVIDER", "none");
    let cfg = config::EmbedConfig::resolve(&path).unwrap();
    config::ensure_binding(&conn, &cfg).await.unwrap();

    std::env::remove_var("MATCHA_CONFIG");
    std::env::remove_var("MATCHA_EMBED_PROVIDER");
}

/// Migrations: schema_version is stamped and re-running init is safe.
#[tokio::test(flavor = "current_thread")]
async fn migration_version_stamped() {
    let _guard = ENV_LOCK.lock().await;
    let path = temp_db("migration");
    let _ = std::fs::remove_file(&path);
    let cfg_path = temp_config("migration");
    std::fs::write(&cfg_path, "[embed]\nprovider = \"none\"\n").unwrap();
    std::env::set_var("MATCHA_CONFIG", &cfg_path);
    std::env::set_var("MATCHA_EMBED_PROVIDER", "none");

    let conn = db::open_central(&path).await.unwrap();
    db::init(&conn).await.unwrap();
    db::init(&conn).await.unwrap(); // idempotent re-run

    let rows = matcha::query::query(
        &conn,
        "SELECT value FROM meta WHERE key = 'schema_version'",
        vec![],
        |row| matcha::row::col_text(row, 0),
    )
    .await
    .unwrap();
    assert_eq!(rows.len(), 1);
    // The point of the double-init above: re-running init is idempotent and
    // leaves the stamp exact. (migrate_unit checks the stamp on a fresh db;
    // this one checks it survives a second init.)
    assert_eq!(rows[0], matcha::config::SCHEMA_VERSION.to_string(), "stamp after double init");

    std::env::remove_var("MATCHA_CONFIG");
    std::env::remove_var("MATCHA_EMBED_PROVIDER");
}

/// store→recall roundtrip with provider = none (LIKE fallback, no model).
///
/// Drives the REAL recall command through the binary: an earlier version of
/// this test ran its own inline LIKE query and asserted on that, which tested
/// turso's LIKE and nothing about recall()'s fallback branch. A broken
/// fallback in src passed silently (the audit's SABOTAGE-S10 proof case).
#[tokio::test(flavor = "current_thread")]
async fn store_recall_roundtrip_none_provider() {
    let _guard = ENV_LOCK.lock().await;
    let dir = temp_dir("roundtrip");
    let path = dir.join("roundtrip.db");
    let cfg_path = dir.join("roundtrip.toml");
    std::fs::write(&cfg_path, "[embed]\nprovider = \"none\"\n").unwrap();

    // Schema first (a fresh db has no tables), then seed through the real
    // remember command (prints "remembered N"), then recall through the real
    // command and assert on its stdout.
    let init = std::process::Command::new(bin())
        .env("MATCHA_DB", &path)
        .env("MATCHA_CONFIG", &cfg_path)
        .env("MATCHA_EMBED_PROVIDER", "none")
        .env_remove("MATCHA_EMBED_URL")
        .env_remove("MATCHA_EMBED_MODEL")
        .arg("init")
        .output()
        .expect("run init");
    assert!(init.status.success(), "init failed: {}", String::from_utf8_lossy(&init.stderr));

    let seed = std::process::Command::new(bin())
        .env("MATCHA_DB", &path)
        .env("MATCHA_CONFIG", &cfg_path)
        .env("MATCHA_EMBED_PROVIDER", "none")
        .env_remove("MATCHA_EMBED_URL")
        .env_remove("MATCHA_EMBED_MODEL")
        .args(["remember", "--category", "insight", "--project", "proj",
               "the retention path uses content hash"])
        .output()
        .expect("run remember");
    assert!(seed.status.success(), "remember failed: {}", String::from_utf8_lossy(&seed.stderr));
    let seed_out = String::from_utf8_lossy(&seed.stdout);
    assert!(seed_out.starts_with("remembered "), "remember must print its id: {seed_out}");

    let out = std::process::Command::new(bin())
        .env("MATCHA_DB", &path)
        .env("MATCHA_CONFIG", &cfg_path)
        .env("MATCHA_EMBED_PROVIDER", "none")
        .env_remove("MATCHA_EMBED_URL")
        .env_remove("MATCHA_EMBED_MODEL")
        .args(["recall", "--k", "5", "content hash"])
        .output()
        .expect("run recall");
    assert!(out.status.success(), "recall failed: {}", String::from_utf8_lossy(&out.stderr));
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.contains("the retention path uses content hash"),
        "recall's LIKE fallback must find the seeded row under provider=none, got:\n{text}"
    );

    std::fs::remove_dir_all(&dir).ok();
}

fn bin() -> String {
    std::env::var("CARGO_BIN_EXE_matcha").unwrap_or_else(|_| "target/release/matcha".into())
}
