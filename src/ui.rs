//! All rendering for Tinta. `view` is a pure function of [`App`]; every button and key handler
//! mutates the app in a queued callback.

use std::cell::Cell;

use rune::{
    Color, Cursor, Cx, Drag, DragPayload, El, InputPress, Key, KeyEvent, Live, Phase, PointerEvent, ScrollPos, ScrollSpec,
    Shape, Span, TextStyle, Tx,
    canvas, col, el, icon, row, text,
};
use rune_kit::diff::{DiffMode, DiffView, FileStatus};
use rune_kit::{
    Button, ButtonVariant, CodeEditor, ControlSize, FileNode, FoldRange, GutterLineFill, GutterMarker, Kit, Markdown,
    MarkdownStyle, ScrollBar, SegmentedControl, TextArea, TextInput, Tree, TreeItem, TreeRow, context_menu, file_icon,
    MenuItem,
};

use crate::app::{
    App, ChangedEntry, CommitMenuTarget, ConflictChoice, DocKind, FileCompareState, FindState, GitOperation, GitPaneTab,
    GitRecovery, GroupId, HistoryCompare, MinimapMetrics, PaletteKind, PaletteRow, PromptKind, PullMode, SidebarTab, Tab,
    TreeDrag, ViewMode, drag_copy_modifier, file_name, image_format_for, image_pane_key, kind_for,
    language_for, palette_key, palette_rows, parse_conflict_blocks, view_from_index, view_index,
};
use crate::coverage::{CoverageSummary, LineState};
use crate::lsp::{self, Diagnostic, Severity};
use crate::theme::{DIAGRAM_PRESETS, diagram_style};

/// User-facing label for revealing an item in the platform file manager.
pub(crate) fn reveal_in_label() -> &'static str {
    if cfg!(target_os = "macos") {
        "Reveal in Finder"
    } else if cfg!(target_os = "windows") {
        "Reveal in File Explorer"
    } else {
        "Reveal in File Manager"
    }
}

/// Formats shortcut hints with platform-appropriate modifier names. The tables stay authored
/// with macOS glyphs for readability; Windows/Linux render Ctrl/Alt/Shift words instead.
pub(crate) fn key_label(keys: &str) -> String {
    if cfg!(target_os = "macos") {
        return keys.to_string();
    }
    keys.replace('⌘', "Ctrl+")
        .replace('⌥', "Alt+")
        .replace('⇧', "Shift+")
        .replace('⌃', "Ctrl+")
        .replace('⌫', "Backspace")
        .replace('↩', "Enter")
        .replace('↵', "Enter")
}

/// Truncates a display label to `max` characters with an ellipsis, keeping compact toolbar and
/// status-bar layouts from being pushed out by long names.
fn short_label(label: &str, max: usize) -> String {
    if label.chars().count() <= max {
        return label.to_string();
    }
    let mut out: String = label.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

#[cfg(test)]
thread_local! {
    static VIEW_BUILDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn view_builds() -> usize {
    VIEW_BUILDS.with(|n| n.get())
}

pub fn view(s: &App, cx: &mut Cx<App>) -> El {
    #[cfg(test)]
    VIEW_BUILDS.with(|n| n.set(n.get() + 1));
    // Tinta is deliberately snappy: no UI springs, transitions, caret blink or wheel easing.
    cx.reduced_motion(true);
    let dark = s.dark_override.unwrap_or_else(|| cx.system_dark());
    s.system_dark.set(dark);
    let k = rune_theme_opencode::kit(dark);
    let (win_w, win_h) = cx.window_size();
    // Width macOS draws its traffic lights over the content (0 elsewhere / in full screen).
    let titlebar_inset = cx.titlebar_inset();
    let mut layers = Vec::new();
    let mut body_row = row().key("body").w_full().grow(1.0).min_h(0.0).min_w(0.0);
    // Keep at least ~420 pt for the editor/search pane on narrow windows.
    let side_w = if s.sidebar_open {
        s.sidebar_w.min((win_w - 420.0).max(crate::app::SIDEBAR_MIN))
    } else {
        0.0
    };
    let main_w = (win_w - if s.sidebar_open { side_w + 6.0 } else { 0.0 }).max(1.0);
    s.split_width.set(main_w);
    if s.sidebar_open {
        if s.sidebar_tab == SidebarTab::Files {
            push_tree_context_menu(s, k, &mut layers);
        }
        body_row = body_row.child(sidebar(s, k, side_w)).child(sidebar_grip(k));
    }
    body_row = body_row.child(main_pane(s, k, dark, win_h));
    let body = col()
        .key("app")
        .w_full()
        .h_full()
        .fill(k.c.bg_base)
        .child(top_bar(s, k, dark, titlebar_inset, &mut layers))
        .child(body_row)
        .child(status_bar(s, k));
    if s.hover.is_some() && !s.show_changes && !s.show_history {
        layers.push(hover_overlay(s, k, win_w, win_h));
    }
    if s.completion.is_some() {
        layers.push(completion_overlay(s, k, win_w, win_h));
    }
    if s.signature.is_some() {
        layers.push(signature_overlay(s, k, win_w, win_h));
    }
    if s.commit_menu.is_some() {
        push_commit_context_menu(s, k, &mut layers);
    }
    if s.coverage_popover_open {
        layers.push(coverage_popover_overlay(s, k, win_w, win_h));
    }
    if s.shortcuts_open {
        layers.push(shortcuts_overlay(s, k, win_h));
    }
    if s.palette.is_some() {
        layers.push(palette_overlay(s, k, win_w, win_h));
    }
    if s.prompt.is_some() {
        layers.push(prompt_overlay(s, k, win_w, win_h));
    }
    if s.git_error.as_ref().is_some_and(|error| error.open) {
        layers.push(git_error_overlay(s, k, win_w, win_h));
    }
    rune_kit::root(body, layers)
}

/// Right-click menu for commit IDs and comparisons in History, Blame, and changed-file chips.
/// Built as an overlay without wrapping the main pane so the layout keeps its width while open.
fn push_commit_context_menu(s: &App, k: &Kit, layers: &mut Vec<El>) {
    let Some((target, point)) = s.commit_menu.as_ref() else { return };
    let point = *point;
    let target = target.clone();
    let menu = context_menu("commit-menu", el(), Some(point));
    let menu = match target {
        CommitMenuTarget::Commit { index, hash, short } => {
            let copy_hash = hash.clone();
            let copy_short = short.clone();
            let active_rel = s.tabs.get(s.active).map(|tab| tab.rel.clone());
            let active_label = active_rel
                .as_deref()
                .map(|rel| format!("Compare {rel} with This Commit"))
                .unwrap_or_else(|| "Compare Active File with This Commit".to_string());
            let has_active = active_rel.is_some();
            let compare_rel = active_rel.clone();
            menu.item(
                MenuItem::new("Copy Commit ID")
                    .key("commit-copy-id")
                    .on_select_tx(move |s: &mut App, tx: &mut Tx| {
                        s.commit_menu = None;
                        s.copy_commit_id(&copy_hash, false, tx);
                    }),
            )
            .item(
                MenuItem::new("Copy Short Commit ID")
                    .key("commit-copy-short-id")
                    .on_select_tx(move |s: &mut App, tx: &mut Tx| {
                        s.commit_menu = None;
                        s.copy_commit_id(&copy_short, true, tx);
                    }),
            )
            .separator()
            .item(
                MenuItem::new("Compare with Working Tree")
                    .key("commit-compare-working-tree")
                    .on_select_tx(move |s: &mut App, _tx: &mut Tx| {
                        s.commit_menu = None;
                        s.compare_history_commit(index, HistoryCompare::WorkingTree);
                    }),
            )
            .item(
                MenuItem::new("Compare with HEAD")
                    .key("commit-compare-head")
                    .on_select_tx(move |s: &mut App, _tx: &mut Tx| {
                        s.commit_menu = None;
                        s.compare_history_commit(index, HistoryCompare::Head);
                    }),
            )
            .item(
                MenuItem::new(active_label)
                    .key("commit-compare-active-file")
                    .disabled(!has_active)
                    .on_select_tx(move |s: &mut App, _tx: &mut Tx| {
                        s.commit_menu = None;
                        if let Some(rel) = compare_rel.clone() {
                            s.compare_history_commit(index, HistoryCompare::FileWorkingTree(rel));
                        }
                    }),
            )
        }
        CommitMenuTarget::Blame { hash, short } => {
            let copy_hash = hash.clone();
            let copy_short = short.clone();
            menu.item(
                MenuItem::new("Copy Commit ID")
                    .key("commit-copy-id")
                    .on_select_tx(move |s: &mut App, tx: &mut Tx| {
                        s.commit_menu = None;
                        s.copy_commit_id(&copy_hash, false, tx);
                    }),
            )
            .item(
                MenuItem::new("Copy Short Commit ID")
                    .key("commit-copy-short-id")
                    .on_select_tx(move |s: &mut App, tx: &mut Tx| {
                        s.commit_menu = None;
                        s.copy_commit_id(&copy_short, true, tx);
                    }),
            )
        }
        CommitMenuTarget::File { index, rel } => {
            let wt_rel = rel.clone();
            let head_rel = rel.clone();
            let copy_rel = rel;
            menu.item(
                MenuItem::new("Compare File with Working Tree")
                    .key("commit-file-working-tree")
                    .on_select_tx(move |s: &mut App, _tx: &mut Tx| {
                        s.commit_menu = None;
                        s.compare_history_commit(index, HistoryCompare::FileWorkingTree(wt_rel.clone()));
                    }),
            )
            .item(
                MenuItem::new("Compare File with HEAD")
                    .key("commit-file-head")
                    .on_select_tx(move |s: &mut App, _tx: &mut Tx| {
                        s.commit_menu = None;
                        s.compare_history_commit(index, HistoryCompare::FileHead(head_rel.clone()));
                    }),
            )
            .separator()
            .item(
                MenuItem::new("Copy File Path")
                    .key("commit-file-copy-path")
                    .on_select_tx(move |s: &mut App, tx: &mut Tx| {
                        s.commit_menu = None;
                        s.copy_path(&copy_rel, false, tx);
                    }),
            )
        }
    };
    let _ = menu.on_close(|s: &mut App| s.commit_menu = None).build(k, layers);
}

/// A 6 pt drag strip between the sidebar and the main pane: drag to resize, double-click to reset.
fn sidebar_grip(k: &Kit) -> El {
    row()
        .key("sidebar-grip")
        .label("Resize sidebar")
        .help("Drag to resize sidebar; double-click to reset")
        .w(6.0)
        .h_full()
        .items_center()
        .justify_center()
        .cursor(Cursor::ResizeEw)
        .hover_fill(k.c.layer_03)
        .on_drag(|s: &mut App, d: &mut Drag, _tx: &mut Tx| match d.phase {
            Phase::Down if d.clicks >= 2 => s.reset_sidebar_width(),
            Phase::Down => s.sidebar_drag_begin(),
            Phase::Move => s.sidebar_drag_to(d.dx),
            Phase::Up => {}
        })
        .child(el().w(1.0).h_full().fill(k.c.border_weak))
}

/// Right-click menu for the file tree: new file/folder, compare a file with its previous or a
/// specific commit, rename, duplicate, delete, reveal, and copy paths.
fn push_tree_context_menu(s: &App, k: &Kit, layers: &mut Vec<El>) {
    let Some((target, point)) = s.tree_menu.as_ref() else { return };
    let target = target.clone();
    let point = *point;
    let is_dir = target.is_empty() || s.tree.get(&target).map(|n| n.dir).unwrap_or(false);
    let dir_hint = if is_dir { target.clone() } else { dir_of(&target).to_string() };
    let new_file_dir = Some(dir_hint.clone());
    let new_folder_dir = Some(dir_hint);
    let rename_target = target.clone();
    let duplicate_target = target.clone();
    let delete_target = target.clone();
    let window_target = target.clone();
    let reveal_target = target.clone();
    let copy_path_target = target.clone();
    let copy_rel_target = target.clone();
    let mut menu = context_menu("tree-menu", el(), Some(point))
        .item(
            MenuItem::new("New File…")
                .on_select_tx(move |s: &mut App, tx: &mut Tx| {
                    s.tree_menu = None;
                    s.open_new_file_prompt(new_file_dir.as_deref(), tx);
                }),
        )
        .item(
            MenuItem::new("Open in New Window")
                .on_select_tx(move |s: &mut App, _tx: &mut Tx| {
                    s.tree_menu = None;
                    if !window_target.is_empty() {
                        s.open_path_in_new_window(&window_target);
                    }
                }),
        )
        .item(
            MenuItem::new("New Folder…")
                .on_select_tx(move |s: &mut App, tx: &mut Tx| {
                    s.tree_menu = None;
                    s.open_new_folder_prompt(new_folder_dir.as_deref(), tx);
                }),
        );
    if !is_dir && s.is_git && !s.demo {
        let previous_rel = target.clone();
        let specific_rel = target.clone();
        menu = menu
            .item(
                MenuItem::new("Compare with Previous")
                    .key("tree-compare-previous")
                    .on_select_tx(move |s: &mut App, _tx: &mut Tx| {
                        s.tree_menu = None;
                        s.compare_file_with_previous(&previous_rel);
                    }),
            )
            .item(
                MenuItem::new("Compare with Specific…")
                    .key("tree-compare-specific")
                    .on_select_tx(move |s: &mut App, tx: &mut Tx| {
                        s.tree_menu = None;
                        s.open_file_compare_palette(&specific_rel, tx);
                    }),
            );
    }
    let _ = menu
        .item(
            MenuItem::new("Rename…")
                .on_select_tx(move |s: &mut App, _tx: &mut Tx| {
                    s.tree_menu = None;
                    s.begin_tree_rename(&rename_target);
                }),
        )
        .item(
            MenuItem::new("Duplicate")
                .on_select_tx(move |s: &mut App, tx: &mut Tx| {
                    s.tree_menu = None;
                    if !duplicate_target.is_empty() {
                        s.duplicate_tree_entry(&duplicate_target, tx);
                    }
                }),
        )
        .item(
            MenuItem::new("Delete…")
                .on_select_tx(move |s: &mut App, tx: &mut Tx| {
                    s.tree_menu = None;
                    s.open_delete_prompt(delete_target.clone(), tx);
                }),
        )
        .item(
            MenuItem::new(reveal_in_label())
            .on_select_tx(move |s: &mut App, _tx: &mut Tx| {
                s.tree_menu = None;
                s.reveal_in_file_manager(&reveal_target);
            }),
        )
        .item(
            MenuItem::new("Copy Path")
                .on_select_tx(move |s: &mut App, tx: &mut Tx| {
                    s.tree_menu = None;
                    s.copy_path(&copy_path_target, true, tx);
                }),
        )
        .item(
            MenuItem::new("Copy Relative Path")
                .on_select_tx(move |s: &mut App, tx: &mut Tx| {
                    s.tree_menu = None;
                    s.copy_path(&copy_rel_target, false, tx);
                }),
        )
        .on_close(|s: &mut App| s.tree_menu = None)
        .build(k, layers);
}

fn brand(s: &App, k: &Kit) -> El {
    row()
        .key("brand")
        .gap(8.0)
        .items_center()
        .min_w(0.0)
        .help(s.project_name.clone())
        .child(
            row()
                .size(22.0, 22.0)
                .radius(6.0)
                .center()
                .fill(k.c.bg_accent)
                .child(text("t").font(TextStyle::new(13.0, 700.0)).color(k.c.text_inverse)),
        )
        .child(
            text(s.project_name.clone())
                .font(k.ty.ui_medium)
                .color(k.c.text_base)
                .max_lines(1)
                .truncate()
                .max_w(180.0),
        )
}

fn top_bar(s: &App, k: &Kit, dark: bool, titlebar_inset: f32, layers: &mut Vec<El>) -> El {
    let left = tab_strip(s, GroupId::Left, k, layers);
    let tabs = if s.right.is_some() {
        row()
            .key("tabs-split")
            .gap(6.0)
            .items_center()
            .min_w(0.0)
            .grow(1.0)
            .h_full()
            .child(left)
            .child(el().w(1.0).h(18.0).fill(k.c.border_weak))
            .child(tab_strip(s, GroupId::Right, k, layers))
    } else {
        left
    };
    row()
        .key("top")
        .w_full()
        .h(44.0)
        // Keep the brand and tabs clear of the macOS traffic lights drawn over the content; the
        // rest of the bar stays a window-drag band (inner buttons and tabs keep their presses).
        .pl(12.0 + titlebar_inset.max(0.0))
        .pr(12.0)
        .window_drag_thresholded()
        .gap(10.0)
        .items_center()
        .fill(k.c.layer_01)
        .child(brand(s, k))
        .child(el().w(1.0).h(18.0).fill(k.c.border_weak))
        .child(tabs)
        .child(
            Button::new(if dark { "Light" } else { "Dark" })
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .help("Toggle light / dark theme")
                .on_press(move |s: &mut App| s.toggle_theme(dark))
                .build(k),
        )
}

fn tab_strip(s: &App, g: GroupId, k: &Kit, layers: &mut Vec<El>) -> El {
    let mut strip = row().gap(3.0).items_center().h_full();
    for (i, tab) in s.group_tabs(g).iter().enumerate() {
        strip = strip.child(tab_chip(s, g, i, tab, k));
    }
    let key = match g {
        GroupId::Left => "tabs",
        GroupId::Right => "tabs-1",
    };
    let tabs = row()
        .key(key)
        .gap(3.0)
        .items_center()
        .min_w(0.0)
        .grow(1.0)
        .h_full()
        .scroll_x()
        .scroll_x_wheel(true)
        .child(strip);
    let menu_here = s.tab_menu.is_some() && s.tab_menu_group == g;
    if !menu_here {
        return tabs;
    }
    let target = s.tab_menu.as_ref().map(|(i, _)| *i).unwrap_or(0);
    let point = s.tab_menu.as_ref().map(|(_, p)| *p);
    // Push the context menu as an overlay without wrapping the growing, horizontally scrolling
    // tab strip in an unsized anchor row: that wrapper collapsed the strip and hid every other
    // tab while the menu was open.
    let _ = context_menu("tab-menu", el(), point)
        .item(
            MenuItem::new("Close Tab")
                .on_select_tx(move |s: &mut App, tx: &mut Tx| {
                    s.tab_menu = None;
                    s.request_close_tab_in(g, target, tx);
                }),
        )
        .item(
            MenuItem::new("Close Other Tabs")
                .on_select_tx(move |s: &mut App, _tx: &mut Tx| {
                    s.tab_menu = None;
                    if target < s.group_tabs(g).len() {
                        s.activate_tab_in(g, target);
                        s.close_other_tabs();
                    }
                }),
        )
        .item(
            MenuItem::new("Show in Files")
                .key("tab-show-in-files")
                .on_select_tx(move |s: &mut App, _tx: &mut Tx| s.show_tab_in_files_in(g, target)),
        )
        .item(
            MenuItem::new(reveal_in_label())
                .key("tab-reveal-in-file-manager")
                .on_select_tx(move |s: &mut App, _tx: &mut Tx| {
                    s.tab_menu = None;
                    if let Some(rel) = s.group_tabs(g).get(target).map(|tab| tab.rel.clone()) {
                        s.reveal_in_file_manager(&rel);
                    }
                }),
        )
        .item(
            MenuItem::new("Open in New Window")
                .on_select_tx(move |s: &mut App, _tx: &mut Tx| {
                    if let Some(rel) = s.group_tabs(g).get(target).map(|t| t.rel.clone()) {
                        s.tab_menu = None;
                        s.open_new_window(Some(rel));
                    }
                }),
        )
        .on_close(|s: &mut App| s.tab_menu = None)
        .build(k, layers);
    tabs
}

fn tab_chip(s: &App, g: GroupId, i: usize, tab: &Tab, k: &Kit) -> El {
    let active = !s.show_changes
        && !s.show_history
        && s.file_compare.is_none()
        && s.active_group == g
        && i == s.group_active(g);
    let dirty = tab.dirty();
    let tab_name = file_name(&tab.rel);
    let mut r = row()
        .key(format!("tab{}-{i}", g.suffix()))
        .label(if dirty { format!("{tab_name} (unsaved)") } else { tab_name.to_string() })
        .a11y_selected(active)
        .on_layout(move |s: &mut App, rect: [f32; 4]| {
            let rects = &mut s.tab_rects[g.index()];
            if rects.len() <= i {
                rects.resize(i + 1, [0.0; 4]);
            }
            rects[i] = rect;
        })
        .h(28.0)
        .px(9.0)
        .gap(6.0)
        .items_center()
        .radius(6.0)
        .fill(if active { k.c.layer_03 } else { Color::TRANSPARENT })
        .hover_fill(k.c.hover)
        // Middle-click closes the tab, like a browser or VS Code / Zed (the row keeps its primary
        // click for activation; `on_middle_press` must not be pre-claimed by `pointer_buttons`).
        .on_middle_press(move |s: &mut App, tx: &mut Tx| s.request_close_tab_in(g, i, tx))
        .on_press(move |s: &mut App| {
            s.tab_menu = None;
            s.activate_tab_in(g, i)
        })
        .on_secondary_press(move |s: &mut App, p, _tx: &mut Tx| {
            s.tab_menu = Some((i, p));
            s.tab_menu_group = g;
        })
        .on_drag(move |s: &mut App, d: &mut Drag, _tx: &mut Tx| match d.phase {
            Phase::Down => s.tab_drag_begin_in(g, i),
            Phase::Move => s.tab_drag_move(d.dx),
            Phase::Up => s.tab_drag_end(),
        })
        .child(icon(file_icon(&tab.rel), 12.0).color(if active { k.c.text_muted } else { k.c.text_faint }))
        .child(
            text(file_name(&tab.rel))
                .font(if active { k.ty.ui_medium } else { k.ty.ui })
                .color(if active { k.c.text_base } else { k.c.text_muted })
                .max_w(150.0)
                .max_lines(1)
                .truncate(),
        )
        .child(
            el()
                .key(format!("tab-close{}-{i}", g.suffix()))
                .label(format!("Close {tab_name}"))
                .size(18.0, 18.0)
                .radius(4.0)
                .center()
                .hover_fill(k.c.layer_04)
                .on_press(move |s: &mut App, tx: &mut Tx| s.request_close_tab_in(g, i, tx))
                .child(icon(k.glyph.close, 11.0).color(if active { k.c.text_muted } else { k.c.text_faint })),
        );
    if dirty {
        r = r.child(
            el()
                .a11y_hidden()
                .size(6.0, 6.0)
                .radius(3.0)
                .fill(if tab.disk_conflict { k.c.danger.fg } else { k.c.text_accent }),
        );
    }
    r
}

fn sidebar(s: &App, k: &Kit, width: f32) -> El {
    col()
        .key("sidebar")
        .w(width)
        .h_full()
        .min_h(0.0)
        .px(12.0)
        .pt(12.0)
        .pb(10.0)
        .gap(10.0)
        .fill(k.c.layer_01)
        .child(sidebar_switcher(s, k))
        .child(match s.sidebar_tab {
            SidebarTab::Files => files_panel(s, k),
            SidebarTab::Search => search_panel(s, k),
            SidebarTab::Changes => scm_panel(s, k),
            SidebarTab::Problems => problems_panel(s, k),
        })
}

fn side_tab(
    label: &str,
    key: &str,
    active: bool,
    badge: Option<usize>,
    k: &Kit,
    on_press: impl Fn(&mut App, &mut Tx) + 'static,
) -> El {
    let mut r = row()
        .key(key)
        .a11y_selected(active)
        .grow(1.0)
        .min_w(0.0)
        .h(30.0)
        .px(2.0)
        .gap(3.0)
        .items_center()
        .justify_center()
        .radius(7.0)
        .fill(if active { k.c.layer_03 } else { Color::TRANSPARENT })
        .hover_fill(k.c.hover)
        .on_press(on_press)
        .child(
            text(label)
                .font(TextStyle {
                    weight: if active { 600.0 } else { 500.0 },
                    ..k.ty.small
                })
                .color(if active { k.c.text_base } else { k.c.text_muted })
                .max_lines(1),
        );
    if let Some(n) = badge {
        if n > 0 {
            r = r.child(
                text(n.to_string())
                    .font(TextStyle::new(10.0, 600.0))
                    .color(k.c.warning.fg),
            );
        }
    }
    r
}

fn sidebar_switcher(s: &App, k: &Kit) -> El {
    let n = s.change_count();
    let problems = s.total_problems();
    row()
        .key("sidebar-switcher")
        .w_full()
        .gap(4.0)
        .items_center()
        .pb(2.0)
        .child(side_tab(
            "Files",
            "side-tab-files",
            s.sidebar_tab == SidebarTab::Files,
            None,
            k,
            |s: &mut App, _tx: &mut Tx| s.set_sidebar_tab(SidebarTab::Files),
        ))
        .child(side_tab(
            "Search",
            "side-tab-search",
            s.sidebar_tab == SidebarTab::Search,
            None,
            k,
            |s: &mut App, tx: &mut Tx| {
                s.set_sidebar_tab(SidebarTab::Search);
                tx.focus_when_shown("search-input", true);
            },
        ))
        .child(side_tab(
            "Changes",
            "side-tab-changes",
            s.sidebar_tab == SidebarTab::Changes,
            Some(n),
            k,
            |s: &mut App, _tx: &mut Tx| s.set_sidebar_tab(SidebarTab::Changes),
        ))
        .child(side_tab(
            "Problems",
            "side-tab-problems",
            s.sidebar_tab == SidebarTab::Problems,
            Some(problems),
            k,
            |s: &mut App, _tx: &mut Tx| s.set_sidebar_tab(SidebarTab::Problems),
        ))
}

fn files_panel(s: &App, k: &Kit) -> El {
    let mut filter_builder = TextInput::new(&s.filter)
        .placeholder("Filter files…")
        .label("Filter files")
        .width(None)
        .on_edit(|s: &mut App| &mut s.filter)
        .on_change(|s: &mut App, _| s.apply_tree_filter());
    if !s.filter.text.is_empty() {
        filter_builder = filter_builder
            .clear_button()
            .clear_button_label("Clear file filter")
            .on_action(|s: &mut App, tx: &mut Tx| {
                s.filter.clear();
                s.apply_tree_filter();
                tx.focus_when_shown("files-filter", true);
            });
    }
    let filter = filter_builder.build(k);
    let row_kit = k.clone();
    let tree = Tree::new(
        |s: &App| &s.tree,
        |s: &mut App| &mut s.tree,
        node_label as fn(&FileNode<()>) -> &str,
    )
    .name("Files")
    .row(|n, r| TreeItem::file(n, r))
    .open_on_click(true)
    .on_open(|s: &mut App, id, tx| {
        s.open_file(id);
        s.focus_editor(tx);
    })
    .on_menu(|s: &mut App, id, p, _tx| {
        s.tree.select(id);
        s.tree_menu = Some((id.to_owned(), p));
    })
    .on_drag_payload(|s: &App, id| {
        s.tree.get(id).map(|_| {
            DragPayload::new(TreeDrag { root: s.root.clone(), rel: id.to_owned() })
        })
    })
    .on_rename(|s: &mut App, id, draft, tx| s.finish_tree_rename(id, draft, tx))
    .on_rename_cancel(|s: &mut App, id, _tx| s.set_status(format!("Rename cancelled for {id}")))
    .row_el(move |s: &App, node: &FileNode<()>, r: &TreeRow<'_>, el: El| {
        let target_dir = if node.dir { r.id.to_owned() } else { dir_of(r.id).to_string() };
        let mut el = el.drag_preview_label(node.name.clone());
        if r.is_editing() {
            return el;
        }
        if node.dir
            && !target_dir.is_empty()
            && s.tree_drop_target.as_deref() == Some(target_dir.as_str())
        {
            let accent = if s.tree_drop_copy {
                row_kit.c.success.fg
            } else {
                row_kit.c.text_accent
            };
            el = el.fill(row_kit.c.layer_03).outline(1.0, -1.0, accent);
        }
        let hover_dir = target_dir.clone();
        let accept_dir = target_dir.clone();
        let drop_dir = target_dir;
        el.accepts_payload(move |s: &App, p| {
            p.downcast_ref::<TreeDrag>().is_some_and(|d| {
                d.root == s.root
                    && (s.can_move_tree_entry(&d.rel, &accept_dir)
                        || s.can_copy_tree_entry(&d.rel, &accept_dir))
            })
        })
        .on_payload_hover(move |s: &mut App, h, tx| {
            if h.left() {
                if s.tree_drop_target.as_deref() == Some(hover_dir.as_str()) {
                    s.tree_drop_target = None;
                    s.tree_drop_copy = false;
                }
            } else if h.over() {
                let copy = drag_copy_modifier(tx.mods());
                let valid = h.downcast_ref::<TreeDrag>().is_some_and(|d| {
                    if d.root != s.root {
                        return false;
                    }
                    if copy {
                        s.can_copy_tree_entry(&d.rel, &hover_dir)
                    } else {
                        s.can_move_tree_entry(&d.rel, &hover_dir)
                    }
                });
                if valid {
                    if s.tree_drop_target.as_deref() != Some(hover_dir.as_str()) {
                        s.tree_drop_target = Some(hover_dir.clone());
                    }
                    s.tree_drop_copy = copy;
                } else if s.tree_drop_target.as_deref() == Some(hover_dir.as_str()) {
                    s.tree_drop_target = None;
                    s.tree_drop_copy = false;
                }
            }
        })
        .on_payload_drop(move |s: &mut App, p, _point, tx| {
            let copy = drag_copy_modifier(tx.mods());
            s.tree_drop_target = None;
            s.tree_drop_copy = false;
            if let Some(d) = p.downcast_ref::<TreeDrag>() {
                if d.root == s.root {
                    if copy {
                        s.copy_tree_entry(&d.rel, &drop_dir, tx);
                    } else {
                        s.move_tree_entry(&d.rel, &drop_dir, tx);
                    }
                }
            }
        })
        .on_payload_drag_end(move |s: &mut App, _outcome, _tx| {
            s.tree_drop_target = None;
            s.tree_drop_copy = false;
        })
    })
    .scroll_bar(true)
    .build(s, k)
    .grow(1.0)
    .min_h(0.0)
    .min_w(0.0);

    let tree = col()
        .key("tree-drop-root")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .min_w(0.0)
        .accepts_payload(|s: &App, p| {
            p.downcast_ref::<TreeDrag>().is_some_and(|d| {
                d.root == s.root
                    && (s.can_move_tree_entry(&d.rel, "")
                        || s.can_copy_tree_entry(&d.rel, ""))
            })
        })
        .on_payload_hover(|s: &mut App, h, tx| {
            if h.left() {
                if s.tree_drop_target.as_deref() == Some("") {
                    s.tree_drop_target = None;
                    s.tree_drop_copy = false;
                }
            } else if h.over() {
                let copy = drag_copy_modifier(tx.mods());
                let valid = h.downcast_ref::<TreeDrag>().is_some_and(|d| {
                    if d.root != s.root {
                        return false;
                    }
                    if copy {
                        s.can_copy_tree_entry(&d.rel, "")
                    } else {
                        s.can_move_tree_entry(&d.rel, "")
                    }
                });
                if valid {
                    s.tree_drop_target = Some(String::new());
                    s.tree_drop_copy = copy;
                } else if s.tree_drop_target.as_deref() == Some("") {
                    s.tree_drop_target = None;
                    s.tree_drop_copy = false;
                }
            }
        })
        .on_payload_drop(|s: &mut App, p, _point, tx| {
            let copy = drag_copy_modifier(tx.mods());
            s.tree_drop_target = None;
            s.tree_drop_copy = false;
            if let Some(d) = p.downcast_ref::<TreeDrag>() {
                if d.root == s.root {
                    if copy {
                        s.copy_tree_entry(&d.rel, "", tx);
                    } else {
                        s.move_tree_entry(&d.rel, "", tx);
                    }
                }
            }
        })
        .child(tree);

    let mut panel = col()
        .key("files-panel")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(10.0)
        .child(el().key("files-filter").w_full().child(filter))
        .child(tree);
    let dir_hint = s
        .tree
        .cursor()
        .filter(|id| s.tree.get(id).is_some())
        .map(|id| {
            if s.tree.get(id).is_some_and(|n| n.dir) {
                id.to_string()
            } else {
                dir_of(id).to_string()
            }
        })
        .unwrap_or_default();
    let new_file_dir = dir_hint.clone();
    let new_folder_dir = dir_hint;
    let (footer_text, footer_color) = if let Some(target) = &s.tree_drop_target {
        let dest = if target.is_empty() { "workspace root" } else { target.as_str() };
        if s.tree_drop_copy {
            (format!("Copy to {dest}"), k.c.success.fg)
        } else {
            (format!("Move to {dest}"), k.c.text_accent)
        }
    } else {
        (format!("{} files", s.files.len()), k.c.text_faint)
    };
    panel = panel.child(
        col()
            .key("files-footer")
            .w_full()
            .gap(6.0)
            .child(el().w_full().h(1.0).fill(k.c.border_weak))
            .child(
                row()
                    .key("files-footer-actions")
                    .w_full()
                    .h(28.0)
                    .gap(8.0)
                    .items_center()
                    .child(
                        Button::new("New file")
                            .variant(ButtonVariant::Ghost)
                            .control_size(ControlSize::Small)
                            .icon(&rune_kit::glyphs::FILE_TEXT)
                            .help(key_label("New file (⌘N)"))
                            .on_press(move |s: &mut App, tx: &mut Tx| {
                                let hint = (!new_file_dir.is_empty()).then_some(new_file_dir.as_str());
                                s.open_new_file_prompt(hint, tx);
                            })
                            .build(k),
                    )
                    .child(
                        Button::new("New folder")
                            .variant(ButtonVariant::Ghost)
                            .control_size(ControlSize::Small)
                            .icon(&rune_kit::glyphs::FOLDER)
                            .help(key_label("New folder (⌘⇧N)"))
                            .on_press(move |s: &mut App, tx: &mut Tx| {
                                let hint = (!new_folder_dir.is_empty()).then_some(new_folder_dir.as_str());
                                s.open_new_folder_prompt(hint, tx);
                            })
                            .build(k),
                    )
                    .child(row().grow(1.0))
                    .child(
                        row()
                            .key("refresh-all")
                            .label("Refresh workspace")
                            .size(24.0, 24.0)
                            .radius(6.0)
                            .center()
                            .hover_fill(k.c.layer_03)
                            .on_press(|s: &mut App| s.refresh_all())
                            .child(text("↻").font(TextStyle::new(12.0, 500.0)).color(k.c.text_muted)),
                    ),
            )
            .child(
                text(footer_text)
                    .key("files-footer-status")
                    .font(k.ty.small)
                    .color(footer_color)
                    .max_lines(1)
                    .truncate()
                    .w_full(),
            ),
    );
    panel
}

fn problems_panel(s: &App, k: &Kit) -> El {
    let (errors, warnings, infos) = s.diagnostic_counts();
    let summary = if s.total_problems() == 0 {
        "No problems detected".to_string()
    } else {
        let mut parts = Vec::new();
        if errors > 0 {
            parts.push(format!("{errors} error{}", if errors == 1 { "" } else { "s" }));
        }
        if warnings > 0 {
            parts.push(format!("{warnings} warning{}", if warnings == 1 { "" } else { "s" }));
        }
        if infos > 0 {
            parts.push(format!("{infos} info"));
        }
        parts.join(" · ")
    };
    let lang_hint = s.active_tab().and_then(|tab| {
        let lang = match tab.kind {
            DocKind::Markdown => Some("markdown"),
            DocKind::Mermaid => None,
            _ => lsp::LspManager::language_for_rel(&tab.rel),
        }?;
        let status = if s.lsp.is_ready(lang) {
            "ready".to_string()
        } else if let Some(err) = s.lsp_unavailable.get(lang) {
            format!("unavailable ({err})")
        } else if s.lsp_enabled() {
            "starting…".to_string()
        } else {
            return None;
        };
        Some(format!("LSP {}: {status}", lang))
    });
    let mut list = col().key("problems-list").w_full().gap(2.0);
    if s.diagnostics.is_empty() {
        let detail = lang_hint.clone().unwrap_or_else(|| {
            "Language servers for Rust, C/C++, Python, TypeScript/JavaScript and Go publish diagnostics here when installed."
                .to_string()
        });
        list = list.child(
            col()
                .key("problems-empty")
                .w_full()
                .padding(8.0)
                .gap(4.0)
                .child(text("No problems detected").font(k.ty.ui_medium).color(k.c.text_base))
                .child(text(detail).font(k.ty.small).color(k.c.text_muted).wrap()),
        );
    } else {
        for (rel, diags) in &s.diagnostics {
            if diags.is_empty() {
                continue;
            }
            let dir = dir_of(rel);
            let mut header = row()
                .w_full()
                .h(26.0)
                .px(4.0)
                .gap(6.0)
                .items_center()
                .min_w(0.0)
                .child(
                    text(file_name(rel))
                        .font(k.ty.ui_medium)
                        .color(k.c.text_base)
                        .max_lines(1)
                        .truncate()
                        .grow(1.0)
                        .min_w(0.0),
                );
            if !dir.is_empty() {
                header = header.child(
                    text(dir)
                        .font(k.ty.small)
                        .color(k.c.text_faint)
                        .max_lines(1)
                        .truncate()
                        .min_w(0.0),
                );
            }
            list = list.child(header);
            for (i, d) in diags.iter().enumerate() {
                let (glyph, color) = severity_glyph(d.severity, k);
                let message = d.message.lines().next().unwrap_or("").to_string();
                let meta = match (&d.source, &d.code) {
                    (src, Some(code)) if !src.is_empty() => format!("{src} {code}"),
                    (_src, Some(code)) => code.clone(),
                    (src, None) if !src.is_empty() => src.clone(),
                    _ => String::new(),
                };
                let rel_click = rel.clone();
                list = list.child(
                    row()
                        .key(format!("problem-{rel}-{i}"))
                        .w_full()
                        .min_h(26.0)
                        .px(6.0)
                        .py(3.0)
                        .gap(7.0)
                        .items_center()
                        .radius(4.0)
                        .hover_fill(k.c.hover)
                        .help(format!("{}: {}", d.severity.label(), d.message))
                        .on_press(move |s: &mut App, tx: &mut Tx| {
                            s.open_problem(&rel_click, i, tx);
                        })
                        .child(icon(glyph, 14.0).color(color))
                        .child(
                            text(message)
                                .font(k.ty.small)
                                .color(k.c.text_base)
                                .max_lines(1)
                                .truncate()
                                .grow(1.0)
                                .min_w(0.0),
                        )
                        .child(
                            text(format!("{}:{}", d.range.start.line + 1, d.range.start.character + 1))
                                .font(k.ty.small)
                                .color(k.c.text_faint),
                        ),
                );
                if !meta.is_empty() {
                    list = list.child(
                        text(format!("      {}", meta)).font(k.ty.small).color(k.c.text_faint).px(6.0),
                    );
                }
            }
        }
    }
    let mut panel = col()
        .key("problems-panel")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(6.0)
        .child(
            row()
                .w_full()
                .px(4.0)
                .gap(6.0)
                .items_center()
                .child(
                    text(summary)
                        .font(k.ty.ui_medium)
                        .color(k.c.text_base)
                        .max_lines(1)
                        .truncate()
                        .grow(1.0)
                        .min_w(0.0),
                )
                .child(
                    Button::new("Next")
                        .variant(ButtonVariant::Ghost)
                        .control_size(ControlSize::Small)
                        .help("Go to next problem (F8)")
                        .on_press(|s: &mut App, tx: &mut Tx| {
                            s.jump_diagnostic(1, tx);
                        })
                        .build(k),
                ),
        )
        .child(el().w_full().h(1.0).fill(k.c.border_weak))
        .child(
            col()
                .key("problems-scroll")
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(list)
                .scroll_bar(k),
        );
    if let Some(hint) = lang_hint {
        panel = panel
            .child(el().w_full().h(1.0).fill(k.c.border_weak))
            .child(
                text(hint)
                    .font(k.ty.small)
                    .color(k.c.text_faint)
                    .max_lines(1)
                    .truncate(),
            );
    }
    panel
}

fn severity_glyph(severity: Severity, k: &Kit) -> (&'static rune::Icon, Color) {
    match severity {
        Severity::Error => (&rune_kit::glyphs::CIRCLE_X, k.c.danger.fg),
        Severity::Warning => (&rune_kit::glyphs::WARNING, k.c.warning.fg),
        Severity::Information | Severity::Hint => (&rune_kit::glyphs::INFO, k.c.info.fg),
    }
}

fn diagnostic_decorations(diags: &[Diagnostic], text: &str, k: &Kit) -> Vec<rune::TextDecoration> {
    let mut out = Vec::with_capacity(diags.len());
    for d in diags {
        let (a, b) = lsp::range_to_bytes(text, &d.range);
        let (a, b) = if b > a {
            (a, b)
        } else {
            let line = d.range.start.line as usize;
            let mut line_idx = 0usize;
            let mut start = 0usize;
            let mut range = None;
            for (i, byte) in text.bytes().enumerate() {
                if byte == b'\n' {
                    if line_idx == line {
                        range = Some((start, i));
                        break;
                    }
                    line_idx += 1;
                    start = i + 1;
                }
            }
            if range.is_none() && line_idx == line {
                range = Some((start, text.len()));
            }
            match range {
                Some((a, b)) if b > a => (a, b),
                _ => continue,
            }
        };
        let color = match d.severity {
            Severity::Error => k.c.danger.fg,
            Severity::Warning => k.c.warning.fg,
            Severity::Information => k.c.info.fg,
            Severity::Hint => k.c.text_faint,
        };
        out.push(
            rune::TextDecoration::underline(a..b)
                .wavy()
                .color(color)
                .thickness(1.3),
        );
    }
    out
}

fn dir_of(rel: &str) -> &str {
    rel.rsplit_once('/').map(|(d, _)| d).unwrap_or("")
}

fn search_input_key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    match &ev.key {
        Key::Escape if s.search_pending => {
            s.cancel_search(tx);
            true
        }
        Key::Down if !s.search_hits.is_empty() => s.search_step(1, tx),
        Key::Up if !s.search_hits.is_empty() => s.search_step(-1, tx),
        Key::Enter if !s.search_hits.is_empty() => s.open_selected_search_hit(tx),
        _ => false,
    }
}

