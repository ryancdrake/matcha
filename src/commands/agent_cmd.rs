// ---- agent ----

use anyhow::anyhow;
use std::path::PathBuf;
use crate::db;
use super::cwd;
use super::open;
use super::parse;
use super::record_vec;

pub async fn agent_dispatch(args: &[String]) -> Option<anyhow::Error> {
    if args.is_empty() {
        return Some(anyhow!("usage: agent <add|list|show|history|update|supersede|render> [flags]"));
    }
    let sub = args[0].as_str();
    let rest = &args[1..];
    match sub {
        "add" => agent_add(rest).await,
        "list" => agent_list(rest).await,
        "show" => agent_show(rest).await,
        "history" => agent_history(rest).await,
        "update" => agent_update(rest).await,
        "supersede" => agent_supersede(rest).await,
        "render" => agent_render(rest).await,
        other => Some(anyhow!(
            "unknown agent subcommand {other:?} (add|list|show|history|update|supersede|render)"
        )),
    }
}

async fn agent_add(args: &[String]) -> Option<anyhow::Error> {
    let f = match parse(args) {
        Ok(f) => f,
        Err(e) => return Some(anyhow!(e)),
    };
    let name = f.name.trim().to_string();
    if name.is_empty() || f.title.is_empty() || f.body.is_empty() || f.evidence.is_empty() {
        return Some(anyhow!(
            "usage: agent add --name <name> --title t --body b --evidence JSON \
             [--kind persona|evaluator] [--rubric JSON] [--model-hint h] [--mode primary|subagent|all] \
             [--permissions JSON] [--max-steps N] [--project p] [--status active]"
        ));
    }
    let kind = if f.kind.is_empty() { "persona".to_string() } else { f.kind.clone() };
    let mode = if f.mode.is_empty() { "subagent".to_string() } else { f.mode.clone() };
    let status = if f.status.is_empty() { "active".to_string() } else { f.status.clone() };

    // Scope: --project scopes the agent to a project. Anything else (including
    // --global) leaves it central — personas are usually shared (a reviewer, a
    // standard evaluator), and an accidental project tag would hide it from
    // every other checkout. --global is accepted and documented for explicitness
    // at call sites, not as a third state.
    let project: Option<String> = if !f.project.is_empty() {
        Some(f.project.clone())
    } else {
        None
    };

    let conn = match open(&f.db).await {
        Ok(c) => c,
        Err(e) => return Some(anyhow::anyhow!(e.to_string())),
    };
    let embedding = crate::embed::embed_text(&format!("{}: {}", f.title, f.body)).ok();
    let id = match crate::agent::add(
        &conn, &name, &f.title, &f.body, &kind, &f.rubric, &f.evidence,
        &f.model_hint, &mode, &f.permissions, f.max_steps, project.as_deref(), &status,
        embedding.as_deref(),
    )
    .await
    {
        Ok(id) => id,
        Err(e) => return Some(anyhow::anyhow!(e.to_string())),
    };
    if let Some(ref p) = project {
        let _ = db::ensure_project(&conn, p, &cwd().to_string_lossy()).await;
    }
    record_vec(&conn, "agents", id, &embedding.unwrap_or_default()).await;
    println!("agent {id} stored (name={name}, kind={kind}, scope={})", if project.is_some() { "project" } else { "global" });
    None
}

async fn agent_list(args: &[String]) -> Option<anyhow::Error> {
    let f = match parse(args) {
        Ok(f) => f,
        Err(e) => return Some(anyhow!(e)),
    };
    let conn = match open(&f.db).await {
        Ok(c) => c,
        Err(e) => return Some(anyhow::anyhow!(e.to_string())),
    };
    let status = if f.status.is_empty() { None } else { Some(f.status.as_str()) };
    let kind = if f.kind.is_empty() { None } else { Some(f.kind.as_str()) };
    let project = if f.project.is_empty() { None } else { Some(f.project.as_str()) };
    let agents = match crate::agent::list(&conn, status, kind, project, f.global, f.k).await {
        Ok(a) => a,
        Err(e) => return Some(anyhow::anyhow!(e.to_string())),
    };
    if agents.is_empty() {
        println!("no agents");
        return None;
    }
    for a in agents {
        let scope = a.project.as_deref().unwrap_or("global");
        println!(
            "[{:>4}] {:<22} {:<10} {:<10} v{:>2}  {}",
            a.id, a.name, a.kind, a.status, a.current_version, a.title
        );
        println!("        scope={scope} mode={}", a.mode);
    }
    None
}

