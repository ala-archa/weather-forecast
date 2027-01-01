"""Makes the background of the map that the page of the hut draws without the internet.

    python3 -B tools/basemap.py <answer of Overpass> <cop_all.tif> <directory> [<project.yaml> <west,south,width,height>]

Writes relief.jpg, the shaded terrain, and base.json: contours and OpenStreetMap in whole metres of
the grid from the south-west corner. The query is crates/edge/web/terrain/osm.overpassql, where
the date and the checksum of its answer are told. Another area is given by its settings and the frame
of the background around it, metres of the zone `area.crs` there. Needs Python with GDAL and NumPy.
"""

import json
import sys
from pathlib import Path

import numpy as np
from osgeo import gdal, ogr, osr

from settings import FIRST_EPSG, PROJECT, area_of

AREA = area_of(sys.argv[4] if len(sys.argv) == 6 else PROJECT)
WEST, SOUTH, WIDTH, HEIGHT = map(int, sys.argv[5].split(",")) if len(sys.argv) == 6 else (454200, 4699200, 14400, 18600)
PIXEL_M = 15
CONTOUR_M, BOLD_CONTOUR_M, SHORTEST_CONTOUR_M = 40, 200, 250
HEIGHT_COLORS = [
    (1900, (199, 214, 178)), (2600, (222, 225, 196)), (3200, (233, 227, 211)),
    (3700, (233, 232, 229)), (4900, (250, 251, 253)),
]
AREAS = {
    ("natural", "glacier"): "ice", ("natural", "water"): "lake", ("natural", "wood"): "wood",
    ("landuse", "forest"): "wood", ("natural", "scrub"): "scrub", ("natural", "scree"): "scree",
}
LINES = {
    ("waterway", "stream"): "stream", ("waterway", "river"): "river", ("natural", "ridge"): "ridge",
    ("natural", "arete"): "ridge", ("natural", "cliff"): "cliff",
}
PATHS = {"path", "footway", "steps"}
ROADS = {"track", "service", "unclassified", "residential", "tertiary", "secondary"}
# Metres by which a line may leave its true place. Borders of scree are vague and very detailed.
TOLERANCE_M = {"scree": 12, "contour": 5, "contour200": 5}

gdal.UseExceptions()
ogr.UseExceptions()


def reference(code):
    made = osr.SpatialReference()
    made.ImportFromEPSG(code)
    made.SetAxisMappingStrategy(osr.OAMS_TRADITIONAL_GIS_ORDER)
    return made


GRID = reference(AREA["epsg"])
TO_GRID = osr.CoordinateTransformation(reference(4326), GRID)
FRAME = ogr.CreateGeometryFromWkt(
    f"POLYGON(({WEST} {SOUTH},{WEST + WIDTH} {SOUTH},{WEST + WIDTH} {SOUTH + HEIGHT},"
    f"{WEST} {SOUTH + HEIGHT},{WEST} {SOUTH}))")


def line_of(points, kind=ogr.wkbLineString):
    line = ogr.Geometry(kind)
    for x, y in points:
        line.AddPoint_2D(x, y)
    return line


def points_of(line):
    return [line.GetPoint_2D(i) for i in range(line.GetPointCount())]


def parts(geometry, kind):
    """Pieces of one kind, whatever cutting has made of the geometry."""
    if geometry.GetGeometryType() == kind:
        # A copy: a piece does not keep the memory of its whole.
        return [geometry.Clone()]
    return [part for i in range(geometry.GetGeometryCount()) for part in parts(geometry.GetGeometryRef(i), kind)]


def steps(points, kind):
    """Whole metres, every point is told as a step from the one before. None for a speck."""
    line = line_of(points)
    if line.GetPointCount() < 2 or line.Length() < PIXEL_M:
        return None
    flat, last = [], (0, 0)
    for x, y in points_of(line.SimplifyPreserveTopology(TOLERANCE_M.get(kind, 3))):
        here = round(x - WEST), round(y - SOUTH)
        flat += [here[0] - last[0], here[1] - last[1]]
        last = here
    return flat


class Base:
    def __init__(self):
        self.layers = {}
        self.points = []

    def line(self, kind, points):
        line = line_of(points)
        if line.GetPointCount() < 2 or not line.Intersects(FRAME):
            return
        for part in parts(line.Intersection(FRAME), ogr.wkbLineString):
            if (flat := steps(points_of(part), kind)) is not None:
                self.layers.setdefault(kind, []).append(flat)

    def area(self, kind, rings):
        """Rings of one object stay together, so that the holes stay holes."""
        kept = []
        for ring in rings:
            if len(ring) < 4:
                continue
            outline = line_of(ring, ogr.wkbLinearRing)
            outline.CloseRings()
            polygon = ogr.Geometry(ogr.wkbPolygon)
            polygon.AddGeometry(outline)
            polygon = polygon.Buffer(0)
            if not polygon.Intersects(FRAME):
                continue
            for part in parts(polygon.Intersection(FRAME), ogr.wkbPolygon):
                if (flat := steps(points_of(part.GetGeometryRef(0)), kind)) is not None:
                    kept.append(flat)
        if kept:
            self.layers.setdefault(kind, []).append(kept)


def stitched(ways):
    """Rings of a relation from its pieces, which may go in any direction."""
    ways, rings = [way for way in ways if len(way) > 1], []
    while ways:
        ring = ways.pop()
        while ring[0] != ring[-1]:
            found = next((i for i, way in enumerate(ways) if ring[-1] in (way[0], way[-1])), None)
            if found is None:
                break
            way = ways.pop(found)
            ring = ring + (way if way[0] == ring[-1] else way[::-1])[1:]
        rings.append(ring)
    return rings


