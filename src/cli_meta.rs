// CLI metadata — the single source of truth for the command surface.
//
// The USAGE text that `matcha`, `matcha help` and the unknown-command error
// print is generated from `CMDS` below. Nothing else in the binary may carry
// its own copy of the help text: one table, one renderer, one layout.
//
// The contract this file upholds, and what checks it:
//
//   * Command/flag spellings match the parser and the dispatcher.
//     `tests/cli_meta.rs` probes the real binary: every flag shown in usage
//     must be accepted by the parser, every command must be dispatched, and
//     the rendered usage must be what the binary prints.
//   * The committed docs stay in step. The same test diffs the rendered
//     command table against README's.
//
// Adding a command means adding a row here; forgetting the row makes the
// dispatcher-probe test fail, because usage would not document the command
// the dispatcher answers.
//
// Conventions:
//   * `cmd` is the exact invocation shape a user types, placeholders included
//     (`--kind k`, `<query>`, `id,...`). The renderer wraps it at token
//     boundaries; the metadata carries content, never layout.
//   * `desc` is the one-line description, shown in the usage right column.

/// One rendered usage line.
pub struct Line {
    /// The invocation shape a user types.
    pub cmd: &'static str,
    /// One-line description, shown in the usage right column.
    pub desc: &'static str,
}

/// The full command table, in usage order.
pub const CMDS: &[Line] = &[
    // ---- core read/write ----
    Line { cmd: "init [--db path]", desc: "create the db (default ~/.matcha/matcha.db; --db overrides)" },
    Line { cmd: "doctor", desc: "self-check: binary, config, db, binding, provider, hooks, harnesses" },
    Line { cmd: "store --kind k --title t [--tags a,b] [--project p] <content>", desc: "store a project context entry" },
    Line { cmd: "search [--k 5] [--kind k] [--max-d 2.0] [--project p] <query>", desc: "semantic search of project entries" },
    Line { cmd: "remember --category c [--project p] [--source s] <content>", desc: "store a cross-project memory" },
    Line { cmd: "recall [--k 5] [--max-d 2.0] <query>", desc: "semantic search of central memories" },
    // ---- findings ----
    Line { cmd: "finding add --title t --body b --evidence JSON [--status active] [--project p] <content>", desc: "store a finding" },
    Line { cmd: "finding list [--status s] [--project p] [--k 20]", desc: "list findings" },
    Line { cmd: "finding history --id N", desc: "show a finding's history + superseded chain" },
    Line { cmd: "finding recall --k 5 [--max-d 0.8] <query>", desc: "semantic search of active findings" },
    Line { cmd: "finding supersede --id N --superseded-by M [--status verified]", desc: "mark superseded" },
    Line { cmd: "finding gc [--k 5]", desc: "report retrieval signals" },
    // ---- skills ----
    Line { cmd: "skill add --name <name> --title t --body b --evidence JSON [--status active] <content>", desc: "store a skill" },
    Line { cmd: "skill list [--status s] [--k 20]", desc: "list skills" },
    Line { cmd: "skill history --id N", desc: "show a skill + its version log" },
    Line { cmd: "skill update --id N --title t --body b --evidence JSON", desc: "revise a skill (appends a new version)" },
    Line { cmd: "skill supersede --id N --superseded-by M [--status verified]", desc: "mark superseded" },
    Line { cmd: "skill render --name <name> [--out path]", desc: "write a deterministic SKILL.md (<name>.md)" },
    // ---- agents ----
    Line { cmd: "agent add --name <name> --title t --body b --evidence JSON [--kind persona|evaluator] [--rubric JSON] [--model-hint h] [--mode primary|subagent|all] [--permissions JSON] [--max-steps N] [--project p] [--status active]", desc: "store an agent persona" },
    Line { cmd: "agent list [--status s] [--kind k] [--project p] [--global] [--k 20]", desc: "list agents (scope shown per row)" },
    Line { cmd: "agent show --name <name> | --id N", desc: "print an agent's body, rubric and permission intent" },
    Line { cmd: "agent history --id N", desc: "show an agent + its version log (UUIDv7)" },
    Line { cmd: "agent update --id N [--title t] [--body b] [--rubric JSON] [--evidence JSON] ...", desc: "revise (appends a version)" },
    Line { cmd: "agent supersede --id N --superseded-by M [--status verified]", desc: "mark superseded" },
    Line { cmd: "agent render --name <name> | --id N [--format f] [--out path]", desc: "write a harness artifact (f=generic|opencode|claude|codex|hermes)" },
    // ---- evaluations ----
    Line { cmd: "eval start|run --name <agent> --subject <s> [--subject-ref JSON] [--session id] [--agent runner]", desc: "record a pending run, print the invocation" },
    Line { cmd: "eval record --id N --verdict pass|fail|warn [--summary s] [--finding id,...]", desc: "close a run and link its findings" },
    Line { cmd: "eval list [--agent n] [--verdict v] [--project p] [--k 20]", desc: "recent evaluations" },
    Line { cmd: "eval show --id N", desc: "run + pinned rubric + linked findings" },
    // ---- tasks ----
    Line { cmd: "task start <description> [--tags a,b] [--priority n] [--session id] [--agent name]", desc: "log a work item" },
    Line { cmd: "task done|abandon <id>", desc: "close a work item" },
    Line { cmd: "task list [--status s] [--tag t] [--k 20]", desc: "recent work items" },
    // ---- code index ----
    Line { cmd: "index [--root dir] [--file path] [--changed]", desc: "(re)index code symbols (tree-sitter)" },
    Line { cmd: "index --changed", desc: "reindex the git changed-set (modify/delete/rename/untracked)" },
    Line { cmd: "where [--k 5] [--max-d 2.0] [--project p] <query>", desc: "RRF-merge search of code symbols" },
    // ---- lifecycle/ops ----
    Line { cmd: "reset --yes", desc: "drop all tables and re-apply schema (destructive)" },
    // ---- grounding ----
    Line { cmd: "ctx [--k 3] [--max-d 0.8] [--hook] <text>", desc: "ambient recall (hook-friendly)" },
    Line { cmd: "page [--k 10] [--tasks 5] [--entries 5]", desc: "deterministic curated markdown page" },
    Line { cmd: "session-start [--hook]", desc: "ground a fresh session (tasks + recent entries)" },
    Line { cmd: "status [--session id] [--agent name] [--hook]", desc: "agent-status: what every agent has in flight" },
    // ---- maintenance ----
    Line { cmd: "backfill [--workers 4]", desc: "re-embed rows with NULL embedding" },
    Line { cmd: "re-embed --yes [--mode promote|rebuild]", desc: "migrate vectors to the current provider (promote reuses sidecar vectors; rebuild recomputes)" },
    Line { cmd: "gc [--k 5] [--vacuum] [--prune-days N]", desc: "retrieval report + WAL checkpoint + prune" },
    Line { cmd: "forget <entries|memories|findings|tasks|skills|agents> --id N", desc: "hard-delete a row" },
    Line { cmd: "import hindsight [--bank b] [--url u] [--token t] [--dry-run] [--limit N] [--no-pages]", desc: "carry a Hindsight bank into matcha" },
    Line { cmd: "mcp", desc: "MCP stdio server (skill catalog as tools+resources)" },
    Line { cmd: "capsule export [--project p] [--out path|-]", desc: "export a project's memory state to a JSON capsule" },
    Line { cmd: "capsule import <capsule.json> [--yes (replace)]", desc: "import a capsule (upsert; --yes replaces the project)" },
    Line { cmd: "query <sql>", desc: "escape-hatch SQL (unbound open)" },
    Line { cmd: "turn-end", desc: "stdin-JSON hook entry (always exit 0)" },
    Line { cmd: "version", desc: "print version" },
    Line { cmd: "help", desc: "print this usage" },
];

