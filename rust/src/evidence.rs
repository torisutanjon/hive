//! Evidence fingerprint: HEAD, working-tree digest and workflow bundle digest.
#![allow(dead_code)] // wired by the runtime ops later in HIVE-027

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::io::{ErrorKind, Read};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use rustix::fs::OFlags;
use sha2::{Digest, Sha256};

use crate::domain;
use crate::storage::Git;

#[derive(Debug, PartialEq, Eq, Clone, serde::Serialize, serde::Deserialize)]
pub struct Fingerprint {
    pub head: String,
    pub tree: String,
    pub workflow: String,
}

#[derive(Debug, thiserror::Error)]
pub enum EvidenceError {
    #[error("repository has no commits")]
    UnbornHead,
    #[error("a submodule has uncommitted changes")]
    DirtySubmodule,
    #[error("git failed")]
    Git,
    #[error("cannot read the working tree")]
    Io,
}

pub fn fingerprint(
    git: &Git,
    app_root: &Path,
    bundle_digest: &str,
) -> Result<Fingerprint, EvidenceError> {
    let head_bytes = git
        .output_bytes(&["rev-parse", "--verify", "-q", "HEAD"])
        .map_err(|_| EvidenceError::UnbornHead)?;
    let head = String::from_utf8(head_bytes)
        .map_err(|_| EvidenceError::Git)?
        .trim_end()
        .to_owned();
    let status = git
        .output_bytes(&[
            "status",
            "--porcelain=v2",
            "-z",
            "--no-renames",
            "--untracked-files=all",
            "--ignore-submodules=none",
        ])
        .map_err(|_| EvidenceError::Git)?;
    if status.split(|b| *b == 0).any(dirty_submodule) {
        return Err(EvidenceError::DirtySubmodule);
    }
    let listed = git
        .output_bytes(&[
            "ls-files",
            "-z",
            "--modified",
            "--others",
            "--exclude-standard",
        ])
        .map_err(|_| EvidenceError::Git)?;
    let paths: BTreeSet<&[u8]> = listed
        .split(|b| *b == 0)
        .filter(|p| !p.is_empty())
        .collect();
    let mut hashed = b"hive-tree-v1\0".to_vec();
    hashed.extend_from_slice(head.as_bytes());
    hashed.extend_from_slice(&status);
    for path in paths {
        hashed.extend_from_slice(path);
        hashed.push(0);
        hashed.extend_from_slice(content_hash(&app_root.join(OsStr::from_bytes(path)))?.as_bytes());
    }
    Ok(Fingerprint {
        head,
        tree: domain::sha256(&hashed),
        workflow: bundle_digest.to_owned(),
    })
}

/// A porcelain v2 entry whose submodule field is `S<c><m><u>` with `c`, `m` or `u` set.
fn dirty_submodule(entry: &[u8]) -> bool {
    let mut fields = entry.splitn(4, |b| *b == b' ');
    let (Some(kind), Some(_xy), Some(sub)) = (fields.next(), fields.next(), fields.next()) else {
        return false;
    };
    matches!(kind, b"1" | b"u")
        && sub.len() == 4
        && sub[0] == b'S'
        && (sub[1] == b'C' || sub[2] == b'M' || sub[3] == b'U')
}

/// lstat-based: file bytes, symlink target text (never followed), "missing" when gone.
fn content_hash(path: &Path) -> Result<String, EvidenceError> {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok("missing".into()),
        Err(_) => return Err(EvidenceError::Io),
    };
    let kind = meta.file_type();
    if kind.is_symlink() {
        let target = std::fs::read_link(path).map_err(|_| EvidenceError::Io)?;
        return Ok(domain::sha256(target.as_os_str().as_bytes()));
    }
    if kind.is_file() {
        return hash_regular_file(path);
    }
    // Directories (submodule roots) and special files are never opened; `status` covers them.
    Ok("other".into())
}

/// Opens without following a symlink or blocking on a FIFO, re-checks the opened inode
/// (fstat) and streams it; anything that is not a regular file hashes as "other".
fn hash_regular_file(path: &Path) -> Result<String, EvidenceError> {
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags((OFlags::NOFOLLOW | OFlags::NONBLOCK).bits() as i32)
        .open(path)
        .map_err(|_| EvidenceError::Io)?;
    if !file.metadata().map_err(|_| EvidenceError::Io)?.is_file() {
        return Ok("other".into());
    }
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        match file.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => hasher.update(&buf[..n]),
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(_) => return Err(EvidenceError::Io),
        }
    }
    Ok(hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

#[cfg(test)]
mod tests;
