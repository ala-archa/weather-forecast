// Summary of departures from the hours of one point. Nothing here touches the page, the network or a clock.

import { HOUR_MS, MISSING, SIDE, inZone, local, number, phaseName, trust } from './data.js';

const DAY_MS = 24 * HOUR_MS;
const [SYNTHETIC, ALL_FLAGS] = [64, 2047];
const BLOCKS = [24, 6, 3, 1];
const STORED_MAX = 32767;
const FIELDS = ['t2', 'wind_speed', 'gust', 'precip'];

const within = (value, low, high) => Number.isInteger(value) && value >= low && value <= high;
const nothing = (state) => ({ state, cards: [] });

const partsOf = inZone('en-CA', { year: 'numeric', month: '2-digit', day: '2-digit', hour: '2-digit' });

/** Local date and hour. */
function civil(ms) {
  const found = partsOf(ms);
  return { date: `${found.year.padStart(4, '0')}-${found.month}-${found.day}`, hour: Number(found.hour) };
}

/** Arithmetic of the calendar alone, without any time zone. */
const addDays = (date, days) => new Date(Date.parse(`${date}T00:00:00Z`) + days * DAY_MS).toISOString().slice(0, 10);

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
    return known.length === length ? best(...known) : null;
  };
  const gap = hours.find((hour) => FIELDS.some((field) => hour[field] === null));
  return {
    ...ends(hours),
    damaged: FIELDS.filter((field) => hours.some(({ damaged }) => damaged.includes(field))),
    gap: gap ? Date.parse(gap.start) : null,
    coldest: extreme('t2', Math.min),
    warmest: extreme('t2', Math.max),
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
      stages: main && plan.split
        ? [period(series, from, plan.split), period(series, from + plan.split, plan.length - plan.split)] : [],
      reserve: main && plan.reserve ? period(series, after, plan.reserve) : null,
    };
  });
  return { state: status.state, age, cards };
}

/** What is looked at after the return, in hours. */
const DELAY = 6;
/** Longer outings are shown in two parts. */
const WHOLE_H = 3;

/** Hours of the outing are those of the clock. The first day is today while its start is ahead. */
export function planOf(hour, back, ms) {
  const length = (back - hour + 23) % 24 + 1;
  const { date: today, hour: now } = civil(ms);
  const date = now < hour ? today : addDays(today, 1);
  return { date, today, hour, length, split: length > WHOLE_H ? Math.ceil(length / 2) : null, reserve: DELAY, days: 3 };
}

export const clock = (hour) => `${String(hour % 24).padStart(2, '0')}:00`;

/** Names of the mean wind by its upper limit in m/s, after the scale of Beaufort. */
const WINDS = [[1.6, 'почти нет'], [5.5, 'слабый'], [10.8, 'умеренный'], [17.2, 'сильный'], [Infinity, 'штормовой']];
const TRACE_MM = 0.1;

const whole = (value, unit) => number(Math.round(value), unit);
const gapText = ({ damaged }, field) => (damaged.includes(field) ? 'часть данных с ошибкой' : 'данных не хватает');

/** Water of all blocks in mm, null when a part of it is not known. */
const waterOf = ({ water: blocks }) => (blocks.some(({ mm }) => mm === null)
  ? null : blocks.reduce((sum, { mm }) => sum + Math.round(100 * mm), 0) / 100);

/** Snow, rain or both, by the hours that have water. */
function kindOf(series, { start, end }) {
  const wet = series.filter((hour) => hour.precip > 0 && Date.parse(hour.start) >= start && Date.parse(hour.start) < end);
  const kinds = new Set(wet.map(phaseName).filter((name) => ['снег', 'дождь', 'смесь'].includes(name)));
  if (kinds.size === 0) return 'осадки';
  return kinds.size > 1 || kinds.has('смесь') ? 'снег и дождь' : [...kinds][0];
}

/** From the coldest to the warmest hour. A single limit would read like a promise. */
function warmthText({ coldest, warmest }) {
  const [from, to] = [coldest, warmest].map((value) => whole(value, '').trim());
  return from === to ? `около ${whole(coldest, '°C')}` : `от ${from} до ${whole(warmest, '°C')}`;
}

