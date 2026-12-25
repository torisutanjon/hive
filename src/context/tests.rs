use std::path::Path;

use super::*;
pub(crate) use crate::storage::tests::git;
use crate::storage::tests::{INSIDE_GIT, OUTSIDE, real_git};
use crate::storage::{ContextRepo, Git};
use sha2::{Digest, Sha256};

/// Independent SHA-256 (sha2 directly, not `domain::sha256`), lowercase hex.
fn sha(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

pub(crate) fn manifest_dir() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

/// Recursive copy, files and dirs only.
pub(crate) fn copy_dir(from: &Path, to: &Path) {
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

/// Copies `<rel>` into a fresh `git init -q` tempdir and opens it as a ContextRepo.
fn bundle(rel: &str) -> (tempfile::TempDir, ContextRepo) {
    let dir = tempfile::tempdir().unwrap();
    copy_dir(&manifest_dir().join(rel), dir.path());
    git(dir.path(), &["init", "-q"]);
    let repo = ContextRepo::new(Git {
        program: real_git().into_os_string(),
        root: dir.path().into(),
    })
    .unwrap();
    (dir, repo)
}

fn fixture(name: &str) -> (tempfile::TempDir, ContextRepo) {
    bundle(&format!("tests/fixtures/icm/{name}"))
}

#[test] // HIVE-046 G1, AC8
fn seed_prompts_render_and_are_trusted() {
    let (_d, repo) = bundle("seed");
    for (name, key, value) in [
        ("start", "", ""),
        ("new", "title", "T"),
        ("work", "key", "APP-1"),
        ("end", "", ""),
        ("init", "", ""),
        ("qa", "key", "APP-1"),
        ("release", "", ""),
    ] {
        let args = [(key.to_owned(), value.to_owned())]
            .into_iter()
            .filter(|(k, _)| !k.is_empty())
            .collect();
        let text = crate::domain::workflow(&repo, name, &args).unwrap();
        assert!(!text.is_empty(), "{name}");
    }

    let trusted: Vec<String> = bundle_snapshot(&repo)
        .unwrap()
        .into_iter()
        .map(|(path, _)| path)
        .collect();
    for path in [
        "workflow/start.md",
        "workflow/new.md",
        "workflow/work.md",
        "workflow/end.md",
        "workflow/init.md",
        "workflow/qa.md",
        "workflow/release.md",
        "hooks/policy.yaml",
    ] {
        assert!(trusted.iter().any(|p| p == path), "{path}");
    }

    let root = manifest_dir().join("seed");
    let mut files = std::collections::BTreeSet::new();
    let mut pending = vec![root.clone()];
    while let Some(dir) = pending.pop() {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                pending.push(path);
                continue;
            }
            files.insert(
                path.strip_prefix(&root)
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .to_owned(),
            );
        }
    }
    let seeded = crate::onboard::SEED
        .iter()
        .map(|(path, _)| (*path).to_owned())
        .collect();
    assert_eq!(files, seeded);
    assert!(SHELVES.contains(&"sessions"));
}

#[test] // HIVE-049 G1
fn seed_init_qa_release_state_their_rules() {
    let read = |name: &str| {
        let path = manifest_dir().join(format!("seed/workflow/{name}.md"));
        std::fs::read_to_string(path).expect(name)
    };

    let init = read("init");
    for rule in [
        "hive init --project-key",
        "hive setup",
        "hive attach",
        "hive doctor",
        "explicit yes",
    ] {
        assert!(init.contains(rule), "init: {rule}");
    }

    let qa = read("qa");
    assert!(qa.contains("{{key}}"));
    let test = qa.find("failing test").expect("qa: failing test");
    assert!(test < qa.find("**Fix**").expect("qa: **Fix**"));
    let (_d, repo) = bundle("seed");
    let args = [("key".to_owned(), "APP-1".to_owned())]
        .into_iter()
        .collect();
    let text = crate::domain::workflow(&repo, "qa", &args).unwrap();
    assert!(!text.contains("{{"), "{text}");

    let release = read("release");
    assert!(release.contains("policy/PROJECT.md"));
    assert!(release.contains("Never push"));
    assert!(!release.contains("git push"));
    let switch = release.find("git switch").expect("release: git switch");
    let pick = release
        .find("git cherry-pick -x")
        .expect("release: git cherry-pick -x");
    assert!(switch < pick);
}

