//! `hive init`, `hive setup`, `hive doctor` (HIVE-030).

use std::fs;
use std::io::{BufRead, ErrorKind, Read, Write};
use std::path::{Path, PathBuf};

use crate::commands;
use crate::config::{self, Manifest};
use crate::context::{bundle_digest, bundle_snapshot};
use crate::domain::{DomainError, context, sha256};
use crate::hooks::{self, Adapter, Builtin, Mode, attach};
use crate::security::{self, Receipt};
use crate::storage::{self, ContextRepo, Git};

pub(crate) const SEED: [(&str, &[u8]); 21] = [
    ("schema.json", include_bytes!("../seed/schema.json")),
    ("AGENTS.md", include_bytes!("../seed/AGENTS.md")),
    (
        "policy/PROJECT.md",
        include_bytes!("../seed/policy/PROJECT.md"),
    ),
    (
        "workflows/standard/workflow.yaml",
        include_bytes!("../seed/workflows/standard/workflow.yaml"),
    ),
    (
        "workflows/standard/01-intake/STAGE.md",
        include_bytes!("../seed/workflows/standard/01-intake/STAGE.md"),
    ),
    (
        "workflows/standard/02-plan/STAGE.md",
        include_bytes!("../seed/workflows/standard/02-plan/STAGE.md"),
    ),
    (
        "workflows/standard/03-test/STAGE.md",
        include_bytes!("../seed/workflows/standard/03-test/STAGE.md"),
    ),
    (
        "workflows/standard/04-implement/STAGE.md",
        include_bytes!("../seed/workflows/standard/04-implement/STAGE.md"),
    ),
    (
        "workflows/standard/05-verify/STAGE.md",
        include_bytes!("../seed/workflows/standard/05-verify/STAGE.md"),
    ),
    (
        "workflows/standard/06-review/STAGE.md",
        include_bytes!("../seed/workflows/standard/06-review/STAGE.md"),
    ),
    (
        "workflows/standard/07-handoff/STAGE.md",
        include_bytes!("../seed/workflows/standard/07-handoff/STAGE.md"),
    ),
    (
        "hooks/policy.yaml",
        include_bytes!("../seed/hooks/policy.yaml"),
    ),
    (
        "workflow/start.md",
        include_bytes!("../seed/workflow/start.md"),
    ),
    ("workflow/new.md", include_bytes!("../seed/workflow/new.md")),
    (
        "workflow/work.md",
        include_bytes!("../seed/workflow/work.md"),
    ),
    ("workflow/end.md", include_bytes!("../seed/workflow/end.md")),
    (
        "workflow/init.md",
        include_bytes!("../seed/workflow/init.md"),
    ),
    ("workflow/qa.md", include_bytes!("../seed/workflow/qa.md")),
    (
        "workflow/release.md",
        include_bytes!("../seed/workflow/release.md"),
    ),
    (
        "tickets/README.md",
        include_bytes!("../seed/tickets/README.md"),
    ),
    (
        "sessions/README.md",
        include_bytes!("../seed/sessions/README.md"),
    ),
];

/// SHA-256 of every earlier shipped prompt that `init` may replace, by exact match.
/// Changing a shipped prompt means adding the hash it replaces.
const OLD_PROMPTS: [(&str, &str); 7] = [
    (
        "workflow/work.md",
        "f183131588d548864c6b20dfbd4d71d3bd1b3ea8614377e357e26c41818f8de1",
    ),
    (
        "workflow/work.md",
        "f6e564d55f0bbe46344256e499c2deb4f5bff4014e8a03a97f759e0b68dad2de",
    ),
    (
        "workflow/work.md",
        "d58e186c086e50c42fa1cad5b1a13cb253c4077f7d14b5de7e879e5327b4f9c5",
    ),
    (
        "workflow/work.md",
        "676c748922f43a7e40ae429e1b9afcfe44ae7ca7b36109f0eb6f854fb538983e",
    ),
    (
        "workflow/work.md",
        "d0dff4b0dfdcdc3805670c7ed418b2c5051a87bd3e3173300ce76fe88bc6496e",
    ),
    (
        "workflow/end.md",
        "b8f63daa703534cbc398111dc80739c4bee40597923e39b9c965c31c53f46e7f",
    ),
    (
        "workflow/end.md",
        "d292629c274736ad043ff2b48e13cf02a929e910d1f1ccf064645ac142c1bb41",
    ),
];

