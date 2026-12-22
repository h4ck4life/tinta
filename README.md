# tinta

A lean, keyboard-first text editor built in Rust on [Rune](https://github.com/anomalyco/rune).

- **File browser** — a gitignore-aware file tree with a fuzzy filter, plus `⌘P` to jump to any file.
- **Text editor** — tabs, syntax highlighting (190 languages), line numbers, undo/redo, multi-caret
  editing, auto-indent and bracket matching from `rune-kit`'s native `CodeEditor`.
- **Git working-tree diff** — changed files against `HEAD` (modified, added/untracked, deleted),
  unified or split, with syntax colour and word-level highlights.
- **Markdown viewer** — rendered CommonMark + GFM (tables, task lists, code highlighting) with
  native **Mermaid** diagrams in fences.
- **Diagram studio (Pele-style)** — open a `.mmd`/`.mermaid` file for a live split view: edit
  Mermaid source on the left, see the rendered diagram on the right, restyle it with five colour
  presets (**Default, Paper, Ocean, Forest, Sunset**) and **Export SVG** next to the source file.

No webview, no telemetry, no network access. One native GPU window.

## Requirements

- Rust stable (built and tested with 1.100.1) and `git` on `PATH`.
- Linux also needs the usual runtime libraries: `libxkbcommon0` and `libwayland-client0`
  (plus `mesa-vulkan-drivers` / `libxkbcommon-x11-0` for X11 or software Vulkan).

Rune is pinned to a `dev` revision in `Cargo.toml`. The first build fetches and compiles Rune
(several minutes); later builds are incremental.

## Build and run

```sh
cargo run --release -- .            # open the current folder
cargo run --release -- path/to/dir  # open another folder
cargo run --release -- path/to/file # open a folder with one tab focused
```

A release binary lands at `target/release/tinta`; copy or symlink it anywhere.

### Environment variables

| Variable | Effect |
| --- | --- |
| `TINTA_ROOT=/path` | Workspace folder, same as a CLI argument (handy for scripts). |
| `TINTA_DEMO=1` | In-memory demo workspace (used for the headless screenshots below). |

### Headless snapshots

Debug builds embed Rune's headless tooling: render a named scene straight to PNG without a window.

```sh
TINTA_DEMO=1 cargo run -- --snap /tmp/tinta-preview.png --scene preview --size 1180x760
TINTA_DEMO=1 cargo run -- --snap /tmp/tinta-diagram.png --scene diagram --size 1180x760
TINTA_DEMO=1 cargo run -- --snap /tmp/tinta-diff.png    --scene diff    --size 1180x760
TINTA_DEMO=1 cargo run -- --snap /tmp/tinta-palette.png --scene palette --size 1180x760
```

Scenes: `source`, `preview`, `guide`, `diagram`, `diagram-paper`, `diff`, `diff-split`, `palette`,
`commands`, `light`, `light-diff`. Point `TINTA_ROOT` at a real repository instead of `TINTA_DEMO`
to snapshot actual files and git changes.

## Keyboard shortcuts

| Shortcut | Action |
| --- | --- |
| `⌘P` / `Ctrl+P` | Jump to file (fuzzy, `↑↓` to move, `↵` open, `Esc` close) |
| `⌘⇧P` / `Ctrl+Shift+P` | Command palette |
| `⌘S` | Save current tab |
| `⌘W` | Close current tab |
| `⌘B` | Toggle sidebar |
| `⌘⇧G` | Show / hide working-tree changes |
| `⌘R` | Refresh files, git changes, reload clean tabs from disk |
| `⌘1` … `⌘9` | Switch to tab N |
| `⌘Z` / `⇧⌘Z` | Undo / redo (inside the editor) |
| `j` / `k` / `]` / `[` | Move between hunks / files while changes are shown |

Other gestures: click a file in the tree (or double-click / `↵` on the selection) to open it, use
the **Source | Split | Preview** (or **Diagram**) segmented control in a Markdown/Mermaid tab
header, and press `Save` or **Refresh** in the changes header when needed.

The editor picks up external edits automatically: a 1-second poll reloads clean tabs when their
file changes on disk and refreshes the changes view when `git status` changes. Tabs with unsaved
edits are never overwritten.

## The diagram studio (Pele as spec)

[Pele](https://github.com/obsidianmd/pele) (the Mermaid renderer behind the Pele Editor plugin for
Obsidian) is the reference for what the diagram experience should feel like: diagram source stays
in the editor while the rendered diagram updates live beside it, and the user can restyle the
diagram and export it without leaving the document.

Tinta implements that loop natively with Rune's built-in Mermaid engine (flowcharts, sequence,
state, class, ER, gantt, pie, mindmap, timeline, journey, gitGraph, quadrant, xychart, sankey,
block, requirement and C4 diagrams):

- Open `*.mmd` or `*.mermaid` → **Source | Split | Diagram**. Split shows the code editor and the
  rendered diagram side by side, live as you type.
- **Presets** recolour surfaces, node fills/borders, lines, labels and notes:
  `Default` (follows the UI theme), `Paper`, `Ocean`, `Forest`, `Sunset`.
