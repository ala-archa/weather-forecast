// Runs before the page is drawn, so that it does not flash in the other theme.
(() => {
  const root = document.documentElement;
  const dark = matchMedia('(prefers-color-scheme: dark)');
  // Storage may be forbidden in the browser, then the choice lives as long as the page.
  let chosen = null;
  try {
    chosen = localStorage.getItem('theme');
  } catch { /* the theme of the device remains */ }
  const apply = () => {
    root.dataset.theme = chosen ?? (dark.matches ? 'dark' : 'light');
    document.getElementById('theme')?.setAttribute('aria-pressed', root.dataset.theme === 'dark');
    document.dispatchEvent(new Event('theme'));
  };
  apply();
  dark.addEventListener('change', apply);
  document.addEventListener('DOMContentLoaded', () => {
    apply();
    document.getElementById('theme').onclick = () => {
      chosen = root.dataset.theme === 'dark' ? 'light' : 'dark';
      try {
        localStorage.setItem('theme', chosen);
      } catch { /* the choice lives as long as the page */ }
      apply();
    };
  });
})();
