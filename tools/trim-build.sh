#!/bin/sh
# Cargo keeps every variant of the programs that it has ever built. When the build
# directory has grown too large, forgets those of this workspace. The dependencies stay,
# they take the longest to build.
#   CARGO_TARGET_DIR=<dir> sh tools/trim-build.sh
set -eu
limit=${TRIM_GIB:-10}
dir=${CARGO_TARGET_DIR:-target}/debug
[ -d "$dir" ] || exit 0
size=$(du -s --block-size=1G "$dir" | cut -f1)
[ "$size" -gt "$limit" ] || exit 0
cargo clean --quiet --offline --locked --profile dev -p ala -p edge -p lab -p valley
echo "trim: $dir had $size GiB, $(du -s --block-size=1G "$dir" | cut -f1) GiB are left"
