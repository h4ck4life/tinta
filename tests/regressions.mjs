// One browser test per bug that was fixed, each in its own page.
import assert from 'node:assert/strict';
import { DOC_END, MOD, openApp } from './harness.mjs';

const tabText = (page, rel) => page.evaluate((r) => {
  const { left, right } = window.__tinta.state.groups;
  return [...left.tabs, ...right.tabs].find((t) => t.rel === r)?.text;
}, rel);
const disk = (page, rel) => page.evaluate((r) => window.__E2E__.files[r], rel);
const called = (page, cmd) => page.evaluate((c) => window.__E2E__.calls.filter((x) => x.cmd === c).map((x) => x.args), cmd);
const waitCall = (page, cmd) => page.waitForFunction((c) => window.__E2E__.calls.some((x) => x.cmd === c), cmd);
const waitDisk = (page, rel, text) => page.waitForFunction(([r, t]) => window.__E2E__.files[r] === t, [rel, text]);
const button = (page, name) => page.locator('.modal-card').getByRole('button', { name, exact: true });

async function typeAtEnd(page, text) {
  await page.click('.cm-content');
  await page.keyboard.press(DOC_END);
  await page.keyboard.type(text);
}

async function runCommand(page, name) {
  await page.keyboard.press('F1');
  await page.fill('#palette-input', name);
  await page.waitForFunction((n) => document.querySelector('.palette-row.selected .label')?.textContent === n, name);
  await page.keyboard.press('Enter');
}

