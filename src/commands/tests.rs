use std::path::Path;

use std::collections::BTreeSet;

use super::*;
use crate::storage::tests::real_git;
use crate::storage::{ContextRepo, Git};

fn fixture_text(name: &str) -> String {
    let path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("tests/fixtures/commands/{name}.yaml"));
    std::fs::read_to_string(path).unwrap()
}

/// A context repo whose `commands/<id>.yaml` holds `text`.
fn repo_with(id: &str, text: &str) -> (tempfile::TempDir, ContextRepo) {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("commands")).unwrap();
    std::fs::write(dir.path().join(format!("commands/{id}.yaml")), text).unwrap();
    let repo = ContextRepo::new(Git {
        program: real_git().into_os_string(),
        root: dir.path().into(),
    })
    .unwrap();
    (dir, repo)
}

fn ok_def() -> Def {
    let (_dir, repo) = repo_with("echo", &fixture_text("ok"));
    load(&repo, "echo").unwrap()
}

fn loads(text: &str) -> Result<Def, CommandError> {
    let (_dir, repo) = repo_with("echo", text);
    load(&repo, "echo")
}

fn prepared(def: Def) -> Prepared {
    let root = tempfile::tempdir().unwrap();
    prepare(def, "04-implement", root.path()).unwrap()
}

#[test]
fn rejects_unknown_id() {
    let (_dir, repo) = repo_with("echo", &fixture_text("ok"));
    assert!(matches!(load(&repo, "nope"), Err(CommandError::Unknown)));
    assert!(matches!(
        load(&repo, "../echo"),
        Err(CommandError::Invalid | CommandError::Unknown)
    ));
    // The file's own id must equal the requested one.
    let (_dir, repo) = repo_with("other", &fixture_text("ok"));
    assert!(load(&repo, "other").is_err());
}

#[test]
fn rejects_invalid_yaml_and_unknown_field() {
    assert!(matches!(loads("a: [unclosed"), Err(CommandError::Invalid)));
    assert!(matches!(
        loads(&fixture_text("bad-unknown-field")),
        Err(CommandError::Invalid)
    ));
    let no_schema = fixture_text("ok").replace("schema_version: 1", "schema_version: 2");
    assert!(matches!(loads(&no_schema), Err(CommandError::Invalid)));
}

#[test]
fn load_in_reads_the_snapshot_not_the_disk() {
    let (dir, repo) = repo_with("echo", &fixture_text("ok"));
    let snapshot = context::bundle_snapshot(&repo).unwrap();
    let before = load(&repo, "echo").unwrap();
    let edited = fixture_text("ok").replace("timeout_seconds: 5", "timeout_seconds: 9");
    std::fs::write(dir.path().join("commands/echo.yaml"), edited).unwrap();
    assert_ne!(def_hash(&load(&repo, "echo").unwrap()), def_hash(&before));
    let got = load_in(&snapshot, "echo").unwrap();
    assert_eq!(def_hash(&got), def_hash(&before));
    assert!(matches!(
        load_in(&snapshot, "nope"),
        Err(CommandError::Unknown)
    ));
}

#[test]
fn rejects_disallowed_stage() {
    let root = tempfile::tempdir().unwrap();
    let err = prepare(ok_def(), "05-review", root.path()).unwrap_err();
    assert!(matches!(err, CommandError::StageNotAllowed));
}

#[test]
fn rejects_dotdot_cwd() {
    let root = tempfile::tempdir().unwrap();
    let (_dir, repo) = repo_with("bad-cwd-dotdot", &fixture_text("bad-cwd-dotdot"));
    let def = load(&repo, "bad-cwd-dotdot").unwrap();
    let err = prepare(def, "04-implement", root.path()).unwrap_err();
    assert!(matches!(err, CommandError::CwdEscapes));
}

#[test]
fn rejects_symlink_cwd_escape() {
    let outside = tempfile::tempdir().unwrap();
    let root = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink(outside.path(), root.path().join("link")).unwrap();
    let mut def = ok_def();
    def.cwd = "link".into();
    let err = prepare(def, "04-implement", root.path()).unwrap_err();
    assert!(matches!(err, CommandError::CwdEscapes));
    // A missing dir and a regular file are refused too, without naming the path.
    std::fs::write(root.path().join("file"), "x").unwrap();
    for cwd in ["missing", "file"] {
        let mut def = ok_def();
        def.cwd = cwd.into();
        let err = prepare(def, "04-implement", root.path()).unwrap_err();
        assert!(matches!(err, CommandError::CwdEscapes));
        assert!(!err.to_string().contains(cwd));
    }
}

