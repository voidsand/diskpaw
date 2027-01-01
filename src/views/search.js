import { precisionSummary, scopeLabel } from '../accuracy.js';
import * as actions from '../actions.js';
import { restorePosition, searchPosition } from '../layout.js';
import { emptyContent, parentCell, setupLayout } from './search-layout.js';
import { highlight, highlightPattern } from '../highlight.js';
import { fileIcon, icon } from '../icons.js';
import { t, translateError } from '../i18n.js';
import { api, latest, refOf } from '../ipc.js';
import { actionContext, emit, on, saveConfig, state } from '../state.js';
import { esc, fileNameHtml, rawAttr, visibleText, fmtBytes, fmtDecimal, fmtTime, fmtPercent, joinPath, hasLayer, shortPath, toast, togglePopover } from '../ui.js';
import { createVList, windowFor } from '../vlist.js';

const PAGE = 100;
const CACHE_PAGES = 12;
const PREFETCH_ROWS = 24;
const DEBOUNCE_MS = 120;
const PRESETS = ['node_modules', '.git', 'target', '$Recycle.Bin', '__pycache__', '.venv'];
/** Search help uses groups of example and meaning pairs. See `query/qlang.rs` for authoritative syntax. */
const syntax = () => [
  [
    t('search.syntax.nameGroup'),
    [t('search.syntax.nameWordsExample'), t('search.syntax.nameWords')],
    [t('search.syntax.pinyinExample'), t('search.syntax.pinyin')],
    ['*.log', t('search.syntax.wildcard')],
    ['"my file"', t('search.syntax.quoted')],
    ['!temp', t('search.syntax.exclude')],
    ['windows\\system32', t('search.syntax.fullPath')],
    ['path:download', t('search.syntax.pathContains')],
  ],
  [
    t('search.syntax.typeGroup'),
    ['ext:jpg;png', t('search.syntax.ext')],
    ['file:', t('search.syntax.fileOnly')],
    ['folder:', t('search.syntax.folderOnly')],
    ['empty:', t('search.syntax.empty')],
    ['hardlink:', t('search.syntax.hardlink')],
  ],
  [
    t('search.syntax.sizeGroup'),
    ['size:>100mb', t('search.syntax.sizeGreater')],
    ['size:10mb..1gb', t('search.syntax.sizeRange')],
    ['alloc:>500mb', t('search.syntax.alloc')],
  ],
  [
    t('search.syntax.timeGroup'),
    ['dm:7d', t('search.syntax.dmDays')],
    ['dm:today', t('search.syntax.dmToday')],
    ['dm:2025-06', t('search.syntax.dmMonth')],
    ['dm:<2024-01-01', t('search.syntax.dmBefore')],
  ],
  [t('search.syntax.advancedGroup'), ['regex:^img_\\d+', t('search.syntax.regex')]],
];