pub struct InitArgs {
    pub project_key: String,
    pub context_remote: String,
    pub branch: String,
}

pub fn default_ctx(home: &Path, project_id: &str) -> PathBuf {
    home.join(".hive/contexts").join(project_id)
}

/// Random v4 UUID from /dev/urandom.
pub(crate) fn new_uuid() -> Result<String, DomainError> {
    let mut b = [0u8; 16];
    fs::File::open("/dev/urandom")
        .and_then(|mut file| file.read_exact(&mut b))
        .map_err(|_| DomainError::Internal)?;
    b[6] = b[6] & 0x0f | 0x40;
    b[8] = b[8] & 0x3f | 0x80;
    let hex: String = b.iter().map(|byte| format!("{byte:02x}")).collect();
    Ok(format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    ))
}

fn manifest_text(id: &str, a: &InitArgs) -> String {
    let quote = |s: &str| serde_json::Value::from(s).to_string();
    format!(
        "schema_version: 2\nproject_id: {}\nproject_key: {}\ncontext:\n  remote: {}\n  branch: {}\nruntime:\n  minimum_version: {}\nworkflow:\n  profile: {}\n  policy_ref: {}\n",
        quote(id),
        quote(&a.project_key),
        quote(&a.context_remote),
        quote(&a.branch),
        quote(env!("CARGO_PKG_VERSION")),
        quote("standard"),
        quote("policy/PROJECT.md"),
    )
}

/// Lines to print. The manifest is written last, so a failed clone or push leaves none.
/// A re-run with the same settings keeps the manifest, adds missing team files and updates
/// unmodified shipped prompts.
pub fn init(
    app_root: &Path,
    ctx_override: Option<&Path>,
    home: &Path,
    a: &InitArgs,
) -> Result<Vec<String>, DomainError> {
    let hive = app_root.join(".hive");
    let rerun = hive.symlink_metadata().is_ok();
    let id = if rerun {
        existing_id(app_root, a)?
    } else {
        new_uuid()?
    };
    let text = manifest_text(&id, a);
    config::parse(Path::new(".hive/project.yaml"), &text)
        .map_err(|e| DomainError::Context(e.to_string()))?;

    let mut ctx = ctx_override.map_or_else(|| default_ctx(home, &id), Path::to_path_buf);
    ctx = std::path::absolute(ctx).map_err(|_| DomainError::Internal)?;
    // A re-run must not touch the clone in use, so it works in a throwaway one.
    let scratch = ctx.symlink_metadata().is_ok();
    if scratch && !rerun {
        return Err(context("context path already exists"));
    }
    if scratch {
        let mut name = ctx.into_os_string();
        name.push(format!(".init-{}", new_uuid()?));
        ctx = name.into();
    }
    let parent = ctx.parent().ok_or(DomainError::Internal)?;
    fs::create_dir_all(parent).map_err(|_| DomainError::Internal)?;
    let ctx_str = ctx
        .to_str()
        .ok_or_else(|| context("context path is not valid UTF-8"))?;
    let git = |root: &Path| Git {
        program: "git".into(),
        root: root.into(),
    };
    git(parent).output(&["clone", "-q", "--", &a.context_remote, ctx_str])?;

    let seeded = seed(&git(&ctx), &ctx, &a.branch);
    if scratch || seeded.is_err() {
        fs::remove_dir_all(&ctx).map_err(|_| DomainError::Internal)?;
    }
    let mut lines = seeded?;
    if rerun {
        return Ok(lines);
    }

    fs::create_dir(&hive)
        .and_then(|()| fs::write(hive.join("project.yaml"), text))
        .map_err(|_| DomainError::Internal)?;
    lines.push("wrote .hive/project.yaml".into());
    lines.push("next: git add .hive/project.yaml && git commit".into());
    Ok(lines)
}

/// The project id of an existing manifest that `a` would have written.
fn existing_id(app_root: &Path, a: &InitArgs) -> Result<String, DomainError> {
    let file = app_root.join(".hive/project.yaml");
    if file.symlink_metadata().is_err() {
        return Err(context(".hive already exists"));
    }
    let m = config::load(&file)
        .map_err(|e| DomainError::Context(e.strip_root(app_root).to_string()))?;
    let same = m.project_key == a.project_key
        && m.context.remote == a.context_remote
        && m.context.branch == a.branch;
    if !same {
        return Err(context(".hive already exists with other init settings"));
    }
    Ok(m.project_id)
}

