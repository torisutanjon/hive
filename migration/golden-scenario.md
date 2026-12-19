# Golden end-to-end scenario: live run checklist

Source: "Golden end-to-end scenario (release blocker)" in the Hive 2.0 Runtime spec (vault `hive/Specs/HIVE-2.0-RUST-RUNTIME-SPEC.md`, section 15). This is the maintainer's live run for HIVE-034 G3 and G5.

Roles (decision 6): Developer A is Claude Code on clone 1. Developer B is Codex on clone 2. Both are the maintainer.

Record for every step: commit ids, `hive --version`, agent name and version, exit codes, test counts. Save evidence to `migration/evidence/golden/`, scrubbed: no tokens, no absolute home paths, no argv, no raw stderr. Live-run credentials stay on the maintainer's machine and never go into CI.

Authorization: Tristan (maintainer), 2026-12-19, live agents on the local machine, credentials never in CI.

Run the live agents only on the maintainer's machine. Public CI runs no agent.

### Step 1: Maintainer creates the sample application and shared context origin
- Do: create the sample app and a context origin with the approved workflow. `context.remote` must be an SSH URL; a local bare origin is refused.
- Command: `hive init` (app), `hive setup --dry-run` (confirm the workflow bundle), then approve it.
- Record: app commit id, context origin commit id, workflow bundle hash.

### Step 2: Developer A clones only the application
- Do: clone the app alone, install Hive, join the context, attach Claude Code. No bespoke workflow or manual context clone.
- Command: `hive --version`, `hive setup`, `hive attach`.
- Record: `hive --version`, Claude Code version, exit codes, doctor result.

### Step 3: A runs a project-defined command with hooks and the bounded loop
- Do: invoke a project command from Claude Code or the CLI. Hooks enforce restrictions. Hive runs the planner, executor and verifier loop, records an expected failing test, retries after a real gate failure, verifies, and records the decision.
- Command: `hive run ticket-status <ticket> ready` (required, or start fails with `illegal status change`), `hive run start <ticket>`, then the project command.
- Record: run id, expected-failure test result, retry count, gate exit codes, decision id, captured process and command evidence.

### Step 4: A stops mid-run in a second ticket; a fresh agent resumes from files
- Do: stop Claude Code mid-run on a second ticket. Start a fresh agent with no chat history.
- Command: `hive run status <ticket>` (fresh agent reads files and run state only).
- Record: next action the fresh agent reconstructed, run state, exit codes.

### Step 5: Developer B attaches a different agent on a separate clone
- Do: clone 2 attaches Codex. Give clone 2 its own git `user.name` and `user.email`; a claim by the same identity does not take over. B sees A's decision and the ticket status, takes over A's run (the authorized handoff), and resumes under the same policy.
- Command: `hive attach`, `hive run status <ticket>`, `hive run claim <run>` (takeover; confirm the prompt, or pass `--yes`).
- Record: Codex version, decision id seen by B, run id, previous owner and epoch from the claim output, exit codes.

### Step 6: Claim race, stale writes, invalid gates, unapproved actions, offline write
- Do: run the simultaneous claim with separate state dirs. Then try a stale write, an invalid gate, an unapproved action and an offline write. Each must fail clearly. Check Git author and history.
- Command: `sh migration/claim-race.sh <ticket> <app-a> <state-a> <app-b> <state-b>`. Expected output: `claim A: won` (or B) and `claim B: rejected: an active run exists`, exit 0.
- Record: claim-race output and exit code, each negative case's exit code and one-line error, `git log` author lines.

### Step 7: MCPFS-enabled client (experimental, only if supported)
- Do: an MCPFS client performs the same read and an authorized tool operation through the mount. The mount must create no new authoritative state.
- Command: `hive mount` (experimental), then the client's read and tool call.
- Record: client name and version, read and tool results, `git status` of the context repo before and after (must match).

### Step 8: CI verifies the application commit and context schema; stop before push
- Do: CI checks the exact application commit and context schema. Completion stops before any external push or PR unless approved.
- Command: `hive migrate --status`, plus the CI run for the commit.
- Record: app commit id, `context_version`, CI run link, the list of skipped push or PR operations.

## Fresh-agent walk test

Run on two supported agents. A simulated adapter test does not count as live verification. For each agent, the walk must show: orient, identify the policy, select the correct stage, perform one allowed action, and report state from persisted context alone. If real agent credentials are unavailable, mark live acceptance unverified and do not claim release readiness.