async fn agent_show(args: &[String]) -> Option<anyhow::Error> {
    let f = match parse(args) {
        Ok(f) => f,
        Err(e) => return Some(anyhow!(e)),
    };
    let name = f.name.trim();
    if name.is_empty() && f.id == 0 {
        return Some(anyhow!("usage: agent show --name <name> | --id N"));
    }
    let conn = match open(&f.db).await {
        Ok(c) => c,
        Err(e) => return Some(anyhow::anyhow!(e.to_string())),
    };
    let agent = if f.id != 0 {
        match crate::agent::by_id(&conn, f.id).await {
            Ok(Some(a)) => a,
            Ok(None) => return Some(anyhow!("agent {} not found", f.id)),
            Err(e) => return Some(anyhow::anyhow!(e.to_string())),
        }
    } else {
        match crate::agent::by_name(&conn, name).await {
            Ok(Some(a)) => a,
            Ok(None) => return Some(anyhow!("agent {name:?} not found")),
            Err(e) => return Some(anyhow::anyhow!(e.to_string())),
        }
    };
    println!("[{:>4}] {} — {}", agent.id, agent.name, agent.title);
    println!("  kind={} mode={} status={} v{} scope={}",
        agent.kind, agent.mode, agent.status, agent.current_version,
        agent.project.as_deref().unwrap_or("global"));
    if let Some(ref m) = agent.model_hint { println!("  model-hint: {m}"); }
    if let Some(s) = agent.max_steps { println!("  max-steps: {s}"); }
    println!("  evidence: {}", crate::page::truncate(&agent.evidence, 200));
    if let Some(ref p) = agent.permissions {
        // Render the neutral intent, not the raw JSON — what matters is what it
        // means, and that shape is harness-independent.
        match crate::agent::PermissionIntent::parse(Some(p)) {
            Ok(Some(pi)) if !pi.is_empty() => {
                println!("  permissions: deny=[{}] allow=[{}]", pi.deny.join(","), pi.allow.join(","));
            }
            _ => println!("  permissions: {}", crate::page::truncate(p, 120)),
        }
    }
    println!("\n{}", agent.body);
    if let Some(ref r) = agent.rubric {
        println!("\nrubric:\n{}", crate::agent::render_rubric_md(r));
    }
    None
}

async fn agent_history(args: &[String]) -> Option<anyhow::Error> {
    let f = match parse(args) {
        Ok(f) => f,
        Err(e) => return Some(anyhow!(e)),
    };
    if f.id == 0 {
        return Some(anyhow!("usage: agent history --id N"));
    }
    let conn = match open(&f.db).await {
        Ok(c) => c,
        Err(e) => return Some(anyhow::anyhow!(e.to_string())),
    };
    let a = match crate::agent::by_id(&conn, f.id).await {
        Ok(Some(a)) => a,
        Ok(None) => return Some(anyhow!("agent {} not found", f.id)),
        Err(e) => return Some(anyhow::anyhow!(e.to_string())),
    };
    println!("[{:>4}] {:<22} {:<10} v{}  (id={})", a.id, a.name, a.status, a.current_version, a.id);
    println!("  {}", a.title);
    let versions = match crate::agent::versions(&conn, a.id).await {
        Ok(v) => v,
        Err(e) => return Some(anyhow::anyhow!(e.to_string())),
    };
    println!("  version log ({}):", versions.len());
    for v in versions {
        println!("    v{:>2} log={} status={} ({})", v.version, v.log_id, v.status, v.created_at);
    }
    let chain = match crate::agent::superseded_chain(&conn, a.id).await {
        Ok(c) => c,
        Err(e) => return Some(anyhow::anyhow!(e.to_string())),
    };
    if chain.len() > 1 {
        println!("  superseded chain:");
        for c in chain {
            println!("    [{:>4}] {:<22} status={}", c.id, c.name, c.status);
        }
    }
    None
}

