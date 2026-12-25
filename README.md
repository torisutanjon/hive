# Hive

![Meme: two agents sharing one brain. "My agent learned it once. Now your agent knows it too."](docs/assets/hero.jpg)

Hive is a shared MCP server that gives every developer's agent one workflow and one context: tickets, specs, decisions and session notes. They are stored as markdown in a git repo, and every change is a commit by its author.

## Install

- Linux x86_64 (including WSL2)
- `git`, `sh`
- npm, or `curl` and `sha256sum` for `install.sh`
- SSH access to the context repo (`git@host:owner/repo.git`)
- Claude Code and/or Codex

With npm (the same release binary as `install.sh`, no install script, Linux x64):

```sh
npm install -g hive-shared-context
```

Without Node, download `install.sh`, read it, then run it:

```sh
curl -fsSLO https://github.com/torisutanjon/hive/releases/latest/download/install.sh
less install.sh
sh install.sh --version vX.Y.Z
```

Replace `vX.Y.Z` with a tag from the [releases page](https://github.com/torisutanjon/hive/releases).

Never pipe `curl` into `sh`: in some shells that silently installs nothing.

To update an `install.sh` install, run it again with a newer tag; `sh install.sh --rollback` undoes the last update.

The older npm package `hive-collab-context` is unmaintained. Use `hive-shared-context` instead.

## Set up a project

Maintainer: create a context repo on your git host (empty for a new team), then in the app repo:

```sh
hive init --project-key <KEY> --context-remote git@github.com:your-org/your-context.git
git add .hive/project.yaml && git commit -m "add Hive project manifest"
```

`hive init` seeds an empty context repo with the team prompts (`workflow/`) and the hands policy (`hooks/policy.yaml`). In a repo that already has content, it only adds the `workflow/` prompts and `hooks/policy.yaml` that are missing, in one commit. It also updates `workflow/work.md` and `workflow/end.md` when they are unchanged from a version Hive shipped; a customized one is left as is and named `kept customized <path>` in the output (copy the new text from the Hive repo's `seed/workflow/` by hand if wanted). Updating an existing team: update the `hive` binary (see Install), the maintainer re-runs `hive init` with the same arguments (the manifest is kept), then each developer runs `hive setup` and `hive attach`. Shared writes are refused until `hive setup` has run. Your own `init.md`, `qa.md` or `release.md` is left as is. `release` reads `policy/PROJECT.md` for the release policy.

Contributor: in a clone of the app repo:

```sh
hive setup
hive attach                          # every agent found on PATH
hive doctor
```

`hive setup` asks for approval on the terminal and asks again when the bundle changes. `hive attach --agent claude-code` (or `codex`) attaches just one agent.

The guard and the MCP entry record the absolute path of the `hive` binary. If the binary moves or is deleted, both stop working until you run `hive attach` again. After switching Node versions with nvm, install the package under that version and run `hive attach` again. Meanwhile, on Claude Code 2.1.295 or newer the guard fails closed and blocks edits and shell commands; on older versions it fails open. On Codex, do not rely on it to block.

## Commands

| Command | What it does |
| --- | --- |
| `hive init` | Create `.hive/project.yaml` and seed the context repo (maintainer). |
| `hive setup` | Clone the context, approve its bundle, prepare this clone. `--dry-run` shows the plan and changes nothing. |
| `hive attach [--agent <agent>]` | Add the Hive guard, skills, hands agents and MCP entry to every agent found (or one). |
| `hive detach` | Remove what attach added (every agent unless `--agent`). |
| `hive doctor` | Check prerequisites, trust and attach state. |
| `hive mcp --app <dir> --context <dir>` | Serve the context over MCP on stdio; `attach` registers it, so you do not run it yourself. |
| `hive serve` | Serve the context repo over MCP on HTTP. |
| `hive run <subcommand>` | Move a ticket through the workflow: `start`, `status`, `claim`, `verify`, `advance`, `approve`, `block`, `unblock`, `abandon`, `ticket-status`. |
| `hive mount --experimental <mountpoint>` | Mount a running `hive serve` as a filesystem (experimental). |
| `hive unmount <mountpoint>` | Remove that mount. |

## Team workflow

`hive attach` gives each agent the same setup:

| Run | Claude Code | Codex (per the Codex docs) |
| --- | --- | --- |
| Start a session | `/hive-start` | `$hive-start` |
| File a ticket | `/hive-new <title>` | `$hive-new <title>` |
| Work a ticket | `/hive-work <key>` | `$hive-work <key>` |
| End a session | `/hive-end` | `$hive-end` |
| Init the project | `/hive-init` | `$hive-init` |
| Fix a QA round | `/hive-qa <key>` | `$hive-qa <key>` |
| Prepare a release | `/hive-release` | `$hive-release` |

It also writes two hands agents, `hands-careful` and `hands-mechanical`, and a `hive` MCP server entry that runs `hive mcp`: no server to start, no token. Commits are authored with the app repo's git `user.name` and `user.email`.

All of it stays local and git-excluded. A file tracked in git, one Hive did not write, or a generated file you edited since attach is left alone and reported. So is a Codex `config.toml` that already names a `hive` server or sets `mcp_servers` inline. On Codex, trust the project so it loads `.codex/config.toml`.

The skills call the prompts in the context repo's `workflow/` folder, so editing a prompt there changes it for the whole team.

## Hooks

`hive attach` adds a PreToolUse guard to `.claude/settings.local.json` (Claude Code) or `.codex/hooks.json` (Codex). It is a role check, not a sandbox:

- Only agent types listed under `hands` in the context repo's `hooks/policy.yaml` may edit files or run mutating commands. The main agent and other subagents may only run allowed read-only commands.
- The seeded `hooks/policy.yaml` lists `hands-careful` and `hands-mechanical`. Without a policy file, subagents are blocked too.
- Codex: trust the hook once with `/hooks`.
- Claude Code below 2.1.295 fails open if the guard crashes or times out.
- A guard of your own in `~/.claude/settings.json` replaces Hive's on Claude.

To use other agent types, commit your own `hooks/policy.yaml` (re-running `hive init` adds the default one to a context repo that lacks it):

```yaml
version: 1
mode: "strict"
hands: ["hands-careful", "hands-mechanical"] # agent type names
handlers:
  - id: "guard"
    builtin: "guard_tool"
    blocking: true
```

Push it and have each developer run `hive setup` again.

`hive detach` removes what `attach` added. See [ADR 0005](docs/adr/0005-adapter-trust-boundaries.md) and the [hook capability matrix](docs/hook-capabilities.md).

## More

- [Gates and runs, serve and MCP tools, mount](docs/usage.md)
- [Known issues](docs/release-report.md#known-issues)

## Development

Rust 1.89 is pinned in `rust-toolchain.toml`. Merging to `main` releases; see [Releasing](docs/releasing.md).

```sh
cargo fmt --all -- --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
cargo build --release --locked
cargo deny check && cargo audit   # needs cargo-deny and cargo-audit
```
