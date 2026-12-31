// The icon set: one hidden sprite, and small <svg> elements that refer to it.
// Drawn on a 16×16 grid with 1.4 px strokes in the text color.

const ICONS = {
  sidebar: '<rect x="2" y="3" width="12" height="10" rx="2"/><path d="M6.2 3v10"/>',
  files: '<path d="M5.5 4.5V3.2c0-.7.5-1.2 1.2-1.2h3.6L13.5 5v5.3c0 .7-.5 1.2-1.2 1.2h-1.1"/><path d="M10.5 6.3 8.8 4.6H3.7c-.7 0-1.2.5-1.2 1.2v7c0 .7.5 1.2 1.2 1.2h5.6c.7 0 1.2-.5 1.2-1.2z"/>',
  search: '<circle cx="7" cy="7" r="4.3"/><path d="m10.3 10.3 3.2 3.2"/>',
  git: '<circle cx="4.5" cy="3.6" r="1.6"/><circle cx="4.5" cy="12.4" r="1.6"/><circle cx="11.5" cy="5.2" r="1.6"/><path d="M4.5 5.2v5.6M11.5 6.8c0 2.4-4.6 1.6-6.6 4"/>',
  problems: '<path d="M8 2.6 14 13H2z" stroke-linejoin="round"/><path d="M8 6.6v3M8 11.3v.1"/>',
  error: '<circle cx="8" cy="8" r="5.6"/><path d="m6 6 4 4M10 6l-4 4"/>',
  file: '<path d="M9.2 2H4.7c-.7 0-1.2.5-1.2 1.2v9.6c0 .7.5 1.2 1.2 1.2h6.6c.7 0 1.2-.5 1.2-1.2V5.3z"/><path d="M9.2 2v3.3h3.3"/>',
  text: '<path d="M9.2 2H4.7c-.7 0-1.2.5-1.2 1.2v9.6c0 .7.5 1.2 1.2 1.2h6.6c.7 0 1.2-.5 1.2-1.2V5.3z"/><path d="M9.2 2v3.3h3.3M5.8 8.2h4.4M5.8 10.8h3"/>',
  code: '<path d="M5.5 4.5 2 8l3.5 3.5M10.5 4.5 14 8l-3.5 3.5"/>',
  braces: '<path d="M6 2.8c-1.6 0-2 .7-2 1.9v1.6C4 7.4 3.5 8 2.4 8 3.5 8 4 8.6 4 9.7v1.6c0 1.2.4 1.9 2 1.9M10 2.8c1.6 0 2 .7 2 1.9v1.6c0 1.1.5 1.7 1.6 1.7-1.1 0-1.6.6-1.6 1.7v1.6c0 1.2-.4 1.9-2 1.9"/>',
  markdown: '<rect x="1.5" y="3.5" width="13" height="9" rx="1.5"/><path d="M4 10V6l1.8 2.2L7.6 6v4M11 6v4M9.5 8.6 11 10l1.5-1.4"/>',
  image: '<rect x="2" y="3" width="12" height="10" rx="1.5"/><circle cx="5.6" cy="6.3" r="1.1"/><path d="m2.5 11.6 3.3-3 2.4 2.1 2.5-2.7 3 3"/>',
  diagram: '<rect x="5.5" y="2" width="5" height="3.5" rx="1"/><rect x="1.8" y="10.5" width="5" height="3.5" rx="1"/><rect x="9.2" y="10.5" width="5" height="3.5" rx="1"/><path d="M8 5.5V8M4.3 10.5V8h7.4v2.5"/>',
  terminal: '<rect x="1.8" y="3" width="12.4" height="10" rx="1.5"/><path d="m4.5 6 2 2-2 2M8.3 10.2h3"/>',
  config: '<path d="M2.5 4.5h6M11.5 4.5h2M2.5 11.5h2M7.5 11.5h6"/><circle cx="10" cy="4.5" r="1.5"/><circle cx="6" cy="11.5" r="1.5"/>',
  data: '<ellipse cx="8" cy="4" rx="5" ry="1.9"/><path d="M3 4v8c0 1 2.2 1.9 5 1.9s5-.9 5-1.9V4M3 8c0 1 2.2 1.9 5 1.9S13 9 13 8"/>',
  lock: '<rect x="3.5" y="7" width="9" height="6.5" rx="1.3"/><path d="M5.5 7V5a2.5 2.5 0 0 1 5 0v2"/>',
  folder: '<path d="M2 4.7c0-.7.5-1.2 1.2-1.2h2.9l1.5 1.7h5.2c.7 0 1.2.5 1.2 1.2v5.2c0 .7-.5 1.2-1.2 1.2H3.2c-.7 0-1.2-.5-1.2-1.2z"/>',
  'folder-open': '<path d="M2 11.5V4.7c0-.7.5-1.2 1.2-1.2h2.7l1.5 1.7h4.4c.7 0 1.2.5 1.2 1.2v.8"/><path d="M2.2 12.3 4 7.9c.1-.4.5-.7 1-.7h8.7c.6 0 1 .6.8 1.1l-1.5 3.8c-.2.4-.5.7-1 .7H2.7c-.5 0-.7-.2-.5-.5z"/>',
  'file-plus': '<path d="M12.5 7.5V5.3L9.2 2H4.7c-.7 0-1.2.5-1.2 1.2v9.6c0 .7.5 1.2 1.2 1.2H7M9.2 2v3.3h3.3M11.7 9.8v4.4M9.5 12h4.4"/>',
  'folder-plus': '<path d="M14 7.5V6.4c0-.7-.5-1.2-1.2-1.2H7.6L6.1 3.5H3.2c-.7 0-1.2.5-1.2 1.2v6.9c0 .7.5 1.2 1.2 1.2h4.3M11.7 9.3v4.4M9.5 11.5h4.4"/>',
  collapse: '<path d="m4.5 3 3.5 3.2L11.5 3M4.5 13 8 9.8l3.5 3.2"/>',
  refresh: '<path d="M13 8a5 5 0 1 1-1.5-3.6L13 5.8"/><path d="M13 2.7v3.1H9.9"/>',
  history: '<path d="M2.8 8a5.2 5.2 0 1 0 1.6-3.8L2.8 5.7"/><path d="M2.8 2.7v3h3M8 5.2V8l2 1.3"/>',
  review: '<path d="M1.8 8S4 3.8 8 3.8 14.2 8 14.2 8 12 12.2 8 12.2 1.8 8 1.8 8z"/><circle cx="8" cy="8" r="1.9"/>',
  blame: '<circle cx="8" cy="5.2" r="2.6"/><path d="M3 13.5c.3-2.6 2.3-4 5-4s4.7 1.4 5 4"/>',
  theme: '<circle cx="8" cy="8" r="5.5"/><path d="M8 2.5a5.5 5.5 0 0 1 0 11z" fill="currentColor"/>',
  commands: '<path d="m3 4.5 3.5 3.5L3 11.5M8 12h5"/>',
  up: '<path d="M8 13V3.5M4 7.3l4-4 4 4"/>',
  down: '<path d="M8 3v9.5M4 8.7l4 4 4-4"/>',
  chevron: '<path d="m6 4 4 4-4 4"/>',
  close: '<path d="m4.3 4.3 7.4 7.4M11.7 4.3l-7.4 7.4"/>',
  pull: '<circle cx="4" cy="3.6" r="1.6"/><circle cx="4" cy="12.4" r="1.6"/><circle cx="12" cy="12.4" r="1.6"/><path d="M4 5.2v5.6M12 10.8V6.2a2 2 0 0 0-2-2H7.4M9 2.4 7.2 4.2 9 6"/>',
  comment: '<path d="M3.4 3h9.2A1.4 1.4 0 0 1 14 4.4v5.2a1.4 1.4 0 0 1-1.4 1.4H7.6L4.8 13.6V11H3.4A1.4 1.4 0 0 1 2 9.6V4.4A1.4 1.4 0 0 1 3.4 3z"/>',
  link: '<path d="M6.5 3.5h-3v9h9v-3M9.2 2.8h4v4M13 3 7.6 8.4"/>',
  more: '<g fill="currentColor" stroke="none"><circle cx="3.5" cy="8" r="1.2"/><circle cx="8" cy="8" r="1.2"/><circle cx="12.5" cy="8" r="1.2"/></g>',
  plus: '<path d="M8 3v10M3 8h10"/>',
  minus: '<path d="M3 8h10"/>',
  discard: '<path d="M3 6.2h6.7a3.3 3.3 0 0 1 0 6.6H6"/><path d="M5.8 3.2 2.8 6.2l3 3"/>',
  fetch: '<path d="M8 2.5v7.2M5 6.9l3 3 3-3M3 13h10"/>',
  replace: '<path d="M3 5h8.5M9 2.5 11.5 5 9 7.5M13 11H4.5M7 8.5 4.5 11 7 13.5"/>',
  keyboard: '<rect x="1.5" y="4" width="13" height="8" rx="1.5"/><path d="M4 6.7h.1M6.7 6.7h.1M9.3 6.7h.1M12 6.7h.1M5 9.5h6"/>',
};

