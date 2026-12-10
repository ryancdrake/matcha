// ---- store ----


use anyhow::anyhow;
use crate::db;
use crate::embed;
use crate::query::{self, escape_like};
use super::cwd;
use super::open;
use super::parse_free;
use super::record_vec;


pub async fn store(args: &[String]) -> Option<anyhow::Error> {
let f = match parse_free(args) {
        Ok(f) => f,
        Err(e) => return Some(anyhow!(e)),
    };
    let content = f.positional.join(" ");
    if f.kind.is_empty() || f.title.is_empty() || content.is_empty() {
        return Some(anyhow!("usage: store --kind k --title t [--tags a,b] [--project p] <content>"));
    }
    if !matches!(f.kind.as_str(), "plan" | "decision" | "message" | "code" | "reference") {
        return Some(anyhow!("kind must be plan|decision|message|code|reference, got {:?}", f.kind));
    }
    let cwd = cwd();
    let project = if f.project.is_empty() { db::project_for(&cwd) } else { f.project.clone() };
    let conn = match open(&f.db).await {
        Ok(c) => c,
        Err(e) => return Some(anyhow::anyhow!(e.to_string())),
    };
    let embedding = embed::embed_text(&format!("{}: {}", f.title, content)).unwrap_or_default();
    let mut params: Vec<turso::Value> = vec![
        turso::Value::Text(f.kind.clone()),
        turso::Value::Text(f.title.clone()),
        turso::Value::Text(content.clone()),
        turso::Value::Text(f.tags.clone()),
        turso::Value::Text(project.clone()),
        turso::Value::Text(f.session.clone()),
        turso::Value::Text(f.agent.clone()),
    ];
    let sql = if embedding.is_empty() {
        "INSERT INTO entries (kind, title, content, tags, project, session_id, agent, embedding) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, NULL)"
    } else {
        "INSERT INTO entries (kind, title, content, tags, project, session_id, agent, embedding) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, vector8(?8))"
    };
    if !embedding.is_empty() {
        params.push(turso::Value::Text(embedding.clone()));
    }
    if let Err(e) = query::execute(&conn, sql, params).await {
        return Some(anyhow::anyhow!(e.to_string()));
    }
    let entry_id = conn.last_insert_rowid();
    let _ = db::ensure_project(&conn, &project, &cwd.to_string_lossy()).await;
    record_vec(&conn, "entries", entry_id, &embedding).await;
    if embedding.is_empty() {
        println!("stored {entry_id} (no embedding — run matcha backfill later)");
    } else {
        println!("stored {entry_id}");
    }
    None
}

// ---- search ----

