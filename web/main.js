import './styles.css';
import 'katex/dist/katex.min.css';
import { invoke } from '@tauri-apps/api/core';
import { getCurrentWindow } from '@tauri-apps/api/window';
import { Compartment, EditorState } from '@codemirror/state';
import { EditorView } from '@codemirror/view';
import {
  toggleComment,
  deleteLine,
  moveLineUp,
  moveLineDown,
  copyLineUp,
  copyLineDown,
  addCursorAbove,
  addCursorBelow,
  undo,
  redo,
  indentWithTab,
} from '@codemirror/commands';
import { openSearchPanel, search, selectNextOccurrence } from '@codemirror/search';
import { startCompletion } from '@codemirror/autocomplete';
import { setDiagnostics } from '@codemirror/lint';

import {
  createTabState,
  applyDiagnosticsToView,
  coverageDecorationsExtension,
  extensionOf,
  isRasterImage,
  isSvg,
  isMarkdown,
  isDiagram,
  isTextTab,
} from './editor.js';
import { parseUnifiedDiff, buildUnifiedDiff, rowsToHtml, rowsToSplitHtml, escapeHtml } from './diff.js';
import { initMarkdown, renderMarkdownTo, renderMermaidTo, configureMermaid, markdownToSafeHtml } from './preview.js';

// ---------------------------------------------------------------------------
// State
// ---------------------------------------------------------------------------

const state = {
  windowId: 'main',
  root: '',
  launchOpenRel: null,
  projectName: '',
  platform: 'macos',
  isMac: true,
  modLabel: '⌘',
  theme: 'dark',
  settings: {
    fontSize: 13,
    sidebarW: 264,
    sidebarOpen: true,
    sidebarTab: 'files',
    splitRatio: 0.5,
    darkOverride: null,
    scrollSync: true,
    wordWrap: false,
    minimap: true,
    indentWidth: 4,
    useTabs: false,
    searchMaxFiles: 3000,
    searchMaxHits: 200,
    autoSave: false,
    pullMode: 'ff-only',
    pushOptions: '',
    coverageReport: null,
  },
  recents: { files: [], folders: [] },
  tree: [],
  treeFilter: '',
  treeCollapsed: new Set(),
  treeSelected: null,
  dragging: null,
  groups: {
    left: { tabs: [], activeId: null },
    right: { tabs: [], activeId: null },
  },
  activeGroup: 'left',
  splitOpen: false,
  activeView: 'editor',
  status: { message: '', kind: 'info' },
  git: null,
  gitBusy: null,
  gitError: null,
  diff: null,
  diffStaged: false,
  diffMode: 'split',
  diffAllText: null,
  history: {
    query: '',
    commits: [],
    selectedHash: null,
    detail: null,
    hasMore: false,
    loading: false,
    compare: null,
    comparePatch: '',
    fileSelected: null,
  },
  blame: null,
  compare: null,
  coverage: {
    data: null,
    visible: true,
    popover: false,
    stale: new Set(),
    loading: false,
    error: null,
    reportPath: null,
  },
  diagnostics: new Map(),
  lspUnavailable: new Map(),
  lspOpen: new Set(),
  lspTokens: 1,
  lspCompletionWaiters: new Map(),
  hover: null,
  signature: null,
  search: {
    query: '',
    replace: '',
    include: '',
    exclude: '',
    matchCase: false,
    wholeWord: false,
    regex: false,
    hits: [],
    summary: null,
    pending: false,
    error: null,
    gen: 0,
    activeId: null,
    cancelling: false,
  },
  lastReplace: { undoId: null, redoId: null },
  palette: null,
  prompt: null,
  modal: null,
  contextMenu: null,
  commitMessage: '',
  commitAmend: false,
  closedTabs: [],
  searchCancelled: false,
  lastCursor: { line: 1, col: 1 },
  sessionSaveTimer: null,
};

let groupDom = {};
let lspTimer = null;
let gitPollTimer = null;
let previewTimer = null;
let lspChangeTimer = null;
let autosaveTimer = null;
let sessionTimer = null;
let hoverTimer = null;
let hoverCoords = { x: 0, y: 0 };
let pendingHoverToken = null;

const invokeSafe = async (cmd, args) => {
  try {
    return await invoke(cmd, args || {});
  } catch (err) {
    throw err;
  }
};

function errMessage(err) {
  if (!err) return 'Unknown error';
  if (typeof err === 'string') return err;
  if (err.message) return err.message;
  if (err.stderr) return err.stderr;
  try {
    return JSON.stringify(err);
  } catch {
    return String(err);
  }
}

function toast(message, kind = 'info', timeout = 2600, action = null) {
  let stack = document.getElementById('toast-stack');
  if (!stack) return;
  const node = document.createElement('div');
  node.className = `toast ${kind === 'error' ? 'error' : ''}`;
  const text = document.createElement('span');
  text.textContent = message;
  node.appendChild(text);
  if (action) {
    const btn = document.createElement('button');
    btn.className = 'btn';
    btn.style.marginLeft = '10px';
    btn.style.height = '22px';
    btn.textContent = action.label;
    btn.addEventListener('click', () => {
      node.remove();
      action.fn?.();
    });
    node.appendChild(btn);
  }
  stack.appendChild(node);
  if (timeout > 0) {
    setTimeout(() => node.remove(), timeout);
  }
}

function setStatus(message, kind = 'info') {
  state.status = { message, kind };
  renderStatusBar();
}

function logError(context, err) {
  console.error(context, err);
  if (err && typeof err === 'object' && err.stderr !== undefined && (err.recovery || err.guidance)) {
    state.gitError = {
      context,
      message: err.message || context,
      stderr: err.stderr || '',
      guidance: err.guidance || '',
      recovery: err.recovery || [],
    };
    renderOverlays();
  } else {
    toast(`${context}: ${errMessage(err)}`, 'error', 5000);
    setStatus(`${context}: ${errMessage(err)}`, 'error');
  }
}

function basename(rel) {
  return rel.split('/').pop() || rel;
}

function dirname(rel) {
  const idx = rel.lastIndexOf('/');
  return idx >= 0 ? rel.slice(0, idx) : '';
}

function joinRel(dir, name) {
  return dir ? `${dir}/${name}` : name;
}

function normalizeRelInput(input) {
  let s = String(input || '').trim().replaceAll('\\', '/');
  if (!s) throw new Error('Enter a name');
  if (s.startsWith('/')) throw new Error('Use a path relative to the workspace');
  const parts = [];
  for (const part of s.split('/')) {
    if (!part || part === '.') continue;
    if (part === '..') throw new Error('Path cannot contain ..');
    if (part.trimEnd().replace(/[. ]+$/, '').toLowerCase() === '.git') throw new Error('Cannot modify .git');
    parts.push(part);
  }
  if (!parts.length) throw new Error('Enter a name');
  return parts.join('/');
}

function fuzzyScore(query, target) {
  if (!query) return 1;
  const q = query.toLowerCase();
  const t = target.toLowerCase();
  if (t.includes(q)) {
    const idx = t.indexOf(q);
    return 1000 - idx * 2 - (t.length - q.length) * 0.1;
  }
  let qi = 0;
  let score = 0;
  let last = -2;
  for (let i = 0; i < t.length && qi < q.length; i++) {
    if (t[i] === q[qi]) {
      score += last === i - 1 ? 8 : 2;
      if (i === 0 || '/_.- '.includes(t[i - 1])) score += 4;
      last = i;
      qi++;
    }
  }
  return qi === q.length ? score - (t.length - q.length) * 0.15 : -1;
}

// ---------------------------------------------------------------------------
// Tab helpers
// ---------------------------------------------------------------------------

function findTab(id) {
  for (const group of ['left', 'right']) {
    const tab = state.groups[group].tabs.find((t) => t.id === id);
    if (tab) return tab;
  }
  return null;
}

function activeTab(group = state.activeGroup) {
  const g = state.groups[group];
  return g.tabs.find((t) => t.id === g.activeId) || null;
}

function allTabs() {
  return [...state.groups.left.tabs, ...state.groups.right.tabs];
}

let tabSeq = 1;
function newTabId() {
  return `tab-${tabSeq++}`;
}

function tabKindFor(rel) {
  if (isRasterImage(rel)) return 'image';
  if (isSvg(rel)) return 'svg';
  if (isMarkdown(rel)) return 'markdown';
  if (isDiagram(rel)) return 'diagram';
  return 'text';
}

function languageLabel(rel) {
  const ext = extensionOf(rel);
  if (!ext) return 'Plain Text';
  const names = {
    rs: 'Rust', py: 'Python', js: 'JavaScript', mjs: 'JavaScript', cjs: 'JavaScript', jsx: 'JavaScript JSX',
    ts: 'TypeScript', tsx: 'TypeScript JSX', json: 'JSON', jsonc: 'JSONC', md: 'Markdown', markdown: 'Markdown',
    html: 'HTML', htm: 'HTML', css: 'CSS', scss: 'SCSS', xml: 'XML', svg: 'SVG', yaml: 'YAML', yml: 'YAML',
    toml: 'TOML', sh: 'Shell', bash: 'Shell', zsh: 'Shell', go: 'Go', c: 'C', h: 'C', cpp: 'C++', cc: 'C++',
    hpp: 'C++', java: 'Java', kt: 'Kotlin', rb: 'Ruby', php: 'PHP', lua: 'Lua', sql: 'SQL', md2: 'Markdown',
  };
  return names[ext] || ext.toUpperCase();
}

function lineEndingLabel(text) {
  return String(text || '').includes('\r\n') ? 'CRLF' : 'LF';
}

function isDirty(tab) {
  if (!tab || tab.kind === 'image') return false;
  return tab.text !== tab.savedText;
}

function markDirty(tab) {
  if (!tab) return;
  if (tab.kind === 'image') {
    tab.dirty = false;
    return;
  }
  const dirty = tab.text !== tab.savedText;
  if (tab.dirty !== dirty) {
    tab.dirty = dirty;
    renderTabStrips();
  }
  if (dirty && state.settings.autoSave && tab.kind !== 'image') {
    clearTimeout(autosaveTimer);
    autosaveTimer = setTimeout(() => {
      const active = activeTab();
      if (active && active.kind !== 'image' && active.dirty) saveTab(active, { quiet: true });
    }, 1000);
  }
  scheduleSessionSave();
}

function groupOfTab(tab) {
  return state.groups.left.tabs.includes(tab) ? 'left' : state.groups.right.tabs.includes(tab) ? 'right' : null;
}

function ensureGroupEditor(group) {
  const dom = groupDom[group];
  if (!dom) return null;
  if (!dom.view) {
    dom.view = new EditorView({
      state: EditorState.create({ doc: '' }),
      parent: dom.editorPane,
    });
    dom.view.scrollDOM.addEventListener('scroll', () => onEditorScroll(group), { passive: true });
  }
  return dom.view;
}

function createStateForTab(tab) {
  tab._coverageComp = new Compartment();
  const callbacks = {
    complete: async (context) => {
      const t = findTab(tab.id);
      if (!t || t.kind === 'image') return null;
      const text = context.state.doc.toString();
      const pos = context.pos;
      const prefixMatch = context.matchBefore(/[\w$]*/);
      if (!context.explicit && (!prefixMatch || prefixMatch.from === prefixMatch.to)) {
        // Member access auto-trigger after a dot.
        const before = text.slice(0, pos);
        if (!before.endsWith('.') && !before.endsWith('::')) return null;
      }
      const ctx = await invoke('heuristic_context', { text, anchor: pos, focus: pos });
      if (!ctx.prefix && !context.explicit) {
        const before = text.slice(0, pos);
        if (!before.endsWith('.') && !before.endsWith('::')) return null;
      }
      const items = await invoke('heuristic_completions', { text, rel: t.rel, prefix: ctx.prefix });
      let lspItems = [];
      if (state.lspOpen.has(t.rel)) {
        lspItems = await requestLspCompletions(t, text, pos);
      }
      const options = [];
      const seen = new Set();
      for (const item of [...lspItems, ...items]) {
        const label = item.label;
        if (!label || seen.has(label + '|' + (item.detail || ''))) continue;
        seen.add(label + '|' + (item.detail || ''));
        options.push({
          label,
          detail: item.detail || undefined,
          type: item.kind || 'symbol',
          apply: item.insertText || item.label,
          boost: item.kind === 'snippet' ? 1 : 0,
        });
      }
      if (!options.length) return null;
      return { from: ctx.start, options, validFor: /^[\w$]*$/ };
    },
    onChange: (update) => {
      const t = findTab(tab.id);
      if (!t) return;
      t.cmState = update.state;
      t.text = update.state.doc.toString();
      markDirty(t);
      schedulePreview(tab.id);
      scheduleLspChange(t);
      state.coverage.stale.add(t.rel);
      updateCoverageForTab(t);
      scheduleMinimap();
    },
    onCursor: (update) => {
      const t = findTab(tab.id);
      if (!t) return;
      t.cmState = update.state;
      if (groupOfTab(t) === state.activeGroup && state.groups[state.activeGroup].activeId === t.id) {
        updateCursorStatus(update.state);
        scheduleSignature(t, update.state);
      }
    },
    onFocus: () => {
      const t = findTab(tab.id);
      if (!t) return;
      const g = groupOfTab(t);
      if (g && state.activeGroup !== g) {
        state.activeGroup = g;
      }
    },
    onState: (update) => {
      const t = findTab(tab.id);
      if (!t) return;
      t.cmState = update.state;
      const { anchor, head } = update.state.selection.main;
      t.lastSelection = { anchor, head };
      if (update.geometryChanged && !update.docChanged) scheduleMinimap();
    },
    keymap: [
      { key: 'Mod-s', run: () => { const t = activeTab(); if (t) saveTab(t); return true; } },
      { key: 'Mod-Shift-s', run: () => { const t = activeTab(); if (t) saveTabAs(t); return true; } },
    ],
  };
  tab.cmState = createTabState({
    text: tab.text,
    rel: tab.rel,
    wordWrap: state.settings.wordWrap,
    indentWidth: state.settings.indentWidth,
    useTabs: state.settings.useTabs,
    callbacks,
    coverageComp: tab._coverageComp,
  });
  tab._callbacks = callbacks;
}

let minimapFrame = 0;

function scheduleMinimap() {
  if (!state.settings.minimap || minimapFrame) return;
  minimapFrame = requestAnimationFrame(() => {
    minimapFrame = 0;
    drawMinimapForGroup('left');
    drawMinimapForGroup('right');
  });
}

function updateCursorStatus(docState) {
  const sel = docState.selection.main;
  const line = docState.doc.lineAt(sel.head);
  state.lastCursor = {
    line: line.number,
    col: sel.head - line.from + 1,
    selected: Math.abs(sel.to - sel.from),
  };
  const el = document.getElementById('status-cursor');
  if (el) el.textContent = `Ln ${state.lastCursor.line}, Col ${state.lastCursor.col}`;
}

function schedulePreview(tabId) {
  clearTimeout(previewTimer);
  previewTimer = setTimeout(() => {
    const tab = findTab(tabId);
    if (!tab) return;
    const group = groupOfTab(tab);
    if (!group || state.groups[group].activeId !== tab.id) return;
    // Only the preview pane depends on the text; the editor already shows it.
    if (groupDom[group].preview.style.display !== 'none') renderPreviewForGroup(group);
  }, 220);
}

function scheduleLspChange(tab) {
  if (!tab || !isTextTab(tab.rel)) return;
  if (!state.lspOpen.has(tab.rel)) {
    openLspDocument(tab);
  }
  clearTimeout(lspChangeTimer);
  lspChangeTimer = setTimeout(() => {
    if (!state.lspOpen.has(tab.rel)) return;
    invoke('lsp_change', { root: state.root, rel: tab.rel, text: tab.text }).catch(() => {});
  }, 260);
}

function scheduleSignature(tab, docState) {
  if (!tab || !['rust', 'python', 'javascript', 'typescript', 'java', 'go', 'cpp'].includes(extensionOf(tab.rel))) {
    hideSignature();
    return;
  }
  const sel = docState.selection.main;
  const text = docState.doc.toString();
  const caret = sel.head;
  if (caret > 0 && !['(', ','].includes(text[caret - 1] || '')) {
    if (!state.signature) return;
    hideSignature();
    return;
  }
  invoke('heuristic_signature', { text, rel: tab.rel, caret })
    .then((sig) => {
      if (!sig) {
        hideSignature();
        return;
      }
      state.signature = sig;
      renderSignature();
    })
    .catch(() => {});
}

function hideSignature() {
  if (!state.signature) return;
  state.signature = null;
  document.getElementById('signature-card')?.remove();
}

function renderSignature() {
  let el = document.getElementById('signature-card');
  if (!state.signature) {
    el?.remove();
    return;
  }
  if (!el) {
    el = document.createElement('div');
    el.id = 'signature-card';
    el.className = 'signature-card';
    document.body.appendChild(el);
  }
  const sig = state.signature;
  const params = sig.params
    .map((p, i) => (i === sig.activeParam ? `<strong>${escapeHtml(p)}</strong>` : escapeHtml(p)))
    .join(', ');
  el.innerHTML = `${escapeHtml(sig.name)}(${params})${sig.returnType ? ` → ${escapeHtml(sig.returnType)}` : ''}`;
}

// ---------------------------------------------------------------------------
// Shell
// ---------------------------------------------------------------------------

function createShell() {
  const app = document.getElementById('app');
  app.innerHTML = `
    <div class="topbar">
      <span class="brand"><span class="brand-dot"></span>Tinta</span>
      <button class="icon-btn" data-action="toggle-sidebar" title="Toggle sidebar (${modKey('B')})">☰</button>
      <span class="topbar-title" id="project-title"></span>
      <span class="topbar-spacer"></span>
      <button class="icon-btn" data-action="open-file" title="Open file">Open File</button>
      <button class="icon-btn" data-action="open-folder" title="Open folder">Open Folder</button>
      <button class="icon-btn" data-action="show-history" title="Git history">History</button>
      <button class="icon-btn" data-action="toggle-theme" title="Toggle light / dark theme">◐</button>
      <button class="icon-btn" data-action="command-palette" title="Command palette (${modKey('Shift+P')})">⌘ Commands</button>
    </div>
    <div class="body-row">
      <aside class="sidebar" id="sidebar"></aside>
      <div class="sidebar-grip" id="sidebar-grip"></div>
      <main class="main-pane" id="main-pane">
        <div id="editor-groups" style="display:flex;flex:1;min-width:0;min-height:0"></div>
        <div id="view-root" style="display:none;flex:1;min-width:0;min-height:0"></div>
      </main>
    </div>
    <div class="statusbar" id="statusbar"></div>
    <div id="overlays"></div>
    <div id="toast-stack" class="toast-stack"></div>
    <div id="context-menu-root"></div>
  `;
  buildEditorGroups();
  wireGlobalEvents();
}

function buildEditorGroups() {
  const root = document.getElementById('editor-groups');
  root.innerHTML = '';
  groupDom = {};
  for (const group of ['left', 'right']) {
    const section = document.createElement('div');
    section.className = 'editor-group';
    section.dataset.group = group;
    section.innerHTML = `
      <div class="tab-strip" data-tabstrip="${group}"></div>
      <div class="tab-toolbar" data-toolbar="${group}" style="display:none"></div>
      <div class="editor-host">
        <div class="editor-pane" data-editor="${group}" style="display:none"></div>
        <div class="minimap" data-minimap="${group}" style="display:none"><canvas></canvas><div class="minimap-thumb"></div></div>
        <div class="preview-pane" data-preview="${group}" style="display:none"></div>
        <div class="image-viewer" data-image="${group}" style="display:none"></div>
        <div class="welcome" data-welcome="${group}" style="display:none"></div>
      </div>
    `;
    root.appendChild(section);
    groupDom[group] = {
      section,
      strip: section.querySelector(`[data-tabstrip="${group}"]`),
      toolbar: section.querySelector(`[data-toolbar="${group}"]`),
      host: section.querySelector('.editor-host'),
      editorPane: section.querySelector(`[data-editor="${group}"]`),
      minimap: section.querySelector(`[data-minimap="${group}"]`),
      preview: section.querySelector(`[data-preview="${group}"]`),
      image: section.querySelector(`[data-image="${group}"]`),
      welcome: section.querySelector(`[data-welcome="${group}"]`),
      view: null,
      renderedTabId: null,
      viewTabId: null, // tab whose document the CodeMirror view holds
      scrollDriver: 'editor',
    };
    wireScrollDriver(group);
    wireMinimap(group);
  }
  const splitGrip = document.createElement('div');
  splitGrip.className = 'split-grip';
  splitGrip.id = 'split-grip';
  splitGrip.title = 'Drag to resize editor split';
  root.insertBefore(splitGrip, groupDom.right.section);
  groupDom.right.section.style.display = state.splitOpen ? 'flex' : 'none';
  splitGrip.style.display = state.splitOpen ? 'block' : 'none';
  wireSplitGrip(splitGrip);
}

function modKey(key) {
  // Labels a shortcut that uses the platform modifier: 'Shift+P' is ⇧⌘P on macOS, Ctrl+Shift+P elsewhere.
  const [, alt, shift, base] = key.match(/^(Alt\+)?(Shift\+)?(.+)$/);
  if (state.isMac) return `${alt ? '⌥' : ''}${shift ? '⇧' : ''}${state.modLabel}${base}`;
  return `${state.modLabel}${alt || ''}${shift || ''}${base}`;
}

function wireSplitGrip(grip) {
  let dragging = false;
  grip.addEventListener('mousedown', (ev) => {
    dragging = true;
    ev.preventDefault();
  });
  window.addEventListener('mousemove', (ev) => {
    if (!dragging) return;
    const root = document.getElementById('editor-groups');
    const rect = root.getBoundingClientRect();
    const ratio = (ev.clientX - rect.left) / rect.width;
    state.settings.splitRatio = Math.min(0.8, Math.max(0.2, ratio));
    applySplitRatio();
  });
  window.addEventListener('mouseup', () => {
    if (dragging) {
      dragging = false;
      scheduleSessionSave();
    }
  });
}

function applySplitRatio() {
  if (!state.splitOpen) return;
  const left = groupDom.left.section;
  const right = groupDom.right.section;
  left.style.flex = `0 0 calc(${(state.settings.splitRatio * 100).toFixed(2)}% - 3px)`;
  right.style.flex = '1 1 0';
}

function applyDomSettings() {
  const app = document.getElementById('app');
  app.dataset.theme = state.theme;
  document.documentElement.dataset.theme = state.theme;
  document.documentElement.style.setProperty('--sidebar-w', `${state.settings.sidebarW}px`);
  document.documentElement.style.setProperty('--font-size-editor', `${state.settings.fontSize}px`);
  document.querySelector('.sidebar').style.display = state.settings.sidebarOpen ? 'flex' : 'none';
  document.getElementById('sidebar-grip').style.display = state.settings.sidebarOpen ? 'block' : 'none';
  document.getElementById('split-grip').style.display = state.splitOpen ? 'block' : 'none';
  groupDom.right.section.style.display = state.splitOpen ? 'flex' : 'none';
  if (state.splitOpen) applySplitRatio();
  const toggleBtn = document.querySelector('[data-action="toggle-sidebar"]');
  toggleBtn?.classList.toggle('active', state.settings.sidebarOpen);
  document.getElementById('project-title').textContent = state.projectName ? `${state.projectName}${state.git?.isRepo && state.git.branch ? ' — ' + state.git.branch : ''}` : '';
  configureMermaid(state.theme);
}

function wireGlobalEvents() {
  document.addEventListener('click', onDocumentClick);
  document.addEventListener('contextmenu', onDocumentContextMenu);
  document.addEventListener('input', onDocumentInput);
  document.addEventListener('change', onDocumentChange);
  document.addEventListener('keydown', onGlobalKeydown, true);
  document.addEventListener('mousedown', (ev) => {
    if (state.contextMenu && !ev.target.closest('.context-menu')) closeContextMenu();
    if (state.coverage.popover && !ev.target.closest('.coverage-popover') && !ev.target.closest('[data-action="toggle-coverage-popover"]')) {
      state.coverage.popover = false;
      renderOverlays();
    }
  });
  window.addEventListener('resize', () => {
    renderImageViewForActive();
    applySplitRatio();
    drawMinimapForGroup('left');
    drawMinimapForGroup('right');
  });
  window.addEventListener('beforeunload', () => {
    saveSessionNow().catch(() => {});
  });
  document.addEventListener('scroll', () => {}, true);
}

function onDocumentClick(ev) {
  const target = ev.target.closest('[data-action]');
  if (!target) {
    const hit = ev.target.closest('[data-click]');
    if (hit) handleDataClick(hit, ev);
    return;
  }
  const action = target.dataset.action;
  handleAction(action, target, ev);
}

