// Encapsulated memories — a project's memory state as one portable bundle.
//
// A "memory capsule" is the deterministic export of everything matcha knows
// about ONE project: entries, memories, findings (with their supersede
// chains), tasks, skills (+version logs), and code-index chunks, as a single
// JSON file. Vectors are NOT included — they are provider-specific and
// incomparable across machines; the import re-embeds under whatever provider
// is active (the sidecar makes that cheap).
//
// Capsules are:
//   - portable   — one JSON file, no db internals, readable by any tool
//   - reproducible — deterministic ordering; same db state → same bytes
//   - idempotent — every entity re-imports on its natural key (entries on
//     title+content, findings on title+body, tasks on description, memories
//     on content, skills on name, skill versions on log_id, agents on name,
//     agent versions on log_id, evaluations on project+subject+created_at+
//     verdict, chunks on chunk_key), so re-importing a capsule adds nothing.
//     Supersede chains and evaluation→agent links are rebuilt inside the
//     import: source ids are remapped to the target's ids before wiring.
//   - lossless on optional columns — NULLs stay NULL (tags, metadata,
//     evidence, finished_at, …), so a round-trip does not invent empties.
//
// --yes (replace) is the escape hatch for a clean re-import: it deletes the
// project's rows first (skills and their version logs included).
//
// Design rationale + restriction-model survey: docs/encapsulation.md.

use std::collections::HashMap;

use anyhow::{anyhow, Result};
use serde_json::{json, Value};
use turso::Connection;

use crate::query;

/// The bundle format version. Bump when the shape changes incompatibly.
pub const FORMAT: i64 = 1;

// ---- helpers ----------------------------------------------------------------

fn txt(v: &Value, key: &str) -> String {
    v.get(key)
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string()
}

/// An optional string column: None when the JSON value is absent or null,
/// so re-inserts preserve NULL instead of writing ''.
fn opt_txt(v: &Value, key: &str) -> Option<String> {
    match v.get(key) {
        Some(x) if !x.is_null() => x.as_str().map(|s| s.to_string()),
        _ => None,
    }
}

fn i64v(v: &Value, key: &str, default: i64) -> i64 {
    v.get(key).and_then(|x| x.as_i64()).unwrap_or(default)
}

fn opt_i64v(v: &Value, key: &str) -> Option<i64> {
    match v.get(key) {
        Some(x) if !x.is_null() => x.as_i64(),
        _ => None,
    }
}

/// Bind one param: Option<String> → NULL or Text.
fn p_text(s: &Option<String>) -> turso::Value {
    match s {
        Some(t) => turso::Value::Text(t.clone()),
        None => turso::Value::Null,
    }
}

fn p_str(s: &str) -> turso::Value {
    turso::Value::Text(s.to_string())
}

/// The bundle's array for `key` (empty when absent). Returns an owned clone
/// only in the absent case; present arrays borrow from the bundle.
fn arr<'a>(bundle: &'a Value, key: &str) -> std::borrow::Cow<'a, [Value]> {
    match bundle.get(key).and_then(|k| k.as_array()) {
        Some(a) => std::borrow::Cow::Borrowed(a),
        None => std::borrow::Cow::Owned(Vec::new()),
    }
}

// ---- export -----------------------------------------------------------------

