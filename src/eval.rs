// The evaluation loop: one row per run of one agent version against one
// subject, and the findings that run produced.
//
// matcha records intent and outcome. It does NOT run the agent and does NOT
// call a model — that is the harness's job, and a store that grew a model call
// would stop being a store. So `start` writes a `pending` row pinned to an
// exact agent version and `record` closes it with a verdict.
//
// Why pin `agent_version` + `log_id` and not just the agent: an evaluation is a
// historical record. "This persona passed on this diff" is meaningless a week
// later if the persona changed; "version 3, log 01a24… , passed" is still true.
// The version log is UUIDv7 precisely so it is stable across machines and
// capsules, which is what makes the pin survive a restore.
//
// Linking findings: `eval record --finding 1,2,3` stamps each finding's
// evidence with {"eval_id": N} rather than adding a column to `findings` or a
// join table. The link is then a query (`json_extract(evidence,'$.eval_id')`),
// it survives a capsule round-trip for free because evidence already travels,
// and the schema stays append-only. The cost is that the link is not a foreign
// key — so it is never the only record of something that matters; the verdict
// itself lives on the evaluation row.
//
// Tripwires (see the plan): matcha must never compute a `score` column here,
// and `eval start` must never grow a `--provider` flag. Either one means this
// has stopped being storage and become orchestration.

use anyhow::{anyhow, Result};
use serde_json::{json, Value};
use turso::Connection;

/// One evaluation run.
#[derive(Debug, Clone)]
pub struct Evaluation {
    pub id: i64,
    pub agent_id: Option<i64>,
    pub agent_name: Option<String>,
    pub agent_version: Option<i64>,
    pub log_id: Option<String>,
    pub subject: String,
    pub subject_ref: Option<String>,
    pub verdict: String,
    pub summary: Option<String>,
    pub project: Option<String>,
    pub session_id: Option<String>,
    pub agent: Option<String>,
    pub created_at: String,
}

const COLS: &str = "id, agent_id, agent_name, agent_version, log_id, subject, subject_ref, \
                    verdict, summary, project, session_id, agent, created_at";

const VERDICTS: [&str; 4] = ["pending", "pass", "fail", "warn"];

fn row_to_eval(row: &turso::Row) -> Result<Evaluation> {
    Ok(Evaluation {
        id: crate::row::col_i64(row, 0)?,
        agent_id: crate::row::col_opt_i64(row, 1)?,
        agent_name: crate::row::col_opt_text(row, 2)?,
        agent_version: crate::row::col_opt_i64(row, 3)?,
        log_id: crate::row::col_opt_text(row, 4)?,
        subject: crate::row::col_text(row, 5)?,
        subject_ref: crate::row::col_opt_text(row, 6)?,
        verdict: crate::row::col_text(row, 7)?,
        summary: crate::row::col_opt_text(row, 8)?,
        project: crate::row::col_opt_text(row, 9)?,
        session_id: crate::row::col_opt_text(row, 10)?,
        agent: crate::row::col_opt_text(row, 11)?,
        created_at: crate::row::col_text(row, 12)?,
    })
}

