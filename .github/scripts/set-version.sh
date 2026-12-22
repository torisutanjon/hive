#!/bin/sh
# Stamp the release version: sh set-version.sh X.Y.Z (run from the repo root)
set -eu
die() { printf 'set-version: %s\n' "$1" >&2; exit 1; }

[ "$#" -eq 1 ] || die "usage: set-version.sh X.Y.Z"
v=$1
case "$v" in *[!0-9.]* | .* | *. | *..* | *.*.*.*) die "bad version" ;; *.*.*) ;; *) die "bad version" ;; esac

sed -i "0,/^version = \".*\"\$/s//version = \"$v\"/" Cargo.toml
sed -i "/^name = \"hive\"\$/{n;s/^version = .*/version = \"$v\"/;}" Cargo.lock
sed -i "s/^  \"version\": \".*\"/  \"version\": \"$v\"/" npm/package.json

grep -qx "version = \"$v\"" Cargo.toml || die "Cargo.toml not stamped"
grep -A1 -x 'name = "hive"' Cargo.lock | grep -qx "version = \"$v\"" || die "Cargo.lock not stamped"
grep -q "^  \"version\": \"$v\"" npm/package.json || die "npm/package.json not stamped"
