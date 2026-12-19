use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::SystemTime;

const ID: &str = "8caa9d62-963a-4d9b-8f13-16b7f10c7b80";
const REMOTE: &str = "git@github.com:example/app-context.git";
const MANIFEST: &str = "schema_version: 2\nproject_id: 8caa9d62-963a-4d9b-8f13-16b7f10c7b80\nproject_key: APP\ncontext:\n  remote: git@github.com:example/app-context.git\n  branch: main\nruntime:\n  minimum_version: 2.0.0\nworkflow:\n  profile: standard\n  policy_ref: policy/PROJECT.md\n";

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

    /// Maps REMOTE to the local bare origin, and points the context's origin at REMOTE.
    fn ssh_origin(&self) {
        let origin = self.tmp.path().join("origin.git");
        let mapping = format!("url.{}.insteadOf", origin.display());
        self.git(self.tmp.path(), &["config", "--global", &mapping, REMOTE]);
        self.git(&self.context, &["remote", "set-url", "origin", REMOTE]);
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
    for hidden in ["read", "write", "delete"] {
        assert!(!help.contains(hidden), "{hidden}: {help}");
    }
}

#[test]
fn g1_help_lists_onboarding_commands() {
    let bin = env!("CARGO_BIN_EXE_hive");
    let top = ok(Command::new(bin).arg("--help").output().expect("run hive"));
    for name in ["init", "setup", "attach", "detach", "doctor"] {
        assert!(top.contains(name), "{name}: {top}");
    }
    let setup = ok(Command::new(bin)
        .args(["setup", "--help"])
        .output()
        .expect("run hive"));
    assert!(setup.contains("--dry-run"), "{setup}");
    let attach = ok(Command::new(bin)
        .args(["attach", "--help"])
        .output()
        .expect("run hive"));
    assert!(attach.contains("claude-code|codex"), "{attach}");
}

#[test]
fn g1_detach_without_agent_detaches_every_agent() {
    let f = Fixture::new();
    let claude = fake_bin(&f, "claude", "2.1.348 (Claude Code)");
    let codex = fake_bin(&f, "codex", "codex-cli 0.178.0");
    let mut attach_claude = f.command(&["attach", "--agent", "claude-code"]);
    attach_claude
        .env("HIVE_STATE_DIR", state(&f))
        .env("CLAUDE_BIN", &claude);
    ok(run(attach_claude, ""));
    let mut attach_codex = f.command(&["attach", "--agent", "codex"]);
    attach_codex
        .env("HIVE_STATE_DIR", state(&f))
        .env("CODEX_BIN", &codex);
    ok(run(attach_codex, ""));
    let mut detach = f.command(&["detach"]);
    detach
        .env("HIVE_STATE_DIR", state(&f))
        .env("CLAUDE_BIN", &claude)
        .env("CODEX_BIN", &codex);
    let out = ok(run(detach, ""));
    assert!(
        out.contains("detached claude: .claude/settings.local.json"),
        "{out}"
    );
    assert!(out.contains("detached codex: .codex/hooks.json"), "{out}");
    assert!(!target(&f, "claude").exists());
    assert!(!target(&f, "codex").exists());
}

#[test]
fn g2_init_then_commit_and_load() {
    let f = Fixture::new();
    let remote = "git@github.com:example/new-context.git";
    let root = f.tmp.path();
    f.git(root, &["init", "-q", "--bare", "-b", "main", "new.git"]);
    let bare = root.join("new.git");
    let mapping = format!("url.{}.insteadOf", bare.display());
    f.git(root, &["config", "--global", &mapping, remote]);
    let init = || {
        let mut command = f.command(&["init", "--project-key", "APP", "--context-remote", remote]);
        command.env_remove("HIVE_CONTEXT_DIR");
        command
    };
    ok(run(init(), ""));
    f.git(&f.app, &["add", ".hive/project.yaml"]);
    f.git(&f.app, &["commit", "-qm", "manifest"]);
    let mut dry_run = f.command(&["setup", "--dry-run"]);
    dry_run.env_remove("HIVE_CONTEXT_DIR");
    let preview = ok(run(dry_run, ""));
    assert!(preview.contains("bundle: "), "{preview}");
    let listed = f.git(&bare, &["ls-tree", "-r", "main", "--name-only"]);
    for path in [
        "AGENTS.md",
        "policy/PROJECT.md",
        "workflows/standard/workflow.yaml",
    ] {
        assert!(listed.lines().any(|line| line == path), "{path}: {listed}");
    }
    let err = fails(run(init(), ""));
    assert!(err.contains(".hive already exists"), "{err}");
}

/// A bare `new.git` behind the returned remote, with one commit on `branch` if given.
fn new_remote(f: &Fixture, branch: Option<&str>) -> (&'static str, PathBuf) {
    let remote = "git@github.com:example/new-context.git";
    let root = f.tmp.path();
    f.git(root, &["init", "-q", "--bare", "-b", "main", "new.git"]);
    let bare = root.join("new.git");
    let mapping = format!("url.{}.insteadOf", bare.display());
    f.git(root, &["config", "--global", &mapping, remote]);
    if let Some(branch) = branch {
        let refspec = format!("HEAD:refs/heads/{branch}");
        let new = bare.to_str().expect("utf8");
        f.git(&f.context, &["push", "-q", new, &refspec]);
    }
    (remote, bare)
}

fn init_at(f: &Fixture, remote: &str, branch: &str) -> (Output, PathBuf) {
    let ctx = f.tmp.path().join("new-context");
    let args = ["init", "--project-key", "APP", "--context-remote", remote];
    let mut command = f.command(&args);
    command
        .args(["--branch", branch])
        .env("HIVE_CONTEXT_DIR", &ctx);
    (run(command, ""), ctx)
}

#[test]
fn init_refuses_a_missing_branch_on_a_non_empty_remote() {
    // HEAD of the bare repo is `main`: unborn after clone when only `dev` exists.
    for existing in ["dev", "main"] {
        let f = Fixture::new();
        let (remote, bare) = new_remote(&f, Some(existing));
        let before = f.git(&bare, &["for-each-ref"]);
        let (out, ctx) = init_at(&f, remote, "other");
        let err = fails(out);
        assert!(err.contains("has no branch other"), "{err}");
        assert!(!ctx.exists());
        assert!(!f.app.join(".hive").exists());
        assert_eq!(f.git(&bare, &["for-each-ref"]), before);
    }
}

#[test]
fn init_checks_out_the_requested_existing_branch() {
    let f = Fixture::new();
    let (remote, bare) = new_remote(&f, Some("dev"));
    let before = f.git(&bare, &["for-each-ref"]);
    let (out, ctx) = init_at(&f, remote, "dev");
    let out = ok(out);
    assert!(out.contains("seed skipped"), "{out}");
    assert_eq!(f.git(&ctx, &["symbolic-ref", "--short", "HEAD"]), "dev");
    assert!(ctx.join("project.md").is_file());
    assert_eq!(f.git(&bare, &["for-each-ref"]), before);
}

#[test]
fn setup_syncs_an_existing_clone_before_trusting_it() {
    let f = Fixture::new();
    f.manifest(MANIFEST);
    f.ssh_origin();
    let state = state(&f);
    let hive = |args: &[&str]| {
        let mut command = Command::new("/usr/bin/setsid");
        command
            .args(["-w", env!("CARGO_BIN_EXE_hive")])
            .args(args)
            .current_dir(&f.app);
        isolated(&mut command, f.tmp.path());
        command
            .env("HIVE_CONTEXT_DIR", &f.context)
            .env("HIVE_STATE_DIR", &state);
        run(command, "")
    };
    let root = f.tmp.path();
    f.git(root, &["clone", "-q", "origin.git", "publisher"]);
    let publisher = root.join("publisher");
    fs::write(publisher.join("project.md"), "published\n").expect("write");
    let identity = ["-c", "user.name=Bob", "-c", "user.email=bob@example.com"];
    let commit = ["-c", "commit.gpgsign=false", "commit", "-qam", "new"];
    f.git(&publisher, &[&identity[..], &commit[..]].concat());
    f.git(&publisher, &["push", "-q", "origin", "main"]);

    let before = tree(root);
    let out = ok(hive(&["setup", "--dry-run"]));
    assert!(out.contains("may be stale"), "{out}");
    assert_eq!(tree(root), before);

    fs::write(f.context.join("stray"), "x").expect("write");
    let err = fails(hive(&["setup"]));
    assert!(err.contains("uncommitted changes"), "{err}");
    fs::remove_file(f.context.join("stray")).expect("remove");

    let err = fails(hive(&["setup"]));
    assert!(err.contains("approval needs a terminal"), "{err}");
    let [origin, local, _] = f.state();
    assert_eq!(local, origin);
}

