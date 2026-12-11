# Hive v1 threat model

Pinned SHA: 174193ab7d8e76f40da1e9eab691d25eabb2b336. Code references are `file:line` at the pin. Behaviors are in `migration/inventory.md`; policies in `migration/compatibility.md`; risks in `migration/risk-register.md`.

Evidence note: facts about Claude Code and Codex hook behavior (T-HOOK-01 to T-HOOK-07, T-MCP-06) come from the audit findings handed to this goal, citing official docs retrieved 2026-12-10 (`code.claude.com/docs/en/hooks.md`, `learn.chatgpt.com/docs/hooks`, openai/codex `rust-v0.170.0` and `rust-v0.175.0` source). This worker did not re-fetch them; `migration/verification-matrix.md` (G6) carries the citations. HIVE-037 is the v1 follow-up ticket for the hook gaps; it lands after the pin and is tracked in `migration/fix-ledger.md`.

## 1. Assets

| Asset | Where | Why it matters |
|-------|-------|----------------|
| Bearer token per developer | `~/.hive/config.json` (0600, dir 0700; src/install.ts:46-54), Claude local MCP config, `~/.codex/config.toml` (0600; install.ts:135-137) | Grants write access to the shared context as that developer |
| Shared context repo (tickets, specs, decisions, sessions, workflows) | `~/.hive/<owner>/<repo>` and its git origin | Team memory; content is read by agents as instructions |
| Commit attribution | git author on every write (src/repo.ts:139) | Audit trail of who changed what |
| Project source tree | the user's repo | The brain must not edit it; hands may |
| Hook guard and agent files | `~/.hive/bin/guard.mjs`, `.claude/`, `.codex/`, `AGENTS.md` | Policy that decides who may edit |
| SSH key and git credentials | user's agent/keys | Used by clone, pull, push; never handled by Hive |

## 2. Actors

| Actor | Trust |
|-------|-------|
| Developer (human) | Trusted; owns the machine and the tokens |
| Brain agent (main thread of Claude Code or Codex) | Semi-trusted: should plan and read, not edit |
| Hands agent (subagent with `hands-*` role) | Trusted to edit the project; cannot be proven from the payload alone |
| Teammate with a token or push rights | Trusted to write context; their content is untrusted as instructions |
| Other local process or user on the machine | Untrusted; can reach loopback and, if same user, the config files |
| Web page in a local browser | Untrusted; can send requests to loopback |
| Git origin / hosting provider | Trusted for availability, not for content integrity |
| npm registry / package supply chain | Trusted at install time only |

## 3. Entry points

1. MCP over HTTP: `POST http://127.0.0.1:PORT/mcp` with a bearer token (src/server.ts:9-62).
2. CLI: `npx hive-collab-context <ssh-url>|start|provider ...` (src/cli.ts:18-44).
3. Installer side effects: files in `~`, project and agent config (src/install.ts:309-376).
4. Hook process: `node ~/.hive/bin/guard.mjs <provider> <hands>` with provider JSON on stdin (hooks/guard.mjs:52-65).
5. Env for `start`: `HIVE_CONTEXT_DIR`, `HIVE_TOKENS`, `PORT` (src/config.ts:36-93).
6. User provider `register` commands run via `/bin/sh -c` (src/install.ts:141-153).
7. The context repo content itself (files written by teammates, workflow files rendered to agents).
8. Git remote traffic over SSH (clone, pull, push).

## 4. Trust boundaries

- B1 browser/other process -> loopback HTTP server (Origin and bearer checks).
- B2 MCP client (agent) -> Hive server -> filesystem and git (path guards, attribution).
- B3 Hive -> git origin (SSH; content not verified).
- B4 agent runtime -> hook process (provider-supplied payload; decision by exit code).
- B5 installer -> user config of other tools (`~/.claude`, `~/.codex`, project files).
- B6 context repo content -> agent prompt (teammate text becomes instructions).

## 5. Threats

Residual risk is the author's rating (low, medium, high) after the current controls. Each threat names the migration implication for Hive 2.0.

### MCP and server (B1, B2)

