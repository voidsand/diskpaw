import { formatter, t } from './i18n.js';

const ESCAPES = { '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' };

// Bidi_Control can disguise extensions. Substitute only for display and preserve clipboard and IPC text.
export const visibleText = (value) => String(value).replace(/\p{Bidi_Control}/gu,
  (ch) => `⟦U+${ch.codePointAt(0).toString(16).toUpperCase().padStart(4, '0')}⟧`);

// HTML-escape hidden data attributes. Also mark direction controls in visible text and titles.
export const rawAttr = (value) => String(value).replace(/[&<>"']/g, (c) => ESCAPES[c]);

export const esc = (value) => rawAttr(visibleText(value));

export function fileSuffix(name) {
  const dot = name.lastIndexOf('.');
  return dot > 0 && dot < name.length - 1 ? name.slice(dot) : '';
}

/** Truncate the middle and isolate the extension so right-to-left text cannot move it to the front. */
export function fileNameHtml(name, directory, render = esc) {
  const suffix = directory ? '' : fileSuffix(name);
  if (!suffix) return `<bdi class="name">${render(name)}</bdi>`;
  return `<span class="name splitName" dir="ltr"><bdi>${render(name.slice(0, -suffix.length))}</bdi><span>${render(suffix)}</span></span>`;
}

export const fmtCount = (n) => formatter(Intl.NumberFormat).format(n);
const decimal = { minimumFractionDigits: 1, maximumFractionDigits: 1 };
export const fmtDecimal = (n) => formatter(Intl.NumberFormat, decimal).format(n);

export function fmtBytes(bytes) {
  const units = ['B', 'KiB', 'MiB', 'GiB', 'TiB', 'PiB', 'EiB'];
  let i = 0;
  while (bytes >= 1024 && i < units.length - 1) {
    bytes /= 1024;
    i++;
  }
  return (i ? fmtDecimal(bytes) : fmtCount(bytes)) + ' ' + units[i];
}

export function fmtTime(seconds) {
  return seconds ? formatter(Intl.DateTimeFormat, { dateStyle: 'short', timeStyle: 'short' }).format(seconds * 1000) : '';
}

export const fmtPercent = (part, whole) => whole
  ? formatter(Intl.NumberFormat, { style: 'percent', ...decimal }).format(part / whole) : '—';

export const joinPath = (parent, name) =>
  parent.endsWith('\\') ? parent + name : `${parent}\\${name}`;

/**
 * Keep the drive and tail of long dropdown paths, counting wide characters twice. Collapsed
 * labels need manual truncation because CSS ellipsis does not apply.
 */
export function shortPath(path, width = 30) {
  const chars = [...path];
  const cells = (c) => (c.codePointAt(0) > 0x2e7f ? 2 : 1);
  if (chars.reduce((n, c) => n + cells(c), 0) <= width) return path;
  let used = 4;
  let from = chars.length;
  while (from > 3 && used + cells(chars[from - 1]) <= width) used += cells(chars[--from]);
  return `${chars.slice(0, 3).join('')}…${chars.slice(from).join('')}`;
}

// ---------------- Overlays ----------------

/** Track menus, dropdowns and dialogs. `Esc` closes only the top layer. */
const layers = [];

export const hasLayer = () => layers.length > 0;

// Four entry points share one pending menu. A response must never consume a newer request number.
let menuVersion = 0;
let pendingMenu;

export function beginMenuRequest(valid) {
  const version = ++menuVersion;
  pendingMenu = valid;
  return () => {
    if (version !== menuVersion) return false;
    pendingMenu = null;
    return valid();
  };
}

function cancelMenuRequest() {
  menuVersion++;
  pendingMenu = null;
}

function pushLayer(element, anchor, onClose) {
  cancelMenuRequest();
  const layer = {
    element,
    anchor,
    close() {
      const i = layers.indexOf(layer);
      if (i < 0) return;
      cancelMenuRequest();
      layers.splice(i, 1);
      const focused = element.contains(document.activeElement);
      element.remove();
      // Restore keyboard focus to the trigger.
      if (focused) anchor?.focus();
      onClose?.();
    },
  };
  layers.push(layer);
  return layer;
}

export function initLayers() {
  window.addEventListener(
    'keydown',
    (e) => {
      if (layers.length && ['Tab', 'ArrowUp', 'ArrowDown'].includes(e.key)) {
        const { element } = layers.at(-1);
        if (e.key !== 'Tab' && !element.matches('.menu')) return;
        const controls = [...element.querySelectorAll('button:enabled, input:enabled, select:enabled, [tabindex="0"]')];
        if (!controls.length) return;
        const current = controls.indexOf(document.activeElement);
        const step = e.shiftKey || e.key === 'ArrowUp' ? -1 : 1;
        e.preventDefault();
        controls.at((current + step) % controls.length).focus();
      }
      if (e.key !== 'Escape' || e.isComposing || (!layers.length && !pendingMenu?.())) return;
      cancelMenuRequest();
      e.preventDefault();
      e.stopImmediatePropagation();
      layers.at(-1)?.close();
    },
    true,
  );
  // Close on outside clicks but leave the trigger to its own toggle handler.
  window.addEventListener(
    'pointerdown',
    (e) => {
      cancelMenuRequest();
      while (layers.length) {
        const top = layers.at(-1);
        if (top.element.contains(e.target)) break;
        if (top.anchor?.contains(e.target) && !top.element.matches('.menu')) break;
        if (top.element.classList.contains('modal')) break;
        top.close();
      }
    },
    true,
  );
  window.addEventListener('resize', () => {
    cancelMenuRequest();
    while (layers.length && !layers.at(-1).element.matches('.modal')) layers.at(-1).close();
  });
  window.addEventListener('blur', () => {
    cancelMenuRequest();
    while (layers.at(-1)?.element.classList.contains('menu')) layers.at(-1).close();
  });
}

function place(element, x, y) {
  document.body.append(element);
  const { width, height } = element.getBoundingClientRect();
  element.style.left = `${Math.max(4, Math.min(x, window.innerWidth - width - 4))}px`;
  element.style.top = `${Math.max(4, Math.min(y, window.innerHeight - height - 4))}px`;
}

/** `items` contains `{ label, run, disabled, hint, showPath }` objects and `null` separators. */
export function openMenu(items, x, y) {
  while (layers.length) layers.at(-1).close();
  const menu = document.createElement('div');
  menu.className = 'menu';
  menu.setAttribute('role', 'menu');
  let layer = null;
  for (const item of items) {
    if (!item) {
      menu.append(document.createElement('hr'));
      continue;
    }
    const button = document.createElement('button');
    button.type = 'button';
    button.setAttribute('role', 'menuitem');
    button.textContent = visibleText(item.label);
    button.disabled = Boolean(item.disabled);
    if (item.hint) button.title = visibleText(item.hint);
    if (item.showPath) {
      button.className = 'parentItem';
      const hint = document.createElement('bdi');
      hint.textContent = button.title;
      button.append(hint);
    }
    button.addEventListener('click', () => {
      layer.close();
      item.run();
    });
    menu.append(button);
  }
  place(menu, x, y);
  menu.style.maxHeight = `calc(100vh - ${menu.offsetTop + 4}px)`;
  layer = pushLayer(menu, document.activeElement);
  menu.querySelector('button:enabled')?.focus();
}

/** Toggle a panel below the button. Return the panel element or `null` when closed. */
export function togglePopover(anchor) {
  const open = layers.find((l) => l.anchor === anchor);
  if (open) {
    open.close();
    return null;
  }
  const panel = document.createElement('div');
  panel.className = 'popover';
  const rect = anchor.getBoundingClientRect();
  place(panel, rect.left, rect.bottom + 4);
  const layer = pushLayer(panel, anchor);
  panel.addEventListener('dismiss', layer.close);
  queueMicrotask(() => {
    if (!panel.isConnected) return;
    place(panel, rect.right - panel.offsetWidth, rect.bottom + 4);
    panel.querySelector('input, button:enabled, select')?.focus();
  });
  return panel;
}

/** Return whether the user confirmed. Focus Cancel by default. */
export function confirmationBody(lines, paths = [], extensions = []) {
  return lines.map((line, i) => {
    const path = paths[i - 1];
    const location = path == null ? '' : `<bdi dir="ltr">${esc(path)}</bdi>`;
    const suffix = extensions[i - 1];
    const detail = suffix == null ? '' : `<span class="actualExt">${esc(t('actions.realExtension'))} <bdi dir="ltr">${esc(suffix || t('analyze.noExtension'))}</bdi></span>`;
    return `<p>${location}${esc(line)}${detail}</p>`;
  }).join('');
}

export function confirmDialog({ title, lines, paths, extensions, confirmLabel }) {
  clearToast();
  return new Promise((resolve) => {
    const modal = document.createElement('div');
    modal.className = 'modal';
    modal.innerHTML = `<div class="dialog" role="alertdialog" aria-modal="true" aria-labelledby="dialogTitle">
      <h2 id="dialogTitle">${esc(title)}</h2>
      <div class="message" tabindex="0">${confirmationBody(lines, paths, extensions)}</div>
      <div class="actions">
        <button type="button" data-answer="no">${esc(t('common.cancel'))}</button>
        <button type="button" data-answer="yes" class="danger">${esc(confirmLabel)}</button>
      </div>
    </div>`;
    document.body.append(modal);
    let answer = false;
    const anchor = document.activeElement;
    const background = [...document.body.children].filter((el) => el !== modal && !el.inert);
    background.forEach((el) => { el.inert = true; });
    const layer = pushLayer(modal, null, () => {
      background.forEach((el) => { el.inert = false; });
      anchor?.focus();
      resolve(answer);
    });
    modal.addEventListener('click', (e) => {
      const button = e.target.closest('button[data-answer]');
      if (!button) return;
      answer = button.dataset.answer === 'yes';
      layer.close();
    });
    modal.querySelector('[data-answer="no"]').focus();
  });
}

let toastTimer = 0;

export function clearToast() {
  clearTimeout(toastTimer);
  const element = document.getElementById('toast');
  element.hidden = true;
  element.textContent = '';
}

export function toast(text, duration = 6000) {
  clearToast();
  if (!text || document.querySelector('.modal')) return;
  const element = document.getElementById('toast');
  element.textContent = visibleText(text);
  element.hidden = false;
  toastTimer = setTimeout(clearToast, duration);
}

export function openExtras(button, panel, closed) {
  const marker = document.createComment('extras');
  panel.before(marker);
  panel.hidden = false;
  panel.classList.add('popover');
  button.setAttribute('aria-expanded', 'true');
  const rect = button.getBoundingClientRect();
  place(panel, rect.left, rect.bottom + 4);
  const layer = pushLayer(panel, button, () => {
    button.setAttribute('aria-expanded', 'false');
    panel.hidden = true;
    panel.classList.remove('popover');
    marker.replaceWith(panel);
    closed();
  });
  panel.querySelector('select,button,input:checked')?.focus();
  return layer.close;
}
