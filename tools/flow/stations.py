"""P5 and P6 of PROTOCOL.md: stations.py <cop_all.tif> <wind directory of the closed archive> <new matrices.npz> [<directory with HMA>].

Prints summaries only: the measurements are closed."""
import csv
import datetime as dt
import glob
import gzip
import json
import os
import sys

import numpy as np

from mass import sheltered, solve

SITES = {"Adygene": (453909.65, 4706684.76, 3638.0), "Golubin-B": (457509.79, 4703603.74, 3399.0)}
STEP = 30.0
BOX = (451600.0, 4700600.0, 460600.0, 4709600.0)


def main():
    dem, folder, target, *hma = sys.argv[1:]
    from osgeo import gdal
    gdal.UseExceptions()
    z = gdal.Warp("", dem, format="MEM", dstSRS="EPSG:32643", outputBounds=BOX, xRes=STEP, yRes=STEP,
                  resampleAlg="cubicspline", outputType=gdal.GDT_Float32).ReadAsArray()[::-1].astype(float)
    if hma:
        from terrain import merged, warp
        sheets = sorted(glob.glob(f"{hma[0]}/*.tif"))
        z, share, known, _ = merged(z, warp(sheets, BOX, STEP, "average"), STEP)
        print("HMA near the stations", [share[int((y - BOX[1]) // STEP), int((x - BOX[0]) // STEP)].round(2) for x, y, _ in SITES.values()],
              "gaps", (~known).mean().round(3))
    if os.path.exists(target):
        keep = np.load(target)
        fields = {float(k): keep[k] for k in keep.files}
    else:
        fields = {}
        for ease in (1.0, 0.1):
            fields[ease], facts = solve(z, STEP, vertical=ease, first=20.0, growth=1.25)
            print("ease", ease, facts, flush=True)
        np.savez_compressed(target, **{str(k): v for k, v in fields.items()})
    seen = {}
    with gzip.open(f"{folder}/observations.csv.gz", "rt") as file:
        for r in csv.DictReader(file):
            if r["site"] in SITES and r["speed"] and r["direction"]:
                s, d = float(r["speed"]), float(r["direction"])
                if 0 <= s <= 90 and 0 <= d <= 360 and int(r["n"]) >= 5:
                    # `utc` is the end of the measured hour.
                    seen[r["site"], dt.datetime.fromisoformat(r["utc"])] = (s, d)
    rows = []
    for name in sorted(glob.glob(f"{folder}/icon/*.json.gz")):
        run = dt.datetime.strptime(os.path.basename(name)[:13], "%Y-%m-%d-%H")
        with gzip.open(name) as file:
            answer = json.load(file)
        h = answer["hourly"]
        # Early runs have no height of the level, the standard atmosphere stands for it.
        h.setdefault("geopotential_height_600hPa", [4206.0] * len(h["time"]))
        for k in range(13, 37):
            values = [h[key][k] for key in ("wind_speed_10m", "wind_direction_10m", "wind_speed_600hPa",
                                            "wind_direction_600hPa", "geopotential_height_600hPa")]
            when = dt.datetime.fromisoformat(h["time"][k])
            if None in values or when != run + dt.timedelta(hours=k):
                continue
            for number, (site, place) in enumerate(SITES.items()):
                if (site, when) in seen:
                    rows.append([number, when.timestamp(), *values, *seen[site, when], answer["elevation"]])
    a = np.array(rows)
    to = lambda s, d: np.stack([-s * np.sin(np.radians(d)), -s * np.cos(np.radians(d))])
    low, high, observed = to(a[:, 2], a[:, 3]), to(a[:, 4], a[:, 5]), to(a[:, 7], a[:, 8])
    site = a[:, 0].astype(int)
    elevation = a[:, 9]
    ground = np.array([p[2] for p in SITES.values()])[site]
    share = np.clip((ground + 10 - elevation - 10) / (a[:, 6] - elevation - 10), 0, 1)
    ways = {"flat": low, "height": low + share * (high - low)}
    points = [((x - BOX[0]) / STEP - 0.5, (y - BOX[1]) / STEP - 0.5) for x, y, _ in SITES.values()]
    from scipy.ndimage import map_coordinates
    for ease, m in fields.items():
        at = np.array([[[map_coordinates(m[i, j], [[r], [c]], order=1)[0] for j in (0, 1)] for i in (0, 1)] for c, r in points])
        print("matrix, ease", ease, dict(zip(SITES, at.round(2).tolist())))
        for base in ("flat", "height", "600hPa"):
            wind = high if base == "600hPa" else ways[base]
            ways[f"{base}+M{ease:g}"] = np.einsum("nij,jn->in", at[site], wind)
    ways["600hPa"] = high
    angle = lambda p, q: np.abs((np.degrees(np.arctan2(p[0], p[1]) - np.arctan2(q[0], q[1])) + 180) % 360 - 180)
    split = dt.datetime(2026, 11, 1).timestamp()
    speed = np.hypot(*observed)
    strong = a[:, 4] >= 5
    fit, test = strong & (a[:, 1] < split), strong & (a[:, 1] >= split)
    print("hours to fit", [(site[fit] == i).sum() for i in (0, 1)], "to test", [(site[test] == i).sum() for i in (0, 1)],
          "mean observed", [speed[test & (site == i)].mean().round(2) for i in (0, 1)])
    print("persistent direction: share of the mean vector", [
        (np.hypot(*observed[:, test & (site == i)].mean(1)) / speed[test & (site == i)].mean()).round(2) for i in (0, 1)])
    errors = {}
    for name, w in ways.items():
        v = np.hypot(*w)
        factor = (v[fit] @ speed[fit]) / (v[fit] @ v[fit])
        errors[name] = (factor * v - speed) ** 2
        turn = [angle(w, observed)[test & (site == i) & (speed > 1)].mean().round(1) for i in (0, 1)]
        each = [np.sqrt(errors[name][test & (site == i)].mean()).round(2) for i in (0, 1)]
        link = [np.corrcoef(v[test & (site == i)], speed[test & (site == i)])[0, 1].round(2) for i in (0, 1)]
        ratio = v[test & (site == 1)].mean() / v[test & (site == 0)].mean()
        print(f"{name:14} factor {factor:.2f} RMSE {np.sqrt(errors[name][test].mean()):.3f} sites {each} corr {link} "
              f"direction error {turn} Golubin/Adygene {ratio:.2f}")
    print("measured Golubin/Adygene", (speed[test & (site == 1)].mean() / speed[test & (site == 0)].mean()).round(2))
    block = ((a[:, 1] - split) // (6 * 86400)).astype(int)
    rng = np.random.default_rng(1)
    base = min(("flat", "height"), key=lambda n: errors[n][test].mean())
    for name in ways:
        if name == base:
            continue
        ids = block[test]
        sums = np.stack([np.bincount(ids, errors[n][test]) for n in (base, name)])
        pick = rng.integers(0, sums.shape[1], (4000, sums.shape[1]))
        gain = 1 - np.sqrt(sums[1][pick].sum(1) / sums[0][pick].sum(1))
        print(f"gain over {base}: {name:14} {1 - np.sqrt(sums[1].sum() / sums[0].sum()):+.3f} 90% {np.quantile(gain, (.05, .95)).round(3)}")
    for i, (c, r) in enumerate(points):
        w = high[:, test & (site == i)]
        shade = [sheltered(z, STEP, *v)[int(r + .5), int(c + .5)] for v in w.T[::20]]
        print(list(SITES)[i], "share of hours in the lee", np.mean(np.array(shade) > 17).round(2))


main()
