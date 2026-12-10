// MCP server protocol tests: initialize handshake, tools/list, tools/call
// (skill_list, skill_show), resources/list, resources/read, and the error
// path. Hermetic: provider = none (no model); skill_search needs vectors and
// is exercised by the manual e2e, not here.

use std::io::Write;
use std::process::{Command, Stdio};

fn bin() -> String {
    // The test binary's sibling: cargo puts the lib test next to the bin.
    // Use the same target dir the test harness built.
    std::env::var("CARGO_BIN_EXE_matcha").unwrap_or_else(|_| "target/release/matcha".into())
}

fn temp_dir(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join({
        let base = std::env::temp_dir().join(format!("matcha_mcp_{}_{}_{tag}", std::process::id(), std::time::SystemTime::now() .duration_since(std::time::UNIX_EPOCH) .unwrap() .as_nanos()));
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
    dir
}

fn temp_db(name: &str) -> std::path::PathBuf {
    temp_dir(name).join(format!("{name}.db"))
}

fn temp_config(name: &str) -> std::path::PathBuf {
    temp_dir(name).join(format!("{name}.toml"))
}

/// Seed a db with two skills (provider none — vectors stay NULL).
fn seed(db: &std::path::Path, cfg: &std::path::Path) {
    let status = Command::new(bin())
        .env("MATCHA_DB", db)
        .env("MATCHA_CONFIG", cfg)
        .args(["init"])
        .stdout(Stdio::null())
        .status()
        .unwrap();
    assert!(status.success());
    for (name, title) in [
        ("alpha-skill", "Alpha skill"),
        ("beta-skill", "Beta skill"),
    ] {
        let status = Command::new(bin())
            .env("MATCHA_DB", db)
            .env("MATCHA_CONFIG", cfg)
            .args([
                "skill", "add",
                "--name", name,
                "--title", title,
                "--body", &format!("body of {name}"),
                "--evidence", "{\"source\":\"test\"}",
            ])
            .stdout(Stdio::null())
            .status()
            .unwrap();
        assert!(status.success(), "seed skill {name}");
    }
}

/// Drive the MCP server with a batch of JSON-RPC lines; return parsed responses.
fn rpc(db: &std::path::Path, cfg: &std::path::Path, requests: &[&str]) -> Vec<serde_json::Value> {
    rpc_with(db, cfg, requests, &[])
}

/// As `rpc`, with extra environment variables.
fn rpc_with(
    db: &std::path::Path,
    cfg: &std::path::Path,
    requests: &[&str],
    env: &[(&str, &str)],
) -> Vec<serde_json::Value> {
    let mut cmd = Command::new(bin());
    cmd.env("MATCHA_DB", db)
        .env("MATCHA_CONFIG", cfg)
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    for (k, v) in env {
        cmd.env(k, v);
    }
    let mut child = cmd.spawn().unwrap();
    {
        let mut stdin = child.stdin.take().unwrap();
        for r in requests {
            writeln!(stdin, "{r}").unwrap();
        }
    }
    let out = child.wait_with_output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    text.lines().filter(|l| !l.trim().is_empty()).map(|l| serde_json::from_str(l).unwrap()).collect()
}

/// Seed two agent personas alongside the skills. Bodies are long enough that a
/// listing which leaked them would be obvious.
fn seed_agents(db: &std::path::Path, cfg: &std::path::Path) {
    for (name, title, kind) in [
        ("alpha-agent", "Alpha persona", "persona"),
        ("beta-agent", "Beta evaluator", "evaluator"),
    ] {
        let status = Command::new(bin())
            .env("MATCHA_DB", db)
            .env("MATCHA_CONFIG", cfg)
            .args([
                "agent", "add",
                "--name", name,
                "--title", title,
                "--body", "A LONG BODY THAT MUST NOT APPEAR IN A LISTING. ".repeat(4).as_str(),
                "--evidence", "{\"source\":\"test\"}",
                "--kind", kind,
            ])
            .stdout(Stdio::null())
            .status()
            .unwrap();
        assert!(status.success(), "seed agent {name}");
    }
}

#[test]
fn mcp_protocol() {
    let db = temp_db("protocol");
    let cfg = temp_config("protocol");
    let _ = std::fs::remove_file(&db);
    std::fs::write(&cfg, "[embed]\nprovider = \"none\"\n").unwrap();
    seed(&db, &cfg);
    seed_agents(&db, &cfg);

    let reqs = [
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#,
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}"#,
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"skill_list","arguments":{}}}"#,
        r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"skill_show","arguments":{"name":"alpha-skill"}}}"#,
        r#"{"jsonrpc":"2.0","id":5,"method":"resources/list","params":{}}"#,
        r#"{"jsonrpc":"2.0","id":6,"method":"resources/read","params":{"uri":"matcha://skills/beta-skill"}}"#,
        r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"skill_show","arguments":{"name":"missing"}}}"#,
        r#"{"jsonrpc":"2.0","id":8,"method":"bogus/method","params":{}}"#,
    ];
    let resps = rpc(&db, &cfg, &reqs);
    assert_eq!(resps.len(), reqs.len(), "one response per request");

    // 1. initialize
    let r = &resps[0]["result"];
    assert_eq!(r["serverInfo"]["name"], "matcha");
    assert!(r["protocolVersion"].is_string());
    assert!(r["capabilities"]["tools"].is_object());

    // 2. tools/list
    let names: Vec<&str> = resps[1]["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        vec![
            "skill_list",
            "skill_show",
            "skill_search",
            "agent_list",
            "agent_show",
            "agent_search"
        ]
    );

    // 3. skill_list
    let list = resps[2]["result"]["content"][0]["text"].as_str().unwrap();
    assert!(list.contains("alpha-skill"), "list has alpha: {list}");
    assert!(list.contains("beta-skill"), "list has beta: {list}");

    // 4. skill_show renders SKILL.md
    let md = resps[3]["result"]["content"][0]["text"].as_str().unwrap();
    assert!(md.contains("name: alpha-skill"), "rendered md: {md}");
    assert!(md.contains("body of alpha-skill"));

    // 5. resources/list
    let uris: Vec<&str> = resps[4]["result"]["resources"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x["uri"].as_str().unwrap())
        .collect();
    assert_eq!(uris.len(), 4, "2 skills + 2 agents: {uris:?}");
    assert!(uris.contains(&"matcha://skills/alpha-skill"));
    assert!(uris.contains(&"matcha://agents/alpha-agent"));

    // 6. resources/read
    let md = resps[5]["result"]["contents"][0]["text"].as_str().unwrap();
    assert!(md.contains("name: beta-skill"));

    // 7. missing skill → a tool-level error: a RESULT with isError:true, not a
    // protocol error. The client must distinguish "the model passed a bad
    // argument" from "the server is broken"; MCP reserves protocol errors for
    // protocol-level faults.
    assert!(
        resps[6]["result"]["isError"].as_bool() == Some(true),
        "missing skill must be an isError result: {:?}",
        resps[6]
    );
    let text = resps[6]["result"]["content"][0]["text"].as_str().unwrap_or("");
    assert!(text.contains("missing"), "the error text must name the miss: {text}");

    // 8. unknown method → a PROTOCOL error (-32601 method not found).
    assert!(resps[7]["error"].is_object(), "unknown method errors: {:?}", resps[7]);
    assert_eq!(resps[7]["error"]["code"].as_i64(), Some(-32601));
}

