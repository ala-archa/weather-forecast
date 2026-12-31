// Summary of departures from the hours of one point. Nothing here touches the page, the network or a clock.

import { HOUR_MS, MISSING, SIDE, flagNames, local, number, trust } from './data.js';

const DAY_MS = 24 * HOUR_MS;
const [SPLIT_BY_MODEL, PROXY, SYNTHETIC, ALL_FLAGS] = [8, 16, 64, 1023];
const BLOCKS = [24, 6, 3, 1];
const STORED_MAX = 32767;
const FIELDS = ['t2', 'wind_speed', 'gust', 'precip'];

const within = (value, low, high) => Number.isInteger(value) && value >= low && value <= high;
const nothing = (state) => ({ state, cards: [] });

const parts = new Intl.DateTimeFormat('en-CA', {
  timeZone: 'Asia/Bishkek', year: 'numeric', month: '2-digit', day: '2-digit', hour: '2-digit', hourCycle: 'h23',
});

/** Date and hour in Bishkek. */
function civil(ms) {
  const found = Object.fromEntries(parts.formatToParts(ms).map(({ type, value }) => [type, value]));
  return { date: `${found.year.padStart(4, '0')}-${found.month}-${found.day}`, hour: Number(found.hour) };
}

/** Arithmetic of the calendar alone, without any time zone. */
const addDays = (date, days) => new Date(Date.parse(`${date}T00:00:00Z`) + days * DAY_MS).toISOString().slice(0, 10);

export const tomorrow = (ms) => addDays(civil(ms).date, 1);

/** All dates of the plan have to exist, from 0001 to 9999. */
export function isValid({ date, hour, length, split, reserve, days }) {
  if (!within(hour, 0, 23) || !within(length, 1, 24) || !within(days, 1, 3) || ![0, 3, 6].includes(reserve)) return false;
  if (split !== null && !within(split, 1, length - 1)) return false;
  if (typeof date !== 'string' || !/^\d{4}-\d{2}-\d{2}$/.test(date) || date < '0001') return false;
  const first = Date.parse(`${date}T00:00:00Z`);
  if (Number.isNaN(first) || addDays(date, 0) !== date) return false;
  return new Date(first + (days - 1) * DAY_MS).getUTCFullYear() <= 9999;
}

/** Whether the number could come from a stored one. 100 × 0.29 is not exactly 29, so it goes there and back. */
const storable = (value, multiplier, low) =>
  value >= low / multiplier && value <= STORED_MAX / multiplier && Math.round(value * multiplier) / multiplier === value;

/** The same hour without impossible values. Their names tell damage apart from an ordinary gap. */
export function checked(hour) {
  const { t2, wind_speed: wind, gust, precip } = hour;
  const margin = 0.1 + 4 * Number.EPSILON * Math.max(1, wind ?? 0);
  const bad = {
    t2: t2 !== null && !storable(t2, 10, -STORED_MAX),
    wind_speed: wind !== null && !(wind >= 0 && wind <= Math.hypot(STORED_MAX / 10, STORED_MAX / 10)),
    gust: gust !== null && (!storable(gust, 10, 0) || (wind !== null && gust + margin < wind)),
    precip: precip !== null && !storable(precip, 100, 0),
  };
  const damaged = FIELDS.filter((field) => bad[field]);
  return { ...hour, ...Object.fromEntries(damaged.map((field) => [field, null])), damaged };
}

/** Sums of whole blocks. One gap takes away the sum of its own block only. */
function water(hours) {
  const blocks = [];
  for (let from = 0; from < hours.length;) {
    const length = BLOCKS.find((size) => from + size <= hours.length);
    const block = hours.slice(from, from + length);
    const known = block.every(({ precip }) => precip !== null);
    blocks.push({
      ...ends(block),
      mm: known ? block.reduce((sum, { precip }) => sum + Math.round(100 * precip), 0) / 100 : null,
      damaged: block.some(({ damaged }) => damaged.includes('precip')),
      byModel: block.some(({ flags }) => flags & SPLIT_BY_MODEL),
    });
    from += length;
  }
  return blocks;
}

const ends = (hours) => {
  const start = Date.parse(hours[0].start);
  return { start, end: start + hours.length * HOUR_MS, hours: hours.length };
};

