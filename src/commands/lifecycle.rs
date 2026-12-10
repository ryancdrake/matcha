// ---- init ----


use crate::db;

use super::parse;


pub async fn init(args: &[String]) -> Option<anyhow::Error> {
    let f = match parse(args) {
        Ok(f) => f,
        Err(e) => return Some(anyhow::anyhow!(e)),
    };
    // --db is accepted by every data command (USAGE); init was the one command
    // that silently ignored it, so `init --db /path/x.db` created the CENTRAL
    // db and reported that. Honoring it makes the flag honest everywhere.
    let path = match super::db_path(&f.db) {
        Ok(p) => p,
        Err(e) => return Some(anyhow::anyhow!(e)),
    };
    let conn = match db::open_central(&path).await {
        Ok(c) => c,
        Err(e) => return Some(anyhow::anyhow!(e.to_string())),
    };
    match db::init(&conn).await {
        Ok(()) => {
            println!("initialized {}", path.display());
            // Write a starter config (only if absent) documenting the embed segment.
            match crate::config::write_default_config_if_absent() {
                Ok(Some(p)) => println!("wrote default config {}", p.display()),
                Ok(None) => {}
                Err(e) => eprintln!("warning: could not write default config: {e}"),
            }
            None
        }
        Err(e) => Some(e),
    }
}

// ---- doctor ----
// One-command self-check: binary, config, db, binding, embedding provider,
// hooks, and harness registration. Prints a pass/fail/warn line per check and
// exits non-zero if any check FAILS.

pub async fn doctor(_args: &[String]) -> Option<anyhow::Error> {
    let mut failures = 0;
    let mut warns = 0;
    let ok = |msg: &str| println!("  ok   {msg}");
    let mut warn = |msg: &str| { warns += 1; println!("  warn {msg}"); };
    let mut fail = |msg: &str| { failures += 1; println!("  FAIL {msg}"); };

    println!("matcha doctor");

    // 1. Binary + version
    match std::env::var("MATCHA") {
        Ok(p) => ok(&format!("MATCHA env → {p}")),
        Err(_) => {
            let canonical = crate::config::home_dir().join(".matcha").join("bin").join("matcha");
            if canonical.exists() {
                ok(&format!("binary at {}", canonical.display()));
            } else {
                fail("binary not at ~/.matcha/bin/matcha (run: make install)");
            }
        }
    }
    println!("  version {}", env!("CARGO_PKG_VERSION"));

    // 2. Config
    let cfg_path = crate::config::config_path();
    let cfg = match crate::config::EmbedConfig::resolve(&crate::config::central_path()) {
        Ok(c) => c,
        Err(e) => {
            fail(&format!("config invalid: {e}"));
            return Some(anyhow::anyhow!("doctor: config invalid"));
        }
    };
    if cfg_path.exists() {
        ok(&format!("config at {} (provider={})", cfg_path.display(), cfg.provider.as_str()));
    } else {
        warn(&format!("no config at {} — using defaults (provider={})", cfg_path.display(), cfg.provider.as_str()));
    }

    // 3. Db
    let db_path = crate::config::central_path();
    if !db_path.exists() {
        fail(&format!("db not found at {} — run: matcha init", db_path.display()));
        return Some(anyhow::anyhow!("doctor: db missing"));
    }
    // Unbound open: doctor must diagnose a contradicting stamp, not die on it.
    let conn = match db::open_unbound(&db_path).await {
        Ok(c) => c,
        Err(e) => {
            fail(&format!("db open failed: {e}"));
            return Some(anyhow::anyhow!("doctor: db open failed"));
        }
    };
    ok(&format!("db at {} (WAL)", db_path.display()));

    // 4. Binding
    match crate::config::db_binding(&conn).await {
        Ok(Some(b)) => ok(&format!("binding: provider={} model={} dim={}", b.provider, b.model, b.dim)),
        Ok(None) => warn("db has no embed binding (pre-segment db — run: matcha init)"),
        Err(e) => fail(&format!("binding read failed: {e}")),
    }

    // 4b. Schema currency. Only `init` and `reset` apply migrations, so a db
    // written by an older binary stays on its old schema until someone runs
    // `matcha init` — and every new feature then fails with a confusing
    // "no such table" instead of a clear instruction. Report it here.
    let stamped: i64 = crate::query::query(
        &conn,
        "SELECT value FROM meta WHERE key = 'schema_version'",
        vec![],
        |row| crate::row::col_text(row, 0),
    )
    .await
    .ok()
    .and_then(|mut v| v.drain(..).next())
    .unwrap_or_default()
    .parse()
    .unwrap_or(0);
    if stamped < crate::config::SCHEMA_VERSION {
        warn(&format!(
            "db is at schema v{stamped}, binary is v{} — run: matcha init",
            crate::config::SCHEMA_VERSION
        ));
    } else {
        ok(&format!("schema v{stamped} (current)"));
    }

    // 5. Embedding provider reachability
    match cfg.provider {
        crate::config::Provider::Bundled => {
            match crate::embed::embed_text("doctor probe") {
                Ok(_) => ok("bundled embedding model loads and embeds"),
                Err(e) => fail(&format!("bundled embedding failed: {e}")),
            }
        }
        crate::config::Provider::Http => {
            match crate::embed::embed_text("doctor probe") {
                Ok(_) => ok(&format!("http embedding endpoint reachable ({})", cfg.url)),
                Err(e) => fail(&format!("http embedding failed: {e}")),
        }
        }
        crate::config::Provider::None => ok("provider = none (vector search disabled; LIKE fallback active)"),
    }

    // 6. Hooks installed
    let hooks_dir = crate::config::home_dir().join(".matcha").join("hooks");
    for h in ["prompt-recall.sh", "session-start.sh", "post-edit-index.sh", "plan-approved.sh", "turn-end.sh"] {
        let p = hooks_dir.join(h);
        if p.exists() {
            ok(&format!("hook {h}"));
        } else {
            warn(&format!("hook {h} not installed (make install)"));
        }
    }

    // 7. Harness registration (advisory)
    let oc_config = crate::config::home_dir().join(".config").join("opencode").join("opencode.json");
    if oc_config.exists() {
        match std::fs::read_to_string(&oc_config) {
            Ok(s) if s.contains("matcha") => ok("OpenCode config references matcha"),
            Ok(_) => warn("OpenCode config does not reference matcha (register the plugin)"),
            Err(_) => warn("OpenCode config unreadable"),
        }
    } else {
        warn("no OpenCode config found");
    }
    let hermes_cfg = crate::config::home_dir().join(".hermes").join("config.yaml");
    if hermes_cfg.exists() {
        match std::fs::read_to_string(&hermes_cfg) {
            Ok(s) if s.contains("matcha") => ok("Hermes config references matcha"),
            Ok(_) => warn("Hermes config does not reference matcha (set memory.provider: matcha)"),
            Err(_) => warn("Hermes config unreadable"),
        }
    }

    // 8. Retention health — the countable signal.
    //
    // Retention fails silently by design: a harness that cannot produce
    // `extra.text`, or an adapter that misreads the transcript shape, drops the
    // turn with no error anywhere (never-block is correct, but it also makes
    // "dead" indistinguishable from "quiet"). This check makes the difference
    // visible: sessions exist but no turn was ever retained is a defect, not a
    // quiet machine.
    retention_health(&conn, &ok, &mut warn).await;

    println!();
    if failures > 0 {
        println!("doctor: {failures} failure(s), {warns} warning(s)");
        return Some(anyhow::anyhow!("doctor: {failures} check(s) failed"));
    }
    println!("doctor: all checks passed ({warns} warning(s))");
    None
}