/** The mark goes by the number itself and by what is shown: −19.6 is written as −20 and has to look like it. */
const isOver = (value, shown, limit) => value !== null && (value >= limit || shown >= limit);

/** The worst of an outing in three rows: name, text and whether it is marked. */
export function rowsOf(period, series, marks) {
  const { coldest, wind, gust } = period;
  const water = waterOf(period);
  const windName = wind === null ? '' : `${WINDS.find(([limit]) => wind < limit)[1]}, `;
  const waterText = () => {
    if (water === 0) return 'не ожидаются';
    return water < TRACE_MM ? 'почти нет' : `${kindOf(series, period)}, ${number(water, 'мм', 1)} воды`;
  };
  return [
    ['Температура', coldest === null ? gapText(period, 't2') : warmthText(period), isOver(coldest && -coldest, -Math.round(coldest), -marks.cold)],
    ['Ветер', gust === null ? gapText(period, 'gust') : `${windName}порывы до ${whole(gust, 'м/с')}`, isOver(gust, Math.round(gust), marks.gust)],
    ['Осадки', water === null ? gapText(period, 'precip') : waterText(), isOver(water, Math.round(10 * water) / 10, marks.water)],
  ];
}

const hoursText = ({ start, end }) => `${local(start).time.slice(0, 2)}–${local(end).time.slice(0, 2)} ч`;

/** Rows of cells, the first ones are the names of the columns and of the rows. */
export function tableOf({ main, stages, reserve }, plan) {
  const back = plan.hour + plan.length;
  const late = `${clock(back).slice(0, 2)}–${clock(back + plan.reserve).slice(0, 2)} ч, если задержитесь`;
  const parts = stages.length > 0 ? stages : [main];
  const row = (name, text) => [name, ...[...parts, reserve].map((period) => (period ? text(period) : '—'))];
  const known = (value, text) => (value === null ? '—' : text(value));
  const speed = (value) => known(value, () => whole(value, 'м/с'));
  return [
    ['', ...parts.map(hoursText), late],
    row('Темп. °C', ({ coldest, warmest }) => known(coldest, () => {
      const [from, to] = [coldest, warmest].map((value) => whole(value, '').trim());
      return from === to ? from : `${from}…${to}`;
    })),
    row('Ветер', ({ wind }) => speed(wind)),
    row('Порывы', ({ gust }) => speed(gust)),
    row('Осадки', (period) => known(waterOf(period), (mm) => {
      if (mm === 0) return 'нет';
      return mm < TRACE_MM ? '<0,1\u00a0мм' : number(mm, 'мм', 1);
    })),
  ];
}

const weekday = new Intl.DateTimeFormat('ru', { weekday: 'long', timeZone: 'UTC' });

/** A date as people call it. */
export function dayName(date, today) {
  const noon = Date.parse(`${date}T12:00:00Z`);
  const day = new Intl.DateTimeFormat('ru', { day: 'numeric', month: 'short', timeZone: 'UTC' }).format(noon);
  const name = { [today]: 'сегодня', [addDays(today, 1)]: 'завтра' }[date] ?? weekday.format(noon);
  return `${name[0].toUpperCase()}${name.slice(1)}, ${day}`;
}

/** What the mark means. */
export const noteOf = ({ cold, gust, water }) => {
  const exact = (value) => String(value).replace('-', '−').replace('.', ',');
  return `Ветер и порывы — самые сильные за время выхода. ▲ — температура от ${exact(cold)}\u00a0°C и ниже, `
    + `порывы от ${exact(gust)}\u00a0м/с или осадки от ${exact(water)}\u00a0мм. Грозы не учитываются. `
    + 'Насколько прогноз точен, написано на вкладке «По часам».';
};

const NAMES = { t2: 'температура', wind_speed: 'ветер', gust: 'порывы', precip: 'осадки' };

/** Explains an hour whose values were not taken into the cards. */
export function damageText(hour) {
  const names = checked(hour).damaged.map((field) => NAMES[field]);
  return names.length > 0 ? `Ошибочные значения: ${names.join(', ')}. В сводку выхода они не вошли.` : '';
}
