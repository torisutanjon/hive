# Contract fixtures

Language-neutral JSON cases that record what Hive v1 (TypeScript) does at the pinned SHA in `migration/baseline.md`. One file per case: `migration/fixtures/<area>/<ID>.json`, where `<ID>` equals the case `id` and the row `Test` cell in `migration/compatibility.md`. Areas: `mcp`, `cli`, `install`, `hook`, `seed`, `tiers`, `git`, `provider`. (Server transport, auth, workflow and config cases live under `mcp` or `cli`, the surface a client sees.)

Run against v1: `yarn test test/contracts.test.ts` (inside `yarn test`). The traceability guard is `yarn test test/migration.test.ts`. The runner executes the working tree. Its `src` and `hooks` differ from the pin by HIVE-037 (`34715b7`) and HIVE-040 (`ba2a32a`; see `migration/fix-ledger.md`); `seed` is identical to the pin.

Post-pin fixtures (added or changed by HIVE-037 or HIVE-040) describe post-fix behaviour, not the pin: `HOOK-BRANCH-001`, `HOOK-POWERSHELL-001`, `TIERS-BUILTIN-001`, `GIT-SYMLINK-002`. To reproduce the pinned baseline, run the contracts at `a57ba91` (`src`, `hooks` and `seed` identical to pin `174193a`) in a throwaway worktree, from the repo root:

```sh
d=$(mktemp -d)
git worktree add --detach "$d/pin" a57ba91
ln -s "$PWD/node_modules" "$d/pin/node_modules"
(cd "$d/pin" && yarn test test/contracts.test.ts)
git worktree remove --force "$d/pin" && rmdir "$d"
```

Fixtures use temporary directories only (a temp HOME, a project repo, a bare origin and a clone) and fake tokens (`aaaa...`, `bbbb...`). They never read the real `~/.hive`, real tokens or a real context repo. `claude` and `codex` are replaced by stub scripts on `PATH`.

## Case shape

```json
{
  "id": "MCP-READ-001",
  "area": "mcp | cli | install | hook | seed | tiers | git | provider",
  "contract": "one-line statement of the behavior",
  "pinned_sha": "<40 hex, equals migration/baseline.md>",
  "requires": ["script"],
  "setup": { "context": "none | local | basic | empty_origin", "files": {}, "symlinks": {}, "env": {} },
  "steps": [],
  "expect": {},
  "normalize": ["timestamps", "sha", "abs_paths"]
}
```

`requires` is optional (`script` = the `script(1)` pty tool; the case is skipped without it).

### setup

- `context`: `none` no context repo; `local` a context repo with no origin; `basic` a context repo cloned from a bare origin; `empty_origin` only an empty bare origin (the install URL `git@github.com:acme/ctx.git` is rewritten to it with `url.<origin>.insteadOf`, as `test/install.test.ts` does).
- The context repo (`$CONTEXT`) starts with `project.md` (`ticket_key: "HIVE"`) and `notes/a.md` (`Hello World\n`), committed once as `seed` by `Seed <seed@x>` and pushed. `files` adds or overrides files (`null` removes one) in that commit. Servers use two developers: `ada` (`Ada <ada@example.com>`) and `bob` (`Bob <bob@example.com>`).
- A `files` key starting with `$` is written after the repo is built, outside the context repo: `$HOME/...` (temp home) or `$PROJECT/...` (a git repo with one commit, `user.name` Ada).
- `symlinks`: `{ "link": "target" }` created in the context repo before the seed commit.
- `env`: extra environment for `exec` steps (placeholders allowed). `HIVE_*` and `PORT` are cleared first.

### placeholders

`$REPO` (the v1 checkout), `$HOME`, `$PROJECT`, `$CONTEXT`, `$ORIGIN`, in any string of `args`, `argv`, `stdin`, `cwd`, `env`, file paths and file contents. `{{name}}` is a value saved by an earlier step.

### steps

