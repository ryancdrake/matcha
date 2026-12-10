// Capsule export/import tests against temp central dbs. Hermetic: the embed
// provider is pinned to `none` (no model load, no network) and every db is a
// fresh temp file. The env-var mutex keeps MATCHA_* from leaking between the
// tests in this binary (they share one process).

use matcha::db;
use matcha::{agent, capsule, finding, skill};
use serde_json::Value;

static ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn temp_dir(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join({
        let base = std::env::temp_dir().join(format!("matcha_capsule_{}_{}_{tag}", std::process::id(), std::time::SystemTime::now() .duration_since(std::time::UNIX_EPOCH) .unwrap() .as_nanos()));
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

/// Pin the environment so `db::open_central` resolves a hermetic config.
fn isolate(dir: &std::path::Path) {
    std::env::set_var("MATCHA_CONFIG", dir.join("config.toml"));
    std::env::set_var("MATCHA_EMBED_PROVIDER", "none");
    std::env::remove_var("MATCHA_EMBED_URL");
    std::env::remove_var("MATCHA_EMBED_MODEL");
}

async fn fresh_db(tag: &str) -> (std::path::PathBuf, turso::Connection) {
    let dir = temp_dir(tag);
    isolate(&dir);
    let path = dir.join("matcha.db");
    let conn = db::open_central(&path).await.unwrap();
    db::init(&conn).await.unwrap();
    (dir, conn)
}

async fn count(conn: &turso::Connection, table: &str, project: &str) -> i64 {
    matcha::query::query(
        conn,
        &format!("SELECT COUNT(*) FROM {table} WHERE project = ?1"),
        vec![turso::Value::Text(project.to_string())],
        |row| matcha::row::col_i64(row, 0),
    )
    .await
    .unwrap()
    .remove(0)
}

/// Build a source db with one row of every entity (plus a supersede chain
/// and a two-version skill), export it, and return the capsule path.
async fn seed_and_export(tag: &str, project: &str) -> (std::path::PathBuf, std::path::PathBuf, turso::Connection) {
    let (dir, conn) = fresh_db(tag).await;

    // entries: one with NULL tags/metadata (NULL-fidelity probe)
    conn.execute(
        "INSERT INTO entries (kind, title, content, project) VALUES ('reference', ?1, ?2, ?3)",
        turso::params!["note-a", "content-a", project],
    )
    .await
    .unwrap();

    // memories: with retrieval signals
    conn.execute(
        "INSERT INTO memories (category, content, project, source, retrieval_count, last_retrieved) \
         VALUES ('insight', ?1, ?2, 'seed', 3, '2026-01-01 00:00:00')",
        turso::params!["memory-a", project],
    )
    .await
    .unwrap();

    // findings: f1 superseded by f2 (chain to remap)
    let f1 = finding::add(&conn, project, "fact-1", "body-1", "{\"file\":\"a.rs\"}", "active", None)
        .await
        .unwrap();
    let f2 = finding::add(&conn, project, "fact-2", "body-2", "{\"file\":\"b.rs\"}", "active", None)
        .await
        .unwrap();
    finding::supersede(&conn, f1, f2, "superseded").await.unwrap();

    // tasks: one completed with tags + finished_at
    conn.execute(
        "INSERT INTO tasks (description, project, status, tags, priority, finished_at) \
         VALUES (?1, ?2, 'completed', 'x,y', 2, '2026-02-02 00:00:00')",
        turso::params!["task-a", project],
    )
    .await
    .unwrap();

    // skills: prefixed name so the project filter catches it; two versions
    let sid = skill::add(&conn, &format!("{project}-skill"), "v1 title", "v1 body", "{\"file\":\"s.md\"}", "active", None)
        .await
        .unwrap();
    skill::update(&conn, sid, "v2 title", "v2 body", "{\"file\":\"s.md\"}").await.unwrap();

    // agents: project-scoped (the `project` column is the filter, not a name
    // prefix), two versions, plus a CENTRAL agent that must NOT travel.
    let aid = agent::add(
        &conn,
        &format!("{project}-reviewer"),
        "v1 title",
        "v1 body",
        "evaluator",
        "{\"checklist\":[\"correctness\"]}",
        "{\"file\":\"a.md\"}",
        "",
        "subagent",
        "{\"deny\":[\"edit\"]}",
        8,
        Some(project),
        "active",
        None,
    )
    .await
    .unwrap();
    agent::update(&conn, aid, "v2 title", "v2 body", "evaluator", "", "{\"file\":\"a.md\"}", "", "subagent", "", 0)
        .await
        .unwrap();
    let _central = agent::add(
        &conn,
        "central-reviewer",
        "Shared reviewer",
        "Shared body",
        "persona",
        "",
        "{\"file\":\"c.md\"}",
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

    // evaluations: one per agent version, so the id remap is observable.
    conn.execute(
        "INSERT INTO evaluations (agent_id, agent_name, agent_version, log_id, subject, verdict, summary, project) \
         VALUES (?1, ?2, 1, 'log-e1', 'src/a.rs', 'pass', 'clean', ?3)",
        turso::params![aid, format!("{project}-reviewer"), project],
    )
    .await
    .unwrap();
    conn.execute(
        "INSERT INTO evaluations (agent_id, agent_name, agent_version, log_id, subject, verdict, summary, project) \
         VALUES (?1, ?2, 2, 'log-e2', 'src/b.rs', 'fail', 'not clean', ?3)",
        turso::params![aid, format!("{project}-reviewer"), project],
    )
    .await
    .unwrap();

    // chunks
    conn.execute(
        "INSERT INTO chunks (chunk_key, path, kind, name, signature, doc, start_line, end_line, project) \
         VALUES (?1, 'src/a.rs', 'function', 'go', 'fn go()', 'doc here', 1, 5, ?2)",
        turso::params!["k1", project],
    )
    .await
    .unwrap();

    let out = dir.join("capsule.json");
    let n = capsule::export(&conn, project, out.to_str().unwrap()).await.unwrap();
    assert!(n >= 7, "expected >=7 rows exported, got {n}");
    (dir, out, conn)
}

#[tokio::test(flavor = "current_thread")]
async fn roundtrip_into_fresh_db() {
    let _g = ENV_LOCK.lock().await;
    let (dir, capsule_path, _src) = seed_and_export("rt", "proj-rt").await;

    // Target db: fresh, but with a decoy finding so imported ids differ from
    // source ids (a blind superseded_by copy would point at the decoy).
    let (tdir, tgt) = fresh_db("rt-target").await;
    finding::add(&tgt, "other", "decoy", "decoy-body", "{}", "active", None)
        .await
        .unwrap();
    // A decoy AGENT in the target's low id space, so the imported agent lands
    // on a different id than the source's. Without this the remap test below
    // would pass even if agent_id were copied blindly.
    agent::add(
        &tgt,
        "decoy-agent",
        "Decoy",
        "Not the reviewer",
        "persona",
        "",
        "{}",
        "",
        "subagent",
        "",
        0,
        Some("proj-rt"),
        "active",
        None,
    )
    .await
    .unwrap();

    let res: Value = capsule::import(&tgt, capsule_path.to_str().unwrap(), false)
        .await
        .unwrap();
    let imported = &res["imported"];
    assert_eq!(imported["entries"], 1, "entries: {res}");
    assert_eq!(imported["memories"], 1, "memories: {res}");
    assert_eq!(imported["findings"], 2, "findings: {res}");
    assert_eq!(imported["tasks"], 1, "tasks: {res}");
    assert_eq!(imported["skills"], 1, "skills: {res}");
    assert_eq!(imported["skill_versions"], 2, "skill_versions: {res}");
    assert_eq!(imported["agents"], 1, "agents: {res}");
    assert_eq!(imported["agent_versions"], 2, "agent_versions: {res}");
    assert_eq!(imported["evaluations"], 2, "evaluations: {res}");
    assert_eq!(imported["chunks"], 1, "chunks: {res}");

    // Rows landed under the capsule's project.
    assert_eq!(count(&tgt, "entries", "proj-rt").await, 1);
    assert_eq!(count(&tgt, "memories", "proj-rt").await, 1);
    assert_eq!(count(&tgt, "findings", "proj-rt").await, 2);
    assert_eq!(count(&tgt, "tasks", "proj-rt").await, 1);
    assert_eq!(count(&tgt, "chunks", "proj-rt").await, 1);

    // Supersede chain rebuilt: fact-1.superseded_by == fact-2's NEW id.
    let chain = matcha::query::query(
        &tgt,
        "SELECT f.id, f.superseded_by, g.title FROM findings f \
         LEFT JOIN findings g ON g.id = f.superseded_by \
         WHERE f.project = 'proj-rt' AND f.title = 'fact-1'",
        vec![],
        |row| {
            Ok((
                matcha::row::col_i64(row, 0)?,
                matcha::row::col_opt_i64(row, 1)?,
                matcha::row::col_text(row, 2)?,
            ))
        },
    )
    .await
    .unwrap();
    assert_eq!(chain.len(), 1);
    let (f1_id, superseded_by, next_title) = &chain[0];
    assert!(superseded_by.is_some(), "supersede chain lost in import");
    assert_eq!(next_title, "fact-2");
    assert_ne!(superseded_by.unwrap(), *f1_id, "chain points at itself");

    // NULL fidelity: the entry's tags/metadata stayed NULL (not '').
    let tags: Option<String> = matcha::query::query(
        &tgt,
        "SELECT tags FROM entries WHERE project = 'proj-rt'",
        vec![],
        |row| matcha::row::col_opt_text(row, 0),
    )
    .await
    .unwrap()
    .remove(0);
    assert!(tags.is_none(), "NULL tags became {tags:?}");

    // Memory retrieval signals travelled.
    let rc = matcha::query::query(
        &tgt,
        "SELECT retrieval_count FROM memories WHERE project = 'proj-rt'",
        vec![],
        |row| matcha::row::col_i64(row, 0),
    )
    .await
    .unwrap();
    assert_eq!(rc[0], 3);

    // Skill + both versions landed, versions attached to the imported skill.
    let vs = matcha::query::query(
        &tgt,
        "SELECT COUNT(*) FROM skill_versions sv JOIN skills s ON s.id = sv.skill_id WHERE s.name = 'proj-rt-skill'",
        vec![],
        |row| matcha::row::col_i64(row, 0),
    )
    .await
    .unwrap();
    assert_eq!(vs[0], 2);

    // Agents + both versions landed, versions attached to the imported agent.
    // The CENTRAL agent (project IS NULL) must not travel: a capsule carries
    // what the project owns, and silently promoting a shared reviewer into a
    // project scope would hide it from every other checkout.
    let avs = matcha::query::query(
        &tgt,
        "SELECT COUNT(*) FROM agent_versions av JOIN agents a ON a.id = av.agent_id WHERE a.name = 'proj-rt-reviewer'",
        vec![],
        |row| matcha::row::col_i64(row, 0),
    )
    .await
    .unwrap();
    assert_eq!(avs[0], 2, "agent versions: {avs:?}");
    let central = matcha::query::query(
        &tgt,
        "SELECT COUNT(*) FROM agents WHERE name = 'central-reviewer'",
        vec![],
        |row| matcha::row::col_i64(row, 0),
    )
    .await
    .unwrap();
    assert_eq!(central[0], 0, "a central agent leaked into the capsule import");

    // Evaluation → agent link remapped. The target has a DECOY agent occupying
    // the source's id space, so a blind agent_id copy would point these
    // evaluations at the wrong persona.
    let evals = matcha::query::query(
        &tgt,
        "SELECT e.agent_id, a.name, e.verdict FROM evaluations e \
         LEFT JOIN agents a ON a.id = e.agent_id \
         WHERE e.project = 'proj-rt' ORDER BY e.id",
        vec![],
        |row| {
            Ok((
                matcha::row::col_opt_i64(row, 0)?,
                matcha::row::col_text(row, 1)?,
                matcha::row::col_text(row, 2)?,
            ))
        },
    )
    .await
    .unwrap();
    assert_eq!(evals.len(), 2, "evaluations: {evals:?}");
    for (agent_id, resolved, verdict) in &evals {
        assert!(agent_id.is_some(), "evaluation lost its agent link");
        // The resolved name comes from a JOIN on the REMAPPED id: if the remap
        // were missing this resolves to the decoy or to nothing.
        assert_eq!(
            resolved, "proj-rt-reviewer",
            "evaluation {} points at {resolved:?}, not the imported agent",
            verdict
        );
    }

    // Vectors are NULL everywhere (capsules carry no embeddings).
    let with_vec = matcha::query::query(
        &tgt,
        "SELECT (SELECT COUNT(*) FROM entries WHERE embedding IS NOT NULL) \
          + (SELECT COUNT(*) FROM findings WHERE embedding IS NOT NULL)",
        vec![],
        |row| matcha::row::col_i64(row, 0),
    )
    .await
    .unwrap();
    assert_eq!(with_vec[0], 0);

    std::fs::remove_dir_all(&dir).ok();
    std::fs::remove_dir_all(&tdir).ok();
}

#[tokio::test(flavor = "current_thread")]
async fn reimport_is_idempotent() {
    let _g = ENV_LOCK.lock().await;
    let (dir, capsule_path, _src) = seed_and_export("idem", "proj-idem").await;
    let (tdir, tgt) = fresh_db("idem-target").await;
    let path = capsule_path.to_str().unwrap();

    capsule::import(&tgt, path, false).await.unwrap();
    let second: Value = capsule::import(&tgt, path, false).await.unwrap();
    let imported = &second["imported"];
    for entity in [
        "entries",
        "memories",
        "findings",
        "tasks",
        "skills",
        "agents",
        "agent_versions",
        "evaluations",
    ] {
        assert_eq!(imported[entity], 0, "{entity} duplicated on re-import: {second}");
    }
    // chunks upsert on chunk_key (ON CONFLICT DO UPDATE) so the count reports
    // touched rows, not inserts — verify no duplicate rows instead.
    let nvs = matcha::query::query(
        &tgt,
        "SELECT COUNT(*) FROM skill_versions",
        vec![],
        |row| matcha::row::col_i64(row, 0),
    )
    .await
    .unwrap();
    assert_eq!(nvs[0], 2, "skill versions duplicated on re-import");

    // Agent versions upsert on log_id and evaluations on
    // (project, subject, created_at, verdict); assert the row counts directly
    // rather than trusting the import's own tally.
    let navs = matcha::query::query(
        &tgt,
        "SELECT COUNT(*) FROM agent_versions",
        vec![],
        |row| matcha::row::col_i64(row, 0),
    )
    .await
    .unwrap();
    assert_eq!(navs[0], 2, "agent versions duplicated on re-import");
    let nev = matcha::query::query(
        &tgt,
        "SELECT COUNT(*) FROM evaluations WHERE project = 'proj-idem'",
        vec![],
        |row| matcha::row::col_i64(row, 0),
    )
    .await
    .unwrap();
    assert_eq!(nev[0], 2, "evaluations duplicated on re-import");

    std::fs::remove_dir_all(&dir).ok();
    std::fs::remove_dir_all(&tdir).ok();
}

#[tokio::test(flavor = "current_thread")]
async fn replace_mode_clears_project_rows() {
    let _g = ENV_LOCK.lock().await;
    let (dir, capsule_path, _src) = seed_and_export("repl", "proj-repl").await;
    let (tdir, tgt) = fresh_db("repl-target").await;
    let path = capsule_path.to_str().unwrap();

    // First import, then pollute the project with extra rows.
    capsule::import(&tgt, path, false).await.unwrap();
    conn_extra(&tgt, "proj-repl").await;
    assert_eq!(count(&tgt, "entries", "proj-repl").await, 2);

    // Replace import: the extra entry is gone, the capsule's rows remain.
    capsule::import(&tgt, path, true).await.unwrap();
    assert_eq!(count(&tgt, "entries", "proj-repl").await, 1);
    assert_eq!(count(&tgt, "findings", "proj-repl").await, 2);
    // Skills were deleted (with versions) and re-created: still 2 versions.
    let nvs = matcha::query::query(
        &tgt,
        "SELECT COUNT(*) FROM skill_versions",
        vec![],
        |row| matcha::row::col_i64(row, 0),
    )
    .await
    .unwrap();
    assert_eq!(nvs[0], 2);

    // Agents were deleted (with versions) and re-created: still 2 versions, and
    // still exactly one agent of that name.
    let navs = matcha::query::query(
        &tgt,
        "SELECT COUNT(*) FROM agent_versions",
        vec![],
        |row| matcha::row::col_i64(row, 0),
    )
    .await
    .unwrap();
    assert_eq!(navs[0], 2, "replace left duplicate agent versions");
    let nag = matcha::query::query(
        &tgt,
        "SELECT COUNT(*) FROM agents WHERE name = 'proj-repl-reviewer'",
        vec![],
        |row| matcha::row::col_i64(row, 0),
    )
    .await
    .unwrap();
    assert_eq!(nag[0], 1, "replace left duplicate agents");
    // Evaluations survive a replace: `replace` re-imports the persona, it does
    // not erase the record that a run happened.
    let nev = count(&tgt, "evaluations", "proj-repl").await;
    assert_eq!(nev, 2, "replace erased evaluation history: {nev}");

    // The stronger form of the same invariant: an evaluation the capsule does
    // NOT carry must survive a replace untouched. This is what separates
    // "replace re-imports this persona" from "replace wipes the project's
    // history" — and it is only observable with a row the capsule never saw.
    conn_extra(&tgt, "proj-repl").await;
    tgt.execute(
        "INSERT INTO evaluations (agent_id, agent_name, agent_version, log_id, subject, verdict, summary, project) \
         VALUES (NULL, 'a-gone-agent', 1, 'log-gone', 'src/gone.rs', 'warn', 'other subject', 'proj-repl')",
        turso::params![],
    )
    .await
    .unwrap();
    capsule::import(&tgt, path, true).await.unwrap();
    let survivor = matcha::query::query(
        &tgt,
        "SELECT subject FROM evaluations WHERE project = 'proj-repl' AND subject = 'src/gone.rs'",
        vec![],
        |row| matcha::row::col_text(row, 0),
    )
    .await
    .unwrap();
    assert_eq!(
        survivor,
        vec!["src/gone.rs".to_string()],
        "replace erased an evaluation the capsule never carried"
    );
    // ...and the capsule's own rows were still replaced, not duplicated.
    let nev = count(&tgt, "evaluations", "proj-repl").await;
    assert_eq!(nev, 3, "replace did not stay idempotent: {nev}");

    std::fs::remove_dir_all(&dir).ok();
    std::fs::remove_dir_all(&tdir).ok();
}

async fn conn_extra(conn: &turso::Connection, project: &str) {
    conn.execute(
        "INSERT INTO entries (kind, title, content, project) VALUES ('reference', 'extra', 'extra', ?1)",
        turso::params![project],
    )
    .await
    .unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn rejects_foreign_and_newer_bundles() {
    let _g = ENV_LOCK.lock().await;
    let (dir, conn) = fresh_db("reject").await;
    let _conn = &conn;

    // Not a capsule.
    let bad = dir.join("bad.json");
    std::fs::write(&bad, "{\"hello\": 1}").unwrap();
    let err = capsule::import(_conn, bad.to_str().unwrap(), false)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("not a matcha capsule"), "{err}");

    // Newer format.
    let newer = dir.join("newer.json");
    std::fs::write(
        &newer,
        "{\"kind\":\"matcha-memory-capsule\",\"format\":99,\"project\":\"p\"}",
    )
    .unwrap();
    let err = capsule::import(_conn, newer.to_str().unwrap(), false)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("newer than this binary"), "{err}");

    // Missing file.
    let err = capsule::import(_conn, dir.join("nope.json").to_str().unwrap(), false)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("read capsule"), "{err}");

    std::fs::remove_dir_all(&dir).ok();
}

#[tokio::test(flavor = "current_thread")]
async fn export_deterministic_modulo_timestamp() {
    let _g = ENV_LOCK.lock().await;
    let (dir, _src) = fresh_db("det").await;
    let conn = db::open_central(&dir.join("matcha.db")).await.unwrap();
    conn.execute(
        "INSERT INTO entries (kind, title, content, project) VALUES ('reference', 't', 'c', 'p1')",
        turso::params![],
    )
    .await
    .unwrap();

    let a = dir.join("a.json");
    let b = dir.join("b.json");
    capsule::export(&conn, "p1", a.to_str().unwrap()).await.unwrap();
    capsule::export(&conn, "p1", b.to_str().unwrap()).await.unwrap();
    let mut av: Value = serde_json::from_str(&std::fs::read_to_string(&a).unwrap()).unwrap();
    let mut bv: Value = serde_json::from_str(&std::fs::read_to_string(&b).unwrap()).unwrap();
    av.as_object_mut().unwrap().remove("exported_at");
    bv.as_object_mut().unwrap().remove("exported_at");
    assert_eq!(av, bv, "export is not deterministic");

    std::fs::remove_dir_all(&dir).ok();
}

/// The export's telemetry must be complete and consistent: `counts` mirrors
/// every array the bundle carries (skill_versions used to be missing), and the
/// returned row count equals the sum of the counts — "exported N row(s)" and
/// the capsule's own counts can never disagree.
#[tokio::test(flavor = "current_thread")]
async fn export_counts_match_the_bundle_and_the_return() {
    let _g = ENV_LOCK.lock().await;
    let (dir, conn) = fresh_db("counts").await;
    // One row of each entity the bundle carries.
    conn.execute(
        "INSERT INTO entries (kind, title, content, project) VALUES ('reference', 't', 'c', 'p1')",
        turso::params![],
    )
    .await
    .unwrap();
    conn.execute(
        "INSERT INTO memories (category, content, project) VALUES ('insight', 'm', 'p1')",
        turso::params![],
    )
    .await
    .unwrap();
    conn.execute(
        "INSERT INTO tasks (description, project) VALUES ('task', 'p1')",
        turso::params![],
    )
    .await
    .unwrap();
    let sid = skill::add(&conn, "p1-skill", "t", "b", "{}", "active", None).await.unwrap();
    skill::update(&conn, sid, "t2", "b2", "{}").await.unwrap();
    let aid = agent::add(
        &conn, "p1-agent", "t", "b", "persona", "", "{}", "", "subagent", "", 0, Some("p1"), "active", None,
    )
    .await
    .unwrap();
    agent::update(&conn, aid, "t2", "b2", "persona", "", "{}", "", "subagent", "", 0)
        .await
        .unwrap();
    conn.execute(
        "INSERT INTO evaluations (agent_id, agent_name, subject, verdict, project) \
         VALUES (?1, 'p1-agent', 'src/a.rs', 'pass', 'p1')",
        turso::params![aid],
    )
    .await
    .unwrap();
    conn.execute(
        "INSERT INTO chunks (chunk_key, path, kind, name, start_line, end_line, project) \
         VALUES ('k1', 'src/a.rs', 'function', 'go', 1, 5, 'p1')",
        turso::params![],
    )
    .await
    .unwrap();
    // A finding, so findings.len() > 0 too.
    finding::add(&conn, "p1", "f", "b", "{}", "active", None).await.unwrap();

    let out = dir.join("capsule.json");
    let n = capsule::export(&conn, "p1", out.to_str().unwrap()).await.unwrap();

    let bundle: Value = serde_json::from_str(&std::fs::read_to_string(&out).unwrap()).unwrap();
    let counts = bundle["counts"].as_object().unwrap();
    // Every array the bundle carries must be counted.
    for entity in [
        "entries",
        "memories",
        "findings",
        "tasks",
        "skills",
        "skill_versions",
        "agents",
        "agent_versions",
        "evaluations",
        "chunks",
    ] {
        assert!(counts.contains_key(entity), "counts is missing {entity:?}");
        let arr_len = bundle[entity].as_array().unwrap().len();
        assert_eq!(
            counts[entity].as_u64().unwrap() as usize,
            arr_len,
            "counts.{entity} ({}) disagrees with the array ({arr_len})",
            counts[entity]
        );
    }
    // The returned count is the total of the counts.
    let total: u64 = counts.values().map(|v| v.as_u64().unwrap()).sum();
    assert_eq!(n as u64, total, "the returned row count ({n}) disagrees with counts (total {total})");
    // And the specific entities are all present (non-zero).
    assert_eq!(counts["skill_versions"].as_u64().unwrap(), 2);
    assert_eq!(counts["agent_versions"].as_u64().unwrap(), 2);
    assert_eq!(counts["evaluations"].as_u64().unwrap(), 1);

    std::fs::remove_dir_all(&dir).ok();
}

/// A capsule whose enum field violates a CHECK must be rejected BEFORE any
/// write — with `--yes`, the replace phase deletes the project's rows first, so
/// a failure discovered mid-import would leave the project wiped and partially
/// re-imported. Validate-then-write is the only safe order.
#[tokio::test(flavor = "current_thread")]
async fn bad_enum_is_rejected_before_any_write() {
    let _g = ENV_LOCK.lock().await;
    let (dir, conn) = fresh_db("badenum").await;
    // A real entry in the project, so a wipe would be observable.
    conn.execute(
        "INSERT INTO entries (kind, title, content, project) VALUES ('decision', 'keep', 'c', 'proj-bad')",
        turso::params![],
    )
    .await
    .unwrap();

    // A capsule with one bad memory category (hand-edited or older format).
    let bad = dir.join("bad.json");
    std::fs::write(
        &bad,
        r#"{
        "kind": "matcha-memory-capsule", "format": 1, "project": "proj-bad",
        "memories": [{"category": "fact", "content": "m", "project": "proj-bad"}],
        "entries": []
        }"#,
    )
    .unwrap();

    let err = capsule::import(&conn, bad.to_str().unwrap(), true)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("fact"), "the error must name the bad value: {err}");
    assert!(err.to_string().contains("CHECK"), "the error must explain the violation: {err}");

    // The project's existing row SURVIVED: the replace phase never ran.
    assert_eq!(count(&conn, "entries", "proj-bad").await, 1, "the bad import wiped the project");
    // And nothing was imported.
    let nm = matcha::query::query(
        &conn,
        "SELECT COUNT(*) FROM memories WHERE project = 'proj-bad'",
        vec![],
        |row| matcha::row::col_i64(row, 0),
    )
    .await
    .unwrap();
    assert_eq!(nm[0], 0, "the bad capsule must not import anything");

    std::fs::remove_dir_all(&dir).ok();
}

