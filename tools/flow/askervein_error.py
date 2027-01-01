"""Exploration, not a check: where the error at Askervein comes from. askervein_error.py <directory of the benchmark>.

No line here counts for P3: the parameters are changed after the answer is known."""
import csv
import sys

import numpy as np
from scipy.interpolate import griddata

from mass import solve

top = sys.argv[1]
lines = open(f"{top}/askervein_elevation-roughness.map").read().splitlines()[4:]
xyz, at = [], 0
while at < len(lines):
    head = lines[at].split()
    at += 1
    if not head:
        continue
    count, values = int(head[-1]), []
    while len(values) < 2 * count:
        values += [float(v) for v in lines[at].split()]
        at += 1
    if len(head) in (2, 4):
        xyz.append(np.column_stack([np.array(values).reshape(-1, 2), np.full(count, float(head[0]))]))
xyz = np.concatenate(xyz)
rows = {}
for r in csv.DictReader(open(f"{top}/askervein_validation1.txt")):
    if r["H(m)"] == "10" and r["S(m/s)"] != "-999":
        rows.setdefault(r["Name"].split(" ")[0], []).append([float(r[k]) for k in ("X(m)", "Y(m)", "FSR")])
rows = {k: np.mean(v, 0) for k, v in rows.items() if k != "RS"}
names = list(rows)
place = np.array([rows[n][:2] for n in names])
seen = 1 + np.array([rows[n][2] for n in names])
group = np.array(["ridge" if n in ("HT", "CP") or n.startswith(("BNW", "BSE")) and n not in ("BSE100", "BSE110", "BSE150", "BSE170")
                  else "lee" if n.startswith(("ANE", "AANE")) and n not in ("ANE10", "AANE10") else "windward" for n in names])
to = np.array([np.sin(np.radians(30)), np.cos(np.radians(30))])
center = rows["HT"][:2]
for title, half, dx, how in (("as in P3", 3000.0, 30.0, dict(z0=0.03)), ("wider area", 4500.0, 30.0, dict(z0=0.03)),
                             ("thin first layer: the answer is at 5 m, not at 10 m", 3000.0, 30.0, dict(z0=0.03, first=10.0)),
                             ("no shear", 3000.0, 30.0, dict(sheared=False)),
                             ("half of vertical ease", 3000.0, 30.0, dict(z0=0.03, vertical=0.5))):
    axis = (np.arange(int(2 * half / dx)) + 0.5) * dx - half
    x, y = np.meshgrid(center[0] + axis, center[1] + axis)
    z = griddata(xyz[:, :2], xyz[:, 2], (x, y))
    z = np.where(np.isnan(z), griddata(xyz[:, :2], xyz[:, 2], (x, y), method="nearest"), z)
    m, _ = solve(z, dx, **how)
    speed = np.hypot(*np.einsum("abij,b->aij", m, to))
    if how.get("first"):
        speed = speed / speed[5:20, 5:20].mean()
    cell = lambda p: tuple(((np.asarray(p) - center + half) // dx).astype(int)[::-1])
    mine = np.array([speed[cell(p)] for p in place])
    rs = speed[cell((74300, 20980))]
    out = {g: (round(float(np.sqrt(((mine - seen)[group == g] ** 2).mean())), 3), round(float((mine - seen)[group == g].mean()), 3), int((group == g).sum()))
           for g in ("windward", "ridge", "lee")}
    good = group != "lee"
    link = np.polyfit(seen[good] - 1, mine[good] - 1, 1)
    print(f"{title}: at RS {rs:.3f}; RMSE, bias, points {out}; divided by RS, P3 points {np.sqrt(((mine / rs - seen)[good] ** 2).mean()):.3f}; "
          f"slope of speed-up {link[0]:.2f}, offset {link[1]:+.2f}, corr {np.corrcoef(seen[good], mine[good])[0, 1]:.2f}; "
          f"left after the best scale {np.std(mine[good] - np.polyval(link, seen[good] - 1)) / link[0]:.3f}", flush=True)
