#!/bin/sh
# Rehearse v2 install, migration and rollback on copies. Usage: sh migration/rehearse.sh [v1-context-dir ...]
# Env: HIVE_BIN (v2 binary to package as a file:// release) or HIVE_VERSION (published tag);
#      HIVE_V1_PKG (extracted hive-collab-context@0.1.0 package dir; default: npm pack it)
set -eu
exec </dev/null

step=setup
T=
W=
finish() {
    status=$?
    [ -z "$T" ] || rm -rf "$T"
    [ -z "$W" ] || rm -rf "$W"
    [ "$status" -eq 0 ] || printf 'rehearsal: FAIL %s\n' "$step"
}
trap finish EXIT
trap 'exit 1' INT TERM
die() { printf 'rehearsal: %s\n' "$1" >&2; exit 1; }
say() { printf '[%s] %s\n' "$name" "$1"; }

root=$(cd "$(dirname "$0")/.." && pwd)
W=$(mktemp -d)
unset GIT_DIR GIT_WORK_TREE HIVE_CONTEXT_DIR

step=sources
if [ $# -eq 0 ]; then
    mkdir "$W/v1"
    cp -R "$root/rust/tests/fixtures/migrate/v1/." "$W/v1/"
    # V1_EXTRAS of rust/tests/cli.rs
    mkdir -p "$W/v1/.obsidian" "$W/v1/sessions" "$W/v1/keys" "$W/v1/notes/nested"
    printf '{}\n' >"$W/v1/.obsidian/workspace.json"
    printf 'agent log line\n' >"$W/v1/sessions/agent.log"
    printf 'FAKE_TOKEN=not-a-real-secret\n' >"$W/v1/.env"
    printf 'not a real key\n' >"$W/v1/keys/deploy.pem"
    printf '# Idea\n' >"$W/v1/notes/nested/idea.md"
    set -- "$W/v1"
fi

step=release
if [ -n "${HIVE_BIN:-}" ]; then
    mkdir -p "$W/rel/v0.0.0-local"
    cp "$HIVE_BIN" "$W/rel/v0.0.0-local/hive-x86_64-unknown-linux-musl"
    cp "$root/rust/install.sh" "$W/rel/v0.0.0-local/"
    (cd "$W/rel/v0.0.0-local" && sha256sum hive-x86_64-unknown-linux-musl >SHA256SUMS)
    version=v0.0.0-local
    base="file://$W/rel"
else
    version=${HIVE_VERSION:?set HIVE_BIN or HIVE_VERSION}
    base=https://github.com/torisutanjon/hive/releases/download
fi

step=legacy-package
pkg=${HIVE_V1_PKG:-}
if [ -z "$pkg" ]; then
    (cd "$W" && npm pack hive-collab-context@0.1.0 >pack.out 2>pack.err && tar xzf hive-collab-context-0.1.0.tgz)
    pkg="$W/package"
fi
pkg=$(cd "$pkg" && pwd)

# The runbook M1 write, against repo $1, of file $2.
legacy_write() {
    node -e 'const [repo, dir, file] = process.argv.slice(1);
import(repo).then(m => m.createRepo(dir).write(file, "x\n", "m", { name: "M", email: "m@x" })).then(r => console.log("WROTE", r.commit), e => console.log("REFUSED", e.message))' \
        "$pkg/dist/repo.js" "$1" "$2"
}
as_bob() { git -C "$T/ctx" -c user.name=Bob -c user.email=bob@example.com -c commit.gpgsign=false "$@"; }
hive() { (cd "$T/app" && HIVE_CONTEXT_DIR="$T/ctx" HIVE_STATE_DIR="$T/state" "$T/bin/hive" "$@"); }
snap() {
    {
        git -C "$T/origin.git" for-each-ref
        git -C "$T/ctx" rev-parse HEAD
        git -C "$T/ctx" status --porcelain -uall
        git -C "$T/ctx" ls-files -s
    } >"$T/snap.out"
    sha256sum <"$T/snap.out"
}
merge_review() {
    git -C "$T/ctx" fetch -q origin "$1"
    as_bob merge -q --no-ff -m "Merge $1" FETCH_HEAD
    git -C "$T/ctx" push -q origin main
    git -C "$T/ctx" pull -q origin main
}

for src in "$@"; do
    step=copy
    src=$(cd "$src" && pwd)
    name=$(basename "$src")
    T=$(mktemp -d)
    export HOME="$T" XDG_CONFIG_HOME="$T" GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1
    mkdir "$T/copy"
    cp -R "$src/." "$T/copy/"
    rm -rf "$T/copy/.git"

    step=repos
    git init -q --bare -b main "$T/origin.git"
    git clone -q "$T/origin.git" "$T/ctx" >"$T/clone.out" 2>"$T/clone.err"
    git -C "$T/ctx" symbolic-ref HEAD refs/heads/main
    cp -R "$T/copy/." "$T/ctx/"
    git -C "$T/ctx" add -A
    as_bob commit -qm seed
    git -C "$T/ctx" push -q origin main
    git init -q "$T/app"
    git -C "$T/app" config user.name Ann
    git -C "$T/app" config user.email ann@example.com
    mkdir "$T/app/.hive"
    # MANIFEST of rust/tests/cli.rs
    printf 'schema_version: 2\nproject_id: 8caa9d62-963a-4d9b-8f13-16b7f10c7b80\nproject_key: APP\ncontext:\n  remote: git@github.com:example/app-context.git\n  branch: main\nruntime:\n  minimum_version: 2.0.0\nworkflow:\n  profile: standard\n  policy_ref: policy/PROJECT.md\n' >"$T/app/.hive/project.yaml"

    step=install
    before=$(snap)
    HIVE_BIN_DIR="$T/bin" HIVE_RELEASE_BASE="$base" sh "$root/rust/install.sh" --version "$version" >"$T/install.out" 2>"$T/install.err"
    hive --version >"$T/version.out" 2>"$T/version.err"
    hive migrate --status >"$T/status.out" 2>"$T/status.err"
    after=$(snap)
    [ "$before" = "$after" ] || die "install changed data"
    say "install: data unchanged"
    sum=$(sha256sum <"$T/bin/hive" | cut -d' ' -f1)
    say "install: $(cat "$T/version.out") sha256 $sum"
    commit=$(git -C "$root" rev-parse HEAD)
    say "source commit $commit"

    step=migrate
    source=$(git -C "$T/ctx" rev-parse HEAD)
    src12=$(printf %s "$source" | cut -c1-12)
    hive migrate --dry-run >"$T/dry.out" 2>"$T/dry.err"
    id=$(grep -o '"plan_id": *"[0-9a-f]*"' "$T/dry.out" | cut -d'"' -f4)
    [ -n "$id" ] || die "no plan id"
    say "plan $id"
    hive migrate --apply --approve "$id" >"$T/apply.out" 2>"$T/apply.err"
    merge_review "hive/migrate-$src12" >"$T/merge.out" 2>"$T/merge.err"
    hive migrate --status >"$T/migrated.out" 2>"$T/migrated.err"
    grep -Eq '"context_version": *2([^0-9]|$)' "$T/migrated.out" || die "context_version is not 2"
    say "migrate: context_version 2"

    step=old-client
    git clone -q "$T/origin.git" "$T/old"
    git -C "$T/old" remote remove origin
    old=$(legacy_write "$T/old" x.md 2>"$T/old.err" | cut -d' ' -f1)
    case "$old" in WROTE | REFUSED) ;; *) die "old client gave no result" ;; esac
    say "old client: $old (accepted risk R-17)"

    step=rollback
    hive migrate --rollback --approve "$id" >"$T/rollback.out" 2>"$T/rollback.err"
    merge_review "hive/rollback-$src12" >"$T/unmerge.out" 2>"$T/unmerge.err"
    restored=$(git -C "$T/origin.git" rev-parse 'main^{tree}')
    original=$(git -C "$T/origin.git" rev-parse "$source^{tree}")
    [ "$restored" = "$original" ] || die "tree differs"
    say "rollback: tree restored"

    step=legacy-client
    legacy=$(legacy_write "$T/ctx" rehearsal.md 2>"$T/legacy.err" | cut -d' ' -f1)
    [ "$legacy" = WROTE ] || die "legacy client did not write"
    git -C "$T/origin.git" show main:rehearsal.md >"$T/show.out" 2>"$T/show.err"
    say "legacy client: WROTE and pushed"

    say "rehearsal: ok"
    rm -rf "$T"
    T=
done
