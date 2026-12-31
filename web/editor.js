// CodeMirror 6 editor integration for Tinta.
import { EditorSelection, EditorState, Compartment, Facet, RangeSet, StateEffect, StateField } from '@codemirror/state';
import {
  EditorView,
  keymap,
  lineNumbers,
  highlightActiveLineGutter,
  highlightSpecialChars,
  drawSelection,
  dropCursor,
  rectangularSelection,
  crosshairCursor,
  Decoration,
  gutter,
  GutterMarker,
  activateHover,
  closeHoverTooltips,
  hasHoverTooltips,
  hoverTooltip,
  showTooltip,
  tooltips,
  ViewPlugin,
} from '@codemirror/view';
import {
  defaultKeymap,
  history,
  historyKeymap,
  indentWithTab,
} from '@codemirror/commands';
import {
  syntaxHighlighting,
  HighlightStyle,
  indentOnInput,
  bracketMatching,
  codeFolding,
  foldGutter,
  foldKeymap,
  foldable,
  foldedRanges,
  foldEffect,
  ensureSyntaxTree,
  indentUnit,
  Language,
  LanguageSupport,
  StreamLanguage,
} from '@codemirror/language';
import { tags as t } from '@lezer/highlight';
import {
  autocompletion,
  closeBrackets,
  closeBracketsKeymap,
  completionKeymap,
} from '@codemirror/autocomplete';
import { getSearchQuery, highlightSelectionMatches, search, searchKeymap, searchPanelOpen } from '@codemirror/search';
import { setDiagnostics } from '@codemirror/lint';

import { javascript } from '@codemirror/lang-javascript';
import { json } from '@codemirror/lang-json';
import { python } from '@codemirror/lang-python';
import { rust } from '@codemirror/lang-rust';
import { cpp } from '@codemirror/lang-cpp';
import { java } from '@codemirror/lang-java';
import { go } from '@codemirror/lang-go';
import { html } from '@codemirror/lang-html';
import { css } from '@codemirror/lang-css';
import { xml } from '@codemirror/lang-xml';
import { yaml } from '@codemirror/lang-yaml';
import { markdown } from '@codemirror/lang-markdown';
import { sql } from '@codemirror/lang-sql';

import { toml } from '@codemirror/legacy-modes/mode/toml';
import { shell } from '@codemirror/legacy-modes/mode/shell';
import { ruby } from '@codemirror/legacy-modes/mode/ruby';
import { csharp, dart, kotlin, objectiveC, scala } from '@codemirror/legacy-modes/mode/clike';
import { cmake } from '@codemirror/legacy-modes/mode/cmake';
import { elm } from '@codemirror/legacy-modes/mode/elm';
import { erlang } from '@codemirror/legacy-modes/mode/erlang';
import { groovy } from '@codemirror/legacy-modes/mode/groovy';
import { julia } from '@codemirror/legacy-modes/mode/julia';
import { fSharp, oCaml } from '@codemirror/legacy-modes/mode/mllike';
import { nginx } from '@codemirror/legacy-modes/mode/nginx';
import { php } from '@codemirror/lang-php';
import { lua } from '@codemirror/legacy-modes/mode/lua';
import { haskell } from '@codemirror/legacy-modes/mode/haskell';
import { dockerFile } from '@codemirror/legacy-modes/mode/dockerfile';
import { properties } from '@codemirror/legacy-modes/mode/properties';
import { powerShell } from '@codemirror/legacy-modes/mode/powershell';
import { clojure } from '@codemirror/legacy-modes/mode/clojure';
import { protobuf } from '@codemirror/legacy-modes/mode/protobuf';
import { r } from '@codemirror/legacy-modes/mode/r';
import { perl } from '@codemirror/legacy-modes/mode/perl';
import { swift } from '@codemirror/legacy-modes/mode/swift';
import { icon } from './icons.js';

