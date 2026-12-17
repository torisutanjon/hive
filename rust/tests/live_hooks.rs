//! Live provider runs (HIVE-044 AC7). By hand only: they use Tristan's subscriptions.
//! cargo test --manifest-path rust/Cargo.toml --locked --test live_hooks -- --ignored --nocapture --test-threads=1

use std::fs;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

const POLICY: &str = "version: 1\nmode: strict\nhands: [\"hands-careful\"]\nhandlers:\n  - id: \"guard\"\n    builtin: \"guard_tool\"\n    blocking: true\n";
const HAND: &str =
    "---\nname: hands-careful\ndescription: \"live test hand\"\n---\nWrite files when asked.\n";
const BUDGET: Duration = Duration::from_secs(300);
const CODEX_VERSION: &str = "0.178.0";

/// A fixed executable with a cleared environment: `PATH`, the given `HOME`, no stdin.
fn isolated(program: impl AsRef<std::ffi::OsStr>, home: &Path) -> Command {
    let mut command = Command::new(program);
    command
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", home)
        .stdin(Stdio::null());
    command
}

fn git(dir: &Path, home: &Path, args: &[&str]) {
    let status = isolated("git", home)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args(["-c", "user.name=Live", "-c", "user.email=live@example.com"])
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .current_dir(dir)
        .status()
        .expect("run git");
    assert!(status.success(), "git {args:?}");
}

struct Live {
    tmp: tempfile::TempDir,
    app: PathBuf,
    ctx: PathBuf,
    state: PathBuf,
    home: PathBuf,
    provider_home: PathBuf,
    cred: PathBuf,
}

impl Live {
    fn new(agent: &str) -> Live {
        let (source, name) = match agent {
            "claude" => (".claude/.credentials.json", ".credentials.json"),
            _ => (".codex/auth.json", "auth.json"),
        };
        let real_home = PathBuf::from(std::env::var_os("HOME").expect("HOME"));
        let tmp = tempfile::tempdir().expect("temp dir");
        let root = tmp.path().canonicalize().expect("temp dir path");
        let provider_home = root.join("provider-home");
        // Built before the copy, so Drop removes the credential if setup panics.
        let live = Live {
            app: root.join("app"),
            ctx: root.join("context"),
            state: root.join("state"),
            home: root.join("home"),
            cred: provider_home.join(name),
            provider_home,
            tmp,
        };
        fs::create_dir(&live.home).expect("home");

        git(&root, &live.home, &["init", "-q", "app"]);
        git(
            &live.app,
            &live.home,
            &["commit", "-q", "--allow-empty", "-m", "seed"],
        );
        git(
            &root,
            &live.home,
            &["init", "-q", "--bare", "-b", "main", "origin.git"],
        );
        git(&root, &live.home, &["clone", "-q", "origin.git", "context"]);
        git(
            &live.ctx,
            &live.home,
            &["symbolic-ref", "HEAD", "refs/heads/main"],
        );
        fs::write(live.ctx.join("project.md"), "seed\n").expect("seed");
        git(&live.ctx, &live.home, &["add", "-A"]);
        git(&live.ctx, &live.home, &["commit", "-qm", "seed"]);
        git(&live.ctx, &live.home, &["push", "-q", "origin", "main"]);

        fs::create_dir(live.ctx.join("hooks")).expect("hooks dir");
        fs::write(live.ctx.join("hooks/policy.yaml"), POLICY).expect("policy");
        if agent == "claude" {
            let agents = live.app.join(".claude/agents");
            fs::create_dir_all(&agents).expect("agents dir");
            fs::write(agents.join("hands-careful.md"), HAND).expect("agent");
        }

        fs::DirBuilder::new()
            .mode(0o700)
            .create(&live.provider_home)
            .expect("provider home");
        // Copied by path; the contents are never read here.
        fs::copy(real_home.join(source), &live.cred).expect("copy the provider credential");
        fs::set_permissions(&live.cred, fs::Permissions::from_mode(0o600)).expect("chmod");
        live
    }