/// Record the intent to run an agent against a subject. Returns the new row id.
///
/// The row starts `pending` and is pinned to the agent's CURRENT version at the
/// moment of the call — not to whatever version is current when it is closed.
/// That pin is the whole point: the verdict must describe the persona that
/// actually ran.
#[allow(clippy::too_many_arguments)]
pub async fn start(
    conn: &Connection,
    agent_name: &str,
    subject: &str,
    subject_ref: &str,
    project: Option<&str>,
    session_id: Option<&str>,
    agent: Option<&str>,
) -> Result<i64> {
    if agent_name.trim().is_empty() {
        return Err(anyhow!("eval start requires --agent"));
    }
    if subject.trim().is_empty() {
        return Err(anyhow!("eval start requires --subject"));
    }
    if !subject_ref.trim().is_empty() {
        // Validated at write time, not read time: a capsule or a hand-edit that
        // smuggled in bad JSON should fail here, where the caller is present.
        serde_json::from_str::<Value>(subject_ref.trim())
            .map_err(|e| anyhow!("--subject-ref must be valid JSON: {e}"))?;
    }
    let a = crate::agent::by_name(conn, agent_name).await?
        .ok_or_else(|| anyhow!("agent {agent_name:?} not found"))?;

    let sql = "INSERT INTO evaluations (agent_id, agent_name, agent_version, log_id, subject, \
         subject_ref, verdict, project, session_id, agent) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'pending', ?7, ?8, ?9)";
    // Pin to the exact version row, so a later `agent update` cannot retroactively
    // change what this run was measured against. A missing version row means the
    // agent's current_version has no log behind it (a non-atomic update raced
    // between the version bump and the log insert) — the pin would lie about
    // which persona ran, so refuse rather than record an unverifiable pin.
    let versions = crate::agent::versions(conn, a.id).await?;
    let pinned = versions
        .iter()
        .rev()
        .find(|v| v.version == a.current_version)
        .ok_or_else(|| {
            anyhow!(
                "agent {agent_name:?} is at v{} but no version log exists for that version \
                 (the agent's version and its log are out of sync; re-add the agent or fix the log)",
                a.current_version
            )
        })?;
    let log_id = pinned.log_id.clone();

    crate::query::execute(
        conn,
        sql,
        vec![
            turso::Value::Integer(a.id),
            turso::Value::Text(a.name.clone()),
            turso::Value::Integer(a.current_version),
            turso::Value::Text(log_id),
            turso::Value::Text(subject.trim().to_string()),
            match subject_ref.trim() {
                "" => turso::Value::Null,
                s => turso::Value::Text(s.to_string()),
            },
            match project {
                Some(p) => turso::Value::Text(p.to_string()),
                None => turso::Value::Null,
            },
            match session_id {
                Some(s) => turso::Value::Text(s.to_string()),
                None => turso::Value::Null,
            },
            match agent {
                Some(s) => turso::Value::Text(s.to_string()),
                None => turso::Value::Null,
            },
        ],
    )
    .await?;
    Ok(conn.last_insert_rowid())
}

