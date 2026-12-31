#!/bin/sh
# Waits until the clock is set after a start of the machine and leaves a file about it.
# Works with any service of time: the kernel itself knows whether one keeps the clock.
set -eu
until [ -f "$1" ] || [ "$(timedatectl show -p NTPSynchronized --value)" = yes ]; do sleep 5; done
: > "$1"
exec sleep infinity
