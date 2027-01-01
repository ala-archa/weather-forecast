#!/usr/bin/env python3
"""Measurements of step 64: the calculation, the map, the delivery and the shadow.

    python3 -B tools/perf.py prepare            once, builds the programs and the states
    python3 -B tools/perf.py hours              30 hours of the stand with and without the
                                                shadows of the temperature and of the
                                                outings (T17, J22)
    python3 -B tools/perf.py evenings           the same for the hour when the outings are
                                                calculated, --repeats 6 is enough
    python3 -B tools/perf.py delivery PROFILE   30 deliveries over a slow link, see PROFILES
    python3 -B tools/perf.py map [RELEASE]      the map alone, also for the RPi. It needs only
                                                target/release/weather-forecast-edge and a RELEASE, or
                                                target/release/weather-forecast-lab to make one, not `prepare`
    python3 -B tools/perf.py client URL         only the clients, from another computer
    python3 -B tools/perf.py report             tables out of target/perf/*.jsonl

A repetition counts only when the computer is quiet before and after it. After a minute of
waiting in all the command ends with the code 3, and with the code 4 after --part repetitions.
With --more it goes on with the series.

Nothing here goes into any network but its own. The limits: processors by affinity, memory by
RLIMIT_DATA, that is allocated memory. A cgroup would count the page cache as well, but an
ordinary user has none to change. The resident memory is measured as VmHWM.
"""

import argparse
import calendar
import collections
import concurrent.futures
import hashlib
import http.client
import json
import os
import platform
import random
import re
import resource
import shutil
import signal
import subprocess
import sys
import threading
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SPEC = ROOT / "doc/ala-archa-rust-spec-v1.0"
PROGRAMS = ROOT / "target/release"
OUT = ROOT / "target/perf"
START = "2026-01-01T00:00:00Z"
CLIENTS = 20
SIDE = 235
EDGE_CPUS = 2
EDGE_BYTES = 512 << 20
STATUS = "/map/v1/status"
LAYERS = ["t2", "u10", "gust", "precip", "cloud"]
HEADER_BYTES = 66
RATE_BPS = 800_000
BLOCK_BYTES = 256 << 10
# Share of the processors that others may use before a measurement begins.
QUIET = 0.10
# For the whole command, others may be waiting for its end.
QUIET_WAIT_S = 60
waited = {"s": 0}
BUSY, UNFINISHED = 3, 4


class Busy(Exception):
    pass


# ---- Numbers ----