fn replace_input_key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    match &ev.key {
        Key::Escape if s.search_pending => {
            s.cancel_search(tx);
            true
        }
        Key::Down if !s.search_hits.is_empty() => s.search_step(1, tx),
        Key::Up if !s.search_hits.is_empty() => s.search_step(-1, tx),
        Key::Enter => {
            s.replace_in_workspace(tx);
            true
        }
        _ => false,
    }
}

fn search_panel(s: &App, k: &Kit) -> El {
    let mut input_builder = TextInput::new(&s.search_query)
        .placeholder("Search in files…")
        .label("Search in files")
        .width(None)
        .on_edit(|s: &mut App| &mut s.search_query)
        .on_change(|s: &mut App, tx: &mut Tx| s.search_query_changed(tx))
        .on_key_preview(search_input_key);
    if !s.search_query.text.is_empty() {
        input_builder = input_builder
            .clear_button()
            .clear_button_label("Clear workspace search")
            .on_action(|s: &mut App, tx: &mut Tx| {
                s.search_query.clear();
                s.search_query_changed(tx);
                tx.focus_when_shown("search-input", true);
            });
    }
    let input = input_builder.build(k);
    let mut replace_builder = TextInput::new(&s.search_replace)
        .placeholder("Replace with…")
        .label("Replace with")
        .width(None)
        .on_edit(|s: &mut App| &mut s.search_replace)
        .on_key_preview(replace_input_key);
    if !s.search_replace.text.is_empty() {
        replace_builder = replace_builder
            .clear_button()
            .clear_button_label("Clear workspace replacement")
            .on_action(|s: &mut App, tx: &mut Tx| {
                s.search_replace.clear();
                tx.focus_when_shown("search-replace", true);
            });
    }
    let replace_input = replace_builder.build(k);
    let mut include_builder = TextInput::new(&s.search_include)
        .placeholder("include: src/, *.rs")
        .label("Files to include")
        .width(None)
        .on_edit(|s: &mut App| &mut s.search_include)
        .on_change(|s: &mut App, tx: &mut Tx| s.search_query_changed(tx))
        .on_key_preview(search_input_key);
    if !s.search_include.text.is_empty() {
        include_builder = include_builder
            .clear_button()
            .clear_button_label("Clear include filter")
            .on_action(|s: &mut App, tx: &mut Tx| {
                s.search_include.clear();
                s.search_query_changed(tx);
                tx.focus_when_shown("search-include", true);
            });
    }
    let include_input = include_builder.build(k);
    let mut exclude_builder = TextInput::new(&s.search_exclude)
        .placeholder("exclude: vendor/, *.min.js")
        .label("Files to exclude")
        .width(None)
        .on_edit(|s: &mut App| &mut s.search_exclude)
        .on_change(|s: &mut App, tx: &mut Tx| s.search_query_changed(tx))
        .on_key_preview(search_input_key);
    if !s.search_exclude.text.is_empty() {
        exclude_builder = exclude_builder
            .clear_button()
            .clear_button_label("Clear exclude filter")
            .on_action(|s: &mut App, tx: &mut Tx| {
                s.search_exclude.clear();
                s.search_query_changed(tx);
                tx.focus_when_shown("search-exclude", true);
            });
    }
    let exclude_input = exclude_builder.build(k);
    let summary = if let Some(err) = &s.search_error {
        format!("Invalid regex: {err}")
    } else if s.search_pending || s.search_cancelled {
        String::new()
    } else if !s.search_ran {
        "Type to search every workspace file".to_string()
    } else if s.search_hits.is_empty() {
        "No matches".to_string()
    } else {
        format!(
            "{} match{} in {} file{}{}",
            s.search_hits.len(),
            if s.search_hits.len() == 1 { "" } else { "es" },
            s.search_files,
            if s.search_files == 1 { "" } else { "s" },
            if s.search_truncated {
                format!(" (first {})", s.search_max_hits)
            } else if s.search_files_truncated {
                format!(" (first {} files)", s.search_max_files)
            } else {
                String::new()
            }
        )
    };
    let mut results = col().key("search-results").w_full().gap(2.0);
    if s.search_ran
        && !s.search_pending
        && (s.search_truncated || s.search_files_truncated)
    {
        let mut note = String::new();
        if s.search_truncated {
            note.push_str(&format!(
                "Showing the first {} matches.",
                s.search_max_hits
            ));
        }
        if s.search_files_truncated {
            if !note.is_empty() {
                note.push(' ');
            }
            note.push_str(&format!(
                "Only the first {} matching files were scanned.",
                s.search_max_files
            ));
        }
        note.push_str(" Narrow include/exclude filters to see more.");
        results = results.child(
            col()
                .key("search-truncated")
                .w_full()
                .padding(6.0)
                .radius(4.0)
                .fill(k.c.layer_02)
                .child(text(note).font(k.ty.small).color(k.c.warning.fg).wrap()),
        );
    }
    if !s.search_ran {
        results = results.child(
            col()
                .w_full()
                .padding(8.0)
                .gap(4.0)
                .child(text("Search the workspace").font(k.ty.ui_medium).color(k.c.text_base))
                .child(
                    text("Find text across files. Smart-case: lowercase matches any case, an uppercase letter makes it exact.")
                        .font(k.ty.small)
                        .color(k.c.text_muted)
                        .wrap(),
                ),
        );
    } else if s.search_hits.is_empty() {
        let empty = if s.search_pending {
            "Searching…"
        } else if s.search_cancelled {
            "Search cancelled"
        } else {
            "No matches"
        };
        results = results.child(
            col()
                .w_full()
                .padding(8.0)
                .child(text(empty).font(k.ty.ui).color(k.c.text_muted)),
        );
    } else {
        let mut last_file = String::new();
        for (i, hit) in s.search_hits.iter().enumerate() {
            if hit.rel != last_file {
                let dir = dir_of(&hit.rel);
                let mut hdr = row()
                    .w_full()
                    .h(26.0)
                    .px(4.0)
                    .gap(6.0)
                    .items_center()
                    .min_w(0.0)
                    .child(
                        text(file_name(&hit.rel))
                            .font(k.ty.ui_medium)
                            .color(k.c.text_base)
                            .max_lines(1)
                            .truncate()
                            .grow(1.0)
                            .min_w(0.0),
                    );
                if !dir.is_empty() {
                    hdr = hdr.child(
                        text(dir)
                            .font(k.ty.small)
                            .color(k.c.text_faint)
                            .max_lines(1)
                            .truncate()
                            .min_w(0.0),
                    );
                }
                results = results.child(hdr);
                last_file = hit.rel.clone();
            }
            let selected_hit = i == s.search_selected;
            results = results.child(
                row()
                    .key(format!("search-hit-{i}"))
                    .w_full()
                    .min_h(24.0)
                    .px(6.0)
                    .py(2.0)
                    .gap(8.0)
                    .items_center()
                    .radius(4.0)
                    .fill(if selected_hit { k.c.layer_03 } else { Color::TRANSPARENT })
                    .hover_fill(k.c.hover)
                    .on_press(move |s: &mut App, tx: &mut Tx| s.open_search_hit(i, tx))
                    .child(
                        text(hit.line.to_string())
                            .font(k.ty.mono)
                            .color(k.c.text_faint)
                            .w(28.0),
                    )
                    .child(
                        text(hit.preview.clone())
                            .font(k.ty.small)
                            .color(k.c.text_muted)
                            .max_lines(1)
                            .truncate()
                            .grow(1.0)
                            .min_w(0.0),
                    ),
            );
        }
    }
    let list = col()
        .key("search-list")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .scroll(ScrollSpec { stick_bottom: false })
        .child(results)
        .scroll_bar(k);
    let toggle = |key: &'static str, label: &'static str, active: bool, help: &'static str, k: &Kit| {
        row().key(key).child(
            Button::new(label)
                .variant(if active { ButtonVariant::Contrast } else { ButtonVariant::Ghost })
                .control_size(ControlSize::Small)
                .pressed(active)
                .help(help)
                .on_press(move |s: &mut App, tx: &mut Tx| {
                    if key == "search-case" {
                        s.toggle_search_case(tx);
                    } else if key == "search-regex" {
                        s.toggle_search_regex(tx);
                    } else {
                        s.toggle_search_whole_word(tx);
                    }
                    tx.focus_when_shown("search-input", true);
                })
                .build(k),
        )
    };
    let toggles = row()
        .key("search-toggles")
        .w_full()
        .gap(4.0)
        .items_center()
        .child(toggle("search-case", "Aa", s.search_match_case, "Match case", k))
        .child(toggle("search-word", "Word", s.search_whole_word, "Match whole word", k))
        .child(toggle("search-regex", ".*", s.search_regex, "Use regular expression", k))
        .child(row().grow(1.0));
    let replace_row = row()
        .key("search-replace-row")
        .w_full()
        .gap(4.0)
        .items_center()
        .child(el().key("search-replace").grow(1.0).min_w(0.0).child(replace_input))
        .child(
            Button::new(if s.workspace_replace_pending() { "Replacing…" } else { "Replace All" })
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .help("Replace every match in workspace files")
                .on_press(|s: &mut App, tx: &mut Tx| {
                    s.replace_in_workspace(tx);
                })
                .build(k),
        );
    let mut action_buttons: Vec<El> = Vec::new();
    if !s.search_hits.is_empty() && !s.workspace_replace_pending() {
        action_buttons.push(
            Button::new("Replace Match")
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .help("Replace the selected search result only")
                .on_press(|s: &mut App, tx: &mut Tx| {
                    s.replace_selected_search_hit(tx);
                })
                .build(k),
        );
    }
    if s.can_undo_workspace_replace() {
        action_buttons.push(
            Button::new("Undo")
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .help("Undo the last workspace replace")
                .on_press(|s: &mut App, tx: &mut Tx| {
                    s.undo_workspace_replace(tx);
                })
                .build(k),
        );
    }
    if s.can_redo_workspace_replace() {
        action_buttons.push(
            Button::new("Redo")
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .help("Redo the last undone workspace replace")
                .on_press(|s: &mut App, tx: &mut Tx| {
                    s.redo_workspace_replace(tx);
                })
                .build(k),
        );
    }
    let actions_row = if action_buttons.is_empty() {
        None
    } else {
        let mut r = row().key("search-actions-row").w_full().gap(4.0).items_center();
        for button in action_buttons {
            r = r.child(button);
        }
        Some(r)
    };
    let filters = row()
        .key("search-filters")
        .w_full()
        .gap(4.0)
        .items_center()
        .child(el().key("search-include").grow(1.0).min_w(0.0).child(include_input))
        .child(el().key("search-exclude").grow(1.0).min_w(0.0).child(exclude_input));
    let mut panel = col()
        .key("search-panel")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(6.0)
        .child(el().key("search-input").w_full().child(input))
        .child(replace_row);
    if let Some(actions_row) = actions_row {
        panel = panel.child(actions_row);
    }
    panel = panel
        .child(filters)
        .child(toggles);
    if !summary.is_empty() {
        panel = panel.child(
            text(summary.clone())
                .key("search-summary")
                .font(k.ty.small)
                .color(if s.search_error.is_some() { k.c.danger.fg } else { k.c.text_faint })
                .max_lines(1)
                .truncate()
                .w_full()
                .help(summary),
        );
    }
    if s.search_pending || s.search_cancelled {
        let total = s.search_total;
        let scanned = s.search_scanned.min(total);
        let matches = s.search_hits.len();
        let label = if s.search_pending {
            if total > 0 {
                format!(
                    "Scanning {scanned}/{total} files · {matches} match{}",
                    if matches == 1 { "" } else { "es" }
                )
            } else {
                "Starting search…".to_string()
            }
        } else {
            format!(
                "Search cancelled · {scanned}/{total} files · {matches} match{}",
                if matches == 1 { "" } else { "es" }
            )
        };
        let mut progress = row()
            .key("search-progress")
            .w_full()
            .px(2.0)
            .gap(6.0)
            .items_center()
            .child(
                text(label)
                    .font(k.ty.small)
                    .color(if s.search_cancelled { k.c.warning.fg } else { k.c.text_muted })
                    .max_lines(1)
                    .truncate()
                    .grow(1.0)
                    .min_w(0.0),
            );
        if s.search_pending {
            progress = progress.child(
                row().key("search-cancel").child(
                    Button::new("Cancel")
                        .variant(ButtonVariant::Ghost)
                        .control_size(ControlSize::Small)
                        .help("Cancel workspace search (Esc)")
                        .on_press(|s: &mut App, tx: &mut Tx| s.cancel_search(tx))
                        .build(k),
                ),
            );
        }
        panel = panel.child(progress);
    }
    panel.child(list)
}

fn scm_panel(s: &App, k: &Kit) -> El {
    if !s.is_git {
        return col()
            .key("scm-panel")
            .w_full()
            .grow(1.0)
            .center()
            .gap(6.0)
            .child(text("Not a git repository").font(k.ty.ui_medium).color(k.c.text_base))
            .child(
                text("Open a folder inside a git repository to review and stage changes.")
                    .font(k.ty.small)
                    .color(k.c.text_muted)
                    .wrap(),
            );
    }
    let git_busy = s.git_busy.is_some();
    let branch_label = if s.branch.is_empty() {
        "detached".to_string()
    } else {
        format!("⎇ {}", short_label(&s.branch, 28))
    };
    let branch_help = if s.branch.is_empty() {
        "Checkout / create / rename / delete branches".to_string()
    } else {
        format!("Branch: {} · checkout / create / rename / delete", s.branch)
    };
    let toolbar = col()
        .key("scm-toolbar")
        .w_full()
        .gap(4.0)
        .child(
            row()
                .key("scm-branch-row")
                .w_full()
                .min_w(0.0)
                .items_center()
                .child(
                    row().key("scm-branch").grow(1.0).min_w(0.0).child(
                        Button::new(branch_label)
                            .variant(ButtonVariant::Ghost)
                            .control_size(ControlSize::Small)
                            .disabled(git_busy)
                            .help(branch_help)
                            .on_press(|s: &mut App, tx: &mut Tx| s.open_branches_palette(tx))
                            .build(k),
                    ),
                ),
        )
        .child(
            row()
                .key("scm-actions-row")
                .w_full()
                .gap(2.0)
                .items_center()
                .child(scm_tool_button("scm-fetch", "Fetch", "Fetch from remote (prune)", k, git_busy, |s, _| {
                    s.fetch_remote();
                }))
                .child({
                    let help = format!(
                        "Pull using {} strategy (configure with Git: Set pull strategy…)",
                        s.pull_mode.label()
                    );
                    scm_tool_button("scm-pull", "Pull", &help, k, git_busy, |s, _| {
                        s.pull_remote();
                    })
                })
                .child({
                    let push_help = if s.push_options.trim().is_empty() {
                        "Push current branch".to_string()
                    } else {
                        format!("Push current branch with options: {}", s.push_options)
                    };
                    scm_tool_button("scm-push", "Push", &push_help, k, git_busy, |s, _| {
                        s.push_remote();
                    })
                })
                .child(scm_tool_button("scm-history", "History", "Show commit history", k, git_busy, |s, _| {
                    s.show_history_view();
                })),
        );
    // Commit box (same pattern as VS Code's Source Control view): Enter adds a body line,
    // Cmd/Ctrl+Enter commits.
    let commit_input = TextArea::new(&s.commit_msg)
        .placeholder(key_label("Commit message (⌘↩ to commit)"))
        .label("Commit message")
        .width(None)
        .auto_grow(1, 6)
        .scroll_bar(true)
        .return_inserts_newline(true)
        .on_edit(|s: &mut App| &mut s.commit_msg)
        .on_submit(|s: &mut App, _tx: &mut Tx| {
            s.commit_staged();
        })
        .build(k);
    let can_finish_merge = s.git_operation == GitOperation::Merge;
    let can_commit = s.conflicts.is_empty()
        && matches!(s.git_operation, GitOperation::None | GitOperation::Merge)
        && !s.commit_msg.text.trim().is_empty()
        && (!s.staged.is_empty()
            || (s.commit_amend && !s.git_operation.in_progress())
            || can_finish_merge);
    let commit_btn = Button::new(if s.commit_amend { "Amend" } else { "Commit" })
        .variant(if can_commit { ButtonVariant::Submit } else { ButtonVariant::Outline })
        .control_size(ControlSize::Small)
        .disabled(!can_commit || git_busy)
        .shortcut(key_label("⌘⏎"))
        .help(key_label("Commit staged changes (⌘⏎)"))
        .on_press(|s: &mut App| {
            s.commit_staged();
        })
        .build(k);
    let amend_btn = row().key("commit-amend").child(
        Button::new("Amend")
            .variant(if s.commit_amend { ButtonVariant::Contrast } else { ButtonVariant::Ghost })
            .control_size(ControlSize::Small)
            .disabled(git_busy || s.git_operation.in_progress())
            .pressed(s.commit_amend)
            .help("Amend the last commit instead of creating a new one")
            .on_press(|s: &mut App| s.toggle_commit_amend())
            .build(k),
    );
    let commit_block = col()
        .w_full()
        .gap(6.0)
        .child(el().key("commit-input").w_full().child(commit_input))
        .child(
            row()
                .w_full()
                .gap(6.0)
                .items_center()
                .child(row().key("commit-button").child(commit_btn))
                .child(amend_btn)
                .child(row().grow(1.0))
                .child(
                    row().key("discard-all").child(
                        Button::new("Discard all")
                            .variant(ButtonVariant::Ghost)
                            .control_size(ControlSize::Small)
                            .disabled(s.change_count() == 0 || git_busy)
                            .help("Discard every staged, unstaged and untracked change…")
                            .on_press(|s: &mut App, tx: &mut Tx| s.request_discard_all(tx))
                            .build(k),
                    ),
                ),
        );

    // Change lists.
    let mut list = col().key("scm-list-content").w_full().gap(2.0);
    if s.staged.is_empty() && s.unstaged.is_empty() && s.conflicts.is_empty() {
        let (title, detail) = if s.git_operation == GitOperation::Merge {
            ("Merge in progress", "All conflicts are resolved. Commit to finish the merge.")
        } else if s.git_operation.in_progress() {
            (
                s.git_operation.title(),
                "No conflicts remain. Continue, Skip, or Abort.",
            )
        } else {
            ("Working tree clean", "No changes against HEAD.")
        };
        list = list.child(
            col()
                .key("scm-clean")
                .w_full()
                .padding(10.0)
                .gap(4.0)
                .child(text(title).font(k.ty.ui_medium).color(k.c.text_base))
                .child(text(detail).font(k.ty.small).color(k.c.text_muted)),
        );
    }
    if !s.conflicts.is_empty() {
        list = list.child(
            col()
                .key("scm-conflicts")
                .w_full()
                .gap(2.0)
                .child(scm_section_header(
                    match s.git_operation {
                        GitOperation::Rebase | GitOperation::CherryPick | GitOperation::Revert => {
                            "CONFLICTS"
                        }
                        _ => "MERGE CHANGES",
                    },
                    s.conflicts.len(),
                    None,
                    k,
                    |_: &mut App| {},
                ))
                .child(col().key("scm-conflict-rows").gap(2.0).children(
                    s.conflicts.iter().enumerate().map(|(i, e)| {
                        let blocked = git_busy || s.conflict_dirty_open(&e.rel);
                        scm_conflict_row(e, i, k, blocked)
                    }),
                )),
        );
    }
    if !s.staged.is_empty() {
        list = list.child(
            col()
                .key("scm-staged")
                .w_full()
                .gap(2.0)
                .child(scm_section_header("STAGED CHANGES", s.staged.len(), Some(("Unstage all", "unstage-all")), k, |s: &mut App| {
                    s.unstage_all()
                }))
                .child(col().key("scm-staged-rows").gap(2.0).children(s.staged.iter().enumerate().map(|(i, e)| {
                    let selected = matches!(&s.change_filter, Some((true, rel)) if rel == &e.rel);
                    scm_row(e, true, i, k, selected)
                }))),
        );
    }
    if !s.unstaged.is_empty() {
        list = list.child(
            col()
                .key("scm-unstaged")
                .w_full()
                .gap(2.0)
                .child(scm_section_header(
                    "CHANGES",
                    s.unstaged.len(),
                    if s.conflicts.is_empty() {
                        Some(("Stage all", "stage-all"))
                    } else {
                        None
                    },
                    k,
                    |s: &mut App| s.stage_all(),
                ))
                .child(col().key("scm-unstaged-rows").gap(2.0).children(s.unstaged.iter().enumerate().map(|(i, e)| {
                    let selected = matches!(&s.change_filter, Some((false, rel)) if rel == &e.rel);
                    scm_row(e, false, i, k, selected)
                }))),
        );
    }
    let lists = col()
        .key("scm-list")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .scroll(ScrollSpec { stick_bottom: false })
        .child(list)
        .scroll_bar(k);

    let mut panel = col()
        .key("scm-panel")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(6.0)
        .child(toolbar);
    if let Some(banner) = git_operation_banner(s, k) {
        panel = panel.child(banner);
    }
    panel
        .child(commit_block)
        .child(el().w_full().h(1.0).fill(k.c.border_weak))
        .child(lists)
}

