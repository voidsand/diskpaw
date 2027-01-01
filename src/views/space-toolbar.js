import { t } from '../i18n.js';
import { icon } from '../icons.js';
import { esc, fmtCount, visibleText, joinPath, openExtras, openMenu, shortPath } from '../ui.js';

export function spaceToolbar($, navigate) {
  const crumbs = $('crumbs');
  const body = $('analyzeBody');
  const divider = $('divider');
  const more = $('spaceMore');
  const extras = $('spaceExtras');
  const sizeMode = $('sizeMode');
  const compact = matchMedia('(max-width: 839px), (max-height: 499px)');
  let close;
  let parts = [];
  let ratio = 49;
  let hidden = false;
  let mapOnly = false;

  function setSplit(value) {
    ratio = Math.max(35, Math.min(65, value));
    body.style.setProperty('--portion', ratio + '%');
    divider.setAttribute('aria-valuenow', Math.round(ratio));
  }
  divider.onpointerdown = (e) => divider.setPointerCapture(e.pointerId);
  divider.onpointermove = (e) => {
    if (!divider.hasPointerCapture(e.pointerId)) return;
    const rect = body.getBoundingClientRect();
    setSplit((e.clientX - rect.left) / rect.width * 100);
  };
  divider.onkeydown = (e) => {
    if (!['ArrowLeft', 'ArrowRight'].includes(e.key)) return;
    setSplit(ratio + (e.key === 'ArrowRight' ? 3 : -3));
    e.preventDefault();
  };
  setSplit(ratio);

  function renderMode() {
    const narrow = compact.matches;
    body.classList.toggle('collapsed', narrow ? !mapOnly : hidden);
    body.classList.toggle('mapOnly', narrow && mapOnly);
    const button = $('mapToggle');
    const label = narrow ? t(mapOnly ? 'space.list' : 'space.map')
      : t(hidden ? 'analyze.mapExpand' : 'analyze.mapCollapse');
    button.innerHTML = icon(narrow && mapOnly ? 'list' : 'map') + `<span>${esc(label)}</span>`;
    button.title = label;
    button.setAttribute('aria-label', label);
  }
  $('mapToggle').onclick = () => {
    if (compact.matches) mapOnly = !mapOnly;
    else hidden = !hidden;
    renderMode();
    if (compact.matches && mapOnly) $('mapOverlay').focus();
  };
  compact.addEventListener('change', renderMode);

  function renderCrumbs() {
    const button = (c, i) => `<button class="flat" data-part="${i}" title="${esc(c.name)}"><bdi>${esc(shortPath(c.name, 40))}</bdi></button>`;
    const nodes = parts.map((c, i) => button(c, i));
    const separator = icon('arrow');
    crumbs.innerHTML = nodes.join(separator);
    const clipped = () => crumbs.scrollWidth > crumbs.clientWidth ||
      [...crumbs.querySelectorAll('bdi')].some((el) => el.scrollWidth > el.clientWidth);
    if (nodes.length > 1 && clipped()) {
      crumbs.innerHTML = `<button class="flat" id="parents" aria-label="${esc(t('ui.more'))}">${icon('dots')}</button>${separator}${nodes.at(-1)}`;
    }
    crumbs.title = parts.length ? visibleText(parts.map((c) => c.name).reduce(joinPath)) : '';
    $('up').disabled = parts.length <= 1;
  }
  crumbs.addEventListener('focusin', (e) => {
    if (!e.target.matches(':focus-visible')) return;
    $('analysisPath').textContent = crumbs.title;
    $('analysisPath').hidden = false;
  });
  crumbs.addEventListener('focusout', () => { $('analysisPath').hidden = true; });
  crumbs.onclick = (e) => {
    const btn = e.target.closest('button');
    if (!btn) return;
    if (btn.id === 'parents') {
      const r = btn.getBoundingClientRect();
      openMenu(parts.slice(0, -1).map((c, i) => ({
        label: t('space.parentLevel', { level: fmtCount(i + 1), name: shortPath(c.name, 48) }),
        hint: parts.slice(0, i + 1).map((p) => p.name).reduce(joinPath),
        showPath: true,
        run: () => navigate(c.entryId),
      })), r.left, r.bottom);
    } else navigate(parts[btn.dataset.part].entryId);
  };
  $('up').onclick = () => {
    if (parts.length > 1) navigate(parts.at(-2).entryId);
  };
  function arrange() {
    if (!body.clientWidth || close) return;
    const restore = more === document.activeElement || sizeMode.contains(document.activeElement);
    if (sizeMode.parentElement === extras) more.before(sizeMode);
    more.hidden = true;
    const row = more.parentElement;
    if (row.scrollWidth > row.clientWidth) {
      extras.append(sizeMode);
      more.hidden = false;
    }
    if (restore) (more.hidden ? sizeMode.querySelector(':checked') : more).focus({ preventScroll: true });
    renderCrumbs();
  }
  extras.onchange = () => close?.();
  more.onclick = () => {
    if (close) return close();
    close = openExtras(more, extras, () => {
      close = null;
      arrange();
    });
  };
  new ResizeObserver(arrange).observe($('analyzeView'));
  return (path) => {
    parts = path;
    renderMode();
    arrange();
  };
}