const tests = {
  async 'CRLF files keep their line endings'(open) {
    const page = await open(() => { window.__E2E__.files['note.txt'] = 'a\r\nb\r\n'; });
    assert.equal(await page.evaluate(() => window.__tinta.state.groups.left.tabs[0].dirty), false);
    await typeAtEnd(page, 'c');
    await page.keyboard.press(`${MOD}+s`);
    await waitDisk(page, 'note.txt', 'a\r\nb\r\nc');
    await runCommand(page, 'Toggle Line Endings (LF / CRLF)');
    await page.keyboard.press(`${MOD}+s`);
    await waitDisk(page, 'note.txt', 'a\nb\nc');
  },

  async 'typing during a save stays unsaved'(open) {
    const page = await open(() => { window.__E2E__.writeDelay = 400; });
    await typeAtEnd(page, 'one');
    await page.keyboard.press(`${MOD}+s`);
    await page.keyboard.type('two');
    await page.waitForFunction(() => window.__E2E__.files['note.txt'].endsWith('one'));
    await page.waitForTimeout(100);
    assert.equal(await page.evaluate(() => window.__tinta.state.groups.left.tabs[0].dirty), true);
    await page.keyboard.press(`${MOD}+s`);
    await page.waitForFunction(() => window.__E2E__.files['note.txt'].endsWith('onetwo'));
  },

  async 'outside changes reload clean tabs and never overwrite unsaved ones'(open) {
    const page = await open();
    await page.evaluate(() => { window.__E2E__.files['note.txt'] = 'from git\n'; return window.__tinta.checkDisk(); });
    assert.equal(await tabText(page, 'note.txt'), 'from git\n');
    await typeAtEnd(page, 'mine');
    await page.evaluate(() => { window.__E2E__.files['note.txt'] = 'theirs\n'; return window.__tinta.checkDisk(); });
    assert.equal(await tabText(page, 'note.txt'), 'from git\nmine');
    await page.keyboard.press(`${MOD}+s`);
    await button(page, 'Cancel').click();
    assert.equal(await disk(page, 'note.txt'), 'theirs\n');
    await page.keyboard.press(`${MOD}+s`);
    await button(page, 'Overwrite').click();
    await waitDisk(page, 'note.txt', 'from git\nmine');
  },

  async 'a deleted file is only created again after asking'(open) {
    const page = await open();
    await typeAtEnd(page, 'x');
    await page.evaluate(() => { delete window.__E2E__.files['note.txt']; });
    await page.keyboard.press(`${MOD}+s`);
    await button(page, 'Create').click();
    await page.waitForFunction(() => window.__E2E__.files['note.txt']?.endsWith('x'));
  },

  async 'Save As asks before replacing a file'(open) {
    const page = await open();
    const before = await disk(page, 'README.md');
    await page.click('.cm-content');
    await page.keyboard.press(`${MOD}+Shift+s`);
    await page.fill('#prompt-input', 'README.md');
    await page.keyboard.press('Enter');
    await button(page, 'Replace').waitFor();
    assert.equal(await disk(page, 'README.md'), before);
    await page.keyboard.press('Escape');
    await page.waitForFunction(() => !document.querySelector('.modal-card'));
    assert.equal(await disk(page, 'README.md'), before);
  },

  async 'drafts are kept and restored'(open) {
    const page = await open();
    await typeAtEnd(page, 'draft');
    await page.waitForFunction(() => window.__E2E__.drafts[0]?.text.endsWith('draft'));
    const next = await open(() => {
      window.__E2E__.draftDelay = 1500; // longer than the delay before drafts are written
      window.__E2E__.drafts = [
        { rel: 'note.txt', text: 'recovered', eol: '\n', mtime: 5, group: 'left' },
        { rel: 'gone.txt', text: 'orphan', eol: '\n', mtime: null, group: 'left' },
      ];
    });
    await next.waitForFunction(() => window.__tinta.state.groups.left.tabs.filter((t) => t.dirty).length === 2);
    assert.equal(await tabText(next, 'note.txt'), 'recovered');
    assert.equal(await tabText(next, 'gone.txt'), 'orphan');
    // The file moved on since the draft, so saving must ask.
    await next.click('.cm-content');
    await next.keyboard.press(`${MOD}+s`);
    await button(next, 'Overwrite').waitFor();
  },

  async 'quitting waits for unsaved work'(open) {
    const page = await open();
    await waitCall(page, 'guard_quit');
    await typeAtEnd(page, 'x');
    await page.evaluate(() => window.__E2E__.emit('tinta-quit'));
    await button(page, 'Cancel').click();
    await page.waitForFunction(() => window.__E2E__.calls.some((c) => c.cmd === 'answer_quit'));
    assert.deepEqual((await called(page, 'answer_quit')).map((a) => a.ready), [false]);
    await page.evaluate(() => window.__E2E__.emit('tinta-quit'));
    await button(page, 'Save').click();
    await page.waitForFunction(() => window.__E2E__.calls.filter((c) => c.cmd === 'answer_quit').length === 2);
    assert.equal((await called(page, 'answer_quit'))[1].ready, true);
    assert.ok((await disk(page, 'note.txt')).endsWith('x'));
  },

  async 'settings changes keep undo history'(open) {
    const page = await open();
    const before = await tabText(page, 'note.txt');
    await typeAtEnd(page, 'x');
    await runCommand(page, 'Toggle Word Wrap');
    await page.click('.cm-content');
    await page.keyboard.press(`${MOD}+z`);
    await page.waitForFunction((t) => window.__tinta.state.groups.left.tabs[0].text === t, before);
  },

  async 'rendered Markdown cannot run app actions or navigate'(open) {
    const page = await open(() => {
      window.__E2E__.files['README.md'] = '# Top\n\n<button data-action="discard-all">Click me</button>\n\n[Main](src/main.rs) [Out](../../etc/passwd) [Down](#the-end)\n\n' + 'text\n\n'.repeat(120) + '## The end\n';
    });
    await page.click('.tree-row[data-rel="README.md"]');
    await page.click('[data-action="tab-view"][data-view="preview"]');
    await page.waitForSelector('.preview-pane h1');
    const evil = page.locator('.preview-pane').getByText('Click me');
    if (await evil.count()) await evil.click();
    assert.equal(await page.locator('.modal-card').count(), 0);
    await page.locator('.preview-pane a', { hasText: 'Down' }).click();
    await page.waitForFunction(() => document.querySelector('.preview-pane').scrollTop > 100);
    await page.evaluate(() => { document.querySelector('.preview-pane').scrollTop = 0; });
    await page.locator('.preview-pane a', { hasText: 'Out' }).click();
    await page.getByText('points outside this workspace').first().waitFor();
    await page.locator('.preview-pane a', { hasText: 'Main' }).click();
    await page.waitForFunction(() => window.__tinta.state.groups.left.tabs.some((t) => t.rel === 'src/main.rs'));
  },

  async 'a failed multi-file rename changes nothing'(open) {
    const page = await open(() => {
      const range = { start: { line: 0, character: 0 }, end: { line: 0, character: 1 } };
      window.__E2E__.files['a.rs'] = '😀a\n';
      window.__E2E__.files['b.rs'] = 'b\n';
      window.__E2E__.failWrites = ['b.rs'];
      window.__E2E__.lspEdits = [
        { rel: 'src/main.rs', edits: [{ range, newText: 'F' }] },
        { rel: 'a.rs', edits: [{ range: { start: { line: 0, character: 2 }, end: { line: 0, character: 3 } }, newText: 'Z' }] },
        { rel: 'b.rs', edits: [{ range, newText: 'Z' }] },
      ];
    });
    await page.click('.tree-row[data-rel="src/main.rs"]');
    await page.waitForFunction(() => window.__tinta.state.lspOpen.has('src/main.rs'));
    const before = await tabText(page, 'src/main.rs');
    const rename = async () => {
      await page.click('.cm-content');
      await page.keyboard.press('F2');
      await page.fill('#prompt-input', 'entry');
      await page.keyboard.press('Enter');
    };
    await rename();
    await page.getByText('no files were changed').first().waitFor();
    assert.equal(await disk(page, 'a.rs'), '😀a\n');
    assert.equal(await tabText(page, 'src/main.rs'), before);
    await page.evaluate(() => { window.__E2E__.failWrites = []; });
    await rename();
    await waitDisk(page, 'b.rs', 'Z\n');
    assert.equal(await disk(page, 'a.rs'), '😀Z\n');
    assert.ok((await tabText(page, 'src/main.rs')).startsWith('Fn main'));
  },

  async 'snippet completions insert placeholders, not raw syntax'(open) {
    const page = await open(() => {
      window.__E2E__.completions = [{ label: 'forloop', insertText: 'for ${1:i} in ${2:all} {$0}', isSnippet: true, kindLabel: 'snippet' }];
    });
    await page.click('.tree-row[data-rel="src/main.rs"]');
    await page.waitForFunction(() => window.__tinta.state.lspOpen.has('src/main.rs'));
    await typeAtEnd(page, 'forl');
    await page.waitForSelector('.cm-tooltip-autocomplete');
    await page.waitForTimeout(150); // CodeMirror ignores Enter just after the list opens
    await page.keyboard.press('Enter');
    await page.waitForFunction(() => window.__tinta.state.groups.left.tabs.at(-1).text.endsWith('for i in all {}'));
  },

  async 'hunks and single lines can be staged'(open) {
    const page = await open();
    await page.click('[data-action="sidebar-tab"][data-tab="scm"]');
    await page.locator('.change-row[data-rel="README.md"]').click();
    await page.locator('.hunk-action', { hasText: 'Stage hunk' }).first().click();
    await waitCall(page, 'git_apply_lines');
    let [call] = await called(page, 'git_apply_lines');
    assert.deepEqual([call.rel, call.staged, call.discard, call.lines], ['README.md', false, false, [5, 6]]);
    await page.waitForFunction(() => !window.__tinta.state.gitBusy);
    await page.locator('[data-patch-line="6"]').first().click();
    await page.click('[data-action="apply-picked"]');
    await page.waitForFunction(() => window.__E2E__.calls.filter((c) => c.cmd === 'git_apply_lines').length === 2);
    [, call] = await called(page, 'git_apply_lines');
    assert.deepEqual(call.lines, [6]);
  },

  async 'conflicts can be resolved and are not staged by accident'(open) {
    const page = await open(() => {
      const conflict = { rel: 'note.txt', oldRel: null, status: 'UU', staged: false, unstaged: false, conflicted: true };
      const change = { rel: 'README.md', oldRel: null, status: ' M', staged: false, unstaged: true, conflicted: false };
      window.__E2E__.files['note.txt'] = '<<<<<<< HEAD\na\n=======\nb\n>>>>>>> x\n';
      window.__E2E__.status = {
        isRepo: true, branch: 'main', detached: false, ahead: 0, behind: 0, operation: 'rebase', rebaseTodo: [], root: '/ws',
        changes: [conflict, change], conflicts: [conflict], unstaged: [change], staged: [], branches: [{ name: 'main', current: true }],
      };
    });
    await page.click('[data-action="sidebar-tab"][data-tab="scm"]');
    await page.click('[data-action="stage-all"]');
    await waitCall(page, 'git_stage');
    assert.deepEqual((await called(page, 'git_stage'))[0].rels, ['README.md']);
    await page.waitForFunction(() => !window.__tinta.state.gitBusy);
    await page.locator('.change-row.conflict [data-action="stage-file"]').click();
    await button(page, 'Cancel').click();
    assert.equal((await called(page, 'git_stage')).length, 1);
    await page.locator('.change-row.conflict [data-choice="both"]').click();
    await waitCall(page, 'git_resolve_conflict');
    await page.waitForFunction(() => !window.__tinta.state.gitBusy);
    await page.click('[data-action="git-skip"]');
    await waitCall(page, 'git_skip');
  },

  async 'amend starts from the last message'(open) {
    const page = await open();
    await page.click('[data-action="sidebar-tab"][data-tab="scm"]');
    await page.locator('input[type="checkbox"]').first().check();
    await page.waitForFunction(() => document.getElementById('commit-message').value === 'Previous message');
  },

  async 'background refreshes leave the sidebar alone'(open) {
    const page = await open(() => {
      for (let i = 0; i < 3000; i++) window.__E2E__.files[`f${String(i).padStart(4, '0')}.txt`] = 'x';
    });
    assert.ok((await page.locator('.tree-row').count()) < 120, 'only visible rows are drawn');
    await page.evaluate(() => { document.getElementById('tree-list').scrollTop = 20000; });
    await page.waitForSelector('.tree-row[data-rel^="f08"]');
    await page.evaluate(() => { window.__E2E__.operation = 'merge'; return window.__tinta.refreshGit(); });
    assert.equal(await page.evaluate(() => document.getElementById('tree-list').scrollTop), 20000);
    await page.waitForSelector('.tree-row[data-rel^="f08"]');
  },

  async 'the file tree works from the keyboard'(open) {
    const page = await open();
    await page.keyboard.press(`${MOD}+Shift+e`);
    await page.keyboard.press('Home');
    await page.keyboard.press('ArrowDown');
    await page.keyboard.press('Enter');
    await page.waitForFunction(() => window.__tinta.state.groups.left.tabs.some((t) => t.rel === 'README.md'));
  },

  async 'dialogs hold focus and text fields keep their own undo'(open) {
    const page = await open();
    await typeAtEnd(page, 'x');
    const text = await tabText(page, 'note.txt');
    await page.keyboard.press(`${MOD}+w`);
    await page.waitForSelector('[role="dialog"]');
    for (let i = 0; i < 5; i++) {
      await page.keyboard.press('Tab');
      assert.ok(await page.evaluate(() => !!document.activeElement.closest('[role="dialog"]')));
    }
    await page.keyboard.press('Escape');
    await page.waitForFunction(() => !!document.activeElement.closest('.cm-content'));
    await page.click('#tree-filter');
    await page.keyboard.type('abc');
    await page.keyboard.press(`${MOD}+z`);
    assert.equal(await tabText(page, 'note.txt'), text);
  },

  async 'Option shortcuts work although macOS types symbols'(open) {
    const page = await open();
    await page.click('.cm-content');
    await page.evaluate(() => document.activeElement.dispatchEvent(new KeyboardEvent('keydown', { key: 'Ï', code: 'KeyF', altKey: true, shiftKey: true, bubbles: true, cancelable: true })));
    await waitCall(page, 'format_document');
  },

  async 'an empty split pane can be chosen, and closing the split keeps unsaved tabs'(open) {
    const page = await open();
    await page.keyboard.press(`${MOD}+Backslash`);
    await page.waitForFunction(() => window.__tinta.state.splitOpen);
    await page.mouse.click(1000, 400);
    await page.click('.tree-row[data-rel="src/main.rs"]');
    await page.waitForFunction(() => window.__tinta.state.groups.right.tabs[0]?.rel === 'src/main.rs');
    await page.locator('.cm-content').last().click();
    await page.keyboard.type('x');
    await page.keyboard.press(`${MOD}+Backslash`);
    await page.waitForFunction(() => !window.__tinta.state.splitOpen);
    assert.ok((await tabText(page, 'src/main.rs')).includes('x'));
  },

  async 'deleted files can be reopened with their unsaved text'(open) {
    const page = await open();
    await typeAtEnd(page, 'keep me');
    await page.locator('.tree-row[data-rel="note.txt"]').click({ button: 'right' });
    await page.locator('.context-menu button', { hasText: 'Delete' }).click();
    assert.match(await page.textContent('.modal-card'), /[Uu]nsaved changes/);
    await page.locator('.modal-card .btn.danger').click();
    await page.waitForFunction(() => window.__tinta.state.groups.left.tabs.length === 0);
    await page.evaluate(() => { delete window.__E2E__.files['note.txt']; });
    await page.keyboard.press(`${MOD}+Shift+t`);
    await page.waitForFunction(() => window.__tinta.state.groups.left.tabs[0]?.text.endsWith('keep me'));
  },

  async 'math renders in previews and diagrams'(open) {
    const page = await open(() => {
      window.__E2E__.files['README.md'] = '# Math\n\n$$x^2$$\n\ninline $y$ end\n\n```mermaid\ngraph LR\nA["$$z^2$$"]-->B\n```\n';
    });
    await page.click('.tree-row[data-rel="README.md"]');
    await page.click('[data-action="tab-view"][data-view="preview"]');
    await page.waitForSelector('.preview-pane .katex-display');
    await page.waitForSelector('.preview-pane .mermaid-card svg');
    assert.equal(await page.locator('.preview-pane .katex-error').count(), 0);
  },

  async 'a language server that refuses to start says why'(open) {
    const page = await open();
    await page.evaluate(() => {
      window.__E2E__.lspEvents.push({ kind: 'serverUnavailable', language: 'typescript', command: 'x', message: 'initialize failed: no TypeScript here' });
      window.__E2E__.emit('tinta-lsp');
    });
    await page.locator('.toast', { hasText: 'no TypeScript here' }).waitFor();
  },

  async 'switching folders settles unsaved work first'(open) {
    const page = await open(() => { window.__E2E__.recent = { files: [], folders: ['/other'] }; });
    await page.evaluate(() => { window.__tinta.state.recents = { files: [], folders: ['/other'] }; });
    await typeAtEnd(page, 'x');
    const go = async () => {
      await runCommand(page, 'Open Recent…');
      await page.locator('.palette-row', { hasText: 'other' }).click();
    };
    await go();
    await button(page, 'Cancel').click();
    assert.equal(await page.evaluate(() => window.__tinta.state.root), '/ws');
    assert.ok((await tabText(page, 'note.txt')).endsWith('x'));
    await go();
    await button(page, 'Save').click();
    await page.waitForFunction(() => window.__tinta.state.root === '/other');
    const save = (await called(page, 'write_text_file')).at(-1);
    assert.deepEqual([save.root, save.rel], ['/ws', 'note.txt']);
    assert.equal(await page.evaluate(() => window.__tinta.state.groups.left.tabs.length), 0);
  },

  async 'one search match can be replaced on its own'(open) {
    const page = await open();
    await page.click('[data-action="sidebar-tab"][data-tab="search"]');
    await page.fill('#search-query', 'needle');
    await page.waitForSelector('.search-hit');
    await page.fill('#search-replace', 'pin');
    const hit = page.locator('.search-hit[data-rel="src/main.rs"]');
    await hit.hover();
    await hit.locator('.hit-replace').click();
    await waitDisk(page, 'src/main.rs', 'fn main() {\n    println!("pin");\n}\n');
    assert.ok((await disk(page, 'note.txt')).includes('needle'));
  },

  async 'the Git menu reaches branch and rebase actions'(open) {
    const page = await open();
    await page.click('[data-action="sidebar-tab"][data-tab="scm"]');
    const choose = async (name) => {
      await page.click('[data-action="git-more"]');
      await page.locator('.context-menu button', { hasText: name }).click();
    };
    await choose('Check Out Remote Branch');
    await page.locator('.palette-row', { hasText: 'origin/topic' }).click();
    await waitCall(page, 'git_checkout_remote');
    await page.waitForFunction(() => !window.__tinta.state.gitBusy);
    await choose('Interactive Rebase');
    await page.fill('#prompt-input', 'HEAD~2');
    await page.keyboard.press('Enter');
    await page.waitForSelector('#rebase-todo-input');
    assert.equal((await called(page, 'git_rebase_interactive'))[0].onto, 'HEAD~2');
    await page.keyboard.press('Escape');
    await choose('Push with Options');
    await page.fill('#prompt-input', 'ci.skip  x=1');
    await page.keyboard.press('Enter');
    await waitCall(page, 'git_push');
    assert.deepEqual((await called(page, 'git_push'))[0].options, ['ci.skip', 'x=1']);
  },

  async 'F8 and workspace symbols move the cursor'(open) {
    const page = await open();
    await page.waitForFunction(() => window.__tinta.state.diagnostics.get('note.txt')?.length === 1);
    await page.click('.tree-row[data-rel="src/main.rs"]');
    await page.waitForFunction(() => window.__tinta.state.groups.left.tabs.length === 2);
    await page.keyboard.press('F8');
    await page.waitForFunction(() => document.getElementById('status-cursor').textContent.includes('Ln 2'));
    await page.keyboard.press(`${MOD}+t`);
    await page.fill('#palette-input', 'mai');
    await page.waitForFunction(() => window.__E2E__.calls.some((c) => c.cmd === 'workspace_symbols' && c.args.query === 'mai'));
    await page.locator('.palette-row', { hasText: 'main' }).first().click();
    await page.waitForFunction(() => document.getElementById('status-cursor').textContent.includes('Ln 1'));
  },

  async 'folds come back with the session'(open) {
    const page = await open();
    await page.click('.tree-row[data-rel="src/main.rs"]');
    await page.waitForFunction(() => window.__tinta.state.groups.left.tabs.length === 2);
    await runCommand(page, 'Fold All');
    await page.waitForSelector('.cm-foldPlaceholder');
    await page.waitForFunction(() => window.__E2E__.savedStates.at(-1)?.tabLayouts.some((l) => l.rel === 'src/main.rs' && l.collapsedFolds.length === 1));
    const layout = await page.evaluate(() => window.__E2E__.savedStates.at(-1).tabLayouts.find((l) => l.rel === 'src/main.rs'));
    const next = await open((saved) => {
      window.__E2E__.noLaunchFile = true;
      window.__E2E__.session = { openFiles: ['src/main.rs'], activeFile: 'src/main.rs', tabLayouts: [saved] };
    }, layout);
    await next.waitForSelector('.cm-foldPlaceholder');
  },
};

/** Runs every regression test, four at a time, and reports all failures together. */
export async function runRegressions(browser, url, errors) {
  const names = Object.keys(tests).filter((name) => !process.env.TINTA_E2E_ONLY || name.includes(process.env.TINTA_E2E_ONLY));
  const queue = [...names];
  const failures = [];
  const worker = async () => {
    for (let name = queue.shift(); name; name = queue.shift()) {
      const pages = [];
      try {
        await tests[name](async (setup, arg) => {
          const page = await openApp(browser, url, errors, setup, arg);
          pages.push(page);
          return page;
        });
      } catch (err) {
        failures.push(`${name}\n    ${String(err.stack || err).split('\n').slice(0, 9).join('\n    ')}`);
      }
      await Promise.all(pages.map((p) => p.context().close()));
    }
  };
  await Promise.all([worker(), worker(), worker(), worker()]);
  if (failures.length) throw new Error(`${failures.length} regression test(s) failed:\n\n${failures.join('\n\n')}`);
  return names.length;
}