#[test]
fn g3_setup_without_tty_refuses() {
    let f = Fixture::new();
    f.manifest(MANIFEST);
    f.ssh_origin();
    let state = f.tmp.path().join("state");
    let mut command = Command::new("/usr/bin/setsid");
    command
        .args(["-w", env!("CARGO_BIN_EXE_hive"), "setup"])
        .current_dir(&f.app);
    isolated(&mut command, f.tmp.path());
    command
        .env("HIVE_CONTEXT_DIR", &f.context)
        .env("HIVE_STATE_DIR", &state);
    let err = fails(run(command, ""));
    assert!(err.contains("approval needs a terminal"), "{err}");
    assert!(!state.join("trust").exists());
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

#[test]
fn write_and_delete_without_manifest_need_no_state_dir() {
    let f = Fixture::new();
    f.git(&f.context, &["config", "user.name", "Bob"]);
    f.git(&f.context, &["config", "user.email", "bob@example.com"]);
    for args in [
        &["write", "b.md", "--message", "m"][..],
        &["delete", "b.md", "--message", "m"][..],
    ] {
        let mut command = f.command(args);
        command.env_remove("HOME").env_remove("HIVE_STATE_DIR");
        ok(run(command, "x"));
    }
}

#[test]
fn read_json_reports_commit_and_stale() {
    let f = Fixture::new();
    let read = || ok(f.hive(&["read", "--json", "project.md"], ""));
    let json = |out: String| serde_json::from_str::<serde_json::Value>(&out).expect("json");
    let [tip, ..] = f.state();
    let online = json(read());
    assert_eq!(online["content"], "seed\n");
    assert_eq!(online["version"].as_str().map(str::len), Some(64));
    assert_eq!(online["commit"], tip.as_str());
    assert_eq!(
        (&online["shared"], &online["stale"]),
        (&true.into(), &false.into())
    );
    assert_eq!(ok(f.hive(&["read", "project.md"], "")), "seed\n");

    let root = f.tmp.path();
    f.git(root, &["clone", "-q", "origin.git", "publisher"]);
    let publisher = root.join("publisher");
    fs::write(publisher.join("project.md"), "published\n").expect("write");
    let identity = ["-c", "user.name=Bob", "-c", "user.email=bob@example.com"];
    let commit = ["-c", "commit.gpgsign=false", "commit", "-qam", "new"];
    f.git(&publisher, &[&identity[..], &commit[..]].concat());
    f.git(&publisher, &["push", "-q", "origin", "main"]);
    fs::rename(root.join("origin.git"), root.join("origin.gone")).expect("move");

    let offline = json(read());
    assert_eq!(offline["content"], "seed\n");
    assert_eq!(offline["commit"], tip.as_str());
    assert_eq!(offline["stale"], true);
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

const LINT: &str = r#"schema_version: 1
id: "lint"
executable: "/usr/bin/printf"
argv: ["{\"decision\":\"allow\"}"]
timeout_seconds: 5
max_output_bytes: 4096
allowed_stages: []
env: ["PATH"]
"#;

/// Writes the receipt `hive setup` writes after approval. The hash is the `bundle:` line of
/// `setup --dry-run`.
fn trust(f: &Fixture, state: &Path) {
    let preview = ok(with_state(f, &["setup", "--dry-run"], "", state));
    let hash = field(&preview, "bundle");
    let dir = state.join("trust");
    fs::create_dir_all(&dir).expect("mkdir");
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).expect("chmod");
    let text = format!(
        "{{\"project_id\":\"{ID}\",\"context_remote\":\"{REMOTE}\",\"context_branch\":\"main\",\"bundle_hash\":\"{hash}\"}}"
    );
    let receipt = dir.join(format!("{ID}.json"));
    fs::write(&receipt, text).expect("receipt");
    fs::set_permissions(&receipt, fs::Permissions::from_mode(0o600)).expect("chmod");
}

fn with_state(f: &Fixture, args: &[&str], stdin: &str, state: &Path) -> Output {
    let mut command = f.command(args);
    command.env("HIVE_STATE_DIR", state);
    run(command, stdin)
}

#[test]
fn g4_consumers_need_the_receipt() {
    let f = Fixture::new();
    f.manifest(MANIFEST);
    let state = state(&f);
    hook_policy(&f, ADVISORY_POLICY);
    fs::create_dir_all(f.context.join("commands")).expect("mkdir");
    fs::write(f.context.join("commands/lint.yaml"), LINT).expect("command");
    // write refuses a dirty context, so the bundle is committed before anything is trusted.
    f.git(&f.context, &["add", "-A"]);
    let identity = ["-c", "user.name=Bob", "-c", "user.email=bob@example.com"];
    let commit = ["-c", "commit.gpgsign=false", "commit", "-qm", "hooks"];
    f.git(&f.context, &[&identity[..], &commit[..]].concat());
    // A verdict is cached per tool_use_id, so each call gets its own id.
    let hook = |f: &Fixture, id: &str| {
        let mut command = f.command(&["hook", "dispatch", "--adapter", "claude"]);
        command.env("HIVE_STATE_DIR", &state);
        let payload = hook_fixture("claude-edit.json").replace("toolu_02", id);
        let out = run(command, &payload);
        String::from_utf8(out.stdout).expect("utf8")
    };

    let refused = fails(with_state(
        &f,
        &["write", "b.md", "--message", "m"],
        "x",
        &state,
    ));
    assert!(refused.contains("trust receipt required"), "{refused}");
    let out = with_state(&f, &["run", "status", "T-1"], "", &state);
    assert!(!out.status.success(), "{out:?}");
    let stderr = String::from_utf8(out.stderr).expect("utf8");
    assert!(stderr.contains("trust receipt required"), "{stderr}");
    let stdout = hook(&f, "toolu_refused");
    assert!(stdout.contains("trust receipt required"), "{stdout}");

    trust(&f, &state);

    ok(with_state(
        &f,
        &["write", "b.md", "--message", "m"],
        "x",
        &state,
    ));
    let out = with_state(&f, &["run", "status", "T-1"], "", &state);
    let stderr = String::from_utf8(out.stderr).expect("utf8");
    assert!(!stderr.contains("trust receipt"), "{stderr}");
    let stdout = hook(&f, "toolu_trusted");
    assert!(!stdout.contains("trust receipt required"), "{stdout}");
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

// HIVE-044 `hive attach|detach`. HOME is the temp dir and the provider binary is always a fake.

/// Written by a child shell so this process never holds a write fd on the script (ETXTBSY).
fn fake_bin(f: &Fixture, name: &str, output: &str) -> PathBuf {
    let path = f.tmp.path().join(name);
    let script = format!("#!/bin/sh\nprintf '%s\\n' '{output}'\n");
    let status = Command::new("/bin/sh")
        .args(["-c", "printf %s \"$2\" > \"$1\" && chmod 755 \"$1\"", "sh"])
        .arg(&path)
        .arg(script)
        .status()
        .expect("write fake bin");
    assert!(status.success());
    path
}

fn state(f: &Fixture) -> PathBuf {
    f.tmp.path().join("state")
}

fn attach(f: &Fixture, verb: &str, agent: &str, bin: &Path) -> Output {
    let bin_env = match agent {
        "claude" => "CLAUDE_BIN",
        _ => "CODEX_BIN",
    };
    let mut command = f.command(&[verb, "--agent", agent]);
    command.env("HIVE_STATE_DIR", state(f)).env(bin_env, bin);
    run(command, "")
}

fn rel(agent: &str) -> &'static str {
    match agent {
        "claude" => ".claude/settings.local.json",
        _ => ".codex/hooks.json",
    }
}

fn target(f: &Fixture, agent: &str) -> PathBuf {
    f.app.join(rel(agent))
}

/// Bytes and mtime, `None` when there is no readable file.
fn snap(p: &Path) -> Option<(Vec<u8>, SystemTime)> {
    let bytes = fs::read(p).ok()?;
    let mtime = fs::metadata(p).and_then(|m| m.modified()).expect("mtime");
    Some((bytes, mtime))
}

fn put(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    fs::write(path, text).expect("write");
}

/// Asserts `after` is `before` plus one contiguous block, and returns that block.
fn single_insertion(before: &str, after: &str) -> String {
    let (a, b) = (before.as_bytes(), after.as_bytes());
    let p = a.iter().zip(b).take_while(|(x, y)| x == y).count();
    let s = a[p..]
        .iter()
        .rev()
        .zip(b[p..].iter().rev())
        .take_while(|(x, y)| x == y)
        .count();
    assert_eq!(p + s, a.len(), "not one insertion: {before:?} -> {after:?}");
    after[p..after.len() - s].into()
}

#[test]
fn attach_round_trip_byte_identical() {
    let fixtures = [
        None,
        Some("{}\n"),
        Some("{\n\t\"model\": \"sonnet\"\n}\n"),
        Some(
            "{\r\n  \"model\": \"sonnet\",\r\n  \"hooks\": {\r\n    \"PreToolUse\": [\r\n      { \"matcher\": \"Bash\", \"hooks\": [ { \"type\": \"command\", \"command\": \"my-lint\" } ] }\r\n    ],\r\n    \"PostToolUse\": []\r\n  },\r\n  \"after\": true\r\n}\r\n",
        ),
        Some(r#"{"hooks"  :{ "PreToolUse":[  ]   } ,"z":[1,2]}"#),
        Some("{ \"hooks\": {} }\n"),
    ];
    for (agent, version) in [
        ("claude", "2.1.348 (Claude Code)"),
        ("codex", "codex-cli 0.178.0"),
    ] {
        for (n, original) in fixtures.iter().enumerate() {
            let at = format!("{agent} F{}", n + 1);
            let f = Fixture::new();
            let bin = fake_bin(&f, "provider", version);
            let path = target(&f, agent);
            if let Some(text) = original {
                put(&path, text);
            }

            let out = ok(attach(&f, "attach", agent, &bin));
            let first = format!("attached {agent}: {}\n", rel(agent));
            assert!(out.starts_with(&first), "{at}: {out}");
            let now = fs::read_to_string(&path).expect("attached file");
            let added = single_insertion(original.unwrap_or(""), &now);
            let command = format!("hook dispatch --adapter {agent} --context");
            assert!(added.contains(&command), "{at}: {added}");

            let before = snap(&path);
            let out = ok(attach(&f, "attach", agent, &bin));
            assert!(out.starts_with("already attached"), "{at}: {out}");
            assert_eq!(snap(&path), before, "{at}");

            let out = ok(attach(&f, "detach", agent, &bin));
            assert_eq!(out, format!("detached {agent}: {}\n", rel(agent)), "{at}");
            let restored = fs::read(&path).ok();
            assert_eq!(
                restored.as_deref(),
                original.map(str::as_bytes),
                "{at}: detach"
            );

            let before = snap(&path);
            let out = ok(attach(&f, "detach", agent, &bin));
            assert_eq!(out, format!("nothing to detach for {agent}\n"), "{at}");
            assert_eq!(snap(&path), before, "{at}");
        }
    }
}

/// No attach record was written anywhere under the state dir.
fn no_sidecar(dir: &Path) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return true;
    };
    entries.flatten().all(|entry| {
        let path = entry.path();
        if path.is_dir() {
            return no_sidecar(&path);
        }
        !entry
            .file_name()
            .to_string_lossy()
            .ends_with(".attached.json")
    })
}

/// `attach` exits 1 with `stderr` and leaves the target alone.
fn refuses(f: &Fixture, agent: &str, stderr: &str, at: &str) {
    let bin = fake_bin(f, "provider", "2.1.348 (Claude Code)");
    let path = target(f, agent);
    let before = snap(&path);
    let got = fails(attach(f, "attach", agent, &bin));
    assert_eq!(got, format!("{stderr}\n"), "{at}");
    assert_eq!(snap(&path), before, "{at}");
    assert!(no_sidecar(&state(f)), "{at}: sidecar written");
}

