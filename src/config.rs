// Config + DB binding. matcha's embedding provider is a first-class segment:
//
//   bundled (default) — fastembed all-MiniLM-L6-v2, 384-dim, in-process, no network
//   http              — any OpenAI-compatible /v1/embeddings endpoint (llama.cpp,
//                       Ollama, vLLM, OpenAI…); vectors of ANY dim (F8_BLOB(N))
//   none              — no vectors at all; every query falls back to LIKE
//
// Precedence (highest first):
//   1. env:    MATCHA_EMBED_PROVIDER / _URL / _MODEL / _DIM / _KEY / _KEY_ENV
//   2. file:   ~/.matcha/config.toml   ([embed] section)
//   3. defaults: provider = bundled
//
// The DB RECORDS the vectors it holds (provider/model/dim in the `meta` table,
// stamped at init). Vectors from different models or dims are incomparable, so
// a config that contradicts a stamped db is a hard error — never a silent mix.
// The embedding sidecar (src/sidecar.rs, table row_vecs) keeps every
// provider's vectors keyed by (entity, row, provider, model), so
// `matcha re-embed` can promote an existing vector space instead of always
// recomputing.

use std::path::{Path, PathBuf};

use anyhow::{anyhow, Result};

pub const SCHEMA_VERSION: i64 = 5;

/// The bundled model's identity (kept in sync with embed.rs).
pub const BUNDLED_MODEL: &str = "all-MiniLM-L6-v2";
pub const BUNDLED_DIM: i64 = 384;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Provider {
    Bundled,
    Http,
    None,
}

impl Provider {
    pub fn parse(s: &str) -> Result<Self> {
        match s.trim().to_lowercase().as_str() {
            "" | "bundled" | "fastembed" | "local" => Ok(Provider::Bundled),
            "http" | "openai" | "endpoint" | "remote" => Ok(Provider::Http),
            "none" | "off" | "disabled" => Ok(Provider::None),
            other => Err(anyhow!(
                "unknown embed provider {other:?} (bundled | http | none)"
            )),
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Provider::Bundled => "bundled",
            Provider::Http => "http",
            Provider::None => "none",
        }
    }
}

#[derive(Debug, Clone)]
pub struct EmbedConfig {
    pub provider: Provider,
    /// http: base URL of the OpenAI-compatible server, e.g. http://127.0.0.1:8080/v1
    pub url: String,
    /// http: model id sent in the request (llama.cpp: the served model name)
    pub model: String,
    /// http: expected vector dim; 0 = probe on first use
    pub dim: i64,
    /// http: literal api key (prefer _KEY_ENV)
    pub key: String,
    /// http: env var name holding the api key
    pub key_env: String,
    /// resolved dim for the active provider (bundled: 384; none: 0)
    pub dim_out: i64,
    /// the db path config was resolved against (for messages)
    pub db_path: PathBuf,
}

impl EmbedConfig {
    /// Resolve config from env + config file. Does NOT touch the db.
    pub fn resolve(db_path: &Path) -> Result<EmbedConfig> {
        let mut cfg = EmbedConfig {
            provider: Provider::Bundled,
            url: String::new(),
            model: String::new(),
            dim: 0,
            key: String::new(),
            key_env: String::new(),
            dim_out: 0,
            db_path: db_path.to_path_buf(),
        };
        // 1. config file
        let file_path = config_path();
        if file_path.exists() {
            let raw = std::fs::read_to_string(&file_path)
                .map_err(|e| anyhow!("read {}: {e}", file_path.display()))?;
            let val: toml::Value = toml::from_str(&raw)
                .map_err(|e| anyhow!("parse {}: {e}", file_path.display()))?;
            if let Some(embed) = val.get("embed").and_then(|e| e.as_table()) {
                if let Some(v) = embed.get("provider").and_then(|v| v.as_str()) {
                    cfg.provider = Provider::parse(v)?;
                }
                if let Some(v) = embed.get("url").and_then(|v| v.as_str()) {
                    cfg.url = v.to_string();
                }
                if let Some(v) = embed.get("model").and_then(|v| v.as_str()) {
                    cfg.model = v.to_string();
                }
                if let Some(v) = embed.get("dim").and_then(|v| v.as_integer()) {
                    cfg.dim = v;
                }
                if let Some(v) = embed.get("key").and_then(|v| v.as_str()) {
                    cfg.key = v.to_string();
                }
                if let Some(v) = embed.get("key_env").and_then(|v| v.as_str()) {
                    cfg.key_env = v.to_string();
                }
            }
        }
        // 2. env overrides
        if let Ok(v) = std::env::var("MATCHA_EMBED_PROVIDER") {
            cfg.provider = Provider::parse(&v)?;
        }
        if let Ok(v) = std::env::var("MATCHA_EMBED_URL") {
            cfg.url = v;
        }
        if let Ok(v) = std::env::var("MATCHA_EMBED_MODEL") {
            cfg.model = v;
        }
        if let Ok(v) = std::env::var("MATCHA_EMBED_DIM") {
            cfg.dim = v.parse().map_err(|_| anyhow!("MATCHA_EMBED_DIM must be an integer"))?;
        }
        if let Ok(v) = std::env::var("MATCHA_EMBED_KEY") {
            cfg.key = v;
        }
        if let Ok(v) = std::env::var("MATCHA_EMBED_KEY_ENV") {
            cfg.key_env = v;
        }
        // 3. validate + fill dim_out
        match cfg.provider {
            Provider::Bundled => cfg.dim_out = BUNDLED_DIM,
            Provider::Http => {
                if cfg.url.is_empty() {
                    return Err(anyhow!(
                        "embed provider = http requires a url (config [embed] url or MATCHA_EMBED_URL)"
                    ));
                }
                if cfg.url.ends_with("/embeddings") {
                    // normalize: callers append /embeddings themselves
                    cfg.url = cfg.url.trim_end_matches("/embeddings").to_string();
                }
                if cfg.model.is_empty() {
                    return Err(anyhow!(
                        "embed provider = http requires a model (config [embed] model or MATCHA_EMBED_MODEL)"
                    ));
                }
                if cfg.dim < 0 {
                    return Err(anyhow!("embed dim must be >= 0 (0 = probe)"));
                }
                cfg.dim_out = cfg.dim;
            }
            Provider::None => cfg.dim_out = 0,
        }
        Ok(cfg)
    }

