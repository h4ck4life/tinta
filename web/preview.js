// Markdown/Mermaid/KaTeX rendering and preview helpers.
import { marked } from 'marked';
import DOMPurify from 'dompurify';
import mermaid from 'mermaid';
import katex from 'katex';

let mermaidSeq = 0;
let mermaidTheme = null;

export function initMarkdown(theme) {
  marked.setOptions({ gfm: true, breaks: false });
  configureMermaid(theme);
}

export function configureMermaid(theme) {
  if (mermaidTheme === theme) return;
  mermaidTheme = theme;
  mermaid.initialize({
    startOnLoad: false,
    securityLevel: 'strict',
    theme: theme === 'dark' ? 'dark' : 'default',
    fontFamily: '-apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif',
    flowchart: { useMaxWidth: true, htmlLabels: true },
  });
}

function renderMathInText(text) {
  // Protect code spans first.
  const parts = text.split(/(`[^`]*`)/g);
  return parts
    .map((part, idx) => {
      if (idx % 2 === 1) return part;
      return part
        .replace(/\$\$([\s\S]+?)\$\$/g, (_, expr) => {
          try {
            return katex.renderToString(expr.trim(), { displayMode: true, throwOnError: false });
          } catch {
            return `<code>${escapeText(expr)}</code>`;
          }
        })
        .replace(/(^|[^\\$])\$([^$\n]+?)\$/g, (_, prefix, expr) => {
          try {
            return prefix + katex.renderToString(expr.trim(), { displayMode: false, throwOnError: false });
          } catch {
            return prefix + `<code>${escapeText(expr)}</code>`;
          }
        });
    })
    .join('');
}

function escapeText(text) {
  return String(text).replace(/[&<>]/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;' })[c]);
}

function walkTextNodes(root, fn) {
  const walker = document.createTreeWalker(root, NodeFilter.SHOW_TEXT, {
    acceptNode(node) {
      let p = node.parentElement;
      while (p && p !== root) {
        if (['CODE', 'PRE', 'SCRIPT', 'STYLE', 'SVG'].includes(p.tagName)) return NodeFilter.FILTER_REJECT;
        p = p.parentElement;
      }
      return NodeFilter.FILTER_ACCEPT;
    },
  });
  const nodes = [];
  while (walker.nextNode()) nodes.push(walker.currentNode);
  for (const node of nodes) {
    const replacement = fn(node.nodeValue);
    if (replacement && replacement !== node.nodeValue) {
      const span = document.createElement('span');
      span.innerHTML = replacement;
      node.replaceWith(...span.childNodes);
    }
  }
}

export async function renderMarkdownTo(container, text, options = {}) {
  const { theme = 'dark', resolveImage = null, openLink = null } = options;
  configureMermaid(theme);
  container.innerHTML = '';
  if (!text.trim()) {
    container.innerHTML = '<div class="empty-hint">Nothing to preview</div>';
    return;
  }
  // Pull out Mermaid fenced blocks before marked to avoid async renderer complexity.
  const mermaidBlocks = [];
  const placeholderText = text.replace(/```mermaid[^\ \n]*\n([\s\S]*?)```/g, (_, code) => {
    const id = `tinta-mmd-${++mermaidSeq}`;
    mermaidBlocks.push({ id, code });
    return `\n<div data-tinta-mermaid="${id}"></div>\n`;
  });
  let html = marked.parse(placeholderText);
  html = DOMPurify.sanitize(html, { USE_PROFILES: { html: true } });
  container.innerHTML = html;

  // Math rendering in prose text nodes.
  walkTextNodes(container, (value) => {
    if (!value.includes('$')) return value;
    return renderMathInText(escapeText(value));
  });

  // Mermaid blocks.
  for (const block of mermaidBlocks) {
    const host = container.querySelector(`[data-tinta-mermaid="${block.id}"]`);
    if (!host) continue;
    const card = document.createElement('div');
    card.className = 'mermaid-card';
    card.dataset.code = block.code;
    host.replaceWith(card);
    try {
      const { svg } = await mermaid.render(block.id, block.code);
      card.innerHTML = svg;
    } catch (err) {
      card.innerHTML = `<pre class="mermaid-error">${escapeText(block.code)}\n\n${escapeText(err?.message || String(err))}</pre>`;
    }
  }

  // Images: resolve workspace-relative images to data URLs.
  const images = Array.from(container.querySelectorAll('img'));
  for (const img of images) {
    const src = img.getAttribute('src') || '';
    if (!src || /^(https?:|data:|blob:|asset:)/.test(src)) continue;
    if (resolveImage) {
      resolveImage(src)
        .then((dataUrl) => {
          if (dataUrl) img.src = dataUrl;
          else img.alt = `${img.alt || src} (missing)`;
        })
        .catch(() => {
          img.alt = `${img.alt || src} (missing)`;
        });
    }
  }

  const links = Array.from(container.querySelectorAll('a'));
  for (const a of links) {
    a.addEventListener('click', (ev) => {
      const href = a.getAttribute('href') || '';
      if (href.startsWith('#')) {
        ev.preventDefault();
        const id = decodeURIComponent(href.slice(1));
        const target = container.querySelector(`#${CSS.escape(id)}`) || container.querySelector(`[id="${id}"]`);
        target?.scrollIntoView({ block: 'start', behavior: 'auto' });
      } else if (/^(https?:|mailto:)/.test(href)) {
        ev.preventDefault();
        openLink?.(href);
      }
    });
  }
}

export async function renderMermaidTo(container, code, theme = 'dark', stylePreset = 0) {
  configureMermaid(theme);
  container.innerHTML = '';
  const card = document.createElement('div');
  card.className = 'mermaid-card';
  card.style.margin = '20px auto';
  card.style.maxWidth = '920px';
  card.style.background = stylePreset === 1 ? 'var(--bg-panel)' : stylePreset === 2 ? 'transparent' : 'var(--bg-elev)';
  card.style.border = stylePreset === 2 ? 'none' : '1px solid var(--border-soft)';
  container.appendChild(card);
  const id = `tinta-diagram-${++mermaidSeq}`;
  try {
    const { svg } = await mermaid.render(id, code);
    card.innerHTML = svg;
    return card.querySelector('svg');
  } catch (err) {
    card.innerHTML = `<pre class="mermaid-error">${escapeText(err?.message || String(err))}</pre>`;
    return null;
  }
}

export function markdownAnchorLine(text, lineNumber) {
  // Approximate line offset for scroll sync by element boundaries in rendered DOM.
  return lineNumber;
}

export function markdownToSafeHtml(text) {
  const html = marked.parse(text || '', { gfm: true, breaks: false });
  return DOMPurify.sanitize(html, { USE_PROFILES: { html: true } });
}
