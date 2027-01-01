import { icon } from '../icons.js';
import { accuracy, precisionSummary } from '../accuracy.js';
import { t, translateError } from '../i18n.js';
import { api, latest } from '../ipc.js';
import { emit, resumeAutoIndex, saveConfig, state } from '../state.js';
import { clearToast, esc, rawAttr, visibleText, fmtBytes, fmtDecimal, fmtTime, shortPath, toast } from '../ui.js';

const KIND_LABELS = {
  fixed: () => t('volumes.kind.fixed'),
  removable: () => t('volumes.kind.removable'),
  network: () => t('volumes.kind.network'),
  cdRom: () => t('volumes.kind.cdRom'),
  ramDisk: () => t('volumes.kind.ramDisk'),
  unknown: () => t('volumes.kind.unknown'),
};

const POLL_MS = 400;
/** Watchers keep updating counts and status after indexing. */
const LIVE_POLL_MS = 3000;
const WATCH_LABELS = {
  usn: () => t('volumes.watch.usn'),
  directory: () => t('volumes.watch.directory'),
  syncing: () => t('volumes.watch.syncing'),
  broken: () => t('volumes.watch.broken'),
  needsResync: () => t('volumes.watch.needsResync'),
  off: () => t('volumes.watch.off'),
};
const keyOf = (root) => root.toLowerCase();

/** Prefer explicit startup choices. Default network and removable drives to unchecked. */
export const wantsAutoIndex = (volume, choices) => choices[keyOf(volume.root)] ?? volume.autoIndex;

export function startupTargets(volumes, choices, paused) {
  if (paused) return [];
  return volumes.filter((v) => v.ready && wantsAutoIndex(v, choices)).map((v) => v.root);
}

export const needsSync = (s) => !s?.scanning && ['needsResync', 'broken'].includes(s?.watch);

export function indexSignature(statuses) {
  return JSON.stringify(statuses.filter((s) => !s.scanning).map((s) => [
    s.root, s.volId, s.generation, s.revision, s.watch, s.searchable, s.hardlinksDeduplicated, s.unread,
    s.files, s.dirs, s.allocBytes,
  ]));
}

export const pollDelay = (statuses) => statuses.some((s) => s.scanning)
  ? POLL_MS : statuses.length && LIVE_POLL_MS;

export function indexState(s) {
  if (!s) return { name: t('volumes.notIndexed'), action: t('volumes.index') };
  if (s.scanning) return { name: t('space.progress'), action: t('common.cancel') };
  if (s.error) return { name: t('space.error'), action: t('space.retry') };
  return { name: needsSync(s) ? t('space.stale') : t('space.done'), action: t('volumes.rebuildIndex') };
}

