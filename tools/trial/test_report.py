"""Tests of the report on an invented week: a trial that passes, and what spoils it.

    python3 -B tools/trial/test_report.py
"""

import csv
import itertools
import json
import sqlite3
import sys
import tempfile
import unittest
import unittest.mock
from datetime import datetime, timedelta, timezone
from pathlib import Path

sys.path.insert(0, str(Path(__file__).parent))
import report  # noqa: E402

START = datetime(2027, 1, 10, tzinfo=timezone.utc)
HOUR = timedelta(hours=1)
SECOND = timedelta(seconds=1)
HOURS = 7 * 24 + 1
EDGE, MAP = report.SERVICES
OLD, NEW = "weather-forecast-edge-1.0.0-aarch64", "weather-forecast-edge-1.1.0-aarch64"
EPOCH = "5" * 32
CURSORS = itertools.count()
BOOT, NEXT_BOOT = "a" * 32, "b" * 32
HEAD, VALLEY_HEAD = (
    ("utc" + (Path(__file__).parent / name).read_text().split("echo 'utc")[1].split("'")[0]).split(",")
    for name in ("watch.sh", "watch-valley.sh"))
WEEK, KILLS, LOST_RELEASE, LOST_EVENT, NUMBERS, ROLLBACK, VALLEY_ROLLBACK, NEIGHBOURS = (
    "Прошло 7 суток", "Сделаны три аварийные", "Нет потерянного подтверждённого", "Нет потерянного наблюдения",
    "Ни один номер", "Откат хижины", "Откат долины", "Прежние службы",
)
MEMORY, TIME, DAMAGE, LONG_STOP, CLOCK, T1, W1 = (
    "Повод прервать: соседним", "Повод прервать: карта", "Повод прервать: повреждена",
    "Остановка узла больше часа", "Часы:", "Тень T1", "Тень W1",
)
WANTED = {
    WEEK: "да", KILLS: "да", LOST_RELEASE: "да", LOST_EVENT: "да", NUMBERS: "да", ROLLBACK: "да",
    VALLEY_ROLLBACK: "да", NEIGHBOURS: "да",
    MEMORY: "нет", TIME: "нет", DAMAGE: "нет", LONG_STOP: "нет", CLOCK: "да", T1: "да", W1: "да",
}


def iso(time):
    return time.strftime("%Y-%m-%dT%H:%M:%S.%f000Z")


