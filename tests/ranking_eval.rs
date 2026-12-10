// Ranking evaluation — measured recall quality of `search` and `where`
// against a seeded corpus. This is the eval the PLAN roadmap calls for:
// not "it feels right" but a number.
//
// Design: seed a fixed corpus of entries (title + content) and code chunks,
// then for a set of (query → relevant id) probes, run the REAL `matcha search
// command (embed, cosine-distance order, max_d gate) and
// measure:
//   - recall@k   — fraction of probes whose relevant row lands in top-k
//   - mrr        — mean reciprocal rank of the first relevant hit
//   - precision@k — relevant rows / k, averaged
//
// The corpus is small and hand-written so the expected ranking is obvious;
// the point is to catch regressions (a bad embed input, a wrong distance
// formula, a broken LIKE fallback), not to benchmark a production model.
//
// Hermetic: embed provider pinned to `none` would disable vectors, so this
// test uses the BUNDLED provider (model is cached under ~/.matcha/models)
// and skips itself if the model cannot load. No network.

use matcha::db;

static ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn temp_dir(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join({
        let base = std::env::temp_dir().join(format!("matcha_rank_{}_{}_{tag}", std::process::id(), std::time::SystemTime::now() .duration_since(std::time::UNIX_EPOCH) .unwrap() .as_nanos()));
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

/// One probe: a query and the set of entry ids that are relevant to it.
struct Probe {
    query: &'static str,
    relevant: Vec<i64>,
}

/// Seed the entries corpus. Returns (id, title) per row in seed order.
async fn seed_entries(conn: &turso::Connection, project: &str) -> Vec<(i64, &'static str)> {
    let rows = [
        ("decision", "Use WAL mode for the central database", "The central matcha database runs in WAL journal mode so short-lived CLI invocations can read while a writer holds the lock. MVCC was evaluated and rejected because WAL already gives us the concurrency we need without the complexity."),
        ("reference", "Turso F8_BLOB vector columns", "Turso stores embeddings as F8_BLOB columns. The vector8() function encodes a JSON float array into the blob format, and vector_distance_cos computes cosine distance between two encoded vectors."),
        ("decision", "Embedding provider binding stamp", "The database records which embedding provider and model produced its vectors in a meta table. A config that contradicts the stamp is a hard error, so vectors from different models are never silently mixed."),
        ("reference", "Tree-sitter code indexing", "matcha indexes source files with tree-sitter grammars, extracting functions, structs, and methods as chunks with signatures and doc comments. The where command merges vector hits and name hits with reciprocal rank fusion."),
        ("decision", "No daemon architecture", "matcha is daemon-free: every command is a short-lived process against the central database. There is no background service, no socket, no sync server. This keeps the install surface small and the failure mode boring."),
        ("reference", "Hindsight import mapping", "The hindsight import carries observations into memories and pages into entries. Vectors are not migrated; the active provider re-embeds the imported text. Idempotency is keyed on the source ref_id."),
    ];
    let mut ids = Vec::new();
    for (kind, title, content) in rows.iter() {
        let text = format!("{title}: {content}");
        let embedding = matcha::embed::embed_text(&text).ok();
        let sql = if embedding.is_some() {
            "INSERT INTO entries (kind, title, content, project, embedding) VALUES (?1, ?2, ?3, ?4, vector8(?5))"
        } else {
            "INSERT INTO entries (kind, title, content, project, embedding) VALUES (?1, ?2, ?3, ?4, NULL)"
        };
        let mut params: Vec<turso::Value> = vec![
            turso::Value::Text(kind.to_string()),
            turso::Value::Text(title.to_string()),
            turso::Value::Text(content.to_string()),
            turso::Value::Text(project.to_string()),
        ];
        if let Some(e) = &embedding {
            params.push(turso::Value::Text(e.clone()));
        }
        conn.execute(sql, params).await.unwrap();
        ids.push((conn.last_insert_rowid(), *title));
    }
    ids
}

/// Run the REAL `matcha search` for one query and return the ranked ids.
///
/// An earlier version of this function re-implemented the ranking SQL inline
/// ("Mirrors `matcha search` exactly" — it did not): it added a `project`
/// filter the real command does not have, dropped the LIKE fallback, and
/// returned empty on embed error. Those divergences let a broken `search`
/// (the audit's SABOTAGE-S10) pass this eval. Driving the binary exercises
/// the actual code path: embed, distance formula, max_d gate, output shape.
///
/// The db is seeded in-process (the test holds the only connection), so the
/// subprocess reads a committed db via MATCHA_DB. Output lines are
/// `[id] (kind, d=X.XXX) title`; ids are parsed in order.
fn rank(db: &std::path::Path, cfg: &std::path::Path, query: &str, k: usize, max_d: f64) -> Vec<i64> {
    let out = std::process::Command::new(bin())
        .env("MATCHA_DB", db)
        .env("MATCHA_CONFIG", cfg)
        .env("MATCHA_EMBED_PROVIDER", "bundled")
        .env_remove("MATCHA_EMBED_URL")
        .env_remove("MATCHA_EMBED_MODEL")
        .args(["search", "--project", "rankproj", "--k", &k.to_string(), "--max-d", &max_d.to_string(), query])
        .output()
        .expect("run matcha search");
    assert!(out.status.success(), "search failed: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| l.strip_prefix('['))
        .filter_map(|l| l.split(']').next())
        .filter_map(|id| id.parse::<i64>().ok())
        .collect()
}

fn bin() -> String {
    std::env::var("CARGO_BIN_EXE_matcha").unwrap_or_else(|_| "target/release/matcha".into())
}

#[tokio::test(flavor = "current_thread")]
async fn search_ranking_quality() {
    let _g = ENV_LOCK.lock().await;
    // Pin to the bundled provider; the model must be cached (no network). A
    // missing model means ranking is UNVERIFIED, so fail loudly rather than
    // skip quietly — a silent skip reads as a pass.
    std::env::set_var("MATCHA_CONFIG", temp_dir("cfg").join("config.toml"));
    std::env::set_var("MATCHA_EMBED_PROVIDER", "bundled");
    std::env::remove_var("MATCHA_EMBED_URL");
    std::env::remove_var("MATCHA_EMBED_MODEL");
    if let Err(e) = matcha::embed::embed_text("warmup") {
        panic!(
            "bundled embedding model unavailable — ranking quality is UNVERIFIED \
             (this test would otherwise pass silently). Model cache: \
             ~/.matcha/models. Cause: {e:#}"
        );
    }

    let dir = temp_dir("main");
    let db_path = dir.join("matcha.db");
    let cfg_path = dir.join("config.toml");
    std::fs::write(&cfg_path, "[embed]\nprovider = \"bundled\"\n").unwrap();
    std::env::set_var("MATCHA_DB", &db_path);
    let conn = db::open_central(&db_path).await.unwrap();
    db::init(&conn).await.unwrap();

    let project = "rankproj";
    let ids = seed_entries(&conn, project).await;
    // ids are 1-based in seed order.
    let by_title = |t: &str| ids.iter().find(|(_, title)| *title == t).map(|(id, _)| *id).unwrap();

    let probes = vec![
        Probe { query: "why is the database in write-ahead logging mode", relevant: vec![by_title("Use WAL mode for the central database")] },
        Probe { query: "how are embeddings stored in the database", relevant: vec![by_title("Turso F8_BLOB vector columns"), by_title("Embedding provider binding stamp")] },
        Probe { query: "what happens if the embedding config does not match the database", relevant: vec![by_title("Embedding provider binding stamp")] },
        Probe { query: "how does code indexing extract functions", relevant: vec![by_title("Tree-sitter code indexing")] },
        Probe { query: "is there a background service or daemon", relevant: vec![by_title("No daemon architecture")] },
        Probe { query: "how are hindsight memories migrated", relevant: vec![by_title("Hindsight import mapping")] },
    ];

    // Release the seeding connection before the subprocess reads the db:
    // turso locks the db file per-process at open.
    drop(conn);

    let k = 3;
    let max_d = 2.0;
    let mut recall_hits = 0;
    let mut rr_sum = 0.0;
    let mut prec_sum = 0.0;
    for p in &probes {
        let ranked = rank(&db_path, &cfg_path, p.query, k, max_d);
        let titles: Vec<&str> = ranked.iter().map(|id| ids.iter().find(|(i, _)| i == id).map(|(_, t)| *t).unwrap_or("?")).collect();
        println!("probe {:?} → {:?}", p.query, titles);
        // recall@k: any relevant row in top-k
        let hit = ranked.iter().any(|id| p.relevant.contains(id));
        if hit {
            recall_hits += 1;
        }
        // reciprocal rank of first relevant
        let rr = ranked
            .iter()
            .position(|id| p.relevant.contains(id))
            .map(|pos| 1.0 / (pos + 1) as f64)
            .unwrap_or(0.0);
        rr_sum += rr;
        // precision@k
        let rel_in_k = ranked.iter().filter(|id| p.relevant.contains(id)).count();
        prec_sum += rel_in_k as f64 / k as f64;
    }

    let n = probes.len() as f64;
    let recall = recall_hits as f64 / n;
    let mrr = rr_sum / n;
    let precision = prec_sum / n;

    println!("\n--- ranking evaluation (bundled all-MiniLM-L6-v2, {n} probes) ---");
    println!("recall@{k}    = {recall:.3}");
    println!("mrr          = {mrr:.3}");
    println!("precision@{k} = {precision:.3}");

    // Gate: a small hand-written corpus with distinct topics should rank
    // essentially perfectly. If this regresses, the embed input, the
    // distance formula, or the LIKE fallback broke.
    assert!(recall >= 0.95, "recall@{k} regressed: {recall:.3}");
    assert!(mrr >= 0.90, "mrr regressed: {mrr:.3}");

    std::fs::remove_dir_all(&dir).ok();
}
