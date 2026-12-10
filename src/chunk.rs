// ---- chunk type + pure helpers ---------------------------------------------
// Pure, db-free: the chunk shape, embedded-input text, and text utilities.
// Everything here is directly unit-testable.

use anyhow::{anyhow, Result};

#[derive(Debug, Clone, PartialEq)]
pub struct Chunk {
    pub key: String,
    pub path: String,
    pub kind: String,
    pub name: String,
    pub signature: String,
    pub doc: String,
    pub start_line: usize,
    pub end_line: usize,
}

impl Chunk {
    /// The text that gets embedded: kind + name + signature + doc, capped.
    pub fn embed_input(&self) -> String {
        truncate(&format!("{} {} {} {}", self.kind, self.name, self.signature, self.doc), 1500)
    }
}

/// Truncate to at most n bytes, at a UTF-8 boundary. Returns the original
/// if it is already shorter. Never splits a rune (an invalid string makes
/// the driver reject the whole statement).
pub fn truncate(s: &str, n: usize) -> String {
    if s.len() <= n {
        return s.to_string();
    }
    let mut end = n;
    while end > 0 && s.as_bytes()[end] & 0xC0 == 0x80 {
        end -= 1;
    }
    s[..end].to_string()
}

/// Hash a content blob — sha256, 16-char hex prefix. Gates re-indexing.
pub fn hash_content(content: &[u8]) -> Result<String> {
    use sha2::{Digest, Sha256};
    let h = Sha256::digest(content);
    let mut s = String::with_capacity(32);
    for b in &h {
        s.push_str(&format!("{:02x}", b));
    }
    if s.len() < 16 {
        return Err(anyhow!("hash prefix shorter than 16 chars"));
    }
    Ok(s[0..16].to_string())
}

/// Join whitespace runs into single spaces (one-line signature).
pub fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Normalize a comment block to prose: strip sigils, trim, cap at 800 bytes.
pub fn clean_comment(s: &str) -> String {
    let mut lines: Vec<String> = Vec::new();
    for l in s.split('\n') {
        let l = l.trim();
        let l = l.strip_prefix("///").unwrap_or(l);
        let l = l.strip_prefix("//").unwrap_or(l);
        let l = l.strip_prefix("/*").unwrap_or(l);
        let l = l.strip_suffix("*/").unwrap_or(l);
        let l2 = l.trim();
        let l = l2.strip_prefix("* ").unwrap_or(l2);
        let l = l.strip_prefix("{#").unwrap_or(l);
        let l = l.strip_suffix("#}").unwrap_or(l);
        let l = l.strip_prefix("#").unwrap_or(l);
        let l = l.strip_prefix("--").unwrap_or(l);
        lines.push(l.trim().to_string());
    }
    truncate(&lines.join("\n"), 800)
}
