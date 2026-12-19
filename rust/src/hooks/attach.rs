//! `hive attach|detach`: Hive's PreToolUse group in project provider config (HIVE-044).
mod splice;
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::fs::{self, OpenOptions, Permissions};
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::Adapter;
use super::matrix::{self, Support};
use crate::commands::{self, Outcome, Prepared};
use crate::domain::{DomainError, sha256};
use crate::{journal, storage};

pub(super) const CLAUDE_MATCHER: &str = "Edit|Write|NotebookEdit|MultiEdit|Bash|PowerShell|Monitor";
pub(super) const CODEX_MATCHER: &str = "^(Bash|apply_patch)$";
const TIMEOUT: u32 = 90; // above DEDUP_WAIT (60 s)
const MIN_FAIL_CLOSED: (u32, u32, u32) = (2, 1, 295);
pub(super) const CODEX_TRUST: &str =
    "Codex: run /hooks once in this project to trust the Hive guard";

pub(crate) struct Target {
    pub rel: &'static str,
    pub file: &'static str,
    pub label: &'static str,
    pub matcher: &'static str,
    pub bin_env: &'static str,
    pub bin_name: &'static str,
}

pub(crate) fn target(a: Adapter) -> Target {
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
    format!(
        "{} hook dispatch --adapter {} --context {}",
        sh(bin),
        id(a),
        sh(ctx)
    )
}

fn id(a: Adapter) -> &'static str {
    match a {
        Adapter::Claude => "claude",
        Adapter::Codex => "codex",
    }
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
        // Relative and empty entries resolve inside the repo, which could plant the binary.
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(name))
        .find(|file| file.is_file())
}

