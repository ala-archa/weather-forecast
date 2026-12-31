// Charts of one point over all hours. The picture is drawn once for a series, only the cursor moves
// with the hour.

import { bare, calendar, isDay, phaseName, snowState, waterText, HOUR_MS } from './data.js';

/** Room for the numbers of the scale and for the hours, pixels. */
const LEFT = 30;
const BOTTOM = 15;
const FLOOR = 3;
const FONT = '10.5px Mono, monospace';

/**
 * One chart to a unit. `lines` are field, color, width, dash and whether the cursor marks the value,
 * `low` and `high` are fixed ends of the scale, `least` is its smallest top.
 */
export const CHARTS = [
  {
    name: 'Температура, °C', height: 112, pad: 1, band: ['t_p10', 't_p90'],
    lines: [['t2', '--cold', 2.4, [], true], ['chill', '--soft', 1.4, [4, 4], false]],
    read: (hour) => `${bare(hour.t2, 1)}, ощущается ${bare(hour.chill, 1)}`,
    note: 'Полоса — вероятный диапазон, пунктир — ощущается.',
  },
  {
    name: 'Ветер и порывы, м/с', height: 96, low: 0, least: 12, arrows: true, area: ['gust', '--gust'],
    lines: [['gust', '--wind', 1.2, [3, 3], false], ['wind_speed', '--wind', 2.4, [], true]],
    read: (hour) => `${bare(hour.wind_speed, 1)}, порывы ${bare(hour.gust, 1)}`,
  },
  {
    name: 'Осадки за час, мм', height: 58, low: 0, least: 1, bars: ['precip', '--water'], lines: [],
    read: (hour) => (hour.precip ? `${waterText(hour.precip)}, ${phaseName(hour)}` : hour.precip === 0 ? 'нет' : 'нет данных'),
  },
  {
    name: 'Облачность и влажность, %', height: 64, low: 0, high: 100, area: ['cloud', '--cloud'],
    lines: [['rh2', '--wind', 1.8, [], true]],
    read: (hour) => `облака ${bare(hour.cloud)}, влажность ${bare(hour.rh2)}`,
    note: 'Заливка — облака, линия — влажность.',
  },
  {
    name: 'Граница снега и уровень 0 °C, м', height: 60, pad: 100,
    lines: [['snowline', '--water', 2.4, [], true], ['freezing', '--accent', 1.6, [4, 4], true]],
    read: (hour) => `${hour.snowline === null ? snowState(hour) ?? '—' : bare(hour.snowline)}, 0 °C ${bare(hour.freezing)}`,
    note: 'Линия — граница снега, пунктир — уровень 0 °C.',
  },
  { name: 'Давление, гПа', height: 52, pad: 1, lines: [['ps', '--ink', 1.8, [], true]], read: (hour) => bare(hour.ps, 1) },
];

const fieldsOf = ({ lines, band = [], bars, area }) =>
  [...new Set([...lines.map(([field]) => field), ...band, ...(bars ? [bars[0]] : []), ...(area ? [area[0]] : [])])];

/** Ends of the scale, null when there is nothing to draw. */
export function rangeOf(chart, series) {
  const known = fieldsOf(chart).flatMap((field) => series.map((hour) => hour[field])).filter((value) => value !== null);
  if (known.length === 0) return null;
  const { pad = 0 } = chart;
  const low = chart.low ?? Math.floor(Math.min(...known) - pad);
  const high = chart.high ?? Math.max(chart.least ?? low + 1, Math.ceil(Math.max(...known) + pad));
  return { low, high };
}

/** Neighbouring hours that have the value. A gap stays a gap. */
export function runsOf(field, series) {
  const runs = [];
  series.forEach((hour, i) => {
    if (hour[field] === null) return;
    if (i === 0 || series[i - 1][field] === null) runs.push([]);
    runs.at(-1).push(i);
  });
  return runs;
}

/** Canvas sharp on this screen, with the colors of the theme. */
function prepare(canvas, height) {
  const ratio = devicePixelRatio || 1;
  const width = canvas.clientWidth;
  canvas.width = Math.round(width * ratio);
  canvas.height = Math.round(height * ratio);
  canvas.style.height = `${height}px`;
  const context = canvas.getContext('2d');
  context.scale(ratio, ratio);
  context.font = FONT;
  const styles = getComputedStyle(document.documentElement);
  return { context, width, color: (name) => styles.getPropertyValue(name) };
}

