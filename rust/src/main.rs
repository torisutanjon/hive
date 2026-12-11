mod cli;
mod config;
mod domain;
mod mcp;
mod security;
mod storage;

fn main() -> std::process::ExitCode {
    cli::run()
}
