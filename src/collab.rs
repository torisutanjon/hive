//! owned by HIVE-031
//! Typed operations published as one commit on the context branch, replayable by op id.

use std::fs;
use std::path::{Component, Path};

use regex::Regex;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::context::{front_meta, meta_of};
use crate::domain::{Author, DomainError, Project, author_line, authorize, context, sha256};
use crate::machine::{RunError, RunStatus, TicketStatus};
use crate::runtime::valid_ticket;
use crate::security::TrustReceipt;
use crate::storage::{ContextRepo, Landed, StorageError};
use crate::workflow::FRONT;

/// (rel path, bytes); writes only.
pub type Changes = Vec<(String, Vec<u8>)>;

pub struct OpRequest<'a, I> {
    pub branch: &'a str,
    pub actor: &'a Author,
    pub op: &'a str,
    pub op_id: &'a str,
    pub input: &'a I,
}

#[derive(Debug, Serialize)]
#[serde(tag = "status", rename_all = "lowercase")]
pub enum Published<R> {
    Committed {
        op_id: String,
        commit: Option<String>,
        result: R,
    },
    Pending {
        op_id: String,
    },
    Unknown {
        op_id: String,
    },
}

impl<R> Published<R> {
    /// Applies `f` to a committed result; the other outcomes have none.
    pub fn map<S>(
        self,
        f: impl FnOnce(R) -> Result<S, DomainError>,
    ) -> Result<Published<S>, DomainError> {
        Ok(match self {
            Self::Committed {
                op_id,
                commit,
                result,
            } => Published::Committed {
                op_id,
                commit,
                result: f(result)?,
            },
            Self::Pending { op_id } => Published::Pending { op_id },
            Self::Unknown { op_id } => Published::Unknown { op_id },
        })
    }
}

/// `runs/<id>/run.md`.
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct SharedRun {
    pub id: String,
    pub project_id: String,
    pub ticket: String,
    pub workflow: String,
    pub current_stage: String,
    pub bundle_digest: String,
    pub status: RunStatus,
    pub owner: String,
    pub epoch: u64,
    pub revision: u64,
}

pub struct Claim<'a> {
    pub project_id: &'a str,
    pub ticket: &'a str,
    pub workflow: &'a str,
    pub stage: &'a str,
    pub bundle_digest: &'a str,
    /// The claiming actor line.
    pub owner: &'a str,
}

#[derive(Debug, Serialize, Deserialize, PartialEq)]
pub struct Claimed {
    pub run: String,
    pub epoch: u64,
}

/// The shared changes that start `c.ticket`'s run.
pub fn claim(repo: &ContextRepo, c: &Claim) -> Result<(Claimed, Changes), DomainError> {
    let rel = format!("tickets/{}.md", c.ticket);
    let fail = |message: &str| DomainError::Context(format!("{rel}: {message}"));
    let ticket: SharedTicket = front_meta(repo, &rel).map_err(|e| match e {
        DomainError::Context(m) if m == "not found" => fail("not found"),
        other => other,
    })?;
    if ticket.id.as_ref().is_some_and(|id| id != c.ticket) {
        return Err(fail("id does not match file name"));
    }
    if ticket.active_run.is_some_and(|run| !run.is_empty()) {
        return Err(RunError::ActiveRunExists.into());
    }
    let lc = c.ticket.to_ascii_lowercase();
    let run = format!("{lc}-r{}", next_run(repo, &lc)?);
    if !run_id_ok(&run) {
        return Err(context(
            "ticket id cannot name a shared run; use letters, digits and -",
        ));
    }
    let mut sets = vec![
        ("status", status(TicketStatus::InProgress)?),
        ("assignee", q(c.owner)),
    ];
    if ticket.id.is_none() {
        sets.push(("id", q(c.ticket)));
    }
    sets.push(("active_run", q(&run)));
    let text = String::from_utf8(read_file(repo, &rel)?).map_err(|_| fail("not UTF-8"))?;
    let edited = set_front(&rel, &text, &sets)?;
    if meta_of::<SharedTicket>(&rel, &edited)?.active_run.as_ref() != Some(&run) {
        return Err(DomainError::Internal);
    }
    let shared = SharedRun {
        id: run.clone(),
        project_id: c.project_id.into(),
        ticket: c.ticket.into(),
        workflow: c.workflow.into(),
        current_stage: c.stage.into(),
        bundle_digest: c.bundle_digest.into(),
        status: RunStatus::Active,
        owner: c.owner.into(),
        epoch: 1,
        revision: 0,
    };
    let changes = vec![
        (format!("runs/{run}/run.md"), run_md(&shared)?),
        (rel, edited),
    ];
    Ok((Claimed { run, epoch: 1 }, changes))
}

