// One browser test per bug that was fixed, each in its own page.
import assert from 'node:assert/strict';
import { DOC_END, DOC_START, MOD, openApp } from './harness.mjs';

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

/** One pull request on the pretend GitHub, with a comment on the second line of note.txt. */
function withPull() {
  const E2E = window.__E2E__;
  const said = (id, body, more = {}) => ({ id, author: { login: 'ana' }, body, createdAt: new Date(Date.now() - 7200000).toISOString(), state: 'SUBMITTED', diffHunk: '', ...more });
  const thread = (id, line, body, more = {}) => ({ id, path: 'note.txt', line, startLine: line, originalLine: line, diffSide: 'RIGHT', startDiffSide: null, subjectType: 'LINE', isResolved: false, isOutdated: false, viewerCanReply: true, viewerCanResolve: true, viewerCanUnresolve: true, comments: { nodes: [said(`${id}c`, body)] }, ...more });
  E2E.patches = { 'note.txt': '--- a/note.txt\n+++ b/note.txt\n@@ -1,4 +1,5 @@\n one\n-two\n+TWO\n+extra\n three\n four\n' };
  E2E.pulls = {
    7: {
      id: 'P7', number: 7, title: 'Add a <discount>', body: 'Why **it** matters.\n\n![shot](https://example.com/a.png)', url: 'https://github.com/team/app/pull/7', state: 'OPEN', isDraft: false,
      createdAt: new Date(Date.now() - 86400000).toISOString(), author: { login: 'ana' }, viewer: 'me', viewerDidAuthor: false, reviewDecision: 'REVIEW_REQUIRED',
      baseRefName: 'main', baseRefOid: 'b'.repeat(40), headRefName: 'discount', headRefOid: 'a'.repeat(40), headRepositoryOwner: { login: 'ana' }, mergeable: 'MERGEABLE', mergeStateStatus: 'CLEAN', mayMerge: true, methods: ['MERGE', 'SQUASH'], method: 'SQUASH',
      comments: { totalCount: 1, nodes: [said('t1', 'Please <img src=x onerror=alert(1)> have a look')] },
      reviews: { nodes: [{ id: 'r1', author: { login: 'bo' }, body: 'Not yet', state: 'CHANGES_REQUESTED', submittedAt: new Date().toISOString() }] },
      threads: [thread('T1', 2, 'Is this *right*?'), thread('T2', null, 'Old one', { isOutdated: true, isResolved: true })],
      checks: { state: 'FAILURE', contexts: { nodes: [{ __typename: 'CheckRun', name: 'build', status: 'COMPLETED', conclusion: 'FAILURE', detailsUrl: 'https://github.com/x' }] } },
    },
  };
}

async function openPull(page) {
  await page.click('[data-action="sidebar-tab"][data-tab="scm"]');
  await page.click('.pull-row[data-number="7"]');
  await page.waitForSelector('.review-file[data-rel="note.txt"]');
}