#[cfg(unix)]
#[test]
fn ambiguous_fixtures_refuse_unchanged() {
    let claude = rel("claude");
    let entry = |event: &str, command: &str| {
        serde_json::json!({"hooks": {event: [{"matcher": "Bash", "hooks": [
            {"type": "command", "command": command}
        ]}]}})
        .to_string()
    };
    let foreign = "a hook names Hive but is not Hive's; fix or remove it, then retry";
    let shape = "hooks must be an object and PreToolUse an array";
    let env = "env X=1 hive hook dispatch --adapter claude";
    let other = "'/other/hive' hook dispatch --adapter claude --context '/x'";
    for (name, fixture, error) in [
        ("A1", entry("PreToolUse", env), foreign),
        ("A2", entry("PreToolUse", other), foreign),
        ("A3", entry("PostToolUse", env), foreign),
        ("A4", r#"{"hooks":{},"hooks":{}}"#.into(), "duplicate key"),
        ("A5", r#"{"hooks":[]}"#.into(), shape),
        ("A6", r#"{"hooks":{"PreToolUse":{}}}"#.into(), shape),
        ("A7 open", "{".into(), "not a JSON object"),
        ("A7 array", "[]".into(), "not a JSON object"),
    ] {
        let f = Fixture::new();
        put(&target(&f, "claude"), &fixture);
        refuses(&f, "claude", &format!("{claude}: {error}"), name);
    }

    let not_regular = format!("{claude}: symlink or not a regular file");
    let f = Fixture::new();
    let real = f.app.join("real.json");
    put(&real, "{}");
    let link = target(&f, "claude");
    fs::create_dir_all(link.parent().expect("parent")).expect("mkdir");
    std::os::unix::fs::symlink(&real, &link).expect("symlink");
    let before = snap(&real);
    refuses(&f, "claude", &not_regular, "A8 symlink");
    assert_eq!(snap(&real), before);
    assert!(link.is_symlink());

    let f = Fixture::new();
    fs::create_dir_all(target(&f, "claude")).expect("mkdir");
    refuses(&f, "claude", &not_regular, "A8 directory");
    assert!(target(&f, "claude").is_dir());

    let f = Fixture::new();
    put(
        &f.app.join(".codex/config.toml"),
        "[hooks]\n[[hooks.PreToolUse]]\nmatcher = \"Bash\"\n[[hooks.PreToolUse.hooks]]\ncommand = \"hive hook dispatch --adapter codex\"\n",
    );
    let error = ".codex/config.toml: names a Hive hook; move it to .codex/hooks.json or remove it, then retry";
    refuses(&f, "codex", error, "A9");
    assert!(!target(&f, "codex").exists());

    let f = Fixture::new();
    let real = f.app.join("real.toml");
    put(&real, "command = \"hive hook dispatch --adapter codex\"\n");
    let link = f.app.join(".codex/config.toml");
    fs::create_dir_all(link.parent().expect("parent")).expect("mkdir");
    std::os::unix::fs::symlink(&real, &link).expect("symlink");
    refuses(&f, "codex", error, "A9 symlink");
    assert!(!target(&f, "codex").exists());

    let f = Fixture::new();
    put(&target(&f, "claude"), &" ".repeat((1 << 20) + 1));
    refuses(
        &f,
        "claude",
        &format!("{claude}: too large"),
        "A10 too large",
    );

    let f = Fixture::new();
    put(&target(&f, "claude"), "");
    fs::write(target(&f, "claude"), b"{\"\xff\":1}").expect("write");
    let error = format!("{claude}: not a JSON object");
    refuses(&f, "claude", &error, "A11 invalid UTF-8");

    let f = Fixture::new();
    let outside = f.tmp.path().join("outside");
    put(&outside.join("settings.local.json"), "{}");
    std::os::unix::fs::symlink(&outside, f.app.join(".claude")).expect("symlink");
    let error = format!("{claude}: cannot read or write");
    refuses(&f, "claude", &error, "A12 directory outside the repo");
    assert_eq!(fs::read_dir(&outside).expect("read_dir").count(), 1);

    let f = Fixture::new();
    let missing = f.app.join("missing.json");
    let link = target(&f, "claude");
    fs::create_dir_all(link.parent().expect("parent")).expect("mkdir");
    std::os::unix::fs::symlink(&missing, &link).expect("symlink");
    refuses(&f, "claude", &not_regular, "A13 dangling");
    assert!(link.is_symlink() && !missing.exists());
}

#[test]
fn legacy_and_shared_entries() {
    let matcher = "Edit|Write|NotebookEdit|MultiEdit|Bash|PowerShell|Monitor";
    let lint = serde_json::json!({"type": "command", "command": "my-lint"});
    let group =
        |hooks: &[&serde_json::Value]| serde_json::json!({"matcher": matcher, "hooks": hooks});
    let file = |groups: &[serde_json::Value]| serde_json::json!({"hooks": {"PreToolUse": groups}});
    for case in ["L1", "L2", "L3"] {
        let f = Fixture::new();
        let bin = fake_bin(&f, "provider", "2.1.348 (Claude Code)");
        let legacy = serde_json::json!({"type": "command", "onFailure": "block", "command": format!(
            "node '{}/.hive/bin/guard.mjs' claude hands-careful,hands-mechanical",
            f.tmp.path().display()
        )});
        let (groups, kept) = match case {
            "L1" => (vec![group(&[&legacy])], vec![]),
            "L2" => (vec![group(&[&lint, &legacy])], vec![group(&[&lint])]),
            _ => (vec![group(&[&legacy]), group(&[&legacy])], vec![]),
        };
        let path = target(&f, "claude");
        put(&path, &file(&groups).to_string());
        let json = || -> serde_json::Value {
            serde_json::from_str(&fs::read_to_string(&path).expect("read")).expect("json")
        };

        ok(attach(&f, "attach", "claude", &bin));
        let text = fs::read_to_string(&path).expect("read");
        assert!(!text.contains("guard.mjs"), "{case}: {text}");
        assert_eq!(text.matches("hook dispatch").count(), 1, "{case}: {text}");
        let now = json();
        let now = now["hooks"]["PreToolUse"].as_array().expect("groups");
        assert_eq!(now.len(), kept.len() + 1, "{case}: {text}");
        assert_eq!(now[..kept.len()], kept[..], "{case}: {text}");

        ok(attach(&f, "detach", "claude", &bin));
        assert_eq!(json(), file(&kept), "{case}");
    }
}

#[test]
fn user_guard_skips_claude() {
    let f = Fixture::new();
    let bin = fake_bin(&f, "provider", "2.1.348 (Claude Code)");
    put(
        &f.tmp.path().join(".claude/settings.json"),
        r#"{"hooks":{"PreToolUse":[{"matcher":"Edit","hooks":[{"type":"command","command":"my-guard.sh"}]}]}}"#,
    );
    let out = ok(attach(&f, "attach", "claude", &bin));
    assert_eq!(
        out,
        "Claude: your own guard is active; Hive guard not added\n"
    );
    assert!(!target(&f, "claude").exists());
}

#[test]
fn attach_version_output() {
    let attached = |agent: &str, version: &str| {
        let f = Fixture::new();
        let bin = fake_bin(&f, "provider", version);
        let out = ok(attach(&f, "attach", agent, &bin));
        let file = fs::read_to_string(target(&f, agent)).expect("read");
        (out, file)
    };

    let (out, file) = attached("claude", "nonsense");
    for line in [
        "Claude Code unknown: unverified; the hook is not advertised as blocking",
        "Claude Code unknown: below 2.1.295 or unknown, so the guard fails open if it crashes or times out",
    ] {
        assert!(out.contains(line), "{out}");
    }
    assert!(!file.contains("onFailure"), "{file}");

    let (out, file) = attached("claude", "2.1.348 (Claude Code)");
    assert!(
        out.contains(
            "Claude Code 2.1.348: PreToolUse blocking verified (docs/hook-capabilities.md)"
        ),
        "{out}"
    );
    assert!(file.contains("onFailure"), "{file}");

    let (out, _) = attached("codex", "codex-cli 0.178.0");
    assert!(
        out.contains("Codex: run /hooks once in this project to trust the Hive guard"),
        "{out}"
    );
}

#[test]
fn attach_keeps_on_failure_when_version_unreadable() {
    let f = Fixture::new();
    let good = fake_bin(&f, "good", "2.1.348 (Claude Code)");
    let garbage = fake_bin(&f, "garbage", "nonsense");
    let old = fake_bin(&f, "old", "2.1.289 (Claude Code)");
    let file = || fs::read_to_string(target(&f, "claude")).expect("read");

    ok(attach(&f, "attach", "claude", &good));
    let out = ok(attach(&f, "attach", "claude", &garbage));
    assert!(file().contains("onFailure"), "{}", file());
    assert!(out.contains("kept onFailure: block"), "{out}");
    assert!(!out.contains("fails open"), "{out}");

    let out = ok(attach(&f, "attach", "claude", &old));
    assert!(!file().contains("onFailure"), "{}", file());
    assert!(!out.contains("kept onFailure"), "{out}");
    // Nothing to keep once it is gone.
    let out = ok(attach(&f, "attach", "claude", &garbage));
    assert!(!file().contains("onFailure"), "{}", file());
    assert!(!out.contains("kept onFailure"), "{out}");
}

#[test]
fn detach_ignores_unscannable_codex_config() {
    for case in ["dangling", "directory"] {
        let f = Fixture::new();
        let bin = fake_bin(&f, "provider", "codex-cli 0.178.0");
        ok(attach(&f, "attach", "codex", &bin));
        let config = f.app.join(".codex/config.toml");
        match case {
            "dangling" => std::os::unix::fs::symlink(f.app.join("gone"), &config).expect("symlink"),
            _ => fs::create_dir(&config).expect("mkdir"),
        }
        let out = attach(&f, "attach", "codex", &bin);
        assert!(!out.status.success(), "{case}: attach must refuse");

        let out = ok(attach(&f, "detach", "codex", &bin));
        assert!(out.contains("detached codex"), "{case}: {out}");
        assert!(
            out.contains("warning: .codex/config.toml") && out.contains("not scanned"),
            "{case}: {out}"
        );
        assert!(!target(&f, "codex").exists(), "{case}");
    }

    let f = Fixture::new();
    let bin = fake_bin(&f, "provider", "codex-cli 0.178.0");
    ok(attach(&f, "attach", "codex", &bin));
    put(
        &f.app.join(".codex/config.toml"),
        "command = \"hive hook dispatch --adapter codex\"\n",
    );
    let out = attach(&f, "detach", "codex", &bin);
    assert!(
        !out.status.success(),
        "a readable Hive command still refuses"
    );
    assert!(target(&f, "codex").exists());
}

/// Every `*.orig` backup under `dir`.
fn orig_files(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .flat_map(|entry| {
            let path = entry.path();
            if path.is_dir() {
                return orig_files(&path);
            }
            match path.to_string_lossy().ends_with(".orig") {
                true => vec![path],
                false => Vec::new(),
            }
        })
        .collect()
}

/// Any `*.orig` or `.hive-` leftover in the app tree, `.git` excluded.
fn app_leftovers(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .flat_map(|entry| {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            if name == ".git" {
                return Vec::new();
            }
            let mut found = match name.ends_with(".orig") || name.contains(".hive-") {
                true => vec![path.clone()],
                false => Vec::new(),
            };
            if path.is_dir() {
                found.extend(app_leftovers(&path));
            }
            found
        })
        .collect()
}

const F4: &str = "{\r\n  \"model\": \"sonnet\",\r\n  \"hooks\": {\r\n    \"PreToolUse\": [\r\n      { \"matcher\": \"Bash\", \"hooks\": [ { \"type\": \"command\", \"command\": \"my-lint\" } ] }\r\n    ],\r\n    \"PostToolUse\": []\r\n  },\r\n  \"after\": true\r\n}\r\n";

#[cfg(unix)]
#[test]
fn attach_backs_up_original() {
    let fixtures = [
        "{}\n",
        "{\n\t\"model\": \"sonnet\"\n}\n",
        F4,
        r#"{"hooks"  :{ "PreToolUse":[  ]   } ,"z":[1,2]}"#,
        "{ \"hooks\": {} }\n",
    ];
    for (agent, version) in [
        ("claude", "2.1.348 (Claude Code)"),
        ("codex", "codex-cli 0.178.0"),
    ] {
        for (n, original) in fixtures.iter().enumerate() {
            let at = format!("{agent} F{}", n + 2);
            let f = Fixture::new();
            let bin = fake_bin(&f, "provider", version);
            put(&target(&f, agent), original);

            let out = ok(attach(&f, "attach", agent, &bin));
            let backups = orig_files(&state(&f).join("attach"));
            assert_eq!(backups.len(), 1, "{at}");
            assert_eq!(
                fs::read_to_string(&backups[0]).expect("backup"),
                *original,
                "{at}"
            );
            assert!(
                out.lines().any(|l| l.starts_with("backup: attach/")),
                "{at}: {out}"
            );
            assert!(!out.contains("/tmp"), "{at}: {out}");

            ok(attach(&f, "attach", agent, &bin));
            assert_eq!(
                orig_files(&state(&f).join("attach")).len(),
                1,
                "{at}: repeat"
            );
        }
    }
}

#[cfg(unix)]
#[test]
fn detach_after_user_edit_keeps_edit() {
    let f = Fixture::new();
    let bin = fake_bin(&f, "provider", "2.1.348 (Claude Code)");
    let path = target(&f, "claude");
    put(&path, F4);
    ok(attach(&f, "attach", "claude", &bin));

    let now = fs::read_to_string(&path).expect("read");
    put(&path, &now.replacen('{', "{\"user\": 1, ", 1));
    ok(attach(&f, "detach", "claude", &bin));

    let want = F4.replacen('{', "{\"user\": 1, ", 1);
    assert_eq!(fs::read_to_string(&path).expect("read"), want);
}

#[cfg(unix)]
#[test]
fn no_hive_files_in_app_repo() {
    for original in [None, Some(F4)] {
        let f = Fixture::new();
        let bin = fake_bin(&f, "provider", "2.1.348 (Claude Code)");
        if let Some(text) = original {
            put(&target(&f, "claude"), text);
        }
        ok(attach(&f, "attach", "claude", &bin));
        ok(attach(&f, "detach", "claude", &bin));
        let leftovers = app_leftovers(&f.app);
        assert!(leftovers.is_empty(), "{leftovers:?}");
    }
}

/// Path to bytes (link target for a symlink) and mode, for everything under `root`.
fn tree(root: &Path) -> BTreeMap<PathBuf, (Vec<u8>, u32)> {
    let mut found = BTreeMap::new();
    for entry in fs::read_dir(root).expect("read dir") {
        let path = entry.expect("entry").path();
        let meta = fs::symlink_metadata(&path).expect("metadata");
        let bytes = if meta.is_symlink() {
            let link = fs::read_link(&path).expect("link");
            link.into_os_string().into_encoded_bytes()
        } else if meta.is_dir() {
            found.extend(tree(&path));
            Vec::new()
        } else {
            fs::read(&path).expect("read")
        };
        found.insert(path, (bytes, meta.permissions().mode()));
    }
    found
}

#[test]
fn g5_setup_preserves_and_previews() {
    let f = Fixture::new();
    f.manifest(MANIFEST);
    f.git(&f.app, &["add", ".hive/project.yaml"]);
    f.git(&f.app, &["commit", "-qm", "manifest"]);
    let claude_text = r#"{"permissions":{"allow":["Bash(ls)"]},"hooks":{"PreToolUse":[{"matcher":"Bash","hooks":[{"type":"command","command":"my-lint"}]}]}}"#;
    let codex_text = "{\n  \"hooks\": {\n    \"PreToolUse\": [ { \"matcher\": \"Bash\", \"hooks\": [ { \"type\": \"command\", \"command\": \"mine\" } ] } ]\n  }\n}\n";
    let home_text = "{ \"model\": \"sonnet\" }\n";
    let home_settings = f.tmp.path().join(".claude/settings.json");
    put(&target(&f, "claude"), claude_text);
    put(&target(&f, "codex"), codex_text);
    put(&home_settings, home_text);
    f.ssh_origin();
    let state = state(&f);
    let dry_run = || {
        let mut command = f.command(&["setup", "--dry-run"]);
        command
            .env_remove("HIVE_CONTEXT_DIR")
            .env("HIVE_STATE_DIR", &state);
        ok(run(command, ""))
    };
    let setup = || {
        let mut command = Command::new("/usr/bin/setsid");
        command
            .args(["-w", env!("CARGO_BIN_EXE_hive"), "setup"])
            .current_dir(&f.app);
        isolated(&mut command, f.tmp.path());
        command.env("HIVE_STATE_DIR", &state);
        run(command, "")
    };
    let clone = f.tmp.path().join(".hive/contexts").join(ID);

    let before = tree(f.tmp.path());
    let out = dry_run();
    assert!(out.contains("would clone"), "{out}");
    assert_eq!(tree(f.tmp.path()), before);

    let err = fails(setup());
    assert!(err.contains("approval needs a terminal"), "{err}");
    assert!(clone.join(".git").is_dir());
    assert!(!state.join("trust").exists());

    let before = tree(f.tmp.path());
    let out = dry_run();
    for want in [
        "bundle: ",
        "would exclude /.claude/settings.local.json",
        "trust: would ask for approval",
    ] {
        assert!(out.contains(want), "{want}: {out}");
    }
    assert_eq!(tree(f.tmp.path()), before);

    trust(&f, &state);
    let out = ok(setup());
    assert!(out.contains("trust: reused"), "{out}");
    assert!(
        out.contains("excluded /.claude/settings.local.json"),
        "{out}"
    );

    let claude = fake_bin(&f, "claude", "2.1.348 (Claude Code)");
    let codex = fake_bin(&f, "codex", "codex-cli 0.178.0");
    let hive = |args: &[&str]| {
        let mut command = f.command(args);
        command
            .env_remove("HIVE_CONTEXT_DIR")
            .env("HIVE_STATE_DIR", &state)
            .env("CLAUDE_BIN", &claude)
            .env("CODEX_BIN", &codex);
        ok(run(command, ""))
    };
    hive(&["attach", "--agent", "claude-code"]);
    hive(&["attach", "--agent", "codex"]);
    assert_ne!(
        fs::read_to_string(target(&f, "claude")).expect("read"),
        claude_text
    );
    assert_eq!(f.git(&f.app, &["status", "--porcelain"]), "");

    hive(&["detach"]);
    for (path, want) in [
        (target(&f, "claude"), claude_text),
        (target(&f, "codex"), codex_text),
        (home_settings.clone(), home_text),
    ] {
        assert_eq!(fs::read_to_string(&path).expect("read"), want, "{path:?}");
    }
}

#[test]
fn g6_doctor_names_missing_codex() {
    let f = Fixture::new();
    f.manifest(MANIFEST);
    f.git(&f.app, &["add", ".hive/project.yaml"]);
    f.git(&f.app, &["commit", "-qm", "manifest"]);
    f.ssh_origin();
    let state = state(&f);
    let mut command = Command::new("/usr/bin/setsid");
    command
        .args(["-w", env!("CARGO_BIN_EXE_hive"), "setup"])
        .current_dir(&f.app);
    isolated(&mut command, f.tmp.path());
    command.env("HIVE_STATE_DIR", &state);
    fails(run(command, ""));
    trust(&f, &state);

    let bin = f.tmp.path().join("bin");
    fs::create_dir_all(&bin).expect("mkdir");
    let git = Command::new("which")
        .arg("git")
        .output()
        .expect("which git");
    let git = PathBuf::from(String::from_utf8(git.stdout).expect("utf8").trim());
    std::os::unix::fs::symlink(git, bin.join("git")).expect("symlink git");
    std::os::unix::fs::symlink("/bin/sh", bin.join("sh")).expect("symlink sh");
    // HIVE-032: onboarding runs on this PATH, which has no FUSE helper.
    assert!(!bin.join("fusermount3").exists());
    fake_bin(&f, "bin/claude", "2.1.348 (Claude Code)");
    let doctor = || {
        let mut command = f.command(&["doctor"]);
        command
            .env("HIVE_STATE_DIR", &state)
            .env("PATH", &bin)
            .env_remove("CLAUDE_BIN")
            .env_remove("CODEX_BIN");
        run(command, "")
    };

    let out = doctor();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let stdout = String::from_utf8(out.stdout).expect("utf8");
    for want in ["missing Codex", "ok trust", "Claude Code 2.1.348"] {
        assert!(stdout.contains(want), "{want}: {stdout}");
    }

    fake_bin(&f, "bin/codex", "codex-cli 0.178.0");
    let out = doctor();
    assert!(out.status.success(), "{out:?}");
}

#[test]
fn g8_onboarding_without_node() {
    let f = Fixture::new();
    let root = f.tmp.path();
    let remote = "git@github.com:example/new-context.git";
    f.git(root, &["init", "-q", "--bare", "-b", "main", "new.git"]);
    let mapping = format!("url.{}.insteadOf", root.join("new.git").display());
    f.git(root, &["config", "--global", &mapping, remote]);

    let bin = root.join("bin");
    fs::create_dir_all(&bin).expect("mkdir");
    let git = Command::new("which")
        .arg("git")
        .output()
        .expect("which git");
    let git = PathBuf::from(String::from_utf8(git.stdout).expect("utf8").trim());
    std::os::unix::fs::symlink(git, bin.join("git")).expect("symlink git");
    std::os::unix::fs::symlink("/bin/sh", bin.join("sh")).expect("symlink sh");
    fake_bin(&f, "bin/claude", "2.1.348 (Claude Code)");
    fake_bin(&f, "bin/codex", "codex-cli 0.178.0");
    let hive = |dir: &Path, args: &[&str]| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_hive"));
        command.args(args).current_dir(dir).env("PATH", &bin);
        isolated(&mut command, root);
        command
    };

    let app = f.app.clone();
    ok(run(
        hive(
            &app,
            &["init", "--project-key", "APP", "--context-remote", remote],
        ),
        "",
    ));
    f.git(&app, &["add", ".hive/project.yaml"]);
    f.git(&app, &["commit", "-qm", "manifest"]);

    let clone = root.join("b");
    f.git(root, &["clone", "-q", app.to_str().expect("utf8"), "b"]);
    let call = format!("{} setup", env!("CARGO_BIN_EXE_hive"));
    let mut setup = Command::new("/usr/bin/script");
    setup
        .args(["-qec", call.as_str(), "/dev/null"])
        .current_dir(&clone)
        .env("PATH", &bin)
        .env("SHELL", "/bin/sh");
    isolated(&mut setup, root);
    let out = ok(run(setup, "yes\n"));
    assert!(out.contains("trust: approved"), "{out}");

    ok(run(hive(&clone, &["attach", "--agent", "codex"]), ""));
    ok(run(hive(&clone, &["doctor"]), ""));
    ok(run(hive(&clone, &["detach"]), ""));
    assert_eq!(f.git(&clone, &["status", "--porcelain"]), "");
}

#[test]
fn g1_mount_without_experimental_spawns_and_creates_nothing() {
    let f = Fixture::new();
    let (bin, runtime, mnt) = fake_fuse(&f);
    let before = tree(f.tmp.path());
    let mut command = f.command(&["mount", "--mcpfs-src", "."]);
    command
        .arg(&mnt)
        .env("PATH", &bin)
        .env("XDG_RUNTIME_DIR", &runtime);
    let err = fails(run(command, ""));
    assert!(err.contains("--experimental"), "{err}");
    assert_eq!(tree(f.tmp.path()), before);
}

#[test]
fn g6_mount_without_fuse_spawns_and_records_nothing() {
    let f = Fixture::new();
    let (bin, runtime, mnt) = fake_fuse(&f);
    // No fusermount3; the marker script now stands in for the mcpfs build.
    fs::rename(bin.join("fusermount3"), bin.join("cargo")).expect("rename");
    let before = tree(f.tmp.path());
    let mut command = f.command(&["mount", "--experimental", "--mcpfs-src", "."]);
    command
        .arg(&mnt)
        .env("PATH", &bin)
        .env("XDG_RUNTIME_DIR", &runtime);
    let err = fails(run(command, ""));
    assert!(
        err.contains("cannot open /dev/fuse") || err.contains("fusermount3 is not on PATH"),
        "{err}"
    );
    assert_eq!(tree(f.tmp.path()), before);
    assert!(!runtime.join("hive").exists());
}

#[test]
fn g6_unmount_refusals_never_call_fusermount3() {
    let f = Fixture::new();
    let (bin, runtime, mnt) = fake_fuse(&f);
    let unmount = |target: &Path| {
        let mut command = f.command(&["unmount"]);
        command
            .arg(target)
            .env("PATH", &bin)
            .env("XDG_RUNTIME_DIR", &runtime);
        fails(run(command, ""))
    };
    // A plain directory, then a system mount that hive did not make.
    for target in [mnt.as_path(), Path::new("/proc")] {
        let err = unmount(target);
        assert!(err.contains("not a mount that"), "{err}");
    }
    // A stale record: the mount it names is gone.
    let real = mnt.canonicalize().expect("canonical");
    let records = runtime.join("hive/mounts");
    fs::create_dir_all(&records).expect("mkdir");
    let hash = <sha2::Sha256 as sha2::Digest>::digest(real.as_os_str().as_encoded_bytes());
    let hex: String = hash.iter().map(|byte| format!("{byte:02x}")).collect();
    let name = format!("{hex}.json");
    let record = serde_json::json!({"v": 1, "target": real, "mount_id": 1});
    fs::write(records.join(name), record.to_string()).expect("record");
    let err = unmount(&mnt);
    assert!(err.contains("not a mount that"), "{err}");
    assert!(!f.tmp.path().join("called").exists());
}

/// A PATH whose fusermount3 leaves a `called` marker, a runtime dir and an empty mountpoint.
fn fake_fuse(f: &Fixture) -> (PathBuf, PathBuf, PathBuf) {
    let root = f.tmp.path();
    let [bin, runtime, mnt] = ["bin", "runtime", "mnt"].map(|name| root.join(name));
    for dir in [&bin, &runtime, &mnt] {
        fs::create_dir(dir).expect("mkdir");
    }
    let called = root.join("called");
    let script = format!("#!/bin/sh\n: > '{}'\n", called.display());
    let status = Command::new("/bin/sh")
        .args(["-c", "printf %s \"$2\" > \"$1\" && chmod 755 \"$1\"", "sh"])
        .arg(bin.join("fusermount3"))
        .arg(script)
        .status()
        .expect("write script");
    assert!(status.success());
    (bin, runtime, mnt)
}

/// A context repo with the runtime bundle and ticket T-1 on origin, and a trusted app repo.
struct Team {
    f: Fixture,
    state: PathBuf,
}

fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir_all(to).expect("mkdir");
    for entry in fs::read_dir(from).expect("read dir") {
        let entry = entry.expect("entry");
        let target = to.join(entry.file_name());
        if entry.file_type().expect("type").is_dir() {
            copy_tree(&entry.path(), &target);
            continue;
        }
        fs::copy(entry.path(), target).expect("copy");
    }
}

fn commit_all(f: &Fixture, dir: &Path) {
    f.git(dir, &["add", "-A"]);
    let identity = ["-c", "user.name=Bob", "-c", "user.email=bob@example.com"];
    let commit = ["-c", "commit.gpgsign=false", "commit", "-qm", "change"];
    f.git(dir, &[&identity[..], &commit[..]].concat());
}

const ANN: &str = "Ann <ann@example.com>";
const CY: &str = "Cy <cy@example.com>";

impl Team {
    /// Ann has started `t-1-r1`; the app's identity is then switched to Cy, with Cy's own state.
    fn new() -> Self {
        let f = Fixture::new();
        f.manifest(MANIFEST);
        let bundle = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/icm/runtime");
        copy_tree(&bundle, &f.context);
        fs::create_dir_all(f.context.join("tickets")).expect("mkdir");
        let ticket = "---\ntitle: \"t\"\nstatus: todo\nassignee: \"\"\n---\n";
        fs::write(f.context.join("tickets/T-1.md"), ticket).expect("ticket");
        commit_all(&f, &f.context);
        f.git(&f.context, &["push", "-q", "origin", "main"]);
        f.ssh_origin();
        // Run moves fingerprint the app repo, so it needs a commit.
        commit_all(&f, &f.app);
        let ann = state(&f);
        trust(&f, &ann);
        ok(with_state(
            &f,
            &["run", "ticket-status", "T-1", "ready"],
            "",
            &ann,
        ));
        ok(with_state(&f, &["run", "start", "T-1"], "", &ann));
        Self { f, state: ann }
    }

    fn switched_to_cy(mut self) -> Self {
        self.f.git(&self.f.app, &["config", "user.name", "Cy"]);
        self.f
            .git(&self.f.app, &["config", "user.email", "cy@example.com"]);
        self.state = self.f.tmp.path().join("cy-state");
        trust(&self.f, &self.state);
        self
    }

    fn hive(&self, args: &[&str]) -> Output {
        with_state(&self.f, args, "", &self.state)
    }

    fn origin(&self, args: &[&str]) -> String {
        self.f.git(&self.f.tmp.path().join("origin.git"), args)
    }

    fn owner(&self) -> String {
        let run = self.origin(&["show", "main:runs/t-1-r1/run.md"]);
        field(&run, "owner").trim_matches('"').into()
    }

    /// `hive run claim` on a real terminal: `answer` is typed once the prompt shows, after
    /// `meanwhile` has run.
    #[cfg(target_os = "linux")]
    fn claim_on_tty(&self, answer: &str, meanwhile: impl FnOnce()) -> (bool, String) {
        use std::io::Read;
        let line = format!("'{}' run claim t-1-r1", env!("CARGO_BIN_EXE_hive"));
        let mut command = Command::new("script");
        command
            .args(["-qec", &line, "/dev/null"])
            .current_dir(&self.f.app);
        isolated(&mut command, self.f.tmp.path());
        command
            .env("HIVE_CONTEXT_DIR", &self.f.context)
            .env("HIVE_STATE_DIR", &self.state)
            .env("SHELL", "/bin/sh")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());
        let mut child = command.spawn().expect("script");
        let mut stdout = child.stdout.take().expect("stdout");
        let mut seen = Vec::new();
        let mut byte = [0];
        while !seen.ends_with(b"(y/N) ") && stdout.read(&mut byte).expect("read") == 1 {
            seen.push(byte[0]);
        }
        meanwhile();
        let mut stdin = child.stdin.take().expect("stdin");
        let _ = stdin.write_all(format!("{answer}\n").as_bytes());
        stdout.read_to_end(&mut seen).expect("read");
        drop(stdin);
        let status = child.wait().expect("wait");
        (
            status.success(),
            String::from_utf8_lossy(&seen).into_owned(),
        )
    }
}

