#!/bin/sh
# Copies everything that the report of step 66 needs from both nodes, only reading there.
#   sh collect.sh <host of the hut> <host of the valley> <start, 2026-12-31T17:18:00Z> <new directory>
# Without settings, certificates and the way to the camera. The copies hold measurements:
# they stay out of the repository.
set -eu
[ "$#" = 4 ] || { sed -n '3,3s/^# *//p' "$0" >&2; exit 2; }
hut=$1 valley=$2 since=$3 dir=$4
date -u -d "$since" >/dev/null
# The release of the hour is calculated and delivered then.
case $(date -u +%M) in
    59|0[0-4]) echo "wait until five minutes past the hour" >&2; exit 1 ;;
esac
umask 077
mkdir -- "$dir"

# Runs on a node with Python 3.9 and an SQLite that may not know the schemas: a copy goes page
# by page. It is made in memory, the disk of the node stays as it is.
cat > "$dir/gather.py" <<'PY'
import gzip, json, os, re, shutil, sqlite3, subprocess, sys, tarfile, tempfile, time
from datetime import datetime, timezone
from pathlib import Path

node, since = sys.argv[1:]
os.umask(0o077)
os.nice(19)
since = datetime.fromisoformat(since.replace("Z", "+00:00"))
notes = {"node": node, "began": datetime.now(timezone.utc).isoformat(), "problems": []}
work = Path(tempfile.mkdtemp(prefix="ala-collect-", dir="/dev/shm"))


