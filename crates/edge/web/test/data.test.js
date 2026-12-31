import assert from 'node:assert/strict';
import { test } from 'node:test';

import {
  CELLS, HATCH, LAYERS, MISSING, SIDE, TRUST_MS, bannerOf, cellColor, colorOf, credits, decode, describe, flagNames,
  hourLabel, local, moveOffset, rgb, sourcesText, trust, valueAt, windText,
} from '../data.js';

const layer = (id) => LAYERS.find((found) => found.id === id);

test('planes are little-endian and row by row', () => {
  const bytes = new Uint8Array(CELLS * 2);
  bytes.set([0x79, 0xff], 0);
  bytes.set([0x34, 0x12], 2 * (17 * SIDE + 25));
  bytes.set([0x00, 0x80], 2 * (CELLS - 1));
  const plane = decode(bytes.buffer);
  assert.equal(valueAt(plane, 0, 10), -13.5);
  assert.equal(plane[17 * SIDE + 25], 0x1234);
  assert.equal(valueAt(plane, CELLS - 1, 10), null);
  assert.throws(() => decode(new ArrayBuffer(10)));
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
  assert.deepEqual(colorOf(layer('t2'), -99), rgb('#0e3d7e'));
  assert.deepEqual(colorOf(layer('t2'), 0), rgb('#efefef'));
  assert.deepEqual(colorOf(layer('t2'), 99), rgb('#8f1d1e'));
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
