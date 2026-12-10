// ---- eval ----
//
// The evaluation loop's CLI. `eval start` records the intent to run an agent
// against a subject and prints the invocation the harness should carry out;
// `eval record` closes it with a verdict. matcha never runs a model — see the
// module header in src/eval.rs.

use anyhow::anyhow;
use super::open;
use super::parse;

pub async fn eval_dispatch(args: &[String]) -> Option<anyhow::Error> {
    if args.is_empty() {
        return Some(anyhow!("usage: eval <start|record|list|show> [flags]"));
    }
    let sub = args[0].as_str();
    let rest = &args[1..];
    match sub {
        "start" => eval_start(rest).await,
        // `run` is the documented alias: the plan and the docs both say
        // `eval run`, and a command that only answers to `start` would make the
        // usage text a lie.
        "run" => eval_start(rest).await,
        "record" => eval_record(rest).await,
        "list" => eval_list(rest).await,
        "show" => eval_show(rest).await,
        other => Some(anyhow!(
            "unknown eval subcommand {other:?} (start|record|list|show)"
        )),
    }
}

/// Record the intent to run an agent against a subject, then print the
/// invocation. Nothing is executed: the harness runs the agent, matcha records
/// what was supposed to happen and later what did.
async fn eval_start(args: &[String]) -> Option<anyhow::Error> {
    let f = match parse(args) {
        Ok(f) => f,
        Err(e) => return Some(anyhow!(e)),
    };
    // The evaluated agent goes in --name, NOT --agent: `--agent` already means
    // "which agent is doing this work" everywhere else in matcha (task start,
    // status), and overload it here and `eval start --agent reviewer` would be
    // ambiguous between "reviewer is evaluated" and "reviewer is the runner".
    let agent_name = f.name.trim();
    if agent_name.is_empty() || f.subject.is_empty() {
        return Some(anyhow!(
            "usage: eval start --name <agent> --subject <s> [--subject-ref JSON] \
             [--session id] [--agent runner] [--project p]"
        ));
    }
    let conn = match open(&f.db).await {
        Ok(c) => c,
        Err(e) => return Some(anyhow::anyhow!(e.to_string())),
    };
    let project = if f.project.is_empty() {
        None
    } else {
        Some(f.project.as_str())
    };
    let session = if f.session.is_empty() {
        None
    } else {
        Some(f.session.as_str())
    };
    let runner = if f.agent.is_empty() {
        None
    } else {
        Some(f.agent.as_str())
    };
    let id = match crate::eval::start(
        &conn,
        agent_name,
        &f.subject,
        &f.subject_ref,
        project,
        session,
        runner,
    )
    .await
    {
        Ok(id) => id,
        Err(e) => return Some(anyhow::anyhow!(e.to_string())),
    };
    let ev = match crate::eval::by_id(&conn, id).await {
        Ok(Some(e)) => e,
        Ok(None) => return Some(anyhow!("evaluation {id} not found after insert")),
        Err(e) => return Some(anyhow::anyhow!(e.to_string())),
    };

    println!(
        "eval {id} pending — {} v{} (log {}) on {:?}",
        ev.agent_name.as_deref().unwrap_or("?"),
        ev.agent_version.unwrap_or(0),
        ev.log_id.as_deref().unwrap_or("-"),
        ev.subject
    );

    // The invocation, so the pending row is actionable rather than merely
    // recorded. It points at the RENDERED agent and the MCP tool, not at a
    // model call matcha would make.
    println!("\nharness invocation:");
    println!("  matcha agent render --name {} --format <opencode|claude|codex|hermes>", ev.agent_name.as_deref().unwrap_or(""));
    println!("  mcp: agent_show(name=\"{}\")", ev.agent_name.as_deref().unwrap_or(""));
    println!("\nthen close it: matcha eval record --id {id} --verdict pass|fail|warn [--summary s] [--finding id,...]");
    None
}

