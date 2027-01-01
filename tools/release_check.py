"""Installs two versions of the hut node, takes the later one back and changes the authority.

    release_check.py <directory with two archives> <CA script>, see release-check.sh
Runs the installer and both services of the archive as they are, only systemctl is replaced:
there is no systemd in the image. Everything lives in namespaces of its own.
"""

import json
import os
import shutil
import signal
import sqlite3
import subprocess
import sys
import tarfile
import time
import traceback
import urllib.request
from pathlib import Path

OPT = Path("/opt/weather-forecast")
STATE = Path("/srv/state")
TOOLS = Path("/srv/tools")
UNITS = Path("/srv/units")
SECRETS = Path("/srv/secrets")

SYSTEMCTL = r"""#!/bin/sh
# Starts the services of the units it is given, without systemd.
set -eu
run=/srv/run
mkdir -p $run
while case "$1" in -*) true;; *) false;; esac; do shift; done
verb=$1; shift
[ "$verb" = show ] && { cat "$run/$3.restarts" 2>/dev/null || echo 0; exit; }
[ "${1:-}" = --quiet ] && shift
unit=${1:-}
stop() {
    [ -f "$run/$unit" ] || return 0
    pid=$(cat "$run/$unit"); rm "$run/$unit"
    kill "$pid" 2>/dev/null || return 0
    while kill -0 "$pid" 2>/dev/null; do sleep 0.05; done
}
case $verb in
    stop) stop ;;
    reset-failed) rm -f "$run/$unit.restarts" ;;
    restart)
        stop
        command=$(sed -n 's/^ExecStart=//p' "$WEATHER_FORECAST_UNITS_DIR/$unit")
        # systemd starts them itself, they get neither the lock nor the ignored signals.
        env --default-signal=HUP,INT,TERM setsid $command >>"$run/$unit.log" 2>&1 </dev/null 9>&- &
        echo $! > "$run/$unit" ;;
    is-active) [ -f "$run/$unit" ] && kill -0 "$(cat "$run/$unit")" 2>/dev/null ;;
esac
"""


# Fails in the middle of the copy of the state, everything else is copied as usual.
CP = """#!/bin/sh
case " $* " in *" --parents "*) /bin/cp "$@"; echo 'no space left' >&2; exit 1;; esac
exec /bin/cp "$@"
"""


# The clock is not set until the test says so.
TIMEDATECTL = """#!/bin/sh
[ -f /srv/clock-is-set ] && echo yes || echo no
"""


# Leaves half of a unit, as a full disk does.
HALF = """#!/bin/sh
case " $* " in *.service*) for to; do :; done; echo '[Unit' > "$to"; exit 1;; esac
exec /bin/cp "$@"
"""

# Gives the time to do something in the middle of a switch.
SLOW = """#!/bin/sh
case " $* " in *" --parents "*) touch /srv/copying; sleep 3;; esac
exec /bin/cp "$@"
"""


def tool(name, text):
    (TOOLS / name).write_text(text)
    (TOOLS / name).chmod(0o755)


def sh(*command, ok=True):
    done = subprocess.run(command, capture_output=True, text=True)
    assert (done.returncode == 0) == ok, f"{command}: {done.returncode}\n{done.stdout}{done.stderr}"
    return done.stdout + done.stderr


def install(*command, ok=True):
    return sh("sh", str(TOOLS / "install.sh"), *command, ok=ok)


def query(name, text, place=STATE):
    base = sqlite3.connect(place / name, timeout=5)
    with base:
        found = base.execute(text).fetchall()
    base.close()
    return found


def status():
    for _ in range(100):
        try:
            with urllib.request.urlopen("http://127.0.0.1:9080/map/v1/status", timeout=2) as one:
                return json.load(one)
        except OSError:
            time.sleep(0.1)
    raise AssertionError("the map does not answer: " + log("weather-forecast-map.service"))


def log(unit):
    return Path(f"/srv/run/{unit}.log").read_text()


def calls(authority, client):
    """Whether the node lets this client in, and the client trusts the node."""
    done = subprocess.run(
        ["openssl", "s_client", "-connect", "127.0.0.1:9443", "-tls1_3", "-quiet",
         "-CAfile", SECRETS / f"{authority}.pem", "-verify_return_error",
         "-verify_hostname", "edge.test", "-servername", "edge.test",
         "-cert", SECRETS / client / "valley.pem", "-key", SECRETS / client / "valley.key"],
        input=b"GET /sync/v1/status HTTP/1.1\r\nHost: edge.test\r\nConnection: close\r\n\r\n",
        capture_output=True, timeout=20)
    return done.stdout.startswith(b"HTTP/1.1 200")