fn git_operation_banner(s: &App, k: &Kit) -> Option<El> {
    let op = s.git_operation;
    if !op.in_progress() {
        return None;
    }
    let busy = s.git_busy.is_some();
    let can_continue = !busy && s.conflicts.is_empty();
    let mut top = row()
        .w_full()
        .gap(6.0)
        .items_center()
        .child(el().w(3.0).h(16.0).radius(1.5).fill(k.c.text_accent))
        .child(
            text(match op {
                GitOperation::Merge => "Merge",
                GitOperation::Rebase => "Rebase",
                GitOperation::CherryPick => "Cherry-pick",
                GitOperation::Revert => "Revert",
                GitOperation::None => "Git",
            })
            .font(k.ty.small)
            .color(k.c.text_base)
            .max_lines(1)
            .truncate()
            .grow(1.0)
            .min_w(0.0),
        );
    if op == GitOperation::Rebase && s.rebase_todo.is_some() {
        top = top.child(row().key("git-edit-todo").child(
            Button::new("Edit Todo")
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .disabled(busy)
                .help("Open the rebase todo list; save it, then Continue or Abort")
                .on_press(|s: &mut App, tx: &mut Tx| {
                    s.open_rebase_todo(tx);
                })
                .build(k),
        ));
    }
    let mut actions = row().w_full().gap(4.0).items_center();
    if op != GitOperation::Merge {
        let help = if s.conflicts.is_empty() {
            format!("Continue the in-progress {}", op.label())
        } else {
            "Resolve all conflicts before continuing".to_string()
        };
        actions = actions.child(row().key("git-continue").child(
            Button::new("Continue")
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .disabled(!can_continue)
                .help(help)
                .on_press(|s: &mut App, _tx: &mut Tx| {
                    s.continue_git_operation();
                })
                .build(k),
        ));
    }
    if matches!(op, GitOperation::Rebase | GitOperation::CherryPick | GitOperation::Revert) {
        actions = actions.child(row().key("git-skip").child(
            Button::new("Skip")
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .disabled(busy)
                .help(format!("Skip the current {} commit…", op.label()))
                .on_press(|s: &mut App, tx: &mut Tx| {
                    s.request_skip_git_operation(tx);
                })
                .build(k),
        ));
    }
    actions = actions
        .child(row().grow(1.0))
        .child(row().key("git-abort").child(
            Button::new("Abort")
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .disabled(busy)
                .help(format!("Abort the in-progress {}", op.label()))
                .on_press(|s: &mut App, _tx: &mut Tx| {
                    s.abort_git_operation();
                })
                .build(k),
        ));
    Some(
        col()
            .key("git-operation")
            .w_full()
            .gap(4.0)
            .px(6.0)
            .py(4.0)
            .radius(5.0)
            .fill(k.c.layer_02)
            .child(top)
            .child(actions),
    )
}

fn scm_tool_button(
    key: &str,
    label: &str,
    help: &str,
    k: &Kit,
    disabled: bool,
    on_press: impl Fn(&mut App, &mut Tx) + 'static,
) -> El {
    row().key(key).child(
        Button::new(label)
            .variant(ButtonVariant::Ghost)
            .control_size(ControlSize::Small)
            .disabled(disabled)
            .help(help)
            .on_press(on_press)
            .build(k),
    )
}

fn scm_section_header(
    title: &str,
    count: usize,
    action: Option<(&str, &str)>,
    k: &Kit,
    on_action: impl Fn(&mut App) + 'static,
) -> El {
    let mut row_el = row()
        .w_full()
        .h(28.0)
        .px(6.0)
        .gap(6.0)
        .items_center()
        .child(text(format!("{title}  {count}")).font(TextStyle::new(10.5, 650.0)).color(k.c.text_faint))
        .child(row().grow(1.0));
    if let Some((label, _key)) = action {
        row_el = row_el.child(
            Button::new(label)
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .on_press(on_action)
                .build(k),
        );
    }
    row_el
}

fn status_paint(status: char, k: &Kit) -> (&'static str, Color) {
    match status {
        'A' => ("A", k.c.success.fg),
        'U' => ("U", k.c.success.fg),
        'D' => ("D", k.c.danger.fg),
        'R' => ("R", k.c.text_accent),
        'C' => ("C", k.c.text_accent),
        '!' => ("!", k.c.danger.fg),
        _ => ("M", k.c.warning.fg),
    }
}

fn scm_row(entry: &ChangedEntry, staged: bool, index: usize, k: &Kit, selected: bool) -> El {
    let (letter, color) = status_paint(entry.status, k);
    let rel_click = entry.rel.clone();
    let rel_action = entry.rel.clone();
    let rel_discard = entry.rel.clone();
    let (action_label, action_key, shade) = if staged {
        ("−", format!("unstage-{index}"), k.c.text_muted)
    } else {
        ("+", format!("stage-{index}"), k.c.text_muted)
    };
    let discard_key = format!("discard-{}-{}", if staged { "staged" } else { "unstaged" }, entry.rel);
    let discard_help = if !staged && entry.status == 'U' {
        "Delete untracked file…"
    } else if staged {
        "Discard staged changes…"
    } else {
        "Discard unstaged changes…"
    };
    let counts = if entry.binary {
        "binary".to_string()
    } else {
        format!("+{} −{}", entry.added, entry.deleted)
    };
    row()
        .key(format!("scm-row-{}-{}", if staged { "staged" } else { "unstaged" }, entry.rel))
        .w_full()
        .h(28.0)
        .px(5.0)
        .gap(5.0)
        .items_center()
        .radius(5.0)
        .fill(if selected { k.c.layer_03 } else { Color::TRANSPARENT })
        .hover_fill(k.c.hover)
        .on_press(move |s: &mut App| s.open_change(&rel_click, staged))
        .child(text(letter).font(k.ty.mono).color(color).w(12.0))
        .child(
            row()
                .gap(4.0)
                .items_center()
                .min_w(0.0)
                .grow(1.0)
                .child(
                    text(file_name(&entry.rel))
                        .font(k.ty.ui)
                        .color(k.c.text_base)
                        .max_lines(1)
                        .truncate()
                        .grow(1.0)
                        .min_w(0.0),
                )
                .child(
                    text(dir_of(&entry.rel))
                        .font(k.ty.small)
                        .color(k.c.text_faint)
                        .max_lines(1)
                        .truncate()
                        .min_w(0.0),
                ),
        )
        .child(text(counts).font(k.ty.small).color(k.c.text_faint).max_lines(1))
        .child(
            row()
                .key(format!("discard-row-{index}"))
                .size(22.0, 22.0)
                .radius(5.0)
                .center()
                .hover_fill(k.c.layer_03)
                .help(discard_help)
                .on_press(move |s: &mut App, tx: &mut Tx| {
                    s.request_discard_file(&rel_discard, staged, tx)
                })
                .child(row().key(discard_key).child(
                    text("↩").font(TextStyle::new(13.0, 500.0)).color(k.c.text_faint),
                )),
        )
        .child(
            row()
                .key(action_key)
                .size(22.0, 22.0)
                .radius(5.0)
                .center()
                .hover_fill(k.c.layer_03)
                .on_press(move |s: &mut App| {
                    if staged {
                        s.unstage_file(&rel_action);
                    } else {
                        s.stage_file(&rel_action);
                    }
                })
                .child(text(action_label).font(TextStyle::new(14.0, 600.0)).color(shade)),
        )
}


fn conflict_action_button(
    key: String,
    label: &str,
    help: &str,
    blocked: bool,
    k: &Kit,
    on_press: impl Fn(&mut App, &mut Tx) + 'static,
) -> El {
    row().key(key).child(
        Button::new(label)
            .variant(ButtonVariant::Ghost)
            .control_size(ControlSize::Small)
            .disabled(blocked)
            .help(help)
            .on_press(on_press)
            .build(k),
    )
}

fn scm_conflict_row(entry: &ChangedEntry, index: usize, k: &Kit, blocked: bool) -> El {
    let rel_click = entry.rel.clone();
    let rel_ours = entry.rel.clone();
    let rel_theirs = entry.rel.clone();
    let rel_both = entry.rel.clone();
    col()
        .key(format!("scm-conflict-{}", entry.rel))
        .w_full()
        .gap(2.0)
        .px(4.0)
        .py(3.0)
        .radius(5.0)
        .child(
            row()
                .key(format!("scm-row-conflict-{}", entry.rel))
                .w_full()
                .h(24.0)
                .px(2.0)
                .gap(7.0)
                .items_center()
                .radius(4.0)
                .hover_fill(k.c.hover)
                .help("Open the conflicted file")
                .on_press(move |s: &mut App, _tx: &mut Tx| s.open_file(&rel_click))
                .child(text("!").font(k.ty.mono).color(k.c.danger.fg).w(12.0))
                .child(
                    text(file_name(&entry.rel))
                        .font(k.ty.ui)
                        .color(k.c.text_base)
                        .max_lines(1)
                        .truncate()
                        .grow(1.0)
                        .min_w(0.0),
                )
                .child(
                    text(dir_of(&entry.rel))
                        .font(k.ty.small)
                        .color(k.c.text_faint)
                        .max_lines(1)
                        .truncate()
                        .min_w(0.0),
                )
                .child(text("conflict").font(k.ty.small).color(k.c.danger.fg)),
        )
        .child(
            row()
                .key(format!("scm-conflict-actions-{index}"))
                .w_full()
                .h(24.0)
                .pl(18.0)
                .gap(4.0)
                .items_center()
                .child(conflict_action_button(
                    format!("conflict-ours-{index}"),
                    "Ours",
                    "Accept our version and stage the file",
                    blocked,
                    k,
                    move |s: &mut App, _tx: &mut Tx| {
                        let _ = s.resolve_conflict(&rel_ours, ConflictChoice::Ours);
                    },
                ))
                .child(conflict_action_button(
                    format!("conflict-theirs-{index}"),
                    "Theirs",
                    "Accept their version and stage the file",
                    blocked,
                    k,
                    move |s: &mut App, _tx: &mut Tx| {
                        let _ = s.resolve_conflict(&rel_theirs, ConflictChoice::Theirs);
                    },
                ))
                .child(conflict_action_button(
                    format!("conflict-both-{index}"),
                    "Both",
                    "Keep our lines followed by their lines and stage the file",
                    blocked,
                    k,
                    move |s: &mut App, _tx: &mut Tx| {
                        let _ = s.resolve_conflict(&rel_both, ConflictChoice::Both);
                    },
                )),
        )
}

fn node_label(n: &FileNode<()>) -> &str {
    n.label()
}

fn main_pane(s: &App, k: &Kit, dark: bool, win_h: f32) -> El {
    let pane = col().key("main").grow(1.0).min_w(0.0).min_h(0.0).h_full().fill(k.c.bg_base);
    if let Some(compare) = &s.file_compare {
        return pane
            .child(file_compare_header(compare, k))
            .child(file_compare_body(s, k));
    }
    if s.show_history {
        let body = match s.git_pane_tab {
            GitPaneTab::History => history_body(s, k),
            GitPaneTab::Blame => blame_body(s, k),
        };
        return pane.child(history_header(s, k)).child(body);
    }
    if s.show_changes {
        return pane.child(changes_header(s, k)).child(changes_body(s, k));
    }
    if s.right.is_some() {
        let ratio = s.split_ratio.clamp(crate::app::SPLIT_MIN, crate::app::SPLIT_MAX);
        pane.child(
            row()
                .key("split-groups")
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .min_w(0.0)
                .child(editor_group_pane(s, GroupId::Left, k, dark, win_h, ratio))
                .child(split_grip(k))
                .child(editor_group_pane(s, GroupId::Right, k, dark, win_h, 1.0 - ratio)),
        )
    } else {
        pane.child(editor_group_pane(s, GroupId::Left, k, dark, win_h, 1.0))
    }
}

/// Draggable divider between the two editor groups; double-click resets to an even split.
fn split_grip(k: &Kit) -> El {
    row()
        .key("split-grip")
        .w(7.0)
        .h_full()
        .items_center()
        .justify_center()
        .cursor(Cursor::ResizeEw)
        .hover_fill(k.c.layer_03)
        .on_drag(|s: &mut App, d: &mut Drag, _tx: &mut Tx| match d.phase {
            Phase::Down if d.clicks >= 2 => s.reset_split_ratio(),
            Phase::Down => s.split_drag_begin(),
            Phase::Move => s.split_drag_to(d.dx),
            Phase::Up => {}
        })
        .child(el().w(1.0).h_full().fill(k.c.border_weak))
}

fn editor_group_pane(s: &App, g: GroupId, k: &Kit, dark: bool, win_h: f32, grow: f32) -> El {
    let pane = col()
        .key(format!("editor-group{}", g.suffix()))
        .grow(grow)
        .min_w(0.0)
        .min_h(0.0)
        .h_full()
        .on_focus_within_change(move |s: &mut App, focused, _tx: &mut Tx| {
            if focused {
                s.editor_focused(g);
            }
        });
    let Some(tab) = s.active_tab_in(g) else {
        return if g == GroupId::Left {
            pane.child(welcome(s, k))
        } else {
            pane
        };
    };
    let mut pane = pane.child(tab_header(s, g, tab, k));
    let find_h = if g == s.active_group {
        if let Some(find) = &s.find {
            pane = pane.child(find_bar(find, k));
            find_bar_height(find)
        } else {
            0.0
        }
    } else {
        0.0
    };
    let conflict_h = if s.conflicts.iter().any(|e| e.rel == tab.rel) {
        pane = pane.child(conflict_bar(s, tab, k));
        34.0
    } else {
        0.0
    };
    // 44 px top bar + 40 px tab header + 24 px status bar + find bar + conflict bar.
    let editor_h = (win_h - 108.0 - find_h - conflict_h).max(120.0);
    pane.child(tab_body(s, g, tab, k, dark, editor_h))
}

/// Conflict resolution bar shown under the tab header while a conflicted file is open.
fn conflict_bar(s: &App, tab: &Tab, k: &Kit) -> El {
    let rel = tab.rel.clone();
    let parsed = parse_conflict_blocks(&tab.edit.text);
    let (blocks, parse_error) = match parsed {
        Ok(blocks) => (blocks.len(), None),
        Err(e) => (0, Some(e)),
    };
    let dirty = tab.dirty();
    let blocked = dirty || s.git_busy.is_some() || parse_error.is_some();
    let prefix = match s.git_operation {
        GitOperation::Rebase => "Rebase conflict",
        GitOperation::CherryPick => "Cherry-pick conflict",
        GitOperation::Revert => "Revert conflict",
        _ => "Merge conflict",
    };
    let mut summary = if let Some(err) = &parse_error {
        format!("{prefix} — malformed markers: {err}")
    } else if blocks == 0 {
        format!("{prefix} — no markers (Ours/Theirs use Git stages)")
    } else {
        format!("{prefix} · {blocks} block{}", if blocks == 1 { "" } else { "s" })
    };
    if dirty {
        summary.push_str(" · save or discard edits before resolving");
    }
    let button = |key: &str, label: &str, help: &str, choice: ConflictChoice, rel: String, disabled: bool| {
        row().key(key).child(
            Button::new(label)
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .disabled(disabled)
                .help(help)
                .on_press(move |s: &mut App, _tx: &mut Tx| {
                    let _ = s.resolve_conflict(&rel, choice);
                })
                .build(k),
        )
    };
    row()
        .key("conflict-bar")
        .w_full()
        .h(34.0)
        .px(12.0)
        .gap(8.0)
        .items_center()
        .fill(k.c.layer_02)
        .child(el().w(3.0).h(18.0).radius(1.5).fill(k.c.danger.fg))
        .child(
            text(summary)
                .font(k.ty.small)
                .color(if parse_error.is_some() { k.c.danger.fg } else { k.c.text_base })
                .max_lines(1)
                .grow(1.0),
        )
        .child(button(
            "conflict-bar-ours",
            "Ours",
            "Accept our version and stage the file",
            ConflictChoice::Ours,
            rel.clone(),
            blocked,
        ))
        .child(button(
            "conflict-bar-theirs",
            "Theirs",
            "Accept their version and stage the file",
            ConflictChoice::Theirs,
            rel.clone(),
            blocked,
        ))
        .child(button(
            "conflict-bar-both",
            "Both",
            "Keep our lines followed by their lines and stage the file",
            ConflictChoice::Both,
            rel,
            blocked,
        ))
}

fn keyed_button(
    key: &str,
    label: &str,
    k: &Kit,
    on_press: impl Fn(&mut App, &mut Tx) + 'static,
) -> El {
    row().key(key).child(
        Button::new(label)
            .variant(ButtonVariant::Ghost)
            .control_size(ControlSize::Small)
            .on_press(on_press)
            .build(k),
    )
}

fn find_bar_height(find: &FindState) -> f32 {
    if find.show_replace { 72.0 } else { 38.0 }
}

fn find_bar(find: &FindState, k: &Kit) -> El {
    let mut input_builder = TextInput::new(&find.query)
        .placeholder("Find in file…")
        .label("Find in file")
        .width(Some(240.0))
        .on_edit(|s: &mut App| -> &mut rune::TextEdit { &mut s.find.as_mut().expect("find open").query })
        .on_change(|s: &mut App, tx: &mut Tx| s.update_find(tx))
        .on_key_preview(|s: &mut App, ev: &KeyEvent, tx: &mut Tx| match &ev.key {
            Key::Escape => {
                s.close_find(tx);
                true
            }
            Key::Enter => {
                s.find_step(!ev.mods.shift, tx);
                true
            }
            _ => false,
        });
    if !find.query.text.is_empty() {
        input_builder = input_builder
            .clear_button()
            .clear_button_label("Clear find query")
            .on_action(|s: &mut App, tx: &mut Tx| {
                if let Some(find) = &mut s.find {
                    find.query.clear();
                }
                s.update_find(tx);
                tx.focus_when_shown("find-input", true);
            });
    }
    let input = input_builder.build(k);
    let count = if let Some(err) = &find.error {
        format!("Invalid regex: {err}")
    } else if find.query.text.is_empty() {
        String::new()
    } else if find.matches.is_empty() {
        "No matches".to_string()
    } else {
        format!("{} of {}", find.index + 1, find.matches.len())
    };
    let toggle_btn = |key: &'static str, label: &'static str, active: bool, help: &'static str, k: &Kit| {
        row().key(key).child(
            Button::new(label)
                .variant(if active { ButtonVariant::Contrast } else { ButtonVariant::Ghost })
                .control_size(ControlSize::Small)
                .pressed(active)
                .help(help)
                .on_press(move |s: &mut App, tx: &mut Tx| {
                    if key == "find-case" {
                        s.toggle_find_case(tx);
                    } else if key == "find-regex" {
                        s.toggle_find_regex(tx);
                    } else {
                        s.toggle_find_whole_word(tx);
                    }
                    tx.focus_when_shown("find-input", true);
                })
                .build(k),
        )
    };
    let top = row()
        .w_full()
        .h(38.0)
        .gap(8.0)
        .items_center()
        .child(el().key("find-input").child(input))
        .child(
            text(count)
                .font(k.ty.small)
                .color(if find.error.is_some() { k.c.danger.fg } else { k.c.text_muted })
                .max_lines(1),
        )
        .child(toggle_btn("find-case", "Aa", find.match_case, "Match case", k))
        .child(toggle_btn("find-word", "Word", find.whole_word, "Match whole word", k))
        .child(toggle_btn("find-regex", ".*", find.regex, "Use regular expression", k))
        .child(row().grow(1.0))
        .child(keyed_button("find-prev", "↑", k, |s, tx| {
            s.find_step(false, tx);
            tx.focus_when_shown("find-input", true);
        }))
        .child(keyed_button("find-next", "↓", k, |s, tx| {
            s.find_step(true, tx);
            tx.focus_when_shown("find-input", true);
        }))
        .child(
            row().key("find-toggle-replace").child(
                Button::new(if find.show_replace { "Hide replace" } else { "Replace" })
                    .variant(ButtonVariant::Ghost)
                    .control_size(ControlSize::Small)
                    .help("Show / hide replace")
                    .on_press(|s: &mut App, tx: &mut Tx| {
                        let show = s.find.as_ref().is_some_and(|f| !f.show_replace);
                        s.set_find_replace_shown(show, tx);
                        if !show {
                            tx.focus_when_shown("find-input", true);
                        }
                    })
                    .build(k),
            ),
        )
        .child(keyed_button("find-close", "×", k, |s, tx| s.close_find(tx)));
    let mut bar = col().key("find-bar").w_full().fill(k.c.layer_01).gap(0.0).child(top.px(14.0));
    if find.show_replace {
        let mut replace_builder = TextInput::new(&find.replace)
            .placeholder("Replace…")
            .label("Replace with")
            .width(Some(240.0))
            .on_edit(|s: &mut App| -> &mut rune::TextEdit {
                &mut s.find.as_mut().expect("find open").replace
            })
            .on_key_preview(|s: &mut App, ev: &KeyEvent, tx: &mut Tx| match &ev.key {
                Key::Escape => {
                    s.close_find(tx);
                    true
                }
                Key::Enter => {
                    s.replace_current(tx);
                    true
                }
                _ => false,
            });
        if !find.replace.text.is_empty() {
            replace_builder = replace_builder
                .clear_button()
                .clear_button_label("Clear replace field")
                .on_action(|s: &mut App, tx: &mut Tx| {
                    if let Some(find) = &mut s.find {
                        find.replace.clear();
                    }
                    tx.focus_when_shown("replace-input", true);
                });
        }
        let replace_input = replace_builder.build(k);
        let row_el = row()
            .w_full()
            .h(34.0)
            .px(14.0)
            .gap(8.0)
            .items_center()
            .child(el().key("replace-input").child(replace_input))
            .child(row().grow(1.0))
            .child(keyed_button("replace-one", "Replace", k, |s, tx| {
                s.replace_current(tx);
            }))
            .child(keyed_button("replace-all", "Replace all", k, |s, tx| {
                s.replace_all(tx);
            }));
        bar = bar.child(row_el);
    }
    bar
}

fn welcome(s: &App, k: &Kit) -> El {
    let mut hints = col().gap(10.0).items_center();
    let hint_w = if cfg!(target_os = "macos") { 76.0 } else { 118.0 };
    for (keys, what) in [
        ("⌘P", "Jump to any file"),
        ("⌘⇧P", "Run a command"),
        ("⌘⇧G", "Inspect working-tree changes"),
        ("⌘S", "Save the current file"),
    ] {
        hints = hints.child(
            row()
                .gap(10.0)
                .items_center()
                .child(
                    row()
                        .w(hint_w)
                        .h(24.0)
                        .radius(5.0)
                        .center()
                        .fill(k.c.layer_02)
                        .border(1.0, k.c.border_weak)
                        .child(text(key_label(keys)).font(k.ty.mono).color(k.c.text_base).max_lines(1)),
                )
                .child(text(what).font(k.ty.ui).color(k.c.text_muted)),
        );
    }
    let mut welcome_col = col()
        .key("welcome")
        .w_full()
        .grow(1.0)
        .center()
        .gap(18.0)
        .child(text("tinta").font(TextStyle::new(30.0, 650.0)).color(k.c.text_base))
        .child(
            text(format!(
                "{} is open. Pick a file from the tree or jump with {}.",
                s.project_name,
                key_label("⌘P")
            ))
                .font(k.ty.ui)
                .color(k.c.text_muted),
        )
        .child(hints);
    if !s.recent_files.is_empty() || !s.recent_folders.is_empty() {
        let mut recent = col().key("welcome-recent").w(520.0).max_w_full().gap(2.0);
        recent = recent.child(
            row()
                .gap(6.0)
                .items_center()
                .px(8.0)
                .pb(2.0)
                .child(icon(&rune_kit::glyphs::CLOCK, 12.0).color(k.c.text_faint))
                .child(text("Recent").font(k.ty.small).color(k.c.text_faint)),
        );
        for (i, path) in s.recent_files.iter().take(4).enumerate() {
            let path_c = path.clone();
            recent = recent.child(
                row()
                    .key(format!("welcome-recent-file-{i}"))
                    .w_full()
                    .h(28.0)
                    .px(8.0)
                    .gap(8.0)
                    .items_center()
                    .radius(6.0)
                    .hover_fill(k.c.hover)
                    .on_press(move |s: &mut App, tx: &mut Tx| s.open_recent_file(&path_c, tx))
                    .child(icon(file_icon(path), 13.0).color(k.c.text_muted))
                    .child(
                        text(
                            std::path::Path::new(path)
                                .file_name()
                                .and_then(|n| n.to_str())
                                .unwrap_or(path),
                        )
                        .font(k.ty.ui)
                        .color(k.c.text_base)
                        .max_lines(1)
                        .truncate()
                        .grow(1.0)
                        .min_w(0.0),
                    )
                    .child(
                        text(recent_row_display(path, false).1)
                            .font(k.ty.small)
                            .color(k.c.text_faint)
                            .max_lines(1)
                            .truncate()
                            .max_w(220.0),
                    ),
            );
        }
        for (i, path) in s.recent_folders.iter().take(4).enumerate() {
            let path_c = path.clone();
            recent = recent.child(
                row()
                    .key(format!("welcome-recent-folder-{i}"))
                    .w_full()
                    .h(28.0)
                    .px(8.0)
                    .gap(8.0)
                    .items_center()
                    .radius(6.0)
                    .hover_fill(k.c.hover)
                    .on_press(move |s: &mut App, _tx: &mut Tx| s.open_recent_folder(&path_c))
                    .child(icon(&rune_kit::glyphs::FOLDER, 13.0).color(k.c.text_muted))
                    .child(
                        text(recent_row_display(path, true).0)
                            .font(k.ty.ui)
                            .color(k.c.text_base)
                            .max_lines(1)
                            .truncate()
                            .grow(1.0)
                            .min_w(0.0),
                    )
                    .child(
                        text(recent_row_display(path, true).1)
                            .font(k.ty.small)
                            .color(k.c.text_faint)
                            .max_lines(1)
                            .truncate()
                            .max_w(220.0),
                    ),
            );
        }
        welcome_col = welcome_col.child(recent);
    }
    welcome_col
}

fn tab_header(s: &App, g: GroupId, tab: &Tab, k: &Kit) -> El {
    let dirty = tab.dirty();
    let mut left = row().gap(8.0).items_center().grow(1.0).min_w(0.0).child(
        text(tab.rel.clone())
            .font(k.ty.ui_medium)
            .color(k.c.text_base)
            .max_lines(1),
    );
    if tab.disk_conflict {
        left = left.child(
            row()
                .gap(4.0)
                .items_center()
                .child(el().size(6.0, 6.0).radius(3.0).fill(k.c.warning.fg))
                .child(text("changed on disk").font(k.ty.small).color(k.c.warning.fg)),
        );
    } else if dirty {
        left = left.child(
            row()
                .gap(4.0)
                .items_center()
                .child(el().size(6.0, 6.0).radius(3.0).fill(k.c.text_accent))
                .child(text("unsaved").font(k.ty.small).color(k.c.text_accent)),
        );
    }
    let mut bar = row()
        .key(format!("tab-header{}", g.suffix()))
        .w_full()
        .h(40.0)
        .px(14.0)
        .gap(10.0)
        .items_center()
        .fill(k.c.bg_base)
        .child(left);
    if matches!(tab.kind, DocKind::Markdown | DocKind::Mermaid | DocKind::Svg) {
        let labels: &[&str] = if tab.kind == DocKind::Mermaid {
            &["Source", "Split", "Diagram"]
        } else {
            &["Source", "Split", "Preview"]
        };
        if tab.kind == DocKind::Markdown && tab.view == ViewMode::Split {
            let sync = s.scroll_sync;
            bar = bar.child(
                row().key(format!("sync-scroll-toggle{}", g.suffix())).child(
                    Button::new(if sync { "Sync ✓" } else { "Sync" })
                        .variant(if sync { ButtonVariant::Contrast } else { ButtonVariant::Ghost })
                        .control_size(ControlSize::Small)
                        .pressed(sync)
                        .help("Keep source and preview scrolled together")
                        .on_press(|s: &mut App| s.toggle_scroll_sync())
                        .build(k),
                ),
            );
        }
        bar = bar.child(
            SegmentedControl::new(labels, Some(view_index(tab.view)))
                .width(Some(232.0))
                .on_pick(move |s: &mut App, i, _tx: &mut Tx| {
                    s.set_view_for_group(g, view_from_index(i));
                })
                .build(k),
        );
    }
    bar
}

