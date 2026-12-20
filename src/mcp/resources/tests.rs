use std::path::Path;

use rmcp::model::ErrorCode;

use super::*;
use crate::context::tests::{copy_dir, git, manifest_dir};
use crate::context::{RECORD_LIMIT, SHELVES, approx_tokens};
use crate::domain::Project;
use crate::storage::tests::real_git;
use crate::storage::{ContextRepo, Git};

const ID: &str = "8caa9d62-963a-4d9b-8f13-16b7f10c7b80";

fn state(ctx: &Path, app: &Path) -> State {
    State {
        repo: ContextRepo::new(Git {
            program: real_git().into_os_string(),
            root: ctx.into(),
        })
        .unwrap(),
        project: Project::locate(app).unwrap(),
        ticket_key: "WALK".into(),
        last_pull: std::sync::Mutex::new(None),
        state_dir: app.join("state"),
    }
}

fn app(manifest: bool) -> tempfile::TempDir {
    let app = tempfile::tempdir().unwrap();
    git(app.path(), &["init", "-q"]);
    if manifest {
        std::fs::create_dir(app.path().join(".hive")).unwrap();
        std::fs::copy(
            manifest_dir().join("tests/fixtures/icm/walk.project.yaml"),
            app.path().join(".hive/project.yaml"),
        )
        .unwrap();
    }
    app
}

fn walk() -> (tempfile::TempDir, tempfile::TempDir, State) {
    let ctx = tempfile::tempdir().unwrap();
    copy_dir(&manifest_dir().join("seed"), ctx.path());
    copy_dir(&manifest_dir().join("tests/fixtures/icm/walk"), ctx.path());
    git(ctx.path(), &["init", "-q"]);
    git(ctx.path(), &["add", "-A"]);
    git(ctx.path(), &["commit", "-q", "-m", "walk"]);
    let app = app(true);
    let s = state(ctx.path(), app.path());
    (ctx, app, s)
}

fn uri(rel: &str) -> String {
    format!("{SCHEME}{ID}/{rel}")
}

#[test]
fn list_is_entry_plus_nine_catalogs() {
    let (_c, _a, s) = walk();
    let uris: Vec<String> = list(&s).unwrap().into_iter().map(|r| r.uri).collect();
    let mut want = vec![uri("AGENTS.md")];
    want.extend(SHELVES.iter().map(|sh| uri(&format!("{sh}/INDEX.md"))));
    assert_eq!(uris.len(), 10);
    assert_eq!(uris, want);
    for u in &uris {
        assert!(!read(&s, u).unwrap().content.is_empty(), "{u}");
    }
}

#[test] // AC1
fn skills_catalog_pages_to_a_skill() {
    let (c, _a, s) = walk();
    for i in 0..51 {
        let dir = c.path().join(format!("skills/s-{i:03}"));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("SKILL.md"),
            format!(
                "---\nid: s-{i:03}\ntitle: Skill\nsummary: Summary.\nstatus: active\n---\nBody.\n"
            ),
        )
        .unwrap();
    }
    let page1 = read(&s, &uri("skills/INDEX.md")).unwrap().content;
    assert!(!page1.contains("triage"), "{page1}");
    let next = page1
        .lines()
        .find_map(|l| l.strip_prefix("Next page: "))
        .expect("next page");
    let page2 = read(&s, &uri(next)).unwrap().content;
    assert!(page2.contains("triage"), "{page2}");
    let skill = read(&s, &uri("skills/triage/SKILL.md")).unwrap().content;
    assert!(skill.contains("id: triage"));
}

#[test] // AC2
fn same_uri_after_restart_and_second_checkout() {
    let (c, a, s) = walk();
    let rebuilt = state(c.path(), a.path());
    let clone = tempfile::tempdir().unwrap();
    git(
        clone.path(),
        &["clone", "-q", c.path().to_str().unwrap(), "."],
    );
    let app_b = app(true);
    let b = state(clone.path(), app_b.path());
    let mut uris: Vec<String> = list(&s).unwrap().into_iter().map(|r| r.uri).collect();
    uris.push(uri("tickets/WALK-055.md"));
    uris.push(uri("skills/triage/SKILL.md"));
    for u in &uris {
        let first = read(&s, u).unwrap();
        for other in [&rebuilt, &b] {
            let got = read(other, u).unwrap();
            assert_eq!(got.content, first.content, "{u}");
            assert_eq!(got.version, first.version, "{u}");
        }
    }
}

