# Hive v1 inventory

Pinned SHA: 174193ab7d8e76f40da1e9eab691d25eabb2b336 (see `migration/baseline.md`). All `file:line` references are at that commit. Behaviors are mapped to 2.0 policy in `migration/compatibility.md`.

## 1. MCP registrations

Compared against the requested list (`hive_whoami`, `list`, `read`, `search`, `write`, `delete`, `history`, `revert`, `new_ticket`, `workflow`): the pin registers exactly those ten tools under exactly those names (`hive_` prefix). No alias, no extra tool, no missing tool. One addition outside the list: MCP **prompts**, registered dynamically per valid workflow file (src/mcp.ts:118-133). Server info is `hive` / `0.0.0` (src/mcp.ts:28).

Common to all tools: results are one text content item; objects are `JSON.stringify`-ed, strings are returned raw (src/mcp.ts:10-13). Failures return `isError:true`. Only `ContextError` messages are shown; any other error becomes `internal error` (src/mcp.ts:14-18). Invalid input is rejected by the MCP SDK before the handler runs (text starts `MCP error -32602: Input validation error`). Write tools take the author from the authenticated token (src/mcp.ts:21-25). Every write, delete, revert and new-ticket call is one git commit by the caller, serialised by one in-process lock (src/repo.ts:51-56), after committing stray local edits as `manual edits` (src/repo.ts:107,125-130), and, when an origin exists, pull with rebase first and push after (src/repo.ts:105-123).

| Tool | Input schema | Output | Errors (exact text) | Side effects |
|------|--------------|--------|---------------------|--------------|
| `hive_whoami` (mcp.ts:29-40) | none | `{name,email,shared}` or `null` if no developer | none | none |
| `hive_list` (41-48) | `dir?: string` | `[{name,type:'file'\|'dir'}]` sorted, `.git` hidden (context.ts:86-102) | `not found`, `not a directory`, path guard errors | none |
| `hive_read` (49-57) | `path: string` | `{content,version}`, version = sha256 hex (context.ts:104-117) | `not found`, `not a file`, path guard | none |
| `hive_search` (58-66) | `query: string` | up to 50 `{path,line,text}` over `*.md` (context.ts:119-148) | `query must not be empty` | none |
| `hive_write` (67-81) | `path, content, message: string; base?: string` | `{path,version,commit}`; `commit:null` if nothing changed (repo.ts:158-179) | `message must not be empty`, `file exists; pass base (its current version) to overwrite`, `not found`, `file changed since base; current version <sha256>`, `not a file`, path guard, origin errors | file written, one commit, push |
| `hive_delete` (82-90) | `path, message: string` | `{path,version:null,commit}` (repo.ts:226-233) | `message must not be empty`, `not found`, path guard, origin errors | file removed, one commit, push |
| `hive_history` (91-99) | `path?: string; limit?: int 1-200` | `[{commit,author:{name,email},date,message}]` newest first, default 50 (repo.ts:235-252) | path guard | none |
| `hive_revert` (100-108) | `commit: string` | `{reverted,commit}`; `commit:null` if nothing to undo (repo.ts:253-273) | `commit must be a hex commit id`, `unknown commit`, `revert of SHA7 conflicts with later changes; edit the file instead`, origin errors | revert commit, push |
| `hive_new_ticket` (109-117) | `title: string` | `{key,path,version,commit}` (repo.ts:200-225) | `ticket key must be uppercase letters/digits`, `title must be one non-empty line of at most 200 characters`, origin errors | `tickets/KEY-NNN.md` created, one commit, push |
| `hive_workflow` (134-150) | `name: string; args?: record<string,string>` | rendered text (workflow.ts:90-104) | `workflow NAME is invalid: ...`, `unknown workflow; available: ...`, `missing required argument: X`, `argument X does not match P` | none |

Origin errors (src/repo.ts:81-102,122): `can't reach origin; nothing written`, `context repo diverged from origin; resolve it by hand in the context repo`, `origin is busy; try again` (after 3 rejected pushes, with `reset --hard HEAD~1` rollback).

Path guards (src/context.ts:26-84): NUL or absolute path or `..` escape gives `path outside the context repo`; any `.git` segment (case-insensitive) gives `path inside .git is not allowed`; real-path re-check for symlinks; `path must name a file` for the root.

