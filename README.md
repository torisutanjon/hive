# Hive

Hive is a shared MCP server that gives every developer's agent one workflow and one context: tickets, specs, decisions and session notes. They are stored as markdown in a git repo. Every change is a commit by the developer who made it. This means a team's agents stop starting from nothing each session, and nobody keeps the project's context only in their own head.

## Prerequisites

- Node >= 22.18
- git
- SSH access to the context repo (`git@host:owner/repo.git`)
- Claude Code and/or Codex

## Install

In your project (the root of a git repo), run:

```sh
npx hive-collab-context git@github.com:your-org/your-context.git
```

Use your context repo's SSH URL.

If the context repo is empty, the installer asks for a ticket key (for example `HIVE`), seeds the repo and pushes it. If it already has content, the installer reuses it. Without an argument it asks for the URL.

The installer sets up:

- `~/.hive/config.json`: your local token, port and name for this context repo. The context repo is cloned to `~/.hive/<owner>/<repo>`. If git has no `user.name` or `user.email`, the installer asks for them.
- MCP registration: Claude Code (if `~/.claude` exists) and Codex (if `~/.codex` exists) get a Hive server pointing at `http://127.0.0.1:<port>/mcp`. For other clients it prints the endpoint.
- Brain and hands tiers, for each agent it found: `.claude/agents/` and `.codex/agents/` files for the careful and mechanical hands, the brain model pinned in `.claude/settings.local.json` or `.codex/config.toml`, and a guard script copied to `~/.hive/bin/guard.mjs` and wired in as a hook. The guard stops the brain from editing files. Codex runs the guard only after you trust it: run `/hooks` once in the project and approve it (the installer reminds you).
- Project files: a Hive block in `AGENTS.md`, `@AGENTS.md` in `CLAUDE.md`, and `.claude/commands/hive-start.md`, `hive-new.md`, `hive-work.md` and `hive-end.md`. Files Hive creates that git does not track are added to `.git/info/exclude`.

Defaults: the brain runs on `sonnet` (Claude) or `gpt-6.1-terra` (Codex). Each agent also gets a read-only escalation agent, `brain-opus` (`opus`) and `brain-sol` (`gpt-6.2-sol`), for hard tasks: security, auth or secrets; SQL migrations or DB functions; a new feature design or a changed shared interface; work across repos; a root cause still unknown after one quick look; or confidence below 75%. The escalation agent investigates and returns a plan; the brain dispatches the hands.

Guard limits:

- The guard is a role check, not a sandbox. Its read-only allowlist includes the project's test, lint and type-check commands, and those run project code.
- The guard covers `Edit`, `Write`, `NotebookEdit`, `MultiEdit`, `Bash`, `PowerShell` and `Monitor` on Claude, and `Bash` (including unified exec) and `apply_patch` on Codex. It does not cover MCP tools.
- On Claude Code 2.1.295 and newer the guard fails closed (`onFailure: "block"`): a guard crash or timeout blocks the tool call. Older versions fail open on a crash or timeout; the installer warns when it sees one.
- Roles match exactly. `claude --agent hands-careful` gives the main thread hands rights, so do not launch the brain that way. Plugin-prefixed agents such as `plugin:hands-careful` are not hands and are denied.
- Codex runs the hooks only after you trust them with `/hooks`, and skips them after any change until you trust them again. Unsupported hook output fails open. Input sent into a running shell (`write_stdin`) is not re-checked.
- Updating: re-run the installer in every project so the new matcher and `onFailure` apply.
- The Codex sandbox is not per-agent, so `brain-sol` is read-only only through the guard.
- A guard of your own in `~/.claude/settings.json` replaces Hive's on Claude.
- Codex needs `/hooks` trust again after any upgrade that changes the hook.

Run it again at any time. It changes only what is out of date.

Alternative: install it globally, then run the same command.

```sh
npm i -g hive-collab-context
hive-collab-context git@github.com:your-org/your-context.git
```

## Usage

Start Hive in your project and keep it running:

```sh
npx hive-collab-context start
```

It must run from inside the project you set up. It listens on 127.0.0.1 only.

An agent runs a workflow by calling the `hive_workflow` tool with the workflow name. The project's `AGENTS.md` says how:

- Start a session: `hive_workflow` with `{ "name": "start" }`.
- File a ticket: `hive_workflow` with `{ "name": "new", "args": { "title": "..." } }`.
- Work a ticket: `hive_workflow` with `{ "name": "work", "args": { "key": "HIVE-001" } }`.
- End a session: `hive_workflow` with `{ "name": "end" }`.

In Claude Code you can also use `/hive-start`, `/hive-new <title>`, `/hive-work <key>` and `/hive-end`. Clients with prompt support also list the workflows as MCP prompts.

