"""The file of LIBRARY.md: make_library.py <answers> <prefix of cases> <step of mesh> <terrain 1 or 2> <new file> <direction>...

Cases without the whole fields (the pilot) give a trial file with k of the inlet everywhere.
Every file is a trial one unless FLOW_FINAL=1. FLOW_PARTIAL="090 135" takes the last records of these cases, still running and
looked at by a person to be sound, as the ones that sway."""
import glob
import hashlib
import json
import os
import struct
import sys

import numpy as np
from scipy.interpolate import RegularGridInterpolator

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
from case import CMU, UREF, friction, layers
from page_data import BACK, CUT, UNKNOWN, finished

N, CELL, WEST, NORTH, Z0 = 235, 30.0, 459531.0, 4710825.0, 0.03
ABOVE_GROUND, ABOVE_PLANE = (2, 10, 30, 50, 100), (250, 500, 750, 1000, 1250, 1500)
gy, gx = np.meshgrid(NORTH - CELL * (np.arange(N) + 0.5), WEST + CELL * (np.arange(N) + 0.5), indexing="ij")


def at_height(field, height, wanted, logarithmic):
    """Field [layers, rows, cols] at one height, NaN below the lowest cell."""
    above = np.clip((height < wanted).sum(0), 1, len(height) - 1)
    pick = lambda a, k: np.take_along_axis(a, k[None], 0)[0]
    low, high = pick(height, above - 1), pick(height, above)
    if logarithmic:
        share = np.log(wanted / low) / np.log(high / low)
    else:
        share = np.where(wanted < low, np.nan, (wanted - low) / (high - low))
    return (1 - share) * pick(field, above - 1) + share * pick(field, above)


def read(folder, real):
    state = finished(folder)
    if not state and folder.split("_")[-1] in os.environ.get("FLOW_PARTIAL", "").split():
        state = {"result": "sways"}
    if not state or state["result"] not in ("settled", "sways"):
        print(f"{folder}: no answer, {state and state['result']}")
        return None
    mesh = np.load(f"{folder}/mesh.npz")
    nz, ny, nx = mesh["shape"]
    base = float(open(f"{folder}/base.txt").read())
    mid = lambda a: (a[1:] + a[:-1]) / 2
    ground = RegularGridInterpolator((mesh["y"], mesh["x"]), mesh["ground"])((gy, gx))
    whole = sorted(glob.glob(f"{folder}/full_*.f4"))[-4:]
    # One layer after another, so the region is never in memory as a whole.
    rows = slice(*np.searchsorted(mid(mesh["y"]), (NORTH - N * CELL - 300, NORTH + 300)))
    cols = slice(*np.searchsorted(mid(mesh["x"]), (WEST - 300, WEST + N * CELL + 300)))
    cells = lambda a: RegularGridInterpolator((mid(mesh["y"])[rows], mid(mesh["x"])[cols]), a)((gy, gx))
    if whole:
        records = []
        for name in whole:
            data = np.memmap(name, "<f4", "r")
            wind = data[: 3 * nz * ny * nx].reshape(nz, ny, nx, 3)[:, rows, cols].astype(float) / UREF
            k = data[3 * nz * ny * nx:].reshape(nz, ny, nx)[:, rows, cols].astype(float) / UREF**2
            records.append(np.concatenate([np.moveaxis(wind, 3, 0), k[None]]))
    else:
        near = sorted(glob.glob(f"{folder}/near_*.bin"))[-4:]
        records = []
        for name in near:
            wind = np.fromfile(name, "<f8").reshape(-1, ny, nx, 3)[:, rows, cols] / UREF
            k = np.full(wind.shape[:3], friction(Z0) ** 2 / np.sqrt(CMU) / UREF**2)
            records.append(np.concatenate([np.moveaxis(wind, 3, 0), k[None]]))
    assert len(records) == 4, folder
    records = np.array(records)
    layer = records.shape[2]
    z = mesh["ground"]
    corner = (z[1:, 1:] + z[1:, :-1] + z[:-1, 1:] + z[:-1, :-1])[rows, cols] / 4
    h = layers(4.0, 6000.0)
    low = z.min()
    node = low + h[:, None, None] + (corner - low)[None] * (1 - h / 6000.0)[:, None, None]
    centre = ((node[1:] + node[:-1]) / 2)[:layer]
    agl = centre - node[0]
    assert np.abs(agl[: len(mesh["agl"])] - mesh["agl"][:, rows, cols]).max() < 0.01, "another mesh"
    ten = np.array([[cells(at_height(r[c], agl, 10.0, True)) for c in range(4)] for r in records])
    speed = np.hypot(ten[:, 0], ten[:, 1])
    mean, flow = ten.mean(0), mesh["flow"]
    along, left = mean[0] * flow[0] + mean[1] * flow[1], -mean[0] * flow[1] + mean[1] * flow[0]
    marks = np.where(speed.max(0) - speed.min(0) > 0.15, UNKNOWN, 0) | np.where(along < 0, BACK, 0)
    marks |= np.where(np.abs(ground - real) > 20, CUT, 0)
    levels = None
    if whole:
        m = records.mean(0)
        levels = np.array([[cells(at_height(m[c], agl, float(w), True)) for c in range(4)] for w in ABOVE_GROUND]
                          + [[cells(at_height(m[c], centre - base, float(w), False)) for c in range(4)] for w in ABOVE_PLANE], np.float32)
    return {"planes": np.array([along, left, mean[3]]), "marks": marks, "base": base, "levels": levels, "ground": ground,
            "state": state["result"]}


