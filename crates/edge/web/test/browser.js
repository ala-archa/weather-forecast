// Checks the page in a real Chrome over its debugging protocol, without any packages.
// Started by the ignored test of crates/edge/tests/page.rs, which owns the process of the map:
// a line "do: <action>" in the output asks it for a change, a line in the input confirms it.

import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { createInterface } from 'node:readline';
import { setTimeout as sleep } from 'node:timers/promises';

import { CELLS, LAYERS, SIDE, STATION, cellColor, decode, describe, hourLabel } from '../data.js';

const [origin, chrome, out] = process.argv.slice(2);
const answers = createInterface({ input: process.stdin })[Symbol.asyncIterator]();
const ask = async (action) => {
  console.log(`do: ${action}`);
  await answers.next();
};

const profile = mkdtempSync(join(out, 'profile-'));
// The page is our own and there is no network, Chrome cannot nest its sandbox here.
const browser = spawn(chrome, [
  '--headless=new', '--no-sandbox', '--no-first-run', '--disable-background-networking', '--disable-gpu',
  '--remote-debugging-port=0', `--user-data-dir=${profile}`, 'about:blank',
], { stdio: 'ignore' });

async function until(what, check, limit = 20_000) {
  const end = Date.now() + limit;
  while (Date.now() < end) {
    const found = await check();
    if (found) return found;
    await sleep(50);
  }
  throw new Error(`no ${what}`);
}

async function connect() {
  const file = join(profile, 'DevToolsActivePort');
  const [port] = await until('port of Chrome', () => {
    const lines = existsSync(file) ? readFileSync(file, 'utf8').split('\n') : [];
    return lines.length > 1 && lines;
  });
  const [page] = (await (await fetch(`http://127.0.0.1:${port}/json/list`)).json()).filter((tab) => tab.type === 'page');
  const socket = new WebSocket(page.webSocketDebuggerUrl);
  await new Promise((done, failed) => Object.assign(socket, { onopen: done, onerror: failed }));
  const waiting = new Map();
  const seen = { requests: [], problems: [] };
  socket.onmessage = ({ data }) => {
    const { id, method, params, result, error } = JSON.parse(data);
    if (id) {
      waiting.get(id)(error ? Promise.reject(new Error(error.message)) : result);
      waiting.delete(id);
    }
    if (method === 'Network.requestWillBeSent') seen.requests.push(params.request.url);
    if (method === 'Runtime.exceptionThrown') seen.problems.push(params.exceptionDetails.exception?.description);
    if (method === 'Log.entryAdded') seen.problems.push(params.entry.text);
    if (method === 'Runtime.consoleAPICalled') seen.problems.push(JSON.stringify(params.args));
  };
  let last = 0;
  const send = (method, params = {}) => new Promise((done) => {
    waiting.set(++last, done);
    socket.send(JSON.stringify({ id: last, method, params }));
  });
  return { send, seen };
}

async function main() {
  const { send, seen } = await connect();
  const run = async (expression) => {
    const { result, exceptionDetails } = await send('Runtime.evaluate', { expression, returnByValue: true, awaitPromise: true });
    if (exceptionDetails) throw new Error(exceptionDetails.exception?.description ?? exceptionDetails.text);
    return result.value;
  };
  const text = (id) => run(`document.getElementById('${id}').textContent`);
  const get = async (path) => {
    const answer = await fetch(`${origin}/map/v1${path}`);
    assert.equal(answer.status, 200, path);
    return answer;
  };
  /** What is on the screen: number of the release, hour, layer and cell. */
  const shown = async () => {
    const [seq, hour, layer, cell] = (await run('document.body.dataset.shown ?? ""')).split(' ');
    return { seq: Number(seq), hour: Number(hour), layer, cell: Number(cell) };
  };
  const becomes = (wanted) => until(JSON.stringify(wanted), async () => {
    const now = await shown();
    return Object.entries(wanted).every(([key, value]) => now[key] === value);
  });
  const boxOf = (id) => run(`(() => {
    document.getElementById('${id}').scrollIntoView({ block: 'center' });
    const { x, y, width, height } = document.getElementById('${id}').getBoundingClientRect();
    return { x, y, width, height };
  })()`);
  /** Real touch at a part of the element. */
  const tap = async (id, across = 0.5, down = 0.5) => {
    const box = await boxOf(id);
    const touchPoints = [{ x: box.x + box.width * across, y: box.y + box.height * down }];
    await send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints });
    await send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
  };
  const press = async (key, modifiers = 0) => {
    const code = { ArrowLeft: 37, ArrowUp: 38, ArrowRight: 39, ArrowDown: 40, Home: 36, End: 35 }[key];
    const event = { key, code: key, windowsVirtualKeyCode: code, modifiers };
    await send('Input.dispatchKeyEvent', { type: 'rawKeyDown', ...event });
    await send('Input.dispatchKeyEvent', { type: 'keyUp', ...event });
  };
  const choose = (layer) => run(`(() => {
    const list = document.getElementById('layer');
    list.value = ${LAYERS.findIndex(({ id }) => id === layer)};
    list.dispatchEvent(new Event('change'));
  })()`);
  const look = () => run('document.dispatchEvent(new Event("visibilitychange"))');
  const picture = async (name) => {
    const { data } = await send('Page.captureScreenshot', { format: 'png', captureBeyondViewport: true });
    writeFileSync(join(out, `${name}.png`), Buffer.from(data, 'base64'));
  };
  const screen = (width, height, mobile) => send('Emulation.setDeviceMetricsOverride',
    { width, height, mobile, deviceScaleFactor: mobile ? 2 : 1 });
  const fits = async () => assert.ok(await run('document.documentElement.scrollWidth <= innerWidth'), 'scrolls sideways');
  const blocked = async (sign) => {
    await until(sign, async () => (await text('blocked')).includes(sign));
    assert.deepEqual(await run(`['forecast', 'blocked'].map((id) => document.getElementById(id).offsetHeight > 0)`), [false, true]);
    assert.equal(await text('release'), '');
  };

  await Promise.all(['Page', 'Runtime', 'Network', 'Log'].map((domain) => send(`${domain}.enable`)));
  await screen(360, 740, true);
  await send('Emulation.setTouchEmulationEnabled', { enabled: true });
  await send('Page.navigate', { url: origin });
  await until('page', () => run(`location.origin === '${origin}' && document.readyState === 'complete'`));

  await blocked('Прогноза ещё нет');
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
    .filter((control) => control.offsetWidth < 44 || control.offsetHeight < 44).map((control) => control.id)`);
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
}

try {
  await main();
  console.log('page is fine');
} catch (error) {
  console.error(error);
  process.exitCode = 1;
} finally {
  const closed = new Promise((done) => { browser.once('exit', done); });
  browser.kill();
  await closed;
  // Processes of Chrome outlive the main one for a moment and still write to the profile.
  await until('removal of the profile', () => {
    try {
      rmSync(profile, { recursive: true, force: true });
      return true;
    } catch {
      return false;
    }
  });
  process.stdin.destroy();
}
