// Checks the map in a real Chrome.

import assert from 'node:assert/strict';

import './place.js';
import { CELLS, LAYERS, SIDE, STATION, cellColor, decode, describe, glance, hourLabel } from '../data.js';
import { CHARTS } from '../plots.js';
import { inChrome, unexpected } from './chrome.js';

await inChrome(async ({
  ask, becomes, blocked, boxOf, fits, frame, get, look, origin, picture, press, run, screen, seen, send, shown, step, tap,
  text, touch, until,
}) => {
  /** Main layers have buttons, the rest is in the list. */
  const choose = (layer) => run(`(() => {
    const button = document.querySelector('[data-layer=${layer}]');
    if (button) button.click();
    else {
      const list = document.getElementById('layer');
      list.value = '${layer}';
      list.dispatchEvent(new Event('change'));
    }
  })()`);
  /** Middle of a cell on the screen. */
  const cellAt = async (cell) => {
    const { x, y, width, height } = await frame();
    return [x + (cell % SIDE + 0.5) * width / SIDE, y + (Math.floor(cell / SIDE) + 0.5) * height / SIDE];
  };
  const still = () => until('map at rest', async () => {
    const places = [];
    for (let i = 0; i < 3; i += 1) {
      places.push(JSON.stringify(await frame()));
      await new Promise((done) => { setTimeout(done, 120); });
    }
    return new Set(places).size === 1;
  });

  /** An hour that has not been read ahead. */
  const jump = async (hour) => {
    await run(`(() => { const range = document.getElementById('hour'); range.value = ${hour}; range.dispatchEvent(new Event('input')); })()`);
  };
  const count = (part) => seen.requests.filter((url) => url.includes(part)).length;

  await blocked('Прогноза ещё нет');
  // The tab of departures brings its own files and asks for nothing else. Without it there is no trace of it.
  const start = seen.requests.map((url) => url.replace(origin, '').replace(/^(\/assets)\/[0-9a-f]{64}\//, '$1/'));
  const tab = ['/assets/departures.css', '/assets/departures.js', '/assets/summary.js'];
  const hasTab = await run(`Boolean(document.getElementById('tabs'))`);
  assert.equal(start.filter((url) => tab.includes(url)).length, hasTab ? 3 : 0);
  assert.deepEqual(start.filter((url) => !url.startsWith('data:') && !tab.includes(url)).sort(),
    ['/', ...['JetBrainsMono-Bold.woff2', 'JetBrainsMono-Regular.woff2', 'app.js', 'base.json', 'camera.js', 'data.js', 'leaflet.css', 'leaflet.js', 'map.js',
      'plots.js', 'relief.jpg', 'style.css', 'table.js', 'theme.js'].map((name) => `/assets/${name}`), '/map/v1/camera', '/map/v1/status']);
  // Nobody has allowed to show the frames here.
  assert.ok(await run('document.getElementById("camera").hidden'));
  await fits();
  await picture('empty');

  await ask('import 1');
  await look();
  await becomes({ seq: 1, hour: 0, layer: 't2', cell: STATION });
  await until('map', () => run('document.querySelectorAll("#weather, .name.hut").length > 1'));
  await still();
  await fits();
  assert.match(await text('banner'), /ДЕМО/);
  assert.match(await text('credits'), /Copernicus.*OpenStreetMap.*ODbL/);
  assert.match(await run('document.querySelector("#map").innerText'), /© участники OpenStreetMap/);
  assert.match(await text('release'), /Выпуск 1: свежий.*возраст 0 ч, впереди 72 ч с 1 янв\.?, 06:00\./);
  // The card itself tells its hour, nobody looks for it in the bar at the bottom.
  assert.ok((await text('moment')).endsWith(`, ${await text('time')}`));
  assert.equal(await run('document.getElementById("moment").checkVisibility()'), true);
  await picture('phone');
  const small = await run(`[...document.querySelectorAll('button, select, summary, input[type=range], #map a')]
    .filter((control) => control.checkVisibility() && (control.offsetWidth < 44 || control.offsetHeight < 44)).map((control) => control.outerHTML)`);
  assert.deepEqual(small, []);

  const { anchor } = await (await get('/releases/1')).json();
  const matches = async () => {
    const { seq, hour, cell } = await shown();
    const point = await (await get(`/releases/${seq}/point?col=${cell % SIDE}&row=${Math.floor(cell / SIDE)}&first=${hour}&count=1`)).json();
    const rows = await run(`[...document.querySelectorAll('#values div')].map((row) => [...row.children].map((part) => part.textContent))`);
    assert.deepEqual(rows, [...describe(point.series[0]), ['Доля ледника', `${point.ice_percent} %`]]);
    assert.ok((await text('ground')).includes(`Рельеф ${point.z_m} м`));
    const { t2, chill, range, tiles } = glance(point.series[0]);
    assert.deepEqual([await text('t2'), await text('chill'), await text('range')], [t2, chill, range]);
    const drawn = await run(`[...document.querySelectorAll('#tiles div')].map((tile) => tile.textContent.replace('↑ ', ''))`);
    assert.deepEqual(drawn, tiles.map((parts) => parts.join('')));
    const charts = await run(`[...document.querySelectorAll('.plot b')].map((value) => value.textContent)`);
    assert.deepEqual(charts, CHARTS.map(({ read }) => read(point.series[0])));
  };
  await matches();

  // Point: the touched cell is the chosen one, close up and after the map was moved as well.
  const touchCell = async (cell, slack = 0) => {
    await touch(...await cellAt(cell));
    await until(`cell ${cell}`, async () => {
      const now = (await shown()).cell;
      return Math.max(Math.abs(now % SIDE - cell % SIDE), Math.abs(Math.floor(now / SIDE) - Math.floor(cell / SIDE))) <= slack;
    });
  };
  await touchCell(40 * SIDE + 100, 1);
  await matches();

  // The map answers a touch at once, and the numbers of the point are pale until they have come.
  const ring = () => run(`(({ x, y }) => [x, y].join())(document.querySelector('.ring').getBoundingClientRect())`);
  const late = () => run(`document.getElementById('now').classList.contains('late')`);
  const [stood, chosen] = [await ring(), (await shown()).cell];
  await run(`window.answer = window.fetch;
    window.fetch = async (path, options) => {
      if (path.includes('/point')) await new Promise((done) => { window.release = done; });
      return window.answer(path, options);
    }`);
  await touch(...await cellAt(70 * SIDE + 130));
  await until('ring under the finger', async () => await ring() !== stood);
  assert.equal((await shown()).cell, chosen);
  assert.ok(await late());
  await run('window.fetch = window.answer; window.release()');
  await until('numbers of the point', async () => (await shown()).cell !== chosen);
  assert.ok(!await late());
  await matches();
  // Numbers stand on the map, and heights are not read until somebody wants to see them.
  assert.ok(await run(`document.querySelectorAll('.value').length`) > 3);
  assert.equal(count('/static'), 0);
  const { width: whole } = await frame();
  // From afar to near, one press is 0.75 of a doubling.
  for (let i = 0; i < 2; i += 1) {
    await run('document.querySelector(".leaflet-control-zoom-in").click()');
    await still();
  }
  const { width: near } = await frame();
  assert.ok(near > 2.5 * whole, `${whole} ${near}`);
  await fits();
  const middle = await boxOf('#map');
  const [x, y] = [middle.x + middle.width / 2, middle.y + middle.height / 2];
  const before = await frame();
  await touch(x, y, [-90, 70]);
  await still();
  const after = await frame();
  assert.ok(after.x < before.x - 40 && after.y > before.y + 30, 'the map does not follow the finger');
  const under = Math.floor((y - after.y) / after.height * SIDE) * SIDE + Math.floor((x - after.x) / after.width * SIDE);
  await touchCell(under - 3 * SIDE - 5);
  await touchCell(under + 4 * SIDE + 6);
  await matches();
  await picture('phone-near');
  // The picture changes the size of the window for a moment, the map takes it in.
  await new Promise((done) => { setTimeout(done, 500); });
  await still();

  // The background and the forecast have the same metres: the hut of OSM is in the cell of the station.
  await tap('station');
  await becomes({ cell: STATION });
  await still();
  await until('hut of OSM in its cell', async () => {
    const apart = await run(`(() => {
      const middle = (node) => { const { x, y, width, height } = node.getBoundingClientRect(); return [x + width / 2, y + height / 2]; };
      const hut = [...document.querySelectorAll('.name.hut')].find((name) => name.textContent.startsWith('Хижина Рацека'));
      if (!hut) return null;
      const [one, other] = [hut.querySelector('i'), document.querySelector('.ring')].map(middle);
      return Math.hypot(one[0] - other[0], one[1] - other[1]);
    })()`);
    return apart !== null && apart * 7050 / (await frame()).width < 45;
  });

  // Beyond the frame there is only the map.
  await run('document.querySelector(".leaflet-control-zoom-out").click()');
  await still();
  const box = await frame();
  await touch(box.x + box.width + 12, box.y + box.height / 2);
  await until('explanation', async () => /прогноза нет/.test(await text('pin')));
  assert.equal((await shown()).cell, STATION);
  await until('value again', async () => !/прогноза нет/.test(await text('pin')));

  let cell = STATION;
  for (const [right, down] of [[0, 1], [-1, 0], [0, -1], [1, 0]]) {
    await step(right, down);
    await becomes({ cell: cell += right + down * SIDE });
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
  const chart = await boxOf('.plot canvas');
  await touch(chart.x + 30 + (chart.width - 30) * 40.5 / 72, chart.y + chart.height / 2);
  await becomes({ hour: 40 });
  await matches();
  const strip = await boxOf('#hour');
  await touch(strip.x + strip.width * 50.5 / 72, strip.y + strip.height / 2);
  await becomes({ hour: 50 });
  assert.ok(Math.abs(await run(`document.querySelector('#scale .cursor').getBoundingClientRect().x`) - strip.x - strip.width * 50.5 / 72) < 2);

  // The numbers follow the hand at once, the node is asked only for the hours that are drawn.
  const planes = () => count('/layers/');
  // The neighbours are here already, so a step of an hour asks for nothing that is waited for.
  for (const near of [51, 49]) await until(`hour ${near} read ahead`, () => seen.requests.some((url) => url.endsWith(`/layers/${near}/t2`)));
  const read = planes();
  await run(`(() => {
    const range = document.getElementById('hour');
    for (let hour = 49; hour >= 20; hour -= 1) { range.value = hour; range.dispatchEvent(new Event('input')); }
  })()`);
  assert.equal(await text('time'), hourLabel(anchor, 20));
  await becomes({ hour: 20 });
  assert.ok(planes() - read <= 2, `${planes() - read} layers were read`);
  await matches();

  // The table holds the same numbers, and a touch in it chooses the hour.
  await tap('as-table');
  const column = (hour) => run(`[...document.querySelectorAll('td[data-hour="${hour}"]')].map((cell) => cell.textContent)`);
  const at20 = await (await get('/releases/1/point?col=59&row=51&first=20&count=1')).json();
  assert.equal((await column(20))[1], String(Math.round(at20.series[0].t2)).replace('-', '−'));
  await run(`document.querySelector('td[data-hour="22"]').click()`);
  await becomes({ hour: 22 });
  assert.equal(await run(`document.querySelectorAll('.chosen').length`), 6);
  await fits();
  await picture('phone-table');
  await tap('as-plots');
  await matches();

  // The theme is chosen by hand and stays.
  const theme = () => run('document.documentElement.dataset.theme');
  const first = await theme();
  await tap('theme');
  assert.notEqual(await theme(), first);
  await picture('phone-other-theme');
  await tap('theme');
  assert.equal(await theme(), first);

  // Every layer is drawn, and the corners tell north from south and west from east.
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
      const context = new OffscreenCanvas(940, 940).getContext('2d', { willReadFrequently: true });
      context.drawImage(document.getElementById('weather'), 0, 0);
      return [[0, 0], [939, 0], [0, 939], [939, 939]].map(([x, y]) => [...context.getImageData(x, y, 1, 1).data].slice(0, 3));
    })()`);
    corners.forEach((corner, i) => {
      const wanted = cellColor(layer, planes, corner);
      const hatch = [[138, 138, 138], [255, 255, 255]];
      if (wanted) assert.deepEqual(drawn[i], wanted, `${layer.id}, corner ${i}`);
      else assert.ok(hatch.some((stripe) => stripe.join() === drawn[i].join()), `${layer.id}, corner ${i}`);
    });
    assert.ok((await text('legend')).length > 0, layer.id);
    assert.equal((await text('note')).includes('Форма рельефа не учтена'), ['wind', 'gust', 'p_gust'].includes(layer.id), layer.id);
    const arrows = await run(`document.querySelectorAll('#map .value i').length`);
    assert.equal(arrows > 0, ['wind', 'gust'].includes(layer.id), `${layer.id}: ${arrows} arrows`);
    await fits();
    if (['wind', 'gust', 'snowline', 'phase'].includes(layer.id)) await picture(`phone-${layer.id}`);
  }
  const heights = corners.map((corner) => cellColor(LAYERS.find(({ id }) => id === 'height'), terrain, corner).join());
  assert.equal(new Set(heights).size, 4, 'corners do not tell the sides of the map');

  await choose('none');
  await becomes({ layer: 'none' });
  assert.equal(await text('pin'), '');
  assert.equal(await run(`document.getElementById('weather').getContext('2d').getImageData(300, 300, 1, 1).data[3]`), 0);

  // A gap is told as a gap everywhere, never as a zero.
  await run(`window.answer = window.fetch;
    window.fetch = async (path, options) => {
      const answer = await window.answer(path, options);
      if (!path.includes('/point')) return answer;
      const point = await answer.json();
      for (const field of Object.keys(point.series[${hour}])) if (field !== 'start') point.series[${hour}][field] = null;
      return new Response(JSON.stringify(point));
    }`);
  await step(1, 0);
  await becomes({ cell: STATION + 1, hour });
  assert.equal(await text('t2'), 'нет данных');
  await tap('as-table');
  assert.deepEqual(await column(hour), ['—', '—', '—', '—', '—']);
  await tap('as-plots');
  assert.doesNotMatch(await run(`document.getElementById('tiles').innerText + document.getElementById('plots').querySelector('b').innerText`), /\d/);
  assert.equal(await run(`[...document.querySelectorAll('.dot')].every((dot) => dot.hidden)`), true);
  await picture('phone-gap');
  await run('window.fetch = window.answer');
  await tap('station');
  await becomes({ cell: STATION });

  await screen(1280, 800, false);
  await choose('wind');
  await becomes({ layer: 'wind' });
  await fits();
  await picture('desktop');
  await screen(360, 740, true);

  // A new release replaces the old one, the chosen hour stays.
  // This one has the wind over the relief, and the page tells it by the manifest.
  assert.match(await text('note'), /Форма рельефа не учтена/);
  await run(`window.answer = window.fetch;
    window.fetch = async (path, options) => {
      const answer = await window.answer(path, options);
      if (!path.endsWith('/releases/2')) return answer;
      return new Response(JSON.stringify({ ...await answer.json(), wind: 'relief-0123456789ab' }));
    }`);
  await ask('import 2');
  await look();
  await becomes({ seq: 2, hour, layer: 'wind', cell: STATION });
  assert.match(await text('note'), /^Рельеф учтён только при сильном ветре на высоте.*затишью за хребтом не доверяйте/);
  await fits();
  await run('window.fetch = window.answer');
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
  const asked = asks();
  await run(sleep70);
  await step(0, -1);
  await until('question about the status', () => asks() > asked, 5000);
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
  await jump(60);
  await blocked('Узел не может отдать прогноз');
  await run('window.fetch = window.answer');
  await look();
  await until('forecast after the refusal', async () => (await text('blocked')) === '');

  // Reasons for no forecast. The refused requests are written to the console by Chrome itself.
  assert.deepEqual(unexpected(seen.problems), []);
  await send('Network.emulateNetworkConditions', { offline: true, latency: 0, downloadThroughput: -1, uploadThroughput: -1 });
  await jump(66);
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
  await jump(30);
  await blocked('Срок прогноза истёк');
  await fits();
  await picture('expired');

  // After the update to another area the open page is that of the earlier program.
  assert.equal(await run(`performance.getEntriesByType('navigation')[0].type`), 'navigate');
  await ask('another stream');
  await look();
  await until('page of the new program', () => run(`performance.getEntriesByType('navigation')[0].type === 'reload' && document.readyState === 'complete'`));
  await blocked('Прогноза ещё нет');

  const outside = seen.requests.filter((url) => !url.startsWith(`${origin}/`) && !url.startsWith('data:'));
  assert.deepEqual(outside, []);
});