pub async fn search(args: &[String]) -> Option<anyhow::Error> {
let f = match parse_free(args) {
        Ok(f) => f,
        Err(e) => return Some(anyhow!(e)),
    };
    let query_text = f.positional.join(" ");
    if query_text.is_empty() {
        return Some(anyhow!("usage: search [--k 5] [--kind k] [--max-d 2.0] <query>"));
    }
    // Project-scoped: entries from other projects must not bleed into this
    // query. The cwd decides the project (or --project overrides), matching
    // `store`'s default and the central db's scoping contract.
    let cwd = cwd();
    let project = if f.project.is_empty() {
        db::project_for(&cwd)
    } else {
        f.project.clone()
    };
    let conn = match open(&f.db).await {
        Ok(c) => c,
        Err(e) => return Some(anyhow::anyhow!(e.to_string())),
    };
    let embed_result = embed::embed_text(&query_text).ok();
    let (sql, params);
    if let Some(vec) = embed_result {
        // Distance filter in SQL so LIMIT k returns k rows that pass max_d.
        if f.kind.is_empty() {
            sql = "SELECT id, kind, title, content, vector_distance_cos(embedding, vector8(?1)) AS d FROM entries WHERE project = ?3 AND embedding IS NOT NULL AND vector_distance_cos(embedding, vector8(?1)) <= ?2 ORDER BY d ASC LIMIT ?4".to_string();
            params = vec![turso::Value::Text(vec.clone()), turso::Value::Real(f.max_d), turso::Value::Text(project.clone()), turso::Value::Integer(f.k as i64)];
        } else {
            sql = "SELECT id, kind, title, content, vector_distance_cos(embedding, vector8(?1)) AS d FROM entries WHERE project = ?4 AND embedding IS NOT NULL AND kind = ?2 AND vector_distance_cos(embedding, vector8(?1)) <= ?3 ORDER BY d ASC LIMIT ?5".to_string();
            params = vec![turso::Value::Text(vec.clone()), turso::Value::Text(f.kind.clone()), turso::Value::Real(f.max_d), turso::Value::Text(project.clone()), turso::Value::Integer(f.k as i64)];
        }
    } else {
        // No embedding provider: degrade to LIKE rather than returning nothing
        // (docs: README.md, docs/install.md, SKILL.md all promise this).
        // The pattern is escaped (escape_like) so a user's `%` or `_` is a
        // literal character, not a wildcard — `%normal%` must not match every
        // row and `_test` must not match "underscores".
        let pat = escape_like(&query_text);
        if f.kind.is_empty() {
            sql = "SELECT id, kind, title, content, 0.0 AS d FROM entries WHERE project = ?3 AND content LIKE ?1 ESCAPE '\\' LIMIT ?2".to_string();
            params = vec![turso::Value::Text(format!("%{pat}%")), turso::Value::Integer(f.k as i64), turso::Value::Text(project.clone())];
        } else {
            sql = "SELECT id, kind, title, content, 0.0 AS d FROM entries WHERE project = ?4 AND content LIKE ?1 ESCAPE '\\' AND kind = ?2 LIMIT ?3".to_string();
            params = vec![turso::Value::Text(format!("%{pat}%")), turso::Value::Text(f.kind.clone()), turso::Value::Integer(f.k as i64), turso::Value::Text(project.clone())];
        }
    }
    let rows = match query::query(&conn, &sql, params, |row| {
        Ok((crate::row::col_i64(row, 0)?, crate::row::col_text(row, 1)?, crate::row::col_text(row, 2)?, crate::row::col_text(row, 3)?, crate::row::col_opt_f64(row, 4)?))
    }).await {
        Ok(r) => r,
        Err(e) => return Some(anyhow::anyhow!(e.to_string())),
    };
    let mut n = 0;
    for (id, kind, title, content, d) in rows {
        if d > f.max_d {
            continue;
        }
        n += 1;
        println!("[{id}] ({kind}, d={d:.3}) {title}\n    {content}");
    }
    if n == 0 {
        println!("(no results)");
    }
    None
}

// ---- remember ----

pub async fn remember(args: &[String]) -> Option<anyhow::Error> {
let f = match parse_free(args) {
        Ok(f) => f,
        Err(e) => return Some(anyhow!(e)),
    };
    let content = f.positional.join(" ");
    if !matches!(f.category.as_str(), "correction" | "insight" | "user" | "discovery") || content.is_empty() {
        return Some(anyhow!("usage: remember --category c [--project p] [--source s] <content>"));
    }
    let cwd = cwd();
    let project = if f.project.is_empty() { db::project_for(&cwd) } else { f.project.clone() };
    let conn = match open(&f.db).await {
        Ok(c) => c,
        Err(e) => return Some(anyhow::anyhow!(e.to_string())),
    };
    let embedding = embed::embed_text(&content).unwrap_or_default();
    let mut params: Vec<turso::Value> = vec![
        turso::Value::Text(f.category.clone()),
        turso::Value::Text(content.clone()),
        turso::Value::Text(project.clone()),
        turso::Value::Text(f.source.clone()),
    ];
    let sql = if embedding.is_empty() {
        "INSERT INTO memories (category, content, project, source, embedding) VALUES (?1, ?2, ?3, ?4, NULL)"
    } else {
        "INSERT INTO memories (category, content, project, source, embedding) VALUES (?1, ?2, ?3, ?4, vector8(?5))"
    };
    if !embedding.is_empty() {
        params.push(turso::Value::Text(embedding.clone()));
    }
    if let Err(e) = query::execute(&conn, sql, params).await {
        return Some(anyhow::anyhow!(e.to_string()));
    }
    let mem_id = conn.last_insert_rowid();
    let _ = db::ensure_project(&conn, &project, &cwd.to_string_lossy()).await;
    record_vec(&conn, "memories", mem_id, &embedding).await;
    if embedding.is_empty() {
        println!("remembered {mem_id} (no embedding — run matcha backfill later)");
    } else {
        println!("remembered {mem_id}");
    }
    None
}

