use std::sync::Barrier;
use std::time::{Duration, SystemTime};

use tempfile::TempDir;

use super::*;
use crate::storage::Git;
use crate::storage::tests::real_git;

fn fixture(name: &str) -> Vec<u8> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/hooks");
    std::fs::read(dir.join(name)).expect("hook fixture")
}

fn snapshot(policy: &[u8]) -> Vec<(String, Vec<u8>)> {
    vec![("hooks/policy.yaml".into(), policy.to_vec())]
}

fn run(policy: &Policy) -> Evaluation {
    let event = parse(Adapter::Claude, &fixture("claude-read.json")).expect("event");
    evaluate(
        policy,
        &event,
        &Run {
            snapshot: &[],
            digest: bundle_digest(&[]),
            project_id: Some("proj"),
            receipt: None,
            app_root: Path::new("."),
            payload: b"{}",
            child_env: vec![],
        },
    )
}

fn command_policy(mode: &str, events: &str) -> Policy {
    let yaml = format!(
        "version: 1\nmode: {mode}\nhandlers:\n  - id: \"lint\"\n    command: \"lint\"\n    events: {events}\n    blocking: true\n"
    );
    load_policy(&snapshot(yaml.as_bytes())).expect("policy")
}

#[test]
fn same_action_normalizes_equal_across_adapters() {
    let action = |adapter, name: &str| {
        let a = parse(adapter, &fixture(name)).expect("event").action;
        (a.kind, a.paths, a.command)
    };
    let edit = action(Adapter::Claude, "claude-edit.json");
    assert_eq!(edit, action(Adapter::Codex, "codex-patch.json"));
    assert_eq!(edit, (Kind::Write, vec!["src/a.rs".to_owned()], None));
    let bash = action(Adapter::Claude, "claude-bash.json");
    assert_eq!(bash, action(Adapter::Codex, "codex-bash.json"));
    assert_eq!(bash, (Kind::Shell, vec![], Some("git status".to_owned())));
}

#[test]
fn parse_rejects_too_large_null_and_bad_json() {
    let big = vec![b' '; MAX_PAYLOAD + 1];
    assert!(matches!(
        parse(Adapter::Claude, &big),
        Err(HookError::TooLarge)
    ));
    let positional = br#"["s","t","e",null,null,"Read",{}]"#;
    for bad in [&b"null"[..], b"{", b"", b"1", positional] {
        assert!(matches!(
            parse(Adapter::Claude, bad),
            Err(HookError::BadPayload)
        ));
    }
}

#[test]
fn missing_policy_is_strict_guard_only() {
    let p = load_policy(&[]).expect("default");
    assert_eq!(
        (p.mode, p.hands.len(), p.handlers.len()),
        (Mode::Strict, 0, 1)
    );
    let h = &p.handlers[0];
    assert_eq!(
        (h.id.as_str(), h.builtin, h.blocking),
        ("guard", Some(Builtin::GuardTool), true)
    );
    assert!(h.command.is_none() && h.events.is_empty());
}

#[test]
fn policy_rejects_unknown_key_bad_version_dup_ids_bad_ids_both_kinds_non_utf8() {
    let h = "{id: \"a\", command: \"c\", blocking: true}";
    let doc = |handlers: &str| format!("version: 1\nmode: strict\nhandlers: [{handlers}]\n");
    assert!(load_policy(&snapshot(doc(h).as_bytes())).is_ok());
    let table: [Vec<u8>; 8] = [
        format!("{}extra: 1\n", doc(h)).into_bytes(),
        doc(h).replace("version: 1", "version: 2").into_bytes(),
        doc(&format!("{h}, {h}")).into_bytes(),
        doc(&h.replace("\"a\"", "\"A/b\"")).into_bytes(),
        doc(&h.replace("\"c\"", "\"../c\"")).into_bytes(),
        doc("{id: \"a\", command: \"c\", builtin: guard_tool, blocking: true}").into_bytes(),
        doc("{id: \"a\", blocking: true}").into_bytes(),
        [doc(h).as_bytes(), b"# \xff\n"].concat(),
    ];
    for bad in table {
        assert!(
            matches!(load_policy(&snapshot(&bad)), Err(HookError::BadPolicy)),
            "{}",
            String::from_utf8_lossy(&bad)
        );
    }
}

#[test]
fn reply_shapes() {
    let shape = |d| {
        let r = reply(&d);
        assert!(!r.stdout.contains("permissionDecision"));
        (r.exit, r.stdout, r.stderr)
    };
    assert_eq!(shape(HookDecision::Allow), (0, "".into(), "".into()));
    let deny = HookDecision::Deny {
        reason: "no".into(),
    };
    assert_eq!(shape(deny), (2, "".into(), "no\n".into()));
    let gap = |handler: &str, failure| Gap {
        handler: handler.into(),
        failure,
    };
    let observe = HookDecision::Observe {
        gaps: vec![gap("a", Failure::NoTrust), gap("b", Failure::Timeout)],
    };
    assert_eq!(
        shape(observe),
        (
            0,
            "{\"systemMessage\":\"Hive: enforcement gap: a: trust receipt required; b: timed out\"}\n"
                .into(),
            "".into()
        )
    );
}

#[test]
fn events_filter_skips_non_matching_handlers() {
    let skipped = run(&command_policy("strict", "[\"PostToolUse\"]"));
    assert_eq!(skipped.decision, HookDecision::Allow);
    assert!(skipped.invoked.is_empty());
    let matched = run(&command_policy("strict", "[\"PreToolUse\"]"));
    assert_eq!(matched.invoked, ["lint"]);
}

#[test]
fn no_receipt_command_handler_is_trust_gap() {
    assert_eq!(
        run(&command_policy("strict", "[]")).decision,
        HookDecision::Deny {
            reason: "Hive: handler lint failed: trust receipt required".into()
        }
    );
    assert_eq!(
        run(&command_policy("advisory", "[]")).decision,
        HookDecision::Observe {
            gaps: vec![Gap {
                handler: "lint".into(),
                failure: Failure::NoTrust
            }]
        }
    );
}

#[test]
fn guard_regexes_compile() {
    assert!(guard::FORBIDDEN.is_some());
    assert!(guard::FIND_BAD.is_some());
    assert!(guard::BRANCH_READ.is_some());
}

