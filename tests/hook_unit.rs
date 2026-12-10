// Hook-path tests at the binary boundary: turn-end retention (the path the
// Hermes provider and OpenCode plugin drive) and `session-start --hook`'s
// static grounding shape. Hermetic: provider = none (no model load), temp db,
// temp config, cwd moved into a temp git repo with `.matcha/` so the
// in-project db is the resolved store and project identity is fixed.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

static ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn bin() -> String {
    std::env::var("CARGO_BIN_EXE_matcha").unwrap_or_else(|_| "target/release/matcha".into())
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join({
        let base = std::env::temp_dir().join(format!("matcha_hook_{}_{}_{tag}", std::process::id(), std::time::SystemTime::now() .duration_since(std::time::UNIX_EPOCH) .unwrap() .as_nanos()));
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
    std::process::Command::new("git")
        .args(args)
        .current_dir(repo)
        .status()
        .expect("git available");
}

/// A temp git repo (project identity = its dir name) that has opted into
/// in-project storage with a `.matcha/` dir.
fn repo(tag: &str) -> PathBuf {
    let dir = temp_dir(tag);
    git(&dir, &["init", "-q"]);
    std::fs::create_dir_all(dir.join(".matcha")).unwrap();
    dir
}

/// Run the binary with env pinned to an isolated config; `cwd` decides which
/// store resolves (in-project when the cwd's git root has `.matcha/`).
/// `provider` overrides the embed provider (default: none — hermetic, no
/// model load). The env var wins over the config file, so the vector test
/// passes "bundled" here.
fn run(cwd: &Path, cfg: &Path, args: &[&str], stdin: &str) -> std::process::Output {
    run_with_provider(cwd, cfg, "none", args, stdin)
}

fn run_with_provider(cwd: &Path, cfg: &Path, provider: &str, args: &[&str], stdin: &str) -> std::process::Output {
    let mut child = Command::new(bin())
        .args(args)
        .current_dir(cwd)
        .env("MATCHA_CONFIG", cfg)
        .env("MATCHA_EMBED_PROVIDER", provider)
        .env_remove("MATCHA_PROJECT_DB")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.as_mut().unwrap().write_all(stdin.as_bytes()).unwrap();
    child.wait_with_output().unwrap()
}

/// The in-project db for a repo fixture.
fn proj_db(r: &Path) -> PathBuf {
    r.join(".matcha").join("memory.db")
}

/// SQL against an explicit db via the query escape hatch (`--db` wins over env).
fn sql(db: &Path, stmt: &str) -> String {
    let out = Command::new(bin())
        .args(["query", "--db", &db.to_string_lossy(), stmt])
        .env("MATCHA_CONFIG", "/nonexistent.toml")
        .env("MATCHA_EMBED_PROVIDER", "none")
        .env_remove("MATCHA_PROJECT_DB")
        .current_dir(std::env::temp_dir())
        .output()
        .unwrap();
    assert!(out.status.success(), "sql failed ({stmt}): {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn count_entries(db: &Path, project: &str) -> i64 {
    sql(db, &format!("SELECT COUNT(*) FROM entries WHERE project = '{project}'"))
        .parse()
        .unwrap_or(-1)
}

#[tokio::test(flavor = "current_thread")]
async fn turn_end_retains_and_dedups() {
    let _g = ENV_LOCK.lock().await;
    let r = repo("retain");
    // Project identity = the repo dir's basename (what project_for resolves).
    let project = r.file_name().unwrap().to_str().unwrap().to_string();
    let cfg = temp_dir("retain_cfg");
    let cfg_path = cfg.join("config.toml");
    std::fs::write(&cfg_path, "[embed]\nprovider = \"none\"\n").unwrap();

    // init from inside the repo: the in-project db is the resolved store.
    // MATCHA_DB is deliberately absent — if anything resolved central instead,
    // it would write ~/.matcha/matcha.db and these asserts would fail.
    let out = run(&r, &cfg_path, &["init"], "");
    assert!(out.status.success(), "init failed: {}", String::from_utf8_lossy(&out.stderr));
    assert!(proj_db(&r).exists(), "init must create the in-project db");

    let text = "user: what did we decide?\nassistant: greet returns hello NAME, bug was missing f-string.";
    let payload = serde_json::json!({
        "hook_event_name": "Stop",
        "session_id": "s1",
        "cwd": r.to_string_lossy(),
        "extra": {"text": text, "role": "assistant"},
    });

    // First turn: retained.
    let out = run(&r, &cfg_path, &["turn-end"], &payload.to_string());
    assert!(out.status.success(), "turn-end must exit 0: {}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(count_entries(&proj_db(&r), &project), 1, "first turn retained");

    // Identical turn again: dedup by content hash.
    let out = run(&r, &cfg_path, &["turn-end"], &payload.to_string());
    assert!(out.status.success());
    assert_eq!(count_entries(&proj_db(&r), &project), 1, "duplicate turn must not store twice");

    // Different text: stored as a second entry.
    let payload2 = serde_json::json!({
        "hook_event_name": "Stop",
        "session_id": "s1",
        "cwd": r.to_string_lossy(),
        "extra": {"text": "user: different question entirely\nassistant: a different answer goes here.", "role": "assistant"},
    });
    let out = run(&r, &cfg_path, &["turn-end"], &payload2.to_string());
    assert!(out.status.success());
    assert_eq!(count_entries(&proj_db(&r), &project), 2, "distinct turn stored");

    // The entry carries the turn hash + session in metadata (attribution).
    let meta = sql(&proj_db(&r), "SELECT metadata FROM entries ORDER BY id DESC LIMIT 1");
    assert!(meta.contains("turn_hash"), "metadata must carry the dedup hash: {meta}");
    assert!(meta.contains("\"s1\""), "metadata must carry the session id: {meta}");

    std::fs::remove_dir_all(&r).ok();
    std::fs::remove_dir_all(&cfg).ok();
}

#[tokio::test(flavor = "current_thread")]
async fn turn_end_below_floor_and_garbage_never_block() {
    let _g = ENV_LOCK.lock().await;
    let r = repo("floor");
    let project = r.file_name().unwrap().to_str().unwrap().to_string();
    let cfg = temp_dir("floor_cfg");
    let cfg_path = cfg.join("config.toml");
    std::fs::write(&cfg_path, "[embed]\nprovider = \"none\"\n").unwrap();
    let out = run(&r, &cfg_path, &["init"], "");
    assert!(out.status.success());

    // Below the signal floor (24 chars): nothing stored, exit 0.
    let tiny = serde_json::json!({
        "hook_event_name": "Stop", "session_id": "s1", "cwd": r.to_string_lossy(),
        "extra": {"text": "ok", "role": "assistant"},
    });
    let out = run(&r, &cfg_path, &["turn-end"], &tiny.to_string());
    assert!(out.status.success());
    assert_eq!(count_entries(&proj_db(&r), &project), 0, "sub-floor turn must not store");

    // Malformed JSON: exit 0, nothing stored.
    let out = run(&r, &cfg_path, &["turn-end"], "{not json");
    assert!(out.status.success(), "malformed payload must exit 0");
    assert_eq!(count_entries(&proj_db(&r), &project), 0, "malformed payload stores nothing");

    // Empty stdin: exit 0.
    let out = run(&r, &cfg_path, &["turn-end"], "");
    assert!(out.status.success());

    std::fs::remove_dir_all(&r).ok();
    std::fs::remove_dir_all(&cfg).ok();
}

#[tokio::test(flavor = "current_thread")]
async fn session_start_hook_shape() {
    let _g = ENV_LOCK.lock().await;
    let r = repo("ss");
    let project = r.file_name().unwrap().to_str().unwrap().to_string();
    let cfg = temp_dir("ss_cfg");
    let cfg_path = cfg.join("config.toml");
    std::fs::write(&cfg_path, "[embed]\nprovider = \"none\"\n").unwrap();
    let out = run(&r, &cfg_path, &["init"], "");
    assert!(out.status.success());
    let db = proj_db(&r);

    // Empty project: --hook emits nothing (silent), exit 0.
    let out = run(&r, &cfg_path, &["session-start", "--hook"], "");
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.trim().is_empty(), "empty project must be silent, got: {stdout}");

    // Seed an in-flight task + an entry, then the hook payload must carry both.
    sql(&db, &format!("INSERT INTO tasks (description, project, status, tags, priority) VALUES ('fix greet bug', '{project}', 'in_progress', 'bug', 2)"));
    sql(&db, &format!("INSERT INTO entries (kind, title, content, tags, project) VALUES ('reference', 'greet note', 'greet returns hello NAME', '', '{project}')"));

    let out = run(&r, &cfg_path, &["session-start", "--hook"], "");
    assert!(out.status.success());
    let v: serde_json::Value = serde_json::from_str(std::str::from_utf8(&out.stdout).unwrap())
        .expect("session-start --hook must emit valid JSON");
    let hso = &v["hookSpecificOutput"];
    assert_eq!(hso["hookEventName"], "SessionStart");
    let ctx = hso["additionalContext"].as_str().unwrap();
    assert!(ctx.contains("fix greet bug"), "task must be grounded: {ctx}");
    // Recent entries surface as "[id] (kind) title" — the title, not the body.
    assert!(ctx.contains("greet note"), "entry title must be grounded: {ctx}");

    std::fs::remove_dir_all(&r).ok();
    std::fs::remove_dir_all(&cfg).ok();
}

/// The vector recall path (`matcha ctx --hook`), which needs embeddings: run
/// with the bundled provider, skipping when the model can't load (same policy
/// as ranking_eval — the model is cached under ~/.matcha/models, no network).
#[tokio::test(flavor = "current_thread")]
async fn ctx_hook_vector_recall_shape() {
    let _g = ENV_LOCK.lock().await;
    let r = repo("ctxv");
    let cfg = temp_dir("ctxv_cfg");
    let cfg_path = cfg.join("config.toml");
    std::fs::write(&cfg_path, "[embed]\nprovider = \"bundled\"\n").unwrap();

    // Warmup: the bundled model must be cached (no network in tests). When it
    // is missing this test cannot verify vector recall, so it says so loudly
    // instead of passing quietly — a silent skip is indistinguishable from a
    // passing test, which is how a suite can be green while guarding nothing.
    // Safe in THIS binary: no other test embeds in-process (they pin the
    // provider per-subprocess), so the config cache is untouched and the
    // warmup resolves the default provider — the same one the subprocesses
    // below will use.
    if let Err(e) = matcha::embed::embed_text("warmup") {
        panic!(
            "bundled embedding model unavailable — vector recall is UNVERIFIED \
             (this test would otherwise pass silently). Model cache: \
             ~/.matcha/models. Cause: {e:#}"
        );
    }

    let init = run_with_provider(&r, &cfg_path, "bundled", &["init"], "");
    assert!(init.status.success());
    // Seed a stored decision through the CLI (embeds with the bundled model).
    let store = run_with_provider(
        &r,
        &cfg_path,
        "bundled",
        &[
            "store", "--kind", "decision", "--title", "greet contract",
            "the greet function returns hello NAME and its bug was a missing f-string prefix",
        ],
        "",
    );
    assert!(store.status.success(), "store failed: {}", String::from_utf8_lossy(&store.stderr));

    let out = run_with_provider(
        &r,
        &cfg_path,
        "bundled",
        &["ctx", "--hook", "--k", "3", "--max-d", "2.0", "how does greet handle names"],
        "",
    );
    assert!(out.status.success());
    let v: serde_json::Value = serde_json::from_str(std::str::from_utf8(&out.stdout).unwrap())
        .expect("ctx --hook must emit valid JSON");
    let hso = &v["hookSpecificOutput"];
    assert_eq!(hso["hookEventName"], "UserPromptSubmit");
    let ctx = hso["additionalContext"].as_str().unwrap();
    assert!(ctx.contains("greet contract"), "recalled entry must surface: {ctx}");

    std::fs::remove_dir_all(&r).ok();
    std::fs::remove_dir_all(&cfg).ok();
}