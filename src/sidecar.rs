// Embedding sidecar — a key-joined vector store so vectors from multiple
// providers coexist instead of colliding.
//
// The main tables (entries, memories, findings, chunks, skills) hold the
// vectors of the ACTIVE binding only; the binding guard (config.rs) makes a
// contradicting config a hard error. The sidecar remembers everything:
//
//   row_vecs(entity, row_id, provider, model, dim, embedding)
//
// keyed by (entity, row, provider, model, dim). Every vector written to a
// main table is also recorded here under its provenance. When the user
// switches providers, `matcha re-embed --mode promote` restores each row's
// vector for the new provider from the sidecar when one exists — a SQL-side
// copy, the blob never leaves the database — and only re-encodes rows that
// are genuinely missing. Switching back and forth never recomputes.
//
// Vectors are opaque turso blobs, not portable JSON: they are never decoded
// in Rust. All copies happen inside SQL, which also keeps dim mismatches
// from ever becoming silent — turso rejects a query that mixes dims.
//
// Identity note: the sidecar's (provider, model) is exactly the binding
// stamp's, so two http endpoints serving the same model name share a key.
// The binding stamp has the same limitation; switching endpoints under one
// model name is a user-level mistake the stamp already permits.

use anyhow::{anyhow, Result};
use turso::Connection;

use crate::config::EmbedConfig;
use crate::query;

/// The entities that carry vectors, in table order.
pub const ENTITIES: [&str; 6] = ["entries", "memories", "findings", "chunks", "skills", "agents"];

/// The provider identity a vector belongs to: (provider, model, dim).
/// Mirrors the meta-table stamp exactly (see config.rs::stamp_binding).
pub fn identity(cfg: &EmbedConfig) -> (String, String, i64) {
    let model = match cfg.provider {
        crate::config::Provider::Bundled => crate::config::BUNDLED_MODEL.to_string(),
        crate::config::Provider::Http => cfg.model.clone(),
        crate::config::Provider::None => "none".to_string(),
    };
    (cfg.provider.as_str().to_string(), model, cfg.dim_out)
}

/// Record one vector in the sidecar under the active config's identity.
/// No-op for provider = none or an empty vector. `embedding_json` is the
/// JSON float array the provider returned; the stored `dim` is the array's
/// actual length (the ground truth), not the config's expected dim — which
/// is 0 in http probe mode until the first response.
pub async fn record(
    conn: &Connection,
    entity: &str,
    row_id: i64,
    cfg: &EmbedConfig,
    embedding_json: &str,
) -> Result<()> {
    if !ENTITIES.contains(&entity) {
        return Err(anyhow!("sidecar: unknown entity {entity:?}"));
    }
    if cfg.provider == crate::config::Provider::None || embedding_json.is_empty() {
        return Ok(());
    }
    let dim = embedding_json.matches(',').count() as i64 + 1;
    let (provider, model, _) = identity(cfg);
    query::execute(
        conn,
        "INSERT OR REPLACE INTO row_vecs (entity, row_id, provider, model, dim, embedding) \
         VALUES (?1, ?2, ?3, ?4, ?5, vector8(?6))",
        vec![
            turso::Value::Text(entity.to_string()),
            turso::Value::Integer(row_id),
            turso::Value::Text(provider),
            turso::Value::Text(model),
            turso::Value::Integer(dim),
            turso::Value::Text(embedding_json.to_string()),
        ],
    )
    .await?;
    Ok(())
}

/// Record, warning on stderr instead of failing: the main table is the source
/// of truth; the sidecar is provenance + the promote fast path. A db missing
/// row_vecs (never re-inited) must not break a write.
pub async fn record_best_effort(conn: &Connection, entity: &str, row_id: i64, embedding_json: &str) {
    let cfg = match crate::embed::config() {
        Ok(c) => c,
        Err(_) => return,
    };
    if let Err(e) = record(conn, entity, row_id, cfg, embedding_json).await {
        eprintln!("warning: sidecar record failed ({entity} {row_id}): {e}");
    }
}