const NOTHING_TAKEN: &str = "(none; already yours, nothing taken over)";

#[test]
fn claim_of_your_own_run_asks_nothing() {
    let team = Team::new();
    let tip = team.origin(&["rev-parse", "main"]);
    let out = team.hive(&["run", "claim", "t-1-r1"]);
    assert!(out.stderr.is_empty(), "{out:?}");
    let out = ok(out);
    assert_eq!((field(&out, "owner"), field(&out, "epoch")), (ANN, "1"));
    assert_eq!(field(&out, "from"), NOTHING_TAKEN);
    assert_eq!(team.origin(&["rev-parse", "main"]), tip);
}

#[test]
fn claim_of_another_holders_run_without_a_terminal_needs_yes() {
    let team = Team::new().switched_to_cy();
    let tip = team.origin(&["rev-parse", "main"]);
    let refused = fails(with_state(
        &team.f,
        &["run", "claim", "t-1-r1"],
        "y\n",
        &team.state,
    ));
    assert!(
        refused.contains(&format!("T-1 is being worked on by {ANN}")) && refused.contains("--yes"),
        "{refused}"
    );
    assert_eq!(team.origin(&["rev-parse", "main"]), tip);
    let out = ok(team.hive(&["run", "claim", "t-1-r1", "--yes", "--op", "take-1"]));
    assert_eq!((field(&out, "owner"), field(&out, "epoch")), (CY, "2"));
    assert_eq!(field(&out, "from"), ANN);
    assert_eq!(team.owner(), CY);
    // Replaying the same op reports the same takeover and asks nothing.
    let tip = team.origin(&["rev-parse", "main"]);
    let again = ok(team.hive(&["run", "claim", "t-1-r1", "--op", "take-1"]));
    assert_eq!(again, out);
    assert_eq!(team.origin(&["rev-parse", "main"]), tip);
}

