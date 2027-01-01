#!/bin/sh
# Tries the package in a clean Debian, as root of a container without systemd.
#   sh tools/deb-check.sh <package.deb>
set -eu
[ "$#" = 1 ] || { sed -n '3s/^# *//p' "$0" >&2; exit 2; }
deb=$1 config=/etc/weather-forecast name=weather-forecast-edge
fail() { echo "deb-check: $*" >&2; exit 1; }
# An image of Debian has no systemd, hence --force-depends below.
# The state and the settings belong to nobody else only there.
[ -f /.dockerenv ] && [ ! -e "$config" ] || fail 'only for a new container'

install() { dpkg --force-depends -i "$deb"; }
install
version=$(dpkg-query -W -f '${Version}' "$name")
"$name" --version | grep -F "$name $version " || fail 'another version'
[ "$(stat -c '%U %a' /var/lib/weather-forecast)" = 'weather-forecast 700' ] || fail 'the state'
[ "$(stat -c '%U %a' $config/secrets)" = 'root 700' ] || fail 'the secrets'
for unit in /lib/systemd/system/weather-forecast-*.service; do
    for file in $(sed -n 's/^ExecStart=//p' "$unit"); do
        # The mark of the clock appears only when the service runs.
        case $file in /run/*) ;; /*) [ -e "$file" ] || fail "$unit names $file" ;; esac
    done
    id "$(sed -n 's/^User=//p' "$unit")" > /dev/null
done

echo '# own line' >> "$config/$name.yaml"
install
grep -q '^# own line' "$config/$name.yaml" || fail 'the settings are replaced'

echo 'unknown_key: 1' >> "$config/$name.yaml"
if install; then fail 'wrong settings are accepted'; fi
sed -i '/^unknown_key/d' "$config/$name.yaml"
dpkg --force-depends --configure "$name"

touch /var/lib/weather-forecast/kept
dpkg --purge "$name"
[ -e /var/lib/weather-forecast/kept ] && [ -e "$config/$name.yaml" ] || fail 'data are removed'
[ ! -e /usr/bin/$name ] || fail 'the program is left'
echo 'the package is fine'
