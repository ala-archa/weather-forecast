"""Why the direction fails: how the measured wind turns with the hour of the day. thermal.py <wind directory>."""
import csv
import gzip
import sys

import numpy as np

rows = [r for r in csv.DictReader(gzip.open(f"{sys.argv[1]}/observations.csv.gz", "rt"))
        if r["speed"] and r["direction"] and r["utc"] >= "2026-11"]
for site in ("Adygene", "Golubin-B"):
    a = np.array([[(int(r["utc"][11:13]) + 6) % 24, float(r["speed"]), float(r["direction"])] for r in rows if r["site"] == site])
    print(site)
    for name, low, high in (("day 11-17", 11, 17), ("night 22-07", 22, 7)):
        inside = (a[:, 0] >= low) & (a[:, 0] <= high) if low < high else (a[:, 0] >= low) | (a[:, 0] <= high)
        w = a[inside & (a[:, 1] > 1)]
        u, v = -np.sin(np.radians(w[:, 2])).mean(), -np.cos(np.radians(w[:, 2])).mean()
        print(f"  {name}: n {len(w)}, mean {w[:, 1].mean():.1f} m/s, from {np.degrees(np.arctan2(-u, -v)) % 360:.0f} deg, steadiness {np.hypot(u, v):.2f}",
              "by sectors of 90 deg from N", (np.bincount((((w[:, 2] + 45) % 360) // 90).astype(int), minlength=4) / len(w)).round(2).tolist())
