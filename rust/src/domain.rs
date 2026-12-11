//! owned by HIVE-038

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::config;
use crate::security::{self, TrustContext, TrustError, TrustReceipt};
use crate::storage::{self, ContextRepo, StorageError};

pub struct Author {
    pub name: String,
    pub email: String,
}

pub struct ReadRequest {
    pub path: String,
}

#[derive(Debug)]
pub struct ReadResult {
    pub content: String,
    #[cfg_attr(not(test), allow(dead_code))]
    // `read` prints content only; MCP (HIVE-039) returns it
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

#[derive(Debug)]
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

/// What a receipt must match; `None` = no manifest (schema 1). Read on every call.
fn gate(project: &Project) -> Result<Option<TrustContext>, DomainError> {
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
    Ok(Some(TrustContext {
        project_id: manifest.project_id,
        // No receipts until HIVE-030; a missing one is refused before this is compared.
        bundle_hash: String::new(),
    }))
}

fn authorize(project: &Project, receipt: Option<&TrustReceipt>) -> Result<(), DomainError> {
    if let Some(expected) = gate(project)? {
        security::check(receipt, &expected)?;
    }
    Ok(())
}

fn context(message: &str) -> DomainError {
    DomainError::Context(message.into())
}

fn sha256(bytes: &[u8]) -> String {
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

pub fn write(
    repo: &ContextRepo,
    project: &Project,
    receipt: Option<&TrustReceipt>,
    req: WriteRequest,
) -> Result<WriteResult, DomainError> {
    authorize(project, receipt)?;
    let author = check_commit(&req.message, &req.author)?;
    repo.sync(|| {
        let (abs, rel) = repo.resolve_for_write(Path::new(&req.path))?;
        let path = utf8(&rel)?;
        match (req.base.as_deref(), current_version(&abs)?) {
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
            fs::write(&abs, &req.content).map_err(|_| DomainError::Internal)?;
            repo.add(&rel)?;
            Ok::<_, DomainError>(repo.commit(&req.message, &author)?)
        })?;
        let result = WriteResult {
            path,
            version: Some(sha256(req.content.as_bytes())),
            commit: commit.clone(),
        };
        Ok((result, commit))
    })
}

pub fn delete(
    repo: &ContextRepo,
    project: &Project,
    receipt: Option<&TrustReceipt>,
    req: DeleteRequest,
) -> Result<WriteResult, DomainError> {
    authorize(project, receipt)?;
    let author = check_commit(&req.message, &req.author)?;
    repo.sync(|| {
        let (abs, rel) = repo.resolve_for_write(Path::new(&req.path))?;
        let path = utf8(&rel)?;
        if current_version(&abs)?.is_none() {
            return Err(context("not found"));
        }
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

#[cfg(test)]
mod tests;
