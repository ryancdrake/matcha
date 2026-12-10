// Hindsight import — carry a Hindsight bank's memories and pages into
// matcha. Design rationale: docs/hindsight-import.md.
//
// Mapping (adjusted to the live API surface, v1.2.x):
//   observations (GET /memories/list)       → memories, category from tags
//   pages (GET /pages/tree + GET /pages/id) → entries (kind=reference)
//
// Vectors are NOT migrated: Hindsight's embedding models are incomparable
// with matcha's. Imported rows are embedded by whatever provider is active
// — the same write path the CLI uses — and recorded in the sidecar.
//
// Idempotence: every imported row records its source in metadata/source
// ({"source":"hindsight","bank":…,"ref_id":…}); a row whose ref_id is
// already present is skipped, so re-running the import is a no-op.

use anyhow::{anyhow, Result};
use turso::Connection;
use ureq::Agent;

use crate::config;

/// One observation pulled from Hindsight.
struct MemoryItem {
    id: String,
    text: String,
    fact_type: String,
    tags: Vec<String>,
}

pub async fn run(args: &[String]) -> Result<()> {
    let mut bank = String::new();
    let mut url = String::new();
    let mut token = String::new();
    let mut dry_run = false;
    let mut no_pages = false;
    let mut limit: usize = 0; // 0 = all
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--bank" => { bank = args.get(i + 1).cloned().unwrap_or_default(); i += 2; }
            "--url" => { url = args.get(i + 1).cloned().unwrap_or_default(); i += 2; }
            "--token" => { token = args.get(i + 1).cloned().unwrap_or_default(); i += 2; }
            "--dry-run" => { dry_run = true; i += 1; }
            "--no-pages" => { no_pages = true; i += 1; }
            "--limit" => {
                // A malformed limit must be an error, not "0 = all": the
                // difference between importing 50 rows and the whole bank is
                // too big to swallow a typo.
                let raw = args.get(i + 1).ok_or_else(|| anyhow!("--limit needs a number"))?;
                limit = raw
                    .parse::<usize>()
                    .map_err(|_| anyhow!("--limit needs a non-negative integer, got {raw:?}"))?;
                i += 2;
            }
            other => return Err(anyhow!("unknown flag {other:?}")),
        }
    }

    // Defaults: the local Hindsight server; bank from the plugin config.
    if url.is_empty() {
        url = std::env::var("HINDSIGHT_API_URL")
            .unwrap_or_else(|_| "http://127.0.0.1:8888".to_string());
    }
    if bank.is_empty() {
        bank = std::env::var("HINDSIGHT_BANK").unwrap_or_else(|_| {
            let p = config::home_dir().join(".hindsight").join("coding-agent.json");
            std::fs::read_to_string(&p)
                .ok()
                .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
                .and_then(|v| v.get("bankId").and_then(|b| b.as_str()).map(|s| s.to_string()))
                .unwrap_or_else(|| "default".to_string())
        });
    }
    if token.is_empty() {
        token = std::env::var("HINDSIGHT_API_TOKEN").unwrap_or_default();
    }

    let agent: Agent = Agent::new_with_defaults();
    let base = format!("{}/v1/default/banks/{}", url.trim_end_matches('/'), bank);
    println!("importing bank {bank:?} from {base}");

    // Open the destination store through the normal bound path: the binding
    // guard applies, and imported vectors are recorded in the sidecar.
    let conn = crate::db::open_central(&crate::db::central_path()).await?;
    let cfg = crate::embed::config()?;

    let imp = Importer {
        bank: bank.clone(),
        agent,
        base,
        token,
    };

    // 1. Observations → memories.
    let mut obs_imported = 0;
    let mut obs_skipped = 0;
    let mut page = 0usize;
    // Pagination guard: the loop ends on an empty page, but a server that
    // ignores `offset` and returns the same page forever would hang the
    // import. `total` (the count the API reports) caps the walk: once the
    // cumulative fetched count reaches it, the next page would be empty
    // anyway — stop before fetching it. A server that omits `total` falls
    // back to the empty-page termination.
    let mut total: Option<usize> = None;
    let mut fetched = 0usize;
    'outer: loop {
        let (items, page_total) = imp.fetch_memories(page)?;
        if items.is_empty() {
            break;
        }
        if page_total.is_some() {
            total = page_total;
        }
        fetched += items.len();
        for it in items {
            let text = it.text.trim().to_string();
            if text.is_empty() {
                continue;
            }
            if row_exists(&conn, "memories", &bank, &it.id).await? {
                obs_skipped += 1;
                continue;
            }
            if limit > 0 && obs_imported >= limit {
                break 'outer;
            }
            let category = map_category(&it.tags, &it.fact_type);
            if dry_run {
                println!("  [dry-run] memory: {}…", crate::page::truncate(&text, 60));
            } else {
                insert_memory(&conn, &imp.bank, &it.id, &text, &category, cfg).await?;
            }
            obs_imported += 1;
        }
        // Stop once the reported total is covered: the next page would be
        // empty, and a server that lies about offset would loop forever.
        if let Some(t) = total {
            if fetched >= t {
                break;
            }
        }
        page += 1;
    }
    println!("observations: {obs_imported} imported, {obs_skipped} already present");

    // 2. Pages → entries (kind=reference, tags page,migrated).
    if !no_pages {
        let mut pages_imported = 0;
        let mut pages_skipped = 0;
        let tree = imp.fetch_tree()?;
        for (id, name) in flatten_pages(&tree) {
            let body = match imp.fetch_page_body(&id) {
                Ok(b) => b,
                Err(e) => {
                    eprintln!("warning: page {name:?} fetch failed: {e}");
                    continue;
                }
            };
            let text = format!("# {name}\n\n{body}");
            if row_exists(&conn, "entries", &bank, &id).await? {
                pages_skipped += 1;
                continue;
            }
            if dry_run {
                println!("  [dry-run] page: {name}");
            } else {
                insert_page(&conn, &imp.bank, &id, &name, &text, cfg).await?;
            }
            pages_imported += 1;
        }
        println!("pages: {pages_imported} imported, {pages_skipped} already present");
    }

    if dry_run {
        println!("dry run — nothing written");
    } else {
        println!("done");
    }
    Ok(())
}

