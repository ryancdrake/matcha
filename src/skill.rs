// Skills — a durable skill registry with a current version + a UUIDv7 version log,
// mirroring the findings discipline (status + superseded_by). Same local-first,
// evidence-bearing shape as findings.

use anyhow::{anyhow, Result};
use turso::Connection;
use uuid::Uuid;

#[derive(Debug, Clone)]
pub struct Skill {
    pub id: i64,
    pub name: String,
    pub title: String,
    pub body: String,
    pub evidence: String,
    pub status: String,
    pub current_version: i64,
    pub superseded_by: Option<i64>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone)]
pub struct Version {
    pub id: i64,
    pub skill_id: i64,
    pub version: i64,
    pub log_id: String,
    pub title: String,
    pub body: String,
    pub evidence: String,
    pub status: String,
    pub created_at: String,
}

/// A UUIDv7 (time-sortable) log id for every version — the "log" that gates the
/// skill's history and makes versions unique.
pub fn new_log_id() -> Result<String> {
    let u = Uuid::now_v7();
    Ok(u.to_string())
}

pub async fn add(
    conn: &Connection,
    name: &str,
    title: &str,
    body: &str,
    evidence: &str,
    status: &str,
    embedding_json: Option<&str>,
) -> Result<i64> {
    if status != "active" && status != "superseded" && status != "verified" {
        return Err(anyhow!("status must be active|superseded|verified, got {status:?}"));
    }
    if name.trim().is_empty() {
        return Err(anyhow!("skill name is required"));
    }
    let name = name.trim().to_string();
    // name must be unique — fail fast with a pointer if it already exists
    let mut rows = conn.query(
        "SELECT id FROM skills WHERE name = ?1",
        vec![turso::Value::Text(name.clone())],
    ).await?;
    if rows.next().await?.is_some() {
        return Err(anyhow!("skill {name:?} already exists (use `matcha skill update` to revise it)"));
    }
    if title.trim().is_empty() {
        return Err(anyhow!("title is required"));
    }
    if body.trim().is_empty() {
        return Err(anyhow!("body is required"));
    }
    let evidence = evidence.trim();
    if evidence.is_empty() {
        return Err(anyhow!("evidence is required (a JSON object, e.g. {{\"file\": \"docs/x.md\", \"line\": 42}})"));
    }
    // Validate evidence is JSON
    serde_json::from_str::<serde_json::Value>(evidence)
        .map_err(|e| anyhow!("evidence must be valid JSON: {e}"))?;

    let embedding = embedding_json.unwrap_or("").trim().to_string();
    let params: Vec<turso::Value> = vec![
        turso::Value::Text(name.clone()),
        turso::Value::Text(title.to_string()),
        turso::Value::Text(body.to_string()),
        turso::Value::Text(evidence.to_string()),
        turso::Value::Text(status.to_string()),
    ];
    let sql = if embedding.is_empty() {
        "INSERT INTO skills (name, title, body, evidence, status, embedding) VALUES (?1, ?2, ?3, ?4, ?5, NULL)"
    } else {
        "INSERT INTO skills (name, title, body, evidence, status, embedding) VALUES (?1, ?2, ?3, ?4, ?5, vector8(?6))"
    };
    let mut params = params;
    if !embedding.is_empty() {
        params.push(turso::Value::Text(embedding));
    }
    conn.execute(sql, params).await?;
    let id = conn.last_insert_rowid();

    // Version 1 of the log (UUIDv7, unique).
    let log_id = new_log_id()?;
    conn.execute(
        "INSERT INTO skill_versions (skill_id, version, log_id, title, body, evidence, status) VALUES (?1, 1, ?2, ?3, ?4, ?5, ?6)",
        vec![
            turso::Value::Integer(id),
            turso::Value::Text(log_id),
            turso::Value::Text(title.to_string()),
            turso::Value::Text(body.to_string()),
            turso::Value::Text(evidence.to_string()),
            turso::Value::Text(status.to_string()),
        ],
    ).await?;

    Ok(id)
}

