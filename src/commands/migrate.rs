// ---- backfill ----
// Embed rows whose embedding is NULL, under the active provider. Each
// successful embed is also recorded in the sidecar (provenance).

use anyhow::Result;
use anyhow::anyhow;
use crate::db;
use crate::embed;
use crate::query;
use super::db_path;
use super::open;
use super::parse;
use super::record_vec;

/// One entity's NULL-embedding rows: (id, embed-input text).
async fn null_embed_rows(conn: &turso::Connection) -> Result<Vec<(&'static str, i64, String)>> {
    let mut out = Vec::new();
    for (id, title, content) in query::query(conn, "SELECT id, title, content FROM entries WHERE embedding IS NULL", vec![], |row| {
        Ok((crate::row::col_i64(row, 0)?, crate::row::col_text(row, 1)?, crate::row::col_text(row, 2)?))
    }).await? {
        out.push(("entries", id, format!("{title}: {content}")));
    }
    for (id, content) in query::query(conn, "SELECT id, content FROM memories WHERE embedding IS NULL", vec![], |row| {
        Ok((crate::row::col_i64(row, 0)?, crate::row::col_text(row, 1)?))
    }).await? {
        out.push(("memories", id, content));
    }
    for (id, title, body) in query::query(conn, "SELECT id, title, body FROM findings WHERE embedding IS NULL", vec![], |row| {
        Ok((crate::row::col_i64(row, 0)?, crate::row::col_text(row, 1)?, crate::row::col_text(row, 2)?))
    }).await? {
        out.push(("findings", id, format!("{title}: {body}")));
    }
    for (id, title, body) in query::query(conn, "SELECT id, title, body FROM skills WHERE embedding IS NULL", vec![], |row| {
        Ok((crate::row::col_i64(row, 0)?, crate::row::col_text(row, 1)?, crate::row::col_text(row, 2)?))
    }).await? {
        out.push(("skills", id, format!("{title}: {body}")));
    }
    for (id, kind, name, sig, doc) in query::query(conn, "SELECT id, kind, name, COALESCE(signature,''), COALESCE(doc,'') FROM chunks WHERE embedding IS NULL", vec![], |row| {
        Ok((crate::row::col_i64(row, 0)?, crate::row::col_text(row, 1)?, crate::row::col_text(row, 2)?, crate::row::col_text(row, 3)?, crate::row::col_text(row, 4)?))
    }).await? {
        out.push(("chunks", id, crate::chunk::truncate(&format!("{kind} {name} {sig} {doc}"), 1500)));
    }
    Ok(out)
}

pub async fn backfill(args: &[String]) -> Option<anyhow::Error> {
    let f = match parse(args) {
        Ok(f) => f,
        Err(e) => return Some(anyhow!(e)),
    };
    let conn = match open(&f.db).await {
        Ok(c) => c,
        Err(e) => return Some(anyhow::anyhow!(e.to_string())),
    };
    let rows = match null_embed_rows(&conn).await {
        Ok(r) => r,
        Err(e) => return Some(anyhow::anyhow!(e.to_string())),
    };
    let mut done = 0;
    let mut failed = 0;
    for (entity, id, text) in rows {
        match embed::embed_text(&text) {
            Ok(vec) => {
                let sql = format!("UPDATE {entity} SET embedding = vector8(?1) WHERE id = ?2");
                let ok = query::execute(&conn, &sql, vec![turso::Value::Text(vec.clone()), turso::Value::Integer(id)])
                    .await
                    .is_ok();
                if ok {
                    done += 1;
                    record_vec(&conn, entity, id, &vec).await;
                } else {
                    failed += 1;
                }
            }
            Err(_) => failed += 1,
        }
    }
    if failed > 0 {
        eprintln!("warning: {failed} row(s) failed to embed");
    }
    println!("backfilled {done} row(s)");
    None
}

// ---- re-embed ----
// Migrate the db's vectors to the current provider. Two modes:
//
//   promote (default) — for every row, reuse the sidecar's vector under the
//     NEW provider's identity when one exists (SQL-side copy, no model call)
//     and re-encode only the rows the sidecar cannot serve. Switching back
//     and forth between two providers never recomputes.
//   rebuild — recompute every row from its text, then re-stamp. Destructive
//     to the main-table vectors; the sidecar keeps the old spaces.
//
// Either mode re-stamps the binding at the end. The db is opened WITHOUT the
// binding guard: migrating from a contradicting stamp is the whole point.

