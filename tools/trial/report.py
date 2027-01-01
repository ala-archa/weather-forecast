"""Report on the trial of step 66 out of what collect.sh has brought.

    report.py <start, 2026-12-31T17:18:00Z> <new report.md> <collection>...

The collections go from the first to the last one. Numbers that could have gone back for a
while are only seen between them. What is not known is told as not known, never as passed.
No measurement gets into the report.
"""

import csv
import io
import json
import re
import sqlite3
import sys
from collections import Counter, defaultdict
from datetime import datetime, timedelta, timezone
from pathlib import Path

YES, NO, UNKNOWN = "да", "нет", "данных нет"
HOUR = timedelta(hours=1)
WEEK = timedelta(days=7)
# As in the store: a forecast that was fixed later does not count.
IN_TIME = timedelta(seconds=480)
# The hut looks at its sensor every minute.
GAP = timedelta(seconds=150)
MEMORY_KIB = 512 * 1024
SERVICES = "weather-forecast-edge.service", "weather-forecast-map.service"
HUT_COLUMNS = {
    "utc", "boot", "synced", "state", "seq", "edge_rss_kib", "edge_peak_kib", "map_rss_kib",
    "map_peak_kib", "available_kib", "load_5", "free_kib", "state_kib", "throttled",
}

VALLEY_COLUMNS = {
    "utc", "boot", "restarts", "memory_kib", "peak_kib", "anon_kib", "available_kib", "load_5",
    "free_kib", "state_kib",
}
UNNAMED = "сборка не названа"

# Lines of normal work. Everything else is shown as trouble, known or not.
NORMAL = re.compile(
    r"^(ready$|(edge|valley|map): (started at|clock is trusted again)"
    r"|(edge|valley): stream \S+$"
    r"|edge: (release \d+ of \S+ is active|there is no release yet)"
    r"|(sync|map): listening on"
    r"|sync: release \d+ is (announced|active|continued.*)$"
    r"|map: (release \d+ is ready for fast answers|answers normally again)"
    r"|journal: (continues as|new period|observations are kept again)"
    r"|station: (the first measurements are recorded|answers again)"
    r"|valley: (version \S+, sources|cutoff \S+ closed|forecast of the hut for|candidates of the temperature for"
    r"|outings after \S+: |(temperature|window) evaluation is (off$|in shadow))"
    r"|forecast: (release \d+ from|the release from \S+ is already there)"
    r"|courier: (release \d+ is delivered|the node answers again|observations come again"
    r"|journal \S+ is read)"
    r"|loading: \S+: (\d+ requests for|\d+ new fields|the run of \S+ is (here|not all published yet)$))"
)


def moment(text):
    """Time in UTC. More digits than Python keeps are cut off."""
    text = re.sub(r"(\.\d{6})\d+", r"\1", text.strip()).replace("Z", "+00:00")
    told = datetime.fromisoformat(text)
    if told.tzinfo is None:
        raise ValueError(f"{text} has no zone")
    return told.astimezone(timezone.utc)


def short(time):
    return time.strftime("%d.%m %H:%M") if time else "—"


def length(span):
    seconds = round(span.total_seconds())
    if seconds < 120:
        return f"{seconds} с"
    if seconds < 7200:
        return f"{seconds // 60} мин {seconds % 60:02} с"
    return f"{seconds / 3600:.1f} ч"


def table(head, rows):
    def line(cells):
        return "| " + " | ".join(" ".join(str(one).replace("|", "\\|").split()) for one in cells) + " |"

    return [line(head), "|" + "---|" * len(head), *map(line, rows), ""]


class Collections:
    """What was brought, with everything that is absent or cannot be read."""

    def __init__(self, places):
        self.places = [Path(one) for one in places]
        self.last = self.places[-1]
        self.damage = []

    def text(self, place, name):
        path = place / name
        try:
            data = path.read_bytes()
        except OSError:
            self.damage.append(f"{path}: файла нет")
            return None
        if not data.strip():
            self.damage.append(f"{path}: файл пуст")
            return None
        return data.decode(errors="replace")

    def json(self, place, name):
        text = self.text(place, name)
        try:
            return None if text is None else json.loads(text)
        except ValueError as error:
            self.damage.append(f"{place / name}: {error}")
            return None

    def broken(self, path, number, total):
        what = "последняя строка оборвана" if number == total else f"строка {number} не читается"
        self.damage.append(f"{path}: {what}")

    def watch(self, name, columns):
        """Rows of the last file, in their order."""
        text = self.text(self.last, name)
        if text is None:
            return []
        rows = list(csv.reader(io.StringIO(text)))
        head, found = rows[0], []
        if not columns <= set(head):
            self.damage.append(f"{self.last / name}: нет столбцов {sorted(columns - set(head))}")
            return []
        for number, row in enumerate(rows[1:], 2):
            try:
                # The stream was added later, a file that was begun without it goes on.
                if len(row) == len(head) + 1 and "stream" not in head:
                    row, stream = row[:-1], row[-1]
                else:
                    stream = ""
                if len(row) != len(head) or number == len(rows) and not text.endswith("\n"):
                    raise ValueError("cut off")
                one = {"stream": stream, **dict(zip(head, row))}
                one["time"] = moment(one["utc"])
                found.append(one)
            except (ValueError, KeyError):
                self.broken(self.last / name, number, len(rows))
        return found

    def journal(self, name="hut/journal.jsonl", may_be_empty=False):
        """Lines of all collections in their order. None when nothing was brought."""
        found, seen, is_there = [], set(), False
        for place in self.places:
            if may_be_empty and (place / name).exists() and not (place / name).stat().st_size:
                is_there = True
                continue
            text = self.text(place, name)
            if text is None:
                continue
            is_there = True
            lines = text.splitlines()
            for number, line in enumerate(lines, 1):
                try:
                    one = json.loads(line)
                    told = one.get("MESSAGE") or ""
                    if isinstance(told, list):
                        told = bytes(told).decode(errors="replace")
                    cursor = one.get("__CURSOR", line)
                    if cursor in seen:
                        continue
                    entry = {
                        "shown": int(one["__REALTIME_TIMESTAMP"]) / 1e6,
                        "since_boot": int(one["__MONOTONIC_TIMESTAMP"]) / 1e6,
                        "text": told,
                        "unit": one.get("UNIT") or one.get("_SYSTEMD_UNIT", ""),
                        "is_own": "UNIT" not in one,
                        "boot": one.get("_BOOT_ID", "")[:8],
                        "exe": one.get("_EXE", ""),
                    }
                except (ValueError, KeyError, TypeError, AttributeError):
                    self.broken(place / name, number, len(lines))
                    continue
                seen.add(cursor)
                found.append(entry)
        # The machine starts with a wrong clock and sets it later. The last line of a boot
        # tells when the boot was, and that corrects all the lines before.
        boots = {one["boot"]: one["shown"] - one["since_boot"] for one in found}
        for one in found:
            one["time"] = datetime.fromtimestamp(boots[one["boot"]] + one["since_boot"], timezone.utc)
        # Two boots that began with the same wrong clock are mixed line by line.
        found.sort(key=lambda one: (boots[one["boot"]], one["since_boot"]))
        return found if is_there else None

    def boot_ends(self):
        """The last line of every boot of the machine, whoever wrote it."""
        found = {}
        for line in (self.text(self.last, "hut/boots.txt") or "").splitlines():
            told = re.match(r"\s*-?\d+ ([0-9a-f]{32}) .*—\w+ (\S+ \S+) ([+-]\d\d)(\d\d)?$", line)
            if told:
                found[told[1][:8]] = moment(f"{told[2]}{told[3]}:{told[4] or '00'}")
        return found

    def valley_log(self):
        """Lines of all containers by their time."""
        found, is_there = set(), False
        for place in self.places:
            for path in sorted((place / "valley").glob("*.log")):
                text = self.text(place, f"valley/{path.name}")
                if text is None:
                    continue
                is_there = True
                lines = text.splitlines()
                for number, line in enumerate(lines, 1):
                    time, _, told = line.partition(" ")
                    try:
                        found.add((moment(time), told))
                    except ValueError:
                        self.broken(path, number, len(lines))
        if not is_there:
            self.damage.append("журнала долины нет")
        return sorted(found) if is_there else None

    def rows(self, place, name, query, is_optional=False):
        """None when the database is not there or cannot answer."""
        path = place / name
        if not path.exists():
            if not is_optional:
                self.damage.append(f"{path}: базы нет")
            return None
        try:
            base = sqlite3.connect(f"{path.absolute().as_uri()}?mode=ro&immutable=1", uri=True)
            try:
                return base.execute(query).fetchall()
            finally:
                base.close()
        except sqlite3.Error as error:
            self.damage.append(f"{path}: {error}")
            return None


