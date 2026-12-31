// Text helpers shared by the editor, saving and language-server edits. No DOM access, so they can
// be unit tested in Node.

/** The editor always works with `\n`; the file's own line ending is put back when saving. */
export function detectEol(text) {
  const crlf = (text.match(/\r\n/g) || []).length;
  const lf = (text.match(/\n/g) || []).length - crlf;
  return crlf > lf ? '\r\n' : '\n';
}

export function hasMixedEol(text) {
  return /\r\n/.test(text) && /(^|[^\r])\n/.test(text);
}

export function toEditorText(text) {
  return text.includes('\r') ? text.replace(/\r\n?/g, '\n') : text;
}

export function toDiskText(text, eol) {
  return eol === '\r\n' ? text.replaceAll('\n', '\r\n') : text;
}

/** The smallest single replacement that turns `before` into `after`, so cursors elsewhere stay put. */
export function minimalChange(before, after) {
  if (before === after) return null;
  let from = 0;
  const max = Math.min(before.length, after.length);
  while (from < max && before.charCodeAt(from) === after.charCodeAt(from)) from++;
  let endA = before.length;
  let endB = after.length;
  while (endA > from && endB > from && before.charCodeAt(endA - 1) === after.charCodeAt(endB - 1)) {
    endA--;
    endB--;
  }
  return { from, to: endA, insert: after.slice(from, endB) };
}

export function positionToOffset(text, pos) {
  let start = 0;
  for (let line = 0; line < pos.line; line++) {
    const next = text.indexOf('\n', start);
    if (next < 0) return text.length;
    start = next + 1;
  }
  const end = text.indexOf('\n', start);
  return Math.min(start + pos.character, end < 0 ? text.length : end);
}

/** Converts language-server edits, all relative to `text`, to ordered editor changes. */
export function editsToChanges(text, edits) {
  const changes = (edits || [])
    .map((edit) => ({
      from: positionToOffset(text, edit.range.start),
      to: positionToOffset(text, edit.range.end),
      insert: toEditorText(edit.newText),
    }))
    .sort((a, b) => a.from - b.from || a.to - b.to); // stable: inserts at one spot keep their order
  const out = [];
  for (const change of changes) {
    const last = out.at(-1);
    if (change.to < change.from || (last && change.from < last.to)) throw new Error('The edits overlap');
    if (last && last.from === last.to && last.from === change.from) {
      last.insert += change.insert;
      last.to = change.to;
    } else {
      out.push(change);
    }
  }
  return out;
}

export function applyChanges(text, changes) {
  let out = '';
  let at = 0;
  for (const change of changes) {
    out += text.slice(at, change.from) + change.insert;
    at = change.to;
  }
  return out + text.slice(at);
}

/** Resolves a relative link from a file in `dir`. Returns null when it points outside the workspace. */
export function resolveRel(dir, href) {
  let path = href.split('#')[0].split('?')[0];
  try {
    path = decodeURIComponent(path);
  } catch {}
  path = path.replaceAll('\\', '/');
  const parts = path.startsWith('/') || !dir ? [] : dir.split('/');
  for (const part of path.split('/')) {
    if (!part || part === '.') continue;
    if (part === '..') {
      if (!parts.length) return null;
      parts.pop();
    } else {
      parts.push(part);
    }
  }
  return parts.length ? parts.join('/') : null;
}

export function hasConflictMarkers(text) {
  return /^<{7}( |$)/m.test(text) && /^>{7}( |$)/m.test(text);
}

/** Heading anchors in the style of GitHub: "Hello, World!" is `hello-world`. */
export function slugify(text) {
  return text.trim().toLowerCase().replace(/[^\p{L}\p{N}\s_-]/gu, '').replace(/\s/g, '-');
}

/**
 * Converts a language-server snippet (`$1`, `${1:name}`, `${1|a,b|}`, `$0`, `$VAR`, `\$`) to the
 * CodeMirror form. Nested placeholders keep only their text.
 */
