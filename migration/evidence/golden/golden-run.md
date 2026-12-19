# Golden scenario live run

Follows `migration/golden-scenario.md`. Run 2026-12-19/20 on the maintainer's WSL2 machine. Developer A and Developer B are both the maintainer. `$G` is the golden working directory in the maintainer's home.

## Versions

- Binary: `hive 2.0.0` from `v2.0.0-rc.1`, sha256 `e7219932eb20b7a4e1a5694d8d2f45283df57c44389c73f6044bb6e09e96abbb`.
- Claude Code 2.1.352; Codex 0.179.0.
- Context origin: `https://github.com/torisutanjon/hive-golden-context` (throwaway, to be deleted).
- App commit: `9b864c15b22ffe9349d3cdcc41e356decc18a214`.

## Step 1: sample app and context origin

- `hive init`, then setup approved.
- Bundle `f001e56b...`; after adding gates `d22a3b9eedb9b622a4bd1dd2477408cd92f50225c4dd4c52a645d353ac3f8e31`.
- Project command `test`: `/usr/bin/test -f done.txt`.

## Step 2: Developer A joins from the app clone

- `hive setup` first failed with `internal error` (SSH key not in the agent); it succeeded after `ssh-add`.
- Claude Code attach was first skipped (`your own guard is active`); it attached with `HOME=$G/nohome`.
- `hive doctor`: all ok; agent versions reported `unverified`.

## Step 3: project command and bounded loop

Driven from the CLI, not from inside Claude Code.

- `gold-001-r1`: abandoned (workflow had no gates).
- `gold-001-r2`: verify at `03-test` `Failed(1)`; verify at `05-verify` `Failed(1)`; rework to `04`; `done.txt` created; verify `Passed`.
- Claude `date` refused: `Hive: the brain plans; no hands are listed in hooks/policy.yaml`.
- Decision `done-file`, commit `f13612820a949872ad7ec16c3c1731ffcc25e909`.

## Step 4 and fresh-agent walk

- A fresh Claude Code (`walk-claude.txt`) and a fresh Codex (`walk-codex.txt`, email address removed) each reported `gold-002-r1`, stage `01-intake`, the owner and the next action from files.
- `git status` unchanged (only untracked `done.txt`).
- Claude's first shell command was blocked by the Hive hook.

## Step 5: Developer B

- Codex `date` ran before `/hooks` trust and was blocked after it.
- B's first claim was a no-op: same git identity, epoch 1, empty `from`.
- With git identity `Developer B`: epoch 2, from the maintainer, op `e32a7301-b60b-4cdc-9f63-506c4c7f1d13`.
- B's verify `Passed`; run advanced to `06-review`, revision 7.

## Step 6: negative cases

| Case | Result |
|------|--------|
| Stale advance by A | `fenced by a newer lease`, exit 1 |
| Claim race on GOLD-002 (run manually with separate context clones) | A won (`race-a.txt`); B `an active run exists`, exit 1 (`race-b.txt`) |
| Offline write (`GIT_SSH_COMMAND=false`) | `can't reach origin; nothing written`, exit 1, context clean |
| Unapproved action (below) | `missing approval`, exit 1 |

Unapproved action, run once in the B app clone:

```
HIVE_CONTEXT_DIR=$G/ctx-b HIVE_STATE_DIR=$G/state-b hive run advance gold-001-r2 --rev 7 --epoch 2 --to 07-handoff
missing approval
exit=1
```

A live refusal of an unmet gate was not recorded.

## Step 7: MCPFS

Skipped (experimental mount).

## Step 8: CI and stop before push

In the A app clone:

```
HIVE_CONTEXT_DIR=$G/ctx-a HIVE_STATE_DIR=$G/state-a hive migrate --status
{
  "branch": "hive/migrate-30ef341bf3a5",
  "branch_local": null,
  "branch_origin": null,
  "context_version": 2,
  "journal": null,
  "leftover_stage": false,
  "mixed": true,
  "open_runs": [
    "gold-001-r2",
    "gold-002-r1"
  ],
  "pending": [
    "some records are still schema 1; run hive migrate --dry-run, then --apply (forward repair)",
    "open runs block migration; complete or abandon them first"
  ],
  "state": "none"
}
exit=0
```

`mixed: true` comes from `tickets/GOLD-001.md` and `tickets/GOLD-002.md`, which were written by hand for this run: `hive migrate --dry-run` lists only those two as changed (read-only, exit 0). The seeded context was not the cause.

- CI for `7b02b3d1fe80b5dce2b03effc2d56d922f78bf59`: https://github.com/torisutanjon/hive/actions/runs/50504178722 (success).
- Skipped push or PR operations: nothing was pushed from the app.

## Context commits

`git log --format='%H %s'` in the A context clone:

```
30ef341bf3a5a67fc67d3fb5c1e6c4d6cb598289 run.start: 6960481a-1d77-4a05-bf01-d08591a7540d
ccd2d9ca0f3d6fd25111922438a62a4bfa14c2b1 run.advance: a7df3b6a-3bb7-4dd3-9e7f-8ceece57676e
34a6ca302472c811c3f5060c4d38b27e350fcbc6 run.takeover: e32a7301-b60b-4cdc-9f63-506c4c7f1d13
f13612820a949872ad7ec16c3c1731ffcc25e909 record decision done-file
dadf2876224153e4c852f2773fad2bdd075c5ea4 run.advance: 54c10be3-da47-46f8-80f3-776b4f4e6c36
53949a188da8b83bb6fd1fe33f4756e9a91d45c9 run.advance: c8991ab0-784b-4dbe-b0e5-ae039216a682
f10989e636924a429ed740fca51a0a36a9c1c3a2 run.advance: 9f495fb2-4360-4950-a4cf-a6bd06c7b067
6278cb3b4061b761fe9e5f2427dd6ae35a8faf65 run.advance: 0a93cd8c-7ec2-4b55-941f-701cf20bdeca
130a33ad6cb9f1e849df63b8c2589dd71cda1ba5 run.advance: 762dcab0-24c8-456b-a903-838beb79b9c7
9e6d02171e89b78f629be7b1a60261ae351d5c11 run.advance: 9d4542b5-a996-4341-9117-e019eb01220d
f4ca77d056d7ed97aef47b827a3cbe9354b0a0ec run.start: d0d001cc-228b-4df0-85b1-eb9220b57e96
00324b443fffc0b70d0dd5fd032396f76a6606ae add test gates
a9aba9aaf27fd051f2ded114e993ac6864187957 run.advance: b29709ca-f547-43a3-a547-0fbe9654a7fc
32370db46691656a438f39b4a15304f1a7deb057 run.advance: f527cec9-cef4-40b3-bd4b-bb168622be55
402d2634258486bf1a8e915a28b87cdcdda9ef90 run.advance: 91c46912-dd4c-46e5-8193-e2bedd6aecfd
89a7842f350425112f01e95d278630a8a25d1233 run.start: 2a9c1f1f-1c04-48fb-9fde-4a3ef4260885
72c22e8b3731d8adbc7642f465d34108046c5314 add test command and golden tickets
8388f9ff9ad2b0d207e36636f64e6f9132d03e9d hive init: seed context bundle
```