/// Revise a skill: append a new version (version N+1) — same name, new log_id.
///
/// The version bump (UPDATE skills) and the version log (INSERT
/// skill_versions) land in ONE transaction: a failure between them must not
/// leave the row bumped to a version whose history row is missing.
pub async fn update(
    conn: &Connection,
    id: i64,
    title: &str,
    body: &str,
    evidence: &str,
) -> Result<i64> {
    let existing = history(conn, id).await?;
    let Some(old) = existing else {
        return Err(anyhow!("skill {id} not found"));
    };
    if title.trim().is_empty() {
        return Err(anyhow!("title is required"));
    }
    if body.trim().is_empty() {
        return Err(anyhow!("body is required"));
    }
    let evidence = evidence.trim();
    if evidence.is_empty() {
        return Err(anyhow!("evidence is required"));
    }
    serde_json::from_str::<serde_json::Value>(evidence)
        .map_err(|e| anyhow!("evidence must be valid JSON: {e}"))?;
    if old.status != "active" {
        return Err(anyhow!("skill {id} is {status} — cannot update a superseded/verified skill", status = old.status));
    }
    let new_version = old.current_version + 1;
    // Re-embed the revised content so vector search reflects the new version.
    let embedding = crate::embed::embed_text(&format!("{title}: {body}")).ok();
    // The log_id is generated BEFORE the transaction so a duplicate-key error
    // (log_id is UNIQUE) rolls back the whole update.
    let log_id = new_log_id()?;
    let emb_clause = if embedding.is_some() {
        ", embedding = vector8(?6)"
    } else {
        ""
    };
    let mut params: Vec<turso::Value> = vec![
        turso::Value::Text(title.to_string()),
        turso::Value::Text(body.to_string()),
        turso::Value::Text(evidence.to_string()),
        turso::Value::Integer(new_version),
        turso::Value::Integer(id),
    ];
    if let Some(ref e) = embedding {
        params.push(turso::Value::Text(e.clone()));
    }
    let sql = format!(
        "UPDATE skills SET title = ?1, body = ?2, evidence = ?3, current_version = ?4, updated_at = datetime('now'){emb_clause} WHERE id = ?5"
    );
    let log_sql = "INSERT INTO skill_versions (skill_id, version, log_id, title, body, evidence, status) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)"
        .to_string();
    let log_params: Vec<turso::Value> = vec![
        turso::Value::Integer(id),
        turso::Value::Integer(new_version),
        turso::Value::Text(log_id),
        turso::Value::Text(title.to_string()),
        turso::Value::Text(body.to_string()),
        turso::Value::Text(evidence.to_string()),
        turso::Value::Text("active".to_string()),
    ];
    // Sidecar provenance stays best-effort and inside the transaction: a
    // failed sidecar write is a warning, never a reason to abort the update.
    let sidecar_emb = embedding.clone();

    crate::query::transaction(conn, move |c| crate::query::transaction::box_future(async move {
        crate::query::execute(c, &sql, params).await?;
        if let Some(ref e) = sidecar_emb {
            crate::sidecar::record_best_effort(c, "skills", id, e).await;
        }
        crate::query::execute(c, &log_sql, log_params).await?;
        Ok(new_version)
    }))
    .await
}

/// Mark a skill superseded by an active skill (superseded_by FK). Status superseded|verified.
pub async fn supersede(conn: &Connection, id: i64, superseded_by: i64, status: &str) -> Result<()> {
    if status != "superseded" && status != "verified" {
        return Err(anyhow!("status must be superseded|verified"));
    }
    if id == superseded_by {
        return Err(anyhow!("a skill cannot supersede itself"));
    }
    let mut rows = conn.query(
        "SELECT id FROM skills WHERE id = ?1",
        vec![turso::Value::Integer(superseded_by)],
    ).await?;
    if rows.next().await?.is_none() {
        return Err(anyhow!("superseded_by skill {superseded_by} not found"));
    }
    // Reject cycles: walk the chain from superseded_by; if it reaches id, reject.
    let mut cur = superseded_by;
    let mut visited = std::collections::HashSet::new();
    loop {
        if cur == id {
            return Err(anyhow!("superseding would create a cycle (skill {id} is already in the chain of {superseded_by})"));
        }
        if !visited.insert(cur) {
            break;
        }
        let mut rows = conn.query(
            "SELECT superseded_by FROM skills WHERE id = ?1",
            vec![turso::Value::Integer(cur)],
        ).await?;
        let next = rows.next().await?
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
        "UPDATE skills SET status = ?1, superseded_by = ?2, updated_at = datetime('now') WHERE id = ?3",
        vec![
            turso::Value::Text(status.to_string()),
            turso::Value::Integer(superseded_by),
            turso::Value::Integer(id),
        ],
    ).await?;
    Ok(())
}

pub async fn list(conn: &Connection, status: Option<&str>, k: usize) -> Result<Vec<Skill>> {
    let mut sql = String::from(
        "SELECT id, name, title, body, evidence, status, current_version, superseded_by, created_at, updated_at FROM skills",
    );
    let mut params: Vec<turso::Value> = vec![];
    if let Some(s) = status {
        sql.push_str(" WHERE status = ?");
        params.push(turso::Value::Text(s.to_string()));
    }
    sql.push_str(" ORDER BY created_at DESC LIMIT ?");
    params.push(turso::Value::Integer(k as i64));
    let mut rows = conn.query(&sql, params).await?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().await? {
        out.push(row_to_skill(&row)?);
    }
    Ok(out)
}

