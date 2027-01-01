import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';

import './place.js';
import { SIDE, TRUST_MS } from '../data.js';
import { checked, damageText, isValid, rowsOf, span, summarize, tomorrow } from '../summary.js';

const doc = '../../../../doc/ala-archa-spec-v1.3.1-weather-windows/client/fixture.json';
const fixture = readFileSync(new URL(doc, import.meta.url), 'utf8');
const PLAN = { date: '2026-01-02', hour: 6, length: 12, split: 6, reserve: 6, days: 3 };
const ONE_HOUR = { date: '2026-01-01', hour: 18, length: 1, split: null, reserve: 0, days: 1 };
const LAST_HOUR = { date: '2026-01-04', hour: 17, length: 1, split: null, reserve: 0, days: 1 };

/** The reference release, 12 hours old. */
function sample(change = () => {}) {
  const { status, manifest, point } = JSON.parse(fixture);
  const reading = { status, manifest, point, cell: 17 * SIDE + 25, elapsed: 0 };
  change(reading);
  return reading;
}

function aged(hours, now) {
  return sample(({ status, point }) => {
    Object.assign(status, { now, first_offset: hours, usable_hours: 84 - hours });
    point.series.splice(0, hours - 12);
  });
}

const cardsOf = (plan = {}, change = undefined) => summarize(sample(change), { ...PLAN, ...plan }).cards;
const utc = (ms) => new Date(ms).toISOString().slice(0, 16);
const firstHour = (values) => cardsOf(ONE_HOUR, ({ point }) => Object.assign(point.series[0], values))[0].main;

test('dates, parts and delay come from one series', () => {
  const [first, , third] = cardsOf();
  assert.deepEqual([first.main.start, first.main.end].map(utc), ['2026-01-02T00:00', '2026-01-02T12:00']);
  assert.deepEqual(first.stages.map(({ hours }) => hours), [6, 6]);
  assert.equal(first.stages[0].end, first.stages[1].start);
  assert.equal(first.stages[1].end, first.reserve.start);
  assert.equal(utc(third.main.end), '2026-01-04T12:00');
  assert.equal(third.reserve, null);
  const late = cardsOf({ hour: 7 });
  assert.deepEqual([late[2].date, late[2].main, late[2].stages, late[2].reserve], ['2026-01-04', null, [], null]);
  assert.notEqual(late[1].main, null);
});

test('visible hours have both ends', () => {
  const [now] = cardsOf(ONE_HOUR);
  assert.equal(now.current, true);
  assert.deepEqual(now.stages, []);
  assert.equal(cardsOf({ ...ONE_HOUR, hour: 17 })[0].main, null);
  assert.equal(cardsOf()[0].current, false);
  assert.notEqual(cardsOf(LAST_HOUR)[0].main, null);
  assert.equal(cardsOf({ ...LAST_HOUR, hour: 18 })[0].main, null);
  const next = summarize(aged(13, '2026-01-01T13:00:00Z'), PLAN);
  assert.equal(next.age, 13);
  assert.notEqual(next.cards[2].main, null);
});

test('a period over midnight tells both dates', () => {
  const [card] = cardsOf({ date: '2026-01-01', hour: 23, length: 11, split: 1, reserve: 3 });
  assert.equal(utc(card.stages[0].end), '2026-01-01T18:00');
  assert.match(span(card.main), /^1 янв.*, 23:00 – 2 янв.*, 10:00$/);
  assert.match(span(card.stages[0]), /^1 янв.*, 23:00 – 2 янв.*, 00:00$/);
  assert.match(span(card.stages[1]), /^2 янв.*, 00:00–10:00$/);
  assert.equal(card.reserve.hours, 3);
});

test('a wrong plan has no cards at all', () => {
  const wrong = [
    { length: 0 }, { length: 25 }, { length: 1.5 }, { hour: 24 }, { hour: 0.5 }, { hour: '6' }, { days: 0 }, { days: 4 },
    { split: 0 }, { split: 12 }, { length: 1, split: 1 }, { reserve: 4 }, { date: '' }, { date: '2026-02-29' },
    { date: '2026-13-01' }, { date: '0000-01-01', days: 1 }, { date: '9999-12-31' }, { date: '9999-12-30' },
    { date: '10000-01-01' },
  ];
  for (const change of wrong) {
    assert.deepEqual(summarize(sample(), { ...PLAN, ...change }), { state: 'invalid_plan', cards: [] }, JSON.stringify(change));
  }
  assert.ok(isValid({ ...PLAN, date: '9999-12-31', days: 1 }));
  assert.deepEqual(cardsOf({ date: '9999-12-29' }).map(({ date }) => date), ['9999-12-29', '9999-12-30', '9999-12-31']);
  assert.deepEqual(cardsOf({ date: '2028-02-28' }).map(({ date }) => date), ['2028-02-28', '2028-02-29', '2028-03-01']);
});

