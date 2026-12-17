//! Command definitions (`commands/<id>.yaml`): loaded and validated before anything is spawned.
#![allow(dead_code)] // wired by the runner and runtime ops later in HIVE-027

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde::Deserialize;

use crate::domain::{self, DomainError};
use crate::storage::{self, ContextRepo};
use crate::{config, context};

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

const MAX_ARGV_ITEMS: usize = 64;
const MAX_ARGV_BYTES: usize = 4096;
const MAX_TIMEOUT_SECONDS: u64 = 3600;
const MAX_OUTPUT_BYTES: u64 = 16 * 1024 * 1024;
const DENIED_ENV_PREFIXES: [&str; 3] = ["HIVE_", "LD_", "DYLD_"];

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

fn valid_env_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes
        .next()
        .is_some_and(|b| b.is_ascii_uppercase() || b == b'_')
        && bytes.all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
        && !DENIED_ENV_PREFIXES.iter().any(|p| name.starts_with(p))
}

fn validate(def: &Def) -> Result<(), CommandError> {
    let argv_bytes: usize = def.argv.iter().map(String::len).sum();
    let ok = def.schema_version == 1
        && valid_id(&def.id)
        && Path::new(&def.executable).is_absolute()
        && !def.executable.contains('\0')
        && def.argv.len() <= MAX_ARGV_ITEMS
        && argv_bytes <= MAX_ARGV_BYTES
        && !def.argv.iter().any(|a| a.contains('\0'))
        && !def.cwd.contains('\0')
        && def.env.iter().all(|n| valid_env_name(n))
        && (1..=MAX_TIMEOUT_SECONDS).contains(&def.timeout_seconds)
        && (1..=MAX_OUTPUT_BYTES).contains(&def.max_output_bytes);
    ok.then_some(()).ok_or(CommandError::Invalid)
}

pub fn load(repo: &ContextRepo, id: &str) -> Result<Def, CommandError> {
    if !valid_id(id) {
        return Err(CommandError::Invalid);
    }
    let record =
        context::read_record(repo, &format!("commands/{id}.yaml")).map_err(|e| match e {
            DomainError::Context(_) => CommandError::Unknown,
            _ => CommandError::Internal,
        })?;
    let def: Def = serde_saphyr::with_deserializer_from_str_with_options(
        &record.content,
        config::yaml_options(),
        |de| Def::deserialize(de),
    )
    .map_err(|_| CommandError::Invalid)?;
    if def.id != id {
        return Err(CommandError::Invalid);
    }
    validate(&def)?;
    Ok(def)
}

/// Versioned, length-prefixed encoding of every execution-relevant field.
fn def_hash(def: &Def) -> String {
    fn field(out: &mut Vec<u8>, bytes: &[u8]) {
        out.extend((bytes.len() as u64).to_le_bytes());
        out.extend(bytes);
    }
    fn list(out: &mut Vec<u8>, items: &[String]) {
        out.extend((items.len() as u64).to_le_bytes());
        items.iter().for_each(|i| field(out, i.as_bytes()));
    }
    let mut out = b"hive-command-v1\0".to_vec();
    field(&mut out, def.executable.as_bytes());
    list(&mut out, &def.argv);
    field(&mut out, def.cwd.as_bytes());
    list(&mut out, &def.env);
    out.extend(def.timeout_seconds.to_le_bytes());
    out.extend(def.max_output_bytes.to_le_bytes());
    list(&mut out, &def.allowed_stages);
    domain::sha256(&out)
}

pub fn prepare(def: Def, stage: &str, app_root: &Path) -> Result<Prepared, CommandError> {
    validate(&def)?;
    if !def.allowed_stages.iter().any(|s| s == stage) {
        return Err(CommandError::StageNotAllowed);
    }
    let cwd = storage::resolve_safe(app_root, Path::new(&def.cwd))
        .map_err(|_| CommandError::CwdEscapes)?;
    if !cwd.is_dir() {
        return Err(CommandError::CwdEscapes);
    }
    let env = def
        .env
        .iter()
        .filter_map(|name| std::env::var(name).ok().map(|v| (name.clone(), v)))
        .collect();
    Ok(Prepared {
        def_hash: def_hash(&def),
        id: def.id,
        executable: PathBuf::from(def.executable),
        argv: def.argv,
        cwd,
        env,
        timeout: Duration::from_secs(def.timeout_seconds),
        max_output_bytes: def.max_output_bytes,
    })
}

#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    Passed,
    Failed(i32),
    TimedOut,
    Cancelled,
    SpawnFailed,
    Signaled,
}

/// What a stage gate expects of a command.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Expect {
    Pass,
    Fail,
}

impl Outcome {
    /// Only a clean exit satisfies `Pass`; only a nonzero exit satisfies `Fail`.
    pub fn satisfies(&self, expect: Expect) -> bool {
        match (expect, self) {
            (Expect::Pass, Outcome::Passed) => true,
            (Expect::Fail, Outcome::Failed(code)) => *code != 0,
            _ => false,
        }
    }
}

#[derive(Debug, Clone)]
pub struct RunResult {
    pub outcome: Outcome,
    pub def_hash: String,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub truncated: bool,
}

pub fn execute(p: &Prepared, cancel: &AtomicBool) -> RunResult {
    todo!()
}

#[cfg(test)]
mod tests;
