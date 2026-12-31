#!/bin/sh
# All checks at the same time, meant for the build host:
#   rb sh tools/check-all.sh
#   rb sh tools/check-all.sh "$(cat breakages.txt)"    see tools/breakages.py
# The logs stay in target/checks. Prints one line for every check.
set -u
root=$PWD
out=$root/target/checks
mkdir -p "$out/clean"

# Contents decide what is copied. Copied times would hide a change from cargo.
rsync -rlpc --delete --exclude=/target --exclude=/var --exclude=/.git --exclude=/.claude ./ "$out/clean/"

run() {
    name=$1
    shift
    start=$(date +%s)
    "$@" >"$out/$name.log" 2>&1
    code=$?
    echo "$name $code, $(($(date +%s) - start)) s"
    if [ "$code" != 0 ]; then
        echo "$code" >>"$out/failed"
        grep -E 'FAILED|panicked|^error|\*\*\*' -A6 "$out/$name.log" | cut -c1-300 | head -40
    fi
}

rm -f "$out/failed"
run check make check &
run offline env CARGO_TARGET_DIR="$out/t-offline" make check-offline &
run clean env CARGO_TARGET_DIR="$out/t-clean" make -C "$out/clean" check &
run spec make spec-check &
run geo make geo-check &
run page env CARGO_TARGET_DIR="$out/t-page" make check-page CHROME="${CHROME:-chromium}" &
[ $# = 0 ] || run breakages python3 -B tools/breakages.py "$1" &
wait
grep -h '^test result' "$out/check.log" | awk '{sum += $4} END {print sum " tests"}'
[ $# = 0 ] || cat "$out/breakages.log"
[ ! -e "$out/failed" ]
