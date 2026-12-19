use std::ffi::OsString;
use std::fs::File;
use std::io::{BufReader, ErrorKind, IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command as Process, ExitCode, Stdio};

use clap::{ArgGroup, Parser, Subcommand};

use crate::collab::{Holding, Published};
use crate::config;
use crate::domain::{
    self, Author, DeleteRequest, DomainError, Project, ReadRequest, WriteRequest, WriteResult,
};
use crate::hooks::attach::{self, AttachInputs, Verb};
use crate::hooks::{self, Reply};
use crate::journal::Journal;
use crate::machine::{Move, TicketStatus};
use crate::migrate::{self, Mode, Site};
use crate::mount::{self, MountArgs};
use crate::onboard::{self, InitArgs, Tty};
use crate::runtime::{self, Env, RunView};
use crate::security::{self, TrustError, TrustReceipt};
use crate::serve;
use crate::storage::{self, ContextRepo, Git};

#[derive(Parser)]
#[command(name = "hive", version, about, disable_help_subcommand = true)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Print a context file
    #[command(hide = true)]
    Read {
        path: String,
        /// Content, version, commit and freshness as JSON
        #[arg(long)]
        json: bool,
    },
    /// Write a context file from stdin, then commit and push
    #[command(hide = true)]
    Write {
        path: String,
        #[arg(long)]
        message: String,
        /// Current version of the file being overwritten
        #[arg(long)]
        base: Option<String>,
    },
    /// Delete a context file, then commit and push
    #[command(hide = true)]
    Delete {
        path: String,
        #[arg(long)]
        message: String,
    },
    /// Serve the context repo over MCP
    #[command(hide = true)]
    Serve,
    /// Durable workflow runs (refused without the trust receipt `hive setup` writes)
    #[command(hide = true, subcommand)]
    Run(RunCommand),
    /// Provider hook entry point; attach (HIVE-044) wires providers to it
    #[command(hide = true, subcommand)]
    Hook(HookCommand),
    /// Create .hive/project.yaml and seed the context repo (maintainer)
    Init {
        #[arg(long)]
        project_key: String,
        #[arg(long)]
        context_remote: String,
        #[arg(long, default_value = "main")]
        branch: String,
    },
    /// Clone the context, approve its bundle, prepare this clone
    Setup {
        /// Show planned changes, trust actions and conflicts; change nothing
        #[arg(long)]
        dry_run: bool,
    },
    /// Migrate the context repo from Hive schema 1 to 2 (maintainer)
    #[command(group(ArgGroup::new("mode").required(true).args(["dry_run", "status", "apply", "rollback"])))]
    Migrate {
        /// Report the plan and its id; change nothing
        #[arg(long)]
        dry_run: bool,
        /// Report the context version and migration state; change nothing
        #[arg(long)]
        status: bool,
        /// Publish the approved plan as a review branch
        #[arg(long)]
        apply: bool,
        /// Publish a restore commit as a review branch
        #[arg(long)]
        rollback: bool,
        /// The plan id --dry-run printed
        #[arg(long, value_name = "PLAN_ID", conflicts_with_all = ["dry_run", "status"])]
        approve: Option<String>,
    },
    /// Wire the Hive guard into an agent's project config
    Attach {
        #[arg(long, value_name = "claude-code|codex")]
        agent: String,
    },
    /// Remove what attach added (every agent unless --agent)
    Detach {
        #[arg(long, value_name = "claude-code|codex")]
        agent: Option<String>,
    },
    /// Check prerequisites, trust and attach state
    Doctor,
    /// Mount `hive serve` through openai/mcpfs (experimental; Linux, WSL2)
    Mount {
        /// Required: the mount is experimental
        #[arg(long)]
        experimental: bool,
        /// Checkout of openai/mcpfs at the pinned revision
        #[arg(long, value_name = "DIR")]
        mcpfs_src: Option<PathBuf>,
        /// Port of `hive serve`; defaults to PORT
        #[arg(long)]
        port: Option<u16>,
        mountpoint: PathBuf,
    },
    /// Remove a mount `hive mount` made
    Unmount { mountpoint: PathBuf },
}

#[derive(Subcommand)]
enum HookCommand {
    Dispatch {
        #[arg(long)]
        adapter: String,
        /// Context repo; overrides HIVE_CONTEXT_DIR
        #[arg(long)]
        context: Option<PathBuf>,
    },
}

