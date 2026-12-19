@AGENTS.md

## Development commands

cargo is the build tool.

- `cargo fmt --all -- --check`
- `cargo clippy --all-targets --locked -- -D warnings`
- `cargo test --locked`
- `cargo build --release --locked`

CI also runs `cargo deny check` and `cargo audit` from the repo root. Install cargo-deny and cargo-audit first, then run `cargo deny check && cargo audit`.

## Architecture overview

- The repo root is the Hive crate (package `hive`, edition 2024): clap CLI, hyper front plus rmcp MCP server, tokio runtime, serde / serde-saphyr / serde_json, sha2.
- Modules in `src`: `cli` (clap commands, `hive` entry), `config` (project manifest and profiles), `context` (ICM context bundle: catalogs, reads, validation, digest), `domain` (read/write/delete/revert request and result types), `mcp` (rmcp MCP handler and tools), `security` (trust receipt checks), `serve` (`hive serve`, startup and HTTP front), `storage` (safe path resolution and git-backed context repo), `workflow` (shared workflow prompts). Also `agents`, `collab`, `commands`, `evidence`, `hooks`, `journal`, `loops`, `machine`, `mount`, `onboard`, `runtime`.
- `seed/` is the initial context content embedded in the binary; decisions are in `docs/adr/`.

## Test-driven development

Write the failing test first: `cargo test --locked`. Unit tests live in module `tests` files (e.g. `src/storage/tests.rs`), CLI tests in `tests/cli.rs`, fixtures in `tests/fixtures`.

## Conventions

Code conventions and security rules live in `AGENTS.md`; do not copy them here.
