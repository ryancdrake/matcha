// CLI metadata contract tests.
//
// cli_meta.rs is the single source of truth for the command surface: USAGE is
// rendered from CMDS, and these tests bind that table to the binary that
// actually runs. Three directions of drift fail here:
//
//   1. usage documents a command the dispatcher rejects (phantom) — or the
//      dispatcher answers a command usage never mentions (undocumented).
//   2. usage documents a flag the parser rejects (phantom flag).
//   3. the binary's real output diverges from the rendered table (the binary
//      carries its own copy of the help text again).
//
// Plus the doc-side direction: README's command table must list every command
// the dispatcher has.

use std::process::{Command, Stdio};

fn bin() -> String {
    std::env::var("CARGO_BIN_EXE_matcha").unwrap_or_else(|_| "target/release/matcha".into())
}

/// The help text the binary actually prints.
fn help() -> String {
    let out = Command::new(bin()).arg("--help").output().expect("run matcha --help");
    assert!(out.status.success(), "matcha --help must exit 0");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// Every `--flag` mentioned anywhere in a usage text, in order, deduplicated.
/// Optional flags appear bracketed (`[--k 5]`), so brackets and trailing
/// punctuation are trimmed from BOTH ends — stripping only the trailing `]`
/// leaves `[--k`, which never starts with `--` and silently skips every
/// optional flag (the vacuous-test bug this fix exists for).
fn flags_in(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for word in text.split_whitespace() {
        let w = word.trim_matches(['[', ']', ',', '.', '(', ')']);
        if w.starts_with("--") && w.len() > 2 && !out.contains(&w.to_string()) {
            out.push(w.to_string());
        }
    }
    out
}

/// Commands the dispatcher answers (the run() match table in main.rs). The
/// list is the contract between the binary and every adapter that drives it;
/// it is asserted against the usage text below, not trusted.
const DISPATCHED: &[&str] = &[
    "init", "doctor", "store", "search", "remember", "recall", "finding", "skill",
    "agent", "eval", "task", "index", "where", "reset", "ctx", "page", "session-start",
    "status", "backfill", "re-embed", "gc", "forget", "import", "capsule", "mcp",
    "query", "turn-end", "version", "help",
];

/// A hermetic environment: temp dir, provider=none, no inherited embedding
/// config. Every probe runs in it so no test can touch a real db.
struct Hermetic {
    dir: std::path::PathBuf,
}

impl Hermetic {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join({
        let base = std::env::temp_dir().join(format!("matcha_meta_{}_{}_{tag}", std::process::id(), std::time::SystemTime::now() .duration_since(std::time::UNIX_EPOCH) .unwrap() .as_nanos()));
        let mut dir = base.clone();
        let mut attempt = 0u32;
        loop {
            match std::fs::create_dir(&dir) {
                Ok(_) => break,
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && attempt < 100 => {
                    attempt += 1;
                    dir = format!("{}_{}", base.display(), attempt).into();
                }
                Err(e) => panic!("create temp dir {}: {}", dir.display(), e),
            }
        }
        dir
    });
        let cfg = dir.join("config.toml");
        std::fs::write(&cfg, "[embed]\nprovider = \"none\"\n").unwrap();
        Self { dir }
    }
    fn cfg(&self) -> std::path::PathBuf {
        self.dir.join("config.toml")
    }
    fn db(&self) -> std::path::PathBuf {
        self.dir.join("matcha.db")
    }
}

impl Drop for Hermetic {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.dir).ok();
    }
}

fn probe(cmd: &str, h: &Hermetic) -> std::process::Output {
    Command::new(bin())
        .arg(cmd)
        .env("MATCHA_DB", h.db())
        .env("MATCHA_CONFIG", h.cfg())
        .env_remove("MATCHA_EMBED_URL")
        .env_remove("MATCHA_EMBED_MODEL")
        .stdin(Stdio::null())
        .output()
        .expect("run command")
}