/// Layout constants. Invocations wrap at `INV_WRAP` (token boundaries);
/// continuation lines indent to `CONT_INDENT`. Every description sits in one
/// aligned column `D`, computed from the widest final invocation line — a
/// single column, not the ragged hand-written original, because a generated
/// table should align.
const INV_WRAP: usize = 88;
const CONT_INDENT: usize = 10;

/// Wrap `text` at token boundaries so no line exceeds `width`.
fn wrap_tokens(text: &str, width: usize) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut cur_len = 0usize;
    for tok in text.split(' ') {
        let tl = tok.chars().count();
        if !cur.is_empty() && cur_len + 1 + tl > width {
            lines.push(std::mem::take(&mut cur));
            cur = tok.to_string();
            cur_len = tl;
        } else {
            if !cur.is_empty() {
                cur.push(' ');
                cur_len += 1;
            }
            cur.push_str(tok);
            cur_len += tl;
        }
    }
    if !cur.is_empty() {
        lines.push(cur);
    }
    lines
}

/// Render the USAGE text exactly as `matcha` prints it.
pub fn usage() -> String {
    // The description column: widest final invocation line + 2 spaces.
    let dcol = CMDS
        .iter()
        .map(|l| {
            let cmds = wrap_tokens(l.cmd, INV_WRAP - 2);
            let indent = if cmds.len() == 1 { 2 } else { CONT_INDENT };
            indent + cmds.last().unwrap().chars().count() + 2
        })
        .max()
        .unwrap_or(20);

    let mut out = String::from("matcha <command> [flags] [args]\n\n");
    for l in CMDS {
        let cmds = wrap_tokens(l.cmd, INV_WRAP - 2);
        for (i, c) in cmds.iter().enumerate() {
            let indent = if i == 0 { 2 } else { CONT_INDENT };
            if i + 1 == cmds.len() {
                // Final line carries the description in the aligned column.
                let w = indent + c.chars().count();
                let pad = dcol.saturating_sub(w);
                out.push_str(&format!(
                    "{:indent$}{}{:pad$}{}\n",
                    "",
                    c,
                    "",
                    l.desc,
                    indent = indent,
                    pad = pad
                ));
            } else {
                out.push_str(&format!("{:indent$}{}\n", "", c, indent = indent));
            }
        }
    }
    // The footer ends WITHOUT a trailing newline: callers add it (eprintln! /
    // println! / the unknown-command error embed), so the printed shape matches
    // the hand-written original byte for byte.
    out.push_str(
        "\nFlags accepted by all data commands: --db <path> to override db discovery.\n\
         Project inference: the project is the git repo's name — a linked worktree\n\
         resolves to its owning repo, so all checkouts share one identity. Rows are\n\
         recorded in the central db (or the in-project db when the repo has .matcha/).",
    );
    out
}