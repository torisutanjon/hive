use std::path::Path;

use super::*;
use crate::storage::Git;
use crate::storage::tests::{commit_file, git, real_git};

fn repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    git(dir.path(), &["init", "-q"]);
    commit_file(dir.path(), "a.txt", "a\n", "one");
    dir
}

fn fp_with(dir: &Path, bundle: &str) -> Result<Fingerprint, EvidenceError> {
    let git = Git {
        program: real_git().into_os_string(),
        root: dir.into(),
    };
    fingerprint(&git, dir, bundle)
}

fn fp(dir: &Path) -> Fingerprint {
    fp_with(dir, "w").unwrap()
}

#[test]
fn head_change_changes_head() {
    let dir = repo();
    let before = fp(dir.path());
    git(dir.path(), &["commit", "-q", "--allow-empty", "-m", "two"]);
    let after = fp(dir.path());
    // head and tree move (the tree digest hashes HEAD); workflow comes only from the bundle.
    assert_ne!(before.head, after.head);
    assert_ne!(before.tree, after.tree);
    assert_eq!(before.workflow, after.workflow);
}

#[test]
fn staged_change_changes_tree_only() {
    let dir = repo();
    let before = fp(dir.path());
    std::fs::write(dir.path().join("a.txt"), "b\n").unwrap();
    git(dir.path(), &["add", "a.txt"]);
    let after = fp(dir.path());
    assert_ne!(before.tree, after.tree);
    assert_eq!(before.head, after.head);
    assert_eq!(before.workflow, after.workflow);
}

#[test]
fn unstaged_change_changes_tree_only() {
    let dir = repo();
    let before = fp(dir.path());
    std::fs::write(dir.path().join("a.txt"), "b\n").unwrap();
    let after = fp(dir.path());
    assert_ne!(before.tree, after.tree);
    assert_eq!(before.head, after.head);
    assert_eq!(before.workflow, after.workflow);
}

#[test]
fn staged_then_edited_again_gives_three_distinct_trees() {
    let dir = repo();
    let clean = fp(dir.path());
    std::fs::write(dir.path().join("a.txt"), "b\n").unwrap();
    git(dir.path(), &["add", "a.txt"]);
    let staged = fp(dir.path());
    std::fs::write(dir.path().join("a.txt"), "c\n").unwrap();
    let both = fp(dir.path());
    assert_ne!(clean.tree, staged.tree);
    assert_ne!(staged.tree, both.tree);
    assert_ne!(clean.tree, both.tree);
}

#[test]
fn untracked_change_changes_tree_only() {
    let dir = repo();
    let before = fp(dir.path());
    std::fs::write(dir.path().join("new.txt"), "x").unwrap();
    let added = fp(dir.path());
    std::fs::write(dir.path().join("new.txt"), "y").unwrap();
    let edited = fp(dir.path());
    assert_ne!(before.tree, added.tree);
    assert_ne!(added.tree, edited.tree);
    assert_eq!(before.head, edited.head);
    assert_eq!(before.workflow, edited.workflow);
}

#[test]
fn bundle_change_changes_workflow_only() {
    let dir = repo();
    let one = fp_with(dir.path(), "w1").unwrap();
    let two = fp_with(dir.path(), "w2").unwrap();
    assert_ne!(one.workflow, two.workflow);
    assert_eq!(one.head, two.head);
    assert_eq!(one.tree, two.tree);
}

#[test]
fn ignored_file_changes_nothing() {
    let dir = repo();
    commit_file(dir.path(), ".gitignore", "ignored.txt\n", "ignore");
    let before = fp(dir.path());
    std::fs::write(dir.path().join("ignored.txt"), "x").unwrap();
    assert_eq!(before, fp(dir.path()));
    std::fs::write(dir.path().join("ignored.txt"), "y").unwrap();
    assert_eq!(before, fp(dir.path()));
}

#[test]
fn dirty_submodule_errors() {
    let dir = repo();
    let sub = tempfile::tempdir().unwrap();
    git(sub.path(), &["init", "-q"]);
    commit_file(sub.path(), "s.txt", "s\n", "sub");
    let url = sub.path().to_str().unwrap();
    git(
        dir.path(),
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            url,
            "sub",
        ],
    );
    git(dir.path(), &["commit", "-qm", "add sub"]);
    fp(dir.path());
    std::fs::write(dir.path().join("sub/s.txt"), "dirty\n").unwrap();
    assert!(matches!(
        fp_with(dir.path(), "w"),
        Err(EvidenceError::DirtySubmodule)
    ));
}

