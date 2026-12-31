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
opt=/opt/ala
units_dir=${ALA_UNITS_DIR:-/etc/systemd/system}
# Space that has to stay free after the copy of the state, in KiB.
SPARE_KIB=${ALA_SPARE_KIB:-524288}

fail() { echo "install: $*" >&2; exit 1; }
target() { readlink "$opt/$1" 2>/dev/null | sed 's,^versions/,,'; }
point() { ln -s "versions/$2" "$opt/.$1.new" && mv -T "$opt/.$1.new" "$opt/$1"; }
role() { sed -n 's/^role //p' "$1/BUILD"; }
units() { for unit in "$1"/units/*.service; do basename "$unit"; done; }

check() {
    "$1/bin/$(role "$1")" check-config "$1/config/project.yaml" "$1/config/$(role "$1").yaml" \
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
    "$opt/versions/.new/bin/$(role "$from")" --version || fail "$name does not start here"
    sync
    mv -T "$opt/versions/.new" "$opt/versions/$name"
    echo "$name is added, check its config and call: use $name"
}

# Databases with their journals, while nobody writes to them. The shell does not stop at an
# error in here because the answer is asked for, so every step has to tell of its own.
keep_state() {
    root=$(sed -n 's/^root: *//p' "$1/config/$(role "$1").yaml")
    [ -d "$root" ] || return 0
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

start() {
    cp "$opt/current/units/"*.service "$units_dir/"
    systemctl daemon-reload
    for unit in $(units "$opt/current"); do systemctl enable --quiet "$unit"; systemctl restart "$unit"; done
    # Restart=always would hide a program that stops at once.
    sleep "${ALA_SETTLE_S:-15}"
    for unit in $(units "$opt/current"); do
        systemctl is-active --quiet "$unit" && [ "$(systemctl show -P NRestarts "$unit")" = 0 ] || return 1
    done
}

switch() {
    new=$1 old=$(target current)
    [ -d "$opt/versions/$new" ] || fail "there is no $new"
    [ "$new" != "$old" ] || fail "$new is used already"
    check "$opt/versions/$new"
    if [ -n "$old" ]; then
        for unit in $(units "$opt/versions/$old"); do systemctl stop "$unit"; done
        if ! keep_state "$opt/versions/$old"; then
            start || true
            fail 'the state could not be copied, nothing is changed. Is there enough space?'
        fi
        point previous "$old"
    fi
    point current "$new"
    sync
    if start; then echo "$new works"; return; fi
    [ -n "$old" ] || fail "$new does not work, see the journal"
    for unit in $(units "$opt/versions/$new"); do systemctl stop "$unit"; done
    point previous "$new"
    point current "$old"
    start || fail "neither $new nor $old works, see the journal"
    fail "$new does not work, $old is back"
}

case "${1:-} $#" in
    'add 2') add "$2" ;;
    'use 2') switch "$2" ;;
    'back 1') previous=$(target previous); [ -n "$previous" ] || fail 'there is no previous version'; switch "$previous" ;;
    'show 1') echo "current $(target current)"; echo "previous $(target previous)" ;;
    *) sed -n '2,6s/^# //p' "$0" >&2; exit 2 ;;
esac
