// Agents — a durable registry of persona artifacts (scaffolded pre-prompts,
// evaluator rubrics, role configs) with a current version + UUIDv7 version
// log, mirroring the skills/findings discipline (status + superseded_by).
//
// A skill is knowledge loaded INTO context; an agent is a persona
// materialized INTO a harness. Same evidence + supersede discipline, different
// field set (kind, rubric, mode, model hint, neutral permission intent).
//
// matcha stores and renders these; it never runs them. See docs/agents.md.

use anyhow::{anyhow, Result};
use turso::Connection;

/// A stored agent persona (the current version's fields).
#[derive(Debug, Clone)]
pub struct Agent {
    pub id: i64,
    pub name: String,
    pub title: String,
    pub body: String,
    pub kind: String,
    pub rubric: Option<String>,
    pub evidence: String,
    pub model_hint: Option<String>,
    pub mode: String,
    pub permissions: Option<String>,
    pub max_steps: Option<i64>,
    /// NULL = central/global; a value = project-scoped. Same convention as
    /// memories: one schema, the WHERE clause is the scope.
    pub project: Option<String>,
    pub status: String,
    pub current_version: i64,
    pub superseded_by: Option<i64>,
    pub created_at: String,
    pub updated_at: String,
}

/// One entry in an agent's version log.
#[derive(Debug, Clone)]
pub struct AgentVersion {
    pub id: i64,
    pub agent_id: i64,
    pub version: i64,
    pub log_id: String,
    pub title: String,
    pub body: String,
    pub kind: String,
    pub rubric: Option<String>,
    pub evidence: String,
    pub model_hint: Option<String>,
    pub mode: String,
    pub permissions: Option<String>,
    pub max_steps: Option<i64>,
    pub status: String,
    pub created_at: String,
}

/// What an agent may do, expressed as harness-NEUTRAL intent. The renderer
/// maps this to each harness's own permission shape; adding a harness must
/// never require a schema migration.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PermissionIntent {
    pub deny: Vec<String>,
    pub allow: Vec<String>,
}

impl PermissionIntent {
    /// Parse the stored JSON. An empty string means "unspecified" (None), which
    /// renderers treat as "no constraint recorded" rather than "deny all".
    pub fn parse(raw: Option<&str>) -> Result<Option<Self>> {
        let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
            return Ok(None);
        };
        let v: serde_json::Value = serde_json::from_str(raw)
            .map_err(|e| anyhow!("permissions must be valid JSON: {e}"))?;
        let list = |key: &str| -> Vec<String> {
            v.get(key)
                .and_then(|x| x.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default()
        };
        Ok(Some(PermissionIntent {
            deny: list("deny"),
            allow: list("allow"),
        }))
    }

    pub fn is_empty(&self) -> bool {
        self.deny.is_empty() && self.allow.is_empty()
    }
}

const KINDS: [&str; 2] = ["persona", "evaluator"];
const MODES: [&str; 3] = ["primary", "subagent", "all"];

/// Validate a rubric envelope. Rubrics are stored as JSON (queryable,
/// diffable, versionable) and rendered to markdown at render time — one
/// stored form, many rendered forms, same discipline as skills.
pub fn validate_rubric(raw: &str) -> Result<()> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Ok(());
    }
    let v: serde_json::Value = serde_json::from_str(raw)
        .map_err(|e| anyhow!("rubric must be valid JSON: {e}"))?;
    if let Some(obj) = v.as_object() {
        // A checklist, when present, must be an array of strings.
        if let Some(cl) = obj.get("checklist") {
            let Some(arr) = cl.as_array() else {
                return Err(anyhow!("rubric.checklist must be an array of strings"));
            };
            if arr.iter().any(|x| x.as_str().is_none()) {
                return Err(anyhow!("rubric.checklist entries must be strings"));
            }
        }
        return Ok(());
    }
    Err(anyhow!("rubric must be a JSON object (e.g. {{\"checklist\":[\"...\"]}})"))
}

