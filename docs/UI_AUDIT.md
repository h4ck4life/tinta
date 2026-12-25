# UI/UX audit

Tinta's UI audit runs every demo scene through the headless Rune runtime and checks layout
invariants across window sizes, themes, font sizes, and display scales.

```sh
cargo test --locked ui_audit_scenes_fit
```

## Automated matrix

All 56 demo scenes in `DEMO_SCENES` are rendered at four configurations (224 runs):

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

## Native rendered snapshots

Debug builds expose Rune's native GPU headless snapshot tooling. A full matrix of **56 scenes ×
4 configurations = 224 PNG snapshots** was rendered with:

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

## Remaining unverified / manual checks

- These checks run headlessly (Rune GPU offscreen rendering and CPU layout); native interactive
  pointer/keyboard sessions on physical macOS and Windows displays are not automated here.
- Windows CI runs the same headless layout matrix and rendering tests, but no physical Windows
  window/display-scaling session has been manually recorded in this environment.
- Pixel-diff visual regression baselines are not checked into the repository; snapshots are
  validated for structure, bounds, dimensions, and representative manual review.
