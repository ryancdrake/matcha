// Findings — evidence-bearing durable records with status + superseded_by.

use anyhow::{anyhow, Result};
use turso::Connection;

#[derive(Debug, Clone)]
pub struct Finding {
    pub id: i64,
    pub title: String,
    pub body: String,
    pub evidence: String,
    pub project: String,
    pub status: String,
    pub superseded_by: Option<i64>,
    pub created_at: String,
    pub updated_at: String,
}

pub async fn add(
    conn: &Connection,
    project: &str,
    title: &str,
    body: &str,
    evidence: &str,
    status: &str,
    embedding_json: Option<&str>,
) -> Result<i64> {
    if status != "active" && status != "superseded" && status != "verified" {
        return Err(anyhow!("status must be active|superseded|verified, got {status:?}"));
    }
    if title.trim().is_empty() {
        return Err(anyhow!("title is required"));
    }
    if body.trim().is_empty() {
        return Err(anyhow!("body is required"));
    }
    let evidence = evidence.trim();
    if evidence.is_empty() {
        return Err(anyhow!("evidence is required (a JSON object, e.g. {{\"file\": \"src/x.rs\", \"line\": 42}})"));
    }
    // Validate evidence is JSON.
    serde_json::from_str::<serde_json::Value>(evidence)
        .map_err(|e| anyhow!("evidence must be valid JSON: {e}"))?;

    let params_vec: Vec<turso::Value> = vec![
        turso::Value::Text(title.to_string()),
        turso::Value::Text(body.to_string()),
        turso::Value::Text(evidence.to_string()),
        turso::Value::Text(project.to_string()),
        turso::Value::Text(status.to_string()),
    ];
    let embedding = embedding_json.unwrap_or("");
    if embedding.is_empty() {
        // NULL embedding
        conn.execute(
            "INSERT INTO findings (title, body, evidence, project, status, embedding) VALUES (?1, ?2, ?3, ?4, ?5, NULL)",
            params_vec,
        ).await?;
        return Ok(conn.last_insert_rowid());
    }
    let mut params = params_vec;
    params.push(turso::Value::Text(embedding.to_string()));
    conn.execute(
        "INSERT INTO findings (title, body, evidence, project, status, embedding) VALUES (?1, ?2, ?3, ?4, ?5, vector8(?6))",
        params,
    ).await?;
    Ok(conn.last_insert_rowid())
}

