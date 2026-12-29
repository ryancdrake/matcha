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
///
/// Pure-Rust heading scanner (no tree-sitter / no C++ external scanner).
/// Extracts ATX headings (`# Title`) and setext headings (`Title\n=====`),
/// ignoring headings inside fenced code blocks, indented code, and HTML
/// blocks. A Markdown grammar's C++ scanner can throw across the FFI
/// boundary on malformed input (process abort the Rust panic boundary cannot
/// catch); a line scanner has no unsafe FFI surface at all.
pub fn parse_markdown(rel: &str, content: &[u8]) -> Result<Vec<Chunk>> {
    struct Line {
        start: usize,
        end: usize, // excluding the trailing `\n` (but including `\r` if CRLF)
    }
    let mut lines: Vec<Line> = Vec::new();
    {
        let mut start = 0usize;
        for (i, &b) in content.iter().enumerate() {
            if b == b'\n' {
                lines.push(Line { start, end: i });
                start = i + 1;
            }
        }
        if start < content.len() {
            lines.push(Line { start, end: content.len() });
        }
    }
    let line_str = |ln: &Line| -> &str {
        // For parsing, strip the CR of CRLF; invalid UTF-8 degrades to "".
        let bytes = &content[ln.start..ln.end];
        let bytes = if bytes.last() == Some(&b'\r') { &bytes[..bytes.len() - 1] } else { bytes };
        std::str::from_utf8(bytes).unwrap_or("")
    };
    let line_text = |ln: &Line| -> &[u8] {
        let bytes = &content[ln.start..ln.end];
        if bytes.last() == Some(&b'\r') { &bytes[..bytes.len() - 1] } else { bytes }
    };
    let indent_of = |b: &[u8]| -> usize {
        let mut n = 0usize;
        for &c in b {
            match c {
                b' ' => n += 1,
                b'\t' => n += 4,
                _ => break,
            }
        }
        n
    };
    let is_blank = |b: &[u8]| b.iter().all(|c| matches!(c, b' ' | b'\t' | b'\r'));
    let is_fence_open = |b: &[u8]| -> Option<(u8, usize)> {
        let ind = indent_of(b);
        if ind > 3 {
            return None;
        }
        let mut i = 0;
        while i < b.len() && b[i] == b' ' { i += 1; }
        if i >= b.len() || (b[i] != b'`' && b[i] != b'~') {
            return None;
        }
        let fc = b[i];
        let mut len = 0;
        while i + len < b.len() && b[i + len] == fc { len += 1; }
        if len < 3 {
            return None;
        }
        Some((fc, len))
    };
    let is_fence_close = |b: &[u8], fc: u8, flen: usize| -> bool {
        let ind = indent_of(b);
        if ind > 3 {
            return false;
        }
        let mut i = 0;
        while i < b.len() && b[i] == b' ' { i += 1; }
        let mut len = 0;
        while i + len < b.len() && b[i + len] == fc { len += 1; }
        if len < flen {
            return false;
        }
        b[i + len..].iter().all(|c| matches!(c, b' ' | b'\t'))
    };
    // ATX heading: returns (offset of first `#` in the line, name).
    let parse_atx = |b: &[u8]| -> Option<(usize, String)> {
        if indent_of(b) > 3 {
            return None;
        }
        let mut i = 0;
        while i < b.len() && b[i] == b' ' { i += 1; }
        let hash_start = i;
        while i < b.len() && b[i] == b'#' { i += 1; }
        let hashes = i - hash_start;
        if hashes == 0 || hashes > 6 {
            return None;
        }
        if i < b.len() && b[i] != b' ' && b[i] != b'\t' {
            return None;
        }
        // Content: strip leading/trailing whitespace, then an optional closing
        // run of `#` (only when preceded by space/tab).
        let mut rest = &b[i..];
        let mut end = rest.len();
        while end > 0 && matches!(rest[end - 1], b' ' | b'\t') { end -= 1; }
        rest = &rest[..end];
        let mut s = 0;
        while s < rest.len() && matches!(rest[s], b' ' | b'\t') { s += 1; }
        rest = &rest[s..];
        // Closing sequence: run of `#` at the end, preceded by whitespace or
        // occupying the whole content.
        let mut e = rest.len();
        while e > 0 && rest[e - 1] == b'#' { e -= 1; }
        if e < rest.len() && (e == 0 || matches!(rest[e - 1], b' ' | b'\t')) {
            rest = &rest[..e];
            while rest.last().map(|c| matches!(c, b' ' | b'\t')).unwrap_or(false) {
                rest = &rest[..rest.len() - 1];
            }
        }
        let name = String::from_utf8_lossy(rest).trim().to_string();
        if name.is_empty() {
            return None;
        }
        Some((hash_start, name))
    };

    // Length of a list marker at the start of `b[k..]` (`- `, `* `, `+ `,
    // or `1. ` / `1) `), including the marker and its following whitespace.
    let list_marker_len = |b: &[u8], k: usize| -> Option<usize> {
        if k >= b.len() { return None; }
        let c = b[k];
        if matches!(c, b'-' | b'*' | b'+') {
            let mut adv = k + 1;
            if adv < b.len() && (b[adv] == b' ' || b[adv] == b'\t') {
                while adv < b.len() && matches!(b[adv], b' ' | b'\t') { adv += 1; }
                return Some(adv);
            }
            return None;
        }
        let mut j = k;
        while j < b.len() && b[j].is_ascii_digit() { j += 1; }
        if j > k && j < b.len() && (b[j] == b'.' || b[j] == b')') && j + 1 < b.len() && matches!(b[j + 1], b' ' | b'\t') {
            let mut adv = j + 1;
            while adv < b.len() && matches!(b[adv], b' ' | b'\t') { adv += 1; }
            return Some(adv);
        }
        None
    };

    let mut heads: Vec<Heading> = Vec::new();
    let mut i = 0usize;
    let mut fence: Option<(u8, usize)> = None;
    let mut in_html = false;
    let mut list_active = false;
    let is_setext_underline = |b: &[u8]| -> Option<u8> {
        let ind = indent_of(b);
        if ind > 3 {
            return None;
        }
        let trimmed = {
            let mut x = b;
            while x.first() == Some(&b' ') { x = &x[1..]; }
            while x.last().map(|c| matches!(c, b' ' | b'\t')).unwrap_or(false) { x = &x[..x.len() - 1]; }
            x
        };
        if trimmed.is_empty() { return None; }
        let c = trimmed[0];
        if c != b'=' && c != b'-' { return None; }
        if trimmed.iter().all(|&x| x == c) { Some(c) } else { None }
    };
    let is_thematic_or_special_break = |b: &[u8]| -> bool {
        let t: Vec<u8> = b.iter().copied().filter(|c| !matches!(c, b' ' | b'\t')).collect();
        if t.len() >= 3 {
            for c in *b"*-_" {
                if t.iter().all(|&x| x == c) { return true; }
            }
        }
        let mut x = b;
        while x.first() == Some(&b' ') { x = &x[1..]; }
        if x.starts_with(b">") || x.starts_with(b"- ") || x.starts_with(b"* ") || x.starts_with(b"+ ") { return true; }
        // ordered list marker: digits then `.` or `)` + space
        let mut j = 0;
        while j < x.len() && x[j].is_ascii_digit() { j += 1; }
        j > 0 && j < x.len() && (x[j] == b'.' || x[j] == b')')
            && x.get(j + 1).is_some_and(|c| *c == b' ' || *c == b'\t')
    };

    while i < lines.len() {
        let ln = &lines[i];
        let raw = line_text(ln);
        if let Some((fc, flen)) = fence {
            if is_fence_close(raw, fc, flen) { fence = None; }
            i += 1;
            continue;
        }
        if is_blank(raw) {
            if in_html { in_html = false; }
            list_active = false;
            i += 1;
            continue;
        }
        if in_html {
            i += 1;
            continue;
        }
        if let Some(op) = is_fence_open(raw) {
            fence = Some(op);
            i += 1;
            continue;
        }
        // HTML block (rough CommonMark type 6/7): a line starting with `<tag`
        // runs until a blank line. Headings inside are not Markdown headings.
        {
            let mut x = raw;
            let mut sp = 0;
            while x.first() == Some(&b' ') && sp < 3 { x = &x[1..]; sp += 1; }
            if x.first() == Some(&b'<') && x.get(1).map(|c| c.is_ascii_alphabetic() || *c == b'/' || *c == b'!' || *c == b'?').unwrap_or(false) {
                in_html = true;
                i += 1;
                continue;
            }
        }
        // Setext underline for the preceding paragraph (walk back to the
        // paragraph start, stopping at blank/special lines/headings/fences).
        if let Some(_c) = is_setext_underline(raw) {
            // Find paragraph start.
            let mut p = i;
            let mut any = false;
            while p > 0 {
                let cand = &lines[p - 1];
                let cb = line_text(cand);
                if is_blank(cb) { break; }
                if is_fence_open(cb).is_some() { break; }
                if is_setext_underline(cb).is_some() { break; }
                if is_thematic_or_special_break(cb) { break; }
                // ATX heading stops the paragraph.
                {
                    let mut x = cb;
                    while x.first() == Some(&b' ') { x = &x[1..]; }
                    if x.first() == Some(&b'#') {
                        let mut h = 0;
                        while h < x.len() && x[h] == b'#' { h += 1; }
                        if (1..=6).contains(&h) && (h == x.len() || matches!(x[h], b' ' | b'\t')) { break; }
                    }
                }
                p -= 1;
                any = true;
            }
            if any {
                let name = (p..i).map(|k| line_str(&lines[k])).collect::<Vec<_>>().join("\n");
                let name = name.trim().to_string();
                if !name.is_empty() {
                    let start_byte = lines[p].start;
                    let body_start = ln.end;
                    heads.push(Heading {
                        name,
                        start_byte,
                        body_start,
                        line: p + 1,
                    });
                    i += 1;
                    continue;
                }
            }
            // Standalone thematic break — ignore.
            i += 1;
            continue;
        }
        // ATX heading, after stripping any blockquote / list-container
        // prefixes (`> # H`, `- # H`, and indented headings inside a list).
        let mut off = 0usize;
        let mut eff: &[u8] = raw;
        let mut had_container = false;
        loop {
            let mut k = 0usize;
            while k < eff.len() && k < 3 && eff[k] == b' ' { k += 1; }
            if k < eff.len() && eff[k] == b'>' {
                let mut adv = k + 1;
                if adv < eff.len() && (eff[adv] == b' ' || eff[adv] == b'\t') { adv += 1; }
                off += adv;
                eff = &eff[adv..];
                had_container = true;
                continue;
            }
            if let Some(adv) = list_marker_len(eff, k) {
                off += adv;
                eff = &eff[adv..];
                had_container = true;
                continue;
            }
            break;
        }
        let starts_list = {
            let mut k = 0usize;
            while k < raw.len() && k < 3 && raw[k] == b' ' { k += 1; }
            list_marker_len(raw, k).is_some()
        };
        if starts_list { list_active = true; }
        if !had_container && list_active {
            // Inside a list item's indented continuation, a heading may sit at
            // deeper indentation than the top-level 0..=3 spaces.
            let mut k = 0usize;
            while k < eff.len() && matches!(eff[k], b' ' | b'\t') { k += 1; }
            if k > 0 {
                off += k;
                eff = &eff[k..];
            }
        }
        if let Some((hash_off, name)) = parse_atx(eff) {
            let start_byte = ln.start + off + hash_off; // offset of first # in line
            let body_start = if ln.end > ln.start && content[ln.end - 1] == b'\r' { ln.end - 1 } else { ln.end };
            heads.push(Heading { name, start_byte, body_start, line: i + 1 });
            i += 1;
            continue;
        }
        // Plain paragraph line: reset list context once a non-indented,
        // non-list line appears.
        if !starts_list {
            let ind = raw.iter().take_while(|&&c| c == b' ' || c == b'\t').count();
            if ind == 0 { list_active = false; }
        }
        i += 1;
    }

    let mut out = Vec::new();
    for i in 0..heads.len() {
        let h = &heads[i];
        let doc_end = if i + 1 < heads.len() { heads[i + 1].start_byte } else { content.len() };
        let end_line = if i + 1 < heads.len() {
            heads[i + 1].line - 1
        } else {
            std::str::from_utf8(content).map(|c| c.split('\n').count()).unwrap_or(1) + 1
        };
        let doc = if doc_end > h.body_start {
            truncate(std::str::from_utf8(&content[h.body_start..doc_end]).unwrap_or_default().trim(), 1200)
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
