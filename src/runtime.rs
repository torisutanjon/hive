//! Runtime ops: trust check, then journal, evidence and runner composed into run operations.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use crate::agents;
use crate::collab::{
    self, Checkpoint, Checkpointed, Claim, Holding, OpRequest, Published, TakenOver,
};
use crate::commands::{self, CommandError, Outcome};
use crate::context::{self, Stage, bundle_digest, bundle_snapshot};
use crate::domain::{Author, DomainError, Project, author_line};
use crate::evidence::{self, EvidenceError, Fingerprint};
use crate::journal::Journal;
use crate::machine::RunStatus;
use crate::machine::{
    self, Approval, Caller, Event, Live, Move, RunError, RunState, State, TicketStatus,
};
use crate::security::{self, TrustContext, TrustReceipt};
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

fn cmd_err(e: CommandError) -> DomainError {
    DomainError::Context(e.to_string())
}

fn evidence_err(e: EvidenceError) -> DomainError {
    DomainError::Context(e.to_string())
}

pub(crate) fn valid_ticket(ticket: &str) -> Result<(), DomainError> {
    let ok = (1..=128).contains(&ticket.len())
        && !ticket.starts_with('.')
        && ticket
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
    ok.then_some(())
        .ok_or_else(|| DomainError::Context("invalid ticket id".into()))
}

/// The bundle as `trust` hashed it. Stages and command definitions are parsed from these
/// bytes, never from a second read of the working tree, so they match the digest.
pub(crate) struct Bundle {
    pub(crate) snapshot: Vec<(String, Vec<u8>)>,
    pub(crate) digest: String,
}

impl Bundle {
    pub(crate) fn stages(&self, env: &Env) -> Result<Vec<Stage>, DomainError> {
        context::stages_in(&self.snapshot, env.workflow)
    }

    fn def(&self, command: &str) -> Result<commands::Def, DomainError> {
        commands::load_in(&self.snapshot, command).map_err(cmd_err)
    }
}

/// First step of every op: the receipt must match this project and the current bundle.
pub(crate) fn trust(env: &Env) -> Result<Bundle, DomainError> {
    let snapshot = bundle_snapshot(env.ctx)?;
    let digest = bundle_digest(&snapshot);
    let expected = TrustContext {
        project_id: env.project_id.into(),
        bundle_hash: digest.clone(),
    };
    security::check(env.receipt, &expected).map_err(RunError::Trust)?;
    Ok(Bundle { snapshot, digest })
}

pub(crate) fn observe(env: &Env, digest: &str) -> Result<Fingerprint, DomainError> {
    evidence::fingerprint(env.app, &env.app.root, digest).map_err(evidence_err)
}

fn latest_attempt_open(run: &RunState, command: &str) -> bool {
    run.attempts
        .iter()
        .rev()
        .find(|a| a.command == command)
        .is_some_and(|a| a.finished.is_none())
}

fn view(state: &State, run: &RunState, stages: &[Stage]) -> RunView {
    let interrupted = stages
        .iter()
        .find(|s| s.id == run.stage)
        .map(|s| {
            s.gates
                .iter()
                .filter(|g| latest_attempt_open(run, &g.command))
                .map(|g| g.command.clone())
                .collect()
        })
        .unwrap_or_default();
    RunView {
        run: run.id.clone(),
        ticket: run.ticket.clone(),
        stage: run.stage.clone(),
        status: run.status,
        revision: run.revision,
        epoch: run.lease.epoch,
        ticket_status: state.ticket_status(&run.ticket),
        interrupted,
    }
}

fn view_of(state: &State, run: &str, stages: &[Stage]) -> Result<RunView, DomainError> {
    let r = state.runs.get(run).ok_or(RunError::UnknownRun)?;
    Ok(view(state, r, stages))
}

pub fn set_ticket_status(
    env: &Env,
    ticket: &str,
    to: TicketStatus,
) -> Result<TicketStatus, DomainError> {
    trust(env)?;
    valid_ticket(ticket)?;
    let state = env
        .journal
        .transact(|st| machine::ticket_move(st, ticket, to))?;
    Ok(state.ticket_status(ticket))
}

