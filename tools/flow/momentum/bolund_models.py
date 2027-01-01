"""Speeds at the masts of Bolund over the speed at M0, both methods, written before the measurements are opened:
bolund_models.py <answers> <new json>."""
import glob
import json
import os
import sys

import numpy as np
from scipy.interpolate import RegularGridInterpolator

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
from case import level
from mass import solve

# Risø-R-1658, section 4.8: sonics nearest to 5 m, height over the ground, x, y.
MASTS = {"M0": (5.0, -181.3, -102.5), "M1": (5.1, -52.4, -31.0), "M2": (5.1, -34.8, -21.1), "M3": (5.0, 3.2, 0.0), "M4": (4.4, 51.5, 30.6),
         "M5": (5.2, 1.5, -48.9), "M6": (4.9, -46.1, 0.2), "M7": (5.0, -66.9, 0.0), "M8": (4.7, 92.0, -0.1)}
answers, out = sys.argv[1:]
assert not os.path.exists(out), "the answer is written once"
mid = lambda a: (a[1:] + a[:-1]) / 2
result = {}
for d in (270, 239):
    folder = f"{answers}/bolund_{d}"
    state = json.load(open(f"{folder}/state.json"))
    near = sorted(glob.glob(f"{folder}/near_*.bin"))[-4:]
    speeds = {}
    for name, (high, x, y) in MASTS.items():
        f, mesh = level(folder, near, high)
        at = lambda a: RegularGridInterpolator((mid(mesh["y"]), mid(mesh["x"])), a)((y, x)).item()
        u, v = at(f.mean(0)[0]), at(f.mean(0)[1])
        speeds[name] = (np.hypot(u, v), u * mesh["flow"][0] + v * mesh["flow"][1] < 0)
    # The scheme of mass wants one step: 2 m on the hill with its surroundings, the same mesh of ground.
    px, py = np.arange(-199, 200, 2.0), np.arange(-149, 150, 2.0)
    ground = RegularGridInterpolator((mesh["y"], mesh["x"]), mesh["ground"])(tuple(np.meshgrid(py, px, indexing="ij")))
    m, _ = solve(ground, 2.0, z0=0.0003, first=10.0, growth=1.2, top=120.0)
    wind = np.hypot(*np.einsum("abij,b->aij", m, mesh["flow"]))
    here = {n: RegularGridInterpolator((py, px), wind)((y, x)).item() for n, (_, x, y) in MASTS.items()}
    result[d] = {"state": state["result"], "momentum": {n: s / speeds["M0"][0] for n, (s, _) in speeds.items()},
                 "back": [n for n, (_, b) in speeds.items() if b], "mass": {n: s / here["M0"] for n, s in here.items()}}
    print(d, json.dumps(result[d], default=float))
json.dump(result, open(out, "w"), default=float, indent=1)