#[test] // HIVE-026 ticket-level red test (goal 1)
fn entry_reaches_every_shelf() {
    let agents = std::fs::read_to_string(manifest_dir().join("seed/AGENTS.md")).unwrap();
    let link = regex::Regex::new(r"\]\(([a-z]+/INDEX\.md)\)").unwrap();
    let mut links: Vec<String> = link
        .captures_iter(&agents)
        .map(|c| c[1].to_owned())
        .collect();
    links.sort();
    links.dedup();
    let mut want: Vec<String> = SHELVES.iter().map(|s| format!("{s}/INDEX.md")).collect();
    want.sort();
    assert_eq!(links, want);
    assert!(agents.contains("Next page:"));
    let (_dir, repo) = fixture("valid");
    for rel in &links {
        let page = read(&repo, rel).unwrap().content;
        assert!(
            page.lines().any(|l| l.starts_with("- ")),
            "{rel}: no entries"
        );
    }
    println!(
        "AGENTS.md ≈{} tokens (target ~1,000, approximate)",
        approx_tokens(agents.as_bytes())
    );
}

fn record(id: &str, title: &str) -> String {
    format!("---\nid: {id}\ntitle: {title}\nsummary: Summary.\nstatus: active\n---\nBody.\n")
}

/// Replaces tickets/ with 51 records `t-000`…`t-050` (id = file stem).
fn fifty_one(root: &Path) {
    let tickets = root.join("tickets");
    std::fs::remove_dir_all(&tickets).unwrap();
    std::fs::create_dir(&tickets).unwrap();
    for i in 0..51 {
        let id = format!("t-{i:03}");
        std::fs::write(tickets.join(format!("{id}.md")), record(&id, "Ticket")).unwrap();
    }
}

fn ids(page: &str) -> Vec<String> {
    page.lines()
        .filter_map(|l| l.strip_prefix("- ")?.split_once(" — "))
        .map(|(id, _)| id.to_owned())
        .collect()
}

