use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

const ID: &str = "8caa9d62-963a-4d9b-8f13-16b7f10c7b80";

/// Keeps the developer's own git config and environment out of every child.
fn isolated(command: &mut Command, home: &Path) {
    command
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("HIVE_CONTEXT_DIR");
}

/// A bare origin, a clone of it as the context repo, and an app repo to run `hive` in.
struct Fixture {
    tmp: tempfile::TempDir,
    context: PathBuf,
    app: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let tmp = tempfile::tempdir().expect("temp dir");
        let fixture = Self {
            context: tmp.path().join("context"),
            app: tmp.path().join("app"),
            tmp,
        };
        let root = fixture.tmp.path();
        fixture.git(root, &["init", "-q", "--bare", "-b", "main", "origin.git"]);
        fixture.git(root, &["clone", "-q", "origin.git", "context"]);
        let context = &fixture.context;
        fixture.git(context, &["symbolic-ref", "HEAD", "refs/heads/main"]);
        fs::write(context.join("project.md"), "seed\n").expect("seed");
        fixture.git(context, &["add", "-A"]);
        let identity = ["-c", "user.name=Bob", "-c", "user.email=bob@example.com"];
        let commit = ["-c", "commit.gpgsign=false", "commit", "-qm", "seed"];
        fixture.git(context, &[&identity[..], &commit[..]].concat());
        fixture.git(context, &["push", "-q", "origin", "main"]);
        fixture.git(root, &["init", "-q", "app"]);
        fixture.git(&fixture.app, &["config", "user.name", "Ann"]);
        fixture.git(&fixture.app, &["config", "user.email", "ann@example.com"]);
        fixture
    }

    fn git(&self, dir: &Path, args: &[&str]) -> String {
        let mut command = Command::new("git");
        command.args(args).current_dir(dir);
        isolated(&mut command, self.tmp.path());
        let out = command.output().expect("run git");
        assert!(out.status.success(), "{args:?}: {out:?}");
        String::from_utf8_lossy(&out.stdout).trim().into()
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_hive"));
        command.args(args).current_dir(&self.app);
        isolated(&mut command, self.tmp.path());
        command.env("HIVE_CONTEXT_DIR", &self.context);
        command
    }

    fn hive(&self, args: &[&str], stdin: &str) -> Output {
        run(self.command(args), stdin)
    }

    fn manifest(&self, text: &str) {
        fs::create_dir_all(self.app.join(".hive")).expect("mkdir");
        fs::write(self.app.join(".hive/project.yaml"), text).expect("manifest");
    }

    /// Both heads and the worktree status.
    fn state(&self) -> [String; 3] {
        let origin = self.tmp.path().join("origin.git");
        [
            self.git(&origin, &["rev-parse", "main"]),
            self.git(&self.context, &["rev-parse", "HEAD"]),
            self.git(&self.context, &["status", "--porcelain", "-uall"]),
        ]
    }
}

fn run(mut command: Command, stdin: &str) -> Output {
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("run hive");
    // A command that fails early may exit without reading.
    let _ = child
        .stdin
        .take()
        .expect("stdin")
        .write_all(stdin.as_bytes());
    child.wait_with_output().expect("wait for hive")
}

fn ok(out: Output) -> String {
    assert!(out.status.success(), "{out:?}");
    String::from_utf8(out.stdout).expect("utf8")
}

/// Exit 1, nothing on stdout; returns stderr.
fn fails(out: Output) -> String {
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(out.stdout.is_empty(), "{out:?}");
    String::from_utf8(out.stderr).expect("utf8")
}

fn field<'a>(output: &'a str, key: &str) -> &'a str {
    output
        .lines()
        .find_map(|line| line.strip_prefix(key)?.strip_prefix(": "))
        .unwrap_or_else(|| panic!("no {key} in {output:?}"))
}

#[test]
fn help_exits_zero_and_hides_the_storage_commands() {
    let out = Command::new(env!("CARGO_BIN_EXE_hive"))
        .arg("--help")
        .output()
        .expect("run hive");
    let help = ok(out);
    assert!(help.contains("Usage: hive"));
    for hidden in ["Commands", "read", "write", "delete"] {
        assert!(!help.contains(hidden), "{hidden}: {help}");
    }
}

