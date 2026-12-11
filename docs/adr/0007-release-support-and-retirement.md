# ADR 0007: Release, support and retirement

- Status: Accepted (approved 2026-12-11 at fec9389)
- Date: 2026-12-10
- Ticket: HIVE-024 (AC8, AC11)
- The 90-day v1 security-fix window was **decided** by the maintainer on 2026-12-10 (HIVE-024 design Approval section). The ADR as a whole was approved on 2026-12-11 at fec9389.

## Context

v1 is published on npm as `hive-collab-context` 0.1.0. v2 ships as a Rust binary (ADR 0002, 0003). Users need to know how long v1 is maintained and when it goes away.

## Decision

- Channels: v1 on npm (`hive-collab-context`); 2.0 on GitHub Releases with a checksum manifest.
- Versioning: v1 stays `0.x`/`1.x` on npm; 2.0 ships as `2.0.0` and follows semver.
- Support window (decided 2026-12-10): **v1 gets security fixes only until 90 days after 2.0 GA.** No new features on v1. Fixes to v1 after the Phase 0 pin are tracked in `migration/fix-ledger.md` and ported to 2.0 or marked not applicable.
- Retirement: removing or archiving the TypeScript code is a separate approval (HIVE-035) and happens only after the support window ends and the 2.0 fixture suite passes.
- A v1 npm release that includes HIVE-036 or HIVE-037 is out of scope for Phase 0.

## Alternatives considered

1. 30 days: too short for teams that migrate per project. 
2. 180 days: doubles maintenance of two implementations.
3. Support v1 indefinitely: contradicts the migration goal.
4. No support promise: leaves security fixes undefined.

## Consequences

- Two release pipelines for the length of the window.
- The policy is restated in `migration/release-policy.md`.
- Changing the number needs maintainer approval recorded in this ADR.
