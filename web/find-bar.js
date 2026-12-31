// The find bar: one row to find, and a second one to replace, folded away until it is asked for.
import { closeSearchPanel, findNext, findPrevious, getSearchQuery, replaceAll, replaceNext, SearchQuery, selectMatches, setSearchQuery } from '@codemirror/search';
import { runScopeHandlers } from '@codemirror/view';
import { icon } from './icons.js';

const button = (name, title, content, className = 'icon-btn') => `<button type="button" class="${className}" name="${name}" title="${title}" aria-label="${title}">${content}</button>`;
const toggle = (name, title, content) => `<button type="button" class="toggle" name="${name}" title="${title}" aria-label="${title}" aria-pressed="false">${content}</button>`;

export function findBar(view) {
  const dom = document.createElement('div');
  dom.className = 'cm-search';
  dom.innerHTML = `
    <div class="find-row">
      <button type="button" class="icon-btn replace-toggle" title="Replace" aria-label="Replace" aria-expanded="false">${icon('chevron')}</button>
      <div class="find-field">
        <input class="cm-textfield" name="search" main-field="true" placeholder="Find" aria-label="Find" autocomplete="off" autocapitalize="off" spellcheck="false">
        <span class="find-count" role="status"></span>
        ${toggle('case', 'Match case', 'Aa')}${toggle('word', 'Whole word', '<u>ab</u>')}${toggle('re', 'Regular expression', '.*')}
      </div>
      ${button('prev', 'Previous match (Shift+Enter)', icon('up'))}
      ${button('next', 'Next match (Enter)', icon('down'))}
      ${button('select', 'Select all matches', 'All', 'btn find-text')}
      <span class="spacer"></span>
      ${button('close', 'Close (Esc)', icon('close'))}
    </div>
    <div class="find-row replace-row">
      <div class="find-field"><input class="cm-textfield" name="replace" placeholder="Replace" aria-label="Replace" autocomplete="off" autocapitalize="off" spellcheck="false"></div>
      ${button('replace', 'Replace this match', 'Replace', 'btn find-text')}
      ${button('replaceAll', 'Replace every match', 'All', 'btn find-text')}
    </div>`;
  const el = (name) => dom.querySelector(`[name="${name}"]`);
  const pressed = (name) => el(name).getAttribute('aria-pressed') === 'true';
  const press = (name, on) => {
    el(name).setAttribute('aria-pressed', on);
    el(name).classList.toggle('active', on);
  };

  const show = (query) => {
    if (el('search').value !== query.search) el('search').value = query.search;
    if (el('replace').value !== query.replace) el('replace').value = query.replace;
    press('case', query.caseSensitive);
    press('word', query.wholeWord);
    press('re', query.regexp);
  };
  const commit = () => {
    const query = new SearchQuery({
      search: el('search').value,
      replace: el('replace').value,
      caseSensitive: pressed('case'),
      wholeWord: pressed('word'),
      regexp: pressed('re'),
      literal: getSearchQuery(view.state).literal,
    });
    if (!query.eq(getSearchQuery(view.state))) view.dispatch({ effects: setSearchQuery.of(query) });
  };

  const actions = {
    prev: () => findPrevious(view),
    next: () => findNext(view),
    select: () => {
      selectMatches(view);
      view.focus();
    },
    replace: () => replaceNext(view),
    replaceAll: () => replaceAll(view),
    close: () => closeSearchPanel(view),
  };
  dom.addEventListener('input', commit);
  dom.addEventListener('click', (event) => {
    const target = event.target.closest('button');
    if (!target) return;
    if (target.classList.contains('replace-toggle')) {
      setReplaceOpen(view, !dom.classList.contains('replacing'));
      if (dom.classList.contains('replacing')) el('replace').focus();
    } else if (target.classList.contains('toggle')) {
      press(target.name, !pressed(target.name));
      commit();
    } else actions[target.name]?.();
  });
  dom.addEventListener('keydown', (event) => {
    if (runScopeHandlers(view, event, 'search-panel')) event.preventDefault();
    else if (event.key === 'Enter' && !event.isComposing && event.target.matches('input')) {
      event.preventDefault();
      commit();
      if (event.target.name === 'replace') replaceNext(view);
      else (event.shiftKey ? findPrevious : findNext)(view);
    }
  });

  show(getSearchQuery(view.state));
  return {
    dom,
    top: true,
    mount: () => el('search').select(),
    update(update) {
      const query = getSearchQuery(update.state);
      if (!query.eq(getSearchQuery(update.startState))) show(query);
    },
  };
}

/** Shows or hides the row where text is replaced. */
export function setReplaceOpen(view, open) {
  const bar = view.dom.querySelector('.cm-search');
  bar?.classList.toggle('replacing', open);
  bar?.querySelector('.replace-toggle').setAttribute('aria-expanded', open);
}
