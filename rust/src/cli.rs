use clap::Parser;

#[derive(Parser)]
#[command(name = "hive", version, about)]
struct Cli {}

pub fn run() {
    Cli::parse();
}
