#!/bin/sh
# T18 of the addendum on temperature: the state of both nodes goes to a later program and
# back to the previous one, with kills in the middle of a migration and of a write. J23: the
# nodes do the same one without the other.
#   sh tools/rollback-check.sh [<commit of the old program>] [<test>]
# The change of the area: the programs before it, `earlier`, know another grid. They have
# releases and numbers of their own, and everything else goes on.
# Four pairs of programs share one state:
#   old   of that commit, by default one before the databases accepted a later version.
#         Only its grid is changed to the present one, so that the databases are what
#         differs. Its own settings tell which keys and limits it knows
#   earlier  of the last commit with the earlier area, unpatched and with its settings
#   new   of this tree
#   next  of this tree with one more step of the schema of every database
# OLD_PROGRAMS names a directory with old programs that are built already.
set -eu
commit=${1:-ee1a502}
earlier=695a01c
here=$PWD/target/checks/rollback
target=${CARGO_TARGET_DIR:-$PWD/target}
mkdir -p "$here/src-old" "$here/src-next" "$here/src-earlier"

# Takes the directory of the sources and that of the build. The programs of another commit may
# be left there by another name, and `take` would find them.
build() {
    for node in valley edge; do rm -f "$2/debug/$node" "$2/debug/weather-forecast-$node"; done
    (cd "$1" && CARGO_TARGET_DIR=$2 cargo build --quiet --offline --locked -p valley -p edge)
}
# Programs and settings of the earlier commits had short names.
take() {
    mkdir -p "$here/$2"
    for node in valley edge; do
        from=$1/debug/weather-forecast-$node
        [ -e "$from" ] || from=$1/debug/$node
        cp "$from" "$here/$2/weather-forecast-$node"
    done
}
# Settings of a commit, all by the present names.
settings() {
    mkdir -p "$here/$2/config"
    for file in $(git ls-tree --name-only "$1" config/ | grep '\.yaml$'); do
        name=${file##*/}
        git show "$1:$file" > "$here/$2/config/weather-forecast-${name#weather-forecast-}"
    done
}

if [ -n "${OLD_PROGRAMS:-}" ]; then
    mkdir -p "$here/old"
    for node in valley edge; do cp "$OLD_PROGRAMS/$node" "$here/old/weather-forecast-$node"; done
else
    GIT_INDEX_FILE=$here/old.index git --work-tree="$here/src-old" read-tree --reset -u "$commit"
    grid=$here/src-old/crates/ala/src/geo/grid.rs object=$here/src-old/crates/ala/src/wire/object.rs
    sed -i 's/^pub const SIDE: u32 = 167;$/pub const SIDE: u32 = 235;/' "$grid"
    sed -i 's/^pub const OBJECT_MAX_BYTES: u32 = 1_100_000;$/pub const OBJECT_MAX_BYTES: u32 = 2_100_000;/' "$object"
    grep -q 'SIDE: u32 = 235;' "$grid"
    grep -q 'OBJECT_MAX_BYTES: u32 = 2_100_000;' "$object"
    build "$here/src-old" "$here/t-old"
    take "$here/t-old" old
fi
settings "$commit" old
# Since this file the programs go on with a database of the next version.
if git cat-file -e "$commit:crates/ala/src/store/schema.rs" 2>/dev/null; then
    echo goes-on
else
    echo refuses
fi > "$here/old/later-version"

GIT_INDEX_FILE=$here/earlier.index git --work-tree="$here/src-earlier" read-tree --reset -u "$earlier"
build "$here/src-earlier" "$here/t-earlier"
take "$here/t-earlier" earlier
settings "$earlier" earlier

# Contents decide what is copied. Copied times would hide a change from cargo.
rsync -rlpc --delete --exclude=/target --exclude=/var --exclude=/.git --exclude=/.claude \
    --exclude=/crates/ala/src/store/schema.rs ./ "$here/src-next/"
schema=crates/ala/src/store/schema.rs
sed 's/steps\.iter()\.zip(1\.\.)/steps.iter().chain([\&NEXT]).zip(1..)/' "$schema" > "$here/schema.rs"
cat >> "$here/schema.rs" <<'EOF'

/// Fills some pages, so that the step can be interrupted in the middle.
const NEXT: &str = "
    CREATE TABLE of_the_next_version (x INTEGER PRIMARY KEY, words TEXT NOT NULL) STRICT;
    WITH RECURSIVE n (x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM n WHERE x < 40)
    INSERT INTO of_the_next_version SELECT x, hex(zeroblob(200)) FROM n;
";
EOF
grep -q 'chain(\[&NEXT\])' "$here/schema.rs"
cmp -s "$here/schema.rs" "$here/src-next/$schema" || cp "$here/schema.rs" "$here/src-next/$schema"
build "$here/src-next" "$here/t-next"
take "$here/t-next" next

build . "$target"
take "$target" new
ROLLBACK_PROGRAMS=$here exec cargo test --offline --locked -p lab --test stand -- \
    --ignored --nocapture "rollback::${2:-}"