#[derive(Subcommand)]
enum RunCommand {
    Start {
        ticket: String,
        #[arg(long)]
        op: Option<String>,
    },
    Status {
        ticket: String,
    },
    Claim {
        run: String,
        /// Take over another holder's run without being asked
        #[arg(long)]
        yes: bool,
        #[arg(long)]
        op: Option<String>,
    },
    #[command(group(ArgGroup::new("move").required(true).args(["to", "rework", "complete"])))]
    Advance {
        run: String,
        #[arg(long)]
        rev: u64,
        #[arg(long)]
        epoch: u64,
        #[arg(long)]
        to: Option<String>,
        #[arg(long)]
        rework: Option<String>,
        #[arg(long)]
        complete: bool,
        #[arg(long)]
        op: Option<String>,
    },
    Verify {
        run: String,
        #[arg(long)]
        epoch: u64,
        command: String,
    },
    Approve {
        run: String,
        #[arg(long)]
        rev: u64,
    },
    Block {
        run: String,
        #[arg(long)]
        rev: u64,
        #[arg(long)]
        epoch: u64,
        #[arg(long)]
        op: Option<String>,
    },
    Unblock {
        run: String,
        #[arg(long)]
        rev: u64,
        #[arg(long)]
        epoch: u64,
        #[arg(long)]
        op: Option<String>,
    },
    Abandon {
        run: String,
        #[arg(long)]
        rev: u64,
        #[arg(long)]
        epoch: u64,
        #[arg(long)]
        op: Option<String>,
    },
    TicketStatus {
        ticket: String,
        status: String,
    },
}

pub fn run() -> ExitCode {
    let Some(command) = Cli::parse().command else {
        return ExitCode::SUCCESS;
    };
    let result = match command {
        Command::Serve => return serve::run(),
        Command::Run(command) => {
            return run_command(command).unwrap_or_else(|message| {
                eprintln!("{message}");
                ExitCode::FAILURE
            });
        }
        Command::Hook(HookCommand::Dispatch { adapter, context }) => {
            return hook_dispatch(&adapter, context);
        }
        Command::Attach { agent } => attach_cli(Some(agent.as_str()), Verb::Attach),
        Command::Detach { agent } => attach_cli(agent.as_deref(), Verb::Detach),
        Command::Init {
            project_key,
            context_remote,
            branch,
        } => init_cli(&InitArgs {
            project_key,
            context_remote,
            branch,
        }),
        Command::Setup { dry_run } => setup_cli(dry_run),
        Command::Migrate {
            dry_run,
            status,
            apply,
            rollback: _, // the mode left over
            approve,
        } => migrate_cli(dry_run, status, apply, approve),
        Command::Doctor => doctor_cli(),
        Command::Mount {
            experimental,
            mcpfs_src,
            port,
            mountpoint,
        } => mount::mount(&MountArgs {
            experimental,
            mcpfs_src,
            port,
            mountpoint,
        })
        .map_err(|e| e.to_string()),
        Command::Unmount { mountpoint } => mount::unmount(&mountpoint).map_err(|e| e.to_string()),
        command => execute(command),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("{message}");
            ExitCode::FAILURE
        }
    }
}

fn init_cli(args: &InitArgs) -> Result<(), String> {
    let app_root = storage::app_toplevel(Path::new("."))
        .map_err(|e| text(e.into()))?
        .ok_or("not inside a git repository")?;
    let var = |name| std::env::var_os(name).filter(|value| !value.is_empty());
    let ctx_override = var("HIVE_CONTEXT_DIR").map(PathBuf::from);
    let home = var("HOME").map(PathBuf::from).ok_or("HOME: required")?;
    let lines = onboard::init(&app_root, ctx_override.as_deref(), &home, args).map_err(text)?;
    for line in lines {
        println!("{line}");
    }
    Ok(())
}

