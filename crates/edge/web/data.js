// Pure functions of the map: layers, numbers and time. Nothing here touches the page.

export const SIDE = 167;
export const CELLS = SIDE * SIDE;
export const MISSING = -32768;
export const STATION = 17 * SIDE + 25;
export const HOUR_MS = 3600_000;

/** Stored number = value × multiplier, the same as in contracts/fields.yaml. */
export const MULTIPLIERS = {
  t2: 10,
  u10: 10,
  v10: 10,
  gust: 10,
  rh2: 1,
  ps: 10,
  precip: 100,
  phase: 1,
  snowline: 1,
  freezing: 1,
  cloud: 1,
  p_wet: 1,
  p_gust: 1,
  chill: 10,
  t_p10: 10,
  t_p90: 10,
  snow_state: 1,
  flags: 1,
};

const BLUE = ['#cce3fd', '#84b9f3', '#338ced', '#1b64be', '#0e3d7e'];
const AROUND_ZERO = ['#0e3d7e', '#257de0', '#9dc8f7', '#efefef', '#f6b0b0', '#ec4647', '#8f1d1e'];
export const HATCH = null;

const scale = (id, name, unit, min, max, fields = [id], more = {}) =>
  ({ id, name, unit, min, max, fields, colors: BLUE, ...more });
const cold = { colors: AROUND_ZERO };
const interval = { interval: true };

/** Everything that can be chosen. Scales are constant, so hours can be compared. */
export const LAYERS = [
  scale('t2', 'Температура', '°C', -30, 30, ['t2'], cold),
  scale('t_p10', 'Температура, холодный вариант (10 %)', '°C', -30, 30, ['t_p10'], cold),
  scale('t_p90', 'Температура, тёплый вариант (90 %)', '°C', -30, 30, ['t_p90'], cold),
  scale('chill', 'Ветроохлаждение', '°C', -30, 30, ['chill'], cold),
  scale('wind', 'Ветер', 'м/с', 0, 25, ['u10', 'v10']),
  scale('gust', 'Порывы', 'м/с', 0, 35, ['gust'], interval),
  scale('p_gust', 'Вероятность порыва от 15 м/с', '%', 0, 100, ['p_gust'], interval),
  scale('precip', 'Осадки, вода за час', 'мм', 0, 5, ['precip'], interval),
  scale('p_wet', 'Вероятность осадков', '%', 0, 100, ['p_wet'], interval),
  scale('phase', 'Фаза осадков', '', 0, 0, ['phase'], {
    interval: true,
    codes: { 0: ['сухо', '#e7e7e7'], 1: ['дождь', '#257de0'], 2: ['смесь', '#f47230'], 3: ['снег', '#00b894'] },
  }),
  scale('snowline', 'Граница снега в воздухе', 'м', 2400, 4900, ['snowline', 'snow_state'], {
    interval: true,
    states: {
      2: ['ниже профиля', '#f2a600'],
      3: ['выше профиля', '#ec4647'],
      4: ['сложный профиль', '#00b894'],
      5: ['без осадков', '#e7e7e7'],
    },
  }),
  scale('freezing', 'Уровень 0 °C', 'м', 1500, 5500),
  scale('rh2', 'Влажность', '%', 0, 100),
  scale('cloud', 'Облачность', '%', 0, 100),
  scale('ps', 'Давление у поверхности', 'гПа', 540, 700),
  scale('flags', 'Качество: число замечаний', '', 0, 5),
  scale('height', 'Высота', 'м', 3100, 4900, []),
  scale('glacier', 'Доля ледника', '%', 0, 100, []),
];

const FLAGS = [
  'мало источников', 'экстраполяция', 'перепад температуры с высотой из другой модели',
  'разделено по часам',
  'косвенная оценка', 'вероятности не калиброваны', 'демонстрационные данные',
  'не хватает входных данных', 'фаза неточна', 'запасной рельеф',
];
const SYNTHETIC = 64;

export const flagNames = (flags) => FLAGS.filter((_, bit) => flags & (1 << bit));

/** Planes of little-endian numbers, whatever the order of the device is. */
export function decode(buffer, planes = 1) {
  if (buffer.byteLength !== planes * CELLS * 2) throw new Error('wrong size of a plane');
  const view = new DataView(buffer);
  return Int16Array.from({ length: planes * CELLS }, (_, at) => view.getInt16(2 * at, true));
}

/** Value of a cell in its unit, null when there is none. */
export function valueAt(plane, cell, multiplier) {
  const stored = plane[cell];
  return stored === MISSING ? null : stored / multiplier;
}

