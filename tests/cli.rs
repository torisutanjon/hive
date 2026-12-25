use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::SystemTime;

const ID: &str = "8caa9d62-963a-4d9b-8f13-16b7f10c7b80";
const REMOTE: &str = "git@github.com:example/app-context.git";
const MANIFEST: &str = "schema_version: 2\nproject_id: 8caa9d62-963a-4d9b-8f13-16b7f10c7b80\nproject_key: APP\ncontext:\n  remote: git@github.com:example/app-context.git\n  branch: main\nruntime:\n  minimum_version: 1.0.0\nworkflow:\n  profile: standard\n  policy_ref: policy/PROJECT.md\n";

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
    // A fresh project's first /hive-start lists these two.
    let contexts = f.tmp.path().join(".hive/contexts");
    let ctx = fs::read_dir(contexts).expect("contexts").next();
    let ctx = ctx.expect("one context").expect("entry").path();
    let replies = list_over_mcp(&f, &ctx, &["tickets", "sessions"]);
    assert!(!replies.contains("\"isError\":true"), "{replies}");
    assert_eq!(replies.matches("README.md").count(), 2, "{replies}");
    let mut other = f.command(&["init", "--project-key", "OTHER", "--context-remote", remote]);
    other.env_remove("HIVE_CONTEXT_DIR");
    let err = fails(run(other, ""));
    assert!(err.contains(".hive already exists"), "{err}");
}