/// What `seed` does with one file: `None` leaves it alone.
fn verb(target: &Path, path: &str, bytes: &[u8]) -> Result<Option<&'static str>, DomainError> {
    if target.symlink_metadata().is_err() {
        return Ok(Some("added"));
    }
    if !OLD_PROMPTS.iter().any(|(old, _)| *old == path) {
        return Ok(None);
    }
    let current = fs::read(target).map_err(|_| DomainError::Internal)?;
    if current == bytes {
        return Ok(None);
    }
    if OLD_PROMPTS.contains(&(path, sha256(&current).as_str())) {
        return Ok(Some("updated"));
    }
    Ok(Some("kept customized"))
}

/// Seeds an empty remote; otherwise adds the missing team files and updates unmodified shipped
/// prompts, naming the customized ones it keeps. One commit, pushed.
fn seed(repo: &Git, ctx: &Path, branch: &str) -> Result<Vec<String>, DomainError> {
    let head = format!("refs/heads/{branch}");
    // An unborn HEAD does not mean an empty remote: its default branch may just be missing.
    let empty = repo
        .output(&["for-each-ref", "refs/remotes/origin"])?
        .is_empty();
    if empty {
        repo.output(&["symbolic-ref", "HEAD", &head])?;
    } else {
        check_out(repo, branch)?;
    }
    let team = |path: &str| {
        path.starts_with("workflow/") || path.ends_with("/README.md") || path == "hooks/policy.yaml"
    };
    let (mut lines, mut kept) = (Vec::new(), Vec::new());
    let mut updated = false;
    for (path, bytes) in SEED.into_iter().filter(|(path, _)| empty || team(path)) {
        // Refuses a path that a symlink takes out of the repo or into .git.
        let (target, rel) = storage::resolve_for_write(ctx, Path::new(path))?;
        let Some(verb) = verb(&target, path, bytes)? else {
            continue;
        };
        if verb == "kept customized" {
            kept.push(format!("{verb} {path}"));
            continue;
        }
        updated |= verb == "updated";
        let dir = target.parent().ok_or(DomainError::Internal)?;
        fs::create_dir_all(dir)
            .and_then(|()| fs::write(&target, bytes))
            .map_err(|_| DomainError::Internal)?;
        let rel = rel.to_str().ok_or(DomainError::Internal)?;
        repo.output(&["add", "--", rel])?;
        lines.push(format!("{verb} {path}"));
    }
    if lines.is_empty() {
        lines.push("context repo already has the team files".into());
        lines.append(&mut kept);
        return Ok(lines);
    }
    let message = match (empty, updated) {
        (true, _) => "hive init: seed context bundle",
        (false, true) => "hive init: update team files",
        (false, false) => "hive init: add missing team files",
    };
    repo.output(&["commit", "-q", "-m", message])?;
    repo.output(&["push", "-q", "origin", &format!("HEAD:{head}")])?;
    if empty {
        return Ok(vec!["seeded the context repo".into()]);
    }
    lines.append(&mut kept);
    lines.push("next: each developer runs hive setup again (the bundle changed)".into());
    Ok(lines)
}

/// Puts a fresh clone on `branch`, which origin must already have.
fn check_out(repo: &Git, branch: &str) -> Result<(), DomainError> {
    let remote = format!("refs/remotes/origin/{branch}");
    let found = repo.call(&["show-ref", "--verify", "-q", &remote])?;
    if !found.status.success() {
        let missing = format!("context remote has no branch {branch}");
        return Err(DomainError::Context(printable(&missing)));
    }
    repo.output(&["checkout", "-q", "-B", branch, &remote])?;
    Ok(())
}

pub struct Site {
    pub app_root: PathBuf,
    pub ctx_path: PathBuf,
    pub state_dir: PathBuf,
}

pub struct Tty<'a> {
    pub input: &'a mut dyn BufRead,
    pub output: &'a mut dyn Write,
}

