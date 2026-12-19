//! owned by HIVE-038

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::config;
use crate::security::{self, TrustContext, TrustError, TrustReceipt};
use crate::storage::{self, ContextRepo, StorageError};
use crate::workflow::{self, Workflows};

#[derive(Debug, Serialize)]
pub struct Author {
    pub name: String,
    pub email: String,
}

pub struct ReadRequest {
    pub path: String,
}

#[derive(Debug, Serialize)]
pub struct ReadResult {
    pub content: String,
    pub version: String,
}

pub struct WriteRequest {
    pub path: String,
    pub content: String,
    pub message: String,
    pub base: Option<String>,
    pub author: Author,
}

pub struct DeleteRequest {
    pub path: String,
    pub message: String,
    pub author: Author,
}

pub struct RevertRequest {
    pub commit: String,
    pub author: Author,
}

#[derive(Debug, Serialize)]
pub struct RevertResult {
    pub reverted: String,
    pub commit: Option<String>,
}

pub struct TicketRequest {
    pub key: String,
    pub title: String,
    pub author: Author,
}

#[derive(Debug, Serialize)]
pub struct TicketResult {
    pub key: String,
    pub path: String,
    pub version: String,
    pub commit: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct WriteResult {
    pub path: String,
    pub version: Option<String>,
    pub commit: Option<String>,
}

/// Messages are safe to show clients: never include absolute paths or stderr.
#[derive(Debug, thiserror::Error)]
pub enum DomainError {
    #[error("{0}")]
    Context(String),
    #[error(transparent)]
    Trust(#[from] TrustError),
    #[error(transparent)]
    Run(#[from] crate::machine::RunError),
    #[error("internal error")]
    Internal,
}

impl From<StorageError> for DomainError {
    fn from(error: StorageError) -> Self {
        match error {
            StorageError::Spawn(_) | StorageError::Io(_) | StorageError::Git => Self::Internal,
            error => Self::Context(error.to_string()),
        }
    }
}

/// The app repo whose `.hive/project.yaml` gates every mutation. Built once per process.
pub struct Project {
    app_root: PathBuf,
}

impl Project {
    pub fn locate(dir: &Path) -> Result<Self, DomainError> {
        let app_root = storage::app_toplevel(dir)?.ok_or_else(|| {
            context("not inside a git repository; cannot tell whether this project is gated")
        })?;
        Ok(Self { app_root })
    }
}

/// The manifest's project id; `None` = no manifest (schema 1). Read on every call.
fn manifest_id(project: &Project) -> Result<Option<String>, DomainError> {
    let dir = project.app_root.join(".hive");
    let path = dir.join("project.yaml");
    // A symlinked `.hive` is never "absent": `load` refuses it.
    if !dir.is_symlink()
        && path
            .symlink_metadata()
            .is_err_and(|e| e.kind() == ErrorKind::NotFound)
    {
        return Ok(None);
    }
    let manifest = config::load(&path)
        .map_err(|e| DomainError::Context(e.strip_root(&project.app_root).to_string()))?;
    Ok(Some(manifest.project_id))
}

/// The manifest's project id; None = schema 1. Same read as the write gate.
pub fn project_id(project: &Project) -> Result<Option<String>, DomainError> {
    manifest_id(project)
}

const SCHEMA2_NO_MANIFEST: &str =
    "context repo uses Hive schema 2; add .hive/project.yaml to this project";

/// The context carries the schema-2 marker (`schema.json`, any content; migrate parses it).
pub(crate) fn marked(repo: &ContextRepo) -> Result<bool, DomainError> {
    let root = repo.resolve_safe(Path::new(""))?;
    match root.join("schema.json").symlink_metadata() {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(_) => Err(DomainError::Internal),
    }
}

pub(crate) fn authorize(
    repo: &ContextRepo,
    project: &Project,
    receipt: Option<&TrustReceipt>,
) -> Result<(), DomainError> {
    let Some(id) = manifest_id(project)? else {
        if marked(repo)? {
            return Err(context(SCHEMA2_NO_MANIFEST));
        }
        return Ok(());
    };
    let receipt = receipt.ok_or(TrustError::Missing)?;
    let digest = crate::context::bundle_digest(&crate::context::bundle_snapshot(repo)?);
    security::check(
        Some(receipt),
        &TrustContext {
            project_id: id,
            bundle_hash: digest,
        },
    )?;
    Ok(())
}

/// `repo.sync`, authorizing again on the pulled bundle before each run of `op`. The callers'
/// first `authorize` refuses before any git; this one decides what gets written.
fn synced<T>(
    repo: &ContextRepo,
    project: &Project,
    receipt: Option<&TrustReceipt>,
    mut op: impl FnMut() -> Result<(T, Option<String>), DomainError>,
) -> Result<T, DomainError> {
    repo.sync(|| {
        authorize(repo, project, receipt)?;
        op()
    })
}

/// The receipt `hive setup` wrote for this project; None for schema 1 or no file.
pub fn receipt(project: &Project, state_dir: &Path) -> Result<Option<TrustReceipt>, DomainError> {
    let Some(id) = manifest_id(project)? else {
        return Ok(None);
    };
    Ok(security::load_receipt(state_dir, &id)?.map(|r| r.trust()))
}

pub(crate) fn context(message: &str) -> DomainError {
    DomainError::Context(message.into())
}

/// JS `String#trim`.
pub(crate) fn js_trim(s: &str) -> &str {
    s.trim_matches(|c: char| (c.is_whitespace() && c != '\u{85}') || c == '\u{feff}')
}

/// JS string order: by UTF-16 code unit.
pub(crate) fn js_order(a: &str, b: &str) -> Ordering {
    a.encode_utf16().cmp(b.encode_utf16())
}

pub(crate) fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The file's version, or `None` if it does not exist.
fn current_version(path: &Path) -> Result<Option<String>, DomainError> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(sha256(&bytes))),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) if e.kind() == ErrorKind::IsADirectory => Err(context("not a file")),
        Err(_) => Err(DomainError::Internal),
    }
}

