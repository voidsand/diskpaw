// Include the locked Windows graph, conservatively retaining build dependencies.
import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { dirname, join } from 'node:path';
import { readFileSync, readdirSync, writeFileSync } from 'node:fs';

const { packages } = JSON.parse(execFileSync('cargo', [
  'metadata', '--format-version', '1', '--locked', '--offline',
  '--manifest-path', 'src-tauri/Cargo.toml', '--filter-platform', 'x86_64-pc-windows-msvc',
], { encoding: 'utf8', maxBuffer: 16 * 1024 * 1024 }));
function reviewed(name, version) {
  const matches = packages.filter(pkg => pkg.name === name);
  if (matches.length !== 1 || matches[0].version !== version) {
    throw new Error('Review pinned notices for ' + name + ' ' + version);
  }
  return matches[0];
}
const loader = reviewed('webview2-com-sys', '0.39.1');
const wrappers = new Set([loader, reviewed('webview2-com', '0.39.1'), reviewed('webview2-com-macros', '0.8.1')]);
const pinyin = reviewed('pinyin', '0.11.0');
// These two crates omit their workspace licenses. Use the shared BSD and standard MPL texts.
const fallback = new Map([
  [reviewed('alloc-stdlib', '0.3.0'), reviewed('alloc-no-stdlib', '3.0.0')],
  [reviewed('selectors', '0.41.0'), reviewed('nucleo-matcher', '0.3.1')],
]);
// Unicode tables are used by regex. Keep the no_std spin notice even on std targets.
const nested = new Map([
  [reviewed('regex-syntax', '0.8.12'), ['src/unicode_tables/LICENSE-UNICODE', '74db5baf44a41b1000312c673544b3374e4198af5605c7f9080a402cec42cfa3']],
  [reviewed('tracing-core', '0.1.37'), ['src/spin/LICENSE', '58545fed1565e42d687aecec6897d35c6d37ccb71479a137c0deb2203e125c79']],
]);
function checked(path, expected) {
  const bytes = readFileSync(path);
  const hash = createHash('sha256').update(bytes).digest('hex');
  if (expected && hash !== expected) throw new Error('Review changed upstream file ' + path);
  return { bytes, hash };
}
checked(join(dirname(loader.manifest_path), 'x64/WebView2LoaderStatic.lib'),
  '89c6b872783b8f6c3cedbff618adb42082d455c615453ae10cfc753f1e8f25d8');
const texts = new Map();
const sources = [];
function reference(component, source, path, expected) {
  const { bytes, hash } = checked(path, expected);
  const text = bytes.toString('utf8');
  if (!text.trim() || !Buffer.from(text).equals(bytes)) throw new Error('Invalid notice ' + source);
  if (!texts.has(text)) texts.set(text, texts.size + 1);
  const id = texts.get(text);
  sources.push({ component, id, source, sha256: hash });
  return id;
}
function files(dir, prefix = '') {
  const result = [];
  for (const entry of readdirSync(join(dir, prefix), { withFileTypes: true })) {
    const rel = prefix + entry.name;
    if (entry.isDirectory()) result.push(...files(dir, rel + '/'));
    else if (/^(licen[sc]e|notice|copying|copyright|authors|unlicen[sc]e|patents|third.party)/i.test(entry.name)) {
      result.push(rel);
    }
  }
  return result.sort();
}
const sdk = 'Microsoft.Web.WebView2/1.0.3800.47';
const sdkRefs = ['LICENSE.txt', 'NOTICE.txt'].map((file, i) => reference(sdk,
  'https://www.nuget.org/packages/' + sdk + ' ' + file, 'third-party/' + sdk + '/' + file, [
    '0af8f1b807512aae39c2ac1aa4d0cae65cabecb6fd554b8439a5162a0d6eca55',
    '106423785c5b7eba0a8e61d1837f2132e9c828e20ad530f565d981c1df60dd90',
  ][i]));
const data = reference('pinyin-data', 'https://github.com/mozillazg/pinyin-data/blob/master/LICENSE',
  'third-party/pinyin-data.txt', '9c048697be2502a16e8bcb282d5d465a07295b2def0ffb05a269c5d39dbe1586');
const lines = [readFileSync('LICENSE', 'utf8').trimEnd(), '', 'THIRD-PARTY NOTICES', '',
  'The components below retain their own licenses. Source links point to the',
  'unmodified crate releases, including the source for MPL-2.0 components.',
  'Numbers in brackets refer to the license texts that follow.', '',
  'Pinyin data | MIT [' + data + '] https://github.com/mozillazg/pinyin-data',
  'Microsoft WebView2 Loader (static x64) | LICENSE.txt and NOTICE.txt [' + sdkRefs.join(', ') + ']',
  'https://www.nuget.org/packages/' + sdk, ''];
const crate = pkg => 'https://crates.io/crates/' + pkg.name + '/' + pkg.version;
for (const pkg of packages) {
  if (!pkg.source && pkg.name === 'diskpaw') continue;
  const component = pkg.name + ' ' + pkg.version;
  const dir = dirname(pkg.manifest_path);
  const docs = files(dir);
  const refs = docs.map(file => {
    if (file.includes('/') && nested.get(pkg)?.[0] !== file) {
      throw new Error('Review nested notice ' + component + '/' + file);
    }
    return reference(component, crate(pkg) + ' ' + file, join(dir, file),
      file.includes('/') ? nested.get(pkg)[1] : undefined);
  });
  if (nested.has(pkg) && !docs.includes(nested.get(pkg)[0])) throw new Error('Missing notice for ' + component);
  if (!refs.length && fallback.has(pkg)) {
    const other = fallback.get(pkg);
    const root = dirname(other.manifest_path);
    for (const file of files(root)) refs.push(reference(component, crate(other) + ' ' + file, join(root, file)));
  }
  if (wrappers.has(pkg)) refs.push(reference(component,
    'https://github.com/wravery/webview2-rs/blob/edc2caf886175ccaebe86078c9cfe1ae2a187328/LICENSE',
    'third-party/webview2-rs.txt', '0dcf41516e608bbcb6cdc5229feb7b86fe4a643b85e7df251133c93408fdac73'));
  if (!pkg.license || !refs.length) throw new Error('Review missing license for ' + component);
  if (pkg === pinyin) refs.push(data);
  if (pkg === loader) refs.push(...sdkRefs);
  lines.push(component + ' | ' + pkg.license + ' [' + refs.join(', ') + ']', crate(pkg));
}
for (const [doc, id] of texts) lines.push('', '[' + id + ']', doc);
writeFileSync(process.argv[2], lines.join('\n') + '\n');
if (process.argv[3]) writeFileSync(process.argv[3], JSON.stringify(sources, null, 2) + '\n');
