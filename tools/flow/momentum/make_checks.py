"""Cases of R1-R4: make_checks.py <new directory> <Askervein files> <Bolund files> [names]."""
import csv
import sys

import numpy as np
from scipy.interpolate import RegularGridInterpolator, griddata

from case import axis, gentle, steepest, write

out, askervein, bolund, *only = sys.argv[1:]


def put(name, x, y, ground, *args, **how):
    if only and name not in only:
        return
    lower, turns = gentle(ground, x, y)
    moved = np.abs(lower - ground)
    cells = write(f"{out}/{name}", x, y, lower, *args, **how)
    print(name, cells, "cells, steepest before", np.degrees(np.arctan(steepest(ground, x, y).max())).round(1),
          "nodes moved over 1 m", int((moved > 1).sum()), "most", moved.max().round(1), "turns", turns)


x = np.arange(0, 15000.1, 60)
put("r1_60", x, np.arange(0, 600.1, 60), np.zeros((11, len(x))), 4.0, 6000.0, 270, 0.03, watch=[(a, 300) for a in range(200, 15000, 500)])
x = np.arange(0, 6000.1, 20)
put("r1_20", x, np.arange(0, 200.1, 20), np.zeros((11, len(x))), 1.5, 1500.0, 270, 0.03, watch=[(a, 100) for a in range(100, 6000, 200)])


def contours(path):
    lines, xyz, at = open(path).read().splitlines()[4:], [], 0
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
    return np.concatenate(xyz)


def eased(s):
    s = np.clip(s, 0, 1)
    return s * s * (3 - 2 * s)


if not only or "askervein" in only:
    xyz = contours(f"{askervein}/askervein_elevation-roughness.map")
    points = {}
    for r in csv.DictReader(open(f"{askervein}/askervein_validation1.txt")):
        if r["H(m)"] == "10" and r["S(m/s)"] != "-999":
            points[r["Name"].split(" ")[0]] = (float(r["X(m)"]), float(r["Y(m)"]))
    cx, cy = points["HT"]
    x = axis(cx - 1200, cx + 1200, cx - 4000, cx + 4000, 20.0, 100.0)
    y = axis(cy - 1200, cy + 1200, cy - 4000, cy + 4000, 20.0, 100.0)
    gx, gy = np.meshgrid(x, y)
    z = griddata(xyz[:, :2], xyz[:, 2], (gx, gy))
    z = np.where(np.isnan(z), griddata(xyz[:, :2], xyz[:, 2], (gx, gy), method="nearest"), z)
    far = np.maximum(np.abs(gx - cx), np.abs(gy - cy))
    # RS stands 2.8 km from the top, so the ground stays true to 3 km and is flat at the edge.
    base = np.median(z[(far > 3000)])
    share = eased((4000 - far) / 900)
    put("askervein", x, y, base + share * (z - base), 1.5, 1500.0, 210, 0.03, watch=list(points.values()))

if not only or any(n.startswith("bolund") for n in only):
    def grid(path):
        with open(path) as file:
            file.readline()
            nx, ny = map(int, file.readline().split())
            (x0, x1), (y0, y1) = (tuple(map(float, file.readline().split())) for _ in range(2))
            file.readline()
            a = np.array(file.read().split(), float).reshape(ny, nx)
        return RegularGridInterpolator((np.linspace(y0, y1, ny), np.linspace(x0, x1, nx)), a, bounds_error=False, fill_value=None), a

    shape, z = grid(f"{bolund}/bolund_orography/Bolund.grd")
    rough, _ = grid(f"{bolund}/bolund_orography/Bolund_roughness.grd")
    print("Bolund heights", z.min(), z.max(), "edges", z[0].max(), z[-1].max(), z[:, 0].max(), z[:, -1].max())
    x = axis(-90, 110, -300, 300, 1.0, 10.0)
    y = axis(-70, 70, -250, 250, 1.0, 10.0)
    inside = lambda a, b: np.stack([np.clip(b, -131.9, 117.9), np.clip(a, -97.9, 191.9)], -1)
    gx, gy = np.meshgrid(x, y)
    ground = shape(inside(gx, gy))
    mx, my = np.meshgrid((x[1:] + x[:-1]) / 2, (y[1:] + y[:-1]) / 2)
    land = np.where(rough(inside(mx, my)) > 0.005, 0.015, 0.0003)
    edge = np.minimum(300 - np.abs(gx), 250 - np.abs(gy))
    # A flat rim of water height, as the inlet needs.
    ground = z.min() + eased(edge / 60) * (ground - z.min())
    for direction in (270, 239):
        put(f"bolund_{direction}", x, y, ground, 0.2, 120.0, direction, 0.0003, ground_z0=land, ready=5.0, near=18,
            watch=[(a, b) for a in range(-80, 100, 12) for b in range(-50, 51, 12)])