fn utf8(path: &Path) -> Result<String, DomainError> {
    path.to_str()
        .map(Into::into)
        .ok_or_else(|| context("path is not valid UTF-8"))
}

/// Refuses what git would reject after the file is changed, or read as another identity.
/// Returns the `--author` value.
fn check_commit(message: &str, author: &Author) -> Result<String, DomainError> {
    if message.trim().is_empty() {
        return Err(context("message must not be empty"));
    }
    if message.contains('\0') {
        return Err(context("message must not contain a NUL byte"));
    }
    author_line(author)
}

/// The `--author` value, refused if git would read it as another identity.
pub(crate) fn author_line(author: &Author) -> Result<String, DomainError> {
    if [&author.name, &author.email]
        .iter()
        .any(|s| s.trim().is_empty() || s.contains(['<', '>', '\n', '\r', '\0']))
    {
        return Err(context(
            "author name and email must be non-empty, without <, > or line breaks",
        ));
    }
    Ok(format!("{} <{}>", author.name, author.email))
}

/// No git, no lock, no manifest.
pub fn read(repo: &ContextRepo, req: ReadRequest) -> Result<ReadResult, DomainError> {
    let abs = repo.resolve_safe(Path::new(&req.path))?;
    // A file that vanished since it was resolved reads as `None`.
    let bytes = match fs::read(abs) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == ErrorKind::IsADirectory => return Err(context("not a file")),
        Err(e) if e.kind() == ErrorKind::NotFound => return Err(context("not found")),
        Err(_) => return Err(DomainError::Internal),
    };
    Ok(ReadResult {
        version: sha256(&bytes),
        content: String::from_utf8_lossy(&bytes).into_owned(),
    })
}

