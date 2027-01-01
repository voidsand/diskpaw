import { readFileSync, readdirSync } from 'node:fs';
import { schema, validateCatalog } from '../src/locale-schema.js';
import { LANGUAGES } from '../src/i18n.js';

const read = (file) => readFileSync(new URL('../' + file, import.meta.url), 'utf8');
const list = (dir) => readdirSync(new URL('../' + dir, import.meta.url), { recursive: true });
function fail(message) {
  console.error(message);
  process.exitCode = 1;
}

const codes = LANGUAGES.map(({ code }) => code);
if (new Set(codes).size !== codes.length || !codes.includes('en')) fail('Invalid registry');
for (const file of list('src/locales')) {
  if (file.endsWith('.json') && !codes.includes(file.slice(0, -5))) fail('Unregistered: ' + file);
}
const base = new Set(Object.keys(schema));
for (const code of codes) {
  try {
    validateCatalog(code, JSON.parse(read('src/locales/' + code + '.json')));
  } catch (error) {
    fail(code + ' ' + error.message);
  }
}

// Only Rust supplies runtime-composed keys. Require full key tables elsewhere and reject unaudited expressions.
const used = new Set();
for (const file of list('src-tauri/src').filter((f) => f.endsWith('.rs'))) {
  const source = read('src-tauri/src/' + file);
  for (const [, code] of source.matchAll(/AppError::(?:new|with|detail)\(\s*"(\w+)"/g)) used.add('errors.' + code);
}
const html = read('src/index.html');
for (const [, key] of html.matchAll(/data-i18n(?:-\w+)?="([^"]+)"/g)) used.add(key);
function checkMarkup(source, file) {
  for (const [, text] of source.matchAll(/<[a-z][^<>]*>([^<>\n{}]+)</gi)) {
    if (/[\p{L}]/u.test(text) && text !== 'DiskPaw') fail(file + ' literal text: ' + text);
  }
  for (const [, value] of source.matchAll(/\s(?:title|placeholder|aria-label|alt)="([^"]*)"/g)) {
    if (/\p{L}/u.test(value.replace(/\$\{[^}]*\}/g, ''))) fail(file + ' literal attribute: ' + value);
  }
}
checkMarkup(html, 'index.html');
for (const file of list('src').filter((f) => f.endsWith('.js'))) {
  let source = read('src/' + file).replace(/\/\*[\s\S]*?\*\/|^\s*\/\/.*$/gm, '');
  // Only static markup and Rust error codes provide external keys. Both sets were enumerated above.
  if (file === 'i18n.js') {
    if (!source.includes("const key = 'errors.' + error?.code;")) fail('Update error key expansion');
    source = source.replace(/export const LANGUAGES = \[[^\]]+\];/, '')
      .replace("new Option('⟦Þšéûđö⟧', PSEUDO)", '')
      .replace('export function t(key, params = {})', '')
      .replace(/t\(el\.dataset\.i18n(?:Placeholder|Title|Aria)?\)/g, '')
      .replace('return t(key, error.params ?? {});', '');
  }
  for (const [, key] of source.matchAll(/data-i18n(?:-\w+)?=["']([^"']+)["']/g)) used.add(key);
  for (const match of source.matchAll(/\.dataset\.i18n(?:Placeholder|Title|Aria)?\s*=\s*([^;\n]+)/g)) {
    const literal = /^(['"])([\w.]+)\1$/.exec(match[1]);
    if (literal) used.add(literal[2]);
    else fail(file + ' unverified dataset: ' + match[1]);
  }
  for (const match of source.matchAll(/\bt\s*\(/g)) {
    const expr = source.slice(match.index + match[0].length);
    const literal = /^\s*(['"`])([\w.]+)\1\s*[,)]/.exec(expr);
    const choice = /^\s*[\w.]+(?:\s*===\s*['"]\w+['"])?\s*\?\s*(['"`])([\w.]+)\1\s*:\s*(['"`])([\w.]+)\3\s*[,)]/.exec(expr);
    if (literal) used.add(literal[2]);
    else if (choice) { used.add(choice[2]); used.add(choice[4]); }
    else fail(file + ' unverified dynamic key: ' + expr.split('\n')[0]);
  }
  // Collect constants first, then trace literals reaching the UI directly or indirectly.
  const values = new Map();
  for (const [, name, value] of source.matchAll(/\b(?:const|let|var)\s+(\w+)\s*=\s*([^;\n]+)/g)) {
    if (!values.has(name)) values.set(name, []);
    values.get(name).push(value.trim());
  }
  // Expand only top-level conditionals, logic and concatenation. Exclude t(...) keys and function arguments.
  function literalUI(value, seen = new Set()) {
    let quote = '';
    let depth = 0;
    let start = 0;
    const pieces = [];
    for (let i = 0; i < value.length; i++) {
      const c = value[i];
      if (quote) {
        if (c === '\\') i++;
        else if (c === quote) quote = '';
      } else if ("'\"`".includes(c)) quote = c;
      else if ('([{'.includes(c)) depth++;
      else if (')]}'.includes(c) && depth) depth--;
      else if (!depth && ');,]}'.includes(c)) {
        value = value.slice(0, i);
        break;
      } else if (!depth && ['??', '||', '&&'].includes(value.slice(i, i + 2))) {
        pieces.push(value.slice(start, i).trim());
        i++;
        start = i + 1;
      } else if (!depth && c === '?' && !['.', '?'].includes(value[i + 1]) && value[i - 1] !== '?') {
        start = i + 1;
      } else if (!depth && (c === '+' || c === ':')) {
        pieces.push(value.slice(start, i).trim());
        start = i + 1;
      }
    }
    pieces.push(value.slice(start).trim());
    return pieces.some((part) => {
      if (part.startsWith('(') && part.endsWith(')')) return literalUI(part.slice(1, -1), seen);
      const literal = /^(['"`])([\s\S]*?)\1/.exec(part);
      if (literal) return /\p{L}/u.test(literal[2].replace(/\$\{[^}]*\}/g, '').replace(/<[^>]*>/g, ''));
      if (!/^\w+$/.test(part) || seen.has(part)) return false;
      seen.add(part);
      return values.get(part)?.some((v) => literalUI(v, seen)) ?? false;
    });
  }
  const sinks = /(?:\.(?:textContent|innerText|innerHTML|title|placeholder|ariaLabel)\s*=\s*|\b(?:toast|alert|confirm|createTextNode|Option)\(\s*|\b(?:label|title|confirmLabel):\s*|\.setAttribute\(['"](?:title|placeholder|aria-label|alt)['"],\s*)([^\n]+)/g;
  for (const [, value] of source.matchAll(sinks)) {
    if (literalUI(value.trim())) fail(file + ' literal UI: ' + value.trim());
  }
  for (const line of source.split('\n')) {
    if (/<[a-z][\w-]*[\s>]/i.test(line)) checkMarkup(line, file);
    if (file !== 'i18n.js' && /\p{Script=Han}/u.test(line.split('//')[0])) {
      fail(file + ' literal UI: ' + line.trim());
    }
  }
}
for (const key of used) if (!base.has(key)) fail('Undefined: ' + key);
for (const key of base) if (!used.has(key)) fail('Unused: ' + key);
if (!process.exitCode) console.log(codes.join(', ') + ' · ' + base.size + ' keys OK');
