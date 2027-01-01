#!/bin/sh
# Two versions side by side: the one that works and the one before it.
#   install.sh add <unpacked archive>   checks it and puts it beside the others
#   install.sh use <name>               switches the services over to it
#   install.sh back                     returns to the previous one with its configuration
#   install.sh show
# Every version keeps its own configuration, an older program refuses keys it does not know.
# The state is copied before a switch, but it is not taken back: the queue of the
# observations and the numbers of the releases must never go back.
set -eu
umask 022
opt=/opt/weather-forecast
units_dir=${WEATHER_FORECAST_UNITS_DIR:-/etc/systemd/system}
# Space that has to stay free after the copy of the state, in KiB.
SPARE_KIB=${WEATHER_FORECAST_SPARE_KIB:-524288}

fail() { echo "install: $*" >&2; exit 1; }
target() { readlink "$opt/$1" 2>/dev/null | sed 's,^versions/,,'; }
# A link that a power loss has left half way is written over.
point() { ln -sfn "versions/$2" "$opt/.$1.new" && mv -T "$opt/.$1.new" "$opt/$1"; }
role() { sed -n 's/^role //p' "$1/BUILD"; }
units() { for unit in "$1"/units/*.service; do basename "$unit"; done; }

check() {
    "$1/bin/weather-forecast-$(role "$1")" check-config "$1/config/weather-forecast-project.yaml" "$1/config/weather-forecast-$(role "$1").yaml" \
        >/dev/null || fail "$1 does not accept its configuration"
}

add() {
    from=${1%/}
    name=$(basename "$from")
    (cd "$from" && sha256sum --check --strict --quiet SHA256SUMS) || fail "$name is damaged"
    machine=$(sed -n 's/^machine //p' "$from/BUILD")
    [ "$machine" = "$(uname -m)" ] || fail "$name is for $machine"
    [ ! -e "$opt/versions/$name" ] || fail "$name is there already"
    mkdir -p "$opt/versions"
    now=$(target current)
    [ -z "$now" ] || [ "$(role "$opt/versions/$now")" = "$(role "$from")" ] \
        || fail "$name is for another node"
    rm -rf "$opt/versions/.new"
    cp -R "$from" "$opt/versions/.new"
    # A node goes on with its own settings, new keys are added by hand before `use`.
    [ -z "$now" ] || cp "$opt/versions/$now"/config/*.yaml "$opt/versions/.new/config/"
    "$opt/versions/.new/bin/weather-forecast-$(role "$from")" --version || fail "$name does not start here"
    sync
    mv -T "$opt/versions/.new" "$opt/versions/$name"
    echo "$name is added, check its config and call: use $name"
}

# The value may have quotes and a comment behind it.
state_root() {
    sed -n 's/^root: *//p' "$1" \
        | sed -e 's/[[:space:]][[:space:]]*#.*$//' -e 's/[[:space:]]*$//' \
            -e 's/^"\(.*\)"$/\1/' -e "s/^'\(.*\)'\$/\1/"
}

# Databases with their journals, while nobody writes to them. The shell does not stop at an
# error in here because the answer is asked for, so every step has to tell of its own.
keep_state() {
    root=$(state_root "$1/config/weather-forecast-$(role "$1").yaml")
    # Without it the switch would go on with no copy at all.
    case $root in /*) [ -d "$root" ] ;; *) false ;; esac || {
        echo "install: the root '$root' in the settings of $(basename "$1") is not a directory" >&2
        return 1
    }
    copy="$opt/state-before-switch"
    rm -rf "$opt/.state"
    mkdir -m 700 "$opt/.state" || return 1
    if copy_state; then
        rm -rf "$copy" && mv -T "$opt/.state" "$copy"
    else
        rm -rf "$opt/.state"
        return 1
    fi
}

copy_state() {
    list="$opt/.state/files"
    (cd "$root" && find . -type f \( -name '*.db' -o -name '*.db-wal' \)) > "$list" || return 1
    need=$(cd "$root" && xargs -r -d '\n' du -kc < "$list" | sed -n '$s/[^0-9].*//p')
    free=$(df -kP "$opt" | sed -n '$p' | awk '{print $4}')
    [ $((free - ${need:-0})) -ge "$SPARE_KIB" ] || return 1
    (cd "$root" && xargs -r -d '\n' cp -p --parents -t "$opt/.state" < "$list") || return 1
    # The copy of the directory took the rights of the original.
    chmod 700 "$opt/.state" && sync
}

