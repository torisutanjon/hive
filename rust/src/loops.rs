//! The bounded planner → executor → verifier loop inside the run's current stage (HIVE-029).
#![allow(dead_code)] // wired by the CLI in HIVE-030

#[cfg(test)]
mod tests;

use std::collections::BTreeSet;
use std::fs::{File, TryLockError};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use rustix::io::{FdFlags, fcntl_setfd};

use crate::agents::{self, AgentReply, AgentRequest, Bindings, FailureClass, Role, Verdict};
use crate::commands::{self, Outcome, Prepared};
use crate::context::{self, LoopPolicy, OnExhaustion, Stage};
use crate::domain::{self, DomainError};
use crate::machine::{self, Caller, Event, Limit, LoopState, RunError, State, StopReason};
use crate::runtime::{self, Env};

#[derive(Debug, Clone, PartialEq)]
pub struct LoopView {
    pub run: String,
    pub iterations: u32,
    pub invocations: u64,
    pub active_ms: u64,
    pub streak: u32,
    pub stopped: Option<StopReason>,
}

struct Driver<'a> {
    env: &'a Env<'a>,
    run: &'a str,
    caller: Caller,
    cancel: &'a AtomicBool,
    stage: &'a Stage,
    roles: [(Role, Option<Prepared>); 3],
    budgets: LoopPolicy,
    digest: &'a str,
    last: Instant,
}

struct Dispatched {
    inv: u64,
    outcome: Outcome,
    reply: Option<AgentReply>,
    by_budget: bool,
}

#[derive(Debug, PartialEq)]
enum Step {
    Continue,
    Fail(FailureClass, Vec<String>),
    Stop(StopReason),
}

