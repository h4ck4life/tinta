# UI/UX audit

Tinta's UI audit runs every demo scene through the headless Rune runtime and checks layout
invariants across window sizes, themes, font sizes, and display scales.

```sh
cargo test --locked ui_audit_scenes_fit
```

## Automated matrix

All 66 demo scenes in `DEMO_SCENES` are rendered at four configurations (264 runs):

| Configuration | Window | Theme | Display scale | Token font |
| --- | --- | --- | --- | --- |
| `min-dark-1x` | 900×560 (minimum) | dark | 1.0 | 13 pt |
| `large-light-1x` | 1600×1000 | light | 1.0 | 13 pt |
| `min-light-1.5x-font18` | 900×560 | light | 1.5 | 18 pt |
| `large-dark-2x` | 1440×900 | dark | 2.0 | 13 pt |

Each run asserts:
- the root `app` fills the window exactly; the top bar, body, and status bar stay inside the window and do not overlap;
- sidebar and main panes stay inside the body bounds;
- dialogs and overlays (`prompt-card`, `palette-card`, `shortcuts-card`, hover/completion/signature popups, conflict bar, find bar) have positive size and stay in the window;
- open modals have keyboard focus on an element inside the window;
- visible buttons have non-zero boxes and do not spill outside the window;
- Mermaid diagram cards fit horizontally inside their scroll viewport (no split-pane clipping);
- shortcut helper text is not elided or clipped.

## Fixes found by the audit

1. **Mermaid diagram clipping in narrow split panes.** `diagram_pane` now computes the available
   pane width from the active group/split and asks Mermaid to lay out within that width with
   shrink-to-fit enabled (`min_scale(0.0)`). Previously an `architecture.mmd` split at 900×560
   drew a 449 pt card inside a 302 pt viewport and clipped the right side.
2. **Clipped shortcut labels in the keyboard-shortcuts dialog.** Long combined rows were split
   into separate comment/move/copy/delete and tab-switch rows, key columns were widened per
   platform, and safety truncation was added. The audit now fails if any text in the dialog is cut.
3. **Status-bar element key collision.** The app status bar now uses the unique key
   `status-bar` instead of `status`, avoiding collisions with Rune's built-in diff status key in
   tests and inspectors.
4. **Completion popup layout, readability, and keyboard/pointer experience.**
   The completion overlay now uses fixed aligned kind-badge and detail columns (with per-kind
   semantic colours, concise word-use counts, snippet previews, and deprecated labels), adaptive
   width, height-aware row windowing with a range header, and pointer-hover row selection.
   LSP `documentation` is parsed and rendered in a selectable/scrolling panel for the selected
   item. The completion scene now records the editor rect so snapshots anchor the popup to the
   caret instead of the window edge.
5. **Completion filtering and async LSP correctness.**
   Fuzzy matching now scores CamelCase/separator boundaries from source casing, drops weak
   scattered noise, matches local snippet triggers only by prefix, preserves local frequency
   ordering (previously reversed), hides exact matches only when insertion is identical, and
   dismisses the old identifier list immediately when typing `.` before awaiting fresh member
   results. Local member fallback excludes keywords/snippets, auto-triggered empty LSP responses
   no longer flash "No completions", and LSP `itemDefaults`, `InsertReplaceEdit` ranges,
   `labelDetails`, `preselect`, deprecation tags, and Markdown documentation are honoured.
6. **Explorer footer overflow.** The Files panel footer packed New file, New folder, file count
   and Refresh into one 264 pt row, clipping the count/refresh action. Actions and status now use
   two rows, so Refresh and the file/drop hint stay fully visible.
7. **SCM toolbar and long names.** The Source Control toolbar overflowed with any branch longer
   than `main`; the branch selector and Fetch/Pull/Push/History actions now occupy separate rows,
   branch labels shorten with a full-name tooltip, and long file/path names, status messages,
   problem rows and search summaries truncate inside their containers. The search summary moved
   to its own row instead of competing with option toggles.
8. **Narrow diagram split toolbar.** Preset chips plus Export SVG overflowed the diagram pane in
   a 900×560 split layout, clipping Export SVG off-screen. Narrow panes now stack Export SVG on
   its own row and make presets horizontally scrollable; wide panes keep the single-row toolbar.