#[test]
fn write_read_delete_round_trip() {
    let f = Fixture::new();
    let text = "no trailing newline: é";
    let written = ok(f.hive(&["write", "notes/a.md", "--message", "add a"], text));
    assert_eq!(field(&written, "path"), "notes/a.md");
    assert_eq!(field(&written, "commit"), f.state()[0]);
    let version = field(&written, "version");
    assert_eq!(version.len(), 64);
    let log = ["log", "-1", "--format=%s|%an|%ae"];
    assert_eq!(f.git(&f.context, &log), "add a|Ann|ann@example.com");

    assert_eq!(ok(f.hive(&["read", "notes/a.md"], "")), text);

    let edit = [
        "write",
        "notes/a.md",
        "--message",
        "edit",
        "--base",
        version,
    ];
    ok(f.hive(&edit, "two\n"));
    let stale = fails(f.hive(&edit, "three\n"));
    assert!(stale.contains("file changed since base"), "{stale}");

    let deleted = ok(f.hive(&["delete", "notes/a.md", "--message", "drop"], ""));
    assert_eq!(field(&deleted, "path"), "notes/a.md");
    assert!(!deleted.contains("version:"), "{deleted}");
    assert_eq!(field(&deleted, "commit"), f.state()[0]);
    assert_eq!(fails(f.hive(&["read", "notes/a.md"], "")), "not found\n");
}

/// Write and delete fail with `error` and change nothing; read still works.
fn blocks_changes(f: &Fixture, error: &str) {
    let before = f.state();
    for args in [
        &["write", "b.md", "--message", "m"][..],
        &["delete", "project.md", "--message", "m"][..],
    ] {
        let stderr = fails(f.hive(args, "x"));
        assert!(stderr.contains(error), "{args:?}: {stderr}");
    }
    assert_eq!(f.state(), before);
    assert_eq!(ok(f.hive(&["read", "project.md"], "")), "seed\n");
}

#[test]
fn gated_project_blocks_write_and_delete() {
    let f = Fixture::new();
    f.manifest(&format!(
        "schema_version: 2\nproject_id: {ID}\nproject_key: APP\ncontext:\n  \
         remote: git@github.com:example/app-context.git\n  branch: main\nruntime:\n  \
         minimum_version: 2.0.0\nworkflow:\n  profile: standard\n  \
         policy_ref: policy/PROJECT.md\n"
    ));
    blocks_changes(&f, "trust receipt required");
    // the manifest is the toplevel's, from any directory below it
    fs::create_dir(f.app.join("src")).expect("mkdir");
    let mut command = f.command(&["write", "b.md", "--message", "m"]);
    command.current_dir(f.app.join("src"));
    assert!(fails(run(command, "x")).contains("trust receipt required"));
}

#[test]
fn invalid_or_unreadable_manifest_fails_closed() {
    let f = Fixture::new();
    f.manifest("schema_version: [");
    blocks_changes(&f, "project.yaml");
    fs::remove_file(f.app.join(".hive/project.yaml")).expect("rm");
    fs::create_dir(f.app.join(".hive/project.yaml")).expect("mkdir");
    blocks_changes(&f, "not a regular file");
    // `.hive` is a file, so the manifest cannot even be looked up
    fs::remove_dir_all(f.app.join(".hive")).expect("rm");
    fs::write(f.app.join(".hive"), "x").expect("write");
    blocks_changes(&f, "project.yaml");
}

#[cfg(unix)]
#[test]
fn symlinked_manifest_or_hive_dir_fails_closed() {
    use std::os::unix::fs::symlink;
    let f = Fixture::new();
    let hive = f.app.join(".hive");
    // dangling `.hive`, then `.hive` pointing at a directory without a manifest
    symlink(f.tmp.path().join("missing"), &hive).expect("symlink");
    blocks_changes(&f, "symlink");
    fs::remove_file(&hive).expect("rm");
    let empty = f.tmp.path().join("empty");
    fs::create_dir(&empty).expect("mkdir");
    symlink(&empty, &hive).expect("symlink");
    blocks_changes(&f, "symlink");
    // dangling project.yaml
    fs::remove_file(&hive).expect("rm");
    fs::create_dir(&hive).expect("mkdir");
    symlink(f.tmp.path().join("missing"), hive.join("project.yaml")).expect("symlink");
    blocks_changes(&f, "not a regular file");
}

#[test]
fn outside_a_git_repo_write_fails_closed() {
    let f = Fixture::new();
    let mut command = f.command(&["write", "b.md", "--message", "m"]);
    command
        .current_dir(f.tmp.path())
        .env("GIT_CEILING_DIRECTORIES", f.tmp.path());
    assert!(fails(run(command, "x")).contains("not inside a git repository"));
}

#[test]
fn context_dir_must_be_a_git_directory() {
    let f = Fixture::new();
    let missing = f.tmp.path().join("missing");
    for (dir, error) in [
        (None, "HIVE_CONTEXT_DIR: required"),
        (
            Some(missing.as_path()),
            "HIVE_CONTEXT_DIR: not an existing directory",
        ),
        (
            Some(f.tmp.path()),
            "HIVE_CONTEXT_DIR: not a git repository (no .git)",
        ),
    ] {
        let mut command = f.command(&["read", "project.md"]);
        match dir {
            Some(dir) => command.env("HIVE_CONTEXT_DIR", dir),
            None => command.env_remove("HIVE_CONTEXT_DIR"),
        };
        assert_eq!(fails(run(command, "")), format!("{error}\n"));
    }
}

