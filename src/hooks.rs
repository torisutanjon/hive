//! Provider hook dispatch: payload to `HookEvent`, policy handlers to `HookDecision`.

pub mod attach;
mod guard;
mod matrix;
mod state;
#[cfg(test)]
mod tests;

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::commands::{self, Outcome, valid_id};
use crate::config;
use crate::context::{self, bundle_digest};
use crate::domain::DomainError;
use crate::security::{self, TrustContext, TrustReceipt};
use crate::storage::ContextRepo;

pub use state::DEDUP_WAIT;

pub const MAX_PAYLOAD: usize = 1 << 20;

/// Provider hook event names a policy may filter on.
const EVENTS: [&str; 12] = [
    "PreToolUse",
    "PostToolUse",
    "PostToolUseFailure",
    "PermissionRequest",
    "UserPromptSubmit",
    "Stop",
    "SubagentStart",
    "SubagentStop",
    "SessionStart",
    "SessionEnd",
    "Notification",
    "PreCompact",
];

#[derive(Debug, thiserror::Error)]
pub enum HookError {
    #[error("unknown hook adapter")]
    UnknownAdapter,
    #[error("hook payload is too large")]
    TooLarge,
    #[error("hook payload is not valid")]
    BadPayload,
    #[error("hooks/policy.yaml is not valid")]
    BadPolicy,
    #[error("hook state is unavailable")]
    State,
}

