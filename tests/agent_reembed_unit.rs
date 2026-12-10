// Agent re-embed coverage — its own test binary on purpose.
//
// `embed::config()` is a OnceLock resolved on first use, so the provider is
// fixed for the whole process. Every other agent test pins provider=none to
// stay hermetic, which means the re-embed branch in `agent::update` is never
// taken there. Putting this in its own binary lets it pin the bundled provider
// without fighting the rest of the suite.
//
// Why this matters: the embedding is bound as the LAST SQL parameter, so a
// wrong placeholder number is a runtime "Invalid vector type" rather than a
// compile error. With provider=none that branch is dead code as far as the
// tests are concerned.

use matcha::{agent, db};

#[tokio::test(flavor = "current_thread")]
async fn update_re_embeds_the_revised_persona() {
    // Pin the provider BEFORE anything resolves the config: OnceLock caches the
    // first resolution for the process.
    let dir = std::env::temp_dir().join({
        let base = std::env::temp_dir().join(format!("matcha_agent_reembed_{}_{}", std::process::id(), std::time::SystemTime::now() .duration_since(std::time::UNIX_EPOCH) .unwrap() .as_nanos()));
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
    std::fs::write(dir.join("config.toml"), "[embed]\nprovider = \"bundled\"\n").unwrap();
    std::env::set_var("MATCHA_CONFIG", dir.join("config.toml"));
    std::env::set_var("MATCHA_EMBED_PROVIDER", "bundled");
    std::env::remove_var("MATCHA_EMBED_URL");
    std::env::remove_var("MATCHA_EMBED_MODEL");

    // A missing model means this path is UNVERIFIED — fail loudly rather than
    // pass quietly.
    if let Err(e) = matcha::embed::embed_text("warmup") {
        panic!(
            "bundled embedding model unavailable — the agent re-embed path is \
             UNVERIFIED (this test would otherwise pass silently). Model cache: \
             ~/.matcha/models. Cause: {e:#}"
        );
    }

    let path = dir.join("matcha.db");
    std::env::set_var("MATCHA_DB", &path);
    let conn = db::open_central(&path).await.unwrap();
    db::init(&conn).await.unwrap();

    let id = agent::add(
        &conn,
        "reviewer",
        "Diff reviewer",
        "initial body",
        "evaluator",
        "",
        "{}",
        "",
        "subagent",
        "",
        0,
        None,
        "active",
        None,
    )
    .await
    .unwrap();

    // This call is the one that breaks on a wrong placeholder number.
    let v = agent::update(&conn, id, "", "revised body", "", "", "", "", "", "", 0)
        .await
        .expect("update with an embedding provider must succeed");
    assert_eq!(v, 2);

    // The row carries a vector, so the re-embed really happened and persisted.
    let n = matcha::query::query(
        &conn,
        "SELECT COUNT(*) FROM agents WHERE id = ?1 AND embedding IS NOT NULL",
        vec![turso::Value::Integer(id)],
        |row| matcha::row::col_i64(row, 0),
    )
    .await
    .unwrap()
    .into_iter()
    .next()
    .unwrap_or(0);
    assert_eq!(n, 1, "update must persist the re-embedded vector");

    std::fs::remove_dir_all(&dir).ok();
}