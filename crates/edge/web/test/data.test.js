import assert from 'node:assert/strict';
import { test } from 'node:test';

import './place.js';
import { CHARTS, rangeOf, runsOf } from '../plots.js';
import {
  CELLS, HATCH, LAYERS, MISSING, SIDE, TRUST_MS, agoText, arrowDegrees, bannerOf, cautionOf, cellColor, cellValue, colorOf, credits, decode, describe, emptyText,
  flagNames, frameOf, glance, hourLabel, isDay, lastingTexts, local, moveOffset, passingNames, rgb, shortText, sourcesText, trust, valueAt,
  waterText, windText,
} from '../data.js';

const layer = (id) => LAYERS.find((found) => found.id === id);

test('planes are little-endian and row by row', () => {
  const bytes = new Uint8Array(CELLS * 2);
  bytes.set([0x79, 0xff], 0);
  bytes.set([0x34, 0x12], 2 * (51 * SIDE + 59));
  bytes.set([0x00, 0x80], 2 * (CELLS - 1));
  const plane = decode(bytes.buffer);
  assert.equal(valueAt(plane, 0, 10), -13.5);
  assert.equal(plane[51 * SIDE + 59], 0x1234);
  assert.equal(valueAt(plane, CELLS - 1, 10), null);
  assert.throws(() => decode(new ArrayBuffer(10)));
});

test('an empty layer tells why', () => {
  assert.match(emptyText(layer('freezing')), /мороз на всех высотах/);
  assert.match(emptyText(layer('p_gust')), /не рассчитан/);
});

test('arrows of wind and gusts point to where the wind goes', () => {
  // From the west, from the south, from the north-east, a calm and two gaps.
  const planes = {
    gust: Array(6).fill(100), u10: [100, 0, -100, 2, MISSING, 100], v10: [0, 100, -100, 2, 100, MISSING],
  };
  for (const id of ['wind', 'gust']) {
    assert.deepEqual([0, 1, 2, 3, 4, 5].map((cell) => arrowDegrees(layer(id), planes, cell)), [90, 0, -135, null, null, null]);
  }
  assert.equal(cellValue(layer('gust'), planes, 4), 10);
  assert.equal(arrowDegrees(layer('p_gust'), planes, 0), null);
});

test('a gap is never shown as a number', () => {
  const gap = { u10: [MISSING], v10: [0], phase: [MISSING], snowline: [MISSING], snow_state: [0], flags: [MISSING] };
  for (const id of ['wind', 'phase', 'snowline', 'flags']) {
    assert.equal(cellColor(layer(id), gap, 0), HATCH, id);
  }
  assert.equal(cellColor(layer('gust'), { gust: [MISSING] }, 0), HATCH);
  assert.notEqual(cellColor(layer('gust'), { gust: [0] }, 0), HATCH);
  assert.equal(cellColor(layer('phase'), { phase: [4] }, 0), HATCH);
  const empty = new Proxy({}, { get: () => null });
  for (const [name, value] of describe(empty)) assert.equal(value, 'нет данных', name);
});

test('colors stay inside of the scale', () => {
  assert.deepEqual(colorOf(layer('t2'), -99), rgb('#1c0c3a'));
  assert.deepEqual(colorOf(layer('t2'), 0), rgb('#f4f1e4'));
  assert.deepEqual(colorOf(layer('t2'), 99), rgb('#9c1f1d'));
  assert.deepEqual(colorOf(layer('t2'), 0.9), colorOf(layer('t2'), 0));
  assert.notDeepEqual(colorOf(layer('t2'), 1.1), colorOf(layer('t2'), 0));
});

test('a wind has the same color in both layers, each from its speed on', () => {
  const [wind, gust] = [layer('wind'), layer('gust')];
  for (const speed of [0, 1.9, 2, 7.9, 8, 14.9, 15, 30, 80]) assert.deepEqual(colorOf(wind, speed), colorOf(gust, speed));
  assert.deepEqual(colorOf(gust, 7.9), rgb('#74aed1'));
  assert.deepEqual(colorOf(gust, 8), rgb('#fbe08a'));
  assert.deepEqual(colorOf(gust, 80), rgb('#35104a'));
  const light = (color) => colorOf(gust, color).reduce((sum, part, i) => sum + part * [0.21, 0.72, 0.07][i], 0);
  for (const [weak, strong] of [[0, 2], [2, 4], [4, 6], [8, 10], [10, 12], [12, 15], [15, 20], [20, 25], [25, 30]]) {
    assert.ok(light(strong) < light(weak) - 15, `${weak} ${strong}`);
  }
  assert.deepEqual(colorOf(layer('precip'), 0.09), colorOf(layer('precip'), 0));
  assert.notDeepEqual(colorOf(layer('precip'), 0.1), colorOf(layer('precip'), 0));
});