/// An error is the whole message for stderr.
fn execute(command: Command) -> Result<(), String> {
    let repo = context_repo()?;
    let output = match command {
        Command::Read { path, json: false } => {
            domain::read(&repo, ReadRequest { path })
                .map_err(text)?
                .content
        }
        Command::Read { path, json: true } => read_json(&repo, path)?,
        Command::Write {
            path,
            message,
            base,
        } => {
            let project = Project::locate(Path::new(".")).map_err(text)?;
            let mut content = String::new();
            std::io::stdin()
                .read_to_string(&mut content)
                .map_err(|e| match e.kind() {
                    ErrorKind::InvalidData => "content is not valid UTF-8",
                    _ => "cannot read stdin",
                })?;
            let request = WriteRequest {
                path,
                content,
                message,
                base,
                author: author()?,
            };
            let receipt = cli_receipt(&project)?;
            report(domain::write(&repo, &project, receipt.as_ref(), request).map_err(text)?)
        }
        Command::Delete { path, message } => {
            let project = Project::locate(Path::new(".")).map_err(text)?;
            let request = DeleteRequest {
                path,
                message,
                author: author()?,
            };
            let receipt = cli_receipt(&project)?;
            report(domain::delete(&repo, &project, receipt.as_ref(), request).map_err(text)?)
        }
        // `run` handles these.
        Command::Serve
        | Command::Run(_)
        | Command::Hook(_)
        | Command::Attach { .. }
        | Command::Detach { .. }
        | Command::Init { .. }
        | Command::Setup { .. }
        | Command::Migrate { .. }
        | Command::Doctor
        | Command::Mount { .. }
        | Command::Unmount { .. } => return Ok(()),
    };
    let mut stdout = std::io::stdout();
    stdout
        .write_all(output.as_bytes())
        .and_then(|()| stdout.flush())
        .map_err(|_| "cannot write to stdout".into())
}

fn migrate_cli(
    dry_run: bool,
    status: bool,
    apply: bool,
    approve: Option<String>,
) -> Result<(), String> {
    let approved = || {
        let id = approve.ok_or("--apply and --rollback need --approve <plan-id> from --dry-run")?;
        let hex = |b: u8| b.is_ascii_digit() || (b'a'..=b'f').contains(&b);
        if id.len() != 16 || !id.bytes().all(hex) {
            return Err("invalid plan id");
        }
        Ok(id)
    };
    let mode = match (dry_run, status, apply) {
        (true, ..) => Mode::DryRun,
        (_, true, _) => Mode::Status,
        (_, _, true) => Mode::Apply(approved()?),
        _ => Mode::Rollback(approved()?),
    };
    let (_, manifest) = app_manifest()?;
    let ctx = ctx_root()?;
    let state = state_dir()?;
    let author = author()?;
    let site = Site {
        git: "git".into(),
        ctx: &ctx,
        state_dir: &state,
        project_id: &manifest.project_id,
        branch: &manifest.context.branch,
        author: &author,
    };
    let report = migrate::run(&site, mode).map_err(text)?;
    let json = serde_json::to_string_pretty(&report).map_err(|_| "internal error")?;
    writeln!(std::io::stdout(), "{json}").map_err(|_| "cannot write to stdout".into())
}

fn text(error: DomainError) -> String {
    error.to_string()
}

fn report(result: WriteResult) -> String {
    let mut output = format!("path: {}\n", result.path);
    for (key, value) in [("version", result.version), ("commit", result.commit)] {
        if let Some(value) = value {
            output.push_str(&format!("{key}: {value}\n"));
        }
    }
    output
}

/// `HIVE_CONTEXT_DIR` checks, as v1 does (src/config.ts). Returns the canonical path.
pub(crate) fn context_dir(raw: Option<OsString>) -> Result<PathBuf, &'static str> {
    let dir = raw
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .ok_or("HIVE_CONTEXT_DIR: required")?;
    if !dir.is_dir() {
        return Err("HIVE_CONTEXT_DIR: not an existing directory");
    }
    if !dir.join(".git").exists() {
        return Err("HIVE_CONTEXT_DIR: not a git repository (no .git)");
    }
    dir.canonicalize()
        .map_err(|_| "HIVE_CONTEXT_DIR: cannot access directory")
}

/// `HIVE_CONTEXT_DIR`, else `~/.hive/contexts/<project_id>`; not checked.
fn context_path(project_id: Option<&str>) -> Result<PathBuf, String> {
    let var = |name| std::env::var_os(name).filter(|value| !value.is_empty());
    if let Some(dir) = var("HIVE_CONTEXT_DIR") {
        return Ok(dir.into());
    }
    project_id
        .zip(var("HOME"))
        .map(|(id, home)| onboard::default_ctx(Path::new(&home), id))
        .ok_or_else(|| "HIVE_CONTEXT_DIR: required".into())
}

