// Tab that compares departures at the same hour of several dates. It shows the hours that the map
// has already read and asks the node for nothing.

import { pickHour, reading, redraw, refresh } from './app.js';
import { HAS_ZONE, HOUR_MS, PLACE, REASONS, local } from './data.js';
import { damageText, rowsOf, span, summarize, tomorrow } from './summary.js';

const el = (id) => document.getElementById(id);
const field = (name) => el(`plan-${name}`);
const MESSAGES = {
  ...REASONS,
  invalid_plan: 'Проверьте дату выхода: такого дня нет, или последняя из дат позже 9999 года.',
  moved: 'Начался новый час, проверяем прогноз…',
  mixed: 'Часы прогноза повреждены или не сходятся между собой. Сводка скрыта.',
  no_zone: `Браузер не знает часовой пояс ${PLACE.timezone}, сводка по времени выхода недоступна. Карта и прогноз по часам работают.`,
  no_height: 'Для этой точки нет высоты рельефа. Сводка недоступна.',
};

const TABS = ['by-hour', 'by-departure'];
const damage = document.createElement('p');
/** Dates whose parts are unfolded, by the place of the card. */
const unfolded = new Set();
/** What the cards were drawn from. They are drawn anew only when it changes. */
let drawn = '';
let dated = false;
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
  // The cards take the whole width under the map, one that stays in view would lie over them.
  el('area').classList.toggle('scrolls', isOpen());
  // The width may have changed while the charts were away.
  if (!isOpen()) redraw();
  update();
  el(id).focus();
}

function fill(name, options, chosen) {
  field(name).replaceChildren(...options.map(([value, text]) => new Option(text, value, false, value === chosen)));
}

const count = (from, to) => Array.from({ length: to - from + 1 }, (_, i) => from + i);

/** The boundary stays when the new length still has room for it. */
function fillSplit(chosen) {
  const length = Number(field('length').value);
  const options = count(1, length - 1).map((hours) => [hours, `через ${hours} ч`]);
  fill('split', [[0, 'не делить'], ...options], chosen < length ? chosen : 0);
}

function readPlan() {
  const [hour, length, split, reserve, days] = ['hour', 'length', 'split', 'reserve', 'days']
    .map((name) => Number(field(name).value));
  return { date: field('date').value, hour, length, split: split || null, reserve, days };
}

function node(tag, content, className = '') {
  const made = document.createElement(tag);
  made.className = className;
  made.append(...[content].flat());
  return made;
}

/** Leaves for the hourly view of the same point. */
function hourButton(start, text, id) {
  const { day, time } = local(start);
  const button = node('button', `${text} ${day}, ${time}`);
  button.id = id;
  button.onclick = () => {
    const now = reading();
    if (!now) return;
    openTab('by-hour');
    pickHour((start - Date.parse(now.manifest.anchor)) / HOUR_MS);
  };
  return button;
}

function periodNodes(period, id) {
  const rows = rowsOf(period).map(([name, value]) => node('div', [node('dt', name), node('dd', value)]));
  const buttons = [hourButton(period.start, 'По часам с', `${id}-hours`)];
  if (period.gap !== null) buttons.push(hourButton(period.gap, 'Первый пропуск:', `${id}-gap`));
  return [node('dl', rows), ...buttons];
}