/** Shade of the nights and the bounds of the days. */
function drawTime({ context, width, color }, { start, count, left, height, labels }) {
  const step = (width - left) / count;
  const edge = (i) => Math.round(left + i * step);
  context.fillStyle = color('--night');
  for (let i = 0; i < count; i += 1) {
    if (!isDay(start + (i + 0.5) * HOUR_MS)) context.fillRect(edge(i), 0, edge(i + 1) - edge(i), height);
  }
  context.fillStyle = color('--soft');
  for (let i = 0; i < count; i += 1) {
    const { hour, weekday, day } = calendar(start + i * HOUR_MS);
    if (hour === '00') {
      context.fillRect(edge(i), 0, 1, height);
      if (width - edge(i) > 44) context.fillText(`${weekday} ${day}`, edge(i) + 3, labels);
    } else if (left > 0 && step * 6 > 42 && ['06', '12', '18'].includes(hour)) {
      context.fillText(hour, edge(i) + step / 2 - 6, labels);
    }
  }
}

function drawLine(context, points) {
  context.beginPath();
  for (const [x, y] of points) context.lineTo(x, y);
  // A single hour between two gaps has no length.
  if (points.length === 1) context.lineTo(points[0][0] + 1, points[0][1]);
  context.stroke();
}

function drawChart(chart, canvas, series, start) {
  const { height } = chart;
  const paper = prepare(canvas, height + BOTTOM);
  const { context, width, color } = paper;
  drawTime(paper, { start, count: series.length, left: LEFT, height, labels: height + 12 });
  const range = rangeOf(chart, series);
  if (!range) {
    context.fillStyle = color('--soft');
    context.fillText('нет данных', LEFT + 8, height / 2 + 4);
    return () => null;
  }
  const step = (width - LEFT) / series.length;
  const top = chart.arrows ? 18 : 4;
  const base = height - FLOOR;
  const x = (i) => LEFT + (i + 0.5) * step;
  const y = (value) => base - (base - top) * (value - range.low) / (range.high - range.low);
  const { low, high } = range;
  for (const value of high - low > 6 ? [low, Math.round((low + high) / 2), high] : [low, high]) {
    context.fillStyle = color('--soft');
    context.textAlign = 'right';
    context.fillText(bare(value), LEFT - 4, Math.min(height - 1, Math.max(9, y(value) + 4)));
    context.textAlign = 'left';
    context.fillStyle = color('--rule');
    context.fillRect(LEFT, y(value), width - LEFT, 1);
  }
  const fill = (points) => {
    context.beginPath();
    for (const point of points) context.lineTo(...point);
    context.fill();
  };
  if (chart.area) {
    const [field, name] = chart.area;
    context.fillStyle = color(name);
    for (const run of runsOf(field, series)) {
      fill([[x(run[0]), base], ...run.map((i) => [x(i), y(series[i][field])]), [x(run.at(-1)), base]]);
    }
  }
  if (chart.band) {
    const [cold, warm] = chart.band;
    context.fillStyle = color('--band');
    const both = series.map((hour) => ({ both: hour[cold] === null || hour[warm] === null ? null : true }));
    for (const run of runsOf('both', both)) {
      fill([...run.map((i) => [x(i), y(series[i][warm])]), ...run.toReversed().map((i) => [x(i), y(series[i][cold])])]);
    }
  }
  if (chart.bars) {
    const [field, name] = chart.bars;
    context.fillStyle = color(name);
    series.forEach((hour, i) => {
      if (!hour[field]) return;
      const tall = Math.max(1, base - y(hour[field]));
      context.fillRect(x(i) - step / 2 + 0.5, base - tall, Math.max(1, step - 1), tall);
    });
  }
  context.lineJoin = 'round';
  for (const [field, name, thick, dash] of chart.lines) {
    context.strokeStyle = color(name);
    context.lineWidth = thick;
    context.setLineDash(dash);
    for (const run of runsOf(field, series)) drawLine(context, run.map((i) => [x(i), y(series[i][field])]));
  }
  context.setLineDash([]);
  if (chart.arrows) drawArrows(context, series, x, step, color('--ink'));
  return (value) => y(value);
}

