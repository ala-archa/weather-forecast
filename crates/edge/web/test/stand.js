// The phone in the hut while the link to the valley and the node itself come and go. The scenario of
// the stand: both nodes are real, the page reaches only the public port of the map.

import assert from 'node:assert/strict';

import './place.js';
import { STATION } from '../data.js';
import { inChrome } from './chrome.js';

await inChrome(async ({ ask, becomes, blocked, fits, origin, picture, run, seen, tap, text, until }) => {
  const cards = () => run(`[...document.querySelectorAll('.card')].map((card) => card.textContent)`);
  const says = (sign) => until(sign, async () => sign.test(await text('plan-state')));
  const back = () => until('forecast', async () => (await text('blocked')) === '');
  /** Nobody touches the phone for more than a minute. The page has to ask the node by itself. */
  const wait = () => run('Date.now = ((real) => () => real() + 70_000)(Date.now)');

  await blocked('Прогноза ещё нет');
  await ask('publish 1');
  await becomes({ seq: 1, hour: 0, cell: STATION });
  await tap('by-departure');
  await until('cards', async () => (await cards()).length === 3);
  assert.equal(await text('plan-state'), '');
  assert.match((await cards())[0], /^Завтра, 2 янв/);

  // The valley is silent for a day: what is left of the release is shown with its age.
  await ask('link down');
  await ask('advance 25');
  await wait();
  await says(/^Прогноз устарел, ему 25 ч\.$/);
  assert.match(await text('release'), /устарел.*возраст 25 ч, впереди 59 ч/);
  assert.match(await text('warning'), /ПРОГНОЗ УСТАРЕЛ · ему 25 ч/);
  const kept = await cards();
  assert.match(kept[0], /^Завтра, 3 янв.*18–00 ч, если задержитесь/);
  assert.match(kept[1], /^Воскресенье, 4 янв.*На время задержки прогноза ещё нет/);
  assert.match(kept[2], /^Понедельник, 5 янв\S*На это время прогноза ещё нет\.$/);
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
  await says(/ему 25 ч/);
  assert.deepEqual(await cards(), kept);

  // The last hour of the release and its end, still without the valley.
  await ask('off');
  await wait();
  await blocked('Нет связи');
  await ask('advance 58');
  await ask('on');
  await back();
  await says(/ему 83 ч/);
  assert.match(await text('release'), /впереди 1 ч/);
  // Now it is 17:00 of the last day, no start is ahead of the forecast any more.
  for (const card of await cards()) assert.match(card, /На это время прогноза ещё нет\.$/);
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
  await until('cards without a warning', async () => (await cards()).length === 3 && await text('plan-state') === '');
  for (const card of (await cards()).slice(0, 2)) assert.match(card, /°C.*м\/с/);
  assert.equal(await run(`document.getElementById('warning').offsetHeight`), 0);
  await fits();
  await picture('stand-new');

  // Chrome itself notes the requests that were lost, the page makes no mistakes of its own.
  assert.deepEqual(seen.problems.filter((text) => !/Failed to load resource/.test(text)), []);
  assert.deepEqual(seen.requests.filter((url) => !url.startsWith(`${origin}/`) && !url.startsWith('data:')), []);
});
