# ADR 0004: Storage, schema and migration (the migration ADR)

- Status: Proposed
- Date: 2026-12-10
- Ticket: HIVE-024 (AC5, AC8)

## Context

v1 keeps shared context in a separate git repo (`~/.hive/<owner>/<repo>`; layout `project.md`, `tickets/`, `specs/`, `decisions/`, `sessions/`, `claims/`, `workflow/`) and `~/.hive/config.json` (contexts, projects, providers). `project.md` front matter carries `ticket_key`. There is no schema version. Git is the source of truth; there is no database.

## Decision (proposed migration approach)

1. The context repo stays separate from the application repo and remains the source of truth, in git.
2. Add `schema_version` to `project.md` (absent means 1). 2.0 reads schema 1 and 2.
3. Migration is explicit and dry-run first: `hive migrate --dry-run` prints every file change; `hive migrate` applies it as one commit authored by the user, after creating a backup ref (`refs/hive/pre-migrate-<date>`).
4. v1 and v2 never write at the same time: migration refuses while a v1 server holds the repo (lock file) and v2 refuses schema 1 repos for writes until migrated.
5. `~/.hive/config.json` is read as is; 2.0 may write new keys but keeps the v1 keys so v1 still starts.
6. Ticket numbering, attribution and message formats are preserved (rows GIT-TICKETNUM-001, GIT-AUTHOR-001).

## Compatibility and rollout

Phased: (a) 2.0 reads and writes schema 1 behind the compatibility layer; (b) opt-in `hive migrate` to schema 2; (c) schema 2 default for new repos; (d) v1 support window per ADR 0007. Fixtures run against both versions through the rollout.

## Rollback

Before migration: nothing changed. After: `git reset --hard refs/hive/pre-migrate-<date>` in the context repo (or `hive migrate --rollback`, which does exactly that and refuses if later commits would be lost without `--force`), then start v1. The backup ref is pushed with the migration commit only on the user's confirmation.

## Alternatives considered

1. Migrate lazily on first write. Rejected: surprises users and breaks the "never both writers" rule.
2. Move state into SQLite. Rejected for now: git history is the audit trail and the sync mechanism; SQLite may serve as a local index only (open item).
3. In-place edits without a backup ref. Rejected: no rollback.

## Consequences

- A cross-process lock is new work (T-GIT-03).
- Users on a shared origin must migrate together; the migration commit is pushed like any write.

## Unresolved blockers

- Exact schema 2 manifest fields (stage contracts, `ticket_key` location).
- Whether SQLite is needed at all; if so, `bundled` versus system library (risk R-10).
- Multi-user migration coordination on a shared origin.
- Approval of ADR 0007 support window, and HIVE-035 for retiring the TypeScript code.