fn validate_kind(kind: &str) -> Result<()> {
    if KINDS.contains(&kind) {
        Ok(())
    } else {
        Err(anyhow!("kind must be persona|evaluator, got {kind:?}"))
    }
}

fn validate_mode(mode: &str) -> Result<()> {
    if MODES.contains(&mode) {
        Ok(())
    } else {
        Err(anyhow!("mode must be primary|subagent|all, got {mode:?}"))
    }
}

fn validate_status(status: &str) -> Result<()> {
    if matches!(status, "active" | "superseded" | "verified") {
        Ok(())
    } else {
        Err(anyhow!("status must be active|superseded|verified, got {status:?}"))
    }
}

fn validate_evidence(evidence: &str) -> Result<()> {
    let evidence = evidence.trim();
    if evidence.is_empty() {
        return Err(anyhow!("evidence is required (a JSON object, e.g. {{\"file\": \"docs/x.md\"}})"));
    }
    serde_json::from_str::<serde_json::Value>(evidence)
        .map_err(|e| anyhow!("evidence must be valid JSON: {e}"))?;
    Ok(())
}

/// Optional fields: empty string → NULL, so an unset field is distinguishable
/// from an empty one in the row.
fn opt(v: &str) -> Option<String> {
    let t = v.trim();
    if t.is_empty() { None } else { Some(t.to_string()) }
}

/// Store a new agent (version 1 of the log).
#[allow(clippy::too_many_arguments)]
pub async fn add(
    conn: &Connection,
    name: &str,
    title: &str,
    body: &str,
    kind: &str,
    rubric: &str,
    evidence: &str,
    model_hint: &str,
    mode: &str,
    permissions: &str,
    max_steps: i64,
    project: Option<&str>,
    status: &str,
    embedding_json: Option<&str>,
) -> Result<i64> {
    if name.trim().is_empty() {
        return Err(anyhow!("agent name is required"));
    }
    let name = name.trim().to_string();
    let mut rows = conn
        .query("SELECT id FROM agents WHERE name = ?1", vec![turso::Value::Text(name.clone())])
        .await?;
    if rows.next().await?.is_some() {
        return Err(anyhow!("agent {name:?} already exists (use `matcha agent update` to revise it)"));
    }
    if title.trim().is_empty() {
        return Err(anyhow!("title is required"));
    }
    if body.trim().is_empty() {
        return Err(anyhow!("body is required"));
    }
    let kind = if kind.trim().is_empty() { "persona" } else { kind.trim() };
    validate_kind(kind)?;
    let mode = if mode.trim().is_empty() { "subagent" } else { mode.trim() };
    validate_mode(mode)?;
    let status = if status.trim().is_empty() { "active" } else { status.trim() };
    validate_status(status)?;
    validate_evidence(evidence)?;
    validate_rubric(rubric)?;
    if !permissions.trim().is_empty() {
        // Reject a malformed envelope at write time rather than at render time.
        PermissionIntent::parse(Some(permissions))?;
    }
    if max_steps < 0 {
        return Err(anyhow!("max-steps must be positive"));
    }

    let embedding = embedding_json.unwrap_or("").trim().to_string();
    let sql = if embedding.is_empty() {
        "INSERT INTO agents (name, title, body, kind, rubric, evidence, model_hint, mode, permissions, max_steps, project, status, embedding) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, NULL)"
    } else {
        "INSERT INTO agents (name, title, body, kind, rubric, evidence, model_hint, mode, permissions, max_steps, project, status, embedding) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, vector8(?13))"
    };
    let mut params: Vec<turso::Value> = vec![
        turso::Value::Text(name.clone()),
        turso::Value::Text(title.to_string()),
        turso::Value::Text(body.to_string()),
        turso::Value::Text(kind.to_string()),
        turso::Value::Text(rubric.trim().to_string()),
        turso::Value::Text(evidence.trim().to_string()),
        match opt(model_hint) { Some(s) => turso::Value::Text(s), None => turso::Value::Null },
        turso::Value::Text(mode.to_string()),
        match opt(permissions) { Some(s) => turso::Value::Text(s), None => turso::Value::Null },
        if max_steps > 0 { turso::Value::Integer(max_steps) } else { turso::Value::Null },
        match project { Some(p) => turso::Value::Text(p.to_string()), None => turso::Value::Null },
        turso::Value::Text(status.to_string()),
    ];
    if !embedding.is_empty() {
        params.push(turso::Value::Text(embedding.clone()));
    }
    conn.execute(sql, params).await?;
    let id = conn.last_insert_rowid();
    // Record the sidecar like every other vector write (update does); a v1
    // vector with no provenance would be invisible to re-embed --mode promote.
    if !embedding.is_empty() {
        crate::sidecar::record_best_effort(conn, "agents", id, &embedding).await;
    }

    let log_id = crate::skill::new_log_id()?;
    conn.execute(
        "INSERT INTO agent_versions (agent_id, version, log_id, title, body, kind, rubric, evidence, model_hint, mode, permissions, max_steps, status) \
         VALUES (?1, 1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
        vec![
            turso::Value::Integer(id),
            turso::Value::Text(log_id),
            turso::Value::Text(title.to_string()),
            turso::Value::Text(body.to_string()),
            turso::Value::Text(kind.to_string()),
            turso::Value::Text(rubric.trim().to_string()),
            turso::Value::Text(evidence.trim().to_string()),
            match opt(model_hint) { Some(s) => turso::Value::Text(s), None => turso::Value::Null },
            turso::Value::Text(mode.to_string()),
            match opt(permissions) { Some(s) => turso::Value::Text(s), None => turso::Value::Null },
            if max_steps > 0 { turso::Value::Integer(max_steps) } else { turso::Value::Null },
            turso::Value::Text("active".to_string()),
        ],
    )
    .await?;

    Ok(id)
}