**T-MCP-01 Token theft or replay.**
- Surface: bearer token over plaintext loopback HTTP; stored in `~/.hive/config.json` and agent configs.
- Controls: server holds only sha256 digests (src/auth.ts:7-20); raw token is dropped after auth (src/server.ts:50); config dir 0700, file 0600 (src/install.ts:46-54); Codex config 0600 (install.ts:136-137); errors never echo tokens (install.ts:111-113,147-150; config.ts:53-56); tokens must be 32+ chars (config.ts:65).
- Residual: medium. Any process of the same OS user can read the files. Tokens do not expire and are not scoped by path.
- Migration: keep 0600 files and digest-only comparison (constant time); consider token rotation and per-token scopes in ADR 0005.

**T-MCP-02 DNS rebinding and browser requests to loopback.**
- Surface: any web page can attempt `fetch('http://127.0.0.1:PORT/mcp')`.
- Controls: bind to `127.0.0.1` only (src/run.ts:23); any `Origin` header gets 403 before auth (src/server.ts:12-16); bearer required (server.ts:17-22).
- Residual: low. `Host` is not validated; non-browser clients are unaffected by `Origin`.
- Migration: rmcp advisory RUSTSEC-2026-0189 (DNS rebinding on its HTTP server, fixed in 1.4.0 or later) shows the class; keep the Origin rule and add a Host check. Fixtures SRV-ORIGIN-001 and SRV-AUTH-001 guard it.

**T-MCP-03 Path traversal, `.git` access, symlink escape.**
- Surface: `path` arguments of list, read, search, write, delete, history.
- Controls: lexical check for NUL, absolute and `..` (src/context.ts:27-34); `.git` segments denied case-insensitively (context.ts:19-20,31-33); real-path re-check for symlinks (context.ts:42-61,64-84); search skips escaping symlinks (context.ts:129-132); git runs with literal pathspecs (src/repo.ts:27-32).
- Residual: low to medium. Check-then-use gap between `realpath` and the write (time of check to time of use); symlink creation inside the context dir by a local attacker.
- Migration: preserve all messages (fixtures GIT-PATH*-001, GIT-SYMLINK-001, GIT-SYMLINK-002); in Rust prefer `openat`-style no-follow opens.

**T-MCP-04 Attribution without authorization.**
- Surface: any valid token can write, delete or revert any path.
- Controls: author is the token holder (src/mcp.ts:21-25, repo.ts:139); committer fixed to `Hive`; history readable (`hive_history`).
- Residual: medium. No per-path ACL, no signed commits; a stolen token is indistinguishable from its owner.
- Migration: preserve attribution; evaluate commit signing and path scopes (ADR 0005).

**T-MCP-05 Information leakage in errors.**
- Surface: tool error text.
- Controls: only `ContextError` messages are returned, everything else is `internal error` (src/mcp.ts:14-18); fixture MCP-ERROR-001.
- Residual: low. SDK validation messages are returned verbatim (MCP-INPUT-001).
- Migration: keep the masking rule in the Rust error type.

**T-MCP-06 MCP tools are not guarded on either provider.**
- Surface: `hive_write`, `hive_delete`, `hive_revert`, `hive_new_ticket` are edits to the shared context that no PreToolUse matcher covers (matchers are `Edit|Write|NotebookEdit|MultiEdit|Bash`, src/tiers.ts:161; `^(Bash|apply_patch)$`, tiers.ts:179).
- Controls: none by design; the tools are the sanctioned write path and are attributed per token.
- Residual: medium. The brain can change shared context while barred from editing the project.
- Migration: decide in ADR 0005 whether MCP writes need a role check; matchers for MCP tool names are possible on both providers.

**T-MCP-07 Prompt injection through context content.**
- Surface: files, tickets and workflow text written by teammates (or an attacker with push rights) are read by agents (`hive_read`, `hive_search`, `hive_workflow`, prompts; src/workflow.ts:90-104).
- Controls: git history and attribution only. Workflows are validated for shape, not content (workflow.ts:21-66).
- Residual: high. Content is trusted as instruction text.
- Migration: stage contracts treat context as data with typed inputs; mark untrusted content in rendered output; review rights on the context repo.

