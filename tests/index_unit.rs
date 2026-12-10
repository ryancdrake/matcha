// index/where walk, hash gate, delete-removal, and RRF merge against a temp db + fixture tree.

use matcha::db;
use matcha::index;

fn temp_root(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join({
        let base = std::env::temp_dir().join(format!("matcha_idx_{}_{}_{name}", std::process::id(), std::time::SystemTime::now() .duration_since(std::time::UNIX_EPOCH) .unwrap() .as_nanos()));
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

#[tokio::test(flavor = "current_thread")]
async fn index_walk_hash_gate_delete() {
    let root = temp_root("walk");
    let file = root.join("src/widget.rs");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, "// doc\nstruct Widget {\n    name: String\n}\n").unwrap();
    std::fs::write(root.join("notes.md"), "# Guide\n\n## Details\n\nbody text\n").unwrap();
    std::fs::create_dir_all(root.join(".git")).unwrap();

    let path = temp_root("db").join("matcha.db");
    let conn = db::open_central(&path).await.unwrap();
    db::init(&conn).await.unwrap();

    let (files, _skipped, _removed, _embedded) = index::index(&conn, &root, "testproj", "").await.unwrap();
    assert_eq!(files, 2);

    // chunks exist
    let rows = matcha::query::query(
        &conn,
        "SELECT path, kind, name FROM chunks WHERE project = ?1 ORDER BY path",
        vec![turso::Value::Text("testproj".to_string())],
        |row| Ok((matcha::row::col_text(row, 0)?, matcha::row::col_text(row, 1)?, matcha::row::col_text(row, 2)?)),
    ).await.unwrap();
    let names: Vec<String> = rows.iter().map(|r| r.2.clone()).collect();
    assert!(names.contains(&"Widget".to_string()), "names: {names:?}");
    let paths: Vec<String> = rows.iter().map(|r| r.0.clone()).collect();
    assert!(paths.contains(&"notes.md".to_string()), "paths: {paths:?}");

    // unchanged reindex → no-op (hash gate)
    let (files2, _, _, _) = index::index(&conn, &root, "testproj", "").await.unwrap();
    assert_eq!(files2, 0);

    // change file → reindex
    std::fs::write(&file, "// doc2\nstruct Widget {\n    name: String\n    color: String\n}\n").unwrap();
    let (files3, skipped3, _, _) = index::index(&conn, &root, "testproj", "").await.unwrap();
    assert_eq!(files3, 1);
    // Widget re-indexed (hash changed) — skipped includes notes.md unchanged + .git dir (not a file)
    assert!(skipped3 >= 1);

    // delete file → removal
    std::fs::remove_file(&file).unwrap();
    let (files4, _, removed4, _) = index::index(&conn, &root, "testproj", "").await.unwrap();
    assert_eq!(files4, 0);
    assert_eq!(removed4, 1);

    let rows_after = matcha::query::query(
        &conn,
        "SELECT path FROM chunks WHERE project = ?1",
        vec![turso::Value::Text("testproj".to_string())],
        |row| matcha::row::col_text(row, 0),
    ).await.unwrap();
    assert!(!rows_after.contains(&"src/widget.rs".to_string()));

    // --file mode with deleted file
    std::fs::remove_file(root.join("notes.md")).unwrap();
    let (f5, _, _, _) = index::index(&conn, &root, "testproj", root.join("notes.md").to_string_lossy().as_ref()).await.unwrap();
    assert_eq!(f5, 0);

    // files remaining: only notes.md deleted; src/widget.rs was removed already
    let rows_final = matcha::query::query(
        &conn,
        "SELECT path FROM indexed_files WHERE project = ?1",
        vec![turso::Value::Text("testproj".to_string())],
        |row| matcha::row::col_text(row, 0),
    ).await.unwrap();
    assert!(rows_final.is_empty(), "indexed_files: {rows_final:?}");
}

#[tokio::test(flavor = "current_thread")]
async fn index_deleted_file_under_symlinked_root() {
    // Regression: on macOS, temp dirs are symlinks (/var -> /private/var).
    // A deleted file can't be canonicalized, so a raw path fails
    // strip_prefix against the canonical root and the DELETE misses the
    // stored row. The fix canonicalizes the file's PARENT and re-joins.
    // This test builds the same shape explicitly: root reachable only
    // through a symlink, delete a file, expect the row gone.
    let real = temp_root("symreal");
    let file = real.join("notes.md");
    std::fs::write(&file, "# Guide\n\nbody\n").unwrap();
    std::fs::create_dir_all(real.join(".git")).unwrap();

    let path = temp_root("symdb").join("matcha.db");
    let conn = db::open_central(&path).await.unwrap();
    db::init(&conn).await.unwrap();
    index::index(&conn, &real, "testproj", "").await.unwrap();

    let stored = matcha::query::query(
        &conn,
        "SELECT path FROM indexed_files WHERE project = 'testproj'",
        vec![],
        |row| matcha::row::col_text(row, 0),
    )
    .await
    .unwrap();
    assert_eq!(stored, vec!["notes.md".to_string()]);

    // Access the project through a symlink to the real dir.
    let link = std::env::temp_dir().join(format!(
        "matcha_symlink_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::os::unix::fs::symlink(&real, &link).unwrap();

    std::fs::remove_file(&file).unwrap();
    // Delete via the symlinked path (the file arg is a deleted path under a
    // symlinked root — exactly the macOS temp-dir shape).
    let deleted_via_link = link.join("notes.md");
    let (_, _, _, _) = index::index(
        &conn,
        &link,
        "testproj",
        deleted_via_link.to_string_lossy().as_ref(),
    )
    .await
    .unwrap();

    let remaining = matcha::query::query(
        &conn,
        "SELECT path FROM indexed_files WHERE project = 'testproj'",
        vec![],
        |row| matcha::row::col_text(row, 0),
    )
    .await
    .unwrap();
    assert!(
        remaining.is_empty(),
        "deleted file under symlinked root must be dropped: {remaining:?}"
    );
    let _ = std::fs::remove_dir_all(&link);
}

#[tokio::test(flavor = "current_thread")]
async fn where_name_hits_rrf() {
    let root = temp_root("where");
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(root.join("src/widget.rs"), "// doc\nstruct Widget {\n    name: String\n}\n").unwrap();
    std::fs::write(root.join("src/docs.md"), "# Guide\n\n## Details\n\nbody\n").unwrap();
    let path = temp_root("wheredb").join("matcha.db");
    let conn = db::open_central(&path).await.unwrap();
    db::init(&conn).await.unwrap();
    let (files, _, _, _) = index::index(&conn, &root, "testproj", "").await.unwrap();
    assert!(files >= 1);

    // name query: matches Widget and Details sections by exact name match
    let hits = index::r#where(&conn, "Widget", 5, 2.0, Some("testproj")).await.unwrap();
    assert!(hits.iter().any(|(h, _)| h.name == "Widget"), "hits: {hits:?}");

    let hits2 = index::r#where(&conn, "Details", 5, 2.0, Some("testproj")).await.unwrap();
    assert!(hits2.iter().any(|(h, _)| h.name == "Details"), "hits: {hits2:?}");

    // no name match for a meaningless query. `where` is a nearest-neighbor
    // search: under max_d it always returns the closest k, so the result is
    // non-empty even for a query that matches no name — the real invariant is
    // that nothing is NAMED zzzzzzzzz, and that the RRF output is score-
    // descending (the merge contract in index::r#where).
    let hits3 = index::r#where(&conn, "zzzzzzzzz", 5, 2.0, Some("testproj")).await.unwrap();
    assert!(hits3.iter().all(|(h, _)| h.name != "zzzzzzzzz"), "no name match: {hits3:?}");
    let scores: Vec<f64> = hits3.iter().map(|(_, s)| *s).collect();
    assert!(
        scores.windows(2).all(|w| w[0] >= w[1]),
        "RRF output must be score-descending: {scores:?}"
    );
}

/// The no-git slow path: reconcile_mtime reindexes files whose mtime is newer
/// than the stored indexed_at, and drops indexed_files rows whose file
/// vanished. This is the turn-end safety net for projects without a git
/// changed-set to consult.
#[tokio::test(flavor = "current_thread")]
async fn reconcile_mtime_reindexes_changed_and_drops_deleted() {
    let root = temp_root("mtime");
    std::fs::create_dir_all(root.join("src")).unwrap();
    let file = root.join("src/widget.rs");
    std::fs::write(&file, "// doc\nstruct Widget {\n    name: String\n}\n").unwrap();
    let gone = root.join("src/gone.rs");
    std::fs::write(&gone, "pub struct Gone;\n").unwrap();

    let path = temp_root("mtimedb").join("matcha.db");
    let conn = db::open_central(&path).await.unwrap();
    db::init(&conn).await.unwrap();
    let (files, _, _, _) = index::index(&conn, &root, "testproj", "").await.unwrap();
    assert_eq!(files, 2, "both files indexed initially");

    // Delete one file: reconcile must drop it (it is no longer in the tree).
    std::fs::remove_file(&gone).unwrap();
    // Bump the other file's mtime past its indexed_at so the gate sees it.
    std::thread::sleep(std::time::Duration::from_millis(1100));
    std::fs::write(&file, "// doc2\nstruct Widget {\n    name: String\n    color: String\n}\n").unwrap();

    let (reindexed, removed) = index::reconcile_mtime(&conn, &root, "testproj").await.unwrap();
    assert_eq!(removed, 1, "the deleted file must be dropped");
    assert_eq!(reindexed, 1, "the modified file must be reindexed");

    // The reindexed file carries the NEW content (hash changed).
    let hash = matcha::query::query(
        &conn,
        "SELECT hash FROM indexed_files WHERE path = 'src/widget.rs' AND project = 'testproj'",
        vec![],
        |row| matcha::row::col_text(row, 0),
    )
    .await
    .unwrap()
    .into_iter()
    .next()
    .unwrap_or_default();
    let expected = matcha::chunk::hash_content(b"// doc2\nstruct Widget {\n    name: String\n    color: String\n}\n").unwrap();
    assert_eq!(hash, expected, "reindexed file must carry the new hash");

    // The deleted file is gone from indexed_files.
    let remaining = matcha::query::query(
        &conn,
        "SELECT path FROM indexed_files WHERE project = 'testproj'",
        vec![],
        |row| matcha::row::col_text(row, 0),
    )
    .await
    .unwrap();
    assert!(!remaining.contains(&"src/gone.rs".to_string()), "deleted file must be dropped: {remaining:?}");
}

/// The mtime gate must SKIP unchanged files (one stat, no reparse). A file
/// whose mtime is older than its indexed_at is not reindexed even if the walk
/// sees it.
#[tokio::test(flavor = "current_thread")]
async fn reconcile_mtime_skips_unchanged() {
    let root = temp_root("mtimeskip");
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(root.join("src/a.rs"), "pub struct A;\n").unwrap();

    let path = temp_root("mtimeskipdb").join("matcha.db");
    let conn = db::open_central(&path).await.unwrap();
    db::init(&conn).await.unwrap();
    index::index(&conn, &root, "testproj", "").await.unwrap();

    // No modification: reconcile must reindex nothing (all mtimes older than
    // indexed_at). indexed_at has second resolution, so sleep past it.
    std::thread::sleep(std::time::Duration::from_millis(1100));
    let (reindexed, removed) = index::reconcile_mtime(&conn, &root, "testproj").await.unwrap();
    assert_eq!(reindexed, 0, "unchanged files must be skipped by the mtime gate");
    assert_eq!(removed, 0, "nothing deleted");
}
