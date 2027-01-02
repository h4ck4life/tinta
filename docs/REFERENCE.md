# Reference

Everything Tinta does, its shortcuts, and its limits. For a short introduction see the [README](../README.md).

## Shortcuts

macOS shortcuts shown. Windows uses `Ctrl` instead of `⌘`.

| Shortcut | Action |
| --- | --- |
| `⌘P` / `⇧⌘P` | Go to file / command palette |
| `⌃Tab` | Switch to the last used file; hold `⌃` and press `Tab` again to go further back |
| `⇧⌘A` | Search the open files, and close them from the list (`⌘W`) |
| `⇧⌘]` / `⇧⌘[` | Next / previous tab (`Ctrl+PageDown` / `Ctrl+PageUp` on Windows) |
| `⌘F` / `⌥⌘F` / `⇧⌘F` | Find / replace / search in all files, for the selected text if there is any |
| `F4` / `⇧F4` | Next / previous search result |
| `⌘O` / `⌘N` / `⌥⌘N` / `⇧⌘N` | Open file / new note / new file / new window |
| `⌘S` / `⇧⌘S` / `⌥⌘S` | Save / save as / save all |
| `⌘T` / `⇧⌘O` | Symbols in workspace / in file |
| `F12` / `⇧F12` / `F2` | Go to definition / find references / rename |
| `⌃−` / `⌃⇧−` | Back / forward after a jump (`Alt+←` / `Alt+→` on Windows) |
| `⌥F3` / `⇧⌥F3` | Next / previous change since the last staged version, or in the diff on screen |
| `N` / `P`, `J` / `K`, `V` | In a review: next / previous change, next / previous file, mark as viewed |
| `C`, `⌘Enter` | In a pull request: comment on the current change, add the comment |
| `F8` / `⌘.` / `⇧⌥F` | Next problem / suggest fixes / format |
| `Ctrl+Space` | Trigger completion |
| `⌘/` / `⇧⌘K` | Toggle line comment / delete line |
| `⌘+` / `⌘−` / `⌘0` / `⌘1` | Image zoom in/out / fit / 100% (text tabs: `⌘+`/`⌘−`/`⌘0` font size, `⌘1` switches tab) |
| `⌃G` | Go to line |
| `⌘,` | Settings |
| `⌘\` / `⌘B` | Split editor / toggle sidebar |
| `⌘⏎` | Commit staged changes, from the commit box |

**Help: Keyboard Shortcuts** in the command palette has the full list.

## Features in detail

- **Editor**: tabs you can drag. Files you only look at share one tab, shown in italics, until you edit the file or double-click it; `Enter` in the file list keeps it at once. Tabs also can be searched and switched by last use. Split groups, multi-cursor, undo/redo, folds, word wrap, minimap, auto-save, indentation and LF/CRLF conversion, session restore. Unsaved text is kept as drafts and comes back after a crash. Files changed by other programs reload on their own, and saving never overwrites such a change without asking.
- **Notes**: `⌘N`, the plus beside the tabs, or a double-click on the empty part of the tab bar opens a blank tab that needs no file. Notes keep themselves and come back whenever Tinta opens, in any folder, until you close their tab. Saving one makes it a file, in the folder you choose. Notes of a closed extra window move to the main one the next time Tinta starts.
- **Markdown**: GFM tables and task lists, Mermaid, local images, LaTeX math, split preview with two-way scroll sync. Narrow panes stack the preview below the source and hide the minimap. Export SVG in a Mermaid file renders the current text and asks before replacing an existing file. External links in previews, hover cards, and completion documentation open in the default browser.
- **Images & SVG**: Native read-only viewer for PNG, JPEG, GIF, WebP, BMP and ICO (first frame), plus SVG preview with editable source and XML formatting. Use fit/100% shortcuts, Cmd/Ctrl + wheel, or trackpad pinch to zoom up to 1600%. Fit can go below 10% to show the whole image. Scroll or drag to pan. The status bar shows dimensions, format and zoom. Each tab restores its zoom with the session.
- **Code intelligence**: LSP diagnostics, completion, quick fixes, formatting, definitions, references, hover, rename, organize imports, code actions, and symbols. Picking a completion from another file adds its import when the server offers one. Built-in JSON, YAML, XML and SVG-source formatting works offline; programming languages use LSP formatting or auto-detected external formatters (`prettier`, `rustfmt`, `gofmt`, `ruff`/`black`, `clang-format`, `stylua`, `shfmt`). Heuristic fallback covers diagnostics, completion, symbols and rename.
- **Coverage**: loads existing LCOV and Cobertura XML reports with covered, partial and uncovered gutter markers plus a subtle line tint. Hover a gutter marker for line hit and branch counts. Click the status summary for active-file and workspace totals, Load Report, Refresh, Toggle overlay and Clear. Standard report paths are detected automatically, the selected report is remembered per workspace, report changes reload automatically, and edited or outdated files are marked stale until refreshed.
- **Search**: go to file (recent files first, `name:12` for a line), command palette, find/replace with a match count, workspace search with glob filters, live progress and cancel. Results follow the files as they change. Replace All first shows how many matches change in which files, lets you leave files out, and can be undone.
- **Git**: changed files colored in the file tree, markers beside changed lines, staging by file, hunk or line, stashes, diffs, history with live full-history commit search (message, author, hash; every word must match and matches are highlighted), blame, branches, fetch/pull/push with progress and cancel, first-time publishing, a force push that shows what it replaces and never overwrites commits you have not fetched, optional automatic fetch, conflict resolution (Ours, Theirs or Both), and merge/rebase/cherry-pick/revert. Right-click History rows, the selected commit header, changed-file chips, or Blame rows to copy full or short commit IDs; Pressing a commit in Blame reviews it. Right-click a file in Files to compare it with Previous (HEAD), or with a branch, tag or commit picked from a searchable list; merge and rebase use the same list. Failures show a persistent summary with a plain explanation, Git's own message, and the next step as a button, such as Rebase and Push.
- **Pull requests** (GitHub.com and GitHub Enterprise): the Git panel lists the ones waiting for your review, your own and the others; **Review Pull Request…** opens any by title, number or address. Your branch and files stay as they are. Press a line number to comment, drag or press with Shift for several lines, reply to and resolve comments. Everything you write stays on your computer, also after quitting, until **Finish Review** sends it in one go as a comment, an approval or a request for changes. If the author pushes new commits first, Tinta tells you and moves your comments along with their lines. Merge when the checks and rules allow it. Needs GitHub's [`gh`](https://cli.github.com) tool, signed in with `gh auth login`; Tinta stores no password or token.
- **Git panel**: the branch name switches to another branch or starts a new one. The button beside it is what makes sense now: check the server, **Pull**, **Push** or **Publish**; the `⋯` menu always has all of them, with **Amend Last Commit…** and **Who Changed Each Line** for the open file. The commit box shows when there is something to commit.
- **Review**: **Review this branch** in the Git panel (or the command **Review Branch**) lists everything the current branch changed since it split from the main branch, including work that is not committed, with lines added and removed. Go through it file by file, or one commit at a time; either end can be another branch, tag or commit. Files are marked as viewed until Tinta closes, and lose the mark when they change. Diffs color the code and mark the words that changed; **Ignore Spacing** in the `⋯` menu leaves out changes that are only spaces; pressing a line number opens the file there. Very long diffs and lines are cut short, with a button for the rest of a diff.
- **Workspace**: the open folder and where it is above the file list; press it to copy the path or open another. Gitignore-aware tree that remembers which folders are open, rename, drag move/copy, Trash delete, recents, system pickers, calm light and dark themes that can follow the system, one page of settings, and multi-window layouts. Right-click a tab to Show in Files without switching tabs, or reveal the file in Finder / File Explorer.
- **Consistent files**: `.editorconfig` sets indentation, line endings, trailing spaces and the final newline. Without one, trimming and the final newline can be turned on in the command palette.
- **Safe to look around**: Git, language servers and formatters can run code that is stored in a folder, so none of them start until you say you trust it. Reading, searching and editing work without that.
- **Fast**: opens in about half a second with 12 tabs in a folder of 30,000 files, and typing stays quick in files of 100,000 lines. See [Performance notes](PERFORMANCE.md) for the measurements.

## Settings and limits

- **Language servers**
  - Looked up on `PATH`: `rust-analyzer`, `clangd`, `pyright-langserver`, `typescript-language-server`, `gopls`, `jdtls`, `kotlin-language-server`.
  - Override with `TINTA_LSP_RUST`, `TINTA_LSP_CLANGD`, `TINTA_LSP_PYTHON`, `TINTA_LSP_TYPESCRIPT`, `TINTA_LSP_GO`, `TINTA_LSP_JAVA`, or `TINTA_LSP_KOTLIN`.
  - Without a server, diagnostics hovers, completion, symbols, and rename use heuristics. Built-in formatters cover `.json`, `.yaml`/`.yml`, `.xml` and `.svg` source. Formatting other code languages, hover, and definitions require a server. JSONC is not reformatted to avoid losing comments.
- **External formatters**
  - Auto-detected project-local binaries win: `node_modules/.bin/prettier`, then `.venv`/`venv` `ruff` or `black`, then tools on `PATH`. Project config files apply because formatters run from the workspace root with a 10 second timeout.
  - Override any language with `TINTA_FORMAT_RUST`, `TINTA_FORMAT_PYTHON`, `TINTA_FORMAT_JAVASCRIPT`, `TINTA_FORMAT_TYPESCRIPT`, `TINTA_FORMAT_GO`, `TINTA_FORMAT_CPP`, `TINTA_FORMAT_JAVA`, `TINTA_FORMAT_LUA`, `TINTA_FORMAT_SHELL`, `TINTA_FORMAT_CSS`, `TINTA_FORMAT_HTML`, `TINTA_FORMAT_MARKDOWN`, or `TINTA_FORMAT_JSONC`. The value is a command line, and `{file}` expands to the workspace-relative path.
  - **Format when saving** in Settings (`⌘,`) runs the formatter with each save. A formatter that fails or needs more than 5 seconds does not hold the save up. Auto save never formats.
- **Images and SVG**
  - Raster images are read-only with a 64 MB file cap. Corrupt or oversized files show an explicit viewer error.
  - GIF and WebP previews use the webview decoder. Pan and zoom reset only their tab state; zoom restores with the session.
  - SVG source is editable text under the 8 MB text cap. Preview renders inside an isolated image context: scripts do not execute and external files, URLs and resources are not fetched.
- **Coverage**
  - Reads LCOV (`.info`, `.lcov`) and Cobertura XML reports up to 32 MB. It does not run tests or generate reports.
  - One active report per workspace. Only files inside the workspace are mapped.
  - Line numbers come from the report. Files edited after loading are dimmed and marked stale until the report reloads.
  - Reports provide line and branch counts, not the names of tests covering each line.
- **Size limits**
  - Text files (including SVG source) must be UTF-8 under 8 MB.
  - Workspace search covers files up to 8 MB and stops at 100,000 files / 2,000 hits; **Search Limits** in the command palette changes both.
  - Workspace symbols index up to 2,000 files under 128 KB each.
  - The file tree lists up to 100,000 files / 50,000 folders and says so when there are more.
- **Platforms**
  - Windows needs the [WebView2 runtime](https://developer.microsoft.com/microsoft-edge/webview2/), which Windows 11 and current Windows 10 already include.
  - macOS arm64 is the primary target. CI also builds Windows x64/ARM64 and Intel macOS.
  - Linux is not built or tested, although parts of the code allow for it.
  - Up to 8 secondary windows restore.
  - Git push options require server support. Interactive rebase requires Git's merge backend.
