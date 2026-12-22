//! All rendering for Tinta. `view` is a pure function of [`App`]; every button and key handler
//! mutates the app in a queued callback.

use rune::{Color, Cx, El, Key, KeyEvent, ScrollSpec, TextStyle, Tx, col, el, row, text};
use rune_kit::diff::{DiffMode, DiffView};
use rune_kit::{
    Button, ButtonVariant, CodeEditor, ControlSize, FileNode, Kit, Markdown, MarkdownStyle, ScrollBar,
    SegmentedControl, TextInput, Tree, TreeItem, context_menu, MenuItem,
};

use crate::app::{
    App, ChangedEntry, DocKind, FindState, PaletteKind, PaletteRow, PromptKind, SidebarTab, Tab, ViewMode,
    file_name, kind_for, language_for, palette_key, palette_rows, view_from_index, view_index,
};
use crate::theme::{DIAGRAM_PRESETS, diagram_style};

pub fn view(s: &App, cx: &mut Cx<App>) -> El {
    let dark = s.dark_override.unwrap_or_else(|| cx.system_dark());
    let k = rune_theme_opencode::kit(dark);
    let (_, win_h) = cx.window_size();
    // Width macOS draws its traffic lights over the content (0 elsewhere / in full screen).
    let titlebar_inset = cx.titlebar_inset();
    let mut layers = Vec::new();
    let mut body_row = row().key("body").w_full().grow(1.0).min_h(0.0).min_w(0.0);
    if s.sidebar_open {
        let mut side = sidebar(s, k);
        if s.sidebar_tab == SidebarTab::Files {
            side = tree_context_menu(s, side, k, &mut layers);
        }
        body_row = body_row.child(side);
    }
    body_row = body_row.child(main_pane(s, k, dark, win_h));
    let body = col()
        .key("app")
        .w_full()
        .h_full()
        .fill(k.c.bg_base)
        .child(top_bar(s, k, dark, titlebar_inset))
        .child(body_row)
        .child(status_bar(s, k));
    if s.palette.is_some() {
        layers.push(palette_overlay(s, k));
    }
    if s.prompt.is_some() {
        layers.push(prompt_overlay(s, k));
    }
    rune_kit::root(body, layers)
}

/// Right-click menu for the file tree: new file/folder (inside a folder when right-clicked on one),
/// rename and delete.
fn tree_context_menu(s: &App, sidebar: El, k: &Kit, layers: &mut Vec<El>) -> El {
    let target = s.tree_menu.as_ref().map(|(id, _)| id.clone()).unwrap_or_default();
    let is_dir = target.is_empty() || s.tree.get(&target).map(|n| n.dir).unwrap_or(false);
    let new_file_dir = is_dir.then(|| target.clone());
    let new_folder_dir = is_dir.then(|| target.clone());
    let rename_target = target.clone();
    let delete_target = target.clone();
    context_menu("tree-menu", sidebar, s.tree_menu.as_ref().map(|(_, p)| *p))
        .item(
            MenuItem::new("New File…")
                .on_select_tx(move |s: &mut App, tx: &mut Tx| {
                    s.tree_menu = None;
                    s.open_new_file_prompt(new_file_dir.as_deref(), tx);
                }),
        )
        .item(
            MenuItem::new("New Folder…")
                .on_select_tx(move |s: &mut App, tx: &mut Tx| {
                    s.tree_menu = None;
                    s.open_new_folder_prompt(new_folder_dir.as_deref(), tx);
                }),
        )
        .item(
            MenuItem::new("Rename…")
                .on_select_tx(move |s: &mut App, tx: &mut Tx| {
                    s.tree_menu = None;
                    s.open_rename_prompt(rename_target.clone(), tx);
                }),
        )
        .item(
            MenuItem::new("Delete…")
                .on_select_tx(move |s: &mut App, tx: &mut Tx| {
                    s.tree_menu = None;
                    s.open_delete_prompt(delete_target.clone(), tx);
                }),
        )
        .on_close(|s: &mut App| s.tree_menu = None)
        .build(k, layers)
}

fn brand(s: &App, k: &Kit) -> El {
    row()
        .key("brand")
        .gap(8.0)
        .items_center()
        .child(
            row()
                .size(22.0, 22.0)
                .radius(6.0)
                .center()
                .fill(k.c.bg_accent)
                .child(text("t").font(TextStyle::new(13.0, 700.0)).color(k.c.text_inverse)),
        )
        .child(text("tinta").font(k.ty.ui_medium).color(k.c.text_base))
        .child(text(format!("/ {}", s.project_name)).font(k.ty.small).color(k.c.text_faint).max_lines(1))
}

