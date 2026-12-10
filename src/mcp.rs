// MCP server over stdio — the skill catalog as a model-context-efficient
// resource. JSON-RPC 2.0, newline-delimited, the MCP stdio transport:
// requests in on stdin, responses out on stdout, logs on stderr.
//
// Why MCP: it is the one skill-exposure protocol every major harness speaks
// (Claude Code, OpenCode, Codex, Cursor, Zed …), so one server serves all of
// them without a per-harness adapter. The catalog stays out of the prompt:
// the agent lists skills cheaply and loads a full skill on demand.
//
// Surface:
//   tools/list     — skill_list, skill_show, skill_search,
//                    agent_list, agent_show, agent_search
//   tools/call     — execute one
//   resources/list — matcha://skills/<name> and matcha://agents/<name>
//   resources/read — the rendered artifact for one
//
// Skills and agents share one discipline: the catalog is cheap and the body is
// loaded on demand. `agent_list` deliberately omits bodies — an agent's body is
// a full pre-prompt, and listing fifty of them would cost more context than the
// whole rest of the server.
//
// Run: `matcha mcp` (register it as an MCP server in your harness).

use anyhow::{anyhow, Result};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use crate::{agent, skill};

/// Server identity reported in `initialize`.
const NAME: &str = "matcha";

/// The MCP protocol version this server implements.
const PROTOCOL_VERSION: &str = "2024-11-05";

/// Upper bound on one stdin line. JSON-RPC messages over stdio are small
/// (a tool call with arguments); a client sending a megabyte-scale "line" is
/// either a bug or an attack, and buffering it unbounded is a memory-exhaustion
/// vector. 1 MiB is far above any legitimate message and still bounded.
const MAX_LINE_BYTES: usize = 1024 * 1024;

pub async fn run(_args: &[String]) -> Result<()> {
    let conn = crate::db::open_central(&crate::db::central_path()).await?;
    let stdin = BufReader::new(tokio::io::stdin());
    let mut lines = stdin.lines();
    let mut stdout = tokio::io::stdout();

    while let Some(line) = lines.next_line().await? {
        if line.len() > MAX_LINE_BYTES {
            // Refuse the oversized line with a protocol error rather than
            // buffering it: the client gets a definitive answer, and the
            // server's memory stays bounded.
            eprintln!("mcp: stdin line exceeds {MAX_LINE_BYTES} bytes");
            let resp = json!({
                "jsonrpc": "2.0", "id": null,
                "error": {"code": -32600, "message": format!("line exceeds {MAX_LINE_BYTES} bytes")}
            });
            stdout.write_all(resp.to_string().as_bytes()).await?;
            stdout.write_all(b"\n").await?;
            stdout.flush().await?;
            continue;
        }
        let line = line.trim().to_string();
        if line.is_empty() {
            continue;
        }
        let msg: Value = match serde_json::from_str(&line) {
            Ok(v) => v,
            Err(e) => {
                // A parse error is a PROTOCOL error (-32700) and must get a
                // response: a client that sent a request with an id waits for a
                // reply, and silently continuing leaves it hanging. The id is
                // null when it cannot be determined from unparseable input.
                eprintln!("mcp: bad JSON: {e}");
                let resp = json!({
                    "jsonrpc": "2.0", "id": null,
                    "error": {"code": -32700, "message": format!("parse error: {e}")}
                });
                stdout.write_all(resp.to_string().as_bytes()).await?;
                stdout.write_all(b"\n").await?;
                stdout.flush().await?;
                continue;
            }
        };
        // Notifications (no id) get no response.
        let is_req = msg.get("id").is_some();
        let method = msg.get("method").and_then(|m| m.as_str()).unwrap_or("").to_string();
        let params = msg.get("params").cloned().unwrap_or(json!({}));

        let id = msg.get("id").cloned().unwrap_or(Value::Null);
        // tools/call is special: a tool that RAN but failed (bad arguments,
        // not-found, embedding unavailable) is a tool-level error and must be
        // reported as a result with isError:true, not a protocol error — the
        // client must be able to tell "the model passed bad arguments" from
        // "the server is broken". Everything else is a protocol error with a
        // spec-correct code.
        let resp = if method == "tools/call" && is_req {
            let name = params.get("name").and_then(|n| n.as_str()).unwrap_or("");
            let args = params.get("arguments").cloned().unwrap_or(json!({}));
            match call_tool(&conn, name, &args).await {
                Ok(text) => json!({"jsonrpc": "2.0", "id": id, "result": {"content": [{"type": "text", "text": text}]}}),
                Err(e) => json!({
                    "jsonrpc": "2.0", "id": id,
                    "result": {"content": [{"type": "text", "text": e.to_string()}], "isError": true}
                }),
            }
        } else {
            match handle(&conn, &method, &params).await {
                Ok(v) => json!({"jsonrpc": "2.0", "id": id, "result": v}),
                Err(e) => {
                    // Spec-correct codes: -32601 method not found, -32602
                    // invalid params (bad/missing arguments), -32603 internal.
                    let msg = e.to_string();
                    let code = if msg.starts_with("method not found") {
                        -32601
                    } else if msg.contains("requires") || msg.contains("not found") {
                        -32602
                    } else {
                        -32603
                    };
                    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": msg}})
                }
            }
        };
        if !is_req {
            continue;
        }
        stdout.write_all(resp.to_string().as_bytes()).await?;
        stdout.write_all(b"\n").await?;
        stdout.flush().await?;
    }
    Ok(())
}

