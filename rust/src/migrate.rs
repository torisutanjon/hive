//! `hive migrate` (HIVE-033): context schema 1 → 2 as one commit on a review branch.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs::{self, OpenOptions, Permissions};
use std::io::{ErrorKind, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::collab;
use crate::commands;
use crate::context::{self, Diagnostic, RECORD_LIMIT};
use crate::domain::{self, Author, DomainError};
use crate::journal::private_dir;
use crate::machine::RunStatus;
use crate::onboard::SEED;
use crate::storage::{ContextRepo, Git, StorageError};
use crate::workflow::FRONT;

pub enum Mode {
    DryRun,
    Status,
    Apply(String),
    Rollback(String),
}

pub struct Site<'a> {
    pub git: OsString, // "git"; tests inject a wrapper
    pub ctx: &'a Path,
    pub state_dir: &'a Path,
    pub project_id: &'a str,
    pub branch: &'a str, // manifest context.branch
    pub author: &'a Author,
}

pub(crate) const UNSUPPORTED: &str = "schema.json: unsupported context schema";
const RECORD_SHELVES: [&str; 3] = ["tickets", "decisions", "specs"];
const KNOWN_DIRS: [&str; 14] = [
    "tickets",
    "decisions",
    "specs",
    "sessions",
    "claims",
    "workflow",
    "runs",
    "ops",
    "policy",
    "workflows",
    "commands",
    "skills",
    "context",
    "hooks",
];
const KNOWN_FILES: [&str; 3] = ["project.md", "schema.json", "AGENTS.md"];
pub(crate) const STAGE_PREFIX: &str = "hive-migrate-";

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Tracked {
    pub path: String,
    pub mode: String,
    pub bytes: Vec<u8>,
}

/// disposition ∈ "kept" | "removed" | "unresolved"
#[derive(Serialize, Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Disposition {
    pub path: String,
    pub disposition: &'static str,
    pub reason: String,
}

#[derive(Default, Debug)]
pub(crate) struct Outcome {
    pub writes: BTreeMap<String, Vec<u8>>,
    pub removes: BTreeSet<String>,
    pub records: Vec<Disposition>,
    pub conflicts: Vec<String>,
    pub counts: BTreeMap<String, usize>, // all three shelves present, 0 if empty
}

#[derive(Serialize, Default, Debug)]
pub struct Plan {
    pub source_version: u32,
    pub target_version: u32,
    pub source_commit: String,
    pub source_digest: String,
    pub target_digest: String,
    pub plan_id: String,
    pub behind_origin: bool,
    pub changed: Vec<String>,
    pub counts: BTreeMap<String, usize>,
    pub conflicts: Vec<String>,
    pub records: Vec<Disposition>,
    pub open_runs: Vec<String>,
    pub required_actions: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backup: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<&'static str>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Marker {
    schema_version: u32,
}

#[derive(Deserialize, Default)]
struct Front {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    summary: Option<String>,
    #[serde(default)]
    status: Option<String>,
}

/// JSON report for the CLI.
pub fn run(site: &Site, mode: Mode) -> Result<serde_json::Value, DomainError> {
    let report = match mode {
        Mode::DryRun => serde_json::to_value(dry_run(site)?),
        Mode::Status => serde_json::to_value(status(site)?),
        Mode::Apply(approved) => serde_json::to_value(apply(site, &approved)?),
        Mode::Rollback(approved) => serde_json::to_value(rollback(site, &approved)?),
    };
    report.map_err(|_| DomainError::Internal)
}

fn git(site: &Site, root: &Path) -> Git {
    Git {
        program: site.git.clone(),
        root: root.into(),
    }
}

/// 1 = no schema.json at `rev`; 2 = exactly {"schema_version":2}; anything else is UNSUPPORTED.
pub(crate) fn source_version(git: &Git, rev: &str) -> Result<u32, DomainError> {
    let unsupported = || domain::context(UNSUPPORTED);
    let entry = git.output(&["ls-tree", rev, "--", "schema.json"])?;
    if entry.is_empty() {
        return Ok(1);
    }
    let sha = entry
        .strip_prefix("100644 blob ")
        .and_then(|rest| rest.split_once('\t'))
        .ok_or_else(unsupported)?
        .0;
    let bytes = git.output_bytes(&["cat-file", "blob", sha])?;
    // serde also reads a struct from a positional array.
    if bytes.iter().find(|b| !b.is_ascii_whitespace()) != Some(&b'{') {
        return Err(unsupported());
    }
    match serde_json::from_slice::<Marker>(&bytes) {
        Ok(Marker { schema_version: 2 }) => Ok(2),
        _ => Err(unsupported()),
    }
}

