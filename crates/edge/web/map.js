// The map: our own copy of OpenStreetMap under one layer of the forecast. Everything is in metres of
// the forecast grid, so a cell of the layer lies exactly where it has been calculated.

import { CELLS, PLACE, SIDE, arrowDegrees, cellColor, cellValue, shortText } from './data.js';

const { L } = window;
const CELL_M = PLACE.grid.cell_m;
/** Pixels of the drawn layer to a cell. */
const PIXELS = 4;
const HATCH = [[138, 138, 138], [255, 255, 255]];
const ZOOM = { minZoom: -5, maxZoom: 0.5, zoomSnap: 0.25, zoomDelta: 0.75 };
/** Cells between two numbers on the map and the least distance between them, pixels. */
const GAPS = [3, 5, 8, 12, 16, 20, 25, 30, 40, 60];
const APART = 62;
/** How far one can look beyond the background, metres. */
const MARGIN_M = 600;

const filled = (fillColor, fillOpacity, border) =>
  ({ fill: true, fillColor, fillOpacity, weight: border ? 1 : 0, color: border ?? fillColor });
const line = (color, weight, more) => ({ color, weight, ...more });
/** In the order of drawing: the ground lies under the forecast, lines lie over it. */
const GROUND = {
  ice: filled('#d3ecf7', 0.75, '#7fb9d6'),
  scree: filled('#8a8073', 0.1),
  wood: filled('#7fb069', 0.4),
  scrub: filled('#a9c48a', 0.35),
  lake: filled('#5aa3d8', 1, '#2f7fd0'),
};
const LINES = {
  contour: line('#a0703c', 0.6, { opacity: 0.4 }),
  contour200: line('#8a5a28', 1.1, { opacity: 0.55 }),
  ridge: line('#5b4a3a', 1.4, { opacity: 0.5, dashArray: '1 5' }),
  cliff: line('#444444', 1.5),
  stream: line('#2f7fd0', 1.3),
  river: line('#2f7fd0', 2.2),
  road: line('#7d6b57', 5),
  path: line('#b3261e', 2, { dashArray: '6 4' }),
  building: filled('#4b4038', 1, '#4b4038'),
};
const PANES = { relief: 200, ground: 210, weather: 220, lines: 230, names: 240 };
/** Which names are kept when they do not fit together. A higher peak goes first. */
const RANKS = { hut: 0, peak: 1, camp: 2, pass: 3, fall: 4 };
const HOME = PLACE.station.name;

const Scale = L.Control.Scale.extend({
  _updateMetric(metres) {
    const round = this._getRoundNum(metres);
    this._updateScale(this._mScale, round < 1000 ? `${round} м` : `${round / 1000} км`, round / metres);
  },
});

/** Absolute points of a line that is told by steps. */
function walk(steps) {
  const points = [];
  for (let i = 0, x = 0, y = 0; i < steps.length; i += 2) points.push([y += steps[i + 1], x += steps[i]]);
  return points;
}

/**
 * `pick` is called with a chosen cell, `outside` with a touch beyond the forecast.
 * The node has to be visible, the library reads its size.
 */
