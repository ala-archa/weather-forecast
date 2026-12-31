import {
  CELLS, LAYERS, REASONS, SIDE, STATES, STATION, bannerOf, cellColor, colorOf, credits, decode, describe,
  hourLabel, hourStart, local, moveOffset, sourcesText, trust, valueAt,
} from './data.js';

const API = '/map/v1';
const PIXELS = 4;
const TICK_MS = 1000;
const POLL_MS = 60_000;
const RETRY_MS = 10_000;
const REQUEST_MS = 30_000;

const el = (id) => document.getElementById(id);
const state = { status: null, manifest: null, terrain: null, cell: STATION, offset: 0, planes: null, series: null };
/**
 * What the screen shows: the release, its status and the moment when that status was asked for.
 * Apart from `state`, which may already be ahead of the screen. Null while the forecast is hidden.
 */
let view = null;
let asked = null;
let checking = false;
let check = 0;
let turn = 0;

/** The release or the time has moved on, so the status has to be read again. */
class Moved extends Error {}
class Refused extends Error {}

/** For the tab of departures. Without it nobody listens. */
const tell = () => document.dispatchEvent(new Event('forecast'));

/** What the screen shows, null while it is behind the chosen point, the release or the hour. */
export function reading() {
  const { status, cell } = state;
  const current = view && view.cell === cell && view.first === status.first_offset && view.status.seq === status.seq;
  return current ? { ...view, elapsed: since(view.start) } : null;
}

const mark = () => ({ wall: Date.now(), steady: performance.now() });
/** The steady clock may stand while the device sleeps, the wall clock may be set back. */
const since = ({ wall, steady }) => Math.max(Date.now() - wall, performance.now() - steady);

async function get(path) {
  const answer = await fetch(API + path, { signal: AbortSignal.timeout(REQUEST_MS) });
  if (answer.status === 410 || answer.status === 422) throw new Moved(path);
  if (!answer.ok) {
    const { error } = await answer.json().catch(() => ({}));
    if (error === 'clock_unknown') throw new Moved(path);
    throw new Refused(error ?? String(answer.status));
  }
  return answer;
}

/** Hides the forecast and tells why. */
function block(reason) {
  turn += 1;
  view = null;
  // Nothing old may appear when the forecast comes back.
  state.planes = state.series = null;
  el('forecast').hidden = true;
  el('blocked').hidden = false;
  el('blocked').textContent = REASONS[reason];
  el('warning').hidden = true;
  for (const id of ['release', 'sources', 'warning']) el(id).textContent = '';
  delete document.body.dataset.shown;
  tell();
}

/** Asks the node what may be shown now. Choosing a point or an hour never delays it. */
export async function refresh(reload = false) {
  const mine = ++check;
  checking = true;
  try {
    try {
      await ask(mine, reload);
    } catch (error) {
      if (!(error instanceof Moved)) throw error;
      await ask(mine, reload);
    }
  } catch (error) {
    if (mine === check) block(error instanceof Refused || error instanceof Moved ? 'broken' : 'offline');
  }
  if (mine === check) checking = false;
}

async function ask(mine, reload) {
  if (mine !== check) return;
  const start = mark();
  asked = start;
  const status = await (await get('/status')).json();
  if (mine !== check) return;
  if (!(status.state in STATES) || status.usable_hours === 0) {
    block(status.state in REASONS ? status.state : 'broken');
    return;
  }
  state.status = status;
  state.start = start;
  const same = view && ['seq', 'first_offset', 'usable_hours'].every((key) => view.status[key] === status[key]);
  // What the node says about the shown release is told at once, before the new hours arrive.
  if (view?.status.seq === status.seq) {
    Object.assign(view, { status, start });
    showStatus();
  }
  if (!same || reload) await show();
}

/** Shows what is chosen, with the release and the hours of the last status. */
async function show() {
  const mine = ++turn;
  tell();
  const { seq, first_offset: first, usable_hours: count } = state.status;
  if (state.manifest?.seq !== seq || !state.planes) {
    const [described, bytes] = await Promise.all([get(`/releases/${seq}`), get(`/releases/${seq}/static`)]);
    const [manifest, planes] = [await described.json(), decode(await bytes.arrayBuffer(), 2)];
    if (mine !== turn) return;
    const terrain = { height: planes.subarray(0, CELLS), glacier: planes.subarray(CELLS) };
    const offset = state.manifest
      ? moveOffset(state.offset, state.manifest.anchor, manifest.anchor, first, count) : first;
    Object.assign(state, { manifest, terrain, offset });
  }
  state.offset = moveOffset(state.offset, state.manifest.anchor, state.manifest.anchor, first, count);
  await load(mine);
}

