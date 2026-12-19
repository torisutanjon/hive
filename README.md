# Hive

Hive is a shared MCP server that gives every developer's agent one workflow and one context: tickets, specs, decisions and session notes. They are stored as markdown in a git repo. Every change is a commit by the developer who made it. This means a team's agents stop starting from nothing each session, and nobody keeps the project's context only in their own head.

Hive is a single binary, `hive`, published for Linux x86_64 (including WSL2). It needs `git` and `sh`; the installer also needs `curl` and `sha256sum`. You need SSH access to the context repo (`git@host:owner/repo.git`), and Claude Code and/or Codex.

## Install

Download `install.sh` to a file, read it, then run it:

```sh
curl -fsSLO https://github.com/torisutanjon/hive/releases/download/v1.0.0/install.sh
less install.sh
sh install.sh --version v1.0.0
```

Never pipe `curl` into `sh`: the script redirects stdin to `/dev/null`, so in some shells (bash as `sh`, for example) a piped script stops there, exits 0 and silently installs nothing.

It checks the binary against the release's `SHA256SUMS` and installs it to `~/.local/bin` (override with `HIVE_BIN_DIR`). To update, run it again with a newer tag. `sh install.sh --rollback` undoes the last update. Hive never updates itself and installs no global hooks.

## Maintainer onboarding

Create an empty context repo on your git host. In the app repo:

```sh
hive init --project-key <KEY> --context-remote git@github.com:your-org/your-context.git
git add .hive/project.yaml && git commit -m "add Hive project manifest"
```

`--branch` sets the context branch (default `main`). An empty context repo is seeded. It is cloned to `~/.hive/contexts/<project-id>`; `HIVE_CONTEXT_DIR` overrides that path.

## Contributor onboarding

In a clone of the app repo:

```sh
hive setup --dry-run                 # show the plan, change nothing
hive setup                           # clone the context, then type yes to approve its bundle
hive attach --agent claude-code      # or codex
hive doctor                          # check prerequisites, trust and attach state
hive detach                          # remove what attach added
```

`hive setup` asks for approval on the terminal and asks again when the bundle changes. `hive attach` wires the role guard into the project's agent config; Codex runs it only after you trust it once with `/hooks` inside Codex. No MCP server is registered for you.

The guard is a role check, not a sandbox ([ADR 0005](docs/adr/0005-adapter-trust-boundaries.md), [hook capability matrix](docs/hook-capabilities.md)). A guard of your own in `~/.claude/settings.json` replaces Hive's on Claude.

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

Workflow prompts are your own markdown files in `workflow/` of the context repo; the seed adds none.

## Mount (experimental)

`hive mount` presents a running `hive serve` as a filesystem (Linux and WSL2). See [docs/mcpfs.md](docs/mcpfs.md).

## Development

Rust 1.89 is pinned in `rust-toolchain.toml`.

```sh
cargo fmt --all -- --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
cargo build --release --locked
cargo deny check && cargo audit   # needs cargo-deny and cargo-audit
```