function handleDataClick(el, ev) {
  const kind = el.dataset.click;
  if (kind === 'tree-row') {
    const rel = el.dataset.rel;
    const isDir = el.dataset.dir === '1';
    if (isDir) {
      if (state.treeCollapsed.has(rel)) state.treeCollapsed.delete(rel);
      else state.treeCollapsed.add(rel);
      renderSidebar();
    } else {
      openFile(rel);
    }
  } else if (kind === 'search-hit') {
    openFile(el.dataset.rel).then(() => revealInEditor(el.dataset.rel, Number(el.dataset.line), Number(el.dataset.col || 1), Number(el.dataset.len || 0)));
  } else if (kind === 'change-row') {
    const rel = el.dataset.rel;
    const staged = el.dataset.staged === '1';
    openChangeDiff(rel, staged);
  } else if (kind === 'history-row') {
    selectHistoryCommit(el.dataset.hash);
  } else if (kind === 'history-file') {
    selectHistoryFile(el.dataset.rel);
  } else if (kind === 'blame-row') {
    openFile(el.dataset.rel).then(() => revealInEditor(el.dataset.rel, Number(el.dataset.line), 1, 0));
  } else if (kind === 'problem-row') {
    openFile(el.dataset.rel).then(() => revealInEditor(el.dataset.rel, Number(el.dataset.line), Number(el.dataset.col), 0));
  } else if (kind === 'coverage-row') {
    openFile(el.dataset.rel);
  } else if (kind === 'recent-file') {
    openRecentFile(el.dataset.path);
  } else if (kind === 'recent-folder') {
    openRecentFolder(el.dataset.path);
  } else if (kind === 'branch-row') {
    closeContextMenu();
    checkoutBranch(el.dataset.branch);
  }
}

function onDocumentContextMenu(ev) {
  const row = ev.target.closest('.tree-row');
  if (row) {
    ev.preventDefault();
    const rel = row.dataset.rel;
    const isDir = row.dataset.dir === '1';
    const dir = isDir ? rel : dirname(rel);
    const items = [
      { label: 'New File…', action: () => promptNewFile(dir) },
      { label: 'New Folder…', action: () => promptNewFolder(dir) },
      { separator: true },
      { label: 'Rename…', action: () => promptRename(rel) },
      { label: 'Delete (Trash)', danger: true, action: () => confirmDelete(rel) },
      { separator: true },
      { label: 'Copy Path', action: () => copyText(`${state.root}/${rel}`) },
      { label: 'Copy Relative Path', action: () => copyText(rel) },
      { label: isDir ? 'Reveal in File Manager' : 'Reveal in Finder', action: () => invoke('reveal_in_file_manager', { root: state.root, rel }).catch((e) => logError('Reveal failed', e)) },
      { label: 'Open in New Window', action: () => openInNewWindow(rel) },
    ];
    if (!isDir) {
      items.push(
        { separator: true },
        { label: 'Compare with Previous (HEAD)', action: () => compareFileWithHead(rel) },
        { label: 'Search Commits for File…', action: () => openFileHistory(rel) },
        { label: 'Blame File', action: () => loadBlame(rel) },
      );
    }
    openContextMenu(items, ev.clientX, ev.clientY);
    return;
  }
  const tabChip = ev.target.closest('.tab-chip');
  if (tabChip) {
    ev.preventDefault();
    const id = tabChip.dataset.tabId;
    const tab = findTab(id);
    if (!tab) return;
    const group = groupOfTab(tab);
    openContextMenu(
      [
        { label: 'Close', shortcut: modKey('W'), action: () => closeTab(tab.id) },
        { label: 'Close Others', action: () => closeOtherTabs(tab.id) },
        { label: 'Close All', action: () => closeAllTabs(group) },
        { separator: true },
        { label: 'Save', shortcut: modKey('S'), action: () => saveTab(tab) },
        { label: 'Save As…', shortcut: modKey('Shift+S'), action: () => saveTabAs(tab) },
        { separator: true },
        { label: 'Copy Path', action: () => copyText(`${state.root}/${tab.rel}`) },
        { label: 'Copy Relative Path', action: () => copyText(tab.rel) },
        { label: 'Show in Files', action: () => showInFiles(tab.rel) },
        { label: 'Reveal in Finder', action: () => invoke('reveal_in_file_manager', { root: state.root, rel: tab.rel }).catch((e) => logError('Reveal failed', e)) },
        { label: 'Open in New Window', action: () => openInNewWindow(tab.rel) },
      ],
      ev.clientX,
      ev.clientY,
    );
    return;
  }
  const historyRow = ev.target.closest('.commit-row');
  if (historyRow) {
    ev.preventDefault();
    const hash = historyRow.dataset.hash;
    const commit = state.history.commits.find((c) => c.hash === hash);
    if (!commit) return;
    openContextMenu(
      [
        { label: 'Copy Full Commit ID', action: () => copyText(commit.hash) },
        { label: 'Copy Short Commit ID', action: () => copyText(commit.short) },
        { separator: true },
        { label: 'Compare with Working Tree', action: () => compareHistoryCommit('working') },
        { label: 'Compare with HEAD', action: () => compareHistoryCommit('head') },
        { separator: true },
        { label: 'Cherry-pick Commit', action: () => runGitAction('Cherry-pick failed', () => invoke('git_cherry_pick', { root: state.root, hash: commit.hash })) },
        { label: 'Revert Commit', action: () => runGitAction('Revert failed', () => invoke('git_revert', { root: state.root, hash: commit.hash })) },
      ],
      ev.clientX,
      ev.clientY,
    );
    return;
  }
  const blameRow = ev.target.closest('.blame-row');
  if (blameRow) {
    ev.preventDefault();
    const hash = blameRow.dataset.hash;
    const short = blameRow.dataset.short;
    openContextMenu(
      [
        { label: 'Copy Full Commit ID', action: () => copyText(hash) },
        { label: 'Copy Short Commit ID', action: () => copyText(short) },
        { separator: true },
        { label: 'Open Commit in History', action: () => { state.activeView = 'history'; state.history.query = short; loadHistory(); } },
      ],
      ev.clientX,
      ev.clientY,
    );
  }
}

function onDocumentChange(ev) {
  const t = ev.target;
  if (t.id === 'font-size-input') {
    state.settings.fontSize = Math.min(32, Math.max(8, Number(t.value) || 13));
    applyDomSettings();
    scheduleSessionSave();
  } else if (t.id === 'indent-width-select') {
    state.settings.indentWidth = Number(t.value) || 4;
    recreateEditorStates();
    scheduleSessionSave();
  } else if (t.id === 'pull-mode-select') {
    state.settings.pullMode = t.value;
    scheduleSessionSave();
  } else if (t.id === 'branch-select') {
    checkoutBranch(t.value);
  } else if (t.id === 'commit-amend') {
    state.commitAmend = t.checked;
  }
}

function onDocumentInput(ev) {
  const t = ev.target;
  if (!t || !t.id) return;
  switch (t.id) {
    case 'tree-filter':
      state.treeFilter = t.value;
      renderSidebar();
      break;
    case 'search-query':
      state.search.query = t.value;
      renderSidebar();
      scheduleWorkspaceSearch();
      break;
    case 'search-replace':
      state.search.replace = t.value;
      break;
    case 'search-include':
      state.search.include = t.value;
      scheduleWorkspaceSearch();
      break;
    case 'search-exclude':
      state.search.exclude = t.value;
      scheduleWorkspaceSearch();
      break;
    case 'history-search':
      state.history.query = t.value;
      loadHistory(true);
      break;
    case 'commit-message':
      state.commitMessage = t.value;
      break;
    case 'branch-search':
      state.branchFilter = t.value;
      renderSidebar();
      break;
    case 'palette-input':
      state.palette.query = t.value;
      updatePaletteRows();
      break;
    case 'prompt-input':
      state.prompt.value = t.value;
      break;
    default:
      break;
  }
}

function wireSidebarGrip() {
  const grip = document.getElementById('sidebar-grip');
  let dragging = false;
  grip.onmousedown = (ev) => {
    dragging = true;
    ev.preventDefault();
  };
  window.addEventListener('mousemove', (ev) => {
    if (!dragging) return;
    state.settings.sidebarW = Math.min(520, Math.max(180, ev.clientX));
    applyDomSettings();
  });
  window.addEventListener('mouseup', () => {
    if (dragging) {
      dragging = false;
      scheduleSessionSave();
    }
  });
}

// ---------------------------------------------------------------------------
// Workspace and files
// ---------------------------------------------------------------------------

async function loadWorkspace(root, options = {}) {
  state.root = root;
  state.projectName = basename(root.replace(/\/+$/, '')) || root;
  state.tree = await invoke('list_tree', { root });
  if (options.openRel) {
    await openFile(options.openRel);
  }
  renderSidebar();
  applyDomSettings();
  await refreshGit();
  await startCoverage();
  if (state.windowId === 'main') {
    setTimeout(() => {
      invoke('restore_windows').catch(() => {});
    }, 400);
  }
}

async function refreshTree() {
  try {
    state.tree = await invoke('list_tree', { root: state.root });
  } catch (err) {
    logError('Could not list workspace', err);
  }
  renderSidebar();
}

async function openFile(rel, options = {}) {
  if (!rel) return null;
  const existing = allTabs().find((t) => t.rel === rel);
  if (existing) {
    const group = groupOfTab(existing);
    if (group) {
      activateTab(group, existing.id);
      state.activeView = 'editor';
      renderMainView();
    }
    return existing;
  }
  let group = options.group || (state.activeGroup === 'right' && state.splitOpen ? 'right' : 'left');
  if (group === 'right' && !state.splitOpen) group = 'left';
  const kind = tabKindFor(rel);
  const tab = {
    id: newTabId(),
    rel,
    name: basename(rel),
    kind,
    text: null,
    savedText: '',
    mtime: null,
    dirty: false,
    view: kind === 'markdown' ? options.view || 'source' : kind === 'svg' || kind === 'diagram' ? options.view || 'preview' : 'source',
    diagramStyle: options.diagramStyle || 0,
    cmState: null,
    image: {
      zoom: options.zoom ?? null,
      pan: [0, 0],
      natural: null,
      format: extensionOf(rel).toUpperCase(),
      dataUrl: null,
      loading: kind === 'image',
      error: null,
      dimensions: null,
    },
    caret: options.caret ?? null,
    scrollLine: options.scrollLine ?? null,
    previewScroll: options.previewScroll ?? null,
  };
  try {
    if (kind === 'image') {
      // Metadata loads asynchronously; the tab appears immediately with a loading state.
      state.groups[group].tabs.push(tab);
      activateTab(group, tab.id);
      state.activeView = 'editor';
      renderMainView();
      loadImageTab(tab);
      return tab;
    }
    const file = await invoke('read_text_file', { root: state.root, rel });
    tab.text = file.text;
    tab.savedText = file.text;
    tab.mtime = file.mtime;
  } catch (err) {
    logError(`Could not open ${rel}`, err);
    return null;
  }
  // Set before activating so it applies on open, not on some later render while typing.
  if (options.caret != null) {
    setPendingSelection(tab, options.caret);
  } else if (options.scrollLine != null) {
    setPendingLine(tab, options.scrollLine);
  }
  state.groups[group].tabs.push(tab);
  const wasEditor = state.activeView === 'editor';
  activateTab(group, tab.id);
  if (!wasEditor) renderMainView();
  openLspDocument(tab);
  return tab;
}

function setPendingSelection(tab, caret) {
  tab.pendingCaret = caret;
}

function setPendingLine(tab, line) {
  tab.pendingLine = line;
}

async function loadImageTab(tab) {
  try {
    const media = await invoke('read_media', { root: state.root, rel: tab.rel });
    tab.image.dataUrl = `data:${media.mime};base64,${media.base64}`;
    tab.image.size = media.size;
    tab.image.loading = false;
    if (tab._callbacks) {
      // no editor state for images
    }
    const group = groupOfTab(tab);
    if (group && state.activeView === 'editor' && state.groups[group].activeId === tab.id) {
      renderGroup(group);
      renderStatusBar();
    }
  } catch (err) {
    tab.image.loading = false;
    tab.image.error = errMessage(err);
    const group = groupOfTab(tab);
    if (group) renderGroup(group);
  }
}

function activateTab(group, id) {
  const g = state.groups[group];
  if (g.activeId === id && g.tabs.some((t) => t.id === id)) {
    state.activeGroup = group;
    renderGroup(group);
    return;
  }
  g.activeId = id;
  state.activeGroup = group;
  state.activeView = 'editor';
  renderGroup(group);
  renderTabStrips();
  renderStatusBar();
  saveSessionSoon();
}

function renderEditorGroups() {
  if (!state.splitOpen) {
    groupDom.right.section.style.display = 'none';
    const g = state.groups.right;
    if (g.activeId && !state.groups.left.tabs.length && g.tabs.length) {
      // keep tabs accessible in left if split closed
    }
  } else {
    groupDom.right.section.style.display = 'flex';
    applySplitRatio();
  }
  renderGroup('left');
  if (state.splitOpen) renderGroup('right');
  renderTabStrips();
}

function renderGroup(group) {
  const dom = groupDom[group];
  if (!dom) return;
  const g = state.groups[group];
  // Remember where the shown document is scrolled; tab.cmState is kept current by onState.
  const sourceWasVisible = !!dom.view && dom.editorPane.clientHeight > 0;
  const shownTab = dom.viewTabId ? findTab(dom.viewTabId) : null;
  if (shownTab && sourceWasVisible) shownTab.scrollSnapshot = dom.view.scrollSnapshot();
  renderTabStrip(group);
  const tab = activeTab(group);
  dom.renderedTabId = tab?.id || null;
  if (!tab) {
    dom.editorPane.style.display = 'none';
    dom.preview.style.display = 'none';
    dom.image.style.display = 'none';
    dom.minimap.style.display = 'none';
    dom.toolbar.style.display = 'none';
    if (group === 'left' || state.splitOpen) {
      dom.welcome.style.display = 'flex';
      renderWelcome(dom.welcome);
    } else {
      dom.welcome.style.display = 'none';
    }
    return;
  }
  dom.welcome.style.display = 'none';
  if (tab.kind === 'image') {
    dom.editorPane.style.display = 'none';
    dom.preview.style.display = 'none';
    dom.minimap.style.display = 'none';
    dom.image.style.display = 'flex';
    dom.toolbar.style.display = 'none';
    renderImageView(group, tab);
    renderStatusBar();
    return;
  }
  dom.image.style.display = 'none';
  dom.image.innerHTML = '';
  const showSource = tab.kind === 'text' || tab.view === 'source' || tab.view === 'split';
  const showPreview = tab.kind === 'markdown' || tab.kind === 'svg' || tab.kind === 'diagram' ? tab.view === 'preview' || tab.view === 'split' : false;
  dom.editorPane.style.display = showSource ? 'block' : 'none';
  dom.preview.style.display = showPreview ? 'block' : 'none';
  dom.preview.classList.toggle('no-border', !showSource);
  dom.toolbar.style.display = tab.kind === 'markdown' || tab.kind === 'svg' || tab.kind === 'diagram' ? 'flex' : 'none';
  if (showSource) {
    const view = ensureGroupEditor(group);
    if (!tab.cmState) {
      const last = tab.lastSelection;
      createStateForTab(tab);
      if (last) {
        const max = tab.cmState.doc.length;
        tab.cmState = tab.cmState.update({ selection: { anchor: Math.min(last.anchor, max), head: Math.min(last.head, max) } }).state;
      }
    }
    // setState rebuilds the whole view and loses its measured scroll geometry, so only swap when
    // the document shown really changes, never as part of a routine re-render.
    const swapped = view.state !== tab.cmState;
    if (swapped) view.setState(tab.cmState);
    dom.viewTabId = tab.id;
    if ((swapped || !sourceWasVisible) && tab.scrollSnapshot) {
      view.dispatch({ effects: tab.scrollSnapshot });
    }
    if (tab._coverageComp) {
      const lines = coverageLinesForTab(tab);
      dom.view.dispatch({ effects: tab._coverageComp.reconfigure(coverageDecorationsExtension(lines)) });
    }
    if (tab.pendingCaret != null) {
      const pos = Math.min(tab.cmState.doc.length, tab.pendingCaret);
      dom.view.dispatch({ selection: { anchor: pos }, scrollIntoView: true });
      tab.pendingCaret = null;
    } else if (tab.pendingLine != null) {
      const line = dom.view.state.doc.line(Math.min(Math.max(1, tab.pendingLine + 1), dom.view.state.doc.lines));
      dom.view.dispatch({ selection: { anchor: line.from }, scrollIntoView: true });
      tab.pendingLine = null;
    }
    updateCursorStatus(dom.view.state);
    applyDiagnosticsForTab(tab, dom.view);
  }
  dom.minimap.style.display = state.settings.minimap && showSource ? 'block' : 'none';
  if (state.settings.minimap && showSource) scheduleMinimap();
  renderTabToolbar(group, tab);
  if (showPreview) renderPreviewForGroup(group);
  renderStatusBar();
}

function renderTabStrips() {
  renderTabStrip('left');
  if (state.splitOpen) renderTabStrip('right');
}

function renderTabStrip(group) {
  const dom = groupDom[group];
  if (!dom) return;
  const g = state.groups[group];
  dom.strip.innerHTML = g.tabs
    .map((tab) => {
      const active = tab.id === g.activeId && state.activeGroup === group && state.activeView === 'editor';
      const icon = tab.kind === 'image' ? '🖼' : tab.kind === 'markdown' ? 'M↓' : tab.kind === 'svg' ? '◈' : tab.kind === 'diagram' ? '◇' : '';
      return `<div class="tab-chip ${active ? 'active' : ''}" data-tab-id="${tab.id}">
        <span class="tab-name">${icon ? icon + ' ' : ''}${escapeHtml(tab.name)}</span>
        ${isDirty(tab) ? '<span class="dirty-dot" title="Unsaved changes"></span>' : ''}
        <button class="tab-close" data-action="close-tab" data-tab-id="${tab.id}" title="Close">×</button>
      </div>`;
    })
    .join('');
  dom.strip.onclick = (ev) => {
    const close = ev.target.closest('[data-action="close-tab"]');
    if (close) {
      ev.stopPropagation();
      closeTab(close.dataset.tabId);
      return;
    }
    const chip = ev.target.closest('.tab-chip');
    if (chip) {
      activateTab(group, chip.dataset.tabId);
    }
  };
  // Middle-click closes a tab when pressed and released on the same one.
  dom.strip.onmousedown = (ev) => {
    if (ev.button !== 1) return;
    ev.preventDefault(); // no autoscroll on Windows
    dom.middlePressedTab = ev.target.closest('.tab-chip')?.dataset.tabId ?? null;
  };
  dom.strip.onmouseup = (ev) => {
    if (ev.button !== 1) return;
    const id = ev.target.closest('.tab-chip')?.dataset.tabId;
    if (id && id === dom.middlePressedTab) closeTab(id);
    dom.middlePressedTab = null;
  };
  dom.strip.onwheel = (ev) => {
    if (Math.abs(ev.deltaY) > Math.abs(ev.deltaX)) {
      dom.strip.scrollLeft += ev.deltaY;
      ev.preventDefault();
    }
  };
}

function renderTabToolbar(group, tab) {
  const bar = groupDom[group].toolbar;
  if (tab.kind === 'markdown' || tab.kind === 'svg') {
    const modes = ['source', 'split', 'preview'];
    bar.innerHTML = `
      <div class="segmented">
        ${modes.map((m) => `<button data-action="tab-view" data-view="${m}" class="${tab.view === m ? 'active' : ''}">${m[0].toUpperCase() + m.slice(1)}</button>`).join('')}
      </div>
      <span>${escapeHtml(tab.rel)}</span>
      <span class="grow"></span>
      ${tab.kind === 'markdown' ? `<button class="icon-btn" data-action="refresh-preview" title="Refresh preview">Refresh</button>` : ''}
    `;
  } else if (tab.kind === 'diagram') {
    const presets = ['Default', 'Paper', 'Transparent'];
    bar.innerHTML = `
      <div class="segmented">
        <button data-action="tab-view" data-view="preview" class="${tab.view === 'preview' ? 'active' : ''}">Preview</button>
        <button data-action="tab-view" data-view="source" class="${tab.view === 'source' ? 'active' : ''}">Source</button>
      </div>
      <div class="segmented">
        ${presets.map((p, i) => `<button data-action="diagram-style" data-style="${i}" class="${tab.diagramStyle === i ? 'active' : ''}">${p}</button>`).join('')}
      </div>
      <button class="icon-btn" data-action="export-diagram" title="Export rendered diagram as SVG">Export SVG</button>
      <span class="grow"></span>
      <span>${escapeHtml(tab.rel)}</span>
    `;
  }
}

async function renderPreviewForGroup(group) {
  const tab = activeTab(group);
  if (!tab) return;
  const dom = groupDom[group];
  const el = dom.preview;
  if (tab.kind === 'markdown') {
    const keepTop = el.dataset.tabId === tab.id ? el.scrollTop : 0;
    el.dataset.tabId = tab.id;
    await renderMarkdownTo(el, tab.text, {
      theme: state.theme,
      resolveImage: async (src) => {
        try {
          let cleaned = decodeURIComponent(src).split('#')[0].split('?')[0];
          if (cleaned.startsWith('./')) cleaned = cleaned.slice(2);
          const dir = dirname(tab.rel);
          const rel = cleaned.startsWith('/') ? cleaned.slice(1) : joinRel(dir, cleaned);
          const media = await invoke('read_media', { root: state.root, rel });
          return `data:${media.mime};base64,${media.base64}`;
        } catch {
          return null;
        }
      },
      openLink: (url) => invoke('open_external', { url }).catch((e) => logError('Could not open link', e)),
    });
    if (tab.view === 'split' && dom.scrollDriver !== 'preview') syncSplitScroll(group);
    else if (keepTop) el.scrollTop = keepTop;
  } else if (tab.kind === 'svg') {
    const blob = new Blob([tab.text], { type: 'image/svg+xml' });
    const url = URL.createObjectURL(blob);
    el.innerHTML = `<div style="display:flex;align-items:center;justify-content:center;min-height:100%"><img alt="SVG preview" src="${url}" style="max-width:100%;max-height:78vh"></div>`;
    el.querySelector('img').onload = () => URL.revokeObjectURL(url);
  } else if (tab.kind === 'diagram') {
    await renderMermaidTo(el, tab.text, state.theme, tab.diagramStyle);
  }
}

/**
 * Split-view scroll sync is one-way: only the pane the user last interacted with moves the other.
 * Scroll events caused by re-rendering, layout or the sync itself never feed back.
 */
function wireScrollDriver(group) {
  const dom = groupDom[group];
  const track = (el, name) => {
    for (const type of ['wheel', 'mousedown', 'touchstart', 'keydown', 'focusin']) {
      el.addEventListener(type, () => (dom.scrollDriver = name), { passive: true, capture: true });
    }
  };
  track(dom.editorPane, 'editor');
  track(dom.preview, 'preview');
  dom.preview.addEventListener('scroll', () => {
    if (dom.scrollDriver === 'preview') syncSplitScroll(group);
  }, { passive: true });
}

function syncSplitScroll(group) {
  const dom = groupDom[group];
  const tab = activeTab(group);
  if (!dom?.view || !tab || tab.kind !== 'markdown' || tab.view !== 'split' || !state.settings.scrollSync) return;
  const editor = dom.view.scrollDOM;
  const [from, to] = dom.scrollDriver === 'preview' ? [dom.preview, editor] : [editor, dom.preview];
  const maxFrom = from.scrollHeight - from.clientHeight;
  const maxTo = to.scrollHeight - to.clientHeight;
  if (maxFrom > 0 && maxTo > 0) to.scrollTop = (from.scrollTop / maxFrom) * maxTo;
}

function onEditorScroll(group) {
  const dom = groupDom[group];
  const tab = activeTab(group);
  if (!dom?.view || !tab) return;
  if (dom.scrollDriver !== 'preview') syncSplitScroll(group);
  positionMinimapThumb(group);
  tab.scrollLine = dom.view.state.doc.lineAt(dom.view.state.selection.main.head).number - 1;
}

// ---------------------------------------------------------------------------
// Image viewer
// ---------------------------------------------------------------------------

function resolveImageView(tab, viewport) {
  const natural = tab.image.natural || [1, 1];
  const pad = 16;
  const availW = Math.max(1, viewport[0] - pad * 2);
  const availH = Math.max(1, viewport[1] - pad * 2);
  const fit = Math.min(availW / natural[0], availH / natural[1], 1);
  const fitClamped = Math.min(16, Math.max(0.1, fit));
  const manual = tab.image.zoom;
  const scale = Math.min(16, Math.max(0.1, manual ?? fitClamped));
  const size = [natural[0] * scale, natural[1] * scale];
  const limitX = Math.max(0, (size[0] - viewport[0]) / 2);
  const limitY = Math.max(0, (size[1] - viewport[1]) / 2);
  let panX = Math.min(limitX, Math.max(-limitX, tab.image.pan[0] || 0));
  let panY = Math.min(limitY, Math.max(-limitY, tab.image.pan[1] || 0));
  tab.image.pan = [panX, panY];
  return { scale, fit: fitClamped, size, pan: [panX, panY], zoomed: scale > fitClamped + 0.0001 };
}

function imageZoomPercent(tab) {
  const dom = groupDom[groupOfTab(tab)];
  if (!dom || !dom.image) return null;
  const rect = dom.image.getBoundingClientRect();
  const resolved = resolveImageView(tab, [rect.width, rect.height]);
  return Math.round(resolved.scale * 100);
}