#[test]
fn rejects_bad_env_names_and_argv_bounds() {
    assert!(matches!(
        loads(&fixture_text("bad-env-name")),
        Err(CommandError::Invalid)
    ));
    assert!(matches!(
        loads(&fixture_text("bad-argv-nul")),
        Err(CommandError::Invalid)
    ));
    let ok = fixture_text("ok");
    for name in ["HIVE_X", "LD_PRELOAD", "DYLD_X", "1A", ""] {
        let text = ok.replace(r#"["PATH", "HOME"]"#, &format!("[\"{name}\"]"));
        assert!(matches!(loads(&text), Err(CommandError::Invalid)), "{name}");
    }
    let many = vec!["\"a\""; 65].join(",");
    let text = ok.replace(r#"["%s\n", ";"]"#, &format!("[{many}]"));
    assert!(matches!(loads(&text), Err(CommandError::Invalid)));
    let big = "a".repeat(4097);
    let text = ok.replace(r#"["%s\n", ";"]"#, &format!("[\"{big}\"]"));
    assert!(matches!(loads(&text), Err(CommandError::Invalid)));
    for (from, to) in [
        ("timeout_seconds: 5", "timeout_seconds: 0"),
        ("timeout_seconds: 5", "timeout_seconds: 3601"),
        ("max_output_bytes: 1024", "max_output_bytes: 0"),
        ("max_output_bytes: 1024", "max_output_bytes: 16777217"),
        ("executable: /usr/bin/printf", "executable: printf"),
    ] {
        assert!(
            matches!(loads(&ok.replace(from, to)), Err(CommandError::Invalid)),
            "{to}"
        );
    }
}

type Edit = Box<dyn Fn(&mut Def)>;

#[test]
fn hash_changes_per_exec_field() {
    let base = prepared(ok_def()).def_hash;
    let edits: Vec<(&str, Edit)> = vec![
        (
            "executable",
            Box::new(|d| d.executable = "/usr/bin/env".into()),
        ),
        ("argv item 0", Box::new(|d| d.argv[0] = "%s".into())),
        ("argv item 1", Box::new(|d| d.argv[1] = ":".into())),
        ("argv split", Box::new(|d| d.argv = vec!["%s\n;".into()])),
        ("cwd", Box::new(|d| d.cwd = "./".into())),
        ("env name 0", Box::new(|d| d.env[0] = "PWD".into())),
        ("env name 1", Box::new(|d| d.env[1] = "USER".into())),
        ("env added", Box::new(|d| d.env.push("TERM".into()))),
        ("timeout", Box::new(|d| d.timeout_seconds = 6)),
        ("max_output_bytes", Box::new(|d| d.max_output_bytes = 1025)),
        (
            "stages",
            Box::new(|d| d.allowed_stages.push("05-review".into())),
        ),
    ];
    let mut seen = BTreeSet::from([base.clone()]);
    for (what, edit) in edits {
        let mut def = ok_def();
        edit(&mut def);
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join(".")).unwrap();
        let hash = prepare(def, "04-implement", root.path()).unwrap().def_hash;
        assert!(seen.insert(hash), "{what} did not change the hash");
    }
    assert_eq!(base.len(), 64);
}

#[test]
fn result_records_hash() {
    let p = prepared(ok_def());
    assert_eq!(p.def_hash, prepared(ok_def()).def_hash);
    assert_eq!(p.id, "echo");
    assert_eq!(p.timeout, Duration::from_secs(5));
    assert_eq!(p.max_output_bytes, 1024);
    assert!(p.cwd.is_absolute());
    assert_eq!(p.executable, Path::new("/usr/bin/printf"));
}

fn run_prepared(
    exe: &str,
    argv: &[&str],
    env: &[(&str, &str)],
    timeout: Duration,
    max: u64,
    cancel: bool,
) -> (RunResult, PathBuf, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let p = Prepared {
        id: "t".into(),
        executable: PathBuf::from(exe),
        argv: argv.iter().map(|s| s.to_string()).collect(),
        cwd: dir.path().canonicalize().unwrap(),
        env: env
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
        timeout,
        max_output_bytes: max,
        def_hash: "h".into(),
        stdin: None,
        extra_env: vec![],
    };
    let r = execute(&p, &AtomicBool::new(cancel));
    (r, p.cwd.clone(), dir)
}

fn quick(exe: &str, argv: &[&str]) -> RunResult {
    run_prepared(exe, argv, &[], Duration::from_secs(5), 4096, false).0
}

#[cfg(unix)]
#[test]
fn args_arrive_literal() {
    let r = quick("/usr/bin/printf", &["%s\n", ";", "$(x)", "|"]);
    assert_eq!(r.outcome, Outcome::Passed);
    assert_eq!(r.stdout, b";\n$(x)\n|\n");
    assert_eq!(r.def_hash, "h");
    assert!(!r.truncated);
}

#[cfg(unix)]
#[test]
fn env_is_allowlisted_only() {
    let (r, _, _d) = run_prepared(
        "/usr/bin/env",
        &[],
        &[("HIVE_T_A", "1")],
        Duration::from_secs(5),
        4096,
        false,
    );
    assert_eq!(r.stdout, b"HIVE_T_A=1\n");
}

#[cfg(unix)]
#[test]
fn cwd_is_validated_dir() {
    let (r, cwd, _d) = run_prepared("/bin/pwd", &[], &[], Duration::from_secs(5), 4096, false);
    let out = String::from_utf8(r.stdout).unwrap();
    assert_eq!(Path::new(out.trim()).canonicalize().unwrap(), cwd);
}

#[cfg(unix)]
#[test]
fn flood_is_capped_and_truncated() {
    let (r, _, _d) = run_prepared(
        "/bin/sh",
        &["-c", "yes & yes >&2"],
        &[],
        Duration::from_secs(1),
        1000,
        false,
    );
    assert_eq!(r.outcome, Outcome::TimedOut);
    assert!(r.truncated);
    assert_eq!(r.stdout.len() + r.stderr.len(), 1000);
}

#[cfg(unix)]
#[test]
fn timeout_is_distinct() {
    let start = Instant::now();
    let (r, _, _d) = run_prepared(
        "/bin/sleep",
        &["30"],
        &[],
        Duration::from_secs(1),
        4096,
        false,
    );
    assert_eq!(r.outcome, Outcome::TimedOut);
    assert!(start.elapsed() < Duration::from_secs(5));
}

#[cfg(unix)]
#[test]
fn cancel_is_distinct() {
    let start = Instant::now();
    let (r, _, _d) = run_prepared(
        "/bin/sleep",
        &["30"],
        &[],
        Duration::from_secs(2),
        4096,
        true,
    );
    assert_eq!(r.outcome, Outcome::Cancelled);
    assert!(start.elapsed() < Duration::from_secs(2));
}

#[test]
fn neither_satisfies_gate() {
    for o in [
        Outcome::TimedOut,
        Outcome::Cancelled,
        Outcome::SpawnFailed,
        Outcome::Signaled,
        Outcome::Leaked,
        Outcome::Stale,
    ] {
        assert!(!o.satisfies(Expect::Pass) && !o.satisfies(Expect::Fail));
    }
    assert!(Outcome::Passed.satisfies(Expect::Pass) && !Outcome::Passed.satisfies(Expect::Fail));
    assert!(
        Outcome::Failed(2).satisfies(Expect::Fail) && !Outcome::Failed(2).satisfies(Expect::Pass)
    );
    assert!(!Outcome::Failed(0).satisfies(Expect::Fail));
}

#[cfg(unix)]
#[test]
fn spawn_failure_is_reported() {
    let r = quick("/nonexistent/hive-test-binary", &[]);
    assert_eq!(r.outcome, Outcome::SpawnFailed);
}

#[cfg(target_os = "linux")]
#[test]
fn no_grandchild_left() {
    let (r, _, _d) = run_prepared(
        "/bin/sh",
        &["-c", "sleep 100 & echo $!; sleep 100"],
        &[],
        Duration::from_secs(1),
        4096,
        false,
    );
    assert_eq!(r.outcome, Outcome::TimedOut);
    let pid: u32 = String::from_utf8(r.stdout).unwrap().trim().parse().unwrap();
    let gone = || match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Err(_) => true,
        Ok(s) => s.contains(") Z"),
    };
    let deadline = Instant::now() + Duration::from_secs(2);
    while !gone() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(gone(), "grandchild survived");
}

#[cfg(target_os = "linux")]
#[test]
fn normal_exit_with_leftover_grandchild_is_reaped() {
    let started = Instant::now();
    let (r, _, _d) = run_prepared(
        "/bin/sh",
        &["-c", "sleep 100 & echo $!"],
        &[],
        Duration::from_secs(10),
        4096,
        false,
    );
    assert_eq!(r.outcome, Outcome::Passed);
    assert!(started.elapsed() < Duration::from_secs(2));
    let pid: u32 = String::from_utf8(r.stdout).unwrap().trim().parse().unwrap();
    let gone = || match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Err(_) => true,
        Ok(s) => s.contains(") Z"),
    };
    let deadline = Instant::now() + Duration::from_secs(2);
    while !gone() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(gone(), "grandchild survived");
}

