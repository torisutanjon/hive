use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use super::{ContextRepo, Git, resolve_for_write};
use crate::domain::{self, Author, DeleteRequest, DomainError, WriteRequest};
use crate::security::{TrustContext, TrustError, TrustReceipt};

fn real_git() -> PathBuf {
    std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|dir| dir.join("git"))
        .find(|git| git.is_file())
        .unwrap()
}

/// A git that logs `$GIT_LITERAL_PATHSPECS`, `$#` and each argument, NUL-separated.
fn instrumented_git(dir: &Path, log: &Path) -> PathBuf {
    let script = dir.join("git");
    let text = format!(
        "#!/bin/sh\nprintf '%s\\0' \"${{GIT_LITERAL_PATHSPECS-}}\" \"$#\" \"$@\" >> '{}'\nexec '{}' \"$@\"\n",
        log.display(),
        real_git().display(),
    );
    std::fs::write(&script, text).unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    script
}

/// One `(GIT_LITERAL_PATHSPECS, argv)` per logged call.
fn calls(log: &Path) -> Vec<(String, Vec<Vec<u8>>)> {
    let bytes = std::fs::read(log).unwrap();
    let mut fields = bytes.strip_suffix(b"\0").unwrap().split(|b| *b == 0);
    let mut calls = Vec::new();
    while let Some(literal) = fields.next() {
        let count: usize = std::str::from_utf8(fields.next().unwrap())
            .unwrap()
            .parse()
            .unwrap();
        let argv = fields.by_ref().take(count).map(<[u8]>::to_vec).collect();
        calls.push((String::from_utf8(literal.to_vec()).unwrap(), argv));
    }
    calls
}

#[test]
fn git_gets_one_argv_entry_per_argument_and_literal_pathspecs() {
    let tools = tempfile::tempdir().unwrap();
    let repo = tempfile::tempdir().unwrap();
    let log = tools.path().join("log");
    let git = Git {
        program: instrumented_git(tools.path(), &log).into(),
        root: repo.path().to_path_buf(),
    };
    let path = "a dir/:(glob)**";
    std::fs::create_dir(repo.path().join("a dir")).unwrap();
    std::fs::write(repo.path().join(path), "x").unwrap();
    std::fs::write(repo.path().join("other"), "y").unwrap();

    let invocations: [&[&str]; 3] = [
        &["init", "-q"],
        &["add", "--", path],
        &["diff", "--cached", "--name-only", "-z"],
    ];
    let mut staged = Vec::new();
    for args in invocations {
        let args: Vec<&OsStr> = args.iter().map(OsStr::new).collect();
        let output = git.run(&args).unwrap();
        assert!(output.status.success(), "{args:?}");
        staged = output.stdout;
    }
    assert_eq!(staged, [path.as_bytes(), b"\0"].concat());

    let prefix = [
        "-c",
        "user.name=Hive",
        "-c",
        "user.email=hive@localhost",
        "-c",
        "commit.gpgsign=false",
    ];
    let logged = calls(&log);
    assert_eq!(logged.len(), invocations.len());
    for ((literal, argv), args) in logged.iter().zip(invocations) {
        assert_eq!(literal, "1");
        let expected: Vec<&[u8]> = prefix
            .iter()
            .chain(args)
            .map(|a| OsStr::new(a).as_bytes())
            .collect();
        assert_eq!(argv, &expected);
    }
}

fn context_repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join(".git")).unwrap();
    std::fs::write(dir.path().join(".git/config"), "x").unwrap();
    dir
}

fn guard_error(root: &Path, rel: &str) -> String {
    resolve_for_write(root, Path::new(rel))
        .unwrap_err()
        .to_string()
}

const OUTSIDE: &str = "path outside the context repo";
const INSIDE_GIT: &str = "path inside .git is not allowed";

#[test]
fn guards_refuse_fixture_paths_with_v1_texts() {
    let repo = context_repo();
    symlink(".git", repo.path().join("gl")).unwrap();
    for (rel, expected) in [
        ("../x", OUTSIDE),           // GIT-PATHOUTSIDE-001
        (".git/config", INSIDE_GIT), // GIT-PATHGIT-001
        (".GIT/config", INSIDE_GIT), // GIT-PATHCASE-001
        ("gl/config", INSIDE_GIT),   // GIT-SYMLINK-001
        ("gl/new/file", INSIDE_GIT),
        ("/etc/passwd", OUTSIDE),
        ("a\0b", OUTSIDE),
        (".", "path must name a file"),
        ("a/..", "path must name a file"),
    ] {
        assert_eq!(guard_error(repo.path(), rel), expected, "{rel:?}");
    }
}