fn top_bar(s: &App, k: &Kit, dark: bool, titlebar_inset: f32) -> El {
    let mut tabs = row().key("tabs").gap(3.0).items_center().min_w(0.0).grow(1.0).h_full();
    for (i, tab) in s.tabs.iter().enumerate() {
        tabs = tabs.child(tab_chip(s, i, tab, k));
    }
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
            Button::new("Files")
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .shortcut("⌘P")
                .on_press(|s: &mut App, tx: &mut Tx| s.open_palette(PaletteKind::Files, tx))
                .build(k),
        )
        .child(
            Button::new("Commands")
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .shortcut("⌘⇧P")
                .on_press(|s: &mut App, tx: &mut Tx| s.open_palette(PaletteKind::Commands, tx))
                .build(k),
        )
        .child(
            Button::new(if dark { "Light" } else { "Dark" })
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .help("Toggle light / dark theme")
                .on_press(move |s: &mut App| s.dark_override = Some(!dark))
                .build(k),
        )
}

fn tab_chip(s: &App, i: usize, tab: &Tab, k: &Kit) -> El {
    let active = !s.show_changes && i == s.active;
    let dirty = tab.dirty();
    let mut r = row()
        .key(format!("tab-{i}"))
        .h(28.0)
        .px(9.0)
        .gap(6.0)
        .items_center()
        .radius(6.0)
        .fill(if active { k.c.layer_03 } else { Color::TRANSPARENT })
        .hover_fill(k.c.hover)
        // Middle-click closes the tab, like a browser or VS Code / Zed (the row keeps its primary
        // click for activation; `on_middle_press` must not be pre-claimed by `pointer_buttons`).
        .on_middle_press(move |s: &mut App| s.close_tab(i))
        .on_press(move |s: &mut App| s.activate_tab(i))
        .child(
            text(file_name(&tab.rel))
                .font(if active { k.ty.ui_medium } else { k.ty.ui })
                .color(if active { k.c.text_base } else { k.c.text_muted })
                .max_lines(1),
        )
        .child(
            el()
                .key(format!("tab-close-{i}"))
                .size(18.0, 18.0)
                .radius(4.0)
                .center()
                .hover_fill(k.c.layer_04)
                .on_press(move |s: &mut App| s.close_tab(i))
                .child(text("×").font(k.ty.small).color(if active { k.c.text_muted } else { k.c.text_faint })),
        );
    if dirty {
        r = r.child(el().size(6.0, 6.0).radius(3.0).fill(k.c.text_accent));
    }
    r
}

fn sidebar(s: &App, k: &Kit) -> El {
    col()
        .key("sidebar")
        .w(264.0)
        .h_full()
        .min_h(0.0)
        .px(10.0)
        .pt(10.0)
        .pb(8.0)
        .gap(8.0)
        .fill(k.c.layer_01)
        .child(sidebar_switcher(s, k))
        .child(match s.sidebar_tab {
            SidebarTab::Files => files_panel(s, k),
            SidebarTab::Search => search_panel(s, k),
            SidebarTab::Changes => scm_panel(s, k),
        })
}

fn side_tab(label: &str, key: &str, active: bool, badge: Option<usize>, k: &Kit, on_press: impl Fn(&mut App) + 'static) -> El {
    let mut r = row()
        .key(key)
        .h(28.0)
        .px(10.0)
        .gap(6.0)
        .items_center()
        .radius(6.0)
        .fill(if active { k.c.layer_03 } else { Color::TRANSPARENT })
        .hover_fill(k.c.hover)
        .on_press(on_press)
        .child(
            text(label)
                .font(if active { k.ty.ui_medium } else { k.ty.ui })
                .color(if active { k.c.text_base } else { k.c.text_muted }),
        );
    if let Some(n) = badge {
        if n > 0 {
            r = r.child(
                row()
                    .h(16.0)
                    .px(5.0)
                    .radius(8.0)
                    .center()
                    .fill(k.c.warning.bg)
                    .child(text(n.to_string()).font(TextStyle::new(10.0, 600.0)).color(k.c.warning.fg)),
            );
        }
    }
    r
}

fn sidebar_switcher(s: &App, k: &Kit) -> El {
    let n = s.change_count();
    row()
        .key("sidebar-switcher")
        .w_full()
        .gap(2.0)
        .items_center()
        .child(side_tab(
            "Files",
            "side-tab-files",
            s.sidebar_tab == SidebarTab::Files,
            None,
            k,
            |s: &mut App| s.set_sidebar_tab(SidebarTab::Files),
        ))
        .child(side_tab(
            "Search",
            "side-tab-search",
            s.sidebar_tab == SidebarTab::Search,
            None,
            k,
            |s: &mut App| s.set_sidebar_tab(SidebarTab::Search),
        ))
        .child(side_tab(
            "Changes",
            "side-tab-changes",
            s.sidebar_tab == SidebarTab::Changes,
            Some(n),
            k,
            |s: &mut App| s.set_sidebar_tab(SidebarTab::Changes),
        ))
        .child(row().grow(1.0))
        .child(
            Button::new("↻")
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .help("Reload files and git status")
                .on_press(|s: &mut App| s.refresh_all())
                .build(k),
        )
}

