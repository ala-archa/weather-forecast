"""Numbers and pictures of the matrices: compare.py <terrain.npz> <area.npz> <directory for pictures>."""
import sys

import matplotlib
matplotlib.use("Agg")
import matplotlib.pyplot as plt
import numpy as np
from scipy.ndimage import distance_transform_edt, gaussian_filter, uniform_filter

from mass import sheltered

t, a = np.load(sys.argv[1]), np.load(sys.argv[2])
WAYS = {"N": 0, "E": 90, "S": 180, "W": 270}


def to(degrees):
    r = np.radians(degrees + 180)
    return np.array([np.sin(r), np.cos(r)])


def factor(m, way):
    return np.hypot(*np.einsum("abij,b->aij", m, to(way)))


def halves(x):
    return x.reshape(*x.shape[:-2], x.shape[-2] // 2, 2, x.shape[-1] // 2, 2).mean((-3, -1))


def forms(z, dx):
    """Ridge: high above the mean within 300 m. Pass: a maximum along one line, a minimum along the other."""
    index = z - uniform_filter(z, int(600 / dx), mode="nearest")
    s = gaussian_filter(z, 60 / dx, mode="nearest")
    gy, gx = np.gradient(s, dx)
    gyy, gyx = np.gradient(gy, dx)
    gxy, gxx = np.gradient(gx, dx)
    both = gxx * gyy - gxy * gyx
    slope = np.degrees(np.arctan(np.hypot(gx, gy)))
    return {"ridge": index > 40, "pass": (both < -1e-6) & (slope < 15) & (index > -20), "hollow": index < -40}, slope


inside = (slice(100, 267), slice(100, 267))
z = t["wide_cop"]
kinds, slope = forms(z, 30.0)
print("slope of the area", np.percentile(slope[inside], (5, 50, 95)).round(), "over 35 deg", (slope[inside] > 35).mean().round(2))
hut = (166 - 17, 25)
# The cirque of the hut: 500 m around it.
rr, cc = np.mgrid[:167, :167]
cirque = np.hypot(rr - hut[0], cc - hut[1]) * 30 < 500
groups = {"all": np.ones((167, 167), bool), **{k: v[inside] for k, v in kinds.items()}, "cirque": cirque}
print("cells", {k: int(v.sum()) for k, v in groups.items()})
print("factor, 5 50 95 %")
for name in ("wide_cop", "wide_hma", "wide_cop_stable"):
    for group, mask in groups.items():
        print(f"  {name:16} {group:8}", {w: np.percentile(factor(a[name], d)[inside][mask], (5, 50, 95)).round(2).tolist() for w, d in WAYS.items()})
    f = np.stack([factor(a[name], d)[inside] for d in range(0, 360, 10)])
    print("  over 2:", (f > 2).mean().round(3), "over 1.5:", (f > 1.5).mean().round(3), "max", f.max().round(2), "hut", f[:, hut[0], hut[1]].round(2).tolist()[::9])


def change(x, y):
    return np.stack([np.abs(factor(x, d) - factor(y, d)) for d in range(0, 360, 30)])


def table(title, diff, masks):
    print(title, {k: f"{(diff[:, m] > .15).mean():.1%} (p95 {np.percentile(diff[:, m], 95):.2f})" for k, m in masks.items() if m.any()})


table("HMA against GLO-30, 30 m", change(a["wide_cop"], a["wide_hma"])[:, inside[0], inside[1]], groups)
table("stable against neutral", change(a["wide_cop"], a["wide_cop_stable"])[:, inside[0], inside[1]], groups)
narrow = change(a["wide_cop"][:, :, 50:-50, 50:-50], a["narrow_cop"])[:, 50:-50, 50:-50]
table("border 1.5 km against 3 km", narrow, groups)
rim = np.ones((167, 167), bool)
rim[17:-17, 17:-17] = False
table("  within 500 m of the edge", narrow, {"rim": rim, "inner": ~rim})

core = (slice(15, -15), slice(15, -15))
near30 = halves(t["near_cop"])
nk, ns = forms(near30, 30.0)
ng = {"all": np.ones((90, 90), bool), **{k: v[core] for k, v in nk.items()}}
print("near cells", {k: int(v.sum()) for k, v in ng.items()})
for title, x, y in (("15 m HMA against 15 m GLO-30", "near_hma", "near_cop"),
                    ("15 m HMA against 30 m HMA", "near_hma", "near_hma30"),
                    ("15 m HMA against the same smoothed over 30 m", "near_hma", "near_hma_smooth")):
    left = halves(a[x])
    right = a[y] if y == "near_hma30" else halves(a[y])
    table(title, change(left, right)[:, core[0], core[1]], ng)

# False speed at the seam: the change of the factor from a cell to its neighbour.
known = t["wide_known"]
gap = distance_transform_edt(known) * 30
into = distance_transform_edt(~known) * 30
area = np.zeros(z.shape, bool)
area[60:-60, 60:-60] = True
seam = area & ((gap <= 60) & known | (into <= 60) & ~known)
deep = area & (gap > 250)
steps = {}
for name in ("wide_cop", "wide_hma"):
    f = np.stack([factor(a[name], d) for d in range(0, 360, 30)])
    steps[name] = np.maximum(np.abs(np.gradient(f, axis=1)), np.abs(np.gradient(f, axis=2)))
bins = np.digitize(slope, (10, 20, 30, 40))
for name, s in steps.items():
    seams = np.percentile(s[:, seam], 95)
    # The gaps are at the cliffs, so the comparison keeps the same share of every slope.
    weights = np.bincount(bins[seam], minlength=5) / seam.sum()
    pairs = [(np.percentile(s[:, seam & (bins == b)], 95), np.percentile(s[:, deep & (bins == b)], 95)) for b in range(5)]
    print("seam", name, "p95", seams.round(3), "deep", np.percentile(s[:, deep], 95).round(3), "by slope",
          [tuple(np.round(p, 3).tolist()) for p in pairs], "ratio at equal slopes", (sum(w * p[0] for w, p in zip(weights, pairs)) / sum(w * p[1] for w, p in zip(weights, pairs))).round(2))

light = matplotlib.colors.LightSource(315, 45)
fig, axes = plt.subplots(2, 4, figsize=(19, 9.6), layout="constrained")
for row, name in enumerate(("wide_cop", "wide_hma")):
    ground = t["wide_cop" if row == 0 else "wide_hma"]
    for ax, (way, degrees) in zip(axes[row], WAYS.items()):
        f = factor(a[name], degrees)[inside]
        ax.imshow(light.hillshade(ground, dx=30, dy=-30)[inside], cmap="gray", origin="lower")
        pic = ax.imshow(f, cmap="RdBu_r", vmin=0.25, vmax=1.75, alpha=0.6, origin="lower")
        lee = sheltered(ground, 30.0, *to(degrees))[inside] > 17
        ax.contourf(lee, levels=[0.5, 1.5], colors="none", hatches=["////"], origin="lower")
        u = np.einsum("abij,b->aij", a[name], to(degrees))[:, inside[0], inside[1]]
        g = np.arange(6, 167, 14)
        ax.quiver(g, g, u[0][np.ix_(g, g)], u[1][np.ix_(g, g)], scale=22, width=0.003)
        ax.plot(hut[1], hut[0], "k^", ms=9, mec="w")
        ax.set_title(f"{'GLO-30' if row == 0 else 'HMA 8 m to 30 m'}, wind from {way}; unknown lee {lee.mean():.0%}")
        ax.set_xticks([]), ax.set_yticks([])
fig.colorbar(pic, ax=axes, shrink=0.6, label="speed over flat-ground speed at 10 m")
fig.savefig(f"{sys.argv[3]}/factors.png", dpi=75)
