# Migrating a context repo from Hive schema 1 to 2

For the maintainer. Run the `hive` commands inside an application repo that uses the context. `<branch>` is `context.branch` in `.hive/project.yaml`, and `<context>` is the context clone. The commit author is the application repo's `user.name` and `user.email`. State lives in `$HIVE_STATE_DIR`, or `~/.hive/state`.

## 0. Prerequisites

- The Hive 2 binary.
- `hive init --project-key <KEY> --context-remote <existing remote>` (add `--branch <branch>` if it is not `main`). On a non-empty remote it writes the manifest and skips the seed.
- `hive setup`.

## 1. Pause writers

Announce the window. Both of these are required, and without both **cutover is blocked**:

- Protect `<branch>` on the host: pull requests only, no direct pushes.
- Every v1 client runs the HIVE-034 release (newer than 0.1.0). Release 0.1.0 cannot refuse a migrated context (see M1).

## 2. Drain runs

`hive migrate --status` lists `open_runs`. Finish or abandon each one. `hive run status <ticket>` prints its revision and epoch.

```
hive run advance <run> --rev <revision> --epoch <epoch> --complete
hive run abandon <run> --rev <revision> --epoch <epoch>
```

The run journal is local to each machine, so check `open_runs` on every machine that runs workflows.

## 3. Snapshot the origin tip

```
git -C <context> ls-remote origin refs/heads/<branch>
hive migrate --dry-run
```

Record `plan_id` and `source_commit`; `source_commit` must equal the origin tip. Resolve every `unresolved` record and every entry in `conflicts`. Rotate every credential named in `required_actions`: the migration removes the file, but it stays in history.

## 4. Apply

```
hive migrate --apply --approve <plan_id>
```

This creates and verifies the backup bundle, then publishes `branch` (`hive/migrate-<src12>`, the first 12 characters of the source commit). `backup` is relative to the state directory.

Refusals publish nothing:

| Message | Action |
|---------|--------|
| `context repo differs from origin; pull or push first` | Sync the context clone, then repeat step 3. |
| `plan changed since approval; run hive migrate --dry-run again` | Repeat step 3. |
| `origin moved since approval; nothing published` | Something wrote during the window. Repeat from step 1. |
| `open runs block migration: <ids>; complete or abandon them first` | Step 2. |
| `unresolved records block migration: <paths>` | Fix the named records, then repeat step 3. |
| `backup failed verification; nothing published` | See below. |

A backup that was killed can leave `<state>/migrate/<project_id>/<source_commit>.bundle.lock`. Apply then refuses with `backup failed verification; nothing published` until you remove that file by hand. Make sure no `hive migrate` or `git bundle` process is still running first. An existing `.bundle` file is never replaced: if it fails verification, move it aside.

## 5. Validate on isolated clones

```
git clone --branch hive/migrate-<src12> <remote> <clone>
HIVE_CONTEXT_DIR=<clone> hive migrate --status
```

Expect `context_version` 2, `mixed` false, and empty `open_runs` and `pending`. Then check that the patched v1 refuses a write, with its origin removed so nothing can be pushed:

```
git -C <clone> remote remove origin
node -e "import('<hive repo>/dist/repo.js').then(m => m.createRepo('<clone>').write('x.md','x\n','m',{name:'M',email:'m@x'})).then(r => console.log('WROTE', r.commit), e => console.log('REFUSED', e.message))"
```

Expected: `REFUSED context repo uses Hive schema 2; upgrade Hive`. Run `yarn build` in the Hive repo first. Then run M1.

## 6. Merge without squash

Open a pull request from `hive/migrate-<src12>` into `<branch>` and merge it with a merge commit. No squash and no rebase: rollback finds the migration commit by its trailers and its parent.

## 7. Re-approve trust

On every machine, pull the context clone (`git -C <context> pull`), then run `hive setup`. The bundle changed, so commands and hooks refuse until then.

## 8. Reopen writes

Only after steps 5 to 7 pass.

## Rollback

Only while nothing changed after the migration. Use the `plan_id` of the migration:

```
hive migrate --rollback --approve <plan_id>
```

Then merge `hive/rollback-<src12>` into `<branch>` through a pull request, and repeat step 7.

A second `--rollback` is refused while `hive/rollback-<src12>` exists on origin (`origin refused the review branch; nothing published`). Merge that branch, or delete it (`git -C <context> push origin --delete hive/rollback-<src12>`), before anything else.

If anything was written after the migration, rollback refuses with `context changed after the migration; restoring the snapshot would lose those writes; use forward repair (docs/migrate-runbook.md)`.

## Forward repair

After later writes, fix forward: edit the records as usual, or, if `--status` reports `mixed`, run `hive migrate --dry-run` and `--apply` again and merge the new review branch. Never force-push.

## Recovery

`hive migrate --status` changes nothing. Its `pending` list says what is left:

| `pending` | Meaning |
|-----------|---------|
| `a staging worktree was left behind; run hive migrate --apply again` | An apply was interrupted. Apply removes the worktree. |
| `published branch found but not recorded; run hive migrate --apply again` | The push happened, the journal update did not. Apply records the same commit. |
| `migration was staged but not published; run hive migrate --dry-run, then --apply` | Nothing reached origin. |
| `some records are still schema 1; run hive migrate --dry-run, then --apply (forward repair)` | A schema 1 writer added records after the migration. |
| `unresolved records block migration; run hive migrate --dry-run to list them` | Fix the listed records. |
| `open runs block migration; complete or abandon them first` | Step 2. |

## M1: the released v1 cannot refuse (manual, needs network)

```
T=$(mktemp -d); cd "$T"
git init -q -b main seed
printf -- '---\nticket_key: "HIVE"\n---\n' > seed/project.md
printf '{"schema_version":2}\n' > seed/schema.json
git -C seed add -A && git -C seed -c user.name=M -c user.email=m@x -c commit.gpgsign=false commit -qm marked
npm pack hive-collab-context@0.1.0 >/dev/null && tar xzf hive-collab-context-0.1.0.tgz
node -e "import('$T/package/dist/repo.js').then(m => m.createRepo('$T/seed').write('x.md','x\n','m',{name:'M',email:'m@x'})).then(r => console.log('WROTE', r.commit), e => console.log('REFUSED', e.message))"
```

Expected: `WROTE <sha>`. The released v1 cannot refuse, so step 1 is mandatory. Repeat the last command with `<hive repo>/dist/repo.js` after `yarn build`. Expected: `REFUSED context repo uses Hive schema 2; upgrade Hive`.
