// matcha: thin binary over the lib.

use std::process::exit;

use matcha::cli_meta;
use matcha::commands;
use matcha::hook::turn_end;
use matcha::import;
use matcha::mcp;

const VERSION: &str = env!("CARGO_PKG_VERSION");

// The usage text is generated from the command metadata in cli_meta.rs — the
// single source of truth. Do not hand-edit a copy of it here.

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        eprint!("{}", cli_meta::usage());
        exit(2);
    }
    let rt = match tokio::runtime::Builder::new_current_thread().enable_time().build() {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("error: cannot start runtime: {e}");
            exit(1);
        }
    };
    // A panic inside the runtime must not become a bare abort with a Rust
    // backtrace as the only output. Two reasons this matters more here than in
    // most CLIs:
    //
    //   - The runtime is current-thread, so a panic unwinds straight out of
    //     `block_on` and takes the process with it. Nothing else in the call
    //     stack can observe it.
    //   - matcha is called BY OTHER PROGRAMS. Hooks fire it, agents fire it, and
    //     a hook that sees a panic message learns nothing about whether a write
    //     landed. Exit code 1 with one clear line is a contract; a panic is not.
    //
    // This is a safety net, not error handling. The known panic (turso asserting
    // on a corrupt coordination file) is prevented upstream in db.rs by
    // validating the `-tshm` before opening; this catches whatever that misses.
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| rt.block_on(run(args))));
    if let Err(payload) = result {
        let mut msg = String::from("internal error: matcha panicked");
        if let Some(s) = payload.downcast_ref::<&str>() {
            msg.push_str(": ");
            msg.push_str(s);
        } else if let Some(s) = payload.downcast_ref::<String>() {
            msg.push_str(": ");
            msg.push_str(s);
        }
        // One line, on stderr, no backtrace. The backtrace stays available via
        // RUST_BACKTRACE=1 because the panic hook still ran.
        eprintln!("error: {msg}");
        eprintln!("       (set RUST_BACKTRACE=1 for details)");
        exit(1);
    }
}

async fn run(args: Vec<String>) {
    let cmd = args[0].as_str();
    let rest = &args[1..];
    let mut err: Option<anyhow::Error> = None;
    match cmd {
        "init" => err = commands::init(rest).await,
        "doctor" => err = commands::doctor(rest).await,
        "store" => err = commands::store(rest).await,
        "search" => err = commands::search(rest).await,
        "remember" => err = commands::remember(rest).await,
        "recall" => err = commands::recall(rest).await,
        "finding" => err = commands::finding_dispatch(rest).await,
        "skill" => err = commands::skill_dispatch(rest).await,
        "agent" => err = commands::agent_dispatch(rest).await,
        "eval" => err = commands::eval_dispatch(rest).await,
        "task" => err = commands::task(rest).await,
        "index" => err = commands::index(rest).await,
        "where" => err = commands::r#where(rest).await,
        "reset" => err = commands::reset(rest).await,
        "ctx" => err = commands::ctx(rest).await,
        "page" => err = commands::page(rest).await,
        "session-start" => err = commands::session_start(rest).await,
        "status" => err = commands::status(rest).await,
        "backfill" => err = commands::backfill(rest).await,
        "re-embed" => err = commands::re_embed(rest).await,
        "gc" => err = commands::gc(rest).await,
        "forget" => err = commands::forget(rest).await,
        "import" => {
            if let Err(e) = import::dispatch(rest).await {
                err = Some(e);
            }
        }
        "capsule" => err = commands::capsule_dispatch(rest).await,
        "mcp" => {
            if let Err(e) = mcp::run(rest).await {
                err = Some(e);
            }
        }
        "query" => err = commands::query(rest).await,
        "turn-end" => {
            err = turn_end(rest).await; // never blocks
        }
        "version" | "--version" | "-v" => println!("matcha {VERSION}"),
        "help" | "-h" | "--help" => println!("{}", cli_meta::usage()),
        other => err = Some(anyhow::anyhow!("unknown command {other:?}\n{}", cli_meta::usage())),
    }
    if let Some(e) = err {
        eprintln!("error: {e}");
        exit(1);
    }
}
