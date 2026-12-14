mod cli;
mod config;
mod domain;
mod mcp;
mod security;
mod serve;
mod storage;
mod workflow;

fn main() -> std::process::ExitCode {
    cli::run()
}
