#!/bin/sh
# Builds the archives of both nodes in a new directory and tries that of the hut: the same
# bytes twice, the program for the Raspberry Pi under qemu, installation, rollback and
# change of the CA.
#   sh tools/release-check.sh <new directory>
set -eu
[ "$#" = 1 ] || { sed -n '5s/^# *//p' "$0" >&2; exit 2; }
out=$1
arm=aarch64-unknown-linux-gnu
mkdir "$out"
# Everything is compiled once more, in another place.
CARGO_TARGET_DIR="$out/target" sh tools/package.sh edge "$arm" check "$out/again" \
    > "$out/again.log" 2>&1 &
again=$!
sh tools/package.sh edge "$arm" check "$out/arm"
wait "$again" || { tail -20 "$out/again.log" >&2; exit 1; }
cmp "$out"/arm/*.tar.gz "$out"/again/*.tar.gz
tar -tzvf "$(ls "$out"/arm/*.tar.gz)"
program=$(ls "$out"/arm/*/bin/weather-forecast-edge)
# No interpreter means that no library of the system is needed.
if readelf -l "$program" | grep INTERP; then
    echo "the program of the hut needs libraries of the system" >&2
    exit 1
fi
qemu-aarch64 "$program" --version
qemu-aarch64 "$program" check-config "$out"/arm/*/config/weather-forecast-project.yaml "$out"/arm/*/config/weather-forecast-edge.yaml
sh tools/package.sh valley x86_64-unknown-linux-gnu check "$out/valley"
"$out"/valley/*/bin/weather-forecast-valley --version | grep "sources check)"
"$out"/valley/*/bin/weather-forecast-valley check-config \
    "$out"/valley/*/config/weather-forecast-project.yaml "$out"/valley/*/config/weather-forecast-valley.yaml
mkdir "$out/two"
for sources in first second; do
    sh tools/package.sh edge x86_64-unknown-linux-gnu "$sources" "$out/$sources"
    cp "$out/$sources"/*.tar.gz "$out/two/"
done
# The services end together with a check that fails. The shell takes in those that have ended.
unshare -rnmpf --kill-child sh -c 'python3 -B tools/release_check.py "$@"; exit $?' check \
    "$out/two" doc/ala-archa-rust-spec-v1.0/lab/make-test-pki.sh
