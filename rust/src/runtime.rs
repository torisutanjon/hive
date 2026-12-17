//! Runtime ops: trust check, then journal, evidence and runner composed into run operations.
#![allow(dead_code)] // wired by the CLI in HIVE-027 Goal 9

use std::sync::atomic::AtomicBool;

use crate::commands::Outcome;
use crate::domain::DomainError;
use crate::journal::Journal;
use crate::machine::{Move, RunStatus, TicketStatus};
use crate::security::TrustReceipt;
use crate::storage::{ContextRepo, Git};

pub struct Env<'a> {
    pub ctx: &'a ContextRepo,
    /// Rooted at the app repo; the app root is `app.root`.
    pub app: &'a Git,
    pub project_id: &'a str,
    pub workflow: &'a str,
    pub journal: &'a Journal,
    pub receipt: Option<&'a TrustReceipt>,
    pub owner: String,
    pub now: &'a dyn Fn() -> u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RunView {
    pub run: String,
    pub ticket: String,
    pub stage: String,
    pub status: RunStatus,
    pub revision: u64,
    pub epoch: u64,
    pub ticket_status: TicketStatus,
    /// Gate commands whose latest attempt is unfinished.
    pub interrupted: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AttemptView {
    pub command: String,
    pub outcome: Outcome,
    pub def_hash: String,
    pub truncated: bool,
}

pub fn set_ticket_status(
    env: &Env,
    ticket: &str,
    to: TicketStatus,
) -> Result<TicketStatus, DomainError> {
    todo!()
}

pub fn start(env: &Env, ticket: &str) -> Result<RunView, DomainError> {
    todo!()
}

pub fn advance(
    env: &Env,
    run: &str,
    rev: u64,
    epoch: u64,
    mv: Move,
) -> Result<RunView, DomainError> {
    todo!()
}

pub fn verify(
    env: &Env,
    run: &str,
    epoch: u64,
    command: &str,
    cancel: &AtomicBool,
) -> Result<AttemptView, DomainError> {
    todo!()
}

pub fn approve(env: &Env, run: &str, rev: u64) -> Result<(), DomainError> {
    todo!()
}

pub fn status(env: &Env, ticket: &str) -> Result<RunView, DomainError> {
    todo!()
}

#[cfg(test)]
mod tests;