Run in order; `expect.result`, `expect.error`, `expect.exit` and `expect.std*` describe the **last** step that produces an outcome (`fs_write` produces none).

| kind | fields | outcome |
|------|--------|---------|
| `mcp_call` | `tool`, `args`, `as` (`ada` default, or `bob`), `save` (`{name: "path.in.result"}`) | `result` = the tool text parsed as JSON (raw string if not JSON); or `error: {code:"tool_error", message}` when `isError` |
| `mcp_list_tools` | | `result` = sorted tool names |
| `mcp_list_tools_full` | | `result` = `{name, description, inputSchema}` per tool, sorted by name |
| `mcp_list_prompts` | | `result` = listed prompts, sorted by name |
| `mcp_server_info` | | `result` = `{name, version}` |
| `mcp_prompt` | `name`, `args` | `result` = list of message texts |
| `http` | `method`, `path`, `headers`, `as` (`ada`, `bob`, `none`, or a literal token) | `result` = `{status, headers:{allow?, www-authenticate?}, body}` |
| `exec` | `argv`, `stdin`, `cwd` (default `$PROJECT`), `env`, `tty` | `exit`, `stdout`, `stderr` |
| `fs_write` | `path`, `content` | writes a file (used for hand edits in the context repo) |

### expect

- `result`: deep equality after normalization.
- `error`: `code` (`tool_error`), and `message` (exact) or `message_match` (regex).
- `exit`; `stdout_match`, `stderr_match`, `stdout_not_match` (regex).
- `files`: map path to the exact content, `null` (must not exist), or `{ "contains": [...], "not_contains": [...] }`. Plain paths are in the context repo; `$HOME/...` and `$PROJECT/...` are explicit.
- `git` (context repo, after all steps): `commits_added`, `origin_commits_added`, `author`, `committer` (`Name <email>` of the newest commit), `message` (newest subject), `log` (newest first, `subject|author-name`).

### normalize

`timestamps` (ISO 8601 to `<TS>`), `sha` (40-hex git ids to `<SHA>`; the 7-hex id after `revert of ` to `<SHA7>`; 64-hex content versions are not touched), `abs_paths` (the temp root to `<TMP>`). Applied to results, error messages, stdout, stderr and file contents before comparing.

## How the v1 runner drives a case

`test/contracts.test.ts` starts v1 **in process** with the same entry the MCP tests use (`createHiveServer` from `src/server.ts`, config from `loadConfig` on the real `project.md`) on `127.0.0.1:0`, and talks to it over real HTTP with the MCP SDK client (streamable HTTP, bearer token), exactly as `test/mcp.test.ts` does. `exec` steps run the real CLI (`node src/cli.ts`, `src/index.ts`, `src/seed.ts`, `hooks/guard.mjs`) as child processes with a temp `HOME`.

## How a Rust runner drives the same cases (Phase 1)

- Build the world exactly as `setup` says (plain `git` and files; no TypeScript needed).
- `mcp_*` steps: start `hive` for `$CONTEXT` on a free loopback port with the two fake tokens, connect an MCP client over streamable HTTP (or stdio if 2.0 adds it) with `Authorization: Bearer <token>`, and call the same tool names with the same JSON arguments. `http` steps are plain HTTP requests.
- `exec` steps: replace `node $REPO/src/cli.ts` with the 2.0 binary only where the row policy is `preserve`; rows marked `migrate` keep the case as the **legacy** record and gain a 2.0 expectation in the Phase 1 runner.
- Compare with the same `expect` rules and normalization. A case may add `expect_v2` (same shape as `expect`): it replaces `expect` in Rust mode.
- Rust mode: `HIVE_RUST_BIN=<path to hive> yarn vitest run test/contracts.test.ts` replays the `mcp/`, `git/` and `provider/` cases and `CFG-ENV-001`, `CFG-TOKENS-001`, `CFG-TICKETKEY-001`, `RUN-ORIGIN-001` against `hive serve`; `exec` steps running `node $REPO/src/index.ts` run `hive serve` instead.