pub fn start(env: &Env, ticket: &str) -> Result<RunView, DomainError> {
    let bundle = trust(env)?;
    valid_ticket(ticket)?;
    let stages = bundle.stages(env)?;
    let first = stages.first().ok_or(DomainError::Internal)?.id.clone();
    let mut started = String::new();
    let state = env.journal.transact(|st| {
        if st.ticket_status(ticket) != TicketStatus::Ready {
            return Err(RunError::IllegalStatus);
        }
        if st.active_run_of(ticket).is_some() {
            return Err(RunError::ActiveRunExists);
        }
        let n = st.runs.values().filter(|r| r.ticket == ticket).count() + 1;
        started = format!("{ticket}-r{n}");
        Ok(vec![Event::RunStarted {
            run: started.clone(),
            ticket: ticket.into(),
            stage: first.clone(),
            workflow: bundle.digest.clone(),
            owner: env.owner.clone(),
            expires: None,
        }])
    })?;
    view_of(&state, &started, &stages)
}

/// What a shared (origin-backed) op needs on top of `Env`.
pub struct Shared<'a> {
    pub project: &'a Project,
    pub branch: &'a str,
    pub actor: &'a Author,
    pub op_id: &'a str,
}

fn local_only(run: &str) -> DomainError {
    DomainError::Context(format!(
        "run {run} in this journal is a local-only run, not the shared run of that id; nothing written"
    ))
}

/// For shared moves: the journal's `run`, if it has one, must be the one claimed on origin.
fn not_local_move(state: &State, run: &str) -> Result<(), DomainError> {
    match state.runs.get(run) {
        Some(r) if !r.shared => Err(local_only(run)),
        _ => Ok(()),
    }
}

/// A local-only run is never shown or worked on under an id origin also holds.
fn not_local_twin(env: &Env, state: &State, run: &str) -> Result<(), DomainError> {
    if not_local_move(state, run).is_ok() || !env.ctx.shared()? {
        return Ok(());
    }
    let record = format!("runs/{run}/run.md");
    if env.ctx.resolve_safe(Path::new(&record)).is_err() {
        return Ok(());
    }
    Err(local_only(run))
}

/// `start` for a shared context repo: the claim reaches origin before the local journal.
pub fn start_shared(
    env: &Env,
    sh: &Shared,
    ticket: &str,
) -> Result<Published<RunView>, DomainError> {
    let bundle = trust(env)?;
    valid_ticket(ticket)?;
    let stages = bundle.stages(env)?;
    let first = stages.first().ok_or(DomainError::Internal)?.id.clone();
    let actor = author_line(sh.actor)?;
    let local = env.journal.read()?;
    if local.ticket_status(ticket) != TicketStatus::Ready {
        return Err(RunError::IllegalStatus.into());
    }
    if local.active_run_of(ticket).is_some() {
        return Err(RunError::ActiveRunExists.into());
    }
    let request = OpRequest {
        branch: sh.branch,
        actor: sh.actor,
        op: "run.start",
        op_id: sh.op_id,
        input: &serde_json::json!({ "ticket": ticket }),
    };
    let claim = Claim {
        project_id: env.project_id,
        ticket,
        workflow: env.workflow,
        stage: &first,
        bundle_digest: &bundle.digest,
        owner: &actor,
    };
    let published = collab::publish(env.ctx, sh.project, env.receipt, request, |repo| {
        let (claimed, changes) = collab::claim(repo, &claim)?;
        // Before anything is written: the journal could not hold this run.
        not_local_move(&local, &claimed.run)?;
        Ok((claimed, changes))
    })?;
    // The local journal follows only once origin has the claim.
    published.map(|claimed| {
        let state = env
            .journal
            .transact(|st| {
                // A replay appends only what is missing.
                if st.runs.get(&claimed.run).is_some_and(|r| r.shared) {
                    return Ok(vec![]);
                }
                let shared = Event::RunShared {
                    run: claimed.run.clone(),
                };
                Ok(vec![Event::RunStarted {
                    run: claimed.run.clone(),
                    ticket: ticket.into(),
                    stage: first.clone(),
                    workflow: bundle.digest.clone(),
                    owner: env.owner.clone(),
                    expires: None,
                }, shared])
            })
            .map_err(|e| {
                DomainError::Context(format!(
                    "run {} is on origin, but the local journal refused it ({e}); replay with --op {}",
                    claimed.run, sh.op_id
                ))
            })?;
        view_of(&state, &claimed.run, &stages)
    })
}