#[derive(Debug, Serialize)]
pub struct Entry {
    pub name: String,
    #[serde(rename = "type")]
    pub kind: EntryKind,
}

#[derive(Debug, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum EntryKind {
    File,
    Dir,
}

/// One folder, without `.git` and anything that is neither a file nor a folder.
pub fn list(repo: &ContextRepo, dir: &str) -> Result<Vec<Entry>, DomainError> {
    let abs = repo.resolve_safe(Path::new(dir))?;
    let items = fs::read_dir(abs).map_err(|e| match e.kind() {
        ErrorKind::NotADirectory => context("not a directory"),
        _ => DomainError::Internal,
    })?;
    let mut entries = Vec::new();
    for item in items {
        let item = item.map_err(|_| DomainError::Internal)?;
        let name = item.file_name().to_string_lossy().into_owned();
        if name.eq_ignore_ascii_case(".git") {
            continue;
        }
        let file_type = item.file_type().map_err(|_| DomainError::Internal)?;
        let kind = match (file_type.is_dir(), file_type.is_file()) {
            (true, _) => EntryKind::Dir,
            (_, true) => EntryKind::File,
            _ => continue,
        };
        entries.push(Entry { name, kind });
    }
    entries.sort_by(|a, b| js_order(&a.name, &b.name));
    Ok(entries)
}

/// Whether the context repo has an origin.
pub fn shared(repo: &ContextRepo) -> Result<bool, DomainError> {
    Ok(repo.shared()?)
}

pub const SEARCH_LIMIT: usize = 50;

#[derive(Debug, Serialize)]
pub struct Match {
    pub path: String,
    pub line: usize,
    pub text: String,
}

/// Case-insensitive plain-text search over the markdown files.
pub fn search(repo: &ContextRepo, query: &str) -> Result<Vec<Match>, DomainError> {
    if js_trim(query).is_empty() {
        return Err(context("query must not be empty"));
    }
    let mut paths = md_paths(&repo.resolve_safe(Path::new(""))?)?;
    paths.sort_by(|a, b| js_order(a, b));
    let query = query.to_lowercase();
    let mut matches = Vec::new();
    for path in paths {
        let abs = match repo
            .resolve_safe(Path::new(&path))
            .map_err(DomainError::from)
        {
            Ok(abs) => abs,
            Err(DomainError::Context(_)) => continue, // e.g. a link out of the repo
            Err(error) => return Err(error),
        };
        let bytes = match fs::read(abs) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == ErrorKind::IsADirectory => continue,
            Err(_) => return Err(DomainError::Internal),
        };
        for (i, line) in String::from_utf8_lossy(&bytes).split('\n').enumerate() {
            if !line.to_lowercase().contains(&query) {
                continue;
            }
            matches.push(Match {
                path: path.clone(),
                line: i + 1,
                text: js_trim(line).into(),
            });
            if matches.len() == SEARCH_LIMIT {
                return Ok(matches);
            }
        }
    }
    Ok(matches)
}

/// '/'-joined relative paths of every entry whose name ends ".md". Descends only into real
/// folders, never `.git` (any case); skips non-UTF-8 names.
fn md_paths(root: &Path) -> Result<Vec<String>, DomainError> {
    let mut paths = Vec::new();
    let mut dirs = vec![String::new()];
    while let Some(dir) = dirs.pop() {
        for item in fs::read_dir(root.join(&dir)).map_err(|_| DomainError::Internal)? {
            let item = item.map_err(|_| DomainError::Internal)?;
            let Ok(name) = item.file_name().into_string() else {
                continue;
            };
            if name.eq_ignore_ascii_case(".git") {
                continue;
            }
            let path = if dir.is_empty() {
                name
            } else {
                format!("{dir}/{name}")
            };
            if item
                .file_type()
                .map_err(|_| DomainError::Internal)?
                .is_dir()
            {
                dirs.push(path.clone());
            }
            if path.ends_with(".md") {
                paths.push(path);
            }
        }
    }
    Ok(paths)
}