export const highlightStyle = HighlightStyle.define([
  { tag: [t.keyword, t.controlKeyword, t.operatorKeyword, t.modifier, t.moduleKeyword], color: 'var(--syn-keyword)' },
  { tag: [t.string, t.special(t.string), t.docString], color: 'var(--syn-string)' },
  { tag: [t.regexp, t.escape], color: 'var(--syn-number)' },
  { tag: [t.number, t.bool, t.null, t.atom], color: 'var(--syn-number)' },
  { tag: [t.comment, t.lineComment, t.blockComment, t.docComment], color: 'var(--syn-comment)', fontStyle: 'italic' },
  { tag: [t.function(t.variableName), t.function(t.propertyName), t.macroName], color: 'var(--syn-function)' },
  { tag: [t.typeName, t.className, t.namespace], color: 'var(--syn-type)' },
  { tag: [t.tagName], color: 'var(--syn-tag)' },
  { tag: [t.attributeName, t.attributeValue], color: 'var(--syn-attr)' },
  { tag: [t.propertyName], color: 'var(--syn-property)' },
  { tag: [t.variableName, t.definition(t.variableName)], color: 'var(--syn-variable)' },
  { tag: [t.heading], color: 'var(--syn-heading)', fontWeight: '600' },
  { tag: [t.link, t.url], color: 'var(--syn-link)', textDecoration: 'underline' },
  { tag: [t.emphasis], fontStyle: 'italic' },
  { tag: [t.strong], fontWeight: '700' },
  { tag: [t.quote], color: 'var(--syn-comment)' },
  { tag: [t.meta, t.processingInstruction], color: 'var(--syn-comment)' },
  { tag: [t.invalid], color: 'var(--danger)' },
  { tag: [t.operator, t.punctuation, t.bracket], color: 'var(--syn-punctuation)' },
]);

// Files known by their name, and the names Markdown uses for code.
const LANGUAGE_NAMES = {
  dockerfile: 'dockerfile', containerfile: 'dockerfile', makefile: 'sh', gnumakefile: 'sh', justfile: 'sh', gemfile: 'rb', rakefile: 'rb',
  jenkinsfile: 'groovy', 'cmakelists.txt': 'cmake', 'nginx.conf': 'nginx', '.bashrc': 'sh', '.zshrc': 'sh', '.profile': 'sh',
  '.gitconfig': 'ini', '.editorconfig': 'ini', '.env': 'ini',
};
const CODE_NAMES = {
  javascript: 'js', typescript: 'ts', python: 'py', rust: 'rs', golang: 'go', shell: 'sh', console: 'sh', 'c++': 'cpp', csharp: 'cs', 'c#': 'cs',
  kotlin: 'kt', ruby: 'rb', haskell: 'hs', powershell: 'ps1', perl: 'pl', docker: 'dockerfile', make: 'sh', makefile: 'sh', objc: 'm', clojure: 'clj', ocaml: 'ml',
};

function languageKey(rel) {
  const name = rel.split('/').pop().toLowerCase();
  return LANGUAGE_NAMES[name] || (/^dockerfile\./.test(name) ? 'dockerfile' : name.includes('.') ? name.split('.').pop() : '');
}