function drawArrows(context, series, x, step, color) {
  context.strokeStyle = color;
  context.lineWidth = 1.4;
  const every = Math.max(1, Math.ceil(15 / step));
  for (let i = Math.floor(every / 2); i < series.length; i += every) {
    const from = series[i].wind_from_deg;
    if (from === null) continue;
    context.save();
    context.translate(x(i), 9);
    context.rotate((from + 180) * Math.PI / 180);
    for (const points of [[[0, 6], [0, -6]], [[-3, -2], [0, -6], [3, -2]]]) drawLine(context, points);
    context.restore();
  }
}

const make = (tag, className = '', text = '') => Object.assign(document.createElement(tag), { className, textContent: text });

/** `pick` is called with the place of an hour in the series. */
export function createPlots(node, pick) {
  let series = [];
  const panels = CHARTS.map((chart) => {
    const [panel, head, value, field, canvas, cursor] =
      [make('div', 'plot'), make('p'), make('b'), make('div'), make('canvas'), make('i', 'cursor')];
    head.append(make('span', '', chart.name), value);
    const dots = chart.lines.map(() => make('i', 'dot'));
    cursor.style.height = `${chart.height}px`;
    field.append(canvas, cursor, ...dots);
    panel.append(head, field);
    if (chart.note) panel.append(make('small', '', chart.note));
    const choose = ({ clientX }) => {
      const { left, width } = canvas.getBoundingClientRect();
      pick(Math.min(series.length - 1, Math.max(0, Math.floor((clientX - left - LEFT) / (width - LEFT) * series.length))));
    };
    field.onpointerdown = choose;
    field.onpointermove = (event) => event.buttons && choose(event);
    return { chart, value, canvas, cursor, dots, panel, y: () => null };
  });
  node.replaceChildren(...panels.map(({ panel }) => panel));

  return {
    draw(hours, start) {
      series = hours;
      for (const panel of panels) panel.y = drawChart(panel.chart, panel.canvas, series, start);
    },
    choose(index) {
      const hour = series[index];
      for (const { chart, value, canvas, cursor, dots, y } of panels) {
        const left = `${LEFT + (index + 0.5) * (canvas.clientWidth - LEFT) / series.length}px`;
        value.textContent = chart.read(hour);
        cursor.style.left = left;
        chart.lines.forEach(([field, , , , marked], i) => {
          const top = marked && hour[field] !== null ? y(hour[field]) : null;
          dots[i].hidden = top === null;
          Object.assign(dots[i].style, { left, top: `${top}px` });
        });
      }
    },
  };
}

/** Temperature and water of all hours in one strip, the place to choose the hour. */
export function createStrip(node) {
  const [canvas, cursor] = [node.querySelector('canvas'), node.querySelector('.cursor')];
  const [height, high, low] = [64, 14, 44];
  let count = 1;
  return {
    draw(series, start) {
      count = series.length;
      const paper = prepare(canvas, height);
      const { context, width, color } = paper;
      const step = width / count;
      node.style.setProperty('--hour', `${step}px`);
      drawTime(paper, { start, count, left: 0, height, labels: height - 4 });
      context.fillStyle = color('--water');
      series.forEach(({ precip }, i) => {
        if (!precip) return;
        const tall = Math.min(26, 2 + precip * 9);
        context.fillRect(i * step + 0.5, height - tall, Math.max(1, step - 1), tall);
      });
      const known = series.map(({ t2 }) => t2).filter((value) => value !== null);
      context.fillStyle = color('--ink');
      if (known.length === 0) {
        context.fillText('температуры нет', 6, 30);
        return;
      }
      const [least, most] = [Math.min(...known), Math.max(...known)];
      const x = (i) => (i + 0.5) * step;
      const y = (value) => low - (low - high) * (value - least) / Math.max(1, most - least);
      context.strokeStyle = color('--cold');
      context.lineWidth = 2.2;
      context.lineJoin = 'round';
      for (const run of runsOf('t2', series)) drawLine(context, run.map((i) => [x(i), y(series[i].t2)]));
      for (const value of new Set([most, least])) {
        const text = `${bare(value)}°`;
        const middle = x(series.findIndex(({ t2 }) => t2 === value)) - context.measureText(text).width / 2;
        context.fillText(text, Math.min(width - 28, Math.max(2, middle)), y(value) - 5);
      }
    },
    choose(index) {
      cursor.style.left = `${(index + 0.5) * 100 / count}%`;
    },
  };
}
