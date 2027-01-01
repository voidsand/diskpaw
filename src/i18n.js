import { validateCatalog } from './locale-schema.js';

/**
 * Keep one JSON catalog per language in `locales/`. Add `locales/<code>.json` and register it
 * in LANGUAGES. Views use `t('section.key', { params })` independently of the selected
 * language.
 */

// Always display each language's name in that language.
export const LANGUAGES = [
  { code: 'zh', label: '中文' },
  { code: 'en', label: 'English' },
];
const FALLBACK = 'en';
const PSEUDO = 'en-XA';
const emergency = {
  nav: { initFailed: 'DiskPaw could not start. {error}', languageFailed: 'Could not load the language pack.' },
  errors: { unknown: 'Operation failed.' },
};
let current = FALLBACK;
let messages = emergency;
let fallbackMessages = emergency;
let revision = 0;
const listeners = new Set();
const formats = new Map();

export const currentLanguage = () => current;
export function onLanguageChange(handler) {
  listeners.add(handler);
  return () => listeners.delete(handler);
}

// Try the full tag, then strip extensions and walk parent tags.
export function resolveLanguage(preference, system = globalThis.navigator?.language, registry = LANGUAGES) {
  const tag = !preference || preference === 'auto' ? system : preference;
  try {
    const locale = new Intl.Locale(tag);
    const parts = locale.baseName.split('-');
    const candidates = [locale.toString()];
    while (parts.length) {
      candidates.push(parts.join('-'));
      parts.pop();
    }
    for (const candidate of candidates) {
      const match = registry.find(({ code }) => code.toLowerCase() === candidate.toLowerCase());
      if (match) return match.code;
    }
  } catch { /* Invalid legacy preference */ }
  return FALLBACK;
}

export function populateLanguages(select, debug) {
  const options = LANGUAGES.map(({ code, label }) => new Option(label, code));
  if (debug) options.push(new Option('⟦Þšéûđö⟧', PSEUDO));
  const auto = new Option('', 'auto');
  auto.dataset.i18n = 'nav.languageAuto';
  select.replaceChildren(auto, ...options);
}

export function formatter(Type, options) {
  const key = JSON.stringify([current, Type.name, options]);
  if (!formats.has(key)) formats.set(key, new Type(current, options));
  return formats.get(key);
}

function pseudo(text) {
  const length = text.replace(/\{\w+\}/g, '').length;
  const accented = text.replace(/\{\w+\}|[a-z]/gi, (part) => {
    if (part.length > 1) return part;
    return 'áƀçđéƒğħíĵķľḿñöþɋŕšţüṽŵẋýž'['abcdefghijklmnopqrstuvwxyz'.indexOf(part.toLowerCase())];
  });
  return '⟦' + accented + '~'.repeat(Math.max(0, Math.round(length * 0.4) - 2)) + '⟧';
}

async function load(code) {
  const response = await fetch(new URL('./locales/' + code + '.json', import.meta.url));
  if (!response.ok) throw new Error(code);
  return validateCatalog(code, await response.json());
}

function lookup(table, key, count) {
  let node = table;
  for (const part of key.split('.')) {
    if (!node || typeof node !== 'object' || !Object.hasOwn(node, part)) return undefined;
    node = node[part];
  }
  if (typeof count === 'number' && node && typeof node === 'object') {
    node = node[formatter(Intl.PluralRules).select(count)] ?? node.other;
  }
  return typeof node === 'string' && node.trim() ? node : undefined;
}

export function t(key, params = {}) {
  const template = lookup(messages, key, params.count) ?? lookup(fallbackMessages, key, params.count)
    ?? lookup(emergency, key, params.count) ?? key;
  const text = current === PSEUDO && !key.endsWith('Example') ? pseudo(template) : template;
  return text.replace(/\{(\w+)\}/g, (whole, name) => {
    if (!Object.hasOwn(params, name)) return whole;
    const value = params[name];
    return typeof value === 'number' && name !== 'code' ? formatter(Intl.NumberFormat).format(value) : String(value);
  });
}

export function applyI18n(root = document) {
  for (const el of root.querySelectorAll('[data-i18n]')) el.textContent = t(el.dataset.i18n);
  for (const el of root.querySelectorAll('[data-i18n-placeholder]')) el.placeholder = t(el.dataset.i18nPlaceholder);
  for (const el of root.querySelectorAll('[data-i18n-title]')) el.title = t(el.dataset.i18nTitle);
  for (const el of root.querySelectorAll('[data-i18n-aria]')) el.setAttribute('aria-label', t(el.dataset.i18nAria));
  document.documentElement.lang = current;
}

// Ignore both success and failure of superseded requests in the UI and settings.
export async function setLanguage(preference, debug = false) {
  const id = ++revision;
  const code = debug && preference === PSEUDO ? PSEUDO : resolveLanguage(preference);
  const source = code === PSEUDO ? FALLBACK : code;
  const [next, fallback] = await Promise.allSettled([
    load(source), source === FALLBACK ? null : load(FALLBACK),
  ]);
  if (id !== revision) return null;
  if (next.status === 'rejected') throw next.reason;
  current = code;
  messages = next.value;
  fallbackMessages = source === FALLBACK ? messages : fallback.value ?? emergency;
  if (globalThis.document) applyI18n();
  for (const handler of listeners) handler(code);
  return code;
}

export function translateError(error) {
  const key = 'errors.' + error?.code;
  if (!lookup(messages, key) && !lookup(fallbackMessages, key)) return t('errors.unknown');
  return t(key, error.params ?? {});
}