def kind_of_point(tags):
    if tags.get("natural") == "peak":
        return "peak"
    if tags.get("natural") == "saddle" or tags.get("mountain_pass") == "yes":
        return "pass"
    if tags.get("tourism") in ("alpine_hut", "wilderness_hut"):
        return "hut"
    if tags.get("tourism") in ("camp_site", "hostel"):
        return "camp"
    return "fall" if tags.get("waterway") == "waterfall" else None


def project(geometry):
    return [TO_GRID.TransformPoint(point["lon"], point["lat"])[:2] for point in geometry if point]


def add_osm(base, elements):
    for element in elements:
        tags = element.get("tags") or {}
        is_way = element["type"] == "way"
        kind = next((name for (key, value), name in AREAS.items() if tags.get(key) == value), None)
        if kind and is_way:
            base.area(kind, [project(element["geometry"])])
        elif kind and element["type"] == "relation":
            members = [project(member["geometry"]) for member in element["members"] if member.get("geometry")]
            base.area(kind, stitched(members))
        if is_way:
            kind = next((name for (key, value), name in LINES.items() if tags.get(key) == value), None)
            road = tags.get("highway")
            kind = kind or ("path" if road in PATHS else "road" if road in ROADS else None)
            if kind:
                base.line(kind, project(element["geometry"]))
            if "building" in tags:
                base.area("building", [project(element["geometry"])])
        kind = kind_of_point(tags)
        if kind and tags.get("name"):
            if element["type"] == "node":
                lon, lat = element["lon"], element["lat"]
            else:
                bounds = element["bounds"]
                lon, lat = (bounds["minlon"] + bounds["maxlon"]) / 2, (bounds["minlat"] + bounds["maxlat"]) / 2
            x, y, _ = TO_GRID.TransformPoint(lon, lat)
            if 0 < x - WEST < WIDTH and 0 < y - SOUTH < HEIGHT:
                base.points.append([kind, tags["name"], tags.get("ele"), round(x - WEST), round(y - SOUTH)])


def add_contours(base, terrain):
    # GDAL 3.11 has joined the two drivers.
    driver = ogr.GetDriverByName("Memory") or ogr.GetDriverByName("MEM")
    store = driver.CreateDataSource("contours")
    layer = store.CreateLayer("contours", GRID)
    layer.CreateField(ogr.FieldDefn("height", ogr.OFTReal))
    gdal.ContourGenerate(terrain.GetRasterBand(1), CONTOUR_M, 0, [], 0, 0, layer, -1, 0)
    for feature in layer:
        line = feature.GetGeometryRef()
        if line.Length() >= SHORTEST_CONTOUR_M:
            bold = round(feature.GetField("height")) % BOLD_CONTOUR_M == 0
            base.line("contour200" if bold else "contour", points_of(line))


def write_relief(terrain, path):
    height = terrain.ReadAsArray().astype(float)
    shade = gdal.DEMProcessing("", terrain, "hillshade", format="MEM", multiDirectional=True, zFactor=1.1)
    light = np.clip(0.42 + shade.ReadAsArray().astype(float) / 255 * 0.78, 0, 1.12)
    levels = [level for level, _ in HEIGHT_COLORS]
    picture = gdal.GetDriverByName("MEM").Create("", height.shape[1], height.shape[0], 3, gdal.GDT_Byte)
    for channel in range(3):
        tone = np.interp(height, levels, [color[channel] for _, color in HEIGHT_COLORS])
        picture.GetRasterBand(channel + 1).WriteArray(np.clip(tone * light, 0, 255).astype(np.uint8))
    gdal.GetDriverByName("JPEG").CreateCopy(str(path), picture, options=["QUALITY=82"])


def inside_of_frame():
    """West, south and side of the forecast inside of the frame."""
    side = AREA["cols"] * AREA["pixel_m"]
    area = [AREA["west"] - WEST, AREA["north"] - side - SOUTH, side]
    if min(area) < 0 or area[0] + side > WIDTH or area[1] + side > HEIGHT:
        sys.exit("the area of the forecast is not inside of the frame")
    return area


def main(answer, dem, out):
    area = inside_of_frame()
    terrain = gdal.Warp("", dem, format="MEM", dstSRS=f"EPSG:{AREA['epsg']}", xRes=PIXEL_M, yRes=PIXEL_M,
                        outputBounds=(WEST, SOUTH, WEST + WIDTH, SOUTH + HEIGHT), resampleAlg="cubicspline")
    base = Base()
    add_contours(base, terrain)
    add_osm(base, json.loads(Path(answer).read_text())["elements"])
    made = {
        "size": [WIDTH, HEIGHT],
        "origin": [WEST, SOUTH],
        "area": area,
        "layers": base.layers,
        "points": base.points,
    }
    # Without it the node takes the background for one in the first zone.
    if AREA["epsg"] != FIRST_EPSG:
        made["epsg"] = AREA["epsg"]
    write_relief(terrain, Path(out, "relief.jpg"))
    Path(out, "base.json").write_text(json.dumps(made, ensure_ascii=False, separators=(",", ":")) + "\n")
    print({kind: len(found) for kind, found in base.layers.items()}, len(base.points), "names")


if __name__ == "__main__":
    if len(sys.argv) not in (4, 6):
        sys.exit(__doc__)
    main(*sys.argv[1:4])