function renderImageView(group, tab) {
  const el = groupDom[group].image;
  if (tab.image.loading) {
    el.innerHTML = '<div class="empty-hint">Loading image…</div>';
    return;
  }
  if (tab.image.error) {
    el.innerHTML = `<div class="image-error"><strong>${escapeHtml(tab.name)}</strong><br>${escapeHtml(tab.image.error)}</div>`;
    return;
  }
  if (!tab.image.dataUrl) {
    el.innerHTML = '<div class="empty-hint">No image data</div>';
    return;
  }
  let img = el.querySelector('img');
  if (!img || img.dataset.rel !== tab.rel) {
    el.innerHTML = '';
    img = document.createElement('img');
    img.dataset.rel = tab.rel;
    img.alt = tab.name;
    img.src = tab.image.dataUrl;
    el.appendChild(img);
    img.onload = () => {
      tab.image.natural = [img.naturalWidth, img.naturalHeight];
      tab.image.dimensions = `${img.naturalWidth} × ${img.naturalHeight}`;
      img.style.width = `${img.naturalWidth}px`;
      img.style.height = `${img.naturalHeight}px`;
      applyImageTransform(group, tab);
      renderStatusBar();
    };
    img.onerror = () => {
      tab.image.error = 'Could not decode image';
      renderGroup(group);
    };
    el.onwheel = (ev) => {
      ev.preventDefault();
      const rect = el.getBoundingClientRect();
      const natural = tab.image.natural || [1, 1];
      const resolved = resolveImageView(tab, [rect.width, rect.height]);
      if (ev.ctrlKey || ev.metaKey) {
        const factor = Math.exp(-ev.deltaY * 0.0025);
        tab.image.zoom = Math.min(16, Math.max(0.1, resolved.scale * factor));
        applyImageTransform(group, tab);
        renderStatusBar();
        scheduleSessionSave();
      } else {
        tab.image.pan[0] -= ev.deltaX;
        tab.image.pan[1] -= ev.deltaY;
        applyImageTransform(group, tab);
      }
    };
    let drag = null;
    el.onmousedown = (ev) => {
      if (ev.button !== 0) return;
      el.classList.add('dragging');
      drag = { x: ev.clientX, y: ev.clientY, pan: [...tab.image.pan] };
      el.setPointerCapture?.(ev.pointerId);
    };
    el.onmousemove = (ev) => {
      if (!drag) return;
      tab.image.pan = [drag.pan[0] + (ev.clientX - drag.x), drag.pan[1] + (ev.clientY - drag.y)];
      applyImageTransform(group, tab);
    };
    const endDrag = () => {
      if (!drag) return;
      drag = null;
      el.classList.remove('dragging');
      scheduleSessionSave();
    };
    el.onmouseup = endDrag;
    el.onmouseleave = endDrag;
    el.ondblclick = () => {
      tab.image.zoom = tab.image.zoom == null ? 1 : null;
      tab.image.pan = [0, 0];
      applyImageTransform(group, tab);
      renderStatusBar();
      scheduleSessionSave();
    };
  } else {
    img.src = tab.image.dataUrl;
  }
  if (tab.image.natural) {
    img.style.width = `${tab.image.natural[0]}px`;
    img.style.height = `${tab.image.natural[1]}px`;
    applyImageTransform(group, tab);
  }
}

function applyImageTransform(group, tab) {
  const el = groupDom[group].image;
  const img = el?.querySelector('img');
  if (!img || !tab.image.natural) return;
  const rect = el.getBoundingClientRect();
  const r = resolveImageView(tab, [rect.width, rect.height]);
  img.style.transform = `translate(calc(-50% + ${r.pan[0]}px), calc(-50% + ${r.pan[1]}px)) scale(${r.scale})`;
  img.style.left = '50%';
  img.style.top = '50%';
  img.style.position = 'absolute';
}

function renderImageViewForActive() {
  const tab = activeTab();
  if (tab && tab.kind === 'image') {
    const group = groupOfTab(tab);
    if (group) applyImageTransform(group, tab);
  }
}

function zoomImageActive(kind) {
  const tab = activeTab();
  if (!tab || tab.kind !== 'image') return false;
  const group = groupOfTab(tab);
  const el = groupDom[group]?.image;
  if (!el) return false;
  const rect = el.getBoundingClientRect();
  const current = resolveImageView(tab, [rect.width, rect.height]);
  if (kind === 'fit') {
    tab.image.zoom = null;
    tab.image.pan = [0, 0];
  } else if (kind === 'actual') {
    tab.image.zoom = 1;
    tab.image.pan = [0, 0];
  } else if (kind === 'in') {
    tab.image.zoom = Math.min(16, current.scale * Math.SQRT2);
  } else if (kind === 'out') {
    tab.image.zoom = Math.max(0.1, current.scale / Math.SQRT2);
  }
  applyImageTransform(group, tab);
  renderStatusBar();
  scheduleSessionSave();
  return true;
}

// ---------------------------------------------------------------------------
// Minimap
// ---------------------------------------------------------------------------

const MINIMAP_WIDTH = 78;
const MINIMAP_MAX_LINE_PX = 3;

/** Scale shared by minimap drawing, the viewport thumb and dragging. */
function minimapMetrics(dom) {
  const scroller = dom.view.scrollDOM;
  const trackH = dom.minimap.clientHeight;
  const docH = Math.max(1, dom.view.contentHeight);
  const drawnH = Math.min(trackH, (docH / dom.view.defaultLineHeight) * MINIMAP_MAX_LINE_PX);
  const maxScroll = Math.max(0, scroller.scrollHeight - scroller.clientHeight);
  const thumbH = Math.min(drawnH, Math.max(8, (scroller.clientHeight / docH) * drawnH));
  return { scroller, trackH, docH, drawnH, maxScroll, thumbH };
}

function minimapVisible(dom) {
  return !!(dom?.view && state.settings.minimap && dom.minimap.clientHeight > 0);
}

function positionMinimapThumb(group) {
  const dom = groupDom[group];
  if (!minimapVisible(dom)) return;
  const m = minimapMetrics(dom);
  const frac = m.maxScroll > 0 ? Math.min(1, m.scroller.scrollTop / m.maxScroll) : 0;
  const thumb = dom.minimap.querySelector('.minimap-thumb');
  thumb.style.height = `${m.thumbH}px`;
  thumb.style.transform = `translateY(${frac * (m.drawnH - m.thumbH)}px)`;
}

function drawMinimapForGroup(group) {
  const dom = groupDom[group];
  if (!minimapVisible(dom)) return;
  const { view } = dom;
  const canvas = dom.minimap.querySelector('canvas');
  const m = minimapMetrics(dom);
  const dpr = window.devicePixelRatio || 1;
  canvas.width = Math.floor(MINIMAP_WIDTH * dpr);
  canvas.height = Math.floor(m.trackH * dpr);
  const ctx = canvas.getContext('2d');
  ctx.scale(dpr, dpr);
  ctx.fillStyle = getComputedStyle(dom.minimap).getPropertyValue('--text-muted');
  ctx.globalAlpha = 0.6;
  const doc = view.state.doc;
  const tab = ' '.repeat(state.settings.indentWidth || 4);
  const step = Math.max(1, Math.floor(doc.lines / (m.trackH * 2)));
  const barH = Math.max(0.75, Math.min(MINIMAP_MAX_LINE_PX, (m.drawnH / doc.lines) * step) - 1);
  for (let n = 1; n <= doc.lines; n += step) {
    const line = doc.line(n);
    const text = line.text.slice(0, 200).replaceAll('\t', tab).trimEnd();
    if (!text) continue;
    const indent = Math.min(80, text.length - text.trimStart().length);
    const y = (view.lineBlockAt(line.from).top / m.docH) * m.drawnH;
    const unit = (MINIMAP_WIDTH - 10) / 80;
    ctx.fillRect(5 + indent * unit, y, Math.max(1, (Math.min(80, text.length) - indent) * unit), barH);
  }
  positionMinimapThumb(group);
}

/** Clicking or dragging scrolls the editor; the cursor and focus stay where they are. */
function wireMinimap(group) {
  const dom = groupDom[group];
  const scrollTo = (ev) => {
    if (!minimapVisible(dom)) return;
    const m = minimapMetrics(dom);
    const y = ev.clientY - dom.minimap.getBoundingClientRect().top;
    dom.scrollDriver = 'editor';
    m.scroller.scrollTop = (y / m.drawnH) * m.docH - m.scroller.clientHeight / 2;
  };
  dom.minimap.addEventListener('mousedown', (ev) => {
    if (ev.button !== 0) return;
    ev.preventDefault();
    scrollTo(ev);
    const stop = () => {
      window.removeEventListener('mousemove', scrollTo);
      window.removeEventListener('mouseup', stop);
    };
    window.addEventListener('mousemove', scrollTo);
    window.addEventListener('mouseup', stop);
  });
  dom.minimap.addEventListener('wheel', (ev) => {
    if (!dom.view) return;
    ev.preventDefault();
    dom.scrollDriver = 'editor';
    dom.view.scrollDOM.scrollTop += ev.deltaY;
  }, { passive: false });
  new ResizeObserver(() => scheduleMinimap()).observe(dom.minimap);
}

// ---------------------------------------------------------------------------
// Session restore & persistence
// ---------------------------------------------------------------------------

function scheduleSessionSave() {
  clearTimeout(sessionTimer);
  sessionTimer = setTimeout(() => saveSessionNow().catch(() => {}), 500);
}

function saveSessionSoon() {
  scheduleSessionSave();
}

function serializeSettings() {
  const left = state.groups.left;
  const right = state.groups.right;
  const layouts = allTabs().map((tab) => {
    let caret = null;
    if (tab.cmState) {
      caret = tab.cmState.selection.main.head;
    }
    return {
      rel: tab.rel,
      view: tab.view,
      diagramStyle: tab.diagramStyle || 0,
      caret,
      scrollLine: tab.scrollLine ?? null,
      collapsedFolds: [],
      previewScroll: tab.previewScroll ?? null,
      zoom: tab.kind === 'image' ? tab.image.zoom : null,
    };
  });
  const leftActive = left.tabs.find((t) => t.id === left.activeId);
  const rightActive = right.tabs.find((t) => t.id === right.activeId);
  return {
    fontSize: state.settings.fontSize,
    sidebarW: state.settings.sidebarW,
    sidebarOpen: state.settings.sidebarOpen,
    sidebarTab: state.settings.sidebarTab,
    splitRatio: state.settings.splitRatio,
    darkOverride: state.theme === 'dark',
    scrollSync: state.settings.scrollSync,
    wordWrap: state.settings.wordWrap,
    minimap: state.settings.minimap,
    indentWidth: state.settings.indentWidth,
    useTabs: state.settings.useTabs,
    searchMaxFiles: state.settings.searchMaxFiles,
    searchMaxHits: state.settings.searchMaxHits,
    autoSave: state.settings.autoSave,
    pullMode: state.settings.pullMode,
    pushOptions: state.settings.pushOptions,
    coverageReport: state.coverage.reportPath || null,
    openFiles: left.tabs.map((t) => t.rel),
    activeFile: leftActive?.rel || null,
    rightOpenFiles: right.tabs.map((t) => t.rel),
    rightActiveFile: rightActive?.rel || null,
    activeGroup: state.activeGroup,
    root: state.root,
    sessionSaved: true,
    tabLayouts: layouts,
    windowPlacement: state.windowPlacement || null,
  };
}

async function saveSessionNow() {
  if (!state.root) return;
  try {
    const placement = await invoke('get_window_placement').catch(() => null);
    if (placement) state.windowPlacement = placement;
    const payload = serializeSettings();
    await invoke('save_state', { windowId: state.windowId, root: state.root, state: payload });
  } catch (err) {
    console.warn('session save failed', err);
  }
}

async function restoreSession(saved) {
  if (!saved) return;
  const layouts = new Map((saved.tabLayouts || []).map((l) => [l.rel, l]));
  if (state.launchOpenRel) {
    await openFile(state.launchOpenRel);
    return;
  }
  const openWithLayout = async (rel, group) => {
    const layout = layouts.get(rel);
    const tab = await openFile(rel, {
      group,
      view: layout?.view,
      diagramStyle: layout?.diagramStyle,
      zoom: layout?.zoom,
      caret: layout?.caret,
      scrollLine: layout?.scrollLine,
      previewScroll: layout?.previewScroll,
    });
    if (tab && layout?.caret != null && tab.kind !== 'image') tab.pendingCaret = layout.caret;
  };
  const leftFiles = saved.openFiles || [];
  for (const rel of leftFiles) {
    await openWithLayout(rel, 'left');
  }
  const leftActiveRel = saved.activeFile;
  if (leftActiveRel) {
    const tab = state.groups.left.tabs.find((t) => t.rel === leftActiveRel);
    if (tab) state.groups.left.activeId = tab.id;
  }
  const rightFiles = saved.rightOpenFiles || [];
  if (rightFiles.length) {
    state.splitOpen = true;
    groupDom.right.section.style.display = 'flex';
    for (const rel of rightFiles) {
      await openWithLayout(rel, 'right');
    }
    const rightActiveRel = saved.rightActiveFile;
    if (rightActiveRel) {
      const tab = state.groups.right.tabs.find((t) => t.rel === rightActiveRel);
      if (tab) state.groups.right.activeId = tab.id;
    }
    state.activeGroup = saved.activeGroup === 'right' ? 'right' : 'left';
  }
  if (!leftFiles.length && !rightFiles.length) {
    renderEditorGroups();
  } else {
    renderEditorGroups();
  }
  if (saved.windowPlacement) {
    invoke('apply_window_placement', { placement: saved.windowPlacement }).catch(() => {});
  }
}

function applySettingsFromSaved(saved) {
  const s = state.settings;
  if (!saved) return;
  const assign = (key) => {
    if (saved[key] !== undefined && saved[key] !== null) s[key] = saved[key];
  };
  ['fontSize', 'sidebarW', 'sidebarOpen', 'sidebarTab', 'splitRatio', 'scrollSync', 'wordWrap', 'minimap', 'indentWidth', 'useTabs', 'searchMaxFiles', 'searchMaxHits', 'autoSave', 'pullMode', 'pushOptions'].forEach(assign);
  if (saved.darkOverride != null) {
    state.theme = saved.darkOverride ? 'dark' : 'light';
  } else {
    state.theme = window.matchMedia('(prefers-color-scheme: dark)').matches ? 'dark' : 'light';
  }
}

// ---------------------------------------------------------------------------
// Sidebar rendering
// ---------------------------------------------------------------------------

function captureFocus(container) {
  const active = document.activeElement;
  if (!active || !container.contains(active) || !active.id) return null;
  return {
    id: active.id,
    start: typeof active.selectionStart === 'number' ? active.selectionStart : null,
    end: typeof active.selectionEnd === 'number' ? active.selectionEnd : null,
  };
}

function restoreFocus(info) {
  if (!info) return;
  const el = document.getElementById(info.id);
  if (!el) return;
  el.focus({ preventScroll: true });
  if (info.start != null && typeof el.setSelectionRange === 'function') {
    try {
      el.setSelectionRange(info.start, info.end ?? info.start);
    } catch {}
  }
}

function totalDiagnostics() {
  let errors = 0;
  let warnings = 0;
  let total = 0;
  for (const list of state.diagnostics.values()) {
    for (const d of list) {
      total++;
      if (d.severity === 'error') errors++;
      else if (d.severity === 'warning') warnings++;
    }
  }
  return { total, errors, warnings };
}

function renderSidebar() {
  const sidebar = document.getElementById('sidebar');
  if (!sidebar) return;
  const focus = captureFocus(sidebar);
  const scmCount = state.git ? state.git.staged.length + state.git.unstaged.length + state.git.conflicts.length : 0;
  const diag = totalDiagnostics();
  const tab = state.settings.sidebarTab;
  sidebar.innerHTML = `
    <div class="side-tabs">
      <button class="side-tab ${tab === 'files' ? 'active' : ''}" data-action="sidebar-tab" data-tab="files">Files</button>
      <button class="side-tab ${tab === 'search' ? 'active' : ''}" data-action="sidebar-tab" data-tab="search">Search</button>
      <button class="side-tab ${tab === 'scm' ? 'active' : ''}" data-action="sidebar-tab" data-tab="scm">Git ${scmCount ? `<span class="badge">${scmCount}</span>` : ''}</button>
      <button class="side-tab ${tab === 'problems' ? 'active' : ''}" data-action="sidebar-tab" data-tab="problems">Problems ${diag.total ? `<span class="badge">${diag.total}</span>` : ''}</button>
    </div>
    <div class="panel" id="sidebar-panel"></div>
  `;
  const panel = document.getElementById('sidebar-panel');
  if (tab === 'files') renderFilesPanel(panel);
  else if (tab === 'search') renderSearchPanel(panel);
  else if (tab === 'scm') renderScmPanel(panel);
  else renderProblemsPanel(panel);
  restoreFocus(focus);
}

function fileIcon(rel, isDir, open) {
  if (isDir) return open ? '▾' : '▸';
  const ext = extensionOf(rel);
  if (['png', 'jpg', 'jpeg', 'gif', 'webp', 'bmp', 'ico'].includes(ext)) return '🖼';
  if (ext === 'md' || ext === 'markdown') return 'M↓';
  if (ext === 'rs') return 'R';
  if (['js', 'mjs', 'cjs', 'jsx', 'ts', 'tsx'].includes(ext)) return 'JS';
  if (['json', 'jsonc'].includes(ext)) return '{}';
  if (ext === 'svg') return '◇';
  if (ext === 'mmd') return '❖';
  return '·';
}

function visibleTreeEntries() {
  const filter = state.treeFilter.trim().toLowerCase();
  if (filter) {
    return state.tree
      .filter((e) => !e.isDir && e.rel.toLowerCase().includes(filter))
      .map((e) => ({ ...e, depth: 0 }));
  }
  const out = [];
  const collapsed = state.treeCollapsed;
  for (const entry of state.tree) {
    let hidden = false;
    for (const dir of collapsed) {
      if (entry.rel.startsWith(dir + '/')) {
        hidden = true;
        break;
      }
    }
    if (!hidden) out.push(entry);
  }
  return out;
}

function renderFilesPanel(panel) {
  const entries = visibleTreeEntries();
  const fileCount = state.tree.filter((e) => !e.isDir).length;
  const folderCount = state.tree.filter((e) => e.isDir).length;
  const rows = entries
    .map((entry) => {
      const open = !state.treeCollapsed.has(entry.rel);
      const depth = entry.depth;
      const selected = state.treeSelected === entry.rel;
      const icon = entry.isDir ? `<span class="tree-chevron">${open ? '▾' : '▸'}</span><span class="tree-icon">${open ? '📂' : '📁'}</span>` : `<span class="tree-chevron"></span><span class="tree-icon">${fileIcon(entry.rel, false, false)}</span>`;
      const name = state.treeFilter.trim() ? entry.rel : entry.name;
      return `<div class="tree-row ${selected ? 'selected' : ''}" data-click="tree-row" data-rel="${escapeHtml(entry.rel)}" data-dir="${entry.isDir ? '1' : '0'}" draggable="true" style="padding-left:${8 + depth * 12}px">${icon}<span class="tree-name">${escapeHtml(name)}</span></div>`;
    })
    .join('');
  panel.innerHTML = `
    <div class="panel-header">
      <input id="tree-filter" class="input grow" placeholder="Filter files…" value="${escapeHtml(state.treeFilter)}" />
      <button class="icon-btn" data-action="refresh-tree" title="Refresh files">↻</button>
    </div>
    <div class="panel-scroll" id="tree-list">
      ${rows || `<div class="empty-hint">${state.treeFilter.trim() ? 'No matching files' : 'This folder is empty'}</div>`}
    </div>
    <div class="panel-footer">
      <div style="display:flex;gap:4px">
        <button class="icon-btn" data-action="new-file" title="New file">＋ File</button>
        <button class="icon-btn" data-action="new-folder" title="New folder">＋ Folder</button>
      </div>
    </div>
    <div class="panel-footer">
      <span>${fileCount} files · ${folderCount} folders</span>
      <span>${state.treeFilter.trim() ? `${entries.length} shown` : 'drag to move'}</span>
    </div>
  `;
  wireTreeDrag(panel.querySelector('#tree-list'));
}

function wireTreeDrag(container) {
  if (!container) return;
  container.addEventListener('dragstart', (ev) => {
    const row = ev.target.closest('.tree-row');
    if (!row) return;
    state.dragging = row.dataset.rel;
    ev.dataTransfer.effectAllowed = 'copyMove';
    ev.dataTransfer.setData('text/plain', row.dataset.rel);
  });
  container.addEventListener('dragend', () => {
    state.dragging = null;
    container.querySelectorAll('.drop-target').forEach((el) => el.classList.remove('drop-target'));
  });
  container.addEventListener('dragover', (ev) => {
    if (!state.dragging) return;
    const row = ev.target.closest('.tree-row');
    ev.preventDefault();
    container.querySelectorAll('.drop-target').forEach((el) => el.classList.remove('drop-target'));
    if (row && row.dataset.dir === '1') row.classList.add('drop-target');
    ev.dataTransfer.dropEffect = (ev.altKey || ev.metaKey || ev.ctrlKey) ? 'copy' : 'move';
  });
  container.addEventListener('drop', async (ev) => {
    if (!state.dragging) return;
    ev.preventDefault();
    const row = ev.target.closest('.tree-row');
    const targetDir = row && row.dataset.dir === '1' ? row.dataset.rel : '';
    const from = state.dragging;
    state.dragging = null;
    await moveOrCopyRel(from, targetDir, ev.altKey || ev.metaKey || ev.ctrlKey);
  });
}

async function moveOrCopyRel(from, targetDir, copy) {
  if (!from) return;
  if (from === targetDir || targetDir.startsWith(from + '/')) return;
  const name = basename(from);
  const to = joinRel(targetDir, name);
  if (to === from) return;
  try {
    if (copy) {
      await invoke('copy_path', { root: state.root, from, to });
      setStatus(`Copied ${from} → ${to}`);
    } else {
      await invoke('move_path', { root: state.root, from, to });
      updateOpenTabsAfterMove(from, to);
      setStatus(`Moved ${from} → ${to}`);
    }
    await refreshTree();
    await refreshGit();
  } catch (err) {
    logError(copy ? 'Copy failed' : 'Move failed', err);
  }
}

function updateOpenTabsAfterMove(from, to) {
  for (const tab of allTabs()) {
    if (tab.rel === from) {
      tab.rel = to;
      tab.name = basename(to);
    } else if (tab.rel.startsWith(from + '/')) {
      tab.rel = to + tab.rel.slice(from.length);
      tab.name = basename(tab.rel);
    }
  }
  renderTabStrips();
  renderGroup(state.activeGroup);
}

function scheduleWorkspaceSearch() {
  clearTimeout(scheduleWorkspaceSearch.timer);
  scheduleWorkspaceSearch.timer = setTimeout(() => runWorkspaceSearch(), 280);
}

async function runWorkspaceSearch() {
  const q = state.search.query;
  if (!q) {
    if (state.search.activeId != null) {
      invoke('search_cancel', { id: state.search.activeId }).catch(() => {});
    }
    state.search.activeId = null;
    state.search.cancelling = false;
    state.search.hits = [];
    state.search.summary = null;
    state.search.pending = false;
    state.search.error = null;
    renderSidebar();
    return;
  }
  if (state.search.activeId != null && state.search.pending) {
    invoke('search_cancel', { id: state.search.activeId }).catch(() => {});
  }
  const gen = ++state.search.gen;
  state.search.activeId = gen;
  state.search.pending = true;
  state.search.cancelling = false;
  state.search.error = null;
  renderSearchResults();
  renderStatusBar();
  try {
    const result = await invoke('workspace_search', {
      id: gen,
      root: state.root,
      query: q,
      options: {
        matchCase: state.search.matchCase,
        wholeWord: state.search.wholeWord,
        regex: state.search.regex,
        include: state.search.include,
        exclude: state.search.exclude,
        maxFiles: state.settings.searchMaxFiles,
        maxHits: state.settings.searchMaxHits,
      },
    });
    if (gen !== state.search.gen) return;
    state.search.hits = result.hits;
    state.search.summary = result;
    state.search.pending = false;
    state.search.cancelling = false;
    state.search.activeId = null;
    state.search.error = result.error;
  } catch (err) {
    if (gen !== state.search.gen) return;
    state.search.pending = false;
    state.search.cancelling = false;
    state.search.activeId = null;
    state.search.error = errMessage(err);
  }
  renderSearchResults();
  renderStatusBar();
  renderSidebar();
}

function renderSearchPanel(panel) {
  const s = state.search;
  panel.innerHTML = `
    <div class="panel-header">
      <input id="search-query" class="input full" placeholder="Search workspace…" value="${escapeHtml(s.query)}" />
    </div>
    <div class="panel-header" style="padding-top:0">
      <button class="icon-btn ${s.matchCase ? 'active' : ''}" data-action="search-option" data-option="matchCase" title="Match case">Aa</button>
      <button class="icon-btn ${s.wholeWord ? 'active' : ''}" data-action="search-option" data-option="wholeWord" title="Whole word">ab</button>
      <button class="icon-btn ${s.regex ? 'active' : ''}" data-action="search-option" data-option="regex" title="Regular expression">.*</button>
      <span class="grow"></span>
      <button class="btn" data-action="run-search">Search</button>
      ${s.pending ? `<button class="btn danger" data-action="cancel-search" ${s.cancelling ? 'disabled' : ''}>${s.cancelling ? 'Cancelling…' : 'Cancel'}</button>` : ''}
    </div>
    <div class="panel-header" style="padding-top:0;gap:4px">
      <input id="search-include" class="input grow" placeholder="Include e.g. *.rs" value="${escapeHtml(s.include)}" style="width:45%" />
      <input id="search-exclude" class="input grow" placeholder="Exclude" value="${escapeHtml(s.exclude)}" style="width:45%" />
    </div>
    <div class="panel-header" style="padding-top:0;gap:4px">
      <input id="search-replace" class="input grow" placeholder="Replace…" value="${escapeHtml(s.replace)}" />
      <button class="btn" data-action="replace-all" ${!s.query ? 'disabled' : ''}>Replace All</button>
    </div>
    <div id="search-results" class="panel-scroll"></div>
  `;
  renderSearchResults();
}

