#!/bin/sh
# Smoke-test a Hive release: sh smoke.sh vX.Y.Z (HIVE_RELEASE_BASE may be a file:// URL)
# Env: HIVE_RELEASE_BASE (default https://github.com/torisutanjon/hive/releases/download), SMOKE_PORT (default 47100)
set -eu
exec </dev/null
die() { printf 'smoke: %s\n' "$1" >&2; exit 1; }

[ "$#" -eq 1 ] || die "usage: smoke.sh vX.Y.Z"
version=$1
case "$version" in v[0-9]*) ;; *) die "bad version" ;; esac
case "$version" in *[!0-9A-Za-z.-]*) die "bad version" ;; esac

if command -v node >/dev/null 2>&1; then die "node is on PATH"; fi

base=${HIVE_RELEASE_BASE:-https://github.com/torisutanjon/hive/releases/download}
port=${SMOKE_PORT:-47100}
token=smoke-test-token-not-a-secret-0000000000000000000000000000000000

T=$(mktemp -d)
server=
cleanup() {
    if [ -n "$server" ]; then
        kill "$server" 2>/dev/null || :
        wait "$server" 2>/dev/null || :
    fi
    rm -rf "$T"
}
trap cleanup EXIT
trap 'exit 1' INT TERM

mkdir "$T/rel"
for f in hive-x86_64-unknown-linux-musl SHA256SUMS install.sh; do
    curl -fsSL --proto '=https,file' -o "$T/rel/$f" "$base/$version/$f" 2>/dev/null || die "download failed: $f"
done
(cd "$T/rel" && sha256sum -c SHA256SUMS >/dev/null 2>&1) || die "checksum mismatch"
HIVE_BIN_DIR="$T/bin" HIVE_RELEASE_BASE="$base" sh "$T/rel/install.sh" --version "$version" >/dev/null 2>&1 || die "install failed"
[ "$("$T/bin/hive" --version 2>/dev/null)" = "hive ${version#v}" ] || die "wrong version"

{
    git init -q "$T/ctx" &&
        printf -- '---\nticket_key: "SMOKE"\n---\n' >"$T/ctx/project.md" &&
        git -C "$T/ctx" add project.md &&
        git -C "$T/ctx" -c user.name=Smoke -c user.email=smoke@example.com -c commit.gpgsign=false commit -q -m smoke &&
        git init -q "$T/app"
} >/dev/null 2>&1 || die "context setup failed"

(
    cd "$T/app"
    export HIVE_CONTEXT_DIR="$T/ctx" HIVE_STATE_DIR="$T/state" PORT="$port"
    export HIVE_TOKENS="{\"$token\":{\"name\":\"Smoke\",\"email\":\"smoke@example.com\"}}"
    exec "$T/bin/hive" serve >"$T/out" 2>"$T/err"
) &
server=$!

tries=0
until grep -q 'hive listening on' "$T/out" 2>/dev/null; do
    [ "$tries" -lt 10 ] || die "MCP server did not start"
    tries=$((tries + 1))
    sleep 1
done

body=$(curl -sS --max-time 10 --noproxy '*' "http://127.0.0.1:$port/mcp" \
    -H 'content-type: application/json' \
    -H 'accept: application/json, text/event-stream' \
    -H "authorization: Bearer $token" \
    -d '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"smoke","version":"0"}}}' 2>/dev/null) || :
case "$body" in *'"serverInfo"'*) ;; *) die "MCP initialize failed" ;; esac

echo "smoke: ok $version"