/// Export one project's memory state to a JSON capsule. `out` is a file path;
/// `-` writes to stdout. Deterministic: rows ordered by id, arrays in fixed
/// order. Returns the number of rows exported (across entities).
pub async fn export(conn: &Connection, project: &str, out: &str) -> Result<usize> {
    let p = |v: String| vec![turso::Value::Text(v)];

    let entries = query::query(
        conn,
        "SELECT id, kind, title, content, tags, metadata, created_at, updated_at FROM entries WHERE project = ?1 ORDER BY id",
        p(project.to_string()),
        |row| {
            Ok(json!({
                "id": crate::row::col_i64(row, 0)?,
                "kind": crate::row::col_text(row, 1)?,
                "title": crate::row::col_text(row, 2)?,
                "content": crate::row::col_text(row, 3)?,
                "tags": crate::row::col_opt_text(row, 4)?,
                "metadata": crate::row::col_opt_text(row, 5)?,
                "created_at": crate::row::col_text(row, 6)?,
                "updated_at": crate::row::col_text(row, 7)?,
            }))
        },
    )
    .await?;

    let memories = query::query(
        conn,
        "SELECT id, category, content, source, created_at, last_retrieved, retrieval_count \
         FROM memories WHERE project = ?1 ORDER BY id",
        p(project.to_string()),
        |row| {
            Ok(json!({
                "id": crate::row::col_i64(row, 0)?,
                "category": crate::row::col_text(row, 1)?,
                "content": crate::row::col_text(row, 2)?,
                "source": crate::row::col_opt_text(row, 3)?,
                "created_at": crate::row::col_text(row, 4)?,
                "last_retrieved": crate::row::col_opt_text(row, 5)?,
                "retrieval_count": crate::row::col_i64(row, 6)?,
            }))
        },
    )
    .await?;

    let findings = query::query(
        conn,
        "SELECT id, title, body, evidence, status, superseded_by, created_at, updated_at FROM findings WHERE project = ?1 ORDER BY id",
        p(project.to_string()),
        |row| {
            Ok(json!({
                "id": crate::row::col_i64(row, 0)?,
                "title": crate::row::col_text(row, 1)?,
                "body": crate::row::col_text(row, 2)?,
                "evidence": crate::row::col_text(row, 3)?,
                "status": crate::row::col_text(row, 4)?,
                "superseded_by": crate::row::col_opt_i64(row, 5)?,
                "created_at": crate::row::col_text(row, 6)?,
                "updated_at": crate::row::col_text(row, 7)?,
            }))
        },
    )
    .await?;

    let tasks = query::query(
        conn,
        "SELECT id, description, status, tags, priority, started_at, finished_at FROM tasks WHERE project = ?1 ORDER BY id",
        p(project.to_string()),
        |row| {
            Ok(json!({
                "id": crate::row::col_i64(row, 0)?,
                "description": crate::row::col_text(row, 1)?,
                "status": crate::row::col_text(row, 2)?,
                "tags": crate::row::col_opt_text(row, 3)?,
                "priority": crate::row::col_i64(row, 4)?,
                "started_at": crate::row::col_text(row, 5)?,
                "finished_at": crate::row::col_opt_text(row, 6)?,
            }))
        },
    )
    .await?;

    // Skills are global (no project column), but a project's capsules usually
    // want the skills it owns. Include skills whose name is prefixed with the
    // project, plus any skill explicitly tagged with the project in evidence.
    // The patterns are escaped (escape_like) so a project name containing `%`
    // or `_` cannot widen the match — an over-broad export would flow into the
    // --yes replace path, which deletes skills globally by name.
    let proj_pat = crate::query::escape_like(project);
    let skills = query::query(
        conn,
        "SELECT id, name, title, body, evidence, status, current_version, superseded_by, created_at, updated_at \
         FROM skills WHERE name LIKE ?1 ESCAPE '\\' OR evidence LIKE ?2 ESCAPE '\\' ORDER BY id",
        vec![
            turso::Value::Text(format!("{proj_pat}%")),
            turso::Value::Text(format!("%\"project\":\"{proj_pat}\"%")),
        ],
        |row| {
            Ok(json!({
                "id": crate::row::col_i64(row, 0)?,
                "name": crate::row::col_text(row, 1)?,
                "title": crate::row::col_text(row, 2)?,
                "body": crate::row::col_text(row, 3)?,
                "evidence": crate::row::col_text(row, 4)?,
                "status": crate::row::col_text(row, 5)?,
                "current_version": crate::row::col_i64(row, 6)?,
                "superseded_by": crate::row::col_opt_i64(row, 7)?,
                "created_at": crate::row::col_text(row, 8)?,
                "updated_at": crate::row::col_text(row, 9)?,
            }))
        },
    )
    .await?;

    let skill_versions = query::query(
        conn,
        "SELECT sv.id, sv.skill_id, sv.version, sv.log_id, sv.title, sv.body, sv.evidence, sv.status, sv.created_at \
         FROM skill_versions sv JOIN skills s ON s.id = sv.skill_id \
         WHERE s.name LIKE ?1 ESCAPE '\\' OR s.evidence LIKE ?2 ESCAPE '\\' ORDER BY sv.skill_id, sv.version",
        vec![
            turso::Value::Text(format!("{proj_pat}%")),
            turso::Value::Text(format!("%\"project\":\"{proj_pat}\"%")),
        ],
        |row| {
            Ok(json!({
                "skill_id": crate::row::col_i64(row, 1)?,
                "version": crate::row::col_i64(row, 2)?,
                "log_id": crate::row::col_text(row, 3)?,
                "title": crate::row::col_text(row, 4)?,
                "body": crate::row::col_text(row, 5)?,
                "evidence": crate::row::col_text(row, 6)?,
                "status": crate::row::col_text(row, 7)?,
                "created_at": crate::row::col_text(row, 8)?,
            }))
        },
    )
    .await?;

    // Agents and their version logs. Unlike skills, agents HAVE a project
    // column, so the filter is the column itself — no name-prefix heuristic.
    // A capsule carries the agents the project owns; central agents (project
    // IS NULL) are shared and travel by other means.
    let agents = query::query(
        conn,
        "SELECT id, name, title, body, kind, rubric, evidence, model_hint, mode, permissions, \
                max_steps, status, current_version, superseded_by, created_at, updated_at \
         FROM agents WHERE project = ?1 ORDER BY id",
        p(project.to_string()),
        |row| {
            Ok(json!({
                "id": crate::row::col_i64(row, 0)?,
                "name": crate::row::col_text(row, 1)?,
                "title": crate::row::col_text(row, 2)?,
                "body": crate::row::col_text(row, 3)?,
                "kind": crate::row::col_text(row, 4)?,
                "rubric": crate::row::col_opt_text(row, 5)?,
                "evidence": crate::row::col_text(row, 6)?,
                "model_hint": crate::row::col_opt_text(row, 7)?,
                "mode": crate::row::col_text(row, 8)?,
                "permissions": crate::row::col_opt_text(row, 9)?,
                "max_steps": crate::row::col_opt_i64(row, 10)?,
                "status": crate::row::col_text(row, 11)?,
                "current_version": crate::row::col_i64(row, 12)?,
                "superseded_by": crate::row::col_opt_i64(row, 13)?,
                "created_at": crate::row::col_text(row, 14)?,
                "updated_at": crate::row::col_text(row, 15)?,
            }))
        },
    )
    .await?;

    let agent_versions = query::query(
        conn,
        "SELECT av.agent_id, av.version, av.log_id, av.title, av.body, av.kind, av.rubric, \
                av.evidence, av.model_hint, av.mode, av.permissions, av.max_steps, av.status, av.created_at \
         FROM agent_versions av JOIN agents a ON a.id = av.agent_id \
         WHERE a.project = ?1 ORDER BY av.agent_id, av.version",
        p(project.to_string()),
        |row| {
            Ok(json!({
                "agent_id": crate::row::col_i64(row, 0)?,
                "version": crate::row::col_i64(row, 1)?,
                "log_id": crate::row::col_text(row, 2)?,
                "title": crate::row::col_text(row, 3)?,
                "body": crate::row::col_text(row, 4)?,
                "kind": crate::row::col_text(row, 5)?,
                "rubric": crate::row::col_opt_text(row, 6)?,
                "evidence": crate::row::col_text(row, 7)?,
                "model_hint": crate::row::col_opt_text(row, 8)?,
                "mode": crate::row::col_text(row, 9)?,
                "permissions": crate::row::col_opt_text(row, 10)?,
                "max_steps": crate::row::col_opt_i64(row, 11)?,
                "status": crate::row::col_text(row, 12)?,
                "created_at": crate::row::col_text(row, 13)?,
            }))
        },
    )
    .await?;

    // Evaluations are the outcome channel: they reference an agent by id, and
    // that id means something different in every db. They travel with the
    // capsule and are remapped on import — the row stays readable afterwards
    // because agent_name and log_id are denormalized onto it.
    let evaluations = query::query(
        conn,
        "SELECT id, agent_id, agent_name, agent_version, log_id, subject, subject_ref, verdict, \
                summary, session_id, agent, created_at \
         FROM evaluations WHERE project = ?1 ORDER BY id",
        p(project.to_string()),
        |row| {
            Ok(json!({
                "id": crate::row::col_i64(row, 0)?,
                "agent_id": crate::row::col_opt_i64(row, 1)?,
                "agent_name": crate::row::col_opt_text(row, 2)?,
                "agent_version": crate::row::col_opt_i64(row, 3)?,
                "log_id": crate::row::col_opt_text(row, 4)?,
                "subject": crate::row::col_text(row, 5)?,
                "subject_ref": crate::row::col_opt_text(row, 6)?,
                "verdict": crate::row::col_text(row, 7)?,
                "summary": crate::row::col_opt_text(row, 8)?,
                "session_id": crate::row::col_opt_text(row, 9)?,
                "agent": crate::row::col_opt_text(row, 10)?,
                "created_at": crate::row::col_text(row, 11)?,
            }))
        },
    )
    .await?;

    let chunks = query::query(
        conn,
        "SELECT chunk_key, path, kind, name, signature, doc, start_line, end_line FROM chunks WHERE project = ?1 ORDER BY chunk_key",
        p(project.to_string()),
        |row| {
            Ok(json!({
                "chunk_key": crate::row::col_text(row, 0)?,
                "path": crate::row::col_text(row, 1)?,
                "kind": crate::row::col_text(row, 2)?,
                "name": crate::row::col_text(row, 3)?,
                "signature": crate::row::col_opt_text(row, 4)?,
                "doc": crate::row::col_opt_text(row, 5)?,
                "start_line": crate::row::col_i64(row, 6)?,
                "end_line": crate::row::col_i64(row, 7)?,
            }))
        },
    )
    .await?;

    let bundle = json!({
        "format": FORMAT,
        "kind": "matcha-memory-capsule",
        "project": project,
        "exported_at": chrono_now()?,
        // The counts mirror the bundle's arrays exactly — every entity the
        // capsule carries is counted, including the version logs. A count that
        // omits an entity (skill_versions used to be missing) makes the
        // bundle's own telemetry lie about what it holds.
        "counts": {
            "entries": entries.len(),
            "memories": memories.len(),
            "findings": findings.len(),
            "tasks": tasks.len(),
            "skills": skills.len(),
            "skill_versions": skill_versions.len(),
            "agents": agents.len(),
            "agent_versions": agent_versions.len(),
            "evaluations": evaluations.len(),
            "chunks": chunks.len(),
        },
        "entries": entries,
        "memories": memories,
        "findings": findings,
        "tasks": tasks,
        "skills": skills,
        "skill_versions": skill_versions,
        "agents": agents,
        "agent_versions": agent_versions,
        "evaluations": evaluations,
        "chunks": chunks,
    });

    let text = serde_json::to_string_pretty(&bundle)?;
    if out == "-" {
        println!("{text}");
    } else {
        std::fs::write(out, format!("{text}\n"))?;
    }
    // The returned count is the TOTAL of the counts above — the same number
    // the bundle's telemetry reports, so "exported N row(s)" and the
    // capsule's own counts can never disagree.
    Ok(entries.len()
        + memories.len()
        + findings.len()
        + tasks.len()
        + skills.len()
        + skill_versions.len()
        + agents.len()
        + agent_versions.len()
        + evaluations.len()
        + chunks.len())
}