#[cfg(target_os = "linux")]
#[test]
fn escaped_pipe_holder_does_not_block_runner() {
    let started = Instant::now();
    // The leader lingers until setsid has run; the escaped sleep escapes the group kill and holds the pipes.
    let (r, _, _d) = run_prepared(
        "/bin/sh",
        &["-c", "setsid sleep 5 & sleep 0.3"],
        &[],
        Duration::from_secs(1),
        4096,
        false,
    );
    assert!(started.elapsed() < Duration::from_secs(4));
    assert_eq!(r.outcome, Outcome::Leaked);
    assert!(r.truncated);
    assert!(!r.outcome.satisfies(Expect::Pass) && !r.outcome.satisfies(Expect::Fail));
}

#[cfg(unix)]
#[test]
fn stdin_and_extra_env_reach_child() {
    let mut def = ok_def();
    def.executable = "/bin/sh".into();
    def.argv = vec!["-c".into(), "cat; printf %s \"$X_EXTRA\"".into()];
    let mut p = prepared(def);
    let dir = tempfile::tempdir().unwrap();
    p.cwd = dir.path().into();
    p.stdin = Some(b"hi".to_vec());
    p.extra_env = vec![("X_EXTRA".into(), "y".into())];
    let r = execute(&p, &AtomicBool::new(false));
    assert_eq!(r.outcome, Outcome::Passed);
    assert_eq!(r.stdout, b"hiy");
}

