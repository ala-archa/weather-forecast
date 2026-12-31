#!/bin/sh
# Checks that a measurement goes before the short tasks that came after it, on locks of its own.
#   sh tools/turn-check.sh
set -eu
turn=$(cd "$(dirname "$0")" && pwd)/turn.sh
place=$(mktemp -d)
trap 'rm -r "$place"' EXIT
cd "$place"
git init -q
mkdir target
sh "$turn" short sh -c 'sleep 3; echo first >> log' &
sleep 1
sh "$turn" alone sh -c 'echo alone >> log' &
sleep 1
sh "$turn" short sh -c 'echo second >> log' &
wait
[ "$(tr '\n' ' ' < log)" = 'first alone second ' ] || { cat log >&2; exit 1; }
echo "a measurement waits only for what has begun before it"
