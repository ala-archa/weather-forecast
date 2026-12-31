#!/bin/sh
# All checks at the same time, meant for the build host:
#   rb sh tools/check-all.sh
#   rb sh tools/check-all.sh "$(cat breakages.txt)"    see tools/breakages.py
# The logs and the report on A01-A16 and T01-T16 (acceptance.xml, acceptance.md) stay in target/checks.
# Prints one line for every check.
set -u

# The whole run is lost when it fails only at the end because of a line break.
cargo fmt --all --check || {
    echo "not formatted: run cargo fmt --all and begin again"
    exit 1
}

root=$PWD
out=$root/target/checks
mkdir -p "$out/clean"

# The tests write and sync thousands of small files, a busy disk makes them run out of time.
# They never cut the power, so memory is as good. The pictures of the page stay on the disk.
if [ -z "${CHECK_IN_MEMORY:-}" ] && unshare -rm true 2>/dev/null; then
    mkdir -p "$root/target/tmp"
    for copy in clean broken-0 broken-1 broken-2 broken-3 broken-4 broken-5; do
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

for dir in target "$out/t-clean" "$out/t-page"; do
    CARGO_TARGET_DIR=$dir sh tools/trim-build.sh
done
rm -f "$out/failed"
# It is `make check` without any network, running both would only build everything twice.
run offline make check-offline &
run clean env CARGO_TARGET_DIR="$out/t-clean" make -C "$out/clean" check &
run spec make spec-check &
run geo make geo-check &
run trial python3 -B tools/trial/test_report.py &
run page env CARGO_TARGET_DIR="$out/t-page" make check-page CHROME="${CHROME:-chromium}" &
[ $# = 0 ] || run breakages python3 -B tools/breakages.py "$1" &
wait
# It only reads what the checks above have written.
run acceptance python3 -B tools/acceptance.py "$out/offline.log" "$out/page.log"
grep -h '^test result' "$out/offline.log" | awk '{sum += $4} END {print sum " tests"}'
[ $# = 0 ] || cat "$out/breakages.log"
[ ! -e "$out/failed" ]
