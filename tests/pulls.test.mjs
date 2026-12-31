import test from 'node:test';
import assert from 'node:assert/strict';
import { parseUnifiedDiff } from '../web/diff.js';
import {
  checksState, draftSize, emptyDraft, findRow, isEmptyDraft, mergeProblem, moveComment, notesFor, pullGroups, rangeOf, readDraft, readPull, repoPath,
  reviewProblem, reviewToSend, rowsOfPlace, verdicts,
} from '../web/pulls.js';

const patch = `--- a/a.js
+++ b/a.js
@@ -1,4 +1,5 @@
 one
-two
+TWO
+two and a half
 three
 four
@@ -20,2 +21,2 @@
-twenty
+TWENTY
 end
`;
const rows = parseUnifiedDiff(patch).filter((row) => row.type !== 'file');
const at = (side, line) => findRow(rows, side, line);

test('paths are named from the top of the repository', () => {
  assert.equal(repoPath('a.js', ''), 'a.js');
  assert.equal(repoPath('src/a.js', 'packages/app/'), 'packages/app/src/a.js');
  assert.equal(repoPath('../../README.md', 'packages/app/'), 'README.md');
});

test('lines are found on the side GitHub means', () => {
  assert.equal(rows[at('LEFT', 2)].text, 'two');
  assert.equal(rows[at('RIGHT', 2)].text, 'TWO');
  assert.equal(at('LEFT', 1), at('RIGHT', 1), 'an unchanged line is on both sides');
  assert.equal(at('RIGHT', 15), -1);
});

test('several lines are one place, inside one part of the patch', () => {
  const [two, half] = [at('LEFT', 2), at('RIGHT', 3)];
  for (const range of [rangeOf(rows, two, half), rangeOf(rows, half, two)]) {
    assert.deepEqual(range, { side: 'RIGHT', line: 3, startSide: 'LEFT', startLine: 2, quote: 'two and a half' });
  }
  assert.deepEqual(rangeOf(rows, two, two), { side: 'LEFT', line: 2, startSide: null, startLine: null, quote: 'two' });
  // Dragged into the next part, it stops at the end of the first; and the other way round.
  assert.equal(rangeOf(rows, half, at('RIGHT', 21)).line, 5);
  assert.deepEqual(rangeOf(rows, at('RIGHT', 21), half), { side: 'RIGHT', line: 21, startSide: 'LEFT', startLine: 20, quote: 'TWENTY' });
  assert.deepEqual(rowsOfPlace(rows, { side: 'RIGHT', line: 3, startSide: 'LEFT', startLine: 2 }), [two, half]);
  assert.equal(rowsOfPlace(rows, { side: 'RIGHT', line: 99 }), null);
});

test('comments follow their line to a newer version', () => {
  const comment = { side: 'RIGHT', line: 9, startLine: null, quote: 'two and a half', body: 'x' };
  assert.equal(moveComment(rows, comment).line, 3);
  assert.equal(moveComment(rows, { ...comment, quote: 'gone' }), null);
  assert.equal(moveComment(rows, { ...comment, quote: 'two' }), null, 'a removed line is not on the right');
  const range = moveComment(rows, { ...comment, line: 13, startLine: 12, startSide: 'RIGHT' });
  assert.deepEqual([range.startLine, range.line], [2, 3]);
  // Its first line is in another part now.
  assert.equal(moveComment(rows, { ...comment, quote: 'TWENTY', line: 21, startLine: 5, startSide: 'RIGHT' }).startLine, null);
});

test('a review is sent whole, and comments without a line go in the note', () => {
  const draft = {
    ...emptyDraft(), note: ' Nice ',
    comments: [{ id: '1', rel: 'a.js', side: 'RIGHT', line: 3, head: 'x', quote: 'q', body: 'Why?' }, { id: '2', rel: 'a.js', side: 'RIGHT', line: 7, quote: 'old `code`', lost: true, body: 'Gone' }],
    replies: [{ id: '3', thread: 'T', body: 'Yes' }],
  };
  const sent = reviewToSend(draft, 'app/');
  assert.deepEqual(sent.comments, [{ path: 'app/a.js', side: 'RIGHT', line: 3, startLine: null, startSide: null, body: 'Why?' }]);
  assert.deepEqual(sent.replies, [{ thread: 'T', body: 'Yes' }]);
  assert.match(sent.body, /^Nice\n\n---\n\n\*\*app\/a\.js\*\*, line 7 before[^]*Gone$/);
  assert.equal(draftSize(draft), 3);
  assert.ok(isEmptyDraft(emptyDraft()) && !isEmptyDraft(draft));
  assert.deepEqual(readDraft({ comments: 'broken', note: 'n' }), { ...emptyDraft(), note: 'n' });
});

