import test from 'node:test';
import assert from 'node:assert/strict';
import { EditorState } from '@codemirror/state';
import { snippet } from '@codemirror/autocomplete';
import { fullPaths,
  applyChanges, branchName, branchNameProblem, detectEol, editsToChanges, hasConflictMarkers, hasMixedEol, lineChanges, minimalChange, rebaseChanges, resolveRel, slugify, tidyChanges, toCodeMirrorSnippet, toDiskText, toEditorText,
} from '../web/text.js';

test('line endings survive a round trip', () => {
  const file = 'a\r\nb\r\n';
  assert.equal(detectEol(file), '\r\n');
  assert.equal(toEditorText(file), 'a\nb\n');
  assert.equal(toDiskText(toEditorText(file), detectEol(file)), file);
  assert.equal(detectEol('a\nb'), '\n');
});

test('minimal changes rebuild the new text', () => {
  for (const [a, b] of [['abc', 'abXc'], ['aaa', 'aa'], ['', 'x'], ['x', ''], ['one two', 'one 2 two']]) {
    assert.equal(applyChanges(a, [minimalChange(a, b)]), b);
  }
  assert.equal(minimalChange('a', 'a'), null);
});

const edit = (l1, c1, l2, c2, newText) => ({ range: { start: { line: l1, character: c1 }, end: { line: l2, character: c2 } }, newText });

test('language-server edits apply in order and reject overlaps', () => {
  const text = 'fn é😀 foo\nfoo\n';
  const apply = (edits) => applyChanges(text, editsToChanges(text, edits));
  assert.equal(apply([edit(1, 0, 1, 3, 'bar'), edit(0, 7, 0, 10, 'bar')]), 'fn é😀 bar\nbar\n');
  assert.equal(apply([edit(1, 0, 1, 0, 'A'), edit(1, 0, 1, 0, 'B')]), 'fn é😀 foo\nABfoo\n');
  assert.equal(apply([edit(0, 0, 999, 0, 'x')]), 'x');
  assert.throws(() => apply([edit(1, 0, 1, 2, 'x'), edit(1, 1, 1, 3, 'y')]));
});

test('relative links resolve inside the workspace only', () => {
  assert.equal(resolveRel('docs/guide', '../a%20b.md#top'), 'docs/a b.md');
  assert.equal(resolveRel('docs', '/README.md?x'), 'README.md');
  assert.equal(resolveRel('', './x.md'), 'x.md');
  assert.equal(resolveRel('docs', '../../etc/passwd'), null);
});

test('conflict markers and heading slugs', () => {
  assert.ok(hasConflictMarkers('<<<<<<< a\n=======\n>>>>>>> b'));
  assert.ok(!hasConflictMarkers('Title\n=======\n'));
  assert.equal(slugify('Hello, World! 2'), 'hello-world-2');
});

test('snippets expand like a language server intends', () => {
  const expand = (source) => {
    let state = EditorState.create({ doc: '' });
    snippet(toCodeMirrorSnippet(source))({ state, dispatch: (tr) => (state = tr.state) }, null, 0, 0);
    const { from, to } = state.selection.main;
    return [state.doc.toString(), state.sliceDoc(from, to), from];
  };
  assert.deepEqual(expand('fn ${1:name}(${2}) {}$0'), ['fn name() {}', 'name', 3]);
  assert.deepEqual(expand('println!("$1")$0'), ['println!("")', '', 10]);
  assert.deepEqual(expand('a${0}b'), ['ab', '', 1]);
  assert.deepEqual(expand('cost \\$5 ${1|one,two|}'), ['cost $5 one', 'one', 8]);
  assert.deepEqual(expand('f(${1:x: ${2:T}})')[0], 'f(x: T)');
  assert.deepEqual(expand('${TM_SELECTED_TEXT:body}')[0], 'body');
  assert.deepEqual(expand('if x { $1 }')[0], 'if x {  }');
});

test('branch names are checked the way Git checks them', async () => {
  const { spawnSync } = await import('node:child_process');
  const names = [
    'main', 'feature/x', 'fix-1.2', 'é', 'a@b', '@', 'HEAD', '-x', 'a b', 'a..b', 'a~1', 'a^', 'a:b', 'a?', 'a*', 'a[b', 'a\\b',
    'a@{b', '/a', 'a/', 'a//b', '.a', 'a/.b', 'a.', 'a./b', 'a.lock', 'a.lock/b', 'a.locked',
  ];
  for (const name of names) {
    // Git lets a branch be called @, but it also means HEAD, so it is refused here.
    const allowed = !['@', 'HEAD'].includes(name) && spawnSync('git', ['check-ref-format', '--branch', name]).status === 0;
    assert.equal(branchNameProblem(name) === '', allowed, name);
  }
  assert.equal(branchName('  my new  branch '), 'my-new-branch');
  assert.match(branchNameProblem('main', ['main']), /already exists/);
  assert.match(branchNameProblem('main/x', ['main']), /conflicts/);
  assert.match(branchNameProblem('feature', ['feature/x']), /conflicts/);
});