impl From<HookError> for DomainError {
    fn from(error: HookError) -> Self {
        DomainError::Context(error.to_string())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Adapter {
    Claude,
    Codex,
}

impl Adapter {
    pub fn parse(s: &str) -> Result<Self, HookError> {
        match s {
            "claude" | "claude-code" => Ok(Self::Claude),
            "codex" => Ok(Self::Codex),
            _ => Err(HookError::UnknownAdapter),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Write,
    Shell,
    Read,
    Other,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Action {
    pub kind: Kind,
    pub tool: String,
    pub paths: Vec<String>,
    pub command: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct HookEvent {
    pub v: u32,
    pub adapter: Adapter,
    pub session_id: String,
    pub tool_use_id: Option<String>,
    pub event: String,
    pub agent_type: Option<String>,
    pub cwd: Option<String>,
    pub action: Action,
}

/// Unknown provider fields are allowed.
#[derive(Deserialize)]
struct Payload {
    #[serde(default)]
    session_id: String,
    tool_use_id: Option<String>,
    #[serde(default)]
    hook_event_name: String,
    agent_type: Option<String>,
    cwd: Option<String>,
    tool_name: Option<String>,
    #[serde(default)]
    tool_input: serde_json::Value,
}

pub fn parse(adapter: Adapter, payload: &[u8]) -> Result<HookEvent, HookError> {
    if payload.len() > MAX_PAYLOAD {
        return Err(HookError::TooLarge);
    }
    // serde would also fill the struct positionally from a JSON array.
    if !payload.trim_ascii_start().starts_with(b"{") {
        return Err(HookError::BadPayload);
    }
    let p: Payload = serde_json::from_slice(payload).map_err(|_| HookError::BadPayload)?;
    let action = normalize(
        adapter,
        p.tool_name.as_deref(),
        &p.tool_input,
        p.cwd.as_deref(),
    );
    Ok(HookEvent {
        v: 1,
        adapter,
        session_id: p.session_id,
        tool_use_id: p.tool_use_id,
        event: p.hook_event_name,
        agent_type: p.agent_type,
        cwd: p.cwd,
        action,
    })
}

fn normalize(
    adapter: Adapter,
    tool: Option<&str>,
    input: &serde_json::Value,
    cwd: Option<&str>,
) -> Action {
    let text = |key: &str| input[key].as_str().map(str::to_owned);
    let one = |key: &str| text(key).into_iter().collect::<Vec<_>>();
    let (kind, paths) = match (adapter, tool) {
        (Adapter::Claude, Some("Edit" | "Write" | "MultiEdit")) => (Kind::Write, one("file_path")),
        (Adapter::Claude, Some("NotebookEdit")) => (Kind::Write, one("notebook_path")),
        (Adapter::Claude, Some("Read")) => (Kind::Read, one("file_path")),
        (Adapter::Claude, Some("Bash" | "PowerShell" | "Monitor"))
        | (Adapter::Codex, Some("Bash")) => (Kind::Shell, vec![]),
        (Adapter::Codex, Some("apply_patch")) => (
            Kind::Write,
            patch_paths(input["command"].as_str().unwrap_or_default()),
        ),
        _ => (Kind::Other, vec![]),
    };
    Action {
        kind,
        tool: tool.unwrap_or_default().to_owned(),
        paths: paths.iter().map(|p| rel(cwd, p)).collect(),
        command: text("command").filter(|_| kind == Kind::Shell),
    }
}

fn patch_paths(patch: &str) -> Vec<String> {
    const MARKERS: [&str; 4] = [
        "*** Add File: ",
        "*** Update File: ",
        "*** Delete File: ",
        "*** Move to: ",
    ];
    patch
        .lines()
        .filter_map(|line| MARKERS.iter().find_map(|m| line.strip_prefix(m)))
        .map(str::to_owned)
        .collect()
}

/// Lexical only.
fn rel(cwd: Option<&str>, path: &str) -> String {
    cwd.and_then(|cwd| Path::new(path).strip_prefix(cwd).ok())
        .and_then(Path::to_str)
        .unwrap_or(path)
        .to_owned()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Failure {
    NoTrust,
    Timeout,
    Exec,
    Malformed,
}

impl Failure {
    pub fn label(self) -> &'static str {
        match self {
            Self::NoTrust => "trust receipt required",
            Self::Timeout => "timed out",
            Self::Exec => "execution failed",
            Self::Malformed => "malformed output",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Gap {
    pub handler: String,
    pub failure: Failure,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "decision", rename_all = "lowercase")]
pub enum HookDecision {
    Allow,
    Deny { reason: String },
    Observe { gaps: Vec<Gap> },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Evaluation {
    pub decision: HookDecision,
    pub invoked: Vec<String>,
}

pub struct Reply {
    pub exit: u8,
    pub stdout: String,
    pub stderr: String,
}

pub fn reply(d: &HookDecision) -> Reply {
    let (exit, stdout, stderr) = match d {
        HookDecision::Allow => (0, String::new(), String::new()),
        HookDecision::Deny { reason } => (2, String::new(), format!("{reason}\n")),
        HookDecision::Observe { gaps } => {
            let list: Vec<String> = gaps
                .iter()
                .map(|g| format!("{}: {}", g.handler, g.failure.label()))
                .collect();
            let message = format!("Hive: enforcement gap: {}", list.join("; "));
            let json = serde_json::json!({ "systemMessage": message });
            (0, format!("{json}\n"), String::new())
        }
    };
    Reply {
        exit,
        stdout,
        stderr,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Strict,
    Advisory,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Builtin {
    GuardTool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Handler {
    pub id: String,
    pub builtin: Option<Builtin>,
    pub command: Option<String>,
    #[serde(default)]
    pub events: Vec<String>,
    pub blocking: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    pub version: u32,
    pub mode: Mode,
    #[serde(default)]
    pub hands: Vec<String>,
    pub handlers: Vec<Handler>,
}

pub fn load_policy(snapshot: &[(String, Vec<u8>)]) -> Result<Policy, HookError> {
    let Ok(bytes) = context::snapshot_file(snapshot, "hooks/policy.yaml") else {
        return Ok(default_policy());
    };
    let text = std::str::from_utf8(bytes).map_err(|_| HookError::BadPolicy)?;
    let policy: Policy =
        serde_saphyr::with_deserializer_from_str_with_options(text, config::yaml_options(), |de| {
            Policy::deserialize(de)
        })
        .map_err(|_| HookError::BadPolicy)?;
    let mut ids = HashSet::new();
    let handlers_ok = policy.handlers.iter().all(|h| {
        valid_id(&h.id)
            && ids.insert(h.id.as_str())
            && h.builtin.is_some() != h.command.is_some()
            && h.command.as_deref().is_none_or(valid_id)
            && h.events.iter().all(|e| EVENTS.contains(&e.as_str()))
    });
    if policy.version != 1 || !handlers_ok {
        return Err(HookError::BadPolicy);
    }
    Ok(policy)
}

fn default_policy() -> Policy {
    Policy {
        version: 1,
        mode: Mode::Strict,
        hands: vec![],
        handlers: vec![Handler {
            id: "guard".into(),
            builtin: Some(Builtin::GuardTool),
            command: None,
            events: vec![],
            blocking: true,
        }],
    }
}

pub struct Site {
    pub ctx: ContextRepo,
    pub ctx_root: PathBuf,
    pub app_root: PathBuf,
    pub project_id: Option<String>,
}

pub struct Inputs<'a> {
    pub adapter: Adapter,
    pub payload: &'a [u8],
    pub site: Result<Site, DomainError>,
    pub receipt: Option<&'a TrustReceipt>,
    pub state_dir: Result<PathBuf, DomainError>,
    /// `HIVE_HOOK_ORIGIN`: set by Hive for the children of its handlers.
    pub origin: Option<String>,
    pub dedup_wait: Duration,
}

pub fn dispatch(i: Inputs) -> Result<Evaluation, DomainError> {
    let event = parse(i.adapter, i.payload)?;
    let state_dir = i.state_dir?;
    // A Hive-launched handler does not re-enter policy.
    if state::origin_is_live(&state_dir, i.origin.as_deref()) {
        return Ok(Evaluation {
            decision: HookDecision::Allow,
            invoked: vec![],
        });
    }
    let site = i.site?;
    let snapshot = context::bundle_snapshot(&site.ctx)?;
    let policy = load_policy(&snapshot)?;
    let hooks_dir = state::hooks_dir(
        &state_dir,
        &state::project_key(site.project_id.as_deref(), &site.ctx_root),
        &[&site.ctx_root, &site.app_root],
    )?;
    state::prune(&hooks_dir, &state::origins_dir(&state_dir));
    let claimed = match state::dedup_key(&event) {
        None => None,
        Some(key) => match state::claim(&hooks_dir, &key, i.dedup_wait)? {
            state::Claim::First(claimed) => Some(claimed),
            state::Claim::Done(eval) => return Ok(eval),
            state::Claim::Abandoned => return Ok(abandoned(policy.mode)),
        },
    };
    let origin = policy
        .handlers
        .iter()
        .any(|h| h.command.is_some())
        .then(|| state::Origin::new(&state_dir))
        .transpose()?;
    let child_env = match &origin {
        None => vec![],
        Some(origin) => vec![
            ("HIVE_HOOK_ORIGIN".to_owned(), origin.nonce.clone()),
            // Handlers run in the app root, so a relative state dir would miss.
            (
                "HIVE_STATE_DIR".to_owned(),
                std::fs::canonicalize(&state_dir)
                    .ok()
                    .and_then(|dir| dir.into_os_string().into_string().ok())
                    .ok_or(HookError::State)?,
            ),
        ],
    };
    let eval = evaluate(
        &policy,
        &event,
        &Run {
            snapshot: &snapshot,
            digest: bundle_digest(&snapshot),
            project_id: site.project_id.as_deref(),
            receipt: i.receipt,
            app_root: &site.app_root,
            payload: i.payload,
            child_env,
        },
    );
    if let Some(claimed) = claimed {
        claimed.finish(&eval);
    }
    state::append_log(&hooks_dir, &event, &eval);
    drop(origin);
    Ok(eval)
}

/// A claim nobody finished is never a plain allow.
fn abandoned(mode: Mode) -> Evaluation {
    let decision = match mode {
        Mode::Strict => HookDecision::Deny {
            reason: "Hive: a duplicate delivery of this event did not finish".into(),
        },
        Mode::Advisory => HookDecision::Observe {
            gaps: vec![Gap {
                handler: "dedup".into(),
                failure: Failure::Timeout,
            }],
        },
    };
    Evaluation {
        decision,
        invoked: vec![],
    }
}

pub(crate) struct Run<'a> {
    pub snapshot: &'a [(String, Vec<u8>)],
    pub digest: String,
    pub project_id: Option<&'a str>,
    pub receipt: Option<&'a TrustReceipt>,
    pub app_root: &'a Path,
    pub payload: &'a [u8],
    pub child_env: Vec<(String, String)>,
}

enum Verdict {
    Allow,
    Deny(String),
    Gap(Failure),
}

pub(crate) fn evaluate(policy: &Policy, event: &HookEvent, run: &Run) -> Evaluation {
    let mut invoked = Vec::new();
    let mut gaps = Vec::new();
    // A missing or unknown event name cannot be filtered, so nothing is skipped.
    let unknown = !EVENTS.contains(&event.event.as_str());
    let matching = policy
        .handlers
        .iter()
        .filter(|h| unknown || h.events.is_empty() || h.events.contains(&event.event));
    for h in matching {
        invoked.push(h.id.clone());
        let verdict = match (h.builtin, &h.command) {
            (Some(Builtin::GuardTool), _) => match guard::decide(event, &policy.hands) {
                Ok(()) => Verdict::Allow,
                Err(reason) => Verdict::Deny(reason),
            },
            (None, Some(c)) => run_command(&h.id, c, run),
            _ => Verdict::Gap(Failure::Exec),
        };
        match (verdict, h.blocking, policy.mode) {
            (Verdict::Deny(reason), true, _) => {
                return Evaluation {
                    decision: HookDecision::Deny { reason },
                    invoked,
                };
            }
            // Observers cannot deny.
            (Verdict::Deny(_), false, _) | (Verdict::Allow, _, _) => continue,
            (Verdict::Gap(f), true, Mode::Strict) => {
                let reason = format!("Hive: handler {} failed: {}", h.id, f.label());
                return Evaluation {
                    decision: HookDecision::Deny { reason },
                    invoked,
                };
            }
            // A gap never becomes a plain allow.
            (Verdict::Gap(failure), _, _) => gaps.push(Gap {
                handler: h.id.clone(),
                failure,
            }),
        }
    }
    let decision = match gaps.is_empty() {
        true => HookDecision::Allow,
        false => HookDecision::Observe { gaps },
    };
    Evaluation { decision, invoked }
}

fn run_command(id: &str, command: &str, run: &Run) -> Verdict {
    let trusted = run
        .project_id
        .zip(run.receipt)
        .is_some_and(|(project_id, receipt)| {
            let expected = TrustContext {
                project_id: project_id.to_owned(),
                bundle_hash: run.digest.clone(),
            };
            security::check(Some(receipt), &expected).is_ok()
        });
    if !trusted {
        return Verdict::Gap(Failure::NoTrust);
    }
    let Ok(def) = commands::load_in(run.snapshot, command) else {
        return Verdict::Gap(Failure::Exec);
    };
    let Ok(mut p) = commands::prepare_at(def, run.app_root) else {
        return Verdict::Gap(Failure::Exec);
    };
    p.stdin = Some(run.payload.to_vec());
    p.extra_env = run.child_env.clone();
    let r = commands::execute(&p, &AtomicBool::new(false));
    match (r.outcome, r.truncated) {
        (Outcome::TimedOut, _) => Verdict::Gap(Failure::Timeout),
        (Outcome::Passed, true) => Verdict::Gap(Failure::Malformed),
        (Outcome::Passed, false) => parse_reply(id, &r.stdout),
        _ => Verdict::Gap(Failure::Exec), // Failed, SpawnFailed, Signaled, Leaked, Cancelled, Stale
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Answer {
    Allow,
    Deny,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HandlerReply {
    decision: Answer,
}

fn parse_reply(id: &str, stdout: &[u8]) -> Verdict {
    let text = stdout.trim_ascii();
    // serde also reads a struct from an array; only an object is a reply.
    if !text.starts_with(b"{") {
        return Verdict::Gap(Failure::Malformed);
    }
    match serde_json::from_slice::<HandlerReply>(text) {
        Ok(HandlerReply {
            decision: Answer::Allow,
        }) => Verdict::Allow,
        Ok(HandlerReply {
            decision: Answer::Deny,
        }) => Verdict::Deny(format!("Hive: handler {id} denied")),
        Err(_) => Verdict::Gap(Failure::Malformed),
    }
}