/// Timestamps travel with the row: dropping them would let the schema default
/// stamp every imported row with import time, so ORDER BY created_at would
/// reflect import order, not authoring order.
#[tokio::test(flavor = "current_thread")]
async fn roundtrip_preserves_timestamps() {
    let _g = ENV_LOCK.lock().await;
    let (dir, conn) = fresh_db("ts").await;
    // An entry with an explicit old timestamp.
    conn.execute(
        "INSERT INTO entries (kind, title, content, project, created_at, updated_at) \
         VALUES ('decision', 'old', 'c', 'proj-ts', '2020-01-01 00:00:00', '2020-01-02 00:00:00')",
        turso::params![],
    )
    .await
    .unwrap();
    let cap = dir.join("cap.json");
    capsule::export(&conn, "proj-ts", cap.to_str().unwrap()).await.unwrap();
    drop(conn);

    let (tdir, tgt) = fresh_db("ts-target").await;
    capsule::import(&tgt, cap.to_str().unwrap(), false).await.unwrap();
    let (created, updated): (String, String) = matcha::query::query(
        &tgt,
        "SELECT created_at, updated_at FROM entries WHERE project = 'proj-ts'",
        vec![],
        |row| Ok((matcha::row::col_text(row, 0)?, matcha::row::col_text(row, 1)?)),
    )
    .await
    .unwrap()
    .remove(0);
    assert_eq!(created, "2020-01-01 00:00:00", "created_at was rewritten to import time");
    assert_eq!(updated, "2020-01-02 00:00:00", "updated_at was rewritten to import time");

    std::fs::remove_dir_all(&dir).ok();
    std::fs::remove_dir_all(&tdir).ok();
}

