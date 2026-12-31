#!/bin/sh
# One line about the server of the valley and its machine, for the trial of step 66.
#   sh watch-valley.sh <container> <state directory> <file.csv>
# The numbers of the container begin anew with every start of it, the peak of memory too.
set -eu
container=$1 state=$2 file=$3
shown=$(docker inspect -f '{{.State.Pid}} {{.State.StartedAt}} {{.RestartCount}} {{.State.OOMKilled}}' \
    "$container" 2>/dev/null || true)
[ -n "$shown" ] || shown='0   '
pid=${shown%% *}
# The process is 0 while the container does not run, then the columns stay empty.
group=/sys/fs/cgroup$(sed -n 's/^0:://p' "/proc/$pid/cgroup" 2>/dev/null || true)
[ "$pid" != 0 ] || group=/none
kib() { awk '{print int($1 / 1024)}' "$group/$1" 2>/dev/null || echo; }
[ -s "$file" ] || echo 'utc,boot,uptime_s,started,restarts,oom_killed,memory_kib,peak_kib,anon_kib,cpu_us,available_kib,load_5,free_kib,state_kib' > "$file"
{
    date -u +%Y-%m-%dT%H:%M:%SZ
    cut -c1-8 /proc/sys/kernel/random/boot_id
    cut -d. -f1 /proc/uptime
    echo "$shown" | cut -d' ' -f2
    echo "$shown" | cut -d' ' -f3
    echo "$shown" | cut -d' ' -f4
    kib memory.current
    kib memory.peak
    { awk '$1 == "anon" {print int($2 / 1024)}' "$group/memory.stat" 2>/dev/null || echo; }
    { awk '$1 == "usage_usec" {print $2}' "$group/cpu.stat" 2>/dev/null || echo; }
    awk '/^MemAvailable/ {print $2}' /proc/meminfo
    cut -d' ' -f2 /proc/loadavg
    df -Pk "$state" | awk 'NR == 2 {print $4}'
    # Files of the server come and go meanwhile.
    { du -sk "$state" 2>/dev/null || true; } | cut -f1
} | paste -sd, >> "$file"