/// The bundle, its stages and what `machine::decide` needs to see to move `run`.
fn prepare(env: &Env, run: &str) -> Result<(Vec<Stage>, Live), DomainError> {
    let bundle = trust(env)?;
    let stages = bundle.stages(env)?;
    let current = env.journal.read()?;
    let mut def_hashes = BTreeMap::new();
    let gates = current
        .runs
        .get(run)
        .and_then(|r| stages.iter().find(|s| s.id == r.stage))
        .map(|s| s.gates.as_slice())
        .unwrap_or_default();
    for g in gates {
        let def = bundle.def(&g.command)?;
        def_hashes.insert(g.command.clone(), commands::def_hash(&def));
    }
    let live = Live {
        fingerprint: observe(env, &bundle.digest)?,
        def_hashes,
        subjects: BTreeMap::new(),
        now: (env.now)(),
    };
    Ok((stages, live))
}

pub fn advance(
    env: &Env,
    run: &str,
    rev: u64,
    epoch: u64,
    mv: Move,
) -> Result<RunView, DomainError> {
    let (stages, live) = prepare(env, run)?;
    let caller = Caller {
        owner: env.owner.clone(),
        epoch,
    };
    let state = env
        .journal
        .transact(|st| machine::decide(st, &stages, run, rev, &caller, &mv, &live))?;
    view_of(&state, run, &stages)
}

/// `advance` for a shared context repo: origin records the move before the local journal.
pub fn advance_shared(
    env: &Env,
    sh: &Shared,
    run: &str,
    rev: u64,
    epoch: u64,
    mv: Move,
) -> Result<Published<RunView>, DomainError> {
    let (stages, live) = prepare(env, run)?;
    let actor = author_line(sh.actor)?;
    let caller = Caller {
        owner: env.owner.clone(),
        epoch,
    };
    // A dry run on the journal: what the move would leave is what gets published.
    let mut after = env.journal.read()?;
    not_local_move(&after, run)?;
    for event in machine::decide(&after, &stages, run, rev, &caller, &mv, &live)? {
        after.apply(&event)?;
    }
    let r = after.runs.get(run).ok_or(RunError::UnknownRun)?;
    let request = OpRequest {
        branch: sh.branch,
        actor: sh.actor,
        op: "run.advance",
        op_id: sh.op_id,
        input: &serde_json::json!({
            "run": run, "rev": rev, "epoch": epoch, "stage": r.stage, "status": r.status,
        }),
    };
    let checkpoint = Checkpoint {
        run,
        actor: &actor,
        epoch,
        rev,
        stage: &r.stage,
        revision: r.revision,
        status: r.status,
    };
    let published = collab::publish(env.ctx, sh.project, env.receipt, request, |repo| {
        collab::checkpoint(repo, &checkpoint)
    })?;
    published.map(|done: Checkpointed| {
        let state = env
            .journal
            .transact(|st| {
                // A replay appends only what is missing.
                if st
                    .runs
                    .get(run)
                    .is_some_and(|r| r.revision >= done.revision)
                {
                    return Ok(vec![]);
                }
                machine::decide(st, &stages, run, rev, &caller, &mv, &live)
            })
            .map_err(|e| {
                DomainError::Context(format!(
                    "run {run} moved on origin, but the local journal refused it ({e}); replay with --op {}",
                    sh.op_id
                ))
            })?;
        view_of(&state, run, &stages)
    })
}

/// Who holds `run`: on origin's tip when shared, else in the journal.
pub fn holding(env: &Env, sh: Option<&Shared>, run: &str) -> Result<Holding, DomainError> {
    trust(env)?;
    if let Some(sh) = sh {
        not_local_move(&env.journal.read()?, run)?;
        let actor = author_line(sh.actor)?;
        return collab::holding(env.ctx, sh.branch, run, &actor, sh.op_id);
    }
    let state = env.journal.read()?;
    let r = state.runs.get(run).ok_or(RunError::UnknownRun)?;
    if !matches!(r.status, RunStatus::Active | RunStatus::Blocked) {
        return Err(RunError::NotActive.into());
    }
    Ok(if r.lease.owner == env.owner {
        Holding::Mine
    } else {
        Holding::Other {
            ticket: r.ticket.clone(),
            owner: r.lease.owner.clone(),
        }
    })
}