#[test]
fn guards_refuse_symlinks_that_leave_the_root_or_dangle() {
    let outer = tempfile::tempdir().unwrap();
    let repo = context_repo();
    let root = repo.path();
    symlink(outer.path(), root.join("out")).unwrap();
    // writing follows a dangling link, so v1's "resolve the parent" check is not enough
    symlink(outer.path().join("new"), root.join("dangle")).unwrap();
    symlink(".git/new", root.join("dangle-git")).unwrap();
    for rel in ["out/x", "dangle", "dangle/x", "dangle-git"] {
        assert_eq!(guard_error(root, rel), OUTSIDE, "{rel}");
    }
}

#[test]
fn guards_resolve_new_paths_like_v1() {
    let repo = context_repo();
    let root = repo.path().canonicalize().unwrap();
    std::fs::create_dir(root.join("notes")).unwrap();
    symlink("notes", root.join("alias")).unwrap();
    for (rel, expected) in [
        ("notes/new/a.md", "notes/new/a.md"),
        ("alias/a.md", "notes/a.md"),
        ("a/", "a"),
    ] {
        let (abs, got) = resolve_for_write(&root, Path::new(rel)).unwrap();
        assert_eq!(got, Path::new(expected), "{rel}");
        assert_eq!(abs, root.join(expected), "{rel}");
    }
}

// Review Focus: v1 treats CR as an ordinary character, so `.git\r` is not `.git`.
// Non-UTF8 bytes are kept as they are (v1 would corrupt them to U+FFFD).
#[test]
fn guards_pass_cr_and_non_utf8_through() {
    let repo = context_repo();
    let root = repo.path().canonicalize().unwrap();
    for rel in [&b"a\r.md"[..], b".git\r/x", b"b\xff/x.md"] {
        let rel = Path::new(OsStr::from_bytes(rel));
        assert_eq!(resolve_for_write(&root, rel).unwrap().1, rel);
    }
}

#[test]
fn guard_io_errors_carry_no_paths() {
    let repo = context_repo();
    std::fs::write(repo.path().join("f"), "x").unwrap();
    symlink("loop", repo.path().join("loop")).unwrap();
    for rel in ["f/x", "loop"] {
        assert_eq!(guard_error(repo.path(), rel), "cannot access path", "{rel}");
    }
}

/// `path -> sha256` of every file outside `.git`.
fn snapshot(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut files = BTreeMap::new();
    let mut dirs = vec![root.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.file_name() == Some(OsStr::new(".git")) {
                continue;
            }
            if path.is_dir() {
                files.insert(path.clone(), Vec::new());
                dirs.push(path);
            } else {
                let hash = Sha256::digest(std::fs::read(&path).unwrap()).to_vec();
                files.insert(path, hash);
            }
        }
    }
    files
}

fn author() -> Author {
    Author {
        name: "A".into(),
        email: "a@example.com".into(),
    }
}

fn write_request(path: &str, base: Option<&str>) -> WriteRequest {
    WriteRequest {
        path: path.into(),
        content: "new".into(),
        message: "m".into(),
        base: base.map(Into::into),
        author: author(),
    }
}

fn delete_request(path: &str) -> DeleteRequest {
    DeleteRequest {
        path: path.into(),
        message: "m".into(),
        author: author(),
    }
}

/// A context repo behind an instrumented git. Returns the tools dir, repo dir, log and repo.
fn gated_repo() -> (tempfile::TempDir, tempfile::TempDir, PathBuf, ContextRepo) {
    let tools = tempfile::tempdir().unwrap();
    let dir = context_repo();
    std::fs::write(dir.path().join("a.md"), "old").unwrap();
    let log = tools.path().join("log");
    std::fs::write(&log, "").unwrap();
    let repo = ContextRepo::new(Git {
        program: instrumented_git(tools.path(), &log).into(),
        root: dir.path().to_path_buf(),
    })
    .unwrap();
    (tools, dir, log, repo)
}

fn hex(c: char) -> String {
    c.to_string().repeat(64)
}

