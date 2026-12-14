# Verification matrix

Pinned v1 SHA: 174193ab7d8e76f40da1e9eab691d25eabb2b336. Retrieval date for every external fact below: **2026-12-10**. The facts were gathered by the audit research for HIVE-024 (crates.io API, RustSec advisory-db `main`, official hook docs, openai/codex source) and handed to this goal; the author of this file did not re-fetch them. Re-verify before each dependency is added to a `Cargo.toml`.

Confidence marks: **high** = read from the registry API or a tagged source; **medium/NN%** = read from a branch or inferred.

## 1. Rust dependencies

Source for versions, dates, licenses and MSRV (`rust-version`): `https://crates.io/api/v1/crates/<crate>` (human page `https://crates.io/crates/<crate>`). Source for advisories: `https://github.com/rustsec/advisory-db` (`main`) and `https://rustsec.org/advisories/<ID>.html`.

| Crate | Latest (published) | License | MSRV | Feature, toolchain and native-build constraints | Advisories |
|-------|--------------------|---------|------|--------------------------------------------------|------------|
| rmcp | 3.13.0 (2026-12-09) | Apache-2.0 | 1.88 | Defaults: `base64`, `chrono`, `macros`, `server`. stdio needs `transport-io`. Streamable HTTP server needs `transport-streamable-http-server` (and `-session` for sessions). Targets MCP spec 2026-07-28 with back-compat to 2024-11-05 (85%: read from `main`, not a tag). | RUSTSEC-2026-0189 (DNS rebinding, HTTP server; fixed 1.4.0 or later), -0461 (fixed 3.6.0 or later), -0457 (3.7.0 or later), -0462 (3.9.0 or later). All clear at 3.13.0. |
| clap | 4.6.10 (2026-11-24) | MIT OR Apache-2.0 | 1.85 | `derive` feature for the CLI. | none noted |
| serde | 1.0.230 (2026-12-08) | MIT OR Apache-2.0 | 1.71 | `derive` feature. | none noted |
| serde_json | 1.0.157 (2026-12-07) | MIT OR Apache-2.0 | 1.71 | Pin 1.0.157 or later. | RUSTSEC-2026-0649, -0650 (fixed 1.0.157); -0659 (fixed 1.0.156) |
| tokio | 1.54.2 (`rust/Cargo.lock`; requirement 1.54.1) | MIT | 1.85 | `rt-multi-thread`, `macros`, `net`, `time`. Avoid 1.54.0 (yanked). | RUSTSEC-2026-0384 (1.54.0 yanked; fixed 1.54.1); RUSTSEC-2026-0386 (fixed 1.53.3 or later) |
| rusqlite | 0.44.0 (2026-12-10) | MIT | 1.89.0 | `bundled` compiles SQLite through `cc` and needs a C compiler; without it, system `libsqlite3` is linked. `libsqlite3-sys` 0.41 clears RUSTSEC-2026-0459 (CVE-2026-119375). | RUSTSEC-2026-0459 (clear at 0.44.0) |
| tracing | 0.1.44 (2025-12-18) | MIT | 1.65 | Use with `tracing-subscriber` 0.3.20 or later. | RUSTSEC-2025-0055 (`tracing-subscriber` below 0.3.20) |
| thiserror | 2.0.21 | MIT OR Apache-2.0 | 1.77 | | none noted |
| anyhow | 1.0.105 | MIT OR Apache-2.0 | 1.68 | Use 1.0.103 or later. | RUSTSEC-2026-0190 (below 1.0.103) |
| sha2 | 0.11.3 | MIT OR Apache-2.0 | 1.88 | 0.11 changed API compared with 0.10 (digest traits); v1 versions are sha256 hex, so output must match the fixtures. | none noted |
| tempfile | 3.27.0 | MIT OR Apache-2.0 | 1.63 | dev and runtime temp dirs. | none noted |
| regex | 1.13.2 | MIT OR Apache-2.0 | 1.65 | Default features. Workflow `pattern` via `regex::bytes` with Unicode off; `size_limit` 1 MiB. | none noted |
| hyper | 1.13.1 (2026-12-07) | MIT | 1.63 | `server`, `http1`. HTTP front for `hive serve`. Retrieved 2026-12-14. | Past hyper advisories (2016 to 2022) are all fixed by 0.14.12; none open at 1.13.1 (`cargo audit`, 2026-12-14) |
| hyper-util | 0.1.22 (2026-12-09) | MIT | 1.85 | `tokio` feature only, for `TokioIo`. Retrieved 2026-12-14. | none noted (`cargo audit`, 2026-12-14) |
| http-body-util | 0.1.5 (2026-08-12) | MIT | 1.61 | Body types for the HTTP front. Retrieved 2026-12-14. | none noted (`cargo audit`, 2026-12-14) |

**Overall MSRV floor: about Rust 1.89** (rusqlite 0.44.0 needs 1.89.0; serde-saphyr 3.0.0 needs 1.89).

Gaps (labelled, not hidden):
- `rust/Cargo.lock` exists since HIVE-025. `cargo audit` and `cargo deny check` passed locally on 2026-12-11 and run in CI (risk R-11). Crates added later need a new run.
- The rmcp MCP spec-version statement (85%) was read from `main`, not a release tag.
- Whether 2.0 needs SQLite at all is open (ADR 0004); rusqlite is verified because AC5 lists it, not because it is decided.
- Version numbers are point-in-time; recheck on the day each crate is added.

## 2. YAML parser

v1 reads front matter with the npm `yaml` package (YAML 1.2 core schema), so `TRUE`, `FALSE` and `NULL` parse as boolean or null, which is why the seed quotes the key (TRAPS; fixture SEED-QUOTEDKEY-001).

