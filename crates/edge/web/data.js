// Pure functions of the map: layers, numbers and time. Nothing here changes the page.

/** What the node says about the area and the station, it has written this into the page. */
export const PLACE = JSON.parse(document.getElementById('place-data').textContent);
export const SIDE = PLACE.grid.cols;
export const CELLS = SIDE * SIDE;
export const MISSING = -32768;
export const STATION = PLACE.station.row * SIDE + PLACE.station.col;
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

/** Never too dark for the names and numbers that stand over it. */
const BLUE = ['#eef4fb', '#c4dbf2', '#8fbae7', '#5a94d6', '#2f69b3'];
/** Every color is 6 °C away from the next, the pale one is at zero. */
const AROUND_ZERO = [
  '#1c0c3a', '#33195f', '#4a45a3', '#2f72bf', '#46a5cf', '#9ed4dc', '#f4f1e4', '#f6c173', '#e8743b', '#9c1f1d',
];
/**
 * Wind and gusts have the same colors, each from its speed on: blue is usual, from 8 m/s on it gets
 * warmer, then darker. Ordinary winds differ by 2 m/s, so they are told apart.
 */
const FORCE = [
  [0, '#f2f6f8'], [2, '#cfe3ef'], [4, '#a3cbe2'], [6, '#74aed1'], [8, '#fbe08a'], [10, '#f6b84a'],
  [12, '#ec8a2f'], [15, '#d9562b'], [20, '#b02a3c'], [25, '#75175c'], [30, '#35104a'],
];
const WATER = [
  [0, '#f1f1ee'], [0.1, '#cfe3f5'], [0.3, '#a3c9ec'], [0.6, '#6ea6dd'], [1, '#3d7fc9'], [2, '#2659a5'], [3, '#3a2f86'], [5, '#2a1457'],
];
/** Nearly white where nothing is expected, every 10 % are a step. */
const CHANCE = [
  [0, '#f1f1ee'], [10, '#dbe9f6'], [20, '#bfd9f1'], [30, '#9dc4ea'], [40, '#78abe0'],
  [50, '#568fd3'], [60, '#3d74c0'], [70, '#2c5aa8'], [80, '#2a3f8a'], [90, '#2a1f63'],
];
const SKY = ['#7db7e8', '#cdd6dd', '#8b929b'];
export const HATCH = null;

const scale = (id, name, unit, min, max, fields = [id], more = {}) =>
  ({ id, name, unit, min, max, fields, colors: BLUE, ...more });
const cold = { colors: AROUND_ZERO, step: 2, told: true };
const interval = { interval: true };
/** Layers of the wind, what is told about them depends on the release. */
const windy = { windy: true };
/** Models see the height of a place, not the shape of the ground around it. */
const FLAT = 'Форма рельефа не учтена: на гребнях и перевалах может дуть сильнее.';
/** In a weak wind the relief is left out, and the calmness behind the ridges has never been measured. */
const OVER_RELIEF = 'Рельеф учтён только при сильном ветре на высоте, в остальные часы на гребнях и перевалах может дуть сильнее. '
  + 'Расчёт не проверен измерениями: затишью за хребтом не доверяйте, смотрите на порывы.';

/** Why a whole layer is empty. In winter there is often no height of 0 °C at all. */
export const emptyText = (layer) => (layer.id === 'freezing'
  ? 'Уровень 0 °C в этот час не найден. Так бывает, когда мороз на всех высотах.' : 'Для этого часа слой не рассчитан.');

/** Models give no direction of a gust itself. */
const ARROWS = 'Стрелки — направление среднего ветра в начале часа. ';

/** What has to be known about a layer before it is believed. */
export const cautionOf = (layer, manifest) =>
  (layer.id === 'gust' ? ARROWS : '') + (layer.windy ? (manifest.wind ? OVER_RELIEF : FLAT) : '');

/** Where the wind goes, degrees from the north, for layers with arrows. Null without data and in a calm. */
export function arrowDegrees(layer, planes, cell) {
  if (layer.id !== 'wind' && layer.id !== 'gust') return null;
  const [u, v] = ['u10', 'v10'].map((field) => valueAt(planes[field], cell, MULTIPLIERS[field]));
  if (u === null || v === null || Math.hypot(u, v) < 0.5) return null;
  return Math.round(Math.atan2(u, v) * 180 / Math.PI);
}

/**
 * Everything that can be chosen. Scales are constant, so hours can be compared.
 * With a `step` the values are drawn in bands of that width, `classes` have a color from each value on.
 * Layers with `told` have their numbers written on the map.
 */
