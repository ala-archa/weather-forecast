#!/bin/sh
# T18 of the addendum on temperature: the state of both nodes goes to a later program and
# back to the previous one, with kills in the middle of a migration and of a write. J23: the
# nodes do the same one without the other.
#   sh tools/rollback-check.sh [<commit of the old program>] [<test>]
# Four pairs of programs share one state:
#   old   of that commit, before the databases accepted a later version
#   new   of this tree
#   next  of this tree with one more step of the schema of every database
#   tab   of this tree, the page has the tab of departures
# OLD_PROGRAMS names a directory with old programs that are built already.
set -eu
commit=${1:-ee1a502}
here=$PWD/target/checks/rollback
target=${CARGO_TARGET_DIR:-$PWD/target}
mkdir -p "$here/src-old" "$here/src-next"

# Takes the directory of the sources and that of the build.
build() {
    (cd "$1" && CARGO_TARGET_DIR=$2 cargo build --quiet --offline --locked -p valley -p edge)
}
take() {
    mkdir -p "$here/$2"
    cp "$1/debug/valley" "$1/debug/edge" "$here/$2/"
}

if [ -n "${OLD_PROGRAMS:-}" ]; then
    mkdir -p "$here/old"
    cp "$OLD_PROGRAMS/valley" "$OLD_PROGRAMS/edge" "$here/old/"
else
    GIT_INDEX_FILE=$here/old.index git --work-tree="$here/src-old" read-tree --reset -u "$commit"
    build "$here/src-old" "$here/t-old"
    take "$here/t-old" old
fi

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

# The tab of departures is a feature of the hut, the server is the same.
cargo build --quiet --offline --locked -p valley -p edge --features edge/departures
take "$target" tab
build . "$target"
take "$target" new
ROLLBACK_PROGRAMS=$here exec cargo test --offline --locked -p lab --test stand -- \
    --ignored --nocapture "rollback::${2:-}"