/** Hours [from, from + length), null when the forecast does not have all of them. */
function period(series, from, length) {
  if (from < 0 || from + length > series.length) return null;
  const hours = series.slice(from, from + length);
  const extreme = (field, best) => {
    const known = hours.map((hour) => hour[field]).filter((value) => value !== null);
    return { count: known.length, value: known.length === length ? best(...known) : null };
  };
  const gap = hours.find((hour) => FIELDS.some((field) => hour[field] === null));
  return {
    ...ends(hours),
    flags: hours.reduce((all, { flags }) => all | flags, 0),
    damaged: FIELDS.filter((field) => hours.some(({ damaged }) => damaged.includes(field))),
    gap: gap ? Date.parse(gap.start) : null,
    t2: extreme('t2', Math.min),
    wind: extreme('wind_speed', Math.max),
    gust: extreme('gust', Math.max),
    water: water(hours),
  };
}

/** Whether everything comes from one release and one status and has the hours that it should. */
function agrees({ status, manifest, point, cell }) {
  const age = Math.floor((Date.parse(status.now) - Date.parse(manifest.anchor)) / HOUR_MS);
  const state = age < 3 ? 'fresh' : age < 6 ? 'aging' : 'stale';
  return manifest.schema === 1 && status.stream === manifest.stream
    && status.seq === manifest.seq && point.seq === manifest.seq && point.row * SIDE + point.col === cell
    && within(age, 0, manifest.hours - 1) && status.first_offset === age && status.state === state
    && status.usable_hours === Math.min(72, manifest.hours - age) && point.series.length === status.usable_hours
    && point.series.every((hour, i) => Date.parse(hour.start) === Date.parse(manifest.anchor) + (age + i) * HOUR_MS
      && within(hour.flags, 0, ALL_FLAGS) && Boolean(hour.flags & SYNTHETIC) === (manifest.kind === 'synthetic')
      && FIELDS.every((field) => hour[field] === null || (Number.isFinite(hour[field]) && hour[field] !== MISSING)));
}

/**
 * Cards of all dates of the plan, or the reason why there are none.
 * `elapsed` is the time since the status was asked for: its hour is over for the cards at once.
 */
export function summarize(reading, plan) {
  if (!isValid(plan)) return nothing('invalid_plan');
  const { status, manifest, point, elapsed } = reading;
  const { age, block, moved } = trust(status, manifest, elapsed);
  if (block) return nothing(block);
  if (moved) return nothing('moved');
  if (!agrees(reading)) return nothing('mixed');
  if (point.z_m === null) return nothing('no_height');
  const series = point.series.map(checked);
  const starts = series.map(({ start }) => civil(Date.parse(start)));
  const cards = Array.from({ length: plan.days }, (_, day) => {
    const date = addDays(plan.date, day);
    const from = starts.findIndex((start) => start.date === date && start.hour === plan.hour);
    const main = period(series, from, plan.length);
    const after = from + plan.length;
    return {
      date,
      main,
      current: main !== null && from === 0,
      stages: main && plan.split
        ? [period(series, from, plan.split), period(series, from + plan.split, plan.length - plan.split)] : [],
      reserve: main && plan.reserve ? period(series, after, plan.reserve) : null,
    };
  });
  return { state: status.state, age, cards };
}

/** Both dates are told when the period goes over midnight. */
export function span({ start, end }) {
  const [from, to] = [local(start), local(end)];
  return from.day === to.day
    ? `${from.day}, ${from.time}–${to.time}` : `${from.day}, ${from.time} – ${to.day}, ${to.time}`;
}

const DAMAGED = 'есть ошибочные значения';

/** Rows of a card for one period. */
export function rowsOf({ hours, flags, damaged, t2, wind, gust, water: blocks }) {
  const best = ({ count, value }, unit, field) => {
    if (value !== null) return number(value, unit, 1);
    return `неполные данные, ${count} из ${hours}\u00a0ч${damaged.includes(field) ? `, ${DAMAGED}` : ''}`;
  };
  return [
    ['Температура, минимум', best(t2, '°C', 't2')],
    ['Ветер, максимум', best(wind, 'м/с', 'wind_speed')],
    [flags & PROXY ? 'Порывы, максимум, приближённая оценка' : 'Порывы, максимум', best(gust, 'м/с', 'gust')],
    ...blocks.map((block) => {
      const sum = block.mm === null
        ? `неполные данные${block.damaged ? `, ${DAMAGED}` : ''}` : number(block.mm, 'мм', 2);
      return [`Вода ${span(block)}`, `${sum}${block.byModel ? ', распределено по часам моделью' : ''}`];
    }),
    ['Замечания', flagNames(flags).join(', ') || 'нет'],
  ];
}

const NAMES = { t2: 'температура', wind_speed: 'ветер', gust: 'порывы', precip: 'осадки' };

/** Explains an hour whose values were not taken into the cards. */
export function damageText(hour) {
  const names = checked(hour).damaged.map((field) => NAMES[field]);
  return names.length > 0 ? `Ошибочные значения: ${names.join(', ')}. В сводку выхода они не вошли.` : '';
}