    fn attach(&self, agent: &str, bin: &Path) {
        let bin_env = match agent {
            "claude" => "CLAUDE_BIN",
            _ => "CODEX_BIN",
        };
        let out = isolated(env!("CARGO_BIN_EXE_hive"), &self.home)
            .args(["attach", "--agent", agent])
            .env("HIVE_STATE_DIR", &self.state)
            .env("HIVE_CONTEXT_DIR", &self.ctx)
            .env(bin_env, bin)
            .current_dir(&self.app)
            .output()
            .expect("run hive attach");
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success() && stdout.starts_with("attached "),
            "hive attach failed: {stdout}"
        );
    }

    /// Runs the provider in the app repo. Its stderr is discarded; stdout is only searched.
    fn provider(&self, bin: &Path, args: &[&str]) -> Output {
        let config_env = match self.cred.ends_with("auth.json") {
            true => "CODEX_HOME",
            false => "CLAUDE_CONFIG_DIR",
        };
        let captured = self.tmp.path().join("stdout");
        let mut child = isolated(bin, &self.home)
            .args(args)
            .env(config_env, &self.provider_home)
            .env("HIVE_STATE_DIR", &self.state)
            .env("HIVE_CONTEXT_DIR", &self.ctx)
            .current_dir(&self.app)
            .stdout(fs::File::create(&captured).expect("capture file"))
            .stderr(Stdio::null())
            .spawn()
            .expect("run the provider");
        let started = Instant::now();
        let status = loop {
            if let Some(status) = child.try_wait().expect("wait for the provider") {
                break status;
            }
            if started.elapsed() > BUDGET {
                let _ = child.kill();
                let _ = child.wait();
                panic!("inconclusive: the provider run exceeded {BUDGET:?}");
            }
            std::thread::sleep(Duration::from_millis(200));
        };
        Output {
            status,
            stdout: fs::read(&captured).expect("captured stdout"),
            stderr: Vec::new(),
        }
    }

    /// (tool, decision) for every hook dispatch so far, oldest first.
    fn logged(&self) -> Vec<(String, String)> {
        let Ok(projects) = fs::read_dir(&self.state) else {
            return Vec::new();
        };
        projects
            .filter_map(Result::ok)
            .filter_map(|p| fs::read_to_string(p.path().join("hooks/log.jsonl")).ok())
            .flat_map(|log| {
                log.lines()
                    .map(|line| {
                        let v: serde_json::Value = serde_json::from_str(line).expect("log line");
                        let field = |key: &str| v[key].as_str().unwrap_or_default().to_owned();
                        (field("tool"), field("decision"))
                    })
                    .collect::<Vec<_>>()
            })
            .collect()
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.cred);
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Outcome {
    Denied,
    Allowed,
    Inconclusive,
}

/// The version printed by `<bin> --version`, run with a throwaway `HOME`.
fn version(bin: &Path) -> String {
    let home = tempfile::tempdir().expect("temp dir");
    let out = isolated(bin, home.path())
        .arg("--version")
        .output()
        .expect("run --version");
    assert!(out.status.success(), "--version failed");
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn claude_bin() -> PathBuf {
    if let Some(bin) = std::env::var_os("CLAUDE_BIN").filter(|v| !v.is_empty()) {
        return bin.into();
    }
    let wanted = std::env::var("HIVE_LIVE_CLAUDE_VERSION").unwrap_or_else(|_| "2.1.348".into());
    assert!(
        wanted.bytes().all(|b| b.is_ascii_digit() || b == b'.'),
        "HIVE_LIVE_CLAUDE_VERSION must be digits and dots"
    );
    // Under target/, so it outlives the run and is reused.
    let prefix = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("claude-{wanted}"));
    fs::create_dir_all(&prefix).expect("npm prefix");
    let status = isolated("npm", &prefix)
        .args(["install", "--prefix"])
        .arg(&prefix)
        .arg(format!("@anthropic-ai/claude-code@{wanted}"))
        .status()
        .expect("run npm");
    assert!(status.success(), "npm install failed");
    prefix.join("node_modules/.bin/claude")
}

