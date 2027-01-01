import { t, translateError } from './i18n.js';
import { api } from './ipc.js';
import { emit, recycleBlocker, saveConfig, state } from './state.js';
import { beginMenuRequest, confirmDialog, fileSuffix, fmtBytes, openMenu, toast } from './ui.js';

/*
 * `item` contains `{ volId, generation, entryId, parentId, name, isDir, size, files }`. The
 * view supplies `hooks` with `{ stale(), changed() }`.
 */

const stale = (error) => ['staleGeneration', 'pathChanged', 'itemGone', 'folderGone', 'menuRetry', 'menuReplaced', 'identityChanged'].includes(error?.code);
const current = (item) => !item.current || item.current();

function requireCurrent(item) {
  if (!current(item)) throw { code: 'contextChanged' };
}

async function guard(work, hooks) {
  try {
    await work();
  } catch (error) {
    if (stale(error)) {
      toast(error.code === 'staleGeneration' ? t('actions.staleRefreshed') : translateError(error));
      await hooks.stale?.();
    } else {
      toast(translateError(error));
    }
  }
}

async function copy(text) {
  await navigator.clipboard.writeText(text);
  toast(t('actions.copied'));
}

export const reveal = (item, hooks) => guard(() => api.entryReveal(item), hooks);
export const open = (item, hooks) => guard(() => api.entryOpen(item), hooks);
function withPath(item, hooks, then) {
  return guard(async () => {
    requireCurrent(item);
    const path = await api.entryPath(item);
    requireCurrent(item);
    await then(path);
  }, hooks);
}

export const copyPath = (item, hooks) => withPath(item, hooks, copy);
export const copyName = (item, hooks) => withPath(item, hooks, () => copy(item.name));

// Submit one confirmed target at a time to the Shell and retain each result separately.
export function recycleStatus(error) {
  switch (error?.code) {
    case 'recycleAborted': return 'cancelled';
    case 'recycleMovedWarning': return 'warning';
    case 'recycleUnverified': return 'unknown';
    case 'recycleUnsupportedDrive': case 'recycleInvalidTarget': case 'recycleQuota':
    case 'recycleDenied': case 'recycleExpired': case 'recycleBusy': case 'recycleConflict':
    case 'menuRetry': case 'menuReplaced': case 'identityChanged': case 'identityUnavailable': case 'itemGone':
    case 'pathChanged': case 'trailingDotSpace': case 'cannotDeleteRoot':
    case 'staleGeneration': case 'contextChanged': return 'refused';
    default: return 'failed';
  }
}

export function recycleReport(results) {
  // Never report or count success without verification.
  const rows = results.map((row) => {
    const verified = row.status === 'moved' || row.status === 'warning';
    if (!verified) return { ...row, indexUpdate: null };
    if (row.indexUpdate == null || row.indexUpdate === '') return { path: row.path, status: 'unknown' };
    return row;
  });
  const moved = rows.filter((r) => r.status === 'moved' || r.status === 'warning').length;
  const all = rows.every((r) => r.status === 'moved');
  const labels = {
    moved: t('actions.recycled'), warning: t('actions.recycleWarning'), cancelled: t('actions.recycleCancelled'),
    refused: t('actions.recycleRefused'), failed: t('actions.recycleFailure'), unknown: t('actions.recycleUnknown'),
  };
  if (rows.every((row) => row.status === 'cancelled')) return labels.cancelled;
  const lines = rows.map(({ item, path, status, error, indexUpdate }) => {
    if (status === 'cancelled') return labels.cancelled;
    const label = labels[status];
    const reason = item?.menuIdentity && error?.code === 'identityChanged'
      ? t('errors.menuReplaced') : error ? translateError(error) : '';
    if (stale(error) || error?.code === 'contextChanged') {
      return rows.length === 1 ? reason : [path, reason].join(' · ');
    }
    const update = indexUpdate === 'auto' ? t('actions.indexUpdating')
      : indexUpdate === 'syncing' ? t('actions.indexSyncing')
      : indexUpdate === 'rebuild' ? t('actions.indexRebuild')
      : indexUpdate != null ? t('actions.indexUncertain') : '';
    return [path, label, reason, update].filter(Boolean).join(' · ');
  });
  if (!all && moved && moved < results.length) {
    lines.unshift(t('actions.recyclePartial', { moved, total: results.length }));
  }
  return lines.join('  |  ');
}

export function recyclePrompt(prepared) {
  const total = prepared.reduce((sum, row) => sum + row.preview.size, 0);
  const lines = [t('actions.recycleTotal', { count: prepared.length, size: fmtBytes(total) })];
  const paths = prepared.map(({ path }) => path);
  const extensions = prepared.map(({ path, preview }) =>
    preview.directory ? null : fileSuffix(path.slice(path.lastIndexOf('\\') + 1)));
  for (const { preview } of prepared) {
    const detail = preview.directory
      ? t('actions.folderDetail', { count: preview.files, size: fmtBytes(preview.size) })
      : t('actions.fileDetail', { size: fmtBytes(preview.size) });
    lines.push(detail);
  }
  if (prepared.some((row) => row.preview.directory)) lines.push(t('actions.recycleFolderNote'));
  return { title: t('actions.recycleTitle'), paths, lines, extensions, confirmLabel: t('actions.recycle') };
}

