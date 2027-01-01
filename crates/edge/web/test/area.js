// Another area in a real Chrome: its names, its time and its station, without a background and with one.
// The settings are made by another_place() of crates/edge/tests/common/map.rs.

import assert from 'node:assert/strict';

import { inChrome } from './chrome.js';

await inChrome(async ({ ask, becomes, blocked, fits, get, look, origin, picture, run, screen, seen, send, tap, text, until }) => {
  const place = await (await get('/place')).json();
  const station = place.station.row * place.grid.cols + place.station.col;
  const first = () => until('hours', () => run('document.body?.dataset.shown && document.getElementById("time").textContent'));
  /** All that can be read on the page, hidden parts too. */
  const words = () => run(`document.title + document.documentElement.textContent
    + [...document.querySelectorAll('*')].flatMap((node) => [...node.attributes].map(({ value }) => value)).join(' ')`);

  assert.deepEqual([place.station.row, place.station.col].map((index) => index > 0), [true, true]);
  assert.notEqual(station, 51 * 235 + 59);
  await blocked('Прогноза ещё нет');
  await ask('import 1');
  await look();
  await becomes({ seq: 1, hour: 0, cell: station });
  assert.equal(await run('document.title'), 'Валь & <b>Д’Эрен · прогноз');
  assert.equal(await text('place'), 'Приют </script>');
  assert.match(await text('ground'), /, станция 2928 м$/);
  // The release begins at midnight of UTC, an hour less than in Zurich in winter.
  assert.match(await text('time'), /01:00$/);
  assert.match(await text('release'), /с 1 янв\.?, 01:00\./);

  // Without a background there are the forecast, its frame and the station.
  await until('station on the map', () => run('document.querySelectorAll(".name.hut").length === 1'));
  assert.match(await run('document.querySelector(".name.hut").textContent'), /^Приют <\/script>2928$/);
  const map = await run('document.querySelector("#map").innerText');
  assert.match(map, /Подложки для этого района нет/);
  assert.doesNotMatch(map, /OpenStreetMap/);
  const apart = await run(`(() => {
    const [sign, ring] = ['.name.hut i', '.ring'].map((one) => {
      const { x, y, width, height } = document.querySelector(one).getBoundingClientRect();
      return [x + width / 2, y + height / 2];
    });
    return Math.hypot(sign[0] - ring[0], sign[1] - ring[1]);
  })()`);
  assert.ok(apart < 2, `${apart} pixels`);
  await fits();
  await picture('area-blank-phone');
  await tap('map');
  await until('another cell', async () => await text('place') === 'Точка на карте');
  await tap('station');
  await becomes({ cell: station });
  await screen(1280, 900, false);
  await fits();
  await picture('area-blank-wide');
  await screen(360, 740, true);
  assert.doesNotMatch(await words(), /Ала-Арч|Ala-Archa|Рацек|Бишкек|Bishkek|3370/);

  // A browser without the rules of this zone must not pass UTC off as the local time.
  const { identifier } = await send('Page.addScriptToEvaluateOnNewDocument', { source: `Intl.DateTimeFormat = new Proxy(Intl.DateTimeFormat, {
    construct(made, args) {
      if (args[1]?.timeZone === 'Europe/Zurich') throw new RangeError('unknown zone');
      return new made(...args);
    },
  })` });
  const reload = async () => {
    await run('delete document.body.dataset.shown');
    await send('Page.reload');
    return first();
  };
  assert.match(await reload(), /00:00$/);
  assert.match(await text('banner'), /НЕ ЗНАЕТ ЧАСОВОЙ ПОЯС Europe\/Zurich.*UTC/);
  await fits();
  await picture('area-no-zone');
  await send('Page.removeScriptToEvaluateOnNewDocument', { identifier });

  await ask('background');
  assert.match(await reload(), /01:00$/);
  assert.doesNotMatch(await text('banner'), /ПОЯС/);
  await until('names of the background', () => run('document.querySelectorAll(".name").length > 3'));
  assert.match(await run('document.querySelector("#map").innerText'), /© участники OpenStreetMap/);
  await until('relief', () => run(`document.querySelector('.leaflet-relief-pane img')?.naturalWidth > 0`));
  await picture('area-background');

  assert.deepEqual(seen.problems.filter((one) => !/Failed to load resource/.test(one)), []);
  assert.deepEqual(seen.requests.filter((url) => !url.startsWith(`${origin}/`) && !url.startsWith('data:')), []);
});
