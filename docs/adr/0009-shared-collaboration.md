# ADR 0009: Shared collaboration

- Status: Accepted
- Date: 2026-12-19
- Ticket: HIVE-031

## Context

Several clones of one context repo can work the same ticket, so they need one agreed owner and run state.

## Decision
- Authority: origin on `context.branch` is the authority.
- Transactions: one commit holds the change plus `ops/<id>.json`. A replay returns the stored result.
- Outcomes: `committed`, `pending` or `unknown`. `pending` and `unknown` exit with code 75.
- Ownership: one owner, no expiry. Takeover asks a y/N prompt and bumps the epoch.
- Import on claim: the new holder drops local evidence, so it re-verifies.
- Guard: `runs/`, `ops/` and `active_run` are protected by the guard.
- Reads: `read --json` reports `stale`. Plain `hive read` output is unchanged.
- Actor: the actor is `git config` user, which is advisory. Anyone with direct git push access bypasses Hive, so host branch protection is the real control.