/// A no-op for the holder; any other owner takes the run over with a bumped epoch, and only
/// from the `holder` it confirmed.
pub fn claim(env: &Env, run: &str, holder: Option<&str>) -> Result<RunView, DomainError> {
    let bundle = trust(env)?;
    let stages = bundle.stages(env)?;
    let state = env.journal.transact(|st| {
        if prior_child_alive(st, run, &env.owner) {
            return Err(RunError::ChildAlive);
        }
        let current = st.runs.get(run).map(|r| r.lease.owner.as_str());
        if current.is_some_and(|owner| owner != env.owner && Some(owner) != holder) {
            return Err(RunError::HolderChanged);
        }
        machine::take_lease(st, run, &env.owner)
    })?;
    view_of(&state, run, &stages)
}

/// `claim` on origin, then the journal imports the run as origin holds it.
pub fn claim_shared(
    env: &Env,
    sh: &Shared,
    run: &str,
    holder: Option<&str>,
) -> Result<Published<TakenOver>, DomainError> {
    trust(env)?;
    let actor = author_line(sh.actor)?;
    let local = env.journal.read()?;
    not_local_move(&local, run)?;
    if prior_child_alive(&local, run, &env.owner) {
        return Err(RunError::ChildAlive.into());
    }
    let request = OpRequest {
        branch: sh.branch,
        actor: sh.actor,
        op: "run.takeover",
        op_id: sh.op_id,
        input: &serde_json::json!({ "run": run, "holder": holder }),
    };
    let published = collab::publish(env.ctx, sh.project, env.receipt, request, |repo| {
        collab::take_over(repo, run, &actor, holder)
    })?;
    published.map(|taken| {
        // The clone is at origin's tip after the publish.
        let r = collab::live_run(env.ctx, run)?;
        if r.owner != actor {
            return Err(DomainError::Context(format!(
                "run {run} changed hands again; rerun claim"
            )));
        }
        env.journal.transact(|st| {
            let current = st.runs.get(run).is_some_and(|c| {
                c.shared
                    && c.lease.owner == env.owner
                    && (c.lease.epoch, c.revision) == (r.epoch, r.revision)
            });
            if current {
                return Ok(vec![]);
            }
            Ok(vec![Event::RunImported {
                run: run.into(),
                ticket: r.ticket.clone(),
                stage: r.current_stage.clone(),
                workflow: r.bundle_digest.clone(),
                status: r.status,
                revision: r.revision,
                owner: env.owner.clone(),
                epoch: r.epoch,
            }])
        })?;
        Ok(taken)
    })
}

/// A takeover never kills the prior owner's dispatch group; it refuses while that group lives.
fn prior_child_alive(state: &State, run: &str, owner: &str) -> bool {
    state.runs.get(run).is_some_and(|r| {
        r.lease.owner != owner
            && r.loop_state
                .as_ref()
                .and_then(|ls| ls.open())
                .and_then(|d| d.pgid)
                .is_some_and(agents::group_alive)
    })
}

pub fn block(env: &Env, run: &str, rev: u64, epoch: u64) -> Result<RunView, DomainError> {
    advance(env, run, rev, epoch, Move::Block)
}

pub fn unblock(env: &Env, run: &str, rev: u64, epoch: u64) -> Result<RunView, DomainError> {
    advance(env, run, rev, epoch, Move::Unblock)
}

pub fn abandon(env: &Env, run: &str, rev: u64, epoch: u64) -> Result<RunView, DomainError> {
    advance(env, run, rev, epoch, Move::Abandon)
}

pub fn verify(
    env: &Env,
    run: &str,
    epoch: u64,
    command: &str,
    cancel: &AtomicBool,
) -> Result<AttemptView, DomainError> {
    verify_within(env, run, epoch, command, cancel, Duration::MAX)
}

