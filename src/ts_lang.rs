// ---- per-language tree-sitter grammar + capture query entry  ----
// Pure, db-free: each language is an entry keyed by extension (`.go`, `.py`, …).
// Adding a language = a grammar dep + a new entry here with a query.

use std::collections::HashMap;
use std::sync::OnceLock;

use tree_sitter::Language;

pub struct LangEntry<'a> {
    pub language: Language,
    pub query: &'a str,
    /// Ancestor node kind → its name field. A definition inside one gets its
    /// name prefixed `Class.name`, and a func inside an impl gets kind `method`.
    pub class_nodes: HashMap<String, String>,
    /// doc is the first string statement of the body (Python docstring).
    pub docstring: bool,
}

/// The extension → grammar entry map.
/// Nodes the query `@recv` captures (go methods) and class-scope fields are
/// per-language; the query strings use the nvim/tree-sitter convention:
/// @definition.<kind> on the whole node, @name on the identifier, optional @recv.
pub fn langs() -> &'static HashMap<&'static str, LangEntry<'static>> {
    static LANGS: OnceLock<HashMap<&'static str, LangEntry<'static>>> = OnceLock::new();
    LANGS.get_or_init(|| {
        let mut m: HashMap<&'static str, LangEntry<'static>> = HashMap::new();
    // .go — functions, methods (receiver), types
    m.insert(
        ".go",
        LangEntry {
            language: tree_sitter_go::LANGUAGE.into(),
            query: "(function_declaration name: (identifier) @name) @definition.func\n(method_declaration receiver: (parameter_list (parameter_declaration type: [(type_identifier) (pointer_type (type_identifier))] @recv)) name: (field_identifier) @name) @definition.method\n(type_declaration (type_spec name: (type_identifier) @name)) @definition.type",
            class_nodes: HashMap::new(),
            docstring: false,
        },
    );
    // .py — functions, classes (docstring style)
    m.insert(
        ".py",
        LangEntry {
            language: tree_sitter_python::LANGUAGE.into(),
            query: "(function_definition name: (identifier) @name) @definition.func\n(class_definition name: (identifier) @name) @definition.class",
            class_nodes: HashMap::from([("class_definition".to_string(), "name".to_string())]),
            docstring: true,
        },
    );
    // .rs — functions, structs, enums, traits (methods prefixed via impl_item)
    m.insert(
        ".rs",
        LangEntry {
            language: tree_sitter_rust::LANGUAGE.into(),
            query: "(function_item name: (identifier) @name) @definition.func\n(struct_item name: (type_identifier) @name) @definition.type\n(enum_item name: (type_identifier) @name) @definition.type\n(trait_item name: (type_identifier) @name) @definition.type",
            class_nodes: HashMap::from([("impl_item".to_string(), "type".to_string())]),
            docstring: false,
        },
    );
    // .ts / .tsx — functions, methods, classes, interfaces, type aliases, enums, arrow functions
    let ts_lang = tree_sitter_typescript::LANGUAGE_TYPESCRIPT;
    let tsx_lang = tree_sitter_typescript::LANGUAGE_TSX;
    let ts_query = "(function_declaration name: (identifier) @name) @definition.func\n(method_definition name: (property_identifier) @name) @definition.method\n(class_declaration name: (type_identifier) @name) @definition.class\n(interface_declaration name: (type_identifier) @name) @definition.type\n(type_alias_declaration name: (type_identifier) @name) @definition.type\n(enum_declaration name: (identifier) @name) @definition.type\n(lexical_declaration (variable_declarator name: (identifier) @name value: [(arrow_function) (function_expression)])) @definition.func";
    m.insert(
        ".ts",
        LangEntry {
            language: ts_lang.into(),
            query: ts_query,
            class_nodes: HashMap::from([("class_declaration".to_string(), "name".to_string())]),
            docstring: false,
        },
    );
    m.insert(
        ".tsx",
        LangEntry {
            language: tsx_lang.into(),
            query: ts_query,
            class_nodes: HashMap::from([("class_declaration".to_string(), "name".to_string())]),
            docstring: false,
        },
    );
    // .java — classes, interfaces, enums, methods, constructors
    m.insert(
        ".java",
        LangEntry {
            language: tree_sitter_java::LANGUAGE.into(),
            query: "(class_declaration name: (identifier) @name) @definition.class\n(interface_declaration name: (identifier) @name) @definition.type\n(enum_declaration name: (identifier) @name) @definition.type\n(method_declaration name: (identifier) @name) @definition.method\n(constructor_declaration name: (identifier) @name) @definition.method",
            class_nodes: HashMap::from([
                ("class_declaration".to_string(), "name".to_string()),
                ("interface_declaration".to_string(), "name".to_string()),
                ("enum_declaration".to_string(), "name".to_string()),
            ]),
            docstring: false,
        },
    );
    // .sh / .bash — functions
    m.insert(
        ".sh",
        LangEntry {
            language: tree_sitter_bash::LANGUAGE.into(),
            query: "(function_definition name: (word) @name) @definition.func",
            class_nodes: HashMap::new(),
            docstring: false,
        },
    );
    m.insert(
        ".bash",
        LangEntry {
            language: tree_sitter_bash::LANGUAGE.into(),
            query: "(function_definition name: (word) @name) @definition.func",
            class_nodes: HashMap::new(),
            docstring: false,
        },
    );
    // .zig — functions, types (struct/enum declarations)
    m.insert(
        ".zig",
        LangEntry {
            language: tree_sitter_zig::LANGUAGE.into(),
            query: "(function_declaration name: (identifier) @name) @definition.func\n(variable_declaration (identifier) @name (struct_declaration)) @definition.type\n(variable_declaration (identifier) @name (enum_declaration)) @definition.type",
            class_nodes: HashMap::new(),
            docstring: false,
        },
    );
    // .swift — functions, classes, protocols
    m.insert(
        ".swift",
        LangEntry {
            language: tree_sitter_swift::LANGUAGE.into(),
            query: "(function_declaration name: (simple_identifier) @name) @definition.func\n(class_declaration name: (type_identifier) @name) @definition.class\n(protocol_declaration name: (type_identifier) @name) @definition.type",
            class_nodes: HashMap::from([
                ("class_declaration".to_string(), "name".to_string()),
                ("protocol_declaration".to_string(), "name".to_string()),
            ]),
            docstring: false,
        },
    );
    // .sql — SQL grammar (dbt files fall back to jinja below if nothing parses)
    m.insert(
        ".sql",
        LangEntry {
            language: tree_sitter_sequel::LANGUAGE.into(),
            query: "(create_table (object_reference name: (identifier) @name)) @definition.table\n(create_view (object_reference name: (identifier) @name)) @definition.view\n(create_materialized_view (object_reference name: (identifier) @name)) @definition.view\n(create_function (object_reference name: (identifier) @name)) @definition.func\n(create_index (identifier) @name) @definition.index",
            class_nodes: HashMap::new(),
            docstring: false,
        },
    );
    // .jinja / .j2 — {% macro %} definitions (also the dbt fallback)
    m.insert(
        ".jinja",
        LangEntry {
            language: tree_sitter_jinja::language(),
            query: "(macro_statement (function_call (identifier) @name)) @definition.macro",
            class_nodes: HashMap::new(),
            docstring: false,
        },
    );
    m.insert(
        ".j2",
        LangEntry {
            language: tree_sitter_jinja::language(),
            query: "(macro_statement (function_call (identifier) @name)) @definition.macro",
            class_nodes: HashMap::new(),
            docstring: false,
        },
    );
        m
    })
}

/// Does this extension have a capture query? .md is handled by a walker instead.
/// .md is not a capture-query language; it's handled by a walker.
pub fn is_code(ext: &str) -> bool {
    langs().contains_key(ext)
}

/// Directories skipped by the walk — caches, virtualenvs, build artifacts.
pub fn skip_dir(name: &str) -> bool {
    matches!(
        name,
        ".git" | ".claude" | "node_modules" | "vendor" | ".venv" | "dist" | "build" | "venv" |
        ".tox" | ".nox" | "site-packages" | "__pycache__" | ".pytest_cache" | ".mypy_cache" |
        ".ruff_cache" | ".eggs" | "__pypackages__"
    )
}