export function createSearchView() {
  const $ = (id) => document.getElementById(id);
  const input = $('searchInput');
  const results = $('results');
  const grid = $('table');
  const empty = document.querySelector('.empty');
  const shares = $('shares');
  const arrange = setupLayout($);
  let position;
  let lastResponse;
  const summary = $('summary');
  const drawer = $('distribution');
  const context = actionContext('search');
  const request = latest();
  const drawerRequest = latest();
  let pages = new Map();
  let loading = new Set();
  let token = 0;
  let busy = false;
  let queued = false;
  let composition = 'idle';
  let committedText = input.value;
  const retryPage = $('retryPage');
  let pattern = null;
  let selected = -1;
  // Keep only identity across page reordering for the next refresh. Actions still require a full item from the current page.
  let selectedRef = null;
  const selection = () => itemAt(selected) ?? selectedRef;
  let timer = 0;
  /** Directory scope passed from another view */
  let customScope = null;
  // Bind the raw extension to search text alone so changes to filters or type grouping do not invalidate it.
  let rawQuery = null;
  function syncQuery() {
    committedText = input.value;
    if (rawQuery !== null && visibleText(rawQuery) !== input.value) {
      rawQuery = null;
      if (customScope) delete customScope.typeText;
    }
  }
  const isTypeGroup = () => $('scope').value === 'custom' && $('kind').value === 'file'
    && !!customScope?.typeText && visibleText(customScope.typeText) === input.value;

  /** Display drive roots unchanged because they have no basename. */
  const baseName = (path) => path.slice(path.lastIndexOf('\\') + 1) || path;

  const hitAt = (i) => pages.get(Math.floor(i / PAGE))?.[i % PAGE];

  /** Actions require an item description. Placeholders and deleted rows have none. */
  function itemAt(i) {
    const hit = hitAt(i);
    if (!token || !hit || hit.deleted) return null;
    return { ...hit, expectedPath: joinPath(hit.parentPath, hit.name), current: context.capture(), size: state.config.sizeMode === 'logical' ? hit.logicalSize : hit.allocSize };
  }

  function rowHtml(i) {
    const hit = hitAt(i);
    const classes = `row${i === selected ? ' selected' : ''}`;
    if (!hit) return `<div role="row" aria-busy="true" class="${classes} pending" data-i="${i}"></div>`;
    if (hit.deleted) {
      return `<div role="row" class="${classes} deleted" data-i="${i}">${icon('deleted')}<div class="info" role="gridcell">${esc(t('search.deleted'))}</div></div>`;
    }
    const badges = [hit.isLink && t('search.badgeLink'), hit.denied && t('search.badgeDenied'), hit.fuzzy && t('search.badgeFuzzy')]
      .filter(Boolean)
      .map((b) => `<span class="badge">${esc(b)}</span>`)
      .join('');
    const [main, other, otherName] =
      state.config.sizeMode === 'logical'
        ? [hit.logicalSize, hit.allocSize, t('search.allocShort')]
        : [hit.allocSize, hit.logicalSize, t('search.logicalShort')];
    const files = hit.isDir ? `${esc(t('common.filesCount', { count: hit.files }))} · ` : '';
    const path = joinPath(hit.parentPath, hit.name);
    const detail = files + esc(otherName) + ' ' + fmtBytes(other);
    return `<div class="${classes}" id="hit-${i}" data-i="${i}" role="row" aria-rowindex="${i + 2}" aria-selected="${i === selected}" title="${esc(path)}">
      <span role="gridcell" class="filename">
        ${hit.isLink ? icon('link') : hit.isDir ? icon('folder') : fileIcon(hit.name)}
        ${fileNameHtml(hit.name, hit.isDir, (part) => highlight(part, pattern))}${badges}
      </span>
      ${parentCell(hit.parentPath)}
      <span role="gridcell" class="size" title="${detail}">${fmtBytes(main)}</span>
      <span role="gridcell" class="time">${fmtTime(hit.mtime)}</span>
    </div>`;
  }

  const rowHeight = document.documentElement
    ? parseFloat(getComputedStyle(document.documentElement).getPropertyValue('--row')) : 40;
  const list = createVList({ scroller: results, rowHeight, render: rowHtml, visible: load });

  let firstPage = 0;
  let lastPage = 0;
  const inView = (p) => firstPage <= p && p <= lastPage;

  // Responses can arrive out of order. Keep visible and selected pages and evict the farthest page first.
  function cachePage(page, hits) {
    pages.set(page, hits);
    if (pages.size <= CACHE_PAGES) return;
    const center = (firstPage + lastPage) / 2;
    let farthest;
    for (const p of pages.keys()) {
      if (inView(p) || p === Math.floor(selected / PAGE)) continue;
      if (farthest === undefined || Math.abs(p - center) > Math.abs(farthest - center)) farthest = p;
    }
    pages.delete(farthest);
  }

  /** Prefetch near page boundaries without repainting for offscreen responses. */
  function load(first, last) {
    if (!token) return;
    firstPage = Math.floor(first / PAGE);
    lastPage = Math.floor((last - 1) / PAGE);
    const start = Math.floor(Math.max(0, first - PREFETCH_ROWS) / PAGE);
    const end = Math.floor((Math.min(list.total, last + PREFETCH_ROWS) - 1) / PAGE);
    for (let p = start; p <= end; p += 1) {
      if (pages.has(p) || loading.has(p)) continue;
      loading.add(p);
      const session = token;
      api
        .searchSlice(session, p * PAGE, PAGE)
        .then((response) => {
          // The query changed in the meantime.
          if (session !== token) return undefined;
          if (response.staleSession) return refresh();
          cachePage(p, response.hits);
          loading.delete(p);
          if (inView(p)) list.invalidate();
          if (Math.floor(selected / PAGE) === p) showSelected();
          return undefined;
        })
        .catch((error) => {
          if (session !== token) return;
          loading.delete(p);
          if (!inView(p)) return;
          retryPage.hidden = false;
          toast(t('search.readResultsFailed', { error: translateError(error) }));
        });
    }
  }

  retryPage.onclick = () => {
    retryPage.hidden = true;
    list.invalidate();
  };

  function scopeRef() {
    const key = $('scope').value;
    if (!key) return null;
    if (key === 'custom') return customScope?.ref;
    const status = state.statuses.find((s) => String(s.volId) === key);
    return status?.generation
      ? { volId: status.volId, generation: status.generation, entryId: 0 }
      : undefined;
  }

  function renderScopes() {
    const select = $('scope');
    const current = select.value;
    const options = [['', scopeLabel(state.statuses)]];
    for (const s of state.statuses) if (s.generation) options.push([String(s.volId), s.root]);
    if (customScope) options.push(['custom', customScope.label]);
    // Preserve a removed scope. An empty value would search all locations.
    if (current && !options.some(([value]) => value === current)) {
      options.push([current, select.selectedOptions[0]?.title || t('errors.scopeUnavailable')]);
    }
    select.innerHTML = options
      .map(
        ([value, label]) =>
          `<option value="${esc(value)}" title="${esc(label)}">${esc(value ? shortPath(label) : label)}</option>`,
      )
      .join('');
    select.value = current;
    syncScope();
  }

  function syncScope() {
    const scope = $('scope');
    scope.title = scope.selectedOptions[0]?.title || '';
    arrange();
  }

  function panel(open) {
    if (open && drawer.hidden) showPath();
    drawer.hidden = !open;
    $('distributionButton').setAttribute?.('aria-expanded', String(open));
    if (!open) drawerRequest();
    arrange();
  }

  function display(mode, error) {
    const idle = !lastResponse;
    document.querySelector('.status').hidden = idle;
    grid.hidden = !!mode;
    $('distributionButton').disabled = !!mode;
    const [only, other] = state.statuses;
    const folder = only?.generation && !other && !only.scanning && !only.error &&
      !state.volumes.some((v) => v.root.toLowerCase() === only.root.toLowerCase()) ? only : null;
    empty.innerHTML = mode ? emptyContent(mode, error, folder) : '';
    if (mode) panel(false);
    grid.setAttribute?.('aria-rowcount', list.total + 1);
    if (selected < 0) showPath();
    else if (!$('fullPath').hidden && drawer.hidden) showSelected();
    arrange();
  }

  function clear(message) {
    pages = new Map();
    loading = new Set();
    token = 0;
    selected = -1;
    selectedRef = null;
    lastResponse = null;
    retryPage.hidden = true;
    list.reset(0);
    summary.textContent = '';
    const mode = state.statuses.some((s) => s.generation) ? 'ready'
      : state.statuses.some((s) => s.scanning) ? 'scanning' : 'start';
    display(message ? 'error' : mode, message);
  }

  function updateSummary() {
    const logical = state.config.sizeMode === 'logical';
    const heading = t(logical ? 'analyze.sizeLogical' : 'analyze.sizeAllocated');
    $('sizeHeading').textContent = heading;
    if (!lastResponse) return;
    const scope = scopeRef();
    const covered = state.statuses.filter((s) => scope ? scope.volId === s.volId : s.searchable);
    const precision = precisionSummary(covered);
    const syncing = covered.some((s) => s.watch === 'syncing');
    const { total, totalAlloc, totalLogical, elapsedUs } = lastResponse;
    const bytes = fmtBytes(logical ? totalLogical : totalAlloc);
    summary.innerHTML = `<strong>${esc(t('ui.matches', { count: total }))}</strong>
      <span>${esc(heading)} ${bytes}</span>
      ${precision ? `<span class="estimate">${esc(precision)}</span>` : ''}
      ${syncing ? `<span class="estimate">${esc(t('volumes.watch.syncing'))}</span>` : ''}
      ${isTypeGroup() ? `<span>${esc(state.config.exclude.length ? t('space.allFolders') : t('space.group'))}</span>` : ''}`;
    summary.title = t('search.summary', {
      count: total, logical: fmtBytes(totalLogical), alloc: fmtBytes(totalAlloc), ms: fmtDecimal(elapsedUs / 1000),
    });
    arrange();
  }

  // Invalidate the previous session, open menus and pending pages during debounce and new requests.
  function invalidate({ user = true } = {}) {
    if (user) context.change();
    request();
    drawerRequest();
    busy = queued = false;
    token = 0;
    selected = -1;
    selectedRef = null;
    retryPage.hidden = true;
    grid.inert = shares.inert = true;
    showPath();
  }

  function refresh() {
    if (timer) return;
    if (busy) {
      queued = true;
      return;
    }
    return run({ keep: true });
  }

  /** Preserve the viewport on background refresh. The backend relocates the reference among all hits. */
  async function run({ keep = false } = {}) {
    // Filters, examples, refresh and direct searches share this path. Query the final value after composition.
    if (composition === 'active') return;
    composition = 'idle';
    clearTimeout(timer);
    timer = 0;
    if (!keep) invalidate();
    syncQuery();
    const text = input.value;
    const scope = scopeRef();
    const isCurrent = request();
    if (scope === undefined) return clear(t('errors.scopeUnavailable'));
    if ((!text && !scope) || !state.statuses.some((s) => s.generation)) {
      clear();
      return;
    }
    busy = true;
    const previous = selection();
    const first = keep ? windowFor(results.scrollTop, results.clientHeight, list.total, rowHeight).first : 0;
    const offset = Math.floor(first / PAGE) * PAGE;
    try {
      const response = await api.search({
        text: rawQuery ?? text,
        kind: $('kind').value,
        sort: state.config.sort,
        scope,
        scopePath: scope ? ($('scope').value === 'custom' ? customScope.label :
          state.statuses.find((s) => s.volId === scope.volId)?.root) : null,
        selected: previous && refOf(previous),
        typeGroup: isTypeGroup(),
        offset,
        exclude: state.config.exclude,
        limit: keep ? PAGE * 2 : PAGE,
      });
      if (!isCurrent()) return;
      const active = selection();
      const same = (a, b) => a && b && a.volId === b.volId && a.generation === b.generation && a.entryId === b.entryId;
      token = response.token;
      grid.inert = shares.inert = false;
      retryPage.hidden = true;
      pattern = highlightPattern(text);
      pages = new Map();
      for (let i = 0; i < response.hits.length; i += PAGE) {
        pages.set((offset + i) / PAGE, response.hits.slice(i, i + PAGE));
      }
      loading = new Set();
      selected = same(active, previous) ? response.selectedIndex ?? -1 : -1;
      if (active && selected < 0) {
        const local = response.hits.findIndex((h) => same(h, active));
        if (local >= 0) selected = offset + local;
      }
      selectedRef = selected < 0 ? null : refOf(active);
      const { hits, ...summaryData } = response;
      lastResponse = summaryData;
      list.reset(response.total, { keepScroll: keep });
      display(response.total ? '' : 'none');
      updateSummary();
      if (!drawer.hidden) {
        if (!keep) shares.scrollTop = 0;
        await showDistribution();
      }
    } catch (error) {
      if (!isCurrent()) return;
      // Keep an invalid scope selected. Never broaden it automatically to all locations.
      clear(translateError(error));
    } finally {
      if (isCurrent()) {
        busy = false;
        if (queued) {
          queued = false;
          refresh();
        }
      }
    }
  }

  function schedule() {
    invalidate();
    clearTimeout(timer);
    timer = setTimeout(run, DEBOUNCE_MS);
  }

  const hooks = {
    stale() { invalidate({ user: false }); return recheck(); },
    changed: recheck,
  };

  function recheck() {
    emit('entries-changed');
    return refresh();
  }

  function showPath(path) {
    const output = $('fullPath');
    output.hidden = !path;
    output.textContent = visibleText(path || '');
    if (!path) grid.removeAttribute?.('aria-activedescendant');
  }

  function showSelected() {
    const item = itemAt(selected);
    if (!item) return showPath();
    grid.setAttribute('aria-activedescendant', 'hit-' + selected);
    showPath(joinPath(item.parentPath, item.name));
  }

  function select(i) {
    if (!token || !list.total) return;
    selected = Math.max(0, Math.min(i, list.total - 1));
    selectedRef = null;
    showSelected();
    list.reveal(selected);
    list.invalidate();
  }

  // ---------------- Space distribution ----------------

  async function showDistribution() {
    const isCurrent = drawerRequest();
    const session = token;
    if (!session) return;
    try {
      const data = await api.distribution(session, state.config.sizeMode);
      if (!isCurrent() || session !== token) return;
      panel(true);
      const old = searchPosition(results, shares, document.activeElement);
      const rest = data.otherFiles
        ? `<p class="note">${esc(t('search.distributionRest', { size: fmtBytes(data.otherSize), count: data.otherFiles }))}</p>`
        : '';
      const rows = data.dirs.map((d, i) => {
        const path = esc(d.path);
        const inspect = esc(t('actions.analyzeHere'));
        const only = esc(t('search.onlyThisDir'));
        return `<div class="share" data-path="${rawAttr(d.path)}" data-i="${i}">
          <button class="inspect" data-action="analyze" title="${inspect} · ${path}">
            ${icon('folder')}<span class="name"><bdi>${esc(baseName(d.path))}</bdi>${icon('arrow')}</span>
            <b>${fmtBytes(d.size)}</b>
            <progress aria-label="${path}" max="${data.size || 1}" value="${d.size}"></progress>
            <small>${esc(t('common.filesCount', { count: d.files }))}<span>${fmtPercent(d.size, data.size)}</span></small>
            <span class="sr">${inspect} · ${path}</span>
          </button>
          <button data-action="search" title="${only} · ${path}" aria-label="${only} · ${path}">${icon('search')}</button>
        </div>`;
      });
      shares.innerHTML = `<p class="note">${esc(t('search.distributionSummary', { count: data.files, size: fmtBytes(data.size) }))}</p>
        ${rows.join('')}${rest}`;
      if (old.path) restorePosition(old, results, shares, grid);
      shares.onclick = (e) => {
        const button = e.target.closest('button[data-action]');
        if (!button || session !== token) return;
        const dir = data.dirs[button.closest('.share').dataset.i];
        if (button.dataset.action === 'search') {
          panel(false);
          emit('search-in', { ref: refOf(dir), label: dir.path });
        } else {
          emit('analyze-at', { ...refOf(dir), expectedPath: dir.path });
        }
      };
    } catch (error) {
      if (!isCurrent() || session !== token) return;
      panel(false);
      if (error?.code === 'staleGeneration') await run({ keep: true });
      else toast(translateError(error));
    }
  }

  // ---------------- Excluded directories ----------------

  function updateExcludeLabel() {
    const n = state.config.exclude.length;
    $('more').classList?.toggle('filtered', n > 0);
    $('excludeButton').textContent = n ? t('search.excludeDirCount', { count: n }) : t('search.excludeDir');
  }

  function setExclude(names) {
    if (customScope) delete customScope.typeText;
    const seen = new Set();
    const exclude = [];
    for (const name of names.map((n) => n.trim())) {
      if (name && !seen.has(name.toLowerCase())) exclude.push(name);
      seen.add(name.toLowerCase());
    }
    saveConfig({ exclude });
    updateExcludeLabel();
    run();
  }

  function renderExclude(panel) {
    const chips = state.config.exclude.map(
      (n, i) =>
        `<div class="chip"><span>${esc(n)}</span><button type="button" data-remove="${i}">${esc(t('common.remove'))}</button></div>`,
    );
    panel.innerHTML = `${chips.join('')}
      <form><input type="text" placeholder="${esc(t('search.excludePlaceholder'))}" spellcheck="false"><button type="submit">${esc(t('search.excludeAdd'))}</button></form>
      <button type="button" data-presets>${esc(t('search.excludePresets'))}</button>`;
  }

  $('excludeButton').addEventListener('click', (e) => {
    const panel = togglePopover(e.currentTarget);
    if (!panel) return;
    renderExclude(panel);
    panel.addEventListener('click', (event) => {
      const button = event.target.closest('button');
      if (!button) return;
      if (button.dataset.remove !== undefined) {
        setExclude(state.config.exclude.filter((_, i) => i !== Number(button.dataset.remove)));
      } else if (button.dataset.presets !== undefined) {
        setExclude([...state.config.exclude, ...PRESETS]);
      } else {
        return;
      }
      renderExclude(panel);
    });
    panel.addEventListener('submit', (event) => {
      event.preventDefault();
      setExclude([...state.config.exclude, panel.querySelector('input').value]);
      renderExclude(panel);
      panel.querySelector('input').focus();
    });
  });

  // ---------------- Search syntax ----------------

  $('syntaxButton').addEventListener('click', (e) => {
    const anchor = e.currentTarget;
    const panel = togglePopover(anchor);
    if (!panel) return;
    panel.classList.add('syntax');
    const groups = syntax().map(
      ([title, ...rows]) => {
        const note = title === t('search.syntax.sizeGroup') ? t('search.syntaxUnits')
          : title === t('search.syntax.timeGroup') ? t('search.syntaxDate') : '';
        return `<h2>${esc(title)}</h2>${rows
          .map(([text, meaning]) => {
            return `<button type="button" data-example="${esc(text)}"><code>${esc(text)}</code><span>${esc(meaning)}</span></button>`;
          })
          .join('')}${note ? `<p class="note">${esc(note)}</p>` : ''}`;
      },
    );
    panel.innerHTML = `<p class="note">${esc(t('search.syntaxNote'))}</p>${groups.join('')}`;
    // Align the right edge with the button once content and width are known.
    panel.style.left = `${Math.max(4, anchor.getBoundingClientRect().right - panel.offsetWidth)}px`;
    panel.addEventListener('click', (event) => {
      const button = event.target.closest('button[data-example]');
      if (!button) return;
      panel.dispatchEvent(new Event('dismiss'));
      input.focus();
      replaceText(`${committedText.trim()} ${button.dataset.example}`.trim());
      run();
    });
  });

  // ---------------- Events ----------------

  function replaceText(text) {
    composition = 'idle';
    input.value = text;
  }
  $('clearQuery').onclick = () => {
    replaceText('');
    input.focus();
    run();
  };

  function beginComposition() {
    composition = 'active';
    clearTimeout(timer);
    timer = 0;
    invalidate();
  }
  function finishComposition() {
    if (composition !== 'active') return;
    // The final input can precede or follow compositionend. Read the final text after debounce.
    composition = 'ended';
    committedText = input.value;
    schedule();
  }
  function cancelComposition() {
    if (composition !== 'active') return;
    input.value = committedText;
    finishComposition();
  }
  input.addEventListener('compositionstart', beginComposition);
  input.addEventListener('compositionend', finishComposition);
  input.addEventListener('blur', cancelComposition);
  on('view', name => { if (name !== 'search') cancelComposition(); });
  input.addEventListener('input', (e) => {
    if (e.isComposing) {
      // An unchanged trailing value keeps the scheduled query. A new value may indicate a missing composition start.
      if (composition === 'ended' && input.value === committedText) return;
      if (composition !== 'active') beginComposition();
      return;
    }
    composition = 'idle';
    syncQuery();
    schedule();
  });
  $('kind').addEventListener('change', () => { arrange(); run(); });
  $('scope').addEventListener('change', () => {
    syncScope();
    run();
  });
  $('scope').onfocus = () => { if ($('scope').value) showPath($('scope').title); };
  $('scope').onblur = () => showPath();
  shares.onfocusin = (e) => {
    if (e.target.matches(':focus-visible')) showPath(e.target.closest('.share')?.dataset.path);
  };
  shares.onfocusout = () => showPath();
  shares.onkeydown = (e) => {
    const step = { ArrowDown: 1, ArrowUp: -1 }[e.key];
    if (!step) return;
    const buttons = [...shares.querySelectorAll('button')].filter((b) => b.dataset.action === e.target.dataset.action);
    buttons[buttons.indexOf(e.target) + step]?.focus();
    e.preventDefault();
  };
  empty.onclick = (e) => {
    const button = e.target.closest('button');
    if (!button) return;
    const { choice, query } = button.dataset;
    if (choice === 'analyze') {
      const [folder] = state.statuses;
      if (folder?.generation) emit('analyze-at', {
        volId: folder.volId, generation: folder.generation, entryId: 0, expectedPath: folder.root, overview: true,
      });
    } else if (choice === 'drive' || choice === 'folder') emit('choose-' + choice);
    else {
      replaceText(query || '');
      input.focus();
      run();
    }
  };
  $('sort').addEventListener('change', (e) => {
    saveConfig({ sort: e.target.value });
    arrange();
    run();
  });
  function closePanel() {
    panel(false);
    $('distributionButton').focus();
  }
  $('closePanel').onclick = closePanel;
  $('distributionButton').onclick = async () => {
    if (!drawer.hidden) return closePanel();
    await showDistribution();
    if (!drawer.hidden) {
      shares.scrollTop = 0;
      (shares.querySelector('button') || $('closePanel')).focus({ preventScroll: true });
    }
  };

  const rowIndex = (event) => {
    const row = event.target.closest('.row');
    return row ? Number(row.dataset.i) : -1;
  };
  // Toggle classes only. Rebuilding rows could send the two clicks of a double-click to different elements.
  results.addEventListener('mousedown', (e) => {
    const i = rowIndex(e);
    if (i < 0 || !itemAt(i)) return;
    selected = i;
    selectedRef = null;
    for (const row of results.querySelectorAll('.row')) {
      const current = Number(row.dataset.i) === i;
      row.classList.toggle('selected', current);
      row.setAttribute('aria-selected', current);
    }
    showPath();
    e.preventDefault();
    grid.focus({ preventScroll: true });
  });
  results.addEventListener('dblclick', (e) => {
    const item = itemAt(rowIndex(e));
    if (item) actions.open(item, hooks);
  });
  results.addEventListener('contextmenu', (e) => {
    e.preventDefault();
    const item = itemAt(rowIndex(e));
    if (item) actions.entryMenu(item, e.clientX, e.clientY, hooks);
  });

  /** Handle shortcuts with focus in either the search field or the results. */
  window.addEventListener('keydown', (e) => {
    if (state.view !== 'search' || e.isComposing || hasLayer()) return;
    if ((e.key === 'Escape' || (e.altKey && e.key === 'ArrowLeft')) && !drawer.hidden) {
      e.preventDefault();
      closePanel();
      return;
    }
    const typing = e.target === input;
    if (!typing && e.target !== grid && e.target !== results) return;
    const item = itemAt(selected);
    const step = { ArrowDown: 1, ArrowUp: -1, PageDown: list.page(), PageUp: -list.page() }[e.key];
    if (e.key === 'ContextMenu' || (e.shiftKey && e.key === 'F10')) {
      if (!item) return;
      e.preventDefault();
      const row = $('hit-' + selected);
      if (!row) return;
      const rect = row.getBoundingClientRect();
      actions.entryMenu(item, rect.left, rect.bottom, hooks);
      return;
    }
    if (step) {
      if (!results.clientHeight || !$('distributionButton').offsetWidth) return;
      select(selected < 0 ? 0 : selected + step);
    } else if (e.key === 'Enter') {
      if (typing && !drawer.hidden && !$('distributionButton').offsetWidth) {
        panel(false);
        run();
      } else if (item && e.shiftKey) actions.open(item, hooks);
      else if (item) actions.reveal(item, hooks);
      else run();
    } else if (e.key === 'Escape') {
      replaceText('');
      input.focus();
      run();
    } else if (e.ctrlKey && e.code === 'KeyC') {
      // Keep native copy for selected text in the input.
      if (!item || (typing && input.selectionStart !== input.selectionEnd)) return;
      if (e.shiftKey) actions.copyName(item, hooks);
      else actions.copyPath(item, hooks);
    } else if (e.key === 'Delete' && e.target === grid && item) {
      actions.recycle(item, hooks);
    } else {
      return;
    }
    e.preventDefault();
  });

  on('search-in', ({ ref, label, typeText }) => {
    panel(false);
    customScope = { ref, label, typeText };
    renderScopes();
    $('scope').value = 'custom';
    syncScope();
    input.focus();
    run();
  });
  on('search-ext', ({ ref, label, text }) => {
    $('kind').value = 'file';
    rawQuery = text;
    replaceText(visibleText(text));
    emit('search-in', { ref, label, typeText: text });
  });
  on('exclude-changed', () => {
    if (customScope) delete customScope.typeText;
    updateExcludeLabel();
    run();
  });
  on('scan-state', () => {
    if (!state.statuses.some((s) => s.generation)) clear();
  });
  on('index-changed', (changed) => {
    renderScopes();
    // Refresh even for removed locations, retaining the invalid scope to prevent a global search.
    const key = $('scope').value;
    const volId = key === 'custom' ? customScope?.ref.volId : Number(key);
    if (!key || !changed || changed.has(volId)) refresh();
  });
  on('size-mode', () => {
    updateSummary();
    list.invalidate();
    if (!drawer.hidden) showDistribution();
  });

  return {
    remember() {
      position = searchPosition(results, shares, document.activeElement);
    },
    restore() {
      if (position && position.path && !drawer.hidden) restorePosition(position, results, shares, grid);
      else if (!drawer.hidden) $('closePanel').focus();
      else if (position && list.total) restorePosition(position, results, shares, grid);
      else input.focus();
      position = null;
      arrange();
    },
    refreshLanguage() {
      updateSummary();
      renderScopes();
      updateExcludeLabel();
      list.invalidate();
      run({ keep: true });
    },
    init() {
      updateSummary();
      $('sort').value = state.config.sort;
      updateExcludeLabel();
      renderScopes();
      clear();
    },
    focus() {
      if (!drawer.hidden && !$('distributionButton').offsetWidth) panel(false);
      input.focus();
      input.select();
    },
  };
}
