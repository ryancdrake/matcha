// ---- capsule ----
// Encapsulated memories: export a project's memory state to a portable JSON
// capsule; import it back (idempotent upsert on natural keys; --yes replaces
// the project's rows first). Vectors are never exported — the import
// re-embeds under the active provider.

use anyhow::anyhow;

use super::parse;

pub async fn export(args: &[String]) -> Option<anyhow::Error> {
    let f = match parse(args) {
        Ok(f) => f,
        Err(e) => return Some(anyhow!(e)),
    };
    let project = if f.project.is_empty() {
        crate::db::project_for(&super::cwd())
    } else {
        f.project.clone()
    };
    if project.is_empty() {
        return Some(anyhow!("cannot infer a project (pass --project)"));
    }
    let out = if f.out.is_empty() { "-" } else { &f.out };
    let conn = match super::open(&f.db).await {
        Ok(c) => c,
        Err(e) => return Some(anyhow::anyhow!(e.to_string())),
    };
    match crate::capsule::export(&conn, &project, out).await {
        Ok(n) => {
            if out != "-" {
                println!("exported {n} row(s) of {project:?} to {out}");
            }
            None
        }
        Err(e) => Some(anyhow::anyhow!(e.to_string())),
    }
}

pub async fn import(args: &[String]) -> Option<anyhow::Error> {
    let f = match parse(args) {
        Ok(f) => f,
        Err(e) => return Some(anyhow!(e)),
    };
    if f.positional.is_empty() {
        return Some(anyhow!("usage: capsule import <capsule.json> [--yes (replace)] [--db path]"));
    }
    let path = f.positional[0].clone();
    let replace = f.yes;
    // --project is NOT a capsule import flag: the capsule's own `project` is
    // the natural key every row lands under. A --project that contradicts it
    // would be silently ignored (the import would write to the capsule's
    // project), which is the "documented flag that does nothing" shape — so
    // reject it instead.
    if !f.project.is_empty() {
        return Some(anyhow!(
            "capsule import does not take --project: the capsule's own project is the import target \
             (got --project {:?})",
            f.project
        ));
    }
    let conn = match super::open(&f.db).await {
        Ok(c) => c,
        Err(e) => return Some(anyhow::anyhow!(e.to_string())),
    };
    match crate::capsule::import(&conn, &path, replace).await {
        Ok(v) => {
            println!("imported capsule: {v}");
            println!("run `matcha backfill` to embed the imported rows under the active provider");
            None
        }
        Err(e) => Some(anyhow::anyhow!(e.to_string())),
    }
}

/// `matcha capsule <export|import> [flags] [args]`
pub async fn dispatch(args: &[String]) -> Option<anyhow::Error> {
    if args.is_empty() {
        return Some(anyhow!(
            "usage: capsule <export|import> [flags] [args]\n  \
             export [--project p] [--out path|-]\n  \
             import <capsule.json> [--yes (replace)]"
        ));
    }
    match args[0].as_str() {
        "export" => export(&args[1..]).await,
        "import" => import(&args[1..]).await,
        other => Some(anyhow!("unknown capsule subcommand {other:?} (export|import)")),
    }
}