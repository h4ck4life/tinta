# Tinta

A lean, keyboard-first text editor built with a Rust backend and [Tauri 2](https://tauri.app): file tree, Git, code intelligence, and Markdown/Mermaid preview with two-way scroll sync. The webview UI is bundled with CodeMirror 6, marked, KaTeX and Mermaid.

![Tinta in the dark theme, with a Markdown file beside its preview](assets/screenshots/markdown.png)

![Tinta in the light theme, with changed lines marked beside the code](assets/screenshots/editor-light.png)

## Install

**macOS (Homebrew):**

```sh
brew tap h4ck4life/tinta
brew trust h4ck4life/tinta
brew install --cask tinta
```

**Windows (Scoop):**

```powershell
scoop bucket add tinta https://github.com/h4ck4life/scoop-tinta
scoop install tinta/tinta-editor
```

The Scoop manifest is named `tinta-editor` to avoid colliding with the unrelated `tinta` app in Scoop's Extras bucket. The installed command is still `tinta`.

Pre-built downloads are on the [releases page](https://github.com/h4ck4life/tinta/releases).

## Features

- **Editor**: tabs you can drag, search and switch by last use, split groups, multi-cursor, undo/redo, folds, word wrap, minimap, auto-save, indentation and LF/CRLF conversion, session restore. Unsaved text is kept as drafts and comes back after a crash. Files changed by other programs reload on their own, and saving never overwrites such a change without asking.
- **Markdown**: GFM tables and task lists, Mermaid, local images, LaTeX math, split preview with two-way scroll sync. External links in previews, hover cards, and completion documentation open in the default browser.
- **Images & SVG**: Native read-only viewer for PNG, JPEG, GIF, WebP, BMP and ICO (first frame), plus SVG preview with editable source and XML formatting. Zoom 10%–1600% with fit/100% shortcuts, Cmd/Ctrl + wheel, trackpad pinch, scroll/drag pan, and status-bar dimensions, format and zoom; per-tab zoom restores with the session.
- **Code intelligence**: LSP diagnostics, completion, quick fixes, formatting, definitions, references, hover, rename, organize imports, code actions, and symbols. Picking a completion from another file adds its import when the server offers one. Built-in JSON, YAML, XML and SVG-source formatting works offline; programming languages use LSP formatting or auto-detected external formatters (`prettier`, `rustfmt`, `gofmt`, `ruff`/`black`, `clang-format`, `stylua`, `shfmt`). Heuristic fallback covers diagnostics, completion, symbols and rename.
- **Coverage**: loads existing LCOV and Cobertura XML reports with covered, partial and uncovered gutter markers plus a subtle line tint. Hover a gutter marker for line hit and branch counts. Click the status summary for active-file and workspace totals, Load Report, Refresh, Toggle overlay and Clear. Standard report paths are detected automatically, the selected report is remembered per workspace, report changes reload automatically, and edited or outdated files are marked stale until refreshed.
- **Search**: quick open (recent files first, `name:12` for a line), command palette, find/replace with a match count, workspace search with glob filters, live progress, cancel, and undoable Replace All.
- **Git**: changed files colored in the file tree, markers beside changed lines, staging by file, hunk or line, stashes, diffs, history with live full-history commit search (message, author, hash; every word must match and matches are highlighted), blame, branches, fetch/pull/push with progress and cancel, first-time publishing, a force push that shows what it replaces and never overwrites commits you have not fetched, optional automatic fetch, conflict resolution (Ours, Theirs or Both), and merge/rebase/cherry-pick/revert. Right-click History rows, the selected commit header, changed-file chips, or Blame rows to copy full or short commit IDs; History also compares a commit against HEAD, the working tree, or one file. Right-click a file in Files to compare with Previous (HEAD) or Compare with Specific… and search that file's commits in the palette. Failures show a persistent summary with a plain explanation, Git's own message, and the next step as a button, such as Rebase and Push.
- **Workspace**: gitignore-aware tree, rename, drag move/copy, Trash delete, recents, system pickers, calm light and dark themes, one page of settings, and multi-window layouts. Right-click a tab to Show in Files without switching tabs, or reveal the file in Finder / File Explorer.
- **Consistent files**: `.editorconfig` sets indentation, line endings, trailing spaces and the final newline. Without one, trimming and the final newline can be turned on in the command palette.
- **Safe to look around**: Git, language servers and formatters can run code that is stored in a folder, so none of them start until you say you trust it. Reading, searching and editing work without that.
- **Fast**: opens in about half a second with 12 tabs in a folder of 30,000 files, and typing stays quick in files of 100,000 lines. See [docs/PERFORMANCE.md](docs/PERFORMANCE.md) for the measurements.
- **Lean by design**: no AI features, telemetry, or integrated terminal.

## Shortcuts

macOS shortcuts shown. Windows uses `Ctrl` instead of `⌘`.

| Shortcut | Action |
| --- | --- |
| `⌘P` / `⇧⌘P` | Quick open / command palette |
| `⌃Tab` | Switch to the last used file; hold `⌃` and press `Tab` again to go further back |
| `⇧⌘A` | Search the open files, and close them from the list (`⌘W`) |
| `⇧⌘]` / `⇧⌘[` | Next / previous tab (`Ctrl+PageDown` / `Ctrl+PageUp` on Windows) |
| `⌘F` / `⌥⌘F` / `⇧⌘F` | Find / replace / workspace search |
| `⌘O` / `⌘N` / `⇧⌘N` | Open file / new file / new window |
| `⌘S` / `⇧⌘S` / `⌥⌘S` | Save / save as / save all |
| `⌘T` / `⇧⌘O` | Symbols in workspace / in file |
| `F12` / `⇧F12` / `F2` | Go to definition / find references / rename |
| `⌃−` / `⌃⇧−` | Back / forward after a jump (`Alt+←` / `Alt+→` on Windows) |
| `⌥F3` / `⇧⌥F3` | Next / previous change since the last staged version |
| `F8` / `⌘.` / `⇧⌥F` | Next problem / code actions / format |
| `Ctrl+Space` | Trigger completion |
| `⌘/` / `⇧⌘K` | Toggle line comment / delete line |
| `⌘+` / `⌘−` / `⌘0` / `⌘1` | Image zoom in/out / fit / 100% (text tabs: `⌘+`/`⌘−`/`⌘0` font size, `⌘1` switches tab) |
| `⌃G` | Go to line |
| `⌘,` | Settings |
| `⌘\` / `⌘B` | Split editor / toggle sidebar |
| `⌘⏎` | Commit staged changes, from the commit box |

Open the command palette and run **Help: Keyboard Shortcuts** for the full list, which you can filter.

## Build

The frontend in `web/` is bundled into `dist/` (committed so `cargo build` works offline). Rebuild it after frontend edits:

```sh
npm ci
npm run build
cargo run --release -- /path/to/workspace
```

Build a macOS app bundle:

```sh
scripts/bundle-macos.sh
open target/bundle/Tinta.app
```

## Verify

```sh
cargo test
npm test
cargo check --release
```

Releases are cut with `scripts/release.sh <version>`, which runs the checks and pushes a tag. GitHub Actions builds the macOS universal and Windows x64/ARM64 Tauri binaries and updates the Homebrew/Scoop manifests. The macOS app is signed and notarized when the Apple secrets listed in `.github/workflows/release.yml` are set.

`npm test` needs a browser: Chrome, Chromium, Edge, or `npx playwright install chromium`. On macOS also run `TINTA_E2E_BROWSER=webkit npm test` (after `npx playwright install webkit`), since the app itself uses WebKit there. `TINTA_E2E_SLOW=6 npm test` imitates a slow machine in Chromium.

## Limits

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
- **Testing gaps**
  - Build and test instructions are in [docs/PERFORMANCE.md](docs/PERFORMANCE.md) and the UI/UX checklist is in [docs/UI_AUDIT.md](docs/UI_AUDIT.md).
  - Manual testing across every display configuration and real-window interaction on Windows remain unverified.

## License

MIT. Tauri is MIT/Apache-2.0 licensed. The frontend uses CodeMirror (MIT), marked (MIT), DOMPurify (MPL-2.0/Apache-2.0), KaTeX (MIT) and Mermaid (MIT). The Geist and Geist Mono fonts are licensed under the [SIL Open Font License](licenses/Geist-OFL.txt).