# Every file is replaced as a whole: neither a full disk nor a power loss leaves a part of it.
# The same file stays, so the version before needs no space to come back.
place_units() {
    for unit in $(units "$opt/current"); do
        cmp -s "$opt/current/units/$unit" "$units_dir/$unit" && continue
        cp "$opt/current/units/$unit" "$units_dir/.$unit.new" && sync \
            && mv -T "$units_dir/.$unit.new" "$units_dir/$unit" \
            || { rm -f "$units_dir/.$unit.new"; return 1; }
    done
    sync
}

start() {
    place_units || return 1
    systemctl daemon-reload
    for unit in $(units "$opt/current"); do
        # A service that was stopped between two attempts to start keeps their number.
        systemctl reset-failed "$unit" 2>/dev/null || true
        systemctl enable --quiet "$unit"
        systemctl restart "$unit"
    done
    # Restart=always would hide a program that stops at once.
    sleep "${WEATHER_FORECAST_SETTLE_S:-15}"
    for unit in $(units "$opt/current"); do
        systemctl is-active --quiet "$unit" && [ "$(systemctl show -P NRestarts "$unit")" = 0 ] || return 1
    done
}

# The version to return to while the current one has not shown yet that it works: a power loss
# in between starts it unchecked. Nothing if there is no such doubt.
sound() {
    one=$(target unchecked)
    [ "$one" = "$(target current)" ] || echo "$one"
}

switch() {
    new=$1 old=$(target current) good=$(sound)
    [ -d "$opt/versions/$new" ] || fail "there is no $new"
    [ "$new" != "$old" ] || [ -n "$good" ] || fail "$new is used already"
    check "$opt/versions/$new"
    good=${good:-$old}
    # Where to go if the new one does not work.
    other=$good
    [ "$new" != "$good" ] || other=$old
    # The connection to the hut may break at any time, that must not leave it stopped.
    trap '' HUP INT TERM
    if [ -n "$old" ]; then
        # Whatever fails until the new version is in its place, the old one is started again.
        trap 'start || echo "install: $old does not start, see the journal" >&2' EXIT
        for unit in $(units "$opt/versions/$old"); do systemctl stop "$unit"; done
        keep_state "$opt/versions/$old" \
            || fail 'the state could not be copied, nothing is changed. Is there enough space?'
        point unchecked "$good"
        # The mark has to be on the disk before the version that it is about.
        sync
    fi
    point current "$new"
    trap - EXIT
    sync
    if start; then
        # A return to the sound version leaves the one before it as it was, like a failure.
        if [ "$new" != "$good" ]; then
            [ -z "$good" ] || point previous "$good"
        fi
        rm -f "$opt/unchecked"
        sync
        echo "$new works"
        return
    fi
    [ -n "$old" ] || fail "$new does not work, see the journal"
    trap 'start || true' EXIT
    for unit in $(units "$opt/versions/$new"); do systemctl stop "$unit"; done
    point current "$other"
    trap - EXIT
    start || fail "neither $new nor $other works, see the journal"
    fail "$new does not work, $other is back"
}

back() {
    to=$(sound)
    to=${to:-$(target previous)}
    [ -n "$to" ] || fail 'there is no previous version'
    switch "$to"
}

show() {
    echo "current $(target current)"
    echo "previous $(target previous)"
    good=$(sound)
    [ -z "$good" ] || echo "unchecked: the switch from $good broke off, \`use $(target current)\` checks it, \`back\` returns"
}

# Two at once would stop and copy under each other's hands.
case "${1:-}" in add|use|back)
    mkdir -p "$opt"
    exec 9>"$opt/.lock"
    flock -n 9 || fail 'another one is at work' ;;
esac
case "${1:-} $#" in
    'add 2') add "$2" ;;
    'use 2') switch "$2" ;;
    'back 1') back ;;
    'show 1') show ;;
    *) sed -n '2,6s/^# //p' "$0" >&2; exit 2 ;;
esac