fn tab_body(s: &App, g: GroupId, tab: &Tab, k: &Kit, dark: bool, editor_h: f32) -> El {
    let scale = s.font_scale();
    let wrap = s.word_wrap;
    let highlights: Vec<rune::TextHighlight> = if g == s.active_group {
        match &s.find {
            Some(f) if !f.matches.is_empty() => f
                .matches
                .iter()
                .enumerate()
                .map(|(i, &(a, b))| {
                    let alpha = if i == f.index { 0.72 } else { 0.3 };
                    rune::TextHighlight::new(a..b, k.c.warning.fg.alpha(alpha))
                })
                .collect(),
            _ => Vec::new(),
        }
    } else {
        Vec::new()
    };
    let folds = s.folds.get(&tab.rel).cloned().unwrap_or_default();
    let diags: &[Diagnostic] = s.diagnostics.get(&tab.rel).map(Vec::as_slice).unwrap_or(&[]);
    let coverage = coverage_visuals(s, tab, k);
    match tab.kind {
        DocKind::Markdown => match tab.view {
            ViewMode::Source => editor_pane(g, tab, k, editor_h, s.font_size, wrap, s.indent_width, s.use_tabs, &folds, highlights, diags, s.minimap_ui(g), coverage),
            ViewMode::Split => split_panes(
                g,
                editor_pane(g, tab, k, editor_h, s.font_size, wrap, s.indent_width, s.use_tabs, &folds, highlights, diags, s.minimap_ui(g), coverage),
                markdown_preview(s, g, tab, k, true, scale),
                k,
            ),
            ViewMode::Preview => markdown_preview(s, g, tab, k, false, scale),
        },
        DocKind::Mermaid => match tab.view {
            ViewMode::Source => editor_pane(g, tab, k, editor_h, s.font_size, wrap, s.indent_width, s.use_tabs, &folds, highlights, diags, s.minimap_ui(g), coverage),
            ViewMode::Split => split_panes(
                g,
                editor_pane(g, tab, k, editor_h, s.font_size, wrap, s.indent_width, s.use_tabs, &folds, highlights, diags, s.minimap_ui(g), coverage),
                diagram_pane(s, g, tab, k, dark),
                k,
            ),
            ViewMode::Preview => diagram_pane(s, g, tab, k, dark),
        },
        DocKind::Svg => match tab.view {
            ViewMode::Source => editor_pane(g, tab, k, editor_h, s.font_size, wrap, s.indent_width, s.use_tabs, &folds, highlights, diags, s.minimap_ui(g), coverage),
            ViewMode::Split => split_panes(
                g,
                editor_pane(g, tab, k, editor_h, s.font_size, wrap, s.indent_width, s.use_tabs, &folds, highlights, diags, s.minimap_ui(g), coverage),
                image_pane(s, g, tab, k, editor_h),
                k,
            ),
            ViewMode::Preview => image_pane(s, g, tab, k, editor_h),
        },
        DocKind::Image => image_pane(s, g, tab, k, editor_h),
        DocKind::Code | DocKind::Text => {
            editor_pane(g, tab, k, editor_h, s.font_size, wrap, s.indent_width, s.use_tabs, &folds, highlights, diags, s.minimap_ui(g), coverage)
        }
    }
}

fn image_pane(s: &App, g: GroupId, tab: &Tab, k: &Kit, editor_h: f32) -> El {
    let key = image_pane_key(g);
    let group_w = if s.right.is_some() {
        let total = (s.split_width.get() - 7.0).max(1.0);
        let ratio = s.split_ratio.clamp(crate::app::SPLIT_MIN, crate::app::SPLIT_MAX);
        total * if g == GroupId::Left { ratio } else { 1.0 - ratio }
    } else {
        s.split_width.get()
    };
    let pane_w = if tab.kind == DocKind::Svg && tab.view == ViewMode::Split {
        ((group_w - 1.0).max(1.0)) * 0.5
    } else {
        group_w
    };
    let stored = s.image_viewport(g);
    let viewport = if stored[0] > 0.5 && stored[1] > 0.5 {
        stored
    } else {
        let fallback = [pane_w.max(1.0), editor_h.max(1.0)];
        s.image_viewports[g.index()].set(fallback);
        fallback
    };
    let mut pane = el()
        .key(key)
        .role("group")
        .label(format!("Image viewer: {}", tab.rel))
        .w_full()
        .h_full()
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .clip_soft(0.0)
        .fill(k.c.layer_01)
        .focusable(true)
        .on_layout(move |s: &mut App, rect: [f32; 4]| {
            s.image_set_viewport_in(g, [rect[2], rect[3]]);
        })
        .on_drag(move |s: &mut App, d: &mut Drag, tx: &mut Tx| {
            let idx = s.group_active(g);
            match d.phase {
                Phase::Down => {
                    tx.focus(key, false);
                    if d.clicks >= 2 {
                        s.image_toggle_zoom_in(g, idx);
                    } else {
                        s.image_begin_drag_in(g, idx);
                    }
                }
                Phase::Move => {
                    s.image_drag_in(g, idx, [d.dx, d.dy]);
                }
                Phase::Up => s.image_end_drag_in(g, idx),
            }
        })
        .on_wheel(move |s: &mut App, ev, _tx: &mut Tx| {
            let idx = s.group_active(g);
            let pinch = (ev.mods.cmd || ev.mods.ctrl) && !ev.mods.alt;
            if pinch {
                let factor = (-ev.dy.clamp(-30.0, 30.0) / 100.0).exp();
                s.image_zoom_at_in(g, idx, factor, Some([ev.x, ev.y]));
            } else {
                s.image_pan_in(g, idx, [ev.dx, ev.dy]);
            }
            true
        })
        .on_magnify(move |s: &mut App, ev, _tx: &mut Tx| {
            let idx = s.group_active(g);
            let factor = (1.0 + ev.delta).clamp(0.2, 5.0);
            s.image_zoom_at_in(g, idx, factor, Some([ev.x, ev.y]));
            true
        });
    let preflight_error = s.image_preflight_error(tab);
    let image = if preflight_error.is_some() {
        None
    } else {
        s.image_handle_for(tab)
    };
    if image.is_none() {
        let message = preflight_error.unwrap_or_else(|| "Image preview unavailable".to_string());
        return pane.child(
            col()
                .key("image-error")
                .w_full()
                .h_full()
                .center()
                .padding(24.0)
                .gap(6.0)
                .child(
                    text("Could not display image")
                        .font(k.ty.ui_medium)
                        .color(k.c.danger.fg),
                )
                .child(
                    text(message)
                        .font(k.ty.small)
                        .color(k.c.text_muted)
                        .wrap()
                        .max_w(520.0),
                ),
        );
    }
    let image = image.expect("checked above");
    if let Some(err) = image.error() {
        return pane.child(
            col()
                .key("image-error")
                .w_full()
                .h_full()
                .center()
                .padding(24.0)
                .gap(6.0)
                .child(
                    text("Could not display image")
                        .font(k.ty.ui_medium)
                        .color(k.c.danger.fg),
                )
                .child(
                    text(err.0.clone())
                        .font(k.ty.small)
                        .color(k.c.text_muted)
                        .wrap()
                        .max_w(520.0),
                ),
        );
    }
    let natural = image
        .intrinsic_size()
        .or_else(|| image.size().map(|s| [s[0] as f32, s[1] as f32]));
    let Some(natural) = natural else {
        return pane.child(
            col()
                .key("image-loading")
                .w_full()
                .h_full()
                .center()
                .child(text("Decoding image…").font(k.ty.ui).color(k.c.text_muted)),
        );
    };
    let resolved = tab
        .image_view
        .resolve(natural, viewport, crate::image_view::FIT_PADDING);
    pane = pane.cursor(if resolved.zoomed {
        if tab.image_view.dragging { Cursor::Grabbing } else { Cursor::Grab }
    } else {
        Cursor::Default
    });
    let content = el()
        .key(format!("image-content{}", g.suffix()))
        .role("image")
        .label(format!("{} image", file_name(&tab.rel)))
        .absolute(resolved.origin[0], resolved.origin[1])
        .size(resolved.size[0].max(1.0), resolved.size[1].max(1.0))
        .pixels(image.pixels());
    pane.child(content)
}

fn split_panes(g: GroupId, left: El, right: El, k: &Kit) -> El {
    row()
        .key(format!("split{}", g.suffix()))
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .min_w(0.0)
        .child(left)
        .child(el().w(1.0).h_full().fill(k.c.border_weak))
        .child(right)
}

fn editor_style(k: &Kit, font_size: f32) -> rune::TextStyle {
    let line_height = (font_size * 1.55).round();
    rune::TextStyle { size: font_size, line_height, ..k.ty.mono }
}

struct CoverageVisuals {
    line_fills: Vec<rune::LineFill>,
    gutter_fills: Vec<GutterLineFill>,
    markers: Vec<GutterMarker>,
}

fn coverage_line_color(state: LineState, k: &Kit) -> Color {
    match state {
        LineState::Covered => k.c.success.fg,
        LineState::Partial => k.c.warning.fg,
        LineState::Uncovered => k.c.danger.fg,
    }
}

fn push_coverage_group(
    line_fills: &mut Vec<rune::LineFill>,
    gutter_fills: &mut Vec<GutterLineFill>,
    starts: &[usize],
    text_len: usize,
    start_line: usize,
    end_line: usize,
    state: LineState,
    stale: bool,
    dark: bool,
    k: &Kit,
) {
    let color = coverage_line_color(state, k);
    let fade = if stale { 0.4 } else { 1.0 };
    let base_alpha = match state {
        LineState::Covered => {
            if dark {
                0.065
            } else {
                0.08
            }
        }
        LineState::Partial | LineState::Uncovered => {
            if dark {
                0.095
            } else {
                0.11
            }
        }
    };
    let bg = color.alpha(base_alpha * fade);
    let bar = color.alpha(0.92 * if stale { 0.55 } else { 1.0 });
    let start = starts.get(start_line).copied().unwrap_or(text_len).min(text_len);
    let end = starts
        .get(end_line + 1)
        .copied()
        .unwrap_or(text_len)
        .min(text_len);
    if end > start {
        line_fills.push(rune::LineFill::new(start, end).bg(bg).radius(0.0));
    }
    gutter_fills.push(GutterLineFill::new(start_line, end_line).left_bar(3.0, bar));
}

fn coverage_visuals(s: &App, tab: &Tab, k: &Kit) -> Option<CoverageVisuals> {
    if !s.coverage_visible {
        return None;
    }
    let file = s.coverage_file(&tab.rel)?;
    if file.lines.is_empty() {
        return None;
    }
    let starts = rune_kit::code_editor::source_line_starts(&tab.edit.text);
    if starts.is_empty() {
        return None;
    }
    let text_len = tab.edit.text.len();
    let stale = s.coverage_is_stale(&tab.rel);
    let dark = k.dark;
    let mut line_fills = Vec::new();
    let mut gutter_fills = Vec::new();
    let mut markers = Vec::new();
    let mut group: Option<(usize, usize, LineState)> = None;
    for (&line0, line) in &file.lines {
        if line0 >= starts.len() {
            continue;
        }
        let state = line.state();
        let mut detail = line.detail(line0);
        if stale {
            detail.push_str(" · stale");
        }
        let color = coverage_line_color(state, k).alpha(if stale { 0.55 } else { 1.0 });
        let glyph = match state {
            LineState::Covered => &rune_kit::glyphs::CIRCLE_CHECK,
            LineState::Partial => &rune_kit::glyphs::WARNING,
            LineState::Uncovered => &rune_kit::glyphs::CIRCLE_X,
        };
        markers.push(
            GutterMarker::new(format!("coverage-{line0}"), line0, glyph)
                .color(color)
                .label(detail.clone())
                .help(detail)
                .priority(10),
        );
        match group {
            Some((start_line, end_line, prev_state))
                if prev_state == state && line0 == end_line.saturating_add(1) =>
            {
                group = Some((start_line, line0, prev_state));
            }
            Some((start_line, end_line, prev_state)) => {
                push_coverage_group(
                    &mut line_fills, &mut gutter_fills, &starts, text_len, start_line, end_line, prev_state, stale, dark, k,
                );
                group = Some((line0, line0, state));
            }
            None => group = Some((line0, line0, state)),
        }
    }
    if let Some((start_line, end_line, state)) = group {
        push_coverage_group(
            &mut line_fills, &mut gutter_fills, &starts, text_len, start_line, end_line, state, stale, dark, k,
        );
    }
    Some(CoverageVisuals { line_fills, gutter_fills, markers })
}

fn editor_pane(
    g: GroupId,
    tab: &Tab,
    k: &Kit,
    height: f32,
    font_size: f32,
    wrap: bool,
    indent_width: u32,
    use_tabs: bool,
    folds: &[FoldRange],
    highlights: Vec<rune::TextHighlight>,
    diags: &[Diagnostic],
    minimap: Option<(&Live<[f32; 2]>, &Cell<MinimapMetrics>)>,
    coverage: Option<CoverageVisuals>,
) -> El {
    let lang = match tab.kind {
        DocKind::Markdown => Some("markdown".to_string()),
        DocKind::Mermaid | DocKind::Image => None,
        DocKind::Svg => Some("xml".to_string()),
        _ => language_for(&tab.rel).map(str::to_string),
    };
    let decorations = diagnostic_decorations(diags, &tab.edit.text, k);
    // A concrete height lets CodeEditor own its vertical scroll viewport (with scroll bars); the
    // height follows the window, so resizing the window keeps the editor scrollable.
    let editor = CodeEditor::new(&tab.edit)
        .key(g.editor_key())
        .label(format!("Editor: {}", tab.rel))
        .language_opt(lang)
        .style(editor_style(k, font_size))
        .height(height)
        .scroll_bar(true)
        .caret_blink(false)
        .layout_handle(&tab.layout)
        .wrap(wrap)
        .wrap_anywhere(wrap)
        .plain()
        .tab_width(indent_width.max(1) as usize)
        .use_tabs(use_tabs)
        .auto_indent(true)
        .auto_close_pairs(true)
        .handle_enter(true)
        .line_home_end(true)
        .reveal_caret_on_focus(true)
        .highlight_active_line(true)
        .highlight_matching_brackets(true)
        .text_highlights(highlights)
        .text_decorations(decorations);
    let editor = if let Some(coverage) = coverage {
        editor
            .line_fills(coverage.line_fills)
            .gutter_line_fills(coverage.gutter_fills)
            .markers(coverage.markers)
    } else {
        editor
    };
    let editor = editor
        .folds(folds)
        .on_fold_toggle(move |s: &mut App, start_line, _tx: &mut Tx| {
            s.toggle_fold_in(g, start_line)
        })
        .on_edit(move |s: &mut App| -> &mut rune::TextEdit {
            let idx = s.group_active(g);
            &mut s.tab_mut_in(g, idx).expect("editor tab").edit
        })
        .on_change(move |s: &mut App, tx: &mut Tx| {
            if g == s.active_group {
                s.sync_find_after_edit();
                s.refresh_completion();
            }
            s.mark_coverage_stale_for_group(g);
            s.note_edit(tx);
            s.sync_folds_in(g);
            s.lsp_document_changed(g);
            if g == s.active_group {
                s.schedule_auto_completion(tx);
            }
        })
        .on_input_press(move |s: &mut App, _press: &InputPress, _tx: &mut Tx| {
            s.editor_pointer_pressed();
            false
        })
        .on_focus_change(move |s: &mut App, focused, _tx: &mut Tx| {
            if s.active_group == g {
                s.editor_field_focused = focused;
            }
            if !focused {
                if s.completion.as_ref().is_some_and(|c| c.group == g) {
                    s.dismiss_completion();
                }
                s.cancel_pending_quickfix();
                s.cancel_auto_completion();
                s.clear_signature();
            }
        })
        .on_key(move |s: &mut App, ev: &KeyEvent, tx: &mut Tx| {
            if s.active_group != g {
                s.focus_group(g);
            }
            if matches!(ev.key, Key::Escape) && s.hover.is_some() {
                s.dismiss_hover();
                return true;
            }
            if s.completion.as_ref().is_some_and(|c| c.group == g) {
                let plain = ev.mods.is_empty();
                match &ev.key {
                    Key::Up => {
                        s.move_completion(-1);
                        return true;
                    }
                    Key::Down => {
                        s.move_completion(1);
                        return true;
                    }
                    Key::Enter | Key::Tab if plain => {
                        if s.accept_completion() {
                            s.note_edit(tx);
                            return true;
                        }
                    }
                    Key::Escape => {
                        s.dismiss_completion();
                        return true;
                    }
                    Key::Backspace | Key::Delete | Key::Text(_) => {}
                    _ => s.dismiss_completion(),
                }
            }
            if ev.is_command('o') && ev.mods.shift && !ev.mods.alt {
                if s.active_group != g {
                    s.focus_group(g);
                }
                s.open_symbol_palette(tx);
                return true;
            }
            if crate::app::is_ctrl_space(ev) {
                if s.active_group != g {
                    s.focus_group(g);
                }
                s.open_completion(tx);
                return true;
            }
            if matches!(ev.key, Key::Function(2)) && !ev.mods.cmd && !ev.mods.alt {
                if s.active_group != g {
                    s.focus_group(g);
                }
                s.open_rename_symbol_prompt(tx);
                return true;
            }
            if ev.is_command('d') && !ev.mods.shift && !ev.mods.alt {
                s.add_next_occurrence();
                return true;
            }
            if ev.is_command('/') && !ev.mods.alt && !ev.mods.shift {
                s.toggle_line_comment(tx);
                return true;
            }
            if ev.is_command('k') && ev.mods.shift && !ev.mods.alt {
                s.delete_line(tx);
                return true;
            }
            if ev.mods.alt && !ev.mods.cmd {
                match ev.key {
                    Key::Up => {
                        if ev.mods.shift {
                            s.copy_line_up(tx);
                        } else {
                            s.move_line_up(tx);
                        }
                        return true;
                    }
                    Key::Down => {
                        if ev.mods.shift {
                            s.copy_line_down(tx);
                        } else {
                            s.move_line_down(tx);
                        }
                        return true;
                    }
                    _ => {}
                }
            }
            if ev.mods.cmd && ev.mods.alt && !ev.mods.shift {
                match ev.key {
                    Key::Up => {
                        s.add_caret_above();
                        return true;
                    }
                    Key::Down => {
                        s.add_caret_below();
                        return true;
                    }
                    _ => {}
                }
            }
            if matches!(ev.key, Key::Escape) {
                return s.clear_extra_carets();
            }
            false
        })
        .build(k);
    let editor_col = col()
        .key(format!("editor-area{}", g.suffix()))
        .on_layout(move |s: &mut App, rect: [f32; 4]| {
            s.editor_rects[g.index()] = rect;
        })
        .on_hover_change(move |s: &mut App, inside, tx: &mut Tx| {
            s.editor_hover_changed(g, inside, tx);
        })
        .on_pointer_move_local(move |s: &mut App, ev: PointerEvent, tx: &mut Tx| {
            s.editor_pointer_moved(g, ev.window_x, ev.window_y, ev.pressing, tx);
        })
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .h(height)
        .child(editor);
    let mut pane = col()
        .key(format!("editor-pane{}", g.suffix()))
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .fill(k.c.bg_base);
    if let Some(minimap) = minimap {
        pane = pane.child(
            row()
                .w_full()
                .grow(1.0)
                .min_w(0.0)
                .min_h(0.0)
                .child(editor_col)
                .child(el().w(1.0).h_full().fill(k.c.border_weak))
                .child(minimap_column(tab, g, k, height, minimap)),
        );
    } else {
        pane = pane.child(editor_col);
    }
    pane
}

const MINIMAP_WIDTH: f32 = 68.0;

const MINIMAP_PAD_Y: f32 = 8.0;
const MINIMAP_MAX_SCALE: f32 = 0.35;

#[derive(Clone, Copy)]
struct MinimapView {
    scale: f32,
    content_px: f32,
    scroll_y: f32,
    vp_h: f32,
    max_scroll: f32,
}

/// Vertical scale, drawn content height, and clamped scroll offset shared by minimap drawing,
/// the viewport thumb, and click/drag mapping.
fn minimap_view(tab: &Tab, height: f32) -> Option<MinimapView> {
    let snapshot = tab.layout.snapshot()?;
    let track_h = (height - MINIMAP_PAD_Y * 2.0).max(8.0);
    let total = snapshot.total_height().max(1.0);
    let content_h = total + 16.0;
    let scale = (track_h / content_h).min(MINIMAP_MAX_SCALE).max(0.001);
    let content_px = (content_h * scale).min(track_h).max(8.0);
    let max_scroll = (content_h - height).max(0.0);
    let scroll_y = tab.layout.scroll_offset()[1].clamp(0.0, max_scroll);
    let vp_h = (height * scale).min(content_px).clamp(8.0, track_h);
    Some(MinimapView {
        scale,
        content_px,
        scroll_y,
        vp_h,
        max_scroll,
    })
}

fn minimap_column(
    tab: &Tab,
    g: GroupId,
    k: &Kit,
    height: f32,
    minimap: (&Live<[f32; 2]>, &Cell<MinimapMetrics>),
) -> El {
    let (offset_live, metrics_cell) = minimap;
    let width = MINIMAP_WIDTH;
    let view = minimap_view(tab, height);
    let shape = minimap_shape(tab, k, width, height);
    let drawn_h = view
        .map(|v| v.content_px)
        .unwrap_or_else(|| (height - MINIMAP_PAD_Y * 2.0).max(8.0));
    if let Some(v) = view {
        let max_y = (v.content_px - v.vp_h).max(0.0);
        let y = (v.scroll_y * v.scale).clamp(0.0, max_y);
        let _ = offset_live.set([0.0, y]);
        metrics_cell.set(MinimapMetrics {
            scale: v.scale,
            content_px: v.content_px,
            vp_h: v.vp_h,
            max_scroll: v.max_scroll,
        });
    }
    let mut panel = col()
        .key(format!("minimap{}", g.suffix()))
        .w(width)
        .h(height)
        .min_h(0.0)
        .fill(k.c.layer_01)
        .cursor(Cursor::Pointer)
        .hit()
        .preserve_focus_on_press(true)
        .on_drag(move |s: &mut App, d: &mut Drag, tx: &mut Tx| match d.phase {
            Phase::Down | Phase::Move => {
                let frac = ((d.y - MINIMAP_PAD_Y) / drawn_h.max(1.0)).clamp(0.0, 1.0);
                s.scroll_editor_from_minimap(g, frac, d.h, tx);
            }
            Phase::Up => {}
        })
        .on_wheel(move |_s: &mut App, _ev, tx: &mut Tx| {
            tx.forward_wheel_to(g.scroll_key());
            true
        })
        .child(
            canvas(shape)
                .key(format!("minimap-canvas{}", g.suffix()))
                .w_full()
                .h_full(),
        );
    if let Some(v) = view {
        panel = panel.child(
            el()
                .key(format!("minimap-thumb{}", g.suffix()))
                .absolute(0.0, MINIMAP_PAD_Y)
                .w_full()
                .h(v.vp_h)
                .radius(2.0)
                .fill(k.c.text_accent.alpha(0.16))
                .border(1.0, k.c.text_accent.alpha(0.45))
                .live_offset(offset_live)
                .inert(),
        );
    }
    panel.a11y_hidden()
}

fn minimap_shape(tab: &Tab, k: &Kit, width: f32, height: f32) -> Shape {
    let mut shape = Shape::with_capacity(320);
    if width <= 0.0 || height <= 0.0 {
        return shape;
    }
    let Some(view) = minimap_view(tab, height) else {
        return shape;
    };
    let scale = view.scale;
    let Some(snapshot) = tab.layout.snapshot() else {
        return shape;
    };
    let track_h = (height - MINIMAP_PAD_Y * 2.0).max(8.0);
    let total = snapshot.total_height().max(1.0);
    let pad_y = MINIMAP_PAD_Y;

    let visible = snapshot.visible_lines();
    if visible.is_empty() {
        return shape;
    }
    let text = tab.edit.text.as_str();
    let step = (visible.len() / 4000).max(1);
    let mut infos: Vec<(f32, f32, usize, usize, Color)> = Vec::new();
    let mut max_chars = 20usize;
    for line in visible.iter().step_by(step) {
        let start = line.byte_start.min(text.len());
        let end = text[start..]
            .find('\n')
            .map(|off| start + off)
            .unwrap_or(text.len());
        let content = &text[start..end];
        let trimmed = content.trim_end();
        if trimmed.trim().is_empty() {
            continue;
        }
        let indent = content.chars().take_while(|c| c.is_whitespace()).count();
        let chars = trimmed.chars().count();
        max_chars = max_chars.max(chars.min(160));
        infos.push((
            line.y,
            line.height.max(1.0),
            indent,
            chars,
            minimap_line_color(trimmed, k),
        ));
    }
    if infos.is_empty() {
        return shape;
    }
    let avail = (width - 12.0).max(4.0);
    let max_chars = max_chars.max(1) as f32;
    let draw_bar = |shape: Shape, indent: usize, chars: usize, color: Color, y: f32, h: f32| {
        let x_off = (indent as f32 / max_chars * avail * 0.55).min(avail * 0.45);
        let w = ((chars as f32 / max_chars) * avail * 0.86)
            .clamp(1.5, (avail - x_off).max(1.5));
        shape.rect([6.0 + x_off, y, w, h], color)
    };
    if infos.len() <= 300 {
        for (y, h, indent, chars, color) in infos {
            let py = pad_y + y * scale;
            let ph = (h * scale).clamp(1.0, 4.0);
            if py < height {
                shape = draw_bar(shape, indent, chars, color, py, ph.min(height - py));
            }
        }
    } else {
        // Large documents: aggregate into a fixed number of vertical buckets so the canvas
        // shape stays small and bounded per frame.
        let buckets = 240usize;
        let mut agg: Vec<Option<(usize, usize, Color)>> = vec![None; buckets];
        for (y, _h, indent, chars, color) in infos {
            let bucket = ((y / total) * buckets as f32).floor() as usize;
            let bucket = bucket.min(buckets - 1);
            match &mut agg[bucket] {
                Some((bi, bc, bcolor)) if *bc >= chars => {
                    let _ = (bi, bcolor);
                }
                Some((bi, bc, bcolor)) => {
                    *bi = indent;
                    *bc = chars;
                    *bcolor = color;
                }
                slot => *slot = Some((indent, chars, color)),
            }
        }
        let row_h = track_h / buckets as f32;
        for (i, entry) in agg.into_iter().enumerate() {
            if let Some((indent, chars, color)) = entry {
                let y = pad_y + i as f32 * row_h;
                shape = draw_bar(shape, indent, chars, color, y, row_h.clamp(1.2, 2.2));
            }
        }
    }
    shape
}

fn minimap_line_color(line: &str, k: &Kit) -> Color {
    let t = line.trim_start();
    if t.starts_with("//")
        || t.starts_with("/*")
        || t.starts_with('*')
        || t.starts_with("<!--")
        || (t.starts_with('#') && !t.starts_with("#!"))
    {
        k.c.success.fg.alpha(0.55)
    } else if t.starts_with('"') || t.starts_with('\'') || t.contains('"') {
        k.c.warning.fg.alpha(0.55)
    } else if [
        "fn ", "pub ", "let ", "const ", "static ", "struct ", "enum ", "impl ", "trait ",
        "class ", "def ", "import ", "from ", "use ", "function ", "interface ", "type ",
        "return ", "if ", "else ", "for ", "while ", "match ", "async ", "await ",
    ]
    .iter()
    .any(|kw| t.starts_with(kw))
    {
        k.c.text_accent.alpha(0.8)
    } else if t.starts_with('-') || t.starts_with("* ") || t.starts_with("> ") {
        k.c.text_muted.alpha(0.7)
    } else {
        k.c.text_muted.alpha(0.55)
    }
}