#[test]
fn catalog_complete_and_deterministic() {
    let (_dir, repo) = fixture("valid");
    for shelf in SHELVES {
        let first = catalog(&repo, shelf, None, None).unwrap();
        assert!(!first.entries.is_empty(), "{shelf}: no entries");
        for e in &first.entries {
            let fields = [&e.id, &e.title, &e.summary, &e.status, &e.r#ref];
            assert!(fields.iter().all(|f| !f.is_empty()), "{shelf}: {e:?}");
        }
        let second = catalog(&repo, shelf, None, None).unwrap();
        assert_eq!(render_index(shelf, &first), render_index(shelf, &second));
    }
}

#[test]
fn catalog_pages_51_once_in_order() {
    let (dir, repo) = fixture("valid");
    fifty_one(dir.path());
    let mut rel = "tickets/INDEX.md".to_owned();
    let mut seen = Vec::new();
    let mut pages = 0;
    let last = loop {
        let page = read(&repo, &rel).unwrap().content;
        seen.extend(ids(&page));
        pages += 1;
        assert!(pages <= 2, "too many pages");
        match page.lines().find_map(|l| l.strip_prefix("Next page: ")) {
            Some(next) => rel = next.to_owned(),
            None => break page,
        }
    };
    let want: Vec<String> = (0..51).map(|i| format!("t-{i:03}")).collect();
    assert_eq!(seen, want);
    assert_eq!(pages, 2);
    assert!(last.ends_with("End of catalog.\n"));
}

#[test]
fn catalog_cursor_survives_changes() {
    let (dir, repo) = fixture("valid");
    fifty_one(dir.path());
    let p1 = catalog(&repo, "tickets", None, None).unwrap();
    std::fs::write(
        dir.path().join("tickets/t-000a.md"),
        record("t-000a", "Ticket"),
    )
    .unwrap();
    let p2 = catalog(&repo, "tickets", p1.next.as_deref(), None).unwrap();
    let got: Vec<&str> = p2.entries.iter().map(|e| e.id.as_str()).collect();
    assert_eq!(got, ["t-050"]);
}

#[test]
fn catalog_rejects_duplicate_id() {
    let (dir, repo) = fixture("valid");
    std::fs::write(dir.path().join("tickets/T-2.md"), record("T-1", "Again")).unwrap();
    let err = catalog(&repo, "tickets", None, None).unwrap_err();
    assert!(err.to_string().ends_with("duplicate id"), "{err}");
}

#[test]
fn catalog_rejects_bad_cursor_and_shelf() {
    let (_dir, repo) = fixture("valid");
    let cursor = catalog(&repo, "tickets", Some("zz"), None).unwrap_err();
    assert_eq!(cursor.to_string(), "invalid cursor");
    let shelf = catalog(&repo, "nope", None, None).unwrap_err();
    assert_eq!(shelf.to_string(), "unknown shelf");
    assert!(read(&repo, "tickets/INDEX.md?cursor=zz").is_err());
    assert!(read(&repo, "tickets/INDEX.md?x=1").is_err());
}

#[test]
fn catalog_skips_non_records() {
    let (_dir, repo) = fixture("valid");
    let page = catalog(&repo, "skills", None, None).unwrap();
    let got: Vec<&str> = page.entries.iter().map(|e| e.id.as_str()).collect();
    assert_eq!(got, ["triage"]);
}

#[test]
fn render_collapses_fields() {
    let (dir, repo) = fixture("valid");
    // YAML double-quoted, so the `\n` escapes become real newlines in the title.
    let title = r#""a\n- fake — x\nNext page: x""#;
    std::fs::write(
        dir.path().join("policy/PROJECT.md"),
        record("policy-project", title),
    )
    .unwrap();
    let text = render_index("policy", &catalog(&repo, "policy", None, None).unwrap());
    assert_eq!(
        text.lines().filter(|l| l.starts_with("- ")).count(),
        1,
        "{text}"
    );
    assert!(!text.lines().any(|l| l.starts_with("Next page:")), "{text}");
}

#[test]
fn catalog_absent_shelf_is_empty() {
    let (dir, repo) = fixture("valid");
    std::fs::remove_dir_all(dir.path().join("tickets")).unwrap();
    let page = catalog(&repo, "tickets", None, None).unwrap();
    assert!(page.entries.is_empty());
    assert_eq!(page.next, None);
    assert!(render_index("tickets", &page).ends_with("End of catalog.\n"));
}

#[test]
fn bounds_record_limit() {
    let (dir, repo) = fixture("valid");
    std::fs::write(dir.path().join("context/big.md"), "a".repeat(262_144)).unwrap();
    assert_eq!(
        read_record(&repo, "context/big.md").unwrap().content.len(),
        262_144
    );
    std::fs::write(dir.path().join("context/big.md"), "a".repeat(262_145)).unwrap();
    let err = read_record(&repo, "context/big.md").unwrap_err();
    assert_eq!(err.to_string(), "record exceeds 262144 bytes");
}

#[test]
fn g3_read_record_fifo_is_not_a_file() {
    let (dir, repo) = fixture("valid");
    std::fs::create_dir_all(dir.path().join("specs")).unwrap();
    let fifo = dir.path().join("specs/f.md");
    let status = std::process::Command::new("/usr/bin/mkfifo")
        .arg(&fifo)
        .status()
        .unwrap();
    assert!(status.success());
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(read(&repo, "specs/f.md").map(|_| ()));
    });
    let result = rx
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("read must not block on a FIFO");
    assert_eq!(result.unwrap_err().to_string(), "not a file");
}

#[test]
fn bounds_page_limit() {
    let (dir, repo) = fixture("valid");
    fifty_one(dir.path());
    let page = catalog(&repo, "tickets", None, Some(500)).unwrap();
    assert_eq!(page.entries.len(), 50);
    assert!(page.next.is_some());
}

#[test]
fn bounds_paths_refused() {
    let (dir, repo) = fixture("valid");
    assert_eq!(read(&repo, "../x").unwrap_err().to_string(), OUTSIDE);
    assert_eq!(
        read(&repo, ".GIT/config").unwrap_err().to_string(),
        INSIDE_GIT
    );
    let other = tempfile::tempdir().unwrap();
    std::fs::write(other.path().join("x.md"), record("x", "X")).unwrap();
    std::os::unix::fs::symlink(other.path().join("x.md"), dir.path().join("context/out.md"))
        .unwrap();
    assert_eq!(
        read(&repo, "context/out.md").unwrap_err().to_string(),
        OUTSIDE
    );
}