/// Revise an agent: append version N+1. Fields not supplied (empty strings)
/// keep the previous version's value, so `agent update --id N --body b` edits
/// one field without restating the rest.
///
/// The version bump (UPDATE agents) and the version log (INSERT
/// agent_versions) land in ONE transaction: a failure between them must not
/// leave the row bumped to a version whose history row is missing (or vice
/// versa — a log entry for a version the current row never reached).
#[allow(clippy::too_many_arguments)]
pub async fn update(
    conn: &Connection,
    id: i64,
    title: &str,
    body: &str,
    kind: &str,
    rubric: &str,
    evidence: &str,
    model_hint: &str,
    mode: &str,
    permissions: &str,
    max_steps: i64,
) -> Result<i64> {
    let Some(old) = by_id(conn, id).await? else {
        return Err(anyhow!("agent {id} not found"));
    };
    if old.status != "active" {
        return Err(anyhow!(
            "agent {id} is {} — cannot update a superseded/verified agent",
            old.status
        ));
    }
    // Merge: supplied wins, otherwise inherit.
    let title = if title.trim().is_empty() { old.title.clone() } else { title.trim().to_string() };
    let body = if body.trim().is_empty() { old.body.clone() } else { body.trim().to_string() };
    if title.trim().is_empty() {
        return Err(anyhow!("title is required"));
    }
    if body.trim().is_empty() {
        return Err(anyhow!("body is required"));
    }
    let kind = if kind.trim().is_empty() { old.kind.clone() } else { kind.trim().to_string() };
    validate_kind(&kind)?;
    let mode = if mode.trim().is_empty() { old.mode.clone() } else { mode.trim().to_string() };
    validate_mode(&mode)?;
    // Rubric/permissions: an explicit empty string is not "clear the field" —
    // there is no way to express that on the CLI, and silently clearing would
    // lose a rubric. Supply nothing to keep it.
    let rubric = if rubric.trim().is_empty() { old.rubric.clone().unwrap_or_default() } else { rubric.trim().to_string() };
    validate_rubric(&rubric)?;
    let permissions = if permissions.trim().is_empty() {
        old.permissions.clone().unwrap_or_default()
    } else {
        permissions.trim().to_string()
    };
    if !permissions.trim().is_empty() {
        PermissionIntent::parse(Some(&permissions))?;
    }
    let evidence = if evidence.trim().is_empty() { old.evidence.clone() } else { evidence.trim().to_string() };
    validate_evidence(&evidence)?;
    let model_hint = if model_hint.trim().is_empty() {
        old.model_hint.clone().unwrap_or_default()
    } else {
        model_hint.trim().to_string()
    };
    let max_steps = if max_steps > 0 { max_steps } else { old.max_steps.unwrap_or(0) };

    let new_version = old.current_version + 1;
    // Re-embed so vector search reflects the revised persona. The embedding is
    // the LAST bound parameter, so its placeholder number is fixed by how many
    // precede it — a mismatch here is an "Invalid vector type" at runtime, not
    // a compile error.
    let embedding = crate::embed::embed_text(&format!("{title}: {body}")).ok();
    // The log_id is generated BEFORE the transaction so a duplicate-key error
    // (log_id is UNIQUE) rolls back the whole update instead of leaving the
    // row bumped with no history.
    let log_id = crate::skill::new_log_id()?;

    // Owned inputs moved into the boxed future: the transaction's HRTB
    // closure borrows only the connection, so captured values must not borrow.
    let mut params: Vec<turso::Value> = vec![
        turso::Value::Text(title.clone()),
        turso::Value::Text(body.clone()),
        turso::Value::Text(kind.clone()),
        turso::Value::Text(rubric.clone()),
        turso::Value::Text(evidence.clone()),
        match opt(&model_hint) { Some(s) => turso::Value::Text(s), None => turso::Value::Null },
        turso::Value::Text(mode.clone()),
        match opt(&permissions) { Some(s) => turso::Value::Text(s), None => turso::Value::Null },
        if max_steps > 0 { turso::Value::Integer(max_steps) } else { turso::Value::Null },
        turso::Value::Integer(new_version),
        turso::Value::Integer(id),
    ];
    if let Some(ref e) = embedding {
        params.push(turso::Value::Text(e.clone()));
    }
    let emb_clause = if embedding.is_some() { ", embedding = vector8(?12)" } else { "" };
    let sql = format!(
        "UPDATE agents SET title = ?1, body = ?2, kind = ?3, rubric = ?4, evidence = ?5, model_hint = ?6, \
         mode = ?7, permissions = ?8, max_steps = ?9, current_version = ?10, updated_at = datetime('now') \
         {emb_clause} WHERE id = ?11"
    );
    let log_sql = "INSERT INTO agent_versions (agent_id, version, log_id, title, body, kind, rubric, evidence, model_hint, mode, permissions, max_steps, status) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)"
        .to_string();
    let log_params: Vec<turso::Value> = vec![
        turso::Value::Integer(id),
        turso::Value::Integer(new_version),
        turso::Value::Text(log_id),
        turso::Value::Text(title),
        turso::Value::Text(body),
        turso::Value::Text(kind),
        turso::Value::Text(rubric),
        turso::Value::Text(evidence),
        match opt(&model_hint) { Some(s) => turso::Value::Text(s), None => turso::Value::Null },
        turso::Value::Text(mode),
        match opt(&permissions) { Some(s) => turso::Value::Text(s), None => turso::Value::Null },
        if max_steps > 0 { turso::Value::Integer(max_steps) } else { turso::Value::Null },
        turso::Value::Text("active".to_string()),
    ];
    // Sidecar provenance stays best-effort and inside the transaction: a
    // failed sidecar write is a warning, never a reason to abort the update.
    let sidecar_emb = embedding.clone();

    crate::query::transaction(conn, move |c| crate::query::transaction::box_future(async move {
        crate::query::execute(c, &sql, params).await?;
        if let Some(ref e) = sidecar_emb {
            crate::sidecar::record_best_effort(c, "agents", id, e).await;
        }
        crate::query::execute(c, &log_sql, log_params).await?;
        Ok(new_version)
    }))
    .await
}