test('tomorrow is that of Bishkek', () => {
  assert.equal(tomorrow(Date.parse('2026-01-01T17:59:59Z')), '2026-01-02');
  assert.equal(tomorrow(Date.parse('2026-01-01T18:00:00Z')), '2026-01-03');
  assert.equal(tomorrow(Date.parse('2026-12-31T00:00:00Z')), '2027-01-01');
});

test('extremes and sums of the reference release', () => {
  const reading = sample();
  const before = JSON.stringify(reading);
  const [first, second, third] = summarize(reading, PLAN).cards;
  assert.equal(JSON.stringify(reading), before);
  assert.deepEqual(first.main.t2, { count: 12, value: -3.4 });
  assert.ok(Math.abs(first.main.wind.value - Math.hypot(3.6, 3.3)) < 1e-12);
  assert.equal(first.main.gust.value, 8.6);
  assert.deepEqual(first.main.water.map(({ mm }) => mm), [0, 0]);
  assert.deepEqual(second.main.water.map(({ mm }) => mm), [8.03, 1.18]);
  assert.equal(third.main.gust.value, 13.2);
  const lengths = (length) => cardsOf({ length, split: null, days: 1 })[0].main.water.map(({ hours }) => hours);
  assert.deepEqual([lengths(24), lengths(11), lengths(1)], [[24], [6, 3, 1, 1], [1]]);
});

test('the hour at the end of a period is not in it', () => {
  const [card] = cardsOf({}, ({ point }) => Object.assign(point.series[24], { gust: 55, t2: -77 }));
  assert.deepEqual([card.main.t2.value, card.main.gust.value], [-3.4, 8.6]);
  assert.deepEqual([card.reserve.t2.value, card.reserve.gust.value], [-77, 55]);
});

test('a gap is told and takes away only its own numbers', () => {
  const [card] = cardsOf({}, ({ point }) => {
    Object.assign(point.series[12], { t2: null, precip: null, p_gust: null, flags: 64 | 16 | 8 });
  });
  assert.deepEqual(card.main.t2, { count: 11, value: null });
  assert.equal(card.main.gust.value, 8.6);
  assert.deepEqual(card.main.water.map(({ mm, damaged, byModel }) => [mm, damaged, byModel]), [[null, false, true], [0, false, false]]);
  assert.deepEqual(card.stages[1], cardsOf()[0].stages[1]);
  assert.equal(utc(card.main.gap), '2026-01-02T00:00');
  const rows = Object.fromEntries(rowsOf(card.main));
  assert.equal(rows['Температура, минимум'], 'неполные данные, 11 из 12\u00a0ч');
  assert.equal(rows['Порывы, максимум, приближённая оценка'], '8,6\u00a0м/с');
  const [first, second] = Object.entries(rows).filter(([name]) => name.startsWith('Вода'));
  assert.match(first[0], /^Вода 2 янв.*, 06:00–12:00$/);
  assert.equal(first[1], 'неполные данные, распределено по часам моделью');
  assert.equal(second[1], '0,00\u00a0мм');
  assert.match(rows['Замечания'], /косвенная оценка/);
});

test('a wind without the relief is told in the remarks', () => {
  const [card] = cardsOf({}, ({ point }) => { point.series[12].flags |= 1024; });
  assert.ok(card, 'the mark is a known one');
  assert.match(Object.fromEntries(rowsOf(card.main))['Замечания'], /рельеф в ветре учтён не полностью/);
});