#[test]
fn bounds_yaml_alias_bomb() {
    let (dir, repo) = fixture("valid");
    let mut yaml = String::from("id: bomb\ntitle: Bomb\nsummary: Summary.\nstatus: active\n");
    yaml.push_str("a: &a [\"x\", \"x\", \"x\", \"x\", \"x\", \"x\", \"x\", \"x\", \"x\", \"x\"]\n");
    for (prev, name) in "abcdefgh".chars().zip("bcdefghi".chars()) {
        let refs = vec![format!("*{prev}"); 10].join(", ");
        yaml.push_str(&format!("{name}: &{name} [{refs}]\n"));
    }
    yaml.push_str("x: *i\n");
    std::fs::write(
        dir.path().join("context/bomb.md"),
        format!("---\n{yaml}---\nBody.\n"),
    )
    .unwrap();
    let start = std::time::Instant::now();
    assert!(catalog(&repo, "context", None, None).is_err());
    assert!(start.elapsed() < std::time::Duration::from_secs(10)); // wall-clock guard against unbounded alias expansion; loose so parallel test load cannot flake it
}

#[test]
fn stages_standard_in_order() {
    let (dir, repo) = bundle("seed");
    let list = stages(&repo, "standard").unwrap();
    let ids: Vec<&str> = list.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(
        ids,
        [
            "01-intake",
            "02-plan",
            "03-test",
            "04-implement",
            "05-verify",
            "06-review",
            "07-handoff"
        ]
    );
    for s in &list {
        assert!(dir.path().join(&s.contract).is_file());
    }
}

fn stages_with(fixture_yaml: &str) -> Result<Vec<Stage>, DomainError> {
    let (dir, repo) = bundle("seed");
    std::fs::copy(
        manifest_dir()
            .join("tests/fixtures/icm/stages")
            .join(fixture_yaml),
        dir.path().join("workflows/standard/workflow.yaml"),
    )
    .unwrap();
    stages(&repo, "standard")
}

#[test]
fn stages_return_gates_rework_approval() {
    let list = stages_with("full.yaml").unwrap();
    assert_eq!(
        list[0].gates,
        [
            Gate {
                command: "lint".into(),
                expect: crate::commands::Expect::Pass
            },
            Gate {
                command: "flaky".into(),
                expect: crate::commands::Expect::Fail
            },
        ]
    );
    assert!(list[0].approval);
    assert!(list[1].rework == ["01-intake"] && list[1].gates.is_empty() && !list[1].approval);
}

#[test]
fn unknown_next_target_errors() {
    let err = stages_with("unknown-next.yaml").unwrap_err();
    assert!(matches!(err, DomainError::Context(_)));
    assert!(!err.to_string().contains("tmp"));
}

#[test]
fn unknown_rework_target_errors() {
    assert!(matches!(
        stages_with("unknown-rework.yaml").unwrap_err(),
        DomainError::Context(_)
    ));
}

#[test]
fn unknown_gate_expect_errors() {
    assert!(matches!(
        stages_with("unknown-expect.yaml").unwrap_err(),
        DomainError::Context(_)
    ));
}

fn seed_stages() -> Vec<Stage> {
    let (_dir, repo) = bundle("seed");
    stages(&repo, "standard").unwrap()
}

#[test]
fn seed_rework_edges() {
    let list = seed_stages();
    let rework = |id: &str| list.iter().find(|s| s.id == id).unwrap().rework.clone();
    assert_eq!(rework("05-verify"), ["04-implement"]);
    assert_eq!(
        rework("06-review"),
        ["02-plan", "04-implement", "05-verify"]
    );
    assert!(rework("01-intake").is_empty());
}

#[test]
fn seed_approval_on_02_06_07() {
    let approved: Vec<String> = seed_stages()
        .into_iter()
        .filter(|s| s.approval)
        .map(|s| s.id)
        .collect();
    assert_eq!(approved, ["02-plan", "06-review", "07-handoff"]);
}

#[test]
fn stages_missing_contract_named() {
    let (dir, repo) = bundle("seed");
    std::fs::remove_file(dir.path().join("workflows/standard/03-test/STAGE.md")).unwrap();
    let err = stages(&repo, "standard").unwrap_err();
    assert!(
        err.to_string()
            .contains("workflows/standard/03-test/STAGE.md")
    );
}

