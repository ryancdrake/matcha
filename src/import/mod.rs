// Import — one-shot adapters that carry memories from other stores into
// matcha. Each source is its own module behind a shared dispatch; the core
// store code stays agnostic of where data came from.
//
// Sources live in this directory (hindsight.rs today). Adding one is a new
// file + a dispatch arm — never a change to the store.

pub mod hindsight;

use anyhow::{anyhow, Result};

/// `matcha import <source> [flags]`
pub async fn dispatch(args: &[String]) -> Result<()> {
    if args.is_empty() {
        return Err(anyhow!(
            "usage: import <hindsight> [--bank <name>] [--url <base>] [--token <t>] \
             [--dry-run] [--limit N] [--no-pages]"
        ));
    }
    match args[0].as_str() {
        "hindsight" => hindsight::run(&args[1..]).await,
        other => Err(anyhow!("unknown import source {other:?} (hindsight)")),
    }
}