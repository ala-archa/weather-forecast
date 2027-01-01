"""Tests of the area that the tools take from the settings: python3 -B tools/test_settings.py"""

import tempfile
import unittest
from pathlib import Path

from settings import PROJECT, area_of


class Settings(unittest.TestCase):
    def area(self, *changes):
        text = PROJECT.read_text()
        for old, new in changes:
            self.assertEqual(text.count(old), 1, old)
            text = text.replace(old, new)
        with tempfile.TemporaryDirectory() as place:
            file = Path(place, "project.yaml")
            file.write_text(text)
            return area_of(file)

    def test_first_area_is_in_zone_43(self):
        self.assertEqual(area_of(), {
            "id": "area7", "west": 459531, "north": 4710825, "cols": 235, "pixel_m": 30, "epsg": 32643})

    def test_zone_is_that_of_the_settings(self):
        found = self.area(("crs: EPSG:32643", 'crs: "EPSG:32632" # Alps'), ("id: area7", "id: valais"))
        self.assertEqual((found["epsg"], found["id"]), (32632, "valais"))

    def test_other_projections_are_refused(self):
        for crs in ("EPSG:32743", "EPSG:32600", "EPSG:32661", "EPSG:4326", "32643", ""):
            with self.assertRaises(SystemExit, msg=crs):
                self.area(("crs: EPSG:32643", f"crs: {crs}"))


if __name__ == "__main__":
    unittest.main()
