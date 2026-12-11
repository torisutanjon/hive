use std::os::unix::fs::symlink;
use std::path::Path;

use super::{DomainError, Project, delete, history, js_trim, list, search, shared, write};
use crate::security::TrustReceipt;
use crate::storage::tests::shared as basic;
use crate::storage::tests::{
    INSIDE_GIT, OUTSIDE, commit_file, delete_request, gated_repo, git, real_git, snapshot,
    write_request,
};
use crate::storage::{ContextRepo, Git};

const ID: &str = "8caa9d62-963a-4d9b-8f13-16b7f10c7b80";
const MANIFEST: &str = "schema_version: 2\nproject_id: 8caa9d62-963a-4d9b-8f13-16b7f10c7b80\n\
     project_key: APP\ncontext:\n  remote: git@github.com:example/app-context.git\n  \
     branch: main\nruntime:\n  minimum_version: 2.0.0\nworkflow:\n  profile: standard\n  \
     policy_ref: policy/PROJECT.md\n";

/// An app repo (`git init -q`), with `.hive/project.yaml` = `manifest` if given.
pub(crate) fn app(manifest: Option<&str>) -> (tempfile::TempDir, Project) {
    let dir = tempfile::tempdir().unwrap();
    git(dir.path(), &["init", "-q"]);
    if let Some(manifest) = manifest {
        add_manifest(dir.path(), manifest);
    }
    let project = Project::locate(dir.path()).unwrap();
    (dir, project)
}

fn add_manifest(app: &Path, manifest: &str) {
    std::fs::create_dir(app.join(".hive")).unwrap();
    std::fs::write(app.join(".hive/project.yaml"), manifest).unwrap();
}

/// Every mutation, results dropped to `()`. Goal 3 appends revert and new_ticket.
fn mutations(
    repo: &ContextRepo,
    project: &Project,
    receipt: Option<&TrustReceipt>,
) -> Vec<Result<(), DomainError>> {
    vec![
        write(repo, project, receipt, write_request("notes/b.md", None)).map(drop),
        delete(repo, project, receipt, delete_request("a.md")).map(drop),
    ]
}

#[test] // HIVE-039 ticket-level red test
fn manifest_gates_every_mutation_before_any_git() {
    let (_tools, dir, log, repo) = gated_repo();
    let (_app, project) = app(Some(MANIFEST));
    let before = snapshot(dir.path());
    let forged = TrustReceipt {
        project_id: ID.into(),
        bundle_hash: "a".repeat(64),
    };
    for (receipt, text) in [
        (None, "trust receipt required"),
        (Some(&forged), "trust receipt is not valid"),
    ] {
        for result in mutations(&repo, &project, receipt) {
            assert_eq!(result.unwrap_err().to_string(), text);
        }
        assert_eq!(std::fs::read(&log).unwrap(), b"");
        assert_eq!(snapshot(dir.path()), before);
    }
}

#[test]
fn gate_is_read_on_every_call() {
    let (_tools, _dir, _log, repo) = gated_repo();
    let (app_dir, project) = app(None);
    write(&repo, &project, None, write_request("notes/b.md", None)).unwrap();
    add_manifest(app_dir.path(), MANIFEST);
    let error = write(&repo, &project, None, write_request("notes/c.md", None)).unwrap_err();
    assert_eq!(error.to_string(), "trust receipt required");
}

#[test]
fn bad_manifest_refuses_mutations_without_leaking_paths() {
    let (_tools, _dir, log, repo) = gated_repo();
    let refuses = |app_dir: &Path, project: &Project, expected: &str| {
        for result in mutations(&repo, project, None) {
            let text = result.unwrap_err().to_string();
            assert!(text.contains(expected), "{text}");
            assert!(!text.contains(app_dir.to_str().unwrap()), "{text}");
        }
        assert_eq!(std::fs::read(&log).unwrap(), b"");
    };

    let (dir, project) = app(Some("schema_version: ["));
    refuses(dir.path(), &project, ".hive/project.yaml");

    let (dir, project) = app(None);
    std::fs::create_dir_all(dir.path().join(".hive/project.yaml")).unwrap();
    refuses(dir.path(), &project, "not a regular file");

    let (dir, project) = app(None);
    let empty = tempfile::tempdir().unwrap();
    symlink(empty.path(), dir.path().join(".hive")).unwrap();
    refuses(dir.path(), &project, "symlink");
}

fn json(value: &impl serde::Serialize) -> String {
    serde_json::to_string(value).unwrap()
}

fn message<T: std::fmt::Debug>(result: Result<T, DomainError>) -> String {
    result.unwrap_err().to_string()
}

fn paths(repo: &ContextRepo, query: &str) -> Vec<String> {
    let matches = search(repo, query).unwrap();
    matches.into_iter().map(|m| m.path).collect()
}

