import { fileSuffix, fmtBytes, visibleText } from '../ui.js';
import { t } from '../i18n.js';

/** Lay out descending `sizes` proportionally and return `{x, y, w, h}` in the same order. */
export function squarify(sizes, x, y, w, h) {
  const total = sizes.reduce((a, b) => a + b, 0);
  const rects = [];
  if (!total || w <= 0 || h <= 0) return sizes.map(() => ({ x, y, w: 0, h: 0 }));
  const areas = sizes.map((s) => (s / total) * w * h);
  let i = 0;
  while (i < areas.length) {
    const side = Math.min(w, h);
    let sum = 0;
    let min = Infinity;
    let max = 0;
    let worst = Infinity;
    let end = i;
    // Extend the current row until the worst aspect ratio deteriorates.
    while (end < areas.length) {
      const a = areas[end];
      const s = sum + a;
      const lo = Math.min(min, a);
      const hi = Math.max(max, a);
      const ratio = Math.max((side * side * hi) / (s * s), (s * s) / (side * side * lo));
      if (end > i && ratio > worst) break;
      [sum, min, max, worst] = [s, lo, hi, ratio];
      end += 1;
    }
    const thick = side > 0 ? sum / side : 0;
    let along = 0;
    for (; i < end; i += 1) {
      const length = thick > 0 ? areas[i] / thick : 0;
      // The shorter side determines row orientation.
      rects.push(
        w >= h ? { x, y: y + along, w: thick, h: length } : { x: x + along, y, w: length, h: thick },
      );
      along += length;
    }
    if (w >= h) {
      x += thick;
      w = Math.max(0, w - thick);
    } else {
      y += thick;
      h = Math.max(0, h - thick);
    }
  }
  return rects;
}

// Lay out parents first. Draw only direct children at this level using the same size metric as the list.
export function layout(data, width, height) {
  const children = Array.from(data.size, () => []);
  for (let i = 1; i < data.size.length; i++) if (data.size[i]) children[data.parent[i]].push(i);
  const rects = [];
  const leaves = [];
  if (children.length) rects[0] = { x: 0, y: 0, w: width, h: height };
  children.forEach((ids, i) => {
    const r = rects[i];
    if (!r) return;
    if (!ids.length && data.size[i]) leaves.push(i);
    ids.sort((a, b) => data.size[b] - data.size[a]);
    const blocks = squarify(ids.map((j) => data.size[j]), r.x, r.y, r.w, r.h);
    ids.forEach((j, k) => { rects[j] = blocks[k]; });
  });
  return { rects, leaves };
}

/** Index of the leaf under the point, or -1. */
export function hitTest({ rects, leaves }, x, y) {
  for (const i of leaves) {
    const r = rects[i];
    if (x >= r.x && x < r.x + r.w && y >= r.y && y < r.y + r.h) return i;
  }
  return -1;
}

// Draw only visible tiles at this level. Drill down for deeper files so hit regions match labels.
export function currentLevel(data, width, height) {
  const leaves = [];
  for (let i = 1; i < data.size.length; i++) {
    if (!data.parent[i] && data.size[i]) leaves.push(i);
  }
  leaves.sort((a, b) => data.size[b] - data.size[a]);
  const blocks = squarify(leaves.map((i) => data.size[i]), 0, 0, width, height);
  const rects = [];
  leaves.forEach((i, k) => { rects[i] = blocks[k]; });
  return { rects, leaves };
}

function fit(ctx, name, available, file) {
  name = visibleText(name);
  if (ctx.measureText(name).width <= available) return name;
  const ext = file ? fileSuffix(name) : '';
  const tail = ctx.measureText('…' + ext).width <= available * .7 ? '…' + ext : '…';
  const chars = Array.from(tail === '…' ? name : name.slice(0, -ext.length));
  let lo = 0, hi = chars.length;
  while (hi - lo > 1) {
    const mid = (lo + hi) >> 1;
    if (ctx.measureText(chars.slice(0, mid).join('') + tail).width <= available) lo = mid;
    else hi = mid;
  }
  return chars.slice(0, lo).join('') + tail;
}

