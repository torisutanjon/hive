//! Evidence fingerprint: HEAD, working-tree digest and workflow bundle digest.
#![allow(dead_code)] // wired by the runtime ops later in HIVE-027

use std::path::Path;

use crate::storage::Git;

#[derive(Debug, PartialEq, Clone)]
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
    _git: &Git,
    _app_root: &Path,
    _bundle_digest: &str,
) -> Result<Fingerprint, EvidenceError> {
    todo!()
}

#[cfg(test)]
mod tests;