fn files_panel(s: &App, k: &Kit) -> El {
    let filter = TextInput::new(&s.filter)
        .placeholder("Filter files…")
        .label("Filter files")
        .width(None)
        .on_edit(|s: &mut App| &mut s.filter)
        .on_change(|s: &mut App, _| s.apply_tree_filter())
        .build(k);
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
        tx.focus_when_shown("editor", false);
    })
    .on_menu(|s: &mut App, id, p, _tx| {
        s.tree.select(id);
        s.tree_menu = Some((id.to_owned(), p));
    })
    .scroll_bar(true)
    .build(s, k)
    .grow(1.0)
    .min_h(0.0)
    .min_w(0.0);

    let mut panel = col().key("files-panel").w_full().grow(1.0).min_h(0.0).gap(8.0).child(filter).child(tree);
    panel = panel.child(
        row()
            .w_full()
            .gap(4.0)
            .items_center()
            .child(
                Button::new("New file")
                    .variant(ButtonVariant::Ghost)
                    .control_size(ControlSize::Small)
                    .help("New file (⌘N)")
                    .on_press(|s: &mut App, tx: &mut Tx| s.open_new_file_prompt(None, tx))
                    .build(k),
            )
            .child(
                Button::new("New folder")
                    .variant(ButtonVariant::Ghost)
                    .control_size(ControlSize::Small)
                    .help("New folder (⌘⇧N)")
                    .on_press(|s: &mut App, tx: &mut Tx| s.open_new_folder_prompt(None, tx))
                    .build(k),
            )
            .child(row().grow(1.0))
            .child(text("⌘P").font(k.ty.small).color(k.c.text_faint)),
    );
    panel
}

fn dir_of(rel: &str) -> &str {
    rel.rsplit_once('/').map(|(d, _)| d).unwrap_or("")
}

fn search_panel(s: &App, k: &Kit) -> El {
    let input = TextInput::new(&s.search_query)
        .placeholder("Search in files…")
        .label("Search in files")
        .width(None)
        .on_edit(|s: &mut App| &mut s.search_query)
        .on_change(|s: &mut App, _tx: &mut Tx| s.run_search())
        .build(k);
    let summary = if !s.search_ran {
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
            if s.search_truncated { " (first 200)" } else { "" }
        )
    };
    let mut results = col().key("search-results").w_full().gap(2.0);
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
        results = results.child(
            col()
                .w_full()
                .padding(8.0)
                .child(text("No matches").font(k.ty.ui).color(k.c.text_muted)),
        );
    } else {
        let mut last_file = String::new();
        for (i, hit) in s.search_hits.iter().enumerate() {
            if hit.rel != last_file {
                let dir = dir_of(&hit.rel);
                let mut hdr = row().w_full().h(26.0).px(4.0).gap(6.0).items_center().child(
                    text(file_name(&hit.rel))
                        .font(k.ty.ui_medium)
                        .color(k.c.text_base)
                        .max_lines(1),
                );
                if !dir.is_empty() {
                    hdr = hdr.child(text(dir).font(k.ty.small).color(k.c.text_faint).max_lines(1));
                }
                results = results.child(hdr);
                last_file = hit.rel.clone();
            }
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
                    .hover_fill(k.c.hover)
                    .on_press(move |s: &mut App| s.open_search_hit(i))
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
                            .max_lines(1),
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
    col()
        .key("search-panel")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(6.0)
        .child(el().key("search-input").w_full().child(input))
        .child(text(summary).font(k.ty.small).color(k.c.text_faint))
        .child(list)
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
    // Branch switcher row.
    let branch_label = if s.branch.is_empty() {
        "detached HEAD".to_string()
    } else {
        format!("⎇ {}", s.branch)
    };
    let branch_btn = Button::new(branch_label)
        .variant(ButtonVariant::Outline)
        .control_size(ControlSize::Small)
        .help("Switch branch")
        .on_press(|s: &mut App, tx: &mut Tx| s.open_branches_palette(tx))
        .build(k);
    let branch_row = row()
        .w_full()
        .gap(6.0)
        .items_center()
        .child(row().key("branch-button").child(branch_btn))
        .child(row().grow(1.0));

    // Commit box.
    let commit_input = TextInput::new(&s.commit_msg)
        .placeholder("Commit message")
        .label("Commit message")
        .width(None)
        .on_edit(|s: &mut App| &mut s.commit_msg)
        .on_submit(|s: &mut App, _tx: &mut Tx| {
            s.commit_staged();
        })
        .build(k);
    let can_commit = !s.commit_msg.text.trim().is_empty() && !s.staged.is_empty();
    let commit_btn = Button::new("Commit")
        .variant(if can_commit { ButtonVariant::Submit } else { ButtonVariant::Outline })
        .control_size(ControlSize::Small)
        .disabled(!can_commit)
        .help("Commit staged changes (⌘⏎)")
        .on_press(|s: &mut App| {
            s.commit_staged();
        })
        .build(k);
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
                .child(
                    text(if s.staged.is_empty() { "Stage files to commit" } else { "⌘⏎ commits" })
                        .font(k.ty.small)
                        .color(k.c.text_faint),
                ),
        );

    // Change lists.
    let mut list = col().key("scm-list-content").w_full().gap(2.0);
    if s.staged.is_empty() && s.unstaged.is_empty() {
        list = list.child(
            col()
                .w_full()
                .padding(10.0)
                .gap(4.0)
                .child(text("Working tree clean").font(k.ty.ui_medium).color(k.c.text_base))
                .child(text("No changes against HEAD.").font(k.ty.small).color(k.c.text_muted)),
        );
    }
    if !s.staged.is_empty() {
        list = list
            .child(scm_section_header("STAGED CHANGES", s.staged.len(), Some(("Unstage all", "unstage-all")), k, |s: &mut App| {
                s.unstage_all()
            }))
            .child(col().gap(2.0).children(s.staged.iter().enumerate().map(|(i, e)| {
                let selected = matches!(&s.change_filter, Some((true, rel)) if rel == &e.rel);
                scm_row(e, true, i, k, selected)
            })));
    }
    if !s.unstaged.is_empty() {
        list = list
            .child(scm_section_header("CHANGES", s.unstaged.len(), Some(("Stage all", "stage-all")), k, |s: &mut App| {
                s.stage_all()
            }))
            .child(col().gap(2.0).children(s.unstaged.iter().enumerate().map(|(i, e)| {
                let selected = matches!(&s.change_filter, Some((false, rel)) if rel == &e.rel);
                scm_row(e, false, i, k, selected)
            })));
    }
    let lists = col()
        .key("scm-list")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .scroll(ScrollSpec { stick_bottom: false })
        .child(list)
        .scroll_bar(k);

    col()
        .key("scm-panel")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(8.0)
        .child(branch_row)
        .child(commit_block)
        .child(el().w_full().h(1.0).fill(k.c.border_weak))
        .child(lists)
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
        _ => ("M", k.c.warning.fg),
    }
}

