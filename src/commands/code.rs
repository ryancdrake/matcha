// ---- index ----


use anyhow::anyhow;
use std::path::Path;
use crate::db;
use super::cwd;
use super::open;
use super::parse;


pub async fn index(args: &[String]) -> Option<anyhow::Error> {
    let f = match parse(args) {
        Ok(f) => f,
        Err(e) => return Some(anyhow!(e)),
    };
    let cwd = cwd();
    // Resolve the root first, then verify it is a project before any read or
    // write. An explicit --root (or MATCHA_ROOT) is a deliberate choice; the
    // guard only blocks silent inference (project_root falls back to cwd when
    // no .git is found — that fallback is how `cd ~ && matcha index` used to
    // walk the entire home directory).
    let root = crate::index::which_root(&cwd, &f.root);
    let explicit_root = !f.root.is_empty() || std::env::var("MATCHA_ROOT").is_ok();
    if let Err(e) = verify_index_root(&root, explicit_root) {
        return Some(e);
    }
    let project = if f.project.is_empty() {
        db::project_for(&cwd)
    } else {
        f.project.clone()
    };
    let conn = match open(&f.db).await {
        Ok(c) => c,
        Err(e) => return Some(anyhow::anyhow!(e.to_string())),
    };

    // --changed: reindex only the files git reports as changed (modified,
    // deleted, renamed, or untracked) — the cheap reconciliation a turn-end
    // or a post-rename needs, instead of a full walk. Each file goes through
    // the same hash-gated --file path (a no-op edit costs one hash check; a
    // deleted file drops its chunks).
    if f.changed {
        return index_changed(&conn, &root, &project).await;
    }

    let (files, skipped, removed, embedded) = match crate::index::index(&conn, &root, &project, &f.file).await {
        Ok(r) => r,
        Err(e) => return Some(anyhow::anyhow!(e.to_string())),
    };
    let mut parts = vec![format!("{files} file(s) indexed")];
    if skipped > 0 { parts.push(format!("{skipped} skipped")); }
    if removed > 0 { parts.push(format!("{removed} file(s) removed")); }
    if embedded > 0 { parts.push(format!("{embedded} chunk(s) embedded")); }
    println!("{}", parts.join(", "));
    None
}

/// Reindex the git changed-set: modified, deleted, renamed, and untracked
/// files. `git status --porcelain` is the complete set (a rename lists both
/// the old and new path; `--no-renames` would too, but porcelain already
/// splits them). Each file is reindexed through the hash-gated --file path, so
/// unchanged files are ~free and deletions drop their chunks.
async fn index_changed(
    conn: &turso::Connection,
    root: &Path,
    project: &str,
) -> Option<anyhow::Error> {
    let changed = match git_changed_files(root) {
        Ok(c) => c,
        Err(e) => return Some(anyhow!("git status failed: {e}")),
    };
    if changed.is_empty() {
        println!("0 file(s) changed — index up to date");
        return None;
    }
    let mut files = 0;
    let mut removed = 0;
    for rel in &changed {
        // The changed-set paths are relative to the ROOT; index()'s --file mode
        // canonicalizes relative paths against the process cwd, so join with
        // the root first — otherwise a MATCHA_ROOT pointing elsewhere would
        // silently mis-resolve.
        let full = root.join(rel);
        let (f, _s, r, _e) = match crate::index::index(conn, root, project, &full.to_string_lossy()).await {
            Ok(t) => t,
            Err(_) => continue, // a file that cannot be indexed is skipped silently
        };
        files += f;
        removed += r;
    }
    let (embedded, _) = crate::index::embed_pending(conn, project).await.unwrap_or((0, 0));
    let mut parts = vec![format!("{files} file(s) changed and indexed")];
    if removed > 0 { parts.push(format!("{removed} file(s) removed")); }
    if embedded > 0 { parts.push(format!("{embedded} chunk(s) embedded")); }
    println!("{}", parts.join(", "));
    None
}

/// The git changed-set for a root: modified, deleted, renamed, and untracked
/// files, as paths relative to the root. Uses `git status --porcelain` (the
/// complete set — a rename lists both old and new path) and splits the rename
/// arrow so both sides are indexed.
pub fn git_changed_files_for(root: &Path) -> Result<Vec<String>, String> {
    git_changed_files(root)
}

/// The git changed-set for a root: modified, deleted, renamed, and untracked
/// files, as paths relative to the root. Uses `git status --porcelain` (the
/// complete set — a rename lists both old and new path) and splits the rename
/// arrow so both sides are indexed.
fn git_changed_files(root: &Path) -> Result<Vec<String>, String> {
    let out = std::process::Command::new("git")
        .args(["status", "--porcelain"])
        .current_dir(root)
        .output()
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut files = Vec::new();
    for line in text.lines() {
        // Porcelain format: "XY path" (XY = status, two chars) — or "XY old -> new"
        // for a rename/copy. Take everything after the first 3 chars (XY + space).
        let path_part = if line.len() > 3 { &line[3..] } else { continue };
        if let Some((old, new)) = path_part.split_once(" -> ") {
            files.push(old.trim().to_string());
            files.push(new.trim().to_string());
        } else {
            files.push(path_part.trim().to_string());
        }
    }
    files.sort();
    files.dedup();
    Ok(files)
}

