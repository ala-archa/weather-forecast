#!/bin/sh
# Builds the archive of one node, the same bytes for the same sources and compiler.
#   sh tools/package.sh edge|valley <target triple> <version of the sources> <new directory>
# The third argument ends up in the file BUILD and in the program of the valley, usually it is
# the output of `git describe --always`.
# Neither secrets nor data of the weather get into the archive, see the list of files below.
set -eu
umask 022
[ "$#" = 4 ] || { sed -n '2,6s/^# //p' "$0" >&2; exit 2; }
role=$1 target=$2 sources=$3 out=$4
case $role in edge) units='clock edge map';; valley) units='clock valley';; *) echo "unknown node $role" >&2; exit 2;; esac
# GDAL belongs to the machine of the valley, it is not carried to another processor.
[ "$role" = edge ] || [ "$target" = "$(rustc -vV | sed -n 's/^host: //p')" ] || {
    echo 'the valley server is built only for the machine it is built on' >&2; exit 2; }

export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-target}/package"
# Paths of the machine would make every build another one.
export RUSTFLAGS="--remap-path-prefix=$PWD=/src --remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}=/cargo"
export CFLAGS="-ffile-prefix-map=$PWD=/src -ffile-prefix-map=${CARGO_HOME:-$HOME/.cargo}=/cargo"
# The system of the hut has an older C library than this image, so the program brings its own.
# Names of hosts are the only thing it could not look up then, the node has only addresses.
[ "$role" = valley ] || RUSTFLAGS="$RUSTFLAGS -C target-feature=+crt-static"
if [ "$target" = aarch64-unknown-linux-gnu ]; then
    export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc
    export CC_aarch64_unknown_linux_gnu=aarch64-linux-gnu-gcc
fi
# The server tells it in its log: it runs from a container, where no path names the build.
export ALA_SOURCES="$sources"
cargo build --release --offline --locked --target "$target" -p "$role"

mkdir "$out"
version=$(sed -n '/^\[workspace.package\]/,/^\[/s/^version = "\(.*\)"/\1/p' Cargo.toml)
name="weather-forecast-$role-$version-$sources-${target%%-*}"
tree="$out/$name"
mkdir -p "$tree/bin" "$tree/config" "$tree/units"
cp "$CARGO_TARGET_DIR/$target/release/weather-forecast-$role" "$tree/bin/"
cp deploy/clock-synced.sh "$tree/bin/"
chmod 755 "$tree/bin/weather-forecast-$role"
for unit in $units; do cp "deploy/weather-forecast-$unit.service" "$tree/units/"; done
cp config/weather-forecast-project.yaml "$tree/config/"
# There systemd puts the secrets of a service.
sed -e "s,/run/credentials/weather-forecast/,/run/credentials/weather-forecast-$role.service/," \
    -e 's,^clock_synced_file: null$,clock_synced_file: /run/weather-forecast-clock/synced,' "config/weather-forecast-$role.yaml" \
    > "$tree/config/weather-forecast-$role.yaml"
cp deploy/install.sh deploy/README.md "$tree/"
cat > "$tree/BUILD" <<EOF
role $role
version $version
sources $sources
target $target
machine ${target%%-*}
compiler $(rustc --version)
lock $(sha256sum Cargo.lock | cut -d' ' -f1)
EOF
(cd "$tree" && find . -type f ! -name SHA256SUMS | LC_ALL=C sort | xargs sha256sum > SHA256SUMS)
tar --sort=name --mtime=@0 --owner=0 --group=0 --numeric-owner -C "$out" -cf - "$name" \
    | gzip -n9 > "$out/$name.tar.gz"
(cd "$out" && sha256sum "$name.tar.gz" | tee "$name.tar.gz.sha256")