/// Report how much turn retention has actually captured. Read-only: a count of
/// `kind='message'` entries plus the most recent one's age. Warns when the db
/// has seen sessions but has retained nothing — the signature of a dead
/// adapter path rather than an idle machine.
async fn retention_health(
    conn: &turso::Connection,
    ok: &dyn Fn(&str),
    warn: &mut dyn FnMut(&str),
) {
    let total: i64 = crate::query::query(
        conn,
        "SELECT COUNT(*) FROM entries WHERE kind = 'message'",
        vec![],
        |row| crate::row::col_i64(row, 0),
    )
    .await
    .map(|mut v| v.drain(..).next().unwrap_or(0))
    .unwrap_or(0);
    let latest: Option<String> = crate::query::query(
        conn,
        "SELECT MAX(created_at) FROM entries WHERE kind = 'message'",
        vec![],
        |row| crate::row::col_text(row, 0),
    )
    .await
    .ok()
    .and_then(|mut v| v.drain(..).next());
    let sessions: i64 = crate::query::query(
        conn,
        "SELECT COUNT(*) FROM projects",
        vec![],
        |row| crate::row::col_i64(row, 0),
    )
    .await
    .map(|mut v| v.drain(..).next().unwrap_or(0))
    .unwrap_or(0);

    if total == 0 {
        if sessions > 0 {
            warn(&format!(
                "retention: 0 turns retained despite {sessions} known project(s) — \
                 an adapter is likely not delivering extra.text (check the harness plugin)"
            ));
        } else {
            ok("retention: nothing retained yet (no sessions seen — expected on a fresh db)");
        }
        return;
    }
    match latest {
        Some(ts) => ok(&format!("retention: {total} turn(s) retained, latest {ts}")),
        None => ok(&format!("retention: {total} turn(s) retained")),
    }
}