def angle(d):
    return f"{int(d):03d}" + ("" if d % 1 == 0 else f"{d % 1:g}"[1:])


def main(version=1):
    answers, prefix, step, kind, out, *directions = sys.argv[1:]
    directions = sorted(map(float, directions))
    gaps = np.diff([*directions, directions[0] + 360])
    if version == 1:
        assert len(set(gaps)) == 1, "the directions are not evenly spaced"
    else:
        assert gaps.min() > 0 and gaps.max() <= 45, "a gap over 45 degrees or a direction given twice"
    assert not os.path.exists(out), "the file exists"
    real = np.load(f"{answers}/ground235.npy")
    got = [read(f"{answers}/{prefix}_{angle(d)}", real) for d in directions]
    there = [g for g in got if g]
    assert there and len({g["base"] for g in there}) == 1
    # The ground of the product cells is the same in all cases, unlike the lee sides of their meshes.
    assert all(np.allclose(g["ground"], there[0]["ground"]) for g in there), "cases with different terrain"
    planes = np.array([g["planes"] if g else np.full((3, N, N), np.nan) for g in got])
    marks = np.array([g["marks"] if g else np.full((N, N), UNKNOWN) for g in got])
    states = [{"settled": 1, "sways": 2}[g["state"]] if g else 0 for g in got]
    planes[np.broadcast_to((marks & UNKNOWN)[:, None] > 0, planes.shape)] = np.nan
    body = np.array(directions, "<f4").tobytes() + np.array(states, "<u4").tobytes() + b"".join(planes[:, i].astype("<f4").tobytes() for i in range(3)) + marks.astype("u1").tobytes()
    terrain = hashlib.sha256(np.round(there[0]["ground"], 3).astype("<f4").tobytes()).digest()
    whole = all(g["levels"] is not None for g in there)
    trial = not whole or os.environ.get("FLOW_FINAL") != "1"
    head = struct.pack("<8sIIIIdddIIddddII32s32s96x", b"ALAFLOW1", version, 256, N, N, WEST, NORTH, CELL, len(directions), int(trial), there[0]["base"],
                       Z0, friction(Z0) ** 2 / np.sqrt(CMU) / UREF**2, float(step), int(kind), 0, terrain, hashlib.sha256(body).digest())
    assert len(head) == 256 and len(head + body) == 256 + 8 * len(got) + 13 * len(got) * N * N
    with open(out, "wb") as file:
        file.write(head + body)
    if whole:
        np.savez_compressed(out + ".levels.npz", directions=directions, above_ground=ABOVE_GROUND, above_plane=ABOVE_PLANE,
                            fields=np.array([g["levels"] if g else np.full_like(there[0]["levels"], np.nan) for g in got]), ground=there[0]["ground"], base=there[0]["base"])
    with open(out + ".json", "w") as file:
        json.dump({"states": {d: g["state"] if g else None for d, g in zip(directions, got)}, "trial": trial, "sha256": hashlib.sha256(head + body).hexdigest()}, file, indent=1)
    speed = np.hypot(planes[:, 0], planes[:, 1])
    for d, s, m in zip(directions, speed, marks):
        print(f"{d:5.1f}: median {np.nanmedian(s):.2f}, back {((m & BACK) > 0).mean():.1%}, unknown {((m & UNKNOWN) > 0).mean():.2%}, hut {s[17 + 34, 25 + 34]:.2f}")
    print(out, len(head + body), "bytes, trial" if trial else "bytes")


if __name__ == "__main__":
    main()