/// The token-efficiency requirement, asserted as an absence: `agent_list` is a
/// catalog call and must not carry bodies. An agent's body is a full pre-prompt;
/// listing fifty of them would cost more context than the rest of the server
/// combined, which defeats the reason the MCP surface exists.
#[test]
fn mcp_agent_list_omits_bodies() {
    let db = temp_db("agent-list");
    let cfg = temp_config("agent-list");
    let _ = std::fs::remove_file(&db);
    std::fs::write(&cfg, "[embed]\nprovider = \"none\"\n").unwrap();
    seed(&db, &cfg);
    seed_agents(&db, &cfg);

    let resps = rpc(
        &db,
        &cfg,
        &[
            r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"agent_list","arguments":{}}}"#,
        ],
    );
    let text = resps[0]["result"]["content"][0]["text"].as_str().unwrap().to_string();
    assert!(text.contains("alpha-agent"), "list has alpha: {text}");
    assert!(text.contains("beta-agent"), "list has beta: {text}");
    // kind is a routing fact the caller needs before loading a body.
    assert!(text.contains("evaluator"), "list carries kind: {text}");
    // Scope is the whole point of the nullable `project` column.
    assert!(text.contains("scope=global"), "list carries scope: {text}");
    assert!(
        !text.contains("LONG BODY"),
        "agent_list must not leak bodies: {text}"
    );
}

