// ---- status ----
// Agent-status: what every agent (and this session) has in flight, from the
// task log's attribution columns. Workers bracket work with
// `task start --session … --agent …` / `task done`; the main model (or a hook)
// asks `matcha status` to see open work without trusting whatever an agent
// happened to return in its reply — the state lives in the db, not in an
// agent's prose.
//
// Output is deterministic and static-query-only (no embedding), so it works
// with the embedding model unavailable and is cheap enough for a hook.

use anyhow::anyhow;

use super::cwd;
use super::open;
use super::parse;

/// `matcha status [--project p] [--session id] [--agent name] [--k 20] [--hook]`
///
/// Groups in-progress tasks by agent (or session when no agent is recorded),
/// newest first. `--hook` emits the hookSpecificOutput JSON shape so a
/// SessionStart hook can inject it as additional context.
pub async fn status(args: &[String]) -> Option<anyhow::Error> {
    let f = match parse(args) {
        Ok(f) => f,
        Err(e) => return Some(anyhow!(e)),
    };
    let cwd_ = cwd();
    let project = if f.project.is_empty() {
        crate::db::project_for(&cwd_)
    } else {
        f.project.clone()
    };
    if project.is_empty() {
        return Some(anyhow!("cannot infer a project (pass --project)"));
    }
    let conn = match open(&f.db).await {
        Ok(c) => c,
        Err(e) => return Some(anyhow::anyhow!(e.to_string())),
    };

    // In-progress tasks, attributed. Group key: agent when recorded, else
    // session, else "unattributed".
    let mut sql = "SELECT COALESCE(NULLIF(agent,''), NULLIF(session_id,''), '(unattributed)') AS who, \
                   id, description, priority, started_at \
                   FROM tasks WHERE project = ?1 AND status = 'in_progress'".to_string();
    let mut params: Vec<turso::Value> = vec![turso::Value::Text(project.clone())];
    if !f.session.is_empty() {
        sql.push_str(" AND session_id = ?");
        params.push(turso::Value::Text(f.session.clone()));
    }
    if !f.agent.is_empty() {
        sql.push_str(" AND agent = ?");
        params.push(turso::Value::Text(f.agent.clone()));
    }
    sql.push_str(" ORDER BY who ASC, priority DESC, started_at DESC LIMIT ?");
    params.push(turso::Value::Integer(f.k as i64));

    let rows = match crate::query::query(&conn, &sql, params, |row| {
        Ok((
            crate::row::col_text(row, 0)?,
            crate::row::col_i64(row, 1)?,
            crate::row::col_text(row, 2)?,
            crate::row::col_opt_f64(row, 3)?,
            crate::row::col_text(row, 4)?,
        ))
    })
    .await
    {
        Ok(r) => r,
        Err(e) => return Some(anyhow::anyhow!(e.to_string())),
    };

    if rows.is_empty() {
        if f.hook {
            // Nothing to ground with: emit nothing (never-block contract).
            return None;
        }
        println!("(no in-progress tasks for {project})");
        return None;
    }

    // Group by who, preserving SQL order.
    type Group = (String, Vec<(i64, String, f64, String)>);
    let mut groups: Vec<Group> = Vec::new();
    for (who, id, desc, prio, started) in rows {
        match groups.iter_mut().find(|(w, _)| *w == who) {
            Some((_, items)) => items.push((id, desc, prio, started)),
            None => groups.push((who, vec![(id, desc, prio, started)])),
        }
    }

    let mut lines = vec![format!("matcha status — in-progress work for {project}:")];
    for (who, items) in &groups {
        lines.push(format!("  @{who}"));
        for (id, desc, prio, started) in items {
            let p = if *prio != 0.0 { format!(" p{prio:.0}") } else { String::new() };
            lines.push(format!("    [{id}]{p} {desc}  ({started})"));
        }
    }
    let out = lines.join("\n");

    if f.hook {
        // Hook shape: SessionStart additionalContext (same contract the
        // session-start hook uses).
        println!(
            "{}",
            serde_json::json!({
                "hookSpecificOutput": {
                    "hookEventName": "SessionStart",
                    "additionalContext": out,
                }
            })
        );
    } else {
        println!("{out}");
    }
    None
}
