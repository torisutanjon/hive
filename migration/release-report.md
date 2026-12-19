# Hive 2.0 release report

HIVE-034, goal G5. Policy: `migration/release-policy.md`.

## Channels

| Channel | State |
|---------|-------|
| npm `hive-collab-context` (v1) | 0.1.0, confirmed available with `npm view` |
| GitHub Releases `v2.0.0-alpha.1` | prerelease, run 50504667281, musl and smoke green |
| GitHub Releases `v2.0.0-rc.1` | prerelease, run 50505152505, musl and smoke green |
| GitHub Releases `v2.0.0-rc.2` | prerelease, run 50512348228, musl and smoke green |

The alpha and rc.1 are built from `7b02b3d` and have an identical binary checksum. Provenance for the alpha was read through the GitHub API and names the tag and commit; the signature was not verified (`gh` too old).

## Commits

| What | Commit |
|------|--------|
| v1 baseline, proposed tag `v0.1.0` | `fdd04e34584db75b77919f70e79820375ba1debf` |
| Hive 2.0 prereleases (alpha.1, rc.1) | `7b02b3d1fe80b5dce2b03effc2d56d922f78bf59` |
| Reviewed candidate `v2.0.0-rc.2` | `2b0c1bf5af788794c7095833c823560abf50f43d` |

## Reviewed candidate

- `v2.0.0-rc.2`, commit `2b0c1bf5af788794c7095833c823560abf50f43d`, a prerelease.
- Release run: https://github.com/torisutanjon/hive/actions/runs/50512348228 (musl and smoke green).
- Binary sha256: `2f58ce6eae0e245cfc7b8d07a31a41ea37a40e84c85a2b6707a5c95a4143832b`.
- Defects 2 and 3 are fixed in rc.2.
- The golden run used rc.1; rc.2 was not run through it (accepted).

## Runs and evidence

- CI for `7b02b3d`: https://github.com/torisutanjon/hive/actions/runs/50504178722 (success).
- Golden scenario: `migration/evidence/golden/golden-run.md`, with `race-a.txt`, `race-b.txt`, `walk-claude.txt` and `walk-codex.txt`.
- Migration rehearsal: `migration/evidence/rehearsal.log`.
- Benchmarks: `migration/benchmarks.md`. It measured a native glibc build of commit `a5b1e97`, not the shipped musl asset.

## Release notes

- Hive 2.0 is a single binary `hive`, published as a prerelease for Linux x86_64 only. It needs `git` and `sh`; the installer also needs `curl` and `sha256sum`.
- Onboarding: `hive init`, `hive setup`, `hive attach`, `hive doctor`, `hive detach` (`README.md`).
- No MCP server is registered; agents read context with `hive read`. Hive never updates itself and installs no global hooks.
- Codex runs the hooks only after they are trusted with `/hooks`, and again after any change. Unsupported hook output fails open.
- The MCPFS mount is experimental (`docs/mcpfs.md`).
- v1 stays on npm.

## Upgrade and downgrade

- Binary: download `install.sh`, read it, run `sh install.sh --version <tag>`; run it again with a newer tag to update. `sh install.sh --rollback` undoes the last update.
- Context schema 1 to 2: follow `docs/migrate-runbook.md`. Protect the context branch first: v1 0.1.0 cannot refuse a migrated context (accepted risk R-17).
- Schema rollback (`hive migrate --rollback --approve <plan_id>`) works only while nothing changed after the migration; afterwards use forward repair.

## Support policy

v1 gets security fixes only until 90 days after 2.0 GA, with no new v1 features (ADR 0007). Retiring the TypeScript implementation is a separate approval (HIVE-035).

## Defects found

1. A context clone failure prints only `internal error`.
2. The seeded standard workflow defines no gates and no commands, so `hive run verify` is always `illegal stage move`. Fixed in rc.2 (not in rc.1): the error now says how to add a gate, and `README.md` has a working example. The seed still defines none.
3. A claim by the same git identity reports success without a takeover. Fixed in rc.2 (not in rc.1): the output says `from: (none; already yours, nothing taken over)`.
4. `context.remote` must be SSH, so a local bare origin is refused.
5. `hive run start` needs `hive run ticket-status <ticket> ready` first, else `illegal status change`; `migration/golden-scenario.md` omitted this.
6. `migration/claim-race.sh` shares one `HIVE_CONTEXT_DIR` across both sides.
7. The Codex hook does not run until `/hooks` trust, so commands run unguarded before that.
8. Blocking was observed on Claude Code 2.1.352 and Codex 0.179.0, but the matrix (`docs/hook-capabilities.md`) lists only 2.1.348, 2.1.351 and 0.178.0.
9. `hive` is not in the guard's read-only command list, so a guarded brain agent cannot run `hive` commands itself.

## Not verified

- MCPFS client (golden step 7).
- Golden step 3 driven from inside an agent.
- Live refusal of an unmet gate.
- Attestation signature.

## Sign-offs

| Item | Basis | Status |
|------|-------|--------|
| Parity, with the exception list | `migration/compatibility.md`, "Approved exceptions" | approved (maintainer Tristan, 2026-12-20) |
| Security | `migration/threat-model.md`, `migration/risk-register.md` | approved (maintainer Tristan, 2026-12-20) |
| Performance: `binary_size` over 20% needs written approval; R-17 | `migration/benchmarks.md`, `migration/risk-register.md` | approved (maintainer Tristan, 2026-12-20) |
| Release notes | this report | approved (maintainer Tristan, 2026-12-20) |
| Upgrade and downgrade guide | this report, `docs/migrate-runbook.md` | approved (maintainer Tristan, 2026-12-20) |
| Support policy, 90 days | ADR 0007 | approved (maintainer Tristan, 2026-12-20) |
| Golden-run authorization | `migration/golden-scenario.md` | approved (maintainer Tristan, 2026-12-20) |

## Decision

Decision: go 2026-12-20

- `binary_size` over 20% is approved in writing.
- Accepted risk R-17 is accepted.
- Defects 1 and 4-9 ship as known issues.

Release authorization for tag v2.0.0: authorized by Tristan (maintainer), 2026-12-20: publish v2.0.0 from the merged cutover commit; the maintainer creates and pushes the tag.
