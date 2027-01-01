import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';

import './place.js';
import { SIDE, TRUST_MS } from '../data.js';
import { checked, damageText, dayName, isValid, noteOf, planOf, rowsOf, summarize, tableOf } from '../summary.js';

const doc = '../../../../doc/ala-archa-spec-v1.3.1-weather-windows/client/fixture.json';
const fixture = readFileSync(new URL(doc, import.meta.url), 'utf8');
const MARKS = { gust: 15, cold: -20, water: 1 };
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
const textsOf = (card) => rowsOf(card.main, sample().point.series, MARKS).map(([, text]) => text);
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
  assert.notEqual(now.main, null);
  assert.deepEqual(now.stages, []);
  assert.equal(cardsOf({ ...ONE_HOUR, hour: 17 })[0].main, null);
  assert.notEqual(cardsOf(LAST_HOUR)[0].main, null);
  assert.equal(cardsOf({ ...LAST_HOUR, hour: 18 })[0].main, null);
  const next = summarize(aged(13, '2026-01-01T13:00:00Z'), PLAN);
  assert.equal(next.age, 13);
  assert.notEqual(next.cards[2].main, null);
});

test('a period goes over midnight', () => {
  const [card] = cardsOf({ date: '2026-01-01', hour: 23, length: 11, split: 1, reserve: 3 });
  assert.equal(utc(card.stages[0].end), '2026-01-01T18:00');
  assert.equal(utc(card.main.end), '2026-01-02T04:00');
  assert.equal(card.reserve.hours, 3);
  assert.deepEqual(tableOf(card, { ...PLAN, hour: 23, length: 11, reserve: 3 })[0], ['', '23–00 ч', '00–10 ч', '10–13 ч, если задержитесь']);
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

test('the plan begins with the nearest start by the clock of the area', () => {
  const at = (hour, back, now) => {
    const { date, today, length, split, reserve, days } = planOf(hour, back, Date.parse(now));
    assert.deepEqual([reserve, days], [6, 3]);
    return [today, date, length, split];
  };
  // 05:59 and 06:00 in the area.
  assert.deepEqual(at(6, 18, '2026-01-01T23:59:59Z'), ['2026-01-02', '2026-01-02', 12, 6]);
  assert.deepEqual(at(6, 18, '2026-01-02T00:00:00Z'), ['2026-01-02', '2026-01-03', 12, 6]);
  assert.deepEqual(at(6, 18, '2026-01-01T17:59:59Z'), ['2026-01-01', '2026-01-02', 12, 6]);
  assert.deepEqual(at(0, 23, '2026-12-31T12:00:00Z'), ['2026-12-31', '2027-01-01', 23, 12]);
  // The return at the same hour or before it is on the next day.
  assert.deepEqual(at(20, 8, '2026-01-01T12:00:00Z'), ['2026-01-01', '2026-01-01', 12, 6]);
  assert.deepEqual(at(6, 6, '2026-01-01T12:00:00Z').slice(2), [24, 12]);
  assert.deepEqual(at(6, 7, '2026-01-01T12:00:00Z').slice(2), [1, null]);
  assert.deepEqual(at(6, 9, '2026-01-01T12:00:00Z').slice(2), [3, null]);
  assert.deepEqual(at(23, 3, '2026-01-01T12:00:00Z').slice(2), [4, 2]);
  for (let hour = 0; hour < 24; hour += 1) {
    for (let back = 0; back < 24; back += 1) assert.ok(isValid(planOf(hour, back, 0)), `${hour} ${back}`);
  }
});

test('days have the names that people use', () => {
  const name = (date) => dayName(date, '2026-01-01').replace(/\.$/, '');
  assert.deepEqual(['2026-01-01', '2026-01-02', '2026-01-03', '2026-01-04'].map(name),
    ['Сегодня, 1 янв', 'Завтра, 2 янв', 'Суббота, 3 янв', 'Воскресенье, 4 янв']);
  assert.match(dayName('2027-01-01', '2026-12-31'), /^Завтра, 1 янв/);
});

test('extremes and sums of the reference release', () => {
  const reading = sample();
  const before = JSON.stringify(reading);
  const [first, second, third] = summarize(reading, PLAN).cards;
  assert.equal(JSON.stringify(reading), before);
  assert.equal(first.main.coldest, -3.4);
  assert.equal(first.main.warmest, Math.max(...reading.point.series.slice(12, 24).map(({ t2 }) => t2)));
  assert.ok(Math.abs(first.main.wind - Math.hypot(3.6, 3.3)) < 1e-12);
  assert.equal(first.main.gust, 8.6);
  assert.deepEqual(first.main.water.map(({ mm }) => mm), [0, 0]);
  assert.deepEqual(second.main.water.map(({ mm }) => mm), [8.03, 1.18]);
  assert.equal(third.main.gust, 13.2);
  const lengths = (length) => cardsOf({ length, split: null, days: 1 })[0].main.water.map(({ hours }) => hours);
  assert.deepEqual([lengths(24), lengths(11), lengths(1)], [[24], [6, 3, 1, 1], [1]]);
});

test('the hour at the end of a period is not in it', () => {
  const [card] = cardsOf({}, ({ point }) => Object.assign(point.series[24], { gust: 55, t2: -77 }));
  assert.deepEqual([card.main.coldest, card.main.gust], [-3.4, 8.6]);
  assert.deepEqual([card.reserve.coldest, card.reserve.gust], [-77, 55]);
});

test('a gap is told and takes away only its own numbers', () => {
  const [card] = cardsOf({}, ({ point }) => Object.assign(point.series[12], { t2: null, precip: null, p_gust: null }));
  assert.deepEqual([card.main.coldest, card.main.warmest, card.main.gust], [null, null, 8.6]);
  assert.deepEqual(card.main.water.map(({ mm }) => mm), [null, 0]);
  assert.deepEqual(card.stages[1], cardsOf()[0].stages[1]);
  assert.equal(utc(card.main.gap), '2026-01-02T00:00');
  assert.deepEqual(textsOf(card), ['данных не хватает', 'слабый, порывы до 9\u00a0м/с', 'данных не хватает']);
  const table = tableOf(card, PLAN);
  assert.deepEqual(table.map((row) => row[1]), ['06–12 ч', '—', '5\u00a0м/с', '9\u00a0м/с', '—']);
  assert.ok(table.every((row) => row[2] !== '—'));
});

test('an impossible value is told apart from a gap', () => {
  const [card] = cardsOf({}, ({ point }) => Object.assign(point.series[12], { gust: 0, wind_speed: 4.88, precip: 1e307 }));
  const [whole] = cardsOf();
  assert.deepEqual(card.main.damaged, ['gust', 'precip']);
  assert.equal(card.main.gust, null);
  assert.notEqual(card.main.wind, null);
  assert.deepEqual(card.main.water.map(({ mm }) => mm), [null, 0]);
  assert.deepEqual([card.main.coldest, card.stages[1], card.reserve], [whole.main.coldest, whole.stages[1], whole.reserve]);
  assert.deepEqual(textsOf(card).slice(1), ['часть данных с ошибкой', 'часть данных с ошибкой']);
  assert.match(damageText({ t2: 1, wind_speed: 4.88, gust: 0, precip: 1e307 }), /порывы, осадки/);
  assert.equal(damageText({ t2: null, wind_speed: null, gust: null, precip: null }), '');
});

/** The first day with the same values in every hour, if they are not given one by one. */
function evenDay(values, marks = MARKS) {
  const reading = sample(({ point }) => point.series.forEach((hour, i) => {
    Object.assign(hour, { t2: 0, wind_speed: 0, gust: 0, precip: 0, phase: 0 }, typeof values === 'function' ? values(i - 12) : values);
  }));
  const [card] = summarize(reading, PLAN).cards;
  return { rows: rowsOf(card.main, reading.point.series, marks), table: tableOf(card, PLAN) };
}
const row = (name, values, marks) => evenDay(values, marks).rows.find(([found]) => found === name).slice(1);

test('temperature is told as a range', () => {
  assert.deepEqual(row('Температура', (i) => ({ t2: i === 3 ? -20 : -12 })), ['от −20 до −12\u00a0°C', true]);
  assert.deepEqual(row('Температура', { t2: -11.6 }), ['около −12\u00a0°C', false]);
  assert.deepEqual(row('Температура', (i) => ({ t2: i % 2 ? -0.4 : 3 })), ['от 0 до 3\u00a0°C', false]);
  assert.deepEqual(row('Температура', { t2: -0.4 }), ['около 0\u00a0°C', false]);
  assert.equal(evenDay((i) => ({ t2: i === 3 ? -20 : -12 })).table[1][1], '−20…−12');
  assert.equal(evenDay({ t2: -0.4 }).table[1][1], '0');
});

test('a number has the mark that its look asks for', () => {
  const cold = (t2, limit = -20) => row('Температура', { t2 }, { ...MARKS, cold: limit })[1];
  assert.deepEqual([cold(-19.4), cold(-19.6), cold(-20), cold(-25)], [false, true, true, true]);
  const gust = (value, limit = 15) => row('Ветер', { gust: value }, { ...MARKS, gust: limit })[1];
  assert.deepEqual([gust(14.4), gust(14.6), gust(15)], [false, true, true]);
  const water = (precip, limit = 1) => row('Осадки', (i) => ({ precip: i === 0 ? precip : 0, phase: 3 }), { ...MARKS, water: limit })[1];
  assert.deepEqual([water(0), water(0.94), water(0.96), water(1)], [false, false, true, true]);
  // A limit between the shown numbers: the value itself is over it, its look is not.
  assert.deepEqual([cold(-7.2, -7.25), cold(-7.3, -7.25), gust(12.4, 12.5), gust(12.5, 12.5)], [false, true, false, true]);
  for (const name of ['Температура', 'Ветер', 'Осадки']) {
    assert.equal(row(name, { t2: null, gust: null, precip: null }, { gust: 5, cold: 0, water: 0.1 })[1], false, name);
  }
});

test('water is told in plain words', () => {
  const water = (phases, mm = 1.2) => row('Осадки', (i) => (i in phases ? { precip: mm, phase: phases[i] } : {}))[0];
  assert.equal(water([]), 'не ожидаются');
  assert.equal(water([3], 0.09), 'почти нет');
  assert.equal(water([3], 0.1), 'снег, 0,1\u00a0мм воды');
  assert.equal(water([3, 3]), 'снег, 2,4\u00a0мм воды');
  assert.equal(water([1]), 'дождь, 1,2\u00a0мм воды');
  for (const mixed of [[2], [1, 3], [2, 3]]) assert.match(water(mixed), /^снег и дождь,/);
  // A kind that is not known is not guessed, and it does not change a known one.
  for (const unknown of [[null], [0], [9]]) assert.match(water(unknown), /^осадки,/);
  assert.match(water([null, 3]), /^снег,/);
  const cells = (precip) => evenDay((i) => ({ precip: i === 0 ? precip : 0 })).table[4].slice(1);
  assert.deepEqual(cells(0.05), ['<0,1\u00a0мм', 'нет', 'нет']);
  assert.equal(cells(1.26)[0], '1,3\u00a0мм');
});

test('wind has a name by its mean and a number by its gusts', () => {
  const wind = (speed) => row('Ветер', { wind_speed: speed, gust: 20 })[0];
  assert.deepEqual([1.5, 1.6, 5.5, 10.8, 17.2].map(wind),
    ['почти нет', 'слабый', 'умеренный', 'сильный', 'штормовой'].map((name) => `${name}, порывы до 20\u00a0м/с`));
  assert.equal(row('Ветер', { wind_speed: null, gust: 20 })[0], 'порывы до 20\u00a0м/с');
});

test('the delay without a forecast leaves its column empty', () => {
  const [, , third] = cardsOf();
  assert.deepEqual(tableOf(third, PLAN).map((cells) => cells.at(-1)), ['18–00 ч, если задержитесь', '—', '—', '—', '—']);
  const short = cardsOf({ length: 3, split: null })[0];
  assert.deepEqual(tableOf(short, { ...PLAN, length: 3 })[0], ['', '06–09 ч', '09–15 ч, если задержитесь']);
});

test('the note names the limits of the settings', () => {
  assert.match(noteOf(MARKS), /температура от −20\u00a0°C и ниже, порывы от 15\u00a0м\/с или осадки от 1\u00a0мм\./);
  assert.match(noteOf({ cold: -7.25, gust: 12.5, water: 0.1 }), /от −7,25\u00a0°C.*от 12,5\u00a0м\/с.*от 0,1\u00a0мм/);
});

test('limits of values are those of the stored numbers', () => {
  for (const mm of [0, 0.01, 0.29, 327.67]) assert.equal(firstHour({ precip: mm }).water[0].mm, mm);
  for (const mm of [-0.01, 0.001, 327.68, 1e307]) {
    const [block] = firstHour({ precip: mm }).water;
    assert.equal(block.mm, null, String(mm));
    assert.deepEqual(firstHour({ precip: mm }).damaged, ['precip']);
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
