use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};

use super::{Git, resolve_for_write};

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
