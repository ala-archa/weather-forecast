#!/bin/sh
# Takes a turn on the build server, common for all worktrees of this machine.
#   sh tools/turn.sh shared <command…>   a full run or breakages, two at a time
#   sh tools/turn.sh alone <command…>    a measurement of speed, nothing else runs beside it
# Short commands such as clippy or one test need no turn.
set -eu
[ "$#" -ge 2 ] || { sed -n '3,5s/^# *//p' "$0" >&2; exit 2; }
kind=$1; shift
locks=$(dirname "$(git rev-parse --path-format=absolute --git-common-dir)")/target
exec 8>>"$locks/full-run.lock" 9>>"$locks/full-run-2.lock"
case $kind in
    # Always in this order, so that two of them never wait for each other.
    alone) flock 8; flock 9 ;;
    shared) until flock -n 9 || flock -n 8; do sleep 2; done ;;
    *) echo "unknown kind of a turn: $kind" >&2; exit 2 ;;
esac
exec "$@"
