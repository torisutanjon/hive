# ADR 0006: Final layout

- Status: Accepted (approved 2026-12-11 at fec9389)
- Date: 2026-12-10
- Ticket: HIVE-024 (AC8)

## Context

ADR 0001 keeps Rust in `rust/` while v1 stays on `develop`. After 2.0 is accepted, the repository needs one primary implementation at the root.

## Decision

- Until cutover: `src/`, `hooks/`, `seed/`, `test/` (v1) and `rust/` (2.0); `migration/` and `docs/adr/` hold the audit.
- At cutover, `rust/` moves to the repository root (`Cargo.toml`, `src/`, `tests/`) in the same reviewed change that moves the TypeScript code to a `legacy/` directory or removes it, as the maintainer decides under HIVE-035. The cutover is one PR that is reviewable as renames plus the stated deletions.
- `seed/` content moves into the Rust crate (embedded) with the same files; `migration/fixtures/` stays at its path and is replayed by `cargo test`.
- `docs/adr/` and `migration/` stay.
- Release tags follow ADR 0007.

## Alternatives considered

1. Cargo workspace from day one at the root. Rejected: mixes two toolchains at the root while v1 still ships.
2. Never move `rust/`. Rejected: leaves the product in a subdirectory and complicates packaging paths.
3. Move TypeScript and Rust in separate PRs. Rejected: leaves a broken intermediate layout.

## Consequences

- CI paths change at cutover; the standing gates list in each ticket changes with it.
- Retiring the TypeScript code needs its own approval (HIVE-035).
