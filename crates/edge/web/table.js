// The same hours as a table, for exact numbers and for those who cannot see the charts.

import { HOUR_MS, bare, calendar, isDay, waterText } from './data.js';

/** Gusts from here on are told by color as well. */
const STORM = 15;

const make = (tag, className = '', text = '') => Object.assign(document.createElement(tag), { className, textContent: text });

/** Arrow to where the wind goes. */
export function windArrow(from) {
  const arrow = make('span', 'arrow', '↑');
  arrow.style.transform = `rotate(${from + 180}deg)`;
  arrow.setAttribute('aria-hidden', 'true');
  return arrow;
}

/** A disk that is dark as far as the sky is covered. */
function cover(percent) {
  const angle = percent / 50 * Math.PI;
  const end = `${10 + 8 * Math.sin(angle)} ${10 - 8 * Math.cos(angle)}`;
  const part = percent > 0 && percent < 100
    ? `<path d="M10 10V2A8 8 0 ${percent > 50 ? 1 : 0} 1 ${end}Z" fill="currentColor"/>` : '';
  const template = document.createElement('template');
  template.innerHTML = `<svg viewBox="0 0 20 20" width="17" role="img" aria-label="${percent} %">
    <circle cx="10" cy="10" r="8" fill="${percent >= 100 ? 'currentColor' : 'none'}" stroke="currentColor" stroke-width="1.6"/>${part}</svg>`;
  return template.content.firstChild;
}

/** Name of a row, then what the hour puts into its cell and the look of it. */
const ROWS = [
  ['облака', ({ cloud }) => [cloud === null ? '—' : cover(Number(cloud))]],
  ['°C', ({ t2 }) => [bare(t2), `strong ${t2 === null ? '' : t2 < 0 ? 'below' : 'above'}`]],
  ['ветер, м/с', ({ wind_speed: speed, wind_from_deg: from }) => [[bare(speed), ...(from === null ? [] : [' ', windArrow(from)])]]],
  ['порыв, м/с', ({ gust }) => [bare(gust), gust >= STORM ? 'storm strong' : '']],
  ['осадки, мм', ({ precip }) => [waterText(precip), precip ? 'wet' : 'dry']],
];

/** `pick` is called with the place of an hour in the series. */
export function createTable(node, pick) {
  let columns = [];
  node.onclick = ({ target }) => {
    const cell = target.closest('[data-hour]');
    if (cell) pick(Number(cell.dataset.hour));
  };
  return {
    draw(series, start) {
      const table = make('table');
      const head = table.createTHead().insertRow();
      head.append(make('th', '', 'час'));
      const body = table.createTBody();
      const rows = ROWS.map(([name]) => {
        const row = body.insertRow();
        const title = make('th', '', name);
        title.scope = 'row';
        row.append(title);
        return row;
      });
      columns = series.map((hour, i) => {
        const { hour: clock, day, month } = calendar(start + i * HOUR_MS);
        const look = `${isDay(start + (i + 0.5) * HOUR_MS) ? '' : 'night'} ${clock === '00' ? 'midnight' : ''}`;
        const title = make('th', look);
        title.scope = 'col';
        title.append(make('small', '', i === 0 || clock === '00' ? `${day} ${month}` : ''), clock);
        head.append(title);
        const cells = ROWS.map(([, fill], at) => {
          const [content, more = ''] = fill(hour);
          const cell = make('td', `${look} ${more}`);
          cell.append(...[content].flat());
          rows[at].append(cell);
          return cell;
        });
        const column = [title, ...cells];
        for (const cell of column) cell.dataset.hour = i;
        return column;
      });
      node.replaceChildren(table);
    },
    choose(index) {
      columns.forEach((column, i) => column.forEach((cell) => cell.classList.toggle('chosen', i === index)));
      const [title] = columns[index];
      const names = title.parentElement.firstChild.offsetWidth;
      node.scrollLeft = title.offsetLeft - names - (node.clientWidth - names - title.offsetWidth) / 2;
    },
  };
}
