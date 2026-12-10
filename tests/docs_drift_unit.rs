// Docs-drift guard: the reference docs must describe the db and the server the
// binary actually has.
//
// This exists because the docs rotted silently. schema.md documented 10 tables
// while the db had 14; mcp.md documented 3 tools while the binary exposed 6;
// erd.md never mentioned agents at all. Every one of those was true of the
// repo at some point and stopped being true without anything failing.
//
// The source of truth here is deliberately NOT the source code. Each check
// reads the artifact a reader actually consumes — a real db file created by a
// real `matcha init`, and the real tool list from the real MCP server — because
// parsing MIGRATIONS from src/db.rs would only prove the docs agree with the
// code, and the code could still be wrong. Tests elsewhere own that direction.
//
// The comparison is one-directional on purpose: undocumented is a bug,
// documented-and-absent is also a bug, but a doc may legitimately explain a
// table that is created elsewhere (row_vecs is seeded by the sidecar, not by
// `init`), so the second direction is checked against a fresh db rather than a
// whitelist.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn bin() -> String {
    std::env::var("CARGO_BIN_EXE_matcha").unwrap_or_else(|_| "target/release/matcha".into())
}

/// A fresh db from a fresh `init` — the same thing a new reader creates.
fn fresh_db(tag: &str) -> (PathBuf, PathBuf) {
    let dir = std::env::temp_dir().join({
        let base = std::env::temp_dir().join(format!("matcha_docs_{}_{}_{tag}", std::process::id(), std::time::SystemTime::now() .duration_since(std::time::UNIX_EPOCH) .unwrap() .as_nanos()));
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
    let status = Command::new(bin())
        .env("MATCHA_DB", &db)
        .env("MATCHA_CONFIG", &cfg)
        .args(["init"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("run init");
    assert!(status.success(), "matcha init failed for {tag}");
    (db, cfg)
}

/// Every user table in a db, in the order sqlite_master reports them.
fn real_tables(db: &Path) -> Vec<String> {
    let out = Command::new(bin())
        .env("MATCHA_DB", db)
        .args([
            "query",
            "SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name",
        ])
        .output()
        .expect("query sqlite_master");
    let text = String::from_utf8_lossy(&out.stdout);
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .filter(|l| *l != "name")
        .map(str::to_string)
        .collect()
}

/// The tool names the MCP server actually advertises.
fn real_tools(db: &Path, cfg: &Path) -> Vec<String> {
    let mut child = Command::new(bin())
        .env("MATCHA_DB", db)
        .env("MATCHA_CONFIG", cfg)
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn mcp");
    {
        let mut stdin = child.stdin.take().unwrap();
        writeln!(stdin, r#"{{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{{}}}}"#).unwrap();
    }
    let out = child.wait_with_output().expect("wait mcp");
    let text = String::from_utf8_lossy(&out.stdout);
    let line = text.lines().find(|l| l.trim().starts_with('{')).expect("a response line");
    let value: serde_json::Value = serde_json::from_str(line).expect("valid json");
    value["result"]["tools"]
        .as_array()
        .expect("result.tools is an array")
        .iter()
        .filter_map(|t| t["name"].as_str().map(str::to_string))
        .collect()
}

/// Section headings of a markdown file, as the bare title text.
fn headings(rel: &str) -> Vec<String> {
    let text = std::fs::read_to_string(rel).unwrap_or_else(|e| panic!("read {rel}: {e}"));
    text.lines()
        .filter(|l| l.starts_with('#'))
        .map(|l| l.trim_start_matches('#').trim().to_string())
        .collect()
}

/// The first column of a markdown table under `heading` — used to read the tool
/// table in mcp.md and the column table in schema.md without guessing at token
/// shapes. Returns the backticked name of each row, in order.
fn table_rows(rel: &str, heading: &str) -> Vec<String> {
    let text = std::fs::read_to_string(rel).unwrap_or_else(|e| panic!("read {rel}: {e}"));
    let mut out = Vec::new();
    let mut in_section = false;
    let mut seen_separator = false;
    for line in text.lines() {
        if line.starts_with('#') {
            // Any heading closes the section; only the exact one opens it.
            in_section = line.trim_start_matches('#').trim() == heading;
            seen_separator = false;
            continue;
        }
        // Blank lines stay inside the section — the table sits one below the
        // heading, and closing the section on the blank line parsed nothing.
        if line.trim().is_empty() {
            continue;
        }
        if !in_section || !line.trim_start().starts_with('|') {
            continue;
        }
        // Row shape: | `name` | description |
        let cells: Vec<&str> = line
            .trim()
            .trim_matches('|')
            .split('|')
            .map(str::trim)
            .collect();
        let Some(first) = cells.first().copied() else { continue };
        let name = first.trim_matches('`');
        // The separator row is the boundary: everything above it is the header,
        // whose first cell ("tool") is a bare identifier and would otherwise be
        // collected as a phantom tool the server never advertised.
        if name.chars().all(|c| c == '-' || c == ':') && !name.is_empty() {
            seen_separator = true;
            continue;
        }
        if !seen_separator {
            continue;
        }
        // Only bare identifiers are row names; a multi-word cell is prose.
        if name.is_empty()
            || name.contains(' ')
            || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        {
            continue;
        }
        if !out.contains(&name.to_string()) {
            out.push(name.to_string());
        }
    }
    out
}

/// Headings under `parent` (a `##`-level section) that document a table: the
/// heading names it and the section below it carries a `| column | type |`
/// table. Requiring the column table is what separates "documents a table" from
/// "mentions a table" — `### Indexes` lives inside `## Tables` but has no
/// column table, so it is prose, not a table section.
///
/// Written as a single pass over lines with explicit state, because the obvious
/// nested-walk version loops forever: when a subsection has no column table, the
/// inner scan stops at the *next heading* and the outer loop resumes at that
/// same heading, which never advances. A hang in a test is the worst failure
/// mode — it looks like a slow machine rather than a bug.
fn table_sections_under(rel: &str, parent: &str) -> Vec<String> {
    let text = std::fs::read_to_string(rel).unwrap_or_else(|e| panic!("read {rel}: {e}"));
    let lines: Vec<&str> = text.lines().collect();
    let mut out = Vec::new();
    let mut in_parent = false;
    // Name of the heading currently open, and whether its body has a column
    // table yet. Pushed only when the heading closes, so a table found after
    // the next heading starts cannot be attributed to this one.
    let mut open: Option<(String, bool)> = None;

    for line in &lines {
        // Count the leading '#' properly. `strip_prefix('#')` removes ONE hash,
        // so `line.len() - rest.len()` is always 1 no matter how deep the
        // heading is — which made every `##` look like `#` and the section never
        // opened at all.
        let hashes = line.len() - line.trim_start_matches('#').len();
        let heading = if hashes > 0 {
            Some((hashes, line[hashes..].trim().to_string()))
        } else {
            None
        };

        if let Some((level, title)) = heading {
            // Close any heading left open before this one.
            if let Some((name, has_columns)) = open.take() {
                if has_columns {
                    out.push(name);
                }
            }
            if level == 2 && title == parent {
                in_parent = true;
                continue;
            }
            if in_parent && level <= 2 {
                // A sibling `##` section ends the parent's scope.
                in_parent = false;
                continue;
            }
            if in_parent && level == 3 {
                open = Some((title, false));
            }
            continue;
        }

        if in_parent {
            if let Some((_, has_columns)) = open.as_mut() {
                if line.trim_start().starts_with("| column ") {
                    *has_columns = true;
                }
            }
        }
    }

    // The last open heading in the file, if any.
    if let Some((name, has_columns)) = open {
        if has_columns {
            out.push(name);
        }
    }
    out
}

/// schema.md must document every table a fresh db has, and must not document
/// tables that no longer exist.
#[test]
fn schema_doc_matches_the_real_db() {
    let (db, _cfg) = fresh_db("schema");
    let real = real_tables(&db);
    assert!(
        real.len() >= 10,
        "suspiciously few tables ({}); is the query or init broken? got {real:?}",
        real.len()
    );

    let doc = std::fs::read_to_string("docs/schema.md").expect("read docs/schema.md");

    // A table is "documented" when schema.md has a heading naming it. Headings
    // carry the table name; prose mentions are not documentation of structure.
    // Prefix match, because a heading may qualify the name ("row_vecs
    // (embedding sidecar)") and that still documents the table.
    let headings = headings("docs/schema.md");
    let documented: Vec<String> = real
        .iter()
        .filter(|t| headings.iter().any(|h| h == *t || h.starts_with(&format!("{t} "))))
        .cloned()
        .collect();

    let missing: Vec<&String> = real.iter().filter(|t| !documented.contains(t)).collect();
    assert!(
        missing.is_empty(),
        "docs/schema.md is missing {} table(s): {missing:?}",
        missing.len()
    );

    // Every `## <name>` heading under the Tables section must be a real table.
    // This catches the reverse drift: a section left behind after a table is
    // dropped.
    //
    // Scoped to the Tables section deliberately. schema.md also has prose
    // sections (F8_BLOB, Migrations, Retry policy, index lists), and treating
    // those as table names makes the check fire on a correct document — which
    // is worse than missing the drift, since a reader learns to ignore it.
    // Compare on the leading word so a qualified heading ("row_vecs (embedding
    // sidecar)") still counts as naming its table.
    let table_sections: Vec<String> = table_sections_under("docs/schema.md", "Tables")
        .iter()
        .map(|h| h.split_whitespace().next().unwrap_or("").to_string())
        .filter(|h| !h.is_empty())
        .collect();
    let stale: Vec<&String> = table_sections.iter().filter(|s| !real.contains(s)).collect();
    assert!(
        !table_sections.is_empty(),
        "no table sections parsed under ## Tables — has the doc format changed?"
    );
    assert!(
        stale.is_empty(),
        "docs/schema.md documents {stale:?}, which no table has — drop the section or restore the table"
    );

    // The version is the thing a reader checks first when a migration fails.
    let version = Command::new(bin())
        .env("MATCHA_DB", &db)
        .args(["query", "SELECT value FROM meta WHERE key='schema_version'"])
        .output()
        .expect("query schema_version");
    let v = String::from_utf8_lossy(&version.stdout);
    let v = v
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && *l != "value")
        .unwrap_or("");
    assert!(!v.is_empty(), "fresh db has no schema_version stamped");
    // Require the explicit claim, not just the digit. `doc.contains("4")` is
    // satisfied by "F8_BLOB(384)" and by "v1 = baseline; ... v4 = ...", so a
    // doc stating the wrong current version would pass — which is exactly the
    // drift a reader most needs the doc to get right.
    let claim = format!("schema version {v}");
    assert!(
        doc.contains(&claim),
        "docs/schema.md does not state the current version as {claim:?}; \
         a reader debugging a migration looks here first. \
         (A bare {v} appearing anywhere in the doc does not count.)"
    );
}

/// mcp.md must list the tools the server advertises — no more, no fewer.
#[test]
fn mcp_doc_matches_the_real_tools() {
    let (db, cfg) = fresh_db("mcp");
    let real = real_tools(&db, &cfg);
    assert!(
        real.contains(&"skill_list".to_string()),
        "the baseline tool vanished from the server: {real:?}"
    );

    let doc = std::fs::read_to_string("docs/mcp.md").expect("read docs/mcp.md");

    // Read the tool table's first column rather than scanning for token shapes.
    // The obvious heuristic — "any backticked *_list/*_show/*_search" — fails in
    // both directions: it accepts a phantom named `agent_phantom`, and it
    // rejects resource URIs like `matcha://skills/<name>` as phantoms. Parsing
    // the table the reader actually reads has no such ambiguity.
    let documented = table_rows("docs/mcp.md", "Tools");
    assert!(
        !documented.is_empty(),
        "no tool rows parsed from the Tools table in docs/mcp.md — has the table format changed?"
    );
    assert!(
        documented.contains(&"skill_list".to_string()),
        "Tools table parsed but did not contain the baseline; got {documented:?}"
    );

    // Both directions are computed BEFORE either is asserted. Asserting the
    // missing direction first hides the phantom direction: a reader fixing the
    // first failure would never learn the second exists, and would fix one
    // commit at a time for no reason.
    //
    // Missing: a tool the server serves but the doc omits.
    let missing: Vec<&String> = real.iter().filter(|t| !documented.contains(t)).collect();
    // Phantom: documented but not served. Worse than missing — it reads as a
    // capability the reader will go looking for and not find.
    let bogus: Vec<&String> = documented.iter().filter(|t| !real.contains(t)).collect();

    assert!(
        missing.is_empty(),
        "docs/mcp.md does not document {} tool(s) the server advertises: {missing:?}",
        missing.len()
    );
    assert!(
        bogus.is_empty(),
        "docs/mcp.md documents {bogus:?}, which the server does not advertise"
    );

    // The resource URI scheme is part of the surface too.
    assert!(
        doc.contains("matcha://"),
        "docs/mcp.md no longer describes the matcha:// resource scheme"
    );
}

/// erd.md draws the relationships. Every table in the db should appear in the
/// diagram, or the diagram is quietly a subset of the system.
#[test]
fn erd_covers_every_table() {
    let (db, _cfg) = fresh_db("erd");
    let real = real_tables(&db);
    let text = std::fs::read_to_string("docs/erd.md").expect("read docs/erd.md");

    // Require the entity BLOCK in the mermaid diagram, not a prose mention.
    //
    // The obvious check — "does the word appear anywhere" — passes on a diagram
    // that omits the table entirely, because a Relationships bullet listing
    // `agents.project` counts as covering it. That is the drift the check exists
    // to catch: a diagram quietly showing a subset of the system while prose
    // elsewhere mentions the rest.
    let missing: Vec<&String> = real
        .iter()
        .filter(|t| !text.contains(&format!("{t} {{")))
        .collect();
    assert!(
        missing.is_empty(),
        "docs/erd.md draws {} table(s) as prose only — the erDiagram is missing their entity blocks: {missing:?}",
        missing.len()
    );

    // A mermaid erDiagram block must exist, or the file is prose pretending to
    // be a diagram.
    assert!(
        text.contains("erDiagram"),
        "docs/erd.md has no erDiagram block"
    );
}
/// The agent-facing skill must not document a command or flag the binary
/// rejects.
///
/// This is the highest-value doc to guard, and it was the unguarded one: it is
/// the file an agent reads to learn how to drive matcha, so a stale line here
/// produces a confidently wrong tool call rather than a confused human.
///
/// `tests/cli_unit.rs` already checks USAGE against the dispatcher; this checks
/// the reverse direction that matters for agents — that the SKILL's examples
/// are ones the real binary accepts. Extracting the `matcha <cmd>` prefixes and
/// running each is what makes it a real check rather than a grep.
#[test]
fn skill_documents_only_commands_the_binary_accepts() {
    let text = std::fs::read_to_string("skills/matcha/SKILL.md").expect("read the skill");

    // Command examples appear as `matcha <sub> <subsub?>` inside fenced code
    // blocks. Only fenced blocks are scanned: the USAGE listing the binary
    // prints contains `matcha <command> [flags] [args]` and prose, and parsing
    // those yields fragments like "— local" that look like unknown commands.
    let mut commands: Vec<String> = Vec::new();
    let mut in_fence = false;
    for line in text.lines() {
        if line.trim_start().starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        if !in_fence {
            continue;
        }
        let Some(rest) = line.split("matcha ").nth(1) else {
            continue;
        };
        let words: Vec<&str> = rest
            .split_whitespace()
            // Stop at the first placeholder or flag: `--kind`, `<id>`, `"query"`
            // are arguments, not command names. Filtering AFTER joining would
            // drop `matcha taskdone <id>` entirely — the placeholder in the
            // argument position would mask a misspelled command.
            .map(|w| w.trim_end_matches('\\').trim())
            .take_while(|w| {
                !w.is_empty()
                    && !w.starts_with('-')
                    && !w.starts_with('#')
                    && !w.starts_with('<')
                    && !w.starts_with('"')
                    && !w.starts_with('\'')
            })
            .take(2)
            .collect();
        if words.is_empty() {
            continue;
        }
        let joined = words.join(" ");
        if !commands.contains(&joined) {
            commands.push(joined);
        }
    }

    assert!(
        commands.len() >= 8,
        "only {} command(s) parsed from the skill; the examples format must have changed",
        commands.len()
    );

    let mut rejected = Vec::new();
    for cmd in &commands {
        let out = Command::new(bin())
            .args(cmd.split_whitespace())
            .output()
            .unwrap_or_else(|e| panic!("run {cmd}: {e}"));
        let stderr = String::from_utf8_lossy(&out.stderr).to_string();
        // "unknown <thing>" is the dispatcher rejecting a name. A usage error is
        // FINE here — it means the command exists and only the flags were missing,
        // which is exactly what the skill's examples omit.
        if stderr.contains("unknown ") && !stderr.contains("usage:") {
            rejected.push(format!("{cmd}: {}", stderr.trim()));
        }
    }

    assert!(
        rejected.is_empty(),
        "skills/matcha/SKILL.md documents commands the binary does not have:\n  {}",
        rejected.join("\n  ")
    );
}
