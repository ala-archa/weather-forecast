const N = 167, UNKNOWN = 1, BACK = 2, CUT = 4;
const $ = (id) => document.getElementById(id);
const NAMES = { height: 'Сейчас: только высота', mass: 'Прежняя массовая схема', pilot: 'Пилот: новый расчёт, сетка 240 м', cop60: 'Новый расчёт, GLO-30, сетка 60 м', cop40: 'Новый расчёт, GLO-30, сетка 40 м',
  gridDiff: 'Разница: сетка 40 м минус 60 м' };
const DIFF = { gridDiff: ['cop40', 'cop60'] };
const WINDS = ['С', 'ССВ', 'СВ', 'ВСВ', 'В', 'ВЮВ', 'ЮВ', 'ЮЮВ', 'Ю', 'ЮЮЗ', 'ЮЗ', 'ЗЮЗ', 'З', 'ЗСЗ', 'СЗ', 'ССЗ'];
const fmt = (v, d = 2) => v.toFixed(d).replace('.', ',').replace('-', '−');
const bytes = (s) => Uint8Array.from(atob(s), (c) => c.charCodeAt(0)).buffer;
const hex = (h) => [1, 3, 5].map((i) => parseInt(h.slice(i, i + 2), 16));
const ramp = (stops) => (s) => { const t = Math.min(Math.max(s, 0), 1) * (stops.length - 1), i = Math.min(Math.floor(t), stops.length - 2); return stops[i].map((a, c) => a + (stops[i + 1][c] - a) * (t - i)); };
const elevation = ramp(['#6f8f63', '#b9ab7c', '#c9c2b4', '#f4f4f4'].map(hex));
const diverging = ramp(['#0e3d7e', '#257de0', '#9dc8f7', '#efefef', '#f6b3b0', '#dc3c3d', '#7d1516'].map(hex));
const magnitude = ramp(['#cce3fd', '#84b9f3', '#338ced', '#1b64be', '#0e3d7e'].map(hex));
const state = { dir: null, speed: 10, what: 'factor', rough: false, third: 'pilot', cell: [17, 25] };
let meta, relief; const cache = new Map(), dark = matchMedia('(prefers-color-scheme: dark)');