#[test]
fn a_fenced_holder_cannot_publish_a_block() {
    let mut team = Team::new();
    let ann = team.state.clone();
    team = team.switched_to_cy();
    ok(team.hive(&["run", "claim", "t-1-r1", "--yes"]));
    let tip = team.origin(&["rev-parse", "main"]);
    team.f.git(&team.f.app, &["config", "user.name", "Ann"]);
    team.f
        .git(&team.f.app, &["config", "user.email", "ann@example.com"]);
    let block = ["run", "block", "t-1-r1", "--rev", "0", "--epoch", "1"];
    let refused = fails(with_state(&team.f, &block, "", &ann));
    assert!(refused.contains("fenced by a newer lease"), "{refused}");
    assert_eq!(team.origin(&["rev-parse", "main"]), tip);
}

#[test]
fn claim_without_origin_asks_before_a_local_takeover() {
    let team = Team::new();
    team.f.git(&team.f.context, &["remote", "remove", "origin"]);
    team.f.git(&team.f.app, &["config", "user.name", "Cy"]);
    team.f
        .git(&team.f.app, &["config", "user.email", "cy@example.com"]);
    let refused = fails(team.hive(&["run", "claim", "t-1-r1"]));
    assert!(refused.contains("--yes"), "{refused}");
    let out = ok(team.hive(&["run", "claim", "t-1-r1", "--yes"]));
    assert_eq!(field(&out, "epoch"), "2");
    assert_eq!(field(&out, "from"), ANN);
    let out = ok(team.hive(&["run", "claim", "t-1-r1"]));
    assert_eq!(field(&out, "from"), NOTHING_TAKEN);
}

#[cfg(target_os = "linux")]
#[test]
fn claim_on_a_terminal_takes_over_only_on_y_or_yes() {
    let team = Team::new().switched_to_cy();
    let tip = team.origin(&["rev-parse", "main"]);
    for no in ["", "n", "Y", "yess"] {
        let (success, seen) = team.claim_on_tty(no, || {});
        assert!(!success, "{no:?}: {seen}");
        let prompt = format!("T-1 is being worked on by {ANN}. Take over? (y/N)");
        assert!(seen.contains(&prompt), "{seen}");
        assert!(seen.contains("not taken over"), "{seen}");
    }
    assert_eq!(team.origin(&["rev-parse", "main"]), tip);
    let (success, seen) = team.claim_on_tty("y", || {});
    assert!(success, "{seen}");
    assert_eq!(team.owner(), CY);
    let team = Team::new().switched_to_cy();
    let (success, seen) = team.claim_on_tty("yes", || {});
    assert!(success, "{seen}");
    assert_eq!(team.owner(), CY);
}

