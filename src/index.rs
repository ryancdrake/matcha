// Tree-sitter code index — per-project cache extracted from the working tree.
//
// Composition: pure types and text helpers in chunk.rs, grammar entries in
// ts_lang.rs, a db-free parse pipeline in ts_parse.rs, and this orchestration
// layer (walk, hash gate, embed pass, RRF merge).
//
// Chunks are semantic units (functions/types/classes/methods/macros/sections
// via tree-sitter, markdown sections via the walker) keyed by
// `path::kind::name` so identity survives edits. Line numbers are hints.
// indexed_files hashes make re-runs incremental; deleted files are dropped.
//
// Central db (~/.matcha/matcha.db), project column — no per-repo db.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::{anyhow, Result};
use turso::Connection;


use crate::chunk::{hash_content, Chunk};
use crate::embed;
use crate::query;
use crate::ts_lang::{is_code, langs, skip_dir};
use crate::ts_parse::{parse_markdown, parse_tree_sitter};

// ---- where ----

#[derive(Debug, Clone)]
pub struct WhereHit {
    pub path: String,
    pub kind: String,
    pub name: String,
    pub doc: String,
    pub line: usize,
    pub d: f64,
}

/// RRF-merge vector + name hits. project scoping defaults to cwd; `--project`
/// overrides. Exact name matches always pass.
pub async fn r#where(
    conn: &Connection,
    query_text: &str,
    k: usize,
    max_d: f64,
    project: Option<&str>,
) -> Result<Vec<(WhereHit, f64)>> {
    let vec = embed::embed_text(query_text).ok();

    let mut vec_hits: Vec<WhereHit> = Vec::new();
    if let Some(vec) = vec {
        let mut sql = "SELECT path, kind, name, COALESCE(doc,''), start_line, vector_distance_cos(embedding, vector8(?1)) AS d FROM chunks WHERE embedding IS NOT NULL AND vector_distance_cos(embedding, vector8(?1)) <= ?2".to_string();
        let mut params: Vec<turso::Value> = vec![turso::Value::Text(vec.clone()), turso::Value::Real(max_d)];
        if let Some(p) = project {
            sql.push_str(&format!(" AND project = ?{}", params.len() + 1));
            params.push(turso::Value::Text(p.to_string()));
        }
        sql.push_str(" ORDER BY d ASC LIMIT 20");
        let rows = query::query(conn, &sql, params, |row| {
            Ok(WhereHit {
                path: crate::row::col_text(row, 0)?,
                kind: crate::row::col_text(row, 1)?,
                name: crate::row::col_text(row, 2)?,
                doc: crate::row::col_text(row, 3)?,
                line: crate::row::col_i64(row, 4)? as usize,
                d: crate::row::col_opt_f64(row, 5)?,
            })
        })
        .await?;
        vec_hits.extend(rows);
    }

    // Name match: exact, always passes (no distance gate).
    let mut sql = "SELECT path, kind, name, COALESCE(doc,''), start_line, 0.0 AS d FROM chunks WHERE name LIKE ?1".to_string();
    let mut params: Vec<turso::Value> = vec![turso::Value::Text(format!("%{}%", query_text))];
    if let Some(p) = project {
        sql.push_str(" AND project = ?2");
        params.push(turso::Value::Text(p.to_string()));
    }
    sql.push_str(" ORDER BY length(name) ASC LIMIT 20");
    let name_hits = query::query(conn, &sql, params, |row| {
        Ok(WhereHit {
            path: crate::row::col_text(row, 0)?,
            kind: crate::row::col_text(row, 1)?,
            name: crate::row::col_text(row, 2)?,
            doc: crate::row::col_text(row, 3)?,
            line: crate::row::col_i64(row, 4)? as usize,
            d: crate::row::col_opt_f64(row, 5)?,
        })
    })
    .await?;

    // RRF merge: score = sum over lists of 1/(60+rank).
    let mut merged = vec![];
    fn bump(hs: &[WhereHit], weight: f64, merged: &mut Vec<(String, WhereHit, f64)>) {
        for (i, h) in hs.iter().enumerate() {
            let key = format!("{}::{}::{}", h.path, h.kind, h.name);
            if let Some(idx) = merged.iter().position(|m| m.0 == key) {
                merged[idx].2 += weight / (60.0 + i as f64 + 1.0);
            } else {
                merged.push((key, h.clone(), weight / (60.0 + i as f64 + 1.0)));
            }
        }
    }
    bump(&vec_hits, 1.0, &mut merged);
    bump(&name_hits, 1.0, &mut merged);

    let mut ranked: Vec<(WhereHit, f64)> = merged.iter().map(|(_, h, s)| (h.clone(), *s)).collect();
    ranked.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    Ok(ranked.into_iter().take(k).collect())
}

