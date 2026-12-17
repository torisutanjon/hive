//! Per-project hook state under the state dir: invocation log and dedup claims.

use std::fs::OpenOptions;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use super::{Evaluation, HookDecision, HookError, HookEvent};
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
    let line = serde_json::json!({
        "v": 1,
        "adapter": event.adapter,
        "event": event.event,
        "tool": event.action.tool,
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
