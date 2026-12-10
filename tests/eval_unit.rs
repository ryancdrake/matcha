// Evaluation-loop tests: the pin, the verdict transition, the finding link,
// and the invariant the whole schema was shaped around — an evaluation outlives
// the agent it was run with.
//
// Hermetic: provider=none, temp db, ENV_LOCK (these tests share one process).

use matcha::{agent, db, eval, finding};
use serde_json::Value;

static ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn temp_dir(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join({
        let base = std::env::temp_dir().join(format!("matcha_eval_{}_{}_{tag}", std::process::id(), std::time::SystemTime::now() .duration_since(std::time::UNIX_EPOCH) .unwrap() .as_nanos()));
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
    let _guard = ENV_LOCK.lock().await;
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

async fn seed_agent(conn: &turso::Connection, rubric: &str) -> i64 {
    agent::add(
        conn,
        "reviewer",
        "Diff reviewer",
        "Review the current changes.",
        "evaluator",
        rubric,
        "{\"file\":\"docs/rubric.md\"}",
        "",
        "subagent",
        "",
        0,
        None,
        "active",
        None,
    )
    .await
    .unwrap()
}

/// The pin is the point: a verdict must describe the persona that actually ran.
/// `eval start` snapshots the current version and its log_id; a later
/// `agent update` must not retroactively change what the run was measured
/// against — including the rubric the verdict was rendered from.
#[tokio::test(flavor = "current_thread")]
async fn a_run_is_pinned_to_the_version_that_ran() {
    let (_dir, conn) = fresh("pin").await;
    let aid = seed_agent(&conn, r#"{"checklist":["correctness"]}"#).await;

    let eval_id = eval::start(&conn, "reviewer", "diff: src/db.rs", "", None, None, None)
        .await
        .unwrap();
    let before = eval::by_id(&conn, eval_id).await.unwrap().unwrap();
    assert_eq!(before.verdict, "pending", "a new run starts pending");
    assert_eq!(before.agent_version, Some(1), "pinned to v1");
    assert!(before.log_id.is_some(), "pinned to a concrete log_id");
    let pinned_log = before.log_id.clone().unwrap();

    // Revise the agent AFTER the run was recorded.
    agent::update(
        &conn,
        aid,
        "Diff reviewer",
        "Review the current changes. v2 body.",
        "evaluator",
        r#"{"checklist":["correctness","NEW CHECK"]}"#,
        "{\"file\":\"docs/rubric.md\"}",
        "",
        "subagent",
        "",
        0,
    )
    .await
    .unwrap();

    let after = eval::by_id(&conn, eval_id).await.unwrap().unwrap();
    assert_eq!(after.agent_version, Some(1), "the pin moved on update: {after:?}");
    assert_eq!(after.log_id.as_deref(), Some(pinned_log.as_str()), "the log pin moved");

    // The rubric shown for the run is the one IN FORCE at the time, not the
    // current one. This is what makes a verdict auditable after the fact.
    let rubric = eval::rubric_for(&conn, &after).await.unwrap();
    let rubric = rubric.expect("the pinned rubric must resolve");
    assert!(rubric.contains("correctness"), "pinned rubric: {rubric}");
    assert!(
        !rubric.contains("NEW CHECK"),
        "the run's rubric was rewritten by a later agent update: {rubric}"
    );
}

/// A run has exactly one verdict. Closing it twice would silently overwrite the
/// first outcome, and "the first outcome" is the one that happened.
#[tokio::test(flavor = "current_thread")]
async fn a_run_closes_once() {
    let (_dir, conn) = fresh("once").await;
    seed_agent(&conn, "").await;
    let eval_id = eval::start(&conn, "reviewer", "subject", "", None, None, None)
        .await
        .unwrap();

    eval::record(&conn, eval_id, "fail", "two issues").await.unwrap();
    let ev = eval::by_id(&conn, eval_id).await.unwrap().unwrap();
    assert_eq!(ev.verdict, "fail");
    assert_eq!(ev.summary.as_deref(), Some("two issues"));

    // The second close is an error, not a silent overwrite.
    let again = eval::record(&conn, eval_id, "pass", "").await;
    assert!(again.is_err(), "closing a closed run must fail");
    let msg = again.unwrap_err().to_string();
    assert!(msg.contains("already closed"), "the error must explain itself: {msg}");

    // And the first verdict survived.
    let ev = eval::by_id(&conn, eval_id).await.unwrap().unwrap();
    assert_eq!(ev.verdict, "fail", "the first verdict was overwritten");

    // An unknown verdict is rejected at the boundary.
    assert!(eval::record(&conn, eval_id, "maybe", "").await.is_err());
}

/// Findings link to a run through their evidence. The link must MERGE into the
/// evidence, never replace it — a finding without its file/line pointers is no
/// longer evidence-bearing, which is the entire discipline of the table.
#[tokio::test(flavor = "current_thread")]
async fn linking_findings_merges_into_evidence() {
    let (_dir, conn) = fresh("link").await;
    seed_agent(&conn, "").await;
    let eval_id = eval::start(&conn, "reviewer", "subject", "", None, None, None)
        .await
        .unwrap();

    let f1 = finding::add(&conn, "p", "t1", "b1", "{\"file\":\"src/a.rs\",\"line\":42}", "active", None)
        .await
        .unwrap();
    let f2 = finding::add(&conn, "p", "t2", "b2", "{\"file\":\"src/b.rs\"}", "active", None)
        .await
        .unwrap();

    let n = eval::link_findings(&conn, eval_id, &[f1, f2]).await.unwrap();
    assert_eq!(n, 2);

    let linked = eval::findings_for(&conn, eval_id).await.unwrap();
    assert_eq!(linked.len(), 2, "both findings must resolve: {linked:?}");

    // The evidence kept its file/line and gained eval_id.
    for f in &linked {
        let v: Value = serde_json::from_str(&f.evidence).unwrap();
        assert_eq!(v["eval_id"], eval_id, "eval_id missing: {}", f.evidence);
        assert!(
            v.get("file").is_some(),
            "the link destroyed the finding's evidence: {}",
            f.evidence
        );
    }
    let f1_row = linked.iter().find(|f| f.id == f1).unwrap();
    let v: Value = serde_json::from_str(&f1_row.evidence).unwrap();
    assert_eq!(v["line"], 42, "line pointer lost: {}", f1_row.evidence);
}

/// The decision the schema was built around: `evaluations.agent_id` has no
/// foreign key, so retiring an agent must not take its evaluation history with
/// it. This drives the REAL `forget agents` command rather than raw SQL — an
/// earlier version of this test deleted the row directly, which only proved the
/// delete worked.
#[tokio::test(flavor = "current_thread")]
async fn deleting_an_agent_leaves_its_evaluations_readable() {
    let _g = ENV_LOCK.lock().await;
    let dir = temp_dir("forget");
    std::env::set_var("MATCHA_CONFIG", dir.join("config.toml"));
    std::env::set_var("MATCHA_EMBED_PROVIDER", "none");
    std::env::set_var("MATCHA_DB", dir.join("matcha.db"));
    let path = dir.join("matcha.db");
    let conn = db::open_central(&path).await.unwrap();
    db::init(&conn).await.unwrap();
    let aid = seed_agent(&conn, r#"{"checklist":["correctness"]}"#).await;

    let eval_id = eval::start(&conn, "reviewer", "diff: src/db.rs", "", None, None, None)
        .await
        .unwrap();
    let f1 = finding::add(&conn, "p", "t1", "b1", "{\"file\":\"src/a.rs\"}", "active", None)
        .await
        .unwrap();
    eval::link_findings(&conn, eval_id, &[f1]).await.unwrap();
    eval::record(&conn, eval_id, "fail", "one issue").await.unwrap();
    drop(conn); // turso locks the db file per-process at open

    // The real command.
    let out = std::process::Command::new(bin())
        .args(["forget", "agents", "--id", &aid.to_string()])
        .env("MATCHA_CONFIG", dir.join("config.toml"))
        .env("MATCHA_DB", dir.join("matcha.db"))
        .output()
        .expect("run forget");
    assert!(out.status.success(), "forget failed: {}", String::from_utf8_lossy(&out.stderr));

    let conn = db::open_central(&path).await.unwrap();

    // The agent is gone...
    assert!(agent::by_id(&conn, aid).await.unwrap().is_none(), "the agent must be deleted");
    // ...but the run survives, still says which agent it was, and still links
    // its finding. This is what the denormalized agent_name/log_id are for.
    let ev = eval::by_id(&conn, eval_id).await.unwrap();
    assert!(ev.is_some(), "the evaluation must survive agent deletion");
    let ev = ev.unwrap();
    assert_eq!(ev.agent_name.as_deref(), Some("reviewer"), "the run lost its agent name");
    assert_eq!(ev.verdict, "fail");
    assert!(ev.log_id.is_some(), "the run lost its version pin");
    assert!(ev.agent_id.is_none() || ev.agent_id == Some(aid));

    let linked = eval::findings_for(&conn, eval_id).await.unwrap();
    assert_eq!(linked.len(), 1, "the finding link must survive: {linked:?}");

    // The pinned rubric is now unresolvable (the version log went with the
    // agent), and that must degrade to None rather than panic or fabricate.
    let rubric = eval::rubric_for(&conn, &ev).await.unwrap();
    assert!(rubric.is_none(), "a dead agent's rubric must resolve to None, got {rubric:?}");

    std::fs::remove_dir_all(&dir).ok();
}

/// `eval start` must reject the two inputs that would otherwise produce a row
/// nobody can act on: no agent, no subject, or a subject_ref that is not JSON.
#[tokio::test(flavor = "current_thread")]
async fn start_validates_its_inputs() {
    let (_dir, conn) = fresh("validate").await;
    seed_agent(&conn, "").await;

    assert!(
        eval::start(&conn, "", "subject", "", None, None, None).await.is_err(),
        "an empty agent must be rejected"
    );
    assert!(
        eval::start(&conn, "reviewer", "", "", None, None, None).await.is_err(),
        "an empty subject must be rejected"
    );
    assert!(
        eval::start(&conn, "reviewer", "subject", "not json", None, None, None)
            .await
            .is_err(),
        "a non-JSON subject_ref must be rejected at write time"
    );
    assert!(
        eval::start(&conn, "nope", "subject", "", None, None, None).await.is_err(),
        "an unknown agent must be rejected"
    );
}

/// The `run` alias and `start` are the same command. The usage text says
/// `eval run`; a subcommand that only answers to `start` would make the docs a
/// lie, and cli_unit guards the usage text but cannot see this.
#[test]
fn run_is_an_alias_for_start() {
    let dir = temp_dir("alias");
    let cfg = dir.join("config.toml");
    let dbp = dir.join("matcha.db");
    std::fs::write(&cfg, "[embed]\nprovider = \"none\"\n").unwrap();

    let run = |args: &[&str]| {
        std::process::Command::new(bin())
            .args(args)
            .env("MATCHA_CONFIG", &cfg)
            .env("MATCHA_DB", &dbp)
            .output()
            .expect("run matcha")
    };
    let _ = run(&["init"]);
    let _ = run(&[
        "agent", "add", "--name", "reviewer", "--title", "R", "--body", "B",
        "--evidence", "{}",
    ]);

    // `eval run` must behave like `eval start`: a pending row, not an error.
    let out = run(&["eval", "run", "--name", "reviewer", "--subject", "s1"]);
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        !text.contains("unknown eval subcommand"),
        "`eval run` must be accepted: {text}"
    );
    assert!(text.contains("pending"), "`eval run` must record a run: {text}");

    // An unknown subcommand still errors and names the real ones.
    let bad = run(&["eval", "bogus"]);
    let err = String::from_utf8_lossy(&bad.stderr).into_owned();
    assert!(err.contains("unknown eval subcommand"), "{err}");
    assert!(err.contains("record") && err.contains("list"), "{err}");

    std::fs::remove_dir_all(&dir).ok();
}

/// `eval record --summary` must parse and reach the summary column. It was
/// documented in USAGE and docs/agents.md but missing from the parser: the
/// flag fell into positional and was dropped, and the summary column was
/// filled from `--title` instead — a documented flag that silently did
/// nothing (the strict parser now makes that shape of bug impossible).
#[test]
fn eval_record_summary_reaches_the_column() {
    let dir = temp_dir("summary");
    let cfg = dir.join("config.toml");
    let dbp = dir.join("matcha.db");
    std::fs::write(&cfg, "[embed]\nprovider = \"none\"\n").unwrap();

    let run = |args: &[&str]| {
        std::process::Command::new(bin())
            .args(args)
            .env("MATCHA_CONFIG", &cfg)
            .env("MATCHA_DB", &dbp)
            .output()
            .expect("run matcha")
    };
    let _ = run(&["init"]);
    let _ = run(&[
        "agent", "add", "--name", "reviewer", "--title", "R", "--body", "B",
        "--evidence", "{}",
    ]);
    let start = run(&["eval", "start", "--name", "reviewer", "--subject", "s1"]);
    let id: i64 = String::from_utf8_lossy(&start.stdout)
        .lines()
        .find_map(|l| l.split_whitespace().nth(1)?.parse().ok())
        .expect("eval id in start output");

    let rec = run(&["eval", "record", "--id", &id.to_string(), "--verdict", "pass",
                    "--summary", "missed the lock retry"]);
    assert!(rec.status.success(), "record failed: {}", String::from_utf8_lossy(&rec.stderr));

    let q = run(&["query", &format!("SELECT summary FROM evaluations WHERE id = {id}")]);
    let text = String::from_utf8_lossy(&q.stdout);
    assert!(
        text.contains("missed the lock retry"),
        "--summary must reach the summary column, got: {text}"
    );
    // And the title flag is NOT the summary source any more.
    let rec2 = run(&["eval", "start", "--name", "reviewer", "--subject", "s2"]);
    let id2: i64 = String::from_utf8_lossy(&rec2.stdout)
        .lines()
        .find_map(|l| l.split_whitespace().nth(1)?.parse().ok())
        .expect("eval id");
    let _ = run(&["eval", "record", "--id", &id2.to_string(), "--verdict", "fail", "--title", "not-a-summary"]);
    let q2 = run(&["query", &format!("SELECT COALESCE(summary,'') FROM evaluations WHERE id = {id2}")]);
    let text2 = String::from_utf8_lossy(&q2.stdout);
    assert!(
        !text2.contains("not-a-summary"),
        "--title must not fill the summary column: {text2}"
    );

    std::fs::remove_dir_all(&dir).ok();
}

fn bin() -> String {
    std::env::var("CARGO_BIN_EXE_matcha").unwrap_or_else(|_| "target/release/matcha".into())
}

/// The verdict and its finding links are ONE unit: a bad `--finding` id must
/// not leave the evaluation closed-but-unlinked. The old shape committed the
/// verdict first and linked second, so a failure between the two left the run
/// closed with findings unattached and the re-record refused by the guard.
#[tokio::test(flavor = "current_thread")]
async fn record_is_atomic_across_verdict_and_findings() {
    let (_dir, conn) = fresh("atomic").await;
    seed_agent(&conn, "").await;
    let eval_id = eval::start(&conn, "reviewer", "subject", "", None, None, None)
        .await
        .unwrap();
    let good = finding::add(&conn, "p", "t1", "b1", "{}", "active", None)
        .await
        .unwrap();

    // A bad finding id must fail the WHOLE close: the verdict stays pending.
    let err = eval::record_with_findings(&conn, eval_id, "pass", "", &[good, 99999])
        .await
        .unwrap_err();
    assert!(err.to_string().contains("99999"), "the error must name the bad id: {err}");
    let ev = eval::by_id(&conn, eval_id).await.unwrap().unwrap();
    assert_eq!(ev.verdict, "pending", "a failed close must not commit the verdict");

    // The good close then lands verdict + link together.
    let n = eval::record_with_findings(&conn, eval_id, "pass", "", &[good])
        .await
        .unwrap();
    assert_eq!(n, 1);
    let ev = eval::by_id(&conn, eval_id).await.unwrap().unwrap();
    assert_eq!(ev.verdict, "pass");
    let linked = eval::findings_for(&conn, eval_id).await.unwrap();
    assert_eq!(linked.len(), 1, "the finding link must be there with the verdict");
}

/// One malformed-evidence findings row must not take `eval show` down for
/// every evaluation: `json_extract` on bad JSON aborts the whole query unless
/// the predicate is guarded with `json_valid`.
#[tokio::test(flavor = "current_thread")]
async fn malformed_evidence_does_not_break_findings_for() {
    let (_dir, conn) = fresh("badjson").await;
    seed_agent(&conn, "").await;
    let eval_id = eval::start(&conn, "reviewer", "subject", "", None, None, None)
        .await
        .unwrap();
    let good = finding::add(&conn, "p", "t1", "b1", "{\"file\":\"src/a.rs\"}", "active", None)
        .await
        .unwrap();
    let bad = finding::add(&conn, "p", "t2", "b2", "{}", "active", None)
        .await
        .unwrap();
    eval::link_findings(&conn, eval_id, &[good]).await.unwrap();
    // Corrupt the OTHER row's evidence (the query escape hatch is documented).
    matcha::query::execute(
        &conn,
        "UPDATE findings SET evidence = 'not json' WHERE id = ?1",
        vec![turso::Value::Integer(bad)],
    )
    .await
    .unwrap();

    // The guarded query resolves the good link and ignores the bad row.
    let linked = eval::findings_for(&conn, eval_id).await.unwrap();
    assert_eq!(linked.len(), 1, "the good link must resolve despite the bad row: {linked:?}");
    assert_eq!(linked[0].id, good);
}

/// `eval start` pins to the agent's current version. If that version has no
/// log row (a non-atomic update raced between the bump and the insert), the
/// pin would be unverifiable — the run must be refused, not recorded with a
/// NULL log_id that lies about which persona ran.
#[tokio::test(flavor = "current_thread")]
async fn start_refuses_a_pin_with_no_version_log() {
    let (_dir, conn) = fresh("nopin").await;
    let aid = seed_agent(&conn, "").await;
    // Simulate the out-of-sync state: bump current_version with no version row.
    matcha::query::execute(
        &conn,
        "UPDATE agents SET current_version = 99 WHERE id = ?1",
        vec![turso::Value::Integer(aid)],
    )
    .await
    .unwrap();

    let err = eval::start(&conn, "reviewer", "subject", "", None, None, None)
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("version log"),
        "the error must explain the missing pin: {err}"
    );
    // Nothing was written.
    assert!(eval::list(&conn, None, None, None, 10).await.unwrap().is_empty());
}

/// The documented filter is `--agent` (cli_meta + SKILL.md). It must actually
/// filter — reading `--name` instead made `--agent` a silent no-op.
#[test]
fn eval_list_agent_filter_works() {
    let dir = temp_dir("agentfilter");
    let cfg = dir.join("config.toml");
    let dbp = dir.join("matcha.db");
    std::fs::write(&cfg, "[embed]\nprovider = \"none\"\n").unwrap();

    let run = |args: &[&str]| {
        std::process::Command::new(bin())
            .args(args)
            .env("MATCHA_CONFIG", &cfg)
            .env("MATCHA_DB", &dbp)
            .output()
            .expect("run matcha")
    };
    let _ = run(&["init"]);
    let _ = run(&[
        "agent", "add", "--name", "alpha", "--title", "A", "--body", "B", "--evidence", "{}",
    ]);
    let _ = run(&[
        "agent", "add", "--name", "beta", "--title", "B", "--body", "B", "--evidence", "{}",
    ]);
    let s1 = run(&["eval", "start", "--name", "alpha", "--subject", "s1"]);
    let _id1: i64 = String::from_utf8_lossy(&s1.stdout)
        .lines()
        .find_map(|l| l.split_whitespace().nth(1)?.parse().ok())
        .expect("eval id");
    let _ = run(&["eval", "start", "--name", "beta", "--subject", "s2"]);

    // `--agent alpha` must return ONLY alpha's run.
    let out = run(&["eval", "list", "--agent", "alpha"]);
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("alpha"), "alpha's run must appear: {text}");
    assert!(!text.contains("beta"), "beta's run must be filtered out: {text}");

    // `--name alpha` is tolerated as an alias (the start-side flag).
    let out2 = run(&["eval", "list", "--name", "alpha"]);
    let text2 = String::from_utf8_lossy(&out2.stdout);
    assert!(text2.contains("alpha"), "the --name alias must also filter: {text2}");

    std::fs::remove_dir_all(&dir).ok();
}