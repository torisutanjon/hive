//! Command definitions (`commands/<id>.yaml`): loaded and validated before anything is spawned.
#![cfg_attr(not(test), allow(dead_code))] // wired by the runner and runtime ops later in HIVE-027

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Deserialize;

use crate::storage::ContextRepo;

#[derive(Debug, thiserror::Error)]
pub enum CommandError {
    #[error("unknown command")]
    Unknown,
    #[error("invalid command definition")]
    Invalid,
    #[error("command not allowed in this stage")]
    StageNotAllowed,
    #[error("command cwd is not a directory inside the project")]
    CwdEscapes,
    #[error("internal error")]
    Internal,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Def {
    pub schema_version: u32,
    pub id: String,
    pub executable: String,
    pub argv: Vec<String>,
    #[serde(default = "default_cwd")]
    pub cwd: String,
    #[serde(default)]
    pub env: Vec<String>,
    pub timeout_seconds: u64,
    pub max_output_bytes: u64,
    pub allowed_stages: Vec<String>,
}

fn default_cwd() -> String {
    ".".into()
}

#[derive(Debug, Clone)]
pub struct Prepared {
    pub id: String,
    pub executable: PathBuf,
    pub argv: Vec<String>,
    pub cwd: PathBuf,
    /// Allowlisted names present in the hive process environment, with their values.
    pub env: Vec<(String, String)>,
    pub timeout: Duration,
    pub max_output_bytes: u64,
    pub def_hash: String,
}

pub fn load(repo: &ContextRepo, id: &str) -> Result<Def, CommandError> {
    todo!()
}

pub fn prepare(def: Def, stage: &str, app_root: &Path) -> Result<Prepared, CommandError> {
    todo!()
}

#[cfg(test)]
mod tests;