fn receipt(project_id: &str, bundle_hash: &str) -> TrustReceipt {
    TrustReceipt {
        project_id: project_id.into(),
        bundle_hash: bundle_hash.into(),
    }
}

fn expected() -> TrustContext {
    TrustContext {
        project_id: "p1".into(),
        bundle_hash: hex('a'),
    }
}

// sha256 of "old"
const OLD: &str = "cba06b5736faf67e54b07b561eae94395e774c517a7d910a54369e1263ccfbd4";

#[test]
fn valid_receipt_permits_write_and_delete() {
    let (_tools, dir, _log, repo) = gated_repo();
    let expected = expected();
    let receipt = receipt("p1", &hex('a'));
    let trust = Some((&expected, Some(&receipt)));

    let written = domain::write(&repo, trust, write_request("notes/b.md", None)).unwrap();
    assert_eq!(written.path, "notes/b.md");
    assert_eq!(
        written.version.unwrap(),
        "11507a0e2f5e69d5dfa40a62a1bd7b6ee57e6bcd85c67c9b8431b36fff21c437"
    );
    assert_eq!(
        std::fs::read(dir.path().join("notes/b.md")).unwrap(),
        b"new"
    );

    let deleted = domain::delete(&repo, trust, delete_request("a.md")).unwrap();
    assert_eq!(deleted.version, None);
    assert!(!dir.path().join("a.md").exists());
}

#[test]
fn refused_receipts_run_no_git_and_change_nothing() {
    let (_tools, dir, log, repo) = gated_repo();
    let expected = expected();
    let before = snapshot(dir.path());
    for (receipt, error) in [
        (None, TrustError::Missing),
        (Some(receipt("p1", "xyz")), TrustError::Invalid),
        (Some(receipt("p1", &hex('A'))), TrustError::Invalid),
        (Some(receipt("p1", &hex('g'))), TrustError::Invalid),
        (Some(receipt("p1", &hex('b'))), TrustError::Invalid),
        (Some(receipt("p2", &hex('a'))), TrustError::WrongProject),
        (Some(receipt("p2", &hex('b'))), TrustError::WrongProject),
        (Some(receipt("p2", "xyz")), TrustError::Invalid),
    ] {
        let trust = Some((&expected, receipt.as_ref()));
        for result in [
            domain::write(&repo, trust, write_request("notes/b.md", None)),
            domain::write(&repo, trust, write_request("a.md", Some(OLD))),
            domain::delete(&repo, trust, delete_request("a.md")),
        ] {
            let Err(DomainError::Trust(got)) = result else {
                panic!("expected {error:?}, got {result:?}");
            };
            assert_eq!(got, error);
        }
        assert_eq!(std::fs::read(&log).unwrap(), b"");
        assert_eq!(snapshot(dir.path()), before);
    }
}

#[test]
fn trust_errors_have_distinct_texts_without_paths() {
    let texts = [
        TrustError::Missing,
        TrustError::Invalid,
        TrustError::WrongProject,
    ]
    .map(|e| e.to_string());
    assert!(texts.iter().all(|t| !t.contains('/')), "{texts:?}");
    assert_eq!(BTreeSet::from(texts).len(), 3);
}

#[test]
fn ungated_write_and_delete_keep_v1_guard_and_base_errors() {
    let (_tools, dir, _log, repo) = gated_repo();
    std::fs::create_dir(dir.path().join("d")).unwrap();
    let before = snapshot(dir.path());
    let stale = format!("file changed since base; current version {OLD}");
    let zero = hex('0');
    for (result, text) in [
        (
            domain::write(&repo, None, write_request("a.md", None)),
            "file exists; pass base (its current version) to overwrite",
        ),
        (
            domain::write(&repo, None, write_request("x.md", Some(&zero))),
            "not found",
        ),
        (
            domain::write(&repo, None, write_request("a.md", Some(&zero))),
            stale.as_str(),
        ),
        (
            domain::write(&repo, None, write_request("d", None)),
            "not a file",
        ),
        (
            domain::write(&repo, None, write_request(".git/config", None)),
            INSIDE_GIT,
        ),
        (
            domain::delete(&repo, None, delete_request("x.md")),
            "not found",
        ),
        (domain::delete(&repo, None, delete_request("../x")), OUTSIDE),
    ] {
        assert_eq!(result.unwrap_err().to_string(), text);
    }
    assert_eq!(snapshot(dir.path()), before);
}