pub async fn supersede(conn: &Connection, id: i64, superseded_by: i64, status: &str) -> Result<()> {
    if status != "superseded" && status != "verified" {
        return Err(anyhow!("status must be superseded|verified"));
    }
    if id == superseded_by {
        return Err(anyhow!("a finding cannot supersede itself"));
    }
    let exists = conn.query(
        "SELECT id FROM findings WHERE id = ?1",
        vec![turso::Value::Integer(superseded_by)],
    ).await?;
    let mut rows = exists;
    let row = rows.next().await?;
    if row.is_none() {
        return Err(anyhow!("superseded_by finding {superseded_by} not found"));
    }
    // Reject cross-project chains: findings are scoped by `project`, and a
    // supersede chain that crosses a project boundary would leak one project's
    // history into another (recall filters by project; the chain would not).
    // Both rows must belong to the same project.
    let mine = crate::query::query(
        conn,
        "SELECT project FROM findings WHERE id = ?1",
        vec![turso::Value::Integer(id)],
        |row| crate::row::col_text(row, 0),
    )
    .await?;
    let Some(mine) = mine.first() else {
        return Err(anyhow!("finding {id} not found"));
    };
    let theirs = crate::query::query(
        conn,
        "SELECT project FROM findings WHERE id = ?1",
        vec![turso::Value::Integer(superseded_by)],
        |row| crate::row::col_text(row, 0),
    )
    .await?;
    let Some(theirs) = theirs.first() else {
        return Err(anyhow!("superseded_by finding {superseded_by} not found"));
    };
    if mine != theirs {
        return Err(anyhow!(
            "finding {id} (project {mine:?}) cannot be superseded by {superseded_by} (project {theirs:?}): supersede chains must stay within one project"
        ));
    }
    // Reject cycles: walk the chain from superseded_by; if it reaches id, reject.
    let mut cur = superseded_by;
    let mut visited = std::collections::HashSet::new();
    loop {
        if cur == id {
            return Err(anyhow!("superseding would create a cycle (finding {id} is already in the chain of {superseded_by})"));
        }
        if !visited.insert(cur) {
            break;
        }
        let mut rows = conn.query(
            "SELECT superseded_by FROM findings WHERE id = ?1",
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
        "UPDATE findings SET status = ?1, superseded_by = ?2, updated_at = datetime('now') WHERE id = ?3",
        vec![turso::Value::Text(status.to_string()), turso::Value::Integer(superseded_by), turso::Value::Integer(id)],
    ).await?;
    Ok(())
}

pub async fn list(conn: &Connection, status: Option<&str>, project: Option<&str>, k: usize) -> Result<Vec<Finding>> {
    let mut sql = String::from("SELECT id, title, body, evidence, project, status, superseded_by, created_at, updated_at FROM findings");
    let mut conds = vec![];
    let mut params: Vec<turso::Value> = vec![];
    if let Some(s) = status {
        conds.push("status = ?");
        params.push(turso::Value::Text(s.to_string()));
    }
    if let Some(p) = project {
        conds.push("project = ?");
        params.push(turso::Value::Text(p.to_string()));
    }
    if !conds.is_empty() {
        sql.push_str(" WHERE ");
        sql.push_str(&conds.join(" AND "));
    }
    sql.push_str(" ORDER BY created_at DESC LIMIT ?");
    params.push(turso::Value::Integer(k as i64));
    let mut rows = conn.query(&sql, params).await?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().await? {
        let id = crate::row::col_i64(&row, 0)?;
        let title = crate::row::col_text(&row, 1)?;
        let body = crate::row::col_text(&row, 2)?;
        let evidence = crate::row::col_text(&row, 3)?;
        let project = crate::row::col_text(&row, 4)?;
        let status = crate::row::col_text(&row, 5)?;
        let superseded_by = crate::row::col_opt_i64(&row, 6)?;
        let created_at = crate::row::col_text(&row, 7)?;
        let updated_at = crate::row::col_text(&row, 8)?;
        out.push(Finding { id, title, body, evidence, project, status, superseded_by, created_at, updated_at });
    }
    Ok(out)
}

pub async fn history(conn: &Connection, id: i64) -> Result<Option<Finding>> {
    let mut rows = conn.query(
        "SELECT id, title, body, evidence, project, status, superseded_by, created_at, updated_at FROM findings WHERE id = ?1",
        vec![turso::Value::Integer(id)],
    ).await?;
    let row = rows.next().await?;
    if row.is_none() {
        return Ok(None);
    }
    let row = row.unwrap();
    Ok(Some(Finding {
        id: crate::row::col_i64(&row, 0)?,
        title: crate::row::col_text(&row, 1)?,
        body: crate::row::col_text(&row, 2)?,
        evidence: crate::row::col_text(&row, 3)?,
        project: crate::row::col_text(&row, 4)?,
        status: crate::row::col_text(&row, 5)?,
        superseded_by: crate::row::col_opt_i64(&row, 6)?,
        created_at: crate::row::col_text(&row, 7)?,
        updated_at: crate::row::col_text(&row, 8)?,
    }))
}

/// An ordered chain of superseded findings: from id downward through superseded_by.
pub async fn superseded_chain(conn: &Connection, id: i64) -> Result<Vec<Finding>> {
    let mut chain = Vec::new();
    let mut current_id = id;
    let mut visited: std::collections::HashSet<i64> = std::collections::HashSet::new();
    loop {
        if visited.contains(&current_id) {
            break; // cycle
        }
        visited.insert(current_id);
        let f = history(conn, current_id).await?;
        let Some(f) = f else { break };
        let had_superseded_by = f.superseded_by;
        chain.push(f);
        if let Some(sb) = had_superseded_by {
            current_id = sb;
            continue;
        }
        break;
    }
    Ok(chain)
}

pub async fn recall(conn: &Connection, query: &str, k: i64, max_d: f64, project: Option<&str>) -> Result<Vec<Finding>> {
    let vec = crate::embed::embed_text(query)?;
    let mut sql = String::from(
        "SELECT id, title, body, evidence, project, status, superseded_by, created_at, updated_at, vector_distance_cos(embedding, vector8(?1)) AS d FROM findings WHERE embedding IS NOT NULL AND status != 'superseded' AND vector_distance_cos(embedding, vector8(?1)) <= ?2",
    );
    let mut params: Vec<turso::Value> = vec![turso::Value::Text(vec.clone()), turso::Value::Real(max_d)];
    if let Some(p) = project {
        sql.push_str(&format!(" AND project = ?{}", params.len() + 1));
        params.push(turso::Value::Text(p.to_string()));
    }
    sql.push_str(&format!(" ORDER BY d ASC LIMIT ?{}", params.len() + 1));
    params.push(turso::Value::Integer(k));
    let mut rows = conn.query(&sql, params).await?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().await? {
        let _d = crate::row::col_opt_f64(&row, 9)?;
        let id = crate::row::col_i64(&row, 0)?;
        let title = crate::row::col_text(&row, 1)?;
        let body = crate::row::col_text(&row, 2)?;
        let evidence = crate::row::col_text(&row, 3)?;
        let project = crate::row::col_text(&row, 4)?;
        let status = crate::row::col_text(&row, 5)?;
        let superseded_by = crate::row::col_opt_i64(&row, 6)?;
        let created_at = crate::row::col_text(&row, 7)?;
        let updated_at = crate::row::col_text(&row, 8)?;
        out.push(Finding { id, title, body, evidence, project, status, superseded_by, created_at, updated_at });
    }
    Ok(out)
}

pub async fn gc(conn: &Connection, k: usize) -> Result<Vec<Finding>> {
    let rows = crate::query::query(
        conn,
        "SELECT id, title, body, evidence, project, status, superseded_by, created_at, updated_at FROM findings ORDER BY updated_at DESC LIMIT ?1",
        vec![turso::Value::Integer(k as i64)],
        |row| {
            Ok(Finding {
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
    ).await?;
    Ok(rows)
}