### Other agents

Add an agent Hive does not know by giving it a detect path and a register command. `{url}` and `{token}` in the command are replaced with the endpoint and your token:

```sh
npx hive-collab-context provider add myagent --detect ~/.myagent --register "myagent mcp add hive {url} --header 'Authorization: Bearer {token}'"
npx hive-collab-context provider list
npx hive-collab-context provider remove myagent
```

`--detect` is an absolute path or starts with `~/`. The register command runs on install when that path exists, and must contain `{url}`. These agents work in advisory mode: the role rules are in `AGENTS.md` and there is no guard. `provider remove` forgets the provider in Hive; its registration in that agent stays.

## Updating

Run the installer again in each project when a new version changes the setup, then restart Hive:

```sh
npx hive-collab-context@latest git@github.com:your-org/your-context.git
npx hive-collab-context@latest start
```

If you installed globally, run `npm i -g hive-collab-context@latest` first.

Re-run the installer in every project: the shared `~/.hive/bin/guard.mjs` denies Codex hands in projects that are still wired the old way.

Existing context repos keep their `workflow/work.md` (seed never overwrites it). To get the model-call and escalation text, copy the step 2 text from `legacy/seed/workflow/work.md` by hand.

Existing context repos must add `ticket_key: <KEY>` (the prefix you already use) to the frontmatter of `project.md` before upgrading, or Hive will not start.

## Tools

| Tool | Purpose |
| --- | --- |
| `hive_whoami` | Show who you are authenticated as. |
| `hive_list(dir?)` | List one folder of the context repo (default: root). |
| `hive_read(path)` | Read a file. Returns `{content, version}`. |
| `hive_search(query)` | Case-insensitive text search over the markdown files (up to 50 matches). |
| `hive_write(path, content, message, base?)` | Write a file as one commit by you. Omit `base` to create; to overwrite, pass `base` = the `version` from `hive_read` (rejected if the file changed since). |
| `hive_delete(path, message)` | Delete a file and commit it. |
| `hive_history(path?, limit?)` | Show commit history, for one file or the whole repo. |
| `hive_revert(commit)` | Undo a commit with a revert commit by you; fails without changes on conflict. |
| `hive_new_ticket(title)` | Create the next `KEY-###` ticket; numbers are never reused. |
| `hive_workflow(name, args?)` | Render a workflow prompt as text, for clients without prompt support. |

## Workflow

The seeded prompts:

- `start`: list tickets by status and recap the last session.
- `new {title}`: draft a ticket with you, then file it.
- `new-jira {key}`: with `tracker: jira`, file a ticket from a pasted Jira ticket (Jira stays the source of truth).
- `moved {key}`: confirm you moved a ticket in Jira; clears it from the MOVE THESE IN JIRA list in `start`.
- `work {key}`: work a ticket end to end (goal, approach, failing test, build, verify, review), then stop before pushing.
- `end`: draft today's session note and save it on approval.
- `start-ticket {key}`: load the ticket, its linked specs and decisions, and project settings (read only).
- `review-pr {number}`: review a pull request against its ticket and the ticket's linked specs and decisions; posts only after you say yes.
- `ci {branch}`: show GitHub Actions results for a branch and explain failures (read only).
- `new-issue {title}`: draft a GitHub issue, check for duplicates, create it only after you say yes.
- `rollbar {item}`: turn a Rollbar error into a GitHub issue and a ticket without duplicates. It claims the error in the shared context automatically, then asks before creating the issue and before creating the ticket. Needs a shared context repo.

They are plain markdown in `workflow/` of the context repo. Edits apply on the next request; new files appear after the client reconnects. `project.md` holds `base_branch`, `verify`, `commit_format` and `tracker` (`hive` or `jira`) for the `work` workflow.

The GitHub workflows use your agent's own GitHub access (the `gh` CLI or a GitHub MCP server); Hive stores no GitHub credentials.

## Context repo

```
workflow/    prompts
tickets/     one file per ticket
specs/       specs
decisions/   decisions
sessions/    session notes
claims/      one claim per external item (the cross-machine lock)
project.md   base_branch, verify, commit_format
```

Direct edits (for example in Obsidian) are fine: Hive commits them as "manual edits" before its next write.

## Share with teammates

One person creates an empty repo on GitHub (no README, no files) and runs the installer with its SSH URL. The installer seeds it and pushes it.

Everyone else runs the same command in their own project with the same URL. The installer clones the repo and registers their agents.

Each developer runs their own Hive. Hive pulls before every change and pushes after it. Reads pull at most every 30 s. If origin is unreachable (10 s connect timeout), writes are refused. Hive uses your own git SSH key and stores no GitHub credentials. At startup it exits if origin can't be reached.

