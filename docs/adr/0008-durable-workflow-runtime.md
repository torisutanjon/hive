# ADR 0008: Durable workflow runtime persistence

- Status: Proposed
- Date: 2026-12-17
- Ticket: HIVE-027 (AC6)
- Closes: the "Whether SQLite is needed" blocker in ADR 0004

## Context

The workflow runtime keeps in-flight state: run position, revision, lease, attempts, evidence, approvals and ticket status. It must survive a crash, reject concurrent writers, and never let an interrupted command count as a pass. ADR 0004 left open whether SQLite is needed; ADR 0004 alternative 2 limits SQLite to a local index.

## Decision

Chosen: a local append-only journal using only the standard library (`serde_json` and `sha2` are already dependencies).

- Layout: `$HIVE_STATE_DIR` (default `$HOME/.hive/state`)`/<project_id>/journal.jsonl`, file mode 0600, directory mode 0700. The journal must not sit inside the app repo or the context repo, and must be on a Linux filesystem. WSL drvfs is unsupported.
- Line format: one line per transaction, `{"v":1,"seq":N,"sum":sha256(body),"body":[Event...]}`.
- Transactions: one record is one transaction. A transaction either appears whole or not at all; there is no partial record.
- Locking: a writer holds `File::lock` across replay, validate, append and `sync_data`. Readers use `lock_shared`.
- Crash recovery: a torn tail (last line without a newline, or with a bad checksum) is ignored on replay and truncated by the next writer under the lock. A bad record anywhere else is corrupt and the runtime fails closed.
- Attempt policy: `AttemptStarted` without `AttemptFinished` is Interrupted on replay. It is never re-run and never satisfies a gate. Status reports it and the user re-runs verify. Orphaned grandchildren after a SIGKILL of hive are not killed after a restart; they are reported.
- Ticket status lives in the journal, its only writable authority, and drifts from `tickets/*.md` until HIVE-031 projects it.
- Claim and takeover: every run op is fenced by the lease (owner, epoch). Ownership never expires (HIVE-031 R3). `hive run claim` is a no-op for the holder. Any other owner takes over at once after confirming the holder (a `(y/N)` prompt, or `--yes`; HIVE-031 R7), which bumps the epoch, and the old epoch is then fenced. A takeover is refused while the prior owner's dispatch group is alive.
- Manual ticket status edges outside a run are only `draft`<->`ready`, `draft`->`cancelled`, `ready`->`cancelled`, and `in_review`->`done` when the ticket's latest run is complete. `in_progress`, `blocked` and `in_review` change only through run moves, and a ticket with a live run takes no manual move.
- Trust receipt interface: every runtime operation calls `security::check(receipt, expected)` with `expected.bundle_hash` set to the real bundle digest. HIVE-030 issues receipts: `hive setup` asks on `/dev/tty` and writes `<state_dir>/trust/<project_id>.json` (0600); there is no env or flag bypass.
- Approvals and lease identity are advisory: the owner is the app git `user.name <email>`, so the control is same-user, not cryptographic. The lease epoch is the fencing token; an attempt result with a stale epoch is ignored.
- Dependency: `rustix` is added as a direct `[target.'cfg(unix)'.dependencies]` entry (`default-features = false`, features `std`, `process` and `fs`), already in `Cargo.lock` through `tempfile`. `process` is for process-group kill, which std cannot do and `unsafe_code = "forbid"` rules out doing by hand; `fs` is for the `O_NOFOLLOW|O_NONBLOCK` opens in the fingerprint. Nothing else. Fallback if it adds lockfile packages: spawn `kill -- -PGID` with fixed argv.

## Alternatives considered

1. rusqlite 0.44 bundled. Rejected now: it needs a C toolchain per target, adds about 1 MB, brings a native dependency into `cargo deny` and `cargo audit`, and WAL shared memory is unreliable on WSL drvfs. Switch trigger: indexed queries become necessary, or HIVE-029 budgets make replay slow. Compaction is tried first, and the code leaves a `ponytail:` note at that point.
2. `run.md` in git as the store. Rejected as the store: it needs a commit and push per transition, schema-2 writes need receipts, attempts would become public, and shared transactions belong to HIVE-031.
3. Hybrid target (adopted as direction, not built here): `run.md` is the shared checkpoint and the journal is in-flight state. The projection between them is HIVE-031.

## Consequences

- Replay cost grows with journal length; compaction is the first lever and SQLite the second (see the switch trigger).
- Linux and WSL2 (Linux filesystem) only; non-unix verify reports commands unsupported.
- `File::lock` on drvfs is unverified, which is why the journal is required to sit on a Linux filesystem.
- Approval and lease identity can be forged by the same user; the runtime does not claim otherwise.
- Ticket status in the journal differs from ticket files until HIVE-031 lands.
