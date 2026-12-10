// Agent renderers — turn a stored persona into the artifact a harness reads.
//
// The db is the source of truth; these files are DERIVED artifacts. matcha does
// not read them back, and rendering is deterministic: the same agent and format
// always produce the same bytes, so re-rendering is a no-op diff. Where a
// harness reads rendered agents is the harness script's job (`scripts/harness.sh`
// already owns registration), not the binary's.
//
// Permission mapping lives HERE, never in the schema: matcha stores harness-
// neutral intent and each renderer maps it to that harness's own shape. Adding
// a render target must never require a schema migration.
//
// Each format below was checked against its harness's own documentation, and
// the places where matcha's model is WIDER or NARROWER than the harness's are
// called out rather than papered over — a renderer that silently invents a
// field the harness ignores is worse than one that says "this does not apply".

use anyhow::{anyhow, Result};

use crate::agent::{Agent, PermissionIntent};
use std::path::PathBuf;

/// The render targets matcha knows how to emit.
pub const FORMATS: [&str; 5] = ["generic", "opencode", "claude", "codex", "hermes"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    /// A plain system-prompt markdown file. Portable; nothing harness-specific.
    Generic,
    /// OpenCode's `.opencode/agents/<name>.md`: YAML frontmatter + body.
    Opencode,
    /// Claude Code's `.claude/agents/<name>.md`: YAML frontmatter + body.
    Claude,
    /// Codex's `.codex/agents/<name>.toml`: TOML, not markdown.
    Codex,
    /// Hermes's `agent.personalities.<name>` entry in `config.yaml`: a YAML
    /// fragment, because Hermes has no per-agent file.
    Hermes,
}

impl Format {
    pub fn parse(s: &str) -> Result<Self> {
        match s.trim() {
            "" | "generic" => Ok(Format::Generic),
            "opencode" => Ok(Format::Opencode),
            "claude" | "claude-code" => Ok(Format::Claude),
            "codex" => Ok(Format::Codex),
            "hermes" => Ok(Format::Hermes),
            other => Err(anyhow!(
                "unknown render format {other:?} (available: {})",
                FORMATS.join(", ")
            )),
        }
    }

    /// The file extension for this format.
    pub fn suffix(self) -> &'static str {
        match self {
            Format::Generic => ".agent.md",
            Format::Opencode | Format::Claude => ".md",
            Format::Codex => ".toml",
            Format::Hermes => ".yaml",
        }
    }

    /// Where this format's artifact ends up being read FROM, for the CLI to
    /// print. Hermes has no agents directory — a personality is an entry in
    /// `config.yaml` — so it names the merge target rather than inventing a
    /// path the harness would never scan.
    ///
    /// Same source of truth as `render_file`: this used to be a second copy of
    /// the path logic, and the two copies disagreed about which directory a
    /// central agent's artifact belongs in.
    ///
    /// Generic goes to the home config, not the cwd. A project-scoped
    /// `.matcha/` directory makes `config::project_db_path()` resolve an
    /// in-project db, so writing one into the cwd silently changes which db the
    /// NEXT matcha command opens — a render would fail with "no such table:
    /// agents" the second time it ran. Generic has no harness to install into
    /// anyway; it is a portable prompt, so the user's config dir is as good a
    /// place as any and cannot perturb db resolution.
    pub fn dest(self, agent: &Agent, _project_scope: bool) -> String {
        match self {
            Format::Hermes => {
                format!("config.yaml → agent.personalities.{} (merge this fragment in)", agent.name)
            }
            _ => dest_path(agent, self),
        }
    }
}

/// Render an agent into the requested format.
pub fn render(agent: &Agent, format: Format) -> Result<String> {
    let intent = PermissionIntent::parse(agent.permissions.as_deref())?;
    match format {
        Format::Generic => Ok(render_generic(agent, intent.as_ref())),
        Format::Opencode => Ok(render_opencode(agent, intent.as_ref())),
        Format::Claude => Ok(render_claude(agent, intent.as_ref())),
        Format::Codex => render_codex(agent, intent.as_ref()),
        Format::Hermes => Ok(render_hermes(agent, intent.as_ref())),
    }
}