/// Direction 1: every dispatched command must be documented in the usage text,
/// and every documented command must be dispatched.
#[test]
fn usage_and_dispatcher_agree() {
    let usage = help();
    let documented: Vec<&str> = DISPATCHED
        .iter()
        .copied()
        .filter(|c| usage.contains(c))
        .collect();
    let missing: Vec<&&str> = DISPATCHED.iter().filter(|c| !usage.contains(**c)).collect();
    assert!(
        missing.is_empty(),
        "the dispatcher answers {missing:?} but usage does not document them"
    );
    assert!(
        documented.len() >= 25,
        "suspiciously few documented commands ({}); the usage format must have changed",
        documented.len()
    );

    // Reverse: every two-space-indented lowercase command line in usage must be
    // dispatched. Continuation lines are indented further and skipped.
    let h = Hermetic::new("dispatch");
    let mut checked = 0;
    for line in usage.lines() {
        let Some(rest) = line.strip_prefix("  ") else { continue };
        if rest.starts_with(' ') {
            continue; // continuation of a wrapped usage line
        }
        let Some(first) = rest.split_whitespace().next() else { continue };
        if first.starts_with('-') || !first.chars().next().is_some_and(|c| c.is_ascii_lowercase()) {
            continue;
        }
        let out = probe(first, &h);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            !stderr.contains("unknown command"),
            "usage documents `{first}` but the dispatcher rejects it: {stderr}"
        );
        checked += 1;
    }
    assert!(checked >= 20, "expected to probe the usage block, only saw {checked} commands");
}

/// Direction 2: every flag usage documents must be accepted by the parser, on
/// the command that documents it. A phantom flag is the `--summary` defect
/// class: an agent trusts the docs, the write fails (or worse, lands wrong).
///
/// The probe runs each flag-bearing command with the flag and a harmless
/// value, and asserts the parser did not reject the flag. Commands that need
/// more context to run (a db, a payload) are fine to fail on OTHER grounds —
/// only "unknown flag" is a failure here.
#[test]
fn documented_flags_are_accepted_by_the_parser() {
    let usage = help();
    let h = Hermetic::new("flags");

    // (command, flag) pairs derived from the usage text itself: for every
    // command line in usage, every flag it mentions is probed on that command.
    // A `|` in a subcommand (eval start|run) means both alternatives are
    // valid; each is probed separately so the line's flags are not skipped.
    let mut probes: Vec<(String, String)> = Vec::new();
    for line in usage.lines() {
        let Some(rest) = line.strip_prefix("  ") else { continue };
        if rest.starts_with(' ') {
            continue; // continuation line
        }
        let words: Vec<&str> = rest.split_whitespace().collect();
        let Some(first) = words.first() else { continue };
        if !first.chars().next().is_some_and(|c| c.is_ascii_lowercase()) {
            continue;
        }
        // Subcommand families (finding/skill/agent/eval/task/capsule/import):
        // the second word is the subcommand, and flags belong to it.
        let (cmds, args): (Vec<String>, Vec<&str>) = match *first {
            "finding" | "skill" | "agent" | "eval" | "task" | "capsule" | "import" => {
                let sub = words.get(1).copied().unwrap_or("");
                if sub.is_empty() || sub.starts_with('-') || sub.starts_with('<') {
                    continue;
                }
                // `start|run` documents two valid subcommands; probe each.
                let subs: Vec<String> = sub
                    .split('|')
                    .map(|s| format!("{first} {s}"))
                    .collect();
                (subs, words[2..].to_vec())
            }
            other => (vec![other.to_string()], words[1..].to_vec()),
        };
        for flag in flags_in(&args.join(" ")) {
            for cmd in &cmds {
                probes.push((cmd.clone(), flag.clone()));
            }
        }
    }
    assert!(
        probes.len() >= 20,
        "only {} flag probes parsed from usage; the format must have changed",
        probes.len()
    );

    // Batch per command: one invocation per command carrying ALL of its
    // documented flags (value flags get an explicit value so no flag token is
    // ever consumed as another's value). The parser reports the first unknown
    // flag by name, so a single run per command is enough to catch any phantom.
    // Hermetic env + null stdin keep every probe from touching a real db or
    // blocking on a server; only "unknown flag" is a failure here — a command
    // failing for any other reason (missing payload, no db) means the parser
    // accepted the flag, which is what this test measures.
    let bools = ["--yes", "--vacuum", "--hook", "--global", "--dry-run", "--no-pages"];
    let mut by_cmd: Vec<(String, Vec<String>)> = Vec::new();
    for (cmd, flag) in &probes {
        match by_cmd.iter_mut().find(|(c, _)| c == cmd) {
            Some((_, flags)) => {
                if !flags.contains(flag) {
                    flags.push(flag.clone());
                }
            }
            None => by_cmd.push((cmd.clone(), vec![flag.clone()])),
        }
    }

    let mut rejected = Vec::new();
    for (cmd, flags) in &by_cmd {
        let mut args: Vec<String> = Vec::new();
        for flag in flags {
            args.push(flag.clone());
            if !bools.contains(&flag.as_str()) {
                args.push("1".to_string());
            }
        }
        // `--out` is a FILE path, not a db path: a probe value of "1" would
        // write a capsule (or a rendered skill) into the repo root. Redirect it
        // to stdout ("-") and run every probe in the hermetic dir as cwd, so no
        // probe can create a file outside the temp dir no matter what it does.
        if let Some(pos) = args.iter().position(|a| a == "--out") {
            args[pos + 1] = "-".to_string();
        }
        let mut command = Command::new(bin());
        command.arg(cmd).args(args);
        let out = command
            .current_dir(&h.dir)
            .env("MATCHA_DB", h.db())
            .env("MATCHA_CONFIG", h.cfg())
            .env_remove("MATCHA_EMBED_URL")
            .env_remove("MATCHA_EMBED_MODEL")
            .stdin(Stdio::null())
            .output()
            .expect("run command");
        let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
        if stderr.contains("unknown flag") {
            rejected.push(format!("matcha {cmd}: {stderr}"));
        }
    }
    assert!(
        rejected.is_empty(),
        "usage documents flags the parser rejects:\n  {}",
        rejected.join("\n  ")
    );
}

