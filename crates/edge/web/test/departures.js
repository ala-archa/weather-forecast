// Checks the tab of departures in a real Chrome.

import assert from 'node:assert/strict';

import './place.js';
import { SIDE, STATION } from '../data.js';
import { rowsOf, span, summarize } from '../summary.js';
import { inChrome } from './chrome.js';

await inChrome(async ({
  ask, becomes, blocked, fits, get, look, origin, picture, press, run, screen, seen, send, shown, step, tap, text,
  until,
}) => {
  const set = (name, value) => run(`(() => {
    const field = document.getElementById('plan-${name}');
    field.value = '${value}';
    field.dispatchEvent(new Event('change', { bubbles: true }));
  })()`);
  const cards = () => run(`[...document.querySelectorAll('.card')].map((card) => card.textContent)`);
  const rows = (place) => run(`[...document.querySelectorAll('.card')][${place}].querySelector('dl').innerText`);
  const says = (sign) => until(sign, async () => sign.test(await text('plan-state')));
  const visible = (id) => run(`document.getElementById('${id}').offsetHeight > 0`);
  const back = () => until('forecast', async () => (await text('blocked')) === '');
  const click = (card, sign) => run(`[...document.querySelectorAll('.card')][${card}]
    .querySelectorAll('button').values().find((button) => button.textContent.startsWith('${sign}')).click()`);
  /** Answers of the node go through \`change(path, answer)\` of the page until the next call. */
  const intercept = (change) => run(`(() => {
    window.answer ??= window.fetch;
    const change = ${change};
    window.fetch = async (path, options) => change(path, () => window.answer(path, options));
  })()`);
  const restore = () => run('window.fetch = window.answer');

  // The zone of the phone must not matter.
  await send('Emulation.setTimezoneOverride', { timezoneId: 'America/New_York' });
  await blocked('Прогноза ещё нет');
  await ask('import 1');
  await ask('advance 3');
  await look();
  await becomes({ seq: 1, hour: 3 });
  await tap('by-departure');
  assert.match((await cards())[0], /Прогноз начинает устаревать, ему 3 ч/);
  await tap('by-hour');
  for (let i = 0; i < 3; i += 1) await ask('advance 3');
  await look();
  await becomes({ seq: 1, hour: 12, cell: STATION });
  assert.equal(await visible('departures'), false);
  assert.equal(await visible('cards'), false);

  // The tab asks the node for nothing, it is opened by touch and by keys. The map reads ahead before it.
  await until('layers read ahead', () => seen.requests.some((url) => url.endsWith('/layers/12/cloud')));
  let before = seen.requests.length;
  await tap('by-departure');
  await says(/Выпуск 1, возраст 12 ч.*с 1 янв.*, 18:00 до 4 янв.*, 18:00/);
  assert.equal(await visible('hours'), false);
  await press('ArrowLeft');
  assert.equal(await visible('hours'), true);
  assert.equal(await visible('cards'), false);
  await press('ArrowRight');
  assert.equal(await visible('cards'), true);
  assert.equal(await run(`document.getElementById('plan-date').value`), '2026-01-02');

  // The cards are the summary of what the node answers.
  const expected = async (cell) => {
    const [status, manifest] = [await (await get('/status')).json(), await (await get('/releases/1')).json()];
    const path = `/releases/1/point?col=${cell % SIDE}&row=${Math.floor(cell / SIDE)}&first=${status.first_offset}&count=${status.usable_hours}`;
    const point = await (await get(path)).json();
    const plan = { date: '2026-01-02', hour: 6, length: 12, split: 6, reserve: 6, days: 3 };
    return { point, ...summarize({ status, manifest, point, cell, elapsed: 0 }, plan) };
  };
  const matches = async (cell) => {
    const { point, cards: wanted } = await expected(cell);
    assert.equal(wanted.length, 3);
    await until('cards of the cell', async () => (await text('departure-place')) === `Точка, рельеф ${point.z_m} м`
      && (await cards()).length === 3);
    const drawn = await cards();
    wanted.forEach(({ main, stages, reserve }, i) => {
      for (const period of [main, ...stages, reserve].filter((one) => one !== null)) {
        assert.deepEqual(period.damaged, []);
        assert.ok(drawn[i].includes(span(period)));
        for (const [name, value] of rowsOf(period)) assert.ok(drawn[i].includes(name + value), name);
      }
      assert.match(drawn[i], /Грозы в этой сводке не оцениваются/);
      assert.match(drawn[i], /ПРОГНОЗ УСТАРЕЛ, ему 12 ч/);
    });
  };
  await matches(STATION);
  assert.match(await rows(0), /−3,4\u00a0°C[^]*8,6\u00a0м\/с/);
  assert.match(await rows(1), /8,03\u00a0мм[^]*1,18\u00a0мм/);
  assert.match((await cards())[2], /4 янв.*Прогноз не покрывает запас времени/);
  assert.match(await text('banner'), /ДЕМО/);
  assert.match(await text('departures'), /Одна точка на всё время выхода.*шаг сетки 30 м/);
  await fits();
  assert.equal(await run(`document.querySelector('.card details').open`), false);
  await run(`document.querySelectorAll('.card summary').forEach((part) => part.click())`);
  await fits();
  const small = await run(`[...document.querySelectorAll('#tabs button, #departures select, #departures input, .card button, .card summary')]
    .filter((control) => control.offsetWidth < 44 || control.offsetHeight < 44).length`);
  assert.equal(small, 0);
  await picture('phone');

  // The form only cuts the same hours anew.
  await set('hour', 7);
  assert.match((await cards())[2], /4 янв\S* 2026, старт 07:00.*Прогноз не покрывает все 12 ч/);
  assert.equal((await cards()).length, 3);
  await set('length', 5);
  assert.equal(await run(`document.getElementById('plan-split').value`), '0');
  assert.doesNotMatch((await cards())[0], /Две части/);
  await set('length', 1);
  assert.equal(await run(`document.getElementById('plan-split').length`), 1);
  await set('date', '2026-01-01');
  await set('hour', 18);
  await set('days', 1);
  assert.match((await cards())[0], /Текущий час уже начался/);
  await set('date', '9999-12-31');
  assert.equal((await cards()).length, 1);
  await set('days', 3);
  await says(/Проверьте дату/);
  assert.deepEqual(await cards(), []);
  assert.equal(await run(`document.getElementById('plan-date').value`), '9999-12-31');
  for (const [name, value] of [['date', '2026-01-02'], ['hour', 6], ['length', 12], ['split', 6]]) await set(name, value);
  await matches(STATION);
  assert.deepEqual(seen.requests.slice(before).filter((url) => url.includes('/releases/')), []);

  // From a card to its hour. The chosen hour does not change the cards.
  await click(1, 'По часам с');
  await becomes({ hour: 48 });
  assert.equal(await visible('hours'), true);
  assert.match(await text('time'), /^3 янв.*, 06:00$/);
  await tap('by-departure');
  await matches(STATION);

  // Another point: the old numbers go away at once, a late answer does not bring them back.
  await intercept(`async (path, ask) => {
    const answer = await ask();
    if (path.includes('/point')) await new Promise((done) => { (window.held ??= []).push(done); });
    return answer;
  }`);
  await step(0, 1);
  await until('first held answer', () => run('window.held?.length === 1'));
  await says(/Читаем прогноз/);
  assert.deepEqual(await cards(), []);
  await step(0, 1);
  await until('second held answer', () => run('window.held.length === 2'));
  await run('window.held[1]()');
  await becomes({ cell: STATION + 2 * SIDE });
  await matches(STATION + 2 * SIDE);
  await run('window.held[0]()');
  await restore();
  await step(1, 0);
  await becomes({ cell: STATION + 2 * SIDE + 1 });
  await matches(STATION + 2 * SIDE + 1);
  await tap('station');
  await becomes({ cell: STATION });

  // One hour with impossible values and gaps is explained in the card and in its own row.
  const alter = (values) => intercept(`async (path, ask) => {
    const answer = await ask();
    if (!path.includes('/point')) return answer;
    const point = await answer.json();
    (${values})(point);
    return new Response(JSON.stringify(point));
  }`);
  const reread = async () => {
    await step(0, -1);
    await becomes({ cell: STATION - SIDE });
    await step(0, 1);
    await becomes({ cell: STATION });
  };
  await alter(`({ series }) => Object.assign(series[14], { t2: null, gust: 0, precip: 1e307 })`);
  await reread();
  assert.match(await rows(0), /неполные данные, 11 из 12\u00a0ч\n/);
  assert.match(await rows(0), /неполные данные, 11 из 12\u00a0ч, есть ошибочные значения/);
  assert.match(await rows(0), /неполные данные, есть ошибочные значения[^]*0,00\u00a0мм/);
  await fits();
  await picture('damaged');
  await click(0, 'Первый пропуск');
  await becomes({ hour: 26 });
  assert.match(await text('hours'), /Ошибочные значения: порывы, осадки/);
  await tap('next');
  await becomes({ hour: 27 });
  assert.doesNotMatch(await text('hours'), /Ошибочные значения/);
  await tap('by-departure');

  await alter('(point) => { point.z_m = null; }');
  await reread();
  await says(/нет высоты рельефа/);
  assert.deepEqual(await cards(), []);

  // Hours of another release are not shown. Nothing repeats by itself, the button reads anew.
  await alter('(point) => { point.seq = 7; }');
  await reread();
  await says(/не сходятся/);
  assert.deepEqual(await cards(), []);
  const points = () => seen.requests.filter((url) => url.includes('/point')).length;
  before = points();
  await new Promise((done) => { setTimeout(done, 2500); });
  assert.equal(points(), before);
  await restore();
  await tap('plan-retry');
  await matches(STATION);
  assert.equal(await visible('plan-retry'), false);

  // 410 and 422: the status is read again, the second refusal ends the attempts.
  const asks = () => seen.requests.filter((url) => url.endsWith('/status')).length;
  for (const code of [410, 422]) {
    await intercept(`async (path, ask) => {
      if (!path.includes('/point') || window.refused === ${code}) return ask();
      window.refused = ${code};
      return new Response('{"error":"moved"}', { status: ${code} });
    }`);
    before = asks();
    await step(0, 1);
    await becomes({ cell: STATION + SIDE });
    assert.ok(asks() > before);
    await matches(STATION + SIDE);
    await restore();
    await tap('station');
    await becomes({ cell: STATION });
  }
  await intercept(`async (path, ask) => path.includes('/point') ? new Response('{"error":"gone"}', { status: 410 }) : ask()`);
  before = points();
  const refusals = asks();
  await step(0, 1);
  await blocked('Узел не может отдать прогноз');
  assert.deepEqual(await cards(), []);
  assert.ok(asks() - refusals <= 3, 'the page repeats without a pause');
  await restore();
  await look();
  await back();
  await tap('station');
  await becomes({ cell: STATION });
  await matches(STATION);

  // The node is gone before it answers: its late answer brings nothing back.
  await intercept(`async (path, ask) => {
    if (path.endsWith('/status')) throw new TypeError('no connection');
    const answer = await ask();
    if (path.includes('/point')) await new Promise((done) => { window.late = done; });
    return answer;
  }`);
  await step(0, 1);
  await until('held answer', () => run('Boolean(window.late)'));
  await look();
  await blocked('Нет связи');
  await run('window.late()');
  await new Promise((done) => { setTimeout(done, 300); });
  await blocked('Нет связи');
  assert.deepEqual(await cards(), []);
  await restore();
  await look();
  await back();
  await matches(STATION + SIDE);
  await tap('station');
  await becomes({ cell: STATION });

  // The hour of the status ends on the page before the node confirms the next one.
  const skip = (ms) => run(`Date.now = ((real) => () => real() + ${ms})(Date.now)`);
  await intercept('() => new Promise(() => {})');
  await look();
  await skip(110_000);
  assert.equal((await cards()).length, 3);
  await skip(20_000);
  await blocked('Проверяем, не устарел');
  assert.deepEqual(await cards(), []);
  await restore();
  await look();
  await back();
  await matches(STATION);

  await screen(1280, 800, false);
  // The map stays in view beside the hours, but it must not lie over the cards.
  const overlap = () => run(`(() => {
    document.getElementById('cards').scrollIntoView();
    const [map, cards] = ['area', 'cards'].map((id) => document.getElementById(id).getBoundingClientRect());
    scrollTo(0, 0);
    return map.bottom - cards.top;
  })()`);
  assert.ok(await overlap() <= 0);
  await fits();
  await picture('desktop');
  await screen(360, 740, true);

  // The next hour and the next release keep the plan and the control that has the focus.
  const focus = () => run('document.activeElement.id');
  await run(`document.getElementById('card-1-hours').focus()`);
  await ask('advance 1');
  await look();
  await says(/Выпуск 1, возраст 13 ч.*с 1 янв.*, 19:00/);
  assert.equal(await run(`document.getElementById('plan-date').value`), '2026-01-02');
  assert.equal(await run(`document.querySelector('.card details').open`), true);
  assert.equal(await focus(), 'card-1-hours');
  await intercept('() => new Promise(() => {})');
  await skip(130_000);
  await blocked('Проверяем, не устарел');
  await until('focus of the hidden card is gone', async () => await focus() === '');
  await restore();
  await ask('import 2');
  await look();
  await says(/Выпуск 2, возраст 13 ч/);
  assert.equal((await cards()).length, 3);
  assert.equal(await focus(), 'card-1-hours');
  // It is not taken back from the user.
  await tap('plan-state');
  await run('document.activeElement.blur()');
  await set('days', 2);
  assert.equal(await focus(), '');
  await run(`document.getElementById('card-1-hours').focus()`);
  await set('days', 3);
  assert.equal(await focus(), 'card-1-hours');
  await run(`document.getElementById('plan-hour').focus()`);
  await set('days', 2);
  await set('days', 3);
  assert.equal(await focus(), 'plan-hour');

  await ask('clock back');
  await look();
  await blocked('Часы узла недостоверны');
  assert.deepEqual(await cards(), []);
  await ask('clock forward');
  await look();
  await back();
  assert.equal((await cards()).length, 3);

  // A browser without the rules of the zone keeps the map, only the tab goes away.
  const reload = async () => {
    await run('delete document.body.dataset.shown');
    await send('Page.reload');
    await until('page', async () => (await shown()).seq === 2);
    return [await text('time'), await text('values'), await text('release')];
  };
  const usual = await reload();
  const { identifier } = await send('Page.addScriptToEvaluateOnNewDocument', { source: `Intl.DateTimeFormat = new Proxy(Intl.DateTimeFormat, {
    construct(made, args) {
      if (args[1]?.timeZone === 'Asia/Bishkek') throw new RangeError('unknown zone');
      return new made(...args);
    },
  })` });
  assert.deepEqual(await reload(), usual);
  await tap('by-departure');
  await says(/не знает часовой пояс Asia\/Bishkek/);
  assert.deepEqual(await cards(), []);
  assert.equal(await visible('plan'), false);
  await fits();
  await picture('no-zone');
  await tap('by-hour');
  assert.equal(await visible('plots'), true);
  await send('Page.removeScriptToEvaluateOnNewDocument', { identifier });
  await reload();
  await tap('by-departure');
  await until('cards', async () => (await cards()).length === 3);

  await ask('expire');
  await look();
  await blocked('Срок прогноза истёк');
  assert.deepEqual(await cards(), []);

  assert.deepEqual(seen.problems, []);
  assert.deepEqual(seen.requests.filter((url) => !url.startsWith(`${origin}/`) && !url.startsWith('data:')), []);
  assert.deepEqual((await shown()).seq, 0);
});