/// `agent_show` is the load-on-demand half: it must return the body the list
/// withheld, plus the rubric.
#[test]
fn mcp_agent_show_returns_body_and_rubric() {
    let db = temp_db("agent-show");
    let cfg = temp_config("agent-show");
    let _ = std::fs::remove_file(&db);
    std::fs::write(&cfg, "[embed]\nprovider = \"none\"\n").unwrap();
    seed(&db, &cfg);

    // Seed one agent with a rubric and a permission envelope.
    let status = Command::new(bin())
        .env("MATCHA_DB", &db)
        .env("MATCHA_CONFIG", &cfg)
        .args([
            "agent", "add",
            "--name", "rich-agent",
            "--title", "Rich persona",
            "--body", "The actual pre-prompt body.",
            "--evidence", "{\"source\":\"test\"}",
            "--kind", "evaluator",
            "--rubric", "{\"checklist\":[\"correctness\"]}",
            "--permissions", "{\"deny\":[\"edit\"]}",
        ])
        .stdout(Stdio::null())
        .status()
        .unwrap();
    assert!(status.success());

    let resps = rpc(
        &db,
        &cfg,
        &[
            r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"agent_show","arguments":{"name":"rich-agent"}}}"#,
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"agent_show","arguments":{"name":"missing-agent"}}}"#,
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"agent_show","arguments":{"name":"rich-agent","format":"nonsense"}}}"#,
        ],
    );

    let md = resps[0]["result"]["content"][0]["text"].as_str().unwrap().to_string();
    assert!(md.contains("The actual pre-prompt body."), "show has the body: {md}");
    // The rubric is stored as JSON and rendered out — the caller should see the
    // checklist, not the raw envelope.
    assert!(md.contains("- [ ] correctness"), "rubric renders as a checklist: {md}");
    assert!(md.contains("**Denied:** edit"), "permission intent is shown: {md}");

    // A missing agent is a tool-level error: an isError result, not a protocol
    // error (the model passed a bad name; the server is fine).
    assert!(
        resps[1]["result"]["isError"].as_bool() == Some(true),
        "missing agent must be an isError result: {:?}",
        resps[1]
    );
    // An unknown format is rejected and names the real ones — silently falling
    // back to a default would hide a typo in a harness config.
    let err = resps[2]["result"]["content"][0]["text"].as_str().unwrap_or("");
    assert!(err.contains("unknown render format"), "bad format errors: {err}");
    assert!(err.contains("opencode"), "bad format lists what exists: {err}");
}

/// `matcha://agents/<name>` resolves, and an unknown resource URI is an error
/// that says what shape was expected.
#[test]
fn mcp_agent_resource_resolves_and_unknown_errors() {
    let db = temp_db("agent-res");
    let cfg = temp_config("agent-res");
    let _ = std::fs::remove_file(&db);
    std::fs::write(&cfg, "[embed]\nprovider = \"none\"\n").unwrap();
    seed(&db, &cfg);
    seed_agents(&db, &cfg);

    let resps = rpc(
        &db,
        &cfg,
        &[
            r#"{"jsonrpc":"2.0","id":1,"method":"resources/read","params":{"uri":"matcha://agents/beta-agent"}}"#,
            r#"{"jsonrpc":"2.0","id":2,"method":"resources/read","params":{"uri":"matcha://agents/nope"}}"#,
            r#"{"jsonrpc":"2.0","id":3,"method":"resources/read","params":{"uri":"matcha://wat/x"}}"#,
        ],
    );

    let text = resps[0]["result"]["contents"][0]["text"].as_str().unwrap().to_string();
    assert!(text.contains("Beta evaluator"), "agent resource resolves: {text}");
    assert!(
        resps[1]["error"].is_object(),
        "a missing agent must error, not return empty: {:?}",
        resps[1]
    );
    let err = resps[2]["error"]["message"].as_str().unwrap_or("");
    assert!(
        err.contains("matcha://skills/<name>") && err.contains("matcha://agents/<name>"),
        "an unknown resource must name the expected shapes: {err}"
    );
}

