// Pull requests: what GitHub says about them, which line a comment belongs to, and how they look.
import { escapeHtml } from './diff.js';
import { icon } from './icons.js';

// ---------------------------------------------------------------------------
// Data
// ---------------------------------------------------------------------------

/** GitHub names files from the top of the repository, Tinta from the open folder. */
export function repoPath(rel, prefix) {
  const dirs = prefix.split('/').filter(Boolean);
  let rest = rel;
  while (rest.startsWith('../')) {
    dirs.pop();
    rest = rest.slice(3);
  }
  return [...dirs, rest].join('/');
}

const CHECK_STATES = {
  SUCCESS: 'ok', NEUTRAL: 'skipped', SKIPPED: 'skipped', STALE: 'skipped',
  FAILURE: 'bad', ERROR: 'bad', TIMED_OUT: 'bad', CANCELLED: 'bad', ACTION_REQUIRED: 'bad', STARTUP_FAILURE: 'bad',
};

const login = (author) => author?.login || 'ghost'; // how GitHub calls people who left

/** What GitHub answered, in the shape the interface uses. */
export function readPull(raw, prefix = '') {
  const checks = (raw.checks?.contexts?.nodes || []).map((c) => ({
    name: c.name || c.context,
    state: CHECK_STATES[c.conclusion || c.state] || 'wait',
    url: c.detailsUrl || c.targetUrl || '',
  }));
  const talk = [
    ...raw.comments.nodes.map((c) => ({ author: login(c.author), body: c.body, at: c.createdAt, state: '' })),
    // A review without words of its own only held the comments on lines, which are listed apart.
    ...raw.reviews.nodes
      .filter((r) => r.state !== 'PENDING' && (r.body || r.state !== 'COMMENTED'))
      .map((r) => ({ author: login(r.author), body: r.body, at: r.submittedAt, state: r.state })),
  ].sort((a, b) => String(a.at).localeCompare(String(b.at)));
  const threads = raw.threads.map((t) => {
    const comments = t.comments.nodes.map((c) => ({ id: c.id, author: login(c.author), body: c.body, at: c.createdAt, waiting: c.state === 'PENDING' }));
    const start = t.startLine != null && t.startLine !== t.line ? t.startLine : null;
    return {
      id: t.id, path: t.path, line: t.line, startLine: start, side: t.diffSide || 'RIGHT', startSide: t.startDiffSide || t.diffSide || 'RIGHT',
      wasLine: t.originalLine, whole: t.subjectType === 'FILE', outdated: t.isOutdated, resolved: t.isResolved,
      canReply: t.viewerCanReply, canResolve: t.isResolved ? t.viewerCanUnresolve : t.viewerCanResolve,
      hunk: t.comments.nodes[0]?.diffHunk || '', comments,
    };
  }).filter((t) => t.comments.length);
  return {
    id: raw.id, number: raw.number, title: raw.title, body: raw.body, url: raw.url, state: raw.state, draft: raw.isDraft, at: raw.createdAt,
    author: login(raw.author), viewer: raw.viewer, mine: raw.viewerDidAuthor, decision: raw.reviewDecision,
    base: { name: raw.baseRefName, oid: raw.baseRefOid },
    head: { name: raw.headRefName, oid: raw.headRefOid, owner: login(raw.headRepositoryOwner) },
    checks, talk, threads, prefix,
    started: raw.reviews.nodes.some((r) => r.state === 'PENDING'), // on the website, and not sent
    mayMerge: raw.mayMerge, mergeable: raw.mergeable, mergeState: raw.mergeStateStatus,
    methods: raw.methods, method: raw.methods.includes(raw.method) ? raw.method : raw.methods[0],
  };
}

export function checksState(checks) {
  for (const state of ['bad', 'wait', 'ok']) if (checks.some((c) => c.state === state)) return state;
  return checks.length ? 'ok' : null;
}

/** Why it cannot be merged now, or null when it can be tried. */
export function mergeProblem(pull) {
  if (pull.state !== 'OPEN') return pull.state === 'MERGED' ? 'It is merged already.' : 'It is closed.';
  if (!pull.mayMerge) return 'You do not have permission to merge here.';
  if (pull.draft) return 'It is still a draft.';
  if (pull.mergeable === 'CONFLICTING') return `It conflicts with ${pull.base.name}. Resolve that on its branch first.`;
  if (pull.mergeState === 'BEHIND') return `Its branch needs the latest commits of ${pull.base.name} first.`;
  if (pull.mergeState === 'BLOCKED') {
    if (pull.decision === 'CHANGES_REQUESTED') return 'Changes were requested.';
    if (pull.decision === 'REVIEW_REQUIRED') return 'It needs an approval first.';
    return 'The rules of this repository do not allow it yet.';
  }
  return pull.methods.length ? null : 'This repository does not allow merging.';
}

