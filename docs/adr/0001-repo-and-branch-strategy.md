# ADR 0001: Repo and branch strategy

- Status: Accepted (approved 2026-12-11 at fec9389)
- Date: 2026-12-10
- Ticket: HIVE-024 (AC8, AC12)
- Deciders: maintainer (Tristan); decision recorded 2026-12-10, approved 2026-12-11 at fec9389

## Context

The Rust migration spec (section 2) calls for a long-lived `feat/hive-v2-rust` integration branch. The v1 TypeScript code keeps changing on `develop` (for example HIVE-036 and HIVE-037), and every ticket is reviewed as its own pull request.

## Decision

- Hive 2.0 lives in the same repository as v1.
- Every 2.0 ticket gets its own branch off `develop` (`HIVE-NNN/<slug>`) and its own PR into `develop`. There is no `feat/hive-v2-rust` integration branch. This deviates from migration spec section 2, by the maintainer's decision of 2026-12-10.
- The Rust crate lives in `rust/` until cutover (ADR 0006).
- Baseline tags are proposals until the maintainer creates them: `v0.1.0` at `fdd04e3` (matches published npm 0.1.0) and `hive-v1-baseline` at the pin `174193ab7d8e76f40da1e9eab691d25eabb2b336` (`migration/baseline.md`).
- v1 fixes made after the pin are listed in `migration/fix-ledger.md`; the baseline is not re-pinned.

## Alternatives considered

1. Long-lived integration branch (migration spec section 2). Rejected: it hides Rust work from `develop` for months, forces large merges, and doubles the review of every v1 fix.
2. A separate repository for Rust. Rejected: fixtures, ADRs and the legacy code must be compared side by side, and one issue tracker is simpler.
3. Rewrite in place on `develop` without `rust/`. Rejected: mixes the two implementations in one build.

## Consequences

- Small reviewable PRs; v1 stays releasable from `develop`.
- CI must run the yarn gates always and the cargo gates once `rust/` exists (ticket standing gates).
- Contributors must keep `rust/` out of the npm package (`package.json` `files` allow-list already does).
- Risk R-01: v1 changes after the pin must go through the fix ledger.