| Candidate | Version / state | Verdict |
|-----------|-----------------|---------|
| serde_yaml | deprecated and archived 2024-03-25; backend `unsafe-libyaml` unmaintained (RUSTSEC-2024-0449) | avoid |
| serde_yml | archived; RUSTSEC-2025-0068 (unsound, no fix) | avoid |
| serde_norway | 0.9.42, stale; c2rust (libyaml) backend | fallback (60% confidence) |
| serde_yaml_ng | stale | avoid |
| saphyr | 0.4.1, active, no serde integration | not enough alone |
| yaml-rust2 | 0.13.2, active, no serde integration | not enough alone |
| **serde-saphyr** | **3.0.0 (2026-12-06)**, MSRV 1.89, MIT OR Apache-2.0, pure Rust, `unsafe` forbidden, input budgets | **accepted** (ADR 0002; 80% confidence) |

Decision (ADR 0002): **serde-saphyr 3.0.0** with `strict_booleans: true` to match YAML 1.2 core behavior as read by the npm `yaml` package. Nullable fields are `Option<String>` (a `NULL` value into a plain `String` is an error unless `null_as_string` is set). Risk: option churn between 3.x minors, so pin the minor version. Source: `https://crates.io/crates/serde-saphyr` and its repository, retrieved 2026-12-10. Acceptance test before ADR 0002 is approved: parse every seeded `project.md` and the SEED-* fixtures with the chosen parser and compare to the fixture expectations. HIVE-025 runs this for `seed/project.md` and SEED-QUOTEDKEY-001 in rust/src/config.rs (`yaml_matches_v1`), with `no_schema: true` as well.

## 3. Hook contracts compared with `hooks/guard.mjs` at the pin

Sources (retrieved 2026-12-10): Claude Code `https://code.claude.com/docs/en/hooks.md`; Codex `https://learn.chatgpt.com/docs/hooks`; Codex source `https://github.com/openai/codex` tags `rust-v0.170.0` and `rust-v0.175.0` (notably `exec_command.rs`, `pre_tool_use_payload`).

| Topic | Claude Code (docs) | Codex (docs and source) | v1 guard at the pin | Match? |
|-------|--------------------|-------------------------|---------------------|--------|
| Event used | `PreToolUse` (also lists `SubagentStart`, `Stop`) | `PreToolUse` | Registered under `PreToolUse` only (src/tiers.ts:161,179) | yes |
| Input fields | `tool_name`, `tool_input`, `tool_use_id`, common fields incl. `agent_id` and `agent_type` ("present when the session uses `--agent` or inside a subagent") | `tool_name`, `tool_input`, `tool_use_id` and common fields; `agent_type` not documented for tool events (optional in the 0.170.0 bundled schema; seen live in HIVE-018) | reads `tool_name`, `tool_input.command`, `agent_type` (hooks/guard.mjs:42-48) | partial: Codex `agent_type` relies on undocumented behavior |
| Edit tool names | `Edit`, `Write`, `NotebookEdit`, `MultiEdit`, `Bash`; `PowerShell` is also a shell tool; `Monitor` reaches the guard only via the `Bash` matcher on 2.1.314 or later | `Bash`, `apply_patch`; unified exec reports `tool_name` `Bash` | `claude`: Edit, Write, NotebookEdit, MultiEdit, Bash; `codex`: Bash, apply_patch (guard.mjs:5-8); any other tool is allowed (:45) | **mismatch** at the pin on Claude (`PowerShell`, `Monitor`): T-HOOK-01; fixed by HIVE-037 (`34715b7`); MCP tools still not covered |
| Deny semantics | exit code 2 blocks the call and sends stderr to Claude; JSON `permissionDecision` may be `allow`, `deny`, `ask`, `defer` | exit code 2 denies | exit 2 with stderr message (guard.mjs:61-64); no JSON output | yes (exit 2 path) |
| Failure semantics | command hooks fail open on crash, timeout or any non-2 exit unless the hook object has `"onFailure": "block"` (Claude Code 2.1.295 or later); default timeout 600 s | unsupported hook JSON output fails open; hooks are skipped until trusted in `/hooks` and again after any change (trust keyed to the hook hash) | installer writes `{type:'command', command}` with no `onFailure` (src/tiers.ts:99); bad stdin is denied (guard.mjs:54-59) | **mismatch** at the pin: fail-open on crash/timeout (T-HOOK-02); fixed by HIVE-037 (`34715b7`) on Claude Code 2.1.295 or later, older versions still fail open; Codex trust (T-HOOK-06) |
| Subagents | hooks fire inside subagents; `agent_type` set on the main thread under `--agent` | subagent sandbox is not per-agent; `write_stdin` into an approved shell is not re-checked | uses `agent_type` against the hands list (guard.mjs:46-47) | **limits**: T-HOOK-03, T-HOOK-06 |
| Registration | `settings.local.json` `hooks.PreToolUse[]` with `matcher` | `.codex/hooks.json` with `matcher` regex | `Edit\|Write\|NotebookEdit\|MultiEdit\|Bash`; `^(Bash\|apply_patch)$` (src/tiers.ts:161,179) | yes, Claude list incomplete |

Mismatches are tracked in `migration/threat-model.md` (T-HOOK-01 to 06), `migration/risk-register.md` (R-05, R-06) and the v1 follow-up ticket HIVE-037, merged to `develop` as `34715b7` (`migration/fix-ledger.md`); the pin still has those gaps. The fixtures HOOK-* freeze today's decisions; after HIVE-037 they change only with a ledger entry.
