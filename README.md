# tinta

A lean, keyboard-first text editor built in Rust on [Rune](https://github.com/anomalyco/rune).

- **File browser** — gitignore-aware file tree with a fuzzy filter, `⌘P` jump-to-file, `New file` /
  `New folder`, and a right-click menu for New File, New Folder, Rename and Delete (with a
  confirmation dialog and safety checks for `..` / `.git`). The **Explorer | Search | Changes**
  sidebar is resizable by dragging its right-hand edge (double-click the edge to reset, 190–560 pt).
- **Text search** — `⌘F` opens an in-file find bar (smart-case, match count, `↵` / `⇧↵` next/prev,
  scrolls the editor to the hit). The **Search** sidebar tab searches the whole workspace and lists
  grouped hits with line numbers; clicking a hit opens the file at that match.
- **Text editor** — tabs (middle-click a tab to close it), multi-language syntax highlighting, line
  numbers, undo/redo, multi-caret editing, auto-indent, bracket matching, horizontal + vertical
  scrolling with scroll bars.
- **Adjustable font size** — 10–24 pt via `A−` / `A+` in the status bar, `⌘+` / `⌘−` / `⌘0`, or the
  command palette. Scales the editor, Markdown preview and diagram labels together.
- **Snappy by design** — all animations are off: Rune runs with reduced motion
  (`cx.reduced_motion(true)`), wheel easing and trackpad coasting are disabled
  (`wheel_glide(false)`, `trackpad_momentum(false)`), the editor caret does not blink, and no
  hover/press/selection springs are requested. Menus follow VS Code/Zed conventions: the top bar
  is just brand, file tabs and the theme toggle; Explorer/Search/Changes live in the sidebar;
  branch and change count live in the status bar; saving is `⌘S` (no duplicated header buttons).
- **macOS-ready chrome** — the top bar keeps clear of the traffic lights (`cx.titlebar_inset()`)
  and doubles as a window-drag band; a simple flat vector app icon ships as SVG/PNG/ICNS/ICO and is
  applied to the Dock/taskbar at runtime; `scripts/bundle-macos.sh` builds `Tinta.app`; tagged
  pushes publish macOS universal and Windows x64/ARM64 builds from GitHub Actions.
- **Git integration** — a VS Code/Zed-style **Source Control** view in the sidebar: staged and
  unstaged change lists that stay in sync, per-file stage (`+`) / unstage (`−`), Stage all /
  Unstage all, a commit box with a Commit button (`⌘⏎`). Clicking a changed file shows **that
  file's own diff** — staged rows show index vs `HEAD`, unstaged rows show worktree vs index —
  with an **All changes** button to return to the combined working-tree diff. A **branch picker**
  (status bar `⎇ branch` pill, Source Control branch button, or `Git: Checkout branch…`) lists
  local branches and runs `git checkout`.
- **Markdown viewer** — rendered CommonMark + GFM (tables, task lists, highlighted code) with
  native **Mermaid** diagrams in fences.
- **Diagram studio (Pele-style)** — `.mmd` / `.mermaid` tabs open in a live split view: edit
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

### App icon and macOS bundle

The icon lives in `assets/`:

| File | Use |
| --- | --- |
| `assets/icon.svg` | Simple flat vector master (ink-blue squircle, lowercase `t`, blue caret). |
| `assets/icon-1024.png` | 1024 px master render. |
| `assets/icon.png` | 512 px PNG embedded in the binary and set via `rune::set_app_icon(...)` (Dock icon on macOS, taskbar/window icon on Windows/Linux). |
| `assets/icon.icns` | macOS bundle icon (16–1024 px). |
| `assets/icon.ico` | Windows icon (16–256 px). |

To build a double-clickable macOS app with the icon:

```sh
scripts/bundle-macos.sh                  # -> target/bundle/Tinta.app
open target/bundle/Tinta.app --args .    # launch on a folder
```

The script builds the release binary (or uses `TINTA_BUNDLE_BIN` when a prebuilt/lipo'd binary is
supplied), copies it into `Tinta.app/Contents/MacOS/tinta`, adds
`Contents/Resources/icon.icns` and writes `Contents/Info.plist` (`dev.tinta.editor`). The bundle is
not code-signed or notarised. The assets were rendered from `icon.svg` with
`rsvg-convert`, `sips`, `iconutil` and Pillow.

### GitHub Releases (CI)

`.github/workflows/release.yml` builds release archives on a tag push (`v*`):

| Asset | Runner / target |
| --- | --- |
| `tinta-macos-universal.zip` — `Tinta.app` | `macos-15-intel`: `aarch64-apple-darwin` + `x86_64-apple-darwin`, combined with `lipo` |
| `tinta-windows-x64.zip` — `tinta.exe` + README/LICENSE | `windows-latest`: `x86_64-pc-windows-msvc` |
| `tinta-windows-arm64.zip` — `tinta.exe` + README/LICENSE | `windows-11-arm`: `aarch64-pc-windows-msvc` |

```sh
git tag v0.1.0 && git push origin v0.1.0
```

The workflow runs the three build jobs in parallel and then publishes a GitHub Release with the
zips attached. Binaries are unsigned; macOS users may need right-click → Open (or
`xattr -dr com.apple.quarantine Tinta.app`), Windows users may need SmartScreen → More info →
Run anyway.

### Environment variables

| Variable | Effect |
| --- | --- |
| `TINTA_ROOT=/path` | Workspace folder, same as a CLI argument (handy for scripts). |
| `TINTA_OPEN=rel/path` | File to open first (relative to the workspace). |
| `TINTA_DEMO=1` | In-memory demo workspace (used for the headless screenshots below). |

### Headless snapshots

Debug builds embed Rune's headless tooling: render a named scene straight to PNG without a window.

```sh
TINTA_DEMO=1 cargo run -- --snap /tmp/tinta-preview.png --scene preview --size 1180x760
TINTA_DEMO=1 cargo run -- --snap /tmp/tinta-diagram.png --scene diagram --size 1180x760
TINTA_DEMO=1 cargo run -- --snap /tmp/tinta-diff.png    --scene diff    --size 1180x760
TINTA_DEMO=1 cargo run -- --snap /tmp/tinta-branch.png  --scene branches --size 1180x760
```

Scenes: `source`, `preview`, `guide`, `diagram`, `diagram-paper`, `diff`, `diff-split`, `palette`,
`commands`, `branches`, `scm`, `python`, `typescript`, `bigfont`, `bigpreview`, `light`,
`light-diff`. Point `TINTA_ROOT` (and optionally `TINTA_OPEN`) at a real repository instead of
`TINTA_DEMO` to snapshot actual files and git state.

## Keyboard shortcuts

| Shortcut | Action |
| --- | --- |
| `⌘P` / `Ctrl+P` | Jump to file (fuzzy; `↑↓` move, `↵` open, `Esc` close) |
| `⌘⇧P` / `Ctrl+Shift+P` | Command palette |
| `⌘F` | Find in file (smart-case; `↵` next, `⇧↵` previous, `Esc` close) |
| `⌘N` | New file… |
| `⌘⇧N` | New folder… |
| `F2` | Rename the selected tree item (or active file) |
| `⌘⌫` | Delete the selected tree item (or active file), with confirmation |
| `⌘S` | Save current tab |
| `⌘W` | Close current tab (or **middle-click** any tab) |
| `⌘B` | Toggle sidebar |
| `⌘⇧G` | Show / hide working-tree diff (opens the Source Control sidebar) |
| `⌘R` | Refresh files, git state, reload clean tabs from disk |
| `⌘⏎` | Commit staged changes with the message in the Source Control box |
| `⌘+` / `⌘=` | Increase font size |
| `⌘−` | Decrease font size |
| `⌘0` | Reset font size to 13 pt |
| `⌘1` … `⌘9` | Switch to tab N |
| `⌘Z` / `⇧⌘Z` | Undo / redo (inside the editor) |
| `j` / `k` / `]` / `[` | Move between hunks / files while the diff view is shown |

Mouse and UI gestures: click a file in the tree (or double-click / `↵` on the selection) to open
it; right-click any tree row for **New File / New Folder / Rename / Delete** (New File and New
Folder created from a folder row are prefilled with that folder); use the footer's `New file` /
`New folder` buttons; switch sidebar views with the **Explorer | Search | Changes** tabs; drag the
edge between the sidebar and the editor to resize it (double-click resets); click a changed file
row in Source Control to see only its diff (staged vs unstaged); click `+` / `−` on a row to
stage/unstage it; click the `⎇ branch` pill in the status bar to pick a branch; use the
**Source | Split | Preview** (or **Diagram**) segmented control in a Markdown/Mermaid tab header.
Middle-click a tab to close it.

### Find, search and file operations

- **Find in file (`⌘F`)**: a bar under the tab header with the query, `n of total` count, `↑`,
  `↓` and close. Matches are smart-case (lowercase query ignores case; any uppercase letter makes
  it exact) and non-overlapping. Selecting a match puts it in the editor selection and scrolls the
  editor to it through the editor's `CodeLayoutHandle`.
- **Workspace search (Search sidebar tab)**: scans text files (≤ 512 KB each, first 3000 files,
  at most 200 hits) and shows grouped results — file name + folder header, then `line · text`
  rows. Clicking a hit opens the file and selects the exact match bytes.
- **New file / New folder / Rename / Delete**: keyboard shortcuts, command palette entries and
  tree context menu all open a small modal prompt (or a Delete confirmation). Paths are validated
  (relative only, no `..`, no `.git`, no trailing `/` for files, must not already exist). New file
  creates missing parent folders and opens the file; rename moves open tabs with the file/folder;
  delete removes files or folders recursively and closes affected tabs. Deleting tracked files
  shows up in Source Control as a normal `D` change (so git can restore them); untracked deletions
  are permanent, which the dialog warns about.

A 1-second poll keeps the editor in sync with disk and git: clean tabs reload when their file
changes outside the editor, dirty tabs are never overwritten, and the Source Control lists refresh
when `git status` or the current branch changes.

## Git workflow (Source Control)

The sidebar **Changes** tab is a compact source-control panel, like VS Code's Source Control view:

- **Branch button** (`⎇ main`) — opens the branch picker. The same picker opens from the status
  bar branch pill and from the command palette (`Git: Checkout branch…`). It lists local branches
  (most recently committed first) with the current one marked, filters as you type, and checks out
  the chosen branch (`git checkout <name>`), refreshing files, open clean tabs and git state.
- **Commit box** — type a message, then click **Commit** or press `⌘⏎`. Enabled once a message is
  typed and at least one file is staged.
- **STAGED CHANGES** — `HEAD` → index. `−` unstages one file; **Unstage all** clears the index.
- **CHANGES** — index → worktree (untracked files show `U`). `+` stages one file; **Stage all**
  runs `git add -A`.
- Each row shows the status letter, path, and added/deleted line counts, and updates live as
  files are staged, unstaged, committed, or changed on disk.
- Clicking any row (or pressing `⌘⇧G`) shows the combined working-tree diff against `HEAD` in the
  main pane, with **Unified / Split** modes and syntax-coloured lines.

Git is invoked through the `git` CLI; nothing is written to `.git` except by those commands.

## Syntax highlighting

Rune's built-in highlighter (190 languages) is wired through extension detection; the status bar
names the detected language. Mapped today: Rust, Python, Go, C/C++, JavaScript, TypeScript, TSX,
JSX, JSON, TOML, YAML, Markdown, HTML, CSS, SCSS, Bash/Shell, SQL, Swift, Kotlin, Java, Ruby, PHP,
Lua, Zig, XML, diff/patch, CSV, Dockerfile, Nix, Haskell, Elixir, Dart, Vue, Svelte. Unknown
extensions fall back to plain text. Mermaid source stays uncoloured.

## Font size

`A−` / `A+` in the status bar step the base size from 10 to 24 pt (default 13 pt); the current
value is shown between them (`13 pt`). `⌘+` / `⌘−` / `⌘0` and the command palette
(`Font size: Increase / Decrease / Reset`) do the same. The editor uses the size directly
(line height ≈ 1.55×) and the Markdown preview and diagram labels scale proportionally via
Rune's kit text scale. The size is per session (not persisted yet).

## The diagram studio (Pele as spec)

[Pele](https://github.com/obsidianmd/pele) (the Mermaid renderer behind the Pele Editor plugin for
Obsidian) is the reference for the diagram experience: diagram source stays in the editor while the
rendered diagram updates live beside it, and the user can restyle the diagram and export it
without leaving the document.

Tinta implements that loop natively with Rune's built-in Mermaid engine (flowcharts, sequence,
state, class, ER, gantt, pie, mindmap, timeline, journey, gitGraph, quadrant, xychart, sankey,
block, requirement and C4 diagrams):