/// Close a pending run with a verdict and link the findings it produced.
/// The verdict and every finding link land in ONE transaction: a bad id or
/// a lock error rolls the whole close back, so the evaluation is never left
/// closed-but-unlinked.
async fn eval_record(args: &[String]) -> Option<anyhow::Error> {
    let f = match parse(args) {
        Ok(f) => f,
        Err(e) => return Some(anyhow!(e)),
    };
    if f.id == 0 {
        return Some(anyhow!("usage: eval record --id N --verdict pass|fail|warn [--summary s] [--finding id,...]"));
    }
    if f.verdict.is_empty() {
        return Some(anyhow!("eval record requires --verdict"));
    }
    let conn = match open(&f.db).await {
        Ok(c) => c,
        Err(e) => return Some(anyhow::anyhow!(e.to_string())),
    };
    // --finding takes a comma-separated id list. Parsed here rather than in the
    // shared parser: it is one command's flag shape, not a global convention.
    let mut ids: Vec<i64> = Vec::new();
    if !f.finding.trim().is_empty() {
        ids = f
            .finding
            .split(',')
            .filter_map(|s| s.trim().parse::<i64>().ok())
            .collect();
        if ids.is_empty() {
            return Some(anyhow!("--finding expected comma-separated ids, got {:?}", f.finding));
        }
    }
    match crate::eval::record_with_findings(&conn, f.id, &f.verdict, &f.summary, &ids).await {
        Ok(linked) => {
            println!("eval {} → {} ({} finding(s) linked)", f.id, f.verdict, linked);
            None
        }
        Err(e) => Some(anyhow::anyhow!(e.to_string())),
    }
}

async fn eval_list(args: &[String]) -> Option<anyhow::Error> {
    let f = match parse(args) {
        Ok(f) => f,
        Err(e) => return Some(anyhow!(e)),
    };
    let conn = match open(&f.db).await {
        Ok(c) => c,
        Err(e) => return Some(anyhow::anyhow!(e.to_string())),
    };
    // The documented filter is `--agent` (cli_meta + SKILL.md): the evaluated
    // agent's name. `--name` is the runner flag on `eval start`; reading it
    // here made `--agent` a silent no-op. Both are accepted so a caller that
    // remembers the start-side flag still gets a filter, not an empty list.
    let agent_name = if !f.agent.is_empty() {
        Some(f.agent.as_str())
    } else if !f.name.is_empty() {
        Some(f.name.as_str())
    } else {
        None
    };
    let verdict = if f.verdict.is_empty() { None } else { Some(f.verdict.as_str()) };
    let project = if f.project.is_empty() { None } else { Some(f.project.as_str()) };
    let rows = match crate::eval::list(&conn, agent_name, verdict, project, f.k).await {
        Ok(r) => r,
        Err(e) => return Some(anyhow::anyhow!(e.to_string())),
    };
    if rows.is_empty() {
        println!("no evaluations");
        return None;
    }
    for e in rows {
        println!(
            "[{:>4}] {:<8} {:<22} v{:>2}  {}",
            e.id,
            e.verdict,
            e.agent_name.as_deref().unwrap_or("?"),
            e.agent_version.unwrap_or(0),
            crate::page::truncate(&e.subject, 60)
        );
    }
    None
}

async fn eval_show(args: &[String]) -> Option<anyhow::Error> {
    let f = match parse(args) {
        Ok(f) => f,
        Err(e) => return Some(anyhow!(e)),
    };
    if f.id == 0 {
        return Some(anyhow!("usage: eval show --id N"));
    }
    let conn = match open(&f.db).await {
        Ok(c) => c,
        Err(e) => return Some(anyhow::anyhow!(e.to_string())),
    };
    let ev = match crate::eval::by_id(&conn, f.id).await {
        Ok(Some(e)) => e,
        Ok(None) => return Some(anyhow!("evaluation {} not found", f.id)),
        Err(e) => return Some(anyhow::anyhow!(e.to_string())),
    };
    println!("[{:>4}] {} — {} v{}", ev.id, ev.verdict, ev.agent_name.as_deref().unwrap_or("?"), ev.agent_version.unwrap_or(0));
    println!("  subject: {}", ev.subject);
    if let Some(ref r) = ev.subject_ref { println!("  subject-ref: {}", crate::page::truncate(r, 200)); }
    println!("  pinned: log={} at {}", ev.log_id.as_deref().unwrap_or("-"), ev.created_at);
    if let Some(ref s) = ev.summary { println!("  summary: {s}"); }
    if let Some(ref p) = ev.project { println!("  project: {p}"); }

    // The rubric the run was measured against, resolved from the PINNED log_id.
    // This is what makes the verdict auditable: if the rubric changed since,
    // this still shows the one in force.
    match crate::eval::rubric_for(&conn, &ev).await {
        Ok(Some(r)) => println!("\nrubric (as pinned):\n{}", crate::agent::render_rubric_md(&r)),
        Ok(None) => {}
        Err(e) => return Some(anyhow::anyhow!(e.to_string())),
    }

    match crate::eval::findings_for(&conn, ev.id).await {
        Ok(fs) if !fs.is_empty() => {
            println!("\nfindings ({}):", fs.len());
            for x in fs {
                println!("  [{}] {} — {} [{}]", x.id, x.title, crate::page::truncate(&x.body, 60), x.status);
            }
        }
        Ok(_) => println!("\n(no linked findings)"),
        Err(e) => return Some(anyhow::anyhow!(e.to_string())),
    }
    None
}