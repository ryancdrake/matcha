// ---- gc ----
// Retrieval-signal report + actionable maintenance. Default: report. With
// --vacuum: checkpoint the WAL and VACUUM (the db grows a large WAL under
// hook load). With --prune-days N: delete memories never retrieved in N days.

use anyhow::anyhow;
use crate::db;
use crate::query;
use super::db_path;
use super::open_diag;
use super::parse;
use super::parse_sql;



pub async fn gc(args: &[String]) -> Option<anyhow::Error> {
    let f = match parse(args) {
        Ok(f) => f,
        Err(e) => return Some(anyhow!(e)),
    };
    // gc takes no positionals (the metadata says `gc [--k 5] [--vacuum]
    // [--prune-days N]`). A bare token is a typo or a misremembered invocation —
    // silently ignoring it would let `matcha gc vacum` run with no effect and
    // report success.
    if !f.positional.is_empty() {
        return Some(anyhow!(
            "gc takes no positional arguments (got {:?}) — usage: gc [--k 5] [--vacuum] [--prune-days N]",
            f.positional
        ));
    }
    let conn = match open_diag(&f.db).await {
        Ok(c) => c,
        Err(e) => return Some(anyhow::anyhow!(e.to_string())),
    };
    let vacuum = f.vacuum;
    let prune_days = f.prune_days;

    if vacuum {
        // A failed checkpoint/vacuum must not be reported as success: the
        // user asked for the db to be shrunk, and "wal checkpointed +
        // vacuumed" after a swallowed error is a lie. Surface the failure.
        if let Err(e) = query::execute(&conn, "PRAGMA wal_checkpoint(TRUNCATE)", vec![]).await {
            return Some(anyhow::anyhow!("wal checkpoint failed: {e}"));
        }
        if let Err(e) = query::execute(&conn, "VACUUM", vec![]).await {
            return Some(anyhow::anyhow!("vacuum failed: {e}"));
        }
        println!("wal checkpointed + vacuumed");
    }
    if let Some(days) = prune_days {
        // The prune deletes rows; a failed DELETE must not report "pruned 0"
        // as if the prune ran. (And with the retrieval-tracking fix in
        // recall, retrieval_count is now trustworthy — pruning on it is safe.)
        let n = match query::execute(
            &conn,
            "DELETE FROM memories WHERE retrieval_count = 0 AND (last_retrieved IS NULL OR last_retrieved < datetime('now', ?1))",
            vec![turso::Value::Text(format!("-{days} days"))],
        )
        .await
        {
            Ok(n) => n,
            Err(e) => return Some(anyhow::anyhow!("prune failed: {e}")),
        };
        println!("pruned {n} never-retrieved memory(ies) older than {days} days");
    }

    let memories = match query::query(&conn, "SELECT id, category, content, retrieval_count FROM memories ORDER BY last_retrieved DESC LIMIT ?", vec![turso::Value::Integer(f.k as i64)], |row| {
        Ok((crate::row::col_i64(row, 0)?, crate::row::col_text(row, 1)?, crate::row::col_text(row, 2)?, crate::row::col_i64(row, 3)?))
    }).await {
        Ok(r) => r,
        Err(e) => return Some(anyhow::anyhow!(e.to_string())),
    };
    if memories.is_empty() {
        println!("(no memories)");
    } else {
        println!("most retrieved memories:");
        for (id, cat, content, count) in memories {
            let short = crate::page::truncate(&content, 120);
            println!("[{id}] ({cat}, {count}x) {short}");
        }
    }
    // Sidecar inventory: which vector spaces the db holds, and their size.
    match crate::sidecar::stats(&conn).await {
        Ok(stats) if !stats.is_empty() => {
            println!("sidecar vector spaces:");
            for (provider, model, dim, rows) in stats {
                println!("  {provider} / {model} / {dim}-d: {rows} row(s)");
            }
        }
        _ => {}
    }
    None
}

// ---- forget ----
// Delete a row by id from a store (entries | memories | findings | tasks |
// skills). Findings/skills prefer supersede (durable history), but forget is
// the hard-delete escape hatch for genuinely wrong rows.

