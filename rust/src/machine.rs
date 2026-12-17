//! Pure workflow state machine: ticket, run and stage rules. No I/O, no clock reads.
#![allow(dead_code)] // wired by the journal and runtime ops later in HIVE-027

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::commands::Outcome;
use crate::context::Stage;
use crate::evidence::Fingerprint;

/// Lease lifetime in seconds, renewed on every successful op by the holder.
pub const LEASE_TTL: u64 = 4 * 3600;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TicketStatus {
    Draft,
    Ready,
    InProgress,
    Blocked,
    InReview,
    Done,
    Cancelled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    Active,
    Blocked,
    Complete,
    Abandoned,
}

/// Fixed messages only: nothing here carries a secret or a path.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RunError {
    #[error("stale revision")]
    StaleRevision { current: u64 },
    #[error("not the run owner")]
    NotOwner,
    #[error("lease expired")]
    LeaseExpired,
    #[error("fenced by a newer lease")]
    Fenced,
    #[error("illegal stage move")]
    IllegalMove,
    #[error("missing gate evidence")]
    MissingEvidence,
    #[error("stale gate evidence")]
    StaleEvidence,
    #[error("missing approval")]
    MissingApproval,
    #[error("workflow changed; abandon and restart")]
    WorkflowChanged,
    #[error("run is not active")]
    NotActive,
    #[error("unknown run")]
    UnknownRun,
    #[error("an active run exists")]
    ActiveRunExists,
    #[error("illegal status change")]
    IllegalStatus,
    #[error("corrupt run state")]
    Corrupt,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Lease {
    pub owner: String,
    pub epoch: u64,
    pub expires: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Finished {
    pub outcome: Outcome,
    pub post: Fingerprint,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Attempt {
    pub command: String,
    pub revision: u64,
    pub epoch: u64,
    pub def_hash: String,
    pub finished: Option<Finished>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Approval {
    pub stage: String,
    pub revision: u64,
    pub workflow: String,
    pub subject: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunState {
    pub id: String,
    pub ticket: String,
    pub stage: String,
    pub status: RunStatus,
    pub revision: u64,
    /// Pinned workflow digest.
    pub workflow: String,
    pub lease: Lease,
    pub attempts: Vec<Attempt>,
    pub approvals: Vec<Approval>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct State {
    pub tickets: BTreeMap<String, TicketStatus>,
    pub runs: BTreeMap<String, RunState>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Event {
    TicketMoved {
        ticket: String,
        to: TicketStatus,
    },
    RunStarted {
        run: String,
        ticket: String,
        stage: String,
        workflow: String,
        owner: String,
        expires: u64,
    },
    Transition {
        run: String,
        rev: u64,
        to_stage: String,
        run_status: RunStatus,
    },
    LeaseRenewed {
        run: String,
        expires: u64,
    },
    LeaseTaken {
        run: String,
        owner: String,
        epoch: u64,
        expires: u64,
    },
    AttemptStarted {
        run: String,
        command: String,
        revision: u64,
        epoch: u64,
        def_hash: String,
    },
    AttemptFinished {
        run: String,
        command: String,
        epoch: u64,
        outcome: Outcome,
        post: Fingerprint,
    },
    Approved {
        run: String,
        approval: Approval,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Caller {
    pub owner: String,
    pub epoch: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Move {
    Advance(String),
    Rework(String),
    Complete,
    Block,
    Unblock,
    Abandon,
}

/// What the caller observed just now; the machine never reads it itself.
#[derive(Debug, Clone, PartialEq)]
pub struct Live {
    pub fingerprint: Fingerprint,
    pub def_hashes: BTreeMap<String, String>,
    /// Stage-keyed current subject sha, if any.
    pub subjects: BTreeMap<String, String>,
    pub now: u64,
}

impl State {
    /// An unknown ticket is a draft.
    pub fn ticket_status(&self, ticket: &str) -> TicketStatus {
        self.tickets
            .get(ticket)
            .copied()
            .unwrap_or(TicketStatus::Draft)
    }

    /// The ticket's non-terminal run, if any.
    pub fn active_run_of(&self, ticket: &str) -> Option<&RunState> {
        self.runs.values().find(|r| {
            r.ticket == ticket && matches!(r.status, RunStatus::Active | RunStatus::Blocked)
        })
    }

    pub fn apply(&mut self, _e: &Event) -> Result<(), RunError> {
        todo!()
    }
}

pub fn ticket_edge(_from: TicketStatus, _to: TicketStatus) -> bool {
    todo!()
}

pub fn run_edge(_from: RunStatus, _to: RunStatus) -> bool {
    todo!()
}

pub fn decide(
    _state: &State,
    _stages: &[Stage],
    _run: &str,
    _rev: u64,
    _who: &Caller,
    _mv: &Move,
    _live: &Live,
) -> Result<Vec<Event>, RunError> {
    todo!()
}

pub fn take_lease(
    _state: &State,
    _run: &str,
    _who_owner: &str,
    _now: u64,
) -> Result<Vec<Event>, RunError> {
    todo!()
}

pub fn ticket_move(
    _state: &State,
    _ticket: &str,
    _to: TicketStatus,
) -> Result<Vec<Event>, RunError> {
    todo!()
}

#[cfg(test)]
mod tests;
