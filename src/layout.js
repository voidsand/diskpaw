/** Keep the highest-priority prefix and move the rest into More with native keyboard behavior intact. */
export function visibleFilters(available, widths, gap) {
  let used = 0;
  for (const [i, width] of widths.entries()) {
    used += width + gap;
    if (used > available) return i;
  }
  return widths.length;
}

export function themeChoice(value, dark) {
  const native = value === 'light' || value === 'dark' ? value : null;
  return { native, page: native ?? (dark ? 'dark' : 'light') };
}

export async function installTheme(config, save) {
  const system = matchMedia('(prefers-color-scheme: dark)');
  const host = window.__TAURI__.window.getCurrentWindow();
  // WebView2 media queries may always report light mode. Prefer the Windows window theme in automatic mode.
  const paint = (dark) => {
    document.documentElement.dataset.theme = themeChoice(config.theme, dark).page;
  };
  const sync = async () => {
    const native = themeChoice(config.theme, system.matches).native;
    if (native) paint(native === 'dark');
    try {
      await host.setTheme(native);
    } catch {
      // Older hosts may lack permission to set the title bar theme.
    }
    if (!native) paint(await host.theme().then((value) => value === 'dark', () => system.matches));
  };
  const theme = document.getElementById('theme');
  const preference = themeChoice(config.theme, system.matches).native || 'auto';
  theme.querySelector(`[value="${preference}"]`).checked = true;
  theme.addEventListener('change', (event) => {
    save({ theme: event.target.value });
    sync();
  });
  await host.onThemeChanged(({ payload }) => paint(payload === 'dark'))
    .catch(() => system.addEventListener('change', () => paint(system.matches)));
  await sync();
}

// Keep the search session while analyzing. Record scroll before hiding because hidden elements report zero.
// After reloading the distribution, find the button by path instead of retaining stale DOM references.
export function searchPosition(results, shares, active) {
  return {
    list: results.scrollTop,
    panel: shares.scrollTop,
    path: active?.closest?.('.share')?.dataset.path,
    action: active?.dataset?.action,
  };
}

export function restorePosition(position, results, shares, grid = results) {
  results.scrollTop = position.list;
  shares.scrollTop = position.panel;
  const target = position.path && [...shares.querySelectorAll('button')].find((button) =>
    button.dataset.action === position.action && button.closest('.share').dataset.path === position.path);
  (target || grid).focus({ preventScroll: true });
}