def quantile(values, share):
    """Nearest rank: a value that was really measured."""
    ordered = sorted(values)
    return ordered[max(0, -(-len(ordered) * share // 100) - 1)]


def summary(values):
    return {"n": len(values), "p50": quantile(values, 50), "p95": quantile(values, 95),
            "max": max(values)}


def shown(values, digits=1):
    one = summary(values)
    return " | ".join([str(one["n"])] + [f"{one[key]:.{digits}f}" for key in ("p50", "p95", "max")])


# ---- The computer ----

def processor_times():
    numbers = [int(one) for one in Path("/proc/stat").read_text().split("\n")[0].split()[1:9]]
    return sum(numbers), numbers[3] + numbers[4]


def busy_since(before):
    (all_before, idle_before), (all_after, idle_after) = before, processor_times()
    return 1 - (idle_after - idle_before) / max(1, all_after - all_before)


def busy_share(seconds=2.0):
    before = processor_times()
    time.sleep(seconds)
    return busy_since(before)


def wait_for_quiet():
    """A foreign load spoils the numbers, so nothing starts while there is one."""
    while True:
        share = busy_share(3)
        if share < QUIET:
            return share
        if waited["s"] >= QUIET_WAIT_S:
            raise Busy(f"{share:.0%} of the processors are busy")
        time.sleep(5)
        waited["s"] += 8


def computer():
    text = Path("/proc/cpuinfo").read_text()
    names = re.findall(r"^(?:model name|Model)\s*:\s*(.+)$", text, re.M)
    memory = re.search(r"MemTotal:\s+(\d+)", Path("/proc/meminfo").read_text())
    return {"cpu": names[0] if names else platform.machine(), "threads": os.cpu_count(),
            "memory_gib": round(int(memory[1]) / 2**20, 1), "kernel": platform.release(),
            "loadavg": os.getloadavg()}


class Results:
    """One file for a measurement, a line for a repetition. A new run replaces it, unless it
    continues the series."""

    def __init__(self, name, is_more=False, needs_quiet=True):
        OUT.mkdir(parents=True, exist_ok=True)
        self.path = OUT / f"{name}.jsonl"
        busy = wait_for_quiet() if needs_quiet else busy_share()
        if not is_more:
            self.path.write_text("")
        self.add(kind="begin", busy=busy, **computer())

    def add(self, **what):
        with self.path.open("a") as file:
            file.write(json.dumps(what) + "\n")

    def lines(self):
        return [json.loads(line) for line in self.path.read_text().splitlines()]

    def count(self):
        return sum(one["kind"] in ("map", "pair") for one in self.lines())

    def end(self, wanted):
        report([self.path])
        if self.count() < wanted:
            sys.exit(UNFINISHED)


# ---- Processes ----

def find(program, command, config):
    """The process of a stand by its command line, the numbers inside of it are others."""
    for entry in Path("/proc").iterdir():
        if not entry.name.isdigit():
            continue
        try:
            args = (entry / "cmdline").read_bytes().decode(errors="replace").split("\0")
        except OSError:
            continue
        if args[0].endswith(f"/weather-forecast-{program}") and command in args and str(config) in "\0".join(args):
            return int(entry.name)
    raise SystemExit(f"{program} {command} is not running")


def status_kib(pid, name):
    return int(re.search(rf"{name}:\s+(\d+)", Path(f"/proc/{pid}/status").read_text())[1])


def counters(pid):
    fields = Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()
    ticks = os.sysconf("SC_CLK_TCK")
    found = {"cpu_s": (int(fields[11]) + int(fields[12])) / ticks}
    for line in Path(f"/proc/{pid}/io").read_text().split("\n"):
        if line.startswith(("read_bytes", "write_bytes")):
            name, value = line.split(": ")
            found[name] = int(value)
    return found


def forget_peak(pid):
    Path(f"/proc/{pid}/clear_refs").write_text("5")


def cpus_of(pid):
    text = re.search(r"Cpus_allowed_list:\s+(\S+)", Path(f"/proc/{pid}/status").read_text())[1]
    found = set()
    for part in text.split(","):
        first, _, last = part.partition("-")
        found |= set(range(int(first), int(last or first) + 1))
    return found


# ---- Clients of the map ----

class Browser:
    def __init__(self, address):
        self.connection = http.client.HTTPConnection(address, timeout=30)

    def get(self, path):
        begin = time.perf_counter()
        self.connection.request("GET", path)
        answer = self.connection.getresponse()
        body = answer.read()
        if answer.status != 200:
            raise SystemExit(f"{path}: {answer.status} {body[:200]!r}")
        return (time.perf_counter() - begin) * 1000, body


def together(browsers, paths_of):
    """Every client asks for its own paths, all of them begin at the same moment. Returns the
    times of each client in the order of its paths."""
    barrier = threading.Barrier(len(browsers))

    def work(browser, paths):
        barrier.wait()
        return [browser.get(path)[0] for path in paths]

    with concurrent.futures.ThreadPoolExecutor(len(browsers)) as pool:
        jobs = [pool.submit(work, one, paths_of()) for one in browsers]
        return [job.result() for job in jobs]


def flat(times):
    return [ms for one in times for ms in one]


def pages(browsers, seq, wait_s=10):
    """Open pages when a release comes: each asks for the state until it tells about this
    release, and at once for a point. Returns the times of the points and of the states, and
    when the first page has seen the release."""
    barrier = threading.Barrier(len(browsers))

    def work(browser):
        states = []
        barrier.wait()
        deadline = time.monotonic() + wait_s
        while True:
            ms, body = browser.get(STATUS)
            states.append(ms)
            if json.loads(body)["seq"] == seq:
                seen = time.time()
                return browser.get(point(seq))[0], states, seen
            if time.monotonic() > deadline:
                raise SystemExit(f"release {seq} is not shown: {body!r}")
            time.sleep(0.02)

    with concurrent.futures.ThreadPoolExecutor(len(browsers)) as pool:
        found = [job.result() for job in [pool.submit(work, one) for one in browsers]]
    return {"first": [one[0] for one in found], "states": flat(one[1] for one in found),
            "seen": min(one[2] for one in found)}


def point(seq):
    row, col = random.randrange(SIDE), random.randrange(SIDE)
    return f"/map/v1/releases/{seq}/point?col={col}&row={row}&first=0&count=72"


def layer(seq):
    return f"/map/v1/releases/{seq}/layers/{random.randrange(72)}/{random.choice(LAYERS)}"


def measure_map(browsers, seq, wait_s=10):
    """Milliseconds of the answers, from the moment when the release becomes visible."""
    found = pages(browsers, seq, wait_s)
    # The map may still rearrange the release for the points.
    time.sleep(3)
    found["points"] = flat(together(browsers, lambda: [point(seq) for _ in range(25)]))
    found["layers"] = flat(together(browsers, lambda: [layer(seq) for _ in range(25)]))
    found["alone"] = flat(together(browsers[:1], lambda: [point(seq) for _ in range(25)]))
    return found


# ---- The stand ----

def run(*command, **options):
    done = subprocess.run([str(one) for one in command], capture_output=True, text=True, **options)
    if done.returncode:
        raise SystemExit(f"{command}: {done.returncode}\n{done.stdout}{done.stderr}")
    return done.stdout


def seconds(time_text):
    return calendar.timegm(time.strptime(time_text, "%Y-%m-%dT%H:%M:%SZ"))


class Stand:
    def __init__(self, directory):
        self.dir = Path(directory)
        self.config = self.dir / "config"
        self.state = self.dir / "state"

    def create(self, changes):
        shutil.rmtree(self.dir, ignore_errors=True)
        self.config.mkdir(parents=True)
        for name in ("project", "valley", "edge", "lab"):
            text = (ROOT / f"config/weather-forecast-{name}.yaml").read_text()
            text = text.replace("root: ../var/lab", "root: ../state")
            text = text.replace("../geo/", f"{ROOT}/geo/")
            for old, new in changes.get(name, {}).items():
                if text.count(old) != 1:
                    raise SystemExit(f"weather-forecast-{name}.yaml: {old!r} is not there once")
                text = text.replace(old, new)
            (self.config / f"weather-forecast-{name}.yaml").write_text(text)
        self.lab("prepare", SPEC)
        # The runs of the stand itself are too small to measure anything.
        shutil.rmtree(self.state / "models")

    def copy(self, directory):
        shutil.rmtree(directory, ignore_errors=True)
        run("cp", "-a", self.dir, directory)
        return Stand(directory)

    def skip(self, seconds):
        """The clock of a stopped stand goes on, here the pause between two parts is taken
        out of it. Otherwise an hour could pass by itself."""
        file = self.state / "clock.json"
        clock = json.loads(file.read_text())
        clock["offset_s"] -= int(seconds)
        file.write_text(json.dumps(clock))

    def start_at(self, time_text):
        """The clock of a stopped stand shows this time now."""
        clock = json.loads((self.state / "clock.json").read_text())
        clock["offset_s"] = seconds(time_text) - int(time.time())
        clock["advanced_s"] = 0
        (self.state / "clock.json").write_text(json.dumps(clock))

    def lab(self, command, *args):
        return run(PROGRAMS / "weather-forecast-lab", command, self.config, *args)

    def pid(self, program, command):
        return find(program, command, self.config)

    def log(self, name):
        path = self.state / f"logs/{name}.log"
        return path.read_text() if path.exists() else ""

    def wait(self, name, line, limit_s):
        deadline = time.monotonic() + limit_s
        while line not in (text := self.log(name)):
            if time.monotonic() > deadline:
                raise SystemExit(f"{self.dir.name}: no {line!r} in\n{text[-2000:]}")
            time.sleep(0.05)
        return next(one for one in text.split("\n") if line in one)

    def inside(self, node, *command):
        """The command as root of the stand, in the network of one of its nodes."""
        supervisor, pid = self.pid("lab", "supervise"), self.pid(*node)
        places = [f"--{kind}=/proc/{of}/ns/{kind}" if kind != "mount" else f"--mount=/proc/{of}/ns/mnt"
                  for kind, of in (("user", supervisor), ("pid", supervisor),
                                   ("net", pid), ("mount", pid))]
        return ["nsenter", "--preserve-credentials", *places, *map(str, command)]


FAST = {"rate_bps: 800000": "rate_bps: 80000000", "rtt_ms: 300": "rtt_ms: 0",
        "fail_after_blocks: 7": "fail_after_blocks: 0"}
EAGER = {"poll_seconds: 120": "poll_seconds: 1", "max_backoff_s: 300": "max_backoff_s: 2"}


def build():
    run("cargo", "build", "--release", "--locked", "--workspace", cwd=ROOT)


def synthetic():
    """The synthetic release, made by the program of the stand."""
    made = OUT / "synthetic"
    if not (made / "manifest.json").exists():
        shutil.rmtree(made, ignore_errors=True)
        OUT.mkdir(parents=True, exist_ok=True)
        run(PROGRAMS / "weather-forecast-lab", "release", ROOT / "config", made)
    return made


def prepare(_):
    build()
    shutil.rmtree(OUT / "synthetic", ignore_errors=True)
    synthetic()
    stand = Stand(OUT / "full")
    stand.create({"lab": FAST, "valley": EAGER})
    environment = dict(os.environ, PERF_ROOT=str(stand.state / "valley"), PERF_START=START)
    (stand.state / "valley").mkdir(exist_ok=True)
    begin = time.monotonic()
    run("cargo", "test", "--release", "--locked", "-p", "valley", "--test", "release",
        "state_for_measurements", "--", "--ignored", "--exact", cwd=ROOT, env=environment)
    print(f"the fields are ready in {time.monotonic() - begin:.0f} s")
    Stand(OUT / "empty").create({"lab": FAST, "valley": EAGER})


# ---- The calculation, the map and the shadow ----

def published(stand, seq):
    """The release without the time of its calculation."""
    found = {}
    for place in ("valley/outbox", "edge"):
        directory = stand.state / place / f"releases/{seq}"
        for path in sorted(directory.iterdir()):
            body = path.read_bytes()
            if path.name == "manifest.json":
                manifest = json.loads(body)
                del manifest["generated"]
                body = json.dumps(manifest, sort_keys=True).encode()
            found[f"{place}/{path.name}"] = hashlib.sha256(body).hexdigest()
    return found


def size(directory):
    total = 0
    for path in directory.rglob("*"):
        try:
            total += path.stat().st_size if path.is_file() else 0
        except FileNotFoundError:
            pass  # a temporary one of the server
    return total


def one_hour(stand, seq, has_shadow):
    valley, edge, shown_map = (stand.pid(*one) for one in
                               (("valley", "run"), ("edge", "run"), ("edge", "map")))
    pids = {"valley": valley, "edge": edge, "map": shown_map}
    for pid in pids.values():
        forget_peak(pid)
    before = {name: counters(pid) for name, pid in pids.items()}
    kept = size(stand.state / "valley")
    others = set(range(os.cpu_count())) - cpus_of(valley) - cpus_of(edge)
    client = subprocess.Popen(
        stand.inside(("edge", "map"), "taskset", "--cpu-list", ",".join(map(str, others)),
                     sys.executable, "-B", __file__, "client", "127.0.0.1:9080", "--seq", seq,
                     "--wait", "600"),
        stdout=subprocess.PIPE, text=True)
    time.sleep(0.5)
    begin = time.time()
    stand.lab("advance", 3600)
    line = stand.wait("valley", f"release {seq} from", 600)
    ready = time.time()
    stand.wait("valley", f"release {seq} is delivered", 600)
    delivered_s = time.time() - ready
    cutoff = re.search(r"from (\S+):", line)[1]
    has_outings, outings_s = has_shadow and "T12:" in cutoff, None
    if has_shadow:
        stand.wait("valley", f"candidates of the temperature for {cutoff}", 120)
    if has_outings:
        told = stand.wait("valley", f"outings after {cutoff}", 120)
        outings_s = time.time() - begin
        found = re.search(r": (\d+) forecasts, (\d+) without a share", told)
        # Without the ensemble there is nothing to measure.
        if not found or int(found[2]) > int(found[1]) // 2:
            raise SystemExit(told)
    answers, _ = client.communicate(timeout=700)
    if client.returncode:
        raise SystemExit("the clients have failed")
    answers = json.loads(answers)
    # Both variants get the same time for what they do in the background.
    time.sleep(1)
    after = {name: counters(pid) for name, pid in pids.items()}
    used = {name: {key: after[name][key] - before[name][key] for key in after[name]} for name in pids}
    read_s, calculated_s = map(float, re.search(r"read in (\S+) s, calculated in (\S+) s", line).groups())
    return dict(kind="hour", seq=seq, shadow=has_shadow, read_s=read_s, calculated_s=calculated_s,
                bytes=int(re.search(r"(\d+) bytes", line)[1]),
                sources=int(re.search(r"(\d+) sources", line)[1]),
                shown_s=answers.pop("seen") - begin, used=used, delivered_s=delivered_s,
                outings=has_outings, outings_s=outings_s, kept_bytes=size(stand.state / "valley") - kept,
                peak_mib={name: status_kib(pid, "VmHWM") / 1024 for name, pid in pids.items()},
                **answers)


def prepared(name):
    """A stand with all the fields, "off" or "shadow"."""
    stand = Stand(OUT / "full").copy(OUT / name)
    for experiment in ("temp-eval", "window-eval"):
        text = (ROOT / f"config/weather-forecast-{experiment}.yaml").read_text()
        if name == "shadow":
            text = text.replace('mode: "off"', "mode: shadow")
        (stand.config / f"weather-forecast-{experiment}.yaml").write_text(text)
    return stand


def compare(stands, seq):
    both = [published(stand, seq) for stand in stands.values()]
    if both[0] != both[1] or len(both[0]) < 100:
        raise SystemExit(f"release {seq} depends on the shadow")


def evenings(args):
    """The outings are calculated once a day, so here every pair is the hour of the evening.
    The stands begin anew each time, the hour before it warms them up."""
    results = Results("evenings", args.more)
    begin = results.count()
    while results.count() < min(args.repeats, begin + args.part):
        busy, found = [wait_for_quiet()], []
        stands = {name: prepared(name) for name in ("off", "shadow")}
        try:
            for stand in stands.values():
                stand.start_at("2026-01-01T10:02:00Z")
                stand.lab("up")
                stand.wait("valley", "release 1 is delivered", 60)
                stand.lab("advance", 3600)
                stand.wait("valley", "release 2 from 2026-01-01T11:", 60)
                stand.wait("valley", "release 2 is delivered", 60)
            order = ["off", "shadow"] if results.count() % 2 else ["shadow", "off"]
            busy.append(wait_for_quiet())
            for name in order:
                found.append(one_hour(stands[name], 3, name == "shadow"))
                busy.append(busy_share())
            compare(stands, 3)
        finally:
            for stand in stands.values():
                stand.lab("down")
        results.add(kind="equal", seq=3)
        if max(busy) < QUIET:
            for one in found:
                results.add(**one)
            results.add(kind="pair", busy=max(busy))
    results.end(args.repeats)


def hours(args):
    stands = {}
    results = Results("hours", args.more)
    # The number of the last release that both stands have.
    stops = [one for one in results.lines() if one["kind"] == "stopped"]
    last = stops[-1]["last"] if stops else 0
    for name in ("off", "shadow"):
        if last:
            stands[name] = Stand(OUT / name)
            stands[name].skip(time.time() - stops[-1]["at"])
            continue
        stands[name] = prepared(name)
    is_new = not last
    begin = results.count()
    problem = None
    try:
        for stand in stands.values():
            stand.lab("up")
            if is_new:
                stand.wait("valley", "release 1 from", 600)
        if is_new:
            last = 1
            shutil.rmtree(OUT / "release", ignore_errors=True)
            shutil.copytree(stands["off"].state / "valley/outbox/releases/1", OUT / "release")
        # The first release after a start warms up the caches and is not counted.
        is_warm = False
        while results.count() < min(args.repeats, begin + args.part):
            seq = last + 1
            order = ["off", "shadow"] if seq % 2 else ["shadow", "off"]
            busy, found = [wait_for_quiet()], []
            for name in order:
                found.append(one_hour(stands[name], seq, name == "shadow"))
                busy.append(busy_share())
            compare(stands, seq)
            last = seq
            results.add(kind="equal", seq=seq)
            if is_warm and max(busy) < QUIET:
                for one in found:
                    results.add(**one)
                results.add(kind="pair", busy=max(busy))
            is_warm = True
            print(f"release {seq}, busy {max(busy):.0%}", file=sys.stderr, flush=True)
    except Busy as error:
        problem = error
    finally:
        for stand in stands.values():
            stand.lab("down")
    results.add(kind="stopped", last=last, at=time.time())
    if problem:
        raise problem
    results.end(args.repeats)


# ---- The delivery ----

# Bits per second, one half of the delay in ms, lost packets in %.
PROFILES = {
    "1mbit": ("1mbit", 150, 0),
    "loss": ("1mbit", 150, 1),
    "20mbit": ("20mbit", 150, 0),
    "breaks": ("1mbit", 150, 0),
}


def release_for(stand, source, is_plain):
    """A release of the hour of the stand. A plain one has its hours without compression,
    that is the most that the format allows."""
    new = stand.dir / "release"
    new.mkdir()
    manifest = json.loads((source / "manifest.json").read_text())
    manifest.update(seq=1, anchor=START, cutoff=START, generated="2026-01-01T00:02:00Z")
    for entry in manifest["objects"]:
        name = f"{entry['id']}.zst"
        if not is_plain:
            (new / name).symlink_to(source / name)
            continue
        plain = subprocess.run(["zstd", "-dc", source / name], capture_output=True, check=True)
        body = stored(plain.stdout)
        (new / name).write_bytes(body)
        entry.update(bytes=len(body), sha256=hashlib.sha256(body).hexdigest())
    (new / "manifest.json").write_text(json.dumps(manifest))
    return new, [one["bytes"] for one in manifest["objects"]]


def line_time(sizes, delay_ms):
    """Seconds that the limit of the speed and the way there and back take, every block waits
    for its confirmation. Lost packets and broken connections are not in it."""
    blocks = sum(-(-size // BLOCK_BYTES) for size in sizes)
    return sum(sizes) * 8 / RATE_BPS + blocks * 2 * delay_ms / 1000


def stored(body):
    """A Zstandard frame of raw blocks (RFC 8878, 3.1.1)."""
    parts = [bytes.fromhex("28b52ffd"), b"\xa0", len(body).to_bytes(4, "little")]
    size = 128 << 10
    for at in range(0, len(body), size):
        block = body[at:at + size]
        is_last = at + size >= len(body)
        parts += [(len(block) << 3 | is_last).to_bytes(3, "little"), block]
    return b"".join(parts)


def network(pid):
    line = next(one for one in Path(f"/proc/{pid}/net/dev").read_text().split("\n") if "eth0:" in one)
    fields = [int(one) for one in line.split(":")[1].split()]
    return fields[0] + fields[8], fields[1] + fields[9]


def one_delivery(number, args):
    rate, delay_ms, loss = PROFILES[args.profile]
    stand = Stand(OUT / "empty").copy(OUT / f"delivery-{number}")
    lab = stand.config / "weather-forecast-lab.yaml"
    if args.profile == "breaks":
        lab.write_text(lab.read_text().replace("fail_after_blocks: 0", "fail_after_blocks: 7"))
    source = Path(args.release).resolve() if args.release else synthetic()
    release, sizes = release_for(stand, source, args.plain)
    files = [stand.config / f"weather-forecast-{name}.yaml" for name in ("lab", "project", "valley")]
    run(PROGRAMS / "weather-forecast-valley", "import", "--lab", *files, release)
    stand.lab("link", "down")
    # The relay and the server take their speed from the same setting. The relay starts with
    # a fast one, so that only the server itself keeps to the limit.
    stand.lab("valley", "off")
    stand.lab("up")
    try:
        lab.write_text(lab.read_text().replace("rate_bps: 80000000", f"rate_bps: {RATE_BPS}"))
        stand.lab("valley", "on")
        stand.wait("valley", "valley: started", 60)
        edge = stand.pid("edge", "run")
        for node in (("valley", "run"), ("edge", "run")):
            inside = stand.inside(node, "sh", "-ec",
                                  # Otherwise one lost packet would take 64 KiB with it.
                                  "ip link set dev eth0 gso_max_segs 1; "
                                  "tc qdisc add dev eth0 root netem "
                                  f"rate {rate} delay {delay_ms}ms loss {loss}% limit 10000")
            run(*inside)
        first = network(edge)
        stand.lab("link", "up")
        before = processor_times()
        begin = time.monotonic()
        samples = [(0.0, *first)]
        deadline = begin + args.limit
        while "release 1 is delivered" not in stand.log("valley"):
            now = time.monotonic()
            if now > deadline:
                raise SystemExit(f"{stand.dir.name}: not delivered\n{stand.log('valley')[-1500:]}")
            samples.append((now - begin, *network(edge)))
            time.sleep(0.25)
        took = time.monotonic() - begin
        samples.append((took, *network(edge)))
        total, packets = samples[-1][1] - first[0], samples[-1][2] - first[1]
        # The headers of TCP and IP and the acknowledgements are not in the limit.
        content = total - packets * HEADER_BYTES
        window, fastest = collections.deque(), 0.0
        for at, count, number_of in samples:
            window.append((at, count - number_of * HEADER_BYTES))
            while window[-1][0] - window[0][0] > 10:
                window.popleft()
            passed = window[-1][0] - window[0][0]
            if passed > 9:
                fastest = max(fastest, (window[-1][1] - window[0][1]) * 8 / passed)
        return {"kind": "delivery", "size": sum(sizes), "took_s": took,
                "line_s": line_time(sizes, delay_ms), "busy": busy_since(before), "wire_bytes": total,
                "content_bytes": content, "content_bps": content * 8 / took,
                "fastest_bps": fastest,
                "edge_mib": status_kib(edge, "VmHWM") / 1024,
                "connections": stand.log("relay").count("connection ")}
    finally:
        stand.lab("down")
        shutil.rmtree(stand.dir)


def delivery(args):
    name = f"delivery-{args.profile}{'-plain' if args.plain else ''}"
    results = Results(name, needs_quiet=not args.any_load)
    if (OUT / "delivery-0").exists():
        raise SystemExit("another measurement of the delivery has not ended")
    # The link and not the computer sets the pace, so all of them go at the same time.
    with concurrent.futures.ThreadPoolExecutor(args.repeats) as pool:
        jobs = [pool.submit(one_delivery, number, args) for number in range(args.repeats)]
        for job in jobs:
            results.add(**job.result())
    results.add(kind="end", busy=busy_share())
    results.end(0)


# ---- The map alone ----

def limited(cpus):
    def set_limits():
        os.sched_setaffinity(0, cpus)
        resource.setrlimit(resource.RLIMIT_DATA, (EDGE_BYTES, EDGE_BYTES))
        signal.signal(signal.SIGINT, signal.SIG_DFL)
    return set_limits


def map_alone(args):
    source = Path(args.release).resolve() if args.release else synthetic()
    directory = OUT / "map"
    shutil.rmtree(directory, ignore_errors=True)
    config = directory / "config"
    config.mkdir(parents=True)
    (directory / "state").mkdir()
    for name in ("project", "edge", "lab"):
        text = (ROOT / f"config/weather-forecast-{name}.yaml").read_text()
        text = text.replace("root: ../var/lab", "root: ../state").replace("../geo/", f"{ROOT}/geo/")
        (config / f"weather-forecast-{name}.yaml").write_text(text.replace("127.0.0.1:9080", f"127.0.0.1:{args.port}"))
    manifest = json.loads((source / "manifest.json").read_text())
    # The hour must not change during the series, so everything begins early in it.
    anchor = seconds(manifest["anchor"])
    manifest["generated"] = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(anchor + 60))
    clock = {"offset_s": anchor + 120 - int(time.time()), "advanced_s": 0}
    (directory / "state/clock.json").write_text(json.dumps(clock))
    files = [config / f"weather-forecast-{name}.yaml" for name in ("lab", "project", "edge")]
    cpus = sorted(os.sched_getaffinity(0))
    # On a computer with few processors the clients share them with the map.
    own, rest = cpus[:EDGE_CPUS], cpus[EDGE_CPUS:] or cpus
    results = Results(args.name, args.more)
    os.sched_setaffinity(0, rest)

    def install(seq):
        new = directory / f"release-{seq}"
        new.mkdir()
        for entry in manifest["objects"]:
            (new / f"{entry['id']}.zst").symlink_to(source / f"{entry['id']}.zst")
        (new / "manifest.json").write_text(json.dumps(dict(manifest, seq=seq)))
        run(PROGRAMS / "weather-forecast-edge", "import", "--lab", *files, new)

    address, seq = f"127.0.0.1:{args.port}", 1
    install(seq)
    server = subprocess.Popen([args.edge, "map", "--lab", *files], text=True,
                              stdout=subprocess.PIPE, preexec_fn=limited(own))
    try:
        if server.stdout.readline() != "ready\n":
            raise SystemExit("the map did not start")
        begin, number = results.count(), 0
        while results.count() < min(args.repeats, begin + args.part):
            busy = wait_for_quiet()
            # Connections that wait too long are closed by the server.
            browsers = [Browser(address) for _ in range(CLIENTS)]
            before = counters(server.pid)["cpu_s"]
            # A client that takes the number from elsewhere, no page does so.
            install(seq + 1)
            unasked = flat(together(browsers, lambda: [point(seq + 1)]))
            time.sleep(2)
            seq += 2
            install(seq)
            installed = time.time()
            found = measure_map(browsers, seq)
            found.update(unasked=unasked, announced=[(found.pop("seen") - installed) * 1000])
            cpu_s = counters(server.pid)["cpu_s"] - before
            busy = max(busy, busy_share())
            # The first one warms up the caches of the system.
            if number and busy < QUIET:
                results.add(kind="map", busy=busy, cpu_s=cpu_s,
                            peak_mib=status_kib(server.pid, "VmHWM") / 1024, **found)
            number += 1
        before = counters(server.pid)["cpu_s"]
        time.sleep(30)
        results.add(kind="idle", ms_per_s=(counters(server.pid)["cpu_s"] - before) * 1000 / 30)
    finally:
        server.kill()
        server.wait()
    results.end(args.repeats)


def client(args):
    """Prints a table for a person, and with a number of a release the raw answers."""
    address = args.url.removeprefix("http://").rstrip("/")
    browsers = [Browser(address) for _ in range(CLIENTS)]
    seq = args.seq or json.loads(browsers[0].get(STATUS)[1])["seq"]
    # One client waits, twenty of them would be a load of their own.
    seen = pages(browsers[:1], seq, args.wait)["seen"]
    found = measure_map(browsers, seq)
    found["seen"] = seen
    if args.seq:
        print(json.dumps(found))
        return
    for name in ("first", "points", "layers", "alone"):
        print(f"| {name} | {shown(found[name])} |")


# ---- Tables ----

def report(paths):
    for path in paths or sorted(OUT.glob("*.jsonl")):
        lines = [json.loads(line) for line in path.read_text().splitlines()]
        begin = lines[0]
        busy = [one["busy"] for one in lines if "busy" in one]
        print(f"\n## {path.stem}\n")
        print(f"{begin['cpu']}, {begin['threads']} threads, {begin['memory_gib']} GiB, "
              f"Linux {begin['kernel']}. Load average at the start {begin['loadavg'][0]:.1f}. "
              f"Processors busy with something else: {quantile(busy, 50):.1%}, at most "
              f"{max(busy):.1%}, {len(busy)} checks.\n")
        print("| What | n | p50 | p95 | max |\n|---|---|---|---|---|")
        row = lambda name, values, digits=1: print(f"| {name} | {shown(values, digits)} |")
        for shadow in (False, True):
            found = [one for one in lines if one["kind"] == "hour" and one["shadow"] == shadow]
            if not found:
                continue
            title = "shadow" if shadow else "off"
            row(f"{title}: fields read, s", [one["read_s"] for one in found])
            row(f"{title}: calculated, s", [one["calculated_s"] for one in found])
            row(f"{title}: from the hour to the map, s", [one["shown_s"] for one in found])
            row(f"{title}: delivered after it is ready, s", [one["delivered_s"] for one in found])
            row(f"{title}: state of the valley grows, MB", [one["kept_bytes"] / 1e6 for one in found], 2)
            evenings = [one["used"]["valley"]["cpu_s"] for one in found if one["outings"]]
            if evenings:
                row(f"{title}: valley, processor in the hour of the outings, s", evenings, 2)
                row(f"{title}: from the hour to the outings, not more than, s",
                    [one["outings_s"] for one in found if one["outings"]])
            row(f"{title}: release, MB", [one["bytes"] / 1e6 for one in found], 2)
            for name in ("valley", "edge", "map"):
                used = [one["used"][name] for one in found]
                row(f"{title}: {name}, processor, s", [one["cpu_s"] for one in used], 2)
                row(f"{title}: {name}, written, MB", [one["write_bytes"] / 1e6 for one in used], 2)
                row(f"{title}: {name}, peak of memory, MiB", [one["peak_mib"][name] for one in found])
            answers(row, found, f"{title}: ")
        found = [one for one in lines if one["kind"] == "map"]
        if found:
            answers(row, found, "")
            row("peak of memory, MiB", [one["peak_mib"] for one in found])
            row("processor, s", [one["cpu_s"] for one in found], 2)
            idle = [one["ms_per_s"] for one in lines if one["kind"] == "idle"]
            if idle:
                row("processor without requests, ms in a second", idle, 2)
        found = [one for one in lines if one["kind"] == "delivery"]
        if found:
            row("release, MB", [one["size"] / 1e6 for one in found], 2)
            row("delivered, s", [one["took_s"] for one in found])
            row("calculated for the line, s", [one["line_s"] for one in found])
            row("measured to calculated, %", [100 * one["took_s"] / one["line_s"] for one in found])
            row("on the link, MB", [one["wire_bytes"] / 1e6 for one in found], 2)
            row("without headers of TCP and IP, MB", [one["content_bytes"] / 1e6 for one in found], 2)
            row("the same, bit/s on average", [one["content_bps"] for one in found], 0)
            row("the same, bit/s in the worst 10 s", [one["fastest_bps"] for one in found], 0)
            row("edge, peak of memory, MiB", [one["edge_mib"] for one in found])
            row("connections", [one["connections"] for one in found], 0)
        equal = sum(one["kind"] == "equal" for one in lines)
        if equal:
            print(f"\nReleases that are the same with and without the shadow: {equal}.")


def answers(row, found, title):
    names = {"announced": "from the installation to the announcement, ms",
             "first": "20 pages at once, new release, first point after the state, ms",
             "states": "20 pages, state while the release is new, ms",
             "unasked": "20 clients at once, point of a release that is not announced, ms",
             "points": "20 clients, point, ms", "layers": "20 clients, layer, ms",
             "alone": "1 client, point, ms"}
    for name, text in names.items():
        if name in found[0]:
            row(f"{title}{text}", [ms for one in found for ms in one[name]])


def main():
    parser = argparse.ArgumentParser(description=__doc__,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(required=True)

    def command(name, work, repeats=False, has_parts=False):
        one = commands.add_parser(name)
        one.set_defaults(work=work)
        if repeats:
            one.add_argument("--repeats", type=int, default=30)
        if has_parts:
            one.add_argument("--part", type=int, default=1000, help="repetitions at once")
            one.add_argument("--more", action="store_true", help="go on with the last series")
        return one

    command("prepare", prepare)
    command("hours", hours, True, True)
    command("evenings", evenings, True, True)
    one = command("delivery", delivery, True)
    one.add_argument("profile", choices=PROFILES)
    one.add_argument("--release", help="directory with a manifest.json")
    one.add_argument("--plain", action="store_true", help="without compression")
    one.add_argument("--any-load", action="store_true",
                     help="the line sets the pace, so do not wait for a quiet computer")
    one.add_argument("--limit", type=float, default=3000, help="seconds")
    one = command("map", map_alone, True, True)
    one.add_argument("release", nargs="?")
    one.add_argument("--port", type=int, default=19080)
    one.add_argument("--edge", default=PROGRAMS / "weather-forecast-edge", help="another build of the map")
    one.add_argument("--name", default="map", help="of the file with the results")
    one = command("client", client)
    one.add_argument("url")
    one.add_argument("--seq", type=int)
    one.add_argument("--wait", type=float, default=0)
    command("report", lambda _: report([]))
    args = parser.parse_args()
    try:
        args.work(args)
    except Busy as error:
        print(f"stopped: {error}", file=sys.stderr)
        sys.exit(BUSY)


if __name__ == "__main__":
    main()
