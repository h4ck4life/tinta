// Shared setup for the browser tests: serves dist/ with the app's own content security policy,
// launches a browser, and stands in for the Tauri backend.
import http from 'node:http';
import { existsSync, readFileSync, statSync } from 'node:fs';
import { extname, join, resolve, dirname } from 'node:path';
import { fileURLToPath } from 'node:url';
import { chromium, webkit } from 'playwright';

const ROOT = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const DIST = resolve(ROOT, 'dist');
const CSP = JSON.parse(readFileSync(join(ROOT, 'src-tauri/tauri.conf.json'), 'utf8')).app.security.csp;

export const MOD = process.platform === 'darwin' ? 'Meta' : 'Control';
export const DOC_START = process.platform === 'darwin' ? 'Meta+ArrowUp' : 'Control+Home';
export const DOC_END = process.platform === 'darwin' ? 'Meta+ArrowDown' : 'Control+End';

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

export function serveDist() {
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
      res.writeHead(200, { 'Content-Type': MIME[extname(file)] || 'application/octet-stream', 'Content-Security-Policy': CSP });
      res.end(readFileSync(file));
    });
    server.listen(0, '127.0.0.1', () => {
      const { port } = server.address();
      resolveServer({ server, url: `http://127.0.0.1:${port}/` });
    });
  });
}

/** Chromium by default. TINTA_E2E_BROWSER=webkit uses the engine behind the macOS app. */
export async function launchBrowser() {
  if (process.env.TINTA_E2E_BROWSER === 'webkit') return webkit.launch({ headless: true });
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
  return chromium.launch({ channel: 'chrome', headless: true, args: ['--no-sandbox'] });
}

