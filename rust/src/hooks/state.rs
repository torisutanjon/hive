//! Hook state under the state dir: invocation log, dedup claims and origin nonces.

use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rustix::process::{Pid, test_kill_process};

use super::{Adapter, Evaluation, HookDecision, HookError, HookEvent};
use crate::domain::sha256;
use crate::journal;

pub(super) fn project_key(project_id: Option<&str>, ctx_root: &Path) -> String {
    match project_id {
        Some(id) => id.to_owned(),
        None => format!(
            "ctx-{}",
            &sha256(ctx_root.as_os_str().as_encoded_bytes())[..16]
        ),
    }
}

pub(super) fn hooks_dir(
    state_dir: &Path,
    key: &str,
    roots: &[&Path],
) -> Result<PathBuf, HookError> {
    let project = journal::project_dir(state_dir, key, roots).map_err(|_| HookError::State)?;
    let hooks = project.join("hooks");
    journal::private_dir(&project, &hooks).map_err(|_| HookError::State)?;
    journal::private_dir(&hooks, &hooks.join("dedup")).map_err(|_| HookError::State)?;
    Ok(hooks)
}

/// Best effort: a failed log write never changes the decision.
pub(super) fn append_log(hooks_dir: &Path, event: &HookEvent, eval: &Evaluation) {
    let decision = match eval.decision {
        HookDecision::Allow => "allow",
        HookDecision::Deny { .. } => "deny",
        HookDecision::Observe { .. } => "observe",
    };
    // Both come from the payload, so neither is logged unbounded.
    let name = Some(event.event.as_str())
        .filter(|e| super::EVENTS.contains(e))
        .unwrap_or("unknown");
    let tool = Some(event.action.tool.as_str())
        .filter(|t| {
            (1..=128).contains(&t.len())
                && t.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        })
        .unwrap_or("other");
    let line = serde_json::json!({
        "v": 1,
        "adapter": event.adapter,
        "event": name,
        "tool": tool,
        "invoked": eval.invoked,
        "decision": decision,
    });
    let file = OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .open(hooks_dir.join("log.jsonl"));
    if let Ok(mut file) = file {
        let _ = file.write_all(format!("{line}\n").as_bytes());
    }
}

pub const DEDUP_WAIT: Duration = Duration::from_secs(60); // ponytail: fixed; below the 90 s timeout hive attach writes
const MAX_AGE: Duration = Duration::from_secs(24 * 3600);
const ORIGINS: &str = "hook-origins";

pub(super) fn dedup_key(event: &HookEvent) -> Option<String> {
    let id = event.tool_use_id.as_deref().filter(|id| !id.is_empty())?;
    let adapter = match event.adapter {
        Adapter::Claude => "claude",
        Adapter::Codex => "codex",
    };
    // Length prefixes keep field boundaries unambiguous.
    let joined: String = [adapter, &event.session_id, id, &event.event]
        .iter()
        .map(|part| format!("{}:{part}", part.len()))
        .collect();
    Some(sha256(joined.as_bytes()))
}

pub(super) enum Claim {
    First(Claimed),
    Done(Evaluation),
    Abandoned,
}

pub(super) struct Claimed {
    done: PathBuf,
}

impl Claimed {
    /// Best effort: without a record, waiters see an abandoned claim and apply the mode.
    pub(super) fn finish(self, eval: &Evaluation) {
        let tmp = self
            .done
            .with_extension(format!("tmp-{}", std::process::id()));
        let written = serde_json::to_vec(eval)
            .ok()
            .is_some_and(|bytes| create_private(&tmp, &bytes).is_ok());
        if written {
            let _ = fs::rename(&tmp, &self.done);
        }
    }
}

fn create_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?
        .write_all(bytes)
}

pub(super) fn claim(hooks_dir: &Path, key: &str, wait: Duration) -> Result<Claim, HookError> {
    let lock = hooks_dir.join("dedup").join(format!("{key}.lock"));
    let done = lock.with_extension("json");
    match create_private(&lock, std::process::id().to_string().as_bytes()) {
        Ok(()) => return Ok(Claim::First(Claimed { done })),
        Err(e) if e.kind() != ErrorKind::AlreadyExists => return Err(HookError::State),
        Err(_) => {}
    }
    let deadline = Instant::now() + wait;
    loop {
        // Liveness before the record: an owner that finished and exited is not abandoned.
        // An empty lock is still being written, so it counts as live.
        let dead = read_pid(&lock).is_some_and(|pid| !alive(pid));
        let record = fs::read(&done)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok());
        if let Some(eval) = record {
            return Ok(Claim::Done(eval));
        }
        if dead || Instant::now() >= deadline {
            return Ok(Claim::Abandoned);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Best effort: removes dedup entries and origin records older than a day.
pub(super) fn prune(hooks_dir: &Path, origins: &Path) {
    for dir in [hooks_dir.join("dedup").as_path(), origins] {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let old = entry
                .metadata()
                .and_then(|meta| meta.modified())
                .is_ok_and(|at| at.elapsed().is_ok_and(|age| age > MAX_AGE));
            if old {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
}

pub(super) fn origins_dir(state_dir: &Path) -> PathBuf {
    state_dir.join(ORIGINS)
}

/// Marks handler children as Hive-launched for as long as this value lives.
pub(super) struct Origin {
    pub nonce: String,
    path: PathBuf,
}

impl Origin {
    pub(super) fn new(state_dir: &Path) -> Result<Origin, HookError> {
        let dir = origins_dir(state_dir);
        journal::private_dir(state_dir, &dir).map_err(|_| HookError::State)?;
        let mut bytes = [0u8; 32];
        File::open("/dev/urandom")
            .and_then(|mut f| f.read_exact(&mut bytes))
            .map_err(|_| HookError::State)?;
        let nonce: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        let path = dir.join(&nonce);
        create_private(&path, std::process::id().to_string().as_bytes())
            .map_err(|_| HookError::State)?;
        Ok(Origin { nonce, path })
    }
}

impl Drop for Origin {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

// ponytail: a recycled pid keeps a stale nonce live until the 24 h prune; the nonce is unguessable and in a 0700 dir
pub(super) fn origin_is_live(state_dir: &Path, value: Option<&str>) -> bool {
    let well_formed =
        |v: &&str| v.len() == 64 && v.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    let Some(nonce) = value.filter(well_formed) else {
        return false;
    };
    let path = origins_dir(state_dir).join(nonce);
    fs::symlink_metadata(&path).is_ok_and(|meta| meta.is_file())
        && read_pid(&path).is_some_and(alive)
}

fn read_pid(path: &Path) -> Option<u32> {
    fs::read_to_string(path).ok()?.parse().ok()
}

fn alive(pid: u32) -> bool {
    i32::try_from(pid)
        .ok()
        .and_then(Pid::from_raw)
        .is_some_and(|pid| test_kill_process(pid).is_ok())
}