/// Every tracked file at `rev`. Submodule entries carry their object id as bytes.
pub(crate) fn tree_files(git: &Git, rev: &str) -> Result<Vec<Tracked>, DomainError> {
    let listing = git.output_bytes(&["ls-tree", "-r", "-z", "--full-tree", rev])?;
    let mut files = Vec::new();
    for entry in listing.split(|b| *b == 0).filter(|e| !e.is_empty()) {
        let entry = std::str::from_utf8(entry)
            .map_err(|_| domain::context("non-UTF-8 path in context repo"))?;
        let (meta, path) = entry.split_once('\t').ok_or(DomainError::Internal)?;
        let mut meta = meta.split(' ');
        let (Some(mode), Some(kind), Some(sha)) = (meta.next(), meta.next(), meta.next()) else {
            return Err(DomainError::Internal);
        };
        // ponytail: one cat-file per file; switch to `cat-file --batch` if contexts grow past ~10k files
        let bytes = match kind {
            "blob" => git.output_bytes(&["cat-file", "blob", sha])?,
            _ => sha.as_bytes().to_vec(),
        };
        files.push(Tracked {
            path: path.into(),
            mode: mode.into(),
            bytes,
        });
    }
    Ok(files)
}

/// `context::bundle_digest` over (path, bytes) of `files`.
pub(crate) fn digest(files: &[Tracked]) -> String {
    let snapshot: Vec<(String, Vec<u8>)> = files
        .iter()
        .map(|t| (t.path.clone(), t.bytes.clone()))
        .collect();
    context::bundle_digest(&snapshot)
}

/// First 16 hex chars of sha256("hive-migrate-v1\0" src "\0" source_digest "\0" target_digest).
pub(crate) fn plan_id(source: &str, source_digest: &str, target_digest: &str) -> String {
    let input = format!("hive-migrate-v1\0{source}\0{source_digest}\0{target_digest}");
    let mut id = domain::sha256(input.as_bytes());
    id.truncate(16);
    id
}

/// Removed from the target: Some("log or cache") | Some("credential: still in history, rotate").
fn excluded(path: &str) -> Option<&'static str> {
    let path = path.to_ascii_lowercase();
    let name = path.rsplit('/').next().unwrap_or_default();
    let cached = path
        .split('/')
        .any(|s| [".obsidian", ".cache", "node_modules", ".trash"].contains(&s));
    if cached || name.ends_with(".log") || name == ".ds_store" {
        return Some("log or cache");
    }
    let aws = path == ".aws/credentials" || path.ends_with("/.aws/credentials");
    let secret = [".env", "id_rsa", "id_ed25519", "id_ecdsa"]
        .iter()
        .any(|p| name.starts_with(p))
        || name.ends_with(".pem")
        || name.ends_with(".key")
        || name.ends_with(".p12")
        || name.ends_with(".pfx")
        || aws
        || [
            ".npmrc",
            ".netrc",
            ".git-credentials",
            ".pgpass",
            "credentials.json",
        ]
        .contains(&name);
    secret.then_some("credential: still in history, rotate")
}

/// Some(shelf) for a top-level `<shelf>/<name>.md` in RECORD_SHELVES, excluding README.md and INDEX.md
/// (ASCII case-insensitive), with the same `.ends_with(".md")` test as `context::records`.
fn record_shelf(path: &str) -> Option<&'static str> {
    let (dir, name) = path.split_once('/')?;
    let record = !name.contains('/')
        && name.ends_with(".md")
        && !name.eq_ignore_ascii_case("README.md")
        && !name.eq_ignore_ascii_case("INDEX.md");
    RECORD_SHELVES.into_iter().find(|s| record && *s == dir)
}

/// Front matter added to a record: Ok(None) = already v2.
fn convert_record(shelf: &str, t: &Tracked) -> Result<Option<Vec<u8>>, String> {
    if t.bytes.len() as u64 > RECORD_LIMIT {
        return Err(format!("record exceeds {RECORD_LIMIT} bytes"));
    }
    let text = std::str::from_utf8(&t.bytes).map_err(|_| "not UTF-8")?;
    if text.contains('\r') {
        return Err("CRLF line endings".into());
    }
    let name = t.path.rsplit('/').next().unwrap_or_default();
    let stem = name.strip_suffix(".md").unwrap_or(name);
    let caps = Regex::new(FRONT)
        .map_err(|_| "internal error")?
        .captures(text);
    let had_front = caps.is_some();
    let (front, body) = match caps {
        Some(caps) => (
            context::meta_of::<Front>(&t.path, &t.bytes).map_err(|e| e.to_string())?,
            caps.get(2).map_or("", |m| m.as_str()),
        ),
        None if shelf == "tickets" => return Err("missing frontmatter".into()),
        None => (Front::default(), text),
    };
    let filled = |v: &Option<String>| v.as_deref().is_some_and(|v| !v.trim().is_empty());
    let title = front
        .title
        .clone()
        .filter(|v| !v.trim().is_empty())
        .or_else(|| {
            body.lines()
                .find_map(|l| l.strip_prefix("# "))
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(String::from)
        })
        .unwrap_or_else(|| stem.into());
    let status = if shelf == "tickets" { "todo" } else { "active" };
    let mut sets = Vec::new();
    for (key, current, value) in [
        ("id", &front.id, stem),
        ("title", &front.title, title.as_str()),
        ("summary", &front.summary, title.as_str()),
        ("status", &front.status, status),
    ] {
        if !filled(current) {
            sets.push((
                key,
                serde_json::to_string(value).map_err(|e| e.to_string())?,
            ));
        }
    }
    if sets.is_empty() {
        return Ok(None);
    }
    if had_front {
        return collab::set_front(&t.path, text, &sets)
            .map(Some)
            .map_err(|e| e.to_string());
    }
    let lines: Vec<String> = sets.iter().map(|(k, v)| format!("{k}: {v}")).collect();
    Ok(Some(
        format!("---\n{}\n---\n{text}", lines.join("\n")).into_bytes(),
    ))
}