9. **Top bar and tab bounds.** Long workspace names and tab filenames are width-bounded and
   ellipsized instead of pushing tabs or theme controls out of the top bar.
10. **History view narrow-window header.** In a 900×560 window with the sidebar open, the
    fixed 390 pt commit list left only ~239 pt for the selected-commit detail: the subject
    collapsed to a few characters and the Unified/Split control was clipped. The commit list
    narrows to 300 pt on small windows, and the selected-commit header stacks the mode control on
    a second row when the detail pane is under 360 pt, keeping both diff-mode buttons visible.
11. **Audit coverage.** The matrix now fails if any visible button leaves the window or any
    sidebar/status-bar/history-header descendant overflows its container, and a dedicated
    regression test exercises long project names, branch names, file paths, problem messages,
    search errors, status messages, selections and the explorer footer.
12. **Hover popup cadence.** Pointer hover now waits 450 ms before showing and keeps a 300 ms
    hide grace, up from 220 ms / 250 ms. Pointer jitter within 4 px of the same hovered target
    no longer restarts the dwell timer. Keyboard `Cmd+I` hover stays immediate and sticky.
13. **Clear buttons on filter and search inputs.** The Files filter, Find query, Find replace,
    workspace search query, workspace replace, include filter and exclude filter show an
    accessible clear button only while non-empty. Clearing keeps focus in the field and runs the
    same update path as typing an empty value: the tree refilters, find matches reset, or a
    workspace search is cancelled and cleared.
14. **Image and SVG viewer layout.** The new `image`, `image-zoomed`, `svg` and `svg-source`
    scenes exercise the read-only raster viewer, zoomed pan state, SVG preview, and SVG source
    editor at the minimum window size, light/dark themes, 1.5×/2× display scales and 18 pt text.
    The audit caught and now guards the status-bar image details and split-group pane sizing.
15. **Git failures keep full details.** Git stderr is no longer reduced to one truncated status
    line. Failures persist in a warning status pill with a `Details` affordance and open a
    scrollable Git error card with full stderr, copy/dismiss controls, and recovery actions for
    diverged pulls, conflicts, rejected pushes, and authentication failures. The `git-error`
    scene audits the card and status pill at every matrix configuration.
16. **History search clarity.** Removed the misleading monospace graph glyph rail from commit
    rows, highlighted every literal search term inline, and changed multiple words to an AND
    match across message, author and hash. The `history-search` scene audits the filtered,
    highlighted list at every matrix configuration, and merged results now use a deterministic
    tie-breaker so paginated searches do not duplicate or skip commits.
17. **Clickable external links.** Markdown links in the preview, LSP hover card, and completion
    documentation now open in the system browser or mail app, with a pointer cursor and hover
    underline. Relative or unsupported schemes stay plain text, and refused opens report an
    error in the status bar without launching anything.
18. **Coverage overlay and actions popover.** The `coverage` and `coverage-popover` scenes audit
    gutter markers, subtle line tint, the status summary, and the bottom-right coverage actions
    popover at every matrix configuration, including minimum size, light/dark themes and large
    text.
19. **Commit comparison bar and tab context menu.** The `history-compare` scene audits the
    comparison status bar and return action at every matrix configuration. Tab context menus now
    mount as overlays instead of wrapping the horizontally scrolling tab strip, so every other
    open tab stays visible while the menu is open. The tab menu separates Show in Files (which
    keeps the current editor tab active) from the real OS Reveal in Finder / File Explorer action.
20. **File compare view and file context menu.** The `file-compare` scene audits the single-file
    comparison header, target summary, diff mode control and close action at every matrix
    configuration. Files tree context menus now mount as overlays and add Previous and Specific
    commit comparison for selected files, with the Specific popup reusing the audited palette.

## Native rendered snapshots

Debug builds expose Rune's native GPU headless snapshot tooling. Before the image/SVG scenes were
added, a full matrix of **56 scenes × 4 configurations = 224 PNG snapshots** was rendered with
(the new `image`, `image-zoomed`, `svg` and `svg-source` scenes are covered by the headless audit
above):