/** Color of a value on the scale of its layer. */
export function colorOf(layer, value) {
  if (value === null) return HATCH;
  const place = Math.min(1, Math.max(0, (value - layer.min) / (layer.max - layer.min)));
  const steps = layer.colors.length - 1;
  const step = Math.min(steps - 1, Math.floor(place * steps));
  const part = place * steps - step;
  const [from, to] = [rgb(layer.colors[step]), rgb(layer.colors[step + 1])];
  return from.map((channel, i) => Math.round(channel + (to[i] - channel) * part));
}

export const rgb = (hex) => [1, 3, 5].map((at) => parseInt(hex.slice(at, at + 2), 16));

/** Color of a cell of a chosen layer from its planes. */
export function cellColor(layer, planes, cell) {
  const get = (field) => valueAt(planes[field], cell, MULTIPLIERS[field] ?? 1);
  if (layer.codes) {
    const code = layer.codes[get(layer.id)];
    return code ? rgb(code[1]) : HATCH;
  }
  if (layer.states) {
    const state = layer.states[get('snow_state')];
    return state ? rgb(state[1]) : colorOf(layer, get('snowline'));
  }
  if (layer.id === 'wind') {
    const [u, v] = [get('u10'), get('v10')];
    return colorOf(layer, u === null || v === null ? null : Math.hypot(u, v));
  }
  if (layer.id === 'flags') {
    const flags = get('flags');
    return colorOf(layer, flags === null ? null : flagNames(flags & ~SYNTHETIC).length);
  }
  return colorOf(layer, get(layer.id));
}

const ZONE = 'Asia/Bishkek';

/** Some browsers come without the rules of the zones. */
export const HAS_ZONE = (() => {
  try {
    return Boolean(new Intl.DateTimeFormat('ru', { timeZone: ZONE }));
  } catch {
    return false;
  }
})();

/** Parts of a moment in Bishkek. Without the zone these are 6 h ahead of UTC, as there since 2005. */
export function inBishkek(language, options) {
  const format = new Intl.DateTimeFormat(language, { ...options, timeZone: HAS_ZONE ? ZONE : 'UTC', hourCycle: 'h23' });
  const shift = HAS_ZONE ? 0 : 6 * HOUR_MS;
  return (ms) => Object.fromEntries(format.formatToParts(ms + shift).map(({ type, value }) => [type, value]));
}

const partsOf = inBishkek('ru', { day: 'numeric', month: 'short', hour: '2-digit', minute: '2-digit' });

/** Day and time in Bishkek. */
export function local(ms) {
  const found = partsOf(ms);
  return { day: `${found.day} ${found.month}`, time: `${found.hour}:${found.minute}` };
}

export const hourStart = (anchor, offset) => Date.parse(anchor) + offset * HOUR_MS;

/** A moment for values at the start of an hour, both ends for those of the whole hour. */
export function hourLabel(anchor, offset, whole = false) {
  const from = local(hourStart(anchor, offset));
  const to = local(hourStart(anchor, offset + 1));
  return whole ? `${from.day}, ${from.time}–${to.time}` : `${from.day}, ${from.time}`;
}

/** The same moment counted from another start, inside of the hours that may be shown. */
export function moveOffset(offset, oldAnchor, newAnchor, first, count) {
  const moved = offset + (Date.parse(oldAnchor) - Date.parse(newAnchor)) / HOUR_MS;
  return Math.min(first + count - 1, Math.max(first, moved));
}

const NONE = 'нет данных';
// The space does not break, a number stays with its unit.
export const number = (value, unit, digits = 0) =>
  value === null ? NONE : `${value.toFixed(digits).replace('-', '−').replace('.', ',')}\u00a0${unit}`;
const POINTS = ['С', 'СВ', 'В', 'ЮВ', 'Ю', 'ЮЗ', 'З', 'СЗ'];

export function windText(speed, from) {
  if (speed === null) return NONE;
  if (from === null) return `штиль, ${number(speed, 'м/с', 1)}`;
  return `${number(speed, 'м/с', 1)}, с направления ${POINTS[Math.round(from / 45) % 8]} (${from}°)`;
}