/** Reads the chosen layer and point, everything comes from one release. */
async function load(mine) {
  const { status, start, manifest, terrain, offset, cell } = state;
  const { seq, first_offset: first, usable_hours: count } = status;
  const layer = LAYERS[el('layer').value];
  const [row, col] = [Math.floor(cell / SIDE), cell % SIDE];
  const [point, ...planes] = await Promise.all([
    get(`/releases/${seq}/point?col=${col}&row=${row}&first=${first}&count=${count}`).then((answer) => answer.json()),
    ...layer.fields.map((field) => get(`/releases/${seq}/layers/${offset}/${field}`)
      .then((answer) => answer.arrayBuffer()).then((bytes) => decode(bytes))),
  ]);
  if (mine !== turn) return;
  state.planes = { ...terrain, ...Object.fromEntries(layer.fields.map((field, i) => [field, planes[i]])) };
  state.series = point.series;
  view = { status, start, manifest, point, cell, first };
  const banner = bannerOf(manifest.kind);
  el('banner').hidden = !banner;
  el('banner').textContent = banner ?? '';
  el('credits').textContent = credits(manifest.terrain);
  el('forecast').hidden = false;
  el('blocked').hidden = true;
  el('blocked').textContent = '';
  drawMap(layer);
  drawLegend(layer);
  drawCard(point, layer);
  drawPlot();
  document.body.dataset.shown = [seq, offset, layer.id, cell].join(' ');
  showStatus();
}

/** Something was chosen. A failure is explained by the status of the node. */
async function choose(change) {
  Object.assign(state, change);
  if (!state.status) return;
  const mine = turn + 1;
  try {
    await show();
  } catch {
    if (mine === turn) await refresh(true);
  }
}

/** Changes a text only when it differs, screen readers announce every change. */
function put(id, text) {
  if (el(id).textContent !== text) el(id).textContent = text;
}

function showStatus() {
  if (!view) return;
  const { status, start, manifest } = view;
  const { age, moved, block: reason } = trust(status, manifest, since(start));
  if (reason) {
    block(reason);
    return;
  }
  const published = local(Date.parse(manifest.generated));
  const from = local(hourStart(manifest.anchor, status.first_offset));
  put('release', `Выпуск ${manifest.seq}: ${moved ? 'проверяется…' : STATES[status.state]}. `
    + `Опубликован ${published.day}, ${published.time}, возраст ${age} ч, впереди ${status.usable_hours} ч с ${from.day}, ${from.time}.`);
  put('sources', sourcesText(manifest, age));
  const stale = status.state === 'stale';
  el('warning').hidden = !stale;
  put('warning', stale ? `ПРОГНОЗ УСТАРЕЛ · ему ${age} ч, новых выпусков нет · погода могла измениться` : '');
  tell();
}

/** The page watches the time by itself, even when the node does not answer. */
function tick() {
  showStatus();
  if (checking) return;
  const calm = view && !trust(view.status, view.manifest, since(view.start)).moved;
  if (since(asked) >= (calm ? POLL_MS : RETRY_MS)) refresh();
}

/** The device has slept or the page was kept aside, what it shows may be old. */
function wake() {
  showStatus();
  refresh();
}

function drawMap(layer) {
  const { planes, cell } = state;
  const context = el('map').getContext('2d');
  const size = SIDE * PIXELS;
  const image = context.createImageData(size, size);
  const ice = el('ice').checked;
  let empty = 0;
  for (let at = 0; at < CELLS; at += 1) {
    const [row, col] = [Math.floor(at / SIDE), at % SIDE];
    const color = cellColor(layer, planes, at);
    empty += color === null;
    const light = shade(planes.height, row, col);
    const edge = ice && planes.glacier[at] >= 50 && borders(planes.glacier, row, col);
    for (let y = 0; y < PIXELS; y += 1) {
      for (let x = 0; x < PIXELS; x += 1) {
        const pixel = 4 * ((row * PIXELS + y) * size + col * PIXELS + x);
        const stripe = (row * PIXELS + y + col * PIXELS + x) % 8 < 3;
        const base = color ?? (stripe ? [138, 138, 138] : [255, 255, 255]);
        for (let i = 0; i < 3; i += 1) {
          image.data[pixel + i] = edge ? 25 : base[i] * (color ? light : 1);
        }
        image.data[pixel + 3] = 255;
      }
    }
  }
  context.putImageData(image, 0, 0);
  if (layer.id === 'wind') drawArrows(context, planes);
  drawMarks(context, cell);
  el('note').textContent = empty === CELLS
    ? 'Для этого часа слой не рассчитан.'
    : empty > 0 ? 'Штриховка: данных нет.' : '';
}

