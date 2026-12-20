//! HIVE-032 live mount check. Needs FUSE, the pinned openai/mcpfs checkout with
//! `cargo fetch --locked` done, and HIVE_MCPFS_SRC pointing at it:
//! `HIVE_MCPFS_SRC=~/src/mcpfs cargo test --locked --test mount_live -- --ignored`

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

const ID: &str = "8caa9d62-963a-4d9b-8f13-16b7f10c7b80";
const REMOTE: &str = "git@github.com:example/app-context.git";
const TOKEN: &str = "live-test-token-0123456789abcdef0123456789";

/// Unmounts and kills on the way out, also when an assert fails.
struct Cleanup {
    children: Vec<Child>,
    mnt: PathBuf,
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        let _ = Command::new("fusermount3")
            .args(["-u", "-q", "--"])
            .arg(&self.mnt)
            .status();
        for child in &mut self.children {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn isolated(command: &mut Command, home: &Path) {
    command
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("HIVE_CONTEXT_DIR");
}

fn git(home: &Path, dir: &Path, args: &[&str]) -> String {
    let mut command = Command::new("git");
    command
        .args(["-c", "user.name=Bob", "-c", "user.email=bob@example.com"])
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .current_dir(dir);
    isolated(&mut command, home);
    let out = command.output().expect("run git");
    assert!(out.status.success(), "{args:?}: {out:?}");
    String::from_utf8_lossy(&out.stdout).trim().into()
}

fn mounted(mnt: &Path) -> bool {
    let table = fs::read_to_string("/proc/self/mountinfo").expect("mountinfo");
    let target = format!(" {} ", mnt.display());
    table.lines().any(|line| line.contains(&target))
}

/// `tools/call` over HTTP, without MCPFS: (is_error, text).
fn native(port: u16, tool: &str, args: serde_json::Value) -> (bool, String) {
    let body = serde_json::json!({
        "jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": {"name": tool, "arguments": args},
    })
    .to_string();
    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect");
    write!(
        stream,
        "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {TOKEN}\r\n\
         Content-Type: application/json\r\nAccept: application/json, text/event-stream\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .expect("send");
    let mut reply = String::new();
    stream.read_to_string(&mut reply).expect("reply");
    let json = &reply[reply.find('{').expect("json")..=reply.rfind('}').expect("json")];
    let value: serde_json::Value = serde_json::from_str(json).expect("json reply");
    let result = &value["result"];
    let text = result["content"][0]["text"].as_str().expect(&reply);
    (result["isError"] == true, text.into())
}

/// Serves on the first port that binds; the server itself does the binding.
fn serve(command: impl Fn() -> Command) -> (Child, u16) {
    let first = 20_000 + (std::process::id() % 20_000) as u16;
    for port in first..first + 20 {
        let mut child = command()
            .env("PORT", port.to_string())
            .stdout(Stdio::piped())
            .spawn()
            .expect("serve");
        let mut line = String::new();
        BufReader::new(child.stdout.take().expect("stdout"))
            .read_line(&mut line)
            .expect("read");
        if line.starts_with("hive listening") {
            return (child, port);
        }
        let _ = child.wait();
    }
    panic!("hive serve did not start");
}

#[test]
#[ignore = "needs FUSE and HIVE_MCPFS_SRC"]
fn live_mount_is_read_only_and_tools_match_native() {
    let source = std::env::var_os("HIVE_MCPFS_SRC").expect("HIVE_MCPFS_SRC");
    let real_home = PathBuf::from(std::env::var_os("HOME").expect("HOME"));
    let toolchain = |name: &str, dir: &str| {
        std::env::var_os(name).unwrap_or_else(|| real_home.join(dir).into())
    };

    let tmp = tempfile::tempdir().expect("temp dir");
    let root = tmp.path().canonicalize().expect("canonical");
    let [context, app, state, runtime, mnt] =
        ["context", "app", "state", "runtime", "mnt"].map(|name| root.join(name));
    git(
        &root,
        &root,
        &["init", "-q", "--bare", "-b", "main", "origin.git"],
    );
    git(&root, &root, &["clone", "-q", "origin.git", "context"]);
    git(
        &root,
        &context,
        &["symbolic-ref", "HEAD", "refs/heads/main"],
    );
    fs::write(
        context.join("project.md"),
        "---\nticket_key: \"APP\"\n---\nseed\n",
    )
    .expect("seed");
    fs::create_dir_all(context.join("policy")).expect("mkdir");
    fs::write(context.join("policy/PROJECT.md"), "# Policy\n").expect("policy");
    git(&root, &context, &["add", "-A"]);
    git(&root, &context, &["commit", "-qm", "seed"]);
    git(&root, &context, &["push", "-q", "origin", "main"]);
    let mapping = format!("url.{}.insteadOf", root.join("origin.git").display());
    git(&root, &root, &["config", "--global", &mapping, REMOTE]);
    git(&root, &context, &["remote", "set-url", "origin", REMOTE]);
    git(&root, &root, &["init", "-q", "app"]);
    fs::create_dir_all(app.join(".hive")).expect("mkdir");
    let manifest = format!(
        "schema_version: 2\nproject_id: {ID}\nproject_key: APP\ncontext:\n  remote: {REMOTE}\n  branch: main\nruntime:\n  minimum_version: 1.0.0\nworkflow:\n  profile: standard\n  policy_ref: policy/PROJECT.md\n"
    );
    fs::write(app.join(".hive/project.yaml"), manifest).expect("manifest");
    for dir in [&runtime, &mnt] {
        fs::create_dir(dir).expect("mkdir");
    }
    fs::set_permissions(&runtime, fs::Permissions::from_mode(0o700)).expect("chmod");

    let hive = |args: &[&str]| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_hive"));
        command.args(args).current_dir(&app);
        isolated(&mut command, &root);
        command
            .env("HIVE_CONTEXT_DIR", &context)
            .env("HIVE_STATE_DIR", &state)
            .env("XDG_RUNTIME_DIR", &runtime)
            .env("CARGO_HOME", toolchain("CARGO_HOME", ".cargo"))
            .env("RUSTUP_HOME", toolchain("RUSTUP_HOME", ".rustup"))
            // Set by `cargo test`; mcpfs picks its own toolchain.
            .env_remove("RUSTUP_TOOLCHAIN");
        command
    };

    // The receipt `hive setup` writes after approval.
    let preview = hive(&["setup", "--dry-run"]).output().expect("setup");
    let preview = String::from_utf8_lossy(&preview.stdout).into_owned();
    let hash = preview
        .lines()
        .find_map(|line| line.strip_prefix("bundle: "))
        .expect(&preview);
    let trust = state.join("trust");
    fs::create_dir_all(&trust).expect("mkdir");
    let receipt = trust.join(format!("{ID}.json"));
    let text = serde_json::json!({
        "project_id": ID, "context_remote": REMOTE, "context_branch": "main", "bundle_hash": hash,
    });
    fs::write(&receipt, text.to_string()).expect("receipt");
    fs::set_permissions(&receipt, fs::Permissions::from_mode(0o600)).expect("chmod");

    let mut cleanup = Cleanup {
        children: Vec::new(),
        mnt: mnt.clone(),
    };
    let tokens = serde_json::json!({TOKEN: {"name": "Ann", "email": "ann@example.com"}});
    let (server, port) = serve(|| {
        let mut command = hive(&["serve"]);
        command.env("HIVE_TOKENS", tokens.to_string());
        command
    });
    cleanup.children.push(server);

    let mount_args = |token: &str| {
        let mut command = hive(&["mount", "--experimental", "--mcpfs-src"]);
        command
            .arg(&source)
            .args(["--port", &port.to_string()])
            .arg(&mnt)
            .env("HIVE_TOKEN", token);
        command
    };

    // A bad token fails and leaves nothing mounted.
    let out = mount_args("wrong-token-wrong-token-wrong-token")
        .output()
        .expect("mount");
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.starts_with("mcpfs failed"), "{err}");
    assert!(!err.contains("wrong-token"), "{err}");
    assert!(!mounted(&mnt));

    let child = mount_args(TOKEN).spawn().expect("mount");
    cleanup.children.push(child);
    let started = Instant::now();
    while !mounted(&mnt) {
        assert!(started.elapsed() < Duration::from_secs(300), "no mount");
        let exited = cleanup.children[1].try_wait().expect("wait");
        assert!(exited.is_none(), "hive mount exited: {exited:?}");
        std::thread::sleep(Duration::from_millis(100));
    }

    let head = || git(&root, &context, &["rev-parse", "HEAD"]);
    let status = || git(&root, &context, &["status", "--porcelain", "-uall"]);
    let before = head();
    let tool = |name: &str| mnt.join("tools").join(name);
    assert!(tool("hive_read").is_file());

    // The filesystem itself is read-only.
    let script = tool("hive_read");
    for (program, args) in [
        ("touch", vec![mnt.join("new")]),
        ("mv", vec![script.clone(), mnt.join("moved")]),
        ("rm", vec![script.clone()]),
    ] {
        let out = Command::new(program)
            .args(&args)
            .env("LC_ALL", "C")
            .output()
            .expect("run");
        assert!(!out.status.success(), "{program}: {out:?}");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.contains("Read-only file system"), "{program}: {err}");
    }
    let opened = fs::OpenOptions::new().write(true).open(&script);
    let errno = opened.expect_err("opened for write").raw_os_error();
    assert_eq!(errno, Some(30), "EROFS");
    let table = fs::read_to_string("/proc/self/mountinfo").expect("mountinfo");
    let target = format!(" {} ", mnt.display());
    let row = table
        .lines()
        .find(|line| line.contains(&target))
        .expect("row");
    let options: Vec<&str> = row.split([' ', ',']).collect();
    assert!(options.contains(&"default_permissions"), "{row}");
    assert!(!options.contains(&"allow_other"), "{row}");
    assert_eq!((head(), status()), (before.clone(), String::new()));

