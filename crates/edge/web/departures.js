// Tab with the weather between leaving and coming back on the next three days. It shows the hours
// that the map has already read and asks the node for nothing.

import { pickHour, reading, redraw, refresh } from './app.js';
import { HAS_ZONE, HOUR_MS, PLACE, REASONS, STATION } from './data.js';
import { clock, damageText, dayName, noteOf, planOf, rowsOf, summarize, tableOf } from './summary.js';

const el = (id) => document.getElementById(id);
const field = (name) => el(`plan-${name}`);
const MESSAGES = {
  ...REASONS,
  moved: 'Начался новый час, проверяем прогноз…',
  mixed: 'Часы прогноза повреждены или не сходятся между собой. Сводка скрыта.',
  no_zone: `Браузер не знает часовой пояс ${PLACE.timezone}, сводка по времени выхода недоступна. Карта и прогноз по часам работают.`,
  no_height: 'Для этой точки нет высоты рельефа. Сводка недоступна.',
};

/** From these values on a row is marked. */
const MARKS = JSON.parse(el('marks-data').textContent);
const TABS = ['by-hour', 'by-departure'];
const damage = document.createElement('p');
/** Cards that are unfolded, by their place. */
const unfolded = new Set();
/** What the cards were drawn from. They are drawn anew only when it changes. */
let drawn = '';
/** Control of a card that has the focus, also while the cards are away. */
let focused = '';

const isOpen = () => el('by-departure').getAttribute('aria-selected') === 'true';

function openTab(id) {
  for (const tab of TABS) {
    el(tab).setAttribute('aria-selected', tab === id);
    el(tab).tabIndex = tab === id ? 0 : -1;
  }
  el('hours').hidden = isOpen();
  el('departures').hidden = !isOpen();
  // The width may have changed while the charts were away.
  if (!isOpen()) redraw();
  update();
  el(id).focus();
}

function fill(name, options, chosen) {
  field(name).replaceChildren(...options.map(([value, text]) => new Option(text, value, false, value === chosen)));
}

const count = (from, to) => Array.from({ length: to - from + 1 }, (_, i) => from + i);

/** The return at the hour of the start or before it is on the next day. */
function fillReturn(chosen) {
  const start = Number(field('hour').value);
  fill('return', count(0, 23).map((hour) => [hour, `${clock(hour)}${hour <= start ? ', +1 день' : ''}`]), chosen);
}

function node(tag, content, className = '') {
  const made = document.createElement(tag);
  made.className = className;
  made.append(...[content].flat());
  return made;
}

function tableNode([head, ...rows]) {
  const line = (tag, [name, ...cells]) => node('tr', [node('th', name), ...cells.map((cell) => node(tag, cell))]);
  return node('table', [node('thead', line('th', head)), node('tbody', rows.map((row) => line('td', row)))]);
}

function hourButton(start, text, id) {
  const button = node('button', text);
  button.id = id;
  button.onclick = () => {
    const now = reading();
    if (!now) return;
    openTab('by-hour');
    pickHour((start - Date.parse(now.manifest.anchor)) / HOUR_MS);
  };
  return button;
}

function cardNode(card, place, plan, series) {
  const { date, main, reserve } = card;
  const made = node('article', node('h3', dayName(date, plan.today)), 'card');
  if (!main) {
    made.append(node('p', 'На это время прогноза ещё нет.', 'small'));
    return made;
  }
  made.append(node('dl', rowsOf(main, series, MARKS).map(([name, text, isOver]) =>
    node('div', [node('dt', name), node('dd', text)], isOver ? 'over' : ''))));
  const title = node('summary', 'Подробнее');
  title.id = `card-${place}-more`;
  const details = node('details', [
    title,
    tableNode(tableOf(card, plan)),
    ...(reserve ? [] : [node('p', 'На время задержки прогноза ещё нет.', 'small')]),
    hourButton(main.start, 'Смотреть по часам', `card-${place}-hours`),
  ]);
  if (main.gap !== null) details.append(hourButton(main.gap, 'Где не хватает данных', `card-${place}-gap`));
  details.open = unfolded.has(place);
  details.ontoggle = () => unfolded[details.open ? 'add' : 'delete'](place);
  made.append(details);
  return made;
}

/** Changes a text only when it differs, screen readers announce every change. */
function put(target, text) {
  if (target.textContent !== text) target.textContent = text;
}

/** New cards take the place of the old ones, the focus stays where it was. */
function draw(cards) {
  const now = document.activeElement;
  if (el('cards').contains(now)) focused = now.id;
  else if (now !== document.body) focused = '';
  el('cards').replaceChildren(...cards);
  if (focused) el(focused)?.focus({ preventScroll: true });
}

function update() {
  const now = reading();
  put(damage, now ? damageText(now.point.series[Number(el('hour').value) - now.first]) : '');
  if (!isOpen()) return;
  const [hour, back] = ['hour', 'return'].map((name) => Number(field(name).value));
  const plan = now && HAS_ZONE ? planOf(hour, back, Date.parse(now.status.now) + now.elapsed) : null;
  let found = plan ? summarize(now, plan) : { state: 'reading', cards: [] };
  if (!HAS_ZONE) found = { state: 'no_zone', cards: [] };
  const { state, age, cards } = found;
  for (const part of [el('cards'), field('note')]) part.hidden = cards.length === 0;
  field('retry').hidden = state !== 'mixed';
  const place = now?.cell === STATION ? PLACE.station.name : 'Точка на карте';
  const height = now && now.point.z_m !== null ? `, ${now.point.z_m} м` : '';
  put(field('place'), `${place}${height}. Чтобы выбрать другое место, нажмите на карту.`);
  const old = state === 'stale' ? `Прогноз устарел, ему ${age} ч.` : state === 'aging' ? `Прогноз начинает устаревать, ему ${age} ч.` : '';
  put(field('state'), cards.length === 0 ? MESSAGES[state] ?? 'Читаем прогноз для точки…' : old);
  field('state').className = cards.length === 0 || !old ? '' : state === 'stale' ? 'alarm' : 'caution';
  const source = JSON.stringify([plan, found]);
  if (source === drawn) return;
  drawn = source;
  draw(cards.map((card, place) => cardNode(card, place, plan, now.point.series)));
}

const hours = el('hours');
hours.setAttribute('role', 'tabpanel');
hours.setAttribute('aria-labelledby', 'by-hour');
hours.removeAttribute('aria-label');
damage.className = 'caution';
el('plots').before(damage);

fill('hour', count(0, 23).map((hour) => [hour, clock(hour)]), 6);
fillReturn(18);

for (const id of TABS) {
  el(id).onclick = () => openTab(id);
  el(id).onkeydown = ({ key }) => {
    if (key === 'ArrowLeft' || key === 'ArrowRight') openTab(TABS.find((other) => other !== id));
  };
}
field('hour').addEventListener('change', () => fillReturn(Number(field('return').value)));
el('plan').addEventListener('change', update);
field('retry').onclick = () => refresh(true);
el('plan').hidden = !HAS_ZONE;
field('note').textContent = noteOf(MARKS);
// The user has turned to something else, even if it takes no focus.
document.addEventListener('pointerdown', () => { focused = ''; });
document.addEventListener('forecast', update);
update();
