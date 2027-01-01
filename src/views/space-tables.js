import { t } from '../i18n.js';
import { fileIcon, icon } from '../icons.js';
import { esc, fileNameHtml, rawAttr, fmtBytes, fmtCount, fmtPercent, fmtTime, joinPath } from '../ui.js';
import { parentCell } from './search-layout.js';

const CATEGORY_LABELS = {
  video: () => t('analyze.category.video'),
  image: () => t('analyze.category.image'),
  audio: () => t('analyze.category.audio'),
  archive: () => t('analyze.category.archive'),
  diskImage: () => t('analyze.category.diskImage'),
  program: () => t('analyze.category.program'),
  document: () => t('analyze.category.document'),
  code: () => t('analyze.category.code'),
  other: () => t('analyze.category.other'),
};

export function sortExtensions(rows, { key, descending }) {
  return [...rows].sort((a, b) => {
    const cmp = key === 'ext' ? a.ext.localeCompare(b.ext) : a[key] - b[key];
    return (descending ? -cmp : cmp) || a.ext.localeCompare(b.ext);
  });
}

export function typeTables(data, order) {
  const category = (c) => esc(CATEGORY_LABELS[c.category]());
  const categories = data.categories.map((c, i) =>
    `<li>
      <div><span class="swatch tile${i}"></span><strong>${category(c)}</strong><span>${fmtBytes(c.size)}</span></div>
      <small>${esc(t('common.filesCount', { count: c.files }))}<span>${fmtPercent(c.size, data.size)}</span></small>
    </li>`).join('');
  const segments = data.categories.map((c, i) =>
    `<progress class="tile${i}" value="1" max="1" data-weight="${c.size}" aria-label="${category(c)}"></progress>`).join('');
  const headings = [['ext', t('space.ext')], ['files', t('analyze.sortFiles')], ['size', t('analyze.sortSize')]]
    .map(([key, text]) => {
      const active = order.key === key;
      const direction = order.descending ? 'descending' : 'ascending';
      return `<th aria-sort="${active ? direction : 'none'}">
        <button class="flat" data-order="${key}">${esc(text)}${active ? icon('up') : ''}</button>
      </th>`;
    }).join('');
  const extensions = sortExtensions(data.extensions, order).map((e) => {
    const name = e.ext ? '.' + esc(e.ext) : esc(t('analyze.noExtension'));
    // Commas and semicolons always split ext: values. Quoting would still broaden the search.
    const search = e.ext && e.ext === e.ext.trim() && !/[;,"|]/.test(e.ext);
    const link = search ? `<button class="flat" data-ext="${rawAttr(e.ext)}" title="${esc(t('analyze.searchThisType'))}">${name}${icon('search')}</button>` : name;
    return `<tr><td>${link}</td><td>${fmtCount(e.files)}</td><td>${fmtBytes(e.size)}</td>
      <td><progress value="${e.size}" max="${data.size || 1}" aria-label="${name}"></progress>${fmtPercent(e.size, data.size)}</td></tr>`;
  }).join('');
  return `<div class="byType">
    <section><h2>${esc(t('analyze.categories'))}</h2>
      <div class="stack">${segments}</div><ul>${categories}</ul>
    </section>
    <section><h2>${esc(t('analyze.extensionsHeading', { count: data.extensions.length }))}</h2>
      <table><thead><tr>${headings}<th>${esc(t('space.share'))}</th></tr></thead>
      <tbody>${extensions}</tbody></table>
    </section>
  </div>`;
}

export function largestRows(files, mode) {
  const heading = t(mode === 'logical' ? 'space.files' : 'analyze.sizeAllocated');
  const head = [t('ui.name'), t('ui.folder'), heading, t('ui.modified')]
    .map((label) => `<span role="columnheader">${esc(label)}</span>`).join('');
  const rows = files.map((f, i) => `<div class="entry row" role="row" tabindex="${i ? -1 : 0}" data-i="${i}" data-entry="${f.entryId}" title="${esc(joinPath(f.parentPath, f.name))}">
    <span role="gridcell" class="filename">${fileIcon(f.name)}${fileNameHtml(f.name, false)}</span>
    ${parentCell(f.parentPath)}
    <span role="gridcell" class="size">${fmtBytes(f.size)}</span>
    <span role="gridcell" class="time">${fmtTime(f.mtime)}</span>
  </div>`).join('');
  return `<div role="grid" class="largest" aria-label="${esc(t('analyze.tabLargest'))}"><div class="columns" role="row">${head}</div>${rows}</div>`;
}
