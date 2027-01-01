# Background of the map

`relief.jpg` and `base.json` are made by `tools/basemap.py` and are not edited by hand:

```sh
curl --compressed -A offline-map-prep/1.0 -o answer.json \
  --data-urlencode data@crates/edge/web/terrain/osm.overpassql https://overpass-api.de/api/interpreter
make basemap OSM=answer.json
```

For another area the files are not built in. They go to a directory of the node, `map.basemap_dir` of
`weather-forecast-edge.yaml`:

```sh
python3 -B tools/basemap.py answer.json dem.tif <directory> <project.yaml> <west,south,width,height>
```

- `answer.json` is the answer to the same query with the corners of the other area, without `date`.
- The frame is in metres of the zone in `area.crs` of the settings and holds the whole `area` of the settings. The picture has a
  pixel to 15 m and at most 3840×2160 pixels.
- `base.json` tells by `origin` where it lies and by `epsg` in which zone. Without `epsg` it is
  EPSG:32643, like the built-in one. The node shows it only if `area` is that of its settings.

- OpenStreetMap as of 2026-12-31T19:48:05Z. SHA-256 of the answer that was used, 15 MB, not in git:
  `2e6266971a813cffb68ff955197e60f0dbcf8af50796177085f13f45e74f5dcc`. It was asked for without the
  `date` of the query, which is there to get the same state again.
- Relief is `geo/data/cop_all.tif` of the specification. The files were written with GDAL 3.8.2,
  another version may pack the picture in other bytes.
- Ready tiles of openstreetmap.org are not used, their terms forbid offline copies.
- Licences are in `../licenses.txt`. `base.json` is a derived database under ODbL 1.0.
