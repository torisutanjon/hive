# Releasing

A merge to `main` runs `.github/workflows/release.yml`. It picks the next version from the commit subjects, tests, builds and smoke-tests the binary, creates the tag and GitHub Release, and publishes `hive-shared-context` to npm.

## Commit subjects

Write subjects as `type: HIVE-### - desc`. The type decides the release:

| Commit | Release |
| --- | --- |
| `fix:` | patch |
| `feat:` | minor |
| any commit with a `BREAKING CHANGE:` footer | major |

Other types, including `docs:` and `perf:`, release nothing, and so do reverts. A subject without a type, such as `HIVE-1: desc`, releases nothing. `feat!:` also releases nothing; use the `BREAKING CHANGE:` footer.

A pull request title becomes the squash commit subject, so write it in the same form.

## Branches

1. Merge work into `develop`.
2. Cherry-pick what should ship onto `release-branch`.
3. Merge `release-branch` into `main` with a merge commit.

Never merge `develop` straight into `main`. Do not bump versions or create tags by hand; the workflow does both.

## Maintainer setup

- On npm, add a trusted publisher for `hive-shared-context`: repository `torisutanjon/hive`, workflow `release.yml`, no environment, and tick "allow npm publish". Set it up within 2 days before the first use.
- Keep `main` as the default branch.

## When a release fails

- Before the `release` job: re-run the workflow.
- In the `release` job, for example when npm fails after the GitHub Release exists: fix the cause, then use "Re-run failed jobs" within 30 days, while the build artifact is still kept. After 30 days, ship the next version instead.