// ---- one file ----

/// Parse one file and replace its chunks (embedding left NULL). Returns false
/// when the content hash is unchanged (the hash gate skips unchanged files).
pub async fn index_file(conn: &Connection, root: &Path, rel: &str, project: &str) -> Result<bool> {
    let ext = Path::new(rel).extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase();
    let lang = langs().get(format!(".{ext}").as_str());
    let is_code = lang.is_some();
    if !is_code && ext != "md" {
        return Ok(false);
    }
    let content = std::fs::read_to_string(root.join(rel))
        .map_err(|e| anyhow!("read {rel}: {e}"))?;
    let content_bytes = content.as_bytes();
    let hash = hash_content(content_bytes)?;

    // Hash gate: unchanged → skip. A query failure here must NOT be swallowed:
    // falling back to "no stored hash" would index an unchanged file (and
    // re-stamp it), and a persistent failure would silently re-index the whole
    // tree on every run.
    let stored: Option<String> = {
        let rows = query::query(
            conn,
            "SELECT hash FROM indexed_files WHERE path = ?1",
            vec![turso::Value::Text(rel.to_string())],
            |row| crate::row::col_text(row, 0),
        )
        .await
        .map_err(|e| anyhow!("hash gate query for {rel}: {e}"))?;
        rows.into_iter().next()
    };
    if stored.as_deref() == Some(hash.as_str()) {
        return Ok(false);
    }

    let chunks: Vec<Chunk> = if is_code {
        let lang = lang.unwrap();
        let mut chunks = parse_tree_sitter(rel, content_bytes, lang)
            .map_err(|e| anyhow!("parse {rel}: {e}"))?;
        // dbt: .sql files that are really Jinja templates yield nothing under
        // the SQL grammar; extract {% macro %} definitions instead.
        if ext == "sql" && chunks.is_empty() && content.contains("{%") {
            if let Some(jinja_lang) = langs().get(".jinja") {
                chunks = parse_tree_sitter(rel, content_bytes, jinja_lang)
                    .map_err(|e| anyhow!("parse {rel} (jinja fallback): {e}"))?;
            }
        }
        chunks
    } else {
        parse_markdown(rel, content_bytes)?
    };

    // Replace this file's chunks for THIS project only. Without the project
    // filter, indexing project B's `src/main.rs` would delete project A's
    // same-named chunks first (path is shared across projects today).
    query::execute(
        conn,
        "DELETE FROM chunks WHERE path = ?1 AND project = ?2",
        vec![turso::Value::Text(rel.to_string()), turso::Value::Text(project.to_string())],
    )
    .await?;

    for c in &chunks {
        query::execute(
            conn,
            "INSERT INTO chunks (chunk_key, path, kind, name, signature, doc, start_line, end_line, project, embedding) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, NULL) ON CONFLICT(project, chunk_key) DO UPDATE SET signature=excluded.signature, doc=excluded.doc, start_line=excluded.start_line, end_line=excluded.end_line, embedding=NULL",
            vec![
                turso::Value::Text(c.key.clone()),
                turso::Value::Text(c.path.clone()),
                turso::Value::Text(c.kind.clone()),
                turso::Value::Text(c.name.clone()),
                turso::Value::Text(c.signature.clone()),
                turso::Value::Text(c.doc.clone()),
                turso::Value::Integer(c.start_line as i64),
                turso::Value::Integer(c.end_line as i64),
                turso::Value::Text(project.to_string()),
            ],
        )
        .await
        .map_err(|e| anyhow!("insert chunk {rel}::{k}::{n}: {e}", k=c.kind, n=c.name))?;
    }

    query::execute(
        conn,
        "INSERT INTO indexed_files (path, project, hash, indexed_at) VALUES (?1, ?2, ?3, datetime('now')) ON CONFLICT(project, path) DO UPDATE SET hash=excluded.hash, indexed_at=excluded.indexed_at",
        vec![
            turso::Value::Text(rel.to_string()),
            turso::Value::Text(project.to_string()),
            turso::Value::Text(hash.clone()),
        ],
    )
    .await?;

    Ok(true)
}

