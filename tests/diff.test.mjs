import test from 'node:test';
import assert from 'node:assert/strict';
import { pairRows, buildUnifiedDiff, parseUnifiedDiff, rowsToHtml, wordChanges } from '../web/diff.js';

test('unified diff detects additions and deletions', () => {
  const diff = buildUnifiedDiff('one\ntwo\nthree\n', 'one\nTWO\nthree\nfour\n', 'old', 'new');
  assert.equal(diff.empty, false);
  assert.ok(diff.rows.some((r) => r.type === 'del' && r.text === 'two'));
  assert.ok(diff.rows.some((r) => r.type === 'add' && r.text === 'TWO'));
  assert.ok(diff.rows.some((r) => r.type === 'add' && r.text === 'four'));
  const parsed = parseUnifiedDiff(diff.patch);
  assert.ok(parsed.some((r) => r.type === 'del' && r.text === 'two'));
  assert.ok(parsed.some((r) => r.type === 'add' && r.text === 'TWO'));
});

test('identical text produces an empty diff', () => {
  const diff = buildUnifiedDiff('same\n', 'same\n', 'a', 'b');
  assert.equal(diff.empty, true);
  assert.equal(diff.rows.length, 0);
});

test('parseUnifiedDiff tracks line numbers and hunk headers', () => {
  const patch = `diff --git a/a.txt b/a.txt
--- a/a.txt
+++ b/a.txt
@@ -1,2 +1,2 @@
 line1
-old
+new
`;
  const rows = parseUnifiedDiff(patch);
  assert.ok(rows.some((r) => r.type === 'hunk' && r.text.startsWith('@@ -1,2 +1,2 @@')));
  const del = rows.find((r) => r.type === 'del');
  const add = rows.find((r) => r.type === 'add');
  assert.equal(del.oldNo, 2);
  assert.equal(add.newNo, 2);
});

test('side-by-side rows pair deletions with additions and pad the shorter side', () => {
  const rows = parseUnifiedDiff('@@ -1,4 +1,3 @@\n same\n-a\n-b\n+c\n tail\n');
  const pairs = pairRows(rows).map((p) => (p.full ? 'hunk' : [p.left?.text ?? null, p.right?.text ?? null]));
  assert.deepEqual(pairs, ['hunk', ['same', 'same'], ['a', 'c'], ['b', null], ['tail', 'tail']]);
});

test('changed lines that look like file headers stay changes', () => {
  const patch = 'diff --git a/q.sql b/q.sql\n--- a/q.sql\n+++ b/q.sql\n@@ -1,2 +1,2 @@\n--- old comment\n+++ counter\n keep\n';
  const rows = parseUnifiedDiff(patch);
  assert.deepEqual(rows.filter((r) => r.type === 'del').map((r) => r.text), ['-- old comment']);
  assert.deepEqual(rows.filter((r) => r.type === 'add').map((r) => r.text), ['++ counter']);
  const lines = patch.split('\n');
  for (const row of rows.filter((r) => r.type === 'del' || r.type === 'add')) {
    assert.equal(lines[row.line].slice(1), row.text, 'rows point at their patch line');
  }
});

test('binary patches have no changed lines', () => {
  const rows = parseUnifiedDiff('diff --git a/x.png b/x.png\nindex 1..2 100644\nBinary files a/x.png and b/x.png differ\n');
  assert.ok(!rows.some((r) => r.type === 'add' || r.type === 'del'));
});

test('the words that changed in a line are marked, unless it is another line altogether', () => {
  const words = (a, b) => {
    const found = wordChanges(a, b);
    return found && [found[0].map(([x, y]) => a.slice(x, y)), found[1].map(([x, y]) => b.slice(x, y))];
  };
  assert.deepEqual(words("return text.trim().replace(/x/, '-');", "return text.trim().toLowerCase().replace(/x/, '-');"), [[], ['toLowerCase().']]);
  assert.deepEqual(words('const MAX = 1000; // enough', 'const MAX = 2000; // enough'), [['1000'], ['2000']]);
  assert.deepEqual(words('let a = one(b);', 'let a = two(c);'), [['one', 'b'], ['two', 'c']]);
  assert.equal(words('import a from "b";', 'while (x) y();'), null);
  assert.equal(words('same', 'same'), null);
});

test('notes about files are in plain words', () => {
  const notes = (patch) => parseUnifiedDiff(`diff --git a/old name.txt b/dir/new name.txt\n${patch}`).filter((r) => r.type === 'meta').map((r) => r.text);
  assert.deepEqual(notes('similarity index 90%\nrename from old name.txt\nrename to dir/new name.txt\n'), ['Moved from old name.txt']);
  assert.deepEqual(notes('new file mode 100644\nindex 000..123\nBinary files /dev/null and b/x differ\n'), ['New file', 'Not a text file, so there are no lines to show']);
  assert.deepEqual(notes('old mode 100644\nnew mode 100755\n'), ['Can now be run as a program']);
  assert.equal(parseUnifiedDiff('diff --git a/old name.txt b/dir/new name.txt\n')[0].rel, 'dir/new name.txt');
});

test('marks are drawn over escaped text without losing any of it', () => {
  const rows = [{ type: 'add', text: 'if (a < b) & c', newNo: 3, marks: [[0, 2, 'k'], [6, 7, 'o']], words: [[4, 10]] }];
  const html = rowsToHtml(rows);
  assert.equal(html.match(/<span class="code">(.*)<\/span><\/div>/)[1], '<span class="k">if</span> (<span class="word">a </span><span class="o word">&lt;</span><span class="word"> b)</span> &amp; c');
  assert.match(html, /data-line="3"/);
});

test('a line of a generated file is cut short', () => {
  const html = rowsToHtml([{ type: 'add', text: 'x'.repeat(5000), newNo: 1 }]);
  assert.match(html, /3,000 more characters/);
  assert.ok(html.length < 3000);
});
