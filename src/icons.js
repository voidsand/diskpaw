// Outline icons on a shared 24-unit grid. Accept static paths only.
const shapes = {
  search: 'M20.5 20.5 16 16 M18 10.5a7.5 7.5 0 1 1-15 0 7.5 7.5 0 1 1 15 0',
  chart: 'M10 3a9 9 0 1 0 11 11H10Z M14 2v8h8a9 9 0 0 0-8-8Z',
  drive: 'M2 14 5 5h14l3 9v5H2z M2 14h20 M6 16.5h1 M10 16.5h1',
  settings: 'M10 2h4l.7 2.6 2 .9 2.6-1 2 3.6-2 2v3.8l2 2-2 3.6-2.6-1-2 .9L14 22h-4l-.7-2.6-2-.9-2.6 1-2-3.6 2-2v-3.8l-2-2 2-3.6 2.6 1 2-.9Z M15.5 12a3.5 3.5 0 1 1-7 0 3.5 3.5 0 1 1 7 0',
  folder: 'M2 6q0-2 2-2h5l3 3h8q2 0 2 2v9q0 2-2 2H4q-2 0-2-2Z M2 10h20',
  file: 'M5 2h9l5 5v15H5z M14 2v6h5 M9 12h6 M9 16h4',
  image: 'M3 4h18v16H3z M3 17l6-6 5 5 3-3 4 4 M16 8h.1',
  media: 'M3 4h18v16H3z M10 8v8l6-4z',
  archive: 'M3 4h18v5H3z M5 9v11h14V9 M10 13h4',
  link: 'M9 15l6-6 M9 8l3-3a5 5 0 1 1 7 7l-3 3 M8 9l-3 3a5 5 0 1 0 7 7l3-3',
  deleted: 'M3 6h18 M9 6V3h6v3 M6 6l1 15h10l1-15',
  meta: 'M12 7v5m0 4v.2 M22 12a10 10 0 1 1-20 0 10 10 0 1 1 20 0',
  help: 'M9 9a3 3 0 1 1 4 3q-1 .4-1 2 M12 17v.1 M22 12a10 10 0 1 1-20 0 10 10 0 1 1 20 0',
  more: 'M3 7h4m4 0h10 M3 17h10m4 0h4 M11 7a2 2 0 1 1-4 0 2 2 0 1 1 4 0 M17 17a2 2 0 1 1-4 0 2 2 0 1 1 4 0',
  bars: 'M4 3v18 M8 6h13v2H8z M8 12h9v2H8z M8 18h5v2H8z',
  arrow: 'M9 5l7 7-7 7',
  up: 'M12 20V4m-7 7 7-7 7 7',
  refresh: 'M20 10a8 8 0 1 0-1 7M20 4v6h-6',
  list: 'M4 6h1m4 0h11M4 12h1m4 0h11M4 18h1m4 0h11',
  map: 'M3 4h18v16H3z M13 4v16m0-9h8',
  dots: 'M5 12h.5m6.5 0h.5m6.5 0h.5',
  check: 'M4 12l5 5 11-11',
  back: 'M20 12H4m7-7-7 7 7 7',
  close: 'M6 6l12 12M18 6 6 18',
  theme: 'M21 13a9 9 0 1 1-10-10q3 0 5 2 M12 3v18 M15 7v10 M18 9v6',
  language: 'M22 12a10 10 0 1 1-20 0 10 10 0 1 1 20 0 M2 12h20 M12 2q-9 10 0 20 9-10 0-20',
  shield: 'M12 2 4 5v6q0 6 8 11 8-5 8-11V5Z M9 12l2 2 4-5',
  pulse: 'M2 12h5l3-8 4 16 3-8h5',
  sort: 'M3 6h11M3 11h8M3 16h5 M18 5v14m-4-4 4 4 4-4',
};

export const icon = (name) =>
  `<svg class="icon i-${name}" aria-hidden="true" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"><path d="${shapes[name] || shapes.file}"/></svg>`;

export function fileIcon(name) {
  if (/\.(png|jpe?g|webp|gif|heic|svg|psd)$/i.test(name)) return icon('image');
  if (/\.(mp[34]|mov|mkv|wav|avi|flac)$/i.test(name)) return icon('media');
  if (/\.(zip|7z|rar|tar|gz)$/i.test(name)) return icon('archive');
  return icon('file');
}
