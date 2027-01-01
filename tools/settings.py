"""The area out of weather-forecast-project.yaml, for the tools that prepare its maps."""

import re
import sys
from pathlib import Path

PROJECT = Path(__file__).resolve().parents[1] / "config/weather-forecast-project.yaml"
# Zone of the first area. Its maps do not name it.
FIRST_EPSG = 32643


def area_of(project=PROJECT):
    """Id, edges, size and the code of the northern UTM zone, which the nodes check as well."""
    text = Path(project).read_text()
    section = re.search(r"^area:[ \t]*\n((?:[ \t#].*\n|\n)*)", text + "\n", re.M)
    section = section[1] if section else ""

    def value(key, kind):
        found = re.search(rf"""^  {key}: *["']?({kind})["']?[ \t]*(?:#.*)?$""", section, re.M)
        return found[1] if found else sys.exit(f"{project}: area.{key} is absent or wrong")

    area = {key: int(value(key, r"\d+")) for key in ("west", "north", "cols", "pixel_m")}
    epsg = int(value("crs", r"EPSG:\d+").removeprefix("EPSG:"))
    if not 32601 <= epsg <= 32660:
        sys.exit(f"{project}: area.crs must be one of EPSG:32601 to EPSG:32660")
    return area | {"id": value("id", r"[\w.-]+"), "epsg": epsg}
