#!/bin/sh
# Race two `hive run start` claims on one ticket, each in its own app dir and state dir.
# Usage: sh claim-race.sh <ticket> <app-a> <state-a> <app-b> <state-b>
set -eu
exec </dev/null
if [ "$#" -ne 5 ]; then
  printf 'usage: sh claim-race.sh <ticket> <app-a> <state-a> <app-b> <state-b>\n' >&2
  exit 1
fi
ticket=$1 a=$2 sa=$3 b=$4 sb=$5
T=$(mktemp -d)
pa=
pb=
cleanup() {
  for p in $pa $pb; do
    kill "$p" 2>/dev/null || :
    wait "$p" 2>/dev/null || :
  done
  rm -rf "$T"
}
trap cleanup EXIT
trap 'exit 1' INT TERM
(cd "$a" && HIVE_STATE_DIR="$sa" hive run start "$ticket") >"$T/a.out" 2>"$T/a.err" &
pa=$!
(cd "$b" && HIVE_STATE_DIR="$sb" hive run start "$ticket") >"$T/b.out" 2>"$T/b.err" &
pb=$!
ra=0
wait "$pa" || ra=$?
rb=0
wait "$pb" || rb=$?
if [ "$ra" -eq 0 ] && [ "$rb" -ne 0 ] && grep -q 'an active run exists' "$T/b.err"; then
  printf 'claim A: won\nclaim B: rejected: an active run exists\n'
  exit 0
fi
if [ "$rb" -eq 0 ] && [ "$ra" -ne 0 ] && grep -q 'an active run exists' "$T/a.err"; then
  printf 'claim B: won\nclaim A: rejected: an active run exists\n'
  exit 0
fi
printf 'claim race: not exactly one winner\n'
exit 1
