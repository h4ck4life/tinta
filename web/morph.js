// Brings a part of the page in line with new HTML by changing only what differs. Elements that stay
// keep their animations, focus, scroll position and a click that is under way.

/** Elements with `data-keep` look after their own content. */
export function morph(parent, html) {
  const template = document.createElement('template');
  template.innerHTML = html;
  morphChildren(parent, template.content);
}

function morphChildren(parent, wanted) {
  let node = parent.firstChild;
  let next = wanted.firstChild;
  while (next) {
    const following = next.nextSibling;
    if (!node) parent.append(next);
    else {
      const after = node.nextSibling;
      if (node.nodeType !== next.nodeType || node.nodeName !== next.nodeName || node.id !== next.id) node.replaceWith(next);
      else if (node.nodeType === Node.ELEMENT_NODE) morphElement(node, next);
      else if (node.data !== next.data) node.data = next.data;
      node = after;
    }
    next = following;
  }
  while (node) {
    const after = node.nextSibling;
    node.remove();
    node = after;
  }
}

function morphElement(node, wanted) {
  for (const { name } of [...node.attributes]) if (!wanted.hasAttribute(name)) node.removeAttribute(name);
  for (const { name, value } of wanted.attributes) if (node.getAttribute(name) !== value) node.setAttribute(name, value);
  if (node.localName === 'textarea') {
    if (node.value !== wanted.value) node.value = wanted.value;
    return;
  }
  if (node.localName === 'input') {
    if (['checkbox', 'radio'].includes(node.type)) node.checked = wanted.checked;
    else if (node.value !== wanted.value) node.value = wanted.value;
    return;
  }
  if (!wanted.hasAttribute('data-keep')) morphChildren(node, wanted);
  if (node.localName === 'select' && node.value !== wanted.value) node.value = wanted.value;
}