/** Light from the north-west, neutral at the border of the area. */
function shade(height, row, col) {
  if (row === 0 || col === 0 || row === SIDE - 1 || col === SIDE - 1) return 1;
  const at = row * SIDE + col;
  const around = [at + 1, at - 1, at + SIDE, at - SIDE].map((other) => valueAt(height, other, 1));
  if (around.includes(null)) return 1;
  const [east, west, south, north] = around;
  return 1 + Math.max(-0.25, Math.min(0.15, (east - west + south - north) / 250));
}

function borders(glacier, row, col) {
  return [[0, 1], [0, -1], [1, 0], [-1, 0]].some(([down, right]) => {
    const [y, x] = [row + down, col + right];
    return y >= 0 && x >= 0 && y < SIDE && x < SIDE && glacier[y * SIDE + x] < 50;
  });
}

function drawArrows(context, planes) {
  context.strokeStyle = '#191919';
  context.lineWidth = 2;
  for (let row = 10; row < SIDE; row += 18) {
    for (let col = 10; col < SIDE; col += 18) {
      const [u, v] = ['u10', 'v10'].map((field) => valueAt(planes[field], row * SIDE + col, 10));
      if (u === null || v === null || Math.hypot(u, v) < 0.5) continue;
      context.save();
      context.translate((col + 0.5) * PIXELS, (row + 0.5) * PIXELS);
      context.rotate(Math.atan2(-v, u));
      context.beginPath();
      context.moveTo(-14, 0);
      context.lineTo(14, 0);
      context.moveTo(6, -6);
      context.lineTo(14, 0);
      context.lineTo(6, 6);
      context.stroke();
      context.restore();
    }
  }
}

function drawMarks(context, cell) {
  const label = (text, x, y, width) => {
    context.fillStyle = 'rgba(255, 255, 255, .85)';
    context.fillRect(x, y, width, 34);
    context.fillStyle = '#191919';
    context.font = 'bold 24px system-ui';
    context.fillText(text, x + 8, y + 25);
  };
  label('С ↑', 590, 20, 58);
  label('1 км', 20, 604, 134);
  context.fillRect(20, 638, 1000 / 30 * PIXELS, 6);
  const [x, y] = [(cell % SIDE + 0.5) * PIXELS, (Math.floor(cell / SIDE) + 0.5) * PIXELS];
  for (const [color, width] of [['#191919', 9], ['#ffffff', 4]]) {
    context.strokeStyle = color;
    context.lineWidth = width;
    context.beginPath();
    context.arc(x, y, 14, 0, 7);
    context.stroke();
  }
}

function drawLegend(layer) {
  const legend = el('legend');
  legend.replaceChildren();
  const add = (parent, tag, className, text = '') => {
    const child = document.createElement(tag);
    child.className = className;
    child.textContent = text;
    parent.append(child);
    return child;
  };
  if (!layer.codes) {
    const stops = Array.from({ length: 11 }, (_, i) =>
      `rgb(${colorOf(layer, layer.min + (layer.max - layer.min) * i / 10)})`);
    add(legend, 'div', 'bar').style.background = `linear-gradient(90deg, ${stops.join()})`;
    const ends = add(legend, 'div', 'ends');
    for (const value of [layer.min, (layer.min + layer.max) / 2, layer.max]) {
      add(ends, 'span', '', `${String(value).replace('-', '−').replace('.', ',')} ${layer.unit}`);
    }
  }
  for (const [name, color] of Object.values(layer.codes ?? layer.states ?? {})) {
    const key = add(legend, 'span', 'key');
    add(key, 'i', '').style.background = color;
    key.append(name);
  }
  const key = add(legend, 'span', 'key');
  add(key, 'i', 'hatch');
  key.append('нет данных');
}

function drawCard(point, layer) {
  const { status, manifest, offset, cell } = state;
  const { first_offset: first, usable_hours: count } = status;
  el('time').textContent = hourLabel(manifest.anchor, offset, layer.interval);
  Object.assign(el('hour'), { min: first, max: first + count - 1, value: offset });
  el('hour').setAttribute('aria-valuetext', hourLabel(manifest.anchor, offset));
  el('back').disabled = offset === first;
  el('next').disabled = offset === first + count - 1;
  const height = point.z_m === null ? 'высота неизвестна' : `${point.z_m} м`;
  el('place').textContent = cell === STATION
    ? `Ячейка станции, рельеф ${height} (станция 3370 м)` : `Точка, рельеф ${height}`;
  const ice = point.ice_percent === null ? 'нет данных' : `${point.ice_percent} %`;
  const rows = [...describe(point.series[offset - first]), ['Доля ледника', ice]];
  el('values').replaceChildren(...rows.map(([name, value]) => {
    const row = document.createElement('div');
    const [term, text] = [document.createElement('dt'), document.createElement('dd')];
    term.textContent = name;
    text.textContent = value;
    row.append(term, text);
    return row;
  }));
}

