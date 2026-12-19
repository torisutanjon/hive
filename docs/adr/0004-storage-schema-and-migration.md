# ADR 0004: Storage, schema and migration (the migration ADR)

- Status: Accepted (approved 2026-12-11 at fec9389)
- Date: 2026-12-10
- Ticket: HIVE-024 (AC5, AC8)

## Context

v1 keeps shared context in a separate git repo (`~/.hive/<owner>/<repo>`; layout `project.md`, `tickets/`, `specs/`, `decisions/`, `sessions/`, `claims/`, `workflow/`) and `~/.hive/config.json` (contexts, projects, providers). `project.md` front matter carries `ticket_key`. There is no schema version. Git is the source of truth; there is no database.

## Decision (migration approach)

1. The context repo stays separate from the application repo and remains the source of truth, in git.
2. Add `schema_version` to `project.md` (absent means 1). 2.0 reads schema 1 and 2.
3. Migration is explicit and dry-run first: `hive migrate --dry-run` prints every file change; `hive migrate` applies it as one commit authored by the user, after creating a backup ref (`refs/hive/pre-migrate-<date>`).
4. v1 and v2 never write at the same time. v1 has no cross-process lock (only an in-process promise chain, src/repo.ts:50-56) and no schema check, so v1 cannot be made to refuse by 2.0 alone. Until v1 changes, exclusion is a manual step: the cutover runbook starts with "stop every v1 server that uses this context repo" and `hive migrate` asks for that confirmation. Amended 2026-12-11 (HIVE-038): 2.0 reads and writes schema 1. `schema_version` lives in the application repo's `.hive/project.yaml` (absent means schema 1), not in the context repo's `project.md` as decision 2 says. Two possible v1 changes would make exclusion enforceable: a schema-version check that makes v1 refuse a newer schema, or a lock file. Either is a fix-ledger candidate (`migration/fix-ledger.md`) and an unresolved blocker below.
5. `~/.hive/config.json` is read as is; 2.0 may write new keys but keeps the v1 keys so v1 still starts.
6. Ticket numbering, attribution and message formats are preserved (rows GIT-TICKETNUM-001, GIT-AUTHOR-001).

## Compatibility and rollout

Phased: (a) 2.0 reads and writes schema 1 behind the compatibility layer; (b) opt-in `hive migrate` to schema 2; (c) schema 2 default for new repos; (d) v1 support window per ADR 0007. Fixtures run against both versions through the rollout.

## Rollback

- Before migration: nothing changed.
- After the migration commit is made but **not pushed**: a local `git reset --hard refs/hive/pre-migrate-<date>` in the context repo is valid, because no other clone has the commit.
- After it is pushed (the default for a shared origin): the default rollback is a **pushed revert commit of the migration commit** (`hive migrate --rollback`). Automatic rollback is allowed only when no commit follows the migration commit on the shared branch. If any commit follows it, the command refuses and rollback is a manual, maintainer-approved procedure: stop all writers, then convert or consciously discard the later schema-2 changes. History is kept and nothing is force-pushed. A reset does not work here, because v1 writes with `git pull --rebase` (src/repo.ts:80-93, retry loop :94-123) and would pull the migration commit straight back.
- A coordinated force-push of the pre-migration state is an exceptional procedure that needs explicit maintainer approval each time, with every user's clone reset by hand. It is not part of the default flow.
- After rollback, start v1 (after the manual stop step above is reversed).

## Alternatives considered

1. Migrate lazily on first write. Rejected: surprises users and breaks the "never both writers" rule.
2. Move state into SQLite. Rejected for now: git history is the audit trail and the sync mechanism; SQLite may serve as a local index only (open item).
3. In-place edits without a backup ref. Rejected: no local rollback before the push.
4. Rollback by reset and force-push as the default. Rejected: rewrites shared history and v1 clones pull the migration commit back.

## Consequences

- Writer exclusion between v1 and v2 is manual until v1 gains a schema check or lock file; a cross-process lock is also new work for 2.0 (T-GIT-03).
- Users on a shared origin must migrate together; the migration commit is pushed like any write.

## Unresolved blockers

- Exact schema 2 manifest fields (stage contracts, `ticket_key` location).
- Closed: whether SQLite is needed at all; if so, `bundled` versus system library. Decided in [ADR 0008](0008-durable-workflow-runtime.md): the runtime uses a local append-only journal, not SQLite (ADR 0002 only verifies the crate; risk R-10).
- Excluding v1 writers: either the manual stop-all-v1 runbook step, or a v1 change (schema-version check that refuses a newer schema, or a lock file), recorded as a fix-ledger candidate.
- Multi-user migration coordination on a shared origin.
- HIVE-035 for retiring the TypeScript code. (The 90-day support window in ADR 0007 is decided.)

## Amendment 2026-12-19 (HIVE-033)

This amendment replaces the parts of the decision and rollback sections that it contradicts.

- The marker is `schema.json` = `{"schema_version":2}` in the context repo, not a key in `project.md`.
- The backup is a git bundle at `<state>/migrate/<project_id>/<src>.bundle` (directory 0700, file 0600), not a ref.
- Publishing is the review branch `hive/migrate-<src12>`, merged without squash. Rollback is the review branch `hive/rollback-<src12>`, refused once the tree changed after the migration. Nothing is force-pushed.
- A digest is the sha256 over the sorted `path\0sha256hex(content)\n` of every tracked file at the commit. The plan id is the first 16 hex characters of sha256(`hive-migrate-v1\0` src `\0` source digest `\0` target digest).
- v1 refuses a marked context from the HIVE-034 release on (`src/repo.ts`). No patched v1 is released (HIVE-034 decision 2); cutover relies on branch protection, accepted risk R-17.
- `ticket_key` stays in `project.md`.

The procedure is in [the runbook](../migrate-runbook.md).