test('mixed line endings are noticed', () => {
  assert.equal(hasMixedEol('a\r\nb\n'), true);
  assert.equal(hasMixedEol('\nb\r\n'), true);
  assert.equal(hasMixedEol('a\r\nb\r\n'), false);
  assert.equal(hasMixedEol('a\nb\n'), false);
});

test('saving can trim lines and end the file with a line break', () => {
  const tidy = (text, options) => applyChanges(text, tidyChanges(text, options));
  assert.equal(tidy('a  \n\tb\t\n  \nc ', { trim: true, finalNewline: true }), 'a\n\tb\n\nc\n');
  assert.equal(tidy('a  \nb', { finalNewline: true }), 'a  \nb\n');
  assert.equal(tidy('', { trim: true, finalNewline: true }), '');
  assert.deepEqual(tidyChanges('a \nb', {}), []);
});

test('edits follow the text when it changed after they were made', () => {
  const add = [{ from: 0, to: 0, insert: 'import x\n' }];
  const before = 'one\ntwo\nfo\nend';
  assert.equal(applyChanges('one\ntwo\nfoo()\nend', rebaseChanges(add, before, 'one\ntwo\nfoo()\nend')), 'import x\none\ntwo\nfoo()\nend');
  const last = [{ from: before.length, to: before.length, insert: '!' }];
  assert.equal(applyChanges('one\ntwo\nfoo()\nend', rebaseChanges(last, before, 'one\ntwo\nfoo()\nend')), 'one\ntwo\nfoo()\nend!');
  assert.equal(rebaseChanges([{ from: 4, to: 7, insert: 'x' }], before, 'one\nt--o\nfo\nend'), null);
});

test('line changes name what was added, changed and removed', () => {
  assert.deepEqual(lineChanges('a\nb\nc\nd\n', 'a\nB\nc\nd\ne\n'), [{ from: 1, to: 2, removed: 1 }, { from: 4, to: 5, removed: 0 }]);
  assert.deepEqual(lineChanges('a\nb\nc\n', 'a\nc\n'), [{ from: 1, to: 1, removed: 1 }]);
  assert.deepEqual(lineChanges('same', 'same'), []);
  let seed = 1;
  const random = (n) => (seed = (seed * 48271) % 2147483647) % n;
  for (let round = 0; round < 500; round++) {
    const make = () => Array.from({ length: 1 + random(12) }, () => 'abc'[random(3)]);
    const [a, b] = [make(), make()];
    const out = [];
    let at = 0;
    let gone = 0;
    let end = 0;
    for (const block of lineChanges(a.join('\n'), b.join('\n'))) {
      const same = block.from - end;
      out.push(...a.slice(at, at + same), ...b.slice(block.from, block.to));
      at += same + block.removed;
      gone += block.removed + block.to - block.from;
      end = block.to;
    }
    out.push(...a.slice(at));
    assert.deepEqual(out, b);
    // The shortest description: every line that is not in it belongs to a longest common subsequence.
    const lcs = Array.from({ length: a.length + 1 }, () => new Array(b.length + 1).fill(0));
    for (let i = a.length - 1; i >= 0; i--) for (let j = b.length - 1; j >= 0; j--) lcs[i][j] = a[i] === b[j] ? lcs[i + 1][j + 1] + 1 : Math.max(lcs[i + 1][j], lcs[i][j + 1]);
    assert.equal(gone, a.length + b.length - 2 * lcs[0][0]);
  }
  const big = Array.from({ length: 20000 }, (_, i) => `a${i}`).join('\n');
  assert.equal(lineChanges(big, big.replaceAll('a', 'b')).length, 1);
});

test('full paths work with the separators and drives of Windows', () => {
  const win = fullPaths(true);
  assert.equal(win.name('C:\\Users\\a\\ledger\\'), 'ledger');
  assert.equal(win.inside('C:\\Users\\a', 'c:\\users\\a\\src\\Main.rs'), 'src/Main.rs');
  assert.equal(win.inside('C:\\Users\\a', 'C:\\Users\\ab\\x'), null);
  assert.equal(win.inside('C:\\', 'C:\\x.txt'), 'x.txt');
  assert.equal(win.parent('C:\\x.txt'), 'C:\\');
  assert.equal(win.parent('C:\\a\\x.txt'), 'C:\\a');
  assert.equal(win.join('C:\\a', 'src/x.rs'), 'C:\\a\\src\\x.rs');
  const unix = fullPaths(false);
  assert.deepEqual([unix.name('/a/b\\c'), unix.parent('/x'), unix.parent('/a/x'), unix.inside('/a', '/a/b/c'), unix.inside('/a', '/A/b')], ['b\\c', '/', '/a', 'b/c', null]);
  assert.equal(unix.join('/', 'x'), '/x');
});
