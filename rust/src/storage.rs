//! owned by HIVE-038
#![allow(dead_code)] // removed in G7

use std::ffi::{OsStr, OsString};
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Output, Stdio};

#[derive(Debug, thiserror::Error)]
pub enum StorageError {
    #[error("cannot run git")]
    Spawn(#[source] std::io::Error),
    #[error("path outside the context repo")]
    Outside,
    #[error("path inside .git is not allowed")]
    InsideGit,
    #[error("path must name a file")]
    NotAFile,
    #[error("cannot access path")]
    Io(#[source] std::io::Error),
}

/// Lexical checks only. Resolves `.` and `..` before any symlink, as v1 does.
fn lexical(root: &Path, rel: &Path) -> Result<PathBuf, StorageError> {
    if rel.as_os_str().as_encoded_bytes().contains(&0) || rel.is_absolute() {
        return Err(StorageError::Outside);
    }
    let mut abs = PathBuf::new();
    for part in root.join(rel).components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                abs.pop();
            }
            part => abs.push(part),
        }
    }
    check_real(root, &abs)?;
    Ok(abs)
}

/// `path` is under `root` and has no `.git` segment. NTFS ignores case, so `.GIT` is `.git`.
fn check_real(root: &Path, path: &Path) -> Result<(), StorageError> {
    let rel = path.strip_prefix(root).map_err(|_| StorageError::Outside)?;
    if rel.iter().any(|s| s.eq_ignore_ascii_case(".git")) {
        return Err(StorageError::InsideGit);
    }
    Ok(())
}

/// The target may not exist yet, so the nearest existing ancestor is resolved and re-checked.
/// Returns the real target and its path relative to the real root.
fn resolve_for_write(root: &Path, rel: &Path) -> Result<(PathBuf, PathBuf), StorageError> {
    let abs = lexical(root, rel)?;
    if abs == root {
        return Err(StorageError::NotAFile);
    }
    let real_root = root.canonicalize().map_err(StorageError::Io)?;
    let mut probe = abs.as_path();
    let mut rest = Vec::new();
    let mut target = loop {
        match probe.canonicalize() {
            Ok(real) => break real,
            Err(e) if e.kind() != ErrorKind::NotFound => return Err(StorageError::Io(e)),
            Err(e) => {
                // A dangling symlink: writing would follow it to an unchecked place.
                if probe.symlink_metadata().is_ok_and(|m| m.is_symlink()) {
                    return Err(StorageError::Outside);
                }
                let (Some(parent), Some(name)) = (probe.parent(), probe.file_name()) else {
                    return Err(StorageError::Io(e));
                };
                rest.push(name);
                probe = parent;
            }
        }
    };
    target.extend(rest.iter().rev());
    check_real(&real_root, &target)?;
    let rel = target
        .strip_prefix(&real_root)
        .map_err(|_| StorageError::Outside)?
        .to_path_buf();
    Ok((target, rel))
}

/// System git, run in one repo. `program` is injected so tests can instrument it.
pub struct Git {
    pub program: OsString,
    pub root: PathBuf,
}

impl Git {
    /// Any exit status is `Ok`; callers decide what a failure means.
    fn run(&self, args: &[&OsStr]) -> Result<Output, StorageError> {
        let mut command = Command::new(&self.program);
        command
            .args(["-c", "user.name=Hive", "-c", "user.email=hive@localhost"])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .current_dir(&self.root)
            .stdin(Stdio::null())
            .env("GIT_LITERAL_PATHSPECS", "1")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("LC_ALL", "C");
        if std::env::var_os("GIT_SSH_COMMAND").is_none() {
            command.env(
                "GIT_SSH_COMMAND",
                "ssh -o BatchMode=yes -o ConnectTimeout=10",
            );
        }
        command.output().map_err(StorageError::Spawn)
    }
}

pub struct ContextRepo {
    git: Git,
    /// Canonical.
    root: PathBuf,
}

impl ContextRepo {
    pub fn new(git: Git) -> Result<Self, StorageError> {
        let root = git.root.canonicalize().map_err(StorageError::Io)?;
        Ok(Self { git, root })
    }

    /// The real target and its path relative to the root, guarded.
    pub fn resolve_for_write(&self, rel: &Path) -> Result<(PathBuf, PathBuf), StorageError> {
        resolve_for_write(&self.root, rel)
    }
}

#[cfg(test)]
mod tests;