const tests = {
  async 'Save As protects an open destination with unsaved edits'(open) {
    const page = await open((mac) => {
      if (!mac) window.__E2E__.platform = 'linux';
      window.__E2E__.saveTo = '/ws/note.txt';
    }, process.platform === 'darwin');
    const before = await disk(page, 'note.txt');
    await typeAtEnd(page, 'keep this');
    await page.click('.tree-row[data-rel="README.md"]');
    await page.waitForFunction(() => window.__tinta.state.groups.left.tabs.length === 2);
    await page.keyboard.press(`${MOD}+Shift+s`);
    await page.getByText('Save or close that tab first.', { exact: false }).waitFor();
    assert.equal(await tabText(page, 'note.txt'), before + 'keep this');
    assert.equal(await disk(page, 'note.txt'), before);
    assert.equal((await called(page, 'write_text_file')).length, 0);
    await page.waitForFunction(() => window.__E2E__.drafts.some((d) => d.text.endsWith('keep this')));
  },

  async 'Save As keeps destination edits made during the write'(open) {
    const page = await open((mac) => {
      const mock = window.__E2E__;
      if (!mac) mock.platform = 'linux';
      mock.saveTo = '/ws/note.txt';
      mock.writeGate = new Promise((resolve) => { mock.finishWrite = resolve; });
    }, process.platform === 'darwin');
    const before = await disk(page, 'note.txt');
    await page.click('.tree-row[data-rel="README.md"]');
    await page.waitForFunction(() => window.__tinta.state.groups.left.tabs.length === 2);
    await page.keyboard.press(`${MOD}+Shift+s`);
    await waitCall(page, 'write_text_file');
    await page.click('.tree-row[data-rel="note.txt"]');
    await typeAtEnd(page, 'later');
    await page.evaluate(() => window.__E2E__.finishWrite());
    await page.getByText('Its open tab has newer edits', { exact: false }).waitFor();
    assert.equal(await tabText(page, 'note.txt'), before + 'later');
    assert.equal(await tabText(page, 'README.md'), await disk(page, 'note.txt'));
    assert.equal(await page.evaluate(() => window.__tinta.state.groups.left.tabs.find((t) => t.rel === 'note.txt').conflict), true);
  },

  async 'a note stays open if edited while saving a copy on close'(open) {
    const page = await open((mac) => {
      const mock = window.__E2E__;
      if (!mac) mock.platform = 'linux';
      mock.saveTo = '/other/copy.txt';
      mock.writeGate = new Promise((resolve) => { mock.finishWrite = resolve; });
    }, process.platform === 'darwin');
    await page.keyboard.press(`${MOD}+n`);
    await typeAtEnd(page, 'first');
    await page.keyboard.press(`${MOD}+w`);
    await button(page, 'Save').click();
    await waitCall(page, 'write_text_file');
    await typeAtEnd(page, ' later');
    await page.evaluate(() => window.__E2E__.finishWrite());
    await waitDisk(page, 'copy.txt', 'first');
    await page.waitForFunction(() => Object.values(window.__E2E__.notes).some((n) => n.text === 'first later'));
    assert.equal(await page.evaluate(() => window.__tinta.state.groups.left.tabs.find((t) => t.note)?.text), 'first later');
  },

  async 'opening a split keeps Find and Save on the focused editor'(open) {
    const page = await open();
    const before = await disk(page, 'note.txt');
    await typeAtEnd(page, 'edit');
    await page.keyboard.press(`${MOD}+Backslash`);
    await page.keyboard.press(`${MOD}+f`);
    await page.waitForSelector('.cm-search input[name="search"]:focus');
    await page.keyboard.type('needle');
    await page.keyboard.press('Escape');
    await page.keyboard.press(`${MOD}+s`);
    await waitDisk(page, 'note.txt', before + 'edit');
  },

  async 'Find and Replace controls fit in a narrow split'(open) {
    const page = await open();
    await page.setViewportSize({ width: 900, height: 560 });
    await page.click('.cm-content');
    await page.keyboard.press(`${MOD}+Backslash`);
    await page.keyboard.press(`${MOD}+f`);
    await page.fill('.cm-search input[name="search"]', 'needle');
    await page.click('.replace-toggle');
    await page.fill('.cm-search input[name="replace"]', 'thread');
    const clipped = await page.locator('.cm-search').evaluate((bar) => {
      const pane = bar.closest('.editor-pane').getBoundingClientRect();
      return [...bar.querySelectorAll('button,input')].filter((control) => {
        const rect = control.getBoundingClientRect();
        return !rect.width || rect.left < pane.left || rect.right > pane.right || rect.bottom > pane.bottom;
      }).map((control) => control.name);
    });
    assert.deepEqual(clipped, []);
    await page.click('.cm-search button[name="replaceAll"]');
    await page.click('.cm-search button[name="close"]');
    assert.match(await tabText(page, 'note.txt'), /thread here/);
  },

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

  async 'notes open with one click, and come back until they are closed'(open) {
    const page = await open();
    const names = (p) => p.locator('.tab-chip .tab-name').allTextContents();
    const files = await names(page);
    await page.click('.new-note');
    await page.keyboard.type('buy milk');
    const space = await page.locator('.tab-bar-space').first().boundingBox();
    await page.mouse.dblclick(space.x + space.width / 2, space.y + space.height / 2);
    await page.waitForFunction(() => document.querySelectorAll('.tab-chip').length >= 3);
    await page.keyboard.press(`${MOD}+n`);
    await page.keyboard.type('call Sam');
    assert.deepEqual((await names(page)).slice(files.length), ['Untitled 1', 'Untitled 2', 'Untitled 3']);
    // Quitting asks nothing, and keeps all three.
    await waitCall(page, 'guard_quit');
    await page.evaluate(() => window.__E2E__.emit('tinta-quit'));
    await page.waitForFunction(() => window.__E2E__.calls.some((c) => c.cmd === 'answer_quit' && c.args.ready));
    const [notes, session] = await page.evaluate(() => [window.__E2E__.notes, window.__E2E__.calls.findLast((c) => c.cmd === 'save_state').args.state]);
    assert.deepEqual(Object.values(notes).map((n) => n.text).sort(), ['', 'buy milk', 'call Sam']);

    const next = await open(([kept, saved]) => {
      window.__TINTA_BOOT__ = { windowId: 'main', root: '/ws' };
      window.__E2E__.notes = kept;
      window.__E2E__.session = saved;
    }, [notes, session]);
    assert.deepEqual((await names(next)).slice(-3), ['Untitled 1', 'Untitled 2', 'Untitled 3']);
    assert.equal(await next.locator('.tab-chip[aria-selected="true"] .tab-name').textContent(), 'Untitled 3');
    assert.equal(await next.locator('.cm-content').textContent(), 'call Sam');
    // An empty note closes at once; one with text asks first.
    const close = (name) => next.locator('.tab-chip', { hasText: name }).locator('.tab-close').click();
    await next.locator('.tab-chip', { hasText: 'Untitled 2' }).click();
    await close('Untitled 2');
    await next.waitForFunction(() => Object.keys(window.__E2E__.notes).length === 2);
    await next.locator('.tab-chip', { hasText: 'Untitled 1' }).click();
    await close('Untitled 1');
    await button(next, 'Cancel').click();
    assert.equal(await next.evaluate(() => Object.keys(window.__E2E__.notes).length), 2);
    await close('Untitled 1');
    await button(next, "Don't Save").click();
    await next.waitForFunction(() => Object.keys(window.__E2E__.notes).length === 1);
    // Closed by mistake: it comes back, and is kept again.
    await next.keyboard.press(`${MOD}+Shift+t`);
    await next.waitForFunction(() => Object.values(window.__E2E__.notes).some((n) => n.text === 'buy milk'));
  },

  async 'a note can be saved as a file, and follows to another folder'(open) {
    const page = await open();
    await page.click('.new-note');
    await page.keyboard.type('fn main() {}');
    await page.waitForFunction(() => Object.values(window.__E2E__.notes)[0]?.text === 'fn main() {}');
    await page.keyboard.press(`${MOD}+s`);
    await page.fill('#prompt-input', 'src/idea.rs');
    await page.click('[data-action="prompt-ok"]');
    await page.waitForFunction(() => window.__E2E__.files['src/idea.rs'] && !Object.keys(window.__E2E__.notes).length);
    assert.ok((await disk(page, 'src/idea.rs')).startsWith('fn main() {}'));
    await page.locator('.tab-chip.active', { hasText: 'idea.rs' }).waitFor();
    await page.waitForFunction(() => document.querySelector('.cm-line span')); // it is Rust now, and colored
    await page.click('.new-note');
    await page.keyboard.type('stays with me');
    // Cancelling the name keeps the note a note.
    await page.keyboard.press(`${MOD}+s`);
    await page.click('[data-action="prompt-cancel"]');
    await page.evaluate(() => { window.__E2E__.pickedFolder = '/other'; });
    await page.click('.topbar [data-action="open-folder"]');
    await page.waitForFunction(() => window.__tinta.state.root !== '/ws');
    await page.locator('.tab-chip', { hasText: 'Untitled 1' }).waitFor();
    assert.ok(await page.evaluate(() => window.__tinta.state.groups.left.tabs.some((t) => t.note && t.text === 'stays with me')));
  },

  async 'closing warns when a note cannot be kept'(open) {
    const page = await open();
    await waitCall(page, 'guard_quit');
    await page.evaluate(() => { window.__E2E__.notesFail = true; });
    await page.click('.new-note');
    await page.keyboard.type('important');
    await page.evaluate(() => window.__E2E__.emit('tinta-quit'));
    await page.getByText('Your notes could not be kept').waitFor();
    await button(page, 'Cancel').click();
    await page.waitForFunction(() => window.__E2E__.calls.some((c) => c.cmd === 'answer_quit' && !c.args.ready));
  },

  async 'the file list has no gap after scrolling back, or when it grows'(open) {
    const page = await open(() => {
      for (let i = 0; i < 300; i++) window.__E2E__.files[`many/file_${String(i).padStart(3, '0')}.txt`] = 'x';
    });
    const gaps = () => page.evaluate(() => {
      const list = document.getElementById('tree-list').getBoundingClientRect();
      const rows = [...document.querySelectorAll('#tree-list .tree-row')].map((el) => el.getBoundingClientRect());
      return { above: rows[0].top - list.top, below: list.bottom - rows.at(-1).bottom };
    });
    // The rows follow in the scroll event, two frames later at most.
    const scrollTo = (row) => page.evaluate((top) => new Promise((done) => {
      const list = document.getElementById('tree-list');
      const drawn = () => requestAnimationFrame(() => requestAnimationFrame(done));
      if (list.scrollTop === top) return drawn();
      list.addEventListener('scroll', drawn, { once: true });
      list.scrollTop = top;
    }), row * 24);
    for (const from of [13, 16, 19, 25, 60]) {
      for (const row of [150, from + 8, from]) await scrollTo(row); // each of these draws the rows again
      for (const to of [from - 5, 3, 0]) {
        await scrollTo(to);
        const { above, below } = await gaps();
        assert.ok(above <= 0 || to === 0 && above < 8, `rows are drawn from the top after ${from} to ${to}: ${above}`);
        assert.ok(below <= 0, `rows are drawn to the bottom after ${from} to ${to}: ${below}`);
      }
    }
    await page.setViewportSize({ width: 1180, height: 1700 });
    await page.waitForTimeout(100);
    assert.ok((await gaps()).below <= 0, 'a taller window is filled');
  },

  async 'search popups close with a click beside them, and arrows go round'(open) {
    const page = await open(() => {
      for (let i = 0; i < 260; i++) window.__E2E__.files[`many/file_${String(i).padStart(3, '0')}.txt`] = 'x';
    });
    await page.click('.cm-content');
    const at = () => page.evaluate(() => [...document.querySelectorAll('.palette-row')].findIndex((row) => row.classList.contains('selected')));
    for (const keys of [`${MOD}+p`, 'F1', `${MOD}+Shift+a`, `${MOD}+t`]) {
      await page.keyboard.press(keys);
      await page.waitForSelector('.palette-card');
      const count = await page.locator('.palette-row').count();
      if (count) {
        await page.keyboard.press('ArrowUp');
        assert.equal(await at(), count - 1, `${keys}: up from the first row goes to the last`);
        await page.keyboard.press('ArrowDown');
        assert.equal(await at(), 0, `${keys}: down from the last row goes to the first`);
      } else {
        await page.keyboard.press('ArrowUp');
      }
      await page.click('.palette-input');
      assert.equal(await page.locator('.palette-card').count(), 1, `${keys}: a click inside keeps it open`);
      await page.mouse.click(40, 600);
      assert.equal(await page.locator('.palette-card').count(), 0, `${keys}: a click beside it closes it`);
      assert.ok(await page.evaluate(() => !!document.activeElement.closest('.cm-editor')), `${keys}: typing goes to the file again`);
    }
    await runCommand(page, 'Help: Keyboard Shortcuts');
    await page.waitForSelector('.shortcuts-card');
    await page.mouse.click(20, 600);
    assert.equal(await page.locator('.shortcuts-card').count(), 0);
  },

  async 'a jump in the minimap right after typing stays where it went'(open) {
    const page = await open(() => {
      window.__E2E__.files['note.txt'] = Array.from({ length: 400 }, (_, i) => `line ${i}`).join('\n');
    });
    await page.evaluate(() => { const s = document.querySelector('.cm-scroller'); s.scrollTop = s.scrollHeight / 2; });
    await page.waitForTimeout(200);
    await page.mouse.click(600, 400);
    await page.keyboard.type('a');
    const [now, later] = await page.evaluate(async () => {
      const scroller = document.querySelector('.cm-scroller');
      const map = document.querySelector('[data-minimap="left"]');
      const { left, top } = map.getBoundingClientRect();
      document.execCommand('insertText', false, 'b');
      await Promise.resolve(); // the editor takes the text in, and has not drawn a frame yet
      for (const type of ['mousedown', 'mouseup']) map.dispatchEvent(new MouseEvent(type, { bubbles: true, button: 0, clientX: left + 30, clientY: top + 2 }));
      const at = scroller.scrollTop;
      await new Promise((done) => setTimeout(done, 300));
      return [at, scroller.scrollTop];
    });
    assert.deepEqual([now, later], [0, 0]);
  },

  async 'a branch, tag or commit is picked from a list'(open) {
    const page = await open();
    const rows = () => page.locator('.palette-row .label').allTextContents().then((all) => all.map((t) => t.trim()));
    await runCommand(page, 'Compare Active File with Branch, Tag or Commit…');
    await page.waitForSelector('.palette-group');
    assert.deepEqual(await page.locator('.palette-group').allTextContents(), ['Commits that changed this file', 'Branches', 'Tags']);
    assert.deepEqual(await rows(), ['Initial commit aaaaaaa · Alice', 'Second feature bbbbbbb · Bob', 'main', 'feature', 'origin/topic', 'v1.2', 'v1.1']);
    // Author, message and ID all find a commit; the best match for a name comes first.
    await page.fill('#palette-input', 'bob second');
    assert.deepEqual(await rows(), ['Second feature bbbbbbb · Bob', 'Use “bob second”']);
    await page.fill('#palette-input', 'feature');
    assert.equal((await rows())[0], 'feature');
    await page.fill('#palette-input', 'bbbbbbbbb');
    await page.keyboard.press('Enter');
    await page.waitForFunction(() => window.__tinta.state.activeView === 'compare');
    assert.equal((await called(page, 'git_diff_range')).at(-1).from, 'b'.repeat(40));
    assert.equal(await page.locator('#view-root .diff-cell.add').count(), 1, 'only the changed line is marked');
    // Both sides can be changed, stepped through and swapped.
    const side = (name) => page.locator(`#compare-${name}`).innerText().then((t) => t.trim().replace(/\s+/g, ' '));
    const last = async () => { const { from, to, reverse } = (await called(page, 'git_diff_range')).at(-1); return [from[0], to?.[0] ?? null, !!reverse]; };
    const sides = async (from, to) => {
      await page.waitForFunction(([a, b]) => { const c = window.__tinta.state.compare; return c.from.label === a && c.to.label === b; }, [from, to]);
      await page.waitForFunction((a) => document.querySelector('#compare-from')?.textContent.includes(a), from);
    };
    assert.deepEqual([await side('from'), await side('to')], ['bbbbbbb Second feature', 'Working copy']);
    assert.equal(await page.locator('#view-root .file-header').count(), 0, 'the file is named once');
    assert.equal(await page.locator('#compare-older').isDisabled(), true);
    await page.click('#compare-newer');
    await sides('aaaaaaa', 'Working copy');
    assert.equal(await page.locator('#compare-newer').isDisabled(), true);
    await page.click('#compare-to');
    assert.equal((await rows())[0], 'Working copy');
    await page.locator('.palette-row', { hasText: 'Second feature' }).click();
    await sides('aaaaaaa', 'bbbbbbb');
    assert.deepEqual(await last(), ['a', 'b', false]);
    await page.click('#compare-from');
    assert.match(await page.textContent('.palette-row.selected'), /Initial commit/, 'starts on the version shown');
    await page.keyboard.press('Escape');
    await page.click('#compare-to');
    await page.locator('.palette-row', { hasText: 'Working copy' }).click();
    await sides('aaaaaaa', 'Working copy');
    await page.focus('#compare-swap');
    await page.keyboard.press('Enter');
    await sides('Working copy', 'aaaaaaa');
    assert.deepEqual(await last(), ['a', null, true]);
    assert.equal(await page.evaluate(() => document.activeElement.id), 'compare-swap', 'the keyboard stays on the button');
    // A version without the file says so.
    await page.evaluate(() => { window.__E2E__.missingAt = ['b'.repeat(40)]; });
    await page.click('#compare-older');
    await sides('aaaaaaa', 'aaaaaaa');
    await page.click('#compare-older');
    await page.getByText('This file does not exist in bbbbbbb.').waitFor();
    await page.keyboard.press('Escape');
    // Merging offers every branch but the current one.
    await page.click('[data-action="sidebar-tab"][data-tab="scm"]');
    await page.click('[data-action="git-more"]');
    await page.locator('.context-menu button', { hasText: 'Merge Branch' }).click();
    await page.waitForSelector('.palette-group');
    assert.deepEqual(await rows(), ['feature', 'origin/topic', 'v1.2', 'v1.1']);
    await page.keyboard.press('Enter');
    await waitCall(page, 'git_merge');
    assert.equal((await called(page, 'git_merge'))[0].branch, 'feature');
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
    await page.getByText('points to a file outside the open folder').first().waitFor();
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

  async 'search results show the match and open right at it'(open) {
    const page = await open(() => {
      const { files } = window.__E2E__;
      const many = (n, at, text) => Array.from({ length: n }, (_, i) => (i === at ? text : `line ${i + 1}`)).join('\n');
      files['src/main.rs'] = many(300, 200, 'let needle = 1;');
      files['README.md'] = many(120, 90, 'a needle here');
      files['note.txt'] = `${'x'.repeat(600)} needle ${'y'.repeat(600)}`;
      files['icon.svg'] = '<svg xmlns="http://www.w3.org/2000/svg">\n<!-- needle -->\n</svg>';
    });
    await page.click('[data-action="sidebar-tab"][data-tab="search"]');
    await page.fill('#search-query', 'needle');
    await page.waitForSelector('.search-hit');
    assert.deepEqual(new Set(await page.locator('.search-hit mark').allTextContents()), new Set(['needle']));
    const inView = await page.locator('.search-hit[data-rel="note.txt"]').evaluate((row) => {
      const mark = row.querySelector('mark').getBoundingClientRect();
      return mark.right < row.getBoundingClientRect().right;
    });
    assert.ok(inView, 'the match in a long line is visible in its row');

    const shown = () => page.evaluate(() => {
      const { state } = window.__tinta;
      const tab = state.groups.left.tabs.find((t) => t.id === state.groups.left.activeId);
      const box = document.querySelector('.cm-scroller').getBoundingClientRect();
      const line = document.querySelector('[class*="cm-flash-"]')?.getBoundingClientRect();
      const { from, to } = tab.cmState?.selection.main || {};
      return { rel: tab.rel, text: tab.cmState?.sliceDoc(from, to), at: line && (line.top - box.top) / box.height };
    });
    const openHit = async (rel) => {
      await page.click(`.search-hit[data-rel="${rel}"]`);
      await page.waitForFunction((r) => {
        const { left } = window.__tinta.state.groups;
        const selected = document.querySelector('.search-hit.selected');
        return selected?.dataset.rel === r && left.tabs.find((t) => t.id === left.activeId)?.rel === r && document.querySelector('[class*="cm-flash-"]');
      }, rel);
      return shown();
    };
    for (const rel of ['src/main.rs', 'README.md']) {
      assert.equal((await openHit(rel)).text, 'needle');
      await page.waitForFunction(() => {
        const box = document.querySelector('.cm-scroller').getBoundingClientRect();
        const line = document.querySelector('[class*="cm-flash-"]').getBoundingClientRect();
        const at = (line.top - box.top) / box.height;
        return at > 0.25 && at < 0.75;
      });
    }
    assert.equal((await openHit('icon.svg')).text, 'needle', 'a file in preview shows its source');
    await page.evaluate(async () => { (await window.__tinta.openFile('README.md')).view = 'preview'; });
    assert.equal((await openHit('README.md')).text, 'needle');

    // The match moves when lines are added above it.
    await openHit('src/main.rs');
    await page.keyboard.press(DOC_START);
    await page.keyboard.type('new\nlines\n');
    assert.equal((await openHit('src/main.rs')).text, 'needle');

    await page.click('.search-file[data-rel="README.md"]');
    assert.equal(await page.locator('.search-hit[data-rel="README.md"]').count(), 0);
    await page.focus('#search-query');
    await page.keyboard.press('ArrowDown');
    await page.keyboard.press('ArrowDown');
    assert.match(await page.evaluate(() => document.activeElement.className), /search-hit/);
  },

  async 'a click still counts when the panel is redrawn under it'(open) {
    const page = await open(() => {
      window.__E2E__.files['README.md'] = 'needle\n';
    });
    await page.click('[data-action="sidebar-tab"][data-tab="search"]');
    await page.fill('#search-query', 'needle');
    await page.waitForSelector('.search-hit[data-rel="README.md"]');
    const press = async (redraw) => {
      const box = await page.locator('.search-file[data-rel="README.md"]').boundingBox();
      await page.mouse.move(box.x + 60, box.y + box.height / 2);
      await page.mouse.down();
      if (redraw) await page.evaluate(() => { const list = document.getElementById('search-results'); list.innerHTML = String(list.innerHTML); });
      await page.mouse.up();
      return page.locator('.search-hit[data-rel="README.md"]').count();
    };
    assert.equal(await press(true), 0, 'folded once');
    assert.notEqual(await press(true), 0, 'unfolded once');
    assert.equal(await press(false), 0, 'an ordinary click counts once');
  },

  async 'the other side follows when the scroll is reported before the wheel'(open) {
    const page = await open(() => {
      window.__E2E__.files['README.md'] = Array.from({ length: 200 }, (_, i) => `para ${i}\n`).join('\n');
    });
    await page.click('.tree-row[data-rel="README.md"]');
    await page.click('[data-action="tab-view"][data-view="split"]');
    await page.waitForFunction(() => document.querySelector('.preview-pane').textContent.includes('para 199'));
    for (const [from, to] of [['.preview-pane', '.cm-scroller'], ['.cm-scroller', '.preview-pane']]) {
      const follows = await page.evaluate(async ([a, b]) => {
        const [el, other] = [document.querySelector(a), document.querySelector(b)];
        const before = other.scrollTop;
        const scrolled = new Promise((done) => { el.addEventListener('scroll', done, { once: true }); });
        el.scrollTop = el.scrollTop > 1500 ? 500 : 2500;
        await scrolled;
        el.dispatchEvent(new WheelEvent('wheel'));
        // The room to scroll past the last line has nothing beside it in the preview.
        const room = (e) => parseFloat(e.style.getPropertyValue('--room-below')) || 0;
        const part = (e) => e.scrollTop / (e.scrollHeight - e.clientHeight - room(e));
        return Math.abs(other.scrollTop - before) > 100 && Math.abs(part(el) - part(other)) < 0.01;
      }, [from, to]);
      assert.ok(follows, `${to} follows ${from}`);
    }
  },

  async 'a preview redraw does not undo scrolling to the top'(open) {
    const page = await open(() => {
      window.__E2E__.files['README.md'] = Array.from({ length: 200 }, (_, i) => `para ${i}\n`).join('\n');
    });
    await page.click('.tree-row[data-rel="README.md"]');
    await page.click('[data-action="tab-view"][data-view="split"]');
    await page.waitForFunction(() => document.querySelector('.preview-pane').textContent.includes('para 199'));
    await page.evaluate(() => {
      const preview = document.querySelector('.preview-pane');
      preview.dispatchEvent(new WheelEvent('wheel'));
      preview.scrollTop = 2000;
    });
    await page.waitForFunction(() => document.querySelector('.cm-scroller').scrollTop > 500);
    // The redraw comes before the browser has reported the scroll.
    await page.evaluate(() => {
      document.querySelector('.preview-pane').scrollTop = 0;
      document.querySelector('[data-action="refresh-preview"]').click();
    });
    await page.waitForTimeout(300);
    assert.deepEqual(await page.evaluate(() => ['.preview-pane', '.cm-scroller'].map((el) => document.querySelector(el).scrollTop)), [0, 0]);
  },

  async 'many open files stay easy to reach'(open) {
    const page = await open(() => {
      const { files } = window.__E2E__;
      for (let i = 0; i < 18; i++) files[`src/part-${String(i).padStart(2, '0')}.rs`] = `// ${i}\n`;
      files['src/one/index.rs'] = 'one\n';
      files['src/two/index.rs'] = 'two\n';
    });
    const rels = await page.evaluate(async () => {
      const { files } = window.__E2E__;
      const wanted = Object.keys(files).filter((f) => /part-|index/.test(f));
      for (const rel of wanted) await window.__tinta.openFile(rel);
      return wanted;
    });
    const current = () => page.evaluate(() => {
      const g = window.__tinta.state.groups.left;
      return g.tabs.find((t) => t.id === g.activeId).rel;
    });
    const until = (rel) => page.waitForFunction((r) => {
      const g = window.__tinta.state.groups.left;
      return g.tabs.find((t) => t.id === g.activeId)?.rel === r;
    }, rel);
    const last = rels.at(-1);
    const before = rels.at(-2);
    assert.equal(await current(), last);

    // Files with the same name show their folder, and the strip says there is more.
    assert.deepEqual(await page.locator('.tab-chip .tab-folder').allTextContents(), ['one', 'two']);
    assert.ok(await page.evaluate(() => document.querySelector('.tab-strip').classList.contains('more-before')));

    // A quick Ctrl+Tab goes back and forth between two files.
    await page.click('.cm-content');
    await page.keyboard.press('Control+Tab');
    await until(before);
    await page.keyboard.press('Control+Tab');
    await until(last);
    // Holding Control steps through the list; letting go opens the selected one.
    await page.keyboard.down('Control');
    for (let i = 0; i < 3; i++) await page.keyboard.press('Tab');
    assert.equal(await page.locator('.palette-row.selected .label').textContent().then((t) => t.trim().split(' ')[0]), rels.at(-4).split('/').at(-1));
    assert.equal(await current(), last);
    await page.keyboard.up('Control');
    await until(rels.at(-4));
    assert.equal(await page.locator('.palette-card').count(), 0);
    assert.ok(await page.evaluate(() => !!document.activeElement.closest('.cm-editor')), 'typing goes to the file');

    // Escape leaves everything as it was.
    await page.keyboard.down('Control');
    await page.keyboard.press('Tab');
    await page.keyboard.press('Escape');
    await page.keyboard.up('Control');
    assert.equal(await current(), rels.at(-4));

    // The list can be searched, also by folder, and files closed from it.
    await page.click('.tab-list-button');
    await page.keyboard.type('two/ind');
    await page.keyboard.press('Enter');
    await until('src/two/index.rs');
    await page.keyboard.press(`${MOD}+Shift+a`);
    await page.keyboard.type('part-03');
    assert.equal(await page.locator('.palette-row').count(), 1);
    await page.hover('.palette-row');
    await page.click('.palette-row .tab-close');
    await page.waitForFunction(() => !window.__tinta.state.groups.left.tabs.some((t) => t.rel === 'src/part-03.rs'));
    assert.equal(await page.evaluate(() => document.activeElement.id), 'palette-input');
    await page.keyboard.press('Escape');

    // Next and previous follow the order of the strip.
    const step = process.platform === 'darwin' ? ['Meta+Shift+BracketLeft', 'Meta+Shift+BracketRight'] : ['Control+PageUp', 'Control+PageDown'];
    await page.keyboard.press(step[0]);
    await until('src/one/index.rs');
    await page.keyboard.press(step[1]);
    await until('src/two/index.rs');
  },

  async 'tabs can be dragged, and closed in bulk without losing changes'(open) {
    const page = await open(() => { for (const n of 'abcd') window.__E2E__.files[`${n}.txt`] = `${n}\n`; });
    await page.evaluate(async () => {
      for (const n of 'abcd') await window.__tinta.openFile(`${n}.txt`);
    });
    const cutOff = await page.evaluate(async () => {
      await window.__tinta.openFile('README.md');
      await window.__tinta.openFile('d.txt');
      return [...document.querySelectorAll('.tab-name')].filter((el) => {
        const text = document.createRange();
        text.selectNodeContents(el);
        return text.getBoundingClientRect().width > el.getBoundingClientRect().width + 0.05;
      }).map((el) => el.textContent);
    });
    assert.deepEqual(cutOff, [], 'names are whole while there is room');
    const order = () => page.evaluate(() => window.__tinta.state.groups.left.tabs.map((t) => t.name[0]).join(''));
    const chip = (name) => page.locator('.tab-chip', { hasText: `${name}.txt` });
    const drag = async (name, onto, side) => {
      const box = await chip(onto).boundingBox();
      await chip(name).dragTo(chip(onto), { targetPosition: { x: side === 'after' ? box.width - 6 : 6, y: 10 } });
    };
    assert.ok((await order()).includes('abcd'));
    await drag('d', 'b', 'before');
    assert.ok((await order()).includes('adbc'), await order());
    await drag('a', 'c', 'after');
    assert.ok((await order()).includes('dbca'), await order());
    assert.equal(await page.locator('.drop-before, .drop-after').count(), 0);

    await chip('b').click();
    await typeAtEnd(page, 'x');
    await chip('d').click({ button: 'right' });
    await page.locator('.context-menu button', { hasText: 'Close Saved' }).click();
    await page.waitForFunction(() => window.__tinta.state.groups.left.tabs.length === 1);
    assert.equal(await order(), 'b');
  },

  async 'the app comes with its own fonts, ready when it starts'(open) {
    const page = await open(() => { window.__E2E__.files['note.txt'] = '// a\n'; });
    const fonts = await page.evaluate(() => {
      const loaded = [...document.fonts].filter((f) => f.status === 'loaded').map((f) => `${f.family.replaceAll('"', '')} ${f.style}`);
      const family = (el) => getComputedStyle(document.querySelector(el)).fontFamily.split(',')[0].replaceAll('"', '');
      return { loaded, ui: family('.tab-chip'), code: family('.cm-content') };
    });
    assert.deepEqual([fonts.ui, fonts.code], ['Geist Variable', 'Geist Mono Variable']);
    assert.ok(fonts.loaded.includes('Geist Variable normal') && fonts.loaded.includes('Geist Mono Variable normal'), fonts.loaded.join());
    // The caret goes by the width the editor measured, so it has to have measured this font.
    await page.click('.cm-content');
    await page.keyboard.press(DOC_START);
    await page.keyboard.press('End');
    await page.waitForFunction(() => {
      const text = document.createRange();
      text.selectNodeContents(document.querySelector('.cm-line'));
      return Math.abs(document.querySelector('.cm-cursor-primary').getBoundingClientRect().left - text.getBoundingClientRect().right) < 2;
    });
  },

  async 'errors say what happened in plain words'(open) {
    const page = await open();
    const fail = (cmd, error) => page.evaluate(([c, e]) => { window.__E2E__.errors = { [c]: e }; }, [cmd, error]);
    const toast = page.locator('.toast.error').last().locator('.toast-text');
    const openPicker = () => page.keyboard.press(`${MOD}+o`);
    // The reason follows what did not work, with nothing technical in it.
    await fail('pick_file', 'The disk is full. Free some space, then try again.');
    await openPicker();
    await page.locator('.toast.error').waitFor();
    assert.equal(await toast.textContent(), 'Could not open the file. The disk is full. Free some space, then try again.');
    assert.equal(await page.locator('.toast.error .btn').count(), 0);
    // Technical text is one click away, whether it was marked as such or not.
    for (const raw of ['The system reported a problem.\nDetails: odd (os error 42)', '15:59: execution error: Something odd (os error 42)']) {
      await page.locator('.toast-close').last().click();
      await fail('pick_file', raw);
      await openPicker();
      await page.locator('.toast.error').waitFor();
      assert.doesNotMatch(await toast.textContent(), /odd|os error|Details:/);
      await page.locator('.toast.error').getByText('Details').click();
      assert.match(await page.locator('.git-error-card pre').textContent(), /odd \(os error 42\)/);
      await page.keyboard.press('Escape');
      await page.locator('.git-error-card').waitFor({ state: 'detached' });
      await openPicker();
      await page.locator('.toast.error').waitFor();
    }
    // Git's own words stay under the details too.
    await page.evaluate(() => { window.__E2E__.errors = null; window.__E2E__.gitFails = { git_fetch: { context: 'Fetch failed' } }; });
    await page.click('[data-action="sidebar-tab"][data-tab="scm"]');
    await page.click('[data-action="git-more"]');
    await page.getByRole('menuitem', { name: 'Fetch', exact: true }).click();
    const card = page.locator('.git-error-card');
    await card.waitFor();
    assert.equal(await card.locator('.panel-header strong').textContent(), 'Could not fetch');
    assert.equal(await card.locator('p').textContent(), 'What to do.');
    assert.equal(await card.locator('details').getAttribute('open'), null);
  },

  async 'a folder on Windows goes by its name'(open) {
    const page = await open(() => { Object.assign(window.__E2E__, { platform: 'windows', root: 'C:\\Users\\sam\\ledger' }); });
    assert.match(await page.textContent('#project-title'), /^ledger\b/);
    // A file of this folder opens in it.
    await page.evaluate(() => { window.__E2E__.picked = 'c:\\users\\sam\\ledger\\src\\main.rs'; });
    await page.keyboard.press('Control+o');
    await page.locator('.tab-chip.active', { hasText: 'main.rs' }).waitFor();
    assert.match(await page.textContent('#project-title'), /^ledger\b/);
  },

  async 'Windows gets its window buttons in the top bar'(open) {
    const page = await open(() => { Object.defineProperty(navigator, 'userAgent', { value: 'Windows NT 10.0' }); });
    const buttons = page.locator('#window-buttons button');
    assert.equal(await buttons.count(), 3);
    const [bar, last] = await Promise.all([page.locator('#window-buttons').boundingBox(), page.locator('.topbar-actions .icon-btn').last().boundingBox()]);
    assert.ok(last.x + last.width <= bar.x && bar.x + bar.width === 1180, 'they cover nothing');
    // They work under a dialog too, and leave the focus where it was.
    await page.click('.cm-content');
    await page.click('.window-minimize');
    assert.ok(await page.evaluate(() => document.activeElement.classList.contains('cm-content')));
    await page.keyboard.press(`${MOD}+,`);
    await page.click('.window-toggle_maximize');
    await page.click('.window-close');
    for (const cmd of ['minimize', 'toggle_maximize', 'close']) assert.equal((await called(page, `plugin:window|${cmd}`)).length, 1, cmd);
    assert.equal(await buttons.nth(1).getAttribute('aria-label'), 'Maximize');
    await page.evaluate(() => { window.__E2E__.maximized = true; window.dispatchEvent(new Event('resize')); });
    await page.locator('#window-buttons [aria-label="Restore"]').waitFor();
    // A tap on the bar is not a drag; moving while pressed is, and a double-click maximizes.
    await page.keyboard.press('Escape');
    await page.locator('#settings-page, .settings-page, .overlay-backdrop').first().waitFor({ state: 'detached' });
    const title = await page.locator('#project-title').boundingBox();
    const [x, y] = [title.x + 5, title.y + title.height / 2];
    const drags = async () => (await called(page, 'plugin:window|start_dragging')).length;
    await page.mouse.click(x, y);
    await page.mouse.move(x + 40, y);
    assert.equal(await drags(), 0);
    await page.mouse.move(x, y);
    await page.mouse.down();
    await page.mouse.move(x + 30, y + 10, { steps: 5 });
    await page.mouse.up();
    assert.equal(await drags(), 1);
    await page.mouse.dblclick(x, y);
    assert.equal((await called(page, 'plugin:window|toggle_maximize')).length, 2);
  },

  async 'completions say what each entry is'(open) {
    const page = await open(() => {
      window.__E2E__.localCompletions = [{ label: 'total', kind: 'word', detail: '×2' }, { label: 'tpl', kind: 'snippet', template: 'x' }];
      window.__E2E__.completions = [
        { label: 'total', kindLabel: 'method' }, { label: 'title', kindLabel: 'property' }, { label: 'told', kindLabel: 'fn', deprecated: true },
      ];
      window.__E2E__.resolved = [null, { detail: '(property) Cart.title: string', documentation: 'Shown at the **top**.' }];
    });
    await page.click('.tree-row[data-rel="src/main.rs"]');
    await page.waitForFunction(() => window.__tinta.state.lspOpen.has('src/main.rs'));
    await typeAtEnd(page, 't');
    const row = (label) => page.locator('.cm-tooltip-autocomplete li').filter({ has: page.getByText(label, { exact: true }) });
    await row('total').waitFor();
    assert.equal(await row('total').count(), 1, 'the server entry replaces the guess from the file');
    assert.deepEqual(await row('total').locator('span:not(.cm-completionLabel *)').allTextContents(), ['M', 'total', 'method']);
    assert.equal(await row('title').locator('.completion-kind').textContent(), 'property');
    assert.match(await row('told').getAttribute('class'), /completion-deprecated/);
    assert.equal(await row('tpl').count(), 1);
    await page.waitForFunction(() => /Cart\.title: string\s*Shown at the top/.test(document.querySelector('.cm-completionInfo')?.textContent));
  },

  async 'a slow language server adds to the list when it answers'(open) {
    const page = await open(() => {
      window.__E2E__.completionHeld = new Promise((resolve) => { window.__E2E__.answerCompletion = resolve; });
      window.__E2E__.localCompletions = [{ label: 'total', kind: 'word', detail: '×2' }];
      window.__E2E__.completions = [{ label: 'total', kindLabel: 'method' }];
    });
    await page.click('.tree-row[data-rel="src/main.rs"]');
    await page.waitForFunction(() => window.__tinta.state.lspOpen.has('src/main.rs'));
    await typeAtEnd(page, 't');
    const kinds = () => page.locator('.cm-tooltip-autocomplete .completion-kind').allTextContents();
    await page.waitForSelector('.cm-tooltip-autocomplete');
    assert.deepEqual(await kinds(), ['word']);
    await page.evaluate(() => window.__E2E__.answerCompletion());
    await page.waitForFunction(() => document.querySelector('.cm-tooltip-autocomplete .completion-kind')?.textContent === 'method');
    assert.deepEqual(await kinds(), ['method']);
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

  async 'the text is drawn on whole pixels, with guides, types and definitions marked'(open) {
    const page = await open(() => {
      window.__E2E__.files['src/main.rs'] = 'use std::fs::File;\n\nfn start() {\n    if ready {\n        go();\n    }\n}\n';
    });
    await page.click('.tree-row[data-rel="src/main.rs"]');
    await page.waitForSelector('.tok-type');
    const seen = await page.evaluate(() => {
      const lines = [...document.querySelectorAll('.cm-line')];
      const span = (text) => [...document.querySelectorAll('.cm-line span')].find((el) => el.textContent === text && !el.children.length);
      const probe = document.body.appendChild(document.createElement('i'));
      const color = (name) => {
        probe.style.color = `var(--syn-${name})`;
        return getComputedStyle(probe).color;
      };
      return {
        tops: lines.map((el) => el.getBoundingClientRect().top % 1),
        guides: lines.map((el) => (el.style.getPropertyValue('--guides').match(/var\(--guide/g) || []).length / 2),
        file: getComputedStyle(span('File')).color === color('type'),
        start: getComputedStyle(span('start')).color === color('function'),
        weight: getComputedStyle(span('start')).fontWeight,
      };
    });
    assert.ok(seen.tops.every((top) => top === seen.tops[0]), `rows are equally high: ${seen.tops}`);
    assert.deepEqual(seen.guides.slice(0, 7), [0, 0, 0, 1, 2, 1, 0]);
    assert.ok(seen.file, 'an imported type has the color of types');
    assert.ok(seen.start, 'a function has its color where it is defined');
    assert.equal(seen.weight, '600');
  },

  async 'long files scroll past their end, and short ones have no minimap'(open) {
    const page = await open(() => {
      window.__E2E__.files['src/main.rs'] = Array.from({ length: 200 }, (_, i) => `let line_${i} = ${i};`).join('\n');
      window.__E2E__.files['src/short.rs'] = 'fn main() {}\n';
    });
    const map = page.locator('[data-minimap="left"]');
    await page.click('.tree-row[data-rel="src/main.rs"]');
    await map.waitFor({ state: 'visible' });
    await page.waitForFunction(() => {
      const scroller = document.querySelector('.cm-scroller');
      scroller.scrollTop = 1e6;
      const last = [...document.querySelectorAll('.cm-line')].at(-1);
      const gap = scroller.getBoundingClientRect().bottom - last.getBoundingClientRect().bottom;
      return last.textContent.includes('line_199') && gap > scroller.clientHeight * 0.3;
    });
    await page.click('.tree-row[data-rel="src/short.rs"]');
    await map.waitFor({ state: 'hidden' });
    await page.waitForFunction(() => {
      const scroller = document.querySelector('.cm-scroller');
      return scroller.scrollHeight === scroller.clientHeight;
    });
    await page.click('.tree-row[data-rel="src/main.rs"]');
    await map.waitFor({ state: 'visible' });
  },

  async 'the find bar has one row, and its options change what is found'(open) {
    const page = await open(() => {
      window.__E2E__.files['note.txt'] = 'word Word words w.rd\n';
    });
    await page.setViewportSize({ width: 720, height: 600 });
    await page.click('.tree-row[data-rel="note.txt"]');
    await page.click('.cm-content');
    await page.keyboard.press(`${MOD}+f`);
    await page.keyboard.type('word');
    const count = (text) => page.waitForFunction((t) => document.querySelector('.find-count').textContent === t, text);
    await count('3 found');
    await page.click('.cm-search [name="case"]');
    await count('2 found');
    await page.click('.cm-search [name="word"]');
    await count('1 found');
    await page.click('.cm-search [name="case"]');
    await page.click('.cm-search [name="word"]');
    await page.click('.cm-search [name="re"]');
    await page.fill('.cm-search [name="search"]', 'w.rd');
    await count('4 found');
    await page.focus('.cm-search [name="search"]');
    await page.keyboard.press('Enter');
    await page.waitForFunction(() => /^\d of 4$/.test(document.querySelector('.find-count').textContent));
    const middles = await page.evaluate(() => [...document.querySelectorAll('.find-row:first-child button')].map((el) => {
      const box = el.getBoundingClientRect();
      return Math.round(box.top + box.height / 2);
    }));
    assert.ok(Math.max(...middles) - Math.min(...middles) <= 1, `all buttons are on one row: ${middles}`);
    await page.click('.replace-toggle');
    await page.fill('.cm-search [name="replace"]', 'x');
    await page.click('.cm-search [name="replaceAll"]');
    await page.waitForFunction(() => document.querySelector('.cm-line').textContent === 'x x xs x');
    await page.click('.cm-search [name="close"]');
    await page.waitForSelector('.cm-search', { state: 'detached' });
  },

  async 'the find bar counts matches'(open) {
    const page = await open();
    await page.click('.tree-row[data-rel="note.txt"]');
    await page.click('.cm-content');
    await page.keyboard.press(`${MOD}+f`);
    await page.waitForSelector('.cm-search');
    await page.keyboard.type('needle');
    await page.waitForFunction(() => /^\d+ (of|found)/.test(document.querySelector('.find-count')?.textContent));
    await page.keyboard.type(' not in this file');
    await page.waitForFunction(() => document.querySelector('.find-count').textContent === 'No results');
  },

  async 'restored tabs keep their order, position and text without being shown'(open) {
    const page = await open(() => {
      window.__TINTA_BOOT__ = { windowId: 'main', root: '/ws' }; // no file to open, so the session decides
      window.__E2E__.session = {
        openFiles: ['README.md', 'src/main.rs', 'note.txt'], activeFile: 'src/main.rs', rightOpenFiles: [],
        tabLayouts: [{ rel: 'note.txt', view: 'source', caret: 3, collapsedFolds: [] }],
      };
    });
    const left = () => page.evaluate(() => {
      const { tabs, activeId } = window.__tinta.state.groups.left;
      return { rels: tabs.map((t) => t.rel), active: tabs.find((t) => t.id === activeId)?.rel, unread: tabs.filter((t) => !t.text).length, dirty: document.querySelectorAll('.tab-chip.dirty').length };
    });
    assert.deepEqual(await left(), { rels: ['README.md', 'src/main.rs', 'note.txt'], active: 'src/main.rs', unread: 0, dirty: 0 });
    // A tab that was never shown still saves where its cursor was.
    await page.click('.tab-chip[title="README.md"]');
    await page.waitForFunction(() => window.__E2E__.savedStates.at(-1)?.activeFile === 'README.md');
    assert.equal(await page.evaluate(() => window.__E2E__.savedStates.at(-1).tabLayouts.find((l) => l.rel === 'note.txt').caret), 3);
    await page.click('.tab-chip[title="note.txt"]');
    await page.waitForFunction(() => document.getElementById('status-cursor').textContent === 'Ln 1, Col 4');
  },

  async 'a tab is unsaved only while its text differs'(open) {
    const page = await open();
    await page.click('.tree-row[data-rel="note.txt"]');
    await page.click('.cm-content');
    await page.keyboard.type('x');
    await page.waitForSelector('.tab-chip.dirty');
    await page.keyboard.press('Backspace');
    await page.waitForFunction(() => !document.querySelector('.tab-chip.dirty'));
    // The same length, but not the same text.
    await page.keyboard.press('Shift+ArrowRight');
    await page.keyboard.type('Z');
    await page.waitForSelector('.tab-chip.dirty');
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

  async 'hidden documents are safe in Preview and History, and Find reveals the current source'(open) {
    const page = await open();
    const before = await tabText(page, 'note.txt');
    await page.click('.tree-row[data-rel="icon.svg"]');
    await page.waitForSelector('.preview-pane img');
    await page.keyboard.press(`${MOD}+Shift+k`);
    await runCommand(page, 'Delete Line');
    assert.equal(await tabText(page, 'note.txt'), before);
    await page.keyboard.press(`${MOD}+f`);
    await page.waitForSelector('.cm-search input[name="search"]:focus');
    assert.match(await page.textContent('.cm-content'), /<svg/);
    await page.keyboard.press('Escape');
    const source = await tabText(page, 'icon.svg');
    await page.click('[data-action="sidebar-tab"][data-tab="scm"]');
    await page.click('[data-action="show-history"]');
    await page.waitForSelector('.commit-row');
    await runCommand(page, 'Delete Line');
    assert.equal(await tabText(page, 'icon.svg'), source);
  },

  async 'diagram export draws the edited source and asks before overwriting'(open) {
    const page = await open(() => {
      window.__E2E__.files['flow.mmd'] = 'graph TD\nA[Apple] --> B[Banana]';
      window.__E2E__.files['flow.svg'] = 'original';
    });
    await page.click('.tree-row[data-rel="flow.mmd"]');
    await page.waitForSelector('.preview-pane svg');
    await page.click('[data-view="source"]');
    await page.click('.cm-content');
    await page.keyboard.press(`${MOD}+a`);
    await page.keyboard.insertText('graph TD\nC[Cat] --> D[Dog]');
    await page.click('[data-action="export-diagram"]');
    await button(page, 'Cancel').click();
    assert.equal(await disk(page, 'flow.svg'), 'original');
    await page.click('[data-action="export-diagram"]');
    await button(page, 'Replace').click();
    await page.waitForFunction(() => window.__E2E__.files['flow.svg'].includes('Cat'));
    assert.doesNotMatch(await disk(page, 'flow.svg'), /Apple/);
  },

  async 'narrow Markdown splits retain space for source, preview and controls'(open) {
    const page = await open(() => {
      window.__E2E__.files['long_documentation_filename_for_release_notes.md'] = '# Heading\n'.repeat(350);
    });
    await page.setViewportSize({ width: 900, height: 560 });
    await page.click('.tree-row[data-rel^="long_documentation"]');
    await page.click('[data-action="tab-view"][data-view="split"]');
    await page.keyboard.press(`${MOD}+Backslash`);
    await page.waitForSelector('.preview-pane h1');
    assert.ok(await page.locator('[data-editor="left"]').evaluate((el) => el.clientWidth > 250 && el.clientHeight > 100));
    assert.ok(await page.locator('[data-preview="left"]').evaluate((el) => el.clientWidth > 250 && el.clientHeight > 100));
    assert.ok(await page.locator('[data-toolbar="left"]').evaluate((el) => el.scrollWidth <= el.clientWidth));
  },

  async 'a large image fits below ten percent and reports zoom after resizing'(open) {
    const page = await open();
    await page.evaluate(() => {
      const canvas = document.createElement('canvas');
      canvas.width = 4000;
      canvas.height = 3000;
      window.__E2E__.media['img.png'].base64 = canvas.toDataURL().split(',')[1];
    });
    await page.setViewportSize({ width: 900, height: 560 });
    await page.click('.tree-row[data-rel="img.png"]');
    await page.waitForFunction(() => document.querySelector('.image-viewer img')?.naturalWidth === 4000);
    await page.keyboard.press(`${MOD}+Backslash`);
    const checkFit = (small) => page.waitForFunction((belowTen) => {
      const img = document.querySelector('.image-viewer img');
      const width = img.getBoundingClientRect().width;
      const percent = Math.round(width / img.naturalWidth * 100);
      return width > 0 && width <= img.parentElement.clientWidth && (percent < 10) === belowTen
        && document.querySelector('[data-action="zoom-fit"]').textContent === percent + '%';
    }, small);
    await checkFit(true);
    await page.setViewportSize({ width: 1600, height: 1000 });
    await checkFit(false);
  },

  async 'the selected tab survives a narrower strip and selection counts update immediately'(open) {
    const page = await open(() => {
      for (let i = 0; i < 8; i++) window.__E2E__.files['page' + i + '.txt'] = 'sample';
    });
    await page.setViewportSize({ width: 1600, height: 1000 });
    await page.evaluate(async () => {
      for (let i = 0; i < 8; i++) await window.__tinta.openFile('page' + i + '.txt');
    });
    await page.setViewportSize({ width: 900, height: 560 });
    await page.waitForFunction(() => {
      const active = document.querySelector('.tab-chip.active');
      return active.getBoundingClientRect().right <= active.parentElement.getBoundingClientRect().right + 1;
    });
    await page.click('.cm-content');
    await page.keyboard.press(`${MOD}+a`);
    await page.waitForFunction(() => document.querySelector('#status-cursor').textContent.includes('6 selected'));
  },

  async 'an empty split pane can be chosen, and closing the split keeps unsaved tabs'(open) {
    const page = await open();
    await page.keyboard.press(`${MOD}+Backslash`);
    await page.waitForFunction(() => window.__tinta.state.splitOpen);
    await page.mouse.click(1000, 690); // below the welcome screen's buttons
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
    await page.locator('.toast', { hasText: 'Code help for JavaScript and TypeScript is not available' }).getByText('Details').click();
    await page.locator('.git-error-card pre', { hasText: 'no TypeScript here' }).waitFor();
  },

  async 'hover documentation wraps, stays by its word and closes on time'(open) {
    const page = await open(() => {
      const long = 'fn main(' + 'argument_with_a_long_name: SomeVeryLongTypeName, '.repeat(6) + ')';
      window.__E2E__.hover = `\`\`\`rust\n${long}\n\`\`\`\n\n${'unbroken'.repeat(40)}\n\n| a | b |\n|---|---|\n| ${'x'.repeat(200)} | y |`;
      window.__E2E__.files['src/main.rs'] = '\n'.repeat(12) + 'fn main() {}\n';
    });
    await page.click('.tree-row[data-rel="src/main.rs"]');
    await page.waitForFunction(() => window.__tinta.state.lspOpen.has('src/main.rs'));
    const word = page.locator('.cm-line', { hasText: 'fn main' }).locator('span', { hasText: /^main$/ });
    await word.hover();
    await page.waitForSelector('.cm-tooltip-hover .hover-card');
    const fit = await page.evaluate(() => {
      const tip = document.querySelector('.cm-tooltip-hover');
      const box = tip.getBoundingClientRect();
      const line = [...document.querySelectorAll('.cm-line')].find((l) => l.textContent.startsWith('fn main')).getBoundingClientRect();
      return {
        inside: box.left >= 0 && box.top >= 0 && box.right <= innerWidth && box.bottom <= innerHeight,
        covers: box.top < line.bottom - 4 && box.bottom > line.top + 4, // the line box is taller than its text
      };
    });
    assert.deepEqual([fit.inside, fit.covers], [true, false]);
    assert.ok(await page.evaluate(() => { const t = document.querySelector('.cm-tooltip-hover'); return t.scrollWidth <= t.clientWidth + 1; }), 'nothing scrolls sideways');
    // The pointer can move onto it to scroll or select, and it closes once the pointer leaves.
    const box = await page.locator('.cm-tooltip-hover').boundingBox();
    await page.mouse.move(box.x + 20, box.y + box.height - 10, { steps: 8 });
    await page.waitForTimeout(200);
    assert.equal(await page.locator('.cm-tooltip-hover').count(), 1);
    await page.mouse.move(700, 650, { steps: 4 });
    await page.waitForFunction(() => !document.querySelector('.cm-tooltip-hover'));
    // Opened from the keyboard, it closes with Escape, and never outlives its tab.
    const openHover = async () => {
      await word.click();
      await page.keyboard.press(`${MOD}+i`);
      await page.waitForSelector('.hover-card');
    };
    await openHover();
    await page.keyboard.press('Escape');
    await page.waitForFunction(() => !document.querySelector('.hover-card'));
    // The pointer still rests on the word, which must not open it again.
    await page.waitForTimeout(700);
    assert.equal(await page.locator('.hover-card').count(), 0);
    await openHover();
    await page.keyboard.press(`${MOD}+1`);
    await page.waitForFunction(() => !document.querySelector('.hover-card'));
    await page.keyboard.press(`${MOD}+2`);
    await page.waitForTimeout(200);
    assert.equal(await page.locator('.hover-card').count(), 0);
  },

  async 'errors and documentation share one popover'(open) {
    const page = await open(() => {
      window.__E2E__.lspOpenRels.push('note.txt');
      window.__E2E__.lspEvents[0].diagnostics[0].message = 'expected '.repeat(5) + 'T'.repeat(300);
    });
    await page.evaluate(() => window.__tinta.state.lspOpen.add('note.txt'));
    await page.locator('.cm-lintRange').first().hover();
    await page.waitForFunction(() => document.querySelector('.cm-tooltip-hover .cm-diagnostic') && document.querySelector('.cm-tooltip-hover .hover-card'));
    assert.equal(await page.locator('.cm-tooltip-hover').count(), 1);
    assert.ok(await page.evaluate(() => { const t = document.querySelector('.cm-tooltip-hover'); return t.scrollWidth <= t.clientWidth + 1; }));
  },

  async 'signature help sits by the call and closes with Escape or on blur'(open) {
    const page = await open(() => {
      window.__E2E__.signature = { name: 'greet', params: Array.from({ length: 14 }, (_, i) => `parameter_number_${i}: SomeLongType`), returnType: 'String', activeParam: 1 };
      window.__E2E__.files['src/main.rs'] = '\n'.repeat(12);
    });
    await page.click('.tree-row[data-rel="src/main.rs"]');
    await page.waitForFunction(() => window.__tinta.state.groups.left.tabs.length === 2);
    await typeAtEnd(page, 'greet(');
    await page.waitForSelector('.signature-card');
    await page.waitForFunction(() => document.querySelector('.signature-card').getBoundingClientRect().top > 0); // placed
    const place = await page.evaluate(() => {
      const card = document.querySelector('.signature-card');
      const box = card.getBoundingClientRect();
      const caret = document.querySelector('.cm-cursor-primary').getBoundingClientRect();
      return { gap: caret.top - box.bottom, wraps: card.scrollWidth <= card.clientWidth + 1, right: box.right <= innerWidth };
    });
    assert.ok(place.gap >= -2 && place.gap < 12, `sits just above the caret (gap ${place.gap})`);
    assert.deepEqual([place.wraps, place.right], [true, true]);
    await page.keyboard.press('Escape');
    await page.waitForFunction(() => !document.querySelector('.signature-card'));
    await page.keyboard.type('1,');
    await page.waitForSelector('.signature-card');
    await page.click('#tree-filter');
    await page.waitForFunction(() => !document.querySelector('.signature-card'));
  },

  async 'menus and the coverage popover open by their buttons and wrap'(open) {
    const page = await open();
    await page.click('[data-action="toggle-coverage-popover"]');
    const near = await page.evaluate(() => {
      const a = document.querySelector('.coverage-popover').getBoundingClientRect();
      const b = document.querySelector('[data-action="toggle-coverage-popover"]').getBoundingClientRect();
      return [Math.abs(a.left - b.left) < 2, a.bottom <= b.top];
    });
    assert.deepEqual(near, [true, true]);
    await page.keyboard.press('F1');
    await page.waitForSelector('.palette-card');
    assert.equal(await page.locator('.coverage-popover').count(), 0, 'makes way for a dialog');
    await page.keyboard.press('Escape');
    await page.click('[data-action="sidebar-tab"][data-tab="scm"]');
    await page.click('[data-action="git-more"]');
    await page.waitForSelector('.context-menu');
    await page.keyboard.press('ArrowUp');
    assert.match(await page.evaluate(() => document.activeElement.textContent), /Discard All/);
    await page.click('[data-action="git-more"]');
    assert.equal(await page.locator('.context-menu').count(), 0, 'the button closes its menu again');
    await page.setViewportSize({ width: 900, height: 300 });
    await page.click('[data-action="sidebar-tab"][data-tab="files"]');
    await page.locator('.tree-row').first().click({ button: 'right' });
    const box = await page.locator('.context-menu').boundingBox();
    assert.ok(box.y >= 0 && box.y + box.height <= 300, 'a tall menu stays inside the window');
  },

  async 'toasts wrap, do not repeat and wait for the reader'(open) {
    const page = await open(() => { window.__E2E__.files['README.md'] = `[x](../${'deep/'.repeat(5)}../../../../../../../out)`; });
    await page.evaluate(() => {
      for (const word of ['one', 'two', 'three', 'four', 'five', 'five']) window.__tinta.toast(`${word} ${'path/'.repeat(60)}`, 'error');
    });
    assert.equal(await page.locator('.toast').count(), 4);
    const sizes = await page.evaluate(() => [...document.querySelectorAll('.toast')].map((t) => [t.scrollWidth <= t.clientWidth + 1, t.getBoundingClientRect().left >= 0]).flat());
    assert.ok(sizes.every(Boolean));
    await page.evaluate(() => window.__tinta.toast('short lived', 'info', 4000)); // time enough for a slow machine to reach it
    await page.locator('.toast', { hasText: 'short lived' }).hover();
    await page.waitForTimeout(4500);
    assert.equal(await page.locator('.toast', { hasText: 'short lived' }).count(), 1);
    await page.locator('.toast', { hasText: 'short lived' }).locator('.toast-close').click();
    assert.equal(await page.locator('.toast', { hasText: 'short lived' }).count(), 0);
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
    await page.click('[data-action="search-more"]');
    await page.fill('#search-replace', 'pin');
    const hit = page.locator('.search-hit[data-rel="src/main.rs"]');
    await hit.hover();
    await hit.locator('.hit-replace').click();
    await waitDisk(page, 'src/main.rs', 'fn main() {\n    println!("pin");\n}\n');
    assert.ok((await disk(page, 'note.txt')).includes('needle'));
  },

  async 'a new branch can start anywhere'(open) {
    const page = await open();
    await page.click('[data-action="sidebar-tab"][data-tab="scm"]');
    await page.click('#branch-button');
    await page.fill('#palette-input', 'my idea');
    await page.locator('.palette-row', { hasText: 'New branch “my-idea”' }).click();
    assert.equal(await page.inputValue('#prompt-input'), 'my idea');
    await page.keyboard.press('Escape');
    await page.click('#branch-button');
    await page.locator('.palette-row', { hasText: 'New Branch…' }).click();
    const create = button(page, 'Create Branch');
    const note = page.locator('#prompt-note');
    assert.equal(await create.isDisabled(), true);
    await page.fill('#prompt-input', 'feature');
    assert.match(await note.textContent(), /already exists/);
    await page.keyboard.press('Enter');
    assert.equal(await page.locator('#prompt-input').count(), 1, 'a bad name keeps the dialog open');
    await page.fill('#prompt-input', 'my new branch');
    assert.equal(await note.textContent(), 'Will be named my-new-branch');
    await page.selectOption('[data-prompt-field="from"]', 'origin/topic');
    await page.uncheck('[data-prompt-field="switch"]');
    await create.click();
    await waitCall(page, 'git_create_branch');
    assert.deepEqual((await called(page, 'git_create_branch'))[0], { root: '/ws', name: 'my-new-branch', from: 'origin/topic', switch: false });
    await page.waitForFunction(() => !window.__tinta.state.gitBusy);

    await page.click('[data-action="show-history"]');
    await page.locator('.commit-row').first().click();
    await page.click('[data-action="commit-more"]');
    await page.locator('.context-menu button', { hasText: 'New Branch Here' }).click();
    const hash = await page.locator('.commit-row.selected').getAttribute('data-hash');
    await page.fill('#prompt-input', 'from-commit');
    await page.keyboard.press('Enter');
    await page.waitForFunction(() => window.__E2E__.calls.filter((c) => c.cmd === 'git_create_branch').length === 2);
    assert.deepEqual((await called(page, 'git_create_branch'))[1], { root: '/ws', name: 'from-commit', from: hash, switch: true });
  },

  async 'the Git menu reaches branch and rebase actions'(open) {
    const page = await open();
    await page.click('[data-action="sidebar-tab"][data-tab="scm"]');
    const choose = async (name) => {
      await page.click('[data-action="git-more"]');
      await page.locator('.context-menu button', { hasText: name }).click();
    };
    await page.click('#branch-button');
    await page.locator('.palette-row', { hasText: 'Check Out Remote Branch' }).click();
    await page.locator('.palette-row', { hasText: 'origin/topic' }).click();
    await waitCall(page, 'git_checkout_remote');
    await page.waitForFunction(() => !window.__tinta.state.gitBusy);
    await choose('Interactive Rebase');
    await page.fill('#palette-input', 'HEAD~2');
    await page.keyboard.press('Enter');
    await page.waitForSelector('#rebase-todo-input');
    assert.equal((await called(page, 'git_rebase_interactive'))[0].onto, 'HEAD~2');
    await page.keyboard.press('Escape');
    await runCommand(page, 'Push with Options…');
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

  async 'nothing in a folder runs until it is trusted'(open) {
    const page = await open(() => { window.__E2E__.untrusted = true; });
    await button(page, 'Browse Safely').waitFor();
    await page.keyboard.press('Enter'); // a stray Enter must not trust anything
    await page.waitForFunction(() => !document.querySelector('.modal-card'));
    await page.click('.tree-row[data-rel="README.md"]');
    await page.click('.side-tab[data-tab="scm"]');
    await page.locator('#sidebar-panel').getByText('not trusted').waitFor();
    await page.click('[data-action="trust-folder"]');
    await button(page, 'Trust Folder').click();
    await page.waitForSelector('#branch-button');
    assert.equal((await called(page, 'trust_folder'))[0].root, '/ws');
  },

  async 'the trust question never blocks closing the window'(open) {
    const page = await open(() => { window.__E2E__.untrusted = true; });
    await button(page, 'Browse Safely').waitFor();
    await page.evaluate(() => window.__E2E__.emit('tinta-quit'));
    await waitCall(page, 'answer_quit');
    assert.equal((await called(page, 'answer_quit'))[0].ready, true);
  },

  async 'steady typing still writes drafts'(open) {
    const page = await open();
    await page.click('.cm-content');
    let written = false;
    for (let i = 0; i < 40 && !written; i++) {
      await page.keyboard.type('x');
      await page.waitForTimeout(150);
      written = await page.evaluate(() => window.__E2E__.drafts.length > 0);
    }
    assert.ok(written);
  },

  async 'a reopened tab shows the file as it is now, or the unsaved text and a conflict'(open) {
    const page = await open();
    const reopen = async () => {
      await page.keyboard.press(`${MOD}+Shift+t`);
      await page.waitForFunction(() => window.__tinta.state.groups.left.tabs.some((t) => t.rel === 'note.txt' && t.text != null));
    };
    await page.click('.cm-content');
    await page.keyboard.press(`${MOD}+w`);
    await page.evaluate(() => { window.__E2E__.files['note.txt'] = 'newer\n'; });
    await reopen();
    assert.equal(await tabText(page, 'note.txt'), 'newer\n');
    await typeAtEnd(page, 'mine');
    await page.keyboard.press(`${MOD}+w`);
    await button(page, "Don't Save").or(button(page, 'Discard')).or(button(page, 'Don’t Save')).click();
    await page.waitForFunction(() => !window.__tinta.state.groups.left.tabs.length);
    await page.evaluate(() => { window.__E2E__.files['note.txt'] = 'theirs\n'; });
    await reopen();
    await page.waitForFunction(() => window.__tinta.state.groups.left.tabs[0].dirty);
    assert.equal(await tabText(page, 'note.txt'), 'newer\nmine');
    await page.click('.cm-content');
    await page.keyboard.press(`${MOD}+s`);
    await button(page, 'Overwrite').waitFor();
    assert.equal(await disk(page, 'note.txt'), 'theirs\n');
  },

  async 'only the commit box commits with the keyboard'(open) {
    const page = await open();
    await page.click('.side-tab[data-tab="scm"]');
    await page.fill('#commit-message', 'half a message');
    await page.click('.cm-content');
    await page.keyboard.press(`${MOD}+Enter`);
    assert.equal((await called(page, 'git_commit')).length, 0);
    await page.click('#commit-message');
    await page.keyboard.press(`${MOD}+Enter`);
    await waitCall(page, 'git_commit');
  },

  async 'dialogs keep the keyboard to themselves'(open) {
    const page = await open();
    await page.click('.cm-content');
    const before = await tabText(page, 'note.txt');
    await runCommand(page, 'Help: Keyboard Shortcuts');
    await page.waitForSelector('.shortcuts-card');
    await page.keyboard.type('abc');
    await page.keyboard.press(`${MOD}+w`);
    assert.equal(await tabText(page, 'note.txt'), before);
    await page.keyboard.press('Escape');
    await page.waitForFunction(() => !document.querySelector('.shortcuts-card') && document.activeElement.closest('.cm-content'));
  },

  async 'typing during a rename across files keeps every edit in place'(open) {
    const setup = (fail) => {
      window.__E2E__.writeDelay = 400;
      window.__E2E__.failWrites = fail ? ['note.txt'] : [];
      const at = (line, from, to, newText) => ({ range: { start: { line, character: from }, end: { line, character: to } }, newText });
      window.__E2E__.lspEdits = [
        { rel: 'src/main.rs', edits: [at(0, 3, 7, 'renamed'), at(1, 4, 11, 'renamed')] },
        { rel: 'note.txt', edits: [at(0, 0, 5, 'renamed')] },
      ];
    };
    const rename = async (fail) => {
      const page = await open(setup, fail);
      await page.click('.tree-row[data-rel="src/main.rs"]');
      await page.waitForFunction(() => window.__tinta.state.groups.left.tabs.length === 2 && window.__tinta.state.lspOpen.has('src/main.rs'));
      await page.locator('.tab-chip', { hasText: 'note.txt' }).click({ button: 'middle' });
      await page.waitForFunction(() => window.__tinta.state.groups.left.tabs.length === 1);
      await page.click('.cm-content');
      await page.keyboard.press(DOC_START);
      await page.keyboard.press('F2');
      await page.waitForSelector('#prompt-input');
      await page.fill('#prompt-input', 'renamed');
      await page.keyboard.press('Enter');
      return page;
    };
    const page = await rename(false);
    await waitCall(page, 'write_text_file');
    await page.click('.cm-content');
    await page.keyboard.press(DOC_START);
    await page.keyboard.type('// typed\n');
    await page.waitForFunction(() => window.__E2E__.files['note.txt'].startsWith('renamed\n'));
    assert.equal(await tabText(page, 'src/main.rs'), '// typed\nfn renamed() {\n    renamed!("needle");\n}\n');
    const failed = await rename(true);
    await failed.locator('.toast.error', { hasText: 'no files were changed' }).waitFor();
    assert.equal(await tabText(failed, 'src/main.rs'), 'fn main() {\n    println!("needle");\n}\n');
  },

  async 'closing a split gives the space back'(open) {
    const page = await open();
    const width = () => page.evaluate(() => document.querySelector('[data-group="left"]').getBoundingClientRect().width);
    const full = await width();
    await page.click('.cm-content');
    await page.waitForTimeout(50); // the editor reports its focus a moment later
    await page.keyboard.press(`${MOD}+Backslash`);
    await page.click('.tree-row[data-rel="README.md"]');
    await page.waitForFunction(() => window.__tinta.state.groups.right.tabs.length === 1);
    assert.ok((await width()) < full * 0.7);
    await page.keyboard.press(`${MOD}+w`);
    await page.waitForFunction(() => !window.__tinta.state.splitOpen);
    assert.equal(await width(), full);
    assert.equal(await page.isVisible('#split-grip'), false);
  },

  async 'the Git panel fits its sidebar and keeps focus'(open) {
    const page = await open(() => {
      const change = (rel, staged) => ({ rel, oldRel: null, status: 'M', staged, unstaged: !staged, conflicted: false });
      const name = 'feature/a-really-long-branch-name-that-goes-on-and-on-and-on';
      window.__E2E__.status = {
        isRepo: true, branch: name, detached: false, ahead: 0, behind: 0, changes: [], conflicts: [], operation: '', rebaseTodo: [], root: '/ws',
        staged: [], unstaged: [change('.gitignore', false), change('b.txt', false)], branches: [{ name, current: true, shortHash: 'a', subject: 's' }],
      };
    });
    await page.click('.side-tab[data-tab="scm"]');
    await page.waitForSelector('#branch-button');
    assert.ok(await page.evaluate(() => {
      const right = document.getElementById('sidebar').getBoundingClientRect().right;
      return [...document.querySelectorAll('#sidebar-panel button, #sidebar-panel select')].every((el) => el.getBoundingClientRect().right <= right);
    }));
    assert.ok(await page.evaluate(() => {
      const text = document.querySelector('.change-row .rel bdi').firstChild;
      const at = (i) => { const r = document.createRange(); r.setStart(text, i); r.setEnd(text, i + 1); return r.getBoundingClientRect().left; };
      return at(0) < at(1);
    }), 'the dot of .gitignore comes first');
    await page.focus('.change-row[data-rel=".gitignore"] [data-action="stage-file"]');
    await page.evaluate(() => { const s = window.__E2E__.status; window.__E2E__.status = { ...s, staged: [s.unstaged[0]], unstaged: [s.unstaged[1]] }; });
    await page.keyboard.press('Enter');
    await page.waitForFunction(() => document.activeElement?.dataset.action === 'stage-file' && document.activeElement.dataset.rel === 'b.txt');
  },

  async 'a branch is reviewed file by file'(open) {
    const page = await open(() => {
      const lines = Array.from({ length: 80 }, (_, i) => ` line ${i}`);
      const patch = `diff --git a/src/old.js b/src/moved.js\nsimilarity index 90%\nrename from src/old.js\nrename to src/moved.js\n@@ -1,82 +1,83 @@\n-const total = one(a);\n+const total = two(a);\n${lines.join('\n')}\n+const last = 1;\n end\n`;
      window.__E2E__.patches = { 'src/moved.js': patch };
      window.__E2E__.files['src/moved.js'] = 'const total = two(a);\n';
    });
    await runCommand(page, 'Review Branch');
    const shown = (rel) => page.waitForFunction((want) => window.__tinta.state.review?.patch && document.querySelector('.review-file.selected')?.dataset.rel === want && document.querySelector('.review-head h2')?.title === want, rel);
    await shown('note.txt');
    const first = (await called(page, 'git_review')).at(-1);
    assert.deepEqual([first.from, first.to ?? null], ['origin/main', null], 'from where the branch split, up to the files on disk');
    assert.match(await page.innerText('#view-root .section-title'), /3 files\s*\+5\s*−2\s*0 viewed/);
    // The keys work at once: next file, next change, viewed.
    await page.keyboard.press('j');
    await shown('src/moved.js');
    assert.equal((await called(page, 'git_diff_range')).find((c) => c.rel === 'src/moved.js').oldRel, 'src/old.js');
    assert.equal(await page.innerText('.file-note'), 'Moved from src/old.js');
    assert.deepEqual(await page.locator('.diff-line .word').allTextContents(), ['one', 'two']);
    assert.ok(await page.locator('.diff-line.add .code span:not(.word)').count() > 0, 'code has its colors');
    await page.keyboard.press('n');
    await page.waitForSelector('.at-change');
    await page.keyboard.press('n');
    await page.waitForFunction(() => document.querySelector('.at-change')?.textContent.includes('const last'));
    assert.ok(await page.evaluate(() => document.querySelector('#view-root .git-detail-scroll').scrollTop > 200));
    await page.keyboard.press('n');
    await shown('fresh.txt');
    await page.keyboard.press('k');
    await shown('src/moved.js');
    await page.keyboard.press('v');
    await shown('fresh.txt');
    assert.match(await page.innerText('#view-root .section-title'), /1 viewed/);
    assert.equal(await page.getAttribute('.review-file[data-rel="src/moved.js"] .viewed-box', 'aria-checked'), 'true');
    // A file that changes after it was viewed is to be viewed again.
    await page.evaluate(() => { const p = window.__E2E__.patches; p['src/moved.js'] = p['src/moved.js'].replace('last = 1', 'last = 2'); });
    const choose = async (name) => {
      await page.click('#review-more');
      await page.locator('.context-menu button', { hasText: name }).click();
    };
    await choose('Refresh');
    await page.click('.review-file[data-rel="src/moved.js"]');
    await shown('src/moved.js');
    await page.waitForFunction(() => /0 viewed/.test(document.querySelector('#view-root .section-title').textContent));
    // Spacing can be left out.
    await choose('Ignore Spacing');
    await page.getByText('Spacing ignored').waitFor();
    await page.waitForFunction(() => window.__E2E__.calls.some((c) => c.cmd === 'git_diff_range' && c.args.ignoreSpace));
    // One commit alone, and back.
    await page.locator('.review-commit', { hasText: 'Second feature' }).click();
    await page.getByText('Why it was done.').waitFor();
    assert.equal((await called(page, 'git_review')).at(-1).from ?? null, null);
    await page.click('[data-action="review-whole"]');
    await shown('src/moved.js');
    // Another starting point.
    await page.click('#compare-from');
    await page.fill('#palette-input', 'nowhere');
    await page.keyboard.press('Enter');
    await page.getByText('There is no branch, tag or commit called nowhere.').waitFor();
    await page.click('#compare-from');
    await page.locator('.palette-row .label', { hasText: /^feature/ }).click();
    await shown('note.txt');
    assert.equal((await called(page, 'git_review')).at(-1).from, 'feature');
    // A line leads to the file, and the review is still there after.
    await page.keyboard.press('j');
    await shown('src/moved.js');
    await page.locator('.diff-line.add .ln').first().click();
    await page.waitForFunction(() => window.__tinta.state.activeView === 'editor');
    await page.waitForFunction(() => document.querySelector('.tab-chip.active')?.textContent.includes('moved.js'));
    // Looking at a commit elsewhere does not lose the review.
    await runCommand(page, 'Show History');
    await page.click('[data-action="review-commit"]');
    await page.waitForSelector('.review-about');
    await runCommand(page, 'Review Branch');
    await shown('src/moved.js');
    assert.equal(await page.locator('.review-about').count(), 0);
    await page.keyboard.press('Escape');
    await page.waitForFunction(() => window.__tinta.state.activeView === 'editor');
  },

  async 'a very long diff is drawn in part'(open) {
    const page = await open(() => {
      const lines = Array.from({ length: 9000 }, (_, i) => `+line ${i}`);
      window.__E2E__.patches = { 'note.txt': `diff --git a/note.txt b/note.txt\n@@ -0,0 +1,9000 @@\n${lines.join('\n')}\n` };
    });
    await runCommand(page, 'Review Branch');
    await page.waitForSelector('[data-action="diff-show-all"]');
    assert.equal(await page.locator('.diff-view > *').count(), 1500);
    await page.click('[data-action="diff-show-all"]');
    await page.waitForFunction(() => document.querySelectorAll('.diff-view > *').length === 9001);
  },

  async 'a commit shows its message, and one or all of its files'(open) {
    const page = await open();
    await page.click('[data-action="show-history"]');
    await page.getByText('Why it was done.').waitFor();
    assert.equal(await page.locator('#view-root .file-header').count(), 1);
    await page.click('[data-click="history-file"]');
    await page.waitForFunction(() => document.querySelector('[data-click="history-file"]').getAttribute('aria-pressed') === 'true' && !document.querySelector('#view-root .file-header'));
    await page.click('[data-click="history-file"]');
    await page.waitForSelector('#view-root .file-header');
    await page.click('[data-action="review-commit"]');
    await page.waitForFunction(() => window.__tinta.state.activeView === 'review' && document.querySelector('.review-file'));
    // Who changed a line leads to that commit too.
    await page.keyboard.press('Escape');
    await runCommand(page, 'Blame Active File');
    assert.match(await page.innerText('button.blame-meta'), /Initial commit\s+Alice/);
    await page.click('button.blame-meta');
    await page.waitForFunction(() => document.querySelector('.compare-head h2.subject')?.textContent === 'Initial commit');
  },

  async 'browsing shares one tab until a file is kept'(open) {
    const page = await open(() => { for (const n of ['a', 'b', 'c', 'd']) window.__E2E__.files[`${n}.txt`] = `text ${n}`; });
    const tabs = () => page.locator('.tab-chip').evaluateAll((all) => all.map((t) => `${t.querySelector('.tab-name').textContent}${t.classList.contains('preview') ? '?' : ''}`));
    const row = (rel) => page.locator(`.tree-row[data-rel="${rel}"]`);
    const shown = (rel) => page.waitForFunction((r) => document.querySelector('.tab-chip.active')?.dataset.tabId && window.__tinta.state.groups.left.tabs.some((t) => t.rel === r && t.id === document.querySelector('.tab-chip.active').dataset.tabId), rel);
    const start = await tabs();
    await row('a.txt').click();
    await shown('a.txt');
    await row('b.txt').click();
    await shown('b.txt');
    assert.deepEqual(await tabs(), [...start, 'b.txt?']);
    // Typing keeps it, and so does a double-click in the list or on the tab.
    await page.click('.cm-content');
    await page.keyboard.type('x');
    assert.deepEqual(await tabs(), [...start, 'b.txt']);
    await row('c.txt').dblclick();
    await shown('c.txt');
    assert.deepEqual(await tabs(), [...start, 'b.txt', 'c.txt']);
    await row('d.txt').click();
    await shown('d.txt');
    await page.locator('.tab-chip.active .tab-name').dblclick();
    await row('a.txt').click();
    await shown('a.txt');
    assert.deepEqual(await tabs(), [...start, 'b.txt', 'c.txt', 'd.txt', 'a.txt?']);
    // Going back returns to a file whose tab was reused.
    await page.locator('.tree-row[data-rel="note.txt"]').click();
    await shown('note.txt');
    await runCommand(page, 'Go Back');
    await shown('a.txt');
  },

  async 'the file list starts closed, remembers, and names its folder'(open) {
    const page = await open(() => { window.__E2E__.files['docs/deep/one.md'] = '# one'; window.__E2E__.session = { openFiles: [], activeFile: null, expandedFolders: [] }; });
    const rows = () => page.locator('.tree-row').evaluateAll((all) => all.map((r) => r.dataset.rel));
    assert.ok(!(await rows()).some((rel) => rel.includes('/')), `folders start closed: ${await rows()}`);
    await page.click('.tree-row[data-rel="docs"]');
    await page.waitForSelector('.tree-row[data-rel="docs/deep"]');
    await page.waitForFunction(() => window.__E2E__.calls.some((c) => c.cmd === 'save_state' && c.args.state.expandedFolders.includes('docs')));
    // Opening a file from elsewhere shows where it is.
    await page.evaluate(() => window.__tinta.openFile('docs/deep/one.md'));
    await page.waitForSelector('.tree-row.selected[data-rel="docs/deep/one.md"]');
    await page.click('[data-action="files-more"]');
    await page.getByRole('menuitem', { name: 'Collapse All Folders' }).click();
    await page.waitForFunction(() => ![...document.querySelectorAll('.tree-row')].some((r) => r.dataset.rel.includes('/')));
    assert.equal(await page.getAttribute('#open-folder-name', 'title'), '/ws');
    // A long path loses its middle, never its end.
    const placeOf = (platform, root) => page.evaluate(([p, r]) => {
      const { state, handleAction } = window.__tinta;
      const before = [state.platform, state.root, state.home];
      Object.assign(state, { platform: p, root: r, home: '/Users/someone' });
      handleAction('sidebar-tab', { dataset: { tab: 'files' } });
      [state.platform, state.root, state.home] = before;
      return document.querySelector('.folder-name .dir').textContent;
    }, [platform, root]);
    assert.match(await placeOf('macos', '/Users/someone/Work/clients/a rather long name/projects/editor'), /^~\/….*\/projects$/);
    assert.match(await placeOf('windows', 'C:\\Users\\someone\\Work\\clients\\a rather long name\\projects\\editor'), /^C:\\….*\\projects$/);
    await page.click('#open-folder-name');
    await page.locator('.context-menu button', { hasText: 'Copy Path' }).waitFor();
    await page.locator('.context-menu button', { hasText: 'Reveal in' }).click();
    await waitCall(page, 'reveal_in_file_manager');
    assert.deepEqual((await called(page, 'reveal_in_file_manager'))[0], { root: '/ws', rel: '' });
  },

  async 'search takes the selection, stays current, and is stepped through'(open) {
    const page = await open(() => { window.__E2E__.files['z.txt'] = 'needle last'; });
    await page.evaluate(() => window.__tinta.openFile('note.txt'));
    await page.locator('.cm-line', { hasText: 'needle' }).first().dblclick({ position: { x: 8, y: 6 } });
    await page.keyboard.press(`${MOD}+Shift+f`);
    assert.equal(await page.inputValue('#search-query'), 'needle');
    await page.waitForSelector('.search-hit');
    const hits = await page.locator('.search-hit').count();
    // Asked for again from the search box, what was typed there stays.
    await page.fill('#search-query', 'needl');
    await page.keyboard.press(`${MOD}+Shift+f`);
    assert.equal(await page.inputValue('#search-query'), 'needl');
    await page.waitForFunction(() => document.querySelector('.search-hit mark')?.textContent === 'needl');
    await page.keyboard.press('F4');
    await page.waitForSelector('.search-hit.selected[data-index="0"]');
    await page.keyboard.press('F4');
    await page.waitForSelector('.search-hit.selected[data-index="1"]');
    await page.keyboard.press('Shift+F4');
    await page.keyboard.press('Shift+F4');
    await page.waitForSelector(`.search-hit.selected[data-index="${hits - 1}"]`);
    // Saving a file without the match takes it off the list.
    await page.evaluate(() => window.__tinta.openFile('z.txt'));
    await page.waitForFunction(() => document.querySelector('.cm-content').textContent.includes('needle last'));
    await page.click('.cm-content');
    await page.keyboard.press(`${MOD}+a`);
    await page.keyboard.type('nothing');
    await page.keyboard.press(`${MOD}+s`);
    await page.waitForFunction((n) => document.querySelectorAll('.search-hit').length === n - 1, hits);
  },

  async 'replace all says what will change, and can leave files out'(open) {
    const page = await open(() => { window.__E2E__.files['z.txt'] = 'needle needle'; });
    await page.keyboard.press(`${MOD}+Shift+f`);
    await page.fill('#search-query', 'needle');
    await page.waitForSelector('.search-hit');
    await page.click('[data-action="search-more"]');
    await page.fill('#search-replace', 'pin');
    await page.click('[data-action="replace-all"]');
    await page.waitForSelector('.replace-files');
    const text = () => page.innerText('.modal-card p');
    const all = await text();
    assert.match(all, /^Replace \d+ matches of “needle” in \d+ files with “pin”\?$/);
    await page.locator('.replace-files input[data-replace-rel="z.txt"]').uncheck();
    assert.notEqual(await text(), all);
    await button(page, 'Replace All').click();
    await waitCall(page, 'workspace_replace');
    assert.deepEqual((await called(page, 'workspace_replace'))[0].options.skip, ['z.txt']);
  },

  async 'sidebar discards a Replace All count when the query changes'(open) {
    const page = await open();
    await page.keyboard.press(`${MOD}+Shift+f`);
    await page.fill('#search-query', 'alpha');
    await page.waitForSelector('.search-hit');
    await page.click('[data-action="search-more"]');
    await page.fill('#search-replace', 'beta');
    await page.evaluate(() => { window.__E2E__.heldSearch = true; });
    await page.click('[data-action="replace-all"]');
    await page.waitForFunction(() => !!window.__E2E__.finishSearch);
    await page.fill('#search-query', 'needle');
    await page.evaluate(() => window.__E2E__.finishSearch({ hits: [{ rel: 'note.txt' }] }));
    await page.waitForFunction(() => document.querySelector('.search-hit mark')?.textContent === 'needle');
    assert.equal(await page.locator('.replace-files').count(), 0);
    assert.equal((await called(page, 'workspace_replace')).length, 0);
  },

  async 'sidebar retires single replacements immediately when editing search fields'(open) {
    const page = await open();
    await page.keyboard.press(`${MOD}+Shift+f`);
    await page.fill('#search-query', 'alpha');
    await page.waitForSelector('.search-hit');
    await page.click('[data-action="search-more"]');
    await page.fill('#search-replace', 'beta');
    await page.waitForSelector('.hit-replace', { state: 'attached' });
    const stale = await page.evaluate(() => {
      const input = document.querySelector('#search-query');
      input.value = 'needle';
      input.dispatchEvent(new Event('input', { bubbles: true }));
      return !!document.querySelector('.hit-replace');
    });
    assert.equal(stale, false);
    await page.waitForFunction(() => document.querySelector('.search-hit mark')?.textContent === 'needle');
    assert.equal((await called(page, 'write_text_file')).length, 0);
  },

  async 'sidebar keeps the match clear of the replace button after resizing'(open) {
    const page = await open(() => { window.__E2E__.files['note.txt'] = 'prefix '.repeat(12) + 'wordhere suffix'; });
    await page.setViewportSize({ width: 900, height: 560 });
    await page.keyboard.press(`${MOD}+Shift+f`);
    await page.fill('#search-query', 'wordhere');
    await page.waitForSelector('.search-hit');
    await page.click('[data-action="search-more"]');
    await page.fill('#search-replace', 'beta');
    const grip = await page.locator('#sidebar-grip').boundingBox();
    await page.mouse.move(grip.x + grip.width / 2, 160);
    await page.mouse.down();
    await page.mouse.move(180, 160);
    await page.mouse.up();
    await page.hover('.search-hit');
    await page.waitForSelector('.hit-replace');
    assert.ok(await page.locator('.search-hit').evaluate((row) => {
      const mark = row.querySelector('mark').getBoundingClientRect();
      const replace = row.querySelector('.hit-replace').getBoundingClientRect();
      return mark.left >= row.getBoundingClientRect().left && mark.right <= replace.left;
    }));
  },

  async 'sidebar Problems shortcut focuses diagnostics and counts each severity'(open) {
    const page = await open(() => {
      const event = window.__E2E__.lspEvents[0];
      event.diagnostics = ['hint', 'info'].map((severity) => ({ ...event.diagnostics[0], severity }));
    });
    await page.waitForFunction(() => window.__tinta.state.diagnostics.get('note.txt')?.length === 2);
    await page.click('.cm-content');
    await page.keyboard.press(`${MOD}+Shift+m`);
    await page.waitForSelector('.problem-row:focus');
    assert.match(await page.innerText('.search-summary'), /1 info message, 1 hint in 1 file/);
    await page.keyboard.press('ArrowDown');
    assert.ok(await page.locator('.problem-row').last().evaluate((row) => row === document.activeElement));
  },

  async 'sidebar tree exposes full paths and Left on a root file stays put'(open) {
    const name = 'long-file-name-'.repeat(4) + 'example.rs';
    const page = await open((rel) => { window.__E2E__.files[rel] = 'fn main() {}'; }, name);
    await page.keyboard.press(`${MOD}+Shift+e`);
    await page.keyboard.press('End');
    assert.equal(await page.getAttribute('#tree-selected', 'title'), name);
    const label = page.locator('#tree-selected .tree-name');
    assert.equal(await label.textContent(), name);
    assert.ok(await label.evaluate((el) => {
      const tail = el.lastElementChild;
      return el.firstElementChild.scrollWidth > el.firstElementChild.clientWidth &&
        tail.textContent.endsWith('.rs') && tail.getBoundingClientRect().right <= el.getBoundingClientRect().right + 1;
    }));
    await page.keyboard.press('ArrowLeft');
    assert.equal(await page.getAttribute('#tree-selected', 'data-rel'), name);
  },

  async 'saving asks for a place, starting in the current folder'(open) {
    const page = await open((mac) => {
      if (!mac) window.__E2E__.platform = 'linux'; // for the paths; Windows has its own test
      window.__E2E__.saveTo = '/ws/src/kept.txt';
      window.__E2E__.files['src/kept.txt'] = 'older';
    }, process.platform === 'darwin');
    await page.keyboard.press(`${MOD}+n`);
    await page.waitForFunction(() => document.querySelector('.tab-chip.active')?.dataset.tabId && window.__tinta.state.groups.left.tabs.some((t) => t.note));
    await page.click('.cm-content');
    await page.keyboard.type('an idea');
    await page.keyboard.press(`${MOD}+s`);
    // The window has asked about replacing already.
    await waitDisk(page, 'src/kept.txt', 'an idea');
    const [first] = await called(page, 'pick_save_path');
    assert.equal(first.dir, '/ws');
    assert.ok(!first.name.includes('.'), 'the ending is up to what is typed');
    await page.waitForFunction(() => document.querySelector('.tab-chip.active')?.textContent.includes('kept.txt'));
    await page.waitForSelector('.tree-row.selected[data-rel="src/kept.txt"]');
    // Save As starts beside the file, and cancelling changes nothing.
    await page.evaluate(() => { window.__E2E__.saveTo = null; });
    await page.keyboard.press(`${MOD}+Shift+s`);
    await page.waitForFunction(() => window.__E2E__.calls.filter((c) => c.cmd === 'pick_save_path').length === 2);
    const second = (await called(page, 'pick_save_path'))[1];
    assert.deepEqual([second.dir, second.name], ['/ws/src', 'kept.txt']);
    assert.equal(await page.locator('#prompt-input').count(), 0);
    // Outside the folder a copy is written, and the tab stays what it was.
    await page.evaluate(() => { window.__E2E__.saveTo = '/other/place/copy.txt'; });
    await page.keyboard.press(`${MOD}+Shift+s`);
    await page.getByText('Saved a copy to /other/place/copy.txt').waitFor();
    const last = (await called(page, 'write_text_file')).at(-1);
    assert.deepEqual([last.root, last.rel, last.text], ['/other/place', 'copy.txt', 'an idea']);
    assert.match(await page.textContent('.tab-chip.active'), /kept\.txt/);
    // A note named without an ending is plain text, and then it is Tinta that asks about replacing.
    await page.evaluate(() => { window.__E2E__.saveTo = '/ws/src/kept'; });
    await page.keyboard.press(`${MOD}+n`);
    await page.waitForFunction(() => window.__tinta.state.groups.left.tabs.some((t) => t.note));
    await page.click('.cm-content');
    await page.keyboard.type('other');
    await page.keyboard.press(`${MOD}+s`);
    await button(page, 'Replace').click();
    await waitDisk(page, 'src/kept.txt', 'other');
  },

  async 'Git UI keeps unfinished line comments when Reply is pressed'(open) {
    const page = await open(withPull);
    await openPull(page);
    await page.click('.review-file[data-rel="note.txt"]');
    await page.click('.comment-ln[data-side="LEFT"][data-line="2"]');
    await page.fill('#pull-writing', 'Keep this comment');
    await page.click('[data-action="pull-reply"][data-id="T1"]');
    await page.waitForSelector('#pull-writing:focus');
    assert.equal(await page.inputValue('#pull-writing'), 'Keep this comment');
    await page.waitForFunction(() => window.__E2E__.pullDrafts?.[7]?.writing?.text === 'Keep this comment');
    await page.click('[data-action="pull-add"]');
    await page.click('[data-action="pull-reply"][data-id="T1"]');
    await page.fill('#pull-writing', 'Keep this reply');
    await page.click('.comment-ln[data-side="RIGHT"][data-line="3"]');
    assert.equal(await page.inputValue('.pull-thread #pull-writing'), 'Keep this reply');
  },

  async 'Git UI keeps a reply added while a review is being sent'(open) {
    const page = await open(withPull);
    await openPull(page);
    await page.click('.review-file[data-rel="note.txt"]');
    await page.evaluate(() => {
      const api = window.__TAURI_INTERNALS__;
      const invoke = api.invoke;
      api.invoke = async (cmd, args) => {
        const result = await invoke(cmd, args);
        if (cmd === 'pull_send_review') await new Promise((done) => { window.finishSend = done; });
        return result;
      };
    });
    await page.click('#pull-finish');
    await page.fill('#pull-note', 'Ready to send');
    await button(page, 'Send Review').click();
    await page.waitForFunction(() => !!window.finishSend);
    await page.click('[data-action="pull-reply"][data-id="T1"]');
    await page.fill('#pull-writing', 'For the next review');
    await page.click('[data-action="pull-add"]');
    await page.evaluate(() => window.finishSend());
    await page.waitForFunction(() => !window.__tinta.state.review.sending && window.__E2E__.pullDrafts?.[7]?.note === '');
    assert.deepEqual((await called(page, 'pull_send_review'))[0].replies, []);
    assert.equal(await page.evaluate(() => window.__E2E__.pullDrafts[7].replies[0].body), 'For the next review');
    await page.locator('.unsent', { hasText: 'For the next review' }).waitFor();
  },

  async 'Git UI shows conflict paths and the cursor on a long branch'(open) {
    const page = await open(() => {
      window.__E2E__.session = { sidebarW: 180 };
      window.__E2E__.operation = 'merge';
      window.__E2E__.conflicts = ['a', 'b', 'c'].map((dir) => ({ rel: `src/${dir}/index.ts`, status: 'UU', conflicted: true }));
    });
    await page.setViewportSize({ width: 900, height: 560 });
    await page.click('.side-tab[data-tab="scm"]');
    await page.evaluate(async () => {
      window.__E2E__.status = { ...window.__tinta.state.git, branch: 'feature/' + 'really-long-'.repeat(14) };
      await window.__tinta.refreshGit();
    });
    await page.waitForSelector('.change-row.conflict');
    assert.equal(await page.locator('.change-row.conflict').count(), 3);
    assert.ok(await page.locator('.change-row.conflict').evaluateAll((rows) => rows.every((row) => {
      const path = row.querySelector('.rel').getBoundingClientRect();
      const actions = row.querySelector('.row-actions').getBoundingClientRect();
      return path.width > 100 && path.bottom <= actions.top && actions.right <= row.getBoundingClientRect().right;
    })));
    await page.waitForSelector('.status-branch:has-text("really-long")');
    assert.ok(await page.locator('#statusbar').evaluate((el) => el.scrollWidth <= el.clientWidth));
  },

  async 'Git UI reserves space for the diff below long commit details'(open) {
    const page = await open(() => { window.__E2E__.commits[0].subject = 'A long commit title '.repeat(50); });
    await page.setViewportSize({ width: 900, height: 560 });
    await page.click('[data-action="show-history"]');
    await page.waitForSelector('.diff-pair');
    assert.ok((await page.locator('.git-detail-scroll').boundingBox()).height > 140);
    assert.ok(await page.locator('.commit-head').evaluate((el) => el.scrollHeight > el.clientHeight && getComputedStyle(el).overflowY === 'auto'));
  },

  async 'Git UI makes room for review controls with a wide sidebar'(open) {
    const page = await open(withPull);
    await page.setViewportSize({ width: 900, height: 560 });
    await openPull(page);
    await page.evaluate(() => document.documentElement.style.setProperty('--sidebar-w', '520px'));
    await page.click('.review-file[data-rel="note.txt"]');
    await page.waitForSelector('.diff-pair');
    assert.ok((await page.locator('.git-detail-scroll').boundingBox()).width >= 370);
    assert.ok(await page.locator('.review-head').evaluate((el) => el.scrollWidth <= el.clientWidth && el.querySelector('h2').clientWidth > 40));
    await page.click('#review-viewed');
    await page.waitForSelector('.review-file[data-rel="note.txt"] [aria-checked="true"]');
  },

  async 'a pull request is read, commented on and reviewed'(open) {
    const page = await open(withPull);
    await openPull(page);
    // The first page: what it is about, checks, and what was said.
    const talk = await page.textContent('.pull-page');
    for (const words of ['Why it matters.', 'Picture: shot', 'have a look', 'asked for changes', 'Not yet', '1 failed', 'Is this right?']) assert.ok(talk.includes(words), `${words} in: ${talk}`);
    assert.equal(await page.locator('.pull-page img').count(), 0, 'nothing is fetched from elsewhere');
    assert.equal(await page.textContent('.review-file[data-rel="note.txt"] .pull-count'), '1');
    const fetched = (await called(page, 'pull_fetch'))[0];
    assert.deepEqual([fetched.base, fetched.head], ['b'.repeat(40), 'a'.repeat(40)]);
    const read = (await called(page, 'git_review')).at(-1);
    assert.deepEqual([read.from, read.to], ['b'.repeat(40), 'a'.repeat(40)]);

    // A comment stands below its line, on either layout.
    await page.click('.review-file[data-rel="note.txt"]');
    for (const name of ['Side by Side', 'Unified']) {
      await page.click('#review-more');
      await page.locator('.context-menu button', { hasText: name }).click();
      await page.waitForSelector('.diff-view .pull-thread[data-thread="T1"]');
      assert.match(await page.evaluate(() => document.querySelector('.pull-thread[data-thread="T1"]').closest('.pull-note').previousElementSibling.textContent), /TWO/);
    }
    // A new one on several lines: press one, then another with Shift.
    await page.click('.comment-ln[data-side="LEFT"][data-line="2"]');
    await page.waitForSelector('#pull-writing:focus');
    await page.keyboard.type('Two li');
    await page.click('.comment-ln[data-side="RIGHT"][data-line="3"]', { modifiers: ['Shift'] });
    await page.locator('.pull-writing .note', { hasText: 'Lines 2–3' }).waitFor();
    assert.equal(await page.inputValue('#pull-writing'), 'Two li', 'what was typed stays');
    await page.keyboard.type('nes');
    await page.keyboard.press(`${MOD}+Enter`);
    await page.locator('.unsent', { hasText: 'Two lines' }).waitFor();
    // Dragging over the numbers does the same.
    const [from, to] = await Promise.all([4, 5].map((n) => page.locator(`.comment-ln[data-side="RIGHT"][data-line="${n}"]`).boundingBox()));
    await page.mouse.move(from.x + 10, from.y + 8);
    await page.mouse.down();
    await page.mouse.move(to.x + 10, to.y + 8, { steps: 3 });
    await page.mouse.up();
    await page.locator('.pull-writing .note', { hasText: 'Lines 4–5' }).waitFor();
    await page.keyboard.press('Escape');
    assert.equal(await page.locator('.pull-writing').count(), 0, 'an empty box goes away');
    // A reply, changed and deleted, and back again.
    await page.click('[data-action="pull-reply"][data-id="T1"]');
    await page.keyboard.type('Yes');
    await page.click('[data-action="pull-add"]');
    await page.click('.pull-thread [data-action="pull-edit"]');
    await page.fill('#pull-writing', 'Yes, it is');
    await page.click('[data-action="pull-add"]');
    await page.click('.pull-thread [data-action="pull-delete"]');
    await page.waitForFunction(() => !document.querySelector('.pull-thread .unsent'));
    await page.click('.toast button:has-text("Undo")');
    await page.locator('.pull-thread .unsent', { hasText: 'Yes, it is' }).waitFor();
    // Nothing has been sent, and everything is kept.
    assert.equal((await called(page, 'pull_send_review')).length, 0);
    assert.deepEqual(await page.evaluate(() => { const d = window.__E2E__.pullDrafts[7]; return [d.comments.length, d.replies.length]; }), [1, 1]);

    await page.click('#pull-finish');
    await page.waitForSelector('#pull-note');
    await page.check('[data-pull-event="REQUEST_CHANGES"]');
    await page.fill('#pull-note', 'Nearly there');
    await page.keyboard.press(`${MOD}+Enter`);
    await page.locator('.toast', { hasText: 'Changes requested' }).waitFor();
    const [sent] = await called(page, 'pull_send_review');
    assert.deepEqual([sent.event, sent.body, sent.head, sent.anyway], ['REQUEST_CHANGES', 'Nearly there', 'a'.repeat(40), false]);
    assert.deepEqual(sent.comments, [{ path: 'note.txt', side: 'RIGHT', line: 3, startLine: 2, startSide: 'LEFT', body: 'Two lines' }]);
    assert.deepEqual(sent.replies, [{ thread: 'T1', body: 'Yes, it is' }]);
    await page.waitForFunction(() => !document.querySelector('.unsent') && window.__E2E__.pullDrafts[7] === null);
  },

  async 'a review outlives new commits and lost connections'(open) {
    const page = await open(withPull);
    await openPull(page);
    await page.click('.review-file[data-rel="note.txt"]');
    for (const [line, text] of [[3, 'About extra'], [2, 'About TWO']]) {
      await page.click(`.comment-ln[data-side="RIGHT"][data-line="${line}"]`);
      await page.keyboard.type(text);
      await page.keyboard.press(`${MOD}+Enter`);
      await page.locator('.unsent', { hasText: text }).waitFor();
    }
    const finish = async () => {
      await page.click('#pull-finish:not([disabled])');
      await page.waitForSelector('#pull-note');
      await button(page, 'Send Review').click();
    };
    await page.evaluate(() => { window.__E2E__.pullFails = true; });
    await finish();
    await page.locator('.toast', { hasText: 'Your comments are kept' }).waitFor();
    assert.equal(await page.locator('.unsent').count(), 2);
    // Meanwhile the author changed one line and moved the other.
    await page.evaluate(() => {
      const E2E = window.__E2E__;
      E2E.pullFails = false;
      E2E.pullMoves = () => {
        E2E.pulls[7].headRefOid = 'c'.repeat(40);
        E2E.patches['note.txt'] = '--- a/note.txt\n+++ b/note.txt\n@@ -1,4 +1,6 @@\n one\n-two\n+Two\n+new\n+extra\n three\n four\n';
      };
    });
    await finish();
    await button(page, 'Show New Changes').click();
    await page.getByText('This line has changed since').waitFor();
    await page.waitForFunction(() => [...document.querySelectorAll('.diff-view .pull-note')].some((n) => n.textContent.includes('About extra') && n.previousElementSibling.textContent.includes('extra')));
    await finish();
    await page.locator('.toast', { hasText: 'Review sent' }).waitFor();
    const sent = (await called(page, 'pull_send_review')).at(-1);
    assert.equal(sent.head, 'c'.repeat(40));
    assert.deepEqual(sent.comments.map((c) => [c.line, c.body]), [[4, 'About extra']]);
    assert.match(sent.body, /About TWO/);
  },

  async 'a pull request is merged, and one is only commented on by its author'(open) {
    const page = await open(withPull);
    await page.evaluate(() => { window.__E2E__.pulls[7].viewerDidAuthor = true; });
    await runCommand(page, 'Review Pull Request…');
    await page.locator('.palette-row', { hasText: 'Add a <discount>' }).waitFor();
    await page.fill('#palette-input', 'https://github.com/team/app/pull/7/files');
    await page.locator('.palette-row', { hasText: 'Open #7' }).waitFor();
    await page.keyboard.press('Enter');
    await page.waitForSelector('#pull-finish');
    // From the keyboard: on to the first file, and a comment on its first change.
    await page.waitForSelector('.review-file');
    await page.keyboard.press('j');
    await page.waitForSelector('.comment-ln');
    await page.keyboard.press('c');
    await page.waitForSelector('#pull-writing:focus');
    await page.keyboard.press('Escape');
    await page.keyboard.press('k');
    await page.waitForSelector('.pull-page');
    await page.click('#pull-finish');
    await page.waitForSelector('#pull-note');
    assert.equal(await page.locator('[data-pull-event]').count(), 0);
    await button(page, 'Send Review').click();
    await page.locator('#pull-problem', { hasText: 'Write a note first' }).waitFor();
    await page.keyboard.press('Escape');
    await page.click('#pull-merge');
    await page.getByText('Some checks have failed').waitFor();
    await button(page, 'Squash and Merge').click();
    await page.locator('.pull-state', { hasText: 'Merged' }).waitFor();
    const [merged] = await called(page, 'pull_merge');
    assert.deepEqual([merged.method, merged.head], ['SQUASH', 'a'.repeat(40)]);
    assert.equal(await page.locator('#pull-merge').count(), 0);
  },

  async 'pull requests stay out of the way without GitHub'(open) {
    const page = await open();
    await page.click('[data-action="sidebar-tab"][data-tab="scm"]');
    await page.waitForFunction(() => window.__E2E__.calls.some((c) => c.cmd === 'pull_place'));
    assert.equal(await page.locator('.pulls-title').count(), 0);
    const other = await open(() => { window.__E2E__.pullProblem = { kind: 'signed-out', message: 'You are not signed in to github.com.' }; });
    await other.click('[data-action="sidebar-tab"][data-tab="scm"]');
    await other.locator('.pulls-hint', { hasText: 'gh auth login' }).waitFor();
    await other.evaluate(() => { delete window.__E2E__.pullProblem; window.__E2E__.pulls = {}; });
    await other.click('.pulls-hint [data-action="pulls-refresh"]');
    await other.getByText('No open pull requests').waitFor();
  },

  async 'saving asks for a place on Windows too'(open) {
    const page = await open(() => { Object.assign(window.__E2E__, { platform: 'windows', root: 'C:\\Users\\sam\\ledger', saveTo: 'C:\\Users\\sam\\ledger\\src\\kept.txt' }); });
    await runCommand(page, 'Save As…');
    await page.waitForSelector('.tree-row.selected[data-rel="src/kept.txt"]');
    await page.evaluate(() => { window.__E2E__.saveTo = 'D:\\copy.txt'; });
    await runCommand(page, 'Save As…');
    await page.getByText('Saved a copy to D:\\copy.txt').waitFor();
    const asked = await called(page, 'pick_save_path');
    assert.deepEqual(asked.map((a) => [a.dir, a.name]), [['C:\\Users\\sam\\ledger', 'note.txt'], ['C:\\Users\\sam\\ledger\\src', 'kept.txt']]);
    const last = (await called(page, 'write_text_file')).at(-1);
    assert.deepEqual([last.root, last.rel], ['D:\\', 'copy.txt']);
  },

  async 'the theme can go along with the system'(open) {
    const page = await open();
    await page.emulateMedia({ colorScheme: 'light' });
    const theme = (want) => page.waitForFunction((t) => document.documentElement.dataset.theme === t, want);
    await runCommand(page, 'Settings…');
    await page.selectOption('[data-setting="theme"]', 'system');
    await theme('light');
    await page.emulateMedia({ colorScheme: 'dark' });
    await theme('dark');
    await page.selectOption('[data-setting="theme"]', 'light');
    await theme('light');
    await page.emulateMedia({ colorScheme: 'light' });
    await page.emulateMedia({ colorScheme: 'dark' });
    await theme('light');
  },

  async 'history works from the keyboard'(open) {
    const page = await open();
    await page.click('.topbar [data-action="show-history"]');
    await page.focus('.commit-row');
    await page.keyboard.press('ArrowDown');
    await page.keyboard.press('Enter');
    await page.waitForFunction(() => document.querySelector('.commit-row.selected .subject')?.textContent.includes('Second'));
    assert.ok(await page.evaluate(() => document.activeElement.classList.contains('commit-row')));
    await page.keyboard.press('Escape');
    await page.waitForFunction(() => window.__tinta.state.activeView === 'editor');
  },

  async 'the shown tab is always in view'(open) {
    const page = await open(() => { for (let i = 0; i < 20; i++) window.__E2E__.files[`file-${i}.txt`] = 'x'; });
    for (let i = 0; i < 20; i++) await page.evaluate((n) => window.__tinta.openFile(`file-${n}.txt`), i);
    const inView = () => page.evaluate(() => {
      const strip = document.querySelector('.tab-strip').getBoundingClientRect();
      const tab = document.querySelector('.tab-chip.active').getBoundingClientRect();
      return tab.left >= strip.left - 1 && tab.right <= strip.right + 1;
    });
    assert.ok(await inView());
    await page.keyboard.press(`${MOD}+1`);
    assert.ok(await inView());
  },

  async 'find next works from the editor while the find bar is open'(open) {
    const NEXT = process.platform === 'darwin' ? 'Meta+g' : 'F3';
    const page = await open(() => { window.__E2E__.files['note.txt'] = 'aa\nbb\naa\nbb\naa\n'; });
    await page.click('.cm-content');
    await page.keyboard.press(`${MOD}+f`);
    await page.keyboard.type('bb');
    await page.keyboard.press(`${NEXT}`);
    await page.keyboard.press(`${NEXT}`);
    await page.waitForFunction(() => document.getElementById('status-cursor').textContent.startsWith('Ln 4'));
    await page.keyboard.press(`Shift+F3`);
    await page.waitForFunction(() => document.getElementById('status-cursor').textContent.startsWith('Ln 2'));
    await page.keyboard.press('Escape');
    await page.keyboard.press('Control+g');
    await page.waitForSelector('#prompt-input');
  },

  async 'a link out of the folder is only saved after asking, and long lists say so'(open) {
    const page = await open(() => { window.__E2E__.outsideLinks = ['note.txt']; window.__E2E__.treeTruncated = true; });
    assert.match(await page.textContent('.tree-truncated'), /First \d+ files only/);
    await typeAtEnd(page, 'x');
    await page.keyboard.press(`${MOD}+s`);
    await button(page, 'Save').click();
    await page.waitForFunction(() => window.__E2E__.files['note.txt'].endsWith('x'));
  },

  async 'math and code in Markdown keep their meaning'(open) {
    const page = await open(() => {
      window.__E2E__.files['README.md'] = 'If $a < b \\& c_1 > c_2$ then **yes**.\n\n$$\n\\frac{1}{2}\n$$\n\nIt costs $5 and then $10.\n\n`$x$`\n\n```js\nconst answer = 42;\n```\n';
    });
    assert.equal(await page.evaluate(() => performance.getEntriesByType('resource').filter((r) => /katex|mermaid/.test(r.name)).length), 0, 'loaded only when needed');
    await page.click('.tree-row[data-rel="README.md"]');
    await page.waitForFunction(() => document.querySelector('.cm-line span[class]')?.closest('.cm-content').textContent.includes('answer'));
    await runCommand(page, 'Show Source and Preview');
    await page.waitForSelector('.preview-pane .katex-display');
    const seen = await page.evaluate(() => {
      const pane = document.querySelector('.preview-pane');
      return {
        tex: [...pane.querySelectorAll('annotation')].map((a) => a.textContent),
        errors: pane.querySelectorAll('.katex-error').length,
        prices: pane.textContent.includes('It costs $5 and then $10.'),
        code: pane.querySelector('p > code')?.textContent,
      };
    });
    assert.deepEqual(seen, { tex: ['a < b \\& c_1 > c_2', '\\frac{1}{2}'], errors: 0, prices: true, code: '$x$' });
  },

  async 'typing does not draw diagrams or read pictures again'(open) {
    const page = await open(() => { window.__E2E__.files['README.md'] = '![x](img.png)\n\n```mermaid\ngraph TD; A-->B;\n```\n'; });
    await page.click('.tree-row[data-rel="README.md"]');
    await page.click('[data-action="tab-view"][data-view="split"]');
    await page.waitForSelector('.preview-pane .mermaid-card svg');
    await page.evaluate(() => {
      window.gaps = 0;
      new MutationObserver(() => { if (!document.querySelector('.preview-pane .mermaid-card svg')) window.gaps++; }).observe(document.querySelector('.preview-pane'), { childList: true, subtree: true });
    });
    await typeAtEnd(page, 'more text');
    await page.waitForFunction(() => document.querySelector('.preview-pane').textContent.includes('more text'));
    assert.equal(await page.evaluate(() => window.gaps), 0);
    assert.ok((await called(page, 'read_media')).length <= 2);
  },

  async 'quick open prefers file names and recent files, and goes to a line'(open) {
    const page = await open(() => {
      window.__E2E__.files['main/zebra/notes.txt'] = 'x';
      window.__E2E__.files['src/main_helpers.rs'] = 'a\nb\nc\nd\n';
    });
    await page.evaluate(() => window.__tinta.openFile('src/main_helpers.rs'));
    await page.evaluate(() => window.__tinta.openFile('note.txt'));
    await page.keyboard.press(`${MOD}+p`);
    const first = () => page.textContent('.palette-row .label');
    assert.match(await first(), /main_helpers/);
    await page.fill('#palette-input', 'main');
    assert.match(await first(), /src\/main/);
    await page.fill('#palette-input', 'main_h:3:1');
    await page.keyboard.press('Enter');
    await page.waitForFunction(() => document.getElementById('status-cursor').textContent.startsWith('Ln 3'));
    assert.equal(await page.evaluate(() => document.getElementById('tree-selected').dataset.rel), 'src/main_helpers.rs');
  },

  async 'back and forward return to where the cursor was'(open) {
    const page = await open(() => {
      window.__E2E__.files['note.txt'] = Array.from({ length: 80 }, (_, i) => `line ${i + 1}`).join('\n');
    });
    const back = process.platform === 'darwin' ? 'Control+-' : 'Alt+ArrowLeft';
    const forward = process.platform === 'darwin' ? 'Control+Shift+-' : 'Alt+ArrowRight';
    const at = (rel, line) => page.waitForFunction(([r, n]) => {
      const { left } = window.__tinta.state.groups;
      return left.tabs.find((t) => t.id === left.activeId)?.rel === r && document.getElementById('status-cursor').textContent.startsWith(`Ln ${n},`);
    }, [rel, line]);
    const goTo = async (line) => {
      await page.keyboard.press('Control+g');
      await page.fill('#prompt-input', String(line));
      await page.keyboard.press('Enter');
      await at('note.txt', line);
    };
    await page.click('.cm-content');
    await goTo(40);
    await goTo(70);
    await page.click('.tree-row[data-rel="README.md"]');
    await at('README.md', 1);
    await page.keyboard.press(back);
    await at('note.txt', 70);
    await page.keyboard.press(back);
    await at('note.txt', 40);
    // Text added above moves the places below it.
    await page.keyboard.press(DOC_START);
    await page.keyboard.type('new\n');
    await page.keyboard.press(forward);
    await at('note.txt', 71);
    await page.keyboard.press(forward);
    await at('README.md', 1);
    // A file closed since then opens again.
    await page.click('.tree-row[data-rel="note.txt"]');
    await at('note.txt', 71);
    await page.locator('.tab-chip', { hasText: 'README.md' }).click({ button: 'middle' });
    await runCommand(page, 'Go Back');
    await at('README.md', 1);
    await runCommand(page, 'Go Forward');
    await at('note.txt', 71);
  },

  async 'picking a completion adds the import it needs'(open) {
    const page = await open(() => {
      const base = { kindLabel: 'fn', isSnippet: false, filterText: null, sortText: null, editRange: null, documentation: null, deprecated: false, preselect: false };
      const add = [{ range: { start: { line: 0, character: 0 }, end: { line: 0, character: 0 } }, newText: 'use sums::total;\n' }];
      window.__E2E__.completions = [
        { ...base, label: 'zed_total', insertText: 'zed_total', additionalEdits: add },
        { ...base, label: 'yak_total', insertText: 'yak_total' },
      ];
      window.__E2E__.resolved = [null, { ...base, label: 'yak_total', insertText: 'yak_total', additionalEdits: add }];
    });
    await page.click('.tree-row[data-rel="src/main.rs"]');
    await page.waitForFunction(() => window.__tinta.state.lspOpen.has('src/main.rs'));
    const before = await disk(page, 'src/main.rs');
    for (const word of ['zed', 'yak']) {
      await typeAtEnd(page, word);
      await page.waitForFunction((w) => document.querySelector('.cm-tooltip-autocomplete [aria-selected]')?.textContent.includes(`${w}_total`), word);
      await page.waitForTimeout(100); // the list ignores Enter right after it opens
      await page.keyboard.press('Enter');
      await page.waitForFunction(([r, t]) => window.__tinta.state.groups.left.tabs.find((x) => x.rel === r).text === t, ['src/main.rs', `use sums::total;\n${before}${word}_total`]);
      await page.keyboard.press(`${MOD}+z`);
      
      while ((await tabText(page, 'src/main.rs')) !== before) await page.keyboard.press(`${MOD}+z`);
    }
  },

  async 'saving formats and tidies when asked, but not while typing'(open) {
    const page = await open(() => {
      window.__E2E__.session = { trimOnSave: true, finalNewline: true };
      window.__E2E__.lspOpenRels = [];
    });
    await typeAtEnd(page, 'last  ');
    await page.keyboard.press(`${MOD}+s`);
    await waitDisk(page, 'note.txt', 'alpha\nneedle here\nthird line\nlast\n');
    assert.equal((await called(page, 'format_document')).length, 0);
    await runCommand(page, 'Toggle Format on Save');
    await page.keyboard.press(`${MOD}+s`);
    await waitCall(page, 'format_document');
    await runCommand(page, 'Toggle Auto Save');
    await typeAtEnd(page, 'auto  ');
    await waitDisk(page, 'note.txt', 'alpha\nneedle here\nthird line\nlast\nauto  ');
    assert.equal((await called(page, 'format_document')).length, 1);
    // A file without a formatter still saves.
    await page.click('.tree-row[data-rel="src/main.rs"]');
    await runCommand(page, 'Toggle Auto Save');
    await typeAtEnd(page, '// x');
    await page.keyboard.press(`${MOD}+s`);
    await page.waitForFunction(() => window.__E2E__.files['src/main.rs'].endsWith('// x\n'));
    await page.waitForFunction(() => window.__E2E__.savedStates.some((s) => s.formatOnSave));
  },

  async 'editorconfig decides over the settings'(open) {
    const page = await open(() => {
      window.__E2E__.files['a.js'] = 'x\n';
      window.__E2E__.styles = { 'a.js': { useTabs: true, indentWidth: 8, eol: '\r\n', trim: true, finalNewline: true } };
    });
    await page.click('.tree-row[data-rel="a.js"]');
    const indent = () => page.textContent('[data-action="change-indent"]');
    assert.equal(await indent(), 'Tabs: 8');
    await typeAtEnd(page, '');
    await page.keyboard.press('Tab');
    await page.keyboard.type('y ');
    await page.keyboard.press(`${MOD}+s`);
    await waitDisk(page, 'a.js', 'x\r\n\ty\r\n');
    // Choosing another indentation here leaves the other files alone.
    await runCommand(page, 'Indentation…');
    await page.fill('#palette-input', '2 spaces');
    await page.keyboard.press('Enter');
    assert.equal(await indent(), 'Spaces: 2');
    await page.click('.tree-row[data-rel="note.txt"]');
    assert.equal(await indent(), 'Spaces: 4');
  },

  async 'fetch, pull and push show progress and can be cancelled'(open) {
    const page = await open();
    await page.click('[data-action="sidebar-tab"][data-tab="scm"]');
    const sync = page.locator('.sync-row');
    assert.match(await sync.locator('.sync-line').textContent(), /^checked just now$/);
    await page.evaluate(() => { window.__E2E__.gitHangs = 'git_push'; });
    await page.click('[data-action="git-push"]');
    await sync.locator('.spinner').waitFor();
    // Drawn again meanwhile, the spinner is still the same one, so it turns without a jerk.
    assert.ok(await page.evaluate(() => {
      const spinner = document.querySelector('.sync-row .spinner');
      const height = document.querySelector('.sync-row').offsetHeight;
      window.__tinta.state.commitMessage = 'other';
      window.__tinta.handleAction('sidebar-tab', { dataset: { tab: 'scm' } });
      return document.getElementById('commit-message').value === 'other' && spinner.isConnected && spinner === document.querySelector('.sync-row .spinner') && height === 28;
    }));
    assert.match(await page.textContent('#statusbar'), /Pushing… \(cancel\)/);
    assert.doesNotMatch(await page.textContent('#statusbar'), /failed/);
    assert.equal(await page.isDisabled('#branch-button'), true);
    await sync.locator('[data-action="git-cancel"]').click();
    await page.waitForFunction(() => !window.__tinta.state.gitBusy);
    assert.match(await page.textContent('#statusbar'), /Push cancelled/);
    assert.equal(await page.locator('.git-error-card').count(), 0);
    assert.equal(await page.isDisabled('[data-action="git-push"]'), false);
  },

  async 'a rejected push is pulled and pushed in one go'(open) {
    const page = await open();
    await page.click('[data-action="sidebar-tab"][data-tab="scm"]');
    await page.evaluate(() => {
      window.__E2E__.gitFails = {
        git_push: { context: 'Push failed', recovery: ['pull-rebase-push', 'pull-merge-push'] },
        git_pull: { context: 'Pull failed', recovery: ['pull-autostash', 'commit'] },
      };
    });
    await page.click('[data-action="git-push"]');
    const card = page.locator('.git-error-card');
    await card.waitFor();
    assert.equal((await card.locator('p').textContent()).trim(), 'What to do.');
    assert.equal((await card.locator('.btn.primary').textContent()).trim(), 'Rebase and Push');
    await page.click('[data-action="close-git-error"] >> nth=0');
    assert.doesNotMatch(await page.textContent('#statusbar'), /Git error/);
    await page.evaluate(() => { window.__E2E__.gitFails.git_push = { context: 'Push failed', recovery: ['pull-rebase-push'] }; });
    await page.click('[data-action="git-push"]');
    await card.getByRole('button', { name: 'Rebase and Push' }).click();
    // The pull stops at uncommitted changes, and still ends in the push that was asked for.
    await card.getByRole('button', { name: 'Set Aside and Pull' }).click();
    await page.waitForFunction(() => window.__E2E__.calls.filter((c) => c.cmd === 'git_push').length === 3);
    const pulls = (await called(page, 'git_pull')).map(({ mode, autostash }) => [mode, autostash]);
    assert.deepEqual(pulls, [['rebase', false], ['rebase', true]]);
  },

  async 'a force push says what it removes and asks first'(open) {
    const page = await open();
    await page.click('[data-action="sidebar-tab"][data-tab="scm"]');
    const choose = async () => {
      await page.click('[data-action="git-more"]');
      await page.locator('.context-menu button', { hasText: 'Force Push' }).click();
      await page.getByText('abc1234 Old words (Sam)').waitFor();
    };
    await choose();
    await page.keyboard.press('Enter');
    await page.waitForFunction(() => !window.__tinta.state.modal);
    assert.equal((await called(page, 'git_push')).length, 0, 'Enter must not replace anything');
    await choose();
    await button(page, 'Force Push').click();
    await waitCall(page, 'git_push');
    const [push] = await called(page, 'git_push');
    assert.deepEqual([push.how, push.expect], ['force', 'a'.repeat(40)]);
  },

  async 'the Git panel tells how a branch relates to the server'(open) {
    const page = await open();
    await page.click('[data-action="sidebar-tab"][data-tab="scm"]');
    const show = (change) => page.evaluate((c) => {
      const { state } = window.__tinta;
      window.__E2E__.status = { ...state.git, ...c };
      window.dispatchEvent(new Event('focus'));
    }, change);
    const push = page.locator('[data-action="git-push"]');
    await show({ upstream: '', ahead: 0 });
    await page.getByText('Only on this computer').waitFor();
    assert.equal((await push.textContent()).trim(), 'Publish');
    await show({ upstream: 'origin/main', upstreamGone: true });
    await page.getByText('origin/main was deleted on the server').waitFor();
    await show({ upstream: '', upstreamGone: false, hasRemote: false });
    await page.getByText('No remote yet').waitFor();
    assert.equal(await push.count(), 0, 'there is nowhere to push to');
    await page.click('[data-action="git-more"]');
    await page.getByRole('menuitem', { name: 'Publish', exact: true }).click();
    await page.fill('#prompt-input', 'git@example.com:me/x.git');
    await show({ hasRemote: true });
    await page.waitForFunction(() => window.__tinta.state.git.hasRemote);
    await page.press('#prompt-input', 'Enter');
    await waitCall(page, 'git_push');
    assert.equal((await called(page, 'git_add_remote'))[0].url, 'git@example.com:me/x.git');
  },

  async 'a push goes from start to result in one step'(open) {
    const page = await open(() => { window.__E2E__.pulls = {}; });
    await page.click('[data-action="sidebar-tab"][data-tab="scm"]');
    await page.waitForSelector('#git-sync');
    // Every state the line goes through, from pressing Push to the end.
    const seen = await page.evaluate(async () => {
      const lines = [];
      const note = () => {
        const line = document.querySelector('.sync-row').textContent.replace(/\s+/g, ' ').trim();
        if (lines.at(-1) !== line) lines.push(line);
      };
      const watch = new MutationObserver(note);
      watch.observe(document.getElementById('sidebar-panel'), { subtree: true, childList: true, characterData: true, attributes: true });
      window.__E2E__.status = { ...window.__tinta.state.git, ahead: 0 };
      note();
      document.getElementById('git-sync').click();
      while (window.__tinta.state.gitBusy) await new Promise((done) => setTimeout(done, 10));
      await new Promise((done) => setTimeout(done, 300));
      watch.disconnect();
      return lines;
    });
    assert.deepEqual(seen, ['checked just nowPush 1', 'Pushing… Cancel', 'Up to date · checked just now']);
    // Two files staged one right after the other both get their turn.
    await page.evaluate(() => {
      const press = (rel) => window.__tinta.handleAction('stage-file', { dataset: { rel } }, new Event('click'));
      press('README.md');
      press('note.txt');
    });
    await page.waitForFunction(() => window.__E2E__.calls.filter((c) => c.cmd === 'git_stage').length === 2);
    assert.equal(await page.locator('.toast.error').count(), 0);
  },

  async 'a long commit message is readable, and the next commit replaces it without a gap'(open) {
    const subject = 'A first line that is far too long for one row beside the buttons, and therefore needs to continue on the next one instead of being cut off';
    const page = await open((text) => { window.__E2E__.commits[0].subject = text; }, subject);
    await page.click('[data-action="show-history"]');
    const title = page.locator('.commit-subject');
    await title.waitFor();
    assert.equal(await title.textContent(), subject);
    assert.ok(await title.evaluate((el) => el.scrollWidth <= el.clientWidth && el.offsetHeight > 30 && getComputedStyle(el).userSelect !== 'none'));
    const blank = await page.evaluate(async () => {
      let gaps = 0;
      const watch = new MutationObserver(() => { if (!document.querySelector('.commit-subject')) gaps += 1; });
      watch.observe(document.getElementById('view-root'), { subtree: true, childList: true });
      document.querySelectorAll('.commit-row')[1].click();
      const before = document.querySelector('.commit-subject').textContent;
      while (document.querySelector('.commit-subject')?.textContent === before) await new Promise((done) => setTimeout(done, 5));
      watch.disconnect();
      return gaps;
    });
    assert.equal(blank, 0);
  },

  async 'the Git panel offers only what makes sense now'(open) {
    const page = await open();
    await page.click('[data-action="sidebar-tab"][data-tab="scm"]');
    const show = (change) => page.evaluate((c) => {
      window.__E2E__.status = { ...window.__tinta.state.git, ...c };
      window.dispatchEvent(new Event('focus'));
    }, change);
    const button = async (text, action) => {
      await page.waitForFunction(([t, a]) => {
        const el = document.getElementById('git-sync');
        return el?.textContent.trim() === t && el.dataset.action === a;
      }, [text, action]);
    };
    await button('Push 1', 'git-push');
    await show({ ahead: 3, behind: 2 });
    await button('Pull 2', 'git-pull');
    await page.getByText('Also 3 to push').waitFor();
    await show({ ahead: 0, behind: 0, upstream: 'origin/main' });
    await button('', 'git-fetch');
    await page.getByText('Up to date').waitFor();
    await show({ upstream: 'origin/other' });
    await page.getByText('Follows origin/other').waitFor();
    // Without changes there is no commit box, until the last commit is to be amended.
    await page.waitForSelector('#commit-message');
    await show({ staged: [], unstaged: [], conflicts: [], changes: [], upstream: 'origin/main' });
    await page.getByText('No changes', { exact: true }).waitFor();
    assert.equal(await page.locator('#commit-message').count(), 0);
    await page.click('[data-action="git-more"]');
    await page.locator('.context-menu button', { hasText: 'Amend Last Commit' }).click();
    await page.waitForFunction(() => document.getElementById('commit-message')?.value === 'Previous message' && document.activeElement.id === 'commit-message');
    await page.click('#commit-amend');
    await page.locator('#commit-message').waitFor({ state: 'detached' });
    for (const [action, view] of [['show-review', 'review'], ['show-history', 'history']]) {
      await page.click(`.nav-row[data-action="${action}"]`);
      await page.waitForFunction((v) => window.__tinta.state.activeView === v, view);
    }
  },

  async 'the text in every sidebar panel starts at the same edge'(open) {
    const page = await open(() => { window.__E2E__.pulls = {}; });
    const starts = (selector) => page.evaluate((sel) => [...document.querySelectorAll(sel)].map((el) => {
      const range = document.createRange();
      const text = document.createTreeWalker(el, NodeFilter.SHOW_TEXT, { acceptNode: (n) => (n.data.trim() ? 1 : 2) }).nextNode();
      if (el.matches('input, textarea')) return Math.round(el.getBoundingClientRect().left + parseFloat(getComputedStyle(el).paddingLeft) + parseFloat(getComputedStyle(el).borderLeftWidth));
      range.setStart(text, text.data.search(/\S/));
      range.setEnd(text, text.data.length);
      return Math.round(range.getBoundingClientRect().left);
    }), selector);
    const check = async (selector, least) => {
      const at = await starts(selector);
      assert.ok(at.length >= least, `${selector}: ${at}`);
      assert.deepEqual([...new Set(at)], [14], `${selector}: ${at}`);
    };
    await page.waitForSelector('#tree-filter');
    await check('#open-folder-name, #tree-filter', 2);
    await page.click('.side-tab[data-tab="search"]');
    await page.click('[data-action="search-more"]');
    await check('.sidebar .input, .sidebar .empty-hint', 5);
    await page.click('.side-tab[data-tab="scm"]');
    await page.getByText('No open pull requests').waitFor();
    await check('#branch-button, .sync-line, .section-title, .change-row .status, .sidebar .empty-hint:not(.pulls-none), #commit-message', 7);
    assert.deepEqual(await page.locator('.nav-row > .icon:first-child').evaluateAll((all) => [...new Set(all.map((el) => el.getBoundingClientRect().left))]), [14]);
    await page.evaluate(() => window.__tinta.state.diagnostics.clear());
    await page.click('.side-tab[data-tab="problems"]');
    await check('.sidebar .empty-hint', 1);
  },

  async 'automatic fetch is off until it is turned on'(open) {
    const page = await open();
    await page.click('[data-action="sidebar-tab"][data-tab="scm"]');
    await page.evaluate(() => { window.__E2E__.status = { ...window.__tinta.state.git, lastFetch: Date.now() - 3600e3 }; window.dispatchEvent(new Event('focus')); });
    await page.getByText('checked 1 h ago').waitFor();
    await page.waitForTimeout(5000);
    assert.equal((await called(page, 'git_fetch')).length, 0);
    await page.evaluate(() => { window.__E2E__.gitHangs = 'git_fetch'; });
    await runCommand(page, 'Toggle Automatic Fetch');
    await waitCall(page, 'git_fetch');
    assert.equal(await page.isDisabled('[data-action="git-push"]'), false, 'it stays out of the way');
    // What the user asks for goes first.
    await page.click('[data-action="git-push"]');
    await waitCall(page, 'git_push');
    assert.equal((await called(page, 'git_cancel')).length, 1);
  },

  async 'open files stay in reach while a Git view is shown'(open) {
    const page = await open();
    await page.click('[data-action="sidebar-tab"][data-tab="scm"]');
    await page.click('.change-row[data-rel="note.txt"]');
    await page.waitForSelector('#view-root .diff-view');
    const chip = page.locator('.tab-chip[title="note.txt"]');
    assert.equal(await page.locator('.editor-pane:visible').count(), 0);
    assert.equal(await page.locator('#sidebar .change-row.selected').getAttribute('data-rel'), 'note.txt');
    // The tab that was active before is as clickable as any other.
    await chip.click();
    await page.waitForFunction(() => window.__tinta.state.activeView === 'editor');
    assert.equal(await page.locator('.editor-pane:visible').count(), 1);
    assert.equal(await page.locator('#view-root:visible').count(), 0);
    assert.equal(await page.locator('#sidebar .change-row.selected').count(), 0);
  },

  async 'long notifications keep actions visible and wait for dialogs'(open) {
    const page = await open();
    await page.setViewportSize({ width: 900, height: 560 });
    await page.evaluate(() => {
      for (let i = 0; i < 4; i++) window.__tinta.toast(i + ' detail\n'.repeat(40), 'error', 0, { label: 'Resolve' });
    });
    const messages = page.locator('.toast');
    assert.equal(await messages.count(), 4);
    assert.ok(await messages.evaluateAll((nodes) => nodes.every((node) => {
      const text = node.querySelector('.toast-text');
      const rect = node.getBoundingClientRect();
      return rect.top >= 0 && rect.bottom <= innerHeight && text.scrollHeight > text.clientHeight &&
        [...node.querySelectorAll('button')].every((button) => {
          const { x, y, width, height } = button.getBoundingClientRect();
          return document.elementFromPoint(x + width / 2, y + height / 2) === button;
        });
    })));
    await page.keyboard.press(`${MOD}+,`);
    await page.locator('.settings-card').waitFor();
    assert.equal(await messages.first().isVisible(), false);
    await page.click('[data-action="close-settings"]');
    await messages.last().waitFor();
    await messages.last().locator('.toast-close').click();
    assert.equal(await messages.count(), 3);
  },

  async 'composition keys do not run palette commands or submit prompts'(open) {
    const page = await open();
    const compose = (field, key) => page.dispatchEvent(field, 'keydown', { key, code: key, isComposing: true, bubbles: true, cancelable: true });
    await page.keyboard.press('F1');
    await page.fill('#palette-input', 'Settings');
    await compose('#palette-input', 'Enter');
    assert.ok(await page.isVisible('#palette-input'));
    await page.keyboard.press('Escape');
    await page.keyboard.press(`${MOD}+Alt+n`);
    await page.fill('#prompt-input', 'new-name');
    await compose('#prompt-input', 'Escape');
    await compose('#prompt-input', 'Enter');
    assert.ok(await page.isVisible('#prompt-input'));
    assert.equal((await called(page, 'create_file')).length, 0);
    await page.keyboard.press('Enter');
    await waitCall(page, 'create_file');
  },

  async 'open file list tab order skips mouse-only close buttons'(open) {
    const page = await open();
    await page.click('.tree-row[data-rel="src/main.rs"]');
    await page.waitForFunction(() => window.__tinta.state.groups.left.tabs.length === 2);
    await page.keyboard.press(`${MOD}+Shift+a`);
    await page.waitForSelector('#palette-input:focus');
    for (const key of ['Tab', 'Shift+Tab']) {
      await page.keyboard.press(key);
      assert.equal(await page.evaluate(() => document.activeElement.id), 'palette-input');
    }
    await page.locator('.palette-row.selected .tab-close').focus();
    await page.keyboard.press('Enter');
    await page.waitForFunction(() => window.__tinta.state.groups.left.tabs.length === 1);
    assert.ok(await page.isVisible('#palette-input'));
  },

  async 'invalid numbers restore the previous setting including after partial input'(open) {
    const page = await open();
    await page.keyboard.press(`${MOD}+,`);
    for (const [key, valid, invalid] of [['fontSize', '16', '100'], ['searchMaxFiles', '350', '100001'], ['searchMaxHits', '70', '1.5']]) {
      const field = page.locator(`[data-setting="${key}"]`);
      await field.fill(valid);
      await page.keyboard.press('Tab');
      await field.fill('');
      await field.pressSequentially(invalid);
      assert.equal(await field.getAttribute('aria-invalid'), 'true');
      await page.keyboard.press('Tab');
      assert.equal(await field.inputValue(), valid);
      assert.equal(await page.evaluate((name) => window.__tinta.state.settings[name], key), Number(valid));
    }
  },

  async 'keyboard shortcut search accepts modifier names and key combinations'(open) {
    const page = await open();
    await runCommand(page, 'Help: Keyboard Shortcuts');
    const mac = await page.evaluate(() => window.__tinta.state.isMac);
    for (const query of mac ? ['cmd+shift+p', 'shift command p', '⇧⌘P'] : ['ctrl+shift+p', 'control shift p']) {
      await page.fill('#shortcut-filter', query);
      const matches = await page.locator('.shortcut-row:visible span').allTextContents();
      assert.deepEqual(matches, ['All commands']);
    }
    await page.fill('#shortcut-filter', 'option save all');
    assert.equal(await page.locator('.shortcut-row:visible span').textContent(), 'Save all');
  },

  async 'settings are on one page and apply at once'(open) {
    const page = await open();
    await page.click('.cm-content');
    await page.keyboard.press(`${MOD}+,`);
    const card = page.locator('.settings-card');
    await card.locator('[data-setting="wordWrap"]').check();
    await card.locator('[data-setting="autoSave"]').check();
    await card.locator('[data-setting="indent"]').selectOption('tabs-8');
    await card.locator('[data-setting="theme"]').selectOption('light');
    await card.locator('[data-setting="fontSize"]').fill('1'); // half of "16"
    await page.waitForFunction(() => document.documentElement.dataset.theme === 'light' && document.querySelector('.cm-lineWrapping'));
    assert.equal(await page.evaluate(() => window.__tinta.state.settings.fontSize), 13);
    await card.locator('[data-setting="fontSize"]').fill('16');
    await page.waitForFunction(() => window.__E2E__.savedStates.some((s) => s.wordWrap && s.autoSave && s.useTabs && s.indentWidth === 8 && s.fontSize === 16 && s.darkOverride === false));
    await page.keyboard.press('Escape');
    await page.waitForFunction(() => !document.querySelector('.settings-card') && document.activeElement.closest('.cm-content'));
  },

  async 'shortcuts can be filtered, and replacing is folded away'(open) {
    const page = await open();
    await runCommand(page, 'Help: Keyboard Shortcuts');
    await page.fill('#shortcut-filter', 'save all');
    assert.equal(await page.locator('.shortcut-row:visible').count(), 1);
    await page.fill('#shortcut-filter', 'nothing like this');
    await page.getByText('No shortcut matches.').waitFor();
    await page.keyboard.press('Escape');
    await page.click('.cm-content');
    await page.keyboard.press(`${MOD}+f`);
    const field = page.locator('.cm-search .cm-textfield[name="replace"]');
    assert.equal(await field.isVisible(), false);
    await page.click('.replace-toggle');
    assert.equal(await field.isVisible(), true);
    await page.click('.replace-toggle');
    assert.equal(await field.isVisible(), false);
    await page.keyboard.press('Escape');
    await page.click('.cm-content');
    await page.keyboard.press(`${MOD}+Alt+f`);
    assert.equal(await field.evaluate((el) => el === document.activeElement), true);
  },

  async 'lines that differ from Git are marked'(open) {
    const page = await open(() => { window.__E2E__.gitBase = { 'note.txt': 'alpha\nneedle\nthird line\ngone\n' }; });
    const marks = () => page.evaluate(() => [...document.querySelectorAll('.change-marker')].map((m) => m.className.replace('change-marker ', '')));
    const settled = (expected) => page.waitForFunction((e) => [...document.querySelectorAll('.change-marker')].map((m) => m.className.replace('change-marker ', '')).join() === e, expected);
    await settled('changed,removed');
    await typeAtEnd(page, 'more');
    await settled('changed,changed');
    await page.keyboard.press(DOC_START);
    await page.keyboard.press('Enter');
    await settled('added,changed,changed');
    await runCommand(page, 'Next Change');
    await page.waitForFunction(() => document.getElementById('status-cursor').textContent.startsWith('Ln 3,'));
    await page.click('.tree-row[data-rel="README.md"]');
    await settled('');
    await page.click('.tree-row[data-rel="note.txt"]');
    await settled('added,changed,changed');
    assert.equal((await marks()).length, 3);
    await page.locator('.change-marker').first().click();
    await waitCall(page, 'git_diff');
  },

  async 'changes can be stashed and brought back'(open) {
    const page = await open();
    await runCommand(page, 'Stashes…');
    await page.waitForFunction(() => document.body.textContent.includes('No stashes'));
    await runCommand(page, 'Stash Changes…');
    await page.waitForSelector('[data-prompt-field="untracked"]');
    await page.fill('#prompt-input', 'half done');
    await page.keyboard.press('Enter');
    await waitCall(page, 'git_stash');
    assert.deepEqual((await called(page, 'git_stash'))[0], { root: '/ws', message: 'half done', untracked: true });
    await page.waitForFunction(() => !window.__tinta.state.gitBusy);
    await runCommand(page, 'Stashes…');
    await page.waitForFunction(() => document.querySelector('.palette-row.selected .label')?.textContent.startsWith('On main: half done'));
    await page.keyboard.press('Enter');
    await button(page, 'Bring Back').click();
    await waitCall(page, 'git_stash_restore');
    assert.equal((await called(page, 'git_stash_restore'))[0].remove, true);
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
        const run = tests[name](async (setup, arg) => {
          const page = await openApp(browser, url, errors, setup, arg);
          pages.push(page);
          return page;
        });
        // A page can wait for something that never comes.
        let timer;
        const limit = new Promise((_, reject) => { timer = setTimeout(() => reject(new Error('took more than 90 seconds')), 90000); });
        await Promise.race([run, limit]).finally(() => clearTimeout(timer));
      } catch (err) {
        console.error(`failed: ${name}: ${String(err).split('\n')[0]}`); // at once, as a full run takes a while
        failures.push(`${name}\n    ${String(err.stack || err).split('\n').slice(0, 9).join('\n    ')}`);
      }
      await Promise.all(pages.map((p) => p.context().close()));
    }
  };
  await Promise.all([worker(), worker(), worker(), worker()]);
  if (failures.length) throw new Error(`${failures.length} regression test(s) failed:\n\n${failures.join('\n\n')}`);
  return names.length;
}