/// Direction 3: the binary prints exactly what the metadata renders. This is
/// the guard against the binary growing a second copy of the help text — the
/// failure mode cli_meta exists to prevent.
#[test]
fn binary_prints_the_rendered_usage() {
    let rendered = matcha::cli_meta::usage();
    let printed = help();
    assert_eq!(
        printed.trim_end(),
        rendered.trim_end(),
        "the binary's --help output diverges from matcha::cli_meta::usage(); \
         main.rs must print the generated text, not a hand-written copy"
    );

    // The same text on the two other paths that print it: bare invocation
    // (stderr, exit 2) and the unknown-command error.
    let bare = Command::new(bin()).output().expect("run bare matcha");
    assert!(!bare.status.success(), "bare matcha must exit non-zero");
    let bare_err = String::from_utf8_lossy(&bare.stderr);
    assert_eq!(
        bare_err.trim_end(),
        rendered.trim_end(),
        "bare matcha must print the rendered usage"
    );

    let unknown = Command::new(bin())
        .arg("not-a-command")
        .output()
        .expect("run unknown command");
    assert!(!unknown.status.success());
    let unknown_err = String::from_utf8_lossy(&unknown.stderr);
    assert!(
        unknown_err.contains(&format!("unknown command \"not-a-command\"\n{rendered}")),
        "the unknown-command error must embed the rendered usage"
    );
}