**T-MCP-08 Resource exhaustion.**
- Surface: large bodies, many requests, slow origin.
- Controls: loopback only; one in-process write lock serialises mutations (src/repo.ts:51-56); git calls have no timeout beyond SSH `ConnectTimeout=10` (repo.ts:31).
- Residual: low. No request size limit, no rate limit.
- Migration: set body and file size limits and git timeouts in the Rust server.

### Repository operations (B2, B3)

**T-GIT-01 Argument and pathspec injection.**
- Controls: `execFile` without a shell (src/repo.ts:9,58-65); `GIT_LITERAL_PATHSPECS=1` (repo.ts:29); revert id must match `^[0-9a-f]{7,40}$` (repo.ts:254); all paths go after `--` (repo.ts:176,231).
- Residual: low. A commit message that starts with `-` is passed as the value of `-m`, not parsed as an option.
- Migration: preserve; fixtures GIT-PATHSPEC-001, MCP-REVERT-003.

**T-GIT-02 Hostile or compromised origin.**
- Surface: pull with rebase brings arbitrary content; no signature check.
- Controls: SSH-only URLs at install (src/install.ts:23-31); clone dir must match the raw `remote.origin.url` (install.ts:68-78); non-interactive git (`GIT_TERMINAL_PROMPT=0`, SSH BatchMode; repo.ts:27-32); `checkOrigin` at start (repo.ts:34-46).
- Residual: medium. Content integrity relies on the host; combines with T-MCP-07.
- Migration: keep SSH-only; consider signed commits or pinned remote policy.

**T-GIT-03 Lost updates and concurrent writers.**
- Controls: optimistic `base` version (src/repo.ts:171-173); one in-process lock (repo.ts:51-56); retry up to 3 pushes then roll back (repo.ts:105-123).
- Residual: medium. Two Hive processes on one clone (two projects sharing a context) are not serialised; `reset --hard HEAD~1` on push failure (repo.ts:116,119) assumes HEAD is the commit just made.
- Migration: ADR 0004 forbids concurrent v1 and v2 writers, but v1 has no lock file (only the in-process chain, src/repo.ts:50-56) and no schema check, so exclusion is a manual stop-all-v1 runbook step until v1 gains a schema-version check or lock file (fix-ledger candidate). 2.0 adds a cross-process lock.

**T-GIT-04 Auto-commit of stray files.**
- Surface: anything left in the context dir is committed as `manual edits` and pushed (src/repo.ts:107,125-130).
- Controls: none (by design, GIT-MANUAL-001).
- Residual: medium. A secret pasted into the clone is published to the origin.
- Migration: policy `migrate`: 2.0 should refuse or list stray files instead of publishing them.

### CLI and installer (B5)

**T-INS-01 Token exposure on the command line.**
- Surface: `claude mcp add ... --header "Authorization: Bearer <token>"` (src/install.ts:109) is visible in the process list while it runs; user providers substitute `{token}` into a shell command (install.ts:144).
- Controls: failures never echo argv (install.ts:111-113,147-150; TRAPS).
- Residual: medium (short window, same-user visibility).
- Migration: pass secrets by file or stdin where the agent CLI allows.

**T-INS-02 Command execution from `providers` config.**
- Surface: `register` runs with `/bin/sh -c` after plain string replacement of `{url}` and `{token}` (src/install.ts:141-153).
- Controls: config file is 0600; `provider add` requires `{url}` and an absolute or `~/` detect path (install.ts:158-160); ids are validated (install.ts:155,158).
- Residual: medium. Anyone who can write `~/.hive/config.json` gets code execution on the next install; values are unquoted.
- Migration: run argv without a shell, or quote substitutions; document that providers are trusted code.

**T-INS-03 Writing through links in the project.**
- Controls: symlinks and non-regular files are skipped, files not written by Hive are kept (src/install.ts:212-248); `.git/info/exclude` only for created files (install.ts:259-270); atomic config write (install.ts:50-53).
- Residual: low. Check-then-write window.
- Migration: preserve; fixture TIERS-NOTOWNED-001.