/// The checked root for commands that need an existing clone.
fn ctx_root() -> Result<PathBuf, String> {
    if let Some(dir) = std::env::var_os("HIVE_CONTEXT_DIR").filter(|d| !d.is_empty()) {
        return Ok(context_dir(Some(dir))?);
    }
    let id = app_manifest().ok().map(|(_, m)| m.project_id);
    let path = context_path(id.as_deref())?;
    if !path.is_dir() {
        return Err("no context clone; run hive setup".into());
    }
    Ok(context_dir(Some(path.into_os_string()))?)
}

fn app_manifest() -> Result<(PathBuf, config::Manifest), String> {
    let root = storage::app_toplevel(Path::new("."))
        .map_err(|e| text(e.into()))?
        .ok_or("not inside a git repository")?;
    let manifest = config::load(&root.join(".hive/project.yaml"))
        .map_err(|e| e.strip_root(&root).to_string())?;
    Ok((root, manifest))
}

/// The controlling terminal, the only place an approval is read from.
fn open_tty() -> Option<(BufReader<File>, File)> {
    let tty = File::options()
        .read(true)
        .write(true)
        .open("/dev/tty")
        .ok()?;
    let out = tty.try_clone().ok()?;
    Some((BufReader::new(tty), out))
}

fn setup_cli(dry_run: bool) -> Result<(), String> {
    let (app_root, manifest) = app_manifest()?;
    let site = onboard::Site {
        app_root,
        ctx_path: context_path(Some(&manifest.project_id))?,
        state_dir: state_dir()?,
    };
    let mut tty = if dry_run { None } else { open_tty() };
    let tty = tty.as_mut().map(|(input, output)| Tty { input, output });
    let lines = onboard::setup(&site, &manifest, dry_run, tty).map_err(text)?;
    let mut stdout = std::io::stdout();
    lines
        .iter()
        .try_for_each(|line| writeln!(stdout, "{line}"))
        .map_err(|_| "cannot write to stdout".into())
}

fn doctor_cli() -> Result<(), String> {
    let git = Git {
        program: "git".into(),
        root: ".".into(),
    };
    let mut lines = vec![match git.call(&["--version"]) {
        Ok(out) if out.status.success() => (true, "ok git".to_string()),
        _ => (false, "missing git".to_string()),
    }];
    match app_manifest() {
        Err(e) => lines.push((false, format!("missing manifest: {e}"))),
        Ok((app_root, manifest)) => {
            lines.push((true, format!("ok manifest: {}", manifest.project_key)));
            let site = onboard::Site {
                app_root: app_root.clone(),
                ctx_path: context_path(Some(&manifest.project_id))?,
                state_dir: state_dir()?,
            };
            lines.extend(onboard::doctor_context(&site, &manifest));
            let home = PathBuf::from(
                std::env::var_os("HOME")
                    .filter(|v| !v.is_empty())
                    .ok_or("HOME: required")?,
            );
            let path_env = std::env::var_os("PATH");
            for adapter in [hooks::Adapter::Claude, hooks::Adapter::Codex] {
                let bin = std::env::var_os(attach::target(adapter).bin_env)
                    .filter(|v| !v.is_empty())
                    .map(PathBuf::from);
                let (ok, agent) =
                    attach::doctor(adapter, &app_root, &home, bin, path_env.as_deref());
                lines.extend(agent.into_iter().map(|line| (ok, line)));
            }
        }
    }
    let mut stdout = std::io::stdout();
    lines
        .iter()
        .try_for_each(|(_, line)| writeln!(stdout, "{line}"))
        .map_err(|_| "cannot write to stdout")?;
    match lines.iter().all(|(ok, _)| *ok) {
        true => Ok(()),
        false => Err("hive doctor: problems found".into()),
    }
}

fn context_repo() -> Result<ContextRepo, String> {
    let git = Git {
        program: "git".into(),
        root: ctx_root()?,
    };
    ContextRepo::new(git).map_err(|e| text(e.into()))
}