/// The default output path for an agent rendered in this format: where the
/// harness actually reads it from.
///
/// This used to return a bare cwd-local filename (`reviewer.md`) while `dest()`
/// printed `~/.config/opencode/agents/reviewer.md` as "harness reads". The two
/// disagreed, so the file landed somewhere no harness scans and the agent
/// silently never got picked up — the exact failure the printed path exists to
/// prevent. `render_file` and `dest` are now one function, so they cannot drift.
///
/// `~` is expanded here rather than printed literally: nothing in the codebase
/// expands a leading tilde, so a literal `~/...` path would create a directory
/// named `~` if anything ever tried to write it.
pub fn render_file(agent: &Agent, format: Format) -> PathBuf {
    expand_tilde(&dest_path(agent, format))
}

/// The absolute path this agent's artifact belongs at, unexpanded.
fn dest_path(agent: &Agent, format: Format) -> String {
    let project_scope = agent.project.is_some();
    let file = format!("{}{}", agent.name, format.suffix());
    match format {
        // Never the cwd: see `dest`. Creating `.matcha/` there would flip db
        // resolution for every later command in this repo.
        Format::Generic => format!(
            "{}/.config/matcha/agents/{file}",
            crate::config::home_dir().display()
        ),
        Format::Opencode if project_scope => format!(".opencode/agents/{file}"),
        Format::Claude if project_scope => format!(".claude/agents/{file}"),
        Format::Codex if project_scope => format!(".codex/agents/{file}"),
        // Central agents render into the user's config, not the project's.
        Format::Opencode => format!("{}/.config/opencode/agents/{file}", crate::config::home_dir().display()),
        Format::Claude => format!("{}/.claude/agents/{file}", crate::config::home_dir().display()),
        Format::Codex => format!("{}/.codex/agents/{file}", crate::config::home_dir().display()),
        Format::Hermes => format!("{}/.config/matcha/hermes/{}", crate::config::home_dir().display(), file),
    }
}

/// Replace a leading `~` with the home directory. Only the leading component,
/// which is all any caller needs.
fn expand_tilde(path: &str) -> PathBuf {
    if let Some(rest) = path.strip_prefix("~/") {
        return crate::config::home_dir().join(rest);
    }
    PathBuf::from(path)
}

// ---- generic ----------------------------------------------------------------

/// A portable system prompt: who the agent is, what it may do, and its body.
/// No frontmatter beyond a prose header, because no harness reads this one.
fn render_generic(agent: &Agent, intent: Option<&PermissionIntent>) -> String {
    let mut out = String::new();
    out.push_str(&format!("# {}\n\n", agent.title));
    // The whole metadata line is one italic span. Closing it before `· model:`
    // would leave ` · model: x` outside the emphasis and render literal
    // underscores around it.
    out.push_str(&format!(
        "_matcha agent `{}` · {} · v{} · mode: {}",
        agent.name, agent.kind, agent.current_version, agent.mode
    ));
    if let Some(ref m) = agent.model_hint {
        out.push_str(&format!(" · model: {m}"));
    }
    out.push_str("_\n");
    out.push_str(&body(agent, intent));
    out
}

// ---- opencode ---------------------------------------------------------------

/// OpenCode agent markdown. `mode` is the one field that maps exactly: OpenCode
/// also speaks `primary|subagent|all`. `steps` maps to OpenCode's `steps`.
fn render_opencode(agent: &Agent, intent: Option<&PermissionIntent>) -> String {
    let mut out = String::new();
    out.push_str("---\n");
    out.push_str(&format!("description: {}\n", yaml_scalar(&agent.title)));
    out.push_str(&format!("mode: {}\n", agent.mode));
    if let Some(ref m) = agent.model_hint {
        out.push_str(&format!("model: {}\n", yaml_scalar(m)));
    }
    if let Some(s) = agent.max_steps {
        out.push_str(&format!("steps: {s}\n"));
    }
    // OpenCode permission rules: {action, resource, effect}. Last match wins,
    // so the broad denies go first and the narrow allows can refine them.
    if let Some(pi) = intent {
        if !pi.is_empty() {
            out.push_str("permissions:\n");
            for (action, effect) in permission_rules(pi) {
                out.push_str(&format!(
                    "  - {{ action: \"{}\", resource: \"*\", effect: {effect} }}\n",
                    yaml_scalar(action)
                ));
            }
        }
    }
    out.push_str("---\n\n");
    out.push_str(&body(agent, intent));
    out.push_str(&footer(agent));
    out
}