export function mockInitScript(hostPlatform) {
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
    drafts: [],
    notes: {},
    session: {}, // extra saved settings returned by load_state
    status: null, // replaces the default Git status
    lspOpenRels: ['src/main.rs'],
    lspEdits: null, // replaces the default rename result
    completions: null,
    listeners: [],
    commits: [
      { hash: 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa', short: 'aaaaaaa', author: 'Alice', email: 'a@example.com', date: '2026-01-01T10:00:00+00:00', subject: 'Initial commit', parents: [], refs: 'HEAD -> main' },
      { hash: 'bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb', short: 'bbbbbbb', author: 'Bob', email: 'b@example.com', date: '2026-01-02T10:00:00+00:00', subject: 'Second feature', parents: ['aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa'], refs: '' },
    ],
  };
  window.__E2E__ = E2E;
  window.__TINTA_TEST__ = true;
  // The modification time follows the content, so editing `files` looks like an outside change.
  const mtimeOf = (rel) => {
    if (!(rel in E2E.files)) return null;
    let hash = 7;
    for (const ch of E2E.files[rel]) hash = (hash * 31 + ch.codePointAt(0)) % 1000000007;
    return 1000 + hash;
  };
  E2E.mtimeOf = mtimeOf;
  E2E.emit = (event, payload = null) => {
    for (const l of E2E.listeners) if (l.event === event) callbacks.get(l.handler)?.cb({ event, id: l.handler, payload });
  };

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
    expandedFolders: ['src', 'docs', 'assets', 'many'],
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
  const gitStatus = () => E2E.status || ({
    isRepo: true,
    branch: 'main',
    detached: false,
    ahead: 1,
    behind: 0,
    upstream: 'origin/main',
    upstreamGone: false,
    hasRemote: true,
    lastFetch: Date.now(),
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
    if (E2E.errors?.[cmd]) throw E2E.errors[cmd];
    switch (cmd) {
      case 'app_version':
        return '0.1.0';
      case 'home_dir':
        return '/Users/someone';
      case 'platform_name':
        return E2E.platform || (hostPlatform === 'darwin' ? 'macos' : 'windows');
      case 'launch_info':
        return { root: E2E.root || '/ws', openRel: E2E.noLaunchFile ? null : 'note.txt', readOnly: false };
      case 'load_state':
        return {
          settings: { ...settings, ...E2E.session, root: args.root || '/ws' },
          recentFiles: ['/ws/note.txt'],
          recentFolders: ['/ws'],
          statePath: '/tmp/state.conf',
          windowId: args.windowId || 'main',
          root: args.root || '/ws',
        };
      case 'save_drafts':
        E2E.drafts = args.drafts;
        return null;
      case 'load_drafts':
        if (E2E.draftDelay) await new Promise((done) => setTimeout(done, E2E.draftDelay));
        return E2E.drafts;
      case 'save_note':
        if (E2E.notesFail) throw new Error('disk full');
        E2E.notes[args.note.id] = args.note;
        return null;
      case 'delete_note':
        delete E2E.notes[args.id];
        return null;
      case 'load_notes':
        return Object.values(E2E.notes).sort((a, b) => a.number - b.number);
      case 'files_stat':
        return args.rels.map(mtimeOf);
      case 'save_state':
        E2E.savedStates.push(args.state);
        return null;
      case 'list_tree':
        return { entries: tree(), truncated: !!E2E.treeTruncated };
      case 'folder_trusted':
        return !E2E.untrusted;
      case 'trust_folder':
        E2E.untrusted = false;
        return null;
      case 'read_text_file': {
        if (!(args.rel in E2E.files)) throw new Error(`missing ${args.rel}`);
        const text = E2E.files[args.rel];
        return { rel: args.rel, text, mtime: mtimeOf(args.rel), size: text.length };
      }
      case 'write_text_file': {
        const current = mtimeOf(args.rel);
        if (E2E.writeDelay && E2E.failWrites?.includes(args.rel)) await new Promise((done) => setTimeout(done, E2E.writeDelay));
        if (E2E.failWrites?.includes(args.rel)) throw 'disk full';
        if (E2E.outsideLinks?.includes(args.rel) && !args.allowOutside) throw 'outside-link:/elsewhere/real.txt';
        if (args.createNew && current != null) throw 'already-exists';
        if (args.expectedMtime != null && current == null) throw 'disk-missing';
        if (args.expectedMtime != null && current !== args.expectedMtime) throw `disk-conflict:${current}`;
        if (E2E.writeDelay) await new Promise((done) => setTimeout(done, E2E.writeDelay));
        if (E2E.writeGate) await E2E.writeGate;
        E2E.files[args.rel] = args.text;
        return { exists: true, isDir: false, isFile: true, mtime: mtimeOf(args.rel), size: args.text.length };
      }
      case 'delete_path':
        for (const rel of Object.keys(E2E.files)) if (rel === args.rel || rel.startsWith(`${args.rel}/`)) delete E2E.files[rel];
        return null;
      case 'create_file':
        E2E.files[args.rel] = '';
        return args.rel;
      case 'create_folder':
        return args.rel;
      case 'copy_path':
      case 'move_path':
      case 'rename_path':
        for (const rel of Object.keys(E2E.files)) {
          if (rel !== args.from && !rel.startsWith(`${args.from}/`)) continue;
          E2E.files[args.to + rel.slice(args.from.length)] = E2E.files[rel];
          if (cmd !== 'copy_path') delete E2E.files[rel];
        }
        return args.to;
      case 'read_media':
        return { rel: args.rel, ...E2E.media[args.rel] };
      case 'git_status':
        return E2E.untrusted ? { ...gitStatus(), isRepo: false, staged: [], unstaged: [], conflicts: [], branches: [] } : gitStatus();
      case 'git_diff':
        return 'diff --git a/note.txt b/note.txt\n--- a/note.txt\n+++ b/note.txt\n@@ -1,2 +1,2 @@\n alpha\n-needle here\n+needle changed\n';
      case 'git_default_base':
        return E2E.noBase ? null : 'origin/main';
      case 'git_review': {
        if (args.from === 'nowhere') throw 'There is no branch, tag or commit called nowhere.';
        const files = [
          { rel: 'note.txt', oldRel: null, status: 'M', added: 1, removed: 1 },
          { rel: 'src/moved.js', oldRel: 'src/old.js', status: 'R', added: 2, removed: 1 },
          { rel: 'fresh.txt', oldRel: null, status: '?', added: 2, removed: 0 },
        ];
        return { base: 'f'.repeat(40), head: args.to, body: args.from ? '' : 'Why it was done.', files: args.from ? files : files.slice(0, 1), commits: args.from ? E2E.commits : E2E.commits.filter((c) => c.hash === args.to) };
      }
      case 'git_diff_range':
        if (E2E.patches?.[args.rel]) return E2E.patches[args.rel];
        return '--- a/note.txt\n+++ b/note.txt\n@@ -1 +1 @@\n-old\n+new\n';
      case 'git_apply_lines':
      case 'git_discard_all':
      case 'git_resolve_conflict':
      case 'git_skip':
      case 'git_rebase_interactive':
      case 'git_rename_branch':
      case 'git_checkout_remote':
      case 'git_create_branch':
      case 'git_delete_branch':
      case 'git_stage':
      case 'git_unstage':
      case 'git_discard':
      case 'git_fetch':
      case 'git_pull':
      case 'git_push':
      case 'git_add_remote':
        if (E2E.gitHangs === cmd) return new Promise((_, reject) => { E2E.stopGit = () => reject({ message: '', stderr: '', guidance: '', recovery: [], cancelled: true }); });
        if (E2E.gitFails?.[cmd]) {
          const failure = E2E.gitFails[cmd];
          delete E2E.gitFails[cmd];
          throw { message: `${failure.context}: fatal: raw text`, stderr: 'fatal: raw text', guidance: 'What to do.', cancelled: false, ...failure };
        }
        return { ok: true, output: E2E.gitOutput || 'done' };
      case 'git_cancel':
        E2E.stopGit?.();
        return true;
      case 'git_force_push_preview':
        return { upstream: 'origin/main', expect: 'a'.repeat(40), lost: ['abc1234 Old words (Sam)'], lostCount: 1, ahead: 1 };
      case 'git_checkout':
      case 'git_continue':
      case 'git_abort':
      case 'git_merge':
      case 'git_rebase':
      case 'git_cherry_pick':
      case 'git_revert':
        return { ok: true, output: `${cmd} complete` };
      case 'git_head_message':
        return 'Previous message';
      case 'git_remote_branches':
        return ['origin/topic'];
      case 'git_tags':
        return ['v1.2', 'v1.1'];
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
          body: 'Why it was done.',
          patch: 'diff --git a/note.txt b/note.txt\n--- a/note.txt\n+++ b/note.txt\n@@ -1 +1 @@\n-old\n+new\n',
          files: [{ rel: 'note.txt', oldRel: null, status: 'M', staged: true, unstaged: false, conflicted: false }],
        };
      }
      case 'git_commit_file_diff':
        return '--- a/note.txt\n+++ b/note.txt\n@@ -1 +1 @@\n-old\n+new\n';
      case 'git_blame':
        return [{ line: 1, hash: 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa', short: 'aaaaaaa', author: 'Alice', date: '2026-01-01', summary: 'Initial commit', code: 'alpha' }];
      case 'file_style':
        return E2E.styles?.[args.rel] || {};
      case 'git_stash_list':
        return E2E.stashes || [];
      case 'git_stash_files':
        return ['note.txt', 'new.txt'];
      case 'git_stash':
        (E2E.stashes ??= []).unshift({ hash: 'c'.repeat(40), message: `On main: ${args.message}`, date: '2026-01-03T10:00:00+00:00' });
        return { ok: true, output: 'Saved working directory' };
      case 'git_stash_restore':
      case 'git_stash_drop':
        E2E.stashes = E2E.stashes.filter((s) => s.hash !== args.hash || args.remove === false);
        return { ok: true, output: '' };
      case 'git_file_at_rev':
        if (args.rev === '') return E2E.gitBase?.[args.rel] ?? null;
        return E2E.missingAt?.includes(args.rev) ? null : 'alpha\nold line\n';
      case 'git_file_history':
        return E2E.commits.slice(args.rev ? E2E.commits.findIndex((c) => c.hash === args.rev) : 0, args.limit);
      case 'git_rev_parse':
        return (E2E.commits.find((c) => c.hash.startsWith(args.rev)) || E2E.commits[0]).hash;
      case 'git_rebase_todo':
        return ['pick aaaaaaa Initial commit'];
      case 'git_write_rebase_todo':
        return null;
      case 'coverage_auto_detect':
        return '/ws/coverage/lcov.info';
      case 'coverage_modified':
        return coverage().modifiedMs;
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
      case 'heuristic_completions':
        return E2E.localCompletions || [{ label: 'println', detail: 'macro', kind: 'snippet', insertText: 'println!()' }];
      case 'heuristic_symbols':
        return [{ name: 'main', kind: 'fn', line: 0, col: 0, byte: 0 }];
      case 'heuristic_signature':
        return E2E.signature || null;
      case 'search_expand_replacement':
        return args.replacement;
      case 'heuristic_identifier_at':
        return { start: 0, end: 5, name: 'alpha' };
      case 'heuristic_rename_occurrences':
        return [];
      case 'workspace_symbols':
        return [{ rel: 'src/main.rs', name: 'main', kind: 'fn', line: 0, col: 0 }];
      case 'get_window_placement':
        return '0,0,1180,760,1,0,0';
      case 'apply_window_placement':
      case 'open_external':
      case 'reveal_in_file_manager':
      case 'close_window':
        return null;
      case 'record_recent_file':
      case 'record_recent_folder':
        return E2E.recent;
      case 'clear_recents':
        E2E.recent = { files: [], folders: [] };
        return E2E.recent;
      case 'guard_quit':
      case 'answer_quit':
      case 'workspace_replace_restore':
      case 'search_progress':
        return null;
      case 'restore_windows':
        return [];
      // A pretend GitHub: `E2E.pulls` is what it answers, by number.
      case 'pull_place':
        if (E2E.pullProblem) throw E2E.pullProblem;
        return E2E.pulls ? { repo: { host: 'github.com', owner: 'team', name: 'app' }, remote: 'origin', prefix: '' } : null;
      case 'pull_list': {
        const rows = Object.values(E2E.pulls).filter((p) => p.state === 'OPEN').map((p) => ({ number: p.number, title: p.title, isDraft: p.isDraft, updatedAt: p.createdAt, author: p.author, reviewDecision: p.reviewDecision }));
        const mine = rows.filter((row) => E2E.pulls[row.number].viewerDidAuthor);
        return { viewer: 'me', waiting: rows.filter((row) => !mine.includes(row)), mine, open: rows, total: rows.length, parent: null };
      }
      case 'pull_detail':
        if (!E2E.pulls[args.number]) throw { kind: 'missing', message: 'There is no pull request with this number.' };
        return structuredClone(E2E.pulls[args.number]);
      case 'pull_fetch':
        return null;
      case 'pull_load_draft':
        return E2E.pullDrafts?.[args.number] ?? null;
      case 'pull_save_draft':
        (E2E.pullDrafts ??= {})[args.number] = structuredClone(args.draft);
        return null;
      case 'pull_send_review':
        if (E2E.pullMoves && !args.anyway) {
          E2E.pullMoves();
          delete E2E.pullMoves;
          throw { kind: 'moved', message: 'There are new commits since you started reading.' };
        }
        if (E2E.pullFails) throw { kind: 'offline', message: 'github.com cannot be reached.' };
        return null;
      case 'pull_resolve':
      case 'pull_merge':
        if (cmd === 'pull_merge') Object.values(E2E.pulls).find((p) => p.id === args.id).state = 'MERGED';
        return null;
      case 'pick_save_path':
        if (E2E.saveTo === undefined) throw 'no window here';
        return E2E.saveTo;
      case 'pick_file':
        return E2E.picked || null;
      case 'pick_folder':
        return E2E.pickedFolder || null;
      case 'open_editor_window':
        return 'secondary-1';
      case 'frontend_log':
        E2E.frontendLogs.push(args.message);
        return null;
      case 'lsp_poll':
        return E2E.lspEvents.splice(0);
      case 'lsp_open':
        return E2E.lspOpenRels.includes(args.rel);
      case 'lsp_restart':
      case 'lsp_change':
      case 'lsp_save':
        return true;
      case 'lsp_completion_resolve':
        E2E.lspEvents.push({ kind: 'completionResolved', token: args.token, entry: E2E.resolved?.[args.index] || null });
        return true;
      case 'lsp_completion': {
        await E2E.completionHeld; // a promise, when a test decides when the server answers
        E2E.lspEvents.push({
          resolvable: !!E2E.resolved,
          incomplete: !!E2E.incomplete,
          kind: 'completion',
          token: args.token,
          language: 'rust',
          rel: args.rel,
          entries: E2E.completions || [
            {
              label: 'lsp_macro',
              detail: 'from language server',
              kindLabel: 'fn',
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
          result: { Ok: { markdown: E2E.hover || '**lsp hover** details', range: null } },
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
      case 'lsp_document_symbols':
        return false;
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
            Ok: E2E.lspEdits || [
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
        if (cmd === 'plugin:event|listen') {
          E2E.listeners.push({ event: args.event, handler: args.handler });
          return args.handler;
        }
        if (cmd.startsWith('plugin:event|')) return 1;
        if (cmd === 'plugin:window|is_maximized') return !!E2E.maximized;
        if (cmd.startsWith('plugin:window|')) return null;
        E2E.frontendLogs.push(`unknown command ${cmd}`);
        throw new Error(`unknown command ${cmd}`);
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

/** Opens the app in a fresh page. `setup` runs in the page before the app starts. */
export async function openApp(browser, url, errors, setup = null, arg = null) {
  const context = await browser.newContext({
    viewport: { width: 1180, height: 760 },
    // TINTA_E2E_WINDOWS=1 shows the window buttons that only Windows has.
    ...(process.env.TINTA_E2E_WINDOWS && { userAgent: 'Mozilla/5.0 (Windows NT 10.0; Win64; x64)' }),
  });
  const page = await context.newPage();
  // TINTA_E2E_SLOW=6 makes Chromium six times slower, to find tests that depend on a fast machine.
  const slow = Number(process.env.TINTA_E2E_SLOW) || 1;
  page.setDefaultTimeout(process.env.CI || slow > 1 ? 30000 : 10000);
  if (slow > 1) await (await context.newCDPSession(page)).send('Emulation.setCPUThrottlingRate', { rate: slow });
  page.on('pageerror', (err) => errors.push(`pageerror: ${err.message}`));
  page.on('console', (msg) => {
    if (/Content Security Policy/i.test(msg.text())) errors.push(`csp: ${msg.text()}`);
  });
  await page.addInitScript(mockInitScript, process.platform);
  if (setup) await page.addInitScript(setup, arg);
  await page.goto(url);
  await page.waitForSelector('.cm-editor');
  await page.waitForFunction(() => window.__tinta.state.booted);
  return page;
}