/// `verify` with the command's timeout also capped at `cap`.
pub(crate) fn verify_within(
    env: &Env,
    run: &str,
    epoch: u64,
    command: &str,
    cancel: &AtomicBool,
    cap: Duration,
) -> Result<AttemptView, DomainError> {
    let bundle = trust(env)?;
    let stages = bundle.stages(env)?;
    let current = env.journal.read()?;
    not_local_twin(env, &current, run)?;
    let r = current.runs.get(run).ok_or(RunError::UnknownRun)?;
    if bundle.digest != r.workflow {
        return Err(RunError::WorkflowChanged.into());
    }
    let rev = r.revision;
    let stage = stages
        .iter()
        .find(|s| s.id == r.stage)
        .ok_or(RunError::Corrupt)?;
    if !stage.gates.iter().any(|g| g.command == command) {
        let name: String = command.chars().filter(|c| !c.is_control()).collect();
        return Err(DomainError::Context(format!(
            "stage {} has no gate for command {name}; add it under gates in \
             workflows/{}/workflow.yaml, define commands/{name}.yaml, then run hive setup",
            stage.id, env.workflow
        )));
    }
    let def = bundle.def(command)?;
    let mut prepared = commands::prepare(def, &stage.id, &env.app.root).map_err(cmd_err)?;
    prepared.timeout = prepared.timeout.min(cap);
    let pre = observe(env, &bundle.digest)?;
    let caller = Caller {
        owner: env.owner.clone(),
        epoch,
    };
    // The intent is durable before anything is spawned.
    let started = env.journal.transact(|st| {
        machine::start_attempt(st, run, &caller, rev, command, &prepared.def_hash)
    })?;
    // The transaction applied our event last, so the newest attempt is ours.
    let attempt = started
        .runs
        .get(run)
        .and_then(|r| r.attempts.len().checked_sub(1))
        .ok_or(RunError::Corrupt)? as u64;
    let result = commands::execute(&prepared, cancel);
    let post = observe(env, &bundle_digest(&bundle_snapshot(env.ctx)?))?;
    let outcome = if post == pre {
        result.outcome
    } else {
        Outcome::Stale
    };
    let state = env.journal.transact(|_| {
        Ok(vec![Event::AttemptFinished {
            run: run.into(),
            attempt,
            command: command.into(),
            epoch,
            outcome: outcome.clone(),
            post: post.clone(),
        }])
    })?;
    // A holder fenced out meanwhile has its result dropped by the journal.
    let fenced = state.runs.get(run).is_none_or(|r| r.lease.epoch != epoch);
    Ok(AttemptView {
        command: command.into(),
        outcome: if fenced { Outcome::Stale } else { outcome },
        def_hash: prepared.def_hash,
        truncated: result.truncated,
    })
}

pub fn approve(env: &Env, run: &str, rev: u64) -> Result<(), DomainError> {
    let bundle = trust(env)?;
    let stages = bundle.stages(env)?;
    not_local_twin(env, &env.journal.read()?, run)?;
    env.journal.transact(|st| {
        let r = st.runs.get(run).ok_or(RunError::UnknownRun)?;
        if r.status != RunStatus::Active {
            return Err(RunError::NotActive);
        }
        if rev != r.revision {
            return Err(RunError::StaleRevision {
                current: r.revision,
            });
        }
        if bundle.digest != r.workflow {
            return Err(RunError::WorkflowChanged);
        }
        let stage = stages
            .iter()
            .find(|s| s.id == r.stage)
            .ok_or(RunError::Corrupt)?;
        if !stage.approval {
            return Err(RunError::IllegalMove);
        }
        Ok(vec![Event::Approved {
            run: run.into(),
            approval: Approval {
                stage: stage.id.clone(),
                revision: r.revision,
                workflow: r.workflow.clone(),
                subject: None,
            },
        }])
    })?;
    Ok(())
}

/// The ticket's live run, else its most recent one.
pub fn status(env: &Env, ticket: &str) -> Result<RunView, DomainError> {
    let bundle = trust(env)?;
    valid_ticket(ticket)?;
    let stages = bundle.stages(env)?;
    let state = env.journal.read()?;
    let run = state
        .active_run_of(ticket)
        .or_else(|| state.latest_run_of(ticket));
    let run = run.ok_or(RunError::UnknownRun)?;
    not_local_twin(env, &state, &run.id)?;
    Ok(view(&state, run, &stages))
}

#[cfg(test)]
pub(crate) mod tests;
