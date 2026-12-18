//! Developer-local adapter bindings and the agent request/reply contract (HIVE-029).
#![allow(dead_code)] // wired by the CLI in HIVE-030
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::fs::OpenOptions;
use std::io::{ErrorKind, Read};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;

use rustix::fs::OFlags;
use rustix::io::Errno;
use rustix::process::{Pid, test_kill_process_group};

use serde::{Deserialize, Serialize};

use crate::commands::{self, Def, Prepared};
use crate::config;

pub const ADAPTERS_FILE: &str = "adapters.yaml";
const MAX_FILE_BYTES: u64 = 64 * 1024;
pub const MAX_REPLY_GATES: usize = 64;

#[derive(Debug, thiserror::Error)]
pub enum AgentError {
    #[error("adapter bindings not found")]
    Missing,
    #[error("adapter bindings must be a private regular file (0600)")]
    Insecure,
    #[error("invalid adapter bindings")]
    Invalid,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Planner,
    Executor,
    Verifier,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureClass {
    GateFailed,
    VerifierRejected,
    PermissionDenied,
    InvalidPolicy,
    MissingCredentials,
    Ambiguous,
    AdapterUnavailable,
}

impl FailureClass {
    pub fn retry(self) -> bool {
        matches!(self, Self::GateFailed | Self::VerifierRejected)
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::GateFailed => "gate_failed",
            Self::VerifierRejected => "verifier_rejected",
            Self::PermissionDenied => "permission_denied",
            Self::InvalidPolicy => "invalid_policy",
            Self::MissingCredentials => "missing_credentials",
            Self::Ambiguous => "ambiguous",
            Self::AdapterUnavailable => "adapter_unavailable",
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AdaptersFile {
    schema_version: u32,
    adapters: BTreeMap<String, Binding>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Binding {
    executable: String,
    #[serde(default)]
    argv: Vec<String>,
    #[serde(default)]
    env: Vec<String>,
    timeout_seconds: u64,
    max_output_bytes: u64,
}

#[derive(Debug)]
pub struct Bindings(BTreeMap<String, Def>);

/// Def{schema_version:1, id, executable, argv, cwd:".", env, timeout_seconds, max_output_bytes, allowed_stages:[]}
fn to_def(id: &str, b: Binding) -> Def {
    Def {
        schema_version: 1,
        id: id.into(),
        executable: b.executable,
        argv: b.argv,
        cwd: ".".into(),
        env: b.env,
        timeout_seconds: b.timeout_seconds,
        max_output_bytes: b.max_output_bytes,
        allowed_stages: Vec::new(),
    }
}

pub fn load_bindings(state_dir: &Path) -> Result<Bindings, AgentError> {
    // NONBLOCK: a FIFO planted at the path must not hang the open.
    let file = OpenOptions::new()
        .read(true)
        .custom_flags((OFlags::NOFOLLOW | OFlags::NONBLOCK).bits() as i32)
        .open(state_dir.join(ADAPTERS_FILE))
        .map_err(|e| match e.kind() {
            ErrorKind::NotFound => AgentError::Missing,
            _ => AgentError::Insecure,
        })?;
    let meta = file.metadata().map_err(|_| AgentError::Insecure)?;
    if !meta.is_file() || meta.permissions().mode() & 0o077 != 0 {
        return Err(AgentError::Insecure);
    }
    let mut text = String::new();
    file.take(MAX_FILE_BYTES + 1)
        .read_to_string(&mut text)
        .map_err(|_| AgentError::Invalid)?;
    if text.len() as u64 > MAX_FILE_BYTES {
        return Err(AgentError::Invalid);
    }
    // The serde error is dropped: it quotes the source.
    let parsed: AdaptersFile = serde_saphyr::from_str_with_options(&text, config::yaml_options())
        .map_err(|_| AgentError::Invalid)?;
    if parsed.schema_version != 1 {
        return Err(AgentError::Invalid);
    }
    parsed
        .adapters
        .into_iter()
        .map(|(id, binding)| {
            let def = to_def(&id, binding);
            commands::validate(&def).map_err(|_| AgentError::Invalid)?;
            Ok((id, def))
        })
        .collect::<Result<_, _>>()
        .map(Bindings)
}

impl Bindings {
    /// Ok(None) when `adapter` is unbound.
    pub fn prepare(&self, adapter: &str, app_root: &Path) -> Result<Option<Prepared>, AgentError> {
        self.0
            .get(adapter)
            .map(|def| commands::prepare_at(def.clone(), app_root))
            .transpose()
            .map_err(|_| AgentError::Invalid)
    }
}

#[derive(Debug, Serialize)]
pub struct AgentRequest<'a> {
    pub schema_version: u32,
    pub run: &'a str,
    pub role: Role,
    pub iteration: u32,
    pub stage: &'a str,
    pub failing_gates: &'a [String],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Pass,
    Fail,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentReply {
    pub schema_version: u32,
    pub verdict: Verdict,
    #[serde(default)]
    pub failing_gates: Vec<String>,
    #[serde(default)]
    pub class: Option<FailureClass>,
}

/// Typed reply or None: serde_json, schema_version 1, ≤ MAX_REPLY_GATES ids, each in `declared`.
pub fn parse_reply(stdout: &[u8], declared: &[&str]) -> Option<AgentReply> {
    if stdout.trim_ascii_start().first() != Some(&b'{') {
        return None;
    }
    let reply: AgentReply = serde_json::from_slice(stdout).ok()?;
    let gates_ok = reply.schema_version == 1
        && reply.failing_gates.len() <= MAX_REPLY_GATES
        && reply
            .failing_gates
            .iter()
            .all(|gate| declared.contains(&gate.as_str()));
    gates_ok.then_some(reply)
}

/// Signal-0 probe of a process group; EPERM counts as alive.
pub fn group_alive(pgid: u32) -> bool {
    let Some(pid) = i32::try_from(pgid).ok().and_then(Pid::from_raw) else {
        return false;
    };
    match test_kill_process_group(pid) {
        Ok(()) => true,
        Err(Errno::PERM) => true,
        Err(_) => false,
    }
}
