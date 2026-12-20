//! The role guard: decides whether a tool call by the brain is read-only.

use std::sync::LazyLock;

use regex::Regex;

use super::{Adapter, HookEvent};

const CLAUDE_TOOLS: [&str; 7] = [
    "Edit",
    "Write",
    "NotebookEdit",
    "MultiEdit",
    "Bash",
    "PowerShell",
    "Monitor",
];
const CODEX_TOOLS: [&str; 2] = ["Bash", "apply_patch"];
const GIT_READ: [&str; 6] = ["status", "log", "diff", "show", "rev-parse", "ls-files"];
const PLAIN: [&str; 9] = [
    "ls", "cat", "head", "tail", "wc", "grep", "rg", "pwd", "echo",
];

// JS `\s`, `\S`, `\w` and `\d` differ from the `regex` crate's Unicode classes, so they are spelled out.
pub(super) static FORBIDDEN: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r#"[>`'"\\${}]|<\("#).ok());
pub(super) static FIND_BAD: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(^|[\s\x{FEFF}--\x{85}])",
        r"-(delete|exec|execdir|ok|okdir|fprint[0-9A-Za-z_]*|fls)",
        r"([\s\x{FEFF}--\x{85}]|$)",
    ))
    .ok()
});
pub(super) static BRANCH_READ: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(concat!(
        r"^(-[arvl]+|-vv|--list|--all|--remotes|--verbose|--show-current",
        r"|--(no-)?(contains|merged)(=[^\s\x{FEFF}--\x{85}]+)?",
        r"|--(sort|format|points-at)=[^\s\x{FEFF}--\x{85}]+",
        r"|--(no-)?column|--(no-)?color(=[^\s\x{FEFF}--\x{85}]+)?",
        r"|--abbrev=[0-9]+|--no-abbrev|--ignore-case|--omit-empty)$",
    ))
    .ok()
});

pub(super) fn decide(event: &HookEvent, hands: &[String]) -> Result<(), String> {
    let tools: &[&str] = match event.adapter {
        Adapter::Claude => &CLAUDE_TOOLS,
        Adapter::Codex => &CODEX_TOOLS,
    };
    let tool = event.action.tool.as_str();
    if !tools.contains(&tool) {
        return Ok(());
    }
    let caller = event.agent_type.as_ref();
    if caller.is_some_and(|c| !c.is_empty() && hands.contains(c)) {
        return Ok(());
    }
    if tool == "Bash" && event.action.command.as_deref().is_some_and(read_only) {
        return Ok(());
    }
    Err(deny_message(hands))
}

/// What JS `trim` and `\s` treat as whitespace.
fn js_space(c: char) -> bool {
    (c.is_whitespace() && c != '\u{85}') || c == '\u{feff}'
}

pub(super) fn read_only(cmd: &str) -> bool {
    if FORBIDDEN.as_ref().is_none_or(|re| re.is_match(cmd)) {
        return false;
    }
    let segs: Vec<&str> = cmd
        .split(['&', '|', ';', '\n'])
        .filter(|s| !s.chars().all(js_space))
        .collect();
    !segs.is_empty() && segs.into_iter().all(segment_read_only)
}

fn segment_read_only(seg: &str) -> bool {
    let words: Vec<&str> = seg.split(js_space).filter(|w| !w.is_empty()).collect();
    let Some((&a, args)) = words.split_first() else {
        return false;
    };
    let b = args.first().copied().unwrap_or_default();
    // A flag after a test or lint runner can load and run other code.
    let no_flags = !args.iter().skip(1).any(|x| x.starts_with('-'));
    match a {
        "git" if args.iter().any(|x| x.starts_with("--output")) => false,
        "git" if b == "branch" => BRANCH_READ
            .as_ref()
            .is_some_and(|re| args.iter().skip(1).all(|x| re.is_match(x))),
        "git" => GIT_READ.contains(&b),
        "find" => FIND_BAD.as_ref().is_some_and(|re| !re.is_match(seg)),
        // `--hostname-bin` runs a program.
        "rg" => !args.iter().any(|x| {
            x.starts_with("--pre") || *x == "--hostname-bin" || x.starts_with("--hostname-bin=")
        }),
        "yarn" => ["test", "lint", "type-check"].contains(&b) && no_flags,
        "npm" => b == "test" && no_flags,
        "node" => b == "--test" && no_flags,
        _ => PLAIN.contains(&a),
    }
}

fn deny_message(hands: &[String]) -> String {
    if hands.is_empty() {
        return "Hive: the brain plans; no hands are listed in hooks/policy.yaml".into();
    }
    format!(
        "Hive: the brain plans; dispatch edits to {}",
        hands.join(", ")
    )
}