test('numbers on the map are short and never stand for a gap', () => {
  assert.equal(shortText(layer('t2'), null), '');
  assert.equal(shortText(layer('t2'), -0.4), '0');
  assert.equal(shortText(layer('t2'), -12.6), '\u221213');
  assert.equal(shortText(layer('precip'), 0), '');
  assert.equal(shortText(layer('precip'), 0.25), '0,3');
  assert.equal(shortText(layer('phase'), 3), '');
  // A number on every layer of numbers, otherwise an even area looks empty.
  for (const id of ['p_wet', 'p_gust', 'rh2', 'cloud', 'freezing', 'ps']) assert.equal(shortText(layer(id), 27), '27', id);
  assert.notDeepEqual(colorOf(layer('p_wet'), 27), colorOf(layer('p_wet'), 0));
});

test('time is that of Bishkek', () => {
  assert.equal(local(Date.parse('2026-01-01T00:00:00Z')).time, '06:00');
  assert.match(hourLabel('2025-12-31T17:00:00Z', 1), /^1 янв.*, 00:00$/);
  assert.match(hourLabel('2025-12-31T17:00:00Z', 0, true), /^31 дек.*, 23:00–00:00$/);
});

test('a chosen moment survives a new release', () => {
  const [old, next] = ['2026-01-01T00:00:00Z', '2026-01-01T06:00:00Z'];
  assert.equal(moveOffset(10, old, next, 0, 72), 4);
  assert.equal(moveOffset(2, old, next, 0, 72), 0);
  assert.equal(moveOffset(83, old, old, 5, 72), 76);
});

test('wind is told by where it comes from', () => {
  assert.equal(windText(5.25, 270), '5,3\u00a0м/с, с направления З (270°)');
  assert.equal(windText(3, 359), '3,0\u00a0м/с, с направления С (359°)');
  assert.equal(windText(0.2, null), 'штиль, 0,2\u00a0м/с');
});

test('flags and credits are told by words', () => {
  assert.deepEqual(flagNames(64 | 2), ['экстраполяция', 'демонстрационные данные']);
  assert.deepEqual(flagNames(4), ['перепад температуры с высотой из другой модели']);
  assert.match(credits('cop30-demo-rgi7'), /Copernicus WorldDEM-30 © DLR/);
  assert.match(credits('hma8-v1'), /Shean/);
  assert.match(credits('other'), /Рельеф: other\. Ледники/);
});

test('trust ends by itself', () => {
  const manifest = { anchor: '2026-01-01T00:00:00Z', hours: 84 };
  const status = { now: '2026-01-01T02:59:00Z' };
  assert.deepEqual(trust(status, manifest, 59_999), { age: 2, block: null, moved: false });
  assert.deepEqual(trust(status, manifest, 60_000), { age: 3, block: null, moved: true });
  assert.equal(trust(status, manifest, TRUST_MS - 1).block, null);
  assert.equal(trust(status, manifest, TRUST_MS).block, 'unconfirmed');
  const last = { now: '2026-01-04T11:59:59Z' };
  assert.equal(trust(last, manifest, 999).block, null);
  assert.equal(trust(last, manifest, 1000).block, 'expired');
});

test('only an operational release has no banner', () => {
  assert.equal(bannerOf('operational'), null);
  assert.match(bannerOf('synthetic'), /ДЕМО/);
  assert.match(bannerOf('shadow'), /ТЕНЕВОЙ/);
  for (const kind of ['', undefined, 'other']) assert.match(bannerOf(kind), /НЕИЗВЕСТНЫЙ/);
});

test('the oldest run is told apart from the age of the release', () => {
  const manifest = {
    anchor: '2026-01-01T12:00:00Z',
    sources: [{ id: 'gfs', init: '2026-01-01T06:00:00Z' }, { id: 'icon', init: '2026-01-01T00:00:00Z' }],
  };
  assert.match(sourcesText(manifest, 1), /^Источники: gfs, icon\. .* начат 1 янв.*, 06:00, 13 ч назад\.$/);
});

const GAP = Object.fromEntries(['t2', 'chill', 't_p10', 't_p90', 'wind_speed', 'wind_from_deg', 'gust', 'precip', 'p_wet',
  'cloud', 'rh2', 'snowline', 'freezing', 'ps', 'phase', 'snow_state', 'flags'].map((field) => [field, null]));

test('the hour at a glance has no numbers where there are none', () => {
  const { t2, chill, range, tiles } = glance(GAP);
  assert.doesNotMatch([t2, chill, range, ...tiles.flat()].join(), /\d/);
  for (const { read } of CHARTS) assert.doesNotMatch(read(GAP).replace('0 °C', ''), /\d/);
});

