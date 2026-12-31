#!/bin/sh
# All checks at the same time, meant for the build host:
#   rb sh tools/check-all.sh
#   rb sh tools/check-all.sh "$(cat breakages.txt)"    see tools/breakages.py
# The logs stay in target/checks. Prints one line for every check.
set -u
root=$PWD
out=$root/target/checks
mkdir -p "$out/clean"

# The tests write and sync thousands of small files, a busy disk makes them run out of time.
# They never cut the power, so memory is as good. The pictures of the page stay on the disk.
if [ -z "${CHECK_IN_MEMORY:-}" ] && unshare -rm true 2>/dev/null; then
    mkdir -p "$root/target/tmp"
    for copy in offline clean broken-0 broken-1 broken-2 broken-3 broken-4 broken-5; do
        mkdir -p "$out/t-$copy/tmp"
    done
    CHECK_IN_MEMORY="$(id -u) $(id -g)" exec unshare -rm sh -euc '
        for place in /tmp target/tmp target/checks/t-*/tmp; do
            [ "$place" = target/checks/t-page/tmp ] ||
                mount -t tmpfs -o size=8g,mode=1777 tmpfs "$place"
        done
        exec unshare --user --map-user="${CHECK_IN_MEMORY% *}" \
            --map-group="${CHECK_IN_MEMORY#* }" sh "$0" "$@"' "$0" "$@"
fi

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
# Without the data for a debugger the other copies write much less to the disk.
run offline env CARGO_PROFILE_DEV_DEBUG=0 CARGO_TARGET_DIR="$out/t-offline" make check-offline &
run clean env CARGO_PROFILE_DEV_DEBUG=0 CARGO_TARGET_DIR="$out/t-clean" make -C "$out/clean" check &
run spec make spec-check &
run geo make geo-check &
run page env CARGO_TARGET_DIR="$out/t-page" make check-page CHROME="${CHROME:-chromium}" &
[ $# = 0 ] || run breakages python3 -B tools/breakages.py "$1" &
wait
grep -h '^test result' "$out/check.log" | awk '{sum += $4} END {print sum " tests"}'
[ $# = 0 ] || cat "$out/breakages.log"
[ ! -e "$out/failed" ]
