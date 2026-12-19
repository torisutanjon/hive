# Release report: v1.0.0

Go decision and release authorization: Tristan (maintainer), 2026-12-20. The maintainer creates and pushes the tag.

## Sign-offs

- Security: approved. Risk R-17 no longer applies.
- Binary release: approved.

## Known issues

1. A context clone failure prints only `internal error`.
2. `context.remote` must be SSH.
3. `hive run start` needs `hive run ticket-status <ticket> ready` first.
4. The Codex hook does not run until it is trusted with `/hooks`.
5. Newer agent versions are not in the [hook capability matrix](hook-capabilities.md).
6. The guard blocks `hive` commands for the brain.

## Pre-release evidence (historical)

Built before the version was renumbered: the binary at commit `2b0c1bf`, and a golden live run on 2026-12-19. v1.0.0 itself has not been run through it.
