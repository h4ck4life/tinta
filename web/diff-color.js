// Colors for the rows of a diff: the syntax of the code, and the words that changed in a line.
import { highlightTree } from '@lezer/highlight';
import { Language, LanguageSupport } from '@codemirror/language';
import { StyleModule } from 'style-mod';
import { highlightStyle, languageForRel } from './editor.js';
import { LONG_LINE, changeRuns, wordChanges } from './diff.js';

const MAX_COLORED = 400_000; // characters; beyond it the parsing would be felt

StyleModule.mount(document, highlightStyle.module); // an editor would, but none may be open

const parsers = new Map(); // by file ending, as some languages are built anew each time

function parserFor(rel) {
  const key = rel.split('/').pop().toLowerCase();
  const ending = key.includes('.') ? key.slice(key.lastIndexOf('.')) : key;
  if (!parsers.has(ending)) {
    const found = languageForRel(rel);
    const language = found instanceof LanguageSupport ? found.language : found instanceof Language ? found : null;
    parsers.set(ending, language?.parser || null);
  }
  return parsers.get(ending);
}

/** Gives each row `marks`, `[from, to, class]` for its code, one hunk and one side at a time. */
function colorHunk(rows, parser) {
  for (const gone of ['add', 'del']) {
    const side = rows.filter((row) => row.type !== gone);
    let at = 0;
    const starts = side.map((row) => {
      const start = at;
      at += row.text.length + 1;
      return start;
    });
    let i = 0;
    highlightTree(parser.parse(side.map((row) => row.text).join('\n')), highlightStyle, (from, to, cls) => {
      while (i + 1 < side.length && starts[i + 1] <= from) i++;
      for (let n = i; n < side.length && starts[n] < to; n++) {
        const row = side[n];
        if (gone === 'add' && row.type === 'ctx') continue; // the new side colors it
        const a = Math.max(0, from - starts[n]);
        const b = Math.min(row.text.length, to - starts[n]);
        if (b > a) (row.marks ??= []).push([a, b, cls]);
      }
    });
  }
}

/** The code of a file as lines of HTML-ready rows. */
export function colorLines(lines, rel) {
  const rows = lines.map((text) => ({ type: 'ctx', text }));
  const parser = parserFor(rel);
  if (parser && lines.reduce((sum, text) => sum + text.length, 0) < MAX_COLORED) colorHunk(rows, parser);
  return rows;
}

/** Rows belong to `rel`, or to the file named in the last "file" row. */
export function colorRows(rows, rel = '') {
  let left = MAX_COLORED;
  let parser = rel ? parserFor(rel) : null;
  let hunk = [];
  const flush = () => {
    const size = hunk.reduce((sum, row) => sum + row.text.length, 0);
    if (parser && hunk.length && size < left && !hunk.some((row) => row.text.length > LONG_LINE)) {
      colorHunk(hunk, parser);
      left -= size;
    }
    hunk = [];
  };
  for (const row of rows) {
    if (row.type === 'file') {
      flush();
      parser = row.rel ? parserFor(row.rel) : null;
    } else if (row.type === 'hunk') flush();
    else if (row.type !== 'meta') hunk.push(row);
  }
  flush();
  for (const { dels, adds } of changeRuns(rows)) {
    for (let i = 0; i < Math.min(dels.length, adds.length); i++) {
      const words = wordChanges(dels[i].text, adds[i].text);
      if (words) [dels[i].words, adds[i].words] = words;
    }
  }
  return rows;
}
