// ---- finding ----


use anyhow::anyhow;
use crate::db;
use crate::embed;
use crate::finding;
use super::cwd;
use super::open;
use super::parse;
use super::parse_free;
use super::record_vec;


pub async fn finding_dispatch(args: &[String]) -> Option<anyhow::Error> {
    if args.is_empty() {
        return Some(anyhow!("usage: finding <add|list|history|recall|supersede|gc> [flags] [args]"));
    }
    let sub = args[0].as_str();
    let rest = &args[1..];
    match sub {
        "add" => finding_add(rest).await,
        "list" => finding_list(rest).await,
        "history" => finding_history(rest).await,
        "recall" => finding_recall(rest).await,
        "supersede" => finding_supersede(rest).await,
        "gc" => finding_gc(rest).await,
        other => Some(anyhow!("unknown finding subcommand {other:?} (add|list|history|recall|supersede|gc)")),
    }
}

async fn finding_add(args: &[String]) -> Option<anyhow::Error> {
    let f = match parse(args) {
        Ok(f) => f,
        Err(e) => return Some(anyhow!(e)),
    };
    let _content = f.positional.join(" ");
    if f.title.is_empty() || f.body.is_empty() || f.evidence.is_empty() {
        return Some(anyhow!("usage: finding add --title t --body b --evidence JSON [--status active] [--project p] [--db path] <content>"));
    }
    let status = if f.status.is_empty() { "active".to_string() } else { f.status.clone() };
    if !matches!(status.as_str(), "active" | "superseded" | "verified") {
        return Some(anyhow!("status must be active|superseded|verified, got {status:?}"));
    }
    let cwd = cwd();
    let project = if f.project.is_empty() { db::project_for(&cwd) } else { f.project.clone() };
    let conn = match open(&f.db).await {
        Ok(c) => c,
        Err(e) => return Some(anyhow::anyhow!(e.to_string())),
    };
    // Embed the same text backfill/re-embed will use (title: body) so the
    // stored vector and any later re-embedding agree.
    let embedding = embed::embed_text(&format!("{}: {}", f.title, f.body)).unwrap_or_default();
    let id = match finding::add(&conn, &project, &f.title, &f.body, &f.evidence, &status, if embedding.is_empty() { None } else { Some(&embedding) }).await {
        Ok(id) => id,
        Err(e) => return Some(anyhow::anyhow!(e.to_string())),
    };
    let _ = db::ensure_project(&conn, &project, &cwd.to_string_lossy()).await;
    record_vec(&conn, "findings", id, &embedding).await;
    println!("finding {id} stored");
    None
}

async fn finding_list(args: &[String]) -> Option<anyhow::Error> {
    let f = match parse(args) {
        Ok(f) => f,
        Err(e) => return Some(anyhow!(e)),
    };
    let conn = match open(&f.db).await {
        Ok(c) => c,
        Err(e) => return Some(anyhow::anyhow!(e.to_string())),
    };
    let status_opt = if f.status.is_empty() { None } else { Some(f.status.as_str()) };
    let project_opt = if f.project.is_empty() { None } else { Some(f.project.as_str()) };
    let findings = match finding::list(&conn, status_opt, project_opt, f.k).await {
        Ok(f) => f,
        Err(e) => return Some(anyhow::anyhow!(e.to_string())),
    };
    if findings.is_empty() {
        println!("(no findings)");
        return None;
    }
    for f in findings {
        let sb = if let Some(sb) = f.superseded_by { format!(" → {sb}") } else { "".to_string() };
        println!("[{}] ({}) {}{}", f.id, f.status, f.title, sb);
        println!("    {}  [{}]", f.body, f.evidence);
    }
    None
}

async fn finding_history(args: &[String]) -> Option<anyhow::Error> {
    let f = match parse(args) {
        Ok(f) => f,
        Err(e) => return Some(anyhow!(e)),
    };
    let id = f.id;
    if id == 0 {
        return Some(anyhow!("usage: finding history --id N"));
    }
    let conn = match open(&f.db).await {
        Ok(c) => c,
        Err(e) => return Some(anyhow::anyhow!(e.to_string())),
    };
    let chain = match finding::superseded_chain(&conn, id).await {
        Ok(c) => c,
        Err(e) => return Some(anyhow::anyhow!(e.to_string())),
    };
    if chain.is_empty() {
        return Some(anyhow!("no finding with id {id}"));
    }
    for f in &chain {
        let sb = if let Some(sb) = f.superseded_by { format!(" → {sb}") } else { "".to_string() };
        println!("[{}] ({}) {}{}", f.id, f.status, f.title, sb);
        println!("    {}", f.body);
        println!("    evidence: {}", f.evidence);
        println!("    created: {}  updated: {}", f.created_at, f.updated_at);
    }
    None
}

async fn finding_recall(args: &[String]) -> Option<anyhow::Error> {
let f = match parse_free(args) {
        Ok(f) => f,
        Err(e) => return Some(anyhow!(e)),
    };
    let query_text = f.positional.join(" ");
    if query_text.is_empty() {
        return Some(anyhow!("usage: finding recall --k 5 [--max-d 0.8] <query>"));
    }
    let conn = match open(&f.db).await {
        Ok(c) => c,
        Err(e) => return Some(anyhow::anyhow!(e.to_string())),
    };
    let project_opt = if f.project.is_empty() { None } else { Some(f.project.as_str()) };
    let findings = match finding::recall(&conn, &query_text, f.k as i64, f.max_d, project_opt).await {
        Ok(f) => f,
        Err(e) => return Some(anyhow::anyhow!(e.to_string())),
    };
    if findings.is_empty() {
        println!("(no results)");
        return None;
    }
    for f in findings {
        println!("[{}] ({}) {}", f.id, f.status, f.title);
        println!("    {}", f.body);
        println!("    evidence: {}", f.evidence);
    }
    None
}

async fn finding_supersede(args: &[String]) -> Option<anyhow::Error> {
    let f = match parse(args) {
        Ok(f) => f,
        Err(e) => return Some(anyhow!(e)),
    };
    if f.id == 0 || f.superseded_by == 0 {
        return Some(anyhow!("usage: finding supersede --id N --superseded-by M [--status superseded|verified]"));
    }
    let status = if f.status.is_empty() { "superseded".to_string() } else { f.status };
    if !matches!(status.as_str(), "superseded" | "verified") {
        return Some(anyhow!("status must be superseded|verified, got {status:?}"));
    }
    let conn = match open(&f.db).await {
        Ok(c) => c,
        Err(e) => return Some(anyhow::anyhow!(e.to_string())),
    };
    if let Err(e) = finding::supersede(&conn, f.id, f.superseded_by, &status).await {
        return Some(e);
    }
    println!("finding {} {status} → superseded by {}", f.id, f.superseded_by);
    None
}

async fn finding_gc(args: &[String]) -> Option<anyhow::Error> {
    let f = match parse(args) {
        Ok(f) => f,
        Err(e) => return Some(anyhow!(e)),
    };
    let conn = match open(&f.db).await {
        Ok(c) => c,
        Err(e) => return Some(anyhow::anyhow!(e.to_string())),
    };
    let findings = match finding::gc(&conn, f.k).await {
        Ok(f) => f,
        Err(e) => return Some(anyhow::anyhow!(e.to_string())),
    };
    if findings.is_empty() {
        println!("(no findings)");
        return None;
    }
    for f in findings {
        println!("[{}] ({}) {} — {}", f.id, f.status, f.title, f.evidence);
    }
    None
}