export const LAYERS = [
  scale('t2', 'Температура', '°C', -36, 18, ['t2'], cold),
  scale('t_p10', 'Температура, холодный вариант (10 %)', '°C', -36, 18, ['t_p10'], cold),
  scale('t_p90', 'Температура, тёплый вариант (90 %)', '°C', -36, 18, ['t_p90'], cold),
  scale('chill', 'Ветроохлаждение', '°C', -36, 18, ['chill'], cold),
  scale('wind', 'Ветер', 'м/с', 0, 30, ['u10', 'v10'], { ...windy, classes: FORCE, told: true }),
  scale('gust', 'Порывы', 'м/с', 0, 30, ['gust', 'u10', 'v10'], { ...interval, ...windy, classes: FORCE, told: true }),
  scale('p_gust', 'Вероятность порыва от 15 м/с', '%', 0, 100, ['p_gust'], { ...interval, ...windy, classes: CHANCE, told: true }),
  scale('precip', 'Осадки, вода за час', 'мм', 0, 5, ['precip'], { ...interval, classes: WATER, told: true }),
  scale('p_wet', 'Вероятность осадков', '%', 0, 100, ['p_wet'], { ...interval, classes: CHANCE, told: true }),
  scale('phase', 'Фаза осадков', '', 0, 0, ['phase'], {
    interval: true,
    codes: { 0: ['сухо', '#e7e7e7'], 1: ['дождь', '#2f7ed8'], 2: ['смесь', '#f2a65a'], 3: ['снег', '#9fdcf7'] },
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
  scale('freezing', 'Уровень 0 °C', 'м', 1500, 5500, ['freezing'], { told: true }),
  scale('rh2', 'Влажность', '%', 0, 100, ['rh2'], { told: true }),
  scale('cloud', 'Облачность', '%', 0, 100, ['cloud'], { colors: SKY, step: 10, told: true }),
  scale('ps', 'Давление у поверхности', 'гПа', 540, 750, ['ps'], { told: true }),
  scale('flags', 'Качество: число замечаний', '', 0, 5, ['flags'], { step: 1 }),
  scale('height', 'Высота', 'м', 2600, 5000, [], { told: true }),
  scale('glacier', 'Доля ледника', '%', 0, 100, []),
];

const FLAGS = [
  'мало источников', 'экстраполяция', 'перепад температуры с высотой из другой модели',
  'разделено по часам',
  'косвенная оценка', 'вероятности не калиброваны', 'демонстрационные данные',
  'не хватает входных данных', 'фаза неточна', 'запасной рельеф',
  'рельеф в ветре учтён не полностью',
];
const SYNTHETIC = 64;
/** Limits of the method that hold for every release, told once and not with every hour. */
const LASTING = {
  2: 'Рельеф в моделях отличается от настоящего, поэтому значения пересчитаны на высоту точки.',
  4: 'Не у всех моделей есть данные по высотам, тогда перепад температуры с высотой берётся у другой модели.',
  8: 'Осадки приходят из моделей суммой за несколько часов и разделены между этими часами.',
  32: 'Вероятности ещё не сверены с измерениями.',
};

export const flagNames = (flags) => FLAGS.filter((_, bit) => flags & (1 << bit));

/** Remarks about this very hour, without those that hold always. The banner tells about a demo. */
export const passingNames = (flags) =>
  flagNames(flags & ~SYNTHETIC & ~Object.keys(LASTING).reduce((all, bit) => all | bit, 0));

export const lastingTexts = (flags) => Object.entries(LASTING).filter(([bit]) => flags & bit).map(([, text]) => text);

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
  if (layer.classes) return rgb(layer.classes.findLast(([from], i) => i === 0 || value >= from)[1]);
  const shown = layer.step ? Math.round(value / layer.step) * layer.step : value;
  const place = Math.min(1, Math.max(0, (shown - layer.min) / (layer.max - layer.min)));
  const steps = layer.colors.length - 1;
  const step = Math.min(steps - 1, Math.floor(place * steps));
  const part = place * steps - step;
  const [from, to] = [rgb(layer.colors[step]), rgb(layer.colors[step + 1])];
  return from.map((channel, i) => Math.round(channel + (to[i] - channel) * part));
}

export const rgb = (hex) => [1, 3, 5].map((at) => parseInt(hex.slice(at, at + 2), 16));

/** Number of a cell of a layer in its unit. Null for a gap and for a layer of names. */
export function cellValue(layer, planes, cell) {
  if (layer.codes) return null;
  const get = (field) => valueAt(planes[field], cell, MULTIPLIERS[field] ?? 1);
  // Further planes of a layer are only for its arrows or states.
  if (layer.id !== 'wind') return get(layer.fields[0] ?? layer.id);
  const [first, second] = layer.fields.map(get);
  return first === null || second === null ? null : Math.hypot(first, second);
}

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
  if (layer.id === 'flags') {
    const flags = get('flags');
    return colorOf(layer, flags === null ? null : passingNames(flags).length);
  }
  return colorOf(layer, cellValue(layer, planes, cell));
}