#[test]
fn uri_rejects() {
    let (_c, _a, s) = walk();
    let long = format!(
        "{SCHEME}{ID}/{}",
        "a".repeat(4097 - SCHEME.len() - ID.len() - 1)
    );
    assert_eq!(long.len(), 4097);
    let bad: Vec<String> = vec![
        format!("file:///{ID}/AGENTS.md"),
        format!("{SCHEME}{ID}"),
        format!("{SCHEME}{ID}/"),
        format!("{SCHEME}{ID}/skills/"),
        format!("{SCHEME}other/AGENTS.md"),
        format!("{SCHEME}{}/AGENTS.md", ID.to_uppercase()),
        uri("../AGENTS.md"),
        uri("skills/../AGENTS.md"),
        uri("./AGENTS.md"),
        uri("skills//triage/SKILL.md"),
        uri("%2e%2e/AGENTS.md"),
        uri("%41GENTS.md"),
        uri("AGENTS.md#x"),
        uri("skills\\triage\\SKILL.md"),
        uri("AGENTS .md"),
        uri("AGENTS\u{7}.md"),
        uri("policy/PROJECT.md?cursor=abc"),
        uri("tickets/INDEX.md?x=1"),
        uri("runs/INDEX.md?cursor=ab"),
        uri("skills/INDEX.md?cursor="),
        uri("skills/INDEX.md?cursor=AB"),
        long,
    ];
    for u in &bad {
        let err = read(&s, u).unwrap_err().to_string();
        assert!(
            err == "invalid uri" || err == "unknown project",
            "{u:?}: {err}"
        );
    }
}

#[test]
fn uri_storage_guards() {
    let (c, _a, s) = walk();
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("secret.md"), "secret").unwrap();
    let root = c.path();
    std::os::unix::fs::symlink(outside.path().join("secret.md"), root.join("out.md")).unwrap();
    std::os::unix::fs::symlink(root.join(".git/config"), root.join("ingit.md")).unwrap();
    std::os::unix::fs::symlink(root.join("nope"), root.join("dangling.md")).unwrap();
    for rel in [
        ".git/config",
        ".GIT/config",
        "out.md",
        "ingit.md",
        "dangling.md",
    ] {
        let err = read(&s, &uri(rel)).unwrap_err().to_string();
        for dir in [root, outside.path()] {
            assert!(!err.contains(dir.to_str().unwrap()), "{rel}: {err}");
        }
    }
}

#[test]
fn schema1_refused() {
    let (c, _a, _s) = walk();
    let app = app(false);
    let s = state(c.path(), app.path());
    let err = list(&s).unwrap_err().to_string();
    assert!(err.contains("schema-2"), "{err}");
    let err = read(&s, &uri("AGENTS.md")).unwrap_err().to_string();
    assert!(err.contains("schema-2"), "{err}");
}

#[test]
fn error_mapping() {
    let missing = error(DomainError::Context("not found".into()));
    assert_eq!(missing.code, ErrorCode::RESOURCE_NOT_FOUND);
    let internal = error(DomainError::Internal);
    assert_eq!(internal.code, ErrorCode::INTERNAL_ERROR);
    assert_eq!(internal.message, "internal error");
    let other = error(DomainError::Context("invalid uri".into()));
    assert_eq!(other.code, ErrorCode::INVALID_PARAMS);
    assert_eq!(other.message, "invalid uri");
}

#[test] // AC5
fn scripted_walk() {
    let (c, _a, s) = walk();
    let head = git(c.path(), &["rev-parse", "HEAD"]);
    let mut sizes: Vec<usize> = Vec::new();
    let listed = list(&s).unwrap();
    sizes.push(listed.iter().map(|r| r.uri.len()).sum());
    let mut fetch = |rel: &str| -> String {
        let content = read(&s, &uri(rel)).unwrap().content;
        sizes.push(content.len());
        content
    };
    assert!(fetch("AGENTS.md").contains("Next page:"));
    let page1 = fetch("tickets/INDEX.md");
    let next = page1
        .lines()
        .find_map(|l| l.strip_prefix("Next page: "))
        .expect("next page")
        .to_owned();
    assert!(fetch(&next).contains("WALK-055"));
    assert!(fetch("tickets/WALK-055.md").contains("active_run: run-0001"));
    assert!(fetch("runs/run-0001/run.md").contains("current_stage: 03-test"));
    assert!(fetch("workflows/standard/workflow.yaml").contains("03-test"));
    let stage = fetch("workflows/standard/03-test/STAGE.md");
    assert_eq!(sizes.len(), 8);
    assert!(sizes.iter().all(|n| *n as u64 <= RECORD_LIMIT));
    let on_disk =
        std::fs::read_to_string(c.path().join("workflows/standard/03-test/STAGE.md")).unwrap();
    assert_eq!(stage, on_disk);
    let intake =
        std::fs::read_to_string(c.path().join("workflows/standard/01-intake/STAGE.md")).unwrap();
    assert_ne!(stage, intake);
    let total: usize = sizes.iter().sum();
    println!(
        "walk: {total} bytes ≈{} tokens",
        approx_tokens(&vec![0; total])
    );
    assert_eq!(git(c.path(), &["status", "--porcelain"]), "");
    assert_eq!(git(c.path(), &["rev-parse", "HEAD"]), head);
}
