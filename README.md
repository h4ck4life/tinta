# Tinta

A lean, keyboard-first text editor built in Rust on [Rune](https://github.com/anomalyco/rune) — native file tree, Git, code intelligence, and Markdown/Mermaid preview with two-way scroll sync.

![Tinta — Markdown split view](assets/screenshots/markdown.png)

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

The Scoop manifest is named `tinta-editor` to avoid colliding with the unrelated `tinta` app in Scoop's Extras bucket; the installed command is still `tinta`.

Pre-built downloads are on the [releases page](https://github.com/h4ck4life/tinta/releases).

## Features

- **Editor** — tabs, split groups, multi-cursor, undo/redo, folds, word wrap, minimap, auto-save, indentation and LF/CRLF conversion, session restore.
- **Markdown** — GFM tables and task lists, Mermaid diagrams, local images, LaTeX math, split preview with two-way scroll sync.
- **Code intelligence** — external LSP diagnostics with inline underlines and problem-message hovers, auto-completion (debounced while typing, plus `Ctrl+Space`), quick fixes, formatting, definitions, references, hover, rename, organize imports, source actions, signatures, and symbols. Heuristic fallback works without a server.
- **Search** — quick open, command palette, in-file find/replace, background workspace search with glob filters, live progress, cancel, and undoable Replace All.
- **Git** — staging, diffs, history, blame, branches, fetch/pull/push, conflict resolution, and merge/rebase/cherry-pick/revert flows.
- **Workspace** — gitignore-aware tree, inline rename, drag move/copy, Trash delete, recent files/folders in the palette and welcome view, system pickers, light/dark themes, and persisted multi-window layouts.
- **Lean by design** — no AI features, no usage telemetry, no integrated terminal. Only the editor, workspace, Git, and Markdown essentials.

## Shortcuts

macOS shortcuts shown; Windows/Linux use `Ctrl` instead of `⌘`.

| Shortcut | Action |
| --- | --- |
| `⌘P` / `⇧⌘P` | Quick open / command palette |
| `⌘F` / `⌥⌘F` / `⇧⌘F` | Find / replace / workspace search |
| `⌘S` / `⇧⌘S` | Save / save as |
| `⌘T` / `F12` / `F2` | Workspace symbols / go to definition / rename |
| `Ctrl+Space` | Trigger completion |
| `⌘/` / `⇧⌘K` | Toggle line comment / delete line |
| `⌘\` / `⌘B` | Split editor / toggle sidebar |
| `⌘⏎` | Commit staged changes |

Open the command palette and run **Help: Keyboard shortcuts** for the full list.

## Build

```sh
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
cargo check --release
TINTA_DEMO=1 cargo run -- --snap /tmp/tinta.png --scene markdown-split --size 1180x760
```

## Limits

- Language features need an external server on `PATH` (`rust-analyzer`, `clangd`, `pyright-langserver`, `typescript-language-server`, `gopls`, `jdtls`, or `kotlin-language-server`). Override any server with `TINTA_LSP_RUST`, `TINTA_LSP_CLANGD`, `TINTA_LSP_PYTHON`, `TINTA_LSP_TYPESCRIPT`, `TINTA_LSP_GO`, `TINTA_LSP_JAVA`, or `TINTA_LSP_KOTLIN`. Without one, diagnostic problem-message hovers and completion/symbol/rename heuristics still work; symbol hover, formatting, and definitions require a server.
- Files must be UTF-8 text under 8 MB. Workspace search skips files over 512 KB and defaults to 3,000 files / 200 hits (configurable up to 50,000 / 5,000). Workspace symbols index up to 2,000 files under 128 KB each; the Explorer lists up to 20,000 files / 10,000 folders.
- System pickers use `osascript` on macOS, PowerShell on Windows, and `zenity` or `kdialog` on Linux. Git push options require server support; interactive rebase requires Git's merge backend.
- Up to 8 secondary windows restore on normal launch. Window placement is native-only, and on Wayland it is compositor-owned. macOS arm64 is the primary target; CI also builds Windows x64/ARM64 and Intel macOS.
- Performance numbers are measured with Rune's headless runtime and a native Metal window on macOS arm64 (see `docs/PERFORMANCE.md`); Windows performance and native Windows frame timing are not yet benchmarked. Automated headless UI layout/snapshot audits cover all demo scenes across minimum/large windows, light/dark themes, font scaling, and 1×/1.5×/2× scales, and a native window-script smoke suite covers macOS interactive typing/saving/dialogs/theme/scale (see `docs/UI_AUDIT.md`); physical manual sessions across every Windows/macOS display configuration, including real-window interaction on Windows, remain unverified.

## License

MIT. Rune and its component libraries are MIT-licensed by Anomaly; fonts and tokens come from `rune-theme-opencode`.