/// Pass 2: embed every NULL-embedding chunk for a project (or out-after-outage).
/// Returns (embedded, failed). A failure to LIST the rows is not a
/// per-row failure — it means the pass could not run at all — so it
/// propagates instead of being swallowed into "0 embedded".
pub async fn embed_pending(conn: &Connection, project: &str) -> Result<(usize, usize)> {
    embed_null_chunks(conn, project).await
}

/// Pass 2: embed every NULL-embedding chunk (or out-after-outage).
/// Returns (embedded, failed). A failure to LIST the rows is not a
/// per-row failure — it means the pass could not run at all — so it
/// propagates instead of being swallowed into "0 embedded".
async fn embed_null_chunks(conn: &Connection, project: &str) -> Result<(usize, usize)> {
    let rows = query::query(
        conn,
        "SELECT id, kind, name, COALESCE(signature,''), COALESCE(doc,'') FROM chunks WHERE embedding IS NULL AND project = ?1",
        vec![turso::Value::Text(project.to_string())],
        |row| {
            Ok((
                crate::row::col_i64(row, 0)?,
                crate::row::col_text(row, 1)?,
                crate::row::col_text(row, 2)?,
                crate::row::col_text(row, 3)?,
                crate::row::col_text(row, 4)?,
            ))
        },
    )
    .await
    .map_err(|e| anyhow!("list null-embedding chunks: {e}"))?;

    let mut done = 0;
    let mut failed = 0;
    for (id, kind, name, sig, doc) in rows {
        let input = crate::chunk::truncate(&format!("{} {} {} {}", kind, name, sig, doc), 1500);
        match embed::embed_text(&input) {
            Ok(vec) => {
                let ok = query::execute(
                    conn,
                    "UPDATE chunks SET embedding = vector8(?1) WHERE id = ?2",
                    vec![turso::Value::Text(vec.clone()), turso::Value::Integer(id)],
                )
                .await
                .is_ok();
                if ok {
                    done += 1;
                    // Sidecar provenance (best-effort).
                    crate::sidecar::record_best_effort(conn, "chunks", id, &vec).await;
                } else {
                    failed += 1;
                }
            }
            Err(_) => failed += 1,
        }
    }
    Ok((done, failed))
}

// ---- walk + reindex + gone-file removal + pass 2 ----

