// Embedding providers — the vectorization segment. One entry point
// (`embed_text` / `embed_texts`), three backends selected by config:
//
//   bundled — fastembed all-MiniLM-L6-v2 (384-dim), in-process, no network
//   http    — any OpenAI-compatible /v1/embeddings endpoint, any dim
//   none    — no vectors; callers fall back to LIKE
//
// Vectors are returned as JSON float arrays, ready for vector8(?N). The dim
// is whatever the provider yields; the db stamps it at init (config.rs) and
// queries bind to that dim.

use std::sync::Mutex;
use std::sync::OnceLock;

use anyhow::{anyhow, Result};

use crate::config::{EmbedConfig, Provider};

static BUNDLED: OnceLock<Mutex<fastembed::TextEmbedding>> = OnceLock::new();
static CFG: OnceLock<EmbedConfig> = OnceLock::new();
/// Resolved http dim (probed once, then cached).
static HTTP_DIM: OnceLock<i64> = OnceLock::new();

/// Resolve the active config once per process (env → file → defaults).
pub fn config() -> Result<&'static EmbedConfig> {
    if let Some(c) = CFG.get() {
        return Ok(c);
    }
    let db_path = crate::config::central_path();
    let cfg = EmbedConfig::resolve(&db_path)?;
    Ok(CFG.get_or_init(|| cfg))
}

fn bundled_model() -> Result<&'static Mutex<fastembed::TextEmbedding>> {
    if let Some(m) = BUNDLED.get() {
        return Ok(m);
    }
    // Pin the model cache under ~/.matcha/models — fastembed's default is
    // ./.fastembed_cache relative to the CWD, which would drop 87 MB of
    // weights into whatever directory the hook/plugin happened to run in.
    let cache = crate::config::home_dir().join(".matcha").join("models");
    let _ = std::fs::create_dir_all(&cache);
    let opts = fastembed::TextInitOptions::new(fastembed::EmbeddingModel::AllMiniLML6V2)
        .with_cache_dir(cache);
    let m = fastembed::TextEmbedding::try_new(opts)
        .map_err(|e| anyhow!("failed to load bundled embedding model (all-MiniLM-L6-v2): {e}"))?;
    Ok(BUNDLED.get_or_init(|| Mutex::new(m)))
}

/// Embed one text. Returns the JSON float array for vector8(?N).
pub fn embed_text(text: &str) -> Result<String> {
    let mut out = embed_texts(&[text])?;
    if out.is_empty() || out[0].is_empty() {
        return Err(anyhow!("embedding unavailable (provider = none?)"));
    }
    Ok(out.remove(0))
}

/// Embed many texts in one provider call. Returns one JSON float-array string
/// per input; empty strings when the provider is `none`.
pub fn embed_texts(texts: &[&str]) -> Result<Vec<String>> {
    if texts.is_empty() {
        return Ok(Vec::new());
    }
    let cfg = config()?;
    match cfg.provider {
        Provider::Bundled => {
            let m = bundled_model()?;
            let mut guard = m
                .lock()
                .map_err(|_| anyhow!("embedding model lock poisoned"))?;
            let embeddings = guard
                .embed(texts, None)
                .map_err(|e| anyhow!("bundled embed failed: {e}"))?;
            let mut out = Vec::with_capacity(embeddings.len());
            for vec in embeddings {
                out.push(serde_json::to_string(&vec)?);
            }
            Ok(out)
        }
        Provider::Http => http_embed(cfg, texts),
        Provider::None => Ok(vec![String::new(); texts.len()]),
    }
}

// ---- http provider ----------------------------------------------------------
// OpenAI-compatible: POST {url}/embeddings  {"model": m, "input": [texts]}
// → {"data": [{"embedding": [f32; N]}, ...]}. Works with llama.cpp, Ollama,
// vLLM, OpenAI, and friends.

fn http_embed(cfg: &EmbedConfig, texts: &[&str]) -> Result<Vec<String>> {
    let body = serde_json::json!({ "model": cfg.model, "input": texts });
    let mut req = ureq::post(&format!("{}/embeddings", cfg.url.trim_end_matches('/')))
        .header("Content-Type", "application/json");
    let key = cfg.api_key();
    if !key.is_empty() {
        req = req.header("Authorization", format!("Bearer {key}"));
    }
    let resp = req
        .send_json(body)
        .map_err(|e| anyhow!("http embed request failed: {e}"))?;
    let (_, mut resp_body) = resp.into_parts();
    let v: serde_json::Value = resp_body
        .read_json()
        .map_err(|e| anyhow!("http embed bad response: {e}"))?;
    let data = v
        .get("data")
        .and_then(|d| d.as_array())
        .ok_or_else(|| anyhow!("http embed response missing data[]: {v}"))?;
    let mut out = Vec::with_capacity(data.len());
    for item in data {
        let emb = item
            .get("embedding")
            .and_then(|e| e.as_array())
            .ok_or_else(|| anyhow!("http embed item missing embedding[]"))?;
        let dim = emb.len() as i64;
        if dim == 0 {
            return Err(anyhow!("http embed returned an empty vector"));
        }
        // Probe the dim once; reject later mismatches.
        if let Some(probed) = HTTP_DIM.get() {
            if *probed != dim {
                return Err(anyhow!(
                    "http embed dim changed: probed {probed}, got {dim} (endpoint is serving a different model?)"
                ));
            }
        } else {
            let _ = HTTP_DIM.set(dim);
        }
        let floats: Result<Vec<f32>> = emb
            .iter()
            .map(|x| {
                x.as_f64()
                    .map(|f| f as f32)
                    .ok_or_else(|| anyhow!("non-finite embedding value"))
            })
            .collect();
        out.push(serde_json::to_string(&floats?)?);
    }
    if out.len() != texts.len() {
        return Err(anyhow!(
            "http embed returned {} vectors for {} inputs",
            out.len(),
            texts.len()
        ));
    }
    Ok(out)
}