def run(*command, note=True):
    done = subprocess.run(command, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    if done.returncode and note:
        text = done.stderr.decode(errors="replace").strip()[:300]
        notes["problems"].append(f"{command[0]} {command[1]}: {done.returncode} {text}")
    return done


def save(name, data):
    (work / name).write_bytes(data)


def stamp(path):
    told = path.stat()
    return told.st_ino, told.st_size, told.st_mtime_ns


def database(path, name):
    if not path.exists():
        notes["problems"].append(f"{name}: absent")
        return
    if path.stat().st_size > shutil.disk_usage(work).free // 2:
        notes["problems"].append(f"{name}: too large for the memory")
        return
    log = path.with_name(path.name + "-wal")
    error = "it changes all the time"
    for _ in range(5):
        # Even a reader creates the files -wal and -shm when nobody has the database open.
        # Without them the file is whole by itself and is read as it lies.
        before, is_open = stamp(path), log.exists()
        way = "mode=ro" if is_open else "immutable=1"
        try:
            source = sqlite3.connect(f"{path.absolute().as_uri()}?{way}", uri=True, timeout=30)
            copy = sqlite3.connect(str(work / name))
            source.backup(copy)
            copy.close()
            source.close()
            if is_open or not log.exists() and stamp(path) == before:
                return
        except sqlite3.Error as told:
            error = told
        (work / name).unlink(missing_ok=True)
        time.sleep(1)
    notes["problems"].append(f"{name}: {error}")


def states(state, below="."):
    """Numbers of the releases: of the first stream and of every later one, see `state_stream`
    in config/README.md. An earlier stream stays where it was."""
    first = state / below / "state.db"
    later = sorted((state / "channels").glob(f"*/{below}/state.db"))
    # A node that began with a later stream has no others.
    if first.exists() or not later:
        database(first, "state.db")
    for path in later:
        database(path, f"state@{path.relative_to(state / 'channels').parts[0]}.db")


def journal(name, keep, *options):
    """Lines of the journal of the machine, those that `keep` chooses."""
    command = ["journalctl", "--no-pager", "-q", "-o", "json", f"--since=@{int(since.timestamp())}",
               "--output-fields=MESSAGE,PRIORITY,_BOOT_ID,_SYSTEMD_UNIT,UNIT,_EXE", *options]
    total = 0
    with subprocess.Popen(command, stdout=subprocess.PIPE) as reader, open(work / name, "wb") as file:
        for line in reader.stdout:
            total += 1
            if keep(line):
                file.write(line)
    notes[f"{name} lines"] = total
    if reader.returncode:
        notes["problems"].append(f"{name}: journalctl ended with {reader.returncode}")


def packages():
    """When the versions of the package were set up, by the clock of the machine: the services
    start anew right after that. The journal itself does not name the version."""
    found = []
    for path in Path("/var/log").glob("dpkg.log*"):
        with (gzip.open if path.suffix == ".gz" else open)(path, "rt", errors="replace") as file:
            for line in file:
                told = re.match(r"(\S+ \S+) configure weather-forecast-edge:\S+ (\S+) ", line)
                if told:
                    at = datetime.strptime(told[1], "%Y-%m-%d %H:%M:%S").astimezone(timezone.utc)
                    found.append({"utc": at.strftime("%Y-%m-%dT%H:%M:%SZ"), "version": told[2]})
    return sorted(found, key=lambda one: one["utc"])


def bytes_of(top):
    total = 0
    for place, _, names in os.walk(top):
        for one in names:
            try:
                total += os.lstat(os.path.join(place, one)).st_size
            except FileNotFoundError:
                pass
    return total


try:
    if node == "hut":
        state = Path("/var/lib/weather-forecast")
        watch = Path("/root/ala-install/watch.csv")
        if watch.exists():
            save("watch.csv", watch.read_bytes())
        else:
            notes["problems"].append("watch.csv: absent")
        journal("journal.jsonl", lambda _: True, "-u", "weather-forecast-*")
        trouble = re.compile(rb"out of memory|oom-kill|under-?voltage|i/o error|ext4-fs|mmc\d.*error", re.I)
        journal("kernel.jsonl", trouble.search, "-k")
        save("boots.txt", run("journalctl", "--list-boots", "--no-pager").stdout)
        save("services.txt", run("systemctl", "show", "*.service", "-p", "Id", "-p", "ActiveState",
                                 "-p", "SubState", "-p", "NRestarts", "-p", "UnitFileState").stdout)
        states(state)
        database(state / "journal/journal.db", "journal.db")
        # One or the other, see deploy/README.md.
        archive = Path("/opt/weather-forecast/current")
        save("packages.json", json.dumps([] if archive.is_symlink() else packages()).encode())
    else:
        state = Path.home() / "ala-trial/state"
        names = run("docker", "ps", "-a", "--filter", "name=weather-forecast-valley", "--format", "{{.Names}}")
        rows = []
        for one in names.stdout.decode().split():
            shown = run("docker", "inspect", "-f", "{{json .State}} {{.RestartCount}}", one).stdout
            text, count = shown.decode().rsplit(" ", 1)
            told = json.loads(text)
            keys = "Status", "ExitCode", "OOMKilled", "StartedAt", "FinishedAt"
            rows.append({"name": one, "restarts": int(count), **{key: told[key] for key in keys}})
            # From its start, where the server tells its build.
            done = run("docker", "logs", "-t", one)
            save(f"{one}.log", done.stdout + done.stderr)
        watch = state.parent / "watch.csv"
        if watch.exists():
            save("watch.csv", watch.read_bytes())
        else:
            notes["problems"].append("watch.csv: absent")
        save("containers.json", json.dumps(rows, indent=1).encode())
        states(state, "outbox")
        for name in ("events/events.db", "observations/observations.db",
                     "forecasts/forecasts.db"):
            database(state / name, name.rsplit("/", 1)[1])
        # It is there only after the first evening of the experiment.
        if (state / "outings").exists():
            database(state / "outings/outings.db", "outings.db")
    disk = shutil.disk_usage(state)
    notes["free_bytes"] = disk.free
    notes["state_bytes"] = {one.name: bytes_of(one) if one.is_dir() else one.lstat().st_size
                            for one in sorted(state.iterdir()) if not one.name.startswith(".")}
    notes["ended"] = datetime.now(timezone.utc).isoformat()
    save("node.json", json.dumps(notes, indent=1).encode())
    with tarfile.open(fileobj=sys.stdout.buffer, mode="w|") as tar:
        for one in sorted(work.iterdir()):
            tar.add(one, one.name)
finally:
    shutil.rmtree(work)
PY

# The hut comes first: whatever it holds as confirmed must be in the valley a little later.
for node in hut valley; do
    eval "host=\$$node"
    mkdir "$dir/$node"
    ssh -o BatchMode=yes "$host" "python3 -B - $node $since" < "$dir/gather.py" > "$dir/$node.tar"
    tar -xf "$dir/$node.tar" --no-same-owner -C "$dir/$node"
    rm "$dir/$node.tar"
done
rm "$dir/gather.py"

python3 -B - "$dir" <<'PY'
import csv, json, sqlite3, sys
from pathlib import Path

top = Path(sys.argv[1])
with open(top / "integrity.csv", "w", newline="") as file:
    out = csv.writer(file)
    out.writerow(("database", "result"))
    for path in sorted(top.glob("*/*.db")):
        try:
            with sqlite3.connect(path) as base:
                result = "; ".join(row[0] for row in base.execute("PRAGMA integrity_check(5)"))
        except sqlite3.Error as error:
            result = str(error)
        out.writerow((path.relative_to(top), result))
        print(path.relative_to(top), result)
for node in ("hut", "valley"):
    for one in json.loads((top / node / "node.json").read_text())["problems"]:
        print(f"{node}: {one}")
PY
