# ADR 0003: Legacy compatibility and versioning

- Status: Accepted (approved 2026-12-11 at fec9389)
- Date: 2026-12-10
- Ticket: HIVE-024 (AC8)
- Evidence: `migration/compatibility.md`, `migration/fixtures/`

## Context

Agents, scripts and `AGENTS.md` blocks call the v1 tool names (`hive_whoami`, `hive_list`, `hive_read`, `hive_search`, `hive_write`, `hive_delete`, `hive_history`, `hive_revert`, `hive_new_ticket`, `hive_workflow`) with fixed schemas, error texts and git attribution. The compatibility matrix records 107 behaviors, each with `preserve`, `migrate` or `retire`.

## Decision

- Hive 2.0 ships as version `2.0.0` with the binary name `hive`. The v1 bin `hive-collab-context` does not collide.
- The ten v1 tool names stay registered behind a compatibility layer with the same schemas, error text and attribution for every `preserve` row. `migrate` rows change form only as the matrix says (workflow rendering to stage contracts, `project.md` to a manifest, HTTP transport to rmcp). `retire` rows are dropped with the named reason.
- npm `hive-collab-context` stays the v1 channel; 2.0 is distributed through GitHub Releases (ADR 0002, 0007).
- The contract fixtures are the acceptance suite: a Rust runner replays the same JSON (`migration/fixtures/README.md`); `migrate` rows keep their fixture as the legacy record and gain a 2.0 expectation.
- A `preserve` row may change only through a new ADR.
- The one `migrate` row that fixes a v1 bug is INSTALL-PIPED-001 (piped stdin closes readline before the ticket-key question). 2.0 takes the key from a flag or stdin without racing the clone; the v1 fixture stays as the legacy record and gains a 2.0 expectation.

## Alternatives considered

1. Clean break with new tool names. Rejected: breaks every registered agent and prompt.
2. Version the tools (`hive_read_v2`). Rejected: doubles the surface for no user benefit.
3. Keep v1 and v2 as one npm package. Rejected: the Rust binary is not an npm package (ADR 0002).

## Consequences

- The compatibility layer must be tested per row; fixtures give that for 94 of 107 rows, the other 13 carry a stated reason.
- v1 users migrate on their schedule; v1 support ends per ADR 0007.

## Note, 2026-12-14 (HIVE-041)

GIT-DIVERGED-001 stays the v1 record. 2.0 refuses an uncommitted tree before pulling (`expect_v2`). GIT-DIVERGED-002 covers a committed local change. Approved 2026-12-11.