/// A superseded skill/agent must keep its chain through a round-trip: the
/// module header claims "Supersede chains ... are rebuilt inside the import",
/// but skills and agents had no wiring — a superseded row came back pointing
/// at nothing.
#[tokio::test(flavor = "current_thread")]
async fn roundtrip_preserves_skill_and_agent_chains() {
    let _g = ENV_LOCK.lock().await;
    let (dir, conn) = fresh_db("chain").await;
    // Two skills: s1 superseded by s2.
    let s1 = skill::add(&conn, "proj-chain-old", "old", "b", "{}", "active", None)
        .await
        .unwrap();
    let s2 = skill::add(&conn, "proj-chain-new", "new", "b", "{}", "active", None)
        .await
        .unwrap();
    skill::supersede(&conn, s1, s2, "superseded").await.unwrap();
    // Two agents: a1 superseded by a2.
    let a1 = agent::add(&conn, "proj-chain-a1", "a1", "b", "persona", "", "{}", "", "subagent", "", 0, Some("proj-chain"), "active", None)
        .await
        .unwrap();
    let a2 = agent::add(&conn, "proj-chain-a2", "a2", "b", "persona", "", "{}", "", "subagent", "", 0, Some("proj-chain"), "active", None)
        .await
        .unwrap();
    agent::supersede(&conn, a1, a2, "superseded").await.unwrap();

    let cap = dir.join("cap.json");
    capsule::export(&conn, "proj-chain", cap.to_str().unwrap()).await.unwrap();
    drop(conn);

    let (tdir, tgt) = fresh_db("chain-target").await;
    capsule::import(&tgt, cap.to_str().unwrap(), false).await.unwrap();

    // The skill chain survived: proj-chain-old.superseded_by points at proj-chain-new.
    let srow = matcha::query::query(
        &tgt,
        "SELECT s.superseded_by, n.name FROM skills s LEFT JOIN skills n ON n.id = s.superseded_by WHERE s.name = 'proj-chain-old'",
        vec![],
        |row| Ok((matcha::row::col_opt_i64(row, 0)?, matcha::row::col_text(row, 1)?)),
    )
    .await
    .unwrap()
    .remove(0);
    assert!(srow.0.is_some(), "the skill's supersede chain was dropped");
    assert_eq!(srow.1, "proj-chain-new", "the skill chain points at the wrong row");

    // The agent chain survived.
    let arow = matcha::query::query(
        &tgt,
        "SELECT a.superseded_by, n.name FROM agents a LEFT JOIN agents n ON n.id = a.superseded_by WHERE a.name = 'proj-chain-a1'",
        vec![],
        |row| Ok((matcha::row::col_opt_i64(row, 0)?, matcha::row::col_text(row, 1)?)),
    )
    .await
    .unwrap()
    .remove(0);
    assert!(arow.0.is_some(), "the agent's supersede chain was dropped");
    assert_eq!(arow.1, "proj-chain-a2", "the agent chain points at the wrong row");

    std::fs::remove_dir_all(&dir).ok();
    std::fs::remove_dir_all(&tdir).ok();
}

