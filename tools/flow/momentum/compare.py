"""One direction against its neighbours, or one mesh against another, on the product cells of 235 x 235.

compare.py between <answers> <case> <left case> <right case> | compare.py mesh <answers> <fine prefix> <coarse prefix> <direction>..."""
import os
import sys

import numpy as np

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
from make_library import BACK, UNKNOWN, read

what, answers, *names = sys.argv[1:]
real = np.load(f"{answers}/ground235.npy")


def crests(z, step=3, drop=9.0):
    """The rule of crests.py at 90 m on the product cells."""
    out = np.zeros(z.shape, bool)
    at = lambda a, b: np.pad(z, step, mode="edge")[step + a: step + a + z.shape[0], step + b: step + b + z.shape[1]]
    for a, b in ((0, step), (step, 0), (2, 2), (2, -2)):
        one, two = at(a, b), at(-a, -b)
        out |= (z > one) & (z > two) & (z - (one + two) / 2 > drop)
    return out


CREST = crests(real)


def show(name, guess, guess_marks, true, marks):
    e = np.abs(np.hypot(*guess[:2]) - np.hypot(*true[:2]))
    back = ((marks | guess_marks) & BACK) > 0
    good = ((marks | guess_marks) & UNKNOWN) == 0
    line = lambda s: f"median {np.median(e[s]):.3f}, 95 % {np.percentile(e[s], 95):.3f} ({s.mean():.0%} of cells)"
    print(f"{name}\n  outside back flow: {line(good & ~back)}\n  crests outside back flow: {line(good & ~back & CREST)}\n  back flow: {line(good & back)}\n"
          f"  hut {np.hypot(*guess[:2])[51, 59]:.2f} against {np.hypot(*true[:2])[51, 59]:.2f}, unknown {(~good).mean():.2%}")
    return e[good & ~back]


if what == "between":
    true, left, right = (read(f"{answers}/{n}", real) for n in names)
    show(f"{names[0]} out of {names[1]} and {names[2]}", (left["planes"] + right["planes"]) / 2, left["marks"] | right["marks"], true["planes"], true["marks"])
else:
    fine, coarse, *directions = names
    all_ = {}
    for d in directions:
        a, b = (read(f"{answers}/{p}_{d}", real) for p in (coarse, fine))
        if a and b:
            all_[d] = show(f"{d}: {coarse} against {fine}", a["planes"], a["marks"], b["planes"], b["marks"])
    four = [all_[d] for d in ("000", "090", "180", "270") if d in all_]
    if len(four) == 4:
        p = np.percentile(np.concatenate(four), 95)
        print(f"R5: 95 % {p:.3f}, threshold 0.20,", "PASSED" if p <= 0.20 else "FAILED")
