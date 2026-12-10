// Concurrent-writer tests: N separate PROCESSES racing to write one db.
//
// This exists because the loss was invisible to the rest of the suite. Every
// other test opens a single connection in a single process, so the failure mode
// — turso's exclusive per-PROCESS file lock rejecting a second process at open —
// was never reachable. 14 of 90 writes were silently lost and nothing failed.
//
// The property under test is not "the code compiles" but "no write disappears
// under contention", which can only be measured by actually contending.
//
// These are slow by nature (process spawn + real filesystem contention), so the
// process count is modest; the bug reproduced at 12-way, which is the realistic
// shape anyway (one session plus hooks).

use std::io::{BufRead, Write};
use std::process::{Command, Stdio};

fn bin() -> String {
    std::env::var("CARGO_BIN_EXE_matcha").unwrap_or_else(|_| "target/release/matcha".into())
}

fn temp_dir(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join({
        let base = std::env::temp_dir().join(format!("matcha_conc_{}_{}_{tag}", std::process::id(), std::time::SystemTime::now() .duration_since(std::time::UNIX_EPOCH) .unwrap() .as_nanos()));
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

/// A foreign writer that holds the db open in a write transaction, so a
/// colliding matcha open/write has something real to bump into.
///
/// The holder is the `sqlite3` CLI, not a python module: the suite already
/// requires a Rust toolchain, and the CLI is the one SQLite we can pin and
/// version-report. Python's `sqlite3` links whatever libsqlite3 the platform
/// ships, which differs between a dev box and a CI runner — and because the
/// holder's output used to be nulled, a version-related lock difference was
/// invisible. Now the version is reported and the holder's stderr is surfaced
/// into the panic, so a failure says which SQLite held the lock.
///
/// The script opens a write transaction, confirms with HOLDER-READY, then
/// `.shell sleep`s: the CLI runs that synchronously, which keeps the process
/// (and the uncommitted transaction) alive without holding a SQL statement
/// open. This function waits for the READY marker before returning, so the
/// caller never races the holder for the lock; if the holder dies first, its
/// stderr is surfaced immediately.
fn spawn_holder(db: &std::path::Path, secs: u64) -> std::process::Child {
    let script = format!(
        "BEGIN IMMEDIATE;\n\
         INSERT INTO entries (kind,title,content,project) VALUES ('decision','holder','h','p');\n\
         SELECT 'HOLDER-READY';\n\
         .shell sleep {secs}\n\
         COMMIT;\n"
    );
    let mut child = Command::new("sqlite3")
        .arg(db)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn sqlite3 holder");
    child
        .stdin
        .as_mut()
        .expect("holder stdin")
        .write_all(script.as_bytes())
        .expect("write holder script");
    drop(child.stdin.take()); // EOF after the script, so the CLI exits when sleep ends

    // Wait for the READY marker. Reading stops at the marker; if the holder
    // dies instead, stdout hits EOF and its stderr explains why.
    let mut stdout = std::io::BufReader::new(child.stdout.take().expect("holder stdout"));
    let mut holder_stderr = child.stderr.take().expect("holder stderr");
    let mut line = String::new();
    loop {
        line.clear();
        match stdout.read_line(&mut line) {
            Ok(0) => {
                let mut err = String::new();
                let _ = std::io::Read::read_to_string(&mut holder_stderr, &mut err);
                panic!(
                    "sqlite3 holder died before taking the lock (sqlite {}); stderr: {}",
                    sqlite_version(),
                    err.trim()
                );
            }
            Ok(_) => {
                if line.contains("HOLDER-READY") {
                    break;
                }
            }
            Err(e) => panic!("reading holder stdout: {e}"),
        }
    }
    child
}

/// The SQLite version the holder runs, for the panic message. Never panics: a
/// missing `sqlite3 --version` must not mask the real assertion.
fn sqlite_version() -> String {
    Command::new("sqlite3")
        .arg("--version")
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_else(|| "unknown".into())
}

/// Spawn `n` processes all writing to the same db at once. Returns the number
/// that succeeded and the number that reported a locking error.
fn race(db: &std::path::Path, cfg: &std::path::Path, n: usize) -> (usize, usize) {
    let mut children = Vec::new();
    for i in 0..n {
        let child = Command::new(bin())
            .env("MATCHA_DB", db)
            .env("MATCHA_CONFIG", cfg)
            // Multiprocess WAL on is the default; this keeps the test honest
            // about which code path it exercises.
            .env_remove("MATCHA_NO_MULTIPROCESS_WAL")
            .args([
                "store",
                "--kind", "decision",
                "--title", &format!("conc-{i}"),
                &format!("concurrent write {i}"),
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn writer");
        children.push(child);
    }
    let mut ok = 0;
    let mut locked = 0;
    for child in children {
        let out = child.wait_with_output().expect("wait writer");
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        if text.contains("Locking error") || text.contains("database is locked") {
            locked += 1;
        } else if out.status.success() {
            ok += 1;
        }
    }
    (ok, locked)
}

fn count_entries(db: &std::path::Path) -> i64 {
    let out = Command::new(bin())
        .env("MATCHA_DB", db)
        .args(["query", "SELECT count(*) FROM entries"])
        .output()
        .expect("run query");
    let text = String::from_utf8_lossy(&out.stdout);
    text.trim().parse().unwrap_or_else(|e| panic!("bad count from {text:?}: {e}"))
}

/// The regression test: N processes racing on one db must produce N rows.
///
/// Before the fix this lost rows silently — the writer process reported a
/// locking error and exited, and no row landed. The assertion is on the ROWS,
/// not on the exit codes: a writer that fails loudly still loses data, and a
/// test that only checked exit status would pass anyway.
///
/// N=30 because that is where the loss is unambiguous. Measured on the
/// pre-fix binary over 3 trials each: n=8 lost 0, n=12 lost 6/36, n=16 lost
/// 10/48, n=30 lost 16/90. A 12-way test is real but marginal — it can pass by
/// luck, which is a weaker guard than this one needs to be.
#[test]
fn concurrent_writers_lose_nothing() {
    let dir = temp_dir("twelve");
    let cfg = dir.join("config.toml");
    std::fs::write(&cfg, "[embed]\nprovider = \"none\"\n").unwrap();
    let db = dir.join("matcha.db");

    let init = Command::new(bin())
        .env("MATCHA_DB", &db)
        .env("MATCHA_CONFIG", &cfg)
        .args(["init"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("run init");
    assert!(init.success(), "init failed");

    let n = 30;
    let (ok, locked) = race(&db, &cfg, n);
    let rows = count_entries(&db);

    assert_eq!(
        rows, n as i64,
        "lost writes under contention: {rows}/{n} rows landed \
         ({ok} reported success, {locked} reported a lock error). \
         Every writer must land its row or fail loudly — silently dropping one \
         is the bug this guards."
    );
    assert_eq!(
        ok, n,
        "a writer that gives up still loses data: {ok}/{n} succeeded, {locked} hit a lock"
    );

    std::fs::remove_dir_all(&dir).ok();
}

/// The opt-out must still work: with multiprocess WAL disabled the old
/// behaviour returns, and the test must not depend on the flag being present.
/// This guards the escape hatch rather than the happy path.
///
/// An earlier version ran one uncontended write and asserted it succeeded —
/// which passes whether or not the flag is wired to anything. The flag's
/// observable effect is the escape hatch itself: `MATCHA_NO_MULTIPROCESS_WAL=1`
/// restores the exclusive per-PROCESS lock, so a writer colliding with a
/// process that holds the db open fails LOUDLY instead of sharing the db.
/// That is the documented behavior ("stock `sqlite3` is blocked while it is on"
/// is the flag-OFF case) and it is what this now measures.
///
/// The holder is the `sqlite3` CLI holding a `BEGIN IMMEDIATE` write
/// transaction: a real write transaction held by another process, using the
/// same SQLite the suite already shells out to for reads (see
/// coordination_unit.rs). A shell pipe alone is not enough — sqlite3 only
/// takes the shared lock on a read, which does not block a matcha writer.
#[test]
fn multiprocess_wal_can_be_disabled() {
    let dir = temp_dir("optout");
    let cfg = dir.join("config.toml");
    std::fs::write(&cfg, "[embed]\nprovider = \"none\"\n").unwrap();
    let db = dir.join("matcha.db");

    Command::new(bin())
        .env("MATCHA_DB", &db)
        .env("MATCHA_CONFIG", &cfg)
        .args(["init"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("run init");

    // A writer holds the db open in a write transaction. spawn_holder waits
    // for the HOLDER-READY marker, so the lock is definitely taken by the time
    // it returns (no sleep race), and surfaces the holder's stderr if it died.
    let mut holder = spawn_holder(&db, 12);

    // Flag OFF: the exclusive per-process lock is back, so the colliding
    // writer must fail — loudly, not silently.
    let off = Command::new(bin())
        .env("MATCHA_DB", &db)
        .env("MATCHA_CONFIG", &cfg)
        .env("MATCHA_NO_MULTIPROCESS_WAL", "1")
        .args(["store", "--kind", "decision", "--title", "off", "write under a held lock"])
        .output()
        .expect("run store with the flag off");
    let sqlite_ver = sqlite_version();
    assert!(
        !off.status.success(),
        "the opt-out did not restore the exclusive lock: a colliding write \
         succeeded while another process held the db (holder sqlite: {sqlite_ver}). \
         stderr: {}",
        String::from_utf8_lossy(&off.stderr)
    );
    let off_text = format!(
        "{}{}",
        String::from_utf8_lossy(&off.stdout),
        String::from_utf8_lossy(&off.stderr)
    );
    assert!(
        off_text.contains("lock"),
        "the flag-off failure must name the lock (holder sqlite: {sqlite_ver}), got: {off_text}"
    );

    // Flag ON (default): multiprocess WAL is what lets matcha write beside a
    // process that already has the db open.
    let on = Command::new(bin())
        .env("MATCHA_DB", &db)
        .env("MATCHA_CONFIG", &cfg)
        .env_remove("MATCHA_NO_MULTIPROCESS_WAL")
        .args(["store", "--kind", "decision", "--title", "on", "write under a held lock"])
        .output()
        .expect("run store with the flag on");
    assert!(
        on.status.success(),
        "the default (multiprocess WAL on) lost the escape-hatch behavior: {}",
        String::from_utf8_lossy(&on.stderr)
    );

    let _ = holder.wait();
    std::fs::remove_dir_all(&dir).ok();
}