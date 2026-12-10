// Agent registry tests: the skills discipline (versioned, evidence-bearing,
// supersede chains) applied to persona artifacts, plus the two decisions that
// make agents different from skills — scope by a nullable `project` column,
// and evaluations surviving agent deletion.
//
// Hermetic like the rest of the suite: provider=none, temp db, ENV_LOCK.

use matcha::{agent, db};

static ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn temp_dir(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join({
        let base = std::env::temp_dir().join(format!("matcha_agent_{}_{}_{tag}", std::process::id(), std::time::SystemTime::now() .duration_since(std::time::UNIX_EPOCH) .unwrap() .as_nanos()));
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

/// A reviewer evaluator with a rubric and a permission envelope.
async fn seed_reviewer(conn: &turso::Connection) -> i64 {
    agent::add(
        conn,
        "reviewer",
        "Diff reviewer",
        "Review the current changes. Report findings.",
        "evaluator",
        r#"{"checklist":["Every changed function has a test"],"output":"findings"}"#,
        r#"{"file":"docs/rubric.md"}"#,
        "strong",
        "subagent",
        r#"{"deny":["edit","shell"],"allow":["read"]}"#,
        8,
        None,
        "active",
        None,
    )
    .await
    .unwrap()
}

#[tokio::test(flavor = "current_thread")]
async fn add_stores_and_logs_version_one() {
    let _g = ENV_LOCK.lock().await;
    let (dir, conn) = fresh("add").await;
    let id = seed_reviewer(&conn).await;

    let a = agent::by_id(&conn, id).await.unwrap().unwrap();
    assert_eq!(a.name, "reviewer");
    assert_eq!(a.kind, "evaluator");
    assert_eq!(a.mode, "subagent");
    assert_eq!(a.current_version, 1);
    assert_eq!(a.status, "active");
    assert_eq!(a.max_steps, Some(8));
    assert_eq!(a.model_hint.as_deref(), Some("strong"));
    // Central by default: no project tag.
    assert_eq!(a.project, None, "an agent is central unless --project says otherwise");

    // Version 1 of the log exists, with a UUIDv7 log id.
    let versions = agent::versions(&conn, id).await.unwrap();
    assert_eq!(versions.len(), 1);
    assert_eq!(versions[0].version, 1);
    // UUIDv7 layout: xxxxxxxx-xxxx-7xxx-xxxx-xxxxxxxxxxxx (version digit is
    // the first char of the third part). The old `len() >= 36` check passed
    // any 36+ char string; this is the same check skill_unit uses.
    let log_id = &versions[0].log_id;
    assert_eq!(log_id.len(), 36, "log_id must be a UUID: {log_id}");
    let parts: Vec<&str> = log_id.split('-').collect();
    assert_eq!(parts.len(), 5, "log_id must be a UUID: {log_id}");
    assert!(parts[2].starts_with('7'), "log_id must be UUIDv7: {log_id}");
    assert_eq!(versions[0].rubric.as_deref(), Some(r#"{"checklist":["Every changed function has a test"],"output":"findings"}"#));

    // A duplicate name is refused with a pointer to update.
    let dup = agent::add(
        &conn, "reviewer", "other", "body", "persona", "", "{}", "", "subagent", "", 0, None, "active", None,
    )
    .await;
    assert!(dup.is_err(), "duplicate agent name must be refused");
    assert!(dup.unwrap_err().to_string().contains("already exists"));

    std::fs::remove_dir_all(&dir).ok();
}

#[tokio::test(flavor = "current_thread")]
async fn update_appends_a_version_and_inherits_unsupplied_fields() {
    let _g = ENV_LOCK.lock().await;
    let (dir, conn) = fresh("update").await;
    let id = seed_reviewer(&conn).await;

    // Revise ONLY the body: everything else must carry over.
    let v = agent::update(&conn, id, "", "A revised body.", "", "", "", "", "", "", 0)
        .await
        .unwrap();
    assert_eq!(v, 2, "update appends version 2");

    let a = agent::by_id(&conn, id).await.unwrap().unwrap();
    assert_eq!(a.current_version, 2);
    assert_eq!(a.body, "A revised body.");
    // Inherited — this is the point of a partial update.
    assert_eq!(a.kind, "evaluator", "kind must inherit");
    assert_eq!(a.mode, "subagent", "mode must inherit");
    assert_eq!(a.max_steps, Some(8), "max_steps must inherit");
    assert_eq!(a.model_hint.as_deref(), Some("strong"), "model_hint must inherit");
    assert!(a.rubric.as_deref().unwrap().contains("checklist"), "rubric must inherit");
    assert!(a.permissions.as_deref().unwrap().contains("edit"), "permissions must inherit");
    assert_eq!(a.title, "Diff reviewer", "title must inherit");

    // The log has both versions, each with its own UUIDv7 id.
    let versions = agent::versions(&conn, id).await.unwrap();
    assert_eq!(versions.len(), 2);
    assert_ne!(versions[0].log_id, versions[1].log_id, "each version needs a unique log id");
    assert_eq!(versions[1].body, "A revised body.");
    // The old version's body is preserved — history is not rewritten.
    assert_eq!(versions[0].body, "Review the current changes. Report findings.");

    std::fs::remove_dir_all(&dir).ok();
}

/// The version bump and the version-log insert are ONE unit: if the log write
/// fails (a constraint, a lock, a crash), the bump must roll back too — never
/// a current_version with no history row behind it. The eval pin depends on
/// this: `eval start` refuses a version with no log.
///
/// Sabotage-verified: with the two writes outside a transaction, the UPDATE
/// commits before the INSERT fails and the bump survives — the agent is left
/// at v2 with only a v1 log row, which `eval start` would then refuse.
#[tokio::test(flavor = "current_thread")]
async fn update_is_atomic_between_bump_and_log() {
    let _g = ENV_LOCK.lock().await;
    let (dir, conn) = fresh("atomicupdate").await;
    let id = seed_reviewer(&conn).await;

    // A trigger makes the version-log INSERT fail mid-transaction: a real
    // constraint failure on a real write, not a mock.
    matcha::query::execute(
        &conn,
        "CREATE TRIGGER block_log BEFORE INSERT ON agent_versions \
         BEGIN SELECT RAISE(ABORT, 'injected log failure'); END",
        vec![],
    )
    .await
    .expect("CREATE TRIGGER must be supported");

    let err = agent::update(&conn, id, "", "A revised body.", "", "", "", "", "", "", 0)
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("injected log failure"),
        "the trigger failure must surface: {err}"
    );

    // The bump rolled back: still v1, and the log still has exactly one row.
    let a = agent::by_id(&conn, id).await.unwrap().unwrap();
    assert_eq!(a.current_version, 1, "a failed update must not bump the version");
    assert_eq!(a.body, "Review the current changes. Report findings.", "the body must not change");
    let versions = agent::versions(&conn, id).await.unwrap();
    assert_eq!(versions.len(), 1, "the log must keep only v1");

    // The trigger comes off, and the update now lands whole.
    matcha::query::execute(&conn, "DROP TRIGGER block_log", vec![])
        .await
        .unwrap();
    let v = agent::update(&conn, id, "", "A revised body.", "", "", "", "", "", "", 0)
        .await
        .unwrap();
    assert_eq!(v, 2);
    let versions = agent::versions(&conn, id).await.unwrap();
    assert_eq!(versions.len(), 2, "the successful update appends its log row");
    assert_eq!(versions[1].version, 2);
    assert_eq!(versions[1].body, "A revised body.");

    std::fs::remove_dir_all(&dir).ok();
}

#[tokio::test(flavor = "current_thread")]
async fn scope_is_a_column_not_a_mechanism() {
    let _g = ENV_LOCK.lock().await;
    let (dir, conn) = fresh("scope").await;

    // Central (project NULL).
    let central = agent::add(
        &conn, "global-reviewer", "t", "b", "persona", "", "{}", "", "subagent", "", 0, None, "active", None,
    )
    .await
    .unwrap();
    // Project-scoped.
    let scoped = agent::add(
        &conn, "repo-auditor", "t", "b", "evaluator", "", "{}", "", "subagent", "", 0, Some("repoa"), "active", None,
    )
    .await
    .unwrap();

    let all = agent::list(&conn, None, None, None, false, 20).await.unwrap();
    assert_eq!(all.len(), 2, "list shows both scopes by default");

    let only_global = agent::list(&conn, None, None, None, true, 20).await.unwrap();
    assert_eq!(only_global.len(), 1, "--global must filter to project IS NULL");
    assert_eq!(only_global[0].id, central);

    let only_project = agent::list(&conn, None, None, Some("repoa"), false, 20).await.unwrap();
    assert_eq!(only_project.len(), 1, "a project filter must isolate its rows");
    assert_eq!(only_project[0].id, scoped);

    // A different project sees nothing.
    let other = agent::list(&conn, None, None, Some("otherrepo"), false, 20).await.unwrap();
    assert!(other.is_empty(), "another project must not see these rows");

    std::fs::remove_dir_all(&dir).ok();
}

#[tokio::test(flavor = "current_thread")]
async fn supersede_preserves_history_and_blocks_cycles() {
    let _g = ENV_LOCK.lock().await;
    let (dir, conn) = fresh("supersede").await;
    let a = seed_reviewer(&conn).await;
    let b = agent::add(
        &conn, "reviewer-v2", "t", "b", "evaluator", "", "{}", "", "subagent", "", 0, None, "active", None,
    )
    .await
    .unwrap();

    agent::supersede(&conn, a, b, "superseded").await.unwrap();

    // The old agent is not deleted — it is marked, and still readable.
    let old = agent::by_id(&conn, a).await.unwrap().unwrap();
    assert_eq!(old.status, "superseded");
    assert_eq!(old.superseded_by, Some(b));
    let chain = agent::superseded_chain(&conn, a).await.unwrap();
    assert_eq!(chain.len(), 2, "the chain links old → new");

    // Active-only listing excludes it.
    let active = agent::list(&conn, Some("active"), None, None, false, 20).await.unwrap();
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].id, b);

    // Guards: no self-supersede, no cycle, no update of a superseded agent.
    assert!(agent::supersede(&conn, a, a, "superseded").await.is_err(), "self-supersede");
    assert!(agent::supersede(&conn, b, a, "superseded").await.is_err(), "cycle must be refused");
    assert!(agent::update(&conn, a, "x", "y", "", "", "", "", "", "", 0).await.is_err(),
        "a superseded agent must not be revised");

    std::fs::remove_dir_all(&dir).ok();
}

/// A supersede chain must stay within one scope (project). Agents are scoped
/// by a nullable `project`: a chain crossing project boundaries would leak
/// one project's history into another's listing. Central (NULL) is its own
/// scope and chains only with central.
#[tokio::test(flavor = "current_thread")]
async fn supersede_chains_stay_within_a_scope() {
    let _g = ENV_LOCK.lock().await;
    let (dir, conn) = fresh("supersedescopes").await;

    let central = agent::add(
        &conn, "central", "t", "b", "persona", "", "{}", "", "subagent", "", 0, None, "active", None,
    )
    .await
    .unwrap();
    let scoped = agent::add(
        &conn, "scoped", "t", "b", "persona", "", "{}", "", "subagent", "", 0, Some("repoa"), "active", None,
    )
    .await
    .unwrap();
    let other_project = agent::add(
        &conn, "other-project", "t", "b", "persona", "", "{}", "", "subagent", "", 0, Some("repob"), "active", None,
    )
    .await
    .unwrap();
    let scoped2 = agent::add(
        &conn, "scoped2", "t", "b", "persona", "", "{}", "", "subagent", "", 0, Some("repoa"), "active", None,
    )
    .await
    .unwrap();

    // Cross-scope: refused.
    let err = agent::supersede(&conn, central, scoped, "superseded").await.unwrap_err();
    assert!(err.to_string().contains("cannot be superseded"), "central→scoped must be refused: {err}");
    let err = agent::supersede(&conn, scoped, other_project, "superseded").await.unwrap_err();
    assert!(err.to_string().contains("cannot be superseded"), "repoa→repob must be refused: {err}");
    let err = agent::supersede(&conn, other_project, central, "superseded").await.unwrap_err();
    assert!(err.to_string().contains("cannot be superseded"), "repob→central must be refused: {err}");

    // Same scope: accepted.
    agent::supersede(&conn, scoped, scoped2, "superseded").await.unwrap();
    let s = agent::by_id(&conn, scoped).await.unwrap().unwrap();
    assert_eq!(s.superseded_by, Some(scoped2), "same-scope supersede must work");

    std::fs::remove_dir_all(&dir).ok();
}

#[tokio::test(flavor = "current_thread")]
async fn validations_reject_bad_input() {
    let _g = ENV_LOCK.lock().await;
    let (dir, conn) = fresh("validate").await;

    macro_rules! expect_err {
        ($name:expr, $kind:expr, $mode:expr, $rubric:expr, $evidence:expr, $perms:expr) => {
            agent::add(
                &conn, $name, "t", "b", $kind, $rubric, $evidence, "", $mode, $perms, 0, None, "active", None,
            )
            .await
            .is_err()
        };
    }

    assert!(expect_err!("k1", "wizard", "subagent", "", "{}", ""), "bad kind");
    assert!(expect_err!("k2", "persona", "telepathic", "", "{}", ""), "bad mode");
    assert!(expect_err!("k3", "persona", "subagent", "not json", "{}", ""), "bad rubric json");
    assert!(expect_err!("k4", "persona", "subagent", r#"{"checklist":"nope"}"#, "{}", ""), "checklist must be an array");
    assert!(expect_err!("k5", "persona", "subagent", "", "not json", ""), "bad evidence json");
    assert!(expect_err!("k6", "persona", "subagent", "", "{}", "not json"), "bad permissions json");
    assert!(expect_err!("k7", "persona", "subagent", "", "", ""), "evidence is required");
    assert!(expect_err!("", "persona", "subagent", "", "{}", ""), "name is required");

    // A valid one still works after all those rejections.
    assert!(
        agent::add(&conn, "ok", "t", "b", "persona", "", "{}", "", "subagent", "", 0, None, "active", None)
            .await
            .is_ok()
    );

    std::fs::remove_dir_all(&dir).ok();
}

#[tokio::test(flavor = "current_thread")]
async fn permission_intent_parses_to_neutral_shape() {
    let _g = ENV_LOCK.lock().await;
    let (dir, conn) = fresh("perm").await;
    let id = seed_reviewer(&conn).await;

    let a = agent::by_id(&conn, id).await.unwrap().unwrap();
    let intent = agent::PermissionIntent::parse(a.permissions.as_deref()).unwrap().unwrap();
    assert_eq!(intent.deny, vec!["edit".to_string(), "shell".to_string()]);
    assert_eq!(intent.allow, vec!["read".to_string()]);
    assert!(!intent.is_empty());

    // Unspecified is None, not "deny everything" — a renderer must not infer
    // a restriction that was never recorded.
    assert!(agent::PermissionIntent::parse(None).unwrap().is_none());
    assert!(agent::PermissionIntent::parse(Some("")).unwrap().is_none());

    // An empty envelope parses but is empty.
    let empty = agent::PermissionIntent::parse(Some(r#"{"deny":[],"allow":[]}"#)).unwrap().unwrap();
    assert!(empty.is_empty());

    std::fs::remove_dir_all(&dir).ok();
}

#[tokio::test(flavor = "current_thread")]
async fn rubric_renders_to_markdown() {
    let _g = ENV_LOCK.lock().await;
    let (dir, conn) = fresh("rubric").await;
    let id = seed_reviewer(&conn).await;
    let a = agent::by_id(&conn, id).await.unwrap().unwrap();

    let md = agent::render_rubric_md(a.rubric.as_deref().unwrap());
    assert!(md.contains("### Checklist"), "checklist header: {md}");
    assert!(md.contains("- [ ] Every changed function has a test"), "checkbox item: {md}");
    assert!(md.contains("**Output:** findings"), "output line: {md}");

    // Unknown keys survive rather than being dropped — a rubric may carry
    // instructions this renderer does not know about.
    let md2 = agent::render_rubric_md(r#"{"checklist":["x"],"custom_note":"keep me"}"#);
    assert!(md2.contains("keep me"), "unknown rubric keys must not vanish: {md2}");

    // A non-JSON rubric passes through verbatim.
    assert_eq!(agent::render_rubric_md("plain text rubric"), "plain text rubric");

    // Default render paths: where the HARNESS reads, not a cwd-local scratch
    // file. The previous assertion here checked the filename only, and passed
    // while `agent render` wrote to the cwd and printed a different path as
    // "harness reads" — the file landed where no harness scans, so the agent
    // was never picked up. Asserting the filename could not catch that; these
    // assert the directory does.
    let oc = matcha::render::render_file(&a, matcha::render::Format::Opencode);
    let s = oc.display().to_string();
    assert!(
        s.ends_with("/.config/opencode/agents/reviewer.md"),
        "central agent must render to the user's opencode agents dir, got {s}"
    );
    // A literal `~` is a bug, not shorthand: nothing in this codebase expands a
    // leading tilde, so writing one would create a directory named `~`.
    assert!(!s.starts_with('~'), "render path must be expanded, got {s}");
    assert!(s.starts_with('/'), "render path must be absolute, got {s}");

    // The suffix still varies per format — .toml for codex, .agent.md for
    // generic — because the harnesses' own extensions differ.
    assert!(
        matcha::render::render_file(&a, matcha::render::Format::Codex)
            .display()
            .to_string()
            .ends_with("/.codex/agents/reviewer.toml"),
        "codex agent must render to the user's codex agents dir with a .toml suffix"
    );

    // `dest` and `render_file` must agree, or the CLI prints a location the
    // file was not written to. That disagreement is the bug this replaces.
    let dest = matcha::render::Format::Opencode.dest(&a, false);
    assert_eq!(
        dest,
        matcha::render::render_file(&a, matcha::render::Format::Opencode)
            .display()
            .to_string(),
        "dest() and render_file() must be the same path"
    );

    std::fs::remove_dir_all(&dir).ok();
}

/// The decision that separates agents from skills: deleting an agent must not
/// erase the record that it was ever run. `evaluations.agent_id` carries no FK
/// for exactly this reason.
///
/// This drives the REAL `forget agents` command rather than raw SQL. An earlier
/// version deleted the row directly and asserted on that — which tests the
/// schema, not the command, and would have stayed green if `forget` grew a
/// cascade.
#[tokio::test(flavor = "current_thread")]
async fn evaluations_survive_agent_deletion() {
    let _g = ENV_LOCK.lock().await;
    let (dir, conn) = fresh("evalsurvive").await;
    let id = seed_reviewer(&conn).await;

    // An evaluation row referencing the agent (the eval CLI lands in a later
    // phase; the schema and its guarantees are testable now).
    matcha::query::execute(
        &conn,
        "INSERT INTO evaluations (agent_id, agent_name, agent_version, log_id, subject, verdict, project) \
         VALUES (?1, 'reviewer', 1, 'log-abc', 'src/db.rs', 'fail', 'p')",
        vec![turso::Value::Integer(id)],
    )
    .await
    .unwrap();
    drop(conn); // turso locks the db file per-process at open

    // The real command.
    let mut cmd = std::process::Command::new(bin());
    cmd.args(["forget", "agents", "--id", &id.to_string()]);
    cmd.env("MATCHA_CONFIG", dir.join("config.toml"));
    cmd.env("MATCHA_DB", dir.join("matcha.db"));
    let out = cmd.output().expect("run forget");
    assert!(out.status.success(), "forget failed: {}", String::from_utf8_lossy(&out.stderr));

    let conn = db::open_central(&dir.join("matcha.db")).await.unwrap();

    // The agent and its version log are gone.
    assert!(agent::by_id(&conn, id).await.unwrap().is_none(), "the agent must be deleted");
    let versions = agent::versions(&conn, id).await.unwrap();
    assert!(versions.is_empty(), "the version log must be cleaned up");

    // The evaluation survives and still says which agent it was.
    let rows = matcha::query::query(
        &conn,
        "SELECT agent_name, verdict, subject FROM evaluations WHERE agent_id = ?1",
        vec![turso::Value::Integer(id)],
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
    assert_eq!(rows.len(), 1, "the evaluation must survive agent deletion");
    assert_eq!(rows[0], ("reviewer".to_string(), "fail".to_string(), "src/db.rs".to_string()));

    std::fs::remove_dir_all(&dir).ok();
}

fn bin() -> String {
    std::env::var("CARGO_BIN_EXE_matcha").unwrap_or_else(|_| "target/release/matcha".into())
}