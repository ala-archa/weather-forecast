// The camera in a real Chrome: a phone with a frame, without a forecast, and then all of them grow old.

import assert from 'node:assert/strict';
import { inChrome } from './chrome.js';

await inChrome(async ({ ask, becomes, blocked, fits, look, origin, picture, run, screen, seen, text, until }) => {
  const visible = (id) => run(`document.getElementById('${id}').checkVisibility()`);
  const after = () => run('document.getElementById("camera").previousElementSibling.id');
  const loaded = () => until('picture', () => run(`(() => {
    const picture = document.getElementById('picture');
    return picture.complete && picture.naturalWidth === 64;
  })()`));

  await blocked('Прогноза ещё нет');
  await until('camera', () => visible('camera'));
  assert.equal(await text('taken'), 'Свежего кадра нет.');
  assert.ok(!await visible('shot'));

  // It is seen without a forecast as well.
  await ask('frame');
  await look();
  await until('frame', () => visible('shot'));
  await loaded();
  assert.match(await text('taken'), /^Снято 1 янв\.?, 06:00, \d+ мин назад$/);
  assert.equal(await after(), 'blocked');
  await fits();
  await picture('camera-alone');

  await ask('import 1');
  await look();
  await becomes({ seq: 1 });
  await until('place', async () => await after() === 'now');
  assert.ok(await visible('camera'));
  await fits();
  await picture('camera-phone');
  await screen(1360, 900, false);
  await fits();
  await picture('camera-wide');
  await screen(360, 740, true);

  // The camera is silent, then works again.
  await ask('advance half');
  await look();
  await until('late', async () => /^Камера не обновляется\. Снято .*, 3\d мин назад$/.test(await text('taken')));
  await ask('frame of the night');
  await look();
  await until('new frame', async () => /^Снято 1 янв\.?, 06:30, \d+ мин назад$/.test(await text('taken')));
  await loaded();
  const asked = seen.requests.filter((url) => url.includes('/camera/')).map((url) => url.replace(origin, ''));
  assert.equal(new Set(asked).size, 2);

  // A node that does not answer leaves the frame, and that grows old by itself.
  await run('window.answer = window.fetch; window.fetch = () => Promise.reject(new Error("no link"))');
  await run('window.now = Date.now; Date.now = () => window.now() + 6 * 3600_000 + 60_000');
  await until('old', async () => await text('taken') === 'Свежего кадра нет.');
  assert.ok(!await visible('shot'));
  assert.deepEqual(seen.problems, []);
});