export function createTreemap({ pane, base, overlay, hover, select, drill, menu }) {
  let data;
  let map = { rects: [], leaves: [] };
  let selected = -1, hovered = -1;
  let frame;
  const style = getComputedStyle(pane);
  const css = (key) => style.getPropertyValue('--' + key).trim();
  const anchor = (i) => {
    const r = map.rects[i];
    const box = pane.getBoundingClientRect();
    return { clientX: box.x + r.x + r.w / 2, clientY: box.y + r.y + r.h / 2 };
  };

  function mark() {
    const ctx = overlay.getContext('2d');
    ctx.clearRect(0, 0, overlay.width, overlay.height);
    for (const i of [hovered, selected]) {
      const r = map.rects[i];
      if (!r) continue;
      ctx.strokeStyle = css('text');
      ctx.lineWidth = i === selected ? 3 : 1.5;
      ctx.beginPath();
      ctx.roundRect(r.x + 2, r.y + 2, Math.max(1, r.w - 4), Math.max(1, r.h - 4), parseFloat(css('radius')));
      ctx.stroke();
    }
  }

  function draw() {
    const width = pane.clientWidth, height = pane.clientHeight;
    if (!width || !height) return;
    const scale = window.devicePixelRatio || 1;
    for (const canvas of [base, overlay]) {
      canvas.width = Math.round(width * scale);
      canvas.height = Math.round(height * scale);
      canvas.getContext('2d').scale(scale, scale);
    }
    if (!data) return;
    map = currentLevel(data, width, height);
    const ctx = base.getContext('2d');
    const colors = Array.from({ length: 9 }, (_, i) => css('tile' + i));
    // A one-device-pixel outline separates similar colors and tiles too small for text.
    ctx.lineWidth = 1 / scale;
    ctx.strokeStyle = css('muted');
    const radius = parseFloat(css('radius'));
    const pad = parseFloat(css('m'));
    const lead = parseFloat(css('lead'));
    const label = '600 ' + css('body') + ' ' + style.fontFamily;
    const amount = css('sub') + ' ' + style.fontFamily;
    ctx.textBaseline = 'top';
    if (!map.leaves.length) {
      ctx.fillStyle = css('muted');
      ctx.font = label;
      ctx.fillText(t('analyze.noFiles'), pad, pad);
    }
    map.leaves.forEach((i, rank) => {
      const { x, y, w, h } = map.rects[i];
      const gap = Math.min(2, w / 5, h / 5);
      ctx.fillStyle = colors[rank % colors.length];
      ctx.beginPath();
      ctx.roundRect(x + gap, y + gap, w - gap * 2, h - gap * 2, radius);
      ctx.fill();
      if (Math.min(w, h) > 2 * ctx.lineWidth) ctx.stroke();
      if (w < pad * 6 || h < lead * 2 + pad) return;
      const bytes = fmtBytes(data.size[i]);
      ctx.font = amount;
      if (ctx.measureText(bytes).width > w - pad * 2) return;
      ctx.fillStyle = css('text');
      ctx.fillText(bytes, x + pad, y + pad + lead);
      ctx.font = label;
      const name = data.kind[i] === 2 ? t('analyze.category.other')
        : data.kind[i] === 3 ? t('analyze.systemMetadata') : data.name[i];
      ctx.fillText(fit(ctx, name, w - pad * 2, data.kind[i] === 0), x + pad, y + pad);
    });
    mark();
  }

  function schedule() {
    cancelAnimationFrame(frame);
    frame = requestAnimationFrame(draw);
  }
  new ResizeObserver(schedule).observe(pane);
  new MutationObserver(schedule).observe(document.documentElement, { attributes: true, attributeFilter: ['data-theme'] });
  const at = (e) => hitTest(map, e.offsetX, e.offsetY);
  overlay.onmousemove = (e) => {
    const i = at(e);
    if (hovered === i) return;
    hovered = i;
    mark();
    hover(i, e);
  };
  overlay.onmouseleave = overlay.onblur = () => {
    hovered = -1;
    mark();
    hover(-1);
  };
  function choose(i, keyboard = false) {
    selected = i;
    mark();
    select(i);
    if (keyboard && i >= 0) hover(i, anchor(i));
  }
  overlay.onclick = (e) => choose(at(e));
  overlay.ondblclick = (e) => drill(at(e));
  overlay.oncontextmenu = (e) => {
    e.preventDefault();
    const i = at(e);
    if (i >= 0) menu(i, e);
  };
  overlay.onfocus = () => {
    if (overlay.matches(':focus-visible') && map.leaves.length) {
      choose(map.rects[selected] ? selected : map.leaves[0], true);
    }
  };
  overlay.onkeydown = (e) => {
    if (!map.leaves.length) return;
    const delta = { ArrowUp: -1, ArrowLeft: -1, ArrowDown: 1, ArrowRight: 1 }[e.key];
    if (delta) {
      const next = map.leaves.indexOf(selected) + delta;
      choose(map.leaves[Math.max(0, Math.min(next, map.leaves.length - 1))], true);
    } else if (e.key === 'Enter') drill(selected);
    else if (e.key === 'Escape') hover(-1);
    else if ((e.key === 'ContextMenu' || (e.shiftKey && e.key === 'F10')) && map.rects[selected]) menu(selected, anchor(selected));
    else return;
    e.preventDefault();
  };

  return {
    set(next) {
      data = next;
      selected = hovered = -1;
      map = { rects: [], leaves: [] };
      hover(-1);
      schedule();
    },
    select(i) {
      selected = i;
      mark();
    },
  };
}