// ---- source client -----------------------------------------------------------

struct Importer {
    bank: String,
    agent: Agent,
    base: String,
    token: String,
}

impl Importer {
    fn get(&self, path: &str) -> Result<serde_json::Value> {
        let mut req = self.agent.get(&format!("{}{path}", self.base));
        if !self.token.is_empty() {
            req = req.header("Authorization", format!("Bearer {}", self.token));
        }
        let resp = req.call().map_err(|e| anyhow!("GET {path}: {e}"))?;
        let (_, mut body) = resp.into_parts();
        let v: serde_json::Value = body
            .read_json()
            .map_err(|e| anyhow!("GET {path}: bad JSON: {e}"))?;
        Ok(v)
    }

    /// One page of observations (Hindsight /memories/list: items/total/limit/offset).
    /// Returns the items and the reported total (None when the server omits it).
    fn fetch_memories(&self, page: usize) -> Result<(Vec<MemoryItem>, Option<usize>)> {
        let offset = page * 200;
        let v = self.get(&format!("/memories/list?limit=200&offset={offset}"))?;
        let total = v.get("total").and_then(|t| t.as_u64()).map(|t| t as usize);
        Ok((
            v.get("items")
                .and_then(|i| i.as_array())
                .cloned()
                .unwrap_or_default()
                .iter()
                .map(|m| MemoryItem {
                    id: m.get("id").and_then(|x| x.as_str()).unwrap_or_default().to_string(),
                    text: m.get("text").and_then(|x| x.as_str()).unwrap_or_default().to_string(),
                    fact_type: m.get("fact_type").and_then(|x| x.as_str()).unwrap_or("world").to_string(),
                    tags: m.get("tags")
                        .and_then(|x| x.as_array())
                        .cloned()
                        .unwrap_or_default()
                        .iter()
                        .filter_map(|t| t.as_str().map(|s| s.to_string()))
                        .collect(),
                })
                .collect(),
            total,
        ))
    }

    fn fetch_tree(&self) -> Result<serde_json::Value> {
        self.get("/pages/tree?detail=basic")
    }

    fn fetch_page_body(&self, id: &str) -> Result<String> {
        let v = self.get(&format!("/pages/{id}"))?;
        Ok(v.get("body").and_then(|b| b.as_str()).unwrap_or_default().to_string())
    }
}

// ---- destination writes ------------------------------------------------------

/// Has a row already been imported from this Hindsight object? The ref id is
/// recorded in memories.source / entries.metadata JSON.
///
/// Idempotence is keyed on (bank, ref_id), not ref_id alone: Hindsight ids
/// are only unique within a bank, and the import stores the bank on the row,
/// so a second bank's id that collides with the first's must NOT be treated
/// as "already imported". The stored marker is JSON, so `json_extract` reads
/// it directly instead of pattern-matching a string (which also avoids the
/// LIKE-wildcard injection a hand-built `%..%` pattern would allow — the
/// ref_id is interpolated into the pattern). Rows whose source/metadata is
/// not valid JSON (hand-edited, older format) are ignored, not errors.
async fn row_exists(conn: &Connection, table: &str, bank: &str, ref_id: &str) -> Result<bool> {
    let (col, table) = if table == "memories" {
        ("source", "memories")
    } else {
        ("metadata", "entries")
    };
    let sql = format!(
        "SELECT 1 FROM {table} WHERE json_valid({col}) \
         AND json_extract({col}, '$.bank') = ?1 \
         AND json_extract({col}, '$.ref_id') = ?2 LIMIT 1"
    );
    let rows = crate::query::query(
        conn,
        &sql,
        vec![
            turso::Value::Text(bank.to_string()),
            turso::Value::Text(ref_id.to_string()),
        ],
        |_row| Ok(()),
    )
    .await?;
    Ok(!rows.is_empty())
}