test('an impossible value is told apart from a gap', () => {
  const [card] = cardsOf({}, ({ point }) => Object.assign(point.series[12], { gust: 0, wind_speed: 4.88, precip: 1e307 }));
  const [whole] = cardsOf();
  assert.deepEqual(card.main.damaged, ['gust', 'precip']);
  assert.deepEqual(card.main.gust, { count: 11, value: null });
  assert.equal(card.main.wind.count, 12);
  assert.notEqual(card.main.wind.value, null);
  assert.deepEqual(card.main.water.map(({ mm, damaged }) => [mm, damaged]), [[null, true], [0, false]]);
  assert.deepEqual([card.main.t2, card.stages[1], card.reserve], [whole.main.t2, whole.stages[1], whole.reserve]);
  const texts = rowsOf(card.main).map(([, value]) => value);
  assert.equal(texts[2], 'неполные данные, 11 из 12\u00a0ч, есть ошибочные значения');
  assert.equal(texts[3], 'неполные данные, есть ошибочные значения');
  assert.match(damageText({ t2: 1, wind_speed: 4.88, gust: 0, precip: 1e307 }), /порывы, осадки/);
  assert.equal(damageText({ t2: null, wind_speed: null, gust: null, precip: null }), '');
});

test('limits of values are those of the stored numbers', () => {
  for (const mm of [0, 0.01, 0.29, 327.67]) assert.equal(firstHour({ precip: mm }).water[0].mm, mm);
  for (const mm of [-0.01, 0.001, 327.68, 1e307]) {
    const [block] = firstHour({ precip: mm }).water;
    assert.deepEqual([block.mm, block.damaged], [null, true], String(mm));
  }
  const full = cardsOf({ length: 24, split: null, days: 1 }, ({ point }) => point.series.forEach((hour) => { hour.precip = 327.67; }));
  assert.equal(full[0].main.water[0].mm, 7864.08);
  const damaged = (values) => checked({ t2: 0, wind_speed: 0, gust: 0, precip: 0, ...values }).damaged;
  assert.deepEqual(damaged({ wind_speed: 5, gust: 4.9 }), []);
  assert.deepEqual(damaged({ wind_speed: 4.2, gust: 4.1 }), []);
  assert.deepEqual(damaged({ wind_speed: 4.20001, gust: 4.1 }), ['gust']);
  assert.deepEqual(damaged({ wind_speed: null, gust: 4.1 }), []);
  assert.deepEqual(damaged({ wind_speed: 4.2, gust: null }), []);
  assert.deepEqual(damaged({ gust: 3276.8 }), ['gust']);
  assert.deepEqual(damaged({ wind_speed: -1 }), ['wind_speed']);
  assert.deepEqual(damaged({ t2: -3276.7 }), []);
  assert.deepEqual(damaged({ t2: -3.45 }), ['t2']);
});

test('answers that do not fit together give no cards', () => {
  const changes = [
    ({ point }) => { point.seq += 1; },
    ({ manifest }) => { manifest.seq += 1; },
    ({ status }) => { status.seq += 1; },
    ({ status }) => { status.stream = 'other'; },
    (reading) => { reading.cell += 1; },
    ({ point }) => { point.row += 1; },
    ({ point }) => { point.series.pop(); },
    ({ point }) => { point.series[1].start = point.series[0].start; },
    ({ point }) => { point.series[0].flags = null; },
    ({ point }) => { point.series[0].flags |= 2048; },
    ({ point }) => { point.series[0].gust = -32768; },
    ({ point }) => { point.series[0].t2 = NaN; },
    ({ manifest }) => { manifest.kind = 'operational'; },
    ({ status }) => { status.state = 'fresh'; },
    ({ status }) => { status.now = '2026-01-01T13:00:00Z'; },
  ];
  for (const change of changes) {
    assert.deepEqual(summarize(sample(change), PLAN), { state: 'mixed', cards: [] }, String(change));
  }
  assert.deepEqual(summarize(sample(({ point }) => { point.z_m = null; }), PLAN), { state: 'no_height', cards: [] });
});

test('cards end with the hour of the status', () => {
  const last = aged(83, '2026-01-04T11:59:59Z');
  assert.notEqual(summarize({ ...last, elapsed: 999 }, LAST_HOUR).cards[0].main, null);
  assert.deepEqual(summarize({ ...last, elapsed: 1000 }, LAST_HOUR), { state: 'expired', cards: [] });
  const reading = sample(({ status }) => { status.now = '2026-01-01T12:59:59Z'; });
  assert.equal(summarize({ ...reading, elapsed: 999 }, PLAN).cards.length, 3);
  assert.deepEqual(summarize({ ...reading, elapsed: 1000 }, PLAN), { state: 'moved', cards: [] });
  assert.deepEqual(summarize({ ...sample(), elapsed: TRUST_MS }, PLAN), { state: 'unconfirmed', cards: [] });
});