/// Mark an agent superseded (or verified). Same cycle detection as skills.
pub async fn supersede(conn: &Connection, id: i64, superseded_by: i64, status: &str) -> Result<()> {
    if status != "superseded" && status != "verified" {
        return Err(anyhow!("status must be superseded|verified"));
    }
    if id == superseded_by {
        return Err(anyhow!("an agent cannot supersede itself"));
    }
    let mut rows = conn
        .query("SELECT id FROM agents WHERE id = ?1", vec![turso::Value::Integer(superseded_by)])
        .await?;
    if rows.next().await?.is_none() {
        return Err(anyhow!("superseded_by agent {superseded_by} not found"));
    }
    // Reject cross-scope chains, same as findings: an agent is scoped by a
    // nullable `project`, and a chain that crosses a project boundary would
    // leak one project's history into another. NULL (central) is its own
    // scope: central chains only with central, project A only with A.
    let mine = crate::query::query(
        conn,
        "SELECT project FROM agents WHERE id = ?1",
        vec![turso::Value::Integer(id)],
        |row| crate::row::col_opt_text(row, 0),
    )
    .await?;
    let Some(mine) = mine.first() else {
        return Err(anyhow!("agent {id} not found"));
    };
    let theirs = crate::query::query(
        conn,
        "SELECT project FROM agents WHERE id = ?1",
        vec![turso::Value::Integer(superseded_by)],
        |row| crate::row::col_opt_text(row, 0),
    )
    .await?;
    let Some(theirs) = theirs.first() else {
        return Err(anyhow!("superseded_by agent {superseded_by} not found"));
    };
    if mine != theirs {
        return Err(anyhow!(
            "agent {id} (project {:?}) cannot be superseded by {superseded_by} (project {:?}): supersede chains must stay within one scope",
            mine, theirs
        ));
    }
    let mut cur = superseded_by;
    let mut visited = std::collections::HashSet::new();
    loop {
        if cur == id {
            return Err(anyhow!("superseding would create a cycle (agent {id} is already in the chain of {superseded_by})"));
        }
        if !visited.insert(cur) {
            break;
        }
        let mut rows = conn
            .query("SELECT superseded_by FROM agents WHERE id = ?1", vec![turso::Value::Integer(cur)])
            .await?;
        let next = rows
            .next()
            .await?
            .and_then(|r| r.get_value(0).ok())
            .and_then(|v| match v {
                turso::Value::Integer(n) => Some(n),
                _ => None,
            });
        match next {
            Some(n) => cur = n,
            None => break,
        }
    }
    conn.execute(
        "UPDATE agents SET status = ?1, superseded_by = ?2, updated_at = datetime('now') WHERE id = ?3",
        vec![
            turso::Value::Text(status.to_string()),
            turso::Value::Integer(superseded_by),
            turso::Value::Integer(id),
        ],
    )
    .await?;
    Ok(())
}