class Trial:
    """The state of both nodes up to some hour, to be spoilt before it is written down."""

    def __init__(self):
        self.rows = [self.row(hour) for hour in range(HOURS)]
        self.events = []
        self.event(START, event="closed", cutoff=iso(START - HOUR), snapshot="s")
        for hour in range(HOURS):
            at = START + hour * HOUR
            self.event(at + SECOND, event="closed", cutoff=iso(at), snapshot="s")
            self.event(at + 7 * SECOND, event="released", stream="trial", seq=hour + 1, manifest="m", cutoff=iso(at))
            self.event(at + 100 * SECOND, event="confirmed", stream="trial", seq=hour + 1, recipient="hut")
        self.valley = [(START, "valley: temperature evaluation is in shadow, experiment t"),
                       (START, "valley: window evaluation is in shadow, experiment w")]
        for day, sources in ((0, "new"), (5.25, "old"), (5.3, "new")):
            self.start_valley(START + timedelta(days=day), sources)
        self.valley += [(START + timedelta(hours=hour, seconds=100), f"courier: release {hour + 1} is delivered, "
                         f"attempts {3 if hour == 7 else 1}, blocks sent again {2 if hour == 7 else 0}")
                        for hour in range(HOURS)]
        self.valley += [(START + hour * HOUR, f"valley: cutoff {iso(START + hour * HOUR)} closed") for hour in range(HOURS)]
        self.journal = []
        # When the machine was switched on.
        self.began = {NEXT_BOOT: START + timedelta(days=6, hours=2, minutes=49)}
        self.start(START, NEW)
        # Killed at rest, while a release comes, and again at rest.
        self.kill(START + timedelta(days=2, minutes=30))
        self.say(START + timedelta(days=4, seconds=20), "sync: release 97 is announced")
        self.kill(START + timedelta(days=4, seconds=40))
        self.say(START + timedelta(days=4, seconds=60), "sync: release 97 is continued, 9 blocks are missing")
        self.say(START + timedelta(days=4, seconds=90), "sync: release 97 is active")
        self.kill(START + timedelta(days=6, minutes=30))
        self.say(START + timedelta(days=3, minutes=30), "edge: time is unknown: clock has not been set")
        self.say(START + timedelta(days=3, minutes=40), "edge: clock is trusted again at 2027-01-13T00:40:00Z")
        for day, version in ((1, NEW), (5, OLD), (5.1, NEW)):
            self.start(START + timedelta(days=day, minutes=20), version, stopped=True)
        # Every measurement is there: 3 a minute would only make the tests slow.
        self.samples = [(number, START + number * timedelta(minutes=2)) for number in range(1, HOURS * 30 - 30)]
        self.losses, self.epochs = [], [EPOCH]
        self.high_water = {"hut": HOURS, "valley": HOURS}
        self.confirmed = len(self.samples)
        self.candidates = range(HOURS)
        self.evenings = [(START + timedelta(days=day, hours=12), None) for day in range(7)]
        self.services = {"ssh.service": ("active", 0), "nginx.service": ("active", 1)}
        self.kernel = ""
        # Number of the last release of the later stream of a node, when it has one.
        self.later = {}
        self.packages = []
        self.boots = f"  0 {BOOT} Sat 2027-01-09 06:00:00 +06—Sun 2027-01-17 06:30:00 +06\n"
        self.integrity = "ok"

    @staticmethod
    def row(hour, **changes):
        at = START + hour * HOUR + timedelta(minutes=5)
        told = dict.fromkeys(HEAD, "0") | {
            "utc": at.strftime("%Y-%m-%dT%H:%M:%SZ"), "boot": BOOT[:8], "synced": "yes", "state": "fresh",
            "seq": str(hour + 1), "edge_rss_kib": "9000", "edge_peak_kib": "10240", "map_rss_kib": "40000",
            "map_peak_kib": "51200", "available_kib": "3000000", "state_kib": str(20480 + hour * 1024),
            "free_kib": str(10**8 - hour * 1024), "stream": "trial",
        }
        return told | changes

    def start_valley(self, at, sources=None):
        self.valley.append((at, f"valley: started at {iso(at)}"))
        if sources:
            self.valley.append((at + SECOND / 1000, f"valley: version 0.1.0, sources {sources}"))
        self.valley.sort()

    def event(self, at, **contents):
        self.events.append((at, contents))

    def entry(self, at, unit, text, boot=BOOT, version=None, shown=None):
        began = self.began.get(boot, START - timedelta(days=1))
        exe = f"/opt/weather-forecast/versions/{version}/bin/weather-forecast-edge" if version else "/usr/lib/systemd/systemd"
        self.journal.append((at, {
            "__CURSOR": f"{next(CURSORS)}", "__REALTIME_TIMESTAMP": str(round((shown or at).timestamp() * 1e6)),
            "__MONOTONIC_TIMESTAMP": str(round((at - began).total_seconds() * 1e6)), "_BOOT_ID": boot,
            "MESSAGE": text, "_EXE": exe, **({"_SYSTEMD_UNIT": unit} if version else {"UNIT": unit}),
        }))

    def say(self, at, text, version=NEW, **more):
        self.entry(at, EDGE, text, version=version, **more)

    def start(self, at, version, stopped=False, **more):
        if stopped:
            for unit in (EDGE, MAP):
                self.entry(at - 5 * SECOND, unit, "Stopped Ala-Archa hut node.", **more)
        for unit in (EDGE, MAP):
            self.entry(at, unit, "Started Ala-Archa hut node.", **more)
        self.say(at + SECOND, "edge: release 1 of 2027-01-10T00:00:00Z is active" if at == START else "ready",
                 version, **more)
        self.say(at + SECOND, "ready", version, **more)

    def kill(self, at):
        for unit in (EDGE, MAP):
            self.entry(at, unit, f"{unit}: Main process exited, code=killed, status=9/KILL")
            self.entry(at + 5 * SECOND, unit, "Started Ala-Archa hut node.")

    def write(self, place, hours=HOURS):
        """Only what was there after so many hours."""
        end = START + (hours - 1) * HOUR + timedelta(minutes=30)
        for node in ("hut", "valley"):
            (place / node).mkdir(parents=True)
            text = {"ended": end.isoformat(), "journal.jsonl lines": 5}
            (place / node / "node.json").write_text(json.dumps(text))
        with open(place / "hut/watch.csv", "w", newline="") as file:
            out = csv.DictWriter(file, HEAD, lineterminator="\n")
            out.writeheader()
            out.writerows(one for one in self.rows if report.moment(one["utc"]) <= end)
        with open(place / "valley/watch.csv", "w", newline="") as file:
            out = csv.DictWriter(file, VALLEY_HEAD, lineterminator="\n")
            out.writeheader()
            for hour in range(hours):
                told = dict.fromkeys(VALLEY_HEAD, "0") | {"utc": self.row(hour)["utc"], "state_kib": str(hour * 2048)}
                out.writerow(told | {"peak_kib": "307200"})
        journal = sorted((one for one in self.journal if one[0] <= end), key=lambda one: one[0])
        (place / "hut/journal.jsonl").write_text("".join(json.dumps(one) + "\n" for _, one in journal))
        (place / "hut/kernel.jsonl").write_text(self.kernel)
        (place / "hut/packages.json").write_text(json.dumps(self.packages))
        (place / "hut/boots.txt").write_text(self.boots)
        (place / "hut/services.txt").write_text("\n\n".join(
            f"NRestarts={count}\nId={name}\nActiveState={state}\nUnitFileState=enabled"
            for name, (state, count) in self.services.items()))
        lines = [f"{iso(at)} {text}\n" for at, text in self.valley if at <= end]
        (place / "valley/weather-forecast-valley.log").write_text("".join(lines))
        (place / "valley/containers.json").write_text("[]")
        (place / "integrity.csv").write_text(f"database,result\nhut/state.db,{self.integrity}\n")
        kept = [one for one in self.samples if one[1] <= end]
        confirmed = min(self.confirmed, kept[-1][0])
        self.base(place / "hut/state.db", "state (high_water)", [(min(self.high_water["hut"], hours),)])
        self.base(place / "hut/journal.db", "journal (epoch, last, confirmed)", [(self.epochs[-1], kept[-1][0] + 2, confirmed)])
        self.base(place / "hut/journal.db", "losses (first, last)", [])
        self.base(place / "valley/state.db", "state (high_water)", [(min(self.high_water["valley"], hours),)])
        for node, (since, top) in self.later.items():
            if since < hours:
                self.base(place / node / "state@later.db", "state (high_water)", [(min(top, hours - since),)])
        events = [(json.dumps(told), iso(at)) for at, told in self.events if at <= end]
        self.base(place / "valley/events.db", "events (number INTEGER PRIMARY KEY, contents, registered_at)",
                  [(number, *one) for number, one in enumerate(events, 1)])
        name = place / "valley/observations.db"
        self.base(name, "events (epoch, id, source, key, observed_at, observed_s, qc)",
                  [(EPOCH, number, "hut", "t", iso(at), at.timestamp(), "ok") for number, at in kept])
        self.base(name, "epochs (id, epoch, through)",
                  [(at, one, kept[-1][0] if one == EPOCH else 0) for at, one in enumerate(self.epochs)])
        self.base(name, "losses (epoch, first, last)", self.losses)
        self.base(name, "conflicts (epoch, id)", [])
        cutoffs = [START + hour * HOUR for hour in self.candidates if hour < hours]
        self.base(place / "valley/forecasts.db", "forecasts (id, cutoff_s, variant, frozen_at)",
                  [(number, at.timestamp(), "trio", iso(at + 10 * SECOND)) for number, at in enumerate(cutoffs)])
        self.base(place / "valley/forecasts.db", "hours (forecast, missing)", [(0, "no_model"), (0, None)])
        self.base(place / "valley/outings.db", "entries (number INTEGER PRIMARY KEY, cutoff_s, contents, frozen_at)", [
            (None, at.timestamp(), json.dumps({"evening": {"basis": {"Err": why} if why else {"Ok": {}}}}), iso(at + 9 * SECOND))
            for at, why in self.evenings if at <= end])

    @staticmethod
    def base(path, table, rows):
        base = sqlite3.connect(path)
        base.execute(f"CREATE TABLE {table}")
        if rows:
            base.executemany(f"INSERT INTO {table.split()[0]} VALUES ({','.join('?' * len(rows[0]))})", rows)
        base.commit()
        base.close()