test('small numbers keep their meaning', () => {
  assert.deepEqual([null, 0, 0.01, 0.05, 1.26].map(waterText), ['—', '0', '<0,1', '0,1', '1,3']);
  const warm = { ...GAP, t_p10: -17.4, t_p90: -17.1 };
  assert.equal(glance(warm).range, '−17,4 … −17,1\u00a0°C');
  assert.equal(glance({ ...warm, t_p90: -14.6 }).range, '−17 … −15\u00a0°C');
  assert.deepEqual(glance({ ...GAP, precip: 0.01, phase: 3 }).tiles[2], ['Осадки', '<0,1\u00a0мм', 'снег, за час']);
  assert.deepEqual(glance({ ...GAP, precip: 0, p_wet: 7 }).tiles[2], ['Осадки', 'нет', 'шанс 7\u00a0%']);
});

test('remarks of the hour are told apart from the limits of the method', () => {
  assert.deepEqual(passingNames(1 | 2 | 4 | 8 | 32 | 64 | 128), ['мало источников', 'не хватает входных данных']);
  assert.equal(lastingTexts(1 | 2 | 8 | 64).length, 2);
  // Every remark is told in one of the two places.
  for (let bit = 0; bit < 11; bit += 1) {
    if (bit !== 6) assert.equal(passingNames(1 << bit).length + lastingTexts(1 << bit).length, 1, String(bit));
  }
});

test('lines of a chart stop at a gap', () => {
  const series = [1, null, 3, 4, null].map((t2) => ({ ...GAP, t2 }));
  assert.deepEqual(runsOf('t2', series), [[0], [2, 3]]);
  assert.deepEqual(rangeOf(CHARTS[0], series), { low: 0, high: 5 });
  assert.equal(rangeOf(CHARTS[0], [GAP]), null);
  assert.deepEqual(rangeOf(CHARTS[2], [{ ...GAP, precip: 0 }]), { low: 0, high: 1 });
});

test('a value of the map is that of its cell', () => {
  assert.equal(cellValue(layer('wind'), { u10: [30], v10: [-40] }, 0), 5);
  assert.equal(cellValue(layer('wind'), { u10: [MISSING], v10: [0] }, 0), null);
  assert.equal(cellValue(layer('height'), { height: [3369] }, 0), 3369);
  assert.equal(cellValue(layer('phase'), { phase: [3] }, 0), null);
});

test('layers of the wind tell that the shape of the ground is left out', () => {
  const told = (manifest, text) => LAYERS.filter((one) => cautionOf(one, manifest).includes(text)).map(({ id }) => id);
  const wind = ['wind', 'gust', 'p_gust'];
  assert.deepEqual(told({}, 'Форма рельефа не учтена'), wind);
  const manifest = { wind: 'relief-0123456789ab' };
  assert.deepEqual(told(manifest, 'Форма рельефа не учтена'), []);
  assert.deepEqual(told(manifest, 'затишью за хребтом не доверяйте'), wind);
  // In a weak wind the relief is left out, so this holds with it too.
  for (const one of [{}, manifest]) assert.deepEqual(told(one, 'на гребнях и перевалах может дуть сильнее'), wind);
});

test('nights are those of Ala-Archa', () => {
  // In Bishkek the sun is up from about 8:32 to 17:39 on 1 January and from 5:25 to 20:43 on 21 June.
  for (const [moment, up] of [['01-01T02:15', false], ['01-01T02:50', true], ['01-01T11:20', true], ['01-01T11:55', false],
    ['06-20T23:10', false], ['06-20T23:40', true], ['06-21T14:30', true], ['06-21T15:00', false]]) {
    assert.equal(isDay(Date.parse(`2027-${moment}:00Z`)), up, moment);
  }
});

test('age is told in minutes, then in hours', () => {
  assert.deepEqual([-5, 59 * 60_000, 3_600_000, 90 * 60_000].map(agoText),
    ['0 мин назад', '59 мин назад', '1 ч назад', '1 ч назад']);
});

test('a frame of the camera grows old without new answers', () => {
  const frame = { captured_at: '2027-01-01T00:00:00Z', ttl_s: 6 * 3600 };
  const told = (minutes, more) => frameOf({ enabled: true, now: '2027-01-01T00:05:00Z', frame, ...more }, minutes * 60_000);
  assert.deepEqual(told(0), { frame, text: told(0).text, late: false });
  assert.match(told(0).text, /^Снято 1 янв\.?, 06:00, 5 мин назад$/);
  assert.equal(told(15).late, false);
  assert.match(told(16).text, /^Камера не обновляется\. Снято 1 янв\.?, 06:00, 21 мин назад$/);
  assert.deepEqual(told(355).frame, frame);
  const none = { frame: null, text: 'Свежего кадра нет.', late: true };
  for (const nothing of [told(356), told(0, { frame: null }), told(0, { now: null })]) assert.deepEqual(nothing, none);
  assert.equal(told(0, { enabled: false }), null);
});