fn scm_row(entry: &ChangedEntry, staged: bool, index: usize, k: &Kit, selected: bool) -> El {
    let (letter, color) = status_paint(entry.status, k);
    let rel_click = entry.rel.clone();
    let rel_action = entry.rel.clone();
    let (action_label, action_key, shade) = if staged {
        ("−", format!("unstage-{index}"), k.c.text_muted)
    } else {
        ("+", format!("stage-{index}"), k.c.text_muted)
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
        .px(6.0)
        .gap(7.0)
        .items_center()
        .radius(5.0)
        .fill(if selected { k.c.layer_03 } else { Color::TRANSPARENT })
        .hover_fill(k.c.hover)
        .on_press(move |s: &mut App| s.open_change(&rel_click, staged))
        .child(text(letter).font(k.ty.mono).color(color).w(12.0))
        .child(text(entry.rel.clone()).font(k.ty.ui).color(k.c.text_base).max_lines(1).grow(1.0))
        .child(text(counts).font(k.ty.small).color(k.c.text_faint).max_lines(1))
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

fn node_label(n: &FileNode<()>) -> &str {
    n.label()
}

fn main_pane(s: &App, k: &Kit, dark: bool, win_h: f32) -> El {
    let pane = col().key("main").grow(1.0).min_w(0.0).min_h(0.0).h_full().fill(k.c.bg_base);
    if s.show_changes {
        return pane.child(changes_header(s, k)).child(changes_body(s, k));
    }
    let Some(tab) = s.tabs.get(s.active) else {
        return pane.child(welcome(s, k));
    };
    let mut pane = pane.child(tab_header(tab, k));
    if let Some(find) = &s.find {
        pane = pane.child(find_bar(find, k));
    }
    pane.child(tab_body(s, tab, k, dark, win_h))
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

fn find_bar(find: &FindState, k: &Kit) -> El {
    let input = TextInput::new(&find.query)
        .placeholder("Find in file…")
        .label("Find in file")
        .width(Some(260.0))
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
        })
        .build(k);
    let count = if find.query.text.is_empty() {
        String::new()
    } else if find.matches.is_empty() {
        "No matches".to_string()
    } else {
        format!("{} of {}", find.index + 1, find.matches.len())
    };
    row()
        .key("find-bar")
        .w_full()
        .h(38.0)
        .px(14.0)
        .gap(8.0)
        .items_center()
        .fill(k.c.layer_01)
        .child(el().key("find-input").child(input))
        .child(text(count).font(k.ty.small).color(k.c.text_muted))
        .child(row().grow(1.0))
        .child(keyed_button("find-prev", "↑", k, |s, tx| s.find_step(false, tx)))
        .child(keyed_button("find-next", "↓", k, |s, tx| s.find_step(true, tx)))
        .child(keyed_button("find-close", "×", k, |s, tx| s.close_find(tx)))
}

fn welcome(s: &App, k: &Kit) -> El {
    let mut hints = col().gap(10.0).items_center();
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
                        .w(64.0)
                        .h(24.0)
                        .radius(5.0)
                        .center()
                        .fill(k.c.layer_02)
                        .border(1.0, k.c.border_weak)
                        .child(text(keys).font(k.ty.mono).color(k.c.text_base)),
                )
                .child(text(what).font(k.ty.ui).color(k.c.text_muted)),
        );
    }
    col()
        .key("welcome")
        .w_full()
        .grow(1.0)
        .center()
        .gap(18.0)
        .child(text("tinta").font(TextStyle::new(30.0, 650.0)).color(k.c.text_base))
        .child(
            text(format!("{} is open. Pick a file from the tree or jump with ⌘P.", s.project_name))
                .font(k.ty.ui)
                .color(k.c.text_muted),
        )
        .child(hints)
}

