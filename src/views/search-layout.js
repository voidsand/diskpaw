import { LANGUAGES, t } from '../i18n.js';
import { icon } from '../icons.js';
import { visibleFilters } from '../layout.js';
import { esc, fmtBytes, fmtTime, openExtras } from '../ui.js';

export function columnWidths(table) {
  const context = document.createElement('canvas').getContext('2d');
  // Standard languages share a width budget. Additional and pseudo languages must also fit the current headings.
  const sample = new Date(2026, 11, 28, 23, 58);
  const dates = LANGUAGES.map(({ code }) =>
    new Intl.DateTimeFormat(code, { dateStyle: 'short', timeStyle: 'short' }).format(sample));
  const gap = parseFloat(getComputedStyle(table).getPropertyValue('--s'));
  const heading = table.querySelector('.columns span:nth-child(3)');
  const style = getComputedStyle(heading);
  context.font = `${style.fontSize} ${style.fontFamily}`;
  const width = (...strings) => Math.ceil(Math.max(...strings.map((v) => context.measureText(v).width))) + gap;
  table.style.setProperty('--size', width(heading.textContent, fmtBytes(1023.9 * 1024 ** 2), fmtBytes(1023)) + 'px');
  table.style.setProperty('--date', width(table.querySelector('.columns').lastElementChild.textContent,
    ...dates, fmtTime(sample.getTime() / 1000)) + 'px');
}

export function parentCell(path) {
  const last = path.lastIndexOf('\\') + 1;
  const split = last > 3 ? last - 1 : last;
  return `<span role="gridcell" class="location"><span>${esc(path.slice(0, split))}</span><bdi>${esc(path.slice(split))}</bdi></span>`;
}

export function setupLayout($) {
  if (!document.documentElement) return () => {};
  const quick = $('quick');
  const more = $('more');
  const extras = $('extras');
  const controls = [...quick.children];
  const results = $('results');
  const table = $('table');
  const drawer = $('distribution');
  const resize = $('resize');
  const split = drawer.parentElement;
  let close;
  let frame;
  const theme = getComputedStyle(document.documentElement);
  const minWidth = parseFloat(theme.getPropertyValue('--panel-min'));
  const limit = parseFloat(theme.getPropertyValue('--panel-limit')) / 100;
  const increment = parseFloat(theme.getPropertyValue('--l'));

  function arrange() {
    if ((!quick.offsetWidth && !more.offsetWidth) || close) return;
    const gap = parseFloat(getComputedStyle(quick).gap);
    // Measure on layout or language changes only. Never read column widths during virtual scrolling.
    const active = document.activeElement;
    for (const label of controls) if (label.parentElement !== quick) quick.append(label);
    const widths = controls.map((label) => label.getBoundingClientRect().width);
    const count = visibleFilters(quick.parentElement.clientWidth - more.offsetWidth, widths, gap);
    extras.prepend(...controls.slice(count));
    if (extras.contains(active)) more.focus();
    more.classList.toggle('overflow', count < controls.length);
    columnWidths(table);
    table.style.setProperty('--gutter', (results.offsetWidth - results.clientWidth) + 'px');
    if (!drawer.hidden && resize.offsetWidth) {
      resize.setAttribute('aria-valuemin', Math.round(100 * minWidth / split.clientWidth));
      resize.setAttribute('aria-valuemax', Math.round(100 * limit));
      resize.setAttribute('aria-valuenow', Math.round(100 * drawer.offsetWidth / split.clientWidth));
    }
  }
  function schedule() {
    cancelAnimationFrame(frame);
    frame = requestAnimationFrame(arrange);
  }
  more.onclick = () => {
    if (close) return close();
    close = openExtras(more, extras, () => {
      close = null;
      schedule();
    });
  };
  const observer = new ResizeObserver(schedule);
  observer.observe(split);
  observer.observe(results);
  resize.addEventListener('pointerdown', (e) => resize.setPointerCapture(e.pointerId));
  function setWidth(width) {
    drawer.style.setProperty('--width', Math.min(split.clientWidth * limit, Math.max(minWidth, width)) + 'px');
    schedule();
  }
  resize.addEventListener('pointermove', (e) => {
    if (resize.hasPointerCapture(e.pointerId)) setWidth(split.getBoundingClientRect().right - e.clientX);
  });
  resize.addEventListener('keydown', (e) => {
    if (e.key !== 'ArrowLeft' && e.key !== 'ArrowRight') return;
    e.preventDefault();
    setWidth(drawer.offsetWidth + (e.key === 'ArrowLeft' ? increment : -increment));
  });
  return schedule;
}

export function emptyContent(mode, error, folder) {
  const choice = (action, label, glyph, primary = false) =>
    `<button data-choice="${action}" class="${primary ? 'primary' : ''}">${icon(glyph)}${esc(label)}</button>`;
  if (mode === 'start') {
    return `${icon('folder')}<h2>${esc(t('ui.start'))}</h2><p>${esc(t('ui.intro'))}</p>
      ${choice('folder', t('volumes.pickFolder'), 'folder', true)}${choice('drive', t('ui.drive'), 'drive')}`;
  }
  if (mode === 'scanning') return `${icon('drive')}<h2>${esc(t('ui.scanning'))}</h2>`;
  if (mode === 'ready') {
    const title = folder ? t('ui.folderReady', {
      name: folder.root.split('\\').filter(Boolean).at(-1),
      files: t('common.filesCount', { count: folder.files }),
    }) : t('search.enterKeyword');
    const explore = folder ? choice('analyze', t('nav.analyze'), 'chart', true) : '';
    return `${icon('search')}<h2>${esc(title)}</h2>${explore}<p>${esc(t('ui.example'))}</p>
      ${['size:>100mb', 'ext:jpg;png', 'dm:7d'].map((q) => `<button data-query="${q}">${q}</button>`).join('')}`;
  }
  return `${icon(error ? 'meta' : 'search')}<h2>${esc(error || t('search.noMatches'))}</h2>
    <p>${esc(t('ui.retry'))}</p>${choice('clear', t('ui.clear'), 'close')}`;
}