    let call = |name: &str, args: &[&str]| -> Output {
        Command::new(tool(name)).args(args).output().expect("tool")
    };
    let both = |out: &Output| {
        [&out.stdout, &out.stderr]
            .map(|bytes| String::from_utf8_lossy(bytes).into_owned())
            .concat()
    };

    let out = call("hive_read", &["--path", "project.md"]);
    let (failed, text) = native(port, "hive_read", serde_json::json!({"path": "project.md"}));
    assert!(!failed && out.status.success(), "{out:?}");
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim_end(), text);

    // The same write through the mount and natively: same content, author and result shape.
    let write = [
        "--path",
        "notes/mount.md",
        "--content",
        "same",
        "--message",
        "add",
    ];
    let out = call("hive_write", &write);
    assert!(out.status.success(), "{out:?}");
    let via_mount: serde_json::Value = serde_json::from_slice(&out.stdout).expect("json");
    assert_eq!(via_mount["commit"], head());
    let args = serde_json::json!({"path": "notes/native.md", "content": "same", "message": "add"});
    let (failed, text) = native(port, "hive_write", args);
    assert!(!failed, "{text}");
    let via_native: serde_json::Value = serde_json::from_str(&text).expect("json");
    assert_eq!(via_native["commit"], head());
    assert_eq!(via_mount["version"], via_native["version"]);
    let log = git(&root, &context, &["log", "-2", "--format=%s|%an|%ae"]);
    assert_eq!(log, "add|Ann|ann@example.com\nadd|Ann|ann@example.com");

    // Denied the same way as natively.
    let before = head();
    let denied = [
        "--path",
        "runs/x.json",
        "--content",
        "{}",
        "--message",
        "no",
    ];
    let out = call("hive_write", &denied);
    let args = serde_json::json!({"path": "runs/x.json", "content": "{}", "message": "no"});
    let (failed, text) = native(port, "hive_write", args);
    assert!(failed && !out.status.success(), "{out:?}");
    assert!(both(&out).contains(&text), "{out:?} != {text}");
    assert_eq!((head(), status()), (before, String::new()));

    let out = hive(&["unmount"]).arg(&mnt).output().expect("unmount");
    assert!(out.status.success(), "{out:?}");
    assert!(!mounted(&mnt));
    let status = cleanup.children[1].wait().expect("wait");
    assert!(status.success(), "{status:?}");
    let records = fs::read_dir(runtime.join("hive/mounts")).expect("records");
    assert_eq!(records.count(), 0);
}
