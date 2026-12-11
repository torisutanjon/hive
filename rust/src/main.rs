mod cli;
mod config;
mod domain;
mod mcp;
mod security;
mod storage;
#[cfg_attr(not(test), allow(dead_code))] // HIVE-041 handler
mod workflow;

fn main() -> std::process::ExitCode {
    cli::run()
}