/// Index a project root. Returns (files, skipped, removed, embedded).
/// With `file` set, reindexes just that file (or drops its chunks if deleted).
pub async fn index(
    conn: &Connection,
    root: &Path,
    project: &str,
    file: &str,
) -> Result<(usize, usize, usize, usize)> {
    let abs_file: Option<PathBuf> = if file.is_empty() {
        None
    } else {
        // A deleted file can't be canonicalized, but its PARENT usually can —
        // and on macOS temp dirs are symlinks (/var -> /private/var), so a
        // raw path won't strip_prefix a canonical root. Canonicalize the
        // parent and re-join the name so the rel path matches what was stored.
        Some(match std::fs::canonicalize(file) {
            Ok(p) => p,
            Err(_) => {
                let p = Path::new(file);
                match p.parent().and_then(|d| std::fs::canonicalize(d).ok()) {
                    Some(dir) => dir.join(p.file_name().unwrap_or_default()),
                    None => p.to_path_buf(),
                }
            }
        })
    };

    if let Some(abs) = abs_file {
        // Canonicalize root first so strip_prefix can match.
        let canonical_root = std::fs::canonicalize(root)?;
        let abs = if abs.is_absolute() { abs } else { std::fs::canonicalize(&abs).unwrap_or_else(|_| PathBuf::from(&file)) };
        let rel = abs
            .strip_prefix(&canonical_root)
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|_| file.to_string());
        if !abs.exists() {
            // File deleted: drop its chunks + indexed_files entry — scoped to
            // this project, so another project's same-named file is untouched.
            query::execute(conn, "DELETE FROM chunks WHERE path = ?1 AND project = ?2", vec![turso::Value::Text(rel.clone()), turso::Value::Text(project.to_string())]).await?;
            query::execute(conn, "DELETE FROM indexed_files WHERE path = ?1 AND project = ?2", vec![turso::Value::Text(rel.clone()), turso::Value::Text(project.to_string())]).await?;
            let (embedded, _) = embed_null_chunks(conn, project).await?;
            return Ok((0, 0, 0, embedded));
        }
        let changed = index_file(conn, root, &rel, project).await?;
        let (embedded, _) = embed_null_chunks(conn, project).await?;
        return Ok((changed as usize, 0, 0, embedded));
    }

    // Walk the tree
    let mut files = 0;
    let mut skipped = 0;
    let mut seen: HashMap<String, bool> = HashMap::new();
    let mut stack: Vec<PathBuf> = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let children = std::fs::read_dir(&dir)?;
        for entry in children {
            let entry = entry?;
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                if skip_dir(&name) {
                    continue;
                }
                stack.push(path);
                continue;
            }
            let ext = Path::new(&path).extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase();
            let ext = format!(".{ext}");
            if !is_code(&ext) && ext != ".md" {
                continue;
            }
            let rel = path.strip_prefix(root).unwrap_or(&path).to_string_lossy().into_owned();
            seen.insert(rel.clone(), true);
            let changed = index_file(conn, root, &rel, project).await?;
            if changed {
                files += 1;
            } else {
                skipped += 1;
            }
        }
    }

    // Drop chunks for files deleted from the tree
    let indexed = query::query(
        conn,
        "SELECT path FROM indexed_files WHERE project = ?1",
        vec![turso::Value::Text(project.to_string())],
        |row| crate::row::col_text(row, 0),
    )
    .await?;
    let mut removed = 0;
    for p in indexed {
        if !seen.get(p.as_str()).unwrap_or(&false) {
            query::execute(conn, "DELETE FROM chunks WHERE path = ?1 AND project = ?2", vec![turso::Value::Text(p.clone()), turso::Value::Text(project.to_string())]).await?;
            query::execute(conn, "DELETE FROM indexed_files WHERE path = ?1 AND project = ?2", vec![turso::Value::Text(p.clone()), turso::Value::Text(project.to_string())]).await?;
            removed += 1;
        }
    }

    let (embedded, _) = embed_null_chunks(conn, project).await?;
    Ok((files, skipped, removed, embedded))
}

/// Reconcile the index against the filesystem WITHOUT git: walk the tree
/// stat-only (no content reads), reindex files whose mtime is newer than the
/// stored `indexed_at`, and drop indexed_files rows whose file vanished. This
/// is the no-git slow path — a full walk gated by mtime, so unchanged files
/// cost one stat each and only changed files are reparsed. Returns
/// (reindexed, removed).
pub async fn reconcile_mtime(
    conn: &Connection,
    root: &Path,
    project: &str,
) -> Result<(usize, usize)> {
    let mut reindexed = 0;
    let mut seen: HashMap<String, bool> = HashMap::new();
    let mut stack: Vec<PathBuf> = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let children = std::fs::read_dir(&dir)?;
        for entry in children {
            let entry = entry?;
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                if skip_dir(&name) {
                    continue;
                }
                stack.push(path);
                continue;
            }
            let ext = Path::new(&path).extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase();
            let ext = format!(".{ext}");
            if !is_code(&ext) && ext != ".md" {
                continue;
            }
            let rel = path.strip_prefix(root).unwrap_or(&path).to_string_lossy().into_owned();
            seen.insert(rel.clone(), true);
            // mtime gate: stat only. Skip files whose mtime is not newer than
            // the stored indexed_at (one stat, no read, no parse).
            if !mtime_newer_than_indexed(conn, &path, &rel, project).await? {
                continue;
            }
            let changed = index_file(conn, root, &rel, project).await?;
            if changed {
                reindexed += 1;
            }
        }
    }

    // Drop chunks for files deleted from the tree (same removal logic as the
    // full walk, scoped to this project).
    let indexed = query::query(
        conn,
        "SELECT path FROM indexed_files WHERE project = ?1",
        vec![turso::Value::Text(project.to_string())],
        |row| crate::row::col_text(row, 0),
    )
    .await?;
    let mut removed = 0;
    for p in indexed {
        if !seen.get(p.as_str()).unwrap_or(&false) {
            query::execute(conn, "DELETE FROM chunks WHERE path = ?1 AND project = ?2", vec![turso::Value::Text(p.clone()), turso::Value::Text(project.to_string())]).await?;
            query::execute(conn, "DELETE FROM indexed_files WHERE path = ?1 AND project = ?2", vec![turso::Value::Text(p.clone()), turso::Value::Text(project.to_string())]).await?;
            removed += 1;
        }
    }

    Ok((reindexed, removed))
}

