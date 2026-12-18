use std::os::unix::fs::PermissionsExt;
use std::sync::atomic::AtomicBool;

use super::*;
use crate::agents::{ADAPTERS_FILE, AgentError, load_bindings};
use crate::runtime::tests::{Fix, begin, env, fix, good_receipt, now};

const PASS: &str = r#"{"schema_version":1,"verdict":"pass"}"#;

fn say(json: &str) -> Vec<String> {
    vec!["/usr/bin/printf".into(), "%s".into(), json.into()]
}

/// Writes `<state_dir>/adapters.yaml` (0600) and loads it. Each slice is `[executable, argv...]`.
fn bind(
    f: &Fix,
    planner: &[String],
    executor: &[String],
    verifier: &[String],
) -> Result<Bindings, AgentError> {
    let quote = |s: &[String]| serde_json::to_string(s).unwrap();
    let mut yaml = String::from("schema_version: 1\nadapters:\n");
    for (id, cmd) in [
        ("mock-plan", planner),
        ("mock-exec", executor),
        ("mock-verify", verifier),
    ] {
        yaml.push_str(&format!(
            "  {id}: {{executable: {}, argv: {}, env: [\"PATH\"], timeout_seconds: 30, max_output_bytes: 4096}}\n",
            serde_json::to_string(&cmd[0]).unwrap(),
            quote(&cmd[1..]),
        ));
    }
    let path = f.state_dir.join(ADAPTERS_FILE);
    std::fs::write(&path, yaml).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    load_bindings(&f.state_dir)
}

/// run_loop on an already started `looping` run with owner "me", epoch 1.
fn go(f: &Fix, run: &str, b: &Bindings, cancel: &AtomicBool) -> Result<LoopView, DomainError> {
    let (r, n) = (good_receipt(f), &now);
    run_loop(&env(f, "looping", Some(&r), n), b, run, 1, cancel)
}

fn mocks(f: &Fix) -> Result<Bindings, AgentError> {
    let planner = ["/usr/bin/touch".to_string(), "spawned.marker".to_string()];
    bind(f, &planner, &say(PASS), &say(PASS))
}

#[test]
fn g1_invalid_policy_rejected_before_any_spawn() {
    const YAML: &str = "metadata is not valid YAML";
    const RANGE: &str = "loop limit out of range";
    let rows = [
        ("on_exhaustion:", "surprise: 1, on_exhaustion:", YAML),
        ("max_iterations: 3", "max_iterations: 0", RANGE),
        (
            "max_duration_seconds: 60",
            "max_duration_seconds: 14401",
            RANGE,
        ),
        ("on_exhaustion: require_human", "on_exhaustion: retry", YAML),
        (", verifier: mock-verify", "", YAML),
        (
            "planner: mock-plan",
            "planner: Bad/Id",
            "invalid role adapter",
        ),
        ("loop: {", "# {", "no loop policy"),
    ];
    for (from, to, want) in rows {
        let f = fix();
        let path = f.ctx_root.join("workflows/looping/workflow.yaml");
        let yaml = std::fs::read_to_string(&path).unwrap();
        assert!(yaml.contains(from), "{from}");
        std::fs::write(&path, yaml.replace(from, to)).unwrap();
        let v = begin(&f, "looping");
        let b = mocks(&f).unwrap();
        let before = f.journal.read().unwrap();
        let err = go(&f, &v.run, &b, &AtomicBool::new(false))
            .unwrap_err()
            .to_string();
        assert!(err.ends_with(want), "{to}: got {err}");
        assert_eq!(f.journal.read().unwrap(), before, "{to}");
        assert!(!f.app_root.join("spawned.marker").exists(), "{to}");
    }

    let f = fix();
    begin(&f, "looping");
    mocks(&f).unwrap();
    let before = f.journal.read().unwrap();
    let path = f.state_dir.join(ADAPTERS_FILE);
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    let err = load_bindings(&f.state_dir).unwrap_err().to_string();
    assert_eq!(
        err,
        "adapter bindings must be a private regular file (0600)"
    );
    assert_eq!(f.journal.read().unwrap(), before);
    assert!(!f.app_root.join("spawned.marker").exists());
}
