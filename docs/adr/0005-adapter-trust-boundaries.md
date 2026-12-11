# ADR 0005: Adapter trust boundaries

- Status: Accepted (approved 2026-12-11 at fec9389)
- Date: 2026-12-10
- Ticket: HIVE-024 (AC8)
- Evidence: `migration/threat-model.md` (T-HOOK-01 to 08, T-MCP-06, T-TIER-01 to 04), `migration/verification-matrix.md` section 3

## Context

v1 enforces "the brain plans, hands edit" through provider hooks (`hooks/guard.mjs`) and text rules. The audit found: Claude matcher gaps (`PowerShell`), fail-open hooks without `onFailure: "block"`, `agent_type` set on the main thread under `--agent`, Codex hook trust and fail-open outputs, and unguarded MCP tools. Hooks run in the provider's process, on payloads the provider writes.

## Decision

- Hooks are advisory controls, not an OS security boundary. Documentation and the CLI say so.
- Two profiles per adapter: **strict** (the adapter enforces deny rules, writes `onFailure: "block"` where supported, and `hive doctor` reports anything unverified) and **advisory** (rules as text only, for user-defined providers and unsupported versions).
- Unknown capabilities count as false: an unlisted tool, an unknown provider version or an untrusted hook is reported as not enforced, never as enforced.
- Each provider has its own adapter with its own version-gated tool list and matcher, tested against the fixtures per provider (matrix section 3). Default-deny for unknown write-capable tools in strict mode.
- Caller identity is `agent_type` plus, where documented, `agent_id`; `model` never grants rights (as in v1).
- MCP tools: decide per tool whether a role check is needed (T-MCP-06); the default is that writes stay open to any valid token and are attributed.
- The guard ships as a subcommand of the signed binary (`hive guard`), not a copied script (T-HOOK-08).
- The installer never replaces a user's own guard and never writes through links (preserve rows).

## Alternatives considered

1. Claim hook enforcement as a security feature. Rejected: Codex trust, fail-open outputs and `--agent` make that untrue.
2. Run agents in OS sandboxes ourselves. Rejected: out of scope for Hive and provider-specific.
3. No guard, text rules only. Rejected: loses the strongest practical protection.

## Consequences

- Doctor output must be honest per provider; Codex shows "trust unknown" until verified.
- Adapter version gates need maintenance as providers change (risk R-06).
- HIVE-037 fixes the v1 equivalents; the 2.0 adapter carries the lessons.
