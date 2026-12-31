// How the text is drawn: names colored by what they are, indent guides, the current line, and
// room to scroll past the last line.
import { syntaxTree, getIndentUnit } from '@codemirror/language';
import { countColumn, Prec } from '@codemirror/state';
import { Decoration, EditorView, ViewPlugin } from '@codemirror/view';

// ---------------------------------------------------------------------------
// Names the grammars leave plain
// ---------------------------------------------------------------------------

const NAMES = new Set(['Identifier', 'BoundIdentifier', 'VariableName', 'VariableDefinition']);
const MARKS = new Set(['<', '>', ':']);
const TYPE = Decoration.mark({ class: 'tok-type' });
const META = Decoration.mark({ class: 'tok-meta' });
const PUNCTUATION = Decoration.mark({ class: 'tok-punctuation' });

/** `HashMap` is a type wherever it stands; `LIMIT` and `T` say nothing by themselves. */
export function looksLikeType(name) {
  return /^_*[A-Z]/.test(name) && /[a-z]/.test(name);
}

function markFor(node, state) {
  if (MARKS.has(node.name)) return PUNCTUATION;
  if (!NAMES.has(node.name)) return null;
  const inside = (name) => {
    for (let at = node.node.parent, i = 0; at && i < 4; at = at.parent, i++) if (at.name === name) return true;
    return false;
  };
  if (inside('Decorator') && !inside('ArgList')) return META;
  if (inside('AttributeItem')) return null;
  return looksLikeType(state.sliceDoc(node.from, node.to)) || inside('TypeDef') ? TYPE : null;
}

function nameMarks(view) {
  const marks = [];
  const tree = syntaxTree(view.state);
  for (const { from, to } of view.visibleRanges) {
    tree.iterate({
      from,
      to,
      enter(node) {
        const mark = node.from < node.to && node.node.firstChild === null ? markFor(node, view.state) : null;
        if (mark) marks.push(mark.range(node.from, node.to));
      },
    });
  }
  return Decoration.set(marks, true);
}

/** For languages where a capitalized name is a type by convention. */
export const namedTypes = Prec.highest(ViewPlugin.fromClass(
  class {
    constructor(view) {
      this.decorations = nameMarks(view);
    }

    update(update) {
      if (update.docChanged || update.viewportChanged || syntaxTree(update.state) !== syntaxTree(update.startState)) this.decorations = nameMarks(update.view);
    }
  },
  { decorations: (plugin) => plugin.decorations },
));

// ---------------------------------------------------------------------------
// Indent guides
// ---------------------------------------------------------------------------

const FAR = 200; // how many blank lines to look past

/** How many guides each line from `first` to `last` has. Blank lines take part in the block around them. */
export function guideLevels(state, first, last) {
  const { doc, tabSize } = state;
  const unit = getIndentUnit(state);
  const own = (n) => {
    const { text } = doc.line(n);
    const end = text.search(/\S/);
    return end < 0 ? -1 : Math.ceil(countColumn(text, tabSize, end) / unit);
  };
  const beyond = (n, step) => {
    for (let i = 0; i < FAR && n >= 1 && n <= doc.lines; i++, n += step) {
      const level = own(n);
      if (level >= 0) return level;
    }
    return 0;
  };
  const levels = [];
  let above = null;
  for (let n = first; n <= last; n++) {
    const level = own(n);
    if (level >= 0) {
      above = level;
      levels.push(level);
      continue;
    }
    above ??= beyond(n - 1, -1);
    let end = n;
    while (end < last && own(end + 1) < 0) end++;
    const below = beyond(end + 1, 1);
    const blank = above < below ? above + 1 : below;
    for (; n <= end; n++) levels.push(blank);
    n--;
  }
  return levels;
}