/// Git in the current directory, the app repo. `None` if it exits non-zero.
fn app_git(args: &[&str]) -> Result<Option<String>, String> {
    let output = Process::new("git")
        .args(args)
        .env("GIT_LITERAL_PATHSPECS", "1")
        .stdin(Stdio::null())
        .output()
        .map_err(|_| "cannot run git")?;
    if !output.status.success() {
        return Ok(None);
    }
    let mut text = String::from_utf8(output.stdout).map_err(|_| "git output is not valid UTF-8")?;
    if text.ends_with('\n') {
        text.pop();
    }
    Ok(Some(text))
}

/// A missing name or email stays empty, which the domain refuses.
fn author() -> Result<Author, String> {
    Ok(Author {
        name: app_git(&["config", "--get", "user.name"])?.unwrap_or_default(),
        email: app_git(&["config", "--get", "user.email"])?.unwrap_or_default(),
    })
}

/// `hive hook dispatch`: payload on stdin, reply on stdout and stderr, exit code from the decision.
fn hook_dispatch(adapter: &str, context: Option<PathBuf>) -> ExitCode {
    let reply = hook_reply(adapter, context);
    let _ = std::io::stdout().write_all(reply.stdout.as_bytes());
    let _ = std::io::stderr().write_all(reply.stderr.as_bytes());
    ExitCode::from(reply.exit)
}

fn hook_reply(adapter: &str, context: Option<PathBuf>) -> Reply {
    let failed = |stderr: String| Reply {
        exit: 2,
        stdout: String::new(),
        stderr,
    };
    let adapter = match hooks::Adapter::parse(adapter) {
        Ok(adapter) => adapter,
        Err(e) => return failed(format!("{e}\n")),
    };
    let mut payload = Vec::new();
    let read = std::io::stdin()
        .take(hooks::MAX_PAYLOAD as u64 + 1)
        .read_to_end(&mut payload);
    if read.is_err() {
        return failed("cannot read stdin\n".into());
    }
    let site = hook_site(context);
    let dir = state_dir().map_err(DomainError::Context);
    // A load error leaves no receipt, so the hook reports a gap instead of trusting.
    let receipt = site
        .as_ref()
        .ok()
        .and_then(|site| site.project_id.as_deref())
        .zip(dir.as_ref().ok())
        .and_then(|(id, dir)| security::load_receipt(dir, id).ok().flatten())
        .map(|r| r.trust());
    let inputs = hooks::Inputs {
        adapter,
        payload: &payload,
        site,
        receipt: receipt.as_ref(),
        state_dir: dir,
        origin: std::env::var("HIVE_HOOK_ORIGIN").ok(),
        dedup_wait: hooks::DEDUP_WAIT,
    };
    match hooks::dispatch(inputs) {
        Ok(eval) => hooks::reply(&eval.decision),
        Err(e) => failed(format!("{e}\n")),
    }
}

fn hook_site(context: Option<PathBuf>) -> Result<hooks::Site, DomainError> {
    let ctx_root = match context {
        Some(dir) => context_dir(Some(dir.into_os_string())).map_err(String::from),
        None => ctx_root(),
    }
    .map_err(DomainError::Context)?;
    let ctx = ContextRepo::new(Git {
        program: "git".into(),
        root: ctx_root.clone(),
    })?;
    let app_root = storage::app_toplevel(Path::new("."))?
        .ok_or_else(|| domain::context("not inside a git repository"))?;
    let project_id = domain::project_id(&Project::locate(&app_root)?)?;
    Ok(hooks::Site {
        ctx,
        ctx_root,
        app_root,
        project_id,
    })
}

/// `hive attach|detach --agent claude-code|codex`, in the app repo. Detach without `--agent`
/// covers every agent.
fn attach_cli(agent: Option<&str>, verb: Verb) -> Result<(), String> {
    let adapters = match agent {
        Some(agent) => vec![hooks::Adapter::parse(agent).map_err(|e| e.to_string())?],
        None => vec![hooks::Adapter::Claude, hooks::Adapter::Codex],
    };
    let mut lines = Vec::new();
    for adapter in adapters {
        lines.extend(attach::run(&attach_inputs(adapter)?, verb).map_err(text)?);
    }
    let mut stdout = std::io::stdout();
    lines
        .iter()
        .try_for_each(|line| writeln!(stdout, "{line}"))
        .map_err(|_| "cannot write to stdout".into())
}

