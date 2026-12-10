// CLI command handlers, split by concern:
//
//   lifecycle  — init, doctor
//   store      — store, search, remember, recall
//   finding    — finding add/list/history/recall/supersede/gc
//   task       — task start/done/abandon/list
//   skill      — skill add/list/history/update/supersede/render
//   grounding  — ctx, page, session-start
//   migrate    — backfill, re-embed (+ the row-collection helpers)
//   ops        — gc, forget, query, reset
//   code       — index, where
//
// The shared flag parser and db-open helpers live here; submodules reach them
// through `super::`.

use std::path::PathBuf;

use anyhow::Result;

use crate::db;

pub mod capsule_cmd;
pub mod code;
pub mod eval_cmd;
pub mod finding_cmd;
pub mod grounding;
pub mod lifecycle;
pub mod migrate;
pub mod ops;
pub mod skill_cmd;
pub mod agent_cmd;
pub mod status;
pub mod store;
pub mod task_cmd;

// Re-export the public entry points so main.rs keeps calling
// `commands::<name>` unchanged.
pub use capsule_cmd::{dispatch as capsule_dispatch};
pub use code::{index, r#where, git_changed_files_for};
pub use eval_cmd::eval_dispatch;
pub use finding_cmd::finding_dispatch;
pub use grounding::{ctx, page, session_start};
pub use lifecycle::{doctor, init};
pub use migrate::{backfill, re_embed};
pub use ops::{forget, gc, query, reset};
pub use skill_cmd::skill_dispatch;
pub use agent_cmd::agent_dispatch;
pub use status::status;
pub use store::{recall, remember, search, store};
pub use task_cmd::task;

// ---- shared helpers ----

pub(crate) fn db_path(arg_db: &str) -> Result<PathBuf> {
    if !arg_db.is_empty() {
        return Ok(PathBuf::from(arg_db));
    }
    Ok(db::central_path())
}

/// Open the central db with the binding guard: data paths that must not run
/// against a contradicting stamp.
pub(crate) async fn open(arg_db: &str) -> Result<turso::Connection> {
    let path = db_path(arg_db)?;
    let conn = db::open_central(&path).await?;
    Ok(conn)
}

/// Open for diagnostics/maintenance/repair: no binding guard. These commands
/// must work while the db's stamp contradicts the config — that state is
/// exactly when a user reaches for `doctor`, `query`, `forget` or `gc`.
/// They never mix vector spaces; the guard's job is to stop data paths.
pub(crate) async fn open_diag(arg_db: &str) -> Result<turso::Connection> {
    let path = db_path(arg_db)?;
    let conn = db::open_unbound(&path).await?;
    Ok(conn)
}

pub(crate) fn cwd() -> PathBuf {
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

/// Record a freshly-written vector in the embedding sidecar (provenance +
/// the promote fast path for provider switches). Best-effort: a missing
/// sidecar must not fail the write that already succeeded.
pub(crate) async fn record_vec(conn: &turso::Connection, entity: &str, row_id: i64, embedding_json: &str) {
    crate::sidecar::record_best_effort(conn, entity, row_id, embedding_json).await;
}

// ---- the flag parser ----
//
// Three entry points, split by what the caller passes:
//
//   parse()       strict — unknown `--flag` is a hard error, `--` ends flags.
//                 The default for every command.
//   parse_sql()   for `query`: the SQL may contain any token, including
//                 `--` comment markers; only `--db` is consumed as a flag.
//   parse_free()  for commands whose payload is multi-word free text
//                 (store, search, remember, recall, ctx, skill add, ...):
//                 flags are still strict, but after `--` (or a non-flag
//                 token) EVERYTHING goes to the payload.

/// Typed flag parser: every command's flags in one struct; positional args
/// land in `positional`. Hand-rolled to keep the binary dependency-free.
pub(crate) struct Flags {
    pub k: usize,
    pub max_d: f64,
    pub kind: String,
    pub title: String,
    pub body: String,
    pub evidence: String,
    pub status: String,
    pub project: String,
    pub tags: String,
    pub source: String,
    pub category: String,
    pub priority: i64,
    pub id: i64,
    pub superseded_by: i64,
    pub hook: bool,
    pub db: String,
    pub tasks: usize,
    pub entries: usize,
    pub root: String,
    pub file: String,
    pub changed: bool,
    pub yes: bool,
    pub name: String,
    pub out: String,
    pub session: String,
    pub agent: String,
    // agents / evaluations
    pub rubric: String,
    pub model_hint: String,
    pub mode: String,
    pub permissions: String,
    pub max_steps: i64,
    pub global: bool,
    /// `agent render --format`: which harness's artifact to emit.
    pub format: String,
    pub subject: String,
    pub subject_ref: String,
    pub verdict: String,
    pub finding: String,
    /// `eval record --summary`: the free-text outcome of a run. Was missing
    /// from Flags entirely — the docs and usage promised it, the parser did
    /// not know it (it landed in positional and was dropped), and the summary
    /// column was filled from `--title` instead.
    pub summary: String,
    // gc (was raw-scanned in ops.rs)
    pub vacuum: bool,
    pub prune_days: Option<i64>,
    pub positional: Vec<String>,
}

fn default_flags() -> Flags {
    Flags {
        k: 5, max_d: 2.0, kind: "".into(), title: "".into(), body: "".into(),
        evidence: "".into(), status: "".into(), project: "".into(), tags: "".into(),
        source: "".into(), category: "".into(), priority: 0, id: 0, superseded_by: 0,
        hook: false, db: "".into(), tasks: 5, entries: 5, root: "".into(), file: "".into(), changed: false, yes: false, name: "".into(), out: "".into(), session: "".into(), agent: "".into(),
        rubric: "".into(), model_hint: "".into(), mode: "".into(), permissions: "".into(), max_steps: 0, global: false, format: "".into(),
        subject: "".into(), subject_ref: "".into(), verdict: "".into(), finding: "".into(), summary: "".into(),
        vacuum: false, prune_days: None, positional: Vec::new(),
    }
}

/// The strict flag scan. `mode` decides what happens to tokens that are not
/// recognized flags:
///   Strict — hard error (`unknown flag`), so a typo can never be silently
///            ignored. This is the fix for the data-corruption defect: a
///            misspelled `--titel` used to land in `positional` and be
///            swallowed by the command's content.
///   Free   — the token ends flag parsing; it and everything after it goes
///            to `positional`. For commands whose payload is multi-word text.
fn scan(
    args: &[String],
    mode: Mode,
) -> Result<Flags, String> {
    let mut f = default_flags();
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "--" {
            f.positional.extend(args[i + 1..].iter().cloned());
            break;
        }
        if !a.starts_with("--") {
            // A bare token: for the free-text modes this is where the payload
            // starts; for strict commands it is a positional argument (id,
            // store name, ...).
            match mode {
                Mode::Strict => f.positional.push(a.to_string()),
                Mode::Free => {
                    f.positional.extend(args[i..].iter().cloned());
                    break;
                }
            }
            i += 1;
            continue;
        }
        // Take the value for a flag that requires one.
        let take = |n: usize| -> Result<String, String> {
            args.get(i + n)
                .cloned()
                .ok_or_else(|| format!("{a} requires a value"))
        };
        match a {
            "--k" => { f.k = take(1)?.parse().map_err(|_| format!("--k needs a number, got {:?}", args[i + 1]))?; i += 2; }
            "--max-d" => { f.max_d = take(1)?.parse().map_err(|_| format!("--max-d needs a number, got {:?}", args[i + 1]))?; i += 2; }
            "--kind" => { f.kind = take(1)?; i += 2; }
            "--title" => { f.title = take(1)?; i += 2; }
            "--body" => { f.body = take(1)?; i += 2; }
            "--evidence" => { f.evidence = take(1)?; i += 2; }
            "--status" => { f.status = take(1)?; i += 2; }
            "--project" => { f.project = take(1)?; i += 2; }
            "--tags" => { f.tags = take(1)?; i += 2; }
            "--tag" => { f.tags = take(1)?; i += 2; }
            "--source" => { f.source = take(1)?; i += 2; }
            "--category" => { f.category = take(1)?; i += 2; }
            "--priority" => { f.priority = take(1)?.parse().map_err(|_| format!("--priority needs a number, got {:?}", args[i + 1]))?; i += 2; }
            "--id" => { f.id = take(1)?.parse().map_err(|_| format!("--id needs a number, got {:?}", args[i + 1]))?; i += 2; }
            "--superseded-by" => { f.superseded_by = take(1)?.parse().map_err(|_| format!("--superseded-by needs a number, got {:?}", args[i + 1]))?; i += 2; }
            "--hook" => { f.hook = true; i += 1; }
            "--db" => { f.db = take(1)?; i += 2; }
            "--tasks" => { f.tasks = take(1)?.parse().map_err(|_| format!("--tasks needs a number, got {:?}", args[i + 1]))?; i += 2; }
            "--entries" => { f.entries = take(1)?.parse().map_err(|_| format!("--entries needs a number, got {:?}", args[i + 1]))?; i += 2; }
            "--root" => { f.root = take(1)?; i += 2; }
            "--file" => { f.file = take(1)?; i += 2; }
            "--changed" => { f.changed = true; i += 1; }
            "--name" => { f.name = take(1)?; i += 2; }
            "--out" => { f.out = take(1)?; i += 2; }
            "--session" => { f.session = take(1)?; i += 2; }
            "--agent" => { f.agent = take(1)?; i += 2; }
            "--rubric" => { f.rubric = take(1)?; i += 2; }
            "--model-hint" => { f.model_hint = take(1)?; i += 2; }
            "--mode" => { f.mode = take(1)?; i += 2; }
            "--permissions" => { f.permissions = take(1)?; i += 2; }
            "--format" => { f.format = take(1)?; i += 2; }
            "--max-steps" => { f.max_steps = take(1)?.parse().map_err(|_| format!("--max-steps needs a number, got {:?}", args[i + 1]))?; i += 2; }
            "--global" => { f.global = true; i += 1; }
            "--subject" => { f.subject = take(1)?; i += 2; }
            "--subject-ref" => { f.subject_ref = take(1)?; i += 2; }
            "--verdict" => { f.verdict = take(1)?; i += 2; }
            "--finding" => { f.finding = take(1)?; i += 2; }
            "--summary" => { f.summary = take(1)?; i += 2; }
            "--yes" => { f.yes = true; i += 1; }
            "--vacuum" => { f.vacuum = true; i += 1; }
            "--prune-days" => { f.prune_days = Some(take(1)?.parse().map_err(|_| format!("--prune-days needs a number, got {:?}", args[i + 1]))?); i += 2; }
            "--workers" => {
                // Accepted for forward compatibility; parallel embedding is not
                // wired yet (embed is synchronous in-process). Parsed and ignored
                // so documented invocations don't error.
                let _ = args.get(i + 1);
                i += 2;
            }
            other => {
                // Unknown flag: hard error in BOTH modes. Free mode only
                // relaxes bare (non-flag) tokens; a typo'd `--titel` is the
                // exact defect this guards — silently landing it in the
                // payload instead of failing.
                return Err(format!("unknown flag {other:?}"));
            }
        }
    }
    Ok(f)
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Strict,
    Free,
}

/// Strict parse: unknown `--flag` is a hard error. The default for commands
/// that take positional ids/names (task done <id>, forget <store>, ...).
pub(crate) fn parse(args: &[String]) -> Result<Flags, String> {
    scan(args, Mode::Strict)
}

/// Free-text parse: strict flags, but the first non-flag token (or `--`)
/// starts a payload that swallows everything after it. For commands whose
/// content is multi-word prose (store, search, recall, ctx, skill add, ...).
pub(crate) fn parse_free(args: &[String]) -> Result<Flags, String> {
    scan(args, Mode::Free)
}

/// SQL parse: the SQL itself may contain any token — `--` is a comment
/// marker inside SQL, `-1` is a negative number — so only `--db` is consumed
/// as a flag; everything else is the SQL text.
pub(crate) fn parse_sql(args: &[String]) -> Result<Flags, String> {
    let mut f = default_flags();
    let mut sql: Vec<String> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        if args[i] == "--db" {
            match args.get(i + 1) {
                Some(v) => { f.db = v.clone(); i += 2; }
                None => return Err("--db requires a value".into()),
            }
            continue;
        }
        sql.push(args[i].clone());
        i += 1;
    }
    f.positional = sql;
    Ok(f)
}