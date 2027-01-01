// The page: asks the node, decides what may be shown and spreads the chosen hour and point.

import {
  CELLS, LAYERS, PLACE, REASONS, SIDE, STATES, STATION, ZONE_WARNING, agoText, bannerOf, calendar, cautionOf, cellValue, colorOf, credits,
  decode, describe, emptyText, glance, hourLabel, hourStart, lastingTexts, local, mark, moveOffset, number, passingNames, since, sourcesText, trust,
} from './data.js';
import { createMap } from './map.js';
import { createPlots, createStrip } from './plots.js';
import { createTable, windArrow } from './table.js';

const API = '/map/v1';
const TICK_MS = 1000;
const POLL_MS = 60_000;
const RETRY_MS = 10_000;
const REQUEST_MS = 30_000;
/** Read layers are kept to go back and forth in time, 110 kB each. */
const KEPT_PLANES = 80;
/** Neighbours are read when nothing has been chosen for this long. */
const CALM_MS = 600;
/** An hour of the day that a button of the day leads to. */
const MORNING = 8;
/** For how long the map explains a touch beyond the forecast. */
const HINT_MS = 2500;
const MAP_ONLY = { id: 'none', name: 'Только карта', fields: [] };
/** Layers with buttons of their own, the rest is in the list. */
const MAIN = ['t2', 'wind', 'gust', 'precip', 'cloud', 'chill', 'none'];
const SHORT = { precip: 'Осадки', chill: 'Ощущается' };
const CHOICES = [...LAYERS, MAP_ONLY];

const el = (id) => document.getElementById(id);
const state = { status: null, manifest: null, known: false, ground: null, cell: STATION, offset: 0, layer: LAYERS[0], planes: new Map() };
/**
 * What the screen shows: the release, its status and the moment when that status was asked for.
 * Apart from `state`, which may already be ahead of the screen. Null while the forecast is hidden.
 */
let view = null;
let asked = null;
/** Stream that the node has told of first. */
let stream = null;
let checking = false;
let check = 0;
let turn = 0;
/** The turn that reads layers for a moving hour. Only one does, it catches up with the last hour. */
let following = 0;
let map = null;
let mapAsked = false;
/** The background does not depend on the forecast, so it is on its way from the start. */
const base = readBase();
// Whoever draws the map looks at the failure.
base.catch(() => {});
/** Layer, planes and hour that are on the map. */
let drawn = null;
/** Hours of the point asked for before the manifest has come. */
let early = null;
let calm = 0;
/** Release whose other main layers have been read ahead. */
let stocked = null;
let hint = 0;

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
  state.planes.clear();
  state.known = false;
  state.ground = null;
  drawn = null;
  clearTimeout(calm);
  el('forecast').hidden = true;
  el('blocked').hidden = false;
  el('blocked').textContent = REASONS[reason];
  el('warning').hidden = true;
  for (const id of ['release', 'sources', 'warning', 'fresh', 'lasting']) el(id).textContent = '';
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
  stream ??= status.stream;
  if (status.stream !== stream) {
    // Another stream is another area or kind, with numbers of its own, and came with a new program.
    location.reload();
    return;
  }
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
  if (!same || reload) await show(reload);
}

/** A plane of a layer, asked for once while the release is shown. */
function plane(seq, offset, field) {
  const { planes } = state;
  const key = `${seq}/${offset}/${field}`;
  if (!planes.has(key)) {
    const reading = get(`/releases/${seq}/layers/${offset}/${field}`)
      .then((answer) => answer.arrayBuffer()).then((bytes) => decode(bytes));
    // A failure is not kept, the next turn asks again.
    reading.catch(() => planes.delete(key));
    planes.set(key, reading);
    if (planes.size > KEPT_PLANES) planes.delete(planes.keys().next().value);
  }
  return planes.get(key);
}

/** Hours of a point. Those on the screen are not asked for again. */
async function hoursOf({ seq, first_offset: first, usable_hours: count }, cell) {
  const known = view && !view.renew && view.point.seq === seq && view.cell === cell && view.first === first;
  if (known && view.point.series.length === count) return view.point;
  const path = `/releases/${seq}/point?col=${cell % SIDE}&row=${Math.floor(cell / SIDE)}&first=${first}&count=${count}`;
  const started = early?.path === path ? early.reading : null;
  early = null;
  return started ?? (await get(path)).json();
}

