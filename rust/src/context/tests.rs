use std::path::Path;

use super::*;
use crate::storage::tests::{git, real_git};
use crate::storage::{ContextRepo, Git};

fn manifest_dir() -> &'static Path { Path::new(env!("CARGO_MANIFEST_DIR")) }

/// Recursive copy, files and dirs only.
fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let dest = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &dest);
        } else {
            std::fs::copy(entry.path(), dest).unwrap();
        }
    }
}

/// Copies `rust/<rel>` into a fresh `git init -q` tempdir and opens it as a ContextRepo.
fn bundle(rel: &str) -> (tempfile::TempDir, ContextRepo) {
    let dir = tempfile::tempdir().unwrap();
    copy_dir(&manifest_dir().join(rel), dir.path());
    git(dir.path(), &["init", "-q"]);
    let repo = ContextRepo::new(Git { program: real_git().into_os_string(), root: dir.path().into() }).unwrap();
    (dir, repo)
}

fn fixture(name: &str) -> (tempfile::TempDir, ContextRepo) { bundle(&format!("tests/fixtures/icm/{name}")) }

#[test] // HIVE-026 ticket-level red test (goal 1)
fn entry_reaches_every_shelf() {
    let agents = std::fs::read_to_string(manifest_dir().join("seed/AGENTS.md")).unwrap();
    let link = regex::Regex::new(r"\]\(([a-z]+/INDEX\.md)\)").unwrap();
    let mut links: Vec<String> = link.captures_iter(&agents).map(|c| c[1].to_owned()).collect();
    links.sort();
    links.dedup();
    let mut want: Vec<String> = SHELVES.iter().map(|s| format!("{s}/INDEX.md")).collect();
    want.sort();
    assert_eq!(links, want);
    assert!(agents.contains("Next page:"));
    let (_dir, repo) = fixture("valid");
    for rel in &links {
        let page = read(&repo, rel).unwrap().content;
        assert!(page.lines().any(|l| l.starts_with("- ")), "{rel}: no entries");
    }
    println!("AGENTS.md ≈{} tokens (target ~1,000, approximate)", approx_tokens(agents.as_bytes()));
}