test('a verdict needs a reason, except approval', () => {
  assert.ok(reviewProblem(emptyDraft()));
  assert.ok(reviewProblem({ ...emptyDraft(), event: 'REQUEST_CHANGES' }));
  assert.equal(reviewProblem({ ...emptyDraft(), event: 'APPROVE' }), null);
  assert.equal(reviewProblem({ ...emptyDraft(), note: 'Fine' }), null);
  assert.deepEqual(verdicts({ mine: true, state: 'OPEN' }), ['COMMENT']);
  assert.equal(verdicts({ mine: false, state: 'OPEN' }).length, 3);
  assert.deepEqual(verdicts({ mine: false, state: 'MERGED' }), ['COMMENT']);
});

const raw = (more = {}) => ({
  id: 'P', number: 7, title: 't', body: '', url: '', state: 'OPEN', isDraft: false, createdAt: '', author: null, viewer: 'me', viewerDidAuthor: false, reviewDecision: null,
  baseRefName: 'main', baseRefOid: 'b', headRefName: 'f', headRefOid: 'h', headRepositoryOwner: { login: 'o' }, comments: { nodes: [] }, reviews: { nodes: [] }, threads: [], checks: null,
  mayMerge: true, mergeable: 'MERGEABLE', mergeStateStatus: 'CLEAN', methods: ['MERGE', 'SQUASH'], method: 'REBASE', ...more,
});

test('merging says why it is not possible', () => {
  assert.equal(mergeProblem(readPull(raw())), null);
  assert.match(mergeProblem(readPull(raw({ isDraft: true }))), /draft/);
  assert.match(mergeProblem(readPull(raw({ mergeable: 'CONFLICTING' }))), /main/);
  assert.match(mergeProblem(readPull(raw({ mergeStateStatus: 'BLOCKED', reviewDecision: 'REVIEW_REQUIRED' }))), /approval/);
  assert.match(mergeProblem(readPull(raw({ state: 'MERGED' }))), /already/);
  assert.equal(readPull(raw()).method, 'MERGE', 'a method that is allowed');
  assert.equal(readPull(raw()).author, 'ghost');
});

test('checks of both kinds are read', () => {
  const { checks } = readPull(raw({ checks: { contexts: { nodes: [
    { __typename: 'CheckRun', name: 'build', status: 'COMPLETED', conclusion: 'SUCCESS' },
    { __typename: 'CheckRun', name: 'lint', status: 'IN_PROGRESS', conclusion: null },
    { __typename: 'StatusContext', context: 'ci', state: 'FAILURE' },
  ] } } }));
  assert.deepEqual(checks.map((c) => c.state), ['ok', 'wait', 'bad']);
  assert.equal(checksState(checks), 'bad');
  assert.equal(checksState([]), null);
});

test('a pull request is listed once', () => {
  const [a, b, c] = [1, 2, 3].map((number) => ({ number }));
  assert.deepEqual(pullGroups({ waiting: [a], mine: [b], open: [c, b, a, null] }).map(([name, list]) => [name, list.length]), [['Waiting for your review', 1], ['Yours', 1], ['Others', 1]]);
});

test('comments are drawn as text, never as markup', () => {
  const ui = { markdown: (text) => text.replaceAll('<', '&lt;'), ago: () => 'now', draft: emptyDraft(), unfolded: new Set() };
  const thread = { id: '"><i>', path: 'a.js', line: 3, side: 'RIGHT', comments: [{ id: 'c', author: '<b>me', body: '<script>', at: '' }] };
  const notes = notesFor(ui, rows, { rel: 'a.js', path: 'a.js', threads: [thread, { ...thread, line: null, outdated: true }] });
  const html = notes.after(rows[at('RIGHT', 3)]);
  assert.ok(html && !/<i>|<b>me|<script>/.test(html), html);
  assert.equal(notes.after(rows[at('RIGHT', 2)]), '');
  assert.match(notes.top, /On an earlier version/);
});
