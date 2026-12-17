use super::*;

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
        // stricter than v1 (plan flag 5)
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
        // stricter than v1 (plan flag 5)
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
