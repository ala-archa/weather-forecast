// Checks the tab of departures in a real Chrome.

import assert from 'node:assert/strict';

import { SIDE, STATION } from '../data.js';
import { rowsOf, span, summarize } from '../summary.js';
import { inChrome } from './chrome.js';

await inChrome(async ({
  ask, becomes, blocked, fits, get, look, origin, picture, press, run, screen, seen, send, tap, text, until,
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
  const click = (card, sign) => run(`[...document.querySelectorAll('.card')][${card}]
    .querySelectorAll('button').values().find((button) => button.textContent.startsWith('${sign}')).click()`);
  /** Answers of the node go through \`change(path, answer)\` of the page until the next call. */
  const intercept = (change) => run(`(() => {
    window.answer ??= window.fetch;
    const change = ${change};
    window.fetch = async (path, options) => change(path, () => window.answer(path, options));
  })()`);

  // The zone of the phone must not matter.
  await send('Emulation.setTimezoneOverride', { timezoneId: 'America/New_York' });
  await blocked('Прогноза ещё нет');
  await ask('import 1');
  await ask('advance 3');
  await look();
  await becomes({ seq: 1, hour: 3 });
  await tap('by-departure');
  await tap('by-hour');
  for (let i = 0; i < 3; i += 1) await ask('advance 3');
  await look();
  await becomes({ seq: 1, hour: 12, cell: STATION });
  assert.equal(await visible('departures'), false);
  assert.equal(await visible('cards'), false);

  // The tab asks the node for nothing, it is opened by touch and by keys.
  let before = seen.requests.length;
  await tap('by-departure');
  await says(/Выпуск 1.*с 1 янв.*, 18:00 до 4 янв.*, 18:00/);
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

  // One hour with impossible values and gaps is explained in the card and in its own row.
  const alter = (values) => intercept(`async (path, ask) => {
    const answer = await ask();
    if (!path.includes('/point')) return answer;
    const point = await answer.json();
    (${values})(point);
    return new Response(JSON.stringify(point));
  }`);
  const reread = async () => {
    await tap('north');
    await becomes({ cell: STATION - SIDE });
    await tap('south');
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

  await screen(1280, 800, false);
  await fits();
  await picture('desktop');
  await screen(360, 740, true);

  assert.deepEqual(seen.problems, []);
  assert.deepEqual(seen.requests.filter((url) => !url.startsWith(`${origin}/`) && !url.startsWith('data:')), []);
});