function decoded(one) { const w = new Int16Array(bytes(one.wind)); return { u: w.subarray(0, N * N), v: w.subarray(N * N), marks: new Uint8Array(bytes(one.marks)), spread: one.spread && new Uint8Array(bytes(one.spread)) }; }
function load(d) {
  if (!cache.has(d)) cache.set(d, fetch(`data/d${String(d).padStart(3, '0')}.json`).then((r) => r.json()).then((j) => Object.fromEntries(Object.entries(j).map(([k, v]) => [k, decoded(v)]))));
  return cache.get(d);
}
const OK = ['settled', 'sways'], fact = (d) => meta.ready[d]?.pilot, NOT = 'Не установился, это не ответ';
// The mean of a calculation without an answer is shown only when it is asked for.
const pilotOf = (all) => all.pilot ?? (state.rough ? all.rough : undefined);
const factor = (f, i) => Math.hypot(f.u[i], f.v[i]) / 1000;
function shade(z) {
  const s = new Float32Array(N * N);
  for (let r = 0; r < N; r++) for (let c = 0; c < N; c++) {
    const e = z[r * N + Math.min(c + 1, N - 1)], w = z[r * N + Math.max(c - 1, 0)], n = z[Math.max(r - 1, 0) * N + c], so = z[Math.min(r + 1, N - 1) * N + c];
    const gx = (e - w) / 60, gy = (n - so) / 60, l = Math.hypot(gx, gy, 1);
    s[r * N + c] = Math.max((gx * 0.5 - gy * 0.5 + 0.707) / l, 0);
  }
  return s;
}
function scale() {
  if (state.what === 'speed') { const top = state.speed * 2; return { color: (v) => magnitude(v / top), ticks: [0, .25, .5, .75, 1].map((s) => `${fmt(top * s, 1)}${s === 1 ? '+ м/с' : ''}`), css: magnitude }; }
  return { color: (v) => diverging(v <= 1 ? v / 2 : .5 + Math.min((v - 1) / 2, .5)), ticks: ['0', '0,5', '1 как на ровном', '1,5', '2 и больше'], css: diverging };
}
function draw(canvas, name, all) {
  const px = 5, size = N * px, g = canvas.getContext('2d'); canvas.width = canvas.height = size;
  const diff = DIFF[name], f = name === 'pilot' ? pilotOf(all) : all[diff ? diff[0] : name], other = diff && all[diff[1]], hill = name === 'pilot' ? relief.seenLight : relief.light, result = meta.ready[state.dir][diff ? diff[0] : name]?.result;
  g.fillStyle = dark.matches ? '#191919' : '#fff'; g.fillRect(0, 0, size, size);
  if (!f || (diff && !other)) { g.fillStyle = '#888'; g.font = '28px system-ui'; g.textAlign = 'center'; g.fillText(result === 'running' ? 'ещё считается' : result ? 'расчёт не установился, ответа нет' : 'ещё не посчитано', size / 2, size / 2); return; }
  const picture = new ImageData(N, N), { color } = scale();
  for (let i = 0; i < N * N; i++) {
    const v = diff ? factor(f, i) - factor(other, i) : factor(f, i);
    const rgb = diff ? diverging(.5 + v / 2) : color(state.what === 'speed' ? v * state.speed : v), light = .45 + .75 * hill[i];
    rgb.forEach((c, k) => { picture.data[i * 4 + k] = Math.min(c * light, 255); }); picture.data[i * 4 + 3] = 255;
  }
  const small = new OffscreenCanvas(N, N); small.getContext('2d').putImageData(picture, 0, 0);
  g.imageSmoothingEnabled = false; g.drawImage(small, 0, 0, size, size);
  const hatch = (bit, ink, slope) => { g.strokeStyle = ink; g.lineWidth = 1.2; g.beginPath(); for (let r = 0; r < N; r++) for (let c = 0; c < N; c++) if ((f.marks[r * N + c] & bit) && (((r + slope * c) % 3) + 3) % 3 === 0) {
    const x = c * px, y = r * px; if (slope > 0) { g.moveTo(x, y + px); g.lineTo(x + px, y); } else { g.moveTo(x, y); g.lineTo(x + px, y + px); } } g.stroke(); };
  hatch(BACK, '#000', 1); hatch(UNKNOWN, '#fff', -1);
  g.fillStyle = 'rgba(0,0,0,.55)'; for (let i = 0; i < N * N; i++) if (name !== 'pilot' && (f.marks[i] & CUT) && (i % N + Math.floor(i / N)) % 4 === 0) g.fillRect((i % N) * px + 2, Math.floor(i / N) * px + 2, 2, 2);
  if (!diff) {
    g.strokeStyle = '#111'; g.fillStyle = '#111'; g.lineWidth = 1.8;
    for (let r = 6; r < N; r += 11) for (let c = 6; c < N; c += 11) {
      const i = r * N + c, k = 20 / 1000, x = (c + .5) * px, y = (r + .5) * px, dx = Math.max(Math.min(f.u[i] * k, 48), -48), dy = Math.max(Math.min(-f.v[i] * k, 48), -48), a = Math.atan2(dy, dx), h = 7;
      g.beginPath(); g.moveTo(x, y); g.lineTo(x + dx, y + dy); g.stroke(); g.beginPath(); g.moveTo(x + dx, y + dy);
      g.lineTo(x + dx - h * Math.cos(a - .45), y + dy - h * Math.sin(a - .45)); g.lineTo(x + dx - h * Math.cos(a + .45), y + dy - h * Math.sin(a + .45)); g.fill();
    }
  }
  labels(g, px, size);
  if (name === 'pilot' && !all.pilot) { g.fillStyle = 'rgba(255,255,255,.9)'; g.fillRect(0, size - 44, size, 44); g.fillStyle = '#b3191c'; g.font = 'bold 26px system-ui'; g.textAlign = 'center'; g.fillText(NOT, size / 2, size - 14); }
}
function labels(g, px, size) {
  const taken = []; g.textAlign = 'left'; const rank = { hut: 0, peak: 1, pass: 2, camp: 3, fall: 4 };
  const ordered = [...meta.points].sort((a, b) => (b[1] === 'Хижина Рацека') - (a[1] === 'Хижина Рацека') || rank[a[0]] - rank[b[0]] || (b[2] ?? 0) - (a[2] ?? 0));
  for (const [kind, label, , col, row] of ordered) {
    const x = col * px, y = row * px; g.font = `${kind === 'hut' ? 'bold ' : ''}17px system-ui`; const w = g.measureText(label).width;
    const left = x + w + 18 > size ? x - w - 14 : x + 13, box = [left - 3, y - 14, left + w + 3, y + 9];
    if (taken.some((b) => box[0] < b[2] && box[2] > b[0] && box[1] < b[3] && box[3] > b[1])) continue; taken.push(box);
    g.strokeStyle = '#fff'; g.lineWidth = 4; g.fillStyle = '#111'; g.beginPath();
    if (kind === 'peak') { g.moveTo(x, y - 6); g.lineTo(x + 6, y + 5); g.lineTo(x - 6, y + 5); g.closePath(); } else if (kind === 'pass') { g.moveTo(x - 6, y - 5); g.quadraticCurveTo(x, y + 8, x + 6, y - 5); } else g.rect(x - 5, y - 5, 10, 10);
    g.stroke(); if (kind === 'pass') { g.strokeStyle = '#111'; g.lineWidth = 2; g.stroke(); } else g.fill();
    g.strokeStyle = '#fff'; g.lineWidth = 4; g.strokeText(label, left, y + 6); g.fillText(label, left, y + 6);
  }
  const [r, c] = state.cell; g.strokeStyle = '#fff'; g.lineWidth = 5; g.strokeRect(c * px - 6, r * px - 6, px + 12, px + 12); g.strokeStyle = '#111'; g.lineWidth = 2; g.strokeRect(c * px - 6, r * px - 6, px + 12, px + 12);
}
// Terrain: of the product, of the mesh of the calculation, and how far apart they are.
function terrain(canvas, kind) {
  const px = 5, size = N * px, g = canvas.getContext('2d'), picture = new ImageData(N, N); canvas.width = canvas.height = size;
  const z = kind === 'seen' ? relief.seen : relief.heights, hill = kind === 'seen' ? relief.seenLight : relief.light;
  for (let i = 0; i < N * N; i++) {
    const gap = relief.seen[i] - relief.heights[i], rgb = kind === 'gap' ? diverging(.5 + gap / 300) : elevation((z[i] - 2900) / 1700), light = .45 + .75 * hill[i];
    rgb.forEach((c, k) => { picture.data[i * 4 + k] = Math.min(c * light, 255); }); picture.data[i * 4 + 3] = 255;
  }
  const small = new OffscreenCanvas(N, N); small.getContext('2d').putImageData(picture, 0, 0); g.imageSmoothingEnabled = false; g.drawImage(small, 0, 0, size, size); labels(g, px, size);
}
const HILLS = [['own', 'Рельеф GLO-30, шаг 30 м', 'Каким его знает карта'], ['seen', 'Рельеф на сетке 240 м', 'Каким его видит расчёт'], ['gap', 'На сколько расчёт ошибается в высоте', 'Синее срезано, красное засыпано, густое — от 150 м']];
const ready = () => Object.keys(meta.ready).map(Number).sort((a, b) => a - b);
const point = () => state.cell[0] * N + state.cell[1];
async function around() {
  const list = ready(), fields = await Promise.all(list.map(load)), i = point(), canvas = $('around'), g = canvas.getContext('2d'), css = getComputedStyle(document.documentElement);
  const W = canvas.width, H = canvas.height, L = 50, B = 34, T = 14, rows = [['height', '--s1'], ['mass', '--s2'], ['pilot', '--s3']];
  const values = rows.map(([name]) => list.map((d, k) => { const f = name === 'pilot' ? pilotOf(fields[k]) : fields[k][name]; return f ? factor(f, i) : null; })), top = Math.max(2, ...values.flat().filter((v) => v !== null)) * 1.08;
  const X = (d) => L + 18 + (W - L - 50) * d / 360, Y = (v) => T + (H - T - B) * (1 - v / top);
  g.clearRect(0, 0, W, H); g.font = '15px system-ui'; g.fillStyle = css.getPropertyValue('--soft'); g.strokeStyle = css.getPropertyValue('--line'); g.lineWidth = 1;
  for (let v = 0; v <= top; v += top > 4 ? 1 : .5) { g.beginPath(); g.moveTo(L, Y(v)); g.lineTo(W - 14, Y(v)); g.stroke(); g.textAlign = 'right'; g.fillText(fmt(v, 1), L - 8, Y(v) + 5); }
  g.textAlign = 'center'; for (let d = 0; d <= 360; d += 45) g.fillText(WINDS[(d / 22.5) % 16], X(d), H - 10);
  g.beginPath(); g.moveTo(X(state.dir), T); g.lineTo(X(state.dir), H - B); g.stroke();
  rows.forEach(([name, ink], k) => { g.strokeStyle = g.fillStyle = css.getPropertyValue(ink);
    list.forEach((d, n) => { const v = values[k][n]; if (v !== null) { g.beginPath(); g.arc(X(d) + (k - 1) * 9, Y(v), 5, 0, 7); g.lineWidth = 2; if (name === 'pilot' && !fields[n].pilot) g.stroke(); else g.fill(); } }); });
  $('aroundKey').innerHTML = rows.map(([name, ink]) => `<span class="key" style="background:var(${ink})"></span>${NAMES[name]} &nbsp; `).join('');
  $('aroundNote').textContent = `Направлений с ответом: ${fields.filter((f) => f.pilot).length} из 12. Между ними ничего не считалось, поэтому точки не соединены.${state.rough ? ' Пустой кружок: расчёт не установился, это не ответ.' : ''}`;
}
async function render() {
  const all = await load(state.dir), names = ['height', 'mass', state.third];
  for (const b of $('dirs').children) b.setAttribute('aria-pressed', +b.dataset.d === state.dir);
  for (const b of $('what').children) b.setAttribute('aria-pressed', b.dataset.w === state.what);
  $('speedOut').textContent = `${state.speed} м/с`;
  [...$('maps').children].forEach((box, k) => { box.querySelector('h2').textContent = NAMES[names[k]]; const f = meta.ready[state.dir][names[k]];
    box.querySelector('.soft').textContent = f && !OK.includes(f.result) ? (state.rough && all.rough ? `${NOT}. Среднее записей с ${meta.ready[state.dir].rough.from} по ${meta.ready[state.dir].rough.to} шаг` : f.result === 'running' ? 'Ещё считается' : 'Не установился, ответа нет') : f ? (f.result === 'settled' ? 'Расчёт сошёлся' : 'Расчёт колеблется') + `, ${f.steps} шагов` : k === 0 ? 'Подобие нынешней карты: сильнее с высотой, направление одно' : k === 1 ? 'Не прошла проверку' : ''; draw(box.querySelector('canvas'), names[k], all); });
  const s = scale(); $('bar').style.background = `linear-gradient(90deg,${Array.from({ length: 21 }, (_, k) => `rgb(${s.css(k / 20).map(Math.round)})`)})`;
  $('ticks').innerHTML = s.ticks.map((t) => `<span>${t}</span>`).join('');
  $('legend').textContent = (DIFF[state.third] ? 'На карте разницы середина шкалы — одинаково, края — на 1 слабее или сильнее. ' : '') + 'Чёрная штриховка: срыв, у земли дует навстречу. Белая: расчёт не установился, записи расходятся больше чем на 0,15.';
  const i = point(), near = meta.points.map((p) => [Math.hypot(p[3] - state.cell[1] - .5, p[4] - state.cell[0] - .5) * 30, p[1]]).sort((a, b) => a[0] - b[0])[0];
  $('placeTitle').textContent = `${near[0] < 90 ? near[1] : `${Math.round(near[0] / 10) * 10} м от «${near[1]}»`}, ${relief.heights[i]} м, на сетке 240 м ${relief.seen[i]} м`;
  $('place').innerHTML = '<tr><th>Способ<th>Коэффициент<th>Ветер<th>Дует с' + ['height', 'mass', 'pilot', 'cop60', 'cop40'].filter((n) => all[n]).map((n) => { const f = all[n], v = factor(f, i), from = (Math.atan2(-f.u[i], -f.v[i]) * 180 / Math.PI + 360) % 360, m = f.marks[i];
    return `<tr><td>${NAMES[n]}<td>${m & UNKNOWN ? 'неизвестен' : fmt(v)}<td>${m & UNKNOWN ? '—' : `${fmt(v * state.speed, 1)} м/с`}<td>${WINDS[Math.round(from / 22.5) % 16]}${m & BACK ? ', срыв' : ''}`; }).join('') + (all.pilot ? '' : state.rough && all.rough ? `<tr><td>${NAMES.pilot}. <b>${NOT}</b><td>${fmt(factor(all.rough, i))}, размах ${fmt(all.rough.spread[i] / 100)}<td>${fmt(factor(all.rough, i) * state.speed, 1)} м/с<td>` : `<tr><td>${NAMES.pilot}<td colspan="3">${fact(state.dir)?.result === 'running' ? 'ещё считается' : 'не установился, ответа нет'}`);
  await around(); document.body.dataset.ready = '1';
}
async function start() {
  meta = await (await fetch('data/meta.json')).json(); const heights = new Int16Array(bytes(meta.cop)); seen = new Int16Array(bytes(meta.seen)); relief = { light: shade(heights), heights, seen, seenLight: shade(seen) };
  const MARK = { passed: ['✓', '--good', 'пройдена'], failed: ['✕', '--bad', 'не пройдена'], waiting: ['…', '--soft', 'не готово'] };
  $('stages').innerHTML = '<b>Проверки:</b>' + meta.stages.map(({ name, what, state: s, number }) => `<span><b style="color:var(${MARK[s][1]})">${MARK[s][0]} ${name}</b> ${what}: ${MARK[s][2]}${number ? `, ${number}` : ''}</span>`).join('') + '<span class="soft">Любая непройденная ступень закрывает путь в тень и на карту.</span>';
  const query = new URLSearchParams(location.search), list = ready();
  state.dir = list.includes(+query.get('d')) && query.has('d') ? +query.get('d') : list.find((d) => OK.includes(fact(d)?.result)) ?? list[0]; state.rough = query.get('rough') === '1'; $('rough').checked = state.rough; $('rough').onchange = ({ target }) => { state.rough = target.checked; render(); }; if (query.get('third') in NAMES) state.third = query.get('third');
  $('dirs').innerHTML = Array.from({ length: 12 }, (_, k) => k * 30).map((d) => { const f = fact(d), bad = f && !OK.includes(f.result), going = f?.result === 'running';
    return `<button data-d="${d}" ${list.includes(d) ? '' : 'disabled title="ещё не посчитано"'} ${going ? 'class="going" title="ещё считается"' : bad ? 'class="bad" title="ответа нет"' : ''} aria-label="${d} градусов">${d % 90 ? `${d}°` : `${WINDS[d / 22.5]} ${d}°`}</button>`; }).join('');
  $('dirs').onclick = ({ target }) => { if (target.dataset.d) { state.dir = +target.dataset.d; render(); } };
  $('what').innerHTML = '<button data-w="factor">Коэффициент</button> <button data-w="speed">Скорость, м/с</button>'; $('what').onclick = ({ target }) => { if (target.dataset.w) { state.what = target.dataset.w; render(); } };
  $('speed').oninput = ({ target }) => { state.speed = +target.value; render(); };
  $('third').innerHTML = ['pilot', 'cop60', 'cop40'].filter((n) => list.some((d) => meta.ready[d][n])).concat(list.some((d) => meta.ready[d].cop40) ? ['gridDiff'] : []).map((n) => `<option value="${n}">${NAMES[n]}`).join(''); $('third').value = state.third; $('thirdBox').hidden = $('third').options.length < 2; $('third').onchange = ({ target }) => { state.third = target.value; render(); };
  $('maps').innerHTML = '<div class="card map"><h2></h2><div class="soft"></div><canvas></canvas></div>'.repeat(3);
  $('maps').onclick = (e) => { if (e.target.tagName !== 'CANVAS') return; const b = e.target.getBoundingClientRect(); state.cell = [e.clientY - b.top, e.clientX - b.left].map((v) => Math.min(Math.max(Math.floor(v / b.width * N), 0), N - 1)); render(); };
  const hut = 17 * N + 25, gaps = relief.heights.map((z, i) => Math.abs(relief.seen[i] - z)).sort();
  $('hut').textContent = `Хижина: отметка станции 3370 м, на рельефе 30 м ${relief.heights[hut]} м, в расчёте ${relief.seen[hut]} м. Ошибка высоты по участку: половина мест меньше ${gaps[gaps.length >> 1]} м, каждое десятое больше ${gaps[Math.floor(gaps.length * .9)]} м.`;
  $('hills').innerHTML = HILLS.map(([, title, note]) => `<div class="card map"><h2>${title}</h2><div class="soft">${note}</div><canvas style="cursor:default"></canvas></div>`).join('');
  HILLS.forEach(([kind], k) => terrain($('hills').children[k].querySelector('canvas'), kind));
  dark.addEventListener('change', render); await render();
}
start();