#[test]
fn stages_in_reads_the_snapshot_not_the_disk() {
    let (dir, repo) = bundle("seed");
    let snapshot = bundle_snapshot(&repo).unwrap();
    let before = stages(&repo, "standard").unwrap();
    let wf = dir.path().join("workflows/standard/workflow.yaml");
    let text = std::fs::read_to_string(&wf).unwrap();
    std::fs::write(&wf, text.replace("approval: true", "approval: false")).unwrap();
    assert_ne!(stages(&repo, "standard").unwrap(), before);
    assert_eq!(stages_in(&snapshot, "standard").unwrap(), before);
}

#[test]
fn stages_bad_name_refused() {
    let (_dir, repo) = bundle("seed");
    assert!(stages(&repo, "../x").is_err());
    assert!(stages(&repo, "").is_err());
}

#[test]
fn validate_accepts_valid_and_seed() {
    let (_v, valid) = fixture("valid");
    assert!(validate(&valid).is_ok());
    let (_s, seed) = bundle("seed");
    assert!(validate(&seed).is_ok());
}

#[test]
fn validate_dangling() {
    let (_d, repo) = fixture("dangling");
    assert_eq!(
        validate(&repo),
        Err(vec![Diagnostic::Unresolved {
            from: "policy/PROJECT.md".into(),
            field: "requires".into(),
            to: "context/missing.md".into(),
        }])
    );
}

#[test]
fn validate_self_loop() {
    let (_d, repo) = fixture("self-loop");
    assert_eq!(
        validate(&repo),
        Err(vec![Diagnostic::SelfLoop {
            path: "specs/a.md".into()
        }])
    );
}

#[test]
fn validate_self_loop_through_symlink() {
    let (dir, repo) = fixture("self-loop");
    std::os::unix::fs::symlink("a.md", dir.path().join("specs/b.md")).unwrap();
    let path = dir.path().join("specs/a.md");
    let text = std::fs::read_to_string(&path).unwrap();
    let changed = text.replace("requires: [specs/a.md]", "requires: [specs/b.md]");
    assert_ne!(text, changed);
    std::fs::write(&path, changed).unwrap();
    let got = validate(&repo).unwrap_err();
    assert!(
        got.contains(&Diagnostic::SelfLoop {
            path: "specs/a.md".into()
        }),
        "{got:?}"
    );
}

#[test]
fn validate_cycle() {
    let (_d, repo) = fixture("cycle");
    assert_eq!(
        validate(&repo),
        Err(vec![Diagnostic::Cycle {
            paths: vec![
                "specs/a.md".into(),
                "specs/b.md".into(),
                "specs/c.md".into()
            ],
        }])
    );
}

#[test]
fn validate_unknown_next() {
    let (dir, repo) = fixture("valid");
    let wf = dir.path().join("workflows/standard/workflow.yaml");
    let text = std::fs::read_to_string(&wf).unwrap();
    std::fs::write(&wf, text.replace("next: [02-plan]", "next: [09-nope]")).unwrap();
    assert_eq!(
        validate(&repo),
        Err(vec![Diagnostic::Unresolved {
            from: "workflows/standard/workflow.yaml".into(),
            field: "next".into(),
            to: "09-nope".into(),
        }])
    );
}

#[test]
fn validate_shadowed_index() {
    let (dir, repo) = fixture("valid");
    std::fs::write(dir.path().join("policy/INDEX.md"), "x").unwrap();
    assert_eq!(
        validate(&repo),
        Err(vec![Diagnostic::ShadowedIndex {
            path: "policy/INDEX.md".into()
        }])
    );
}

#[test]
fn digest_stable_across_copies() {
    let (_a, first) = fixture("valid");
    let (_b, second) = fixture("valid");
    let d1 = bundle_digest(&bundle_snapshot(&first).unwrap());
    let d2 = bundle_digest(&bundle_snapshot(&second).unwrap());
    assert_eq!(d1, d2);
}

#[test]
fn digest_sees_policy_byte() {
    let (dir, repo) = fixture("valid");
    let before = bundle_digest(&bundle_snapshot(&repo).unwrap());
    let path = dir.path().join("policy/PROJECT.md");
    let mut bytes = std::fs::read(&path).unwrap();
    bytes[0] ^= 1;
    std::fs::write(&path, bytes).unwrap();
    let after = bundle_digest(&bundle_snapshot(&repo).unwrap());
    assert_ne!(before, after);
}