**T-INS-04 Supply chain of the installer.**
- Surface: `npx hive-collab-context` runs code from npm with the user's privileges.
- Controls: package `files` allow-list (package.json:11-15); few dependencies (3 runtime, 93 in the closure; inventory section 8).
- Residual: medium. No provenance or signature check by the user.
- Migration: ADR 0002: release binaries with a checksum manifest on GitHub Releases; consider provenance attestations.

### Hooks (B4)

**T-HOOK-01 Claude matcher misses write-capable tools (gap at the pin, fixed by HIVE-037).**
- Surface: the Claude guard matcher is `Edit|Write|NotebookEdit|MultiEdit|Bash` (src/tiers.ts:161) and `EDIT_TOOLS.claude` lists the same names (hooks/guard.mjs:5-8). `PowerShell` is not listed, and `decide()` allows every tool not in the list (guard.mjs:45), so the brain can write files through it. `Monitor` is reached only through the `Bash` matcher, on Claude Code 2.1.314 or later.
- Controls: none for the missing tools at the pin. Fixed on `develop` by HIVE-037 (`34715b7`): the matcher and `EDIT_TOOLS.claude` include `PowerShell` and `Monitor`; the pin still has the gap.
- Residual: medium. MCP tools are not covered; existing installs keep the old matcher until the installer is re-run in each project.
- Migration: matcher and tool lists become data owned by the Claude adapter, checked against the verification matrix; default-deny for unknown write-capable tools in the strict profile (ADR 0005).

**T-HOOK-02 Claude PreToolUse command hooks fail open.**
- Surface: a hook that crashes, times out or exits with a code other than 2 does not block unless the hook object sets `"onFailure": "block"` (Claude Code 2.1.295 or later). The installer writes `{type:'command', command}` only (src/tiers.ts:99).
- Controls: the script itself fails closed on bad input (guard.mjs:54-59) and on unknown providers (guard.mjs:44), but a crash of `node` or a missing file is outside it.
- Fixed by HIVE-037 (`34715b7`): the installer writes `onFailure: "block"` on Claude Code 2.1.295 or later; the pin still has the gap.
- Residual: medium. Older Claude Code still fails open on a crash or timeout (the installer warns); existing installs need a re-run.
- Migration: adapter writes `onFailure: "block"` when the detected version supports it, and reports it in a doctor check.

**T-HOOK-03 `claude --agent hands-careful` gives the main thread hands rights.**
- Surface: the guard trusts `agent_type` from the payload (guard.mjs:46-47); Claude sets it on the main thread when the session starts with `--agent`.
- Controls: none. HIVE-037 (`34715b7`) did not fix this; it documents the limit in README.
- Residual: medium. The brain role is a convention, not an identity.
- Migration: state this limit in ADR 0005 (hooks are not an OS security boundary); strict profile could compare `agent_id` against known subagents.

**T-HOOK-04 Caller identity is provider-supplied.**
- Surface: any payload with a matching `agent_type` string passes (guard.mjs:46-47); `model` is ignored by design (guard.mjs:36-37).
- Controls: only the provider process writes the payload.
- Residual: low to medium. A tool that can forge the payload can already run commands.
- Migration: unknown capabilities count as false (ADR 0005).

