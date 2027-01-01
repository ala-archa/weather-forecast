#!/bin/sh
# One line about the node of the hut and its machine, for the trial of step 66.
#   sh watch.sh <file.csv>
set -eu
file=$1
# Read from the process: the kernel of the hut counts no memory for systemd.
memory() { sed -n "s/^$2:[^0-9]*\([0-9]*\).*/\1/p" "/proc/$(unit "$1" MainPID)/status" 2>/dev/null || true; }
unit() { systemctl show -p "$2" --value "$1" 2>/dev/null || true; }
status=$(curl -s --max-time 10 http://127.0.0.1:9080/map/v1/status || true)
value() { echo "$(printf "%s" "$status" | sed -n "s/.*\"$1\":\"\{0,1\}\([^,\"}]*\).*/\1/p")"; }
[ -s "$file" ] || echo 'utc,boot,uptime_s,synced,state,seq,first_offset,usable_hours,edge_restarts,edge_rss_kib,edge_peak_kib,edge_cpu_ns,map_restarts,map_rss_kib,map_peak_kib,map_cpu_ns,available_kib,load_5,free_kib,state_kib,throttled,stream' > "$file"
{
    date -u +%Y-%m-%dT%H:%M:%SZ
    cut -c1-8 /proc/sys/kernel/random/boot_id
    cut -d. -f1 /proc/uptime
    timedatectl show -p NTPSynchronized --value
    value state; value seq; value first_offset; value usable_hours
    for one in weather-forecast-edge weather-forecast-map; do
        unit $one NRestarts; memory $one VmRSS; memory $one VmHWM; unit $one CPUUsageNSec
    done
    awk '/^MemAvailable/ {print $2}' /proc/meminfo
    cut -d' ' -f2 /proc/loadavg
    df -Pk /var/lib/weather-forecast | awk 'NR == 2 {print $4}'
    du -sk /var/lib/weather-forecast | cut -f1
    vcgencmd get_throttled 2>/dev/null | cut -d= -f2 || echo
    # The last one: a file that was begun without it goes on.
    value stream
} | paste -sd, >> "$file"