    /// The api key for http, from key_env if set, else key. Empty = no auth.
    pub fn api_key(&self) -> String {
        if !self.key_env.is_empty() {
            if let Ok(v) = std::env::var(&self.key_env) {
                return v;
            }
        }
        self.key.clone()
    }
}

/// ~/.matcha/config.toml (overridable with MATCHA_CONFIG for tests).
pub fn config_path() -> PathBuf {
    if let Ok(p) = std::env::var("MATCHA_CONFIG") {
        return PathBuf::from(p);
    }
    home_dir().join(".matcha").join("config.toml")
}

pub fn home_dir() -> PathBuf {
    let home = std::env::var("HOME")
        .unwrap_or_else(|_| std::env::var("USERPROFILE").unwrap_or_default());
    PathBuf::from(home)
}

/// The canonical central db path: ~/.matcha/matcha.db
/// (overridable with MATCHA_DB — lets demos/tests isolate from production).
///
/// In-project storage: when MATCHA_PROJECT_DB is set, or the cwd's git root
/// carries `.matcha/memory.db`, that db is used instead. A repo that commits
/// its `.matcha/memory.db` shares memories, context and the code index with
/// every clone through git — no sync server. The central db remains the
/// default; the project db is strictly opt-in (it must exist to be used).
pub fn central_path() -> PathBuf {
    if let Ok(p) = std::env::var("MATCHA_PROJECT_DB") {
        if !p.is_empty() {
            return PathBuf::from(p);
        }
    }
    if let Some(p) = project_db_path() {
        return p;
    }
    if let Ok(p) = std::env::var("MATCHA_DB") {
        return PathBuf::from(p);
    }
    home_dir().join(".matcha").join("matcha.db")
}

/// The in-project db for the cwd's git root, if the repo has opted in:
/// `<git-root>/.matcha/memory.db`, used when `<git-root>/.matcha/` exists
/// (a repo opts in by having a `.matcha/` directory — committed or not).
/// None otherwise (the common case — central storage stays the default).
///
/// `init` creates the db file; every other command finds it through this.
pub fn project_db_path() -> Option<PathBuf> {
    let cwd = std::env::current_dir().ok()?;
    let root = crate::db::project_root(&cwd);
    let dir = root.join(".matcha");
    if !dir.is_dir() {
        return None;
    }
    Some(dir.join("memory.db"))
}

// ---- db binding: the meta table stamps what the db holds -------------------

/// Read the embedding stamp from the db. Returns None if the meta table is
/// absent (pre-segment db) or empty (never stamped).
///
/// A query FAILURE is an error, not None: swallowing it here would make
/// "cannot read the stamp" indistinguishable from "no stamp", and
/// `ensure_binding` would then stamp over a db that may already hold vectors
/// from another provider — silently defeating the binding guard. The meta
/// table's absence is checked by the caller (`ensure_binding`) before this is
/// reached, so a "no such table" error here is a real failure to surface.
pub async fn db_binding(conn: &turso::Connection) -> Result<Option<Binding>> {
    let rows = crate::query::query(
        conn,
        "SELECT key, value FROM meta",
        vec![],
        |row| Ok((crate::row::col_text(row, 0)?, crate::row::col_text(row, 1)?)),
    )
    .await?;
    let mut map = std::collections::HashMap::new();
    for (k, v) in rows {
        map.insert(k, v);
    }
    let get = |k: &str| map.get(k).cloned();
    let provider = match get("embed_provider") {
        Some(p) => p,
        None => return Ok(None),
    };
    Ok(Some(Binding {
        provider,
        model: get("embed_model").unwrap_or_default(),
        dim: get("embed_dim").and_then(|d| d.parse().ok()).unwrap_or(0),
    }))
}

#[derive(Debug, Clone)]
pub struct Binding {
    pub provider: String,
    pub model: String,
    pub dim: i64,
}