/// Whether a Markdown link uses a scheme the system browser or mail handler can open. Other
/// destinations stay plain text instead of advertising a click that cannot work.
fn is_openable_link(url: &str) -> bool {
    let url = url.trim();
    let Some((scheme, rest)) = url.split_once(':') else { return false; };
    if scheme.eq_ignore_ascii_case("mailto") {
        !rest.is_empty() && !rest.starts_with("//")
    } else {
        (scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https")) && rest.starts_with("//")
    }
}

/// Opens a clicked Markdown link in the system browser or mail app. Invalid or unsupported
/// links never launch anything and report why in the status bar instead.
fn open_markdown_link(s: &mut App, url: &str, tx: &mut Tx) {
    if let Err(err) = tx.open_url(url.trim()) {
        s.set_status(format!("Could not open link: {err}"));
    }
}

fn markdown_preview(s: &App, g: GroupId, tab: &Tab, k: &Kit, split: bool, scale: f32) -> El {
    // `with_text_scale` scales body, headings, code blocks and diagrams together.
    let md_kit = k.with_text_scale(scale);
    // Keep Mermaid fences inside the column: a narrower diagram budget in the split half lets
    // Rune re-lay wide flowcharts out vertically or scale them down instead of clipping them.
    let width = if split { 400.0 } else { 800.0 };
    let style = MarkdownStyle::from_kit(&md_kit)
        .diagram_max_width(width)
        .diagram_min_scale(0.0);
    let preview_key = g.md_preview_key();
    let block_prefix = match g {
        GroupId::Left => "md-l",
        GroupId::Right => "md-l1-",
    };
    let mut md = Markdown::new(tab.edit.text.clone())
        .key(preview_key)
        .style(style)
        .selectable(true)
        .scroll_wide(true)
        .link_targets(is_openable_link)
        .on_link_tx(open_markdown_link)
        .on_task_tx(move |s: &mut App, _block, marker_offset, checked, tx| {
            s.toggle_markdown_task_in(g, marker_offset, checked, tx);
        });
    if split {
        // Every rendered top-level block gets a key naming its first source line, enabling
        // block-accurate scroll mapping in `App::poll_scroll_sync`.
        let keys: Vec<(usize, String)> = rune_kit::code_editor::source_line_starts(&tab.edit.text)
            .into_iter()
            .enumerate()
            .map(|(line, byte)| (byte, format!("{block_prefix}{line}")))
            .collect();
        md = md.block_keys(keys);
        if s.scroll_sync {
            let highlights = crate::app::markdown_line_anchors_g(&tab.edit.text, g)
                .into_iter()
                .map(|(_, range, key)| {
                    (range, rune_kit::Highlight::new().bg(Color::TRANSPARENT).key(key))
                });
            md = md.highlights(highlights);
        }
    }
    if tab.edit.text.contains("![") {
        let store = s.image_store.clone();
        let root = s.root.clone();
        let doc_rel = tab.rel.clone();
        md = md
            .images(move |src| store.resolve(&root, &doc_rel, src))
            .missing_image(rune_kit::MissingImage::AltText);
    }
    let md = md.build(&md_kit);
    col()
        .key(g.md_scroll_key())
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .h_full()
        .fill(k.c.bg_base)
        .scroll(ScrollSpec { stick_bottom: false })
        .on_scroll_offset_state(move |s: &mut App, pos: ScrollPos, tx: &mut Tx| {
            s.on_preview_scroll(g, pos, tx)
        })
        .child(col().w_full().padding(22.0).child(md))
        .scroll_bar(k)
}

fn diagram_pane(s: &App, g: GroupId, tab: &Tab, k: &Kit, dark: bool) -> El {
    let _ = dark;
    let src = tab.edit.text.as_str();
    let preset = tab.diagram_style.min(DIAGRAM_PRESETS.len() - 1);
    let group_w = if s.right.is_some() {
        let total = (s.split_width.get() - 7.0).max(1.0);
        let ratio = s.split_ratio.clamp(crate::app::SPLIT_MIN, crate::app::SPLIT_MAX);
        total * if g == GroupId::Left { ratio } else { 1.0 - ratio }
    } else {
        s.split_width.get()
    };
    let pane_w = if tab.view == ViewMode::Split {
        ((group_w - 1.0).max(1.0)) * 0.5
    } else {
        group_w
    };
    // Pane padding (12 pt each side) and card padding (22 pt each side) leave this much for the
    // diagram card itself; ask Mermaid to lay out within it and allow shrink-to-fit so narrow
    // split panes never clip the drawing horizontally.
    let fit_w = (pane_w - 24.0 - 44.0 - 2.0).max(120.0);
    let mut style = diagram_style(k, preset, s.font_size);
    style.max_width = fit_w;
    style = style.min_scale(0.0);
    let (hover, hover_color) = rune_kit::mermaid::diagram_hover(&MarkdownStyle::from_kit(k));
    let viewer = match rune_kit::mermaid::try_render_drawing(src, &style, hover, hover_color) {
        Ok(drawing) => col()
            .key("diagram-card")
            .padding(22.0)
            .radius(12.0)
            .fill(drawing.surface)
            .border(1.0, drawing.surface_border)
            .child(drawing.el),
        Err(e) => col()
            .key("diagram-error")
            .w_full()
            .padding(20.0)
            .gap(6.0)
            .radius(12.0)
            .fill(k.c.layer_01)
            .border(1.0, k.c.border_weak)
            .child(text("Diagram not ready").font(k.ty.ui_medium).color(k.c.danger.fg))
            .child(
                text(format!("{e}"))
                    .font(k.ty.small)
                    .color(k.c.text_muted)
                    .max_lines(4),
            )
            .child(
                text("Supported: flowchart, sequence, state, class, ER, gantt, pie, mindmap, timeline, journey, gitGraph, quadrant, xychart, sankey, block, requirement, C4.")
                    .font(k.ty.small)
                    .color(k.c.text_faint)
                    .wrap(),
            ),
    };

    let mut preset_row = row().key("diagram-presets").gap(6.0).items_center().min_w(0.0);
    for (i, name) in DIAGRAM_PRESETS.iter().enumerate() {
        let active = preset == i;
        preset_row = preset_row.child(
            Button::new(*name)
                .variant(if active { ButtonVariant::Contrast } else { ButtonVariant::Ghost })
                .control_size(ControlSize::Small)
                .pressed(active)
                .on_press(move |s: &mut App| s.set_diagram_style_for_group(g, i))
                .build(k),
        );
    }
    let export_kit = k.clone();
    let export_button = row().key("diagram-export").child(
        Button::new("Export SVG")
            .variant(ButtonVariant::Outline)
            .control_size(ControlSize::Small)
            .help("Write a standalone .svg next to this diagram")
            .on_press(move |s: &mut App| {
                s.export_diagram_svg_in(g, &export_kit);
            })
            .build(k),
    );
    // In a narrow split pane the preset buttons alone nearly fill the row; give Export SVG its
    // own row instead of clipping it off the right edge, and keep presets horizontally scrollable
    // for very narrow splits.
    let chips = if pane_w >= 400.0 {
        row()
            .key("diagram-toolbar")
            .w_full()
            .gap(6.0)
            .items_center()
            .child(preset_row)
            .child(row().grow(1.0))
            .child(export_button)
    } else {
        col()
            .key("diagram-toolbar")
            .w_full()
            .gap(6.0)
            .child(
                row()
                    .w_full()
                    .min_w(0.0)
                    .scroll_x()
                    .scroll_x_wheel(true)
                    .child(preset_row),
            )
            .child(row().w_full().items_center().child(row().grow(1.0)).child(export_button))
    };

    let pane = col()
        .key(format!("diagram-pane{}", g.suffix()))
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .h_full()
        .fill(k.c.bg_base)
        .padding(12.0)
        .gap(10.0)
        .child(chips)
        .child(
            col()
                .key(g.md_scroll_key())
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .items_center()
                .scroll(ScrollSpec { stick_bottom: false })
                .on_scroll_offset_state(move |s: &mut App, pos: ScrollPos, tx: &mut Tx| {
                    s.on_preview_scroll(g, pos, tx)
                })
                .child(viewer)
                .scroll_bar(k),
        );
    let _ = s;
    pane
}

fn history_header(s: &App, k: &Kit) -> El {
    let tab = s.git_pane_tab;
    let (title, summary) = match tab {
        GitPaneTab::History => {
            let searching = !s.history_query.text.trim().is_empty();
            let summary = if s.history_loading {
                if searching { "searching…".to_string() } else { "loading…".to_string() }
            } else if searching {
                if s.history.is_empty() {
                    "no matches".to_string()
                } else if s.history_has_more {
                    format!("{} matches loaded", s.history.len())
                } else {
                    format!("{} match{}", s.history.len(), if s.history.len() == 1 { "" } else { "es" })
                }
            } else if s.history.is_empty() {
                "no commits yet".to_string()
            } else if s.history_has_more {
                format!("{} commits loaded", s.history.len())
            } else {
                format!("{} commit{}", s.history.len(), if s.history.len() == 1 { "" } else { "s" })
            };
            ("Commit history".to_string(), summary)
        }
        GitPaneTab::Blame => {
            let summary = match &s.blame {
                Some(b) if b.loading => format!("{} · loading…", b.rel),
                Some(b) if let Some(err) = &b.error => format!("{} · {err}", b.rel),
                Some(b) if !b.lines.is_empty() => format!("{} · {} lines", b.rel, b.lines.len()),
                Some(b) => b.rel.clone(),
                None => "no active file".to_string(),
            };
            ("File blame".to_string(), summary)
        }
    };
    let tab_btn = |id: &'static str, label: &'static str, target: GitPaneTab, active: bool, k: &Kit| {
        row().key(format!("git-pane-{id}")).child(
            Button::new(label)
                .variant(if active { ButtonVariant::Contrast } else { ButtonVariant::Ghost })
                .control_size(ControlSize::Small)
                .pressed(active)
                .on_press(move |s: &mut App, _tx: &mut Tx| s.set_git_pane_tab(target))
                .build(k),
        )
    };
    row()
        .key("history-header")
        .w_full()
        .h(42.0)
        .px(14.0)
        .gap(8.0)
        .items_center()
        .fill(k.c.bg_base)
        .child(text(title).font(k.ty.ui_medium).color(k.c.text_base))
        .child(tab_btn("history", "History", GitPaneTab::History, tab == GitPaneTab::History, k))
        .child(tab_btn("blame", "Blame", GitPaneTab::Blame, tab == GitPaneTab::Blame, k))
        .child(text(summary).font(k.ty.small).color(k.c.text_muted).max_lines(1))
        .child(row().grow(1.0))
        .child(keyed_button("history-refresh", "Refresh", k, |s, _tx| s.refresh_git_pane()))
        .child(keyed_button("history-close", "Close", k, |s, _tx| s.close_history_view()))
}

fn history_status_paint(status: FileStatus, k: &Kit) -> (&'static str, Color) {
    match status {
        FileStatus::Added => ("A", k.c.success.fg),
        FileStatus::Deleted => ("D", k.c.danger.fg),
        FileStatus::Renamed => ("R", k.c.text_accent),
        FileStatus::Copied => ("C", k.c.text_accent),
        _ => ("M", k.c.warning.fg),
    }
}

/// Commit list width in the History pane: narrower on small windows so the selected-commit
/// header and diff retain usable space.
fn history_list_width(s: &App) -> f32 {
    let main = s.split_width.get();
    if main < 560.0 {
        (main * 0.5).clamp(180.0, 260.0)
    } else if main < 760.0 {
        300.0
    } else {
        390.0
    }
}

/// Finds every literal, case-insensitive term match in `value`, merging overlaps. Returns UTF-8
/// byte ranges so the styled spans can be sliced directly.
pub(crate) fn history_match_ranges(value: &str, query: &str) -> Vec<(usize, usize)> {
    let terms: Vec<String> = query
        .split_whitespace()
        .map(|term| term.to_ascii_lowercase())
        .filter(|term| !term.is_empty())
        .collect();
    if terms.is_empty() || value.is_empty() {
        return Vec::new();
    }
    let lower = value.to_ascii_lowercase();
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    for term in terms {
        let mut from = 0usize;
        while let Some(index) = lower[from..].find(&term) {
            let start = from + index;
            let end = start + term.len();
            if end > start {
                ranges.push((start, end));
            }
            from = end.max(start + 1);
            if from >= lower.len() {
                break;
            }
        }
    }
    ranges.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::new();
    for (start, end) in ranges {
        if let Some(last) = merged.last_mut() {
            if start <= last.1 {
                last.1 = last.1.max(end);
                continue;
            }
        }
        merged.push((start, end));
    }
    merged
}

/// Highlights every literal term from the current history search inside `value`.
fn history_match_spans(value: &str, query: &str, k: &Kit) -> Vec<Span> {
    let background = k.c.warning.fg.alpha(if k.dark { 0.28 } else { 0.24 });
    history_match_ranges(value, query)
        .into_iter()
        .map(|(start, end)| {
            Span::new(start, end)
                .color(k.c.text_base)
                .weight(650.0)
                .bg(background, 1.5)
        })
        .collect()
}

fn history_styled_text(
    value: &str,
    color: Color,
    font: TextStyle,
    query: &str,
    k: &Kit,
) -> El {
    let mut element = text(value.to_string()).font(font).color(color);
    let spans = history_match_spans(value, query, k);
    if !spans.is_empty() {
        element = element.spans(spans);
    }
    element
}

fn history_body(s: &App, k: &Kit) -> El {
    if !s.is_git {
        return col()
            .key("history-empty")
            .w_full()
            .grow(1.0)
            .center()
            .gap(8.0)
            .child(text("Not a git repository").font(k.ty.ui_medium).color(k.c.text_base))
            .child(
                text("Commit history appears for folders inside a Git repository.")
                    .font(k.ty.ui)
                    .color(k.c.text_muted),
            );
    }
    let query = s.history_query.text.trim().to_string();
    let searching = !query.is_empty();
    let mut search_builder = TextInput::new(&s.history_query)
        .placeholder("Search commits…")
        .label("Search commit history")
        .width(None)
        .on_edit(|s: &mut App| -> &mut rune::TextEdit { &mut s.history_query })
        .on_change(|s: &mut App, tx: &mut Tx| s.history_query_changed(tx))
        .on_key_preview(|s: &mut App, ev: &KeyEvent, tx: &mut Tx| match &ev.key {
            Key::Escape if !s.history_query.text.is_empty() => {
                s.history_query.clear();
                s.history_query_changed(tx);
                true
            }
            Key::Escape => {
                s.close_history_view();
                true
            }
            _ => false,
        });
    if !s.history_query.text.is_empty() {
        search_builder = search_builder
            .clear_button()
            .clear_button_label("Clear history search")
            .on_action(|s: &mut App, tx: &mut Tx| {
                s.history_query.clear();
                s.history_query_changed(tx);
                tx.focus_when_shown("history-search-input", true);
            });
    }
    let search_input = search_builder.build(k);
    let search_row = row()
        .key("history-search-row")
        .w_full()
        .px(10.0)
        .py(6.0)
        .items_center()
        .child(el().key("history-search-input").w_full().child(search_input));

    let mut list = col().key("history-list-content").w_full().gap(2.0);
    if s.history.is_empty() {
        if s.history_loading {
            list = list.child(
                col()
                    .key("history-loading")
                    .w_full()
                    .py(32.0)
                    .gap(6.0)
                    .center()
                    .child(
                        text(if searching {
                            "Searching commit history…"
                        } else {
                            "Loading commit history…"
                        })
                        .font(k.ty.ui_medium)
                        .color(k.c.text_base),
                    ),
            );
        } else if let Some(err) = &s.history_error {
            list = list.child(
                col()
                    .key("history-error")
                    .w_full()
                    .py(24.0)
                    .px(16.0)
                    .gap(8.0)
                    .center()
                    .child(text("Could not load commit history").font(k.ty.ui_medium).color(k.c.text_base))
                    .child(text(err.clone()).font(k.ty.small).color(k.c.danger.fg).wrap())
                    .child(
                        Button::new("Retry")
                            .variant(ButtonVariant::Outline)
                            .control_size(ControlSize::Small)
                            .on_press(|s: &mut App, _tx: &mut Tx| s.load_history())
                            .build(k),
                    ),
            );
        } else if searching {
            let mut empty = col()
                .key("history-empty")
                .w_full()
                .py(32.0)
                .px(16.0)
                .gap(6.0)
                .center()
                .child(
                    text(format!("No commits match “{query}”"))
                        .font(k.ty.ui_medium)
                        .color(k.c.text_base)
                        .wrap(),
                )
                .child(
                    text("Search covers full commit messages, author names and commit hashes.")
                        .font(k.ty.small)
                        .color(k.c.text_muted)
                        .wrap(),
                );
            empty = empty.child(
                Button::new("Clear search")
                    .variant(ButtonVariant::Outline)
                    .control_size(ControlSize::Small)
                    .on_press(|s: &mut App, tx: &mut Tx| {
                        s.history_query.clear();
                        s.history_query_changed(tx);
                        tx.focus_when_shown("history-search-input", true);
                    })
                    .build(k),
            );
            list = list.child(empty);
        } else {
            list = list.child(
                col()
                    .key("history-empty")
                    .w_full()
                    .py(32.0)
                    .gap(8.0)
                    .center()
                    .child(text("No commits yet").font(k.ty.ui_medium).color(k.c.text_base))
                    .child(
                        text("Stage files and commit to start the history.")
                            .font(k.ty.ui)
                            .color(k.c.text_muted),
                    ),
            );
        }
    } else {
        for (i, commit) in s.history.iter().enumerate() {
            let mut meta = format!("{} · {}", commit.author, commit.date);
            if !commit.refs.is_empty() {
                meta.push_str(&format!(" · {}", commit.refs));
            }
            let selected = s.history_selected == Some(i);
            let menu_hash = commit.hash.clone();
            let menu_short = commit.short.clone();
            let mut row_el = row()
                .key(format!("history-row-{i}"))
                .w_full()
                .min_h(44.0)
                .px(12.0)
                .py(5.0)
                .gap(10.0)
                .items_center()
                .radius(5.0)
                .fill(if selected { k.c.layer_03 } else { Color::TRANSPARENT })
                .hover_fill(k.c.hover)
                .help(commit.hash.clone())
                .on_press(move |s: &mut App, _tx: &mut Tx| s.select_history_commit(i))
                .on_secondary_press(move |s: &mut App, p, _tx: &mut Tx| {
                    s.tree_menu = None;
                    s.tab_menu = None;
                    s.commit_menu = Some((
                        CommitMenuTarget::Commit {
                            index: i,
                            hash: menu_hash.clone(),
                            short: menu_short.clone(),
                        },
                        p,
                    ));
                })
                .child(
                    history_styled_text(&commit.short, k.c.text_accent, k.ty.mono, &query, k)
                        .w(64.0)
                        .max_lines(1),
                )
                .child(
                    col()
                        .grow(1.0)
                        .min_w(0.0)
                        .gap(2.0)
                        .child(
                            history_styled_text(&commit.subject, k.c.text_base, k.ty.ui, &query, k)
                                .max_lines(1)
                                .truncate(),
                        )
                        .child(
                            history_styled_text(&meta, k.c.text_faint, k.ty.small, &query, k)
                                .max_lines(1)
                                .truncate(),
                        ),
                );
            if commit.parents.len() > 1 {
                row_el = row_el.child(text("merge").font(k.ty.small).color(k.c.text_faint).max_lines(1));
            }
            list = list.child(row_el);
        }
        if s.history_has_more || s.history_more_loading {
            list = list.child(
                row()
                    .key("history-load-more")
                    .w_full()
                    .py(8.0)
                    .center()
                    .child(
                        Button::new(if s.history_more_loading { "Loading…" } else { "Load more commits" })
                            .variant(ButtonVariant::Outline)
                            .control_size(ControlSize::Small)
                            .on_press(|s: &mut App, _tx: &mut Tx| s.load_more_history())
                            .build(k),
                    ),
            );
        }
    }
    let list_scroll = col()
        .key("history-list")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .scroll(ScrollSpec { stick_bottom: false })
        .child(list)
        .scroll_bar(k);
    let list_col = col()
        .key("history-list-column")
        .w(history_list_width(s))
        .min_w(220.0)
        .h_full()
        .min_h(0.0)
        .child(search_row)
        .child(list_scroll);
    row()
        .key("history-body")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .min_w(0.0)
        .child(list_col)
        .child(el().w(1.0).h_full().fill(k.c.border_weak))
        .child(history_detail(s, k))
}

fn blame_body(s: &App, k: &Kit) -> El {
    if !s.is_git {
        return col()
            .key("blame-empty")
            .w_full()
            .grow(1.0)
            .center()
            .gap(8.0)
            .child(text("Not a git repository").font(k.ty.ui_medium).color(k.c.text_base))
            .child(
                text("File blame appears for files inside a Git repository.")
                    .font(k.ty.ui)
                    .color(k.c.text_muted),
            );
    }
    let Some(active) = s.active_tab() else {
        return col()
            .key("blame-empty")
            .w_full()
            .grow(1.0)
            .center()
            .gap(8.0)
            .child(text("No active file").font(k.ty.ui_medium).color(k.c.text_base))
            .child(text("Open a file, then choose Blame.").font(k.ty.ui).color(k.c.text_muted));
    };
    let Some(blame) = &s.blame else {
        return col()
            .key("blame-empty")
            .w_full()
            .grow(1.0)
            .center()
            .gap(8.0)
            .child(text("No blame loaded").font(k.ty.ui_medium).color(k.c.text_base))
            .child(
                text(format!("Load blame for {}.", active.rel))
                    .font(k.ty.ui)
                    .color(k.c.text_muted),
            )
            .child(
                Button::new("Load blame")
                    .variant(ButtonVariant::Outline)
                    .control_size(ControlSize::Small)
                    .on_press(|s: &mut App, _tx: &mut Tx| s.load_blame())
                    .build(k),
            );
    };
    if blame.rel != active.rel {
        return col()
            .key("blame-empty")
            .w_full()
            .grow(1.0)
            .center()
            .gap(8.0)
            .child(text("Blame needs a refresh").font(k.ty.ui_medium).color(k.c.text_base))
            .child(
                text(format!("The active file is {}, but blame was loaded for {}.", active.rel, blame.rel))
                    .font(k.ty.ui)
                    .color(k.c.text_muted),
            )
            .child(
                Button::new("Load blame")
                    .variant(ButtonVariant::Outline)
                    .control_size(ControlSize::Small)
                    .on_press(|s: &mut App, _tx: &mut Tx| s.load_blame())
                    .build(k),
            );
    }
    if blame.loading {
        return col()
            .key("blame-loading")
            .w_full()
            .grow(1.0)
            .center()
            .gap(6.0)
            .child(text(format!("Loading blame for {}…", blame.rel)).font(k.ty.ui_medium).color(k.c.text_base));
    }
    if let Some(err) = &blame.error {
        return col()
            .key("blame-error")
            .w_full()
            .grow(1.0)
            .center()
            .gap(8.0)
            .padding(24.0)
            .child(text(format!("Could not blame {}", blame.rel)).font(k.ty.ui_medium).color(k.c.text_base))
            .child(text(err.clone()).font(k.ty.small).color(k.c.danger.fg).wrap())
            .child(
                Button::new("Retry")
                    .variant(ButtonVariant::Outline)
                    .control_size(ControlSize::Small)
                    .on_press(|s: &mut App, _tx: &mut Tx| s.load_blame())
                    .build(k),
            );
    }
    if blame.lines.is_empty() {
        return col()
            .key("blame-empty")
            .w_full()
            .grow(1.0)
            .center()
            .gap(6.0)
            .child(text("No blame lines").font(k.ty.ui_medium).color(k.c.text_base))
            .child(text("The file is empty.").font(k.ty.ui).color(k.c.text_muted));
    }
    let mut list = col().key("blame-list-content").w_full().gap(2.0);
    for (i, line) in blame.lines.iter().enumerate() {
        let preview: String = line.code.trim_end().chars().take(180).collect();
        let help = format!("{} · {} · {}\n{}\n{}", line.hash, line.author, line.date, line.summary, line.code);
        let menu_hash = line.hash.clone();
        let menu_short = line.short.clone();
        list = list.child(
            row()
                .key(format!("blame-row-{i}"))
                .w_full()
                .min_h(44.0)
                .px(12.0)
                .py(4.0)
                .gap(10.0)
                .items_center()
                .radius(4.0)
                .hover_fill(k.c.hover)
                .help(help)
                .on_press(move |s: &mut App, tx: &mut Tx| {
                    s.open_blame_line(i, tx);
                })
                .on_secondary_press(move |s: &mut App, p, _tx: &mut Tx| {
                    s.tree_menu = None;
                    s.tab_menu = None;
                    s.commit_menu = Some((
                        CommitMenuTarget::Blame {
                            hash: menu_hash.clone(),
                            short: menu_short.clone(),
                        },
                        p,
                    ));
                })
                .child(
                    text(line.line.to_string())
                        .font(k.ty.mono)
                        .color(k.c.text_faint)
                        .w(38.0)
                        .max_lines(1),
                )
                .child(
                    col()
                        .grow(1.0)
                        .min_w(0.0)
                        .gap(2.0)
                        .child(
                            row()
                                .w_full()
                                .gap(8.0)
                                .items_center()
                                .child(
                                    text(line.author.clone())
                                        .font(k.ty.small)
                                        .color(k.c.text_base)
                                        .max_lines(1),
                                )
                                .child(
                                    text(line.date.clone())
                                        .font(k.ty.small)
                                        .color(k.c.text_faint)
                                        .max_lines(1),
                                )
                                .child(
                                    text(line.short.clone())
                                        .font(k.ty.mono)
                                        .color(k.c.text_accent)
                                        .max_lines(1),
                                )
                                .child(
                                    text(line.summary.clone())
                                        .font(k.ty.small)
                                        .color(k.c.text_muted)
                                        .max_lines(1)
                                        .grow(1.0),
                                ),
                        )
                        .child(
                            text(preview)
                                .font(k.ty.mono)
                                .color(k.c.text_base)
                                .max_lines(1),
                        ),
                ),
        );
    }
    let mut body = col().key("blame-body").w_full().grow(1.0).min_h(0.0);
    if active.dirty() {
        body = body.child(
            row()
                .key("blame-dirty")
                .w_full()
                .px(12.0)
                .py(4.0)
                .fill(k.c.layer_02)
                .child(
                    text("Blame reflects the saved file; save edits to update line numbers and content.")
                        .font(k.ty.small)
                        .color(k.c.warning.fg)
                        .max_lines(1),
                ),
        );
    }
    body.child(
        col()
            .key("blame-list")
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(list)
            .scroll_bar(k),
    )
}

fn history_detail(s: &App, k: &Kit) -> El {
    let detail = col()
        .key("history-detail")
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .h_full();
    let Some(idx) = s.history_selected else {
        return detail
            .center()
            .gap(6.0)
            .child(text("Select a commit").font(k.ty.ui_medium).color(k.c.text_base))
            .child(text("Changed files and a read-only diff appear here.").font(k.ty.ui).color(k.c.text_muted));
    };
    let Some(commit) = s.history.get(idx) else {
        return detail
            .center()
            .child(text("Select a commit").font(k.ty.ui_medium).color(k.c.text_base));
    };
    let split = s.diff_mode == DiffMode::Split;
    let detail_w = (s.split_width.get() - history_list_width(s) - 1.0).max(120.0);
    let mode_control = SegmentedControl::new(&["Unified", "Split"], Some(split as usize))
        .width(Some(140.0))
        .on_pick(|s: &mut App, i, _tx: &mut Tx| {
            s.set_diff_mode(if i == 1 { DiffMode::Split } else { DiffMode::Unified });
        })
        .build(k);
    let query = s.history_query.text.trim();
    let menu_hash = commit.hash.clone();
    let menu_short = commit.short.clone();
    let commit_line = row()
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .items_center()
        .on_secondary_press(move |s: &mut App, p, _tx: &mut Tx| {
            s.tree_menu = None;
            s.tab_menu = None;
            s.commit_menu = Some((
                CommitMenuTarget::Commit {
                    index: idx,
                    hash: menu_hash.clone(),
                    short: menu_short.clone(),
                },
                p,
            ));
        })
        .child(history_styled_text(&commit.short, k.c.text_accent, k.ty.mono, query, k).max_lines(1))
        .child(
            history_styled_text(&commit.subject, k.c.text_base, k.ty.ui_medium, query, k)
                .max_lines(1)
                .truncate()
                .grow(1.0)
                .min_w(0.0),
        );
    let head = if detail_w < 360.0 {
        col()
            .key("history-selected")
            .w_full()
            .px(12.0)
            .py(8.0)
            .gap(6.0)
            .fill(k.c.bg_base)
            .child(commit_line)
            .child(
                row()
                    .w_full()
                    .min_w(0.0)
                    .items_center()
                    .child(row().grow(1.0))
                    .child(mode_control),
            )
    } else {
        row()
            .key("history-selected")
            .w_full()
            .h(40.0)
            .px(12.0)
            .gap(10.0)
            .items_center()
            .fill(k.c.bg_base)
            .child(commit_line)
            .child(mode_control)
    };
    let detail = detail.child(head).child(el().w_full().h(1.0).fill(k.c.border_weak));
    let detail = if let Some(compare) = &s.history_compare {
        detail.child(
            row()
                .key("history-compare-bar")
                .w_full()
                .min_h(30.0)
                .px(12.0)
                .py(4.0)
                .gap(8.0)
                .items_center()
                .fill(k.c.layer_02)
                .child(text("Comparing").font(k.ty.small).color(k.c.text_muted).max_lines(1))
                .child(
                    text(compare.label())
                        .key("history-compare-label")
                        .font(k.ty.small)
                        .color(k.c.text_accent)
                        .max_lines(1)
                        .truncate()
                        .grow(1.0)
                        .min_w(0.0),
                )
                .child(
                    Button::new("Commit diff")
                        .variant(ButtonVariant::Ghost)
                        .control_size(ControlSize::Small)
                        .help("Show this commit against its first parent")
                        .on_press(|s: &mut App, _tx: &mut Tx| s.clear_history_compare())
                        .build(k),
                ),
        )
    } else {
        detail
    };
    if s.history_patch_loading {
        return detail.child(
            col()
                .key("history-loading-diff")
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .center()
                .gap(6.0)
                .child(text("Loading commit diff…").font(k.ty.ui_medium).color(k.c.text_base)),
        );
    }
    if let Some(err) = &s.history_error {
        return detail.child(
            col()
                .key("history-error")
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .center()
                .padding(20.0)
                .gap(6.0)
                .child(text("Could not load commit diff").font(k.ty.ui_medium).color(k.c.text_base))
                .child(text(err.clone()).font(k.ty.ui).color(k.c.danger.fg).wrap()),
        );
    }
    let files = s.history_diff.files();
    if files.is_empty() {
        let (title, detail_text) = if s.history_compare.is_some() {
            ("No differences in this comparison", "The selected commit matches the comparison target for these files.")
        } else {
            ("No file changes in this commit", "Empty or merge commit with no first-parent changes.")
        };
        return detail.child(
            col()
                .key("history-empty-diff")
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .center()
                .gap(6.0)
                .child(text(title).font(k.ty.ui_medium).color(k.c.text_base))
                .child(text(detail_text).font(k.ty.ui).color(k.c.text_muted)),
        );
    }
    let mut chips = row()
        .key("history-files")
        .w_full()
        .h(36.0)
        .px(8.0)
        .gap(4.0)
        .items_center()
        .scroll_x()
        .scroll_x_wheel(true);
    for (i, file) in files.iter().enumerate() {
        let (letter, color) = history_status_paint(file.status, k);
        let selected = s.history_file_selected == Some(i);
        let meta = if file.binary {
            "binary".to_string()
        } else {
            format!("+{} −{}", file.additions(), file.deletions())
        };
        let path = file.path().to_string();
        let menu_rel = path.clone();
        chips = chips.child(
            row()
                .key(format!("history-file-{i}"))
                .h(24.0)
                .px(7.0)
                .gap(5.0)
                .items_center()
                .radius(5.0)
                .fill(if selected { k.c.layer_03 } else { Color::TRANSPARENT })
                .hover_fill(k.c.hover)
                .on_press(move |s: &mut App, tx: &mut Tx| {
                    s.history_file_selected = Some(i);
                    s.history_diff.scroll_to_file(i, tx);
                })
                .on_secondary_press(move |s: &mut App, p, _tx: &mut Tx| {
                    s.tree_menu = None;
                    s.tab_menu = None;
                    s.commit_menu = Some((
                        CommitMenuTarget::File {
                            index: idx,
                            rel: menu_rel.clone(),
                        },
                        p,
                    ));
                })
                .child(text(letter).font(k.ty.mono).color(color))
                .child(
                    text(path)
                        .font(k.ty.mono)
                        .color(if selected { k.c.text_base } else { k.c.text_muted })
                        .max_w(220.0)
                        .max_lines(1)
                        .truncate(),
                )
                .child(
                    text(meta)
                        .font(k.ty.small)
                        .color(if file.binary { k.c.text_faint } else { k.c.success.fg })
                        .max_lines(1),
                ),
        );
    }
    let diff = DiffView::new(|s: &App| &s.history_diff, |s: &mut App| &mut s.history_diff)
        .key("history-diff")
        .build(s, k);
    detail.child(chips).child(
        col()
            .key("history-diff-wrap")
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .min_w(0.0)
            .child(diff),
    )
}

fn file_compare_header(compare: &FileCompareState, k: &Kit) -> El {
    let split = compare.diff.mode() == DiffMode::Split;
    let mode_control = SegmentedControl::new(&["Unified", "Split"], Some(split as usize))
        .width(Some(140.0))
        .on_pick(|s: &mut App, i, _tx: &mut Tx| {
            s.set_diff_mode(if i == 1 { DiffMode::Split } else { DiffMode::Unified });
        })
        .build(k);
    row()
        .key("file-compare-header")
        .w_full()
        .h(42.0)
        .px(14.0)
        .gap(10.0)
        .items_center()
        .fill(k.c.bg_base)
        .child(text("Compare").font(k.ty.small).color(k.c.text_faint).max_lines(1))
        .child(
            text(file_name(&compare.rel))
                .font(k.ty.ui_medium)
                .color(k.c.text_base)
                .max_w(180.0)
                .max_lines(1)
                .truncate()
                .help(compare.rel.clone()),
        )
        .child(
            text(compare.target.summary())
                .key("file-compare-target")
                .font(k.ty.small)
                .color(k.c.text_muted)
                .max_lines(1)
                .truncate()
                .grow(1.0)
                .min_w(0.0)
                .help(compare.target.help()),
        )
        .child(mode_control)
        .child(
            row().key("file-compare-close").child(
                Button::new("Close")
                    .variant(ButtonVariant::Ghost)
                    .control_size(ControlSize::Small)
                    .on_press(|s: &mut App, tx: &mut Tx| s.close_file_compare(tx))
                    .build(k),
            ),
        )
}

fn file_compare_body(s: &App, k: &Kit) -> El {
    let Some(compare) = &s.file_compare else { return el(); };
    if compare.loading {
        return col()
            .key("file-compare-loading")
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .center()
            .gap(6.0)
            .child(text("Loading file comparison…").font(k.ty.ui_medium).color(k.c.text_base));
    }
    if let Some(error) = &compare.error {
        return col()
            .key("file-compare-error")
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .center()
            .padding(24.0)
            .gap(6.0)
            .child(
                text(format!("Could not compare {}", compare.rel))
                    .font(k.ty.ui_medium)
                    .color(k.c.text_base),
            )
            .child(text(error.clone()).font(k.ty.small).color(k.c.danger.fg).wrap());
    }
    if compare.diff.files().is_empty() {
        return col()
            .key("file-compare-empty")
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .center()
            .padding(24.0)
            .gap(6.0)
            .child(text("No differences").font(k.ty.ui_medium).color(k.c.text_base))
            .child(
                text(compare.target.empty_message(&compare.rel))
                    .font(k.ty.ui)
                    .color(k.c.text_muted),
            );
    }
    let diff = DiffView::new(
        |s: &App| &s.file_compare.as_ref().expect("file compare open").diff,
        |s: &mut App| &mut s.file_compare.as_mut().expect("file compare open").diff,
    )
    .key("file-compare-diff")
    .build(s, k);
    col()
        .key("file-compare-body")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .min_w(0.0)
        .child(diff)
}

fn changes_header(s: &App, k: &Kit) -> El {
    let adds: usize = s.diff.files().iter().map(|f| f.additions()).sum();
    let dels: usize = s.diff.files().iter().map(|f| f.deletions()).sum();
    let count = s.diff.files().len();
    let split = s.diff_mode == DiffMode::Split;
    let summary = if let Some((staged, rel)) = &s.change_filter {
        format!(
            "{} · {rel} · +{adds} −{dels}",
            if *staged { "staged vs HEAD" } else { "working vs index" }
        )
    } else if count == 0 && s.change_count() > 0 {
        format!(
            "vs HEAD · {} change{} · no text diff",
            s.change_count(),
            if s.change_count() == 1 { "" } else { "s" }
        )
    } else {
        match count {
            0 => "vs HEAD · clean".to_string(),
            1 => format!("vs HEAD · 1 file +{adds} −{dels}"),
            n => format!("vs HEAD · {n} files +{adds} −{dels}"),
        }
    };
    let mut top = row()
        .key("changes-header-top")
        .w_full()
        .h(38.0)
        .px(14.0)
        .gap(10.0)
        .items_center()
        .fill(k.c.bg_base)
        .child(text("Working tree").font(k.ty.ui_medium).color(k.c.text_base))
        .child(text(summary).font(k.ty.small).color(k.c.text_muted).max_lines(1))
        .child(row().grow(1.0));
    if s.change_filter.is_some() {
        top = top.child(row().key("all-changes").child(
            Button::new("All changes")
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .help("Show every changed file (Esc)")
                .on_press(|s: &mut App| s.show_changes_view())
                .build(k),
        ));
    }
    top = top.child(
        SegmentedControl::new(&["Unified", "Split"], Some(split as usize))
            .width(Some(154.0))
            .on_pick(|s: &mut App, i, _tx: &mut Tx| {
                s.set_diff_mode(if i == 1 { DiffMode::Split } else { DiffMode::Unified });
            })
            .build(k),
    );
    let mut head = col()
        .key("changes-header")
        .w_full()
        .fill(k.c.bg_base)
        .child(top);
    if let Some((staged, _rel)) = &s.change_filter {
        let line_supported = s
            .diff
            .files()
            .first()
            .is_some_and(|f| !f.binary && f.old_path.is_some() && f.new_path.is_some());
        let has_line = line_supported && s.selected_line_target().is_some();
        let has_hunk = s.selected_hunk_target().is_some();
        let line_help = if !line_supported {
            "Line actions need a modified text file; use the file action for added or deleted files"
        } else if has_line {
            "Act on the selected added/removed line (paired replacement lines apply together)"
        } else {
            "Select an added or removed line in the diff"
        };
        let hunk_help = if has_hunk {
            "Act on the selected hunk"
        } else {
            "Click a line in the diff to pick a hunk"
        };
        let mut actions = row()
            .key("changes-actions")
            .w_full()
            .h(32.0)
            .px(14.0)
            .gap(6.0)
            .items_center();
        if *staged {
            actions = actions
                .child(
                    row().key("unstage-lines").child(
                        Button::new("Unstage line")
                            .variant(ButtonVariant::Ghost)
                            .control_size(ControlSize::Small)
                            .disabled(!has_line)
                            .help(line_help)
                            .on_press(|s: &mut App| {
                                s.unstage_selected_lines();
                            })
                            .build(k),
                    ),
                )
                .child(
                    row().key("unstage-hunk").child(
                        Button::new("Unstage hunk")
                            .variant(ButtonVariant::Ghost)
                            .control_size(ControlSize::Small)
                            .disabled(!has_hunk)
                            .help(hunk_help)
                            .on_press(|s: &mut App| {
                                s.unstage_selected_hunk();
                            })
                            .build(k),
                    ),
                );
        } else {
            actions = actions
                .child(
                    row().key("stage-lines").child(
                        Button::new("Stage line")
                            .variant(ButtonVariant::Ghost)
                            .control_size(ControlSize::Small)
                            .disabled(!has_line)
                            .help(line_help)
                            .on_press(|s: &mut App| {
                                s.stage_selected_lines();
                            })
                            .build(k),
                    ),
                )
                .child(
                    row().key("stage-hunk").child(
                        Button::new("Stage hunk")
                            .variant(ButtonVariant::Ghost)
                            .control_size(ControlSize::Small)
                            .disabled(!has_hunk)
                            .help(hunk_help)
                            .on_press(|s: &mut App| {
                                s.stage_selected_hunk();
                            })
                            .build(k),
                    ),
                )
                .child(
                    row().key("discard-lines").child(
                        Button::new("Discard line")
                            .variant(ButtonVariant::Ghost)
                            .control_size(ControlSize::Small)
                            .disabled(!has_line)
                            .help(line_help)
                            .on_press(|s: &mut App, tx: &mut Tx| s.request_discard_selected_lines(tx))
                            .build(k),
                    ),
                )
                .child(
                    row().key("discard-hunk").child(
                        Button::new("Discard hunk")
                            .variant(ButtonVariant::Ghost)
                            .control_size(ControlSize::Small)
                            .disabled(!has_hunk)
                            .help(hunk_help)
                            .on_press(|s: &mut App, tx: &mut Tx| s.request_discard_selected_hunk(tx))
                            .build(k),
                    ),
                );
        }
        actions = actions.child(row().key("changes-actions-spacer").grow(1.0)).child(
            row().key("changes-actions-hint").child(
                text("Select a changed line for line actions")
                    .font(k.ty.small)
                    .color(k.c.text_faint),
            ),
        );
        head = head.child(actions);
    }
    head
}

fn changes_body(s: &App, k: &Kit) -> El {
    if s.diff.files().is_empty() {
        if let Some((staged, rel)) = &s.change_filter {
            let entry = if *staged {
                s.staged.iter().find(|e| &e.rel == rel)
            } else {
                s.unstaged.iter().find(|e| &e.rel == rel)
            };
            let detail = match entry {
                Some(e) if e.binary => "Binary file — no text diff to display.",
                Some(_) => "This change has no text diff (for example an empty file or permission change).",
                None => "This file is no longer changed.",
            };
            return col()
                .key("changes-empty")
                .w_full()
                .grow(1.0)
                .center()
                .gap(8.0)
                .child(text(format!("No text diff for {rel}")).font(k.ty.ui_medium).color(k.c.text_base))
                .child(text(detail).font(k.ty.ui).color(k.c.text_muted))
                .child(
                    Button::new("Show all changes")
                        .variant(ButtonVariant::Outline)
                        .control_size(ControlSize::Small)
                        .on_press(|s: &mut App| s.show_changes_view())
                        .build(k),
                );
        }
        if s.change_count() > 0 {
            let mut rows = col().key("changes-nontext").w_full().max_w(620.0).gap(4.0);
            for e in &s.conflicts {
                rows = rows.child(
                    row()
                        .w_full()
                        .h(28.0)
                        .px(8.0)
                        .gap(8.0)
                        .items_center()
                        .radius(5.0)
                        .fill(k.c.layer_01)
                        .border(1.0, k.c.border_weak)
                        .child(text("!").font(k.ty.mono).color(k.c.danger.fg))
                        .child(
                            text(e.rel.clone())
                                .font(k.ty.mono)
                                .color(k.c.text_base)
                                .max_lines(1)
                                .grow(1.0),
                        )
                        .child(text("conflict").font(k.ty.small).color(k.c.danger.fg))
                        .child(text("unresolved").font(k.ty.small).color(k.c.text_muted)),
                );
            }
            for (staged, entries) in [(true, &s.staged), (false, &s.unstaged)] {
                for e in entries {
                    let (letter, color) = status_paint(e.status, k);
                    rows = rows.child(
                        row()
                            .w_full()
                            .h(28.0)
                            .px(8.0)
                            .gap(8.0)
                            .items_center()
                            .radius(5.0)
                            .fill(k.c.layer_01)
                            .border(1.0, k.c.border_weak)
                            .child(text(letter).font(k.ty.mono).color(color))
                            .child(
                                text(e.rel.clone())
                                    .font(k.ty.mono)
                                    .color(k.c.text_base)
                                    .max_lines(1)
                                    .grow(1.0),
                            )
                            .child(
                                text(if e.binary { "binary" } else { "no text diff" })
                                    .font(k.ty.small)
                                    .color(k.c.text_faint),
                            )
                            .child(
                                text(if staged { "staged" } else { "unstaged" })
                                    .font(k.ty.small)
                                    .color(k.c.text_muted),
                            ),
                    );
                }
            }
            return col()
                .key("changes-empty")
                .w_full()
                .grow(1.0)
                .center()
                .gap(12.0)
                .child(
                    text(format!(
                        "{} change{} without a text diff",
                        s.change_count(),
                        if s.change_count() == 1 { "" } else { "s" }
                    ))
                    .font(k.ty.ui_medium)
                    .color(k.c.text_base),
                )
                .child(rows);
        }
        let (title, detail) = if s.git_operation == GitOperation::Merge {
            ("Merge in progress", "All conflicts are resolved. Commit to finish the merge.")
        } else if s.git_operation.in_progress() {
            (
                s.git_operation.title(),
                "No conflicts remain. Press Continue to finish or Abort.",
            )
        } else {
            (
                "Working tree clean",
                if cfg!(target_os = "macos") {
                    "Edit a file or save a new one, then press Refresh (or ⌘R)."
                } else {
                    "Edit a file or save a new one, then press Refresh (or Ctrl+R)."
                },
            )
        };
        return col()
            .key("changes-empty")
            .w_full()
            .grow(1.0)
            .center()
            .gap(8.0)
            .child(text(title).font(k.ty.ui_medium).color(k.c.text_base))
            .child(text(detail).font(k.ty.ui).color(k.c.text_muted));
    }
    let diff = DiffView::new(|s: &App| &s.diff, |s: &mut App| &mut s.diff)
        .key("changes-diff")
        .build(s, k);
    col()
        .key("changes-body")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .min_w(0.0)
        .child(diff)
}

fn status_pill(
    key: &str,
    label: String,
    color: Color,
    k: &Kit,
    on_press: impl Fn(&mut App, &mut Tx) + 'static,
) -> El {
    row()
        .key(key)
        .h(18.0)
        .px(6.0)
        .radius(4.0)
        .center()
        .hover_fill(k.c.layer_03)
        .on_press(on_press)
        .child(text(label).font(k.ty.small).color(color).max_lines(1))
}

fn dimension_label(v: f32) -> String {
    if !v.is_finite() {
        return "?".to_string();
    }
    if (v - v.round()).abs() < 0.01 {
        format!("{}", v.round() as i64)
    } else {
        format!("{v:.1}")
    }
}

fn coverage_percent_text(percent: Option<f32>) -> String {
    percent.map_or_else(|| "—".to_string(), |value| format!("{}%", value.round() as u32))
}

fn coverage_summary_text(summary: CoverageSummary) -> String {
    format!(
        "{} lines · {} branches",
        coverage_percent_text(summary.line_percent()),
        coverage_percent_text(summary.branch_percent())
    )
}

fn coverage_summary_help(summary: CoverageSummary) -> String {
    format!(
        "{}/{} lines executed · {}/{} branches taken",
        summary.lines_hit, summary.lines_total, summary.branches_hit, summary.branches_total
    )
}

fn coverage_popover_row(label: &str, summary: CoverageSummary, k: &Kit) -> El {
    row()
        .w_full()
        .gap(8.0)
        .items_center()
        .help(coverage_summary_help(summary))
        .child(text(label).font(k.ty.small).color(k.c.text_muted).w(82.0))
        .child(
            text(coverage_summary_text(summary))
                .font(k.ty.small)
                .color(k.c.text_base)
                .max_lines(1)
                .truncate()
                .grow(1.0)
                .min_w(0.0),
        )
}

fn coverage_status_label(s: &App, k: &Kit) -> Option<(String, Color, String)> {
    let error = s.coverage_error();
    let Some(state) = &s.coverage else {
        return error.map(|message| {
            (
                "Coverage error".to_string(),
                k.c.danger.fg,
                format!("Coverage: {message} · Click for actions"),
            )
        });
    };
    if s.coverage_loading() {
        return Some((
            "Coverage…".to_string(),
            k.c.text_accent,
            "Loading coverage report · Click for actions".to_string(),
        ));
    }
    if !s.coverage_visible {
        return Some((
            "Coverage hidden".to_string(),
            k.c.text_faint,
            "Coverage overlay hidden · Click for coverage actions".to_string(),
        ));
    }
    let active = s
        .tabs
        .get(s.active)
        .and_then(|tab| state.report.file(&tab.rel).map(|file| (tab.rel.as_str(), file.summary())));
    let summary = active.map(|(_, summary)| summary).unwrap_or_else(|| state.report.summary());
    let pct = coverage_percent_text(summary.line_percent());
    let stale = active.is_some_and(|(rel, _)| s.coverage_is_stale(rel));
    let scope = if active.is_some() { "Active file" } else { "Workspace" };
    let (label, color) = if error.is_some() {
        (format!("Coverage {pct} !"), k.c.danger.fg)
    } else if stale {
        (format!("Coverage {pct} stale"), k.c.warning.fg)
    } else {
        (format!("Coverage {pct}"), k.c.text_muted)
    };
    let help = match error {
        Some(message) => format!("{scope}: {label} · {message} · Click for actions"),
        None if stale => format!("{scope}: {label} · Report predates this file · Click for actions"),
        None => format!("{scope}: {label} · Click for coverage actions"),
    };
    Some((label, color, help))
}

fn coverage_popover_overlay(s: &App, k: &Kit, win_w: f32, win_h: f32) -> El {
    if !s.coverage_popover_open {
        return el();
    }
    let width = (win_w - 24.0).clamp(280.0, 420.0);
    let error = s.coverage_error();
    let active_stale = s.coverage.as_ref().is_some_and(|state| {
        s.tabs
            .get(s.active)
            .is_some_and(|tab| state.report.file(&tab.rel).is_some() && s.coverage_is_stale(&tab.rel))
    });
    let mut card_h = 156.0_f32;
    if error.is_some() {
        card_h += 38.0;
    }
    if active_stale {
        card_h += 32.0;
    }
    if s.coverage.is_none() {
        card_h += 26.0;
    }
    card_h = card_h.min((win_h - 48.0).max(170.0));
    let x = (win_w - width - 12.0).max(12.0);
    let y = (win_h - 24.0 - 8.0 - card_h).max(12.0);
    let title = if s.coverage_loading() {
        "Coverage · loading…".to_string()
    } else {
        "Coverage".to_string()
    };
    let mut card = col()
        .key("coverage-popover")
        .role("dialog")
        .label("Coverage")
        .absolute(x, y)
        .w(width)
        .h(card_h)
        .padding(14.0)
        .gap(8.0)
        .radius(10.0)
        .fill(k.c.layer_01)
        .border(1.0, k.c.border_strong)
        .preserve_focus_on_press(true)
        .on_press(|_: &mut App| {})
        .on_escape(|s: &mut App, _tx: &mut Tx| s.close_coverage_popover())
        .child(
            row()
                .w_full()
                .items_center()
                .gap(8.0)
                .child(text(title).font(k.ty.ui_medium).color(k.c.text_base))
                .child(row().grow(1.0))
                .child(text("esc close").font(k.ty.small).color(k.c.text_faint)),
        );
    if let Some(state) = &s.coverage {
        card = card.child(
            text(state.label.clone())
                .key("coverage-report-path")
                .font(k.ty.small)
                .color(k.c.text_muted)
                .max_lines(1)
                .truncate()
                .help(state.path.display().to_string()),
        );
        let active = s
            .tabs
            .get(s.active)
            .and_then(|tab| state.report.file(&tab.rel).map(|file| (tab.rel.as_str(), file.summary())));
        if let Some((_, summary)) = active {
            card = card.child(coverage_popover_row("Active file", summary, k));
        } else {
            card = card.child(
                row()
                    .w_full()
                    .gap(8.0)
                    .items_center()
                    .child(text("Active file").font(k.ty.small).color(k.c.text_muted).w(82.0))
                    .child(text("No coverage data").font(k.ty.small).color(k.c.text_faint)),
            );
        }
        card = card.child(coverage_popover_row("Workspace", state.report.summary(), k));
        if active_stale {
            card = card.child(
                text("Active file changed since this report. Coverage may be stale.")
                    .key("coverage-stale-notice")
                    .font(k.ty.small)
                    .color(k.c.warning.fg)
                    .max_lines(2)
                    .wrap(),
            );
        }
    } else if s.coverage_loading() {
        card = card.child(
            text("Loading coverage report…")
                .font(k.ty.small)
                .color(k.c.text_muted),
        );
    } else {
        card = card.child(
            text("No coverage report loaded.")
                .font(k.ty.ui)
                .color(k.c.text_base),
        );
        card = card.child(
            text("Load an LCOV .info or Cobertura .xml report generated by your test tool.")
                .font(k.ty.small)
                .color(k.c.text_muted)
                .max_lines(2)
                .wrap(),
        );
    }
    if let Some(message) = error {
        card = card.child(
            text(message.to_string())
                .key("coverage-error")
                .font(k.ty.small)
                .color(k.c.danger.fg)
                .max_lines(2)
                .wrap(),
        );
    }
    card = card.child(row().grow(1.0));
    let load = Button::new("Load Report…")
        .variant(ButtonVariant::Outline)
        .control_size(ControlSize::Small)
        .on_press(|s: &mut App, _tx: &mut Tx| {
            s.close_coverage_popover();
            s.pick_coverage_report();
        })
        .build(k);
    let refresh = Button::new("Refresh")
        .variant(ButtonVariant::Ghost)
        .control_size(ControlSize::Small)
        .disabled(s.coverage_loading())
        .on_press(|s: &mut App, _tx: &mut Tx| s.refresh_coverage())
        .build(k);
    let toggle_label = if s.coverage_visible { "Hide overlay" } else { "Show overlay" };
    let toggle = Button::new(toggle_label)
        .variant(ButtonVariant::Ghost)
        .control_size(ControlSize::Small)
        .disabled(s.coverage.is_none())
        .on_press(|s: &mut App, _tx: &mut Tx| s.toggle_coverage_overlay())
        .build(k);
    let clear = Button::new("Clear")
        .variant(ButtonVariant::Ghost)
        .control_size(ControlSize::Small)
        .on_press(|s: &mut App, _tx: &mut Tx| s.clear_coverage())
        .build(k);
    card = card.child(
        row()
            .w_full()
            .gap(6.0)
            .items_center()
            .child(load)
            .child(refresh)
            .child(toggle)
            .child(clear),
    );
    col().key("coverage-scrim")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .on_press(|s: &mut App, _tx: &mut Tx| s.close_coverage_popover())
        .child(card)
}

fn status_bar(s: &App, k: &Kit) -> El {
    let mut left = row().gap(6.0).items_center().min_w(0.0).grow(1.0);
    if s.is_git {
        let branch_label = if s.branch.is_empty() {
            "detached".to_string()
        } else {
            format!("⎇ {}", short_label(&s.branch, 16))
        };
        left = left.child(status_pill(
            "status-branch",
            branch_label,
            k.c.text_muted,
            k,
            |s: &mut App, tx: &mut Tx| s.open_branches_palette(tx),
        ));
        let n = s.change_count();
        let (label, color) = if n == 0 && s.git_operation.in_progress() {
            (s.git_operation.label().to_string(), k.c.text_accent)
        } else if n == 0 {
            ("✓ clean".to_string(), k.c.text_faint)
        } else {
            (format!("{} change{}", n, if n == 1 { "" } else { "s" }), k.c.warning.fg)
        };
        left = left.child(status_pill("status-changes", label, color, k, |s: &mut App, _tx| {
            s.show_changes_view();
        }));
    }
    let (errs, warns, infos) = s.diagnostic_counts();
    if errs + warns + infos > 0 {
        let color = if errs > 0 {
            k.c.danger.fg
        } else if warns > 0 {
            k.c.warning.fg
        } else {
            k.c.info.fg
        };
        let mut parts = Vec::new();
        if errs > 0 {
            parts.push(format!("× {errs}"));
        }
        if warns > 0 {
            parts.push(format!("▲ {warns}"));
        }
        if infos > 0 {
            parts.push(format!("i {infos}"));
        }
        let label = parts.join("  ");
        left = left.child(status_pill(
            "status-problems",
            label,
            color,
            k,
            |s: &mut App, tx: &mut Tx| s.open_problems(tx),
        ));
    }
    if let Some((label, color, help)) = coverage_status_label(s, k) {
        left = left.child(
            row()
                .key("status-coverage")
                .h(18.0)
                .px(6.0)
                .radius(4.0)
                .center()
                .hover_fill(k.c.layer_03)
                .help(help)
                .on_press(|s: &mut App, _tx: &mut Tx| s.toggle_coverage_popover())
                .child(text(label).font(k.ty.small).color(color).max_lines(1)),
        );
    }
    if let Some(busy) = &s.git_busy {
        left = left.child(
            text(format!("Git: {busy}…"))
                .font(k.ty.small)
                .color(k.c.text_accent)
                .max_lines(1)
                .truncate()
                .grow(1.0)
                .min_w(0.0),
        );
    } else if let Some(error) = &s.git_error {
        left = left.child(
            row()
                .key("status-git-error")
                .grow(1.0)
                .min_w(0.0)
                .h(20.0)
                .px(6.0)
                .gap(6.0)
                .radius(4.0)
                .items_center()
                .hover_fill(k.c.layer_03)
                .help(format!("{} · Click for details", error.summary))
                .on_press(|s: &mut App, tx: &mut Tx| s.open_git_error(tx))
                .child(icon(&rune_kit::glyphs::WARNING, 12.0).color(k.c.danger.fg))
                .child(
                    text(error.summary.clone())
                        .key("status-git-error-summary")
                        .font(k.ty.small)
                        .color(k.c.danger.fg)
                        .max_lines(1)
                        .truncate()
                        .grow(1.0)
                        .min_w(0.0),
                )
                .child(
                    text("Details")
                        .key("status-git-error-details")
                        .font(k.ty.small)
                        .color(k.c.text_base)
                        .max_lines(1),
                ),
        );
    } else if let Some((msg, _)) = &s.status {
        left = left.child(
            text(msg.clone())
                .font(k.ty.small)
                .color(k.c.text_base)
                .max_lines(1)
                .truncate()
                .grow(1.0)
                .min_w(0.0),
        );
    }

    let mut right = row().gap(8.0).items_center();
    if !s.show_changes {
        if let Some(tab) = s.tabs.get(s.active) {
            let image_status = tab.kind == DocKind::Image
                || (tab.kind == DocKind::Svg && tab.view != ViewMode::Source);
            if image_status {
                let natural = s.image_natural_for(tab);
                if let Some([w, h]) = natural {
                    right = right.child(
                        text(format!(
                            "{} × {}",
                            dimension_label(w),
                            dimension_label(h)
                        ))
                        .key("status-image-dimensions")
                        .font(k.ty.small)
                        .color(k.c.text_muted),
                    );
                }
                if let Some(fmt) = image_format_for(&tab.rel) {
                    right = right.child(
                        text(fmt)
                            .key("status-image-format")
                            .font(k.ty.small)
                            .color(k.c.text_muted),
                    );
                }
                if let Some(natural) = natural {
                    let viewport = s.image_viewport(s.active_group);
                    let resolved = tab.image_view.resolve(
                        natural,
                        viewport,
                        crate::image_view::FIT_PADDING,
                    );
                    let pct = (resolved.scale * 100.0).round().clamp(0.0, 1600.0) as u32;
                    let label = if tab.image_view.is_fit() {
                        format!("Fit ({pct}%)")
                    } else {
                        format!("{pct}%")
                    };
                    right = right.child(
                        row()
                            .key("status-image-zoom")
                            .help("Image zoom: ⌘0 fit · ⌘1 100% · ⌘+ / ⌘− step")
                            .child(text(label).font(k.ty.small).color(k.c.text_muted)),
                    );
                }
            } else {
            let body_text = tab.edit.text.as_str();
            let (sel_start, sel_end) = tab.edit.range();
            let pos = sel_end.min(body_text.len());
            let line0 = tab.edit.line_of_byte(pos);
            let line_start = tab.edit.line_range(line0).start;
            let col = body_text[line_start..pos].chars().count() + 1;
            let lines = body_text.split('\n').count().max(1);
            let lang = match tab.kind {
                DocKind::Markdown => "Markdown",
                DocKind::Mermaid => "Mermaid",
                DocKind::Svg => "SVG",
                DocKind::Image => "Image",
                DocKind::Code => language_for(&tab.rel).unwrap_or("Code"),
                DocKind::Text => "Plain text",
            };
            let selected = body_text[sel_start.min(body_text.len())..sel_end.min(body_text.len())]
                .chars()
                .count();
            let eol = if body_text.contains("\r\n") { "CRLF" } else { "LF" };
            right = right
                .child(status_pill(
                    "status-cursor",
                    format!("Ln {}, Col {}", line0 + 1, col),
                    k.c.text_muted,
                    k,
                    |s: &mut App, tx: &mut Tx| s.open_goto_line_prompt(tx),
                ))
                .child(text(format!("{lines} lines")).font(k.ty.small).color(k.c.text_faint))
                .child(text(eol).font(k.ty.small).color(k.c.text_faint));
            if selected > 0 {
                right = right.child(
                    text(format!("{selected} selected")).font(k.ty.small).color(k.c.text_muted),
                );
            }
            let indent_label = if s.use_tabs {
                format!("Tabs: {}", s.indent_width)
            } else {
                format!("Spaces: {}", s.indent_width)
            };
            right = right
                .child(text(indent_label).font(k.ty.small).color(k.c.text_faint))
                .child(text(lang).font(k.ty.small).color(k.c.text_muted))
                .child(text("UTF-8").font(k.ty.small).color(k.c.text_faint));
            if tab.kind == DocKind::Code {
                if let Some(lsp_lang) = lsp::LspManager::language_for_rel(&tab.rel) {
                    let (label, color) = if s.lsp.is_ready(lsp_lang) {
                        (format!("LSP {lsp_lang}"), k.c.text_accent)
                    } else if s.lsp_unavailable.contains_key(lsp_lang) {
                        ("LSP off".to_string(), k.c.text_faint)
                    } else if s.lsp_enabled() {
                        ("LSP …".to_string(), k.c.text_faint)
                    } else {
                        (String::new(), k.c.text_faint)
                    };
                    if !label.is_empty() {
                        right = right.child(text(label).font(k.ty.small).color(color).max_lines(1));
                    }
                }
            }
            }
        }
    }
    let font_label = if (s.font_size.fract()).abs() < 0.01 {
        format!("{} pt", s.font_size.round() as i32)
    } else {
        format!("{:.1} pt", s.font_size)
    };
    right = right.child(
        row().key("status-auto-save-wrap").help("Toggle auto save after 1s idle").child(status_pill(
            "status-auto-save",
            "Auto Save".to_string(),
            if s.auto_save { k.c.text_accent } else { k.c.text_faint },
            k,
            |s: &mut App, _tx| s.toggle_auto_save(),
        )),
    );
    right = right
        .child(status_pill("font-dec", "A−".to_string(), k.c.text_muted, k, |s: &mut App, _tx| {
            s.adjust_font(-1.0)
        }))
        .child(text(font_label).font(k.ty.small).color(k.c.text_faint))
        .child(status_pill("font-inc", "A+".to_string(), k.c.text_muted, k, |s: &mut App, _tx| {
            s.adjust_font(1.0)
        }));
    row()
        .key("status-bar")
        .w_full()
        .h(24.0)
        .px(10.0)
        .gap(8.0)
        .items_center()
        .fill(k.c.layer_01)
        .child(left)
        .child(right)
}

fn shortcuts_overlay(_s: &App, k: &Kit, win_h: f32) -> El {
    let groups: &[(&str, &[(&str, &str)])] = &[
        (
            "Files & tabs",
            &[
                ("⌘P", "Jump to file"),
                ("⌘⇧P / F1", "Command palette"),
                ("⌘/", "Toggle line comment"),
                ("⌥↑ / ⌥↓", "Move line up / down"),
                ("⇧⌥↑ / ⇧⌥↓", "Copy line up / down"),
                ("⇧⌘K", "Delete line"),
                ("⌘T", "Go to symbol in workspace"),
                ("⌘N / ⌘⇧N", "New file / folder"),
                ("F2 / ⌘⌫", "Rename symbol or tree row / move to Trash"),
                ("⌘S / ⌘⇧S", "Save / save as"),
                ("⌥⌘S", "Save all"),
                ("⌘W / ⌘⇧T", "Close tab / reopen closed tab"),
                ("⌘1 … ⌘9", "Switch to tab"),
                ("Ctrl+Tab", "Next tab"),
                ("Ctrl+Shift+Tab", "Previous tab"),
            ],
        ),
        (
            "Find & navigate",
            &[
                ("⌘F / ⌥⌘F", "Find / find and replace"),
                ("⌘⇧F", "Search in files"),
                ("Ctrl+G", "Go to line (line or line:column)"),
                ("⇧⌘O", "Go to symbol in file"),
                ("F12 / ⇧F12", "Go to definition / find all references"),
                ("⌃- / ⌃⇧-", "Go back / forward (⌥←/→ on Windows/Linux)"),
                ("Ctrl+Space", "Trigger completion popup"),
                ("⌘I", "Show hover / type info"),
                ("⌘.", "Quick fix at caret"),
                ("⇧⌥⌘F", "Format document"),
                ("F8 / ⇧F8", "Next / previous problem"),
                ("⇧⌘M", "Show Problems"),
                ("↵ / ⇧↵", "Next / previous match"),
                ("⌘⇧E", "Focus file explorer"),
                ("Esc", "Close dialog, find bar or diff filter"),
            ],
        ),
        (
            "View & git",
            &[
                ("⌘B", "Toggle sidebar"),
                ("⌥⌘[ / ⌥⌘]", "Fold / unfold region at cursor"),
                ("⌘⇧G", "Working-tree changes"),
                ("⌘R", "Reload workspace"),
                ("⌘+ / ⌘− / ⌘0 / ⌘1", "Font size (text) · image zoom in/out/fit/100%"),
                ("⌘⏎", "Commit staged changes"),
                ("j / k", "Next / previous diff hunk"),
            ],
        ),
    ];
    let key_col_w = if cfg!(target_os = "macos") { 140.0 } else { 250.0 };
    let card_w = if cfg!(target_os = "macos") { 660.0 } else { 780.0 };
    let mut list = col().w_full().gap(14.0);
    for (heading, rows) in groups {
        let mut section = col().w_full().gap(4.0).child(
            text(*heading).font(TextStyle::new(11.0, 650.0)).color(k.c.text_faint),
        );
        for (keys, what) in *rows {
            section = section.child(
                row()
                    .w_full()
                    .h(24.0)
                    .gap(12.0)
                    .items_center()
                    .child(
                        row()
                            .w(key_col_w)
                            .h(22.0)
                            .px(6.0)
                            .radius(5.0)
                            .center()
                            .fill(k.c.layer_02)
                            .border(1.0, k.c.border_weak)
                            .child(
                                text(key_label(keys))
                                    .font(k.ty.mono)
                                    .color(k.c.text_base)
                                    .max_lines(1)
                                    .truncate(),
                            ),
                    )
                    .child(text(*what).font(k.ty.ui).color(k.c.text_muted).max_lines(1).truncate()),
            );
        }
        list = list.child(section);
    }
    let shortcuts_top = (win_h * 0.095).clamp(16.0, 72.0);
    let shortcuts_list_h = ((win_h - shortcuts_top - 24.0) - 36.0 - 46.0).clamp(140.0, 500.0);
    let card = col()
        .key("shortcuts-card")
        .role("dialog")
        .label("Keyboard shortcuts")
        .modal_tx(true, |s: &mut App, _tx: &mut Tx| s.shortcuts_open = false)
        .w(card_w)
        .padding(18.0)
        .gap(12.0)
        .radius(12.0)
        .fill(k.c.layer_01)
        .border(1.0, k.c.border_strong)
        .preserve_focus_on_press(true)
        .on_background_press(|_: &mut App| {})
        .child(
            row()
                .w_full()
                .items_center()
                .child(text("Keyboard shortcuts").font(k.ty.ui_medium).color(k.c.text_base).grow(1.0))
                .child(
                    row().key("shortcuts-close").child(
                        Button::new("Close")
                            .variant(ButtonVariant::Ghost)
                            .control_size(ControlSize::Small)
                            .on_press(|s: &mut App| s.shortcuts_open = false)
                            .build(k),
                    ),
                ),
        )
        .child(
            col()
                .w_full()
                .max_h(shortcuts_list_h)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(list)
                .scroll_bar(k),
        );
    col()
        .key("shortcuts-scrim")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .items_center()
        .pt(shortcuts_top)
        .fill(k.c.scrim)
        .on_press(|s: &mut App| s.shortcuts_open = false)
        .child(card)
}

/// Minimal virtual-window scroll: keeps `selected` visible using the previous window start so
/// hover doesn't shift rows out from under the pointer.
fn list_window_start(current: usize, selected: usize, total: usize, visible: usize) -> usize {
    if total <= visible || visible == 0 {
        return 0;
    }
    let max_start = total - visible;
    let cur = current.min(max_start);
    let sel = selected.min(total - 1);
    if sel < cur {
        sel
    } else if sel >= cur + visible {
        sel + 1 - visible
    } else {
        cur
    }
}

fn palette_overlay(s: &App, k: &Kit, win_w: f32, win_h: f32) -> El {
    let Some(p) = &s.palette else { return el(); };
    let rows = palette_rows(s);
    let placeholder = match p.kind {
        PaletteKind::Files => "Jump to file…".to_string(),
        PaletteKind::Commands => "Run a command…".to_string(),
        PaletteKind::Branches => "Checkout branch…".to_string(),
        PaletteKind::RebaseInteractive => "Rebase current branch onto…".to_string(),
        PaletteKind::RenameBranch => "Rename branch…".to_string(),
        PaletteKind::DeleteBranch => "Delete branch…".to_string(),
        PaletteKind::PullMode => "Select pull strategy…".to_string(),
        PaletteKind::Symbols => "Go to symbol in file…".to_string(),
        PaletteKind::WorkspaceSymbols => "Go to symbol in workspace…".to_string(),
        PaletteKind::Locations => "Go to location…".to_string(),
        PaletteKind::OpenTabs => "Switch to open tab…".to_string(),
        PaletteKind::Recent => "Open recent file or folder…".to_string(),
        PaletteKind::FileCompare => s.compare_file_rel.as_deref().map_or_else(
            || "Compare file with commit…".to_string(),
            |rel| format!("Search commits for {rel}…"),
        ),
        PaletteKind::QuickFixes => {
            if s.organize_imports_active() {
                "Select organize imports action…".to_string()
            } else if s.source_actions_active() {
                "Select source action…".to_string()
            } else {
                "Select a quick fix…".to_string()
            }
        }
    };
    let input = TextInput::new(&p.query)
        .placeholder(placeholder.clone())
        .label(placeholder.clone())
        .width(None)
        .on_edit(|s: &mut App| -> &mut rune::TextEdit {
            &mut s.palette.as_mut().expect("palette open").query
        })
        .on_change(|s: &mut App, _| {
            if let Some(p) = &mut s.palette {
                p.sel = 0;
            }
        })
        .on_key_preview(|s: &mut App, ev: &rune::KeyEvent, tx: &mut Tx| palette_key(s, ev, tx))
        .build(k);

    let sel = p.sel.min(rows.len().saturating_sub(1));
    let mut list = col().key("palette-list").w_full().gap(2.0);
    if rows.is_empty() {
        let empty_label = if matches!(
            p.kind,
            PaletteKind::Branches
                | PaletteKind::RebaseInteractive
                | PaletteKind::RenameBranch
                | PaletteKind::DeleteBranch
        ) {
            "No branches".to_string()
        } else if p.kind == PaletteKind::Symbols {
            "No symbols".to_string()
        } else if p.kind == PaletteKind::PullMode {
            "No pull strategies".to_string()
        } else if p.kind == PaletteKind::WorkspaceSymbols {
            if s.workspace_symbols_pending {
                "Indexing symbols…".to_string()
            } else if let Some(err) = &s.workspace_symbols_error {
                err.clone()
            } else {
                "No workspace symbols".to_string()
            }
        } else if p.kind == PaletteKind::Locations {
            "No locations".to_string()
        } else if p.kind == PaletteKind::OpenTabs {
            "No open tabs".to_string()
        } else if p.kind == PaletteKind::Recent {
            "No recent files or folders".to_string()
        } else if p.kind == PaletteKind::FileCompare {
            if p.query.text.trim().is_empty() {
                "No commits found for this file".to_string()
            } else {
                "No matching commits".to_string()
            }
        } else if p.kind == PaletteKind::QuickFixes {
            if s.organize_imports_active() {
                "No organize imports actions".to_string()
            } else if s.source_actions_active() {
                "No source actions".to_string()
            } else {
                "No quick fixes".to_string()
            }
        } else {
            "No matches".to_string()
        };
        list = list.child(
            row()
                .h(36.0)
                .px(10.0)
                .items_center()
                .child(text(empty_label).font(k.ty.ui).color(k.c.text_muted)),
        );
    }
    const MAX_ROWS: usize = 12;
    let max_rows = (((win_h - 88.0 - 130.0) / 36.0).floor() as usize).clamp(3, MAX_ROWS);
    let start = list_window_start(s.palette_start.get(), sel, rows.len(), max_rows);
    s.palette_start.set(start);
    if rows.len() > max_rows {
        list = list.child(
            text(format!("{}–{} of {}", start + 1, (start + max_rows).min(rows.len()), rows.len()))
                .font(k.ty.small)
                .color(k.c.text_faint)
                .px(10.0),
        );
    }
    for (i, item) in rows.iter().enumerate().skip(start).take(max_rows) {
        let active = i == sel;
        let leading_icon: Option<&'static rune::Icon> = match item {
            PaletteRow::File { rel } => Some(file_icon(rel)),
            PaletteRow::RecentFile { path } => Some(file_icon(path)),
            PaletteRow::RecentFolder { .. } => Some(&rune_kit::glyphs::FOLDER),
            _ => None,
        };
        let (title, meta) = match item {
            PaletteRow::File { rel } => (rel.clone(), "file".to_string()),
            PaletteRow::RecentFile { path } => recent_row_display(path, false),
            PaletteRow::RecentFolder { path } => recent_row_display(path, true),
            PaletteRow::Command { shortcut, .. } => {
                let label = match item {
                    PaletteRow::Command { label, .. } => label,
                    _ => "",
                };
                (label.to_string(), key_label(shortcut))
            }
            PaletteRow::Branch { name, current, remote } => (
                if *current {
                    format!("● {name}")
                } else if *remote {
                    format!("↗ {name}")
                } else {
                    name.clone()
                },
                if *current {
                    "current".to_string()
                } else if *remote {
                    "remote".to_string()
                } else {
                    String::new()
                },
            ),
            PaletteRow::PullMode { mode, current } => (
                if *current { format!("● {}", mode.label()) } else { mode.label().to_string() },
                if *current { "current".to_string() } else { String::new() },
            ),
            PaletteRow::Symbol(sym) => (
                sym.name.clone(),
                format!("{} · Ln {}", sym.kind.label(), sym.line + 1),
            ),
            PaletteRow::WorkspaceSymbol { rel, symbol } => (
                symbol.name.clone(),
                format!("{} · {}:{}", symbol.kind.label(), rel, symbol.line + 1),
            ),
            PaletteRow::Location { rel, line, col, preview } => (
                format!("{}:{}:{}", rel, line + 1, col + 1),
                preview.clone(),
            ),
            PaletteRow::Tab { rel, current, .. } => (
                if *current { format!("● {rel}") } else { rel.clone() },
                if *current { "current".to_string() } else { String::new() },
            ),
            PaletteRow::QuickFix { title, preferred, .. } => (
                if *preferred { format!("★ {title}") } else { title.clone() },
                if s.organize_imports_active() || s.source_actions_active() {
                    "source action".to_string()
                } else if *preferred {
                    "preferred".to_string()
                } else {
                    "quick fix".to_string()
                },
            ),
            PaletteRow::Commit { short, subject, author, date, .. } => (
                format!("{short}  {subject}"),
                format!("{author} · {date}"),
            ),
        };
        let click_item = item.clone();
        let mut row_el = row()
                .key(format!("palette-row-{i}"))
                .w_full()
                .h(34.0)
                .px(10.0)
                .gap(8.0)
                .items_center()
                .radius(6.0)
                .cursor(Cursor::Pointer)
                .fill(if active { k.c.layer_03 } else { Color::TRANSPARENT })
                .on_press(move |s: &mut App, tx: &mut Tx| {
                    crate::app::run_palette_row(s, click_item.clone(), tx);
                })
                .on_hover_change(move |s: &mut App, inside, _tx: &mut Tx| {
                    if inside {
                        s.set_palette_selected(i);
                    }
                });
        if let Some(glyph) = leading_icon {
            row_el = row_el.child(icon(glyph, 13.0).color(if active { k.c.text_muted } else { k.c.text_faint }));
        }
        list = list.child(
            row_el
                .child(
                    text(title)
                        .font(k.ty.ui)
                        .color(if active { k.c.text_base } else { k.c.text_muted })
                        .max_lines(1)
                        .truncate()
                        .grow(1.0)
                        .min_w(0.0),
                )
                .child(
                    text(meta)
                        .font(k.ty.small)
                        .color(k.c.text_faint)
                        .max_lines(1)
                        .truncate()
                        .max_w(((win_w - 32.0).clamp(320.0, 620.0) * 0.42).clamp(100.0, 260.0)),
                ),
        );
    }

    let open_label = if p.kind == PaletteKind::FileCompare { "↵ compare" } else { "↵ open" };
    let footer = row()
        .w_full()
        .px(6.0)
        .gap(12.0)
        .items_center()
        .child(text("↑↓ navigate").font(k.ty.small).color(k.c.text_faint))
        .child(text(open_label).font(k.ty.small).color(k.c.text_faint))
        .child(text("esc close").font(k.ty.small).color(k.c.text_faint));

    let card_w = 620.0_f32.min((win_w - 32.0).max(320.0));
    let card = col()
        .key("palette-card")
        .role("dialog")
        .label(placeholder)
        .modal_tx(true, |s: &mut App, tx: &mut Tx| s.close_palette(tx))
        .w(card_w)
        .padding(10.0)
        .gap(8.0)
        .radius(12.0)
        .fill(k.c.layer_01)
        .border(1.0, k.c.border_strong)
        .preserve_focus_on_press(true)
        .on_background_press(|_: &mut App| {})
        .on_wheel(|s: &mut App, ev, _tx: &mut Tx| {
            if ev.dy > 0.0 {
                s.move_palette_selection(1);
            } else if ev.dy < 0.0 {
                s.move_palette_selection(-1);
            }
            true
        })
        .child(el().key("palette-input").w_full().child(input))
        .child(list)
        .child(footer);

    col()
        .key("palette-scrim")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .items_center()
        .pt(88.0)
        .fill(k.c.scrim)
        .on_press(|s: &mut App, tx: &mut Tx| s.close_palette(tx))
        .child(card)
}

