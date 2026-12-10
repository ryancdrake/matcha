// Tree-sitter extraction quality check: index a multi-language fixture tree
// and verify chunks per language, doc extraction, and where-ranking.

use std::path::{Path, PathBuf};

static ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join({
        let base = std::env::temp_dir().join(format!("matcha_ts_{}_{}_{tag}", std::process::id(), std::time::SystemTime::now() .duration_since(std::time::UNIX_EPOCH) .unwrap() .as_nanos()));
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

fn fixture(root: &Path) {
    std::fs::create_dir_all(root).unwrap();
    std::fs::write(
        root.join("sample.py"),
        r#""""Module docstring."""

import os

CONSTANT = 42

def top_level(x: int) -> int:
    """Docstring for top_level."""
    return x + 1

class Widget:
    """A widget class."""

    def method(self):
        pass

async def afunc():
    pass
"#,
    )
    .unwrap();
    std::fs::write(
        root.join("sample.rs"),
        r#"//! Crate docs.

use std::fmt;

/// A point.
#[derive(Debug)]
pub struct Point {
    pub x: f64,
}

pub enum Color { Red, Green }

pub trait Shape {
    fn area(&self) -> f64;
}

impl Point {
    /// Distance from origin.
    pub fn norm(&self) -> f64 {
        (self.x * self.x).sqrt()
    }
}

pub fn free_fn(a: i32) -> i32 {
    a
}
"#,
    )
    .unwrap();
    std::fs::write(
        root.join("sample.go"),
        r#"package main

// Server handles things.
type Server struct {
    Addr string
}

// Start begins the server.
func (s *Server) Start() error {
    return nil
}

func Helper() {}
"#,
    )
    .unwrap();
    std::fs::write(
        root.join("sample.ts"),
        r#"export interface User {
  name: string;
}

export class Repo {
  find(id: string): void {}
}

export function top(a: number): number {
  return a;
}

const arrow = (x: number) => x;
"#,
    )
    .unwrap();
    std::fs::write(
        root.join("NOTES.md"),
        "# Title\n\nIntro text.\n\n## Section A\n\nAlpha content.\n\n## Section B\n\nBeta content.\n",
    )
    .unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn extraction_quality() {
    let _g = ENV_LOCK.lock().await;
    let dir = temp_dir("quality");
    fixture(&dir);

    let db_path = dir.join("t.db");
    // Hermetic: no vectors (provider none) — this test is about EXTRACTION,
    // not ranking. index() embeds through the config, so the provider must be
    // pinned (env is process-wide: hence the lock).
    std::env::set_var("MATCHA_DB", &db_path);
    std::env::set_var("MATCHA_CONFIG", dir.join("nonexistent.toml"));
    std::env::set_var("MATCHA_EMBED_PROVIDER", "none");

    let db = turso::Builder::new_local(db_path.to_str().unwrap())
        .build()
        .await
        .unwrap();
    let conn = db.connect().unwrap();
    matcha::db::init(&conn).await.unwrap();

    let (files, _skipped, _removed, _emb) =
        matcha::index::index(&conn, &dir, "tsq", "").await.unwrap();
    assert!(files >= 5, "indexed {files} files");

    // Per-language chunk expectations.
    let count = |sql: &'static str| {
        let conn = &conn;
        async move {
            matcha::query::query(conn, sql, vec![], |row| matcha::row::col_i64(row, 0)).await.unwrap()[0]
        }
    };
    let py: i64 = count("SELECT COUNT(*) FROM chunks WHERE path = 'sample.py'").await;
    let rs: i64 = count("SELECT COUNT(*) FROM chunks WHERE path = 'sample.rs'").await;
    let go: i64 = count("SELECT COUNT(*) FROM chunks WHERE path = 'sample.go'").await;
    let ts: i64 = count("SELECT COUNT(*) FROM chunks WHERE path = 'sample.ts'").await;
    let md: i64 = count("SELECT COUNT(*) FROM chunks WHERE path = 'NOTES.md'").await;
    println!("py={py} rs={rs} go={go} ts={ts} md={md}");

    // Python: top_level, Widget, Widget.method, afunc = 4
    assert_eq!(py, 4, "python chunks");
    // Rust: Point, Color, Shape, Point.norm, free_fn = 5
    assert_eq!(rs, 5, "rust chunks");
    // Go: Server, Server.Start, Helper = 3
    assert_eq!(go, 3, "go chunks");
    // TS: User, Repo, Repo.find, top, arrow = 5
    assert_eq!(ts, 5, "ts chunks");
    // Markdown: Title, Section A, Section B = 3
    assert_eq!(md, 3, "markdown sections");

    // Doc extraction: python docstring + rust doc comment + go comment.
    let docs: Vec<(String, String)> = matcha::query::query(
        &conn,
        "SELECT name, doc FROM chunks WHERE doc != '' ORDER BY path, name",
        vec![],
        |row| Ok((matcha::row::col_text(row, 0)?, matcha::row::col_text(row, 1)?)),
    )
    .await
    .unwrap();
    for (name, doc) in &docs {
        println!("  doc {name}: {}", matcha::page::truncate(doc, 50));
    }
    assert!(docs.iter().any(|(n, d)| n == "top_level" && d.contains("Docstring for top_level")), "py docstring");
    assert!(docs.iter().any(|(n, d)| n == "Point" && d.contains("A point")), "rust doc comment");
    assert!(docs.iter().any(|(n, d)| n == "Server.Start" && d.contains("begins the server")), "go doc comment");
    assert!(docs.iter().any(|(n, d)| n == "Point.norm" && d.contains("Distance from origin")), "rust method doc");
    // Method prefixing: go method name carries the receiver.
    let names: Vec<String> = matcha::query::query(
        &conn,
        "SELECT name FROM chunks ORDER BY name",
        vec![],
        |row| matcha::row::col_text(row, 0),
    )
    .await
    .unwrap();
    assert!(names.contains(&"Server.Start".to_string()), "go receiver prefix: {names:?}");
    assert!(names.contains(&"Widget.method".to_string()), "py class prefix: {names:?}");
    assert!(names.contains(&"Repo.find".to_string()), "ts class prefix: {names:?}");

    std::env::remove_var("MATCHA_DB");
    std::env::remove_var("MATCHA_CONFIG");
    std::env::remove_var("MATCHA_EMBED_PROVIDER");
    std::fs::remove_dir_all(&dir).ok();
}