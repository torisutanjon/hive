//! ICM context bundle (schema 2): catalogs, bounded reads, the standard workflow, validation, digest.
#![cfg_attr(not(test), allow(dead_code))] // wired by HIVE-027 (active_run/validate/stages have no non-test caller until then)

use std::collections::{BTreeMap, BTreeSet};
use std::fs::OpenOptions;
use std::io::{ErrorKind, Read};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use regex::Regex;
use rustix::fs::OFlags;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::config;
use crate::domain::{self, DomainError, ReadResult, context};
use crate::storage::{ContextRepo, StorageError};
use crate::workflow::FRONT;

pub const RECORD_LIMIT: u64 = 256 * 1024;
pub const PAGE_MAX: usize = 50;
pub const SHELVES: [&str; 9] = [
    "policy",
    "workflows",
    "commands",
    "skills",
    "context",
    "specs",
    "decisions",
    "tickets",
    "sessions",
];

#[derive(Debug, Clone, PartialEq)]
pub struct CatalogEntry {
    pub id: String,
    pub title: String,
    pub summary: String,
    pub status: String,
    pub r#ref: String,
}
#[derive(Debug, PartialEq)]
pub struct Page {
    pub entries: Vec<CatalogEntry>,
    pub next: Option<String>,
}
#[derive(Debug, PartialEq)]
pub struct Stage {
    pub id: String,
    pub contract: String,
    pub next: Vec<String>,
    pub rework: Vec<String>,
    pub gates: Vec<Gate>,
    pub approval: bool,
}
#[derive(Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Gate {
    pub command: String,
    pub expect: crate::commands::Expect,
}
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Diagnostic {
    Unresolved {
        from: String,
        field: String,
        to: String,
    },
    SelfLoop {
        path: String,
    },
    Cycle {
        paths: Vec<String>,
    },
    ShadowedIndex {
        path: String,
    },
    Invalid {
        path: String,
        message: String,
    },
}

const TEXT_MAX: usize = 200;

#[derive(Deserialize)]
struct Meta {
    id: String,
    title: String,
    summary: String,
    status: String,
    #[serde(default)]
    requires: Vec<String>,
    #[serde(default)]
    links: Vec<String>,
}

fn read_bytes(repo: &ContextRepo, rel: &str) -> Result<Vec<u8>, DomainError> {
    let abs = repo.resolve_safe(Path::new(rel))?;
    let io = |e: std::io::Error| match e.kind() {
        ErrorKind::NotFound => context("not found"),
        _ => DomainError::Internal,
    };
    // NONBLOCK, then fstat: a FIFO swapped in after a check cannot block the open.
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(OFlags::NONBLOCK.bits() as i32)
        .open(&abs)
        .map_err(io)?;
    if !file.metadata().map_err(io)?.is_file() {
        return Err(context("not a file"));
    }
    let mut buf = Vec::new();
    file.take(RECORD_LIMIT + 1)
        .read_to_end(&mut buf)
        .map_err(io)?;
    if buf.len() as u64 > RECORD_LIMIT {
        return Err(DomainError::Context(format!(
            "record exceeds {RECORD_LIMIT} bytes"
        )));
    }
    Ok(buf)
}

/// `.yaml` → the whole text; otherwise the FRONT capture (CRLF→LF first), None without frontmatter.
fn metadata_yaml(rel: &str, bytes: &[u8]) -> Result<Option<String>, DomainError> {
    let text = std::str::from_utf8(bytes)
        .map_err(|_| DomainError::Context(format!("{rel}: not UTF-8")))?;
    if rel.ends_with(".yaml") {
        return Ok(Some(text.to_owned()));
    }
    let front = Regex::new(FRONT).map_err(|_| DomainError::Internal)?;
    Ok(front
        .captures(&text.replace("\r\n", "\n"))
        .map(|c| c[1].to_owned()))
}