const ZONE = PLACE.timezone;

/** Some browsers come without the rules of the zones. */
export const HAS_ZONE = (() => {
  try {
    return Boolean(new Intl.DateTimeFormat('ru', { timeZone: ZONE }));
  } catch {
    return false;
  }
})();

/** Hours ahead of UTC where they never change, as in Bishkek since 2005. */
const FIXED = { 'Asia/Bishkek': 6 };
const SHIFT_MS = HAS_ZONE ? 0 : (FIXED[ZONE] ?? 0) * HOUR_MS;
/** Said when neither the browser nor this page knows the local time. */
export const ZONE_WARNING = HAS_ZONE || ZONE in FIXED
  ? null : `БРАУЗЕР НЕ ЗНАЕТ ЧАСОВОЙ ПОЯС ${ZONE} · время на странице — UTC, не местное`;

/** Parts of a moment in the zone of the area. */
export function inZone(language, options) {
  const format = new Intl.DateTimeFormat(language, { ...options, timeZone: HAS_ZONE ? ZONE : 'UTC', hourCycle: 'h23' });
  return (ms) => Object.fromEntries(format.formatToParts(ms + SHIFT_MS).map(({ type, value }) => [type, value]));
}

const partsOf = inZone('ru', { day: 'numeric', month: 'short', hour: '2-digit', minute: '2-digit' });

/** Local day and time. */
export function local(ms) {
  const found = partsOf(ms);
  return { day: `${found.day} ${found.month}`, time: `${found.hour}:${found.minute}` };
}

const partsOfDay = inZone('ru', { weekday: 'short', day: 'numeric', month: 'short', hour: '2-digit' });

/** Local weekday, day, month and hour. */
export const calendar = (ms) => partsOfDay(ms);

const DEGREE = Math.PI / 180;
const LAT = PLACE.station.lat * DEGREE;
const LON_HOURS = PLACE.station.lon / 15;
/** The upper edge of the sun is at the horizon, with the refraction of the air. */
const RISE = Math.sin(-0.833 * DEGREE);

