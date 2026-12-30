// End-to-end UI regression suite. Loads the bundled Tauri frontend in a real Chromium
// browser with a mocked Tauri IPC backend and drives the core README workflows.
import http from 'node:http';
import { existsSync, readFileSync, statSync } from 'node:fs';
import { extname, join, resolve, dirname } from 'node:path';
import { fileURLToPath } from 'node:url';
import assert from 'node:assert/strict';
import { chromium } from 'playwright';

const ROOT = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const DIST = resolve(ROOT, 'dist');

const MIME = {
  '.html': 'text/html; charset=utf-8',
  '.js': 'text/javascript; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.woff': 'font/woff',
  '.woff2': 'font/woff2',
  '.ttf': 'font/ttf',
  '.svg': 'image/svg+xml',
  '.png': 'image/png',
};

function serveDist() {
  return new Promise((resolveServer) => {
    const server = http.createServer((req, res) => {
      const urlPath = decodeURIComponent((req.url || '/').split('?')[0]);
      if (urlPath === '/favicon.ico') {
        res.writeHead(204).end();
        return;
      }
      const relPath = urlPath.replace(/^\/+/, '');
      let file = join(DIST, relPath || 'index.html');
      if (!file.startsWith(DIST)) {
        res.writeHead(403).end();
        return;
      }
      if (!existsSync(file) || !statSync(file).isFile()) {
        res.writeHead(404).end('not found');
        return;
      }
      res.writeHead(200, { 'Content-Type': MIME[extname(file)] || 'application/octet-stream' });
      res.end(readFileSync(file));
    });
    server.listen(0, '127.0.0.1', () => {
      const { port } = server.address();
      resolveServer({ server, url: `http://127.0.0.1:${port}/` });
    });
  });
}

async function launchBrowser() {
  const candidates = [
    process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE,
    '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',
    '/Applications/Chromium.app/Contents/MacOS/Chromium',
    '/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge',
    'C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe',
    'C:\\Program Files (x86)\\Google\\Chrome\\Application\\chrome.exe',
    '/usr/bin/google-chrome',
    '/usr/bin/chromium',
    '/usr/bin/chromium-browser',
  ].filter(Boolean);
  for (const path of candidates) {
    if (!existsSync(path)) continue;
    try {
      return await chromium.launch({ headless: true, executablePath: path, args: ['--no-sandbox'] });
    } catch {}
  }
  try {
    return await chromium.launch({ headless: true, args: ['--no-sandbox'] });
  } catch {}
  try {
    return await chromium.launch({ channel: 'chrome', headless: true, args: ['--no-sandbox'] });
  } catch {}
  return null;
}