/// chunk_key is repo-relative and global-UNIQUE, so two projects with the same
/// file path collide. Importing project A's capsule must NOT overwrite project
/// B's chunk (whose `project` column still says B) — that would corrupt B's
/// code-index recall.
#[tokio::test(flavor = "current_thread")]
async fn chunk_import_does_not_hijack_another_project() {
    let _g = ENV_LOCK.lock().await;
    let (dir, conn) = fresh_db("chunk").await;
    // Project A's chunk at the canonical key.
    conn.execute(
        "INSERT INTO chunks (chunk_key, path, kind, name, signature, doc, start_line, end_line, project) \
         VALUES ('src/auth.rs::function::login', 'src/auth.rs', 'function', 'login', 'A sig', 'A doc', 1, 5, 'proj-chunkA')",
        turso::params![],
    )
    .await
    .unwrap();
    let cap_a = dir.join("capA.json");
    capsule::export(&conn, "proj-chunkA", cap_a.to_str().unwrap()).await.unwrap();
    drop(conn);

    // Target db: project B already has the SAME chunk_key (same file path),
    // with B's own content.
    let (tdir, tgt) = fresh_db("chunk-target").await;
    tgt.execute(
        "INSERT INTO chunks (chunk_key, path, kind, name, signature, doc, start_line, end_line, project) \
         VALUES ('src/auth.rs::function::login', 'src/auth.rs', 'function', 'login', 'B sig', 'B doc', 1, 9, 'proj-chunkB')",
        turso::params![],
    )
    .await
    .unwrap();

    // Import A's capsule WITHOUT --yes (the replace-delete only touches A's
    // rows, so B's row survives the delete phase).
    capsule::import(&tgt, cap_a.to_str().unwrap(), false).await.unwrap();

    // B's chunk is UNTOUCHED: its content and project are still B's.
    let b = matcha::query::query(
        &tgt,
        "SELECT doc, project FROM chunks WHERE chunk_key = 'src/auth.rs::function::login' AND project = 'proj-chunkB'",
        vec![],
        |row| Ok((matcha::row::col_text(row, 0)?, matcha::row::col_text(row, 1)?)),
    )
    .await
    .unwrap();
    assert_eq!(b.len(), 1, "B's chunk must survive");
    assert_eq!(b[0].0, "B doc", "A's capsule overwrote B's chunk content");
    assert_eq!(b[0].1, "proj-chunkB", "B's chunk lost its project");

    std::fs::remove_dir_all(&dir).ok();
    std::fs::remove_dir_all(&tdir).ok();
}