fn tab_header(tab: &Tab, k: &Kit) -> El {
    let dirty = tab.dirty();
    let mut left = row().gap(8.0).items_center().grow(1.0).min_w(0.0).child(
        text(tab.rel.clone())
            .font(k.ty.ui_medium)
            .color(k.c.text_base)
            .max_lines(1),
    );
    let kind = match tab.kind {
        DocKind::Markdown => "Markdown",
        DocKind::Mermaid => "Mermaid",
        DocKind::Code => language_for(&tab.rel).unwrap_or("Code"),
        DocKind::Text => "Text",
    };
    left = left.child(text(kind).font(k.ty.small).color(k.c.text_faint));
    if dirty {
        left = left.child(
            row()
                .gap(4.0)
                .items_center()
                .child(el().size(6.0, 6.0).radius(3.0).fill(k.c.text_accent))
                .child(text("unsaved").font(k.ty.small).color(k.c.text_accent)),
        );
    } else {
        left = left.child(text("saved").font(k.ty.small).color(k.c.text_faint));
    }
    let mut bar = row()
        .key("tab-header")
        .w_full()
        .h(40.0)
        .px(14.0)
        .gap(10.0)
        .items_center()
        .fill(k.c.bg_base)
        .child(left)
        .child(
            Button::new("Save")
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .shortcut("⌘S")
                .on_press(|s: &mut App| {
                    s.save_active();
                })
                .build(k),
        );
    if matches!(tab.kind, DocKind::Markdown | DocKind::Mermaid) {
        let labels: &[&str] = if tab.kind == DocKind::Mermaid {
            &["Source", "Split", "Diagram"]
        } else {
            &["Source", "Split", "Preview"]
        };
        bar = bar.child(
            SegmentedControl::new(labels, Some(view_index(tab.view)))
                .width(Some(232.0))
                .on_pick(|s: &mut App, i, tx: &mut Tx| {
                    tx.motion(rune::tok::motion::SNAPPY);
                    if let Some(t) = s.tabs.get_mut(s.active) {
                        t.view = view_from_index(i);
                    }
                })
                .build(k),
        );
    }
    bar
}

fn tab_body(s: &App, tab: &Tab, k: &Kit, dark: bool, win_h: f32) -> El {
    // 44 px top bar + 40 px tab header + 24 px status bar.
    let editor_h = (win_h - 108.0).max(120.0);
    let scale = s.font_scale();
    match tab.kind {
        DocKind::Markdown => match tab.view {
            ViewMode::Source => editor_pane(tab, k, editor_h, s.font_size),
            ViewMode::Split => split_panes(
                editor_pane(tab, k, editor_h, s.font_size),
                markdown_preview(tab, k, true, scale),
                k,
            ),
            ViewMode::Preview => markdown_preview(tab, k, false, scale),
        },
        DocKind::Mermaid => match tab.view {
            ViewMode::Source => editor_pane(tab, k, editor_h, s.font_size),
            ViewMode::Split => split_panes(
                editor_pane(tab, k, editor_h, s.font_size),
                diagram_pane(s, tab, k, dark),
                k,
            ),
            ViewMode::Preview => diagram_pane(s, tab, k, dark),
        },
        DocKind::Code | DocKind::Text => editor_pane(tab, k, editor_h, s.font_size),
    }
}