fn journal_files(root: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut dirs = vec![root.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(dir).expect("read dir").flatten() {
            let path = entry.path();
            if path.is_dir() {
                dirs.push(path);
            } else if path.file_name().is_some_and(|n| n == "journal.jsonl") {
                found.push(path);
            }
        }
    }
    found
}

#[test]
fn run_status_without_receipt_prints_trust_error() {
    let f = Fixture::new();
    let state = f.tmp.path().join("state");
    let mut command = f.command(&["run", "status", "T-1"]);
    command.env("HIVE_STATE_DIR", &state);
    let out = run(command, "");
    assert!(!out.status.success(), "{out:?}");
    assert!(out.stdout.is_empty(), "{out:?}");
    let stderr = String::from_utf8(out.stderr).expect("utf8");
    assert!(stderr.contains("trust receipt required"), "{stderr}");
    assert!(journal_files(f.tmp.path()).is_empty());
}

#[test]
fn run_claim_without_receipt_prints_trust_error() {
    let f = Fixture::new();
    let state = f.tmp.path().join("state");
    let mut command = f.command(&["run", "claim", "T-1-r1"]);
    command.env("HIVE_STATE_DIR", &state);
    let out = run(command, "");
    assert!(!out.status.success(), "{out:?}");
    assert!(out.stdout.is_empty(), "{out:?}");
    let stderr = String::from_utf8(out.stderr).expect("utf8");
    assert!(stderr.contains("trust receipt required"), "{stderr}");
    assert!(journal_files(f.tmp.path()).is_empty());
}

#[test]
fn run_approve_refuses_without_tty() {
    let f = Fixture::new();
    // stdin is a pipe here; the run id typed into it must not be enough.
    let stderr = fails(f.hive(&["run", "approve", "T-1-r1", "--rev", "1"], "T-1-r1\n"));
    assert!(stderr.contains("interactive terminal"), "{stderr}");
    assert!(!stderr.contains("trust receipt"), "{stderr}");
    assert!(journal_files(f.tmp.path()).is_empty());
}

#[test]
fn run_subcommands_are_hidden() {
    let help = ok(Command::new(env!("CARGO_BIN_EXE_hive"))
        .arg("--help")
        .output()
        .expect("run hive"));
    assert!(!help.contains("run"), "{help}");
}

const GUARD_POLICY: &str = "version: 1\nmode: strict\nhands: [\"hands-careful\", \"hands-mechanical\"]\nhandlers:\n  - id: \"guard\"\n    builtin: \"guard_tool\"\n    blocking: true\n";
const ADVISORY_POLICY: &str = "version: 1\nmode: advisory\nhands: []\nhandlers:\n  - id: \"lint\"\n    command: \"lint\"\n    blocking: true\n";

fn hook_policy(f: &Fixture, text: &str) {
    fs::create_dir_all(f.context.join("hooks")).expect("mkdir hooks");
    fs::write(f.context.join("hooks/policy.yaml"), text).expect("policy");
}

fn hook_fixture(name: &str) -> String {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/hooks");
    fs::read_to_string(dir.join(name)).expect("hook fixture")
}

fn dispatch(f: &Fixture, adapter: &str, stdin: &str) -> (Option<i32>, String, String) {
    let out = f.hive(&["hook", "dispatch", "--adapter", adapter], stdin);
    let text = |b: Vec<u8>| String::from_utf8(b).expect("utf8");
    (out.status.code(), text(out.stdout), text(out.stderr))
}

#[test]
fn hook_dispatch_replies_match_goldens_per_adapter() {
    let golden: serde_json::Value =
        serde_json::from_str(&hook_fixture("replies.json")).expect("golden");
    for adapter in ["claude", "codex"] {
        for decision in ["allow", "deny", "observe"] {
            let want = &golden[adapter][decision];
            let f = Fixture::new();
            let policy = match want["policy"].as_str() {
                Some("advisory") => ADVISORY_POLICY,
                _ => GUARD_POLICY,
            };
            hook_policy(&f, policy);
            let payload = hook_fixture(want["payload"].as_str().expect("payload"));
            let (code, stdout, stderr) = dispatch(&f, adapter, &payload);
            let at = format!("{adapter} {decision}");
            assert_eq!(code.map(i64::from), want["exit"].as_i64(), "{at}: {stderr}");
            assert_eq!(stdout, want["stdout"].as_str().expect("stdout"), "{at}");
            assert_eq!(stderr, want["stderr"].as_str().expect("stderr"), "{at}");
        }
    }
}

