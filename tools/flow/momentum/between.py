"""How wrong is a direction made out of its neighbours: between.py <answers>. Directions every 30 degrees, every second one is left out."""
import sys

import numpy as np

from page_data import BACK, N, momentum

answers = sys.argv.pop()
got = {d: momentum(f"{answers}/cop_240_{d:03d}", np.zeros((N, N))) for d in range(0, 360, 30)}
print("no answer:", [d for d, g in got.items() if g is None])
along = lambda d: np.array([np.sin(np.radians(d + 180)), np.cos(np.radians(d + 180))])


def parts(d):
    """Shares of the wind along the inlet and across it, so the turn of the inlet itself is not interpolated."""
    w, a = got[d][0], along(d)
    return np.array([w[0] * a[0] + w[1] * a[1], -w[0] * a[1] + w[1] * a[0]])


def report(name, pairs):
    speed, turn, all_ = [], [], []
    for d, left, right in pairs:
        if any(got.get(k % 360) is None for k in (d, left, right)):
            continue
        mid, true = (parts(left % 360) + parts(right % 360)) / 2, parts(d)
        e = np.abs(np.hypot(*mid) - np.hypot(*true))
        angle = np.abs(np.degrees(np.angle((mid[0] + 1j * mid[1]) / (true[0] + 1j * true[1]))))
        out = ~np.logical_or.reduce([(got[k % 360][1] & BACK) > 0 for k in (d, left, right)])
        speed.append((d, np.median(e), np.percentile(e, 95), np.percentile(e[out], 95), out.mean(), e[N - 18, 25]))
        turn.append(np.percentile(angle[np.hypot(*true) > 0.3], 95))
        all_.append(e[out])
    print(name)
    for s, t in zip(speed, turn):
        print("  %3d: median %.3f, 95 %% %.3f, outside back flow 95 %% %.3f on %.0f %% of cells, hut %.2f, direction 95 %% %.0f deg" % (*s[:4], 100 * s[4], s[5], t))
    print("  together outside back flow: 95 %% %.3f" % np.percentile(np.concatenate(all_), 95))


report("made from neighbours 30 deg away (library of 6)", [(d, d - 30, d + 30) for d in range(0, 360, 30)])
report("made from neighbours 60 deg away (library of 3)", [(d, d - 60, d + 60) for d in range(0, 360, 30)])
