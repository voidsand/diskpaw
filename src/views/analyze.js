import { largestRows, typeTables } from './space-tables.js';
import { columnWidths } from './search-layout.js';
import { spaceToolbar } from './space-toolbar.js';
import { precisionSummary } from '../accuracy.js';
import * as actions from '../actions.js';
import { fileIcon, icon } from '../icons.js';
import { t, translateError } from '../i18n.js';
import { api, displayedRef, latest, refOf } from '../ipc.js';
import { actionContext, emit, on, saveConfig, state } from '../state.js';
import { esc, fileNameHtml, fmtBytes, fmtPercent, fmtTime, joinPath, shortPath, toast } from '../ui.js';
import { createTreemap } from './treemap.js';

const PAGE = 200;
const LARGEST_STEP = 100;
// An empty entryId denotes directory metadata. Treemaps use kind 2 for Other and 3 for metadata.
export function displayName(name, kind) {
  if (kind === 3) return t('analyze.systemMetadata');
  if (kind === 2) return t('analyze.category.other');
  return name;
}

export function createAnalyzeView() {
  const $ = (id) => document.getElementById(id);
  const listing = $('listing');
  const tooltip = $('tooltip');
  const mapPane = $('mapPane');
  const context = actionContext('analyze');
  const request = latest();
  /** Current directory `{ volId, generation, entryId }` */
  let dir = null;
  let tab = 'dirs';
  let sort = 'size';
  let view = null;
  let items = [];
  let tree = null;
  let largestLimit = LARGEST_STEP;
  let dirty = true;
  let types;
  let order = { key: 'size', descending: true };
  let typePosition;
  let restoreAfterLoad = false;
  let selectedEntry;
  let loadVersion = 0;
  let refreshing = false;
  const toolbar = spaceToolbar($, (entryId) => {
    const end = view?.crumbs.findIndex((c) => c.entryId === entryId) ?? -1;
    if (!dir || end < 0) return;
    const expectedPath = view.crumbs.slice(0, end + 1).map((c) => c.name).reduce(joinPath);
    navigate({ ...dir, entryId, expectedPath });
  });
  /** Scroll position per directory */
  const scrolls = new Map();

  const mode = () => state.config.sizeMode;
  const keyOf = (ref) => `${ref.volId}:${ref.generation}:${ref.entryId}:${tab}`;
  const rootRef = (status) => ({ volId: status.volId, generation: status.generation, entryId: 0, expectedPath: status.root });
  const indexed = () => state.statuses.filter((s) => s.generation);

  // ---------------- Entries ----------------

  const listItem = (item) => ({
    ...refOf(dir),
    entryId: item.entryId,
    parentId: dir.entryId,
    expectedPath: joinPath(dir.expectedPath, item.name),
    current: context.capture(),
    name: item.name,
    isDir: item.isDir,
    size: item.size,
    files: item.files,
  });

  /** Follow parent links to build paths. The root name is the full directory path. */
  function nodePath(i) {
    if (i === 0) return tree.name[0];
    return joinPath(nodePath(tree.parent[i]), displayName(tree.name[i], tree.kind[i]));
  }

  /** Other and metadata nodes have no actions. */
  function nodeItem(i) {
    if (!tree || i <= 0 || tree.kind[i] > 1) return null;
    const parent = tree.parent[i];
    return {
      ...refOf(dir),
      entryId: tree.entryId[i],
      expectedPath: nodePath(i),
      current: context.capture(),
      parentId: parent === 0 ? dir.entryId : tree.entryId[parent],
      name: tree.name[i],
      isDir: tree.kind[i] === 1,
      size: tree.size[i],
      files: tree.files?.[i] ?? null,
    };
  }

  const hooks = {
    stale() {
      emit('entries-changed');
      selectedEntry = undefined;
      return load({ keep: true });
    },
    changed() {
      emit('entries-changed');
      return load({ keep: true });
    },
  };

  // The backend rechecks identity and reads directory totals for recycle previews. Never fetch again or assume zero in the treemap.
  // ---------------- Treemap ----------------

  /** Index of the immediate child containing this node. */
  function topOf(i) {
    while (i > 0 && tree.parent[i] !== 0) i = tree.parent[i];
    return i;
  }

  function highlightRow(entryId, className) {
    listing.querySelector('.entry.' + className)?.classList.remove(className);
    if (entryId != null) listing.querySelector(`.entry[data-entry="${Number(entryId)}"]`)?.classList.add(className);
  }

  const treemap = createTreemap({
    pane: mapPane,
    base: $('mapBase'),
    overlay: $('mapOverlay'),
    hover(i, event) {
      if (i < 0) {
        tooltip.hidden = true;
        highlightRow(undefined, 'hover');
        return;
      }
      tooltip.hidden = false;
      tooltip.innerHTML = `<div>${esc(nodePath(i))}</div>
        <div class="note">${fmtBytes(tree.size[i])} · ${fmtPercent(tree.size[i], tree.size[0])}</div>`;
      const box = mapPane.getBoundingClientRect();
      const x = event.clientX - box.left + 12;
      const y = event.clientY - box.top + 12;
      tooltip.style.left = `${Math.max(0, Math.min(x, box.width - tooltip.offsetWidth - 4))}px`;
      tooltip.style.top = `${Math.max(0, Math.min(y, box.height - tooltip.offsetHeight - 4))}px`;
      highlightRow(tree.entryId[topOf(i)] || undefined, 'hover');
    },
    select(i) {
      const top = i > 0 ? topOf(i) : -1;
      const entryId = top > 0 ? tree.entryId[top] : 0;
      selectedEntry = entryId;
      highlightRow(entryId || undefined, 'selected');
      if (entryId && !listing.querySelector('.entry.selected')) revealMissing(entryId);
      listing.querySelector('.entry.selected')?.scrollIntoView({ block: 'nearest' });
    },
    drill(i) {
      if (i <= 0) return;
      if (tree.kind[i] === 0) {
        actions.reveal(nodeItem(i), hooks);
        return;
      }
      // Drill into folder tiles. Virtual tiles have no actions.
      const target = tree.kind[i] === 1 ? i : tree.parent[i];
      if (target > 0 && tree.kind[target] === 1) navigate(displayedRef(nodeItem(target)));
    },
    menu(i, event) {
      const item = nodeItem(i);
      const { clientX, clientY } = event;
      if (item) actions.entryMenu(item, clientX, clientY, hooks);
    },
  });

  // ---------------- Rendering ----------------

  // When sorted by another field, a selected large item may be on an unloaded page. Fetch only that item as needed.
  async function revealMissing(entryId) {
    const version = loadVersion;
    const at = dir;
    try {
      // The treemap is size-limited. Locate items among the largest entries by the same metric instead of rendering the whole tree.
      const data = await api.analyzeDir(at, mode(), 'size', 0, Math.min(1000, view.itemCount));
      if (version !== loadVersion || selectedEntry !== entryId) return;
      const item = data.items.find((row) => row.entryId === entryId);
      if (!item) return;
      listing.querySelector('.pinned')?.remove();
      listing.querySelector('.columns').insertAdjacentHTML('afterend', itemHtml(item, -1));
      const row = listing.querySelector('[data-i="-1"]');
      row.classList.add('pinned', 'selected');
      row.pinnedItem = item;
      listing.scrollTop = 0;
    } catch (error) {
      if (version === loadVersion) toast(translateError(error));
    }
  }

  function itemHtml(item, i) {
    const virtual = item.entryId === null;
    const notes = [
      item.isDir && !virtual ? t('analyze.filesFolders', {
        files: t('common.filesCount', { count: item.files }),
        dirs: t('common.dirsCount', { count: item.dirs }),
      }) : '',
      item.hardlink ? t('analyze.hardlinkNote') : '',
      item.isLink ? t('analyze.link') : '',
      item.denied ? t('analyze.denied') : '',
    ]
      .filter(Boolean)
      .join(' · ');
    const glyph = virtual ? icon('meta') : item.isLink ? icon('link') : item.isDir ? icon('folder') : fileIcon(item.name);
    const rawName = displayName(item.name, virtual ? 3 : 0);
    const name = esc(rawName);
    const detail = notes || fmtTime(item.mtime);
    return `<div class="entry directory" role="row" tabindex="${i === 0 ? 0 : -1}" data-i="${i}" data-entry="${virtual ? '' : item.entryId}" title="${name}">
      <div role="gridcell" class="filename">${glyph}<div class="info">${fileNameHtml(rawName, item.isDir)}<div class="detail" title="${esc(detail)}">${esc(detail)}</div></div></div>
      <span role="gridcell" class="size">${fmtBytes(item.size)}</span>
      <div role="gridcell" class="fraction">
        <progress aria-label="${name}" max="${view.size || 1}" value="${item.hardlink ? 0 : item.size}"></progress>
        <span>${item.hardlink ? '—' : fmtPercent(item.size, view.size)}</span>
      </div>
    </div>`;
  }

  function renderDirs() {
    const head = [t('analyze.sortName'), t('analyze.sortSize'), t('space.share')].map((label) =>
      `<span role="columnheader">${esc(label)}</span>`).join('');
    const more = items.length < view.itemCount
      ? `<button data-more>${esc(t('analyze.loadMoreRemaining', { count: view.itemCount - items.length }))}</button>` : '';
    listing.innerHTML = `<div class="dirGrid" role="grid" aria-label="${esc(t('analyze.tabDirs'))}">
      <div class="columns directory" role="row">${head}</div>${items.map(itemHtml).join('')}</div>${more}`;
    if (!items.length) listing.insertAdjacentHTML('beforeend', `<p class="note">${esc(t('analyze.noFiles'))}</p>`);
  }

  function renderTypes() {
    if (!types.files) {
      listing.innerHTML = `<p class="note">${esc(t('analyze.noFiles'))}</p>`;
      return;
    }
    listing.innerHTML = typeTables(types, order);
    for (const bar of listing.querySelectorAll('[data-weight]')) bar.style.flexGrow = bar.dataset.weight;
  }

  function renderLargest(files) {
    items = files;
    const more = files.length === largestLimit && largestLimit < 1000
      ? `<button data-more>${esc(t('analyze.loadMore'))}</button>` : '';
    listing.innerHTML = files.length ? largestRows(files, mode()) + more
      : `<p class="note">${esc(t('analyze.noFiles'))}</p>`;
    if (files.length) columnWidths(listing);
  }

  function renderPickers() {
    const select = $('root');
    select.innerHTML = indexed()
      .map(
        (s) => `<option value="${s.volId}" title="${esc(s.root)}">${esc(shortPath(s.root))}</option>`,
      )
      .join('');
    select.disabled = !dir;
    if (dir) select.value = String(dir.volId);
    select.title = select.selectedOptions[0]?.title || '';
  }

  // ---------------- Loading ----------------

  /** `keep` preserves the scroll position. */
  async function load({ keep = false } = {}) {
    dirty = false;
    refreshing = true;
    const status = dir && indexed().find((s) => s.volId === dir.volId);
    if (!status || status.generation !== dir.generation) {
      selectedEntry = undefined;
      const next = status ?? indexed()[0];
      dir = next ? rootRef(next) : null;
    }
    renderPickers();
    loadVersion++;
    const previous = keep ? selectedEntry : undefined;
    selectedEntry = undefined;
    $('analysisPath').hidden = true;
    $('dirTools').hidden = tab !== 'dirs' || !dir;
    if (!keep || !dir) {
      $('spaceSummary').textContent = '';
      toolbar([]);
    }
    const container = $('analyzeBody');
    const active = document.activeElement;
    const keyboard = container.contains(active) && active.matches(':focus-visible');
    container.inert = true;
    const isCurrent = request();
    if (!dir) {
      refreshing = false;
      view = null;
      tree = null;
      $('analyzeBody').classList.add('no-map');
      treemap.set(null);
      container.inert = false;
      $('crumbs').innerHTML = '';
      listing.innerHTML = `<div class="empty">${icon('drive')}<p>${esc(t('analyze.noIndexed'))}</p>
        <button class="primary" data-manage>${esc(t('nav.volumes'))}</button></div>`;
      return;
    }
    const at = dir;
    const scroll = keep ? listing.scrollTop : (scrolls.get(keyOf(at)) ?? 0);
    const mapShown = tab === 'dirs';
    $('analyzeBody').classList.toggle('no-map', !mapShown);
    try {
      const [info, content, map] = await Promise.all([
        api.analyzeDir(at, mode(), sort, 0, tab === 'dirs' ? Math.min(1000, Math.max(PAGE, keep ? items.length : 0)) : 0),
        tab === 'types'
          ? api.analyzeTypes(at, mode())
          : tab === 'largest'
            ? api.analyzeLargest(at, mode(), largestLimit)
            : null,
        mapShown ? api.analyzeTreemap(at, mode()) : null,
      ]);
      if (!isCurrent() || at !== dir) return;
      if (keep && tab === 'dirs') {
        const target = Math.min(items.length, info.itemCount);
        while (info.items.length < target) {
          const page = await api.analyzeDir(at, mode(), sort, info.items.length, Math.min(1000, target - info.items.length));
          if (!isCurrent() || at !== dir) return;
          if (!page.items.length) break;
          info.items.push(...page.items);
        }
      }
      view = info;
      container.inert = false;
      toolbar(info.crumbs);
      const precision = precisionSummary(indexed().filter((s) => s.volId === at.volId));
      const total = t('analyze.totalSummary', { size: fmtBytes(view.size), count: view.files });
      $('spaceSummary').innerHTML = `<strong>${esc(total)}</strong><span>${esc(precision)}</span>`;
      if (tab === 'dirs') {
        items = info.items;
        renderDirs();
        tree = map;
        // Use the full root path to build child paths.
        const path = info.crumbs.map((c) => c.name).reduce((a, b) => joinPath(a, b));
        tree.name[0] = path;
        treemap.set(tree);
      } else if (tab === 'types') {
        types = content;
        renderTypes();
      } else {
        renderLargest(content);
      }
      const restored = previous == null ? null : listing.querySelector(`.entry[data-entry="${Number(previous)}"]`);
      if (restored) selectRow(restored);
      listing.scrollTop = scroll;
      if (restoreAfterLoad) {
        restoreAfterLoad = false;
        if (state.view === 'analyze' && tab === 'types') restoreType();
      }
      if (keyboard && state.view === 'analyze' && document.activeElement === document.body) {
        requestAnimationFrame(() => {
          if (!isCurrent() || document.activeElement !== document.body) return;
          const target = keep ? (restored || listing)
            : active === $('mapOverlay') ? active : listing.querySelector('.entry, button');
          (target || $('up')).focus({ preventScroll: keep });
        });
      }
    } catch (error) {
      if (!isCurrent()) return;
      container.inert = false;
      listing.innerHTML = `<p class="note">${esc(translateError(error))}</p>`;
      treemap.set(null);
      tree = null;
      if (['staleGeneration', 'pathChanged', 'folderGone'].includes(error?.code) && at.entryId) {
        toast(translateError(error));
        await goRoot();
        return;
      }
      toast(translateError(error));
    } finally {
      if (isCurrent()) {
        refreshing = false;
        if (dirty && state.view === 'analyze') load({ keep: true });
      }
    }
  }

  function navigate(next, { background = false } = {}) {
    if (!background) context.change();
    if (dir) scrolls.set(keyOf(dir), listing.scrollTop);
    dir = next;
    largestLimit = LARGEST_STEP;
    items = [];
    return load();
  }

  async function goRoot() {
    const status = indexed().find((s) => s.volId === dir?.volId) ?? indexed()[0];
    dir = null;
    if (status) await navigate(rootRef(status), { background: true });
    else await load();
  }

  // ---------------- Events ----------------

  $('root').addEventListener('change', (e) => {
    const status = indexed().find((s) => String(s.volId) === e.target.value);
    if (status) navigate(rootRef(status));
  });
  $('tabs').addEventListener('change', (e) => {
    if (dir) scrolls.set(keyOf(dir), listing.scrollTop);
    context.change();
    tab = e.target.value;
    $('analyzeBody').classList.toggle('types', tab === 'types');
    items = [];
    load();
  });
  $('sizeMode').addEventListener('change', (e) => {
    context.change();
    saveConfig({ sizeMode: e.target.value });
    emit('size-mode');
    load({ keep: true });
  });
  $('refresh').addEventListener('click', () => load({ keep: true }));
  $('dirSort').onchange = (e) => {
    context.change();
    sort = e.target.value;
    load();
  };

  const rowItem = (row) => {
    const item = row.pinnedItem || items[row.dataset.i];
    if (!item || item.entryId === null) return null;
    if (tab === 'dirs') return listItem(item);
    return { ...refOf(dir), ...item, expectedPath: joinPath(item.parentPath, item.name), current: context.capture(), isDir: false, files: 0 };
  };

  listing.addEventListener('click', async (e) => {
    const button = e.target.closest('button');
    if (button?.hasAttribute('data-manage')) return emit('choose-drive');
    if (button?.dataset.order) {
      context.change();
      const key = button.dataset.order;
      order = { key, descending: key === order.key ? !order.descending : key !== 'ext' };
      renderTypes();
      listing.querySelector(`[data-order="${key}"]`).focus();
      return;
    }
    if (button && button.dataset.more !== undefined) {
      if (tab === 'largest') {
        largestLimit += LARGEST_STEP;
        load({ keep: true });
        return;
      }
      const at = dir;
      const version = loadVersion;
      button.disabled = true;
      try {
        const next = await api.analyzeDir(at, mode(), sort, items.length, PAGE);
        if (at !== dir || version !== loadVersion) return;
        items = items.concat(next.items);
        const { scrollTop } = listing;
        renderDirs();
        listing.scrollTop = scrollTop;
      } catch (error) {
        if (version !== loadVersion || at !== dir) return;
        button.disabled = false;
        toast(translateError(error));
      }
      return;
    }
    const ext = e.target.closest('[data-ext]');
    if (ext) {
      const label = view.crumbs.map((c) => c.name).reduce((a, b) => joinPath(a, b));
      typePosition = { source: displayedRef(dir), ext: ext.dataset.ext, scroll: listing.scrollTop, table: ext.closest('section').scrollTop };
      const value = ext.dataset.ext;
      emit('search-ext', { ref: { ...dir }, label, text: /\s/.test(value) ? `ext:"${value}"` : `ext:${value}` });
      return;
    }
    const row = e.target.closest('.entry');
    if (row) {
      if (row === document.activeElement) selectRow(row);
      else row.focus({ preventScroll: true });
    }
  });

  function selectRow(row) {
    const item = rowItem(row);
    listing.querySelector('.entry[tabindex="0"]')?.setAttribute('tabindex', '-1');
    row.tabIndex = 0;
    listing.querySelector('.entry.selected')?.classList.remove('selected');
    row.classList.add('selected');
    selectedEntry = item?.entryId;
    if (tree && tab === 'dirs') {
      treemap.select(tree.entryId.findIndex((id, i) => i > 0 && tree.parent[i] === 0 && id === selectedEntry));
    }
    if (row.matches(':focus-visible')) {
      const output = $('analysisPath');
      output.textContent = [row.title, row.querySelector('.detail')?.textContent].filter(Boolean).join(' · ');
      output.hidden = false;
    }
  }

  listing.addEventListener('focusin', (e) => {
    if (e.target.matches('.entry')) selectRow(e.target);
  });
  listing.addEventListener('focusout', () => { $('analysisPath').hidden = true; });

  listing.addEventListener('keydown', (e) => {
    const row = e.target.closest('.entry, [data-ext]');
    if (!row) return;
    if (['ArrowUp', 'ArrowDown', 'Home', 'End', 'PageUp', 'PageDown'].includes(e.key)) {
      e.preventDefault();
      const rows = [...listing.querySelectorAll('.entry, [data-ext]')];
      const page = Math.max(1, Math.floor(listing.clientHeight / row.offsetHeight) - 1);
      const step = { ArrowUp: -1, ArrowDown: 1, Home: -rows.length, End: rows.length, PageUp: -page, PageDown: page };
      rows[Math.max(0, Math.min(rows.length - 1, rows.indexOf(row) + step[e.key]))].focus();
    } else if (e.key === 'Enter' || e.key === ' ') {
      e.preventDefault();
      if (row.hasAttribute('data-ext')) row.click();
      else activate(row, e.shiftKey);
    } else if (row.matches('.entry')) {
      const item = rowItem(row);
      if (!item) return;
      if (e.ctrlKey && e.code === 'KeyC') {
        if (e.shiftKey) actions.copyName(item, hooks);
        else actions.copyPath(item, hooks);
      } else if (e.key === 'ContextMenu' || (e.shiftKey && e.key === 'F10')) {
        const rect = row.getBoundingClientRect();
        actions.entryMenu(item, rect.x, rect.bottom, hooks);
      } else if (e.key === 'Delete' && tab === 'largest') actions.recycle(item, hooks);
      else return;
      e.preventDefault();
    }
  });

  listing.addEventListener('dblclick', (e) => activate(e.target.closest('.entry'), tab === 'largest'));
  function activate(row, open) {
    const item = row && rowItem(row);
    if (!item) return;
    if (item.isDir) navigate(displayedRef(item));
    else if (open) actions.open(item, hooks);
    else actions.reveal(item, hooks);
  }

  listing.addEventListener('contextmenu', (e) => {
    e.preventDefault();
    const row = e.target.closest('.entry');
    const item = row && rowItem(row);
    if (item) actions.entryMenu(item, e.clientX, e.clientY, hooks);
  });

  on('analyze-at', (ref) => {
    tab = 'dirs';
    $('analyzeBody').classList.remove('types');
    document.querySelector('input[name="tab"][value="dirs"]').checked = true;
    navigate(ref);
  });
  on('index-changed', () => {
    dirty = true;
    if (state.view === 'analyze' && !refreshing) load({ keep: true });
  });
  on('view', (name) => {
    tooltip.hidden = true;
    if (name === 'analyze' && dirty) load({ keep: true });
  });
  function restoreType() {
    if (!typePosition) return;
    if ($('analyzeBody').inert) {
      restoreAfterLoad = true;
      return;
    }
    const button = [...listing.querySelectorAll('[data-ext]')].find((b) => b.dataset.ext === typePosition.ext);
    if (button) {
      listing.scrollTop = typePosition.scroll;
      button.closest('section').scrollTop = typePosition.table;
      button.focus({ preventScroll: true });
    }
    typePosition = null;
  }

  return {
    async returnToType() {
      const source = typePosition?.source;
      if (!source) return false;
      try {
        await api.entryPath(source);
        if (state.view !== 'search' || typePosition?.source !== source) return false;
        if (!dir || keyOf(source) !== keyOf(dir) || source.expectedPath !== dir.expectedPath) {
          dir = source;
          dirty = true;
        }
        return true;
      } catch {
        if (typePosition?.source === source) toast(t('errors.scopeUnavailable'));
        return false;
      }
    },
    restoreType,
    refreshLanguage() {
      load({ keep: true });
    },
    init() {
      toolbar([]);
      document.querySelector(`input[name="sizeMode"][value="${mode()}"]`).checked = true;
    },
  };
}
