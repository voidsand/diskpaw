const tauri = globalThis.window?.__TAURI__;
const invoke = (command, args) => tauri.core.invoke(command, args);
export const listen = (event, handler) => tauri.event.listen(event, handler);

export const refOf = ({ volId, generation, entryId }) => ({ volId, generation, entryId });

export const displayedRef = (item) => ({ ...refOf(item), expectedPath: item.expectedPath });

const actionRef = (item) => ({ ...displayedRef(item), menuIdentity: item.menuIdentity });

export const api = {
  appInfo: () => invoke('app_info'),
  restartAsAdmin: () => invoke('restart_as_admin'),
  volumesList: () => invoke('volumes_list'),
  pickFolder: () => invoke('pick_folder'),
  diagExport: () => invoke('diag_export'),
  configGet: () => invoke('config_get'),
  configSave: (config, resumeAutoIndex = false) => invoke('config_save', { config, resumeAutoIndex }),
  indexStart: (targets) => invoke('volumes_index_start', { targets }),
  indexCancel: (target) => invoke('volumes_index_cancel', { target }),
  indexProgress: () => invoke('volumes_index_progress'),
  addFolder: (path) => invoke('volumes_add_folder', { path }),
  removeFolder: (volId) => invoke('volumes_remove_folder', { volId }),
  search: (request) => invoke('search_query', { request }),
  searchSlice: (token, offset, limit) => invoke('search_slice', { token, offset, limit }),
  distribution: (token, sizeMode) => invoke('search_distribution', { token, sizeMode }),
  analyzeDir: (dir, sizeMode, sort, offset, limit) =>
    invoke('analyze_dir', { dir, sizeMode, sort, offset, limit }),
  analyzeTreemap: (dir, sizeMode) => invoke('analyze_treemap', { dir, sizeMode }),
  analyzeTypes: (dir, sizeMode) => invoke('analyze_types', { dir, sizeMode }),
  analyzeLargest: (dir, sizeMode, limit) => invoke('analyze_largest', { dir, sizeMode, limit }),
  entryMenuIdentity: (item) => invoke('entry_menu_identity', displayedRef(item)),
  entryPath: (item) => invoke('entry_path', actionRef(item)),
  entryReveal: (item) => invoke('entry_reveal', actionRef(item)),
  entryOpen: (item) => invoke('entry_open', actionRef(item)),
  entryRecycle: (item, expectedPath) =>
    invoke('entry_recycle', { ...refOf(item), expectedPath }),
};

/** Issue sequence numbers to discard stale async results. Only the latest number remains valid. */
export function latest() {
  let current = 0;
  return () => {
    const id = ++current;
    return () => id === current;
  };
}