#[test]
fn untracked_file_in_submodule_errors() {
    let dir = repo();
    let sub = tempfile::tempdir().unwrap();
    git(sub.path(), &["init", "-q"]);
    commit_file(sub.path(), "s.txt", "s\n", "sub");
    let url = sub.path().to_str().unwrap();
    git(
        dir.path(),
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            url,
            "sub",
        ],
    );
    git(dir.path(), &["commit", "-qm", "add sub"]);
    std::fs::write(dir.path().join("sub/new.txt"), "x").unwrap();
    assert!(matches!(
        fp_with(dir.path(), "w"),
        Err(EvidenceError::DirtySubmodule)
    ));
}

#[test]
fn unborn_head_refused() {
    let dir = tempfile::tempdir().unwrap();
    git(dir.path(), &["init", "-q"]);
    assert!(matches!(
        fp_with(dir.path(), "w"),
        Err(EvidenceError::UnbornHead)
    ));
}

#[test]
fn symlink_not_followed() {
    let dir = repo();
    let outside = tempfile::tempdir().unwrap();
    let target = outside.path().join("t.txt");
    std::fs::write(&target, "one").unwrap();
    std::os::unix::fs::symlink(&target, dir.path().join("link")).unwrap();
    let before = fp(dir.path());
    std::fs::write(&target, "two").unwrap();
    assert_eq!(before, fp(dir.path()));
    std::fs::remove_file(dir.path().join("link")).unwrap();
    std::os::unix::fs::symlink(outside.path().join("other"), dir.path().join("link")).unwrap();
    assert_ne!(before.tree, fp(dir.path()).tree);
}

#[test]
fn deleted_file_is_missing() {
    let dir = repo();
    let clean = fp(dir.path());
    std::fs::remove_file(dir.path().join("a.txt")).unwrap();
    let deleted = fp(dir.path());
    assert_ne!(clean.tree, deleted.tree);
    assert_eq!(deleted, fp(dir.path()));
}

#[test]
fn restaging_different_content_changes_tree() {
    let dir = repo();
    std::fs::write(dir.path().join("a.txt"), "X\n").unwrap();
    git(dir.path(), &["add", "a.txt"]);
    let one = fp(dir.path());
    std::fs::write(dir.path().join("a.txt"), "Y\n").unwrap();
    git(dir.path(), &["add", "a.txt"]);
    let two = fp(dir.path());
    assert_ne!(one.tree, two.tree);
    assert_eq!(one.head, two.head);
    assert_eq!(one.workflow, two.workflow);
}

#[test]
fn mode_change_changes_tree() {
    use std::os::unix::fs::PermissionsExt;
    let dir = repo();
    let before = fp(dir.path());
    let path = dir.path().join("a.txt");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    git(dir.path(), &["add", "a.txt"]);
    let after = fp(dir.path());
    assert_ne!(before.tree, after.tree);
    assert_eq!(before.head, after.head);
}

#[test]
fn moved_submodule_commit_errors() {
    let dir = repo();
    let sub = tempfile::tempdir().unwrap();
    git(sub.path(), &["init", "-q"]);
    commit_file(sub.path(), "s.txt", "s\n", "sub");
    let url = sub.path().to_str().unwrap();
    git(
        dir.path(),
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            url,
            "sub",
        ],
    );
    git(dir.path(), &["commit", "-qm", "add sub"]);
    fp(dir.path());
    git(
        &dir.path().join("sub"),
        &["commit", "-q", "--allow-empty", "-m", "x"],
    );
    assert!(matches!(
        fp_with(dir.path(), "w"),
        Err(EvidenceError::DirtySubmodule)
    ));
}

#[test]
fn symlink_to_fifo_is_not_followed_or_blocked() {
    let dir = tempfile::tempdir().unwrap();
    let fifo = dir.path().join("pipe");
    assert!(
        std::process::Command::new("/usr/bin/mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success()
    );
    let link = dir.path().join("link");
    std::os::unix::fs::symlink(&fifo, &link).unwrap();
    let started = std::time::Instant::now();
    assert_eq!(
        content_hash(&link).unwrap(),
        domain::sha256(fifo.as_os_str().as_bytes())
    );
    assert_eq!(content_hash(&fifo).unwrap(), "other");
    assert!(started.elapsed() < std::time::Duration::from_secs(2));
}

#[test]
fn large_file_streams_to_the_one_shot_digest() {
    let dir = tempfile::tempdir().unwrap();
    let bytes: Vec<u8> = (0..5_000_003u32).map(|i| (i % 251) as u8).collect();
    let path = dir.path().join("big");
    std::fs::write(&path, &bytes).unwrap();
    assert_eq!(content_hash(&path).unwrap(), domain::sha256(&bytes));
}
