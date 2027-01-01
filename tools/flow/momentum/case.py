"""Writes cases of OpenFOAM v2512 as fixed by PROTOCOL-2A.md. Arrays go from south to north and from west to east."""
import json
import os

import numpy as np

KAPPA, CMU, UREF, ZREF = 0.40, 0.09, 10.0, 10.0
SIDES = {"west": (-1, 0), "east": (1, 0), "south": (0, -1), "north": (0, 1)}


def friction(z0):
    return UREF * KAPPA / np.log((ZREF + z0) / z0)


def log_speed(agl, z0):
    return friction(z0) / KAPPA * np.log((np.maximum(agl, 0) + z0) / z0)


def axis(core_low, core_high, low, high, step, limit, growth=1.1):
    """Nodes with one step in the middle that grows to the limit at the ends."""
    count = int(round((core_high - core_low) / step))
    core = core_low + np.arange(count + 1) * step

    def tail(length):
        steps, here = [], step
        while sum(steps) < length:
            here = min(here * growth, limit)
            steps.append(here)
        steps = np.array(steps)
        return np.cumsum(steps * length / steps.sum())

    left = core[0] - tail(core[0] - low)[::-1] if core[0] - low > step / 2 else np.array([])
    right = core[-1] + tail(high - core[-1]) if high - core[-1] > step / 2 else np.array([])
    return np.concatenate([left, core, right])


def layers(first, top, growth=1.13, limit=400.0):
    h, step = [0.0], first
    while h[-1] + step < top:
        h.append(h[-1] + step)
        step = min(step * growth, limit)
    if top - h[-1] < step / 2:
        h.pop()
    return np.array([*h, top])


def steepest(z, x, y):
    """Slope of every face of the ground."""
    dx = np.diff(z, axis=1) / np.diff(x)
    dy = np.diff(z, axis=0) / np.diff(y)[:, None]
    return np.hypot((dx[:-1] + dx[1:]) / 2, (dy[:, :-1] + dy[:, 1:]) / 2)


def gentle(z, x, y, limit=50.0):
    """Lowers the slope only of the faces steeper than the limit: their corners go to the plane of less slope."""
    out, most = z.copy(), np.tan(np.radians(limit))
    for turn in range(3000):
        slope = steepest(out, x, y)
        # The aim is a little below the limit, otherwise the last faces never come to it.
        cut = np.where(slope > most, 1 - 0.99 * most / np.maximum(slope, 1e-9), 0.0)
        if not cut.any():
            return out, turn
        corners = np.stack([out[:-1, :-1], out[:-1, 1:], out[1:, :-1], out[1:, 1:]])
        step = (corners.mean(0) - corners) * cut / 2
        move = np.zeros(z.shape)
        move[:-1, :-1] += step[0]
        move[:-1, 1:] += step[1]
        move[1:, :-1] += step[2]
        move[1:, 1:] += step[3]
        out += move / 2
    return out, turn


def header(kind, name, binary=True, place="0"):
    return ('FoamFile\n{\n    version 2.0;\n    format %s;\n    arch "LSB;label=32;scalar=64";\n    class %s;\n'
            '    location "%s";\n    object %s;\n}\n' % ("binary" if binary else "ascii", kind, place, name))


def field(path, kind, name, dims, values, sides):
    with open(path, "wb") as file:
        file.write((header(kind, name) + f"dimensions {dims};\n").encode())
        if np.ndim(values) == 0:
            file.write(f"internalField uniform {values};\n".encode())
        else:
            word = "vector" if values.ndim == 2 else "scalar"
            file.write(f"internalField nonuniform List<{word}>\n{len(values)}\n(".encode())
            file.write(values.astype("<f8").tobytes())
            file.write(b")\n;\n")
        file.write(b"boundaryField\n{\n")
        for patch, text in sides.items():
            file.write(f"    {patch}\n    {{\n        ".encode() + (text if isinstance(text, bytes) else text.encode()) + b"\n    }\n")
        file.write(b"}\n")