fn split_panes(left: El, right: El, k: &Kit) -> El {
    row()
        .key("split")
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

fn editor_pane(tab: &Tab, k: &Kit, height: f32, font_size: f32) -> El {
    let lang = match tab.kind {
        DocKind::Markdown => Some("markdown".to_string()),
        DocKind::Mermaid => None,
        _ => language_for(&tab.rel).map(str::to_string),
    };
    // A concrete height lets CodeEditor own its vertical scroll viewport (with scroll bars); the
    // height follows the window, so resizing the window keeps the editor scrollable.
    let editor = CodeEditor::new(&tab.edit)
        .key("editor")
        .label(format!("Editor: {}", tab.rel))
        .language_opt(lang)
        .style(editor_style(k, font_size))
        .height(height)
        .scroll_bar(true)
        .layout_handle(&tab.layout)
        .tab_width(4)
        .use_tabs(false)
        .indent(Default::default())
        .auto_indent(true)
        .auto_close_pairs(true)
        .handle_enter(true)
        .line_home_end(true)
        .reveal_caret_on_focus(true)
        .highlight_active_line(true)
        .highlight_matching_brackets(true)
        .on_edit(|s: &mut App| -> &mut rune::TextEdit { &mut s.tabs[s.active].edit })
        .build(k);
    col()
        .key("editor-pane")
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .fill(k.c.bg_base)
        .child(editor)
}

fn markdown_preview(tab: &Tab, k: &Kit, split: bool, scale: f32) -> El {
    // `with_text_scale` scales body, headings, code blocks and diagrams together.
    let md_kit = k.with_text_scale(scale);
    // Keep Mermaid fences inside the column: a narrower diagram budget in the split half lets
    // Rune re-lay wide flowcharts out vertically or scale them down instead of clipping them.
    let width = if split { 400.0 } else { 800.0 };
    let style = MarkdownStyle::from_kit(&md_kit)
        .diagram_max_width(width)
        .diagram_min_scale(0.0);
    let md = Markdown::new(tab.edit.text.clone())
        .key("md-preview")
        .style(style)
        .selectable(true)
        .build(&md_kit);
    col()
        .key("md-scroll")
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .h_full()
        .fill(k.c.bg_base)
        .scroll(ScrollSpec { stick_bottom: false })
        .child(col().w_full().padding(22.0).child(md))
        .scroll_bar(k)
}

fn diagram_pane(s: &App, tab: &Tab, k: &Kit, dark: bool) -> El {
    let _ = dark;
    let src = tab.edit.text.as_str();
    let preset = tab.diagram_style.min(DIAGRAM_PRESETS.len() - 1);
    let style = diagram_style(k, preset, s.font_size);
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

    let mut chips = row().w_full().gap(6.0).items_center();
    for (i, name) in DIAGRAM_PRESETS.iter().enumerate() {
        let active = preset == i;
        chips = chips.child(
            Button::new(*name)
                .variant(if active { ButtonVariant::Contrast } else { ButtonVariant::Ghost })
                .control_size(ControlSize::Small)
                .pressed(active)
                .on_press(move |s: &mut App| {
                    if let Some(t) = s.tabs.get_mut(s.active) {
                        t.diagram_style = i;
                    }
                })
                .build(k),
        );
    }
    let export_kit = k.clone();
    chips = chips.child(row().grow(1.0)).child(
        Button::new("Export SVG")
            .variant(ButtonVariant::Outline)
            .control_size(ControlSize::Small)
            .help("Write a standalone .svg next to this diagram")
            .on_press(move |s: &mut App| {
                s.export_active_diagram_svg(&export_kit);
            })
            .build(k),
    );

    let pane = col()
        .key("diagram-pane")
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
                .key("diagram-scroll")
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .items_center()
                .scroll(ScrollSpec { stick_bottom: false })
                .child(viewer)
                .scroll_bar(k),
        );
    let _ = s;
    pane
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
    } else {
        match count {
            0 => "vs HEAD · clean".to_string(),
            1 => format!("vs HEAD · 1 file +{adds} −{dels}"),
            n => format!("vs HEAD · {n} files +{adds} −{dels}"),
        }
    };
    let mut bar = row()
        .key("changes-header")
        .w_full()
        .h(40.0)
        .px(14.0)
        .gap(10.0)
        .items_center()
        .fill(k.c.bg_base)
        .child(text("Working tree").font(k.ty.ui_medium).color(k.c.text_base))
        .child(text(summary).font(k.ty.small).color(k.c.text_muted).max_lines(1));
    if s.change_filter.is_some() {
        bar = bar.child(
            Button::new("All changes")
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .help("Show every changed file (Esc)")
                .on_press(|s: &mut App| s.show_changes_view())
                .build(k),
        );
    }
    bar.child(row().grow(1.0))
        .child(
            Button::new("Refresh")
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .on_press(|s: &mut App| s.rebuild_changes())
                .build(k),
        )
        .child(
            SegmentedControl::new(&["Unified", "Split"], Some(split as usize))
                .width(Some(164.0))
                .on_pick(|s: &mut App, i, tx: &mut Tx| {
                    tx.motion(rune::tok::motion::SNAPPY);
                    s.set_diff_mode(if i == 1 { DiffMode::Split } else { DiffMode::Unified });
                })
                .build(k),
        )
}