/** The language of a fenced code block in Markdown. */
function languageForFence(info) {
  const name = /^[^\s{,]*/.exec(info)[0].toLowerCase();
  const found = name && languageForKey(CODE_NAMES[name] || name);
  return found instanceof LanguageSupport ? found.language : found instanceof Language ? found : null;
}

export function languageForRel(rel) {
  return languageForKey(languageKey(rel));
}

function languageForKey(ext) {
  switch (ext) {
    case 'cs':
      return StreamLanguage.define(csharp);
    case 'dart':
      return StreamLanguage.define(dart);
    case 'scala':
    case 'sbt':
      return StreamLanguage.define(scala);
    case 'm':
    case 'mm':
      return StreamLanguage.define(objectiveC);
    case 'cmake':
      return StreamLanguage.define(cmake);
    case 'elm':
      return StreamLanguage.define(elm);
    case 'erl':
      return StreamLanguage.define(erlang);
    case 'groovy':
    case 'gradle':
      return StreamLanguage.define(groovy);
    case 'jl':
      return StreamLanguage.define(julia);
    case 'ml':
    case 'mli':
      return StreamLanguage.define(oCaml);
    case 'fs':
    case 'fsx':
      return StreamLanguage.define(fSharp);
    case 'nginx':
      return StreamLanguage.define(nginx);
    case 'php':
      return php();
    case 'js':
    case 'mjs':
    case 'cjs':
      return javascript();
    case 'jsx':
      return javascript({ jsx: true });
    case 'ts':
      return javascript({ typescript: true });
    case 'tsx':
      return javascript({ typescript: true, jsx: true });
    case 'json':
    case 'jsonc':
      return json();
    case 'py':
      return python();
    case 'rs':
      return rust();
    case 'c':
    case 'h':
    case 'cc':
    case 'cpp':
    case 'cxx':
    case 'hpp':
    case 'hh':
      return cpp();
    case 'java':
      return java();
    case 'go':
      return go();
    case 'html':
    case 'htm':
    case 'vue':
    case 'svelte':
      return html();
    case 'css':
    case 'scss':
      return css();
    case 'xml':
    case 'svg':
      return xml();
    case 'yaml':
    case 'yml':
      return yaml();
    case 'md':
    case 'markdown':
    case 'mdx':
      return markdown({ codeLanguages: languageForFence });
    case 'sql':
      return sql();
    case 'toml':
      return StreamLanguage.define(toml);
    case 'sh':
    case 'bash':
    case 'zsh':
      return StreamLanguage.define(shell);
    case 'rb':
      return StreamLanguage.define(ruby);
    case 'kt':
    case 'kts':
      return StreamLanguage.define(kotlin);
    case 'lua':
      return StreamLanguage.define(lua);
    case 'hs':
      return StreamLanguage.define(haskell);
    case 'dockerfile':
      return StreamLanguage.define(dockerFile);
    case 'properties':
    case 'ini':
    case 'conf':
      return StreamLanguage.define(properties);
    case 'ps1':
      return StreamLanguage.define(powerShell);
    case 'clj':
      return StreamLanguage.define(clojure);
    case 'proto':
      return StreamLanguage.define(protobuf);
    case 'r':
      return StreamLanguage.define(r);
    case 'pl':
      return StreamLanguage.define(perl);
    case 'swift':
      return StreamLanguage.define(swift);
    case 'diff':
    case 'patch':
      return StreamLanguage.define({
        token(stream) {
          if (stream.sol()) {
            const ch = stream.peek();
            if (ch === '+' || ch === '-' || ch === '@') {
              stream.skipToEnd();
              return ch === '+' ? 'inserted' : ch === '-' ? 'deleted' : 'meta';
            }
          }
          stream.skipToEnd();
          return null;
        },
      });
    default:
      return [];
  }
}

export function extensionOf(rel) {
  const name = rel.split('/').pop() || '';
  const dot = name.lastIndexOf('.');
  return dot > 0 ? name.slice(dot + 1).toLowerCase() : '';
}

export function isRasterImage(rel) {
  return ['png', 'jpg', 'jpeg', 'gif', 'webp', 'bmp', 'ico'].includes(extensionOf(rel));
}

export function isSvg(rel) {
  return extensionOf(rel) === 'svg';
}

export function isMarkdown(rel) {
  return ['md', 'markdown', 'mdx'].includes(extensionOf(rel));
}

export function isDiagram(rel) {
  return ['mmd', 'mermaid'].includes(extensionOf(rel));
}

export function isImageTab(rel) {
  return isRasterImage(rel) || isSvg(rel);
}

export function isTextTab(rel) {
  return !isRasterImage(rel);
}

export function applyDiagnosticsToView(view, diagnostics, rel) {
  if (!view) return;
  const doc = view.state.doc;
  const list = [];
  for (const d of diagnostics || []) {
    const line = doc.line(Math.min(Math.max(1, (d.range?.start?.line ?? 0) + 1), doc.lines));
    const endLine = doc.line(Math.min(Math.max(1, (d.range?.end?.line ?? 0) + 1), doc.lines));
    const from = Math.min(line.to, line.from + utf16ToOffset(line.text, d.range?.start?.character ?? 0));
    const to = Math.min(endLine.to, endLine.from + utf16ToOffset(endLine.text, d.range?.end?.character ?? 0));
    let severity = 'info';
    if (d.severity === 'error') severity = 'error';
    else if (d.severity === 'warning') severity = 'warning';
    list.push({
      from: Math.min(from, doc.length),
      to: Math.max(from, Math.min(to, doc.length)),
      severity,
      message: d.message,
      source: d.source || 'lsp',
    });
  }
  view.dispatch(setDiagnostics(view.state, list));
}

function utf16ToOffset(text, units) {
  let count = 0;
  for (let i = 0; i < text.length; i++) {
    if (count >= units) return i;
    const cp = text.codePointAt(i);
    count += cp > 0xffff ? 2 : 1;
    if (cp > 0xffff) i++;
  }
  return text.length;
}

// Settings that can change while a file is open. Reconfiguring keeps the undo history and folds.
const wrapComp = new Compartment();
const indentComp = new Compartment();
const languageComp = new Compartment();

const wrapExtension = (wordWrap) => (wordWrap ? EditorView.lineWrapping : []);
const indentExtension = (width, useTabs) => [
  EditorState.tabSize.of(width || 4),
  indentUnit.of(useTabs ? '\t' : ' '.repeat(width || 4)),
];

export function settingsEffects({ wordWrap, indentWidth, useTabs }) {
  return [wrapComp.reconfigure(wrapExtension(wordWrap)), indentComp.reconfigure(indentExtension(indentWidth, useTabs))];
}

export function languageEffects(rel) {
  return languageComp.reconfigure(languageForRel(rel));
}

/** First line (0-based) of every folded range. */
export function foldedLines(state) {
  const lines = [];
  foldedRanges(state).between(0, state.doc.length, (from) => {
    lines.push(state.doc.lineAt(from).number - 1);
  });
  return lines;
}

export function foldLinesEffects(state, lines) {
  if (!lines?.length) return [];
  ensureSyntaxTree(state, state.doc.length, 200);
  return lines.flatMap((n) => {
    if (n + 1 > state.doc.lines) return [];
    const line = state.doc.line(n + 1);
    const range = foldable(state, line.from, line.to);
    return range ? [foldEffect.of(range)] : [];
  });
}

// What each kind of completion is called, its badge, and its color group.
const COMPLETION_KINDS = {
  method: ['method', 'M', 'call'],
  fn: ['function', 'ƒ', 'call'],
  constructor: ['constructor', 'C', 'call'],
  property: ['property', 'P', 'member'],
  field: ['field', 'F', 'member'],
  event: ['event', 'E', 'member'],
  var: ['variable', 'V', 'value'],
  value: ['value', 'V', 'value'],
  const: ['constant', 'K', 'value'],
  'enum member': ['enum member', 'K', 'value'],
  class: ['class', 'C', 'type'],
  struct: ['struct', 'S', 'type'],
  interface: ['interface', 'I', 'type'],
  trait: ['trait', 'T', 'type'],
  enum: ['enum', 'E', 'type'],
  type: ['type', 'T', 'type'],
  'type parameter': ['type parameter', 'T', 'type'],
  module: ['module', '{}', 'type'],
  mod: ['module', '{}', 'type'],
  keyword: ['keyword', 'k', 'keyword'],
  operator: ['operator', '±', 'keyword'],
  snippet: ['snippet', '⋯', 'keyword'],
};

function kindElement(className, type, badge) {
  const [name, letter, group] = COMPLETION_KINDS[type] || [type === 'text' ? 'word' : type || '', 'a', 'other'];
  const el = document.createElement('span');
  el.className = `${className} kind-${group}`;
  el.textContent = badge ? letter : name;
  if (badge) el.setAttribute('aria-hidden', 'true'); // the name is read out instead
  return el;
}

const findPhrases = EditorState.phrases.of({
  next: 'Next', previous: 'Previous', all: 'Select all', 'match case': 'Match case', regexp: 'Regex', 'by word': 'Whole word', replace: 'Replace', 'replace all': 'Replace all',
});

/** Shows or hides the second row of the find bar, where text is replaced. */
export function setReplaceOpen(view, open) {
  addReplaceToggle(view);
  const panel = view.dom.querySelector('.cm-search');
  panel?.classList.toggle('replacing', open);
  panel?.querySelector('.replace-toggle')?.setAttribute('aria-expanded', open);
}

function addReplaceToggle(view) {
  const panel = view.dom.querySelector('.cm-search');
  if (!panel?.querySelector('[name="replace"]') || panel.querySelector('.replace-toggle')) return;
  const toggle = document.createElement('button');
  toggle.type = 'button';
  toggle.className = 'replace-toggle';
  toggle.title = 'Replace';
  toggle.setAttribute('aria-label', 'Replace');
  toggle.setAttribute('aria-expanded', 'false');
  toggle.innerHTML = icon('chevron');
  toggle.onclick = () => {
    setReplaceOpen(view, !panel.classList.contains('replacing'));
    if (panel.classList.contains('replacing')) panel.querySelector('[name="replace"]').focus();
  };
  panel.prepend(toggle);
}

const MOST_COUNTED = 1000;

/** Shows "3 of 12" in the find bar. Counts once typing pauses, and stops at `MOST_COUNTED`. */
const findCount = ViewPlugin.fromClass(
  class {
    constructor(view) {
      this.view = view;
      this.query = null;
      this.schedule();
    }

    update(update) {
      if (!searchPanelOpen(update.state)) {
        this.query = null;
        return;
      }
      const query = getSearchQuery(update.state);
      if (this.query && query.eq(this.query) && !update.docChanged && !update.selectionSet) return;
      this.query = query;
      this.schedule();
    }

    schedule() {
      clearTimeout(this.timer);
      this.timer = setTimeout(() => this.show(), 60);
    }

    show() {
      const { state } = this.view;
      const field = this.view.dom.querySelector('.cm-search [name="search"]');
      if (!field) return;
      addReplaceToggle(this.view);
      let el = this.view.dom.querySelector('.find-count');
      if (!el) {
        el = document.createElement('span');
        el.className = 'find-count';
        el.setAttribute('role', 'status');
        field.after(el);
      }
      const query = getSearchQuery(state);
      if (!query.search || !query.valid) {
        el.textContent = query.search ? 'Not valid' : '';
        return;
      }
      const { from, to } = state.selection.main;
      let total = 0;
      let current = 0;
      const cursor = query.getCursor(state);
      for (let next = cursor.next(); !next.done && total < MOST_COUNTED; next = cursor.next()) {
        total++;
        if (next.value.from === from && next.value.to === to) current = total;
      }
      const all = total === MOST_COUNTED ? `${total}+` : total;
      el.textContent = !total ? 'No results' : current ? `${current} of ${all}` : `${all} found`;
    }

    destroy() {
      clearTimeout(this.timer);
    }
  },
);

const flashLine = StateEffect.define();
const flashPlugin = ViewPlugin.fromClass(
  class {
    decorations = Decoration.none;
    odd = false;
    update(update) {
      this.decorations = this.decorations.map(update.changes);
      for (const tr of update.transactions) {
        for (const effect of tr.effects) {
          if (!effect.is(flashLine)) continue;
          clearTimeout(this.timer);
          if (effect.value == null) {
            this.decorations = Decoration.none;
            continue;
          }
          // Two names for one animation, so showing the same line again restarts it.
          this.odd = !this.odd;
          const mark = Decoration.line({ class: `cm-flash-${this.odd ? 'a' : 'b'}` });
          this.decorations = Decoration.set(mark.range(update.state.doc.lineAt(effect.value).from));
          this.timer = setTimeout(() => update.view.dispatch({ effects: flashLine.of(null) }), 1600);
        }
      }
    }
    destroy() {
      clearTimeout(this.timer);
    }
  },
  { decorations: (plugin) => plugin.decorations },
);

/** Selects a range and shows it, centered unless it is already comfortably in view. */
export function revealRange(view, from, to, center) {
  const range = EditorSelection.range(from, to);
  const margin = view.defaultLineHeight * 2;
  let y = 'center';
  if (!center) {
    const at = view.coordsAtPos(from);
    const box = view.scrollDOM.getBoundingClientRect();
    if (at && at.top >= box.top + margin && at.bottom <= box.bottom - margin) y = 'nearest';
  }
  view.dispatch({
    selection: range,
    effects: [EditorView.scrollIntoView(range, { y, xMargin: 60 }), flashLine.of(from)],
  });
}

export function createTabState({ text, rel, wordWrap, indentWidth, useTabs, callbacks, coverageComp }) {
  const extensions = [
    lineNumbers({
      formatNumber: (n) => String(n),
    }),
    changeMarkers(callbacks.onChangeMarker),
    highlightActiveLineGutter(),
    highlightSpecialChars(),
    history(),
    foldGutter({
      openText: '▾',
      closedText: '▸',
    }),
    codeFolding({
      placeholderDOM(view, unfold) {
        const el = document.createElement('span');
        el.className = 'cm-foldPlaceholder';
        el.textContent = '…';
        el.title = 'Unfold';
        el.setAttribute('aria-label', 'folded code');
        // Unfold on mousedown: it moves the cursor and redraws the line, so WebKit never sees a click.
        el.onmousedown = (event) => {
          if (event.button !== 0) return;
          event.preventDefault();
          event.stopPropagation();
          unfold(event);
          view.focus();
        };
        return el;
      },
    }),
    drawSelection(),
    dropCursor(),
    EditorState.allowMultipleSelections.of(true),
    indentOnInput(),
    syntaxHighlighting(highlightStyle),
    bracketMatching(),
    closeBrackets(),
    rectangularSelection(),
    crosshairCursor(),
    highlightSelectionMatches(),
    search({ top: true }),
    findPhrases,
    findCount,
    autocompletion({
      // Separate sources, so a slow language server never holds back the built-in suggestions.
      override: callbacks.completionSources || [],
      activateOnTyping: true,
      defaultKeymap: true,
      icons: false,
      optionClass: (completion) => (completion.deprecated ? 'completion-deprecated' : ''),
      addToOptions: [
        { position: 20, render: ({ type }) => kindElement('completion-icon', type, true) },
        { position: 90, render: ({ type }) => kindElement('completion-kind', type, false) },
      ],
      maxRenderedOptions: 80,
    }),
    EditorView.contentAttributes.of({ 'aria-label': `Editor, ${rel}` }),
    popovers(callbacks.hover),
    flashPlugin,
    keymap.of([
      ...(callbacks.keymap || []),
      indentWithTab,
      ...closeBracketsKeymap,
      ...defaultKeymap,
      ...searchKeymap,
      ...historyKeymap,
      ...foldKeymap,
      ...completionKeymap,
    ]),
    languageComp.of(languageForRel(rel)),
    wrapComp.of(wrapExtension(wordWrap)),
    indentComp.of(indentExtension(indentWidth, useTabs)),
    coverageComp.of([]),
    EditorView.updateListener.of((update) => {
      if (update.docChanged) callbacks.onChange?.(update);
      if (update.selectionSet || update.docChanged) callbacks.onCursor?.(update);
      if (update.focusChanged && update.view.hasFocus) callbacks.onFocus?.(update);
      callbacks.onState?.(update);
    }),
    EditorView.domEventHandlers({
      contextmenu(event, view) {
        callbacks.onContextMenu?.(event, view);
        return false;
      },
      mousedown(event, view) {
        callbacks.onMouseDown?.(event, view);
        return false;
      },
      keydown(event, view) {
        callbacks.onKeyDown?.(event, view);
        return false;
      },
    }),
  ];
  return EditorState.create({ doc: text, extensions });
}

// ---------------------------------------------------------------------------
// Popovers: hover documentation and signature help
// ---------------------------------------------------------------------------

const hoverSource = Facet.define();
const readyHover = new WeakMap(); // content fetched for a hover opened from the keyboard
const dismissed = new WeakSet(); // editors whose popovers were closed and the pointer has not moved since

function hoverTooltipFor(view, pos, content) {
  const word = view.state.wordAt(pos);
  const inside = content.from != null && content.from <= pos && content.to >= pos;
  const { from, to } = inside ? content : word || { from: pos, to: pos };
  return { pos: from, end: to, above: true, create: () => ({ dom: content.render() }) };
}

// CodeMirror hosts this together with diagnostics, so the two never cover each other.
const docsHover = hoverTooltip(
  (view, pos) => {
    const ready = readyHover.get(view);
    if (ready) return hoverTooltipFor(view, pos, ready);
    const [source] = view.state.facet(hoverSource);
    if (!source || dismissed.has(view)) return null;
    return source(view, pos).then((content) => (content && !dismissed.has(view) ? hoverTooltipFor(view, pos, content) : null));
  },
  { hideOnChange: true, hoverTime: 450 },
);

/** Opens hover documentation at a position without the mouse. */
export function openHover(view, pos, content) {
  readyHover.set(view, content);
  activateHover(view, pos, 1, { tooltip: docsHover });
  readyHover.delete(view);
}

const setSignature = StateEffect.define();
const signatureField = StateField.define({
  create: () => null,
  update(tooltip, tr) {
    for (const effect of tr.effects) if (effect.is(setSignature)) return effect.value;
    return tooltip && tr.docChanged ? { ...tooltip, pos: tr.changes.mapPos(tooltip.pos) } : tooltip;
  },
  provide: (field) => showTooltip.from(field),
});

export function signatureShown(state) {
  return !!state.field(signatureField, false);
}

/** Shows signature help above the call at `pos`, or hides it when `dom` is null. */
export function showSignature(view, pos, dom) {
  if (!dom && !signatureShown(view.state)) return;
  view.dispatch({ effects: setSignature.of(dom ? { pos, above: true, create: () => ({ dom }) } : null) });
}

/** Closes hover and signature popovers. Returns whether there was anything to close. */
export function closePopovers(view) {
  dismissed.add(view);
  const open = hasHoverTooltips(view.state) || signatureShown(view.state);
  if (open) view.dispatch({ effects: [closeHoverTooltips, setSignature.of(null)] });
  return open;
}

function popovers(hover) {
  return [
    hover ? hoverSource.of(hover) : [],
    docsHover,
    EditorView.domEventHandlers({ mousemove: (_event, view) => { dismissed.delete(view); } }),
    signatureField,
    EditorView.focusChangeEffect.of((_state, focusing) => (focusing ? null : setSignature.of(null))),
    // Stay inside the window and clear of the status bar.
    tooltips({
      position: 'fixed',
      tooltipSpace: () => ({ top: 6, left: 6, right: window.innerWidth - 6, bottom: window.innerHeight - 30 }),
    }),
  ];
}

class ChangeMarker extends GutterMarker {
  constructor(kind, title) {
    super();
    this.kind = kind;
    this.title = title;
  }
  eq(other) {
    return other instanceof ChangeMarker && other.kind === this.kind && other.title === this.title;
  }
  toDOM() {
    const bar = document.createElement('span');
    bar.className = `change-marker ${this.kind}`;
    bar.title = `${this.title}. Click to see the changes.`;
    return bar;
  }
}

const setChanges = StateEffect.define();
const changeField = StateField.define({
  create: () => RangeSet.empty,
  update(markers, tr) {
    for (const effect of tr.effects) if (effect.is(setChanges)) return effect.value;
    return tr.docChanged ? markers.map(tr.changes) : markers;
  },
});

/** Marks lines that differ from Git, given the blocks from `lineChanges`. */
export function changeEffects(doc, blocks) {
  const ranges = [];
  for (const { from, to, removed } of blocks) {
    const gone = `${removed} line${removed === 1 ? '' : 's'} removed`;
    if (from === to) {
      const atEnd = from >= doc.lines;
      ranges.push(new ChangeMarker(atEnd ? 'removed end' : 'removed', gone).range(doc.line(Math.min(from + 1, doc.lines)).from));
      continue;
    }
    const marker = new ChangeMarker(removed ? 'changed' : 'added', removed ? 'Changed' : 'Added');
    for (let line = from; line < Math.min(to, doc.lines); line++) ranges.push(marker.range(doc.line(line + 1).from));
  }
  return setChanges.of(RangeSet.of(ranges, true));
}

function changeMarkers(onClick) {
  return [
    changeField,
    gutter({
      class: 'cm-change-gutter',
      markers: (view) => view.state.field(changeField),
      domEventHandlers: {
        mousedown(view, line, event) {
          if (event.button !== 0 || !event.target.closest('.change-marker')) return false;
          onClick?.();
          return true;
        },
      },
    }),
  ];
}

class CoverageMarker extends GutterMarker {
  constructor(info) {
    super();
    this.info = info;
  }
  eq(other) {
    return (
      other instanceof CoverageMarker &&
      other.info.line === this.info.line &&
      other.info.state === this.info.state &&
      other.info.detail === this.info.detail
    );
  }
  toDOM() {
    const marker = document.createElement('span');
    const info = this.info;
    marker.className = `gutter-marker cov-${info.state}`;
    marker.textContent = info.state === 'uncovered' ? '●' : info.state === 'partial' ? '◐' : '✓';
    marker.title = info.detail;
    marker.setAttribute('aria-label', info.detail);
    marker.dataset.coverage = info.state;
    return marker;
  }
}

class CoverageSpacer extends GutterMarker {
  toDOM() {
    const spacer = document.createElement('span');
    spacer.className = 'gutter-marker-spacer';
    spacer.textContent = '●';
    return spacer;
  }
}

export function coverageDecorationsExtension(lines) {
  if (!lines || !lines.length) return [];
  const byLine = new Map(lines.map((line) => [line.line, line]));
  return [
    EditorView.decorations.compute(['doc'], (state) => {
      const ranges = [];
      for (const line of lines) {
        if (line.line < 1 || line.line > state.doc.lines) continue;
        const info = state.doc.line(line.line);
        const cls = `cm-coverage-${line.state}`;
        ranges.push(Decoration.line({ class: cls, attributes: { title: line.detail } }).range(info.from));
      }
      ranges.sort((a, b) => a.from - b.from);
      return Decoration.set(ranges, true);
    }),
    gutter({
      class: 'cm-coverage-gutter',
      lineMarker(view, line) {
        const lineNo = view.state.doc.lineAt(line.from).number;
        const info = byLine.get(lineNo);
        if (!info) return null;
        return new CoverageMarker(info);
      },
      initialSpacer() {
        return new CoverageSpacer();
      },
    }),
  ];
}