pub async fn re_embed(args: &[String]) -> Option<anyhow::Error> {
    let f = match parse(args) {
        Ok(f) => f,
        Err(e) => return Some(anyhow!(e)),
    };
    // --mode/--yes are parsed into Flags like every other flag; the raw
    // args.iter().any() scans this replaces made a typo'd --mode silently
    // select the default and hid a missing --yes behind a generic error.
    if !matches!(f.mode.as_str(), "" | "promote" | "rebuild") {
        return Some(anyhow!("--mode must be promote|rebuild, got {:?}", f.mode));
    }
    let mode_promote = f.mode.is_empty() || f.mode == "promote";
    if !f.yes {
        let mode = if mode_promote { "promote" } else { "rebuild" };
        return Some(anyhow!(
            "re-embed --mode {mode} rewrites every stored vector. Confirm with --yes"
        ));
    }
    let db_path = match db_path(&f.db) {
        Ok(p) => p,
        Err(e) => return Some(anyhow::anyhow!(e.to_string())),
    };
    let conn = match db::open_unbound(&db_path).await {
        Ok(c) => c,
        Err(e) => return Some(anyhow::anyhow!(e.to_string())),
    };
    // Guarantee the schema (incl. row_vecs) and self-heal the sidecar: a db
    // stamped before the sidecar existed gets its main-table vectors
    // attributed to the stamped binding here.
    if let Err(e) = db::init_schema(&conn).await {
        return Some(anyhow::anyhow!(e.to_string()));
    }
    let cfg = match embed::config() {
        Ok(c) => c,
        Err(e) => return Some(anyhow::anyhow!(e.to_string())),
    };
    if cfg.provider == crate::config::Provider::None {
        return Some(anyhow!("provider = none: nothing to re-embed (vectors are disabled)"));
    }
    let (provider, model, dim) = crate::sidecar::identity(cfg);

    let mut promoted = 0;
    if mode_promote {
        match crate::sidecar::promote_to_main(&conn, &provider, &model).await {
            Ok(n) => promoted = n,
            Err(e) => return Some(anyhow::anyhow!(e.to_string())),
        }
        println!("promoted {promoted} row(s) from the sidecar (provider={provider} model={model} dim={dim})");
    }

    // Rows to re-encode:
    //   promote — rows with no vector, plus rows whose embedding is STALE
    //     (a vector from another provider that promote could not serve:
    //     embedding IS NOT NULL but no sidecar row under the new identity).
    //   rebuild — every row unconditionally.
    let mut targets: Vec<(&str, i64, String)> = Vec::new();
    if mode_promote {
        match null_embed_rows(&conn).await {
            Ok(rows) => targets.extend(rows),
            Err(e) => return Some(anyhow::anyhow!(e.to_string())),
        }
        for entity in crate::sidecar::ENTITIES {
            let sql = format!(
                "SELECT e.id FROM {entity} e WHERE e.embedding IS NOT NULL AND NOT EXISTS ( \
                    SELECT 1 FROM row_vecs r WHERE r.entity = ?1 AND r.row_id = e.id \
                      AND r.provider = ?2 AND r.model = ?3)"
            );
            let stale = query::query(&conn, &sql, stale_params(entity, &provider, &model), |row| {
                crate::row::col_i64(row, 0)
            })
            .await
            .unwrap_or_default();
            for id in stale {
                if let Some(text) = row_text(&conn, entity, id).await {
                    targets.push((entity, id, text));
                }
            }
        }
    } else {
        match all_embed_rows(&conn).await {
            Ok(rows) => targets = rows,
            Err(e) => return Some(anyhow::anyhow!(e.to_string())),
        }
    }

    let mut recomputed = 0;
    let mut failed = 0;
    for (entity, id, text) in targets {
        match embed::embed_text(&text) {
            Ok(vec) => {
                let sql = format!("UPDATE {entity} SET embedding = vector8(?1) WHERE id = ?2");
                let ok = query::execute(&conn, &sql, vec![turso::Value::Text(vec.clone()), turso::Value::Integer(id)])
                    .await
                    .is_ok();
                if ok {
                    recomputed += 1;
                    record_vec(&conn, entity, id, &vec).await;
                } else {
                    failed += 1;
                }
            }
            Err(_) => failed += 1,
        }
    }

    // Re-stamp the binding to the new provider — but ONLY when every targeted
    // row was actually served (promoted or recomputed). Stamping after
    // failures would leave the main table holding old vectors under a new
    // stamp: the silent mix the binding guard exists to prevent. The old
    // stamp stays; fix the endpoint and re-run.
    if failed > 0 {
        eprintln!(
            "re-embed: {failed} row(s) failed — binding left at the previous provider. \
             Fix the endpoint and re-run `matcha re-embed --yes`."
        );
        return None;
    }
    if let Err(e) = crate::config::stamp_binding(&conn, cfg).await {
        eprintln!("warning: could not re-stamp binding: {e}");
    }
    // Housekeeping: drop sidecar rows whose main rows are gone.
    let pruned = crate::sidecar::prune_orphans(&conn).await.unwrap_or(0);

    println!(
        "re-embedded: {promoted} promoted, {recomputed} recomputed, {pruned} orphan(s) pruned (provider={provider} model={model} dim={dim})"
    );
    None
}

