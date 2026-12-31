// Unified diff parsing and a small line diff for "compare with previous" views.
import { lineChanges } from './text.js';

/** Git's notes about a file, in plain words. Those that say nothing more become empty. */
function plainNote(raw) {
  if (raw.startsWith('new file mode')) return 'New file';
  if (raw.startsWith('deleted file mode')) return 'Deleted file';
  if (/^(similarity index|dissimilarity index|rename to|copy to|old mode) /.test(raw)) return '';
  if (/^(Binary files .* differ|GIT binary patch)$/.test(raw)) return 'Not a text file, so there are no lines to show';
  if (raw.startsWith('new mode ')) return raw.endsWith('755') ? 'Can now be run as a program' : 'Can no longer be run as a program';
  return raw.replace(/^rename from /, 'Moved from ').replace(/^copy from /, 'Copied from ');
}

/** The runs of removed lines with the added lines that take their place. */
export function changeRuns(rows) {
  const runs = [];
  let run = null;
  for (const row of rows) {
    if (row.type !== 'del' && row.type !== 'add') run = null;
    else {
      if (!run || (row.type === 'del' && run.adds.length)) runs.push((run = { dels: [], adds: [] }));
      run[row.type === 'del' ? 'dels' : 'adds'].push(row);
    }
  }
  return runs;
}

/** What differs between two lines, as `[[from, to]]` for each; null when they have little in common. */
export function wordChanges(before, after) {
  if (before === after || before.length + after.length > 4000) return null;
  const split = (text) => text.match(/[\p{L}\p{N}_]+|\s+|[^\p{L}\p{N}_\s]/gu) || [];
  const a = split(before);
  const b = split(after);
  const ends = (words) => words.reduce((all, word) => [...all, all.at(-1) + word.length], [0]);
  const [endsA, endsB] = [ends(a), ends(b)];
  const old = [];
  const now = [];
  let shift = 0; // how much further words are along in `before`
  for (const { from, to, removed } of lineChanges(a.join('\n'), b.join('\n'))) {
    const at = from + shift;
    if (removed) old.push([endsA[at], endsA[at + removed]]);
    if (to > from) now.push([endsB[from], endsB[to]]);
    shift += removed - (to - from);
  }
  const letters = (text) => text.replace(/\s/g, '').length;
  const changed = (text, ranges) => ranges.reduce((sum, [from, to]) => sum + letters(text.slice(from, to)), 0);
  const kept = Math.min(letters(before) - changed(before, old), letters(after) - changed(after, now));
  return kept * 2.5 < Math.max(letters(before), letters(after)) ? null : [old, now];
}

export const LONG_LINE = 2000; // characters; only generated files go further, and nobody reads those

/** The text of a row with its colors. */
export function codeHtml({ text, marks = [], words = [] }) {
  if (text.length > LONG_LINE) return `${escapeHtml(text.slice(0, LONG_LINE))}<span class="long-line"> … ${(text.length - LONG_LINE).toLocaleString()} more characters</span>`;
  if (!marks.length && !words.length) return escapeHtml(text);
  const cuts = [...new Set([0, text.length, ...marks.flatMap(([a, b]) => [a, b]), ...words.flat()])].sort((x, y) => x - y);
  let out = '';
  let m = 0;
  let w = 0;
  const byStart = [...marks].sort((x, y) => x[0] - y[0]);
  for (let i = 0; i + 1 < cuts.length; i++) {
    const [from, to] = [cuts[i], cuts[i + 1]];
    while (m < byStart.length && byStart[m][1] <= from) m++;
    while (w < words.length && words[w][1] <= from) w++;
    const cls = [byStart[m]?.[0] <= from ? byStart[m][2] : '', words[w]?.[0] <= from ? 'word' : ''].filter(Boolean).join(' ');
    const piece = escapeHtml(text.slice(from, to));
    out += cls ? `<span class="${cls}">${piece}</span>` : piece;
  }
  return out;
}

/** The number of a line; where the line still exists, pressing it opens the file there. */
function numberHtml(no, opens) {
  return opens ? `<span class="ln" data-click="diff-line" data-line="${opens}" title="Open the file here">${no ?? ''}</span>` : `<span class="ln">${no ?? ''}</span>`;
}

