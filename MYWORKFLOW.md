# MYWORKFLOW

Working process for this repo. The loop itself lives in the maintainer's t-projects vault, `_system/WORKFLOW.md`, with its stage contracts.
This file only points to it and adds the Rust specifics.

## Commands

- `/t-start`: list the backlog (list only).
- `/t-new`: file a ticket.
- `/t-work <KEY>`: run the per-ticket loop.
- `/t-qa <KEY>`: run a QA round on a ticket.
- `/t-release`: release per the project strategy.
- `/t-end`: end the session and write the session note.

Nothing chains automatically. Work starts only on `/t-work`.

## Gates

Run in order and stop at the first failure:

1. `yarn type-check`
2. `yarn lint`
3. `yarn test`
4. `cargo fmt --manifest-path rust/Cargo.toml --all -- --check`
5. `cargo clippy --manifest-path rust/Cargo.toml --all-targets --locked -- -D warnings`
6. `cargo test --manifest-path rust/Cargo.toml --locked`
7. `cargo build --manifest-path rust/Cargo.toml --release --locked`

From `rust/` drop the manifest flag, e.g. `cargo build --release --locked`, as CI does.

CI also runs `cargo deny check` and `cargo audit` from `rust/`. Install cargo-deny and cargo-audit to run them locally.

## Security

Full list: `AGENTS.md`, section Security. In short:

- Never spawn a shell; run programs with a fixed argv.
- Contain every path inside its root, symlinks included.
- Only `DomainError` text reaches clients.
- No tokens, paths or stderr in logs.
- `unsafe` is forbidden.
- No new crate without a stated reason.
- Build and test with `--locked`.

## Boundaries

- The brain plans, reads and verifies. It never edits.
- Hands do the edits: careful hands for designed changes, mechanical hands for renames and commands.
- Never `git push`, `git pull` or `git fetch`.
- Commits read `HIVE-###: desc`, with no attribution lines.
- Every change has a ticket.
- Ticket status lives in the vault ticket note.
