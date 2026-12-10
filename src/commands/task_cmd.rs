// ---- task ----
// Work-item log per project, with agent-status attribution: who (session,
// agent) opened each row. `matcha status` is the read side — what every
// agent has in flight — see src/commands/status.rs.


use anyhow::anyhow;
use crate::db;
use crate::query;
use super::cwd;
use super::open;
use super::parse;


pub async fn task(args: &[String]) -> Option<anyhow::Error> {
    if args.is_empty() {
        return Some(anyhow!("usage: task start <description> | task done <id> | task abandon <id> | task list [--status s] [--tag t] [--k 20]\n  task start also takes [--session id] [--agent name] (agent-status attribution)"));
    }
    let sub = args[0].as_str();
    let rest = &args[1..];
    match sub {
        "start" => task_start(rest).await,
        "done" | "abandon" => task_close(rest, sub).await,
        "list" => task_list(rest).await,
        other => Some(anyhow!("unknown task subcommand {other:?} (start|done|abandon|list)")),
    }
}

async fn task_start(args: &[String]) -> Option<anyhow::Error> {
    let f = match parse(args) {
        Ok(f) => f,
        Err(e) => return Some(anyhow!(e)),
    };
    let desc = f.positional.join(" ");
    if desc.is_empty() {
        return Some(anyhow!("usage: task start <description>"));
    }
    let cwd = cwd();
    // --project overrides the cwd inference (write-scope: an agent working
    // in one repo can still record a task for another).
    let project = if f.project.is_empty() {
        db::project_for(&cwd)
    } else {
        f.project.clone()
    };
    let conn = match open(&f.db).await {
        Ok(c) => c,
        Err(e) => return Some(anyhow::anyhow!(e.to_string())),
    };
    // Agent-status attribution: --session/--agent record who opened the work.
    // NULL when not given (rows written before attribution exist).
    let session = if f.session.is_empty() { None } else { Some(f.session.clone()) };
    let agent = if f.agent.is_empty() { None } else { Some(f.agent.clone()) };
    let sql = "INSERT INTO tasks (description, project, tags, priority, session_id, agent) VALUES (?1, ?2, ?3, ?4, ?5, ?6)";
    let params: Vec<turso::Value> = vec![
        turso::Value::Text(desc),
        turso::Value::Text(project.clone()),
        turso::Value::Text(f.tags.clone()),
        turso::Value::Integer(f.priority),
        match &session { Some(s) => turso::Value::Text(s.clone()), None => turso::Value::Null },
        match &agent { Some(a) => turso::Value::Text(a.clone()), None => turso::Value::Null },
    ];
    if let Err(e) = query::execute(&conn, sql, params).await {
        return Some(anyhow::anyhow!(e.to_string()));
    }
    let id = conn.last_insert_rowid();
    let _ = db::ensure_project(&conn, &project, &cwd.to_string_lossy()).await;
    println!("task {id} started");
    None
}

async fn task_close(args: &[String], sub: &str) -> Option<anyhow::Error> {
    let f = match parse(args) {
        Ok(f) => f,
        Err(e) => return Some(anyhow!(e)),
    };
    if f.positional.len() != 1 {
        return Some(anyhow!("usage: task {sub} <id>"));
    }
    let id: i64 = match f.positional[0].parse() {
        Ok(n) => n,
        Err(_) => return Some(anyhow!("task id must be a number, got {:?}", f.positional[0])),
    };
    let new_status = if sub == "abandon" { "abandoned" } else { "completed" };
    let conn = match open(&f.db).await {
        Ok(c) => c,
        Err(e) => return Some(anyhow::anyhow!(e.to_string())),
    };
    let sql = "UPDATE tasks SET status = ?1, finished_at = datetime('now') WHERE id = ?2";
    let params: Vec<turso::Value> = vec![turso::Value::Text(new_status.to_string()), turso::Value::Integer(id)];
    let n = match query::execute(&conn, sql, params).await {
        Ok(n) => n,
        Err(e) => return Some(anyhow::anyhow!(e.to_string())),
    };
    if n == 0 {
        return Some(anyhow!("no task with id {id}"));
    }
    println!("task {id} {new_status}");
    None
}

async fn task_list(args: &[String]) -> Option<anyhow::Error> {
    let f = match parse(args) {
        Ok(f) => f,
        Err(e) => return Some(anyhow!(e)),
    };
    let conn = match open(&f.db).await {
        Ok(c) => c,
        Err(e) => return Some(anyhow::anyhow!(e.to_string())),
    };
    let cwd = cwd();
    let project = if f.project.is_empty() {
        db::project_for(&cwd)
    } else {
        f.project.clone()
    };
    let mut sql = "SELECT id, status, description, tags, priority, started_at, finished_at, COALESCE(session_id,''), COALESCE(agent,'') FROM tasks WHERE project = ?".to_string();
    let mut params: Vec<turso::Value> = vec![turso::Value::Text(project)];
    if !f.status.is_empty() {
        sql.push_str(" AND status = ?");
        params.push(turso::Value::Text(f.status.clone()));
    }
    if !f.tags.is_empty() {
        sql.push_str(" AND (',' || COALESCE(tags,'') || ',') LIKE ?");
        params.push(turso::Value::Text(format!("%,{},%", f.tags)));
    }
    sql.push_str(" ORDER BY priority DESC, started_at DESC LIMIT ?");
    params.push(turso::Value::Integer(f.k as i64));
    let rows = match query::query(&conn, &sql, params, |row| {
        Ok((crate::row::col_i64(row, 0)?, crate::row::col_text(row, 1)?, crate::row::col_text(row, 2)?, crate::row::col_opt_text(row, 3)?.unwrap_or_default(), crate::row::col_opt_f64(row, 4)?, crate::row::col_text(row, 5)?, crate::row::col_text(row, 6)?, crate::row::col_text(row, 7)?, crate::row::col_text(row, 8)?))
    }).await {
        Ok(r) => r,
        Err(e) => return Some(anyhow::anyhow!(e.to_string())),
    };
    let mut n = 0;
    for (id, st, desc, tg, prio, started, finished, session, agent) in rows {
        let when = if finished.is_empty() { started } else { format!("{started} -> {finished}") };
        let mut meta = String::new();
        if !tg.is_empty() {
            meta.push_str(&format!(" #{}", tg.replace(',', " #")));
        }
        if prio != 0.0 {
            meta.push_str(&format!(" p{prio:.0}"));
        }
        // Agent-status attribution: show who opened the work when known.
        if !agent.is_empty() || !session.is_empty() {
            let who = if !agent.is_empty() { agent } else { session };
            meta.push_str(&format!(" @{who}"));
        }
        n += 1;
        let meta_prefix = if meta.is_empty() { "".to_string() } else { format!("{meta} ") };
        println!("[{id}] ({st}) {meta_prefix}{desc}  ({when})");
    }
    if n == 0 {
        println!("(no tasks)");
    }
    None
}

