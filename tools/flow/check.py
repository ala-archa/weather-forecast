"""P1-P4 of PROTOCOL.md: check.py <directory with the files of the Askervein benchmark>."""
import csv
import sys

import numpy as np
from scipy.interpolate import griddata

from mass import sheltered, solve

flat, facts = solve(np.zeros((40, 40)), 30.0)
print("P1 flat", np.abs(flat - np.eye(2)[..., None, None]).max(), facts)
slope, facts = solve(np.tile(np.arange(40) * 6.0, (40, 1)), 30.0)
print("P1 slope 11 deg, middle", slope[:, :, 20, 20].round(3).tolist(), facts)


def hill(dx, high=200.0, half=400.0, size=4800.0):
    at = (np.arange(int(size / dx)) + 0.5) * dx - size / 2
    r2 = at[None] ** 2 + at[:, None] ** 2
    return high / (1 + r2 / half**2) ** 1.5, at


found = {}
for dx, first, growth in ((120.0, 40.0, 1.5), (60.0, 20.0, 1.25), (30.0, 10.0, 1.118)):
    z, at = hill(dx)
    # The same height above the ground is compared, so the first layer is a part of the answer.
    m, facts = solve(z, dx, first=20.0, growth=growth, top=2400.0)
    block = int(120 / dx)
    size = m.shape[-1] // block
    found[dx] = m.reshape(2, 2, size, block, size, block).mean((3, 5))
    print("P2", dx, "top of the hill", m[0, 0].max().round(3), facts)
middle = slice(10, 30)
far = [np.sqrt(((found[a] - found[30.0])[..., middle, middle] ** 2).mean()) for a in (120.0, 60.0)]
# With the finest grid instead of the truth order p gives 4^p-1 over 2^p-1, that is 2^p+1.
print("P2 differences", far, "order", np.log2(max(far[0] / far[1] - 1, 1e-9)))

top = sys.argv[1]
xyz = []
with open(f"{top}/askervein_elevation-roughness.map") as file:
    lines = file.read().splitlines()[4:]
at = 0
while at < len(lines):
    head = lines[at].split()
    at += 1
    if not head:
        continue
    count, height = int(head[-1]), float(head[0])
    values = []
    while len(values) < 2 * count:
        values += [float(v) for v in lines[at].split()]
        at += 1
    # Two numbers before the count are the roughness at both sides, three have the height too.
    if len(head) in (2, 4):
        xyz.append(np.column_stack([np.array(values).reshape(-1, 2), np.full(count, height)]))
xyz = np.concatenate(xyz)
print("P3 points of the map", len(xyz), xyz.min(0), xyz.max(0))
rows = {}
with open(f"{top}/askervein_validation1.txt") as file:
    for row in csv.DictReader(file):
        if row["H(m)"] == "10" and row["S(m/s)"] != "-999":
            rows.setdefault(row["Name"].split(" ")[0], []).append([float(row[k]) for k in ("X(m)", "Y(m)", "Z(m)", "FSR")])
rows = {name: np.mean(v, 0) for name, v in rows.items() if name != "RS"}
import re
towards = np.radians(210 + 180)
to = np.array([np.sin(towards), np.cos(towards)])
center = rows["HT"][:2]
for dx in (30.0, 15.0):
    half = 3000.0
    axis = (np.arange(int(2 * half / dx)) + 0.5) * dx - half
    x, y = np.meshgrid(center[0] + axis, center[1] + axis)
    z = griddata(xyz[:, :2], xyz[:, 2], (x, y), method="linear")
    z = np.where(np.isnan(z), griddata(xyz[:, :2], xyz[:, 2], (x, y), method="nearest"), z)
    for z0 in (0.03, 0.01):
        m, facts = solve(z, dx, z0=z0)
        speed = np.hypot(*np.einsum("abij,b->aij", m, to))
        shade = sheltered(z, dx, *to)
        out = []
        for name, (px, py, pz, fsr) in rows.items():
            c, r = int((px - center[0] + half) // dx), int((py - center[1] + half) // dx)
            lee = bool(re.fullmatch(r"(A?ANE)(\d+)", name)) and int(re.sub(r"\D", "", name)) >= 20
            out.append((name, lee, z[r, c] - pz, 1 + fsr, speed[r, c], shade[r, c]))
        good = np.array([(o, s) for _, lee, _, o, s, _ in out if not lee])
        bad = np.array([(o, s, a) for _, lee, _, o, s, a in out if lee])
        rmse = lambda a, b: float(np.sqrt(((a - b) ** 2).mean()))
        print(f"P3 dx {dx} z0 {z0}: points {len(good)}, RMSE {rmse(*good.T):.3f}, flat {rmse(good[:, 0], 1.0):.3f}, "
              f"HT {speed[int(half // dx), int(half // dx)]:.2f}; lee RMSE {rmse(bad[:, 0], bad[:, 1]):.3f}, "
              f"flat {rmse(bad[:, 0], 1.0):.3f}", facts)
    for one in out:
        print("  ", one[0], "lee" if one[1] else "", *(round(float(v), 2) for v in one[2:]))