/// Pure. `version` 1 also adds `onboard::SEED` (schema.json included).
pub(crate) fn transform(files: &[Tracked], version: u32) -> Outcome {
    let mut out = Outcome {
        counts: RECORD_SHELVES.iter().map(|s| ((*s).into(), 0)).collect(),
        ..Outcome::default()
    };
    let note = |path: &str, disposition, reason: String| Disposition {
        path: path.into(),
        disposition,
        reason,
    };
    for t in files {
        let shelf = record_shelf(&t.path);
        let excluded = excluded(&t.path);
        // A record is kept for its content, never removed for its name.
        if let (Some(reason), None) = (excluded, shelf) {
            out.removes.insert(t.path.clone());
            out.records.push(note(&t.path, "removed", reason.into()));
            continue;
        }
        if let Some(shelf) = shelf {
            *out.counts.entry(shelf.into()).or_default() += 1;
            let converted = match t.mode.as_str() {
                "120000" => Err("symlink".into()),
                // Looks like a credential file: a person decides.
                _ if excluded.is_some() && t.path.contains("/.") => {
                    Err("credential-like dotfile name: rename or remove it".into())
                }
                _ => convert_record(shelf, t),
            };
            match converted {
                Ok(Some(bytes)) => {
                    out.writes.insert(t.path.clone(), bytes);
                }
                Ok(None) => {}
                Err(reason) => out.records.push(note(&t.path, "unresolved", reason)),
            }
            continue;
        }
        let indexed = match t.path.split_once('/') {
            None => KNOWN_FILES.contains(&t.path.as_str()),
            Some((dir, rest)) if RECORD_SHELVES.contains(&dir) => {
                rest.eq_ignore_ascii_case("README.md")
            }
            Some((dir, _)) => KNOWN_DIRS.contains(&dir),
        };
        if !indexed {
            out.records
                .push(note(&t.path, "kept", "not indexed".into()));
        }
    }
    let under = |path: &str, dir: &str| {
        path.strip_prefix(dir)
            .is_some_and(|rest| rest.starts_with('/'))
    };
    for (path, bytes) in SEED.iter().filter(|_| version == 1) {
        let taken = files
            .iter()
            .any(|t| t.path == *path || under(&t.path, path) || under(path, &t.path));
        if taken {
            out.conflicts.push((*path).into());
            continue;
        }
        out.writes.insert((*path).into(), bytes.to_vec());
    }
    out.records.sort();
    out.records.dedup();
    out
}

/// `files` with `out` applied (removes dropped, writes added or replaced), sorted by path.
pub(crate) fn target_files(files: &[Tracked], out: &Outcome) -> Vec<Tracked> {
    let mut target: BTreeMap<&str, Tracked> = files
        .iter()
        .filter(|t| !out.removes.contains(&t.path))
        .map(|t| (t.path.as_str(), t.clone()))
        .collect();
    for (path, bytes) in &out.writes {
        let mode = target
            .get(path.as_str())
            .map_or_else(|| "100644".into(), |t| t.mode.clone());
        target.insert(
            path,
            Tracked {
                path: path.clone(),
                mode,
                bytes: bytes.clone(),
            },
        );
    }
    target.into_values().collect()
}

pub(crate) struct Stage {
    #[allow(dead_code)] // `unstage_all` finds worktrees by name
    pub root: PathBuf,
    pub repo: ContextRepo,
    pub git: Git,
}

/// Paths of the worktrees where `stage` puts them: directly in temp_dir, base name starting
/// STAGE_PREFIX. Errors read as none.
fn stages(main: &Git) -> Vec<String> {
    let temp = std::env::temp_dir();
    // git reports real paths.
    let temp = temp.canonicalize().unwrap_or(temp);
    main.output(&["worktree", "list", "--porcelain"])
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.strip_prefix("worktree "))
        .filter(|path| {
            let path = Path::new(path);
            path.parent() == Some(temp.as_path())
                && path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with(STAGE_PREFIX))
        })
        .map(String::from)
        .collect()
}

/// Removes every stage worktree, then prunes. Errors ignored.
pub(crate) fn unstage_all(main: &Git) {
    for path in stages(main) {
        let _ = main.call(&["worktree", "remove", "--force", &path]);
    }
    let _ = main.call(&["worktree", "prune"]);
}