const PLOT = { left: 56, right: 680, top: 14, bottom: 160 };
const plotX = (index, count) => PLOT.left + (PLOT.right - PLOT.left) * index / Math.max(1, count - 1);

function drawPlot() {
  const { series, status, manifest, offset } = state;
  const context = el('plot').getContext('2d');
  context.clearRect(0, 0, 690, 200);
  const known = series.map((hour) => hour.t2).filter((value) => value !== null);
  context.font = '20px system-ui';
  context.fillStyle = '#666666';
  if (known.length === 0) {
    context.fillText('нет данных', PLOT.left, 90);
    return;
  }
  const [low, high] = [Math.floor(Math.min(...known)), Math.ceil(Math.max(...known))];
  const y = (value) => PLOT.bottom - (PLOT.bottom - PLOT.top) * (value - low) / Math.max(1, high - low);
  context.lineWidth = 1;
  context.strokeStyle = '#c2c2c2';
  for (const value of new Set([low, high])) {
    context.fillText(String(value).replace('-', '−'), 4, y(value) + 7);
    context.beginPath();
    context.moveTo(PLOT.left, y(value));
    context.lineTo(PLOT.right, y(value));
    context.stroke();
  }
  series.forEach((_, index) => {
    const { day, time } = local(hourStart(manifest.anchor, status.first_offset + index));
    if (time !== '00:00') return;
    const x = plotX(index, series.length);
    context.fillRect(x, PLOT.top, 1, PLOT.bottom - PLOT.top + 8);
    if (x < 610) context.fillText(day, x + 4, 188);
  });
  context.strokeStyle = '#257de0';
  context.lineWidth = 4;
  context.beginPath();
  let drawn = false;
  series.forEach(({ t2 }, index) => {
    // A gap stays a gap.
    if (t2 !== null) context[drawn ? 'lineTo' : 'moveTo'](plotX(index, series.length), y(t2));
    drawn = t2 !== null;
  });
  context.stroke();
  const index = offset - status.first_offset;
  context.fillStyle = '#191919';
  context.fillRect(plotX(index, series.length) - 1, PLOT.top, 3, PLOT.bottom - PLOT.top);
}

function move(right, down) {
  const row = Math.min(SIDE - 1, Math.max(0, Math.floor(state.cell / SIDE) + down));
  const col = Math.min(SIDE - 1, Math.max(0, state.cell % SIDE + right));
  choose({ cell: row * SIDE + col });
}

export function pickHour(offset) {
  if (!state.status) return;
  const { first_offset: first, usable_hours: count } = state.status;
  choose({ offset: Math.min(first + count - 1, Math.max(first, offset)) });
}

/** Part of an element under the pointer, from 0 to 1. */
function under(event) {
  const box = event.currentTarget.getBoundingClientRect();
  return [(event.clientX - box.left) / box.width, (event.clientY - box.top) / box.height];
}

const inside = (part) => Math.min(SIDE - 1, Math.max(0, Math.floor(part * SIDE)));
LAYERS.forEach((layer, index) => el('layer').add(new Option(layer.name, index)));
el('layer').onchange = () => choose({});
el('ice').onchange = () => choose({});
el('map').onclick = (event) => {
  const [x, y] = under(event);
  choose({ cell: inside(y) * SIDE + inside(x) });
};
el('map').onkeydown = (event) => {
  const step = event.shiftKey ? 10 : 1;
  const steps = { ArrowLeft: [-step, 0], ArrowRight: [step, 0], ArrowUp: [0, -step], ArrowDown: [0, step] }[event.key];
  if (!steps) return;
  event.preventDefault();
  move(...steps);
};
el('west').onclick = () => move(-1, 0);
el('east').onclick = () => move(1, 0);
el('north').onclick = () => move(0, -1);
el('south').onclick = () => move(0, 1);
el('station').onclick = () => choose({ cell: STATION });
el('hour').oninput = () => pickHour(Number(el('hour').value));
el('back').onclick = () => pickHour(state.offset - 1);
el('next').onclick = () => pickHour(state.offset + 1);
el('plot').onclick = (event) => {
  if (!state.status) return;
  const count = state.status.usable_hours;
  const part = (under(event)[0] * 690 - PLOT.left) / (PLOT.right - PLOT.left);
  pickHour(state.status.first_offset + Math.round(part * (count - 1)));
};
document.addEventListener('visibilitychange', () => {
  if (!document.hidden) wake();
});
addEventListener('pageshow', (event) => {
  if (event.persisted) wake();
});
addEventListener('online', wake);
refresh();
setInterval(tick, TICK_MS);
