// ---- pure tree-sitter parse pipeline ----------------------------------------
// No db, no fs, no embedding: content + language entry → chunks. Everything here
// is verifiable by tests.

use anyhow::{anyhow, Result};
use tree_sitter::{Parser, Query, QueryCursor, StreamingIterator};

use crate::chunk::{clean_comment, one_line, truncate, Chunk};
use crate::ts_lang::LangEntry;

// ---- doc extraction ----

/// Python-style docstring: a bare string statement as the first named child of
/// the definition's body block (expression_statement wrapper stripped).
pub fn ts_docstring(def: &tree_sitter::Node, code: &[u8]) -> String {
    let body = match def.child_by_field_name("body") {
        Some(b) => b,
        None => return "".to_string(),
    };
    if body.named_child_count() == 0 {
        return "".to_string();
    }
    let mut node = match body.named_child(0) {
        Some(n) => n,
        None => return "".to_string(),
    };
    if node.kind() == "expression_statement" {
        node = match node.named_child(0) {
            Some(n) => n,
            None => return "".to_string(),
        };
    }
    if node.kind() != "string" {
        return "".to_string();
    }
    let s = node.utf8_text(code).unwrap_or_default();
    let s = s.trim_start_matches('"').trim_start_matches('\'').trim_end_matches('"').trim_end_matches('\'');
    truncate(s.trim(), 800)
}

/// Comment block directly above the definition (contiguous, no blank-line gap).
/// Handles //, /* */, ///, #, {# #}, --. Two wrapper cases walk past the
/// comment to the definition: an `export ...` statement that owns both, and
/// attribute lines (`#[derive(...)]`, `@Decorator`) between comment and def —
/// the attribute is the def's previous sibling, so walk back over the chain.
pub fn ts_doc_comment(def: &tree_sitter::Node, code: &[u8]) -> String {
    let mut def_start = *def;
    // Attribute wrapper: the def's previous sibling is an attribute chain;
    // the doc comment sits above the chain, so walk back over it.
    let mut n = def.prev_named_sibling();
    while let Some(sib) = n {
        let k = sib.kind();
        if k.contains("attribute") || k.contains("annotation") || k.contains("decorator") {
            def_start = sib;
            n = sib.prev_named_sibling();
        } else {
            break;
        }
    }
    // `export ...` statement wrapper: the comment may be above the statement.
    let is_comment_sibling = def_start.prev_named_sibling().map(|s| s.kind().contains("comment")).unwrap_or(false);
    if !is_comment_sibling {
        if let Some(pp) = def_start.parent() {
            let p_prev = pp.prev_named_sibling().map(|s| s.kind().contains("comment")).unwrap_or(false);
            if p_prev && pp.kind().ends_with("statement") {
                def_start = pp;
            }
        }
    }

    let mut parts: Vec<String> = Vec::new();
    let mut prev_line = def_start.start_position().row;
    let mut n = def_start.prev_named_sibling();
    while let Some(sibling) = n {
        // Template grammars (jinja) interleave whitespace-only nodes; skip them.
        let text = sibling.utf8_text(code).unwrap_or_default();
        if text.trim().is_empty() {
            n = sibling.prev_named_sibling();
            continue;
        }
        if !sibling.kind().contains("comment") {
            break;
        }
        // Only comments adjacent to the definition (no blank-line gap).
        if sibling.end_position().row + 1 < prev_line && sibling.end_position().row != prev_line {
            break;
        }
        prev_line = sibling.start_position().row;
        parts.insert(0, clean_comment(sibling.utf8_text(code).unwrap_or_default()));
        n = sibling.prev_named_sibling();
    }
    truncate(parts.join("\n").trim(), 800)
}

/// The definition text up to its body (or the whole node, capped).
pub fn ts_signature(def: &tree_sitter::Node, code: &[u8]) -> String {
    let mut end = def.end_byte();
    if let Some(body) = def.child_by_field_name("body") {
        end = body.start_byte();
    }
    let sig = std::str::from_utf8(&code[def.start_byte()..end]).unwrap_or_default();
    one_line(&truncate(sig, 300))
}