/// Close a pending run with a verdict and link the findings it produced, in
/// ONE transaction: either the verdict and every finding link land, or none
/// does. The previous shape committed the verdict first and linked findings
/// second, so a bad `--finding` id (or a lock error past retries) left the
/// evaluation closed with its findings unlinked and unrecoverable — the
/// re-record was refused by the "already closed" guard.
///
/// Returns the number of findings linked.
pub async fn record_with_findings(
    conn: &Connection,
    id: i64,
    verdict: &str,
    summary: &str,
    finding_ids: &[i64],
) -> Result<usize> {
    // Own the inputs: the transaction's boxed future borrows only the
    // connection, so owned data (moved into the future) has no lifetime
    // entanglement with the HRTB closure signature.
    let verdict = verdict.to_string();
    let summary = summary.to_string();
    let finding_ids: Vec<i64> = finding_ids.to_vec();
    crate::query::transaction(conn, move |c| crate::query::transaction::box_future(async move {
        // Validate the verdict shape before touching the db.
        if !VERDICTS.contains(&verdict.as_str()) {
            return Err(anyhow!(
                "verdict must be pending|pass|fail|warn, got {verdict:?}"
            ));
        }
        // Validate every finding id BEFORE closing anything: a bad id must
        // fail the whole operation, not half-apply it.
        for fid in &finding_ids {
            let rows = crate::query::query(
                c,
                "SELECT 1 FROM findings WHERE id = ?1",
                vec![turso::Value::Integer(*fid)],
                |_row| Ok(()),
            )
            .await?;
            if rows.is_empty() {
                return Err(anyhow!("finding {fid} not found"));
            }
        }
        // Close the run: the UPDATE is guarded on verdict='pending' so two
        // concurrent closes cannot both succeed (the second sees 0 rows).
        let sql = if summary.trim().is_empty() {
            "UPDATE evaluations SET verdict = ?1 WHERE id = ?2 AND verdict = 'pending'"
                .to_string()
        } else {
            "UPDATE evaluations SET verdict = ?1, summary = ?2 WHERE id = ?3 AND verdict = 'pending'"
                .to_string()
        };
        let params = if summary.trim().is_empty() {
            vec![
                turso::Value::Text(verdict.to_string()),
                turso::Value::Integer(id),
            ]
        } else {
            vec![
                turso::Value::Text(verdict.to_string()),
                turso::Value::Text(summary.trim().to_string()),
                turso::Value::Integer(id),
            ]
        };
        let n = crate::query::execute(c, &sql, params).await?;
        if n == 0 {
            // Either the row is gone or it was already closed. Distinguish
            // them for the caller's sake.
            let existing = by_id(c, id).await?;
            return Err(match existing {
                None => anyhow!("evaluation {id} not found"),
                Some(e) => anyhow!(
                    "evaluation {id} already closed with verdict {:?} (start a new run to re-measure)",
                    e.verdict
                ),
            });
        }
        // Link the findings (already validated above).
        let mut linked = 0;
        for fid in finding_ids {
            let rows = crate::query::query(
                c,
                "SELECT evidence FROM findings WHERE id = ?1",
                vec![turso::Value::Integer(fid)],
                |row| crate::row::col_text(row, 0),
            )
            .await?;
            let Some(evidence) = rows.first() else {
                return Err(anyhow!("finding {fid} not found"));
            };
            // Merge rather than overwrite: an existing eval_id is replaced, and
            // every other key survives. Malformed evidence is REJECTED, not
            // replaced — silently discarding a finding's file/line pointers to
            // record a link would be a bad trade (the doc contract).
            let obj: Value = serde_json::from_str(evidence)
                .map_err(|_| anyhow!("finding {fid} has non-object evidence"))?;
            let mut map = obj
                .as_object()
                .ok_or_else(|| anyhow!("finding {fid} has non-object evidence"))?
                .clone();
            map.insert("eval_id".to_string(), json!(id));
            crate::query::execute(
                c,
                "UPDATE findings SET evidence = ?1 WHERE id = ?2",
                vec![
                    turso::Value::Text(Value::Object(map).to_string()),
                    turso::Value::Integer(fid),
                ],
            )
            .await?;
            linked += 1;
        }
        Ok(linked)
    }))
    .await
}

/// Close a pending run with a verdict. The verdict is supplied by the caller
/// (the harness, or a human); matcha never derives one.
pub async fn record(conn: &Connection, id: i64, verdict: &str, summary: &str) -> Result<()> {
    record_with_findings(conn, id, verdict, summary, &[]).await?;
    Ok(())
}

/// Stamp findings with the evaluation they came from.
///
/// The link lives in `findings.evidence` as `{"eval_id": N}` — merged into the
/// existing JSON, never replacing it. Evidence is what a finding is made of;
/// losing the file/line pointers to record a link would be a bad trade.
pub async fn link_findings(conn: &Connection, eval_id: i64, finding_ids: &[i64]) -> Result<usize> {
    let mut n = 0;
    for fid in finding_ids {
        let rows = crate::query::query(
            conn,
            "SELECT evidence FROM findings WHERE id = ?1",
            vec![turso::Value::Integer(*fid)],
            |row| crate::row::col_text(row, 0),
        )
        .await?;
        let Some(evidence) = rows.first() else {
            return Err(anyhow!("finding {fid} not found"));
        };
        // Merge rather than overwrite: an existing eval_id is replaced, and
        // every other key survives. Malformed evidence is REJECTED, not
        // replaced — silently discarding a finding's file/line pointers to
        // record a link would be a bad trade (the doc contract above).
        let obj: Value = serde_json::from_str(evidence)
            .map_err(|_| anyhow!("finding {fid} has non-object evidence"))?;
        let map = obj
            .as_object()
            .ok_or_else(|| anyhow!("finding {fid} has non-object evidence"))?;
        let mut merged = map.clone();
        merged.insert("eval_id".to_string(), json!(eval_id));
        crate::query::execute(
            conn,
            "UPDATE findings SET evidence = ?1 WHERE id = ?2",
            vec![
                turso::Value::Text(Value::Object(merged).to_string()),
                turso::Value::Integer(*fid),
            ],
        )
        .await?;
        n += 1;
    }
    Ok(n)
}