#[derive(Deserialize)]
struct SharedTicket {
    id: Option<String>,
    active_run: Option<String>,
}

fn read_file(repo: &ContextRepo, rel: &str) -> Result<Vec<u8>, DomainError> {
    fs::read(repo.resolve_safe(Path::new(rel))?).map_err(|_| DomainError::Internal)
}

#[derive(Debug, Serialize, Deserialize, PartialEq)]
pub struct TakenOver {
    pub run: String,
    pub owner: String,
    pub epoch: u64,
    pub from: Option<String>,
}

/// Hands `run` to `actor`. `holder` is the owner the caller agreed to replace.
pub fn take_over(
    repo: &ContextRepo,
    run: &str,
    actor: &str,
    holder: Option<&str>,
) -> Result<(TakenOver, Changes), DomainError> {
    let mut r = live_run(repo, run)?;
    let mut taken = TakenOver {
        run: run.into(),
        owner: actor.into(),
        epoch: r.epoch,
        from: None,
    };
    if r.owner == actor {
        return Ok((taken, vec![]));
    }
    if holder != Some(r.owner.as_str()) {
        return Err(RunError::HolderChanged.into());
    }
    taken.from = Some(std::mem::replace(&mut r.owner, actor.into()));
    r.epoch = r.epoch.checked_add(1).ok_or(DomainError::Internal)?;
    taken.epoch = r.epoch;
    let ticket = edit_ticket(repo, &r.ticket, &[("assignee", q(actor))])?;
    Ok((taken, vec![run_change(&r)?, ticket]))
}

/// Who holds a run, as `actor` is about to claim it.
#[derive(Debug, PartialEq)]
pub enum Holding {
    Mine,
    /// This op already took the run over from the named holder.
    Replay(Option<String>),
    Other {
        ticket: String,
        owner: String,
    },
}

/// Reads the holder from the up to date tip; writes nothing.
pub fn holding(
    repo: &ContextRepo,
    branch: &str,
    run: &str,
    actor: &str,
    op_id: &str,
) -> Result<Holding, DomainError> {
    if !run_id_ok(op_id) {
        return Err(context("operation id must be 1 to 64 of a-z, 0-9 or -"));
    }
    let (holding, _) = repo.transact(branch, || {
        if let Some(record) = recorded(repo, op_id)?.filter(|r| r.op == "run.takeover") {
            let taken: TakenOver =
                serde_json::from_value(record.result).map_err(|_| DomainError::Internal)?;
            return Ok::<_, DomainError>((Holding::Replay(taken.from), None));
        }
        let r = live_run(repo, run)?;
        let holding = if r.owner == actor {
            Holding::Mine
        } else {
            Holding::Other {
                ticket: r.ticket,
                owner: r.owner,
            }
        };
        Ok((holding, None))
    })?;
    Ok(holding)
}

pub struct Checkpoint<'a> {
    pub run: &'a str,
    pub actor: &'a str,
    pub epoch: u64,
    /// The revision the move was decided on.
    pub rev: u64,
    pub stage: &'a str,
    pub revision: u64,
    pub status: RunStatus,
}