def settle(config):
    text = (config / "weather-forecast-edge.yaml").read_text()
    # As YAML allows to write it.
    text = text.replace("root: /var/lib/weather-forecast", f'root: "{STATE}"  # the card')
    text = text.replace("/run/credentials/weather-forecast-edge.service", str(SECRETS / "node"))
    text = text.replace("/etc/weather-forecast/sync-ca.pem", str(SECRETS / "node/ca.pem"))
    (config / "weather-forecast-edge.yaml").write_text(text)


def certify(side, authorities):
    """Certificates of the node signed by one side, trusted ones of all that are named."""
    node = SECRETS / "node"
    node.mkdir(exist_ok=True)
    for name in ("edge.pem", "edge.key"):
        shutil.copy(SECRETS / side / name, node / name)
    (node / "ca.pem").write_text("".join((SECRETS / f"{one}.pem").read_text() for one in authorities))
    sh("systemctl", "restart", "weather-forecast-edge.service")
    time.sleep(1)
    sh("systemctl", "is-active", "weather-forecast-edge.service")


def main():
    archives = sorted(Path(sys.argv[1]).resolve().glob("*.tar.gz"))
    authority = str(Path(sys.argv[2]).resolve())
    assert len(archives) == 2, archives
    sh("ip", "link", "set", "lo", "up")
    for place in ("/opt", "/srv"):
        sh("mount", "-t", "tmpfs", "tmpfs", place)
    for place in (STATE, TOOLS, UNITS, SECRETS):
        place.mkdir()
    tool("timedatectl", TIMEDATECTL)
    # The units get it from systemd.
    sh("mount", "-t", "tmpfs", "tmpfs", "/run")
    Path("/run/weather-forecast-clock").mkdir()
    tool("systemctl", SYSTEMCTL)
    os.environ.update(PATH=f"{TOOLS}:{os.environ['PATH']}", WEATHER_FORECAST_UNITS_DIR=str(UNITS),
                      WEATHER_FORECAST_SETTLE_S="2", WEATHER_FORECAST_SPARE_KIB="1024")
    for side in ("old", "new"):
        sh("sh", authority, str(SECRETS / side))
        shutil.copy(SECRETS / side / "test-ca.pem", SECRETS / f"{side}.pem")
    (SECRETS / "both.pem").write_text(
        (SECRETS / "old.pem").read_text() + (SECRETS / "new.pem").read_text())
    node = SECRETS / "node"
    shutil.copytree(SECRETS / "old", node)
    shutil.copy(SECRETS / "old.pem", node / "ca.pem")

    names = []
    for archive in archives:
        with tarfile.open(archive) as one:
            one.extractall("/srv/unpacked", filter="data")
        names.append(archive.name.removesuffix(".tar.gz"))
    first, second = names
    unpacked = Path("/srv/unpacked")
    # The same file as in the archives, so that a change of it needs no new ones.
    shutil.copy(Path(__file__).resolve().parent.parent / "deploy/install.sh", TOOLS)

    # A changed file is noticed, and nothing is installed.
    broken = Path("/srv/broken") / first
    shutil.copytree(unpacked / first, broken)
    with (broken / "bin/weather-forecast-edge").open("ab") as one:
        one.write(b"\0")
    assert "is damaged" in install("add", str(broken), ok=False)
    assert not (OPT / "versions").exists()

    install("add", str(unpacked / first))
    settle(OPT / "versions" / first / "config")
    install("use", first)
    assert status()["state"] == "clock_unknown"
    Path("/srv/clock-is-set").touch()
    for _ in range(100):
        if status()["state"] == "empty":
            break
        time.sleep(0.1)
    assert status()["state"] == "empty"
    # Later the kernel may forget it without the network, that changes nothing.
    Path("/srv/clock-is-set").unlink()
    # What must survive: the number of the last release and the journal with its queue.
    query("state.db", "UPDATE state SET high_water = 7")
    epoch = query("journal/journal.db", "SELECT epoch FROM journal")
    print("the first version works")

    install("add", str(unpacked / second))
    # The settings of the node went along.
    assert str(STATE) in (OPT / "versions" / second / "config/weather-forecast-edge.yaml").read_text()
    config = OPT / "versions" / second / "config/weather-forecast-edge.yaml"
    good = config.read_text()
    config.write_text(good + "unheard: 1\n")
    assert "does not accept" in install("use", second, ok=False)
    assert status()["state"] == "empty"
    config.write_text(good)

    # A program that stops at once is taken back without a word of the operator.
    binary = OPT / "versions" / second / "bin/weather-forecast-edge"
    whole = binary.read_bytes()
    binary.write_text('#!/bin/sh\n[ "$1" = check-config ]\n')
    assert f"{first} is back" in install("use", second, ok=False)
    assert status()["state"] == "empty"
    # The one that does not work is not what `back` would return to.
    assert install("show") == f"current {first}\nprevious \n"
    assert "no previous version" in install("back", ok=False)
    binary.write_bytes(whole)

    # No space for the copy of the state.
    os.environ["WEATHER_FORECAST_SPARE_KIB"] = str(1 << 40)
    assert "nothing is changed" in install("use", second, ok=False)
    os.environ["WEATHER_FORECAST_SPARE_KIB"] = "1024"
    assert f"current {first}" in install("show")
    assert status()["state"] == "empty"
    print("three bad switches have changed nothing")

    # A unit that could not be written whole is not left in its place.
    unit = OPT / "versions" / second / "units/weather-forecast-edge.service"
    usual = unit.read_text()
    unit.write_text(usual + "# another\n")
    tool("cp", HALF)
    assert f"{first} is back" in install("use", second, ok=False)
    (TOOLS / "cp").unlink()
    assert (UNITS / "weather-forecast-edge.service").read_text() == usual
    assert not list(UNITS.glob(".*"))
    assert status()["state"] == "empty"
    unit.write_text(usual)

    # Any other failure after the services were stopped starts them again.
    tool("ln", "#!/bin/sh\nexit 1\n")
    install("use", second, ok=False)
    (TOOLS / "ln").unlink()
    assert f"current {first}" in install("show")
    assert status()["state"] == "empty"

    # The connection breaks in the middle, and another one tries the same.
    tool("cp", SLOW)
    broken_off = subprocess.Popen(["sh", str(TOOLS / "install.sh"), "use", second],
                                  stdout=subprocess.DEVNULL, start_new_session=True)
    while not Path("/srv/copying").exists():
        assert broken_off.poll() is None, "the switch is over too early"
        time.sleep(0.05)
    assert "another one is at work" in install("use", second, ok=False)
    os.killpg(broken_off.pid, signal.SIGHUP)
    broken_off.wait()
    (TOOLS / "cp").unlink()
    assert status()["state"] == "empty"
    assert f"current {second}" in install("show")
    install("back")
    print("neither a failure nor a broken connection leaves the node stopped")

    # The power is lost while the new version has not shown yet that it works.
    def lose_power():
        os.environ["WEATHER_FORECAST_SETTLE_S"] = "60"
        lost = subprocess.Popen(["sh", str(TOOLS / "install.sh"), "use", second],
                                start_new_session=True)
        while "unchecked" not in install("show"):
            assert lost.poll() is None, "the switch is over too early"
            time.sleep(0.05)
        os.killpg(lost.pid, signal.SIGKILL)
        lost.wait()
        os.environ["WEATHER_FORECAST_SETTLE_S"] = "2"
        assert install("show").startswith(f"current {second}\nprevious ")

    (OPT / "previous").unlink()
    lose_power()
    install("back")
    assert install("show") == f"current {first}\nprevious \n"
    lose_power()
    # It is running, so another file takes its place.
    usual = binary.rename(binary.with_name("usual"))
    binary.write_text('#!/bin/sh\n[ "$1" = check-config ]\n')
    binary.chmod(0o755)
    assert f"{first} is back" in install("use", second, ok=False)
    usual.rename(binary)
    assert install("show") == f"current {first}\nprevious \n"
    lose_power()
    install("use", second)
    assert install("show") == f"current {second}\nprevious {first}\n"
    install("back")
    print("a switch that has lost the power is told of, checked again or taken back")

    # A power loss has left a link half way, and the old version was between two attempts
    # to start, so systemd remembers their number.
    (OPT / ".previous.new").symlink_to("versions/nothing")
    Path("/srv/run/weather-forecast-edge.service.restarts").write_text("7")
    install("use", second)
    assert (OPT / "state-before-switch").stat().st_mode & 0o77 == 0
    kept = sqlite3.connect(OPT / "state-before-switch/state.db")
    assert kept.execute("SELECT high_water FROM state").fetchall() == [(7,)]
    # The second version adds a table, as `schema.rs` allows.
    for name in ("state.db", "journal/journal.db"):
        [(version,)] = query(name, "PRAGMA user_version")
        query(name, "CREATE TABLE of_the_next_version (x INTEGER) STRICT")
        query(name, f"PRAGMA user_version = {version + 1}")
    query("state.db", "UPDATE state SET high_water = 8")
    install("back")
    assert f"current {first}\nprevious {second}" in install("show")
    assert status()["state"] == "empty"
    assert query("state.db", "SELECT high_water FROM state") == [(8,)]
    assert query("journal/journal.db", "SELECT epoch FROM journal") == epoch
    assert query("journal/journal.db", "SELECT count(*) FROM periods")[0][0] >= 3
    print("the first version goes on with the state of the second one")

    # Another area means another stream: its releases get a place of their own, and the
    # journal goes on. Nothing of the stream before it changes.
    earlier = "stream: area7-shadow-v1\n"
    good = config.read_text()
    assert good.count(earlier) == 1
    config.write_text(good.replace(earlier, "stream: later-area-v1\n"))
    # Without the name of the stream before it nothing starts, and nothing is begun anew.
    assert f"{first} is back" in install("use", second, ok=False)
    assert status()["stream"] == "area7-shadow-v1" and not (STATE / "channels").exists()
    config.write_text(good.replace(earlier, "stream: later-area-v1\nstate_stream: area7-shadow-v1\n"))
    install("use", second)
    later = STATE / "channels/later-area-v1"
    assert (status()["stream"], status()["state"]) == ("later-area-v1", "empty")
    assert query("state.db", "SELECT high_water FROM state", later) == [(0,)]
    query("state.db", "UPDATE state SET high_water = 3", later)
    install("back")
    assert status()["stream"] == "area7-shadow-v1"
    # The copy before a switch has the databases of both streams, and they are whole.
    for place, number in ((".", 8), ("channels/later-area-v1", 3)):
        for top in (STATE, OPT / "state-before-switch"):
            assert query("state.db", "SELECT high_water FROM state", top / place) == [(number,)]
            assert query("state.db", "PRAGMA integrity_check", top / place) == [("ok",)]
    install("use", second)
    assert status()["stream"] == "later-area-v1"
    assert query("state.db", "SELECT high_water FROM state", later) == [(3,)]
    assert query("journal/journal.db", "SELECT epoch FROM journal") == epoch
    install("back")
    config.write_text(good)
    print("another stream begins beside the first one and both keep their numbers")

    # A copy that breaks off must not take the place of the whole one.
    tool("cp", CP)
    assert "nothing is changed" in install("use", second, ok=False)
    (TOOLS / "cp").unlink()
    kept = sqlite3.connect(OPT / "state-before-switch/state.db")
    assert kept.execute("SELECT high_water FROM state").fetchall() == [(8,)]
    assert not (OPT / ".state").exists()
    assert f"current {first}" in install("show")
    assert status()["state"] == "empty"
    print("an unfinished copy of the state changes nothing")

    assert calls("old", "old") and not calls("old", "new")
    certify("old", ["old", "new"])
    assert calls("old", "old") and calls("old", "new")
    certify("new", ["old", "new"])
    assert calls("both", "old") and calls("new", "new") and not calls("old", "old")
    certify("new", ["new"])
    assert calls("new", "new") and not calls("new", "old")
    print("the authority is changed without a break")
    for unit in ("weather-forecast-clock.service", "weather-forecast-edge.service", "weather-forecast-map.service"):
        sh("systemctl", "stop", unit)
        assert "panicked" not in log(unit)


try:
    main()
except AssertionError as error:
    traceback.print_exc()
    # In the words of cargo, for `breakages.py`.
    place = [one for one in traceback.extract_tb(error.__traceback__) if one.name == "main"][-1]
    print(f"test release_check::line_{place.lineno} ... FAILED")
    sys.exit(1)
