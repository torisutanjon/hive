# Hive v1 vs v2 benchmarks

One run of `migration/bench/bench.mjs` measures both versions on the same machine. The table and the ids above it are generated; the numbers are also in `migration/bench/results.json`.

## Reproduce

```
yarn install --frozen-lockfile                 # once, if node_modules is missing
(cd rust && cargo build --release --locked)
HIVE_V2_BIN=rust/target/release/hive HIVE_V2_COMMIT=$(git rev-parse HEAD) node migration/bench/bench.mjs   # about 5 minutes
```

Linux only (`/proc`). The script uses Node built-ins and temp directories only (it never reads the real `~/.hive`). It needs the network for the `npm install` behind the v1 installed size. It rebuilds `dist/` (gitignored) and leaves it freshly built. Compare runs by median and p95; absolute numbers depend on the machine.

## Environment

- Linux 6.18.58.1-microsoft-standard-WSL2; WSL2 reference machine.
- CPU: 13th Gen Intel(R) Core(TM) i7-13700HX, 24 threads; RAM 15.479 GiB.
- Tool versions for a run are in `env` in `results.json`.
- The page cache cannot be dropped without root, so "cold" is not a cold disk (limitation).

## Definitions

v1 is `node dist/cli.js` and `node dist/index.js`; v2 is the release `hive` binary and `hive serve`.

- **cli_cold** (ms): `--help` in a new process with a new temporary `HOME` and cwd. v1 also rebuilds `dist/` with `tsc` before every sample; v2 has no build step.
- **cli_warm** (ms): runs 2 to 31 of `--help` with the same `HOME`; run 1 is discarded. Every run is a new process.
- **mcp_init** (ms): from spawning the server to receiving the `initialize` response (the request is sent after the `hive listening` line). 30 servers, started one by one in batches of 6. v1 runs from the repo root, v2 from a fresh `git init` app directory.
- **context_lookup** (ms): `hive_read` of `notes/a.md` over loopback HTTP, request sent to full response. 30 calls against one long-lived server.
- **mutation** (ms): `hive_write` of a new one-line file, same server, 30 calls. The server pulls, writes, commits and pushes to a local bare origin before it answers. Both versions accept `tools/call` over raw HTTP without a prior `initialize` on the connection.
- **hook_allow**, **hook_deny** (ms): wall time of one hook process, one discarded warm-up run, then 30. v1: `node hooks/guard.mjs claude hands-careful,hands-mechanical` with `{"tool_name":"Read"}` or `{"tool_name":"Edit"}`. v2: `hive hook dispatch --adapter claude` in a schema-2 app with a trust receipt, the guard policy and the `claude-read.json` / `claude-edit.json` payloads from `rust/tests/fixtures/hooks`, a new `tool_use_id` per sample. v2 does more work per call (manifest, trust check, verdict journal) on a larger payload.
- **idle_rss** (MiB): `VmRSS` 10 s after that server's `initialize` response. 30 servers.
- **idle_cpu** (ms): utime + stime from `/proc/<pid>/stat` spent during those 10 s. The resolution is one clock tick (10 ms), so small values read as 0 or 10.
- **peak_rss** (MiB): `VmHWM` after one `hive_read` and one `hive_write` on each of those servers. Git child processes are not included in either RSS figure.
- **binary_size** (bytes, n=1): v1 = the packed npm tarball; v2 = the binary.
- **installed_size** (bytes, n=1): v1 = `du -sb` of `npm install --omit=dev` of that tarball (Node itself is not included); v2 = the binary, since `install.sh` installs one file.
- **Percentiles**: median is the middle value; p95 is nearest rank (`sorted[ceil(0.95 * N) - 1]`).

## What was compared

- v2 was a native glibc release-profile build, not the shipped musl asset.
- v1 is the TypeScript at the v1 commit named in the report (`v1_commit` in `results.json`; it includes the HIVE-033 change), not the published 0.1.0.
- binary_size is not like for like: v1 is the compressed npm tarball without `node_modules` or Node; v2 is a static binary. Being over 20% still needs written approval.

## Fixture revision and reset

- Fixture: a bare origin plus one clone with a single commit `seed` (`project.md` with `ticket_key: "HIVE"`, `notes/a.md`), authored with fixed dates so the commit id is stable (`fixture_seed_commit` in `results.json`). The v2 hook fixture adds `hooks/policy.yaml` to that commit.
- Reset: every server gets a new fixture in a new temp directory; all temp directories are deleted at the end. The write benchmark checks that the origin holds exactly 31 commits afterwards.
- Git runs with `GIT_CONFIG_GLOBAL=/dev/null` and `GIT_CONFIG_NOSYSTEM=1`; `HIVE_*` and `PORT` are cleared before each child process.

## Limit

a median more than 20% worse needs written maintainer approval (decision 4)

## Results (N=30 unless noted)

<!-- bench:start -->
Generated 2026-12-19T14:30:42.555Z.

- v1 commit: `a5b1e97cceb0788246537e126ffcd463f7bd4d1c`
- v2 commit: `a5b1e97cceb0788246537e126ffcd463f7bd4d1c`
- v2 binary sha256: `a1d99069fa466809fed9d1aa9d8d918afda9a77ceaae423cd8ea156029a9aa7e`, `--version`: `hive 2.0.0`

| Metric | v1 median | v1 p95 | v2 median | v2 p95 | Flag |
|--------|-----------|--------|-----------|--------|------|
| cli_cold | 236.659 | 253.366 | 2.667 | 3.068 | ok |
| cli_warm | 253.83 | 263.049 | 2.598 | 3.075 | ok |
| mcp_init | 348.992 | 380.387 | 36.984 | 40.8 | ok |
| context_lookup | 3.569 | 7.823 | 0.94 | 2.05 | ok |
| mutation | 90.565 | 94.581 | 56.054 | 62.307 | ok |
| hook_allow | 35.998 | 39.422 | 6.413 | 7.03 | ok |
| hook_deny | 34.211 | 37.941 | 6.466 | 7.104 | ok |
| idle_rss | 93.361 | 94.203 | 11.9 | 12.027 | ok |
| peak_rss | 94.055 | 94.988 | 12.711 | 12.852 | ok |
| idle_cpu | 0 | 10 | 0 | 0 | ok |
| binary_size | 36149 | 36149 | 13458952 | 13458952 | over 20% |
| installed_size | 18416837 | 18416837 | 13458952 | 13458952 | ok |
<!-- bench:end -->