function renderSearchResults() {
  const results = document.getElementById('search-results');
  if (!results) return;
  const s = state.search;
  if (s.error) {
    results.innerHTML = `<div class="empty-hint" style="color:var(--danger)">${escapeHtml(s.error)}</div>`;
    return;
  }
  if (s.pending) {
    results.innerHTML = `<div class="search-summary">${s.cancelling ? 'Cancelling…' : 'Searching…'}</div>`;
    return;
  }
  if (!s.query) {
    results.innerHTML = `<div class="empty-hint">Search across workspace files. Includes and excludes accept comma-separated globs.</div>`;
    return;
  }
  if (!s.summary) return;
  const summary = s.summary;
  const summaryLine = `${s.hits.length}${summary.hitsTruncated ? '+' : ''} hits in ${summary.filesScanned} of ${summary.filesTotal} files${summary.filesTruncated ? ' (file limit reached)' : ''}${summary.cancelled ? ' · cancelled (partial results)' : ''}`;
  const groups = new Map();
  for (const hit of s.hits) {
    if (!groups.has(hit.rel)) groups.set(hit.rel, []);
    groups.get(hit.rel).push(hit);
  }
  let html = `<div class="search-summary">${escapeHtml(summaryLine)}</div>`;
  if (!s.hits.length) {
    html += `<div class="empty-hint">No matches found</div>`;
  }
  for (const [rel, hits] of groups) {
    html += `<div class="search-file"><span>${escapeHtml(rel)}</span><span class="badge">${hits.length}</span></div>`;
    for (const hit of hits) {
      html += `<div class="search-hit" data-click="search-hit" data-rel="${escapeHtml(rel)}" data-line="${hit.line}" data-col="${hit.column}" data-len="${Math.max(1, hit.end - hit.start)}">
        <div class="line-text"><span class="line-no">${hit.line}:${hit.column}</span>${escapeHtml(hit.preview || hit.lineText)}</div>
      </div>`;
    }
  }
  results.innerHTML = html;
}

function renderScmPanel(panel) {
  const index = state.git;
  if (!index || !index.isRepo) {
    panel.innerHTML = `<div class="empty-hint">This folder is not a Git repository.<br><br>Open a repository folder to see changes, branches and history.</div>`;
    return;
  }
  const g = index;
  const branchOptions = (g.branches || [])
    .map((b) => `<option value="${escapeHtml(b.name)}" ${b.name === g.branch ? 'selected' : ''}>${escapeHtml(b.name)}</option>`)
    .join('');
  const op = g.operation ? g.operation : '';
  let opBanner = '';
  if (op) {
    const label = op === 'merge' ? 'Merge in progress' : op === 'cherry-pick' ? 'Cherry-pick in progress' : op === 'revert' ? 'Revert in progress' : 'Rebase in progress';
    opBanner = `<div class="operation-banner"><strong>${label}</strong><span class="grow"></span>
      <button class="btn primary" data-action="git-continue">Continue</button>
      <button class="btn danger" data-action="git-abort">Abort</button>
      ${op.startsWith('rebase') ? `<button class="btn" data-action="show-rebase-todo">Edit todo</button>` : ''}
    </div>`;
  }
  const rowHtml = (entry, staged) => `
    <div class="change-row" data-click="change-row" data-rel="${escapeHtml(entry.rel)}" data-staged="${staged ? '1' : '0'}" title="${escapeHtml(entry.rel)}">
      <span class="status status-${escapeHtml((entry.status || 'M')[0])}">${escapeHtml((entry.status || 'M')[0])}</span>
      <span class="rel">${escapeHtml(entry.rel)}</span>
      <span class="row-actions">
        ${staged
          ? `<button data-action="unstage-file" data-rel="${escapeHtml(entry.rel)}">Unstage</button>`
          : `<button data-action="stage-file" data-rel="${escapeHtml(entry.rel)}">Stage</button><button data-action="discard-file" data-rel="${escapeHtml(entry.rel)}">Discard</button>`}
      </span>
    </div>`;
  const conflicts = g.conflicts.length
    ? `<div class="section-title">Conflicts <span class="badge">${g.conflicts.length}</span></div>${g.conflicts.map((e) => rowHtml(e, false)).join('')}`
    : '';
  const staged = g.staged.length
    ? `<div class="section-title">Staged changes <span><button class="icon-btn" data-action="unstage-all">Unstage all</button></span></div>${g.staged.map((e) => rowHtml(e, true)).join('')}`
    : '';
  const unstaged = g.unstaged.length
    ? `<div class="section-title">Changes <span><button class="icon-btn" data-action="stage-all">Stage all</button></span></div>${g.unstaged.map((e) => rowHtml(e, false)).join('')}`
    : '';
  const clean = !g.staged.length && !g.unstaged.length && !g.conflicts.length;
  panel.innerHTML = `
    <div class="panel-header" style="flex-direction:column;align-items:stretch;gap:6px">
      <div style="display:flex;gap:5px;align-items:center">
        <select id="branch-select" class="input grow" title="Current branch">${branchOptions}</select>
        <button class="icon-btn" data-action="new-branch" title="Create and check out a new branch">＋</button>
      </div>
      <div style="display:flex;gap:4px;flex-wrap:wrap">
        <button class="btn" data-action="git-fetch" ${state.gitBusy ? 'disabled' : ''}>Fetch</button>
        <button class="btn" data-action="git-pull" ${state.gitBusy ? 'disabled' : ''}>Pull</button>
        <button class="btn" data-action="git-push" ${state.gitBusy ? 'disabled' : ''}>Push</button>
        <button class="btn" data-action="show-history">History</button>
        <button class="btn" data-action="show-blame">Blame</button>
      </div>
      <div style="display:flex;gap:5px;align-items:center;font-size:11px;color:var(--text-muted)">
        <span>Pull</span>
        <select id="pull-mode-select" class="input" style="height:22px;font-size:11px">
          <option value="ff-only" ${state.settings.pullMode === 'ff-only' ? 'selected' : ''}>FF only</option>
          <option value="merge" ${state.settings.pullMode === 'merge' ? 'selected' : ''}>Merge</option>
          <option value="rebase" ${state.settings.pullMode === 'rebase' ? 'selected' : ''}>Rebase</option>
        </select>
        ${g.ahead || g.behind ? `<span style="margin-left:auto">↑${g.ahead} ↓${g.behind}</span>` : ''}
      </div>
    </div>
    ${opBanner}
    <div class="panel-scroll">
      ${conflicts}${staged}${unstaged}
      ${clean ? `<div class="empty-hint">Working tree clean${g.branch ? ` on ${escapeHtml(g.branch)}` : ''}.</div>` : ''}
    </div>
    <div style="border-top:1px solid var(--border-soft);padding:8px;display:flex;flex-direction:column;gap:6px">
      <textarea id="commit-message" class="input" rows="3" placeholder="Commit message… (${modKey('Enter')} to commit)" style="height:auto;padding:6px 8px;resize:vertical;font-family:var(--font-ui)">${escapeHtml(state.commitMessage)}</textarea>
      <div style="display:flex;align-items:center;gap:6px">
        <label style="font-size:11px;color:var(--text-muted);display:flex;gap:4px;align-items:center"><input type="checkbox" id="commit-amend" ${state.commitAmend ? 'checked' : ''}/> Amend</label>
        <span class="grow"></span>
        <button class="btn primary" data-action="git-commit" ${state.gitBusy || (!g.staged.length && !state.commitAmend) ? 'disabled' : ''}>Commit</button>
      </div>
    </div>
  `;
}

function renderProblemsPanel(panel) {
  const groups = [];
  for (const [rel, diags] of state.diagnostics.entries()) {
    for (const d of diags) groups.push({ rel, ...d });
  }
  groups.sort((a, b) => a.rel.localeCompare(b.rel) || (a.range?.start?.line ?? 0) - (b.range?.start?.line ?? 0));
  panel.innerHTML = `
    <div class="panel-header" style="justify-content:space-between">
      <span>${groups.length} problem${groups.length === 1 ? '' : 's'}</span>
      <button class="icon-btn" data-action="clear-diagnostics" title="Clear list">Clear</button>
    </div>
    <div class="panel-scroll">
      ${groups.length ? '' : '<div class="empty-hint">No diagnostics reported by language servers.</div>'}
      ${groups
        .map((d) => {
          const line = (d.range?.start?.line ?? 0) + 1;
          const col = (d.range?.start?.character ?? 0) + 1;
          return `<div class="problem-row" data-click="problem-row" data-rel="${escapeHtml(d.rel)}" data-line="${line}" data-col="${col}">
            <div class="problem-msg"><span class="sev-${escapeHtml(d.severity)}">●</span> ${escapeHtml(d.message)}</div>
            <div class="problem-loc">${escapeHtml(d.rel)}:${line}:${col}${d.source ? ` · ${escapeHtml(d.source)}` : ''}</div>
          </div>`;
        })
        .join('')}
    </div>
  `;
}

// ---------------------------------------------------------------------------
// Welcome and status bar
// ---------------------------------------------------------------------------

function renderWelcome(el) {
  if (el.dataset.rendered === '1' && el.innerHTML) return;
  el.dataset.rendered = '1';
  const recents = state.recents;
  el.innerHTML = `
    <div>
      <h1>Tinta</h1>
      <div class="subtitle">A lean, keyboard-first editor. Open a file or folder, or pick up from a recent workspace.</div>
    </div>
    <div class="welcome-actions">
      <button class="btn primary" data-action="open-file">Open File…</button>
      <button class="btn" data-action="open-folder">Open Folder…</button>
      <button class="btn" data-action="new-file">New File</button>
      <button class="btn" data-action="command-palette">Command Palette</button>
      <button class="btn" data-action="show-shortcuts">Keyboard Shortcuts</button>
    </div>
    <div class="welcome-grid">
      <div class="welcome-card">
        <h3>Recent folders</h3>
        ${recents.folders.length
          ? recents.folders.slice(0, 8).map((p) => `<div class="recent-item" data-click="recent-folder" data-path="${escapeHtml(p)}"><span>${escapeHtml(basename(p.replace(/\/+$/, '')) || p)}</span><span class="path">${escapeHtml(p)}</span></div>`).join('')
          : '<div class="empty-hint">No recent folders yet.</div>'}
      </div>
      <div class="welcome-card">
        <h3>Recent files</h3>
        ${recents.files.length
          ? recents.files.slice(0, 8).map((p) => `<div class="recent-item" data-click="recent-file" data-path="${escapeHtml(p)}"><span>${escapeHtml(basename(p))}</span><span class="path">${escapeHtml(p)}</span></div>`).join('')
          : '<div class="empty-hint">No recent files yet.</div>'}
      </div>
    </div>
  `;
}

function renderStatusBar() {
  const bar = document.getElementById('statusbar');
  if (!bar) return;
  const tab = activeTab();
  const git = state.git;
  const diag = totalDiagnostics();
  const cov = coverageSummary();
  const statusClass = state.status.kind === 'error' ? 'error' : '';
  let left = '';
  if (git?.isRepo) {
    left += `<button class="status-item" data-action="show-changes" title="Source control">⑂ ${escapeHtml(git.branch || 'detached')}${git.ahead ? ` ↑${git.ahead}` : ''}${git.behind ? ` ↓${git.behind}` : ''}</button>`;
  }
  if (state.gitBusy) left += `<span class="status-item">${escapeHtml(state.gitBusy)}…</span>`;
  if (state.gitError) {
    left += `<button class="status-item status-pill" data-action="show-git-error">⚠ Git error · Details</button>`;
  }
  if (state.lastReplace.undoId) {
    left += `<button class="status-item" data-action="undo-replace" title="Undo last Replace All">↶ Undo Replace</button>`;
  } else if (state.lastReplace.redoId) {
    left += `<button class="status-item" data-action="redo-replace" title="Redo Replace All">↷ Redo Replace</button>`;
  }
  if (state.status.message) {
    left += `<span class="status-item status-message ${statusClass}" title="${escapeHtml(state.status.message)}">${escapeHtml(state.status.message)}</span>`;
  }
  if (!tab && state.activeView === 'editor') {
    // still show git/status
  }
  if (cov) {
    left += `<button class="status-item" data-action="toggle-coverage-popover" title="Coverage summary">${escapeHtml(cov.label)}</button>`;
  }
  if (diag.total) {
    left += `<button class="status-item ${diag.errors ? 'error' : 'warn'}" data-action="show-problems" title="Show problems">✖ ${diag.errors} ⚠ ${diag.warnings}</button>`;
  }
  if (state.search.pending) {
    left += `<button class="status-item" data-action="cancel-search">${state.search.cancelling ? 'Cancelling search…' : 'Searching… (cancel)'}</button>`;
  }
  let right = '';
  if (tab) {
    if (tab.kind === 'image') {
      const zoom = imageZoomPercent(tab) ?? '—';
      const dims = tab.image.dimensions || (tab.image.loading ? 'Loading…' : '');
      right += `<span class="status-item">${escapeHtml(tab.image.format || '')} ${escapeHtml(dims)}</span>`;
      right += `<button class="status-item" data-action="zoom-out" title="Zoom out">−</button>`;
      right += `<button class="status-item" data-action="zoom-fit" title="Fit to pane">${zoom}%</button>`;
      right += `<button class="status-item" data-action="zoom-in" title="Zoom in">+</button>`;
      right += `<button class="status-item" data-action="zoom-actual" title="Actual size">1:1</button>`;
    } else {
      right += `<button class="status-item" id="status-cursor" data-action="goto-line" title="Go to line">Ln ${state.lastCursor.line}, Col ${state.lastCursor.col}${state.lastCursor.selected ? ` (${state.lastCursor.selected} selected)` : ''}</button>`;
      right += `<button class="status-item" data-action="change-indent" title="Indentation">Spaces: ${state.settings.indentWidth}</button>`;
      right += `<button class="status-item" data-action="toggle-eol" title="Line endings">${lineEndingLabel(tab.text)}</button>`;
      right += `<span class="status-item">${escapeHtml(languageLabel(tab.rel))}</span>`;
      right += `<button class="status-item" data-action="font-down" title="Decrease font size">${state.settings.fontSize}px</button>`;
    }
  }
  bar.innerHTML = `
    ${left}
    <span class="status-spacer"></span>
    ${right}
  `;
}

function coverageSummary() {
  const data = state.coverage.data;
  if (!data) return null;
  const s = data.summary;
  const pct = s.linesTotal > 0 ? Math.round((s.linesHit / s.linesTotal) * 100) : null;
  return { summary: s, pct, label: `Coverage ${pct ?? '—'}%${state.coverage.visible ? '' : ' (off)'}` };
}

function coverageLinesForTab(tab) {
  if (!state.coverage.visible || !state.coverage.data) return [];
  const file = state.coverage.data.files.find((f) => f.rel === tab.rel);
  return file ? file.lines : [];
}

function updateCoverageForTab(tab) {
  if (!tab || !tab._coverageComp) return;
  const group = groupOfTab(tab);
  if (!group) return;
  const dom = groupDom[group];
  if (!dom?.view || dom.renderedTabId !== tab.id) return;
  try {
    dom.view.dispatch({ effects: tab._coverageComp.reconfigure(coverageDecorationsExtension(coverageLinesForTab(tab))) });
  } catch {}
}

function applyDiagnosticsForTab(tab, view) {
  if (!tab || !view) return;
  const list = state.diagnostics.get(tab.rel) || [];
  try {
    applyDiagnosticsToView(view, list, tab.rel);
  } catch (err) {
    console.warn('diagnostics failed', err);
  }
}

async function revealInEditor(rel, line, col = 1, len = 0) {
  const tab = allTabs().find((t) => t.rel === rel);
  if (!tab) return;
  const group = groupOfTab(tab);
  if (group) activateTab(group, tab.id);
  const dom = groupDom[group];
  if (!dom?.view || tab.kind === 'image') return;
  const doc = dom.view.state.doc;
  const lineInfo = doc.line(Math.min(Math.max(1, line), doc.lines));
  const from = Math.min(lineInfo.to, lineInfo.from + Math.max(0, col - 1));
  const to = Math.min(lineInfo.to, from + Math.max(0, len));
  dom.view.dispatch({ selection: { anchor: from, head: to }, scrollIntoView: true });
  dom.view.focus();
  updateCursorStatus(dom.view.state);
}

// ---------------------------------------------------------------------------
// Main view (editor / changes / history / blame / compare)
// ---------------------------------------------------------------------------

function renderMainView() {
  const editorRoot = document.getElementById('editor-groups');
  const viewRoot = document.getElementById('view-root');
  if (state.activeView === 'editor') {
    editorRoot.style.display = 'flex';
    viewRoot.style.display = 'none';
    viewRoot.innerHTML = '';
    renderEditorGroups();
    renderStatusBar();
    return;
  }
  editorRoot.style.display = 'none';
  viewRoot.style.display = 'flex';
  const focus = captureFocus(viewRoot);
  if (state.activeView === 'changes') renderChangesView(viewRoot);
  else if (state.activeView === 'history') renderHistoryView(viewRoot);
  else if (state.activeView === 'blame') renderBlameView(viewRoot);
  else if (state.activeView === 'compare' && state.compare) renderCompareView(viewRoot);
  restoreFocus(focus);
  renderStatusBar();
}

function showChangesView() {
  state.activeView = 'changes';
  state.diff = null;
  state.diffAutoTried = false;
  renderMainView();
  refreshGitAndView();
}

function showHistoryView() {
  state.activeView = 'history';
  state.history.compare = null;
  state.history.fileSelected = null;
  renderMainView();
  loadHistory();
}

function changesListHtml(g) {
  const row = (entry, staged) => `
    <div class="change-row" data-click="change-row" data-rel="${escapeHtml(entry.rel)}" data-staged="${staged ? '1' : '0'}" title="${escapeHtml(entry.rel)}">
      <span class="status status-${escapeHtml((entry.status || 'M')[0])}">${escapeHtml((entry.status || 'M')[0])}</span>
      <span class="rel">${escapeHtml(entry.rel)}</span>
      ${state.diff && state.diff.rel === entry.rel && state.diffStaged === staged ? '<span class="badge">viewing</span>' : ''}
    </div>`;
  let html = '';
  if (g.conflicts.length) html += `<div class="section-title">Conflicts</div>${g.conflicts.map((e) => row(e, false)).join('')}`;
  if (g.staged.length) html += `<div class="section-title">Staged <button class="icon-btn" data-action="unstage-all">Unstage all</button></div>${g.staged.map((e) => row(e, true)).join('')}`;
  if (g.unstaged.length) html += `<div class="section-title">Changes <button class="icon-btn" data-action="stage-all">Stage all</button></div>${g.unstaged.map((e) => row(e, false)).join('')}`;
  if (!g.staged.length && !g.unstaged.length && !g.conflicts.length) html = '<div class="empty-hint">Working tree clean.</div>';
  return html;
}

function diffHtml(rows) {
  return state.diffMode === 'split'
    ? `<div class="diff-view diff-split">${rowsToSplitHtml(rows)}</div>`
    : `<div class="diff-view">${rowsToHtml(rows)}</div>`;
}

function diffModeToggle() {
  const button = (mode, label) => `<button data-action="diff-mode" data-mode="${mode}" class="${state.diffMode === mode ? 'active' : ''}">${label}</button>`;
  return `<div class="segmented">${button('split', 'Side by side')}${button('unified', 'Unified')}</div>`;
}

function renderChangesView(root) {
  const g = state.git;
  if (!g || !g.isRepo) {
    root.innerHTML = `<div class="git-workspace"><div class="git-header"><h2>Changes</h2></div><div class="empty-hint">This workspace is not a Git repository.</div></div>`;
    return;
  }
  const total = g.staged.length + g.unstaged.length + g.conflicts.length;
  let detail = '';
  if (state.diff) {
    if (state.diff.loading) {
      detail = `<div class="empty-hint">Loading diff…</div>`;
    } else if (state.diff.error) {
      detail = `<div class="empty-hint" style="color:var(--danger)">${escapeHtml(state.diff.error)}</div>`;
    } else {
      detail = `${diffHtml(parseUnifiedDiff(state.diff.patch || ''))}`;
    }
  } else {
    detail = `<div class="empty-hint">Select a changed file to view its diff.</div>`;
  }
  root.innerHTML = `
    <div class="git-workspace">
      <div class="git-header">
        <h2>Changes</h2>
        <span class="branch-chip">${escapeHtml(g.branch || 'detached')}</span>
        <span class="badge">${total}</span>
        <span class="grow"></span>
        <button class="btn" data-action="refresh-git">Refresh</button>
        <button class="btn" data-action="stage-all" ${!g.unstaged.length ? 'disabled' : ''}>Stage all</button>
        <button class="btn" data-action="unstage-all" ${!g.staged.length ? 'disabled' : ''}>Unstage all</button>
        <button class="btn" data-action="show-history">History</button>
        <button class="btn" data-action="close-view">Close</button>
      </div>
      <div class="git-body">
        <div class="git-list"><div class="panel-scroll">${changesListHtml(g)}</div></div>
        <div class="git-detail" style="flex:1">
          <div class="git-header">
            ${state.diff ? `<strong>${escapeHtml(state.diff.rel)}</strong><span class="badge">${state.diffStaged ? 'staged' : 'working'}</span>
              ${state.diffStaged ? `<button class="btn" data-action="unstage-file" data-rel="${escapeHtml(state.diff.rel)}">Unstage</button>` : `<button class="btn" data-action="stage-file" data-rel="${escapeHtml(state.diff.rel)}">Stage</button>`}` : '<span>Diff</span>'}
            <span class="grow"></span>
            ${diffModeToggle()}
          </div>
          <div class="git-detail-scroll">${detail}</div>
        </div>
      </div>
    </div>
  `;
  if (!state.diff && !state.diffAutoTried) {
    const first = g.conflicts[0] || g.unstaged[0] || g.staged[0];
    if (first) {
      state.diffAutoTried = true;
      openChangeDiff(first.rel, !!g.staged.find((e) => e.rel === first.rel), true);
    }
  }
}

async function openChangeDiff(rel, staged, silent = false) {
  state.diff = { rel, staged, patch: '', loading: true, error: null };
  state.diffStaged = staged;
  if (state.activeView !== 'changes') {
    state.activeView = 'changes';
    renderMainView();
  } else if (!silent) {
    renderMainView();
  }
  try {
    const patch = await invoke('git_diff', { root: state.root, rel, staged });
    if (state.diff?.rel !== rel || state.diffStaged !== staged) return;
    state.diff = { rel, staged, patch, loading: false, error: null };
  } catch (err) {
    state.diff = { rel, staged, patch: '', loading: false, error: errMessage(err) };
    if (err && err.stderr !== undefined) logError('Diff failed', err);
  }
  renderMainView();
  renderSidebar();
}

function highlightTerms(text, query) {
  const terms = (query || '').trim().split(/\s+/).filter(Boolean).map((t) => t.replace(/[.*+?^${}()|[\]\\]/g, '\\$&'));
  let html = escapeHtml(text);
  if (!terms.length) return html;
  const re = new RegExp(`(${terms.join('|')})`, 'gi');
  return html.replace(re, '<mark>$1</mark>');
}

function formatDate(iso) {
  if (!iso) return '';
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return iso;
  return d.toLocaleDateString(undefined, { year: 'numeric', month: 'short', day: 'numeric' });
}

