// The last picture of the hut. It has nothing to do with the forecast and stays when there is none.

import { frameOf, mark, since } from './data.js';

const API = '/map/v1/camera';
const TICK_MS = 1000;
const POLL_MS = 60_000;
const REQUEST_MS = 30_000;

const el = (id) => document.getElementById(id);
let asked = null;
/** The last answer. Without new ones its frame grows old by itself. */
let known = null;

async function look() {
  asked = mark();
  const start = asked;
  try {
    const answer = await fetch(API, { signal: AbortSignal.timeout(REQUEST_MS) });
    if (!answer.ok) throw new Error(String(answer.status));
    const told = await answer.json();
    // A later question may have been answered first.
    if (start === asked) known = { ...told, start };
  } catch {
    // The node says elsewhere that it cannot be reached.
  }
  draw();
}

function draw() {
  const shown = known && frameOf(known, since(known.start));
  el('camera').hidden = !shown;
  if (!shown) return;
  const { frame, text, late } = shown;
  el('shot').hidden = !frame;
  if (frame) {
    const address = `${API}/${frame.sha256}`;
    const picture = el('picture');
    if (picture.getAttribute('src') !== address) {
      Object.assign(picture, { width: frame.width, height: frame.height, src: address });
      el('full').href = address;
    }
  }
  el('taken').classList.toggle('late', late);
  if (el('taken').textContent !== text) el('taken').textContent = text;
}

/** The picture comes after the hours, or by the reason why there are none. */
function settle() {
  const place = el(el('forecast').hidden ? 'blocked' : 'hours');
  if (place.nextElementSibling !== el('camera')) place.after(el('camera'));
}

el('shot').onclick = () => {
  const open = el('camera').classList.toggle('open');
  el('shot').setAttribute('aria-expanded', open);
  el('shot').setAttribute('aria-label', open ? 'Уменьшить кадр' : 'Показать кадр крупнее');
};
document.addEventListener('forecast', settle);
document.addEventListener('visibilitychange', () => {
  if (!document.hidden) look();
});
addEventListener('online', look);
settle();
look();
setInterval(() => {
  draw();
  if (since(asked) >= POLL_MS) look();
}, TICK_MS);
