// Project identity + root resolution: linked worktrees (and submodule-style
// .git files) must resolve to the OWNING repo's identity, so every checkout
// of a repo accumulates under one project name. The worktree root itself stays
// local (that is where the checked-out files — and any in-project db — live).
// Hermetic: real git repos in temp dirs; no db, no env.

use std::path::{Path, PathBuf};
use matcha::db;

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join({
        let base = std::env::temp_dir().join(format!("matcha_proj_{}_{}_{tag}", std::process::id(), std::time::SystemTime::now() .duration_since(std::time::UNIX_EPOCH) .unwrap() .as_nanos()));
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

fn git(repo: &Path, args: &[&str]) {
    let st = std::process::Command::new("git")
        .args(args)
        .current_dir(repo)
        .status()
        .expect("git available");
    assert!(st.success(), "git {args:?} failed");
}

/// A repo with one commit (worktree add requires history).
fn repo_with_commit(tag: &str) -> PathBuf {
    let dir = temp_dir(tag);
    git(&dir, &["init", "-q", "-b", "main"]);
    git(&dir, &["-c", "user.email=t@t", "-c", "user.name=t", "commit", "-q", "--allow-empty", "-m", "init"]);
    dir
}

#[test]
fn plain_checkout_identity_is_its_own_root() {
    let repo = repo_with_commit("plain");
    assert_eq!(db::project_for(&repo), repo.file_name().unwrap().to_str().unwrap());
    assert_eq!(db::project_root(&repo), repo);
    // A subdirectory resolves up to the repo root.
    let sub = repo.join("src").join("deep");
    std::fs::create_dir_all(&sub).unwrap();
    assert_eq!(db::project_for(&sub), repo.file_name().unwrap().to_str().unwrap());
    std::fs::remove_dir_all(&repo).ok();
}

#[test]
fn worktree_identity_is_the_owning_repo() {
    let main = repo_with_commit("wt_main");
    let wt = temp_dir("wt_checkout");
    git(&main, &["worktree", "add", "-q", "-b", "feature", wt.to_str().unwrap()]);
    assert!(wt.join(".git").is_file(), "worktree must carry a .git file");

    // Identity: the worktree belongs to the MAIN repo's project, not its own dir name.
    assert_eq!(db::project_for(&wt), main.file_name().unwrap().to_str().unwrap());
    // Root: stays the worktree itself — that checkout is where files live.
    assert_eq!(db::project_root(&wt), wt);
    // Same from a subdirectory of the worktree.
    let sub = wt.join("pkg");
    std::fs::create_dir_all(&sub).unwrap();
    assert_eq!(db::project_for(&sub), main.file_name().unwrap().to_str().unwrap());

    std::process::Command::new("git")
        .args(["worktree", "remove", "--force", wt.to_str().unwrap()])
        .current_dir(&main)
        .status()
        .ok();
    std::fs::remove_dir_all(&main).ok();
    std::fs::remove_dir_all(&wt).ok();
}

#[test]
fn gitdir_file_with_relative_path_resolves_to_owner() {
    // Hand-built layout (no git binary needed): owner/.git/worktrees/feat is
    // the git dir; the worktree's .git file points at it relatively.
    let owner = temp_dir("rel_owner");
    let gitdir = owner.join(".git").join("worktrees").join("feat");
    std::fs::create_dir_all(&gitdir).unwrap();
    let wt = owner.parent().unwrap().join(format!("{}.wt", owner.file_name().unwrap().to_str().unwrap()));
    std::fs::create_dir_all(&wt).unwrap();
    std::fs::write(wt.join(".git"), format!("gitdir: ../{}/.git/worktrees/feat\n", owner.file_name().unwrap().to_str().unwrap())).unwrap();

    assert_eq!(db::project_for(&wt), owner.file_name().unwrap().to_str().unwrap());

    std::fs::remove_dir_all(&wt).ok();
    std::fs::remove_dir_all(&owner).ok();
}

#[test]
fn unparseable_git_file_falls_back_to_local_basename() {
    let dir = temp_dir("bogus");
    std::fs::write(dir.join(".git"), "not a gitdir line\n").unwrap();
    // Identity falls back to the local dir name; root is still the dir.
    assert_eq!(db::project_for(&dir), dir.file_name().unwrap().to_str().unwrap());
    assert_eq!(db::project_root(&dir), dir);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn no_git_anywhere_uses_cwd_basename() {
    let dir = temp_dir("nogit");
    // temp_dir itself has no .git; make sure no ancestor confuses it by using
    // a nested path that cannot contain .git upward (temp dirs under /tmp).
    let inner = dir.join("a").join("b");
    std::fs::create_dir_all(&inner).unwrap();
    assert_eq!(db::project_for(&inner), "b");
    std::fs::remove_dir_all(&dir).ok();
}
