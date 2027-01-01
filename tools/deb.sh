#!/bin/sh
# Turns an unpacked archive of the hut, made by tools/package.sh, into a package of Debian.
#   sh tools/deb.sh <unpacked archive> <directory for the package>
# The program is static, so the package fits any release of Debian with systemd 247 or later.
set -eu
umask 022
[ "$#" = 2 ] || { sed -n '2,4s/^# //p' "$0" >&2; exit 2; }
from=${1%/} out=$2 name=weather-forecast-edge
field() { sed -n "s/^$1 //p" "$from/BUILD"; }
[ "$(field role)" = edge ] || { echo 'only the node of the hut has a package' >&2; exit 2; }
version=$(field version)
case $(field machine) in
    aarch64) machine=arm64 ;;
    x86_64) machine=amd64 ;;
    *) echo 'unknown machine' >&2; exit 2 ;;
esac
(cd "$from" && sha256sum --check --strict --quiet SHA256SUMS)

mkdir -p "$out"
tree=$(mktemp -d "$out/.tree.XXXXXX")
trap 'rm -r "$tree"' EXIT
chmod 755 "$tree"
own=$tree/usr/share/$name
mkdir -p "$tree/DEBIAN" "$tree/usr/bin" "$tree/usr/lib/$name" "$tree/lib/systemd/system" \
    "$own/config" "$tree/usr/share/doc/$name"
install -m 755 "$from/bin/$name" "$tree/usr/bin/"
install -m 644 "$from/bin/clock-synced.sh" "$tree/usr/lib/$name/"
install -m 644 "$from"/config/*.yaml "$own/config/"
install -m 644 "$from/BUILD" "$from/README.md" "$tree/usr/share/doc/$name/"
# One version at a time lives here, so there is no link `current`.
for unit in "$from"/units/*.service; do
    sed -e "s,/opt/weather-forecast/current/bin/clock-synced.sh,/usr/lib/$name/clock-synced.sh," \
        -e 's,/opt/weather-forecast/current/bin/,/usr/bin/,g' \
        -e 's,/opt/weather-forecast/current/config/,/etc/weather-forecast/,g' "$unit" \
        > "$tree/lib/systemd/system/$(basename "$unit")"
done
if grep -rn /opt/ "$tree/lib/systemd/system"; then echo 'a path of the archive is left' >&2; exit 1; fi
cat > "$tree/DEBIAN/control" <<EOF
Package: $name
Version: $version
Architecture: $machine
Maintainer: Weather forecast project <root@localhost>
Installed-Size: $(du -sk "$tree/usr" | cut -f1)
Depends: passwd, systemd (>= 247)
Section: science
Priority: optional
Homepage: https://github.com/ala-archa/weather-forecast
Description: Hourly mountain weather forecast, node on the spot
 Receives releases of the forecast, keeps a journal of the local weather station and
 shows the map in the local network. Works without the internet.
EOF
for script in postinst prerm postrm; do install -m 755 "deploy/deb/$script" "$tree/DEBIAN/"; done
# Debian 11 cannot unpack zstd. Equal sources give equal bytes.
SOURCE_DATE_EPOCH=0 dpkg-deb --root-owner-group -Zxz --build "$tree" "$out/${name}_${version}_$machine.deb"
