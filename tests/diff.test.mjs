import test from 'node:test';
import assert from 'node:assert/strict';
import { pairRows, buildUnifiedDiff, parseUnifiedDiff } from '../web/diff.js';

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
