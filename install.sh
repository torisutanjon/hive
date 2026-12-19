#!/bin/sh
# Hive installer. Read it, then run: sh install.sh --version vX.Y.Z | sh install.sh --rollback
# Env: HIVE_BIN_DIR (default ~/.local/bin), HIVE_RELEASE_BASE (default https://github.com/torisutanjon/hive/releases/download)
set -eu
exec </dev/null # never reads stdin (INSTALL-PIPED-001)
ASSET=hive-x86_64-unknown-linux-musl
die() { printf 'hive install: %s\n' "$1" >&2; exit 1; }
usage="usage: install.sh --version vX.Y.Z | --rollback"

version=
rollback=
case "$#:${1-}" in
    2:--version) version=$2 ;;
    1:--rollback) rollback=1 ;;
    *) die "$usage" ;;
esac

dir=${HIVE_BIN_DIR:-${HOME:?HOME is required}/.local/bin}

if [ -n "$rollback" ]; then
    [ -f "$dir/hive.prev" ] || die "no hive.prev to roll back to"
    mv -f "$dir/hive.prev" "$dir/hive"
    echo "rolled back $dir/hive"
    exit 0
fi

[ "$(uname -s)" = Linux ] && [ "$(uname -m)" = x86_64 ] || die "only Linux x86_64 is published"
case "$version" in v[0-9]*) ;; *) die "bad version" ;; esac
case "$version" in *[!0-9A-Za-z.-]*) die "bad version" ;; esac
command -v curl >/dev/null || die "curl is required"
command -v sha256sum >/dev/null || die "sha256sum is required"

mkdir -p "$dir"
tmp=$(mktemp -d "$dir/.hive-install.XXXXXX")
trap 'rm -rf "$tmp"' EXIT INT TERM

base=${HIVE_RELEASE_BASE:-https://github.com/torisutanjon/hive/releases/download}
curl -fsSL --proto '=https,file' -o "$tmp/$ASSET" "$base/$version/$ASSET"
curl -fsSL --proto '=https,file' -o "$tmp/SHA256SUMS" "$base/$version/SHA256SUMS"

want=$(awk -v a="$ASSET" '$2==a || $2=="*"a {print $1}' "$tmp/SHA256SUMS")
[ ${#want} -eq 64 ] || die "no checksum for $ASSET"
got=$(sha256sum "$tmp/$ASSET" | cut -d' ' -f1)
[ "$got" = "$want" ] || die "checksum mismatch; nothing changed"

chmod 755 "$tmp/$ASSET"
"$tmp/$ASSET" --version >/dev/null || die "the downloaded binary does not run"

if [ -f "$dir/hive" ]; then
    cp -p "$dir/hive" "$tmp/hive.prev"
    mv -f "$tmp/hive.prev" "$dir/hive.prev"
fi
mv -f "$tmp/$ASSET" "$dir/hive"
echo "installed hive $version to $dir/hive"
case ":$PATH:" in *":$dir:"*) ;; *) echo "add $dir to PATH" ;; esac
