use std::collections::BTreeMap;
use std::os::unix::fs::symlink;
use std::path::Path;

use super::{
    Author, DomainError, Project, RevertRequest, RevertResult, TicketRequest, TicketResult, delete,
    history, js_trim, list, load_workflows, new_ticket, revert, search, shared, workflow, write,
};
use crate::security::TrustReceipt;
use crate::storage::tests::shared as basic;
use crate::storage::tests::{
    INSIDE_GIT, OUTSIDE, Shared, author, commit_file, delete_request, gated_repo, git, real_git,
    snapshot, write_request,
};
use crate::storage::{ContextRepo, Git};
use crate::workflow::render;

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

/// Every mutation, results dropped to `()`.
fn mutations(
    repo: &ContextRepo,
    project: &Project,
    receipt: Option<&TrustReceipt>,
) -> Vec<Result<(), DomainError>> {
    vec![
        write(repo, project, receipt, write_request("notes/b.md", None)).map(drop),
        delete(repo, project, receipt, delete_request("a.md")).map(drop),
        revert(
            repo,
            project,
            receipt,
            revert_request(&"a".repeat(7), author()),
        )
        .map(drop),
        new_ticket(
            repo,
            project,
            receipt,
            ticket_request("HIVE", "t", author()),
        )
        .map(drop),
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
fn a_pulled_bundle_change_is_refused_before_any_mutation() {
    let s = basic();
    let (_app, project) = app(Some(MANIFEST));
    let receipt = TrustReceipt {
        project_id: ID.into(),
        bundle_hash: crate::context::bundle_digest(
            &crate::context::bundle_snapshot(&s.repo).unwrap(),
        ),
    };
    let seed = head(&s.local, "%H");
    git(s.tmp.path(), &["clone", "-q", "origin.git", "other"]);
    let other = s.tmp.path().join("other");
    std::fs::create_dir(other.join("commands")).unwrap();
    std::fs::write(other.join("commands/x.yaml"), "new\n").unwrap();
    git(&other, &["add", "-A"]);
    git(&other, &["commit", "-qm", "bundle"]);
    git(&other, &["push", "-q", "origin", "main"]);
    let remote = head(&other, "%H");

    // Each mutation starts from the approved clone, so each one has to pull the change.
    let rewind = || git(&s.local, &["reset", "-q", "--hard", &seed]);
    for i in 0..4 {
        rewind();
        let (repo, receipt) = (&s.repo, Some(&receipt));
        let result = match i {
            0 => write(repo, &project, receipt, write_request("notes/b.md", None)).map(drop),
            1 => delete(repo, &project, receipt, delete_request("notes/a.md")).map(drop),
            2 => revert(repo, &project, receipt, revert_request(&seed, author())).map(drop),
            _ => new_ticket(
                repo,
                &project,
                receipt,
                ticket_request("HIVE", "t", author()),
            )
            .map(drop),
        };
        assert_eq!(
            message(result),
            "trust receipt is not valid",
            "mutation {i}"
        );
        assert_eq!(head(&s.local, "%H"), remote, "mutation {i}");
        assert_eq!(head(&s.origin, "%H"), remote, "mutation {i}");
        assert_clean(&s);
    }
}

#[test]
fn g4_matching_receipt_allows_write() {
    let (_tools, _dir, _log, repo) = gated_repo();
    let (_app, project) = app(Some(MANIFEST));
    let receipt = TrustReceipt {
        project_id: ID.into(),
        bundle_hash: crate::context::bundle_digest(
            &crate::context::bundle_snapshot(&repo).unwrap(),
        ),
    };
    write(
        &repo,
        &project,
        Some(&receipt),
        write_request("notes/b.md", None),
    )
    .unwrap();
}

#[test]
fn mig_g2_marked_context_without_manifest_refuses_every_mutation() {
    let s = basic();
    let seed = head(&s.local, "%H");
    s.remote_edit("schema.json", "{\"schema_version\":2}\n");
    let remote = head(&s.tmp.path().join("other"), "%H");

    for i in 0..4 {
        git(&s.local, &["reset", "-q", "--hard", &seed]);
        let (repo, project) = (&s.repo, &s.project);
        let result = match i {
            0 => write(repo, project, None, write_request("notes/b.md", None)).map(drop),
            1 => delete(repo, project, None, delete_request("notes/a.md")).map(drop),
            2 => revert(repo, project, None, revert_request(&seed, author())).map(drop),
            _ => new_ticket(repo, project, None, ticket_request("HIVE", "t", author())).map(drop),
        };
        assert_eq!(
            message(result),
            "context repo uses Hive schema 2; add .hive/project.yaml to this project",
            "mutation {i}"
        );
        assert_eq!(head(&s.local, "%H"), remote, "mutation {i}");
        assert_eq!(head(&s.origin, "%H"), remote, "mutation {i}");
        assert_clean(&s);
    }
}

#[test]
fn mig_g2_new_ticket_on_a_marked_context_adds_id_and_summary() {
    let s = basic();
    commit_file(&s.local, "schema.json", "{\"schema_version\":2}\n", "mark");
    git(&s.local, &["push", "-q", "origin", "main"]);
    let (_app, project) = app(Some(MANIFEST));
    let receipt = TrustReceipt {
        project_id: ID.into(),
        bundle_hash: crate::context::bundle_digest(
            &crate::context::bundle_snapshot(&s.repo).unwrap(),
        ),
    };
    let request = ticket_request("HIVE", "Fix \"login\"", author());
    new_ticket(&s.repo, &project, Some(&receipt), request).unwrap();
    assert_eq!(
        file(&s, "tickets/HIVE-001.md"),
        "---\nid: \"HIVE-001\"\ntitle: \"Fix \\\"login\\\"\"\nsummary: \"Fix \\\"login\\\"\"\n\
         status: todo\nassignee: \"\"\nlinks: []\n---\n\n# HIVE-001: Fix \"login\"\n"
    );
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

fn revert_request(commit: &str, author: Author) -> RevertRequest {
    RevertRequest {
        commit: commit.into(),
        author,
    }
}

fn ticket_request(key: &str, title: &str, author: Author) -> TicketRequest {
    TicketRequest {
        key: key.into(),
        title: title.into(),
        author,
    }
}

fn developer(name: &str) -> Author {
    Author {
        name: name.into(),
        email: format!("{}@example.com", name.to_lowercase()),
    }
}

fn write_as_ada(s: &Shared, path: &str, content: &str, message: &str) -> String {
    let mut request = write_request(path, None);
    request.content = content.into();
    request.message = message.into();
    request.author = developer("Ada");
    if let Ok(old) = std::fs::read(s.local.join(path)) {
        request.base = Some(super::sha256(&old));
    }
    let written = write(&s.repo, &s.project, None, request).unwrap();
    written.commit.unwrap()
}

fn revert_as_bob(s: &Shared, commit: &str) -> Result<RevertResult, DomainError> {
    let request = revert_request(commit, developer("Bob"));
    revert(&s.repo, &s.project, None, request)
}

fn ticket(s: &Shared, title: &str) -> Result<TicketResult, DomainError> {
    let request = ticket_request("HIVE", title, developer("Ada"));
    new_ticket(&s.repo, &s.project, None, request)
}

fn commits(dir: &Path) -> usize {
    git(dir, &["rev-list", "--count", "main"]).parse().unwrap()
}

fn head(dir: &Path, format: &str) -> String {
    git(dir, &["log", "-1", &format!("--format={format}")])
}

fn file(s: &Shared, path: &str) -> String {
    std::fs::read_to_string(s.local.join(path)).unwrap()
}

fn assert_clean(s: &Shared) {
    assert_eq!(git(&s.local, &["status", "--porcelain"]), "");
    assert!(!s.local.join(".git/REVERT_HEAD").exists());
}

// MCP-REVERT-001/002/003, GIT-REVERTCONFLICT-001, GIT-REVERTNOOP-001
#[test]
fn revert_matches_v1_fixtures() {
    let s = basic();
    let before = commits(&s.local);
    let c1 = write_as_ada(&s, "notes/b.md", "B\n", "add b");
    let reverted = revert_as_bob(&s, &c1).unwrap();
    assert_eq!(reverted.reverted, c1);
    assert_eq!(reverted.commit, Some(git(&s.local, &["rev-parse", "HEAD"])));
    assert!(!s.local.join("notes/b.md").exists());
    assert_eq!(commits(&s.local), before + 2);
    assert_eq!(commits(&s.origin), before + 2);
    assert_eq!(head(&s.local, "%an <%ae>"), "Bob <bob@example.com>");
    assert_eq!(head(&s.local, "%s"), "Revert \"add b\"");

    assert_eq!(message(revert_as_bob(&s, "deadbeef")), "unknown commit");
    assert_eq!(
        message(revert_as_bob(&s, "zzz")),
        "commit must be a hex commit id"
    );

    let s = basic();
    let before = commits(&s.local);
    let c1 = write_as_ada(&s, "r.md", "one\n", "add r");
    write_as_ada(&s, "r.md", "two\n", "edit r");
    assert_eq!(
        message(revert_as_bob(&s, &c1)),
        format!(
            "revert of {} conflicts with later changes; edit the file instead",
            &c1[..7]
        )
    );
    assert_eq!(file(&s, "r.md"), "two\n");
    assert_eq!(commits(&s.local), before + 2);
    assert_clean(&s);

    let s = basic();
    let before = commits(&s.local);
    write_as_ada(&s, "r.md", "one\n", "add r");
    let c2 = write_as_ada(&s, "r.md", "two\n", "edit r");
    revert_as_bob(&s, &c2).unwrap();
    let again = revert_as_bob(&s, &c2).unwrap();
    assert_eq!(again.reverted, c2);
    assert_eq!(again.commit, None);
    assert_eq!(file(&s, "r.md"), "one\n");
    assert_eq!(commits(&s.local), before + 3);
    assert_clean(&s);
}

// MCP-NEWTICKET-001/002, GIT-TICKETNUM-001
#[test]
fn new_ticket_matches_v1_fixtures() {
    let s = basic();
    let before = commits(&s.local);
    let made = ticket(&s, "First ticket").unwrap();
    assert_eq!(
        json(&made),
        format!(
            r#"{{"key":"HIVE-001","path":"tickets/HIVE-001.md","version":"680d8215c4cf8c2b83bdd0f20298e1cd6214c945430ad424f0b4348d3acea51d","commit":"{}"}}"#,
            git(&s.local, &["rev-parse", "HEAD"])
        )
    );
    assert_eq!(
        file(&s, "tickets/HIVE-001.md"),
        "---\ntitle: \"First ticket\"\nstatus: todo\nassignee: \"\"\nlinks: []\n---\n\n# HIVE-001: First ticket\n"
    );
    assert_eq!(commits(&s.local), before + 1);
    assert_eq!(commits(&s.origin), before + 1);
    assert_eq!(head(&s.local, "%an <%ae>"), "Ada <ada@example.com>");
    assert_eq!(head(&s.local, "%s"), "HIVE-001: new ticket");

    let s = basic();
    let before = commits(&s.local);
    assert_eq!(
        message(ticket(&s, "a\nb")),
        "title must be one non-empty line of at most 200 characters"
    );
    assert_eq!(commits(&s.local), before);

    ticket(&s, "one").unwrap();
    let mut drop_it = delete_request("tickets/HIVE-001.md");
    drop_it.message = "drop".into();
    delete(&s.repo, &s.project, None, drop_it).unwrap();
    let two = ticket(&s, "two").unwrap();
    assert_eq!(two.key, "HIVE-002");
    assert_eq!(two.path, "tickets/HIVE-002.md");
    assert_eq!(
        two.version,
        "d8d710301c4f8b4f03f2d83ea03b145fe796a2322eb5e9cb5f32ce17028233ea"
    );
    assert!(!s.local.join("tickets/HIVE-001.md").exists());
    assert_eq!(
        file(&s, "tickets/HIVE-002.md"),
        "---\ntitle: \"two\"\nstatus: todo\nassignee: \"\"\nlinks: []\n---\n\n# HIVE-002: two\n"
    );
    assert_eq!(commits(&s.local), before + 3);
}

#[test]
fn revert_of_a_merge_commit_reports_conflict_and_stays_clean() {
    let s = basic();
    git(&s.local, &["checkout", "-q", "-b", "side"]);
    commit_file(&s.local, "side.md", "s", "side");
    git(&s.local, &["checkout", "-q", "main"]);
    git(&s.local, &["merge", "-q", "--no-ff", "-m", "merge", "side"]);
    git(&s.local, &["push", "-q", "origin", "main"]);
    let merge = git(&s.local, &["rev-parse", "HEAD"]);
    assert_eq!(
        message(revert_as_bob(&s, &merge)),
        format!(
            "revert of {} conflicts with later changes; edit the file instead",
            &merge[..7]
        )
    );
    assert_eq!(git(&s.local, &["rev-parse", "HEAD"]), merge);
    assert_clean(&s);
}

#[test]
fn revert_subject_with_quotes_is_kept_verbatim() {
    let s = basic();
    let c1 = write_as_ada(&s, "q.md", "q\n", "add \"q\" $1");
    revert_as_bob(&s, &c1).unwrap();
    assert_eq!(head(&s.local, "%s"), "Revert \"add \"q\" $1\"");
}

#[test]
fn failed_commit_after_a_staged_revert_stays_clean() {
    let s = basic();
    let c1 = write_as_ada(&s, "h.md", "h\n", "add h");
    let hook = s.local.join(".git/hooks/pre-commit");
    std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
    std::fs::write(&hook, "#!/bin/sh\nexit 1\n").unwrap();
    std::fs::set_permissions(&hook, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    assert_eq!(message(revert_as_bob(&s, &c1)), "internal error");
    assert_eq!(git(&s.local, &["rev-parse", "HEAD"]), c1);
    assert_eq!(file(&s, "h.md"), "h\n");
    assert_clean(&s);
}

#[test]
fn title_limit_counts_utf16_units() {
    let s = basic();
    ticket(&s, &"😀".repeat(100)).unwrap();
    assert_eq!(
        message(ticket(&s, &"😀".repeat(101))),
        "title must be one non-empty line of at most 200 characters"
    );
}

#[test]
fn title_trim_is_js_trim() {
    let s = basic();
    ticket(&s, "\u{feff}x").unwrap();
    assert!(file(&s, "tickets/HIVE-001.md").ends_with("# HIVE-001: x\n"));
}

#[test]
fn title_with_quote_and_backslash_is_json_quoted() {
    let s = basic();
    ticket(&s, r#"a "b" \c"#).unwrap();
    assert!(file(&s, "tickets/HIVE-001.md").contains("title: \"a \\\"b\\\" \\\\c\"\n"));
}

#[test]
fn lowercase_ticket_key_is_refused() {
    let s = basic();
    let request = ticket_request("hive", "t", author());
    assert_eq!(
        message(new_ticket(&s.repo, &s.project, None, request)),
        "ticket key must be uppercase letters/digits"
    );
}

fn add_workflow(s: &Shared, name: &str, text: &str) {
    std::fs::create_dir_all(s.local.join("workflow")).unwrap();
    std::fs::write(s.local.join(format!("workflow/{name}.md")), text).unwrap();
}

fn args(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    let owned = |&(k, v): &(&str, &str)| (k.to_owned(), v.to_owned());
    pairs.iter().map(owned).collect()
}

// MCP-WORKFLOW-001/002, WF-ARGS-001, WF-INVALID-001, WF-PATTERN-001, WF-RENDER-001, MCP-PROMPT-001
#[test]
fn workflows_match_v1_fixtures() {
    let s = basic();
    add_workflow(
        &s,
        "hello",
        "---\ndescription: Say hello\n---\nHello from Hive.\n",
    );
    add_workflow(
        &s,
        "start-ticket",
        "---\ndescription: Start work on a ticket\narguments:\n  - name: key\n    description: Ticket key\n    required: true\n---\nRead tickets/{{key}}.md first.\n",
    );
    let key = args(&[("key", "HIVE-9")]);
    assert_eq!(
        workflow(&s.repo, "start-ticket", &key).unwrap(),
        "Read tickets/HIVE-9.md first.\n"
    );
    assert_eq!(
        message(workflow(&s.repo, "nope", &args(&[]))),
        "unknown workflow; available: hello, start-ticket"
    );
    assert_eq!(
        message(workflow(&s.repo, "start-ticket", &args(&[]))),
        "missing required argument: key"
    );
    let loaded = load_workflows(&s.repo).unwrap();
    let prompt = loaded.valid.iter().find(|w| w.name == "start-ticket");
    assert_eq!(
        render(prompt.unwrap(), &key).unwrap(),
        "Read tickets/HIVE-9.md first.\n"
    );

    add_workflow(&s, "bad", "no front matter\n");
    assert_eq!(
        message(workflow(&s.repo, "bad", &args(&[]))),
        "workflow bad is invalid: missing frontmatter (--- ... ---)"
    );

    add_workflow(
        &s,
        "pat",
        "---\ndescription: Pattern\narguments:\n  - name: key\n    required: true\n    pattern: '^HIVE-\\d+$'\n---\nBody {{key}}\n",
    );
    assert_eq!(
        message(workflow(&s.repo, "pat", &args(&[("key", "bad")]))),
        r"argument key does not match ^HIVE-\d+$"
    );

    add_workflow(
        &s,
        "render",
        "---\ndescription: Render\narguments:\n  - name: a\n---\nA={{a}} B={{b}} C={{ a }}\n",
    );
    assert_eq!(
        workflow(&s.repo, "render", &args(&[("a", "x")])).unwrap(),
        "A=x B={{b}} C=x\n"
    );
}

#[test]
fn no_workflow_folder_is_no_workflows() {
    let s = basic();
    assert_eq!(
        message(workflow(&s.repo, "x", &args(&[]))),
        "unknown workflow; available: none"
    );
}

// As in v1, a symlinked entry is not a file: it is not listed, read or reported.
#[test]
fn workflow_symlinked_outside_is_skipped_not_followed() {
    let s = basic();
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(
        outside.path().join("o.md"),
        "---\ndescription: d\n---\nsecret\n",
    )
    .unwrap();
    std::fs::create_dir(s.local.join("workflow")).unwrap();
    symlink(outside.path().join("o.md"), s.local.join("workflow/out.md")).unwrap();
    let loaded = load_workflows(&s.repo).unwrap();
    assert!(loaded.valid.is_empty() && loaded.invalid.is_empty());
    assert_eq!(
        message(workflow(&s.repo, "out", &args(&[]))),
        "unknown workflow; available: none"
    );
}

#[test]
fn two_clones_create_tickets_with_distinct_keys() {
    let s = basic();
    git(s.tmp.path(), &["clone", "-q", "origin.git", "b"]);
    let other = ContextRepo::new(Git {
        program: real_git().into(),
        root: s.tmp.path().join("b"),
    })
    .unwrap();
    let barrier = std::sync::Barrier::new(2);
    let create = |repo: &ContextRepo| {
        barrier.wait();
        let request = ticket_request("HIVE", "t", developer("Ada"));
        new_ticket(repo, &s.project, None, request).unwrap().key
    };
    let mut keys = std::thread::scope(|scope| {
        let first = scope.spawn(|| create(&s.repo));
        let second = scope.spawn(|| create(&other));
        [first.join().unwrap(), second.join().unwrap()]
    });
    keys.sort();
    assert_eq!(keys, ["HIVE-001", "HIVE-002"]);
    assert_eq!(
        git(&s.origin, &["ls-tree", "--name-only", "main", "tickets/"]),
        "tickets/HIVE-001.md\ntickets/HIVE-002.md"
    );
}

const RUN_ONLY: &str =
    "runs/, ops/ and a ticket's active_run change only through `hive run` commands";
const HELD: &str = "---\nid: T-1\nactive_run: t-1-r1\n---\nnotes\n";

/// A schema-2 project whose origin holds a run record, an op and the ticket that names the run.
/// Returns the commit that added them.
fn with_run_records() -> (Shared, tempfile::TempDir, Project, TrustReceipt, String) {
    let s = basic();
    for (path, text) in [
        ("runs/t-1-r1/run.md", "run\n"),
        ("ops/a.json", "{}\n"),
        ("tickets/T-1.md", HELD),
    ] {
        std::fs::create_dir_all(s.local.join(path).parent().unwrap()).unwrap();
        std::fs::write(s.local.join(path), text).unwrap();
    }
    git(&s.local, &["add", "-A"]);
    git(&s.local, &["commit", "-q", "-m", "run records"]);
    git(&s.local, &["push", "-q", "origin", "main"]);
    let (dir, project) = app(Some(MANIFEST));
    let receipt = TrustReceipt {
        project_id: ID.into(),
        bundle_hash: crate::context::bundle_digest(
            &crate::context::bundle_snapshot(&s.repo).unwrap(),
        ),
    };
    let commit = head(&s.local, "%H");
    (s, dir, project, receipt, commit)
}

#[test]
fn schema2_generic_writes_cannot_touch_run_records() {
    let (s, _app, project, receipt, seeded) = with_run_records();
    let receipt = Some(&receipt);
    let origin = s.tmp.path().join("origin.git");
    let tip = head(&origin, "%H");
    let put = |path: &str, content: &str| {
        let base = std::fs::read(s.local.join(path))
            .ok()
            .map(|old| super::sha256(&old));
        let mut request = write_request(path, base.as_deref());
        request.content = content.into();
        write(&s.repo, &project, receipt, request).map(drop)
    };
    let drop_file = |path| delete(&s.repo, &project, receipt, delete_request(path)).map(drop);
    let request = revert_request(&seeded, author());
    for (case, result) in [
        ("run", put("runs/t-1-r1/run.md", "forged\n")),
        ("new run", put("runs/t-1-r2/run.md", "forged\n")),
        ("new op", put("ops/b.json", "{}\n")),
        ("any case", put("RUNS/x.md", "forged\n")),
        ("release", put("tickets/T-1.md", "---\nid: T-1\n---\n")),
        ("take", put("tickets/T-1.md", &HELD.replace("r1", "r2"))),
        ("new held ticket", put("tickets/T-2.md", HELD)),
        ("delete run", drop_file("runs/t-1-r1/run.md")),
        ("delete op", drop_file("ops/a.json")),
        ("delete held ticket", drop_file("tickets/T-1.md")),
        (
            "revert",
            revert(&s.repo, &project, receipt, request).map(drop),
        ),
    ] {
        assert_eq!(message(result), RUN_ONLY, "{case}");
        assert_eq!(head(&origin, "%H"), tip, "{case}");
        assert_clean(&s);
    }
}

#[test]
fn ticket_notes_edit_keeps_receipt_valid() {
    let (s, _app, project, receipt, seeded) = with_run_records();
    let mut request = write_request("tickets/T-1.md", Some(&super::sha256(HELD.as_bytes())));
    request.content = HELD.replace("notes", "more notes");
    let written = write(&s.repo, &project, Some(&receipt), request).unwrap();
    assert_ne!(written.commit, Some(seeded));
    super::authorize(&s.repo, &project, Some(&receipt)).unwrap();
}
