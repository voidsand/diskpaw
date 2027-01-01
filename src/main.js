import { installTheme } from './layout.js';
import { icon } from './icons.js';
import { populateLanguages, resolveLanguage, onLanguageChange, setLanguage, t, translateError } from './i18n.js';
import { api, listen } from './ipc.js';
import { emit, on, saveConfig, state } from './state.js';
import { clearToast, visibleText, esc, hasLayer, initLayers, toast } from './ui.js';
import { createAnalyzeView } from './views/analyze.js';
import { createSearchView } from './views/search.js';
import { createVolumesView } from './views/volumes.js';

const $ = (id) => document.getElementById(id);
const report = (error) => toast(translateError(error));
const NAV = { settings: () => t('ui.settings'), search: () => t('nav.search'), analyze: () => t('nav.analyze'), volumes: () => t('nav.volumes') };
const NAV_ICONS = { settings: 'settings', search: 'search', analyze: 'chart', volumes: 'drive' };

let search;
let analyze;
let volumes;

function show(name, drill = false) {
  const from = state.view;
  if (from === 'search' && name !== 'search') search.remember();
  if (name === 'analyze' && from !== name) {
    $('back').hidden = $('whole').hidden = from !== 'search' || !drill;
  }
  if (name !== 'search') $('returnTypes').hidden = true;
  state.view = name;
  for (const view of Object.keys(NAV)) {
    $(`${view}View`).hidden = view !== name;
    const button = document.querySelector(`nav [data-view="${view}"]`);
    button.classList.toggle('active', view === name);
    if (view === name) button.setAttribute('aria-current', 'page');
    else button.removeAttribute('aria-current');
  }
  emit('view', name);
  if (name === 'search' && from !== 'search') search.restore();
  if (name === 'analyze' && !$('back').hidden) $('back').focus();
}

function renderNav() {
  for (const button of document.querySelectorAll('nav [data-view]')) {
    const { view } = button.dataset;
    button.title = NAV[view]();
    button.setAttribute('aria-label', button.title);
    button.innerHTML = `${icon(NAV_ICONS[view])}<span>${esc(NAV[view]())}</span>`;
  }
}

/** Navigation labels depend on appInfo. Redraw them when the language changes. */
function renderChrome() {
  renderNav();
  const { info } = state;
  if (!info) return;
  if (info.configRecovery) {
    const { backup, path, readOnly } = info.configRecovery;
    const file = visibleText(path);
    $('recoveryFile').textContent = readOnly
      ? t('nav.configReadOnly', { path: file })
      : backup
        ? t('nav.configBackup', { path: file, name: visibleText(backup) })
        : t('nav.configProtected', { path: file });
  }
  $('mode').textContent = t(info.isAdmin ? 'nav.modeAdmin' : 'nav.modeStandard');
  $('dropHint').textContent = t(info.isAdmin ? 'nav.dropHintAdmin' : 'nav.dropHint');
  $('dataDir').textContent = info.dataDir
    ? t(info.portableMode ? 'nav.dataDirPortable' : 'nav.dataDirFallback', {
        version: info.version,
        path: visibleText(info.dataDir),
      })
    : t('nav.dataDirNotWritable', { version: info.version });
}

/** Disable the button while its action runs. */
function onClick(id, action) {
  const button = $(id);
  button.addEventListener('click', async () => {
    button.disabled = true;
    try {
      await action();
    } catch (error) {
      report(error);
    } finally {
      button.disabled = false;
    }
  });
}