#[derive(Debug, Serialize, Deserialize, PartialEq)]
pub struct Checkpointed {
    pub run: String,
    pub revision: u64,
    pub stage: String,
    pub status: RunStatus,
}

/// Records a run move on origin, fenced by the tip's lease.
pub fn checkpoint(
    repo: &ContextRepo,
    c: &Checkpoint,
) -> Result<(Checkpointed, Changes), DomainError> {
    let mut r = live_run(repo, c.run)?;
    fence(&r, c.actor, c.epoch, c.rev)?;
    r.current_stage = c.stage.into();
    r.revision = c.revision;
    r.status = c.status;
    let mut changes = vec![run_change(&r)?];
    let free = ("active_run", "null".to_string());
    let sets = match c.status {
        RunStatus::Complete => Some(vec![("status", status(TicketStatus::Done)?), free]),
        RunStatus::Abandoned => Some(vec![
            ("status", status(TicketStatus::Ready)?),
            ("assignee", q("")),
            free,
        ]),
        RunStatus::Active | RunStatus::Blocked => None,
    };
    if let Some(sets) = sets {
        changes.push(edit_ticket(repo, &r.ticket, &sets)?);
    }
    let done = Checkpointed {
        run: c.run.into(),
        revision: c.revision,
        stage: c.stage.into(),
        status: c.status,
    };
    Ok((done, changes))
}

/// The epoch comes first, so a superseded holder reads "fenced".
fn fence(r: &SharedRun, actor: &str, epoch: u64, rev: u64) -> Result<(), RunError> {
    if r.epoch != epoch {
        return Err(RunError::Fenced);
    }
    if r.owner != actor {
        return Err(RunError::NotOwner);
    }
    if r.revision != rev {
        return Err(RunError::StaleRevision {
            current: r.revision,
        });
    }
    Ok(())
}

/// `runs/<run>/run.md` of a run that is still active or blocked.
pub(crate) fn live_run(repo: &ContextRepo, run: &str) -> Result<SharedRun, DomainError> {
    if !run_id_ok(run) {
        return Err(context("invalid run id"));
    }
    let rel = format!("runs/{run}/run.md");
    let r: SharedRun = front_meta(repo, &rel)?;
    if r.id != run {
        return Err(DomainError::Context(format!(
            "{rel}: id does not match its folder"
        )));
    }
    // The ticket names a file, and it comes from the shared repo.
    valid_ticket(&r.ticket)?;
    if !matches!(r.status, RunStatus::Active | RunStatus::Blocked) {
        return Err(RunError::NotActive.into());
    }
    Ok(r)
}

fn run_change(r: &SharedRun) -> Result<(String, Vec<u8>), DomainError> {
    Ok((format!("runs/{}/run.md", r.id), run_md(r)?))
}

/// `tickets/<ticket>.md` with `sets` applied, and still parsing.
fn edit_ticket(
    repo: &ContextRepo,
    ticket: &str,
    sets: &[(&str, String)],
) -> Result<(String, Vec<u8>), DomainError> {
    let rel = format!("tickets/{ticket}.md");
    let text = String::from_utf8(read_file(repo, &rel)?)
        .map_err(|_| DomainError::Context(format!("{rel}: not UTF-8")))?;
    let edited = set_front(&rel, &text, sets)?;
    meta_of::<SharedTicket>(&rel, &edited)?;
    Ok((rel, edited))
}

/// A ticket status as the enum spells it, quoted: a JSON string is valid YAML.
fn status(to: TicketStatus) -> Result<String, DomainError> {
    serde_json::to_string(&to).map_err(|_| DomainError::Internal)
}

/// Run ids and op ids name files: 1 to 64 of a-z, 0-9 or -.
fn run_id_ok(s: &str) -> bool {
    (1..=64).contains(&s.len())
        && s.bytes()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'-'))
}

