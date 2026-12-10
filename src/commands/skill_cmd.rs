// ---- skill ----


use anyhow::anyhow;
use crate::db;
use crate::embed;
use super::cwd;
use super::open;
use super::parse;
use super::parse_free;
use super::record_vec;


pub async fn skill_dispatch(args: &[String]) -> Option<anyhow::Error> {
    if args.is_empty() {
        return Some(anyhow!("usage: skill <add|list|history|update|supersede|render> [flags] [args]"));
    }
    let sub = args[0].as_str();
    let rest = &args[1..];
    match sub {
        "add" => skill_add(rest).await,
        "list" => skill_list(rest).await,
        "history" => skill_history(rest).await,
        "update" => skill_update(rest).await,
        "supersede" => skill_supersede(rest).await,
        "render" => skill_render(rest).await,
        other => Some(anyhow!("unknown skill subcommand {other:?} (add|list|history|update|supersede|render)")),
    }
}

async fn skill_add(args: &[String]) -> Option<anyhow::Error> {
let f = match parse_free(args) {
        Ok(f) => f,
        Err(e) => return Some(anyhow!(e)),
    };
    let name = f.name.trim().to_string();
    if name.is_empty() {
        return Some(anyhow!("usage: skill add --name <name> --title t --body b --evidence JSON [--status active] <content>"));
    }
    if f.title.is_empty() || f.body.is_empty() || f.evidence.is_empty() {
        return Some(anyhow!("usage: skill add --name <name> --title t --body b --evidence JSON [--status active] <content>"));
    }
    let status = if f.status.is_empty() { "active".to_string() } else { f.status.clone() };
    if !matches!(status.as_str(), "active" | "superseded" | "verified") {
        return Some(anyhow!("status must be active|superseded|verified, got {:?}", status));
    }
    let cwd = cwd();
    // --project only records ownership (skills are global; the project tag
    // lets a capsule pick up the skills a project owns).
    let project = if f.project.is_empty() {
        db::project_for(&cwd)
    } else {
        f.project.clone()
    };
    let conn = match open(&f.db).await {
        Ok(c) => c,
        Err(e) => return Some(anyhow::anyhow!(e.to_string())),
    };
    let content = f.positional.join(" ");
    // Embed title: body — the same text skill update and re-embed use.
    let embedding = embed::embed_text(&format!("{}: {}", f.title, f.body)).unwrap_or_default();
    let _ = content;
    let id = match crate::skill::add(&conn, &name, &f.title, &f.body, &f.evidence, &status,
        if embedding.is_empty() { None } else { Some(&embedding) }).await {
        Ok(id) => id,
        Err(e) => return Some(anyhow::anyhow!(e.to_string())),
    };
    let _ = db::ensure_project(&conn, &project, &cwd.to_string_lossy()).await;
    record_vec(&conn, "skills", id, &embedding).await;
    println!("skill {id} stored (name={name})");
    None
}

async fn skill_list(args: &[String]) -> Option<anyhow::Error> {
    let f = match parse(args) {
        Ok(f) => f,
        Err(e) => return Some(anyhow!(e)),
    };
    let conn = match open(&f.db).await {
        Ok(c) => c,
        Err(e) => return Some(anyhow::anyhow!(e.to_string())),
    };
    let status_opt = if f.status.is_empty() { None } else { Some(f.status.as_str()) };
    let skills = match crate::skill::list(&conn, status_opt, f.k).await {
        Ok(s) => s,
        Err(e) => return Some(anyhow::anyhow!(e.to_string())),
    };
    if skills.is_empty() {
        println!("no skills");
        return None;
    }
    for s in skills {
        println!("[{:>4}] {:<24} {:<10} v{:>2}  {}", s.id, s.name, s.status, s.current_version, s.title);
    }
    None
}

