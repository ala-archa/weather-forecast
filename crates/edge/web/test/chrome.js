// A real Chrome driven over its debugging protocol, without any packages.
// The scripts are started by the ignored tests of crates/edge/tests/page.rs, which own the process
// of the map: a line "do: <action>" in the output asks it for a change, a line in the input confirms it.

import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { createInterface } from 'node:readline';
import { setTimeout as sleep } from 'node:timers/promises';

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

/**
 * Problems besides the answers to a page that the clock of the node has overtaken: it has read the
 * status, and the hour it asks for is over already. The page reads the status again then. Chrome
 * writes down every such answer, and there are only a few unless the page is wrong.
 */
export function unexpected(problems) {
  const isMoved = (text) => /^Failed to load resource: .* status of (410|422|503) /.test(text);
  assert.ok(problems.filter(isMoved).length <= 4, problems.join('\n'));
  return problems.filter((text) => !isMoved(text));
}

async function open() {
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
    const [seq, hour, layer, cell] = (await run('document.body?.dataset.shown ?? ""')).split(' ');
    return { seq: Number(seq), hour: Number(hour), layer, cell: Number(cell) };
  };
  const becomes = (wanted) => until(JSON.stringify(wanted), async () => {
    const now = await shown();
    return Object.entries(wanted).every(([key, value]) => now[key] === value);
  });
  /** Place of an element on the screen. The one that is scrolled to may be another, around it. */
  const boxOf = (selector, around = selector) => run(`(() => {
    document.querySelector('${around}').scrollIntoView({ block: 'center' });
    const { x, y, width, height } = document.querySelector('${selector}').getBoundingClientRect();
    return { x, y, width, height };
  })()`);
  /** Real touch at a place of the screen, it may be led to another place. */
  const touch = async (x, y, [right, down] = [0, 0]) => {
    await send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ x, y }] });
    for (let i = 1; i <= 8 && (right || down); i += 1) {
      await send('Input.dispatchTouchEvent', { type: 'touchMove', touchPoints: [{ x: x + right * i / 8, y: y + down * i / 8 }] });
    }
    await send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
  };
  /** Real touch at a part of the element. */
  const tap = async (id, across = 0.5, down = 0.5) => {
    const box = await boxOf(`#${id}`);
    await touch(box.x + box.width * across, box.y + box.height * down);
  };
  /** The place of the forecast on the screen, whatever the zoom is. */
  const frame = () => boxOf('#weather', '#map');
  /** Moves the point by keys, as many cells to the right and down. */
  const step = async (right, down) => {
    await run('document.getElementById("map").focus()');
    for (let i = 0; i < Math.abs(right); i += 1) await press(right > 0 ? 'ArrowRight' : 'ArrowLeft');
    for (let i = 0; i < Math.abs(down); i += 1) await press(down > 0 ? 'ArrowDown' : 'ArrowUp');
  };
  const press = async (key, modifiers = 0) => {
    const code = { ArrowLeft: 37, ArrowUp: 38, ArrowRight: 39, ArrowDown: 40, Home: 36, End: 35 }[key];
    const event = { key, code: key, windowsVirtualKeyCode: code, modifiers };
    await send('Input.dispatchKeyEvent', { type: 'rawKeyDown', ...event });
    await send('Input.dispatchKeyEvent', { type: 'keyUp', ...event });
  };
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
  return {
    ask, becomes, blocked, boxOf, fits, frame, get, look, origin, picture, press, run, screen, seen, send, shown, step, tap,
    text, touch, until,
  };
}

/** Opens the page on a phone, does what the script says and closes the browser. */
export async function inChrome(main) {
  try {
    await main(await open());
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
}
