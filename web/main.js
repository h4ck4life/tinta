import './styles.css';
import { invoke } from '@tauri-apps/api/core';
import { ICON_SPRITE, fileIcon, icon } from './icons.js';
import { listen } from '@tauri-apps/api/event';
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
} from '@codemirror/commands';
import { findNext, findPrevious, openSearchPanel, searchPanelOpen, selectNextOccurrence } from '@codemirror/search';
import { completionStatus, selectedCompletionIndex, startCompletion, snippet, insertCompletionText, pickedCompletion } from '@codemirror/autocomplete';
import { foldAll, unfoldAll } from '@codemirror/language';

import {
  revealRange,
  createTabState,
  applyDiagnosticsToView,
  coverageDecorationsExtension,
  extensionOf,
  isRasterImage,
  isSvg,
  isMarkdown,
  isDiagram,
  isTextTab,
  settingsEffects,
  languageEffects,
  foldedLines,
  foldLinesEffects,
  changeEffects,
  openHover,
  showSignature,
  signatureShown,
  closePopovers,
} from './editor.js';
import { setReplaceOpen } from './find-bar.js';
import { scrollRoom, textFits } from './surface.js';
import { parseUnifiedDiff, buildUnifiedDiff, codeHtml, rowsToHtml, rowsToSplitHtml, escapeHtml } from './diff.js';
import { colorLines, colorRows } from './diff-color.js';
import { commentToSafeHtml, drawDiagram, renderMarkdownTo, renderMermaidTo, markdownToSafeHtml, scrollToAnchor } from './preview.js';
import * as pulls from './pulls.js';
import { commitBodyHtml } from './commit.js';
import { morph } from './morph.js';
import {
  fullPaths,
  applyChanges, branchName, branchNameProblem, detectEol, editsToChanges, hasConflictMarkers, hasMixedEol, lineChanges, minimalChange, positionToOffset, rebaseChanges, resolveRel, tidyChanges,
  toCodeMirrorSnippet, toDiskText, toEditorText,
} from './text.js';

// ---------------------------------------------------------------------------
// State
// ---------------------------------------------------------------------------

/** What is known about the pull requests of the open folder. `open` keeps those that were read. */
function noPulls() {
  return { place: null, groups: null, total: 0, viewer: '', problem: null, loading: false, at: 0, folded: false, open: new Map() };
}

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
    searchMaxFiles: 100000,
    searchMaxHits: 2000,
    autoSave: false,
    formatOnSave: false,
    autoFetch: false,
    trimOnSave: false,
    finalNewline: false,
    pullMode: 'ff-only',
    pushOptions: '',
    coverageReport: null,
  },
  recents: { files: [], folders: [] },
  tree: [],
  treeLoading: true, // until the first listing arrives
  treeTruncated: false, // there are more files than the tree lists
  trusted: true, // Git, language servers and formatters may run here
  treeFilter: '',
  treeExpanded: new Set(), // folders shown open; the rest are closed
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
  gitBusy: null, // what is running, such as 'Pushing'
  gitRemote: null, // 'fetch', 'pull' or 'push' while one runs; these can be cancelled
  gitCancelling: false,
  gitError: null,
  diff: null,
  diffStaged: false,
  diffPicked: new Set(), // patch line numbers chosen in the Changes view
  diffAnchor: null,
  diffMode: 'split',
  history: {
    query: '',
    commits: [],
    selectedHash: null,
    detail: null,
    hasMore: false,
    loading: false,
    file: null, // set while the list is the history of one file
    fileSelected: null,
  },
  blame: null,
  compare: null,
  review: null,
  pulls: noPulls(),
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
  problemsClosed: new Set(), // files whose problems are folded away
  lspUnavailable: new Map(),
  lspOpen: new Set(),
  lspTokens: 1,
  lspWaiters: new Map(),
  search: {
    query: '',
    more: false, // whether the fields for replacing and choosing files are shown
    replace: '',
    include: '',
    exclude: '',
    matchCase: false,
    wholeWord: false,
    regex: false,
    hits: [],
    selected: null,
    collapsed: new Set(),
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
  settingsOpen: false,
  commitMessage: '',
  commitAmend: false,
  closedTabs: [],
  searchCancelled: false,
  lastCursor: { line: 1, col: 1 },
  sessionSaveTimer: null,
};

let groupDom = {};
let lspTimer = null;
let previewTimer = null;
let autosaveTimer = null;
let sessionTimer = null;
let draftTimer = null;
let draftDue = 0;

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

const MAX_TOASTS = 4;
const toastTimers = new WeakMap();

// A dialog owns the window. Give messages their full reading time when it closes.
function deferToasts(hidden) {
  const stack = document.getElementById('toast-stack');
  if (!stack || stack.hidden === hidden) return;
  stack.hidden = hidden;
  for (const node of stack.children) toastTimers.get(node)?.();
}

function toast(message, kind = 'info', timeout = 2600, action = null) {
  const stack = document.getElementById('toast-stack');
  if (!stack) return;
  // A repeated message replaces the old one, and old messages make room for new ones.
  for (const old of [...stack.children]) if (old.dataset.message === String(message)) old.remove();
  while (stack.children.length >= MAX_TOASTS) stack.firstElementChild.remove();
  const node = document.createElement('div');
  node.className = `toast ${kind === 'error' ? 'error' : ''}`;
  node.dataset.message = message;
  node.setAttribute('role', kind === 'error' ? 'alert' : 'status');
  const text = document.createElement('span');
  text.className = 'toast-text';
  text.textContent = message;
  node.appendChild(text);
  const addButton = (className, label, run) => {
    const btn = document.createElement('button');
    btn.className = className;
    btn.textContent = label;
    btn.addEventListener('click', () => {
      node.remove();
      run?.();
    });
    node.appendChild(btn);
    return btn;
  };
  if (action) addButton('btn', action.label, action.fn);
  addButton('toast-close', '×').setAttribute('aria-label', 'Dismiss');
  stack.appendChild(node);
  if (timeout <= 0) return;
  // Long messages stay longer, and none disappears while the pointer is on it.
  const shownFor = Math.max(timeout, Math.min(12000, String(message).length * 60));
  let timer;
  const schedule = (delay = shownFor) => {
    clearTimeout(timer);
    if (!stack.hidden && !node.matches(':hover, :focus-within')) timer = setTimeout(() => node.remove(), delay);
  };
  toastTimers.set(node, schedule);
  schedule();
  node.addEventListener('mouseenter', () => clearTimeout(timer));
  node.addEventListener('focusin', () => clearTimeout(timer));
  node.addEventListener('mouseleave', () => schedule(1500));
  node.addEventListener('focusout', () => queueMicrotask(() => schedule(1500)));
}

let statusTimer = 0;

function setStatus(message, kind = 'info') {
  state.status = { message, kind };
  renderStatusBar();
  clearTimeout(statusTimer);
  // Errors stay until something else happens; the rest has been read by then.
  if (message && kind !== 'error') statusTimer = setTimeout(() => setStatus(''), 5000);
}

/** What Git operations are called when they do not work; their names also say which one it was. */
const GIT_TITLES = {
  'Checkout failed': 'Could not switch branch', 'Create branch failed': 'Could not create the branch',
  'Rename branch failed': 'Could not rename the branch', 'Delete branch failed': 'Could not delete the branch',
  'Stage failed': 'Could not stage', 'Unstage failed': 'Could not unstage', 'Resolve failed': 'Could not resolve the conflict',
  'Discard failed': 'Could not discard the changes', 'Commit failed': 'Could not commit', 'Merge failed': 'Could not merge',
  'Rebase failed': 'Could not rebase', 'Interactive rebase failed': 'Could not start the rebase', 'Stash failed': 'Could not stash the changes',
  'Fetch failed': 'Could not fetch', 'Pull failed': 'Could not pull', 'Push failed': 'Could not push', 'Force push failed': 'Could not replace the version on the server',
  'Add remote failed': 'Could not add the remote', 'Cherry-pick failed': 'Could not apply the commit', 'Revert failed': 'Could not revert the commit',
  'Skip failed': 'Could not skip this step', 'Continue failed': 'Could not continue', 'Abort failed': 'Could not abort',
};

/** Splits an error into a sentence that says why and the technical text behind it, if there is any. */
function explain(err) {
  const [text, ...rest] = errMessage(err).trim().split('\nDetails: ');
  const details = rest.join('\n');
  // A mistake in Tinta, or text no one meant for reading.
  const internal = (err instanceof Error && err.name !== 'Error') || /\(os error -?\d+\)|execution error|^[{[]|invalid args|not allowed by|^command .* not found$/i.test(text);
  if (internal || !text) return { why: 'Something unexpected went wrong. Try again.', details: details || text };
  const why = text[0].toUpperCase() + text.slice(1);
  return { why: /[.!?…]$/.test(why) ? why : `${why}.`, details };
}

/** For a message inside a panel, which has no room for details. */
function whyText(err) {
  const { why, details } = explain(err);
  if (details) console.error(details);
  return why;
}

function showError(message, details, timeout = 5000) {
  toast(message, 'error', timeout, details ? {
    label: 'Details',
    fn: () => {
      state.gitError = { context: 'Details', title: 'What went wrong', message: '', stderr: details, guidance: message, recovery: [], open: true };
      renderOverlays();
    },
  } : null);
}

/** Tells what did not work, as in "Could not open the file", and why. */
function logError(context, err) {
  console.error(context, err);
  const title = GIT_TITLES[context] || context;
  if (err && typeof err === 'object' && err.stderr !== undefined && (err.recovery || err.guidance)) {
    state.gitError = {
      context,
      title,
      message: err.message || '',
      stderr: err.stderr || '',
      guidance: err.guidance || '',
      recovery: err.recovery || [],
    };
    renderOverlays();
  } else {
    const { why, details } = explain(err);
    showError(`${title}. ${why}`, details);
    setStatus(title, 'error');
  }
}

const counted = (n, noun) => `${n} ${noun}${n === 1 ? '' : 's'}`;

function basename(rel) {
  return rel.split('/').pop() || rel;
}

const fullPath = () => fullPaths(state.platform === 'windows');

function dirname(rel) {
  const idx = rel.lastIndexOf('/');
  return idx >= 0 ? rel.slice(0, idx) : '';
}

function joinRel(dir, name) {
  return dir ? `${dir}/${name}` : name;
}

function normalizeRelInput(input) {
  let s = String(input || '').trim().replaceAll('\\', '/');
  if (!s) throw new Error('Enter a name first.');
  if (s.startsWith('/')) throw new Error('Use a path inside the open folder, such as notes/todo.md.');
  const parts = [];
  for (const part of s.split('/')) {
    if (!part || part === '.') continue;
    if (part === '..') throw new Error('The path must stay inside the open folder, so it cannot contain "..".');
    if (part.trimEnd().replace(/[. ]+$/, '').toLowerCase() === '.git') throw new Error('The .git folder belongs to Git, so Tinta does not change it.');
    parts.push(part);
  }
  if (!parts.length) throw new Error('Enter a name first.');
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

function textLength(tab) {
  return tab._text == null ? tab._doc?.length ?? 0 : tab._text.length;
}

function isDirty(tab) {
  if (!tab || tab.kind === 'image' || tab.note) return false; // notes are kept without being saved
  // Most edits change the length, which is known without building the whole text.
  if (tab.eol !== tab.savedEol || textLength(tab) !== tab.savedText.length) return true;
  return tab.text !== tab.savedText;
}

function markDirty(tab) {
  if (!tab || tab.kind === 'image') return;
  const dirty = isDirty(tab);
  if (tab.dirty !== dirty) {
    tab.dirty = dirty;
    renderTabStrips();
  }
  if (dirty && state.settings.autoSave) {
    clearTimeout(autosaveTimer);
    autosaveTimer = setTimeout(autoSaveAll, 1000);
  }
  if (tab.note) scheduleNoteSave();
  scheduleDraftSave();
  scheduleSessionSave();
}

/** Tabs that hit a conflict wait for an answer instead of failing again every second. */
function autoSaveAll() {
  for (const tab of allTabs()) {
    if (isDirty(tab) && !tab.conflict) saveTab(tab, { auto: true });
  }
}

// Unsaved text is also kept outside the workspace, so a crash, a forced quit or a logout cannot
// lose it. It is offered again the next time this workspace opens.
let discardDrafts = false;
let draftsLoaded = false; // until then, saving would replace drafts that were not restored yet

function scheduleDraftSave() {
  clearTimeout(draftTimer);
  // Steady typing keeps moving the first deadline, never the second.
  draftDue ||= Date.now() + 3000;
  draftTimer = setTimeout(() => saveDraftsNow(), Math.min(1000, Math.max(0, draftDue - Date.now())));
}

let draftWrite = Promise.resolve();
function saveDraftsNow() {
  clearTimeout(draftTimer);
  draftDue = 0;
  if (!state.root || !draftsLoaded) return Promise.resolve();
  const drafts = discardDrafts ? [] : allTabs().filter(isDirty).map((tab) => ({
    rel: tab.rel, text: tab.text, eol: tab.eol, mtime: tab.mtime, group: groupOfTab(tab),
  }));
  const args = { windowId: state.windowId, root: state.root, drafts };
  // One after another, so an older set can never replace a newer one.
  draftWrite = draftWrite.then(() => invoke('save_drafts', args)).catch((err) => console.warn('draft save failed', err));
  return draftWrite;
}

async function restoreDrafts(load = invoke('load_drafts', { windowId: state.windowId, root: state.root }).catch(() => null)) {
  const { root } = state;
  const drafts = (await load) || [];
  let restored = 0;
  const before = activeTab();
  for (const draft of drafts) {
    if (root !== state.root) return;
    const tab = await openFile(draft.rel, { group: draft.group, allowMissing: true });
    if (!tab || tab.kind === 'image') continue;
    tab.eol = draft.eol || tab.eol;
    // Saving compares with the version that was being edited, so changes made since are noticed.
    if (draft.mtime != null) tab.mtime = draft.mtime;
    setTabText(tab, draft.text);
    markDirty(tab);
    if (isDirty(tab)) restored++;
  }
  if (before) activateTab(groupOfTab(before), before.id);
  draftsLoaded = true;
  if (restored) toast(`Restored unsaved changes in ${restored} file${restored === 1 ? '' : 's'}`, 'info', 7000);
}

// Notes are tabs without a file, to jot something down. They come back every time Tinta opens, in
// whichever folder, until their tab is closed. Nothing asks about them when the app closes.
const NOTE_PREFIX = 'untitled:';
const notesWaiting = new Map(); // by rel, until the session says where they go
let noteTimer = null;
let noteDue = 0;
let noteWrite = Promise.resolve();
let noteTrouble = false;

const isNoteRel = (rel) => rel.startsWith(NOTE_PREFIX);

function makeNote({ id, number, text = '', eol = '\n' }) {
  const tab = makeTab(NOTE_PREFIX + id, 'text');
  tab.name = `Untitled ${number}`;
  tab.note = { id, number, stored: null };
  tab.text = text;
  tab.eol = tab.savedEol = eol;
  return tab;
}

const allNotes = () => [...allTabs(), ...notesWaiting.values()].filter((tab) => tab.note);

/** Text that closing the tab would lose. */
const hasUnkeptText = (tab) => isDirty(tab) || (!!tab.note && textLength(tab) > 0 && tab.text !== tab.copied);

/** The first line with something in it, to tell notes apart. */
function noteSummary(tab) {
  return /\S.*/.exec(tab.text.slice(0, 2000))?.[0].trim().slice(0, 80) || 'Empty note';
}

// A fresh split takes the next file, while shortcuts still belong to the focused editor.
function openingGroup() {
  return state.splitOpen && state.groups.right.awaitingFile ? 'right' : state.activeGroup;
}

function newNote(group = openingGroup(), from = {}) {
  const used = new Set(allNotes().map((tab) => tab.note.number));
  let number = 1;
  while (used.has(number)) number++;
  const tab = makeNote({ id: crypto.randomUUID(), number, ...from });
  state.groups[group === 'right' && state.splitOpen ? 'right' : 'left'].tabs.push(tab);
  activateTab(groupOfTab(tab), tab.id);
  scheduleNoteSave();
  focusActiveEditor();
  return tab;
}

function scheduleNoteSave() {
  clearTimeout(noteTimer);
  noteDue ||= Date.now() + 3000;
  noteTimer = setTimeout(() => saveNotesNow(), Math.min(700, Math.max(0, noteDue - Date.now())));
}

/** Writes the notes that changed. Resolves false when one of them could not be kept. */
function saveNotesNow() {
  clearTimeout(noteTimer);
  noteDue = 0;
  noteWrite = noteWrite.then(async () => {
    let ok = true;
    for (const tab of allNotes()) {
      const { note } = tab;
      const { id, number } = note;
      const data = { id, window: state.windowId, number, text: tab.text, eol: tab.eol };
      const json = JSON.stringify(data);
      if (json === note.stored) continue;
      try {
        await invoke('save_note', { note: data });
        note.stored = json;
      } catch (err) {
        ok = false;
        if (!noteTrouble) logError(`Could not keep ${tab.name}`, err);
      }
    }
    noteTrouble = !ok;
    return ok;
  });
  return noteWrite;
}

function forgetNote({ id }) {
  noteWrite = noteWrite.then(() => invoke('delete_note', { id })).catch((err) => console.warn('note not deleted', err));
}

async function loadNotes(load) {
  try {
    const used = new Set();
    for (const note of await load) {
      let { number } = note;
      while (used.has(number)) number++; // a note from another window can have the same one
      used.add(number);
      const tab = makeNote({ ...note, number });
      // A note from a window that is gone is written again, as this window's.
      if (note.window === state.windowId) tab.note.stored = JSON.stringify({ id: note.id, window: note.window, number, text: note.text, eol: note.eol });
      notesWaiting.set(tab.rel, tab);
    }
  } catch (err) {
    logError('Could not read your notes', err);
  }
}

function placeNote(rel, group, options) {
  const tab = notesWaiting.get(rel);
  if (!tab) return null; // closed since
  notesWaiting.delete(rel);
  if (options.caret != null && !tab.cmState) tab.pendingCaret = options.caret;
  state.groups[group].tabs.push(tab);
  if (!options.background) activateTab(group, tab.id);
  return tab;
}

/** Shows the notes the session of this folder does not know about after the other tabs. */
function placeOtherNotes() {
  if (!notesWaiting.size) return;
  const { left } = state.groups;
  for (const rel of [...notesWaiting.keys()]) placeNote(rel, 'left', { background: true });
  if (!findTab(left.activeId)) left.activeId = left.tabs[0].id;
  renderEditorGroups();
  scheduleNoteSave();
}

/** The active tab when it has a file, for what only makes sense with one. */
function activeFile() {
  const tab = activeTab();
  if (!tab?.note) return tab;
  toast('Save this note as a file first');
  return null;
}

/** Changes a tab's document whether or not it is on screen, as one step that can be undone. */
function updateTab(tab, spec) {
  if (!tab || tab.kind === 'image') return;
  const dom = groupDom[groupOfTab(tab)];
  if (dom?.view && dom.viewTabId === tab.id) {
    dom.view.dispatch(spec);
    return;
  }
  if (!tab.cmState) createStateForTab(tab);
  const tr = tab.cmState.update(spec);
  tab.cmState = tr.state;
  if (tr.docChanged) onTabDocChanged(tab, tr.changes);
}

function setTabText(tab, text) {
  const change = minimalChange(tab.text, text);
  if (change) updateTab(tab, { changes: change });
}

function onTabDocChanged(tab, changes) {
  tab.doc = tab.cmState.doc;
  keepTab(tab);
  for (const place of [...places.back, ...places.forward]) {
    if (place.rel === tab.rel && place.pos <= changes.length) place.pos = changes.mapPos(place.pos);
  }
  scheduleChangeMarkers();
  markDirty(tab);
  schedulePreview(tab.id);
  scheduleLspChange(tab);
  state.coverage.stale.add(tab.rel);
}

/** Loads a file's contents into its tab. Undo still reaches the text from before. */
function adoptDiskText(tab, file) {
  const text = toEditorText(file.text);
  tab.savedText = text;
  tab.savedEol = tab.eol = detectEol(file.text);
  tab.mtime = file.mtime;
  tab.conflict = false;
  setTabText(tab, text);
  tab.dirty = false;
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
    completionSources: [(context) => completeCode(findTab(tab.id), context)],
    hover: (view, pos) => hoverContent(findTab(tab.id), pos),
    onChangeMarker: () => openChangeDiff(findTab(tab.id).rel, false),
    onChange: (update) => {
      const t = findTab(tab.id);
      if (!t) return;
      t.cmState = update.state;
      onTabDocChanged(t, update.changes);
      scheduleMinimap(120);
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
        renderTabStrips();
        renderStatusBar();
      }
    },
    onState: (update) => {
      const t = findTab(tab.id);
      if (!t) return;
      t.cmState = update.state;
      const { anchor, head } = update.state.selection.main;
      t.lastSelection = { anchor, head };
      if (update.geometryChanged && !update.docChanged) scheduleMinimap(120);
    },
  };
  tab.cmState = createTabState({
    text: tab.text,
    rel: tab.rel,
    label: tab.name,
    wordWrap: state.settings.wordWrap,
    ...indentOf(tab),
    callbacks,
    coverageComp: tab._coverageComp,
  });
  tab._callbacks = callbacks;
}

const loadStyle = (root, rel) => invoke('file_style', { root, rel }).then((style) => style || {}, () => ({}));

/** Indentation for a file: chosen for it by hand, set by `.editorconfig`, or the usual one. */
function indentOf(tab) {
  const pick = (key) => tab?.indent?.[key] ?? tab?.style?.[key] ?? state.settings[key];
  return { indentWidth: pick('indentWidth'), useTabs: pick('useTabs') };
}

/** Reads `.editorconfig` again for the open files. */
async function refreshStyles() {
  const { root } = state;
  await Promise.all(allTabs().filter((t) => t.kind !== 'image').map(async (tab) => {
    const { rel } = tab;
    const style = await loadStyle(root, rel);
    if (root !== state.root || tab.rel !== rel || !findTab(tab.id) || JSON.stringify(style) === JSON.stringify(tab.style)) return;
    tab.style = style;
    if (tab.cmState) updateTab(tab, { effects: settingsEffects({ ...state.settings, ...indentOf(tab) }) });
  }));
  renderStatusBar();
}

function shouldComplete(context) {
  if (context.explicit || context.matchBefore(/[\w$]+/)) return true;
  return !!context.matchBefore(/(\.|::)$/); // member access
}

function completionApply(entry) {
  if (entry.snippet) return snippet(toCodeMirrorSnippet(entry.text));
  return entry.text;
}

async function completeFromFile(tab, context) {
  if (!tab || tab.kind === 'image' || !shouldComplete(context)) return null;
  // Going through a file this large on every key would be felt.
  if (context.state.doc.length > 1_000_000) return null;
  const text = context.state.doc.toString();
  const { from, text: prefix } = context.matchBefore(/[\p{L}\p{N}\p{M}_$]*/u);
  const member = /(^|[^.])\.$|->$/.test(text.slice(Math.max(0, from - 2), from));
  const items = await invoke('heuristic_completions', { text, rel: tab.rel, prefix, member });
  const options = items.filter((item) => item.label).map((item) => ({
    label: item.label,
    detail: item.detail || undefined,
    type: item.kind,
    apply: completionApply({ snippet: !!item.template, text: item.template || item.insertText || item.label }),
    boost: item.kind === 'snippet' ? 1 : item.kind === 'word' ? -20 : -10,
  }));
  return options.length ? { from, options, validFor: /^[\w$]*$/ } : null;
}

const SERVER_GRACE = 250;
let lateCompletion = null; // a server answer that came after the list was shown

/** Suggestions from the language server, or guesses from the file while it has none. */
async function completeCode(tab, context) {
  if (!tab || !shouldComplete(context)) return null;
  const { doc } = context.state;
  if (lateCompletion?.doc === doc && lateCompletion.pos === context.pos) return lateCompletion.result;
  lateCompletion = null;
  const local = completeFromFile(tab, context).catch(() => null);
  const server = completeFromServer(tab, context);
  let waiting = false;
  const found = await Promise.race([
    server,
    new Promise((resolve) => setTimeout(() => { waiting = true; resolve(null); }, SERVER_GRACE)),
  ]);
  if (found) return mergeCompletions(found, await local);
  if (waiting) {
    server.then(async (result) => {
      const { view } = context;
      if (!result || !view || view.state.doc !== doc || view.state.selection.main.head !== context.pos) return;
      const status = completionStatus(view.state);
      // Leave the list alone once something in it has been picked out or it was dismissed.
      if (status === 'active' ? selectedCompletionIndex(view.state) > 0 : (await local) && status !== 'pending') return;
      lateCompletion = { doc, pos: context.pos, result: mergeCompletions(result, await local) };
      startCompletion(view);
    });
  }
  return local;
}

/** The server knows the code, so from the file only the snippets it lacks are kept. */
function mergeCompletions(server, local) {
  if (!local || local.from !== server.from) return server;
  const known = new Set(server.options.map((o) => o.displayLabel));
  const snippets = local.options.filter((o) => o.type === 'snippet' && !known.has(o.label));
  return { ...server, options: [...server.options, ...snippets] };
}

async function completeFromServer(tab, context) {
  if (!tab || !state.lspOpen.has(tab.rel) || !shouldComplete(context)) return null;
  const text = context.state.doc.toString();
  const word = context.matchBefore(/[\w$]*/);
  const list = await requestLspCompletions(tab, text, context.pos);
  if (context.aborted || !list?.entries.length) return null;
  const key = (e) => e.sortText || e.label;
  const ordered = list.entries.map((e, index) => ({ ...e, index })).sort((a, b) => (key(a) < key(b) ? -1 : key(a) > key(b) ? 1 : 0));
  const options = ordered.map((e, rank) => {
    // The server may replace more than the typed word, such as the dot before it.
    const from = e.editRange ? Math.min(positionToOffset(text, e.editRange.start), word.from) : word.from;
    const after = e.editRange ? Math.max(0, positionToOffset(text, e.editRange.end) - context.pos) : 0;
    let filter = e.filterText || e.label;
    const lead = text.slice(from, word.from);
    if (lead && filter.startsWith(lead)) filter = filter.slice(lead.length);
    const insert = completionApply({ snippet: e.isSnippet, text: toEditorText(e.insertText || e.label) });
    // Many servers send documentation and the import an entry needs only when asked about it.
    let full = e.additionalEdits?.length || !list.resolvable ? e : null;
    let asked = null;
    const resolve = () => {
      asked ??= lspRequest('lsp_completion_resolve', { rel: tab.rel, list: list.token, index: e.index }, 4000)
        .catch(() => null)
        .then((entry) => (full = entry || e));
      return full || asked;
    };
    /** The changes elsewhere in the file, such as an import, moved to where they belong in `now`. */
    const extra = (now) => {
      if (!full?.additionalEdits?.length) return [];
      const changes = rebaseChanges(editsToChanges(text, full.additionalEdits), text, now);
      if (!changes) toast(`Could not add the import for ${e.label}: the file changed`, 'error');
      return changes || [];
    };
    return {
      label: filter,
      displayLabel: e.label,
      detail: e.detail || undefined,
      type: e.kindLabel || 'text',
      deprecated: e.deprecated,
      boost: (e.preselect ? 30 : 0) - (e.deprecated ? 20 : 0) + Math.max(-20, 20 - rank / 4),
      info: async () => {
        const known = e.documentation ? e : await resolve();
        const detail = known.detail || e.detail || '';
        const documentation = known.documentation || e.documentation || '';
        if (!documentation && (!detail || (detail === e.detail && detail.length <= 30))) return null;
        const el = document.createElement('div');
        el.className = 'completion-docs';
        // The list cuts long details short, so show them in full here.
        el.innerHTML = `${detail ? `<div class="completion-detail">${escapeHtml(detail)}</div>` : ''}${markdownToSafeHtml(documentation)}`;
        return el;
      },
      apply: (view, completion, _from, to) => {
        const imports = extra(view.state.doc.toString());
        if (typeof insert === 'function') {
          insert(view, completion, from, to + after);
          if (imports.length) view.dispatch({ changes: extra(view.state.doc.toString()) });
        } else {
          view.dispatch({ ...insertCompletionText(view.state, insert, from, to + after), annotations: pickedCompletion.of(completion) }, { changes: imports });
        }
        if (full) return;
        Promise.resolve(resolve()).then(() => {
          const changes = findTab(tab.id) ? extra(tab.text) : [];
          if (changes.length) updateTab(tab, { changes });
        });
      },
    };
  });
  return { from: word.from, options, validFor: list.incomplete ? undefined : /^[\w$]*$/ };
}

let minimapFrame = 0;
let minimapTimer = 0;

/** Draws the minimaps in the next frame, or after `delay` ms so steady typing is not held up. */
function scheduleMinimap(delay = 0) {
  if (!state.settings.minimap || minimapFrame) return;
  if (delay) {
    minimapTimer ||= setTimeout(() => {
      minimapTimer = 0;
      scheduleMinimap();
    }, delay);
    return;
  }
  minimapFrame = requestAnimationFrame(() => {
    minimapFrame = 0;
    drawMinimapForGroup('left');
    drawMinimapForGroup('right');
  });
}

function cursorLabel({ line, col, selected }) {
  return `Ln ${line}, Col ${col}${selected ? ` (${selected} selected)` : ''}`;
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
  if (el) el.textContent = cursorLabel(state.lastCursor);
  shownHtml.delete(document.getElementById('statusbar'));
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

/** Document updates reach the server in the order they were made. */
let lspQueue = Promise.resolve();
function lspSend(command, args) {
  const run = lspQueue.then(() => invoke(command, args));
  lspQueue = run.catch(() => {});
  run.finally(() => scheduleLspPoll()).catch(() => {});
  return run;
}

function scheduleLspChange(tab) {
  if (!tab || !isTextTab(tab.rel)) return;
  if (!state.lspOpen.has(tab.rel)) openLspDocument(tab);
  clearTimeout(tab.lspTimer);
  tab.lspTimer = setTimeout(() => {
    if (findTab(tab.id)) syncLspText(tab.rel, tab.text);
  }, 260);
}

let signatureSeq = 0;
function scheduleSignature(tab, docState) {
  const mine = ++signatureSeq;
  const caret = docState.selection.main.head;
  const opens = caret > 0 && /[(,]/.test(docState.sliceDoc(caret - 1, caret));
  const wanted = lspLanguage(tab.rel) && (signatureShown(docState) || opens);
  // This runs inside an editor update, so any change to the popover has to wait for it to end.
  Promise.resolve(wanted ? invoke('heuristic_signature', { text: docState.doc.toString(), rel: tab.rel, caret }) : null)
    .catch(() => null)
    .then((sig) => {
      const view = viewOf(tab);
      if (!view || mine !== signatureSeq || view.state.selection.main.head !== caret) return;
      showSignature(view, sig ? signatureAnchor(view.state, sig.name, caret) : 0, sig && signatureDom(sig));
    });
}

function viewOf(tab) {
  const dom = groupDom[groupOfTab(tab)];
  return dom?.view && dom.viewTabId === tab.id ? dom.view : null;
}

/** The start of the call when it is on the caret's line, so the popover stays put while typing. */
function signatureAnchor(docState, name, caret) {
  const line = docState.doc.lineAt(caret);
  const at = line.text.slice(0, caret - line.from).lastIndexOf(`${name}(`);
  return at < 0 ? caret : line.from + at;
}

function signatureDom(sig) {
  const el = document.createElement('div');
  el.className = 'signature-card';
  const params = sig.params
    .map((p, i) => (i === sig.activeParam ? `<strong>${escapeHtml(p)}</strong>` : escapeHtml(p)))
    .join(', ');
  el.innerHTML = `${escapeHtml(sig.name)}(${params})${sig.returnType ? ` → ${escapeHtml(sig.returnType)}` : ''}`;
  return el;
}

// ---------------------------------------------------------------------------
// Shell
// ---------------------------------------------------------------------------

function createShell() {
  const app = document.getElementById('app');
  app.innerHTML = `
    ${ICON_SPRITE}
    <div class="topbar" data-tauri-drag-region>
      <button class="icon-btn" data-action="toggle-sidebar" title="Toggle sidebar (${modKey('B')})" aria-label="Toggle sidebar">${icon('sidebar')}</button>
      <span class="topbar-title" id="project-title" data-tauri-drag-region></span>
      <button class="topbar-search" data-action="quick-open" title="Go to file (${modKey('P')})">${icon('search')}<span>Go to file</span><kbd>${modKey('P')}</kbd></button>
      <span class="topbar-actions">
        <button class="icon-btn" data-action="open-file" title="Open file (${modKey('O')})" aria-label="Open file">${icon('file')}</button>
        <button class="icon-btn" data-action="open-folder" title="Open folder" aria-label="Open folder">${icon('folder')}</button>
        <button class="icon-btn" data-action="show-history" title="Git history" aria-label="Git history">${icon('history')}</button>
        <button class="icon-btn" data-action="show-settings" title="Settings (${modKey(',')})" aria-label="Settings">${icon('config')}</button>
        <button class="icon-btn" data-action="command-palette" title="All commands (${modKey('Shift+P')})" aria-label="All commands">${icon('commands')}</button>
      </span>
    </div>
    <div class="body-row">
      <aside class="sidebar" id="sidebar"></aside>
      <div class="sidebar-grip" id="sidebar-grip"></div>
      <main class="main-pane" id="main-pane">
        <div id="editor-groups"></div>
        <div id="view-root" tabindex="-1" style="display:none"></div>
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
      <div class="tab-bar">
        <div class="tab-strip" role="tablist" aria-label="Open files" data-tabstrip="${group}"></div>
        <button class="icon-btn new-note" data-action="new-note" title="New note (${modKey('N')})" aria-label="New note">${icon('plus')}</button>
        <span class="tab-bar-space"></span>
        <button class="tab-list-button" data-action="open-tab-list" hidden></button>
      </div>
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
      tabList: section.querySelector('.tab-list-button'),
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
    wireTabDrag(group);
    wireMinimap(group);
    const { strip } = groupDom[group];
    strip.addEventListener('scroll', () => markMoreTabs(group), { passive: true });
    // In the next frame, as showing the button changes the size being watched.
    new ResizeObserver(() => requestAnimationFrame(() => {
      markMoreTabs(group);
      strip.querySelector('[aria-selected="true"]')?.scrollIntoView({ block: 'nearest', inline: 'nearest' });
    })).observe(strip);
    new ResizeObserver(() => {
      const tab = activeTab(group);
      if (tab?.kind !== 'image' || !groupDom[group].image.clientWidth) return;
      applyImageTransform(group, tab);
      if (state.activeGroup === group) renderStatusBar();
    }).observe(groupDom[group].image);
    section.addEventListener('mousedown', () => {
      state.groups.right.awaitingFile = false;
      if (state.activeGroup === group) return;
      state.activeGroup = group;
      renderTabStrips();
      renderStatusBar();
    });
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
  const left = groupDom.left.section;
  if (!state.splitOpen) {
    left.style.flex = '';
    return;
  }
  const right = groupDom.right.section;
  left.style.flex = `0 0 calc(${(state.settings.splitRatio * 100).toFixed(2)}% - 3px)`;
  right.style.flex = '1 1 0';
}

function applyDomSettings() {
  const app = document.getElementById('app');
  app.dataset.theme = state.theme;
  app.dataset.platform = state.platform;
  app.classList.toggle('scm-open', state.settings.sidebarOpen && state.settings.sidebarTab === 'scm');
  try {
    localStorage.setItem('tinta-theme', state.theme); // guard.js paints it before the app loads
  } catch {}
  document.documentElement.dataset.theme = state.theme;
  document.documentElement.style.setProperty('--sidebar-w', `${state.settings.sidebarW}px`);
  document.documentElement.style.setProperty('--font-size-editor', `${state.settings.fontSize}px`);
  // Whole pixels keep every row equally high and the text sharp.
  document.documentElement.style.setProperty('--line-editor', `${Math.round(state.settings.fontSize * 1.6)}px`);
  document.querySelector('.sidebar').style.display = state.settings.sidebarOpen ? 'flex' : 'none';
  document.getElementById('sidebar-grip').style.display = state.settings.sidebarOpen ? 'block' : 'none';
  document.getElementById('split-grip').style.display = state.splitOpen ? 'block' : 'none';
  groupDom.right.section.style.display = state.splitOpen ? 'flex' : 'none';
  if (state.splitOpen) applySplitRatio();
  const toggleBtn = document.querySelector('[data-action="toggle-sidebar"]');
  toggleBtn?.classList.toggle('active', state.settings.sidebarOpen);
  document.getElementById('project-title').title = state.root || '';
  document.getElementById('project-title').textContent = state.projectName || '';
}

function wireGlobalEvents() {
  document.addEventListener('click', onDocumentClick);
  keepClicksThroughRedraws();
  document.addEventListener('auxclick', (ev) => {
    if (ev.target.closest('a')) ev.preventDefault();
  });
  // Input goes to the text selection, which WebKit leaves in the editor when a button takes focus.
  // The same happens to undo in a field with nothing left to undo.
  document.addEventListener('beforeinput', (ev) => {
    if (!ev.target.contains(document.activeElement)) {
      ev.preventDefault();
      ev.stopPropagation();
    }
  }, true);
  document.addEventListener('submit', (ev) => ev.preventDefault());
  document.addEventListener('dblclick', onDocumentDoubleClick);
  document.addEventListener('contextmenu', onDocumentContextMenu);
  document.addEventListener('input', onDocumentInput);
  document.addEventListener('change', onDocumentChange);
  document.addEventListener('focusout', (ev) => {
    const el = ev.target;
    if (!el.matches?.('input[type="number"][data-setting]')) return;
    el.value = el.defaultValue = String(settingValue(el.dataset.setting));
    el.removeAttribute('aria-invalid');
  });
  document.addEventListener('keydown', onGlobalKeydown, true);
  document.addEventListener('keyup', (ev) => {
    if (ev.key === 'Control' && state.palette?.held) pickPaletteRow(state.palette.selected);
  }, true);
  document.addEventListener('mousedown', (ev) => {
    // The button that opened the menu closes it itself.
    if (state.contextMenu && !ev.target.closest('.context-menu, [data-menu]')) closeContextMenu();
    if (state.coverage.popover && !ev.target.closest('.coverage-popover') && !ev.target.closest('[data-action="toggle-coverage-popover"]')) {
      state.coverage.popover = false;
      renderOverlays();
    }
  });
  // Clicking beside a search popup closes it, as Escape does.
  document.addEventListener('mousedown', (ev) => {
    const beside = ev.button === 0 && ev.target.dataset?.overlayBackdrop;
    if (beside === 'palette') state.palette = null;
    else if (beside === 'shortcuts') state.shortcutsOpen = false;
    else return;
    ev.preventDefault(); // the focus goes back to where it was
    renderOverlays();
  });
  // The back and forward buttons of a mouse.
  document.addEventListener('mouseup', (ev) => {
    if ((ev.button !== 3 && ev.button !== 4) || topDialog()) return;
    ev.preventDefault();
    if (ev.button === 3) goBack();
    else goForward();
  });
  watchPullRange();
  window.addEventListener('blur', closeContextMenu);
  // The key may be released elsewhere; the list then stays open to pick from.
  window.addEventListener('blur', () => { if (state.palette) state.palette.held = false; });
  window.addEventListener('resize', () => {
    closeContextMenu();
    placeCoveragePopover();
    applySplitRatio();
    drawMinimapForGroup('left');
    drawMinimapForGroup('right');
  });
  window.addEventListener('beforeunload', () => {
    saveSessionNow().catch(() => {});
  });
  document.addEventListener('scroll', (ev) => {
    if (!ev.target.closest?.('.context-menu')) closeContextMenu();
  }, true);
}

/** Follows a link in rendered Markdown. The window itself never navigates. */
async function openRenderedLink(href, container, fromRel) {
  if (/^(https?:|mailto:)/i.test(href)) {
    invoke('open_external', { url: href }).catch((e) => logError('Could not open the link', e));
  } else if (href.startsWith('#')) {
    scrollToAnchor(container, href.slice(1));
  } else if (fromRel != null && !/^[a-z][a-z\d+.-]*:/i.test(href)) {
    const rel = resolveRel(dirname(fromRel), href);
    if (!rel) {
      toast('This link points to a file outside the open folder', 'error');
      return;
    }
    if (state.tree.some((e) => e.isDir && e.rel === rel)) {
      showInFiles(rel);
      return;
    }
    const tab = await openFile(rel);
    const anchor = href.split('#')[1];
    if (tab && anchor && tab.kind === 'markdown') {
      const group = groupOfTab(tab);
      if (groupDom[group].preview.style.display === 'none') return;
      await renderPreviewForGroup(group);
      scrollToAnchor(groupDom[group].preview, anchor);
    }
  }
}

/** A panel can be redrawn between press and release. The browser then drops the click, so pass it to the new copy. */
function keepClicksThroughRedraws() {
  const control = (el) => el?.closest?.('[data-action], [data-click]');
  let pressed = null;
  document.addEventListener('mousedown', (ev) => {
    pressed = ev.button === 0 ? control(ev.target) : null;
  }, true);
  document.addEventListener('mouseup', (ev) => {
    const old = pressed;
    pressed = null;
    if (!old || old.isConnected || ev.button !== 0) return;
    const now = control(document.elementFromPoint(ev.clientX, ev.clientY));
    if (now && now.tagName === old.tagName && JSON.stringify(now.dataset) === JSON.stringify(old.dataset)) now.click();
  }, true);
}

function onDocumentClick(ev) {
  if (ev.target.closest('a')) ev.preventDefault();
  // Rendered files and server messages are untrusted; nothing in them is an app control.
  if (ev.target.closest('.preview-pane, .hover-card, .completion-docs')) return;
  const comment = ev.target.closest('.pull-text');
  if (comment) {
    const href = ev.target.closest('a')?.getAttribute('href');
    if (href) openRenderedLink(href, comment);
    return;
  }
  const target = ev.target.closest('[data-action]');
  const picked = !target && ev.target.closest('[data-patch-line]');
  if (picked) {
    if (!window.getSelection()?.toString()) toggleDiffLine(picked, ev.shiftKey);
    return;
  }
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
    state.treeSelected = rel;
    if (isDir) {
      if (!state.treeExpanded.delete(rel)) state.treeExpanded.add(rel);
      renderSidebar();
      scheduleSessionSave();
    } else {
      openFile(rel, { preview: true });
      renderTreeRows();
    }
  } else if (kind === 'search-hit') {
    openSearchHit(Number(el.dataset.index));
  } else if (kind === 'search-file') {
    const { collapsed } = state.search;
    if (!collapsed.delete(el.dataset.rel)) collapsed.add(el.dataset.rel);
    renderSearchResults();
    document.querySelector(`.search-file[data-rel="${CSS.escape(el.dataset.rel)}"]`)?.focus({ preventScroll: true });
  } else if (kind === 'change-row') {
    const rel = el.dataset.rel;
    const staged = el.dataset.staged === '1';
    openChangeDiff(rel, staged);
  } else if (kind === 'conflict-row') {
    openFile(el.dataset.rel).then((tab) => {
      const at = tab?.text?.search(/^<{7}/m) ?? -1;
      if (at >= 0) revealInEditor(tab.rel, tab.text.slice(0, at).split('\n').length, 1, 0);
    });
  } else if (kind === 'history-row') {
    selectHistoryCommit(el.dataset.hash);
  } else if (kind === 'history-file') {
    selectHistoryFile(el.dataset.rel);
  } else if (kind === 'review-file') {
    showReviewFile(el.dataset.rel);
  } else if (kind === 'review-one') {
    reviewOnly(el.dataset.hash);
  } else if (kind === 'pull') {
    openPull(Number(el.dataset.number));
  } else if (kind === 'review-talk') {
    showReviewFile(null);
  } else if (kind === 'pull-line') {
    if (ev.shiftKey && state.review?.draft?.writing) extendPullComment(el);
    else startPullComment(el);
  } else if (kind === 'pull-thread') {
    const { unfolded } = state.review;
    if (!unfolded.delete(el.dataset.id)) unfolded.add(el.dataset.id);
    renderMainView();
  } else if (kind === 'diff-line') {
    if (!window.getSelection()?.toString()) openAt(diffLineFile(el), Number(el.dataset.line));
  } else if (kind === 'blame-commit') {
    const line = state.blame.lines.find((l) => l.hash === el.dataset.hash);
    openReview(null, { rev: line.hash, label: line.short, commit: { ...line, subject: line.summary } });
  } else if (kind === 'blame-row') {
    openAt(el.dataset.rel, Number(el.dataset.line));
  } else if (kind === 'problem-file') {
    const { rel } = el.dataset;
    if (!state.problemsClosed.delete(rel)) state.problemsClosed.add(rel);
    renderSidebar();
    document.querySelector(`#sidebar-panel .search-file[data-rel="${CSS.escape(rel)}"]`)?.focus({ preventScroll: true });
  } else if (kind === 'problem-row') {
    openAt(el.dataset.rel, Number(el.dataset.line), Number(el.dataset.col));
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

/** A second click keeps the file that the first one showed. */
function onDocumentDoubleClick(ev) {
  const chip = ev.target.closest('.tab-chip');
  if (chip) {
    keepTab(findTab(chip.dataset.tabId));
    return;
  }
  const row = ev.target.closest('.tree-row[data-dir="0"], .search-hit');
  if (!row || ev.target.closest('button')) return;
  const tab = allTabs().find((t) => t.rel === row.dataset.rel);
  if (tab) keepTab(tab);
  else openFile(row.dataset.rel); // still being read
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
      { label: 'Rename…', shortcut: 'F2', action: () => promptRename(rel) },
      ...(isDir ? [] : [{ label: 'Duplicate…', action: () => duplicateFile(rel) }]),
      { label: 'Delete (Trash)', danger: true, action: () => confirmDelete(rel) },
      { separator: true },
      { label: 'Copy Path', action: () => copyText(fullPath().join(state.root, rel)) },
      { label: 'Copy Relative Path', action: () => copyText(rel) },
      revealItem(rel),
      { label: 'Open in New Window', action: () => openInNewWindow(rel) },
    ];
    if (!isDir) {
      items.push(
        { separator: true },
        { label: 'Compare with Previous (HEAD)', action: () => compareFileWithHead(rel) },
        { label: 'Compare with Branch, Tag or Commit…', action: () => promptCompareWith(rel) },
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
        ...(tab.preview ? [{ label: 'Keep Open', action: () => keepTab(tab) }] : []),
        { label: 'Close', shortcut: modKey('W'), action: () => closeTab(tab.id) },
        { label: 'Close Others', action: () => closeOtherTabs(tab.id) },
        { label: 'Close to the Right', action: () => closeTabsAfter(tab.id) },
        { label: 'Close Saved', action: () => closeSavedTabs(group) },
        { label: 'Close All', action: () => closeAllTabs(group) },
        { separator: true },
        { label: 'Save', shortcut: modKey('S'), action: () => saveTab(tab) },
        { label: 'Save As…', shortcut: modKey('Shift+S'), action: () => saveTabAs(tab) },
        { separator: true },
        { label: 'Move to Other Pane', action: () => { activateTab(group, tab.id); moveTabToOtherGroup(); } },
        ...(tab.note ? [] : [
        { separator: true },
        { label: 'Copy Path', action: () => copyText(fullPath().join(state.root, tab.rel)) },
        { label: 'Copy Relative Path', action: () => copyText(tab.rel) },
        { label: 'Show in Files', action: () => showInFiles(tab.rel) },
        revealItem(tab.rel),
        { label: 'Open in New Window', action: () => openInNewWindow(tab.rel) },
        ]),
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
    openContextMenu(commitMenuItems(commit), ev.clientX, ev.clientY);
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
  if (ev.target.dataset?.pullEvent) {
    state.review.draft.event = ev.target.dataset.pullEvent;
    savePullDraft(state.review);
    return;
  }
  const t = ev.target;
  if (t.id === 'font-size-input') {
    state.settings.fontSize = Math.min(32, Math.max(8, Number(t.value) || 13));
    applyDomSettings();
    scheduleSessionSave();
  } else if (t.id === 'indent-width-select') {
    state.settings.indentWidth = Number(t.value) || 4;
    applyEditorSettings();
    scheduleSessionSave();
  } else if (t.dataset?.promptField && state.prompt) {
    state.prompt.fields[t.dataset.promptField] = t.type === 'checkbox' ? t.checked : t.value;
  } else if (t.id === 'commit-amend') {
    setAmend(t.checked);
  }
}

function onDocumentInput(ev) {
  if (ev.target.dataset?.setting) {
    changeSetting(ev.target);
    return;
  }
  if (ev.target.id === 'shortcut-filter') {
    filterShortcuts(ev.target.value);
    return;
  }
  const t = ev.target;
  if (!t || !t.id) return;
  switch (t.id) {
    case 'tree-filter':
      // Redraw the rows only: replacing the input would lose its undo history.
      state.treeFilter = t.value;
      refreshTreeRows();
      break;
    case 'search-query':
      state.search.query = t.value;
      scheduleWorkspaceSearch();
      break;
    case 'search-replace':
      if (!state.search.replace !== !t.value) {
        state.search.replace = t.value;
        renderSearchResults();
      }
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
    case 'pull-writing':
      if (state.review?.draft?.writing) state.review.draft.writing.text = t.value;
      savePullDraft(state.review);
      break;
    case 'pull-note':
      if (state.review?.draft) state.review.draft.note = t.value;
      savePullDraft(state.review);
      break;
    case 'branch-search':
      state.branchFilter = t.value;
      renderSidebar();
      break;
    case 'palette-input':
      state.palette.query = t.value;
      state.palette.onQuery?.(t.value);
      updatePaletteRows(true);
      break;
    case 'prompt-input':
      state.prompt.value = t.value;
      updatePromptCheck();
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

async function refreshTree(draw = true) {
  const { root } = state;
  try {
    const { entries, truncated } = await invoke('list_tree', { root });
    const same = entries.length === state.tree.length && entries.every((e, i) => e.rel === state.tree[i].rel && e.isDir === state.tree[i].isDir);
    if (root !== state.root || (same && truncated === state.treeTruncated)) return;
    state.tree = entries;
    state.treeTruncated = truncated;
    refreshSearchResults();
  } catch (err) {
    logError('Could not read the folder', err);
  }
  if (draw) renderSidebar();
}

/** @returns {any} */
function makeTab(rel, kind, options = {}) {
  return {
    id: newTabId(),
    rel,
    name: basename(rel),
    kind,
    // Built from the document only when something reads it, so typing never copies a large file.
    _text: null,
    _doc: null,
    get text() {
      return (this._text ??= this._doc?.toString() ?? null);
    },
    set text(text) {
      this._text = text;
      this._doc = null;
    },
    set doc(doc) {
      this._doc = doc;
      this._text = null;
    },
    savedText: '',
    eol: '\n',
    savedEol: '\n',
    mtime: null,
    conflict: false, // the file changed on disk while this tab had unsaved text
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
    pendingFolds: options.collapsedFolds || null,
  };
}

/**
 * Adds a tab. Files that are only looked at share one tab, so browsing does not pile them up:
 * the one this tab takes the place of is returned, to be closed once this one shows.
 */
function addTab(group, tab, { preview }) {
  const { tabs } = state.groups[group];
  const old = preview && tabs.find((t) => t.preview && !isDirty(t));
  tab.preview = !!preview;
  tabs.splice(old ? tabs.indexOf(old) : tabs.length, 0, tab);
  return old || null;
}

/** Keeps a tab that was only being looked at. */
function keepTab(tab) {
  if (!tab?.preview) return;
  tab.preview = false;
  renderTabStrips();
}

async function openFile(rel, options = {}) {
  if (!rel) return null;
  const existing = allTabs().find((t) => t.rel === rel);
  if (existing) {
    if (!options.preview) existing.preview = false;
    const group = groupOfTab(existing);
    if (group) {
      activateTab(group, existing.id);
      state.activeView = 'editor';
      renderMainView();
    }
    return existing;
  }
  let group = options.group || openingGroup();
  if (group === 'right' && !state.splitOpen) group = 'left';
  if (isNoteRel(rel)) return placeNote(rel, group, options);
  const kind = tabKindFor(rel);
  const tab = makeTab(rel, kind, options);
  const root = state.root;
  try {
    if (kind === 'image') {
      // Metadata loads asynchronously; the tab appears immediately with a loading state.
      const replaced = addTab(group, tab, options);
      if (options.background) {
        loadImageTab(tab);
        return tab;
      }
      activateTab(group, tab.id);
      if (replaced) closeTabImmediate(replaced.id);
      state.activeView = 'editor';
      renderMainView();
      loadImageTab(tab);
      return tab;
    }
    const [file, style] = await Promise.all([invoke('read_text_file', { root, rel }), loadStyle(root, rel)]);
    tab.style = style;
    tab.text = tab.savedText = toEditorText(file.text);
    tab.eol = tab.savedEol = detectEol(file.text);
    tab.mixedEol = hasMixedEol(file.text);
    tab.mtime = file.mtime;
  } catch (err) {
    if (!options.allowMissing) {
      logError(`Could not open ${rel}`, err);
      return null;
    }
    tab.text = '';
  }
  if (root !== state.root) return null; // the workspace changed while reading
  const raced = allTabs().find((t) => t.rel === rel);
  if (raced) {
    if (!options.preview) raced.preview = false;
    activateTab(groupOfTab(raced), raced.id);
    return raced;
  }
  // Set before activating so it applies on open, not on some later render while typing.
  if (options.caret != null) {
    setPendingSelection(tab, options.caret);
  } else if (options.scrollLine != null) {
    setPendingLine(tab, options.scrollLine);
  }
  const replaced = addTab(group, tab, options);
  if (options.background) {
    openLspDocument(tab);
    return tab;
  }
  const wasEditor = state.activeView === 'editor';
  activateTab(group, tab.id);
  if (replaced) closeTabImmediate(replaced.id);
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
    tab.image.error = whyText(err);
    const group = groupOfTab(tab);
    if (group) renderGroup(group);
  }
}

let openedRels = [];

/** Remembers a file for Go to File and selects it in the tree. */
function noteOpened(rel) {
  if (!rel || isNoteRel(rel)) return;
  openedRels = [rel, ...openedRels.filter((r) => r !== rel)].slice(0, 30);
  state.treeSelected = rel;
  showTreeSelection();
}

/** Opens the folders around a file, and tells whether any was closed. */
function expandTo(rel) {
  const before = state.treeExpanded.size;
  for (let dir = dirname(rel); dir; dir = dirname(dir)) state.treeExpanded.add(dir);
  return state.treeExpanded.size > before;
}

/** Brings the selected file into view in the file list, when that is showing. */
function showTreeSelection() {
  const rel = state.treeSelected;
  if (!rel || state.settings.sidebarTab !== 'files' || !document.getElementById('tree-list')) return;
  if (expandTo(rel)) refreshTreeRows();
  revealTreeRow(rel);
}

function collapseTree() {
  state.treeExpanded.clear();
  state.treeSelected = null;
  refreshTreeRows();
  document.getElementById('tree-list')?.scrollTo(0, 0);
  scheduleSessionSave();
}

// Where the cursor was before each jump, so it is easy to look something up and return.
const places = { back: [], forward: [] };
let returning = false;

function currentPlace() {
  const tab = activeTab();
  if (!tab) return null;
  const selection = tab.cmState?.selection.main;
  return { rel: tab.rel, pos: selection?.head ?? 0 };
}

function samePlace(a, b) {
  if (a.rel !== b.rel) return false;
  const doc = allTabs().find((t) => t.rel === a.rel)?.cmState?.doc;
  const line = (place) => doc?.lineAt(Math.min(place.pos, doc.length)).number;
  return line(a) === line(b);
}

/** Notes the current position before the cursor jumps elsewhere. */
function rememberPlace() {
  const place = !returning && state.booted && currentPlace();
  if (!place) return;
  places.forward = [];
  if (places.back.length && samePlace(places.back.at(-1), place)) places.back.pop();
  places.back.push(place);
  if (places.back.length > 100) places.back.shift();
}

/** Goes to the last place in `from`, and notes the current one in `to`. */
async function returnTo(from, to) {
  if (returning) return;
  const here = currentPlace();
  while (here && from.length && samePlace(from.at(-1), here)) from.pop();
  const place = from.pop();
  if (!place) {
    setStatus(from === places.back ? 'No earlier position' : 'No later position');
    return;
  }
  returning = true;
  try {
    const tab = await openFile(place.rel, { preview: true });
    if (!tab) return;
    if (here) to.push(here);
    const view = groupDom[groupOfTab(tab)]?.view;
    if (tab.kind === 'image' || tab.view === 'preview' || !view) return;
    const pos = Math.min(place.pos, view.state.doc.length);
    view.focus();
    revealRange(view, pos, pos, here?.rel !== place.rel);
    updateCursorStatus(view.state);
  } finally {
    returning = false;
  }
}

const goBack = () => returnTo(places.back, places.forward);
const goForward = () => returnTo(places.forward, places.back);

function activateTab(group, id) {
  state.groups.right.awaitingFile = false;
  if (activeTab()?.id !== id) rememberPlace();
  const g = state.groups[group];
  const fromView = state.activeView !== 'editor';
  state.activeView = 'editor';
  const show = () => (fromView ? renderMainView() : renderGroup(group));
  if (g.activeId === id && g.tabs.some((t) => t.id === id)) {
    state.activeGroup = group;
    show();
    return;
  }
  g.activeId = id;
  state.activeGroup = group;
  noteOpened(findTab(id)?.rel);
  show();
  loadGitBase(findTab(id));
  renderTabStrips();
  renderStatusBar();
  saveSessionSoon();
}

function renderEditorGroups() {
  document.getElementById('editor-groups').classList.toggle('split', state.splitOpen);
  if (!state.splitOpen) {
    groupDom.right.section.style.display = 'none';
  } else {
    groupDom.right.section.style.display = 'flex';
  }
  document.getElementById('split-grip').style.display = state.splitOpen ? 'block' : 'none';
  applySplitRatio();
  renderGroup('left');
  if (state.splitOpen) renderGroup('right');
  renderTabStrips();
}

function renderGroup(group) {
  const dom = groupDom[group];
  if (!dom) return;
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
    if (swapped) {
      closePopovers(view); // they belong to the document being left
      view.setState(tab.cmState);
    }
    dom.viewTabId = tab.id;
    if ((swapped || !sourceWasVisible) && tab.scrollSnapshot) {
      view.dispatch({ effects: tab.scrollSnapshot });
    }
    if (tab._coverageComp) {
      const lines = coverageLinesForTab(tab);
      dom.view.dispatch({ effects: tab._coverageComp.reconfigure(coverageDecorationsExtension(lines)) });
    }
    if (tab.pendingFolds) {
      dom.view.dispatch({ effects: foldLinesEffects(dom.view.state, tab.pendingFolds) });
      tab.pendingFolds = null;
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
    if (group === state.activeGroup) updateCursorStatus(dom.view.state);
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

/** Sets the content of `el` unless it is what `el` already shows, which keeps repeated renders cheap. */
function setHtml(el, html) {
  if (shownHtml.get(el) === html) return;
  shownHtml.set(el, html);
  el.innerHTML = html;
}
const shownHtml = new WeakMap();

/** The nearest folders that tell files with the same name apart, by tab id. */
function tabFolders() {
  const alike = new Map();
  for (const tab of allTabs()) alike.set(tab.name, [...(alike.get(tab.name) || []), tab]);
  const folders = new Map();
  for (const tabs of alike.values()) {
    if (new Set(tabs.map((t) => t.rel)).size < 2) continue;
    for (const tab of tabs) {
      const parts = dirname(tab.rel).split('/').filter(Boolean);
      const others = tabs.filter((t) => t.rel !== tab.rel).map((t) => `/${dirname(t.rel)}`);
      let depth = 1;
      while (depth < parts.length && others.some((dir) => dir.endsWith(`/${parts.slice(-depth).join('/')}`))) depth++;
      folders.set(tab.id, parts.slice(-depth).join('/') || './');
    }
  }
  return folders;
}

/** Shows which way there are more tabs, and offers the list of open files once there are many. */
function markMoreTabs(group) {
  const { strip, tabList } = groupDom[group];
  const count = allTabs().length;
  const hidden = strip.scrollWidth - strip.clientWidth;
  strip.classList.toggle('more-before', strip.scrollLeft > 1);
  strip.classList.toggle('more-after', strip.scrollLeft < hidden - 1);
  tabList.hidden = !state.groups[group].tabs.length || (hidden <= 1 && state.groups[group].tabs.length < 8);
  tabList.title = `Open files (${modKey('Shift+A')})`;
  tabList.setAttribute('aria-label', `Open files, ${count}`);
  setHtml(tabList, `<span>${count}</span>${icon('chevron')}`);
}

function renderTabStrip(group) {
  const dom = groupDom[group];
  if (!dom) return;
  const folders = tabFolders();
  const g = state.groups[group];
  const focusedTab = dom.strip.contains(document.activeElement);
  setHtml(dom.strip, g.tabs
    .map((tab) => {
      const active = tab.id === g.activeId && state.activeGroup === group && state.activeView === 'editor';
      return `<div class="tab-chip ${active ? 'active' : ''} ${isDirty(tab) ? 'dirty' : ''} ${tab.preview ? 'preview' : ''}" role="tab" aria-selected="${tab.id === g.activeId}" tabindex="${tab.id === g.activeId ? 0 : -1}" title="${escapeHtml(tab.note ? `${noteSummary(tab)}\nKept until you close it` : tab.preview ? `${tab.rel}\nThe next file you look at takes this tab. Double-click to keep it.` : tab.rel)}" draggable="true" data-tab-id="${tab.id}">
        ${fileIcon(tab.rel)}
        <span class="tab-name">${escapeHtml(tab.name)}</span>
        ${folders.has(tab.id) ? `<span class="tab-folder">${escapeHtml(folders.get(tab.id))}</span>` : ''}
        <button class="tab-close" data-action="close-tab" data-tab-id="${tab.id}" title="Close" aria-label="Close ${escapeHtml(tab.name)}${isDirty(tab) ? ', unsaved changes' : ''}" tabindex="-1"><span class="dirty-dot"></span>${icon('close')}</button>
      </div>`;
    })
    .join(''));
  const current = dom.strip.querySelector('[aria-selected="true"]');
  if (focusedTab) current?.focus({ preventScroll: true });
  // Bring a newly shown tab into view, but leave the strip where it was scrolled to otherwise.
  if (dom.stripTabId !== g.activeId) {
    dom.stripTabId = g.activeId;
    current?.scrollIntoView({ block: 'nearest', inline: 'nearest' });
  }
  markMoreTabs(group);
  dom.strip.onkeydown = (ev) => {
    const step = { ArrowLeft: -1, ArrowRight: 1 }[ev.key];
    const id = ev.target.closest('.tab-chip')?.dataset.tabId;
    if (!id || ev.metaKey || ev.ctrlKey || ev.altKey) return;
    if (step) {
      ev.preventDefault();
      const index = g.tabs.findIndex((t) => t.id === id);
      activateTab(group, g.tabs[(index + step + g.tabs.length) % g.tabs.length].id);
    } else if (ev.key === 'Enter' || ev.key === ' ') {
      ev.preventDefault();
      activateTab(group, id);
      focusActiveEditor();
    } else if (ev.key === 'Delete') {
      ev.preventDefault();
      closeTab(id);
    }
  };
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

/** Tabs can be dragged to another place, also in the other pane. */
function wireTabDrag(group) {
  const { strip } = groupDom[group];
  const bar = strip.parentElement;
  const clear = () => document.querySelectorAll('.drop-before, .drop-after').forEach((el) => el.classList.remove('drop-before', 'drop-after'));
  // The place among the tabs that the pointer is at, and the tab to mark for it.
  const placeAt = (x) => {
    const chips = [...strip.querySelectorAll('.tab-chip')];
    const at = chips.findIndex((chip) => {
      const box = chip.getBoundingClientRect();
      return x < box.left + box.width / 2;
    });
    return at < 0 ? { index: chips.length, mark: chips.at(-1), side: 'drop-after' } : { index: at, mark: chips[at], side: 'drop-before' };
  };
  bar.addEventListener('dblclick', (ev) => {
    if (!ev.target.closest('.tab-chip, button')) newNote(group);
  });
  strip.addEventListener('dragstart', (ev) => {
    const id = ev.target.closest?.('.tab-chip')?.dataset.tabId;
    if (!id) return;
    state.draggingTab = id;
    ev.dataTransfer.effectAllowed = 'move';
    ev.dataTransfer.setData('application/x-tinta-tab', id); // not text, so an editor does not take it
  });
  strip.addEventListener('dragend', () => {
    state.draggingTab = null;
    clear();
  });
  bar.addEventListener('dragover', (ev) => {
    if (!state.draggingTab) return;
    ev.preventDefault();
    ev.dataTransfer.dropEffect = 'move';
    clear();
    const { mark, side } = placeAt(ev.clientX);
    mark?.classList.add(side);
  });
  bar.addEventListener('dragleave', (ev) => {
    if (!bar.contains(ev.relatedTarget)) clear();
  });
  bar.addEventListener('drop', (ev) => {
    if (!state.draggingTab) return;
    ev.preventDefault();
    const id = state.draggingTab;
    state.draggingTab = null;
    clear();
    placeTab(id, group, placeAt(ev.clientX).index);
  });
}

function renderTabToolbar(group, tab) {
  const bar = groupDom[group].toolbar;
  if (tab.kind === 'markdown' || tab.kind === 'svg') {
    const modes = ['source', 'split', 'preview'];
    bar.innerHTML = `
      <div class="segmented">
        ${modes.map((m) => `<button data-action="tab-view" data-view="${m}" class="${tab.view === m ? 'active' : ''}">${m[0].toUpperCase() + m.slice(1)}</button>`).join('')}
      </div>
      <span class="toolbar-path" title="${escapeHtml(tab.rel)}">${escapeHtml(tab.rel)}</span>
      ${tab.kind === 'markdown' ? `<button class="icon-btn" data-action="refresh-preview" title="Refresh preview" aria-label="Refresh preview">${icon('refresh')}</button>` : ''}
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
      <span class="toolbar-path" title="${escapeHtml(tab.rel)}">${escapeHtml(tab.rel)}</span>
    `;
  }
}

// Kept between two looks at the disk, so typing does not read every picture again.
const previewImages = new Map();

async function renderPreviewForGroup(group) {
  const tab = activeTab(group);
  if (!tab) return;
  const dom = groupDom[group];
  const el = dom.preview;
  if (tab.kind === 'markdown') {
    const redraw = el.dataset.tabId === tab.id && el.childElementCount > 0;
    const top = redraw ? el.scrollTop : tab.previewScroll || 0;
    el.dataset.tabId = tab.id;
    await renderMarkdownTo(el, tab.text, {
      theme: state.theme,
      resolveImage: async (src) => {
        try {
          const rel = resolveRel(dirname(tab.rel), src);
          if (!rel) return null;
          if (!previewImages.has(rel)) {
            const loading = invoke('read_media', { root: state.root, rel });
            previewImages.set(rel, loading.then((media) => `data:${media.mime};base64,${media.base64}`));
          }
          return await previewImages.get(rel);
        } catch {
          return null;
        }
      },
      openLink: (href) => openRenderedLink(href, el, tab.rel),
    });
    if (tab.view === 'split' && dom.scrollDriver !== 'preview') syncSplitScroll(group);
    // Setting it even to the same place would cut off a scroll that is under way.
    else if (el.scrollTop !== top) el.scrollTop = top;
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
      el.addEventListener(type, () => {
        const changed = dom.scrollDriver !== name;
        dom.scrollDriver = name;
        // WebKit can scroll before it reports the wheel, so that scroll has not moved the other side yet.
        if (changed && type === 'wheel') syncSplitScroll(group);
      }, { passive: true, capture: true });
    }
  };
  track(dom.editorPane, 'editor');
  track(dom.preview, 'preview');
  dom.preview.addEventListener('scroll', () => {
    const tab = activeTab(group);
    if (tab?.kind === 'markdown' && dom.preview.dataset.tabId === tab.id && dom.preview.childElementCount) tab.previewScroll = dom.preview.scrollTop;
    if (dom.scrollDriver === 'preview') syncSplitScroll(group);
  }, { passive: true });
}

function syncSplitScroll(group) {
  const dom = groupDom[group];
  const tab = activeTab(group);
  if (!dom?.view || !tab || tab.kind !== 'markdown' || tab.view !== 'split' || !state.settings.scrollSync) return;
  const editor = dom.view.scrollDOM;
  const [from, to] = dom.scrollDriver === 'preview' ? [dom.preview, editor] : [editor, dom.preview];
  // The room below the text has nothing to match in the preview.
  const range = (el) => el.scrollHeight - el.clientHeight - (el === editor ? scrollRoom(dom.view) : 0);
  const maxFrom = range(from);
  const maxTo = range(to);
  // Text that overflows by a few pixels would throw the other side from one end to the other.
  if (maxFrom > 40 && maxTo > 0) to.scrollTop = Math.min(1, from.scrollTop / maxFrom) * maxTo;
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
  const minZoom = Math.min(0.1, fit);
  const manual = tab.image.zoom;
  const scale = Math.min(16, Math.max(minZoom, manual ?? fit));
  const size = [natural[0] * scale, natural[1] * scale];
  const limitX = Math.max(0, (size[0] - viewport[0]) / 2);
  const limitY = Math.max(0, (size[1] - viewport[1]) / 2);
  let panX = Math.min(limitX, Math.max(-limitX, tab.image.pan[0] || 0));
  let panY = Math.min(limitY, Math.max(-limitY, tab.image.pan[1] || 0));
  tab.image.pan = [panX, panY];
  return { scale, minZoom, size, pan: [panX, panY], zoomed: scale > fit + 0.0001 };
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
      tab.image.error = 'This image is damaged or in a format that cannot be shown.';
      renderGroup(group);
    };
    el.onwheel = (ev) => {
      ev.preventDefault();
      const rect = el.getBoundingClientRect();
      const resolved = resolveImageView(tab, [rect.width, rect.height]);
      if (ev.ctrlKey || ev.metaKey) {
        const factor = Math.exp(-ev.deltaY * 0.0025);
        tab.image.zoom = Math.min(16, Math.max(resolved.minZoom, resolved.scale * factor));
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
    tab.image.zoom = Math.max(current.minZoom, current.scale / Math.SQRT2);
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
  // A map of what is already all on screen says nothing.
  if (dom?.view) dom.minimap.classList.toggle('needless', textFits(dom.view));
  if (!minimapVisible(dom)) return;
  const { view } = dom;
  const canvas = dom.minimap.querySelector('canvas');
  const m = minimapMetrics(dom);
  const dpr = window.devicePixelRatio || 1;
  const width = Math.floor(MINIMAP_WIDTH * dpr);
  const height = Math.floor(m.trackH * dpr);
  if (canvas.width !== width) canvas.width = width;
  if (canvas.height !== height) canvas.height = height;
  const ctx = canvas.getContext('2d');
  ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
  ctx.clearRect(0, 0, MINIMAP_WIDTH, m.trackH);
  ctx.fillStyle = getComputedStyle(dom.minimap).getPropertyValue('--text-muted');
  ctx.globalAlpha = 0.45;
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
  // Typing scrolls to the cursor in the next frame, which would undo a jump made before it.
  // Reading the layout lets that happen now.
  const settle = () => dom.view.elementAtHeight(0);
  const scrollTo = (ev) => {
    if (!minimapVisible(dom)) return;
    settle();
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
    settle();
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
    } else if (tab.kind !== 'image') {
      caret = tab.pendingCaret ?? null; // restored but not shown yet
    }
    return {
      rel: tab.rel,
      view: tab.view,
      diagramStyle: tab.diagramStyle || 0,
      caret,
      scrollLine: tab.scrollLine ?? null,
      collapsedFolds: tab.pendingFolds || (tab.cmState ? foldedLines(tab.cmState) : []),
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
    themeAuto: state.settings.themeAuto,
    scrollSync: state.settings.scrollSync,
    wordWrap: state.settings.wordWrap,
    minimap: state.settings.minimap,
    indentWidth: state.settings.indentWidth,
    useTabs: state.settings.useTabs,
    searchMaxFiles: state.settings.searchMaxFiles,
    searchMaxHits: state.settings.searchMaxHits,
    autoSave: state.settings.autoSave,
    formatOnSave: state.settings.formatOnSave,
    autoFetch: state.settings.autoFetch,
    trimOnSave: state.settings.trimOnSave,
    finalNewline: state.settings.finalNewline,
    pullMode: state.settings.pullMode,
    pushOptions: state.settings.pushOptions,
    coverageReport: state.coverage.reportPath || null,
    openFiles: left.tabs.map((t) => t.rel),
    activeFile: leftActive?.rel || null,
    expandedFolders: [...state.treeExpanded].slice(0, 500),
    rightOpenFiles: right.tabs.map((t) => t.rel),
    rightActiveFile: rightActive?.rel || null,
    activeGroup: state.activeGroup,
    root: state.root,
    sessionSaved: true,
    tabLayouts: layouts,
    windowPlacement: state.windowPlacement || null,
  };
}

let savedSession = '';

async function saveSessionNow() {
  if (!state.root) return;
  try {
    const placement = await invoke('get_window_placement').catch(() => null);
    if (placement) state.windowPlacement = placement;
    const payload = serializeSettings();
    const json = JSON.stringify(payload);
    if (json === savedSession) return;
    await invoke('save_state', { windowId: state.windowId, root: state.root, state: payload });
    savedSession = json;
  } catch (err) {
    console.warn('session save failed', err);
  }
}

async function restoreSession(saved) {
  if (!saved) return;
  state.treeExpanded = new Set(saved.expandedFolders || []);
  const layouts = new Map((saved.tabLayouts || []).map((l) => [l.rel, l]));
  if (state.launchOpenRel) {
    await openFile(state.launchOpenRel);
    return;
  }
  if (saved.windowPlacement) {
    invoke('apply_window_placement', { placement: saved.windowPlacement }).catch(() => {});
  }
  const openWithLayout = async (rel, group) => {
    const layout = layouts.get(rel);
    const tab = await openFile(rel, {
      group,
      background: true,
      view: layout?.view,
      diagramStyle: layout?.diagramStyle,
      zoom: layout?.zoom,
      caret: layout?.caret,
      scrollLine: layout?.scrollLine,
      previewScroll: layout?.previewScroll,
      collapsedFolds: layout?.collapsedFolds,
    });
    if (tab && layout?.caret != null && tab.kind !== 'image' && !tab.cmState) tab.pendingCaret = layout.caret;
  };
  // Read every file at once and draw only the ones in front; the others wait until they are shown.
  const restoreGroup = async (group, rels, activeRel) => {
    await Promise.all(rels.map((rel) => openWithLayout(rel, group)));
    const g = state.groups[group];
    g.tabs.sort((a, b) => rels.indexOf(a.rel) - rels.indexOf(b.rel));
    for (const tab of g.tabs) noteOpened(tab.rel);
    const tab = g.tabs.find((t) => t.rel === activeRel) || g.tabs.at(-1);
    if (!tab) return;
    g.activeId = tab.id;
    noteOpened(tab.rel);
  };
  const rightFiles = saved.rightOpenFiles || [];
  if (rightFiles.length) state.splitOpen = true;
  await Promise.all([
    restoreGroup('left', saved.openFiles || [], saved.activeFile),
    restoreGroup('right', rightFiles, saved.rightActiveFile),
  ]);
  if (rightFiles.length) state.activeGroup = saved.activeGroup === 'right' ? 'right' : 'left';
  renderEditorGroups();
}

function applySettingsFromSaved(saved) {
  const s = state.settings;
  if (!saved) return;
  const assign = (key) => {
    if (saved[key] !== undefined && saved[key] !== null) s[key] = saved[key];
  };
  ['fontSize', 'sidebarW', 'sidebarOpen', 'sidebarTab', 'splitRatio', 'scrollSync', 'wordWrap', 'minimap', 'indentWidth', 'useTabs', 'searchMaxFiles', 'searchMaxHits', 'autoSave', 'formatOnSave', 'trimOnSave', 'finalNewline', 'autoFetch', 'pullMode', 'pushOptions'].forEach(assign);
  // The limits older versions saved without being asked.
  if (s.searchMaxFiles === 3000) s.searchMaxFiles = 100000;
  if (s.searchMaxHits === 200) s.searchMaxHits = 2000;
  if (saved.darkOverride != null) {
    state.theme = saved.darkOverride ? 'dark' : 'light';
  }
  s.themeAuto = saved.themeAuto ?? saved.darkOverride == null;
  if (s.themeAuto) state.theme = systemTheme();
}

const darkSystem = window.matchMedia('(prefers-color-scheme: dark)');
const systemTheme = () => (darkSystem.matches ? 'dark' : 'light');
darkSystem.addEventListener('change', () => {
  if (state.settings.themeAuto && document.querySelector('.sidebar')) showTheme(systemTheme());
});

// ---------------------------------------------------------------------------
// Sidebar rendering
// ---------------------------------------------------------------------------

// What tells two controls apart when a panel is drawn again.
const FOCUS_KEYS = ['action', 'click', 'rel', 'staged', 'hash', 'line', 'path', 'tab', 'mode', 'choice', 'recovery', 'id', 'number'];
const focusables = (container) => [...container.querySelectorAll('button, input, textarea, select, [tabindex="0"]')];

/** Remembers which control has focus, to find it (or the one that took its place) after a redraw. */
function captureFocus(container) {
  const active = document.activeElement;
  if (!active || !container.contains(active)) return null;
  const alike = focusables(container).filter((el) => el.dataset.click === active.dataset.click && el.dataset.action === active.dataset.action);
  return {
    container,
    id: active.id,
    keys: FOCUS_KEYS.map((key) => active.dataset[key]),
    index: alike.indexOf(active),
    start: typeof active.selectionStart === 'number' ? active.selectionStart : null,
    end: typeof active.selectionEnd === 'number' ? active.selectionEnd : null,
  };
}

function restoreFocus(info) {
  if (!info) return;
  let el = info.id && document.getElementById(info.id);
  if (!info.id) {
    if (info.keys.every((key) => key == null)) return;
    const all = focusables(info.container).filter((c) => !c.disabled);
    el = all.find((c) => FOCUS_KEYS.every((key, i) => c.dataset[key] === info.keys[i]));
    if (!el) {
      // The row is gone, for example because it was staged: go to the one that followed it.
      const alike = all.filter((c) => c.dataset.click === info.keys[1] && c.dataset.action === info.keys[0]);
      el = alike[Math.min(info.index, alike.length - 1)];
    }
  }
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
  let hints = 0;
  let info = 0;
  let total = 0;
  for (const list of state.diagnostics.values()) {
    for (const d of list) {
      total++;
      if (d.severity === 'error') errors++;
      else if (d.severity === 'warning') warnings++;
      else if (d.severity === 'hint') hints++;
      else info++;
    }
  }
  return { total, errors, warnings, hints, info };
}

const countBadge = (count) => (count ? `<span class="badge">${count > 99 ? '99+' : count}</span>` : '');

function renderSidebar() {
  const sidebar = document.getElementById('sidebar');
  if (!sidebar) return;
  const focus = captureFocus(sidebar);
  const oldScroll = sidebar.querySelector('.panel-scroll');
  const otherTab = sidebar.dataset.tab !== state.settings.sidebarTab;
  const keep = otherTab ? 0 : oldScroll?.scrollTop || 0;
  sidebar.dataset.tab = state.settings.sidebarTab;
  document.getElementById('app').classList.toggle('scm-open', state.settings.sidebarOpen && state.settings.sidebarTab === 'scm');
  const treeFocused = document.activeElement?.id === 'tree-list';
  const scmCount = state.git ? state.git.staged.length + state.git.unstaged.length + state.git.conflicts.length : 0;
  const diag = totalDiagnostics();
  const tab = state.settings.sidebarTab;
  const sideTab = (id, name, glyph, count = 0) => `
      <button class="side-tab ${tab === id ? 'active' : ''}" role="tab" aria-selected="${tab === id}" data-action="sidebar-tab" data-tab="${id}" title="${name}" aria-label="${name}${count ? `, ${count}` : ''}">${icon(glyph)}${countBadge(count)}</button>`;
  if (!document.getElementById('sidebar-panel')) {
    sidebar.innerHTML = '<div class="side-tabs" role="tablist" aria-label="Sidebar"></div><div class="panel" id="sidebar-panel"></div>';
  }
  morph(sidebar.firstElementChild, `
      ${sideTab('files', 'Files', 'files')}
      ${sideTab('search', 'Search', 'search')}
      ${sideTab('scm', 'Git', 'git', scmCount)}
      ${sideTab('problems', 'Problems', 'problems', diag.total)}`);
  const panel = document.getElementById('sidebar-panel');
  if (otherTab) panel.replaceChildren();
  if (tab === 'files') renderFilesPanel(panel);
  else if (tab === 'search') renderSearchPanel(panel);
  else if (tab === 'scm') renderScmPanel(panel);
  else renderProblemsPanel(panel);
  const scroll = sidebar.querySelector('.panel-scroll');
  if (scroll && keep) {
    scroll.scrollTop = keep;
    if (scroll.id === 'tree-list') renderTreeRows();
  }
  if (treeFocused) document.getElementById('tree-list')?.focus({ preventScroll: true });
  restoreFocus(focus);
}

function renderProblemBadge() {
  const button = document.querySelector('.side-tab[data-tab="problems"]');
  const { total } = totalDiagnostics();
  if (button) {
    button.innerHTML = icon('problems') + countBadge(total);
    button.setAttribute('aria-label', `Problems${total ? `, ${total}` : ''}`);
  }
}

function visibleTreeEntries() {
  const filter = state.treeFilter.trim().toLowerCase();
  if (filter) {
    return state.tree
      .filter((e) => !e.isDir && e.rel.toLowerCase().includes(filter))
      .map((e) => ({ ...e, depth: 0 }));
  }
  const out = [];
  let hidden = null; // entries follow their folder, so one prefix is enough
  for (const entry of state.tree) {
    if (hidden && entry.rel.startsWith(hidden)) continue;
    hidden = entry.isDir && !state.treeExpanded.has(entry.rel) ? `${entry.rel}/` : null;
    out.push(entry);
  }
  return out;
}

const TREE_ROW_HEIGHT = 24; // matches .tree-row

/** A path as people write it, with ~ for their own folder. */
function shortPath(path) {
  const { home } = state;
  return home && (path === home || path.startsWith(`${home}/`)) ? `~${path.slice(home.length)}` : path;
}

/** Shows where the open folder is, leaving out folders in the middle when there is no room. */
function fitFolderPath() {
  const el = document.querySelector('.folder-name .dir');
  if (!el) return;
  const parts = shortPath(fullPath().parent(state.root)).split(/(?=[\\/])/);
  el.textContent = parts.join('');
  for (let skip = 1; el.scrollWidth > el.clientWidth && skip < parts.length - 1; skip++) {
    el.textContent = `${parts[0]}${parts.at(-1)[0]}…${parts.slice(skip + 1).join('')}`;
  }
}

/** The menu item that shows a file, or the open folder for '', where the system keeps it. */
function revealItem(rel) {
  const place = state.isMac ? 'Finder' : state.platform === 'windows' ? 'File Explorer' : 'File Manager';
  return {
    label: `Reveal in ${place}`,
    action: () => invoke('reveal_in_file_manager', { root: state.root, rel }).catch((e) => logError(`Could not show it in ${place}`, e)),
  };
}

function folderMenuItems() {
  const recent = (state.recents.folders || []).map((f) => f.path ?? f).filter((path) => path !== state.root).slice(0, 5);
  return [
    { label: 'Copy Path', action: () => copyText(state.root) },
    revealItem(''),
    { separator: true },
    { label: 'Open Folder…', action: () => handleAction('open-folder', document.body) },
    ...recent.map((path) => ({ label: shortPath(path), action: () => openRecentFolder(path) })),
  ];
}

function filesMenuItems() {
  return [
    { label: 'New File…', action: () => promptNewFile(currentDirContext()) },
    { label: 'New Folder…', action: () => promptNewFolder(currentDirContext()) },
    { separator: true },
    { label: 'Collapse All Folders', action: collapseTree },
    { label: 'Refresh Files', action: () => refreshTree() },
  ];
}

/** Shows that a name opens a menu or a list. */
const MENU_ARROW = `<span class="menu-arrow">${icon('chevron')}</span>`;

function renderFilesPanel(panel) {
  const filtering = !!state.treeFilter.trim();
  state.treeEntries = visibleTreeEntries();
  morph(panel, `
    <div class="folder-row">
      <button class="folder-name" id="open-folder-name" data-action="folder-menu" data-menu aria-haspopup="menu" title="${escapeHtml(state.root)}" aria-label="${escapeHtml(`Open folder: ${state.root}`)}"><strong>${escapeHtml(state.projectName || state.root)}</strong>${MENU_ARROW}<span class="dir"></span></button>
      <button class="icon-btn" data-action="new-file" title="New file" aria-label="New file">${icon('plus')}</button>
      <button class="icon-btn" data-action="files-more" data-menu aria-haspopup="menu" title="More file actions" aria-label="More file actions">${icon('more')}</button>
    </div>
    <div class="panel-header">
      <input id="tree-filter" class="input grow" aria-label="Filter files" placeholder="Filter files" value="${escapeHtml(state.treeFilter)}" spellcheck="false" />
    </div>
    <div class="panel-scroll" id="tree-list" role="tree" aria-label="Files" tabindex="0" data-keep></div>
    <div class="panel-footer">
      ${state.treeTruncated ? `<span class="tree-truncated" title="Files past this limit are not in the file list, Go to File or search. Open a smaller folder to reach them.">First ${state.tree.filter((e) => !e.isDir).length} files only</span>` : ''}
      <span id="tree-shown">${filtering ? `${state.treeEntries.length} shown` : ''}</span>
    </div>
  `);
  const list = panel.querySelector('#tree-list');
  if (!wiredLists.has(list)) wireTree(list);
  renderTreeRows();
  fitFolderPath();
}

const wiredLists = new WeakSet();

function wireTree(list) {
  wiredLists.add(list);
  list.addEventListener('scroll', () => {
    // Near the top there are fewer spare rows, so arriving there always draws the first ones.
    const first = firstTreeRow(list);
    if (Math.abs(first - treeFirst) >= 8 || (first === 0 && treeFirst > 0)) renderTreeRows();
  }, { passive: true });
  new ResizeObserver(() => {
    renderTreeRows(); // a taller list has room for more rows
    fitFolderPath();
  }).observe(list);
  list.addEventListener('keydown', onTreeKeydown);
  wireTreeDrag(list);
}

function refreshTreeRows() {
  state.treeEntries = visibleTreeEntries();
  const shown = document.getElementById('tree-shown');
  if (shown) shown.textContent = state.treeFilter.trim() ? `${state.treeEntries.length} shown` : '';
  renderTreeRows();
}

/** Draws only the rows in view, so big folders stay quick. */
// Rows are drawn a little past both edges, so scrolling redraws only every few rows.
let treeFirst = 0;
const firstTreeRow = (list) => Math.max(0, Math.floor(list.scrollTop / TREE_ROW_HEIGHT) - 12);

// Keep the distinguishing suffix and extension visible when the row runs out of room.
function treeNameHtml(name) {
  const chars = Array.from(name);
  if (chars.length <= 10) return escapeHtml(name);
  const tail = chars.slice(-8).join('');
  return `<span>${escapeHtml(name.slice(0, -tail.length))}</span><span>${escapeHtml(tail)}</span>`;
}

function renderTreeRows() {
  const list = document.getElementById('tree-list');
  if (!list) return;
  const entries = state.treeEntries || [];
  const filtering = !!state.treeFilter.trim();
  if (!entries.length) {
    setHtml(list, `<div class="empty-hint">${state.treeLoading ? '' : filtering ? 'No matching files' : 'This folder is empty'}</div>`);
    return;
  }
  const first = (treeFirst = firstTreeRow(list));
  const last = Math.min(entries.length, first + Math.ceil((list.clientHeight || 800) / TREE_ROW_HEIGHT) + 30);
  const changed = new Map((state.git?.changes || []).map((c) => [c.rel, c.conflicted ? '!' : c.status[0] === '?' ? 'U' : c.status[0]]));
  const rows = entries.slice(first, last).map((entry) => {
    const open = state.treeExpanded.has(entry.rel);
    const selected = state.treeSelected === entry.rel;
    const glyph = entry.isDir
      ? `<span class="tree-chevron ${open ? 'open' : ''}">${icon('chevron')}</span>${icon(open ? 'folder-open' : 'folder', 'tint-folder')}`
      : `<span class="tree-chevron"></span>${fileIcon(entry.rel)}`;
    const git = entry.isDir ? '' : changed.get(entry.rel);
    return `<div class="tree-row ${selected ? 'selected' : ''} ${git ? `status-${git}` : ''}" ${selected ? 'id="tree-selected"' : ''} role="treeitem" aria-level="${entry.depth + 1}" aria-selected="${selected}" ${entry.isDir ? `aria-expanded="${open}"` : ''} data-click="tree-row" aria-label="${escapeHtml(entry.rel)}" title="${escapeHtml(entry.rel)}" data-rel="${escapeHtml(entry.rel)}" data-dir="${entry.isDir ? '1' : '0'}" draggable="true" style="padding-left:${4 + entry.depth * 12}px">${glyph}<span class="tree-name">${treeNameHtml(filtering ? entry.rel : entry.name)}</span>${git ? `<span class="tree-status">${git}</span>` : ''}</div>`;
  });
  setHtml(list, `<div style="height:${first * TREE_ROW_HEIGHT}px"></div>${rows.join('')}<div style="height:${(entries.length - last) * TREE_ROW_HEIGHT}px"></div>`);
  list.setAttribute('aria-activedescendant', 'tree-selected');
}

function revealTreeRow(rel) {
  const list = document.getElementById('tree-list');
  const index = (state.treeEntries || []).findIndex((e) => e.rel === rel);
  if (!list || index < 0) return;
  const top = index * TREE_ROW_HEIGHT;
  if (top < list.scrollTop) list.scrollTop = top;
  else if (top + TREE_ROW_HEIGHT > list.scrollTop + list.clientHeight) list.scrollTop = top + TREE_ROW_HEIGHT - list.clientHeight;
  renderTreeRows();
}

function onTreeKeydown(ev) {
  if (ev.key === 'ContextMenu' || (ev.key === 'F10' && ev.shiftKey)) {
    const row = document.getElementById('tree-selected');
    if (!row) return;
    ev.preventDefault();
    const { left, bottom } = row.getBoundingClientRect();
    row.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true, clientX: left + 40, clientY: bottom }));
    return;
  }
  if (ev.metaKey || ev.ctrlKey || ev.altKey) return;
  const entries = state.treeEntries || [];
  const at = entries.findIndex((e) => e.rel === state.treeSelected);
  const entry = entries[at];
  const select = (index) => {
    const next = entries[Math.min(entries.length - 1, Math.max(0, index))];
    if (!next) return;
    state.treeSelected = next.rel;
    revealTreeRow(next.rel);
  };
  const collapsed = entry && !state.treeExpanded.has(entry.rel);
  const toggle = () => {
    if (collapsed) state.treeExpanded.add(entry.rel);
    else state.treeExpanded.delete(entry.rel);
    renderSidebar();
    scheduleSessionSave();
  };
  const actions = {
    ArrowDown: () => select(at + 1),
    ArrowUp: () => select(at < 0 ? 0 : at - 1),
    Home: () => select(0),
    End: () => select(entries.length - 1),
    ArrowRight: () => entry?.isDir && (collapsed ? toggle() : select(at + 1)),
    ArrowLeft: () => {
      if (entry?.isDir && !collapsed) toggle();
      else if (entry) {
        const parent = entries.findIndex((e) => e.rel === dirname(entry.rel));
        if (parent >= 0) select(parent);
      }
    },
    Enter: () => entry && (entry.isDir ? toggle() : openFile(entry.rel)),
    ' ': () => entry && (entry.isDir ? toggle() : openFile(entry.rel, { preview: true })),
    F2: () => entry && promptRename(entry.rel),
    Delete: () => entry && confirmDelete(entry.rel),
    Backspace: () => entry && confirmDelete(entry.rel),
  };
  if (!actions[ev.key]) return;
  ev.preventDefault();
  ev.stopPropagation();
  actions[ev.key]();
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
    logError(copy ? 'Could not copy it' : 'Could not move it', err);
  }
}

function updateOpenTabsAfterMove(from, to) {
  for (const place of [...places.back, ...places.forward]) {
    if (place.rel === from || place.rel.startsWith(from + '/')) place.rel = to + place.rel.slice(from.length);
  }
  state.treeExpanded = new Set([...state.treeExpanded].map((dir) => (dir === from || dir.startsWith(`${from}/`) ? to + dir.slice(from.length) : dir)));
  for (const tab of allTabs()) {
    if (tab.rel !== from && !tab.rel.startsWith(from + '/')) continue;
    closeLspDocument(tab.rel);
    retargetTab(tab, to + tab.rel.slice(from.length));
    openLspDocument(tab);
  }
  refreshStyles();
  scheduleDraftSave();
  renderEditorGroups();
}

function scheduleWorkspaceSearch() {
  // Only the scan is delayed. Old matches must stop accepting clicks immediately.
  const s = state.search;
  if (s.activeId != null) invoke('search_cancel', { id: s.activeId }).catch(() => {});
  s.gen++;
  Object.assign(s, { activeId: null, hits: [], selected: null, summary: null, pending: false, stale: false, error: null });
  renderSearchResults();
  renderStatusBar();
  clearTimeout(scheduleWorkspaceSearch.timer);
  scheduleWorkspaceSearch.timer = setTimeout(() => runWorkspaceSearch(), 280);
}

/** Searches all files, for the text that is selected if there is any. */
function searchEverywhere() {
  const s = state.search;
  // From the search panel itself, what is typed there counts.
  const view = state.activeView === 'editor' && !document.activeElement?.closest('.sidebar') ? activeEditorView() : null;
  const range = view?.state.selection.main;
  const text = range && !range.empty && range.to - range.from <= 200 ? view.state.sliceDoc(range.from, range.to) : '';
  const wanted = text.trim() && !text.includes('\n') ? (s.regex ? text.replace(/[.*+?^${}()|[\]\\]/g, '\\$&') : text) : s.query;
  const other = wanted !== s.query;
  s.query = wanted;
  showSidebarTab('search', 'search-query');
  document.getElementById('search-query')?.select();
  if (other) runWorkspaceSearch();
}

/** Opens the next or previous search result, and starts over at the end. */
function stepSearchHit(step) {
  const { hits, selected, collapsed } = state.search;
  if (!hits.length) {
    toast('There are no search results to go through');
    return;
  }
  const at = hits.indexOf(selected);
  const index = at < 0 ? (step > 0 ? 0 : hits.length - 1) : (at + step + hits.length) % hits.length;
  if (collapsed.delete(hits[index].rel)) renderSearchResults();
  openSearchHit(index);
  document.querySelector(`.search-hit[data-index="${index}"]`)?.scrollIntoView({ block: 'nearest' });
}

let searchAgain = null;

/** Brings the results up to date after files changed, once the search panel is looked at. */
function refreshSearchResults() {
  const s = state.search;
  if (!s.query || !(s.summary || s.pending)) return;
  s.stale = true;
  clearTimeout(searchAgain);
  if (state.settings.sidebarTab !== 'search' || !state.settings.sidebarOpen) return;
  searchAgain = setTimeout(() => {
    if (s.pending) refreshSearchResults();
    else if (s.stale) runWorkspaceSearch(true);
  }, 400);
}

/** `quiet` keeps the present results on screen until the new ones are there. */
async function runWorkspaceSearch(quiet = false) {
  clearTimeout(scheduleWorkspaceSearch.timer);
  const q = state.search.query;
  if (!q) {
    if (state.search.activeId != null) {
      invoke('search_cancel', { id: state.search.activeId }).catch(() => {});
    }
    state.search.gen++;
    Object.assign(state.search, { activeId: null, cancelling: false, hits: [], summary: null, pending: false, error: null });
    renderSearchResults();
    renderStatusBar();
    return;
  }
  if (state.search.activeId != null) {
    invoke('search_cancel', { id: state.search.activeId }).catch(() => {});
  }
  const gen = ++state.search.gen;
  state.search.activeId = gen;
  state.search.stale = false;
  if (!quiet) {
    Object.assign(state.search, { pending: true, cancelling: false, error: null, progress: null });
    renderSearchResults();
    renderStatusBar();
  }
  const progress = quiet ? null : setInterval(async () => {
    const now = await invoke('search_progress', { id: gen }).catch(() => null);
    if (gen !== state.search.gen || !state.search.pending || !now) return;
    state.search.progress = now;
    renderSearchResults();
  }, 250);
  try {
    const result = await invoke('workspace_search', {
      id: gen,
      root: state.root,
      query: q,
      options: searchOptions(),
    }).finally(() => clearInterval(progress));
    if (gen !== state.search.gen) return;
    const was = state.search.selected;
    state.search.selected = was && result.hits.find((h) => h.rel === was.rel && h.line === was.line && h.start === was.start);
    state.search.hits = result.hits;
    state.search.summary = result;
    state.search.pending = false;
    state.search.cancelling = false;
    state.search.activeId = null;
    state.search.error = result.error && whyText(result.error);
  } catch (err) {
    if (gen !== state.search.gen) return;
    state.search.pending = false;
    state.search.cancelling = false;
    state.search.activeId = null;
    state.search.error = whyText(err);
  }
  const results = document.getElementById('search-results');
  const focus = results && captureFocus(results);
  renderSearchResults();
  restoreFocus(focus);
  renderStatusBar();
}

const narrowed = (s) => !!(s.include.trim() || s.exclude.trim());

function renderSearchPanel(panel) {
  const s = state.search;
  morph(panel, `
    <div class="panel-header search-form">
      <div class="field">
        <input id="search-query" class="input full" aria-label="Search" placeholder="Search in files" value="${escapeHtml(s.query)}" spellcheck="false" />
        <span class="field-actions">
          <button class="toggle ${s.matchCase ? 'active' : ''}" aria-pressed="${s.matchCase}" data-action="search-option" data-option="matchCase" title="Match case">Aa</button>
          <button class="toggle ${s.wholeWord ? 'active' : ''}" aria-pressed="${s.wholeWord}" data-action="search-option" data-option="wholeWord" title="Whole word"><u>ab</u></button>
          <button class="toggle ${s.regex ? 'active' : ''}" aria-pressed="${s.regex}" data-action="search-option" data-option="regex" title="Regular expression">.*</button>
        </span>
      </div>
      <button class="icon-btn ${s.more || narrowed(s) || s.replace ? 'active' : ''}" data-action="search-more" aria-expanded="${s.more}" title="Replace, and choose files" aria-label="Replace, and choose files">${icon('config')}</button>
      ${s.more ? `<input id="search-replace" class="input" aria-label="Replace with" placeholder="Replace with" value="${escapeHtml(s.replace)}" spellcheck="false" />
      <button class="icon-btn" data-action="replace-all" title="Replace all" aria-label="Replace all" ${!s.query ? 'disabled' : ''}>${icon('replace')}</button>
      <input id="search-include" class="input wide" aria-label="Files to include" placeholder="Only in, such as *.rs, src/**" value="${escapeHtml(s.include)}" spellcheck="false" />
      <input id="search-exclude" class="input wide" aria-label="Files to exclude" placeholder="Not in" value="${escapeHtml(s.exclude)}" spellcheck="false" />` : ''}
    </div>
    <div id="search-results" class="panel-scroll" data-keep></div>
  `);
  renderSearchResults();
  if (s.stale) refreshSearchResults();
}

function renderSearchResults() {
  const results = document.getElementById('search-results');
  if (!results) return;
  const s = state.search;
  const replaceAll = document.querySelector('[data-action="replace-all"]');
  if (replaceAll) replaceAll.disabled = !s.query;
  if (s.error) {
    results.innerHTML = `<div class="empty-hint" style="color:var(--danger)">${escapeHtml(s.error)}</div>`;
    return;
  }
  if (s.pending) {
    results.innerHTML = `<div class="search-summary"><span>${s.cancelling ? 'Cancelling…' : s.progress ? `Searching… ${s.progress[0]} of ${s.progress[1]} files, ${s.progress[2]} hits` : 'Searching…'}</span><button class="btn small" data-action="cancel-search" ${s.cancelling ? 'disabled' : ''}>Cancel</button></div>`;
    return;
  }
  if (!s.query) {
    results.innerHTML = `<div class="empty-hint">Finds text in every file of this folder.</div>`;
    return;
  }
  if (!s.summary) {
    results.replaceChildren();
    return;
  }
  const summary = s.summary;
  const matched = new Set(s.hits.map((hit) => hit.rel)).size;
  // A search that ran to its end has looked at every file with text; the others have none.
  const skipped = summary.hitsTruncated || summary.cancelled ? 0 : summary.filesTotal - summary.filesScanned;
  const looked = skipped ? `${summary.filesScanned.toLocaleString()} files searched. ${skipped.toLocaleString()} skipped: images, fonts and other files without text, and files over 8 MB.`
    : `${summary.filesScanned.toLocaleString()} of ${summary.filesTotal.toLocaleString()} files searched`;
  const count = summary.hitsTruncated ? `First ${s.hits.length} results` : s.hits.length ? counted(s.hits.length, 'result') : 'No results';
  const limited = summary.hitsTruncated || summary.filesTruncated;
  const summaryLine = `${count}${matched ? ` in ${counted(matched, 'file')}` : ''}${narrowed(s) ? ' · only some files' : ''}${summary.filesTruncated ? ' (file limit reached)' : ''}${summary.cancelled ? ' · cancelled (partial results)' : ''}`;
  const groups = new Map();
  const indexes = new Map(s.hits.map((hit, i) => [hit, i]));
  for (const hit of s.hits) {
    if (!groups.has(hit.rel)) groups.set(hit.rel, []);
    groups.get(hit.rel).push(hit);
  }
  let html = `<div class="search-summary"><span class="grow" title="${escapeHtml(looked)}">${escapeHtml(summaryLine)}</span>${limited ? '<button class="link-btn" data-action="search-limits">Limits…</button>' : ''}<button class="icon-btn" data-action="run-search" title="Search again" aria-label="Search again">${icon('refresh')}</button></div>`;
  for (const [rel, hits] of groups) {
    const open = !s.collapsed.has(rel);
    html += `<div class="search-file" role="button" tabindex="0" aria-expanded="${open}" data-click="search-file" data-rel="${escapeHtml(rel)}"><span class="tree-chevron ${open ? 'open' : ''}">${icon('chevron')}</span>${fileIcon(rel)}<span class="path">${pathHtml(rel)}</span><span class="badge">${hits.length}</span></div>`;
    if (!open) continue;
    for (const hit of hits) {
      html += `<div class="search-hit ${hit === s.selected ? 'selected' : ''}" role="button" tabindex="0" data-click="search-hit" data-index="${indexes.get(hit)}" data-rel="${escapeHtml(rel)}" title="${escapeHtml(rel)}:${hit.line}:${hit.column}">
        <div class="line-text"><span class="line-no">${hit.line}</span>${hitPreview(hit)}</div>
        ${s.replace ? `<button class="icon-btn hit-replace" data-action="replace-hit" data-index="${indexes.get(hit)}" title="Replace this match" aria-label="Replace this match">${icon('replace')}</button>` : ''}
      </div>`;
    }
  }
  results.innerHTML = html;
}

/** Keep the match visible as the sidebar shrinks by clipping the context on either side. */
function hitPreview({ lineText, start, end }) {
  let from = Math.min(start, lineText.search(/\S|$/));
  const cut = start - from > 28;
  if (cut) from = start - 27;
  if (/[\uDC00-\uDFFF]/.test(lineText[from] || '')) from++;
  return `<span class="hit-before">${cut ? '…' : ''}${escapeHtml(lineText.slice(from, start))}</span><mark>${escapeHtml(lineText.slice(start, end))}</mark><span class="hit-after">${escapeHtml(lineText.slice(end, end + 200))}</span>`;
}

/** Whether a line still reads as it did in the search. Very long lines come back cut to the match. */
function isHitLine(text, { lineText, column, start }) {
  const cut = column - 1 - start;
  return text?.startsWith(lineText, cut) && (cut > 0 || lineText.length > 400 || text.length === lineText.length);
}

async function openSearchHit(index) {
  const hit = state.search.hits[index];
  if (!hit) return;
  state.search.selected = hit;
  for (const row of document.querySelectorAll('.search-hit')) row.classList.toggle('selected', Number(row.dataset.index) === index);
  const before = activeTab();
  const tab = await openFile(hit.rel, { preview: true });
  if (!tab || state.search.selected !== hit) return;
  // The file may have changed since the search, so look for the matched line where it is now.
  const lines = tab.text.split('\n');
  const nearest = (matches) => {
    let best = -1;
    lines.forEach((line, i) => {
      if (matches(line) && (best < 0 || Math.abs(i + 1 - hit.line) < Math.abs(best + 1 - hit.line))) best = i;
    });
    return best;
  };
  const match = hit.lineText.slice(hit.start, hit.end);
  let column = hit.column - 1;
  const same = (text) => isHitLine(text, hit);
  let line = same(lines[hit.line - 1]) ? hit.line - 1 : nearest(same);
  if (line < 0) {
    line = nearest((text) => text.includes(match));
    column = line < 0 ? 0 : lines[line].indexOf(match);
  }
  revealInEditor(hit.rel, line < 0 ? hit.line : line + 1, column + 1, line < 0 ? 0 : match.length, tab === before);
  if (line < 0) toast('This match is gone: the file changed since the search');
}

function conflictRowHtml(entry) {
  const rel = escapeHtml(entry.rel);
  const button = (choice, label, title) => `<button data-action="resolve-conflict" data-rel="${rel}" data-choice="${choice}" title="${title}">${label}</button>`;
  return `
    <div class="change-row conflict" role="button" tabindex="0" data-click="conflict-row" data-rel="${rel}" title="${rel}">
      <span class="status status-U">!</span>
      <span class="rel">${pathHtml(entry.rel)}</span>
      <span class="row-actions">
        ${button('ours', 'Ours', 'Keep the current side')}${button('theirs', 'Theirs', 'Keep the incoming side')}${button('both', 'Both', 'Keep both sides, current first')}
        <button data-action="stage-file" data-rel="${rel}" title="Mark as resolved">Stage</button>
      </span>
    </div>`;
}

const PULL_MODES = { 'ff-only': 'fast-forward only', merge: 'merge', rebase: 'rebase' };

function timeAgo(ms) {
  const minutes = Math.floor((Date.now() - ms) / 60000);
  if (minutes < 1) return 'just now';
  if (minutes < 60) return `${minutes} min ago`;
  if (minutes < 60 * 24) return `${Math.floor(minutes / 60)} h ago`;
  return minutes < 60 * 48 ? 'yesterday' : `${Math.floor(minutes / 60 / 24)} days ago`;
}

/** How this branch relates to the server. */
function syncLineHtml(g) {
  if (g.hasRemote === false) return 'No remote yet';
  if (g.detached) return 'Not on a branch';
  if (g.upstreamGone) return `${escapeHtml(g.upstream)} was deleted on the server`;
  if (!g.upstream) return 'Only on this computer';
  const { ahead = 0, behind = 0 } = g;
  // Only worth a word when the names differ.
  const follows = g.upstream.slice(g.upstream.indexOf('/') + 1) === g.branch ? '' : `Follows ${g.upstream}`;
  const standing = ahead && behind ? `Also ${ahead} to push` : ahead || behind || !g.lastFetch ? '' : 'Up to date';
  const checked = g.lastFetch ? `checked <span id="fetched-ago">${timeAgo(g.lastFetch)}</span>` : 'not checked yet';
  return [escapeHtml(follows), standing, checked].filter(Boolean).join(' · ');
}

const unpublished = (g) => !!g.hasRemote && !g.detached && (!g.upstream || !!g.upstreamGone);

/** The one button for the server: what makes sense now. The menu has all of them. */
function syncButtonHtml(g) {
  if (g.hasRemote === false) return '<button class="soft-btn" data-action="add-remote">Add…</button>';
  const [action, glyph, label, title, count] = unpublished(g) ? ['push', 'up', 'Publish', 'Put this branch on the server']
    : g.behind ? ['pull', 'down', 'Pull', `Pull (${PULL_MODES[state.settings.pullMode] || 'fast-forward only'})`, g.behind]
      : g.ahead ? ['push', 'up', 'Push', 'Send your commits to the server', g.ahead]
        : ['fetch', 'refresh', '', 'Check the server for news'];
  return `<button id="git-sync" class="${label ? 'soft-btn' : 'icon-btn'}" data-action="git-${action}" title="${title}" ${label ? '' : `aria-label="${title}"`} ${state.gitBusy ? 'disabled' : ''}>${icon(glyph)}${label}${count ? ` ${count}` : ''}</button>`;
}

/** One line of a fixed height, so that nothing moves while Git talks to the server. */
function syncRowHtml(g) {
  if (state.gitRemote) {
    return `<div class="sync-row" role="status"><span class="grow">${state.gitCancelling ? 'Cancelling' : escapeHtml(state.gitBusy)}…</span>
      <button class="link-btn late" data-action="git-cancel" ${state.gitCancelling ? 'disabled' : ''}>Cancel</button><span class="spin-box"><span class="spinner"></span></span></div>`;
  }
  return `<div class="sync-row"><span class="grow sync-line" ${g.upstream ? `title="${escapeHtml(`Compared with ${g.upstream} when it was last checked`)}"` : ''}>${syncLineHtml(g)}</span>${syncButtonHtml(g)}</div>`;
}

const navRowHtml = (action, glyph, label) => `<button class="nav-row" data-action="${action}">${icon(glyph)}<span class="grow">${label}</span></button>`;

function changeRowHtml(entry, staged) {
  const shown = state.activeView === 'changes' && state.diff?.rel === entry.rel && state.diffStaged === staged;
  return `
  <div class="change-row ${shown ? 'selected' : ''}" role="button" tabindex="0" data-click="change-row" data-rel="${escapeHtml(entry.rel)}" data-staged="${staged ? '1' : '0'}" title="${escapeHtml(entry.rel)}">
    ${entry.status?.[0] === '?' ? '<span class="status status-A" title="New file">U</span>' : `<span class="status status-${escapeHtml((entry.status || 'M')[0])}">${escapeHtml((entry.status || 'M')[0])}</span>`}
    <span class="rel">${pathHtml(entry.rel)}</span>
    <span class="row-actions">
      ${staged
        ? `<button class="icon-btn" data-action="unstage-file" data-rel="${escapeHtml(entry.rel)}" title="Unstage" aria-label="Unstage ${escapeHtml(entry.rel)}">${icon('minus')}</button>`
        : `<button class="icon-btn" data-action="discard-file" data-rel="${escapeHtml(entry.rel)}" title="Discard" aria-label="Discard ${escapeHtml(entry.rel)}">${icon('discard')}</button><button class="icon-btn" data-action="stage-file" data-rel="${escapeHtml(entry.rel)}" title="Stage" aria-label="Stage ${escapeHtml(entry.rel)}">${icon('plus')}</button>`}
    </span>
  </div>`;
}

function renderScmPanel(panel) {
  const index = state.git;
  if (!state.trusted) {
    morph(panel, `<div class="empty-hint">Git is off because this folder is not trusted.<br><br><button class="btn" data-action="trust-folder">Trust Folder…</button></div>`);
    return;
  }
  if (!index || !index.isRepo) {
    morph(panel, `<div class="empty-hint">This folder is not a Git repository.<br><br>Open a repository folder to see changes, branches and history.</div>`);
    return;
  }
  const g = index;
  const op = g.operation ? g.operation : '';
  let opBanner = '';
  if (op) {
    const label = op === 'merge' ? 'Merge in progress' : op === 'cherry-pick' ? 'Cherry-pick in progress' : op === 'revert' ? 'Revert in progress' : 'Rebase in progress';
    opBanner = `<div class="operation-banner"><strong>${label}</strong><span class="grow"></span>
      <button class="btn primary" data-action="git-continue">Continue</button>
      <button class="btn danger" data-action="git-abort">Abort</button>
      ${op !== 'merge' ? '<button class="btn" data-action="git-skip" title="Leave out the current commit">Skip</button>' : ''}
      ${op.startsWith('rebase') ? `<button class="btn" data-action="show-rebase-todo">Edit todo</button>` : ''}
    </div>`;
  }
  const conflicts = g.conflicts.length
    ? `<div class="section-title">Conflicts <span class="badge">${g.conflicts.length}</span></div>${g.conflicts.map(conflictRowHtml).join('')}`
    : '';
  const staged = g.staged.length
    ? `<div class="section-title">Staged <span class="badge">${g.staged.length}</span><span class="grow"></span><button class="icon-btn" data-action="unstage-all" title="Unstage all" aria-label="Unstage all">${icon('minus')}</button></div>${g.staged.map((e) => changeRowHtml(e, true)).join('')}`
    : '';
  const unstaged = g.unstaged.length
    ? `<div class="section-title">Changes <span class="badge">${g.unstaged.length}</span><span class="grow"></span><button class="icon-btn" data-action="discard-all" title="Discard all" aria-label="Discard all">${icon('discard')}</button><button class="icon-btn" data-action="stage-all" title="Stage all" aria-label="Stage all">${icon('plus')}</button></div>${g.unstaged.map((e) => changeRowHtml(e, false)).join('')}`
    : '';
  const clean = !g.staged.length && !g.unstaged.length && !g.conflicts.length;
  // Nothing to commit, no box for it; words already written stay in sight.
  const committing = !clean || op || state.commitAmend || state.commitMessage.trim();
  morph(panel, `
    <div class="folder-row">
      <button class="folder-name" id="branch-button" data-action="pick-branch" title="Switch branch" aria-label="${escapeHtml(`Current branch: ${g.branch || 'none'}. Switch branch`)}" ${state.gitBusy ? 'disabled' : ''}><strong>${escapeHtml(g.branch || 'No branch')}</strong>${MENU_ARROW}</button>
      <button class="icon-btn" data-action="git-more" data-menu aria-haspopup="menu" title="More Git actions" aria-label="More Git actions">${icon('more')}</button>
    </div>
    ${syncRowHtml(g)}
    ${state.settings.pushOptions ? `<div class="scm-sync"><button class="link-btn grow" data-action="push-options" title="Used for every push. Click to change.">Push options: ${escapeHtml(state.settings.pushOptions)}</button><button class="link-btn" data-action="clear-push-options">Clear</button></div>` : ''}
    ${opBanner}
    <div class="panel-scroll scm-list">
      ${conflicts}${staged}${unstaged}
      ${clean ? `<div class="clean-row">${icon('check')}No changes</div>` : ''}
      <div class="nav-rows">
        ${navRowHtml('show-review', 'review', 'Review this branch')}
        ${navRowHtml('show-history', 'history', 'History')}
        ${pullsHtml()}
      </div>
    </div>
    ${committing ? `<div class="commit-box">
      <textarea id="commit-message" class="input" rows="3" aria-label="Commit message" placeholder="Commit message (${modKey('Enter')} to commit)">${escapeHtml(state.commitMessage)}</textarea>
      <div class="scm-row">
        <label class="check"><input type="checkbox" id="commit-amend" ${state.commitAmend ? 'checked' : ''}/> Amend</label>
        <span class="grow"></span>
        <button class="btn primary" data-action="git-commit" ${state.gitBusy || (!g.staged.length && !state.commitAmend) ? 'disabled' : ''}>Commit${g.staged.length ? ` ${counted(g.staged.length, 'file')}` : ''}</button>
      </div>
    </div>` : ''}
  `);
  loadPulls();
}

function renderProblemsPanel(panel) {
  const groups = [];
  for (const [rel, diags] of state.diagnostics.entries()) {
    for (const d of diags) groups.push({ rel, ...d });
  }
  groups.sort((a, b) => a.rel.localeCompare(b.rel) || (a.range?.start?.line ?? 0) - (b.range?.start?.line ?? 0));
  const { errors, warnings, hints, info } = totalDiagnostics();
  const files = Map.groupBy ? Map.groupBy(groups, (d) => d.rel) : groups.reduce((all, d) => all.set(d.rel, [...(all.get(d.rel) || []), d]), new Map());
  const about = [errors && counted(errors, 'error'), warnings && counted(warnings, 'warning'),
    info && counted(info, 'info message'), hints && counted(hints, 'hint')].filter(Boolean).join(', ');
  const row = (d) => {
    const line = (d.range?.start?.line ?? 0) + 1;
    const col = (d.range?.start?.character ?? 0) + 1;
    return `<div class="problem-row" role="button" tabindex="0" data-click="problem-row" data-rel="${escapeHtml(d.rel)}" data-line="${line}" data-col="${col}">
      <span class="sev-${escapeHtml(d.severity)}" title="${escapeHtml(d.severity)}">${icon(d.severity === 'error' ? 'error' : d.severity === 'warning' ? 'problems' : 'info')}</span>
      <div class="grow"><div class="problem-msg">${escapeHtml(d.message)}</div>
      <div class="problem-loc">Line ${line}${d.source ? ` · ${escapeHtml(d.source)}` : ''}</div></div>
    </div>`;
  };
  morph(panel, `
    ${groups.length ? `<div class="search-summary">
      <span>${about} in ${counted(files.size, 'file')}</span>
      <button class="icon-btn" data-action="clear-diagnostics" title="Clear list" aria-label="Clear list">${icon('close')}</button>
    </div>` : ''}
    <div class="panel-scroll" id="problem-list" tabindex="-1">
      ${groups.length ? '' : '<div class="empty-hint">No problems</div>'}
      ${[...files].map(([rel, list]) => {
        const open = !state.problemsClosed.has(rel);
        return `<div class="search-file" role="button" tabindex="0" aria-expanded="${open}" data-click="problem-file" data-rel="${escapeHtml(rel)}"><span class="tree-chevron ${open ? 'open' : ''}">${icon('chevron')}</span>${fileIcon(rel)}<span class="path">${pathHtml(rel)}</span><span class="badge">${list.length}</span></div>${open ? list.map(row).join('') : ''}`;
      }).join('')}
    </div>
  `);
}

// ---------------------------------------------------------------------------
// Welcome and status bar
// ---------------------------------------------------------------------------

function renderWelcome(el) {
  const recents = state.recents;
  const key = JSON.stringify(recents);
  if (el.dataset.rendered === key && el.innerHTML) return;
  el.dataset.rendered = key;
  const start = (action, glyph, label, key) => `<button class="welcome-action" data-action="${action}">${icon(glyph)}<span>${label}</span>${key ? `<kbd>${key}</kbd>` : ''}</button>`;
  el.innerHTML = `
    <h1>Tinta</h1>
    <div class="welcome-actions">
      ${start('open-folder', 'folder', 'Open folder', '')}
      ${start('open-file', 'file', 'Open file', modKey('O'))}
      ${start('new-note', 'plus', 'New note', modKey('N'))}
      ${start('new-file', 'file-plus', 'New file', modKey('Alt+N'))}
      ${start('command-palette', 'commands', 'All commands', modKey('Shift+P'))}
      ${start('show-settings', 'config', 'Settings', modKey(','))}
      ${start('show-shortcuts', 'keyboard', 'Keyboard shortcuts', '')}
    </div>
    <div class="welcome-grid">
      <div class="welcome-card">
        <h3>Recent folders</h3>
        ${recents.folders.length
          ? recents.folders.slice(0, 8).map((p) => `<div class="recent-item" role="button" tabindex="0" data-click="recent-folder" data-path="${escapeHtml(p)}"><span>${escapeHtml(fullPath().name(p))}</span><span class="path">${escapeHtml(p)}</span></div>`).join('')
          : '<div class="empty-hint">No recent folders yet.</div>'}
      </div>
      <div class="welcome-card">
        <h3>Recent files</h3>
        ${recents.files.length
          ? recents.files.slice(0, 8).map((p) => `<div class="recent-item" role="button" tabindex="0" data-click="recent-file" data-path="${escapeHtml(p)}"><span>${escapeHtml(fullPath().name(p))}</span><span class="path">${escapeHtml(p)}</span></div>`).join('')
          : '<div class="empty-hint">No recent files yet.</div>'}
      </div>
    </div>
  `;
}

let lastUse = 0;

function renderStatusBar() {
  // Drawn whenever another file comes up, so this is where its turn is noted.
  const inUse = activeTab();
  if (inUse && inUse.usedAt !== lastUse) inUse.usedAt = ++lastUse;
  const bar = document.getElementById('statusbar');
  if (!bar) return;
  const tab = activeTab();
  const git = state.git;
  const diag = totalDiagnostics();
  const cov = coverageSummary();
  const statusClass = state.status.kind === 'error' ? 'error' : '';
  let left = '';
  if (git?.isRepo) {
    const branch = escapeHtml(git.branch || 'detached');
    left += `<button class="status-item status-branch" data-action="show-changes" title="Changes on ${branch}">${icon('git')}<span>${branch}</span>${git.ahead ? ` ↑${git.ahead}` : ''}${git.behind ? ` ↓${git.behind}` : ''}</button>`;
  }
  if (state.gitRemote) {
    left += `<button class="status-item" data-action="git-cancel" title="Cancel"><span class="spinner"></span>${state.gitCancelling ? 'Cancelling…' : `${escapeHtml(state.gitBusy)}… (cancel)`}</button>`;
  } else if (state.gitBusy) {
    left += `<span class="status-item">${escapeHtml(state.gitBusy)}…</span>`;
  }
  if (state.gitError) {
    left += `<button class="status-item status-pill" data-action="show-git-error">${icon('problems')}Git error</button>`;
  }
  if (state.lastReplace.undoId) {
    left += `<button class="status-item" data-action="undo-replace" title="Undo last Replace All">${icon('discard')}Undo Replace</button>`;
  } else if (state.lastReplace.redoId) {
    left += `<button class="status-item" data-action="redo-replace" title="Redo Replace All">Redo Replace</button>`;
  }
  if (state.status.message) {
    left += `<span class="status-item status-message ${statusClass}" title="${escapeHtml(state.status.message)}">${escapeHtml(state.status.message)}</span>`;
  }
  if (cov) {
    left += `<button class="status-item" data-action="toggle-coverage-popover" title="Coverage summary">${escapeHtml(cov.label)}</button>`;
  }
  if (diag.total) {
    const notes = diag.hints + diag.info;
    const counts = diag.errors || diag.warnings ? `${icon('error')}${diag.errors} ${icon('problems')}${diag.warnings}` : '';
    left += `<button class="status-item ${diag.errors ? 'error' : diag.warnings ? 'warn' : ''}" data-action="show-problems" title="Show problems">${counts}${notes ? `${icon('info')}${notes}` : ''}</button>`;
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
      right += `<button class="status-item" id="status-cursor" data-action="goto-line" title="Go to line">${cursorLabel(state.lastCursor)}</button>`;
      right += `<button class="status-item" data-action="change-indent" title="Indentation${!tab.indent && (tab.style?.indentWidth ?? tab.style?.useTabs) != null ? ', set by .editorconfig' : ''}">${indentOf(tab).useTabs ? 'Tabs' : 'Spaces'}: ${indentOf(tab).indentWidth}</button>`;
      right += `<button class="status-item" data-action="toggle-eol" title="Line endings">${tab.eol === '\r\n' ? 'CRLF' : 'LF'}</button>`;
      right += `<span class="status-item">${escapeHtml(languageLabel(tab.rel))}</span>`;
    }
  }
  const html = `${left}<span class="status-spacer"></span>${right}`;
  if (shownHtml.get(bar) === html) return;
  shownHtml.set(bar, html);
  morph(bar, html);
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

function applyDiagnosticsForTab(tab, view) {
  if (!tab || !view) return;
  const list = state.diagnostics.get(tab.rel) || [];
  try {
    applyDiagnosticsToView(view, list, tab.rel);
  } catch (err) {
    console.warn('diagnostics failed', err);
  }
}

/** Opens a file at a one-based line and column. */
async function openAt(rel, line, col = 1, len = 0) {
  const before = activeTab();
  const tab = await openFile(rel, { preview: true });
  if (tab) await revealInEditor(rel, line, col, len, tab === before);
}

/** `remember` is off when opening the file has already noted where the cursor was. */
async function revealInEditor(rel, line, col = 1, len = 0, remember = true) {
  const tab = allTabs().find((t) => t.rel === rel);
  if (!tab) return;
  if (remember) rememberPlace();
  const group = groupOfTab(tab);
  // A preview alone has no lines to show, so bring up the source beside it.
  if (tab.view === 'preview') tab.view = 'split';
  const wasShown = groupDom[group]?.viewTabId === tab.id && groupDom[group].editorPane.clientHeight > 0;
  if (group) activateTab(group, tab.id);
  const dom = groupDom[group];
  if (!dom?.view || tab.kind === 'image') return;
  const doc = dom.view.state.doc;
  const lineInfo = doc.line(Math.min(Math.max(1, line), doc.lines));
  const from = Math.min(lineInfo.to, lineInfo.from + Math.max(0, col - 1));
  const to = Math.min(lineInfo.to, from + Math.max(0, len));
  dom.view.focus();
  revealRange(dom.view, from, to, !wasShown);
  updateCursorStatus(dom.view.state);
}

// ---------------------------------------------------------------------------
// Main view (editor / changes / history / blame / compare)
// ---------------------------------------------------------------------------

/** Marks the file in the Git panel whose changes are on screen. */
function markShownChange() {
  for (const row of document.querySelectorAll('.change-row:not(.review-file)')) {
    const { rel, staged } = row.dataset;
    row.classList.toggle('selected', state.activeView === 'changes' && state.diff?.rel === rel && state.diffStaged === (staged === '1'));
  }
}

/** What the right side of a view shows, or null when it has no name. */
function shownPage() {
  if (state.activeView === 'review') return `${state.review?.number ?? ''} ${state.review?.rel ?? ''}`;
  if (state.activeView === 'history') return `${state.history.detail?.commit.hash ?? ''} ${state.history.fileSelected ?? ''}`;
  if (state.activeView === 'changes') return `${state.diff?.rel ?? ''} ${state.diffStaged}`;
  return null;
}

function renderMainView() {
  const editorRoot = document.getElementById('editor-groups');
  const viewRoot = document.getElementById('view-root');
  if (state.activeView === 'editor') {
    editorRoot.classList.remove('strip-only');
    viewRoot.style.display = 'none';
    viewRoot.innerHTML = '';
    renderEditorGroups();
    renderStatusBar();
    markShownChange();
    return;
  }
  // The open files stay in reach above the view.
  editorRoot.classList.add('strip-only');
  renderTabStrips();
  viewRoot.style.display = 'flex';
  const focus = captureFocus(viewRoot);
  const sameView = viewRoot.dataset.view === state.activeView;
  const listAt = sameView ? viewRoot.querySelector('.git-list .panel-scroll')?.scrollTop : 0;
  viewRoot.dataset.view = state.activeView;
  // The same page drawn again stays where it is, and another one starts at the top.
  const page = shownPage();
  const pane = page != null && viewRoot.dataset.page === page ? viewRoot.querySelector('.git-detail-scroll') : null;
  const paneAt = pane && [pane.scrollLeft, pane.scrollTop];
  if (!sameView) viewRoot.replaceChildren();
  else if (!pane) viewRoot.querySelector('.git-detail')?.replaceChildren();
  if (page == null) delete viewRoot.dataset.page;
  else viewRoot.dataset.page = page;
  if (state.activeView === 'changes') renderChangesView(viewRoot);
  else if (state.activeView === 'history') renderHistoryView(viewRoot);
  else if (state.activeView === 'blame') renderBlameView(viewRoot);
  else if (state.activeView === 'compare' && state.compare) renderCompareView(viewRoot);
  else if (state.activeView === 'review' && state.review) renderReviewView(viewRoot);
  if (listAt) viewRoot.querySelector('.git-list .panel-scroll')?.scrollTo(0, listAt);
  if (paneAt) viewRoot.querySelector('.git-detail-scroll')?.scrollTo(...paneAt);
  restoreFocus(focus);
  renderStatusBar();
  markShownChange();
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
  state.history.file = null;
  state.history.fileSelected = null;
  renderMainView();
  loadHistory();
}

/** A path with the file's own name first in weight and its folder dimmed after it. */
function pathHtml(rel) {
  const dir = dirname(rel);
  return `<bdi>${escapeHtml(basename(rel))}</bdi>${dir ? ` <span class="dir">${escapeHtml(dir)}</span>` : ''}`;
}

function changesListHtml(g) {
  let html = '';
  if (g.conflicts.length) html += `<div class="section-title">Conflicts</div>${g.conflicts.map(conflictRowHtml).join('')}`;
  if (g.staged.length) html += `<div class="section-title">Staged <button class="icon-btn" data-action="unstage-all">Unstage all</button></div>${g.staged.map((e) => changeRowHtml(e, true)).join('')}`;
  if (g.unstaged.length) html += `<div class="section-title">Changes <button class="icon-btn" data-action="stage-all">Stage all</button></div>${g.unstaged.map((e) => changeRowHtml(e, false)).join('')}`;
  if (!g.staged.length && !g.unstaged.length && !g.conflicts.length) html = '<div class="empty-hint">No changes</div>';
  return html;
}

const MAX_DIFF_ROWS = 1500; // more take long to draw, and are seldom read
const wholeDiffs = new WeakSet(); // rows asked for in full
const patchRows = new Map(); // the colored rows of the patches shown last

/** The rows of a patch. `rel` is the file when the patch is about one, whose name the heading shows. */
function diffRows(patch, rel = '') {
  const key = `${rel}\n${patch}`;
  let rows = patchRows.get(key);
  if (!rows) {
    rows = parseUnifiedDiff(patch);
    if (rel) rows = rows.filter((row) => row.type !== 'file');
    colorRows(rows, rel);
  }
  patchRows.delete(key);
  patchRows.set(key, rows);
  if (patchRows.size > 12) patchRows.delete(patchRows.keys().next().value);
  return rows;
}

function diffHtml(rows, pick = null, notes = null) {
  const cut = rows.length > MAX_DIFF_ROWS * 1.25 && !wholeDiffs.has(rows);
  const shown = cut ? rows.slice(0, MAX_DIFF_ROWS) : rows;
  shownRows = rows;
  const rest = cut ? `<div class="diff-rest"><button class="btn" data-action="diff-show-all">Show ${(rows.length - MAX_DIFF_ROWS).toLocaleString()} more lines</button></div>` : '';
  return (state.diffMode === 'split'
    ? `<div class="diff-view diff-split">${rowsToSplitHtml(shown, pick, notes)}</div>`
    : `<div class="diff-view">${rowsToHtml(shown, pick, notes)}</div>`) + rest;
}

let shownRows = null;

/** Lines can be picked unless the file is new, binary or in conflict. */
function diffPicker() {
  const { rel, patch } = state.diff;
  const entry = state.git?.changes?.find((c) => c.rel === rel);
  if (!entry || entry.conflicted || (!state.diffStaged && entry.status === '??') || !patch.includes('\n@@ ')) return null;
  const actions = state.diffStaged ? [['apply-hunk', 'Unstage hunk']] : [['apply-hunk', 'Stage hunk'], ['discard-hunk', 'Discard hunk']];
  return { selected: state.diffPicked, actions };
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
  let detail = '';
  if (state.diff) {
    if (state.diff.loading) {
      detail = `<div class="empty-hint">Loading diff…</div>`;
    } else if (state.diff.error) {
      detail = `<div class="empty-hint" style="color:var(--danger)">${escapeHtml(state.diff.error)}</div>`;
    } else {
      detail = diffHtml(diffRows(state.diff.patch || '', state.diff.rel), diffPicker());
    }
  } else {
    detail = `<div class="empty-hint">Select a changed file to view its diff.</div>`;
  }
  morph(root, `
    <div class="git-workspace">
      <div class="git-header">
        <h2>${state.diff ? pathHtml(state.diff.rel) : 'Changes'}</h2>
        ${state.diff ? `<span class="note">${state.diffStaged ? 'Staged' : 'Not staged'}</span>` : ''}
        <span id="picked-bar"></span>
        <span class="grow"></span>
        ${diffModeToggle()}
        <button class="icon-btn" data-action="close-view" title="Close" aria-label="Close">${icon('close')}</button>
      </div>
      <div class="git-body">
        <div class="git-list changes-list"><div class="panel-scroll">${changesListHtml(g)}</div></div>
        <div class="git-detail">
          <div class="git-detail-scroll">${detail}</div>
        </div>
      </div>
    </div>
  `);
  renderPickedBar();
  if (!state.diff && !state.diffAutoTried) {
    const first = g.conflicts[0] || g.unstaged[0] || g.staged[0];
    if (first) {
      state.diffAutoTried = true;
      openChangeDiff(first.rel, !!g.staged.find((e) => e.rel === first.rel), true);
    }
  }
}

async function openChangeDiff(rel, staged, silent = false) {
  const again = state.diff?.rel === rel && state.diffStaged === staged;
  const scroll = again ? document.querySelector('.git-detail .git-detail-scroll')?.scrollTop || 0 : 0;
  state.diffPicked.clear();
  state.diffAnchor = null;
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
    state.diff = { rel, staged, patch: '', loading: false, error: 'Could not load this.' };
    logError('Could not load the changes', err);
  }
  renderMainView();
  const pane = document.querySelector('.git-detail .git-detail-scroll');
  if (pane && scroll) pane.scrollTop = scroll;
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

/** Side by side or in one column, for the menus of views with a diff. */
function diffModeItems() {
  const item = (mode, label) => ({ label, checked: state.diffMode === mode, action: () => { state.diffMode = mode; renderMainView(); } });
  return [item('split', 'Side by Side'), item('unified', 'Unified')];
}

function commitMenuItems(commit) {
  const { root } = state;
  return [
    ...diffModeItems(),
    { separator: true },
    { label: 'New Branch Here…', action: () => createBranch(commit.hash) },
    { separator: true },
    { label: 'Review This Commit', action: () => openReview(null, commitSide(commit)) },
    { label: 'Review Everything Since', action: () => openReview(commitSide(commit)) },
    { separator: true },
    { label: 'Cherry-pick Commit', action: () => runGitAction('Cherry-pick failed', () => invoke('git_cherry_pick', { root, hash: commit.hash })) },
    { label: 'Revert Commit', action: () => runGitAction('Revert failed', () => invoke('git_revert', { root, hash: commit.hash })) },
    { separator: true },
    { label: 'Copy Full Commit ID', action: () => copyText(commit.hash) },
    { label: 'Copy Short Commit ID', action: () => copyText(commit.short) },
  ];
}

function renderHistoryView(root) {
  const h = state.history;
  const query = h.query || '';
  const commits = h.commits || [];
  let detailHtml = '';
  if (h.selectedHash && h.detail) {
    const c = h.detail.commit;
    const files = h.detail.files || [];
    const fileChips = files
      .map((f) => `<button class="btn small ${h.fileSelected === f.rel ? 'selected' : ''}" data-click="history-file" data-rel="${escapeHtml(f.rel)}" aria-pressed="${h.fileSelected === f.rel}" title="${h.fileSelected === f.rel ? 'Show all files' : 'Show only this file'}"><span class="status-${escapeHtml((f.status || 'M')[0])}">${escapeHtml((f.status || 'M')[0])}</span> ${escapeHtml(f.rel)}</button>`)
      .join('');
    detailHtml = `
      <div class="git-header commit-head">
        <div class="commit-top">
          <h3 class="commit-subject">${escapeHtml(c.subject)}</h3>
          <button class="btn" data-action="review-commit" title="Go through this commit file by file">Review</button>
          <button class="icon-btn" data-action="commit-more" data-hash="${escapeHtml(c.hash)}" data-menu title="More actions" aria-label="More actions for this commit">${icon('more')}</button>
        </div>
        <div class="meta"><span title="${escapeHtml(c.email)}">${escapeHtml(c.author)}</span> · ${escapeHtml(formatDate(c.date))} · <button class="commit-id" data-action="copy-commit-full" data-hash="${escapeHtml(c.hash)}" title="Copy the full commit ID">${escapeHtml(c.short)}</button>${c.refs ? ` · ${escapeHtml(c.refs)}` : ''}</div>
        ${h.detail.body ? `<div class="commit-body">${commitBodyHtml(h.detail.body)}</div>` : ''}
        ${files.length ? `<div class="scm-row commit-files">${fileChips}</div>` : '<div class="meta">No files changed.</div>'}
      </div>
      <div class="git-detail-scroll">
        ${h.fileSelected ? diffHtml(diffRows(h.filePatch || '', h.fileSelected)) : diffHtml(diffRows(h.detail.patch || ''))}
      </div>
    `;
  } else if (!h.loading && !h.selectedHash) {
    detailHtml = `<div class="empty-hint">Select a commit to view its message and diff.</div>`;
  }
  morph(root, `
    <div class="git-workspace">
      <div class="git-header">
        <h2>History</h2>
        <span class="note">${escapeHtml(h.file || state.git?.branch || '')}</span>
        <span class="grow"></span>
        <button class="icon-btn" data-action="refresh-history" title="Refresh" aria-label="Refresh">${icon('refresh')}</button>
        <button class="icon-btn" data-action="close-view" title="Close" aria-label="Close">${icon('close')}</button>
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
                (c) => `<div class="list-row commit-row ${c.hash === h.selectedHash ? 'selected' : ''}" role="button" tabindex="0" data-click="history-row" data-hash="${escapeHtml(c.hash)}" title="${escapeHtml(c.subject)}">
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
  `);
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
    const rows = (b.rows ??= colorLines(b.lines.map((line) => line.code), b.rel));
    body = b.lines
      .map((line, i) => {
        const saved = !/^0+$/.test(line.hash);
        const first = line.hash !== b.lines[i - 1]?.hash; // said once for lines that came together
        const about = !first ? '' : saved
          ? `<button class="blame-meta" data-click="blame-commit" data-hash="${escapeHtml(line.hash)}" title="${escapeHtml(`${line.summary}\n${line.author} · ${formatDate(line.date)} · ${line.short}`)}"><span class="subject">${escapeHtml(line.summary)}</span><span>${escapeHtml(line.author)}</span><span>${escapeHtml(formatDate(line.date))}</span></button>`
          : '<span class="blame-meta">Not committed yet</span>';
        return `<div class="blame-row diff-line ${first ? 'first' : ''}" data-hash="${escapeHtml(line.hash)}" data-short="${escapeHtml(line.short)}">
          ${about || '<span class="blame-meta"></span>'}
          <span class="ln" data-click="blame-row" data-rel="${escapeHtml(b.rel)}" data-line="${line.line}" title="Open the file here">${line.line}</span>
          <span class="code">${codeHtml(rows[i])}</span>
        </div>`;
      })
      .join('');
  }
  root.innerHTML = `
    <div class="git-workspace">
      <div class="git-header">
        <h2>Blame</h2>
        <span class="note">${escapeHtml(b.rel)}</span>
        <span class="grow"></span>
        <button class="btn" data-action="blame-history" title="Every commit that changed this file">History</button>
        <button class="icon-btn" data-action="close-view" title="Close" aria-label="Close">${icon('close')}</button>
      </div>
      <div class="git-detail-scroll"><div class="diff-view blame-view">${body}</div></div>
    </div>
  `;
}

const WORKING_COPY = 'Working copy';

function compareSide(name, side = state.compare[name], action = 'compare-pick') {
  const about = side.commit ? `${side.commit.subject}\n${side.commit.author} · ${formatDate(side.commit.date)}\n` : '';
  const what = name === 'from' ? 'Compare from' : 'Compare to';
  return `<button class="btn compare-side" id="compare-${name}" data-action="${action}" data-side="${name}" title="${escapeHtml(`${about}Choose another version`)}" aria-label="${escapeHtml(`${what}: ${side.label}`)}" aria-haspopup="dialog">
    <span class="${side.commit ? 'commit-id' : ''}">${escapeHtml(side.label)}</span>${side.commit ? `<span class="subject">${escapeHtml(side.commit.subject)}</span>` : ''}${icon('chevron')}
  </button>`;
}

function renderCompareView(root) {
  const { rel, rows, note, older, newer } = state.compare;
  const step = (id, commit, label) => `<button class="icon-btn ${id}" id="compare-${id}" data-action="compare-step" data-step="${id}" ${commit ? '' : 'disabled'} title="${escapeHtml(commit ? `${label}: ${commit.subject}` : `${label}: none`)}" aria-label="${label}">${icon('chevron')}</button>`;
  root.innerHTML = `
    <div class="git-workspace">
      <div class="git-header compare-head">
        <h2 title="${escapeHtml(rel)}">${escapeHtml(basename(rel))}</h2>
        <div class="compare-sides">
          ${step('older', older, 'Older version')}
          ${compareSide('from')}
          ${step('newer', newer, 'Newer version')}
          <button class="icon-btn" id="compare-swap" data-action="compare-swap" title="Swap the two sides" aria-label="Swap the two sides">${icon('replace')}</button>
          ${compareSide('to')}
        </div>
        <span class="grow"></span>
        ${diffModeToggle()}
        <button class="icon-btn" data-action="close-view" title="Close" aria-label="Close">${icon('close')}</button>
      </div>
      <div class="git-detail-scroll">
        ${note ? `<div class="compare-note">${escapeHtml(note)}</div>` : ''}
        ${rows.length ? diffHtml(rows) : note ? '' : '<div class="empty-hint">No differences.</div>'}
      </div>
    </div>
  `;
}

const countsHtml = ({ added, removed }) => (added == null ? '' : `<span class="counts">${added ? `<span class="added">+${added.toLocaleString()}</span>` : ''}${removed ? `<span class="removed">−${removed.toLocaleString()}</span>` : ''}</span>`);

const STATUS_WORDS = { A: 'New', '?': 'New', D: 'Deleted', R: 'Moved', C: 'Copied', M: 'Changed', T: 'Changed' };

function reviewFileHtml(file) {
  const { rel, viewed } = state.review;
  const done = viewed.has(file.rel);
  const path = escapeHtml(file.rel);
  const letter = file.status === '?' ? 'A' : escapeHtml(file.status);
  return `<div class="change-row review-file ${file.rel === rel ? 'selected' : ''} ${done ? 'viewed' : ''}" role="button" tabindex="0" data-click="review-file" data-rel="${path}" title="${path}">
    <span class="status status-${letter}" title="${STATUS_WORDS[file.status] || ''}">${letter}</span>
    <span class="rel">${pathHtml(file.rel)}</span>
    ${pullCountHtml(file)}
    ${countsHtml(file)}
    <button class="viewed-box" role="checkbox" aria-checked="${done}" data-action="review-viewed" data-rel="${path}" title="${done ? 'Viewed' : 'Mark as viewed'}" aria-label="Viewed: ${path}"></button>
  </div>`;
}

function reviewDetailHtml(r) {
  if (r.loading && !r.pull) return '<div class="empty-hint">Loading…</div>';
  if (r.error) return `<div class="empty-hint">${escapeHtml(r.error)}</div>`;
  if (r.pull && r.rel == null) return `<div class="git-detail-scroll">${pulls.conversationHtml(pullUi(r), r.pull, r.files)}</div>`;
  const file = r.files.find((f) => f.rel === r.rel);
  if (!file) return `<div class="empty-hint">${r.from ? `Nothing has changed since ${escapeHtml(r.from.label)}.` : 'This commit changes no files.'}</div>`;
  const rows = r.patch ? diffRows(r.patch, file.rel) : [];
  const notes = r.pull ? pulls.notesFor(pullUi(r), rows, { rel: file.rel, path: pulls.repoPath(file.rel, r.pull.prefix), threads: r.pull.threads }) : null;
  const body = r.patch == null ? '<div class="empty-hint">Could not load this.</div>'
    : rows.length ? diffHtml(rows, null, notes)
      : `<div class="empty-hint">${r.space ? 'Only the spacing changed.' : 'There are no lines to show.'}</div>`;
  const path = escapeHtml(file.rel);
  return `
    <div class="git-header review-head">
      <h2 title="${path}">${pathHtml(file.rel)}</h2>
      ${countsHtml(file)}
      <span class="grow"></span>
      ${file.status === 'D' || (r.number && !state.tree.some((e) => e.rel === file.rel)) ? '' : `<button class="btn" data-action="review-open" data-rel="${path}">Open File</button>`}
      <button class="btn" id="review-viewed" data-action="review-viewed" data-rel="${path}" aria-pressed="${r.viewed.has(file.rel)}" title="Mark as viewed and go on (V)">${r.viewed.has(file.rel) ? 'Viewed' : 'Mark Viewed'}</button>
    </div>
    <div class="git-detail-scroll">${notes?.top || ''}${body}</div>`;
}

/** How to show the changes, and what is not needed all the time. */
function reviewMenuItems() {
  const { review: r } = state;
  return [
    ...(r.rel == null ? [] : [
      ...diffModeItems(),
      { separator: true },
      { label: 'Ignore Spacing', checked: !!r.space, action: () => handleAction('review-space', document.body) },
      { separator: true },
    ]),
    { label: 'Refresh', action: () => (r.number ? reloadPull(r) : reloadReview()) },
    ...(r.pull ? [{ label: 'Open on GitHub', action: () => openRenderedLink(r.pull.url) }] : []),
  ];
}

function renderReviewView(root) {
  const { review: r } = state;
  const sum = (key) => r.files.reduce((n, f) => n + (f[key] || 0), 0);
  const seen = r.files.filter((f) => r.viewed.has(f.rel)).length;
  const log = (r.whole || r).commits;
  const commit = r.from ? null : r.commits[0] || r.to.commit;
  const heading = r.number
    ? `<h2 class="subject" title="${escapeHtml(r.title)}">${escapeHtml(r.title)} <span class="note">#${r.number}</span></h2>`
    : r.from
    ? `<h2>Review</h2>
        <div class="compare-sides">
          ${compareSide('from', r.from, 'review-pick')}
          <span class="note">to</span>
          ${compareSide('to', r.to, 'review-pick')}
        </div>`
    : `${r.whole ? '<button class="btn" data-action="review-whole">All Changes</button>' : ''}<h2 class="subject" title="${escapeHtml(commit?.subject || '')}">${escapeHtml(commit?.subject || r.to.label)}</h2>`;
  const below = !r.number ? '' : `<div class="pull-about">${r.pull ? pulls.pullAbout(pullUi(r), r.pull) : r.error ? '' : 'Loading from GitHub…'}</div>`;
  const about = !r.number && commit ? `<div class="review-about">
      <div class="meta">${escapeHtml(commit.author || '')} · ${escapeHtml(formatDate(commit.date))} · ${escapeHtml(commit.short || r.to.label)}</div>
      ${r.body ? `<div class="commit-body">${commitBodyHtml(r.body)}</div>` : ''}
    </div>` : '';
  const oneRow = (hash, label, meta, on) => `<div class="list-row review-commit ${on ? 'selected' : ''}" role="button" tabindex="0" data-click="review-one" data-hash="${escapeHtml(hash)}" title="${escapeHtml(label)}"><div class="subject">${escapeHtml(label)}</div>${meta ? `<div class="meta">${escapeHtml(meta)}</div>` : ''}</div>`;
  const commits = (r.from || r.whole) && log.length ? `
      <div class="section-title">Commits <span class="note">${log.length === 200 ? '200+' : log.length}</span></div>
      ${r.whole ? oneRow('', 'All changes together', '', false) : ''}
      ${log.map((c) => oneRow(c.hash, c.subject, `${c.short} · ${c.author} · ${formatDate(c.date)}`, !r.from && c.hash === r.to.rev)).join('')}` : '';
  morph(root, `
    <div class="git-workspace review-workspace">
      <div class="git-header compare-head review-top">
        ${r.number ? `<div class="grow pull-head">${heading}${below}</div>` : `${heading}<span class="grow"></span>`}
        ${r.space ? '<span class="note">Spacing ignored</span>' : ''}
        ${r.number ? pullButtonsHtml(r) : ''}
        <button class="icon-btn" id="review-more" data-action="review-more" data-menu aria-haspopup="menu" title="View and more" aria-label="View and more">${icon('more')}</button>
        <button class="icon-btn" data-action="close-view" title="Close" aria-label="Close">${icon('close')}</button>
      </div>
      ${about}
      <div class="git-body">
        <div class="git-list"><div class="panel-scroll">
          ${r.number ? `<div class="list-row review-talk ${r.rel == null ? 'selected' : ''}" role="button" tabindex="0" data-click="review-talk">${icon('comment')} Conversation</div>` : ''}
          ${r.files.length ? `<div class="section-title">${counted(r.files.length, 'file')} ${countsHtml({ added: sum('added'), removed: sum('removed') })}<span class="grow"></span><span class="note">${seen} viewed</span></div>` : ''}
          ${r.files.map(reviewFileHtml).join('')}
          ${commits}
        </div></div>
        <div class="git-detail">${reviewDetailHtml(r)}</div>
      </div>
    </div>
  `);
}

/** Reads Git status and redraws only when it changed, so the poll never disturbs the sidebar. */
async function refreshGit(load = null, draw = true) {
  const { root } = state;
  let changed = false;
  try {
    const status = await (load || invoke('git_status', { root }));
    if (root !== state.root) return;
    changed = JSON.stringify(status) !== JSON.stringify(state.git);
    state.git = status;
  } catch (err) {
    console.warn('git status failed', err);
  }
  if (!changed) return;
  if (state.activeView === 'review' && !state.gitBusy && !state.review.to.rev) reloadReview();
  loadGitBases();
  if (!draw) return;
  renderSidebar();
  applyDomSettings();
  renderStatusBar();
}

let changeTimer = null;

/** Compares with the staged version, so the markers show what is not staged yet. */
async function loadGitBase(tab) {
  if (!tab || tab.kind === 'image') return;
  const { root } = state;
  const { rel } = tab;
  const text = state.git?.isRepo ? await invoke('git_file_at_rev', { root, rev: '', rel }).catch(() => null) : null;
  if (root !== state.root || tab.rel !== rel || !findTab(tab.id)) return;
  tab.gitBase = text == null ? null : toEditorText(text);
  showChangeMarkers(tab);
}

function loadGitBases() {
  for (const group of ['left', 'right']) loadGitBase(activeTab(group));
}

function changesOf(tab) {
  if (tab.gitBase == null || tab.gitBase.length + tab.text.length > 4_000_000) return [];
  return lineChanges(tab.gitBase, tab.text);
}

function showChangeMarkers(tab) {
  if (!tab?.cmState) return;
  const blocks = changesOf(tab);
  if (!blocks.length && !tab.marked) return;
  tab.marked = blocks.length > 0;
  updateTab(tab, { effects: changeEffects(tab.cmState.doc, blocks) });
}

function scheduleChangeMarkers() {
  clearTimeout(changeTimer);
  changeTimer = setTimeout(() => {
    for (const group of ['left', 'right']) showChangeMarkers(activeTab(group));
  }, 200);
}

/** Moves to the next or previous block of lines that differ from Git, or changed block of a diff. */
function goToChange(step) {
  if (state.activeView !== 'editor') {
    goToDiffChange(step);
    return;
  }
  const tab = activeTab();
  const blocks = tab?.cmState ? changesOf(tab) : [];
  if (!blocks.length) {
    toast('No changes in this file');
    return;
  }
  const line = state.lastCursor.line - 1;
  const last = tab.cmState.doc.lines - 1;
  const starts = blocks.map((b) => Math.min(b.from, last));
  const next = step > 0 ? starts.find((n) => n > line) ?? starts[0] : starts.findLast((n) => n < line) ?? starts.at(-1);
  revealInEditor(tab.rel, next + 1);
}

async function refreshGitAndView() {
  await refreshGit();
  if (state.activeView === 'changes') renderMainView();
}

let retryGit = null;

const GIT_PROGRESS = {
  'Fetch failed': 'Fetching', 'Pull failed': 'Pulling', 'Push failed': 'Pushing', 'Commit failed': 'Committing',
  'Checkout failed': 'Switching branch', 'Merge failed': 'Merging', 'Rebase failed': 'Rebasing',
  'Interactive rebase failed': 'Rebasing', 'Stage failed': 'Staging', 'Unstage failed': 'Unstaging', 'Stash failed': 'Stashing',
};

let gitRun = Promise.resolve();
// Pressed for one file after another, faster than Git takes for each.
const GIT_IN_TURN = new Set(['Stage failed', 'Unstage failed']);

/**
 * Runs one Git command. Everything it may have changed is read again before anything is drawn, so
 * the window goes from "Pushing…" to the result in one step.
 */
async function runGitAction(context, fn, options = {}) {
  while (state.gitBusy && !state.gitRemote && GIT_IN_TURN.has(context)) await gitRun;
  if (state.gitBusy) {
    toast('Git is still working. Try again when it is done.', 'error');
    return null;
  }
  state.gitBusy = GIT_PROGRESS[context] || 'Working';
  state.gitRemote = options.remote || null;
  state.gitCancelling = false;
  state.status = { message: '', kind: 'info' };
  retryGit = null;
  const drawBusy = () => {
    renderSidebar();
    renderStatusBar();
  };
  // What is done in a blink needs no announcement.
  const soon = options.remote ? drawBusy() : setTimeout(drawBusy, 200);
  let finished;
  gitRun = new Promise((resolve) => { finished = resolve; });
  let result = null;
  let failure = null;
  try {
    if (options.remote) await stopAutoFetch();
    result = await fn();
  } catch (err) {
    failure = err;
  }
  try {
    await Promise.all([refreshGit(null, false), checkDisk(), options.keepTree ? null : refreshTree(false)]);
    loadGitBases();
    refreshStyles();
  } catch (err) {
    console.warn('refresh after a Git command failed', err);
  }
  clearTimeout(soon);
  state.gitBusy = null;
  state.gitRemote = null;
  finished();
  if (failure?.cancelled) setStatus(context.replace(/ failed$/, ' cancelled'));
  else if (failure) {
    retryGit = options.retry || (() => runGitAction(context, fn, options));
    logError(context, failure);
  } else setStatus(result?.output ? result.output.split('\n')[0].slice(0, 160) : `${context.replace(/ failed$/i, '')} done`);
  applyDomSettings();
  renderSidebar();
  renderStatusBar();
  if (options.remote) loadPulls(true, true);
  await refreshGitViews();
  return failure ? null : result;
}

/** Brings the view that is open in line with what Git says now. */
async function refreshGitViews() {
  if (state.activeView === 'changes' && state.diff) {
    const { rel } = state.diff;
    const still = state.git?.changes?.find((c) => c.rel === rel && (state.diffStaged ? c.staged : c.unstaged));
    const other = state.git?.changes?.find((c) => c.rel === rel && !c.conflicted);
    if (still) await openChangeDiff(rel, state.diffStaged, true);
    else if (other) await openChangeDiff(rel, other.staged, true);
    else state.diff = null;
  }
  if (state.activeView === 'history') loadHistory();
  else if (state.activeView === 'review') reloadReview();
  else if (state.activeView !== 'editor') renderMainView();
}

/** Staging marks a conflict as resolved, so make sure the markers are really gone. */
async function stageFile(rel) {
  if (state.git?.conflicts.some((c) => c.rel === rel)) {
    const tab = allTabs().find((t) => t.rel === rel);
    if (tab && isDirty(tab) && !(await confirmDirty({ title: `Save ${tab.name} before staging it?`, only: [tab] }))) return;
    const file = await invoke('read_text_file', { root: state.root, rel }).catch(() => null);
    if (file && hasConflictMarkers(toEditorText(file.text))) {
      const answer = await ask({
        title: 'Conflict markers remain',
        message: `${rel} still contains conflict markers. Mark it as resolved anyway?`,
        buttons: [{ label: 'Cancel', value: null }, { label: 'Stage anyway', kind: 'danger', value: 'stage' }],
      });
      if (!answer) return;
    }
  }
  await runGitAction('Stage failed', () => invoke('git_stage', { root: state.root, rels: [rel] }), { keepTree: true });
}

async function resolveConflict(rel, choice) {
  const tab = allTabs().find((t) => t.rel === rel);
  if (tab && isDirty(tab)) {
    toast(`Save or undo your changes to ${tab.name} first`, 'error');
    return;
  }
  await runGitAction('Resolve failed', () => invoke('git_resolve_conflict', { root: state.root, rel, choice }));
}

/** Discards every unstaged change. New files go to the Trash. */
async function discardAll() {
  const files = state.git?.unstaged || [];
  if (!files.length) return;
  const answer = await ask({
    title: 'Discard all changes?',
    message: `Discard unstaged changes in ${files.length} file${files.length === 1 ? '' : 's'}? Edits to tracked files cannot be brought back. New files move to the Trash.`,
    buttons: [{ label: 'Cancel', value: null }, { label: 'Discard All', kind: 'danger', value: 'discard' }],
  });
  if (answer) await runGitAction('Discard failed', () => invoke('git_discard_all', { root: state.root }));
}

/** Stages, unstages or discards one hunk, or the lines picked in the diff. */
async function applyDiffLines(discard, hunk = null) {
  const { diff } = state;
  if (!diff?.patch) return;
  let lines = [...state.diffPicked];
  if (hunk != null) {
    lines = [];
    const all = diff.patch.split('\n');
    for (const row of parseUnifiedDiff(diff.patch)) {
      if (row.line > hunk && row.type === 'hunk') break;
      if (row.line > hunk && (row.type === 'add' || row.type === 'del') && all[row.line]) lines.push(row.line);
    }
  }
  if (!lines.length) return;
  if (discard) {
    const answer = await ask({
      title: 'Discard lines?',
      message: `Discard ${lines.length} changed line${lines.length === 1 ? '' : 's'} in ${diff.rel}? This cannot be undone.`,
      buttons: [{ label: 'Cancel', value: null }, { label: 'Discard', kind: 'danger', value: 'discard' }],
    });
    if (!answer) return;
  }
  state.diffPicked.clear();
  const { rel, staged, patch } = diff;
  const context = discard ? 'Discard failed' : staged ? 'Unstage failed' : 'Stage failed';
  await runGitAction(context, () => invoke('git_apply_lines', { root: state.root, rel, staged, discard, lines, patch }), { keepTree: true });
}

function toggleDiffLine(el, extend) {
  const line = Number(el.dataset.patchLine);
  const on = !state.diffPicked.has(line);
  const from = extend && state.diffAnchor != null ? state.diffAnchor : line;
  for (const row of document.querySelectorAll('#view-root [data-patch-line]')) {
    const n = Number(row.dataset.patchLine);
    if (n < Math.min(from, line) || n > Math.max(from, line)) continue;
    if (on) state.diffPicked.add(n);
    else state.diffPicked.delete(n);
    row.classList.toggle('picked', on);
    row.setAttribute('aria-checked', String(on));
  }
  state.diffAnchor = line;
  renderPickedBar();
}

function renderPickedBar() {
  const bar = document.getElementById('picked-bar');
  if (!bar || !state.diff) return;
  const n = state.diffPicked.size;
  const lines = `${n} line${n === 1 ? '' : 's'}`;
  bar.innerHTML = !n ? '' : state.diffStaged
    ? `<button class="btn" data-action="apply-picked">Unstage ${lines}</button>`
    : `<button class="btn" data-action="apply-picked">Stage ${lines}</button><button class="btn danger" data-action="discard-picked">Discard ${lines}</button>`;
}

async function unstageFile(rel) {
  await runGitAction('Unstage failed', () => invoke('git_unstage', { root: state.root, rels: [rel] }), { keepTree: true });
}
async function stageAll() {
  // Conflicts stay out: staging one marks it as resolved.
  const rels = (state.git?.unstaged || []).map((c) => c.rel);
  if (!rels.length) return;
  await runGitAction('Stage failed', () => invoke('git_stage', { root: state.root, rels }), { keepTree: true });
}
async function unstageAll() {
  const rels = (state.git?.staged || []).map((c) => c.rel);
  if (!rels.length) return;
  await runGitAction('Unstage failed', () => invoke('git_unstage', { root: state.root, rels }), { keepTree: true });
}
async function discardFile(rel) {
  const untracked = state.git?.unstaged.some((c) => c.rel === rel && c.status === '??');
  showModal({
    title: 'Discard changes?',
    message: untracked ? `${rel} is new. Move it to the Trash?` : `Discard working tree changes to ${rel}? This cannot be undone.`,
    buttons: [
      { label: 'Cancel', kind: 'secondary', action: () => closeModal() },
      { label: 'Discard', kind: 'danger', action: () => { closeModal(); runGitAction('Discard failed', () => invoke('git_discard', { root: state.root, rel })); } },
    ],
  });
}
async function commitChanges() {
  const message = state.commitMessage.trim();
  if (!message && !state.commitAmend) {
    toast('Enter a commit message first', 'error');
    return;
  }
  const result = await runGitAction('Commit failed', () => invoke('git_commit', { root: state.root, message, amend: state.commitAmend }), { keepTree: true });
  if (result) {
    state.commitMessage = '';
    state.commitAmend = false;
    renderSidebar();
    toast('Committed');
  }
}
async function setAmend(on) {
  state.commitAmend = on;
  if (on && !state.commitMessage.trim()) {
    const message = await invoke('git_head_message', { root: state.root }).catch(() => null);
    if (state.commitAmend && !state.commitMessage.trim()) state.commitMessage = state.amendPrefill = message || '';
  } else if (!on && state.commitMessage === state.amendPrefill) {
    state.commitMessage = '';
  }
  renderSidebar();
}

function pickBranch(title, branches, action) {
  if (!branches.length) {
    toast('No other branches');
    return;
  }
  openPalette('branches', branches.map((name) => ({ label: name, action: () => action(name) })), title);
}

const otherBranches = () => (state.git?.branches || []).filter((b) => !b.current).map((b) => b.name);

/**
 * A list to find a branch, tag or commit in. `commits` adds those that changed one file, or 'all'.
 * What is typed works too, for the likes of HEAD~3. `working` offers the file on disk, and `chosen` is
 * the ID or name to start on.
 */
const HISTORY_LIMIT = 500;

async function pickRevision(title, { commits = null, current = false, working = false, chosen = null }, action) {
  const { root } = state;
  if (!state.git?.isRepo) {
    toast('This folder has no Git repository');
    return;
  }
  const history = !commits ? []
    : commits === 'all' ? invoke('git_history', { root, query: null, skip: 0, limit: 100 }).then((h) => h.commits)
      : invoke('git_file_history', { root, rel: commits, limit: HISTORY_LIMIT });
  const [log, remotes, tags] = await Promise.all([
    history,
    invoke('git_remote_branches', { root }),
    invoke('git_tags', { root }),
  ].map((load) => Promise.resolve(load).catch(() => [])));
  if (root !== state.root) return;
  const early = 6;
  const older = log.length > early ? ' · type to find older ones' : '';
  const named = (group, hint) => (name) => ({ group, label: name, hint, path: name, rev: name, action: () => action(name, name) });
  const branches = (state.git?.branches || []).filter((b) => current || !b.current);
  openPalette('revisions', [
    ...(working ? [{ label: WORKING_COPY, hint: 'the file as it is saved now', path: WORKING_COPY, action: () => action(null) }] : []),
    ...log.map((c, i) => ({
      group: (commits === 'all' ? 'Latest commits' : 'Commits that changed this file') + older,
      early: i < early,
      label: c.subject,
      detail: `${c.short} · ${c.author}`,
      hint: formatDate(c.date),
      path: `${c.subject} ${c.hash} ${c.author} ${formatDate(c.date)}`,
      rev: c.hash,
      action: () => action(c.hash, c.short, c),
    })),
    ...branches.map((b) => named('Branches', b.current ? 'current branch' : 'branch')(b.name)),
    ...remotes.map(named('Branches', 'on the server')),
    ...tags.map(named('Tags', 'tag')),
  ], title);
  state.palette.typed = (rev) => ({ label: `Use “${rev}”`, hint: 'branch, tag or commit', action: () => action(rev, rev) });
  const at = chosen ? state.palette.rows.findIndex((row) => row.rev === chosen) : -1;
  if (at > 0) {
    state.palette.selected = at;
    updatePaletteList();
  }
}

async function checkoutRemoteBranch() {
  const names = await invoke('git_remote_branches', { root: state.root }).catch(() => []);
  pickBranch('Check out a remote branch…', names, (branch) =>
    runGitAction('Checkout failed', () => invoke('git_checkout_remote', { root: state.root, branch })));
}

function renameBranch() {
  const from = state.git?.branch;
  if (!from) return;
  openPrompt({
    title: 'Rename branch',
    value: from,
    onOk: async (value) => {
      const to = value.trim();
      if (to && to !== from) await runGitAction('Rename branch failed', () => invoke('git_rename_branch', { root: state.root, from, to }), { keepTree: true });
    },
  });
}

function deleteBranch() {
  pickBranch('Delete a branch…', otherBranches(), async (name) => {
    const remove = (force) => invoke('git_delete_branch', { root: state.root, name, force });
    try {
      await remove(false);
    } catch (err) {
      if (!/not fully merged/.test(err?.stderr || '')) {
        logError('Delete branch failed', err);
        return;
      }
      const answer = await ask({
        title: 'Delete unmerged branch?',
        message: `${name} has commits that are not merged. Deleting it can lose them.`,
        buttons: [{ label: 'Cancel', value: null }, { label: 'Delete', kind: 'danger', value: 'delete' }],
      });
      if (!answer) return;
      try {
        await remove(true);
      } catch (e) {
        logError('Delete branch failed', e);
        return;
      }
    }
    setStatus(`Deleted branch ${name}`);
    await refreshGit();
  });
}

function promptInteractiveRebase() {
  pickRevision('Rework the commits after…', { commits: 'all' }, async (onto) => {
    if (await runGitAction('Interactive rebase failed', () => invoke('git_rebase_interactive', { root: state.root, onto }))) showRebaseTodo();
  });
}

function promptPushOptions() {
  openPrompt({
    title: 'Push with options',
    message: 'Server push options, separated by spaces. They are used for every push until cleared.',
    value: state.settings.pushOptions,
    placeholder: 'ci.skip',
    onOk: async (value) => {
      state.settings.pushOptions = value.trim();
      scheduleSessionSave();
      pushGit();
    },
  });
}

/** The menu of the Git panel. Starting and fetching branches is in the list of branches, and how to pull and push in Settings. */
function gitMoreItems() {
  const { git } = state;
  return [
    { label: 'Fetch', action: () => fetchGit() },
    { label: 'Pull', action: () => pullGit() },
    { label: git.upstream && !git.upstreamGone ? 'Push' : 'Publish', action: () => pushGit() },
    { separator: true },
    { label: 'Who Changed Each Line', action: () => loadBlame() },
    { label: 'Amend Last Commit…', action: amendLast },
    { separator: true },
    { label: 'Rename Branch…', action: renameBranch },
    { label: 'Delete Branch…', action: deleteBranch },
    { label: 'Merge Branch…', action: promptMergeBranch },
    { label: 'Rebase onto Branch…', action: promptRebaseBranch },
    { label: 'Interactive Rebase…', action: promptInteractiveRebase },
    { separator: true },
    { label: 'Stash Changes…', action: promptStash },
    { label: 'Stashes…', action: showStashes },
    { separator: true },
    { label: 'Force Push…', action: forcePush },
    { label: 'Discard All Changes…', danger: true, action: discardAll },
  ];
}

async function amendLast() {
  if (!state.git?.isRepo) return;
  showSidebarTab('scm');
  await setAmend(true);
  document.getElementById('commit-message')?.focus();
}

/** Switches to another branch, or starts one with the name that was typed. */
function pickCurrentBranch() {
  const names = otherBranches();
  openPalette('branches', [
    ...names.map((name) => ({ label: name, action: () => checkoutBranch(name) })),
    { group: 'More', label: 'New Branch…', action: () => createBranch() },
    { group: 'More', label: 'Check Out Remote Branch…', action: checkoutRemoteBranch },
  ], 'Switch to a branch, or type a new name…');
  state.palette.typed = (text) => (names.includes(text) || text === state.git?.branch ? null
    : { label: `New branch “${branchName(text)}”…`, action: () => createBranch('', text) });
}

/** The other Git commands of the command list. */
function gitCommandItems() {
  return [
    { label: 'New Branch…', action: () => createBranch() },
    { label: 'Check Out Remote Branch…', action: checkoutRemoteBranch },
    { label: 'Rename Branch…', action: renameBranch },
    { label: 'Delete Branch…', action: deleteBranch },
    { label: 'Merge Branch…', action: promptMergeBranch },
    { label: 'Rebase onto Branch…', action: promptRebaseBranch },
    { label: 'Interactive Rebase…', action: promptInteractiveRebase },
    { label: 'Stash Changes…', action: promptStash },
    { label: 'Stashes…', action: showStashes },
    ...Object.entries(PULL_MODES).map(([mode, name]) => ({
      label: `Pull: ${name}`,
      checked: state.settings.pullMode === mode,
      action: () => {
        state.settings.pullMode = mode;
        renderSidebar();
        scheduleSessionSave();
      },
    })),
    { label: 'Push with Options…', action: promptPushOptions },
    { label: 'Force Push…', action: forcePush },
    { label: 'Discard All Changes…', danger: true, action: discardAll },
  ];
}

async function checkoutBranch(branch) {
  if (!branch || branch === state.git?.branch) return;
  await runGitAction('Checkout failed', () => invoke('git_checkout', { root: state.root, branch }));
}
/** Asks for a new branch, starting from `from` (the current commit unless given). */
async function createBranch(from = '', name = '') {
  if (!state.git?.isRepo) {
    toast('This folder is not a Git repository');
    return;
  }
  const root = state.root;
  const remotes = from ? [] : await invoke('git_remote_branches', { root }).catch(() => []);
  if (root !== state.root) return;
  const { git } = state;
  const existing = (git.branches || []).map((b) => b.name);
  const here = git.branch ? `${git.branch} (current)` : 'Current commit';
  const option = (value, label) => `<option value="${escapeHtml(value)}">${escapeHtml(label)}</option>`;
  const group = (label, names) => (names.length ? `<optgroup label="${label}">${names.map((n) => option(n, n)).join('')}</optgroup>` : '');
  openPrompt({
    title: 'New branch',
    value: name,
    placeholder: 'feature/my-change',
    okLabel: 'Create Branch',
    fields: { from, switch: true },
    check: (value) => {
      const name = branchName(value);
      const problem = branchNameProblem(name, existing);
      return { problem, note: !problem && name !== value.trim() ? `Will be named ${name}` : '', ready: !!name && !problem };
    },
    bodyHtml: `<label class="prompt-field">Start from
        <select class="input" data-prompt-field="from">${from ? option(from, `Commit ${from.slice(0, 8)}`) : `${option('', here)}${group('Local branches', otherBranches())}${group('Remote branches', remotes)}`}</select>
      </label>
      <label class="prompt-check"><input type="checkbox" data-prompt-field="switch" checked /> Switch to the new branch</label>`,
    onOk: async (value, fields) => {
      const name = branchName(value);
      const done = await runGitAction(
        'Create branch failed',
        () => invoke('git_create_branch', { root, name, from: fields.from || null, switch: fields.switch }),
        { keepTree: !fields.switch || !fields.from },
      );
      if (done) toast(fields.switch ? `Switched to new branch ${name}` : `Created branch ${name}`);
    },
  });
}
/** Puts all changes aside, to bring back later. */
async function promptStash() {
  if (!state.git?.isRepo) {
    toast('This folder is not a Git repository');
    return;
  }
  if (!(await confirmDirty({ title: 'Save before stashing?' }))) return;
  await refreshGit();
  const { root } = state;
  if (!state.git?.changes.length) {
    toast('No changes to stash');
    return;
  }
  openPrompt({
    title: 'Stash changes',
    message: 'Puts your changes aside and goes back to the last commit. Bring them back from More Git actions → Stashes.',
    placeholder: 'Description (optional)',
    okLabel: 'Stash',
    fields: { untracked: true },
    bodyHtml: '<label class="prompt-check"><input type="checkbox" data-prompt-field="untracked" checked /> Include new files</label>',
    onOk: async (message, { untracked }) => {
      const before = (await invoke('git_stash_list', { root })).length;
      if (!(await runGitAction('Stash failed', () => invoke('git_stash', { root, message, untracked })))) return;
      const after = (await invoke('git_stash_list', { root })).length;
      toast(after > before ? 'Changes stashed' : 'Nothing was stashed: there are only new files');
    },
  });
}

async function showStashes() {
  const { root } = state;
  const stashes = state.git?.isRepo ? await invoke('git_stash_list', { root }) : [];
  if (!stashes.length) {
    toast('No stashes');
    return;
  }
  openPalette('stashes', stashes.map((stash) => ({
    label: stash.message,
    detail: formatDate(stash.date),
    action: () => openStash(root, stash),
  })), 'Choose a stash…');
}

async function openStash(root, { hash, message }) {
  const files = await invoke('git_stash_files', { root, hash }).catch(() => []);
  const listed = files.slice(0, 8).join(', ');
  const answer = await ask({
    title: message,
    message: `${files.length} file${files.length === 1 ? '' : 's'}: ${listed}${files.length > 8 ? ` and ${files.length - 8} more` : ''}`,
    buttons: [
      { label: 'Cancel', value: null },
      { label: 'Delete…', kind: 'danger', value: 'drop' },
      { label: 'Bring Back and Keep', value: 'apply' },
      { label: 'Bring Back', kind: 'primary', value: 'pop' },
    ],
  });
  if (answer === 'drop') {
    const sure = await ask({
      title: 'Delete stash?',
      message: `The changes in “${message}” will be lost.`,
      buttons: [{ label: 'Cancel', value: null }, { label: 'Delete', kind: 'danger', value: 'delete' }],
    });
    if (sure) await runGitAction('Could not delete the stash', () => invoke('git_stash_drop', { root, hash }), { keepTree: true });
  } else if (answer && (await confirmDirty({ title: 'Save before bringing back the stash?' }))) {
    const done = await runGitAction('Could not bring back the stash', () => invoke('git_stash_restore', { root, hash, remove: answer === 'pop' }));
    if (done) toast('Changes brought back');
  }
}

function promptMergeBranch() {
  pickRevision(`Merge into ${state.git?.branch || 'the current branch'}…`, {}, (branch) =>
    runGitAction('Merge failed', () => invoke('git_merge', { root: state.root, branch })));
}

function promptRebaseBranch() {
  pickRevision(`Rebase ${state.git?.branch || 'the current branch'} onto…`, {}, (onto) =>
    runGitAction('Rebase failed', () => invoke('git_rebase', { root: state.root, onto })));
}

function fetchGit() {
  if (needsRemote(fetchGit)) return;
  const { root } = state;
  runGitAction('Fetch failed', () => invoke('git_fetch', { root }), { keepTree: true, remote: 'fetch' });
}

let lastPull = {};

/** Pulls; `thenPush` pushes as well when that worked. */
async function pullGit({ mode = state.settings.pullMode, autostash = false, thenPush = false } = {}) {
  if (needsRemote(() => pullGit({ mode, autostash, thenPush }))) return;
  const { root } = state;
  if (!state.gitBusy) lastPull = { mode, thenPush };
  const done = await runGitAction('Pull failed', () => invoke('git_pull', { root, mode, autostash }), {
    remote: 'pull',
    retry: () => pullGit({ mode, autostash, thenPush }),
  });
  if (!done) return;
  if (/conflict/.test(done.output || '')) toast(done.output, 'error', 12000);
  if (thenPush && root === state.root) pushGit();
}

/** `how`: 'publish' under the branch's own name, 'upstream' to the branch it follows, or 'force'. */
function pushGit(how = null, expect = null) {
  if (needsRemote(() => pushGit(how, expect))) return;
  const { root } = state;
  const options = state.settings.pushOptions.split(/\s+/).filter(Boolean);
  runGitAction('Push failed', () => invoke('git_push', { root, options, how, expect }), { keepTree: true, remote: 'push' });
}

/** Asks for a remote first when there is none, and then goes on with `next`. */
function needsRemote(next) {
  if (!state.git?.isRepo || state.git.hasRemote !== false) return false;
  promptAddRemote(next);
  return true;
}

function promptAddRemote(next = null) {
  const { root } = state;
  openPrompt({
    title: 'Add a remote',
    message: 'This repository is only on this computer. Enter the address of an empty repository on your Git server.',
    placeholder: 'git@github.com:me/project.git',
    okLabel: 'Add Remote',
    onOk: async (url) => {
      if (!url.trim()) return;
      const done = await runGitAction('Add remote failed', () => invoke('git_add_remote', { root, url: url.trim() }), { keepTree: true });
      if (done && root === state.root) next?.();
    },
  });
}

async function forcePush() {
  const { root } = state;
  let preview;
  try {
    preview = await invoke('git_force_push_preview', { root });
  } catch (err) {
    logError('Force push failed', err);
    return;
  }
  if (root !== state.root) return;
  const { upstream, lost, lostCount, expect } = preview;
  if (!lostCount) {
    pushGit();
    return;
  }
  const more = lostCount > lost.length ? `\n…and ${lostCount - lost.length} more` : '';
  const answer = await ask({
    title: `Replace ${upstream} with your version?`,
    message: `${lostCount === 1 ? 'This commit is' : `These ${lostCount} commits are`} on the server but not in your branch, and will be removed there:\n\n${lost.join('\n')}${more}\n\nNothing is replaced if someone pushed after your last fetch.`,
    buttons: [{ label: 'Cancel', value: 'no', focus: true }, { label: 'Force Push', kind: 'danger', value: 'yes' }],
  });
  if (answer === 'yes' && root === state.root) pushGit('force', expect);
}

function cancelGit() {
  if (!state.gitRemote || state.gitCancelling) return;
  state.gitCancelling = true;
  renderSidebar();
  renderStatusBar();
  invoke('git_cancel', { root: state.root }).catch((err) => console.warn('cancel failed', err));
}

const AUTO_FETCH_EVERY = 5 * 60 * 1000;
let autoFetch = null;

/** Looks for new commits on the server without getting in the way. Only when the user turned it on. */
async function fetchQuietly() {
  const { root, git } = state;
  if (!state.settings.autoFetch || autoFetch || state.gitBusy || document.hidden || !state.trusted || !git?.hasRemote) return;
  if (Date.now() - (git.lastFetch || 0) < AUTO_FETCH_EVERY) return;
  autoFetch = { root, done: invoke('git_fetch', { root }).catch((err) => console.warn('background fetch failed', err)) };
  await autoFetch.done;
  autoFetch = null;
  if (root === state.root && !state.gitBusy) refreshGit();
}

/** Two of these at once would trip over each other, and the one the user asked for goes first. */
async function stopAutoFetch() {
  if (!autoFetch) return;
  invoke('git_cancel', { root: autoFetch.root }).catch(() => {});
  await autoFetch.done;
}

function toggleAutoFetch() {
  state.settings.autoFetch = !state.settings.autoFetch;
  toast(state.settings.autoFetch ? 'New commits are looked for every 5 minutes' : 'Automatic fetch is off');
  scheduleSessionSave();
  fetchQuietly();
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
      state.history.fileSelected = null;
    }
    if (!state.history.selectedHash && result.commits.length) {
      state.history.selectedHash = result.commits[0].hash;
      await loadCommitDetail(result.commits[0].hash);
    }
  } catch (err) {
    logError('Could not load the history', err);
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
  // What was shown stays until the new commit is there, so nothing blinks in between.
  state.history.selectedHash = hash;
  renderMainView();
  await loadCommitDetail(hash);
  if (state.history.selectedHash !== hash) return;
  if (hasFile(state.history.file)) await selectHistoryFile(state.history.file);
  else renderMainView();
}

async function loadCommitDetail(hash) {
  try {
    const detail = await invoke('git_commit_detail', { root: state.root, hash });
    if (state.history.selectedHash !== hash) return;
    state.history.detail = detail;
    state.history.fileSelected = null;
  } catch (err) {
    logError('Could not load the commit', err);
  }
}

async function selectHistoryFile(rel) {
  const hash = state.history.selectedHash;
  if (!hash || state.history.detail?.commit.hash !== hash) return;
  if (state.history.fileSelected === rel) {
    state.history.fileSelected = null; // pressed again: all files
    renderMainView();
    return;
  }
  const { oldRel } = state.history.detail?.files.find((f) => f.rel === rel) || {};
  try {
    const patch = await invoke('git_commit_file_diff', { root: state.root, hash, rel, oldRel });
    if (state.history.selectedHash !== hash) return;
    state.history.filePatch = patch;
    state.history.fileSelected = rel;
  } catch (err) {
    logError('Could not load the changes', err);
  }
  renderMainView();
}

const hasFile = (rel) => !!rel && !!state.history.detail?.files.some((f) => f.rel === rel);
const commitSide = (commit) => ({ rev: commit.hash, label: commit.short, commit });

// Reviewing: everything one side brings since it split from the other, file by file.

let reviewRun = 0;

/** The review of more than one commit that was open last, with its marks. */
const branchReview = () => [state.review, state.review?.whole, state.review?.earlier, state.review?.whole?.earlier].find((r) => r?.from && !r.number);

/** Goes back to the review that was open, or starts one of this branch. */
async function showReview() {
  if (!state.git?.isRepo) {
    toast('This folder has no Git repository');
    return;
  }
  const { root } = state;
  const open = branchReview();
  if (open?.branch === state.git.branch) {
    state.review = open;
    state.activeView = 'review';
    await reloadReview();
    return;
  }
  const base = await invoke('git_default_base', { root }).catch(() => null);
  if (root !== state.root) return;
  if (base) await openReview({ rev: base, label: base });
  else pickReviewSide('from');
}

/** `from` is null for one commit alone; `whole` is then the review it was picked from, if any. */
async function openReview(from, to = workingSide, whole = null) {
  state.review = {
    from, to, whole, earlier: from ? null : branchReview(), branch: state.git?.branch, files: [], commits: [], body: '', base: '', head: null, rel: null,
    patches: new Map(), viewed: new Map(), space: !!state.review?.space, loading: true, error: null,
  };
  state.activeView = 'review';
  renderMainView();
  document.getElementById('view-root').focus({ preventScroll: true }); // for the single keys
  await reloadReview();
}

async function reloadReview() {
  const { root, review: r } = state;
  if (!r) return;
  if (r.number && !r.to.rev) return; // still on its way
  const run = ++reviewRun;
  const current = () => run === reviewRun && root === state.root && state.review === r;
  try {
    const found = await invoke('git_review', { root, from: r.from?.rev ?? null, to: r.to.rev });
    if (!current()) return;
    Object.assign(r, found, { loading: false, error: null });
    r.patches.clear();
  } catch (err) {
    if (!current()) return;
    Object.assign(r, { files: [], commits: [], loading: false, error: typeof err === 'string' ? err : 'Could not load the changes.' });
    if (typeof err !== 'string') logError('Could not load the changes', err);
  }
  if (r.files.some((f) => f.rel === r.rel)) await showReviewFile(r.rel, true);
  else await showReviewFile(r.number ? null : r.files[0]?.rel ?? null);
}

/** The patch of one file, or null when it cannot be read. */
async function reviewPatch(r, file) {
  const { root } = state;
  const { patches } = r;
  if (!patches.has(file.rel)) {
    const load = file.status === '?'
      ? invoke('git_diff', { root, rel: file.rel, staged: false })
      : invoke('git_diff_range', { root, from: r.base, to: r.head, rel: file.rel, reverse: null, oldRel: file.oldRel, ignoreSpace: r.space });
    patches.set(file.rel, load.catch((err) => {
      patches.delete(file.rel);
      logError('Could not load the changes', err);
      return null;
    }));
  }
  return patches.get(file.rel);
}

/** `stay` keeps the place in the file, for a refresh. */
async function showReviewFile(rel, stay = false) {
  const { review: r } = state;
  const file = r.files.find((f) => f.rel === rel);
  const at = stay ? document.querySelector('#view-root .git-detail-scroll')?.scrollTop : 0;
  r.rel = rel;
  if (!file) {
    r.patch = '';
    if (state.activeView === 'review') renderMainView();
    return;
  }
  const { space } = r;
  const patch = await reviewPatch(r, file);
  if (state.review !== r || r.rel !== rel || r.space !== space) return;
  r.patch = patch;
  // What was viewed has changed since.
  if (!space && patch != null && r.viewed.has(rel) && r.viewed.get(rel) !== patch) r.viewed.delete(rel);
  if (state.activeView !== 'review') return;
  renderMainView();
  document.querySelector('#view-root .git-detail-scroll')?.scrollTo(0, at || 0);
  document.querySelector('.review-file.selected')?.scrollIntoView({ block: 'nearest' });
  const next = r.files[r.files.indexOf(file) + 1];
  if (next) reviewPatch(r, next); // ready before it is asked for
}

function stepReviewFile(step) {
  const { files, rel, number } = state.review;
  const at = files.findIndex((f) => f.rel === rel) + step;
  if (files[at]) return showReviewFile(files[at].rel);
  if (number && at === -1) return showReviewFile(null);
  toast(step > 0 ? 'That was the last file' : 'This is the first file');
  return null;
}

/** Marks a file as viewed, and goes on to the next one that is not. */
async function toggleViewed(rel) {
  const { review: r } = state;
  const at = r.files.findIndex((f) => f.rel === rel);
  if (at < 0) return;
  if (r.viewed.delete(rel)) {
    renderMainView();
    return;
  }
  // Remember the patch with its spacing, whatever is shown now, to notice later changes.
  const patch = await reviewPatch(r.space ? { ...r, space: false, patches: new Map() } : r, r.files[at]);
  if (state.review !== r || patch == null) return;
  r.viewed.set(rel, patch);
  const next = r.rel === rel && [...r.files.slice(at + 1), ...r.files.slice(0, at)].find((f) => !r.viewed.has(f.rel));
  if (next) await showReviewFile(next.rel);
  else renderMainView();
}

function pickReviewSide(name) {
  const whole = branchReview() || null;
  const other = name === 'from' ? whole?.to || workingSide : whole?.from;
  const options = { commits: 'all', current: true, working: name === 'to', chosen: whole?.[name].rev };
  pickRevision(name === 'from' ? 'Review everything since…' : 'Review up to…', options, (rev, label, commit) => {
    const side = rev ? { rev, label, commit } : workingSide;
    openReview(name === 'from' ? side : other, name === 'from' ? other : side);
  });
}

/** One commit of the review; the rest is a click away. */
function reviewOnly(hash) {
  const whole = state.review.whole || state.review;
  if (!hash) {
    state.review = whole;
    renderMainView();
    return;
  }
  const commit = whole.commits.find((c) => c.hash === hash);
  if (commit) openReview(null, commitSide(commit), whole);
}

const VIEW_KEYS = {
  n: () => goToDiffChange(1),
  p: () => goToDiffChange(-1),
  j: () => stepReviewFile(1),
  k: () => stepReviewFile(-1),
  v: () => state.review.rel && toggleViewed(state.review.rel),
  c: () => commentAtChange(),
};

/** Goes to the next or previous changed block of the diff on screen, and on to the next file of a review. */
async function goToDiffChange(step) {
  const starts = () => {
    let inside = false;
    return [...document.querySelectorAll('#view-root .diff-view > :not(.pull-note)')].filter((row) => {
      const changed = row.matches('.add, .del') || !!row.querySelector('.add, .del');
      const first = changed && !inside;
      inside = changed;
      return first;
    });
  };
  const show = (row) => {
    const pane = row?.closest('.git-detail-scroll');
    if (!pane) return false;
    document.querySelector('#view-root .at-change')?.classList.remove('at-change');
    row.classList.add('at-change');
    pane.scrollTop += row.getBoundingClientRect().top - pane.getBoundingClientRect().top - pane.clientHeight / 4;
    return true;
  };
  const pane = document.querySelector('#view-root .git-detail-scroll');
  if (!pane) return;
  const rows = starts();
  const { top, bottom } = pane.getBoundingClientRect();
  const y = (row) => row.getBoundingClientRect().top;
  const marked = rows.findIndex((row) => row.classList.contains('at-change') && y(row) >= top - 1 && y(row) < bottom);
  // Without a mark in view, start from what is on screen.
  const next = marked >= 0 ? rows[marked + step] : step > 0 ? rows.find((row) => y(row) >= top - 1) : rows.findLast((row) => y(row) < top);
  if (show(next)) return;
  if (state.activeView === 'review') {
    const { rel } = state.review;
    await stepReviewFile(step);
    if (state.review.rel !== rel) show(starts().at(step > 0 ? 0 : -1));
  } else toast(step > 0 ? 'That was the last change' : 'This is the first change');
}

// Pull requests. They open in the review view, with comments between the lines. Nothing written
// here is seen by others until the review is finished.

const PULLS_FRESH = 2 * 60 * 1000;
const pullAgo = (iso) => timeAgo(new Date(iso).getTime());
const pullUi = (r) => ({ markdown: commentToSafeHtml, ago: pullAgo, draft: r.draft, unfolded: r.unfolded });

/** Asks for the list, unless it was asked for a moment ago. */
/** `quiet` keeps the refresh button as it is, for when nobody asked. */
async function loadPulls(force = false, quiet = !force) {
  const { root, pulls: p } = state;
  if (p.loading || !state.git?.isRepo || !state.trusted || (!force && Date.now() - p.at < PULLS_FRESH)) return;
  p.loading = true;
  p.asked = !quiet;
  p.at = Date.now();
  const drawn = () => root === state.root && state.settings.sidebarTab === 'scm' && renderSidebar();
  if (!quiet) drawn();
  try {
    if (!p.place || force) p.place = await invoke('pull_place', { root });
    if (p.place) {
      let list = await invoke('pull_list', { repo: p.place.repo });
      if (list.parent && p.place.remote !== 'upstream' && !p.place.fork) {
        // This is a fork: pull requests go to where it came from.
        p.place = { ...p.place, repo: list.parent, fork: true };
        list = await invoke('pull_list', { repo: list.parent });
      }
      p.groups = pulls.pullGroups(list);
      p.total = list.total;
    } else p.groups = null;
    p.problem = null;
  } catch (err) {
    // Without a connection the last list is still worth having.
    if (err?.kind !== 'offline' || !p.groups) p.problem = err?.message ? err : { kind: 'other', message: errMessage(err) };
  }
  p.loading = false;
  if (state.pulls === p) drawn();
}

function pullsHtml() {
  const { place, groups, problem, loading, asked, folded, total } = state.pulls;
  if (!place && !problem) return ''; // not from GitHub, or not known yet
  const again = loading && asked ? '<span class="spinner"></span>' : `<button class="icon-btn" data-action="pulls-refresh" title="Refresh" aria-label="Refresh pull requests">${icon('refresh')}</button>`;
  const head = `<div class="pulls-title"><button class="nav-row" data-action="pulls-fold" aria-expanded="${!folded}">${icon('pull')}<span>Pull requests</span>${total ? `<span class="badge">${total}</span>` : ''}<span class="grow"></span><span class="nav-arrow">${icon('chevron')}</span></button>${folded ? '' : `<span class="pulls-again">${again}</span>`}</div>`;
  if (folded) return head;
  if (problem) {
    const { why } = explain(problem);
    const { host } = place?.repo || {};
    const login = `gh auth login${host && host !== 'github.com' ? ` --hostname ${host}` : ''}`;
    const help = problem.kind === 'no-gh' ? '<button class="btn" data-action="open-link" data-path="https://cli.github.com">Get gh…</button>'
      : problem.kind === 'signed-out' ? `<button class="btn" data-action="copy-text" data-path="${escapeHtml(login)}" title="Run it in a terminal">Copy “${escapeHtml(login)}”</button>` : '';
    return `${head}<div class="empty-hint pulls-hint">${escapeHtml(why)}${problem.kind === 'signed-out' ? ' Run this in a terminal, then try again:' : ''}<div class="scm-row">${help}<button class="btn" data-action="pulls-refresh">Try Again</button></div></div>`;
  }
  if (!groups) return head;
  const most = 10;
  const shown = state.activeView === 'review' ? state.review?.number : null;
  return `${head}${groups.length ? '' : '<div class="empty-hint pulls-none">No open pull requests</div>'}${groups.map(([name, rows]) => `
    ${groups.length > 1 || name !== 'Others' ? `<div class="pulls-group">${name}</div>` : ''}${rows.slice(0, most).map((row) => pulls.pullRowHtml(row, row.number === shown, pullAgo)).join('')}
    ${rows.length > most || (name === 'Others' && total > 50) ? '<button class="link-btn pulls-more" data-action="pulls-all">Show all…</button>' : ''}`).join('')}`;
}

/** Chooses one from a list, or any by its number or address. */
async function pickPull() {
  if (!state.git?.isRepo) {
    toast('This folder has no Git repository');
    return;
  }
  const { root } = state;
  if (!state.pulls.groups) await loadPulls(true);
  if (root !== state.root) return;
  const { groups, problem } = state.pulls;
  if (!groups) {
    if (problem) logError('Could not load the pull requests', problem);
    else toast('This repository does not come from GitHub');
    return;
  }
  openPalette('revisions', groups.flatMap(([group, rows]) => rows.map((row) => ({
    group,
    label: row.title,
    detail: `#${row.number} · ${row.author?.login || 'ghost'}`,
    hint: pullAgo(row.updatedAt),
    path: `${row.title} #${row.number} ${row.author?.login || ''}`,
    action: () => openPull(row.number, row.title),
  }))), 'Review a pull request: title, author, number or address…');
  state.palette.typed = (text) => {
    const number = Number(/^#?(\d{1,9})$/.exec(text)?.[1] || /\/pull\/(\d{1,9})/.exec(text)?.[1]);
    return number ? { label: `Open #${number}`, hint: 'by its number', action: () => openPull(number) } : null;
  };
}

async function openPull(number, title = '') {
  const { place, open, groups } = state.pulls;
  const known = open.get(number);
  const earlier = branchReview();
  const named = title || (groups || []).flatMap(([, rows]) => rows).find((row) => row.number === number)?.title || 'Pull request';
  const r = known || {
    number, title: named, place, pull: null, draft: pulls.emptyDraft(), unfolded: new Set(),
    from: { rev: null, label: '' }, to: { rev: null, label: '' }, whole: null, branch: null,
    files: [], commits: [], body: '', base: '', head: null, rel: null, patches: new Map(), viewed: new Map(), space: false, loading: true, error: null,
  };
  r.earlier = earlier;
  open.set(number, r);
  state.review = r;
  state.activeView = 'review';
  renderMainView();
  renderSidebar();
  document.getElementById('view-root').focus({ preventScroll: true });
  await reloadPull(r);
}

/** Reads what GitHub has now. The changes themselves come from Git. */
async function reloadPull(r) {
  const { root } = state;
  const { repo, remote, prefix } = r.place;
  const run = (r.run = (r.run || 0) + 1);
  const gone = () => root !== state.root || r.run !== run;
  const draw = () => state.review === r && state.activeView === 'review' && renderMainView();
  r.busy = true;
  draw();
  try {
    const [raw, saved] = await Promise.all([
      invoke('pull_detail', { repo, number: r.number }),
      r.pull ? null : invoke('pull_load_draft', { repo, number: r.number }).catch(() => null),
    ]);
    if (gone()) return;
    if (saved) r.draft = pulls.readDraft(saved);
    const pull = pulls.readPull(raw, prefix);
    const same = r.pull?.head.oid === pull.head.oid && r.pull?.base.oid === pull.base.oid && r.files.length;
    Object.assign(r, { pull, title: pull.title, error: null });
    draw();
    if (!same) {
      await invoke('pull_fetch', { root, repo, remote, base: pull.base.oid, head: pull.head.oid });
      if (gone()) return;
      r.from = { rev: pull.base.oid, label: pull.base.name };
      r.to = { rev: pull.head.oid, label: pull.head.name };
      // Left meanwhile: it is read when it is opened again.
      if (state.review !== r) {
        r.pull = null;
        return;
      }
      await reloadReview();
      await settlePullComments(r);
    }
  } catch (err) {
    if (gone()) return;
    if (r.files.length) logError('Could not refresh the pull request', err);
    else Object.assign(r, { error: whyText(err), loading: false });
  } finally {
    if (r.run === run) {
      r.busy = false;
      draw();
    }
  }
}

/** Comments written for an older version move with their lines. */
async function settlePullComments(r) {
  const { head } = r.pull;
  for (const c of [...r.draft.comments, r.draft.writing]) {
    if (!c || c.thread || c.head === head.oid) continue;
    const file = r.files.find((f) => f.rel === c.rel);
    const patch = file ? await reviewPatch({ ...r, space: false, patches: r.space ? new Map() : r.patches }, file) : '';
    if (patch == null) continue;
    Object.assign(c, pulls.moveComment(diffRows(patch, c.rel), c) || { lost: true }, { head: head.oid });
  }
  savePullDraft(r);
}

/** What can be done with the pull request that is open. */
function pullButtonsHtml(r) {
  if (!r.pull) return '';
  const { pull, draft } = r;
  const problem = pulls.mergeProblem(pull);
  const size = pulls.draftSize(draft);
  return `${r.busy ? '<span class="spinner"></span>' : ''}
    ${pull.state === 'OPEN' && pull.mayMerge ? `<button class="btn" id="pull-merge" data-action="pull-merge" ${problem || r.sending ? 'disabled' : ''} title="${escapeHtml(problem || `Merge into ${pull.base.name}`)}">Merge…</button>` : ''}
    <button class="btn primary" id="pull-finish" data-action="pull-finish" ${r.sending ? 'disabled' : ''}>${r.sending ? 'Sending…' : `Finish Review${size ? ` (${size})` : ''}…`}</button>`;
}

/** How many open comments a file has. */
function pullCountHtml(file) {
  const { pull, draft } = state.review;
  if (!pull) return '';
  const path = pulls.repoPath(file.rel, pull.prefix);
  const count = pull.threads.filter((t) => t.path === path && !t.resolved).length + draft.comments.filter((c) => c.rel === file.rel).length;
  return count ? `<span class="pull-count" title="${counted(count, 'comment')}">${icon('comment')}${count}</span>` : '';
}

/** Keeps what is written, so nothing is lost when Tinta quits. */
function savePullDraft(r, soon = true) {
  if (!r?.draft) return;
  clearTimeout(r.saveTimer);
  const save = () => {
    const { repo } = r.place;
    invoke('pull_save_draft', { repo, number: r.number, draft: pulls.isEmptyDraft(r.draft) ? null : r.draft })
      .catch((err) => logError('Could not keep your comments', err));
  };
  if (soon) r.saveTimer = setTimeout(save, 400);
  else save();
}

/** Opens the box for a comment or reply. Only one is written at a time. */
function writePullComment(writing) {
  const { review: r } = state;
  if (!r?.pull) return;
  const now = r.draft.writing;
  // New comments and replies have no id. Only moving a new line selection in
  // the same file carries the draft text over to the new location.
  const moving = now?.rel && now.rel === writing.rel && !now.id && !writing.id && !now.thread && !writing.thread;
  if (now?.text.trim() && !moving) {
    toast('Finish the comment you are writing first');
    if (!document.getElementById('pull-writing')) showReviewFile(now.rel ?? null).then(focusPullComment);
    else focusPullComment();
    return;
  }
  if (moving) writing.text = now.text;
  r.draft.writing = writing;
  savePullDraft(r);
  renderMainView();
  focusPullComment();
}

function focusPullComment() {
  const box = document.getElementById('pull-writing');
  if (!box) return;
  box.focus({ preventScroll: true });
  box.setSelectionRange(box.value.length, box.value.length);
  box.closest('.pull-writing').scrollIntoView({ block: 'nearest' });
}

const pullRows = () => diffRows(state.review.patch || '', state.review.rel);
const rowOfNumber = (el) => pulls.findRow(pullRows(), el.dataset.side, Number(el.dataset.line));

function commentOnRows(one, other) {
  const { review: r } = state;
  if (one < 0 || other < 0) return;
  writePullComment({ rel: r.rel, head: r.pull.head.oid, text: '', ...pulls.rangeOf(pullRows(), one, other) });
}

const startPullComment = (el) => commentOnRows(rowOfNumber(el), rowOfNumber(el));

/** With Shift, the comment being written reaches to this line. */
function extendPullComment(el) {
  const { writing } = state.review.draft;
  const place = writing.rel === state.review.rel && !writing.thread && !writing.id && pulls.rowsOfPlace(pullRows(), writing);
  if (!place) return startPullComment(el);
  const to = rowOfNumber(el);
  commentOnRows(to < place[0] ? place[1] : place[0], to);
}

/** Dragging over line numbers comments on all of them. */
function watchPullRange() {
  let start = null;
  let end = null;
  const numberAt = (ev) => {
    const el = document.elementFromPoint(ev.clientX, ev.clientY);
    if (el?.closest('.comment-ln')) return el.closest('.comment-ln');
    return [...(el?.closest('.diff-line')?.querySelectorAll('.comment-ln') || [])][0];
  };
  document.addEventListener('mousedown', (ev) => {
    start = ev.button === 0 && !ev.shiftKey ? ev.target.closest?.('.comment-ln') : null;
    end = start;
    if (start) ev.preventDefault(); // no text is selected on the way
  });
  document.addEventListener('mousemove', (ev) => {
    if (!start) return;
    const over = numberAt(ev);
    if (!over || over === end) return;
    end = over;
    const all = [...document.querySelectorAll('#view-root .comment-ln')];
    const [a, b] = [all.indexOf(start), all.indexOf(end)].sort((x, y) => x - y);
    all.forEach((el, i) => el.parentElement.classList.toggle('noted', i >= a && i <= b));
  });
  document.addEventListener('mouseup', () => {
    const [from, to] = [start, end];
    start = null;
    end = null;
    if (from && to && from !== to && from.isConnected && to.isConnected) commentOnRows(rowOfNumber(from), rowOfNumber(to));
  });
}

/** From the keyboard: comments on the change that N and P went to, or the first one in view. */
function commentAtChange() {
  if (!state.review.pull || state.review.rel == null) {
    toast(state.review.pull ? 'Open a file first' : 'Comments are for pull requests');
    return;
  }
  const pane = document.querySelector('#view-root .git-detail-scroll');
  const { top } = pane.getBoundingClientRect();
  const marked = pane.querySelector('.at-change');
  const line = marked || [...pane.querySelectorAll('.diff-line.add, .diff-line.del')].find((el) => el.getBoundingClientRect().top >= top);
  const number = line && [...line.querySelectorAll('.comment-ln')].at(-1);
  if (number) startPullComment(number);
  else toast('There are no lines to comment on');
}

function addPullComment() {
  const { review: r } = state;
  const { draft } = r;
  const { text = '', id, ...place } = draft.writing || {};
  const body = text.trim();
  if (!body) {
    focusPullComment();
    return;
  }
  const old = id && [...draft.comments, ...draft.replies].find((c) => c.id === id);
  if (old) old.body = body;
  else {
    const made = { id: crypto.randomUUID(), body };
    if (place.thread) draft.replies.push({ ...made, thread: place.thread });
    else draft.comments.push({ ...made, ...place });
  }
  draft.writing = null;
  savePullDraft(r, false);
  renderMainView();
  document.getElementById('view-root').focus({ preventScroll: true });
}

function deletePullComment(id) {
  const { review: r } = state;
  const list = r.draft.comments.some((c) => c.id === id) ? 'comments' : 'replies';
  const at = r.draft[list].findIndex((c) => c.id === id);
  if (at < 0) return;
  const [removed] = r.draft[list].splice(at, 1);
  savePullDraft(r, false);
  renderMainView();
  toast('Comment deleted', 'info', 5000, {
    label: 'Undo',
    fn: () => {
      r.draft[list].splice(at, 0, removed);
      savePullDraft(r, false);
      if (state.review === r) renderMainView();
    },
  });
}

async function resolvePullThread(id) {
  const { review: r } = state;
  const thread = r.pull.threads.find((t) => t.id === id);
  if (!thread) return;
  const resolved = !thread.resolved;
  const show = (value) => {
    thread.resolved = value;
    if (state.review === r) renderMainView();
  };
  show(resolved);
  try {
    await invoke('pull_resolve', { host: r.place.repo.host, thread: id, resolved });
  } catch (err) {
    show(!resolved);
    logError(resolved ? 'Could not resolve the comment' : 'Could not open the comment again', err);
  }
}

async function goToPullComment(rel, id) {
  state.review.unfolded.add(id);
  await showReviewFile(rel);
  if (state.review.patch) wholeDiffs.add(pullRows()); // it may be further down than what is drawn at first
  renderMainView();
  const own = document.querySelector(`#view-root .pull-note [data-id="${CSS.escape(id)}"], #view-root .pull-note [data-thread="${CSS.escape(id)}"]`);
  own?.closest('.pull-thread, .unsent')?.scrollIntoView({ block: 'center' });
}

function finishPull() {
  const { review: r } = state;
  const { draft, pull } = r;
  if (draft.writing?.text.trim()) {
    toast('Add or cancel the comment you are writing first');
    if (!document.getElementById('pull-writing')) showReviewFile(draft.writing.rel ?? null).then(focusPullComment);
    else focusPullComment();
    return;
  }
  const check = () => (pulls.verdicts(pull).includes(draft.event) ? draft : { ...draft, event: 'COMMENT' });
  showModal({
    title: 'Finish review',
    bodyHtml: () => pulls.finishHtml(pull, draft),
    buttons: [
      { label: 'Cancel', action: () => closeModal() },
      {
        label: 'Send Review',
        kind: 'primary',
        action: () => {
          const problem = pulls.reviewProblem(check());
          if (problem) {
            document.getElementById('pull-problem').textContent = problem;
            document.getElementById('pull-note').focus();
            return;
          }
          closeModal();
          sendPullReview(r, check().event);
        },
      },
    ],
  });
}

async function sendPullReview(r, event, anyway = false) {
  if (r.sending) return;
  const { pull, draft } = r;
  // Replies and comments can still be written while GitHub is answering.
  const sent = new Map([...draft.comments, ...draft.replies].map((c) => [c.id, c.body]));
  const draw = () => state.review === r && state.activeView === 'review' && renderMainView();
  r.sending = true;
  draw();
  let problem = null;
  try {
    await invoke('pull_send_review', { host: r.place.repo.host, id: pull.id, head: pull.head.oid, event, anyway, ...pulls.reviewToSend(draft, pull.prefix) });
    const keep = (c) => !sent.has(c.id) || sent.get(c.id) !== c.body;
    // An edit still being typed now belongs to the next review.
    if (draft.writing?.id && sent.has(draft.writing.id)) delete draft.writing.id;
    draft.comments = draft.comments.filter(keep);
    draft.replies = draft.replies.filter(keep);
    draft.note = '';
    draft.event = 'COMMENT';
    savePullDraft(r, false);
    toast({ COMMENT: 'Review sent', APPROVE: 'Approved', REQUEST_CHANGES: 'Changes requested' }[event]);
  } catch (err) {
    problem = err;
  }
  r.sending = false;
  draw();
  if (problem?.kind === 'moved') {
    const answer = await ask({
      title: 'There are new commits',
      message: 'The author pushed changes since you started reading. Your comments are kept while you look at them.',
      buttons: [{ label: 'Send Anyway', value: 'send' }, { label: 'Show New Changes', kind: 'primary', value: 'look' }],
    });
    if (answer === 'send') await sendPullReview(r, event, true);
    else if (answer === 'look') await reloadPull(r);
    return;
  }
  if (problem) {
    logError('Could not send the review. Your comments are kept', problem);
    return;
  }
  await reloadPull(r);
  loadPulls(true);
}

async function mergePull() {
  const { review: r } = state;
  const { pull } = r;
  const names = { MERGE: 'Merge', SQUASH: 'Squash and Merge', REBASE: 'Rebase and Merge' };
  const checks = pulls.checksState(pull.checks);
  const notes = [
    checks === 'bad' && 'Some checks have failed.',
    checks === 'wait' && 'Some checks are still running.',
    !pulls.isEmptyDraft(r.draft) && 'You have comments that are not sent yet.',
  ].filter(Boolean);
  const method = await ask({
    title: `Merge #${pull.number} into ${pull.base.name}?`,
    message: `“${pull.title}” becomes a part of ${pull.base.name} on GitHub. ${notes.join(' ')}`.trim(),
    buttons: [{ label: 'Cancel', value: null }, ...[...pull.methods].sort((a, b) => (a === pull.method) - (b === pull.method)).map((m) => ({ label: names[m], value: m, kind: m === pull.method ? 'primary' : '' }))],
  });
  if (!method || r.sending) return;
  r.sending = true;
  if (state.review === r) renderMainView();
  try {
    await invoke('pull_merge', { host: r.place.repo.host, id: pull.id, head: pull.head.oid, method });
    toast(`Merged into ${pull.base.name}`);
  } catch (err) {
    logError(err?.kind === 'moved' ? 'It was not merged' : 'Could not merge', err);
  }
  r.sending = false;
  await reloadPull(r);
  loadPulls(true);
}

/** The file a line of a diff belongs to. */
function diffLineFile(el) {
  let row = el.closest('.diff-view > *');
  while (row && !row.dataset.rel) row = row.previousElementSibling;
  if (row) return row.dataset.rel;
  return { changes: state.diff, compare: state.compare, review: state.review }[state.activeView]?.rel ?? state.history.fileSelected;
}

async function loadBlame(rel) {
  const target = rel || activeTab()?.rel;
  if (!target || isNoteRel(target)) {
    toast('Open a file first to see who changed each line', 'error');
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
    state.blame = { rel: target, lines: [], loading: false, error: 'Could not load this.' };
    logError('Could not load who changed each line', err);
  }
  renderMainView();
}

function promptCompareWith(rel) {
  if (!rel) return;
  pickRevision(`Compare ${basename(rel)} with…`, { commits: rel, current: true }, (rev, label, commit) => compareFile(rel, { rev, label, commit }));
}

const compareFileWithHead = (rel) => compareFile(rel, { rev: 'HEAD', label: 'HEAD' });

/** Each side is `{ rev, label, commit }`; without a `rev` it is the file on disk. */
const workingSide = { rev: null, label: WORKING_COPY };
let compareRun = 0;

async function compareFile(rel, from, to = workingSide) {
  const { root } = state;
  const run = ++compareRun;
  const opening = state.activeView !== 'compare';
  try {
    const load = async (side) => {
      if (!side.rev) return { ...side, text: await invoke('read_text_file', { root, rel }).then((file) => file.text, () => null) };
      const hash = await invoke('git_rev_parse', { root, rev: side.rev });
      if (!hash) throw new Error(side.rev === 'HEAD' ? 'This repository has no commits yet.' : `There is no branch, tag or commit called ${side.rev}.`);
      return { ...side, hash, text: await invoke('git_file_at_rev', { root, rev: hash, rel }) };
    };
    const [a, b, log] = await Promise.all([load(from), load(to), invoke('git_file_history', { root, rel, limit: HISTORY_LIMIT })]);
    const onDisk = !a.hash || !b.hash;
    let rows = [];
    if (a.text == null || b.text == null || (onDisk && state.git?.unstaged.some((c) => c.rel === rel && c.status === '??'))) {
      // Git does not compare files it does not follow.
      ({ rows } = buildUnifiedDiff(a.text ?? '', b.text ?? '', a.label, b.label));
    } else if (a.hash !== b.hash) {
      // Git takes the file on disk as the newer one, so the other way round is asked for in reverse.
      const reverse = !a.hash;
      rows = parseUnifiedDiff(await invoke('git_diff_range', { root, from: reverse ? b.hash : a.hash, to: reverse ? null : b.hash || null, rel, reverse }));
    }
    // Where the left side stands among the commits that changed the file.
    let at = a.hash ? log.findIndex((c) => c.hash === a.hash) : -1;
    if (a.hash && at < 0) {
      const [last] = await invoke('git_file_history', { root, rel, limit: 1, rev: a.hash });
      at = last ? log.findIndex((c) => c.hash === last.hash) : -2;
      if (at < 0) at = -2; // on another branch, or before the file existed
    }
    if (run !== compareRun || root !== state.root || (!opening && state.activeView !== 'compare')) return;
    const missing = [a, b].filter((side) => side.text == null).map((side) => side.label);
    const side = ({ rev, label, commit }) => ({ rev, label, commit });
    state.compare = {
      rel,
      from: side(a),
      to: side(b),
      rows: colorRows(rows.filter((row) => row.type !== 'file'), rel), // the heading names it
      note: missing.length ? `This file does not exist in ${[...new Set(missing)].join(' or ')}.` : '',
      older: at === -2 ? null : log[at + 1],
      newer: at > 0 ? log[at - 1] : null,
    };
    state.activeView = 'compare';
    renderMainView();
  } catch (err) {
    logError('Could not compare', err);
  }
}

function pickCompareSide(name) {
  const { rel, from, to } = state.compare;
  const other = name === 'from' ? to : from;
  const options = { commits: rel, current: true, working: !!other.rev, chosen: state.compare[name].rev };
  pickRevision(name === 'from' ? 'Compare from…' : 'Compare to…', options, (rev, label, commit) => {
    const side = rev ? { rev, label, commit } : workingSide;
    compareFile(rel, name === 'from' ? side : other, name === 'from' ? other : side);
  });
}

function stepCompare(direction) {
  const { rel, to, [direction]: commit } = state.compare;
  if (commit) compareFile(rel, { rev: commit.hash, label: commit.short, commit }, to);
}

async function openFileHistory(rel) {
  try {
    const commits = await invoke('git_file_history', { root: state.root, rel, limit: HISTORY_LIMIT });
    state.activeView = 'history';
    state.history.query = '';
    state.history.commits = commits;
    state.history.hasMore = false;
    state.history.selectedHash = commits[0]?.hash || null;
    state.history.detail = null;
    state.history.file = rel;
    state.history.fileSelected = null;
    renderMainView();
    if (commits[0]) await selectHistoryCommit(commits[0].hash);
  } catch (err) {
    logError('Could not load the file history', err);
  }
}

// ---------------------------------------------------------------------------
// Overlays, prompts, palette and context menus
// ---------------------------------------------------------------------------

/**
 * Asks for a line of text. `bodyHtml` can add `data-prompt-field` controls, whose values start
 * as `fields`; `check` reports on the text as it is typed: `{ problem, note, ready }`.
 */
function openPrompt({ title, message = '', value = '', placeholder = '', okLabel = 'OK', bodyHtml = '', fields = {}, check = null, onOk, onCancel = null }) {
  const previous = state.prompt;
  state.prompt = { title, message, value, placeholder, okLabel, bodyHtml, fields, check, onOk, onCancel };
  previous?.onCancel?.();
  renderOverlays();
}

function updatePromptCheck() {
  const p = state.prompt;
  const note = document.getElementById('prompt-note');
  if (!p?.check || !note) return;
  const { problem, note: text, ready } = p.check(p.value);
  note.textContent = problem || text;
  note.classList.toggle('problem', !!problem);
  document.getElementById('prompt-input').setAttribute('aria-invalid', String(!!problem));
  document.querySelector('[data-action="prompt-ok"]').disabled = !ready;
}

function closePrompt() {
  const prompt = state.prompt;
  state.prompt = null;
  renderOverlays();
  prompt?.onCancel?.();
}

/** A `passive` question gives way when its window is closed. */
function showModal({ title, message = '', bodyHtml = '', buttons = [], onClose = null, passive = false }) {
  const previous = state.modal;
  state.modal = { title, message, bodyHtml, onClose, passive, buttons: buttons.length ? buttons : [{ label: 'OK', kind: 'primary', action: () => closeModal() }] };
  previous?.onClose?.();
  renderOverlays();
}

function closeModal() {
  const modal = state.modal;
  state.modal = null;
  modal?.onClose?.();
  renderOverlays();
}

/** Asks a question and resolves to the chosen button's value, or null when dismissed. */
function ask({ title, message, buttons, passive = false }) {
  return new Promise((resolve) => {
    let value = null;
    showModal({
      title,
      message,
      passive,
      onClose: () => resolve(value),
      buttons: buttons.map((b) => ({ ...b, action: () => { value = b.value; closeModal(); } })),
    });
  });
}

function closeContextMenu() {
  if (!state.contextMenu) return;
  const { focusBefore } = state.contextMenu;
  state.contextMenu = null;
  const root = document.getElementById('context-menu-root');
  if (!root) return;
  const hadFocus = root.contains(document.activeElement);
  root.innerHTML = '';
  if (hadFocus && focusBefore?.isConnected) focusBefore.focus({ preventScroll: true });
}

async function submitPrompt() {
  const p = state.prompt;
  if (!p || (p.check && !p.check(p.value).ready)) return;
  const value = p.value;
  state.prompt = null;
  renderOverlays();
  try {
    await p.onOk?.(value, p.fields);
  } catch (err) {
    logError('That did not work', err);
  }
}

function openContextMenu(items, x, y) {
  closeContextMenu();
  closeEditorPopovers();
  state.contextMenu = { items, x, y, focusBefore: document.activeElement };
  renderContextMenu();
}

/** Opens a menu under its button; pressing the button again closes it. */
function toggleMenu(button, items) {
  if (state.contextMenu) {
    closeContextMenu();
    return;
  }
  const box = button.getBoundingClientRect();
  openContextMenu(items(), box.left, box.bottom + 4);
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
  menu.setAttribute('role', 'menu');
  menu.tabIndex = -1;
  menu.innerHTML = items
    .map((item, i) => {
      if (item.separator) return '<hr>';
      return `<button ${item.checked == null ? 'role="menuitem"' : `role="menuitemradio" aria-checked="${item.checked}"`} data-menu-index="${i}" class="${item.danger ? 'danger' : ''}"><span>${escapeHtml(item.label)}</span>${item.checked ? '<span class="shortcut">✓</span>' : ''}${item.shortcut ? `<span class="shortcut">${escapeHtml(item.shortcut)}</span>` : ''}</button>`;
    })
    .join('');
  root.innerHTML = '';
  root.appendChild(menu);
  const rect = menu.getBoundingClientRect();
  menu.style.left = `${Math.max(6, Math.min(x, window.innerWidth - rect.width - 6))}px`;
  menu.style.top = `${Math.max(6, Math.min(y, window.innerHeight - rect.height - 6))}px`;
  menu.focus({ preventScroll: true });
  menu.addEventListener('contextmenu', (ev) => ev.preventDefault());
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
      <div class="palette-card" role="dialog" aria-modal="true" aria-label="${escapeHtml(p.placeholder)}">
        <input class="palette-input" id="palette-input" role="combobox" aria-expanded="true" aria-controls="palette-list" placeholder="${escapeHtml(p.placeholder)}" value="${escapeHtml(p.query)}" autocomplete="off" spellcheck="false" />
        <div class="palette-list" id="palette-list" role="listbox"></div>
      </div>
    </div>`;
  }
  if (state.prompt) {
    const p = state.prompt;
    html += `<div class="overlay-backdrop center" data-overlay-backdrop="prompt">
      <div class="modal-card" role="dialog" aria-modal="true" aria-label="${escapeHtml(p.title)}">
        <h3>${escapeHtml(p.title)}</h3>
        ${p.message ? `<p>${escapeHtml(p.message)}</p>` : ''}
        <input class="input" id="prompt-input" value="${escapeHtml(p.value)}" placeholder="${escapeHtml(p.placeholder || '')}" autocomplete="off" autocapitalize="off" spellcheck="false" ${p.check ? 'aria-describedby="prompt-note"' : ''} />
        ${p.check ? '<div id="prompt-note" class="prompt-note" aria-live="polite"></div>' : ''}
        ${p.bodyHtml}
        <div class="modal-actions">
          <button class="btn" data-action="prompt-cancel">Cancel</button>
          <button class="btn primary" data-action="prompt-ok">${escapeHtml(p.okLabel)}</button>
        </div>
      </div>
    </div>`;
  }
  if (state.modal) {
    const m = state.modal;
    html += `<div class="overlay-backdrop center" data-overlay-backdrop="modal">
      <div class="modal-card" role="dialog" aria-modal="true" aria-label="${escapeHtml(m.title)}">
        <h3>${escapeHtml(m.title)}</h3>
        ${m.message ? `<p>${escapeHtml(m.message)}</p>` : ''}
        ${typeof m.bodyHtml === 'function' ? m.bodyHtml() : m.bodyHtml || ''}
        <div class="modal-actions">
          ${m.buttons.map((b, i) => `<button class="btn ${b.kind || ''}" ${b.focus ? 'data-first' : ''} data-action="modal-button" data-index="${i}">${escapeHtml(b.label)}</button>`).join('')}
        </div>
      </div>
    </div>`;
  }
  if (state.shortcutsOpen) {
    html += renderShortcutsOverlay();
  }
  if (state.settingsOpen) html += renderSettingsOverlay();
  if (state.gitError) {
    html += renderGitErrorOverlay();
  }
  // A dialog takes over the window, so smaller popovers make way for it.
  if (html) {
    state.coverage.popover = false;
    closeEditorPopovers();
  }
  if (state.coverage.popover) html += renderCoveragePopover();
  const hadDialog = !!root.querySelector('[role="dialog"]');
  if (!hadDialog && html.includes('role="dialog"')) {
    focusBeforeDialog = document.activeElement;
    focusIdBeforeDialog = focusBeforeDialog?.id || null;
  }
  root.innerHTML = html;
  placeCoveragePopover();
  if (state.palette) updatePaletteList();
  if (state.prompt) {
    // Keep what was chosen when the overlays are drawn again.
    for (const el of root.querySelectorAll('[data-prompt-field]')) {
      const chosen = state.prompt.fields[el.dataset.promptField];
      if (el.type === 'checkbox') el.checked = !!chosen;
      else el.value = chosen;
    }
    updatePromptCheck();
  }
  restoreFocus(focus);
  const dialog = topDialog();
  deferToasts(!!dialog);
  if (dialog && !dialog.contains(document.activeElement)) {
    const target = dialog.querySelector('[data-first]') || dialog.querySelector('input, textarea') || dialog.querySelector('.btn.primary') || dialog.querySelector('button');
    target?.focus();
    if (target?.id === 'prompt-input') target.select();
  } else if (!dialog && hadDialog) {
    const back = focusBeforeDialog?.isConnected ? focusBeforeDialog : focusIdBeforeDialog && document.getElementById(focusIdBeforeDialog);
    if (back && back !== document.body) back.focus({ preventScroll: true });
    else focusActiveEditor();
  }
}

let focusBeforeDialog = null;
let focusIdBeforeDialog = null;

function topDialog() {
  return [...document.querySelectorAll('#overlays [role="dialog"]')].at(-1) || null;
}

/** Keeps Tab inside the open dialog. */
function trapTab(ev) {
  const dialog = topDialog();
  if (!dialog) return false;
  const stops = [...dialog.querySelectorAll('button, input, textarea, select, a[href], [tabindex]')]
    .filter((el) => el.tabIndex >= 0 && !el.matches(':disabled') && el.getClientRects().length && getComputedStyle(el).visibility === 'visible');
  const at = stops.indexOf(document.activeElement);
  const next = at < 0 ? stops.at(ev.shiftKey ? -1 : 0) : stops[(at + (ev.shiftKey ? -1 : 1) + stops.length) % stops.length];
  ev.preventDefault();
  next?.focus();
  return true;
}

function shortcutGroups() {
  const { isMac } = state;
  const m = (k) => isMac ? k : [
    /[⌃⌘]/.test(k) && 'Ctrl', k.includes('⌥') && 'Alt', k.includes('⇧') && 'Shift',
    k.replace(/[⌃⌘⌥⇧]/g, ''),
  ].filter(Boolean).join('+');
  return [
    ['Files', [
      ['Go to file', m('⌘P')], ['Open file', m('⌘O')], ['New note', m('⌘N')], ['New file', m('⌥⌘N')], ['New window', m('⇧⌘N')],
      ['Save', m('⌘S')], ['Save as', m('⇧⌘S')], ['Save all', m('⌥⌘S')],
    ]],
    ['Tabs and layout', [
      ['Close tab', m('⌘W')], ['Reopen closed tab', m('⇧⌘T')], ['Switch to recent file', m('⌃Tab')], ['Search open files', m('⇧⌘A')], ['Next / previous tab', isMac ? '⇧⌘] / ⇧⌘[' : 'Ctrl+PageDown / Ctrl+PageUp'], ['Tab 1–9', `${m('⌘1')} – ${m('⌘9')}`],
      ['Split editor', m('⌘\\')], ['Sidebar', m('⌘B')], ['Files panel', m('⇧⌘E')], ['Problems panel', m('⇧⌘M')],
      ['Zoom in / out', `${m('⌘+')} / ${m('⌘−')}`], ['Fit image / 100%', `${m('⌘0')} / ${m('⌘1')}`],
    ]],
    ['Find', [
      ['Find', m('⌘F')], ['Replace', m('⌥⌘F')], ['Next / previous match', isMac ? '⌘G / ⇧⌘G' : 'F3 / Shift+F3'], ['Search in all files', m('⇧⌘F')], ['Next / previous result', `F4 / ${m('⇧F4')}`],
    ]],
    ['Move around', [
      ['Go to line', m('⌃G')], ['Symbol in file', m('⇧⌘O')], ['Symbol in workspace', m('⌘T')],
      ['Back / forward', isMac ? '⌃− / ⌃⇧−' : 'Alt+← / Alt+→'], ['Next / previous problem', `F8 / ${m('⇧F8')}`], ['Next / previous change', `${m('⌥F3')} / ${m('⇧⌥F3')}`],
    ]],
    ['Edit', [
      ['Comment line', m('⌘/')], ['Delete line', m('⇧⌘K')], ['Move line up / down', `${m('⌥↑')} / ${m('⌥↓')}`], ['Copy line up / down', `${m('⇧⌥↑')} / ${m('⇧⌥↓')}`],
      ['Select next occurrence', m('⌘D')], ['Add cursor above / below', `${m('⌥⌘↑')} / ${m('⌥⌘↓')}`], ['Format document', m('⇧⌥F')],
    ]],
    ['Code', [
      ['Go to definition', 'F12'], ['Find references', m('⇧F12')], ['Rename symbol', 'F2'], ['Suggest fixes', m('⌘.')],
      ['Suggestions', 'Ctrl+Space'], ['Show hover', m('⌘I')],
    ]],
    ['Review', [
      ['Next / previous change', 'N / P'], ['Next / previous file', 'J / K'], ['Mark file as viewed', 'V'], ['Comment on a pull request', 'C'],
    ]],
    ['App', [
      ['All commands', `${m('⇧⌘P')} / F1`], ['Settings', m('⌘,')], ['Commit staged changes', m('⌘⏎')],
    ]],
  ];
}

function renderShortcutsOverlay() {
  return `<div class="overlay-backdrop center" data-overlay-backdrop="shortcuts">
    <div class="sheet-card shortcuts-card" role="dialog" aria-modal="true" aria-label="Keyboard shortcuts">
      <div class="sheet-head">
        <h3 class="grow">Keyboard shortcuts</h3>
        <input class="input" id="shortcut-filter" type="search" placeholder="Filter" aria-label="Filter shortcuts" autocomplete="off" spellcheck="false" />
        <button class="icon-btn" data-action="close-shortcuts" title="Close" aria-label="Close">${icon('close')}</button>
      </div>
      <div class="shortcuts-scroll">
        ${shortcutGroups().map(([name, rows]) => `<section><h4>${name}</h4>${rows.map(([label, keys]) => `<div class="shortcut-row"><span>${escapeHtml(label)}</span><kbd>${escapeHtml(keys)}</kbd></div>`).join('')}</section>`).join('')}
        <div class="empty-hint" hidden>No shortcut matches.</div>
      </div>
    </div>
  </div>`;
}

function shortcutWords(text) {
  return text.toLowerCase()
    .replace(/\+(?=\s|$)/g, ' plus ').replaceAll('−', ' minus ')
    .replaceAll('⌘', ' cmd ').replaceAll('⌃', ' ctrl ').replaceAll('⇧', ' shift ').replaceAll('⌥', ' alt ')
    .replaceAll('⏎', ' enter ').replace(/\b(command|meta)\b/g, 'cmd').replace(/\bcontrol\b/g, 'ctrl')
    .replace(/\b(option|opt)\b/g, 'alt').replace(/\breturn\b/g, 'enter')
    .split(/[+\s]+/).filter(Boolean);
}

function filterShortcuts(query) {
  const words = shortcutWords(query);
  const chord = words.some((word) => ['cmd', 'ctrl', 'alt', 'shift'].includes(word));
  const card = document.querySelector('.shortcuts-scroll');
  let any = false;
  for (const section of card.querySelectorAll('section')) {
    const group = section.querySelector('h4').textContent;
    let shown = false;
    for (const row of section.querySelectorAll('.shortcut-row')) {
      const keys = row.querySelector('kbd').textContent;
      const terms = shortcutWords(keys);
      const label = `${group} ${row.firstElementChild.textContent}`.toLowerCase();
      row.hidden = !words.every((word) => {
        if (terms.includes(word)) return true;
        if (chord && (word.length === 1 || word === 'space')) return false;
        return label.includes(word);
      });
      shown ||= !row.hidden;
    }
    section.hidden = !shown;
    any ||= shown;
  }
  card.querySelector('.empty-hint').hidden = any;
}

/** Each setting: how it is shown, and what has to happen when it changes. */
const SETTINGS = {
  theme: { get: () => (state.settings.themeAuto ? 'system' : state.theme), set: setTheme },
  fontSize: { min: 8, max: 32, done: () => applyDomSettings() },
  minimap: { done: () => renderEditorGroups() },
  wordWrap: { done: () => applyEditorSettings() },
  indent: {
    get: () => `${state.settings.useTabs ? 'tabs' : 'spaces'}-${state.settings.indentWidth}`,
    set: (value) => {
      const [kind, width] = value.split('-');
      Object.assign(state.settings, { useTabs: kind === 'tabs', indentWidth: Number(width) });
      applyEditorSettings();
    },
  },
  pullMode: { done: () => renderSidebar() },
  pushOptions: { set: (value) => { state.settings.pushOptions = value.trim(); renderSidebar(); } },
  autoFetch: { done: () => fetchQuietly() },
  searchMaxFiles: { min: 1, max: 100000 },
  searchMaxHits: { min: 1, max: 5000 },
};

const settingValue = (key) => (SETTINGS[key]?.get ? SETTINGS[key].get() : state.settings[key]);

function changeSetting(el) {
  const key = el.dataset.setting;
  const { min, max, set, done } = SETTINGS[key] || {};
  let value = el.type === 'checkbox' ? el.checked : el.value;
  if (min != null) {
    value = Number(value);
    // Invalid input must not leave a valid prefix (such as 10 in 100) applied.
    const invalid = !Number.isInteger(value) || value < min || value > max;
    el.setAttribute('aria-invalid', String(invalid));
    if (invalid) value = Number(el.defaultValue);
    if (value === settingValue(key)) return;
  }
  if (set) set(value);
  else state.settings[key] = value;
  done?.();
  renderStatusBar();
  scheduleSessionSave();
}

function renderSettingsOverlay() {
  const row = (label, note, control) => `<label class="setting-row"><span class="grow">${label}${note ? `<small>${note}</small>` : ''}</span>${control}</label>`;
  const check = (key, label, note = '') => row(label, note, `<input type="checkbox" role="switch" data-setting="${key}" ${settingValue(key) ? 'checked' : ''} />`);
  const number = (key, label) => {
    const { min, max } = SETTINGS[key];
    return row(label, `Whole numbers from ${min} to ${max}`, `<input class="input" type="number" min="${min}" max="${max}" data-setting="${key}" value="${settingValue(key)}" />`);
  };
  const choice = (key, label, options, note = '') => {
    const value = settingValue(key);
    const known = options.some(([v]) => v === value) ? options : [...options, [value, value.replace('-', ', ')]];
    return row(label, note, `<select class="input" data-setting="${key}">${known.map(([v, name]) => `<option value="${v}" ${v === value ? 'selected' : ''}>${name}</option>`).join('')}</select>`);
  };
  const group = (name, rows) => `<section><h4>${name}</h4>${rows.join('')}</section>`;
  return `<div class="overlay-backdrop center" data-overlay-backdrop="settings">
    <div class="sheet-card settings-card" role="dialog" aria-modal="true" aria-label="Settings">
      <div class="sheet-head">
        <h3 class="grow">Settings</h3>
        <button class="icon-btn" data-action="close-settings" title="Close" aria-label="Close">${icon('close')}</button>
      </div>
      <div class="settings-scroll">
        ${group('Appearance', [
          choice('theme', 'Theme', [['system', 'Match system'], ['light', 'Light'], ['dark', 'Dark']]),
          number('fontSize', 'Text size'),
          check('minimap', 'Minimap', 'A small overview of the file beside the text'),
        ])}
        ${group('Editing', [
          choice('indent', 'Indent with', [2, 3, 4, 8].flatMap((n) => [[`spaces-${n}`, `${n} spaces`], [`tabs-${n}`, `Tabs, ${n} wide`]]), 'A project’s .editorconfig comes first'),
          check('wordWrap', 'Wrap long lines'),
          check('scrollSync', 'Scroll the preview with the text'),
        ])}
        ${group('Saving', [
          check('autoSave', 'Save automatically', 'Shortly after you stop typing'),
          check('formatOnSave', 'Format when saving'),
          check('trimOnSave', 'Remove spaces at the ends of lines'),
          check('finalNewline', 'End files with a new line'),
        ])}
        ${group('Git', [
          choice('pullMode', 'Pull by', [['ff-only', 'Fast-forward only'], ['merge', 'Merging'], ['rebase', 'Rebasing']]),
          check('autoFetch', 'Look for new commits every 5 minutes'),
          row('Push options', 'Sent with every push, for servers that support them', `<input class="input" data-setting="pushOptions" value="${escapeHtml(state.settings.pushOptions)}" placeholder="None" autocomplete="off" spellcheck="false" />`),
        ])}
        ${group('Search in all files', [number('searchMaxFiles', 'Most files to look in'), number('searchMaxHits', 'Most results to show')])}
      </div>
    </div>
  </div>`;
}

function showSettings() {
  state.settingsOpen = true;
  renderOverlays();
}

const RECOVERY_LABELS = {
  continue: 'Continue', abort: 'Abort', 'open-conflicts': 'Show Conflicts', retry: 'Retry', fetch: 'Fetch',
  'pull-rebase': 'Pull with Rebase', 'pull-merge': 'Pull with Merge',
  'pull-rebase-push': 'Rebase and Push', 'pull-merge-push': 'Merge and Push', 'pull-autostash': 'Set Aside and Pull',
  'force-push': 'Force Push…', publish: 'Publish Branch', 'push-upstream': 'Push to Followed Branch',
  stash: 'Stash…', commit: 'Commit…', 'new-branch': 'New Branch…', 'add-remote': 'Add Remote…',
};

function renderGitErrorOverlay() {
  const e = state.gitError;
  const { title } = e;
  // Tinta's own reason is told as it is; what Git printed goes under the details.
  const own = !e.message.startsWith(`${e.context}:`) && ![title, e.context].includes(e.message) && [e.message, ''].includes(e.stderr) ? e.message : '';
  const details = own ? '' : e.stderr;
  const text = [own, e.guidance].filter(Boolean).join(' ') || 'Git could not do this. The details say why.';
  // The first way out is the usual one; it goes last, where the main button of a dialog is.
  const recovery = (e.recovery || []).map((r, i) =>
    `<button class="btn ${i === 0 ? 'primary' : r === 'abort' ? 'danger' : ''}" data-action="git-recovery" data-recovery="${escapeHtml(r)}">${escapeHtml(RECOVERY_LABELS[r] || r)}</button>`);
  return `<div class="overlay-backdrop center" data-overlay-backdrop="git-error">
    <div class="git-error-card" role="dialog" aria-modal="true" aria-label="${escapeHtml(title)}">
      <div class="panel-header">
        <strong class="grow">${escapeHtml(title)}</strong>
        <button class="icon-btn" data-action="close-git-error" title="Close" aria-label="Close">${icon('close')}</button>
      </div>
      <div class="git-error-body">
        <p>${escapeHtml(text)}</p>
        ${details ? `<details ${e.open || !e.guidance ? 'open' : ''}><summary>${e.open ? 'Technical details' : 'Details from Git'}</summary><pre>${escapeHtml(details)}</pre></details>` : ''}
        <div class="modal-actions">
          ${details ? '<button class="btn" data-action="copy-git-error">Copy Details</button>' : ''}
          <span class="grow"></span>
          <button class="btn" data-action="close-git-error">Dismiss</button>
          ${recovery.reverse().join('')}
        </div>
      </div>
    </div>
  </div>`;
}

/** Opens above its status bar button. */
function placeCoveragePopover() {
  const popover = document.querySelector('.coverage-popover');
  const anchor = document.querySelector('[data-action="toggle-coverage-popover"]')?.getBoundingClientRect();
  if (!popover || !anchor) return;
  popover.style.left = `${Math.max(8, Math.min(anchor.left, window.innerWidth - popover.offsetWidth - 8))}px`;
  popover.style.bottom = `${window.innerHeight - anchor.top + 6}px`;
}

function renderCoveragePopover() {
  const c = state.coverage;
  if (!c.data) {
    return `<div class="coverage-popover" role="region" aria-label="Coverage">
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
  return `<div class="coverage-popover" role="region" aria-label="Coverage">
    <h3>Coverage · ${escapeHtml(c.data.label)}</h3>
    <div class="coverage-row"><span>Lines</span><span>${s.linesHit} / ${s.linesTotal} · ${linePct}%</span></div>
    <div class="coverage-bar"><div style="width:${linePct}%"></div></div>
    ${branchPct != null ? `<div class="coverage-row"><span>Branches</span><span>${s.branchesHit} / ${s.branchesTotal} · ${branchPct}%</span></div>` : ''}
    <div class="coverage-row"><span>Files mapped</span><span>${c.data.files.length}</span></div>
    ${activeCov ? `<div class="coverage-row"><span>Active file</span><span>${activeCov.summary.linesHit}/${activeCov.summary.linesTotal}${c.stale.has(tab.rel) ? ' · stale' : ''}</span></div>` : ''}
    ${state.settings.coverageReport ? `<div class="coverage-row"><span>Report</span><span>${escapeHtml(state.settings.coverageReport)}</span></div>` : ''}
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
}

function paletteScore(kind, query, item) {
  if (kind === 'revisions') {
    // Letters scattered over a commit message mean nothing, so whole pieces must match. A name wins.
    const text = item.path.toLowerCase();
    const wanted = query.toLowerCase();
    if (!wanted.split(/\s+/).every((piece) => text.includes(piece))) return -1;
    return text === wanted ? 2 : text.startsWith(wanted) ? 1 : 0;
  }
  const whole = fuzzyScore(query, item.path || item.label || '');
  if (kind === 'tabs') return Math.max(whole, fuzzyScore(query, item.name) + 100 * (fuzzyScore(query, item.name) >= 0));
  if (kind !== 'files') return Math.max(whole, item.hint ? fuzzyScore(query, `${item.label} ${item.hint}`) - 20 : -1);
  // The file's own name counts for more than its folders, and a file used lately for a little more.
  const name = fuzzyScore(query, item.name);
  const best = Math.max(whole, name < 0 ? -1 : name + 100);
  return best < 0 ? -1 : best + (item.recent < 10 ? 20 - item.recent : 0);
}

function updatePaletteRows(resetSelection = false) {
  const p = state.palette;
  if (!p) return;
  let q = p.query.trim();
  if (p.kind === 'files') {
    const at = /^(.+?):(\d*)(?::(\d*))?$/.exec(q);
    p.at = at && at[2] ? { line: Math.max(1, Number(at[2])), column: Math.max(1, Number(at[3]) || 1) } : null;
    if (at) q = at[1];
  }
  if (!q) {
    p.rows = p.items.filter((item) => item.early !== false);
  } else {
    p.rows = p.items
      .map((item) => ({ item, score: paletteScore(p.kind, q, item) }))
      .filter((x) => x.score >= 0)
      .sort((a, b) => b.score - a.score)
      .map((x) => x.item);
    const typed = p.typed?.(q);
    if (typed) p.rows = [...p.rows.slice(0, PALETTE_SHOWN - 1), typed];
  }
  if (resetSelection) p.selected = 0;
  else p.selected = Math.min(p.selected, Math.max(0, p.rows.length - 1));
  updatePaletteList();
}

const PALETTE_SHOWN = 200;

/** Moves the selection; past either end it carries on from the other. */
function stepPalette(by) {
  const p = state.palette;
  const count = Math.min(PALETTE_SHOWN, p.rows.length);
  if (!count) return;
  p.selected = (p.selected + by + count) % count;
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
    .slice(0, PALETTE_SHOWN)
    .map((row, i, rows) => `${row.group && !p.query.trim() && row.group !== rows[i - 1]?.group ? `<div class="palette-group" role="presentation">${escapeHtml(row.group)}</div>` : ''}<div class="palette-row ${i === p.selected ? 'selected' : ''}" id="palette-option-${i}" role="option" aria-selected="${i === p.selected}" data-action="palette-pick" data-index="${i}">
      ${row.icon || ''}<span class="label">${escapeHtml(row.label)}${row.detail ? ` <span class="detail">${escapeHtml(row.detail)}</span>` : ''}</span>
      ${row.hint ? `<span class="hint">${escapeHtml(row.hint)}</span>` : ''}
      ${row.closeId ? `<button class="tab-close" data-action="close-listed-tab" data-tab-id="${row.closeId}" title="Close (${modKey('W')})" aria-label="Close ${escapeHtml(row.label)}" tabindex="-1">${icon('close')}</button>` : ''}
    </div>`)
    .join('');
  const selectedEl = list.querySelector('.palette-row.selected');
  document.getElementById('palette-input')?.setAttribute('aria-activedescendant', selectedEl?.id || '');
  selectedEl?.scrollIntoView({ block: 'nearest' });
  if (p.selected === 0) list.scrollTop = 0; // the heading above it shows as well
}

function pickPaletteRow(index) {
  const p = state.palette;
  if (!p) return;
  const row = p.rows[index];
  state.palette = null;
  renderOverlays();
  row?.action?.(p.at);
}

function commandItems() {
  return [
    { label: 'Open File…', hint: modKey('O'), action: () => chooseOpenFile() },
    { label: 'Open Folder…', action: () => chooseOpenFolder() },
    { label: 'Open Recent…', action: () => openRecent() },
    ...(state.trusted ? [] : [{ label: 'Trust This Folder…', action: () => askTrust(true) }]),
    { label: 'New Note', hint: modKey('N'), action: () => newNote() },
    { label: 'New File…', hint: modKey('Alt+N'), action: () => promptNewFile('') },
    { label: 'New Folder…', action: () => promptNewFolder('') },
    { label: 'Save', hint: modKey('S'), action: () => { const t = activeTab(); if (t) saveTab(t); } },
    { label: 'Save As…', hint: modKey('Shift+S'), action: () => { const t = activeTab(); if (t) saveTabAs(t); } },
    { label: 'Save All', hint: modKey('Alt+S'), action: () => saveAll() },
    { label: 'Reload File from Disk', action: () => reloadActiveFile() },
    { label: 'Duplicate File…', action: () => duplicateFile() },
    { label: 'Close Tab', hint: modKey('W'), action: () => { const t = activeTab(); if (t) closeTab(t.id); } },
    { label: 'Reopen Closed Tab', hint: modKey('Shift+T'), action: () => reopenClosedTab() },
    { label: 'Open in New Window', action: () => { const t = activeFile(); if (t) openInNewWindow(t.rel); } },
    { label: 'New Window', hint: modKey('Shift+N'), action: () => openInNewWindow(null) },
    { label: 'Close Other Tabs', action: () => { const t = activeTab(); if (t) closeOtherTabs(t.id); } },
    { label: 'Close Saved Tabs', action: () => closeSavedTabs(state.activeGroup) },
    { label: 'Open Files…', hint: modKey('Shift+A'), action: () => openTabList() },
    { label: 'Next Tab', hint: state.isMac ? '⇧⌘]' : 'Ctrl+PageDown', action: () => switchTab(1) },
    { label: 'Previous Tab', hint: state.isMac ? '⇧⌘[' : 'Ctrl+PageUp', action: () => switchTab(-1) },
    { label: 'Move Tab Left', action: () => moveTabBy(-1) },
    { label: 'Move Tab Right', action: () => moveTabBy(1) },
    { label: 'Move Tab to Other Pane', action: () => moveTabToOtherGroup() },
    { label: 'Focus Other Pane', action: () => focusOtherGroup() },
    { label: 'Fold All', action: () => editorCommand(foldAll) },
    { label: 'Unfold All', action: () => editorCommand(unfoldAll) },
    { label: 'Indentation…', action: () => promptChangeIndent() },
    { label: 'Toggle Line Endings (LF / CRLF)', action: () => toggleLineEndings() },
    ...(['markdown', 'svg', 'diagram'].includes(activeTab()?.kind) ? [
      { label: 'Show Source', action: () => setTabView('source') },
      { label: 'Show Source and Preview', action: () => setTabView('split') },
      { label: 'Show Preview', action: () => setTabView('preview') },
    ] : []),
    { label: 'Toggle Preview Scroll Sync', action: () => toggleScrollSync() },
    { label: 'Toggle Sidebar', hint: modKey('B'), action: () => toggleSidebar() },
    { label: 'Toggle Split Editor', hint: modKey('\\'), action: () => toggleSplit() },
    { label: 'Toggle Word Wrap', action: () => toggleWordWrap() },
    { label: 'Toggle Minimap', action: () => toggleMinimap() },
    { label: 'Toggle Side-by-Side / Unified Diff', action: () => { state.diffMode = state.diffMode === 'split' ? 'unified' : 'split'; if (state.activeView !== 'editor') renderMainView(); } },
    { label: 'Toggle Auto Save', action: () => toggleAutoSave() },
    { label: 'Toggle Format on Save', action: () => toggleOnSave('formatOnSave', 'Format') },
    { label: 'Toggle Trim Trailing Spaces on Save', action: () => toggleOnSave('trimOnSave', 'Trim trailing spaces') },
    { label: 'Toggle Final Newline on Save', action: () => toggleOnSave('finalNewline', 'Final newline') },
    { label: 'Toggle Light / Dark Theme', action: () => toggleTheme() },
    { label: 'Increase Font Size', hint: modKey('+'), action: () => adjustFont(1) },
    { label: 'Decrease Font Size', hint: modKey('−'), action: () => adjustFont(-1) },
    { label: 'Reset Font Size', hint: modKey('0'), action: () => { state.settings.fontSize = 13; applyDomSettings(); scheduleSessionSave(); } },
    { label: 'Go to File…', path: 'Go to File (Quick Open)', hint: modKey('P'), action: () => openQuickOpen() },
    { label: 'Find in File', hint: modKey('F'), action: () => findInActive() },
    { label: 'Replace in File', hint: modKey('Alt+F'), action: () => findInActive(true) },
    { label: 'Search in All Files…', path: 'Search in All Files (Workspace Search)', hint: modKey('Shift+F'), action: () => searchEverywhere() },
    { label: 'Replace in All Files…', action: () => { state.search.more = true; showSidebarTab('search', 'search-replace'); } },
    { label: 'Next Search Result', hint: 'F4', action: () => stepSearchHit(1) },
    { label: 'Previous Search Result', hint: state.isMac ? '⇧F4' : 'Shift+F4', action: () => stepSearchHit(-1) },
    { label: 'Collapse All Folders', action: () => collapseTree() },
    { label: 'Search Limits…', action: () => promptSearchLimits() },
    { label: 'Workspace Symbols', hint: modKey('T'), action: () => openWorkspaceSymbols() },
    { label: 'Go to Symbol in File…', hint: modKey('Shift+O'), action: () => openFileSymbols() },
    { label: 'Go to Line…', hint: state.isMac ? '⌃G' : 'Ctrl+G', action: () => promptGotoLine() },
    { label: 'Go Back', hint: state.isMac ? '⌃−' : 'Alt+←', action: () => goBack() },
    { label: 'Go Forward', hint: state.isMac ? '⌃⇧−' : 'Alt+→', action: () => goForward() },
    { label: 'Next Change', hint: state.isMac ? '⌥F3' : 'Alt+F3', action: () => goToChange(1) },
    { label: 'Previous Change', hint: state.isMac ? '⇧⌥F3' : 'Shift+Alt+F3', action: () => goToChange(-1) },
    { label: 'Undo Workspace Replace All', hint: modKey('Alt+Z'), action: () => undoWorkspaceReplace() },
    { label: 'Redo Workspace Replace All', hint: modKey('Alt+Shift+Z'), action: () => redoWorkspaceReplace() },
    { label: 'Command Palette', hint: modKey('Shift+P'), action: () => openCommandPalette() },
    { label: 'Show Changes', action: () => showChangesView() },
    { label: 'Refresh Git Status', action: () => refreshGitAndView() },
    { label: 'Show History', action: () => showHistoryView() },
    { label: 'Review Branch', action: () => showReview() },
    { label: 'Review Pull Request…', action: () => pickPull() },
    { label: 'Review Changes Since…', action: () => pickReviewSide('from') },
    { label: 'Blame Active File', action: () => loadBlame() },
    { label: 'Stage All Changes', action: () => stageAll() },
    { label: 'Unstage All Changes', action: () => unstageAll() },
    { label: 'Commit Staged Changes', hint: modKey('Enter'), action: () => commitChanges() },
    { label: 'Amend Last Commit…', action: amendLast },
    { label: 'Fetch', action: () => fetchGit() },
    { label: 'Pull', action: () => pullGit() },
    { label: 'Push', action: () => pushGit() },
    { label: 'Toggle Automatic Fetch', action: toggleAutoFetch },
    ...gitCommandItems(),
    { label: 'Compare Active File with Previous (HEAD)', action: () => { const t = activeFile(); if (t) compareFileWithHead(t.rel); } },
    { label: 'Compare Active File with Branch, Tag or Commit…', action: () => { const t = activeFile(); if (t) promptCompareWith(t.rel); } },
    { label: 'Search Commits for Active File…', action: () => { const t = activeFile(); if (t) openFileHistory(t.rel); } },
    { label: 'Format Document', hint: state.isMac ? '⇧⌥F' : 'Shift+Alt+F', action: () => formatTab(activeTab()) },
    { label: 'Trigger Completion', hint: 'Ctrl+Space', action: () => editorCommand(startCompletion) },
    { label: 'Show Hover', hint: modKey('I'), action: () => requestHoverAtCursor() },
    { label: 'Go to Definition', hint: 'F12', action: () => goToDefinition() },
    { label: 'Go to Type Definition', action: () => goToDefinition('type') },
    { label: 'Go to Implementation', action: () => goToDefinition('implementation') },
    { label: 'Go to Declaration', action: () => goToDefinition('declaration') },
    { label: 'Find References', hint: state.isMac ? '⇧F12' : 'Shift+F12', action: () => findReferences() },
    { label: 'Next Problem', hint: 'F8', action: () => goToProblem(1) },
    { label: 'Previous Problem', hint: state.isMac ? '⇧F8' : 'Shift+F8', action: () => goToProblem(-1) },
    { label: 'Rename Symbol', hint: 'F2', action: () => renameSymbol() },
    { label: 'Suggest Fixes…', path: 'Suggest Fixes (Code Actions)', hint: modKey('.'), action: () => requestCodeActions() },
    { label: 'Source Actions…', action: () => requestCodeActions('lsp_code_actions', true) },
    { label: 'Organize Imports', action: () => requestCodeActions('lsp_organize_imports') },
    { label: 'Restart Language Server', action: () => restartLsp(lspLanguage(activeTab()?.rel || '')) },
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
    { label: 'Settings…', hint: modKey(','), action: () => showSettings() },
    { label: 'Help: Keyboard Shortcuts', action: () => { state.shortcutsOpen = true; renderOverlays(); } },
    { label: 'About Tinta', action: () => showAbout() },
  ];
}

function openRecent() {
  const { folders, files } = state.recents;
  const row = (path, hint, open) => ({ label: fullPath().name(path), detail: path, hint, action: () => open(path) });
  openPalette('recent', [...folders.map((p) => row(p, 'folder', openRecentFolder)), ...files.map((p) => row(p, 'file', openRecentFile))], 'Open recent…');
}

async function reloadActiveFile() {
  const tab = activeFile();
  if (!tab) return;
  if (tab.kind === 'image') {
    loadImageTab(tab);
    return;
  }
  if (isDirty(tab)) {
    const answer = await ask({
      title: `Reload ${tab.name}?`,
      message: 'Your unsaved changes will be replaced by the file on disk. Undo brings them back.',
      buttons: [{ label: 'Cancel', value: null }, { label: 'Reload', kind: 'danger', value: 'reload' }],
    });
    if (!answer) return;
  }
  await reloadTabFromDisk(tab);
}

function duplicateFile(rel = activeFile()?.rel) {
  if (!rel) return;
  const name = basename(rel);
  const dot = name.lastIndexOf('.');
  const copy = dot > 0 ? `${name.slice(0, dot)} copy${name.slice(dot)}` : `${name} copy`;
  openPrompt({
    title: 'Duplicate file',
    message: 'Copies the version saved on disk.',
    value: joinRel(dirname(rel), copy),
    onOk: async (value) => {
      const to = normalizeRelInput(value);
      await invoke('copy_path', { root: state.root, from: rel, to });
      await refreshTree();
      await openFile(to);
    },
  });
}

function moveTabToOtherGroup() {
  const tab = activeTab();
  const to = groupOfTab(tab) === 'left' ? 'right' : 'left';
  if (tab) placeTab(tab.id, to, state.groups[to].tabs.length);
}

function moveTabBy(step) {
  const tab = activeTab();
  const group = groupOfTab(tab);
  if (!tab) return;
  const at = state.groups[group].tabs.indexOf(tab);
  if (state.groups[group].tabs[at + step]) placeTab(tab.id, group, at + (step > 0 ? 2 : -1));
}

/** Puts a tab before the one that is now at `index` in a pane. */
function placeTab(id, to, index) {
  const tab = findTab(id);
  const from = groupOfTab(tab);
  if (!from) return;
  tab.preview = false;
  const source = state.groups[from];
  const at = source.tabs.indexOf(tab);
  if (from === to) {
    source.tabs.splice(at, 1);
    source.tabs.splice(index > at ? index - 1 : index, 0, tab);
    renderTabStrip(to);
    groupDom[to].strip.querySelector(`[data-tab-id="${id}"]`)?.scrollIntoView({ block: 'nearest', inline: 'nearest' });
    scheduleSessionSave();
    return;
  }
  source.tabs = source.tabs.filter((t) => t !== tab);
  if (source.activeId === id) source.activeId = source.tabs.at(-1)?.id || null;
  state.groups[to].tabs.splice(index, 0, tab);
  state.groups[to].activeId = tab.id;
  state.splitOpen = to === 'right' || source.tabs.length > 0;
  state.activeGroup = to;
  applyDomSettings();
  renderEditorGroups();
  renderStatusBar();
  focusActiveEditor();
  scheduleSessionSave();
}

function focusOtherGroup() {
  if (!state.splitOpen) return;
  state.activeGroup = state.activeGroup === 'left' ? 'right' : 'left';
  renderTabStrips();
  renderStatusBar();
  focusActiveEditor();
}

function toggleScrollSync() {
  state.settings.scrollSync = !state.settings.scrollSync;
  setStatus(`Preview scroll sync: ${state.settings.scrollSync ? 'on' : 'off'}`);
  scheduleSessionSave();
}

function openCommandPalette() {
  openPalette('commands', commandItems(), 'Type a command…');
}

/** Open tabs, the one in use first and then by when they were last used. */
function tabsByUse() {
  const now = activeTab();
  return allTabs().sort((a, b) => (b === now) - (a === now) || (b.usedAt || 0) - (a.usedAt || 0));
}

function openTabItems() {
  return tabsByUse().map((tab) => ({
    label: tab.name,
    name: tab.name,
    path: tab.note ? `${tab.name} ${noteSummary(tab)}` : tab.rel,
    detail: tab.note ? noteSummary(tab) : dirname(tab.rel),
    icon: fileIcon(tab.rel),
    hint: [isDirty(tab) && 'unsaved', state.splitOpen && `${groupOfTab(tab)} pane`].filter(Boolean).join(' · '),
    closeId: hasUnkeptText(tab) ? null : tab.id,
    action: () => {
      const group = groupOfTab(findTab(tab.id));
      if (!group) return;
      activateTab(group, tab.id);
      focusActiveEditor();
    },
  }));
}

/** Lists the open files with the previous one selected. While `held`, releasing Control opens the selected one. */
function openTabList(held = false, step = 1) {
  if (!allTabs().length || (held && allTabs().length < 2)) return;
  openPalette('tabs', openTabItems(), 'Search open files…');
  const p = state.palette;
  p.held = held;
  p.selected = step < 0 ? p.rows.length - 1 : Math.min(1, p.rows.length - 1);
  updatePaletteList();
}

function closeListedTab(id) {
  const p = state.palette;
  const tab = findTab(id);
  if (p?.kind !== 'tabs' || !tab || isDirty(tab)) return;
  pushClosedTab(tab);
  closeTabImmediate(id);
  p.items = openTabItems();
  if (!p.items.length) {
    state.palette = null;
    renderOverlays();
    return;
  }
  updatePaletteRows();
  document.getElementById('palette-input')?.focus();
}

/** Files opened lately, newest first, without the one on screen. */
function recentRels() {
  const recent = state.recents.files.map((path) => fullPath().inside(state.root, path)).filter(Boolean);
  return [...new Set([...openedRels, ...recent])].filter((rel) => rel !== activeTab()?.rel);
}

function openQuickOpen() {
  const recent = new Map(recentRels().map((rel, i) => [rel, i]));
  const items = state.tree.filter((e) => !e.isDir).map(({ rel, name }) => ({
    label: rel,
    name,
    recent: recent.get(rel) ?? Infinity,
    hint: recent.has(rel) ? 'recent' : '',
    action: (at) => (at ? goTo(rel, at.line - 1, at.column - 1) : openFile(rel)),
  }));
  items.sort((a, b) => (a.recent === b.recent ? 0 : a.recent - b.recent)); // stable, so the rest keep their order
  openPalette('files', items, 'Search files by name… (add :12 for line 12)');
}

async function openWorkspaceSymbols() {
  openPalette('symbols', [], 'Search workspace symbols…');
  const palette = state.palette;
  let latest = 0;
  const load = async (query) => {
    const mine = ++latest;
    try {
      const hits = await invoke('workspace_symbols', { root: state.root, query });
      if (state.palette !== palette || mine !== latest) return;
      palette.items = hits.map((h) => ({
        label: h.name,
        detail: `${h.kind} · ${h.rel}:${h.line + 1}`,
        action: () => goTo(h.rel, h.line, h.col, h.name.length),
      }));
      updatePaletteRows(true);
    } catch (err) {
      logError('Could not search for symbols', err);
    }
  };
  let timer = null;
  palette.onQuery = (query) => {
    clearTimeout(timer);
    timer = setTimeout(() => load(query.trim()), 200);
  };
  await load('');
}

/** Opens a file and selects a zero-based position. */
async function goTo(rel, line, character = 0, length = 0) {
  await openAt(rel, line + 1, character + 1, length);
}

async function openFileSymbols() {
  const tab = activeTab();
  if (!tab || tab.kind === 'image') return;
  const lsp = state.lspOpen.has(tab.rel) && (await lspRequest('lsp_document_symbols', { rel: tab.rel, text: tab.text }));
  const show = (symbols) => {
    if (!symbols.length) {
      toast('No symbols in this file');
      return;
    }
    openPalette('file-symbols', symbols.map((sym) => ({
      label: sym.name,
      hint: `${sym.kind} · ${sym.line + 1}`,
      action: () => goTo(tab.rel, sym.line, sym.character, sym.name.length),
    })), 'Go to symbol in file…');
  };
  if (lsp?.length) {
    show(lsp.map((sym) => ({ ...sym, kind: kindLabelFromLsp(sym.kind) })));
    return;
  }
  const found = await invoke('heuristic_symbols', { text: tab.text, rel: tab.rel }).catch(() => []);
  show(found.map((sym) => ({ ...sym, character: Math.max(0, sym.offset - positionToOffset(tab.text, { line: sym.line, character: 0 })) })));
}

/** Moves to the next or previous problem, in this file first and then in the others. */
function goToProblem(step) {
  const files = [...state.diagnostics.entries()].filter(([, list]) => list.length).sort(([a], [b]) => a.localeCompare(b));
  const all = files.flatMap(([rel, list]) => list.map((d) => ({ rel, line: d.range.start.line, character: d.range.start.character, message: d.message })));
  if (!all.length) {
    toast('No problems');
    return;
  }
  all.sort((a, b) => a.rel.localeCompare(b.rel) || a.line - b.line || a.character - b.character);
  const rel = activeTab()?.rel || '';
  const here = [rel, state.lastCursor.line - 1, state.lastCursor.col - 1];
  const compare = (d) => d.rel.localeCompare(here[0]) || d.line - here[1] || d.character - here[2];
  const next = step > 0 ? all.find((d) => compare(d) > 0) || all[0] : all.findLast((d) => compare(d) < 0) || all.at(-1);
  goTo(next.rel, next.line, next.character).then(() => setStatus(next.message));
}

function openLocationsPalette(locations, title = 'Locations') {
  const items = locations.map(({ rel, range: { start, end } }) => ({
    rel,
    line: start.line,
    label: `${rel}:${start.line + 1}:${start.character + 1}`,
    action: () => goTo(rel, start.line, start.character, end.line === start.line ? end.character - start.character : 0),
  }));
  openPalette('locations', items, title);
  showLocationLines(state.palette);
}

/** Adds the source line to each location in the palette. */
async function showLocationLines(palette) {
  const root = state.root;
  const rels = [...new Set(palette.items.map((item) => item.rel))].slice(0, 100);
  await Promise.all(rels.map(async (rel) => {
    const open = allTabs().find((t) => t.rel === rel)?.text;
    const text = open ?? (await invoke('read_text_file', { root, rel }).then((file) => toEditorText(file.text), () => ''));
    const lines = text.split('\n');
    for (const item of palette.items) if (item.rel === rel) item.detail = lines[item.line]?.trim().slice(0, 200);
  }));
  if (state.palette === palette) updatePaletteRows();
}

function showShortcuts() {
  state.shortcutsOpen = true;
  renderOverlays();
}

function showAbout() {
  showModal({
    title: 'Tinta',
    message: `Version ${state.version || 'unknown'} · Tauri ${state.platform}\n\nA lean, keyboard-first text editor with file browser, Git integration, code intelligence, and Markdown/Mermaid preview.`,
    buttons: [{ label: 'Close', kind: 'primary', action: () => closeModal() }],
  });
}

/** Opens a file of this folder in place, and any other together with the folder it is in. */
async function openFullPath(path) {
  const rel = fullPath().inside(state.root, path);
  if (rel == null) return changeWorkspace(fullPath().parent(path), fullPath().name(path));
  await openFile(rel);
  return true;
}

async function openRecentFile(path) {
  if (!(await openFullPath(path))) return;
  invoke('record_recent_file', { path }).catch(() => {});
}

async function openRecentFolder(path) {
  if (!(await changeWorkspace(path, null))) return;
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

/** Switches folders. Unsaved work is settled first, and nothing is closed if the folder can't be read. */
async function changeWorkspace(root, openRel) {
  let tree;
  let trusted;
  try {
    tree = await invoke('list_tree', { root });
    trusted = await invoke('folder_trusted', { root });
  } catch (err) {
    logError('Could not open the folder', err);
    return false;
  }
  const safe = await confirmDirty();
  if (!safe) return false;
  discardDrafts = safe === 'discard';
  await saveSessionNow().catch(() => {});
  await saveDraftsNow();
  // Typing goes on while those are written.
  if (!discardDrafts && allTabs().some(isDirty)) return changeWorkspace(root, openRel);
  await saveNotesNow();
  // Notes belong to the window, so they come along to the other folder.
  for (const tab of allTabs()) if (tab.note) notesWaiting.set(tab.rel, tab);
  for (const tab of allTabs()) closeLspDocument(tab.rel);
  invoke('lsp_shutdown', { root: state.root }).catch(() => {});
  if (state.search.activeId != null) invoke('search_cancel', { id: state.search.activeId }).catch(() => {});
  state.lspOpen.clear();
  state.lspUnavailable.clear();
  state.closedTabs = [];
  openedRels = [];
  state.groups.left = { tabs: [], activeId: null };
  state.groups.right = { tabs: [], activeId: null };
  state.splitOpen = false;
  state.activeView = 'editor';
  state.git = null;
  state.diff = null;
  state.commitMessage = '';
  state.commitAmend = false;
  state.history = { query: '', commits: [], selectedHash: null, detail: null, hasMore: false, loading: false, file: null, fileSelected: null };
  state.blame = null;
  state.compare = null;
  state.review = null;
  state.pulls = noPulls();
  state.coverage = { data: null, visible: true, popover: false, stale: new Set(), loading: false, error: null, reportPath: null };
  state.settings.coverageReport = null;
  state.search.gen++;
  Object.assign(state.search, { hits: [], summary: null, pending: false, error: null, activeId: null });
  state.lastReplace = { undoId: null, redoId: null };
  state.diagnostics.clear();
  state.problemsClosed.clear();
  state.treeExpanded.clear();
  state.treeSelected = null;
  state.treeFilter = '';
  state.activeGroup = 'left';
  state.launchOpenRel = openRel || null;
  draftsLoaded = false;
  clearTimeout(draftTimer);
  state.root = root;
  state.projectName = fullPath().name(root);
  previewImages.clear();
  state.tree = tree.entries;
  state.treeTruncated = tree.truncated;
  state.trusted = trusted;
  discardDrafts = false;
  const saved = await invoke('load_state', { windowId: state.windowId, root }).catch(() => null);
  await restoreSession(saved?.settings && { ...saved.settings, windowPlacement: null });
  placeOtherNotes();
  await restoreDrafts();
  places.back = [];
  places.forward = [];
  renderSidebar();
  showTreeSelection();
  applyDomSettings();
  renderMainView();
  await restoreReplaceUndo();
  await refreshGit();
  await startCoverage();
  askTrust();
  return true;
}

// Opening a folder must not run anything in it. Git runs programs named in a repository's settings,
// and language servers and formatters load code from the project, so the backend starts none of
// them until the folder is trusted.
const TRUST_ASKED = 'tinta-trust-asked';

async function askTrust(again = false) {
  if (state.trusted) return;
  const { root } = state;
  let asked = [];
  try {
    asked = JSON.parse(localStorage.getItem(TRUST_ASKED)) || [];
  } catch {}
  if (!again && (asked.includes(root) || state.modal)) return;
  const answer = await ask({
    title: `Do you trust “${state.projectName}”?`,
    message: 'Git, language servers and formatters can run code that is stored in a folder. Trust it if you know where it came from. Otherwise you can still read, search and edit its files.\n\n' + root,
    buttons: [{ label: 'Browse Safely', value: 'no', focus: true }, { label: 'Trust Folder', kind: 'primary', value: 'yes' }],
    passive: true,
  });
  if (root !== state.root) return;
  if (answer === 'no') {
    try {
      localStorage.setItem(TRUST_ASKED, JSON.stringify([...asked.filter((r) => r !== root), root].slice(-200)));
    } catch {}
  }
  if (answer !== 'yes') return;
  try {
    await invoke('trust_folder', { root });
  } catch (err) {
    logError('Could not remember that this folder is trusted', err);
  }
  state.trusted = await invoke('folder_trusted', { root }).catch(() => false);
  await refreshTree();
  await refreshGit();
  renderSidebar();
  renderStatusBar();
  allTabs().forEach(openLspDocument);
}

async function restoreReplaceUndo() {
  const undoId = await invoke('workspace_replace_restore', { root: state.root }).catch(() => null);
  state.lastReplace = { undoId: undoId || null, redoId: null };
}

// ---------------------------------------------------------------------------
// Actions
// ---------------------------------------------------------------------------

async function handleAction(action, el, ev) {
  switch (action) {
    case 'trust-folder':
      askTrust(true);
      break;
    case 'toggle-sidebar':
      toggleSidebar();
      break;
    case 'open-file':
      chooseOpenFile();
      break;
    case 'open-folder':
      chooseOpenFolder();
      break;
    case 'open-tab-list':
      openTabList();
      break;
    case 'close-listed-tab':
      closeListedTab(el.dataset.tabId);
      break;
    case 'quick-open':
      openQuickOpen();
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
      showTreeSelection();
      scheduleSessionSave();
      break;
    case 'folder-menu':
      toggleMenu(el, folderMenuItems);
      break;
    case 'files-more':
      toggleMenu(el, filesMenuItems);
      break;
    case 'new-note':
      newNote(el.closest('.editor-group')?.dataset.group);
      break;
    case 'new-file':
      promptNewFile(currentDirContext());
      break;
    case 'search-more':
      state.search.more = !state.search.more;
      renderSidebar();
      if (state.search.more) document.getElementById('search-replace')?.focus();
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
    case 'tab-view':
      setTabView(el.dataset.view);
      break;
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
    case 'discard-all':
      discardAll();
      break;
    case 'resolve-conflict':
      ev.stopPropagation();
      resolveConflict(el.dataset.rel, el.dataset.choice);
      break;
    case 'commit-more': {
      const commit = state.history.commits.find((c) => c.hash === el.dataset.hash) || state.history.detail?.commit;
      if (commit) toggleMenu(el, () => commitMenuItems(commit));
      break;
    }
    case 'git-more':
      toggleMenu(el, gitMoreItems);
      break;
    case 'pick-branch':
      pickCurrentBranch();
      break;
    case 'git-skip':
      closeGitError();
      runGitAction('Skip failed', () => invoke('git_skip', { root: state.root }));
      break;
    case 'apply-hunk':
    case 'discard-hunk':
      applyDiffLines(action === 'discard-hunk', Number(el.dataset.hunk));
      break;
    case 'apply-picked':
    case 'discard-picked':
      applyDiffLines(action === 'discard-picked');
      break;
    case 'replace-hit':
      ev.stopPropagation();
      replaceHit(Number(el.dataset.index));
      break;
    case 'search-limits':
      promptSearchLimits();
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
    case 'git-cancel':
      cancelGit();
      break;
    case 'add-remote':
      promptAddRemote();
      break;
    case 'push-options':
      promptPushOptions();
      break;
    case 'clear-push-options':
      state.settings.pushOptions = '';
      scheduleSessionSave();
      renderSidebar();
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
    case 'blame-history':
      openFileHistory(state.blame.rel);
      break;
    case 'refresh-history':
      loadHistory();
      break;
    case 'history-more':
      loadMoreHistory();
      break;
    case 'compare-pick':
      pickCompareSide(el.dataset.side);
      break;
    case 'compare-step':
      stepCompare(el.dataset.step);
      break;
    case 'compare-swap':
      compareFile(state.compare.rel, state.compare.to, state.compare.from);
      break;
    case 'review-commit':
      if (state.history.detail) openReview(null, commitSide(state.history.detail.commit));
      break;
    case 'show-review':
      showReview();
      break;
    case 'review-pick':
      pickReviewSide(el.dataset.side);
      break;
    case 'review-more':
      toggleMenu(el, reviewMenuItems);
      break;
    case 'pulls-fold':
      state.pulls.folded = !state.pulls.folded;
      renderSidebar();
      break;
    case 'pulls-refresh':
      loadPulls(true);
      break;
    case 'pulls-all':
      pickPull();
      break;
    case 'pull-add':
      addPullComment();
      break;
    case 'pull-cancel':
      state.review.draft.writing = null;
      savePullDraft(state.review);
      renderMainView();
      break;
    case 'pull-reply':
      writePullComment({ thread: el.dataset.id, text: '' });
      break;
    case 'pull-edit': {
      const { comments, replies } = state.review.draft;
      const item = [...comments, ...replies].find((c) => c.id === el.dataset.id);
      if (item) writePullComment({ ...item, text: item.body });
      break;
    }
    case 'pull-delete':
      deletePullComment(el.dataset.id);
      break;
    case 'pull-resolve':
      resolvePullThread(el.dataset.id);
      break;
    case 'pull-goto':
      goToPullComment(el.dataset.rel, el.dataset.id);
      break;
    case 'pull-finish':
      finishPull();
      break;
    case 'pull-merge':
      mergePull();
      break;
    case 'open-link':
      openRenderedLink(el.dataset.path);
      break;
    case 'copy-text':
      copyText(el.dataset.path);
      break;
    case 'review-space':
      state.review.space = !state.review.space;
      state.review.patches.clear();
      showReviewFile(state.review.rel);
      break;
    case 'review-viewed':
      toggleViewed(el.dataset.rel);
      break;
    case 'review-whole':
      state.review = state.review.whole;
      renderMainView();
      break;
    case 'review-open':
      openFile(el.dataset.rel);
      break;
    case 'diff-show-all': {
      const pane = el.closest('.git-detail-scroll');
      const at = pane?.scrollTop || 0;
      wholeDiffs.add(shownRows);
      renderMainView();
      document.querySelector('#view-root .git-detail-scroll')?.scrollTo(0, at);
      break;
    }
    case 'copy-commit-full':
      copyText(el.dataset.hash);
      break;
    case 'copy-commit-short':
      copyText(el.dataset.hash);
      break;
    case 'branch-from-commit':
      createBranch(el.dataset.hash);
      break;
    case 'cherry-pick-commit':
      runGitAction('Cherry-pick failed', () => invoke('git_cherry_pick', { root: state.root, hash: el.dataset.hash }));
      break;
    case 'revert-commit':
      runGitAction('Revert failed', () => invoke('git_revert', { root: state.root, hash: el.dataset.hash }));
      break;
    case 'show-settings':
      showSettings();
      break;
    case 'close-settings':
      state.settingsOpen = false;
      renderOverlays();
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
      showSidebarTab('problems');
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
    case 'font-up':
      adjustFont(1);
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

const GIT_RECOVERY = {
  'pull-rebase-push': () => pullGit({ mode: 'rebase', thenPush: true }),
  'pull-merge-push': () => pullGit({ mode: 'merge', thenPush: true }),
  'pull-autostash': () => pullGit({ ...lastPull, autostash: true }),
  'force-push': () => forcePush(),
  publish: () => pushGit('publish'),
  'push-upstream': () => pushGit('upstream'),
  fetch: () => fetchGit(),
  stash: () => promptStash(),
  'new-branch': () => createBranch(),
  'add-remote': () => promptAddRemote(),
};

function handleGitRecovery(action) {
  if (action === 'continue') {
    closeGitError();
    runGitAction('Continue failed', () => invoke('git_continue', { root: state.root }));
  } else if (action === 'abort') {
    closeGitError();
    runGitAction('Abort failed', () => invoke('git_abort', { root: state.root }));
  } else if (action === 'pull-rebase') {
    closeGitError();
    pullGit({ mode: 'rebase' });
  } else if (action === 'pull-merge') {
    closeGitError();
    pullGit({ mode: 'merge' });
  } else if (GIT_RECOVERY[action]) {
    closeGitError();
    GIT_RECOVERY[action]();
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
    if (retryGit) retryGit();
    else refreshGitAndView();
  }
}

function closeGitError() {
  state.gitError = null;
  renderOverlays();
  renderStatusBar();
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
            logError('Could not save the list of steps', err);
          }
        } },
      ],
    };
    renderOverlays();
  } catch (err) {
    logError('Could not read the list of steps', err);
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
    const path = await invoke('pick_file', { dir: state.root });
    if (!path) return;
    if (!(await openFullPath(path))) return;
    invoke('record_recent_file', { path }).then((r) => { if (r) state.recents = r; }).catch(() => {});
  } catch (err) {
    logError('Could not open the file', err);
  }
}

async function chooseOpenFolder() {
  try {
    const path = await invoke('pick_folder', { dir: fullPath().parent(state.root) });
    if (!path) return;
    if (!(await changeWorkspace(path, null))) return;
    invoke('record_recent_folder', { path }).then((r) => { if (r) state.recents = r; }).catch(() => {});
  } catch (err) {
    logError('Could not open the folder', err);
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
        logError('Could not create the file', err);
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
        expandTo(rel);
        await refreshTree();
      } catch (err) {
        logError('Could not create the folder', err);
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
        logError('Could not rename it', err);
      }
    },
  });
}

function confirmDelete(rel) {
  const within = (tab) => tab.rel === rel || tab.rel.startsWith(rel + '/');
  const unsaved = allTabs().filter((tab) => within(tab) && isDirty(tab));
  showModal({
    title: 'Move to Trash?',
    message: `Move ${rel} to the system Trash?${unsaved.length ? `\n\nUnsaved changes in ${unsaved.map((t) => t.name).join(', ')} will not be in the Trash. Reopen Closed Tab brings them back until Tinta closes.` : ''}`,
    buttons: [
      { label: 'Cancel', kind: 'secondary', action: () => closeModal() },
      { label: 'Move to Trash', kind: 'danger', action: async () => {
        closeModal();
        try {
          await invoke('delete_path', { root: state.root, rel });
          for (const tab of [...allTabs()]) {
            if (!within(tab)) continue;
            pushClosedTab(tab);
            closeTabImmediate(tab.id);
          }
          await refreshTree();
          await refreshGit();
        } catch (err) {
          logError('Could not delete it', err);
        }
      } },
    ],
  });
}

async function openInNewWindow(rel) {
  try {
    await invoke('open_editor_window', { root: state.root, openRel: rel || null, secondary: true });
  } catch (err) {
    logError('Could not open a new window', err);
  }
}

function showInFiles(rel) {
  state.settings.sidebarTab = 'files';
  state.settings.sidebarOpen = true;
  state.treeFilter = '';
  state.treeSelected = rel;
  // Expand ancestor folders.
  expandTo(rel);
  applyDomSettings();
  renderSidebar();
  revealTreeRow(rel);
}

async function saveTab(tab, options = {}) {
  if (!tab) return false;
  if (tab.kind === 'image') {
    toast('Images cannot be edited in Tinta', 'error');
    return false;
  }
  if (tab.note) return saveTabAs(tab);
  // One save at a time per file, so an older version can never land on top of a newer one.
  const run = (tab.saving || Promise.resolve()).then(() => prepareToSave(tab, tab.style, options.auto)).then(() => writeTab(tab, options));
  tab.saving = run.catch(() => {});
  return run;
}

/** Applies what `.editorconfig` and the settings ask for when a file is saved. */
async function prepareToSave(tab, style = {}, auto = false) {
  if (style.eol && tab.eol !== style.eol) {
    tab.eol = style.eol;
    renderStatusBar();
  }
  // Saving by itself must not move text about while someone is typing.
  if (auto) return;
  if (state.settings.formatOnSave) await formatTab(tab, true);
  const changes = tidyChanges(tab.text, {
    // Two spaces at the end of a line mean a line break in Markdown.
    trim: style.trim ?? (state.settings.trimOnSave && tab.kind !== 'markdown'),
    finalNewline: style.finalNewline ?? state.settings.finalNewline,
  });
  if (changes.length) updateTab(tab, { changes });
}

async function writeTab(tab, options) {
  // Typing continues while the file is written; only this version counts as saved.
  const { text, eol, rel } = tab;
  try {
    const stat = await invoke('write_text_file', {
      root: state.root,
      rel,
      text: toDiskText(text, eol),
      expectedMtime: options.force ? null : tab.mtime,
      createNew: false,
      allowOutside: !!tab.allowOutside,
    });
    tab.savedText = text;
    tab.savedEol = eol;
    tab.mtime = stat.mtime;
    tab.conflict = false;
    tab.dirty = isDirty(tab);
    renderTabStrips();
    if (tab.mixedEol) {
      tab.mixedEol = false;
      toast(`${rel} mixed two kinds of line endings. They are all ${eol === '\r\n' ? 'CRLF' : 'LF'} now.`, 'info', 7000);
    }
    if (!options.quiet) setStatus(`Saved ${rel}`);
    refreshSearchResults();
    if (tab.name === '.editorconfig') refreshStyles();
    if (state.lspOpen.has(rel)) lspSend('lsp_save', { root: state.root, rel, text }).catch(() => {});
    scheduleSessionSave();
    scheduleDraftSave();
    if (tab.dirty) markDirty(tab);
    return true;
  } catch (err) {
    const msg = errMessage(err);
    const missing = msg === 'disk-missing';
    if (missing || msg.startsWith('disk-conflict:')) {
      tab.conflict = true;
      if (options.auto) {
        toast(`${rel} ${missing ? 'was deleted' : 'changed'} outside Tinta and was not saved`, 'error', 9000, { label: 'Resolve', fn: () => saveTab(tab) });
        return false;
      }
      const answer = await ask({
        title: missing ? 'File deleted on disk' : 'File changed on disk',
        message: missing
          ? `${rel} was deleted outside Tinta. Create it again with your text?`
          : `${rel} was modified outside Tinta since it was opened. Overwrite the file on disk with your text?`,
        buttons: [
          { label: 'Cancel', value: null },
          ...(missing ? [] : [{ label: 'Reload from disk', value: 'reload' }]),
          { label: missing ? 'Create' : 'Overwrite', kind: missing ? 'primary' : 'danger', value: 'force' },
        ],
      });
      if (answer === 'reload') await reloadTabFromDisk(tab);
      return answer === 'force' ? writeTab(tab, { ...options, force: true }) : answer === 'reload';
    }
    const target = /^outside-link:(.*)/s.exec(msg)?.[1];
    if (target && !options.auto) {
      const answer = await ask({
        title: 'Save outside this folder?',
        message: `${rel} is a link to ${target}. Saving changes that file.`,
        buttons: [{ label: 'Cancel', value: null }, { label: 'Save', kind: 'primary', value: 'save' }],
      });
      if (answer !== 'save') return false;
      tab.allowOutside = true;
      return writeTab(tab, options);
    }
    if (options.auto) tab.conflict = true;
    if (target) {
      toast(`${rel} links outside this folder, so it was not saved automatically`, 'error', 9000, { label: 'Save', fn: () => saveTab(tab) });
      return false;
    }
    logError(`Could not save ${rel}`, err);
    return false;
  }
}

async function saveAll() {
  const dirty = allTabs().filter(isDirty);
  let ok = true;
  for (const tab of dirty) ok = (await saveTab(tab, { quiet: true })) && ok;
  if (dirty.length && ok) setStatus(`Saved ${dirty.length} file${dirty.length === 1 ? '' : 's'}`);
  return ok;
}

/** Resolves true once unsaved work is saved or the user chose to drop it, false if they cancelled. */
async function confirmDirty({ title = 'Save unsaved changes?', only = null } = {}) {
  const dirty = only ? only.filter(hasUnkeptText) : allTabs().filter(isDirty);
  if (!dirty.length) return true;
  const answer = await ask({
    title,
    message: `${dirty.length === 1 ? `${dirty[0].name} has` : `${dirty.length} tabs have`} ${dirty.every((t) => t.note) ? 'text that is not saved in a file' : 'unsaved changes'}${dirty.length === 1 ? '.' : `: ${dirty.map((t) => t.name).join(', ')}`}`,
    buttons: [
      { label: 'Cancel', value: null },
      { label: "Don't Save", kind: 'danger', value: 'discard' },
      { label: dirty.length === 1 ? 'Save' : 'Save All', kind: 'primary', value: 'save' },
    ],
  });
  if (answer === 'discard') return 'discard';
  if (answer !== 'save') return false;
  for (const tab of dirty) {
    if (!(await saveTab(tab, { quiet: true })) || hasUnkeptText(tab)) return false;
  }
  // An earlier tab can change while the next one is being saved.
  return only ? !only.some(hasUnkeptText) : !allTabs().some(isDirty);
}

/** Resolves true once the tab is saved under the name that is asked for. */
let choosingPlace = false;

/** Saves under another name or in another folder, chosen in the system's own window. */
async function saveTabAs(tab) {
  if (!tab || tab.kind === 'image' || choosingPlace) return false;
  const { root } = state;
  const at = fullPath();
  const file = at.join(root, tab.rel);
  let path;
  choosingPlace = true;
  try {
    path = await invoke('pick_save_path', { dir: tab.note ? root : at.parent(file), name: tab.name });
  } catch (err) {
    console.warn('no save window', err);
    return askWhereToSave(tab);
  } finally {
    choosingPlace = false;
  }
  if (!path || root !== state.root || !findTab(tab.id)) return false;
  // A note is plain text unless its name says otherwise. The panel has not asked about that name.
  const plain = tab.note && !at.name(path).includes('.');
  if (plain) path += '.txt';
  const rel = at.inside(root, path);
  return rel == null ? saveCopy(tab, path, !plain) : saveAs(tab, rel, !plain);
}

/** Tabs hold files of the open folder, so elsewhere a copy is written and the tab stays as it is. */
async function saveCopy(tab, path, replace) {
  const root = fullPath().parent(path);
  const rel = fullPath().name(path);
  const { text, eol } = tab;
  const write = (createNew) => invoke('write_text_file', { root, rel, text: toDiskText(text, eol), expectedMtime: null, createNew });
  try {
    await write(!replace).catch(async (err) => {
      if (errMessage(err) !== 'already-exists') throw err;
      if (!(await confirmReplace(shortPath(path)))) return Promise.reject(null);
      return write(false);
    });
  } catch (err) {
    if (!err) return false; // kept the file that was there
    logError('Could not save the file', err);
    return false;
  }
  if (tab.note) tab.copied = text;
  const open = () => invoke('open_editor_window', { root, openRel: rel, secondary: true }).catch((err) => logError('Could not open a new window', err));
  toast(`Saved a copy to ${shortPath(path)}`, 'info', 9000, { label: 'Open', fn: open });
  return true;
}

/** For systems without a window to choose a place. */
function askWhereToSave(tab) {
  return new Promise((settle) => openPrompt({
    title: 'Save As',
    message: 'Path in this workspace.',
    value: tab.note ? `${tab.name}.txt` : tab.rel,
    okLabel: 'Save',
    onCancel: () => settle(false),
    onOk: async (value) => {
      try {
        settle(await saveAs(tab, value));
      } catch (err) {
        settle(false);
        throw err;
      }
    },
  }));
}

const confirmReplace = (name) => ask({
  title: 'Replace existing file?',
  message: `${name} already exists. Replace it?`,
  buttons: [{ label: 'Cancel', value: null }, { label: 'Replace', kind: 'danger', value: 'replace' }],
});

/** `replace` is on when replacing a file has been agreed to. */
async function saveAs(tab, value, replace = false) {
  const rel = normalizeRelInput(value);
  if (rel === tab.rel) {
    return saveTab(tab);
  }
  const destination = () => allTabs().find((t) => t !== tab && t.rel === rel);
  const blocked = () => {
    if (!isDirty(destination())) return false;
    toast(`${rel} has unsaved changes. Save or close that tab first.`, 'error', 9000);
    return true;
  };
  if (blocked()) return false;
  await prepareToSave(tab, await loadStyle(state.root, rel));
  if (blocked()) return false;
  const { text, eol } = tab;
  const write = (createNew) => invoke('write_text_file', { root: state.root, rel, text: toDiskText(text, eol), expectedMtime: null, createNew });
  let stat;
  try {
    stat = await write(!replace);
  } catch (err) {
    if (errMessage(err) !== 'already-exists') {
      logError('Could not save the file', err);
      return false;
    }
    if (!(await confirmReplace(rel)) || blocked()) return false;
    try {
      stat = await write(false);
    } catch (e) {
      logError('Could not save the file', e);
      return false;
    }
  }
  // The replaced file may be open too; this tab now stands for it.
  const other = destination();
  // Someone may have edited the destination while the write was in flight.
  if (isDirty(other)) {
    other.conflict = true;
    toast(`Wrote a copy to ${rel}. Its open tab has newer edits and was kept open.`, 'error', 9000);
    return false;
  }
  if (other) closeTabImmediate(other.id);
  if (tab.note) forgetNote(tab.note);
  tab.note = null;
  closeLspDocument(tab.rel);
  retargetTab(tab, rel);
  tab.savedText = text;
  tab.savedEol = eol;
  tab.mtime = stat.mtime;
  tab.conflict = false;
  tab.dirty = false;
  markDirty(tab);
  openLspDocument(tab);
  renderEditorGroups();
  refreshStyles();
  loadGitBase(tab);
  setStatus(`Saved ${rel}`);
  await refreshTree();
  noteOpened(rel);
  await refreshGit();
  return true;
}

/** Points an open tab at another path, keeping its text, cursor and undo history. */
function retargetTab(tab, rel) {
  tab.rel = rel;
  tab.name = basename(rel);
  const kind = tabKindFor(rel);
  if (kind === 'image' || tab.kind === 'image') return;
  if (tab.cmState) updateTab(tab, { effects: languageEffects(rel) });
  if (kind === tab.kind) return;
  tab.kind = kind;
  tab.view = 'source';
}

async function reloadTabFromDisk(tab) {
  if (!tab || tab.kind === 'image') return;
  try {
    adoptDiskText(tab, await invoke('read_text_file', { root: state.root, rel: tab.rel }));
    renderTabStrips();
    renderStatusBar();
    scheduleDraftSave();
  } catch (err) {
    logError('Could not reload the file', err);
  }
}

/**
 * Picks up files changed by Git, Replace All or other programs. Tabs with unsaved text are never
 * touched: they are marked, and saving asks what to do.
 */
let diskCheck = null;
function checkDisk() {
  diskCheck ??= (async () => {
    const { root } = state;
    previewImages.clear();
    const tabs = allTabs().filter((t) => t.kind !== 'image' && t.mtime != null);
    if (!tabs.length) return;
    const known = tabs.map((t) => t.mtime);
    const stats = await invoke('files_stat', { root, rels: tabs.map((t) => t.rel) });
    if (!Array.isArray(stats)) return;
    for (const [i, tab] of tabs.entries()) {
      if (root !== state.root || !findTab(tab.id) || stats[i] === tab.mtime) continue;
      await tab.saving;
      // Saved in the meantime, so the answer is about an older version.
      if (tab.mtime !== known[i]) continue;
      if (stats[i] == null) {
        if (!tab.missing) setStatus(`${tab.rel} no longer exists on disk`, 'error');
        tab.missing = true;
        continue;
      }
      tab.missing = false;
      if (isDirty(tab)) {
        if (!tab.conflict) {
          tab.conflict = true;
          toast(`${tab.rel} changed outside Tinta. Your unsaved text is kept; saving will ask which to keep.`, 'error', 7000);
        }
        continue;
      }
      try {
        const { mtime } = tab;
        const file = await invoke('read_text_file', { root, rel: tab.rel });
        if (root !== state.root || isDirty(tab) || tab.mtime !== mtime) continue;
        const changed = toEditorText(file.text) !== tab.text;
        adoptDiskText(tab, file);
        if (changed) {
          state.coverage.stale.add(tab.rel);
          refreshSearchResults();
        }
      } catch {}
    }
    renderTabStrips();
  })()
    .catch((err) => console.warn('disk check failed', err))
    .finally(() => { diskCheck = null; });
  return diskCheck;
}

function closeTabImmediate(id) {
  const tab = findTab(id);
  if (!tab) return;
  const group = groupOfTab(tab);
  if (!group) return;
  const g = state.groups[group];
  const idx = g.tabs.findIndex((t) => t.id === id);
  g.tabs.splice(idx, 1);
  if (tab.note) forgetNote(tab.note);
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
    closeLspDocument(tab.rel);
  }
  scheduleDraftSave();
  renderEditorGroups();
  renderStatusBar();
  scheduleSessionSave();
}

async function closeTab(id) {
  const tab = findTab(id);
  if (!tab) return;
  if (!(await confirmDirty({ title: `Save changes to ${tab.name}?`, only: [tab] })) || !findTab(id)) return;
  pushClosedTab(tab);
  closeTabImmediate(id);
  focusActiveEditor();
}

function pushClosedTab(tab) {
  if (tab.note && !textLength(tab)) return;
  state.closedTabs.push({
    rel: tab.rel,
    note: tab.note ? { text: tab.text, eol: tab.eol } : null,
    // Saved text is read again from the file, which may be newer by then.
    unsaved: isDirty(tab) ? { text: tab.text, eol: tab.eol, mtime: tab.mtime } : null,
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
  const { rel, view, caret, unsaved, note } = snapshot;
  if (note) {
    newNote(state.activeGroup, note);
    return;
  }
  if (allTabs().some((t) => t.rel === rel)) {
    await openFile(rel);
    return;
  }
  const tab = await openFile(rel, { view, caret, allowMissing: !!unsaved });
  if (!tab || !unsaved || tab.kind === 'image') return;
  tab.eol = unsaved.eol;
  // Saving compares with the version that was being edited, so changes made since are noticed.
  if (unsaved.mtime != null) tab.mtime = unsaved.mtime;
  setTabText(tab, unsaved.text);
  markDirty(tab);
}

async function closeTabs(tabs) {
  if (!(await confirmDirty({ only: tabs }))) return;
  for (const tab of tabs) {
    pushClosedTab(tab);
    closeTabImmediate(tab.id);
  }
}

function closeOtherTabs(id) {
  const group = groupOfTab(findTab(id));
  if (group) closeTabs(state.groups[group].tabs.filter((t) => t.id !== id));
}

function closeTabsAfter(id) {
  const tabs = state.groups[groupOfTab(findTab(id))]?.tabs || [];
  closeTabs(tabs.slice(tabs.findIndex((t) => t.id === id) + 1));
}

function closeSavedTabs(group) {
  closeTabs(state.groups[group].tabs.filter((t) => !hasUnkeptText(t)));
}

function closeAllTabs(group) {
  if (group) closeTabs([...state.groups[group].tabs]);
}

// ---------------------------------------------------------------------------
// Toggles, editor commands, coverage, search replace
// ---------------------------------------------------------------------------

function setTabView(view) {
  const tab = activeTab();
  if (!tab) return;
  tab.view = view;
  renderGroup(state.activeGroup); // draws the preview too
  scheduleSessionSave();
}

function toggleSidebar() {
  state.settings.sidebarOpen = !state.settings.sidebarOpen;
  applyDomSettings();
  scheduleSessionSave();
}

function toggleTheme() {
  setTheme(state.theme === 'dark' ? 'light' : 'dark');
}

/** 'light', 'dark', or 'system' to go along with the computer. */
function setTheme(name) {
  state.settings.themeAuto = name === 'system';
  showTheme(state.settings.themeAuto ? systemTheme() : name);
}

function showTheme(theme) {
  state.theme = theme;
  applyDomSettings();
  if (state.settings.sidebarTab === 'scm') renderSidebar();
  renderEditorGroups();
  scheduleSessionSave();
}

function toggleSplit() {
  if (state.splitOpen) {
    if (state.groups.right.tabs.length) {
      state.groups.left.tabs.push(...state.groups.right.tabs);
      if ((!state.groups.left.activeId || state.activeGroup === 'right') && state.groups.right.activeId) state.groups.left.activeId = state.groups.right.activeId;
      state.groups.right = { tabs: [], activeId: null };
    }
    state.splitOpen = false;
    state.activeGroup = 'left';
  } else {
    state.splitOpen = true;
    state.groups.right = { tabs: [], activeId: null, awaitingFile: !!activeTab('left') };
  }
  applyDomSettings();
  renderEditorGroups();
  renderStatusBar();
  focusActiveEditor();
  scheduleSessionSave();
}

function toggleWordWrap() {
  state.settings.wordWrap = !state.settings.wordWrap;
  applyEditorSettings();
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

function toggleOnSave(key, name) {
  state.settings[key] = !state.settings[key];
  toast(`${name} on save: ${state.settings[key] ? 'on' : 'off'}`);
  scheduleSessionSave();
}

function adjustFont(delta) {
  if (zoomImageActive(delta > 0 ? 'in' : 'out')) return;
  state.settings.fontSize = Math.min(32, Math.max(8, state.settings.fontSize + delta));
  applyDomSettings();
  renderStatusBar();
  scheduleSessionSave();
}

function applyEditorSettings() {
  for (const tab of allTabs()) {
    if (tab.cmState) updateTab(tab, { effects: settingsEffects({ ...state.settings, ...indentOf(tab) }) });
  }
  scheduleMinimap();
}

function activeEditorView() {
  if (state.activeView !== 'editor') return null;
  const tab = activeTab();
  const dom = groupDom[state.activeGroup];
  // A preview can leave the previous document mounted but hidden.
  if (!tab || dom?.viewTabId !== tab.id || dom.editorPane.style.display === 'none') return null;
  return dom.view;
}

function editorCommand(fn) {
  const view = activeEditorView();
  if (!view) return false;
  const result = fn(view);
  view.focus();
  return result;
}

function focusActiveEditor() {
  activeEditorView()?.focus();
}

function findInActive(replace = false) {
  if (state.activeView === 'editor' && activeTab()?.view === 'preview') setTabView('source');
  const view = activeEditorView();
  if (!view) return;
  openSearchPanel(view);
  if (!replace) return;
  setReplaceOpen(view, true);
  const field = view.dom.querySelector('.cm-search [name="replace"]');
  field?.focus();
  field?.select();
}

/** Moves to another match while the find bar is open. */
function findAgain(move) {
  const view = activeEditorView();
  if (!view || state.activeView !== 'editor' || !searchPanelOpen(view.state)) return false;
  move(view);
  return true;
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
  const tab = activeTab();
  const current = indentOf(tab);
  const configured = (tab?.style?.indentWidth ?? tab?.style?.useTabs) != null;
  const choose = (indentWidth, useTabs) => ({
    label: useTabs ? `Tabs, ${indentWidth} wide` : `${indentWidth} spaces`,
    hint: current.useTabs === useTabs && current.indentWidth === indentWidth ? 'current' : '',
    action: () => {
      // `.editorconfig` speaks for the project, so going against it only affects this file.
      if (configured) tab.indent = { indentWidth, useTabs };
      else Object.assign(state.settings, { indentWidth, useTabs });
      applyEditorSettings();
      renderStatusBar();
      scheduleSessionSave();
      focusActiveEditor();
    },
  });
  openPalette('indent', [2, 3, 4, 8].flatMap((n) => [choose(n, false), choose(n, true)]), configured ? 'Indent this file with… (.editorconfig sets the default)' : 'Indent with…');
}

function toggleLineEndings() {
  const tab = activeTab();
  if (!tab || tab.kind === 'image') return;
  tab.eol = tab.eol === '\r\n' ? '\n' : '\r\n';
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
    state.coverage.error = whyText(err);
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
      path = await invoke('pick_file', { dir: state.root });
      if (!path) return;
    }
    const data = await invoke('coverage_load', { root: state.root, path });
    applyCoverageData(data);
    toast(`Loaded coverage · ${data.label}`);
  } catch (err) {
    state.coverage.error = whyText(err);
    if (pick) logError('Could not load the coverage report', err);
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

function searchOptions() {
  const { matchCase, wholeWord, regex, include, exclude } = state.search;
  return { matchCase, wholeWord, regex, include, exclude, maxFiles: state.settings.searchMaxFiles, maxHits: state.settings.searchMaxHits };
}

/** Replaces one search result, in the editor when the file is open. */
async function replaceHit(index) {
  const s = state.search;
  const hit = s.hits[index];
  if (!hit || s.pending || s.error || !s.query) return;
  const { root } = state;
  const { query, replace: replacement, gen } = s;
  const options = searchOptions();
  const { rel } = hit;
  try {
    const tab = allTabs().find((t) => t.rel === rel);
    const file = tab ? null : await invoke('read_text_file', { root, rel });
    const text = tab ? tab.text : toEditorText(file.text);
    const lineStart = positionToOffset(text, { line: hit.line - 1, character: 0 });
    const lineEnd = text.indexOf('\n', lineStart);
    const line = text.slice(lineStart, lineEnd < 0 ? text.length : lineEnd);
    if (!isHitLine(line, hit)) throw new Error(`${rel} changed since the search. Search again.`);
    // Validate against the current whole line, even if the result was a shortened excerpt.
    const start = hit.column - 1;
    const end = start + hit.end - hit.start;
    const insert = await invoke('search_expand_replacement', { line, start, end, query, replacement, options });
    if (root !== state.root || gen !== s.gen || replacement !== s.replace) return;
    if (tab !== allTabs().find((t) => t.rel === rel) || (tab && tab.text !== text)) {
      throw new Error(`${rel} changed since the search. Search again.`);
    }
    const change = { from: lineStart + start, to: lineStart + end, insert };
    if (tab) {
      const wasDirty = isDirty(tab);
      updateTab(tab, { changes: change });
      if (!wasDirty) await saveTab(tab, { quiet: true });
    } else {
      const next = toDiskText(applyChanges(text, [change]), detectEol(file.text));
      await invoke('write_text_file', { root, rel, text: next, expectedMtime: file.mtime, createNew: false });
    }
    refreshGit();
    await runWorkspaceSearch();
  } catch (err) {
    logError('Could not replace', err);
  }
}

function promptSearchLimits() {
  openPrompt({
    title: 'Search limits',
    message: 'Most files to scan, then most results to show.',
    value: `${state.settings.searchMaxFiles}, ${state.settings.searchMaxHits}`,
    onOk: async (value) => {
      const [files, hits] = value.split(/[,\s]+/).map(Number);
      if (!(files >= 1) || !(hits >= 1)) throw new Error('Enter two whole numbers above 0.');
      state.settings.searchMaxFiles = Math.min(100000, Math.round(files));
      state.settings.searchMaxHits = Math.min(5000, Math.round(hits));
      scheduleSessionSave();
      runWorkspaceSearch();
    },
  });
}

async function replaceAllWorkspace() {
  const { root, search: s } = state;
  const { query, replace: replacement } = s;
  if (!query) return;
  const opts = searchOptions();
  const current = () => root === state.root && query === s.query && replacement === s.replace
    && Object.entries(searchOptions()).every(([key, value]) => opts[key] === value);
  // Replacing works on the files on disk, so unsaved text has to get there first.
  if (!(await confirmDirtyForReplace()) || !current()) return;
  // Looked up now, so what is shown is what will change.
  setStatus('Counting matches…');
  let found;
  try {
    found = await invoke('workspace_search', { id: Date.now(), root, query, options: { ...opts, maxHits: 5000 } });
    if (found.error) throw found.error;
  } catch (err) {
    logError('Could not look for matches', err);
    return;
  }
  if (root !== state.root) return;
  setStatus('');
  if (!current()) return;
  const counts = new Map();
  for (const hit of found.hits) counts.set(hit.rel, (counts.get(hit.rel) || 0) + 1);
  if (!counts.size) {
    toast('There are no matches to replace');
    return;
  }
  const skip = new Set();
  const about = () => {
    const files = [...counts].filter(([rel]) => !skip.has(rel));
    const matches = files.reduce((n, [, count]) => n + count, 0);
    const more = found.hitsTruncated ? 'more than ' : '';
    return files.length ? `Replace ${more}${counted(matches, 'match').replace('matchs', 'matches')} of “${query}” in ${more}${counted(files.length, 'file')} with ${replacement ? `“${replacement}”` : 'nothing'}?` : 'No files are chosen.';
  };
  showModal({
    title: 'Replace in all files?',
    message: about(),
    bodyHtml: `<div class="replace-files">${[...counts].map(([rel, count]) => `<label title="${escapeHtml(rel)}"><input type="checkbox" checked data-replace-rel="${escapeHtml(rel)}" /><span class="path">${pathHtml(rel)}</span><span class="badge">${count}</span></label>`).join('')}</div>${found.hitsTruncated ? '<p>There are more matches than can be listed. Files that are not listed change as well.</p>' : ''}`,
    buttons: [
      { label: 'Cancel', kind: 'secondary', action: () => closeModal() },
      { label: 'Replace All', kind: 'primary', action: async () => {
        closeModal();
        if (!current()) return;
        setStatus('Replacing…');
        try {
          const result = await invoke('workspace_replace', { root, query, replacement, options: { ...opts, skip: [...skip] } });
          if (result.error) logError('Could not replace', result.error);
          state.lastReplace = { undoId: result.undoId || null, redoId: null };
          const msg = `Replaced ${result.replacements} occurrence${result.replacements === 1 ? '' : 's'} in ${result.filesChanged} file${result.filesChanged === 1 ? '' : 's'}${result.filesTruncated ? ` · stopped at the ${opts.maxFiles}-file limit` : ''}`;
          if (result.failed?.length) toast(`Could not save ${result.failed.slice(0, 5).join(', ')}${result.failed.length > 5 ? ` and ${result.failed.length - 5} more` : ''}`, 'error', 9000);
          toast(msg, 'info', 7000, result.undoId ? { label: 'Undo', fn: undoWorkspaceReplace } : null);
          renderStatusBar();
          await checkDisk();
          await refreshGit();
          runWorkspaceSearch();
        } catch (err) {
          logError('Could not replace', err);
        }
      } },
    ],
  });
  document.querySelector('.replace-files').addEventListener('change', (ev) => {
    const { replaceRel } = ev.target.dataset;
    if (ev.target.checked) skip.delete(replaceRel);
    else skip.add(replaceRel);
    const card = ev.target.closest('.modal-card');
    card.querySelector('p').textContent = about();
    card.querySelector('.modal-actions .primary').disabled = skip.size === counts.size;
  });
}

async function confirmDirtyForReplace() {
  const dirty = allTabs().filter(isDirty);
  if (!dirty.length) return true;
  const answer = await ask({
    title: 'Save files first?',
    message: `Replace All changes files on disk. ${dirty.map((t) => t.name).join(', ')} ${dirty.length === 1 ? 'has' : 'have'} unsaved changes.`,
    buttons: [{ label: 'Cancel', value: null }, { label: 'Save and Continue', kind: 'primary', value: 'save' }],
  });
  return answer === 'save' && saveAll();
}

function skippedNote(result) {
  return result.skipped ? ` · ${result.skipped} changed since and left alone` : '';
}

async function undoWorkspaceReplace() {
  const id = state.lastReplace.undoId;
  if (!id) {
    toast('There is no Replace All to undo');
    return;
  }
  try {
    const result = await invoke('workspace_replace_undo', { root: state.root, undoId: id });
    if (result.error) {
      logError('Could not undo Replace All', result.error);
      return;
    }
    state.lastReplace = { undoId: null, redoId: result.redoId || null };
    toast(`Undid Replace All in ${result.filesChanged} file${result.filesChanged === 1 ? '' : 's'}${skippedNote(result)}`, 'info', 7000, result.redoId ? { label: 'Redo', fn: redoWorkspaceReplace } : null);
    await checkDisk();
    await refreshGit();
    runWorkspaceSearch();
    renderStatusBar();
  } catch (err) {
    logError('Could not undo Replace All', err);
  }
}

async function redoWorkspaceReplace() {
  const id = state.lastReplace.redoId;
  if (!id) {
    toast('There is no Replace All to redo');
    return;
  }
  try {
    const result = await invoke('workspace_replace_redo', { root: state.root, redoId: id });
    if (result.error) {
      logError('Could not redo Replace All', result.error);
      return;
    }
    state.lastReplace = { undoId: result.undoId || null, redoId: null };
    toast(`Redid Replace All in ${result.filesChanged} file${result.filesChanged === 1 ? '' : 's'}${skippedNote(result)}`, 'info', 7000, result.undoId ? { label: 'Undo', fn: undoWorkspaceReplace } : null);
    await checkDisk();
    await refreshGit();
    runWorkspaceSearch();
    renderStatusBar();
  } catch (err) {
    logError('Could not redo Replace All', err);
  }
}

/** Formats with the built-in formatter, the language server or a formatter of the project. */
async function formatTab(tab, onSave = false) {
  if (!tab || tab.kind === 'image') return;
  if (!onSave && !activeEditorView()) return;
  const { rel, text } = tab;
  const { indentWidth, useTabs } = indentOf(tab);
  let late = false;
  const run = (allowExternal) => invoke('format_document', { root: state.root, rel, text, indentWidth, useTabs, allowExternal });
  const apply = (changes, by) => {
    if (late) return;
    if (tab.text !== text) throw new Error('The file changed in the meantime. Try again.');
    if (changes.length) updateTab(tab, { changes });
    setStatus(`Formatted ${by}`);
  };
  const applyText = (out) => {
    const change = minimalChange(text, toEditorText(out.text));
    apply(change ? [change] : [], `with ${out.formatter || out.source}`);
  };
  const format = async () => {
    if (state.lspOpen.has(rel)) {
      const out = await run(false).catch(() => null);
      if (out) return applyText(out);
      const edits = await lspRequest('lsp_formatting', { rel, text, tabSize: indentWidth, insertSpaces: !useTabs });
      if (edits) return apply(editsToChanges(text, edits), 'by the language server');
    }
    return applyText(await run(true));
  };
  if (!onSave) {
    await format().catch((err) => logError('Could not format the file', err));
    return;
  }
  // Saving matters more than formatting, so it only waits a moment and never fails for it.
  const waited = new Promise((resolve) => setTimeout(() => resolve('timeout'), 5000));
  try {
    if ((await Promise.race([format(), waited])) !== 'timeout') return;
    late = true;
    toast(`Saved ${rel} without formatting, because the formatter took too long`, 'error');
  } catch (err) {
    const { why, details } = explain(err);
    if (!/no formatter|not trusted/i.test(why)) showError(`Saved ${rel} without formatting. ${why}`, details, 6000);
  }
}

async function exportDiagramSvg() {
  const tab = activeTab();
  if (!tab || tab.kind !== 'diagram') return;
  const { root } = state;
  const { rel, text } = tab;
  const target = rel.replace(/\.(mmd|mermaid)$/i, '') + '.svg';
  const ready = () => {
    if (state.root !== root || !findTab(tab.id)) return false;
    if (tab.rel !== rel || tab.text !== text) {
      toast('The diagram changed. Export it again.', 'error');
      return false;
    }
    if (isDirty(allTabs().find((t) => t.rel === target))) {
      toast(`${target} has unsaved changes. Save or close that tab first.`, 'error');
      return false;
    }
    return true;
  };
  try {
    // In Source mode the preview may still contain an older version or another diagram.
    const source = await drawDiagram(text, state.theme);
    if (!ready()) return;
    const write = (expectedMtime) => invoke('write_text_file', {
      root, rel: target, text: source, expectedMtime, createNew: expectedMtime == null,
    });
    try {
      await write(null);
    } catch (err) {
      if (errMessage(err) !== 'already-exists') throw err;
      const [mtime] = await invoke('files_stat', { root, rels: [target] });
      if (mtime == null) throw new Error(`Could not check ${target}`);
      if (!ready() || !(await confirmReplace(target)) || !ready()) return;
      await write(mtime);
    }
    await refreshTree();
    await checkDisk();
    toast(`Exported ${target}`);
  } catch (err) {
    logError('Could not export the diagram', err);
  }
}

// ---------------------------------------------------------------------------
// LSP integration
// ---------------------------------------------------------------------------

const LSP_LANGUAGES = {
  rs: 'rust', py: 'python', go: 'go', java: 'java', kt: 'kotlin', kts: 'kotlin',
  c: 'cpp', h: 'cpp', cc: 'cpp', cpp: 'cpp', cxx: 'cpp', hpp: 'cpp', hh: 'cpp',
  js: 'typescript', mjs: 'typescript', cjs: 'typescript', jsx: 'typescript', ts: 'typescript', tsx: 'typescript',
};

const languageName = (id) => ({ cpp: 'C and C++', typescript: 'JavaScript and TypeScript' })[id] || id[0].toUpperCase() + id.slice(1);

function lspLanguage(rel) {
  return LSP_LANGUAGES[extensionOf(rel)] || null;
}

/** Last text sent for each open document, so a request never runs against an older version. */
const lspSynced = new Map();

function syncLspText(rel, text) {
  if (!state.lspOpen.has(rel) || lspSynced.get(rel) === text) return;
  lspSynced.set(rel, text);
  lspSend('lsp_change', { root: state.root, rel, text }).catch(() => {});
}

/** Sends a request and resolves with its answer: null if the server declined or took too long. */
function lspRequest(command, args, timeout = 15000) {
  return new Promise((resolve, reject) => {
    const token = state.lspTokens++;
    const settle = (error, value) => {
      if (!state.lspWaiters.delete(token)) return;
      clearTimeout(timer);
      if (error) reject(new Error(`The language server could not do this.\nDetails: ${error}`));
      else resolve(value ?? null);
    };
    const timer = setTimeout(() => settle(null, null), timeout);
    state.lspWaiters.set(token, settle);
    if (args.text != null) syncLspText(args.rel, args.text);
    lspSend(command, { root: state.root, ...args, token }).then((sent) => {
      if (!sent) settle(null, null);
    }, (err) => settle(errMessage(err)));
  });
}

function requestLspCompletions(tab, text, byte) {
  return lspRequest('lsp_completion', { rel: tab.rel, text, byte }, 4000).catch(() => null);
}

async function openLspDocument(tab) {
  if (!tab || tab.kind === 'image' || !lspLanguage(tab.rel) || state.lspOpen.has(tab.rel)) return;
  const { root } = state;
  const { rel, text } = tab;
  try {
    const ok = await lspSend('lsp_open', { root, rel, text });
    if (!ok || root !== state.root) return;
    state.lspOpen.add(rel);
    lspSynced.set(rel, text);
    if (tab.text !== text) scheduleLspChange(tab);
  } catch {}
}

function closeLspDocument(rel) {
  state.diagnostics.delete(rel);
  if (state.lspOpen.delete(rel)) lspSend('lsp_close', { root: state.root, rel }).catch(() => {});
}

// Servers announce new messages with an event. The slow timer only notices servers that died.
let lspPollTimer = null;
let lspPolling = false;

function scheduleLspPoll(delay = 15) {
  if (lspPollTimer) return;
  lspPollTimer = setTimeout(async () => {
    lspPollTimer = null;
    if (lspPolling || !state.root) return;
    lspPolling = true;
    try {
      const events = await invoke('lsp_poll', { root: state.root });
      for (const ev of events || []) handleLspEvent(ev);
      if (events?.length) scheduleLspPoll();
    } catch {
    } finally {
      lspPolling = false;
    }
  }, delay);
}

function startLspPolling() {
  if (lspTimer) return;
  listen('tinta-lsp', () => scheduleLspPoll()).catch(() => {});
  listen('tinta-settings', () => document.hasFocus() && showSettings()).catch(() => {});
  scheduleLspPoll();
  lspTimer = setInterval(() => {
    if (state.lspOpen.size) scheduleLspPoll();
  }, 2000);
}

function handleLspEvent(ev) {
  if (!ev?.kind) return;
  if (ev.token != null) {
    const settle = state.lspWaiters.get(ev.token);
    if (!settle) return;
    const result = ev.kind === 'completion' ? ev : ev.entry ?? ev.actions ?? ev.result;
    if (ev.message || result?.Err) settle(ev.message || result.Err);
    else settle(null, result && 'Ok' in result ? result.Ok : result);
    return;
  }
  if (ev.kind === 'diagnostics') {
    state.diagnostics.set(ev.rel, ev.diagnostics || []);
    if (state.settings.sidebarTab === 'problems') renderSidebar();
    else renderProblemBadge();
    renderStatusBar();
    const tab = allTabs().find((t) => t.rel === ev.rel);
    const group = groupOfTab(tab);
    if (group && groupDom[group].viewTabId === tab.id) applyDiagnosticsForTab(tab, groupDom[group].view);
  } else if (ev.kind === 'serverUnavailable') {
    onLspServerGone(ev);
  } else if (ev.kind === 'serverError') {
    console.warn('LSP server error', ev);
  }
}

const lspRestarts = new Map();

function onLspServerGone(ev) {
  const affected = [...state.lspOpen].filter((rel) => lspLanguage(rel) === ev.language);
  for (const rel of affected) {
    state.lspOpen.delete(rel);
    state.diagnostics.delete(rel);
  }
  for (const settle of [...state.lspWaiters.values()]) settle(null, null);
  renderSidebar();
  renderStatusBar();
  const first = !state.lspUnavailable.has(ev.language);
  state.lspUnavailable.set(ev.language, ev.message || ev.command);
  if (!String(ev.message).startsWith('server exited')) {
    if (!first) return;
    const reason = /^initialize failed: (.+)/s.exec(ev.message)?.[1];
    if (reason) showError(`Code help for ${languageName(ev.language)} is not available, because its language server could not start.`, reason, 9000);
    else setStatus(`No language server for ${languageName(ev.language)}, so suggestions are basic`);
    return;
  }
  const count = (lspRestarts.get(ev.language) || 0) + 1;
  lspRestarts.set(ev.language, count);
  if (count > 3) {
    toast(`Code help for ${languageName(ev.language)} is off, because its language server keeps stopping`, 'error', 9000, { label: 'Restart', fn: () => restartLsp(ev.language) });
    return;
  }
  setStatus(`The ${languageName(ev.language)} language server stopped. Starting it again…`);
  setTimeout(() => restartLsp(ev.language, false), 1500 * count);
}

async function restartLsp(language, manual = true) {
  if (!language) {
    toast('There is no code help for this kind of file');
    return;
  }
  if (manual) lspRestarts.delete(language);
  for (const rel of [...state.lspOpen]) if (lspLanguage(rel) === language) closeLspDocument(rel);
  await lspSend('lsp_restart', { root: state.root, language }).catch(() => {});
  state.lspUnavailable.delete(language);
  await Promise.all(allTabs().filter((t) => lspLanguage(t.rel) === language).map(openLspDocument));
  if (allTabs().some((t) => state.lspOpen.has(t.rel) && lspLanguage(t.rel) === language)) setStatus(`Started the ${languageName(language)} language server`);
}

function kindLabelFromLsp(kind) {
  const map = { 12: 'fn', 6: 'method', 23: 'struct', 5: 'class', 10: 'enum', 11: 'interface', 14: 'const', 13: 'var', 9: 'mod' };
  return map[kind] || 'symbol';
}

/** The open buffers a server request was based on. Its edits only fit if they have not changed. */
function bufferSnapshot() {
  return new Map(allTabs().map((tab) => [tab.rel, tab.text]));
}

/**
 * Applies edits across files, or none of them. Open files change in the editor as one undo step
 * and stay unsaved; closed files are written, and put back if any write fails.
 */
async function applyLspFileEdits(fileEdits, basis) {
  const open = [];
  const closed = [];
  try {
    for (const { rel, edits } of fileEdits || []) {
      const tab = allTabs().find((t) => t.rel === rel);
      if (tab) {
        if (basis && basis.get(rel) !== tab.text) throw new Error(`${rel} changed in the meantime. Try again.`);
        open.push({ tab, text: tab.text, changes: editsToChanges(tab.text, edits) });
      } else {
        const file = await invoke('read_text_file', { root: state.root, rel });
        const text = toEditorText(file.text);
        const next = toDiskText(applyChanges(text, editsToChanges(text, edits)), detectEol(file.text));
        closed.push({ rel, before: file.text, next, mtime: file.mtime });
      }
    }
    const moved = open.find(({ tab, text }) => tab.text !== text);
    if (moved) throw new Error(`${moved.tab.rel} changed in the meantime. Try again.`);
  } catch (err) {
    logError('No files were changed', err);
    return false;
  }
  // Open files change first, while their text is known to match; typing may go on during the writes.
  for (const file of open) {
    updateTab(file.tab, { changes: file.changes });
    file.after = file.tab.text;
  }
  const written = [];
  for (const file of closed) {
    try {
      const stat = await invoke('write_text_file', { root: state.root, rel: file.rel, text: file.next, expectedMtime: file.mtime, createNew: false });
      written.push({ ...file, mtime: stat.mtime });
    } catch (err) {
      const stuck = [];
      for (const { rel, before, mtime } of written) {
        await invoke('write_text_file', { root: state.root, rel, text: before, expectedMtime: mtime, createNew: false }).catch(() => stuck.push(rel));
      }
      for (const { tab, text, after } of open) {
        if (tab.text === after) setTabText(tab, text);
        else stuck.push(tab.rel);
      }
      logError(stuck.length ? `Could not change ${file.rel}, and ${stuck.join(', ')} could not be put back` : `Could not change ${file.rel}, so no files were changed`, err);
      return false;
    }
  }
  if (written.length) refreshGit();
  return true;
}

/** `kind` is definition, type, implementation or declaration. */
async function goToDefinition(kind = 'definition') {
  const tab = activeTab();
  const view = activeEditorView();
  if (!tab || !view) return;
  const byte = view.state.selection.main.head;
  try {
    if (state.lspOpen.has(tab.rel)) {
      const found = await lspRequest('lsp_definition', { rel: tab.rel, text: tab.text, byte, kind });
      if (found?.length === 1) {
        const { rel, range } = found[0];
        await goTo(rel, range.start.line, range.start.character);
        return;
      }
      if (found?.length) {
        openLocationsPalette(found, 'Definitions');
        return;
      }
    }
    if (kind !== 'definition') {
      toast(`No ${kind} found`);
      return;
    }
    // Fallback: search workspace symbols for the identifier under the cursor.
    const ident = await invoke('heuristic_identifier_at', { text: tab.text, caret: byte });
    if (!ident) {
      toast('Put the cursor on a name first');
      return;
    }
    const hits = await invoke('workspace_symbols', { root: state.root, query: ident.name });
    const match = hits.find((h) => h.name === ident.name);
    if (match) await goTo(match.rel, match.line, match.col, match.name.length);
    else toast(`No definition found for ${ident.name}`);
  } catch (err) {
    logError('Could not go to the definition', err);
  }
}

async function findReferences() {
  const tab = activeTab();
  const view = activeEditorView();
  if (!tab || !view) return;
  const { text } = tab;
  const byte = view.state.selection.main.head;
  try {
    if (state.lspOpen.has(tab.rel)) {
      const found = await lspRequest('lsp_references', { rel: tab.rel, text, byte });
      if (found?.length) {
        openLocationsPalette(found, 'References');
        return;
      }
    }
    const ident = await invoke('heuristic_identifier_at', { text, caret: byte });
    const occurrences = ident ? await invoke('heuristic_rename_occurrences', { text, rel: tab.rel, name: ident.name }) : [];
    if (!occurrences.length) {
      toast(ident ? 'No references found' : 'Put the cursor on a name first');
      return;
    }
    openLocationsPalette(occurrences.map((o) => {
      const before = text.slice(0, o.start);
      const line = before.split('\n').length - 1;
      const character = o.start - (before.lastIndexOf('\n') + 1);
      return { rel: tab.rel, range: { start: { line, character }, end: { line, character: character + ident.name.length } } };
    }), 'References in this file');
  } catch (err) {
    logError('Could not find where it is used', err);
  }
}

async function renameSymbol() {
  const tab = activeTab();
  const view = activeEditorView();
  if (!tab || !view) return;
  const { rel, text } = tab;
  const byte = view.state.selection.main.head;
  const basis = bufferSnapshot();
  const ident = await invoke('heuristic_identifier_at', { text, caret: byte }).catch(() => null);
  try {
    if (state.lspOpen.has(rel)) {
      const [prepare, rename] = (await invoke('lsp_rename_support', { root: state.root, rel })) || [];
      if (rename) {
        const target = prepare ? await lspRequest('lsp_prepare_rename', { rel, text, byte }) : { placeholder: '' };
        if (!target) {
          toast('This symbol cannot be renamed', 'error');
          return;
        }
        const old = target.placeholder || ident?.name || '';
        openPrompt({
          title: 'Rename symbol',
          value: old,
          onOk: async (value) => {
            const newName = value.trim();
            if (!newName || newName === old) return;
            const edits = await lspRequest('lsp_rename', { rel, text, byte, newName });
            if (!edits?.length) toast('Nothing was renamed', 'error');
            else if (await applyLspFileEdits(edits, basis)) setStatus(`Renamed in ${edits.length} file${edits.length === 1 ? '' : 's'}`);
          },
        });
        return;
      }
    }
  } catch (err) {
    logError('Could not rename it', err);
    return;
  }
  if (!ident) {
    toast('Put the cursor on a name first');
    return;
  }
  openPrompt({
    title: `Rename ${ident.name}`,
    message: 'Renames matching names in this file only (no language server available).',
    value: ident.name,
    onOk: async (value) => {
      const next = value.trim();
      if (!next || next === ident.name) return;
      const found = await invoke('heuristic_rename_occurrences', { text, rel, name: ident.name });
      if (!findTab(tab.id) || tab.text !== text) {
        toast('The file changed in the meantime. Try again.', 'error');
        return;
      }
      if (!found.length) return;
      updateTab(tab, { changes: found.map((o) => ({ from: o.start, to: o.end, insert: next })) });
      focusActiveEditor();
      setStatus(`Renamed ${found.length} occurrence${found.length === 1 ? '' : 's'}`);
    },
  });
}

async function requestCodeActions(command = 'lsp_code_actions', sourceOnly = false) {
  const tab = activeTab();
  const view = activeEditorView();
  if (!tab || !view) return;
  if (!state.lspOpen.has(tab.rel)) {
    toast('There is no code help for this kind of file');
    return;
  }
  const { from, to } = view.state.selection.main;
  const { text } = tab;
  const basis = bufferSnapshot();
  const organize = command === 'lsp_organize_imports';
  // Servers offer fixes for the diagnostics they are shown.
  const diagnostics = (state.diagnostics.get(tab.rel) || []).filter((d) =>
    positionToOffset(text, d.range.start) <= to && positionToOffset(text, d.range.end) >= from);
  try {
    const args = organize ? { rel: tab.rel, text } : { rel: tab.rel, text, start: from, end: to, diagnostics, sourceOnly };
    const actions = ((await lspRequest(command, args)) || []).filter((a) => a.edits?.length);
    if (!actions.length) {
      toast(organize ? 'Imports are already organized' : 'No suggested fixes here');
    } else if (organize) {
      await applyLspFileEdits(actions[0].edits, basis);
    } else {
      openPalette('actions', actions.map((a) => ({
        label: a.title,
        hint: a.preferred ? 'preferred' : a.kind || '',
        action: () => applyLspFileEdits(a.edits, basis),
      })), 'Suggested fixes…');
    }
  } catch (err) {
    logError('Could not load the suggested fixes', err);
  }
}

async function requestHoverAtCursor() {
  const tab = activeTab();
  const view = activeEditorView();
  if (!tab || !view) return;
  if (!state.lspOpen.has(tab.rel)) {
    toast('There is no code help for this kind of file');
    return;
  }
  const { state: before } = view;
  const pos = before.selection.main.head;
  const content = await hoverContent(tab, pos);
  if (viewOf(tab) !== view || view.state.doc !== before.doc || view.state.selection.main.head !== pos) return;
  if (content) openHover(view, pos, content);
  else setStatus('Nothing to show here');
}

async function hoverContent(tab, pos) {
  if (!tab || tab.kind === 'image' || !state.lspOpen.has(tab.rel)) return null;
  const { text } = tab;
  const hover = await lspRequest('lsp_hover', { rel: tab.rel, text, byte: pos }).catch(() => null);
  if (!hover?.markdown?.trim() || topDialog()) return null;
  const { range } = hover;
  return {
    from: range ? positionToOffset(text, range.start) : null,
    to: range ? positionToOffset(text, range.end) : null,
    render: () => hoverDom(hover.markdown),
  };
}

function hoverDom(markdown) {
  const el = document.createElement('div');
  el.className = 'hover-card';
  el.innerHTML = markdownToSafeHtml(markdown);
  el.onclick = (ev) => {
    const href = ev.target.closest('a')?.getAttribute('href');
    if (href) openRenderedLink(href, el, null);
  };
  return el;
}

/** Closes popovers in every editor. An open completion list takes Escape first. */
function closeEditorPopovers() {
  signatureSeq++; // an answer still on its way must not open it again
  let closed = false;
  for (const { view } of Object.values(groupDom)) {
    // Escape is for the list of suggestions first, but only once there is one.
    if (view && completionStatus(view.state) !== 'active') closed = closePopovers(view) || closed;
  }
  return closed;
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
  if (state.shortcutsOpen || state.settingsOpen) {
    state.shortcutsOpen = false;
    state.settingsOpen = false;
    renderOverlays();
    return true;
  }
  if (state.gitError) {
    closeGitError();
    return true;
  }
  if (state.coverage.popover) {
    state.coverage.popover = false;
    renderOverlays();
    return true;
  }
  return closeEditorPopovers();
}

function onGlobalKeydown(ev) {
  // Enter and Escape can confirm or dismiss a candidate in an input method.
  if (ev.isComposing || ev.keyCode === 229) return;
  const key = ev.key;
  const lower = key.length === 1 ? key.toLowerCase() : key;
  const palette = state.palette;
  if (key === 'Tab' && state.contextMenu) {
    ev.preventDefault();
    closeContextMenu();
    return;
  }
  if (key === 'Tab' && !ev.metaKey && !ev.ctrlKey && trapTab(ev)) return;
  if (palette) {
    if (key === 'Tab' && palette.held) {
      stepPalette(ev.shiftKey ? -1 : 1);
      ev.preventDefault();
      return;
    }
    if (palette.kind === 'tabs' && lower === 'w' && (state.isMac ? ev.metaKey : ev.ctrlKey)) {
      closeListedTab(palette.rows[palette.selected]?.closeId);
      ev.preventDefault();
      return;
    }
    if (key === 'ArrowDown' || key === 'ArrowUp') {
      stepPalette(key === 'ArrowDown' ? 1 : -1);
      ev.preventDefault();
      return;
    }
    if (key === 'Enter' && !ev.target.closest?.('button')) {
      if (!ev.repeat) pickPaletteRow(palette.selected); // held down, it would run on into the next list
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
    if (key === 'Enter' && !ev.target.closest?.('button')) {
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
    } else if (key === 'Enter' && (state.isMac ? ev.metaKey : ev.ctrlKey) && ev.target.id === 'pull-note') {
      ev.preventDefault();
      state.modal.buttons.at(-1).action();
    }
    return;
  }
  if (key === 'Enter' && ['search-query', 'search-include', 'search-exclude'].includes(ev.target.id) && !ev.isComposing) {
    ev.preventDefault();
    runWorkspaceSearch();
    return;
  }
  if (state.contextMenu && ['ArrowDown', 'ArrowUp'].includes(key)) {
    const buttons = [...document.querySelectorAll('.context-menu button')];
    const at = buttons.indexOf(document.activeElement);
    const next = key === 'ArrowDown' ? at + 1 : at < 0 ? -1 : at - 1;
    buttons.at(next % buttons.length)?.focus();
    ev.preventDefault();
    ev.stopPropagation();
    return;
  }
  if (key === 'Escape') {
    if (closeTopOverlay()) {
      ev.preventDefault();
      return;
    }
    if (state.activeView !== 'editor' && !ev.target.closest?.('.sidebar, input, textarea')) {
      ev.preventDefault();
      handleAction('close-view');
      return;
    }
  }
  if (state.shortcutsOpen || state.settingsOpen || state.gitError) return; // these cover the editor
  if (ev.target.id === 'pull-writing') {
    if (key === 'Enter' && (state.isMac ? ev.metaKey : ev.ctrlKey)) {
      ev.preventDefault();
      addPullComment();
      return;
    }
    if (key === 'Escape') {
      ev.preventDefault();
      // What is written stays; an empty box goes away.
      if (ev.target.value.trim()) document.getElementById('view-root').focus({ preventScroll: true });
      else handleAction('pull-cancel');
      return;
    }
  }
  if (state.activeView !== 'editor' && !ev.metaKey && !ev.ctrlKey && !ev.altKey && !ev.shiftKey && !ev.target.closest?.('.sidebar, input, textarea, select, .context-menu')) {
    const run = VIEW_KEYS[lower];
    if (run && (lower === 'n' || lower === 'p' || state.activeView === 'review')) {
      ev.preventDefault();
      run();
      return;
    }
  }
  // Rows that act like buttons answer to the keyboard as well.
  if ((key === 'ArrowDown' || key === 'ArrowUp') && !ev.metaKey && !ev.ctrlKey && !ev.altKey && !ev.shiftKey) {
    // Move through the rows of a result list; Down from the search box enters it.
    const list = ev.target.closest?.('#view-root .panel-scroll') || document.querySelector('#sidebar-panel .panel-scroll');
    const rows = list ? [...list.querySelectorAll(':scope > [data-click]')] : [];
    const at = ev.target.id === 'search-query' && key === 'ArrowDown' ? -1 : rows.indexOf(ev.target);
    const next = rows[at + (key === 'ArrowDown' ? 1 : -1)];
    if (next && (at >= 0 || (ev.target.id === 'search-query' && state.settings.sidebarTab === 'search'))) {
      ev.preventDefault();
      next.focus();
      return;
    }
  }
  if ((key === 'Enter' || key === ' ') && !ev.metaKey && !ev.ctrlKey && ev.target.matches?.('[data-click], [data-patch-line]')) {
    ev.preventDefault();
    ev.target.click();
    return;
  }

  const mod = state.isMac ? ev.metaKey : ev.ctrlKey;
  // Option types symbols on macOS (⌥F is "ƒ"), so read the physical key when it is held.
  const code = /^(?:Key([A-Z])|Digit(\d))$/.exec(ev.code || '');
  let name = lower;
  if (ev.altKey && code) name = (code[1] || code[2]).toLowerCase();
  if (name === ' ' || ev.code === 'Space') name = 'Space';
  if (name === '\\' || ev.code === 'Backslash') name = 'Backslash';
  const chord = `${mod ? 'Mod+' : ''}${ev.ctrlKey && (state.isMac || !mod) ? 'Ctrl+' : ''}${ev.altKey ? 'Alt+' : ''}${ev.shiftKey ? 'Shift+' : ''}${name}`;
  // "+" needs Shift on most layouts.
  const command = SHORTCUTS[chord.replace(/^Mod\+(Shift\+)?\+$|^Mod\+Shift\+=$/, 'Mod+=')];
  if (!state.isMac && ev.altKey && !mod && !ev.shiftKey && (key === 'ArrowLeft' || key === 'ArrowRight')) {
    ev.preventDefault();
    ev.stopPropagation();
    if (key === 'ArrowLeft') goBack();
    else goForward();
    return;
  }
  // The usual keys for tabs on macOS. On Windows these fold code.
  if (state.isMac && mod && ev.shiftKey && !ev.altKey && (ev.code === 'BracketLeft' || ev.code === 'BracketRight')) {
    ev.preventDefault();
    ev.stopPropagation();
    switchTab(ev.code === 'BracketLeft' ? -1 : 1);
    return;
  }
  if (!command) return;
  // Elsewhere the chord belongs to the editor, which adds a line below.
  if (chord === 'Mod+Enter' && ev.target.id !== 'commit-message') return;
  const [run, editorOnly] = Array.isArray(command) ? command : [command, false];
  // Text fields keep their own undo, redo and cursor keys.
  if (editorOnly && ev.target.closest?.('input, textarea, select')) return;
  ev.preventDefault();
  ev.stopPropagation();
  run();
}

const withTab = (fn) => () => {
  const tab = activeTab();
  if (tab) fn(tab);
};

const zoomOr = (zoom, otherwise) => () => {
  if (activeTab()?.kind === 'image') zoomImageActive(zoom);
  else otherwise();
};

function showSidebarTab(tab, focusId = null) {
  state.settings.sidebarTab = tab;
  state.settings.sidebarOpen = true;
  applyDomSettings();
  renderSidebar();
  if (focusId) document.getElementById(focusId)?.focus();
  else if (tab === 'problems') {
    const list = document.getElementById('problem-list');
    (list.querySelector('.problem-row') || list.querySelector('.search-file') || list).focus();
  }
}

/** Chords use Mod for ⌘ on macOS and Ctrl elsewhere. `[fn, true]` only applies outside text fields. */
const SHORTCUTS = {
  'Ctrl+Space': () => { const view = activeEditorView(); if (view) startCompletion(view); },
  'Mod+Space': () => { const view = activeEditorView(); if (view && !state.isMac) startCompletion(view); },
  F1: () => openCommandPalette(),
  F2: [() => renameSymbol(), true],
  F8: () => goToProblem(1),
  'Shift+F8': () => goToProblem(-1),
  'Alt+F3': () => goToChange(1),
  'Alt+Shift+F3': () => goToChange(-1),
  // On macOS ⌥ with an arrow moves by words, and Ctrl+minus is what other editors use.
  'Ctrl+-': () => state.isMac && goBack(),
  'Ctrl+Shift+_': () => state.isMac && goForward(),
  'Ctrl+Shift+-': () => state.isMac && goForward(),
  F12: () => goToDefinition(),
  'Shift+F12': () => findReferences(),
  'Alt+Shift+f': () => formatTab(activeTab()),
  'Mod+Alt+Shift+f': () => formatTab(activeTab()),
  'Mod+Alt+f': () => findInActive(true),
  'Mod+f': () => findInActive(),
  'Mod+Shift+f': () => searchEverywhere(),
  F4: () => stepSearchHit(1),
  'Shift+F4': () => stepSearchHit(-1),
  'Mod+Shift+e': () => showSidebarTab('files', 'tree-list'),
  'Mod+Shift+m': () => showSidebarTab('problems'),
  'Mod+p': () => openQuickOpen(),
  'Mod+Shift+p': () => openCommandPalette(),
  'Mod+o': () => chooseOpenFile(),
  'Mod+Shift+o': () => openFileSymbols(),
  'Mod+n': () => newNote(),
  'Mod+Alt+n': () => promptNewFile(''),
  'Mod+Shift+n': () => openInNewWindow(null),
  'Mod+s': withTab((tab) => saveTab(tab)),
  'Mod+Shift+s': withTab((tab) => saveTabAs(tab)),
  'Mod+Alt+s': () => saveAll(),
  'Mod+t': () => openWorkspaceSymbols(),
  'Mod+Shift+t': () => reopenClosedTab(),
  'Mod+w': withTab((tab) => closeTab(tab.id)),
  'Mod+b': () => toggleSidebar(),
  'Mod+Backslash': () => toggleSplit(),
  // Ctrl+G goes to a line everywhere; on macOS ⌘G is free to repeat the search, as in other apps.
  'Ctrl+g': () => promptGotoLine(),
  'Mod+g': () => (state.isMac ? findAgain(findNext) || findInActive() : promptGotoLine()),
  'Mod+Shift+g': () => findAgain(findPrevious),
  F3: () => findAgain(findNext) || findInActive(),
  'Shift+F3': () => findAgain(findPrevious),
  'Mod+,': () => showSettings(),
  'Mod+i': [() => requestHoverAtCursor(), true],
  'Mod+.': () => requestCodeActions(),
  'Mod+Enter': () => commitChanges(),
  'Mod+Alt+z': () => undoWorkspaceReplace(),
  'Mod+Alt+Shift+z': () => redoWorkspaceReplace(),
  'Mod+z': [() => editorCommand(undo), true],
  'Mod+Shift+z': [() => editorCommand(redo), true],
  'Mod+y': [() => editorCommand(redo), true],
  'Mod+d': [() => editorCommand(selectNextOccurrence), true],
  'Mod+/': [() => editorCommand(toggleComment), true],
  'Mod+Shift+k': [() => editorCommand(deleteLine), true],
  'Mod+Alt+ArrowUp': [() => editorCommand(addCursorAbove), true],
  'Mod+Alt+ArrowDown': [() => editorCommand(addCursorBelow), true],
  'Alt+Shift+ArrowUp': [() => editorCommand(copyLineUp), true],
  'Alt+Shift+ArrowDown': [() => editorCommand(copyLineDown), true],
  'Alt+ArrowUp': [() => editorCommand(moveLineUp), true],
  'Alt+ArrowDown': [() => editorCommand(moveLineDown), true],
  'Mod+=': zoomOr('in', () => adjustFont(1)),
  'Mod+-': zoomOr('out', () => adjustFont(-1)),
  'Mod+0': zoomOr('fit', () => {
    state.settings.fontSize = 13;
    applyDomSettings();
    renderStatusBar();
    scheduleSessionSave();
  }),
  'Ctrl+Tab': () => openTabList(true),
  'Ctrl+Shift+Tab': () => openTabList(true, -1),
  'Mod+Tab': () => openTabList(true),
  'Mod+Shift+Tab': () => openTabList(true, -1),
  'Mod+Shift+a': () => openTabList(),
  'Ctrl+PageDown': () => switchTab(1),
  'Ctrl+PageUp': () => switchTab(-1),
  'Mod+PageDown': () => switchTab(1),
  'Mod+PageUp': () => switchTab(-1),
};
for (let n = 1; n <= 9; n++) {
  const open = () => {
    const { tabs } = state.groups[state.activeGroup];
    const tab = n === 9 ? tabs.at(-1) : tabs[n - 1];
    if (tab) activateTab(state.activeGroup, tab.id);
  };
  SHORTCUTS[`Mod+${n}`] = n === 1 ? zoomOr('actual', open) : open;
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

/** Saves the session and settles unsaved work. Resolves false when the user cancels. */
async function prepareToClose() {
  const safe = await confirmDirty();
  if (!safe) return false;
  discardDrafts = safe === 'discard';
  const [kept] = await Promise.all([saveNotesNow(), saveSessionNow().catch(() => {}), saveDraftsNow()]);
  if (kept) return true;
  return !!(await ask({
    title: 'Your notes could not be kept',
    message: 'Closing now loses what you last wrote in them. Save them as files, or free some disk space, and try again.',
    buttons: [{ label: 'Cancel', value: null }, { label: 'Close Anyway', kind: 'danger', value: 'close' }],
  }));
}

async function onCloseRequested(ev) {
  if (closeInProgress) return;
  ev.preventDefault();
  if (state.modal?.passive) closeModal();
  if (state.modal || !(await prepareToClose())) return;
  closeInProgress = true;
  try {
    await invoke('close_window', { label: state.windowId });
  } catch {
    await getCurrentWindow().close().catch(() => {});
  }
}

/** Quit asks every window; the app only exits once all of them have answered. */
async function onQuitRequested() {
  if (state.modal?.passive) closeModal();
  const ready = !state.modal && (await prepareToClose());
  invoke('answer_quit', { ready }).catch(() => {});
}

function onQuitCancelled() {
  if (!discardDrafts) return;
  discardDrafts = false;
  scheduleDraftSave();
}

/** Settles once the two main fonts are ready, so the first screen is not drawn twice. Never holds it up for long. */
function fontsReady() {
  const fonts = ['Geist Variable', 'Geist Mono Variable'].map((name) => document.fonts.load(`13px "${name}"`, 'a'));
  return Promise.race([Promise.allSettled(fonts), new Promise((done) => { setTimeout(done, 200); })]);
}

async function boot() {
  const fonts = fontsReady();
  try {
    const bootInfo = window.__TINTA_BOOT__ || null;
    const [info, platform, version] = await Promise.all([
      bootInfo?.root ? { root: bootInfo.root, openRel: bootInfo.openRel ?? null } : invoke('launch_info'),
      invoke('platform_name').catch(() => (navigator.platform.toLowerCase().includes('mac') ? 'macos' : 'linux')),
      invoke('app_version').catch(() => ''),
    ]);
    state.windowId = bootInfo?.windowId || 'main';
    state.root = info.root;
    state.launchOpenRel = info.openRel || null;
    state.platform = platform;
    state.projectName = fullPath().name(state.root);
    state.isMac = platform === 'macos';
    state.modLabel = state.isMac ? '⌘' : 'Ctrl+';
    state.version = version;

    // Everything the first screen needs is asked for at once.
    const { root, windowId } = state;
    const homeLoad = state.platform === 'windows' ? null : invoke('home_dir').catch(() => null);
    const treeLoad = invoke('list_tree', { root });
    const trustLoad = invoke('folder_trusted', { root });
    const gitLoad = invoke('git_status', { root });
    const draftsLoad = invoke('load_drafts', { windowId, root }).catch(() => null);
    const notesLoad = invoke('load_notes', { windowId });
    for (const load of [treeLoad, trustLoad, gitLoad, notesLoad]) load.catch(() => {}); // handled where they are awaited
    const loaded = await invoke('load_state', { windowId, root });
    state.home = await homeLoad;
    await fonts;
    applySettingsFromSaved(loaded.settings);
    state.recents = { files: loaded.recentFiles || [], folders: loaded.recentFolders || [] };
    state.windowPlacement = loaded.settings?.windowPlacement || null;

    createShell();
    wireSidebarGrip();
    applyDomSettings();

    // The macOS window buttons leave the top bar in full screen, and so does the space kept for them.
    const noteFullscreen = () => document.getElementById('app').classList.toggle('fullscreen', window.innerHeight >= window.screen.height);
    noteFullscreen();
    window.addEventListener('resize', noteFullscreen);

    const win = getCurrentWindow();
    if (win && typeof win.onCloseRequested === 'function') {
      win.onCloseRequested(onCloseRequested).catch(() => {});
    }
    listen('tinta-quit', onQuitRequested)
      .then(() => listen('tinta-quit-cancelled', onQuitCancelled))
      .then(() => invoke('guard_quit'))
      .catch(() => {});

    // The open files and the file list do not wait for each other.
    const treeShown = Promise.all([treeLoad, trustLoad]).then(([tree, trusted]) => {
      state.tree = tree.entries;
      state.treeTruncated = tree.truncated;
      state.treeLoading = false;
      state.trusted = trusted;
      renderSidebar();
    });
    treeShown.catch(() => {});
    await loadNotes(notesLoad);
    await restoreSession(loaded.settings);
    placeOtherNotes();
    if (!allTabs().length) renderEditorGroups();
    await treeShown;
    showTreeSelection();
    await restoreDrafts(draftsLoad);
    await Promise.all([restoreReplaceUndo(), refreshGit(gitLoad), startCoverage()]);
    renderStatusBar();

    startLspPolling();

    let tick = 0;
    setInterval(() => {
      if (!state.root || state.gitBusy || document.hidden) return;
      // Another app is in front, so there is no hurry.
      if (!document.hasFocus() && ++tick % 4) return;
      refreshGit();
      checkDisk();
      fetchQuietly();
      if (state.settings.sidebarOpen && state.settings.sidebarTab === 'scm') loadPulls();
      const ago = document.getElementById('fetched-ago');
      if (ago && state.git?.lastFetch) ago.textContent = timeAgo(state.git.lastFetch);
    }, 4500);
    window.addEventListener('focus', () => {
      if (state.gitBusy) return;
      refreshGit();
      checkDisk();
      refreshTree();
      refreshStyles();
      refreshSearchResults(); // files that are not open may have changed too
    });
    setInterval(() => {
      if (!state.coverage.reportPath || state.coverage.loading || document.hidden) return;
      const { root } = state;
      const path = state.coverage.reportPath;
      invoke('coverage_modified', { path })
        .then((modified) => (modified && modified !== state.coverage.data?.modifiedMs ? invoke('coverage_load', { root, path }) : null))
        .then((data) => {
          if (!data || root !== state.root) return;
          if (data.modifiedMs !== state.coverage.data?.modifiedMs) {
            applyCoverageData(data);
            setStatus('Coverage report reloaded');
          }
        })
        .catch(() => {});
    }, 7000);
    setInterval(() => saveSessionNow().catch(() => {}), 15000);

    if (state.windowId === 'main') {
      setTimeout(() => {
        invoke('restore_windows').catch(() => {});
      }, 500);
    }
    setTimeout(() => {
      if (document.activeElement === document.body) focusActiveEditor();
      state.booted = true;
      askTrust();
    }, 60);
  } catch (err) {
    console.error('Boot failed', err);
    invoke('frontend_log', { message: 'boot failed: ' + errMessage(err) }).catch(() => {});
    const app = document.getElementById('app');
    app.innerHTML = `<div style="padding:32px;color:var(--danger);font-family:var(--font-ui)"><h2>Tinta could not start</h2><p>Close Tinta and open it again. If this keeps happening, the text below helps to find out why.</p><pre>${escapeHtml(errMessage(err))}</pre></div>`;
  }
}

// The browser tests set this flag to inspect the app; the app itself never does.
if (window.__TINTA_TEST__) window.__tinta = { state, openFile, saveTab, handleAction, refreshGit, checkDisk, toast };

boot();
