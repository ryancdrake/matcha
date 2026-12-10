// turn-end stdin-JSON hook entry. NEVER blocks a turn: failure exits 0 silently.
//
// Contract: { hook_event_name, session_id, cwd, extra }.
// `extra` may carry { text, role } — the last turn's content, sent by harness
// adapters that can read the finished exchange (OpenCode plugin, Hermes
// provider). When present and above the signal floor, it is retained as a
// project entry (kind=message) with content-hash dedup. No LLM synthesis:
// mechanical capture only.

use std::io::Read;

use serde::Deserialize;

#[derive(Debug, Deserialize, Default)]
struct TurnPayload {
    #[serde(default)]
    hook_event_name: String,
    #[serde(default)]
    session_id: String,
    #[serde(default)]
    cwd: String,
    #[serde(default)]
    extra: serde_json::Value,
}

/// Minimum characters of retained text (below this, a turn is noise).
const MIN_RETAIN_CHARS: usize = 24;
/// Cap on retained text (the full transcript stays in the harness).
const MAX_RETAIN_CHARS: usize = 4000;

/// The shared hook contract: { hook_event_name, session_id, cwd, extra }.
/// Always exit 0; every failure path is silent.
pub async fn turn_end(_args: &[String]) -> Option<anyhow::Error> {
    let mut buf = String::new();
    if std::io::stdin().read_to_string(&mut buf).is_err() {
        return None;
    }
    let buf = buf.trim();
    if buf.is_empty() {
        return None;
    }
    let payload = serde_json::from_str::<TurnPayload>(buf).unwrap_or(TurnPayload {
        cwd: std::env::current_dir()
            .unwrap_or_else(|_| std::path::PathBuf::from("."))
            .to_string_lossy()
            .into_owned(),
        ..Default::default()
    });
    let cwd = std::path::PathBuf::from(&payload.cwd);
    capture_best_effort(&payload, &cwd).await;
    None
}

async fn capture_best_effort(payload: &TurnPayload, cwd: &std::path::Path) {
    // Harness-agnostic: read the payload, not the harness.
    let project = crate::db::project_for(cwd);
    if project.is_empty() {
        return;
    }
    let path = crate::config::central_path();
    if !path.exists() {
        return; // not initialized: silent
    }
    // open_unbound carries the open-time lock retry — a foreground command may
    // hold the db lock at the moment a turn ends.
    let conn = match crate::db::open_unbound(&path).await {
        Ok(c) => c,
        Err(_) => return,
    };
    let _ = crate::db::ensure_project(&conn, &project, &payload.cwd).await;
    retain_turn(&conn, payload, &project).await;
    // Reconcile the code index against the git changed-set (the safety net the
    // per-edit hook misses: renames, moves, external edits). Hash-gated per
    // file, so an unchanged turn costs one `git status` and a handful of hash
    // checks. Silent on failure — retention must never be blocked by indexing.
    reconcile_index(std::path::Path::new(&payload.cwd), &project).await;
}

/// Reindex the git changed-set for the turn's cwd. Best-effort: a non-repo,
/// a missing git, or a db error all return silently.
async fn reconcile_index(cwd: &std::path::Path, project: &str) {
    let root = crate::db::project_root(cwd);
    let path = crate::config::central_path();
    let conn = match crate::db::open_unbound(&path).await {
        Ok(c) => c,
        Err(_) => return,
    };
    if root.join(".git").exists() {
        // Git present: the exact changed-set (one `git status` call).
        let changed = match crate::commands::git_changed_files_for(&root) {
            Ok(c) => c,
            Err(_) => return,
        };
        if changed.is_empty() {
            return;
        }
        for rel in &changed {
            // Join with the root: the changed-set is root-relative, and index()'s
            // --file mode canonicalizes relative paths against the process cwd.
            let full = root.join(rel);
            let _ = crate::index::index(&conn, &root, project, &full.to_string_lossy()).await;
        }
        let _ = crate::index::embed_pending(&conn, project).await;
        return;
    }
    // No git: the mtime-gated walk (stat-only, reindex newer files, drop
    // deletions). This is the slow path for non-git projects — it keeps the
    // index fresh without a git changed-set to consult.
    let _ = crate::index::reconcile_mtime(&conn, &root, project).await;
    let _ = crate::index::embed_pending(&conn, project).await;
}

/// Mechanical turn retention: store the finished exchange as a project entry
/// when the payload carries text above the signal floor. Dedup by content hash
/// (the same turn twice is stored once). Never fails the hook.
async fn retain_turn(conn: &turso::Connection, payload: &TurnPayload, project: &str) {
    let text = payload
        .extra
        .get("text")
        .and_then(|t| t.as_str())
        .unwrap_or("")
        .trim();
    if text.len() < MIN_RETAIN_CHARS {
        return;
    }
    let text: String = text.chars().take(MAX_RETAIN_CHARS).collect();
    // Dedup: content hash prefix (same sha256-16 as the index hash gate).
    let hash = match crate::chunk::hash_content(text.as_bytes()) {
        Ok(h) => h,
        Err(_) => return,
    };
    let existing = crate::query::query(
        conn,
        "SELECT id FROM entries WHERE metadata LIKE ?1 LIMIT 1",
        vec![turso::Value::Text(format!("%\"turn_hash\":\"{hash}\"%"))],
        |row| crate::row::col_i64(row, 0),
    )
    .await
    .unwrap_or_default();
    if !existing.is_empty() {
        return; // already retained
    }
    let role = payload
        .extra
        .get("role")
        .and_then(|r| r.as_str())
        .unwrap_or("turn");
    let title = first_line(&text);
    let metadata = serde_json::json!({
        "turn_hash": hash,
        "session_id": payload.session_id,
        "role": role,
        "event": payload.hook_event_name,
    })
    .to_string();
    let embedding = crate::embed::embed_text(&text).ok();
    let sql = if embedding.is_some() {
        "INSERT INTO entries (kind, title, content, tags, metadata, project, session_id, agent, embedding) VALUES ('message', ?1, ?2, 'auto', ?3, ?4, ?5, '', vector8(?6))"
    } else {
        "INSERT INTO entries (kind, title, content, tags, metadata, project, session_id, agent, embedding) VALUES ('message', ?1, ?2, 'auto', ?3, ?4, ?5, '', NULL)"
    };
    let mut params = vec![
        turso::Value::Text(title),
        turso::Value::Text(text),
        turso::Value::Text(metadata),
        turso::Value::Text(project.to_string()),
        turso::Value::Text(payload.session_id.clone()),
    ];
    if let Some(ref e) = embedding {
        params.push(turso::Value::Text(e.clone()));
    }
    if crate::query::execute(conn, sql, params).await.is_ok() {
        let id = conn.last_insert_rowid();
        if let Some(ref e) = embedding {
            crate::sidecar::record_best_effort(conn, "entries", id, e).await;
        }
    }
}

/// First non-empty line, capped at 80 chars — the entry title.
fn first_line(text: &str) -> String {
    text.lines()
        .map(|l| l.trim())
        .find(|l| !l.is_empty())
        .unwrap_or("turn")
        .chars()
        .take(80)
        .collect()
}