const AGENT_COLS: &str = "id, name, title, body, kind, rubric, evidence, model_hint, mode, permissions, max_steps, project, status, current_version, superseded_by, created_at, updated_at";

/// List agents. `status`, `kind`, `project` filter; `global_only` restricts to
/// central agents (project IS NULL), which is how scope is expressed — one
/// schema, the WHERE clause is the boundary.
pub async fn list(
    conn: &Connection,
    status: Option<&str>,
    kind: Option<&str>,
    project: Option<&str>,
    global_only: bool,
    k: usize,
) -> Result<Vec<Agent>> {
    let mut sql = format!("SELECT {AGENT_COLS} FROM agents WHERE 1=1");
    let mut params: Vec<turso::Value> = vec![];
    let mut n = 0;
    if let Some(s) = status {
        n += 1;
        sql.push_str(&format!(" AND status = ?{n}"));
        params.push(turso::Value::Text(s.to_string()));
    }
    if let Some(kd) = kind {
        n += 1;
        sql.push_str(&format!(" AND kind = ?{n}"));
        params.push(turso::Value::Text(kd.to_string()));
    }
    if let Some(p) = project {
        n += 1;
        sql.push_str(&format!(" AND project = ?{n}"));
        params.push(turso::Value::Text(p.to_string()));
    }
    if global_only {
        sql.push_str(" AND project IS NULL");
    }
    n += 1;
    sql.push_str(&format!(" ORDER BY created_at DESC LIMIT ?{n}"));
    params.push(turso::Value::Integer(k as i64));

    let mut rows = conn.query(&sql, params).await?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().await? {
        out.push(row_to_agent(&row)?);
    }
    Ok(out)
}