class Report:
    # Of the last release in the events.
    stream = None

    def __init__(self, start, places):
        self.start = start
        self.all = Collections(places)
        self.lines = []
        self.decisions = []
        self.watch, self.valley_watch = (
            [one for one in self.all.watch(name, columns) if one["time"] >= start]
            for name, columns in (("hut/watch.csv", HUT_COLUMNS), ("valley/watch.csv", VALLEY_COLUMNS)))
        self.journal = self.all.journal()
        # Only the lines before the first one of the term: the order is that of the journal.
        while self.journal and self.journal[0]["time"] < start:
            del self.journal[0]
        self.valley = self.all.valley_log()
        self.builds = self.read_builds()
        # The server tells of its experiments once, and that may be before the term.
        self.told = [text for _, text in self.valley or []]
        if self.valley is not None:
            self.valley = [one for one in self.valley if one[0] >= start]
        self.events = self.read_events()
        info = [self.all.json(self.all.last, f"{node}/node.json") for node in ("hut", "valley")]
        self.info = dict(zip(("hut", "valley"), info))
        ended = [moment(one["ended"]) for one in info if one and "ended" in one]
        # When the hut was read, for every collection.
        told = [self.all.json(place, "hut/node.json") for place in self.all.places]
        self.taken = [moment(one["ended"]) if one and "ended" in one else None for one in told]
        # The nodes are read one after another, the hut first.
        self.end = min(ended) if ended else None

    def read_builds(self):
        """Builds of the valley with their starts, from the one that ran when the term began."""
        starts = []
        for time, text in self.valley or []:
            told = re.match(r"valley: version (\S+), sources (\S+)", text)
            if text.startswith("valley: started"):
                starts.append((time, UNNAMED))
            elif told and starts and told[2] != "unknown":
                starts[-1] = (starts[-1][0], f"{told[1]}-{told[2]}")
        before = [one for one in starts if one[0] <= self.start][-1:]
        if not before and self.valley and starts and self.valley[0][0] < starts[0][0]:
            # Its start is no longer in the log.
            before = [(self.start, UNNAMED)]
        found = []
        for time, name in before + [one for one in starts if one[0] > self.start]:
            if not found or found[-1][1] != name:
                found.append((time, name))
        return found

    def read_events(self):
        rows = self.all.rows(
            self.all.last, "valley/events.db",
            "SELECT number, contents, registered_at FROM events ORDER BY number",
        )
        if rows is None:
            return None
        found = [{"number": number, "time": moment(at), **json.loads(text)} for number, text, at in rows]
        found = [one for one in found if one["time"] >= self.start]
        # Numbers of another stream are not those of the trial.
        stream = next((one["stream"] for one in reversed(found) if "stream" in one), None)
        self.stream = stream
        return [one for one in found if one.get("stream", stream) == stream]

    def is_other(self, row):
        """Whether the map has shown another stream then, with numbers of its own."""
        return bool(row["stream"] and self.stream and row["stream"] != self.stream)

    def states(self, node):
        """Databases of the numbers of a node with the streams that are not the first one."""
        found = {path.name for place in self.all.places for path in (place / node).glob("state@*.db")}
        later = [(f"{node}/{name}", name.removeprefix("state@").removesuffix(".db")) for name in sorted(found)]
        is_there = any((place / node / "state.db").exists() for place in self.all.places)
        return ([(f"{node}/state.db", "")] if is_there or not later else []) + later

    def add(self, *lines):
        self.lines += lines

    def decide(self, what, answer, why):
        self.decisions.append((what, answer, why))

    def write(self):
        end = short(self.end)
        self.add("# Испытание в хижине: отчёт", "", f"Срок с {short(self.start)} по {end} UTC. "
                 f"Сборов: {len(self.all.places)}. Составлен `tools/trial/report.py`.", "")
        self.restarts()
        self.hours()
        self.delivery()
        self.observations()
        self.machine()
        self.trouble()
        self.numbers()
        self.shadows()
        self.neighbours()
        self.databases()
        self.term()
        if self.all.damage:
            self.add("## Чего не хватает или что не читается", "")
            self.add(*(f"- {one}" for one in dict.fromkeys(self.all.damage)), "")
        self.add("## Решение", "", "«Данных нет» не значит «принято».", "")
        self.add(*table(("Условие", "Ответ", "Основание"), self.decisions))
        return "\n".join(self.lines)

    # --- restarts

    def restarts(self):
        self.add("## Перезапуски", "")
        self.kills = []
        self.stops = []
        # When the machine itself was off, for every service.
        self.dark = []
        self.versions = []
        rows = []
        if self.journal is None:
            self.add("Журнала хижины нет.", "")
        else:
            down, off, last, boots = {}, {}, {}, self.all.boot_ends()
            packages = [(moment(one["utc"]).timestamp(), one["version"])
                        for one in self.all.json(self.all.last, "hut/packages.json") or []]
            for one in self.journal:
                unit, text = one["unit"], one["text"]
                if unit not in (*SERVICES, "weather-forecast-clock.service"):
                    continue
                before = last.get(unit)
                if before and before["boot"] != one["boot"]:
                    rows.append((short(one["time"]), one["boot"], unit, "машина включилась заново"))
                    ended = max(before["time"], boots.get(before["boot"], before["time"]))
                    if unit in down:
                        self.stops.append((down.pop(unit), ended, unit))
                    off.setdefault(unit, ended)
                last[unit] = one
                if one["is_own"]:
                    told = re.search(r"/versions/([^/]+)/", one["exe"])
                    version = told[1] if told else None
                    if one["exe"].startswith("/usr/bin/"):
                        # Both are told by the clock of the machine, right or wrong.
                        version = next((name for at, name in reversed(packages) if at <= one["shown"]), None)
                    if unit == SERVICES[0] and version:
                        # The term may begin while a build has been running for long.
                        is_new = self.versions and self.versions[-1][1] != version
                        if not self.versions or is_new and text == "ready":
                            self.versions.append((one["time"], version))
                    continue
                if "code=" in text and "exited" in text:
                    rows.append((short(one["time"]), one["boot"], unit, text.split(": ", 1)[-1]))
                    down.setdefault(unit, one["time"])
                    if "9/KILL" in text:
                        self.kills.append((one["time"], unit))
                elif text.startswith("Stopped "):
                    down.setdefault(unit, one["time"])
                elif text.startswith("Started "):
                    told = "первый запуск"
                    if unit in off:
                        # Without a set clock the time of a short boot is not known well.
                        ended = off.pop(unit)
                        began = max(ended, one["time"] - timedelta(seconds=one["since_boot"]))
                        self.dark.append((ended, began, unit))
                        down.setdefault(unit, began)
                        told = f"запущена, машина была выключена {length(began - ended)}"
                    elif unit in down:
                        told = f"запущена, не работала {length(one['time'] - down[unit])}"
                    if unit in down:
                        self.stops.append((down.pop(unit), one["time"], unit))
                    rows.append((short(one["time"]), one["boot"], unit, told))
            for unit, since in (off | down).items():
                self.stops.append((since, None, unit))
                rows.append((short(since), last[unit]["boot"], unit, "остановлена и больше не запускалась"))
            self.add("Хижина, время UTC:", "", *table(("Когда", "boot_id", "Служба", "Что"), rows))
            dark = [two - one for one, two, unit in self.dark if unit == SERVICES[0]]
            self.add(f"Машина была выключена: {len(dark)} раз, всего {length(sum(dark, timedelta()))}.", "")
            self.add(self.told_versions(self.versions), "")
        containers = self.all.json(self.all.last, "valley/containers.json") or []
        if self.valley is None:
            self.add("Журнала долины нет.", "")
            return
        rows, before = [], None
        self.valley_stops = []
        for time, text in self.valley:
            if text.startswith("valley: started"):
                rows.append((short(time), length(time - before) if before else "первый запуск"))
                if before:
                    self.valley_stops.append((before, time))
            before = time
        self.add("Долина. Момент остановки не пишется, поэтому показано время от последней строки журнала:",
                 "", *table(("Запуск", "Молчала до него"), rows), self.told_versions(self.builds), "")
        for one in containers:
            self.add(f"- `{one['name']}`: {one['Status']}, код {one['ExitCode']}, сам перезапускался "
                     f"{one['restarts']} раз" + (", **не хватило памяти**" if one["OOMKilled"] else ""))
        self.add("")

    @staticmethod
    def told_versions(versions):
        seen = " → ".join(f"{name} ({short(time)})" for time, name in versions)
        return f"Версии: {seen or 'не видны'}."

    # --- releases by hours

    def hours(self):
        self.add("## Выпуски по часам", "")
        self.released, self.confirmed = {}, {}
        if self.events is None or self.end is None:
            self.add("Данных нет.", "")
            return
        states = defaultdict(set)
        for one in self.events:
            kind = one["event"]
            if kind in ("closed", "missed"):
                states[moment(one["cutoff"])].add(kind)
            elif kind == "released":
                cutoff = one.get("cutoff")
                self.released[one["seq"]] = (moment(cutoff) if cutoff else None, one["time"])
            elif kind == "confirmed":
                self.confirmed.setdefault(one["seq"], one["time"])
        by_cutoff = {cutoff: seq for seq, (cutoff, _) in self.released.items() if cutoff}
        hour = self.start.replace(minute=0, second=0, microsecond=0)
        hour += HOUR if hour < self.start else timedelta()
        # A release has some minutes to come.
        rows, silent = [], []
        while hour + IN_TIME <= self.end:
            seq = by_cutoff.get(hour)
            state = ", ".join(sorted(states[hour])) or "нет записи"
            if seq is None:
                silent.append(hour)
            ready, active = self.released.get(seq, (None, None))[1], self.confirmed.get(seq)
            rows.append((short(hour), seq or "**нет**", state, length(ready - hour) if ready else "—",
                         length(active - hour) if active else "**нет**", self.age(hour)))
            hour += HOUR
        without = ", ".join(map(short, silent)) or "нет"
        self.add(f"Часов: {len(rows)}. Без нового выпуска: {len(silent)} ({without}).", "")
        self.add("Возраст — от отсечки выпуска, который был на карте при почасовой проверке. "
                 "`missed` — сервер в этот час не работал.", "")
        self.add(*table(("Отсечка", "Выпуск", "Долина", "Готов через", "В хижине через", "Возраст на карте"), rows))

    def age(self, hour):
        """Of the release on the map at the check of this hour."""
        for one in self.watch:
            if hour <= one["time"] < hour + HOUR:
                seq = one["seq"]
                if self.is_other(one):
                    return f"канал {one['stream']}, {one['state']}"
                cutoff = self.released.get(int(seq), (None,))[0] if seq.isdigit() else None
                known = f"{length(one['time'] - cutoff)}" if cutoff else "неизвестен"
                return f"{known}, {one['state']}"
        return "нет проверки"

    # --- delivery

    def delivery(self):
        self.add("## Доставка и связь", "")
        spans = sorted(self.confirmed[seq] - self.released[seq][1]
                       for seq in self.confirmed if seq in self.released)
        if spans:
            half, high = spans[len(spans) // 2], spans[min(len(spans) - 1, len(spans) * 95 // 100)]
            self.add(f"- От готовности до подтверждения, выпусков {len(spans)}: медиана {length(half)}, "
                     f"p95 {length(high)}, наибольшее {length(spans[-1])}.")
        else:
            self.add("- Подтверждённых доставок нет.")
        late = sorted(set(self.released) - set(self.confirmed))
        self.add(f"- Не подтверждены: {', '.join(map(str, late)) or 'нет таких'}. "
                 "Выпуск, который обогнал следующий, подтверждения не получает.")
        if self.valley is None:
            self.add("- Обрывы связи: данных нет.", "")
            return
        breaks, since, reasons = [], None, Counter()
        for time, text in self.valley:
            if text.startswith("courier: delivery is delayed: "):
                since = since or time
                reasons[text.split(": ", 2)[2]] += 1
            elif since and text.startswith(("courier: the node answers again", "valley: started")):
                breaks.append((since, time))
                since = None
        breaks += [(since, None)] if since else []
        self.add(f"- Перерывов связи: {len(breaks)}.")
        self.add(*(f"  - с {short(one)}, {length(end - one) if end else 'не закончился'}" for one, end in breaks))
        self.add(*(f"  - {count} раз: {text}" for text, count in reasons.most_common(10)))
        self.efforts()

    def efforts(self):
        """Out of the lines that end a delivery and a break of the link."""
        ends = [text for _, text in self.valley if re.match(r"courier: release \d+ is (delivered|overtaken)", text)]
        told = [re.search(r", attempts (\d+), blocks sent again (\d+)$", text) for text in ends]
        known = [(int(one[1]), int(one[2])) for one in told if one]
        if known:
            self.add(f"- Выпусков со счётом попыток {len(known)}, повторных попыток "
                     f"{sum(one - 1 for one, _ in known)}, повторно переданных блоков {sum(two for _, two in known)}. "
                     f"Больше всего попыток на один выпуск {max(known)[0]}.")
        if len(known) < len(ends) or not ends:
            self.add(f"- Число повторов у {len(ends) - len(known)} выпусков: **данных нет**, сборка его не писала."
                     if ends else "- Число повторов: **данных нет**.")
        failed = [re.search(r"node answers again, failed attempts (\d+)$", text) for _, text in self.valley]
        failed = [int(one[1]) for one in failed if one]
        self.add(*([f"- Неудачных обращений за перерывы связи: {sum(failed)}, счёт есть у {len(failed)}."] if failed else []),
                 "- Перезапуск сервера начинает счёт заново.", "")

    # --- observations

    def observations(self):
        self.add("## Наблюдения", "")
        name = "valley/observations.db"
        self.lost = None
        since = self.start.timestamp()
        times = self.all.rows(self.all.last, name, "SELECT source || '/' || key, observed_at FROM events "
                              f"WHERE observed_s >= {since} ORDER BY 1, observed_s, observed_at")
        epochs = self.all.rows(self.all.last, name, "SELECT id, epoch, through FROM epochs ORDER BY id")
        ids = self.all.rows(self.all.last, name, "SELECT epoch, count(*), min(id), max(id) FROM events GROUP BY 1")
        losses = self.all.rows(self.all.last, name, "SELECT epoch, first, last FROM losses")
        conflicts = self.all.rows(self.all.last, name, "SELECT epoch, id FROM conflicts")
        hut = self.all.rows(self.all.last, "hut/journal.db", "SELECT epoch, last, confirmed FROM journal")
        put_aside = self.all.rows(self.all.last, "hut/journal.db", "SELECT first, last FROM losses")
        if None in (times, epochs, ids, losses, conflicts):
            self.add("Данных нет.", "")
            return
        by_key = defaultdict(list)
        for key, at in times:
            by_key[key].append(moment(at))
        rows = []
        for key, all_times in sorted(by_key.items()):
            gaps = [(one, two) for one, two in zip(all_times, all_times[1:]) if two - one > GAP]
            longest = max((two - one for one, two in gaps), default=timedelta())
            rows.append((key, len(all_times), len(gaps), length(longest) if gaps else "—"))
        self.add("Перерывы между соседними измерениями больше 2,5 мин. Причиной может быть и датчик:", "")
        self.add(*table(("Ряд", "Измерений", "Перерывов", "Самый длинный"), rows))
        kept = {epoch: (count, first, last) for epoch, count, first, last in ids}
        problems = [f"потеряны номера {first}–{last}" for _, first, last in losses]
        problems += [f"в хижине отброшены неподтверждённые номера {first}–{last}" for first, last in put_aside or []]
        problems += [f"номер {number} пришёл с двумя разными измерениями" for _, number in conflicts]
        for _, epoch, through in epochs:
            count, first, last = kept.get(epoch, (0, 1, 0))
            told = sum(last - first + 1 for one, first, last in losses if one == epoch)
            if through != count + told or last > through:
                problems.append(f"журнал {epoch[:8]}: принято до номера {through}, а записей {count}")
        if len(epochs) > 1:
            problems.append(f"журнал хижины начинался заново {len(epochs) - 1} раз")
        if not epochs:
            problems.append("в долину не пришло ни одного измерения")
        if hut:
            epoch, last, confirmed = hut[0]
            known = {one: through for _, one, through in epochs}
            if confirmed > known.get(epoch, 0):
                problems.append(f"хижина считает принятыми {confirmed}, а в долине {known.get(epoch, 0)}")
            self.add(f"Журнал хижины: последний номер {last}, подтверждён {confirmed}, "
                     f"ждут отправки {last - confirmed}.", "")
        self.add(*(f"- {one}" for one in problems or ["Потерь и противоречий в номерах нет."]), "")
        self.lost = problems if hut and put_aside is not None or problems else None

    # --- the machine

    def machine(self):
        self.add("## Память и место", "")
        self.peak = None
        if not self.watch:
            self.add("Почасовых записей хижины нет.", "")
        else:
            sizes = "edge_rss_kib", "map_rss_kib", "available_kib", "free_kib", "state_kib"
            rows = [(short(one["time"]), one["boot"], one["synced"], one["state"], *(mib(one[key]) for key in sizes),
                     one["load_5"], one["throttled"]) for one in self.watch]
            head = ("UTC", "boot_id", "Часы", "Карта", "Узел, МиБ", "Карта, МиБ", "Свободно памяти, МиБ",
                    "Свободно на диске, МиБ", "Состояние, МиБ", "Нагрузка", "throttled")
            peaks = [int(one[key]) for one in self.watch for key in ("edge_peak_kib", "map_peak_kib")
                     if one[key].isdigit()]
            self.peak = max(peaks, default=None)
            free = [int(one["available_kib"]) for one in self.watch if one["available_kib"].isdigit()]
            if peaks and free:
                self.add(f"Наибольшая память одной службы {self.peak / 1024:.0f} МиБ, меньше всего свободно "
                         f"{min(free) / 1024:.0f} МиБ.", "")
            self.add(self.growth(self.watch, "state_kib", "Состояние хижины"),
                     self.growth(self.watch, "free_kib", "Свободное место"), "")
            self.add(*table(head, rows))
        if not self.valley_watch:
            return self.add("Почасовых записей долины нет.", "")
        self.add(self.growth(self.valley_watch, "state_kib", "Состояние долины"),
                 self.growth(self.valley_watch, "free_kib", "Свободное место долины"), "")
        sizes = "memory_kib", "peak_kib", "anon_kib", "available_kib", "free_kib", "state_kib"
        self.add(*table(
            ("UTC", "boot_id", "Контейнер, МиБ", "наиб. с запуска", "без кеша файлов", "Свободно памяти, МиБ",
             "Свободно на диске, МиБ", "Состояние, МиБ", "Нагрузка", "Сам перезапускался"),
            [(short(one["time"]), one["boot"], *(mib(one[key]) for key in sizes), one["load_5"], one["restarts"])
             for one in self.valley_watch]))

    @staticmethod
    def growth(watch, key, what):
        known = [(one["time"], int(one[key])) for one in watch if one[key].isdigit()]
        if len(known) < 2 or known[-1][0] - known[0][0] < 24 * HOUR:
            return f"- {what}, изменение за сутки: данных нет, записей меньше чем за сутки."
        days = (known[-1][0] - known[0][0]) / (24 * HOUR)
        change = (known[-1][1] - known[0][1]) / 1024 / days
        return f"- {what}: {change:+.1f} МиБ в сутки."

    # --- errors

    def trouble(self):
        self.add("## Ошибки в журналах", "")
        self.add("Все строки, которых нет в списке обычных. Числа и даты в них заменены.", "")
        journal = [(one["time"], one["text"]) for one in self.journal or [] if one["is_own"]]
        for what, lines in (("Хижина", journal if self.journal is not None else None), ("Долина", self.valley)):
            if lines is None:
                self.add(f"{what}: данных нет.", "")
                continue
            groups = {}
            for time, text in lines:
                if not text or NORMAL.match(text):
                    continue
                alike = re.sub(r"\d{4}-\d\d-\d\dT[\d:.]+Z", "<время>", text)
                alike = re.sub(r"\b[0-9a-f]{16,}\b", "<хеш>", alike)
                alike = re.sub(r"\d+", "N", alike)
                first, count = groups.get(alike, (time, 0))
                groups[alike] = (first, count + 1)
            rows = sorted(groups.items(), key=lambda one: -one[1][1])
            if len(rows) > 60:
                self.add(f"{what}: разных строк {len(rows)}, показаны 60 самых частых.", "")
            rows = [(count, short(first), f"`{text[:200]}`") for text, (first, count) in rows[:60]]
            self.add(f"{what}:", "", *(table(("Раз", "Впервые", "Строка"), rows) if rows else ["нет", ""]))

    # --- numbers

    def numbers(self):
        self.add("## Номера", "")
        found, sure = [], []

        def rising(what, values):
            """Values with the places where they were seen, in the order of time."""
            for (where, one), (there, two) in zip(values, values[1:]):
                if two < one:
                    found.append(f"{what}: {one} ({where}), затем {two} ({there})")

        # Every stream has numbers of its own.
        seen = defaultdict(list)
        for one in self.watch:
            if one["seq"].isdigit():
                seen[one["stream"]].append((short(one["time"]), int(one["seq"])))
        for stream, values in seen.items():
            rising(f"`seq` на карте{f', канал {stream}' if stream and len(seen) > 1 else ''}", values)
        if self.events is not None:
            rising("`seq` выпусков долины", [(f"событие {one['number']}", one["seq"]) for one in self.events
                                             if one["event"] == "released"])
        active, stream = defaultdict(list), ""
        for one in self.journal or []:
            # A program that does not tell its stream has the first one.
            if one["text"].startswith("edge: started"):
                stream = ""
            elif named := re.match(r"edge: stream (\S+)$", one["text"]):
                stream = named[1]
            told = re.match(r"(?:sync|edge): release (\d+) (?:of \S+ )?is active", one["text"])
            if told:
                active[stream].append((short(one["time"]), int(told[1])))
        for stream, values in active.items():
            rising(f"действующий выпуск хижины{stream and f', канал {stream}'}", values)
        states = [(name, f"high_water {whose}{stream and f', канал {stream}'}", "SELECT high_water FROM state")
                  for node, whose in (("hut", "хижины"), ("valley", "долины")) for name, stream in self.states(node)]
        numbers = (
            *states,
            ("hut/journal.db", "последний номер журнала", "SELECT last FROM journal"),
            ("hut/journal.db", "подтверждённый номер журнала", "SELECT confirmed FROM journal"),
            ("valley/observations.db", "принятый номер журнала", "SELECT through FROM epochs ORDER BY id DESC LIMIT 1"),
            ("valley/events.db", "последнее событие долины", "SELECT max(number) FROM events"),
        )
        rows = []
        for name, what, query in numbers:
            values = []
            for number, place in enumerate(self.all.places, 1):
                # A later stream is not there from the beginning, but it never goes away.
                got = self.all.rows(place, name, query, is_optional="@" in name and not values)
                if got and got[0][0] is not None:
                    values.append((f"сбор {number}", got[0][0]))
            rising(what, values)
            sure.append(len(values) >= 2)
            rows.append((what, ", ".join(str(value) for _, value in values) or "данных нет"))
        self.add(*table(("Номер", "По сборам"), rows))
        own = f"valley/state@{self.stream}.db"
        own = own if (self.all.last / own).exists() else "valley/state.db"
        top = self.all.rows(self.all.last, own, "SELECT high_water FROM state")
        if top and self.released and max(self.released) > top[0][0]:
            found.append(f"high_water долины {top[0][0]} меньше выпуска {max(self.released)}")
        self.add(*(f"- **уменьшился** {one}" for one in found) if found else ["Уменьшений не видно."], "")
        if found:
            answer, why = NO, f"уменьшений: {len(found)}, см. «Номера»"
        elif all(sure) and seen and active and self.events and self.is_seen_after_kills():
            answer, why = YES, f"сборов {len(self.all.places)}, почасовых записей {sum(map(len, seen.values()))}"
        else:
            answer, why = UNKNOWN, "уменьшений не видно, но `high_water` и номера журнала "\
                "сравнимы только между сборами, а нужен сбор до и после каждой аварийной остановки"
        self.number_decision = "Ни один номер не уменьшился", answer, why

    # --- shadows

    def shadows(self):
        self.add("## Тени T1 и W1", "")
        lines = self.told
        name = "valley/forecasts.db"
        since = self.start.timestamp()
        rows = self.all.rows(self.all.last, name, "SELECT cutoff_s, frozen_at FROM forecasts "
                             f"WHERE variant != 'baseline-1' AND cutoff_s >= {since}")
        self.t1 = self.shadow(lines, "temperature evaluation")
        self.add(f"T1: {self.t1 or 'данных нет'}.")
        self.t1_hours = None
        if rows is None:
            self.add("Журнала прогнозов нет.")
        else:
            self.t1_hours = len({cutoff for cutoff, _ in rows})
            late = sum(not timedelta() <= moment(frozen) - datetime.fromtimestamp(cutoff, timezone.utc) <= IN_TIME
                       for cutoff, frozen in rows)
            self.add(f"Кандидатов {len(rows)} за {self.t1_hours} отсечек, опоздали {late}.")
            if rows:
                reasons = self.all.rows(self.all.last, name, "SELECT missing, count(*) FROM hours JOIN forecasts "
                                        "ON id = forecast WHERE variant != 'baseline-1' AND missing IS NOT NULL "
                                        f"AND cutoff_s >= {since} GROUP BY 1 ORDER BY 2 DESC LIMIT 15")
                self.add("", *table(("Часов без значения", "Причина"), [(count, why) for why, count in reasons or []]))
        self.add("", *self.outings(lines))

    def shadow(self, lines, what):
        """The last state that the server has told of."""
        told = [text for text in lines if text.startswith(f"valley: {what} is ")]
        if told:
            return "включена" if "in shadow" in told[-1] else f"выключена ({told[-1].split(' is ', 1)[1]})"
        return "не включена" if any(text.startswith("valley: started") for text in lines) else None

    def outings(self, lines):
        self.w1, self.evenings = self.shadow(lines, "window evaluation"), None
        out = [f"W1: {self.w1 or 'данных нет'}."]
        rows = self.all.rows(self.all.last, "valley/outings.db", "SELECT cutoff_s, contents, frozen_at FROM entries "
                             f"WHERE cutoff_s >= {self.start.timestamp()} ORDER BY number", is_optional=True)
        if rows is None:
            self.evenings = 0
            return [*out, "Журнала выходов нет: ни один вечер не считался.", ""]
        kinds, late, reasons, evenings = Counter(), 0, Counter(), []
        for cutoff, text, frozen in rows:
            (kind, one), = json.loads(text).items()
            kinds[kind] += 1
            at = datetime.fromtimestamp(cutoff, timezone.utc)
            late += kind != "evening" and not timedelta() <= moment(frozen) - at <= IN_TIME
            if kind == "evening":
                why = one["basis"].get("Err")
                evenings.append((short(at), "посчитан" if why is None else f"нет: {why}", length(moment(frozen) - at)))
            elif kind == "forecast" and "Err" in one["share"]:
                reasons[one["share"]["Err"]] += 1
        self.evenings = sum(one[1] == "посчитан" for one in evenings)
        out += [f"Вечеров {len(evenings)}, посчитано {self.evenings}. Прогнозов {kinds['forecast']}, "
                f"решений {kinds['choice']}, опоздали {late}.", "",
                *table(("Вечер", "Итог", "Записан через"), evenings)]
        if reasons:
            out += table(("Прогнозов без доли", "Причина"), [(count, why) for why, count in reasons.most_common(15)])
        return out

    # --- the other services of the hut

    def neighbours(self):
        self.add("## Прежние службы хижины", "")

        def services(place):
            text = self.all.text(place, "hut/services.txt")
            found = {}
            for block in (text or "").split("\n\n"):
                one = dict(line.split("=", 1) for line in block.splitlines() if "=" in line)
                if one.get("UnitFileState") == "enabled" and not one["Id"].startswith("ala-"):
                    found[one["Id"]] = one
            return found

        self.harm = None
        first, last = services(self.all.places[0]), services(self.all.last)
        failed = sorted(name for name, one in last.items() if one["ActiveState"] == "failed")
        self.add(f"Включённых служб {len(last)}, с ошибкой: {', '.join(failed) or 'нет'}.")
        is_early = self.taken[0] is not None and self.taken[0] <= self.start + 24 * HOUR
        if len(self.all.places) > 1 and is_early and first and last:
            self.harm = [f"{name}: была {one['ActiveState']}, теперь {last.get(name, {}).get('ActiveState', 'нет её')}"
                         for name, one in first.items()
                         if one["ActiveState"] == "active" != last.get(name, {}).get("ActiveState")]
            self.harm += [f"{name}: перезапусков было {one['NRestarts']}, стало {last[name]['NRestarts']}"
                          for name, one in first.items()
                          if name in last and int(last[name].get("NRestarts") or 0) > int(one.get("NRestarts") or 0)]
            self.add(*(f"- {one}" for one in self.harm or ["Между первым и последним сбором не изменились."]))
        else:
            self.add("Сравнить не с чем: нужен сбор до начала срока или в первые сутки.")
        told = [self.all.json(place, "hut/node.json") for place in self.all.places]
        total = sum((one or {}).get("journal.jsonl lines", 0) for one in told)
        # An empty file is an answer here: the journal was read and nothing was found.
        kernel = self.all.journal("hut/kernel.jsonl", may_be_empty=True) if total else None
        self.kernel = None if kernel is None else [f"{short(one['time'])}: {one['text']}" for one in kernel]
        if kernel is not None:
            self.add(f"Сообщений ядра о памяти, питании и диске: {len(self.kernel)}.")
            self.add(*(f"- `{one}`" for one in self.kernel[:20]))
        else:
            self.add("Сообщения ядра: данных нет.")
        self.add("")

    def databases(self):
        self.add("## Целость баз", "")
        rows = []
        for number, place in enumerate(self.all.places, 1):
            text = self.all.text(place, "integrity.csv")
            told = csv.reader(io.StringIO(text or ""))
            rows += [(f"сбор {number}", *one) for one in list(told)[1:] if len(one) == 2]
        bad = [one for one in rows if one[2] != "ok"]
        self.whole = not bad if rows else None
        self.add(f"Проверено копий: {len(rows)}, с ошибкой: {len(bad)}.", "", *(f"- {': '.join(one)}" for one in bad), "")

    # --- decisions

    def term(self):
        edge = [one for one in self.stops if one[2] in SERVICES]
        known = self.journal is not None and self.valley and self.end
        stops = []
        if known:
            stops += [(one, two or self.end) for one, two, _ in edge if (two or self.end) - one > HOUR]
            stops += [one for one in self.valley_stops if one[1] - one[0] > HOUR]
            if self.end - self.valley[-1][0] > 1.5 * HOUR:
                stops.append((self.valley[-1][0], self.end))
        begin = max([self.start, *(two for _, two in stops)])
        what = "Прошло 7 суток работы"
        if not known or not self.watch:
            self.decide(what, UNKNOWN, "не хватает журналов или почасовых записей")
        else:
            first = self.watch[0]["time"]
            begin = max(begin, first) if first - self.start > 1.5 * HOUR else begin
            # The week is that of the builds that run now. Another one in between was the
            # rollback, but a build that came later has its own week.
            for versions in (self.versions, self.builds):
                names = [name for _, name in versions]
                build = names.index(names[-1]) if names else 0
                begin = max(begin, versions[build][0]) if build else begin
            last = min(self.end, self.watch[-1]["time"] + HOUR)
            off = self.was_off(begin, last)
            # The hut has no power on many nights: such hours do not count and do not spoil.
            span = last - begin - off
            holes = [one["time"] for one, two in zip(self.watch, self.watch[1:])
                     if two["time"] - one["time"] - self.was_off(one["time"], two["time"]) > 2.5 * HOUR
                     and one["time"] >= begin]
            why = f"{span / timedelta(days=1):.1f} сут работы с {short(begin)}, ещё {length(off)} машина была выключена"
            if span >= WEEK and (not self.builds or self.builds[-1][1] == UNNAMED):
                self.decide(what, UNKNOWN, f"{why}, но сборка долины не названа: её смену не увидеть")
            elif span >= WEEK and holes:
                self.decide(what, UNKNOWN, f"{why}, но почасовых записей нет после {short(holes[0])}")
            else:
                self.decide(what, YES if span >= WEEK else NO, why)
        self.killings()
        lost = self.lost_releases()
        self.decide("Нет потерянного подтверждённого выпуска", *(
            (UNKNOWN, "нет подтверждений, почасовых записей или журнала хижины")
            if not self.confirmed or not self.watch or self.journal is None else
            (NO, "; ".join(lost[:3])) if lost else (YES, f"проверено выпусков: {len(self.confirmed)}")))
        self.decide("Нет потерянного наблюдения", *(
            (UNKNOWN, "нет баз наблюдений обеих сторон") if self.lost is None else
            (NO, "; ".join(self.lost[:3])) if self.lost else (YES, "номера журнала сплошные на обеих сторонах")))
        self.decide(*self.number_decision)
        self.rollback("хижины", self.versions)
        self.rollback("долины", self.builds)
        self.decide("Прежние службы хижины не пострадали", *(
            (UNKNOWN, "нужны сборы в начале и в конце срока") if self.harm is None else
            (NO, "; ".join(self.harm[:3])) if self.harm else (YES, "состояние и перезапуски те же")))
        self.reasons_to_stop()
        self.decide("Остановка узла больше часа при включённой машине (срок начать заново)", *(
            (UNKNOWN, "не хватает журналов") if not known else
            (YES, "; ".join(f"с {short(one)} по {short(two)}" for one, two in stops[:3])) if stops else
            (NO, "по журналам служб, долины и почасовым записям")))
        self.clock()
        # The first cutoff to be closed may be older than the term.
        cutoffs = [(one["event"], moment(one["cutoff"])) for one in self.events or []
                   if one["event"] in ("closed", "missed") and moment(one["cutoff"]) >= self.start]
        self.decide("Тень T1 считала каждую закрытую отсечку (66a)", *self.shadow_decision(
            self.t1, self.t1_hours, sum(kind == "closed" for kind, _ in cutoffs)))
        self.decide("Тень W1 считала каждый вечер (W27)",
                    *self.shadow_decision(self.w1, self.evenings, sum(at.hour == 12 for _, at in cutoffs)))

    def was_off(self, begin, end):
        spans = [min(two, end) - max(one, begin) for one, two, unit in self.dark if unit == SERVICES[0]]
        return sum((one for one in spans if one > timedelta()), timedelta())

    @staticmethod
    def shadow_decision(state, done, planned):
        if state is None or done is None and state == "включена":
            return UNKNOWN, "нет журнала долины или базы"
        return YES if state == "включена" and done >= planned > 0 else NO, f"{state}, {done or 0} из {planned}"

    def kill_groups(self):
        """Both services are killed one right after the other."""
        groups = []
        for time, unit in sorted(self.kills):
            if groups and time - groups[-1][0] < timedelta(minutes=10):
                groups[-1][1].add(unit)
            else:
                groups.append((time, {unit}))
        return groups

    def is_seen_after_kills(self):
        """A number that fell and grew again is only noticed by a collection in between."""
        times = [time for time, _ in self.kill_groups()]
        edges = [self.start - 24 * HOUR, *times, self.end]
        return all(any(at and one <= at <= two for at in self.taken) for one, two in zip(edges, edges[1:]))

    def killings(self):
        what = "Сделаны три аварийные остановки обеих служб"
        if self.journal is None:
            return self.decide(what, UNKNOWN, "журнала хижины нет")
        groups = self.kill_groups()
        both = [time for time, units in groups if units == set(SERVICES)]
        receiving = sum(self.is_receiving(time) for time in both)
        self.decide(what, YES if len(both) >= 3 else NO,
                    f"сделано {len(both)}, из них во время приёма выпуска {receiving}. "
                    "Была ли запись наблюдений, по журналу не видно")

    def is_receiving(self, time):
        state = None
        for one in self.journal:
            if one["time"] > time:
                break
            told = re.match(r"sync: release \d+ is (announced|continued|active)", one["text"])
            state = told[1] if told else state
        return state in ("announced", "continued")

    def lost_releases(self):
        lost = []
        for seq, at in sorted(self.confirmed.items()):
            # Two clocks are compared, they may differ by some seconds.
            after = [one for one in self.watch if one["time"] > at + timedelta(minutes=1)]
            low = [one for one in after if not self.is_other(one)]
            low = [one for one in low if not one["seq"].isdigit() or int(one["seq"]) < seq]
            low = [one for one in low if one["state"] != "clock_unknown" and one["state"]]
            if low:
                lost.append(f"выпуск {seq} подтверждён в {short(at)}, а в {short(low[0]['time'])} на карте {low[0]['seq']}")
        for one in self.journal or []:
            if re.match(r"edge: (went back to|active release is unusable)", one["text"]):
                lost.append(f"{short(one['time'])}: {one['text'][:120]}")
        return lost

    def rollback(self, where, versions):
        names = [name for _, name in versions]
        what = f"Откат {where} сработал: назад и снова вперёд, с теми же базами"
        if not names:
            return self.decide(what, UNKNOWN, "версии в журнале не видны")
        if self.lost is None:
            return self.decide(what, UNKNOWN, "нет баз наблюдений обеих сторон")
        done = any(one == two for one, two in zip(names, names[2:]))
        why = "версии: " + " → ".join(one.removeprefix("weather-forecast-edge-") for one in names)
        self.decide(what, YES if done and not self.lost_releases() and not self.lost else NO, why)

    def reasons_to_stop(self):
        what = "Повод прервать: соседним службам не хватает памяти или диска"
        short_of = [one for one in self.kernel or [] if re.search(r"out of memory|oom", one, re.I)]
        if self.peak is not None and self.peak > MEMORY_KIB:
            short_of.append(f"одна служба занимала {self.peak / 1024:.0f} МиБ")
        self.decide(what, *((YES, "; ".join(short_of[:3])) if short_of else
                            (UNKNOWN, "нет почасовых записей или журнала ядра") if self.kernel is None or self.peak is None
                            else (NO, "ядро никого не останавливало, память служб в пределе")))
        what = "Повод прервать: карта показывает неверное время"
        wrong = [one for one in self.watch if one["synced"] != "yes" and one["state"] in ("fresh", "aging", "stale")]
        self.decide(what, *((UNKNOWN, "почасовых записей нет") if not self.watch else
                            (YES, f"в {short(wrong[0]['time'])} часы не проверены, а карта {wrong[0]['state']}") if wrong
                            else (NO, f"проверок {len(self.watch)}. Само время на карте никто не сверял")))
        damage = [one["text"] for one in self.journal or [] if re.search(r"journal: damaged|malformed|corrupt", one["text"])]
        damage += [text for _, text in self.valley or [] if re.search(r"malformed|corrupt|is unusable", text)]
        self.decide("Повод прервать: повреждена база", *(
            (YES, "; ".join(damage[:2]) or "integrity_check не прошёл") if damage or self.whole is False else
            (UNKNOWN, "integrity_check не делался") if self.whole is None else (NO, "integrity_check всех копий ok")))

    def clock(self):
        """The service of the clock was stopped, the time became unknown and came back by itself."""
        what = "Часы: время неизвестно, затем вера вернулась без перезапуска"
        if self.journal is None:
            return self.decide(what, UNKNOWN, "журнала хижины нет")
        unknown, answer = None, NO
        for one in self.journal:
            # The clock is unknown for some seconds after the installation, that is not the test.
            if one["unit"] != SERVICES[0] or not one["is_own"] or one["time"] - self.start < timedelta(minutes=10):
                continue
            if one["text"].startswith("edge: time is unknown"):
                unknown = one["time"]
            elif unknown and one["text"].startswith("edge: started"):
                unknown = None
            elif unknown and one["text"].startswith("edge: clock is trusted again"):
                answer, why = YES, f"с {short(unknown)} по {short(one['time'])}"
                break
        self.decide(what, answer, why if answer == YES else "такой проверки в журнале нет")


def mib(text):
    return f"{int(text) / 1024:.1f}" if text.isdigit() else "—"


def main():
    if len(sys.argv) < 4:
        sys.exit(__doc__)
    start, out, *places = sys.argv[1:]
    text = Report(moment(start), places).write()
    with open(out, "x", encoding="utf-8") as file:
        file.write(text)


if __name__ == "__main__":
    main()