/// Dispatch one JSON-RPC method.
async fn handle(conn: &turso::Connection, method: &str, params: &Value) -> Result<Value> {
    match method {
        "initialize" => Ok(json!({
            "protocolVersion": PROTOCOL_VERSION,
            "capabilities": {"tools": {}, "resources": {}},
            "serverInfo": {"name": NAME, "version": env!("CARGO_PKG_VERSION")},
        })),
        "tools/list" => Ok(json!({"tools": tool_specs()})),
        "tools/call" => {
            let name = params.get("name").and_then(|n| n.as_str()).unwrap_or("");
            let args = params.get("arguments").cloned().unwrap_or(json!({}));
            let text = call_tool(conn, name, &args).await?;
            Ok(json!({"content": [{"type": "text", "text": text}]}))
        }
        "resources/list" => {
            let res = resources(conn).await?;
            Ok(json!({"resources": res}))
        }
        "resources/read" => {
            let uri = params.get("uri").and_then(|u| u.as_str()).unwrap_or("");
            let text = read_resource(conn, uri).await?;
            Ok(json!({"contents": [{"uri": uri, "mimeType": "text/markdown", "text": text}]}))
        }
        "ping" => Ok(json!({})),
        "shutdown" | "exit" => Ok(Value::Null),
        other => Err(anyhow!("method not found: {other}")),
    }
}

/// The tool surface: catalog listing, one-skill load, semantic search.
fn tool_specs() -> Value {
    json!([
        {
            "name": "skill_list",
            "description": "List the matcha skill catalog (name, title, version, status). Cheap: no bodies. Load a full skill with skill_show.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "status": {"type": "string", "description": "Filter by status (active|superseded|verified). Default: active."},
                    "k": {"type": "integer", "description": "Max skills (default 50)."}
                }
            }
        },
        {
            "name": "skill_show",
            "description": "Load one skill's full rendered SKILL.md (body + evidence + version log).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "name": {"type": "string", "description": "Skill name (from skill_list)."}
                },
                "required": ["name"]
            }
        },
        {
            "name": "skill_search",
            "description": "Semantic search over the skill catalog. Returns matching skills ranked by distance.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": {"type": "string"},
                    "k": {"type": "integer", "description": "Max results (default 5)."},
                    "max_d": {"type": "number", "description": "Max cosine distance (default 1.2)."}
                },
                "required": ["query"]
            }
        },
        {
            "name": "agent_list",
            "description": "List matcha agent personas (name, kind, mode, version, status, scope). Cheap: no bodies. Load one with agent_show.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "status": {"type": "string", "description": "Filter by status (active|superseded|verified). Default: active."},
                    "kind": {"type": "string", "description": "Filter by kind (persona|evaluator)."},
                    "global_only": {"type": "boolean", "description": "Only central agents (project IS NULL). Default: false."},
                    "k": {"type": "integer", "description": "Max agents (default 50)."}
                }
            }
        },
        {
            "name": "agent_show",
            "description": "Load one agent persona in full: body, rubric, permission intent, model hint and version log.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "name": {"type": "string", "description": "Agent name (from agent_list)."},
                    "format": {"type": "string", "description": "Render target: generic|opencode|claude|codex|hermes. Default: generic."}
                },
                "required": ["name"]
            }
        },
        {
            "name": "agent_search",
            "description": "Semantic search over agent personas. Returns matching agents ranked by distance.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": {"type": "string"},
                    "k": {"type": "integer", "description": "Max results (default 5)."},
                    "max_d": {"type": "number", "description": "Max cosine distance (default 1.2)."}
                },
                "required": ["query"]
            }
        }
    ])
}


