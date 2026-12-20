# ADR 0005: Adapter trust boundaries

- Status: Accepted (approved 2026-12-11)
- Date: 2026-12-10
- Ticket: HIVE-024

## Context

Hive enforces "the brain plans, hands edit" through provider hooks and text rules. Provider hooks have gaps: unlisted tools, fail-open hooks without `onFailure: "block"`, `agent_type` set on the main thread under `--agent`, Codex hook trust and fail-open outputs, and unguarded MCP tools. Hooks run in the provider's process, on payloads the provider writes.

## Decision

- Hooks are advisory controls, not an OS security boundary. Documentation and the CLI say so.
- Unknown capabilities count as false: an unlisted tool, an unknown provider version or an untrusted hook is reported as not enforced, never as enforced ([hook capability matrix](../hook-capabilities.md)).
- Each provider has its own adapter with its own version-gated tool list and matcher.
- Caller identity is `agent_type` plus, where documented, `agent_id`; `model` never grants rights.
- MCP tools are open to any valid token and attributed.
- The guard is a subcommand of the binary (`hive hook dispatch`), not a copied script.
- `hive attach` never replaces a user's own guard and never writes through links.

## Alternatives considered

1. Claim hook enforcement as a security feature. Rejected: Codex trust, fail-open outputs and `--agent` make that untrue.
2. Run agents in OS sandboxes ourselves. Rejected: out of scope for Hive and provider-specific.
3. No guard, text rules only. Rejected: loses the strongest practical protection.

## Consequences

- `hive doctor` output must be honest per provider.
- Adapter version gates need maintenance as providers change.