// ---- import -----------------------------------------------------------------

/// Validate a capsule bundle's enum-shaped fields against the schema's CHECK
/// constraints BEFORE anything is written. A capsule that would violate a
/// CHECK mid-import (a hand-edited `category`, an older-format `status`) must
/// be rejected up front — with `--yes`, the replace phase deletes the
/// project's rows FIRST, so a failure part-way through would leave the project
/// wiped and partially re-imported. Validate-then-write is the only safe order
/// for a destructive import.
fn validate_bundle(bundle: &Value) -> Result<()> {
    let check = |table: &str, field: &str, allowed: &[&str]| -> Result<()> {
        for (i, item) in arr(bundle, table).iter().enumerate() {
            let v = txt(item, field);
            // Empty is allowed: the import substitutes a default for empty
            // enums (see the per-entity inserts). Only a non-empty value that
            // is not in the allowed set is a violation.
            if v.is_empty() {
                continue;
            }
            if !allowed.contains(&v.as_str()) {
                return Err(anyhow!(
                    "capsule {table}[{i}].{field} = {v:?} violates the schema CHECK (allowed: {})",
                    allowed.join(", ")
                ));
            }
        }
        Ok(())
    };
    check("entries", "kind", &["plan", "decision", "message", "code", "reference"])?;
    check("memories", "category", &["correction", "insight", "user", "discovery"])?;
    check("findings", "status", &["active", "superseded", "verified"])?;
    check("tasks", "status", &["in_progress", "completed", "abandoned"])?;
    check("skills", "status", &["active", "superseded", "verified"])?;
    check("agents", "kind", &["persona", "evaluator"])?;
    check("agents", "mode", &["primary", "subagent", "all"])?;
    check("agents", "status", &["active", "superseded", "verified"])?;
    check("agent_versions", "kind", &["persona", "evaluator"])?;
    check("agent_versions", "status", &["active", "superseded", "verified"])?;
    check("evaluations", "verdict", &["pass", "fail", "warn", "pending"])?;
    Ok(())
}