function renderHistoryView(root) {
  const h = state.history;
  const query = h.query || '';
  const commits = h.commits || [];
  const selected = commits.find((c) => c.hash === h.selectedHash);
  let detailHtml = '';
  if (h.compare) {
    detailHtml = `
      <div class="git-header">
        <strong>${escapeHtml(h.compare.label || 'Compare')}</strong>
        <span class="grow"></span>
        ${diffModeToggle()}
        <button class="btn" data-action="clear-history-compare">Back to commit</button>
      </div>
      <div class="git-detail-scroll">
        ${h.compare.loading ? '<div class="empty-hint">Loading comparison…</div>' : diffHtml(parseUnifiedDiff(h.compare.patch || ''))}
      </div>
    `;
  } else if (selected && h.detail) {
    const c = h.detail.commit;
    const files = h.detail.files || [];
    const fileChips = files
      .map((f) => `<button class="btn" data-click="history-file" data-rel="${escapeHtml(f.rel)}" style="${h.fileSelected === f.rel ? 'border-color:var(--accent)' : ''}"><span class="status-${escapeHtml((f.status || 'M')[0])}">${escapeHtml((f.status || 'M')[0])}</span> ${escapeHtml(f.rel)}</button>`)
      .join('');
    detailHtml = `
      <div class="git-header" style="align-items:flex-start;flex-direction:column">
        <div style="display:flex;align-items:center;gap:6px;width:100%">
          <strong style="flex:1;overflow:hidden;text-overflow:ellipsis;white-space:nowrap">${escapeHtml(c.subject)}</strong>
          <button class="btn" data-action="copy-commit-full" data-hash="${escapeHtml(c.hash)}">Copy ID</button>
          <button class="btn" data-action="copy-commit-short" data-hash="${escapeHtml(c.short)}">Short</button>
        </div>
        <div style="font-size:11px;color:var(--text-muted)">${escapeHtml(c.author)} &lt;${escapeHtml(c.email)}&gt; · ${escapeHtml(formatDate(c.date))} · <span class="kbd">${escapeHtml(c.short)}</span> ${c.refs ? `· ${escapeHtml(c.refs)}` : ''}</div>
        <div style="display:flex;gap:6px;flex-wrap:wrap">
          <button class="btn" data-action="compare-history-working">Compare with Working Tree</button>
          <button class="btn" data-action="compare-history-head">Compare with HEAD</button>
          <button class="btn" data-action="cherry-pick-commit" data-hash="${escapeHtml(c.hash)}">Cherry-pick</button>
          <button class="btn" data-action="revert-commit" data-hash="${escapeHtml(c.hash)}">Revert</button>
          ${diffModeToggle()}
        </div>
        ${files.length ? `<div style="display:flex;gap:4px;flex-wrap:wrap">${fileChips}</div>` : ''}
      </div>
      <div class="git-detail-scroll">
        ${diffHtml(parseUnifiedDiff((h.fileSelected ? h.filePatch : h.detail.patch) || ''))}
      </div>
    `;
  } else {
    detailHtml = `<div class="empty-hint">Select a commit to view its message and diff.</div>`;
  }
  root.innerHTML = `
    <div class="git-workspace">
      <div class="git-header">
        <h2>History</h2>
        <span class="branch-chip">${escapeHtml(state.git?.branch || '')}</span>
        <span class="grow"></span>
        <button class="btn" data-action="refresh-history">Refresh</button>
        <button class="btn" data-action="show-blame">Blame</button>
        <button class="btn" data-action="close-view">Close</button>
      </div>
      <div class="git-body">
        <div class="git-list">
          <div class="panel-header">
            <input id="history-search" class="input grow" placeholder="Search commits (message, author, hash)…" value="${escapeHtml(query)}" />
          </div>
          <div class="panel-scroll">
            ${h.loading && !commits.length ? '<div class="empty-hint">Loading history…</div>' : ''}
            ${!h.loading && !commits.length ? `<div class="empty-hint">${query ? 'No commits match every search term.' : 'No commits yet.'}</div>` : ''}
            ${commits
              .map(
                (c) => `<div class="list-row commit-row ${c.hash === h.selectedHash ? 'selected' : ''}" data-click="history-row" data-hash="${escapeHtml(c.hash)}">
                  <div class="subject">${highlightTerms(c.subject, query)}</div>
                  <div class="meta">${escapeHtml(c.short)} · ${escapeHtml(c.author)} · ${escapeHtml(formatDate(c.date))}${c.refs ? ` · ${escapeHtml(c.refs)}` : ''}</div>
                </div>`,
              )
              .join('')}
            ${h.hasMore ? `<div style="padding:8px"><button class="btn" data-action="history-more" style="width:100%">Load more</button></div>` : ''}
          </div>
        </div>
        <div class="git-detail">${detailHtml}</div>
      </div>
    </div>
  `;
}

function renderBlameView(root) {
  const b = state.blame;
  if (!b) {
    root.innerHTML = '<div class="git-workspace"><div class="git-header"><h2>Blame</h2></div><div class="empty-hint">Open a file and choose Blame.</div></div>';
    return;
  }
  let body = '';
  if (b.loading) body = '<div class="empty-hint">Loading blame…</div>';
  else if (b.error) body = `<div class="empty-hint" style="color:var(--danger)">${escapeHtml(b.error)}</div>`;
  else {
    body = b.lines
      .map(
        (line) => `<div class="blame-row diff-line" data-click="blame-row" data-rel="${escapeHtml(b.rel)}" data-line="${line.line}" data-hash="${escapeHtml(line.hash)}" data-short="${escapeHtml(line.short)}" style="cursor:pointer">
          <span class="ln" style="width:42px">${line.line}</span>
          <span class="blame-meta" style="width:230px;min-width:230px;padding:0 6px;color:var(--text-muted);overflow:hidden;text-overflow:ellipsis;white-space:nowrap;font-family:var(--font-ui);font-size:11px">${escapeHtml(line.short)} ${escapeHtml(line.author)} ${escapeHtml(line.date)}</span>
          <span class="code" style="color:var(--text)">${escapeHtml(line.code)}</span>
        </div>`,
      )
      .join('');
  }
  root.innerHTML = `
    <div class="git-workspace">
      <div class="git-header">
        <h2>Blame · ${escapeHtml(b.rel)}</h2>
        <span class="grow"></span>
        <button class="btn" data-action="show-history">History</button>
        <button class="btn" data-action="close-view">Close</button>
      </div>
      <div class="git-detail-scroll"><div class="diff-view" style="width:100%">${body}</div></div>
    </div>
  `;
}

function renderCompareView(root) {
  const cmp = state.compare;
  root.innerHTML = `
    <div class="git-workspace">
      <div class="git-header">
        <h2>Compare · ${escapeHtml(cmp.rel)}</h2>
        <span class="branch-chip">${escapeHtml(cmp.oldLabel)} → ${escapeHtml(cmp.newLabel)}</span>
        <span class="grow"></span>
        ${diffModeToggle()}
        <button class="btn" data-action="close-view">Close</button>
      </div>
      <div class="git-detail-scroll">
        ${cmp.empty ? '<div class="empty-hint">No differences.</div>' : diffHtml(cmp.rows)}
      </div>
    </div>
  `;
}

async function refreshGit() {
  try {
    const status = await invoke('git_status', { root: state.root });
    state.git = status;
  } catch (err) {
    console.warn('git status failed', err);
  }
  renderSidebar();
  applyDomSettings();
  renderStatusBar();
}

async function refreshGitAndView() {
  await refreshGit();
  if (state.activeView === 'changes') renderMainView();
}

function runGitAction(context, fn, options = {}) {
  if (state.gitBusy) {
    toast('Another Git operation is running', 'error');
    return Promise.resolve(null);
  }
  state.gitBusy = context;
  renderSidebar();
  renderStatusBar();
  return (async () => {
    try {
      const result = await fn();
      if (result?.output) {
        setStatus(result.output.split('\n')[0].slice(0, 160));
      } else {
        setStatus(`${context.replace(/ failed$/i, '')} complete`);
      }
      return result;
    } catch (err) {
      logError(context, err);
      return null;
    } finally {
      state.gitBusy = null;
      await refreshGit();
      if (!options.keepTree) await refreshTree();
      if (state.activeView === 'changes' || state.activeView === 'history' || state.activeView === 'blame') {
        if (state.activeView === 'changes' && state.diff) {
          const d = state.diff;
          if (!state.git?.changes?.some((c) => c.rel === d.rel)) state.diff = null;
          else openChangeDiff(d.rel, state.diffStaged, true);
        }
        renderMainView();
      }
      renderSidebar();
    }
  })();
}

async function stageFile(rel) {
  await runGitAction('Stage failed', () => invoke('git_stage', { root: state.root, rels: [rel] }), { keepTree: true });
}
async function unstageFile(rel) {
  await runGitAction('Unstage failed', () => invoke('git_unstage', { root: state.root, rels: [rel] }), { keepTree: true });
}
async function stageAll() {
  const rels = [...(state.git?.unstaged || []), ...(state.git?.conflicts || [])].map((c) => c.rel);
  if (!rels.length) return;
  await runGitAction('Stage failed', () => invoke('git_stage', { root: state.root, rels }), { keepTree: true });
}
async function unstageAll() {
  const rels = (state.git?.staged || []).map((c) => c.rel);
  if (!rels.length) return;
  await runGitAction('Unstage failed', () => invoke('git_unstage', { root: state.root, rels }), { keepTree: true });
}
async function discardFile(rel) {
  showModal({
    title: 'Discard changes?',
    message: `Discard working tree changes to ${rel}? This cannot be undone.`,
    buttons: [
      { label: 'Cancel', kind: 'secondary', action: () => closeModal() },
      { label: 'Discard', kind: 'danger', action: () => { closeModal(); runGitAction('Discard failed', () => invoke('git_discard', { root: state.root, rel })); } },
    ],
  });
}
async function commitChanges() {
  const message = state.commitMessage.trim();
  if (!message && !state.commitAmend) {
    toast('Enter a commit message', 'error');
    return;
  }
  const result = await runGitAction('Commit failed', () => invoke('git_commit', { root: state.root, message, amend: state.commitAmend }), { keepTree: true });
  if (result) {
    state.commitMessage = '';
    state.commitAmend = false;
    toast('Committed');
  }
}
async function checkoutBranch(branch) {
  if (!branch || branch === state.git?.branch) return;
  await runGitAction('Checkout failed', () => invoke('git_checkout', { root: state.root, branch }));
}
async function createBranch() {
  openPrompt({
    title: 'New branch',
    message: 'Create and check out a new branch from HEAD.',
    value: '',
    placeholder: 'feature/my-change',
    onOk: async (value) => {
      const name = value.trim();
      if (!name) return;
      closePrompt();
      await runGitAction('Create branch failed', () => invoke('git_create_branch', { root: state.root, name }));
    },
  });
}
function promptMergeBranch() {
  openPrompt({
    title: 'Merge branch',
    message: 'Merge another branch into the current branch.',
    value: '',
    placeholder: 'branch-name',
    onOk: async (value) => {
      const name = value.trim();
      if (!name) return;
      closePrompt();
      await runGitAction('Merge failed', () => invoke('git_merge', { root: state.root, branch: name }));
    },
  });
}

function promptRebaseBranch() {
  openPrompt({
    title: 'Rebase onto branch',
    message: 'Replay current commits onto another branch or revision.',
    value: '',
    placeholder: 'main',
    onOk: async (value) => {
      const name = value.trim();
      if (!name) return;
      closePrompt();
      await runGitAction('Rebase failed', () => invoke('git_rebase', { root: state.root, onto: name }));
    },
  });
}

function fetchGit() {
  runGitAction('Fetch failed', () => invoke('git_fetch', { root: state.root }), { keepTree: true });
}
function pullGit(mode) {
  runGitAction('Pull failed', () => invoke('git_pull', { root: state.root, mode: mode || state.settings.pullMode }), { keepTree: false });
}
function pushGit() {
  runGitAction('Push failed', () => invoke('git_push', { root: state.root, options: state.settings.pushOptions }), { keepTree: true });
}

async function loadHistory(debounce = false) {
  clearTimeout(loadHistory.timer);
  if (debounce) {
    loadHistory.timer = setTimeout(() => loadHistory(), 180);
    return;
  }
  state.history.loading = true;
  if (state.activeView === 'history') renderMainView();
  try {
    const result = await invoke('git_history', {
      root: state.root,
      query: state.history.query || null,
      skip: 0,
      limit: 80,
    });
    state.history.commits = result.commits;
    state.history.hasMore = result.hasMore;
    if (state.history.selectedHash && !result.commits.some((c) => c.hash === state.history.selectedHash)) {
      state.history.selectedHash = null;
      state.history.detail = null;
      state.history.compare = null;
      state.history.fileSelected = null;
    }
    if (!state.history.selectedHash && result.commits.length) {
      state.history.selectedHash = result.commits[0].hash;
      await loadCommitDetail(result.commits[0].hash);
    }
  } catch (err) {
    logError('Could not load history', err);
  }
  state.history.loading = false;
  if (state.activeView === 'history') renderMainView();
}

async function loadMoreHistory() {
  if (!state.history.hasMore || state.history.loading) return;
  state.history.loading = true;
  renderMainView();
  try {
    const result = await invoke('git_history', {
      root: state.root,
      query: state.history.query || null,
      skip: state.history.commits.length,
      limit: 80,
    });
    state.history.commits.push(...result.commits);
    state.history.hasMore = result.hasMore;
  } catch (err) {
    logError('Could not load more commits', err);
  }
  state.history.loading = false;
  renderMainView();
}

async function selectHistoryCommit(hash) {
  state.history.selectedHash = hash;
  state.history.compare = null;
  state.history.fileSelected = null;
  state.history.detail = null;
  renderMainView();
  await loadCommitDetail(hash);
  renderMainView();
}

async function loadCommitDetail(hash) {
  try {
    const detail = await invoke('git_commit_detail', { root: state.root, hash });
    if (state.history.selectedHash !== hash) return;
    state.history.detail = detail;
  } catch (err) {
    logError('Could not load commit', err);
  }
}

async function selectHistoryFile(rel) {
  const hash = state.history.selectedHash;
  if (!hash) return;
  state.history.fileSelected = rel;
  try {
    state.history.filePatch = await invoke('git_commit_file_diff', { root: state.root, hash, rel });
  } catch (err) {
    logError('Could not load file diff', err);
  }
  renderMainView();
}

async function compareHistoryCommit(mode) {
  const hash = state.history.selectedHash;
  if (!hash) return;
  const label = mode === 'working' ? `${hash.slice(0, 7)} → Working Tree` : `${hash.slice(0, 7)} → HEAD`;
  state.history.compare = { mode, label, patch: '', loading: true };
  renderMainView();
  try {
    const patch = await invoke('git_diff_range', { root: state.root, from: hash, to: mode === 'head' ? 'HEAD' : null, rel: null });
    if (state.history.compare?.label !== label) return;
    state.history.compare = { mode, label, patch, loading: false };
  } catch (err) {
    logError('Compare failed', err);
    state.history.compare = null;
  }
  renderMainView();
}

async function loadBlame(rel) {
  const target = rel || activeTab()?.rel;
  if (!target) {
    toast('Open a file to run blame', 'error');
    return;
  }
  state.activeView = 'blame';
  state.blame = { rel: target, lines: [], loading: true, error: null };
  renderMainView();
  try {
    const lines = await invoke('git_blame', { root: state.root, rel: target });
    if (state.blame?.rel !== target) return;
    state.blame = { rel: target, lines, loading: false, error: null };
  } catch (err) {
    state.blame = { rel: target, lines: [], loading: false, error: errMessage(err) };
    if (err && err.stderr !== undefined) logError('Blame failed', err);
  }
  renderMainView();
}

async function compareFileWithHead(rel) {
  try {
    const oldText = await invoke('git_file_at_rev', { root: state.root, rev: 'HEAD', rel });
    const current = await invoke('read_text_file', { root: state.root, rel });
    const diff = buildUnifiedDiff(oldText ?? '', current.text, `HEAD:${rel}`, rel);
    state.compare = { rel, oldLabel: 'HEAD', newLabel: 'Working', rows: diff.rows, empty: diff.empty };
    state.activeView = 'compare';
    renderMainView();
  } catch (err) {
    logError('Compare failed', err);
  }
}

async function compareHistoryFileToWorking() {
  const hash = state.history.selectedHash;
  const cmp = state.history.compare;
  if (!hash) return;
  // Compare a single file from the selected commit to its working-tree version.
  const target = state.history.fileSelected || state.history.detail?.files?.[0]?.rel;
  if (!target) return;
  state.history.fileSelected = target;
  try {
    const oldText = await invoke('git_file_at_rev', { root: state.root, rev: hash, rel: target });
    const current = await invoke('read_text_file', { root: state.root, rel: target });
    const diff = buildUnifiedDiff(oldText ?? '', current.text, `${hash.slice(0, 7)}:${target}`, target);
    state.history.compare = { mode: 'working', label: `${hash.slice(0, 7)} → Working Tree · ${target}`, patch: diff.patch, rows: diff.rows, empty: diff.empty };
    renderMainView();
  } catch (err) {
    logError('Compare failed', err);
  }
}

async function openFileHistory(rel) {
  try {
    const commits = await invoke('git_file_history', { root: state.root, rel, limit: 100 });
    state.activeView = 'history';
    state.history.query = '';
    state.history.commits = commits;
    state.history.hasMore = false;
    state.history.selectedHash = commits[0]?.hash || null;
    state.history.detail = null;
    state.history.compare = null;
    state.history.fileSelected = rel;
    renderMainView();
    if (commits[0]) {
      await loadCommitDetail(commits[0].hash);
      await selectHistoryFile(rel);
    }
  } catch (err) {
    logError('File history failed', err);
  }
}

// ---------------------------------------------------------------------------
// Overlays, prompts, palette and context menus
// ---------------------------------------------------------------------------

function openPrompt({ title, message = '', value = '', placeholder = '', onOk }) {
  state.prompt = { title, message, value, placeholder, onOk };
  renderOverlays();
  requestAnimationFrame(() => {
    const input = document.getElementById('prompt-input');
    if (input) {
      input.focus();
      input.select();
    }
  });
}

function closePrompt() {
  state.prompt = null;
  renderOverlays();
  focusActiveEditor();
}

function showModal({ title, message = '', bodyHtml = '', buttons = [] }) {
  state.modal = { title, message, bodyHtml, buttons: buttons.length ? buttons : [{ label: 'OK', kind: 'primary', action: () => closeModal() }] };
  renderOverlays();
}

function closeModal() {
  state.modal = null;
  renderOverlays();
}

function closeContextMenu() {
  if (!state.contextMenu) return;
  state.contextMenu = null;
  const root = document.getElementById('context-menu-root');
  if (root) root.innerHTML = '';
}

function openContextMenu(items, x, y) {
  state.contextMenu = { items, x, y };
  renderContextMenu();
}

function renderContextMenu() {
  const root = document.getElementById('context-menu-root');
  if (!root) return;
  if (!state.contextMenu) {
    root.innerHTML = '';
    return;
  }
  const { items, x, y } = state.contextMenu;
  const menu = document.createElement('div');
  menu.className = 'context-menu';
  menu.innerHTML = items
    .map((item, i) => {
      if (item.separator) return '<hr>';
      return `<button data-menu-index="${i}" class="${item.danger ? 'danger' : ''}"><span>${escapeHtml(item.label)}</span>${item.shortcut ? `<span class="shortcut">${escapeHtml(item.shortcut)}</span>` : ''}</button>`;
    })
    .join('');
  root.appendChild(menu);
  const rect = menu.getBoundingClientRect();
  menu.style.left = `${Math.min(x, window.innerWidth - rect.width - 6)}px`;
  menu.style.top = `${Math.min(y, window.innerHeight - rect.height - 6)}px`;
  menu.addEventListener('click', (ev) => {
    const btn = ev.target.closest('button[data-menu-index]');
    if (!btn) return;
    const item = items[Number(btn.dataset.menuIndex)];
    closeContextMenu();
    item?.action?.();
  });
}

function renderOverlays() {
  const root = document.getElementById('overlays');
  if (!root) return;
  const focus = captureFocus(root);
  let html = '';
  if (state.palette) {
    const p = state.palette;
    html += `<div class="overlay-backdrop" data-overlay-backdrop="palette">
      <div class="palette-card">
        <input class="palette-input" id="palette-input" placeholder="${escapeHtml(p.placeholder)}" value="${escapeHtml(p.query)}" autocomplete="off" spellcheck="false" />
        <div class="palette-list" id="palette-list"></div>
      </div>
    </div>`;
  }
  if (state.prompt) {
    const p = state.prompt;
    html += `<div class="overlay-backdrop center" data-overlay-backdrop="prompt">
      <div class="modal-card">
        <h3>${escapeHtml(p.title)}</h3>
        ${p.message ? `<p>${escapeHtml(p.message)}</p>` : ''}
        <input class="input" id="prompt-input" value="${escapeHtml(p.value)}" placeholder="${escapeHtml(p.placeholder || '')}" autocomplete="off" spellcheck="false" />
        <div class="modal-actions">
          <button class="btn" data-action="prompt-cancel">Cancel</button>
          <button class="btn primary" data-action="prompt-ok">OK</button>
        </div>
      </div>
    </div>`;
  }
  if (state.modal) {
    const m = state.modal;
    html += `<div class="overlay-backdrop center" data-overlay-backdrop="modal">
      <div class="modal-card">
        <h3>${escapeHtml(m.title)}</h3>
        ${m.message ? `<p>${escapeHtml(m.message)}</p>` : ''}
        ${m.bodyHtml || ''}
        <div class="modal-actions">
          ${m.buttons.map((b, i) => `<button class="btn ${b.kind || ''}" data-action="modal-button" data-index="${i}">${escapeHtml(b.label)}</button>`).join('')}
        </div>
      </div>
    </div>`;
  }
  if (state.shortcutsOpen) {
    html += renderShortcutsOverlay();
  }
  if (state.gitError) {
    html += renderGitErrorOverlay();
  }
  if (state.coverage.popover) {
    html += renderCoveragePopover();
  }
  root.innerHTML = html;
  if (state.palette) updatePaletteList();
  restoreFocus(focus);
}

function renderShortcutsOverlay() {
  const isMac = state.isMac;
  const m = (k) => (isMac ? k : k.replaceAll('⌘', 'Ctrl+').replaceAll('⌥', 'Alt+').replaceAll('⇧', 'Shift+'));
  const rows = [
    ['Quick open', m('⌘P')], ['Command palette', m('⇧⌘P')], ['Workspace symbols', m('⌘T')],
    ['Find / Replace', m('⌘F') + ' / ' + m('⌥⌘F')], ['Workspace search', m('⇧⌘F')],
    ['Save / Save as', m('⌘S') + ' / ' + m('⇧⌘S')], ['Go to line', m('⌘G')],
    ['Go to definition', 'F12'], ['Rename symbol', 'F2'], ['Trigger completion', 'Ctrl+Space'],
    ['Toggle line comment', m('⌘/')], ['Delete line', m('⇧⌘K')], ['Move line up / down', m('⌥↑') + ' / ' + m('⌥↓')],
    ['Copy line up / down', m('⇧⌥↑') + ' / ' + m('⇧⌥↓')], ['Add cursor above / below', m('⌥⌘↑') + ' / ' + m('⌥⌘↓')],
    ['Add next occurrence', m('⌘D')], ['Split editor', m('⌘\\')], ['Toggle sidebar', m('⌘B')],
    ['Format document', m('⇧⌥F')], ['Commit staged changes', m('⌘⏎')],
    ['Show hover', m('⌘I')], ['Zoom in / out', m('⌘+') + ' / ' + m('⌘−')],
    ['Fit image / 100%', m('⌘0') + ' / ' + m('⌘1')], ['Close tab', m('⌘W')],
    ['Reopen closed tab', m('⇧⌘T')], ['Switch tab', m('⌃Tab')], ['Keyboard shortcuts', m('⌘/') + ' ?'],
  ];
  return `<div class="overlay-backdrop center" data-overlay-backdrop="shortcuts">
    <div class="shortcuts-card">
      <div class="panel-header" style="justify-content:space-between"><strong>Keyboard shortcuts</strong><button class="icon-btn" data-action="close-shortcuts">✕</button></div>
      <div class="shortcuts-scroll">
        ${rows.map(([a, k]) => `<div class="shortcut-row"><span>${escapeHtml(a)}</span><kbd>${escapeHtml(k)}</kbd></div>`).join('')}
      </div>
    </div>
  </div>`;
}

function renderGitErrorOverlay() {
  const e = state.gitError;
  const labels = {
    continue: 'Continue', abort: 'Abort', 'pull-rebase': 'Pull with rebase', 'pull-merge': 'Pull with merge',
    commit: 'Commit staged changes', 'open-conflicts': 'Open Source Control', retry: 'Retry', copy: 'Copy stderr',
  };
  return `<div class="overlay-backdrop center" data-overlay-backdrop="git-error">
    <div class="git-error-card">
      <div class="panel-header" style="justify-content:space-between;border-bottom:1px solid var(--border)">
        <strong>${escapeHtml(e.context || 'Git error')}</strong>
        <button class="icon-btn" data-action="close-git-error">✕</button>
      </div>
      <div style="padding:12px;display:flex;flex-direction:column;gap:10px;overflow:auto">
        ${e.message ? `<div style="color:var(--danger)">${escapeHtml(e.message)}</div>` : ''}
        ${e.guidance ? `<div style="color:var(--text-muted);font-size:12px">${escapeHtml(e.guidance)}</div>` : ''}
        <pre>${escapeHtml(e.stderr || e.message || '')}</pre>
        <div class="modal-actions">
          <button class="btn" data-action="copy-git-error">Copy stderr</button>
          ${(e.recovery || []).map((r) => `<button class="btn ${r === 'abort' ? 'danger' : r === 'continue' ? 'primary' : ''}" data-action="git-recovery" data-recovery="${escapeHtml(r)}">${escapeHtml(labels[r] || r)}</button>`).join('')}
          <button class="btn" data-action="close-git-error">Dismiss</button>
        </div>
      </div>
    </div>
  </div>`;
}

function renderCoveragePopover() {
  const c = state.coverage;
  if (!c.data) {
    return `<div class="coverage-popover">
      <h3>Coverage</h3>
      <p style="font-size:12px;color:var(--text-muted);margin:0 0 10px">${c.loading ? 'Loading coverage report…' : c.error ? escapeHtml(c.error) : 'No coverage report loaded.'}</p>
      <div class="modal-actions" style="justify-content:flex-start">
        <button class="btn primary" data-action="coverage-load-report">Load Report…</button>
        <button class="btn" data-action="coverage-refresh">Auto-detect</button>
      </div>
    </div>`;
  }
  const s = c.data.summary;
  const linePct = s.linesTotal ? Math.round((s.linesHit / s.linesTotal) * 100) : 0;
  const branchPct = s.branchesTotal ? Math.round((s.branchesHit / s.branchesTotal) * 100) : null;
  const tab = activeTab();
  const activeCov = tab ? c.data.files.find((f) => f.rel === tab.rel) : null;
  return `<div class="coverage-popover">
    <h3>Coverage · ${escapeHtml(c.data.label)}</h3>
    <div class="coverage-row"><span>Lines</span><span>${s.linesHit} / ${s.linesTotal} · ${linePct}%</span></div>
    <div class="coverage-bar"><div style="width:${linePct}%"></div></div>
    ${branchPct != null ? `<div class="coverage-row"><span>Branches</span><span>${s.branchesHit} / ${s.branchesTotal} · ${branchPct}%</span></div>` : ''}
    <div class="coverage-row"><span>Files mapped</span><span>${c.data.files.length}</span></div>
    ${activeCov ? `<div class="coverage-row"><span>Active file</span><span>${activeCov.summary.linesHit}/${activeCov.summary.linesTotal}${c.stale.has(tab.rel) || c.stale.has(tab.rel) ? ' · stale' : ''}</span></div>` : ''}
    ${state.settings.coverageReport ? `<div class="coverage-row"><span>Report</span><span style="max-width:190px;overflow:hidden;text-overflow:ellipsis;white-space:nowrap" title="${escapeHtml(state.settings.coverageReport)}">${escapeHtml(c.data.label)}</span></div>` : ''}
    <div class="modal-actions" style="justify-content:flex-start;margin-top:10px">
      <button class="btn" data-action="coverage-load-report">Load Report…</button>
      <button class="btn" data-action="coverage-refresh">Refresh</button>
      <button class="btn" data-action="coverage-toggle">${c.visible ? 'Hide overlay' : 'Show overlay'}</button>
      <button class="btn danger" data-action="coverage-clear">Clear</button>
    </div>
  </div>`;
}