fn attach_inputs(adapter: hooks::Adapter) -> Result<AttachInputs, String> {
    let ctx_root = ctx_root()?;
    let app_root = storage::app_toplevel(Path::new("."))
        .map_err(|e| text(e.into()))?
        .ok_or("not inside a git repository")?;
    let project = Project::locate(&app_root).map_err(text)?;
    let set = |key: &str| std::env::var_os(key).filter(|v| !v.is_empty());
    Ok(AttachInputs {
        adapter,
        project_id: domain::project_id(&project).map_err(text)?,
        state_dir: state_dir()?,
        home: set("HOME").ok_or("HOME: required")?.into(),
        hive_bin: std::env::current_exe()
            .and_then(std::fs::canonicalize)
            .map_err(|_| "cannot locate the hive binary")?,
        provider_bin: set(attach::target(adapter).bin_env).map(PathBuf::from),
        path_env: std::env::var_os("PATH"),
        app_root,
        ctx_root,
    })
}

/// The state dir is only needed, and only resolved, for a project with a manifest.
fn cli_receipt(project: &Project) -> Result<Option<TrustReceipt>, String> {
    if domain::project_id(project).map_err(text)?.is_none() {
        return Ok(None);
    }
    domain::receipt(project, &state_dir()?).map_err(text)
}

/// `hive run ...`: composes `runtime::*` ops.
fn run_command(command: RunCommand) -> Result<ExitCode, String> {
    // The TTY check comes before anything else, and the refusal before the journal exists.
    if let RunCommand::Approve { run, .. } = &command {
        confirm_run_id(run)?;
    }
    let manifest = app_manifest().ok().map(|(_, m)| m);
    let receipt = match &manifest {
        Some(m) => {
            security::load_receipt(&state_dir()?, &m.project_id).map_err(|e| text(e.into()))?
        }
        None => None,
    };
    let receipt = receipt
        .ok_or_else(|| text(TrustError::Missing.into()))?
        .trust();
    let ctx_root = ctx_root()?;
    let repo = ContextRepo::new(Git {
        program: "git".into(),
        root: ctx_root.clone(),
    })
    .map_err(|e| text(e.into()))?;
    let app_root = storage::app_toplevel(Path::new("."))
        .map_err(|e| text(e.into()))?
        .ok_or("not inside a git repository")?;
    let project = Project::locate(&app_root).map_err(text)?;
    let project_id = domain::project_id(&project)
        .map_err(text)?
        .ok_or("run commands need a schema-2 project manifest")?;
    let app = Git {
        program: "git".into(),
        root: app_root.clone(),
    };
    let journal = Journal::open(&state_dir()?, &project_id, &[&ctx_root, &app_root])
        .map_err(|e| text(e.into()))?;
    let author = author()?;
    let now = || {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs())
    };
    let env = Env {
        ctx: &repo,
        app: &app,
        project_id: &project_id,
        workflow: "standard",
        journal: &journal,
        receipt: Some(&receipt),
        owner: format!("{} <{}>", author.name, author.email),
        now: &now,
    };
    // With no origin every command stays local.
    let publishes = matches!(
        command,
        RunCommand::Start { .. }
            | RunCommand::Claim { .. }
            | RunCommand::Advance { .. }
            | RunCommand::Block { .. }
            | RunCommand::Unblock { .. }
            | RunCommand::Abandon { .. }
    );
    let (output, code) = if publishes && repo.shared().map_err(|e| text(e.into()))? {
        let branch = manifest
            .map(|m| m.context.branch)
            .ok_or("run commands need a schema-2 project manifest")?;
        let op_id = match command.op() {
            Some(op) => op.to_string(),
            None => onboard::new_uuid().map_err(text)?,
        };
        let shared = runtime::Shared {
            project: &project,
            branch: &branch,
            actor: &author,
            op_id: &op_id,
        };
        run_shared(&env, &shared, command)?
    } else {
        (run_op(&env, command).map_err(text)?, ExitCode::SUCCESS)
    };
    std::io::stdout()
        .write_all(output.as_bytes())
        .map_err(|_| "cannot write to stdout")?;
    Ok(code)
}