/// Detached worktree at `source` in temp_dir, with `out` applied and `git add -A` done.
fn stage(site: &Site, main: &Git, source: &str, out: &Outcome) -> Result<Stage, DomainError> {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| DomainError::Internal)?
        .as_nanos();
    let root = std::env::temp_dir().join(format!("{STAGE_PREFIX}{}-{nanos}", std::process::id()));
    let dir = root.to_str().ok_or(DomainError::Internal)?;
    main.output(&["worktree", "add", "-q", "--detach", dir, source])?;
    let git_in_stage = git(site, &root);
    let repo = ContextRepo::new(git(site, &root))?;
    for path in &out.removes {
        git_in_stage.output(&["rm", "-q", "--", path])?;
    }
    for (path, bytes) in &out.writes {
        let (abs, _) = repo.resolve_for_write(Path::new(path))?;
        let parent = abs.parent().ok_or(DomainError::Internal)?;
        std::fs::create_dir_all(parent).map_err(|_| DomainError::Internal)?;
        std::fs::write(&abs, bytes).map_err(|_| DomainError::Internal)?;
    }
    git_in_stage.output(&["add", "-A"])?;
    // The context's .gitignore must not drop a written file from the commit.
    if !out.writes.is_empty() {
        let mut args = vec!["add", "-f", "--"];
        args.extend(out.writes.keys().map(String::as_str));
        git_in_stage.output(&args)?;
    }
    Ok(Stage {
        root,
        repo,
        git: git_in_stage,
    })
}

/// `context::validate`, minus runnable command definitions: `commands::Def` denies unknown
/// fields, so a legal one can never carry the record keys (title, summary, status).
fn diagnostics(repo: &ContextRepo) -> Vec<Diagnostic> {
    let Err(mut found) = context::validate(repo) else {
        return Vec::new();
    };
    // An unreadable bundle loads no command, so every diagnostic stays.
    let snapshot = context::bundle_snapshot(repo).unwrap_or_default();
    found.retain(|d| {
        let Diagnostic::Invalid { path, .. } = d else {
            return true;
        };
        !path
            .strip_prefix("commands/")
            .and_then(|name| name.strip_suffix(".yaml"))
            .is_some_and(|id| commands::load_in(&snapshot, id).is_ok())
    });
    found
}

/// `diagnostics` on the stage → unresolved dispositions keyed by each diagnostic's path.
fn validate_stage(stage: &Stage) -> Vec<Disposition> {
    let note = |path, reason| Disposition {
        path,
        disposition: "unresolved",
        reason,
    };
    let mut found = Vec::new();
    for diagnostic in diagnostics(&stage.repo) {
        match diagnostic {
            Diagnostic::Unresolved { from, field, to } => {
                found.push(note(from, format!("unresolved {field}: {to}")));
            }
            Diagnostic::SelfLoop { path } => found.push(note(path, "requires itself".into())),
            Diagnostic::Cycle { paths } => found.extend(
                paths
                    .into_iter()
                    .map(|path| note(path, "dependency cycle".into())),
            ),
            Diagnostic::ShadowedIndex { path } => {
                found.push(note(path, "shadows the generated catalog".into()));
            }
            Diagnostic::Invalid { path, message } => found.push(note(path, message)),
        }
    }
    found
}

/// Shared by dry-run and apply: plan fields for `source`, plus the outcome. No staging.
fn plan(files: &[Tracked], source: &str, version: u32, out: &Outcome) -> Plan {
    let source_digest = digest(files);
    let target_digest = digest(&target_files(files, out));
    let changed: BTreeSet<&String> = out.writes.keys().chain(&out.removes).collect();
    Plan {
        source_version: version,
        target_version: 2,
        source_commit: source.into(),
        plan_id: plan_id(source, &source_digest, &target_digest),
        source_digest,
        target_digest,
        changed: changed.into_iter().cloned().collect(),
        counts: out.counts.clone(),
        conflicts: out.conflicts.clone(),
        records: out.records.clone(),
        ..Plan::default()
    }
}

fn origin_url(main: &Git) -> bool {
    main.call(&["config", "--get", "remote.origin.url"])
        .is_ok_and(|o| o.status.success())
}

fn origin_tip(main: &Git, branch: &str) -> Result<Option<String>, DomainError> {
    let name = format!("refs/heads/{branch}");
    let refs = main
        .output(&["ls-remote", "origin", &name])
        .map_err(|_| StorageError::Unreachable)?;
    Ok(refs
        .lines()
        .filter_map(|l| l.split_once('\t'))
        .find(|(_, found)| *found == name)
        .map(|(sha, _)| sha.into()))
}

#[derive(Deserialize)]
struct RunFront {
    #[serde(default)]
    status: String,
}

#[derive(Deserialize)]
struct TicketFront {
    #[serde(default)]
    active_run: Option<String>,
}

