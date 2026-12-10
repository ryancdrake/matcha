// ---- ctx ----


use anyhow::anyhow;
use crate::db;
use crate::embed;
use crate::finding;
use crate::page;
use crate::query;
use super::cwd;
use super::open;
use super::parse;
use super::parse_free;


pub async fn ctx(args: &[String]) -> Option<anyhow::Error> {
let f = match parse_free(args) {
        Ok(f) => f,
        Err(e) => return Some(anyhow!(e)),
    };
    let text = f.positional.join(" ");
    if text.is_empty() {
        if f.hook { return None; }
        return Some(anyhow!("usage: ctx [--k 3] [--max-d 0.8] [--hook] <text>"));
    }
    let vec = match embed::embed_text(&text) {
        Ok(v) => v,
        Err(_) => {
            if f.hook { return None; }
            return Some(anyhow!("embedding unavailable"));
        }
    };
    let conn = match open(&f.db).await {
        Ok(c) => c,
        Err(_) => {
            if f.hook { return None; }
            return Some(anyhow!("db unavailable"));
        }
    };
    let mut sections = vec![];

    // Memories
    let memories = query::query(&conn,
        "SELECT id, category, content, vector_distance_cos(embedding, vector8(?1)) AS d FROM memories WHERE embedding IS NOT NULL AND vector_distance_cos(embedding, vector8(?1)) <= ?2 ORDER BY d ASC LIMIT ?3",
        vec![turso::Value::Text(vec.clone()), turso::Value::Real(f.max_d), turso::Value::Integer(f.k as i64)],
        |row| {
            Ok((crate::row::col_i64(row, 0)?, crate::row::col_text(row, 1)?, crate::row::col_text(row, 2)?, crate::row::col_opt_f64(row, 3)?))
        }).await.unwrap_or_default();
    let mut mem_lines = vec![];
    for (id, cat, content, d) in memories {
        let short = crate::page::truncate(&content, 200);
        mem_lines.push(format!("[{id}] ({cat}, d={d:.3}) {short}"));
    }
    if !mem_lines.is_empty() {
        sections.push(format!("cross-project memories (matcha recall):\n{}", mem_lines.join("\n")));
    }

    // Entries — project-scoped
    let cwd = cwd();
    let project = db::project_for(&cwd);
    let entries = query::query(&conn,
        "SELECT id, kind, title, content, vector_distance_cos(embedding, vector8(?1)) AS d FROM entries WHERE project = ?2 AND embedding IS NOT NULL AND vector_distance_cos(embedding, vector8(?1)) <= ?3 ORDER BY d ASC LIMIT ?4",
        vec![turso::Value::Text(vec.clone()), turso::Value::Text(project.clone()), turso::Value::Real(f.max_d), turso::Value::Integer(f.k as i64)],
        |row| {
            Ok((crate::row::col_i64(row, 0)?, crate::row::col_text(row, 1)?, crate::row::col_text(row, 2)?, crate::row::col_text(row, 3)?, crate::row::col_opt_f64(row, 4)?))
        }).await.unwrap_or_default();
    let mut entry_lines = vec![];
    for (id, kind, title, content, d) in entries {
        let short = crate::page::truncate(&content, 200);
        entry_lines.push(format!("[{id}] ({kind}, d={d:.3}) {title}\n    {short}"));
    }
    if !entry_lines.is_empty() {
        sections.push(format!("project context (matcha search):\n{}", entry_lines.join("\n")));
    }

    // Findings — active, project-scoped
    let finding_lines = match finding::recall(&conn, &text, f.k as i64, f.max_d, Some(&project)).await {
        Ok(findings) => findings.iter().map(|f| {
            let body_short = crate::page::truncate(&f.body, 200);
            format!("[{}] ({}) {} — {}", f.id, f.status, f.title, body_short)
        }).collect::<Vec<_>>(),
        Err(_) => vec![],
    };
    if !finding_lines.is_empty() {
        sections.push(format!("evidence-bearing findings:\n{}", finding_lines.join("\n")));
    }

    if sections.is_empty() {
        if f.hook { return None; }
        println!("(no results)");
        return None;
    }

    let body = sections.join("\n");
    if !f.hook {
        println!("{body}");
        return None;
    }
    let payload = serde_json::json!({
        "hookSpecificOutput": {
            "hookEventName": "UserPromptSubmit",
            "additionalContext": format!("Stored context relevant to this prompt (background; verify before relying on it):\n{body}"),
        }
    });
    println!("{payload}");
    None
}

