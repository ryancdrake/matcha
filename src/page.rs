// Deterministic, LLM-free curated markdown page: active findings + tasks + recent
// entries + agent evaluators and verdicts. Nothing here is synthesized.

use anyhow::Result;
use turso::Connection;

pub async fn build_page(conn: &Connection, project: &str, k_findings: usize, k_tasks: usize, k_entries: usize) -> Result<String> {
    let mut out = String::new();
    out.push_str("# matcha — ");
    out.push_str(project);
    out.push_str("\n\n");
    out.push_str("_Deterministic rendering. Not a synthesis. Verify before relying._\n\n");

    // Active findings
    let findings = crate::query::query(
        conn,
        "SELECT id, title, body, status, created_at FROM findings WHERE project = ?1 AND status = 'active' ORDER BY created_at DESC LIMIT ?2",
        vec![turso::Value::Text(project.to_string()), turso::Value::Integer(k_findings as i64)],
        |row| {
            Ok((crate::row::col_i64(row, 0)?, crate::row::col_text(row, 1)?, crate::row::col_text(row, 2)?, crate::row::col_text(row, 3)?, crate::row::col_text(row, 4)?))
        },
    ).await?;

    out.push_str("## Active findings\n\n");
    if findings.is_empty() {
        out.push_str("_none_\n\n");
    } else {
        for (id, title, body, status, created_at) in findings {
            let body_short = truncate(&body, 400);
            out.push_str(&format!("- **[{}]** ({}) {} ({})\n  {}\n\n", id, status, title, created_at, body_short));
        }
    }

    // Tasks
    let tasks = crate::query::query(
        conn,
        "SELECT id, status, description, tags, priority, started_at FROM tasks WHERE project = ?1 AND status = 'in_progress' ORDER BY priority DESC, started_at DESC LIMIT ?2",
        vec![turso::Value::Text(project.to_string()), turso::Value::Integer(k_tasks as i64)],
        |row| {
            Ok((crate::row::col_i64(row, 0)?, crate::row::col_text(row, 1)?, crate::row::col_text(row, 2)?, crate::row::col_opt_text(row, 3)?.unwrap_or_default(), crate::row::col_opt_f64(row, 4)?, crate::row::col_text(row, 5)?))
        },
    ).await?;

    out.push_str("## Work in flight\n\n");
    if tasks.is_empty() {
        out.push_str("_none_\n\n");
    } else {
        for (id, stat, desc, tags, _prio, started_at) in tasks {
            let tags_str = if tags.is_empty() { "".to_string() } else { format!(" #{}", tags.replace(',', " #")) };
            out.push_str(&format!("- **[{}]** ({}) {} {} ({})\n\n", id, stat, desc, tags_str, started_at));
        }
    }

    // Recent entries
    let entries = crate::query::query(
        conn,
        "SELECT id, kind, title, content, created_at FROM entries WHERE project = ?1 ORDER BY created_at DESC LIMIT ?2",
        vec![turso::Value::Text(project.to_string()), turso::Value::Integer(k_entries as i64)],
        |row| {
            Ok((crate::row::col_i64(row, 0)?, crate::row::col_text(row, 1)?, crate::row::col_text(row, 2)?, crate::row::col_text(row, 3)?, crate::row::col_text(row, 4)?))
        },
    ).await?;

    out.push_str("## Recent entries\n\n");
    if entries.is_empty() {
        out.push_str("_none_\n\n");
    } else {
        for (id, kind, title, content, created_at) in entries {
            let body_short = truncate(&content, 200);
            out.push_str(&format!("- **[{}]** ({}) {} — {} ({})\n\n", id, kind, title, body_short, created_at));
        }
    }

    // Agents: active evaluators and recent verdicts. Deliberately a summary and
    // nothing more — `page` is deterministic rendering, so it reports what is
    // recorded (a persona, a verdict, a pin) and never synthesizes an opinion
    // about how good any of it is.
    let agents = crate::query::query(
        conn,
        "SELECT name, kind, current_version, status FROM agents WHERE status = 'active' AND kind = 'evaluator' ORDER BY name LIMIT ?1",
        vec![turso::Value::Integer(20)],
        |row| {
            Ok((crate::row::col_text(row, 0)?, crate::row::col_text(row, 1)?, crate::row::col_i64(row, 2)?, crate::row::col_text(row, 3)?))
        },
    ).await?;
    let verdicts = crate::query::query(
        conn,
        "SELECT id, verdict, agent_name, agent_version, subject, created_at FROM evaluations WHERE project = ?1 ORDER BY id DESC LIMIT ?2",
        vec![turso::Value::Text(project.to_string()), turso::Value::Integer(10)],
        |row| {
            Ok((crate::row::col_i64(row, 0)?, crate::row::col_text(row, 1)?, crate::row::col_text(row, 2)?, crate::row::col_i64(row, 3)?, crate::row::col_text(row, 4)?, crate::row::col_text(row, 5)?))
        },
    ).await?;

    if !agents.is_empty() || !verdicts.is_empty() {
        out.push_str("## Agents\n\n");
        if agents.is_empty() {
            out.push_str("_no active evaluators_\n\n");
        } else {
            out.push_str("**Evaluators:**\n\n");
            for (name, kind, ver, status) in &agents {
                out.push_str(&format!("- `{name}` ({kind} v{ver}, {status})\n"));
            }
            out.push('\n');
        }
        if verdicts.is_empty() {
            out.push_str("_no recorded evaluations_\n\n");
        } else {
            out.push_str("**Recent verdicts:**\n\n");
            for (id, verdict, agent_name, ver, subject, created_at) in &verdicts {
                out.push_str(&format!(
                    "- **[{}]** {} — {} v{} on {} ({})\n",
                    id, verdict, agent_name, ver, truncate(subject, 60), created_at
                ));
            }
            out.push('\n');
        }
    }

    out.push_str("---\n_Deterministic rendering. Not a synthesis._\n");
    Ok(out)
}

/// Truncate to at most n bytes, at a UTF-8 boundary. Returns the original if shorter.
pub fn truncate(s: &str, n: usize) -> &str {
    if s.len() <= n {
        return s;
    }
    let mut end = n;
    while end > 0 && !std_str_is_utf8_byte(s.as_bytes()[end]) {
        end -= 1;
    }
    &s[..end]
}

fn std_str_is_utf8_byte(b: u8) -> bool {
    b & 0xC0 != 0x80
}
