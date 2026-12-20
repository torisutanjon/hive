# Hive

![Meme: two agents sharing one brain. "My agent learned it once. Now your agent knows it too."](docs/assets/hero.jpg)

Hive is a shared MCP server that gives every developer's agent one workflow and one context: tickets, specs, decisions and session notes. They are stored as markdown in a git repo, and every change is a commit by its author.

## Install

- Linux x86_64 (including WSL2)
- `git`, `sh`, `curl`, `sha256sum`
- SSH access to the context repo (`git@host:owner/repo.git`)
- Claude Code and/or Codex

Download `install.sh`, read it, then run it:

```sh
curl -fsSLO https://github.com/torisutanjon/hive/releases/download/v1.0.0/install.sh
less install.sh
sh install.sh --version v1.0.0
```

Never pipe `curl` into `sh`: in some shells that silently installs nothing.

To update, run it again with a newer tag; `sh install.sh --rollback` undoes the last update.

The older npm package `hive-collab-context` is unmaintained. Use the `hive` binary instead.

## Set up a project

Maintainer: create an empty context repo on your git host, then in the app repo:

```sh
hive init --project-key <KEY> --context-remote git@github.com:your-org/your-context.git
git add .hive/project.yaml && git commit -m "add Hive project manifest"
```

Contributor: in a clone of the app repo:

```sh
hive setup
hive attach --agent claude-code      # or codex
hive doctor
```

`hive setup` asks for approval on the terminal and asks again when the bundle changes.

## Commands

| Command | What it does |
| --- | --- |
| `hive init` | Create `.hive/project.yaml` and seed the context repo (maintainer). |
| `hive setup` | Clone the context, approve its bundle, prepare this clone. `--dry-run` shows the plan and changes nothing. |
| `hive attach --agent <agent>` | Add the Hive guard to an agent's project config. |
| `hive detach` | Remove what attach added (every agent unless `--agent`). |
| `hive doctor` | Check prerequisites, trust and attach state. |
| `hive serve` | Serve the context repo over MCP. |
| `hive run <subcommand>` | Move a ticket through the workflow: `start`, `status`, `claim`, `verify`, `advance`, `approve`, `block`, `unblock`, `abandon`, `ticket-status`. |
| `hive mount --experimental <mountpoint>` | Mount a running `hive serve` as a filesystem (experimental). |
| `hive unmount <mountpoint>` | Remove that mount. |

## Slash commands (optional)

Claude Code [custom commands](https://code.claude.com/docs/en/slash-commands) that run your team's workflow prompts. Hive does not generate them, so create them yourself. They need `hive serve` running and registered with `claude mcp add ... hive` ([how](docs/usage.md)), plus matching prompts in the context repo's `workflow/` folder, which the seed does not add.

| Command | Does | File |
| --- | --- | --- |
| `/hive-start` | Run the `start` prompt. | `.claude/commands/hive-start.md` |
| `/hive-new <title>` | Run the `new` prompt with a title. | `.claude/commands/hive-new.md` |
| `/hive-work <key>` | Run the `work` prompt on a ticket. | `.claude/commands/hive-work.md` |
| `/hive-end` | Run the `end` prompt. | `.claude/commands/hive-end.md` |

`hive-work.md`:

```markdown
Call the `hive_workflow` tool of the `hive` MCP server with name `work` and {"key": "$ARGUMENTS"}, then follow the returned instructions.
```

The other three are the same line with this part changed:

- `hive-new.md`: ``name `new` and {"title": "$ARGUMENTS"}``
- `hive-start.md`: ``name `start` ``
- `hive-end.md`: ``name `end` ``

A minimal prompt, `workflow/work.md` in the context repo:

```markdown
---
description: Work a ticket
arguments:
  - name: key
    required: true
---
Read ticket {{key}}, plan the change, then implement it.
```

## Hooks

`hive attach` adds a PreToolUse guard to `.claude/settings.local.json` (Claude Code) or `.codex/hooks.json` (Codex). It is a role check, not a sandbox:

- Only agent types listed under `hands` in the context repo's `hooks/policy.yaml` may edit files or run mutating commands. The main agent and other subagents may only run allowed read-only commands.
- The seed ships no `hooks/policy.yaml`, so until you add one, subagents are blocked too.
- Codex: trust the hook once with `/hooks`.
- Claude Code below 2.1.295 fails open if the guard crashes or times out.
- A guard of your own in `~/.claude/settings.json` replaces Hive's on Claude.

To let your hands agents edit, commit `hooks/policy.yaml` to the context repo:

```yaml
version: 1
mode: "strict"
hands: ["hands-careful", "hands-mechanical"] # your agent type names
handlers:
  - id: "guard"
    builtin: "guard_tool"
    blocking: true
```

Push it and have each developer run `hive setup` again.

No MCP server is registered for you. `hive detach` removes the guard. See [ADR 0005](docs/adr/0005-adapter-trust-boundaries.md) and the [hook capability matrix](docs/hook-capabilities.md).

## More

- [Gates and runs, serve and MCP tools, mount](docs/usage.md)
- [Known issues](docs/release-report.md#known-issues)

## Development

Rust 1.89 is pinned in `rust-toolchain.toml`.

```sh
cargo fmt --all -- --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
cargo build --release --locked
cargo deny check && cargo audit   # needs cargo-deny and cargo-audit
```
