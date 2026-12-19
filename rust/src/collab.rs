//! owned by HIVE-031
//! Typed operations published as one commit on the context branch, replayable by op id.

#![cfg_attr(not(test), allow(dead_code))] // wired by HIVE-031 G3

use std::fs;
use std::path::{Component, Path};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::domain::{Author, DomainError, Project, author_line, authorize, context, sha256};
use crate::security::TrustReceipt;
use crate::storage::{ContextRepo, Landed, StorageError};

/// (rel path, bytes); writes only.
pub type Changes = Vec<(String, Vec<u8>)>;

pub struct OpRequest<'a, I> {
    pub branch: &'a str,
    pub actor: &'a Author,
    pub op: &'a str,
    pub op_id: &'a str,
    pub input: &'a I,
}

#[derive(Debug, Serialize)]
#[serde(tag = "status", rename_all = "lowercase")]
pub enum Published<R> {
    Committed {
        op_id: String,
        commit: Option<String>,
        result: R,
    },
    Pending {
        op_id: String,
    },
    Unknown {
        op_id: String,
    },
}

#[derive(Serialize, Deserialize)]
struct OpRecord {
    v: u32,
    op: String,
    input_sha256: String,
    actor: String,
    result: serde_json::Value,
}

pub fn publish<I: Serialize, R: Serialize + DeserializeOwned>(
    repo: &ContextRepo,
    project: &Project,
    receipt: Option<&TrustReceipt>,
    req: OpRequest<'_, I>,
    mut validate: impl FnMut(&ContextRepo) -> Result<(R, Changes), DomainError>,
) -> Result<Published<R>, DomainError> {
    let id_byte = |b: u8| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'-');
    if !(1..=64).contains(&req.op_id.len()) || !req.op_id.bytes().all(id_byte) {
        return Err(context("operation id must be 1 to 64 of a-z, 0-9 or -"));
    }
    let actor = author_line(req.actor)?;
    let input = serde_json::to_vec(req.input).map_err(|_| DomainError::Internal)?;
    let input_sha256 = sha256(&[req.op.as_bytes(), &[0], &input].concat());
    let path = format!("ops/{}.json", req.op_id);
    let ((result, commit), landed) = repo.transact(req.branch, || {
        authorize(repo, project, receipt)?;
        if let Some(record) = recorded(repo, req.op_id)? {
            if record.op != req.op || record.input_sha256 != input_sha256 || record.actor != actor {
                return Err(context("operation id already used with different input"));
            }
            let result =
                serde_json::from_value(record.result).map_err(|_| DomainError::Internal)?;
            return Ok(((result, last_commit(repo, &path)?), None));
        }
        let (result, mut changes) = validate(repo)?;
        // `ops/` holds the op records: only this function writes there.
        if changes.iter().any(|(path, _)| under_ops(repo, path)) {
            return Err(DomainError::Internal);
        }
        let record = OpRecord {
            v: 1,
            op: req.op.into(),
            input_sha256: input_sha256.clone(),
            actor: actor.clone(),
            result: serde_json::to_value(&result).map_err(|_| DomainError::Internal)?,
        };
        let mut bytes = serde_json::to_vec_pretty(&record).map_err(|_| DomainError::Internal)?;
        bytes.push(b'\n');
        changes.push((path.clone(), bytes));
        let message = format!("{}: {}", req.op, req.op_id);
        let made = write_all(repo, &changes, &message, &actor)?;
        Ok::<_, DomainError>(((result, made.clone()), made))
    })?;
    let op_id = req.op_id.into();
    Ok(match landed {
        Landed::Confirmed => Published::Committed {
            op_id,
            commit,
            result,
        },
        Landed::Pending => Published::Pending { op_id },
        Landed::Unknown => Published::Unknown { op_id },
    })
}

/// The record of an already published `op_id`, if there is one.
fn recorded(repo: &ContextRepo, op_id: &str) -> Result<Option<OpRecord>, DomainError> {
    let path = format!("ops/{op_id}.json");
    let abs = match repo.resolve_safe(Path::new(&path)) {
        Ok(abs) => abs,
        Err(StorageError::NotFound) => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let bytes = fs::read(abs).map_err(|_| DomainError::Internal)?;
    // serde also fills a struct from an array.
    if bytes.first() != Some(&b'{') {
        return Err(DomainError::Internal);
    }
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|_| DomainError::Internal)
}

/// Whether `path`, as spelled or once resolved, is under `ops/`. A path that does not
/// resolve is left for `write_all` to refuse.
fn under_ops(repo: &ContextRepo, path: &str) -> bool {
    let is_ops = |path: &Path| {
        let first = path.components().find(|part| *part != Component::CurDir);
        first.is_some_and(|part| part.as_os_str().eq_ignore_ascii_case("ops"))
    };
    is_ops(Path::new(path))
        || repo
            .resolve_for_write(Path::new(path))
            .is_ok_and(|(_, rel)| is_ops(&rel))
}

/// The last commit that touched `rel`.
fn last_commit(repo: &ContextRepo, rel: &str) -> Result<Option<String>, DomainError> {
    let log = repo.log(1, rel)?;
    Ok(log.split_once('\x1f').map(|(sha, _)| sha.into()))
}

/// Writes and stages every change, then commits once; any failure puts them all back.
fn write_all(
    repo: &ContextRepo,
    changes: &[(String, Vec<u8>)],
    message: &str,
    author: &str,
) -> Result<Option<String>, DomainError> {
    let Some(((path, bytes), rest)) = changes.split_first() else {
        return Ok(repo.commit(message, author)?);
    };
    let (abs, rel) = repo.resolve_for_write(Path::new(path))?;
    repo.restoring(&abs, &rel, || {
        if let Some(parent) = abs.parent() {
            fs::create_dir_all(parent).map_err(|_| DomainError::Internal)?;
        }
        fs::write(&abs, bytes).map_err(|_| DomainError::Internal)?;
        repo.add(&rel)?;
        write_all(repo, rest, message, author)
    })
}

#[cfg(test)]
mod tests;
