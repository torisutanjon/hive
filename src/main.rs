mod agents;
mod cli;
mod collab;
mod commands;
mod config;
mod context;
mod domain;
mod evidence;
mod hooks;
mod journal;
mod loops;
mod machine;
mod mcp;
mod migrate;
mod mount;
mod onboard;
mod runtime;
mod security;
mod serve;
mod storage;
mod workflow;

fn main() -> std::process::ExitCode {
    cli::run()
}