/** Rows keep `line`, their index in the patch, so single lines can be staged. */
export function parseUnifiedDiff(patch) {
  const rows = [];
  let oldLine = 0;
  let newLine = 0;
  // Lines still owed to the current hunk. Only they are content, even when they look like headers.
  let named = false;
  let oldLeft = 0;
  let newLeft = 0;
  (patch || '').replace(/\n$/, '').split('\n').forEach((raw, line) => {
    if (raw.startsWith('\\')) return;
    if (oldLeft > 0 || newLeft > 0) {
      const text = raw.slice(1);
      if (raw[0] === '+') {
        newLeft--;
        rows.push({ type: 'add', text, newNo: newLine++, line });
      } else if (raw[0] === '-') {
        oldLeft--;
        rows.push({ type: 'del', text, oldNo: oldLine++, line });
      } else {
        oldLeft--;
        newLeft--;
        rows.push({ type: 'ctx', text, oldNo: oldLine++, newNo: newLine++, line });
      }
      return;
    }
    const hunk = raw.match(/^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@/);
    if (hunk) {
      oldLine = Number(hunk[1]);
      oldLeft = Number(hunk[2] ?? 1);
      newLine = Number(hunk[3]);
      newLeft = Number(hunk[4] ?? 1);
      rows.push({ type: 'hunk', text: raw, line });
    } else if (raw.startsWith('diff --git ')) {
      named = true;
      rows.push({ type: 'file', text: raw, rel: raw.replace(/^diff --git a\/.* b\//, '') });
    } else if (raw.startsWith('+++ ')) {
      if (!named) rows.push({ type: 'file', text: raw }); // "diff --git" has named the file already
    } else if (raw && !raw.startsWith('index ') && !raw.startsWith('--- ')) {
      // Mode changes, renames and "Binary files differ".
      const text = plainNote(raw);
      if (text) rows.push({ type: 'meta', text });
    }
  });
  return rows;
}

export function escapeHtml(text) {
  return String(text ?? '')
    .replaceAll('&', '&amp;')
    .replaceAll('<', '&lt;')
    .replaceAll('>', '&gt;')
    .replaceAll('"', '&quot;')
    .replaceAll("'", '&#39;');
}

function diffOps(a, b) {
  // Classic LCS table for moderate files; falls back to replace-all for huge inputs.
  const n = a.length;
  const m = b.length;
  if (n * m > 4_000_000) {
    return [
      ...a.map((line) => ({ type: 'del', text: line })),
      ...b.map((line) => ({ type: 'add', text: line })),
    ];
  }
  const dp = new Array(n + 1);
  for (let i = 0; i <= n; i++) dp[i] = new Uint32Array(m + 1);
  for (let i = n - 1; i >= 0; i--) {
    for (let j = m - 1; j >= 0; j--) {
      dp[i][j] = a[i] === b[j] ? dp[i + 1][j + 1] + 1 : Math.max(dp[i + 1][j], dp[i][j + 1]);
    }
  }
  const ops = [];
  let i = 0;
  let j = 0;
  while (i < n && j < m) {
    if (a[i] === b[j]) {
      ops.push({ type: 'ctx', text: a[i] });
      i++;
      j++;
    } else if (dp[i + 1][j] >= dp[i][j + 1]) {
      ops.push({ type: 'del', text: a[i++] });
    } else {
      ops.push({ type: 'add', text: b[j++] });
    }
  }
  while (i < n) ops.push({ type: 'del', text: a[i++] });
  while (j < m) ops.push({ type: 'add', text: b[j++] });
  return ops;
}

export function buildUnifiedDiff(oldText, newText, oldLabel, newLabel) {
  if (oldText === newText) {
    return { empty: true, patch: '', rows: [] };
  }
  const oldLines = oldText === '' ? [] : oldText.replace(/\n$/, '').split('\n');
  const newLines = newText === '' ? [] : newText.replace(/\n$/, '').split('\n');
  const ops = diffOps(oldLines, newLines);
  const rows = [];
  rows.push({ type: 'file', text: `--- ${oldLabel}` });
  rows.push({ type: 'file', text: `+++ ${newLabel}` });
  rows.push({ type: 'hunk', text: `@@ -1,${oldLines.length} +1,${newLines.length} @@` });
  let oldNo = 1;
  let newNo = 1;
  const patchLines = [`--- ${oldLabel}`, `+++ ${newLabel}`, `@@ -1,${oldLines.length} +1,${newLines.length} @@`];
  for (const op of ops) {
    if (op.type === 'ctx') {
      rows.push({ type: 'ctx', text: op.text, oldNo: oldNo++, newNo: newNo++ });
      patchLines.push(' ' + op.text);
    } else if (op.type === 'del') {
      rows.push({ type: 'del', text: op.text, oldNo: oldNo++ });
      patchLines.push('-' + op.text);
    } else {
      rows.push({ type: 'add', text: op.text, newNo: newNo++ });
      patchLines.push('+' + op.text);
    }
  }
  return { empty: false, patch: patchLines.join('\n') + '\n', rows };
}

/**
 * `pick` makes changed lines selectable: `{ selected: Set<line>, actions: [[action, label]] }`.
 * The actions appear on every hunk header.
 */
function lineAttrs(row, pick) {
  if (!pick || (row.type !== 'add' && row.type !== 'del')) return ['', ''];
  const on = pick.selected.has(row.line);
  return [on ? ' picked' : '', ` data-patch-line="${row.line}" role="checkbox" aria-checked="${on}" tabindex="0"`];
}

/** Where a comment on this line would go; pressing the number starts one. */
function commentHtml(row, no, notes) {
  const { side, line } = notes.point(row);
  return `<span class="ln comment-ln" role="button" data-click="pull-line" data-side="${side}" data-line="${line}" title="Comment on this line. Drag to comment on several.">${no ?? ''}</span>`;
}

/**
 * `notes` adds comments: `{ point(row), marked: Set<row>, after(row) }`, where `after` is the HTML
 * that goes below a row.
 */
export function rowsToHtml(rows, pick = null, notes = null) {
  const out = [];
  for (const row of rows) {
    if (row.type === 'hunk') {
      const actions = (pick?.actions || [])
        .map(([action, label]) => `<button class="hunk-action" data-action="${action}" data-hunk="${row.line}">${escapeHtml(label)}</button>`)
        .join('');
      out.push(`<div class="diff-line hunk"><span class="marker"></span><span class="code">${escapeHtml(row.text)}</span>${actions}</div>`);
    } else if (row.type === 'file' || row.type === 'meta') {
      const text = row.type === 'file' ? row.text.replace(/^diff --git a\/.* b\//, '') : row.text;
      out.push(`<div class="diff-line ${row.type === 'file' ? 'file-header' : 'file-note'}"${row.rel ? ` data-rel="${escapeHtml(row.rel)}"` : ''}><span class="code">${escapeHtml(text)}</span></div>`);
    } else {
      const [picked, attrs] = lineAttrs(row, pick);
      const cls = row.type === 'ctx' ? '' : ` ${row.type}`;
      const marker = row.type === 'add' ? '+' : row.type === 'del' ? '-' : ' ';
      const no = row.newNo ?? row.oldNo ?? '';
      out.push(`<div class="diff-line${cls}${picked}${notes?.marked.has(row) ? ' noted' : ''}"${attrs}>${notes ? commentHtml(row, no, notes) : numberHtml(no, attrs ? 0 : row.newNo)}<span class="marker">${marker}</span><span class="code">${codeHtml(row)}</span></div>`);
      if (notes) out.push(notes.after(row));
    }
  }
  return out.join('');
}

/** Pairs each run of deletions with the additions that follow it: `{ left, right }` or `{ full }`. */
export function pairRows(rows) {
  const out = [];
  let dels = [];
  let adds = [];
  const flush = () => {
    for (let i = 0; i < Math.max(dels.length, adds.length); i++) {
      out.push({ left: dels[i] ?? null, right: adds[i] ?? null });
    }
    dels = [];
    adds = [];
  };
  for (const row of rows) {
    if (row.type === 'del') {
      if (adds.length) flush();
      dels.push(row);
    } else if (row.type === 'add') {
      adds.push(row);
    } else {
      flush();
      out.push(row.type === 'ctx' ? { left: row, right: row } : { full: row });
    }
  }
  flush();
  return out;
}

export function rowsToSplitHtml(rows, pick = null, notes = null) {
  const cell = (row, no) => {
    if (!row) return '<div class="diff-cell empty"></div>';
    const [picked, attrs] = lineAttrs(row, pick);
    const cls = row.type === 'ctx' ? '' : ` ${row.type}`;
    const marker = row.type === 'add' ? '+' : row.type === 'del' ? '-' : ' ';
    return `<div class="diff-cell diff-line${cls}${picked}${notes?.marked.has(row) ? ' noted' : ''}"${attrs}>${notes ? commentHtml(row, no, notes) : numberHtml(no, attrs ? 0 : row.newNo)}<span class="marker">${marker}</span><span class="code">${codeHtml(row)}</span></div>`;
  };
  return pairRows(rows)
    .map((pair) => (pair.full
      ? rowsToHtml([pair.full], pick)
      : `<div class="diff-pair">${cell(pair.left, pair.left?.oldNo)}${cell(pair.right, pair.right?.newNo)}</div>${notes ? [...new Set([pair.left, pair.right])].map((row) => (row ? notes.after(row) : '')).join('') : ''}`))
    .join('');
}
