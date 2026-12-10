// Embedding sidecar tests: schema self-heal, seed → promote roundtrip,
// orphan pruning, and the forget cleanup. Hermetic: provider = none (no
// model load) plus hand-inserted vectors for the promote path.

use matcha::config::{self, Provider};
use matcha::db;
use matcha::{query, sidecar};

static ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn temp_dir(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join({
        let base = std::env::temp_dir().join(format!("matcha_sidecar_{}_{}_{tag}", std::process::id(), std::time::SystemTime::now() .duration_since(std::time::UNIX_EPOCH) .unwrap() .as_nanos()));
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

/// A fake 384-dim vector JSON (the bundled dim). Values are arbitrary but
/// consistent so distance comparisons are deterministic.
fn fake_vec(seed: f32) -> String {
    let v: Vec<f32> = (0..384).map(|i| seed + (i as f32) * 0.0001).collect();
    serde_json::to_string(&v).unwrap()
}

/// Insert one main-table row WITH a vector, record it in the sidecar under
/// the given identity. Returns the row id.
async fn seed_row(
    conn: &turso::Connection,
    entity: &str,
    text: &str,
    provider: &str,
    model: &str,
    dim: i64,
    vec_json: &str,
) -> i64 {
    let id = match entity {
        "entries" => {
            query::execute(
                conn,
                "INSERT INTO entries (kind, title, content, project, embedding) VALUES ('reference', ?1, ?2, 'proj', vector8(?3))",
                vec![turso::Value::Text(text.to_string()), turso::Value::Text(text.to_string()), turso::Value::Text(vec_json.to_string())],
            ).await.unwrap();
            conn.last_insert_rowid()
        }
        _ => panic!("unsupported entity {entity}"),
    };
    query::execute(
        conn,
        "INSERT INTO row_vecs (entity, row_id, provider, model, dim, embedding) VALUES (?1, ?2, ?3, ?4, ?5, vector8(?6))",
        vec![
            turso::Value::Text(entity.to_string()),
            turso::Value::Integer(id),
            turso::Value::Text(provider.to_string()),
            turso::Value::Text(model.to_string()),
            turso::Value::Integer(dim),
            turso::Value::Text(vec_json.to_string()),
        ],
    )
    .await
    .unwrap();
    id
}

/// init creates row_vecs; a stamped db's vectors get seeded into it.
#[tokio::test(flavor = "current_thread")]
async fn init_creates_and_seeds_sidecar() {
    let _guard = ENV_LOCK.lock().await;
    let path = temp_db("init_seed");
    let _ = std::fs::remove_file(&path);
    let cfg_path = temp_config("init_seed");
    std::fs::write(&cfg_path, "[embed]\nprovider = \"none\"\n").unwrap();
    std::env::set_var("MATCHA_CONFIG", &cfg_path);
    std::env::set_var("MATCHA_EMBED_PROVIDER", "none");

    // Simulate a pre-sidecar db: open WITHOUT the binding guard (the
    // migration path), create a minimal stamped schema, insert a vectorized
    // row — then run init_schema and expect the sidecar to exist and hold
    // the row's provenance.
    let conn = db::open_unbound(&path).await.unwrap();
    conn.execute("CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL)", turso::params![]).await.unwrap();
    config::stamp_binding(&conn, &config::EmbedConfig {
        provider: Provider::Bundled,
        url: String::new(),
        model: String::new(),
        dim: 0,
        key: String::new(),
        key_env: String::new(),
        dim_out: 384,
        db_path: path.clone(),
    }).await.unwrap();
    conn.execute(
        "CREATE TABLE entries (id INTEGER PRIMARY KEY, kind TEXT, title TEXT, content TEXT, tags TEXT, metadata TEXT, project TEXT, embedding F8_BLOB(384), created_at TEXT, updated_at TEXT)",
        turso::params![],
    ).await.unwrap();
    query::execute(
        &conn,
        "INSERT INTO entries (kind, title, content, project, embedding) VALUES ('reference', 't', 'c', 'proj', vector8(?1))",
        vec![turso::Value::Text(fake_vec(0.5))],
    ).await.unwrap();

    // init_schema: schema + migrations + self-heal (no binding check — the
    // stamp says bundled, the env says none; the self-heal must still run).
    db::init_schema(&conn).await.unwrap();

    let stats = sidecar::stats(&conn).await.unwrap();
    assert!(!stats.is_empty(), "sidecar should hold the seeded row");
    let total: usize = stats.iter().map(|s| s.3).sum();
    assert_eq!(total, 1, "exactly one sidecar row seeded, got {stats:?}");
    assert_eq!(stats[0].0, "bundled");
    assert_eq!(stats[0].2, 384);

    std::env::remove_var("MATCHA_CONFIG");
    std::env::remove_var("MATCHA_EMBED_PROVIDER");
}

/// promote restores a main-table vector from the sidecar under a different
/// identity — the SQL-side copy the provider-switch fast path relies on.
#[tokio::test(flavor = "current_thread")]
async fn promote_copies_sidecar_vector() {
    let _guard = ENV_LOCK.lock().await;
    let path = temp_db("promote");
    let _ = std::fs::remove_file(&path);
    let cfg_path = temp_config("promote");
    std::fs::write(&cfg_path, "[embed]\nprovider = \"none\"\n").unwrap();
    std::env::set_var("MATCHA_CONFIG", &cfg_path);
    std::env::set_var("MATCHA_EMBED_PROVIDER", "none");

    let conn = db::open_unbound(&path).await.unwrap();
    db::init(&conn).await.unwrap();

    // A row vectorized under a fake http identity, sidecar-recorded.
    let v = fake_vec(0.25);
    let id = seed_row(&conn, "entries", "promote me", "http", "test-model", 384, &v).await;

    // Wipe the main-table vector (simulating a provider switch that cleared it).
    query::execute(&conn, "UPDATE entries SET embedding = NULL WHERE id = ?1", vec![turso::Value::Integer(id)]).await.unwrap();
    let null_before: i64 = query::query(&conn, "SELECT COUNT(*) FROM entries WHERE embedding IS NULL", vec![], |row| matcha::row::col_i64(row, 0)).await.unwrap()[0];
    assert_eq!(null_before, 1);

    // Promote under the http identity: the vector comes back, byte-identical
    // in behaviour (same dim, same distance to itself = 0). The match is on
    // (entity, row, provider, model) — dim is the vector's true dim.
    let n = sidecar::promote_to_main(&conn, "http", "test-model").await.unwrap();
    assert_eq!(n, 1, "promote should restore 1 row");
    let d: f64 = query::query(
        &conn,
        "SELECT vector_distance_cos(embedding, vector8(?1)) FROM entries WHERE id = ?2",
        vec![turso::Value::Text(v.clone()), turso::Value::Integer(id)],
        |row| matcha::row::col_opt_f64(row, 0),
    ).await.unwrap()[0];
    assert!(d.abs() < 1e-6, "promoted vector should equal the original, d={d}");

    std::env::remove_var("MATCHA_CONFIG");
    std::env::remove_var("MATCHA_EMBED_PROVIDER");
}

/// prune_orphans drops sidecar rows whose main row was hard-deleted.
#[tokio::test(flavor = "current_thread")]
async fn orphan_pruning() {
    let _guard = ENV_LOCK.lock().await;
    let path = temp_db("orphans");
    let _ = std::fs::remove_file(&path);
    let cfg_path = temp_config("orphans");
    std::fs::write(&cfg_path, "[embed]\nprovider = \"none\"\n").unwrap();
    std::env::set_var("MATCHA_CONFIG", &cfg_path);
    std::env::set_var("MATCHA_EMBED_PROVIDER", "none");

    let conn = db::open_unbound(&path).await.unwrap();
    db::init(&conn).await.unwrap();

    let v = fake_vec(0.75);
    let id = seed_row(&conn, "entries", "orphan me", "bundled", config::BUNDLED_MODEL, 384, &v).await;
    // Hard-delete the main row (what `forget` does), leaving the sidecar row.
    query::execute(&conn, "DELETE FROM entries WHERE id = ?1", vec![turso::Value::Integer(id)]).await.unwrap();
    let before: i64 = query::query(&conn, "SELECT COUNT(*) FROM row_vecs", vec![], |row| matcha::row::col_i64(row, 0)).await.unwrap()[0];
    assert_eq!(before, 1);
    let pruned = sidecar::prune_orphans(&conn).await.unwrap();
    assert_eq!(pruned, 1);
    let after: i64 = query::query(&conn, "SELECT COUNT(*) FROM row_vecs", vec![], |row| matcha::row::col_i64(row, 0)).await.unwrap()[0];
    assert_eq!(after, 0);

    std::env::remove_var("MATCHA_CONFIG");
    std::env::remove_var("MATCHA_EMBED_PROVIDER");
}

/// record() is a no-op under provider = none and rejects unknown entities.
#[tokio::test(flavor = "current_thread")]
async fn record_identity_rules() {
    let _guard = ENV_LOCK.lock().await;
    let path = temp_db("record_rules");
    let _ = std::fs::remove_file(&path);
    let cfg_path = temp_config("record_rules");
    std::fs::write(&cfg_path, "[embed]\nprovider = \"none\"\n").unwrap();
    std::env::set_var("MATCHA_CONFIG", &cfg_path);
    std::env::set_var("MATCHA_EMBED_PROVIDER", "none");

    let conn = db::open_unbound(&path).await.unwrap();
    db::init(&conn).await.unwrap();

    let none_cfg = config::EmbedConfig::resolve(&path).unwrap();
    assert_eq!(none_cfg.provider, Provider::None);
    // none: no-op, no error, nothing recorded.
    sidecar::record(&conn, "entries", 1, &none_cfg, &fake_vec(0.1)).await.unwrap();
    let n: i64 = query::query(&conn, "SELECT COUNT(*) FROM row_vecs", vec![], |row| matcha::row::col_i64(row, 0)).await.unwrap()[0];
    assert_eq!(n, 0);
    // Unknown entity: hard error.
    let err = sidecar::record(&conn, "bogus", 1, &none_cfg, &fake_vec(0.1)).await.unwrap_err();
    assert!(err.to_string().contains("unknown entity"), "got: {err}");

    std::env::remove_var("MATCHA_CONFIG");
    std::env::remove_var("MATCHA_EMBED_PROVIDER");
}