/// Bounds for floating overlays: stay inside the active editor area when available, otherwise
/// inside the window margins below the top bar and above the status bar.
fn overlay_bounds(rect: [f32; 4], win_w: f32, win_h: f32) -> (f32, f32, f32, f32) {
    let win_l = 8.0_f32;
    let win_t = 48.0_f32;
    let win_r = (win_w - 8.0).max(win_l + 80.0);
    let win_b = (win_h - 30.0).max(win_t + 40.0);
    if rect[2] > 80.0 && rect[3] > 60.0 {
        let l = (rect[0] + 6.0).max(win_l);
        let t = (rect[1] + 6.0).max(win_t);
        let r = (rect[0] + rect[2] - 6.0).min(win_r);
        let b = (rect[1] + rect[3] - 6.0).min(win_b);
        if r - l > 80.0 && b - t > 40.0 {
            return (l, t, r, b);
        }
    }
    (win_l, win_t, win_r, win_b)
}

/// Floating hover card with Markdown type/docs from the language server, anchored near the
/// hovered byte and non-focusing so typing/Escape stay in the editor.
fn hover_overlay(s: &App, k: &Kit, win_w: f32, win_h: f32) -> El {
    let Some(hover) = &s.hover else { return el(); };
    let g = hover.group;
    let gi = g.index();
    let line_height = (s.font_size * 1.55).round().max(1.0);
    let tab = s.active_tab_in(g);
    let snap = tab.and_then(|t| t.layout.snapshot());
    let local = tab.and_then(|t| t.layout.position_for_byte(hover.anchor_byte));
    let text_rect = tab.and_then(|t| t.layout.text_rect());
    let row_h = snap
        .as_ref()
        .and_then(|s| s.visual_row_for_byte(hover.anchor_byte))
        .map(|r| r.height)
        .filter(|h| h.is_finite() && *h > 0.0)
        .unwrap_or(line_height);
    let rect = s.editor_rects[gi];
    let (anchor_x, anchor_y) = match (local, text_rect) {
        (Some([x, y]), Some([rx, ry, rw, rh])) if rw > 0.0 && rh > 0.0 => (rx + x, ry + y),
        _ => {
            let scroll = tab.map(|t| t.layout.scroll_offset()).unwrap_or([0.0, 0.0]);
            let x = rect[0] + 62.0 + local.map(|p| p[0]).unwrap_or(0.0) - scroll[0];
            let y = rect[1] + 12.0 + local.map(|p| p[1]).unwrap_or(0.0) - scroll[1];
            (x, y)
        }
    };
    // Do not pin an off-screen card to the edge while its anchored line is scrolled away.
    let visible_top = rect[1].max(48.0);
    let visible_bottom = (rect[1] + rect[3]).min(win_h - 30.0);
    if anchor_y + row_h <= visible_top || anchor_y >= visible_bottom {
        return el();
    }
    let (left, top, right, bottom) = overlay_bounds(rect, win_w, win_h);
    let width = 480.0_f32.min((right - left).max(200.0));
    let max_body_h = (bottom - top - 42.0).clamp(48.0, 240.0);
    // Estimate wrapped markdown height from line lengths so the card reserves enough room;
    // the inner viewport scrolls any remainder.
    let content_w = (width - 28.0).max(60.0);
    let char_w = (k.ty.ui.size * 0.55).max(4.5);
    let est_lines: usize = hover
        .markdown
        .lines()
        .map(|line| {
            let w = line.chars().count() as f32 * char_w;
            (w / content_w).ceil().max(1.0) as usize
        })
        .sum::<usize>()
        .max(1);
    let body_h = (est_lines as f32 * (k.ty.ui.size * 1.55).max(16.0) + 12.0).clamp(48.0, max_body_h);
    let total_h = body_h + 42.0;
    let x = (anchor_x - 12.0).clamp(left, (right - width).max(left));
    // Place below or above the hovered visual row, never over the row itself when space allows.
    let below = anchor_y + row_h + 6.0;
    let above = anchor_y - total_h - 6.0;
    let space_below = bottom - below;
    let space_above = anchor_y - 6.0 - top;
    let y = if space_below >= total_h {
        below
    } else if space_above >= total_h {
        above
    } else if space_below >= space_above {
        below.min(bottom - total_h)
    } else {
        above.max(top)
    }
    .clamp(top, (bottom - total_h).max(top));
    let style = MarkdownStyle::from_kit(k).diagram_max_width((width - 28.0).max(40.0));
    let content = Markdown::new(hover.markdown.clone())
        .key("hover-content")
        .style(style)
        .selectable(true)
        .link_targets(is_openable_link)
        .on_link_tx(open_markdown_link)
        .build(k);
    col()
        .key("hover-popup")
        .absolute(x, y)
        .w(width)
        .h(total_h)
        .padding(10.0)
        .gap(4.0)
        .radius(8.0)
        .fill(k.c.layer_02)
        .border(1.0, k.c.border_strong)
        .preserve_focus_on_press(true)
        .on_hover_change(move |s: &mut App, inside, tx: &mut Tx| {
            s.hover_popup_hovered(g, inside, tx);
        })
        .on_press(|_: &mut App| {})
        .child(
            col()
                .key("hover-scroll")
                .w_full()
                .h(body_h)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(content)
                .scroll_bar(k),
        )
        .child(text("esc close").font(k.ty.small).color(k.c.text_faint))
}