#[cfg(unix)]
#[test]
fn big_stdin_to_non_reader_does_not_hang() {
    let mut def = ok_def();
    def.executable = "/bin/true".into();
    def.argv = vec![];
    let root = tempfile::tempdir().unwrap();
    let mut p = prepare_at(def, root.path()).unwrap();
    p.stdin = Some(vec![b'x'; 2 << 20]);
    let start = Instant::now();
    assert_eq!(
        execute(&p, &AtomicBool::new(false)).outcome,
        Outcome::Passed
    );
    assert!(start.elapsed() < Duration::from_secs(5));
}

#[test]
fn prepare_at_skips_stage_check_prepare_does_not() {
    let root = tempfile::tempdir().unwrap();
    let mut def = ok_def();
    def.allowed_stages = vec![];
    assert!(matches!(
        prepare(def.clone(), "04-implement", root.path()),
        Err(CommandError::StageNotAllowed)
    ));
    let p = prepare_at(def, root.path()).unwrap();
    assert!(p.stdin.is_none() && p.extra_env.is_empty());
}

fn sleeper(secs: &str) -> (Prepared, tempfile::TempDir) {
    let mut p = prepared(ok_def());
    let dir = tempfile::tempdir().unwrap();
    p.executable = PathBuf::from("/bin/sleep");
    p.argv = vec![secs.into()];
    p.cwd = dir.path().canonicalize().unwrap();
    p.timeout = Duration::from_secs(5);
    (p, dir)
}

#[cfg(target_os = "linux")]
#[test]
fn g2_on_spawn_sees_pid() {
    let (p, _d) = sleeper("1");
    let mut seen = Vec::new();
    let r = execute_with(&p, &AtomicBool::new(false), &mut |pid| {
        // Field 5 of `stat` is the process group; it follows the parenthesised name.
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
        let pgrp = stat.rsplit(')').next().unwrap().split_whitespace().nth(2);
        seen.push(pgrp == Some(pid.to_string().as_str()));
        true
    });
    assert_eq!(seen, [true]);
    assert_eq!(r.outcome, Outcome::Passed);
}

#[cfg(unix)]
#[test]
fn g2_on_spawn_false_cancels() {
    let (p, _d) = sleeper("100");
    let start = Instant::now();
    let r = execute_with(&p, &AtomicBool::new(false), &mut |_| false);
    assert_eq!(r.outcome, Outcome::Cancelled);
    assert!(start.elapsed() < Duration::from_secs(2));
}
