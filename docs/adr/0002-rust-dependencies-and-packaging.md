# ADR 0002: Rust dependencies and packaging

- Status: Accepted (approved 2026-12-11)
- Date: 2026-12-10
- Ticket: HIVE-024

## Context

Hive is a single Rust binary. The dependency set must be current, maintained and free of known advisories, and the YAML parser must follow the YAML 1.2 core schema (`TRUE` and `NULL` are not strings).

## Decision

- Crates: rmcp (pinned `=3.13.0`, streamable HTTP server), clap 4, serde, serde_json, tokio, hyper, regex, thiserror 2, sha2 0.11, rustix (unix), tempfile 3 (dev).
- YAML parser: **serde-saphyr 3.0** with `strict_booleans` and `no_schema`, nullable fields as `Option<String>`, minor version pinned. `serde_yaml` (archived) and `serde_yml` (RUSTSEC-2025-0068) are rejected.
- Toolchain: Rust 1.89, pinned in `rust-toolchain.toml`.
- Packaging: release binaries built in CI and published on GitHub Releases with a SHA-256 checksum manifest. Versions follow semver.
- Gate: `cargo deny check` and `cargo audit` run in CI.

## Alternatives considered

1. serde_norway or serde_yaml_ng: stale, libyaml backend.
2. saphyr plus hand-written mapping: active, but no serde, so more code to verify.
3. Hand-rolled JSON-RPC instead of rmcp: avoids rmcp churn but re-implements the transport security that rmcp advisories cover.

## Consequences

- Users do not build from source.
- serde-saphyr is a young dependency; the YAML parsing tests in `src/config.rs` are its acceptance tests.
- Transitive dependencies are locked in `Cargo.lock`.
