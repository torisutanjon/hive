//! Pure workflow state machine: ticket, run and stage rules. No I/O, no clock reads.
#![allow(dead_code)] // wired by the journal and runtime ops later in HIVE-027

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::agents::{FailureClass, Role};
use crate::commands::Outcome;
use crate::context::{LoopPolicy, OnExhaustion, Stage};
use crate::evidence::Fingerprint;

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
#[derive(Debug, PartialEq, thiserror::Error)]
pub enum RunError {
    #[error("stale revision")]
    StaleRevision { current: u64 },
    #[error("not the run owner")]
    NotOwner,
    #[error("fenced by a newer lease")]
    Fenced,
    #[error("the run holder changed; nothing written, rerun")]
    HolderChanged,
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
    #[error("internal error")]
    Corrupt,
    #[error("journal i/o error")]
    Io,
    #[error("journal must live outside the repositories")]
    InsideRepo,
    #[error("invalid project id")]
    BadProjectId,
    #[error("another run is mutating this working tree")]
    WorktreeBusy,
    #[error("a prior dispatch is still running")]
    ChildAlive,
    #[error(transparent)]
    Trust(#[from] crate::security::TrustError),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Lease {
    pub owner: String,
    pub epoch: u64,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[allow(clippy::enum_variant_names)] // journalled names, fixed by the loop design
pub enum Limit {
    MaxIterations,
    MaxDurationSeconds,
    MaxAgentInvocations,
    NoProgressLimit,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopReason {
    Succeeded,
    Exhausted {
        limit: Limit,
        action: OnExhaustion,
    },
    Failure {
        class: FailureClass,
    },
    Cancelled,
    /// A dispatch without a finish record, found on resume; never replayed.
    Unresolved {
        inv: u64,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DispatchEnd {
    pub outcome: Outcome,
    pub class: Option<FailureClass>,
    pub failing_gates: Vec<String>,
    pub elapsed_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Dispatch {
    pub inv: u64,
    pub role: Role,
    pub iteration: u32,
    pub binding_hash: String,
    pub pgid: Option<u32>,
    pub finished: Option<DispatchEnd>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LoopState {
    pub budgets: LoopPolicy,
    pub worktree: String,
    pub iterations: u32,
    pub active_ms: u64,
    pub streak: u32,
    pub last_fingerprint: Option<String>,
    pub dispatches: Vec<Dispatch>,
    pub stopped: Option<StopReason>,
}

impl LoopState {
    pub fn invocations(&self) -> u64 {
        self.dispatches.len() as u64
    }

    /// The last dispatch, if it has no finish record.
    pub fn open(&self) -> Option<&Dispatch> {
        self.dispatches.last().filter(|d| d.finished.is_none())
    }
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
    pub loop_state: Option<LoopState>,
    /// Claimed on origin, not only made by this journal.
    pub shared: bool,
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
        /// Legacy: always `None` now; kept so old journals verify.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expires: Option<u64>,
    },
    /// Follows `RunStarted` for a run claimed on origin.
    RunShared {
        run: String,
    },
    Transition {
        run: String,
        rev: u64,
        to_stage: String,
        run_status: RunStatus,
    },
    /// Legacy: never emitted; replays as a no-op so old journals verify.
    LeaseRenewed {
        run: String,
        expires: u64,
    },
    LeaseTaken {
        run: String,
        owner: String,
        epoch: u64,
        /// Legacy, as on `RunStarted`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expires: Option<u64>,
    },
    AttemptStarted {
        run: String,
        attempt: u64,
        command: String,
        revision: u64,
        epoch: u64,
        def_hash: String,
    },
    AttemptFinished {
        run: String,
        attempt: u64,
        command: String,
        epoch: u64,
        outcome: Outcome,
        post: Fingerprint,
    },
    Approved {
        run: String,
        approval: Approval,
    },
    LoopStarted {
        run: String,
        epoch: u64,
        budgets: LoopPolicy,
        worktree: String,
    },
    DispatchIntent {
        run: String,
        epoch: u64,
        inv: u64,
        role: Role,
        iteration: u32,
        binding_hash: String,
    },
    DispatchLaunched {
        run: String,
        epoch: u64,
        inv: u64,
        pgid: u32,
    },
    DispatchFinished {
        run: String,
        epoch: u64,
        inv: u64,
        outcome: Outcome,
        class: Option<FailureClass>,
        failing_gates: Vec<String>,
        elapsed_ms: u64,
        fingerprint: Option<String>,
    },
    LoopStopped {
        run: String,
        epoch: u64,
        reason: StopReason,
        elapsed_ms: u64,
    },
    /// A run taken up from origin's run.md: no local attempts, approvals or loop come with it.
    RunImported {
        run: String,
        ticket: String,
        stage: String,
        workflow: String,
        status: RunStatus,
        revision: u64,
        owner: String,
        epoch: u64,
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

    /// The ticket's most recent run: the highest `-r<n>` suffix.
    pub fn latest_run_of(&self, ticket: &str) -> Option<&RunState> {
        self.runs
            .values()
            .filter(|r| r.ticket == ticket)
            .max_by_key(|r| r.id.rsplit("-r").next().and_then(|n| n.parse::<u64>().ok()))
    }

    /// Applies one journaled event, re-validating it: a violation is `Corrupt`.
    /// Stage-graph legality (next/rework/gates/approval) is NOT re-checked here: it
    /// depends on the workflow files and was enforced by `decide` at write time.
    pub fn apply(&mut self, e: &Event) -> Result<(), RunError> {
        match e {
            Event::TicketMoved { ticket, to } => {
                let from = self.ticket_status(ticket);
                guard(ticket_edge(from, *to))?;
                self.tickets.insert(ticket.clone(), *to);
            }
            Event::RunStarted {
                run,
                ticket,
                stage,
                workflow,
                owner,
                expires: _,
            } => {
                guard(!self.runs.contains_key(run))?;
                if self.active_run_of(ticket).is_some() {
                    return Err(RunError::ActiveRunExists);
                }
                if self.ticket_status(ticket) != TicketStatus::Ready {
                    return Err(RunError::IllegalStatus);
                }
                self.tickets
                    .insert(ticket.clone(), TicketStatus::InProgress);
                self.runs.insert(
                    run.clone(),
                    RunState {
                        id: run.clone(),
                        ticket: ticket.clone(),
                        stage: stage.clone(),
                        status: RunStatus::Active,
                        revision: 0,
                        workflow: workflow.clone(),
                        lease: Lease {
                            owner: owner.clone(),
                            epoch: 1,
                        },
                        attempts: Vec::new(),
                        approvals: Vec::new(),
                        loop_state: None,
                        shared: false,
                    },
                );
            }
            Event::RunShared { run } => self.run_mut(run)?.shared = true,
            Event::RunImported {
                run,
                ticket,
                stage,
                workflow,
                status,
                revision,
                owner,
                epoch,
            } => {
                guard(matches!(status, RunStatus::Active | RunStatus::Blocked))?;
                if self.active_run_of(ticket).is_some_and(|r| r.id != *run) {
                    return Err(RunError::ActiveRunExists);
                }
                if let Some(old) = self.runs.get(run) {
                    guard(old.shared && (*epoch, *revision) > (old.lease.epoch, old.revision))?;
                }
                self.runs.insert(
                    run.clone(),
                    RunState {
                        id: run.clone(),
                        ticket: ticket.clone(),
                        stage: stage.clone(),
                        status: *status,
                        revision: *revision,
                        workflow: workflow.clone(),
                        lease: Lease {
                            owner: owner.clone(),
                            epoch: *epoch,
                        },
                        attempts: Vec::new(),
                        approvals: Vec::new(),
                        loop_state: None,
                        shared: true,
                    },
                );
                let held = match status {
                    RunStatus::Blocked => TicketStatus::Blocked,
                    _ => TicketStatus::InProgress,
                };
                self.tickets.insert(ticket.clone(), held);
            }
            Event::Transition {
                run,
                rev,
                to_stage,
                run_status,
            } => {
                let r = self.run_mut(run)?;
                guard(*rev == r.revision + 1)?;
                guard(run_move(r.status, *run_status))?;
                r.revision = *rev;
                r.stage = to_stage.clone();
                r.status = *run_status;
            }
            Event::LeaseRenewed { run, expires: _ } => {
                self.run_mut(run)?;
            }
            Event::LeaseTaken {
                run,
                owner,
                epoch,
                expires: _,
            } => {
                let r = self.run_mut(run)?;
                guard(*epoch == r.lease.epoch + 1)?;
                r.lease = Lease {
                    owner: owner.clone(),
                    epoch: *epoch,
                };
            }
            Event::AttemptStarted {
                run,
                attempt,
                command,
                revision,
                epoch,
                def_hash,
            } => {
                let r = self.run_mut(run)?;
                guard(*attempt == r.attempts.len() as u64)?;
                guard(*revision == r.revision && *epoch == r.lease.epoch)?;
                r.attempts.push(Attempt {
                    command: command.clone(),
                    revision: *revision,
                    epoch: *epoch,
                    def_hash: def_hash.clone(),
                    finished: None,
                });
            }
            Event::AttemptFinished {
                run,
                attempt,
                command,
                epoch,
                outcome,
                post,
            } => {
                let r = self.run_mut(run)?;
                // A result from a fenced-out holder is dropped, not an error.
                if *epoch != r.lease.epoch {
                    return Ok(());
                }
                let own = usize::try_from(*attempt)
                    .ok()
                    .and_then(|i| r.attempts.get_mut(i))
                    .ok_or(RunError::Corrupt)?;
                guard(own.command == *command && own.epoch == *epoch && own.finished.is_none())?;
                own.finished = Some(Finished {
                    outcome: outcome.clone(),
                    post: post.clone(),
                });
            }
            Event::Approved { run, approval } => {
                let r = self.run_mut(run)?;
                guard(r.status == RunStatus::Active)?;
                guard(approval.stage == r.stage && approval.revision == r.revision)?;
                guard(approval.workflow == r.workflow)?;
                r.approvals.push(approval.clone());
            }
            Event::LoopStarted {
                run,
                epoch,
                budgets,
                worktree,
            } => {
                guard(!worktree_busy(self, run, worktree))?;
                let r = self.loop_run(run, *epoch)?;
                guard(r.loop_state.is_none())?;
                r.loop_state = Some(LoopState {
                    budgets: *budgets,
                    worktree: worktree.clone(),
                    iterations: 0,
                    active_ms: 0,
                    streak: 0,
                    last_fingerprint: None,
                    dispatches: Vec::new(),
                    stopped: None,
                });
            }
            Event::DispatchIntent {
                run,
                epoch,
                inv,
                role,
                iteration,
                binding_hash,
            } => {
                let ls = self.loop_mut(run, *epoch)?;
                guard(ls.stopped.is_none() && ls.open().is_none() && *inv == ls.invocations())?;
                guard(ls.invocations() < u64::from(ls.budgets.max_agent_invocations))?;
                match role {
                    Role::Planner => {
                        guard(ls.iterations < ls.budgets.max_iterations)?;
                        guard(ls.iterations.checked_add(1) == Some(*iteration))?;
                        ls.iterations = *iteration;
                    }
                    Role::Executor | Role::Verifier => {
                        guard(ls.iterations >= 1 && *iteration == ls.iterations)?;
                    }
                }
                ls.dispatches.push(Dispatch {
                    inv: *inv,
                    role: *role,
                    iteration: *iteration,
                    binding_hash: binding_hash.clone(),
                    pgid: None,
                    finished: None,
                });
            }
            Event::DispatchLaunched {
                run,
                epoch,
                inv,
                pgid,
            } => {
                let d = open_mut(self.loop_mut(run, *epoch)?, *inv)?;
                guard(d.pgid.is_none())?;
                d.pgid = Some(*pgid);
            }
            Event::DispatchFinished {
                run,
                epoch,
                inv,
                outcome,
                class,
                failing_gates,
                elapsed_ms,
                fingerprint,
            } => {
                let ls = self.loop_mut(run, *epoch)?;
                open_mut(ls, *inv)?.finished = Some(DispatchEnd {
                    outcome: outcome.clone(),
                    class: *class,
                    failing_gates: failing_gates.clone(),
                    elapsed_ms: *elapsed_ms,
                });
                ls.active_ms = ls.active_ms.saturating_add(*elapsed_ms);
                if let Some(fp) = fingerprint {
                    ls.streak = if ls.last_fingerprint.as_ref() == Some(fp) {
                        ls.streak.saturating_add(1)
                    } else {
                        1
                    };
                    ls.last_fingerprint = Some(fp.clone());
                }
            }
            Event::LoopStopped {
                run,
                epoch,
                reason,
                elapsed_ms,
            } => {
                let ls = self.loop_mut(run, *epoch)?;
                guard(ls.stopped.is_none())?;
                let open = ls.open().map(|d| d.inv);
                match reason {
                    StopReason::Unresolved { inv } => guard(open == Some(*inv))?,
                    _ => guard(open.is_none())?,
                }
                ls.active_ms = ls.active_ms.saturating_add(*elapsed_ms);
                ls.stopped = Some(reason.clone());
            }
        }
        Ok(())
    }

    fn run_mut(&mut self, run: &str) -> Result<&mut RunState, RunError> {
        self.runs.get_mut(run).ok_or(RunError::Corrupt)
    }

    /// The run a loop event may touch: active, at the event's lease epoch.
    fn loop_run(&mut self, run: &str, epoch: u64) -> Result<&mut RunState, RunError> {
        let r = self.run_mut(run)?;
        guard(r.status == RunStatus::Active && epoch == r.lease.epoch)?;
        Ok(r)
    }

    fn loop_mut(&mut self, run: &str, epoch: u64) -> Result<&mut LoopState, RunError> {
        let r = self.loop_run(run, epoch)?;
        r.loop_state.as_mut().ok_or(RunError::Corrupt)
    }
}

/// Another run in the same worktree holds a loop that has not stopped.
fn worktree_busy(state: &State, run: &str, worktree: &str) -> bool {
    state.runs.iter().any(|(id, o)| {
        id != run
            && matches!(o.status, RunStatus::Active | RunStatus::Blocked)
            && o.loop_state
                .as_ref()
                .is_some_and(|ls| ls.stopped.is_none() && ls.worktree == worktree)
    })
}

/// The unfinished last dispatch, if it is `inv`.
fn open_mut(ls: &mut LoopState, inv: u64) -> Result<&mut Dispatch, RunError> {
    ls.dispatches
        .last_mut()
        .filter(|d| d.finished.is_none() && d.inv == inv)
        .ok_or(RunError::Corrupt)
}

fn guard(ok: bool) -> Result<(), RunError> {
    ok.then_some(()).ok_or(RunError::Corrupt)
}

pub fn ticket_edge(from: TicketStatus, to: TicketStatus) -> bool {
    use TicketStatus::*;
    matches!(
        (from, to),
        (Draft, Ready | Cancelled)
            | (Ready, Draft | Cancelled | InProgress)
            | (InProgress, Blocked | InReview | Ready)
            | (Blocked, InProgress | Ready | Cancelled)
            | (InReview, Done | InProgress)
    )
}

pub fn run_edge(from: RunStatus, to: RunStatus) -> bool {
    use RunStatus::*;
    matches!(
        (from, to),
        (Active, Blocked | Complete | Abandoned) | (Blocked, Active | Abandoned)
    )
}

/// A transition either stays active (advance/rework) or follows a run edge.
fn run_move(from: RunStatus, to: RunStatus) -> bool {
    (from == RunStatus::Active && to == RunStatus::Active) || run_edge(from, to)
}

fn status_allows(status: RunStatus, mv: &Move) -> Result<(), RunError> {
    let ok = match mv {
        Move::Unblock => status == RunStatus::Blocked,
        Move::Abandon => matches!(status, RunStatus::Active | RunStatus::Blocked),
        _ => status == RunStatus::Active,
    };
    ok.then_some(()).ok_or(RunError::NotActive)
}

fn check_lease(lease: &Lease, who: &Caller) -> Result<(), RunError> {
    if lease.owner != who.owner {
        return Err(RunError::NotOwner);
    }
    if lease.epoch != who.epoch {
        return Err(RunError::Fenced);
    }
    Ok(())
}

fn current_stage<'a>(stages: &'a [Stage], run: &RunState) -> Result<&'a Stage, RunError> {
    stages
        .iter()
        .find(|s| s.id == run.stage)
        .ok_or(RunError::Corrupt)
}

/// Every gate needs its latest attempt (finished or not) from this visit and lease, still valid now.
fn check_evidence(run: &RunState, stage: &Stage, live: &Live) -> Result<(), RunError> {
    for gate in &stage.gates {
        let attempt = run
            .attempts
            .iter()
            .rev()
            .find(|a| a.command == gate.command)
            .ok_or(RunError::MissingEvidence)?;
        // An unfinished latest attempt (interrupted) hides any older result.
        let done = attempt.finished.as_ref().ok_or(RunError::StaleEvidence)?;
        let fresh = attempt.revision == run.revision
            && attempt.epoch == run.lease.epoch
            && done.outcome.satisfies(gate.expect)
            && done.post == live.fingerprint
            && live.def_hashes.get(&gate.command) == Some(&attempt.def_hash);
        fresh.then_some(()).ok_or(RunError::StaleEvidence)?;
    }
    Ok(())
}

fn check_approval(run: &RunState, stage: &Stage, live: &Live) -> Result<(), RunError> {
    let subject = live.subjects.get(&stage.id);
    let approved = !stage.approval
        || run.approvals.iter().any(|a| {
            a.stage == stage.id
                && a.revision == run.revision
                && a.workflow == live.fingerprint.workflow
                && a.subject.as_ref() == subject
        });
    approved.then_some(()).ok_or(RunError::MissingApproval)
}

fn check_exit(run: &RunState, stage: &Stage, live: &Live) -> Result<(), RunError> {
    check_evidence(run, stage, live)?;
    check_approval(run, stage, live)
}

/// Decides a run move. Pure: the caller supplies the observed `live` facts and the time.
pub fn decide(
    state: &State,
    stages: &[Stage],
    run: &str,
    rev: u64,
    who: &Caller,
    mv: &Move,
    live: &Live,
) -> Result<Vec<Event>, RunError> {
    let r = state.runs.get(run).ok_or(RunError::UnknownRun)?;
    status_allows(r.status, mv)?;
    if rev != r.revision {
        return Err(RunError::StaleRevision {
            current: r.revision,
        });
    }
    check_lease(&r.lease, who)?;
    // Abandon stays possible after the workflow changed ("abandon and restart").
    if *mv != Move::Abandon && live.fingerprint.workflow != r.workflow {
        return Err(RunError::WorkflowChanged);
    }
    let (to_stage, run_status, ticket_to) = match mv {
        Move::Advance(t) => {
            let s = current_stage(stages, r)?;
            if !s.next.contains(t) {
                return Err(RunError::IllegalMove);
            }
            check_exit(r, s, live)?;
            (t.clone(), RunStatus::Active, None)
        }
        Move::Rework(t) => {
            let s = current_stage(stages, r)?;
            if !s.rework.contains(t) {
                return Err(RunError::IllegalMove);
            }
            (t.clone(), RunStatus::Active, None)
        }
        Move::Complete => {
            let s = current_stage(stages, r)?;
            if !s.next.is_empty() {
                return Err(RunError::IllegalMove);
            }
            check_exit(r, s, live)?;
            (
                r.stage.clone(),
                RunStatus::Complete,
                Some(TicketStatus::InReview),
            )
        }
        Move::Block => (
            r.stage.clone(),
            RunStatus::Blocked,
            Some(TicketStatus::Blocked),
        ),
        Move::Unblock => (
            r.stage.clone(),
            RunStatus::Active,
            Some(TicketStatus::InProgress),
        ),
        Move::Abandon => (
            r.stage.clone(),
            RunStatus::Abandoned,
            Some(TicketStatus::Ready),
        ),
    };
    let edges_ok = run_move(r.status, run_status)
        && ticket_to.is_none_or(|to| ticket_edge(state.ticket_status(&r.ticket), to));
    if !edges_ok {
        return Err(RunError::IllegalStatus);
    }
    let mut events = vec![Event::Transition {
        run: run.to_string(),
        rev: rev + 1,
        to_stage,
        run_status,
    }];
    events.extend(ticket_to.map(|to| Event::TicketMoved {
        ticket: r.ticket.clone(),
        to,
    }));
    Ok(events)
}

/// The holder's claim is a no-op; any other owner takes over at once with epoch + 1.
pub fn take_lease(state: &State, run: &str, who_owner: &str) -> Result<Vec<Event>, RunError> {
    let r = state.runs.get(run).ok_or(RunError::UnknownRun)?;
    if !matches!(r.status, RunStatus::Active | RunStatus::Blocked) {
        return Err(RunError::NotActive);
    }
    if r.lease.owner == who_owner {
        return Ok(vec![]);
    }
    Ok(vec![Event::LeaseTaken {
        run: run.to_string(),
        owner: who_owner.to_string(),
        epoch: r.lease.epoch + 1,
        expires: None,
    }])
}

/// Records the intent to run a gate command, before it is spawned. Fenced like any run op,
/// and bound to the revision the caller chose the stage at.
pub fn start_attempt(
    state: &State,
    run: &str,
    who: &Caller,
    rev: u64,
    command: &str,
    def_hash: &str,
) -> Result<Vec<Event>, RunError> {
    let r = state.runs.get(run).ok_or(RunError::UnknownRun)?;
    if r.status != RunStatus::Active {
        return Err(RunError::NotActive);
    }
    if rev != r.revision {
        return Err(RunError::StaleRevision {
            current: r.revision,
        });
    }
    check_lease(&r.lease, who)?;
    Ok(vec![Event::AttemptStarted {
        run: run.to_string(),
        attempt: r.attempts.len() as u64,
        command: command.to_string(),
        revision: r.revision,
        epoch: r.lease.epoch,
        def_hash: def_hash.to_string(),
    }])
}

/// Active run, caller holds the lease, loop present and not stopped.
pub fn loop_guard<'a>(
    state: &'a State,
    run: &str,
    who: &Caller,
) -> Result<&'a LoopState, RunError> {
    let r = state.runs.get(run).ok_or(RunError::UnknownRun)?;
    if r.status != RunStatus::Active {
        return Err(RunError::NotActive);
    }
    check_lease(&r.lease, who)?;
    let ls = r.loop_state.as_ref().ok_or(RunError::Corrupt)?;
    if ls.stopped.is_some() {
        return Err(RunError::NotActive);
    }
    Ok(ls)
}

/// LoopStarted for a fresh loop; nothing to resume an existing one.
pub fn loop_admit(
    state: &State,
    run: &str,
    who: &Caller,
    budgets: &LoopPolicy,
    worktree: &str,
) -> Result<Vec<Event>, RunError> {
    let r = state.runs.get(run).ok_or(RunError::UnknownRun)?;
    if r.status != RunStatus::Active {
        return Err(RunError::NotActive);
    }
    check_lease(&r.lease, who)?;
    if r.loop_state.is_some() {
        return Ok(vec![]);
    }
    if worktree_busy(state, run, worktree) {
        return Err(RunError::WorktreeBusy);
    }
    Ok(vec![Event::LoopStarted {
        run: run.to_string(),
        epoch: r.lease.epoch,
        budgets: *budgets,
        worktree: worktree.to_string(),
    }])
}

/// The manual edges outside a run; every other status change comes from a run move.
fn manual_edge(state: &State, ticket: &str, to: TicketStatus) -> bool {
    use TicketStatus::*;
    let from = state.ticket_status(ticket);
    match (from, to) {
        (Draft, Ready | Cancelled) | (Ready, Draft | Cancelled) => true,
        (InReview, Done) => state
            .latest_run_of(ticket)
            .is_some_and(|r| r.status == RunStatus::Complete),
        _ => false,
    }
}

/// Moves a ticket by hand. A ticket with a live run moves through run moves instead.
pub fn ticket_move(state: &State, ticket: &str, to: TicketStatus) -> Result<Vec<Event>, RunError> {
    if state.active_run_of(ticket).is_some() {
        return Err(RunError::ActiveRunExists);
    }
    if !manual_edge(state, ticket, to) {
        return Err(RunError::IllegalStatus);
    }
    Ok(vec![Event::TicketMoved {
        ticket: ticket.to_string(),
        to,
    }])
}

#[cfg(test)]
mod tests;
