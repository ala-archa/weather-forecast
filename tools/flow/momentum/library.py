"""R5 and the library: library.py <answers> <new library.npz>."""
import glob
import hashlib
import json
import sys

import numpy as np

from page_data import BACK, CUT, N, UNKNOWN, momentum

answers, out = sys.argv[1:]
ground = np.zeros((N, N))
differences = []
for d in (0, 90, 180, 270):
    a, b = (momentum(f"{answers}/cop_{s}_{d:03d}", ground) for s in (60, 40))
    if not a or not b:
        print("R5", d, "is not ready or has not settled")
        continue
    use = ((a[1] | b[1]) & BACK) == 0
    diff = np.abs(np.hypot(*a[0]) - np.hypot(*b[0]))[use]
    differences.append(diff)
    print(f"R5 {d}: median {np.median(diff):.3f}, 95 % {np.percentile(diff, 95):.3f}, cells used {use.mean():.1%}, states {a[2]['result']} {b[2]['result']}")
if len(differences) == 4:
    p = np.percentile(np.concatenate(differences), 95)
    print(f"R5 all: 95 % {p:.3f}, threshold 0.20,", "PASSED" if p <= 0.20 else "FAILED")
directions = np.arange(0, 360, 15)
wind, marks, states = np.full((24, 2, N, N), np.nan, np.float32), np.zeros((24, N, N), np.uint8), []
for k, d in enumerate(directions):
    got = momentum(f"{answers}/cop_60_{d:03d}", ground)
    states.append(got[2] if got else None)
    if got:
        # No number where the calculation does not stand still.
        wind[k] = np.where(got[1] & UNKNOWN, np.nan, got[0])[:, ::-1]
        marks[k] = (got[1] & ~CUT)[::-1]
np.savez_compressed(out, directions=directions, wind=wind, marks=marks)
digest = hashlib.sha256(wind.tobytes() + marks.tobytes()).hexdigest()
speed = np.hypot(wind[:, 0], wind[:, 1])
print("library", sum(s is not None for s in states), "of 24, sha256", digest, "unknown", np.isnan(speed).mean().round(4), "back flow", ((marks & BACK) > 0).mean().round(3))
json.dump({"states": dict(zip(map(int, directions), states)), "sha256": digest}, open(out + ".json", "w"), indent=1)