#[test]
fn mcp_notification_gets_no_response() {
    let db = temp_db("notif");
    let cfg = temp_config("notif");
    let _ = std::fs::remove_file(&db);
    std::fs::write(&cfg, "[embed]\nprovider = \"none\"\n").unwrap();
    seed(&db, &cfg);

    // A notification (no id) must produce no response line.
    let resps = rpc(&db, &cfg, &[r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#]);
    assert!(resps.is_empty(), "notification answered: {resps:?}");
}
/// A parse error must get a -32700 response, not silence: a client that sent a
/// request with an id waits for a reply, and swallowing the bad line leaves it
/// hanging forever.
#[test]
fn mcp_parse_error_gets_a_response() {
    let db = temp_db("parseerr");
    let cfg = temp_config("parseerr");
    let _ = std::fs::remove_file(&db);
    std::fs::write(&cfg, "[embed]\nprovider = \"none\"\n").unwrap();
    seed(&db, &cfg);

    // A malformed line followed by a valid request: the server must answer the
    // bad line (with a null id, since it cannot be parsed) AND the good one.
    let resps = rpc(&db, &cfg, &[
        "not json at all",
        r#"{"jsonrpc":"2.0","id":9,"method":"ping"}"#,
    ]);
    assert_eq!(resps.len(), 2, "both lines must be answered: {resps:?}");
    assert_eq!(resps[0]["error"]["code"].as_i64(), Some(-32700), "parse error code: {:?}", resps[0]);
    assert!(resps[0]["id"].is_null(), "the id is undeterminable from bad input");
    assert!(resps[1]["result"].is_object(), "the valid request still works: {:?}", resps[1]);
}

/// A tool that RAN but failed (bad arguments) is a RESULT with isError:true,
/// not a protocol error. The client must tell "the model passed bad arguments"
/// from "the server is broken".
#[test]
fn mcp_tool_error_is_is_error_not_protocol_error() {
    let db = temp_db("toolerr");
    let cfg = temp_config("toolerr");
    let _ = std::fs::remove_file(&db);
    std::fs::write(&cfg, "[embed]\nprovider = \"none\"\n").unwrap();
    seed(&db, &cfg);

    let resps = rpc(&db, &cfg, &[
        // skill_show with no name: a bad-argument tool failure.
        r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"skill_show","arguments":{}}}"#,
        // An unknown tool: also a tool-level failure.
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"no_such_tool","arguments":{}}}"#,
    ]);
    for (i, r) in resps.iter().enumerate() {
        assert!(
            r["result"]["isError"].as_bool() == Some(true),
            "tool failure {i} must be an isError result, not a protocol error: {r:?}"
        );
        assert!(r["error"].is_null(), "tool failure {i} must NOT be a protocol error: {r:?}");
    }
}

/// A negative k must not become an unlimited LIMIT (which would return the whole
/// table): it is clamped to the default. Observable by seeding MORE skills than
/// the default k — an unlimited/negative LIMIT returns all of them, the clamp
/// returns exactly the default.
#[test]
fn mcp_negative_k_is_clamped() {
    let db = temp_db("negk");
    let cfg = temp_config("negk");
    let _ = std::fs::remove_file(&db);
    std::fs::write(&cfg, "[embed]\nprovider = \"none\"\n").unwrap();
    seed(&db, &cfg);
    // Seed 60 more skills: more than the default k (50), fewer than a
    // huge/unlimited LIMIT would return.
    for i in 0..60 {
        let status = Command::new(bin())
            .env("MATCHA_DB", &db)
            .env("MATCHA_CONFIG", &cfg)
            .args([
                "skill", "add",
                "--name", &format!("filler-{i:03}"),
                "--title", &format!("filler {i}"),
                "--body", "b",
                "--evidence", "{}",
            ])
            .stdout(Stdio::null())
            .status()
            .unwrap();
        assert!(status.success(), "seed filler-{i}");
    }

    let resps = rpc(&db, &cfg, &[
        r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"skill_list","arguments":{"k":-1}}}"#,
    ]);
    let text = resps[0]["result"]["content"][0]["text"].as_str().unwrap_or("");
    // Clamped to the default 50: the listing has 50 lines, not 62.
    let lines = text.lines().count();
    assert_eq!(lines, 50, "k:-1 must clamp to the default 50, got {lines} lines");
    assert!(resps[0]["result"]["isError"].is_null(), "a clamped k is not an error");
}

/// An oversized stdin line must be refused with a protocol error, not buffered
/// unbounded: a client sending a megabyte-scale "line" is a bug or an attack,
/// and the server's memory stays bounded either way. The response is a
/// -32600 invalid-request error with a null id (the id cannot be determined
/// from unparseable input).
#[test]
fn mcp_oversized_line_is_refused() {
    let db = temp_db("oversize");
    let cfg = temp_config("oversize");
    let _ = std::fs::remove_file(&db);
    std::fs::write(&cfg, "[embed]\nprovider = \"none\"\n").unwrap();
    seed(&db, &cfg);

    // A line just over 1 MiB: 1 MiB + 1 KiB of 'x' inside a JSON string.
    let big = format!(r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"skill_list","arguments":{{"k":{}}}}}}}"#, "9".repeat(1024 * 1024 + 1024));
    assert!(big.len() > 1024 * 1024, "the test line must exceed the cap");

    let resps = rpc(&db, &cfg, &[&big]);
    assert_eq!(resps.len(), 1, "the oversized line must get one response");
    let err = &resps[0]["error"];
    assert!(err.is_object(), "the oversized line must produce an error: {resps:?}");
    assert_eq!(err["code"].as_i64().unwrap(), -32600, "invalid request: {err}");
    assert!(err["message"].as_str().unwrap().contains("exceeds"), "{err}");
    assert!(resps[0]["id"].is_null(), "the id cannot be determined: {resps:?}");
}
