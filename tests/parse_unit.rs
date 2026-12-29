// Pure parse pipeline: tree-sitter languages, markdown walker, chunk helpers.

use matcha::chunk::{hash_content, one_line, truncate, Chunk};
use matcha::ts_parse::{parse_markdown, parse_tree_sitter};
use matcha::ts_lang::{langs, LangEntry};

fn lang<'a>(ext: &str) -> &'a LangEntry<'a> {
    langs().get(ext).unwrap_or_else(|| panic!("no grammar for {ext}"))
}

fn chunk_names(chunks: &[Chunk]) -> Vec<String> {
    chunks.iter().map(|c| c.name.clone()).collect()
}

#[test]
fn go_functions_and_methods_and_types() {
    let src = "package main\n\n// doc for doThing\nfunc doThing(x int) int {\n    return x\n}\n\ntype Server struct {\n    Host string\n}\n\nfunc (s *Server) Serve() {}\n";
    let chunks = parse_tree_sitter("main.go", src.as_bytes(), lang(".go")).unwrap();
    let names = chunk_names(&chunks);
    assert!(names.contains(&"doThing".to_string()), "expected doThing, got {names:?}");
    assert!(names.contains(&"Server".to_string()), "expected Server, got {names:?}");
    assert!(names.contains(&"Server.Serve".to_string()), "expected Server.Serve method, got {names:?}");
    let serve = chunks.iter().find(|c| c.name == "Server.Serve").unwrap();
    assert_eq!(serve.kind, "method");
    let do_thing = chunks.iter().find(|c| c.name == "doThing").unwrap();
    assert_eq!(do_thing.doc, "doc for doThing");
    assert_eq!(do_thing.signature, "func doThing(x int) int");
    assert_eq!(do_thing.kind, "func");
}

#[test]
fn rust_functions_structs_enums() {
    let src = "// doc for Widget\nstruct Widget {\n    name: String\n}\n\nfn build(x: i32) -> i32 {\n    x\n}\n\nenum Color {\n    Red,\n    Blue,\n}\n";
    let chunks = parse_tree_sitter("w.rs", src.as_bytes(), lang(".rs")).unwrap();
    let names = chunk_names(&chunks);
    assert!(names.contains(&"Widget".to_string()));
    assert!(names.contains(&"build".to_string()));
    assert!(names.contains(&"Color".to_string()));
    let widget = chunks.iter().find(|c| c.name == "Widget").unwrap();
    assert_eq!(widget.kind, "type");
    assert_eq!(widget.doc, "doc for Widget");
}

#[test]
fn python_functions_classes_docstrings() {
    let src = "\"\"\"Module doc.\"\"\"\n\nclass Widget:\n    \"\"\"Widget doc.\"\"\"\n    pass\n\ndef build(x):\n    \"\"\"Build a widget.\"\"\"\n    return x\n";
    let chunks = parse_tree_sitter("w.py", src.as_bytes(), lang(".py")).unwrap();
    let names = chunk_names(&chunks);
    assert!(names.contains(&"Widget".to_string()));
    assert!(names.contains(&"build".to_string()));
    // methods prefixed via class scope
    let build = chunks.iter().find(|c| c.name == "build").unwrap();
    assert!(build.doc.contains("Build a widget"), "doc was: {:?}", build.doc);
    let widget_fn = chunks.iter().find(|c| c.name == "Widget").unwrap();
    assert!(widget_fn.doc.contains("Widget doc"), "doc was: {:?}", widget_fn.doc);
}

#[test]
fn ts_classes_methods_functions() {
    let src = "// Greeter doc\nclass Greeter {\n    hello() {}\n}\n\nfunction greet(): string {\n    return 'hi'\n}\n";
    let chunks = parse_tree_sitter("g.ts", src.as_bytes(), lang(".ts")).unwrap();
    let names = chunk_names(&chunks);
    assert!(names.contains(&"Greeter".to_string()));
    assert!(names.contains(&"hello".to_string()) || names.contains(&"Greeter.hello".to_string()), "got {names:?}");
    assert!(names.contains(&"greet".to_string()));
}

#[test]
fn sql_tables_and_dbt_fallback() {
    let src = "CREATE TABLE widgets (id INTEGER);\nCREATE VIEW v AS SELECT * FROM widgets;\n";
    let chunks = parse_tree_sitter("w.sql", src.as_bytes(), lang(".sql")).unwrap();
    assert!(chunk_names(&chunks).contains(&"widgets".to_string()), "table: {chunks:?}");
    // The .sql capture query maps create_view → @definition.view, so a view
    // is a chunk with kind "view" and its declared name. Asserted exactly
    // (an earlier version hedged with a tautological disjunction that could
    // never fail).
    let view = chunks.iter().find(|c| c.kind == "view").expect("a view chunk");
    assert_eq!(view.name, "v", "view chunk name: {view:?}");

    // Jinja-template .sql files: no parse under SQL → jinja fallback produces macro
    let jinja = "{% macro widget(id) %}\n  SELECT id\n{% endmacro %}\n";
    let chunks = parse_tree_sitter("w.sql", jinja.as_bytes(), lang(".jinja")).unwrap();
    let names = chunk_names(&chunks);
    assert!(names.contains(&"widget".to_string()), "jinja macro: {names:?}");
}