function openPalette(kind, items, placeholder) {
  state.palette = {
    kind,
    items,
    rows: items,
    query: '',
    selected: 0,
    placeholder: placeholder || 'Search…',
  };
  updatePaletteRows(true);
  renderOverlays();
  requestAnimationFrame(() => {
    const input = document.getElementById('palette-input');
    if (input) input.focus();
    updatePaletteList();
  });
}

function updatePaletteRows(resetSelection = false) {
  const p = state.palette;
  if (!p) return;
  const q = p.query.trim();
  if (!q) {
    p.rows = p.items;
  } else {
    p.rows = p.items
      .map((item) => ({ item, score: Math.max(fuzzyScore(q, item.label || ''), item.hint ? fuzzyScore(q, `${item.label} ${item.hint}`) - 20 : -1) }))
      .filter((x) => x.score >= 0)
      .sort((a, b) => b.score - a.score)
      .map((x) => x.item);
  }
  if (resetSelection) p.selected = 0;
  else p.selected = Math.min(p.selected, Math.max(0, p.rows.length - 1));
  updatePaletteList();
}

function updatePaletteList() {
  const p = state.palette;
  if (!p) return;
  const list = document.getElementById('palette-list');
  if (!list) return;
  if (!p.rows.length) {
    list.innerHTML = '<div class="palette-empty">No matches</div>';
    return;
  }
  list.innerHTML = p.rows
    .slice(0, 200)
    .map((row, i) => `<div class="palette-row ${i === p.selected ? 'selected' : ''}" data-action="palette-pick" data-index="${i}">
      <span class="label">${escapeHtml(row.label)}${row.detail ? ` <span style="color:var(--text-muted);font-size:11px">${escapeHtml(row.detail)}</span>` : ''}</span>
      ${row.hint ? `<span class="hint">${escapeHtml(row.hint)}</span>` : ''}
    </div>`)
    .join('');
  const selectedEl = list.querySelector('.palette-row.selected');
  selectedEl?.scrollIntoView({ block: 'nearest' });
}

function pickPaletteRow(index) {
  const p = state.palette;
  if (!p) return;
  const row = p.rows[index];
  state.palette = null;
  renderOverlays();
  if (row?.action) {
    row.action();
  }
}

function commandItems() {
  return [
    { label: 'Open File…', hint: modKey('P'), action: () => chooseOpenFile() },
    { label: 'Open Folder…', action: () => chooseOpenFolder() },
    { label: 'New File…', action: () => promptNewFile('') },
    { label: 'New Folder…', action: () => promptNewFolder('') },
    { label: 'Save', hint: modKey('S'), action: () => { const t = activeTab(); if (t) saveTab(t); } },
    { label: 'Save As…', hint: modKey('Shift+S'), action: () => { const t = activeTab(); if (t) saveTabAs(t); } },
    { label: 'Close Tab', hint: modKey('W'), action: () => { const t = activeTab(); if (t) closeTab(t.id); } },
    { label: 'Reopen Closed Tab', hint: modKey('Shift+T'), action: () => reopenClosedTab() },
    { label: 'Open in New Window', action: () => { const t = activeTab(); if (t) openInNewWindow(t.rel); } },
    { label: 'Toggle Sidebar', hint: modKey('B'), action: () => toggleSidebar() },
    { label: 'Toggle Split Editor', hint: modKey('\\'), action: () => toggleSplit() },
    { label: 'Toggle Word Wrap', action: () => toggleWordWrap() },
    { label: 'Toggle Minimap', action: () => toggleMinimap() },
    { label: 'Toggle Side-by-Side / Unified Diff', action: () => { state.diffMode = state.diffMode === 'split' ? 'unified' : 'split'; if (state.activeView !== 'editor') renderMainView(); } },
    { label: 'Toggle Auto Save', action: () => toggleAutoSave() },
    { label: 'Toggle Light / Dark Theme', action: () => toggleTheme() },
    { label: 'Increase Font Size', hint: modKey('+'), action: () => adjustFont(1) },
    { label: 'Decrease Font Size', hint: modKey('−'), action: () => adjustFont(-1) },
    { label: 'Reset Font Size', hint: modKey('0'), action: () => { state.settings.fontSize = 13; applyDomSettings(); scheduleSessionSave(); } },
    { label: 'Quick Open', hint: modKey('P'), action: () => openQuickOpen() },
    { label: 'Find in File', hint: modKey('F'), action: () => findInActive() },
    { label: 'Replace in File', hint: modKey('Alt+F'), action: () => findInActive() },
    { label: 'Workspace Search', hint: modKey('Shift+F'), action: () => { state.settings.sidebarTab = 'search'; if (!state.settings.sidebarOpen) state.settings.sidebarOpen = true; applyDomSettings(); renderSidebar(); document.getElementById('search-query')?.focus(); } },
    { label: 'Workspace Symbols', hint: modKey('T'), action: () => openWorkspaceSymbols() },
    { label: 'Go to Line…', hint: modKey('G'), action: () => promptGotoLine() },
    { label: 'Undo Workspace Replace All', hint: modKey('Alt+Z'), action: () => undoWorkspaceReplace() },
    { label: 'Redo Workspace Replace All', hint: modKey('Alt+Shift+Z'), action: () => redoWorkspaceReplace() },
    { label: 'Command Palette', hint: modKey('Shift+P'), action: () => openCommandPalette() },
    { label: 'Show Changes', action: () => showChangesView() },
    { label: 'Refresh Git Status', action: () => refreshGitAndView() },
    { label: 'Show History', action: () => showHistoryView() },
    { label: 'Blame Active File', action: () => loadBlame() },
    { label: 'Stage All Changes', action: () => stageAll() },
    { label: 'Unstage All Changes', action: () => unstageAll() },
    { label: 'Commit Staged Changes', hint: modKey('Enter'), action: () => commitChanges() },
    { label: 'Fetch', action: () => fetchGit() },
    { label: 'Pull', action: () => pullGit() },
    { label: 'Push', action: () => pushGit() },
    { label: 'Create Branch…', action: () => createBranch() },
    { label: 'Merge Branch…', action: () => promptMergeBranch() },
    { label: 'Rebase onto Branch…', action: () => promptRebaseBranch() },
    { label: 'Compare Active File with Previous (HEAD)', action: () => { const t = activeTab(); if (t) compareFileWithHead(t.rel); } },
    { label: 'Search Commits for Active File…', action: () => { const t = activeTab(); if (t) openFileHistory(t.rel); } },
    { label: 'Format Document', hint: '⇧⌥F', action: () => formatActiveDocument() },
    { label: 'Trigger Completion', hint: 'Ctrl+Space', action: () => { const dom = groupDom[state.activeGroup]; if (dom?.view) startCompletion(dom.view); } },
    { label: 'Show Hover', hint: modKey('I'), action: () => requestHoverAtCursor() },
    { label: 'Go to Definition', hint: 'F12', action: () => goToDefinition() },
    { label: 'Find References', action: () => findReferences() },
    { label: 'Rename Symbol', hint: 'F2', action: () => renameSymbol() },
    { label: 'Code Actions…', action: () => requestCodeActions() },
    { label: 'Toggle Line Comment', hint: modKey('/'), action: () => editorCommand(toggleComment) },
    { label: 'Delete Line', hint: modKey('Shift+K'), action: () => editorCommand(deleteLine) },
    { label: 'Move Line Up', hint: state.isMac ? '⌥↑' : 'Alt+↑', action: () => editorCommand(moveLineUp) },
    { label: 'Move Line Down', hint: state.isMac ? '⌥↓' : 'Alt+↓', action: () => editorCommand(moveLineDown) },
    { label: 'Add Next Occurrence', hint: modKey('D'), action: () => editorCommand(selectNextOccurrence) },
    { label: 'Add Cursor Above', hint: modKey('Alt+↑'), action: () => editorCommand(addCursorAbove) },
    { label: 'Add Cursor Below', hint: modKey('Alt+↓'), action: () => editorCommand(addCursorBelow) },
    { label: 'Load Coverage Report…', action: () => loadCoverageReport(true) },
    { label: 'Refresh Coverage', action: () => loadCoverageReport(false) },
    { label: 'Toggle Coverage Overlay', action: () => toggleCoverageOverlay() },
    { label: 'Clear Coverage', action: () => clearCoverage() },
    { label: 'Clear Recent Files and Folders', action: () => clearRecents() },
    { label: 'Help: Keyboard Shortcuts', action: () => { state.shortcutsOpen = true; renderOverlays(); } },
    { label: 'About Tinta', action: () => showAbout() },
  ];
}

function openCommandPalette() {
  openPalette('commands', commandItems(), 'Type a command…');
}

function openQuickOpen() {
  const files = state.tree.filter((e) => !e.isDir);
  const items = files.map((f) => ({
    label: f.rel,
    hint: f.rel.split('/').slice(-2, -1)[0] || '',
    action: () => openFile(f.rel),
  }));
  openPalette('files', items, 'Search files by name…');
}

async function openWorkspaceSymbols() {
  const items = [];
  openPalette('symbols', items, 'Search workspace symbols…');
  const query = state.palette?.query || '';
  try {
    const hits = await invoke('workspace_symbols', { root: state.root, query });
    const mapped = hits.map((h) => ({
      label: h.name,
      detail: `${h.kind} · ${h.rel}:${h.line + 1}`,
      hint: h.kind,
      action: () => openFile(h.rel).then((tab) => {
        if (tab) revealInEditor(h.rel, h.line + 1, h.col + 1, h.name.length);
      }),
    }));
    if (state.palette?.kind === 'symbols') {
      state.palette.items = mapped;
      updatePaletteRows(true);
    }
  } catch (err) {
    logError('Workspace symbols failed', err);
  }
}

function openLocationsPalette(locations, title = 'Locations') {
  const items = locations.map((loc) => ({
    label: `${loc.rel}:${loc.range.start.line + 1}:${loc.range.start.character + 1}`,
    hint: 'location',
    action: () => openFile(loc.rel).then((tab) => {
      if (tab) revealInEditor(loc.rel, loc.range.start.line + 1, loc.range.start.character + 1, 0);
    }),
  }));
  openPalette('locations', items, title);
}

function showShortcuts() {
  state.shortcutsOpen = true;
  renderOverlays();
}

function showAbout() {
  showModal({
    title: 'Tinta',
    message: `Version ${state.version || '0.1.0'} · Tauri ${state.platform}\n\nA lean, keyboard-first text editor with file browser, Git integration, code intelligence, and Markdown/Mermaid preview.`,
    buttons: [{ label: 'Close', kind: 'primary', action: () => closeModal() }],
  });
}

async function openRecentFile(path) {
  const parent = path.replace(/\\/g, '/').split('/').slice(0, -1).join('/') || '/';
  const name = path.replace(/\\/g, '/').split('/').pop() || path;
  if (parent !== state.root) {
    await changeWorkspace(parent, name);
  } else {
    await openFile(name);
  }
  invoke('record_recent_file', { path }).catch(() => {});
}

async function openRecentFolder(path) {
  await changeWorkspace(path, null);
  invoke('record_recent_folder', { path }).catch(() => {});
}

async function clearRecents() {
  await invoke('clear_recents').catch(() => {});
  state.recents = { files: [], folders: [] };
  const welcome = groupDom.left?.welcome;
  if (welcome) welcome.innerHTML = '';
  renderEditorGroups();
  toast('Recent files and folders cleared');
}

async function changeWorkspace(root, openRel) {
  await saveSessionNow().catch(() => {});
  for (const tab of allTabs()) {
    if (state.lspOpen.has(tab.rel)) invoke('lsp_close', { root: state.root, rel: tab.rel }).catch(() => {});
  }
  state.lspOpen.clear();
  state.groups.left = { tabs: [], activeId: null };
  state.groups.right = { tabs: [], activeId: null };
  state.splitOpen = false;
  state.activeView = 'editor';
  state.diff = null;
  state.history = { query: '', commits: [], selectedHash: null, detail: null, hasMore: false, loading: false, compare: null, fileSelected: null };
  state.blame = null;
  state.compare = null;
  state.coverage = { data: null, visible: true, popover: false, stale: new Set(), loading: false, error: null, reportPath: null };
  state.diagnostics.clear();
  state.treeCollapsed.clear();
  state.treeFilter = '';
  state.activeGroup = 'left';
  state.activeView = 'editor';
  if (openRel) state.launchOpenRel = openRel;
  else state.launchOpenRel = null;
  state.root = root;
  state.projectName = basename(root.replace(/\/+$/, '')) || root;
  state.tree = await invoke('list_tree', { root });
  if (openRel) await openFile(openRel);
  renderSidebar();
  applyDomSettings();
  renderMainView();
  await refreshGit();
  await startCoverage();
}

// ---------------------------------------------------------------------------
// Actions
// ---------------------------------------------------------------------------

async function handleAction(action, el, ev) {
  switch (action) {
    case 'toggle-sidebar':
      toggleSidebar();
      break;
    case 'open-file':
      chooseOpenFile();
      break;
    case 'open-folder':
      chooseOpenFolder();
      break;
    case 'command-palette':
      openCommandPalette();
      break;
    case 'show-history':
      showHistoryView();
      break;
    case 'toggle-theme':
      toggleTheme();
      break;
    case 'sidebar-tab':
      state.settings.sidebarTab = el.dataset.tab;
      state.coverage.popover = false;
      renderSidebar();
      scheduleSessionSave();
      break;
    case 'refresh-tree':
      refreshTree();
      break;
    case 'new-file':
      promptNewFile(currentDirContext());
      break;
    case 'new-folder':
      promptNewFolder(currentDirContext());
      break;
    case 'search-option':
      state.search[el.dataset.option] = !state.search[el.dataset.option];
      renderSidebar();
      runWorkspaceSearch();
      break;
    case 'run-search':
      runWorkspaceSearch();
      break;
    case 'cancel-search':
      if (state.search.pending && state.search.activeId != null && !state.search.cancelling) {
        state.search.cancelling = true;
        invoke('search_cancel', { id: state.search.activeId }).catch(() => {});
        renderSidebar();
        renderStatusBar();
      }
      break;
    case 'undo-replace':
      undoWorkspaceReplace();
      break;
    case 'redo-replace':
      redoWorkspaceReplace();
      break;
    case 'replace-all':
      replaceAllWorkspace();
      break;
    case 'tab-view': {
      const tab = activeTab();
      if (!tab) break;
      tab.view = el.dataset.view;
      renderGroup(state.activeGroup);
      if (tab.kind === 'markdown' || tab.kind === 'svg' || tab.kind === 'diagram') renderPreviewForGroup(state.activeGroup);
      scheduleSessionSave();
      break;
    }
    case 'refresh-preview': {
      const tab = activeTab();
      const group = groupOfTab(tab);
      if (tab && group) renderPreviewForGroup(group);
      break;
    }
    case 'diagram-style': {
      const tab = activeTab();
      if (!tab) break;
      tab.diagramStyle = Number(el.dataset.style) || 0;
      renderGroup(state.activeGroup);
      renderPreviewForGroup(state.activeGroup);
      scheduleSessionSave();
      break;
    }
    case 'export-diagram':
      exportDiagramSvg();
      break;
    case 'refresh-git':
      refreshGitAndView();
      break;
    case 'show-changes':
      showChangesView();
      break;
    case 'diff-mode':
      state.diffMode = el.dataset.mode;
      renderMainView();
      break;
    case 'close-view':
      state.activeView = 'editor';
      renderMainView();
      focusActiveEditor();
      break;
    case 'stage-all':
      stageAll();
      break;
    case 'unstage-all':
      unstageAll();
      break;
    case 'stage-file':
      ev.stopPropagation();
      stageFile(el.dataset.rel);
      break;
    case 'unstage-file':
      ev.stopPropagation();
      unstageFile(el.dataset.rel);
      break;
    case 'discard-file':
      ev.stopPropagation();
      discardFile(el.dataset.rel);
      break;
    case 'git-commit':
      commitChanges();
      break;
    case 'git-fetch':
      fetchGit();
      break;
    case 'git-pull':
      pullGit();
      break;
    case 'git-push':
      pushGit();
      break;
    case 'new-branch':
      createBranch();
      break;
    case 'git-continue':
      closeGitError();
      runGitAction('Continue failed', () => invoke('git_continue', { root: state.root }));
      break;
    case 'git-abort':
      closeGitError();
      runGitAction('Abort failed', () => invoke('git_abort', { root: state.root }));
      break;
    case 'show-rebase-todo':
      showRebaseTodo();
      break;
    case 'show-blame':
      loadBlame();
      break;
    case 'refresh-history':
      loadHistory();
      break;
    case 'history-more':
      loadMoreHistory();
      break;
    case 'clear-history-compare':
      state.history.compare = null;
      renderMainView();
      break;
    case 'compare-history-working':
      compareHistoryCommit('working');
      break;
    case 'compare-history-head':
      compareHistoryCommit('head');
      break;
    case 'copy-commit-full':
      copyText(el.dataset.hash);
      break;
    case 'copy-commit-short':
      copyText(el.dataset.hash);
      break;
    case 'cherry-pick-commit':
      runGitAction('Cherry-pick failed', () => invoke('git_cherry_pick', { root: state.root, hash: el.dataset.hash }));
      break;
    case 'revert-commit':
      runGitAction('Revert failed', () => invoke('git_revert', { root: state.root, hash: el.dataset.hash }));
      break;
    case 'close-shortcuts':
      state.shortcutsOpen = false;
      renderOverlays();
      break;
    case 'close-git-error':
      closeGitError();
      break;
    case 'copy-git-error':
      if (state.gitError) copyText(state.gitError.stderr || state.gitError.message);
      break;
    case 'git-recovery':
      handleGitRecovery(el.dataset.recovery);
      break;
    case 'coverage-load-report':
      loadCoverageReport(true);
      break;
    case 'coverage-refresh':
      loadCoverageReport(false);
      break;
    case 'coverage-toggle':
      toggleCoverageOverlay();
      break;
    case 'coverage-clear':
      clearCoverage();
      break;
    case 'toggle-coverage-popover':
      state.coverage.popover = !state.coverage.popover;
      renderOverlays();
      break;
    case 'show-problems':
      state.settings.sidebarTab = 'problems';
      if (!state.settings.sidebarOpen) state.settings.sidebarOpen = true;
      applyDomSettings();
      renderSidebar();
      break;
    case 'clear-diagnostics':
      state.diagnostics.clear();
      renderSidebar();
      renderStatusBar();
      break;
    case 'goto-line':
      promptGotoLine();
      break;
    case 'change-indent':
      promptChangeIndent();
      break;
    case 'toggle-eol':
      toggleLineEndings();
      break;
    case 'font-down':
      adjustFont(-1);
      break;
    case 'zoom-in':
      zoomImageActive('in');
      break;
    case 'zoom-out':
      zoomImageActive('out');
      break;
    case 'zoom-fit':
      zoomImageActive('fit');
      break;
    case 'zoom-actual':
      zoomImageActive('actual');
      break;
    case 'show-git-error':
      if (state.gitError) renderOverlays();
      break;
    case 'show-shortcuts':
      showShortcuts();
      break;
    case 'prompt-cancel':
      closePrompt();
      break;
    case 'prompt-ok':
      submitPrompt();
      break;
    case 'modal-button': {
      const m = state.modal;
      const btn = m?.buttons?.[Number(el.dataset.index)];
      if (btn?.action) await btn.action();
      break;
    }
    case 'palette-pick':
      pickPaletteRow(Number(el.dataset.index));
      break;
    default:
      break;
  }
}

function currentDirContext() {
  const tab = activeTab();
  if (tab) return dirname(tab.rel);
  return '';
}

function handleGitRecovery(action) {
  if (action === 'continue') {
    closeGitError();
    runGitAction('Continue failed', () => invoke('git_continue', { root: state.root }));
  } else if (action === 'abort') {
    closeGitError();
    runGitAction('Abort failed', () => invoke('git_abort', { root: state.root }));
  } else if (action === 'pull-rebase') {
    closeGitError();
    pullGit('rebase');
  } else if (action === 'pull-merge') {
    closeGitError();
    pullGit('merge');
  } else if (action === 'commit') {
    closeGitError();
    state.settings.sidebarTab = 'scm';
    state.settings.sidebarOpen = true;
    applyDomSettings();
    renderSidebar();
    document.getElementById('commit-message')?.focus();
  } else if (action === 'open-conflicts') {
    closeGitError();
    state.settings.sidebarTab = 'scm';
    state.settings.sidebarOpen = true;
    applyDomSettings();
    renderSidebar();
  } else if (action === 'retry') {
    closeGitError();
    refreshGitAndView();
  }
}

function closeGitError() {
  state.gitError = null;
  renderOverlays();
}

async function showRebaseTodo() {
  try {
    const lines = await invoke('git_rebase_todo', { root: state.root });
    state.modal = {
      title: 'Interactive rebase todo',
      message: 'Edit the todo list (pick / reword / edit / squash / fixup / drop). Lines starting with # are comments.',
      bodyHtml: `<textarea id="rebase-todo-input" class="input" style="height:220px;padding:8px;font-family:var(--font-mono);font-size:12px;resize:vertical">${escapeHtml(lines.join('\n'))}</textarea>`,
      buttons: [
        { label: 'Cancel', kind: 'secondary', action: () => closeModal() },
        { label: 'Save todo', kind: 'primary', action: async () => {
          const value = document.getElementById('rebase-todo-input')?.value || '';
          try {
            await invoke('git_write_rebase_todo', { root: state.root, lines: value.split('\n') });
            closeModal();
            toast('Rebase todo updated');
          } catch (err) {
            logError('Rebase todo failed', err);
          }
        } },
      ],
    };
    renderOverlays();
  } catch (err) {
    logError('Could not read rebase todo', err);
  }
}

// ---------------------------------------------------------------------------
// File operations
// ---------------------------------------------------------------------------

async function copyText(text) {
  try {
    await navigator.clipboard.writeText(text);
    setStatus('Copied to clipboard');
  } catch {
    const ta = document.createElement('textarea');
    ta.value = text;
    document.body.appendChild(ta);
    ta.select();
    try { document.execCommand('copy'); setStatus('Copied to clipboard'); } catch {}
    ta.remove();
  }
  closeContextMenu();
}

async function chooseOpenFile() {
  try {
    const path = await invoke('pick_file');
    if (!path) return;
    const normalized = path.replace(/\\/g, '/');
    const idx = normalized.lastIndexOf('/');
    const parent = idx > 0 ? normalized.slice(0, idx) : '/';
    const name = normalized.slice(idx + 1);
    if (parent === state.root) {
      await openFile(name);
    } else {
      await changeWorkspace(parent, name);
    }
    invoke('record_recent_file', { path }).then((r) => { state.recents = r; });
  } catch (err) {
    logError('Open file failed', err);
  }
}

async function chooseOpenFolder() {
  try {
    const path = await invoke('pick_folder');
    if (!path) return;
    await changeWorkspace(path, null);
    invoke('record_recent_folder', { path }).then((r) => { state.recents = r; });
  } catch (err) {
    logError('Open folder failed', err);
  }
}

function promptNewFile(dir) {
  openPrompt({
    title: 'New file',
    message: dir ? `Create inside ${dir}/` : 'Create in workspace root',
    value: dir ? `${dir}/` : '',
    placeholder: 'path/to/file.ext',
    onOk: async (value) => {
      let rel;
      try {
        let raw = value;
        if (dir && !raw.includes('/')) raw = joinRel(dir, raw);
        rel = normalizeRelInput(raw);
        await invoke('create_file', { root: state.root, rel });
      } catch (err) {
        logError('New file failed', err);
        return;
      }
      await refreshTree();
      await openFile(rel);
      focusActiveEditor();
    },
  });
}

function promptNewFolder(dir) {
  openPrompt({
    title: 'New folder',
    message: dir ? `Create inside ${dir}/` : 'Create in workspace root',
    value: dir ? `${dir}/` : '',
    placeholder: 'folder-name',
    onOk: async (value) => {
      try {
        let raw = value;
        if (dir && !raw.includes('/')) raw = joinRel(dir, raw);
        const rel = normalizeRelInput(raw);
        await invoke('create_folder', { root: state.root, rel });
        await refreshTree();
      } catch (err) {
        logError('New folder failed', err);
      }
    },
  });
}

function promptRename(rel) {
  openPrompt({
    title: 'Rename',
    value: rel,
    onOk: async (value) => {
      try {
        let next = normalizeRelInput(value);
        if (!next.includes('/') && rel.includes('/')) {
          next = joinRel(dirname(rel), next);
        }
        if (next === rel) return;
        await invoke('rename_path', { root: state.root, from: rel, to: next });
        updateOpenTabsAfterMove(rel, next);
        await refreshTree();
        await refreshGit();
        renderGroup(state.activeGroup);
      } catch (err) {
        logError('Rename failed', err);
      }
    },
  });
}