#[test]
fn digest_ignores_tickets() {
    let (dir, repo) = fixture("valid");
    let before = bundle_digest(&bundle_snapshot(&repo).unwrap());
    let path = dir.path().join("tickets/T-1.md");
    let mut text = std::fs::read_to_string(&path).unwrap();
    text.push_str("edited\n");
    std::fs::write(&path, text).unwrap();
    let after = bundle_digest(&bundle_snapshot(&repo).unwrap());
    assert_eq!(before, after);
}

#[test]
fn digest_refuses_symlink() {
    let (dir, repo) = fixture("valid");
    std::os::unix::fs::symlink(
        dir.path().join("policy/PROJECT.md"),
        dir.path().join("skills/evil.md"),
    )
    .unwrap();
    let err = bundle_snapshot(&repo).unwrap_err();
    assert!(err.to_string().contains("symlink"), "{err}");
}

#[test]
fn digest_known_answer() {
    assert_eq!(bundle_digest(&[]), sha(b""));
    assert_eq!(
        sha(b""),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    let mut buf = b"a\0".to_vec();
    buf.extend_from_slice(sha(b"x").as_bytes());
    buf.push(b'\n');
    assert_eq!(bundle_digest(&[("a".into(), b"x".to_vec())]), sha(&buf));
}

const WALK_ID: &str = "8caa9d62-963a-4d9b-8f13-16b7f10c7b80";

/// seed + walk overlay, committed, opened as a ContextRepo.
pub(crate) fn walk_bundle() -> (tempfile::TempDir, ContextRepo) {
    let (dir, repo) = bundle("seed");
    copy_dir(&manifest_dir().join("tests/fixtures/icm/walk"), dir.path());
    git(dir.path(), &["add", "-A"]);
    git(dir.path(), &["commit", "-q", "-m", "walk"]);
    (dir, repo)
}

#[test] // AC3
fn active_run_reads_fixture() {
    let (dir, repo) = walk_bundle();
    let head = git(dir.path(), &["rev-parse", "HEAD"]);
    let on_disk = std::fs::read_to_string(dir.path().join("runs/run-0001/run.md")).unwrap();
    let digest = on_disk
        .lines()
        .find_map(|l| l.strip_prefix("bundle_digest: "))
        .unwrap();
    let run = active_run(&repo, WALK_ID, "WALK-055").unwrap();
    assert_eq!(run.id, "run-0001");
    assert_eq!(run.ticket, "WALK-055");
    assert_eq!(run.workflow, "standard");
    assert_eq!(run.current_stage, "03-test");
    assert_eq!(run.contract, "workflows/standard/03-test/STAGE.md");
    assert_eq!(run.bundle_digest, digest);
    assert_eq!(git(dir.path(), &["status", "--porcelain"]), "");
    assert_eq!(git(dir.path(), &["rev-parse", "HEAD"]), head);
}

#[test]
fn active_run_refuses() {
    let other = "00000000-0000-4000-8000-000000000000";
    // (project, ticket, file to edit, from, to, expected message fragment)
    let cases: [(&str, &str, &str, &str, &str, &str); 9] = [
        (other, "WALK-055", "", "", "", "belongs to another project"),
        (
            WALK_ID,
            "WALK-055",
            "runs/run-0001/run.md",
            "ticket: WALK-055",
            "ticket: WALK-001",
            "belongs to another ticket",
        ),
        (
            WALK_ID,
            "WALK-055",
            "runs/run-0001/run.md",
            "id: run-0001",
            "id: run-0002",
            "id does not match",
        ),
        (
            WALK_ID,
            "WALK-055",
            "runs/run-0001/run.md",
            "current_stage: 03-test",
            "current_stage: 99-nope",
            "unknown stage 99-nope",
        ),
        (
            WALK_ID,
            "WALK-055",
            "runs/run-0001/run.md",
            "bundle_digest: ",
            "bundle_digest: Z",
            "invalid bundle_digest",
        ),
        (
            WALK_ID,
            "WALK-055",
            "tickets/WALK-055.md",
            "active_run: run-0001",
            "active_run: run-0009",
            "runs/run-0009/run.md: not found",
        ),
        (
            WALK_ID,
            "WALK-055",
            "tickets/WALK-055.md",
            "active_run: run-0001\n",
            "",
            "no active run",
        ),
        (
            WALK_ID,
            "WALK-055",
            "tickets/WALK-055.md",
            "active_run: run-0001",
            "active_run: ../x",
            "invalid active_run",
        ),
        (
            WALK_ID,
            "WALK-055",
            "runs/run-0001/run.md",
            "id: run-0001",
            "id: [",
            "run.md",
        ),
    ];
    for (project, ticket, file, from, to, want) in cases {
        let (dir, repo) = walk_bundle();
        if !file.is_empty() {
            let path = dir.path().join(file);
            let text = std::fs::read_to_string(&path).unwrap();
            assert!(text.contains(from), "{file}: fixture lacks {from:?}");
            std::fs::write(&path, text.replacen(from, to, 1)).unwrap();
        }
        let err = active_run(&repo, project, ticket).unwrap_err().to_string();
        assert!(err.contains(want), "{want}: got {err}");
        assert!(!err.contains(dir.path().to_str().unwrap()), "{err}");
    }
    let (_dir, repo) = walk_bundle();
    for bad in ["", "../x", ".hidden", "a/b", "WALK 055"] {
        let err = active_run(&repo, WALK_ID, bad).unwrap_err().to_string();
        assert!(err.contains("invalid ticket id"), "{bad}: {err}");
    }
}

#[test] // AC4
fn run_keeps_old_digest() {
    let (dir, repo) = walk_bundle();
    let d = bundle_digest(&bundle_snapshot(&repo).unwrap());
    let run = active_run(&repo, WALK_ID, "WALK-055").unwrap();
    assert_eq!(run.bundle_digest, d, "set walk run.md bundle_digest to {d}");
    let path = dir.path().join("policy/PROJECT.md");
    let mut bytes = std::fs::read(&path).unwrap();
    bytes[0] ^= 1;
    std::fs::write(&path, bytes).unwrap();
    assert_ne!(bundle_digest(&bundle_snapshot(&repo).unwrap()), d);
    assert_eq!(
        active_run(&repo, WALK_ID, "WALK-055")
            .unwrap()
            .bundle_digest,
        d
    );
}

#[test]
fn g1_loop_config_bounds() {
    let rel = "workflows/looping/workflow.yaml";
    let yaml = std::fs::read_to_string(manifest_dir().join("tests/fixtures/icm/runtime").join(rel))
        .unwrap();
    let parse = |text: String| loop_config_in(&[(rel.to_string(), text.into_bytes())], "looping");
    let cfg = parse(yaml.clone()).unwrap();
    assert_eq!(cfg.roles.planner, "mock-plan");
    assert_eq!(cfg.roles.executor, "mock-exec");
    assert_eq!(cfg.roles.verifier, "mock-verify");
    assert_eq!(
        cfg.budgets,
        LoopPolicy {
            max_iterations: 3,
            max_duration_seconds: 60,
            max_agent_invocations: 9,
            no_progress_limit: 3,
            on_exhaustion: OnExhaustion::RequireHuman,
        }
    );
    for (from, to) in [
        ("on_exhaustion:", "surprise: 1, on_exhaustion:"),
        ("max_iterations: 3", "max_iterations: 0"),
        ("max_duration_seconds: 60", "max_duration_seconds: 14401"),
        ("on_exhaustion: require_human", "on_exhaustion: retry"),
        (", verifier: mock-verify", ""),
        ("planner: mock-plan", "planner: Bad/Id"),
        ("loop: {", "# {"),
    ] {
        assert!(yaml.contains(from), "{from}");
        assert!(parse(yaml.replace(from, to)).is_err(), "{to}");
    }
}

#[test]
fn mig_g1_readme_is_not_a_record() {
    let (dir, repo) = fixture("valid");
    std::fs::write(dir.path().join("tickets/README.md"), "# Tickets\n").unwrap();
    assert!(validate(&repo).is_ok());
}

#[test] // HIVE-047 G1
fn seed_prompts_report_plan_and_claim_and_end_saves_unasked() {
    let work = include_str!("../../seed/workflow/work.md");
    let end = include_str!("../../seed/workflow/end.md");
    for want in [
        "Report the plan",
        "Task A",
        "Tell the developer the claim succeeded",
        "At 75% or more, proceed",
        "wait for approval",
    ] {
        assert!(work.contains(want), "work: {want}");
    }
    assert!(work.find("Report the plan") < work.find("Failing test first"));
    assert!(!end.contains("explicit yes"));
    assert!(!end.contains("on approval"));
    assert!(end.contains("do not ask"));
}
