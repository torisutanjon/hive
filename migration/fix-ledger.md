# v1 fix ledger

Pinned SHA: 174193ab7d8e76f40da1e9eab691d25eabb2b336. v1 fixes that land after the pin are tracked here instead of re-pinning the baseline (ADR 0001, risk R-01). Status values: `ported` (the fix is in Hive 2.0), `not applicable` (2.0 does not have the code or behavior), `outstanding` (not yet decided or done). When a v1 fix changes a behavior covered by a fixture, update that fixture in the same change and name it in the notes.

| Fix commit | Ticket | Status | Notes |
|------------|--------|--------|-------|
| 34715b7 (HIVE-037 merge, PR #25) | HIVE-037 guard gaps (PowerShell/Monitor, onFailure, git branch allowlist) | ported | Developed in a separate worktree. Affects HOOK-CLAUDE-* and TIERS-BUILTIN-001 fixtures and threat-model items T-HOOK-01 to 03 and T-HOOK-05. Outstanding = not yet ported to 2.0. HIVE-028 ports the PowerShell/Monitor tools and the `git branch` allowlist into the 2.0 `guard_tool` (rust/src/hooks/guard.rs); `onFailure: block` lands with attach in HIVE-044, so the row stays outstanding. HIVE-044: `hive attach --agent claude` writes `onFailure: block` on Claude Code 2.1.295+ (rust/src/hooks/attach.rs), so all three gaps are ported. |
| candidate, no ticket yet | v1 writer exclusion: schema-version check that makes v1 refuse a newer schema, or a lock file (ADR 0004, T-GIT-03) | outstanding | Needed only if the cutover cannot rely on a manual stop-all-v1 step. Decide in ADR 0004. |
| ba2a32a | HIVE-040 v1 `resolveForWrite` (src/context.ts) follows a dangling symlink into `.git` or outside the root | ported | v1 now rejects it like 2.0; added post-pin fixture GIT-SYMLINK-002 (compatibility row GIT-SYMLINK-002). |
| a2f27b1 | HIVE-045 v1 read-only Bash check allowed `rg --hostname-bin` and flags after test/lint runners | ported | 2.0 already denied both (HIVE-028, rust/src/hooks/guard.rs); v1 now matches. Added post-pin fixture HOOK-READONLY-001 (compatibility row HOOK-READONLY-001); HOOK-CLAUDE-002 Rust-target note updated. |

Commits on `develop` after the pin at the time of writing: `a57ba91` (PR #24, the HIVE-024 audit, titled HIVE-037 by mistake) and `34715b7` (PR #25, HIVE-037, the row above).
