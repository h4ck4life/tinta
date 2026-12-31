// End-to-end UI suite. Loads the bundled Tauri frontend in a real browser with a mocked Tauri
// IPC backend and drives the core README workflows.
import assert from 'node:assert/strict';
import { DOC_END, DOC_START, launchBrowser, MOD, openApp, serveDist } from './harness.mjs';
import { runRegressions } from './regressions.mjs';

// Typing must never move the editor away from the caret, with or without a live preview, and the
// minimap must follow and drive the editor's scroll position.
async function testScrollStability(browser, url, errors) {
  const page = await openApp(browser, url, errors, () => {
    const { files } = window.__E2E__;
    files['src/main.rs'] = Array.from({ length: 400 }, (_, i) => `let line_${i} = ${i};`).join('\n');
    files['README.md'] = Array.from({ length: 200 }, (_, i) => (i % 7 ? `para ${i}\n` : `# Head ${i}\n`)).join('\n');
  });
  const editorTop = () => page.evaluate(() => document.querySelector('.cm-scroller').scrollTop);
  // The caret is drawn in the next frame, which can take a while on a busy machine.
  const caretVisible = () => page.waitForFunction(() => {
    const caret = document.querySelector('.cm-cursor-primary').getBoundingClientRect();
    const pane = document.querySelector('.cm-scroller').getBoundingClientRect();
    window.__caret = `caret ${caret.top} to ${caret.bottom}, pane ${pane.top} to ${pane.bottom}`;
    return caret.top >= pane.top && caret.bottom <= pane.bottom;
  }).catch(async () => assert.fail(`caret stays in view after typing: ${await page.evaluate(() => window.__caret)}`));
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
      await caretVisible();
      assert.ok(Math.abs((await editorTop()) - top) <= 2, 'editor stays put after typing');
    }
    return top;
  };

  const scrolledTo = (top, message) => page
    .waitForFunction((t) => Math.abs(document.querySelector('.cm-scroller').scrollTop - t) <= 25, top)
    .catch(async () => assert.fail(`${message}: at ${await editorTop()}, not ${top}`));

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
  await page.waitForFunction(() => new DOMMatrix(getComputedStyle(document.querySelector('.minimap-thumb')).transform).f === 0)
    .catch(async () => assert.fail(`the minimap thumb goes to the top: thumb at ${await thumbTop()}, editor at ${await editorTop()}`));
  await page.evaluate((top) => (document.querySelector('.cm-scroller').scrollTop = top), rustTop);
  await scrolledTo(rustTop, 'the editor scrolls back');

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
  await scrolledTo(rustTop, 'tab switch restores the scroll position');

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

async function testWorkflows(browser, url, errors) {
  const page = await openApp(browser, url, errors);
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
    card.className = 'cm-tooltip';
    document.body.appendChild(card);
    const bg = (el) => getComputedStyle(el).backgroundColor;
    const result = { card: bg(card), gutter: bg(document.querySelector('.cm-gutters')), app: bg(document.getElementById('app')) };
    card.remove();
    return result;
  });
  assert.notEqual(colors.card, 'rgba(0, 0, 0, 0)', 'popovers have a themed background');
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
  await page.click('[data-action="search-more"]');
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
  // Edits land in the open buffer as one undo step and are written when the file is saved.
  await page.waitForFunction(() => window.__tinta.state.groups.left.tabs.find((t) => t.rel === 'src/main.rs').text.startsWith('fn entry()'));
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
  assert.match(await page.textContent('.palette-row.selected .label'), /Suggest Fixes/, 'its usual name finds it as well');
  await page.waitForSelector('.palette-row');
  await page.keyboard.press('Enter');
  await page.waitForSelector('.palette-row');
  await page.locator('.palette-row', { hasText: 'Fix with mock' }).click();
  await page.waitForFunction(() => window.__tinta.state.groups.left.tabs.find((t) => t.rel === 'src/main.rs').text === 'fn fixed() {}\n');
  await page.keyboard.press(`${MOD}+s`);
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
  await page.waitForSelector('#branch-button');
  assert.equal((await page.textContent('#branch-button')).trim(), 'main');
  await page.fill('#commit-message', 'Test commit');
  await page.click('[data-action="git-commit"]');
  await page.waitForFunction(() => window.__E2E__.calls.some((c) => c.cmd === 'git_commit' && c.args.message === 'Test commit'));
  await page.waitForFunction(() => !window.__tinta.state.gitBusy);

  // 9b. Branch switch, fetch, pull, push actions.
  const fromMenu = async (name) => {
    await page.click('[data-action="git-more"]');
    await page.getByRole('menuitem', { name, exact: true }).click();
  };
  await page.click('#branch-button');
  await page.locator('.palette-row', { hasText: 'feature' }).click();
  await page.waitForFunction(() => window.__E2E__.calls.some((c) => c.cmd === 'git_checkout' && c.args.branch === 'feature'));
  await page.waitForFunction(() => !window.__tinta.state.gitBusy);
  await fromMenu('Fetch');
  await page.waitForFunction(() => window.__E2E__.calls.some((c) => c.cmd === 'git_fetch'));
  await page.waitForFunction(() => !window.__tinta.state.gitBusy);
  await fromMenu('Pull');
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
  const chooseLayout = async (name) => {
    await page.click('[data-action="commit-more"]');
    await page.locator('.context-menu button', { hasText: name }).click();
  };
  await chooseLayout('Unified');
  await page.waitForFunction(() => !document.querySelector('.diff-split') && document.querySelector('.diff-view .diff-line.add'));
  await chooseLayout('Side by Side');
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
}

/** The parts use separate pages, so they run side by side. */
async function main() {
  const browser = await launchBrowser();
  const { server, url } = await serveDist();
  const errors = [];
  try {
    // TINTA_E2E_ONLY=<part of a name> runs just the matching regression tests.
    const only = process.env.TINTA_E2E_ONLY;
    const results = await Promise.allSettled([
      only ? null : testScrollStability(browser, url, errors),
      only ? null : testWorkflows(browser, url, errors),
      runRegressions(browser, url, errors),
    ]);
    const failed = results.filter((r) => r.status === 'rejected').map((r) => r.reason);
    for (const reason of failed) console.error(reason);
    assert.equal(failed.length, 0, `${failed.length} part(s) failed`);
    assert.deepEqual(errors, [], `browser errors: ${errors.join('\n')}`);
    console.log(`e2e: PASS (${only ? '' : '18 workflow groups, '}${results[2].value} regression tests)`);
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