#[derive(Debug, Serialize)]
pub struct HistoryEntry {
    pub commit: String,
    pub author: Author,
    pub date: String,
    pub message: String,
}

/// Newest first; of the whole repo if there is no `path`, which may be a deleted one.
pub fn history(
    repo: &ContextRepo,
    path: Option<&str>,
    limit: Option<u32>,
) -> Result<Vec<HistoryEntry>, DomainError> {
    let rel = match path.filter(|p| !p.is_empty()) {
        Some(path) => repo.check_path(Path::new(path))?,
        None => String::new(),
    };
    let log = repo.log(limit.unwrap_or(50).clamp(1, 200), &rel)?;
    let entries = log
        .split('\x1e')
        .map(js_trim)
        .filter(|record| !record.is_empty())
        .map(|record| {
            let mut fields = record.split('\x1f');
            let mut field = || fields.next().unwrap_or_default().to_owned();
            HistoryEntry {
                commit: field(),
                author: Author {
                    name: field(),
                    email: field(),
                },
                date: field(),
                message: field(),
            }
        })
        .collect();
    Ok(entries)
}

const RUN_ONLY: &str =
    "runs/, ops/ and a ticket's active_run change only through `hive run` commands";

fn first_segment(rel: &Path) -> &str {
    rel.iter()
        .next()
        .and_then(|s| s.to_str())
        .unwrap_or_default()
}

/// NTFS ignores case, so `RUNS/` is `runs/`.
fn run_record(rel: &Path) -> bool {
    let first = first_segment(rel);
    first.eq_ignore_ascii_case("runs") || first.eq_ignore_ascii_case("ops")
}

/// The run a ticket names; `None` if absent, empty or unreadable.
fn active_run_of(rel: &str, bytes: Option<&[u8]>) -> Option<String> {
    #[derive(Deserialize)]
    struct Held {
        active_run: Option<String>,
    }
    crate::context::meta_of::<Held>(rel, bytes?)
        .ok()?
        .active_run
        .filter(|run| !run.is_empty())
}

/// Schema 2: what only the typed run ops may change. `rel` is the real path.
fn guard(
    schema2: bool,
    rel: &Path,
    before: Option<&[u8]>,
    after: Option<&[u8]>,
) -> Result<(), DomainError> {
    if !schema2 {
        return Ok(());
    }
    if run_record(rel) {
        return Err(context(RUN_ONLY));
    }
    let path = utf8(rel)?;
    let ticket = first_segment(rel).eq_ignore_ascii_case("tickets")
        && rel
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("md"));
    if ticket && active_run_of(&path, before) != active_run_of(&path, after) {
        return Err(context(RUN_ONLY));
    }
    Ok(())
}

pub fn write(
    repo: &ContextRepo,
    project: &Project,
    receipt: Option<&TrustReceipt>,
    req: WriteRequest,
) -> Result<WriteResult, DomainError> {
    authorize(repo, project, receipt)?;
    let author = check_commit(&req.message, &req.author)?;
    let schema2 = manifest_id(project)?.is_some();
    synced(repo, project, receipt, || {
        let (abs, rel) = repo.resolve_for_write(Path::new(&req.path))?;
        let before = fs::read(abs).ok();
        guard(
            schema2,
            &rel,
            before.as_deref(),
            Some(req.content.as_bytes()),
        )?;
        write_locked(
            repo,
            &req.path,
            &req.content,
            req.base.as_deref(),
            &req.message,
            &author,
        )
    })
}