async fn insert_memory(
    conn: &Connection,
    bank: &str,
    ref_id: &str,
    text: &str,
    category: &str,
    cfg: &config::EmbedConfig,
) -> Result<()> {
    let source = serde_json::json!({
        "source": "hindsight",
        "bank": bank,
        "ref_id": ref_id,
    })
    .to_string();
    let embedding = crate::embed::embed_text(text).ok();
    let sql = if embedding.is_some() {
        "INSERT INTO memories (category, content, project, source, embedding) VALUES (?1, ?2, ?3, ?4, vector8(?5))"
    } else {
        "INSERT INTO memories (category, content, project, source, embedding) VALUES (?1, ?2, ?3, ?4, NULL)"
    };
    let mut params = vec![
        turso::Value::Text(category.to_string()),
        turso::Value::Text(text.to_string()),
        turso::Value::Text(bank.to_string()),
        turso::Value::Text(source),
    ];
    if let Some(ref e) = embedding {
        params.push(turso::Value::Text(e.clone()));
    }
    crate::query::execute(conn, sql, params).await?;
    let id = conn.last_insert_rowid();
    if let Some(ref e) = embedding {
        crate::sidecar::record(conn, "memories", id, cfg, e).await.ok();
    }
    Ok(())
}

async fn insert_page(
    conn: &Connection,
    bank: &str,
    ref_id: &str,
    name: &str,
    text: &str,
    cfg: &config::EmbedConfig,
) -> Result<()> {
    let metadata = serde_json::json!({
        "source": "hindsight",
        "bank": bank,
        "ref_id": ref_id,
    })
    .to_string();
    let embedding = crate::embed::embed_text(text).ok();
    let sql = if embedding.is_some() {
        "INSERT INTO entries (kind, title, content, tags, metadata, project, embedding) VALUES ('reference', ?1, ?2, 'page,migrated', ?3, ?4, vector8(?5))"
    } else {
        "INSERT INTO entries (kind, title, content, tags, metadata, project, embedding) VALUES ('reference', ?1, ?2, 'page,migrated', ?3, ?4, NULL)"
    };
    let mut params = vec![
        turso::Value::Text(name.to_string()),
        turso::Value::Text(text.to_string()),
        turso::Value::Text(metadata),
        turso::Value::Text(bank.to_string()),
    ];
    if let Some(ref e) = embedding {
        params.push(turso::Value::Text(e.clone()));
    }
    crate::query::execute(conn, sql, params).await?;
    let id = conn.last_insert_rowid();
    if let Some(ref e) = embedding {
        crate::sidecar::record(conn, "entries", id, cfg, e).await.ok();
    }
    Ok(())
}

// ---- helpers -----------------------------------------------------------------

/// Map a Hindsight observation to a matcha memories category. Hindsight tags
/// carry knowledge:* markers; fall back to fact_type.
fn map_category(tags: &[String], fact_type: &str) -> String {
    let joined = tags.join(",");
    if joined.contains("knowledge:decision") || joined.contains("decision") {
        return "insight".to_string();
    }
    if joined.contains("correction") {
        return "correction".to_string();
    }
    if joined.contains("knowledge:user") || joined.contains("user") {
        return "user".to_string();
    }
    match fact_type {
        "world" => "discovery".to_string(),
        _ => "insight".to_string(),
    }
}

/// Flatten the page tree to (id, name) pairs, depth-first.
fn flatten_pages(tree: &serde_json::Value) -> Vec<(String, String)> {
    let mut out = Vec::new();
    if let Some(roots) = tree.get("roots").and_then(|r| r.as_array()) {
        for node in roots {
            push_page(node, &mut out);
        }
    }
    out
}

fn push_page(node: &serde_json::Value, out: &mut Vec<(String, String)>) {
    let kind = node.get("kind").and_then(|k| k.as_str()).unwrap_or("");
    let id = node.get("id").and_then(|i| i.as_str()).unwrap_or("").to_string();
    let name = node.get("name").and_then(|n| n.as_str()).unwrap_or("").to_string();
    if kind == "page" && !id.is_empty() {
        out.push((id, name));
    }
    if let Some(children) = node.get("children").and_then(|c| c.as_array()) {
        for c in children {
            push_page(c, out);
        }
    }
}