/** Rows of the card for one hour of the point answer. */
export function describe(hour) {
  const phase = LAYERS.find((layer) => layer.id === 'phase').codes[hour.phase]?.[0] ?? 'фаза неизвестна';
  const state = LAYERS.find((layer) => layer.id === 'snowline').states[hour.snow_state]?.[0];
  const range = hour.t_p10 === null || hour.t_p90 === null
    ? NONE : `${number(hour.t_p10, '', 1).trim()} … ${number(hour.t_p90, '°C', 1)}`;
  return [
    ['Температура воздуха', number(hour.t2, '°C', 1)],
    ['Вероятный диапазон', range],
    ['Ветроохлаждение, не температура', number(hour.chill, '°C', 1)],
    ['Ветер', windText(hour.wind_speed, hour.wind_from_deg)],
    ['Порывы за час', number(hour.gust, 'м/с', 1)],
    ['Вероятность порыва от 15 м/с', number(hour.p_gust, '%')],
    ['Осадки за час', hour.precip === null ? NONE : `${number(hour.precip, 'мм', 2)}, ${phase}`],
    ['Вероятность осадков', number(hour.p_wet, '%')],
    ['Граница снега', hour.snowline === null ? state ?? NONE : number(hour.snowline, 'м')],
    ['Уровень 0 °C', number(hour.freezing, 'м')],
    ['Влажность', number(hour.rh2, '%')],
    ['Облачность', number(hour.cloud, '%')],
    ['Давление', number(hour.ps, 'гПа', 1)],
    ['Замечания', hour.flags === null ? NONE : flagNames(hour.flags).join(', ') || 'нет'],
  ];
}

export const STATES = {
  fresh: 'свежий',
  aging: 'начинает устаревать',
  stale: 'устарел',
};

export const REASONS = {
  empty: 'Прогноза ещё нет: узел не получил ни одного выпуска.',
  expired: 'Срок прогноза истёк, новых выпусков не было. Показывать нечего.',
  clock_unknown: 'Часы узла недостоверны. Прогноз скрыт, чтобы не показать чужой час.',
  unconfirmed: 'Проверяем, не устарел ли прогноз…',
  offline: 'Нет связи с узлом карты. Прогноз скрыт до её восстановления.',
  broken: 'Узел не может отдать прогноз. Показывать нечего.',
};

const BANNERS = {
  synthetic: 'ДЕМО · погода вымышленная · для выхода в горы не использовать',
  shadow: 'ТЕНЕВОЙ РЕЖИМ · прогноз не проверен · для выхода в горы не использовать',
};

/** Only an operational release goes without a banner, an unknown kind is not trusted. */
export const bannerOf = (kind) =>
  kind === 'operational' ? null : BANNERS[kind] ?? 'НЕИЗВЕСТНЫЙ ВИД ВЫПУСКА · для выхода в горы не использовать';

/** For how long the last answer of the node may be relied on. */
export const TRUST_MS = 120_000;

/**
 * What may still be said about a release some time after the node has described it.
 * `block` is the reason to hide it, `moved` tells that another hour has begun.
 */
export function trust(status, manifest, elapsed) {
  const passed = Date.parse(status.now) - Date.parse(manifest.anchor);
  const hours = (ms) => Math.max(0, Math.floor(ms / HOUR_MS));
  const age = hours(passed + elapsed);
  let block = null;
  if (age >= manifest.hours) block = 'expired';
  else if (elapsed >= TRUST_MS) block = 'unconfirmed';
  return { age, block, moved: age > hours(passed) };
}

/** Input data of a release: it may be new and still rest on old runs. */
export function sourcesText(manifest, age) {
  const inits = manifest.sources.map(({ init }) => Date.parse(init));
  const oldest = Math.min(...inits);
  const { day, time } = local(oldest);
  const old = age + Math.floor((Date.parse(manifest.anchor) - oldest) / HOUR_MS);
  const names = [...new Set(manifest.sources.map(({ id }) => id))].join(', ');
  return `Источники: ${names}. Самый старый расчёт моделей начат ${day}, ${time}, ${old} ч назад.`;
}

const GLACIERS = 'Ледники: RGI 7.0 Consortium (2023), doi:10.5067/f6jmovy5navz, CC BY 4.0, пересчитаны в долю ячейки.';
const TERRAINS = {
  cop30: 'Рельеф: produced using Copernicus WorldDEM-30 © DLR e.V. 2010-2014 and © Airbus Defence and Space GmbH 2014-2018 provided under COPERNICUS by the European Union and ESA; all rights reserved.',
  hma8: 'Рельеф: Shean, D. (2017). High Mountain Asia 8-meter DEM Mosaics Derived from Optical Imagery, Version 1. NASA NSIDC DAAC, doi:10.5067/KXOVQ9L172S2.',
};

export function credits(terrain) {
  const known = Object.keys(TERRAINS).find((id) => terrain.startsWith(id));
  return `${known ? TERRAINS[known] : `Рельеф: ${terrain}.`} ${GLACIERS}`;
}