/// Refuse roots that are not a project, so `index` can never silently sweep a
/// home directory, `/`, or another user's tree into the db.
///
/// `explicit_root` is true when the caller passed `--root` or set
/// `MATCHA_ROOT`. An explicit root is a deliberate choice: it bypasses the
/// "must be a git repo" check (you can index a non-git project directory on
/// purpose) but is still refused for the filesystem roots (`/`, the user's
/// home) and the sensitive directories inside home — typing `--root ~` must
/// not index the home directory either.
///
/// An *inferred* root (no `--root`, no `MATCHA_ROOT`) is the dangerous case:
/// `project_root()` falls back to cwd when no `.git` is found, so `cd ~ &&
/// matcha index` used to walk the entire home directory. Inferred roots must
/// carry a `.git` entry — that is the only signal distinguishing "a repo's
/// tree" from "somewhere random".
fn verify_index_root(root: &Path, explicit_root: bool) -> Result<(), anyhow::Error> {
    let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());

    // Filesystem roots and the home directory are never a project.
    if root == Path::new("/") {
        return Err(anyhow!(
            "refusing to index `/` — pass --root <project-dir> for a real project"
        ));
    }
    let home = crate::config::home_dir();
    if !home.as_os_str().is_empty() && root == home.canonicalize().unwrap_or(home.clone()) {
        return Err(anyhow!(
            "refusing to index your home directory ({}) — pass --root <project-dir> \
             for a real project",
            root.display()
        ));
    }

    // Sensitive directories inside home are never indexed, even explicitly.
    const SENSITIVE: &[&str] = &[
        ".ssh", ".gnupg", ".aws", ".config", ".local", ".cache", ".kube",
        ".docker", ".npm", ".cargo", ".rustup", ".gradle", ".m2",
    ];
    if let Ok(rel) = root.strip_prefix(&home) {
        if let Some(first) = rel.components().next() {
            if let Some(name) = first.as_os_str().to_str() {
                if SENSITIVE.contains(&name) {
                    return Err(anyhow!(
                        "refusing to index {} — a sensitive directory, not a project",
                        root.display()
                    ));
                }
            }
        }
    }

    // An inferred root must be a git repository. Without .git, project_root()
    // fell back to this directory (or an ancestor) — refuse rather than walk it.
    if explicit_root || root.join(".git").exists() {
        return Ok(());
    }
    Err(anyhow!(
        "refusing to index {}: no git repository found here.\n\
         Indexing walks the whole tree into your memory db — point it at a \
         project: matcha index --root <project-dir> (or set MATCHA_ROOT).",
        root.display()
    ))
}

// ---- where ----

pub async fn r#where(args: &[String]) -> Option<anyhow::Error> {
    let f = match parse(args) {
        Ok(f) => f,
        Err(e) => return Some(anyhow!(e)),
    };
    let query = f.positional.join(" ");
    if query.is_empty() {
        return Some(anyhow!("usage: where [--k 5] [--max-d 2.0] [--project p] <query>"));
    }
    let cwd = cwd();
    let project = if f.project.is_empty() {
        let p = db::project_for(&cwd);
        (!p.is_empty()).then_some(p)
    } else {
        Some(f.project.clone())
    };
    let conn = match open(&f.db).await {
        Ok(c) => c,
        Err(e) => return Some(anyhow::anyhow!(e.to_string())),
    };
    let hits = match crate::index::r#where(&conn, &query, f.k, f.max_d, project.as_deref()).await {
        Ok(h) => h,
        Err(e) => return Some(anyhow::anyhow!(e.to_string())),
    };
    if hits.is_empty() {
        // Moment-of-need seed: a session that started before the index was
        // warm gets a detached seed here, and the hint tells the agent the
        // index is building (or why it did not start). Silent on failure.
        if let Some(p) = project.as_deref() {
            if crate::seed::maybe_seed(&cwd, "", p).await {
                println!("(no matches — indexing the project in the background; retry in a moment)");
                return None;
            }
        }
        println!("(no matches)");
        return None;
    }
    for (hit, _score) in hits {
        let doc = crate::page::truncate(&hit.doc, 100);
        let doc = doc.lines().next().unwrap_or(doc);
        println!("{}:{}  ({}) {}", hit.path, hit.line, hit.kind, hit.name);
        if !doc.is_empty() {
            println!("    {doc}");
        }
    }
    None
}


