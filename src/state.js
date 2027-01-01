import { t, translateError } from './i18n.js';
import { api } from './ipc.js';

/** State shared across views. */
export const state = {
  view: 'search',
  info: null,
  config: {
    logLevel: 'info',
    exclude: [],
    sizeMode: 'allocated',
    sort: 'relevance',
    autoIndex: {},
    autoIndexPaused: false,
    language: 'auto',
    theme: 'auto',
  },
  volumes: [],
  statuses: [],
};

const handlers = new Map();

export function on(name, handler) {
  handlers.set(name, [...(handlers.get(name) ?? []), handler]);
}

export function emit(name, value) {
  for (const handler of handlers.get(name) ?? []) handler(value);
}

// Track only user navigation and query changes. Background refreshes replace data while the backend verifies the original target.
export function actionContext(view) {
  let version = 0;
  const change = () => { version++; };
  on('view', (name) => { if (name !== view) change(); });
  return {
    change,
    capture() {
      const at = version;
      return () => at === version && state.view === view;
    },
  };
}

let saving = Promise.resolve();

/** Persist changes in call order. */
export function saveConfig(patch) {
  Object.assign(state.config, patch, { autoIndexPaused: state.config.autoIndexPaused });
  return queueSave(false);
}

export function resumeAutoIndex() {
  return queueSave(true);
}

function queueSave(resume) {
  const snapshot = structuredClone(state.config);
  saving = saving.then(async () => {
    // Read the pause at execution time so queued preferences cannot undo confirmation or resume after failure.
    snapshot.autoIndexPaused = !resume && state.config.autoIndexPaused;
    await api.configSave(snapshot, resume);
    if (resume) {
      state.config.autoIndexPaused = false;
      state.info.configRecovery = null;
    }
    return true;
  }).catch((error) => {
    // Keep this session's choice and retry on the next explicit save.
    emit('toast', resume ? t('volumes.resumeFailed', { error: translateError(error) })
      : t('nav.sessionOnly', { error: translateError(error) }));
    return false;
  });
  return saving;
}

/** Resolve the containing volume by drive letter for custom folders. */
export function volumeOfPath(path) {
  const lower = path.toLowerCase();
  return state.volumes.find((v) => lower.startsWith(v.root.toLowerCase()));
}

/** Return recycling eligibility or the reason for refusal. The backend checks again. */
export function recycleBlocker(path) {
  const volume = volumeOfPath(path);
  if (!volume) return t('actions.recycleBlockerNetwork');
  if (volume.driveKind !== 'fixed') return t('actions.recycleBlockerRemovable');
  return '';
}
