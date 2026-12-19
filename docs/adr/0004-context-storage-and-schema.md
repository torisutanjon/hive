# ADR 0004: Context storage and schema

- Status: Accepted (approved 2026-12-11)
- Date: 2026-12-10
- Ticket: HIVE-024

## Context

A team's shared context (policy, workflows, tickets, specs, decisions, runs) must be readable by people, synced between machines and attributable.

## Decision

1. The context lives in its own git repo, separate from the application repo, and git is the source of truth. There is no database.
2. The application repo names it in `.hive/project.yaml` (`schema_version: 2`); the context repo carries the marker `schema.json` = `{"schema_version":2}`. A marked context refuses mutations from a project that has no manifest.
3. Every change is one commit authored by the developer who made it.
4. In-flight run state is a local journal, not SQLite ([ADR 0008](0008-durable-workflow-runtime.md)).

## Alternatives considered

1. A database as the store. Rejected: git history is the audit trail and the sync mechanism.

## Consequences

- Sharing and history come from git; host branch protection is the real access control.