export function createMap(node, { pick, outside }) {
  const canvas = document.createElement('canvas');
  canvas.id = 'weather';
  canvas.width = canvas.height = SIDE * PIXELS;
  const context = canvas.getContext('2d');
  const map = L.map(node, {
    crs: L.CRS.Simple, ...ZOOM, zoomControl: false, attributionControl: false, keyboard: false, wheelPxPerZoomLevel: 110,
  });
  let area = null;
  let names = [];
  let ring = null;
  let chosen = null;
  let drawn = null;

  L.control.zoom({ position: 'topright', zoomInTitle: 'Ближе', zoomOutTitle: 'Дальше' }).addTo(map);
  new Scale({ imperial: false }).addTo(map);
  const attribution = L.control.attribution({ prefix: false }).addTo(map);
  for (const [name, level] of Object.entries(PANES)) map.createPane(name).style.zIndex = level;
  const shownNames = L.layerGroup().addTo(map);

  /** A blank background has only the station, the node has none for this area. */
  function addBase({ blank, size: [width, height], area: [left, bottom, side], layers, points }) {
    attribution.addAttribution(blank ? 'Подложки для этого района нет' : '© участники OpenStreetMap');
    area = { left, bottom, side };
    names = points;
    const bounds = L.latLngBounds([bottom, left], [bottom + side, left + side]);
    area.bounds = bounds;
    map.setMaxBounds([[-MARGIN_M, -MARGIN_M], [height + MARGIN_M, width + MARGIN_M]]);
    map.fitBounds(bounds, { padding: [6, 6], animate: false });
    if (!blank) L.imageOverlay(new URL('relief.jpg', import.meta.url).href, [[0, 0], [height, width]], { pane: 'relief' }).addTo(map);
    const add = (styles, pane) => {
      const renderer = L.canvas({ pane, padding: 0.3 });
      for (const [kind, style] of Object.entries(styles)) {
        const options = { ...style, renderer, interactive: false, smoothFactor: 1.2 };
        const found = layers[kind] ?? [];
        if (style.fill) L.polygon(found.map((rings) => rings.map(walk)), options).addTo(map);
        else L.polyline(found.map(walk), options).addTo(map);
        if (kind === 'road') L.polyline(found.map(walk), { ...options, color: '#ffffff', weight: 3.5 }).addTo(map);
      }
      return renderer;
    };
    add(GROUND, 'ground');
    L.svgOverlay(canvas, bounds, { pane: 'weather' }).addTo(map);
    const renderer = add(LINES, 'lines');
    L.rectangle(bounds, { renderer, fill: false, color: '#1f3068', weight: 2, dashArray: '8 5', interactive: false }).addTo(map);
    ring = L.circleMarker([0, 0], { pane: 'names', className: 'ring', radius: 9, color: '#c2410c', weight: 4, fill: false, interactive: false });
    map.on('moveend zoomend', drawNames);
    map.on('click', ({ latlng }) => {
      const [row, col] = [(bottom + side - latlng.lat) / CELL_M, (latlng.lng - left) / CELL_M].map(Math.floor);
      if (Math.min(row, col) < 0 || Math.max(row, col) >= SIDE) outside();
      else pick(row * SIDE + col);
    });
    drawNames();
    if (chosen !== null) mark(chosen);
  }

  /** The most useful names first. Those that would run into others wait for a closer look. */
  function drawNames() {
    const view = map.getBounds().pad(0.05);
    const taken = [];
    shownNames.clearLayers();
    const rank = ([kind, name, height]) => (name === HOME ? -1 : RANKS[kind] - (Number.parseFloat(height) || 0) / 10_000);
    for (const [kind, name, height, x, y] of names.toSorted((one, other) => rank(one) - rank(other))) {
      if (!view.contains([y, x])) continue;
      const at = map.latLngToContainerPoint([y, x]);
      const box = [at.x - 7, at.y - 9, at.x + 14 + Math.max(name.length * 7.2, 36), at.y + (height ? 19 : 9)];
      if (taken.some((other) => box[0] < other[2] && box[2] > other[0] && box[1] < other[3] && box[3] > other[1])) continue;
      taken.push(box);
      const sign = document.createElement('div');
      sign.className = `name ${kind}`;
      const label = document.createElement('span');
      label.append(name);
      if (height) label.append(Object.assign(document.createElement('small'), { textContent: height }));
      sign.append(document.createElement('i'), label);
      const icon = L.divIcon({ html: sign, className: '', iconSize: [0, 0] });
      L.marker([y, x], { pane: 'names', icon, interactive: false, keyboard: false }).addTo(shownNames);
    }
    if (drawn?.layer.told) drawNumbers(view, taken);
  }

  /** Numbers of the layer, always at the same places of the ground. Names go before them. */
  function drawNumbers(view, taken) {
    const { layer, planes } = drawn;
    const scale = CELL_M * map.getZoomScale(map.getZoom(), 0);
    const gap = GAPS.find((cells) => cells * scale >= APART) ?? GAPS.at(-1);
    for (let row = Math.floor(gap / 2); row < SIDE; row += gap) {
      for (let col = Math.floor(gap / 2); col < SIDE; col += gap) {
        const place = [area.bottom + area.side - (row + 0.5) * CELL_M, area.left + (col + 0.5) * CELL_M];
        if (!view.contains(place)) continue;
        const cell = row * SIDE + col;
        const text = shortText(layer, cellValue(layer, planes, cell));
        if (!text) continue;
        const at = map.latLngToContainerPoint(place);
        const box = [at.x - 16, at.y - 9, at.x + 16, at.y + 9];
        if (taken.some((other) => box[0] < other[2] && box[2] > other[0] && box[1] < other[3] && box[3] > other[1])) continue;
        const sign = document.createElement('div');
        sign.className = 'value';
        const degrees = arrowDegrees(layer, planes, cell);
        if (degrees !== null) {
          const arrow = document.createElement('i');
          arrow.textContent = '↑';
          arrow.style.transform = `rotate(${degrees}deg)`;
          sign.append(arrow);
        }
        sign.append(text);
        const icon = L.divIcon({ html: sign, className: '', iconSize: [0, 0] });
        L.marker(place, { pane: 'names', icon, interactive: false, keyboard: false }).addTo(shownNames);
      }
    }
  }

  function mark(cell) {
    chosen = cell;
    if (!area) return;
    const [row, col] = [Math.floor(cell / SIDE), cell % SIDE];
    ring.setLatLng([area.bottom + area.side - (row + 0.5) * CELL_M, area.left + (col + 0.5) * CELL_M]).addTo(map);
  }

  return {
    addBase,
    mark,
    zoom: (steps) => map.zoomIn(steps * ZOOM.zoomDelta),
    /** The whole forecast is in view again. */
    home: () => area && map.fitBounds(area.bounds, { padding: [6, 6] }),
    /** The chosen cell must not stay beyond the edge when it is moved by keys. */
    follow: () => ring && map.panInside(ring.getLatLng(), { padding: [30, 30] }),
    /** After the page was hidden: its size may have changed. */
    wake: () => map.invalidateSize({ pan: false }),
    /** What is drawn belongs to another hour until the new one arrives. */
    wait: (waiting) => map.getPane('weather').classList.toggle('waiting', waiting),
    /** Draws a layer, tells how many cells have no data. */
    draw: (layer, planes) => {
      drawn = { layer, planes };
      // The ground turns grey under a layer, so its colors are those of the legend.
      node.classList.toggle('covered', layer.id !== 'none');
      if (area) drawNames();
      return drawWeather(context, layer, planes);
    },
  };
}