/// The parse pipeline — grammar → query matches → chunks.
pub fn parse_tree_sitter(rel: &str, content: &[u8], lang: &LangEntry) -> Result<Vec<Chunk>> {
    let mut parser = Parser::new();
    parser.set_language(&lang.language).map_err(|e| anyhow!("set_language: {e}"))?;
    let tree = parser.parse(content, None).ok_or_else(|| anyhow!("parse returned no tree"))?;

    let query = Query::new(&lang.language, lang.query).map_err(|e| anyhow!("bad query: {e}"))?;
    let mut cursor = QueryCursor::new();
    let mut matches = cursor.matches(&query, tree.root_node(), content);

    let mut out: Vec<Chunk> = Vec::new();
    while let Some(m) = matches.next() {
        let mut def: Option<tree_sitter::Node> = None;
        let mut name_node: Option<tree_sitter::Node> = None;
        let mut recv_node: Option<tree_sitter::Node> = None;
        let mut kind = String::new();
        for c in m.captures() {
            let cap_name = query.capture_names()[c.index as usize];
            if let Some(k) = cap_name.strip_prefix("definition.") {
                def = Some(c.node);
                kind = k.to_string();
            } else if cap_name == "name" {
                name_node = Some(c.node);
            } else if cap_name == "recv" {
                recv_node = Some(c.node);
            }
        }
        if def.is_none() || name_node.is_none() {
            continue;
        }
        let def = def.unwrap();
        let mut name = name_node.unwrap().utf8_text(content).unwrap_or_default().to_string();
        let mut kind = kind.to_string();
        if let Some(recv) = recv_node {
            // Receiver captures: trim the leading `*` (e.g. `*Server` → `Server`).
            let recv_text = recv.utf8_text(content).unwrap_or_default();
            let recv_text = recv_text.trim_start_matches('*');
            name = format!("{recv_text}.{name}");
        } else if !lang.class_nodes.is_empty() {
            // Prefix func names with the class/interface/enum scope; kind → method.
            let mut p = def.parent();
            while let Some(pp) = p {
                if let Some(field) = lang.class_nodes.get(pp.kind()) {
                    if let Some(cn) = pp.child_by_field_name(field) {
                        if pp.id() != def.id() {
                            name = format!("{}.{}", cn.utf8_text(content).unwrap_or_default(), name);
                            if kind == "func" {
                                kind = "method".to_string();
                            }
                        }
                    }
                    break;
                }
                p = pp.parent();
            }
        }

        let mut doc = "".to_string();
        if lang.docstring {
            doc = ts_docstring(&def, content);
        }
        if doc.is_empty() {
            doc = ts_doc_comment(&def, content);
        }

        out.push(Chunk {
            key: format!("{rel}::{}::{}", kind, name),
            path: rel.to_string(),
            kind,
            name,
            signature: ts_signature(&def, content),
            doc,
            start_line: def.start_position().row + 1,
            end_line: def.end_position().row + 1,
        });
    }
    Ok(out)
}

// ---- markdown walker: sections via headings (no capture query) ----

pub struct Heading {
    pub name: String,
    pub start_byte: usize,
    pub body_start: usize,
    pub line: usize,
}

/// Parse a markdown doc into one chunk per heading; the section body (capped)
/// is the doc text so prose is semantically searchable.
pub fn parse_markdown(rel: &str, content: &[u8]) -> Result<Vec<Chunk>> {
    let lang = tree_sitter_markdown_updated::language();
    let code = content;
    let mut parser = Parser::new();
    parser.set_language(&lang).map_err(|e| anyhow!("set_language markdown: {e}"))?;
    let tree = parser.parse(code, None).ok_or_else(|| anyhow!("parse returned no tree"))?;

    let mut heads: Vec<Heading> = Vec::new();
    let mut cur = tree.root_node().walk();
    let mut stack: Vec<tree_sitter::Node> = vec![tree.root_node()];
    while let Some(node) = stack.pop() {
        for child in node.named_children(&mut cur).collect::<Vec<_>>() {
            if child.kind() == "atx_heading" || child.kind() == "setext_heading" {
                // Name = heading_content (the inline content)
                let tc = child.children(&mut cur).find(|c| c.kind() == "heading_content");
                let name = tc
                    .map(|t| t.utf8_text(code).unwrap_or_default().trim().to_string())
                    .unwrap_or_default();
                if !name.is_empty() {
                    heads.push(Heading {
                        name,
                        start_byte: child.start_byte(),
                        body_start: child.end_byte(),
                        line: child.start_position().row + 1,
                    });
                }
            }
            stack.push(child);
        }
    }

    heads.sort_by_key(|a| a.start_byte);

    let mut out = Vec::new();
    for i in 0..heads.len() {
        let h = &heads[i];
        let doc_end = if i + 1 < heads.len() { heads[i + 1].start_byte } else { code.len() };
        // end_line defaults to 1 + number of newlines for the last section
        let end_line = if i + 1 < heads.len() {
            heads[i + 1].line - 1
        } else {
            std::str::from_utf8(content).map(|c| c.split('\n').count()).unwrap_or(1) + 1
        };
        let doc = if doc_end > h.body_start {
            truncate(std::str::from_utf8(&code[h.body_start..doc_end]).unwrap_or_default().trim(), 1200)
        } else {
            "".to_string()
        };
        out.push(Chunk {
            key: format!("{rel}::section::{}", h.name),
            path: rel.to_string(),
            kind: "section".to_string(),
            name: h.name.clone(),
            signature: "".to_string(),
            doc,
            start_line: h.line,
            end_line,
        });
    }
    Ok(out)
}