def write(folder, x, y, ground, first, height, direction, z0, ground_z0=None, watch=None, ready=10.0, near=12):
    """`direction` is where the wind comes from, degrees. `watch` are points (x, y) where it must settle."""
    os.makedirs(f"{folder}/0")
    os.makedirs(f"{folder}/constant/polyMesh")
    os.makedirs(f"{folder}/system")
    nx, ny = len(x) - 1, len(y) - 1
    h = layers(first, height)
    nz, low = len(h) - 1, ground.min()
    node = low + h[:, None, None] + (ground - low)[None] * (1 - h / height)[:, None, None]
    points = np.empty((nz + 1, ny + 1, nx + 1, 3))
    points[..., 0], points[..., 1], points[..., 2] = x, y[:, None], node
    with open(f"{folder}/points", "wb") as file:
        file.write((header("vectorField", "points", place="constant/polyMesh") + f"{points.size // 3}\n(").encode())
        file.write(points.astype("<f8").tobytes())
        file.write(b")\n")
    mid = lambda a: (a[..., 1:, 1:] + a[..., 1:, :-1] + a[..., :-1, 1:] + a[..., :-1, :-1]) / 4
    column = mid(node)
    centre = (column[1:] + column[:-1]) / 2
    agl = centre - column[0]
    towards = np.radians(direction + 180)
    flow = np.array([np.sin(towards), np.cos(towards)])
    flow[np.abs(flow) < 1e-9] = 0.0
    star = friction(z0)
    speed = log_speed(agl, z0)
    u = np.zeros((nz * ny * nx, 3))
    u[:, 0], u[:, 1] = (speed * flow[0]).ravel(), (speed * flow[1]).ravel()
    k = star**2 / np.sqrt(CMU)
    epsilon = (star**3 / (KAPPA * (agl + z0))).ravel()
    inlet = (f"flowDir ({flow[0]} {flow[1]} 0); zDir (0 0 1); Uref {UREF}; Zref {ZREF}; z0 uniform {z0}; d uniform 0; "
             f"kappa {KAPPA}; Cmu {CMU};")
    up = log_speed(height, z0)
    eps_up = star**3 / (KAPPA * (height + z0))
    patches = {name: {"U": "type fixedValue; value uniform (0 0 0);", "p": "type zeroGradient;",
                      "k": f"type kqRWallFunction; value uniform {k};"} if name == "ground" else {} for name in ("ground", "top", *SIDES)}
    if ground_z0 is None:
        rough = f"uniform {z0}".encode()
    else:
        rough = f"nonuniform List<scalar> {ground_z0.size}(".encode() + ground_z0.astype("<f8").tobytes() + b")"
    patches["ground"]["epsilon"] = (f"type atmEpsilonWallFunction; kappa {KAPPA}; Cmu {CMU}; value uniform {star**3 / (KAPPA * first / 2)}; z0 ".encode()
                                    + rough + b";")
    patches["ground"]["nut"] = f"type atmNutkWallFunction; kappa {KAPPA}; Cmu {CMU}; boundNut false; value uniform 0; z0 ".encode() + rough + b";"
    patches["top"] = {"U": f"type fixedValue; value uniform ({up * flow[0]} {up * flow[1]} 0);", "p": "type zeroGradient;",
                      "k": f"type fixedValue; value uniform {k};", "epsilon": f"type fixedValue; value uniform {eps_up};",
                      "nut": "type calculated; value uniform 0;"}
    for name, normal in SIDES.items():
        along = float(flow @ normal)
        if abs(along) < 1e-9:
            patches[name] = dict.fromkeys(("U", "p", "k", "epsilon", "nut"), "type slip;")
        elif along < 0:
            patches[name] = {"U": f"type atmBoundaryLayerInletVelocity; {inlet}", "p": "type zeroGradient;",
                             "k": f"type atmBoundaryLayerInletK; {inlet}", "epsilon": f"type atmBoundaryLayerInletEpsilon; {inlet}",
                             "nut": "type calculated; value uniform 0;"}
        else:
            back = "type inletOutlet; inletValue uniform {0}; value uniform {0};"
            patches[name] = {"U": back.format("(0 0 0)"), "p": "type fixedValue; value uniform 0;", "k": back.format(k),
                             "epsilon": back.format(eps_up), "nut": "type calculated; value uniform 0;"}
    order = {name: patches[name] for name in ("ground", "top", *SIDES)}
    for name, kind, dims, values in (("U", "volVectorField", "[0 1 -1 0 0 0 0]", u), ("p", "volScalarField", "[0 2 -2 0 0 0 0]", 0),
                                     ("k", "volScalarField", "[0 2 -2 0 0 0 0]", k), ("epsilon", "volScalarField", "[0 2 -3 0 0 0 0]", epsilon),
                                     ("nut", "volScalarField", "[0 2 -1 0 0 0 0]", 0)):
        field(f"{folder}/0/{name}", kind, name, dims, values, {p: o[name] for p, o in order.items()})

    def text(path, name, body):
        with open(f"{folder}/{path}/{name}", "w") as file:
            file.write(header("dictionary", name, False, path) + body)

    text("system", "blockMeshDict", f"""scale 1;
vertices ((0 0 0) (1 0 0) (1 1 0) (0 1 0) (0 0 1) (1 0 1) (1 1 1) (0 1 1));
blocks (hex (0 1 2 3 4 5 6 7) ({nx} {ny} {nz}) simpleGrading (1 1 1));
edges ();
boundary
(
    ground {{ type wall; faces ((0 3 2 1)); }}
    top {{ type patch; faces ((4 5 6 7)); }}
    west {{ type patch; faces ((0 4 7 3)); }}
    east {{ type patch; faces ((1 2 6 5)); }}
    south {{ type patch; faces ((0 1 5 4)); }}
    north {{ type patch; faces ((3 7 6 2)); }}
);
""")
    text("constant", "transportProperties", "transportModel Newtonian;\nnu 1.5e-05;\n")
    text("constant", "turbulenceProperties", f"""simulationType RAS;
RAS
{{
    RASModel kEpsilon;
    turbulence on;
    printCoeffs on;
    kEpsilonCoeffs {{ Cmu {CMU}; C1 1.44; C2 1.92; sigmaK 1.0; sigmaEps 1.11; }}
}}
""")
    text("system", "controlDict", """application simpleFoam;
startFrom latestTime;
startTime 0;
stopAt endTime;
#include "stage"
deltaT 1;
writeControl timeStep;
writeInterval 250;
purgeWrite 2;
writeFormat binary;
writePrecision 12;
timeFormat general;
runTimeModifiable false;
libs (atmosphericModels);
""")
    text("system", "fvSchemes", """ddtSchemes { default steadyState; }
gradSchemes { default Gauss linear; grad(U) cellMDLimited Gauss linear 1; }
divSchemes
{
    default none;
    #include "transport"
    div(phi,k) bounded Gauss upwind;
    div(phi,epsilon) bounded Gauss upwind;
    div((nuEff*dev2(T(grad(U))))) Gauss linear;
}
laplacianSchemes { default Gauss linear limited corrected 0.5; }
interpolationSchemes { default linear; }
snGradSchemes { default limited corrected 0.5; }
wallDist { method meshWave; }
""")
    text("system", "fvSolution", """solvers
{
    p { solver GAMG; smoother GaussSeidel; tolerance 1e-8; relTol 0.05; }
    "(U|k|epsilon)" { solver smoothSolver; smoother symGaussSeidel; tolerance 1e-10; relTol 0.1; }
}
SIMPLE { nNonOrthogonalCorrectors 1; }
relaxationFactors
{
    fields { p 0.3; }
    equations { U 0.7; k 0.5; epsilon 0.5; }
}
""")
    # What the driver looks at: two cells of a column around 10 m and the share of the upper one.
    cx, cy = (x[1:] + x[:-1]) / 2, (y[1:] + y[:-1]) / 2
    if watch is None:
        columns = [(j, i) for j in range(0, ny, max(ny // 60, 1)) for i in range(0, nx, max(nx // 60, 1))]
    else:
        columns = sorted({(int(abs(cy - b).argmin()), int(abs(cx - a).argmin())) for a, b in watch})
    lines = []
    assert agl[near - 1].min() > ready, "the kept layers end below the height that is needed"
    for j, i in columns:
        up_cell = int(np.searchsorted(agl[:, j, i], ready))
        up_cell = max(up_cell, 1)
        a, b = np.log(agl[up_cell - 1, j, i]), np.log(agl[up_cell, j, i])
        base = j * nx + i
        lines.append([(up_cell - 1) * nx * ny + base, up_cell * nx * ny + base, round(float((np.log(ready) - a) / (b - a)), 6)])
    with open(f"{folder}/watch.json", "w") as file:
        json.dump({"size": [nx, ny], "flow": flow.tolist(), "near": near * nx * ny, "uref": float(log_speed(ready, z0)), "cells": lines}, file)
    np.savez_compressed(f"{folder}/mesh.npz", x=x, y=y, ground=ground, agl=agl[:near].astype(np.float32), flow=flow, z0=z0,
                        shape=np.array([nz, ny, nx]), direction=direction)
    return nx * ny * nz


def level(folder, snapshots, height):
    """Wind at a height above the ground, [snapshots, 3, rows, cols] over the inlet speed at 10 m."""
    mesh = np.load(f"{folder}/mesh.npz")
    _, ny, nx = mesh["shape"]
    agl, out = mesh["agl"].astype(float), []
    above = np.clip((agl < height).sum(0), 1, len(agl) - 1)
    pick = lambda a, k: np.take_along_axis(a, k[None], 0)[0]
    low, high = np.log(pick(agl, above - 1)), np.log(pick(agl, above))
    share = (np.log(height) - low) / (high - low)
    for name in snapshots:
        u = np.fromfile(name, "<f8").reshape(-1, ny, nx, 3)
        out.append([(1 - share) * pick(u[..., c], above - 1) + share * pick(u[..., c], above) for c in range(3)])
    return np.array(out) / UREF, mesh