fn changes_body(s: &App, k: &Kit) -> El {
    if s.diff.files().is_empty() {
        if let Some((_, rel)) = &s.change_filter {
            return col()
                .key("changes-empty")
                .w_full()
                .grow(1.0)
                .center()
                .gap(8.0)
                .child(text(format!("No text diff for {rel}")).font(k.ty.ui_medium).color(k.c.text_base))
                .child(
                    text("The file is binary, or its change is not text.")
                        .font(k.ty.ui)
                        .color(k.c.text_muted),
                )
                .child(
                    Button::new("Show all changes")
                        .variant(ButtonVariant::Outline)
                        .control_size(ControlSize::Small)
                        .on_press(|s: &mut App| s.show_changes_view())
                        .build(k),
                );
        }
        return col()
            .key("changes-empty")
            .w_full()
            .grow(1.0)
            .center()
            .gap(8.0)
            .child(text("Working tree clean").font(k.ty.ui_medium).color(k.c.text_base))
            .child(
                text("Edit a file or save a new one, then press Refresh (or ⌘R).")
                    .font(k.ty.ui)
                    .color(k.c.text_muted),
            );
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

fn status_bar(s: &App, k: &Kit) -> El {
    let mut left = row().gap(6.0).items_center().min_w(0.0).grow(1.0);
    if s.is_git {
        let branch_label = if s.branch.is_empty() { "detached".to_string() } else { format!("⎇ {}", s.branch) };
        left = left.child(status_pill(
            "status-branch",
            branch_label,
            k.c.text_muted,
            k,
            |s: &mut App, tx: &mut Tx| s.open_branches_palette(tx),
        ));
        let n = s.change_count();
        let (label, color) = if n == 0 {
            ("✓ clean".to_string(), k.c.text_faint)
        } else {
            (format!("{} change{}", n, if n == 1 { "" } else { "s" }), k.c.warning.fg)
        };
        left = left.child(status_pill("status-changes", label, color, k, |s: &mut App, _tx| {
            s.show_changes_view();
        }));
    }
    if let Some((msg, _)) = &s.status {
        left = left.child(text(msg.clone()).font(k.ty.small).color(k.c.text_base).max_lines(1));
    } else if !s.show_changes {
        if let Some(tab) = s.tabs.get(s.active) {
            left = left.child(text(tab.rel.clone()).font(k.ty.small).color(k.c.text_faint).max_lines(1));
        }
    }

    let mut right = row().gap(8.0).items_center();
    if !s.show_changes {
        if let Some(tab) = s.tabs.get(s.active) {
            let lines = tab.edit.text.lines().count().max(1);
            let lang = match tab.kind {
                DocKind::Markdown => "Markdown",
                DocKind::Mermaid => "Mermaid",
                DocKind::Code => language_for(&tab.rel).unwrap_or("Code"),
                DocKind::Text => "Plain text",
            };
            right = right
                .child(text(lang).font(k.ty.small).color(k.c.text_muted))
                .child(text(format!("{lines} lines")).font(k.ty.small).color(k.c.text_faint))
                .child(text("UTF-8").font(k.ty.small).color(k.c.text_faint));
        }
    }
    let font_label = if (s.font_size.fract()).abs() < 0.01 {
        format!("{} pt", s.font_size.round() as i32)
    } else {
        format!("{:.1} pt", s.font_size)
    };
    right = right
        .child(status_pill("font-dec", "A−".to_string(), k.c.text_muted, k, |s: &mut App, _tx| {
            s.adjust_font(-1.0)
        }))
        .child(text(font_label).font(k.ty.small).color(k.c.text_faint))
        .child(status_pill("font-inc", "A+".to_string(), k.c.text_muted, k, |s: &mut App, _tx| {
            s.adjust_font(1.0)
        }));
    row()
        .key("status")
        .w_full()
        .h(24.0)
        .px(10.0)
        .gap(8.0)
        .items_center()
        .fill(k.c.layer_01)
        .child(left)
        .child(right)
}

fn palette_overlay(s: &App, k: &Kit) -> El {
    let Some(p) = &s.palette else { return el(); };
    let rows = palette_rows(s);
    let placeholder = match p.kind {
        PaletteKind::Files => "Jump to file…",
        PaletteKind::Commands => "Run a command…",
        PaletteKind::Branches => "Checkout branch…",
    };
    let input = TextInput::new(&p.query)
        .placeholder(placeholder)
        .label(placeholder)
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
        list = list.child(
            row()
                .h(36.0)
                .px(10.0)
                .items_center()
                .child(
                    text(if p.kind == PaletteKind::Branches { "No branches" } else { "No matches" })
                        .font(k.ty.ui)
                        .color(k.c.text_muted),
                ),
        );
    }
    for (i, item) in rows.iter().enumerate().take(12) {
        let active = i == sel;
        let (title, meta) = match item {
            PaletteRow::File { rel } => (rel.clone(), "file".to_string()),
            PaletteRow::Command { shortcut, .. } => {
                let label = match item {
                    PaletteRow::Command { label, .. } => label,
                    _ => "",
                };
                (label.to_string(), shortcut.to_string())
            }
            PaletteRow::Branch { name, current } => (
                if *current { format!("● {name}") } else { name.clone() },
                if *current { "current".to_string() } else { String::new() },
            ),
        };
        let click_item = item.clone();
        list = list.child(
            row()
                .key(format!("palette-row-{i}"))
                .w_full()
                .h(34.0)
                .px(10.0)
                .gap(8.0)
                .items_center()
                .radius(6.0)
                .fill(if active { k.c.layer_03 } else { Color::TRANSPARENT })
                .on_press(move |s: &mut App, tx: &mut Tx| {
                    crate::app::run_palette_row(s, click_item.clone(), tx);
                })
                .child(
                    text(title)
                        .font(k.ty.ui)
                        .color(if active { k.c.text_base } else { k.c.text_muted })
                        .max_lines(1)
                        .grow(1.0),
                )
                .child(text(meta).font(k.ty.small).color(k.c.text_faint).max_lines(1)),
        );
    }

    let footer = row()
        .w_full()
        .px(6.0)
        .gap(12.0)
        .items_center()
        .child(text("↑↓ navigate").font(k.ty.small).color(k.c.text_faint))
        .child(text("↵ open").font(k.ty.small).color(k.c.text_faint))
        .child(text("esc close").font(k.ty.small).color(k.c.text_faint));

    let card = col()
        .key("palette-card")
        .w(620.0)
        .padding(10.0)
        .gap(8.0)
        .radius(12.0)
        .fill(k.c.layer_01)
        .border(1.0, k.c.border_strong)
        .on_press(|_: &mut App| {})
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

fn prompt_overlay(s: &App, k: &Kit) -> El {
    let Some(p) = &s.prompt else { return el(); };
    let danger = matches!(p.kind, PromptKind::Delete { .. });
    let (title, hint, confirm_label) = match &p.kind {
        PromptKind::NewFile => (
            "New file",
            "Path relative to the workspace. Missing folders are created.",
            "Create",
        ),
        PromptKind::NewFolder => ("New folder", "Folder path relative to the workspace.", "Create"),
        PromptKind::Rename { .. } => (
            "Rename",
            "New path relative to the workspace. Open tabs follow the rename.",
            "Rename",
        ),
        PromptKind::Delete { .. } => ("Delete", "", "Delete"),
    };
    let confirm_key = if danger { "prompt-confirm" } else { "prompt-submit" };
    let cancel = row().key("prompt-cancel").child(
        Button::new("Cancel")
            .variant(ButtonVariant::Ghost)
            .control_size(ControlSize::Small)
            .on_press(|s: &mut App, tx: &mut Tx| s.cancel_prompt(tx))
            .build(k),
    );
    let confirm = row().key(confirm_key).child(
        Button::new(confirm_label)
            .variant(if danger { ButtonVariant::Danger } else { ButtonVariant::Submit })
            .control_size(ControlSize::Small)
            .on_press(|s: &mut App, tx: &mut Tx| s.submit_prompt(tx))
            .build(k),
    );

    let mut card = if let PromptKind::Delete { path } = &p.kind {
        col()
            .key("prompt-card")
            .focusable(true)
            .on_key(|s: &mut App, ev: &KeyEvent, tx: &mut Tx| s.prompt_key(ev, tx))
            .w(520.0)
            .padding(16.0)
            .gap(10.0)
            .radius(12.0)
            .fill(k.c.layer_01)
            .border(1.0, k.c.border_strong)
            .on_press(|_: &mut App| {})
            .child(text("Delete file or folder?").font(k.ty.ui_medium).color(k.c.text_base))
            .child(
                text(format!(
                    "Delete \"{path}\"? This cannot be undone. Folders are deleted recursively."
                ))
                .font(k.ty.ui)
                .color(k.c.text_muted)
                .wrap(),
            )
    } else {
        let placeholder = match &p.kind {
            PromptKind::NewFile => "path/to/file.ext",
            PromptKind::NewFolder => "path/to/folder",
            _ => "new/path",
        };
        let input = TextInput::new(&p.input)
            .placeholder(placeholder)
            .label(title)
            .width(None)
            .on_edit(|s: &mut App| -> &mut rune::TextEdit { &mut s.prompt.as_mut().expect("prompt open").input })
            .on_key_preview(|s: &mut App, ev: &KeyEvent, tx: &mut Tx| s.prompt_key(ev, tx))
            .build(k);
        col()
            .key("prompt-card")
            .w(560.0)
            .padding(16.0)
            .gap(10.0)
            .radius(12.0)
            .fill(k.c.layer_01)
            .border(1.0, k.c.border_strong)
            .on_press(|_: &mut App| {})
            .child(text(title).font(k.ty.ui_medium).color(k.c.text_base))
            .child(text(hint).font(k.ty.small).color(k.c.text_muted))
            .child(el().key("prompt-input").w_full().child(input))
    };
    if let Some(err) = &p.error {
        card = card.child(text(err.clone()).font(k.ty.small).color(k.c.danger.fg));
    }
    card = card.child(
        row()
            .w_full()
            .gap(8.0)
            .items_center()
            .child(text("↵ confirm · esc cancel").font(k.ty.small).color(k.c.text_faint))
            .child(row().grow(1.0))
            .child(cancel)
            .child(confirm),
    );

    col()
        .key("prompt-scrim")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .items_center()
        .pt(110.0)
        .fill(k.c.scrim)
        .on_press(|s: &mut App, tx: &mut Tx| s.cancel_prompt(tx))
        .child(card)
}

/// Small helper shared with the palette: display name for a row, used by tests.
#[allow(dead_code)]
pub fn row_title(r: &PaletteRow) -> String {
    match r {
        PaletteRow::File { rel } => rel.clone(),
        PaletteRow::Command { label, .. } => label.to_string(),
        PaletteRow::Branch { name, .. } => name.clone(),
    }
}

/// Keeps `kind_for` and `file_name` referenced from UI code paths that predate tabs.
#[allow(dead_code)]
pub fn describe_path(rel: &str) -> String {
    format!("{} ({:?})", file_name(rel), kind_for(rel))
}