/// README's command table must list every command the dispatcher answers.
///
/// The table is grouped prose (`matcha finding …`, `matcha skill …`), so the
/// check is per dispatched command: each must appear in the table's first
/// column as `matcha <cmd>`. A command missing from the table is unreachable
/// for a reader who never opens --help.
#[test]
fn readme_table_lists_every_command() {
    let readme = std::fs::read_to_string("README.md").expect("read README.md");
    let mut in_table = false;
    let mut listed: Vec<String> = Vec::new();
    for line in readme.lines() {
        if line.starts_with("## What's in the box") {
            in_table = true;
            continue;
        }
        if in_table && line.starts_with("## ") {
            break;
        }
        if !in_table || !line.trim_start().starts_with('|') {
            continue;
        }
        let cells: Vec<&str> = line.trim().trim_matches('|').split('|').map(str::trim).collect();
        let Some(first) = cells.first().copied() else { continue };
        let name = first.trim_matches('`');
        if let Some(cmd) = name.strip_prefix("matcha ") {
            // Grouped rows read `matcha finding …` or `matcha index/where` or
            // `matcha backfill/re-embed/gc/forget/reset/query`; every command
            // in the cell is listed, not just the first.
            for part in cmd.split_whitespace() {
                for tok in part.split(['…', '/']) {
                    let tok = tok.trim();
                    if !tok.is_empty() && !listed.contains(&tok.to_string()) {
                        listed.push(tok.to_string());
                    }
                }
            }
        }
    }
    assert!(
        listed.len() >= 12,
        "only {} commands parsed from the README table; the format must have changed",
        listed.len()
    );

    // Every dispatched command appears in the table, either as its own row or
    // inside a grouped row (`matcha index/where`, `matcha backfill/re-embed/
    // gc/forget/reset/query`). Grouped cells list every command they cover.
    // `help` and `version` are meta-commands, not features — the table
    // documents what matcha does, not how to ask it questions about itself.
    let mut missing = Vec::new();
    for cmd in DISPATCHED {
        if *cmd == "help" || *cmd == "version" {
            continue;
        }
        if !listed.contains(&cmd.to_string()) {
            missing.push(*cmd);
        }
    }
    assert!(
        missing.is_empty(),
        "README's command table does not list {missing:?}; \
         add them to ## What's in the box (grouped rows count)"
    );
}

/// The usage text must not document a flag that no command consumes. This is
/// the inverse of direction 2 and catches the mirror defect: a flag removed
/// from the parser but left in the table (the table is the docs; a stale row
/// is a phantom promise).
#[test]
fn no_documented_flag_is_orphaned() {
    // Every flag literal any parser knows, extracted from the source so the
    // test cannot drift from the parsers. ALL of src/ is scanned, not just
    // commands/mod.rs: `import hindsight` parses its own flags in
    // src/import/hindsight.rs, and a future command may do the same. The
    // pattern is a match-arm string literal ("--flag" => ...), which is how
    // every parser in the tree consumes a flag.
    let mut known: Vec<String> = Vec::new();
    let mut stack = vec![std::path::PathBuf::from("src")];
    while let Some(dir) = stack.pop() {
        let entries = std::fs::read_dir(&dir).unwrap_or_else(|e| panic!("read {}: {e}", dir.display()));
        for entry in entries {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            if path.extension().and_then(|e| e.to_str()) != Some("rs") {
                continue;
            }
            let src = std::fs::read_to_string(&path)
                .unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
            for line in src.lines() {
                let t = line.trim();
                if let Some(rest) = t.strip_prefix("\"--") {
                    if let Some(name) = rest.split('"').next() {
                        if !name.is_empty()
                            && name.chars().all(|c| c.is_ascii_lowercase() || c == '-')
                        {
                            let f = format!("--{name}");
                            if !known.contains(&f) {
                                known.push(f);
                            }
                        }
                    }
                }
            }
        }
    }
    assert!(
        known.len() >= 30,
        "only {} parser flags found across src/; the parser format changed?",
        known.len()
    );

    let usage = help();
    let documented = flags_in(&usage);
    let orphans: Vec<&String> = documented
        .iter()
        .filter(|f| !known.contains(f))
        .collect();
    assert!(
        orphans.is_empty(),
        "usage documents {orphans:?}, which no parser knows"
    );
}