/// Run ids that are not complete or abandoned: in `files` and in the local run journal.
pub(crate) fn open_runs(site: &Site, files: &[Tracked]) -> Result<Vec<String>, DomainError> {
    let mut ids = Vec::new();
    for t in files {
        match (
            t.path.split('/').collect::<Vec<_>>().as_slice(),
            record_shelf(&t.path),
        ) {
            (["runs", id, "run.md"], _) => match context::meta_of::<RunFront>(&t.path, &t.bytes) {
                Ok(run) if matches!(run.status.as_str(), "active" | "blocked") => {
                    ids.push(id.to_string())
                }
                Ok(_) => {}
                Err(_) => ids.push(format!("{id} (unreadable run.md)")),
            },
            (_, Some("tickets")) => ids.extend(
                context::meta_of::<TicketFront>(&t.path, &t.bytes)
                    .ok()
                    .and_then(|f| f.active_run)
                    .filter(|run| !run.is_empty()),
            ),
            _ => {}
        }
    }
    let file = site.state_dir.join(site.project_id).join("journal.jsonl");
    if file.exists() {
        let journal = crate::journal::Journal::open(site.state_dir, site.project_id, &[site.ctx])
            .map_err(|_| DomainError::Internal)?;
        let state = journal.read().map_err(|_| DomainError::Internal)?;
        ids.extend(
            state
                .runs
                .values()
                .filter(|r| matches!(r.status, RunStatus::Active | RunStatus::Blocked))
                .map(|r| r.id.clone()),
        );
    }
    ids.sort();
    ids.dedup();
    Ok(ids)
}

fn dry_run(site: &Site) -> Result<Plan, DomainError> {
    let main = git(site, site.ctx);
    let repo = ContextRepo::new(git(site, site.ctx))?;
    let _lock = repo.lock()?;
    repo.check_clean()?;
    let source = repo.head()?;
    let version = source_version(&main, "HEAD")?;
    let behind_origin =
        origin_url(&main) && origin_tip(&main, site.branch)?.as_deref() != Some(&source);
    let files = tree_files(&main, "HEAD")?;
    let out = transform(&files, version);
    let mut p = plan(&files, &source, version, &out);
    p.behind_origin = behind_origin;
    p.open_runs = open_runs(site, &files)?;
    unstage_all(&main);
    let found = stage(site, &main, &source, &out).map(|st| validate_stage(&st));
    unstage_all(&main);
    p.records.extend(found?);
    p.records.sort();
    p.records.dedup();

    let mut actions = Vec::new();
    if !p.conflicts.is_empty() || p.records.iter().any(|r| r.disposition == "unresolved") {
        actions.push("resolve the unresolved records".into());
    }
    actions.extend(
        p.records
            .iter()
            .filter(|r| r.disposition == "removed" && r.reason.starts_with("credential"))
            .map(|r| format!("rotate {}: it stays in history", r.path)),
    );
    actions.extend(
        p.open_runs
            .iter()
            .map(|id| format!("complete or abandon run {id}")),
    );
    if behind_origin {
        actions.push("pull or push first".into());
    }
    actions.push("after merge: run hive setup on every machine to approve the new bundle".into());
    p.required_actions = actions;
    Ok(p)
}

#[derive(Serialize, Deserialize, Debug, PartialEq)]
pub(crate) struct Journal {
    pub v: u32,
    pub plan_id: String,
    pub source: String,
    pub source_digest: String,
    pub target_digest: String,
    pub branch: String,
    pub commit: Option<String>,
    pub state: String,
}

const JOURNAL: &str = "journal.json";

fn branch_name(source: &str) -> String {
    // `status` takes `source` from the journal file, so never slice past its end.
    format!("hive/migrate-{}", source.get(..12).unwrap_or(source))
}

/// `<state_dir>/migrate/<project_id>`, 0700, canonical (git runs in another directory).
fn migrate_dir(site: &Site) -> Result<PathBuf, DomainError> {
    let failed = |_| domain::context("cannot prepare the private migrate state directory");
    let base = site.state_dir.join("migrate");
    private_dir(site.state_dir, &base).map_err(failed)?;
    let dir = base.join(site.project_id);
    private_dir(&base, &dir).map_err(failed)?;
    dir.canonicalize().map_err(|_| DomainError::Internal)
}

pub(crate) fn read_journal(dir: &Path) -> Result<Option<Journal>, DomainError> {
    let bytes = match fs::read(dir.join(JOURNAL)) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(DomainError::Internal),
    };
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|_| domain::context("migrate journal is corrupt"))
}

fn write_journal(dir: &Path, journal: &Journal) -> Result<(), DomainError> {
    let bytes = serde_json::to_vec(journal).map_err(|_| DomainError::Internal)?;
    let tmp = dir.join("journal.json.tmp");
    let write = || -> std::io::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        fs::rename(&tmp, dir.join(JOURNAL))
    };
    write().map_err(|_| DomainError::Internal)
}

pub(crate) fn trailer(git: &Git, commit: &str, key: &str) -> Result<Option<String>, DomainError> {
    let format = format!("--format=%(trailers:key={key},valueonly)");
    let value = git.output(&["log", "-1", &format, commit])?;
    let value = value.trim();
    Ok((!value.is_empty()).then(|| value.into()))
}