```sh
TINTA_DEMO=1 target/debug/tinta --snap <out.png> --scene <scene> \
  --size <WxH> --scale <1|1.5|2> --theme <dark|light>
```

Configurations rendered:
- 900×560, dark, 1× → 900×560 (56 scenes)
- 900×560, light, 1.5× → 1350×840 (56 scenes)
- 1600×1000, dark, 2× → 3200×2000 (56 scenes)
- 1600×1000, light, 1× → 1600×1000 (56 scenes)

All 224 captures completed without crashes or empty files; PNG headers matched the expected
pixel dimensions, and GPU initialization/first-frame logs were emitted by Rune's native renderer.
Visual inspection of representative captures verified the diagram split fix, shortcuts dialog,
command palette, completion popup, hover card, save-guard dialog, light theme, and large layout.

## Native interactive smoke (macOS)

`scripts/native-smoke.py` launches the real Tinta window with Rune's `--window-script`
wall-clock input replay and verifies interactive behavior outside the offscreen headless runtime
(macOS verified; Windows script ready but requires a real desktop session):

```sh
cargo build
python3 scripts/native-smoke.py --bin target/debug/tinta
```

It runs two isolated sessions (`900×560` dark and `1100×700` light) with an isolated
`TINTA_CONFIG`, `TINTA_ROOT`, and `TINTA_OPEN`. Each session verifies:
- the native window opens and accepts scripted input (`rune-script-window main`);
- editor focus, typing, `Cmd+S` save, `Cmd+Z` undo, re-typing, and save produce
  `note.txt == "start\nbeta"` (alpha was saved, undone, and replaced by beta);
- `Cmd+N` opens the New File prompt, accepts keyboard input, creates and opens
  `dialog-note.md`, and `Cmd+S` saves `# Native smoke`; later the dirty close guard
  (`Cmd+W`, Enter on the focused Save action) saves `# Native smoke updated` and closes that
  tab, leaving `note.txt` active;
- `Cmd+Shift+P` opens the command palette, filters `Toggle light / dark theme`, runs it, and
  persists `dark_override` in `state.conf`;
- native runtime `text_scale` changes to 1.25× and back to 1.0× complete without errors;
- pointer-clicking `status-cursor` opens the Go to Line dialog, which accepts `1:99`
  (clamped to the line end) and Enter; typing ` updated`, then `Cmd+W` on the dirty buffer
  opens the close guard and Enter on the focused Save action saves and closes it.

Recorded result on macOS 27.2.1 / Apple M1 Pro (2× Retina native display scale):

```text
native smoke 900x560 dark:
  window_placement=828,292,1800,1120,2,0,0
  note.txt: 'start\nbeta'
  dialog-note.md: '# Native smoke updated'
  theme persisted: True
  PASS
native smoke 1100x700 light:
  window_placement=628,222,2200,1400,2,0,0
  note.txt: 'start\nbeta'
  dialog-note.md: '# Native smoke updated'
  theme persisted: True
  PASS
native-smoke: PASS (2 native window sessions)
```

## Remaining unverified / manual checks

- The macOS native smoke above exercises the real window, GPU, pointer script, keyboard
  shortcuts, New File and dirty-close save guards, Go to Line, theme, native 2× scale, and
  runtime text-scale changes. Human manual
  pointer/trackpad sessions and visual review on additional monitor/DPI/scaling configurations
  remain unverified.
- Windows CI runs all headless layout, snapshot, interaction, and release-build checks
  successfully. The same native window-script smoke script is cross-platform
  (`scripts/native-smoke.py`, defaulting to `target/debug/tinta.exe` on Windows), but the hosted
  `windows-latest` runner cannot draw a window frame for Rune's window-script replay: an attempted
  CI job failed with `rune-script-error 0 10.001 no frame was drawn within 10 s: the script never
  started`, so no physical Windows desktop interaction has been recorded in this environment.
  Run the script on a real Windows desktop (`python scripts/native-smoke.py --bin
  target/debug/tinta.exe`) to validate that path.
- Pixel-diff visual regression baselines are not checked into the repository; snapshots are
  validated for structure, bounds, dimensions, and representative manual review.
