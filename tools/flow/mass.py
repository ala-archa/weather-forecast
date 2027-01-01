"""Prototype: the wind nearest to a given one that keeps mass over the terrain (Sherman, 1978).

Finite elements of eight nodes on a mesh that follows the ground, as the first solver of WindNinja.
Two solutions, for the wind to the east and to the north, make a 2x2 matrix for every cell.
Arrays go from south to north and from west to east here.
"""
import time

import numpy as np
import scipy.sparse as sp

G = 0.5 - 0.5 / np.sqrt(3.0)


def corners(z):
    """Heights of nodes out of heights of cells: one more in both directions."""
    p = np.pad(z, 1, mode="edge")
    return (p[1:, 1:] + p[1:, :-1] + p[:-1, 1:] + p[:-1, :-1]) / 4


def levels(first=20.0, growth=1.25, top=6000.0):
    h, step = [0.0], first
    while h[-1] + step < top:
        h.append(h[-1] + step)
        step *= growth
    if top - h[-1] < step / 2:
        h.pop()
    return np.array([*h, top])


def profile(agl, z0=0.05, layer=500.0):
    """Speed over flat ground, 1 at 10 m."""
    return np.log(np.clip(agl, z0 * 1.5, layer) / z0) / np.log(10 / z0)


def solve(z, dx, vertical=1.0, z0=0.05, first=20.0, growth=1.25, top=None, tol=1e-6, log=None, sheared=True):
    """Matrix [2, 2, rows, cols] at the middle of the first layer, 10 m, and facts of the solution.

    `vertical` is the ease of vertical motion: 1 for a neutral air, less for a stable one.
    Without `sheared` the wind is the same at all heights, only to compare with theory."""
    wind = profile if sheared else lambda agl, z0: np.ones_like(agl)
    began = time.time()
    ground = corners(z)
    low = ground.min()
    relief = ground.max() - low
    top = top or max(3 * relief, 1500.0) + relief
    h = levels(first, growth, top)
    nk, (nj, ni) = len(h), ground.shape
    fade = 1 - np.minimum(h / top, 1) ** 1.0
    # The first layer has the same depth everywhere.
    fade[1] = 1.0
    fade[2:] = 1 - (h[2:] - h[1]) / (top - h[1])
    node = (ground - low)[None] * fade[:, None, None] + h[:, None, None]
    assert (np.diff(node, axis=0) > 0).all()
    agl = node - (ground - low)[None]
    n = nk * nj * ni
    index = np.arange(n, dtype=np.int32).reshape(nk, nj, ni)
    shifts = [(k, j, i) for k in (0, 1) for j in (0, 1) for i in (0, 1)]

    def part(a, s):
        k, j, i = s
        return a[k: nk - 1 + k, j: nj - 1 + j, i: ni - 1 + i]

    zs = np.stack([part(node, s) for s in shifts])
    hs = np.stack([part(agl, s) for s in shifts])
    local = np.zeros((8, 8, *zs.shape[1:]), np.float32)
    force = np.zeros((2, 8, *zs.shape[1:]), np.float32)
    points = [(a, b, c) for a in (G, 1 - G) for b in (G, 1 - G) for c in (G, 1 - G)]

    def gradients(c, b, a):
        """Derivatives of the eight functions by x, y, z and the depth of the element there."""
        one = lambda s, t: t if s else 1 - t
        sign = lambda s: 1.0 if s else -1.0
        dk = np.array([sign(k) * one(j, b) * one(i, a) for k, j, i in shifts])
        dj = np.array([one(k, c) * sign(j) * one(i, a) for k, j, i in shifts])
        di = np.array([one(k, c) * one(j, b) * sign(i) for k, j, i in shifts])
        zk, zj, zi = (np.tensordot(d, zs, 1) for d in (dk, dj, di))
        gz = dk[:, None, None, None] / zk
        gx = (di[:, None, None, None] - gz * zi) / dx
        gy = (dj[:, None, None, None] - gz * zj) / dx
        shape = np.array([one(k, c) * one(j, b) * one(i, a) for k, j, i in shifts])
        return gx, gy, gz, zk * dx * dx, shape

    for c, b, a in points:
        gx, gy, gz, volume, shape = gradients(c, b, a)
        weight = volume / 8
        speed = wind(np.tensordot(shape, hs, 1), z0)
        for m in range(8):
            force[0, m] -= weight * speed * gx[m]
            force[1, m] -= weight * speed * gy[m]
            for q in range(m, 8):
                add = weight * (gx[m] * gx[q] + gy[m] * gy[q] + vertical * gz[m] * gz[q])
                local[m, q] += add
                if q != m:
                    local[q, m] += add
    ids = np.stack([part(index, s) for s in shifts])
    rows = np.broadcast_to(ids[:, None], local.shape).ravel()
    cols = np.broadcast_to(ids[None], local.shape).ravel()
    matrix = sp.csr_matrix((local.ravel(), (rows, cols)), shape=(n, n))
    del rows, cols, local
    right = np.stack([np.bincount(ids.ravel(), f.ravel(), n) for f in force])
    # Air goes freely through the sides and the top, not through the ground.
    free = np.zeros((nk, nj, ni), bool)
    free[:-1, 1:-1, 1:-1] = True
    free = free.ravel()

    diagonal = matrix.diagonal().reshape(nk, nj, ni).astype(float)
    layer = nj * ni
    upper = np.asarray(matrix[np.arange(n - layer), np.arange(layer, n)]).reshape(nk - 1, nj, ni).astype(float)
    # Exact solution along every vertical line, the lines are the stiff direction.
    share, pivot = np.zeros_like(upper), diagonal.copy()
    for k in range(1, nk - 1):
        share[k - 1] = upper[k - 1] / pivot[k - 1]
        pivot[k] = diagonal[k] - share[k - 1] * upper[k - 1]

    def precondition(r):
        x = r.reshape(nk, nj, ni).copy()
        for k in range(1, nk - 1):
            x[k] -= share[k - 1] * x[k - 1]
        x[nk - 2] /= pivot[nk - 2]
        for k in range(nk - 3, -1, -1):
            x[k] = x[k] / pivot[k] - share[k] * x[k + 1]
        return x.ravel() * free

    answers, steps = [], []
    for b in right:
        b = b * free
        x, r = np.zeros(n), b.copy()
        size = np.linalg.norm(b)
        if size < 1e-9 * layer * dx * dx:
            answers.append(x)
            steps.append(0)
            continue
        y = precondition(r)
        p, old = y.copy(), r @ y
        for step in range(3000):
            q = (matrix @ p) * free
            a = old / (p @ q)
            x += a * p
            r -= a * q
            if np.linalg.norm(r) < tol * size:
                break
            y = precondition(r)
            new = r @ y
            p = y + new / old * p
            old = new
        answers.append(x)
        steps.append(step + 1)
        if log:
            log(f"{step + 1} steps, residual {np.linalg.norm(r) / size:.1e}")
    gx, gy, gz, _, shape = gradients(0.5, 0.5, 0.5)
    result = np.zeros((2, 2, nj - 1, ni - 1))
    speed = wind(np.array([first / 2]), z0)[0]
    for way, x in enumerate(answers):
        near = x[ids[:, 0]]
        result[0, way] = (gx[:, 0] * near).sum(0) + (speed if way == 0 else 0)
        result[1, way] = (gy[:, 0] * near).sum(0) + (speed if way == 1 else 0)
    facts = {"nodes": n, "layers": nk - 1, "steps": steps, "seconds": round(time.time() - began, 1), "top": top}
    return result, facts


def smooth(z, cells):
    """Gaussian of the given width in cells, the border repeats."""
    from scipy.ndimage import gaussian_filter
    return gaussian_filter(z, cells, mode="nearest")


def sheltered(z, dx, to_east, to_north, reach=300.0):
    """The steepest angle to the ground against the wind, degrees."""
    from scipy.ndimage import map_coordinates
    rows, cols = np.mgrid[: z.shape[0], : z.shape[1]].astype(float)
    norm = np.hypot(to_east, to_north)
    best = np.full(z.shape, -90.0)
    for far in np.arange(dx, reach + 1, dx):
        at = [rows - far * to_north / norm / dx, cols - far * to_east / norm / dx]
        rise = map_coordinates(z, at, order=1, mode="nearest") - z
        best = np.maximum(best, np.degrees(np.arctan2(rise, far)))
    return best