Workflows (src/workflow.ts): files `workflow/<name>.md` with YAML front matter (`description`, `arguments[]{name,description,required,pattern}`) and a body with `{{name}}` placeholders. Name rule `^[a-z0-9][a-z0-9-]*$`. Invalid files are listed as invalid, not dropped.

## 2. Server transport, config and auth

- Transport (src/server.ts, src/run.ts): Node `http` server on `127.0.0.1:PORT`, `POST /mcp` only, streamable HTTP, stateless (new `McpServer` + transport per request, `sessionIdGenerator: undefined`, server.ts:42-43). Order of checks: `Origin` header present gives 403; missing or unknown bearer gives 401 with `WWW-Authenticate: Bearer`; path other than `/mcp` gives 404; method other than POST gives 405 with `Allow: POST`; refresh or workflow-load failure gives 500.
- Auth (src/auth.ts): `Authorization: Bearer <token>` (case-insensitive scheme); tokens are stored only as sha256 digests in a `Map`; the raw token is not passed on (`auth.token` is `''`, server.ts:50).
- Config (src/config.ts:36-93): env `HIVE_CONTEXT_DIR` (existing dir with `.git`), `HIVE_TOKENS` (JSON object token to `{name,email}`, token >= 32 chars, email contains `@`), `PORT` (1-65535); `ticket_key` read from `project.md` front matter. All problems are reported together as `Invalid Hive config:` plus `- ...` lines, exit 1 (run.ts:7-15). The JSON parse error text is never echoed.
- Startup (src/run.ts:17-25): `checkOrigin` (repo.ts:34-46) refuses an unreachable origin; ready line `hive listening on http://127.0.0.1:PORT`.
- Context repo: a separate git repo (`~/.hive/<owner>/<repo>`), layout from `seed/`: `project.md`, `tickets/`, `specs/`, `decisions/`, `sessions/`, `claims/`, `workflow/`.

## 3. CLI and installer

`src/cli.ts` (bin `hive-collab-context` -> `dist/cli.js`, package.json:8-10):

| Invocation | Behavior | Exit |
|------------|----------|------|
| `--help`, or no argument with non-TTY stdin | prints usage (cli.ts:8-14,20) | 0 |
| no argument on a TTY | prompts `Context repo SSH URL (git@host:owner/repo.git): ` (cli.ts:16,35) | 0 or 1 |
| `<ssh-url>` | `install(url)` (install.ts:309-376) | 0, or 1 with message on stderr |
| `start` | reads `~/.hive/config.json`, builds env, runs the server (cli.ts:29-31, install.ts:378-388) | 1 if not set up here |
| `provider add <id> --detect <dir> --register "<cmd>"`, `provider list`, `provider remove <id>` | edits `providers` in the config (cli.ts:21-28, install.ts:157-184) | 1 on bad input (usage text) |

Install steps (src/install.ts:309-376): project root via `git rev-parse --show-toplevel` (else `not a git repository: run this at the root of your project`); parse SSH URL (`git@host:owner/repo(.git)` or `ssh://git@host[:port]/owner/repo`); clone to `~/.hive/<owner>/<repo>` or accept an existing clone with the same raw `remote.origin.url`; if the context repo is empty, ask for a ticket key, set HEAD to `main`, seed and push; create or reuse the context entry (random 32-byte hex token, first free port from 4000, name and email from project git config or prompts); write `~/.hive/config.json` (dir 0700, file 0600, atomic rename, install.ts:46-54); register with Claude Code (`claude mcp get|remove|add`, install.ts:102-115) and Codex (`~/.codex/config.toml` table, mode 0600, install.ts:117-139) when `~/.claude` / `~/.codex` exist; run user providers; copy `hooks/guard.mjs` to `~/.hive/bin/guard.mjs` (0755, dir 0700); write project files.

Files written in the project (install.ts:226-273 plus tiers): `AGENTS.md` (Hive block between `<!-- BEGIN:hive -->` / `<!-- END:hive -->`), `CLAUDE.md` (`@AGENTS.md`), `.claude/commands/hive-{start,new,work,end}.md`, provider files (below). Files Hive created are added to `.git/info/exclude`. Symlinks and files not written by Hive are never overwritten.