export function createVolumesView() {
  const list = document.getElementById('volumes');
  const pause = document.getElementById('indexPause');
  const resume = document.getElementById('resumeIndex');
  const onError = (error) => toast(translateError(error));
  const volumesRequest = latest();
  const progressRequest = latest();
  let volumes = [];
  let statuses = [];
  let structure = '';
  let signature = '';
  let timer = 0;

  function indexText(s) {
    if (!s) return t('volumes.notIndexed');
    if (s.error) {
      const error = translateError(s.error);
      if (!s.generation) return t('volumes.indexFailed', { error });
      return t('volumes.rebuildFailed', { error });
    }
    const counts = t('volumes.counts', {
      files: t('common.filesCount', { count: s.files }),
      dirs: t('common.dirsCount', { count: s.dirs }),
      size: fmtBytes(s.allocBytes),
    });
    if (s.scanning) return t('volumes.indexing', { counts });
    const indexed = t('volumes.indexed', { counts, seconds: fmtDecimal(s.elapsedMs / 1000), watch: WATCH_LABELS[s.watch]() });
    return [indexed, accuracy(s)].filter(Boolean).join(' · ');
  }

  /** Present volumes and custom folders as uniform rows. */
  function rows() {
    const byRoot = new Map(statuses.map((s) => [keyOf(s.root), s]));
    const result = volumes.map((v) => {
      const status = byRoot.get(keyOf(v.root));
      byRoot.delete(keyOf(v.root));
      return { root: v.root, volume: v, status };
    });
    for (const status of byRoot.values()) result.push({ root: status.root, status });
    return result;
  }

  function rowHtml({ root, volume, status: s }) {
    const name = volume?.label ? t('volumes.volumeName', { label: volume.label, root }) : root;
    const { name: label, action } = indexState(s);
    const warning = s?.error || needsSync(s);
    const kind = volume ? KIND_LABELS[volume.driveKind]() : t('volumes.customFolder');
    const capacity = volume?.ready
      ? t('volumes.used', { used: fmtBytes(volume.usedBytes), total: fmtBytes(volume.totalBytes) })
      : volume && t(volume.driveKind === 'network' ? 'volumes.notAutoIndex' : 'volumes.notReady');
    const bar = volume?.ready
      ? `<progress max="${volume.totalBytes || 1}" value="${volume.usedBytes}" aria-label="${esc(t('space.usage'))}"></progress>` : '';
    const choice = volume
      ? `<label class="auto"><input type="checkbox" role="switch" data-auto ${wantsAutoIndex(volume, state.config.autoIndex) ? 'checked' : ''}>${esc(t('volumes.autoIndex'))}</label>`
      : '';
    const canStart = !volume || volume.ready || volume.driveKind === 'network';
    const primary = canStart || s?.scanning
      ? `<button data-action="${s?.scanning ? 'cancel' : 'index'}">${esc(action)}</button>` : '';
    const remove = s && !s.scanning
      ? `<button class="flat" data-action="remove" title="${esc(t('space.safe'))}">${esc(t('space.remove'))}</button>` : '';
    const last = s?.completedAt ? `<span>${esc(t('space.last'))} ${fmtTime(s.completedAt)}</span>` : '';
    const watch = s?.generation
      ? `<span class="${needsSync(s) ? 'warning' : ''}" title="${esc(t('space.watch'))}">${esc(WATCH_LABELS[s.watch]())}</span>` : '';
    const precision = s?.generation ? esc(precisionSummary([s]) || t('space.precise')) : '';
    const details = s?.generation
      ? `<details><summary>${esc(t('space.details'))}</summary><p class="technical"></p></details>` : '';
    return `<li data-root="${rawAttr(root)}">
      <div class="indexTitle">${icon(volume ? 'drive' : 'folder')}
        <bdi tabindex="0" title="${esc(root)}"><span class="short">${esc(shortPath(name, 55))}</span><span class="full">${esc(name)}</span></bdi>
        <span class="phase ${warning ? 'warning' : s ? 'active' : ''}">${s?.scanning ? icon('refresh') : warning ? icon('meta') : s ? icon('check') : ''}${esc(label)}</span>
      </div>
      <div class="indexActions">${primary}${remove}</div>
      <div class="capacity"><span>${esc([kind, volume?.fsName].filter(Boolean).join(' · '))}</span>
        ${bar}${capacity ? `<span>${esc(capacity)}</span>` : ''}${choice}</div>
      <div class="indexMeta"><span class="counts"></span>${last}${watch}<span>${precision}</span></div>
      ${details}
    </li>`;
  }

  function renderPause() {
    const recovery = state.info?.configRecovery;
    pause.hidden = !state.config.autoIndexPaused && !recovery;
    if (pause.hidden) return;
    const protectedFile = recovery && !recovery.backup;
    resume.hidden = document.getElementById('pauseHelp').hidden = !!protectedFile;
    const details = document.getElementById('recoveryDetails');
    details.hidden = !recovery;
    if (protectedFile) details.open = true;
    const targets = startupTargets(volumes, state.config.autoIndex, false);
    const preview = document.getElementById('resumeDrives');
    preview.hidden = !!protectedFile;
    preview.textContent = targets.length
      ? t('volumes.resumeDrives', { drives: targets.join(', ') })
      : t('volumes.resumeNone');
  }

  resume.onclick = async () => {
    resume.disabled = true;
    try {
      if (await resumeAutoIndex()) {
        clearToast();
        document.getElementById('recoveryNotice').hidden = true;
        renderPause();
      }
    } finally {
      resume.disabled = false;
    }
  };

  // Fast polls update counts only to preserve expansion and keyboard focus.
  function render() {
    const current = rows();
    const next = JSON.stringify(current.map(({ root, volume, status: s }) =>
      [root, volume, s?.volId, s?.generation, s?.completedAt, s?.watch, s?.error, s?.scanning, s?.unread, s?.hardlinksDeduplicated]));
    if (next !== structure) {
      structure = next;
      renderPause();
      const opened = new Set([...list.querySelectorAll('details[open]')].map((el) => el.closest('li').dataset.root));
      const active = document.activeElement;
      const previous = active.closest('li')?.dataset.root;
      const drives = document.getElementById('drives');
      const folders = document.getElementById('folders');
      drives.innerHTML = current.filter((r) => r.volume).map(rowHtml).join('');
      folders.innerHTML = current.filter((r) => !r.volume).map(rowHtml).join('');
      document.getElementById('folderHint').hidden = !!folders.children.length;
      for (const li of list.querySelectorAll('li')) {
        if (opened.has(li.dataset.root) && li.querySelector('details')) li.querySelector('details').open = true;
        if (li.dataset.root === previous) {
          const selector = active.dataset.action ? `[data-action="${active.dataset.action}"]` : active.localName;
          (li.querySelector(selector) || li.querySelector('bdi')).focus({ preventScroll: true });
        }
      }
    }
    const elements = list.querySelectorAll('li');
    current.forEach(({ status: s }, i) => {
      if (!s) return;
      const li = elements[i];
      const counts = li.querySelector('.counts');
      counts.classList.toggle('warning', !!s.error);
      counts.textContent = s.error || s.scanning ? visibleText(indexText(s)) : t('volumes.counts', {
        files: t('common.filesCount', { count: s.files }),
        dirs: t('common.dirsCount', { count: s.dirs }),
        size: fmtBytes(s.allocBytes),
      });
      const detail = li.querySelector('.technical');
      if (detail) detail.textContent = accuracy(s);
      if (!s.scanning && !s.error) counts.title = indexText(s);
    });
  }

  async function poll() {
    clearTimeout(timer);
    const isCurrent = progressRequest();
    try {
      const result = await api.indexProgress();
      if (!isCurrent()) return;
      statuses = result;
    } finally {
      // Poll sync, rebuild and accuracy even without a watcher. Retry failures but never let stale requests restart the timer.
      if (isCurrent() && statuses.length) timer = setTimeout(() => poll().catch(onError), pollDelay(statuses));
    }
    const previous = state.statuses;
    const wasScanning = previous.some((s) => s.scanning);
    state.statuses = statuses;
    if (wasScanning !== statuses.some((s) => s.scanning)) emit('scan-state');
    render();
    emit('index-state', statuses.some(needsSync));
    const next = indexSignature(statuses);
    if (next !== signature) {
      signature = next;
      const before = new Map(previous.map(s => [s.volId, indexSignature([s])]));
      const changed = new Set();
      for (const s of statuses) {
        if (before.get(s.volId) !== indexSignature([s])) changed.add(s.volId);
        before.delete(s.volId);
      }
      for (const removed of before.keys()) changed.add(removed);
      emit('index-changed', changed);
    }
  }

  async function refresh() {
    const isCurrent = volumesRequest();
    const result = await api.volumesList();
    if (!isCurrent()) return;
    volumes = result;
    state.volumes = result;
    await poll();
  }

  list.addEventListener('click', async (event) => {
    const button = event.target.closest('button[data-action]');
    if (!button) return;
    const { root } = button.closest('li').dataset;
    button.disabled = true;
    try {
      if (button.dataset.action === 'index') await api.indexStart([root]);
      else if (button.dataset.action === 'cancel') await api.indexCancel(root);
      else await api.removeFolder(statuses.find((s) => keyOf(s.root) === keyOf(root)).volId);
      await poll();
    } catch (error) {
      onError(error);
    } finally {
      button.disabled = false;
    }
  });

  list.addEventListener('change', (event) => {
    if (!event.target.matches('input[data-auto]')) return;
    const { root } = event.target.closest('li').dataset;
    saveConfig({
      autoIndex: { ...state.config.autoIndex, [keyOf(root)]: event.target.checked },
    });
    renderPause();
  });

  return {
    refresh,
    poll,
    focusStale() {
      const stale = rows().findIndex(({ status }) => needsSync(status));
      const row = list.querySelectorAll('li')[stale];
      if (!row) return;
      row.scrollIntoView({ block: 'center' });
      (row.querySelector('[data-action="index"]') || row.querySelector('bdi')).focus({ preventScroll: true });
    },
    refreshLanguage() {
      structure = '';
      render();
    },
    async addFolder(path) {
      await api.addFolder(path);
      await poll();
    },
    /** On first launch, index selected volumes that are ready. */
    async autoIndex() {
      const paused = state.config.autoIndexPaused || state.info?.configRecovery;
      await refresh();
      if (statuses.length) return;
      const targets = startupTargets(volumes, state.config.autoIndex, paused);
      if (targets.length) await api.indexStart(targets);
      await poll();
    },
  };
}