pub(super) fn probe_version(
    bin: Option<&Path>,
    cwd: &Path,
    path_env: Option<&OsStr>,
    home: &Path,
) -> Option<String> {
    // The child runs inside the app repo: same PATH rule as `which`. An empty PATH means cwd, so drop it.
    let path_env = path_env
        .and_then(|p| {
            std::env::join_paths(std::env::split_paths(p).filter(|dir| dir.is_absolute())).ok()
        })
        .filter(|p| !p.is_empty());
    let env = [
        ("PATH", path_env.as_deref()),
        ("HOME", Some(home.as_os_str())),
    ]
    .into_iter()
    .filter_map(|(k, v)| Some((k.to_owned(), v?.to_str()?.to_owned())))
    .collect();
    let p = Prepared {
        id: "version".into(),
        executable: bin.filter(|b| b.is_absolute())?.to_owned(),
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
    proven: bool,
) -> Vec<String> {
    let v = version.unwrap_or("unknown");
    let label = target(a).label;
    let first = match support {
        Support::Blocking { .. } if proven => {
            format!("{label} {v}: PreToolUse blocking verified (docs/hook-capabilities.md)")
        }
        Support::Blocking { .. } => {
            format!(
                "{label} {v}: PreToolUse blocking is not yet proven by a live run (docs/hook-capabilities.md)"
            )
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

/// Doctor's lines for one agent; false when its binary is missing.
pub(crate) fn doctor(
    a: Adapter,
    app_root: &Path,
    home: &Path,
    provider_bin: Option<PathBuf>,
    path_env: Option<&OsStr>,
) -> (bool, Vec<String>) {
    let t = target(a);
    let Some(bin) = provider_bin.or_else(|| which(t.bin_name, path_env)) else {
        return (
            false,
            vec![format!(
                "missing {}: {} not on PATH (set {}); needed only to attach it",
                t.label, t.bin_name, t.bin_env
            )],
        );
    };
    let version = probe_version(Some(&bin), app_root, path_env, home);
    let v = version.as_deref();
    let support = matrix::lookup(a, v, "PreToolUse");
    let mut lines = notices(
        a,
        v,
        support,
        on_failure_block(a, v),
        matrix::live_pass(a, v, "PreToolUse"),
    );
    let line = match read_target(app_root, t.rel) {
        Err(_) => format!("cannot read {}", t.rel),
        Ok((_, bytes)) if bytes.as_deref().is_some_and(names_dispatch) => {
            format!("attached {}: {}", id(a), t.rel)
        }
        Ok(_) => format!("not attached {}", id(a)),
    };
    lines.push(line);
    (true, lines)
}

/// True when a PreToolUse hook command in this config runs `hook dispatch`.
fn names_dispatch(bytes: &[u8]) -> bool {
    let Ok(json) = serde_json::from_slice::<Value>(bytes) else {
        return false;
    };
    json["hooks"]["PreToolUse"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|group| group["hooks"].as_array())
        .flatten()
        .filter_map(|hook| hook["command"].as_str())
        .any(|command| command.contains("hook dispatch"))
}

pub const MAX_CONFIG: usize = 1 << 20;

#[derive(Debug, thiserror::Error)]
pub enum AttachError {
    #[error("{0}: symlink or not a regular file")]
    NotRegular(&'static str),
    #[error("{0}: too large")]
    TooLarge(&'static str),
    #[error("{0}: not a JSON object")]
    Invalid(&'static str),
    #[error("{0}: duplicate key")]
    DuplicateKey(&'static str),
    #[error("{0}: hooks must be an object and PreToolUse an array")]
    Shape(&'static str),
    #[error("{0}: a hook names Hive but is not Hive's; fix or remove it, then retry")]
    Ambiguous(&'static str),
    #[error(
        ".codex/config.toml: names a Hive hook; move it to .codex/hooks.json or remove it, then retry"
    )]
    CodexToml,
    #[error("{0}: changed while Hive was editing it; retry")]
    Changed(&'static str),
    #[error("{0}: cannot edit without changing other content")]
    SelfCheck(&'static str),
    #[error("{0}: cannot read or write")]
    Io(&'static str),
    #[error("attach state is unavailable")]
    State,
    #[error("attach backup does not match its record")]
    Backup,
    #[error("the hive binary or context path is not valid UTF-8")]
    NotUtf8,
}

impl From<AttachError> for DomainError {
    fn from(error: AttachError) -> Self {
        DomainError::Context(error.to_string())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verb {
    Attach,
    Detach,
}

pub struct AttachInputs {
    pub adapter: Adapter,
    pub app_root: PathBuf,
    pub ctx_root: PathBuf,
    pub state_dir: PathBuf,
    pub project_id: Option<String>,
    pub home: PathBuf,
    pub hive_bin: PathBuf,
    /// `CLAUDE_BIN` / `CODEX_BIN`, else found on `path_env`.
    pub provider_bin: Option<PathBuf>,
    pub path_env: Option<OsString>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Sidecar {
    v: u32,
    command: String,
    post_sha: String,
    original_sha: Option<String>,
    restorable: bool,
    created: Vec<Created>,
    /// The record this one replaced: it still holds if the config write never happened.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    previous: Option<Box<Sidecar>>,
}

impl Sidecar {
    /// The record that describes the config as it is now.
    fn settled(mut self, sha: &str, doc: &Value) -> Sidecar {
        let written = self.post_sha == sha || names(doc, &self.command);
        match self.previous.take() {
            Some(previous) if previous.post_sha == sha || !written => *previous,
            _ => self,
        }
    }
}

/// Whether any PreToolUse hook runs `command`.
fn names(doc: &Value, command: &str) -> bool {
    doc["hooks"]["PreToolUse"].as_array().is_some_and(|groups| {
        groups
            .iter()
            .filter_map(|group| group["hooks"].as_array())
            .flatten()
            .any(|hook| hook["command"] == command)
    })
}

#[derive(Debug, Serialize, Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Created {
    File,
    Hooks,
    PreToolUse,
}

const MARKERS: [&str; 2] = ["hook dispatch", ".hive/bin/guard.mjs"];
const LEGACY_GUARD: &str = ".hive/bin/guard.mjs";
const CODEX_CONFIG: &str = ".codex/config.toml";

#[derive(Clone, Copy)]
struct Owned {
    group: usize,
    hook: usize,
    alone: bool,
    /// The group is as Hive writes it (`matcher` and `hooks` only), so it may go whole.
    whole: bool,
}

fn known_commands(
    i: &AttachInputs,
    bin: &str,
    ctx: &str,
    sidecar: Option<&Sidecar>,
) -> Vec<String> {
    let id = id(i.adapter);
    let legacy = i
        .home
        .join(LEGACY_GUARD)
        .to_str()
        .map(|guard| format!("node {} {id} hands-careful,hands-mechanical", sh(guard)));
    [
        command(bin, i.adapter, ctx),
        format!("{} hook dispatch --adapter {id}", sh(bin)),
        format!("{bin} hook dispatch --adapter {id}"),
    ]
    .into_iter()
    .chain(legacy)
    .chain(sidecar.map(|s| s.command.clone()))
    .chain(sidecar.and_then(|s| Some(s.previous.as_ref()?.command.clone())))
    .collect()
}

/// Hive's hooks under PreToolUse. A Hive-looking command that is not one of them refuses.
fn scan(
    doc: &Value,
    known: &[String],
    matcher: &str,
    rel: &'static str,
) -> Result<Vec<Owned>, AttachError> {
    let Some(hooks) = doc.get("hooks") else {
        return Ok(vec![]);
    };
    let hooks = hooks.as_object().ok_or(AttachError::Shape(rel))?;
    let mut owned = Vec::new();
    for (event, groups) in hooks {
        let ours = event == "PreToolUse";
        let Some(groups) = groups.as_array() else {
            match ours {
                true => return Err(AttachError::Shape(rel)),
                false => continue,
            }
        };
        for (group, entry) in groups.iter().enumerate() {
            let Some(list) = entry.get("hooks").and_then(Value::as_array) else {
                continue;
            };
            for (hook, item) in list.iter().enumerate() {
                let Some(command) = item.get("command").and_then(Value::as_str) else {
                    continue;
                };
                if ours && known.iter().any(|k| k == command) {
                    let alone = list.len() == 1;
                    let whole = entry.as_object().is_some_and(|o| o.len() == 2)
                        && entry["matcher"] == matcher;
                    owned.push(Owned {
                        group,
                        hook,
                        alone,
                        whole,
                    });
                    continue;
                }
                if MARKERS.iter().any(|m| command.contains(m)) {
                    return Err(AttachError::Ambiguous(rel));
                }
            }
        }
    }
    Ok(owned)
}

/// The user's own guard, as v1 `hasUserGuard` finds it. Anything unreadable is no guard.
fn user_guard(home: &Path) -> bool {
    let path = home.join(".claude/settings.json");
    // Symlinks are followed (dotfile managers); a pipe or device would hang the read.
    if !fs::metadata(&path).is_ok_and(|m| m.is_file()) {
        return false;
    }
    let Some(doc) = read_capped(&path)
        .ok()
        .filter(|bytes| bytes.len() <= MAX_CONFIG)
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
    else {
        return false;
    };
    let covers = |matcher: Option<&Value>| match matcher.map(Value::as_str) {
        None | Some(Some("" | "*")) => true,
        Some(Some(m)) => regex::Regex::new(m)
            .is_ok_and(|re| ["Edit", "Write"].iter().any(|tool| re.is_match(tool))),
        Some(None) => false,
    };
    let guards = |hook: &Value| {
        hook["command"]
            .as_str()
            .is_some_and(|c| c.contains("guard") && !c.contains(LEGACY_GUARD))
    };
    doc["hooks"]["PreToolUse"].as_array().is_some_and(|groups| {
        groups.iter().any(|g| {
            covers(g.get("matcher"))
                && g["hooks"]
                    .as_array()
                    .is_some_and(|hooks| hooks.iter().any(guards))
        })
    })
}

/// At most one byte over the cap, so the caller can tell.
fn read_capped(path: &Path) -> std::io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(MAX_CONFIG as u64 + 1)
        .read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// `None` if absent; a symlink (dangling or not) or a non-regular file is refused.
fn read_regular(path: &Path, rel: &'static str) -> Result<Option<Vec<u8>>, AttachError> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(AttachError::Io(rel)),
        Ok(meta) if !meta.is_file() => return Err(AttachError::NotRegular(rel)),
        Ok(_) => {}
    }
    let bytes = read_capped(path).map_err(|_| AttachError::Io(rel))?;
    match bytes.len() > MAX_CONFIG {
        true => Err(AttachError::TooLarge(rel)),
        false => Ok(Some(bytes)),
    }
}

fn codex_toml_names_hive(app_root: &Path) -> Result<bool, AttachError> {
    let path = app_root.join(CODEX_CONFIG);
    match fs::symlink_metadata(&path) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
        Err(_) => return Err(AttachError::Io(CODEX_CONFIG)),
        Ok(_) => {}
    }
    // Codex follows a symlink here, so the scan does too; a pipe or device would hang the read.
    if !fs::metadata(&path).is_ok_and(|m| m.is_file()) {
        return Err(AttachError::NotRegular(CODEX_CONFIG));
    }
    let bytes = read_capped(&path).map_err(|_| AttachError::Io(CODEX_CONFIG))?;
    if bytes.len() > MAX_CONFIG {
        return Err(AttachError::TooLarge(CODEX_CONFIG));
    }
    let text = String::from_utf8_lossy(&bytes);
    Ok(MARKERS.iter().any(|m| text.contains(m)))
}

/// The real path of the config and its bytes, contained in the app repo.
fn read_target(
    app_root: &Path,
    rel: &'static str,
) -> Result<(PathBuf, Option<Vec<u8>>), AttachError> {
    // The lexical path first: resolving would follow the symlink it must refuse.
    read_regular(&app_root.join(rel), rel)?;
    let (path, _) =
        storage::resolve_for_write(app_root, Path::new(rel)).map_err(|_| AttachError::Io(rel))?;
    let bytes = read_regular(&path, rel)?;
    Ok((path, bytes))
}

/// The value of `key` in the object at `object`.
fn find(text: &str, object: splice::Span, key: &str) -> Option<splice::Span> {
    let members = splice::members(text, object).ok()?;
    members.into_iter().find(|m| m.key == key).map(|m| m.value)
}

/// The PreToolUse groups and the hooks of group `group`.
fn group_spans(text: &str, group: usize) -> Option<(Vec<splice::Span>, Vec<splice::Span>)> {
    let hooks = find(text, splice::root(text).ok()?, "hooks")?;
    let groups = splice::elements(text, find(text, hooks, "PreToolUse")?).ok()?;
    let list = find(text, *groups.get(group)?, "hooks")?;
    let list = splice::elements(text, list).ok()?;
    Some((groups, list))
}

/// Appends `before + group + after` to `container`, indented like its last entry.
fn insert(
    text: &str,
    container: splice::Span,
    last: Option<splice::Span>,
    [before, group, after]: [&str; 3],
) -> String {
    let indent = splice::indent_at(text, last.map_or(container.start, |l| l.start));
    let group = group.replace('\n', &format!("{}{indent}", splice::eol(text)));
    splice::append(text, container, last, &format!("{before}{group}{after}"))
}

/// Appends `group`, making PreToolUse and hooks as needed. Returns the text and what was made.
fn add_group(text: &str, group: &str) -> Option<(String, Vec<Created>)> {
    let member = |object: splice::Span, parts| {
        let members = splice::members(text, object).ok()?;
        Some(insert(text, object, members.last().map(|m| m.value), parts))
    };
    let root = splice::root(text).ok()?;
    let Some(hooks) = find(text, root, "hooks") else {
        let new = member(root, [r#""hooks": {"PreToolUse": ["#, group, "]}"])?;
        return Some((new, vec![Created::Hooks, Created::PreToolUse]));
    };
    let Some(list) = find(text, hooks, "PreToolUse") else {
        let new = member(hooks, [r#""PreToolUse": ["#, group, "]"])?;
        return Some((new, vec![Created::PreToolUse]));
    };
    let last = splice::elements(text, list).ok()?.last().copied();
    Some((insert(text, list, last, ["", group, ""]), vec![]))
}

/// Removes member `key` if it is empty and it is the last or only one.
fn drop_empty(text: &str, object: splice::Span, key: &str) -> Option<String> {
    let members = splice::members(text, object).ok()?;
    let i = members.iter().position(|m| m.key == key)?;
    let value = members.get(i)?.value;
    let inner = text.get(value.start.checked_add(1)?..value.end.checked_sub(1)?)?;
    if !inner.trim_ascii().is_empty() || i + 1 != members.len() {
        return None;
    }
    let mut spans: Vec<splice::Span> = members.iter().map(|m| m.value).collect();
    if let [only] = spans.as_mut_slice() {
        only.start = splice::key_start(text, object);
    }
    Some(splice::remove(text, &spans, i))
}

/// Swaps the hook element at `at` for `hook`, leaving the rest of its group as it is.
fn replace_hook(text: &str, at: &Owned, hook: &str) -> Option<String> {
    let (_, hooks) = group_spans(text, at.group)?;
    let span = *hooks.get(at.hook)?;
    let indent = splice::indent_at(text, span.start);
    let hook = hook.replace('\n', &format!("{}{indent}", splice::eol(text)));
    let (head, tail) = (text.get(..span.start)?, text.get(span.end..)?);
    Some(format!("{head}{hook}{tail}"))
}

/// Removes `owned`, then appends `add`, then drops the emptied containers in `drop_created`.
/// The list returned holds what was created (with `add`) or dropped.
fn edit_text(
    text: &str,
    owned: &[Owned],
    add: Option<&str>,
    drop_created: &[Created],
    rel: &'static str,
) -> Result<(String, Vec<Created>), AttachError> {
    let failed = || AttachError::SelfCheck(rel);
    let mut new = text.to_owned();
    let mut changed = Vec::new();
    let mut order: Vec<_> = owned.iter().map(|o| (o.group, o.hook, o.whole)).collect();
    order.sort_unstable_by(|a, b| b.cmp(a));
    for (group, hook, whole) in order {
        let (groups, hooks) = group_spans(&new, group).ok_or_else(failed)?;
        // Counted now: two owned hooks in one group empty it.
        new = match hooks.len() {
            1 if whole => splice::remove(&new, &groups, group),
            _ => splice::remove(&new, &hooks, hook),
        };
    }
    if let Some(group) = add {
        (new, changed) = add_group(&new, group).ok_or_else(failed)?;
    }
    for (container, key, parent) in [
        (Created::PreToolUse, "PreToolUse", Some("hooks")),
        (Created::Hooks, "hooks", None),
    ] {
        if !drop_created.contains(&container) {
            continue;
        }
        let root = splice::root(&new).map_err(|_| failed())?;
        let object = match parent {
            Some(parent) => find(&new, root, parent),
            None => Some(root),
        };
        if let Some(edited) = object.and_then(|object| drop_empty(&new, object, key)) {
            new = edited;
            changed.push(container);
        }
    }
    Ok((new, changed))
}

/// The same edit as `edit_text`, on a `Value`.
fn semantic(doc: &Value, owned: &[Owned], add: Option<&Value>, dropped: &[Created]) -> Value {
    let mut doc = doc.clone();
    let mut order: Vec<_> = owned.iter().map(|o| (o.group, o.hook, o.whole)).collect();
    order.sort_unstable_by(|a, b| b.cmp(a));
    let groups = doc
        .pointer_mut("/hooks/PreToolUse")
        .and_then(Value::as_array_mut);
    if let Some(groups) = groups {
        for (group, hook, whole) in order {
            let Some(list) = groups
                .get_mut(group)
                .and_then(|g| g.get_mut("hooks"))
                .and_then(Value::as_array_mut)
            else {
                continue;
            };
            match list.len() {
                1 if whole => drop(groups.remove(group)),
                n if hook < n => drop(list.remove(hook)),
                _ => {}
            }
        }
    }
    if let Some(group) = add
        && let Some(list) = doc
            .as_object_mut()
            .map(|root| root.entry("hooks").or_insert_with(|| json!({})))
            .and_then(Value::as_object_mut)
            .map(|hooks| hooks.entry("PreToolUse").or_insert_with(|| json!([])))
            .and_then(Value::as_array_mut)
    {
        list.push(group.clone());
    }
    if dropped.contains(&Created::PreToolUse)
        && let Some(hooks) = doc.get_mut("hooks").and_then(Value::as_object_mut)
        && hooks.get("PreToolUse") == Some(&json!([]))
    {
        hooks.remove("PreToolUse");
    }
    if dropped.contains(&Created::Hooks)
        && let Some(root) = doc.as_object_mut()
        && root.get("hooks") == Some(&json!({}))
    {
        root.remove("hooks");
    }
    doc
}

fn self_check(new: &str, expected: &Value, rel: &'static str) -> Result<(), AttachError> {
    serde_json::from_str::<Value>(new)
        .ok()
        .filter(|got| got == expected)
        .map(drop)
        .ok_or(AttachError::SelfCheck(rel))
}

/// A new file beside `path` holding `bytes`; removed again if it cannot be completed.
fn write_temp(path: &Path, bytes: &[u8], mode: u32) -> Option<PathBuf> {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()?
        .as_nanos();
    let name = path.file_name()?.to_str()?;
    let tmp = path.with_file_name(format!(".{name}.hive-{}-{nanos}", std::process::id()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(&tmp)
        .ok()?;
    // The umask trimmed the mode at creation.
    let written = file
        .set_permissions(Permissions::from_mode(mode))
        .and_then(|()| file.write_all(bytes))
        .and_then(|()| file.sync_all());
    match written {
        Ok(()) => Some(tmp),
        Err(_) => {
            let _ = fs::remove_file(&tmp);
            None
        }
    }
}

/// Replaces (or with `None`, deletes) `path` only while it still holds `expected`.
fn write_checked(
    path: &Path,
    expected: Option<&[u8]>,
    new: Option<&[u8]>,
    rel: &'static str,
) -> Result<(), AttachError> {
    let io = || AttachError::Io(rel);
    let mode = fs::symlink_metadata(path).map_or(0o600, |m| m.permissions().mode() & 0o7777);
    fs::create_dir_all(path.parent().ok_or_else(io)?).map_err(|_| io())?;
    let tmp = match new {
        Some(bytes) => Some(write_temp(path, bytes, mode).ok_or_else(io)?),
        None => None,
    };
    // ponytail: compare-then-rename leaves a microsecond race with a concurrent writer; add flock if it ever bites
    let done = read_regular(path, rel).and_then(|current| {
        if current.as_deref() != expected {
            return Err(AttachError::Changed(rel));
        }
        match &tmp {
            Some(tmp) => fs::rename(tmp, path),
            None => fs::remove_file(path),
        }
        .map_err(|_| io())
    });
    if done.is_err()
        && let Some(tmp) = &tmp
    {
        let _ = fs::remove_file(tmp);
    }
    done
}

/// `<state>/attach/<project>/<agent>`, 0700 and never inside a repo.
fn agent_dir(i: &AttachInputs) -> Result<PathBuf, AttachError> {
    let key = super::state::project_key(i.project_id.as_deref(), &i.ctx_root);
    let project = journal::project_dir(
        &i.state_dir.join("attach"),
        &key,
        &[&i.ctx_root, &i.app_root],
    )
    .map_err(|_| AttachError::State)?;
    let dir = project.join(id(i.adapter));
    journal::private_dir(&project, &dir).map_err(|_| AttachError::State)?;
    Ok(dir)
}

fn sidecar_path(dir: &Path, file: &str) -> PathBuf {
    dir.join(format!("{file}.attached.json"))
}

/// Worktrees of one project share the file, so records are keyed by the resolved target.
fn record_key(target: &Path) -> String {
    sha256(target.as_os_str().as_encoded_bytes())
}

fn read_records(dir: &Path, file: &str) -> Result<BTreeMap<String, Sidecar>, AttachError> {
    let path = sidecar_path(dir, file);
    let Some(bytes) = read_regular(&path, "attach state").map_err(|_| AttachError::State)? else {
        return Ok(BTreeMap::new());
    };
    let records = serde_json::from_slice::<BTreeMap<String, Value>>(&bytes)
        .map_err(|_| AttachError::State)?;
    records
        .into_iter()
        .map(|(key, record)| {
            // serde would also fill the struct positionally from a JSON array.
            if !record.is_object() {
                return Err(AttachError::State);
            }
            serde_json::from_value::<Sidecar>(record)
                .ok()
                .filter(|s| s.v == 1)
                .map(|s| (key, s))
                .ok_or(AttachError::State)
        })
        .collect()
}

/// Sets or, with `None`, drops the record for `target`; no records, no file.
fn put_record(
    dir: &Path,
    file: &str,
    target: &Path,
    record: Option<Sidecar>,
) -> Result<(), AttachError> {
    let path = sidecar_path(dir, file);
    // Held until return; the lock file stays, since unlinking it would let two writers in.
    let lock = OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .open(dir.join(format!("{file}.attached.lock")))
        .map_err(|_| AttachError::State)?;
    lock.lock().map_err(|_| AttachError::State)?;
    let mut records = read_records(dir, file)?;
    let key = record_key(target);
    match record {
        Some(record) => {
            records.insert(key, record);
        }
        None if records.remove(&key).is_none() => return Ok(()),
        None => {}
    }
    if records.is_empty() {
        return fs::remove_file(path).map_err(|_| AttachError::State);
    }
    let bytes = serde_json::to_vec(&records).map_err(|_| AttachError::State)?;
    let tmp = write_temp(&path, &bytes, 0o600).ok_or(AttachError::State)?;
    fs::rename(&tmp, &path).map_err(|_| {
        let _ = fs::remove_file(&tmp);
        AttachError::State
    })
}

fn backup_name(file: &str, sha: &str) -> Option<String> {
    Some(format!("{file}.{}.orig", sha.get(..12)?))
}

/// Keeps `bytes` under a content-addressed name, reused only if it holds the same bytes.
fn backup(dir: &Path, file: &str, bytes: &[u8]) -> Result<String, AttachError> {
    let name = backup_name(file, &sha256(bytes)).ok_or(AttachError::Backup)?;
    let path = dir.join(&name);
    let open = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path);
    let mut new = match open {
        Ok(new) => new,
        Err(e) if e.kind() == ErrorKind::AlreadyExists => {
            return match read_regular(&path, "attach state") {
                Ok(Some(old)) if old == bytes => Ok(name),
                _ => Err(AttachError::Backup),
            };
        }
        Err(_) => return Err(AttachError::State),
    };
    let written = new.write_all(bytes).and_then(|()| new.sync_all());
    written.map(|()| name).map_err(|_| {
        // A partial backup would block every later attach of these bytes.
        let _ = fs::remove_file(&path);
        AttachError::State
    })
}

/// The backup recorded as `sha`, only if it still hashes to it.
fn read_backup(dir: &Path, file: &str, sha: &str) -> Result<Vec<u8>, AttachError> {
    let name = backup_name(file, sha).ok_or(AttachError::Backup)?;
    read_regular(&dir.join(name), "attach state")
        .ok()
        .flatten()
        .filter(|bytes| sha256(bytes) == sha)
        .ok_or(AttachError::Backup)
}

/// Returns the lines to print.
pub fn run(i: &AttachInputs, verb: Verb) -> Result<Vec<String>, DomainError> {
    let t = target(i.adapter);
    let (rel, id) = (t.rel, id(i.adapter));
    let toml = match i.adapter {
        Adapter::Codex => codex_toml_names_hive(&i.app_root),
        Adapter::Claude => Ok(false),
    };
    // A config that cannot be scanned blocks attach, never detach.
    let warning = match toml {
        Ok(true) => return Err(AttachError::CodexToml.into()),
        Ok(false) => None,
        Err(e) if verb == Verb::Detach => {
            Some(format!("warning: {e}; not scanned for a Hive hook"))
        }
        Err(e) => return Err(e.into()),
    };
    let bin = i.hive_bin.to_str().ok_or(AttachError::NotUtf8)?;
    let ctx = i.ctx_root.to_str().ok_or(AttachError::NotUtf8)?;
    let (path, current) = read_target(&i.app_root, rel)?;
    if verb == Verb::Attach && i.adapter == Adapter::Claude && user_guard(&i.home) {
        return Ok(vec![
            "Claude: your own guard is active; Hive guard not added".into(),
        ]);
    }
    let text = current
        .as_deref()
        .map(std::str::from_utf8)
        .transpose()
        .map_err(|_| AttachError::Invalid(rel))?;
    let doc = match text {
        None => json!({}),
        Some(text) => {
            splice::root(text).map_err(|e| match e {
                splice::SpliceError::Duplicate => AttachError::DuplicateKey(rel),
                splice::SpliceError::Invalid => AttachError::Invalid(rel),
            })?;
            serde_json::from_str::<Value>(text).map_err(|_| AttachError::Invalid(rel))?
        }
    };
    let dir = agent_dir(i)?;
    let side = read_records(&dir, t.file)?.remove(&record_key(&path));
    let known = known_commands(i, bin, ctx, side.as_ref());
    let owned = scan(&doc, &known, t.matcher, rel)?;
    let before = sha256(current.as_deref().unwrap_or_default());
    let side = side.map(|s| s.settled(&before, &doc));

    if verb == Verb::Detach {
        let done = |line: String| Ok(std::iter::once(line).chain(warning.clone()).collect());
        let Some(text) = text.filter(|_| !owned.is_empty()) else {
            put_record(&dir, t.file, &path, None)?;
            return done(format!("nothing to detach for {id}"));
        };
        let post = sha256(text.as_bytes());
        if let Some(s) = side.as_ref().filter(|s| s.restorable && s.post_sha == post) {
            let original = s
                .original_sha
                .as_deref()
                .map(|sha| read_backup(&dir, t.file, sha))
                .transpose()?;
            write_checked(&path, current.as_deref(), original.as_deref(), rel)?;
            put_record(&dir, t.file, &path, None)?;
            return done(format!("detached {id}: {rel}"));
        }
        let created = side.map(|s| s.created).unwrap_or_default();
        let (new, dropped) = edit_text(text, &owned, None, &created, rel)?;
        let expected = semantic(&doc, &owned, None, &dropped);
        self_check(&new, &expected, rel)?;
        let delete = created.contains(&Created::File) && expected == json!({});
        let new = (!delete).then_some(new.as_bytes());
        write_checked(&path, current.as_deref(), new, rel)?;
        put_record(&dir, t.file, &path, None)?;
        return done(format!("detached {id}: {rel}"));
    }

    let provider = i
        .provider_bin
        .clone()
        .or_else(|| which(t.bin_name, i.path_env.as_deref()));
    let version = probe_version(
        provider.as_deref(),
        &i.app_root,
        i.path_env.as_deref(),
        &i.home,
    );
    let support = matrix::lookup(i.adapter, version.as_deref(), "PreToolUse");
    // An unreadable version must not drop a fail-closed flag that is already there.
    let kept = i.adapter == Adapter::Claude
        && version.is_none()
        && owned
            .iter()
            .any(|o| doc["hooks"]["PreToolUse"][o.group]["hooks"][o.hook]["onFailure"] == "block");
    let block = kept || on_failure_block(i.adapter, version.as_deref());
    let proven = matrix::live_pass(i.adapter, version.as_deref(), "PreToolUse");
    let command = command(bin, i.adapter, ctx);
    let want = group_value(i.adapter, &command, block);
    let lines = |first: String| {
        std::iter::once(first)
            .chain(notices(
                i.adapter,
                version.as_deref(),
                support,
                block,
                proven,
            ))
            .chain(kept.then(|| {
                "Claude Code unknown: kept onFailure: block from the existing Hive entry".into()
            }))
            .collect()
    };
    if let [only] = owned.as_slice()
        && only.alone
        && doc["hooks"]["PreToolUse"][only.group]["hooks"][0] == want["hooks"][0]
    {
        return Ok(lines(format!("already attached {id}: {rel}")));
    }
    // A group the user changed keeps its bytes: only Hive's hook element is swapped.
    let keep = owned.iter().position(|o| o.alone && !o.whole);
    let (new, created, expected) = match (text, keep) {
        (None, _) => (
            new_file(i.adapter, &command, block),
            vec![Created::File, Created::Hooks, Created::PreToolUse],
            semantic(&doc, &owned, Some(&want), &[]),
        ),
        (Some(text), None) => {
            let group = group_text(i.adapter, &command, block, "", "\n");
            let (new, created) = edit_text(text, &owned, Some(&group), &[], rel)?;
            (new, created, semantic(&doc, &owned, Some(&want), &[]))
        }
        (Some(text), Some(at)) => {
            let failed = || AttachError::SelfCheck(rel);
            let mut rest = owned.iter().collect::<Vec<_>>();
            let at = rest.remove(at);
            // Strings and integers only, so serialization cannot fail.
            let hook = serde_json::to_string_pretty(&group(i.adapter, &command, block).hooks[0])
                .unwrap_or_default();
            let swapped = replace_hook(text, at, &hook).ok_or_else(failed)?;
            let mut swapped_doc = doc.clone();
            swapped_doc["hooks"]["PreToolUse"][at.group]["hooks"][at.hook] =
                want["hooks"][0].clone();
            let rest: Vec<Owned> = rest.into_iter().copied().collect();
            let (new, created) = edit_text(&swapped, &rest, None, &[], rel)?;
            (new, created, semantic(&swapped_doc, &rest, None, &[]))
        }
    };
    self_check(&new, &expected, rel)?;
    let saved = current
        .as_deref()
        .map(|bytes| backup(&dir, t.file, bytes))
        .transpose()?;
    // An untouched earlier attach keeps its restore point and what it created.
    let (original_sha, restorable, created) = match side.as_ref().filter(|s| s.post_sha == before) {
        Some(s) => (s.original_sha.clone(), s.restorable, s.created.clone()),
        None => (current.as_ref().map(|_| before), owned.is_empty(), created),
    };
    let sidecar = Sidecar {
        v: 1,
        command,
        post_sha: sha256(new.as_bytes()),
        original_sha,
        restorable,
        created,
        previous: side.map(Box::new),
    };
    // Record first: a config Hive cannot account for could not be detached.
    put_record(&dir, t.file, &path, Some(sidecar))?;
    write_checked(&path, current.as_deref(), Some(new.as_bytes()), rel)?;
    let mut out: Vec<String> = lines(format!("attached {id}: {rel}"));
    if let Some(name) = saved {
        let key = super::state::project_key(i.project_id.as_deref(), &i.ctx_root);
        out.push(format!("backup: attach/{key}/{id}/{name}"));
    }
    Ok(out)
}
