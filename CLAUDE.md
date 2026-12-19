@AGENTS.md

## Development commands

yarn is the package manager.

- `yarn type-check`, `yarn lint`, `yarn test` in `legacy/` (v1, TypeScript)
- `cargo fmt --all -- --check`
- `cargo clippy --all-targets --locked -- -D warnings`
- `cargo test --locked`
- `cargo build --release --locked`

CI also runs `cargo deny check` and `cargo audit` from the repo root. Install cargo-deny and cargo-audit first, then run `cargo deny check && cargo audit`.

## Architecture overview

- The repo root is the Hive 2.0 crate (package `hive`, edition 2024): clap CLI, hyper front plus rmcp MCP server, tokio runtime, serde / serde-saphyr / serde_json, sha2.
- Modules in `src`: `cli` (clap commands, `hive` entry), `config` (project manifest and profiles), `context` (ICM context bundle: catalogs, reads, validation, digest), `domain` (read/write/delete/revert request and result types), `mcp` (rmcp MCP handler and tools), `security` (trust receipt checks), `serve` (`hive serve`, startup and HTTP front), `storage` (safe path resolution and git-backed context repo), `workflow` (shared workflows ported from v1 `legacy/src/workflow.ts`).
- `legacy/src/` is the TypeScript v1 implementation (CLI, MCP server, config, context, workflow, install, seed), tested with vitest in `legacy/test/`.
- Layout follows `docs/adr/0006-final-layout.md`; retiring `legacy/` needs its own approval (HIVE-035).
- Update `migration/compatibility.md` and `migration/fix-ledger.md` for any rows your change touches.

## Test-driven development

Write the failing test first. v1: vitest (`yarn test`). Rust: `cargo test --locked`. Unit tests live in module `tests` files (e.g. `src/storage/tests.rs`), CLI tests in `tests/cli.rs`, fixtures in `tests/fixtures`.

## Conventions

Code conventions and security rules live in `AGENTS.md`; do not copy them here.
