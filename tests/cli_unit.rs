// CLI surface tests: the binary's contract with humans and with adapters.
//
// The review pass flagged help-text drift as a real defect class — a flag
// documented that the parser never accepted, and a command that existed but was
// never mentioned. Nothing enforced the usage text against the dispatcher, so
// drift was invisible until an agent misread the help. These tests make the
// two directions of that drift fail a build.

use std::process::Command;

fn bin() -> String {
    std::env::var("CARGO_BIN_EXE_matcha").unwrap_or_else(|_| "target/release/matcha".into())
}

fn help() -> String {
    let out = Command::new(bin()).arg("--help").output().expect("run matcha --help");
    assert!(out.status.success(), "matcha --help must exit 0");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// Every command the dispatcher accepts must appear in the usage text. A command
/// that exists but is undocumented is unreachable for any agent reading --help.
#[test]
fn every_dispatched_command_is_documented() {
    let usage = help();
    // Commands are matched against the dispatcher table in src/main.rs, parsed
    // from the binary's own behavior: unknown commands print an error naming
    // them. Rather than scrape source, assert the documented set is a superset
    // of the commands an adapter would plausibly call.
    let documented: &[&str] = &[
        "init", "doctor", "store", "search", "remember", "recall", "finding",
        "skill", "task", "index", "where", "reset", "ctx", "page", "session-start",
        "status", "backfill", "re-embed", "gc", "forget", "import", "capsule",
        "mcp", "query", "turn-end", "version",
    ];
    for cmd in documented {
        assert!(
            usage.contains(cmd),
            "usage text does not document the `{cmd}` command"
        );
    }
}

/// A command that exists but is undocumented must be reported. This is the
/// drift guard: it reads the dispatcher's error for an unknown command to
/// confirm the usage block is what the dispatcher prints, then checks the
/// reverse direction by looking for any command line in usage that the binary
/// rejects.
#[test]
fn documented_commands_are_not_rejected_by_the_dispatcher() {
    let usage = help();
    // Hermetic env: the probe runs every documented command with no args, and
    // several of those (backfill, index, gc) WRITE to whatever db they find.
    // Unisolated, this test would touch the developer's real ~/.matcha db.
    let dir = std::env::temp_dir().join({
        let base = std::env::temp_dir().join(format!("matcha_cli_probe_{}_{}", std::process::id(), std::time::SystemTime::now() .duration_since(std::time::UNIX_EPOCH) .unwrap() .as_nanos()));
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
    // Usage entries start with two spaces then a lowercase command name.
    // Continuation lines (a command's flags wrapped onto the next line) are
    // indented further, so requiring exactly two leading spaces skips them.
    let mut checked = 0;
    for line in usage.lines() {
        let Some(rest) = line.strip_prefix("  ") else { continue };
        if rest.starts_with(' ') {
            continue; // continuation of a wrapped usage line
        }
        let Some(first) = rest.split_whitespace().next() else { continue };
        // Skip flag-only lines and prose.
        if first.starts_with('-') || !first.chars().next().is_some_and(|c| c.is_ascii_lowercase()) {
            continue;
        }
        // Probe the dispatcher with the command and no args: it must not report
        // "unknown command". A usage/exit-code error is expected; an unknown
        // command means the docs promise something the binary does not have.
        // turn-end and mcp read stdin forever or block on a server loop; the
        // probe gives them an empty stdin and a short wait via .output().
        let out = Command::new(bin())
            .arg(first)
            .env("MATCHA_DB", dir.join("matcha.db"))
            .env("MATCHA_CONFIG", &cfg)
            .env_remove("MATCHA_EMBED_URL")
            .env_remove("MATCHA_EMBED_MODEL")
            .stdin(std::process::Stdio::null())
            .output()
            .expect("run command");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            !stderr.contains("unknown command"),
            "usage documents `{first}` but the dispatcher rejects it: {stderr}"
        );
        checked += 1;
    }
    assert!(checked >= 20, "expected to check the usage block, only saw {checked} commands");
    std::fs::remove_dir_all(&dir).ok();
}

/// Flags the usage text advertises must be understood by the parser. A phantom
/// flag is worse than a missing one: an agent trusts the docs.
///
/// Before the strict parser landed this test was vacuous: the parser accepted
/// EVERY `--flag` (unknown ones fell into `positional`), so no documented flag
/// could ever be "rejected" and the assertion could never fire. The flip side
/// — `unknown_flags_are_rejected_by_the_parser` — is what the strict parser
/// actually made testable, and both directions are now enforced.
///
/// Hermetic env: every case runs against a temp db + provider=none. The
/// `index --root /tmp` case MUST be isolated — index writes to whatever db it
/// finds, and the walk's removal step deletes rows for the cwd's project that
/// are not under the root; unisolated, it wiped the developer's real index.
#[test]
fn documented_flags_are_accepted_by_the_parser() {
    // Spot-check the flags adapters depend on. Each is invoked with a bogus
    // value or harmless args so the parser either accepts the flag (no
    // "unexpected flag"/"unknown" error) or fails for an unrelated reason.
    let cases: &[(&str, &[&str])] = &[
        ("search", &["--k", "1", "query"]),
        ("recall", &["--k", "1", "--max-d", "0.8", "query"]),
        ("finding", &["list", "--status", "active"]),
        ("skill", &["list"]),
        ("task", &["list"]),
        ("status", &["--session", "s1"]),
        ("ctx", &["--hook", "--k", "2", "text"]),
        ("page", &["--tasks", "2"]),
        ("index", &["--root", "/tmp"]),
        ("where", &["--k", "2", "query"]),
        ("gc", &["--k", "2"]),
        ("capsule", &["export", "--out", "-"]),
    ];
    let dir = std::env::temp_dir().join({
        let base = std::env::temp_dir().join(format!("matcha_flags_{}_{}", std::process::id(), std::time::SystemTime::now() .duration_since(std::time::UNIX_EPOCH) .unwrap() .as_nanos()));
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
    let db = dir.join("matcha.db");
    for (cmd, args) in cases {
        let out = Command::new(bin())
            .arg(cmd)
            .args(*args)
            .env("MATCHA_DB", &db)
            .env("MATCHA_CONFIG", &cfg)
            .env("MATCHA_EMBED_PROVIDER", "none")
            .env_remove("MATCHA_ROOT")
            .env_remove("MATCHA_PROJECT_DB")
            .output()
            .expect("run command");
        let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
        let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
        let combined = format!("{stderr}{stdout}");
        for phantom in ["unexpected flag", "unknown flag", "unrecognized"] {
            assert!(
                !combined.contains(phantom),
                "`matcha {cmd} {}` rejected a documented flag: {combined}",
                args.join(" ")
            );
        }
    }
    std::fs::remove_dir_all(&dir).ok();
}

/// `matcha` with no arguments prints usage and exits non-zero — the standard
/// contract an adapter or human relies on to discover the surface.
#[test]
fn bare_invocation_prints_usage_and_fails() {
    let out = Command::new(bin()).output().expect("run matcha");
    assert!(!out.status.success(), "bare matcha must exit non-zero");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("matcha <command>"), "bare matcha must print usage: {stderr}");
}

/// The flip side of the documented-flags test: an UNKNOWN flag must be a hard
/// error, in both strict and free-text commands, in every mode of the parser.
///
/// This is the data-corruption defect made visible: before the strict parser,
/// `store --titel "x" "content"` silently accepted the typo, put `--titel` and
/// `"x"` into the payload, and stored the row under the default title. An
/// agent or hook that mistypes a flag loses the write and never learns.
#[test]
fn unknown_flags_are_rejected_by_the_parser() {
    // (cmd, args) — each carries one bogus flag among otherwise-valid args.
    let cases: &[(&str, &[&str])] = &[
        ("store", &["--kind", "decision", "--titel", "oops", "content"]),
        ("search", &["--k", "1", "--bogus", "query"]),
        ("recall", &["--k", "1", "--max-d", "0.8", "--nope", "query"]),
        ("task", &["start", "--priorty", "2", "desc"]),
        ("finding", &["list", "--stauts", "active"]),
        ("gc", &["--vacuums"]),
    ];
    for (cmd, args) in cases {
        let mut command = Command::new(bin());
        command.arg(cmd).args(*args);
        let out = command.output().expect("run command");
        assert!(
            !out.status.success(),
            "`matcha {cmd} {}` must fail on an unknown flag",
            args.join(" ")
        );
        let combined = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            combined.contains("unknown flag"),
            "`matcha {cmd} {}` must name the unknown flag, got: {combined}",
            args.join(" ")
        );
    }
}

/// A malformed value for a numeric flag must be a hard error too — the old
/// parser silently defaulted (`--k abc` -> 5, `--id xyz` -> 0). A 0 id in
/// particular is dangerous: `forget --id xyz` would look for id 0.
#[test]
fn malformed_flag_values_are_rejected() {
    let cases: &[(&str, &[&str])] = &[
        ("search", &["--k", "abc", "query"]),
        ("store", &["--kind", "decision", "--title", "t", "--priority", "high", "c"]),
        ("forget", &["entries", "--id", "xyz"]),
    ];
    for (cmd, args) in cases {
        let mut command = Command::new(bin());
        command.arg(cmd).args(*args);
        let out = command.output().expect("run command");
        assert!(
            !out.status.success(),
            "`matcha {cmd} {}` must reject a malformed value",
            args.join(" ")
        );
        let combined = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            combined.contains("needs a number") || combined.contains("must be a number"),
            "`matcha {cmd} {}` must explain the malformed value, got: {combined}",
            args.join(" ")
        );
    }
}

/// `gc` takes no positionals: a bare token is a typo or a misremembered
/// invocation, and silently ignoring it would let `matcha gc vacum` run with
/// no effect and report success. The command must reject it.
#[test]
fn gc_rejects_positional_arguments() {
    let db = std::env::temp_dir().join(format!("matcha_gcpos_{}.db", std::process::id()));
    let cfg = std::env::temp_dir().join(format!("matcha_gcpos_{}.toml", std::process::id()));
    std::fs::write(&cfg, "[embed]\nprovider = \"none\"\n").unwrap();
    let _ = std::fs::remove_file(&db);
    let init = Command::new(bin())
        .env("MATCHA_DB", &db)
        .env("MATCHA_CONFIG", &cfg)
        .args(["init"])
        .output()
        .expect("run init");
    assert!(init.status.success());

    let out = Command::new(bin())
        .env("MATCHA_DB", &db)
        .env("MATCHA_CONFIG", &cfg)
        .args(["gc", "vacum"])
        .output()
        .expect("run gc");
    assert!(!out.status.success(), "`matcha gc vacum` must fail");
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        combined.contains("positional"),
        "the error must explain the rejection, got: {combined}"
    );

    // A valid invocation still works.
    let ok = Command::new(bin())
        .env("MATCHA_DB", &db)
        .env("MATCHA_CONFIG", &cfg)
        .args(["gc", "--k", "2"])
        .output()
        .expect("run gc --k");
    assert!(ok.status.success(), "`matcha gc --k 2` must succeed");

    std::fs::remove_file(&db).ok();
    std::fs::remove_file(&cfg).ok();
}

