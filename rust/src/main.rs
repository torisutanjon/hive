mod cli;
mod commands;
mod config;
mod context;
mod domain;
mod evidence;
mod journal;
mod machine;
mod mcp;
mod security;
mod serve;
mod storage;
mod workflow;

fn main() -> std::process::ExitCode {
    cli::run()
}
