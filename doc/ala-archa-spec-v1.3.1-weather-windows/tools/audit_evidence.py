#!/usr/bin/env python3
"""Offline audit of fixed research data, not a forecast or an operational admission test.

Read station, wind and SYNOP series from evidence rather than reusing outcome masks.
Use stored forecast scores (not a new fit). All dates label 06:00 Bishkek = 00 UTC.
Python 3.10+, stdlib. No writes or imports from the research archive.
"""
import csv
import gzip
import math
from collections import Counter, defaultdict
from datetime import date, timedelta
from fractions import Fraction
from pathlib import Path
from zipfile import ZipFile

ROOT = Path(__file__).resolve().parents[1]
STUDY = 'ala-archa-joint-weather-2026'
DAYS = [(date(2026, 8, 22) + timedelta(days=i)).isoformat() for i in range(130)]
EPS = 1e-12


def source(archive, name):
    with archive.open(f'{STUDY}/{name}.csv.gz') as part:
        with gzip.open(part, 'rt', encoding='utf-8', newline='') as stream:
            yield from csv.DictReader(stream)


def reference(name):
    with (ROOT / 'reference' / f'{name}.csv').open(encoding='utf-8', newline='') as stream:
        yield from csv.DictReader(stream)


def unique(entries):
    result = {}
    for key, value in entries:
        assert key not in result, ('duplicate', key)
        result[key] = value
    return result


def number(value):
    if not value:
        return None
    x = float(value)
    assert math.isfinite(x), value
    return x


def votes(value):
    """Reconstruct a binary vote count before any threshold comparisons."""
    x = number(value)
    n = round(51 * x)
    assert 0 <= n <= 51 and abs(n / 51 - x) <= 5.51e-9, value  # 9 digits in days, then 8 in probabilities
    return n


def offset(t, d):
    return (date.fromisoformat(t) + timedelta(days=d)).isoformat()


def observations(z):
    ady = unique((r['t'], number(r['temp_c'])) for r in source(z, 'trip/stations')
                 if r['site'] == 'Adygene')
    hut = unique((r['t'], number(r['temp_c'])) for r in source(z, 'hut/thermo')
                 if r['qc'] == 'ok')
    wind = unique((r['utc'], number(r['gust'])) for r in source(z, 'trip/wind'))
    syn = unique((r['t'], r) for r in source(z, 'trip/synop'))
    rows = {}
    for t in DAYS:
        def stamp(h):
            return f'{t} {h:02d}:00:00'
        a = [ady.get(stamp(h)) for h in range(19)]
        b = [hut.get(stamp(h)) for h in range(13)]
        w = [wind.get(stamp(h)) for h in range(1, 19)]
        rain = [number(syn.get(stamp(h), {}).get('mark' if h % 6 == 0 else 'now_recent'))
                for h in range(3, 19, 3)]
        assert all(x in (None, 0, 1) for x in rain)
        rows[t] = (a, b, w, rain)
    assert len(rows) == 130
    return rows, syn


def cold(values):
    return any(x is not None and x <= -10 for x in values)


def gust(values):
    return any(x is not None and x >= 15 for x in values)