/// One more than the highest run number history ever held for ticket `lc`.
fn next_run(repo: &ContextRepo, lc: &str) -> Result<u64, DomainError> {
    let prefix = format!("{lc}-r");
    let last = repo
        .added_paths("runs")?
        .iter()
        .filter_map(|path| path.split('/').nth(1)?.strip_prefix(&prefix))
        .filter(|n| n.bytes().all(|b| b.is_ascii_digit()))
        .filter_map(|n| n.parse::<u64>().ok())
        .max()
        .unwrap_or(0);
    last.checked_add(1).ok_or(DomainError::Internal)
}

/// A YAML double-quoted scalar.
fn q(s: &str) -> String {
    serde_json::Value::from(s).to_string()
}

fn run_md(r: &SharedRun) -> Result<Vec<u8>, DomainError> {
    let status = serde_json::to_string(&r.status).map_err(|_| DomainError::Internal)?;
    Ok(format!(
        "---\nid: {}\nproject_id: {}\nticket: {}\nworkflow: {}\ncurrent_stage: {}\n\
         bundle_digest: {}\nstatus: {status}\nowner: {}\nepoch: {}\nrevision: {}\n---\n",
        q(&r.id),
        q(&r.project_id),
        q(&r.ticket),
        q(&r.workflow),
        q(&r.current_stage),
        q(&r.bundle_digest),
        q(&r.owner),
        r.epoch,
        r.revision,
    )
    .into_bytes())
}

/// Replaces (or appends) single-line front matter keys, leaving every other line as it was.
pub(crate) fn set_front(
    rel: &str,
    text: &str,
    sets: &[(&str, String)],
) -> Result<Vec<u8>, DomainError> {
    let fail = |message: String| DomainError::Context(format!("{rel}: {message}"));
    if text.contains('\r') {
        return Err(fail("CRLF front matter is not supported".into()));
    }
    let front = Regex::new(FRONT).map_err(|_| DomainError::Internal)?;
    let caps = front
        .captures(text)
        .ok_or_else(|| fail("missing frontmatter".into()))?;
    let mut lines: Vec<String> = caps[1].split('\n').map(String::from).collect();
    for (key, value) in sets {
        let prefix = format!("{key}:");
        let line = format!("{key}: {value}");
        let Some(at) = lines.iter().position(|l| l.starts_with(&prefix)) else {
            lines.push(line);
            continue;
        };
        if lines
            .get(at + 1)
            .is_some_and(|next| next.starts_with([' ', '\t', '-']))
        {
            return Err(fail(format!("{key} must be a single line")));
        }
        lines[at] = line;
    }
    Ok(format!("---\n{}\n---\n{}", lines.join("\n"), &caps[2]).into_bytes())
}

#[derive(Serialize, Deserialize)]
struct OpRecord {
    v: u32,
    op: String,
    input_sha256: String,
    actor: String,
    result: serde_json::Value,
}