/// The body of write's sync closure, shared with new_ticket.
fn write_locked(
    repo: &ContextRepo,
    path: &str,
    content: &str,
    base: Option<&str>,
    message: &str,
    author: &str,
) -> Result<(WriteResult, Option<String>), DomainError> {
    let (abs, rel) = repo.resolve_for_write(Path::new(path))?;
    let path = utf8(&rel)?;
    match (base, current_version(&abs)?) {
        (None, Some(_)) => {
            return Err(context(
                "file exists; pass base (its current version) to overwrite",
            ));
        }
        (Some(_), None) => return Err(context("not found")),
        (Some(base), Some(current)) if base != current => {
            return Err(DomainError::Context(format!(
                "file changed since base; current version {current}"
            )));
        }
        _ => {}
    }
    let commit = repo.restoring(&abs, &rel, || {
        if let Some(parent) = abs.parent() {
            fs::create_dir_all(parent).map_err(|_| DomainError::Internal)?;
        }
        fs::write(&abs, content).map_err(|_| DomainError::Internal)?;
        repo.add(&rel)?;
        Ok::<_, DomainError>(repo.commit(message, author)?)
    })?;
    let result = WriteResult {
        path,
        version: Some(sha256(content.as_bytes())),
        commit: commit.clone(),
    };
    Ok((result, commit))
}

pub fn delete(
    repo: &ContextRepo,
    project: &Project,
    receipt: Option<&TrustReceipt>,
    req: DeleteRequest,
) -> Result<WriteResult, DomainError> {
    authorize(repo, project, receipt)?;
    let author = check_commit(&req.message, &req.author)?;
    let schema2 = manifest_id(project)?.is_some();
    synced(repo, project, receipt, || {
        let (abs, rel) = repo.resolve_for_write(Path::new(&req.path))?;
        let path = utf8(&rel)?;
        if current_version(&abs)?.is_none() {
            return Err(context("not found"));
        }
        guard(schema2, &rel, fs::read(&abs).ok().as_deref(), None)?;
        let commit = repo.restoring(&abs, &rel, || {
            repo.remove(&rel)?;
            Ok::<_, DomainError>(repo.commit(&req.message, &author)?)
        })?;
        let result = WriteResult {
            path,
            version: None,
            commit: commit.clone(),
        };
        Ok((result, commit))
    })
}

/// Adds a commit that undoes `req.commit`; `commit` is `None` if there was nothing to undo.
pub fn revert(
    repo: &ContextRepo,
    project: &Project,
    receipt: Option<&TrustReceipt>,
    req: RevertRequest,
) -> Result<RevertResult, DomainError> {
    authorize(repo, project, receipt)?;
    let hex = |b: u8| matches!(b, b'0'..=b'9' | b'a'..=b'f');
    if !(7..=40).contains(&req.commit.len()) || !req.commit.bytes().all(hex) {
        return Err(context("commit must be a hex commit id"));
    }
    let author = author_line(&req.author)?;
    let schema2 = manifest_id(project)?.is_some();
    synced(repo, project, receipt, || {
        let Some(sha) = repo.commit_id(&req.commit)? else {
            return Err(context("unknown commit"));
        };
        if schema2
            && repo
                .changed_paths(&sha)?
                .iter()
                .any(|p| run_record(Path::new(p)))
        {
            return Err(context(RUN_ONLY));
        }
        let subject = repo.subject(&sha)?;
        if !repo.revert_staged(&sha)? {
            return Err(DomainError::Context(format!(
                "revert of {} conflicts with later changes; edit the file instead",
                &sha[..7]
            )));
        }
        let message = format!(
            "Revert \"{}\"\n\nThis reverts commit {sha}.",
            js_trim(&subject)
        );
        // From here on the tree holds the staged revert: no `?` may skip the undo.
        let made = match repo.commit(&message, &author) {
            Ok(made) => made,
            Err(error) => {
                repo.undo_revert()?;
                return Err(error.into());
            }
        };
        if made.is_none() {
            repo.quit_revert();
        }
        let result = RevertResult {
            reverted: sha,
            commit: made.clone(),
        };
        Ok((result, made))
    })
}