- Open `*.mmd` or `*.mermaid` → **Source | Split | Diagram**. Split shows the code editor and the
  rendered diagram side by side, live as you type.
- **Presets** recolour surfaces, node fills/borders, lines, labels and notes:
  `Default` (follows the UI theme), `Paper`, `Ocean`, `Forest`, `Sunset`.
- **Export SVG** writes a standalone `<name>.svg` next to the source file (status bar confirms the
  path) using the same preset colours.
- Markdown tabs get the same Mermaid renderer inside **Split** and **Preview** for
  ```` ```mermaid ```` fences; the diagram layout fits the column it is in.
- If a diagram is incomplete while typing, the studio shows the parser's message and the list of
  supported diagram types instead of a blank pane.

## How it works

Single binary crate (`src/`):

| File | Responsibility |
| --- | --- |
| `app.rs` | Pure state and logic: workspace scan, git status/index/worktree reads, change sets, stage/unstage/commit, branch list + checkout, diffs, tabs, save, font size, fuzzy ranking, palette commands and key handling. |
| `ui.rs` | Read-only `view(&App, &mut Cx<App>) -> El` rendering every pane with `rune-kit` components. |
| `theme.rs` | Diagram colour presets and SVG export via `rune_kit::mermaid`. |
| `demo.rs` | In-memory demo workspace for headless snapshots (Markdown, Mermaid, Rust, Python, TypeScript, branches, staged/unstaged changes). |
| `main.rs` | `AppSpec`, scenes, CLI/env resolution, and integration tests driven by Rune's headless `Runtime`. |

Design choices:

- **Git status**: `git status --porcelain=v1 -z` gives both the staged (`X`) and unstaged (`Y`)
  columns. A missing `HEAD` copy / index copy / worktree file is read into `FileText::{Missing,
  Binary, Text}`, so each group's diff is built locally without parsing patch text: staged is
  `HEAD` → index and unstaged is index → worktree. The diff pane shows one combined diff per
  changed path (`HEAD` → worktree).
- **Git actions**: `git add -- <path>`, `git add -A`, `git restore --staged` (falling back to
  `git reset` / `git rm --cached` on an unborn branch), `git commit -m <msg>`,
  `git branch --format=%(HEAD)\t%(refname:short)` and `git checkout <name>`. Errors surface git's
  first stderr line in the status bar.
- **Files**: `git ls-files --cached --others --exclude-standard` inside a repository (so
  `.gitignore` is respected), falling back to a bounded directory walk outside git.
- **Scrolling**: the editor uses `CodeEditor::height(...)` (window height minus chrome) and its
  own scroll bars, so both axes scroll as the window resizes; Markdown preview, diagram studio and
  the Source Control list use Rune viewports with kit scroll bars.
- **Rune retained-paint workaround**: Rune's default `retained-paint` feature (cross-frame
  `PaintKeep` reuse) has open crash regressions upstream
  ([anomalyco/rune#11722](https://github.com/anomalyco/rune/issues/11722) — index out of bounds in
  `prepare_deferred_recs`, regression since `ebcbdc9dd`; see also
  [#6275](https://github.com/anomalyco/rune/issues/6275) and
  [#10716](https://github.com/anomalyco/rune/issues/10716)). In release builds that path could
  panic in `rune-runtime-paint` `prev_paint_slices_in` with a wrapped hit-range start
  (`4294965699`, i.e. `-597`) after scroll/hit-region transitions. Tinta therefore opts out of
  Rune's default features and re-enables all of them except `retained-paint`, so frames paint
  directly (slightly more GPU/CPU work per frame, no retained-copy crash). The `RUNE_PAINT_KEEP=0`
  environment variable is Rune's own runtime kill-switch for the same code path.
- **Theme**: follows the system appearance with an in-app light/dark override; fonts and tokens
  come from `rune-theme-opencode`.

## Verification

All commands were run from this directory on macOS (aarch64, Rust 1.100.1, Rune rev `c91e65b`).

- `cargo test` — **35 passed, 0 failed**:
  - fuzzy ranking and token ordering; extension/language detection; `git status -z` parsing incl.
    renames/untracked; SVG output name derivation; font size clamping; smart-case in-file
    `find_matches` (non-overlapping, Unicode case fallback); path validation (`..`, absolute,
    `.git`, trailing `/`);
  - real temp git repos: working-tree change sets for modified, deleted, added and staged files;
    stage / unstage / stage-all / unstage-all / commit flow keeping staged/unstaged lists in sync;
    branch list, branch detection and checkout switching files on disk; branch checkout through
    the shared palette row runner; per-file diff selection (staged diff = index vs HEAD, unstaged
    diff = worktree vs index, All changes restores the combined diff, filter clears when the
    selected change disappears);
  - file operations through the prompt state machine: new file (creating missing folders and
    opening it), new folder, invalid/existing path errors, rename file + tab follow, rename folder
    + nested tabs follow, delete file + tab closes, recursive delete folder + nested tabs close,
    and the key bindings ⌘N / ⌘⇧N / F2 / ⌘⌫;
  - workspace search: multi-file hits with line numbers and previews, binary/size skipping,
    smart-case uppercase query, opening a hit selects its exact bytes, empty query clears results;
  - poll reloads clean tabs edited outside the editor, picks up new changes (untracked `U`,
    modified `M`), and leaves dirty tabs untouched;
  - headless `Runtime` tests: all scenes render; `⌘P` opens the palette and `Esc` closes it;
    `⌘⇧P` + `Enter` runs a command (toggle sidebar); typing into the real editor updates the tab,
    `⌘Z` undoes it, `⌘S` writes the file; wheel scrolling moves both the editor and the Markdown
    preview (`scroll_offset_f64` > 0); `⌘=` / `⌘-` / `⌘0` change and reset the font size; clicking
    `+` in Source Control stages the file and clicking **Commit** creates the commit; clicking the
    status-bar branch pill, filtering and pressing `Enter` checks out the branch; the top bar's
    brand shifts with `set_titlebar_inset(96.0)` so macOS traffic lights never overlap it and the
    tabs still fit before the right-hand controls; `⌘F` opens the find bar, sets the editor
    selection to the first match and `Enter` / `Shift+Enter` step forward/back, `Esc` closes;
    middle-clicking a tab closes it while primary click activates; submitting the new-file prompt
    creates and opens the file; clicking an unstaged Source Control row filters the diff to that
    file; right-clicking a tree row opens the New File / New Folder / Rename / Delete menu and
    `Esc` closes it; dragging the `sidebar-grip` by 80 pt widens the sidebar to ~344 pt and the
    sidebar element follows, with clamps at 190/560 pt; motion is disabled
    (`rt.reduced_motion()` is true and `wheel_glide` is off); `⌘F` scrolling moves the editor to a
    match near line 220 (`CodeLayoutHandle::read_anchor` reports top line ≥ 200), and opening a
    workspace search hit both selects the match and scrolls a freshly opened editor to it;
  - all five diagram presets render valid SVG; invalid Mermaid reports an error; exporting a
    `.mmd` tab writes `<name>.svg` beside it with the node labels.
- Headless snapshots inspected at 1180×760: `source`, `preview`, `guide`, `diagram`,
  `diagram-paper`, `diff`, `diff-split`, `diff-one`, `find`, `search`, `newfile`, `delete`,
  `palette`, `commands`, `branches`, `scm`, `python`, `typescript`, `bigfont`, `bigpreview`,
  `light`, `light-diff` — including the single-file diff header with All changes, the find bar
  (`1 of 4`), workspace search results grouped by file, the new-file prompt, the delete
  confirmation, Source Control, branch picker, syntax highlighting, font scaling and light theme.
- Real repository fixture (`/tmp/tinta-fixture`: one deleted, one modified, one untracked file)
  loaded with `TINTA_ROOT` → Source Control listed `D notes.txt`, `M src/lib.rs`, `U docs/new.md`
  with counts, and the diff and split README previews rendered correctly. A plain non-git folder
  showed the empty Source Control state and hid the branch/changes pills.
- Windowed launch of the release binary (`tinta <dir>`) stayed running past the first frame and
  exited cleanly on `SIGTERM`.
- Rune stability: with `retained-paint` disabled in `Cargo.toml`, `cargo check`, all **35 tests**
  and the headless scene renders pass through the direct-paint path (no `PaintKeep` reuse).
  Upstream references: [rune#11722](https://github.com/anomalyco/rune/issues/11722) (same
  regression family, open), `RUNE_PAINT_KEEP=0` is Rune's runtime switch for the behavior.
- Icon and bundle: `icon-1024.png` (1024×1024 RGBA) and `icon.png` (512×512) inspected visually,
  `icon.icns` reported as valid `Mac OS X icon`, `icon.ico` holds 7 sizes. `scripts/bundle-macos.sh`
  produced `target/bundle/Tinta.app`; `plutil -lint Info.plist` → OK; the bundled executable
  launched, stayed alive (RSS ≈ 115 MB) and exited cleanly. Release binary with the embedded icon:
  ~39 MB on macOS arm64 (stripped release build).
- Top-bar inset snapshot at 1180×760 inspected: the brand starts 67 pt in (the traffic-light
  clearance headless Rune reports by default) and all six demo tabs plus the action buttons fit.

## Gaps and known limits

- **Git**: no push / pull / fetch, no branch creation or rename/delete, no discard-changes action,
  no hunk- or line-level staging, no commit amend, no remote branch list, no history/log browser,
  no rebase/merge conflict UI. Renames are detected by status but their diff is shown as
  add/delete at the new path. Commits use a single-line `-m` message.
- **Editor**: find is read-only (no replace UI), no go-to-line, no auto-save, closing a dirty tab
  discards unsaved edits without prompting (the tab header shows `unsaved`), no regex/whole-word
  find or search-as-you-type in the sidebar (search runs on each query change), no language
  servers/completion.
- **Files / search**: workspace search caps files at 3000, each at 512 KB, and stops at 200 hits;
  delete is permanent (no Trash), so untracked files cannot be undone; tabs cannot be drag-reordered;
  the tree has no inline rename field (rename uses a prompt); no drag-and-drop move of files.
- **Markdown**: local images are not loaded; tables wider than the pane do not scroll sideways
  yet; no math fences.
- **Diagram studio**: presets only (no per-element colour picking, animation, or PNG/PDF export);
  export SVG is available for `.mmd` tabs, Markdown-embedded diagrams are view-only.
- **UI**: font size, sidebar width and light/dark override are not persisted across launches;
  window size/state is not restored; no multi-window or split editor groups; per-file rows in
  Source Control show the full relative path rather than basename + muted folder; the sidebar
  width clamp (190–560 pt) does not adapt to very small windows; caret blink is off by design.
- **Platforms**: macOS arm64 is the only platform exercised interactively; Windows x64/ARM64 and
  Intel macOS are built by CI but not run in this environment; the icon is a flat single design
  with no macOS 26 layered light/dark/tinted variants.
- **Weight**: the release binary is ~37 MiB because Rune's default feature set is in use; trimming
  Rune features per target is the next step if binary size matters more than build simplicity.

## License

MIT. Rune and its component library are MIT-licensed by Anomaly; fonts and tokens come from
`rune-theme-opencode`.
