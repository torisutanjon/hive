//! Verified (provider, version, hook) entries. Anything not listed is unverified (AC5).

use super::Adapter;

pub const CLAUDE_DOC: &str = "https://code.claude.com/docs/en/hooks";
pub const CODEX_DOC: &str = "https://learn.chatgpt.com/docs/hooks.md";

#[derive(Debug, Clone, Copy)]
// `matcher`, `prerequisites`, `doc` and `live` are the record the doc-equality test reads.
#[cfg_attr(not(test), expect(dead_code))]
pub struct Row {
    pub provider: Adapter,
    pub version: &'static str,
    pub hook: &'static str,
    pub matcher: &'static str,
    pub blocking: bool,
    pub fail_closed: bool,
    pub prerequisites: &'static str,
    pub doc: &'static str,
    /// "pending" until Goal 5 records "pass <date>" or "fail <date>".
    pub live: &'static str,
}

const CLAUDE_MATCHER: &str = "Edit|Write|NotebookEdit|MultiEdit|Bash|PowerShell|Monitor";

pub const ROWS: &[Row] = &[
    Row {
        provider: Adapter::Claude,
        version: "2.1.348",
        hook: "PreToolUse",
        matcher: CLAUDE_MATCHER,
        blocking: true,
        fail_closed: true,
        prerequisites: "project .claude/settings.local.json; onFailure block (2.1.295+) makes it fail closed",
        doc: CLAUDE_DOC,
        live: "pass 2026-12-18",
    },
    Row {
        provider: Adapter::Claude,
        version: "2.1.351",
        hook: "PreToolUse",
        matcher: CLAUDE_MATCHER,
        blocking: true,
        fail_closed: true,
        prerequisites: "project .claude/settings.local.json; onFailure block (2.1.295+) makes it fail closed",
        doc: CLAUDE_DOC,
        live: "pass 2026-12-18",
    },
    Row {
        provider: Adapter::Codex,
        version: "0.178.0",
        hook: "PreToolUse",
        matcher: "^(Bash|apply_patch)$",
        blocking: true,
        fail_closed: false,
        prerequisites: "project trust; hook trust via /hooks or --dangerously-bypass-hook-trust; fail-open behaviour undocumented",
        doc: CODEX_DOC,
        live: "pass 2026-12-18",
    },
    Row {
        provider: Adapter::Claude,
        version: "2.1.289",
        hook: "PreToolUse",
        matcher: CLAUDE_MATCHER,
        blocking: false,
        fail_closed: false,
        prerequisites: "below 2.1.295: no onFailure, fails open; advisory only",
        doc: CLAUDE_DOC,
        live: "not run",
    },
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Support {
    Blocking { fail_closed: bool },
    Advisory,
    Unverified,
}

/// Whether a live run has proven this entry.
pub fn live_pass(provider: Adapter, version: Option<&str>, hook: &str) -> bool {
    ROWS.iter().any(|r| {
        r.provider == provider
            && Some(r.version) == version
            && r.hook == hook
            && r.live.starts_with("pass ")
    })
}

pub fn lookup(provider: Adapter, version: Option<&str>, hook: &str) -> Support {
    let Some(version) = version else {
        return Support::Unverified;
    };
    let Some(row) = ROWS
        .iter()
        .find(|r| r.provider == provider && r.version == version && r.hook == hook)
    else {
        return Support::Unverified;
    };
    match row.blocking {
        true => Support::Blocking {
            fail_closed: row.fail_closed,
        },
        false => Support::Advisory,
    }
}