/// `hive_list` of each dir through `hive mcp`; one reply line per dir.
fn list_over_mcp(f: &Fixture, context: &Path, dirs: &[&str]) -> String {
    let mut command = f.command(&["mcp", "--app"]);
    command.arg(&f.app).arg("--context").arg(context);
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("run hive mcp");
    let mut stdin = child.stdin.take().expect("stdin");
    let mut lines = BufReader::new(child.stdout.take().expect("stdout")).lines();
    let mut ask = |request: String| {
        writeln!(stdin, "{request}").expect("request");
        lines.next().expect("reply").expect("utf8")
    };
    ask(r#"{"jsonrpc":"2.0","id":0,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"1"}}}"#.into());
    let mut replies = String::new();
    let initialized = r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#;
    for (i, dir) in dirs.iter().enumerate() {
        let note = if i == 0 { initialized } else { "" };
        let call = format!(
            r#"{{"jsonrpc":"2.0","id":{},"method":"tools/call","params":{{"name":"hive_list","arguments":{{"dir":"{dir}"}}}}}}"#,
            i + 1
        );
        replies += &ask(format!("{note}\n{call}").trim_start().to_string());
        replies.push('\n');
    }
    drop(stdin);
    child.wait().expect("wait");
    replies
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
    assert!(out.contains("added workflow/start.md"), "{out}");
    assert_eq!(f.git(&ctx, &["symbolic-ref", "--short", "HEAD"]), "dev");
    assert!(ctx.join("project.md").is_file());
    assert_ne!(f.git(&bare, &["for-each-ref"]), before);
    assert_eq!(f.git(&bare, &["for-each-ref"]).lines().count(), 1);
}

/// Commits everything in the fixture's context clone, so `new_remote` publishes it.
fn commit_context(f: &Fixture) {
    f.git(&f.context, &["add", "-A"]);
    let commit = ["-c", "user.name=Bob", "-c", "user.email=bob@example.com"];
    let rest = ["-c", "commit.gpgsign=false", "commit", "-qm", "team"];
    f.git(&f.context, &[&commit[..], &rest[..]].concat());
}

#[test]
fn init_adds_only_the_missing_team_files_to_a_non_empty_remote() {
    let f = Fixture::new();
    fs::create_dir_all(f.context.join("workflow")).expect("mkdir");
    fs::write(f.context.join("workflow/start.md"), "ours\n").expect("custom");
    commit_context(&f);
    let (remote, bare) = new_remote(&f, Some("main"));
    let count = || f.git(&bare, &["rev-list", "--count", "main"]);
    let before: u32 = count().parse().expect("count");

    let (out, ctx) = init_at(&f, remote, "main");
    let out = ok(out);
    for path in [
        "workflow/new.md",
        "workflow/work.md",
        "workflow/end.md",
        "workflow/init.md",
        "workflow/qa.md",
        "workflow/release.md",
        "hooks/policy.yaml",
        "tickets/README.md",
        "sessions/README.md",
    ] {
        assert!(out.contains(&format!("added {path}")), "{path}: {out}");
    }
    assert!(!out.contains("added workflow/start.md"), "{out}");
    let listed = f.git(&bare, &["ls-tree", "-r", "main", "--name-only"]);
    assert_eq!(
        listed.lines().collect::<Vec<_>>(),
        [
            "hooks/policy.yaml",
            "project.md",
            "sessions/README.md",
            "tickets/README.md",
            "workflow/end.md",
            "workflow/init.md",
            "workflow/new.md",
            "workflow/qa.md",
            "workflow/release.md",
            "workflow/start.md",
            "workflow/work.md",
        ]
    );
    assert_eq!(f.git(&bare, &["show", "main:workflow/start.md"]), "ours");
    assert_eq!(count(), (before + 1).to_string());

    // Re-run with the manifest and the clone in place: nothing to add.
    let manifest = fs::read(f.app.join(".hive/project.yaml")).expect("manifest");
    let out = ok(init_at(&f, remote, "main").0);
    assert!(!out.contains("added "), "{out}");
    assert_eq!(count(), (before + 1).to_string());
    assert_eq!(
        fs::read(f.app.join(".hive/project.yaml")).expect("manifest"),
        manifest
    );

    let mut dry_run = f.command(&["setup", "--dry-run"]);
    dry_run.env("HIVE_CONTEXT_DIR", &ctx);
    let preview = ok(run(dry_run, ""));
    assert!(
        preview.contains("hook guard: builtin guard_tool (blocking)"),
        "{preview}"
    );

    // Re-run still reaches the seeding, and leaves the existing clone alone.
    f.git(
        &f.context,
        &["pull", "-q", bare.to_str().expect("utf8"), "main"],
    );
    f.git(&f.context, &["rm", "-q", "workflow/end.md"]);
    commit_context(&f);
    f.git(
        &f.context,
        &["push", "-q", bare.to_str().expect("utf8"), "HEAD:main"],
    );
    let head = f.git(&ctx, &["rev-parse", "HEAD"]);
    let out = ok(init_at(&f, remote, "main").0);
    assert!(out.contains("added workflow/end.md"), "{out}");
    assert_eq!(f.git(&ctx, &["rev-parse", "HEAD"]), head);
    let leftovers = fs::read_dir(f.tmp.path()).expect("list").filter(|e| {
        e.as_ref()
            .expect("entry")
            .file_name()
            .to_string_lossy()
            .contains(".init-")
    });
    assert_eq!(leftovers.count(), 0);
}

#[test] // HIVE-049 G1
fn init_adds_new_workflows_and_keeps_a_custom_one() {
    let f = Fixture::new();
    fs::create_dir_all(f.context.join("workflow")).expect("mkdir");
    let seed = Path::new(env!("CARGO_MANIFEST_DIR")).join("seed/workflow");
    for name in ["start.md", "new.md", "work.md", "end.md"] {
        fs::copy(seed.join(name), f.context.join("workflow").join(name)).expect("seed");
    }
    fs::write(f.context.join("workflow/qa.md"), "ours\n").expect("custom");
    commit_context(&f);
    let (remote, bare) = new_remote(&f, Some("main"));

    let out = ok(init_at(&f, remote, "main").0);
    assert!(out.contains("added workflow/init.md"), "{out}");
    assert!(out.contains("added workflow/release.md"), "{out}");
    assert!(!out.contains("added workflow/qa.md"), "{out}");
    assert_eq!(f.git(&bare, &["show", "main:workflow/qa.md"]), "ours");

    let head = f.git(&bare, &["rev-parse", "main"]);
    let out = ok(init_at(&f, remote, "main").0);
    assert!(!out.contains("added "), "{out}");
    assert_eq!(f.git(&bare, &["rev-parse", "main"]), head);
}

#[test]
fn init_refuses_to_add_through_a_symlink_out_of_the_context_repo() {
    let f = Fixture::new();
    let outside = f.tmp.path().join("outside");
    fs::create_dir(&outside).expect("mkdir");
    std::os::unix::fs::symlink(&outside, f.context.join("workflow")).expect("symlink");
    commit_context(&f);
    let (remote, bare) = new_remote(&f, Some("main"));
    let before = f.git(&bare, &["for-each-ref"]);
    let (out, ctx) = init_at(&f, remote, "main");
    let err = fails(out);
    assert!(err.contains("outside the context repo"), "{err}");
    assert_eq!(fs::read_dir(&outside).expect("list").count(), 0);
    assert_eq!(f.git(&bare, &["for-each-ref"]), before);
    assert!(!ctx.exists());
    assert!(!f.app.join(".hive").exists());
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
         minimum_version: 1.0.0\nworkflow:\n  profile: standard\n  \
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
fn hook_dispatch_guard_exit_codes() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/guard");
    let f = Fixture::new();
    hook_policy(&f, GUARD_POLICY);
    for entry in fs::read_dir(&dir).expect("hook fixtures") {
        let text = fs::read_to_string(entry.expect("entry").path()).expect("read");
        let case: serde_json::Value = serde_json::from_str(&text).expect("json");
        let adapter = case["adapter"].as_str().expect("adapter");
        let (code, _, stderr) = dispatch(&f, adapter, case["stdin"].as_str().expect("stdin"));
        assert_eq!(
            code.map(i64::from),
            case["exit"].as_i64(),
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
            let first = format!("detached {agent}: {}", rel(agent));
            assert_eq!(out.lines().next(), Some(first.as_str()), "{at}");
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
fn earlier_and_shared_entries() {
    let matcher = "Edit|Write|NotebookEdit|MultiEdit|Bash|PowerShell|Monitor";
    let lint = serde_json::json!({"type": "command", "command": "my-lint"});
    let group =
        |hooks: &[&serde_json::Value]| serde_json::json!({"matcher": matcher, "hooks": hooks});
    let file = |groups: &[serde_json::Value]| serde_json::json!({"hooks": {"PreToolUse": groups}});
    for case in ["L1", "L2", "L3"] {
        let f = Fixture::new();
        let bin = fake_bin(&f, "provider", "2.1.348 (Claude Code)");
        let earlier = serde_json::json!({"type": "command", "onFailure": "block",
            "command": format!("'{}' hook dispatch --adapter claude", env!("CARGO_BIN_EXE_hive"))});
        let (groups, kept) = match case {
            "L1" => (vec![group(&[&earlier])], vec![]),
            "L2" => (vec![group(&[&lint, &earlier])], vec![group(&[&lint])]),
            _ => (vec![group(&[&earlier]), group(&[&earlier])], vec![]),
        };
        let path = target(&f, "claude");
        put(&path, &file(&groups).to_string());
        let json = || -> serde_json::Value {
            serde_json::from_str(&fs::read_to_string(&path).expect("read")).expect("json")
        };

        ok(attach(&f, "attach", "claude", &bin));
        let text = fs::read_to_string(&path).expect("read");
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
        out.lines().next(),
        Some("Claude: your own guard is active; Hive guard not added")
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
        fs::remove_file(&config).expect("drop the attached MCP entry");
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

/// Sends initialize, notifications/initialized, then each request; reads one reply line per
/// request and returns each "result". Stdin EOF must end the server with success.
fn mcp_requests(
    command: Command,
    requests: &[(&str, serde_json::Value)],
) -> Vec<serde_json::Value> {
    let mut wrapped = Command::new("/usr/bin/timeout");
    wrapped
        .arg("30")
        .arg(command.get_program())
        .args(command.get_args());
    for (key, value) in command.get_envs() {
        match value {
            Some(value) => wrapped.env(key, value),
            None => wrapped.env_remove(key),
        };
    }
    if let Some(dir) = command.get_current_dir() {
        wrapped.current_dir(dir);
    }
    let mut child = wrapped
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("run hive mcp");
    let mut stdin = child.stdin.take().expect("stdin");
    let mut stdout = BufReader::new(child.stdout.take().expect("stdout"));
    let mut send = |message: serde_json::Value| writeln!(stdin, "{message}").expect("request");
    let mut recv = |id: usize| {
        let mut line = String::new();
        stdout.read_line(&mut line).expect("reply");
        let reply: serde_json::Value =
            serde_json::from_str(&line).unwrap_or_else(|e| panic!("{id}: {e}: {line:?}"));
        assert_eq!(reply["id"], id, "{reply}");
        reply["result"].clone()
    };
    let client = serde_json::json!({"protocolVersion": "2025-03-26", "capabilities": {},
        "clientInfo": {"name": "t", "version": "0"}});
    send(serde_json::json!({"jsonrpc": "2.0", "id": 0, "method": "initialize", "params": client}));
    recv(0);
    send(serde_json::json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    let mut results = Vec::new();
    for (id, (method, params)) in (1..).zip(requests) {
        send(serde_json::json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        results.push(recv(id));
    }
    drop(stdin);
    let mut rest = String::new();
    stdout.read_to_string(&mut rest).expect("stdout");
    let out = child.wait_with_output().expect("wait for hive mcp");
    assert!(out.status.success(), "{out:?}");
    assert_eq!(rest, "");
    results
}

/// One `tools/call` per entry, over stdio; returns each call's "result".
fn mcp_calls(command: Command, calls: &[(&str, serde_json::Value)]) -> Vec<serde_json::Value> {
    let requests: Vec<_> = calls
        .iter()
        .map(|(name, arguments)| {
            let params = serde_json::json!({"name": name, "arguments": arguments});
            ("tools/call", params)
        })
        .collect();
    mcp_requests(command, &requests)
}

#[test]
fn g3_mcp_stdio_serves_workflow_and_identity() {
    let f = Fixture::new();
    f.manifest(MANIFEST);
    put(
        &f.context.join("workflow/start.md"),
        "---\ndescription: \"Start\"\n---\nList the tickets.\n",
    );
    commit_all(&f, &f.context);
    f.git(&f.context, &["push", "-q", "origin", "main"]);
    let mcp = || {
        let mut command = Command::new(env!("CARGO_BIN_EXE_hive"));
        command
            .args(["mcp", "--app"])
            .arg(&f.app)
            .arg("--context")
            .arg(&f.context)
            // Not the app repo: the identity must come from `--app`.
            .current_dir(f.tmp.path());
        isolated(&mut command, f.tmp.path());
        command.env_remove("HIVE_TOKENS").env_remove("PORT");
        command.env("HIVE_STATE_DIR", state(&f));
        command
    };

    let listed = mcp_requests(mcp(), &[("tools/list", serde_json::json!({}))]);
    let tools = listed[0]["tools"].as_array().expect("tools");
    assert!(
        tools.iter().any(|tool| tool["name"] == "hive_workflow"),
        "{tools:?}"
    );

    let results = mcp_calls(
        mcp(),
        &[
            ("hive_workflow", serde_json::json!({"name": "start"})),
            ("hive_whoami", serde_json::json!({})),
        ],
    );
    let text = |i: usize| results[i]["content"][0]["text"].as_str().expect("text");
    assert!(text(0).contains("List the tickets."), "{results:?}");
    let who: serde_json::Value = serde_json::from_str(text(1)).expect("json");
    assert_eq!(who["name"], "Ann", "{who}");
    assert_eq!(who["email"], "ann@example.com", "{who}");
}

/// The files `hive attach` owns outright, per agent.
const HARNESS: [&str; 18] = [
    ".claude/skills/hive-start/SKILL.md",
    ".claude/skills/hive-new/SKILL.md",
    ".claude/skills/hive-work/SKILL.md",
    ".claude/skills/hive-end/SKILL.md",
    ".claude/skills/hive-init/SKILL.md",
    ".claude/skills/hive-qa/SKILL.md",
    ".claude/skills/hive-release/SKILL.md",
    ".claude/agents/hands-careful.md",
    ".claude/agents/hands-mechanical.md",
    ".agents/skills/hive-start/SKILL.md",
    ".agents/skills/hive-new/SKILL.md",
    ".agents/skills/hive-work/SKILL.md",
    ".agents/skills/hive-end/SKILL.md",
    ".agents/skills/hive-init/SKILL.md",
    ".agents/skills/hive-qa/SKILL.md",
    ".agents/skills/hive-release/SKILL.md",
    ".codex/agents/hands-careful.toml",
    ".codex/agents/hands-mechanical.toml",
];

#[test]
fn g4_attach_writes_the_agent_harness() {
    let f = Fixture::new();
    let bin = f.tmp.path().join("bin");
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
    let hive = |args: &[&str]| {
        let mut command = f.command(args);
        command
            .env("PATH", &bin)
            .env("HIVE_STATE_DIR", state(&f))
            .env_remove("CLAUDE_BIN")
            .env_remove("CODEX_BIN");
        ok(run(command, ""))
    };
    let status = || f.git(&f.app, &["status", "--porcelain"]);
    let foreign = f.app.join(".claude/agents/hands-careful.md");
    let mcp = f.app.join(".mcp.json");
    let toml = f.app.join(".codex/config.toml");
    let mcp_text = "{\"mcpServers\":{\"other\":{\"command\":\"x\"}}}";
    let toml_text = "model = \"m\"\n";
    put(&foreign, "mine\n");
    put(&mcp, mcp_text);
    put(&toml, toml_text);

    let out = hive(&["attach"]);
    for want in [
        "attached claude: ",
        "attached codex: ",
        "kept .claude/agents/hands-careful.md: not written by Hive",
        "wrote .mcp.json",
        "wrote .codex/config.toml",
        "Codex: trust this project",
    ] {
        assert!(out.contains(want), "{want}: {out}");
    }
    for rel in HARNESS {
        assert!(f.app.join(rel).is_file(), "{rel}: {out}");
    }
    assert_eq!(fs::read_to_string(&foreign).expect("read"), "mine\n");
    let skill = fs::read_to_string(f.app.join(HARNESS[2])).expect("skill");
    assert!(skill.starts_with("---\nname: hive-work\ndescription: \""));
    assert!(skill.contains(r#"{"name": "work", "args": {"key": "<ticket key>"}}"#));
    for (name, call) in [
        ("init", r#"{"name": "init"}"#),
        ("qa", r#"{"name": "qa", "args": {"key": "<ticket key>"}}"#),
        ("release", r#"{"name": "release"}"#),
    ] {
        for root in [".claude", ".agents"] {
            let rel = format!("{root}/skills/hive-{name}/SKILL.md");
            let skill = fs::read_to_string(f.app.join(&rel)).expect("skill");
            assert!(skill.contains(call), "{rel}: {skill}");
        }
    }
    let servers: serde_json::Value =
        serde_json::from_slice(&fs::read(&mcp).expect("read")).expect("json");
    assert_eq!(servers["mcpServers"]["other"]["command"], "x");
    let entry = &servers["mcpServers"]["hive"];
    assert_eq!(entry["type"], "stdio", "{entry}");
    assert_eq!(entry["args"][0], "mcp", "{entry}");
    assert_eq!(entry["args"][4], f.context.to_str().expect("utf8"));
    let config = fs::read_to_string(&toml).expect("read");
    assert!(config.starts_with(toml_text), "{config}");
    assert!(
        config.contains("[mcp_servers.hive]\ncommand = \""),
        "{config}"
    );
    assert!(!config.contains("hook dispatch"), "{config}");
    assert_eq!(status(), "");

    let owned: Vec<PathBuf> = HARNESS
        .iter()
        .map(|rel| f.app.join(rel))
        .chain([mcp.clone(), toml.clone()])
        .collect();
    let snaps = || owned.iter().map(|p| snap(p)).collect::<Vec<_>>();
    let before = snaps();
    let out = hive(&["attach"]);
    assert!(!out.contains("wrote "), "{out}");
    assert_eq!(snaps(), before);

    hive(&["detach"]);
    assert_eq!(fs::read_to_string(&mcp).expect("read"), mcp_text);
    assert_eq!(fs::read_to_string(&toml).expect("read"), toml_text);
    assert_eq!(fs::read_to_string(&foreign).expect("read"), "mine\n");
    for rel in HARNESS.iter().filter(|rel| !foreign.ends_with(rel)) {
        assert!(!f.app.join(rel).exists(), "{rel}");
    }
    assert!(!f.app.join(".agents").exists());
    assert!(!f.app.join(".claude/skills").exists());
    assert_eq!(status(), "");

    // A user edit made while attached survives; only Hive's entry goes.
    hive(&["attach"]);
    for (path, from, to) in [(&mcp, "\"x\"", "\"y\""), (&toml, "\"m\"", "\"n\"")] {
        let text = fs::read_to_string(path).expect("read");
        put(path, &text.replace(from, to));
    }
    hive(&["detach"]);
    let kept = fs::read_to_string(&mcp).expect("read");
    assert!(kept.contains("\"y\"") && !kept.contains("hive"), "{kept}");
    let kept = fs::read_to_string(&toml).expect("read");
    assert!(kept.contains("\"n\"") && !kept.contains("hive"), "{kept}");

    // A tracked file is never written.
    put(&mcp, mcp_text);
    f.git(&f.app, &["add", "-f", ".mcp.json"]);
    let out = hive(&["attach"]);
    assert!(out.contains("skipped .mcp.json: tracked in git"), "{out}");
    assert_eq!(fs::read_to_string(&mcp).expect("read"), mcp_text);
}

fn find_file(dir: &Path, name: &str) -> Option<PathBuf> {
    fs::read_dir(dir).ok()?.flatten().find_map(|entry| {
        let path = entry.path();
        if path.is_dir() {
            return find_file(&path, name);
        }
        (entry.file_name() == name).then_some(path)
    })
}

#[test]
fn attach_and_detach_keep_a_generated_file_edited_since_attach() {
    let f = Fixture::new();
    let bin = fake_bin(&f, "provider", "2.1.348 (Claude Code)");
    ok(attach(&f, "attach", "claude", &bin));
    let rel = ".claude/skills/hive-work/SKILL.md";
    let skill = f.app.join(rel);
    let generated = fs::read_to_string(&skill).expect("skill");
    let edited = format!("{generated}my note\n");
    put(&skill, &edited);

    let kept = format!("kept {rel}: edited since attach");
    for verb in ["attach", "detach", "attach"] {
        let out = ok(attach(&f, verb, "claude", &bin));
        assert!(out.contains(&kept), "{verb}: {out}");
        assert_eq!(fs::read_to_string(&skill).expect("read"), edited, "{verb}");
    }

    // An unedited file from an older binary: its text differs, but it is the recorded one.
    let older = generated.replace("Call the", "Run the");
    put(&skill, &older);
    let records = find_file(&state(&f), "files.attached.json").expect("records");
    let text = fs::read_to_string(&records).expect("records");
    let sha = |s: &str| {
        use sha2::{Digest, Sha256};
        Sha256::digest(s)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    };
    assert!(text.contains(&sha(&generated)), "{text}");
    put(&records, &text.replace(&sha(&generated), &sha(&older)));
    let out = ok(attach(&f, "attach", "claude", &bin));
    assert!(out.contains(&format!("updated {rel}")), "{out}");
    assert_eq!(fs::read_to_string(&skill).expect("read"), generated);
    ok(attach(&f, "detach", "claude", &bin));
    assert!(!skill.exists());
    assert!(no_sidecar(&state(&f)));
}

#[test]
fn reattach_adds_new_skills_and_detach_removes_them() {
    let f = Fixture::new();
    let bin = fake_bin(&f, "provider", "2.1.348 (Claude Code)");
    ok(attach(&f, "attach", "claude", &bin));
    let dirs = ["init", "qa", "release"].map(|n| format!(".claude/skills/hive-{n}"));
    for dir in &dirs {
        fs::remove_dir_all(f.app.join(dir)).expect("remove");
    }
    let out = ok(attach(&f, "attach", "claude", &bin));
    for dir in &dirs {
        assert!(out.contains(&format!("wrote {dir}/SKILL.md")), "{out}");
    }
    ok(attach(&f, "detach", "claude", &bin));
    for dir in &dirs {
        assert!(!f.app.join(dir).exists(), "{dir}");
    }
    assert!(no_sidecar(&state(&f)));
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

    ok(run(hive(&clone, &["attach"]), ""));
    ok(run(hive(&clone, &["doctor"]), ""));

    // HIVE-046 G4: run exactly what attach registered, as the agent would.
    let registered = fs::read(clone.join(".mcp.json")).expect("read .mcp.json");
    let registered: serde_json::Value = serde_json::from_slice(&registered).expect("json");
    let entry = &registered["mcpServers"]["hive"];
    let mut server = Command::new(entry["command"].as_str().expect("command"));
    for arg in entry["args"].as_array().expect("args") {
        server.arg(arg.as_str().expect("arg"));
    }
    server.current_dir(&clone).env("PATH", &bin);
    isolated(&mut server, root);
    let workflow = |name: &str, args: serde_json::Value| {
        let arguments = serde_json::json!({"name": name, "args": args});
        ("hive_workflow", arguments)
    };
    let results = mcp_calls(
        server,
        &[
            workflow("start", serde_json::json!({})),
            workflow("new", serde_json::json!({"title": "First ticket"})),
            workflow("work", serde_json::json!({"key": "APP-1"})),
            workflow("end", serde_json::json!({})),
            workflow("init", serde_json::json!({})),
            workflow("qa", serde_json::json!({"key": "APP-1"})),
            workflow("release", serde_json::json!({})),
        ],
    );
    // What each rendered prompt must hold; "" means any non-empty text.
    for (result, want) in results
        .iter()
        .zip(["", "First ticket", "APP-1", "", "", "APP-1", ""])
    {
        assert_ne!(result["isError"], true, "{result}");
        let text = result["content"][0]["text"].as_str().expect("text");
        assert!(!text.is_empty() && text.contains(want), "{want}: {result}");
    }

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

#[test]
fn init_updates_shipped_prompts_and_keeps_customized_ones() {
    let old_work = include_str!("fixtures/prompts/work-1.0.0.md");
    let old_end = include_str!("fixtures/prompts/end-1.0.0.md");
    let new_work = include_str!("../seed/workflow/work.md").trim_end();
    let new_end = include_str!("../seed/workflow/end.md").trim_end();
    let published = |end: &str| {
        let f = Fixture::new();
        fs::create_dir_all(f.context.join("workflow")).expect("mkdir");
        fs::write(f.context.join("workflow/work.md"), old_work).expect("work");
        fs::write(f.context.join("workflow/end.md"), end).expect("end");
        commit_context(&f);
        let (remote, bare) = new_remote(&f, Some("main"));
        (f, remote, bare)
    };

    let (f, remote, bare) = published(old_end);
    let out = ok(init_at(&f, remote, "main").0);
    assert!(out.contains("updated workflow/work.md"), "{out}");
    assert!(out.contains("updated workflow/end.md"), "{out}");
    assert_eq!(f.git(&bare, &["show", "main:workflow/work.md"]), new_work);
    assert_eq!(f.git(&bare, &["show", "main:workflow/end.md"]), new_end);

    let (f, remote, bare) = published("ours\n");
    let out = ok(init_at(&f, remote, "main").0);
    assert!(out.contains("updated workflow/work.md"), "{out}");
    assert!(out.contains("kept customized workflow/end.md"), "{out}");
    assert_eq!(f.git(&bare, &["show", "main:workflow/end.md"]), "ours");

    let head = f.git(&bare, &["rev-parse", "main"]);
    let out = ok(init_at(&f, remote, "main").0);
    assert!(!out.contains("updated "), "{out}");
    assert!(out.contains("kept customized workflow/end.md"), "{out}");
    assert_eq!(f.git(&bare, &["rev-parse", "main"]), head);
}
