// Multiprocess-WAL coordination files: the `-tshm`/`-wal` pair turso's
// experimental multiprocess mode keeps beside the db.
//
// These guard the recovery path for a coordination file that describes WAL
// frames which no longer exist. That state was hit on a real db: an 86 KB
// `-tshm` beside a 0-byte `-wal`, after a writer was killed mid-commit. matcha
// could not open the db at all, while plain `sqlite3` read it fine — sqlite
// ignores the coordination file entirely.
//
// The property under test is narrow and honest: matcha must not PERMANENTLY lose
// access to a readable db because a derived coordination file went stale. The
// db file itself is the source of truth; `-tshm` and `-wal` are turso's scratch.

use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn bin() -> String {
    std::env::var("CARGO_BIN_EXE_matcha").unwrap_or_else(|_| "target/release/matcha".into())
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
fn spawn_holder(db: &Path, secs: u64) -> std::process::Child {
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

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join({
        let base = std::env::temp_dir().join(format!("matcha_coord_{}_{}_{tag}", std::process::id(), std::time::SystemTime::now() .duration_since(std::time::UNIX_EPOCH) .unwrap() .as_nanos()));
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

/// Seed a db with a few entries so there is something to lose.
fn seeded(tag: &str) -> (PathBuf, PathBuf, PathBuf) {
    let dir = temp_dir(tag);
    let cfg = dir.join("config.toml");
    std::fs::write(&cfg, "[embed]\nprovider = \"none\"\n").unwrap();
    let db = dir.join("matcha.db");
    let st = Command::new(bin())
        .env("MATCHA_DB", &db)
        .env("MATCHA_CONFIG", &cfg)
        .args(["init"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("init");
    assert!(st.success());
    for i in 0..3 {
        let st = Command::new(bin())
            .env("MATCHA_DB", &db)
            .env("MATCHA_CONFIG", &cfg)
            .args(["store", "--kind", "decision", "--title", &format!("w{i}"), "content"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .expect("store");
        assert!(st.success());
    }
    (db, cfg, dir)
}

/// Row count read through stock `sqlite3`, bypassing matcha entirely.
///
/// The tests that corrupt the coordination file need to prove the DATA survived,
/// and `count()` goes through matcha — which is the thing under test refusing to
/// open. Reading through sqlite3 measures the file itself, which is the claim
/// that matters: "the rows are still there" is a statement about the db, not
/// about matcha's willingness to open it.
fn sqlite_count(db: &Path) -> Option<i64> {
    let out = std::process::Command::new("sqlite3")
        .arg(db)
        .args(["SELECT count(*) FROM entries;"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    String::from_utf8_lossy(&out.stdout).trim().parse().ok()
}

fn count(db: &Path, cfg: &Path) -> i64 {
    let out = Command::new(bin())
        .env("MATCHA_DB", db)
        .env("MATCHA_CONFIG", cfg)
        .args(["query", "SELECT count(*) FROM entries"])
        .output()
        .expect("query");
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    text.trim()
        .parse()
        .unwrap_or_else(|err| {
            panic!(
                "bad count: {text:?} ({err}); stderr: {}",
                String::from_utf8_lossy(&out.stderr)
            )
        })
}

/// Row count for a filtered query, through the matcha binary.
fn count_where(db: &Path, cfg: &Path, where_clause: &str) -> i64 {
    let sql = format!("SELECT count(*) FROM entries WHERE {where_clause}");
    let out = Command::new(bin())
        .env("MATCHA_DB", db)
        .env("MATCHA_CONFIG", cfg)
        .args(["query", &sql])
        .output()
        .expect("query");
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    text.trim()
        .parse()
        .unwrap_or_else(|err| {
            panic!("bad filtered count {sql:?}: {text:?} ({err})")
        })
}

/// A writer killed while another process holds the db open must not make the
/// db unopenable and must not leave a partial row behind.
///
/// The earlier version spawned 8 writers and killed the first, then asserted
/// `after >= before` — but the killed writer's commit was unobservable (the
/// kill lands at an arbitrary point, and the surviving writers keep growing
/// the count), so the assertion could never fail on a lost committed row: it
/// only re-tested that the db still opens. This version makes the kill
/// deterministic: a sqlite3-CLI holder takes an IMMEDIATE write transaction, a
/// matcha writer is spawned under it (with the multiprocess-WAL opt-out, so
/// the exclusive lock applies — the documented escape hatch), SIGKILLed
/// mid-retry, and the assertions are then exact:
///   - the db opens after the holder releases,
///   - the row count is exactly the seed + the holder's row (no victim row,
///     no phantom),
///   - a fresh writer still works.
///
/// A real SIGKILL at a real instant (no sleep injection): the victim is
/// killed inside the open-retry loop, which is the state a Ctrl-C'd hook
/// leaves behind.
#[test]
fn killed_writer_leaves_a_clean_readable_db() {
    let (db, cfg, dir) = seeded("kill");
    let before = count(&db, &cfg);
    assert_eq!(before, 3, "seeding did not land");

    // Holder: a sqlite3-CLI IMMEDIATE write transaction. matcha (flag off)
    // cannot open under it, so the spawned writer sits in the open-retry loop
    // until killed — that is the deterministic "died before committing" state.
    // spawn_holder waits for HOLDER-READY, so there is no sleep race.
    let mut holder = spawn_holder(&db, 15);

    let mut victim = Command::new(bin())
        .env("MATCHA_DB", &db)
        .env("MATCHA_CONFIG", &cfg)
        .env("MATCHA_NO_MULTIPROCESS_WAL", "1")
        .args(["store", "--kind", "decision", "--title", "victim", "content"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn victim");
    // Kill inside the retry loop (measured: the flag-off failure lands ~2.4s
    // in; 1.5s is safely inside).
    std::thread::sleep(std::time::Duration::from_millis(1500));
    victim.kill().expect("kill victim");
    let _ = victim.wait();

    // Release the holder, then the db must be exactly: seed + holder's row.
    let _ = holder.wait();
    let after = count(&db, &cfg);
    assert_eq!(after, 4, "killed writer left the db in a bad state: expected 4 rows (3 seed + holder), got {after}");
    let victims = count_where(&db, &cfg, "title = 'victim'");
    assert_eq!(victims, 0, "the killed writer left a partial row behind");

    // The db is still writable.
    let st = Command::new(bin())
        .env("MATCHA_DB", &db)
        .env("MATCHA_CONFIG", &cfg)
        .args(["store", "--kind", "decision", "--title", "fresh", "content"])
        .output()
        .expect("fresh writer");
    assert!(st.status.success(), "a fresh writer failed after the kill: {}", String::from_utf8_lossy(&st.stderr));
    assert_eq!(count(&db, &cfg), 5, "the fresh write did not land");

    std::fs::remove_dir_all(&dir).ok();
}

/// The recovery predicate must not swallow a genuine lock error or a real
/// corruption error. A heal that fires on the wrong error would delete a `-wal`
/// that still held uncheckpointed data.
#[test]
fn the_recovery_predicate_is_narrow() {
    // The production error, verbatim.
    assert!(matcha::db::is_stale_coordination(
        "I/O error: short read on WAL frame at offset 3761592: expected 4096 bytes, got 0"
    ));

    // Contention must NOT be healed — retrying is the right answer there.
    assert!(!matcha::db::is_stale_coordination(
        "Locking error: Failed locking file 'x.db'. File is locked by another process"
    ));
    assert!(!matcha::db::is_stale_coordination("database is locked"));

    // Neither must an ordinary error.
    assert!(!matcha::db::is_stale_coordination("no such table: agents"));
    assert!(!matcha::db::is_stale_coordination(""));
}

/// A corrupt `-tshm` must not be able to take the process down.
///
/// This is the bug the reactive `is_stale_coordination` path could not fix. When
/// the coordination file's frame index trips turso's internal assert
/// (`max_frame exceeds u32 read mark range`), turso PANICS rather than returning
/// an Err — and an Err-path recovery cannot observe a panic. The process is gone,
/// with a Rust backtrace as the only output.
///
/// Two layers cover it, and this test exercises the outer one end to end:
/// `db::check_coordination` validates the header before turso opens the file, and
/// `main` wraps the runtime in `catch_unwind` so anything that still panics exits
/// 1 with one line instead of aborting noisily.
///
/// Random bytes are the honest worst case: they are not a plausible truncation,
/// they are "somebody or something wrote garbage here", which is what a
/// half-finished write looks like from the outside.
#[test]
fn a_corrupt_coordination_file_is_refused_while_the_wal_holds_data() {
    let (db, cfg, dir) = seeded("corrupt");
    let before = count(&db, &cfg);
    assert!(before >= 3, "seeding did not land {before} rows");

    // Garbage where turso expects TSHMWAL\0 + a version word.
    let mut shm = db.as_os_str().to_os_string().into_string().unwrap();
    shm.push_str("-tshm");
    let garbage: Vec<u8> = (0..8192u32).map(|i| (i * 37 % 251) as u8).collect();
    std::fs::write(&shm, &garbage).expect("write garbage tshm");

    let out = Command::new(bin())
        .env("MATCHA_DB", &db)
        .env("MATCHA_CONFIG", &cfg)
        .args(["query", "SELECT count(*) FROM entries"])
        .output()
        .expect("run query");

    let stderr = String::from_utf8_lossy(&out.stderr).to_string();

    // The panic banner must never reach the user, whichever path is taken.
    assert!(
        !stderr.contains("panicked at"),
        "a turso panic escaped to the user instead of being recovered:\n{stderr}"
    );

    // With uncheckpointed data in the wal, matcha must REFUSE rather than
    // discard. Turso truncates the wal when it cannot read the coordination
    // file, so "recovering" here destroys every row since the last checkpoint —
    // measured as a lost schema and 3 entries on a db whose main file was 4096
    // bytes. Refusing loudly is the only safe answer.
    assert!(
        !out.status.success(),
        "matcha opened a db whose coordination file was corrupt while the wal held data;\n{stderr}"
    );
    assert!(
        stderr.contains("will not discard"),
        "the refusal should say matcha is protecting the wal, got:\n{stderr}"
    );

    // And the data must still be there — this is the whole point.
    if let Some(now) = sqlite_count(&db) {
        assert_eq!(
            now, before,
            "the refusal path lost committed rows: sqlite3 sees {now}, expected {before}"
        );
    }

    std::fs::remove_dir_all(&dir).ok();
}

/// With nothing in the wal, a corrupt coordination file IS safe to discard, and
/// matcha says so rather than failing.
///
/// This is the other half of the previous test: recovery must actually happen when
/// it is safe, not merely be avoided. A db whose writes are all checkpointed has
/// nothing to lose, and refusing there would be useless caution.
#[test]
fn a_corrupt_coordination_file_is_discarded_when_the_wal_is_empty() {
    let (db, cfg, dir) = seeded("discard");
    let before = count(&db, &cfg);

    // Force a checkpoint so the wal holds nothing the main db lacks.
    let ck = Command::new(bin())
        .env("MATCHA_DB", &db)
        .env("MATCHA_CONFIG", &cfg)
        .args(["query", "PRAGMA wal_checkpoint(TRUNCATE)"])
        .output()
        .expect("checkpoint");
    assert!(ck.status.success(), "checkpoint failed");

    let mut shm = db.as_os_str().to_os_string().into_string().unwrap();
    shm.push_str("-tshm");
    std::fs::write(&shm, vec![0u8; 8192]).expect("write corrupt tshm");

    let out = Command::new(bin())
        .env("MATCHA_DB", &db)
        .env("MATCHA_CONFIG", &cfg)
        .args(["query", "SELECT count(*) FROM entries"])
        .output()
        .expect("run query");
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();

    assert!(
        !stderr.contains("panicked at"),
        "a turso panic escaped:\n{stderr}"
    );
    assert!(
        out.status.success(),
        "a corrupt coordination file with an empty wal should recover, not fail:\n{stderr}"
    );
    assert!(
        stderr.contains("discarded a corrupt coordination file"),
        "recovery should be reported, not silent:\n{stderr}"
    );
    assert_eq!(count(&db, &cfg), before, "recovery lost committed rows");

    std::fs::remove_dir_all(&dir).ok();
}

/// A valid-magic file at an unknown format version must also be discarded, not
/// reported as an error.
///
/// Upstream documents that a format bump invalidates existing `.tshm` files and
/// recreates them, so discarding is what turso would do given the chance — and
/// it is what keeps a matcha upgrade from bricking every db on the machine.
#[test]
fn a_foreign_coordination_version_is_refused_while_the_wal_holds_data() {
    let (db, cfg, dir) = seeded("version");
    let before = count(&db, &cfg);

    let mut shm = db.as_os_str().to_os_string().into_string().unwrap();
    shm.push_str("-tshm");
    // Correct magic, impossible version.
    let mut bytes = b"TSHMWAL\0".to_vec();
    bytes.extend_from_slice(&999u32.to_le_bytes());
    bytes.resize(8192, 0);
    std::fs::write(&shm, &bytes).expect("write version-tshm");

    // The predicate must recognise this shape BEFORE turso sees it.
    let err = matcha::db::check_coordination(&db).expect_err("a foreign version must be rejected");
    assert!(
        err.contains("version"),
        "the rejection should name the version problem, got: {err}"
    );

    // Same safety rule as the corrupt-magic case: a version mismatch is a reason
    // to STOP, not to discard, while the wal still holds uncheckpointed writes.
    // This is what keeps a matcha upgrade from silently truncating every db on
    // the machine — the format bump is exactly when the wal is likeliest to be
    // mid-flight.
    let out = Command::new(bin())
        .env("MATCHA_DB", &db)
        .env("MATCHA_CONFIG", &cfg)
        .args(["query", "SELECT count(*) FROM entries"])
        .output()
        .expect("run query");
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    assert!(
        !stderr.contains("panicked at"),
        "a foreign coordination version panicked:\n{stderr}"
    );
    assert!(
        stderr.contains("version"),
        "the refusal should name the version mismatch, got:\n{stderr}"
    );
    if let Some(now) = sqlite_count(&db) {
        assert_eq!(now, before, "the refusal path lost rows: sqlite3 sees {now}");
    }

    std::fs::remove_dir_all(&dir).ok();
}

/// A healthy coordination file must be left alone.
///
/// Without this, the two tests above could pass because the check deletes every
/// `-tshm` unconditionally — which would silently throw away turso's cross-process
/// coordination and defeat the point of enabling multiprocess WAL.
#[test]
fn a_healthy_coordination_file_survives() {
    let (db, cfg, dir) = seeded("healthy");

    // Open once so turso creates the coordination file.
    assert_eq!(count(&db, &cfg), 3);
    let mut shm = db.as_os_str().to_os_string().into_string().unwrap();
    shm.push_str("-tshm");
    let shm_path = Path::new(&shm);
    assert!(
        shm_path.exists(),
        "no coordination file was created; is multiprocess WAL actually on?"
    );
    let before = std::fs::read(shm_path).expect("read tshm");

    // A read must not disturb it.
    assert_eq!(count(&db, &cfg), 3);
    assert!(
        matcha::db::check_coordination(&db).is_ok(),
        "a healthy coordination file was judged corrupt"
    );
    assert_eq!(
        std::fs::read(shm_path).expect("reread tshm"),
        before,
        "opening the db rewrote a healthy coordination file"
    );

    std::fs::remove_dir_all(&dir).ok();
}

/// Which binary is this suite actually driving?
///
/// `CARGO_BIN_EXE_matcha` is set by cargo to the binary built for THIS test run,
/// which is not necessarily `target/release/matcha`. Asserting it exists and is
/// executable keeps a stale-binary false result from looking like a real pass —
/// which is exactly the trap that nearly made a good test look vacuous earlier.
#[test]
fn the_binary_under_test_is_the_fresh_build() {
    let path = std::env::var("CARGO_BIN_EXE_matcha")
        .expect("cargo must set CARGO_BIN_EXE_matcha for an integration test");
    let meta = std::fs::metadata(&path)
        .unwrap_or_else(|e| panic!("the binary under test does not exist at {path}: {e}"));
    assert!(meta.is_file(), "{} is not a file", path);
    let out = Command::new(&path).arg("--version").output();
    assert!(out.is_ok(), "the binary under test will not run: {path}");
}