/// Sha of `name` on origin (fetched, so it can be read) or, without origin, of refs/heads/<name>.
fn branch_sha(main: &Git, name: &str) -> Result<Option<String>, DomainError> {
    let full = format!("refs/heads/{name}");
    if origin_url(main) {
        let sha = origin_tip(main, name)?;
        if sha.is_some() {
            main.output(&["fetch", "-q", "origin", &full])
                .map_err(|_| StorageError::Unreachable)?;
        }
        return Ok(sha);
    }
    let found = main.call(&["rev-parse", "--verify", "--quiet", &full])?;
    Ok(found
        .status
        .success()
        .then(|| String::from_utf8_lossy(&found.stdout).trim().into()))
}

/// Bundles `branch` once, then checks it holds `source`. An existing file is never replaced.
fn backup(main: &Git, dir: &Path, source: &str, branch: &str) -> Result<(), DomainError> {
    let failed = || domain::context("backup failed verification; nothing published");
    let path = dir.join(format!("{source}.bundle"));
    let file = path.to_str().ok_or_else(failed)?;
    let head = format!("refs/heads/{branch}");
    if let Err(e) = fs::symlink_metadata(&path) {
        if e.kind() != ErrorKind::NotFound {
            return Err(failed());
        }
        main.output(&["bundle", "create", "-q", file, &head])
            .map_err(|_| failed())?;
        fs::set_permissions(&path, Permissions::from_mode(0o600)).map_err(|_| failed())?;
    }
    main.output(&["bundle", "verify", "-q", file])
        .map_err(|_| failed())?;
    let heads = main
        .output(&["bundle", "list-heads", file])
        .map_err(|_| failed())?;
    let wanted = format!("{source} {head}");
    heads
        .lines()
        .any(|l| l == wanted)
        .then_some(())
        .ok_or_else(failed)
}

/// The context branch's ref name, refusing when HEAD is elsewhere.
fn on_branch(main: &Git, branch: &str) -> Result<String, DomainError> {
    let head = format!("refs/heads/{branch}");
    if main.output(&["symbolic-ref", "-q", "HEAD"]).ok().as_ref() != Some(&head) {
        return Err(StorageError::WrongBranch.into());
    }
    Ok(head)
}

fn apply(site: &Site, approved: &str) -> Result<Plan, DomainError> {
    let main = git(site, site.ctx);
    let repo = ContextRepo::new(git(site, site.ctx))?;
    let _lock = repo.lock()?;
    repo.check_clean()?;
    // Under the lock, so any stage left is from an interrupted run.
    unstage_all(&main);
    let head = on_branch(&main, site.branch)?;
    let source = repo.head()?;
    // Before any fetch or state write.
    let version = source_version(&main, "HEAD")?;
    if origin_url(&main) {
        main.output(&["fetch", "-q", "origin", &head])
            .map_err(|_| StorageError::Unreachable)?;
        let tracking = format!("refs/remotes/origin/{}", site.branch);
        if main.output(&["rev-parse", "--verify", &tracking]).ok() != Some(source.clone()) {
            return Err(domain::context(
                "context repo differs from origin; pull or push first",
            ));
        }
    }
    let files = tree_files(&main, "HEAD")?;
    let runs = open_runs(site, &files)?;
    if !runs.is_empty() {
        return Err(domain::context(&format!(
            "open runs block migration: {}; complete or abandon them first",
            runs.join(", ")
        )));
    }
    let out = transform(&files, version);
    let mut p = plan(&files, &source, version, &out);
    if p.plan_id != approved {
        return Err(domain::context(
            "plan changed since approval; run hive migrate --dry-run again",
        ));
    }
    let dir = migrate_dir(site)?;
    let name = branch_name(&source);
    let mut journal = Journal {
        v: 1,
        plan_id: p.plan_id.clone(),
        source: source.clone(),
        source_digest: p.source_digest.clone(),
        target_digest: p.target_digest.clone(),
        branch: name.clone(),
        commit: None,
        state: "staged".into(),
    };

    let published = match branch_sha(&main, &name)? {
        Some(c) if trailer(&main, &c, "Hive-Migrate-Source")?.as_ref() == Some(&source) => Some(c),
        _ => None,
    };
    let commit = match published {
        Some(commit) => commit,
        None if out.writes.is_empty() && out.removes.is_empty() => {
            // Nothing to write is not "complete" while a record is unresolved.
            let checked =
                stage(site, &main, &source, &out).and_then(|st| ensure_resolved(&st, &out));
            unstage_all(&main);
            checked?;
            if let Some(mut done) = read_journal(&dir)? {
                done.state = "complete".into();
                write_journal(&dir, &done)?;
            }
            p.state = Some("complete");
            return Ok(p);
        }
        None => {
            let made = publish(site, &main, &out, &dir, &journal);
            unstage_all(&main);
            made?
        }
    };
    journal.commit = Some(commit.clone());
    journal.state = "published".into();
    write_journal(&dir, &journal)?;

    let branch = site.branch;
    p.required_actions = vec![
        format!("open a PR from {name} into {branch} and merge it without squash"),
        format!(
            "before merging: every v1 client on the HIVE-034 release and {branch} protected \
             (see docs/migrate-runbook.md); otherwise cutover is blocked"
        ),
        "after merge: run hive setup on every machine to approve the new bundle".into(),
    ];
    p.branch = Some(name);
    p.commit = Some(commit);
    p.backup = Some(format!("migrate/{}/{source}.bundle", site.project_id));
    p.state = Some("published");
    Ok(p)
}

