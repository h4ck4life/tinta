//! All rendering for Tinta. `view` is a pure function of [`App`]; every button and key handler
//! mutates the app in a queued callback.

use rune::{Color, Cx, El, ScrollSpec, TextStyle, Tx, col, el, row, text};
use rune_kit::diff::{DiffMode, DiffView};
use rune_kit::{
    Button, ButtonVariant, CodeEditor, ControlSize, FileNode, Kit, Markdown, MarkdownStyle, SegmentedControl,
    TextInput, Tree, TreeItem,
};

use crate::app::{
    App, DocKind, PaletteKind, PaletteRow, Tab, ViewMode, file_name, kind_for, language_for, palette_key,
    palette_rows, view_from_index, view_index,
};
use crate::theme::{DIAGRAM_PRESETS, diagram_style};

pub fn view(s: &App, cx: &mut Cx<App>) -> El {
    let dark = s.dark_override.unwrap_or_else(|| cx.system_dark());
    let k = rune_theme_opencode::kit(dark);
    let mut body_row = row().key("body").w_full().grow(1.0).min_h(0.0).min_w(0.0);
    if s.sidebar_open {
        body_row = body_row.child(sidebar(s, k));
    }
    body_row = body_row.child(main_pane(s, k, dark));
    let body = col()
        .key("app")
        .w_full()
        .h_full()
        .fill(k.c.bg_base)
        .child(top_bar(s, k, dark))
        .child(body_row)
        .child(status_bar(s, k));
    let mut layers = Vec::new();
    if s.palette.is_some() {
        layers.push(palette_overlay(s, k));
    }
    rune_kit::root(body, layers)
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

fn top_bar(s: &App, k: &Kit, dark: bool) -> El {
    let mut tabs = row().key("tabs").gap(3.0).items_center().min_w(0.0).grow(1.0).h_full();
    for (i, tab) in s.tabs.iter().enumerate() {
        tabs = tabs.child(tab_chip(s, i, tab, k));
    }
    tabs = tabs.child(changes_chip(s, k));
    row()
        .key("top")
        .w_full()
        .h(44.0)
        .px(12.0)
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
        .on_press(move |s: &mut App| {
            s.active = i;
            s.show_changes = false;
        })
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

fn changes_chip(s: &App, k: &Kit) -> El {
    let active = s.show_changes;
    let n = s.changed.len();
    let mut r = row()
        .key("tab-changes")
        .h(28.0)
        .px(9.0)
        .gap(6.0)
        .items_center()
        .radius(6.0)
        .fill(if active { k.c.layer_03 } else { Color::TRANSPARENT })
        .hover_fill(k.c.hover)
        .on_press(|s: &mut App| s.show_changes_view())
        .child(text("Changes").font(k.ty.ui).color(if active { k.c.text_base } else { k.c.text_muted }));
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
    r
}

fn sidebar(s: &App, k: &Kit) -> El {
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
    .scroll_bar(true)
    .build(s, k)
    .grow(1.0)
    .min_h(0.0)
    .min_w(0.0);

    let mut col_side = col()
        .key("sidebar")
        .w(256.0)
        .h_full()
        .min_h(0.0)
        .px(10.0)
        .pt(10.0)
        .pb(8.0)
        .gap(8.0)
        .fill(k.c.layer_01)
        .child(
            row()
                .w_full()
                .items_center()
                .gap(6.0)
                .child(text("EXPLORER").font(TextStyle::new(10.5, 600.0)).color(k.c.text_faint))
                .child(row().grow(1.0))
                .child(
                    Button::new("↻")
                        .variant(ButtonVariant::Ghost)
                        .control_size(ControlSize::Small)
                        .help("Reload files and changes")
                        .on_press(|s: &mut App| s.refresh_all())
                        .build(k),
                ),
        )
        .child(filter)
        .child(tree);
    if !s.changed.is_empty() {
        let mut list = col().key("side-changes").w_full().gap(1.0);
        for (i, c) in s.changed.iter().take(4).enumerate() {
            let (ch, color) = match c.status {
                'A' => ("A", k.c.success.fg),
                'D' => ("D", k.c.danger.fg),
                'M' => ("M", k.c.warning.fg),
                _ => ("•", k.c.text_faint),
            };
            let meta = if c.binary { "binary".to_string() } else { format!("+{} −{}", c.added, c.deleted) };
            list = list.child(
                row()
                    .key(format!("side-change-{i}"))
                    .w_full()
                    .h(24.0)
                    .px(6.0)
                    .gap(8.0)
                    .items_center()
                    .radius(5.0)
                    .hover_fill(k.c.hover)
                    .on_press(|s: &mut App| s.show_changes_view())
                    .child(text(ch).font(k.ty.mono).color(color))
                    .child(text(file_name(&c.rel).to_string()).font(k.ty.ui).color(k.c.text_muted).max_lines(1))
                    .child(row().grow(1.0))
                    .child(text(meta).font(k.ty.small).color(k.c.text_faint).max_lines(1)),
            );
        }
        col_side = col_side
            .child(el().w_full().h(1.0).fill(k.c.border_weak))
            .child(
                row()
                    .w_full()
                    .items_center()
                    .gap(6.0)
                    .child(text("CHANGES").font(TextStyle::new(10.5, 600.0)).color(k.c.text_faint))
                    .child(row().grow(1.0))
                    .child(
                        Button::new("Diff")
                            .variant(ButtonVariant::Ghost)
                            .control_size(ControlSize::Small)
                            .on_press(|s: &mut App| s.show_changes_view())
                            .build(k),
                    ),
            )
            .child(list);
    }
    let mut foot = row().w_full().gap(6.0).items_center();
    if !s.branch.is_empty() {
        foot = foot.child(text(format!("⎇ {}", s.branch)).font(k.ty.small).color(k.c.text_faint).max_lines(1));
    }
    foot = foot.child(row().grow(1.0)).child(
        text(format!("{} files", s.files.len()))
            .font(k.ty.small)
            .color(k.c.text_faint),
    );
    col_side = col_side.child(foot);
    col_side
}

fn node_label(n: &FileNode<()>) -> &str {
    n.label()
}

fn main_pane(s: &App, k: &Kit, dark: bool) -> El {
    let pane = col().key("main").grow(1.0).min_w(0.0).min_h(0.0).h_full().fill(k.c.bg_base);
    if s.show_changes {
        return pane.child(changes_header(s, k)).child(changes_body(s, k));
    }
    let Some(tab) = s.tabs.get(s.active) else {
        return pane.child(welcome(s, k));
    };
    pane.child(tab_header(tab, k)).child(tab_body(s, tab, k, dark))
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

fn tab_body(s: &App, tab: &Tab, k: &Kit, dark: bool) -> El {
    let needs_editor = tab.view != ViewMode::Preview || matches!(tab.kind, DocKind::Code | DocKind::Text);
    match tab.kind {
        DocKind::Markdown => match tab.view {
            ViewMode::Source => editor_pane(tab, k),
            ViewMode::Split => split_panes(editor_pane(tab, k), markdown_preview(tab, k, true), k),
            ViewMode::Preview => markdown_preview(tab, k, false),
        },
        DocKind::Mermaid => match tab.view {
            ViewMode::Source => editor_pane(tab, k),
            ViewMode::Split => split_panes(editor_pane(tab, k), diagram_pane(s, tab, k, dark), k),
            ViewMode::Preview => diagram_pane(s, tab, k, dark),
        },
        DocKind::Code | DocKind::Text => {
            let _ = needs_editor;
            editor_pane(tab, k)
        }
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

fn editor_pane(tab: &Tab, k: &Kit) -> El {
    let lang = match tab.kind {
        DocKind::Markdown => Some("markdown".to_string()),
        DocKind::Mermaid => None,
        _ => language_for(&tab.rel).map(str::to_string),
    };
    let build_editor = |lang: Option<String>| {
        CodeEditor::new(&tab.edit)
            .key("editor")
            .label(format!("Editor: {}", tab.rel))
            .language_opt(lang)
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
            .build(k)
    };
    let editor = build_editor(lang);
    col()
        .key("editor-pane")
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .h_full()
        .fill(k.c.bg_base)
        .child(editor.h_full())
}

fn markdown_preview(tab: &Tab, k: &Kit, split: bool) -> El {
    // Keep Mermaid fences inside the column: a narrower diagram budget in the split half lets
    // Rune re-lay wide flowcharts out vertically or scale them down instead of clipping them.
    let width = if split { 400.0 } else { 800.0 };
    let style = MarkdownStyle::from_kit(k)
        .diagram_max_width(width)
        .diagram_min_scale(0.0);
    let md = Markdown::new(tab.edit.text.clone())
        .key("md-preview")
        .style(style)
        .selectable(true)
        .build(k);
    col()
        .key("md-scroll")
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .h_full()
        .fill(k.c.bg_base)
        .scroll(ScrollSpec { stick_bottom: false })
        .child(col().w_full().padding(22.0).child(md))
}

fn diagram_pane(s: &App, tab: &Tab, k: &Kit, dark: bool) -> El {
    let _ = dark;
    let src = tab.edit.text.as_str();
    let preset = tab.diagram_style.min(DIAGRAM_PRESETS.len() - 1);
    let style = diagram_style(k, preset);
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
                .child(viewer),
        );
    let _ = s;
    pane
}

fn changes_header(s: &App, k: &Kit) -> El {
    let adds: usize = s.changed.iter().map(|c| c.added).sum();
    let dels: usize = s.changed.iter().map(|c| c.deleted).sum();
    let split = s.diff_mode == DiffMode::Split;
    let summary = match s.changed.len() {
        0 => "clean".to_string(),
        1 => format!("1 file  +{adds} −{dels}"),
        n => format!("{n} files  +{adds} −{dels}"),
    };
    row()
        .key("changes-header")
        .w_full()
        .h(40.0)
        .px(14.0)
        .gap(10.0)
        .items_center()
        .fill(k.c.bg_base)
        .child(text("Working tree").font(k.ty.ui_medium).color(k.c.text_base))
        .child(text(summary).font(k.ty.small).color(k.c.text_muted))
        .child(row().grow(1.0))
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
    if s.changed.is_empty() {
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

fn status_bar(s: &App, k: &Kit) -> El {
    let mut left = row().gap(10.0).items_center().min_w(0.0).grow(1.0);
    if let Some((msg, _)) = &s.status {
        left = left.child(text(msg.clone()).font(k.ty.small).color(k.c.text_base).max_lines(1));
    } else if s.show_changes {
        left = left.child(
            text(format!("git · {} change(s) against HEAD", s.changed.len()))
                .font(k.ty.small)
                .color(k.c.text_muted),
        );
    } else if let Some(tab) = s.tabs.get(s.active) {
        let lines = tab.edit.text.lines().count().max(1);
        let lang = match tab.kind {
            DocKind::Markdown => "Markdown",
            DocKind::Mermaid => "Mermaid",
            DocKind::Code => language_for(&tab.rel).unwrap_or("Code"),
            DocKind::Text => "Plain text",
        };
        left = left
            .child(text(lang).font(k.ty.small).color(k.c.text_muted))
            .child(text(format!("{lines} lines")).font(k.ty.small).color(k.c.text_faint))
            .child(text("UTF-8").font(k.ty.small).color(k.c.text_faint))
            .child(text(tab.rel.clone()).font(k.ty.small).color(k.c.text_faint).max_lines(1));
    } else {
        left = left.child(text("Ready").font(k.ty.small).color(k.c.text_faint));
    }
    let mut right = row().gap(10.0).items_center();
    if !s.branch.is_empty() {
        right = right.child(text(format!("⎇ {}", s.branch)).font(k.ty.small).color(k.c.text_faint));
    }
    right = right.child(text("tinta").font(k.ty.small).color(k.c.text_faint));
    row()
        .key("status")
        .w_full()
        .h(24.0)
        .px(12.0)
        .gap(12.0)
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
                .child(text("No matches").font(k.ty.ui).color(k.c.text_muted)),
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

/// Small helper shared with the palette: display name for a row, used by tests.
#[allow(dead_code)]
pub fn row_title(r: &PaletteRow) -> String {
    match r {
        PaletteRow::File { rel } => rel.clone(),
        PaletteRow::Command { label, .. } => label.to_string(),
    }
}

/// Keeps `kind_for` and `file_name` referenced from UI code paths that predate tabs.
#[allow(dead_code)]
pub fn describe_path(rel: &str) -> String {
    format!("{} ({:?})", file_name(rel), kind_for(rel))
}