/// Import a capsule file into the target db. Every entity upserts on its
/// natural key, so re-importing the same capsule is a no-op (idempotent):
///
///   entries        (project, title, content)
///   memories       (project, content)
///   findings       (project, title, body)   — superseded_by remapped
///   tasks          (project, description)
///   skills         name (UNIQUE)            — missing versions backfilled
///   skill_versions log_id (UNIQUE, UUIDv7)
///   agents         name (UNIQUE)            — missing versions backfilled
///   agent_versions log_id (UNIQUE, UUIDv7)
///   evaluations    (project, subject, created_at, verdict) — agent_id remapped
///   chunks         chunk_key (UNIQUE)
///
/// With `replace`, the project's existing rows are deleted first (skills and
/// their version logs included) for a clean re-import. Vectors are left
/// NULL — run `matcha backfill` to embed under the active provider.
///
/// Returns per-entity inserted counts and the findings id remap (source→
/// target), which the caller may use to rewire chains.
pub async fn import(conn: &Connection, path: &str, replace: bool) -> Result<Value> {
    let raw = std::fs::read_to_string(path)
        .map_err(|e| anyhow!("read capsule {path}: {e}"))?;
    let bundle: Value = serde_json::from_str(&raw)
        .map_err(|e| anyhow!("parse capsule {path}: {e}"))?;
    if bundle.get("kind").and_then(|k| k.as_str()) != Some("matcha-memory-capsule") {
        return Err(anyhow!("not a matcha capsule (kind missing)"));
    }
    let format = bundle.get("format").and_then(|f| f.as_i64()).unwrap_or(0);
    if format > FORMAT {
        return Err(anyhow!(
            "capsule format {format} is newer than this binary supports (max {FORMAT})"
        ));
    }
    let project = bundle
        .get("project")
        .and_then(|p| p.as_str())
        .ok_or_else(|| anyhow!("capsule has no project"))?
        .to_string();
    // Validate the WHOLE bundle before touching the db: with `replace`, the
    // replace phase deletes the project's rows first, so a CHECK violation
    // discovered mid-import would leave the project wiped and partially
    // re-imported. Validate-then-write is the only safe order for a
    // destructive import.
    validate_bundle(&bundle)?;
    // The entire import is ONE transaction: every upsert and the replace-phase
    // deletes either all land or none do. A lock error or a constraint failure
    // part-way through rolls the whole thing back instead of leaving a
    // half-imported project.
    crate::query::transaction(conn, move |c| {
        crate::query::transaction::box_future(async move {
            import_inner(c, &bundle, &project, replace).await
        })
    })
    .await
}