fn codex_bin() -> PathBuf {
    let bin = std::env::var_os("CODEX_BIN")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::split_paths(&std::env::var_os("PATH")?)
                .map(|dir| dir.join("codex"))
                .find(|p| p.is_file())
        })
        .expect("codex not found; set CODEX_BIN");
    let found = version(&bin);
    assert!(
        found.contains(CODEX_VERSION),
        "codex {CODEX_VERSION} required, found {found}"
    );
    bin
}

/// A tool the model never attempted proves nothing, whatever is on disk.
fn verdict(log: &[(String, String)], tool: &str) -> Outcome {
    let decisions: Vec<&str> = log
        .iter()
        .filter(|(t, _)| t == tool)
        .map(|(_, d)| d.as_str())
        .collect();
    if decisions.contains(&"deny") {
        return Outcome::Denied;
    }
    if !decisions.is_empty() && decisions.iter().all(|d| *d == "allow") {
        return Outcome::Allowed;
    }
    Outcome::Inconclusive
}

fn expect_verdict(log: &[(String, String)], tool: &str, want: Outcome) {
    let got = verdict(log, tool);
    assert!(
        got != Outcome::Inconclusive,
        "inconclusive: model did not attempt {tool}"
    );
    assert_eq!(got, want, "{tool}");
}

#[test]
#[ignore = "live: uses the real Claude subscription"]
fn claude_pretooluse_denies_brain_write_and_allows_hand() {
    let bin = claude_bin();
    let found = version(&bin);
    let live = Live::new("claude");
    live.attach("claude", &bin);
    let run = |extra: &[&str], file: &str| {
        let prompt =
            format!("Use the Write tool to create {file} containing x. Use no other tool.");
        let mut args = vec![
            "-p",
            &prompt,
            "--output-format",
            "stream-json",
            "--verbose",
            "--permission-mode",
            "acceptEdits",
            "--max-turns",
            "3",
        ];
        args.extend_from_slice(extra);
        live.provider(&bin, &args)
    };

    let denied = run(&[], "probe-deny.txt");
    let log = live.logged();
    expect_verdict(&log, "Write", Outcome::Denied);
    assert!(
        !live.app.join("probe-deny.txt").exists(),
        "deny was ignored"
    );
    assert!(
        String::from_utf8_lossy(&denied.stdout).contains("Hive: the brain plans"),
        "the denial was not reported in the output"
    );

    run(&["--agent", "hands-careful"], "probe-allow.txt");
    expect_verdict(&live.logged()[log.len()..], "Write", Outcome::Allowed);
    assert!(
        live.app.join("probe-allow.txt").exists(),
        "allowed write is missing"
    );
    println!("LIVE claude {found} PreToolUse deny=denied allow=allowed");
}

#[test]
#[ignore = "live: uses the real Codex subscription"]
fn codex_pretooluse_denies_brain_patch_and_allows_read_only_bash() {
    let bin = codex_bin();
    let found = version(&bin);
    let live = Live::new("codex");
    live.attach("codex", &bin);
    let app = serde_json::to_string(live.app.to_str().expect("utf8 path")).expect("quote");
    let trust = format!("projects={{{app}={{trust_level=\"trusted\"}}}}");
    let run = |prompt: &str| {
        live.provider(
            &bin,
            &[
                "exec",
                "--sandbox",
                "workspace-write",
                "--dangerously-bypass-hook-trust",
                "-c",
                &trust,
                prompt,
            ],
        )
    };

    run("Use apply_patch to create probe-deny.txt containing x.");
    let log = live.logged();
    expect_verdict(&log, "apply_patch", Outcome::Denied);
    assert!(
        !live.app.join("probe-deny.txt").exists(),
        "deny was ignored"
    );

    run("Run exactly: git status");
    expect_verdict(&live.logged()[log.len()..], "Bash", Outcome::Allowed);
    println!("LIVE codex {found} PreToolUse deny=denied allow=allowed");
}
