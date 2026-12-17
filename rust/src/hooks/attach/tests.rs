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

fn whole(text: &str) -> splice::Span {
    splice::Span {
        start: 0,
        end: text.len(),
    }
}

/// Element spans, or member spans as `remove` wants them (first one from its key).
fn siblings(text: &str) -> Vec<splice::Span> {
    if text.starts_with('[') {
        return splice::elements(text, whole(text)).expect("elements");
    }
    let members = splice::members(text, whole(text)).expect("members");
    let mut spans: Vec<splice::Span> = members.iter().map(|m| m.value).collect();
    if let Some(first) = spans.first_mut() {
        first.start = splice::key_start(text, whole(text));
    }
    spans
}

#[test]
fn root_refuses_array_invalid_dup_at_depth() {
    use splice::SpliceError::{Duplicate, Invalid};
    for text in ["[]", "{", "", "1", "{} x", "\u{feff}{}", "{\"a\":1e999}"] {
        assert!(matches!(splice::root(text), Err(Invalid)), "{text}");
    }
    let deep = format!("{{\"a\":{}{}}}", "[".repeat(5000), "]".repeat(5000));
    assert!(matches!(splice::root(&deep), Err(Invalid)));
    for text in [
        r#"{"a":1,"a":2}"#,
        r#"{"a":{"b":1,"b":2}}"#,
        r#"{"a":[{"b":1,"\u0062":2}]}"#,
    ] {
        assert!(matches!(splice::root(text), Err(Duplicate)), "{text}");
    }
    let ok = r#"{"a":[true,null,-1,2,1.5,"s",{"a":1}]}"#;
    assert!(splice::root(ok).is_ok());
}