## Hive 2.0 onboarding (preview)

The sections above describe v1. Hive 2.0 is a single binary, published as a pre-release for Linux x86_64 only. It needs `git` and `sh`; the installer also needs `curl` and `sha256sum`.

### Install

Download `install.sh` to a file, read it, then run it:

```sh
curl -fsSLO https://github.com/torisutanjon/hive/releases/download/<tag>/install.sh
less install.sh
sh install.sh --version <tag>
```

Never pipe `curl` into `sh`: the script redirects stdin to `/dev/null`, so in some shells (bash as `sh`, for example) a piped script stops there, exits 0 and silently installs nothing.

It checks the binary against the release's `SHA256SUMS` and installs it to `~/.local/bin` (override with `HIVE_BIN_DIR`). To update, run it again with a newer tag. `sh install.sh --rollback` undoes the last update.

### Maintainer

In the app repo (an empty context repo is seeded):

```sh
hive init --project-key <KEY> --context-remote git@github.com:your-org/your-context.git
git add .hive/project.yaml && git commit -m "add Hive project manifest"
```

`--branch` sets the context branch (default `main`).

### Verify gates

The seeded workflows define no gates, so `hive run verify` has nothing to run until you add some. In the context repo, add `commands/test.yaml`:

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

### Contributor

In a clone of the app repo:

```sh
hive setup --dry-run                 # show the plan, change nothing
hive setup                           # clone the context, then type yes to approve its bundle
hive attach --agent claude-code      # or codex
hive doctor                          # check prerequisites, trust and attach state
hive detach                          # remove what attach added
```

`hive setup` asks for approval on the terminal and asks again when the bundle changes. Codex users trust the guard once with `/hooks` inside Codex. No MCP server is registered; agents read context with `hive read`.

Hive never updates itself and installs no global hooks.

## Development

To work on Hive itself, or to run it without the installer, set it up by hand. This needs yarn 1. The TypeScript v1 lives in `legacy/`; run these commands there.

1. Install dependencies:

   ```sh
   yarn install
   ```

2. Create a context repo. `--key` is the ticket prefix; it is saved as `ticket_key` in `project.md`:

   ```sh
   yarn seed ~/hive-context --key HIVE
   ```

3. Make a token (at least 32 characters is required):

   ```sh
   node -e "console.log(require('crypto').randomBytes(24).toString('hex'))"
   ```

4. Start Hive:

   ```sh
   export HIVE_CONTEXT_DIR=~/hive-context
   export HIVE_TOKENS='{"<token>":{"name":"Your Name","email":"you@example.com"}}'
   export PORT=4000
   yarn start
   ```

   It prints `hive listening on http://127.0.0.1:4000`. A bad config prints every problem and exits 1.

### Configuration

| Variable | Meaning |
| --- | --- |
| `HIVE_CONTEXT_DIR` | Path to the context repo. Must be a git repo. |
| `HIVE_TOKENS` | JSON map `token → {name, email}`, one entry per developer. Each token is at least 32 characters. |
| `PORT` | 1–65535. |

The ticket prefix is `ticket_key` in the context repo's `project.md` frontmatter: uppercase letters/digits starting with a letter (`^[A-Z][A-Z0-9]*$`, e.g. `HIVE`). Set it once with `yarn seed <dir> --key HIVE`; everyone on the repo shares it. Hive will not start without it.

Hive listens on 127.0.0.1 only.

### Connect your agent

The endpoint is `http://127.0.0.1:<PORT>/mcp`, with the header `Authorization: Bearer <token>`.

**Claude Code:**

```sh
claude mcp add --transport http hive http://127.0.0.1:4000/mcp --header "Authorization: Bearer <token>"
```

Then run `/mcp` to check it is connected. Prompts appear as `/mcp__hive__<name>`.

**Cursor:** `.cursor/mcp.json` (project) or `~/.cursor/mcp.json`:

```json
{ "mcpServers": { "hive": { "url": "http://127.0.0.1:4000/mcp", "headers": { "Authorization": "Bearer <token>" } } } }
```

**VS Code:** `.vscode/mcp.json`. It asks for the token once and keeps it out of the file:

```json
{
  "inputs": [{ "type": "promptString", "id": "hive-token", "description": "Hive token", "password": true }],
  "servers": { "hive": { "type": "http", "url": "http://127.0.0.1:4000/mcp", "headers": { "Authorization": "Bearer ${input:hive-token}" } } }
}
```

Never commit a real token to a repo.

### Checks

```sh
# Hive 2.0, from the repo root
cargo fmt --all -- --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked

# v1
cd legacy
yarn type-check
yarn lint
yarn test
```
