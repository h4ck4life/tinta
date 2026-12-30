// Unified diff parsing and a small line diff for "compare with previous" views.

export function parseUnifiedDiff(patch) {
  const rows = [];
  let oldLine = 0;
  let newLine = 0;
  for (const raw of (patch || '').replace(/\n$/, '').split('\n')) {
    if (raw.startsWith('diff --git ') || raw.startsWith('index ') || raw.startsWith('--- ') || raw.startsWith('+++ ')) {
      if (raw.startsWith('diff --git ') || raw.startsWith('+++ ')) {
        rows.push({ type: 'file', text: raw });
      }
      continue;
    }
    if (raw.startsWith('new file mode') || raw.startsWith('deleted file mode') || raw.startsWith('old mode') || raw.startsWith('new mode') || raw.startsWith('similarity index') || raw.startsWith('rename from') || raw.startsWith('rename to')) {
      rows.push({ type: 'meta', text: raw });
      continue;
    }
    const hunk = raw.match(/^@@ -(\d+)(?:,\d+)? \+(\d+)(?:,\d+)? @@(.*)$/);
    if (hunk) {
      oldLine = Number(hunk[1]);
      newLine = Number(hunk[2]);
      rows.push({ type: 'hunk', text: raw });
      continue;
    }
    if (raw.startsWith('\\ No newline')) continue;
    if (raw.startsWith('+')) {
      rows.push({ type: 'add', text: raw.slice(1), newNo: newLine++ });
    } else if (raw.startsWith('-')) {
      rows.push({ type: 'del', text: raw.slice(1), oldNo: oldLine++ });
    } else {
      rows.push({ type: 'ctx', text: raw.startsWith(' ') ? raw.slice(1) : raw, oldNo: oldLine++, newNo: newLine++ });
    }
  }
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

export function rowsToHtml(rows) {
  const out = [];
  for (const row of rows) {
    if (row.type === 'file') {
      out.push(`<div class="diff-line file-header"><span class="marker"></span><span class="code">${escapeHtml(row.text)}</span></div>`);
    } else if (row.type === 'hunk') {
      out.push(`<div class="diff-line hunk"><span class="marker"></span><span class="code">${escapeHtml(row.text)}</span></div>`);
    } else if (row.type === 'meta') {
      out.push(`<div class="diff-line file-header"><span class="marker"></span><span class="code">${escapeHtml(row.text)}</span></div>`);
    } else {
      const cls = row.type === 'add' ? ' add' : row.type === 'del' ? ' del' : '';
      const marker = row.type === 'add' ? '+' : row.type === 'del' ? '-' : ' ';
      const no = row.newNo ?? row.oldNo ?? '';
      out.push(`<div class="diff-line${cls}"><span class="ln">${no}</span><span class="marker">${marker}</span><span class="code">${escapeHtml(row.text)}</span></div>`);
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

export function rowsToSplitHtml(rows) {
  const cell = (row, no) => {
    if (!row) return '<div class="diff-cell empty"></div>';
    const cls = row.type === 'ctx' ? '' : ` ${row.type}`;
    const marker = row.type === 'add' ? '+' : row.type === 'del' ? '-' : ' ';
    return `<div class="diff-cell diff-line${cls}"><span class="ln">${no ?? ''}</span><span class="marker">${marker}</span><span class="code">${escapeHtml(row.text)}</span></div>`;
  };
  return pairRows(rows)
    .map((pair) => (pair.full
      ? rowsToHtml([pair.full])
      : `<div class="diff-pair">${cell(pair.left, pair.left?.oldNo)}${cell(pair.right, pair.right?.newNo)}</div>`))
    .join('');
}
