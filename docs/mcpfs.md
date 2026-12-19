# MCPFS mount (experimental)

`hive mount` presents a running `hive serve` as a filesystem through [openai/mcpfs](https://github.com/openai/mcpfs). It is experimental, Linux / WSL2 only, and can change or be removed.

## Pin

The only supported mcpfs revision is `48b359f59fb58b7d679594d42dadaa205fd2e62c`. The upstream commit is unsigned and upstream has no releases, so the hash is all that identifies it. `hive mount` refuses a checkout at any other revision or with uncommitted or untracked files.

## Prerequisites

- A C compiler (`cc`), `pkg-config` and the OpenSSL headers, to build mcpfs
- `cargo`; mcpfs picks its own toolchain, and Hive drops an inherited `RUSTUP_TOOLCHAIN`
- FUSE 3: `fusermount3` on `PATH` and a usable `/dev/fuse`

## Install

```sh
git clone https://github.com/openai/mcpfs ~/src/mcpfs
cd ~/src/mcpfs
git checkout 48b359f59fb58b7d679594d42dadaa205fd2e62c
cargo fetch --locked
```

`hive mount` builds mcpfs offline in that checkout, so the first mount can take minutes.

## Use

Set up the project as for any `hive serve` (including `hive setup`). From the app repo, start the server:

```sh
HIVE_CONTEXT_DIR=/path/to/context HIVE_TOKENS='{"<token>":{"name":"Ann","email":"ann@example.com"}}' PORT=7777 hive serve
```

In a second terminal, mount an existing empty directory that you own (not a symlink). `XDG_RUNTIME_DIR` must be set.

```sh
HIVE_TOKEN='<token>' hive mount --experimental --mcpfs-src ~/src/mcpfs --port 7777 /path/to/mnt
```

`--port` defaults to `PORT`. The command stays in the foreground until the filesystem is unmounted:

```sh
hive unmount /path/to/mnt
```

`hive unmount` removes only a mount that you made with `hive mount`.

## Privacy and safety

- The mount is owner only (never `allow_other`). Any process running under your uid can read it and run its tools.
- The token is sent to whatever listens on the loopback port. If your `hive serve` is down, any local user who binds that port receives your token. Mount only while your own `hive serve` is running on it.
- Read-only applies to the files. The tool executables still write, through the same authenticated domain operations as the server.
- `hive_new_ticket` and `hive_revert` are not retry-safe. After a timeout, read the state before retrying. Writes and deletes are guarded by create/base versions.
- A mountpoint on a `/mnt` drvfs path is untested.

## Manual check: second user (AC3, AC6)

The automated test does not cover another account. With the mount up, as a different unprivileged user:

1. `ls /path/to/mnt` and `cat /path/to/mnt/AGENTS.md` must both fail with "Permission denied".
2. `hive unmount /path/to/mnt` must fail.
3. As the mounting user, confirm the mount still reads, then run `hive unmount /path/to/mnt`.

## Phase report 2026-12-19

- `uname -r`: `6.18.58.1-microsoft-standard-WSL2`
- mcpfs pin: `48b359f59fb58b7d679594d42dadaa205fd2e62c`
- mountinfo: `188 143 0:89 / <scratch>/mount2/mnt ro,nosuid,nodev,relatime - fuse mcpfs ro,user_id=1000,group_id=1000,default_permissions`
- `tools/hive_read --path AGENTS.md` returned content and version
- `touch` on the mount failed with "Read-only file system"
- Tool parity: `rust/tests/mount_live.rs` passed once. It asserts only:
  - a wrong token fails the mount, is not echoed and leaves nothing mounted
  - `touch`, `mv` and `rm` fail with "Read-only file system" and leave the context repo unchanged
  - `hive_read` of `project.md` prints the same text as a direct HTTP call
  - `hive_write` through the mount and over HTTP give the same version, commit message and author
  - a `hive_write` to `runs/x.json` is denied on both, with the native error text in the mount's output
  - `hive unmount` removes the mount and its record, and `hive mount` exits successfully