function mockInitScript(hostPlatform) {
  const E2E = {
    files: {
      'note.txt': 'alpha\nneedle here\nthird line\n',
      'README.md': '# Demo\n\n| A | B |\n|---|---|\n| 1 | 2 |\n\n[Link](https://example.com)\n\n```mermaid\ngraph TD; A-->B;\n```\n',
      'src/main.rs': 'fn main() {\n    println!("needle");\n}\n',
      'img.png': 'binary',
      'icon.svg': '<svg xmlns="http://www.w3.org/2000/svg" width="20" height="20"><rect width="20" height="20" fill="red"/></svg>\n',
    },
    media: {
      'img.png': {
        mime: 'image/png',
        base64:
          'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=',
        size: 68,
      },
    },
    calls: [],
    savedStates: [],
    frontendLogs: [],
    lspEvents: [
      {
        kind: 'diagnostics',
        language: 'rust',
        rel: 'note.txt',
        version: null,
        diagnostics: [
          {
            range: { start: { line: 1, character: 0 }, end: { line: 1, character: 6 } },
            severity: 'error',
            message: 'mock diagnostic',
            source: 'e2e',
            code: null,
          },
        ],
      },
    ],
    heldSearch: false,
    finishSearch: null,
    cancelledSearches: [],
    replaceBefore: null,
    operation: '',
    conflicts: [],
    recent: { files: [], folders: [] },
    commits: [
      { hash: 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa', short: 'aaaaaaa', author: 'Alice', email: 'a@example.com', date: '2026-01-01T10:00:00+00:00', subject: 'Initial commit', parents: [], refs: 'HEAD -> main' },
      { hash: 'bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb', short: 'bbbbbbb', author: 'Bob', email: 'b@example.com', date: '2026-01-02T10:00:00+00:00', subject: 'Second feature', parents: ['aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa'], refs: '' },
    ],
  };
  window.__E2E__ = E2E;

  const tree = () => {
    const dirs = new Set();
    const out = [];
    for (const rel of Object.keys(E2E.files)) {
      const parts = rel.split('/');
      for (let i = 1; i < parts.length; i++) {
        const dir = parts.slice(0, i).join('/');
        if (!dirs.has(dir)) {
          dirs.add(dir);
          out.push({ rel: dir, name: parts[i - 1], isDir: true, depth: i - 1 });
        }
      }
      out.push({ rel, name: parts[parts.length - 1], isDir: false, depth: parts.length - 1 });
    }
    return out;
  };
  const settings = {
    fontSize: 13,
    sidebarW: 264,
    sidebarOpen: true,
    sidebarTab: 'files',
    splitRatio: 0.5,
    darkOverride: true,
    scrollSync: true,
    wordWrap: false,
    minimap: null,
    indentWidth: 4,
    useTabs: false,
    searchMaxFiles: 3000,
    searchMaxHits: 200,
    autoSave: false,
    pullMode: 'ff-only',
    pushOptions: '',
    coverageReport: null,
    openFiles: [],
    activeFile: null,
    rightOpenFiles: [],
    rightActiveFile: null,
    activeGroup: 'left',
    root: '/ws',
    sessionSaved: true,
    tabLayouts: [],
    windowPlacement: null,
  };
  const gitStatus = () => ({
    isRepo: true,
    branch: 'main',
    detached: false,
    ahead: 1,
    behind: 0,
    changes: [
      { rel: 'note.txt', oldRel: null, status: 'M ', staged: true, unstaged: false, conflicted: false },
      { rel: 'README.md', oldRel: null, status: ' M', staged: false, unstaged: true, conflicted: false },
      ...E2E.conflicts,
    ],
    staged: [{ rel: 'note.txt', oldRel: null, status: 'M', staged: true, unstaged: false, conflicted: false }],
    unstaged: [{ rel: 'README.md', oldRel: null, status: 'M', staged: false, unstaged: true, conflicted: false }],
    conflicts: E2E.conflicts,
    operation: E2E.operation,
    branches: [
      { name: 'main', current: true, shortHash: 'aaaaaaa', subject: 'Initial commit' },
      { name: 'feature', current: false, shortHash: 'bbbbbbb', subject: 'Second feature' },
    ],
    rebaseTodo: [],
    root: '/ws',
  });
  const coverage = () => ({
    path: '/ws/coverage/lcov.info',
    label: 'coverage/lcov.info',
    modifiedMs: 1234,
    bytes: 120,
    summary: { linesTotal: 3, linesHit: 2, branchesTotal: 2, branchesHit: 1 },
    files: [
      {
        rel: 'note.txt',
        summary: { linesTotal: 3, linesHit: 2, branchesTotal: 2, branchesHit: 1 },
        lines: [
          { line: 1, hits: 3, state: 'covered', branchesHit: null, branchesTotal: null, detail: 'Line 1: covered · 3 hits' },
          { line: 2, hits: 0, state: 'uncovered', branchesHit: null, branchesTotal: null, detail: 'Line 2: uncovered · 0 hits' },
          { line: 3, hits: 2, state: 'partial', branchesHit: 1, branchesTotal: 2, detail: 'Line 3: partial · 2 hits · branches 1/2' },
        ],
      },
    ],
  });

  let callbackSeq = 1;
  const callbacks = new Map();

  const invokeMock = async (cmd, args = {}) => {
    E2E.calls.push({ cmd, args: JSON.parse(JSON.stringify(args ?? {})) });
    switch (cmd) {
      case 'app_version':
        return '0.1.0';
      case 'platform_name':
        return hostPlatform === 'darwin' ? 'macos' : 'windows';
      case 'launch_info':
        return { root: '/ws', openRel: 'note.txt', readOnly: false };
      case 'load_state':
        return {
          settings,
          recentFiles: ['/ws/note.txt'],
          recentFolders: ['/ws'],
          statePath: '/tmp/state.conf',
          windowId: args.windowId || 'main',
          root: '/ws',
        };
      case 'save_state':
        E2E.savedStates.push(args.state);
        return null;
      case 'list_tree':
      case 'list_files':
        return tree();
      case 'read_text_file': {
        if (!(args.rel in E2E.files)) throw new Error(`missing ${args.rel}`);
        const text = E2E.files[args.rel];
        return { rel: args.rel, text, mtime: 1000, size: text.length };
      }
      case 'write_text_file': {
        E2E.files[args.rel] = args.text;
        return { exists: true, isDir: false, isFile: true, mtime: 2000, size: args.text.length };
      }
      case 'read_media':
        return { rel: args.rel, ...E2E.media[args.rel] };
      case 'file_stat':
        return { exists: args.rel in E2E.files, isDir: false, isFile: args.rel in E2E.files, mtime: 1000, size: 10 };
      case 'git_status':
        return gitStatus();
      case 'git_diff':
        return 'diff --git a/note.txt b/note.txt\n--- a/note.txt\n+++ b/note.txt\n@@ -1,2 +1,2 @@\n alpha\n-needle here\n+needle changed\n';
      case 'git_diff_range':
        return '--- a/note.txt\n+++ b/note.txt\n@@ -1 +1 @@\n-old\n+new\n';
      case 'git_stage':
      case 'git_unstage':
      case 'git_discard':
      case 'git_fetch':
      case 'git_pull':
      case 'git_push':
      case 'git_checkout':
      case 'git_continue':
      case 'git_abort':
      case 'git_merge':
      case 'git_rebase':
      case 'git_cherry_pick':
      case 'git_revert':
        return { ok: true, output: `${cmd} complete` };
      case 'git_commit':
        return { ok: true, output: '[main abc1234] committed' };
      case 'git_history': {
        const q = (args.query || '').toLowerCase().trim();
        const commits = E2E.commits.filter((c) => !q || `${c.subject} ${c.author} ${c.hash}`.toLowerCase().includes(q));
        return { commits, hasMore: false, query: args.query || '' };
      }
      case 'git_commit_detail': {
        const commit = E2E.commits.find((c) => c.hash === args.hash) || E2E.commits[0];
        return {
          commit,
          patch: 'diff --git a/note.txt b/note.txt\n--- a/note.txt\n+++ b/note.txt\n@@ -1 +1 @@\n-old\n+new\n',
          files: [{ rel: 'note.txt', oldRel: null, status: 'M', staged: true, unstaged: false, conflicted: false }],
        };
      }
      case 'git_commit_file_diff':
        return '--- a/note.txt\n+++ b/note.txt\n@@ -1 +1 @@\n-old\n+new\n';
      case 'git_blame':
        return [{ line: 1, hash: 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa', short: 'aaaaaaa', author: 'Alice', date: '2026-01-01', summary: 'Initial commit', code: 'alpha' }];
      case 'git_file_at_rev':
        return 'alpha\nold line\n';
      case 'git_file_history':
        return E2E.commits;
      case 'git_rev_parse':
        return 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa';
      case 'git_rebase_todo':
        return ['pick aaaaaaa Initial commit'];
      case 'git_write_rebase_todo':
        return null;
      case 'coverage_auto_detect':
        return '/ws/coverage/lcov.info';
      case 'coverage_load':
        return coverage();
      case 'workspace_search': {
        E2E.lastSearchArgs = args;
        if (E2E.heldSearch) {
          E2E.heldSearch = false;
          return new Promise((res) => {
            E2E.finishSearch = res;
          });
        }
        return searchFiles(args.query);
      }
      case 'search_cancel':
        E2E.cancelledSearches.push(args.id);
        return true;
      case 'workspace_replace': {
        E2E.replaceBefore = { ...E2E.files };
        let replacements = 0;
        let filesChanged = 0;
        const rels = [];
        for (const [rel, text] of Object.entries(E2E.files)) {
          if (!/\b(note|main|README)/.test(rel)) continue;
          const next = text.split(args.query).join(args.replacement);
          if (next !== text) {
            replacements += text.split(args.query).length - 1;
            filesChanged++;
            rels.push(rel);
            E2E.files[rel] = next;
          }
        }
        return { filesChanged, replacements, rels, error: null, undoId: filesChanged ? 'undo-1' : null, redoId: null };
      }
      case 'workspace_replace_undo': {
        if (args.undoId !== 'undo-1' || !E2E.replaceBefore) return { filesChanged: 0, replacements: 0, rels: [], error: 'missing', undoId: null, redoId: null };
        const changed = Object.keys(E2E.replaceBefore).filter((rel) => E2E.files[rel] !== E2E.replaceBefore[rel]);
        E2E.files = { ...E2E.replaceBefore };
        return { filesChanged: changed.length, replacements: changed.length, rels: changed, error: null, undoId: null, redoId: 'redo-1' };
      }
      case 'workspace_replace_redo': {
        if (args.redoId !== 'redo-1') return { filesChanged: 0, replacements: 0, rels: [], error: 'missing', undoId: null, redoId: null };
        const changed = Object.keys(E2E.replaceBefore).filter((rel) => E2E.files[rel] !== E2E.replaceBefore[rel]);
        E2E.files = { ...E2E.replaceBefore };
        let replacements = 0;
        for (const [rel, text] of Object.entries(E2E.files)) {
          if (!text.includes('alpha')) continue;
          const next = text.split('alpha').join('beta');
          if (next !== text) {
            replacements += text.split('alpha').length - 1;
            E2E.files[rel] = next;
          }
        }
        return { filesChanged: changed.length || 1, replacements, rels: changed, error: null, undoId: 'undo-1', redoId: null };
      }
      case 'format_document':
        if (args.rel.endsWith('.rs')) throw new Error('No formatter available for this file');
        return { text: args.text.trimEnd() + '\n', source: 'builtin', formatter: null };
      case 'heuristic_context': {
        const text = args.text;
        const pos = args.focus;
        let start = pos;
        while (start > 0 && /[\w$]/.test(text[start - 1])) start--;
        const prefix = text.slice(start, pos);
        return { start, end: pos, prefix };
      }
      case 'heuristic_completions':
        return [{ label: 'println', detail: 'macro', kind: 'snippet', insertText: 'println!()' }];
      case 'heuristic_symbols':
        return [{ name: 'main', kind: 'fn', line: 0, col: 0, byte: 0 }];
      case 'heuristic_signature':
        return null;
      case 'heuristic_identifier_at':
        return { start: 0, end: 5, name: 'alpha' };
      case 'heuristic_rename_occurrences':
        return [];
      case 'markdown_anchors':
        return [];
      case 'workspace_symbols':
        return [{ rel: 'src/main.rs', name: 'main', kind: 'fn', line: 0, col: 0 }];
      case 'get_window_placement':
        return '0,0,1180,760,1,0,0';
      case 'apply_window_placement':
      case 'open_external':
      case 'reveal_in_file_manager':
      case 'focus_window':
      case 'close_window':
      case 'unregister_editor_window':
        return null;
      case 'record_recent_file':
      case 'record_recent_folder':
        return E2E.recent;
      case 'clear_recents':
        E2E.recent = { files: [], folders: [] };
        return E2E.recent;
      case 'restore_windows':
        return [];
      case 'pick_file':
      case 'pick_folder':
        return null;
      case 'open_editor_window':
        return 'secondary-1';
      case 'frontend_log':
        E2E.frontendLogs.push(args.message);
        return null;
      case 'lsp_poll':
        return E2E.lspEvents.splice(0);
      case 'lsp_open':
        return args.rel === 'src/main.rs';
      case 'lsp_change':
      case 'lsp_save':
        return true;
      case 'lsp_completion': {
        E2E.lspEvents.push({
          kind: 'completion',
          token: args.token,
          language: 'rust',
          rel: args.rel,
          entries: [
            {
              label: 'lsp_macro',
              detail: 'from language server',
              kindLabel: 'function',
              insertText: 'lsp_macro',
              isSnippet: false,
              filterText: null,
              sortText: null,
              editRange: null,
              documentation: null,
              deprecated: false,
              preselect: false,
            },
          ],
        });
        return true;
      }
      case 'lsp_hover':
        E2E.lspEvents.push({
          kind: 'hover',
          token: args.token,
          language: 'rust',
          rel: args.rel,
          result: { Ok: { markdown: '**lsp hover** details', range: null } },
        });
        return true;
      case 'lsp_definition':
        E2E.lspEvents.push({
          kind: 'definition',
          token: args.token,
          language: 'rust',
          rel: args.rel,
          result: {
            Ok: [
              {
                rel: 'note.txt',
                range: { start: { line: 1, character: 0 }, end: { line: 1, character: 6 } },
              },
            ],
          },
        });
        return true;
      case 'lsp_references':
        E2E.lspEvents.push({
          kind: 'references',
          token: args.token,
          language: 'rust',
          rel: args.rel,
          result: {
            Ok: [
              { rel: 'src/main.rs', range: { start: { line: 0, character: 3 }, end: { line: 0, character: 7 } } },
              { rel: 'note.txt', range: { start: { line: 1, character: 0 }, end: { line: 1, character: 6 } } },
            ],
          },
        });
        return true;
      case 'lsp_rename_support':
        return [true, true];
      case 'lsp_prepare_rename':
        E2E.lspEvents.push({
          kind: 'prepareRename',
          token: args.token,
          language: 'rust',
          rel: args.rel,
          result: { Ok: { range: { start: { line: 0, character: 3 }, end: { line: 0, character: 7 } }, placeholder: 'main', defaultBehavior: false } },
        });
        return true;
      case 'lsp_rename':
        E2E.lspEvents.push({
          kind: 'rename',
          token: args.token,
          language: 'rust',
          rel: args.rel,
          result: {
            Ok: [
              {
                rel: args.rel,
                edits: [
                  {
                    range: { start: { line: 0, character: 3 }, end: { line: 0, character: 7 } },
                    newText: args.newName,
                  },
                ],
              },
            ],
          },
        });
        return true;
      case 'lsp_formatting':
        E2E.lspEvents.push({
          kind: 'formatting',
          token: args.token,
          language: 'rust',
          rel: args.rel,
          result: {
            Ok: [
              {
                range: { start: { line: 0, character: 0 }, end: { line: 999, character: 0 } },
                newText: 'fn main() {\n    println!("formatted");\n}\n',
              },
            ],
          },
        });
        return true;
      case 'lsp_code_actions':
        E2E.lspEvents.push({
          kind: 'codeActions',
          token: args.token,
          language: 'rust',
          rel: args.rel,
          result: {
            Ok: [
              {
                title: 'Fix with mock',
                kind: 'quickfix',
                preferred: true,
                edits: [
                  {
                    rel: args.rel,
                    edits: [
                      {
                        range: { start: { line: 0, character: 0 }, end: { line: 999, character: 0 } },
                        newText: 'fn fixed() {}\n',
                      },
                    ],
                  },
                ],
              },
            ],
          },
        });
        return true;
      case 'lsp_close':
      case 'lsp_shutdown':
      case 'clear_diagnostics':
        return null;
      default:
        if (cmd.startsWith('plugin:event|')) return 1;
        if (cmd.startsWith('plugin:window|')) return null;
        return null;
    }
  };

  const searchFiles = (query) => {
    const hits = [];
    let filesScanned = 0;
    for (const [rel, text] of Object.entries(E2E.files)) {
      if (rel === 'img.png') continue;
      filesScanned++;
      const lines = text.split('\n');
      lines.forEach((line, idx) => {
        const col = line.indexOf(query);
        if (col >= 0) {
          hits.push({ rel, line: idx + 1, column: col + 1, start: col, end: col + query.length, preview: line.trim(), lineText: line });
        }
      });
    }
    return { hits, filesScanned, filesTotal: filesScanned, filesTruncated: false, hitsTruncated: false, cancelled: false, error: null };
  };

  window.__TAURI_INTERNALS__ = {
    metadata: { currentWindow: { label: 'main' } },
    invoke: invokeMock,
    transformCallback(cb, once) {
      const id = callbackSeq++;
      callbacks.set(id, { cb, once });
      return id;
    },
    unregisterCallback(id) {
      callbacks.delete(id);
    },
    convertFileSrc(filePath) {
      return filePath;
    },
  };
}

const MOD = process.platform === 'darwin' ? 'Meta' : 'Control';
const DOC_START = process.platform === 'darwin' ? 'Meta+ArrowUp' : 'Control+Home';
const DOC_END = process.platform === 'darwin' ? 'Meta+ArrowDown' : 'Control+End';

// Typing must never move the editor away from the caret, with or without a live preview, and the
// minimap must follow and drive the editor's scroll position.
async function testScrollStability(browser, url, errors) {
  const page = await browser.newPage({ viewport: { width: 1180, height: 760 } });
  page.on('pageerror', (err) => errors.push(`pageerror: ${err.message}`));
  await page.addInitScript(mockInitScript, process.platform);
  await page.addInitScript(() => {
    const { files } = window.__E2E__;
    files['src/main.rs'] = Array.from({ length: 400 }, (_, i) => `let line_${i} = ${i};`).join('\n');
    files['README.md'] = Array.from({ length: 200 }, (_, i) => (i % 7 ? `para ${i}\n` : `# Head ${i}\n`)).join('\n');
  });
  await page.goto(url);
  await page.waitForSelector('.cm-editor');
  const editorTop = () => page.evaluate(() => document.querySelector('.cm-scroller').scrollTop);
  const caretVisible = () => page.evaluate(() => {
    const caret = document.querySelector('.cm-cursor-primary').getBoundingClientRect();
    const pane = document.querySelector('.cm-scroller').getBoundingClientRect();
    return caret.top >= pane.top && caret.bottom <= pane.bottom;
  });
  // Scrolls to the middle of the file and puts the caret there with a real click.
  const editMiddle = async () => {
    await page.evaluate(() => {
      const scroller = document.querySelector('.cm-scroller');
      scroller.scrollTop = scroller.scrollHeight / 2;
    });
    await page.waitForTimeout(200);
    await page.mouse.click(600, 400);
    const top = await editorTop();
    assert.ok(top > 500, 'editor is scrolled into the file');
    for (const text of ['abc', ' def']) {
      await page.keyboard.type(text);
      await page.waitForTimeout(450); // outlast the preview debounce
      assert.ok(Math.abs((await editorTop()) - top) <= 2, 'editor stays put after typing');
      assert.ok(await caretVisible(), 'caret stays in view after typing');
    }
    return top;
  };

  await page.click('.tree-row[data-rel="src/main.rs"]');
  await page.waitForFunction(() => window.__tinta.state.groups.left.tabs.length === 2);
  const rustTop = await editMiddle();

  // The minimap is on by default, its thumb follows the editor, and clicking it scrolls.
  const thumbTop = () => page.evaluate(() => {
    const thumb = document.querySelector('[data-minimap="left"] .minimap-thumb').getBoundingClientRect();
    return thumb.top - document.querySelector('[data-minimap="left"]').getBoundingClientRect().top;
  });
  assert.ok((await thumbTop()) > 50, 'minimap thumb tracks the scroll position');
  const map = await page.locator('[data-minimap="left"]').boundingBox();
  await page.mouse.click(map.x + 30, map.y + 2);
  await page.waitForFunction(() => document.querySelector('.cm-scroller').scrollTop === 0);
  await page.waitForFunction(() => new DOMMatrix(getComputedStyle(document.querySelector('.minimap-thumb')).transform).f === 0);
  await page.evaluate((top) => (document.querySelector('.cm-scroller').scrollTop = top), rustTop);

  // Markdown source and split view.
  await page.click('.tree-row[data-rel="README.md"]');
  await page.waitForFunction(() => window.__tinta.state.groups.left.tabs.length === 3);
  await editMiddle();
  await page.click('[data-action="tab-view"][data-view="split"]');
  await page.waitForSelector('.preview-pane h1');
  await editMiddle();
  // Scrolling the preview still drives the editor.
  await page.mouse.move(1000, 400);
  await page.mouse.wheel(0, -100000);
  await page.waitForFunction(() => document.querySelector('.cm-scroller').scrollTop === 0);

  // Switching tabs returns to where each file was scrolled.
  await page.locator('.tab-chip .tab-name', { hasText: 'main.rs' }).click();
  await page.waitForTimeout(200);
  assert.ok(Math.abs((await editorTop()) - rustTop) <= 25, 'tab switch restores the scroll position');

  // Middle-click closes a clean tab, but asks first when there are unsaved changes.
  const tabRels = () => page.evaluate(() => window.__tinta.state.groups.left.tabs.map((t) => t.rel));
  await page.locator('.tab-chip', { hasText: 'note.txt' }).click({ button: 'middle' });
  await page.waitForFunction(() => window.__tinta.state.groups.left.tabs.length === 2);
  assert.deepEqual(await tabRels(), ['src/main.rs', 'README.md']);
  await page.locator('.tab-chip', { hasText: 'README.md' }).click({ button: 'middle' });
  await page.waitForSelector('.modal-card');
  assert.deepEqual(await tabRels(), ['src/main.rs', 'README.md'], 'unsaved tab stays open until confirmed');
  await page.close();
}

async function main() {
  const browser = await launchBrowser();
  if (!browser) {
    console.log('e2e: SKIP (no Chromium/Chrome executable available)');
    return;
  }
  const { server, url } = await serveDist();
  const errors = [];
  try {
    await testScrollStability(browser, url, errors);
    const page = await browser.newPage({ viewport: { width: 1180, height: 760 } });
    page.on('pageerror', (err) => errors.push(`pageerror: ${err.message}`));
    await page.addInitScript(mockInitScript, process.platform);
    await page.goto(url);
    await page.waitForSelector('.cm-editor', { timeout: 10000 });
    await page.waitForSelector('.tree-row');

    // 0. The bundled stylesheet is loaded and lays out the shell: the sidebar sits beside the
    // editor, and the status bar is pinned to the bottom of the window.
    const layout = await page.evaluate(() => {
      const box = (sel) => document.querySelector(sel).getBoundingClientRect().toJSON();
      return {
        display: getComputedStyle(document.getElementById('app')).display,
        sidebar: box('.sidebar'),
        editor: box('.cm-editor'),
        status: box('.statusbar'),
        height: window.innerHeight,
      };
    });
    assert.equal(layout.display, 'flex', 'app.css is loaded');
    assert.ok(layout.editor.left >= layout.sidebar.right, 'editor sits beside the sidebar');
    assert.ok(Math.abs(layout.status.bottom - layout.height) <= 1, 'status bar is pinned to the bottom');

    // Theme colors reach both the editor gutter and cards mounted on <body>.
    const colors = await page.evaluate(() => {
      const card = document.createElement('div');
      card.className = 'hover-card';
      document.body.appendChild(card);
      const bg = (el) => getComputedStyle(el).backgroundColor;
      const result = { card: bg(card), gutter: bg(document.querySelector('.cm-gutters')), app: bg(document.getElementById('app')) };
      card.remove();
      return result;
    });
    assert.notEqual(colors.card, 'rgba(0, 0, 0, 0)', 'hover card has a themed background');
    assert.equal(colors.gutter, colors.app, 'editor gutter follows the app theme');

    // 1. Boot: workspace title, restored file tab, tree, coverage markers, diagnostics.
    assert.match(await page.textContent('#project-title'), /ws/);
    assert.ok((await page.locator('.tab-chip').count()) >= 1, 'note.txt tab opens on launch');
    await page.waitForSelector('.cm-coverage-gutter .gutter-marker');
    const markerTitles = await page.locator('.cm-coverage-gutter .gutter-marker').evaluateAll((els) => els.map((e) => e.title));
    assert.ok(markerTitles.some((t) => t.includes('Line 1: covered')), 'covered marker title');
    assert.ok(markerTitles.some((t) => t.includes('Line 2: uncovered')), 'uncovered marker title');
    assert.ok(markerTitles.some((t) => t.includes('Line 3: partial') && t.includes('branches 1/2')), 'partial marker branch detail');
    await page.waitForFunction(() => window.__tinta.state.diagnostics.get('note.txt')?.length === 1);
    await page.click('[data-action="sidebar-tab"][data-tab="problems"]');
    await page.waitForSelector('.problem-row');
    assert.match(await page.textContent('.problem-row'), /mock diagnostic/);

    // 2. Editor typing and save.
    await page.click('.cm-content');
    await page.keyboard.press('End');
    await page.keyboard.type(' more');
    await page.waitForFunction(() => window.__tinta.state.groups.left.tabs[0].dirty === true);
    await page.keyboard.press(`${MOD}+s`);
    await page.waitForFunction(() => window.__E2E__.files['note.txt'].includes('more'));
    assert.equal(await page.evaluate(() => window.__tinta.state.groups.left.tabs[0].dirty), false);

    // 3. Command palette toggles theme.
    await page.keyboard.press(`${MOD}+Shift+P`);
    await page.waitForSelector('#palette-input');
    await page.fill('#palette-input', 'Toggle Sidebar');
    await page.waitForFunction(() => document.querySelector('.palette-row .label')?.textContent.includes('Toggle Sidebar'));
    assert.equal(await page.textContent('.palette-row .hint'), process.platform === 'darwin' ? '⌘B' : 'Ctrl+B');
    await page.fill('#palette-input', 'Toggle light / dark theme');
    await page.waitForSelector('.palette-row');
    await page.keyboard.press('Enter');
    await page.waitForSelector('#app[data-theme="light"]');
    await page.waitForFunction(() => window.__E2E__.savedStates.some((s) => s.darkOverride === false));

    // 4. Workspace search, result jump, true cancellation request.
    await page.click('[data-action="sidebar-tab"][data-tab="search"]');
    await page.fill('#search-query', 'needle');
    await page.waitForSelector('.search-hit');
    assert.ok((await page.locator('.search-hit').count()) >= 1);
    await page.locator('.search-hit').first().click();
    await page.waitForFunction(() => document.getElementById('status-cursor')?.textContent?.includes('Ln 2'));

    await page.evaluate(() => {
      window.__E2E__.heldSearch = true;
    });
    await page.fill('#search-query', 'needle again');
    await page.waitForFunction(() => document.querySelector('.search-summary')?.textContent?.includes('Searching'));
    await page.click('[data-action="cancel-search"]');
    await page.waitForFunction(() => window.__E2E__.cancelledSearches.length === 1);
    await page.evaluate(() => {
      window.__E2E__.finishSearch({
        hits: [{ rel: 'note.txt', line: 2, column: 1, start: 0, end: 6, preview: 'partial hit', lineText: 'partial hit' }],
        filesScanned: 1,
        filesTotal: 5,
        filesTruncated: false,
        hitsTruncated: false,
        cancelled: true,
        error: null,
      });
    });
    await page.waitForFunction(() => document.querySelector('.search-summary')?.textContent?.includes('cancelled (partial results)'));

    // 5. Replace All with undo and redo.
    await page.fill('#search-query', 'alpha');
    await page.waitForSelector('.search-hit');
    await page.fill('#search-replace', 'beta');
    await page.click('[data-action="replace-all"]');
    await page.waitForSelector('.modal-card .btn.primary');
    await page.click('.modal-card .btn.primary');
    await page.waitForFunction(() => window.__E2E__.files['note.txt'].startsWith('beta') && window.__E2E__.calls.some((c) => c.cmd === 'workspace_replace'));
    await page.waitForSelector('.toast .btn');
    assert.match(await page.textContent('.toast .btn'), /Undo/);
    await page.click('.toast .btn');
    await page.waitForFunction(() => window.__E2E__.calls.some((c) => c.cmd === 'workspace_replace_undo'));
    await page.waitForFunction(() => window.__E2E__.files['note.txt'].startsWith('alpha'));
    await page.waitForSelector('[data-action="redo-replace"]');
    await page.click('[data-action="redo-replace"]');
    await page.waitForFunction(() => window.__E2E__.calls.some((c) => c.cmd === 'workspace_replace_redo'));

    // 6. Coverage overlay toggle.
    await page.click('[data-action="toggle-coverage-popover"]');
    await page.waitForSelector('.coverage-popover');
    await page.click('[data-action="coverage-toggle"]');
    await page.waitForFunction(() => document.querySelectorAll('.cm-coverage-gutter .gutter-marker').length === 0);
    await page.click('[data-action="coverage-toggle"]');
    await page.waitForSelector('.cm-coverage-gutter .gutter-marker');
    await page.click('[data-action="toggle-coverage-popover"]');
    await page.click('[data-action="sidebar-tab"][data-tab="files"]');
    await page.locator('.tab-chip .tab-name', { hasText: 'note.txt' }).click();
    await page.click('.cm-content');
    await page.keyboard.type('!');
    await page.waitForFunction(() => window.__tinta.state.coverage.stale.has('note.txt'));
    await page.click('[data-action="toggle-coverage-popover"]');
    await page.waitForSelector('.coverage-popover');
    assert.match(await page.textContent('.coverage-popover'), /stale/);
    await page.click('[data-action="coverage-refresh"]');
    await page.waitForFunction(() => window.__tinta.state.coverage.stale.size === 0);
    await page.click('[data-action="toggle-coverage-popover"]');
    await page.click('.cm-content');
    await page.keyboard.press(`${MOD}+s`);
    await page.waitForFunction(() => !window.__tinta.state.groups.left.tabs.find((t) => t.rel === 'note.txt').dirty);

    // 7. Markdown preview with GFM table, external link, Mermaid diagram.
    await page.click('[data-action="sidebar-tab"][data-tab="files"]');
    await page.click('.tree-row[data-rel="README.md"]');
    await page.waitForFunction(() => window.__tinta.state.groups.left.tabs.at(-1).rel === 'README.md');
    await page.click('[data-action="tab-view"][data-view="preview"]');
    await page.waitForSelector('.preview-pane h1');
    assert.equal(await page.textContent('.preview-pane h1'), 'Demo');
    await page.waitForSelector('.preview-pane table td');
    await page.waitForSelector('.preview-pane .mermaid-card svg', { timeout: 10000 });
    await page.click('.preview-pane a');
    await page.waitForFunction(() => window.__E2E__.calls.some((c) => c.cmd === 'open_external' && /^https:\/\/example\.com\/?$/.test(c.args.url)));

    // 7b. Tree context menu opens an independent secondary window.
    await page.locator('.tree-row[data-rel="README.md"]').click({ button: 'right' });
    await page.waitForSelector('.context-menu');
    await page.locator('.context-menu button', { hasText: 'Open in New Window' }).click();
    await page.waitForFunction(() => window.__E2E__.calls.some((c) => c.cmd === 'open_editor_window' && c.args.openRel === 'README.md' && c.args.secondary === true));

    // 7c. SVG source editing and sandboxed preview.
    await page.click('[data-action="sidebar-tab"][data-tab="files"]');
    await page.click('.tree-row[data-rel="icon.svg"]');
    await page.waitForSelector('.preview-pane img[alt="SVG preview"]');
    await page.click('[data-action="tab-view"][data-view="source"]');
    await page.waitForSelector('.cm-editor');
    await page.click('.cm-content');
    await page.keyboard.press(DOC_END);
    await page.keyboard.type('<!-- edited -->');
    await page.click('[data-action="tab-view"][data-view="preview"]');
    await page.waitForSelector('.preview-pane img[alt="SVG preview"]');
    assert.ok(await page.evaluate(() => window.__tinta.state.groups.left.tabs.find((t) => t.rel === 'icon.svg').text.includes('<!-- edited -->')));

    // 7d. Auto-save persists edits after the idle delay.
    await page.locator('.tab-chip .tab-name', { hasText: 'note.txt' }).click();
    await page.keyboard.press(`${MOD}+Shift+P`);
    await page.waitForSelector('#palette-input');
    await page.fill('#palette-input', 'Toggle Auto Save');
    await page.waitForSelector('.palette-row');
    await page.keyboard.press('Enter');
    await page.waitForFunction(() => window.__tinta.state.settings.autoSave === true);
    await page.click('.cm-content');
    await page.keyboard.press(DOC_END);
    await page.keyboard.type(' auto-saved');
    await page.waitForFunction(() => window.__E2E__.files['note.txt'].includes('auto-saved'), null, { timeout: 6000 });
    await page.keyboard.press(`${MOD}+Shift+P`);
    await page.waitForSelector('#palette-input');
    await page.fill('#palette-input', 'Toggle Auto Save');
    await page.waitForSelector('.palette-row');
    await page.keyboard.press('Enter');
    await page.waitForFunction(() => window.__tinta.state.settings.autoSave === false);

    // 7e. Folds and multi-cursor editing on a Rust file.
    await page.click('.tree-row[data-rel="src/main.rs"]');
    await page.waitForFunction(() => window.__tinta.state.groups.left.tabs.find((t) => t.id === window.__tinta.state.groups.left.activeId)?.rel === 'src/main.rs');
    await page.click('.cm-content');
    await page.locator('.cm-foldGutter span[title="Fold line"]').click();
    await page.waitForSelector('.cm-foldPlaceholder');
    await page.click('.cm-foldPlaceholder');
    await page.waitForFunction(() => !document.querySelector('.cm-foldPlaceholder'));
    await page.keyboard.press(DOC_START);
    await page.keyboard.press(`${MOD}+Alt+ArrowDown`);
    await page.keyboard.press(`${MOD}+Alt+ArrowDown`);
    await page.keyboard.type('X');
    await page.waitForFunction(() => {
      const tab = window.__tinta.state.groups.left.tabs.find((t) => t.rel === 'src/main.rs');
      const lines = tab?.text?.split('\n') || [];
      return lines[0]?.startsWith('Xfn') && lines[1]?.startsWith('X') && lines[2]?.startsWith('X');
    });
    await page.keyboard.press(`${MOD}+z`);
    await page.waitForFunction(() => window.__tinta.state.groups.left.tabs.find((t) => t.rel === 'src/main.rs')?.text === 'fn main() {\n    println!("needle");\n}\n');

    // 7f. LSP completion, hover, definition, rename, formatting and code actions.
    await page.waitForFunction(() => window.__tinta.state.lspOpen.has('src/main.rs'));
    await page.click('.cm-content');
    await page.keyboard.press(DOC_START);
    await page.keyboard.press('Control+Space');
    await page.waitForSelector('.cm-tooltip-autocomplete');
    await page.waitForFunction(() => document.querySelector('.cm-tooltip-autocomplete')?.textContent?.includes('lsp_macro'));
    await page.keyboard.press('Escape');
    await page.keyboard.press(`${MOD}+i`);
    await page.waitForSelector('.hover-card');
    assert.match(await page.textContent('.hover-card'), /lsp hover/);
    await page.keyboard.press('Escape');
    await page.waitForFunction(() => !document.querySelector('.hover-card'));
    await page.keyboard.press('F12');
    await page.waitForFunction(() => window.__E2E__.calls.some((c) => c.cmd === 'lsp_definition'));
    await page.waitForFunction(() => window.__tinta.state.groups.left.tabs.find((t) => t.id === window.__tinta.state.groups.left.activeId)?.rel === 'note.txt');
    await page.waitForFunction(() => document.getElementById('status-cursor')?.textContent?.includes('Ln 2'));
    await page.click('.tree-row[data-rel="src/main.rs"]');
    await page.waitForFunction(() => window.__tinta.state.groups.left.tabs.find((t) => t.id === window.__tinta.state.groups.left.activeId)?.rel === 'src/main.rs');
    await page.waitForFunction(() => window.__tinta.state.lspOpen.has('src/main.rs'));
    await page.click('.cm-content');
    await page.keyboard.press('F2');
    await page.waitForSelector('#prompt-input');
    assert.equal(await page.inputValue('#prompt-input'), 'main');
    await page.fill('#prompt-input', 'entry');
    await page.keyboard.press('Enter');
    await page.waitForFunction(() => window.__E2E__.files['src/main.rs'].startsWith('fn entry()'));
    await page.click('.cm-content');
    await page.keyboard.press(`${MOD}+Shift+P`);
    await page.waitForSelector('#palette-input');
    await page.fill('#palette-input', 'Format Document');
    await page.waitForSelector('.palette-row');
    await page.keyboard.press('Enter');
    await page.waitForFunction(() => window.__tinta.state.groups.left.tabs.find((t) => t.rel === 'src/main.rs')?.text.includes('formatted'));
    await page.click('.cm-content');
    await page.keyboard.press(`${MOD}+s`);
    await page.waitForFunction(() => window.__E2E__.files['src/main.rs'].includes('formatted'));
    await page.keyboard.press(`${MOD}+Shift+P`);
    await page.waitForSelector('#palette-input');
    await page.fill('#palette-input', 'Code Actions');
    await page.waitForSelector('.palette-row');
    await page.keyboard.press('Enter');
    await page.waitForSelector('.palette-row');
    await page.locator('.palette-row', { hasText: 'Fix with mock' }).click();
    await page.waitForFunction(() => window.__E2E__.files['src/main.rs'] === 'fn fixed() {}\n');

    // 8. Image viewer and zoom.
    await page.click('.tree-row[data-rel="img.png"]');
    await page.waitForSelector('.image-viewer img');
    await page.waitForFunction(() => window.__tinta.state.groups.left.tabs.at(-1).image.natural?.[0] === 1);
    assert.match(await page.textContent('#statusbar'), /PNG/);
    const beforeZoom = await page.evaluate(() => document.querySelector('.image-viewer img').style.transform);
    await page.keyboard.press(`${MOD}+=`);
    await page.waitForFunction((before) => document.querySelector('.image-viewer img')?.style.transform !== before, beforeZoom);

    // 9. Git panel: status, staging, commit.
    await page.click('[data-action="sidebar-tab"][data-tab="scm"]');
    await page.waitForSelector('#branch-select');
    assert.equal(await page.inputValue('#branch-select'), 'main');
    await page.fill('#commit-message', 'Test commit');
    await page.click('[data-action="git-commit"]');
    await page.waitForFunction(() => window.__E2E__.calls.some((c) => c.cmd === 'git_commit' && c.args.message === 'Test commit'));
    await page.waitForFunction(() => !window.__tinta.state.gitBusy);

    // 9b. Branch switch, fetch, pull, push actions.
    await page.selectOption('#branch-select', 'feature');
    await page.waitForFunction(() => window.__E2E__.calls.some((c) => c.cmd === 'git_checkout' && c.args.branch === 'feature'));
    await page.waitForFunction(() => !window.__tinta.state.gitBusy);
    await page.click('[data-action="git-fetch"]');
    await page.waitForFunction(() => window.__E2E__.calls.some((c) => c.cmd === 'git_fetch'));
    await page.waitForFunction(() => !window.__tinta.state.gitBusy);
    await page.click('[data-action="git-pull"]');
    await page.waitForFunction(() => window.__E2E__.calls.some((c) => c.cmd === 'git_pull'));
    await page.waitForFunction(() => !window.__tinta.state.gitBusy);
    await page.click('[data-action="git-push"]');
    await page.waitForFunction(() => window.__E2E__.calls.some((c) => c.cmd === 'git_push'));
    await page.waitForFunction(() => !window.__tinta.state.gitBusy);

    // 9c. Merge conflict banner with continue, rebase abort and rebase todo editor.
    await page.evaluate(() => {
      window.__E2E__.operation = 'merge';
      window.__E2E__.conflicts = [{ rel: 'note.txt', oldRel: null, status: 'UU', staged: false, unstaged: false, conflicted: true }];
      return window.__tinta.refreshGit();
    });
    await page.waitForSelector('.operation-banner');
    assert.match(await page.textContent('.operation-banner'), /Merge in progress/);
    await page.click('[data-action="git-continue"]');
    await page.waitForFunction(() => window.__E2E__.calls.some((c) => c.cmd === 'git_continue'));
    await page.waitForFunction(() => !window.__tinta.state.gitBusy);
    await page.evaluate(() => {
      window.__E2E__.operation = 'rebase';
      window.__E2E__.conflicts = [{ rel: 'note.txt', oldRel: null, status: 'UU', staged: false, unstaged: false, conflicted: true }];
      return window.__tinta.refreshGit();
    });
    await page.waitForSelector('.operation-banner');
    assert.match(await page.textContent('.operation-banner'), /Rebase in progress/);
    await page.click('[data-action="git-abort"]');
    await page.waitForFunction(() => window.__E2E__.calls.some((c) => c.cmd === 'git_abort'));
    await page.waitForFunction(() => !window.__tinta.state.gitBusy);
    await page.evaluate(() => {
      window.__E2E__.operation = 'rebase-interactive';
      window.__E2E__.conflicts = [];
      return window.__tinta.refreshGit();
    });
    await page.waitForSelector('[data-action="show-rebase-todo"]');
    await page.click('[data-action="show-rebase-todo"]');
    await page.waitForSelector('#rebase-todo-input');
    assert.match(await page.inputValue('#rebase-todo-input'), /pick aaaaaaa Initial commit/);
    await page.click('.modal-card .btn.primary');
    await page.waitForFunction(() => window.__E2E__.calls.some((c) => c.cmd === 'git_write_rebase_todo'));
    await page.evaluate(() => {
      window.__E2E__.operation = '';
      window.__E2E__.conflicts = [];
      return window.__tinta.refreshGit();
    });

    // 10. History search and detail diff.
    await page.click('[data-action="show-history"]');
    await page.waitForSelector('.commit-row');
    assert.equal(await page.locator('.commit-row').count(), 2);
    await page.waitForSelector('.diff-line');
    await page.fill('#history-search', 'Second');
    await page.waitForFunction(() => document.querySelectorAll('.commit-row').length === 1);
    assert.match(await page.textContent('.commit-row'), /Second feature/);

    // 11. Split editor toggle and session persistence.
    // Diffs open side by side and can be switched to unified.
    await page.locator('.commit-row').first().click();
    await page.waitForSelector('.diff-split .diff-pair');
    assert.equal(await page.textContent('.diff-pair .diff-cell.del + .diff-cell.add .code'), 'new');
    await page.click('[data-action="diff-mode"][data-mode="unified"]');
    await page.waitForFunction(() => !document.querySelector('.diff-split') && document.querySelector('.diff-view .diff-line.add'));
    await page.click('[data-action="diff-mode"][data-mode="split"]');
    await page.waitForSelector('.diff-split');
    await page.click('[data-action="close-view"]');
    await page.locator('.tab-chip .tab-name', { hasText: 'note.txt' }).click();
    await page.waitForFunction(() => window.__tinta.state.activeView === 'editor');
    await page.keyboard.press(`${MOD}+Backslash`);
    await page.waitForFunction(() => window.__tinta.state.splitOpen === true);
    await page.evaluate(() => window.__tinta.handleAction('toggle-sidebar', document.createElement('button'), {}));
    await page.waitForFunction(() => window.__E2E__.savedStates.some((s) => s.openFiles?.length > 0));
    const finalLogs = await page.evaluate(() => window.__E2E__.frontendLogs);
    assert.deepEqual(finalLogs, [], `frontend logged errors: ${finalLogs.join('\n')}`);
    assert.deepEqual(errors, [], `browser errors: ${errors.join('\n')}`);
    console.log('e2e: PASS (18 workflow groups)');
  } finally {
    await browser.close();
    server.close();
  }
}

main().catch((err) => {
  console.error('e2e: FAIL');
  console.error(err);
  process.exit(1);
});
