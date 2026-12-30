# UI/UX checklist

The Tauri frontend keeps the same keyboard-first interaction model as earlier releases.

## Automated checks

```sh
npm test
cargo test --locked
```

- `npm test` runs the frontend unit tests and a real Chromium end-to-end suite against the
  bundled `dist/` UI with a mocked Tauri IPC backend. The E2E suite drives 18 workflow
  groups: workspace boot and diagnostics, editor typing/save, command palette theme switch,
  workspace search and cancellation, Replace All with undo/redo, coverage markers, stale
  reload and overlay toggle, Markdown/Mermaid preview and external links, secondary-window
  opening, SVG source/preview editing, auto-save, folds and multi-cursor editing, LSP
  completion/hover/definition/rename/formatting/code actions, image viewer zoom, Git
  staging/commit, branch/fetch/pull/push, merge conflict continue, rebase abort and todo
  editing, history search/diff, and split/session persistence.
- Rust tests cover path normalization, bounded file reads/writes, workspace search
  cancellation and replace filters, Replace All undo/redo journals, Git status/stage/commit/
  history/blame/error recovery, LSP framing and edit normalization, built-in and external
  formatter selection, coverage parsing and mapping, session/settings persistence,
  multi-window registry, Git branch/merge-conflict/rebase/cherry-pick/revert and local
  remote fetch/pull/push flows, coverage reload, LSP event payload contracts, and Trash
  backends.

## Manual verification matrix

Run the app and verify at 900×560 and 1600×1000 in both dark and light themes:

- Top bar, sidebar, editor panes, and status bar stay inside the window with no overlap.
- Files, Search, Git, and Problems sidebars scroll independently; long paths and branch
  names truncate without pushing actions off-screen.
- Markdown split preview renders GFM tables/task lists, KaTeX math, local images, and
  Mermaid diagrams without clipping in narrow panes.
- Images zoom with `⌘+`/`⌘−`/`⌘0`/`⌘1`, wheel/trackpad pinch, and drag pan; SVG preview
  updates from source; diagram SVG export writes a file beside the source.
- Dialogs (command palette, quick open, prompts, Git error details, shortcuts) stay in the
  window, keep keyboard focus, and close with Escape.
- Dirty close shows the save/discard/cancel guard; saved sessions restore tabs, split
  layout, view modes, theme, font size, sidebar width, and image zoom.
- Git failures show full stderr, recovery actions, and persist until dismissed.