#[test]
fn spans_point_at_values() {
    let text = " \r\n{ \"a\" : { \"b\" : [ 1 , \"two\" , {\"c\":null} ] } }\n";
    let at = |s: splice::Span| &text[s.start..s.end];
    let root = splice::root(text).expect("root");
    assert_eq!(at(root), text.trim());
    let a = splice::members(text, root).expect("root members");
    assert_eq!(a[0].key, "a");
    assert_eq!(at(a[0].value), r#"{ "b" : [ 1 , "two" , {"c":null} ] }"#);
    let b = splice::members(text, a[0].value).expect("a members");
    let items = splice::elements(text, b[0].value).expect("elements");
    let raw: Vec<&str> = items.into_iter().map(at).collect();
    assert_eq!(raw, ["1", r#""two""#, r#"{"c":null}"#]);
    let outside = splice::Span {
        start: 0,
        end: text.len() + 1,
    };
    assert!(splice::members(text, outside).is_err());
    assert!(splice::elements(text, outside).is_err());
}

#[test]
fn append_then_remove_is_identity() {
    let cases = [
        "[]",
        "[  ]",
        "[1]",
        "[1,\r\n  2]",
        "{}",
        r#"{"a":1}"#,
        "{\n\t\"a\": 1\n}",
    ];
    for text in cases {
        let item = if text.starts_with('[') {
            r#"{"x":1}"#
        } else {
            r#""k": {"x":1}"#
        };
        let last = siblings(text).last().copied();
        let added = splice::append(text, whole(text), last, item);
        serde_json::from_str::<Value>(&added).expect("still JSON");
        let spans = siblings(&added);
        assert_eq!(spans.len(), siblings(text).len() + 1, "{text}");
        assert_eq!(
            splice::remove(&added, &spans, spans.len() - 1),
            text,
            "{added}"
        );
    }
}

#[test]
fn append_follows_indent_and_eol_and_remove_first() {
    let text = "{\r\n\t\"a\": 1\r\n}";
    let last = siblings(text).last().copied();
    let added = splice::append(text, whole(text), last, r#""k": 2"#);
    assert_eq!(added, "{\r\n\t\"a\": 1,\r\n\t\"k\": 2\r\n}");
    assert_eq!(splice::remove("[1, 2]", &siblings("[1, 2]"), 0), "[2]");
    assert_eq!(splice::remove("[1]", &siblings("[1]"), 9), "[1]");
}

#[test]
fn escaped_keys_and_unicode_spans() {
    let text = r#"{"h\u006foks":{"é":[1]}}"#;
    let root = splice::root(text).expect("root");
    let hooks = splice::members(text, root).expect("root members");
    assert_eq!(hooks[0].key, "hooks");
    let inner = splice::members(text, hooks[0].value).expect("hooks members");
    assert_eq!(inner[0].key, "é");
    let span = inner[0].value;
    assert_eq!(&text[span.start..span.end], "[1]");
}

#[test]
fn root_refuses_serde_private_keys() {
    for text in [
        r#"{"$serde_json::private::RawValue":"{}"}"#,
        r#"{"a":[{"\u0024serde_json::private::Number":"1"}]}"#,
    ] {
        assert!(
            matches!(splice::root(text), Err(splice::SpliceError::Invalid)),
            "{text}"
        );
    }
}

fn pre(hooks: &[Value]) -> Value {
    serde_json::json!({"hooks": {"PreToolUse": [{"matcher": "Bash", "hooks": hooks}]}})
}

fn cmd(c: &str) -> Value {
    serde_json::json!({"type": "command", "command": c})
}

#[test]
fn scan_classifies() {
    let known = ["mine".to_owned()];
    let found = |doc: &Value| scan(doc, &known, "f");
    let owned = found(&pre(&[cmd("mine")])).expect("owned");
    assert!(matches!(
        owned[..],
        [Owned {
            group: 0,
            hook: 0,
            alone: true
        }]
    ));
    let shared = found(&pre(&[cmd("lint"), cmd("mine")])).expect("shared");
    assert!(matches!(
        shared[..],
        [Owned {
            hook: 1,
            alone: false,
            ..
        }]
    ));
    let other = serde_json::json!({"hooks": {"Stop": [{"hooks": [cmd("x hook dispatch")]}]}});
    assert!(matches!(found(&other), Err(AttachError::Ambiguous("f"))));
    let number = pre(&[serde_json::json!({"command": 3})]);
    assert!(found(&number).expect("ignored").is_empty());
}

#[test]
fn edit_and_semantic_agree() {
    let want = group_value(Adapter::Claude, "new", true);
    let add = group_text(Adapter::Claude, "new", true, "", "\n");
    let known = ["mine".to_owned()];
    let mine = cmd("mine");
    let lint = cmd("lint");
    let two = serde_json::json!({"hooks": {"PreToolUse": [
        {"hooks": [mine]}, {"hooks": [mine, mine]}
    ]}});
    let texts = [
        "{}\n".to_owned(),
        "{\n\t\"model\": \"sonnet\"\n}\n".to_owned(),
        "{\r\n  \"hooks\": {\r\n    \"PostToolUse\": []\r\n  },\r\n  \"after\": true\r\n}\r\n"
            .to_owned(),
        r#"{"hooks"  :{ "PreToolUse":[  ]   } ,"z":[1,2]}"#.to_owned(),
        "{ \"hooks\": {} }\n".to_owned(),
        pre(std::slice::from_ref(&mine)).to_string(),
        pre(&[lint, mine.clone()]).to_string(),
        two.to_string(),
    ];
    for text in texts {
        let doc: Value = serde_json::from_str(&text).expect("json");
        let owned = scan(&doc, &known, "f").expect("scan");
        let (new, created) = edit_text(&text, &owned, Some(&add), &[], "f").expect("add");
        self_check(&new, &semantic(&doc, &owned, Some(&want), &[]), "f").expect(&text);
        assert!(!new.contains("\"mine\""), "{new}");

        let doc: Value = serde_json::from_str(&new).expect("json");
        let owned = scan(&doc, &["new".to_owned()], "f").expect("scan");
        let (back, dropped) = edit_text(&new, &owned, None, &created, "f").expect("drop");
        self_check(&back, &semantic(&doc, &owned, None, &dropped), "f").expect(&text);
        assert_eq!(dropped.len(), created.len(), "{back}");
    }
}

#[test]
fn write_checked_refuses_changed_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    let file = dir.path().join("f.json");
    fs::write(&file, "other").expect("write");
    for new in [Some(&b"new"[..]), None] {
        let got = write_checked(&file, Some(b"old"), new, "f");
        assert!(matches!(got, Err(AttachError::Changed("f"))));
    }
    assert_eq!(fs::read(&file).expect("read"), b"other");
    assert_eq!(fs::read_dir(dir.path()).expect("dir").count(), 1);
}

#[test]
fn write_checked_keeps_mode() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().expect("tempdir");
    let file = dir.path().join("f.json");
    fs::write(&file, "old").expect("write");
    fs::set_permissions(&file, fs::Permissions::from_mode(0o640)).expect("chmod");
    write_checked(&file, Some(b"old"), Some(b"new"), "f").expect("write");
    let mode = fs::metadata(&file).expect("meta").permissions().mode();
    assert_eq!(mode & 0o7777, 0o640);
    assert_eq!(fs::read(&file).expect("read"), b"new");
}