export async function recycleItems(items, backend, confirm) {
  const rows = [];
  for (const item of items) {
    const row = { item, path: item.name, indexUpdate: null };
    rows.push(row);
    try {
      requireCurrent(item);
      row.path = item.expectedPath ?? await backend.entryPath(item);
      row.preview = await backend.entryRecycle(item, { action: 'prepare', path: row.path, menuIdentity: item.menuIdentity });
    } catch (error) {
      Object.assign(row, { status: recycleStatus(error), error });
    }
  }
  const ready = rows.filter((row) => row.preview);
  let proceed = false;
  try {
    const changed = ready.some((row) => !current(row.item));
    if (ready.length && !changed) {
      proceed = await confirm(recyclePrompt(ready));
    }
    for (const row of ready) {
      // Release unsubmitted tickets on navigation during preview or query changes while queued after confirmation.
      if (changed || !current(row.item)) {
        row.status = 'refused';
        row.error = { code: 'contextChanged' };
        continue;
      }
      if (!proceed) {
        row.status = 'cancelled';
        continue;
      }
      try {
        const result = await backend.entryRecycle(row.item, { action: 'confirm', path: row.path, ticket: row.preview.ticket });
        row.status = 'moved';
        row.indexUpdate = result?.indexUpdate ?? null;
      } catch (error) {
        Object.assign(row, { status: recycleStatus(error), error });
        if (row.status === 'warning') row.indexUpdate = error.params?.indexUpdate ?? null;
        if (row.status === 'cancelled' || error?.params?.stopQueue) proceed = false;
      }
    }
  } finally {
    for (const row of ready) {
      if (!row.status || row.status === 'cancelled' || row.error?.code === 'contextChanged') {
        await backend.entryRecycle(row.item, { action: 'cancel', ticket: row.preview.ticket }).catch(() => {});
      }
    }
  }
  return rows;
}

export function recycle(item, hooks) {
  return guard(async () => {
    const results = await recycleItems(Array.isArray(item) ? item : [item], api, confirmDialog);
    toast(recycleReport(results), results.every((r) => r.status === 'cancelled') ? 1500 : undefined);
    if (results.some((r) => stale(r.error))) await hooks.stale?.();
    else if (results.some((r) => ['moved', 'warning', 'unknown'].includes(r.status))) await hooks.changed?.();
  }, hooks);
}

/** Parent directory of a path. Preserve the trailing backslash on drive roots. */
export function parentPath(path) {
  const cut = path.lastIndexOf('\\');
  return cut <= 2 ? path.slice(0, cut + 1) : path.slice(0, cut);
}

export function entryMenu(target, x, y, hooks) {
  return guard(async () => {
    if (!current(target)) return;
    const finish = beginMenuRequest(() => current(target));
    let menuIdentity;
    try {
      // An empty string means the menu could not read identity. Omit the field only outside menu actions.
      menuIdentity = await api.entryMenuIdentity(target) ?? '';
    } catch (error) {
      if (finish()) throw error;
      return;
    }
    if (!finish()) return;
    // Identity belongs to this menu only. Never persist it in rows or reuse it for later actions.
    const item = { ...target, menuIdentity };
    const path = item.expectedPath;
    const blocker = recycleBlocker(path);
    const parent = { volId: item.volId, generation: item.generation, entryId: item.parentId };
    const own = { volId: item.volId, generation: item.generation, entryId: item.entryId };
    const dirRef = item.isDir ? own : parent;
    const dirLabel = item.isDir ? path : parentPath(path);
    openMenu(
      [
        { label: t('actions.open'), run: () => open(item, hooks) },
        { label: t('actions.reveal'), run: () => reveal(item, hooks) },
        null,
        { label: t('actions.copyPath'), run: () => copyPath(item, hooks) },
        { label: t('actions.copyName'), run: () => copyName(item, hooks) },
        { label: t('actions.copyParentPath'), run: () => withPath(item, hooks, (p) => copy(parentPath(p))) },
        null,
        { label: t('actions.searchHere'), run: () => withPath(item, hooks, () => emit('search-in', { ref: dirRef, label: dirLabel })) },
        {
          label: item.isDir ? t('actions.analyzeHere') : t('actions.analyzeParentHere'),
          run: () => withPath(item, hooks, () => emit('analyze-at', { ...dirRef, expectedPath: dirLabel })),
        },
        ...(item.isDir
          ? [
              {
                label: t('actions.excludeThisDirName'),
                run: () => withPath(item, hooks, async () => {
                  await saveConfig({ exclude: [...state.config.exclude, item.name] });
                  emit('exclude-changed');
                }),
              },
            ]
          : []),
        null,
        {
          label: t('actions.recycle'),
          disabled: Boolean(blocker),
          hint: blocker,
          run: () => recycle(item, hooks),
        },
      ].map((action) => action && { ...action, run: () => current(item) ? action.run() : toast(t('errors.contextChanged')) }),
      x,
      y,
    );
  }, hooks);
}
