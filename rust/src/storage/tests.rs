use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use super::{ContextRepo, Git, StorageError, resolve_for_write};
use crate::domain::{self, Author, DeleteRequest, Project, ReadRequest, WriteRequest};

pub(crate) fn real_git() -> PathBuf {
    std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|dir| dir.join("git"))
        .find(|git| git.is_file())
        .unwrap()
}

/// A git that logs `$GIT_LITERAL_PATHSPECS`, `$#` and each argument, NUL-separated.
/// `on_push` is shell run before every push, `$7` being the first argument after the `-c` prefix.
pub(crate) fn instrumented_git(dir: &Path, log: &Path, on_push: &str) -> PathBuf {
    let script = dir.join("git");
    let text = format!(
        "#!/bin/sh\nprintf '%s\\0' \"${{GIT_LITERAL_PATHSPECS-}}\" \"$#\" \"$@\" >> '{}'\nif [ \"${{7-}}\" = push ]; then ( :\n{on_push}\n) >/dev/null 2>&1 || exit 99; fi\nexec '{}' \"$@\"\n",
        log.display(),
        real_git().display(),
    );
    write_script(&script, &text);
    script
}

pub(crate) fn write_script(script: &Path, text: &str) {
    // A child writes it: a write fd held here leaks into other tests' forks (ETXTBSY).
    let mut writer = std::process::Command::new("sh")
        .args(["-c", "cat > \"$0\" && chmod 755 \"$0\""])
        .arg(script)
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    std::io::Write::write_all(&mut writer.stdin.take().unwrap(), text.as_bytes()).unwrap();
    assert!(writer.wait().unwrap().success());
}