- **Export SVG** writes a standalone `<name>.svg` next to the source file (status bar confirms the
  path) using the same preset colours.
- Markdown tabs get the same Mermaid renderer inside **Split** and **Preview** for ```` ```mermaid ````
  fences.
- If a diagram is incomplete while typing, the studio shows the parser's message and the list of
  supported diagram types instead of a blank pane.

Not yet implemented from Pele's feature set: per-element colour picking, animations and PNG/PDF
export.

## How it works

Single binary crate (`src/`):

| File | Responsibility |
| --- | --- |
| `app.rs` | Pure state and logic: workspace scan, git changes, diffs, tabs, save, fuzzy ranking, palette commands and key handling. |
| `ui.rs` | Read-only `view(&App, &mut Cx<App>) -> El` rendering every pane with `rune-kit` components. |
| `theme.rs` | Diagram colour presets and SVG export via `rune_kit::mermaid`. |
| `demo.rs` | In-memory demo workspace for headless snapshots. |
| `main.rs` | `AppSpec`, scenes, CLI/env resolution, and integration tests driven by Rune's headless `Runtime`. |

Design choices:

- **Git**: shells out to `git status --porcelain=v1 -z` (handles renames and untracked files),
  reads the `HEAD` copy with `git show HEAD:<path>` and builds each file's diff with
  `FileDiff::between` from the current bytes on disk. That handles modified, added/untracked,
  deleted and staged-vs-HEAD changes without parsing patch text, and marks binary files instead of
  diffing them.
- **Files**: `git ls-files --cached --others --exclude-standard` inside a repository (so
  `.gitignore` is respected), falling back to a bounded directory walk outside git.
- **Diffs** are read-only and reflect the working tree against `HEAD`, not commit history.
- **Theme**: follows the system appearance with an in-app light/dark override; fonts and tokens come
  from `rune-theme-opencode`.

## Verification

All commands were run from this directory on macOS (aarch64, Rust 1.100.1, Rune rev `c91e65b`).

- `cargo test` — **13 passed, 0 failed**:
  - fuzzy ranking and token ordering; extension/language detection; `git status -z` parsing incl.
    renames/untracked; SVG output name derivation;
  - real temp git repo → working-tree changes for modified, deleted and added files, diff line
    counts, clean tree after commit;
  - poll reloads clean tabs edited outside the editor, picks up new changes, leaves dirty tabs
    untouched;
  - headless `Runtime` tests: all scenes render (`source`, `preview`, `diagram`, `diff`,
    `palette`); `⌘P` opens the palette and `Esc` closes it; `⌘⇧P` + `Enter` runs a command
    (toggle sidebar); typing into the real editor updates the tab, `⌘Z` undoes it, `⌘S` writes the
    file and clears the dirty marker;
  - all five diagram presets render valid SVG for a flowchart; invalid Mermaid reports an error;
    exporting a `.mmd` tab writes `<name>.svg` beside it with the node labels.
- Headless snapshots inspected for `source`, `preview`, `guide`, `diagram`, `diagram-paper`,
  `diff`, `diff-split`, `palette`, `light` at 1180×760 — including the Ocean split diagram studio,
  the Paper diagram view, unified/split diffs, the palette overlay, and light theme.
- The release binary is ~37 MiB because Rune's default feature set is in use (`rune` and
  `rune-kit` defaults: full text/font stack, syntax highlighter, Mermaid, devtools); trimming Rune
  features per target is the next step if a smaller binary matters more than build simplicity.
- Real repository fixture (`/tmp/tinta-fixture`: one modified, one deleted, one untracked file)
  loaded with `TINTA_ROOT` → diff scene showed all three with correct status, counts and syntax
  colour; the default split README preview rendered its `flowchart LR` fence inside the half-width
  column without clipping.
- Windowed launch of both the debug and release binaries (`tinta <dir>`) stayed running past the
  first frame (release RSS ≈ 99 MB after 3 s) and exited cleanly on `SIGTERM`.
- `cargo build --release` → `target/release/tinta`, **38,971,936 B** (~37 MiB) on macOS arm64,
  stripped (`opt-level = "s"`, thin LTO): full clean build 2m41s, incremental relink 58s.

Not exercised on this machine: Windows/Linux builds, a real display session driven by a person
(tests drive Rune headlessly), very large repositories, non-UTF-8 / binary files beyond the
guarded code paths.

## Known limits

- Working-tree changes only (no commit/branch history browser) and read-only diffs (no staging).
- Editing has undo/redo and multi-caret support, but no in-file find/replace UI yet.
- Closing a tab with unsaved edits discards them (the tab shows an `unsaved` marker; `⌘S` saves).
- Markdown local images are not resolved/loaded yet.
- Export SVG is offered for `.mmd` tabs; Markdown-embedded diagrams are view-only.
- Each opened file is loaded fully into memory.

## License

MIT. Rune and its component library are MIT-licensed by Anomaly; fonts and tokens come from
`rune-theme-opencode`.
