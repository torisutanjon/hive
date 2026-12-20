//! Command definitions (`commands/<id>.yaml`): loaded and validated before anything is spawned.
#![allow(dead_code)] // wired by the runner and runtime ops later in HIVE-027

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::time::{Duration, Instant};

use serde::Deserialize;

use crate::domain;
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
    pub stdin: Option<Vec<u8>>,
    /// Set only by Hive, applied after `env`.
    pub extra_env: Vec<(String, String)>,
}

const MAX_ARGV_ITEMS: usize = 64;
const MAX_ARGV_BYTES: usize = 4096;
const MAX_TIMEOUT_SECONDS: u64 = 3600;
const MAX_OUTPUT_BYTES: u64 = 16 * 1024 * 1024;
const DENIED_ENV_PREFIXES: [&str; 3] = ["HIVE_", "LD_", "DYLD_"];

pub(crate) fn valid_id(id: &str) -> bool {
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

pub(crate) fn validate(def: &Def) -> Result<(), CommandError> {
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
    let snapshot = context::bundle_snapshot(repo).map_err(|_| CommandError::Internal)?;
    load_in(&snapshot, id)
}

/// The definition parsed from `snapshot` bytes, so it matches what was hashed.
pub fn load_in(snapshot: &[(String, Vec<u8>)], id: &str) -> Result<Def, CommandError> {
    if !valid_id(id) {
        return Err(CommandError::Invalid);
    }
    let bytes = context::snapshot_file(snapshot, &format!("commands/{id}.yaml"))
        .map_err(|_| CommandError::Unknown)?;
    let def: Def = serde_saphyr::with_deserializer_from_str_with_options(
        &String::from_utf8_lossy(bytes),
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
pub(crate) fn def_hash(def: &Def) -> String {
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
    prepare_at(def, app_root)
}

/// No stage check: hooks have no stage; hooks/policy.yaml is the allowlist.
pub(crate) fn prepare_at(def: Def, app_root: &Path) -> Result<Prepared, CommandError> {
    validate(&def)?;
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
        stdin: None,
        extra_env: vec![],
    })
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Outcome {
    Passed,
    Failed(i32),
    TimedOut,
    Cancelled,
    SpawnFailed,
    Signaled,
    /// An escaped process still holds the output pipes; never satisfies a gate.
    Leaked,
    /// The tree or bundle changed while the command ran; never satisfies a gate.
    Stale,
}

/// What a stage gate expects of a command.
#[derive(Debug, Clone, Copy, PartialEq, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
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

const POLL: Duration = Duration::from_millis(20);
const KILL_GRACE: Duration = Duration::from_millis(100);
/// How long to wait for the pipes to close after the group kill.
const PIPE_WAIT: Duration = Duration::from_secs(1);

/// One byte budget shared by both drain threads.
struct Budget {
    remaining: u64,
    truncated: bool,
}

/// Reads to EOF into `out`, keeping bytes while the shared budget lasts and discarding the rest.
/// `_done` is dropped on exit, which is how the runner learns the pipe closed.
fn drain<R: Read>(
    mut pipe: R,
    budget: Arc<Mutex<Budget>>,
    out: Arc<Mutex<Vec<u8>>>,
    _done: mpsc::Sender<()>,
) {
    let mut buf = [0u8; 8192];
    loop {
        let n = match pipe.read(&mut buf) {
            Ok(0) | Err(_) => return,
            Ok(n) => n,
        };
        let mut b = budget.lock().unwrap_or_else(PoisonError::into_inner);
        let take = (n as u64).min(b.remaining) as usize;
        b.remaining -= take as u64;
        b.truncated |= take < n;
        out.lock()
            .unwrap_or_else(PoisonError::into_inner)
            .extend_from_slice(&buf[..take]);
    }
}

fn result(
    p: &Prepared,
    outcome: Outcome,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    truncated: bool,
) -> RunResult {
    RunResult {
        outcome,
        def_hash: p.def_hash.clone(),
        stdout,
        stderr,
        truncated,
    }
}

pub fn execute(p: &Prepared, cancel: &AtomicBool) -> RunResult {
    execute_with(p, cancel, &mut |_| true)
}

#[cfg(not(unix))]
pub fn execute_with(
    p: &Prepared,
    _cancel: &AtomicBool,
    _on_spawn: &mut dyn FnMut(u32) -> bool,
) -> RunResult {
    result(p, Outcome::SpawnFailed, Vec::new(), Vec::new(), false)
}

#[cfg(unix)]
fn signal_group(pid: u32, signal: rustix::process::Signal) {
    let Some(pid) = i32::try_from(pid)
        .ok()
        .and_then(rustix::process::Pid::from_raw)
    else {
        return;
    };
    // Best effort: the group may already be gone.
    let _ = rustix::process::kill_process_group(pid, signal);
}

/// Non-reaping exit probe (`WNOWAIT`); a probe error counts as exited so the loop ends.
#[cfg(unix)]
fn leader_exited(pid: u32) -> bool {
    use rustix::process::{WaitId, WaitIdOptions, waitid};
    let Some(pid) = i32::try_from(pid)
        .ok()
        .and_then(rustix::process::Pid::from_raw)
    else {
        return true;
    };
    let opts = WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT;
    !matches!(waitid(WaitId::Pid(pid), opts), Ok(None))
}

/// `on_spawn(pid)` runs once right after spawn (pid == pgid); `false` stops the group like `cancel`.
#[cfg(unix)]
pub fn execute_with(
    p: &Prepared,
    cancel: &AtomicBool,
    on_spawn: &mut dyn FnMut(u32) -> bool,
) -> RunResult {
    use rustix::process::Signal;
    use std::io::Write;
    use std::os::unix::process::CommandExt;

    let spawned = Command::new(&p.executable)
        .args(&p.argv)
        .env_clear()
        .envs(p.env.iter().map(|(k, v)| (k, v)))
        .envs(p.extra_env.iter().map(|(k, v)| (k, v)))
        .current_dir(&p.cwd)
        .stdin(match p.stdin {
            Some(_) => Stdio::piped(),
            None => Stdio::null(),
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn();
    let Ok(mut child) = spawned else {
        return result(p, Outcome::SpawnFailed, Vec::new(), Vec::new(), false);
    };
    let budget = Arc::new(Mutex::new(Budget {
        remaining: p.max_output_bytes,
        truncated: false,
    }));
    let (done_tx, done_rx) = mpsc::channel();
    let out = Arc::new(Mutex::new(Vec::new()));
    let err = Arc::new(Mutex::new(Vec::new()));
    // ponytail: a reader thread lives until an escaped (setsid) process closes its pipe;
    // we detach it after PIPE_WAIT. Avoiding the thread would need a poll loop on the fds.
    if let Some(o) = child.stdout.take() {
        let (b, w, d) = (Arc::clone(&budget), Arc::clone(&out), done_tx.clone());
        std::thread::spawn(move || drain(o, b, w, d));
    }
    if let Some(e) = child.stderr.take() {
        let (b, w, d) = (Arc::clone(&budget), Arc::clone(&err), done_tx.clone());
        std::thread::spawn(move || drain(e, b, w, d));
    }
    drop(done_tx);
    if let Some((mut pipe, bytes)) = child.stdin.take().zip(p.stdin.clone()) {
        // ponytail: writer thread is detached if the child never reads; EPIPE ends it once
        // the child exits
        std::thread::spawn(move || {
            let _ = pipe.write_all(&bytes);
        });
    }

    let pid = child.id();
    let keep = on_spawn(pid);
    let deadline = Instant::now() + p.timeout;
    let mut forced = None;
    while forced.is_none() {
        if leader_exited(pid) {
            break;
        }
        forced = match (
            cancel.load(Ordering::SeqCst) || !keep,
            Instant::now() >= deadline,
        ) {
            (true, _) => Some(Outcome::Cancelled),
            (false, true) => Some(Outcome::TimedOut),
            (false, false) => None,
        };
        std::thread::sleep(POLL);
    }

    // The leader is never reaped before this point: an exited-but-unreaped zombie keeps
    // its pid (== pgid) from being recycled, so the group kill cannot hit a stranger.
    if forced.is_some() {
        signal_group(pid, Signal::TERM);
        std::thread::sleep(KILL_GRACE);
    }
    signal_group(pid, Signal::KILL);
    let waited = child.wait().ok();
    // Every sender drops when its reader ends, so `Disconnected` means both pipes closed.
    let closed = done_rx.recv_timeout(PIPE_WAIT) == Err(mpsc::RecvTimeoutError::Disconnected);
    let take = |buf: &Mutex<Vec<u8>>| {
        std::mem::take(&mut *buf.lock().unwrap_or_else(PoisonError::into_inner))
    };
    let (stdout, stderr) = (take(&out), take(&err));
    let truncated = !closed
        || budget
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .truncated;

    let outcome = match (forced, waited) {
        (Some(o), _) => o,
        (None, _) if !closed => Outcome::Leaked,
        (None, Some(s)) => match s.code() {
            Some(0) => Outcome::Passed,
            Some(n) => Outcome::Failed(n),
            None => Outcome::Signaled,
        },
        (None, None) => Outcome::SpawnFailed,
    };
    result(p, outcome, stdout, stderr, truncated)
}

#[cfg(test)]
mod tests;
