// Markdown/Mermaid/KaTeX rendering and preview helpers.
import { Marked, marked } from 'marked';
import DOMPurify from 'dompurify';
import { slugify } from './text.js';

/**
 * Rendered Markdown comes from files and language servers, so it is untrusted. It must not be able
 * to look like, submit to, or trigger the app's own controls, which are found by `data-*`
 * attributes, class names and ids.
 */
const purifier = DOMPurify(window);
purifier.addHook('uponSanitizeAttribute', (_node, data) => {
  if (data.attrName === 'class') {
    data.attrValue = data.attrValue.split(/\s+/).filter((c) => c.startsWith('language-')).join(' ');
    if (!data.attrValue) data.keepAttr = false;
  }
});

function sanitize(html) {
  return purifier.sanitize(html, {
    USE_PROFILES: { html: true },
    ALLOW_DATA_ATTR: false,
    SANITIZE_NAMED_PROPS: true, // ids become `user-content-*`, so they cannot shadow the app's
    FORBID_TAGS: ['style', 'form', 'button', 'textarea', 'select', 'option', 'dialog', 'audio', 'video'],
    FORBID_ATTR: ['style', 'tabindex', 'accesskey', 'autofocus', 'contenteditable', 'popover', 'popovertarget'],
  });
}

// Both libraries are large and most files need neither, so they load with the first use.
const once = (load) => {
  let loading = null;
  return () => (loading ??= load().catch((err) => {
    loading = null;
    throw err;
  }));
};
const loadMermaid = once(async () => (await import('tinta:mermaid')).default);
const loadKatex = once(async () => {
  const link = document.createElement('link');
  link.rel = 'stylesheet';
  link.href = './katex.css';
  document.head.appendChild(link);
  return (await import('tinta:katex')).default;
});

let mermaidSeq = 0;
let mermaidTheme = null;
const diagrams = new Map(); // finished drawings, so typing elsewhere in a file does not draw them again

export async function drawDiagram(code, theme) {
  const key = `${theme}\n${code}`;
  if (diagrams.has(key)) return diagrams.get(key);
  const mermaid = await loadMermaid();
  if (mermaidTheme !== theme) {
    mermaidTheme = theme;
    mermaid.initialize({
      startOnLoad: false,
      securityLevel: 'strict',
      theme: theme === 'dark' ? 'dark' : 'neutral',
      fontFamily: '"Geist Variable", -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif',
      flowchart: { useMaxWidth: true, htmlLabels: true },
    });
  }
  const { svg } = await mermaid.render(`tinta-diagram-${++mermaidSeq}`, code);
  if (diagrams.size >= 50) diagrams.delete(diagrams.keys().next().value);
  diagrams.set(key, svg);
  return svg;
}