#[cfg(target_os = "linux")]
#[test]
fn claim_writes_nothing_when_the_holder_changed_at_the_prompt() {
    let team = Team::new().switched_to_cy();
    let mut tip = String::new();
    let (success, seen) = team.claim_on_tty("y", || {
        let other = team.f.tmp.path().join("eve");
        let origin = team.f.tmp.path().join("origin.git");
        team.f.git(
            team.f.tmp.path(),
            &["clone", "-q", &origin.display().to_string(), "eve"],
        );
        let path = other.join("runs/t-1-r1/run.md");
        let run = fs::read_to_string(&path).expect("run.md");
        fs::write(&path, run.replace(ANN, "Eve <eve@example.com>")).expect("write");
        commit_all(&team.f, &other);
        team.f.git(&other, &["push", "-q", "origin", "main"]);
        tip = team.origin(&["rev-parse", "main"]);
    });
    assert!(!success, "{seen}");
    assert!(seen.contains("the run holder changed"), "{seen}");
    assert_eq!(team.origin(&["rev-parse", "main"]), tip);
}

const V1_EXTRAS: [(&str, &str); 5] = [
    (".obsidian/workspace.json", "{}\n"),
    ("sessions/agent.log", "agent log line\n"),
    (".env", "FAKE_TOKEN=not-a-real-secret\n"),
    ("keys/deploy.pem", "not a real key\n"),
    ("notes/nested/idea.md", "# Idea\n"),
];

/// The v1 fixture plus generated log, cache, credential and unknown files, pushed to origin.
/// The app repo has a schema-2 manifest: an unmigrated context with a manifest still writes.
fn v1_fixture() -> (Fixture, PathBuf) {
    let f = Fixture::new();
    f.manifest(MANIFEST);
    let v1 = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/migrate/v1");
    copy_tree(&v1, &f.context);
    for (rel, text) in V1_EXTRAS {
        put(&f.context.join(rel), text);
    }
    commit_all(&f, &f.context);
    f.git(&f.context, &["push", "-q", "origin", "main"]);
    let state = state(&f);
    (f, state)
}

type MigSnapshot = (
    String,
    String,
    String,
    String,
    BTreeMap<PathBuf, (Vec<u8>, u32)>,
);

/// Refs (context and origin), worktree status, index and the whole state dir.
fn mig_snapshot(f: &Fixture, state: &Path) -> MigSnapshot {
    let origin = f.tmp.path().join("origin.git");
    let files = if state.exists() {
        tree(state)
    } else {
        BTreeMap::new()
    };
    (
        f.git(&f.context, &["for-each-ref"]),
        f.git(&origin, &["for-each-ref"]),
        f.git(&f.context, &["status", "--porcelain", "-uall"]),
        f.git(&f.context, &["ls-files", "-s"]),
        files,
    )
}

fn mig_json(out: Output) -> serde_json::Value {
    serde_json::from_str(&ok(out)).expect("json report")
}

fn disposition<'a>(plan: &'a serde_json::Value, path: &str) -> &'a serde_json::Value {
    plan["records"]
        .as_array()
        .expect("records")
        .iter()
        .find(|r| r["path"] == path)
        .unwrap_or_else(|| panic!("no record for {path}: {plan}"))
}

#[test] // HIVE-033 ticket-level red test (G1 goal test)
fn mig_g1_dry_run_plans_v1_and_refuses_unsupported_versions() {
    let (f, state) = v1_fixture();
    let before = mig_snapshot(&f, &state);

    let plan = mig_json(with_state(&f, &["migrate", "--dry-run"], "", &state));
    assert_eq!(plan["source_version"], 1, "{plan}");
    assert_eq!(plan["target_version"], 2, "{plan}");
    assert_eq!(
        plan["source_commit"],
        f.git(&f.context, &["rev-parse", "HEAD"]).as_str()
    );
    let id = plan["plan_id"].as_str().expect("plan_id").to_owned();
    assert!(
        id.len() == 16
            && id
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
        "{id}"
    );
    assert_eq!(plan["behind_origin"], false);
    assert_eq!(
        plan["counts"],
        serde_json::json!({"decisions": 2, "specs": 1, "tickets": 3})
    );
    assert_eq!(plan["conflicts"], serde_json::json!([]));
    let changed: Vec<&str> = plan["changed"]
        .as_array()
        .expect("changed")
        .iter()
        .filter_map(|p| p.as_str())
        .collect();
    for path in [
        "schema.json",
        "AGENTS.md",
        "tickets/HIVE-001.md",
        "decisions/0002-keep-v1-statuses.md",
        ".env",
    ] {
        assert!(changed.contains(&path), "{path}: {changed:?}");
    }
    for path in [
        "project.md",
        "claims/rollbar-7.md",
        "workflow/start.md",
        "tickets/README.md",
    ] {
        assert!(!changed.contains(&path), "{path}: {changed:?}");
    }
    for (path, kind) in [
        (".env", "removed"),
        ("keys/deploy.pem", "removed"),
        ("sessions/agent.log", "removed"),
        (".obsidian/workspace.json", "removed"),
        ("notes/nested/idea.md", "kept"),
    ] {
        assert_eq!(disposition(&plan, path)["disposition"], kind, "{path}");
    }
    let reason = disposition(&plan, ".env")["reason"]
        .as_str()
        .expect("reason");
    assert!(reason.contains("rotate"), "{reason}");
    assert_eq!(
        mig_snapshot(&f, &state),
        before,
        "dry run changed something"
    );

    // Conflicting modes are clap errors; apply without approval refuses.
    let both = run(f.command(&["migrate", "--dry-run", "--status"]), "");
    assert_eq!(both.status.code(), Some(2), "{both:?}");
    let refused = fails(with_state(&f, &["migrate", "--apply"], "", &state));
    assert!(refused.contains("--approve"), "{refused}");
    assert_eq!(mig_snapshot(&f, &state), before);

    // An unsupported source marker refuses before any write.
    put(&f.context.join("schema.json"), "{\"schema_version\":3}\n");
    commit_all(&f, &f.context);
    f.git(&f.context, &["push", "-q", "origin", "main"]);
    let before = mig_snapshot(&f, &state);
    for args in [
        &["migrate", "--dry-run"][..],
        &["migrate", "--apply", "--approve", &id],
    ] {
        let refused = fails(with_state(&f, args, "", &state));
        assert!(
            refused.contains("schema.json: unsupported context schema"),
            "{refused}"
        );
        assert_eq!(mig_snapshot(&f, &state), before, "{args:?}");
    }

    // An unsupported target (the manifest's schema_version) refuses the same way.
    f.manifest(&MANIFEST.replace("schema_version: 2", "schema_version: 3"));
    let refused = fails(with_state(
        &f,
        &["migrate", "--apply", "--approve", &id],
        "",
        &state,
    ));
    assert!(
        refused.contains("schema_version 3 is not supported"),
        "{refused}"
    );
    assert_eq!(mig_snapshot(&f, &state), before);
}

fn dry_run_id(f: &Fixture, state: &Path) -> String {
    let plan = mig_json(with_state(f, &["migrate", "--dry-run"], "", state));
    plan["plan_id"].as_str().expect("plan_id").into()
}

fn mig_apply(f: &Fixture, state: &Path, id: &str) -> serde_json::Value {
    let args = ["migrate", "--apply", "--approve", id];
    mig_json(with_state(f, &args, "", state))
}

/// Merges the review branch without squash, as the runbook says.
fn merge_review(f: &Fixture, branch: &str) {
    f.git(&f.context, &["fetch", "-q", "origin", branch]);
    let message = format!("Merge {branch}");
    let identity = ["-c", "user.name=Bob", "-c", "user.email=bob@example.com"];
    let merge = [
        "-c",
        "commit.gpgsign=false",
        "merge",
        "--no-ff",
        "-q",
        "FETCH_HEAD",
        "-m",
        &message,
    ];
    f.git(&f.context, &[&identity[..], &merge[..]].concat());
    f.git(&f.context, &["push", "-q", "origin", "main"]);
}

fn sha_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn blob(f: &Fixture, dir: &Path, spec: &str) -> Vec<u8> {
    let mut command = Command::new("git");
    command.args(["cat-file", "blob", spec]).current_dir(dir);
    isolated(&mut command, f.tmp.path());
    let out = command.output().expect("run git");
    assert!(out.status.success(), "{spec}: {out:?}");
    out.stdout
}

fn tree_paths(f: &Fixture, dir: &Path, rev: &str) -> Vec<String> {
    f.git(dir, &["ls-tree", "-r", "--name-only", "--full-tree", rev])
        .lines()
        .map(String::from)
        .collect()
}

fn tree_digest(f: &Fixture, dir: &Path, rev: &str) -> String {
    let mut paths = tree_paths(f, dir, rev);
    paths.sort();
    let text: String = paths
        .iter()
        .map(|p| format!("{p}\0{}\n", sha_hex(&blob(f, dir, &format!("{rev}:{p}")))))
        .collect();
    sha_hex(text.as_bytes())
}

fn trailer(f: &Fixture, dir: &Path, commit: &str, key: &str) -> String {
    let format = format!("--format=%(trailers:key={key},valueonly)");
    f.git(dir, &["log", "-1", &format, commit])
}

fn mode_of(path: &Path) -> u32 {
    fs::metadata(path).expect("metadata").permissions().mode() & 0o777
}