/// Accent colour for a completion kind badge. Uses palette roles that stay legible in both
/// themes instead of raw palette colours.
fn completion_kind_color(k: &Kit, kind: crate::app::CompletionKind) -> Color {
    use crate::app::CompletionKind as Kind;
    match kind {
        Kind::Snippet => k.c.success.fg,
        Kind::Keyword => k.c.warning.fg,
        Kind::Symbol => k.c.text_accent,
        Kind::Word => k.c.text_muted,
        Kind::Lsp(label) => match label {
            "fn" | "method" | "function" => k.c.text_accent,
            "keyword" | "operator" => k.c.warning.fg,
            "snippet" => k.c.success.fg,
            "type" | "class" | "interface" | "struct" | "enum" | "module" | "file" | "folder"
            | "const" => k.c.info.fg,
            _ => k.c.text_muted,
        },
    }
}

/// Floating completion list anchored just below the caret in the focused editor. It is rendered
/// as a root layer so the CodeEditor keeps focus and its key handler can navigate/accept.
fn completion_overlay(s: &App, k: &Kit, win_w: f32, win_h: f32) -> El {
    let Some(state) = &s.completion else { return el(); };
    if state.items.is_empty() {
        return el();
    }
    let g = state.group;
    let gi = g.index();
    let line_height = (s.font_size * 1.55).round().max(1.0);
    let tab = s.active_tab_in(g);
    let caret = tab.map(|t| t.edit.focus).unwrap_or(0);
    let local = tab.and_then(|t| t.layout.position_for_byte(caret));
    let start_local = tab.and_then(|t| t.layout.position_for_byte(state.start));
    let text_rect = tab.and_then(|t| t.layout.text_rect());
    let rect = s.editor_rects[gi];
    let (anchor_x, anchor_y) = match (local, text_rect) {
        (Some([_, y]), Some([rx, ry, rw, rh])) if rw > 0.0 && rh > 0.0 => {
            let x = start_local.map(|p| p[0]).unwrap_or(0.0);
            (rx + x, ry + y)
        }
        _ => {
            let scroll_y = tab.map(|t| t.layout.scroll_offset()[1]).unwrap_or(0.0);
            let x = rect[0] + 62.0 + start_local.map(|p| p[0]).unwrap_or(0.0);
            let y = rect[1] + 12.0 + local.map(|p| p[1]).unwrap_or(0.0) - scroll_y;
            (x, y)
        }
    };
    const ROW_H: f32 = 28.0;
    const MAX_ROWS: usize = 10;
    const FOOTER_H: f32 = 24.0;
    const PADDING: f32 = 4.0;
    let (left, top, right, bottom) = overlay_bounds(rect, win_w, win_h);
    let popup_w = 430.0_f32.min((right - left).max(1.0));
    let kind_w = if popup_w < 300.0 { 50.0 } else { 62.0 };
    let detail_w = ((popup_w - 30.0) * 0.30).clamp(36.0, 132.0);
    let total = state.items.len();
    let sel = state.selected.min(total - 1);
    let selected_item = &state.items[sel];
    let doc = selected_item
        .documentation
        .as_deref()
        .map(str::trim)
        .filter(|d| !d.is_empty());
    let avail_h = (bottom - top - 8.0).max(ROW_H + FOOTER_H + PADDING * 2.0);
    let doc_candidate = match doc {
        Some(doc) => {
            let content_w = (popup_w - 24.0).max(60.0);
            let char_w = (k.ty.small.size * 0.55).max(4.0);
            let line_h = (k.ty.small.size * 1.5).max(15.0);
            let lines: usize = doc
                .lines()
                .take(8)
                .map(|line| {
                    let w = line.chars().count() as f32 * char_w;
                    (w / content_w).ceil().max(1.0) as usize
                })
                .sum::<usize>()
                .clamp(1, 5);
            (lines as f32 * line_h + 8.0).clamp(32.0, 92.0)
        }
        None => 0.0,
    };
    // Reserve a potential overflow header while deciding how many rows fit; a list that ends
    // up fitting all rows simply omits the header and gains that space back.
    let provisional_header = if total > 1 { 18.0 } else { 0.0 };
    let rows_budget =
        avail_h - PADDING * 2.0 - FOOTER_H - provisional_header - doc_candidate - 16.0;
    let max_rows_by_height =
        ((rows_budget / (ROW_H + 1.0)).floor() as usize).clamp(1, MAX_ROWS);
    let show = total.min(max_rows_by_height);
    let header_h = if total > show && avail_h >= PADDING * 2.0 + FOOTER_H + ROW_H + 18.0 {
        18.0
    } else {
        0.0
    };
    let list_h = show as f32 * ROW_H + show.saturating_sub(1) as f32;
    let max_doc_h = (avail_h - PADDING * 2.0 - FOOTER_H - header_h - list_h - 16.0).max(0.0);
    let doc_h = if doc_candidate > 0.0 && max_doc_h >= 28.0 {
        doc_candidate.min(max_doc_h)
    } else {
        0.0
    };
    let doc_section_h = if doc_h > 0.0 { doc_h + 15.0 } else { 0.0 };
    let height = PADDING * 2.0 + header_h + list_h + doc_section_h + FOOTER_H;
    let start = list_window_start(s.completion_start.get(), sel, total, show);
    s.completion_start.set(start);
    let x = anchor_x.clamp(left, (right - popup_w).max(left));
    let below = anchor_y + line_height + 4.0;
    let above = anchor_y - height - 4.0;
    let y = if below + height <= bottom || above < top {
        below.min((bottom - height).max(top)).max(top)
    } else {
        above.clamp(top, (bottom - height).max(top))
    };
    let mut popup = col()
        .key("completion-popup")
        .absolute(x, y)
        .w(popup_w)
        .h(height)
        .padding(PADDING)
        .radius(8.0)
        .fill(k.c.layer_02)
        .border(1.0, k.c.border_strong)
        .preserve_focus_on_press(true)
        .on_press(|_: &mut App| {});
    if header_h > 0.0 {
        popup = popup.child(
            row()
                .key("completion-header")
                .w_full()
                .h(header_h)
                .px(8.0)
                .items_center()
                .child(
                    text(format!(
                        "{}–{} of {}",
                        start + 1,
                        (start + show).min(total),
                        total
                    ))
                    .key("completion-header-label")
                    .font(k.ty.small)
                    .color(k.c.text_faint)
                    .max_lines(1)
                    .truncate(),
                ),
        );
    }
    let mut list = col()
        .key("completion-list")
        .w_full()
        .gap(1.0)
        .on_wheel(|s: &mut App, ev, _tx: &mut Tx| {
            if ev.dy > 0.0 {
                s.move_completion(1);
            } else if ev.dy < 0.0 {
                s.move_completion(-1);
            }
            true
        });
    for (i, item) in state.items.iter().enumerate().skip(start).take(show) {
        let active = i == sel;
        let kind_color = completion_kind_color(k, item.kind);
        let raw_detail = item.detail.trim();
        let detail_text = if item.deprecated {
            if raw_detail.is_empty() {
                "deprecated".to_string()
            } else {
                format!("deprecated · {raw_detail}")
            }
        } else {
            raw_detail.to_string()
        };
        let row_bg = if active {
            k.alpha(k.c.text_accent, if k.dark { 0.24 } else { 0.15 })
        } else {
            Color::TRANSPARENT
        };
        let label_color = if item.deprecated {
            k.c.text_faint
        } else if active {
            k.c.text_base
        } else {
            k.c.text_muted
        };
        list = list.child(
            row()
                .key(format!("completion-row-{i}"))
                .w_full()
                .h(ROW_H)
                .pl(4.0)
                .pr(8.0)
                .gap(7.0)
                .items_center()
                .radius(5.0)
                .cursor(Cursor::Pointer)
                .fill(row_bg)
                .on_press(move |s: &mut App, tx: &mut Tx| {
                    if s.accept_completion_at(i) {
                        s.note_edit(tx);
                        s.focus_editor(tx);
                    }
                })
                .on_hover_change(move |s: &mut App, inside, _tx: &mut Tx| {
                    if inside {
                        s.set_completion_selected(i);
                    }
                })
                .child(
                    el()
                        .w(2.0)
                        .h(ROW_H - 10.0)
                        .radius(1.0)
                        .fill(if active { k.c.text_accent } else { Color::TRANSPARENT }),
                )
                .child(
                    row()
                        .key(format!("completion-kind-{i}"))
                        .w(kind_w)
                        .h(18.0)
                        .radius(4.0)
                        .center()
                        .fill(k.alpha(kind_color, if active { 0.26 } else { 0.13 }))
                        .child(
                            text(item.kind.label())
                                .font(k.ty.small)
                                .color(kind_color)
                                .max_lines(1)
                                .truncate(),
                        ),
                )
                .child(
                    text(item.label.clone())
                        .font(k.ty.ui)
                        .color(label_color)
                        .max_lines(1)
                        .truncate()
                        .grow(1.0)
                        .min_w(0.0),
                )
                .child(
                    text(detail_text)
                        .key(format!("completion-detail-{i}"))
                        .font(k.ty.small)
                        .color(if item.deprecated { k.c.warning.fg } else { k.c.text_faint })
                        .max_lines(1)
                        .truncate()
                        .max_w(detail_w),
                ),
        );
    }
    popup = popup.child(list);
    if let Some(doc) = doc.filter(|_| doc_h > 0.0) {
        let style = MarkdownStyle::from_kit(k).diagram_max_width((popup_w - 24.0).max(40.0));
        popup = popup.child(
            col()
                .key("completion-doc-section")
                .w_full()
                .px(8.0)
                .pt(5.0)
                .pb(4.0)
                .gap(5.0)
                .child(el().w_full().h(1.0).fill(k.c.border_weak))
                .child(
                    col()
                        .key("completion-doc")
                        .w_full()
                        .h(doc_h)
                        .scroll(ScrollSpec { stick_bottom: false })
                        .child(
                            Markdown::new(doc.to_string())
                                .key("completion-doc-content")
                                .style(style)
                                .link_targets(is_openable_link)
                                .on_link_tx(open_markdown_link)
                                .build(k),
                        )
                        .scroll_bar(k),
                ),
        );
    }
    popup.child(
        row()
            .key("completion-footer")
            .w_full()
            .h(FOOTER_H)
            .px(8.0)
            .items_center()
            .min_w(0.0)
            .child(
                text("↑↓ move · ↵/tab accept · esc close")
                    .font(k.ty.small)
                    .color(k.c.text_faint)
                    .max_lines(1)
                    .truncate(),
            ),
    )
}

/// Parameter hints anchored under the caret; non-focusing so typing stays in the editor.
/// Long signatures wrap inside the active editor pane instead of overflowing it.
fn signature_overlay(s: &App, k: &Kit, win_w: f32, win_h: f32) -> El {
    let Some(sig) = &s.signature else { return el(); };
    let g = s.active_group;
    let gi = g.index();
    let line_height = (s.font_size * 1.55).round().max(1.0);
    let tab = s.active_tab_in(g);
    let caret = tab.map(|t| t.edit.focus).unwrap_or(0);
    let local = tab.and_then(|t| t.layout.position_for_byte(caret));
    let text_rect = tab.and_then(|t| t.layout.text_rect());
    let rect = s.editor_rects[gi];
    let (anchor_x, anchor_y) = match (local, text_rect) {
        (Some([x, y]), Some([rx, ry, rw, rh])) if rw > 0.0 && rh > 0.0 => (rx + x, ry + y),
        _ => {
            let scroll_y = tab.map(|t| t.layout.scroll_offset()[1]).unwrap_or(0.0);
            let x = rect[0] + 62.0 + local.map(|p| p[0]).unwrap_or(0.0);
            let y = rect[1] + 12.0 + local.map(|p| p[1]).unwrap_or(0.0) - scroll_y;
            (x, y)
        }
    };
    let (left, top, right, bottom) = overlay_bounds(rect, win_w, win_h);
    let width = 520.0_f32.min((right - left).max(160.0));
    let max_h = (bottom - top).max(44.0);
    let active = if sig.params.is_empty() {
        None
    } else {
        Some(sig.active_param.min(sig.params.len() - 1))
    };
    let mut sig_text = sig.name.clone();
    let mut spans = vec![Span::new(0, sig_text.len()).color(k.c.text_accent).weight(600.0)];
    let open = sig_text.len();
    sig_text.push('(');
    spans.push(Span::new(open, sig_text.len()).color(k.c.text_muted));
    for (i, param) in sig.params.iter().enumerate() {
        if i > 0 {
            let sep = sig_text.len();
            sig_text.push_str(", ");
            spans.push(Span::new(sep, sig_text.len()).color(k.c.text_muted));
        }
        let start = sig_text.len();
        sig_text.push_str(param);
        let end = sig_text.len();
        let span = if active == Some(i) {
            Span::new(start, end).color(k.c.text_accent).weight(600.0)
        } else {
            Span::new(start, end).color(k.c.text_muted)
        };
        spans.push(span);
    }
    let close = sig_text.len();
    sig_text.push(')');
    spans.push(Span::new(close, sig_text.len()).color(k.c.text_muted));
    if let Some(ret) = &sig.return_type {
        let start = sig_text.len();
        sig_text.push_str(" -> ");
        sig_text.push_str(ret);
        spans.push(Span::new(start, sig_text.len()).color(k.c.text_faint));
    }
    let mono_size = k.ty.mono.size.max(8.0);
    let text_line_h = k.ty.mono.line_height.max(mono_size * 1.35);
    let content_w = (width - 20.0).max(48.0);
    let char_w = (mono_size * 0.62).max(4.0);
    let chars_per_line = ((content_w / char_w).floor() as usize).max(8);
    let chars = sig_text.chars().count();
    let est_lines = chars.div_ceil(chars_per_line).max(1);
    let est_h = (est_lines as f32 * text_line_h + 16.0).min(max_h);
    let x = (anchor_x - 10.0).clamp(left, (right - width).max(left));
    let below = anchor_y + line_height + 4.0;
    let above = anchor_y - est_h - 4.0;
    let y = if below + est_h <= bottom || above < top {
        below.min((bottom - est_h).max(top)).max(top)
    } else {
        above.clamp(top, (bottom - est_h).max(top))
    };
    col()
        .key("signature-popup")
        .absolute(x, y)
        .w(width)
        .max_h(max_h)
        .px(10.0)
        .py(8.0)
        .gap(2.0)
        .radius(8.0)
        .fill(k.c.layer_02)
        .border(1.0, k.c.border_strong)
        .preserve_focus_on_press(true)
        .on_press(|_: &mut App| {})
        .child(
            text(sig_text)
                .key("signature-text")
                .font(k.ty.mono)
                .color(k.c.text_muted)
                .wrap()
                .wrap_anywhere()
                .spans(spans),
        )
}