impl Driver<'_> {
    fn record(&self, events: Vec<Event>) -> Result<State, DomainError> {
        Ok(self.env.journal.transact(|st| {
            let now = (self.env.now)();
            machine::loop_guard(st, self.run, &self.caller, now)?;
            // A run may outlast one lease, so every record extends it.
            let mut events = events;
            events.push(Event::LeaseRenewed {
                run: self.run.into(),
                expires: now + machine::LEASE_TTL,
            });
            Ok(events)
        })?)
    }

    /// ms since the last elapsed-carrying record; resets `last`.
    fn tick(&mut self) -> u64 {
        let now = Instant::now();
        let ms = now.duration_since(self.last).as_millis() as u64;
        self.last = now;
        ms
    }

    fn remaining_ms(&self, ls: &LoopState) -> u64 {
        let used = ls
            .active_ms
            .saturating_add(self.last.elapsed().as_millis() as u64);
        self.budgets
            .max_duration_seconds
            .saturating_mul(1000)
            .saturating_sub(used)
    }

    fn exhausted(&self, limit: Limit) -> StopReason {
        StopReason::Exhausted {
            limit,
            action: self.budgets.on_exhaustion,
        }
    }

    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::SeqCst)
    }

    /// The allowance that forbids one more dispatch, if any.
    fn spent(&self, ls: &LoopState) -> Option<Limit> {
        if ls.invocations() >= u64::from(self.budgets.max_agent_invocations) {
            return Some(Limit::MaxAgentInvocations);
        }
        (self.remaining_ms(ls) == 0).then_some(Limit::MaxDurationSeconds)
    }

    fn stop(&mut self, reason: StopReason) -> Result<LoopView, DomainError> {
        let event = Event::LoopStopped {
            run: self.run.into(),
            epoch: self.caller.epoch,
            reason,
            elapsed_ms: self.tick(),
        };
        let state = self.record(vec![event])?;
        Ok(view(self.run, &loop_of(&state, self.run)?))
    }

    fn dispatch(
        &mut self,
        ls: &LoopState,
        role: Role,
        iteration: u32,
        gates: &[String],
    ) -> Result<Dispatched, DomainError> {
        let mut binding = self
            .roles
            .iter()
            .find(|(r, _)| *r == role)
            .and_then(|(_, p)| p.clone())
            .ok_or(DomainError::Internal)?;
        let inv = ls.invocations();
        self.record(vec![Event::DispatchIntent {
            run: self.run.into(),
            epoch: self.caller.epoch,
            inv,
            role,
            iteration,
            binding_hash: binding.def_hash.clone(),
        }])?;
        let request = AgentRequest {
            schema_version: 1,
            run: self.run,
            role,
            iteration,
            stage: &self.stage.id,
            failing_gates: gates,
        };
        binding.stdin = Some(serde_json::to_vec(&request).map_err(|_| DomainError::Internal)?);
        let remaining = Duration::from_millis(self.remaining_ms(ls));
        let by_budget = remaining < binding.timeout;
        binding.timeout = binding.timeout.min(remaining);
        let result = commands::execute_with(&binding, self.cancel, &mut |pgid| {
            let launched = Event::DispatchLaunched {
                run: self.run.into(),
                epoch: self.caller.epoch,
                inv,
                pgid,
            };
            self.record(vec![launched]).is_ok()
        });
        let declared: Vec<&str> = self
            .stage
            .gates
            .iter()
            .map(|g| g.command.as_str())
            .collect();
        let reply = (result.outcome == Outcome::Passed)
            .then(|| agents::parse_reply(&result.stdout, &declared))
            .flatten();
        Ok(Dispatched {
            inv,
            outcome: result.outcome,
            reply,
            by_budget,
        })
    }

    fn finish(
        &mut self,
        d: &Dispatched,
        class: Option<FailureClass>,
        gates: Vec<String>,
        fingerprint: Option<String>,
        stop: Option<StopReason>,
    ) -> Result<State, DomainError> {
        let finished = Event::DispatchFinished {
            run: self.run.into(),
            epoch: self.caller.epoch,
            inv: d.inv,
            outcome: d.outcome.clone(),
            class,
            failing_gates: gates,
            elapsed_ms: self.tick(),
            fingerprint,
        };
        // One transaction: a kill must not keep a deciding finish and lose its stop.
        let mut events = vec![finished];
        events.extend(stop.map(|reason| Event::LoopStopped {
            run: self.run.into(),
            epoch: self.caller.epoch,
            reason,
            elapsed_ms: 0,
        }));
        self.record(events)
    }

    /// Runs iterations until a stop is recorded.
    fn drive(&mut self, mut ls: LoopState) -> Result<LoopView, DomainError> {
        // A resumed unresolved dispatch is never replayed.
        if let Some(d) = ls.open() {
            let (inv, pgid) = (d.inv, d.pgid);
            if pgid.is_some_and(agents::group_alive) {
                return Err(RunError::ChildAlive.into());
            }
            return self.stop(StopReason::Unresolved { inv });
        }
        loop {
            // A resume continues an iteration whose planner or executor already finished.
            let done = match ls.dispatches.last().map(|d| d.role) {
                Some(Role::Planner) => 1,
                Some(Role::Executor) => 2,
                _ => 0,
            };
            if done == 0 && ls.iterations >= self.budgets.max_iterations {
                let reason = self.exhausted(Limit::MaxIterations);
                return self.stop(reason);
            }
            let iteration = ls.iterations + u32::from(done == 0);
            let previous = last_failing_gates(&ls);
            for role in [Role::Planner, Role::Executor].into_iter().skip(done) {
                if self.cancelled() {
                    return self.stop(StopReason::Cancelled);
                }
                if let Some(limit) = self.spent(&ls) {
                    let reason = self.exhausted(limit);
                    return self.stop(reason);
                }
                let d = self.dispatch(&ls, role, iteration, &previous)?;
                let (class, reason) = match classify(role, &d) {
                    Step::Continue => (None, None),
                    Step::Fail(class, _) => (Some(class), Some(StopReason::Failure { class })),
                    Step::Stop(reason) => (failure_class(&reason), Some(reason)),
                };
                let stopping = reason.is_some();
                let state = self.finish(&d, class, Vec::new(), None, reason)?;
                ls = loop_of(&state, self.run)?;
                if stopping {
                    return Ok(view(self.run, &ls));
                }
            }

            if self.cancelled() {
                return self.stop(StopReason::Cancelled);
            }
            let mut failed = Vec::new();
            for gate in &self.stage.gates {
                let left = self.remaining_ms(&ls);
                if left == 0 {
                    let reason = self.exhausted(Limit::MaxDurationSeconds);
                    return self.stop(reason);
                }
                let attempt = runtime::verify_within(
                    self.env,
                    self.run,
                    self.caller.epoch,
                    &gate.command,
                    self.cancel,
                    Duration::from_millis(left),
                )?;
                if attempt.outcome == Outcome::Cancelled {
                    return self.stop(StopReason::Cancelled);
                }
                if attempt.outcome == Outcome::TimedOut && self.remaining_ms(&ls) == 0 {
                    let reason = self.exhausted(Limit::MaxDurationSeconds);
                    return self.stop(reason);
                }
                if !attempt.outcome.satisfies(gate.expect) {
                    failed.push(gate.command.clone());
                }
            }

            if self.cancelled() {
                return self.stop(StopReason::Cancelled);
            }
            if let Some(limit) = self.spent(&ls) {
                let reason = self.exhausted(limit);
                return self.stop(reason);
            }
            let d = self.dispatch(&ls, Role::Verifier, iteration, &failed)?;
            let step = classify(Role::Verifier, &d);
            let reply_ids = d.reply.iter().flat_map(|r| &r.failing_gates);
            let ids: Vec<String> = failed
                .iter()
                .chain(reply_ids)
                .cloned()
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect();
            let class = match step {
                Step::Stop(reason) => {
                    let class = failure_class(&reason);
                    let state = self.finish(&d, class, ids, None, Some(reason))?;
                    return Ok(view(self.run, &loop_of(&state, self.run)?));
                }
                Step::Continue if failed.is_empty() => {
                    let state = self.finish(&d, None, ids, None, Some(StopReason::Succeeded))?;
                    return Ok(view(self.run, &loop_of(&state, self.run)?));
                }
                Step::Continue => FailureClass::GateFailed,
                Step::Fail(class, _) => class,
            };
            let tree = runtime::observe(self.env, self.digest)?.tree;
            let fp = loop_fingerprint(&tree, &ids, class);
            let streak = match ls.last_fingerprint.as_ref() == Some(&fp) {
                true => ls.streak.saturating_add(1),
                false => 1,
            };
            let stop = (streak >= self.budgets.no_progress_limit)
                .then(|| self.exhausted(Limit::NoProgressLimit));
            let stopping = stop.is_some();
            let state = self.finish(&d, Some(class), ids, Some(fp), stop)?;
            ls = loop_of(&state, self.run)?;
            if stopping {
                return Ok(view(self.run, &ls));
            }
        }
    }
}

