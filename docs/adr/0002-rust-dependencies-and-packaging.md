# ADR 0002: Rust dependencies and packaging

- Status: Accepted (approved 2026-12-11 at fec9389)
- Date: 2026-12-10
- Ticket: HIVE-024 (AC5, AC8)
- Evidence: `migration/verification-matrix.md` (retrieved 2026-12-10)

## Context

Hive 2.0 is a Rust binary. The dependency set must be current, maintained and free of known advisories, and the YAML parser must replace the npm `yaml` package without changing how `project.md` is read (YAML 1.2 core schema; `TRUE` and `NULL` are not strings).

## Decision

- Crates (versions and MSRV in the verification matrix): rmcp 3.13.0 (stdio via `transport-io`, streamable HTTP via `transport-streamable-http-server`), clap 4.6.10, serde 1.0.230, serde_json 1.0.157 or later, tokio 1.54.1, tracing with tracing-subscriber 0.3.20 or later, thiserror 2, anyhow 1.0.103 or later, sha2 0.11, tempfile 3 (dev).
- YAML parser: **serde-saphyr 3.0.0** with `strict_booleans: true`, nullable fields as `Option<String>`, minor version pinned. Fallback: serde_norway. `serde_yaml` (archived) and `serde_yml` (RUSTSEC-2025-0068) are rejected.
- Amendment (approved 2026-12-11, HIVE-025): also set `no_schema: true`; with `strict_booleans` alone an unquoted `TRUE` is read into a `String` field as text, unlike v1.
- SQLite (rusqlite 0.44.0) is verified but its use is not decided here (ADR 0004). If used, `bundled` needs a C compiler in CI.
- Toolchain: pin Rust 1.89 in `rust-toolchain.toml`.
- Packaging: release binaries built per target in CI and published on GitHub Releases with a checksum manifest (SHA-256). The npm package `hive-collab-context` stays the v1 channel (ADR 0003).
- Gate: `cargo audit` and `cargo deny` run in CI from the first `Cargo.lock`.

## Alternatives considered

1. serde_norway or serde_yaml_ng: stale, libyaml backend. Fallback only.
2. saphyr or yaml-rust2 plus hand-written mapping: active, but no serde, so more code to verify.
3. Official MCP SDK versus hand-rolled JSON-RPC: hand-rolled avoids rmcp churn but re-implements the transport security that rmcp advisories cover.
4. Ship through npm as a binary wrapper: keeps `npx`, but couples releases to Node and contradicts the single-binary goal.

## Consequences

- MSRV floor about 1.89 (matrix); users do not build from source.
- serde-saphyr is a young dependency; the SEED-QUOTEDKEY-001 and `project.md` fixtures are its acceptance tests (risk R-02).
- rmcp must be 3.13.0 or later (advisories, risk R-03).
- Transitive dependencies are locked in `rust/Cargo.lock`; the CI `rust` job runs `cargo deny check` (`rust/deny.toml`) and `cargo audit` on it (risk R-11).