function drawWeather(context, layer, planes) {
  const size = SIDE * PIXELS;
  context.clearRect(0, 0, size, size);
  if (layer.id === 'none') return 0;
  const cells = new OffscreenCanvas(SIDE, SIDE);
  const cellContext = cells.getContext('2d');
  const image = cellContext.createImageData(SIDE, SIDE);
  const gaps = [];
  for (let cell = 0; cell < CELLS; cell += 1) {
    const color = cellColor(layer, planes, cell);
    if (color === null) gaps.push(cell);
    const [red, green, blue] = color ?? HATCH[1];
    const at = 4 * cell;
    image.data[at] = red;
    image.data[at + 1] = green;
    image.data[at + 2] = blue;
    image.data[at + 3] = 255;
  }
  cellContext.putImageData(image, 0, 0);
  // Only numbers have something between two cells, names do not.
  context.imageSmoothingEnabled = !layer.codes && !layer.states && gaps.length === 0;
  context.drawImage(cells, 0, 0, size, size);
  drawGaps(context, gaps);
  return gaps.length;
}

function drawGaps(context, gaps) {
  if (gaps.length === 0) return;
  const tile = new OffscreenCanvas(8, 8);
  const tileContext = tile.getContext('2d');
  for (let at = 0; at < 64; at += 1) {
    const [x, y] = [at % 8, Math.floor(at / 8)];
    tileContext.fillStyle = `rgb(${HATCH[(x + y) % 8 < 3 ? 0 : 1]})`;
    tileContext.fillRect(x, y, 1, 1);
  }
  context.fillStyle = context.createPattern(tile, 'repeat');
  for (const cell of gaps) context.fillRect((cell % SIDE) * PIXELS, Math.floor(cell / SIDE) * PIXELS, PIXELS, PIXELS);
}