function confirmDelete(rel) {
  showModal({
    title: 'Move to Trash?',
    message: `Move ${rel} to the system Trash?`,
    buttons: [
      { label: 'Cancel', kind: 'secondary', action: () => closeModal() },
      { label: 'Move to Trash', kind: 'danger', action: async () => {
        closeModal();
        try {
          await invoke('delete_path', { root: state.root, rel });
          for (const tab of [...allTabs()]) {
            if (tab.rel === rel || tab.rel.startsWith(rel + '/')) closeTabImmediate(tab.id);
          }
          await refreshTree();
          await refreshGit();
        } catch (err) {
          logError('Delete failed', err);
        }
      } },
    ],
  });
}

async function openInNewWindow(rel) {
  try {
    await invoke('open_editor_window', { root: state.root, openRel: rel || null, secondary: true });
  } catch (err) {
    logError('Open window failed', err);
  }
}

function showInFiles(rel) {
  state.settings.sidebarTab = 'files';
  state.settings.sidebarOpen = true;
  state.treeFilter = '';
  state.treeSelected = rel;
  // Expand ancestor folders.
  let dir = dirname(rel);
  while (dir) {
    state.treeCollapsed.delete(dir);
    dir = dirname(dir);
  }
  applyDomSettings();
  renderSidebar();
  requestAnimationFrame(() => {
    document.querySelector(`.tree-row[data-rel="${CSS.escape(rel)}"]`)?.scrollIntoView({ block: 'nearest' });
  });
}

function applySavedStat(tab, stat) {
  tab.savedText = tab.text;
  tab.mtime = stat.mtime;
  tab.dirty = false;
  renderTabStrips();
  updateCoverageForTab(tab);
}

async function saveTab(tab, options = {}) {
  if (!tab) return false;
  if (tab.kind === 'image') {
    toast('Image tabs are read-only', 'error');
    return false;
  }
  try {
    const stat = await invoke('write_text_file', {
      root: state.root,
      rel: tab.rel,
      text: tab.text,
      expectedMtime: options.force ? null : tab.mtime,
    });
    applySavedStat(tab, stat);
    if (!options.quiet) setStatus(`Saved ${tab.rel}`);
    if (state.lspOpen.has(tab.rel)) {
      invoke('lsp_save', { root: state.root, rel: tab.rel, text: tab.text }).catch(() => {});
    }
    scheduleSessionSave();
    return true;
  } catch (err) {
    const msg = errMessage(err);
    if (msg.startsWith('disk-conflict:')) {
      const actual = Number(msg.split(':')[1]);
      showModal({
        title: 'File changed on disk',
        message: `${tab.rel} was modified outside Tinta since it was opened. Overwrite the file on disk with your buffer?`,
        buttons: [
          { label: 'Cancel', kind: 'secondary', action: () => closeModal() },
          { label: 'Reload from disk', action: async () => { closeModal(); await reloadTabFromDisk(tab); } },
          { label: 'Overwrite', kind: 'danger', action: async () => { closeModal(); await saveTab(tab, { force: true }); } },
        ],
      });
      void actual;
      return false;
    }
    logError(`Save failed for ${tab.rel}`, err);
    return false;
  }
}

function saveTabAs(tab) {
  if (!tab || tab.kind === 'image') return;
  openPrompt({
    title: 'Save As',
    message: 'Save the active buffer to a workspace-relative path.',
    value: tab.rel,
    onOk: async (value) => {
      try {
        const nextRel = normalizeRelInput(value);
        const group = groupOfTab(tab);
        let caret = 0;
        if (tab.cmState) caret = tab.cmState.selection.main.head;
        const savedText = tab.text;
        const stat = await invoke('write_text_file', { root: state.root, rel: nextRel, text: savedText, expectedMtime: null });
        tab.savedText = savedText;
        tab.mtime = stat.mtime;
        tab.dirty = false;
        if (nextRel !== tab.rel) {
          if (state.lspOpen.has(tab.rel)) invoke('lsp_close', { root: state.root, rel: tab.rel }).catch(() => {});
          closeTabImmediate(tab.id);
          await refreshTree();
          await openFile(nextRel, { group, caret, view: tab.view });
          const newTab = allTabs().find((t) => t.rel === nextRel);
          if (newTab && savedText !== newTab.savedText) {
            const dom = groupDom[group || 'left'];
            if (dom.view) {
              dom.view.dispatch({ changes: { from: 0, to: dom.view.state.doc.length, insert: savedText } });
            }
          }
        } else {
          renderTabStrips();
        }
      } catch (err) {
        logError('Save As failed', err);
      }
    },
  });
}

async function reloadTabFromDisk(tab) {
  if (!tab || tab.kind === 'image') return;
  try {
    const file = await invoke('read_text_file', { root: state.root, rel: tab.rel });
    tab.savedText = file.text;
    tab.mtime = file.mtime;
    tab.text = file.text;
    tab.dirty = false;
    tab.cmState = null;
    const group = groupOfTab(tab);
    if (group && state.groups[group].activeId === tab.id) {
      renderGroup(group);
    } else {
      renderTabStrips();
    }
  } catch (err) {
    logError('Reload failed', err);
  }
}

async function reloadCleanTabs() {
  for (const tab of allTabs()) {
    if (tab.kind === 'image' || isDirty(tab)) continue;
    try {
      const file = await invoke('read_text_file', { root: state.root, rel: tab.rel });
      tab.mtime = file.mtime;
      if (isDirty(tab) || file.text === tab.text) continue;
      tab.text = file.text;
      tab.savedText = file.text;
      tab.cmState = null;
    } catch {}
  }
  renderEditorGroups();
}

function closeTabImmediate(id) {
  const tab = findTab(id);
  if (!tab) return;
  const group = groupOfTab(tab);
  if (!group) return;
  const g = state.groups[group];
  const idx = g.tabs.findIndex((t) => t.id === id);
  g.tabs.splice(idx, 1);
  if (g.activeId === id) {
    const next = g.tabs[idx] || g.tabs[idx - 1] || null;
    g.activeId = next?.id || null;
  }
  if (group === 'right' && !g.tabs.length) {
    state.splitOpen = false;
    g.activeId = null;
    if (state.activeGroup === 'right') state.activeGroup = 'left';
  }
  if (groupDom[group]?.renderedTabId === id) {
    groupDom[group].renderedTabId = null;
  }
  if (state.lspOpen.has(tab.rel)) {
    invoke('lsp_close', { root: state.root, rel: tab.rel }).catch(() => {});
    state.lspOpen.delete(tab.rel);
  }
  renderEditorGroups();
  renderStatusBar();
  scheduleSessionSave();
}

function closeTab(id) {
  const tab = findTab(id);
  if (!tab) return;
  if (isDirty(tab)) {
    showModal({
      title: `Save changes to ${tab.name}?`,
      message: 'Your changes will be lost if you close without saving.',
      buttons: [
        { label: 'Cancel', kind: 'secondary', action: () => closeModal() },
        { label: "Don't Save", kind: 'danger', action: () => { closeModal(); pushClosedTab(tab); closeTabImmediate(tab.id); focusActiveEditor(); } },
        { label: 'Save', kind: 'primary', action: async () => { closeModal(); pushClosedTab(tab); const ok = await saveTab(tab); if (ok) { closeTabImmediate(tab.id); focusActiveEditor(); } } },
      ],
    });
    return;
  }
  pushClosedTab(tab);
  closeTabImmediate(id);
  focusActiveEditor();
}

function pushClosedTab(tab) {
  state.closedTabs.push({
    rel: tab.rel,
    text: tab.text,
    savedText: tab.savedText,
    view: tab.view,
    caret: tab.cmState?.selection.main.head ?? null,
  });
  if (state.closedTabs.length > 20) state.closedTabs.shift();
}

async function reopenClosedTab() {
  const snapshot = state.closedTabs.pop();
  if (!snapshot) {
    toast('No closed tabs to reopen');
    return;
  }
  const tab = await openFile(snapshot.rel, { view: snapshot.view, caret: snapshot.caret });
  if (tab && snapshot.text != null && snapshot.text !== tab.savedText) {
    const group = groupOfTab(tab);
    const dom = groupDom[group];
    if (dom?.view) {
      dom.view.dispatch({ changes: { from: 0, to: dom.view.state.doc.length, insert: snapshot.text } });
    }
  }
}

function closeOtherTabs(id) {
  const tab = findTab(id);
  if (!tab) return;
  const group = groupOfTab(tab);
  for (const other of [...state.groups[group].tabs]) {
    if (other.id !== id) {
      if (isDirty(other)) {
        toast(`${other.name} has unsaved changes; save or close it first`, 'error');
      } else {
        closeTabImmediate(other.id);
      }
    }
  }
}

function closeAllTabs(group) {
  if (!group) return;
  for (const other of [...state.groups[group].tabs]) {
    if (isDirty(other)) {
      toast(`${other.name} has unsaved changes; save or close it first`, 'error');
    } else {
      closeTabImmediate(other.id);
    }
  }
}

// ---------------------------------------------------------------------------
// Toggles, editor commands, coverage, search replace
// ---------------------------------------------------------------------------

function toggleSidebar() {
  state.settings.sidebarOpen = !state.settings.sidebarOpen;
  applyDomSettings();
  scheduleSessionSave();
}

function toggleTheme() {
  state.theme = state.theme === 'dark' ? 'light' : 'dark';
  state.settings.darkOverride = state.theme === 'dark';
  applyDomSettings();
  configureMermaid(state.theme);
  if (state.settings.sidebarTab === 'scm') renderSidebar();
  renderEditorGroups();
  scheduleSessionSave();
  setStatus(`Theme: ${state.theme}`);
}

function toggleSplit() {
  if (state.splitOpen) {
    if (state.groups.right.tabs.length) {
      const target = state.groups.left;
      for (const tab of state.groups.right.tabs) {
        if (isDirty(tab)) {
          toast(`${tab.name} has unsaved changes; save it before closing the split`, 'error');
          return;
        }
      }
      state.groups.left.tabs.push(...state.groups.right.tabs);
      if (!state.groups.left.activeId && state.groups.right.activeId) state.groups.left.activeId = state.groups.right.activeId;
      state.groups.right = { tabs: [], activeId: null };
    }
    state.splitOpen = false;
    state.activeGroup = 'left';
  } else {
    const tab = activeTab('left');
    if (!tab) {
      state.splitOpen = true;
      state.groups.right = { tabs: [], activeId: null };
    } else {
      state.splitOpen = true;
      state.groups.right = { tabs: [], activeId: null };
      state.activeGroup = 'right';
    }
  }
  applyDomSettings();
  renderEditorGroups();
  renderStatusBar();
  scheduleSessionSave();
}

function toggleWordWrap() {
  state.settings.wordWrap = !state.settings.wordWrap;
  recreateEditorStates();
  setStatus(`Word wrap: ${state.settings.wordWrap ? 'on' : 'off'}`);
  scheduleSessionSave();
}

function toggleMinimap() {
  state.settings.minimap = !state.settings.minimap;
  renderEditorGroups();
  setStatus(`Minimap: ${state.settings.minimap ? 'on' : 'off'}`);
  scheduleSessionSave();
}

function toggleAutoSave() {
  state.settings.autoSave = !state.settings.autoSave;
  setStatus(`Auto save: ${state.settings.autoSave ? 'on' : 'off'}`);
  toast(`Auto save ${state.settings.autoSave ? 'enabled' : 'disabled'}`);
  scheduleSessionSave();
}

function adjustFont(delta) {
  if (zoomImageActive(delta > 0 ? 'in' : 'out')) return;
  state.settings.fontSize = Math.min(32, Math.max(8, state.settings.fontSize + delta));
  applyDomSettings();
  renderStatusBar();
  scheduleSessionSave();
}

function recreateEditorStates() {
  for (const tab of allTabs()) {
    if (tab.kind === 'image') continue;
    tab.cmState = null;
  }
  state.groups.left.activeId && (groupDom.left.renderedTabId = null);
  groupDom.right.renderedTabId = null;
  renderEditorGroups();
}

function activeEditorView() {
  const tab = activeTab();
  if (!tab || tab.kind === 'image') return null;
  return groupDom[groupOfTab(tab) || state.activeGroup]?.view || null;
}

function editorCommand(fn) {
  const view = activeEditorView();
  if (!view) return false;
  const result = fn(view);
  view.focus();
  return result;
}

function focusActiveEditor() {
  const tab = activeTab();
  if (!tab || tab.kind === 'image') return;
  const view = groupDom[groupOfTab(tab) || state.activeGroup]?.view;
  if (view) view.focus();
}

function findInActive() {
  const view = activeEditorView();
  if (!view) return;
  openSearchPanel(view);
}

function promptGotoLine() {
  const tab = activeTab();
  if (!tab || tab.kind === 'image') return;
  openPrompt({
    title: 'Go to line',
    message: 'Enter line or line:column.',
    value: `${state.lastCursor.line}`,
    placeholder: '42 or 42:7',
    onOk: async (value) => {
      const match = value.trim().match(/^(\d+)(?::(\d+))?$/);
      if (!match) return;
      const line = Number(match[1]);
      const col = Number(match[2] || 1);
      await revealInEditor(tab.rel, line, col, 0);
    },
  });
}

function promptChangeIndent() {
  openPrompt({
    title: 'Indentation',
    message: 'Indent width in spaces (1–16).',
    value: String(state.settings.indentWidth),
    onOk: async (value) => {
      const n = Number(value);
      if (!Number.isFinite(n)) return;
      state.settings.indentWidth = Math.min(16, Math.max(1, Math.round(n)));
      state.settings.useTabs = false;
      recreateEditorStates();
      renderStatusBar();
      scheduleSessionSave();
    },
  });
}

function toggleLineEndings() {
  const tab = activeTab();
  if (!tab || tab.kind === 'image') return;
  const view = activeEditorView();
  if (!view) return;
  const text = view.state.doc.toString();
  const next = text.includes('\r\n') ? text.replaceAll('\r\n', '\n') : text.replace(/\r?\n/g, '\r\n');
  view.dispatch({ changes: { from: 0, to: view.state.doc.length, insert: next } });
  markDirty(tab);
  renderStatusBar();
}

async function startCoverage() {
  state.coverage.loading = true;
  state.coverage.error = null;
  const savedPath = state.settings.coverageReport;
  try {
    let data;
    if (savedPath && savedPath !== '') {
      // Only use a saved report if it still exists; otherwise fall back to auto-detection.
      try {
        data = await invoke('coverage_load', { root: state.root, path: savedPath });
      } catch {
        data = await invoke('coverage_load', { root: state.root, path: null });
      }
    } else {
      const auto = await invoke('coverage_auto_detect', { root: state.root });
      if (!auto) {
        state.coverage.loading = false;
        return;
      }
      data = await invoke('coverage_load', { root: state.root, path: auto });
    }
    applyCoverageData(data);
  } catch (err) {
    state.coverage.loading = false;
    state.coverage.error = errMessage(err);
  }
  renderStatusBar();
  if (state.coverage.popover) renderOverlays();
}

function applyCoverageData(data) {
  state.coverage.data = data;
  state.coverage.reportPath = data.path;
  state.coverage.loading = false;
  state.coverage.error = null;
  state.coverage.visible = true;
  state.coverage.stale.clear();
  state.settings.coverageReport = data.path;
  renderEditorGroups();
  renderStatusBar();
  if (state.coverage.popover) renderOverlays();
  scheduleSessionSave();
}

async function loadCoverageReport(pick) {
  try {
    let path = null;
    if (pick) {
      path = await invoke('pick_file');
      if (!path) return;
    }
    const data = await invoke('coverage_load', { root: state.root, path });
    applyCoverageData(data);
    toast(`Loaded coverage · ${data.label}`);
  } catch (err) {
    state.coverage.error = errMessage(err);
    if (pick) logError('Coverage load failed', err);
    renderOverlays();
  }
}

function toggleCoverageOverlay() {
  if (!state.coverage.data) return;
  state.coverage.visible = !state.coverage.visible;
  renderEditorGroups();
  renderStatusBar();
  renderOverlays();
}

function clearCoverage() {
  state.coverage.data = null;
  state.coverage.reportPath = null;
  state.coverage.visible = false;
  state.coverage.error = null;
  state.settings.coverageReport = null;
  renderEditorGroups();
  renderStatusBar();
  renderOverlays();
  scheduleSessionSave();
}

async function replaceAllWorkspace() {
  const s = state.search;
  if (!s.query) return;
  const opts = {
    matchCase: s.matchCase,
    wholeWord: s.wholeWord,
    regex: s.regex,
    include: s.include,
    exclude: s.exclude,
    maxFiles: state.settings.searchMaxFiles,
    maxHits: state.settings.searchMaxHits,
  };
  showModal({
    title: 'Replace in workspace?',
    message: `Replace all matches of "${s.query}" with "${s.replace}" across workspace files.`,
    buttons: [
      { label: 'Cancel', kind: 'secondary', action: () => closeModal() },
      { label: 'Replace All', kind: 'primary', action: async () => {
        closeModal();
        setStatus('Replacing…');
        try {
          const result = await invoke('workspace_replace', { root: state.root, query: s.query, replacement: s.replace, options: opts });
          if (result.error) logError('Replace failed', result.error);
          state.lastReplace = { undoId: result.undoId || null, redoId: null };
          const msg = `Replaced ${result.replacements} occurrence${result.replacements === 1 ? '' : 's'} in ${result.filesChanged} file${result.filesChanged === 1 ? '' : 's'}`;
          toast(msg, 'info', 7000, result.undoId ? { label: 'Undo', fn: undoWorkspaceReplace } : null);
          renderStatusBar();
          await reloadCleanTabs();
          await refreshGit();
          runWorkspaceSearch();
        } catch (err) {
          logError('Replace failed', err);
        }
      } },
    ],
  });
}

async function undoWorkspaceReplace() {
  const id = state.lastReplace.undoId;
  if (!id) {
    toast('No workspace Replace All to undo');
    return;
  }
  try {
    const result = await invoke('workspace_replace_undo', { undoId: id });
    if (result.error) {
      logError('Undo Replace failed', result.error);
      return;
    }
    state.lastReplace = { undoId: null, redoId: result.redoId || null };
    toast(`Undid Replace All in ${result.filesChanged} file${result.filesChanged === 1 ? '' : 's'}`, 'info', 7000, result.redoId ? { label: 'Redo', fn: redoWorkspaceReplace } : null);
    await reloadCleanTabs();
    await refreshGit();
    runWorkspaceSearch();
    renderStatusBar();
  } catch (err) {
    logError('Undo Replace failed', err);
  }
}

async function redoWorkspaceReplace() {
  const id = state.lastReplace.redoId;
  if (!id) {
    toast('No workspace Replace All to redo');
    return;
  }
  try {
    const result = await invoke('workspace_replace_redo', { redoId: id });
    if (result.error) {
      logError('Redo Replace failed', result.error);
      return;
    }
    state.lastReplace = { undoId: result.undoId || null, redoId: null };
    toast(`Redid Replace All in ${result.filesChanged} file${result.filesChanged === 1 ? '' : 's'}`, 'info', 7000, result.undoId ? { label: 'Undo', fn: undoWorkspaceReplace } : null);
    await reloadCleanTabs();
    await refreshGit();
    runWorkspaceSearch();
    renderStatusBar();
  } catch (err) {
    logError('Redo Replace failed', err);
  }
}

async function formatActiveDocument() {
  const tab = activeTab();
  if (!tab || tab.kind === 'image') return;
  if (state.lspOpen.has(tab.rel)) {
    try {
      const out = await invoke('format_document', {
        root: state.root,
        rel: tab.rel,
        text: tab.text,
        indentWidth: state.settings.indentWidth,
        useTabs: state.settings.useTabs,
        allowExternal: false,
      });
      applyFormatted(tab, out.text, out.formatter || out.source);
      return;
    } catch {
      // fall through to LSP
    }
    const token = state.lspTokens++;
    state.pendingFormat = { token, rel: tab.rel };
    const ok = await invoke('lsp_formatting', {
      root: state.root,
      rel: tab.rel,
      text: tab.text,
      tabSize: state.settings.indentWidth,
      insertSpaces: !state.settings.useTabs,
      token,
    }).catch(() => false);
    if (!ok) {
      toast('No formatter available for this file', 'error');
    }
    return;
  }
  try {
    const out = await invoke('format_document', {
      root: state.root,
      rel: tab.rel,
      text: tab.text,
      indentWidth: state.settings.indentWidth,
      useTabs: state.settings.useTabs,
      allowExternal: true,
    });
    applyFormatted(tab, out.text, out.formatter || out.source);
  } catch (err) {
    toast(`Format unavailable: ${errMessage(err)}`, 'error');
  }
}

function applyFormatted(tab, text, formatter) {
  const group = groupOfTab(tab);
  const dom = groupDom[group];
  if (dom?.view && dom.renderedTabId === tab.id) {
    dom.view.dispatch({ changes: { from: 0, to: dom.view.state.doc.length, insert: text } });
  } else {
    tab.text = text;
    markDirty(tab);
  }
  setStatus(`Formatted with ${formatter}`);
}

async function exportDiagramSvg() {
  const tab = activeTab();
  if (!tab || tab.kind !== 'diagram') return;
  const el = groupDom[groupOfTab(tab)]?.preview;
  const svg = el?.querySelector('svg');
  if (!svg) {
    toast('No rendered diagram to export', 'error');
    return;
  }
  const source = svg.outerHTML;
  const target = tab.rel.replace(/\.(mmd|mermaid)$/i, '') + '.svg';
  try {
    await invoke('write_text_file', { root: state.root, rel: target, text: source, expectedMtime: null });
    await refreshTree();
    toast(`Exported ${target}`);
  } catch (err) {
    logError('Export SVG failed', err);
  }
}

// ---------------------------------------------------------------------------
// LSP integration
// ---------------------------------------------------------------------------

function requestLspCompletions(tab, text, byte) {
  return new Promise((resolve) => {
    const token = state.lspTokens++;
    let settled = false;
    const finish = (entries) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      state.lspCompletionWaiters.delete(token);
      resolve(entries || []);
    };
    const timer = setTimeout(() => finish([]), 450);
    state.lspCompletionWaiters.set(token, finish);
    invoke('lsp_completion', { root: state.root, rel: tab.rel, text, byte, token }).then((ok) => {
      if (!ok) finish([]);
    }).catch(() => finish([]));
  });
}

async function openLspDocument(tab) {
  if (!tab || tab.kind === 'image' || !tab.text) return;
  if (state.lspOpen.has(tab.rel)) return;
  const ext = extensionOf(tab.rel);
  if (!['rs', 'py', 'go', 'c', 'h', 'cc', 'cpp', 'cxx', 'hpp', 'hh', 'js', 'mjs', 'cjs', 'jsx', 'ts', 'tsx', 'java', 'kt', 'kts'].includes(ext)) return;
  try {
    const ok = await invoke('lsp_open', { root: state.root, rel: tab.rel, text: tab.text });
    if (ok) state.lspOpen.add(tab.rel);
  } catch {}
}

function startLspPolling() {
  if (lspTimer) return;
  lspTimer = setInterval(async () => {
    if (!state.root) return;
    try {
      const events = await invoke('lsp_poll', { root: state.root });
      for (const ev of events || []) handleLspEvent(ev);
    } catch {}
  }, 180);
}

