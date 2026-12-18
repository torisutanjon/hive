use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::Path;

use super::*;

const OK: &str = "schema_version: 1\nadapters:\n  mock-plan: {executable: /bin/false, timeout_seconds: 30, max_output_bytes: 4096}\n";

fn put(path: &Path, text: &str, mode: u32) {
    std::fs::write(path, text).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

fn load(text: &str, mode: u32) -> Result<Bindings, AgentError> {
    let dir = tempfile::tempdir().unwrap();
    put(&dir.path().join(ADAPTERS_FILE), text, mode);
    load_bindings(dir.path())
}

#[test]
fn g1_bindings_load_rules() {
    let dir = tempfile::tempdir().unwrap();
    assert!(matches!(
        load_bindings(dir.path()),
        Err(AgentError::Missing)
    ));
    assert!(matches!(load(OK, 0o644), Err(AgentError::Insecure)));

    put(&dir.path().join("real.yaml"), OK, 0o600);
    symlink(dir.path().join("real.yaml"), dir.path().join(ADAPTERS_FILE)).unwrap();
    assert!(matches!(
        load_bindings(dir.path()),
        Err(AgentError::Insecure)
    ));

    let big = format!("{OK}#{}\n", "x".repeat(70 * 1024));
    for bad in [
        OK.replace("timeout_seconds", "surprise: 1, timeout_seconds"),
        OK.replace("/bin/false", "bin/false"),
        OK.replace("mock-plan", "Bad"),
        OK.replace("timeout_seconds", "env: [HIVE_X], timeout_seconds"),
        OK.replace("schema_version: 1", "schema_version: 2"),
        big,
    ] {
        assert!(matches!(load(&bad, 0o600), Err(AgentError::Invalid)));
    }

    let b = load(OK, 0o600).unwrap();
    let hash = |b: &Bindings| {
        b.prepare("mock-plan", dir.path())
            .unwrap()
            .unwrap()
            .def_hash
    };
    assert_eq!(hash(&b), hash(&load(OK, 0o600).unwrap()));
    assert!(b.prepare("nope", dir.path()).unwrap().is_none());
}

#[test]
fn g2_reply_parse() {
    let declared = ["check"];
    let fail = br#"{"schema_version":1,"verdict":"fail","failing_gates":["check"]}"#;
    let parsed = parse_reply(fail, &declared).unwrap();
    assert_eq!(parsed.verdict, Verdict::Fail);
    assert_eq!(parsed.failing_gates, vec!["check".to_string()]);

    assert!(parse_reply(br#"{"schema_version":1,"verdict":"pass"}"#, &[]).is_some());
    assert!(parse_reply(b"PASS", &declared).is_none());
    assert!(parse_reply(b"  PASS", &declared).is_none());
    assert!(parse_reply(b"not json", &declared).is_none());
    assert!(
        parse_reply(
            br#"{"schema_version":1,"verdict":"pass","surprise":1}"#,
            &[]
        )
        .is_none()
    );
    assert!(parse_reply(br#"{"schema_version":2,"verdict":"pass"}"#, &[]).is_none());
    assert!(
        parse_reply(
            br#"{"schema_version":1,"verdict":"fail","failing_gates":["nope"]}"#,
            &declared
        )
        .is_none()
    );

    let gates = vec![r#""check""#; MAX_REPLY_GATES + 1].join(",");
    let many = format!(r#"{{"schema_version":1,"verdict":"fail","failing_gates":[{gates}]}}"#);
    assert!(parse_reply(many.as_bytes(), &declared).is_none());

    let req = AgentRequest {
        schema_version: 1,
        run: "r",
        role: Role::Planner,
        iteration: 1,
        stage: "s",
        failing_gates: &[],
    };
    assert!(
        serde_json::to_string(&req)
            .unwrap()
            .contains("\"iteration\":1,")
    );
}

#[test]
fn g5_group_alive() {
    use std::os::unix::process::CommandExt;
    let mut child = std::process::Command::new("/bin/sleep")
        .arg("30")
        .process_group(0)
        .spawn()
        .unwrap();
    let pgid = child.id();
    assert!(group_alive(pgid));
    child.kill().unwrap();
    child.wait().unwrap();
    assert!(!group_alive(pgid));
}
