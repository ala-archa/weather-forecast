#!/usr/bin/env python3
"""Prepares the heights and the ice of the product area out of the originals.

    python3 -B tools/area.py           writes geo/data/area7_*
    python3 -B tools/area.py --check   calculates them again and compares

Needs Python 3 with GDAL and NumPy, goes into no network. The method is that of build_demo.py
of the specification: means of the cells of Copernicus DEM, and 100 points in every cell for
the ice, out of the outlines of RGI 7.0 (doi:10.5067/f6jmovy5navz, CC BY 4.0). The cells that the area shares with the one of the specification keep their values.
"""

import sys
from pathlib import Path

import numpy as np
from osgeo import gdal, ogr, osr

gdal.UseExceptions()
ogr.UseExceptions()
osr.UseExceptions()

ROOT = Path(__file__).resolve().parent.parent
DATA = ROOT / "geo/data"
REFERENCE = ROOT / "doc/ala-archa-rust-spec-v1.0/geo/data"
NAME = "area7"
WEST, NORTH, SIDE, PIXEL = 459531, 4710825, 235, 30
# Place of the area of the specification, 167 cells, inside of this one.
SHIFT, OLD_SIDE = 34, 167
BOUNDS = (WEST, NORTH - SIDE * PIXEL, WEST + SIDE * PIXEL, NORTH)


def heights():
    found = gdal.Warp(
        "", str(DATA / "cop_all.tif"), format="MEM", dstSRS="EPSG:32643", outputBounds=BOUNDS,
        width=SIDE, height=SIDE, errorThreshold=0, resampleAlg="average", srcNodata=0,
        dstNodata=-9999, outputType=gdal.GDT_Float32,
    ).ReadAsArray()
    if not (np.isfinite(found).all() and (found > 0).all()):
        raise ValueError("the surface does not cover the area")
    return found


def ice():
    """Each of 100 points of a cell is tested at its centre, an overlap counts once."""
    source = gdal.VectorTranslate("", str(DATA / "rgi_all.geojson"), format="Memory",
                                  dstSRS="EPSG:32643")
    layer = source.GetLayer(0)
    if layer.GetFeatureCount() != 141 or any(not one.GetGeometryRef().IsValid() for one in layer):
        raise ValueError("unexpected or invalid outlines")
    layer.ResetReading()
    points = gdal.GetDriverByName("MEM").Create("", SIDE * 10, SIDE * 10, 1, gdal.GDT_Byte)
    points.SetProjection(layer.GetSpatialRef().ExportToWkt())
    points.SetGeoTransform([WEST, PIXEL / 10, 0, NORTH, 0, -PIXEL / 10])
    points.GetRasterBand(1).Fill(0)
    gdal.RasterizeLayer(points, [1], layer, burn_values=[1])
    cells = points.ReadAsArray().reshape(SIDE, 10, SIDE, 10)
    return cells.sum(axis=(1, 3), dtype=np.uint8)


def save(path, values, source):
    file = gdal.GetDriverByName("GTiff").Create(
        str(path), SIDE, SIDE, 1, gdal.GDT_Float32, options=["COMPRESS=DEFLATE", "PREDICTOR=2"])
    file.SetGeoTransform([WEST, PIXEL, 0, NORTH, 0, -PIXEL])
    system = osr.SpatialReference()
    system.ImportFromEPSG(32643)
    file.SetProjection(system.ExportToWkt())
    file.SetMetadataItem("SOURCE", source)
    band = file.GetRasterBand(1)
    band.SetNoDataValue(-9999)
    band.SetDescription("DSM, EGM2008")
    band.SetUnitType("m")
    band.WriteArray(values)
    band.FlushCache()


def shared(values):
    return values[SHIFT:SHIFT + OLD_SIDE, SHIFT:SHIFT + OLD_SIDE]


def main():
    surface, share = heights(), ice()
    old = np.fromfile(REFERENCE / "compact_dem.f32le", "<f4").reshape(OLD_SIDE, OLD_SIDE)
    old_ice = np.fromfile(REFERENCE / "compact_glacier.u8", np.uint8).reshape(OLD_SIDE, OLD_SIDE)
    # Another version of GDAL may round the last digit in another way.
    assert np.abs(shared(surface) - old).max() < 0.01, "heights of the shared cells differ"
    assert (shared(share) == old_ice).all(), "ice of the shared cells differs"
    if sys.argv[1:] == ["--check"]:
        kept = np.fromfile(DATA / f"{NAME}_dem.f32le", "<f4").reshape(SIDE, SIDE)
        assert np.abs(surface - kept).max() < 0.01, "heights differ"
        raster = gdal.Open(str(DATA / f"{NAME}_dem.tif"))
        assert (raster.ReadAsArray() == kept).all(), "the raster differs from the plain heights"
        assert raster.GetGeoTransform() == (WEST, PIXEL, 0, NORTH, 0, -PIXEL)
        assert (shared(kept) == old).all(), "kept heights of the shared cells differ"
        kept = np.fromfile(DATA / f"{NAME}_glacier.u8", np.uint8).reshape(SIDE, SIDE)
        assert (share == kept).all(), "ice differs"
    elif sys.argv[1:]:
        sys.exit(__doc__)
    else:
        assert (shared(surface) == old).all(), "write them with GDAL 3.8.2, like the reference"
        save(DATA / f"{NAME}_dem.tif", surface, (DATA / "COP_NOTICE.txt").read_text().strip())
        surface.astype("<f4").tofile(DATA / f"{NAME}_dem.f32le")
        share.tofile(DATA / f"{NAME}_glacier.u8")
    print(f"{NAME}: {SIDE} x {SIDE} cells, {surface.min():.1f} to {surface.max():.1f} m, "
          f"ice {share.mean():.2f} %, station cell {surface[51, 59]:.2f} m; "
          f"{OLD_SIDE} x {OLD_SIDE} shared cells are those of the specification")


if __name__ == "__main__":
    main()