#[test]
fn hook_dispatch_unknown_adapter_is_an_explicit_error() {
    let f = Fixture::new();
    let (code, stdout, stderr) = dispatch(&f, "gemini", &hook_fixture("claude-read.json"));
    assert_eq!(
        (code, stdout.as_str(), stderr.as_str()),
        (Some(2), "", "unknown hook adapter\n")
    );
}

#[test]
fn hook_dispatch_accepts_context_flag() {
    let f = Fixture::new();
    hook_policy(&f, GUARD_POLICY);
    let context = f.context.to_str().expect("utf8 path");
    let mut c = f.command(&[
        "hook",
        "dispatch",
        "--adapter",
        "claude",
        "--context",
        context,
    ]);
    c.env_remove("HIVE_CONTEXT_DIR");
    let out = run(c, &hook_fixture("claude-read.json"));
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert!(out.stdout.is_empty() && out.stderr.is_empty(), "{out:?}");

    let mut c = f.command(&["hook", "dispatch", "--adapter", "claude"]);
    c.env_remove("HIVE_CONTEXT_DIR");
    let out = run(c, &hook_fixture("claude-read.json"));
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        "HIVE_CONTEXT_DIR: required\n"
    );
}

#[test]
fn hook_dispatch_keeps_v1_guard_exit_codes() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../migration/fixtures/hook");
    let f = Fixture::new();
    hook_policy(&f, GUARD_POLICY);
    for entry in fs::read_dir(&dir).expect("hook fixtures") {
        let text = fs::read_to_string(entry.expect("entry").path()).expect("read");
        let case: serde_json::Value = serde_json::from_str(&text).expect("json");
        let step = &case["steps"][0];
        assert_eq!(
            step["argv"][3], "hands-careful,hands-mechanical",
            "{}",
            case["id"]
        );
        let adapter = step["argv"][2].as_str().expect("adapter");
        let (code, _, stderr) = dispatch(&f, adapter, step["stdin"].as_str().expect("stdin"));
        assert_eq!(
            code.map(i64::from),
            case["expect"]["exit"].as_i64(),
            "{}: {stderr}",
            case["id"]
        );
    }
}

#[test]
fn hook_dispatch_fails_closed_on_bad_policy_or_payload() {
    let f = Fixture::new();
    hook_policy(&f, "version: 1\nmode: strict\nhandlers: []\nextra: 1\n");
    let (code, stdout, stderr) = dispatch(&f, "claude", &hook_fixture("claude-read.json"));
    assert_eq!((code, stdout.as_str()), (Some(2), ""), "{stderr}");
    assert!(stderr.contains("hooks/policy.yaml"), "{stderr}");
    hook_policy(&f, GUARD_POLICY);
    let big = format!(
        "{{\"tool_name\":\"Read\",\"pad\":\"{}\"}}",
        "x".repeat(1 << 20)
    );
    assert_eq!(dispatch(&f, "claude", &big).0, Some(2));
    assert_eq!(dispatch(&f, "claude", "null").0, Some(2));
}

/// Dispatches claude-edit under the guard policy with `HIVE_HOOK_ORIGIN` set to `origin`.
fn dispatch_from_origin(f: &Fixture, origin: &str, context: bool) -> (Option<i32>, String, String) {
    let state = f.tmp.path().join("state");
    let records = state.join("hook-origins");
    fs::create_dir_all(&records).expect("mkdir");
    fs::write(records.join("a".repeat(64)), std::process::id().to_string()).expect("record");
    hook_policy(f, GUARD_POLICY);
    let mut command = f.command(&["hook", "dispatch", "--adapter", "claude"]);
    command
        .env("HIVE_STATE_DIR", &state)
        .env("HIVE_HOOK_ORIGIN", origin);
    if !context {
        command.env_remove("HIVE_CONTEXT_DIR");
    }
    let out = run(command, &hook_fixture("claude-edit.json"));
    let text = |b: Vec<u8>| String::from_utf8(b).expect("utf8");
    (out.status.code(), text(out.stdout), text(out.stderr))
}

#[test]
fn hook_dispatch_live_origin_skips_without_context() {
    let f = Fixture::new();
    let got = dispatch_from_origin(&f, &"a".repeat(64), false);
    assert_eq!(got, (Some(0), String::new(), String::new()));
}

#[test]
fn hook_dispatch_forged_origin_runs_policy() {
    let f = Fixture::new();
    let (code, stdout, stderr) = dispatch_from_origin(&f, &"b".repeat(64), true);
    assert_eq!((code, stdout.as_str()), (Some(2), ""), "{stderr}");
    assert!(stderr.contains("the brain plans"), "{stderr}");
}