async fn agent_update(args: &[String]) -> Option<anyhow::Error> {
    let f = match parse(args) {
        Ok(f) => f,
        Err(e) => return Some(anyhow!(e)),
    };
    if f.id == 0 {
        return Some(anyhow!("usage: agent update --id N [--title t] [--body b] [--rubric JSON] [--evidence JSON] ..."));
    }
    let conn = match open(&f.db).await {
        Ok(c) => c,
        Err(e) => return Some(anyhow::anyhow!(e.to_string())),
    };
    // Unsupplied fields inherit the previous version (see agent::update).
    match crate::agent::update(
        &conn, f.id, &f.title, &f.body, &f.kind, &f.rubric, &f.evidence,
        &f.model_hint, &f.mode, &f.permissions, f.max_steps,
    )
    .await
    {
        Ok(v) => {
            println!("agent {} updated to v{}", f.id, v);
            None
        }
        Err(e) => Some(anyhow::anyhow!(e.to_string())),
    }
}

async fn agent_supersede(args: &[String]) -> Option<anyhow::Error> {
    let f = match parse(args) {
        Ok(f) => f,
        Err(e) => return Some(anyhow!(e)),
    };
    if f.id == 0 || f.superseded_by == 0 {
        return Some(anyhow!("usage: agent supersede --id N --superseded-by M [--status verified]"));
    }
    let status = if f.status.is_empty() { "superseded".to_string() } else { f.status.clone() };
    let conn = match open(&f.db).await {
        Ok(c) => c,
        Err(e) => return Some(anyhow::anyhow!(e.to_string())),
    };
    match crate::agent::supersede(&conn, f.id, f.superseded_by, &status).await {
        Ok(()) => {
            println!("agent {} marked {status} (superseded_by={})", f.id, f.superseded_by);
            None
        }
        Err(e) => Some(anyhow::anyhow!(e.to_string())),
    }
}

/// Render a stored agent into a harness's native artifact.
///
/// The db stays the source of truth: this writes a DERIVED file and prints where
/// the harness would look for it. It never installs the file — dropping a file
/// into ~/.claude/agents/ is a side effect the caller asked for by name.
async fn agent_render(args: &[String]) -> Option<anyhow::Error> {
    let f = match parse(args) {
        Ok(f) => f,
        Err(e) => return Some(anyhow!(e)),
    };
    let name = f.name.trim();
    if name.is_empty() && f.id == 0 {
        return Some(anyhow!(
            "usage: agent render --name <name> | --id N [--format generic|opencode|claude|codex|hermes] [--out path]"
        ));
    }
    let format = match crate::render::Format::parse(&f.format) {
        Ok(fm) => fm,
        Err(e) => return Some(e),
    };
    let conn = match open(&f.db).await {
        Ok(c) => c,
        Err(e) => return Some(anyhow::anyhow!(e.to_string())),
    };
    let agent = if f.id != 0 {
        match crate::agent::by_id(&conn, f.id).await {
            Ok(Some(a)) => a,
            Ok(None) => return Some(anyhow!("agent {} not found", f.id)),
            Err(e) => return Some(anyhow::anyhow!(e.to_string())),
        }
    } else {
        match crate::agent::by_name(&conn, name).await {
            Ok(Some(a)) => a,
            Ok(None) => return Some(anyhow!("agent {name:?} not found")),
            Err(e) => return Some(anyhow::anyhow!(e.to_string())),
        }
    };
    let text = match crate::render::render(&agent, format) {
        Ok(t) => t,
        Err(e) => return Some(anyhow::anyhow!(e.to_string())),
    };
    let out = if !f.out.is_empty() {
        PathBuf::from(&f.out)
    } else {
        crate::render::render_file(&agent, format)
    };
    // The harness's directory may not exist yet (a fresh machine has no
    // ~/.config/opencode/agents). Creating it is the difference between the
    // render being usable and the file failing to write with a bare ENOENT.
    if let Some(parent) = out.parent() {
        if !parent.as_os_str().is_empty() {
            if let Err(e) = std::fs::create_dir_all(parent) {
                return Some(anyhow!("failed to create {}: {e}", parent.display()));
            }
        }
    }
    if let Err(e) = std::fs::write(&out, &text) {
        return Some(anyhow!("failed to write {}: {e}", out.display()));
    }
    // The harness's own location, printed for --out too: an explicit output path
    // does not change where the harness reads from, and guessing wrong here is
    // how a rendered agent silently never gets picked up.
    let dest = format.dest(&agent, agent.project.is_some());
    println!("wrote {} ({} v{})", out.display(), agent.name, agent.current_version);
    println!("harness reads: {dest}");
    None
}