Prompts: URL (above), ticket key (`Ticket key for this new context repo (e.g. HIVE): `), and name/email if git config is empty. Known bug (TRAPS): with piped stdin the readline interface is closed before the ticket-key question, so install fails with `readline was closed`.

Seed CLI (`node src/seed.ts <dir> --key KEY`, seed.ts:118-135): prints `added|skipped PATH` lines and `seeded DIR`; usage error exit 1.

## 4. Hooks (hooks/guard.mjs)

Invoked as `node ~/.hive/bin/guard.mjs <claude|codex> <hands,csv>` with the tool call as JSON on stdin; exit 2 plus a stderr message means deny, exit 0 allow (guard.mjs:52-65).

- Edit tools: Claude `Edit, Write, NotebookEdit, MultiEdit, Bash`; Codex `Bash, apply_patch` (guard.mjs:5-8). Any other tool is allowed (:45). Unknown provider is denied (:44).
- A caller whose `agent_type` is in the hands list is allowed (:46-47). `model` never grants anything.
- Otherwise `Bash` is allowed only if every `&&`/`||`/`;`/`|`/`&`/newline segment is read-only: `git status|log|diff|show|rev-parse|ls-files`, `git branch` list flags, `find` without delete/exec, `rg` without `--pre`, `ls cat head tail wc grep pwd echo`, `yarn test|lint|type-check`, `npm test`, `node --test` (:9-34). Any quote, backtick, `>`, `\`, `$`, `{`, `}` or `<(` makes it non-read-only (:31).
- Unparseable stdin is treated as an edit by an unknown caller (:54-59).
- Registration (tiers.ts:156-182): Claude `PreToolUse` matcher `Edit|Write|NotebookEdit|MultiEdit|Bash` in `.claude/settings.local.json`; Codex matcher `^(Bash|apply_patch)$` in `.codex/hooks.json`. Claude is skipped if the user has their own guard (install.ts:283-307).

## 5. Seed (src/seed.ts, seed/)

17 files: `project.md` (front matter `base_branch, verify, commit_format, tracker, github_repo`; `ticket_key` is added first, quoted), README placeholders in `claims/ decisions/ sessions/ specs/ tickets/`, and 11 workflows in `workflow/`: `ci end moved new-issue new-jira new review-pr rollbar start-ticket start work`. Behavior: never overwrite (`skipped`), never write through a symlink, skip files already tracked (case-insensitive), `git init -b main` when the target is not a repo root, commit `seed: Hive context repo`, roll back on failure (seed.ts:28-116).

## 6. Providers and tiers (src/tiers.ts)

| Provider | Detect | brain / escalation / careful / mechanical | Files written |
|----------|--------|--------------------------------------------|---------------|
| claude | `~/.claude` | sonnet / opus / sonnet / haiku | `.claude/agents/hands-careful.md`, `hands-mechanical.md`, `brain-opus.md`, `.claude/settings.local.json` (`model`, guard hook) |
| codex | `~/.codex` | gpt-6.1-terra / gpt-6.2-sol / gpt-6.1-terra / gpt-6-luna | `.codex/agents/hands-careful.toml`, `hands-mechanical.toml`, `brain-sol.toml`, `.codex/config.toml` (`model`), `.codex/hooks.json` (guard) |
| user-defined | `detect` path from `provider add` | none: advisory mode, role rules in AGENTS.md only, no guard | whatever `register` does (`{url}`, `{token}` substituted, run with `/bin/sh -c`) |

Tier rules text (`TIER_RULES`, tiers.ts:21-28) is injected into the AGENTS.md block. Generated YAML/TOML scalars are quoted (TRAPS). Ownership markers: `---\nname: hands-`, `<!-- hive: generated by hive-collab-context -->`, `# hive:`.

## 7. Tests per area

17 files, 348 tests at the pin (baseline gate): auth 3, build 5, ci 4, cli 2, config 7, context 12, guard 6 (table-driven), install 39, mcp 29, provider 11, repo 33, seed 27, server 5, smoke 1, sync 13, tiers 17, workflow 11. Counts are `it(`/`test(` call sites; table-driven tests expand to more at run time.

## 8. Licenses

- Project: root `LICENSE` is MIT (`LICENSE:1` `MIT License`); `package.json:6` `"license": "MIT"`. Evidence: both files at the pin. Resolved.
- Runtime dependencies (package.json:38-42): `@modelcontextprotocol/sdk` 1.32.2 MIT, `yaml` 2.9.1 ISC, `zod` 4.6.7 MIT. Evidence: `license` field in each `node_modules/<pkg>/package.json`; each package also ships a `LICENSE` file.
- Runtime closure (93 packages resolved from the three roots through `dependencies` and `optionalDependencies` in `node_modules`): 82 MIT, 8 ISC (`inherits isexe once setprototypeof which wrappy yaml zod-to-json-schema`), 2 BSD-3-Clause (`fast-uri qs`), 1 BSD-2-Clause (`json-schema-typed`). All declare an SPDX id; none is copyleft.
- Dev dependencies (not shipped): `@eslint/js` 10.0.1 MIT, `@types/node` 22.20.5 MIT, `eslint` 10.15.0 MIT, `typescript` 6.0.3 Apache-2.0, `typescript-eslint` 8.72.2 MIT, `vite` 8.3.8 MIT, `vitest` 5.1.0 MIT.
- Bundled assets: `seed/` and `hooks/guard.mjs` are written in this repo and covered by the root MIT license; no third-party text is vendored.
- Unresolved: (1) the check read the declared `license` field only; the license text of each of the 93 transitive packages was not compared with its declaration. (2) `package.json` `files` does not list `LICENSE`; npm includes a root LICENSE file automatically, but the published tarball was not unpacked here. (3) Dev-tool transitive licenses were not enumerated. (4) The `docs/superpowers/specs/` design note has no separate license statement; it falls under the root MIT license.

## 9. v1 context formats (HIVE-033)

Only the untouched seed sample exists as a real v1 context (ruling R3), so the fixtures are built from the seed formats.

| v1 path | Format | Fixture | Disposition |
|---------|--------|---------|-------------|
| `project.md` | front matter `ticket_key`, base_branch, verify, commit_format, tracker, github_repo | `rust/tests/fixtures/migrate/v1/project.md` | keep byte-identical; `hive serve` still reads `ticket_key` from it |
| `tickets/KEY-NNN.md` (`AX-123.md` in Jira mode) | title, status, assignee, links, optional jira_reconcile | `rust/tests/fixtures/migrate/v1/tickets/HIVE-001.md`, `HIVE-002.md`, `AX-123.md` | add `id` (file name) and `summary` (title); everything else byte-for-byte |
| `decisions/*.md`, `specs/*.md` | markdown, front matter optional | `rust/tests/fixtures/migrate/v1/decisions/`, `rust/tests/fixtures/migrate/v1/specs/login.md` | add or fill `id`, `title` (first H1, else file name), `summary`, `status` (`active` if absent) |
| `*/README.md` | plain markdown | `rust/tests/fixtures/migrate/v1/{tickets,decisions,specs,sessions,claims}/README.md` | keep; not a record |
| `sessions/`, `claims/`, `workflow/` | v1 prompts and claim front matter | `rust/tests/fixtures/migrate/v1/sessions/`, `claims/rollbar-7.md`, `workflow/` | keep unchanged |
| nested or unknown files | anything | generated by `rust/tests/cli.rs` `V1_EXTRAS` (`notes/nested/idea.md`) | keep, not indexed; listed in the report |
| tracked logs and caches | `.obsidian/`, `*.log`, and similar | generated by `rust/tests/cli.rs` `V1_EXTRAS` | removed in the migration commit |
| tracked credentials | `.env*`, keys (incl. `.p12`, `.pfx`), `.git-credentials`, `.pgpass`, `.aws/credentials`, and similar | generated by `rust/tests/cli.rs` `V1_EXTRAS` | removed in the migration commit; flagged "still in history, rotate" |
| malformed records | bad YAML, CRLF, over 256 KiB, duplicate id, dangling link, symlink | generated by `rust/src/migrate/tests.rs` | unresolved, with the path; blocks publishing |
| (new) `schema.json` and the v2 bundle | `{"schema_version":2}`, `AGENTS.md`, `policy/PROJECT.md`, `workflows/standard/` | `rust/seed/` (`onboard::SEED`) | added; an existing path is a conflict |