/** The reviews to choose from. GitHub takes no verdict on one's own work. */
export const verdicts = (pull) => (pull.mine || pull.state !== 'OPEN' ? ['COMMENT'] : ['COMMENT', 'APPROVE', 'REQUEST_CHANGES']);

// ---------------------------------------------------------------------------
// Lines
// ---------------------------------------------------------------------------

/** How GitHub calls the line of a row: removed lines are on the left, all others on the right. */
export function pointOf(row) {
  if (row.type === 'del') return { side: 'LEFT', line: row.oldNo };
  return row.type === 'add' || row.type === 'ctx' ? { side: 'RIGHT', line: row.newNo } : null;
}

/** The row of a line. Unchanged lines are on both sides. */
export function findRow(rows, side, line) {
  return rows.findIndex((row) => (side === 'LEFT' ? row.type !== 'add' && row.oldNo === line : row.type !== 'del' && row.newNo === line));
}

/** The place between two rows, in either order. It ends with the part of the patch it starts in, as GitHub wants. */
export function rangeOf(rows, one, other) {
  let [from, to] = [Math.min(one, other), Math.max(one, other)];
  const cut = rows.findIndex((row, i) => i > from && i <= to && row.type === 'hunk');
  if (cut >= 0) {
    if (one === from) to = cut - 1;
    else from = rows.findLastIndex((row, i) => i < to && row.type === 'hunk') + 1;
  }
  const [start, end] = [pointOf(rows[from]), pointOf(rows[to])];
  return {
    ...end,
    startLine: from === to ? null : start.line,
    startSide: from === to ? null : start.side,
    quote: rows[to].text,
  };
}

/** The first and last row of a place, or null when the patch does not have them. */
export function rowsOfPlace(rows, place) {
  const end = findRow(rows, place.side, place.line);
  if (end < 0) return null;
  const start = place.startLine == null ? end : findRow(rows, place.startSide || place.side, place.startLine);
  return start < 0 || start > end ? [end, end] : [start, end];
}

/** Finds the line of a comment again in a newer patch: the closest one with the same text. Null when it is gone. */
export function moveComment(rows, comment) {
  const { side, line, quote } = comment;
  const same = rows
    .map((row, i) => ({ i, no: side === 'LEFT' ? row.oldNo : row.newNo, fits: row.text === quote && (side === 'LEFT' ? row.type === 'del' || row.type === 'ctx' : row.type === 'add' || row.type === 'ctx') }))
    .filter((row) => row.fits)
    .sort((a, b) => Math.abs(a.no - line) - Math.abs(b.no - line))[0];
  if (!same) return null;
  const by = same.no - line;
  const moved = { ...comment, line: same.no, startLine: comment.startLine == null ? null : comment.startLine + by, lost: false };
  const start = moved.startLine == null ? -1 : findRow(rows, moved.startSide || side, moved.startLine);
  // The lines before it may have changed; one line is then enough.
  if (start < 0 || start >= same.i || rows.slice(start, same.i).some((row) => row.type === 'hunk')) Object.assign(moved, { startLine: null, startSide: null });
  return moved;
}

export const placeName = ({ line, startLine, side }) => `${startLine != null && startLine !== line ? `Lines ${startLine}–${line}` : `Line ${line}`}${side === 'LEFT' ? ', removed' : ''}`;

// ---------------------------------------------------------------------------
// Reviews that are being written
// ---------------------------------------------------------------------------

export const emptyDraft = () => ({ comments: [], replies: [], note: '', event: 'COMMENT', writing: null });

/** A draft as it was saved, which may be from another version of Tinta. */
export function readDraft(saved) {
  const list = (value) => (Array.isArray(value) ? value.filter((c) => c && typeof c.body === 'string') : []);
  return { ...emptyDraft(), ...saved, comments: list(saved?.comments), replies: list(saved?.replies) };
}

export const draftSize = (draft) => draft.comments.length + draft.replies.length;
export const isEmptyDraft = (draft) => !draftSize(draft) && !draft.note.trim() && !draft.writing?.text.trim();

