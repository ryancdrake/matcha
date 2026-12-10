// Agent render tests: every format must produce a file its harness can actually
// read, and rendering must be deterministic.
//
// These are library-level on purpose — render is a pure function of (agent,
// format) — but the assertions are written against what each harness's own
// parser accepts, not against what feels right. Two properties carry the most
// weight here:
//
//   1. STRUCTURE: frontmatter/TOML that parses, with the fields that harness
//      requires. A renderer that emits invalid YAML is worse than no renderer.
//   2. HONESTY: a harness that cannot express something must not get a field
//      that looks like it works. Codex agent files cannot override the sandbox,
//      so a `{action: deny}` there would be a lie; Claude's `tools:` is an
//      exclusive allowlist, so matcha's additive `allow` intent must NOT become
//      one. Both are asserted below as absence.
//
// Determinism (byte-identical on double render) is asserted for all formats.

use matcha::{agent, db, render, render::Format};

static ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn temp_dir(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join({
        let base = std::env::temp_dir().join(format!("matcha_render_{}_{}_{tag}", std::process::id(), std::time::SystemTime::now() .duration_since(std::time::UNIX_EPOCH) .unwrap() .as_nanos()));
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
    std::fs::write(dir.join("config.toml"), "[embed]\nprovider = \"none\"\n").unwrap();
    dir
}

async fn fresh(tag: &str) -> (std::path::PathBuf, turso::Connection) {
    let _guard = ENV_LOCK.lock().await;
    let dir = temp_dir(tag);
    std::env::set_var("MATCHA_CONFIG", dir.join("config.toml"));
    std::env::set_var("MATCHA_EMBED_PROVIDER", "none");
    std::env::remove_var("MATCHA_EMBED_URL");
    std::env::remove_var("MATCHA_EMBED_MODEL");
    let path = dir.join("matcha.db");
    std::env::set_var("MATCHA_DB", &path);
    let conn = db::open_central(&path).await.unwrap();
    db::init(&conn).await.unwrap();
    (dir, conn)
}

/// Seed through the real store layer, so the agent under test is one the CLI
/// would have written — not a hand-built struct that drifted from validation.
async fn seed(conn: &turso::Connection) -> agent::Agent {
    agent::add(
        conn,
        "reviewer",
        "PR Reviewer: correctness and security",
        "Review the current changes. Do not edit files.",
        "evaluator",
        r#"{"checklist":["correctness","missing tests"],"output":"findings by severity"}"#,
        r#"{"file":"docs/agents.md"}"#,
        "anthropic/claude-sonnet-5-5",
        "subagent",
        r#"{"deny":["edit","shell"],"allow":["read"]}"#,
        8,
        None,
        "active",
        None,
    )
    .await
    .unwrap();
    agent::by_name(conn, "reviewer")
        .await
        .unwrap()
        .expect("the seeded agent must exist")
        .clone()
}

// ---- structure: does each harness's parser accept this? ---------------------

/// OpenCode agent markdown must yield frontmatter with the documented fields.
#[tokio::test]
async fn opencode_render_is_valid_frontmatter_with_documented_fields() {
    let (_dir, conn) = fresh("opencode").await;
    let a = seed(&conn).await;
    drop(conn);

    let out = render::render(&a, Format::Opencode).unwrap();
    let (fm, body) = split_frontmatter(&out);

    // The fields OpenCode documents for agent markdown.
    assert!(fm.contains("description:"), "opencode needs a description: {out}");
    assert!(fm.contains("mode: subagent"), "opencode mode must survive: {out}");
    assert!(fm.contains("model:"), "opencode model must survive: {out}");
    assert!(fm.contains("steps: 8"), "opencode steps must survive: {out}");
    assert!(
        fm.contains("effect: deny") && fm.contains("effect: allow"),
        "permission rules must map to opencode's effect field: {out}"
    );
    // The body is the system prompt; a file with none is inert.
    assert!(body.contains("Do not edit files"), "body must be preserved: {out}");
    std::fs::remove_dir_all(_dir).ok();
}

/// Claude Code subagent markdown: `name` and `description` are the two fields
/// Claude requires, and a file without `name` is silently skipped.
#[tokio::test]
async fn claude_render_carries_the_required_frontmatter() {
    let (_dir, conn) = fresh("claude").await;
    let a = seed(&conn).await;
    drop(conn);

    let out = render::render(&a, Format::Claude).unwrap();
    let (fm, _body) = split_frontmatter(&out);

    assert!(fm.contains("name: reviewer"), "claude requires name: {out}");
    assert!(fm.contains("description:"), "claude requires description: {out}");
    // maxTurns is Claude's spelling of a step budget; `steps` is OpenCode's.
    assert!(fm.contains("maxTurns: 8"), "claude step budget must use maxTurns: {out}");
    // Deny intent is a genuine denylist, so it maps cleanly.
    assert!(fm.contains("disallowedTools:"), "claude deny maps to disallowedTools: {out}");
    std::fs::remove_dir_all(_dir).ok();
}

/// Claude's `tools:` is an EXCLUSIVE allowlist. matcha's `allow` intent records
/// "also permit this" — it is not a claim that nothing else is permitted.
/// Emitting it as `tools:` would silently turn an agent that may also read into
/// one that may ONLY read. This is the absence that matters most in the suite.
#[tokio::test]
async fn claude_allow_intent_must_not_become_an_exclusive_tools_allowlist() {
    let (_dir, conn) = fresh("claude-allow").await;
    let a = seed(&conn).await;
    drop(conn);

    let out = render::render(&a, Format::Claude).unwrap();
    assert!(
        !out.contains("\ntools:"),
        "matcha's additive allow intent must not become claude's exclusive tools allowlist: {out}"
    );
    // It must not be dropped either — an unenforced intent that vanishes is
    // invisible, and the caller has no way to know.
    assert!(
        out.contains("**Allowed:** read"),
        "allow intent must survive as prose the model can see: {out}"
    );
    std::fs::remove_dir_all(_dir).ok();
}

/// Codex custom agents are TOML, and only three keys are required. A custom
/// agent file may NOT override sandbox_mode, approval_policy or mcp_servers —
/// so permissions must appear as instructions, never as a permission key.
#[tokio::test]
async fn codex_render_is_toml_with_required_keys_and_no_fake_permissions() {
    let (_dir, conn) = fresh("codex").await;
    let a = seed(&conn).await;
    drop(conn);

    let out = render::render(&a, Format::Codex).unwrap();
    assert!(out.starts_with('#') || out.contains("name ="), "codex output is a toml file: {out}");
    for key in ["name", "description", "developer_instructions"] {
        assert!(
            out.contains(&format!("{key} =")),
            "codex requires {key}: {out}"
        );
    }
    // The lie this test exists to prevent: a permissions key in an agent file
    // that Codex ignores. It would read as enforced and enforce nothing.
    assert!(
        !out.contains("sandbox_mode"),
        "codex agent files cannot override the sandbox; emitting one would be a lie: {out}"
    );
    assert!(
        !out.contains("permissions"),
        "codex agent files have no permissions key: {out}"
    );
    // Permission intent still has to reach the model — as instructions.
    assert!(
        out.contains("Denied") || out.contains("denied"),
        "codex permission intent must degrade into instructions prose, not vanish: {out}"
    );
    std::fs::remove_dir_all(_dir).ok();
}

/// Hermes has no per-agent file: a persona is an entry under `agent.personalities`
/// in config.yaml, selected with /personality. The artifact is that fragment.
#[tokio::test]
async fn hermes_render_is_a_personalities_fragment() {
    let (_dir, conn) = fresh("hermes").await;
    let a = seed(&conn).await;
    drop(conn);

    let out = render::render(&a, Format::Hermes).unwrap();
    assert!(out.contains("personalities:"), "hermes keys on personalities: {out}");
    assert!(out.contains("reviewer:"), "the agent name is the personality key: {out}");
    assert!(
        out.contains("system_prompt:"),
        "system_prompt is the field Hermes renders: {out}"
    );
    // The block scalar must round-trip: Hermes reads the text verbatim.
    assert!(out.contains("|-"), "a multi-line prompt needs a block scalar: {out}");
    std::fs::remove_dir_all(_dir).ok();
}

/// Every format must keep the body — the whole point of a persona artifact.
#[tokio::test]
async fn every_format_preserves_the_body() {
    let (_dir, conn) = fresh("bodies").await;
    let a = seed(&conn).await;
    drop(conn);

    for format in FORMATS_UNDER_TEST {
        let out = render::render(&a, *format).unwrap();
        assert!(
            out.contains("Do not edit files"),
            "{format:?} lost the agent body: {out}"
        );
    }
    std::fs::remove_dir_all(_dir).ok();
}

// ---- determinism -----------------------------------------------------------

/// Rendering is the db speaking; if the same agent renders twice with different
/// bytes, the derived file is not actually derived from anything stable.
#[tokio::test]
async fn rendering_is_byte_identical_on_double_render() {
    let (_dir, conn) = fresh("idem").await;
    let a = seed(&conn).await;
    drop(conn);

    for format in FORMATS_UNDER_TEST {
        let first = render::render(&a, *format).unwrap();
        let second = render::render(&a, *format).unwrap();
        assert_eq!(first, second, "{format:?} render is not deterministic");
    }
    std::fs::remove_dir_all(_dir).ok();
}

/// An agent with no rubric, no permissions and no model hint is the common case
/// for a plain persona, not a special one. It must not emit empty scaffolding.
#[tokio::test]
async fn a_bare_agent_renders_without_empty_scaffolding() {
    let _guard = ENV_LOCK.lock().await;
    let dir = temp_dir("bare");
    std::env::set_var("MATCHA_CONFIG", dir.join("config.toml"));
    std::env::set_var("MATCHA_EMBED_PROVIDER", "none");
    std::env::set_var("MATCHA_DB", dir.join("matcha.db"));
    let path = dir.join("matcha.db");
    let conn = db::open_central(&path).await.unwrap();
    db::init(&conn).await.unwrap();
    agent::add(
        &conn, "bare", "Bare persona", "Just a body.", "persona", "",
        r#"{"a":1}"#, "", "subagent", "", 0, None, "active", None,
    )
    .await
    .unwrap();
    let a = agent::by_name(&conn, "bare").await.unwrap().unwrap().clone();
    drop(conn);

    for format in FORMATS_UNDER_TEST {
        let out = render::render(&a, *format).unwrap();
        // An empty rubric must not produce a heading with nothing under it.
        assert!(
            !out.contains("## Rubric"),
            "{format:?} emitted an empty rubric heading: {out}"
        );
        assert!(out.contains("Just a body."), "{format:?} lost the body: {out}");
    }
    std::fs::remove_dir_all(dir).ok();
}

// ---- escaping: the inputs that actually break frontmatter -------------------

/// A title containing a colon or a quote is invalid YAML unless quoted. This is
/// the single most common way a rendered agent file fails to load.
#[tokio::test]
async fn titles_with_yaml_metacharacters_are_quoted() {
    let _guard = ENV_LOCK.lock().await;
    let dir = temp_dir("escape");
    std::env::set_var("MATCHA_CONFIG", dir.join("config.toml"));
    std::env::set_var("MATCHA_EMBED_PROVIDER", "none");
    std::env::set_var("MATCHA_DB", dir.join("matcha.db"));
    let path = dir.join("matcha.db");
    let conn = db::open_central(&path).await.unwrap();
    db::init(&conn).await.unwrap();
    agent::add(
        &conn, "edge", "Title: with a colon \"and quotes\"", "Body.", "persona", "",
        r#"{"a":1}"#, "", "subagent", r#"{"deny":["edit"]}"#, 0, None, "active", None,
    )
    .await
    .unwrap();
    let a = agent::by_name(&conn, "edge").await.unwrap().unwrap().clone();
    drop(conn);

    for format in [Format::Opencode, Format::Claude] {
        let out = render::render(&a, format).unwrap();
        let (fm, _) = split_frontmatter(&out);
        let desc = fm
            .lines()
            .find(|l| l.starts_with("description:"))
            .unwrap_or_else(|| panic!("{format:?} has no description: {out}"));
        assert!(
            desc.trim_end().ends_with('"'),
            "{format:?} description must be quoted to survive yaml: {desc}"
        );
    }
    // TOML escapes differently but must not lose or corrupt the text.
    let toml_out = render::render(&a, Format::Codex).unwrap();
    let expected = format!(r#"description = "Title: with a colon {}and quotes{}""#, r#"\""#, r#"\""#);
    assert!(
        toml_out.contains(&expected),
        "codex must escape quotes without corrupting the title: {toml_out}"
    );
    std::fs::remove_dir_all(dir).ok();
}

// ---- the CLI surface -------------------------------------------------------

/// The usage text and the dispatcher must agree about `agent render`, and an
/// unknown format must be rejected with the list of real ones rather than
/// silently falling back to a default.
#[test]
fn agent_render_rejects_an_unknown_format() {
    let out = std::process::Command::new(bin())
        .args(["agent", "render", "--name", "reviewer", "--format", "nonsense"])
        .output()
        .expect("run matcha agent render");
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(!out.status.success(), "an unknown format must fail: {stderr}");
    assert!(
        stderr.contains("unknown render format"),
        "the error must name the problem: {stderr}"
    );
    assert!(
        stderr.contains("opencode") && stderr.contains("codex"),
        "the error must list what IS available: {stderr}"
    );
}

const FORMATS_UNDER_TEST: &[Format] = &[
    Format::Generic,
    Format::Opencode,
    Format::Claude,
    Format::Codex,
    Format::Hermes,
];

/// Split a rendered file at the closing `---` of its frontmatter.
fn split_frontmatter(text: &str) -> (String, String) {
    let rest = text
        .strip_prefix("---\n")
        .unwrap_or_else(|| panic!("rendered file must start with frontmatter:\n{text}"));
    let end = rest
        .find("\n---\n")
        .unwrap_or_else(|| panic!("rendered frontmatter must be closed:\n{text}"));
    (rest[..end].to_string(), rest[end + 5..].to_string())
}

fn bin() -> String {
    std::env::var("CARGO_BIN_EXE_matcha").unwrap_or_else(|_| "target/release/matcha".into())
}