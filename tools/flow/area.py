"""Matrices of the product area for the kinds of terrain: area.py <terrain.npz> <new matrices.npz>."""
import os
import resource
import sys

import numpy as np

from mass import smooth, solve

t = np.load(sys.argv[1])
# Ready matrices stay after a stop.
out = dict(np.load(sys.argv[2])) if os.path.exists(sys.argv[2]) else {}


def add(name, z, dx, **how):
    if name in out:
        return
    m, facts = solve(z, dx, first=20.0, growth=1.25, tol=1e-5, **how)
    out[name] = m.astype(np.float32)
    print(name, z.shape, facts, "peak MB", resource.getrusage(resource.RUSAGE_SELF).ru_maxrss // 1024, flush=True)
    np.savez_compressed(sys.argv[2], **out)


add("wide_cop", t["wide_cop"], 30.0)
add("wide_hma", t["wide_hma"], 30.0)
add("wide_cop_stable", t["wide_cop"], 30.0, vertical=0.1)
# The influence of the border: the same with 1.5 km of it instead of 3 km.
add("narrow_cop", t["wide_cop"][50:-50, 50:-50], 30.0)
add("near_cop", t["near_cop"], 15.0)
add("near_hma", t["near_hma"], 15.0)
near = t["near_hma"].reshape(120, 2, 120, 2).mean((1, 3))
add("near_hma30", near, 30.0)
add("near_hma_smooth", smooth(t["near_hma"], 2.0), 15.0)