fn prompt_overlay(s: &App, k: &Kit, win_w: f32, win_h: f32) -> El {
    let Some(p) = &s.prompt else { return el(); };
    let cancel_btn = |k: &Kit| {
        row().key("prompt-cancel").child(
            Button::new("Cancel")
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .press_on_return(true)
                .on_press(|s: &mut App, tx: &mut Tx| s.cancel_prompt(tx))
                .build(k),
        )
    };
    let danger = matches!(
        p.kind,
        PromptKind::Delete { .. }
            | PromptKind::DeleteBranch { .. }
            | PromptKind::ForceDeleteBranch { .. }
            | PromptKind::Discard { .. }
            | PromptKind::SkipOperation
    );
    let card = match &p.kind {
        PromptKind::ForceDeleteBranch { name } => {
            let confirm = row().key("prompt-confirm").child(
                Button::new("Force delete branch")
                    .variant(ButtonVariant::Danger)
                    .control_size(ControlSize::Small)
                    .press_on_return(true)
                    .on_press(|s: &mut App, tx: &mut Tx| s.submit_prompt(tx))
                    .build(k),
            );
            col()
                .key("prompt-card")
                .role("dialog")
                .label(format!("Force delete branch {name}?"))
                .modal_tx(true, |s: &mut App, tx: &mut Tx| s.cancel_prompt(tx))
                .focusable(true)
                .preserve_focus_on_press(true)
                .on_background_press(|_: &mut App| {})
                .w((win_w - 32.0).clamp(320.0, 560.0))
                .padding(16.0)
                .gap(10.0)
                .radius(12.0)
                .fill(k.c.layer_01)
                .border(1.0, k.c.border_strong)
                .on_press(|_: &mut App| {})
                .child(
                    text(format!("Force delete branch {name}?"))
                        .font(k.ty.ui_medium)
                        .color(k.c.text_base),
                )
                .child(
                    text(format!(
                        "Branch {name} has commits that are not merged into HEAD. Force-deleting runs `git branch -D {name}`; unmerged commits may become unreachable. Continue?"
                    ))
                    .font(k.ty.ui)
                    .color(k.c.text_muted)
                    .wrap(),
                )
                .child(text("↵ force delete · esc cancel").font(k.ty.small).color(k.c.text_faint))
                .child(row().w_full().gap(8.0).items_center().child(row().grow(1.0)).child(cancel_btn(k)).child(confirm))
        }
        PromptKind::DeleteBranch { name } => {
            let confirm = row().key("prompt-confirm").child(
                Button::new("Delete branch")
                    .variant(ButtonVariant::Danger)
                    .control_size(ControlSize::Small)
                    .press_on_return(true)
                    .on_press(|s: &mut App, tx: &mut Tx| s.submit_prompt(tx))
                    .build(k),
            );
            col()
                .key("prompt-card")
                .role("dialog")
                .label(format!("Delete branch {name}?"))
                .modal_tx(true, |s: &mut App, tx: &mut Tx| s.cancel_prompt(tx))
                .focusable(true)
                .preserve_focus_on_press(true)
                .on_background_press(|_: &mut App| {})
                .w((win_w - 32.0).clamp(300.0, 540.0))
                .padding(16.0)
                .gap(10.0)
                .radius(12.0)
                .fill(k.c.layer_01)
                .border(1.0, k.c.border_strong)
                .on_press(|_: &mut App| {})
                .child(
                    text(format!("Delete branch {name}?"))
                        .font(k.ty.ui_medium)
                        .color(k.c.text_base),
                )
                .child(
                    text(format!(
                        "Runs `git branch -d {name}`. If the branch contains unmerged commits, a second confirmation offers an explicit force delete."
                    ))
                    .font(k.ty.ui)
                    .color(k.c.text_muted)
                    .wrap(),
                )
                .child(text("↵ confirm · esc cancel").font(k.ty.small).color(k.c.text_faint))
                .child(row().w_full().gap(8.0).items_center().child(row().grow(1.0)).child(cancel_btn(k)).child(confirm))
        }
        PromptKind::Delete { path } => {
            let confirm = row().key("prompt-confirm").child(
                Button::new("Move to Trash")
                    .variant(ButtonVariant::Danger)
                    .control_size(ControlSize::Small)
                    .press_on_return(true)
                    .on_press(|s: &mut App, tx: &mut Tx| s.submit_prompt(tx))
                    .build(k),
            );
            col()
                .key("prompt-card")
                .role("dialog")
                .label("Move to Trash?")
                .modal_tx(true, |s: &mut App, tx: &mut Tx| s.cancel_prompt(tx))
                .focusable(true)
                .preserve_focus_on_press(true)
                .on_background_press(|_: &mut App| {})
                .w((win_w - 32.0).clamp(300.0, 540.0))
                .padding(16.0)
                .gap(10.0)
                .radius(12.0)
                .fill(k.c.layer_01)
                .border(1.0, k.c.border_strong)
                .on_press(|_: &mut App| {})
                .child(text("Move to Trash?").font(k.ty.ui_medium).color(k.c.text_base))
                .child(
                    text(format!(
                        "Move \"{path}\" to the system Trash? Folders move with their contents and can be restored from the Trash."
                    ))
                    .font(k.ty.ui)
                    .color(k.c.text_muted)
                    .wrap(),
                )
                .child(text("↵ confirm · esc cancel").font(k.ty.small).color(k.c.text_faint))
                .child(row().w_full().gap(8.0).items_center().child(row().grow(1.0)).child(cancel_btn(k)).child(confirm))
        }
        PromptKind::Discard { request } => {
            let (title, body, confirm_label) = match request {
                crate::app::DiscardRequest::UnstagedFile { rel } => (
                    format!("Discard changes in {rel}?"),
                    format!(
                        "Your unstaged changes to {rel} will permanently be lost. Staged changes and other files are not affected."
                    ),
                    "Discard",
                ),
                crate::app::DiscardRequest::UntrackedFile { rel } => (
                    format!("Delete untracked file {rel}?"),
                    format!("{rel} is not tracked by Git and will be permanently deleted from disk. This cannot be undone."),
                    "Delete file",
                ),
                crate::app::DiscardRequest::StagedFile { rel } => {
                    let entry = s.staged.iter().find(|e| &e.rel == rel);
                    let is_new = entry.is_some_and(|e| e.status == 'A');
                    let has_unstaged = s.unstaged.iter().any(|e| &e.rel == rel);
                    let mut body = if is_new {
                        format!("{rel} is not in the last commit; it will be removed from the index and deleted from disk.")
                    } else {
                        format!("{rel} will be restored to its last committed version. Other staged changes are not affected.")
                    };
                    if has_unstaged && !is_new {
                        body.push_str(" This also discards unstaged changes to this file.");
                    }
                    (format!("Discard staged changes in {rel}?"), body, "Discard")
                }
                crate::app::DiscardRequest::Hunk { rel, hunks } => (
                    format!("Discard change in {rel}?"),
                    format!(
                        "{} hunk{} will be reverted in the working tree. Staged changes are not affected.",
                        hunks.len(),
                        if hunks.len() == 1 { "" } else { "s" }
                    ),
                    "Discard hunk",
                ),
                crate::app::DiscardRequest::Lines { rel, lines } => (
                    format!("Discard change in {rel}?"),
                    format!(
                        "{} selected line{} will be reverted in the working tree. Staged changes and other lines are not affected.",
                        lines.len(),
                        if lines.len() == 1 { "" } else { "s" }
                    ),
                    "Discard lines",
                ),
                crate::app::DiscardRequest::All => {
                    let untracked = s.unstaged.iter().filter(|e| e.status == 'U').count();
                    let conflicts = s.conflicts.len();
                    let conflict_note = if conflicts > 0 {
                        format!(
                            " and abandons {conflicts} unresolved conflict{}",
                            if conflicts == 1 { "" } else { "s" }
                        )
                    } else {
                        String::new()
                    };
                    (
                        "Discard all changes?".to_string(),
                        format!(
                            "This permanently discards {} staged, {} unstaged and {} untracked file{}{}. Untracked files are deleted from disk. This cannot be undone.",
                            s.staged.len(),
                            s.unstaged.len(),
                            untracked,
                            if untracked == 1 { "" } else { "s" },
                            conflict_note
                        ),
                        "Discard all",
                    )
                }
            };
            let confirm = row().key("prompt-confirm").child(
                Button::new(confirm_label)
                    .variant(ButtonVariant::Danger)
                    .control_size(ControlSize::Small)
                    .press_on_return(true)
                    .on_press(|s: &mut App, tx: &mut Tx| s.submit_prompt(tx))
                    .build(k),
            );
            let mut card = col()
                .key("prompt-card")
                .role("dialog")
                .label(title.clone())
                .modal_tx(true, |s: &mut App, tx: &mut Tx| s.cancel_prompt(tx))
                .focusable(true)
                .preserve_focus_on_press(true)
                .on_background_press(|_: &mut App| {})
                .w((win_w - 32.0).clamp(320.0, 560.0))
                .padding(16.0)
                .gap(10.0)
                .radius(12.0)
                .fill(k.c.layer_01)
                .border(1.0, k.c.border_strong)
                .on_press(|_: &mut App| {})
                .child(text(title).font(k.ty.ui_medium).color(k.c.text_base))
                .child(text(body).font(k.ty.ui).color(k.c.text_muted).wrap());
            if let Some(err) = &p.error {
                card = card.child(text(err.clone()).font(k.ty.small).color(k.c.danger.fg));
            }
            card.child(
                row()
                    .w_full()
                    .gap(8.0)
                    .items_center()
                    .child(text("↵ confirm · esc cancel").font(k.ty.small).color(k.c.text_faint))
                    .child(row().grow(1.0))
                    .child(cancel_btn(k))
                    .child(confirm),
            )
        }
        PromptKind::SkipOperation => {
            let op = s.git_operation;
            let (title, body, confirm_label) = match op {
                GitOperation::Rebase => (
                    "Skip the current rebase commit?".to_string(),
                    "Runs `git rebase --skip`. This commit's changes and any conflict resolution for it are discarded, and the remaining todo commits continue. This cannot be undone.".to_string(),
                    "Skip commit",
                ),
                GitOperation::CherryPick => (
                    "Skip the current cherry-pick commit?".to_string(),
                    "Runs `git cherry-pick --skip`. The current commit is not applied and the cherry-pick sequence continues. This cannot be undone.".to_string(),
                    "Skip commit",
                ),
                GitOperation::Revert => (
                    "Skip the current revert commit?".to_string(),
                    "Runs `git revert --skip`. This revert is not applied and the revert sequence continues. This cannot be undone.".to_string(),
                    "Skip commit",
                ),
                GitOperation::Merge | GitOperation::None => (
                    "Skip current commit?".to_string(),
                    "No skippable Git operation is in progress.".to_string(),
                    "Skip commit",
                ),
            };
            let confirm = row().key("prompt-confirm").child(
                Button::new(confirm_label)
                    .variant(ButtonVariant::Danger)
                    .control_size(ControlSize::Small)
                    .press_on_return(true)
                    .on_press(|s: &mut App, tx: &mut Tx| s.submit_prompt(tx))
                    .build(k),
            );
            let mut card = col()
                .key("prompt-card")
                .role("dialog")
                .label(title.clone())
                .modal_tx(true, |s: &mut App, tx: &mut Tx| s.cancel_prompt(tx))
                .focusable(true)
                .preserve_focus_on_press(true)
                .on_background_press(|_: &mut App| {})
                .w((win_w - 32.0).clamp(320.0, 560.0))
                .padding(16.0)
                .gap(10.0)
                .radius(12.0)
                .fill(k.c.layer_01)
                .border(1.0, k.c.border_strong)
                .on_press(|_: &mut App| {})
                .child(text(title).font(k.ty.ui_medium).color(k.c.text_base))
                .child(text(body).font(k.ty.ui).color(k.c.text_muted).wrap());
            if let Some(err) = &p.error {
                card = card.child(text(err.clone()).font(k.ty.small).color(k.c.danger.fg));
            }
            card.child(
                row()
                    .w_full()
                    .gap(8.0)
                    .items_center()
                    .child(text("↵ skip commit · esc cancel").font(k.ty.small).color(k.c.text_faint))
                    .child(row().grow(1.0))
                    .child(cancel_btn(k))
                    .child(confirm),
            )
        }
        PromptKind::Quit | PromptKind::CloseWindow => {
            let closing = matches!(p.kind, PromptKind::CloseWindow);
            let dirty: Vec<String> = s.dirty_rels();
            let discard = row().key("prompt-discard").child(
                Button::new("Don't Save")
                    .variant(ButtonVariant::Danger)
                    .control_size(ControlSize::Small)
                    .press_on_return(true)
                    .on_press(move |s: &mut App, tx: &mut Tx| {
                        if closing {
                            s.discard_close_window(tx);
                        } else {
                            s.discard_quit(tx);
                        }
                    })
                    .build(k),
            );
            let save = row().key("prompt-save").child(
                Button::new(if closing { "Save All & Close" } else { "Save All & Quit" })
                    .variant(ButtonVariant::Submit)
                    .control_size(ControlSize::Small)
                    .press_on_return(true)
                    .on_press(|s: &mut App, tx: &mut Tx| s.submit_prompt(tx))
                    .build(k),
            );
            let mut card = col()
                .key("prompt-card")
                .role("dialog")
                .label(if closing {
                        "Save changes before closing this window?"
                    } else {
                        "Save changes before quitting?"
                    })
                .modal_tx(true, |s: &mut App, tx: &mut Tx| s.cancel_prompt(tx))
                .focusable(true)
                .preserve_focus_on_press(true)
                .on_background_press(|_: &mut App| {})
                .w((win_w - 32.0).clamp(320.0, 560.0))
                .padding(16.0)
                .gap(10.0)
                .radius(12.0)
                .fill(k.c.layer_01)
                .border(1.0, k.c.border_strong)
                .on_press(|_: &mut App| {})
                .child(
                    text(if closing {
                        "Save changes before closing this window?"
                    } else {
                        "Save changes before quitting?"
                    })
                    .font(k.ty.ui_medium)
                    .color(k.c.text_base),
                )
                .child(
                    text(format!(
                        "{} unsaved file{}: {}",
                        dirty.len(),
                        if dirty.len() == 1 { "" } else { "s" },
                        dirty.join(", ")
                    ))
                    .font(k.ty.ui)
                    .color(k.c.text_muted)
                    .wrap(),
                );
            if let Some(err) = &p.error {
                card = card.child(text(err.clone()).font(k.ty.small).color(k.c.danger.fg));
            }
            card.child(
                row()
                    .w_full()
                    .gap(8.0)
                    .items_center()
                    .child(text("↵ save all · esc cancel").font(k.ty.small).color(k.c.text_faint))
                    .child(row().grow(1.0))
                    .child(cancel_btn(k))
                    .child(discard)
                    .child(save),
            )
        }
        PromptKind::CloseTab { index } => {
            let rel = s.tabs.get(*index).map(|t| t.rel.clone()).unwrap_or_default();
            let discard = row().key("prompt-discard").child(
                Button::new("Don't Save")
                    .variant(ButtonVariant::Danger)
                    .control_size(ControlSize::Small)
                    .press_on_return(true)
                    .on_press(|s: &mut App, tx: &mut Tx| s.discard_close_prompt(tx))
                    .build(k),
            );
            let save = row().key("prompt-save").child(
                Button::new("Save")
                    .variant(ButtonVariant::Submit)
                    .control_size(ControlSize::Small)
                    .press_on_return(true)
                    .on_press(|s: &mut App, tx: &mut Tx| s.submit_prompt(tx))
                    .build(k),
            );
            let mut card = col()
                .key("prompt-card")
                .role("dialog")
                .label("Save changes before closing?")
                .modal_tx(true, |s: &mut App, tx: &mut Tx| s.cancel_prompt(tx))
                .focusable(true)
                .preserve_focus_on_press(true)
                .on_background_press(|_: &mut App| {})
                .w((win_w - 32.0).clamp(300.0, 540.0))
                .padding(16.0)
                .gap(10.0)
                .radius(12.0)
                .fill(k.c.layer_01)
                .border(1.0, k.c.border_strong)
                .on_press(|_: &mut App| {})
                .child(text("Save changes before closing?").font(k.ty.ui_medium).color(k.c.text_base))
                .child(
                    text(format!(
                        "\"{rel}\" has unsaved changes. Your changes will be lost if you don't save them."
                    ))
                    .font(k.ty.ui)
                    .color(k.c.text_muted)
                    .wrap(),
                );
            if let Some(err) = &p.error {
                card = card.child(text(err.clone()).font(k.ty.small).color(k.c.danger.fg));
            }
            card.child(
                row()
                    .w_full()
                    .gap(8.0)
                    .items_center()
                    .child(text("↵ save · esc cancel").font(k.ty.small).color(k.c.text_faint))
                    .child(row().grow(1.0))
                    .child(cancel_btn(k))
                    .child(discard)
                    .child(save),
            )
        }
        _ => {
            let (title, hint, confirm_label, placeholder) = match &p.kind {
                PromptKind::NewFile => (
                    "New file",
                    "Path relative to the workspace. Missing folders are created.",
                    "Create",
                    "path/to/file.ext",
                ),
                PromptKind::NewFolder => (
                    "New folder",
                    "Folder path relative to the workspace.",
                    "Create",
                    "path/to/folder",
                ),
                PromptKind::OpenFolder => (
                    "Open folder",
                    "Open a folder in a new window. Relative paths resolve from the current workspace; ~ expands to home.",
                    "Open",
                    "/path/to/folder",
                ),
                PromptKind::Rename { .. } => (
                    "Rename",
                    "New path relative to the workspace. Open tabs follow the rename.",
                    "Rename",
                    "new/path",
                ),
                PromptKind::SaveAs => (
                    "Save as",
                    "Save the active tab under a new workspace path.",
                    "Save",
                    "path/to/file.ext",
                ),
                PromptKind::GoToLine => (
                    "Go to line",
                    "Type a line number, optionally with :column (for example 42 or 42:7).",
                    "Go",
                    "42 or 42:7",
                ),
                PromptKind::NewBranch => (
                    "Create branch",
                    "Creates a new branch at HEAD and switches to it.",
                    "Create",
                    "feature/my-branch",
                ),
                PromptKind::RenameBranch { old } => (
                    "Rename branch",
                    if old == "HEAD" || old.is_empty() {
                        "New local branch name."
                    } else {
                        "New local branch name. Remote tracking settings are preserved."
                    },
                    "Rename",
                    "new-branch-name",
                ),
                PromptKind::PushOptions => (
                    "Push with options",
                    "Space-separated Git push options without -o (for example ci.skip merge_request.create). Leave empty for a normal push.",
                    "Push",
                    "ci.skip",
                ),
                PromptKind::RenameSymbol { old } => (
                    "Rename symbol",
                    if s.rename_lsp.is_some() {
                        "Rename this symbol across the workspace with the language server."
                    } else if old.is_empty() {
                        "Rename whole-word occurrences of the identifier in the active file."
                    } else {
                        "Rename whole-word occurrences in the active file as one undoable edit."
                    },
                    "Rename",
                    "new-name",
                ),
                PromptKind::Delete { .. }
                | PromptKind::DeleteBranch { .. }
                | PromptKind::ForceDeleteBranch { .. }
                | PromptKind::Discard { .. }
                | PromptKind::CloseTab { .. }
                | PromptKind::SkipOperation
                | PromptKind::Quit
                | PromptKind::CloseWindow => unreachable!(),
            };
            let input = TextInput::new(&p.input)
                .placeholder(placeholder)
                .label(title)
                .width(None)
                .on_edit(|s: &mut App| -> &mut rune::TextEdit {
                    &mut s.prompt.as_mut().expect("prompt open").input
                })
                .on_change(|s: &mut App, _tx: &mut Tx| {
                    if let Some(p) = &mut s.prompt {
                        p.error = None;
                    }
                })
                .on_key_preview(|s: &mut App, ev: &KeyEvent, tx: &mut Tx| s.prompt_key(ev, tx))
                .build(k);
            let confirm = row().key("prompt-submit").child(
                Button::new(confirm_label)
                    .variant(ButtonVariant::Submit)
                    .control_size(ControlSize::Small)
                    .press_on_return(true)
                    .on_press(|s: &mut App, tx: &mut Tx| s.submit_prompt(tx))
                    .build(k),
            );
            let mut card = col()
                .key("prompt-card")
                .role("dialog")
                .label(title)
                .modal_tx(true, |s: &mut App, tx: &mut Tx| s.cancel_prompt(tx))
                .w((win_w - 32.0).clamp(320.0, 560.0))
                .padding(16.0)
                .gap(10.0)
                .radius(12.0)
                .fill(k.c.layer_01)
                .border(1.0, k.c.border_strong)
                .preserve_focus_on_press(true)
                .on_background_press(|_: &mut App| {})
                .child(text(title).font(k.ty.ui_medium).color(k.c.text_base))
                .child(text(hint).font(k.ty.small).color(k.c.text_muted).wrap())
                .child(el().key("prompt-input").w_full().child(input));
            if let Some(err) = &p.error {
                card = card.child(text(err.clone()).font(k.ty.small).color(k.c.danger.fg));
            }
            card.child(
                row()
                    .w_full()
                    .gap(8.0)
                    .items_center()
                    .child(text("↵ confirm · esc cancel").font(k.ty.small).color(k.c.text_faint))
                    .child(row().grow(1.0))
                    .child(cancel_btn(k))
                    .child(confirm),
            )
        }
    };

    let _ = danger;
    let top_pad = (win_h * 0.10).clamp(12.0, 110.0);
    let max_card_h = (win_h - top_pad - 12.0).max(200.0);
    col()
        .key("prompt-scrim")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .items_center()
        .pt(top_pad)
        .fill(k.c.scrim)
        .on_press(|s: &mut App, tx: &mut Tx| s.cancel_prompt(tx))
        .child(
            col()
                .key("prompt-viewport")
                .max_h(max_card_h)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(card),
        )
}

fn git_error_overlay(s: &App, k: &Kit, win_w: f32, win_h: f32) -> El {
    let Some(error) = s.git_error.as_ref().filter(|error| error.open) else { return el(); };
    let top_pad = (win_h * 0.08).clamp(12.0, 80.0);
    let max_card_h = (win_h - top_pad - 12.0).max(220.0);
    let card_w = (win_w - 32.0).clamp(360.0, 720.0);
    let detail_h = (max_card_h - 250.0).clamp(72.0, 260.0);
    let copy_label = if error.copied { "Copied ✓" } else { "Copy" };
    let copy = row().key("git-error-copy").child(
        Button::new(copy_label)
            .variant(ButtonVariant::Ghost)
            .control_size(ControlSize::Small)
            .help("Copy the full Git error details")
            .on_press(|s: &mut App, tx: &mut Tx| s.copy_git_error(tx))
            .build(k),
    );
    let close = row().key("git-error-close").child(
        Button::new("Close")
            .variant(ButtonVariant::Contrast)
            .control_size(ControlSize::Small)
            .press_on_return(true)
            .on_press(|s: &mut App, tx: &mut Tx| s.dismiss_git_error(tx))
            .build(k),
    );
    let mut actions = row().w_full().gap(8.0).items_center();
    match error.recovery {
        Some(GitRecovery::DivergedPull) => {
            actions = actions
                .child(
                    row().key("git-error-pull-rebase").child(
                        Button::new("Pull with rebase")
                            .variant(ButtonVariant::Submit)
                            .control_size(ControlSize::Small)
                            .on_press(|s: &mut App, tx: &mut Tx| {
                                s.git_error_pull(PullMode::Rebase, tx);
                            })
                            .build(k),
                    ),
                )
                .child(
                    row().key("git-error-pull-merge").child(
                        Button::new("Pull with merge")
                            .variant(ButtonVariant::Ghost)
                            .control_size(ControlSize::Small)
                            .on_press(|s: &mut App, tx: &mut Tx| {
                                s.git_error_pull(PullMode::Merge, tx);
                            })
                            .build(k),
                    ),
                )
                .child(
                    row().key("git-error-pull-strategy").child(
                        Button::new("Pull strategy…")
                            .variant(ButtonVariant::Ghost)
                            .control_size(ControlSize::Small)
                            .on_press(|s: &mut App, tx: &mut Tx| s.git_error_pull_strategy(tx))
                            .build(k),
                    ),
                );
        }
        Some(GitRecovery::Conflicts) => {
            actions = actions.child(
                row().key("git-error-open-conflicts").child(
                    Button::new("Open conflicts")
                        .variant(ButtonVariant::Submit)
                        .control_size(ControlSize::Small)
                        .on_press(|s: &mut App, tx: &mut Tx| s.git_error_open_conflicts(tx))
                        .build(k),
                ),
            );
        }
        Some(GitRecovery::NonFastForwardPush) => {
            actions = actions.child(
                row().key("git-error-fetch-inspect").child(
                    Button::new("Fetch and inspect")
                        .variant(ButtonVariant::Submit)
                        .control_size(ControlSize::Small)
                        .on_press(|s: &mut App, tx: &mut Tx| s.git_error_fetch_inspect(tx))
                        .build(k),
                ),
            );
        }
        Some(GitRecovery::Auth) => {
            actions = actions.child(
                row().key("git-error-copy-remote").child(
                    Button::new("Copy remote URL")
                        .variant(ButtonVariant::Ghost)
                        .control_size(ControlSize::Small)
                        .on_press(|s: &mut App, tx: &mut Tx| s.copy_git_remote_url(tx))
                        .build(k),
                ),
            );
        }
        None => {}
    }
    let mut card = col()
        .key("git-error-card")
        .role("dialog")
        .label(error.summary.clone())
        .modal_tx(true, |s: &mut App, tx: &mut Tx| s.dismiss_git_error(tx))
        .focusable(true)
        .w(card_w)
        .padding(16.0)
        .gap(10.0)
        .radius(12.0)
        .fill(k.c.layer_01)
        .border(1.0, k.c.border_strong)
        .preserve_focus_on_press(true)
        .on_background_press(|_: &mut App| {})
        .on_press(|_: &mut App| {})
        .child(
            row()
                .w_full()
                .gap(8.0)
                .items_center()
                .child(icon(&rune_kit::glyphs::WARNING, 15.0).color(k.c.danger.fg))
                .child(
                    text("Git command failed")
                        .font(k.ty.small)
                        .color(k.c.text_faint)
                        .grow(1.0),
                ),
        )
        .child(
            text(error.summary.clone())
                .key("git-error-summary")
                .font(k.ty.ui_medium)
                .color(k.c.text_base)
                .wrap(),
        );
    if let Some(recovery) = error.recovery {
        card = card.child(
            text(recovery.guidance())
                .key("git-error-guidance")
                .font(k.ty.small)
                .color(k.c.text_muted)
                .wrap(),
        );
    }
    card = card.child(
        col()
            .key("git-error-scroll")
            .w_full()
            .max_h(detail_h)
            .padding(10.0)
            .radius(8.0)
            .fill(k.c.layer_02)
            .border(1.0, k.c.border_weak)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(
                text(error.detail.clone())
                    .key("git-error-detail")
                    .font(k.ty.mono)
                    .color(k.c.text_base)
                    .wrap()
                    .wrap_anywhere()
                    .selectable(true),
            )
            .scroll_bar(k),
    );
    let has_actions = error.recovery.is_some();
    if has_actions {
        card = card.child(actions);
    }
    let card = card.child(
        row()
            .w_full()
            .gap(8.0)
            .items_center()
            .child(text("esc close").font(k.ty.small).color(k.c.text_faint))
            .child(row().grow(1.0))
            .child(copy)
            .child(close),
    );
    col()
        .key("git-error-scrim")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .items_center()
        .pt(top_pad)
        .fill(k.c.scrim)
        .on_press(|s: &mut App, tx: &mut Tx| s.dismiss_git_error(tx))
        .child(
            col()
                .key("git-error-viewport")
                .max_h(max_card_h)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(card),
        )
}

/// Small helper shared with the palette: display name for a row, used by tests.
#[allow(dead_code)]
pub fn row_title(r: &PaletteRow) -> String {
    match r {
        PaletteRow::File { rel } => rel.clone(),
        PaletteRow::Command { label, .. } => label.to_string(),
        PaletteRow::Branch { name, .. } => name.clone(),
        PaletteRow::PullMode { mode, .. } => mode.label().to_string(),
        PaletteRow::Symbol(sym) => sym.name.clone(),
        PaletteRow::WorkspaceSymbol { symbol, .. } => symbol.name.clone(),
        PaletteRow::Location { rel, line, col, .. } => {
            format!("{rel}:{}:{}", line + 1, col + 1)
        }
        PaletteRow::Tab { rel, .. } => rel.clone(),
        PaletteRow::QuickFix { title, .. } => title.clone(),
        PaletteRow::RecentFile { path } | PaletteRow::RecentFolder { path } => {
            std::path::Path::new(path)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(path)
                .to_string()
        }
        PaletteRow::Commit { short, subject, .. } => format!("{short} {subject}"),
    }
}

fn recent_row_display(path: &str, folder: bool) -> (String, String) {
    let p = std::path::Path::new(path);
    let name = p
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(path)
        .to_string();
    let parent = p
        .parent()
        .map(|d| d.to_string_lossy().into_owned())
        .unwrap_or_default();
    let kind = if folder { "recent folder" } else { "recent file" };
    let meta = if parent.is_empty() {
        kind.to_string()
    } else {
        format!("{kind} · {parent}")
    };
    (name, meta)
}

/// Keeps `kind_for` and `file_name` referenced from UI code paths that predate tabs.
#[allow(dead_code)]
pub fn describe_path(rel: &str) -> String {
    format!("{} ({:?})", file_name(rel), kind_for(rel))
}