class Reports(unittest.TestCase):
    def setUp(self):
        kept = tempfile.TemporaryDirectory()
        self.addCleanup(kept.cleanup)
        self.top = Path(kept.name)
        self.trial = Trial()

    def report(self, spoil=lambda _: None):
        """The first collection, one after each time the services were killed, and the last."""
        places = [self.top / name for name in "1234"]
        for place, hours in zip(places, (2, 60, 110, HOURS)):
            if not place.exists():
                self.trial.write(place, hours)
        spoil(places[-1])
        found = report.Report(START, places)
        self.text = found.write()
        return {what: (answer, why) for what, answer, why in found.decisions}

    def check(self, decisions, **changes):
        """All the answers are those of the good week, but for the changes."""
        wanted = WANTED | {globals()[name]: answer for name, answer in changes.items()}
        got = {name: next(one for what, one in decisions.items() if what.startswith(name)) for name in wanted}
        self.assertEqual({name: answer for name, (answer, _) in got.items()}, wanted, got)
        self.assertEqual(len(decisions), len(wanted))

    def test_whole_week_is_accepted(self):
        self.check(self.report())
        self.assertIn("Часов: 169. Без нового выпуска: 0 (нет).", self.text)
        self.assertIn("сделано 3, из них во время приёма выпуска 1", self.text)
        self.assertIn(f"{NEW} (10.01 00:00) → {OLD} (15.01 00:20) → {NEW} (15.01 02:44)", self.text)
        self.assertIn("Состояние хижины: +24.0 МиБ в сутки", self.text)
        self.assertIn("Состояние долины: +48.0 МиБ в сутки", self.text)
        self.assertIn("Версии: 0.1.0-new (10.01 00:00) → 0.1.0-old (15.01 06:00) → 0.1.0-new (15.01 07:12).", self.text)
        self.assertIn("счётом попыток 169, повторных попыток 2, повторно переданных блоков 2. Больше всего "
                      "попыток на один выпуск 3.", self.text)
        self.assertIn("медиана 93 с", self.text)
        self.assertIn("Долина:\n\nнет\n", self.text)
        self.assertNotIn("Чего не хватает", self.text)

    def test_one_collection_tells_nothing_of_numbers_and_neighbours(self):
        self.trial.write(self.top / "4")
        found = report.Report(START, [self.top / "4"])
        found.write()
        self.check({what: (answer, why) for what, answer, why in found.decisions},
                   NUMBERS="данных нет", NEIGHBOURS="данных нет")

    def test_kill_without_a_collection_after_it_tells_nothing_of_numbers(self):
        self.trial.write(self.top / "1", 2)
        self.trial.write(self.top / "4")
        found = report.Report(START, [self.top / "1", self.top / "4"])
        found.write()
        self.check({what: (answer, why) for what, answer, why in found.decisions}, NUMBERS="данных нет")

    def test_late_first_collection_tells_nothing_of_the_neighbours(self):
        for name, hours in (("1", 40), ("2", 60), ("3", 110)):
            self.trial.write(self.top / name, hours)
        self.check(self.report(), NEIGHBOURS="данных нет")

    def test_restart_of_the_machine_does_not_end_the_week(self):
        """The clock is four hours behind until it is set, and the last line of the services
        is older than the end of the machine."""
        at = START + timedelta(days=6, hours=2, minutes=50)
        late = [one for one in self.trial.journal if one[0] > at]
        self.trial.journal = [one for one in self.trial.journal if one[0] <= at]
        behind = at - 4 * HOUR
        for unit in (EDGE, MAP):
            self.trial.entry(at, unit, "Started Ala-Archa hut node.", boot=NEXT_BOOT, shown=behind)
        self.trial.say(at + 60 * SECOND, "ready", boot=NEXT_BOOT)
        self.assertEqual(late, [])
        self.trial.boots = f" -1 {BOOT} Sat 2027-01-09 06:00:00 +06—Sat 2027-01-16 08:20:00 +06\n"
        self.check(self.report())
        self.assertIn(f"| 16.01 02:50 | {NEXT_BOOT[:8]} | {EDGE} | машина включилась заново |", self.text)
        self.assertIn("запущена, машина была выключена 29 мин 00 с", self.text)
        self.assertIn("ещё 29 мин 00 с машина была выключена", self.text)

        # Without the end of the boot only the last line of the service is known.
        self.check(self.report(lambda place: (place / "hut/boots.txt").write_text("")), WEEK="нет")

    def lose_power(self, out, short_boot):
        """Four hours without power at night, and the machine starts for a minute in between.
        Both times the clock begins with the same wrong time, so the lines are mixed."""
        trial, back = self.trial, out + 4 * HOUR
        trial.journal = [one for one in trial.journal if one[0] < out]
        trial.rows = [one for one in trial.rows if not out < report.moment(one["utc"]) < back]
        trial.began = {short_boot: back - 30 * timedelta(minutes=1), NEXT_BOOT: back}
        for boot, at in trial.began.items():
            for unit in (EDGE, MAP):
                trial.entry(at + 40 * SECOND, unit, "Started Ala-Archa hut node.", boot=boot, shown=out)
            trial.say(at + 42 * SECOND, "ready", boot=boot, shown=out)
            trial.say(at + 60 * SECOND, "edge: clock is trusted again at 2027-01-16T00:00:00Z", boot=boot)
        trial.journal.sort(key=lambda one: int(one[1]["__REALTIME_TIMESTAMP"]))
        # Written in the order of the journal, not of the true time.
        trial.journal = [(out, one) for _, one in trial.journal]
        trial.boots = (f" -2 {BOOT} Sat 2027-01-09 06:00:00 +06—{(out + 6 * HOUR):%a %Y-%m-%d %H:%M:%S} +06\n"
                       f" -1 {short_boot} {(back + 5.5 * HOUR):%a %Y-%m-%d %H:%M:%S} +06—"
                       f"{(back + 5.5 * HOUR + 60 * SECOND):%a %Y-%m-%d %H:%M:%S} +06\n")

    def test_night_without_power_only_makes_the_term_longer(self):
        self.lose_power(START + timedelta(days=6, hours=18), "c" * 32)
        decisions = self.report()
        self.check(decisions, WEEK="нет")
        self.assertIn("Машина была выключена: 2 раз, всего 4.0 ч", self.text)
        self.assertEqual(self.text.count("машина включилась заново"), 4)
        self.assertNotIn("больше не запускалась", self.text)
        self.assertNotIn("не работала -", self.text)
        self.assertRegex(self.text, r"6\.\d сут работы с 10\.01 00:0")

        # The hours without records are explained by the power, they are no hole.
        with unittest.mock.patch.object(report, "WEEK", timedelta(days=6.5)):
            self.check(self.report())

    def test_service_that_stays_down_after_the_power_is_back_begins_the_week_again(self):
        at = START + timedelta(days=6, hours=2, minutes=50)
        self.trial.boots = f" -1 {BOOT} Sat 2027-01-09 06:00:00 +06—Sat 2027-01-16 08:20:00 +06\n"
        for unit in (EDGE, MAP):
            self.trial.entry(at + 2 * HOUR, unit, "Started Ala-Archa hut node.", boot=NEXT_BOOT)
        self.check(self.report(), WEEK="нет", LONG_STOP="да")

    def test_shadow_that_was_told_before_the_term_is_known(self):
        self.trial.valley = [(at - 2 * HOUR if "evaluation is in" in text else at, text) for at, text in self.trial.valley]
        self.check(self.report())

    def test_long_stop_begins_the_week_again(self):
        at = START + timedelta(days=3, hours=5)
        for unit in (EDGE, MAP):
            self.trial.entry(at, unit, "Stopped Ala-Archa hut node.")
            self.trial.entry(at + 61 * timedelta(minutes=1), unit, "Started Ala-Archa hut node.")
        decisions = self.report()
        self.check(decisions, WEEK="нет", LONG_STOP="да")
        self.assertIn("с 13.01 06:01", self.text)

    def test_running_build_needs_no_start_in_the_term(self):
        self.trial.journal = [one for one in self.trial.journal if one[0] > START + HOUR]
        self.trial.say(START + 65 * SECOND, "sync: release 1 is active")
        self.check(self.report())

    def test_new_build_begins_the_week_again(self):
        self.trial.start(START + timedelta(days=5.5), "weather-forecast-edge-1.2.0-aarch64", stopped=True)
        self.check(self.report(), WEEK="нет")
        self.assertIn("с 15.01 12:00", self.text)

    def packaged(self, *setups):
        """The node comes from the package: its path is always the same. Set up so many days later."""
        for _, entry in self.trial.journal:
            if "/versions/" in entry["_EXE"]:
                entry["_EXE"] = "/usr/bin/weather-forecast-edge"
        self.trial.packages = [
            {"utc": (START + timedelta(days=day, minutes=20, seconds=-2)).strftime("%Y-%m-%dT%H:%M:%SZ"), "version": one}
            for day, one in setups]

    def test_versions_of_the_package_are_known_by_the_time(self):
        self.packaged((-1, "1.1.0"), (5, "1.0.0"), (5.1, "1.1.0"))
        self.check(self.report())
        self.assertIn("1.1.0 (10.01 00:00) → 1.0.0 (15.01 00:20) → 1.1.0 (15.01 02:44)", self.text)

    def test_newer_package_begins_the_week_again(self):
        self.packaged((-1, "1.1.0"), (5, "1.2.0"))
        self.check(self.report(), WEEK="нет", ROLLBACK="нет")

    def test_package_without_a_record_has_no_version(self):
        self.packaged()
        self.check(self.report(), ROLLBACK="данных нет")

    def test_rollback_that_was_left_begins_the_week_again(self):
        back = START + timedelta(days=5.05)
        self.trial.journal = [one for one in self.trial.journal
                              if one[0] < back or "1.1.0" not in one[1]["_EXE"] and "Stopped" not in one[1]["MESSAGE"]]
        self.check(self.report(), WEEK="нет", ROLLBACK="нет")

    def test_stopped_server_begins_the_week_again(self):
        gone = [START + timedelta(days=1, hours=hour) for hour in (3, 4)]
        self.trial.valley = [one for one in self.trial.valley if not min(gone) <= one[0] < max(gone) + HOUR / 2]
        self.trial.start_valley(START + timedelta(days=1, hours=4, minutes=30), "new")
        self.check(self.report(), WEEK="нет", LONG_STOP="да")

    def test_missed_hour_is_shown_with_the_age_of_the_release(self):
        hour = START + 50 * HOUR
        self.trial.events = [one for one in self.trial.events if not hour <= one[0] < hour + HOUR]
        self.trial.event(hour + SECOND, event="missed", cutoff=iso(hour))
        self.trial.events.sort(key=lambda one: one[0])
        self.trial.rows[50] = Trial.row(50, seq="50", state="aging")
        self.trial.candidates = [one for one in range(HOURS) if one != 50]
        self.check(self.report())
        self.assertIn("Без нового выпуска: 1 (12.01 02:00)", self.text)
        self.assertIn("| 12.01 02:00 | **нет** | missed | — | **нет** | 65 мин 00 с, aging |", self.text)

    def test_number_that_goes_back_on_the_map_is_seen(self):
        self.trial.rows[90] = Trial.row(90, seq="80")
        self.check(self.report(), LOST_RELEASE="нет", NUMBERS="нет", ROLLBACK="нет", VALLEY_ROLLBACK="нет")
        self.assertIn("**уменьшился** `seq` на карте: 90 (13.01 17:05), затем 80 (13.01 18:05)", self.text)

    def change_stream(self, hour):
        """From this hour on both nodes have another stream, its numbers begin with one."""
        at = START + hour * HOUR
        for since, told in self.trial.events:
            if since >= at and "stream" in told:
                told.update(stream="later", seq=told["seq"] - hour)
        for number in range(hour, HOURS):
            self.trial.rows[number] = Trial.row(number, seq=str(number - hour + 1), stream="later")
        self.trial.say(at + 10 * SECOND, "edge: started at 2027-01-13T00:00:10Z")
        self.trial.say(at + 11 * SECOND, "edge: stream later")
        self.trial.say(at + 90 * SECOND, "sync: release 1 is active")
        self.trial.later = {node: (hour, HOURS) for node in ("hut", "valley")}
        # The stream before it stays as it was.
        self.trial.high_water = {"hut": hour, "valley": hour}

    def test_later_stream_has_numbers_of_its_own(self):
        self.change_stream(50)
        found = self.report()
        self.assertNotIn("**уменьшился**", self.text)
        self.assertIn("| high_water хижины | 2, 50, 50, 50 |", self.text)
        self.assertIn("| high_water хижины, канал later | 10, 60, 119 |", self.text)
        self.assertIn("| high_water долины, канал later | 10, 60, 119 |", self.text)
        self.assertEqual({found[one][0] for one in found if one.startswith("Ни один номер")}, {"да"})
        self.assertEqual({found[one][0] for one in found if one.startswith(LOST_RELEASE)}, {"да"})
        # The table is that of the later stream, the map has shown the earlier one before it.
        self.assertIn("канал trial, fresh", self.text)
        self.assertNotIn("канал later, fresh", self.text)

    def test_number_of_the_earlier_stream_that_goes_back_is_seen(self):
        self.change_stream(50)
        for name, hours in (("1", 2), ("2", 60)):
            self.trial.write(self.top / name, hours)
        self.trial.high_water["hut"] = 40
        found = self.report()
        self.assertIn("**уменьшился** high_water хижины: 50 (сбор 2), затем 40 (сбор 3)", self.text)
        self.assertEqual({found[one][0] for one in found if one.startswith("Ни один номер")}, {"нет"})

    def test_hourly_rows_without_the_stream_go_on(self):
        def spoil(place):
            path = place / "hut/watch.csv"
            head, *rows = path.read_text().splitlines()
            self.assertTrue(head.endswith(",stream"))
            rows = [row if number > 90 else row.rpartition(",")[0] for number, row in enumerate(rows)]
            path.write_text("\n".join([head.removesuffix(",stream"), *rows]) + "\n")

        self.check(self.report(spoil))
        self.assertNotIn("не читается", self.text)

    def test_number_that_goes_back_between_the_collections_is_seen(self):
        self.trial.high_water["hut"] = 100
        self.trial.write(self.top / "3", 110)
        self.trial.high_water["hut"] = 40
        self.trial.write(self.top / "4")
        self.check(self.report(), NUMBERS="нет")
        self.assertIn("**уменьшился** high_water хижины: 100 (сбор 3), затем 40 (сбор 4)", self.text)

    def test_lost_observations_are_seen(self):
        del self.trial.samples[1000]
        self.check(self.report(), LOST_EVENT="нет", ROLLBACK="нет", VALLEY_ROLLBACK="нет")

    def test_told_loss_is_a_loss_too(self):
        self.trial.samples = [one for one in self.trial.samples if one[0] != 1001]
        self.trial.losses = [(EPOCH, 1001, 1001)]
        self.trial.epochs = [EPOCH]
        self.check(self.report(), LOST_EVENT="нет", ROLLBACK="нет", VALLEY_ROLLBACK="нет")
        self.assertIn("потеряны номера 1001–1001", self.text)

    def test_new_journal_is_a_loss(self):
        self.trial.epochs = [EPOCH, "6" * 32]
        self.trial.confirmed = 0
        self.check(self.report(), LOST_EVENT="нет", ROLLBACK="нет", VALLEY_ROLLBACK="нет")

    def test_other_reasons(self):
        self.trial.rows[60] = Trial.row(60, map_peak_kib=str(600 * 1024))
        self.trial.rows[61] = Trial.row(61, synced="no")
        self.trial.integrity = "row 5 missing from index"
        self.trial.evenings[2] = (self.trial.evenings[2][0], "no fields of the run")
        self.trial.candidates = range(HOURS - 1)
        self.trial.write(self.top / "1", 2)
        self.trial.services["nginx.service"] = ("failed", 5)
        self.check(self.report(), MEMORY="да", TIME="да", DAMAGE="да", NEIGHBOURS="нет", T1="нет", W1="нет")
        self.assertIn("no fields of the run", self.text)

    def test_nothing_done_is_not_accepted(self):
        self.trial.journal = []
        self.trial.start(START, NEW)
        self.trial.valley = [one for one in self.trial.valley if "evaluation" not in one[1]]
        self.check(self.report(), KILLS="нет", ROLLBACK="нет", CLOCK="нет", T1="нет", W1="нет", NUMBERS="да")

    def test_new_build_of_the_valley_begins_the_week_again(self):
        self.trial.start_valley(START + timedelta(days=6), "newer")
        self.check(self.report(), WEEK="нет")
        self.assertIn("с 16.01 00:00", self.text)

    def test_build_that_ran_before_the_term_is_known(self):
        self.trial.valley = [one for one in self.trial.valley
                             if one[0] > START + SECOND or "version" not in one[1] and "started" not in one[1]]
        self.trial.start_valley(START - 30 * HOUR, "new")
        self.check(self.report())

        # Once its start is not in the log any more, only the second start is known.
        self.trial.valley = [one for one in self.trial.valley if one[0] >= START]
        self.trial.write(self.top / "5")
        found = report.Report(START, [self.top / "5"])
        found.write()
        self.assertIn("сборка не названа (10.01 00:00) → 0.1.0-old", "\n".join(found.lines))
        self.assertEqual(found.decisions[0][1], "нет")

    def test_unnamed_build_of_the_valley_is_not_known(self):
        self.trial.valley = [one for one in self.trial.valley if "version" not in one[1]]
        self.check(self.report(), WEEK="данных нет", VALLEY_ROLLBACK="нет")

    def test_deliveries_without_numbers_are_told(self):
        self.trial.valley = [(at, text.split(", attempts")[0] if at < START + 3 * HOUR else text)
                             for at, text in self.trial.valley]
        self.check(self.report())
        self.assertIn("Число повторов у 3 выпусков: **данных нет**", self.text)

    def test_two_kills_are_not_enough(self):
        last = START + timedelta(days=6)
        self.trial.journal = [one for one in self.trial.journal if one[0] < last]
        self.check(self.report(), KILLS="нет")

    def test_week_without_hourly_rows_is_not_known(self):
        unknown = dict.fromkeys(("WEEK", "LOST_RELEASE", "NUMBERS", "MEMORY", "TIME"), "данных нет")
        self.check(self.report(lambda place: (place / "hut/watch.csv").write_bytes(b"")), **unknown)

    def test_breaks_of_the_link_are_shown(self):
        for hour, text in ((5, "delivery is delayed: no connection: timed out"), (6, "the node answers again"),
                           (30, "the node answers again, failed attempts 4"),
                           (160, "delivery is delayed: no connection: refused")):
            self.trial.valley.append((START + hour * HOUR, f"courier: {text}"))
        self.trial.valley.sort()
        self.check(self.report())
        self.assertIn("Неудачных обращений за перерывы связи: 4, счёт есть у 1.", self.text)
        self.assertIn("Перерывов связи: 2.\n  - с 10.01 05:00, 60 мин 00 с\n  - с 16.01 16:00, не закончился", self.text)

    def test_errors_are_shown_once_with_their_count(self):
        for hour in (3, 30):
            self.trial.valley.append((START + hour * HOUR, f"loading: gfs025: broken file {hour} of 2027-01-10T00:00:00Z"))
        self.trial.valley.sort()
        self.report()
        self.assertIn("| 2 | 10.01 03:00 | `loading: gfsN: broken file N of <время>` |", self.text)

    def test_empty_files_are_not_known(self):
        def spoil(place):
            for name in ("hut/watch.csv", "hut/journal.jsonl", "hut/services.txt", "valley/events.db", "integrity.csv"):
                (place / name).write_bytes(b"")
            for name in "123":
                (self.top / name / "integrity.csv").write_bytes(b"")
                (self.top / name / "hut/journal.jsonl").write_bytes(b"")

        unknown = dict.fromkeys((
            "WEEK", "KILLS", "LOST_RELEASE", "NUMBERS", "ROLLBACK", "NEIGHBOURS", "MEMORY", "TIME", "DAMAGE",
            "LONG_STOP", "CLOCK"), "данных нет")
        self.check(self.report(spoil), **unknown, T1="нет", W1="нет")
        self.assertIn("watch.csv: файл пуст", self.text)

    def test_absent_nodes_are_not_known(self):
        (self.top / "empty").mkdir()
        found = report.Report(START, [self.top / "empty"])
        found.write()
        self.assertEqual({answer for _, answer, _ in found.decisions}, {"данных нет"})

    def test_cut_last_lines_do_not_count(self):
        def spoil(place):
            for name in ("hut/watch.csv", "hut/journal.jsonl", "valley/weather-forecast-valley.log"):
                path = place / name
                last = path.read_text().splitlines()[-1]
                path.write_text(path.read_text() + last[:9])

        self.check(self.report(spoil))
        self.assertEqual(self.text.count("последняя строка оборвана"), 3)

    def test_row_cut_in_its_last_number_does_not_count(self):
        def spoil(place):
            path = place / "hut/watch.csv"
            path.write_text(path.read_text().rstrip("\n"))

        self.report(spoil)
        self.assertEqual(self.text.count("последняя строка оборвана"), 1)


if __name__ == "__main__":
    unittest.main()
