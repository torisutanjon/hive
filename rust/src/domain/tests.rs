use std::path::Path;

use super::{DomainError, Project, delete, write};
use crate::security::TrustReceipt;
use crate::storage::ContextRepo;
use crate::storage::tests::{delete_request, gated_repo, git, snapshot, write_request};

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
    std::os::unix::fs::symlink(empty.path(), dir.path().join(".hive")).unwrap();
    refuses(dir.path(), &project, "symlink");
}