/// Seed the sidecar from the main tables under a known (provider, model, dim)
/// — the migration for dbs written before the sidecar existed. Copies the
/// encoded blobs SQL-side; rows already present are left alone. Returns the
/// number of sidecar rows created. A missing embedding column (pre-segment
/// schema) is reported as zero, not an error.
pub async fn seed_from_main(
    conn: &Connection,
    provider: &str,
    model: &str,
    dim: i64,
) -> Result<usize> {
    let mut total = 0;
    for entity in ENTITIES {
        let sql = format!(
            "INSERT OR IGNORE INTO row_vecs (entity, row_id, provider, model, dim, embedding) \
             SELECT ?1, id, ?2, ?3, ?4, embedding FROM {entity} WHERE embedding IS NOT NULL \
             AND NOT EXISTS (SELECT 1 FROM row_vecs r \
                             WHERE r.entity = ?1 AND r.row_id = {entity}.id)"
        );
        match query::execute(
            conn,
            &sql,
            vec![
                turso::Value::Text(entity.to_string()),
                turso::Value::Text(provider.to_string()),
                turso::Value::Text(model.to_string()),
                turso::Value::Integer(dim),
            ],
        )
        .await
        {
            Ok(n) => total += n as usize,
            // Pre-segment schemas lack the embedding column; a minimal test
            // schema may lack the table entirely. Nothing to seed either way.
            Err(e) if e.to_string().contains("no such column") || e.to_string().contains("no such table") => {}
            Err(e) => return Err(e),
        }
    }
    Ok(total)
}

/// Promote sidecar vectors into the main tables for one (provider, model):
/// every row with a sidecar vector under that identity gets it copied into
/// its embedding column (SQL-side). The match is on (entity, row, provider,
/// model) — the sidecar's primary key — NOT on dim: the stored dim is the
/// vector's true dimension, while a probe-mode config's expected dim is 0
/// until the first response. Returns rows promoted.
pub async fn promote_to_main(conn: &Connection, provider: &str, model: &str) -> Result<usize> {
    let mut total = 0;
    for entity in ENTITIES {
        let sql = format!(
            "UPDATE {entity} SET embedding = ( \
                SELECT r.embedding FROM row_vecs r \
                WHERE r.entity = ?1 AND r.row_id = {entity}.id \
                  AND r.provider = ?2 AND r.model = ?3 \
             ) WHERE EXISTS ( \
                SELECT 1 FROM row_vecs r \
                WHERE r.entity = ?1 AND r.row_id = {entity}.id \
                  AND r.provider = ?2 AND r.model = ?3 \
             )"
        );
        let n = query::execute(
            conn,
            &sql,
            vec![
                turso::Value::Text(entity.to_string()),
                turso::Value::Text(provider.to_string()),
                turso::Value::Text(model.to_string()),
            ],
        )
        .await?;
        total += n as usize;
    }
    Ok(total)
}

/// Drop sidecar rows whose main-table row is gone (hard deletes, re-indexed
/// chunks). Returns rows removed.
pub async fn prune_orphans(conn: &Connection) -> Result<usize> {
    let mut total = 0;
    for entity in ENTITIES {
        let sql = format!(
            "DELETE FROM row_vecs WHERE entity = ?1 AND NOT EXISTS \
             (SELECT 1 FROM {entity} WHERE {entity}.id = row_vecs.row_id)"
        );
        let n = query::execute(conn, &sql, vec![turso::Value::Text(entity.to_string())]).await?;
        total += n as usize;
    }
    Ok(total)
}

/// Drop sidecar rows for one hard-deleted row.
pub async fn prune_row(conn: &Connection, entity: &str, row_id: i64) -> Result<()> {
    query::execute(
        conn,
        "DELETE FROM row_vecs WHERE entity = ?1 AND row_id = ?2",
        vec![turso::Value::Text(entity.to_string()), turso::Value::Integer(row_id)],
    )
    .await?;
    Ok(())
}

/// Per-identity sidecar inventory: (provider, model, dim, rows).
pub async fn stats(conn: &Connection) -> Result<Vec<(String, String, i64, usize)>> {
    query::query(
        conn,
        "SELECT provider, model, dim, COUNT(*) FROM row_vecs \
         GROUP BY provider, model, dim ORDER BY provider, model",
        vec![],
        |row| {
            Ok((
                crate::row::col_text(row, 0)?,
                crate::row::col_text(row, 1)?,
                crate::row::col_i64(row, 2)?,
                crate::row::col_i64(row, 3)? as usize,
            ))
        },
    )
    .await
}