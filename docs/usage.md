# Hive usage

## Install details

Never pipe `curl` into `sh`: the script redirects stdin to `/dev/null`, so in some shells (bash as `sh`, for example) a piped script stops there, exits 0 and silently installs nothing.

It checks the binary against the release's `SHA256SUMS` and installs it to `~/.local/bin` (override with `HIVE_BIN_DIR`). To update, run it again with a newer tag. `sh install.sh --rollback` undoes the last update. Hive never updates itself and installs no global hooks.

## Maintainer onboarding details

`--branch` sets the context branch (default `main`). An empty context repo is seeded. It is cloned to `~/.hive/contexts/<project-id>`; `HIVE_CONTEXT_DIR` overrides that path.

## Verify gates and runs

The seeded workflow defines no gates, so `hive run verify` has nothing to run until you add some. In the context repo, add `commands/test.yaml`:

```yaml
schema_version: 1
id: test
executable: /usr/bin/test
argv: ["-f", "done.txt"]
cwd: "."
env: ["PATH", "HOME"]
timeout_seconds: 5
max_output_bytes: 1024
allowed_stages: ["03-test", "04-implement", "05-verify"]
```

In `workflows/standard/workflow.yaml`, add `gates` to these stages:

- `03-test`: `gates: [{command: test, expect: fail}]`
- `05-verify`: `gates: [{command: test, expect: pass}]`

Commit and push the context repo, then each developer runs `hive setup`.

A ticket moves through the stages with `hive run`:

```sh
hive run ticket-status <ticket> ready   # required before start
hive run start <ticket>
hive run status <ticket>
hive run verify <run> --epoch <n> test
hive run advance <run> --rev <n> --epoch <n> --to <stage>
```

Also `claim`, `approve`, `block`, `unblock` and `abandon`; see `hive run --help`.

## Serve

Agents do not need this section: `hive attach` registers `hive mcp`, which serves the same tools over stdio with your git identity, with no server to start and no token. Use `hive serve` for MCP over HTTP or for the mount.

`hive serve` exposes the context repo over MCP on `127.0.0.1` only. The context repo needs a `project.md` (the seed does not create one) with the ticket prefix as `ticket_key` in its frontmatter (uppercase letters/digits starting with a letter, e.g. `HIVE`). Start the server from the app repo:

```sh
HIVE_CONTEXT_DIR=/path/to/context HIVE_TOKENS='{"<token>":{"name":"Ann","email":"ann@example.com"}}' PORT=4000 hive serve
```

| Variable | Meaning |
| --- | --- |
| `HIVE_CONTEXT_DIR` | Path to the context clone. Must be a git repo. |
| `HIVE_TOKENS` | JSON map `token -> {name, email}`, one entry per developer. Each token is at least 32 characters. |
| `PORT` | 1-65535. |

The endpoint is `http://127.0.0.1:<PORT>/mcp` with the header `Authorization: Bearer <token>`. For Claude Code:

```sh
claude mcp add --transport http hive http://127.0.0.1:4000/mcp --header "Authorization: Bearer <token>"
```

Never commit a real token to a repo.

| Tool | Purpose |
| --- | --- |
| `hive_whoami` | Show who you are authenticated as. |
| `hive_list(dir?)` | List one folder of the context repo (default: root). |
| `hive_read(path)` | Read a file. Returns `{content, version}`. |
| `hive_search(query)` | Case-insensitive text search over the markdown files (up to 50 matches). |
| `hive_write(path, content, message, base?)` | Write a file as one commit by you. Omit `base` to create; to overwrite, pass `base` = the `version` from `hive_read`. |
| `hive_delete(path, message)` | Delete a file and commit it. |
| `hive_history(path?, limit?)` | Show commit history, for one file or the whole repo. |
| `hive_revert(commit)` | Undo a commit with a revert commit; fails without changes on conflict. |
| `hive_new_ticket(title)` | Create the next `KEY-###` ticket. |
| `hive_workflow(name, args?)` | Render a prompt from `workflow/<name>.md` in the context repo. |

Workflow prompts are markdown files in `workflow/` of the context repo. `hive init` seeds seven: `start`, `new`, `work`, `end`, `init`, `qa` and `release`; in a repo that already has content it adds only the missing ones (and `hooks/policy.yaml`). Edit them or add your own. Updating an existing team: update the `hive` binary, the maintainer re-runs `hive init` with the same arguments, then each developer runs `hive setup` and `hive attach`. Shared writes are refused until `hive setup` has run. Your own `init.md`, `qa.md` or `release.md` is left as is. `release` reads `policy/PROJECT.md`.

## Mount (experimental)

`hive mount` presents a running `hive serve` as a filesystem (Linux and WSL2). Remove the mount with `hive unmount <mountpoint>`. See [docs/mcpfs.md](mcpfs.md).
