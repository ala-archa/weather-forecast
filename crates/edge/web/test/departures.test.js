import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';

import { SIDE } from '../data.js';
import { isValid, span, summarize, tomorrow } from '../summary.js';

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