/// Creates `tickets/KEY-NNN.md`, numbered above every ticket there has ever been.
pub fn new_ticket(
    repo: &ContextRepo,
    project: &Project,
    receipt: Option<&TrustReceipt>,
    req: TicketRequest,
) -> Result<TicketResult, DomainError> {
    authorize(repo, project, receipt)?;
    let key = req.key.as_str();
    if !key.starts_with(|c: char| c.is_ascii_uppercase())
        || !key
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
    {
        return Err(context("ticket key must be uppercase letters/digits"));
    }
    let title = js_trim(&req.title);
    if title.is_empty() || req.title.contains(['\r', '\n']) || title.encode_utf16().count() > 200 {
        return Err(context(
            "title must be one non-empty line of at most 200 characters",
        ));
    }
    let author = author_line(&req.author)?;
    let quoted = serde_json::to_string(title).map_err(|_| DomainError::Internal)?;
    synced(repo, project, receipt, || {
        let next = repo
            .ticket_names()?
            .iter()
            .filter_map(|name| ticket_number(name, key))
            .max()
            .unwrap_or(0)
            .saturating_add(1);
        let k = format!("{key}-{next:03}");
        let path = format!("tickets/{k}.md");
        let content = if marked(repo)? {
            let qid = serde_json::to_string(&k).map_err(|_| DomainError::Internal)?;
            format!(
                "---\nid: {qid}\ntitle: {quoted}\nsummary: {quoted}\nstatus: todo\nassignee: \"\"\nlinks: []\n---\n\n# {k}: {title}\n"
            )
        } else {
            format!(
                "---\ntitle: {quoted}\nstatus: todo\nassignee: \"\"\nlinks: []\n---\n\n# {k}: {title}\n"
            )
        };
        let message = format!("{k}: new ticket");
        let (written, made) = write_locked(repo, &path, &content, None, &message, &author)?;
        let result = TicketResult {
            key: k,
            path: written.path,
            version: sha256(content.as_bytes()),
            commit: written.commit,
        };
        Ok((result, made))
    })
}

/// The number in `{key}-NNN.md` (three digits or more).
fn ticket_number(name: &str, key: &str) -> Option<u64> {
    let digits = name
        .strip_prefix(key)?
        .strip_prefix('-')?
        .strip_suffix(".md")?;
    if digits.len() < 3 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

/// Every `workflow/*.md`, parsed or with the reason it is invalid.
pub fn load_workflows(repo: &ContextRepo) -> Result<Workflows, DomainError> {
    let mut loaded = Workflows::default();
    let entries = match list(repo, "workflow") {
        Err(DomainError::Context(message)) if message == "not found" => return Ok(loaded),
        entries => entries?,
    };
    for entry in entries {
        let Some(name) = entry.name.strip_suffix(".md") else {
            continue;
        };
        if entry.kind != EntryKind::File {
            continue;
        }
        let path = format!("workflow/{}", entry.name);
        match read(repo, ReadRequest { path }).and_then(|r| workflow::parse(name, &r.content)) {
            Ok(parsed) => loaded.valid.push(parsed),
            Err(DomainError::Context(error)) => loaded.invalid.push((name.into(), error)),
            Err(error) => return Err(error),
        }
    }
    Ok(loaded)
}

/// The named workflow rendered with `args`.
pub fn workflow(
    repo: &ContextRepo,
    name: &str,
    args: &BTreeMap<String, String>,
) -> Result<String, DomainError> {
    let loaded = load_workflows(repo)?;
    if let Some(found) = loaded.valid.iter().find(|w| w.name == name) {
        return workflow::render(found, args);
    }
    if let Some((_, error)) = loaded.invalid.iter().find(|(bad, _)| bad == name) {
        return Err(DomainError::Context(format!(
            "workflow {name} is invalid: {error}"
        )));
    }
    let names: Vec<_> = loaded.valid.iter().map(|w| w.name.as_str()).collect();
    let available = if names.is_empty() {
        "none".into()
    } else {
        names.join(", ")
    };
    Err(DomainError::Context(format!(
        "unknown workflow; available: {available}"
    )))
}

#[cfg(test)]
mod tests;
