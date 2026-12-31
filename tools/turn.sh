#!/bin/sh
# Takes a turn on the build server, common for all worktrees of this machine.
#   sh tools/turn.sh shared <command…>   a full run or breakages, two at a time
#   sh tools/turn.sh short <command…>    clippy or some tests, waits only for a measurement
#   sh tools/turn.sh alone <command…>    a measurement of speed, nothing else runs beside it
set -eu
[ "$#" -ge 2 ] || { sed -n '3,5s/^# *//p' "$0" >&2; exit 2; }
kind=$1; shift
locks=$(dirname "$(git rev-parse --path-format=absolute --git-common-dir)")/target
exec 6>>"$locks/next.lock" 7>>"$locks/measurement.lock" 8>>"$locks/full-run.lock" 9>>"$locks/full-run-2.lock"
# The lock 7 comes last. Whoever holds a slot finds it free, because a measurement takes it
# only with both slots, so nobody waits in a circle.
# The lock 6 is only passed through. Without it short tasks that follow one another would
# share the lock 7 for ever, and a measurement would keep both slots all that time.
case $kind in
    alone) flock 8; flock 9; flock 6; flock 7 ;;
    shared) until flock -n 9 || flock -n 8; do sleep 2; done; flock -s 7 ;;
    short) flock 6; flock -s 7 ;;
    *) echo "unknown kind of a turn: $kind" >&2; exit 2 ;;
esac
exec "$@" 6>&-
