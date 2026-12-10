// Hindsight import tests: the idempotence key, the malformed --limit
// rejection, and the end-to-end import against a mock Hindsight API.
//
// The mock is a std TcpListener that answers the two endpoints the importer
// hits (/memories/list and /pages/tree + /pages/<id>) — no server process,
// no network dependency beyond loopback. Tests are hermetic: provider=none,
// temp db, and each test sets its own HINDSIGHT_API_URL.

use matcha::db;

static ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn temp_dir(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join({
        let base = std::env::temp_dir().join(format!("matcha_hindsight_{}_{}_{tag}", std::process::id(), std::time::SystemTime::now() .duration_since(std::time::UNIX_EPOCH) .unwrap() .as_nanos()));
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
    std::fs::write(dir.join("config.toml"), "[embed]\nprovider = \"none\"\n").unwrap();
    dir
}

async fn fresh(tag: &str) -> (std::path::PathBuf, turso::Connection) {
    let _g = ENV_LOCK.lock().await;
    let dir = temp_dir(tag);
    std::env::set_var("MATCHA_CONFIG", dir.join("config.toml"));
    std::env::set_var("MATCHA_EMBED_PROVIDER", "none");
    std::env::remove_var("MATCHA_EMBED_URL");
    std::env::remove_var("MATCHA_EMBED_MODEL");
    let path = dir.join("matcha.db");
    std::env::set_var("MATCHA_DB", &path);
    let conn = db::open_central(&path).await.unwrap();
    db::init(&conn).await.unwrap();
    (dir, conn)
}

/// Minimal mock Hindsight API: answers /memories/list with `memories`
/// (a paginated list of items, honoring offset), /pages/tree with `tree`,
/// /pages/<id> with `pages[id]`, anything else 404.
struct MockHindsight {
    port: u16,
    shutdown: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl MockHindsight {
    fn start(
        memories: Vec<serde_json::Value>,
        tree: serde_json::Value,
        pages: serde_json::Value,
    ) -> MockHindsight {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let shutdown = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let sh = shutdown.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                if sh.load(std::sync::atomic::Ordering::Relaxed) {
                    break;
                }
                let Ok(mut stream) = stream else { break };
                let mem = memories.clone();
                let tree = tree.clone();
                let pages = pages.clone();
                std::thread::spawn(move || {
                    use std::io::{BufRead, Write};
                    let mut reader = std::io::BufReader::new(&stream);
                    let mut line = String::new();
                    if reader.read_line(&mut line).is_err() {
                        return;
                    }
                    // "GET /v1/default/banks/<bank>/memories/list?limit=200&offset=N HTTP/1.1"
                    let path = line
                        .split_whitespace()
                        .nth(1)
                        .unwrap_or("/")
                        .to_string();
                    let body = if path.contains("/memories/list") {
                        // Honor offset: paginate the item list like a real
                        // server, so the importer's loop terminates on an
                        // empty page.
                        let offset = path
                            .split("offset=")
                            .nth(1)
                            .and_then(|s| s.split('&').next())
                            .and_then(|s| s.parse::<usize>().ok())
                            .unwrap_or(0);
                        let limit = path
                            .split("limit=")
                            .nth(1)
                            .and_then(|s| s.split('&').next())
                            .and_then(|s| s.parse::<usize>().ok())
                            .unwrap_or(200);
                        let page: Vec<serde_json::Value> = mem
                            .iter()
                            .skip(offset)
                            .take(limit)
                            .cloned()
                            .collect();
                        serde_json::json!({
                            "items": page,
                            "total": mem.len(),
                            "limit": limit,
                            "offset": offset,
                        })
                        .to_string()
                    } else if path.contains("/pages/tree") {
                        tree.to_string()
                    } else if let Some(id) = path.strip_prefix("/v1/default/banks/") {
                        // /pages/<id> — look the id up in the pages object.
                        let id = id.trim_start_matches("pages/").split('?').next().unwrap_or("");
                        pages
                            .get(id)
                            .cloned()
                            .unwrap_or_else(|| serde_json::json!({}))
                            .to_string()
                    } else {
                        pages.to_string()
                    };
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = stream.write_all(resp.as_bytes());
                    let _ = stream.flush();
                });
            }
        });
        MockHindsight { port, shutdown }
    }

    fn url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    fn stop(&self) {
        self.shutdown.store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

fn run_import(dir: &std::path::Path, args: &[&str]) -> std::process::Output {
    std::process::Command::new(matcha_bin())
        .args(["import", "hindsight"])
        .args(args)
        .env("MATCHA_CONFIG", dir.join("config.toml"))
        .env("MATCHA_DB", dir.join("matcha.db"))
        .env("MATCHA_EMBED_PROVIDER", "none")
        .output()
        .expect("run matcha import hindsight")
}

fn matcha_bin() -> String {
    std::env::var("CARGO_BIN_EXE_matcha").unwrap_or_else(|_| "target/release/matcha".into())
}

fn out_text(o: &std::process::Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

/// The whole import path against the mock: observations become memories with
/// the mapped category and the source marker; a page becomes a reference
/// entry; a re-run is a no-op (idempotence).
#[tokio::test(flavor = "current_thread")]
async fn import_roundtrip_and_idempotence() {
    // ENV_LOCK is held inside fresh() — locking here too would deadlock (the
    // tokio mutex is not reentrant).
    let (dir, conn) = fresh("roundtrip").await;
    let mock = MockHindsight::start(
        vec![
            serde_json::json!({"id": "obs-1", "text": "a decision was made", "fact_type": "world", "tags": ["knowledge:decision"]}),
            serde_json::json!({"id": "obs-2", "text": "a user fact", "fact_type": "world", "tags": []}),
            serde_json::json!({"id": "obs-3", "text": "   ", "fact_type": "world", "tags": []}),
        ],
        serde_json::json!({
            "roots": [
                {"kind": "page", "id": "p1", "name": "Page One", "children": []}
            ]
        }),
        serde_json::json!({ "p1": {"body": "the body text"} }),
    );

    let out = run_import(
        &dir,
        &[
            "--bank", "bankA",
            "--url", &mock.url(),
            "--token", "tok",
        ],
    );
    mock.stop();
    let text = out_text(&out);
    assert!(out.status.success(), "import failed: {text}");
    assert!(text.contains("observations: 2 imported"), "{text}");
    assert!(text.contains("pages: 1 imported"), "{text}");

    // The rows landed, with the mapped categories and the source markers.
    let mems = matcha::query::query(
        &conn,
        "SELECT category, project, source FROM memories ORDER BY id",
        vec![],
        |row| {
            Ok((
                matcha::row::col_text(row, 0)?,
                matcha::row::col_text(row, 1)?,
                matcha::row::col_text(row, 2)?,
            ))
        },
    )
    .await
    .unwrap();
    assert_eq!(mems.len(), 2, "the blank observation must be skipped");
    assert_eq!(mems[0].0, "insight", "knowledge:decision maps to insight");
    assert_eq!(mems[0].1, "bankA", "project = bank name");
    assert!(mems[0].2.contains("\"ref_id\":\"obs-1\""), "{:?}", mems[0].2);
    assert_eq!(mems[1].0, "discovery", "world falls back to discovery");

    let entries = matcha::query::query(
        &conn,
        "SELECT kind, title, tags, metadata FROM entries",
        vec![],
        |row| {
            Ok((
                matcha::row::col_text(row, 0)?,
                matcha::row::col_text(row, 1)?,
                matcha::row::col_text(row, 2)?,
                matcha::row::col_text(row, 3)?,
            ))
        },
    )
    .await
    .unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].0, "reference");
    assert_eq!(entries[0].1, "Page One");
    assert_eq!(entries[0].2, "page,migrated");
    assert!(entries[0].3.contains("\"ref_id\":\"p1\""), "{:?}", entries[0].3);
    drop(conn);

    // Re-run: a no-op. Every row is skipped by (bank, ref_id).
    let mock2 = MockHindsight::start(
        vec![
            serde_json::json!({"id": "obs-1", "text": "a decision was made", "fact_type": "world", "tags": ["knowledge:decision"]}),
            serde_json::json!({"id": "obs-2", "text": "a user fact", "fact_type": "world", "tags": []}),
        ],
        serde_json::json!({ "roots": [] }),
        serde_json::json!({}),
    );
    let out2 = run_import(&dir, &["--bank", "bankA", "--url", &mock2.url(), "--token", "tok"]);
    mock2.stop();
    let text2 = out_text(&out2);
    assert!(out2.status.success(), "re-run failed: {text2}");
    assert!(
        text2.contains("observations: 0 imported, 2 already present"),
        "the re-run must be a no-op: {text2}"
    );

    std::fs::remove_dir_all(&dir).ok();
}

/// Idempotence is keyed on (bank, ref_id): the same ref_id in a different bank
/// is a NEW row, not a skip. This is the collision the old ref_id-only key
/// swallowed.
#[tokio::test(flavor = "current_thread")]
async fn same_ref_id_in_another_bank_is_a_new_row() {
    // ENV_LOCK is held inside fresh() — locking here too would deadlock (the
    // tokio mutex is not reentrant).
    let (dir, conn) = fresh("bankkey").await;
    // Pre-seed a memory that looks like it came from bankA/obs-1.
    matcha::query::execute(
        &conn,
        "INSERT INTO memories (category, content, project, source) \
         VALUES ('insight', 'from bankA', 'bankA', '{\"source\":\"hindsight\",\"bank\":\"bankA\",\"ref_id\":\"obs-1\"}')",
        vec![],
    )
    .await
    .unwrap();

    // Import the SAME ref_id from a DIFFERENT bank: must import, not skip.
    let mock = MockHindsight::start(
        vec![serde_json::json!({"id": "obs-1", "text": "bank B says the same thing", "fact_type": "world", "tags": []})],
        serde_json::json!({ "roots": [] }),
        serde_json::json!({}),
    );
    let out = run_import(&dir, &["--bank", "bankB", "--url", &mock.url(), "--token", "tok"]);
    mock.stop();
    let text = out_text(&out);
    assert!(out.status.success(), "import failed: {text}");
    assert!(
        text.contains("observations: 1 imported"),
        "bank B's obs-1 must import as a new row: {text}"
    );

    let n = matcha::query::query(
        &conn,
        "SELECT COUNT(*) FROM memories WHERE project = 'bankB'",
        vec![],
        |row| matcha::row::col_i64(row, 0),
    )
    .await
    .unwrap()
    .into_iter()
    .next()
    .unwrap_or(0);
    assert_eq!(n, 1, "bank B must have its own row");
    drop(conn);

    std::fs::remove_dir_all(&dir).ok();
}

/// A malformed --limit must be an error naming the flag, not a silent
/// fallback to "0 = all" (which would import the entire bank).
#[tokio::test(flavor = "current_thread")]
async fn malformed_limit_is_an_error() {
    // ENV_LOCK is held inside fresh() — locking here too would deadlock (the
    // tokio mutex is not reentrant).
    let (dir, _conn) = fresh("badlimit").await;
    let out = run_import(&dir, &["--bank", "bankA", "--limit", "abc"]);
    let text = out_text(&out);
    assert!(!out.status.success(), "a malformed --limit must fail: {text}");
    assert!(
        text.contains("--limit"),
        "the error must name the flag: {text}"
    );
    // The db must be untouched: no rows.
    let conn = db::open_central(&dir.join("matcha.db")).await.unwrap();
    let n = matcha::query::query(
        &conn,
        "SELECT COUNT(*) FROM memories",
        vec![],
        |row| matcha::row::col_i64(row, 0),
    )
    .await
    .unwrap()
    .into_iter()
    .next()
    .unwrap_or(0);
    assert_eq!(n, 0, "a rejected --limit must import nothing");
    drop(conn);

    std::fs::remove_dir_all(&dir).ok();
}

/// A server that ignores `offset` and returns the same page forever must not
/// hang the import: the reported `total` caps the walk. This is the exact
/// shape that hung a real import against a misbehaving server (the loop only
/// terminated on an empty page, which never came).
#[tokio::test(flavor = "current_thread")]
async fn broken_pagination_server_does_not_hang_the_import() {
    // ENV_LOCK is held inside fresh() — locking here too would deadlock (the
    // tokio mutex is not reentrant).
    let (dir, _conn) = fresh("brokenpage").await;
    // A listener that answers /memories/list with the SAME non-empty page for
    // every offset, but reports total=3. Without the total guard the import
    // would fetch page after page forever.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let shutdown = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let sh = shutdown.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            if sh.load(std::sync::atomic::Ordering::Relaxed) {
                break;
            }
            let Ok(mut stream) = stream else { break };
            std::thread::spawn(move || {
                use std::io::{BufRead, Write};
                let mut reader = std::io::BufReader::new(&stream);
                let mut line = String::new();
                if reader.read_line(&mut line).is_err() {
                    return;
                }
                // Always the same page, ignoring offset.
                let body = serde_json::json!({
                    "items": [
                        {"id": "obs-1", "text": "same page every time", "fact_type": "world", "tags": []}
                    ],
                    "total": 3,
                    "limit": 200,
                    "offset": 0,
                })
                .to_string();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.flush();
            });
        }
    });

    let out = run_import(&dir, &["--bank", "bankA", "--url", &format!("http://127.0.0.1:{port}")]);
    shutdown.store(true, std::sync::atomic::Ordering::Relaxed);
    let text = out_text(&out);
    assert!(out.status.success(), "the import must finish, not hang: {text}");
    // The observed page is imported once (the ref_id dedup handles the rest);
    // the key assertion is that the process EXITED.
    assert!(text.contains("observations:"), "{text}");
    drop(_conn);

    std::fs::remove_dir_all(&dir).ok();
}