use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use super::Git;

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