/** Heights and glaciers, 220 kB that only their own layers need. */
function ground(seq) {
  if (state.ground?.seq !== seq) {
    const reading = get(`/releases/${seq}/static`).then((answer) => answer.arrayBuffer()).then((bytes) => {
      const planes = decode(bytes, 2);
      return { height: planes.subarray(0, CELLS), glacier: planes.subarray(CELLS) };
    });
    const asked = { seq, reading };
    reading.catch(() => {
      if (state.ground === asked) state.ground = null;
    });
    state.ground = asked;
  }
  return state.ground.reading;
}

/** At the first opening everything is asked for at once, every answer takes its time on a slow link. */
function startEarly({ seq, first_offset: first, usable_hours: count }) {
  const { cell, layer } = state;
  for (const field of layer.fields) plane(seq, first, field);
  const path = `/releases/${seq}/point?col=${cell % SIDE}&row=${Math.floor(cell / SIDE)}&first=${first}&count=${count}`;
  const reading = get(path).then((answer) => answer.json());
  reading.catch(() => {});
  early = { path, reading };
}

/** Shows what is chosen, with the release and the hours of the last status. */
async function show(reload = false) {
  const mine = ++turn;
  tell();
  const { seq, first_offset: first, usable_hours: count } = state.status;
  if (reload) {
    state.planes.clear();
    state.ground = null;
    if (view) view.renew = true;
  }
  if (state.manifest?.seq !== seq || !state.known) {
    if (!state.manifest) startEarly(state.status);
    const manifest = await (await get(`/releases/${seq}`)).json();
    if (mine !== turn) return;
    const offset = state.manifest
      ? moveOffset(state.offset, state.manifest.anchor, manifest.anchor, first, count) : first;
    // What was asked for early belongs to this release.
    for (const key of state.planes.keys()) if (!key.startsWith(`${seq}/`)) state.planes.delete(key);
    Object.assign(state, { manifest, known: true, offset });
  }
  state.offset = moveOffset(state.offset, state.manifest.anchor, state.manifest.anchor, first, count);
  await load(mine);
}

/** Reads the chosen layer and point, everything comes from one release. */
async function load(mine) {
  const { status, start, manifest, offset, cell, layer } = state;
  const { seq, first_offset: first } = status;
  const isGround = layer.fields.length === 0 && layer !== MAP_ONLY;
  const [point, terrain, ...planes] = await Promise.all([
    hoursOf(status, cell), isGround ? ground(seq) : {}, ...layer.fields.map((field) => plane(seq, offset, field)),
  ]);
  if (mine !== turn) return;
  const sameHours = view?.point === point && view.first === first && view.status.seq === seq;
  view = { status, start, manifest, point, cell, first };
  if (el('forecast').hidden) reveal();
  if (!sameHours) drawPoint();
  // The hour may have gone further meanwhile, the map says which one it draws.
  drawHour();
  drawMap(layer, { ...terrain, ...Object.fromEntries(layer.fields.map((field, i) => [field, planes[i]])) });
  map.mark(cell);
  el('now').classList.remove('late');
  if (offset === state.offset) map.wait(false);
  document.body.dataset.shown = [seq, offset, layer.id, cell].join(' ');
  showStatus();
  if (!mapAsked) loadBase();
  clearTimeout(calm);
  calm = setTimeout(readAhead, CALM_MS, mine);
}

/** The next and the last hour, then other main layers of this one, one after another. */
async function readAhead(mine) {
  const { layer, offset, status: { seq, first_offset: first, usable_hours: count } } = state;
  const near = [offset + 1, offset - 1].filter((hour) => hour >= first && hour < first + count);
  const wanted = near.flatMap((hour) => layer.fields.map((field) => [hour, field]));
  if (stocked !== seq) for (const one of LAYERS) if (MAIN.includes(one.id)) wanted.push(...one.fields.map((field) => [offset, field]));
  for (const [hour, field] of wanted) {
    if (mine !== turn || document.hidden) return;
    try {
      await plane(seq, hour, field);
    } catch {
      // It will be asked for again when it is chosen, and then the failure is told.
      return;
    }
  }
  stocked = seq;
}

/** What a touch changes at once, out of what is here already. The numbers of the point follow. */
function touched(cell) {
  if (!view || !map) return;
  map.mark(cell);
  if (drawn?.offset === state.offset) pinOf(cell);
  el('now').classList.toggle('late', cell !== view.cell);
}

/** The forecast appears for the first time or comes back. */
function reveal() {
  el('forecast').hidden = false;
  el('blocked').hidden = true;
  el('blocked').textContent = '';
  if (map) map.wake();
  else map = createMap(el('map'), { pick: (cell) => choose({ cell }), outside: explain });
}

