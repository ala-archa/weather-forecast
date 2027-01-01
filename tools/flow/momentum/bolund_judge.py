"""R4: bolund_judge.py <mine.json> <directory with Dir_270.dat and Dir_239.dat>. Sonics at 5 m, horizontal speed over that of M0."""
import json
import sys

import numpy as np

mine, folder = json.load(open(sys.argv[1])), sys.argv[2]
errors = {"momentum": [], "mass": []}
for d in ("270", "239"):
    rows = {r[0]: [float(v) for v in r[1:]] for r in map(str.split, open(f"{folder}/Dir_{d}.dat")) if r and r[0].startswith("M")}
    speed = {n: np.hypot(*rows[f"{n}Z05S"][7:9]) for n in (f"M{i}" for i in range(9)) if rows[f"{n}Z05S"][1] > 0}
    print(d, "masts without data:", [f"M{i}" for i in range(9) if f"M{i}" not in speed])
    here = {k: [] for k in errors}
    for n in [n for n in speed if n != "M0"]:
        true = speed[n] / speed["M0"]
        for k in errors:
            here[k].append(mine[d][k][n] - true)
        print(f"  {n} samples {rows[n + 'Z05S'][1]:.0f} measured {true:.2f} momentum {mine[d]['momentum'][n]:.2f} mass {mine[d]['mass'][n]:.2f}")
    for k in errors:
        errors[k] += here[k]
        print(f"  {k}: RMSE {np.sqrt(np.mean(np.square(here[k]))):.3f}, bias {np.mean(here[k]):+.3f}")
rms = {k: np.sqrt(np.mean(np.square(v))) for k, v in errors.items()}
ok = rms["momentum"] <= 0.20 and rms["momentum"] < rms["mass"]
print(f"R4: {len(errors['mass'])} points, momentum {rms['momentum']:.3f}, mass {rms['mass']:.3f}, threshold 0.20 and below mass,", "PASSED" if ok else "FAILED")