/// Params for the stale-vector queries (identity-bound; dim is intentionally
/// NOT matched — see promote_to_main).
fn stale_params(entity: &str, provider: &str, model: &str) -> Vec<turso::Value> {
    vec![
        turso::Value::Text(entity.to_string()),
        turso::Value::Text(provider.to_string()),
        turso::Value::Text(model.to_string()),
    ]
}

/// The embed-input text of one row by (entity, id). None when the entity is
/// unknown or the row is gone.
async fn row_text(conn: &turso::Connection, entity: &str, id: i64) -> Option<String> {
    let sql = match entity {
        "entries" => "SELECT title || ': ' || content FROM entries WHERE id = ?1",
        "memories" => "SELECT content FROM memories WHERE id = ?1",
        "findings" => "SELECT title || ': ' || body FROM findings WHERE id = ?1",
        "skills" => "SELECT title || ': ' || body FROM skills WHERE id = ?1",
        "chunks" => "SELECT kind || ' ' || name || ' ' || COALESCE(signature,'') || ' ' || COALESCE(doc,'') FROM chunks WHERE id = ?1",
        _ => return None,
    };
    let rows = query::query(
        conn,
        sql,
        vec![turso::Value::Integer(id)],
        |row| crate::row::col_text(row, 0),
    )
    .await
    .ok()?;
    rows.into_iter().next().map(|t| crate::chunk::truncate(&t, 1500))
}

/// Every row's (entity, id, embed-input) — the rebuild-mode target list.
async fn all_embed_rows(conn: &turso::Connection) -> Result<Vec<(&'static str, i64, String)>> {
    let mut out = Vec::new();
    for (id, title, content) in query::query(conn, "SELECT id, title, content FROM entries", vec![], |row| {
        Ok((crate::row::col_i64(row, 0)?, crate::row::col_text(row, 1)?, crate::row::col_text(row, 2)?))
    }).await? {
        out.push(("entries", id, format!("{title}: {content}")));
    }
    for (id, content) in query::query(conn, "SELECT id, content FROM memories", vec![], |row| {
        Ok((crate::row::col_i64(row, 0)?, crate::row::col_text(row, 1)?))
    }).await? {
        out.push(("memories", id, content));
    }
    for (id, title, body) in query::query(conn, "SELECT id, title, body FROM findings", vec![], |row| {
        Ok((crate::row::col_i64(row, 0)?, crate::row::col_text(row, 1)?, crate::row::col_text(row, 2)?))
    }).await? {
        out.push(("findings", id, format!("{title}: {body}")));
    }
    for (id, title, body) in query::query(conn, "SELECT id, title, body FROM skills", vec![], |row| {
        Ok((crate::row::col_i64(row, 0)?, crate::row::col_text(row, 1)?, crate::row::col_text(row, 2)?))
    }).await? {
        out.push(("skills", id, format!("{title}: {body}")));
    }
    for (id, kind, name, sig, doc) in query::query(conn, "SELECT id, kind, name, COALESCE(signature,''), COALESCE(doc,'') FROM chunks", vec![], |row| {
        Ok((crate::row::col_i64(row, 0)?, crate::row::col_text(row, 1)?, crate::row::col_text(row, 2)?, crate::row::col_text(row, 3)?, crate::row::col_text(row, 4)?))
    }).await? {
        out.push(("chunks", id, crate::chunk::truncate(&format!("{kind} {name} {sig} {doc}"), 1500)));
    }
    Ok(out)
}