/// What the previous iteration's verifier recorded; survives a resume.
fn last_failing_gates(ls: &LoopState) -> Vec<String> {
    ls.dispatches
        .iter()
        .rev()
        .find(|d| d.role == Role::Verifier)
        .and_then(|d| d.finished.as_ref())
        .map(|f| f.failing_gates.clone())
        .unwrap_or_default()
}

/// sha256("hive-loop-fp-v1\0" + tree + "\0" + each sorted deduplicated id + "\0" + "\0" + class.name())
pub fn loop_fingerprint(tree: &str, gates: &[String], class: FailureClass) -> String {
    let ids: BTreeSet<&str> = gates.iter().map(String::as_str).collect();
    let mut bytes = format!("hive-loop-fp-v1\0{tree}\0").into_bytes();
    for id in ids {
        bytes.extend_from_slice(id.as_bytes());
        bytes.push(0);
    }
    bytes.push(0);
    bytes.extend_from_slice(class.name().as_bytes());
    domain::sha256(&bytes)
}

fn failure_class(reason: &StopReason) -> Option<FailureClass> {
    match reason {
        StopReason::Failure { class } => Some(*class),
        _ => None,
    }
}

/// Pure: what a finished dispatch means for the loop.
fn classify(role: Role, d: &Dispatched) -> Step {
    let ambiguous = Step::Stop(StopReason::Failure {
        class: FailureClass::Ambiguous,
    });
    if d.outcome == Outcome::Cancelled {
        return Step::Stop(StopReason::Cancelled);
    }
    if d.outcome == Outcome::SpawnFailed {
        return Step::Stop(StopReason::Failure {
            class: FailureClass::AdapterUnavailable,
        });
    }
    if d.outcome == Outcome::TimedOut && d.by_budget {
        return Step::Stop(StopReason::Exhausted {
            limit: Limit::MaxDurationSeconds,
            action: OnExhaustion::RequireHuman,
        });
    }
    let Some(reply) = d.reply.as_ref().filter(|_| d.outcome == Outcome::Passed) else {
        return ambiguous;
    };
    if let Some(class) = reply.class.filter(|c| !c.retry()) {
        return Step::Stop(StopReason::Failure { class });
    }
    match (reply.verdict, role) {
        (Verdict::Pass, _) => Step::Continue,
        (Verdict::Fail, Role::Verifier) => {
            let default = if reply.failing_gates.is_empty() {
                FailureClass::VerifierRejected
            } else {
                FailureClass::GateFailed
            };
            Step::Fail(reply.class.unwrap_or(default), reply.failing_gates.clone())
        }
        (Verdict::Fail, _) => ambiguous,
    }
}

