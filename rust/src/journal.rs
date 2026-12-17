//! Durable append-only workflow journal (ADR 0008): one JSON line per transaction.
#![allow(dead_code)] // wired by the runtime ops later in HIVE-027

use std::path::{Path, PathBuf};

use crate::machine::{Event, RunError, State};

#[derive(Debug)]
pub struct Journal {
    path: PathBuf,
}

impl Journal {
    pub fn open(
        _state_dir: &Path,
        _project_id: &str,
        _repo_roots: &[&Path],
    ) -> Result<Journal, RunError> {
        todo!()
    }

    pub fn read(&self) -> Result<State, RunError> {
        todo!()
    }

    pub fn transact<F>(&self, _f: F) -> Result<State, RunError>
    where
        F: FnOnce(&State) -> Result<Vec<Event>, RunError>,
    {
        todo!()
    }
}

#[cfg(test)]
mod tests;