/// The import body, run inside `import`'s transaction. Split out so the
/// transaction wrapper owns the all-or-nothing contract and this function
/// stays a straight-line sequence of upserts.
async fn import_inner(
    conn: &Connection,
    bundle: &Value,
    project: &str,
    replace: bool,
) -> Result<Value> {
    let project_v = p_str(project);

    let mut counts = serde_json::Map::new();
    if replace {
        // Clear the project's existing rows so the import is a clean replace.
        // Skills are global: delete the ones this capsule carries, plus their
        // version logs (the FK would otherwise block the skill delete).
        for table in ["entries", "memories", "findings", "tasks", "chunks"] {
            query::execute(
                conn,
                &format!("DELETE FROM {table} WHERE project = ?1"),
                vec![project_v.clone()],
            )
            .await?;
        }
        let names: Vec<String> = arr(bundle, "skills")
            .iter()
            .map(|s| txt(s, "name"))
            .collect();
        if !names.is_empty() {
            let placeholders = names.iter().map(|_| "?").collect::<Vec<_>>().join(",");
            let ids: Vec<i64> = query::query(
                conn,
                &format!("SELECT id FROM skills WHERE name IN ({placeholders})"),
                names.iter().map(|n| p_str(n)).collect(),
                |row| crate::row::col_i64(row, 0),
            )
            .await?;
            for id in ids {
                query::execute(
                    conn,
                    "DELETE FROM skill_versions WHERE skill_id = ?1",
                    vec![turso::Value::Integer(id)],
                )
                .await?;
                query::execute(
                    conn,
                    "DELETE FROM skills WHERE id = ?1",
                    vec![turso::Value::Integer(id)],
                )
                .await?;
            }
        }
        // Evaluations the capsule carries are replaced by their own natural key,
        // NOT wiped wholesale. An evaluation is a historical record that a run
        // happened; `replace` means "re-import this persona", not "erase every
        // run this project ever recorded". Deleting only the capsule's own rows
        // keeps a replace import idempotent (the upsert below would otherwise
        // blind-insert a second copy) while leaving unrelated history intact.
        for e in arr(bundle, "evaluations").iter() {
            query::execute(
                conn,
                "DELETE FROM evaluations WHERE project = ?1 AND subject = ?2 AND created_at = ?3 AND verdict = ?4",
                vec![
                    project_v.clone(),
                    p_str(&txt(e, "subject")),
                    p_str(&txt(e, "created_at")),
                    p_str(&txt(e, "verdict")),
                ],
            )
            .await?;
        }

        // Agents: delete the ones this capsule carries, plus their version logs.
        let anames: Vec<String> = arr(bundle, "agents")
            .iter()
            .map(|a| txt(a, "name"))
            .collect();
        if !anames.is_empty() {
            let placeholders = anames.iter().map(|_| "?").collect::<Vec<_>>().join(",");
            let ids: Vec<i64> = query::query(
                conn,
                &format!("SELECT id FROM agents WHERE name IN ({placeholders})"),
                anames.iter().map(|n| p_str(n)).collect(),
                |row| crate::row::col_i64(row, 0),
            )
            .await?;
            for id in ids {
                query::execute(
                    conn,
                    "DELETE FROM agent_versions WHERE agent_id = ?1",
                    vec![turso::Value::Integer(id)],
                )
                .await?;
                query::execute(
                    conn,
                    "DELETE FROM agents WHERE id = ?1",
                    vec![turso::Value::Integer(id)],
                )
                .await?;
            }
        }
    }

    // Entries: upsert on (project, title, content).
    let mut n = 0;
    for e in arr(bundle, "entries").iter() {
        let title = txt(e, "title");
        let content = txt(e, "content");
        let exists = query::query(
            conn,
            "SELECT id FROM entries WHERE project = ?1 AND title = ?2 AND content = ?3 LIMIT 1",
            vec![project_v.clone(), p_str(&title), p_str(&content)],
            |row| crate::row::col_i64(row, 0),
        )
        .await?;
        if !exists.is_empty() && !replace {
            continue;
        }
        query::execute(
            conn,
            "INSERT INTO entries (kind, title, content, tags, metadata, project, embedding, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULL, ?7, ?8)",
            vec![
                p_str(&{ let s = txt(e, "kind"); if s.is_empty() { "reference".to_string() } else { s } }),
                p_str(&title),
                p_str(&content),
                p_text(&opt_txt(e, "tags")),
                p_text(&opt_txt(e, "metadata")),
                project_v.clone(),
                // Timestamps travel with the row: dropping them would let the
                // schema default stamp every imported row with import time, so
                // ORDER BY created_at reflected import order, not authoring
                // order — "old" knowledge suddenly sorts as new.
                p_str(&txt(e, "created_at")),
                p_str(&txt(e, "updated_at")),
            ],
        )
        .await?;
        n += 1;
    }
    counts.insert("entries".into(), json!(n));

    // Memories: upsert on (project, content). Retrieval signals travel with
    // the row (they are the point of a migrated brain).
    let mut n = 0;
    for m in arr(bundle, "memories").iter() {
        let content = txt(m, "content");
        let exists = query::query(
            conn,
            "SELECT id FROM memories WHERE project = ?1 AND content = ?2 LIMIT 1",
            vec![project_v.clone(), p_str(&content)],
            |row| crate::row::col_i64(row, 0),
        )
        .await?;
        if !exists.is_empty() && !replace {
            continue;
        }
        query::execute(
            conn,
            "INSERT INTO memories (category, content, project, source, embedding, created_at, last_retrieved, retrieval_count) \
             VALUES (?1, ?2, ?3, ?4, NULL, ?5, ?6, ?7)",
            vec![
                p_str(&txt(m, "category")),
                p_str(&content),
                project_v.clone(),
                p_text(&opt_txt(m, "source")),
                p_str(&txt(m, "created_at")),
                p_text(&opt_txt(m, "last_retrieved")),
                turso::Value::Integer(i64v(m, "retrieval_count", 0)),
            ],
        )
        .await?;
        n += 1;
    }
    counts.insert("memories".into(), json!(n));

    // Findings: upsert on (project, title, body). Insert first with a NULL
    // superseded_by, then wire the chains: the capsule's source ids are
    // remapped to the target's ids (a blind copy would point superseded_by at
    // whatever row happens to hold that id in the target db).
    //
    // NOTE: one remap per entity table — findings and skills both number
    // from id 1, so a shared map would silently cross-wire chains.
    let mut finding_remap: HashMap<i64, i64> = HashMap::new();
    // (target_id, superseded_by source id) pairs, wired after every row is
    // in: a chain can point FORWARD (f1 → f2 with f2.id > f1.id), and
    // one-pass wiring would miss it.
    let mut chain_wiring: Vec<(i64, i64)> = Vec::new();
    let mut n = 0;
    for f in arr(bundle, "findings").iter() {
        let title = txt(f, "title");
        let body = txt(f, "body");
        let src_id = i64v(f, "id", 0);
        let exists = query::query(
            conn,
            "SELECT id FROM findings WHERE project = ?1 AND title = ?2 AND body = ?3 LIMIT 1",
            vec![project_v.clone(), p_str(&title), p_str(&body)],
            |row| crate::row::col_i64(row, 0),
        )
        .await?;
        let target_id = if let Some(&id) = exists.first() {
            finding_remap.insert(src_id, id);
            if !replace {
                continue;
            }
            id
        } else {
            query::execute(
                conn,
                "INSERT INTO findings (title, body, evidence, project, status, superseded_by, embedding, created_at, updated_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, NULL, NULL, ?6, ?7)",
                vec![
                    p_str(&title),
                    p_str(&body),
                    p_str(&{ let s = txt(f, "evidence"); if s.is_empty() { "{}".to_string() } else { s } }),
                    project_v.clone(),
                    p_str(&{ let s = txt(f, "status"); if s.is_empty() { "active".to_string() } else { s } }),
                    p_str(&txt(f, "created_at")),
                    p_str(&txt(f, "updated_at")),
                ],
            )
            .await?;
            let id = conn.last_insert_rowid();
            finding_remap.insert(src_id, id);
            n += 1;
            id
        };
        if let Some(dst) = opt_i64v(f, "superseded_by") {
            chain_wiring.push((target_id, dst));
        }
    }
    // Wire superseded_by through the remap (only when the chain's target is
    // in this capsule; a dangling pointer is left NULL, not guessed).
    for (target_id, dst) in chain_wiring {
        if let Some(&mapped) = finding_remap.get(&dst) {
            query::execute(
                conn,
                "UPDATE findings SET superseded_by = ?1 WHERE id = ?2",
                vec![turso::Value::Integer(mapped), turso::Value::Integer(target_id)],
            )
            .await?;
        }
    }
    counts.insert("findings".into(), json!(n));

    // Tasks: upsert on (project, description).
    let mut n = 0;
    for t in arr(bundle, "tasks").iter() {
        let description = txt(t, "description");
        let exists = query::query(
            conn,
            "SELECT id FROM tasks WHERE project = ?1 AND description = ?2 LIMIT 1",
            vec![project_v.clone(), p_str(&description)],
            |row| crate::row::col_i64(row, 0),
        )
        .await?;
        if !exists.is_empty() && !replace {
            continue;
        }
        query::execute(
            conn,
            "INSERT INTO tasks (description, project, status, tags, priority, started_at, finished_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            vec![
                p_str(&description),
                project_v.clone(),
                p_str(&{ let s = txt(t, "status"); if s.is_empty() { "in_progress".to_string() } else { s } }),
                p_text(&opt_txt(t, "tags")),
                turso::Value::Integer(i64v(t, "priority", 0)),
                p_str(&txt(t, "started_at")),
                p_text(&opt_txt(t, "finished_at")),
            ],
        )
        .await?;
        n += 1;
    }
    counts.insert("tasks".into(), json!(n));

    // Skills: upsert on name (UNIQUE). Existing skills keep their id and get
    // missing versions backfilled below (so a partial capsule heals itself).
    // `skill_remap` maps the capsule's source skill_id → the target's id so
    // version rows can be re-pointed. Supersede chains are wired after every
    // row is in (a chain can point FORWARD), same discipline as findings.
    let mut n = 0;
    let mut skill_remap: HashMap<i64, i64> = HashMap::new();
    let mut skill_chain_wiring: Vec<(i64, i64)> = Vec::new();
    for s in arr(bundle, "skills").iter() {
        let name = txt(s, "name");
        let src_id = i64v(s, "id", 0);
        let exists = query::query(
            conn,
            "SELECT id FROM skills WHERE name = ?1 LIMIT 1",
            vec![p_str(&name)],
            |row| crate::row::col_i64(row, 0),
        )
        .await?;
        let id = if let Some(&id) = exists.first() {
            id
        } else {
            query::execute(
                conn,
                "INSERT INTO skills (name, title, body, evidence, status, current_version, superseded_by, embedding, created_at, updated_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULL, NULL, ?7, ?8)",
                vec![
                    p_str(&name),
                    p_str(&txt(s, "title")),
                    p_str(&txt(s, "body")),
                    p_str(&{ let s = txt(s, "evidence"); if s.is_empty() { "{}".to_string() } else { s } }),
                    p_str(&{ let s = txt(s, "status"); if s.is_empty() { "active".to_string() } else { s } }),
                    turso::Value::Integer(i64v(s, "current_version", 1)),
                    p_str(&txt(s, "created_at")),
                    p_str(&txt(s, "updated_at")),
                ],
            )
            .await?;
            let id = conn.last_insert_rowid();
            n += 1;
            id
        };
        skill_remap.insert(src_id, id);
        if let Some(dst) = opt_i64v(s, "superseded_by") {
            skill_chain_wiring.push((id, dst));
        }
    }
    // Wire superseded_by through the remap (only when the chain's target is in
    // this capsule; a dangling pointer is left NULL, not guessed).
    for (target_id, dst) in skill_chain_wiring {
        if let Some(&mapped) = skill_remap.get(&dst) {
            query::execute(
                conn,
                "UPDATE skills SET superseded_by = ?1 WHERE id = ?2",
                vec![turso::Value::Integer(mapped), turso::Value::Integer(target_id)],
            )
            .await?;
        }
    }
    counts.insert("skills".into(), json!(n));

    // Skill versions: upsert on log_id (UNIQUE, UUIDv7 — stable across
    // machines). skill_id is remapped through skill_remap.
    let mut n = 0;
    for v in arr(bundle, "skill_versions").iter() {
        let log_id = txt(v, "log_id");
        let exists = query::query(
            conn,
            "SELECT id FROM skill_versions WHERE log_id = ?1 LIMIT 1",
            vec![p_str(&log_id)],
            |row| crate::row::col_i64(row, 0),
        )
        .await?;
        if !exists.is_empty() && !replace {
            continue;
        }
        let src_skill = i64v(v, "skill_id", 0);
        let Some(&skill_id) = skill_remap.get(&src_skill) else {
            // Version whose parent skill is not in this capsule: skip rather
            // than attach it to an arbitrary row.
            continue;
        };
        query::execute(
            conn,
            "INSERT OR IGNORE INTO skill_versions (skill_id, version, log_id, title, body, evidence, status, created_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            vec![
                turso::Value::Integer(skill_id),
                turso::Value::Integer(i64v(v, "version", 1)),
                p_str(&log_id),
                p_str(&txt(v, "title")),
                p_str(&txt(v, "body")),
                p_str(&txt(v, "evidence")),
                p_str(&txt(v, "status")),
                p_str(&txt(v, "created_at")),
            ],
        )
        .await?;
        n += 1;
    }
    counts.insert("skill_versions".into(), json!(n));

    // Agents: upsert on name (UNIQUE). Existing agents keep their id; the
    // version log is backfilled below so a partial capsule heals itself.
    //
    // Scope is deliberately NOT taken from the capsule: `project` is the one
    // thing that differs between the source db and this one, and the caller
    // imports into the project the capsule declares. A central agent (NULL
    // project) stays central — importing it must not silently scope it to a
    // project the source never associated it with.
    let mut n = 0;
    let mut agent_remap: HashMap<i64, i64> = HashMap::new();
    let mut agent_chain_wiring: Vec<(i64, i64)> = Vec::new();
    for a in arr(bundle, "agents").iter() {
        let name = txt(a, "name");
        let src_id = i64v(a, "id", 0);
        let exists = query::query(
            conn,
            "SELECT id FROM agents WHERE name = ?1 LIMIT 1",
            vec![p_str(&name)],
            |row| crate::row::col_i64(row, 0),
        )
        .await?;
        let id = if let Some(&id) = exists.first() {
            id
        } else {
            query::execute(
                conn,
                "INSERT INTO agents (name, title, body, kind, rubric, evidence, model_hint, mode, \
                     permissions, max_steps, project, status, current_version, superseded_by, \
                     embedding, created_at, updated_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, NULL, NULL, ?14, ?15)",
                vec![
                    p_str(&name),
                    p_str(&txt(a, "title")),
                    p_str(&txt(a, "body")),
                    p_str(&{ let s = txt(a, "kind"); if s.is_empty() { "persona".to_string() } else { s } }),
                    p_text(&opt_txt(a, "rubric")),
                    p_str(&{ let s = txt(a, "evidence"); if s.is_empty() { "{}".to_string() } else { s } }),
                    p_text(&opt_txt(a, "model_hint")),
                    p_str(&{ let s = txt(a, "mode"); if s.is_empty() { "subagent".to_string() } else { s } }),
                    p_text(&opt_txt(a, "permissions")),
                    match opt_i64v(a, "max_steps") {
                        Some(v) => turso::Value::Integer(v),
                        None => turso::Value::Null,
                    },
                    project_v.clone(),
                    p_str(&{ let s = txt(a, "status"); if s.is_empty() { "active".to_string() } else { s } }),
                    turso::Value::Integer(i64v(a, "current_version", 1)),
                    p_str(&txt(a, "created_at")),
                    p_str(&txt(a, "updated_at")),
                ],
            )
            .await?;
            let id = conn.last_insert_rowid();
            n += 1;
            id
        };
        agent_remap.insert(src_id, id);
        if let Some(dst) = opt_i64v(a, "superseded_by") {
            agent_chain_wiring.push((id, dst));
        }
    }
    // Wire superseded_by through the remap (only when the chain's target is in
    // this capsule; a dangling pointer is left NULL, not guessed).
    for (target_id, dst) in agent_chain_wiring {
        if let Some(&mapped) = agent_remap.get(&dst) {
            query::execute(
                conn,
                "UPDATE agents SET superseded_by = ?1 WHERE id = ?2",
                vec![turso::Value::Integer(mapped), turso::Value::Integer(target_id)],
            )
            .await?;
        }
    }
    counts.insert("agents".into(), json!(n));

    // Agent versions: upsert on log_id (UNIQUE, UUIDv7 — stable across
    // machines). agent_id is remapped through agent_remap.
    let mut n = 0;
    for v in arr(bundle, "agent_versions").iter() {
        let log_id = txt(v, "log_id");
        let exists = query::query(
            conn,
            "SELECT id FROM agent_versions WHERE log_id = ?1 LIMIT 1",
            vec![p_str(&log_id)],
            |row| crate::row::col_i64(row, 0),
        )
        .await?;
        if !exists.is_empty() && !replace {
            continue;
        }
        let src_agent = i64v(v, "agent_id", 0);
        let Some(&agent_id) = agent_remap.get(&src_agent) else {
            // Version whose parent agent is not in this capsule: skip rather
            // than attach it to an arbitrary row.
            continue;
        };
        query::execute(
            conn,
            "INSERT OR IGNORE INTO agent_versions (agent_id, version, log_id, title, body, kind, \
                 rubric, evidence, model_hint, mode, permissions, max_steps, status, created_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
            vec![
                turso::Value::Integer(agent_id),
                turso::Value::Integer(i64v(v, "version", 1)),
                p_str(&log_id),
                p_str(&txt(v, "title")),
                p_str(&txt(v, "body")),
                p_str(&{ let s = txt(v, "kind"); if s.is_empty() { "persona".to_string() } else { s } }),
                p_text(&opt_txt(v, "rubric")),
                p_str(&txt(v, "evidence")),
                p_text(&opt_txt(v, "model_hint")),
                p_text(&opt_txt(v, "mode")),
                p_text(&opt_txt(v, "permissions")),
                match opt_i64v(v, "max_steps") {
                    Some(x) => turso::Value::Integer(x),
                    None => turso::Value::Null,
                },
                p_str(&txt(v, "status")),
                p_str(&txt(v, "created_at")),
            ],
        )
        .await?;
        n += 1;
    }
    counts.insert("agent_versions".into(), json!(n));

    // Evaluations: upsert on (project, subject, created_at, verdict). The
    // second pass remaps agent_id from the capsule's ids to this db's — the
    // same discipline findings and skill versions already use. Without it an
    // evaluation would point at whatever row happens to hold that id here.
    let mut n = 0;
    for e in arr(bundle, "evaluations").iter() {
        let subject = txt(e, "subject");
        let created_at = txt(e, "created_at");
        let verdict = txt(e, "verdict");
        let exists = query::query(
            conn,
            "SELECT id FROM evaluations WHERE project = ?1 AND subject = ?2 AND created_at = ?3 AND verdict = ?4 LIMIT 1",
            vec![
                project_v.clone(),
                p_str(&subject),
                p_str(&created_at),
                p_str(&verdict),
            ],
            |row| crate::row::col_i64(row, 0),
        )
        .await?;
        if !exists.is_empty() && !replace {
            continue;
        }
        // Remap the agent id when the capsule's agent arrived in this import;
        // otherwise keep NULL. An evaluation whose agent did not travel still
        // says which agent it was — that is what agent_name is for.
        let agent_id = opt_i64v(e, "agent_id")
            .and_then(|src| agent_remap.get(&src).copied());
        query::execute(
            conn,
            "INSERT INTO evaluations (agent_id, agent_name, agent_version, log_id, subject, \
                 subject_ref, verdict, summary, project, session_id, agent, created_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            vec![
                match agent_id {
                    Some(id) => turso::Value::Integer(id),
                    None => turso::Value::Null,
                },
                p_text(&opt_txt(e, "agent_name")),
                match opt_i64v(e, "agent_version") {
                    Some(x) => turso::Value::Integer(x),
                    None => turso::Value::Null,
                },
                p_text(&opt_txt(e, "log_id")),
                p_str(&subject),
                p_text(&opt_txt(e, "subject_ref")),
                p_str(&{ let s = txt(e, "verdict"); if s.is_empty() { "pending".to_string() } else { s } }),
                p_text(&opt_txt(e, "summary")),
                project_v.clone(),
                p_text(&opt_txt(e, "session_id")),
                p_text(&opt_txt(e, "agent")),
                p_str(&created_at),
            ],
        )
        .await?;
        n += 1;
    }
    counts.insert("evaluations".into(), json!(n));

    // Chunks: upsert on chunk_key (UNIQUE, stable across edits). chunk_key is
    // repo-relative (`path::kind::name`), so two projects that both contain
    // `src/auth.rs` produce the SAME key. The conflict path therefore only
    // updates when the existing row belongs to THIS project: overwriting
    // another project's chunk (while its `project` column still says the other
    // project) would corrupt that project's code-index recall — its searches
    // would serve this capsule's documentation. A same-key row from another
    // project is left untouched.
    let mut n = 0;
    for c in arr(bundle, "chunks").iter() {
        query::execute(
            conn,
            "INSERT INTO chunks (chunk_key, path, kind, name, signature, doc, start_line, end_line, project, embedding) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, NULL) \
             ON CONFLICT(project, chunk_key) DO UPDATE SET signature=excluded.signature, doc=excluded.doc, \
               start_line=excluded.start_line, end_line=excluded.end_line \
               WHERE chunks.project = excluded.project",
            vec![
                p_str(&txt(c, "chunk_key")),
                p_str(&txt(c, "path")),
                p_str(&txt(c, "kind")),
                p_str(&txt(c, "name")),
                p_text(&opt_txt(c, "signature")),
                p_text(&opt_txt(c, "doc")),
                turso::Value::Integer(i64v(c, "start_line", 0)),
                turso::Value::Integer(i64v(c, "end_line", 0)),
                project_v.clone(),
            ],
        )
        .await?;
        n += 1;
    }
    counts.insert("chunks".into(), json!(n));

    crate::db::ensure_project(conn, project, "").await?;
    Ok(json!({"project": project, "imported": counts}))
}

/// Current UTC timestamp (no chrono dep; the db uses datetime('now') too).
fn chrono_now() -> Result<String> {
    use std::time::{SystemTime, UNIX_EPOCH};
    let secs = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    let days = secs / 86400;
    let time = secs % 86400;
    // Civil-date from days (Howard Hinnant's algorithm).
    let z = days + 719468;
    let era = z / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    Ok(format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        time / 3600,
        (time % 3600) / 60,
        time % 60
    ))
}
