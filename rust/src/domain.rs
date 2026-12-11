//! owned by HIVE-038
#![allow(dead_code)] // removed in G7

use std::fs;
use std::io::ErrorKind;
use std::path::Path;

use sha2::{Digest, Sha256};

use crate::security::{self, TrustContext, TrustError, TrustReceipt};
use crate::storage::{ContextRepo, StorageError};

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
            StorageError::Outside | StorageError::InsideGit | StorageError::NotAFile => {
                Self::Context(error.to_string())
            }
            StorageError::Spawn(_) | StorageError::Io(_) => Self::Internal,
        }
    }
}

/// `trust` is `None` exactly when the project is ungated (schema 1).
type Trust<'a> = Option<(&'a TrustContext, Option<&'a TrustReceipt>)>;

fn authorize(trust: Trust) -> Result<(), TrustError> {
    trust.map_or(Ok(()), |(expected, receipt)| {
        security::check(receipt, expected)
    })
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

pub fn write(
    repo: &ContextRepo,
    trust: Trust,
    req: WriteRequest,
) -> Result<WriteResult, DomainError> {
    authorize(trust)?;
    let (abs, rel) = repo.resolve_for_write(Path::new(&req.path))?;
    let path = utf8(&rel)?;
    match (req.base, current_version(&abs)?) {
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
    if let Some(parent) = abs.parent() {
        fs::create_dir_all(parent).map_err(|_| DomainError::Internal)?;
    }
    fs::write(&abs, &req.content).map_err(|_| DomainError::Internal)?;
    Ok(WriteResult {
        path,
        version: Some(sha256(req.content.as_bytes())),
        commit: None,
    })
}

pub fn delete(
    repo: &ContextRepo,
    trust: Trust,
    req: DeleteRequest,
) -> Result<WriteResult, DomainError> {
    authorize(trust)?;
    let (abs, rel) = repo.resolve_for_write(Path::new(&req.path))?;
    let path = utf8(&rel)?;
    if current_version(&abs)?.is_none() {
        return Err(context("not found"));
    }
    fs::remove_file(&abs).map_err(|_| DomainError::Internal)?;
    Ok(WriteResult {
        path,
        version: None,
        commit: None,
    })
}