pub struct Bundle {
    pub hash: String,
    pub commands: Vec<String>,
    pub hooks: Vec<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Trust {
    Reused,
    Approved,
}

pub fn inspect(ctx: &ContextRepo) -> Result<Bundle, DomainError> {
    let snapshot = bundle_snapshot(ctx)?;
    let hash = bundle_digest(&snapshot);
    let commands = snapshot
        .iter()
        .filter_map(|(path, _)| path.strip_prefix("commands/")?.strip_suffix(".yaml"))
        .map(|id| match commands::load_in(&snapshot, id) {
            Ok(d) => format!("{id}: {} {}", d.executable, d.argv.join(" ")),
            Err(_) => format!("{id}: invalid"),
        })
        .collect();
    let policy = hooks::load_policy(&snapshot).map_err(|e| DomainError::Context(e.to_string()))?;
    let mode = match policy.mode {
        Mode::Strict => "mode strict",
        Mode::Advisory => "mode advisory",
    };
    let mut handlers = vec![mode.to_string()];
    for h in policy.handlers {
        let action = match (h.builtin, h.command) {
            (Some(Builtin::GuardTool), _) => "builtin guard_tool".to_string(),
            (None, command) => format!("command {}", command.unwrap_or_default()),
        };
        let blocking = if h.blocking { " (blocking)" } else { "" };
        handlers.push(format!("{}: {action}{blocking}", h.id));
    }
    Ok(Bundle {
        hash,
        commands,
        hooks: handlers,
    })
}

/// Context text must not move the cursor or reorder what the approver reads.
fn printable(line: &str) -> String {
    line.chars()
        .map(|c| match c {
            ' '..='~' => c.to_string(),
            _ => c.escape_default().to_string(),
        })
        .collect()
}

pub fn show(m: &Manifest, b: &Bundle) -> Vec<String> {
    let remote = &m.context.remote;
    let mut lines = vec![
        format!("project: {} {}", m.project_key, m.project_id),
        format!("context: {remote} ({})", m.context.branch),
        format!("bundle: {}", b.hash),
    ];
    if b.commands.is_empty() {
        lines.push("commands: none".into());
    }
    lines.extend(b.commands.iter().map(|c| format!("command {c}")));
    lines.extend(b.hooks.iter().map(|h| format!("hook {h}")));
    lines.push(format!(
        "endpoints: context {remote}; no MCP server is registered"
    ));
    lines.push("global hooks: none proposed".into());
    lines.iter().map(|line| printable(line)).collect()
}

fn receipt_of(m: &Manifest, b: &Bundle) -> Receipt {
    Receipt {
        project_id: m.project_id.clone(),
        context_remote: m.context.remote.clone(),
        context_branch: m.context.branch.clone(),
        bundle_hash: b.hash.clone(),
    }
}

/// A matching receipt is reused; anything else needs a `yes` typed on the terminal.
pub fn trust(
    state_dir: &Path,
    m: &Manifest,
    b: &Bundle,
    tty: Option<Tty>,
) -> Result<Trust, DomainError> {
    let want = receipt_of(m, b);
    if security::load_receipt(state_dir, &m.project_id)?.as_ref() == Some(&want) {
        return Ok(Trust::Reused);
    }
    let tty = tty.ok_or_else(|| context("approval needs a terminal; run hive setup in one"))?;
    for line in show(m, b) {
        writeln!(tty.output, "{line}").map_err(|_| DomainError::Internal)?;
    }
    write!(tty.output, "approve this bundle? type yes: ")
        .and_then(|()| tty.output.flush())
        .map_err(|_| DomainError::Internal)?;
    let mut answer = String::new();
    let read = tty.input.take(64).read_line(&mut answer);
    if read.is_err() || answer.trim() != "yes" {
        return Err(context("not approved; nothing was trusted"));
    }
    security::save_receipt(state_dir, &want)?;
    Ok(Trust::Approved)
}

/// How the clone differs from what the manifest names.
fn conflicts(git: &Git, m: &Manifest) -> Result<Vec<String>, DomainError> {
    let mut found = Vec::new();
    // The configured value: `remote get-url` would apply insteadOf.
    let origin = git.call(&["config", "--get", "remote.origin.url"])?;
    if origin.stdout.strip_suffix(b"\n") != Some(m.context.remote.as_bytes()) {
        found.push("context origin is not the manifest's remote".into());
    }
    let head = git.call(&["symbolic-ref", "--short", "HEAD"])?;
    if head.stdout.strip_suffix(b"\n") != Some(m.context.branch.as_bytes()) {
        found.push(printable(&format!(
            "context branch is not {}",
            m.context.branch
        )));
    }
    Ok(found)
}

/// Whether git tracks `rel` in the app repo.
pub(crate) fn tracked(app_root: &Path, rel: &str) -> Result<bool, DomainError> {
    let app = Git {
        program: "git".into(),
        root: app_root.into(),
    };
    let found = app.call(&["ls-files", "--error-unmatch", "--", rel])?;
    Ok(found.status.success())
}

/// The hook configs `hive attach` writes.
fn hook_rels() -> [&'static str; 2] {
    [Adapter::Claude, Adapter::Codex].map(|a| attach::target(a).rel)
}

/// (lines to append, conflicts) for `rels`.
pub(crate) fn excludes(
    app_root: &Path,
    rels: &[&str],
) -> Result<(Vec<String>, Vec<String>), DomainError> {
    let app = Git {
        program: "git".into(),
        root: app_root.into(),
    };
    let file = app_root.join(app.output(&["rev-parse", "--git-path", "info/exclude"])?);
    let have = match fs::read_to_string(file) {
        Ok(text) => text,
        Err(e) if e.kind() == ErrorKind::NotFound => String::new(),
        Err(_) => return Err(DomainError::Internal),
    };
    let (mut add, mut conflicts) = (Vec::new(), Vec::new());
    for &rel in rels {
        if tracked(app_root, rel)? {
            conflicts.push(format!(
                "{rel} is tracked; attach would change the tracked diff"
            ));
            continue;
        }
        let line = format!("/{rel}");
        if !have.lines().any(|l| l == line) {
            add.push(line);
        }
    }
    Ok((add, conflicts))
}

pub(crate) fn append_excludes(app_root: &Path, add: &[String]) -> Result<(), DomainError> {
    if add.is_empty() {
        return Ok(());
    }
    let app = Git {
        program: "git".into(),
        root: app_root.into(),
    };
    let file = app_root.join(app.output(&["rev-parse", "--git-path", "info/exclude"])?);
    let dir = file.parent().ok_or(DomainError::Internal)?;
    fs::create_dir_all(dir)
        .and_then(|()| {
            let mut out = fs::File::options()
                .read(true)
                .append(true)
                .create(true)
                .open(&file)?;
            let mut have = Vec::new();
            out.read_to_end(&mut have)?;
            let gap = if have.is_empty() || have.ends_with(b"\n") {
                ""
            } else {
                "\n"
            };
            writeln!(out, "{gap}{}", add.join("\n"))
        })
        .map_err(|_| DomainError::Internal)
}

/// What setup would do, or did not do, about the app repo's agent files.
fn agent_plan(add: &[String], conflicts: &[String]) -> Vec<String> {
    let mut lines: Vec<String> = add.iter().map(|l| format!("would exclude {l}")).collect();
    lines.extend(conflicts.iter().map(|c| format!("conflict: {c}")));
    lines.push("agent config: unchanged by setup; run hive attach".into());
    lines
}

fn clone_context(ctx_path: &Path, m: &Manifest) -> Result<(), DomainError> {
    let ctx = std::path::absolute(ctx_path).map_err(|_| DomainError::Internal)?;
    let parent = ctx.parent().ok_or(DomainError::Internal)?;
    fs::create_dir_all(parent).map_err(|_| DomainError::Internal)?;
    let ctx_str = ctx
        .to_str()
        .ok_or_else(|| context("context path is not valid UTF-8"))?;
    let git = Git {
        program: "git".into(),
        root: parent.into(),
    };
    let (branch, remote) = (&m.context.branch, &m.context.remote);
    git.output(&["clone", "-q", "--branch", branch, "--", remote, ctx_str])?;
    Ok(())
}

pub fn setup(
    site: &Site,
    m: &Manifest,
    dry_run: bool,
    tty: Option<Tty>,
) -> Result<Vec<String>, DomainError> {
    let mut lines = Vec::new();
    if site.ctx_path.symlink_metadata().is_err() {
        if dry_run {
            let (remote, branch) = (&m.context.remote, &m.context.branch);
            lines.push(printable(&format!("would clone {remote} ({branch})")));
            lines.push("trust: bundle unknown until cloned; approval will be asked".into());
            let (add, conflicts) = excludes(&site.app_root, &hook_rels())?;
            lines.extend(agent_plan(&add, &conflicts));
            return Ok(lines);
        }
        clone_context(&site.ctx_path, m)?;
        lines.push("cloned the context repo".into());
    }
    if !site.ctx_path.join(".git").exists() {
        return Err(context("no context clone; run hive setup"));
    }
    let git = || Git {
        program: "git".into(),
        root: site.ctx_path.clone(),
    };
    let ctx = ContextRepo::new(git())?;
    for conflict in conflicts(&git(), m)? {
        if !dry_run {
            return Err(DomainError::Context(format!(
                "{conflict}; fix it, then retry"
            )));
        }
        lines.push(format!("conflict: {conflict}"));
    }
    if dry_run {
        lines.push("context clone not fetched; it may be stale".into());
    } else {
        // What gets approved must be what origin publishes now.
        ctx.refresh()?;
    }
    let bundle = inspect(&ctx)?;
    let (add, conflicts) = excludes(&site.app_root, &hook_rels())?;
    if dry_run {
        lines.extend(show(m, &bundle));
        let matches =
            security::load_receipt(&site.state_dir, &m.project_id)? == Some(receipt_of(m, &bundle));
        lines.push(if matches {
            "trust: receipt matches; would reuse".into()
        } else {
            "trust: would ask for approval".into()
        });
        lines.extend(agent_plan(&add, &conflicts));
        return Ok(lines);
    }
    lines.push(match trust(&site.state_dir, m, &bundle, tty)? {
        Trust::Reused => "trust: reused".into(),
        Trust::Approved => "trust: approved".into(),
    });
    append_excludes(&site.app_root, &add)?;
    lines.extend(add.iter().map(|l| format!("excluded {l}")));
    lines.extend(conflicts.iter().map(|c| format!("conflict: {c}")));
    lines.push("next: hive attach --agent claude-code (or codex)".into());
    Ok(lines)
}

/// (ok, line) for the context clone, its origin, branch, bundle and receipt.
pub fn doctor_context(site: &Site, m: &Manifest) -> Vec<(bool, String)> {
    if !(site.ctx_path.is_dir() && site.ctx_path.join(".git").exists()) {
        return vec![(false, "missing context clone; run hive setup".into())];
    }
    let git = || Git {
        program: "git".into(),
        root: site.ctx_path.clone(),
    };
    let mut lines = Vec::new();
    // The configured value: `remote get-url` would apply insteadOf.
    lines.push(
        match git().call(&["config", "--get", "remote.origin.url"]) {
            Ok(out) if out.stdout.strip_suffix(b"\n") == Some(m.context.remote.as_bytes()) => {
                (true, "ok context origin".into())
            }
            _ => (false, "context origin does not match the manifest".into()),
        },
    );
    lines.push(match git().call(&["symbolic-ref", "--short", "HEAD"]) {
        Ok(out) if out.stdout.strip_suffix(b"\n") == Some(m.context.branch.as_bytes()) => {
            (true, "ok context branch".into())
        }
        _ => (false, format!("context branch is not {}", m.context.branch)),
    });
    let bundle = match ContextRepo::new(git())
        .map_err(DomainError::from)
        .and_then(|ctx| inspect(&ctx))
    {
        Ok(bundle) => bundle,
        Err(e) => {
            lines.push((false, format!("bundle: {e}")));
            return lines;
        }
    };
    lines.push(
        match security::load_receipt(&site.state_dir, &m.project_id) {
            Ok(None) => (false, "missing trust receipt; run hive setup".into()),
            Ok(Some(r)) if r.bundle_hash == bundle.hash => {
                let short = bundle.hash.get(..12).unwrap_or(&bundle.hash);
                (true, format!("ok trust: receipt matches bundle {short}"))
            }
            Ok(Some(_)) => (
                false,
                "trust: bundle changed since approval; run hive setup".into(),
            ),
            Err(e) => (false, e.to_string()),
        },
    );
    lines
}

#[cfg(test)]
mod tests;