export const ICON_SPRITE = `<svg width="0" height="0" style="position:absolute" aria-hidden="true">${Object.entries(ICONS)
  .map(([name, body]) => `<symbol id="i-${name}" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round">${body}</symbol>`)
  .join('')}</svg>`;

export function icon(name, className = '') {
  return `<svg class="icon ${className}" aria-hidden="true"><use href="#i-${name}"/></svg>`;
}

// Icon and color group for a file, by extension or whole name.
const KINDS = [
  ['code', 'orange', 'rs swift java scala sbt groovy gradle zig'],
  ['code', 'yellow', 'js mjs cjs jsx'],
  ['code', 'blue', 'ts tsx py c h cc cpp cxx hpp hh go dart css scss lua r fs fsx ps1'],
  ['code', 'purple', 'kt kts cs php hs ex exs elm m mm pl jl clj'],
  ['code', 'red', 'rb html htm vue svelte xml erl ml mli'],
  ['braces', 'yellow', 'json jsonc'],
  ['markdown', 'blue', 'md markdown mdx'],
  ['image', 'green', 'png jpg jpeg gif webp bmp ico svg'],
  ['diagram', 'green', 'mmd mermaid'],
  ['terminal', 'green', 'sh bash zsh fish bat cmd makefile justfile dockerfile'],
  ['config', '', 'toml yaml yml ini conf cfg properties env editorconfig gitignore gitattributes npmrc nginx cmake'],
  ['data', 'purple', 'sql csv db sqlite proto graphql'],
  ['lock', '', 'lock'],
  ['text', '', 'txt log rst license readme'],
];
const KIND_BY_EXT = new Map(KINDS.flatMap(([name, color, exts]) => exts.split(' ').map((ext) => [ext, [name, color]])));

export function fileIcon(rel) {
  const name = rel.slice(rel.lastIndexOf('/') + 1).toLowerCase();
  const [glyph, color] = KIND_BY_EXT.get(name.slice(name.lastIndexOf('.') + 1)) || ['file', ''];
  return icon(glyph, color ? `tint-${color}` : 'tint-none');
}
