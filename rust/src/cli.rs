use std::ffi::OsString;
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command as Process, ExitCode, Stdio};

use clap::{Parser, Subcommand};

use crate::domain::{
    self, Author, DeleteRequest, DomainError, Project, ReadRequest, WriteRequest, WriteResult,
};
use crate::serve;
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
    /// Serve the context repo over MCP
    #[command(hide = true)]
    Serve,
}

pub fn run() -> ExitCode {
    let Some(command) = Cli::parse().command else {
        return ExitCode::SUCCESS;
    };
    let result = match command {
        Command::Serve => return serve::run(),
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
            report(domain::write(&repo, &project, None, request).map_err(text)?)
        }
        Command::Delete { path, message } => {
            let project = Project::locate(Path::new(".")).map_err(text)?;
            let request = DeleteRequest {
                path,
                message,
                author: author()?,
            };
            report(domain::delete(&repo, &project, None, request).map_err(text)?)
        }
        Command::Serve => return Ok(()), // `run` handles it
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

fn context_repo() -> Result<ContextRepo, String> {
    let git = Git {
        program: "git".into(),
        root: context_dir(std::env::var_os("HIVE_CONTEXT_DIR"))?,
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