function escapeText(text) {
  return String(text).replace(/[&<>]/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;' })[c]);
}

// Math is recognized while parsing, so Markdown leaves what is inside alone. It passes through the
// sanitizer as code and is drawn after that.
const mathCode = (text, kind) => `<code class="language-${kind}">${escapeText(text)}</code>`;
const documents = new Marked({ gfm: true, breaks: false }).use({
  extensions: [
    {
      name: 'mathBlock',
      level: 'block',
      start(src) {
        const found = /(^|\n) {0,3}\$\$/.exec(src);
        return found ? found.index + found[1].length : undefined;
      },
      tokenizer(src) {
        const found = /^ {0,3}\$\$([\s\S]+?)\$\$[ \t]*(?:\n|$)/.exec(src);
        return found ? { type: 'mathBlock', raw: found[0], text: found[1].trim() } : undefined;
      },
      renderer: ({ text }) => `<pre>${mathCode(text, 'math')}</pre>\n`,
    },
    {
      name: 'mathInline',
      level: 'inline',
      start: (src) => src.indexOf('$'),
      tokenizer(src) {
        const wide = /^\$\$([^$]+)\$\$/.exec(src);
        // As on GitHub, "$5 and $10" are prices: math has no space inside its dollar signs.
        const found = wide || /^\$(?![\s$])((?:\\[^\n]|[^$\\\n])*?[^\s\\$])\$(?!\d)/.exec(src);
        return found ? { type: 'mathInline', raw: found[0], text: found[1].trim(), wide: !!wide } : undefined;
      },
      renderer: ({ text, wide }) => mathCode(text, wide ? 'math' : 'math-inline'),
    },
  ],
});

let renderSeq = 0;
const latestRender = new WeakMap(); // container -> the newest render into it

export async function renderMarkdownTo(container, text, options = {}) {
  const { theme = 'dark', resolveImage = null, openLink = null } = options;
  const mine = ++renderSeq;
  latestRender.set(container, mine);
  const stale = () => latestRender.get(container) !== mine;
  if (!text.trim()) {
    container.innerHTML = '<div class="empty-hint">Nothing to preview</div>';
    return;
  }
  const page = document.createElement('div');
  page.innerHTML = sanitize(documents.parse(text));
  const drawings = [...page.querySelectorAll('pre > code.language-mermaid')].map((code) => {
    const card = document.createElement('div');
    card.className = 'mermaid-card';
    code.parentElement.replaceWith(card);
    return { card, code: code.textContent };
  });
  // Drawn before, so they can be in place from the start and nothing jumps.
  for (const { card, code } of drawings) card.innerHTML = diagrams.get(`${theme}\n${code}`) || '';
  container.replaceChildren(...page.childNodes);

  for (const img of container.querySelectorAll('img')) {
    const src = img.getAttribute('src') || '';
    if (!src || /^(https?:|data:|blob:|asset:)/.test(src) || !resolveImage) continue;
    const missing = () => { img.alt = `${img.alt || src} (missing)`; };
    resolveImage(src).then((dataUrl) => (dataUrl ? (img.src = dataUrl) : missing()), missing);
  }
  container.onclick = (ev) => {
    const href = ev.target.closest('a')?.getAttribute('href');
    if (href) openLink?.(href);
  };

  const math = [...container.querySelectorAll('code.language-math, code.language-math-inline')];
  if (math.length) {
    const katex = await loadKatex();
    if (stale()) return;
    for (const code of math) {
      const block = code.classList.contains('language-math');
      const el = document.createElement('span');
      el.innerHTML = katex.renderToString(code.textContent, { displayMode: block, throwOnError: false });
      (code.parentElement.tagName === 'PRE' ? code.parentElement : code).replaceWith(el);
    }
  }
  for (const { card, code } of drawings) {
    if (card.childElementCount) continue;
    try {
      const svg = await drawDiagram(code, theme);
      if (stale()) return;
      card.innerHTML = svg;
    } catch (err) {
      if (stale()) return;
      card.innerHTML = `<pre class="mermaid-error">${escapeText(code)}\n\n${escapeText(err?.message || String(err))}</pre>`;
    }
  }
}

/** Scrolls a rendered document to `#anchor`: an explicit id, or a heading's text. */
export function scrollToAnchor(container, anchor) {
  let id = anchor;
  try {
    id = decodeURIComponent(anchor);
  } catch {}
  const target = container.querySelector(`#user-content-${CSS.escape(id)}`)
    || [...container.querySelectorAll('h1,h2,h3,h4,h5,h6')].find((h) => slugify(h.textContent) === id.toLowerCase());
  target?.scrollIntoView({ block: 'start', behavior: 'auto' });
}

export async function renderMermaidTo(container, code, theme = 'dark', stylePreset = 0) {
  const mine = ++renderSeq;
  latestRender.set(container, mine);
  const card = document.createElement('div');
  card.className = 'mermaid-card';
  card.style.margin = '20px auto';
  card.style.maxWidth = '920px';
  card.style.background = stylePreset === 1 ? 'var(--bg-panel)' : stylePreset === 2 ? 'transparent' : 'var(--bg-elev)';
  card.style.border = stylePreset === 2 ? 'none' : '1px solid var(--border-soft)';
  try {
    card.innerHTML = await drawDiagram(code, theme);
  } catch (err) {
    card.innerHTML = `<pre class="mermaid-error">${escapeText(err?.message || String(err))}</pre>`;
  }
  if (latestRender.get(container) === mine) container.replaceChildren(card);
}

export function markdownToSafeHtml(text, breaks = false) {
  return sanitize(marked.parse(text || '', { gfm: true, breaks }));
}

/** A comment from a server. Tinta fetches nothing by itself, so its pictures become links. */
export function commentToSafeHtml(text) {
  const page = document.createElement('template');
  page.innerHTML = markdownToSafeHtml(text, true);
  for (const img of page.content.querySelectorAll('img')) {
    const link = document.createElement('a');
    link.href = img.getAttribute('src') || '';
    link.textContent = `Picture${img.alt ? `: ${img.alt}` : ''}`;
    img.replaceWith(link);
  }
  return page.innerHTML;
}