pub async fn by_id(conn: &Connection, id: i64) -> Result<Option<Evaluation>> {
    let mut rows = crate::query::query(
        conn,
        &format!("SELECT {COLS} FROM evaluations WHERE id = ?1"),
        vec![turso::Value::Integer(id)],
        row_to_eval,
    )
    .await?;
    Ok(rows.pop())
}

/// List evaluations, newest first.
pub async fn list(
    conn: &Connection,
    agent_name: Option<&str>,
    verdict: Option<&str>,
    project: Option<&str>,
    k: usize,
) -> Result<Vec<Evaluation>> {
    let mut sql = format!("SELECT {COLS} FROM evaluations WHERE 1=1");
    let mut params: Vec<turso::Value> = vec![];
    let mut n = 0;
    if let Some(a) = agent_name {
        n += 1;
        sql.push_str(&format!(" AND agent_name = ?{n}"));
        params.push(turso::Value::Text(a.to_string()));
    }
    if let Some(v) = verdict {
        n += 1;
        sql.push_str(&format!(" AND verdict = ?{n}"));
        params.push(turso::Value::Text(v.to_string()));
    }
    if let Some(p) = project {
        n += 1;
        sql.push_str(&format!(" AND project = ?{n}"));
        params.push(turso::Value::Text(p.to_string()));
    }
    n += 1;
    sql.push_str(&format!(" ORDER BY id DESC LIMIT ?{n}"));
    params.push(turso::Value::Integer(k as i64));
    crate::query::query(conn, &sql, params, row_to_eval).await
}

/// The findings linked to one evaluation, by the `eval_id` stamped in their
/// evidence. Ordered by id so the rendering is deterministic.
///
/// The `json_valid(evidence)` guard is load-bearing: `json_extract` on a
/// malformed evidence value raises a parse error that aborts the WHOLE query,
/// so one hand-edited (or query-escape-hatch-corrupted) findings row would
/// break `eval show` for every evaluation. The guard makes a bad row inert —
/// it simply does not match — instead of taking the view down.
pub async fn findings_for(conn: &Connection, eval_id: i64) -> Result<Vec<crate::finding::Finding>> {
    let sql = "SELECT id, title, body, evidence, project, status, superseded_by, created_at, updated_at \
               FROM findings WHERE json_valid(evidence) AND json_extract(evidence, '$.eval_id') = ?1 ORDER BY id";
    crate::query::query(
        conn,
        sql,
        vec![turso::Value::Integer(eval_id)],
        |row| {
            Ok(crate::finding::Finding {
                id: crate::row::col_i64(row, 0)?,
                title: crate::row::col_text(row, 1)?,
                body: crate::row::col_text(row, 2)?,
                evidence: crate::row::col_text(row, 3)?,
                project: crate::row::col_text(row, 4)?,
                status: crate::row::col_text(row, 5)?,
                superseded_by: crate::row::col_opt_i64(row, 6)?,
                created_at: crate::row::col_text(row, 7)?,
                updated_at: crate::row::col_text(row, 8)?,
            })
        },
    )
    .await
}

/// The exact rubric this run was measured against — resolved from the pinned
/// log_id, so a rubric edit after the fact cannot rewrite history.
pub async fn rubric_for(conn: &Connection, eval: &Evaluation) -> Result<Option<String>> {
    let Some(log_id) = eval.log_id.as_deref() else {
        return Ok(None);
    };
    let rows = crate::query::query(
        conn,
        "SELECT rubric FROM agent_versions WHERE log_id = ?1",
        vec![turso::Value::Text(log_id.to_string())],
        |row| crate::row::col_opt_text(row, 0),
    )
    .await?;
    Ok(rows.into_iter().next().flatten())
}