pub async fn forget(args: &[String]) -> Option<anyhow::Error> {
    if args.is_empty() {
        return Some(anyhow!("usage: forget <entries|memories|findings|tasks|skills|agents> --id N"));
    }
    let store = args[0].as_str();
    if !matches!(store, "entries" | "memories" | "findings" | "tasks" | "skills" | "agents") {
        return Some(anyhow!(
            "store must be entries|memories|findings|tasks|skills|agents, got {store:?}"
        ));
    }
    let f = match parse(&args[1..]) {
        Ok(f) => f,
        Err(e) => return Some(anyhow!(e)),
    };
    if f.id == 0 {
        return Some(anyhow!("usage: forget {store} --id N"));
    }
    // Unbound open: forget is the repair path — it must work even when the
    // stamp contradicts the config (e.g. deleting rows before a re-embed).
    let conn = match open_diag(&f.db).await {
        Ok(c) => c,
        Err(e) => return Some(anyhow::anyhow!(e.to_string())),
    };
    let sql = format!("DELETE FROM {store} WHERE id = ?1");
    let n = match query::execute(&conn, &sql, vec![turso::Value::Integer(f.id)]).await {
        Ok(n) => n,
        Err(e) => return Some(anyhow::anyhow!(e.to_string())),
    };
    if n == 0 {
        return Some(anyhow!("no {store} with id {}", f.id));
    }
    // Clean up version logs for skills and agents, and the sidecar's vectors
    // for the row.
    if store == "skills" {
        let _ = query::execute(&conn, "DELETE FROM skill_versions WHERE skill_id = ?1", vec![turso::Value::Integer(f.id)]).await;
    }
    if store == "agents" {
        let _ = query::execute(&conn, "DELETE FROM agent_versions WHERE agent_id = ?1", vec![turso::Value::Integer(f.id)]).await;
        // Evaluations deliberately SURVIVE. They record that something
        // happened; a retired persona must not erase its history. `agent_id`
        // carries no FK for exactly this reason, and `agent_name`/`log_id`
        // keep the row readable and traceable.
    }
    let _ = crate::sidecar::prune_row(&conn, store, f.id).await;
    println!("forgotten {store} {}", f.id);
    None
}

// ---- query ----

pub async fn query(args: &[String]) -> Option<anyhow::Error> {
    let f = match parse_sql(args) {
        Ok(f) => f,
        Err(e) => return Some(anyhow!(e)),
    };
    let sql_text = f.positional.join(" ");
    if sql_text.is_empty() {
        return Some(anyhow!("usage: query [--db path] <sql>"));
    }
    // Unbound open: the escape-hatch SQL channel must work in any state,
    // including a contradicting stamp (it is how a user inspects/repairs).
    let conn = match open_diag(&f.db).await {
        Ok(c) => c,
        Err(e) => return Some(anyhow::anyhow!(e.to_string())),
    };
    let trimmed = sql_text.trim();
    if trimmed.to_uppercase().starts_with("SELECT") {
        let rows = match crate::query::collect_rows(&conn, trimmed, vec![]).await {
            Ok(r) => r,
            Err(e) => return Some(anyhow::anyhow!(e.to_string())),
        };
        if rows.is_empty() {
            println!("(no rows)");
            return None;
        }
        for r in &rows {
            println!("{}", r.join(" | "));
        }
        return None;
    }
    // A failed write must NOT report success: the escape hatch is the
    // documented repair channel, so "ok (0 row(s) affected)" for a write
    // that did not happen (lock error, CHECK violation, typo) is worse
    // than useless — it tells the user the repair landed when it did not.
    // Use the retry wrapper so a contended write gets the same backoff as
    // every other statement, and surface the error.
    match query::execute(&conn, trimmed, vec![]).await {
        Ok(n) => {
            println!("ok ({n} row(s) affected)");
            None
        }
        Err(e) => Some(anyhow::anyhow!(e.to_string())),
    }
}


// ---- reset (destructive — requires --yes; never auto-run) ----

pub async fn reset(args: &[String]) -> Option<anyhow::Error> {
    let f = match parse(args) {
        Ok(f) => f,
        Err(e) => return Some(anyhow!(e)),
    };
    if !f.yes {
        return Some(anyhow!("reset is destructive: it drops all tables in the central db. Re-run with --yes to confirm"));
    }
    let path = match db_path(&f.db) {
        Ok(p) => p,
        Err(e) => return Some(anyhow::anyhow!(e.to_string())),
    };
    let conn = match db::open_central(&path).await {
        Ok(c) => c,
        Err(e) => return Some(anyhow::anyhow!(e.to_string())),
    };
    match db::reset(&conn).await {
        Ok(()) => {
            println!("reset complete: all tables dropped and schema re-applied");
            None
        }
        Err(e) => Some(anyhow::anyhow!(e.to_string())),
    }
}
