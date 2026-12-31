#!/usr/bin/env python3
"""Makes small synthetic granules of VIIRS for the tests of the loader.

They have the fields, units and sizes of the real files of version v3r2 and invented
values. Needs GDAL with NetCDF.  make_viirs_examples.py <new directory>
"""
import sys
from pathlib import Path

import numpy as np
from osgeo import gdal

gdal.UseExceptions()
REAL, CODE = -999.0, -128.0
LAT, LON = 42.517, 74.55
# Fields with their units, marks of absent values and the value above the hut.
PRODUCTS = {
    "CloudMask": {"CloudMask": ("1", CODE, 3), "CloudMaskQualFlag": ("1", CODE, 0)},
    "CloudHeight": {
        "CldTopHght": ("Meter", REAL, 5011.1),
        "CloudHgtQF": ("1", CODE, 0),
        "ZcError": ("Meter", REAL, 900.0),
        "Latitude_Pc": ("Degree", REAL, LAT),
        "Longitude_Pc": ("Degree", REAL, LON),
    },
    "CloudBase": {
        "CldBaseHght": ("Meter", REAL, 3954.0),
        "SummaryQC_Cloud_Base": ("1", CODE, 0),
        "CldBaseQF": ("1", CODE, 2),
        "CldTopHght_Adj": ("Meter", REAL, 5000.0),
    },
    "CloudPhase": {"CloudPhase": ("1", CODE, 4), "CloudPhaseFlag": ("1", CODE, 0)},
    "SnowCover": {
        "SnowFraction": ("%", CODE, 13),
        "SnowFractionQuality": ("1", CODE, 0),
        "SnowMask": ("1", CODE, 1),
        "SnowMaskQuality": ("1", CODE, 0),
    },
}


def make(path, product, shift, other_unit=None):
    rows, cols = (1536, 6400) if product == "SnowCover" else (768, 3200)
    file = gdal.GetDriverByName("netCDF").CreateMultiDimensional(str(path))
    group = file.GetRootGroup()
    text = gdal.ExtendedDataType.CreateString()
    group.CreateAttribute("satellite_name", [], text).Write("NOAA-20")
    dims = [group.CreateDimension("Rows", None, None, rows),
            group.CreateDimension("Columns", None, None, cols)]
    layer = group.CreateDimension("Layer", None, None, 1)
    # Only a patch of the granule knows its place, the rest packs into nothing.
    patch = (slice(300, 340), slice(2000, 2040))
    fields = {"Latitude": ("degrees_north", REAL, None), "Longitude": ("degrees_east", REAL, None)}
    for name, (unit, fill, value) in {**fields, **PRODUCTS[product]}.items():
        is_code = fill == CODE
        kind = gdal.ExtendedDataType.Create(gdal.GDT_Int8 if is_code else gdal.GDT_Float32)
        sizes = dims + [layer] if name == "CloudPhaseFlag" else dims
        array = group.CreateMDArray(name, sizes, kind, ["COMPRESS=DEFLATE", "ZLEVEL=9"])
        array.SetUnit(other_unit if other_unit and name == "CldBaseHght" else unit)
        array.SetNoDataValueDouble(fill)
        data = np.full((rows, cols), fill, np.int8 if is_code else np.float32)
        steps = np.arange(40) - 20
        if name == "Latitude":
            data[patch] = LAT + shift + 0.007 * steps[:, None]
        elif name == "Longitude":
            data[patch] = LON + 0.009 * steps[None, :]
        else:
            data[patch] = value
        if name == "ZcError":
            # The archive has heights without a known error, they are not marked as absent.
            data[320, 2015:2025] = np.nan
        array.Write(data.reshape([one.GetSize() for one in sizes]))
        del array
    del group, file


def main():
    target = Path(sys.argv[1])
    target.mkdir()
    for product in PRODUCTS:
        make(target / f"{product}.nc", product, 0.0)
    # Near enough for the margin, but beside the area.
    make(target / "CloudPhase-beside.nc", "CloudPhase", 0.3)
    make(target / "CloudBase-km.nc", "CloudBase", 0.0, "km")


main()
