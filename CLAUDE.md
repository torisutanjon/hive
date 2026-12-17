@AGENTS.md

## Development commands

yarn is the package manager.

- `yarn type-check`, `yarn lint`, `yarn test` (v1, TypeScript)
- `cargo fmt --manifest-path rust/Cargo.toml --all -- --check`
- `cargo clippy --manifest-path rust/Cargo.toml --all-targets --locked -- -D warnings`
- `cargo test --manifest-path rust/Cargo.toml --locked`
- `cargo build --manifest-path rust/Cargo.toml --release --locked`

CI also runs `cargo deny check` and `cargo audit` from `rust/`. Install cargo-deny and cargo-audit first, then run `cd rust && cargo deny check && cargo audit`.

## Architecture overview

- `rust/` is the Hive 2.0 crate (package `hive`, edition 2024): clap CLI, hyper front plus rmcp MCP server, tokio runtime, serde / serde-saphyr / serde_json, sha2.
- Modules in `rust/src`: `cli` (clap commands, `hive` entry), `config` (project manifest and profiles), `context` (ICM context bundle: catalogs, reads, validation, digest), `domain` (read/write/delete/revert request and result types), `mcp` (rmcp MCP handler and tools), `security` (trust receipt checks), `serve` (`hive serve`, startup and HTTP front), `storage` (safe path resolution and git-backed context repo), `workflow` (shared workflows ported from v1 `src/workflow.ts`).
- `src/` is the TypeScript v1 implementation (CLI, MCP server, config, context, workflow, install, seed), tested with vitest in `test/`.
- Until cutover both coexist. Per `docs/adr/0006-final-layout.md`, `rust/` moves to the repo root at cutover, so these paths change then.
- Update `migration/compatibility.md` and `migration/fix-ledger.md` for any rows your change touches.

## Test-driven development

Write the failing test first. v1: vitest (`yarn test`). Rust: `cargo test --manifest-path rust/Cargo.toml --locked`. Unit tests live in module `tests` files (e.g. `rust/src/storage/tests.rs`), CLI tests in `rust/tests/cli.rs`, fixtures in `rust/tests/fixtures`.

## Conventions

Code conventions and security rules live in `AGENTS.md`; do not copy them here.