fn loop_of(state: &State, run: &str) -> Result<LoopState, RunError> {
    state
        .runs
        .get(run)
        .and_then(|r| r.loop_state.clone())
        .ok_or(RunError::Corrupt)
}

fn view(run: &str, ls: &LoopState) -> LoopView {
    LoopView {
        run: run.into(),
        iterations: ls.iterations,
        invocations: ls.invocations(),
        active_ms: ls.active_ms,
        streak: ls.streak,
        stopped: ls.stopped.clone(),
    }
}

/// Exclusive flock on the app root itself, so every state dir sees it. The descriptor is
/// inheritable: a spawned child keeps the tree locked even if hive dies before recording it.
fn lock_tree(root: &Path) -> Result<File, DomainError> {
    let dir = File::open(root).map_err(|_| DomainError::Internal)?;
    match dir.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => return Err(RunError::WorktreeBusy.into()),
        Err(TryLockError::Error(_)) => return Err(DomainError::Internal),
    }
    fcntl_setfd(&dir, FdFlags::empty()).map_err(|_| DomainError::Internal)?;
    Ok(dir)
}

/// Unlocks on return, so a child spawned meanwhile by another thread cannot keep the tree
/// locked. Drop does not run if hive dies, so an orphan still holds the lock then.
struct TreeLock(File);

impl Drop for TreeLock {
    fn drop(&mut self) {
        // Failure leaves the lock to the descriptor's close.
        let _ = self.0.unlock();
    }
}

pub fn run_loop(
    env: &Env,
    bindings: &Bindings,
    run: &str,
    epoch: u64,
    cancel: &AtomicBool,
) -> Result<LoopView, DomainError> {
    let bundle = runtime::trust(env)?;
    let stages = bundle.stages(env)?;
    let cfg = context::loop_config_in(&bundle.snapshot, env.workflow)?;
    let state = env.journal.read()?;
    let r = state.runs.get(run).ok_or(RunError::UnknownRun)?;
    if bundle.digest != r.workflow {
        return Err(RunError::WorkflowChanged.into());
    }
    let stage = stages
        .iter()
        .find(|s| s.id == r.stage)
        .ok_or(RunError::Corrupt)?;
    let prepare = |role| {
        bindings
            .prepare(cfg.roles.adapter(role), &env.app.root)
            .map(|p| (role, p))
            .map_err(|e| DomainError::Context(e.to_string()))
    };
    let roles = [
        prepare(Role::Planner)?,
        prepare(Role::Executor)?,
        prepare(Role::Verifier)?,
    ];
    let root = env
        .app
        .root
        .canonicalize()
        .map_err(|_| DomainError::Internal)?;
    let worktree = domain::sha256(root.as_os_str().as_bytes());
    let caller = Caller {
        owner: env.owner.clone(),
        epoch,
    };
    // Held until return. A stopped loop mutates nothing, so it needs no lock.
    let stopped = r.loop_state.as_ref().is_some_and(|l| l.stopped.is_some());
    let _lock = (!stopped)
        .then(|| lock_tree(&root).map(TreeLock))
        .transpose()?;
    let state = env.journal.transact(|st| {
        machine::loop_admit(st, run, &caller, (env.now)(), &cfg.budgets, &worktree)
    })?;
    let ls = loop_of(&state, run)?;
    if ls.stopped.is_some() {
        return Ok(view(run, &ls));
    }
    let mut driver = Driver {
        env,
        run,
        caller,
        cancel,
        stage,
        roles,
        budgets: ls.budgets,
        digest: &bundle.digest,
        last: Instant::now(),
    };
    if driver.roles.iter().any(|(_, p)| p.is_none()) {
        return driver.stop(StopReason::Failure {
            class: FailureClass::AdapterUnavailable,
        });
    }
    driver.drive(ls)
}