/// Refuses, naming every unresolved or conflicting path.
fn ensure_resolved(st: &Stage, out: &Outcome) -> Result<(), DomainError> {
    let blocked: BTreeSet<String> = out
        .records
        .iter()
        .cloned()
        .chain(validate_stage(st))
        .filter(|r| r.disposition == "unresolved")
        .map(|r| r.path)
        .chain(out.conflicts.iter().cloned())
        .collect();
    if blocked.is_empty() {
        return Ok(());
    }
    let paths = blocked.into_iter().collect::<Vec<_>>().join(", ");
    Err(domain::context(&format!(
        "unresolved records block migration: {paths}"
    )))
}

/// Stages, validates, backs up, commits and pushes the review branch. Returns the commit.
/// The caller removes the stage, whatever happens.
fn publish(
    site: &Site,
    main: &Git,
    out: &Outcome,
    dir: &Path,
    journal: &Journal,
) -> Result<String, DomainError> {
    let source = journal.source.as_str();
    let st = stage(site, main, source, out)?;
    ensure_resolved(&st, out)?;
    backup(main, dir, source, site.branch)?;
    write_journal(dir, journal)?;

    let author = domain::author_line(site.author)?;
    let trailers = format!(
        "Hive-Migrate-Source: {source}\nHive-Migrate-Source-Digest: {}\nHive-Migrate-Target-Digest: {}",
        journal.source_digest, journal.target_digest
    );
    st.git.output(&[
        "commit",
        "-q",
        "--author",
        &author,
        "-m",
        "hive migrate: context schema 1 to 2",
        "-m",
        &trailers,
    ])?;
    let commit = st.git.output(&["rev-parse", "--verify", "HEAD"])?;
    // Hooks or content filters must not change what was approved.
    if digest(&tree_files(&st.git, &commit)?) != journal.target_digest {
        return Err(domain::context(
            "migration commit does not match the approved plan; nothing published",
        ));
    }
    if !origin_url(main) {
        main.output(&["branch", &journal.branch, &commit])?;
        return Ok(commit);
    }
    if origin_tip(main, site.branch)?.as_deref() != Some(source) {
        return Err(domain::context(
            "origin moved since approval; nothing published",
        ));
    }
    let refspec = format!("{commit}:refs/heads/{}", journal.branch);
    main.output(&["push", "-q", "origin", &refspec])
        .map_err(|_| domain::context("origin refused the review branch; nothing published"))?;
    Ok(commit)
}

#[derive(Serialize, Debug)]
pub struct Rollback {
    pub migration: String,
    pub source: String,
    pub commit: String,
    pub branch: String,
}

/// Publishes a commit restoring the pre-migration tree, only when nothing changed since.
fn rollback(site: &Site, approved: &str) -> Result<Rollback, DomainError> {
    let main = git(site, site.ctx);
    let repo = ContextRepo::new(git(site, site.ctx))?;
    let _lock = repo.lock()?;
    repo.check_clean()?;
    let head = on_branch(&main, site.branch)?;
    let shared = origin_url(&main);
    let tip = if shared {
        main.output(&["fetch", "-q", "origin", &head])
            .map_err(|_| StorageError::Unreachable)?;
        let tracking = format!("refs/remotes/origin/{}", site.branch);
        main.output(&["rev-parse", "--verify", &tracking])?
    } else {
        repo.head()?
    };

    let missing = || domain::context("no migration commit on the context branch");
    let migration = main.output(&[
        "log",
        "-n1",
        "--format=%H",
        "--grep=^Hive-Migrate-Source:",
        &tip,
    ])?;
    if migration.is_empty() {
        return Err(missing());
    }
    let read = |key| trailer(&main, &migration, key)?.ok_or_else(missing);
    let source = read("Hive-Migrate-Source")?;
    let source_digest = read("Hive-Migrate-Source-Digest")?;
    let target_digest = read("Hive-Migrate-Target-Digest")?;
    let parent = format!("{migration}^");
    if main
        .output(&["rev-parse", "--verify", &parent])
        .ok()
        .as_ref()
        != Some(&source)
    {
        return Err(missing());
    }
    if plan_id(&source, &source_digest, &target_digest) != approved {
        return Err(domain::context(
            "plan id does not match the migration commit",
        ));
    }
    let tree = |rev: &str| main.output(&["rev-parse", "--verify", &format!("{rev}^{{tree}}")]);
    if tree(&tip)? != tree(&migration)? {
        return Err(domain::context(
            "context changed after the migration; restoring the snapshot would lose those writes; \
             use forward repair (docs/migrate-runbook.md)",
        ));
    }

    domain::author_line(site.author)?;
    let name = format!("user.name={}", site.author.name);
    let email = format!("user.email={}", site.author.email);
    let short = source.get(..12).unwrap_or(&source);
    let subject = format!("hive migrate: roll back to {short}");
    let trailers = format!("Hive-Migrate-Rollback: {source}");
    let commit = main.output(&[
        "-c",
        &name,
        "-c",
        &email,
        "commit-tree",
        &format!("{source}^{{tree}}"),
        "-p",
        &tip,
        "-m",
        &subject,
        "-m",
        &trailers,
    ])?;
    let branch = format!("hive/rollback-{short}");
    if shared {
        let refspec = format!("{commit}:refs/heads/{branch}");
        main.output(&["push", "-q", "origin", &refspec])
            .map_err(|_| domain::context("origin refused the review branch; nothing published"))?;
    } else {
        main.output(&["branch", &branch, &commit])?;
    }
    Ok(Rollback {
        migration,
        source,
        commit,
        branch,
    })
}

