# Hive

Shared project context (tickets, specs, decisions, sessions) and one workflow for coding agents, kept in a git repo your team owns.

Linux x64 only.

## Install

```sh
npm install -g hive-shared-context
```

## Use

- `hive init --project-key APP --context-remote <git-url>`: create the project manifest and seed the context repo (maintainer, once).
- `hive setup`: clone the context and approve its bundle (each developer).
- `hive attach`: wire your coding agent to Hive.

Documentation: https://github.com/torisutanjon/hive
