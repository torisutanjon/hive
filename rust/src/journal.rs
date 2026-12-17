//! Durable append-only workflow journal (ADR 0008): one JSON line per transaction.
#![allow(dead_code)] // wired by the runtime ops later in HIVE-027

use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{ErrorKind, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::domain::sha256;
use crate::machine::{Event, RunError, State};

const FILE_NAME: &str = "journal.jsonl";
const VERSION: u64 = 1;

#[derive(Debug)]
pub struct Journal {
    path: PathBuf,
}

#[derive(Deserialize)]
struct Line {
    v: u64,
    seq: u64,
    sum: String,
    body: Vec<Event>,
}

#[derive(Serialize)]
struct LineOut<'a> {
    v: u64,
    seq: u64,
    sum: &'a str,
    body: &'a [Event],
}

struct Replay {
    state: State,
    seq: u64,
    /// Byte length of the verified prefix; anything after it is a torn tail.
    good_len: u64,
}

fn io<T>(r: std::io::Result<T>) -> Result<T, RunError> {
    r.map_err(|_| RunError::Io)
}

/// `sum` covers the compact serde_json bytes of `body`, so events must serialize
/// stably: field order is declaration order and must never change between releases.
fn sum_of(body: &[Event]) -> Result<String, RunError> {
    let bytes = serde_json::to_vec(body).map_err(|_| RunError::Corrupt)?;
    Ok(sha256(&bytes))
}

/// A verified line applied to `state`, or `None` when it does not verify.
fn verified(raw: &[u8], prev_seq: u64) -> Option<Line> {
    let line: Line = serde_json::from_slice(raw).ok()?;
    let ok = line.v == VERSION && line.seq == prev_seq + 1 && sum_of(&line.body).ok()? == line.sum;
    ok.then_some(line)
}

fn replay(bytes: &[u8]) -> Result<Replay, RunError> {
    let mut out = Replay {
        state: State::default(),
        seq: 0,
        good_len: 0,
    };
    let mut rest = bytes;
    // The final segment without a newline is always a torn tail.
    while let Some(end) = rest.iter().position(|b| *b == b'\n') {
        let raw = &rest[..end];
        let is_last = end + 1 == rest.len();
        let Some(line) = verified(raw, out.seq) else {
            // A bad line is torn only when nothing follows it.
            if !is_last {
                return Err(RunError::Corrupt);
            }
            return Ok(out);
        };
        for e in &line.body {
            out.state.apply(e)?;
        }
        out.seq = line.seq;
        out.good_len += (end + 1) as u64;
        rest = &rest[end + 1..];
    }
    Ok(out)
}

fn valid_project_id(id: &str) -> bool {
    (1..=128).contains(&id.len())
        && !id.starts_with('.')
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// Creates the project dir (0700) if absent; rejects anything but a private real dir.
pub(crate) fn private_dir(state_dir: &Path, dir: &Path) -> Result<(), RunError> {
    io(fs::create_dir_all(state_dir))?;
    match DirBuilder::new().mode(0o700).create(dir) {
        Err(e) if e.kind() != ErrorKind::AlreadyExists => return Err(RunError::Io),
        _ => {}
    }
    let meta = io(fs::symlink_metadata(dir))?;
    (meta.is_dir() && meta.mode() & 0o077 == 0)
        .then_some(())
        .ok_or(RunError::Io)
}

fn private_file(path: &Path, dir: &Path) -> Result<(), RunError> {
    match OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
    {
        Ok(_) => return io(io(File::open(dir))?.sync_all()),
        Err(e) if e.kind() != ErrorKind::AlreadyExists => return Err(RunError::Io),
        Err(_) => {}
    }
    let meta = io(fs::symlink_metadata(path))?;
    (meta.is_file() && meta.mode() & 0o077 == 0)
        .then_some(())
        .ok_or(RunError::Io)
}

/// Canonical form of `path` even when its tail does not exist yet: the deepest existing
/// ancestor is canonicalized and the missing components are appended.
fn future_canonical(path: &Path) -> Result<PathBuf, RunError> {
    let mut missing = Vec::new();
    let mut at = path;
    while !at.exists() {
        let name = at.file_name().ok_or(RunError::Io)?;
        missing.push(name);
        at = at.parent().ok_or(RunError::Io)?;
    }
    let mut out = io(at.canonicalize())?;
    out.extend(missing.iter().rev());
    Ok(out)
}

/// `<state_dir>/<project_id>`, 0700, never inside a repo root; canonical.
pub(crate) fn project_dir(
    state_dir: &Path,
    project_id: &str,
    repo_roots: &[&Path],
) -> Result<PathBuf, RunError> {
    if !valid_project_id(project_id) {
        return Err(RunError::BadProjectId);
    }
    let target = future_canonical(&state_dir.join(project_id))?;
    for root in repo_roots {
        let root = io(root.canonicalize())?;
        if target.starts_with(&root) || root.starts_with(&target) {
            return Err(RunError::InsideRepo);
        }
    }
    let dir = state_dir.join(project_id);
    private_dir(state_dir, &dir)?;
    io(dir.canonicalize())
}

impl Journal {
    pub fn open(
        state_dir: &Path,
        project_id: &str,
        repo_roots: &[&Path],
    ) -> Result<Journal, RunError> {
        let dir = project_dir(state_dir, project_id, repo_roots)?;
        let path = dir.join(FILE_NAME);
        private_file(&path, &dir)?;
        Ok(Journal { path })
    }

    /// Replays under a shared lock. A torn tail is ignored, never truncated, by a reader.
    pub fn read(&self) -> Result<State, RunError> {
        let mut file = io(File::open(&self.path))?;
        io(file.lock_shared())?;
        let mut bytes = Vec::new();
        io(file.read_to_end(&mut bytes))?;
        Ok(replay(&bytes)?.state)
    }

    /// Runs `f` on the current state under the exclusive lock and appends its events
    /// as one line, or writes nothing when `f` fails, yields no events or an event
    /// does not apply.
    pub fn transact<F>(&self, f: F) -> Result<State, RunError>
    where
        F: FnOnce(&State) -> Result<Vec<Event>, RunError>,
    {
        let mut file = io(OpenOptions::new().read(true).write(true).open(&self.path))?;
        io(file.lock())?; // released when `file` drops
        let mut bytes = Vec::new();
        io(file.read_to_end(&mut bytes))?;
        let old = replay(&bytes)?;
        if old.good_len < bytes.len() as u64 {
            io(file.set_len(old.good_len))?;
            io(file.sync_data())?;
        }
        let events = f(&old.state)?;
        if events.is_empty() {
            return Ok(old.state);
        }
        let mut state = old.state.clone();
        for e in &events {
            state.apply(e)?;
        }
        let sum = sum_of(&events)?;
        let line = LineOut {
            v: VERSION,
            seq: old.seq + 1,
            sum: &sum,
            body: &events,
        };
        let mut out = serde_json::to_vec(&line).map_err(|_| RunError::Corrupt)?;
        out.push(b'\n');
        io(file.seek(SeekFrom::Start(old.good_len)))?;
        io(file.write_all(&out))?;
        io(file.sync_data())?;
        Ok(state)
    }
}

#[cfg(test)]
mod tests;
