//! The bounded planner → executor → verifier loop inside the run's current stage (HIVE-029).
#![allow(dead_code)] // wired by the CLI in HIVE-030

#[cfg(test)]
mod tests;

use std::sync::atomic::AtomicBool;

use crate::agents::{Bindings, Role};
use crate::context;
use crate::domain::DomainError;
use crate::machine::{RunError, StopReason};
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
    if !stages.iter().any(|s| s.id == r.stage) {
        return Err(RunError::Corrupt.into());
    }
    for role in [Role::Planner, Role::Executor, Role::Verifier] {
        bindings
            .prepare(cfg.roles.adapter(role), &env.app.root)
            .map_err(|e| DomainError::Context(e.to_string()))?;
    }
    // Dispatch is HIVE-029 G2.
    let _ = (epoch, cancel);
    Err(DomainError::Internal)
}
