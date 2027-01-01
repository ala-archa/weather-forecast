"""R1-R3 of PROTOCOL-2.md: judge.py <answers> <directory with the files of the Askervein benchmark>."""
import csv
import glob
import json
import re
import sys

import numpy as np
from scipy.interpolate import RegularGridInterpolator

from case import level

answers, askervein = sys.argv[1:]
mid = lambda a: (a[1:] + a[:-1]) / 2


def answer(case, height):
    """Mean of the last four records at a height, over the inlet at 10 m. None without an answer."""
    folder = f"{answers}/{case}"
    try:
        with open(f"{folder}/state.json") as file:
            state = json.load(file)
    except FileNotFoundError:
        state = {}
    print(f"{case}: {state.get('result', 'not ready')}, steps {max(map(int, state.get('change', {0: 0})))}")
    if state.get("result") not in ("settled", "sways"):
        return None
    return level(folder, sorted(glob.glob(f"{folder}/near_*.bin"))[-4:], height)


worst = []
for case in ("r1_60", "r1_20"):
    got = answer(case, 10.0)
    if got:
        fields, mesh = got
        # The wind blows from the west: the last column of cells against the speed that comes in, 1 at 10 m.
        ends = fields.mean(0)[0][:, -1]
        inside = fields.mean(0)[0]
        worst.append(np.abs(ends - 1).max())
        print(f"  10 m at the outlet {ends.min():.4f}..{ends.max():.4f}, the farthest from 1 on the way {np.abs(inside - 1).max():.4f}")
if len(worst) == 2:
    print(f"R1: {max(worst):.2%}, threshold 2 %,", "PASSED" if max(worst) <= 0.02 else "FAILED")

got = answer("askervein", 10.0)
if got:
    fields, mesh = got
    speed = np.hypot(fields.mean(0)[0], fields.mean(0)[1])
    along = np.einsum("c...,c->...", fields.mean(0)[:2], mesh["flow"])
    spread = np.ptp(np.hypot(fields[:, 0], fields[:, 1]), axis=0)
    at = lambda a, x, y: RegularGridInterpolator((mid(mesh["y"]), mid(mesh["x"])), a)((y, x)).item()
    rows, missing = {}, set()
    with open(f"{askervein}/askervein_validation1.txt") as file:
        for r in csv.DictReader(file):
            if r["H(m)"] == "10":
                name = r["Name"].split(" ")[0]
                if r["S(m/s)"] == "-999":
                    missing.add(name)
                else:
                    rows.setdefault(name, []).append([float(r[k]) for k in ("X(m)", "Y(m)", "FSR")])
    rows = {name: np.mean(v, 0) for name, v in rows.items()}
    reference = at(speed, *rows.pop("RS")[:2])
    table = []
    for name, (x, y, fsr) in rows.items():
        # The same rule as in P3 and P4.
        lee = bool(re.fullmatch(r"A?ANE\d+", name)) and int(re.sub(r"\D", "", name)) >= 20
        table.append((name, lee, 1 + fsr, at(speed, x, y) / reference, at(along, x, y) < 0, at(spread, x, y)))
    rmse = lambda part: float(np.sqrt(np.mean([(o - s) ** 2 for _, _, o, s, _, _ in part])))
    flat = lambda part: float(np.sqrt(np.mean([(o - 1) ** 2 for _, _, o, _, _, _ in part])))
    bias = lambda part: float(np.mean([s - o for _, _, o, s, _, _ in part]))
    fair, lee = [t for t in table if not t[1]], [t for t in table if t[1]]
    assert (len(fair), len(lee)) == (30, 6), (len(fair), len(lee))
    print(f"reference mast RS {reference:.3f} of the inlet; no measurement at {sorted(missing - set(rows))}")
    print(f"R2: {len(fair)} points, RMSE {rmse(fair):.3f}, bias {bias(fair):+.3f}, flat {flat(fair):.3f}, threshold 0.15,", "PASSED" if rmse(fair) <= 0.15 else "FAILED")
    print(f"R3: {len(lee)} points, RMSE {rmse(lee):.3f}, bias {bias(lee):+.3f}, flat {flat(lee):.3f}, threshold 0.20 and below flat,",
          "PASSED" if rmse(lee) <= 0.20 and rmse(lee) < flat(lee) else "FAILED")
    for name, is_lee, o, s, back, wide in table:
        print(f"  {name:8} {'lee' if is_lee else '   '} measured {o:.2f} mine {s:.2f} {s - o:+.2f}{' back flow' if back else ''}{' unknown' if wide > 0.15 else ''}")