#[test]
fn mig_g3_apply_publishes_a_review_branch() {
    let (f, state) = v1_fixture();
    let origin = f.tmp.path().join("origin.git");
    let source = f.git(&f.context, &["rev-parse", "HEAD"]);
    let id = dry_run_id(&f, &state);

    let report = mig_apply(&f, &state, &id);
    let branch = format!("hive/migrate-{}", &source[..12]);
    assert_eq!(report["state"], "published", "{report}");
    assert_eq!(report["branch"], branch.as_str());
    let commit = f.git(&origin, &["rev-parse", &branch]);
    assert_eq!(report["commit"], commit.as_str());
    assert_eq!(f.git(&origin, &["rev-parse", "main"]), source);
    assert_eq!(f.git(&f.context, &["rev-parse", "HEAD"]), source);
    assert_eq!(
        f.git(&origin, &["rev-parse", &format!("{commit}^")]),
        source
    );
    let worktrees = f.git(&f.context, &["worktree", "list", "--porcelain"]);
    assert!(!worktrees.contains("hive-migrate-"), "{worktrees}");

    let source_digest = tree_digest(&f, &origin, &source);
    let target_digest = tree_digest(&f, &origin, &commit);
    for (key, value) in [
        ("Hive-Migrate-Source", &source),
        ("Hive-Migrate-Source-Digest", &source_digest),
        ("Hive-Migrate-Target-Digest", &target_digest),
    ] {
        assert_eq!(&trailer(&f, &origin, &commit, key), value, "{key}");
    }
    let input = format!("hive-migrate-v1\0{source}\0{source_digest}\0{target_digest}");
    assert_eq!(&sha_hex(input.as_bytes())[..16], id);

    let before = tree_paths(&f, &origin, &source);
    let after = tree_paths(&f, &origin, &commit);
    for path in [
        ".env",
        "keys/deploy.pem",
        "sessions/agent.log",
        ".obsidian/workspace.json",
    ] {
        assert!(!after.iter().any(|p| p == path), "{path}: {after:?}");
    }
    for path in &before {
        if !after.contains(path) {
            continue;
        }
        let old = blob(&f, &origin, &format!("{source}:{path}"));
        let new = blob(&f, &origin, &format!("{commit}:{path}"));
        let record = ["tickets/", "decisions/", "specs/"]
            .iter()
            .any(|d| path.starts_with(d))
            && !path.ends_with("README.md");
        if !record {
            assert_eq!(old, new, "{path}");
            continue;
        }
        // Only id/summary/title/status lines (and the fences around them) are added.
        let new = String::from_utf8(new).expect("utf8");
        let old = String::from_utf8(old).expect("utf8");
        let mut kept = old.lines().peekable();
        for line in new.lines() {
            if kept.next_if_eq(&line).is_some() {
                continue;
            }
            assert!(
                line == "---"
                    || ["id: ", "summary: ", "title: ", "status: "]
                        .iter()
                        .any(|k| line.starts_with(k)),
                "{path}: {line}"
            );
        }
        assert_eq!(kept.next(), None, "{path}");
    }

    let dir = state.join("migrate").join(ID);
    let journal = dir.join("journal.json");
    assert_eq!(mode_of(&dir), 0o700);
    assert_eq!(mode_of(&journal), 0o600);
    let journal: serde_json::Value =
        serde_json::from_slice(&fs::read(&journal).expect("journal")).expect("json");
    assert_eq!(journal["source"], source.as_str());
    assert_eq!(journal["source_digest"], source_digest.as_str());
    assert_eq!(journal["target_digest"], target_digest.as_str());
    assert_eq!(journal["commit"], commit.as_str());
    assert_eq!(journal["state"], "published");
    let backup = format!("migrate/{ID}/{source}.bundle");
    assert_eq!(report["backup"], backup.as_str());
    let bundle = state.join(backup);
    assert_eq!(mode_of(&bundle), 0o600);
    f.git(
        &f.context,
        &["bundle", "verify", &bundle.display().to_string()],
    );
}

#[test]
fn mig_g3_apply_keeps_written_files_the_context_ignores() {
    let (f, state) = v1_fixture();
    put(&f.context.join(".gitignore"), "AGENTS.md\nschema.json\n");
    commit_all(&f, &f.context);
    f.git(&f.context, &["push", "-q", "origin", "main"]);
    let origin = f.tmp.path().join("origin.git");

    let report = mig_apply(&f, &state, &dry_run_id(&f, &state));
    let commit = report["commit"].as_str().expect("commit");
    let after = tree_paths(&f, &origin, commit);
    for path in ["AGENTS.md", "schema.json"] {
        assert!(after.iter().any(|p| p == path), "{path}: {after:?}");
    }
    assert_eq!(report["target_digest"], tree_digest(&f, &origin, commit));
}

#[test]
fn mig_g3_apply_twice_and_after_merge_is_a_no_op() {
    let (f, state) = v1_fixture();
    let origin = f.tmp.path().join("origin.git");
    let id = dry_run_id(&f, &state);
    let first = mig_apply(&f, &state, &id);
    let branch = first["branch"].as_str().expect("branch").to_owned();
    let tip = f.git(&origin, &["rev-parse", &branch]);

    let second = mig_apply(&f, &state, &id);
    assert_eq!(second["commit"], first["commit"]);
    assert_eq!(second["target_digest"], first["target_digest"]);
    assert_eq!(f.git(&origin, &["rev-parse", &branch]), tip);

    merge_review(&f, &branch);
    let main = f.git(&origin, &["rev-parse", "main"]);
    let plan = mig_json(with_state(&f, &["migrate", "--dry-run"], "", &state));
    assert_eq!(plan["source_version"], 2, "{plan}");
    assert_eq!(plan["changed"], serde_json::json!([]), "{plan}");
    let done = mig_apply(&f, &state, plan["plan_id"].as_str().expect("plan_id"));
    assert_eq!(done["state"], "complete", "{done}");
    assert_eq!(f.git(&origin, &["rev-parse", "main"]), main);
    let journal = state.join("migrate").join(ID).join("journal.json");
    let journal: serde_json::Value =
        serde_json::from_slice(&fs::read(journal).expect("journal")).expect("json");
    assert_eq!(journal["state"], "complete");
}

#[test]
fn mig_g3_apply_refusals() {
    let refused = |want: &str, arrange: &dyn Fn(&Fixture, &Path, &str)| {
        let (f, state) = v1_fixture();
        let origin = f.tmp.path().join("origin.git");
        let id = dry_run_id(&f, &state);
        let source = f.git(&f.context, &["rev-parse", "HEAD"]);
        arrange(&f, &state, &source);
        let refs = f.git(&origin, &["for-each-ref"]);
        let args = ["migrate", "--apply", "--approve", &id];
        let error = fails(with_state(&f, &args, "", &state));
        assert!(error.contains(want), "{want}: {error}");
        assert_eq!(f.git(&origin, &["for-each-ref"]), refs, "{want}");
        assert!(!refs.contains("refs/heads/hive/"), "{refs}");
    };
    let backups = |state: &Path| {
        let dir = state.join("migrate").join(ID);
        fs::create_dir_all(&dir).expect("mkdir");
        for dir in [state.join("migrate"), dir.clone()] {
            fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).expect("chmod");
        }
        dir
    };

    refused("uncommitted changes", &|f, _, _| {
        put(&f.context.join("x.md"), "x\n");
    });
    refused("backup failed verification", &|_, state, source| {
        let bundle = backups(state).join(format!("{source}.bundle"));
        put(&bundle, "garbage");
        fs::set_permissions(&bundle, fs::Permissions::from_mode(0o600)).expect("chmod");
    });
    refused("backup failed verification", &|_, state, source| {
        fs::create_dir(backups(state).join(format!("{source}.bundle"))).expect("mkdir");
    });
    refused("plan changed since approval", &|f, _, _| {
        put(
            &f.context.join("tickets/HIVE-003.md"),
            "---\ntitle: \"Late\"\nstatus: todo\n---\n",
        );
        commit_all(f, &f.context);
        f.git(&f.context, &["push", "-q", "origin", "main"]);
    });
    refused("context repo differs from origin", &|f, _, _| {
        let root = f.tmp.path();
        f.git(root, &["clone", "-q", "origin.git", "other"]);
        let other = root.join("other");
        put(&other.join("notes/late.md"), "late\n");
        commit_all(f, &other);
        f.git(&other, &["push", "-q", "origin", "main"]);
    });

    // The garbage bundle is never overwritten.
    let (f, state) = v1_fixture();
    let id = dry_run_id(&f, &state);
    let source = f.git(&f.context, &["rev-parse", "HEAD"]);
    let bundle = backups(&state).join(format!("{source}.bundle"));
    put(&bundle, "garbage");
    let args = ["migrate", "--apply", "--approve", &id];
    fails(with_state(&f, &args, "", &state));
    assert_eq!(fs::read_to_string(bundle).expect("bundle"), "garbage");
}

#[test]
fn mig_g3_competing_applies_are_serialized() {
    let (f, state) = v1_fixture();
    let origin = f.tmp.path().join("origin.git");
    let id = dry_run_id(&f, &state);
    let children = [(), ()].map(|()| {
        f.command(&["migrate", "--apply", "--approve", &id])
            .env("HIVE_STATE_DIR", &state)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("run hive")
    });
    let [a, b] = children.map(|c| mig_json(c.wait_with_output().expect("wait for hive")));
    assert_eq!(a["commit"], b["commit"]);
    let range = format!("main..{}", a["branch"].as_str().expect("branch"));
    assert_eq!(f.git(&origin, &["rev-list", "--count", &range]), "1");
}

/// `migrate --status`, asserting that the call changed nothing.
fn mig_status(f: &Fixture, state: &Path) -> serde_json::Value {
    let before = mig_snapshot(f, state);
    let report = mig_json(with_state(f, &["migrate", "--status"], "", state));
    assert_eq!(mig_snapshot(f, state), before, "status changed something");
    report
}

fn pending_has(status: &serde_json::Value, want: &str) -> bool {
    status["pending"]
        .as_array()
        .expect("pending")
        .iter()
        .any(|p| p.as_str().is_some_and(|p| p.contains(want)))
}

fn stage_leftover(f: &Fixture) {
    // Where `stage()` puts them: directly in the temp dir.
    let unique = f
        .tmp
        .path()
        .file_name()
        .expect("name")
        .to_str()
        .expect("utf-8");
    let dir = std::env::temp_dir().join(format!("hive-migrate-crashed{unique}"));
    let dir = dir.display().to_string();
    let args = ["worktree", "add", "-q", "--detach", &dir, "HEAD"];
    f.git(&f.context, &args);
}

fn no_stage(f: &Fixture) {
    let worktrees = f.git(&f.context, &["worktree", "list", "--porcelain"]);
    assert!(!worktrees.contains("hive-migrate-"), "{worktrees}");
}

#[test]
fn mig_g4_status_reports_state_and_writes_nothing() {
    let (f, state) = v1_fixture();
    let status = mig_status(&f, &state);
    assert_eq!(status["context_version"], 1, "{status}");
    assert_eq!(status["state"], "none", "{status}");
    assert_eq!(status["mixed"], false);
    assert_eq!(status["journal"], serde_json::Value::Null);
    assert_eq!(status["branch_local"], serde_json::Value::Null);
    assert_eq!(status["branch_origin"], serde_json::Value::Null);
    assert_eq!(status["leftover_stage"], false);
    assert_eq!(status["open_runs"], serde_json::json!([]));
    assert_eq!(status["pending"], serde_json::json!([]));

    let report = mig_apply(&f, &state, &dry_run_id(&f, &state));
    let status = mig_status(&f, &state);
    assert_eq!(status["state"], "published", "{status}");
    assert_eq!(status["branch"], report["branch"]);
    assert_eq!(status["branch_origin"], report["commit"]);
    assert_eq!(status["journal"]["commit"], report["commit"]);
    assert_eq!(status["pending"], serde_json::json!([]));

    merge_review(&f, report["branch"].as_str().expect("branch"));
    let status = mig_status(&f, &state);
    assert_eq!(status["context_version"], 2, "{status}");
    assert_eq!(status["state"], "complete", "{status}");
    assert_eq!(status["pending"], serde_json::json!([]));

    put(
        &f.context.join("tickets/HIVE-003.md"),
        "---\ntitle: \"Old client\"\nstatus: todo\n---\n",
    );
    commit_all(&f, &f.context);
    f.git(&f.context, &["push", "-q", "origin", "main"]);
    let status = mig_status(&f, &state);
    assert_eq!(status["mixed"], true, "{status}");
    assert_ne!(status["state"], "complete", "{status}");
    assert!(pending_has(&status, "forward repair"), "{status}");
}

