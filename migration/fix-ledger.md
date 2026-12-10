# v1 fix ledger

Pinned SHA: 174193ab7d8e76f40da1e9eab691d25eabb2b336. v1 fixes that land after the pin are tracked here instead of re-pinning the baseline (ADR 0001, risk R-01). Status values: `ported` (the fix is in Hive 2.0), `not applicable` (2.0 does not have the code or behavior), `outstanding` (not yet decided or done). When a v1 fix changes a behavior covered by a fixture, update that fixture in the same change and name it in the notes.

| Fix commit | Ticket | Status | Notes |
|------------|--------|--------|-------|
| HIVE-037/guard-gaps (merge commit filled when the PR merges) | HIVE-037 guard gaps (PowerShell/Monitor, onFailure) | outstanding | Developed in a separate worktree. Affects HOOK-CLAUDE-* and TIERS-BUILTIN-001 fixtures and threat-model items T-HOOK-01 to 03. |

Commits on `develop` after the pin at the time of writing: none other than the HIVE-024 audit branch itself.
