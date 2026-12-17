use super::*;
use serde_json::Value;
use std::fs;
use std::path::Path;

#[test]
fn entry_goldens_match() {
    let cases = [
        (Adapter::Claude, true, "new-claude-block.json"),
        (Adapter::Claude, false, "new-claude-open.json"),
        (Adapter::Codex, false, "new-codex.json"),
    ];
    for (a, block, name) in cases {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/hooks/attach");
        let golden = fs::read_to_string(dir.join(name)).expect("golden");
        let cmd = command("/opt/hive", a, "/ctx");
        let escaped = serde_json::to_string(&cmd).expect("json");
        let want = golden.replace("@CMD@", &escaped[1..escaped.len() - 1]);
        assert_eq!(new_file(a, &cmd, block), want, "{name}");
    }
    let cmd = command("/opt/hive", Adapter::Codex, "/ctx");
    assert!(!new_file(Adapter::Codex, &cmd, true).contains("onFailure"));
}

#[test]
fn command_quotes_paths() {
    let want = r#"'/opt/it'\''s/hive' hook dispatch --adapter claude --context '/c/a'\''b"c'"#;
    let bin = "/opt/it's/hive";
    let ctx = "/c/a'b\"c";
    assert_eq!(command(bin, Adapter::Claude, ctx), want);
    let file = new_file(Adapter::Claude, &command(bin, Adapter::Claude, ctx), true);
    let v: Value = serde_json::from_str(&file).expect("json");
    assert_eq!(v["hooks"]["PreToolUse"][0]["hooks"][0]["command"], want);
}

#[test]
fn parse_version_cases() {
    let parsed = |t| parse_version(t);
    assert_eq!(parsed("2.1.348 (Claude Code)"), Some("2.1.348".to_owned()));
    assert_eq!(parsed("codex-cli 0.178.0"), Some("0.178.0".to_owned()));
    for text in ["v1.2", "", "1.2.3.4", "1..3", "1234567.0.0"] {
        assert_eq!(parsed(text), None, "{text}");
    }
}

#[test]
fn on_failure_threshold() {
    let cases = [
        (Adapter::Claude, Some("2.1.294"), false),
        (Adapter::Claude, Some("2.1.295"), true),
        (Adapter::Claude, Some("2.2.0"), true),
        (Adapter::Claude, None, false),
        (Adapter::Codex, Some("9.9.9"), false),
    ];
    for (a, v, want) in cases {
        assert_eq!(on_failure_block(a, v), want, "{a:?} {v:?}");
    }
}

#[test]
fn probe_garbage_or_missing_is_unverified() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = std::env::var_os("PATH");
    let probe = |bin: Option<&Path>| probe_version(bin, dir.path(), path.as_deref(), dir.path());
    // A child writes each script: a write fd held here could cause ETXTBSY.
    let script = |name: &str, line: &str| {
        let file = dir.path().join(name);
        let status = std::process::Command::new("/bin/sh")
            .args([
                "-c",
                r#"printf '#!/bin/sh\necho "%s"\n' "$2" > "$1" && chmod 700 "$1""#,
                "sh",
            ])
            .arg(&file)
            .arg(line)
            .status()
            .expect("sh");
        assert!(status.success());
        file
    };
    assert_eq!(probe(Some(&script("bad", "nonsense"))), None);
    assert_eq!(
        probe(Some(&script("good", "2.1.348 (Claude Code)"))),
        Some("2.1.348".to_owned())
    );
    assert_eq!(probe(Some(Path::new("/nonexistent"))), None);
    assert_eq!(probe(None), None);
    assert_eq!(
        which("good", Some(dir.path().as_os_str())),
        Some(dir.path().join("good"))
    );
    assert_eq!(which("absent", Some(dir.path().as_os_str())), None);
}

#[test]
fn notices_text() {
    let blocking = Support::Blocking { fail_closed: true };
    assert_eq!(
        notices(Adapter::Claude, Some("2.1.348"), blocking, true),
        ["Claude Code 2.1.348: PreToolUse blocking verified (docs/hook-capabilities.md)"]
    );
    assert_eq!(
        notices(Adapter::Claude, Some("2.1.289"), Support::Advisory, false),
        [
            "Claude Code 2.1.289: advisory only; the hook is not advertised as blocking",
            "Claude Code 2.1.289: below 2.1.295 or unknown, so the guard fails open if it crashes or times out",
        ]
    );
    assert_eq!(
        notices(Adapter::Claude, None, Support::Unverified, false)[0],
        "Claude Code unknown: unverified; the hook is not advertised as blocking"
    );
    for (support, first) in [
        (
            blocking,
            "Codex 1.0.0: PreToolUse blocking verified (docs/hook-capabilities.md)",
        ),
        (
            Support::Advisory,
            "Codex 1.0.0: advisory only; the hook is not advertised as blocking",
        ),
        (
            Support::Unverified,
            "Codex 1.0.0: unverified; the hook is not advertised as blocking",
        ),
    ] {
        assert_eq!(
            notices(Adapter::Codex, Some("1.0.0"), support, false),
            [first, CODEX_TRUST]
        );
    }
}