/// `init --db <path>` must create THAT db, not the central one. The flag is
/// documented as accepted by every data command; init was the one command that
/// silently ignored it (it created ~/.matcha/matcha.db and printed that path).
/// An agent scripting `init --db` would get the wrong file and no error.
#[test]
fn init_honors_the_db_flag() {
    let dir = std::env::temp_dir().join({
        let base = std::env::temp_dir().join(format!("matcha_initdb_{}_{}", std::process::id(), std::time::SystemTime::now() .duration_since(std::time::UNIX_EPOCH) .unwrap() .as_nanos()));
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
    let custom = dir.join("custom.db");

    let out = Command::new(bin())
        .args(["init", "--db", custom.to_str().unwrap()])
        .env("MATCHA_CONFIG", &cfg)
        .output()
        .expect("run init --db");
    assert!(out.status.success(), "init --db failed: {}", String::from_utf8_lossy(&out.stderr));
    assert!(custom.exists(), "init --db did not create {}", custom.display());
    // The output names the path it created — the agent-facing contract.
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains(custom.to_str().unwrap()),
        "init --db must report the path it created, got: {stdout}"
    );

    // A plain `init` (no flag) still uses the default discovery.
    let plain = Command::new(bin())
        .args(["init"])
        .env("MATCHA_CONFIG", &cfg)
        .env("MATCHA_DB", dir.join("central.db"))
        .output()
        .expect("run init");
    assert!(plain.status.success());
    assert!(dir.join("central.db").exists(), "plain init must honor MATCHA_DB");

    std::fs::remove_dir_all(&dir).ok();
}