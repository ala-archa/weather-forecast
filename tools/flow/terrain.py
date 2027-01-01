"""Three kinds of terrain of PROTOCOL.md on one mesh: terrain.py <cop_all.tif> <directory with HMA> <geoid.tif or -> <new file.npz>.

HMA keeps heights above the ellipsoid. The smooth part of its difference from GLO-30 is taken away,
and that takes the geoid away too, so no geoid is needed here."""
import glob
import sys

import numpy as np
from osgeo import gdal
from scipy.ndimage import distance_transform_edt, gaussian_filter

gdal.UseExceptions()
WEST, NORTH = 460551.0, 4709805.0
SHIFT_M, BLEND_M = 600.0, 90.0


def warp(source, box, step, how, nodata=None):
    out = gdal.Warp("", source, format="MEM", dstSRS="EPSG:32643", outputBounds=box, xRes=step, yRes=step,
                    resampleAlg=how, dstNodata=-9999, outputType=gdal.GDT_Float32, srcNodata=nodata)
    a = out.ReadAsArray().astype(float)
    a[a == -9999] = np.nan
    return a[::-1]


def merged(cop, hma, step):
    """HMA without the smooth shift, passing softly to GLO-30 at its gaps, and the weight of HMA."""
    known = np.isfinite(hma)
    difference = np.where(known, hma - cop, 0.0)
    # Large differences are errors at cliffs, they must not make the shift.
    middle = np.median(difference[known])
    usable = known & (np.abs(difference - middle) < 40)
    width = SHIFT_M / step
    shift = gaussian_filter(np.where(usable, difference, 0.0), width) / np.maximum(gaussian_filter(usable * 1.0, width), 1e-6)
    share = np.clip(distance_transform_edt(np.pad(known, 1, constant_values=True))[1:-1, 1:-1] * step / BLEND_M, 0, 1)
    share = np.where(known, share * share * (3 - 2 * share), 0.0)
    return np.where(known, share * (np.where(known, hma, 0) - shift) + (1 - share) * cop, cop), share, known, shift


def main():
    cop_file, hma_dir, _, target = sys.argv[1:]
    sheets = sorted(glob.glob(f"{hma_dir}/*.tif"))
    out = {}
    side = 167 * 30.0
    for name, step, around in (("wide", 30.0, 3000.0), ("near", 15.0, 1500.0)):
        if name == "wide":
            box = (WEST - around, NORTH - side - around, WEST + side + around, NORTH + around)
        else:
            # 3 km by 3 km around the hut and its ridges, with a border; inside of the GLO-30 sheet.
            box = (WEST - 450, NORTH - 3450, WEST + 3150, NORTH + 150)
        cop = warp(cop_file, box, step, "cubicspline")
        hma = warp(sheets, box, step, "average")
        print(name, cop.shape, "no GLO-30", np.isnan(cop).mean(), "no HMA", np.isnan(hma).mean().round(3))
        both, share, known, shift = merged(cop, hma, step)
        d = (hma - cop)[known]
        print("  HMA-GLO before", np.percentile(d, (5, 50, 95)).round(1), "shift", np.percentile(shift, (0, 50, 100)).round(1),
              "after", np.percentile((both - cop)[known], (5, 50, 95)).round(1), "std", (both - cop)[known].std().round(1))
        for key, value in (("cop", cop), ("hma", both), ("share", share), ("known", known), ("box", np.array(box))):
            out[f"{name}_{key}"] = value
    np.savez_compressed(target, **out)


if __name__ == "__main__":
    main()