#[test]
fn markdown_sections() {
    let src = "# Title\n\nintro paragraph\n\n## Details\n\ndetails body\n\n## End\n\nend body\n";
    let chunks = parse_markdown("doc.md", src.as_bytes()).unwrap();
    let names = chunk_names(&chunks);
    assert!(names.contains(&"Title".to_string()), "math: {names:?}");
    assert!(names.contains(&"Details".to_string()), "math: {names:?}");
    assert!(names.contains(&"End".to_string()), "math: {names:?}");
    let details = chunks.iter().find(|c| c.name == "Details").unwrap();
    assert!(details.doc.contains("details body"), "doc: {:?}", details.doc);
    assert_eq!(details.kind, "section");
}

#[test]
fn chunk_key_and_embed_input() {
    let c = Chunk {
        key: "doc.md::section::Details".to_string(),
        path: "doc.md".to_string(),
        kind: "section".to_string(),
        name: "Details".to_string(),
        signature: "".to_string(),
        doc: "body".to_string(),
        start_line: 1,
        end_line: 2,
    };
    let input = c.embed_input();
    assert!(input.contains("Details"));
    assert!(input.contains("section"));
}

#[test]
fn truncate_and_one_line_and_clean_comment() {
    assert_eq!(truncate("short", 10), "short");
    assert_eq!(truncate(&"x".repeat(20), 5), "xxxxx");
    assert_eq!(one_line("a\n  b\nc"), "a b c");
    assert_eq!(truncate("héllo", 4), "hél");
    // UTF-8 boundary: don't split a rune
    let s = "aéb";
    assert_eq!(truncate(s, 2), "a");  // é is 2 bytes
}

#[test]
fn hash_gate_identical_content_identical_hash() {
    let h1 = hash_content(b"same content").unwrap();
    let h2 = hash_content(b"same content").unwrap();
    assert_eq!(h1, h2);
    let h3 = hash_content(b"other content").unwrap();
    assert_ne!(h1, h3);
}

#[test]
fn markdown_setext_frontmatter_and_crlf() {
    // YAML frontmatter between `---` fences is a multi-line setext heading to
    // the tree-sitter markdown grammar (the closing `---` underlines it); the
    // pure-Rust parser must preserve that exact chunk.
    let src = "---\nname: demo\ndescription: >\n  line one\n  line two\n---\n\n# Real\n\nbody\n";
    let chunks = parse_markdown("skill.md", src.as_bytes()).unwrap();
    assert_eq!(chunks.len(), 2, "{chunks:?}");
    assert_eq!(chunks[0].name, "name: demo\ndescription: >\n  line one\n  line two");
    assert_eq!(chunks[0].start_line, 2);
    assert_eq!(chunks[1].name, "Real");
    assert_eq!(chunks[1].doc, "body");

    let crlf = parse_markdown("doc.md", b"# T\r\nbody\r\n## S\r\n").unwrap();
    assert_eq!(chunk_names(&crlf), vec!["T".to_string(), "S".to_string()]);
    assert_eq!(crlf[0].doc, "body");
}

#[test]
fn markdown_ignores_fenced_and_indented_code_and_html() {
    let src = "```\n# not a heading\n```\n    # indented code\n<div>\n# html block\n</div>\n\n# real\n";
    let chunks = parse_markdown("doc.md", src.as_bytes()).unwrap();
    assert_eq!(chunk_names(&chunks), vec!["real".to_string()]);
}

#[test]
fn markdown_malformed_table_does_not_abort() {
    // Minimized from engram/docs/math_notes/WAVE5B_POSTG_H2_REDTEAM_FOLLOWUP.md,
    // the file that made tree-sitter-markdown-updated's C++ external scanner
    // throw an `int` across the C/Rust FFI boundary (std::terminate / SIGABRT).
    let src = "g|||\n-|-|-\n|orrections** | **PARTIAL** | Fixed and verified: ` with correct lowering sign and values (context_q `0.001061`/held `0.05167`; product `0.008527`/`0.04628`; role_table `-0.000362`/`-0.001197`; coincidence `-0.000351`/`-0.006309`; order `7.51e-6`); added `context_mean .0243` and `product_skip_gain .00154` gradients (match `l2_mean`); qualified boundary-error coherence vs H1b parameter-gradient FD; G/H \"ID train only\" plus OOD-train negative values; A dim-87 hidden-ref caveat; rank threshold `1e-3*max(1,||/";
    let chunks = parse_markdown("doc.md", src.as_bytes()).unwrap();
    assert!(chunks.is_empty(), "a table-only doc has no heading chunks: {chunks:?}");
}