/// Clamp a caller-supplied `k` to a sane positive range. A negative or zero k
/// would otherwise wrap (as usize) or become a negative LIMIT — which SQLite
/// treats as UNLIMITED, returning the whole table. A fractional k (as_i64 is
/// None) falls back to the default rather than silently discarding intent.
fn clamp_k(v: Option<&Value>, default: i64) -> i64 {
    match v.and_then(|n| n.as_i64()) {
        Some(k) if k > 0 => k.min(1000),
        _ => default,
    }
}

async fn call_tool(conn: &turso::Connection, name: &str, args: &Value) -> Result<String> {
    match name {
        "skill_list" => {
            let status = args.get("status").and_then(|s| s.as_str()).unwrap_or("active");
            let k = clamp_k(args.get("k"), 50);
            let skills = skill::list(conn, Some(status), k as usize).await?;
            if skills.is_empty() {
                return Ok(format!("(no {status} skills)"));
            }
            let mut out = String::new();
            for s in &skills {
                out.push_str(&format!(
                    "- {} — {} (v{}, {})\n",
                    s.name, s.title, s.current_version, s.status
                ));
            }
            Ok(out.trim_end().to_string())
        }
        "skill_show" => {
            let name = args.get("name").and_then(|n| n.as_str()).unwrap_or("");
            if name.is_empty() {
                return Err(anyhow!("skill_show requires a name"));
            }
            let s = skill::history_by_name(conn, name).await?
                .ok_or_else(|| anyhow!("skill {name:?} not found"))?;
            let versions = skill::versions(conn, s.id).await?;
            Ok(skill::render_skill_md(&s, &versions))
        }
        "skill_search" => {
            let query = args.get("query").and_then(|q| q.as_str()).unwrap_or("");
            if query.is_empty() {
                return Err(anyhow!("skill_search requires a query"));
            }
            let k = clamp_k(args.get("k"), 5);
            let max_d = args.get("max_d").and_then(|d| d.as_f64()).unwrap_or(1.2);
            let hits = skill_search(conn, query, k, max_d).await?;
            if hits.is_empty() {
                return Ok("(no matching skills)".to_string());
            }
            let mut out = String::new();
            for (s, d) in hits {
                out.push_str(&format!(
                    "- {} (d={d:.3}) — {} [{}]\n",
                    s.name, s.title, s.status
                ));
            }
            Ok(out.trim_end().to_string())
        }
        "agent_list" => {
            let status = args.get("status").and_then(|s| s.as_str()).unwrap_or("active");
            let kind = args.get("kind").and_then(|s| s.as_str()).filter(|s| !s.is_empty());
            let global_only = args.get("global_only").and_then(|b| b.as_bool()).unwrap_or(false);
            let k = clamp_k(args.get("k"), 50);
            let agents = agent::list(conn, Some(status), kind, None, global_only, k as usize).await?;
            if agents.is_empty() {
                return Ok(format!("(no {status} agents)"));
            }
            let mut out = String::new();
            for a in &agents {
                // Scope is the whole point of the `project` column: a central
                // reviewer and a repo-local auditor look identical otherwise.
                let scope = a.project.as_deref().unwrap_or("global");
                out.push_str(&format!(
                    "- {} — {} [{} {} v{} scope={}]\n",
                    a.name, a.title, a.kind, a.mode, a.current_version, scope
                ));
            }
            Ok(out.trim_end().to_string())
        }
        "agent_show" => {
            let name = args.get("name").and_then(|n| n.as_str()).unwrap_or("");
            if name.is_empty() {
                return Err(anyhow!("agent_show requires a name"));
            }
            let format = args
                .get("format")
                .and_then(|f| f.as_str())
                .unwrap_or("generic");
            let fm = crate::render::Format::parse(format)?;
            let a = agent::by_name(conn, name).await?
                .ok_or_else(|| anyhow!("agent {name:?} not found"))?;
            // Default to the portable rendering. The harness-native formats are
            // what `agent render` writes to disk; over MCP the caller wants the
            // persona, not a file, and `generic` is the one with no harness in it.
            crate::render::render(&a, fm)
        }
        "agent_search" => {
            let query = args.get("query").and_then(|q| q.as_str()).unwrap_or("");
            if query.is_empty() {
                return Err(anyhow!("agent_search requires a query"));
            }
            let k = clamp_k(args.get("k"), 5);
            let max_d = args.get("max_d").and_then(|d| d.as_f64()).unwrap_or(1.2);
            let hits = agent_search(conn, query, k, max_d).await?;
            if hits.is_empty() {
                return Ok("(no matching agents)".to_string());
            }
            let mut out = String::new();
            for (a, d) in hits {
                out.push_str(&format!(
                    "- {} (d={d:.3}) — {} [{}]\n",
                    a.name, a.title, a.status
                ));
            }
            Ok(out.trim_end().to_string())
        }
        other => Err(anyhow!("unknown tool {other:?}")),
    }
}