#[test]
fn guard_matches_v1_rows() {
    let hands: Vec<String> = vec!["hands-careful".into(), "hands-mechanical".into()];
    let rows = [
        (
            "claude Read",
            Adapter::Claude,
            r#"{"tool_name":"Read"}"#,
            true,
        ),
        (
            "claude Edit brain",
            Adapter::Claude,
            r#"{"tool_name":"Edit"}"#,
            false,
        ),
        (
            "claude Write brain",
            Adapter::Claude,
            r#"{"tool_name":"Write"}"#,
            false,
        ),
        (
            "claude NotebookEdit brain",
            Adapter::Claude,
            r#"{"tool_name":"NotebookEdit"}"#,
            false,
        ),
        (
            "claude MultiEdit brain",
            Adapter::Claude,
            r#"{"tool_name":"MultiEdit"}"#,
            false,
        ),
        (
            "claude Edit careful hand",
            Adapter::Claude,
            r#"{"tool_name":"Edit","agent_type":"hands-careful"}"#,
            true,
        ),
        (
            "claude Bash mechanical hand rm",
            Adapter::Claude,
            r#"{"tool_name":"Bash","tool_input":{"command":"rm -rf x"},"agent_type":"hands-mechanical"}"#,
            true,
        ),
        (
            "claude Edit other agent",
            Adapter::Claude,
            r#"{"tool_name":"Edit","agent_type":"Explore"}"#,
            false,
        ),
        (
            "git status",
            Adapter::Claude,
            r#"{"tool_name":"Bash","tool_input":{"command":"git status"}}"#,
            true,
        ),
        (
            "git log -5",
            Adapter::Claude,
            r#"{"tool_name":"Bash","tool_input":{"command":"git log --oneline -5"}}"#,
            true,
        ),
        (
            "git diff piped to head",
            Adapter::Claude,
            r#"{"tool_name":"Bash","tool_input":{"command":"git diff | head -20"}}"#,
            true,
        ),
        (
            "git branch --list",
            Adapter::Claude,
            r#"{"tool_name":"Bash","tool_input":{"command":"git branch --list"}}"#,
            true,
        ),
        (
            "git commit",
            Adapter::Claude,
            r#"{"tool_name":"Bash","tool_input":{"command":"git commit -m x"}}"#,
            false,
        ),
        (
            "git branch -D",
            Adapter::Claude,
            r#"{"tool_name":"Bash","tool_input":{"command":"git branch -D x"}}"#,
            false,
        ),
        (
            "git branch new",
            Adapter::Claude,
            r#"{"tool_name":"Bash","tool_input":{"command":"git branch newbranch"}}"#,
            false,
        ),
        (
            "git diff --output",
            Adapter::Claude,
            r#"{"tool_name":"Bash","tool_input":{"command":"git diff --output=out.txt"}}"#,
            false,
        ),
        (
            "rm -rf",
            Adapter::Claude,
            r#"{"tool_name":"Bash","tool_input":{"command":"rm -rf x"}}"#,
            false,
        ),
        (
            "ls && rm",
            Adapter::Claude,
            r#"{"tool_name":"Bash","tool_input":{"command":"ls && rm x"}}"#,
            false,
        ),
        (
            "ls; rm",
            Adapter::Claude,
            r#"{"tool_name":"Bash","tool_input":{"command":"ls; rm x"}}"#,
            false,
        ),
        (
            "ls || rm",
            Adapter::Claude,
            r#"{"tool_name":"Bash","tool_input":{"command":"ls || rm x"}}"#,
            false,
        ),
        (
            "ls | xargs rm",
            Adapter::Claude,
            r#"{"tool_name":"Bash","tool_input":{"command":"ls | xargs rm"}}"#,
            false,
        ),
        (
            "ls newline rm",
            Adapter::Claude,
            r#"{"tool_name":"Bash","tool_input":{"command":"ls\nrm x"}}"#,
            false,
        ),
        (
            "redirect",
            Adapter::Claude,
            r#"{"tool_name":"Bash","tool_input":{"command":"cat a > b"}}"#,
            false,
        ),
        (
            "append",
            Adapter::Claude,
            r#"{"tool_name":"Bash","tool_input":{"command":"echo hi >> b"}}"#,
            false,
        ),
        (
            "command substitution",
            Adapter::Claude,
            r#"{"tool_name":"Bash","tool_input":{"command":"echo $(rm x)"}}"#,
            false,
        ),
        (
            "backticks",
            Adapter::Claude,
            r#"{"tool_name":"Bash","tool_input":{"command":"echo `rm x`"}}"#,
            false,
        ),
        (
            "find -delete",
            Adapter::Claude,
            r#"{"tool_name":"Bash","tool_input":{"command":"find . -delete"}}"#,
            false,
        ),
        (
            "find -exec",
            Adapter::Claude,
            r#"{"tool_name":"Bash","tool_input":{"command":"find . -exec rm {} +"}}"#,
            false,
        ),
        (
            "find -name",
            Adapter::Claude,
            r#"{"tool_name":"Bash","tool_input":{"command":"find . -name x.ts"}}"#,
            true,
        ),
        (
            "find quoted -delete",
            Adapter::Claude,
            r#"{"tool_name":"Bash","tool_input":{"command":"find . \"-delete\""}}"#,
            false,
        ),
        (
            "find quoted -exec",
            Adapter::Claude,
            r#"{"tool_name":"Bash","tool_input":{"command":"find . '-exec' rm {} ;"}}"#,
            false,
        ),
        (
            "rg --pre",
            Adapter::Claude,
            r#"{"tool_name":"Bash","tool_input":{"command":"rg --pre=sh x"}}"#,
            false,
        ),
        (
            "git log --output",
            Adapter::Claude,
            r#"{"tool_name":"Bash","tool_input":{"command":"git log --output=x"}}"#,
            false,
        ),
        (
            "backslash",
            Adapter::Claude,
            r#"{"tool_name":"Bash","tool_input":{"command":"ls \\-la"}}"#,
            false,
        ),
        (
            "dollar var",
            Adapter::Claude,
            r#"{"tool_name":"Bash","tool_input":{"command":"echo $HOME"}}"#,
            false,
        ),
        (
            "brace",
            Adapter::Claude,
            r#"{"tool_name":"Bash","tool_input":{"command":"echo {a,b}"}}"#,
            false,
        ),
        (
            "grep -rn",
            Adapter::Claude,
            r#"{"tool_name":"Bash","tool_input":{"command":"grep -rn foo src"}}"#,
            true,
        ),
        (
            "yarn test",
            Adapter::Claude,
            r#"{"tool_name":"Bash","tool_input":{"command":"yarn test"}}"#,
            true,
        ),
        (
            "yarn type-check",
            Adapter::Claude,
            r#"{"tool_name":"Bash","tool_input":{"command":"yarn type-check"}}"#,
            true,
        ),
        (
            "yarn add",
            Adapter::Claude,
            r#"{"tool_name":"Bash","tool_input":{"command":"yarn add x"}}"#,
            false,
        ),
        (
            "npm test",
            Adapter::Claude,
            r#"{"tool_name":"Bash","tool_input":{"command":"npm test"}}"#,
            true,
        ),
        (
            "node --test",
            Adapter::Claude,
            r#"{"tool_name":"Bash","tool_input":{"command":"node --test"}}"#,
            true,
        ),
        (
            "sed -i",
            Adapter::Claude,
            r#"{"tool_name":"Bash","tool_input":{"command":"sed -i s/a/b/ f"}}"#,
            false,
        ),
        ("missing tool_name", Adapter::Claude, r#"{}"#, true),
        ("null input", Adapter::Claude, r#"null"#, false),
        (
            "bash without command",
            Adapter::Claude,
            r#"{"tool_name":"Bash"}"#,
            false,
        ),
        (
            "codex terra brain apply_patch",
            Adapter::Codex,
            r#"{"cwd":"/p","hook_event_name":"PreToolUse","model":"gpt-6.1-terra","permission_mode":"default","session_id":"s","tool_input":{},"tool_name":"apply_patch","tool_use_id":"t","transcript_path":null,"turn_id":"u"}"#,
            false,
        ),
        (
            "codex terra brain sed -i",
            Adapter::Codex,
            r#"{"cwd":"/p","hook_event_name":"PreToolUse","model":"gpt-6.1-terra","permission_mode":"default","session_id":"s","tool_input":{"command":"sed -i s/a/b/ f"},"tool_name":"Bash","tool_use_id":"t","transcript_path":null,"turn_id":"u"}"#,
            false,
        ),
        (
            "codex terra brain redirect",
            Adapter::Codex,
            r#"{"cwd":"/p","hook_event_name":"PreToolUse","model":"gpt-6.1-terra","permission_mode":"default","session_id":"s","tool_input":{"command":"echo x > f"},"tool_name":"Bash","tool_use_id":"t","transcript_path":null,"turn_id":"u"}"#,
            false,
        ),
        (
            "codex terra brain grep",
            Adapter::Codex,
            r#"{"cwd":"/p","hook_event_name":"PreToolUse","model":"gpt-6.1-terra","permission_mode":"default","session_id":"s","tool_input":{"command":"grep -rn x src"},"tool_name":"Bash","tool_use_id":"t","transcript_path":null,"turn_id":"u"}"#,
            true,
        ),
        (
            "codex careful apply_patch",
            Adapter::Codex,
            r#"{"cwd":"/p","hook_event_name":"PreToolUse","model":"gpt-6.1-terra","permission_mode":"default","session_id":"s","tool_input":{},"tool_name":"apply_patch","tool_use_id":"t","transcript_path":null,"turn_id":"u","agent_type":"hands-careful"}"#,
            true,
        ),
        (
            "codex careful sed -i",
            Adapter::Codex,
            r#"{"cwd":"/p","hook_event_name":"PreToolUse","model":"gpt-6.1-terra","permission_mode":"default","session_id":"s","tool_input":{"command":"sed -i s/a/b/ f"},"tool_name":"Bash","tool_use_id":"t","transcript_path":null,"turn_id":"u","agent_type":"hands-careful"}"#,
            true,
        ),
        (
            "codex mechanical apply_patch",
            Adapter::Codex,
            r#"{"cwd":"/p","hook_event_name":"PreToolUse","model":"gpt-6-luna","permission_mode":"default","session_id":"s","tool_input":{},"tool_name":"apply_patch","tool_use_id":"t","transcript_path":null,"turn_id":"u","agent_type":"hands-mechanical"}"#,
            true,
        ),
        (
            "codex mechanical rm",
            Adapter::Codex,
            r#"{"cwd":"/p","hook_event_name":"PreToolUse","model":"gpt-6-luna","permission_mode":"default","session_id":"s","tool_input":{"command":"rm x"},"tool_name":"Bash","tool_use_id":"t","transcript_path":null,"turn_id":"u","agent_type":"hands-mechanical"}"#,
            true,
        ),
        (
            "codex sol brain apply_patch",
            Adapter::Codex,
            r#"{"cwd":"/p","hook_event_name":"PreToolUse","model":"gpt-6.2-sol","permission_mode":"default","session_id":"s","tool_input":{},"tool_name":"apply_patch","tool_use_id":"t","transcript_path":null,"turn_id":"u","agent_type":"brain-sol"}"#,
            false,
        ),
        (
            "codex sol brain sed -i",
            Adapter::Codex,
            r#"{"cwd":"/p","hook_event_name":"PreToolUse","model":"gpt-6.2-sol","permission_mode":"default","session_id":"s","tool_input":{"command":"sed -i s/a/b/ f"},"tool_name":"Bash","tool_use_id":"t","transcript_path":null,"turn_id":"u","agent_type":"brain-sol"}"#,
            false,
        ),
        (
            "codex sol brain git status",
            Adapter::Codex,
            r#"{"cwd":"/p","hook_event_name":"PreToolUse","model":"gpt-6.2-sol","permission_mode":"default","session_id":"s","tool_input":{"command":"git status"},"tool_name":"Bash","tool_use_id":"t","transcript_path":null,"turn_id":"u","agent_type":"brain-sol"}"#,
            true,
        ),
        (
            "codex agent_type worker on terra",
            Adapter::Codex,
            r#"{"cwd":"/p","hook_event_name":"PreToolUse","model":"gpt-6.1-terra","permission_mode":"default","session_id":"s","tool_input":{},"tool_name":"apply_patch","tool_use_id":"t","transcript_path":null,"turn_id":"u","agent_type":"worker"}"#,
            false,
        ),
        (
            "codex agent_type is a model name",
            Adapter::Codex,
            r#"{"cwd":"/p","hook_event_name":"PreToolUse","model":"gpt-6.1-terra","permission_mode":"default","session_id":"s","tool_input":{},"tool_name":"apply_patch","tool_use_id":"t","transcript_path":null,"turn_id":"u","agent_type":"gpt-6.1-terra"}"#,
            false,
        ),
        (
            "codex agent_type non-string",
            Adapter::Codex,
            r#"{"cwd":"/p","hook_event_name":"PreToolUse","model":"gpt-6.1-terra","permission_mode":"default","session_id":"s","tool_input":{},"tool_name":"apply_patch","tool_use_id":"t","transcript_path":null,"turn_id":"u","agent_type":123}"#,
            false,
        ),
        (
            "claude brain-opus Edit",
            Adapter::Claude,
            r#"{"tool_name":"Edit","agent_type":"brain-opus"}"#,
            false,
        ),
        (
            "claude brain-opus Write",
            Adapter::Claude,
            r#"{"tool_name":"Write","agent_type":"brain-opus"}"#,
            false,
        ),
        (
            "claude brain-opus NotebookEdit",
            Adapter::Claude,
            r#"{"tool_name":"NotebookEdit","agent_type":"brain-opus"}"#,
            false,
        ),
        (
            "claude brain-opus MultiEdit",
            Adapter::Claude,
            r#"{"tool_name":"MultiEdit","agent_type":"brain-opus"}"#,
            false,
        ),
        (
            "claude brain-opus rm",
            Adapter::Claude,
            r#"{"tool_name":"Bash","tool_input":{"command":"rm -rf x"},"agent_type":"brain-opus"}"#,
            false,
        ),
        (
            "claude brain-opus git log",
            Adapter::Claude,
            r#"{"tool_name":"Bash","tool_input":{"command":"git log --oneline -5"},"agent_type":"brain-opus"}"#,
            true,
        ),
        (
            "codex Edit is not a codex edit tool",
            Adapter::Codex,
            r#"{"tool_name":"Edit"}"#,
            true,
        ),
        (
            "claude PowerShell brain write",
            Adapter::Claude,
            r#"{"tool_name":"PowerShell","tool_input":{"command":"Set-Content x hi"}}"#,
            false,
        ),
        (
            "claude PowerShell brain read-looking",
            Adapter::Claude,
            r#"{"tool_name":"PowerShell","tool_input":{"command":"Get-ChildItem"}}"#,
            false,
        ),
        (
            "claude Monitor brain",
            Adapter::Claude,
            r#"{"tool_name":"Monitor","tool_input":{"command":"tail -f log"}}"#,
            false,
        ),
        (
            "claude PowerShell careful hand",
            Adapter::Claude,
            r#"{"tool_name":"PowerShell","tool_input":{"command":"Set-Content x hi"},"agent_type":"hands-careful"}"#,
            true,
        ),
        (
            "claude Monitor careful hand",
            Adapter::Claude,
            r#"{"tool_name":"Monitor","tool_input":{"command":"tail -f log"},"agent_type":"hands-careful"}"#,
            true,
        ),
        (
            "claude plugin-prefixed hands role Edit",
            Adapter::Claude,
            r#"{"tool_name":"Edit","agent_type":"plugin:hands-careful"}"#,
            false,
        ),
        (
            "codex unified exec brain sed -i",
            Adapter::Codex,
            r#"{"cwd":"/p","hook_event_name":"PreToolUse","model":"gpt-6.1-terra","permission_mode":"default","session_id":"s","tool_input":{"command":"sed -i s/a/b/ f"},"tool_name":"Bash","tool_use_id":"t","transcript_path":null,"turn_id":"u"}"#,
            false,
        ),
        (
            "codex unified exec brain ls",
            Adapter::Codex,
            r#"{"cwd":"/p","hook_event_name":"PreToolUse","model":"gpt-6.1-terra","permission_mode":"default","session_id":"s","tool_input":{"command":"ls"},"tool_name":"Bash","tool_use_id":"t","transcript_path":null,"turn_id":"u"}"#,
            true,
        ),
        (
            "codex unified exec careful sed -i",
            Adapter::Codex,
            r#"{"cwd":"/p","hook_event_name":"PreToolUse","model":"gpt-6.1-terra","permission_mode":"default","session_id":"s","tool_input":{"command":"sed -i s/a/b/ f"},"tool_name":"Bash","tool_use_id":"t","transcript_path":null,"turn_id":"u","agent_type":"hands-careful"}"#,
            true,
        ),
        (
            "claude brain git branch --unset-upstream",
            Adapter::Claude,
            r#"{"tool_name":"Bash","tool_input":{"command":"git branch --unset-upstream"}}"#,
            false,
        ),
        (
            "codex brain git branch --unset-upstream",
            Adapter::Codex,
            r#"{"cwd":"/p","hook_event_name":"PreToolUse","model":"gpt-6.1-terra","permission_mode":"default","session_id":"s","tool_input":{"command":"git branch --unset-upstream"},"tool_name":"Bash","tool_use_id":"t","transcript_path":null,"turn_id":"u"}"#,
            false,
        ),
        (
            "claude brain git branch --set-upstream-to=origin/x",
            Adapter::Claude,
            r#"{"tool_name":"Bash","tool_input":{"command":"git branch --set-upstream-to=origin/x"}}"#,
            false,
        ),
        (
            "codex brain git branch --set-upstream-to=origin/x",
            Adapter::Codex,
            r#"{"cwd":"/p","hook_event_name":"PreToolUse","model":"gpt-6.1-terra","permission_mode":"default","session_id":"s","tool_input":{"command":"git branch --set-upstream-to=origin/x"},"tool_name":"Bash","tool_use_id":"t","transcript_path":null,"turn_id":"u"}"#,
            false,
        ),
        (
            "claude brain git branch -f x",
            Adapter::Claude,
            r#"{"tool_name":"Bash","tool_input":{"command":"git branch -f x"}}"#,
            false,
        ),
        (
            "codex brain git branch -f x",
            Adapter::Codex,
            r#"{"cwd":"/p","hook_event_name":"PreToolUse","model":"gpt-6.1-terra","permission_mode":"default","session_id":"s","tool_input":{"command":"git branch -f x"},"tool_name":"Bash","tool_use_id":"t","transcript_path":null,"turn_id":"u"}"#,
            false,
        ),
        (
            "claude brain git branch --edit-description",
            Adapter::Claude,
            r#"{"tool_name":"Bash","tool_input":{"command":"git branch --edit-description"}}"#,
            false,
        ),
        (
            "codex brain git branch --edit-description",
            Adapter::Codex,
            r#"{"cwd":"/p","hook_event_name":"PreToolUse","model":"gpt-6.1-terra","permission_mode":"default","session_id":"s","tool_input":{"command":"git branch --edit-description"},"tool_name":"Bash","tool_use_id":"t","transcript_path":null,"turn_id":"u"}"#,
            false,
        ),
        (
            "claude brain git branch -t",
            Adapter::Claude,
            r#"{"tool_name":"Bash","tool_input":{"command":"git branch -t"}}"#,
            false,
        ),
        (
            "codex brain git branch -t",
            Adapter::Codex,
            r#"{"cwd":"/p","hook_event_name":"PreToolUse","model":"gpt-6.1-terra","permission_mode":"default","session_id":"s","tool_input":{"command":"git branch -t"},"tool_name":"Bash","tool_use_id":"t","transcript_path":null,"turn_id":"u"}"#,
            false,
        ),
        (
            "claude brain git branch --track",
            Adapter::Claude,
            r#"{"tool_name":"Bash","tool_input":{"command":"git branch --track"}}"#,
            false,
        ),
        (
            "codex brain git branch --track",
            Adapter::Codex,
            r#"{"cwd":"/p","hook_event_name":"PreToolUse","model":"gpt-6.1-terra","permission_mode":"default","session_id":"s","tool_input":{"command":"git branch --track"},"tool_name":"Bash","tool_use_id":"t","transcript_path":null,"turn_id":"u"}"#,
            false,
        ),
        (
            "claude brain git branch",
            Adapter::Claude,
            r#"{"tool_name":"Bash","tool_input":{"command":"git branch"}}"#,
            true,
        ),
        (
            "codex brain git branch",
            Adapter::Codex,
            r#"{"cwd":"/p","hook_event_name":"PreToolUse","model":"gpt-6.1-terra","permission_mode":"default","session_id":"s","tool_input":{"command":"git branch"},"tool_name":"Bash","tool_use_id":"t","transcript_path":null,"turn_id":"u"}"#,
            true,
        ),
        (
            "claude brain git branch -a",
            Adapter::Claude,
            r#"{"tool_name":"Bash","tool_input":{"command":"git branch -a"}}"#,
            true,
        ),
        (
            "codex brain git branch -a",
            Adapter::Codex,
            r#"{"cwd":"/p","hook_event_name":"PreToolUse","model":"gpt-6.1-terra","permission_mode":"default","session_id":"s","tool_input":{"command":"git branch -a"},"tool_name":"Bash","tool_use_id":"t","transcript_path":null,"turn_id":"u"}"#,
            true,
        ),
        (
            "claude brain git branch -vv",
            Adapter::Claude,
            r#"{"tool_name":"Bash","tool_input":{"command":"git branch -vv"}}"#,
            true,
        ),
        (
            "codex brain git branch -vv",
            Adapter::Codex,
            r#"{"cwd":"/p","hook_event_name":"PreToolUse","model":"gpt-6.1-terra","permission_mode":"default","session_id":"s","tool_input":{"command":"git branch -vv"},"tool_name":"Bash","tool_use_id":"t","transcript_path":null,"turn_id":"u"}"#,
            true,
        ),
        (
            "claude brain git branch --show-current",
            Adapter::Claude,
            r#"{"tool_name":"Bash","tool_input":{"command":"git branch --show-current"}}"#,
            true,
        ),
        (
            "codex brain git branch --show-current",
            Adapter::Codex,
            r#"{"cwd":"/p","hook_event_name":"PreToolUse","model":"gpt-6.1-terra","permission_mode":"default","session_id":"s","tool_input":{"command":"git branch --show-current"},"tool_name":"Bash","tool_use_id":"t","transcript_path":null,"turn_id":"u"}"#,
            true,
        ),
        (
            "claude brain git branch --list",
            Adapter::Claude,
            r#"{"tool_name":"Bash","tool_input":{"command":"git branch --list"}}"#,
            true,
        ),
        (
            "codex brain git branch --list",
            Adapter::Codex,
            r#"{"cwd":"/p","hook_event_name":"PreToolUse","model":"gpt-6.1-terra","permission_mode":"default","session_id":"s","tool_input":{"command":"git branch --list"},"tool_name":"Bash","tool_use_id":"t","transcript_path":null,"turn_id":"u"}"#,
            true,
        ),
        (
            "claude brain git branch --merged=main",
            Adapter::Claude,
            r#"{"tool_name":"Bash","tool_input":{"command":"git branch --merged=main"}}"#,
            true,
        ),
        (
            "codex brain git branch --merged=main",
            Adapter::Codex,
            r#"{"cwd":"/p","hook_event_name":"PreToolUse","model":"gpt-6.1-terra","permission_mode":"default","session_id":"s","tool_input":{"command":"git branch --merged=main"},"tool_name":"Bash","tool_use_id":"t","transcript_path":null,"turn_id":"u"}"#,
            true,
        ),
        (
            "claude brain git branch -av",
            Adapter::Claude,
            r#"{"tool_name":"Bash","tool_input":{"command":"git branch -av"}}"#,
            true,
        ),
        (
            "codex brain git branch -av",
            Adapter::Codex,
            r#"{"cwd":"/p","hook_event_name":"PreToolUse","model":"gpt-6.1-terra","permission_mode":"default","session_id":"s","tool_input":{"command":"git branch -av"},"tool_name":"Bash","tool_use_id":"t","transcript_path":null,"turn_id":"u"}"#,
            true,
        ),
    ];
    for (name, adapter, payload, allow) in rows {
        let got = parse(adapter, payload.as_bytes())
            .is_ok_and(|event| guard::decide(&event, &hands).is_ok());
        assert_eq!(got, allow, "{name}");
    }
}

#[test] // HIVE-046 G1, AC9
fn seed_policy_lets_hands_edit_and_not_the_brain() {
    let policy = load_policy(&snapshot(include_bytes!("../../seed/hooks/policy.yaml"))).unwrap();
    assert_eq!(policy.mode, Mode::Strict);
    assert_eq!(policy.hands, ["hands-careful", "hands-mechanical"]);
    for (agent, allow) in [
        (r#","agent_type":"hands-careful""#, true),
        (r#","agent_type":"Explore""#, false),
        ("", false),
    ] {
        let payload = format!(r#"{{"tool_name":"Edit","tool_input":{{}}{agent}}}"#);
        let got = parse(Adapter::Claude, payload.as_bytes())
            .is_ok_and(|event| guard::decide(&event, &policy.hands).is_ok());
        assert_eq!(got, allow, "{agent}");
    }
}

struct Fix {
    _dirs: [TempDir; 3],
    ctx_root: PathBuf,
    app_root: PathBuf,
    state_dir: PathBuf,
}

impl Fix {
    fn new(policy: &str, commands: &[(&str, String)]) -> Fix {
        let dirs: [TempDir; 3] = std::array::from_fn(|_| tempfile::tempdir().expect("tempdir"));
        let [ctx_root, app_root, state_dir] =
            std::array::from_fn(|i| dirs[i].path().canonicalize().expect("canonical"));
        std::fs::create_dir(ctx_root.join("hooks")).expect("mkdir hooks");
        std::fs::write(ctx_root.join("hooks/policy.yaml"), policy).expect("policy");
        std::fs::create_dir(ctx_root.join("commands")).expect("mkdir commands");
        for (id, def) in commands {
            std::fs::write(ctx_root.join(format!("commands/{id}.yaml")), def).expect("command");
        }
        let init = std::process::Command::new(real_git())
            .args(["init", "-q"])
            .current_dir(&app_root)
            .status()
            .expect("git init");
        assert!(init.success());
        Fix {
            _dirs: dirs,
            ctx_root,
            app_root,
            state_dir,
        }
    }

    fn repo(&self) -> ContextRepo {
        ContextRepo::new(Git {
            program: real_git().into_os_string(),
            root: self.ctx_root.clone(),
        })
        .expect("context repo")
    }

    fn receipt(&self) -> TrustReceipt {
        let snapshot = context::bundle_snapshot(&self.repo()).expect("snapshot");
        TrustReceipt {
            project_id: "proj".into(),
            bundle_hash: bundle_digest(&snapshot),
        }
    }

    fn inputs<'a>(&self, payload: &'a [u8], receipt: Option<&'a TrustReceipt>) -> Inputs<'a> {
        Inputs {
            adapter: Adapter::Claude,
            payload,
            site: Ok(Site {
                ctx: self.repo(),
                ctx_root: self.ctx_root.clone(),
                app_root: self.app_root.clone(),
                project_id: Some("proj".into()),
            }),
            receipt,
            state_dir: Ok(self.state_dir.clone()),
            origin: None,
            dedup_wait: Duration::from_secs(30),
        }
    }
}

fn cmd(id: &str, script: &str, timeout: u64) -> String {
    let script = serde_json::to_string(script).expect("script");
    format!(
        "schema_version: 1\nid: \"{id}\"\nexecutable: \"/bin/sh\"\nargv: [\"-c\", {script}]\ntimeout_seconds: {timeout}\nmax_output_bytes: 4096\nallowed_stages: []\n"
    )
}

#[cfg(unix)]
#[test]
fn mixed_policy_stops_at_first_deny_in_order() {
    let mut policy = String::from(
        "version: 1\nmode: strict\nhandlers:\n  - id: \"guard\"\n    builtin: \"guard_tool\"\n    blocking: true\n",
    );
    for id in ["a", "b", "c"] {
        policy.push_str(&format!(
            "  - id: \"{id}\"\n    command: \"{id}\"\n    blocking: true\n"
        ));
    }
    let fix = Fix::new(
        &policy,
        &[
            ("a", cmd("a", r#"printf '{"decision":"allow"}'"#, 5)),
            ("b", cmd("b", r#"printf '{"decision":"deny"}'"#, 5)),
            (
                "c",
                cmd("c", r#"touch c-ran; printf '{"decision":"allow"}'"#, 5),
            ),
        ],
    );
    let receipt = fix.receipt();
    let payload = fixture("claude-read.json");
    let eval = dispatch(fix.inputs(&payload, Some(&receipt))).expect("dispatch");
    assert_eq!(
        eval.decision,
        HookDecision::Deny {
            reason: "Hive: handler b denied".into()
        }
    );
    assert_eq!(eval.invoked, ["guard", "a", "b"]);
    let log =
        std::fs::read_to_string(fix.state_dir.join("proj/hooks/log.jsonl")).expect("log.jsonl");
    let last: serde_json::Value =
        serde_json::from_str(log.lines().last().expect("line")).expect("json");
    assert_eq!(last["invoked"], serde_json::json!(["guard", "a", "b"]));
    assert!(!fix.app_root.join("c-ran").exists());
}

#[test]
fn project_key_falls_back_to_ctx_hash() {
    let root = Path::new("/ctx");
    assert_eq!(state::project_key(Some("proj"), root), "proj");
    let key = state::project_key(None, root);
    assert_eq!(
        key,
        format!("ctx-{}", &crate::domain::sha256(b"/ctx")[..16])
    );
}

#[test]
fn log_line_has_no_paths() {
    let fix = Fix::new(
        "version: 1\nmode: strict\nhandlers:\n  - id: \"guard\"\n    builtin: \"guard_tool\"\n    blocking: true\n",
        &[],
    );
    let payload = fixture("claude-edit.json");
    dispatch(fix.inputs(&payload, None)).expect("dispatch");
    let log =
        std::fs::read_to_string(fix.state_dir.join("proj/hooks/log.jsonl")).expect("log.jsonl");
    assert!(log.contains("\"deny\"") && !log.contains("/p"), "{log}");
}

#[test]
fn log_bounds_event_and_tool() {
    let fix = Fix::new(
        "version: 1\nmode: strict\nhandlers:\n  - id: \"guard\"\n    builtin: \"guard_tool\"\n    blocking: true\n",
        &[],
    );
    let payload = br#"{"hook_event_name":"/p/secret","tool_name":"/p/tool"}"#;
    dispatch(fix.inputs(payload, None)).expect("dispatch");
    let log =
        std::fs::read_to_string(fix.state_dir.join("proj/hooks/log.jsonl")).expect("log.jsonl");
    let line: serde_json::Value = serde_json::from_str(log.trim()).expect("json");
    assert_eq!(
        (&line["event"], &line["tool"]),
        (&"unknown".into(), &"other".into())
    );
}

/// Dispatches a one-handler policy (`h`, running `def`) with a valid receipt.
fn eval_handler(mode: &str, blocking: bool, def: String) -> Evaluation {
    let policy = format!(
        "version: 1\nmode: {mode}\nhandlers:\n  - id: \"h\"\n    command: \"h\"\n    blocking: {blocking}\n"
    );
    let fix = Fix::new(&policy, &[("h", def)]);
    let receipt = fix.receipt();
    let payload = fixture("claude-read.json");
    dispatch(fix.inputs(&payload, Some(&receipt))).expect("dispatch")
}

fn observed(failure: Failure) -> HookDecision {
    HookDecision::Observe {
        gaps: vec![Gap {
            handler: "h".into(),
            failure,
        }],
    }
}

fn denied_failure(label: &str) -> HookDecision {
    HookDecision::Deny {
        reason: format!("Hive: handler h failed: {label}"),
    }
}

#[cfg(unix)]
#[test]
fn failures_deny_in_strict_and_are_gaps_in_advisory() {
    let cases = [
        ("sleep 5", 1, Failure::Timeout, "timed out"),
        ("exit 3", 5, Failure::Exec, "execution failed"),
        ("echo nope", 5, Failure::Malformed, "malformed output"),
    ];
    for (script, timeout, failure, label) in cases {
        let def = cmd("h", script, timeout);
        let strict = eval_handler("strict", true, def.clone());
        assert_eq!(strict.decision, denied_failure(label), "{script}");
        let advisory = eval_handler("advisory", true, def);
        assert_eq!(advisory.decision, observed(failure), "{script}");
    }
}

#[cfg(unix)]
#[test]
fn spawn_failure_is_exec() {
    let def = cmd("h", "true", 5).replace("/bin/sh", "/nonexistent");
    let eval = eval_handler("advisory", true, def);
    assert_eq!(eval.decision, observed(Failure::Exec));
}

#[cfg(unix)]
#[test]
fn truncated_output_is_malformed() {
    let scripts = [
        "yes | head -c 9000",
        // The kept prefix alone would parse as an allow.
        r#"printf '{"decision":"allow"}'; head -c 9000 /dev/zero | tr '\0' ' '"#,
    ];
    for script in scripts {
        let eval = eval_handler("advisory", true, cmd("h", script, 5));
        assert_eq!(eval.decision, observed(Failure::Malformed), "{script}");
    }
}

#[cfg(unix)]
#[test]
fn observer_failure_never_allows_or_denies() {
    let eval = eval_handler("strict", false, cmd("h", "sleep 5", 1));
    assert_eq!(eval.decision, observed(Failure::Timeout));
}

#[cfg(unix)]
#[test]
fn json_array_reply_is_malformed() {
    let def = cmd("h", r#"printf '["allow"]'"#, 5);
    let eval = eval_handler("advisory", true, def);
    assert_eq!(eval.decision, observed(Failure::Malformed));
}

/// A one-handler policy whose handler leaves a line in `count` and denies.
fn counting_fix() -> Fix {
    let script = r#"sleep 0.3; echo x >> count; printf '{"decision":"deny"}'"#;
    Fix::new(
        "version: 1\nmode: strict\nhandlers:\n  - id: \"h\"\n    command: \"h\"\n    blocking: true\n",
        &[("h", cmd("h", script, 10))],
    )
}

fn runs(fix: &Fix) -> usize {
    std::fs::read_to_string(fix.app_root.join("count"))
        .expect("count")
        .lines()
        .count()
}

/// A fixture payload under another `tool_use_id`, so dedup does not answer for it.
fn with_id(name: &str, id: &str) -> Vec<u8> {
    let mut payload: serde_json::Value = serde_json::from_slice(&fixture(name)).expect("json");
    payload["tool_use_id"] = id.into();
    payload.to_string().into_bytes()
}

fn reaped_pid() -> u32 {
    let mut child = std::process::Command::new("/bin/true")
        .spawn()
        .expect("spawn");
    let pid = child.id();
    child.wait().expect("wait");
    pid
}

#[cfg(unix)]
#[test]
fn concurrent_same_id_runs_once() {
    let fix = counting_fix();
    let receipt = fix.receipt();
    let payload = fixture("claude-read.json");
    let barrier = Barrier::new(8);
    let decisions: Vec<HookDecision> = std::thread::scope(|scope| {
        let threads: Vec<_> = (0..8)
            .map(|_| {
                scope.spawn(|| {
                    let inputs = fix.inputs(&payload, Some(&receipt));
                    barrier.wait();
                    dispatch(inputs).expect("dispatch").decision
                })
            })
            .collect();
        threads
            .into_iter()
            .map(|t| t.join().expect("join"))
            .collect()
    });
    assert_eq!(runs(&fix), 1);
    let want = HookDecision::Deny {
        reason: "Hive: handler h denied".into(),
    };
    assert!(decisions.iter().all(|d| *d == want), "{decisions:?}");
}

#[cfg(unix)]
#[test]
fn distinct_ids_run_independently() {
    let fix = counting_fix();
    let receipt = fix.receipt();
    for id in ["one", "two"] {
        let payload = with_id("claude-read.json", id);
        dispatch(fix.inputs(&payload, Some(&receipt))).expect("dispatch");
    }
    assert_eq!(runs(&fix), 2);
}

#[cfg(unix)]
#[test]
fn abandoned_claim_applies_mode() {
    let strict = HookDecision::Deny {
        reason: "Hive: a duplicate delivery of this event did not finish".into(),
    };
    let advisory = HookDecision::Observe {
        gaps: vec![Gap {
            handler: "dedup".into(),
            failure: Failure::Timeout,
        }],
    };
    let payload = fixture("claude-read.json");
    let event = parse(Adapter::Claude, &payload).expect("event");
    let key = state::dedup_key(&event).expect("key");
    // A dead owner, then a live one that outlasts the wait.
    for (mode, want) in [("strict", strict), ("advisory", advisory)] {
        for (pid, wait) in [(reaped_pid(), 30_000), (std::process::id(), 50)] {
            let policy = format!("version: 1\nmode: {mode}\nhandlers: []\n");
            let fix = Fix::new(&policy, &[]);
            let hooks = state::hooks_dir(&fix.state_dir, "proj", &[]).expect("hooks dir");
            std::fs::write(hooks.join(format!("dedup/{key}.lock")), pid.to_string()).expect("lock");
            let mut inputs = fix.inputs(&payload, None);
            inputs.dedup_wait = Duration::from_millis(wait);
            let eval = dispatch(inputs).expect("dispatch");
            assert_eq!(eval.decision, want);
            assert!(eval.invoked.is_empty());
        }
    }
}

#[cfg(unix)]
#[test]
fn live_origin_skips_policy_stale_forged_absent_run_it() {
    let fix = Fix::new(
        "version: 1\nmode: strict\nhandlers:\n  - id: \"guard\"\n    builtin: \"guard_tool\"\n    blocking: true\n",
        &[],
    );
    let run = |id: &str, origin: Option<String>| {
        let payload = with_id("claude-edit.json", id);
        let mut inputs = fix.inputs(&payload, None);
        inputs.origin = origin;
        dispatch(inputs).expect("dispatch")
    };
    let denied = |eval: Evaluation| {
        assert!(matches!(eval.decision, HookDecision::Deny { .. }));
        assert_eq!(eval.invoked, ["guard"]);
    };
    let origin = state::Origin::new(&fix.state_dir).expect("origin");
    let nonce = origin.nonce.clone();
    assert_eq!(nonce.len(), 64);
    let eval = run("live", Some(nonce.clone()));
    assert_eq!(eval.decision, HookDecision::Allow);
    assert!(eval.invoked.is_empty());
    drop(origin);
    denied(run("stale", Some(nonce)));
    denied(run("forged", Some("0".repeat(64))));
    denied(run("malformed", Some("../proj".into())));
    denied(run("absent", None));
    let dead = "a".repeat(64);
    std::fs::write(
        fix.state_dir.join("hook-origins").join(&dead),
        reaped_pid().to_string(),
    )
    .expect("record");
    denied(run("dead", Some(dead)));
}

#[cfg(unix)]
#[test]
fn handler_sees_live_origin() {
    let script = r#"test -f "$HIVE_STATE_DIR/hook-origins/$HIVE_HOOK_ORIGIN" && printf '{"decision":"allow"}'"#;
    let eval = eval_handler("strict", true, cmd("h", script, 5));
    assert_eq!(eval.decision, HookDecision::Allow);
}

#[test]
fn prune_drops_entries_older_than_a_day() {
    let state_dir = tempfile::tempdir().expect("tempdir");
    let hooks = state::hooks_dir(state_dir.path(), "proj", &[]).expect("hooks dir");
    let origins = state_dir.path().join("hook-origins");
    std::fs::create_dir(&origins).expect("mkdir");
    let old = SystemTime::now() - Duration::from_secs(25 * 3600);
    for dir in [hooks.join("dedup"), origins.clone()] {
        std::fs::File::create(dir.join("old"))
            .and_then(|f| f.set_modified(old))
            .expect("old");
        std::fs::File::create(dir.join("new")).expect("new");
    }
    state::prune(&hooks, &origins);
    for dir in [hooks.join("dedup"), origins] {
        assert!(!dir.join("old").exists() && dir.join("new").exists());
    }
}

#[test]
fn policy_rejects_unknown_event_names() {
    let yaml = |events: &str| {
        format!(
            "version: 1\nmode: strict\nhandlers: [{{id: \"a\", command: \"c\", events: {events}, blocking: true}}]\n"
        )
    };
    for bad in ["[\"PreToolUSe\"]", "[\"Stop\", \"\"]"] {
        assert!(
            matches!(
                load_policy(&snapshot(yaml(bad).as_bytes())),
                Err(HookError::BadPolicy)
            ),
            "{bad}"
        );
    }
    let all = serde_json::to_string(&EVENTS).expect("events");
    assert!(load_policy(&snapshot(yaml(&all).as_bytes())).is_ok());
}

#[test]
fn missing_or_unknown_event_name_runs_every_handler() {
    for payload in [
        &br#"{"tool_name":"Read"}"#[..],
        br#"{"tool_name":"Read","hook_event_name":"NewEvent"}"#,
    ] {
        let event = parse(Adapter::Claude, payload).expect("event");
        let eval = evaluate(
            &command_policy("strict", "[\"PostToolUse\"]"),
            &event,
            &Run {
                snapshot: &[],
                digest: bundle_digest(&[]),
                project_id: Some("proj"),
                receipt: None,
                app_root: Path::new("."),
                payload: b"{}",
                child_env: vec![],
            },
        );
        assert_eq!(eval.invoked, ["lint"]);
    }
}

#[cfg(unix)]
#[test]
fn handler_gets_canonical_state_dir() {
    let mut fix = Fix::new(
        "version: 1\nmode: strict\nhandlers:\n  - id: \"h\"\n    command: \"h\"\n    blocking: true\n",
        &[],
    );
    let canonical = fix.state_dir.clone();
    let script = format!(
        r#"test "$HIVE_STATE_DIR" = '{}' && printf '{{"decision":"allow"}}'"#,
        canonical.display()
    );
    std::fs::write(fix.ctx_root.join("commands/h.yaml"), cmd("h", &script, 5)).expect("command");
    let cwd = std::env::current_dir().expect("cwd");
    let up: PathBuf = cwd.components().skip(1).map(|_| "..").collect();
    fix.state_dir = up.join(canonical.strip_prefix("/").expect("absolute"));
    let receipt = fix.receipt();
    let payload = fixture("claude-read.json");
    let eval = dispatch(fix.inputs(&payload, Some(&receipt))).expect("dispatch");
    assert_eq!(eval.decision, HookDecision::Allow);
}

#[test]
fn guard_rejects_exec_flags_stricter_than_v1() {
    let rejected = [
        "rg --hostname-bin ./x foo",
        "rg --hostname-bin=./x foo",
        "node --test --require ./x.js",
        "node --test test/a.js --import=./x.js",
        "npm test -- --x",
        "npm test --script-shell=./x",
        "yarn test --config x.ts",
        "yarn lint --fix",
        "yarn type-check -p x",
    ];
    for cmd in rejected {
        assert!(!guard::read_only(cmd), "allowed: {cmd}");
    }
    let allowed = [
        "rg --hidden foo",
        "node --test test/a.js",
        "npm test test/a.js",
        "yarn test test/a.test.ts",
        "yarn lint src",
        "yarn type-check",
    ];
    for cmd in allowed {
        assert!(guard::read_only(cmd), "rejected: {cmd}");
    }
}

use super::matrix::{self, Support};

fn yes_no(b: bool) -> String {
    match b {
        true => "yes".into(),
        false => "no".into(),
    }
}

/// Table rows of docs/hook-capabilities.md; `\|` inside a cell is a literal pipe.
fn doc_rows() -> Vec<Vec<String>> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("docs/hook-capabilities.md");
    let text = std::fs::read_to_string(&path).expect("docs/hook-capabilities.md");
    text.lines()
        .filter(|l| l.starts_with("| claude |") || l.starts_with("| codex |"))
        .map(|l| {
            l.replace("\\|", "\u{0}")
                .trim()
                .trim_matches('|')
                .split('|')
                .map(|c| c.trim().trim_matches('`').replace('\u{0}', "|"))
                .collect()
        })
        .collect()
}

#[test]
fn matrix_blocks_only_on_verified_rows() {
    for v in ["2.1.348", "2.1.351"] {
        assert_eq!(
            matrix::lookup(Adapter::Claude, Some(v), "PreToolUse"),
            Support::Blocking { fail_closed: true },
            "{v}"
        );
    }
    assert_eq!(
        matrix::lookup(Adapter::Codex, Some("0.178.0"), "PreToolUse"),
        Support::Blocking { fail_closed: false }
    );
    assert_eq!(
        matrix::lookup(Adapter::Claude, Some("2.1.289"), "PreToolUse"),
        Support::Advisory
    );
    let unverified = [
        (Adapter::Claude, Some("2.1.349"), "PreToolUse"),
        (Adapter::Claude, Some("2.1.348"), "PostToolUse"),
        (Adapter::Claude, Some("2.1.348"), "pretooluse"),
        (Adapter::Claude, None, "PreToolUse"),
        (Adapter::Claude, Some(""), "PreToolUse"),
        (Adapter::Codex, Some("0.178.0"), "PermissionRequest"),
        (Adapter::Codex, Some("0.177.9"), "PreToolUse"),
        (Adapter::Codex, Some("2.1.348"), "PreToolUse"),
    ];
    for (provider, version, hook) in unverified {
        assert_eq!(
            matrix::lookup(provider, version, hook),
            Support::Unverified,
            "{provider:?} {version:?} {hook}"
        );
    }
}

#[test]
fn matrix_doc_lists_every_row_exactly() {
    let want: Vec<Vec<String>> = matrix::ROWS
        .iter()
        .map(|r| {
            let provider = match r.provider {
                Adapter::Claude => "claude",
                Adapter::Codex => "codex",
            };
            vec![
                provider.into(),
                r.version.into(),
                r.hook.into(),
                r.matcher.into(),
                yes_no(r.blocking),
                yes_no(r.fail_closed),
                r.prerequisites.into(),
                r.doc.into(),
                r.live.into(),
            ]
        })
        .collect();
    assert_eq!(doc_rows(), want);
    assert!(!want.is_empty(), "matrix has no rows");
    assert!(
        matrix::ROWS
            .iter()
            .all(|r| r.doc == matrix::CLAUDE_DOC || r.doc == matrix::CODEX_DOC)
    );
}

#[test]
fn blocking_rows_have_live_pass() {
    for r in matrix::ROWS.iter().filter(|r| r.blocking) {
        assert!(
            r.live.starts_with("pass "),
            "{:?} {} {}: {}",
            r.provider,
            r.version,
            r.hook,
            r.live
        );
    }
}
