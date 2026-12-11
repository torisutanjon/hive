use std::io::{ErrorKind, Read, Write};
use std::path::PathBuf;
use std::process::{Command as Process, ExitCode, Stdio};

use clap::{Parser, Subcommand};

use crate::config;
use crate::domain::{
    self, Author, DeleteRequest, DomainError, ReadRequest, WriteRequest, WriteResult,
};
use crate::security::TrustContext;
use crate::storage::{ContextRepo, Git};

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
    Read { path: String },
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
}

pub fn run() -> ExitCode {
    let Some(command) = Cli::parse().command else {
        return ExitCode::SUCCESS;
    };
    match execute(command) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("{message}");
            ExitCode::FAILURE
        }
    }
}

/// An error is the whole message for stderr.
fn execute(command: Command) -> Result<(), String> {
    let repo = context_repo()?;
    let output = match command {
        Command::Read { path } => {
            domain::read(&repo, ReadRequest { path })
                .map_err(text)?
                .content
        }
        Command::Write {
            path,
            message,
            base,
        } => {
            let gate = gate()?;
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
            let trust = gate.as_ref().map(|expected| (expected, None));
            report(domain::write(&repo, trust, request).map_err(text)?)
        }
        Command::Delete { path, message } => {
            let gate = gate()?;
            let request = DeleteRequest {
                path,
                message,
                author: author()?,
            };
            let trust = gate.as_ref().map(|expected| (expected, None));
            report(domain::delete(&repo, trust, request).map_err(text)?)
        }
    };
    let mut stdout = std::io::stdout();
    stdout
        .write_all(output.as_bytes())
        .and_then(|()| stdout.flush())
        .map_err(|_| "cannot write to stdout".into())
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

/// `HIVE_CONTEXT_DIR`, checked as v1 does (src/config.ts).
fn context_repo() -> Result<ContextRepo, String> {
    let dir = std::env::var_os("HIVE_CONTEXT_DIR")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .ok_or("HIVE_CONTEXT_DIR: required")?;
    if !dir.is_dir() {
        return Err("HIVE_CONTEXT_DIR: not an existing directory".into());
    }
    if !dir.join(".git").exists() {
        return Err("HIVE_CONTEXT_DIR: not a git repository (no .git)".into());
    }
    let git = Git {
        program: "git".into(),
        root: dir
            .canonicalize()
            .map_err(|_| "HIVE_CONTEXT_DIR: cannot access directory")?,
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

/// What a receipt must match, or `None` if the app repo has no manifest (schema 1).
/// Fails closed: anything but a plainly absent manifest must load.
fn gate() -> Result<Option<TrustContext>, String> {
    let top = app_git(&["rev-parse", "--show-toplevel"])?
        .ok_or("not inside a git repository; cannot tell whether this project is gated")?;
    let dir = PathBuf::from(top).join(".hive");
    let path = dir.join("project.yaml");
    // A symlinked `.hive` is never "absent": `load` refuses it.
    if !dir.is_symlink()
        && path
            .symlink_metadata()
            .is_err_and(|e| e.kind() == ErrorKind::NotFound)
    {
        return Ok(None);
    }
    let manifest = config::load(&path).map_err(|e| e.to_string())?;
    Ok(Some(TrustContext {
        project_id: manifest.project_id,
        // No receipts until HIVE-030; a missing one is refused before this is compared.
        bundle_hash: String::new(),
    }))
}