const P_STAGE: &str = "a staging worktree was left behind; run hive migrate --apply again";
const P_UNRECORDED: &str =
    "published branch found but not recorded; run hive migrate --apply again";
const P_UNPUBLISHED: &str =
    "migration was staged but not published; run hive migrate --dry-run, then --apply";
const P_MIXED: &str =
    "some records are still schema 1; run hive migrate --dry-run, then --apply (forward repair)";
const P_UNRESOLVED: &str =
    "unresolved records block migration; run hive migrate --dry-run to list them";
const P_RUNS: &str = "open runs block migration; complete or abandon them first";

#[derive(Serialize, Debug)]
pub struct Status {
    pub context_version: u32,
    pub mixed: bool,
    pub journal: Option<Journal>,
    pub state: &'static str,
    pub branch: String,
    pub branch_local: Option<String>,
    pub branch_origin: Option<String>,
    pub leftover_stage: bool,
    pub open_runs: Vec<String>,
    pub pending: Vec<String>,
}

/// Read-only: no lock, no fetch, no stage, never creates the migrate dir.
fn status(site: &Site) -> Result<Status, DomainError> {
    let main = git(site, site.ctx);
    let repo = ContextRepo::new(git(site, site.ctx))?;
    let head = repo.head()?;
    let version = source_version(&main, "HEAD")?;
    let files = tree_files(&main, "HEAD")?;
    let out = transform(&files, version);
    let mixed = version == 2 && !(out.writes.is_empty() && out.removes.is_empty());
    // A mixed tip fails validation until apply repairs it, so validate only a whole one.
    // ponytail: validates the working tree, not HEAD; status must not stage.
    let unresolved = version == 2
        && (out.records.iter().any(|r| r.disposition == "unresolved")
            || (!mixed && !diagnostics(&repo).is_empty()));

    let journal = read_journal(&site.state_dir.join("migrate").join(site.project_id))?;
    let branch = branch_name(journal.as_ref().map_or(&head, |j| &j.source));
    let full = format!("refs/heads/{branch}");
    let found = main.call(&["rev-parse", "--verify", "--quiet", &full])?;
    let branch_local: Option<String> = found
        .status
        .success()
        .then(|| String::from_utf8_lossy(&found.stdout).trim().into());
    let branch_origin = match origin_url(&main) {
        true => origin_tip(&main, &branch)?,
        false => None,
    };
    let leftover_stage = !stages(&main).is_empty();
    let open_runs = open_runs(site, &files)?;

    let merged = |j: &Journal| {
        j.commit.as_deref().is_some_and(|c| {
            main.call(&["merge-base", "--is-ancestor", c, "HEAD"])
                .is_ok_and(|o| o.status.success())
        })
    };
    let complete = version == 2 && !mixed && !unresolved && journal.as_ref().is_none_or(merged);
    let state = match journal.as_ref().map(|j| j.state.as_str()) {
        _ if complete => "complete",
        Some("staged") => "staged",
        Some("published") => "published",
        _ => "none",
    };
    let published = branch_local.is_some() || branch_origin.is_some();
    let pending = [
        (leftover_stage, P_STAGE),
        (state == "staged" && published, P_UNRECORDED),
        (state == "staged" && !published, P_UNPUBLISHED),
        (mixed, P_MIXED),
        (unresolved, P_UNRESOLVED),
        (!open_runs.is_empty(), P_RUNS),
    ]
    .into_iter()
    .filter(|(applies, _)| *applies)
    .map(|(_, text)| text.into())
    .collect();

    Ok(Status {
        context_version: version,
        mixed,
        journal,
        state,
        branch,
        branch_local,
        branch_origin,
        leftover_stage,
        open_runs,
        pending,
    })
}

#[cfg(test)]
mod tests;