pub fn publish<I: Serialize, R: Serialize + DeserializeOwned>(
    repo: &ContextRepo,
    project: &Project,
    receipt: Option<&TrustReceipt>,
    req: OpRequest<'_, I>,
    mut validate: impl FnMut(&ContextRepo) -> Result<(R, Changes), DomainError>,
) -> Result<Published<R>, DomainError> {
    if !run_id_ok(req.op_id) {
        return Err(context("operation id must be 1 to 64 of a-z, 0-9 or -"));
    }
    let actor = author_line(req.actor)?;
    let input = serde_json::to_vec(req.input).map_err(|_| DomainError::Internal)?;
    let input_sha256 = sha256(&[req.op.as_bytes(), &[0], &input].concat());
    let path = format!("ops/{}.json", req.op_id);
    let ((result, commit), landed) = repo.transact(req.branch, || {
        authorize(repo, project, receipt)?;
        if let Some(record) = recorded(repo, req.op_id)? {
            if record.op != req.op || record.input_sha256 != input_sha256 || record.actor != actor {
                return Err(context("operation id already used with different input"));
            }
            let result =
                serde_json::from_value(record.result).map_err(|_| DomainError::Internal)?;
            return Ok(((result, last_commit(repo, &path)?), None));
        }
        let (result, mut changes) = validate(repo)?;
        // Nothing to change: no op record and no commit.
        if changes.is_empty() {
            return Ok(((result, None), None));
        }
        // `ops/` holds the op records: only this function writes there.
        if changes.iter().any(|(path, _)| under_ops(repo, path)) {
            return Err(DomainError::Internal);
        }
        let record = OpRecord {
            v: 1,
            op: req.op.into(),
            input_sha256: input_sha256.clone(),
            actor: actor.clone(),
            result: serde_json::to_value(&result).map_err(|_| DomainError::Internal)?,
        };
        let mut bytes = serde_json::to_vec_pretty(&record).map_err(|_| DomainError::Internal)?;
        bytes.push(b'\n');
        changes.push((path.clone(), bytes));
        let message = format!("{}: {}", req.op, req.op_id);
        let made = write_all(repo, &changes, &message, &actor)?;
        Ok::<_, DomainError>(((result, made.clone()), made))
    })?;
    let op_id = req.op_id.into();
    Ok(match landed {
        Landed::Confirmed => Published::Committed {
            op_id,
            commit,
            result,
        },
        Landed::Pending => Published::Pending { op_id },
        Landed::Unknown => Published::Unknown { op_id },
    })
}

/// The record of an already published `op_id`, if there is one.
fn recorded(repo: &ContextRepo, op_id: &str) -> Result<Option<OpRecord>, DomainError> {
    let path = format!("ops/{op_id}.json");
    let abs = match repo.resolve_safe(Path::new(&path)) {
        Ok(abs) => abs,
        Err(StorageError::NotFound) => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let bytes = fs::read(abs).map_err(|_| DomainError::Internal)?;
    // serde also fills a struct from an array.
    if bytes.first() != Some(&b'{') {
        return Err(DomainError::Internal);
    }
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|_| DomainError::Internal)
}

/// Whether `path`, as spelled or once resolved, is under `ops/`. A path that does not
/// resolve is left for `write_all` to refuse.
fn under_ops(repo: &ContextRepo, path: &str) -> bool {
    let is_ops = |path: &Path| {
        let first = path.components().find(|part| *part != Component::CurDir);
        first.is_some_and(|part| part.as_os_str().eq_ignore_ascii_case("ops"))
    };
    is_ops(Path::new(path))
        || repo
            .resolve_for_write(Path::new(path))
            .is_ok_and(|(_, rel)| is_ops(&rel))
}

/// The last commit that touched `rel`.
fn last_commit(repo: &ContextRepo, rel: &str) -> Result<Option<String>, DomainError> {
    let log = repo.log(1, rel)?;
    Ok(log.split_once('\x1f').map(|(sha, _)| sha.into()))
}

/// Writes and stages every change, then commits once; any failure puts them all back.
fn write_all(
    repo: &ContextRepo,
    changes: &[(String, Vec<u8>)],
    message: &str,
    author: &str,
) -> Result<Option<String>, DomainError> {
    let Some(((path, bytes), rest)) = changes.split_first() else {
        return Ok(repo.commit(message, author)?);
    };
    let (abs, rel) = repo.resolve_for_write(Path::new(path))?;
    repo.restoring(&abs, &rel, || {
        if let Some(parent) = abs.parent() {
            fs::create_dir_all(parent).map_err(|_| DomainError::Internal)?;
        }
        fs::write(&abs, bytes).map_err(|_| DomainError::Internal)?;
        repo.add(&rel)?;
        write_all(repo, rest, message, author)
    })
}

#[cfg(test)]
mod tests;