/** What is sent. A comment whose line is gone becomes a part of the note, so it is not lost. */
export function reviewToSend(draft, prefix) {
  const path = (c) => repoPath(c.rel, prefix);
  const lost = draft.comments.filter((c) => c.lost).map((c) => `**${path(c)}**, ${placeName(c).toLowerCase()} before the latest changes\n\n> \`${(c.quote || ' ').replaceAll('`', '´')}\`\n\n${c.body}`);
  return {
    body: [draft.note.trim(), ...lost].filter(Boolean).join('\n\n---\n\n'),
    comments: draft.comments.filter((c) => !c.lost).map((c) => ({ path: path(c), side: c.side, line: c.line, startLine: c.startLine ?? null, startSide: c.startSide ?? null, body: c.body })),
    replies: draft.replies.map(({ thread, body }) => ({ thread, body })),
  };
}

/** Why a review cannot be sent like this, or null. */
export function reviewProblem(draft) {
  if (draft.event === 'APPROVE') return null;
  if (draft.note.trim() || draftSize(draft)) return null;
  return draft.event === 'COMMENT' ? 'Write a note first.' : 'Write what should change first.';
}

// ---------------------------------------------------------------------------
// Drawing. `ui` brings what the page knows: `{ markdown(text), ago(iso), draft, unfolded }`.
// ---------------------------------------------------------------------------

const button = (action, label, data = {}, cls = '') => `<button class="btn ${cls}" data-action="${action}"${Object.entries(data).map(([key, value]) => ` data-${key}="${escapeHtml(value)}"`).join('')}>${label}</button>`;
const when = (ui, at) => `<span title="${escapeHtml(at ? new Date(at).toLocaleString() : '')}">${escapeHtml(ui.ago(at))}</span>`;
const words = (text) => text.replace(/<!--[\s\S]*?-->/g, '').replace(/\s+/g, ' ').trim();

const REVIEWED = { APPROVED: 'approved', CHANGES_REQUESTED: 'asked for changes', COMMENTED: 'reviewed', DISMISSED: 'reviewed; it no longer counts' };

function commentHtml(ui, { author, at, body, state = '', waiting = false }) {
  const did = state ? ` <span class="did did-${state}">${REVIEWED[state] || ''}</span>` : '';
  return `<div class="pull-comment"><div class="meta"><b>${escapeHtml(author)}</b>${did} · ${when(ui, at)}${waiting ? ' · started on GitHub, not sent' : ''}</div>${words(body) ? `<div class="pull-text">${ui.markdown(body)}</div>` : ''}</div>`;
}

/** Something written here that is not sent yet. */
function unsentHtml(ui, kind, item) {
  if (ui.draft.writing?.id === item.id) return writingHtml(ui);
  return `<div class="pull-comment unsent"><div class="meta"><b>You</b> · not sent yet<span class="grow"></span>
      <button class="link-btn" data-action="pull-edit" data-id="${escapeHtml(item.id)}">Edit</button><button class="link-btn" data-action="pull-delete" data-id="${escapeHtml(item.id)}">Delete</button></div>
    <div class="pull-text">${ui.markdown(item.body)}</div></div>`;
}

/** The box a comment is written in. There is one at a time. */
export function writingHtml(ui) {
  const { writing } = ui.draft;
  const label = writing.thread ? 'Reply' : placeName(writing);
  return `<div class="pull-writing">
    <textarea id="pull-writing" class="input" rows="3" aria-label="${escapeHtml(label)}" placeholder="${writing.thread ? 'Write a reply' : 'Write a comment'}">${escapeHtml(writing.text)}</textarea>
    <div class="scm-row"><span class="note grow">${writing.thread ? '' : escapeHtml(label)}</span>
      ${button('pull-cancel', 'Cancel')}${button('pull-add', writing.id ? 'Save' : 'Add to Review', {}, 'primary')}</div>
  </div>`;
}

export function threadHtml(ui, thread) {
  const [first, ...rest] = thread.comments;
  const replies = ui.draft.replies.filter((r) => r.thread === thread.id);
  const id = escapeHtml(thread.id);
  const about = [thread.whole ? 'The whole file' : thread.line != null && (thread.startLine != null || thread.side === 'LEFT') ? placeName(thread) : '', thread.outdated ? 'on an earlier version' : ''].filter(Boolean).join(', ');
  const writing = ui.draft.writing?.thread === thread.id;
  if (thread.resolved && !ui.unfolded.has(thread.id) && !writing && !replies.length) {
    return `<div class="pull-thread folded" role="button" tabindex="0" data-click="pull-thread" data-id="${id}" aria-expanded="false"><b>Resolved</b> · ${escapeHtml(first.author)}: ${escapeHtml(words(first.body).slice(0, 120))}</div>`;
  }
  return `<div class="pull-thread" data-thread="${id}">
    ${thread.resolved ? `<div class="pull-about" role="button" tabindex="0" data-click="pull-thread" data-id="${id}" aria-expanded="true"><b>Resolved</b> · press to fold</div>` : about ? `<div class="pull-about">${escapeHtml(about[0].toUpperCase() + about.slice(1))}</div>` : ''}
    ${[first, ...rest].map((c) => commentHtml(ui, c)).join('')}
    ${replies.map((r) => unsentHtml(ui, 'reply', r)).join('')}
    ${writing && !ui.draft.writing.id ? writingHtml(ui) : `<div class="pull-actions">
      ${thread.canReply ? button('pull-reply', 'Reply', { id: thread.id }) : ''}
      ${thread.canResolve ? button('pull-resolve', thread.resolved ? 'Open Again' : 'Resolve', { id: thread.id }) : ''}</div>`}
  </div>`;
}

const note = (html) => `<div class="pull-note">${html}</div>`;

/**
 * What goes between the rows of one file: `after(row)` is the HTML below a row, `top` what has no
 * row here, and `marked` the rows that are being commented on.
 */
export function notesFor(ui, rows, { rel, path, threads }) {
  const below = new Map();
  const add = (row, html) => below.set(row, (below.get(row) || '') + html);
  const top = [];
  const at = (place) => (place.line == null || place.whole ? null : rowsOfPlace(rows, place));
  for (const thread of threads.filter((t) => t.path === path)) {
    const found = thread.outdated ? null : at(thread);
    if (found) add(rows[found[1]], threadHtml(ui, thread));
    else top.push(threadHtml(ui, thread));
  }
  for (const comment of ui.draft.comments.filter((c) => c.rel === rel)) {
    const found = comment.lost ? null : at(comment);
    if (found) add(rows[found[1]], unsentHtml(ui, 'comment', comment));
    else top.push(`${unsentHtml(ui, 'comment', comment)}${comment.lost ? '<div class="pull-about">This line has changed since. The comment will be sent as a part of your note.</div>' : ''}`);
  }
  const { writing } = ui.draft;
  const marked = new Set();
  if (writing && !writing.thread && writing.rel === rel) {
    const found = at(writing);
    if (found) for (let i = found[0]; i <= found[1]; i++) marked.add(rows[i]);
    if (!writing.id) {
      if (found) add(rows[found[1]], writingHtml(ui));
      else top.push(writingHtml(ui));
    }
  }
  return {
    point: pointOf,
    marked,
    after: (row) => (below.has(row) ? note(below.get(row)) : ''),
    top: top.length ? note(top.join('')) : '',
  };
}

const CHECK_WORDS = { ok: 'passed', bad: 'failed', wait: 'running', skipped: 'skipped' };

function checksHtml(checks) {
  if (!checks.length) return '';
  const count = (state) => checks.filter((c) => c.state === state).length;
  const about = ['bad', 'wait', 'ok', 'skipped'].filter(count).map((state) => `${count(state)} ${CHECK_WORDS[state]}`).join(', ');
  const order = ['bad', 'wait', 'ok', 'skipped'];
  const rows = [...checks].sort((a, b) => order.indexOf(a.state) - order.indexOf(b.state)).map((c) => `<div class="pull-check"><span class="dot dot-${c.state}"></span><span class="name">${escapeHtml(c.name)}</span><span class="note">${CHECK_WORDS[c.state]}</span>${/^https:/.test(c.url) ? `<button class="link-btn" data-action="open-link" data-path="${escapeHtml(c.url)}" aria-label="Details of ${escapeHtml(c.name)}">Details</button>` : ''}</div>`).join('');
  return `<details class="pull-card" ${count('bad') ? 'open' : ''}><summary><span class="dot dot-${checksState(checks)}"></span><b>Checks</b> <span class="note">${about}</span></summary>${rows}</details>`;
}

/** The first page of a pull request: what it is about and what was said. `relOf` turns GitHub's path into ours. */
export function conversationHtml(ui, pull, files) {
  const relOf = (path) => files.find((f) => repoPath(f.rel, pull.prefix) === path)?.rel;
  const place = (rel, path, item) => (rel
    ? `<button class="link-btn" data-action="pull-goto" data-rel="${escapeHtml(rel)}" data-id="${escapeHtml(item.id)}">${escapeHtml(path)}${item.line == null ? '' : ` · ${placeName(item).toLowerCase()}`}</button>`
    : `<span class="note">${escapeHtml(path)}</span>`);
  const open = pull.threads.filter((t) => !t.resolved);
  const done = pull.threads.filter((t) => t.resolved);
  const thread = (t) => `<div class="pull-place">${place(relOf(t.path), t.path, t)}</div>${threadHtml(ui, t)}`;
  const mine = ui.draft.comments;
  return `<div class="pull-page">
    <div class="pull-card">${commentHtml(ui, { author: pull.author, at: pull.at, body: pull.body })}${words(pull.body) ? '' : '<div class="note">No description.</div>'}</div>
    ${checksHtml(pull.checks)}
    ${pull.started ? '<div class="pull-card note">You started a review on GitHub that is not sent. Finishing the review here sends its comments too.</div>' : ''}
    ${mine.length ? `<h3>Not sent yet</h3>${mine.map((c) => `<div class="pull-place">${place(c.rel, c.rel, c)}</div><div class="pull-thread">${unsentHtml(ui, 'comment', c)}</div>`).join('')}` : ''}
    ${pull.talk.length ? `<h3>Conversation</h3>${pull.talk.map((c) => `<div class="pull-card">${commentHtml(ui, c)}</div>`).join('')}` : ''}
    ${open.length ? `<h3>Comments on lines</h3>${open.map(thread).join('')}` : ''}
    ${done.length ? `<h3>Resolved</h3>${done.map(thread).join('')}` : ''}
  </div>`;
}

export const STATE_WORDS = { OPEN: 'Open', MERGED: 'Merged', CLOSED: 'Closed' };
const DECISIONS = { APPROVED: 'approved', CHANGES_REQUESTED: 'changes requested', REVIEW_REQUIRED: 'needs a review' };

export function pullAbout(ui, pull) {
  const checks = checksState(pull.checks);
  const from = pull.head.owner === pull.author || pull.mine ? pull.head.name : `${pull.head.owner}:${pull.head.name}`;
  return `<span class="pull-state state-${pull.draft && pull.state === 'OPEN' ? 'DRAFT' : pull.state}">${pull.draft && pull.state === 'OPEN' ? 'Draft' : STATE_WORDS[pull.state]}</span>
    <span class="grow about">${escapeHtml(pull.author)} · <span class="commit-id">${escapeHtml(from)}</span> into <span class="commit-id">${escapeHtml(pull.base.name)}</span>${DECISIONS[pull.decision] ? ` · ${DECISIONS[pull.decision]}` : ''}${checks ? ` · <span class="dot dot-${checks}"></span> checks ${CHECK_WORDS[checks]}` : ''}</span>`;
}

/** One pull request in a list. */
export function pullRowHtml(row, shown, ago) {
  const about = [login(row.author), ago(row.updatedAt), row.isDraft ? 'draft' : DECISIONS[row.reviewDecision]].filter(Boolean).join(' · ');
  return `<div class="list-row commit-row pull-row ${shown ? 'selected' : ''}" role="button" tabindex="0" data-click="pull" data-number="${Number(row.number)}" title="${escapeHtml(row.title)}">
    <div class="subject">${escapeHtml(row.title)}</div><div class="meta">#${Number(row.number)} · ${escapeHtml(about)}</div></div>`;
}

/** The three lists, each pull request in the first that fits. */
export function pullGroups({ waiting, mine, open }) {
  const seen = new Set();
  const fresh = (rows) => rows.filter((row) => row?.number && !seen.has(row.number) && seen.add(row.number));
  return [['Waiting for your review', fresh(waiting)], ['Yours', fresh(mine)], ['Others', fresh(open)]].filter(([, rows]) => rows.length);
}

/** The questions before sending a review. */
export function finishHtml(pull, draft) {
  const labels = { COMMENT: ['Comment', 'Without a verdict'], APPROVE: ['Approve', 'It is ready to merge'], REQUEST_CHANGES: ['Request changes', 'Something has to change first'] };
  const size = draftSize(draft);
  const choices = verdicts(pull);
  const chosen = choices.includes(draft.event) ? draft.event : 'COMMENT';
  return `<p>${size ? `${size === 1 ? 'Your comment is' : `Your ${size} comments are`} sent together with this.` : 'You have not commented on any lines.'}${pull.mine && pull.state === 'OPEN' ? ' As this is your own pull request, GitHub only takes comments.' : ''}</p>
    ${choices.length > 1 ? `<div class="pull-verdicts" role="radiogroup" aria-label="Your verdict">${choices.map((c) => `<label><input type="radio" name="pull-event" data-pull-event="${c}" ${c === chosen ? 'checked' : ''} /><b>${labels[c][0]}</b><span class="note">${labels[c][1]}</span></label>`).join('')}</div>` : ''}
    <textarea id="pull-note" class="input" rows="4" aria-label="Note" placeholder="Leave a note${size ? ' (optional)' : ''}">${escapeHtml(draft.note)}</textarea>
    <div id="pull-problem" class="prompt-note" aria-live="polite"></div>`;
}

export const pullIcon = () => icon('pull');