/// Semantic search over active skills (same embedding path as the CLI).
async fn skill_search(conn: &turso::Connection, query: &str, k: i64, max_d: f64) -> Result<Vec<(skill::Skill, f64)>> {
    let vec = crate::embed::embed_text(query)?;
    let sql = "SELECT id, name, title, body, evidence, status, current_version, superseded_by, created_at, updated_at, \
               vector_distance_cos(embedding, vector8(?1)) AS d \
               FROM skills WHERE embedding IS NOT NULL AND status != 'superseded' \
               AND vector_distance_cos(embedding, vector8(?1)) <= ?2 ORDER BY d ASC LIMIT ?3";
    let rows = crate::query::query(
        conn,
        sql,
        vec![
            turso::Value::Text(vec),
            turso::Value::Real(max_d),
            turso::Value::Integer(k),
        ],
        |row| {
            let id = crate::row::col_i64(row, 0)?;
            let name = crate::row::col_text(row, 1)?;
            let title = crate::row::col_text(row, 2)?;
            let body = crate::row::col_text(row, 3)?;
            let evidence = crate::row::col_text(row, 4)?;
            let status = crate::row::col_text(row, 5)?;
            let current_version = crate::row::col_i64(row, 6)?;
            let superseded_by = crate::row::col_opt_i64(row, 7)?;
            let created_at = crate::row::col_text(row, 8)?;
            let updated_at = crate::row::col_text(row, 9)?;
            let d = crate::row::col_opt_f64(row, 10)?;
            Ok((skill::Skill { id, name, title, body, evidence, status, current_version, superseded_by, created_at, updated_at }, d))
        },
    )
    .await?;
    Ok(rows)
}

/// One resource per active skill: matcha://skills/<name>.
async fn resources(conn: &turso::Connection) -> Result<Vec<Value>> {
    let mut out: Vec<Value> = skill::list(conn, Some("active"), 500)
        .await?
        .iter()
        .map(|s| {
            json!({
                "uri": format!("matcha://skills/{}", s.name),
                "name": s.name,
                "title": s.title,
                "description": format!("{} (v{})", s.title, s.current_version),
                "mimeType": "text/markdown",
            })
        })
        .collect();
    for a in agent::list(conn, Some("active"), None, None, false, 500).await? {
        let scope = a.project.as_deref().unwrap_or("global");
        out.push(json!({
            "uri": format!("matcha://agents/{}", a.name),
            "name": a.name,
            "title": a.title,
            // kind and scope are what a caller decides on before loading a body.
            "description": format!("{} ({} v{}, scope={})", a.title, a.kind, a.current_version, scope),
            "mimeType": "text/markdown",
        }));
    }
    Ok(out)
}

async fn read_resource(conn: &turso::Connection, uri: &str) -> Result<String> {
    if let Some(rest) = uri.strip_prefix("matcha://skills/") {
        let s = skill::history_by_name(conn, rest).await?
            .ok_or_else(|| anyhow!("skill {rest:?} not found"))?;
        let versions = skill::versions(conn, s.id).await?;
        return Ok(skill::render_skill_md(&s, &versions));
    }
    if let Some(rest) = uri.strip_prefix("matcha://agents/") {
        let a = agent::by_name(conn, rest).await?
            .ok_or_else(|| anyhow!("agent {rest:?} not found"))?;
        return crate::render::render(&a, crate::render::Format::Generic);
    }
    Err(anyhow!(
        "resource not found: {uri} (expected matcha://skills/<name> or matcha://agents/<name>)"
    ))
}

/// Semantic search over agent personas — same embedding path and distance
/// semantics as `skill_search`, so a caller can reason about both with one
/// mental model of `max_d`.
async fn agent_search(
    conn: &turso::Connection,
    query: &str,
    k: i64,
    max_d: f64,
) -> Result<Vec<(agent::Agent, f64)>> {
    agent::search(conn, query, k, max_d).await
}