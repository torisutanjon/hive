use std::fs;
use std::io::Cursor;
use std::path::Path;
use std::process::Command;
use std::sync::mpsc;
use std::time::Duration;

use super::*;
use crate::security::{self, TrustContext, TrustError};

#[test]
fn g2_manifest_text_parses_and_uuid_is_v4() {
    let id = new_uuid().expect("uuid");
    assert!(config::is_uuid(&id), "{id}");
    assert_eq!(id.chars().nth(14), Some('4'), "{id}");
    let args = InitArgs {
        project_key: "TRUE".into(),
        context_remote: "git@github.com:example/new-context.git".into(),
        branch: "main".into(),
    };
    let text = manifest_text(&id, &args);
    let manifest = config::parse(Path::new(".hive/project.yaml"), &text).expect("manifest");
    assert_eq!(manifest.project_key, "TRUE");
}

/// Runs `trust` with `input` as the terminal; returns the result and what was written.
fn ask(
    state: &Path,
    m: &config::Manifest,
    b: &Bundle,
    input: &str,
) -> (Result<Trust, DomainError>, String) {
    let mut input = Cursor::new(input.as_bytes().to_vec());
    let mut output = Vec::new();
    let tty = Tty {
        input: &mut input,
        output: &mut output,
    };
    let result = trust(state, m, b, Some(tty));
    (result, String::from_utf8(output).expect("utf-8"))
}

fn refused(result: Result<Trust, DomainError>, want: &str) {
    let error = result.expect_err("refusal").to_string();
    assert!(error.contains(want), "{error}");
}

#[test]
fn g3_approval_and_reuse() {
    let tmp = tempfile::tempdir().expect("temp dir");
    let root = tmp.path().join("context");
    let state = tmp.path().join("state");
    for dir in [".git", "commands", "hooks"] {
        fs::create_dir_all(root.join(dir)).expect("dir");
    }
    let lint = "schema_version: 1\nid: lint\nexecutable: /usr/bin/true\nargv: [\"--all\", \"a\\eb\"]\ntimeout_seconds: 5\nmax_output_bytes: 1024\nallowed_stages: []\n";
    fs::write(root.join("commands/lint.yaml"), lint).expect("command");
    fs::write(
        root.join("hooks/policy.yaml"),
        "version: 1\nmode: strict\nhandlers:\n  - id: guard\n    builtin: guard_tool\n    blocking: true\n",
    )
    .expect("policy");
    let id = new_uuid().expect("uuid");
    let args = InitArgs {
        project_key: "APP".into(),
        context_remote: "git@github.com:example/app-context.git".into(),
        branch: "main".into(),
    };
    let m = config::parse(Path::new(".hive/project.yaml"), &manifest_text(&id, &args))
        .expect("manifest");
    let ctx = ContextRepo::new(Git {
        program: "git".into(),
        root: root.clone(),
    })
    .expect("repo");
    let bundle = inspect(&ctx).expect("inspect");

    // 1. declined
    refused(ask(&state, &m, &bundle, "no\n").0, "not approved");
    assert!(!state.join("trust").exists());

    // 2. approved
    let (result, shown) = ask(&state, &m, &bundle, "yes\n");
    assert_eq!(result.expect("approve"), Trust::Approved);
    for want in [
        format!("project: APP {id}"),
        format!("context: {} (main)", args.context_remote),
        format!("bundle: {}", bundle.hash),
        "command lint: /usr/bin/true --all a\\u{1b}b".into(),
        "hook mode strict".into(),
        "hook guard: builtin guard_tool (blocking)".into(),
    ] {
        assert!(shown.contains(&want), "{want:?} not in {shown}");
    }
    let receipt = security::load_receipt(&state, &id)
        .expect("load")
        .expect("receipt");
    assert_eq!(receipt, receipt_of(&m, &bundle));

    // 3. reused
    assert_eq!(
        ask(&state, &m, &bundle, "").0.expect("reuse"),
        Trust::Reused
    );

    // 4. changed bundle
    let path = state.join("trust").join(format!("{id}.json"));
    let before = fs::read(&path).expect("receipt bytes");
    fs::write(
        root.join("commands/lint.yaml"),
        lint.replace("--all", "--fix"),
    )
    .expect("edit");
    let changed = inspect(&ctx).expect("inspect");
    assert_ne!(changed.hash, bundle.hash);
    refused(ask(&state, &m, &changed, "").0, "not approved");
    assert_eq!(fs::read(&path).expect("receipt bytes"), before);
    let expected = TrustContext {
        project_id: id.clone(),
        bundle_hash: changed.hash.clone(),
    };
    assert_eq!(
        security::check(Some(&receipt.trust()), &expected),
        Err(TrustError::Invalid)
    );

    // 5. no terminal
    refused(
        trust(&state, &m, &changed, None),
        "approval needs a terminal",
    );

    // 6. FIFO in the bundle
    let status = Command::new("/usr/bin/mkfifo")
        .arg(root.join("hooks/x"))
        .status()
        .expect("mkfifo");
    assert!(status.success());
    let (send, recv) = mpsc::channel();
    std::thread::spawn(move || send.send(inspect(&ctx).is_err()));
    assert!(recv.recv_timeout(Duration::from_secs(5)).expect("no hang"));
}

