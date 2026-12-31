// Commit messages as text to read. They are usually cut at 72 columns by hand, which this undoes.
import { escapeHtml } from './diff.js';

const ITEM = /^(\s{0,3})([-*•]|\d{1,3}[.)])\s+(.*)$/;
const TRAILER = /^[A-Z][A-Za-z]*(?:-[A-Za-z]+)+: \S/;

const inline = (text) => escapeHtml(text)
  .replace(/https?:\/\/[^\s<>`]*[^\s<>`.,;:!?)'"\]]/g, (url) => `<button class="link-btn" data-action="open-link" data-path="${url}">${url}</button>`)
  .replace(/`([^`]+)`/g, '<code>$1</code>');

/** The message below the first line: paragraphs, lists, code and a last block such as "Signed-off-by". */
export function commitBodyHtml(body) {
  const blocks = String(body || '').replace(/\r\n?/g, '\n').replace(/^\n+|\s+$/g, '').split(/\n[ \t]*\n+/).filter((b) => b.trim());
  return blocks.map((block, i) => {
    const lines = block.split('\n');
    if (i === blocks.length - 1 && lines.every((line) => TRAILER.test(line))) return `<p class="trailers">${lines.map(inline).join('<br>')}</p>`;
    if (lines.every((line) => /^(\t| {4})/.test(line))) return `<pre>${escapeHtml(lines.map((line) => line.replace(/^(\t| {4})/, '')).join('\n'))}</pre>`;
    const heading = /^#{1,4}\s+(.+)$/.exec(lines[0]);
    if (heading) return `<p><strong>${inline(heading[1])}</strong></p>${lines.length > 1 ? commitBodyHtml(lines.slice(1).join('\n')) : ''}`;
    let html = '';
    let words = [];
    let items = [];
    let numbered = 0; // the first number of a numbered list
    const flush = () => {
      if (words.length) html += `<p>${words.map(inline).join(' ')}</p>`;
      if (items.length) html += numbered ? `<ol start="${numbered}">${items.map((item) => `<li>${item.map(inline).join(' ')}</li>`).join('')}</ol>` : `<ul>${items.map((item) => `<li>${item.map(inline).join(' ')}</li>`).join('')}</ul>`;
      words = [];
      items = [];
    };
    for (const line of lines) {
      const item = ITEM.exec(line);
      if (item) {
        const number = parseInt(item[2], 10) || 0;
        if (words.length || (items.length && !number !== !numbered)) flush();
        if (!items.length) numbered = number;
        items.push([item[3]]);
      } else if (items.length && /^\s/.test(line)) items.at(-1).push(line.trim());
      else {
        if (items.length) flush();
        words.push(line.trim());
      }
    }
    flush();
    return html;
  }).join('');
}