/** Whether the sun is up over a flat horizon. Good to some minutes, enough to shade the night. */
export function isDay(ms) {
  const days = ms / 86_400_000 - 10957.5;
  const anomaly = (357.53 + 0.9856 * days) * DEGREE;
  const mean = 280.46 + 0.98565 * days;
  const longitude = (mean + 1.915 * Math.sin(anomaly) + 0.02 * Math.sin(2 * anomaly)) * DEGREE;
  const declination = Math.asin(0.3978 * Math.sin(longitude));
  const ascension = Math.atan2(0.9175 * Math.sin(longitude), Math.cos(longitude)) / DEGREE;
  const equation = ((mean - ascension + 180) % 360 + 360) % 360 - 180;
  const angle = ((ms / HOUR_MS) % 24 + LON_HOURS + equation / 15 - 12) * 15 * DEGREE;
  return Math.sin(LAT) * Math.sin(declination)
    + Math.cos(LAT) * Math.cos(declination) * Math.cos(angle) > RISE;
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
/** Bare number for a place that already tells the unit. */
export const bare = (value, digits = 0) => (value === null ? '—' : number(value, '', digits).trim());
const POINTS = ['С', 'СВ', 'В', 'ЮВ', 'Ю', 'ЮЗ', 'З', 'СЗ'];

const compass = (from) => POINTS[Math.round(from / 45) % 8];

export function windText(speed, from) {
  if (speed === null) return NONE;
  if (from === null) return `штиль, ${number(speed, 'м/с', 1)}`;
  return `${number(speed, 'м/с', 1)}, с направления ${compass(from)} (${from}°)`;
}

const layerOf = (id) => LAYERS.find((layer) => layer.id === id);
export const phaseName = ({ phase }) => layerOf('phase').codes[phase]?.[0] ?? 'фаза неизвестна';
export const snowState = ({ snow_state: state }) => layerOf('snowline').states[state]?.[0];

/** From the cold variant to the warm one. */
function rangeText({ t_p10: cold10, t_p90: warm90 }, digits) {
  if (cold10 === null || warm90 === null) return NONE;
  return `${bare(cold10, digits)} … ${number(warm90, '°C', digits)}`;
}

/** Water of an hour in tenths. A trace is neither nothing nor a tenth. */
export function waterText(precip) {
  if (precip === null) return '—';
  return precip > 0 && precip < 0.05 ? '<0,1' : bare(precip, precip === 0 ? 0 : 1);
}

/** The hour at a glance: large number, two lines beside it and tiles of name, value and note. */
export function glance(hour) {
  const { t2, chill, t_p10: cold10, t_p90: warm90, wind_from_deg: from, precip, p_wet: wet } = hour;
  const narrow = cold10 !== null && warm90 !== null && cold10.toFixed(0) === warm90.toFixed(0);
  const chance = wet === null ? '' : `шанс ${wet}\u00a0%`;
  return {
    t2: t2 === null ? NONE : `${bare(t2)}°`,
    chill: number(chill, '°C'),
    range: rangeText(hour, narrow ? 1 : 0),
    tiles: [
      ['Ветер', number(hour.wind_speed, 'м/с'), hour.wind_speed === null ? '' : from === null ? 'штиль' : `дует с ${compass(from)}`],
      ['Порывы', number(hour.gust, 'м/с'), 'за час'],
      ['Осадки', precip === null ? NONE : precip === 0 ? 'нет' : `${waterText(precip)}\u00a0мм`, precip ? `${phaseName(hour)}, за час` : chance],
      ['Облачность', number(hour.cloud, '%'), ''],
      ['Граница снега', hour.snowline === null ? '—' : number(hour.snowline, 'м'), hour.snowline === null ? snowState(hour) ?? NONE : 'над уровнем моря'],
      ['Влажность', number(hour.rh2, '%'), ''],
    ],
  };
}

/** Rows of the card for one hour of the point answer. */
export function describe(hour) {
  const [phase, state] = [phaseName(hour), snowState(hour)];
  return [
    ['Температура воздуха', number(hour.t2, '°C', 1)],
    ['Вероятный диапазон', rangeText(hour, 1)],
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
    ['Замечания', hour.flags === null ? NONE : passingNames(hour.flags).join(', ') || 'нет'],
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

/** The camera gives a frame every five minutes. */
const LATE_FRAME_MS = 20 * 60_000;

/** How long ago something was. */
export function agoText(ms) {
  const minutes = Math.max(0, Math.floor(ms / 60_000));
  return minutes < 60 ? `${minutes} мин назад` : `${Math.floor(minutes / 60)} ч назад`;
}

/** What to show of the camera so long after the node has answered, null when it is not shown here. */
export function frameOf({ enabled, now, frame }, elapsed) {
  if (!enabled) return null;
  const age = frame && now ? Date.parse(now) + elapsed - Date.parse(frame.captured_at) : Infinity;
  if (age > (frame?.ttl_s ?? 0) * 1000) return { frame: null, text: 'Свежего кадра нет.', late: true };
  const { day, time } = local(Date.parse(frame.captured_at));
  const late = age > LATE_FRAME_MS;
  const text = `${late ? 'Камера не обновляется. ' : ''}Снято ${day}, ${time}, ${agoText(age)}`;
  return { frame, text, late };
}

export const mark = () => ({ wall: Date.now(), steady: performance.now() });
/** The steady clock may stand while the device sleeps, the wall clock may be set back. */
export const since = ({ wall, steady }) => Math.max(Date.now() - wall, performance.now() - steady);

const OSM = 'Карта: © участники OpenStreetMap, лицензия ODbL 1.0, данные на 31 декабря 2026 года. '
  + 'Рельеф карты: Copernicus WorldDEM-30 © DLR e.V. 2010-2014 and © Airbus Defence and Space GmbH 2014-2018.';
const GLACIERS = 'Ледники: RGI 7.0 Consortium (2023), doi:10.5067/f6jmovy5navz, CC BY 4.0, пересчитаны в долю ячейки.';
const TERRAINS = {
  cop30: 'Рельеф: produced using Copernicus WorldDEM-30 © DLR e.V. 2010-2014 and © Airbus Defence and Space GmbH 2014-2018 provided under COPERNICUS by the European Union and ESA; all rights reserved.',
  hma8: 'Рельеф: Shean, D. (2017). High Mountain Asia 8-meter DEM Mosaics Derived from Optical Imagery, Version 1. NASA NSIDC DAAC, doi:10.5067/KXOVQ9L172S2.',
};

export function credits(terrain) {
  const known = Object.keys(TERRAINS).find((id) => terrain.startsWith(id));
  return `${known ? TERRAINS[known] : `Рельеф: ${terrain}.`} ${GLACIERS} ${OSM}`;
}

/** What is written on the map at a cell: short, and nothing where there is nothing to tell. */
export function shortText(layer, value) {
  if (!layer.told || value === null) return '';
  if (layer.id === 'precip') return value < 0.1 ? '' : value.toFixed(1).replace('.', ',');
  return String(Math.round(value) + 0).replace('-', '\u2212');
}