// MCP-LIST-001/002, MCP-SEARCH-001/002, MCP-HISTORY-001/002, MCP-WHOAMI-001/002
#[test]
fn read_ports_match_v1_fixtures() {
    let s = basic();
    assert_eq!(
        json(&list(&s.repo, "").unwrap()),
        r#"[{"name":"notes","type":"dir"},{"name":"project.md","type":"file"}]"#
    );
    assert_eq!(message(list(&s.repo, "nope")), "not found");
    assert_eq!(
        json(&search(&s.repo, "hello").unwrap()),
        r#"[{"path":"notes/a.md","line":1,"text":"Hello World"}]"#
    );
    assert_eq!(message(search(&s.repo, "  ")), "query must not be empty");

    let entries = history(&s.repo, Some("notes/a.md"), None).unwrap();
    assert_eq!(entries.len(), 1);
    let commit = &entries[0].commit;
    assert_eq!(commit.len(), 40);
    assert!(commit.bytes().all(|b| b.is_ascii_hexdigit()));
    assert_eq!(
        json(&entries),
        format!(
            r#"[{{"commit":"{commit}","author":{{"name":"Seed","email":"seed@x"}},"date":"{}","message":"seed"}}]"#,
            entries[0].date
        )
    );
    assert_eq!(
        message(history(&s.repo, Some(".git/config"), None)),
        INSIDE_GIT
    );

    assert!(shared(&s.repo).unwrap());
    let local = tempfile::tempdir().unwrap();
    git(local.path(), &["init", "-q"]);
    let repo = ContextRepo::new(Git {
        program: real_git().into(),
        root: local.path().to_path_buf(),
    })
    .unwrap();
    assert!(!shared(&repo).unwrap());
}

#[test]
fn list_hides_git_any_case_and_symlinks() {
    let s = basic();
    std::fs::create_dir(s.local.join("notes/.GIT")).unwrap();
    symlink("a.md", s.local.join("notes/link.md")).unwrap();
    assert_eq!(
        json(&list(&s.repo, "notes").unwrap()),
        r#"[{"name":"a.md","type":"file"}]"#
    );
}

#[test]
fn list_of_a_file_is_not_a_directory() {
    let s = basic();
    assert_eq!(message(list(&s.repo, "project.md")), "not a directory");
    assert_eq!(message(list(&s.repo, "../x")), OUTSIDE);
}

#[test]
fn js_trim_matches_javascript() {
    assert_eq!(js_trim("\u{feff} a\u{85}"), "a\u{85}");
}

#[test]
fn search_caps_at_50() {
    let s = basic();
    std::fs::write(s.local.join("many.md"), "needle\n".repeat(60)).unwrap();
    assert_eq!(search(&s.repo, "needle").unwrap().len(), 50);
}

#[test]
fn search_orders_by_utf16() {
    let s = basic();
    for name in ["\u{e000}.md", "\u{10000}.md"] {
        std::fs::write(s.local.join(name), "needle").unwrap();
    }
    assert_eq!(paths(&s.repo, "needle"), ["\u{10000}.md", "\u{e000}.md"]);
}

#[test]
fn search_skips_escaping_links_md_dirs_and_git() {
    let s = basic();
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("o.md"), "needle").unwrap();
    symlink(outside.path().join("o.md"), s.local.join("out.md")).unwrap();
    std::fs::create_dir(s.local.join("d.md")).unwrap();
    std::fs::create_dir(s.local.join(".GIT")).unwrap();
    std::fs::write(s.local.join(".GIT/x.md"), "needle").unwrap();
    std::fs::create_dir(s.local.join("real")).unwrap();
    std::fs::write(s.local.join("real/r.md"), "needle").unwrap();
    symlink("real", s.local.join("alias")).unwrap();
    assert_eq!(paths(&s.repo, "needle"), ["real/r.md"]);
}

#[test]
fn history_limit_clamps() {
    let s = basic();
    commit_file(&s.local, "b.md", "1", "two");
    commit_file(&s.local, "b.md", "2", "three");
    let count = |limit| history(&s.repo, None, limit).unwrap().len();
    assert_eq!(count(Some(1)), 1);
    assert_eq!(count(Some(0)), 1);
    assert_eq!(count(None), 3);
}

#[test]
fn history_of_a_deleted_path_still_lists_it() {
    let s = basic();
    git(&s.local, &["rm", "-q", "notes/a.md"]);
    git(&s.local, &["commit", "-qm", "gone"]);
    let entries = history(&s.repo, Some("notes/a.md"), None).unwrap();
    let messages: Vec<_> = entries.iter().map(|e| e.message.as_str()).collect();
    assert_eq!(messages, ["gone", "seed"]);
}

#[test]
fn history_guards_the_path_and_treats_dot_as_the_root() {
    let s = basic();
    commit_file(&s.local, "b.md", "1", "two");
    assert_eq!(message(history(&s.repo, Some("../x"), None)), OUTSIDE);
    assert_eq!(
        json(&history(&s.repo, Some("."), None).unwrap()),
        json(&history(&s.repo, None, None).unwrap())
    );
}