/// OpenCode's `permissions` entries as (action, effect) pairs. Deny first:
/// OpenCode takes the LAST matching rule, so exceptions must come after the
/// broad rule they narrow.
fn permission_rules(pi: &PermissionIntent) -> Vec<(&str, &'static str)> {
    let mut rules: Vec<(&str, &'static str)> =
        pi.deny.iter().map(|a| (a.as_str(), "deny")).collect();
    rules.extend(pi.allow.iter().map(|a| (a.as_str(), "allow")));
    rules
}

// ---- claude code ------------------------------------------------------------

/// Claude Code subagent markdown. Two deliberate departures from the OpenCode
/// renderer:
///
///   - `mode` is NOT emitted. Claude Code has no primary/subagent axis; a file
///     under `agents/` is always a subagent. Inventing a field would be ignored
///     silently, which is the failure mode this renderer exists to avoid.
///   - `allow` is NOT emitted as `tools:`. Claude's `tools` is an EXCLUSIVE
///     allowlist, while matcha's `allow` intent records "also permit this" — it
///     is not a claim that nothing else is permitted. Emitting it as `tools:`
///     would silently turn a reviewer that may also read into one that may only
///     read. Deny intent, by contrast, is a genuine denylist, so `deny` maps
///     cleanly to `disallowedTools` and `allow` degrades to prose below.
fn render_claude(agent: &Agent, intent: Option<&PermissionIntent>) -> String {
    let mut out = String::new();
    out.push_str("---\n");
    out.push_str(&format!("name: {}\n", yaml_scalar(&agent.name)));
    out.push_str(&format!("description: {}\n", yaml_scalar(&agent.title)));
    if let Some(ref m) = agent.model_hint {
        out.push_str(&format!("model: {}\n", yaml_scalar(m)));
    }
    if let Some(s) = agent.max_steps {
        out.push_str(&format!("maxTurns: {s}\n"));
    }
    if let Some(pi) = intent {
        if !pi.deny.is_empty() {
            out.push_str("disallowedTools:\n");
            for d in &pi.deny {
                out.push_str(&format!("  - {}\n", yaml_scalar(d)));
            }
        }
    }
    out.push_str("---\n\n");
    out.push_str(&body(agent, intent));
    out.push_str(&footer(agent));
    out
}

// ---- codex ------------------------------------------------------------------

/// Codex custom agent TOML. Only three keys are required (`name`,
/// `description`, `developer_instructions`); `model` and
/// `model_reasoning_effort` are the only settings a custom agent file may
/// override, and Codex ignores anything else rather than rejecting it.
///
/// So `mode` and `max_steps` are not emitted, and permissions cannot be:
/// Codex agent files explicitly cannot override `sandbox_mode`,
/// `approval_policy` or `mcp_servers` — a subagent inherits the parent's
/// sandbox. Writing `{action: deny}` there would create a file that LOOKS
/// enforced and is not. Intent is therefore carried as instructions prose,
/// which is a request to the model, not a boundary. Callers who need a real
/// boundary must set it on the parent session.
fn render_codex(agent: &Agent, intent: Option<&PermissionIntent>) -> Result<String> {
    let mut out = String::new();
    out.push_str(&format!("# matcha agent {} v{} — rendered artifact; edit the db, not this file.\n", agent.name, agent.current_version));
    out.push_str(&format!("name = {}\n", toml_string(&agent.name)?));
    out.push_str(&format!("description = {}\n", toml_string(&agent.title)?));
    if let Some(ref m) = agent.model_hint {
        out.push_str(&format!("model = {}\n", toml_string(m)?));
    }
    out.push_str(&format!(
        "developer_instructions = {}\n",
        toml_string(&body(agent, intent))?
    ));
    Ok(out)
}

// ---- hermes -----------------------------------------------------------------

/// Hermes has no per-agent file: a persona is an entry under
/// `agent.personalities` in `config.yaml`, selected with `/personality <name>`.
/// The rendered artifact is therefore that subtree, emitted with its full path
/// so it is valid YAML on its own and pasteable. Hermes personalities carry
/// `system_prompt`, `tone`, `style` and `description` — no model, no mode, no
/// permissions — so `mode`, `model_hint`, `max_steps` and permission intent
/// have no key here and fold into the prompt text.
fn render_hermes(agent: &Agent, intent: Option<&PermissionIntent>) -> String {
    let prompt = body(agent, intent);
    let mut out = String::new();
    out.push_str(&format!(
        "# matcha agent {} v{} — rendered artifact; edit the db, not this file.\n",
        agent.name, agent.current_version
    ));
    out.push_str("# Merge under `agent:` in config.yaml (Hermes reads root-level\n");
    out.push_str("# `personalities` too, and agent.personalities wins on a name clash).\n");
    out.push_str(&format!("# Select it at runtime with `/personality {}`.\n\n", agent.name));
    out.push_str("agent:\n");
    out.push_str("  personalities:\n");
    out.push_str(&format!("    {}:\n", yaml_scalar(&agent.name)));
    out.push_str(&format!("      description: {}\n", yaml_scalar(&agent.title)));
    out.push_str(&yaml_block("      system_prompt: ", &prompt, 8));
    out
}

// ---- shared body ------------------------------------------------------------

/// The markdown body every renderer shares: the agent's own text, then anything
/// a format could not express structurally (permissions where there is no
/// permission key, and the rubric).
///
/// Keeping this in one place is what makes the fallbacks honest: a renderer that
/// cannot enforce something still SAYS it, rather than dropping it.
fn body(agent: &Agent, intent: Option<&PermissionIntent>) -> String {
    let mut out = String::new();
    out.push_str(agent.body.trim());
    out.push('\n');
    if let Some(pi) = intent {
        if !pi.is_empty() {
            out.push('\n');
            out.push_str(&permissions_markdown(pi));
        }
    }
    if let Some(ref r) = agent.rubric {
        // An empty rubric column is NULL-or-blank; emitting a bare "## Rubric"
        // heading for it would be noise in every rendered file.
        if !r.trim().is_empty() {
            out.push_str("\n\n## Rubric\n\n");
            out.push_str(&crate::agent::render_rubric_md(r));
        }
    }
    out
}

/// The permission block, in the format-neutral prose every renderer uses when
/// the target harness has no structured permission field.
fn permissions_markdown(pi: &PermissionIntent) -> String {
    let mut out = String::new();
    if !pi.deny.is_empty() {
        out.push_str(&format!("**Denied:** {}\n", pi.deny.join(", ")));
    }
    if !pi.allow.is_empty() {
        out.push_str(&format!("**Allowed:** {}\n", pi.allow.join(", ")));
    }
    out
}

/// The provenance footer appended to markdown formats.
fn footer(agent: &Agent) -> String {
    format!(
        "\n<!-- matcha agent {} v{} · rendered artifact; edit the db, not this file -->\n",
        agent.name, agent.current_version
    )
}

// ---- scalar encoding --------------------------------------------------------

/// Quote a YAML scalar only when it needs it. A title with a colon or a quote
/// would otherwise produce invalid frontmatter.
fn yaml_scalar(s: &str) -> String {
    let s = s.trim();
    let needs_quote = s.is_empty()
        || s.contains(':')
        || s.contains('#')
        || s.contains('"')
        || s.contains('\'')
        || s.starts_with('-')
        || s.starts_with(' ')
        || s.ends_with(' ');
    if needs_quote {
        format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
    } else {
        s.to_string()
    }
}

/// Emit a YAML block scalar (`|-`) at `indent` spaces. Block scalars keep the
/// text verbatim, which is what a system prompt needs; the trailing-newline
/// chomping keeps it from accumulating a blank line on re-render.
fn yaml_block(key: &str, text: &str, indent: usize) -> String {
    let pad = " ".repeat(indent);
    let mut out = format!("{key}|-\n");
    for line in text.trim().lines() {
        if line.trim().is_empty() {
            out.push('\n');
        } else {
            out.push_str(&pad);
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

/// Encode a string as a TOML basic string. Every string in a rendered agent
/// file goes through here: control characters and newlines are escaped, so one
/// agent field is always exactly one line and the output stays diffable.
fn toml_string(s: &str) -> Result<String> {
    let mut out = String::with_capacity(s.len() + 8);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            // A literal DEL or other C0 control is not valid in a TOML string.
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04X}", c as u32)),
            other => out.push(other),
        }
    }
    out.push('"');
    Ok(out)
}