function handleLspEvent(ev) {
  if (!ev || !ev.kind) return;
  switch (ev.kind) {
    case 'diagnostics': {
      state.diagnostics.set(ev.rel, ev.diagnostics || []);
      renderSidebar();
      renderStatusBar();
      const tab = allTabs().find((t) => t.rel === ev.rel);
      if (tab) {
        const group = groupOfTab(tab);
        if (group && state.groups[group].activeId === tab.id) applyDiagnosticsForTab(tab, groupDom[group].view);
      }
      break;
    }
    case 'hover': {
      if (state.hoverToken !== ev.token) return;
      if (ev.result && typeof ev.result === 'object' && ev.result.Ok) {
        const hover = ev.result.Ok;
        showHoverCard(hover?.markdown || '', hoverCoords.x, hoverCoords.y);
      } else if (ev.result?.Ok === undefined && ev.result && typeof ev.result === 'object' && 'markdown' in ev.result) {
        showHoverCard(ev.result.markdown || '', hoverCoords.x, hoverCoords.y);
      }
      break;
    }
    case 'completion': {
      const waiter = state.lspCompletionWaiters.get(ev.token);
      if (waiter) waiter(ev.entries || []);
      break;
    }
    case 'completionFailed': {
      const waiter = state.lspCompletionWaiters.get(ev.token);
      if (waiter) waiter([]);
      break;
    }
    case 'prepareRename': {
      const pending = state.pendingRename;
      if (!pending || pending.token !== ev.token) return;
      const result = ev.result;
      if (result && result.Err) {
        toast(result.Err, 'error');
        state.pendingRename = null;
        return;
      }
      const target = result?.Ok ?? result;
      const placeholder = target?.placeholder || target?.placeholder === '' ? target.placeholder : '';
      openPrompt({
        title: 'Rename symbol',
        value: placeholder || pending.word || '',
        onOk: async (value) => {
          const name = value.trim();
          if (!name || !state.pendingRename) return;
          const renameToken = state.lspTokens++;
          state.pendingRename.renameToken = renameToken;
          try {
            const ok = await invoke('lsp_rename', {
              root: state.root,
              rel: state.pendingRename.rel,
              text: state.pendingRename.text,
              byte: state.pendingRename.byte,
              newName: name,
              token: renameToken,
            });
            if (!ok) toast('Language server rejected rename', 'error');
          } catch (err) {
            logError('Rename failed', err);
          }
        },
      });
      break;
    }
    case 'rename': {
      const pending = state.pendingRename;
      if (!pending || pending.renameToken !== ev.token) return;
      const result = ev.result;
      if (result?.Err) {
        toast(result.Err, 'error');
      } else if (result?.Ok) {
        applyLspFileEdits(result.Ok).then(() => {
          toast('Renamed');
          state.pendingRename = null;
        });
      }
      break;
    }
    case 'formatting': {
      const pending = state.pendingFormat;
      if (!pending || pending.token !== ev.token) return;
      state.pendingFormat = null;
      const result = ev.result;
      if (result?.Err) {
        toast(result.Err, 'error');
      } else if (result?.Ok) {
        const tab = allTabs().find((t) => t.rel === ev.rel);
        if (tab) {
          const next = applyTextEdits(tab.text, result.Ok);
          applyFormatted(tab, next, 'LSP');
        }
      }
      break;
    }
    case 'definition': {
      const pending = state.pendingDefinition;
      if (!pending || pending.token !== ev.token) return;
      const result = ev.result;
      if (result?.Err) {
        toast(result.Err, 'error');
      } else if (result?.Ok && result.Ok.length) {
        if (result.Ok.length === 1) {
          const loc = result.Ok[0];
          openFile(loc.rel).then((tab) => {
            if (tab) revealInEditor(loc.rel, loc.range.start.line + 1, loc.range.start.character + 1, 0);
          });
        } else {
          openLocationsPalette(result.Ok, 'Definitions');
        }
      } else {
        toast('No definition found');
      }
      break;
    }
    case 'references': {
      const pending = state.pendingReferences;
      if (!pending || pending.token !== ev.token) return;
      const result = ev.result;
      if (result?.Err) toast(result.Err, 'error');
      else if (result?.Ok?.length) openLocationsPalette(result.Ok, 'References');
      else toast('No references found');
      break;
    }
    case 'codeActions': {
      const pending = state.pendingCodeActions;
      if (!pending || pending.token !== ev.token) return;
      const result = ev.result;
      if (result?.Err) {
        toast(result.Err, 'error');
      } else if (result?.Ok?.length) {
        openPalette(
          'actions',
          result.Ok.map((a) => ({
            label: a.title,
            hint: a.kind || (a.preferred ? 'preferred' : ''),
            action: () => applyLspFileEdits(a.edits || []),
          })),
          'Code actions…',
        );
      } else {
        toast('No code actions available');
      }
      break;
    }
    case 'codeActionsFailed': {
      if (ev.message) toast(ev.message, 'error');
      break;
    }
    case 'workspaceSymbols': {
      const result = ev.result;
      if (result?.Ok?.length) {
        openPalette(
          'symbols',
          result.Ok.map((s) => ({
            label: s.name,
            hint: `${s.rel}:${s.line + 1}`,
            detail: kindLabelFromLsp(s.kind),
            action: () => openFile(s.rel).then((tab) => { if (tab) revealInEditor(s.rel, s.line + 1, s.character + 1, s.name.length); }),
          })),
          'Workspace symbols…',
        );
      }
      break;
    }
    case 'serverUnavailable': {
      if (!state.lspUnavailable.has(ev.language)) {
        state.lspUnavailable.set(ev.language, ev.message || ev.command);
        setStatus(`No ${ev.language} language server; using built-in heuristics`);
      }
      break;
    }
    case 'serverError': {
      console.warn('LSP server error', ev);
      break;
    }
    default:
      break;
  }
}

function kindLabelFromLsp(kind) {
  const map = { 12: 'fn', 6: 'method', 23: 'struct', 5: 'class', 10: 'enum', 11: 'interface', 14: 'const', 13: 'var', 9: 'mod' };
  return map[kind] || 'symbol';
}

function lspPositionToOffset(text, pos) {
  const lines = text.split('\n');
  let offset = 0;
  for (let i = 0; i < Math.min(pos.line, lines.length); i++) offset += lines[i].length + 1;
  const line = lines[Math.min(pos.line, lines.length - 1)] || '';
  return offset + Math.min(pos.character, line.length);
}

function applyTextEdits(text, edits) {
  const sorted = [...(edits || [])].sort((a, b) => {
    const ao = lspPositionToOffset(text, a.range.start);
    const bo = lspPositionToOffset(text, b.range.start);
    return bo - ao;
  });
  let out = text;
  for (const edit of sorted) {
    const from = lspPositionToOffset(out, edit.range.start);
    const to = lspPositionToOffset(out, edit.range.end);
    out = out.slice(0, from) + edit.newText + out.slice(to);
  }
  return out;
}

async function applyLspFileEdits(fileEdits) {
  for (const fe of fileEdits || []) {
    try {
      const openTab = allTabs().find((t) => t.rel === fe.rel);
      let text;
      let mtime = null;
      if (openTab) {
        text = openTab.text;
      } else {
        const file = await invoke('read_text_file', { root: state.root, rel: fe.rel });
        text = file.text;
        mtime = file.mtime;
      }
      const next = applyTextEdits(text, fe.edits || []);
      const stat = await invoke('write_text_file', { root: state.root, rel: fe.rel, text: next, expectedMtime: mtime });
      if (openTab) {
        openTab.text = next;
        openTab.savedText = next;
        openTab.mtime = stat.mtime;
        openTab.dirty = false;
        openTab.cmState = null;
        const group = groupOfTab(openTab);
        if (group && state.groups[group].activeId === openTab.id) renderGroup(group);
      }
    } catch (err) {
      logError(`Edit failed for ${fe.rel}`, err);
    }
  }
  renderTabStrips();
  await refreshGit();
}

function editToken() {
  return state.lspTokens++;
}

async function goToDefinition() {
  const tab = activeTab();
  const view = activeEditorView();
  if (!tab || !view) return;
  const byte = view.state.selection.main.head;
  if (state.lspOpen.has(tab.rel)) {
    const token = state.lspTokens++;
    state.pendingDefinition = { token };
    try {
      const ok = await invoke('lsp_definition', { root: state.root, rel: tab.rel, text: tab.text, byte, token });
      if (ok) return;
    } catch {}
  }
  // Heuristic fallback: search workspace symbols by identifier under caret.
  try {
    const ident = await invoke('heuristic_identifier_at', { text: tab.text, caret: byte });
    if (!ident) {
      toast('No identifier at cursor');
      return;
    }
    const hits = await invoke('workspace_symbols', { root: state.root, query: ident.name });
    const match = hits.find((h) => h.name === ident.name) || hits[0];
    if (match) {
      const target = await openFile(match.rel);
      if (target) revealInEditor(match.rel, match.line + 1, match.col + 1, match.name.length);
    } else {
      toast(`No definition found for ${ident.name}`);
    }
  } catch (err) {
    logError('Go to definition failed', err);
  }
}

async function findReferences() {
  const tab = activeTab();
  const view = activeEditorView();
  if (!tab || !view) return;
  const byte = view.state.selection.main.head;
  if (state.lspOpen.has(tab.rel)) {
    const token = state.lspTokens++;
    state.pendingReferences = { token };
    try {
      const ok = await invoke('lsp_references', { root: state.root, rel: tab.rel, text: tab.text, byte, token });
      if (ok) return;
    } catch {}
  }
  const ident = await invoke('heuristic_identifier_at', { text: tab.text, caret: byte }).catch(() => null);
  if (!ident) {
    toast('No identifier at cursor');
    return;
  }
  const occurrences = await invoke('heuristic_rename_occurrences', { text: tab.text, rel: tab.rel, name: ident.name }).catch(() => []);
  if (!occurrences.length) {
    toast('No references found');
    return;
  }
  openLocationsPalette(
    occurrences.map((o) => {
      const before = tab.text.slice(0, o.start);
      const line = before.split('\n').length - 1;
      const character = o.start - (before.lastIndexOf('\n') + 1);
      return { rel: tab.rel, range: { start: { line, character }, end: { line, character: character + ident.name.length } } };
    }),
    'References',
  );
}

async function renameSymbol() {
  const tab = activeTab();
  const view = activeEditorView();
  if (!tab || !view) return;
  const byte = view.state.selection.main.head;
  const ident = await invoke('heuristic_identifier_at', { text: tab.text, caret: byte }).catch(() => null);
  if (state.lspOpen.has(tab.rel)) {
    try {
      const support = await invoke('lsp_rename_support', { root: state.root, rel: tab.rel });
      const prepareSupported = Array.isArray(support) ? support[0] : support?.prepare;
      const renameSupported = Array.isArray(support) ? support[1] : support?.rename;
      if (renameSupported) {
        if (prepareSupported) {
          const token = state.lspTokens++;
          state.pendingRename = { token, rel: tab.rel, text: tab.text, byte, word: ident?.name || '' };
          const ok = await invoke('lsp_prepare_rename', { root: state.root, rel: tab.rel, text: tab.text, byte, token });
          if (ok) return;
          state.pendingRename = null;
        } else {
          openPrompt({
            title: 'Rename symbol',
            value: ident?.name || '',
            onOk: async (value) => {
              const name = value.trim();
              if (!name) return;
              const token = state.lspTokens++;
              state.pendingRename = { rel: tab.rel, text: tab.text, byte, renameToken: token };
              await invoke('lsp_rename', { root: state.root, rel: tab.rel, text: tab.text, byte, newName: name, token }).catch((err) => logError('Rename failed', err));
            },
          });
          return;
        }
      }
    } catch {}
  }
  if (!ident) {
    toast('No identifier at cursor');
    return;
  }
  openPrompt({
    title: `Rename ${ident.name}`,
    message: 'Rename occurrences in this file (built-in heuristic; language server unavailable).',
    value: ident.name,
    onOk: async (value) => {
      const next = value.trim();
      if (!next || next === ident.name) return;
      const occurrences = await invoke('heuristic_rename_occurrences', { text: tab.text, rel: tab.rel, name: ident.name }).catch(() => []);
      const liveTab = findTab(tab.id);
      const targetView = activeEditorView();
      if (!liveTab || !targetView || !occurrences.length) return;
      const changes = occurrences
        .sort((a, b) => b.start - a.start)
        .map((o) => ({ from: Math.min(o.start, targetView.state.doc.length), to: Math.min(o.end, targetView.state.doc.length), insert: next }));
      targetView.dispatch({ changes });
      targetView.focus();
      setStatus(`Renamed ${occurrences.length} occurrence${occurrences.length === 1 ? '' : 's'}`);
    },
  });
}

async function requestCodeActions() {
  const tab = activeTab();
  const view = activeEditorView();
  if (!tab || !view) return;
  if (!state.lspOpen.has(tab.rel)) {
    toast('No language server for this file');
    return;
  }
  const token = state.lspTokens++;
  state.pendingCodeActions = { token };
  const sel = view.state.selection.main;
  try {
    const ok = await invoke('lsp_code_actions', { root: state.root, rel: tab.rel, text: tab.text, start: sel.from, end: sel.to, token });
    if (!ok) toast('No code actions available');
  } catch (err) {
    logError('Code actions failed', err);
  }
}

function requestHoverAtCursor() {
  const tab = activeTab();
  const view = activeEditorView();
  if (!tab || !view) return;
  if (!state.lspOpen.has(tab.rel)) {
    toast('No language server for this file');
    return;
  }
  const byte = view.state.selection.main.head;
  const coords = view.coordsAtPos(byte);
  if (coords) hoverCoords = { x: coords.left, y: coords.bottom + 8 };
  const token = state.lspTokens++;
  state.hoverToken = token;
  invoke('lsp_hover', { root: state.root, rel: tab.rel, text: tab.text, byte, token }).catch(() => {});
}

function showHoverCard(markdown, x, y) {
  if (!markdown || !markdown.trim()) return;
  state.hover = { markdown };
  let el = document.getElementById('hover-card');
  if (!el) {
    el = document.createElement('div');
    el.id = 'hover-card';
    el.className = 'hover-card';
    document.body.appendChild(el);
  }
  el.innerHTML = markdownToSafeHtml(markdown);
  el.style.left = `${Math.min(x, window.innerWidth - 540)}px`;
  el.style.top = `${Math.min(y, window.innerHeight - 340)}px`;
}

function hideHoverCard() {
  state.hover = null;
  document.getElementById('hover-card')?.remove();
}

function setupHoverTracking() {
  document.addEventListener('mousemove', (ev) => {
    const editor = ev.target.closest?.('.cm-editor');
    if (!editor) {
      if (state.hover && !ev.target.closest?.('#hover-card')) hideHoverCard();
      return;
    }
    const view = EditorView.findFromDOM(editor);
    const tab = activeTab();
    if (!view || !tab || tab.kind === 'image' || !state.lspOpen.has(tab.rel)) return;
    const pos = view.posAtCoords({ x: ev.clientX, y: ev.clientY });
    if (pos == null) return;
    hoverCoords = { x: ev.clientX + 12, y: ev.clientY + 16 };
    clearTimeout(hoverTimer);
    hoverTimer = setTimeout(() => {
      const token = state.lspTokens++;
      state.hoverToken = token;
      invoke('lsp_hover', { root: state.root, rel: tab.rel, text: tab.text, byte: pos, token }).catch(() => {});
    }, 450);
  });
  document.addEventListener('scroll', () => {
    if (state.hover) hideHoverCard();
  }, true);
  document.addEventListener('keydown', (ev) => {
    if (ev.key === 'Escape' && state.hover) hideHoverCard();
  });
}

// ---------------------------------------------------------------------------
// Global keyboard shortcuts
// ---------------------------------------------------------------------------

async function submitPrompt() {
  const p = state.prompt;
  if (!p) return;
  const value = p.value;
  state.prompt = null;
  renderOverlays();
  try {
    await p.onOk?.(value);
  } catch (err) {
    logError('Action failed', err);
  }
}

function closeTopOverlay() {
  if (state.palette) {
    state.palette = null;
    renderOverlays();
    return true;
  }
  if (state.prompt) {
    closePrompt();
    return true;
  }
  if (state.modal) {
    closeModal();
    return true;
  }
  if (state.contextMenu) {
    closeContextMenu();
    return true;
  }
  if (state.shortcutsOpen) {
    state.shortcutsOpen = false;
    renderOverlays();
    return true;
  }
  if (state.gitError) {
    closeGitError();
    return true;
  }
  if (state.hover) {
    hideHoverCard();
    return true;
  }
  if (state.coverage.popover) {
    state.coverage.popover = false;
    renderOverlays();
    return true;
  }
  return false;
}

function onGlobalKeydown(ev) {
  const key = ev.key;
  const lower = key.length === 1 ? key.toLowerCase() : key;
  const palette = state.palette;
  if (palette) {
    if (key === 'ArrowDown') {
      palette.selected = Math.min(palette.rows.length - 1, palette.selected + 1);
      updatePaletteList();
      ev.preventDefault();
      return;
    }
    if (key === 'ArrowUp') {
      palette.selected = Math.max(0, palette.selected - 1);
      updatePaletteList();
      ev.preventDefault();
      return;
    }
    if (key === 'Enter') {
      pickPaletteRow(palette.selected);
      ev.preventDefault();
      return;
    }
    if (key === 'Escape') {
      state.palette = null;
      renderOverlays();
      ev.preventDefault();
      return;
    }
    return;
  }
  if (state.prompt) {
    if (key === 'Enter') {
      ev.preventDefault();
      submitPrompt();
    } else if (key === 'Escape') {
      ev.preventDefault();
      closePrompt();
    }
    return;
  }
  if (state.modal) {
    if (key === 'Escape') {
      ev.preventDefault();
      closeModal();
    }
    return;
  }
  if (key === 'Escape') {
    if (closeTopOverlay()) {
      ev.preventDefault();
      return;
    }
  }
  const mod = state.isMac ? ev.metaKey : ev.ctrlKey;
  const shift = ev.shiftKey;
  const alt = ev.altKey;

  const consume = () => {
    ev.preventDefault();
    ev.stopPropagation();
  };

  if (ev.ctrlKey && !ev.metaKey && ev.code === 'Space') {
    consume();
    const view = activeEditorView();
    if (view) startCompletion(view);
    return;
  }
  if (key === 'F2') {
    consume();
    renameSymbol();
    return;
  }
  if (key === 'F12') {
    consume();
    goToDefinition();
    return;
  }
  if (mod && shift && alt && lower === 'f') {
    consume();
    formatActiveDocument();
    return;
  }
  if (mod && !shift && alt && lower === 'f') {
    consume();
    findInActive();
    return;
  }
  if (mod && shift && lower === 'p') {
    consume();
    openCommandPalette();
    return;
  }
  if (mod && !shift && lower === 'p') {
    consume();
    openQuickOpen();
    return;
  }
  if (mod && !shift && lower === 's') {
    consume();
    const tab = activeTab();
    if (tab) saveTab(tab);
    return;
  }
  if (mod && shift && lower === 's') {
    consume();
    const tab = activeTab();
    if (tab) saveTabAs(tab);
    return;
  }
  if (mod && !shift && lower === 'f') {
    consume();
    findInActive();
    return;
  }
  if (mod && shift && lower === 'f') {
    consume();
    state.settings.sidebarTab = 'search';
    state.settings.sidebarOpen = true;
    applyDomSettings();
    renderSidebar();
    document.getElementById('search-query')?.focus();
    return;
  }
  if (mod && shift && lower === 't') {
    consume();
    reopenClosedTab();
    return;
  }
  if (mod && !shift && lower === 't') {
    consume();
    openWorkspaceSymbols();
    return;
  }
  if (mod && !shift && lower === 'b') {
    consume();
    toggleSidebar();
    return;
  }
  if (mod && key === '\\') {
    consume();
    toggleSplit();
    return;
  }
  if (mod && !shift && lower === 'g') {
    consume();
    promptGotoLine();
    return;
  }
  if (mod && !shift && lower === 'w') {
    consume();
    const tab = activeTab();
    if (tab) closeTab(tab.id);
    return;
  }
  if (mod && !shift && lower === 'd') {
    consume();
    editorCommand(selectNextOccurrence);
    return;
  }
  if (mod && !shift && lower === '/') {
    consume();
    editorCommand(toggleComment);
    return;
  }
  if (mod && shift && lower === 'k') {
    consume();
    editorCommand(deleteLine);
    return;
  }
  if (mod && !shift && lower === 'i') {
    consume();
    requestHoverAtCursor();
    return;
  }
  if (mod && lower === 'enter') {
    consume();
    commitChanges();
    return;
  }
  if (mod && alt && key === 'ArrowUp') {
    consume();
    editorCommand(addCursorAbove);
    return;
  }
  if (mod && alt && key === 'ArrowDown') {
    consume();
    editorCommand(addCursorBelow);
    return;
  }
  if (shift && alt && key === 'ArrowUp') {
    consume();
    editorCommand(copyLineUp);
    return;
  }
  if (shift && alt && key === 'ArrowDown') {
    consume();
    editorCommand(copyLineDown);
    return;
  }
  if (alt && !mod && !shift && key === 'ArrowUp') {
    consume();
    editorCommand(moveLineUp);
    return;
  }
  if (alt && !mod && !shift && key === 'ArrowDown') {
    consume();
    editorCommand(moveLineDown);
    return;
  }
  if (mod && alt && lower === 'z' && !shift) {
    consume();
    undoWorkspaceReplace();
    return;
  }
  if (mod && alt && lower === 'z' && shift) {
    consume();
    redoWorkspaceReplace();
    return;
  }
  if (mod && lower === 'z' && !shift) {
    consume();
    editorCommand(undo);
    return;
  }
  if (mod && ((lower === 'z' && shift) || lower === 'y')) {
    consume();
    editorCommand(redo);
    return;
  }
  if (mod && (key === '=' || key === '+')) {
    consume();
    if (activeTab()?.kind === 'image') zoomImageActive('in');
    else adjustFont(1);
    return;
  }
  if (mod && key === '-') {
    consume();
    if (activeTab()?.kind === 'image') zoomImageActive('out');
    else adjustFont(-1);
    return;
  }
  if (mod && key === '0') {
    consume();
    if (activeTab()?.kind === 'image') zoomImageActive('fit');
    else {
      state.settings.fontSize = 13;
      applyDomSettings();
      renderStatusBar();
      scheduleSessionSave();
    }
    return;
  }
  if (mod && key === '1') {
    consume();
    if (activeTab()?.kind === 'image') zoomImageActive('actual');
    else switchTab(1);
    return;
  }
  if (ev.ctrlKey && key === 'Tab') {
    consume();
    switchTab(shift ? -1 : 1);
    return;
  }
}

function switchTab(delta) {
  const group = state.activeGroup;
  const g = state.groups[group];
  if (g.tabs.length < 2) return;
  const idx = g.tabs.findIndex((t) => t.id === g.activeId);
  const next = (idx + delta + g.tabs.length) % g.tabs.length;
  activateTab(group, g.tabs[next].id);
}

// ---------------------------------------------------------------------------
// Boot
// ---------------------------------------------------------------------------

let closeInProgress = false;

async function finishClose() {
  if (closeInProgress) return;
  closeInProgress = true;
  await saveSessionNow().catch(() => {});
  try {
    await invoke('close_window', { label: state.windowId });
  } catch {
    await getCurrentWindow().close().catch(() => {});
  }
}

async function onCloseRequested(ev) {
  if (closeInProgress) return;
  ev.preventDefault();
  const dirty = allTabs().filter((t) => isDirty(t));
  if (!dirty.length) {
    await finishClose();
    return;
  }
  showModal({
    title: 'Save unsaved changes?',
    message: `${dirty.length} file${dirty.length === 1 ? '' : 's'} ${dirty.length === 1 ? 'has' : 'have'} unsaved changes: ${dirty.map((t) => t.name).join(', ')}`,
    buttons: [
      { label: 'Cancel', kind: 'secondary', action: () => closeModal() },
      { label: "Don't Save", kind: 'danger', action: async () => { closeModal(); await finishClose(); } },
      { label: 'Save All', kind: 'primary', action: async () => {
        let allOk = true;
        for (const tab of dirty) {
          const ok = await saveTab(tab, { quiet: true });
          if (!ok) allOk = false;
        }
        if (allOk) {
          closeModal();
          await finishClose();
        }
      } },
    ],
  });
}

async function boot() {
  try {
    const bootInfo = window.__TINTA_BOOT__ || null;
    let info;
    if (bootInfo && bootInfo.root) {
      info = { root: bootInfo.root, openRel: bootInfo.openRel ?? null };
    } else {
      info = await invoke('launch_info');
    }
    state.windowId = bootInfo?.windowId || 'main';
    state.root = info.root;
    state.launchOpenRel = info.openRel || null;
    state.projectName = basename(state.root.replace(/\/+$/, '')) || state.root;
    const platform = await invoke('platform_name').catch(() => (navigator.platform.toLowerCase().includes('mac') ? 'macos' : 'linux'));
    state.platform = platform;
    state.isMac = platform === 'macos';
    state.modLabel = state.isMac ? '⌘' : 'Ctrl+';
    state.version = await invoke('app_version').catch(() => '0.1.0');

    const loaded = await invoke('load_state', { windowId: state.windowId, root: state.root });
    applySettingsFromSaved(loaded.settings);
    state.recents = { files: loaded.recentFiles || [], folders: loaded.recentFolders || [] };
    state.windowPlacement = loaded.settings?.windowPlacement || null;

    initMarkdown(state.theme);
    createShell();
    wireSidebarGrip();
    applyDomSettings();

    state.tree = await invoke('list_tree', { root: state.root });
    renderSidebar();
    await restoreSession(loaded.settings);
    if (!allTabs().length) renderEditorGroups();
    await refreshGit();
    await startCoverage();
    renderMainView();
    renderStatusBar();
    renderSidebar();
    scheduleMinimap();

    startLspPolling();
    setupHoverTracking();

    gitPollTimer = setInterval(() => {
      if (!state.root || state.gitBusy) return;
      refreshGit();
    }, 4500);
    setInterval(() => {
      if (!state.coverage.reportPath || state.coverage.loading) return;
      invoke('coverage_load', { root: state.root, path: state.coverage.reportPath })
        .then((data) => {
          if (!data) return;
          if (data.modifiedMs !== state.coverage.data?.modifiedMs) {
            applyCoverageData(data);
            setStatus('Coverage report reloaded');
          }
        })
        .catch(() => {});
    }, 7000);
    setInterval(() => saveSessionNow().catch(() => {}), 15000);

    const win = getCurrentWindow();
    if (win && typeof win.onCloseRequested === 'function') {
      win.onCloseRequested(onCloseRequested).catch(() => {});
    }

    if (state.windowId === 'main') {
      setTimeout(() => {
        invoke('restore_windows').catch(() => {});
      }, 500);
    }
    setTimeout(() => focusActiveEditor(), 60);
  } catch (err) {
    console.error('Boot failed', err);
    invoke('frontend_log', { message: 'boot failed: ' + errMessage(err) }).catch(() => {});
    const app = document.getElementById('app');
    app.innerHTML = `<div style="padding:32px;color:var(--danger);font-family:var(--font-ui)"><h2>Tinta failed to start</h2><pre>${escapeHtml(errMessage(err))}</pre></div>`;
  }
}

boot();

// Expose a tiny debug surface for automated UI audits.
window.__tinta = { state, openFile, saveTab, handleAction, refreshGit };