function cardNode({ date, main, current, stages, reserve }, place, plan, { state, age }) {
  const { day } = local(Date.parse(`${date}T00:00:00Z`));
  const card = node('article', node('h3', `${day} ${date.slice(0, 4)}, старт ${String(plan.hour).padStart(2, '0')}:00`), 'card');
  if (state === 'stale') card.append(node('p', `ПРОГНОЗ УСТАРЕЛ, ему ${age} ч`, 'alarm'));
  if (state === 'aging') card.append(node('p', `Прогноз начинает устаревать, ему ${age} ч`, 'caution'));
  if (!main) {
    card.append(node('p', `Прогноз не покрывает все ${plan.length} ч выхода, сводки нет.`));
    return card;
  }
  if (current) card.append(node('p', 'Текущий час уже начался или начинается, показан час целиком.', 'caution'));
  card.append(node('h4', `Выход ${span(main)}`), ...periodNodes(main, `card-${place}`));
  if (stages.length > 0) {
    const parts = stages.flatMap((stage, i) => [node('h4', `Часть ${i + 1}: ${span(stage)}`), ...periodNodes(stage, `card-${place}-part-${i}`)]);
    const title = node('summary', 'Две части выхода');
    title.id = `card-${place}-parts`;
    const details = node('details', [title, ...parts]);
    details.open = unfolded.has(place);
    details.ontoggle = () => unfolded[details.open ? 'add' : 'delete'](place);
    card.append(details);
  }
  if (plan.reserve > 0) {
    card.append(node('h4', `Если задержитесь${reserve ? `: ${span(reserve)}` : ` на ${plan.reserve} ч`}`));
    card.append(...(reserve ? periodNodes(reserve, `card-${place}-reserve`) : [node('p', 'Прогноз не покрывает запас времени.')]));
  }
  card.append(node('p', 'Грозы в этой сводке не оцениваются. Вода — сумма показанных часов.', 'small'));
  return card;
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
  // Offered once, by the clock of the node. After that the date belongs to the user.
  if (now && !dated) {
    field('date').value = tomorrow(Date.parse(now.status.now) + now.elapsed);
    dated = true;
  }
  put(damage, now ? damageText(now.point.series[Number(el('hour').value) - now.first]) : '');
  if (!isOpen()) {
    el('cards').hidden = true;
    return;
  }
  const plan = readPlan();
  let found = now ? summarize(now, plan) : { state: 'reading', cards: [] };
  if (!HAS_ZONE) found = { state: 'no_zone', cards: [] };
  const { state, age, cards } = found;
  el('cards').hidden = cards.length === 0;
  field('retry').hidden = state !== 'mixed';
  put(el('departure-place'), now && now.point.z_m !== null ? `Точка, рельеф ${now.point.z_m} м` : 'Точка');
  if (cards.length === 0) {
    put(field('state'), MESSAGES[state] ?? 'Читаем прогноз для точки…');
  } else {
    const [from, to] = [0, now.point.series.length].map((i) => local(Date.parse(now.point.series[0].start) + i * HOUR_MS));
    put(field('state'), `Выпуск ${now.manifest.seq}, возраст ${age} ч. Часы прогноза: с ${from.day}, ${from.time} до ${to.day}, ${to.time}.`);
  }
  const source = JSON.stringify([plan, found]);
  if (source === drawn) return;
  drawn = source;
  draw(cards.map((card, place) => cardNode(card, place, plan, found)));
}

const hours = el('hours');
hours.setAttribute('role', 'tabpanel');
hours.setAttribute('aria-labelledby', 'by-hour');
hours.removeAttribute('aria-label');
damage.className = 'caution';
el('plots').before(damage);

fill('hour', count(0, 23).map((hour) => [hour, `${String(hour).padStart(2, '0')}:00`]), 6);
fill('length', count(1, 24).map((length) => [length, `${length} ч`]), 12);
fillSplit(6);
fill('reserve', [[0, 'без запаса'], [3, '3 ч'], [6, '6 ч']], 6);
fill('days', [[1, '1'], [2, '2'], [3, '3']], 3);

for (const id of TABS) {
  el(id).onclick = () => openTab(id);
  el(id).onkeydown = ({ key }) => {
    if (key === 'ArrowLeft' || key === 'ArrowRight') openTab(TABS.find((other) => other !== id));
  };
}
field('length').addEventListener('change', () => fillSplit(Number(field('split').value)));
el('plan').addEventListener('change', update);
field('retry').onclick = () => refresh(true);
el('plan').hidden = !HAS_ZONE;
// The user has turned to something else, even if it takes no focus.
document.addEventListener('pointerdown', () => { focused = ''; });
document.addEventListener('forecast', update);
update();
