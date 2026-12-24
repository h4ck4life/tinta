# Tinta

A lean, keyboard-first text editor built in Rust on [Rune](https://github.com/anomalyco/rune).

![Tinta — Markdown split view](assets/screenshots/markdown.png)

## Features

- **Editor** — tabs, resizable split groups, per-tab source/split/preview modes and diagram presets, multi-window, multi-cursor, toggle line comment, move/copy/delete line, fold/unfold at cursor, configurable indentation (spaces/tabs, width 2/4/8) and LF/CRLF conversion, syntax highlighting, folding, word wrap, minimap with click/drag navigation and viewport tracking, auto-save, undo/redo, save/save-all, dirty-tab guards (including per-window close).
- **Markdown** — GFM tables and task lists, Mermaid diagrams, local images, LaTeX math, and a split source/preview with two-way line-level scroll sync.
- **Code intelligence** — external LSP diagnostics with wavy underlines and gutter markers, a Problems panel, type-aware completion, quick fixes, whole-document formatting, go-to-definition (`F12`), go-to-declaration, go-to-type-definition, go-to-implementation, find references (`⇧F12`), Markdown hover cards (mouse or `⌘I`), workspace-wide rename, server-backed organize-imports and generic source action refactors, signature help, and in-file/workspace symbols. Server-backed document symbols upgrade the in-file symbol palette and server-backed workspace symbols replace heuristic results when non-empty; empty/error responses keep heuristic completion, snippets, symbols, and in-file rename working without a language server.
- **Search** — quick open (`⌘P`), command palette, in-file find/replace (seeded from selection, persists across tabs; regex, case, whole word), and background workspace search with include/exclude filters, keyboard result navigation, live progress, cancel (`Esc` or Cancel), and background Replace All in filtered files with an undo stack (open buffers stay dirty, closed files are written directly, regex captures expand as `$1`). Navigation across LSP/symbol/search/diagnostic jumps keeps back/forward history (`⌃-` / `⌃⇧-`, `⌥←` / `⌥→` elsewhere).
- **Git** — staged/unstaged lists, file/hunk/line staging, paginated commit history with a graph rail and commit diffs, file blame, branch picker with remote-tracking branches, safe + force delete, merge/rebase/ff-only pull strategies, fetch/pull/push (with saved push options), conflict resolution, interactive rebase started onto any branch (pauses before the first commit and opens the editable todo), and Continue/Skip/Abort banners (with Skip confirmation) for merge, rebase, cherry-pick, and revert. Background status/rev-parse polling, history pages, and commit diffs run off the UI thread with stale-result guards.
- **Workspace** — gitignore-aware tree with empty folders, inline rename, drag-to-move and Option/Alt-drag (Ctrl on Windows/Linux) copy/duplicate with collision-safe names, reveal in Finder/Explorer/file manager, copy path/relative path, Trash-backed delete, Open folder by path or system folder/file picker in a new window, resizable sidebar, light/dark themes, adjustable font size, and persisted layout/settings.

## Screenshots

| Code intelligence | Commit history |
| --- | --- |
| ![Completion popup](assets/screenshots/completion.png) | ![Commit history](assets/screenshots/history.png) |
| **Merge conflicts** | **Branches & remotes** |
| ![Merge conflict](assets/screenshots/conflict.png) | ![Branch picker](assets/screenshots/branches.png) |

## Install

macOS (Homebrew):

```sh
brew install --cask h4ck4life/tinta/tinta
```

Windows (Scoop):

```powershell
scoop bucket add tinta https://github.com/h4ck4life/scoop-tinta
scoop install tinta
```

## Run

```sh
cargo run --release -- /path/to/workspace
```

Open a file directly with `cargo run --release -- path/to/file`. On macOS:

```sh
scripts/bundle-macos.sh
open target/bundle/Tinta.app
```

## Shortcuts

| Shortcut | Action |
| --- | --- |
| `⌘P` / `⌘⇧P` / `F1` | Quick open / command palette |
| `⌘T` / `⇧⌘O` | Workspace symbol / file symbol |
| `Ctrl+Space` | Completion |
| `⌘I` | Show hover / type info |
| `⌘.` | Quick fix at caret |
| `F12` / `⇧F12` | Go to definition / find all references |
| `⇧⌥⌘F` | Format document (language server) |
| `⌘/` / `⌥↑↓` / `⇧⌥↑↓` / `⇧⌘K` | Toggle line comment / move, copy or delete line |
| `F8` / `⇧F8` | Next / previous problem |
| `⇧⌘M` | Show Problems |
| `F2` | Rename symbol (LSP workspace rename or active file) or inline-rename a tree row |
| `⌘F` / `⌥⌘F` / `⇧⌘F` | Find / replace / workspace search |
| `Ctrl+G` | Go to line |
| `⌘S` / `⇧⌘S` / `⌥⌘S` | Save / save as / save all |
| `⌘W` / `⇧⌘T` | Close tab / reopen tab |
| `⌘1…9` / `Ctrl+Tab` | Switch to tab / next or previous tab |
| `⌘\` | Toggle split editor |
| `⌘B` / `⇧⌘G` | Toggle sidebar / working-tree changes |
| `⌘R` | Refresh workspace |
| `⌘⏎` | Commit staged changes (Enter adds a body line in the message box) |

Full list: `Help: Keyboard shortcuts` in the command palette.

## Verify

```sh
cargo test
cargo check --release
TINTA_DEMO=1 cargo run -- --snap /tmp/tinta.png --scene markdown-split --size 1180x760
```

## Release

```sh
scripts/release.sh 0.1.4
```

Pushing the `vX.Y.Z` tag runs the Release workflow: it builds the universal macOS app bundle and Windows x64/ARM64 zips, publishes the GitHub release, and updates the `homebrew-tinta` cask and `scoop-tinta` manifest through the `HOMEBREW_DEPLOY_KEY` and `SCOOP_DEPLOY_KEY` deploy keys. `SKIP_CHECKS=1 scripts/release.sh 0.1.4` skips the local test/build preflight.

Scenes: `source`, `minimap`, `preview`, `guide`, `markdown-split`, `split`, `split-ratio`, `completion`, `symbols`, `workspace-symbols`, `snippets`, `signature`, `diagram`, `diagram-paper`, `diff`, `diff-split`, `diff-one`, `find`, `replace`, `goto`, `shortcuts`, `history`, `git-graph`, `blame`, `search`, `search-progress`, `newfile`, `delete`, `palette`, `commands`, `branches`, `pull-mode`, `push-options`, `scm`, `conflict`, `rebase-conflict`, `rebase-todo`, `problems`, `quick-fix`, `formatting`, `hover`, `rename`, `tree-rename`, `tree-drag`, `tree-copy`, `python`, `typescript`, `bigfont`, `bigpreview`, `light`, `light-diff`, `light-source`, `folded`, `wrap`, `multicursor`, `save-guard`.

## Limits

- Language servers are external: Tinta auto-starts `rust-analyzer`, `clangd`, `pyright-langserver`, `typescript-language-server`, or `gopls` when present on `PATH`; without one, completion/symbols/rename fall back to heuristics, hover is unavailable, and formatting is skipped; document/workspace symbol requests fall back to heuristic symbols when the server returns empty or an error. Formatting requests the active indentation setting and needs a server that supports `textDocument/formatting`. Go-to-definition and find-references need a ready server, list multiple results in the location palette, and ignore locations outside the workspace. No refactors beyond server quick fixes, rename, `source.organizeImports`, and the `Editor: Source actions…` palette for server `source.*` code actions. Snippets select the first placeholder; signatures are line-based. Files larger than 8 MB are refused on open with a status message, non-UTF-8 files are rejected, workspace search skips files over 512 KB, workspace symbol indexing caps files at 2,000 and 128 KB each, and the Explorer lists up to 20,000 files / 10,000 folders.
- Git push options are space-separated saved tokens applied to Push; servers that do not advertise push options reject the push. Interactive rebase start and todo editing require the merge backend (the legacy am backend has no todo). Line/hunk actions cover modified text files; blame reflects the saved file.
- `File: Open folder by path…` takes an absolute, relative or `~` path; `File: Open folder (system picker)…` and `File: Open file (system picker)…` use the OS dialog (`osascript` on macOS, PowerShell on Windows, `zenity`/`kdialog` on Linux — install one on Linux). Workspace search scans up to the configured file cap and stops at the configured hit cap (defaults 3,000 files / 200 hits; adjustable up to 50,000 files / 5,000 hits; cancellable while running) and shows an explicit truncation banner suggesting narrower include/exclude filters; `Search: Use extended limits` (10,000/1,000), `Search: Use maximum limits` (50,000/5,000), and `Search: Use default limits` persist the chosen caps. Include/exclude accept comma-separated directory names or globs with `*`, `?`, `**/` segments, `[a-z]`/`[!a-z]` character classes, `{a,b}` alternatives, leading/trailing `/` anchoring, `!` negation (last match wins, including re-includes), and backslash-escaped commas/spaces/wildcards (e.g. `notes\ one.txt`). Replace All runs on a worker thread for the same filtered file list, keeps undo/redo stacks of the last 10 replacements (`Undo`/`Redo` or the matching palette commands) that skip files edited since the replace, and `Replace Match` edits only the selected result in its buffer; closed-file writes and undo stacks are backed by a per-window streamed on-disk undo journal (no fixed size cap, survives restart, corrupt/truncated journals are ignored), while open buffers stay dirty until saved. Commit history loads 50 commits per page with a Load more button; background Git polling runs every 2 seconds (and immediately after saves and Git actions), while history pages and commit diffs load on worker threads and drop stale results by generation. Explorer drag-and-drop moves or copies (Option/Alt, or Ctrl on Windows/Linux) with ` copy` collision naming; folder copy includes hidden contents but skips symlinks and nested `.git` directories; empty ignored folders stay hidden.
- Main and secondary window layouts persist in per-window/workspace session files beside `state.conf` (tabs, split groups and ratio, per-tab view/diagram preset plus caret, scroll line and collapsed folds, sidebar, push options, explicitly empty sessions, and native window placement); switching workspaces restores each workspace's own tabs. Open secondary windows are recorded in `windows.conf` and restored on the next normal launch (up to 8; closing one individually removes it, explicit-file launches skip restore, and quitting preserves the registry). Geometry restores through Rune placement with minimized/zero-size guards; on Wayland window position is compositor-owned, and geometry callbacks are native-only (headless tests cover encoding/session wiring, not native screen placement). Global preferences (font size, theme, sidebar/layout prefs, wrap, minimap, indentation, auto-save, pull strategy, search caps) are stored in `prefs.conf` shared by every window; preference edits from any window are merged and picked up by other open windows on the next sync tick.
- macOS arm64 is the primary interactive target; CI builds Windows and Intel macOS.

## License

MIT. Rune and its component libraries are MIT-licensed by Anomaly; fonts and tokens come from `rune-theme-opencode`.