fn parse<T: DeserializeOwned>(rel: &str, yaml: &str) -> Result<T, DomainError> {
    // The serde error is dropped: it quotes the source.
    serde_saphyr::from_str_with_options(yaml, config::yaml_options())
        .map_err(|_| DomainError::Context(format!("{rel}: metadata is not valid YAML")))
}

fn meta(repo: &ContextRepo, rel: &str) -> Result<Meta, DomainError> {
    let invalid = |message: &str| DomainError::Context(format!("{rel}: {message}"));
    let yaml = metadata_yaml(rel, &read_bytes(repo, rel)?)?
        .ok_or_else(|| invalid("missing frontmatter"))?;
    let m: Meta = parse(rel, &yaml)?;
    if m.id.is_empty()
        || m.id.len() > 128
        || m.id.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(invalid("invalid id"));
    }
    if [&m.title, &m.summary, &m.status]
        .iter()
        .any(|f| f.trim().is_empty())
    {
        return Err(invalid("missing title, summary or status"));
    }
    Ok(m)
}

/// Record paths of a shelf, '/'-joined, repo-relative.
fn records(repo: &ContextRepo, shelf: &str) -> Result<Vec<String>, DomainError> {
    if !SHELVES.contains(&shelf) {
        return Err(context("unknown shelf"));
    }
    match repo.resolve_safe(Path::new(shelf)) {
        Ok(_) => {}
        Err(StorageError::NotFound) => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    }
    let is_file = |rel: &String| {
        repo.resolve_safe(Path::new(rel))
            .is_ok_and(|abs| abs.is_file())
    };
    let mut out = Vec::new();
    for domain::Entry { name, kind } in domain::list(repo, shelf)? {
        let file = kind == domain::EntryKind::File;
        let rel = match shelf {
            "commands" => (file && name.ends_with(".yaml")).then(|| format!("{shelf}/{name}")),
            "skills" => (!file)
                .then(|| format!("{shelf}/{name}/SKILL.md"))
                .filter(is_file),
            "workflows" => (!file)
                .then(|| format!("{shelf}/{name}/workflow.yaml"))
                .filter(is_file),
            _ => (file
                && name.ends_with(".md")
                && !name.eq_ignore_ascii_case("INDEX.md")
                && !name.eq_ignore_ascii_case("README.md"))
            .then(|| format!("{shelf}/{name}")),
        };
        out.extend(rel);
    }
    Ok(out)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Strict lowercase hex, even length, at most 256 chars.
fn unhex(s: &str) -> Option<Vec<u8>> {
    let digit = |c: u8| match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        _ => None,
    };
    if s.len() > 256 || !s.len().is_multiple_of(2) {
        return None;
    }
    s.as_bytes()
        .chunks(2)
        .map(|p| Some(digit(p[0])? << 4 | digit(p[1])?))
        .collect()
}

/// Keeps a frontmatter value from faking an entry or a `Next page:` line.
fn one_line(s: &str, max: usize) -> String {
    s.chars()
        .map(|c| {
            if c.is_control() || matches!(c, '\u{2028}' | '\u{2029}') {
                ' '
            } else {
                c
            }
        })
        .take(max)
        .collect()
}