// ---- page ----

pub async fn page(args: &[String]) -> Option<anyhow::Error> {
    let f = match parse(args) {
        Ok(f) => f,
        Err(e) => return Some(anyhow!(e)),
    };
    let conn = match open(&f.db).await {
        Ok(c) => c,
        Err(e) => return Some(anyhow::anyhow!(e.to_string())),
    };
    let cwd = cwd();
    let project = db::project_for(&cwd);
    let out = match page::build_page(&conn, &project, f.k, f.tasks, f.entries).await {
        Ok(o) => o,
        Err(e) => return Some(anyhow::anyhow!(e.to_string())),
    };
    print!("{out}");
    None
}

// ---- session-start ----
// Ground a fresh session: in-flight tasks + recent entries. Static queries
// only (no embedding), so it's cheap and works with the model unavailable.
// With --hook, emits hookSpecificOutput JSON (OpenCode plugin / Claude Code
// hook shape); otherwise prints the block plainly.

pub async fn session_start(args: &[String]) -> Option<anyhow::Error> {
let f = match parse_free(args) {
        Ok(f) => f,
        Err(e) => return Some(anyhow!(e)),
    };
    let conn = match open(&f.db).await {
        Ok(c) => c,
        Err(e) => return Some(anyhow::anyhow!(e.to_string())),
    };
    let cwd = cwd();
    let project = db::project_for(&cwd);

    // Self-seed the code index (detached, background) when this is a verified
    // project with an empty index. Never inline: the first index run loads the
    // embedding model, which must not block a fresh session. Silent on failure.
    let _ = crate::seed::maybe_seed(&cwd, "", &project).await;

    let mut sections = vec![];

    // In-flight tasks
    let tasks = query::query(
        &conn,
        "SELECT id, description, tags, priority FROM tasks WHERE project = ?1 AND status = 'in_progress' ORDER BY priority DESC, started_at DESC LIMIT 8",
        vec![turso::Value::Text(project.clone())],
        |row| {
            Ok((
                crate::row::col_i64(row, 0)?,
                crate::row::col_text(row, 1)?,
                crate::row::col_opt_text(row, 2)?.unwrap_or_default(),
                crate::row::col_opt_f64(row, 3)?,
            ))
        },
    )
    .await
    .unwrap_or_default();
    if !tasks.is_empty() {
        let lines: Vec<String> = tasks
            .iter()
            .map(|(id, desc, tags, prio)| {
                let mut s = format!("[{id}] {desc}");
                if !tags.is_empty() {
                    s.push_str(&format!("  #{}", tags.replace(',', " #")));
                }
                if *prio != 0.0 {
                    s.push_str(&format!("  p{prio:.0}"));
                }
                s
            })
            .collect();
        sections.push(format!("work in flight (matcha task list --status in_progress):\n{}", lines.join("\n")));
    }

    // Recent entries
    let entries = query::query(
        &conn,
        "SELECT id, kind, title FROM entries WHERE project = ?1 ORDER BY created_at DESC LIMIT 3",
        vec![turso::Value::Text(project.clone())],
        |row| {
            Ok((
                crate::row::col_i64(row, 0)?,
                crate::row::col_text(row, 1)?,
                crate::row::col_text(row, 2)?,
            ))
        },
    )
    .await
    .unwrap_or_default();
    if !entries.is_empty() {
        let lines: Vec<String> = entries
            .iter()
            .map(|(id, kind, title)| format!("[{id}] ({kind}) {title}"))
            .collect();
        sections.push(format!(
            "recent context entries (matcha search \"...\" for details):\n{}",
            lines.join("\n")
        ));
    }

    if sections.is_empty() {
        if f.hook {
            return None; // nothing to ground: silent
        }
        println!("(no project context yet)");
        return None;
    }

    let body = sections.join("\n\n");
    if !f.hook {
        println!("{body}");
        return None;
    }
    let payload = serde_json::json!({
        "hookSpecificOutput": {
            "hookEventName": "SessionStart",
            "additionalContext": format!("Project context db state (background; verify before relying on it):\n{body}"),
        }
    });
    println!("{payload}");
    None
}