async function readBase() {
  const answer = await fetch(new URL('base.json', import.meta.url).href, { signal: AbortSignal.timeout(REQUEST_MS) });
  if (!answer.ok) throw new Error(String(answer.status));
  return answer.json();
}

/** Without the background there is no map, all numbers of the point are shown all the same. */
async function loadBase() {
  mapAsked = true;
  try {
    map.addBase(await base.catch(readBase));
  } catch (error) {
    mapAsked = false;
    // Another version of the program gives its files under other addresses.
    const again = error.message === '404' ? 'Обновите страницу.' : 'Она появится, когда прогноз обновится.';
    el('note').textContent = `Карта не загрузилась. ${again}`;
  }
}

/** Something was chosen. A failure is explained by the status of the node. */
async function choose(change) {
  Object.assign(state, change);
  if (!state.status) return;
  if ('cell' in change) touched(change.cell);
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
  const generated = Date.parse(manifest.generated);
  const published = local(generated);
  const from = local(hourStart(manifest.anchor, status.first_offset));
  put('release', `Выпуск ${manifest.seq}: ${moved ? 'проверяется…' : STATES[status.state]}. `
    + `Опубликован ${published.day}, ${published.time}, возраст ${age} ч, впереди ${status.usable_hours} ч с ${from.day}, ${from.time}.`);
  put('sources', sourcesText(manifest, age));
  const aging = status.state === 'aging' ? ', начинает устаревать' : '';
  put('fresh', `обновлён ${agoText(Date.parse(status.now) + since(start) - generated)}${aging}`);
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

const make = (tag, text = '', className = '') => Object.assign(document.createElement(tag), { textContent: text, className });

function rowOf(name, ...value) {
  const row = make('div');
  const text = make('dd');
  text.append(...value);
  row.append(make('dt', name), text);
  return row;
}

/** Whatever does not depend on the chosen hour. */
function drawPoint() {
  const { manifest, point, cell, first } = view;
  const { series } = point;
  const banner = [bannerOf(manifest.kind), ZONE_WARNING].filter(Boolean).join(' · ');
  el('banner').hidden = !banner;
  put('banner', banner);
  put('credits', credits(manifest.terrain));
  const height = point.z_m === null ? 'высота неизвестна' : `${point.z_m} м`;
  put('place', cell === STATION ? PLACE.station.name : 'Точка на карте');
  put('ground', `Рельеф ${height}${cell === STATION ? `, станция ${Math.round(PLACE.station.elevation_m)} м` : ''}`);
  put('lasting', lastingTexts(series.reduce((all, { flags }) => all | (flags ?? 0), 0)).join(' '));
  Object.assign(el('hour'), { min: first, max: first + series.length - 1 });
  el('days').replaceChildren(...daysOf(manifest, first, series.length).map(([name, offset]) => {
    const button = make('button', name);
    button.onclick = () => pickHour(offset);
    return button;
  }));
  drawSeries();
}

/** Buttons of the days: the first hour, then the morning of every next day. */
function daysOf(manifest, first, count) {
  const days = [['Сейчас', first]];
  for (let offset = first + 1; offset < first + count; offset += 1) {
    const { hour, weekday, day } = calendar(hourStart(manifest.anchor, offset));
    if (hour === '00') days.push([`${weekday} ${day}`, offset + MORNING]);
  }
  return days;
}

/** Charts and the table. Hidden ones are drawn when they are opened. */
function drawSeries() {
  if (!view) return;
  const { manifest, point, first } = view;
  const start = hourStart(manifest.anchor, first);
  strip.draw(point.series, start);
  if (el('plots').offsetWidth > 0) plots.draw(point.series, start);
  if (el('table').offsetWidth > 0) table.draw(point.series, start);
}

/** Numbers of the chosen hour. They are all here already, only the map has to be read. */
function drawHour() {
  const { manifest, point, first } = view;
  const { offset } = state;
  const index = offset - first;
  const hour = point.series[index];
  const { weekday } = calendar(hourStart(manifest.anchor, offset));
  put('time', hourLabel(manifest.anchor, offset));
  put('moment', `${weekday}, ${hourLabel(manifest.anchor, offset)}`);
  el('hour').value = offset;
  el('hour').setAttribute('aria-valuetext', hourLabel(manifest.anchor, offset));
  el('back').disabled = index === 0;
  el('next').disabled = index === point.series.length - 1;
  const { t2, chill, range, tiles } = glance(hour);
  put('t2', t2);
  el('t2').classList.toggle('none', hour.t2 === null);
  put('chill', chill);
  put('range', range);
  el('tiles').replaceChildren(...tiles.map(([name, value, note], i) => {
    const arrow = i === 0 && hour.wind_from_deg !== null ? [windArrow(hour.wind_from_deg), ' '] : [];
    return rowOf(name, ...arrow, value, make('small', note));
  }));
  const remarks = passingNames(hour.flags ?? 0);
  el('remarks').hidden = remarks.length === 0;
  put('remarks', remarks.length > 0 ? `Точность часа ниже: ${remarks.join(', ')}.` : '');
  const ice = point.ice_percent === null ? 'нет данных' : `${point.ice_percent} %`;
  el('values').replaceChildren(...[...describe(hour), ['Доля ледника', ice]].map(([name, value]) => rowOf(name, value)));
  strip.choose(index);
  if (el('plots').offsetWidth > 0) plots.choose(index);
  if (el('table').offsetWidth > 0) table.choose(index);
}

function drawMap(layer, planes) {
  const { offset, cell } = state;
  const parts = Object.values(planes);
  const same = drawn && drawn.layer === layer && drawn.offset === offset && parts.every((part, i) => part === drawn.parts[i]);
  if (!same) paint(layer, planes);
  drawn = { layer, planes, parts, offset };
  pinOf(cell);
}

/** Value of a cell of the drawn layer. */
function pinOf(cell) {
  const { layer, planes, offset } = drawn;
  const time = layer.interval ? `${hourLabel(view.manifest.anchor, offset, true)}: ` : '';
  const text = layer === MAP_ONLY ? '' : cellText(layer, planes, cell);
  clearTimeout(hint);
  hint = 0;
  view.pin = text && `${time}${text}`;
  put('pin', view.pin);
}

function paint(layer, planes) {
  const empty = map.draw(layer, planes);
  drawLegend(layer);
  const row = el('main-layers');
  for (const button of row.children) {
    const chosen = button.dataset.layer === layer.id;
    button.setAttribute('aria-pressed', chosen);
    // On a phone the row is moved by a finger, and its end fades out.
    if (chosen) row.scrollLeft = Math.min(button.offsetLeft - row.offsetLeft, Math.max(row.scrollLeft, button.offsetLeft - row.offsetLeft + button.offsetWidth + 24 - row.clientWidth));
  }
  const inList = !MAIN.includes(layer.id);
  el('layer').value = inList ? layer.id : '';
  el('layer').classList.toggle('on', inList);
  el('note').textContent = empty === CELLS ? emptyText(layer) : cautionOf(layer, view.manifest);
}

function cellText(layer, planes, cell) {
  if (layer.codes) return layer.codes[planes[layer.id][cell]]?.[0] ?? 'нет данных';
  const value = cellValue(layer, planes, cell);
  if (layer.states && value === null) return layer.states[planes.snow_state[cell]]?.[0] ?? 'нет данных';
  if (layer.id === 'flags') return value === null ? 'нет данных' : passingNames(value).join(', ') || 'замечаний нет';
  return number(value, layer.unit, ['°C', 'м/с', 'гПа'].includes(layer.unit) ? 1 : layer.unit === 'мм' ? 2 : 0);
}

/** A touch beyond the forecast is answered for a moment in place of the value. */
function explain() {
  clearTimeout(hint);
  put('pin', 'Здесь прогноза нет, он только внутри рамки');
  hint = setTimeout(() => put('pin', view?.pin ?? ''), HINT_MS);
}

function drawLegend(layer) {
  const legend = el('legend');
  legend.replaceChildren();
  if (layer.id === 'none') return;
  const { min, max, step, unit, classes } = layer;
  if (classes) {
    const [steps, starts] = [make('div', '', 'steps'), make('div', '', 'classes')];
    classes.forEach(([from, color]) => {
      const part = make('i');
      part.style.background = color;
      steps.append(part);
      starts.append(make('span', number(from, '', from % 1 ? 1 : 0).trim()));
    });
    legend.append(steps, starts);
  } else if (!layer.codes) {
    const parts = step ? (max - min) / step : 24;
    const steps = make('div', '', 'steps');
    for (let i = 0; i <= parts; i += 1) {
      const part = make('i');
      part.style.background = `rgb(${colorOf(layer, min + (max - min) * i / parts)})`;
      steps.append(part);
    }
    const ends = make('div', '', 'ends');
    // As many numbers as fit without fractions.
    const count = [3, 4, 5].find((parts) => Number.isInteger((max - min) / parts)) ?? 1;
    for (let i = 0; i <= count; i += 1) {
      ends.append(make('span', number(min + (max - min) * i / count, i === count ? unit : '').trim()));
    }
    legend.append(steps, ends);
  }
  const key = (name, look, color) => {
    const sign = make('i', '', look);
    if (color) sign.style.background = color;
    const item = make('span', '', 'key');
    item.append(sign, name);
    legend.append(item);
  };
  if (classes) legend.append(make('span', unit, 'key unit'));
  for (const [name, color] of Object.values(layer.codes ?? layer.states ?? {})) key(name, '', color);
  key('нет данных', 'hatch');
  if (layer.id === 'glacier') legend.append(make('p', 'По контурам 1994 и 2002 годов.', 'small'));
}

function move(right, down) {
  const row = Math.min(SIDE - 1, Math.max(0, Math.floor(state.cell / SIDE) + down));
  const col = Math.min(SIDE - 1, Math.max(0, state.cell % SIDE + right));
  choose({ cell: row * SIDE + col }).then(() => map?.follow());
}

/** Numbers follow the hour at once. The map asks only for the hour where the hand has stopped. */
export async function pickHour(offset) {
  if (!state.status) return;
  const { first_offset: first, usable_hours: count } = state.status;
  state.offset = Math.min(first + count - 1, Math.max(first, offset));
  if (reading()) {
    drawHour();
    map.wait(true);
  }
  if (following === turn) return;
  let drawn;
  do {
    drawn = state.offset;
    const shown = choose({});
    following = turn;
    await shown;
    if (following !== turn) return;
  } while (view && drawn !== state.offset);
  following = 0;
}

const strip = createStrip(el('scale'));
const pickIndex = (index) => view && pickHour(view.first + index);
const plots = createPlots(el('plots'), pickIndex);
const table = createTable(el('table'), pickIndex);

function openView(asTable) {
  el('plots').hidden = asTable;
  el('table').hidden = !asTable;
  el('as-plots').setAttribute('aria-pressed', !asTable);
  el('as-table').setAttribute('aria-pressed', asTable);
  redraw();
}

/** The size, the theme or the open view has changed, the numbers are the same. */
export function redraw() {
  if (!view) return;
  drawSeries();
  drawHour();
}

for (const id of MAIN) {
  const layer = CHOICES.find((one) => one.id === id);
  const button = make('button', SHORT[id] ?? layer.name);
  button.dataset.layer = id;
  button.onclick = () => choose({ layer });
  el('main-layers').append(button);
}
const rest = new Option('Ещё…', '');
rest.disabled = true;
el('layer').append(rest, ...LAYERS.filter(({ id }) => !MAIN.includes(id)).map(({ id, name }) => new Option(name, id)));
el('layer').value = '';
el('layer').onchange = () => choose({ layer: LAYERS.find(({ id }) => id === el('layer').value) });
el('map').onkeydown = (event) => {
  const step = event.shiftKey ? 10 : 1;
  const steps = { ArrowLeft: [-step, 0], ArrowRight: [step, 0], ArrowUp: [0, -step], ArrowDown: [0, step] }[event.key];
  const zoom = { '+': 1, '=': 1, '-': -1 }[event.key];
  if (event.ctrlKey || event.metaKey || !(steps || zoom)) return;
  event.preventDefault();
  if (steps) move(...steps);
  else map?.zoom(zoom);
};
el('station').onclick = () => {
  map?.home();
  choose({ cell: STATION });
};
el('hour').oninput = () => pickHour(Number(el('hour').value));
el('back').onclick = () => pickHour(state.offset - 1);
el('next').onclick = () => pickHour(state.offset + 1);
el('as-plots').onclick = () => openView(false);
el('as-table').onclick = () => openView(true);
document.addEventListener('theme', redraw);
document.fonts?.ready.then(redraw);
let width = innerWidth;
addEventListener('resize', () => {
  // The bar of a phone changes only the height.
  if (innerWidth !== width) redraw();
  width = innerWidth;
});
document.addEventListener('visibilitychange', () => {
  if (!document.hidden) wake();
});
addEventListener('pageshow', (event) => {
  if (event.persisted) wake();
});
addEventListener('online', wake);
refresh();
setInterval(tick, TICK_MS);
