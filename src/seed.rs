// Session-start self-seed: keep the code index warm without blocking a
// session on the embedding model.
//
// The contract: `matcha session-start` is static-query-only and cheap, so it
// must NOT run the indexer inline — the first `index` run loads (or downloads)
// the ~87 MB ONNX model, which would make a fresh session hang. Instead we
// spawn a DETACHED `matcha index` child that outlives the session-start
// process, and the session grounds on whatever is already indexed.
//
// The gate (all must hold, or we do nothing):
//   1. We are in a VERIFIED project — a `.git` root (or an explicit
//      MATCHA_ROOT pin). Out of a repo, or at `~`, there is nothing to seed
//      and the index guard would refuse anyway.
//   2. The project's index is EMPTY — one cheap COUNT on indexed_files. A
//      project that is already indexed never re-seeds.
//   3. MATCHA_NO_SELFSEED is unset — the opt-out for tests and for users who
//      want indexing to be strictly manual.
//
// Every failure path is silent: a seed that cannot spawn, or that the db
// cannot serve, must never fail the command that asked for it.

use std::path::Path;
use std::process::Command;

use crate::index;

/// The environment variable that disables self-seeding (tests, strict-manual
/// users). Set it to anything non-empty to opt out.
pub const NO_SELFSEED_ENV: &str = "MATCHA_NO_SELFSEED";

/// Seed the code index for the current project IF it is safe and empty.
/// Returns true when a background seed was spawned (for tests / diagnostics).
///
/// `root_override` is the explicit `--root` (empty = infer from cwd /
/// MATCHA_ROOT); `project` is the display name to count indexed rows for.
pub async fn maybe_seed(cwd: &Path, root_override: &str, project: &str) -> bool {
    // 3. Opt-out first — cheapest check, and tests rely on it.
    if std::env::var(NO_SELFSEED_ENV).map(|v| !v.is_empty()).unwrap_or(false) {
        return false;
    }

    // 1. Verified project: the resolved root must carry a .git entry, or be an
    //    explicit pin. which_root applies the same MATCHA_ROOT logic the index
    //    command uses, so the gate and the seed agree on the root.
    let root = index::which_root(cwd, root_override);
    let explicit = !root_override.is_empty()
        || std::env::var("MATCHA_ROOT").map(|v| !v.is_empty()).unwrap_or(false);
    if !explicit && !root.join(".git").exists() {
        return false; // not a verified project: do not seed
    }
    // An explicit pin still must not point at a home/sensitive root — the same
    // deny list the index command enforces. (Inferred roots already passed the
    // .git check above, which a home directory never has.)
    if !verified_root(&root) {
        return false;
    }

    // 2. Empty index: one COUNT. A seeded project never re-seeds.
    if index_has_rows(project).await {
        return false;
    }

    spawn_detached_index(&root)
}

/// Whether a root is safe to seed: not `/`, not the home directory, not a
/// sensitive directory inside home. Mirrors the index command's deny list so
/// the seed can never walk a tree the guard would refuse.
fn verified_root(root: &Path) -> bool {
    if root == Path::new("/") {
        return false;
    }
    let home = crate::config::home_dir();
    if home.as_os_str().is_empty() {
        return true;
    }
    let home = home.canonicalize().unwrap_or(home);
    if root == home {
        return false;
    }
    const SENSITIVE: &[&str] = &[
        ".ssh", ".gnupg", ".aws", ".config", ".local", ".cache", ".kube",
        ".docker", ".npm", ".cargo", ".rustup", ".gradle", ".m2",
    ];
    if let Ok(rel) = root.strip_prefix(&home) {
        if let Some(first) = rel.components().next() {
            if let Some(name) = first.as_os_str().to_str() {
                if SENSITIVE.contains(&name) {
                    return false;
                }
            }
        }
    }
    true
}

/// One COUNT on indexed_files for the project. True when the index already has
/// rows (so a seed would be a no-op). A query failure is treated as "has rows"
/// — never seed on top of a db we cannot read.
async fn index_has_rows(project: &str) -> bool {
    let path = crate::config::central_path();
    if !path.exists() {
        return false; // no db yet: seeding is fine (index creates/opens it)
    }
    // open_unbound carries the open-time lock retry (a foreground command may
    // hold the lock). A failure means we cannot verify, so do not seed.
    let conn = match crate::db::open_unbound(&path).await {
        Ok(c) => c,
        Err(_) => return true,
    };
    match crate::query::query(
        &conn,
        "SELECT COUNT(*) FROM indexed_files WHERE project = ?1",
        vec![turso::Value::Text(project.to_string())],
        |row| crate::row::col_i64(row, 0),
    )
    .await
    {
        Ok(rows) => rows.into_iter().next().unwrap_or(0) > 0,
        Err(_) => true, // cannot verify: do not seed
    }
}

/// Spawn a detached `matcha index --root <root>` and forget it. The child
/// outlives this process (its own process group on unix), so the session-start
/// command can return immediately while the seed runs in the background.
fn spawn_detached_index(root: &Path) -> bool {
    let exe = match std::env::current_exe() {
        Ok(p) => p,
        Err(_) => return false,
    };
    let mut cmd = Command::new(exe);
    cmd.arg("index").arg("--root").arg(root);
    // Inherit the environment (MATCHA_DB / MATCHA_CONFIG / provider) so the
    // child seeds the SAME db and provider this process resolved. Detach into
    // its own process group AND null its stdio, so the seed's output never
    // reaches the parent's stdout (a session-start hook must stay silent) and
    // it is not killed when the parent exits.
    cmd.stdin(std::process::Stdio::null());
    cmd.stdout(std::process::Stdio::null());
    cmd.stderr(std::process::Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    cmd.spawn().is_ok()
}
