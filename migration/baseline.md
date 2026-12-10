# Hive v1 baseline

## Pin

Pinned SHA: 174193ab7d8e76f40da1e9eab691d25eabb2b336

- Resolved 2026-12-10 from local `develop` after the HIVE-036 merge (#23). origin was not fetched (workflow rule).
- Commit date: 2026-12-10T23:26:36+08:00
- Branch: `HIVE-024/phase-0-audit` off `develop`.

## Environment

- OS: Linux 6.18.58.1-microsoft-standard-WSL2 (`uname -sr`); this is WSL2 on Windows.
- CPU: 13th Gen Intel(R) Core(TM) i7-13700HX
- RAM: 15Gi total (`free -h`)
- node: v24.22.1
- yarn: 1.22.22
- git: git version 2.53.0
- tsc (`npx tsc -v`): Version 6.0.3

## Gates

Run on a clean checkout of the pin (branch created, no new files yet). Nothing fixed.

| Command | Exit | Summary |
|---------|------|---------|
| `yarn type-check` | exit 0 | `tsc --noEmit` clean |
| `yarn lint` | exit 0 | `eslint .` clean |
| `yarn test` | exit 0 | 17 test files, 348 tests passed |
| `yarn build` | exit 0 | `tsc -p tsconfig.build.json` clean; `git status --short` empty afterwards (`dist/` is ignored) |

Pre-existing noise in `yarn test` output (not failures):

- `YAMLWarning: Unresolved tag: tag:yaml.org,2002:js/function` (from a test feeding `description: !!js/function x`)
- `warning: You appear to have cloned an empty repository.`

## Install channels

- npm package `hive-collab-context`. `npm view hive-collab-context dist-tags versions --json`:

```json
{
  "dist-tags": {
    "latest": "0.1.0"
  },
  "versions": [
    "0.0.0-stage",
    "0.1.0"
  ]
}
```

- bin `hive-collab-context` -> `dist/cli.js` (`package.json` `bin`).
- Run with `npx hive-collab-context <ssh-url>` per README.

## License

- Root `LICENSE` present; first line: `MIT License`.
- `package.json` `"license": "MIT"`.
- Dependency licenses are deferred to the G2 inventory.

## Proposed tags

Proposals only; no tag has been created.

- `v0.1.0` -> `fdd04e3` (Hive 023/publish npm (#22), the HIVE-023 merge; matches published npm 0.1.0).
- `hive-v1-baseline` -> `174193ab7d8e76f40da1e9eab691d25eabb2b336` (the pin).

Note: the pin includes HIVE-036 (routine brain defaults), so it differs from published 0.1.0. A v1 npm release containing HIVE-036 is out of scope.
