"""Data of the page for a look at the result: page_data.py <answers> <terrain.npz> <area.npz> <stages.json> <directory>.

Takes what is ready, so it is run again as directions come."""
import base64
import glob
import json
import os
import sys

import numpy as np
from scipy.interpolate import RegularGridInterpolator

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
from case import level
from terrain import NORTH, WEST

UNKNOWN, BACK, CUT = 1, 2, 4
N = 167
cx, cy = WEST + 15 + 30 * np.arange(N), NORTH - N * 30 + 15 + 30 * np.arange(N)
gy, gx = np.meshgrid(cy, cx, indexing="ij")


def finished(folder):
    """State of a case that has come to its end, good or bad; None before."""
    try:
        state = json.load(open(f"{folder}/state.json"))
    except FileNotFoundError:
        return None
    return state if state.get("result") else None


def unfinished(folder, ground):
    """Mean of the last four records of a case without an answer, and how far they are apart. Never an answer."""
    records = sorted(glob.glob(f"{folder}/near_*.bin"))[-4:]
    # The first 500 steps use another scheme.
    if len(records) < 4 or int(records[0][-9:-4]) <= 500:
        return None
    fields, mesh = level(folder, records, 10.0)
    mid = lambda a: (a[1:] + a[:-1]) / 2
    at = lambda a: RegularGridInterpolator((mid(mesh["y"]), mid(mesh["x"])), a)((gy, gx))
    wind = np.array([at(fields.mean(0)[c]) for c in (0, 1)])
    speed = np.hypot(fields[:, 0], fields[:, 1])
    spread = at(speed.max(0) - speed.min(0))
    marks = np.where(spread > 0.15, UNKNOWN, 0) | np.where(wind[0] * mesh["flow"][0] + wind[1] * mesh["flow"][1] < 0, BACK, 0)
    spread = base64.b64encode(np.minimum(np.round(spread[::-1] * 100), 255).astype("u1").tobytes()).decode()
    return {**packed(wind, marks), "spread": spread}, [int(r[-9:-4]) for r in (records[0], records[-1])]


def momentum(folder, ground):
    """Wind over the speed of the inlet at 10 m, [2, N, N], and marks; None while it is not ready."""
    state = finished(folder)
    if not state or state["result"] not in ("settled", "sways"):
        return None
    fields, mesh = level(folder, sorted(glob.glob(f"{folder}/near_*.bin"))[-4:], 10.0)
    mid = lambda a: (a[1:] + a[:-1]) / 2
    at = lambda a, nodes=False: RegularGridInterpolator((mesh["y"], mesh["x"]) if nodes else (mid(mesh["y"]), mid(mesh["x"])), a)((gy, gx))
    wind = np.array([at(fields.mean(0)[c]) for c in (0, 1)])
    speed = np.hypot(fields[:, 0], fields[:, 1])
    flow = mesh["flow"]
    marks = np.where(at(speed.max(0) - speed.min(0)) > 0.15, UNKNOWN, 0)
    marks |= np.where(wind[0] * flow[0] + wind[1] * flow[1] < 0, BACK, 0)
    marks |= np.where(np.abs(at(mesh["ground"], True) - ground) > 20, CUT, 0)
    return wind, marks, {"result": state["result"], "steps": max(map(int, state["change"])), "hours": round(state["seconds"] / 3600, 2)}


def packed(wind, marks):
    a = np.clip(np.round(wind[:, ::-1] * 1000), -32767, 32767).astype("<i2")
    return {"wind": base64.b64encode(a.tobytes()).decode(), "marks": base64.b64encode(marks[::-1].astype("u1").tobytes()).decode()}


if __name__ == "__main__":
    answers, terrain, area, stages, out = sys.argv[1:]
    os.makedirs(out, exist_ok=True)
    t, m = np.load(terrain), np.load(area)
    inside = (slice(100, 267), slice(100, 267))
    ground = t["wide_cop"][inside]
    ready = {}
    seen = None
    for d in range(0, 360, 30):
        flow = np.array([np.sin(np.radians(d + 180)), np.cos(np.radians(d + 180))])
        entry, facts = {}, {}
        for name, folder in (("pilot", f"cop_240_{d:03d}"), ("cop60", f"cop_60_{d:03d}"), ("cop40", f"cop_40_{d:03d}")):
            got = momentum(f"{answers}/{folder}", ground)
            if got:
                entry[name], facts[name] = packed(*got[:2]), got[2]
            elif bad := finished(f"{answers}/{folder}"):
                facts[name] = {"result": bad["result"]}
            elif name == "pilot" and os.path.exists(f"{answers}/{folder}/state.json"):
                facts[name] = {"result": "running"}
            if name == "pilot" and name in facts and not got and (rough := unfinished(f"{answers}/{folder}", ground)):
                entry["rough"], facts["rough"] = rough[0], {"from": rough[1][0], "to": rough[1][1]}
        if not facts:
            continue
        if seen is None and "pilot" in facts:
            mesh = np.load(f"{answers}/cop_240_{d:03d}/mesh.npz")
            seen = RegularGridInterpolator((mesh["y"], mesh["x"]), mesh["ground"])((gy, gx))
        none = np.zeros((N, N), int)
        entry["mass"] = packed(np.einsum("abij,b->aij", m["wide_cop"][:, :, inside[0], inside[1]], flow), none)
        base = float(open(f"{answers}/cop_240_{d:03d}/base.txt").read())
        growth = np.log((np.maximum(ground - base, 0) + 10.03) / 0.03) / np.log(10.03 / 0.03)
        entry["height"] = packed(growth * flow[:, None, None], none)
        with open(f"{out}/d{d:03d}.json", "w") as file:
            json.dump(entry, file)
        ready[d] = facts
    light = lambda z: base64.b64encode(np.round(z[::-1]).astype("<i2").tobytes()).decode()
    points = json.load(open(os.path.join(os.path.dirname(os.path.abspath(__file__)), "../../../crates/edge/web/terrain/base.json"))) if os.path.exists(
        os.path.join(os.path.dirname(os.path.abspath(__file__)), "../../../crates/edge/web/terrain/base.json")) else json.load(open(os.environ["BASEMAP"]))
    left, bottom, side = points["area"]
    names = [[kind, name, high, round((x - left) / 30, 2), round(N - (y - bottom) / 30, 2)] for kind, name, high, x, y in points["points"]
             if 0 < x - left < side and 0 < y - bottom < side]
    json.dump({"ready": ready, "cop": light(ground), "seen": light(seen) if seen is not None else None, "points": names, "stages": json.load(open(stages))},
              open(f"{out}/meta.json", "w"), ensure_ascii=False)
    print("ready", {d: list(f) for d, f in ready.items()})
