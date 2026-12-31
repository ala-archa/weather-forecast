#!/bin/sh
# One line about the node of the hut and its machine, for the trial of step 66.
#   sh watch.sh <file.csv>
set -eu
file=$1
unit() { systemctl show -p "$2" --value "$1" 2>/dev/null || true; }
status=$(curl -s --max-time 10 http://127.0.0.1:9080/map/v1/status || true)
value() { printf '%s' "$status" | sed -n "s/.*\"$1\":\"\{0,1\}\([^,\"}]*\).*/\1/p"; }
[ -s "$file" ] || echo 'utc,boot,uptime_s,synced,state,seq,first_offset,usable_hours,edge_restarts,edge_memory,edge_cpu_ns,map_restarts,map_memory,map_cpu_ns,available_kib,load_5,free_kib,state_kib,throttled' > "$file"
{
    date -u +%Y-%m-%dT%H:%M:%SZ
    cut -c1-8 /proc/sys/kernel/random/boot_id
    cut -d. -f1 /proc/uptime
    timedatectl show -p NTPSynchronized --value
    value state; value seq; value first_offset; value usable_hours
    for one in ala-edge ala-map; do
        unit $one NRestarts; unit $one MemoryCurrent; unit $one CPUUsageNSec
    done
    awk '/^MemAvailable/ {print $2}' /proc/meminfo
    cut -d' ' -f2 /proc/loadavg
    df -Pk /var/lib/ala | awk 'NR == 2 {print $4}'
    du -sk /var/lib/ala | cut -f1
    vcgencmd get_throttled 2>/dev/null | cut -d= -f2 || echo
} | paste -sd, >> "$file"
