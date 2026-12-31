// Summary of departures from the hours of one point. Nothing here touches the page, the network or a clock.

import { HOUR_MS, local } from './data.js';

const DAY_MS = 24 * HOUR_MS;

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

const ends = (hours) => {
  const start = Date.parse(hours[0].start);
  return { start, end: start + hours.length * HOUR_MS, hours: hours.length };
};

/** Hours [from, from + length), null when the forecast does not have all of them. */
function period(series, from, length) {
  if (from < 0 || from + length > series.length) return null;
  const hours = series.slice(from, from + length);
  return ends(hours);
}

/**
 * Cards of all dates of the plan, or the reason why there are none.
 */
export function summarize({ status, point }, plan) {
  if (!isValid(plan)) return nothing('invalid_plan');
  const series = point.series;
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
  return { state: status.state, cards };
}

/** Both dates are told when the period goes over midnight. */
export function span({ start, end }) {
  const [from, to] = [local(start), local(end)];
  return from.day === to.day
    ? `${from.day}, ${from.time}–${to.time}` : `${from.day}, ${from.time} – ${to.day}, ${to.time}`;
}
