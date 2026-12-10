# Proposed release and support policy

Status: proposal. The 90-day window below was decided by the maintainer on 2026-12-10; the policy as a whole stays a proposal until the approval record (G8) exists. The Approval section of `migration/compatibility.md` is pending G8. Pinned v1 SHA: 174193ab7d8e76f40da1e9eab691d25eabb2b336.

## Channels

| Channel | Carries | Notes |
|---------|---------|-------|
| npm `hive-collab-context` | v1 (TypeScript), bin `hive-collab-context` | Latest published 0.1.0 (`migration/baseline.md`). Stays the v1 channel. |
| GitHub Releases | Hive 2.0 (Rust), bin `hive` | Per-target binaries with a SHA-256 checksum manifest (ADR 0002). |

## Versioning

- v1 keeps its npm versions. 2.0 ships as `2.0.0` and follows semver (ADR 0003).
- Baseline tag proposals, not created: `v0.1.0` at `fdd04e3` and `hive-v1-baseline` at the pin.

## Support window

- v1 gets **security fixes only until 90 days after 2.0 GA**; no new v1 features (ADR 0007; window decided 2026-12-10).
- Fixes to v1 after the pin are recorded in `migration/fix-ledger.md` and ported to 2.0 or marked not applicable.
- Hook and provider changes (for example HIVE-037) count as security fixes.

## Retirement gate

Retiring the TypeScript implementation is a separate approval, HIVE-035. It requires: the support window has ended, the full fixture suite (`migration/fixtures/`) passes against 2.0, the migration path (ADR 0004) has been used on at least one real context repo, and the maintainer approves.