/** The block the cursor is in: its guide, counted from the left, and the lines it covers. */
export function activeGuide(levels, at) {
  if (at < 0 || at >= levels.length) return null;
  const level = Math.max(levels[at], levels[at + 1] > levels[at] ? levels[at] + 1 : 0);
  if (!level) return null;
  let from = levels[at] >= level ? at : at + 1;
  let to = from;
  while (from > 0 && levels[from - 1] >= level) from--;
  while (to < levels.length - 1 && levels[to + 1] >= level) to++;
  return { index: level - 1, from, to };
}

const MOST_GUIDES = 24;

/** One hard-edged gradient, with every hairline on a whole pixel so it stays sharp. */
function guideImage(count, active, step) {
  const stops = [];
  for (let i = 0; i < Math.min(count, MOST_GUIDES); i++) {
    const x = Math.round(i * step);
    const color = i === active ? 'var(--guide-active)' : 'var(--guide)';
    stops.push(`transparent ${x}px, ${color} ${x}px, ${color} ${x + 1}px, transparent ${x + 1}px`);
  }
  return `--guides: linear-gradient(to right, ${stops.join(', ')})`;
}

export const indentGuides = ViewPlugin.fromClass(
  class {
    lines = new Map(); // one decoration for each look, shared by all lines that have it

    constructor(view) {
      this.build(view);
    }

    update(update) {
      const { state, startState, view } = update;
      const lineOf = (s) => s.doc.lineAt(s.selection.main.head).number;
      if (
        update.docChanged ||
        update.viewportChanged ||
        view.defaultCharacterWidth !== this.charWidth ||
        getIndentUnit(state) !== this.unit ||
        (update.selectionSet && lineOf(state) !== lineOf(startState))
      ) this.build(view);
    }

    build(view) {
      const { state } = view;
      const { doc } = state;
      if (view.defaultCharacterWidth !== this.charWidth || getIndentUnit(state) !== this.unit) this.lines.clear();
      this.charWidth = view.defaultCharacterWidth;
      this.unit = getIndentUnit(state);
      const marks = [];
      for (const { from, to } of view.visibleRanges) {
        const first = doc.lineAt(from).number;
        const levels = guideLevels(state, first, doc.lineAt(to).number);
        const active = activeGuide(levels, doc.lineAt(state.selection.main.head).number - first);
        levels.forEach((count, i) => {
          if (!count) return;
          const on = active && i >= active.from && i <= active.to ? active.index : -1;
          const key = `${count}:${on}`;
          if (!this.lines.has(key)) this.lines.set(key, Decoration.line({ attributes: { style: guideImage(count, on, this.unit * this.charWidth) } }));
          marks.push(this.lines.get(key).range(doc.line(first + i).from));
        });
      }
      this.decorations = Decoration.set(marks, true);
    }
  },
  { decorations: (plugin) => plugin.decorations },
);

// ---------------------------------------------------------------------------
// The current line, and room below the last one
// ---------------------------------------------------------------------------

/** A selection already shows where you are, so the current line is only marked without one. */
export const selectionClass = EditorView.editorAttributes.compute(['selection'], (state) => (
  state.selection.ranges.some((range) => !range.empty) ? { class: 'has-selection' } : {}
));

const rooms = new WeakMap();

/** Empty space below the last line, in pixels. It is there only when the text is taller than the editor. */
export function scrollRoom(view) {
  return rooms.get(view.scrollDOM) || 0;
}

export function textFits(view) {
  return view.contentHeight - scrollRoom(view) <= view.scrollDOM.clientHeight;
}

export const roomBelow = ViewPlugin.fromClass(
  class {
    constructor(view) {
      this.measure(view);
    }

    update(update) {
      if (update.geometryChanged) this.measure(update.view);
    }

    measure(view) {
      view.requestMeasure({
        key: this,
        read: () => (textFits(view) ? 0 : Math.round(view.scrollDOM.clientHeight * 0.4)),
        write: (room) => {
          if (room === scrollRoom(view)) return;
          rooms.set(view.scrollDOM, room);
          view.scrollDOM.style.setProperty('--room-below', `${room}px`);
          view.requestMeasure();
        },
      });
    }
  },
);
