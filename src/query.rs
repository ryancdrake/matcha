// Thin wrapper around turso::Connection — busy/lock retry on every db call.
// The CLI is short-lived: one connection to the central db, no idle pool, WAL.

use anyhow::{anyhow, Result};
use turso::Connection;

use crate::retry;

/// Run `f` inside one transaction: BEGIN IMMEDIATE … COMMIT, with a ROLLBACK
/// when `f` returns Err (or the transaction is dropped without finishing).
///
/// Two rules this exists to enforce:
///
///   1. A multi-statement write either lands whole or not at all. Without a
///      transaction, a failure part-way through (a CHECK violation, a lock
///      error past retries, a crash) leaves the earlier statements committed —
///      a half-applied import, a verdict closed without its findings.
///   2. BEGIN IMMEDIATE takes the write lock at BEGIN, not at the first write.
///      A DEFERRED transaction that starts read-only and upgrades to a write
///      mid-flight can fail with SQLITE_BUSY that the statement-level retry
///      cannot recover from (the upgrade already lost the race). Taking the
///      lock up front makes the whole unit retryable as one operation.
///
/// `f` receives the connection itself (the transaction guard wraps the same
/// connection, so statements executed on it run inside the transaction), which
/// keeps the future's lifetime tied to `conn` rather than to a borrow of the
/// guard. Statements that control transactions (BEGIN/COMMIT/ROLLBACK) must
/// not run inside `f`.
///
/// Retry: a lock error on BEGIN is retried with the shared jittered policy.
/// A lock error inside `f` propagates (the transaction rolls back, and the
/// caller decides whether to retry the whole unit — retrying a statement
/// inside a half-open transaction would corrupt it).
pub async fn transaction<T, F>(conn: &Connection, f: F) -> Result<T>
where
    F: for<'a> FnOnce(&'a Connection) -> transaction::BoxFuture<'a, Result<T>>,
{
    let mut attempt = 0;
    let tx = loop {
        match turso::transaction::Transaction::new_unchecked(
            conn,
            turso::transaction::TransactionBehavior::Immediate,
        )
        .await
        {
            Ok(tx) => break tx,
            Err(e) => {
                let msg = e.to_string();
                if retry::is_lock_err(&msg) && attempt < retry::LOCK_RETRIES {
                    tokio::time::sleep(retry::backoff(attempt)).await;
                    attempt += 1;
                    continue;
                }
                return Err(anyhow!(msg));
            }
        }
    };
    let out = f(conn).await;
    match out {
        Ok(v) => {
            tx.commit().await?;
            Ok(v)
        }
        Err(e) => {
            // Rollback is best-effort: if it fails the connection is still
            // dropped and the dangling-tx guard rolls back on next access.
            let _ = tx.rollback().await;
            Err(e)
        }
    }
}

pub mod transaction {
    /// A boxed future that may borrow the connection for its lifetime.
    /// Not `Send`: matcha is single-threaded per command (one short-lived
    /// process, one connection), and the tokio runtime here is current_thread.
    pub type BoxFuture<'a, T> = std::pin::Pin<Box<dyn std::future::Future<Output = T> + 'a>>;

    /// Wrap an async block into a `BoxFuture`. The async block captures the
    /// connection by reference; boxing erases the anonymous future type so
    /// the higher-ranked closure signature above can name it.
    pub fn box_future<'a, T, F>(f: F) -> BoxFuture<'a, T>
    where
        F: std::future::Future<Output = T> + 'a,
    {
        Box::pin(f)
    }
}

/// Query rows: map each row with a callback. params is a Vec<Value> passed by
/// value (Vec<Value> is IntoParams); a fresh params expression per attempt.
pub async fn query<T>(
    conn: &Connection,
    sql: &str,
    params: Vec<turso::Value>,
    map: impl Fn(&turso::Row) -> Result<T>,
) -> Result<Vec<T>> {
    let mut attempt = 0;
    let mut params = params;
    loop {
        match conn.query(sql, params.clone()).await {
            Ok(mut rows) => {
                let mut out = Vec::new();
                while let Some(row) = rows.next().await.map_err(|e| anyhow!(e.to_string()))? {
                    out.push(map(&row)?);
                }
                return Ok(out);
            }
            Err(e) => {
                let msg = e.to_string();
                if retry::is_lock_err(&msg) && attempt < retry::LOCK_RETRIES {
                    tokio::time::sleep(retry::backoff(attempt)).await;
                    attempt += 1;
                    params = params.to_vec(); // consumed; rebuild
                    continue;
                }
                return Err(anyhow!(msg));
            }
        }
    }
}

/// Execute a statement: returns rows affected. Retried on lock/busy ops.
pub async fn execute(conn: &Connection, sql: &str, params: Vec<turso::Value>) -> Result<u64> {
    let mut attempt = 0;
    let mut params = params;
    loop {
        match conn.execute(sql, params.clone()).await {
            Ok(n) => return Ok(n),
            Err(e) => {
                let msg = e.to_string();
                if retry::is_lock_err(&msg) && attempt < retry::LOCK_RETRIES {
                    tokio::time::sleep(retry::backoff(attempt)).await;
                    attempt += 1;
                    params = params.to_vec();
                    continue;
                }
                return Err(anyhow!(msg));
            }
        }
    }
}

/// Collect all rows as string cells (escape-hatch SQL renderer).
pub async fn collect_rows(conn: &Connection, sql: &str, params: Vec<turso::Value>) -> Result<Vec<Vec<String>>> {
    query(conn, sql, params, |row| {
        let mut cells = Vec::with_capacity(row.column_count());
        for i in 0..row.column_count() {
            let v = row.get_value(i).map_err(|e| anyhow!("col {i}: {e}"))?;
            cells.push(match v {
                turso::Value::Null => "null".to_string(),
                turso::Value::Text(s) => s,
                turso::Value::Integer(n) => n.to_string(),
                turso::Value::Real(f) => f.to_string(),
                turso::Value::Blob(b) => format!("<blob {}>", b.len()),
            });
        }
        Ok(cells)
    }).await
}

/// Build a positional param list from owned values for callers to pass through.
pub fn sql_params(values: Vec<turso::Value>) -> Vec<turso::Value> {
    values
}

/// Escape a user-supplied string for use inside a SQLite `LIKE` pattern with
/// `ESCAPE '\'`: `%`, `_` and the escape char itself are backslash-prefixed so
/// they match literally.
///
/// Without this, a search for `%normal%` matches every row (`%` is a wildcard)
/// and `_test` matches "underscores" (`_` is a single-char wildcard) — user text
/// silently widening the match is a correctness bug, not just a curiosity.
/// Pair every use with `ESCAPE '\'` in the SQL.
pub fn escape_like(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if c == '%' || c == '_' || c == '\\' {
            out.push('\\');
        }
        out.push(c);
    }
    out
}
