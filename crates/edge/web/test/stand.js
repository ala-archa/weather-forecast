// The phone in the hut while the link to the valley and the node itself come and go. The scenario of
// the stand: both nodes are real, the page reaches only the public port of the map.

import assert from 'node:assert/strict';

import './place.js';
import { STATION } from '../data.js';
import { inChrome } from './chrome.js';

await inChrome(async ({ ask, becomes, blocked, fits, origin, picture, run, seen, tap, text, until }) => {
  const set = (name, value) => run(`(() => {
    const field = document.getElementById('plan-${name}');
    field.value = '${value}';
    field.dispatchEvent(new Event('change', { bubbles: true }));
  })()`);
  const cards = () => run(`[...document.querySelectorAll('.card')].map((card) => card.textContent)`);
  const says = (sign) => until(sign, async () => sign.test(await text('plan-state')));
  const back = () => until('forecast', async () => (await text('blocked')) === '');
  /** Nobody touches the phone for more than a minute. The page has to ask the node by itself. */
  const wait = () => run('Date.now = ((real) => () => real() + 70_000)(Date.now)');

  await blocked('Прогноза ещё нет');
  await ask('publish 1');
  await becomes({ seq: 1, hour: 0, cell: STATION });
  await tap('by-departure');
  await says(/Выпуск 1, возраст 0 ч.*с 1 янв.*, 06:00 до 4 янв.*, 06:00/);
  assert.equal((await cards()).length, 3);

  // The valley is silent for a day: what is left of the release is shown with its age.
  await ask('link down');
  await ask('advance 25');
  await wait();
  await says(/Выпуск 1, возраст 25 ч.*с 2 янв.*, 07:00 до 4 янв.*, 18:00/);
  assert.match(await text('release'), /устарел.*возраст 25 ч, впереди 59 ч/);
  assert.match(await text('warning'), /ПРОГНОЗ УСТАРЕЛ · ему 25 ч/);
  let [first, second, third] = await cards();
  assert.match(first, /2 янв.*Прогноз не покрывает все 12 ч/);
  assert.match(second, /ПРОГНОЗ УСТАРЕЛ, ему 25 ч.*Если задержитесь: 3 янв/);
  assert.match(third, /Выход 4 янв.*Прогноз не покрывает запас времени/);
  await fits();
  await picture('stand-remains');

  // The node is off: nothing is shown as valid, and it comes back without a touch.
  await ask('off');
  await wait();
  await blocked('Нет связи');
  assert.deepEqual(await cards(), []);
  await fits();
  await picture('stand-offline');
  await ask('on');
  await back();
  await says(/Выпуск 1, возраст 25 ч/);
  assert.deepEqual(await cards(), [first, second, third]);

  // The last hour of the release and its end, still without the valley.
  await ask('off');
  await wait();
  await blocked('Нет связи');
  await ask('advance 58');
  await ask('on');
  await back();
  for (const [name, value] of [['date', '2026-01-04'], ['hour', 17], ['length', 1], ['days', 1]]) await set(name, value);
  await says(/Выпуск 1, возраст 83 ч/);
  assert.match(await text('release'), /впереди 1 ч/);
  [first] = await cards();
  assert.match(first, /Текущий час уже начался.*Выход 4 янв.*, 17:00–18:00.*Прогноз не покрывает запас времени/);
  await picture('stand-last-hour');
  await ask('advance 1');
  await wait();
  await blocked('Срок прогноза истёк');
  assert.deepEqual(await cards(), []);

  // A part of the next release is no release, only the whole one appears.
  await ask('part of 2');
  await until('answer of the node', async () => (await text('blocked')).includes('Срок прогноза истёк'));
  assert.deepEqual(await cards(), []);
  await ask('rest of 2');
  await becomes({ seq: 2, cell: STATION });
  for (const [name, value] of [['date', '2026-01-05'], ['hour', 6], ['length', 12], ['split', 6], ['days', 3]]) await set(name, value);
  await says(/Выпуск 2, возраст 0 ч/);
  assert.equal((await cards()).length, 3);
  for (const card of await cards()) assert.doesNotMatch(card, /УСТАРЕЛ|не покрывает все/);
  assert.equal(await run(`document.getElementById('warning').offsetHeight`), 0);
  await fits();
  await picture('stand-new');

  // Chrome itself notes the requests that were lost, the page makes no mistakes of its own.
  assert.deepEqual(seen.problems.filter((text) => !/Failed to load resource/.test(text)), []);
  assert.deepEqual(seen.requests.filter((url) => !url.startsWith(`${origin}/`) && !url.startsWith('data:')), []);
});