pub async fn history_by_name(conn: &Connection, name: &str) -> Result<Option<Skill>> {
    let mut rows = conn.query(
        "SELECT id, name, title, body, evidence, status, current_version, superseded_by, created_at, updated_at FROM skills WHERE name = ?1",
        vec![turso::Value::Text(name.trim().to_string())],
    ).await?;
    let row = rows.next().await?;
    if row.is_none() {
        return Ok(None);
    }
    Ok(Some(row_to_skill(&row.unwrap())?))
}

pub async fn history(conn: &Connection, id: i64) -> Result<Option<Skill>> {
    let mut rows = conn.query(
        "SELECT id, name, title, body, evidence, status, current_version, superseded_by, created_at, updated_at FROM skills WHERE id = ?1",
        vec![turso::Value::Integer(id)],
    ).await?;
    let row = rows.next().await?;
    if row.is_none() {
        return Ok(None);
    }
    Ok(Some(row_to_skill(&row.unwrap())?))
}

pub async fn versions(conn: &Connection, skill_id: i64) -> Result<Vec<Version>> {
    let mut rows = conn.query(
        "SELECT id, skill_id, version, log_id, title, body, evidence, status, created_at FROM skill_versions WHERE skill_id = ?1 ORDER BY version ASC",
        vec![turso::Value::Integer(skill_id)],
    ).await?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().await? {
        out.push(Version {
            id: crate::row::col_i64(&row, 0)?,
            skill_id: crate::row::col_i64(&row, 1)?,
            version: crate::row::col_i64(&row, 2)?,
            log_id: crate::row::col_text(&row, 3)?,
            title: crate::row::col_text(&row, 4)?,
            body: crate::row::col_text(&row, 5)?,
            evidence: crate::row::col_text(&row, 6)?,
            status: crate::row::col_text(&row, 7)?,
            created_at: crate::row::col_text(&row, 8)?,
        });
    }
    Ok(out)
}

pub async fn superseded_chain(conn: &Connection, id: i64) -> Result<Vec<Skill>> {
    let mut chain = Vec::new();
    let mut current_id = id;
    let mut visited: std::collections::HashSet<i64> = std::collections::HashSet::new();
    loop {
        if visited.contains(&current_id) {
            break;
        }
        visited.insert(current_id);
        let s = history(conn, current_id).await?;
        let Some(s) = s else { break };
        chain.push(s.clone());
        if let Some(sb) = s.superseded_by {
            current_id = sb;
            continue;
        }
        break;
    }
    Ok(chain)
}

fn row_to_skill(row: &turso::Row) -> Result<Skill> {
    let id = crate::row::col_i64(row, 0)?;
    let name = crate::row::col_text(row, 1)?;
    let title = crate::row::col_text(row, 2)?;
    let body = crate::row::col_text(row, 3)?;
    let evidence = crate::row::col_text(row, 4)?;
    let status = crate::row::col_text(row, 5)?;
    let current_version = crate::row::col_i64(row, 6)?;
    let superseded_by = crate::row::col_opt_i64(row, 7)?;
    let created_at = crate::row::col_text(row, 8)?;
    let updated_at = crate::row::col_text(row, 9)?;
    Ok(Skill {
        id, name, title, body, evidence, status, current_version, superseded_by, created_at, updated_at,
    })
}

/// Render a skill as a SKILL.md file — deterministic markdown, no LLM. Same shape
/// as findings' render: title, status, evidence, version log, body.
pub fn render_skill_md(skill: &Skill, versions: &[Version]) -> String {
    let mut out = String::new();
    out.push_str(&format!("---\nname: {}\ntitle: {}\nversion: {}\nstatus: {}\n---\n\n",
        skill.name, skill.title, skill.current_version, skill.status));
    out.push_str(&format!("# {}\n\n", skill.title));
    out.push_str("**Status:** ");
    out.push_str(&skill.status);
    out.push_str("  \n");
    if skill.superseded_by.is_some() {
        if let Some(sb) = skill.superseded_by { out.push_str(&format!("Superseded by skill #{sb}\n")); }
    }
    out.push_str("\n**Evidence:**\n\n```json\n");
    out.push_str(&skill.evidence);
    out.push_str("\n```\n\n**Body:**\n\n");
    out.push_str(&skill.body);
    out.push_str("\n\n**Version log (UUIDv7):**\n\n");
    for v in versions {
        out.push_str(&format!("- v{} — log {} — {} ({})\n", v.version, v.log_id, v.status, v.created_at));
    }
    out
}

/// Resolve the file a skill writes to. Deterministic: <name>.md under the cwd.
pub fn render_file(skill: &Skill) -> String {
    format!("{}.md", skill.name)
}