#[test] // AC5, AC6: nothing to write is not "complete" while a record is unresolved
fn mig_g4_unresolved_v2_record_is_never_complete() {
    let (f, state) = v1_fixture();
    let report = mig_apply(&f, &state, &dry_run_id(&f, &state));
    merge_review(&f, report["branch"].as_str().expect("branch"));
    put(
        &f.context.join("tickets/HIVE-003.md"),
        "---\nid: \"HIVE-003\"\ntitle: \"Dangling\"\nsummary: \"Dangling\"\nstatus: todo\nlinks: [\"specs/missing.md\"]\n---\n",
    );
    commit_all(&f, &f.context);
    f.git(&f.context, &["push", "-q", "origin", "main"]);

    let status = mig_status(&f, &state);
    assert_eq!(status["mixed"], false, "{status}");
    assert_ne!(status["state"], "complete", "{status}");
    assert!(pending_has(&status, "unresolved"), "{status}");

    let id = dry_run_id(&f, &state);
    let args = ["migrate", "--apply", "--approve", &id];
    let error = fails(with_state(&f, &args, "", &state));
    assert!(error.contains("tickets/HIVE-003.md"), "{error}");
    assert_ne!(mig_status(&f, &state)["journal"]["state"], "complete");
    no_stage(&f);
}

#[test]
fn mig_g4_interrupted_staging_converges() {
    let (f, state) = v1_fixture();
    let plan = mig_json(with_state(&f, &["migrate", "--dry-run"], "", &state));
    stage_leftover(&f);
    let dir = state.join("migrate").join(ID);
    fs::create_dir_all(&dir).expect("mkdir");
    for dir in [state.join("migrate"), dir.clone()] {
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).expect("chmod");
    }
    let source = plan["source_commit"].as_str().expect("source");
    let journal = serde_json::json!({
        "v": 1,
        "plan_id": plan["plan_id"],
        "source": source,
        "source_digest": plan["source_digest"],
        "target_digest": plan["target_digest"],
        "branch": format!("hive/migrate-{}", &source[..12]),
        "commit": null,
        "state": "staged",
    });
    put(&dir.join("journal.json"), &journal.to_string());
    fs::set_permissions(dir.join("journal.json"), fs::Permissions::from_mode(0o600))
        .expect("chmod");

    let status = mig_status(&f, &state);
    assert_eq!(status["leftover_stage"], true, "{status}");
    assert_eq!(status["state"], "staged", "{status}");
    assert!(pending_has(&status, "staging worktree"), "{status}");
    assert!(pending_has(&status, "staged but not published"), "{status}");

    let id = plan["plan_id"].as_str().expect("plan_id");
    assert_eq!(mig_apply(&f, &state, id)["state"], "published");
    no_stage(&f);
    assert_eq!(mig_status(&f, &state)["pending"], serde_json::json!([]));
}

#[test]
fn mig_g4_published_but_unrecorded_converges() {
    let (f, state) = v1_fixture();
    let origin = f.tmp.path().join("origin.git");
    let id = dry_run_id(&f, &state);
    let first = mig_apply(&f, &state, &id);
    let branch = first["branch"].as_str().expect("branch");
    let tip = f.git(&origin, &["rev-parse", branch]);

    let path = state.join("migrate").join(ID).join("journal.json");
    let mut journal: serde_json::Value =
        serde_json::from_slice(&fs::read(&path).expect("journal")).expect("json");
    journal["state"] = "staged".into();
    journal["commit"] = serde_json::Value::Null;
    put(&path, &journal.to_string());
    // A crash between the push and the cleanup also leaves the stage behind.
    stage_leftover(&f);

    let status = mig_status(&f, &state);
    assert!(pending_has(&status, "published branch found"), "{status}");

    let second = mig_apply(&f, &state, &id);
    assert_eq!(second["state"], "published", "{second}");
    assert_eq!(second["commit"], first["commit"]);
    assert_eq!(f.git(&origin, &["rev-parse", branch]), tip);
    no_stage(&f);
    assert_eq!(mig_status(&f, &state)["pending"], serde_json::json!([]));
}

#[test] // HIVE-033 ticket-level red test (G5 goal test)
fn mig_g5_open_runs_block_apply_until_abandoned() {
    let team = Team::new();
    let before = tree(&team.state);
    let refused = fails(team.hive(&["migrate", "--apply", "--approve", "0000000000000000"]));
    assert!(
        refused.contains("open runs block migration: t-1-r1"),
        "{refused}"
    );
    assert_eq!(tree(&team.state), before, "refused apply changed state");

    let plan = mig_json(team.hive(&["migrate", "--dry-run"]));
    assert_eq!(plan["open_runs"], serde_json::json!(["t-1-r1"]), "{plan}");
    let status = mig_json(team.hive(&["migrate", "--status"]));
    assert_eq!(
        status["open_runs"],
        serde_json::json!(["t-1-r1"]),
        "{status}"
    );
    assert!(
        pending_has(&status, "open runs block migration"),
        "{status}"
    );

    ok(team.hive(&["run", "abandon", "t-1-r1", "--rev", "0", "--epoch", "1"]));
    let plan = mig_json(team.hive(&["migrate", "--dry-run"]));
    assert_eq!(plan["open_runs"], serde_json::json!([]), "{plan}");
}

/// A v1 fixture migrated and merged: state dir, plan id, source commit.
fn migrated() -> (Fixture, PathBuf, String, String) {
    let (f, state) = v1_fixture();
    let source = f.git(&f.context, &["rev-parse", "HEAD"]);
    let id = dry_run_id(&f, &state);
    let report = mig_apply(&f, &state, &id);
    merge_review(&f, report["branch"].as_str().expect("branch"));
    (f, state, id, source)
}

#[test]
fn mig_g6_rollback_without_later_writes_restores_the_snapshot() {
    let (f, state, id, source) = migrated();
    let origin = f.tmp.path().join("origin.git");
    let main = f.git(&origin, &["rev-parse", "main"]);
    let refs = f.git(&origin, &["for-each-ref"]);

    let wrong = ["migrate", "--rollback", "--approve", "0000000000000000"];
    let refused = fails(with_state(&f, &wrong, "", &state));
    assert!(refused.contains("plan id does not match"), "{refused}");
    assert_eq!(f.git(&origin, &["for-each-ref"]), refs);

    let args = ["migrate", "--rollback", "--approve", &id];
    let report = mig_json(with_state(&f, &args, "", &state));
    let branch = format!("hive/rollback-{}", &source[..12]);
    assert_eq!(report["branch"], branch.as_str(), "{report}");
    assert_eq!(report["source"], source.as_str(), "{report}");
    assert_eq!(
        f.git(&origin, &["rev-parse", &branch]),
        report["commit"].as_str().expect("commit")
    );
    let tree = |rev: &str| f.git(&origin, &["rev-parse", &format!("{rev}^{{tree}}")]);
    assert_eq!(tree(&branch), tree(&source));
    assert_eq!(f.git(&origin, &["rev-parse", &format!("{branch}^")]), main);
    assert_eq!(f.git(&origin, &["rev-parse", "main"]), main);
}

#[test]
fn mig_g6_rollback_after_later_writes_is_refused() {
    let (f, state, id, _) = migrated();
    let origin = f.tmp.path().join("origin.git");
    put(&f.context.join("sessions/later.md"), "later\n");
    commit_all(&f, &f.context);
    f.git(&f.context, &["push", "-q", "origin", "main"]);
    let refs = f.git(&origin, &["for-each-ref"]);

    let args = ["migrate", "--rollback", "--approve", &id];
    let refused = fails(with_state(&f, &args, "", &state));
    assert!(refused.contains("forward repair"), "{refused}");
    assert_eq!(f.git(&origin, &["for-each-ref"]), refs);
    assert!(!refs.contains("refs/heads/hive/rollback-"), "{refs}");
}

#[test]
fn mig_g7_migration_needs_trust_again() {
    let (f, state) = v1_fixture();
    let origin = f.tmp.path().join("origin.git");
    hook_policy(&f, ADVISORY_POLICY);
    fs::create_dir_all(f.context.join("commands")).expect("mkdir");
    fs::write(f.context.join("commands/lint.yaml"), LINT).expect("command");
    commit_all(&f, &f.context);
    f.git(&f.context, &["push", "-q", "origin", "main"]);
    trust(&f, &state);
    ok(with_state(
        &f,
        &["write", "b.md", "--message", "m"],
        "x",
        &state,
    ));
    f.git(&f.context, &["push", "-q", "origin", "main"]);
    let source = f.git(&f.context, &["rev-parse", "HEAD"]);
    // The fixture's own manifest is untracked there; migration must add nothing to it.
    let app_before = f.git(&f.app, &["status", "--porcelain", "-uall"]);

    let id = dry_run_id(&f, &state);
    let report = mig_apply(&f, &state, &id);
    let branch = format!("hive/migrate-{}", &source[..12]);
    assert_eq!(report["branch"], branch.as_str(), "{report}");
    merge_review(&f, &branch);

    let hook = |id: &str| {
        let mut command = f.command(&["hook", "dispatch", "--adapter", "claude"]);
        command.env("HIVE_STATE_DIR", &state);
        let payload = hook_fixture("claude-edit.json").replace("toolu_02", id);
        String::from_utf8(run(command, &payload).stdout).expect("utf8")
    };
    let refused = fails(with_state(
        &f,
        &["write", "c.md", "--message", "m"],
        "x",
        &state,
    ));
    assert!(refused.contains("trust receipt is not valid"), "{refused}");
    let out = with_state(&f, &["run", "status", "T-1"], "", &state);
    let stderr = String::from_utf8(out.stderr).expect("utf8");
    assert!(stderr.contains("trust receipt is not valid"), "{stderr}");
    // Hooks label every untrusted state "required".
    let stdout = hook("toolu_migrated_refused");
    assert!(stdout.contains("trust receipt required"), "{stdout}");

    trust(&f, &state);
    ok(with_state(
        &f,
        &["write", "c.md", "--message", "m"],
        "x",
        &state,
    ));
    let out = with_state(&f, &["run", "status", "T-1"], "", &state);
    let stderr = String::from_utf8(out.stderr).expect("utf8");
    assert!(!stderr.contains("trust receipt"), "{stderr}");
    let stdout = hook("toolu_migrated_trusted");
    assert!(!stdout.contains("trust receipt"), "{stdout}");

    let listing = |rev: &str| -> Vec<String> {
        f.git(&origin, &["ls-tree", "-r", "--name-only", rev])
            .lines()
            .filter(|p| {
                p.starts_with("hooks/") || p.starts_with(".claude/") || p.starts_with(".codex/")
            })
            .map(str::to_owned)
            .collect()
    };
    assert!(!listing(&source).is_empty());
    assert_eq!(listing(&branch), listing(&source));
    assert_eq!(
        f.git(&f.app, &["status", "--porcelain", "-uall"]),
        app_before
    );
}