**T-HOOK-05 Read-only Bash classifier bypass and arbitrary-code commands.**
- Surface: the brain may run `yarn test|lint|type-check`, `npm test`, `node --test` (guard.mjs:24-26), which execute project-defined scripts, and `cat`/`grep` of any file.
- Controls: segment splitting on `&&`, `||`, `;`, `|`, `&`, newline; reject quotes, backticks, `>`, `\`, `$`, braces, `<(` (guard.mjs:31-33); `git --output*`, `find -delete/-exec`, `rg --pre` rejected (guard.mjs:17,21-22).
- Also: `git branch` is allowed when every later argument starts with `-` (guard.mjs:18). Branch options that set upstream configuration (for example `--set-upstream-to`) write `.git/config` through this read-only check. Fixed by HIVE-037 (`34715b7`, `migration/fix-ledger.md`) with a read-only option allowlist; the pin still has the gap.
- Residual: medium. String parsing is not shell parsing; allowed commands can run repo code or read secrets (HIVE-037 did not change this); at the pin they can also write git config.
- Migration: keep as heuristic; label it advisory; fixtures HOOK-CLAUDE-004 to 006 freeze today's decisions.

**T-HOOK-06 Codex trust, fail-open outputs and gaps.**
- Surface: Codex skips hooks until trusted in `/hooks` and again after any change (installer only logs the instruction, src/install.ts:370); unsupported hook JSON output fails open; `write_stdin` into an already approved shell is not re-checked; `agent_type` is not documented for Codex tool events (it appears as optional in the 0.170.0 bundled schema, and HIVE-018 saw it live); a subagent sandbox is not per-agent; unified exec reports `tool_name` `Bash`.
- Controls: matcher `^(Bash|apply_patch)$` (src/tiers.ts:179); guard exits 2 to deny (guard.mjs:61-64).
- Residual: high for an untrusted or changed hook (silently inactive), medium otherwise.
- Migration: doctor command reports trust state when detectable; strict profile refuses to claim enforcement for Codex; whether an update to the guard re-prompts for trust is **unverified**: a content-only update to `~/.hive/bin/guard.mjs` leaves the `hooks.json` command string unchanged, and it is unconfirmed whether Codex trust covers the script's content or only the hook definition.

**T-HOOK-07 Hooks are not an OS security boundary.**
- Surface: the guard only sees tool calls the provider chooses to send it.
- Controls: none beyond T-HOOK-01 to 06.
- Residual: medium (accepted).
- Migration: ADR 0005 states this and defines strict and advisory profiles.

**T-HOOK-08 Installed guard copy is stale or tamperable.**
- Surface: `~/.hive/bin/guard.mjs` is copied at install time (src/install.ts:360-364); same-user processes can edit it. The one copy is **shared by every project** on the machine, so one install changes the guard for all of them. A tampered or updated guard may run without a fresh trust prompt (see the unverified point in T-HOOK-06).
- Controls: dir 0700, file 0755.
- Residual: low to medium.
- Migration: guard becomes a subcommand of the signed binary (`hive guard`), with a version check.

### Providers and tiers (B5, B6)

**T-TIER-01 Advisory-only providers.**
- Surface: user-defined providers get role text in AGENTS.md and no guard (src/install.ts:152).
- Controls: text only.
- Residual: medium (accepted by design).
- Migration: advisory profile named in ADR 0005; unknown capabilities treated as false.

**T-TIER-02 Agent and rules files are executable policy.**
- Surface: `.claude/agents/*.md`, `.codex/agents/*.toml`, `AGENTS.md` direct what agents do; a teammate who commits them changes agent behavior.
- Controls: Hive-owned markers (src/tiers.ts:109,115,121,128); `kept` when a file is not Hive's (install.ts:238-241); generated scalars are quoted (TRAPS).
- Residual: medium.
- Migration: review agent files like code; checksum the generated set in a doctor check.

**T-TIER-03 A user guard replaces Hive's guard.**
- Surface: when the user has their own PreToolUse guard for Edit or Write, Hive adds none (src/install.ts:283-307,365-369).
- Controls: log line only.
- Residual: low to medium; the user's guard quality is unknown.
- Migration: keep; report it in doctor output.

**T-TIER-04 Delegation from brain to hands is guarded only by instructions.**
- Surface: the brain and escalation agents can still hand edits to hands through the provider's delegation tool (Claude `Agent`, Codex `spawn_agent`). That is the intended path, but nothing checks what is delegated or that the brief matches the plan.
- Controls: AGENTS.md tier rules text (src/tiers.ts:21-28); the guard allows hands by role (hooks/guard.mjs:46-47).
- Residual: medium (accepted by design). A prompt-injected brain can delegate arbitrary edits.
- Migration: ADR 0005 treats delegation as an advisory control; consider logging delegations in the doctor/audit output.

## 6. Coverage check

| Surface | Threats |
|---------|---------|
| MCP | T-MCP-01 to 08 |
| CLI and installer | T-INS-01 to 04 |
| Hooks | T-HOOK-01 to 08 |
| Providers and tiers | T-TIER-01 to 04 |
| Repository operations | T-GIT-01 to 04 |