#[test]
fn g5_excludes_skip_tracked_and_present() {
    let tmp = tempfile::tempdir().expect("temp dir");
    let app = Git {
        program: "git".into(),
        root: tmp.path().into(),
    };
    app.output(&["init", "-q"]).expect("init");
    fs::create_dir_all(tmp.path().join(".codex")).expect("dir");
    fs::write(tmp.path().join(".codex/hooks.json"), "{}\n").expect("hooks");
    app.output(&["add", ".codex/hooks.json"]).expect("add");
    let file = tmp.path().join(".git/info/exclude");
    fs::create_dir_all(tmp.path().join(".git/info")).expect("info");
    fs::write(&file, "").expect("exclude");

    let rels = [".claude/settings.local.json", ".codex/hooks.json"];
    let (add, conflicts) = excludes(tmp.path(), &rels).expect("excludes");
    assert_eq!(add, ["/.claude/settings.local.json"]);
    assert_eq!(
        conflicts,
        [".codex/hooks.json is tracked; attach would change the tracked diff"]
    );

    // No final newline: the appended line must not join the last one.
    fs::write(&file, "mine").expect("exclude");
    append_excludes(tmp.path(), &add).expect("append");
    let text = fs::read_to_string(&file).expect("read");
    assert_eq!(text, "mine\n/.claude/settings.local.json\n");
    assert!(excludes(tmp.path(), &rels).expect("excludes").0.is_empty());
}

#[test]
fn g6_doctor_context_reports_changed_bundle() {
    let tmp = tempfile::tempdir().expect("temp dir");
    let root = tmp.path().join("context");
    let state = tmp.path().join("state");
    fs::create_dir_all(&root).expect("dir");
    let remote = "git@github.com:example/app-context.git";
    let git = Git {
        program: "git".into(),
        root: root.clone(),
    };
    git.output(&["init", "-q"]).expect("init");
    git.output(&["symbolic-ref", "HEAD", "refs/heads/main"])
        .expect("branch");
    git.output(&["config", "remote.origin.url", remote])
        .expect("origin");
    fs::create_dir_all(root.join("hooks")).expect("dir");
    fs::write(
        root.join("hooks/policy.yaml"),
        "version: 1\nmode: strict\nhandlers:\n  - id: guard\n    builtin: guard_tool\n    blocking: true\n",
    )
    .expect("policy");
    let id = new_uuid().expect("uuid");
    let args = InitArgs {
        project_key: "APP".into(),
        context_remote: remote.into(),
        branch: "main".into(),
    };
    let m = config::parse(Path::new(".hive/project.yaml"), &manifest_text(&id, &args))
        .expect("manifest");
    security::save_receipt(
        &state,
        &security::Receipt {
            project_id: id.clone(),
            context_remote: remote.into(),
            context_branch: "main".into(),
            bundle_hash: "old".into(),
        },
    )
    .expect("receipt");
    let site = Site {
        app_root: tmp.path().into(),
        ctx_path: root,
        state_dir: state,
    };
    let lines = doctor_context(&site, &m);
    assert!(
        lines
            .iter()
            .any(|(ok, line)| !ok && line.contains("bundle changed")),
        "{lines:?}"
    );
}