/// Stamp the db with the vectors it will hold (idempotent; only writes when
/// absent or matching). Errors when the config contradicts a stamped db —
/// vectors from different models/dims are incomparable. A no-op when the
/// meta table does not exist yet (pre-schema db; `init` stamps it).
pub async fn ensure_binding(conn: &turso::Connection, cfg: &EmbedConfig) -> Result<()> {
    // Pre-schema db: no meta table → nothing to verify or stamp yet. A query
    // FAILURE here is an error, not "no meta": swallowing it would let the
    // function proceed to stamp over a db whose meta table it simply could not
    // read (a lock error past retries, a non-TEXT value) — overwriting the
    // binding of a db that may hold vectors from another provider.
    let has_meta = crate::query::query(
        conn,
        "SELECT name FROM sqlite_master WHERE type='table' AND name='meta'",
        vec![],
        |_row| Ok(()),
    )
    .await?;
    if has_meta.is_empty() {
        return Ok(());
    }
    let want = crate::sidecar::identity(cfg);

    if let Some(b) = db_binding(conn).await? {
        if b.provider != want.0
            || (want.0 != "none" && b.model != want.1)
            || (want.0 != "none" && want.2 > 0 && b.dim != want.2)
        {
            return Err(anyhow!(
                "db vectors were written by provider={} model={} dim={} but the current config is provider={} model={} dim={}. \
                 Vectors from different models/dims are incomparable. Either restore the original config, or migrate with `matcha re-embed`.",
                b.provider, b.model, b.dim, want.0, want.1, want.2
            ));
        }
        // Stamped db, matching config: self-heal the sidecar if a migration
        // added it after the vectors were written (idempotent; INSERT OR
        // IGNORE keyed by identity). Only when the stamped provider is real —
        // a "none" stamp means no vectors were ever written.
        if b.provider != "none" {
            let _ = crate::sidecar::seed_from_main(conn, &b.provider, &b.model, b.dim).await;
        }
        return Ok(());
    }
    // Unstamped db: nothing to verify. Stamp it. Do NOT seed the sidecar
    // here — an unstamped db's vectors have no recorded provenance, and
    // attributing them to the first config that opens it would be a guess.
    // Seeding happens at the explicit entry points instead: `matcha init` /
    // `reset` (via init_schema) and `re-embed` (which knows the old stamp).
    stamp_binding(conn, cfg).await?;
    Ok(())
}

/// Write the embedding binding stamp. The migration path (`re-embed`) uses
/// this AFTER rebuilding the vectors — `ensure_binding` would (correctly)
/// reject it while the old stamp still contradicts the new config.
///
/// This writes ONLY the embed keys. `schema_version` is deliberately NOT
/// touched here: it is owned exclusively by `db::migrate`, which applies the
/// migrations for a stamped version and then advances it. Writing it from a
/// binding path let a pre-migration db be stamped "current" before its
/// migrations ran — the migrations were then skipped forever (target <=
/// current) and the db was left with missing columns that no later `init`
/// could repair.
pub async fn stamp_binding(conn: &turso::Connection, cfg: &EmbedConfig) -> Result<()> {
    let want = crate::sidecar::identity(cfg);
    for (k, v) in [
        ("embed_provider", want.0),
        ("embed_model", want.1),
        ("embed_dim", want.2.to_string()),
    ] {
        crate::query::execute(
            conn,
            "INSERT OR REPLACE INTO meta (key, value) VALUES (?1, ?2)",
            vec![turso::Value::Text(k.to_string()), turso::Value::Text(v)],
        )
        .await?;
    }
    Ok(())
}

/// Write a starter config file (only if absent). Used by `matcha init` to
/// document the surface without overwriting user config.
pub fn write_default_config_if_absent() -> Result<Option<PathBuf>> {
    let path = config_path();
    if path.exists() {
        return Ok(None);
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let body = r#"# matcha configuration
#
# [embed] — the vectorization segment. Default: the bundled in-process model.
#
# provider = "bundled"   # bundled (default) | http | none
#
# For provider = "http" (any OpenAI-compatible /v1/embeddings endpoint):
# url     = "http://127.0.0.1:8080/v1"   # base URL (llama.cpp, Ollama, vLLM, OpenAI…)
# model   = "your-model-name"            # model id the server serves
# dim     = 0                            # 0 = probe the server on first use
# key_env = "OPENAI_API_KEY"             # env var holding the api key (or use key = "...")
#
# Env overrides (highest precedence): MATCHA_EMBED_PROVIDER, MATCHA_EMBED_URL,
# MATCHA_EMBED_MODEL, MATCHA_EMBED_DIM, MATCHA_EMBED_KEY, MATCHA_EMBED_KEY_ENV.
# DB override: MATCHA_DB (isolate a demo/test db from ~/.matcha/matcha.db).
#
# NOTE: vectors from different models/dims are incomparable. The db records
# its vectors' provider/model/dim at init; switching providers afterwards is
# a hard error until you migrate with `matcha re-embed`.

[embed]
provider = "bundled"
"#;
    std::fs::write(&path, body)?;
    Ok(Some(path))
}
