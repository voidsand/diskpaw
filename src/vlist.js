/** Browsers cap element height. Beyond that limit map scrollbar position proportionally to row numbers. */
export const MAX_HEIGHT = 8_000_000;
const OVERSCAN = 5;

/** Visible row range `[first, last)` and row container offset. */
export function windowFor(scrollTop, viewport, total, rowHeight) {
  const full = total * rowHeight;
  const height = Math.min(full, MAX_HEIGHT);
  const scrollable = height - viewport;
  const factor = scrollable > 0 ? (full - viewport) / scrollable : 1;
  const virtual = Math.max(0, Math.min(scrollTop * factor, full - viewport));
  const top = Math.floor(virtual / rowHeight);
  const first = Math.max(0, top - OVERSCAN);
  const last = Math.min(total, top + Math.ceil(viewport / rowHeight) + 1 + OVERSCAN);
  const offset = scrollTop - (virtual - first * rowHeight);
  return { first, last, offset, height, factor };
}

/** Fixed-height virtual list. `render(i)` returns row HTML and `visible(first, last)` requests data on demand. */
export function createVList({ scroller, rowHeight, render, visible }) {
  const spacer = scroller.querySelector('.vspacer');
  const rows = scroller.querySelector('.vrows');
  let total = 0;
  let version = 0;
  let drawn = '';

  function draw() {
    // Cannot measure height while hidden.
    if (!scroller.clientHeight) return;
    const w = windowFor(scroller.scrollTop, scroller.clientHeight, total, rowHeight);
    spacer.style.height = `${w.height}px`;
    rows.style.transform = `translateY(${w.offset}px)`;
    const key = `${w.first}:${w.last}:${version}`;
    if (key === drawn) return;
    drawn = key;
    let html = '';
    for (let i = w.first; i < w.last; i += 1) html += render(i);
    rows.innerHTML = html;
    if (w.last > w.first) visible(w.first, w.last);
  }

  scroller.addEventListener('scroll', draw, { passive: true });
  // Both navigation and window resizing affect viewport height.
  new ResizeObserver(draw).observe(scroller);

  return {
    get total() {
      return total;
    },
    reset(count, { keepScroll = false } = {}) {
      total = count;
      version += 1;
      if (!keepScroll) scroller.scrollTop = 0;
      draw();
    },
    invalidate() {
      version += 1;
      draw();
    },
    /** Scroll until row `i` is fully visible. */
    reveal(i) {
      const viewport = scroller.clientHeight;
      const { factor } = windowFor(0, viewport, total, rowHeight);
      const virtual = scroller.scrollTop * factor;
      let target = virtual;
      if (i * rowHeight < virtual) target = i * rowHeight;
      else if ((i + 1) * rowHeight > virtual + viewport) target = (i + 1) * rowHeight - viewport;
      if (target !== virtual) scroller.scrollTop = target / factor;
      draw();
    },
    page: () => Math.max(1, Math.floor(scroller.clientHeight / rowHeight) - 1),
  };
}