/// Pulls first; `stale` says that failed, so the content is from the local commit.
fn read_json(repo: &ContextRepo, path: String) -> Result<String, String> {
    let shared = repo.shared().map_err(|e| text(e.into()))?;
    let stale = shared && repo.refresh().is_err();
    let read = domain::read(repo, ReadRequest { path }).map_err(text)?;
    let commit = repo.head().map_err(|e| text(e.into()))?;
    let value = serde_json::json!({
        "content": read.content,
        "version": read.version,
        "commit": commit,
        "shared": shared,
        "stale": stale,
    });
    Ok(format!("{value}\n"))
}

impl RunCommand {
    fn op(&self) -> Option<&str> {
        match self {
            Self::Start { op, .. }
            | Self::Claim { op, .. }
            | Self::Advance { op, .. }
            | Self::Block { op, .. }
            | Self::Unblock { op, .. }
            | Self::Abandon { op, .. } => op.as_deref(),
            _ => None,
        }
    }
}

/// The ops that reach origin.
fn run_shared(
    env: &Env,
    sh: &runtime::Shared,
    command: RunCommand,
) -> Result<(String, ExitCode), String> {
    let advance = |run: &str, rev, epoch, mv| {
        runtime::advance_shared(env, sh, run, rev, epoch, mv)
            .map(|published| show_published(published, show))
            .map_err(text)
    };
    match command {
        RunCommand::Start { ticket, .. } => runtime::start_shared(env, sh, &ticket)
            .map(|published| show_published(published, show))
            .map_err(text),
        RunCommand::Claim { run, yes, .. } => {
            let holding = runtime::holding(env, Some(sh), &run).map_err(text)?;
            let holder = confirm_takeover(holding, yes)?;
            let published =
                runtime::claim_shared(env, sh, &run, holder.as_deref()).map_err(text)?;
            Ok(show_published(published, |t| {
                format!(
                    "run: {}\nowner: {}\nepoch: {}\n{}",
                    t.run,
                    printable(&t.owner),
                    t.epoch,
                    from_line(t.from.as_deref())
                )
            }))
        }
        RunCommand::Advance {
            run,
            rev,
            epoch,
            to,
            rework,
            complete,
            ..
        } => advance(
            &run,
            rev,
            epoch,
            chosen(to, rework, complete).map_err(text)?,
        ),
        RunCommand::Block {
            run, rev, epoch, ..
        } => advance(&run, rev, epoch, Move::Block),
        RunCommand::Unblock {
            run, rev, epoch, ..
        } => advance(&run, rev, epoch, Move::Unblock),
        RunCommand::Abandon {
            run, rev, epoch, ..
        } => advance(&run, rev, epoch, Move::Abandon),
        _ => Err(text(DomainError::Internal)),
    }
}

/// An outcome origin has not confirmed exits 75 (try again), naming the op id to replay.
fn show_published<R>(published: Published<R>, show: impl Fn(&R) -> String) -> (String, ExitCode) {
    let unconfirmed = |status: &str, op_id: String| {
        let op_id = serde_json::Value::from(op_id);
        let line = format!("{{\"status\":\"{status}\",\"op_id\":{op_id}}}\n");
        (line, ExitCode::from(75))
    };
    match published {
        Published::Committed { op_id, result, .. } => (
            format!("{}op_id: {op_id}\n", show(&result)),
            ExitCode::SUCCESS,
        ),
        Published::Pending { op_id } => unconfirmed("pending", op_id),
        Published::Unknown { op_id } => unconfirmed("unknown", op_id),
    }
}

/// Names from the shared repo reach a terminal without control characters.
fn printable(text: &str) -> String {
    text.chars().filter(|c| !c.is_control()).collect()
}

fn from_line(from: Option<&str>) -> String {
    let from = from.map_or_else(
        || "(none; already yours, nothing taken over)".into(),
        printable,
    );
    format!("from: {from}\n")
}

/// The holder the user agreed to replace, or `None` when the run is already theirs.
fn confirm_takeover(holding: Holding, yes: bool) -> Result<Option<String>, String> {
    let (ticket, owner) = match holding {
        Holding::Mine => return Ok(None),
        Holding::Replay(from) => return Ok(from),
        Holding::Other { ticket, owner } => (ticket, owner),
    };
    if yes {
        return Ok(Some(owner));
    }
    let who = format!("{ticket} is being worked on by {}", printable(&owner));
    let stdin = std::io::stdin();
    if !stdin.is_terminal() {
        return Err(format!("{who}; pass --yes to take over"));
    }
    eprint!("{who}. Take over? (y/N) ");
    let mut typed = String::new();
    stdin
        .read_line(&mut typed)
        .map_err(|_| "cannot read stdin")?;
    matches!(typed.trim(), "y" | "yes")
        .then_some(Some(owner))
        .ok_or_else(|| "not taken over".into())
}

