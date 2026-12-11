//! owned by HIVE-038
#![allow(dead_code)] // removed in G7

use std::ffi::{OsStr, OsString};
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

#[derive(Debug, thiserror::Error)]
pub enum StorageError {
    #[error("cannot run git")]
    Spawn(#[source] std::io::Error),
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

#[cfg(test)]
mod tests;