/// Whether a file's mtime is newer than its stored `indexed_at`. True when the
/// file has never been indexed (so it must be indexed) or its mtime is newer.
/// A stat or query failure is treated as "needs indexing" (conservative:
/// re-parse rather than silently skip).
///
/// `indexed_at` is stored as SQLite `datetime('now')` (UTC, second
/// resolution); the file mtime is compared at the same resolution.
async fn mtime_newer_than_indexed(
    conn: &Connection,
    path: &Path,
    rel: &str,
    project: &str,
) -> Result<bool> {
    let mtime = match std::fs::metadata(path).and_then(|m| m.modified()) {
        Ok(t) => t,
        Err(_) => return Ok(true), // cannot stat: index it (conservative)
    };
    let stored: Option<String> = query::query(
        conn,
        "SELECT indexed_at FROM indexed_files WHERE path = ?1 AND project = ?2",
        vec![turso::Value::Text(rel.to_string()), turso::Value::Text(project.to_string())],
        |row| crate::row::col_text(row, 0),
    )
    .await?
    .into_iter()
    .next();
    let Some(indexed_at) = stored else {
        return Ok(true); // never indexed: index it
    };
    // Parse "YYYY-MM-DD HH:MM:SS" (UTC) into a SystemTime and compare.
    let indexed_time = parse_sqlite_utc(&indexed_at);
    match indexed_time {
        Some(t) => Ok(mtime > t),
        None => Ok(true), // unparseable: index it (conservative)
    }
}

/// Parse a SQLite `datetime('now')` string ("YYYY-MM-DD HH:MM:SS", UTC) into a
/// SystemTime. Returns None on anything unparseable.
fn parse_sqlite_utc(s: &str) -> Option<std::time::SystemTime> {
    use std::time::UNIX_EPOCH;
    // Split "YYYY-MM-DD HH:MM:SS" into date + time parts.
    let mut it = s.split(['-', ' ', ':']);
    let year: i64 = it.next()?.parse().ok()?;
    let month: u32 = it.next()?.parse().ok()?;
    let day: u32 = it.next()?.parse().ok()?;
    let hour: u32 = it.next()?.parse().ok()?;
    let min: u32 = it.next()?.parse().ok()?;
    let sec: u32 = it.next()?.parse().ok()?;
    // Days from the epoch (Howard Hinnant's civil algorithm — no chrono dep).
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (mp as i64 * 306 + 5) / 10 + day as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    let secs = days * 86400 + hour as i64 * 3600 + min as i64 * 60 + sec as i64;
    if secs < 0 {
        return None;
    }
    Some(UNIX_EPOCH + std::time::Duration::from_secs(secs as u64))
}

// ---- helpers ----

/// The project root for a working directory: explicit `--root` override, else
/// the git root (or cwd fallback).
pub fn which_root(cwd: &Path, root: &str) -> PathBuf {
    if !root.is_empty() {
        return PathBuf::from(root);
    }
    // An explicit root pins the index regardless of cwd (agents that run from
    // a scratch dir still target their project). The flag wins over the env.
    if let Ok(env_root) = std::env::var("MATCHA_ROOT") {
        if !env_root.is_empty() {
            return PathBuf::from(env_root);
        }
    }
    crate::db::project_root(cwd)
}