fn chosen(to: Option<String>, rework: Option<String>, complete: bool) -> Result<Move, DomainError> {
    match (to, rework, complete) {
        (Some(stage), None, false) => Ok(Move::Advance(stage)),
        (None, Some(stage), false) => Ok(Move::Rework(stage)),
        (None, None, true) => Ok(Move::Complete),
        _ => Err(domain::context("choose one of --to, --rework, --complete")),
    }
}

fn run_op(env: &Env, command: RunCommand) -> Result<String, DomainError> {
    let view = match command {
        RunCommand::Start { ticket, .. } => runtime::start(env, &ticket)?,
        RunCommand::Status { ticket } => runtime::status(env, &ticket)?,
        RunCommand::Claim { run, yes, .. } => {
            let holder = confirm_takeover(runtime::holding(env, None, &run)?, yes)
                .map_err(DomainError::Context)?;
            let view = runtime::claim(env, &run, holder.as_deref())?;
            return Ok(format!("{}{}", show(&view), from_line(holder.as_deref())));
        }
        RunCommand::Advance {
            run,
            rev,
            epoch,
            to,
            rework,
            complete,
            ..
        } => {
            let mv = chosen(to, rework, complete)?;
            runtime::advance(env, &run, rev, epoch, mv)?
        }
        RunCommand::Verify {
            run,
            epoch,
            command,
        } => {
            let cancel = std::sync::atomic::AtomicBool::new(false);
            let attempt = runtime::verify(env, &run, epoch, &command, &cancel)?;
            return Ok(format!(
                "command: {}\noutcome: {:?}\n",
                attempt.command, attempt.outcome
            ));
        }
        RunCommand::Approve { run, rev } => {
            runtime::approve(env, &run, rev)?;
            return Ok("approved\n".into());
        }
        RunCommand::Block {
            run, rev, epoch, ..
        } => runtime::block(env, &run, rev, epoch)?,
        RunCommand::Unblock {
            run, rev, epoch, ..
        } => runtime::unblock(env, &run, rev, epoch)?,
        RunCommand::Abandon {
            run, rev, epoch, ..
        } => runtime::abandon(env, &run, rev, epoch)?,
        RunCommand::TicketStatus { ticket, status } => {
            let to: TicketStatus = serde_json::from_value(serde_json::Value::String(status))
                .map_err(|_| domain::context("unknown ticket status"))?;
            let now = runtime::set_ticket_status(env, &ticket, to)?;
            return Ok(format!("ticket_status: {now:?}\n"));
        }
    };
    Ok(show(&view))
}

fn show(v: &RunView) -> String {
    format!(
        "run: {}\nticket: {}\nstage: {}\nstatus: {:?}\nrevision: {}\nepoch: {}\nticket_status: {:?}\ninterrupted: {}\n",
        v.run,
        v.ticket,
        v.stage,
        v.status,
        v.revision,
        v.epoch,
        v.ticket_status,
        v.interrupted.join(",")
    )
}

/// Approval is a human act: a terminal on stdin, and the run id typed back.
fn confirm_run_id(run: &str) -> Result<(), String> {
    let stdin = std::io::stdin();
    if !stdin.is_terminal() {
        return Err("approve requires an interactive terminal".into());
    }
    eprint!("type the run id to approve: ");
    let mut typed = String::new();
    stdin
        .read_line(&mut typed)
        .map_err(|_| "cannot read stdin")?;
    (typed.trim() == run)
        .then_some(())
        .ok_or_else(|| "run id does not match".into())
}

/// `HIVE_STATE_DIR`, else `$HOME/.hive/state`.
pub(crate) fn state_dir() -> Result<PathBuf, String> {
    if let Some(dir) = std::env::var_os("HIVE_STATE_DIR").filter(|d| !d.is_empty()) {
        return Ok(dir.into());
    }
    std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(|h| PathBuf::from(h).join(".hive/state"))
        .ok_or_else(|| "HIVE_STATE_DIR or HOME: required".into())
}