/// One `(GIT_LITERAL_PATHSPECS, argv)` per logged call.
pub(crate) fn calls(log: &Path) -> Vec<(String, Vec<Vec<u8>>)> {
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
        program: instrumented_git(tools.path(), &log, "").into(),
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

pub(crate) const OUTSIDE: &str = "path outside the context repo";
pub(crate) const INSIDE_GIT: &str = "path inside .git is not allowed";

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
pub(crate) fn snapshot(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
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

pub(crate) fn author() -> Author {
    Author {
        name: "A".into(),
        email: "a@example.com".into(),
    }
}

pub(crate) fn write_request(path: &str, base: Option<&str>) -> WriteRequest {
    WriteRequest {
        path: path.into(),
        content: "new".into(),
        message: "m".into(),
        base: base.map(Into::into),
        author: author(),
    }
}

pub(crate) fn delete_request(path: &str) -> DeleteRequest {
    DeleteRequest {
        path: path.into(),
        message: "m".into(),
        author: author(),
    }
}

/// A context repo behind an instrumented git. Returns the tools dir, repo dir, log and repo.
pub(crate) fn gated_repo() -> (tempfile::TempDir, tempfile::TempDir, PathBuf, ContextRepo) {
    let tools = tempfile::tempdir().unwrap();
    let dir = tempfile::tempdir().unwrap();
    git(dir.path(), &["init", "-q", "-b", "main"]);
    commit_file(dir.path(), "a.md", "old", "init");
    let log = tools.path().join("log");
    std::fs::write(&log, "").unwrap();
    let repo = ContextRepo::new(Git {
        program: instrumented_git(tools.path(), &log, "").into(),
        root: dir.path().to_path_buf(),
    })
    .unwrap();
    (tools, dir, log, repo)
}

fn hex(c: char) -> String {
    c.to_string().repeat(64)
}

pub(crate) fn ungated() -> (tempfile::TempDir, Project) {
    let dir = tempfile::tempdir().unwrap();
    git(dir.path(), &["init", "-q"]);
    let project = Project::locate(dir.path()).unwrap();
    (dir, project)
}

// sha256 of "old"
const OLD: &str = "cba06b5736faf67e54b07b561eae94395e774c517a7d910a54369e1263ccfbd4";

#[test]
fn ungated_write_and_delete_keep_v1_guard_and_base_errors() {
    let (_tools, dir, _log, repo) = gated_repo();
    let (_app, project) = ungated();
    std::fs::create_dir(dir.path().join("d")).unwrap();
    let before = snapshot(dir.path());
    let stale = format!("file changed since base; current version {OLD}");
    let zero = hex('0');
    for (result, text) in [
        (
            domain::write(&repo, &project, None, write_request("a.md", None)),
            "file exists; pass base (its current version) to overwrite",
        ),
        (
            domain::write(&repo, &project, None, write_request("x.md", Some(&zero))),
            "not found",
        ),
        (
            domain::write(&repo, &project, None, write_request("a.md", Some(&zero))),
            stale.as_str(),
        ),
        (
            domain::write(&repo, &project, None, write_request("d", None)),
            "not a file",
        ),
        (
            domain::write(&repo, &project, None, write_request(".git/config", None)),
            INSIDE_GIT,
        ),
        (
            domain::delete(&repo, &project, None, delete_request("x.md")),
            "not found",
        ),
        (
            domain::delete(&repo, &project, None, delete_request("../x")),
            OUTSIDE,
        ),
    ] {
        assert_eq!(result.unwrap_err().to_string(), text);
    }
    assert_eq!(snapshot(dir.path()), before);
}

/// Real git for test setup, bypassing the instrumented one. Returns trimmed stdout.
pub(crate) fn git(dir: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new(real_git())
        .args(["-c", "user.name=Bob", "-c", "user.email=bob@example.com"])
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(output.status.success(), "{args:?}: {output:?}");
    String::from_utf8(output.stdout).unwrap().trim().into()
}

pub(crate) fn commit_file(dir: &Path, path: &str, content: &str, message: &str) {
    std::fs::create_dir_all(dir.join(path).parent().unwrap()).unwrap();
    std::fs::write(dir.join(path), content).unwrap();
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-qm", message]);
}

pub(crate) const HELLO: &str = "Hello World\n";
pub(crate) const HELLO_SHA: &str =
    "d2a84f4b8b650937ec8f73cd8be2c74add5a911ba64df27458ed8229da804a26";
const UNREACHABLE: &str = "can't reach origin; nothing written";

/// The "basic" fixture: a bare origin and a clone of it, used as the context repo.
pub(crate) struct Shared {
    pub(crate) tmp: tempfile::TempDir,
    pub(crate) origin: PathBuf,
    pub(crate) local: PathBuf,
    pub(crate) repo: ContextRepo,
    #[allow(dead_code)] // held so the app repo outlives `project`
    pub(crate) app: tempfile::TempDir,
    pub(crate) project: Project,
}

pub(crate) fn shared() -> Shared {
    let tmp = tempfile::tempdir().unwrap();
    let origin = tmp.path().join("origin.git");
    let local = tmp.path().join("local");
    git(
        tmp.path(),
        &["init", "-q", "--bare", "-b", "main", "origin.git"],
    );
    git(tmp.path(), &["clone", "-q", "origin.git", "local"]);
    git(&local, &["symbolic-ref", "HEAD", "refs/heads/main"]);
    std::fs::create_dir(local.join("notes")).unwrap();
    std::fs::write(local.join("notes/a.md"), HELLO).unwrap();
    std::fs::write(local.join("project.md"), "---\nticket_key: \"HIVE\"\n---\n").unwrap();
    git(&local, &["add", "-A"]);
    let seed = ["commit", "-qm", "seed", "--author", "Seed <seed@x>"];
    git(&local, &seed);
    git(&local, &["push", "-q", "origin", "main"]);
    let repo = ContextRepo::new(Git {
        program: real_git().into(),
        root: local.clone(),
    })
    .unwrap();
    let (app, project) = ungated();
    Shared {
        tmp,
        origin,
        local,
        repo,
        app,
        project,
    }
}

impl Shared {
    /// Another developer commits `path` and pushes it.
    pub(crate) fn remote_edit(&self, path: &str, content: &str) {
        git(self.tmp.path(), &["clone", "-q", "origin.git", "other"]);
        let other = self.tmp.path().join("other");
        commit_file(&other, path, content, "remote edit");
        git(&other, &["push", "-q", "origin", "main"]);
    }

    /// Everything a refused write must leave alone.
    pub(crate) fn state(&self) -> impl PartialEq + std::fmt::Debug + use<> {
        (
            snapshot(&self.local),
            git(&self.local, &["rev-parse", "HEAD"]),
            git(&self.local, &["for-each-ref", "refs/heads"]),
            git(&self.origin, &["for-each-ref"]),
        )
    }

    fn refuses(&self, request: WriteRequest, text: &str) {
        let before = self.state();
        let error = domain::write(&self.repo, &self.project, None, request).unwrap_err();
        assert_eq!(error.to_string(), text);
        assert_eq!(self.state(), before);
    }
}

#[test]
fn origin_reachable() {
    let (_tools, _dir, _log, alone) = gated_repo();
    assert!(alone.origin_reachable().unwrap());
    let s = shared();
    assert!(s.repo.origin_reachable().unwrap());
    git(&s.local, &["remote", "set-url", "origin", "../missing.git"]);
    assert!(!s.repo.origin_reachable().unwrap());
}

#[test]
fn commit_id_refuses_non_hex_without_git() {
    let tools = tempfile::tempdir().unwrap();
    let repo = tempfile::tempdir().unwrap();
    let log = tools.path().join("log");
    let repo = ContextRepo::new(Git {
        program: instrumented_git(tools.path(), &log, "").into(),
        root: repo.path().to_path_buf(),
    })
    .unwrap();
    let long = "a".repeat(41);
    for hex in ["--all", "HEAD", "abc123", "ABCDEF1", &long] {
        assert_eq!(repo.commit_id(hex).unwrap(), None, "{hex}");
    }
    assert!(!log.exists());
}

// GIT-SYNC-001
#[test]
fn write_pulls_then_commits_as_the_author_and_pushes() {
    let s = shared();
    s.remote_edit("remote.md", "remote\n");
    let written =
        domain::write(&s.repo, &s.project, None, write_request("notes/c.md", None)).unwrap();
    assert_eq!(
        std::fs::read(s.local.join("remote.md")).unwrap(),
        b"remote\n"
    );
    let head = git(&s.local, &["rev-parse", "HEAD"]);
    assert_eq!(written.commit.as_deref(), Some(head.as_str()));
    assert_eq!(git(&s.origin, &["rev-parse", "main"]), head);
    assert_eq!(
        git(&s.origin, &["log", "-2", "--format=%s|%an|%ae|%cn", "main"]),
        "m|A|a@example.com|Hive\nremote edit|Bob|bob@example.com|Bob"
    );
}

// GIT-NOOP-001
#[test]
fn identical_overwrite_makes_no_commit() {
    let s = shared();
    let before = s.state();
    let mut request = write_request("notes/a.md", Some(HELLO_SHA));
    request.content = HELLO.into();
    let written = domain::write(&s.repo, &s.project, None, request).unwrap();
    assert_eq!(written.commit, None);
    assert_eq!(written.version.as_deref(), Some(HELLO_SHA));
    assert_eq!(s.state(), before);
}

// GIT-STALE-001, GIT-BASE-001, GIT-MESSAGE-001
#[test]
fn stale_base_missing_base_and_blank_message_are_refused() {
    let s = shared();
    s.refuses(
        write_request("notes/a.md", Some("stale")),
        &format!("file changed since base; current version {HELLO_SHA}"),
    );
    s.refuses(write_request("nope.md", Some("x")), "not found");
    let mut request = write_request("notes/b.md", None);
    request.message = "  ".into();
    s.refuses(request, "message must not be empty");
    let mut request = delete_request("notes/a.md");
    request.message = "\r\n".into();
    let error = domain::delete(&s.repo, &s.project, None, request).unwrap_err();
    assert_eq!(error.to_string(), "message must not be empty");
}

// GIT-ORIGINDOWN-001
#[test]
fn unreachable_origin_fails_the_write() {
    let s = shared();
    git(&s.local, &["remote", "set-url", "origin", "../missing.git"]);
    s.refuses(write_request("notes/b.md", None), UNREACHABLE);
}

// GIT-DIVERGED-001. v1 committed the local edit itself; Rust refuses dirty trees, so commit it here.
#[test]
fn conflicting_pull_is_aborted_and_reported_as_diverged() {
    let s = shared();
    s.remote_edit("notes/a.md", "remote change\n");
    commit_file(&s.local, "notes/a.md", "local change\n", "local edit");
    s.refuses(
        write_request("notes/b.md", None),
        "context repo diverged from origin; resolve it by hand in the context repo",
    );
    assert!(!s.local.join(".git/rebase-merge").exists());
}

#[test]
fn dirty_tree_is_refused() {
    let s = shared();
    std::fs::write(s.local.join("untracked.md"), "mine").unwrap();
    s.refuses(
        write_request("notes/b.md", None),
        "context repo has uncommitted changes; commit or remove them first",
    );
}

#[test]
fn rejected_push_resets_to_the_tip_and_reports_busy() {
    let s = shared();
    let hook = s.origin.join("hooks/pre-receive");
    // `ln` of an existing program: writing a script here could hit ETXTBSY.
    symlink("/bin/false", hook).unwrap();
    s.refuses(
        write_request("notes/b.md", None),
        "origin is busy; try again",
    );
}

#[test]
fn glob_like_names_touch_only_their_own_file() {
    let s = shared();
    for name in ["notes/*.md", ":(glob)**"] {
        domain::write(&s.repo, &s.project, None, write_request(name, None)).unwrap();
        let changed = ["show", "--format=", "--name-status", "HEAD"];
        assert_eq!(git(&s.local, &changed), format!("A\t{name}"));
        domain::delete(&s.repo, &s.project, None, delete_request(name)).unwrap();
        assert_eq!(git(&s.local, &changed), format!("D\t{name}"));
        assert!(!s.local.join(name).exists());
    }
    let a = std::fs::read(s.local.join("notes/a.md")).unwrap();
    assert_eq!(Sha256::digest(&a), Sha256::digest(HELLO));
    assert_eq!(
        git(&s.origin, &["rev-parse", "main"]),
        git(&s.local, &["rev-parse", "HEAD"])
    );
}

#[test]
fn read_returns_content_and_version_without_running_git() {
    let (_tools, dir, log, repo) = gated_repo();
    std::fs::create_dir(dir.path().join("d")).unwrap();
    std::fs::write(dir.path().join(".hive"), "not: [valid").unwrap();
    let read = |path: &str| domain::read(&repo, ReadRequest { path: path.into() });
    let result = read("a.md").unwrap();
    assert_eq!(
        (result.content.as_str(), result.version.as_str()),
        ("old", OLD)
    );
    for (path, text) in [
        ("x.md", "not found"),
        ("d", "not a file"),
        (".git/config", INSIDE_GIT),
        ("../x", OUTSIDE),
    ] {
        assert_eq!(read(path).unwrap_err().to_string(), text, "{path}");
    }
    assert_eq!(std::fs::read(log).unwrap(), b"");
}

// Review Focus
#[test]
fn author_that_would_forge_the_identity_line_is_refused() {
    let s = shared();
    for bad in ["Eve <eve@x>", "a>b", "a\nb", "a\rb", "a\0b", " "] {
        for (name, email) in [(bad, "a@example.com"), ("A", bad)] {
            let mut request = write_request("notes/b.md", None);
            request.author = Author {
                name: name.into(),
                email: email.into(),
            };
            s.refuses(
                request,
                "author name and email must be non-empty, without <, > or line breaks",
            );
        }
    }
}

// Review Focus
#[test]
fn message_may_hold_cr_but_not_nul() {
    let s = shared();
    let mut request = write_request("notes/b.md", None);
    request.message = "a\0b".into();
    s.refuses(request, "message must not contain a NUL byte");
    let mut request = write_request("notes/b.md", None);
    request.message = "subject\r\n".into();
    domain::write(&s.repo, &s.project, None, request).unwrap();
    assert_eq!(git(&s.local, &["log", "-1", "--format=%s"]), "subject");
}

// Review Focus
#[test]
fn detached_head_is_refused() {
    let s = shared();
    git(&s.local, &["checkout", "-q", "--detach"]);
    s.refuses(
        write_request("notes/b.md", None),
        "context repo is not on a branch; check one out first",
    );
}

// Review Focus: v1 reports a branch that origin has never seen as unreachable.
#[test]
fn never_pushed_branch_is_refused_like_v1() {
    let s = shared();
    git(&s.local, &["checkout", "-q", "-b", "new"]);
    s.refuses(write_request("notes/b.md", None), UNREACHABLE);
}

// Review Focus: a clean tree mid-rebase, which `rebase --abort` would throw away.
#[test]
fn interrupted_rebase_is_left_alone() {
    let s = shared();
    commit_file(&s.local, "notes/b.md", "B\n", "local");
    let stopped = std::process::Command::new(real_git())
        .args(["-c", "user.name=Bob", "-c", "user.email=bob@example.com"])
        .args([
            "rebase",
            "-q",
            "--force-rebase",
            "--exec",
            "false",
            "HEAD~1",
        ])
        .current_dir(&s.local)
        .output()
        .unwrap();
    assert!(!stopped.status.success());
    let rebase = s.local.join(".git/rebase-merge");
    assert!(rebase.exists());
    for origin in [true, false] {
        if !origin {
            git(&s.local, &["remote", "remove", "origin"]);
        }
        s.refuses(
            write_request("notes/c.md", None),
            "context repo has an unfinished rebase; finish or abort it first",
        );
        assert!(rebase.exists());
    }
}

#[test]
fn repo_without_origin_commits_locally_even_when_unborn() {
    let (_app, project) = ungated();
    let dir = tempfile::tempdir().unwrap();
    git(dir.path(), &["init", "-q"]);
    let repo = ContextRepo::new(Git {
        program: real_git().into(),
        root: dir.path().to_path_buf(),
    })
    .unwrap();
    let written = domain::write(&repo, &project, None, write_request("a.md", None)).unwrap();
    assert_eq!(
        written.commit.unwrap(),
        git(dir.path(), &["rev-parse", "HEAD"])
    );
}

#[test]
fn refresh_pulls_the_new_origin_commit_into_a_clean_tree() {
    let s = shared();
    s.remote_edit("notes/b.md", "B\n");
    s.repo.refresh().unwrap();
    assert_eq!(
        std::fs::read_to_string(s.local.join("notes/b.md")).unwrap(),
        "B\n"
    );
    assert_eq!(
        git(&s.local, &["rev-parse", "HEAD"]),
        git(&s.origin, &["rev-parse", "main"])
    );
}

#[test]
fn refresh_leaves_a_dirty_tree_untouched() {
    let s = shared();
    s.remote_edit("notes/b.md", "B\n");
    std::fs::write(s.local.join("notes/a.md"), "by hand\n").unwrap();
    let before = s.state();
    let error = s.repo.refresh().unwrap_err();
    assert_eq!(
        error.to_string(),
        "context repo has uncommitted changes; commit or remove them first"
    );
    assert_eq!(s.state(), before);
}

#[test]
fn refresh_without_origin_runs_no_pull() {
    let dir = tempfile::tempdir().unwrap();
    let tools = tempfile::tempdir().unwrap();
    let log = tools.path().join("log");
    git(dir.path(), &["init", "-q"]);
    let repo = ContextRepo::new(Git {
        program: instrumented_git(tools.path(), &log, "").into(),
        root: dir.path().to_path_buf(),
    })
    .unwrap();
    repo.refresh().unwrap();
    assert!(
        !calls(&log)
            .iter()
            .any(|(_, argv)| argv.iter().any(|a| a == b"pull"))
    );
}

/// The shared repo, behind a git that runs `on_push` (given the tmp dir) before every push.
pub(crate) fn on_push(on_push: impl FnOnce(&Path) -> String) -> (Shared, PathBuf) {
    let mut s = shared();
    let log = s.tmp.path().join("log");
    s.repo = ContextRepo::new(Git {
        program: instrumented_git(s.tmp.path(), &log, &on_push(s.tmp.path())).into(),
        root: s.local.clone(),
    })
    .unwrap();
    (s, log)
}

pub(crate) fn reject_pushes(s: &Shared) {
    // `ln` of an existing program: writing a script here could hit ETXTBSY.
    symlink("/bin/false", s.origin.join("hooks/pre-receive")).unwrap();
}

#[test]
fn hand_edit_made_during_a_rejected_push_survives() {
    let (s, _log) = on_push(|tmp| format!("echo mine >> '{}/local/notes/a.md'", tmp.display()));
    reject_pushes(&s);
    let head = git(&s.local, &["rev-parse", "HEAD"]);
    let error =
        domain::write(&s.repo, &s.project, None, write_request("notes/b.md", None)).unwrap_err();
    assert_eq!(
        error.to_string(),
        "context repo has uncommitted changes; commit or remove them first"
    );
    let a = std::fs::read_to_string(s.local.join("notes/a.md")).unwrap();
    assert_eq!(a, format!("{HELLO}mine\n"));
    assert!(!s.local.join("notes/b.md").exists());
    assert_eq!(git(&s.local, &["rev-parse", "HEAD"]), head);
    assert_eq!(git(&s.origin, &["rev-parse", "main"]), head);
}

#[test]
fn hand_edit_to_the_pushed_file_keeps_the_commit_and_is_never_forced() {
    let (s, _log) = on_push(|tmp| format!("echo mine > '{}/local/notes/b.md'", tmp.display()));
    reject_pushes(&s);
    let origin = git(&s.origin, &["rev-parse", "main"]);
    let error =
        domain::write(&s.repo, &s.project, None, write_request("notes/b.md", None)).unwrap_err();
    assert_eq!(
        error.to_string(),
        "push failed and the context repo changed meanwhile; \
         the edit and the local commit were kept; resolve it by hand in the context repo"
    );
    let b = std::fs::read(s.local.join("notes/b.md")).unwrap();
    assert_eq!(b, b"mine\n");
    let ahead = ["rev-list", "--count", "origin/main..HEAD"];
    assert_eq!(git(&s.local, &ahead), "1");
    assert_eq!(git(&s.origin, &["rev-parse", "main"]), origin);
}

const KEPT: &str = "push failed and the context repo changed meanwhile; \
                    the edit and the local commit were kept; resolve it by hand in the context repo";

const COMMIT_THEIRS: &str = "-c user.name=Bob -c user.email=bob@example.com \
                             -c commit.gpgsign=false commit -q --allow-empty -m theirs";

/// The write fails with `KEPT`, and both commits stay: ours and the one made on top of it.
fn keeps_commits_made_on_top(s: &Shared) {
    reject_pushes(s);
    let origin = git(&s.origin, &["rev-parse", "main"]);
    let error =
        domain::write(&s.repo, &s.project, None, write_request("notes/b.md", None)).unwrap_err();
    assert_eq!(error.to_string(), KEPT);
    let log = ["log", "--format=%s", "origin/main..HEAD"];
    assert_eq!(git(&s.local, &log), "theirs\nm");
    assert_eq!(std::fs::read(s.local.join("notes/b.md")).unwrap(), b"new");
    assert_eq!(git(&s.origin, &["rev-parse", "main"]), origin);
}

#[test]
fn commit_made_during_a_rejected_push_is_not_reset() {
    let (s, _log) = on_push(|tmp| {
        format!(
            "cd '{}' && '{}' {COMMIT_THEIRS}",
            tmp.join("local").display(),
            real_git().display(),
        )
    });
    keeps_commits_made_on_top(&s);
}

#[test]
fn commit_made_right_after_ours_is_not_reset() {
    let s = shared();
    let hook = format!(
        "#!/bin/sh\n[ -e .git/once ] && exit 0\n: > .git/once\nexec '{}' {COMMIT_THEIRS}\n",
        real_git().display(),
    );
    write_script(&s.local.join(".git/hooks/post-commit"), &hook);
    keeps_commits_made_on_top(&s);
}

/// Worktree, index and refs.
fn local_state(dir: &Path) -> impl PartialEq + std::fmt::Debug + use<> {
    (
        snapshot(dir),
        git(dir, &["ls-files", "-s"]),
        git(dir, &["status", "--porcelain", "--untracked-files=all"]),
        git(dir, &["for-each-ref"]),
    )
}

#[test]
fn rejected_commit_restores_the_one_path() {
    let s = shared();
    // executable, so a restored delete has to bring the mode back
    let executable = std::os::unix::fs::PermissionsExt::from_mode(0o755);
    std::fs::set_permissions(s.local.join("notes/a.md"), executable).unwrap();
    commit_file(&s.local, "only/one.md", "1\n", "mode and dir");
    git(&s.local, &["push", "-q", "origin", "main"]);
    symlink("/bin/false", s.local.join(".git/hooks/pre-commit")).unwrap();
    let before = local_state(&s.local);
    for path in ["new.md", "deep/er/new.md"] {
        domain::write(&s.repo, &s.project, None, write_request(path, None)).unwrap_err();
        assert_eq!(local_state(&s.local), before, "write {path}");
    }
    domain::write(
        &s.repo,
        &s.project,
        None,
        write_request("notes/a.md", Some(HELLO_SHA)),
    )
    .unwrap_err();
    assert_eq!(local_state(&s.local), before, "overwrite");
    for path in ["notes/a.md", "only/one.md"] {
        domain::delete(&s.repo, &s.project, None, delete_request(path)).unwrap_err();
        assert_eq!(local_state(&s.local), before, "delete {path}");
    }
}

#[test]
fn ignored_path_is_left_as_it_was() {
    let s = shared();
    std::fs::write(s.local.join(".git/info/exclude"), "ignored*\n").unwrap();
    std::fs::write(s.local.join("ignored.md"), HELLO).unwrap();
    let before = local_state(&s.local);
    for (path, base) in [
        ("ignored-new.md", None),
        ("ignored-dir/new.md", None),
        ("ignored.md", Some(HELLO_SHA)),
    ] {
        domain::write(&s.repo, &s.project, None, write_request(path, base)).unwrap_err();
        assert_eq!(local_state(&s.local), before, "{path}");
    }
    domain::delete(&s.repo, &s.project, None, delete_request("ignored.md")).unwrap_err();
    assert_eq!(local_state(&s.local), before, "delete");
}

#[test]
fn rejected_commit_in_an_unborn_repo_leaves_nothing() {
    let (_app, project) = ungated();
    let dir = tempfile::tempdir().unwrap();
    git(dir.path(), &["init", "-q"]);
    symlink("/bin/false", dir.path().join(".git/hooks/pre-commit")).unwrap();
    let repo = ContextRepo::new(Git {
        program: real_git().into(),
        root: dir.path().to_path_buf(),
    })
    .unwrap();
    let error = domain::write(&repo, &project, None, write_request("a.md", None)).unwrap_err();
    assert_eq!(error.to_string(), "internal error");
    let status = ["status", "--porcelain", "--untracked-files=all"];
    assert_eq!(git(dir.path(), &status), "");
}

/// Another clone that commits to `file` and pushes just before each of our pushes.
pub(crate) fn racing(file: &str) -> (Shared, PathBuf) {
    on_push(|tmp| {
        git(tmp, &["clone", "-q", "origin.git", "race"]);
        format!(
            "cd '{}' && echo \"$$\" >> '{file}' && '{git}' add -A && \
             '{git}' -c user.name=Bob -c user.email=bob@example.com -c commit.gpgsign=false \
             commit -qm race && '{git}' push -q origin main",
            tmp.join("race").display(),
            git = real_git().display(),
        )
    })
}

/// Origin holds the other clone's commit, and no push we ran could have overwritten it.
pub(crate) fn assert_only_plain_pushes(s: &Shared, log: &Path, pushes: usize) {
    assert_eq!(
        git(&s.origin, &["rev-parse", "main"]),
        git(&s.tmp.path().join("race"), &["rev-parse", "HEAD"])
    );
    let calls = calls(log);
    for argument in calls.iter().flat_map(|(_, argv)| argv) {
        assert!(!argument.starts_with(b"--force") && !argument.starts_with(b"--mirror"));
    }
    let pushed: Vec<_> = calls
        .iter()
        .map(|(_, argv)| &argv[6..]) // after the `-c` prefix
        .filter(|argv| argv[0] == b"push")
        // `transact` pushes with `-q`, `sync` without.
        .map(|argv| argv.iter().filter(|a| *a != b"-q").collect::<Vec<_>>())
        .collect();
    assert_eq!(pushed.len(), pushes);
    let push = ["push", "--porcelain", "origin", "HEAD:refs/heads/main"];
    for argv in pushed {
        assert!(
            argv.iter()
                .copied()
                .eq(&push.map(|a| a.as_bytes().to_vec()))
        );
        assert!(argv.iter().all(|a| !a.starts_with(b"+")));
    }
}

// The other clone's commit can be byte-identical to ours: our push then publishes nothing.
#[test]
fn push_that_published_nothing_runs_the_op_again() {
    let s = shared();
    let mut runs = 0;
    let name = s
        .repo
        .sync(|| {
            runs += 1;
            let next = (1..)
                .find(|n| !s.local.join(format!("notes/{n}.md")).exists())
                .unwrap();
            commit_file(&s.local, &format!("notes/{next}.md"), "new", "m");
            if runs == 1 {
                // By a URL no remote has, so our tracking ref does not move
                // (git 2.56 moves it for a push to a configured remote's URL).
                let origin = format!("file://{}", s.origin.display());
                git(&s.local, &["push", "-q", &origin, "HEAD:refs/heads/main"]);
            }
            let made = git(&s.local, &["rev-parse", "HEAD"]);
            Ok::<_, StorageError>((next, Some(made)))
        })
        .unwrap();
    assert_eq!((runs, name), (2, 2));
    assert_eq!(
        git(&s.origin, &["rev-parse", "main"]),
        git(&s.local, &["rev-parse", "HEAD"])
    );
}

// GIT-BUSY-001
#[test]
fn origin_moving_before_every_push_reports_busy_without_forcing() {
    let (s, log) = racing("race.md");
    let error =
        domain::write(&s.repo, &s.project, None, write_request("notes/b.md", None)).unwrap_err();
    assert_eq!(error.to_string(), "origin is busy; try again");
    assert!(!s.local.join("notes/b.md").exists());
    assert_only_plain_pushes(&s, &log, 3);
}

#[test]
fn conflicting_racing_edit_reports_diverged_without_forcing() {
    let (s, log) = racing("notes/a.md");
    // an unpushed local commit is what the racing edit can conflict with
    commit_file(&s.local, "notes/a.md", "local change\n", "local edit");
    let head = git(&s.local, &["rev-parse", "HEAD"]);
    let error =
        domain::write(&s.repo, &s.project, None, write_request("notes/b.md", None)).unwrap_err();
    assert_eq!(
        error.to_string(),
        "context repo diverged from origin; resolve it by hand in the context repo"
    );
    assert_eq!(git(&s.local, &["rev-parse", "HEAD"]), head);
    assert!(!s.local.join("notes/b.md").exists());
    assert_only_plain_pushes(&s, &log, 1);
}

/// G6: `path -> sha256` of the worktree, and every ref of the clone and the bare origin.
fn preserved(s: &Shared) -> (BTreeMap<PathBuf, Vec<u8>>, String, String) {
    (
        snapshot(&s.local),
        git(&s.local, &["for-each-ref"]),
        git(&s.origin, &["for-each-ref"]),
    )
}

pub(crate) fn commit_count(dir: &Path) -> usize {
    git(dir, &["rev-list", "--count", "main"]).parse().unwrap()
}

#[test]
fn basic_fixture_read_changes_nothing() {
    let s = shared();
    let before = preserved(&s);
    for path in ["notes/a.md", "project.md"] {
        domain::read(&s.repo, ReadRequest { path: path.into() }).unwrap();
    }
    assert_eq!(preserved(&s), before);
}

#[test]
fn basic_fixture_write_changes_one_path_and_adds_one_commit() {
    let s = shared();
    let before = snapshot(&s.local);
    let counts = (commit_count(&s.local), commit_count(&s.origin));
    domain::write(&s.repo, &s.project, None, write_request("notes/b.md", None)).unwrap();
    let mut after = snapshot(&s.local);
    assert!(after.remove(&s.local.join("notes/b.md")).is_some());
    assert_eq!(after, before);
    assert_eq!(
        (commit_count(&s.local), commit_count(&s.origin)),
        (counts.0 + 1, counts.1 + 1)
    );
    let changed = ["diff", "--name-only", "HEAD~1", "HEAD"];
    assert_eq!(git(&s.local, &changed), "notes/b.md");
    assert_eq!(
        git(&s.origin, &["rev-parse", "main"]),
        git(&s.local, &["rev-parse", "HEAD"])
    );
}

#[test]
fn basic_fixture_rejected_push_preserves_origin_and_local_files() {
    let s = shared();
    // unrelated and unknown to git, but not enough to make the tree dirty
    std::fs::write(s.local.join(".git/info/exclude"), "mine.txt\n").unwrap();
    std::fs::write(s.local.join("mine.txt"), "mine").unwrap();
    reject_pushes(&s);
    let log = |s: &Shared| git(&s.origin, &["log", "--format=%H %an %s", "main"]);
    let (before, origin_log) = (preserved(&s), log(&s));
    let error =
        domain::write(&s.repo, &s.project, None, write_request("notes/b.md", None)).unwrap_err();
    assert_eq!(error.to_string(), "origin is busy; try again");
    assert_eq!(preserved(&s), before);
    assert_eq!(log(&s), origin_log);
}

#[test]
fn basic_fixture_untracked_file_refuses_the_write_and_changes_nothing() {
    let s = shared();
    std::fs::write(s.local.join("untracked.md"), "mine").unwrap();
    let before = preserved(&s);
    let error =
        domain::write(&s.repo, &s.project, None, write_request("notes/b.md", None)).unwrap_err();
    assert_eq!(
        error.to_string(),
        "context repo has uncommitted changes; commit or remove them first"
    );
    assert_eq!(preserved(&s), before);
}

/// The shared repo, behind a git that runs `shell` when asked for `rev-list`.
fn on_rev_list(shell: &str) -> Shared {
    let mut s = shared();
    let script = s.tmp.path().join("git");
    let text = format!(
        "#!/bin/sh\nif [ \"${{7-}}\" = rev-list ]; then {shell}; fi\nexec '{}' \"$@\"\n",
        real_git().display(),
    );
    write_script(&script, &text);
    s.repo = ContextRepo::new(Git {
        program: script.into(),
        root: s.local.clone(),
    })
    .unwrap();
    s
}

#[test]
fn failed_ahead_check_rolls_the_commit_back() {
    let s = on_rev_list("exit 1");
    let before = preserved(&s);
    let error =
        domain::write(&s.repo, &s.project, None, write_request("notes/b.md", None)).unwrap_err();
    assert_eq!(error.to_string(), "internal error");
    assert_eq!(preserved(&s), before);
}

#[test]
fn push_that_cannot_spawn_keeps_the_commit() {
    let s = on_rev_list("chmod a-x \"$0\"");
    let origin = git(&s.origin, &["rev-parse", "main"]);
    let error =
        domain::write(&s.repo, &s.project, None, write_request("notes/b.md", None)).unwrap_err();
    assert_eq!(error.to_string(), KEPT);
    let log = ["log", "--format=%s", "origin/main..HEAD"];
    assert_eq!(git(&s.local, &log), "m");
    assert_eq!(std::fs::read(s.local.join("notes/b.md")).unwrap(), b"new");
    assert_eq!(git(&s.origin, &["rev-parse", "main"]), origin);
}

#[test]
fn output_bytes_returns_raw_stdout_and_errors_on_failure() {
    let dir = tempfile::tempdir().unwrap();
    git(dir.path(), &["init", "-q"]);
    commit_file(dir.path(), "a\nb", "x", "one");
    let g = Git {
        program: real_git().into_os_string(),
        root: dir.path().into(),
    };
    // -z keeps the newline in the name and NUL-terminates, which `output` would mangle.
    assert_eq!(g.output_bytes(&["ls-files", "-z"]).unwrap(), b"a\nb\0");
    assert!(g.output_bytes(&["rev-parse", "--verify", "nope"]).is_err());
}