pub fn read_record(repo: &ContextRepo, rel: &str) -> Result<ReadResult, DomainError> {
    let bytes = read_bytes(repo, rel)?;
    Ok(ReadResult {
        version: domain::sha256(&bytes),
        content: String::from_utf8_lossy(&bytes).into_owned(),
    })
}
pub fn catalog(
    repo: &ContextRepo,
    shelf: &str,
    cursor: Option<&str>,
    limit: Option<usize>,
) -> Result<Page, DomainError> {
    let after = match cursor {
        Some(c) => unhex(c).ok_or_else(|| context("invalid cursor"))?,
        None => Vec::new(),
    };
    let mut entries = Vec::new();
    for rel in records(repo, shelf)? {
        let m = meta(repo, &rel)?;
        entries.push(CatalogEntry {
            id: m.id,
            title: m.title,
            summary: m.summary,
            status: m.status,
            r#ref: rel,
        });
    }
    entries.sort_by(|a, b| a.id.as_bytes().cmp(b.id.as_bytes()));
    if let Some([a, b]) = entries.windows(2).find(|w| w[0].id == w[1].id) {
        return Err(DomainError::Context(format!(
            "{} and {}: duplicate id",
            a.r#ref, b.r#ref
        )));
    }
    entries.retain(|e| e.id.as_bytes() > after.as_slice());
    let n = limit.unwrap_or(PAGE_MAX).clamp(1, PAGE_MAX);
    let next = (entries.len() > n).then(|| hex(entries[n - 1].id.as_bytes()));
    entries.truncate(n);
    Ok(Page { entries, next })
}
pub fn render_index(shelf: &str, page: &Page) -> String {
    let mut text = format!("# {shelf} catalog\n\n");
    for e in &page.entries {
        text.push_str(&format!(
            "- {} — {} ({}): {} → {}\n",
            one_line(&e.id, usize::MAX),
            one_line(&e.title, TEXT_MAX),
            one_line(&e.status, usize::MAX),
            one_line(&e.summary, TEXT_MAX),
            one_line(&e.r#ref, usize::MAX),
        ));
    }
    text.push('\n');
    match &page.next {
        Some(c) => text.push_str(&format!("Next page: {shelf}/INDEX.md?cursor={c}\n")),
        None => text.push_str("End of catalog.\n"),
    }
    text
}
pub fn read(repo: &ContextRepo, rel: &str) -> Result<ReadResult, DomainError> {
    let (path, query) = match rel.split_once('?') {
        Some((path, query)) => (path, Some(query)),
        None => (rel, None),
    };
    let Some(shelf) = path
        .strip_suffix("/INDEX.md")
        .filter(|s| SHELVES.contains(s))
    else {
        return read_record(repo, rel);
    };
    let cursor = match query {
        None => None,
        Some(q) => Some(
            q.strip_prefix("cursor=")
                .ok_or_else(|| context("invalid cursor"))?,
        ),
    };
    let content = render_index(shelf, &catalog(repo, shelf, cursor, None)?);
    Ok(ReadResult {
        version: domain::sha256(content.as_bytes()),
        content,
    })
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OnExhaustion {
    RequireHuman,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Roles {
    pub planner: String,
    pub executor: String,
    pub verifier: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LoopPolicy {
    pub max_iterations: u32,
    pub max_duration_seconds: u64,
    pub max_agent_invocations: u32,
    pub no_progress_limit: u32,
    pub on_exhaustion: OnExhaustion,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoopConfig {
    pub roles: Roles,
    pub budgets: LoopPolicy,
}

#[derive(Deserialize)]
struct LoopFile {
    #[serde(default)]
    roles: Option<Roles>,
    #[serde(default, rename = "loop")]
    loop_policy: Option<LoopPolicy>,
}

impl Roles {
    pub fn adapter(&self, role: crate::agents::Role) -> &str {
        match role {
            crate::agents::Role::Planner => &self.planner,
            crate::agents::Role::Executor => &self.executor,
            crate::agents::Role::Verifier => &self.verifier,
        }
    }
}

/// The workflow's `roles` and `loop`, both required; ranges checked. Parsed from snapshot bytes.
pub fn loop_config_in(
    snapshot: &[(String, Vec<u8>)],
    workflow: &str,
) -> Result<LoopConfig, DomainError> {
    let rel = workflow_rel(workflow)?;
    let yaml = metadata_yaml(&rel, snapshot_file(snapshot, &rel)?)?.ok_or(DomainError::Internal)?;
    let file: LoopFile = parse(&rel, &yaml)?;
    let invalid = |message: &str| DomainError::Context(format!("{rel}: {message}"));
    let (Some(roles), Some(budgets)) = (file.roles, file.loop_policy) else {
        return Err(invalid("no loop policy"));
    };
    if ![&roles.planner, &roles.executor, &roles.verifier]
        .iter()
        .all(|id| crate::commands::valid_id(id))
    {
        return Err(invalid("invalid role adapter"));
    }
    let in_range = (1..=50).contains(&budgets.max_iterations)
        && (1..=14_400).contains(&budgets.max_duration_seconds)
        && (1..=150).contains(&budgets.max_agent_invocations)
        && (1..=50).contains(&budgets.no_progress_limit);
    if !in_range {
        return Err(invalid("loop limit out of range"));
    }
    Ok(LoopConfig { roles, budgets })
}

fn workflow_rel(workflow: &str) -> Result<String, DomainError> {
    if workflow.is_empty()
        || !workflow
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return Err(context("invalid workflow name"));
    }
    Ok(format!("workflows/{workflow}/workflow.yaml"))
}

#[derive(Deserialize)]
struct WorkflowFile {
    stages: Vec<StageDef>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StageDef {
    id: String,
    contract: String,
    #[serde(default)]
    next: Vec<String>,
    #[serde(default)]
    rework: Vec<String>,
    #[serde(default)]
    gates: Vec<Gate>,
    #[serde(default)]
    approval: bool,
}
/// A file of a bundle snapshot by its bundle-relative path.
pub(crate) fn snapshot_file<'a>(
    snapshot: &'a [(String, Vec<u8>)],
    rel: &str,
) -> Result<&'a [u8], DomainError> {
    snapshot
        .iter()
        .find(|(path, _)| path == rel)
        .map(|(_, bytes)| bytes.as_slice())
        .ok_or_else(|| context("not found"))
}

pub fn stages(repo: &ContextRepo, workflow: &str) -> Result<Vec<Stage>, DomainError> {
    stages_in(&bundle_snapshot(repo)?, workflow)
}

/// The workflow's stages parsed from `snapshot` bytes, so they match what was hashed.
/// A contract must be a file of the snapshot.
pub fn stages_in(
    snapshot: &[(String, Vec<u8>)],
    workflow: &str,
) -> Result<Vec<Stage>, DomainError> {
    let rel = workflow_rel(workflow)?;
    let yaml = metadata_yaml(&rel, snapshot_file(snapshot, &rel)?)?.ok_or(DomainError::Internal)?;
    let wf: WorkflowFile = parse(&rel, &yaml)?;
    if wf.stages.is_empty() {
        return Err(DomainError::Context(format!("{rel}: no stages")));
    }
    let mut out: Vec<Stage> = Vec::new();
    for def in wf.stages {
        if out.iter().any(|s| s.id == def.id) {
            return Err(DomainError::Context(format!(
                "{rel}: duplicate stage {}",
                def.id
            )));
        }
        if snapshot_file(snapshot, &def.contract).is_err() {
            return Err(DomainError::Context(format!(
                "{rel}: stage {} contract {} not found",
                def.id, def.contract
            )));
        }
        out.push(Stage {
            id: def.id,
            contract: def.contract,
            next: def.next,
            rework: def.rework,
            gates: def.gates,
            approval: def.approval,
        });
    }
    for s in &out {
        if s.next
            .iter()
            .chain(&s.rework)
            .any(|t| !out.iter().any(|o| &o.id == t))
        {
            return Err(DomainError::Context(format!(
                "{rel}: stage {} targets an unknown stage",
                s.id
            )));
        }
    }
    Ok(out)
}
#[derive(Deserialize, Default)]
struct Edges {
    #[serde(default)]
    requires: Vec<String>,
    #[serde(default)]
    links: Vec<String>,
}
/// An edge as written: `(from, field, to, required)`.
type Edge = (String, &'static str, String, bool);
fn declared(from: &str, requires: Vec<String>, links: Vec<String>) -> impl Iterator<Item = Edge> {
    let requires = requires.into_iter().map(|to| ("requires", to, true));
    let links = links.into_iter().map(|to| ("links", to, false));
    requires
        .chain(links)
        .map(move |(field, to, required)| (from.to_owned(), field, to, required))
}
pub fn validate(repo: &ContextRepo) -> Result<(), Vec<Diagnostic>> {
    let invalid = |path: &str, message: String| Diagnostic::Invalid {
        path: path.to_owned(),
        message,
    };
    let mut diags = Vec::new();
    // node → normalized required targets
    let mut nodes: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut edges: Vec<Edge> = Vec::new();
    let mut contracts = Vec::new();
    for shelf in SHELVES {
        // An absent or unreadable shelf is left to `records`.
        for entry in domain::list(repo, shelf).unwrap_or_default() {
            if entry.name.eq_ignore_ascii_case("INDEX.md") {
                diags.push(Diagnostic::ShadowedIndex {
                    path: format!("{shelf}/{}", entry.name),
                });
            }
        }
        let rels = records(repo, shelf).unwrap_or_else(|e| {
            diags.push(invalid(shelf, e.to_string()));
            Vec::new()
        });
        let mut ids = BTreeSet::new();
        for rel in rels {
            match meta(repo, &rel) {
                Ok(m) => {
                    if !ids.insert(m.id) {
                        diags.push(invalid(&rel, "duplicate id".into()));
                    }
                    nodes.entry(rel.clone()).or_default();
                    edges.extend(declared(&rel, m.requires, m.links));
                }
                Err(e) => diags.push(invalid(&rel, e.to_string())),
            }
            if shelf != "workflows" {
                continue;
            }
            let wf = read_bytes(repo, &rel)
                .and_then(|bytes| metadata_yaml(&rel, &bytes)?.ok_or(DomainError::Internal))
                .and_then(|yaml| parse::<WorkflowFile>(&rel, &yaml));
            let wf = match wf {
                Ok(wf) => wf,
                Err(e) => {
                    diags.push(invalid(&rel, e.to_string()));
                    continue;
                }
            };
            let stage_ids: BTreeSet<&str> = wf.stages.iter().map(|s| s.id.as_str()).collect();
            for stage in &wf.stages {
                edges.push((rel.clone(), "contract", stage.contract.clone(), true));
                contracts.push(stage.contract.clone());
                for to in stage
                    .next
                    .iter()
                    .filter(|to| !stage_ids.contains(to.as_str()))
                {
                    diags.push(Diagnostic::Unresolved {
                        from: rel.clone(),
                        field: "next".into(),
                        to: to.clone(),
                    });
                }
            }
        }
    }
    // Repo-relative real path of a file, so a symlinked spelling keys like its target.
    let real = |rel: &str| {
        let root = repo.resolve_safe(Path::new("")).ok()?;
        let abs = repo.resolve_safe(Path::new(rel)).ok()?;
        let key = abs.strip_prefix(root).ok()?.to_string_lossy().into_owned();
        abs.is_file().then_some(key)
    };
    // Contracts come after every record, so one that is also a record is not read twice.
    for contract in contracts {
        let Some(key) = real(&contract) else {
            continue;
        };
        if nodes.contains_key(&key) {
            continue;
        }
        let found = read_bytes(repo, &key)
            .and_then(|bytes| metadata_yaml(&key, &bytes))
            .and_then(|yaml| yaml.map_or_else(|| Ok(Edges::default()), |yaml| parse(&key, &yaml)));
        match found {
            Ok(found) => edges.extend(declared(&key, found.requires, found.links)),
            Err(e) => diags.push(invalid(&key, e.to_string())),
        }
        nodes.insert(key, Vec::new());
    }
    // Case-folded real path → nodes. A case-insensitive disk must not hide a cycle;
    // on a case-sensitive one, names differing only in case may over-report.
    let fold = |rel: &str| real(rel).map(|key| key.to_ascii_lowercase());
    let mut aliases: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for node in nodes.keys() {
        if let Some(key) = fold(node) {
            aliases.entry(key).or_default().push(node.clone());
        }
    }
    for (from, field, to, required) in edges {
        let Some(key) = fold(&to) else {
            diags.push(Diagnostic::Unresolved {
                from,
                field: field.into(),
                to,
            });
            continue;
        };
        for target in aliases.get(&key).filter(|_| required).into_iter().flatten() {
            if *target == from {
                diags.push(Diagnostic::SelfLoop { path: from.clone() });
            } else {
                nodes.entry(from.clone()).or_default().push(target.clone());
            }
        }
    }
    diags.extend(cycles(&nodes));
    diags.sort();
    diags.dedup();
    if diags.is_empty() { Ok(()) } else { Err(diags) }
}
/// Iterative depth-first walk. A node is absent (white), `true` (gray, on the path) or `false` (black).
fn cycles(nodes: &BTreeMap<String, Vec<String>>) -> Vec<Diagnostic> {
    let mut found = Vec::new();
    let mut gray: BTreeMap<String, bool> = BTreeMap::new();
    for start in nodes.keys() {
        if gray.contains_key(start) {
            continue;
        }
        gray.insert(start.clone(), true);
        let mut stack: Vec<(String, usize)> = vec![(start.clone(), 0)];
        let mut path: Vec<String> = vec![start.clone()];
        while let Some((node, next)) = stack.last_mut() {
            let Some(key) = nodes
                .get(node.as_str())
                .and_then(|targets| targets.get(*next))
            else {
                gray.insert(node.clone(), false);
                stack.pop();
                path.pop();
                continue;
            };
            *next += 1;
            if !nodes.contains_key(key) {
                continue;
            }
            match gray.get(key) {
                None => {
                    gray.insert(key.clone(), true);
                    stack.push((key.clone(), 0));
                    path.push(key.clone());
                }
                Some(true) => {
                    if let Some(at) = path.iter().position(|p| p == key) {
                        found.push(Diagnostic::Cycle {
                            paths: path[at..].to_vec(),
                        });
                    }
                }
                Some(false) => {}
            }
        }
    }
    found
}
const STABLE: [&str; 10] = [
    "AGENTS.md",
    "project.md",
    "schema.json",
    "policy",
    "workflows",
    "workflow",
    "commands",
    "hooks",
    "skills",
    "context",
];
pub fn bundle_snapshot(repo: &ContextRepo) -> Result<Vec<(String, Vec<u8>)>, DomainError> {
    let root = repo.resolve_safe(Path::new(""))?;
    let mut pending: Vec<String> = STABLE.iter().map(|s| (*s).to_owned()).collect();
    let mut out = Vec::new();
    while let Some(rel) = pending.pop() {
        let abs = root.join(&rel);
        let kind = match std::fs::symlink_metadata(&abs) {
            Ok(m) => m.file_type(),
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            Err(_) => return Err(DomainError::Internal),
        };
        if kind.is_symlink() {
            return Err(DomainError::Context(format!("{rel}: symlink in bundle")));
        }
        if kind.is_file() {
            let bytes = read_bytes(repo, &rel)?;
            out.push((rel, bytes));
            continue;
        }
        if !kind.is_dir() {
            return Err(DomainError::Context(format!(
                "{rel}: not a file or directory"
            )));
        }
        for entry in std::fs::read_dir(&abs).map_err(|_| DomainError::Internal)? {
            let name = entry.map_err(|_| DomainError::Internal)?.file_name();
            let name = name
                .to_str()
                .ok_or_else(|| context("non-UTF-8 path in bundle"))?;
            if name.eq_ignore_ascii_case(".git") {
                return Err(DomainError::Context(format!(
                    "{rel}/{name}: .git in bundle"
                )));
            }
            pending.push(format!("{rel}/{name}"));
        }
    }
    out.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
    Ok(out)
}
pub fn bundle_digest(snapshot: &[(String, Vec<u8>)]) -> String {
    let mut refs: Vec<&(String, Vec<u8>)> = snapshot.iter().collect();
    refs.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
    let mut buf = Vec::new();
    for (path, bytes) in refs {
        buf.extend_from_slice(path.as_bytes());
        buf.push(0);
        buf.extend_from_slice(domain::sha256(bytes).as_bytes());
        buf.push(b'\n');
    }
    domain::sha256(&buf)
}
pub fn approx_tokens(bytes: &[u8]) -> usize {
    bytes.len().div_ceil(4)
}

/// Read-only: tickets/<ticket>.md → active_run → runs/<id>/run.md. Never writes.
#[derive(Debug, PartialEq)]
pub struct Run {
    pub id: String,
    pub ticket: String,
    pub workflow: String,
    pub current_stage: String,
    pub contract: String,
    pub bundle_digest: String,
}
#[derive(Deserialize)]
struct TicketRun {
    id: String,
    #[serde(default)]
    active_run: Option<String>,
}
#[derive(Deserialize)]
struct RunMeta {
    id: String,
    project_id: String,
    ticket: String,
    workflow: String,
    current_stage: String,
    bundle_digest: String,
}
fn name_ok(s: &str, max: usize, extra: &[u8]) -> bool {
    !s.is_empty()
        && s.len() <= max
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || extra.contains(&b))
}

pub(crate) fn front_meta<T: DeserializeOwned>(
    repo: &ContextRepo,
    rel: &str,
) -> Result<T, DomainError> {
    meta_of(rel, &read_bytes(repo, rel)?)
}

/// The front matter of `bytes`, parsed; `rel` names the file in errors.
pub(crate) fn meta_of<T: DeserializeOwned>(rel: &str, bytes: &[u8]) -> Result<T, DomainError> {
    let yaml = metadata_yaml(rel, bytes)?
        .ok_or_else(|| DomainError::Context(format!("{rel}: missing frontmatter")))?;
    parse(rel, &yaml)
}

pub fn active_run(repo: &ContextRepo, project_id: &str, ticket: &str) -> Result<Run, DomainError> {
    if !name_ok(ticket, 128, b"._-") || ticket.starts_with('.') {
        return Err(context("invalid ticket id"));
    }
    let rel = format!("tickets/{ticket}.md");
    let t: TicketRun = front_meta(repo, &rel)?;
    if t.id != ticket {
        return Err(DomainError::Context(format!(
            "{rel}: id does not match file name"
        )));
    }
    let run = t
        .active_run
        .ok_or_else(|| DomainError::Context(format!("{rel}: no active run")))?;
    let run_ok = run.len() <= 64
        && !run.is_empty()
        && run
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    if !run_ok {
        return Err(DomainError::Context(format!("{rel}: invalid active_run")));
    }
    let run_rel = format!("runs/{run}/run.md");
    let fail = |message: &str| DomainError::Context(format!("{run_rel}: {message}"));
    let m: RunMeta = front_meta(repo, &run_rel).map_err(|e| match e {
        DomainError::Context(m) if m == "not found" => fail("not found"),
        other => other,
    })?;
    if m.id != run {
        return Err(fail("id does not match"));
    }
    if m.project_id != project_id {
        return Err(fail("belongs to another project"));
    }
    if m.ticket != ticket {
        return Err(fail("belongs to another ticket"));
    }
    let digest_ok = m.bundle_digest.len() == 64
        && m.bundle_digest
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    if !digest_ok {
        return Err(fail("invalid bundle_digest"));
    }
    let stage = stages(repo, &m.workflow)?
        .into_iter()
        .find(|s| s.id == m.current_stage)
        .ok_or_else(|| fail(&format!("unknown stage {}", m.current_stage)))?;
    Ok(Run {
        id: m.id,
        ticket: m.ticket,
        workflow: m.workflow,
        current_stage: m.current_stage,
        contract: stage.contract,
        bundle_digest: m.bundle_digest,
    })
}

#[cfg(test)]
pub(crate) mod tests;