async fn skill_history(args: &[String]) -> Option<anyhow::Error> {
    let f = match parse(args) {
        Ok(f) => f,
        Err(e) => return Some(anyhow!(e)),
    };
    if f.id == 0 {
        return Some(anyhow!("usage: skill history --id N"));
    }
    let conn = match open(&f.db).await {
        Ok(c) => c,
        Err(e) => return Some(anyhow::anyhow!(e.to_string())),
    };
    let s = match crate::skill::history(&conn, f.id).await {
        Ok(Some(s)) => s,
        Ok(None) => return Some(anyhow!("skill {id} not found", id = f.id)),
        Err(e) => return Some(anyhow::anyhow!(e.to_string())),
    };
    println!("[{:>4}] {:<24} {:<10} v{:>2}  (id={:>4})", s.id, s.name, s.status, s.current_version, s.id);
    println!("  {}", s.title);
    println!("  body: {}", crate::page::truncate(&s.body, 300));
    println!("  evidence: {}", crate::page::truncate(&s.evidence, 200));
    let versions = match crate::skill::versions(&conn, s.id).await {
        Ok(v) => v,
        Err(e) => return Some(anyhow::anyhow!(e.to_string())),
    };
    println!("  version log ({n}):", n = versions.len());
    for v in versions {
        println!("    v{:>2} log={} status={} ({})", v.version, v.log_id, v.status, v.created_at);
    }
    let chain = match crate::skill::superseded_chain(&conn, s.id).await {
        Ok(c) => c,
        Err(e) => return Some(anyhow::anyhow!(e.to_string())),
    };
    if chain.len() > 1 {
        println!("  superseded chain:");
        for c in chain {
            println!("    [{:>4}] {:<24} status={:<10}", c.id, c.name, c.status);
        }
    }
    None
}

async fn skill_update(args: &[String]) -> Option<anyhow::Error> {
    let f = match parse(args) {
        Ok(f) => f,
        Err(e) => return Some(anyhow!(e)),
    };
    if f.id == 0 {
        return Some(anyhow!("usage: skill update --id N --title t --body b --evidence JSON"));
    }
    if f.title.is_empty() || f.body.is_empty() || f.evidence.is_empty() {
        return Some(anyhow!("usage: skill update --id N --title t --body b --evidence JSON"));
    }
    let conn = match open(&f.db).await {
        Ok(c) => c,
        Err(e) => return Some(anyhow::anyhow!(e.to_string())),
    };
    match crate::skill::update(&conn, f.id, &f.title, &f.body, &f.evidence).await {
        Ok(new_version) => {
            println!("skill {id} updated to v{new_version}", id = f.id);
            None
        }
        Err(e) => Some(anyhow::anyhow!(e.to_string())),
    }
}

async fn skill_supersede(args: &[String]) -> Option<anyhow::Error> {
    let f = match parse(args) {
        Ok(f) => f,
        Err(e) => return Some(anyhow!(e)),
    };
    if f.id == 0 {
        return Some(anyhow!("usage: skill supersede --id N --superseded-by M [--status verified]"));
    }
    if f.superseded_by == 0 {
        return Some(anyhow!("usage: skill supersede --id N --superseded-by M [--status verified]"));
    }
    let status = if f.status.is_empty() { "superseded".to_string() } else { f.status.clone() };
    let conn = match open(&f.db).await {
        Ok(c) => c,
        Err(e) => return Some(anyhow::anyhow!(e.to_string())),
    };
    match crate::skill::supersede(&conn, f.id, f.superseded_by, &status).await {
        Ok(()) => {
            println!("skill {id} marked {status} (superseded_by={sup})", id = f.id, status = status, sup = f.superseded_by);
            None
        }
        Err(e) => Some(anyhow::anyhow!(e.to_string())),
    }
}

async fn skill_render(args: &[String]) -> Option<anyhow::Error> {
    let f = match parse(args) {
        Ok(f) => f,
        Err(e) => return Some(anyhow!(e)),
    };
    let name = f.name.trim().to_string();
    if name.is_empty() {
        return Some(anyhow!("usage: skill render --name <name> [--out path]"));
    }
    let conn = match open(&f.db).await {
        Ok(c) => c,
        Err(e) => return Some(anyhow::anyhow!(e.to_string())),
    };
    // find by name
    let skill = match crate::skill::history_by_name(&conn, &name).await {
        Ok(Some(s)) => s,
        Ok(None) => return Some(anyhow!("skill {name:?} not found")),
        Err(e) => return Some(anyhow::anyhow!(e.to_string())),
    };
    let versions = match crate::skill::versions(&conn, skill.id).await {
        Ok(v) => v,
        Err(e) => return Some(anyhow::anyhow!(e.to_string())),
    };
    let md = crate::skill::render_skill_md(&skill, &versions);
    let out = if !f.out.is_empty() {
        f.out.clone()
    } else {
        crate::skill::render_file(&skill)
    };
    // write the file
    if let Err(e) = std::fs::write(&out, md) {
        return Some(anyhow!("failed to write {out}: {e}"));
    }
    println!("wrote {out}");
    None
}

