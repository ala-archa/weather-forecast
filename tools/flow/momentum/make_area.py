"""Cases of the product area: make_area.py <new directory> <step> <limit of slope> <direction>...

With FLOW_AREA=235 the square is the one of 235 cells, 1 km wider to every side, and the cases are named new_*.
With FLOW_HMA=<directory of HMA sheets> the terrain is that of crests.py and the cases are named hma_*.
Needs the GLO-30 sheet of the specification."""
import os
import sys

import numpy as np
from scipy.interpolate import RegularGridInterpolator

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
from case import axis, gentle, steepest, write
from terrain import NORTH, WEST, warp

out, step, limit, *directions = sys.argv[1:]
step, limit = float(step), float(limit)
WIDE = os.environ.get("FLOW_AREA") == "235"
if WIDE:
    WEST, NORTH = WEST - 1020, NORTH + 1020
SIDE = (235 if WIDE else 167) * 30.0
home = os.path.join(os.path.dirname(os.path.abspath(__file__)), "../../..")
# 20 m is fine enough to be averaged over the mesh of 40 m.
box = (WEST - 5100, NORTH - SIDE - 5100, WEST + SIDE + 5100, NORTH + 5100)
sheet = f"{home}/doc/ala-archa-rust-spec-v1.0/geo/data/cop_all.tif"
HMA = os.environ.get("FLOW_HMA")
z = warp(sheet, box, 20.0, "cubicspline")
assert np.isfinite(z).all(), "the terrain does not cover the area"
from scipy.ndimage import gaussian_filter
# The mean over a cell of the mesh instead of a point of it.
z = gaussian_filter(z, step / 20.0 / np.sqrt(12), mode="nearest")
at = lambda n, start: start + (np.arange(n) + 0.5) * 20.0
shape = RegularGridInterpolator((at(z.shape[0], box[1]), at(z.shape[1], box[0])), z)
low, high = (WEST, NORTH - SIDE), (WEST + SIDE, NORTH)
# The middle is a whole number of steps wider than the area with its border of 1.5 km.
count = int(np.ceil((SIDE + 3000) / step))
pad = (count * step - SIDE) / 2
x = axis(low[0] - pad, high[0] + pad, low[0] - 5000, high[0] + 5000, step, 200.0)
y = axis(low[1] - pad, high[1] + pad, low[1] - 5000, high[1] + 5000, step, 200.0)
gx, gy = np.meshgrid(x, y)
ground = shape(np.stack([gy, gx], -1))
if HMA:
    from crests import fine_surface, nodes
    fine, _, known = fine_surface(sheet, HMA, box)
    ground, crest, _ = nodes(fine, box, step, gx, gy)
    print(f"HMA, gaps {1 - known.mean():.1%}, crests {crest.mean():.1%} of the nodes")
border = np.minimum(np.minimum(gx - x[0], x[-1] - gx), np.minimum(gy - y[0], y[-1] - gy))
# The plane stands at the height of what it replaces, every node weighs as its area.
weight = np.gradient(x)[None] * np.gradient(y)[:, None]
ring = (border < 3000) & (border > 1000)
order = np.argsort(ground[ring])
base = ground[ring][order][np.searchsorted(np.cumsum(weight[ring][order]), weight[ring].sum() / 2)]
s = np.clip((border - 1000) / 2000, 0, 1)
ground = base + s * s * (3 - 2 * s) * (ground - base)
lower, turns = gentle(ground, x, y, limit)
inside = (gx > low[0]) & (gx < high[0]) & (gy > low[1]) & (gy < high[1])
moved = np.abs(lower - ground)[inside]
print(f"{'HMA' if HMA else 'GLO-30'}, {step:g} m: plane at {base:.0f} m, steepest {np.degrees(np.arctan(steepest(ground, x, y).max())):.0f} deg, "
      f"in the area moved over 5 m {(moved > 5).mean():.1%}, over 20 m {(moved > 20).mean():.1%}, most {moved.max():.0f} m, turns {turns}")
watch = [(low[0] + a, low[1] + b) for a in range(30, int(SIDE) - 10, 90) for b in range(30, int(SIDE) - 10, 90)]
# A wake that reaches the side of outflow feeds itself there, so it gets room to end over the plane.
LEE = 20000.0
steps = [200.0]
while sum(steps) < LEE:
    steps.append(min(steps[-1] * 1.1, 1000.0))
tail = np.cumsum(np.array(steps) * LEE / sum(steps))


def with_room(d):
    """Nodes and ground with the plane drawn out on the lee sides."""
    along = np.sin(np.radians(d + 180)), np.cos(np.radians(d + 180))
    axes, pads = [], []
    for nodes, a in ((x, along[0]), (y, along[1])):
        before, after = a < -1e-9, a > 1e-9
        axes.append(np.concatenate([nodes[0] - tail[::-1] if before else [], nodes, nodes[-1] + tail if after else []]))
        pads.append((len(tail) * before, len(tail) * after))
    return *axes, np.pad(lower, pads[::-1], constant_values=base)


angle = lambda d: f"{int(float(d)):03d}" + ("" if float(d) % 1 == 0 else f"{float(d) % 1:g}"[1:])
for d in directions:
    name = f"{'hma' if HMA else 'new' if WIDE else 'cop'}_{step:g}_{angle(d)}"
    cells = write(f"{out}/{name}", *with_room(float(d)), 4.0, 6000.0, float(d), 0.03, watch=watch)
    with open(f"{out}/{name}/base.txt", "w") as file:
        file.write(f"{base}\n")
    print(name, cells, "cells")
