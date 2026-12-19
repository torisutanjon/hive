If a file named MYWORKFLOW.md exists in the repo root, read it at the start of the session and follow it.

<!-- BEGIN:hive -->
## Hive

Shared project context (tickets, specs, decisions, sessions) lives in Hive, MCP server `hive-torisutanjon-hive-context-sample`. Start it with `hive serve`, run from the app repo with `HIVE_CONTEXT_DIR`, `HIVE_TOKENS` and `PORT` set (see `README.md`).

- Start a session: call `hive_workflow` with name `start`.
- File a ticket: `hive_workflow` with name `new` and `{ "title": "…" }`.
- Work a ticket: `hive_workflow` with name `work` and `{ "key": "…" }`.
- End a session: `hive_workflow` with name `end`.

### Tier rules
- The brain plans, reads and verifies. It never edits files.
- Careful hands do designed changes, tests and diagnosed fixes.
- Mechanical hands do renames, pattern edits, boilerplate and running commands.
- A dispatch names the files, the change and how to verify it.
- Hands push back when the spec is wrong.
<!-- END:hive -->

### Code conventions
- **No nested if/else.** Use guard clauses with early return; use `switch` when branching on one value across three or more cases.
- Rust: edition 2024, MSRV 1.89 (`rust-toolchain.toml`); `cargo clippy` and `cargo fmt` clean.
- `unsafe_code = "forbid"` in `Cargo.toml`; no `unsafe`.
- Errors are `thiserror` enums.
- No `unwrap`/`expect` in new non-test code (convention, not lint-enforced; existing code is not audited).
- No `set_var`.
- Handle mutex poison with `unwrap_or_else(PoisonError::into_inner)`.
- Blocking work inside tokio goes through `spawn_blocking`.
- Every git call goes through `storage::Git` (test code excepted); it sets `GIT_LITERAL_PATHSPECS=1`.
- YAML parsing goes through `config::yaml_options()`; quote generated YAML strings (`TRUE`/`NULL` parse as bool/null).
- Validate external input into typed `serde` structs at trust boundaries.
- `.git` path checks are ASCII-case-insensitive and run on the real (symlink-resolved) path; reject dangling symlinks.
- Pass `--no-renames` to git when a path list must be complete.
- In tests, never probe-then-rebind a port; pass the bound listener in.

### Security
- Only `DomainError`'s Display reaches a client; tokens, absolute paths, stderr and argv never appear in replies or logs.
- Never attach a token-bearing child error as a cause.
- Spawn a command with a fixed executable plus argv, never a shell.
- Path containment holds including through symlinks.
- No new crate unless the plan says why; builds and tests use `--locked`.
- `rmcp` stays pinned (`=3.13.0`).
