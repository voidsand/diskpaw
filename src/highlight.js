import { esc } from './ui.js';

/** Extract literal terms to highlight, skipping exclusions and filters such as `ext:`. */
export function highlightTerms(query) {
  const terms = [];
  for (const [, negated, quoted, bare] of query.matchAll(/(!?)(?:"([^"]*)"?|([^\s"|()]+))/g)) {
    if (negated) continue;
    if (quoted !== undefined) terms.push(quoted);
    else if (!/^[a-z]{2,}:/i.test(bare)) terms.push(...bare.split(/[*?]/));
  }
  return terms.filter(Boolean);
}

/** Compile once per query. Return `null` if nothing can be highlighted. */
export function highlightPattern(query) {
  const terms = highlightTerms(query)
    .sort((a, b) => b.length - a.length)
    .map((t) => t.replace(/[.*+?^${}()|[\]\\]/g, '\\$&'));
  return terms.length ? new RegExp(`(${terms.join('|')})`, 'giu') : null;
}

/** Return escaped HTML with matches wrapped in `<mark>`. */
export function highlight(text, pattern) {
  if (!pattern) return esc(text);
  return String(text)
    .split(pattern)
    .map((part, i) => (i % 2 ? `<mark>${esc(part)}</mark>` : esc(part)))
    .join('');
}
