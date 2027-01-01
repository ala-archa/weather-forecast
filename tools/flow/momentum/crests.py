"""HMA of 8 m brought to a mesh without losing the crests. The rule is fixed before the comparison with the heights of peaks.

The node is the mean over its cell. It is a crest when, in one of four directions, it is higher than both points 90 m away
and the mean drop to them is over 9 m (10 %). A crest gets the highest point of its cell. HMA farther than 100 m from GLO-30 is not used."""
import glob
import os
import sys

import numpy as np
from scipy.interpolate import RegularGridInterpolator
from scipy.ndimage import gaussian_filter, maximum_filter

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
from terrain import merged, warp

FINE, AWAY, DROP, WRONG = 10.0, 90.0, 9.0, 100.0


def fine_surface(cop_file, hma_dir, box):
    cop = warp(cop_file, box, FINE, "cubicspline")
    hma = warp(sorted(glob.glob(f"{hma_dir}/*.tif")), box, FINE, "average")
    first, _, _, shift = merged(cop, hma, FINE)
    hma[np.abs(hma - shift - cop) > WRONG] = np.nan
    both, share, known, _ = merged(cop, hma, FINE)
    return both, cop, known


def sampler(z, box):
    at = lambda n, start: start + (np.arange(n) + 0.5) * FINE
    return RegularGridInterpolator((at(z.shape[0], box[1]), at(z.shape[1], box[0])), z, bounds_error=False, fill_value=None)


def nodes(fine, box, step, gx, gy):
    """Ground at the nodes and which of them are crests."""
    mean = sampler(gaussian_filter(fine, step / FINE / np.sqrt(12), mode="nearest"), box)
    here = mean(np.stack([gy, gx], -1))
    crest = np.zeros(here.shape, bool)
    for a in np.radians((0, 45, 90, 135)):
        dx, dy = AWAY * np.cos(a), AWAY * np.sin(a)
        one, two = mean(np.stack([gy + dy, gx + dx], -1)), mean(np.stack([gy - dy, gx - dx], -1))
        crest |= (here > one) & (here > two) & (here - (one + two) / 2 > DROP)
    size = int(round(step / FINE)) | 1
    top = sampler(maximum_filter(fine, size), box)(np.stack([gy, gx], -1))
    return np.where(crest, np.maximum(here, top), here), crest, here