/// Semantic search over agent personas, same distance semantics as the skill
/// and finding searches: cosine distance, ascending, capped at `max_d`. Lives
/// here rather than in the MCP layer so the row parsing and the column list
/// stay next to the schema they read.
pub async fn search(
    conn: &Connection,
    query: &str,
    k: i64,
    max_d: f64,
) -> Result<Vec<(Agent, f64)>> {
    let vec = crate::embed::embed_text(query)?;
    let sql = format!(
        "SELECT {AGENT_COLS}, vector_distance_cos(embedding, vector8(?1)) AS d \
         FROM agents WHERE embedding IS NOT NULL AND status != 'superseded' \
         AND vector_distance_cos(embedding, vector8(?1)) <= ?2 \
         ORDER BY d ASC LIMIT ?3"
    );
    crate::query::query(
        conn,
        &sql,
        vec![
            turso::Value::Text(vec),
            turso::Value::Real(max_d),
            turso::Value::Integer(k),
        ],
        |row| {
            let a = row_to_agent(row)?;
            let d = crate::row::col_opt_f64(row, 17)?;
            Ok((a, d))
        },
    )
    .await
}

pub async fn by_id(conn: &Connection, id: i64) -> Result<Option<Agent>> {
    let mut rows = conn
        .query(
            &format!("SELECT {AGENT_COLS} FROM agents WHERE id = ?1"),
            vec![turso::Value::Integer(id)],
        )
        .await?;
    let row = rows.next().await?;
    row.map(|r| row_to_agent(&r)).transpose()
}

pub async fn by_name(conn: &Connection, name: &str) -> Result<Option<Agent>> {
    let mut rows = conn
        .query(
            &format!("SELECT {AGENT_COLS} FROM agents WHERE name = ?1"),
            vec![turso::Value::Text(name.trim().to_string())],
        )
        .await?;
    let row = rows.next().await?;
    row.map(|r| row_to_agent(&r)).transpose()
}

pub async fn versions(conn: &Connection, agent_id: i64) -> Result<Vec<AgentVersion>> {
    let mut rows = conn
        .query(
            "SELECT id, agent_id, version, log_id, title, body, kind, rubric, evidence, model_hint, mode, permissions, max_steps, status, created_at \
             FROM agent_versions WHERE agent_id = ?1 ORDER BY version ASC",
            vec![turso::Value::Integer(agent_id)],
        )
        .await?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().await? {
        out.push(AgentVersion {
            id: crate::row::col_i64(&row, 0)?,
            agent_id: crate::row::col_i64(&row, 1)?,
            version: crate::row::col_i64(&row, 2)?,
            log_id: crate::row::col_text(&row, 3)?,
            title: crate::row::col_text(&row, 4)?,
            body: crate::row::col_text(&row, 5)?,
            kind: crate::row::col_text(&row, 6)?,
            rubric: crate::row::col_opt_text(&row, 7)?,
            evidence: crate::row::col_text(&row, 8)?,
            model_hint: crate::row::col_opt_text(&row, 9)?,
            mode: crate::row::col_text(&row, 10)?,
            permissions: crate::row::col_opt_text(&row, 11)?,
            max_steps: crate::row::col_opt_i64(&row, 12)?,
            status: crate::row::col_text(&row, 13)?,
            created_at: crate::row::col_text(&row, 14)?,
        });
    }
    Ok(out)
}