// ---- recall ----

pub async fn recall(args: &[String]) -> Option<anyhow::Error> {
let f = match parse_free(args) {
        Ok(f) => f,
        Err(e) => return Some(anyhow!(e)),
    };
    let query_text = f.positional.join(" ");
    if query_text.is_empty() {
        return Some(anyhow!("usage: recall [--k 5] [--max-d 2.0] <query>"));
    }
    let conn = match open(&f.db).await {
        Ok(c) => c,
        Err(e) => return Some(anyhow::anyhow!(e.to_string())),
    };
    let embed_result = embed::embed_text(&query_text).ok();
    let (sql, params);
    if let Some(vec) = embed_result {
        sql = "SELECT id, category, content, vector_distance_cos(embedding, vector8(?1)) AS d FROM memories WHERE embedding IS NOT NULL AND vector_distance_cos(embedding, vector8(?1)) <= ?2 ORDER BY d ASC LIMIT ?3".to_string();
        params = vec![turso::Value::Text(vec.clone()), turso::Value::Real(f.max_d), turso::Value::Integer(f.k as i64)];
    } else {
        sql = "SELECT id, category, content, 0.0 AS d FROM memories WHERE content LIKE ?1 ESCAPE '\\' LIMIT ?2".to_string();
        params = vec![turso::Value::Text(format!("%{}%", escape_like(&query_text))), turso::Value::Integer(f.k as i64)];
    }
    let rows = match query::query(&conn, &sql, params, |row| {
        Ok((crate::row::col_i64(row, 0)?, crate::row::col_text(row, 1)?, crate::row::col_text(row, 2)?, crate::row::col_opt_f64(row, 3)?))
    }).await {
        Ok(r) => r,
        Err(e) => return Some(anyhow::anyhow!(e.to_string())),
    };
    let mut ids = vec![];
    let mut n = 0;
    for (id, cat, content, d) in rows {
        if d > f.max_d {
            continue;
        }
        ids.push(id);
        n += 1;
        println!("[{id}] ({cat}, d={d:.3}) {content}");
    }
    if n == 0 {
        println!("(no results)");
    }
    if !ids.is_empty() {
        // Placeholders are 1-based in SQLite (?0 is a parse error: "variable
        // number must be between ?1 and ?250000"). The old `?{i}` from 0
        // produced an invalid UPDATE whose error was swallowed — so recall
        // never updated retrieval_count/last_retrieved, and `gc --prune-days`
        // then deleted memories that HAD been retrieved.
        let placeholders = (1..=ids.len()).map(|i| format!("?{i}")).collect::<Vec<_>>().join(",");
        let sql = format!("UPDATE memories SET last_retrieved = datetime('now'), retrieval_count = retrieval_count + 1 WHERE id IN ({placeholders})");
        let values: Vec<turso::Value> = ids.iter().map(|id| turso::Value::Integer(*id)).collect();
        if let Err(e) = query::execute(&conn, &sql, values).await {
            eprintln!("warning: retrieval tracking failed: {e}");
        }
    }
    None
}