async function init() {
  // Load settings and translations before rendering any text to avoid flashing another language.
  const [info, config] = await Promise.all([api.appInfo(), api.configGet()]);
  state.info = info;
  state.config = { ...state.config, ...config };
  await installTheme(state.config, saveConfig);
  for (const el of document.querySelectorAll('[data-icon]')) el.innerHTML = icon(el.dataset.icon);
  const language = $('language');
  populateLanguages(language, info.pseudoLocale);
  let selected = config.language || 'auto';
  if (![...language.options].some((o) => o.value === selected)) selected = resolveLanguage(selected);
  try {
    await setLanguage(selected, info.pseudoLocale);
  } catch {
    selected = 'en';
    try {
      await setLanguage(selected);
    } catch {
      document.body.textContent = t('nav.languageFailed');
      return;
    }
    toast(t('nav.languageFailed'));
  }

  for (const button of document.querySelectorAll('nav [data-view]')) {
    button.addEventListener('click', () => show(button.dataset.view));
  }
  $('back').onclick = () => show('search');
  on('choose-drive', () => show('volumes'));
  on('choose-folder', () => $('pickFolder').click());
  // Switch views before letting each view handle navigation.
  on('search-in', () => show('search'));
  on('analyze-at', (ref) => {
    show('analyze', true);
    if (ref.overview) $('whole').hidden = true;
  });
  on('search-ext', () => { $('returnTypes').hidden = false; });
  $('returnTypes').onclick = async () => {
    if (!await analyze.returnToType()) return;
    show('analyze');
    analyze.restoreType();
  };
  on('toast', toast);
  initLayers();

  search = createSearchView();
  analyze = createAnalyzeView();
  volumes = createVolumesView();
  // Recycle receipts reflect the watch at submission only. Follow live availability until a successful rebuild.
  on('entries-changed', () => volumes.poll().catch(report));
  on('index-state', (stale) => { $('syncNotice').hidden = !stale; });
  $('reviewIndex').onclick = () => {
    show('volumes');
    volumes.focusStale();
  };

  onClick('pickFolder', async () => {
    const path = await api.pickFolder();
    if (path) await volumes.addFolder(path);
  });
  onClick('elevate', async () => {
    if ((await api.restartAsAdmin()) === 'cancelled') toast(t('nav.cancelled'));
  });
  onClick('diag', async () => {
    toast(t('nav.diagReport', { path: await api.diagExport() }));
  });

  language.value = selected;
  language.addEventListener('change', async () => {
    const preference = language.value;
    try {
      if (!await setLanguage(preference, info.pseudoLocale)) return;
      selected = preference;
      if (preference !== 'en-XA') await saveConfig({ language: preference });
    } catch {
      language.value = selected;
      toast(t('nav.languageFailed'));
    }
  });
  onLanguageChange(() => {
    clearToast();
    renderChrome();
    search?.refreshLanguage();
    analyze?.refreshLanguage();
    volumes?.refreshLanguage();
  });

  window.addEventListener('keydown', (e) => {
    if (hasLayer() || e.isComposing) return;
    if (e.altKey && e.key === 'ArrowLeft' && state.view === 'search' && !$('returnTypes').hidden) {
      e.preventDefault();
      $('returnTypes').click();
      return;
    }
    if (e.altKey && e.key === 'ArrowLeft' && state.view !== 'search') {
      e.preventDefault();
      show('search');
    }
    if (e.target.closest('nav') && ['ArrowUp', 'ArrowDown'].includes(e.key)) {
      e.preventDefault();
      const buttons = [...document.querySelectorAll('nav button')];
      buttons.at((buttons.indexOf(e.target) + (e.key === 'ArrowUp' ? -1 : 1)) % buttons.length).focus();
    }
    if (e.ctrlKey && (e.code === 'KeyK' || e.code === 'KeyF') && !hasLayer()) {
      e.preventDefault();
      show('search');
      search.focus();
    }
  });
  // Use custom context menus except in input fields, which retain native menus.
  window.addEventListener('contextmenu', (e) => {
    if (!e.target.closest('input[type="search"], input[type="text"]')) e.preventDefault();
  });

  await listen('volumes-changed', () => volumes.refresh().catch(report));
  await listen('tauri://drag-drop', async ({ payload }) => {
    for (const path of payload.paths) await volumes.addFolder(path).catch(report);
  });
  $('elevate').hidden = info.isAdmin;
  renderChrome();
  search.init();
  analyze.init();
  show('search');
  search.focus();
  $('recoveryNotice').hidden = !info.configRecovery && !state.config.autoIndexPaused;
  $('reviewRecovery').onclick = () => {
    show('volumes');
    $('volumesView').scrollTop = 0;
    $('recoveryNotice').hidden = true;
  };
  $('dismissRecovery').onclick = () => { $('recoveryNotice').hidden = true; };
  await volumes.autoIndex();
}

init().catch(async (error) => {
  document.documentElement.dataset.theme ||= 'light';
  // Fall back to English when the catalog is unavailable so errors remain readable.
  try {
    await setLanguage('en');
  } catch {
    /* Use the minimal built-in English message. */
  }
  toast(t('nav.initFailed', { error: translateError(error) }));
});