/// Walk the supersede chain (skills' discipline: history is preserved, recall
/// of superseded rows is the caller's choice).
pub async fn superseded_chain(conn: &Connection, id: i64) -> Result<Vec<Agent>> {
    let mut chain = Vec::new();
    let mut cur = id;
    let mut visited = std::collections::HashSet::new();
    loop {
        if !visited.insert(cur) {
            break;
        }
        let Some(a) = by_id(conn, cur).await? else { break };
        chain.push(a.clone());
        match a.superseded_by {
            Some(next) => cur = next,
            None => break,
        }
    }
    Ok(chain)
}

fn row_to_agent(row: &turso::Row) -> Result<Agent> {
    Ok(Agent {
        id: crate::row::col_i64(row, 0)?,
        name: crate::row::col_text(row, 1)?,
        title: crate::row::col_text(row, 2)?,
        body: crate::row::col_text(row, 3)?,
        kind: crate::row::col_text(row, 4)?,
        rubric: crate::row::col_opt_text(row, 5)?,
        evidence: crate::row::col_text(row, 6)?,
        model_hint: crate::row::col_opt_text(row, 7)?,
        mode: crate::row::col_text(row, 8)?,
        permissions: crate::row::col_opt_text(row, 9)?,
        max_steps: crate::row::col_opt_i64(row, 10)?,
        project: crate::row::col_opt_text(row, 11)?,
        status: crate::row::col_text(row, 12)?,
        current_version: crate::row::col_i64(row, 13)?,
        superseded_by: crate::row::col_opt_i64(row, 14)?,
        created_at: crate::row::col_text(row, 15)?,
        updated_at: crate::row::col_text(row, 16)?,
    })
}

/// Render a stored rubric envelope as the markdown an evaluator actually reads.
/// One stored form (JSON — queryable, diffable, versionable), many rendered
/// forms. A rubric that is not a recognizable envelope is passed through
/// verbatim rather than silently dropped.
pub fn render_rubric_md(rubric: &str) -> String {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(rubric) else {
        return rubric.trim().to_string();
    };
    let Some(obj) = v.as_object() else {
        return rubric.trim().to_string();
    };
    let mut out = String::new();
    if let Some(items) = obj.get("checklist").and_then(|c| c.as_array()) {
        out.push_str("### Checklist\n\n");
        for item in items {
            if let Some(s) = item.as_str() {
                out.push_str(&format!("- [ ] {s}\n"));
            }
        }
    }
    if let Some(o) = obj.get("output").and_then(|o| o.as_str()) {
        out.push_str(&format!("\n**Output:** {o}\n"));
    }
    if let Some(scale) = obj.get("severity_scale").and_then(|s| s.as_array()) {
        let labels: Vec<&str> = scale.iter().filter_map(|x| x.as_str()).collect();
        if !labels.is_empty() {
            out.push_str(&format!("\n**Severity:** {}\n", labels.join(" < ")));
        }
    }
    // Any other keys are surfaced as-is rather than dropped, so a rubric can
    // carry instructions this renderer does not know about.
    let known = ["checklist", "output", "severity_scale"];
    let mut extra = Vec::new();
    for (k, val) in obj {
        if known.contains(&k.as_str()) {
            continue;
        }
        extra.push(format!("- **{k}:** {val}"));
    }
    if !extra.is_empty() {
        out.push('\n');
        for line in extra {
            out.push_str(&format!("{line}\n"));
        }
    }
    out
}