export function toCodeMirrorSnippet(source) {
  let i = 0;
  const literal = (s) => s.replace(/[{}]/g, '\\$&');
  // Parses up to an unescaped `stop`; returns plain text when `flat`.
  const parse = (stop, flat) => {
    let out = '';
    while (i < source.length) {
      const ch = source[i];
      if (ch === stop) return out;
      if (ch === '\\' && i + 1 < source.length) {
        out += flat ? source[i + 1] : literal(source[i + 1]);
        i += 2;
        continue;
      }
      const simple = ch === '$' && /^\$(\d+|[A-Za-z_]\w*)/.exec(source.slice(i, i + 64));
      if (simple) {
        i += simple[0].length;
        if (!flat && /\d/.test(simple[1])) out += field(simple[1], '');
        continue;
      }
      const open = ch === '$' && /^\$\{(\d+|[A-Za-z_]\w*)/.exec(source.slice(i, i + 64));
      if (open) {
        i += open[0].length;
        let text = '';
        if (source[i] === ':') {
          i++;
          text = parse('}', true);
        } else if (source[i] === '|') {
          const end = source.indexOf('|}', i);
          text = source.slice(i + 1, end < 0 ? undefined : end).split(',')[0];
          i = end < 0 ? source.length : end + 1;
        } else {
          parse('}', true); // a transform, which is not supported
        }
        i++;
        if (flat) out += text;
        else out += /\d/.test(open[1]) ? field(open[1], text) : literal(text);
        continue;
      }
      out += flat ? ch : literal(ch);
      i++;
    }
    return out;
  };
  const field = (number, text) => {
    if (/[{}]/.test(text)) return literal(text);
    if (number === '0') return text ? `\${${text}}` : '${}';
    return text ? `\${${number}:${text}}` : `\${${number}}`;
  };
  return parse(null, false);
}

/** The branch name for what was typed: Git allows no spaces, so they become dashes. */
export function branchName(text) {
  return text.trim().replace(/\s+/g, '-');
}

/** Why Git would refuse a branch name, or an empty string when it is fine. */
export function branchNameProblem(name, existing = []) {
  if (!name) return '';
  if (existing.includes(name)) return `A branch named ${name} already exists`;
  const bad = /[\x00-\x20\x7f~^:?*[\\]|\.\.|@\{/.exec(name);
  if (bad) return `A branch name cannot contain ${bad[0]}`;
  if (name === '@' || name === 'HEAD') return `A branch cannot be named ${name}`;
  if (name.startsWith('-')) return 'A branch name cannot start with -';
  if (/^\/|\/$|\/\//.test(name)) return 'A branch name needs text on both sides of each /';
  if (/(^|\/)\./.test(name)) return 'No part of a branch name can start with a dot';
  if (/\.$/.test(name)) return 'A branch name cannot end with a dot';
  if (/\.lock(\/|$)/.test(name)) return 'No part of a branch name can end with .lock';
  // Git stores branches as files, so a name cannot also be a folder of others.
  const clash = existing.find((other) => other.startsWith(`${name}/`) || name.startsWith(`${other}/`));
  return clash ? `This name conflicts with the branch ${clash}` : '';
}

/** Trailing spaces and a missing last line break, as changes for the editor. */
export function tidyChanges(text, { trim = false, finalNewline = false } = {}) {
  const changes = [];
  if (trim) for (const m of text.matchAll(/[ \t]+$/gm)) changes.push({ from: m.index, to: m.index + m[0].length, insert: '' });
  if (finalNewline && text && !text.endsWith('\n')) changes.push({ from: text.length, to: text.length, insert: '\n' });
  return changes;
}

/** Moves changes made for `before` to `after`, or returns null when that part of the text is gone. */
export function rebaseChanges(changes, before, after) {
  const edit = minimalChange(before, after);
  if (!edit) return changes;
  const shift = edit.insert.length - (edit.to - edit.from);
  const out = [];
  for (const change of changes) {
    if (change.to <= edit.from) out.push(change);
    else if (change.from >= edit.to) out.push({ ...change, from: change.from + shift, to: change.to + shift });
    else return null;
  }
  return out;
}

const MAX_LINE_EDITS = 1000; // past this the files have little in common, so one block says enough

/**
 * What changed between two texts, as blocks of lines: `from` and `to` are zero-based lines of
 * `after` (equal when lines were only removed), and `removed` counts the lines gone from `before`.
 */
export function lineChanges(before, after) {
  if (before === after) return [];
  const a = before.split('\n');
  const b = after.split('\n');
  let start = 0;
  while (start < a.length && start < b.length && a[start] === b[start]) start++;
  let endA = a.length;
  let endB = b.length;
  while (endA > start && endB > start && a[endA - 1] === b[endB - 1]) {
    endA--;
    endB--;
  }
  const n = endA - start;
  const m = endB - start;
  const whole = [{ from: start, to: endB, removed: n }];
  if (!n || !m) return whole;
  // Myers' algorithm: the furthest point reached on each diagonal for a growing number of edits.
  const max = Math.min(n + m, MAX_LINE_EDITS);
  const reach = new Int32Array(2 * max + 3);
  const trace = [];
  let edits = -1;
  for (let d = 0; d <= max && edits < 0; d++) {
    trace.push(reach.slice(max + 1 - d - 1, max + 1 + d + 2));
    for (let k = -d; k <= d; k += 2) {
      const at = max + 1 + k;
      let x = k === -d || (k !== d && reach[at - 1] < reach[at + 1]) ? reach[at + 1] : reach[at - 1] + 1;
      while (x < n && x - k < m && a[start + x] === b[start + x - k]) x++;
      reach[at] = x;
      if (x >= n && x - k >= m) {
        edits = d;
        break;
      }
    }
  }
  if (edits < 0) return whole;
  const blocks = [];
  let x = n;
  let y = m;
  for (let d = edits; d > 0; d--) {
    const old = trace[d]; // the reach before step d, for diagonals -d-1 to d+1
    const get = (k) => old[k + d + 1];
    const k = x - y;
    const down = k === -d || (k !== d && get(k - 1) < get(k + 1));
    const px = down ? get(k + 1) : get(k - 1);
    const py = px - (down ? k + 1 : k - 1);
    // One line was added (down) or removed at (px, py).
    const last = blocks.at(-1);
    const [toX, toY] = down ? [px, py + 1] : [px + 1, py];
    if (last && last.x === toX && last.y === toY) {
      last.x = px;
      last.y = py;
    } else {
      blocks.push({ x: px, y: py, toX, toY });
    }
    x = px;
    y = py;
  }
  return blocks.reverse().map((block) => ({ from: start + block.y, to: start + block.toY, removed: block.toX - block.x }));
}

/** Full paths, which on Windows have backslashes, a drive and no upper or lower case. Paths inside the open folder always have slashes. */
export function fullPaths(windows) {
  const slashes = (path) => (windows ? path.replaceAll('\\', '/') : path);
  const native = (path) => (windows ? path.replaceAll('/', '\\') : path);
  const trim = (path) => slashes(path).replace(/\/+$/, '');
  const same = (path) => (windows ? path.toLowerCase() : path);
  return {
    /** The last part: a file's or folder's own name. */
    name: (path) => trim(path).split('/').pop() || path,
    parent(path) {
      const dir = trim(path).split('/').slice(0, -1).join('/');
      return native(!dir || /^[a-z]:$/i.test(dir) ? `${dir}/` : dir);
    },
    /** The path inside `root`, or null when it is elsewhere. */
    inside(root, path) {
      const start = `${trim(root)}/`;
      return same(slashes(path)).startsWith(same(start)) ? slashes(path).slice(start.length) : null;
    },
    join: (root, rel) => native(`${trim(root)}/${rel}`),
  };
}