def region(row, start, end):
    """Unknown if any required input is absent (complete-case table only)."""
    a, _, w, rain = row
    c = a[start:end + 1:3]
    wind = w[start:end]
    r = rain[start // 3:end // 3]
    if None in c + wind + r:
        return None
    return cold(c) or gust(wind) or any(r)


def check_revisions(p, obs):
    # J16. Old D2 and D3 on the *same dates* become D1 and D2 the next evening.
    start = '2026-10-23'
    targets = [offset(start, j) for j in (1, 2, 3)]
    before = [votes(p[t, d]['aWC']) for d, t in enumerate(targets, 1)]
    after = [votes(p[t, d]['aWC']) for d, t in enumerate(targets[1:], 1)]
    assert before == [51, 29, 16] and after == [7, 10]
    assert before[0] - min(before) >= 51 / 10 and before.index(min(before)) == 2
    assert after[1] - min(after) < 51 / 10 <= before[2] - min(after)
    print('J16 2026-10-23: 51/29/16 votes, next evening 7/10. Keep 2026-10-26.')

    # J18. Continuous score stored to eight decimals. Reject ambiguous rounded
    # values rather than silently applying the archive tolerance to the cut.
    def active(t, d):
        x = number(p[t, d]['bAll'])
        assert 0 <= x <= 1 and abs(x - .2) > 5.51e-9, (t, d, x)
        return x >= .2 - EPS

    complete = {t: region(obs[t], 0, 12) for t in DAYS}
    complete = {t: fact for t, fact in complete.items() if fact is not None}
    assert len(complete) == 101
    pair = {(True, True): 'held', (True, False): 'cleared',
            (False, True): 'raised', (False, False): 'quiet'}
    all_transitions = {(t, old, new): pair[active(t, old), active(t, new)]
                   for t in DAYS for old, new in ((3, 2), (2, 1), (3, 1))}

    assert len(all_transitions) == 390
    assert sum(all_transitions[t, 3, 1] != all_transitions[t, 2, 1] for t in DAYS) == 9
    withdrawn = {t for t in DAYS if all_transitions[t, 2, 1] == 'cleared'}
    assert len(withdrawn) == 6 and withdrawn - set(complete) == {'2026-10-22'}
    a, _, w, r = obs['2026-10-22']
    assert w[8] is None and not (cold(a[:13:3]) or gust(w[:12]) or any(r[:4]))
    # Do not require every outcome to evaluate an individual removed factor.
    hidden = {}
    for t in DAYS:
        if all_transitions[t, 2, 1] != 'held':
            continue
        removed = []
        for f in ['pW', 'aC', 'bR']:
            old, new = (number(p[t, d][f]) for d in [2, 1])
            assert min(abs(old - .2), abs(new - .2)) > 5.51e-9
            if old >= .2 - EPS > new:
                removed.append(f)
        if removed:
            hidden[t] = removed
    assert len(hidden) == 10 and len(set(hidden) & set(complete)) == 8
    assert {t: v for t, v in hidden.items() if t not in complete} == {
        '2026-10-29': ['aC'], '2026-12-12': ['pW']}
    wrong = set()
    for t, fields in hidden.items():
        a, _, w, r = obs[t]
        for field in fields:
            values = {'pW': w[:12], 'aC': a[:13:3], 'bR': r[:4]}[field]
            assert None not in values
            if {'pW': gust, 'aC': cold, 'bR': any}[field](values):
                wrong.add(t)
    assert wrong == {'2026-10-25'}
    print('J18 all: 390 transitions, 9/130 different, D2->D1 cleared 6, unknown truth 1, hidden 10, wrong hidden 1.')
    transitions = {k: v for k, v in all_transitions.items() if k[0] in complete}
    assert len(transitions) == 303
    assert len({(t, new) for t, old, new in transitions}) == 202
    changes = Counter((transitions[t, 3, 1], transitions[t, 2, 1]) for t in complete)
    assert sum(n for (x, y), n in changes.items() if x != y) == 8
    assert changes['cleared', 'quiet'] == 3 and changes['quiet', 'cleared'] == 1
    assert changes['raised', 'held'] == 4
    assert [transitions['2026-08-29', i, j] for i, j in ((3, 2), (2, 1), (3, 1))] == [
        'cleared', 'quiet', 'cleared']
    assert sum(transitions[t, 2, 1] == 'cleared' for t in complete) == 5
    assert not any(y and transitions[t, 2, 1] == 'cleared' for t, y in complete.items())
    print('J18 303 transitions, 202 projected keys, 8/101 different classifications.')
    # J19. With the latest release missing D2 is the latest remaining score.
    assert sum(complete.values()) == 35
    assert sum(y and active(t, 2) for t, y in complete.items()) == 34
    assert sum(not y and active(t, 2) for t, y in complete.items()) == 43
    print('J19 latest available after skipping D1: 34/35, FP 43.')


def check_return(z, p, obs):
    # J17. Restrict to complete observations of the entire window in question.
    def incidence(end, start, split):
        subset = [o for o in obs.values() if region(o, 0, end) is not None
                  and region(o, start, split) is False]
        return sum(region(o, split, end) for o in subset), len(subset)

    assert incidence(12, 0, 6) == (11, 77)
    assert incidence(18, 0, 12) == (6, 63)
    assert incidence(18, 6, 12) == (9, 74)  # wrong denominator for first onset

    # Paired D1/D2 decisions use independent union for *both* durations.
    # For 18 h use the fixed coefficients from ALGORITHM §3 and the stored
    # mean water equivalent. No data after the forecast are used for fitting.
    fit = {1: (-2.094015857973416, 1.589895019279239),
           2: (-2.0737080386512505, 1.5678199154769494)}
    long = unique(((r['t'], int(r['d'])), r) for r in source(z, 'trip/days')
                  if r['duration'] == '18' and r['k'] == '-10' and r['g'] == '15'
                  and number(r['mm']) == 1)
    assert set(long) == {(t, d) for t in DAYS for d in (1, 2)}
    pairs = defaultdict(dict)
    for (t, d), r in long.items():
        assert offset(r['init'], d) == t
        y = region(obs[t], 0, 18)
        assert r['regional'] == str(y is not None)
        if y is None:
            continue
        assert y == number(r['yall'])
        a, b = fit[d]
        wet18 = 1 / (1 + math.exp(-a - b * math.log1p(number(r['r_mean']))))
        short = p[t, d]
        risk12 = 1 - (1 - votes(short['aWC']) / 51) * (1 - number(short['bR']))
        risk18 = 1 - (1 - votes(r['aWC']) / 51) * (1 - wet18)
        pairs[r['init']][d] = risk12, risk18, y
    both = [(m[1], m[2]) for m in pairs.values() if set(m) == {1, 2}]
    assert len(both) == 84
    assert not (.4 - .3 > .1 + EPS)
    for margin, expected in [(0, [29, 27]), (.1, [29, 29])]:
        counts = []
        for k in (0, 1):
            events = 0
            for first, second in both:
                diff = first[k] - second[k]
                # Exact 1 arises from unanimous W or C, otherwise avoid an
                # ambiguous decision on rounded research intermediates.
                assert first[k] == second[k] == 1 or abs(diff - margin) > 1.1e-8
                chosen = second if diff > margin + EPS else first
                events += chosen[2]
            counts.append(events)
        assert counts == expected, (margin, counts)
    print('J17 onset 11/77, 6/63 (wrong denominator 9/74). 84 pairs: 29/27, 29/29.')


def check_partial(z, p, obs):
    # J25. Thermometer comparison uses 13 T on both sites. Wind is a separate mask.
    masks = [o for o in obs.values() if None not in o[0][:13] + o[1]]
    for require_wind, expected in [(False, (100, 21, 27)), (True, (93, 20, 25))]:
        subset = [o for o in masks if not require_wind or None not in o[2][:12]]
        counts = (len(subset), sum(cold(o[1]) for o in subset),
                  sum(cold(o[0][:13]) for o in subset))
        assert counts == expected, counts
    print('J25 Hut/Adygene: 21/27 on 100 full temperature days, 20/25 on 93 with wind.')

    hut = unique(((r['date'], r['method']), votes(r['joint']))
                 for r in source(z, 'hut/predict')
                 if r['site'] == 'Hut' and r['d'] == '1' and r['k'] == '-10'
                 and r['date'] in obs and r['method'] in ('base', 'half'))
    assert len(hut) == 260
    c = [x for x in obs['2026-12-05'][1] if x is not None]
    assert (len(c), min(c)) == (9, -11.48)
    assert (hut['2026-12-05', 'base'], hut['2026-12-05', 'half']) == (51, 4)

    # J21. Reconstruct facts from the available inputs. An event can be
    # confirmed by a partial trace, but a non-event needs complete coverage.
    for site in ('Adygene', 'Hut'):
        full, confirmed, unknown, losses, uncertain = [], [], [], [], []
        for t, (a, b, w, _) in obs.items():
            t_slots = a[:13:3] if site == 'Adygene' else b
            complete = None not in t_slots + w[:12]
            y = cold(t_slots) or gust(w[:12])
            if site == 'Adygene':
                r = p[t, 1]
                assert r['local'] == str(complete)
                assert number(r['yWC']) == (int(y) if complete else None)
                v0, v1 = votes(r['pWC']), votes(r['aWC'])
            else:
                v0, v1 = hut[t, 'base'], hut[t, 'half']
            flags = (v0 >= 11, v1 >= 11)  # exact cut 20% with 51 members
            delta = int(flags[1]) - int(flags[0])
            if complete:
                full.append((y, flags))
            if y:
                confirmed.append(flags)
                if delta < 0:
                    losses.append(t)
            elif not complete:
                unknown.append(delta)
                if delta:
                    uncertain.append(t)
        y_count = sum(y for y, _ in full)
        hit = [sum(y and f[i] for y, f in full) for i in (0, 1)]
        fp = [sum(not y and f[i] for y, f in full) for i in (0, 1)]
        all_hits = [sum(f[i] for f in confirmed) for i in (0, 1)]
        fixed = all_hits[1] - all_hits[0]
        lower = fixed + sum(min(0, delta) for delta in unknown)
        upper = fixed + sum(max(0, delta) for delta in unknown)
        result = (len(full), y_count, hit, fp, len(confirmed), all_hits,
                  len(unknown), lower, upper)
        if site == 'Adygene':
            assert result == (122, 45, [43, 40], [36, 18], 49, [46, 43], 4, -5, -3), result
            assert losses == ['2026-10-25', '2026-11-19', '2026-12-04']
            assert uncertain == ['2026-10-29', '2026-11-23']
        else:
            assert result == (93, 31, [30, 30], [21, 12], 46, [43, 42], 22, -5, -1), result
            assert losses == ['2026-12-05']
            assert uncertain == ['2026-10-29', '2026-11-04', '2026-11-23', '2026-12-04']
        assert upper < 0  # Both candidates lose hits even in the best completion.
        print(f'J21 {site}: {all_hits[0]} -> {all_hits[1]} / {len(confirmed)}, '
              f'unknown {len(unknown)}, hit delta [{lower}, {upper}].')
        print('  Confirmed losses:', ', '.join(losses))
        print('  Uncertain changes:', ', '.join(uncertain))


def check_service():
    # J21. Synthetic per-day squared losses, exact units of 0.01. A control
    # is required on every evaluated day. This tests the 3% condition only.
    def improvement(rows, use_fallback):
        base = trial = n = fallback = 0
        for control, candidate in rows:
            if control is None:
                continue
            if candidate is None:
                if not use_fallback:
                    continue
                candidate = control
                fallback += 1
            n += 1
            base += control
            trial += candidate
        return n, fallback, Fraction(base - trial, base) if base else None

    rows = [(25, 24), (25, None), (25, None), (25, None)]
    paired = improvement(rows, False)
    service = improvement(rows, True)
    assert paired == (1, 0, Fraction(4, 100))
    assert service == (4, 3, Fraction(1, 100))
    assert service[2] < Fraction(3, 100) <= paired[2]
    assert improvement(rows + [(None, 7)], True) == service
    assert improvement([(0, 0)], True)[2] is None
    assert improvement([(None, 0)], True) == (0, 0, None)
    assert improvement([(100, 97)], True)[2] == Fraction(3, 100)
    print('J21 synthetic: paired 4%, service 1%, 3 fallbacks. Fails the 3% condition.')


def check_valley(syn):
    # J26. Match valley/analyse.py for this archive only. now_recent is used
    # for availability in both series. The direct criterion uses ww itself.
    codes = {61, 71, 77, 80, 81, 83, 85, 95}
    by_date = defaultdict(dict)
    for stamp, row in syn.items():
        t, h = stamp.split()
        if not ('2026-04-02' <= t <= '2026-12-29' and h in
                ('03:00:00', '06:00:00', '09:00:00', '12:00:00')):
            continue
        temp = number(row['tair'])
        recent = number(row['now_recent'])
        if temp is None or recent is None:
            continue
        direct = number(row['ww']) in codes
        by_date[t][h] = temp <= 0 and direct, temp <= 0 and recent > 0
    assert by_date['2026-11-11']['12:00:00'] == (False, True)  # ww=22
    assert [h for h, pair in by_date['2026-12-04'].items() if pair[0]] == ['09:00:00']
    for start, n in [('2026-04-02', 243), ('2026-04-03', 242), ('2026-04-04', 241)]:
        sub = [m for t, m in by_date.items() if start <= t and len(m) == 4]
        assert len(sub) == n
        assert sum(any(pair[0] for pair in m.values()) for m in sub) == 8
    print('J26 38486 direct: 8/241 from 2026-04-04. Earlier starts give 8/243 and 8/242.')


def main():
    if not __debug__:
        raise SystemExit('Assertions are required. Disable Python optimization.')
    p = unique(((r['t'], int(r['d'])), r) for r in reference('probabilities'))
    assert set(p) == {(t, d) for t in DAYS for d in (1, 2, 3)}
    assert all(r['init'] == offset(t, -d) for (t, d), r in p.items())
    with ZipFile(ROOT / 'evidence' / f'{STUDY}.zip') as archive:
        obs, syn = observations(archive)
        for (t, d), r in p.items():
            fact = region(obs[t], 0, 12)
            assert r['regional'] == str(fact is not None), (t, d)
            assert number(r['yall']) == fact, (t, d)
        check_revisions(p, obs)
        check_return(archive, p, obs)
        check_partial(archive, p, obs)
        check_service()
        check_valley(syn)
    print('OK: fixed archive and synthetic checks.')


if __name__ == '__main__':
    main()
