import test from 'node:test';
import assert from 'node:assert/strict';
import { EditorState } from '@codemirror/state';
import { indentUnit } from '@codemirror/language';
import { activeGuide, guideLevels, looksLikeType } from '../web/surface.js';

const levels = (text, unit = '  ') => {
  const state = EditorState.create({ doc: text, extensions: indentUnit.of(unit) });
  return guideLevels(state, 1, state.doc.lines);
};

test('indent guides follow the text, and blank lines the block around them', () => {
  assert.deepEqual(levels('a {\n  b {\n    c\n\n    d\n  }\n}'), [0, 1, 2, 2, 2, 1, 0]);
  assert.deepEqual(levels('a {\n\n  b\n}'), [0, 1, 1, 0]);
  assert.deepEqual(levels('def a:\n  b\n\n\nc'), [0, 1, 0, 0, 0]);
  assert.deepEqual(levels('a\n  b\n\n'), [0, 1, 0, 0]);
  assert.deepEqual(levels('\n\n'), [0, 0, 0]);
  assert.deepEqual(levels('a\n\tb\n\t\tc', '\t'), [0, 1, 2]);
});

test('the guide of the block the cursor is in stands out', () => {
  const shape = [0, 1, 2, 2, 1, 0, 1];
  assert.deepEqual(activeGuide(shape, 2), { index: 1, from: 2, to: 3 });
  assert.deepEqual(activeGuide(shape, 1), { index: 1, from: 2, to: 3 });
  assert.deepEqual(activeGuide(shape, 4), { index: 0, from: 1, to: 4 });
  assert.equal(activeGuide([0, 0], 0), null);
  assert.equal(activeGuide(shape, -4), null);
  assert.equal(activeGuide(shape, 40), null);
});

test('capitalized names are types, constants and single letters are not', () => {
  for (const name of ['HashMap', 'User', '_Private']) assert.equal(looksLikeType(name), true, name);
  for (const name of ['LIMIT', 'T', 'user', 'readFile', 'MAX_SIZE']) assert.equal(looksLikeType(name), false, name);
});
