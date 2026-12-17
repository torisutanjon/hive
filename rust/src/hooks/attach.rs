//! `hive attach|detach`: Hive's PreToolUse group in project provider config (HIVE-044).
#![allow(dead_code)] // called by the attach CLI in Goal 3; removed there
#[cfg(test)]
mod tests;

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use serde::Serialize;

use super::Adapter;
use super::matrix::Support;
use crate::commands::{self, Outcome, Prepared};

pub(super) const CLAUDE_MATCHER: &str = "Edit|Write|NotebookEdit|MultiEdit|Bash|PowerShell|Monitor";
pub(super) const CODEX_MATCHER: &str = "^(Bash|apply_patch)$";
const TIMEOUT: u32 = 90; // above DEDUP_WAIT (60 s)
const MIN_FAIL_CLOSED: (u32, u32, u32) = (2, 1, 295);
pub(super) const CODEX_TRUST: &str =
    "Codex: run /hooks once in this project to trust the Hive guard";

pub(super) struct Target {
    pub rel: &'static str,
    pub file: &'static str,
    pub label: &'static str,
    pub matcher: &'static str,
    pub bin_env: &'static str,
    pub bin_name: &'static str,
}

pub(super) fn target(a: Adapter) -> Target {
    match a {
        Adapter::Claude => Target {
            rel: ".claude/settings.local.json",
            file: "settings.local.json",
            label: "Claude Code",
            matcher: CLAUDE_MATCHER,
            bin_env: "CLAUDE_BIN",
            bin_name: "claude",
        },
        Adapter::Codex => Target {
            rel: ".codex/hooks.json",
            file: "hooks.json",
            label: "Codex",
            matcher: CODEX_MATCHER,
            bin_env: "CODEX_BIN",
            bin_name: "codex",
        },
    }
}

pub(super) fn sh(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

pub(super) fn command(bin: &str, a: Adapter, ctx: &str) -> String {
    let id = match a {
        Adapter::Claude => "claude",
        Adapter::Codex => "codex",
    };
    format!(
        "{} hook dispatch --adapter {id} --context {}",
        sh(bin),
        sh(ctx)
    )
}

#[derive(Serialize)]
struct Group<'a> {
    matcher: &'a str,
    hooks: [HookEntry<'a>; 1],
}

#[derive(Serialize)]
struct HookEntry<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    command: &'a str,
    timeout: u32,
    #[serde(rename = "onFailure", skip_serializing_if = "Option::is_none")]
    on_failure: Option<&'static str>,
}

fn group(a: Adapter, command: &str, block: bool) -> Group<'_> {
    Group {
        matcher: target(a).matcher,
        hooks: [HookEntry {
            kind: "command",
            command,
            timeout: TIMEOUT,
            on_failure: (a == Adapter::Claude && block).then_some("block"),
        }],
    }
}

pub(super) fn group_value(a: Adapter, command: &str, block: bool) -> serde_json::Value {
    // Strings and integers only, so serialization cannot fail.
    serde_json::to_value(group(a, command, block)).unwrap_or_default()
}

pub(super) fn group_text(
    a: Adapter,
    command: &str,
    block: bool,
    indent: &str,
    eol: &str,
) -> String {
    // Strings and integers only, so serialization cannot fail.
    let pretty = serde_json::to_string_pretty(&group(a, command, block)).unwrap_or_default();
    pretty
        .lines()
        .collect::<Vec<_>>()
        .join(&format!("{eol}{indent}"))
}

pub(super) fn new_file(a: Adapter, command: &str, block: bool) -> String {
    let group = group_text(a, command, block, "      ", "\n");
    format!("{{\n  \"hooks\": {{\n    \"PreToolUse\": [\n      {group}\n    ]\n  }}\n}}\n")
}

pub(super) fn parse_version(text: &str) -> Option<String> {
    let part = |p: &str| (1..=6).contains(&p.len());
    text.split(|c: char| !(c.is_ascii_digit() || c == '.'))
        .find(|token| token.split('.').count() == 3 && token.split('.').all(part))
        .map(str::to_owned)
}

pub(super) fn on_failure_block(a: Adapter, version: Option<&str>) -> bool {
    let triple = |v: &str| {
        let mut parts = v.split('.').map(str::parse::<u32>);
        Some((
            parts.next()?.ok()?,
            parts.next()?.ok()?,
            parts.next()?.ok()?,
        ))
    };
    a == Adapter::Claude
        && version
            .and_then(triple)
            .is_some_and(|v| v >= MIN_FAIL_CLOSED)
}

pub(super) fn which(name: &str, path_env: Option<&OsStr>) -> Option<PathBuf> {
    std::env::split_paths(path_env?)
        .map(|dir| dir.join(name))
        .find(|file| file.is_file())
}

pub(super) fn probe_version(
    bin: Option<&Path>,
    cwd: &Path,
    path_env: Option<&OsStr>,
    home: &Path,
) -> Option<String> {
    let env = [("PATH", path_env), ("HOME", Some(home.as_os_str()))]
        .into_iter()
        .filter_map(|(k, v)| Some((k.to_owned(), v?.to_str()?.to_owned())))
        .collect();
    let p = Prepared {
        id: "version".into(),
        executable: bin?.to_owned(),
        argv: vec!["--version".into()],
        cwd: cwd.to_owned(),
        env,
        timeout: Duration::from_secs(10),
        max_output_bytes: 4096,
        def_hash: String::new(),
        stdin: None,
        extra_env: vec![],
    };
    let r = commands::execute(&p, &AtomicBool::new(false));
    match r.outcome {
        Outcome::Passed => parse_version(&String::from_utf8_lossy(&r.stdout)),
        _ => None,
    }
}

pub(super) fn notices(
    a: Adapter,
    version: Option<&str>,
    support: Support,
    block: bool,
) -> Vec<String> {
    let v = version.unwrap_or("unknown");
    let label = target(a).label;
    let first = match support {
        Support::Blocking { .. } => {
            format!("{label} {v}: PreToolUse blocking verified (docs/hook-capabilities.md)")
        }
        Support::Advisory => {
            format!("{label} {v}: advisory only; the hook is not advertised as blocking")
        }
        Support::Unverified => {
            format!("{label} {v}: unverified; the hook is not advertised as blocking")
        }
    };
    let second = match a {
        Adapter::Claude => (!block).then(|| {
            format!(
                "{label} {v}: below 2.1.295 or unknown, so the guard fails open if it crashes or times out"
            )
        }),
        Adapter::Codex => Some(CODEX_TRUST.to_owned()),
    };
    std::iter::once(first).chain(second).collect()
}
