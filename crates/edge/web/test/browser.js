// Checks the map in a real Chrome.

import assert from 'node:assert/strict';

import { CELLS, LAYERS, SIDE, STATION, cellColor, decode, describe, hourLabel } from '../data.js';
import { inChrome } from './chrome.js';

await inChrome(async ({
  ask, becomes, blocked, fits, get, look, origin, picture, press, run, screen, seen, send, shown, tap, text, until,
}) => {
  const choose = (layer) => run(`(() => {
    const list = document.getElementById('layer');
    list.value = ${LAYERS.findIndex(({ id }) => id === layer)};
    list.dispatchEvent(new Event('change'));
  })()`);

  await blocked('Прогноза ещё нет');
  // The tab of departures brings its own files and asks for nothing else.
  const start = seen.requests.map((url) => url.replace(origin, ''));
  const tab = ['/assets/departures.css', '/assets/departures.js', '/assets/summary.js'];
  assert.deepEqual(start.filter((url) => !url.startsWith('data:') && !tab.includes(url)).sort(),
    ['/', '/assets/app.js', '/assets/data.js', '/assets/style.css', '/map/v1/status']);
  await fits();
  await picture('empty');

  await ask('import 1');
  await look();
  await becomes({ seq: 1, hour: 0, layer: 't2', cell: STATION });
  await fits();
  assert.match(await text('banner'), /ДЕМО/);
  assert.match(await text('credits'), /Copernicus/);
  assert.match(await text('release'), /Выпуск 1: свежий.*возраст 0 ч, впереди 72 ч с 1 янв\.?, 06:00\./);
  await picture('phone');
  const small = await run(`[...document.querySelectorAll('button, select, input[type=range]')]
    .filter((control) => control.checkVisibility() && (control.offsetWidth < 44 || control.offsetHeight < 44)).map((control) => control.id)`);
  assert.deepEqual(small, []);

  const { anchor } = await (await get('/releases/1')).json();
  const matches = async () => {
    const { seq, hour, cell } = await shown();
    const point = await (await get(`/releases/${seq}/point?col=${cell % SIDE}&row=${Math.floor(cell / SIDE)}&first=${hour}&count=1`)).json();
    const rows = await run(`[...document.querySelectorAll('#values div')].map((row) => [...row.children].map((part) => part.textContent))`);
    assert.deepEqual(rows, [...describe(point.series[0]), ['Доля ледника', `${point.ice_percent} %`]]);
    assert.ok((await text('place')).includes(`${point.z_m} м`));
  };
  await matches();

  // Point: touch, buttons and keys.
  await tap('map', 100.5 / SIDE, 40.5 / SIDE);
  await until('touched cell', async () => {
    const { cell } = await shown();
    return Math.abs(cell % SIDE - 100) <= 1 && Math.abs(Math.floor(cell / SIDE) - 40) <= 1;
  });
  await matches();
  let { cell } = await shown();
  for (const [id, step] of [['north', -SIDE], ['east', 1], ['south', SIDE], ['west', -1]]) {
    await tap(id);
    await becomes({ cell: cell += step });
  }
  await run('document.getElementById("map").focus()');
  for (const [key, step] of [['ArrowDown', SIDE], ['ArrowLeft', -1], ['ArrowUp', -SIDE], ['ArrowRight', 1]]) {
    await press(key);
    await becomes({ cell: cell += step });
  }
  await press('ArrowRight', 8);
  await becomes({ cell: cell += 10 });
  await matches();
  await tap('station');
  await becomes({ cell: STATION });

  // Hour: buttons, slider and plot.
  await tap('next');
  await becomes({ hour: 1 });
  await tap('back');
  await becomes({ hour: 0 });
  assert.equal(await run('document.getElementById("back").disabled'), true);
  await run('document.getElementById("hour").focus()');
  await press('End');
  await becomes({ hour: 71 });
  assert.equal(await text('time'), hourLabel(anchor, 71));
  assert.equal(await run('document.getElementById("next").disabled'), true);
  await matches();
  await tap('plot', (56 + 624 * 40 / 71) / 690);
  await until('hour of the plot', async () => Math.abs((await shown()).hour - 40) <= 1);
  await matches();

  // Every layer is drawn, and the corners tell north from south and west from east.
  await run(`document.getElementById('ice').click()`);
  const ground = decode(await (await get('/releases/1/static')).arrayBuffer(), 2);
  const terrain = { height: ground.subarray(0, CELLS), glacier: ground.subarray(CELLS) };
  const corners = [0, SIDE - 1, CELLS - SIDE, CELLS - 1];
  const hour = 40;
  await run(`(() => { const range = document.getElementById('hour'); range.value = ${hour}; range.dispatchEvent(new Event('input')); })()`);
  await becomes({ hour });
  for (const layer of LAYERS) {
    await choose(layer.id);
    await becomes({ layer: layer.id });
    const planes = { ...terrain };
    for (const field of layer.fields) {
      planes[field] = decode(await (await get(`/releases/1/layers/${hour}/${field}`)).arrayBuffer());
    }
    const drawn = await run(`(() => {
      const context = new OffscreenCanvas(668, 668).getContext('2d', { willReadFrequently: true });
      context.drawImage(document.getElementById('map'), 0, 0);
      return [[0, 0], [664, 0], [0, 664], [664, 664]].map(([x, y]) => [...context.getImageData(x, y, 1, 1).data].slice(0, 3));
    })()`);
    corners.forEach((corner, i) => {
      const wanted = cellColor(layer, planes, corner);
      const hatch = [[138, 138, 138], [255, 255, 255]];
      if (wanted) assert.deepEqual(drawn[i], wanted, `${layer.id}, corner ${i}`);
      else assert.ok(hatch.some((stripe) => stripe.join() === drawn[i].join()), `${layer.id}, corner ${i}`);
    });
    assert.ok((await text('legend')).length > 0, layer.id);
    await fits();
    if (['wind', 'snowline', 'phase'].includes(layer.id)) await picture(`phone-${layer.id}`);
  }
  const heights = corners.map((corner) => cellColor(LAYERS.find(({ id }) => id === 'height'), terrain, corner).join());
  assert.equal(new Set(heights).size, 4, 'corners do not tell the sides of the map');

  await screen(1280, 800, false);
  await choose('wind');
  await becomes({ layer: 'wind' });
  await fits();
  await picture('desktop');
  await screen(360, 740, true);

  // A new release replaces the old one, the chosen hour stays.
  await ask('import 2');
  await look();
  await becomes({ seq: 2, hour, layer: 'wind', cell: STATION });
  assert.match(await text('banner'), /ДЕМО/);
  assert.equal(await run(`document.querySelectorAll('#banner button, #banner a').length`), 0);

  // Ages of the release. The warning about a stale one stays on the screen.
  const release = (sign) => until(sign, async () => sign.test(await text('release')));
  assert.match(await text('sources'), /Источники: synthetic.*0 ч назад/);
  await ask('advance 3');
  await run(`window.answer = window.fetch;
    window.fetch = (path, options) => path.includes('/point') ? new Promise(() => {}) : window.answer(path, options)`);
  await look();
  await release(/начинает устаревать.*возраст 3 ч/);
  await run('window.fetch = window.answer');
  await look();
  await becomes({ seq: 2 });
  await release(/начинает устаревать.*возраст 3 ч/);
  assert.equal(await run(`document.getElementById('warning').hidden`), true);
  await ask('advance 3');
  await look();
  await release(/устарел\..*возраст 6 ч/);
  assert.match(await text('warning'), /ПРОГНОЗ УСТАРЕЛ · ему 6 ч/);
  await run('scrollTo(0, document.body.scrollHeight)');
  assert.ok(await run(`(() => {
    const { top, bottom } = document.getElementById('warning').getBoundingClientRect();
    return top >= 0 && bottom <= innerHeight && bottom > top;
  })()`), 'the warning is not on the screen');
  await fits();
  await picture('stale');

  // Touching the page does not put off the next question about the status.
  const asks = () => seen.requests.filter((url) => url.endsWith('/status')).length;
  const sleep70 = `Date.now = ((real) => () => real() + 70_000)(Date.now)`;
  let before = asks();
  await run(sleep70);
  await tap('north');
  await until('question about the status', () => asks() > before, 5000);
  await until('confirmed status', async () => (await text('blocked')) === '');
  await tap('station');
  await becomes({ cell: STATION });

  // The device has slept and the node does not answer: nothing old stays on the screen.
  await run('window.answer = window.fetch; window.fetch = () => new Promise(() => {})');
  await run(sleep70 + ';' + sleep70);
  await blocked('Проверяем, не устарел');
  await run('window.fetch = window.answer');
  await look();
  await until('forecast after the sleep', async () => (await text('blocked')) === '');

  // Release of another kind: the banner follows the manifest.
  await run(`window.fetch = async (path, options) => {
    const answer = await window.answer(path, options);
    if (!/releases\\/\\d+$/.test(path)) return answer;
    return new Response(JSON.stringify({ ...await answer.json(), kind: 'shadow' }));
  }`);
  await run(sleep70 + ';' + sleep70);
  await until('banner of the shadow mode', async () => (await text('banner')).includes('ТЕНЕВОЙ'));
  await run('window.fetch = window.answer');
  await becomes({ seq: 2 });

  // A refused hour is not replaced by the previous one.
  await run(`window.fetch = async (path, options) => path.includes('/layers/')
    ? new Response('{"error":"release_damaged"}', { status: 503 }) : window.answer(path, options)`);
  await tap('next');
  await blocked('Узел не может отдать прогноз');
  await run('window.fetch = window.answer');
  await look();
  await until('forecast after the refusal', async () => (await text('blocked')) === '');

  // Reasons for no forecast. The refused requests are written to the console by Chrome itself.
  assert.deepEqual(seen.problems, []);
  await send('Network.emulateNetworkConditions', { offline: true, latency: 0, downloadThroughput: -1, uploadThroughput: -1 });
  await tap('next');
  await blocked('Нет связи');
  await send('Network.emulateNetworkConditions', { offline: false, latency: 0, downloadThroughput: -1, uploadThroughput: -1 });
  await look();
  await until('forecast after the break', async () => (await text('blocked')) === '');
  await ask('clock back');
  await look();
  await blocked('Часы узла недостоверны');
  await ask('clock forward');
  await look();
  await until('forecast after the clock', async () => (await text('blocked')) === '');
  await ask('expire');
  await tap('back');
  await blocked('Срок прогноза истёк');
  await fits();
  await picture('expired');

  const outside = seen.requests.filter((url) => !url.startsWith(`${origin}/`) && !url.startsWith('data:'));
  assert.deepEqual(outside, []);
});
