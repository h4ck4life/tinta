//! Tinta — a lean, keyboard-first text editor with a file tree, git working-tree diffs and a
//! Markdown/Mermaid preview with a Pele-style diagram studio.
//!
//! Run it on a folder:
//!
//! ```text
//! cargo run --release -- .
//! ```
//!
//! Headless snapshots (debug builds include Rune's tooling CLI):
//!
//! ```text
//! TINTA_DEMO=1 cargo run -- --snap /tmp/tinta-preview.png --scene preview --size 1180x760
//! ```

#![forbid(unsafe_code)]

mod app;
mod coverage;
mod demo;
mod format;
mod image_view;
mod lsp;
mod paths;
mod settings;
mod theme;
mod trash;
mod ui;

use std::collections::HashSet;
use std::path::PathBuf;

use rune::{AppSpec, KeyEvent, TextEdit, Tx, WindowPlacement};

use crate::app::{App, Palette, PaletteKind};

fn init() -> App {
    if std::env::var_os("TINTA_DEMO").is_some() {
        return demo::demo_app();
    }
    let (root, mut open_rel) = resolve_root();
    if open_rel.is_none() {
        if let Ok(open) = std::env::var("TINTA_OPEN") {
            if !open.is_empty() {
                open_rel = Some(open);
            }
        }
    }
    let explicit_file = open_rel.is_some();
    let mut app = App::load(root, open_rel);
    if let Some(path) = settings::default_path() {
        let saved = settings::Settings::load(&path);
        app.enable_persistence(path.clone(), saved, !explicit_file);
        if !explicit_file {
            let registry_path = settings::windows_path(&path);
            let _lock = settings::acquire_file_lock(&registry_path.with_extension("lock"));
            let mut registry = settings::WindowRegistry::load(&registry_path);
            let before = registry.windows.clone();
            app.restore_queue = prune_registry(&mut registry);
            if _lock.is_some() && registry.windows != before {
                let _ = registry.save(&registry_path);
            }
        }
    }
    app
}

fn init_demo() -> App {
    demo::demo_app()
}

const DEMO_SCENES: &[(&str, fn(&mut App))] = &[
    ("source", scene_source),
    ("minimap", scene_minimap),
    ("preview", scene_preview),
    ("guide", scene_guide),
    ("image", scene_image),
    ("image-zoomed", scene_image_zoomed),
    ("svg", scene_svg),
    ("svg-source", scene_svg_source),
    ("diagram", scene_diagram),
    ("diagram-paper", scene_diagram_paper),
    ("diff", scene_diff),
    ("diff-split", scene_diff_split),
    ("diff-one", scene_diff_one),
    ("find", scene_find),
    ("replace", scene_replace),
    ("goto", scene_goto),
    ("markdown-split", scene_markdown_split),
    ("split", scene_split),
    ("split-ratio", scene_split_ratio),
    ("completion", scene_completion),
    ("symbols", scene_symbols),
    ("workspace-symbols", scene_workspace_symbols),
    ("snippets", scene_snippets),
    ("signature", scene_signature),
    ("shortcuts", scene_shortcuts),
    ("history", scene_history),
    ("history-search", scene_history_search),
    ("history-compare", scene_history_compare),
    ("git-graph", scene_git_graph),
    ("blame", scene_blame),
    ("search", scene_search),
    ("search-progress", scene_search_progress),
    ("newfile", scene_newfile),
    ("delete", scene_delete),
    ("palette", scene_palette),
    ("commands", scene_commands),
    ("branches", scene_branches),
    ("pull-mode", scene_pull_mode),
    ("push-options", scene_push_options),
    ("scm", scene_scm),
    ("conflict", scene_conflict),
    ("rebase-conflict", scene_rebase_conflict),
    ("rebase-todo", scene_rebase_todo),
    ("problems", scene_problems),
    ("quick-fix", scene_quick_fix),
    ("formatting", scene_formatting),
    ("hover", scene_hover),
    ("rename", scene_rename),
    ("tree-rename", scene_tree_rename),
    ("tree-drag", scene_tree_drag),
    ("tree-copy", scene_tree_copy),
    ("python", scene_python),
    ("typescript", scene_typescript),
    ("bigfont", scene_bigfont),
    ("bigpreview", scene_bigpreview),
    ("light", scene_light),
    ("light-diff", scene_light_diff),
    ("light-source", scene_light_source),
    ("folded", scene_folded),
    ("wrap", scene_wrap),
    ("multicursor", scene_multicursor),
    ("save-guard", scene_save_guard),
    ("git-error", scene_git_error),
    ("coverage", scene_coverage),
    ("coverage-popover", scene_coverage_popover),
    ("file-compare", scene_file_compare),
];

fn editor_spec(init: fn() -> App) -> AppSpec<App> {
    AppSpec {
        min_size: Some((900.0, 560.0)),
        scenes: DEMO_SCENES,
        fonts: rune_theme_opencode::FONTS,
        families: rune_theme_opencode::FAMILIES,
        setup: Some(setup),
        poll: Some(poll),
        on_key: Some(on_key),
        ..AppSpec::new("tinta", (1180.0, 760.0), init, ui::view)
    }
}

fn configure_app(app: rune::App<App>) -> rune::App<App> {
    app.modifier_keys()
        .on_close_request(app::on_close_request)
        .on_quit_request(app::on_quit_request)
        .on_placement(app::on_window_placement)
        .on_close(|s: &mut App, _tx: &mut Tx| s.handle_window_close(rune::quitting()))
        // No wheel easing / trackpad coasting: scrolling lands exactly where the gesture ends.
        .wheel_glide(false)
        .trackpad_momentum(false)
}

fn build_app(demo: bool) -> rune::App<App> {
    if demo {
        return configure_app(rune::App::new(editor_spec(init_demo)));
    }
    let state = init();
    let placement: Option<WindowPlacement> = state.window_placement;
    let app = rune::App::new(editor_spec(init)).with_state(state);
    let app = if let Some(placement) = placement {
        app.window_placement(placement)
    } else {
        app
    };
    configure_app(app)
}

fn secondary_state(
    root: PathBuf,
    open_rel: Option<String>,
    persist_path: Option<PathBuf>,
    window_id: &str,
) -> App {
    let restore_tabs = open_rel.is_none();
    let mut state = App::load(root, open_rel);
    if let Some(path) = persist_path {
        let saved = settings::Settings::load(&path);
        state.enable_window_persistence(path, saved, restore_tabs, window_id);
    }
    state
}

static NEXT_WINDOW: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(1);

/// Filters a persisted registry down to restorable windows (existing canonical roots, unique ids,
/// capped), skipping everything for an explicit-file launch.
fn restore_plan(
    registry: settings::WindowRegistry,
    explicit_file: bool,
) -> Vec<settings::WindowRecord> {
    if explicit_file {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for mut record in registry.windows {
        if !seen.insert(record.id.clone()) {
            continue;
        }
        let Some(canon) = paths::canonicalize_existing(&record.root) else { continue };
        if !canon.is_dir() {
            continue;
        }
        record.root = canon.to_string_lossy().into_owned();
        out.push(record);
        if out.len() >= settings::MAX_SECONDARY_WINDOWS {
            break;
        }
    }
    out
}

/// Drop stale/duplicate entries from a loaded registry and persist the pruned set, returning
/// the valid records to restore.
fn prune_registry(registry: &mut settings::WindowRegistry) -> Vec<settings::WindowRecord> {
    let plan = restore_plan(registry.clone(), false);
    registry.windows = plan.clone();
    plan
}

fn window_key_for(window_id: &str) -> String {
    let suffix = window_id.strip_prefix("secondary-").unwrap_or(window_id);
    format!("editor-{suffix}")
}

fn spawn_editor_window(
    record: settings::WindowRecord,
    open_rel: Option<String>,
    persist_path: Option<PathBuf>,
) -> Result<(), String> {
    let key = window_key_for(&record.id);
    let root = PathBuf::from(&record.root);
    let state = secondary_state(root, open_rel, persist_path.clone(), &record.id);
    let placement = state.window_placement;
    let app = rune::App::new(editor_spec(init)).with_state(state);
    let app = if let Some(placement) = placement {
        app.window_placement(placement)
    } else {
        app
    };
    let app = configure_app(app);
    let handle = rune::open_window(rune::WindowSpec::from_app(key, app));
    if let Some(err) = handle.failure() {
        if let Some(path) = &persist_path {
            settings::remove_window_record(path, &record.id);
        }
        Err(err)
    } else {
        Ok(())
    }
}

fn open_editor_window(
    root: PathBuf,
    open_rel: Option<String>,
    persist_path: Option<PathBuf>,
) -> Result<(), String> {
    let root = paths::canonicalize(&root);
    let root_str = root.to_string_lossy().into_owned();
    let record = if let Some(path) = &persist_path {
        settings::register_open_window(path, &root_str, open_rel.as_deref())?
    } else {
        let n = NEXT_WINDOW.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        settings::WindowRecord {
            id: format!("secondary-{n}"),
            root: root_str,
            open_rel: open_rel.clone(),
        }
    };
    spawn_editor_window(record, open_rel, persist_path)
}

fn restore_editor_window(
    record: settings::WindowRecord,
    persist_path: Option<PathBuf>,
) -> Result<(), String> {
    let root = PathBuf::from(&record.root);
    let session_exists = persist_path
        .as_ref()
        .map(|path| {
            let file = settings::session_path(path, &record.id, &record.root);
            file.is_file() && settings::Settings::load(&file).has_session_data()
        })
        .unwrap_or(false);
    let target_rel = if session_exists {
        None
    } else {
        record
            .open_rel
            .as_ref()
            .filter(|rel| root.join(rel).is_file())
            .cloned()
    };
    spawn_editor_window(record, target_rel, persist_path)
}

fn resolve_root() -> (PathBuf, Option<String>) {
    let extra = rune::extra_args();
    let mut picked: Option<PathBuf> = None;
    if let Some(root) = std::env::var_os("TINTA_ROOT") {
        if !root.is_empty() {
            picked = Some(PathBuf::from(root));
        }
    }
    if picked.is_none() {
        if let Some(arg) = extra.iter().find(|a| !a.starts_with('-')) {
            picked = Some(PathBuf::from(arg));
        }
    }
    if picked.is_none() && std::env::var_os("TINTA_DEMO").is_none() {
        // Real CLI launches have no Rune tooling flags; headless runs always pass one.
        let args: Vec<String> = std::env::args().skip(1).collect();
        let headless = args.iter().any(|a| {
            matches!(
                a.as_str(),
                "--snap" | "--tree" | "--script" | "--scene" | "--video" | "--trace" | "--strip" | "--html"
            )
        });
        if !headless {
            if let Some(arg) = args.into_iter().find(|a| !a.starts_with('-')) {
                picked = Some(PathBuf::from(arg));
            }
        }
    }
    let path = picked.unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
    let is_file = path.is_file();
    resolve_picked_path(path, is_file)
}

fn resolve_picked_path(path: PathBuf, is_file: bool) -> (PathBuf, Option<String>) {
    if is_file {
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        let raw = path.file_name().map(|n| n.to_string_lossy().into_owned());
        #[cfg(windows)]
        let name = raw.map(|n| n.replace('\\', "/"));
        #[cfg(not(windows))]
        let name = raw;
        (parent, name)
    } else if path.as_os_str().is_empty() {
        (PathBuf::from("."), None)
    } else {
        (path, None)
    }
}

fn open_palette_scene(s: &mut App, query: &str) {
    let mut q = TextEdit::new(query);
    q.set_caret(query.len());
    q.focused = false;
    s.palette = Some(Palette { kind: PaletteKind::Files, query: q, sel: 0 });
}

fn scene_source(s: &mut App) {
    s.show_changes = false;
    s.sidebar_open = true;
    if let Some(i) = s.tabs.iter().position(|t| t.rel == "src/main.rs") {
        s.active = i;
        s.tabs[i].view = app::ViewMode::Source;
    }
}

fn scene_minimap(s: &mut App) {
    s.show_changes = false;
    s.show_history = false;
    s.find = None;
    s.palette = None;
    s.sidebar_open = true;
    s.sidebar_tab = app::SidebarTab::Files;
    s.minimap = true;
    if let Some(i) = s.tabs.iter().position(|t| t.rel == "README.md") {
        s.activate_tab(i);
        s.tabs[i].view = app::ViewMode::Source;
        let mid = s.tabs[i]
            .edit
            .text
            .lines()
            .take(26)
            .map(|l| l.len() + 1)
            .sum::<usize>()
            .min(s.tabs[i].edit.text.len());
        s.tabs[i].edit.set_caret(mid);
        s.reset_scroll_sync();
    }
    s.set_status("Minimap: click or drag to navigate, wheel to scroll");
}

fn scene_preview(s: &mut App) {
    s.show_changes = false;
    s.sidebar_open = true;
    s.active = 0;
    if let Some(t) = s.tabs.get_mut(0) {
        t.view = app::ViewMode::Preview;
    }
}

fn scene_guide(s: &mut App) {
    s.show_changes = false;
    if let Some(i) = s.tabs.iter().position(|t| t.rel == "docs/guide.md") {
        s.active = i;
        if let Some(t) = s.tabs.get_mut(i) {
            t.view = app::ViewMode::Preview;
        }
    }
}

fn scene_image(s: &mut App) {
    s.show_changes = false;
    s.show_history = false;
    s.sidebar_open = true;
    if let Some(i) = s.tabs.iter().position(|t| t.rel == "assets/logo.png") {
        s.active = i;
    } else {
        s.tabs.push(app::Tab {
            rel: "assets/logo.png".to_string(),
            edit: TextEdit::new(""),
            saved: String::new(),
            kind: app::DocKind::Image,
            view: app::ViewMode::Preview,
            diagram_style: 0,
            mtime: None,
            disk_conflict: false,
            layout: rune_kit::CodeLayoutHandle::new(),
            scroll_line: None,
            pending_scroll: None,
            preview_scroll_y: None,
            pending_preview_restore: false,
            image_view: Default::default(),
        });
        s.active = s.tabs.len() - 1;
    }
}

fn scene_image_zoomed(s: &mut App) {
    scene_image(s);
    if let Some(tab) = s.tabs.get_mut(s.active) {
        tab.image_view.manual_zoom = Some(3.0);
    }
}

fn scene_svg(s: &mut App) {
    s.show_changes = false;
    s.show_history = false;
    s.sidebar_open = true;
    if let Some(i) = s.tabs.iter().position(|t| t.rel == "assets/badge.svg") {
        s.active = i;
        s.tabs[i].view = app::ViewMode::Preview;
    } else {
        s.tabs.push(app::Tab {
            rel: "assets/badge.svg".to_string(),
            edit: TextEdit::new(demo::BADGE_SVG),
            saved: demo::BADGE_SVG.to_string(),
            kind: app::DocKind::Svg,
            view: app::ViewMode::Preview,
            diagram_style: 0,
            mtime: None,
            disk_conflict: false,
            layout: rune_kit::CodeLayoutHandle::new(),
            scroll_line: None,
            pending_scroll: None,
            preview_scroll_y: None,
            pending_preview_restore: false,
            image_view: Default::default(),
        });
        s.active = s.tabs.len() - 1;
    }
}

fn scene_svg_source(s: &mut App) {
    scene_svg(s);
    if let Some(tab) = s.tabs.get_mut(s.active) {
        tab.view = app::ViewMode::Source;
    }
}

fn scene_diagram(s: &mut App) {
    s.show_changes = false;
    s.sidebar_open = true;
    if let Some(i) = s.tabs.iter().position(|t| t.rel == "docs/architecture.mmd") {
        s.active = i;
        if let Some(t) = s.tabs.get_mut(i) {
            t.view = app::ViewMode::Split;
            t.diagram_style = 2;
        }
    }
}

fn scene_diagram_paper(s: &mut App) {
    scene_diagram(s);
    if let Some(t) = s.tabs.get_mut(s.active) {
        t.diagram_style = 1;
        t.view = app::ViewMode::Preview;
    }
}

fn scene_diff(s: &mut App) {
    s.palette = None;
    s.show_changes_view();
}

fn scene_diff_split(s: &mut App) {
    scene_diff(s);
    s.set_diff_mode(rune_kit::diff::DiffMode::Split);
}

fn scene_diff_one(s: &mut App) {
    scene_diff(s);
    s.open_change("src/main.rs", true);
}

fn scene_find(s: &mut App) {
    s.show_changes = false;
    s.active = 0;
    if let Some(t) = s.tabs.get_mut(0) {
        t.view = app::ViewMode::Source;
    }
    let text = s.tabs[0].edit.text.clone();
    let query = TextEdit::new("Mermaid");
    let matches = app::find_matches(&text, &query.text);
    if let Some(&(a, b)) = matches.first() {
        s.tabs[0].edit.set_selection(a, b);
    }
    let mut f = app::FindState::new(query, None, false);
    f.matches = matches;
    s.find = Some(f);
}

fn scene_replace(s: &mut App) {
    scene_find(s);
    if let Some(f) = &mut s.find {
        f.show_replace = true;
        f.replace = TextEdit::new("diagram");
        f.whole_word = true;
    }
}

fn scene_goto(s: &mut App) {
    s.show_changes = false;
    s.active = 0;
    if let Some(t) = s.tabs.get_mut(0) {
        t.view = app::ViewMode::Source;
    }
    s.prompt = Some(app::Prompt {
        kind: app::PromptKind::GoToLine,
        input: TextEdit::new("42:7"),
        error: None,
    });
}

fn scene_markdown_split(s: &mut App) {
    s.show_changes = false;
    s.sidebar_open = true;
    s.active = 0;
    if let Some(t) = s.tabs.get_mut(0) {
        t.view = app::ViewMode::Split;
    }
    s.scroll_sync = true;
}

fn scene_split(s: &mut App) {
    s.show_changes = false;
    s.show_history = false;
    s.sidebar_open = true;
    s.find = None;
    if let Some(i) = s.tabs.iter().position(|t| t.rel == "src/main.rs") {
        s.activate_tab(i);
        s.toggle_split_editor();
    }
    s.focus_group(app::GroupId::Left);
    if let Some(i) = s.tabs.iter().position(|t| t.rel == "README.md") {
        s.activate_tab(i);
        if let Some(t) = s.tabs.get_mut(i) {
            t.view = app::ViewMode::Split;
        }
    }
    s.focus_group(app::GroupId::Left);
    s.reset_scroll_sync_in(app::GroupId::Left);
    s.reset_scroll_sync_in(app::GroupId::Right);
}

fn scene_split_ratio(s: &mut App) {
    scene_split(s);
    s.split_ratio = 0.62;
}

fn scene_completion(s: &mut App) {
    s.show_changes = false;
    s.show_history = false;
    s.find = None;
    s.palette = None;
    s.prompt = None;
    s.sidebar_open = true;
    if let Some(i) = s.tabs.iter().position(|t| t.rel == "scripts/demo.py") {
        s.activate_tab(i);
        if let Some(t) = s.tabs.get_mut(i) {
            if let Some(pos) = t.edit.text.find("task in enumerate") {
                t.edit.set_caret(pos + 2);
            }
        }
        s.editor_rects[0] = [270.0, 84.0, 910.0, 652.0];
        let mut tx = Tx::default();
        s.open_completion(&mut tx);
    }
}

fn scene_symbols(s: &mut App) {
    s.show_changes = false;
    s.show_history = false;
    s.find = None;
    s.prompt = None;
    s.sidebar_open = true;
    if let Some(i) = s.tabs.iter().position(|t| t.rel == "scripts/demo.py") {
        s.activate_tab(i);
        let mut tx = Tx::default();
        s.open_symbol_palette(&mut tx);
    }
}

fn scene_workspace_symbols(s: &mut App) {
    s.show_changes = false;
    s.show_history = false;
    s.find = None;
    s.prompt = None;
    s.sidebar_open = true;
    let mut tx = Tx::default();
    s.open_workspace_symbol_palette(&mut tx);
    if let Some(p) = &mut s.palette {
        p.query.replace_text("ta");
    }
}

fn scene_snippets(s: &mut App) {
    s.show_changes = false;
    s.show_history = false;
    s.find = None;
    s.palette = None;
    s.prompt = None;
    s.sidebar_open = true;
    let rel = "src/snippet_demo.rs";
    let body = "fn main() {\n    f\n}\n";
    s.tabs.push(app::Tab {
        rel: rel.to_string(),
        edit: TextEdit::new(body),
        saved: body.to_string(),
        kind: app::DocKind::Code,
        view: app::ViewMode::Source,
        diagram_style: 0,
        mtime: None,
        disk_conflict: false,
        layout: rune_kit::CodeLayoutHandle::new(),
        scroll_line: None,
        pending_scroll: None,
        preview_scroll_y: None,
        pending_preview_restore: false,
        image_view: Default::default(),
    });
    s.active = s.tabs.len() - 1;
    s.show_changes = false;
    s.show_history = false;
    let caret = body.find("    f\n").unwrap() + 5;
    s.tabs[s.active].edit.set_caret(caret);
    s.editor_rects[0] = [270.0, 84.0, 910.0, 652.0];
    let mut tx = Tx::default();
    s.open_completion(&mut tx);
}

fn scene_signature(s: &mut App) {
    s.show_changes = false;
    s.show_history = false;
    s.find = None;
    s.palette = None;
    s.prompt = None;
    s.sidebar_open = true;
    let rel = "src/signature_demo.rs";
    let body = "fn greet(name: &str, count: usize) -> String {\n    String::new()\n}\n\nfn main() {\n    let message = greet(\"world\", 3);\n}\n";
    s.tabs.push(app::Tab {
        rel: rel.to_string(),
        edit: TextEdit::new(body),
        saved: body.to_string(),
        kind: app::DocKind::Code,
        view: app::ViewMode::Source,
        diagram_style: 0,
        mtime: None,
        disk_conflict: false,
        layout: rune_kit::CodeLayoutHandle::new(),
        scroll_line: None,
        pending_scroll: None,
        preview_scroll_y: None,
        pending_preview_restore: false,
        image_view: Default::default(),
    });
    s.active = s.tabs.len() - 1;
    s.show_changes = false;
    s.show_history = false;
    let caret = body.find("greet(\"world\", ").unwrap() + "greet(\"world\", ".len();
    s.tabs[s.active].edit.set_caret(caret);
    s.editor_rects[0] = [270.0, 84.0, 910.0, 652.0];
    s.editor_field_focused = true;
    s.signature = app::signature_help_at(body, rel, caret);
}

fn scene_shortcuts(s: &mut App) {
    s.show_changes = false;
    s.active = 0;
    s.shortcuts_open = true;
}

fn scene_history(s: &mut App) {
    s.show_changes = false;
    s.sidebar_open = true;
    s.sidebar_tab = app::SidebarTab::Changes;
    s.show_history = true;
    s.git_pane_tab = app::GitPaneTab::History;
    s.select_history_commit(0);
}

fn scene_history_search(s: &mut App) {
    scene_history(s);
    s.history_query = TextEdit::new("tinta review");
    s.load_history();
    s.select_history_commit(0);
}

fn scene_history_compare(s: &mut App) {
    scene_history(s);
    s.history_compare = Some(app::HistoryCompare::FileWorkingTree("src/main.rs".to_string()));
}

fn scene_git_graph(s: &mut App) {
    scene_history(s);
}

fn inject_demo_blame(s: &mut App) {
    use crate::app::{BlameLine, BlameState};
    let Some(tab) = s.tabs.iter().find(|t| t.rel == "README.md") else { return };
    let commits = [
        ("a1b2c3d", "Alif", "2026-12-24", "Add LSP hover cards and workspace rename"),
        ("c8f74f8", "Alif", "2026-12-24", "Add live progress and cancellation to workspace search"),
        ("e16dbc2", "Maya", "2026-12-23", "Add LSP diagnostics, completion, quick fixes, and Problems panel"),
        ("6592f8b", "Alif", "2026-12-23", "Add Trash-backed delete, inline tree rename, and drag-and-drop moves"),
        ("53f3c4f", "Maya", "2026-12-22", "Add LSP hover cards and cross-file workspace rename"),
        ("b409a8d", "Alif", "2026-12-22", "Add Git operation continue/abort UI"),
    ];
    let text = tab.edit.text.clone();
    let lines: Vec<BlameLine> = text
        .lines()
        .enumerate()
        .map(|(i, code)| {
            let (short, author, date, summary) = commits[(i / 7) % commits.len()];
            BlameLine {
                line: i + 1,
                hash: format!("{short}0000000000000000000000000000000"),
                short: short.to_string(),
                author: author.to_string(),
                date: date.to_string(),
                summary: summary.to_string(),
                code: code.to_string(),
            }
        })
        .collect();
    s.blame = Some(BlameState { rel: "README.md".to_string(), lines, loading: false, error: None });
}

fn scene_blame(s: &mut App) {
    s.show_history = true;
    s.git_pane_tab = app::GitPaneTab::Blame;
    s.show_changes = false;
    s.find = None;
    s.palette = None;
    s.prompt = None;
    s.sidebar_open = true;
    s.sidebar_tab = app::SidebarTab::Changes;
    s.active = 0;
    inject_demo_blame(s);
}

fn scene_search(s: &mut App) {
    s.show_changes = false;
    s.sidebar_open = true;
    s.sidebar_tab = app::SidebarTab::Search;
    s.search_query = TextEdit::new("mermaid");
    s.search_match_case = false;
    s.run_search();
}

fn scene_search_progress(s: &mut App) {
    scene_search(s);
    s.search_pending = true;
    s.search_cancelled = false;
    s.search_total = 42;
    s.search_scanned = 17;
}

fn scene_newfile(s: &mut App) {
    s.show_changes = false;
    s.sidebar_open = true;
    s.sidebar_tab = app::SidebarTab::Files;
    s.active = 0;
    s.prompt = Some(app::Prompt {
        kind: app::PromptKind::NewFile,
        input: TextEdit::new("docs/notes.md"),
        error: None,
    });
}

fn scene_delete(s: &mut App) {
    s.prompt = Some(app::Prompt {
        kind: app::PromptKind::Delete { path: "docs/guide.md".to_string() },
        input: TextEdit::new(""),
        error: None,
    });
}

fn scene_palette(s: &mut App) {
    s.show_changes = false;
    s.active = 0;
    if let Some(t) = s.tabs.get_mut(0) {
        t.view = app::ViewMode::Split;
    }
    open_palette_scene(s, "ma");
}

fn scene_commands(s: &mut App) {
    s.show_changes = false;
    let mut q = TextEdit::new("");
    q.focused = false;
    s.palette = Some(Palette { kind: PaletteKind::Commands, query: q, sel: 0 });
}

fn scene_branches(s: &mut App) {
    s.show_changes = false;
    s.sidebar_tab = app::SidebarTab::Changes;
    s.active = 0;
    if let Some(t) = s.tabs.get_mut(0) {
        t.view = app::ViewMode::Split;
    }
    let mut q = TextEdit::new("");
    q.focused = false;
    s.palette = Some(Palette { kind: PaletteKind::Branches, query: q, sel: 0 });
}

fn scene_pull_mode(s: &mut App) {
    s.show_changes = false;
    s.sidebar_tab = app::SidebarTab::Changes;
    s.pull_mode = app::PullMode::Merge;
    s.active = 0;
    if let Some(t) = s.tabs.get_mut(0) {
        t.view = app::ViewMode::Split;
    }
    let mut q = TextEdit::new("");
    q.focused = false;
    s.palette = Some(Palette { kind: PaletteKind::PullMode, query: q, sel: 1 });
}

fn scene_scm(s: &mut App) {
    s.show_changes = false;
    s.sidebar_open = true;
    s.sidebar_tab = app::SidebarTab::Changes;
    s.active = 0;
    if let Some(t) = s.tabs.get_mut(0) {
        t.view = app::ViewMode::Split;
    }
}

fn scene_conflict(s: &mut App) {
    s.show_changes = false;
    s.show_history = false;
    s.find = None;
    s.palette = None;
    s.prompt = None;
    s.sidebar_open = true;
    s.sidebar_tab = app::SidebarTab::Changes;
    let rel = "src/merge_demo.rs";
    let body = "fn merge_demo() {\n<<<<<<< HEAD\n    println!(\"ours\");\n=======\n    println!(\"theirs\");\n>>>>>>> feature\n}\n";
    s.git_operation = app::GitOperation::Merge;
    s.merge_in_progress = true;
    if !s.conflicts.iter().any(|e| e.rel == rel) {
        s.conflicts.push(app::ChangedEntry {
            rel: rel.to_string(),
            status: '!',
            added: 0,
            deleted: 0,
            binary: false,
        });
    }
    if let Some(i) = s.tabs.iter().position(|t| t.rel == rel) {
        s.activate_tab(i);
    } else {
        s.tabs.push(app::Tab {
            rel: rel.to_string(),
            edit: TextEdit::new(body),
            saved: body.to_string(),
            kind: app::DocKind::Code,
            view: app::ViewMode::Source,
            diagram_style: 0,
            mtime: None,
            disk_conflict: false,
            layout: rune_kit::CodeLayoutHandle::new(),
        scroll_line: None,
        pending_scroll: None,
        preview_scroll_y: None,
        pending_preview_restore: false,
        image_view: Default::default(),
        });
        s.active = s.tabs.len() - 1;
        s.show_changes = false;
        s.show_history = false;
        s.reset_scroll_sync();
    }
}

fn scene_rebase_conflict(s: &mut App) {
    s.show_changes = false;
    s.show_history = false;
    s.find = None;
    s.palette = None;
    s.prompt = None;
    s.sidebar_open = true;
    s.sidebar_tab = app::SidebarTab::Changes;
    s.git_operation = app::GitOperation::Rebase;
    s.merge_in_progress = false;
    s.rebase_todo = Some(".git/rebase-merge/git-rebase-todo".to_string());
    let rel = "src/rebase_demo.rs";
    let body = "fn rebase_demo() {\n<<<<<<< HEAD\n    println!(\"upstream\");\n=======\n    println!(\"local commit\");\n>>>>>>> feature-change\n}\n";
    if !s.conflicts.iter().any(|e| e.rel == rel) {
        s.conflicts.push(app::ChangedEntry {
            rel: rel.to_string(),
            status: '!',
            added: 0,
            deleted: 0,
            binary: false,
        });
    }
    if let Some(i) = s.tabs.iter().position(|t| t.rel == rel) {
        s.activate_tab(i);
    } else {
        s.tabs.push(app::Tab {
            rel: rel.to_string(),
            edit: TextEdit::new(body),
            saved: body.to_string(),
            kind: app::DocKind::Code,
            view: app::ViewMode::Source,
            diagram_style: 0,
            mtime: None,
            disk_conflict: false,
            layout: rune_kit::CodeLayoutHandle::new(),
        scroll_line: None,
        pending_scroll: None,
        preview_scroll_y: None,
        pending_preview_restore: false,
        image_view: Default::default(),
        });
        s.active = s.tabs.len() - 1;
        s.show_changes = false;
        s.show_history = false;
        s.reset_scroll_sync();
    }
}

fn scene_rebase_todo(s: &mut App) {
    scene_rebase_conflict(s);
    let rel = ".git/rebase-merge/git-rebase-todo".to_string();
    s.rebase_todo = Some(rel.clone());
    let body = "# Rebase todo\npick 4d2c1ab Add Markdown scroll sync\npick 9a8b7c6 Polish Problems panel\npick 1f2e3d4 Add Git blame view\n";
    s.tabs.push(app::Tab {
        rel,
        edit: TextEdit::new(body),
        saved: body.to_string(),
        kind: app::DocKind::Code,
        view: app::ViewMode::Source,
        diagram_style: 0,
        mtime: None,
        disk_conflict: false,
        layout: rune_kit::CodeLayoutHandle::new(),
        scroll_line: None,
        pending_scroll: None,
        preview_scroll_y: None,
        pending_preview_restore: false,
        image_view: Default::default(),
    });
    s.active = s.tabs.len() - 1;
    s.show_changes = false;
    s.show_history = false;
    s.reset_scroll_sync();
}

fn scene_push_options(s: &mut App) {
    scene_scm(s);
    s.push_options = "ci.skip merge_request.create".to_string();
    let mut input = TextEdit::new(s.push_options.clone());
    input.focused = true;
    let len = input.text.len();
    input.set_selection(0, len);
    s.prompt = Some(app::Prompt {
        kind: app::PromptKind::PushOptions,
        input,
        error: None,
    });
}

fn inject_demo_diagnostics(s: &mut App) {
    use crate::lsp::{Diagnostic, Position, Range, Severity};
    let mut set = |rel: &str, d: Diagnostic| {
        s.diagnostics.entry(rel.to_string()).or_default().push(d);
    };
    set(
        "src/main.rs",
        Diagnostic {
            range: Range {
                start: Position { line: 4, character: 14 },
                end: Position { line: 4, character: 33 },
            },
            severity: Severity::Error,
            message: "mismatched types: expected `PathBuf`, found `&str`".into(),
            source: "rustc".into(),
            code: Some("E0308".into()),
        },
    );
    set(
        "src/main.rs",
        Diagnostic {
            range: Range {
                start: Position { line: 5, character: 8 },
                end: Position { line: 5, character: 12 },
            },
            severity: Severity::Warning,
            message: "unused variable: `root`".into(),
            source: "rustc".into(),
            code: Some("unused_variables".into()),
        },
    );
    set(
        "scripts/demo.py",
        Diagnostic {
            range: Range {
                start: Position { line: 10, character: 4 },
                end: Position { line: 10, character: 18 },
            },
            severity: Severity::Warning,
            message: "Variable `title` is not accessed".into(),
            source: "Pyright".into(),
            code: None,
        },
    );
}

fn inject_demo_quick_fixes(s: &mut App) {
    use crate::lsp::{CodeAction, FileEdits, Range, Position, TextEdit};
    let range = Range {
        start: Position { line: 4, character: 14 },
        end: Position { line: 4, character: 33 },
    };
    s.quick_fixes = vec![
        CodeAction {
            title: "Wrap with PathBuf::from(…)".into(),
            kind: Some("quickfix".into()),
            preferred: true,
            edits: vec![FileEdits {
                rel: "src/main.rs".into(),
                edits: vec![TextEdit {
                    range,
                    new_text: "PathBuf::from(\".\")".into(),
                }],
            }],
        },
        CodeAction {
            title: "Use `PathBuf::new()`".into(),
            kind: Some("quickfix".into()),
            preferred: false,
            edits: vec![FileEdits {
                rel: "src/main.rs".into(),
                edits: vec![TextEdit {
                    range,
                    new_text: "PathBuf::new()".into(),
                }],
            }],
        },
    ];
}

fn scene_problems(s: &mut App) {
    s.show_changes = false;
    s.show_history = false;
    s.find = None;
    s.palette = None;
    s.prompt = None;
    s.sidebar_open = true;
    s.sidebar_tab = app::SidebarTab::Problems;
    inject_demo_diagnostics(s);
    if let Some(i) = s.tabs.iter().position(|t| t.rel == "src/main.rs") {
        s.activate_tab(i);
        if let Some(t) = s.tabs.get_mut(i) {
            t.view = app::ViewMode::Source;
            let len = t.edit.text.len();
            t.edit.set_caret(len.min(119));
            t.edit.focused = true;
        }
    }
}

fn scene_quick_fix(s: &mut App) {
    scene_problems(s);
    inject_demo_quick_fixes(s);
    let mut query = TextEdit::new("");
    query.focused = true;
    s.palette = Some(app::Palette {
        kind: app::PaletteKind::QuickFixes,
        query,
        sel: 0,
    });
}

fn scene_formatting(s: &mut App) {
    scene_source(s);
    s.show_changes = false;
    s.show_history = false;
    s.find = None;
    s.prompt = None;
    s.hover = None;
    s.set_status("Formatted src/main.rs");
    let mut query = TextEdit::new("format");
    query.set_caret(6);
    query.focused = true;
    s.palette = Some(Palette { kind: PaletteKind::Commands, query, sel: 0 });
}

fn scene_hover(s: &mut App) {
    s.show_changes = false;
    s.show_history = false;
    s.find = None;
    s.palette = None;
    s.prompt = None;
    s.sidebar_open = true;
    if let Some(i) = s.tabs.iter().position(|t| t.rel == "src/main.rs") {
        s.activate_tab(i);
        let anchor = s.tabs[i].edit.text.find("PathBuf::from").unwrap_or(0);
        s.tabs[i].edit.set_caret(anchor);
        s.editor_rects[0] = [270.0, 84.0, 910.0, 652.0];
        s.hover = Some(app::HoverState {
            markdown: "```rust\nfn from(path: impl Into<PathBuf>) -> PathBuf\n```\n\n**`PathBuf`** · `std::path::PathBuf`\n\nA path buffer that owns an OS path. Use `PathBuf::from(...)` to build one from a string or path.\n\n---\n*std · struct PathBuf*".to_string(),
            range: None,
            anchor_byte: anchor,
            group: app::GroupId::Left,
            rel: "src/main.rs".to_string(),
            scroll_offset: [0.0, 0.0],
            sticky: true,
        });
    }
}

fn scene_rename(s: &mut App) {
    s.show_changes = false;
    s.show_history = false;
    s.find = None;
    s.palette = None;
    s.hover = None;
    s.sidebar_open = true;
    if let Some(i) = s.tabs.iter().position(|t| t.rel == "src/main.rs") {
        s.activate_tab(i);
        let anchor = s.tabs[i].edit.text.find("let root").map(|p| p + 4).unwrap_or(0);
        s.tabs[i].edit.set_caret(anchor);
        s.editor_rects[0] = [270.0, 84.0, 910.0, 652.0];
        s.rename_lsp = Some(app::RenameContext {
            rel: "src/main.rs".to_string(),
            byte: anchor,
        });
        let mut input = TextEdit::new("root");
        input.focused = true;
        input.set_selection(0, 4);
        s.prompt = Some(app::Prompt {
            kind: app::PromptKind::RenameSymbol { old: "root".to_string() },
            input,
            error: None,
        });
    }
}

fn open_demo_tab(s: &mut App, rel: &str) {
    s.show_changes = false;
    if let Some(i) = s.tabs.iter().position(|t| t.rel == rel) {
        s.active = i;
        if let Some(t) = s.tabs.get_mut(i) {
            t.view = app::ViewMode::Source;
        }
    }
}

fn scene_tree_rename(s: &mut App) {
    s.show_changes = false;
    s.show_history = false;
    s.find = None;
    s.palette = None;
    s.prompt = None;
    s.sidebar_open = true;
    s.sidebar_tab = app::SidebarTab::Files;
    s.tree.expand_to("README.md");
    s.tree.select("README.md");
    s.tree.begin_edit_stem("README.md", "README.md");
}

fn scene_tree_drag(s: &mut App) {
    s.show_changes = false;
    s.show_history = false;
    s.find = None;
    s.palette = None;
    s.prompt = None;
    s.sidebar_open = true;
    s.sidebar_tab = app::SidebarTab::Files;
    s.open_file("src/main.rs");
    s.tree.expand_to("src/main.rs");
    s.tree.select("src/main.rs");
    s.tree_drop_target = Some("docs".to_string());
    s.set_status("Drop onto a folder to move src/main.rs");
}

fn scene_tree_copy(s: &mut App) {
    scene_tree_drag(s);
    s.tree_drop_copy = true;
    s.set_status("Option/Alt-drop to copy src/main.rs → docs");
}

fn scene_python(s: &mut App) {
    open_demo_tab(s, "scripts/demo.py");
}

fn scene_typescript(s: &mut App) {
    open_demo_tab(s, "web/app.ts");
}

fn scene_bigfont(s: &mut App) {
    scene_source(s);
    s.font_size = 18.0;
}

fn scene_bigpreview(s: &mut App) {
    scene_preview(s);
    s.font_size = 17.0;
}

fn scene_light(s: &mut App) {
    s.dark_override = Some(false);
    scene_preview(s);
}

fn scene_light_diff(s: &mut App) {
    s.dark_override = Some(false);
    scene_diff(s);
}

fn scene_light_source(s: &mut App) {
    s.dark_override = Some(false);
    scene_source(s);
}

fn scene_folded(s: &mut App) {
    scene_source(s);
    s.show_history = false;
    s.find = None;
    s.palette = None;
    s.prompt = None;
    let rel = "src/main.rs".to_string();
    if let Some(list) = s.folds.get_mut(&rel) {
        for f in list.iter_mut().take(2) {
            f.collapsed = true;
        }
    }
    s.set_status(format!(
        "Folded regions · {} fold at cursor · {} unfold",
        ui::key_label("⌥⌘["),
        ui::key_label("⌥⌘]")
    ));
}

fn scene_wrap(s: &mut App) {
    s.show_changes = false;
    s.show_history = false;
    s.find = None;
    s.palette = None;
    s.sidebar_open = true;
    s.sidebar_tab = app::SidebarTab::Files;
    s.word_wrap = true;
    s.font_size = 16.0;
    if let Some(i) = s.tabs.iter().position(|t| t.rel == "README.md") {
        s.activate_tab(i);
        s.tabs[i].view = app::ViewMode::Source;
    }
}

fn scene_multicursor(s: &mut App) {
    scene_source(s);
    s.show_history = false;
    s.find = None;
    s.palette = None;
    s.prompt = None;
    if let Some(tab) = s.tabs.get_mut(s.active) {
        let needle = "let ";
        if let Some(pos) = tab.edit.text.find(needle) {
            tab.edit.set_selection(pos, pos + needle.len());
        }
    }
    s.add_next_occurrence();
    s.add_next_occurrence();
    s.set_status("Multi-cursor · Esc clears extra carets");
}

fn scene_git_error(s: &mut App) {
    scene_source(s);
    s.show_changes = false;
    s.show_history = false;
    s.git_error = Some(app::GitErrorState {
        summary: "Pull failed: branches diverged".to_string(),
        detail: "hint: Diverging branches can't be fast-forwarded, you need to either:\n  git pull --rebase <remote> <branch>\n  git pull --no-rebase <remote> <branch>\nfatal: Not possible to fast-forward, aborting.".to_string(),
        recovery: Some(app::GitRecovery::DivergedPull),
        open: true,
        copied: false,
    });
    s.set_status("Pull failed: branches diverged");
}

fn demo_coverage_report() -> coverage::CoverageReport {
    let mut files = std::collections::BTreeMap::new();
    let mut demo_lines = std::collections::BTreeMap::new();
    for line in [0usize, 1, 2, 5, 6, 7, 8, 11, 16, 17, 18] {
        demo_lines.insert(line, coverage::LineCoverage::new(2, None));
    }
    demo_lines.insert(13, coverage::LineCoverage::new(3, Some((2, 4))));
    demo_lines.insert(18, coverage::LineCoverage::new(2, Some((1, 2))));
    demo_lines.insert(19, coverage::LineCoverage::new(0, None));
    files.insert(
        "scripts/demo.py".to_string(),
        coverage::FileCoverage { lines: demo_lines },
    );
    let mut main_lines = std::collections::BTreeMap::new();
    for line in 0..8usize {
        main_lines.insert(line, coverage::LineCoverage::new(4, None));
    }
    files.insert(
        "src/main.rs".to_string(),
        coverage::FileCoverage { lines: main_lines },
    );
    coverage::CoverageReport { files }
}

fn scene_coverage(s: &mut App) {
    open_demo_tab(s, "scripts/demo.py");
    s.show_history = false;
    s.coverage_popover_open = false;
    s.set_demo_coverage("coverage/lcov.info", demo_coverage_report(), &[]);
}

fn scene_coverage_popover(s: &mut App) {
    scene_coverage(s);
    s.set_demo_coverage("coverage/lcov.info", demo_coverage_report(), &["scripts/demo.py"]);
    s.coverage_popover_open = true;
}

fn scene_file_compare(s: &mut App) {
    scene_source(s);
    s.show_changes = false;
    s.show_history = false;
    let mut diff = rune_kit::diff::DiffState::new(s.diff_staged.clone());
    diff.set_mode(s.diff_mode);
    s.file_compare = Some(app::FileCompareState {
        rel: "src/main.rs".to_string(),
        target: app::FileCompareTarget::Commit {
            hash: "a1b2c3d4e5f60718293a4b5c6d7e8f9012345678".to_string(),
            short: "a1b2c3d".to_string(),
            subject: "Compact crop controls: icon-only buttons, named captures".to_string(),
            author: "Alif".to_string(),
            date: "2026-05-23".to_string(),
        },
        diff,
        loading: false,
        error: None,
    });
}

fn scene_save_guard(s: &mut App) {
    scene_source(s);
    s.show_history = false;
    s.find = None;
    s.palette = None;
    if let Some(tab) = s.tabs.get_mut(s.active) {
        tab.edit.replace_text(format!("{}// unsaved edit\n", tab.edit.text));
    }
    s.prompt = Some(app::Prompt {
        kind: app::PromptKind::Quit,
        input: TextEdit::new(""),
        error: None,
    });
}

fn setup(s: &mut App, waker: rune::Waker) {
    s.set_search_waker(waker.clone());
    s.set_media_waker(waker.clone());
    s.set_lsp_waker(waker.clone());
    s.set_git_waker(waker.clone());
    s.set_coverage_waker(waker.clone());
    s.set_format_waker(waker);
    if !s.demo {
        s.enable_lsp();
        s.start_initial_coverage();
    }
}

fn on_key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    app::on_key(s, ev, tx)
}

fn poll(s: &mut App, dt: f64, tx: &mut Tx) -> bool {
    if let Some((root, open_rel)) = s.window_request.take() {
        match open_editor_window(root, open_rel, s.persist_path.clone()) {
            Ok(()) => s.set_status("Opened new window"),
            Err(e) => s.set_status(format!("Could not open window: {e}")),
        }
    }
    if s.window_id == "main" && !s.restore_queue.is_empty() {
        let record = s.restore_queue.remove(0);
        match restore_editor_window(record, s.persist_path.clone()) {
            Ok(()) => s.set_status("Restored window"),
            Err(e) => s.set_status(format!("Could not restore window: {e}")),
        }
    }
    app::poll(s, dt, tx)
}

fn main() {
    // Dock / taskbar / window icon: on macOS the .icns matches the app bundle (Retina sizes);
    // Windows and Linux windows take the PNG. Rune applies this before the first window shows.
    #[cfg(target_os = "macos")]
    let icon: &[u8] = include_bytes!("../assets/icon.icns");
    #[cfg(not(target_os = "macos"))]
    let icon: &[u8] = include_bytes!("../assets/icon.png");
    let _ = rune::set_app_icon(icon.to_vec());
    build_app(false).run();
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune::{Env, Key, Mods, PhysicalInput, PointerButton};

    fn test_git() -> std::process::Command {
        let mut cmd = std::process::Command::new("git");
        cmd.args(["-c", "core.autocrlf=false", "-c", "core.eol=lf", "-c", "init.defaultBranch=main"]);
        cmd
    }

    fn test_python() -> Option<String> {
        let candidates: &[&str] = if cfg!(windows) {
            &["python", "python3"]
        } else {
            &["python3", "python"]
        };
        for candidate in candidates {
            let probe = std::process::Command::new(candidate)
                .args([
                    "-c",
                    "import sys; raise SystemExit(0 if sys.version_info[0] == 3 else 1)",
                ])
                .output();
            if matches!(probe, Ok(out) if out.status.success()) {
                return Some((*candidate).to_string());
            }
        }
        None
    }

    fn runtime() -> rune::Runtime<App> {
        let mut rt = build_app(true).headless_runtime((1180.0, 760.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        rt
    }

    #[test]
    fn renders_editor_preview_diagram_diff_and_palette_headlessly() {
        for scene in [scene_source, scene_preview, scene_diagram, scene_diff, scene_palette] {
            let mut rt = runtime();
            rt.update(|s, _| scene(s));
            rt.frame(1.0 / 60.0);
            rt.frame(1.0 / 60.0);
            assert!(rt.find("app").is_some(), "root element exists");
        }
    }

    #[test]
    fn new_editor_state_scenes_render_and_multicursor_has_extra_carets() {
        for scene in [scene_folded, scene_wrap, scene_multicursor, scene_save_guard, scene_light_source] {
            let mut rt = runtime();
            rt.update(|s, _| scene(s));
            rt.frame(1.0 / 60.0);
            rt.frame(1.0 / 60.0);
            assert!(rt.find("app").is_some(), "root element exists");
        }
        let mut rt = runtime();
        rt.update(|s, _| scene_multicursor(s));
        rt.frame(1.0 / 60.0);
        assert!(rt.state.tabs[rt.state.active].edit.has_extra_carets(), "scene keeps secondary carets");
        let mut rt = runtime();
        rt.update(|s, _| scene_folded(s));
        rt.frame(1.0 / 60.0);
        let rel = rt.state.tabs[rt.state.active].rel.clone();
        assert!(rt.state.folds[&rel].iter().any(|f| f.collapsed), "folded scene collapses a range");
        let mut rt = runtime();
        rt.update(|s, _| scene_save_guard(s));
        rt.frame(1.0 / 60.0);
        assert!(matches!(rt.state.prompt.as_ref().map(|p| &p.kind), Some(app::PromptKind::Quit)));
        assert!(rt.state.tabs[rt.state.active].dirty(), "save guard scene has an unsaved tab");
    }

    #[test]
    fn command_p_key_opens_and_escape_closes_the_palette() {
        let mut rt = runtime();
        let ev = KeyEvent { key: Key::Command('p'), mods: Mods::CMD };
        rt.key(ev);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.palette.is_some(), "⌘P opens the palette");
        assert!(rt.find("palette-card").is_some(), "palette card is rendered");
        let esc = KeyEvent { key: Key::Escape, mods: Mods::default() };
        rt.key(esc);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.palette.is_none(), "Esc closes the palette");
    }

    #[test]
    fn file_shortcuts_do_not_target_active_tab_from_unrelated_focus() {
        let mut rt = runtime();
        rt.key(KeyEvent {
            key: Key::Command('f'),
            mods: Mods { shift: true, ..Mods::CMD },
        });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.sidebar_tab, app::SidebarTab::Search);
        let focused = rt
            .elements()
            .into_iter()
            .find(|e| e.focused)
            .map(|e| e.path.clone());
        assert!(focused.is_some(), "search input owns focus");
        rt.key(KeyEvent { key: Key::Function(2), mods: Mods::NONE });
        rt.frame(1.0 / 60.0);
        assert!(rt.state.prompt.is_none(), "F2 from search input does not rename active tab");
        rt.key(KeyEvent { key: Key::Backspace, mods: Mods::CMD });
        rt.frame(1.0 / 60.0);
        assert!(rt.state.prompt.is_none(), "Cmd+Backspace from search input does not delete active tab");
    }

    #[test]
    fn prompt_and_palette_cards_keep_keyboard_focus_and_escape_works() {
        let mut rt = runtime();
        rt.key(KeyEvent { key: Key::Command('n'), mods: Mods::CMD });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.prompt.is_some(), "new file prompt open");
        let card = rt
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("prompt-card"))
            .expect("prompt card")
            .rect;
        let (cx, cy) = (card[0] + card[2] - 14.0, card[1] + 14.0);
        rt.pointer_down(cx, cy);
        rt.pointer_up(cx, cy);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.prompt.is_some());
        rt.key(KeyEvent { key: Key::Text("x".into()), mods: Mods::NONE });
        rt.frame(1.0 / 60.0);
        assert_eq!(
            rt.state.prompt.as_ref().expect("prompt open").input.text,
            "x",
            "typing still reaches prompt input after clicking static card area"
        );
        rt.key(KeyEvent { key: Key::Escape, mods: Mods::NONE });
        rt.frame(1.0 / 60.0);
        assert!(rt.state.prompt.is_none(), "Escape closes prompt after card click");

        rt.key(KeyEvent { key: Key::Command('p'), mods: Mods::CMD });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.palette.is_some(), "file palette open");
        let card = rt
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("palette-card"))
            .expect("palette card")
            .rect;
        let (cx, cy) = (card[0] + card[2] - 10.0, card[1] + card[3] - 10.0);
        rt.pointer_down(cx, cy);
        rt.pointer_up(cx, cy);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.palette.is_some());
        rt.key(KeyEvent { key: Key::Text("m".into()), mods: Mods::NONE });
        rt.frame(1.0 / 60.0);
        assert_eq!(
            rt.state.palette.as_ref().expect("palette open").query.text,
            "m",
            "palette input still receives keys after clicking card padding"
        );
        rt.key(KeyEvent { key: Key::Escape, mods: Mods::NONE });
        rt.frame(1.0 / 60.0);
        assert!(rt.state.palette.is_none(), "Escape closes palette after card click");
    }

    #[test]
    fn command_shift_p_opens_commands_and_enter_runs_one() {
        let mut rt = runtime();
        let open = KeyEvent { key: Key::Command('p'), mods: Mods { shift: true, ..Mods::CMD } };
        rt.key(open);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.palette.as_ref().map(|p| p.kind), Some(PaletteKind::Commands));
        // Type "toggle sidebar" is too many keys; pick the first row (Open file…) is not it.
        // Move to "Toggle sidebar" by querying state directly through a short query.
        rt.update(|s, _| {
            if let Some(p) = &mut s.palette {
                p.query.replace_text("toggle sidebar");
                p.sel = 0;
            }
        });
        rt.frame(1.0 / 60.0);
        let enter = KeyEvent { key: Key::Enter, mods: Mods::default() };
        rt.key(enter);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.palette.is_none());
        assert!(!rt.state.sidebar_open, "the command ran");
    }

    #[test]
    fn editor_and_markdown_preview_scroll_with_the_wheel() {
        // Editor: a 160-line file so the CodeEditor's own scroll viewport overflows.
        let dir = std::env::temp_dir().join(format!("tinta-scroll-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut body = String::new();
        for i in 0..160 {
            body.push_str(&format!("line {i:03} of the scroll test\n"));
        }
        std::fs::write(dir.join("long.txt"), &body).unwrap();
        let app = App::load(dir.clone(), Some("long.txt".to_string()));
        let mut rt = rune::Runtime::new(app, ui::view, (1180.0, 760.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        let (ex, ey) = rt.find("editor").expect("editor element");
        rt.wheel(ex, ey, -240.0);
        for _ in 0..40 {
            rt.frame(1.0 / 60.0);
        }
        let editor_offset = rt.scroll_offset_f64("scroll");
        assert!(
            editor_offset.is_some_and(|(_, y)| y > 0.0),
            "wheel scrolls the editor: {editor_offset:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);

        // Markdown preview: the demo README is taller than the viewport.
        let mut rt = runtime();
        rt.update(|s, _| scene_preview(s));
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        let (mx, my) = rt.find("md-scroll").expect("markdown scroll viewport");
        rt.wheel(mx, my, -240.0);
        for _ in 0..40 {
            rt.frame(1.0 / 60.0);
        }
        let md_offset = rt.scroll_offset_f64("md-scroll");
        assert!(
            md_offset.is_some_and(|(_, y)| y > 0.0),
            "wheel scrolls the Markdown preview: {md_offset:?}"
        );
    }

    fn minimap_rect(rt: &rune::Runtime<App>, key: &str) -> [f32; 4] {
        rt.elements()
            .iter()
            .find(|e| !e.exiting && e.key.as_deref() == Some(key))
            .map(|e| e.rect)
            .unwrap_or_else(|| {
                let keys: Vec<_> = rt.elements().iter().filter_map(|e| e.key.clone()).collect();
                panic!("missing {key}; keys: {keys:?}")
            })
    }

    #[test]
    fn editor_minimap_tracks_scroll_click_drag_wheel_and_toggle() {
        let dir = std::env::temp_dir().join(format!("tinta-minimap-ui-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut body = String::new();
        for i in 0..240 {
            if i % 7 == 0 {
                body.push_str(&format!("// comment line {i}\n"));
            } else if i % 11 == 0 {
                body.push_str(&format!("fn helper_{i}() {{ let value = \"text {i}\"; }}\n"));
            } else {
                body.push_str(&format!("let value_{i} = compute({i});\n"));
            }
        }
        std::fs::write(dir.join("long.rs"), &body).unwrap();
        let mut app = App::load(dir.clone(), Some("long.rs".to_string()));
        app.dark_override = Some(true);
        app.minimap = true;
        let mut rt = rune::Runtime::new(app, ui::view, (1180.0, 760.0), Env::new(true, 1.0));
        let pump = |rt: &mut rune::Runtime<App>, frames: usize| {
            for _ in 0..frames {
                rt.update(|s, tx| {
                    app::poll(s, 1.0 / 60.0, tx);
                });
                rt.frame(1.0 / 60.0);
            }
        };
        rt.frame(0.0);
        pump(&mut rt, 4);
        assert!(rt.find("minimap").is_some(), "minimap element rendered");
        assert!(rt.find("minimap-canvas").is_some(), "minimap density canvas rendered");
        let thumb0 = minimap_rect(&rt, "minimap-thumb");
        let mini = minimap_rect(&rt, "minimap");
        let editor = minimap_rect(&rt, "editor");
        assert!(mini[0] >= editor[0] + editor[2] - 1.0, "minimap sits beside editor: {editor:?} {mini:?}");
        assert!((mini[2] - 68.0).abs() < 1.0, "fixed minimap width: {mini:?}");
        assert!(mini[3] > 500.0, "minimap spans the editor height: {mini:?}");
        assert!(rt.state.editor_rects[0][2] < editor[2] + 2.0, "editor_rects excludes minimap width");

        // Wheel over the editor scrolls; poll detects the offset and moves the minimap thumb.
        let (ex, ey) = rt.find("editor").expect("editor");
        rt.wheel(ex, ey, -300.0);
        pump(&mut rt, 30);
        let wheeled = rt.scroll_offset_f64("scroll").map(|(_, y)| y).unwrap_or(0.0);
        assert!(wheeled > 0.0, "wheel scrolled editor: {wheeled}");
        let anchor_after_wheel = rt.state.tabs[0].layout.read_anchor().unwrap().line;
        assert!(anchor_after_wheel > 0, "anchor advanced: {anchor_after_wheel}");
        let thumb1 = minimap_rect(&rt, "minimap-thumb");
        assert!(thumb1[1] > thumb0[1] + 1.0, "viewport thumb follows editor scroll: {thumb0:?} -> {thumb1:?}");
        rt.update(|s, tx| s.focus_editor(tx));
        pump(&mut rt, 2);
        let focused_before = rt
            .elements()
            .iter()
            .find(|e| e.focused)
            .map(|e| e.path.clone())
            .expect("editor input focused");

        // Click on the minimap lower down jumps the viewport with the click point centred.
        let cx = mini[0] + mini[2] * 0.5;
        let cy = mini[1] + 8.0 + (mini[3] - 16.0) * 0.78;
        rt.pointer_move(cx, cy);
        rt.pointer_down(cx, cy);
        pump(&mut rt, 1);
        rt.pointer_up(cx, cy);
        pump(&mut rt, 2);
        let clicked = rt.scroll_offset_f64("scroll").map(|(_, y)| y).unwrap_or(0.0);
        assert!(clicked > 600.0, "minimap click jumps far down: {clicked}");
        let anchor_after_click = rt.state.tabs[0].layout.read_anchor().unwrap().line;
        assert!(anchor_after_click > 95, "anchor jumped: {anchor_after_click}");
        let thumb2 = minimap_rect(&rt, "minimap-thumb");
        assert!(thumb2[1] > thumb1[1] + 20.0, "thumb jumped down: {thumb1:?} -> {thumb2:?}");
        let focused_after = rt
            .elements()
            .iter()
            .find(|e| e.focused)
            .map(|e| e.path.clone());
        assert_eq!(focused_after.as_deref(), Some(focused_before.as_str()), "minimap press preserves editor focus");
        let before_typing = rt.state.tabs[0].edit.text.len();
        rt.key(KeyEvent { key: Key::Text("x".into()), mods: Default::default() });
        pump(&mut rt, 2);
        assert_eq!(rt.state.tabs[0].edit.text.len(), before_typing + 1, "typing continues in editor after minimap click");

        // Dragging the minimap scrubs smoothly toward the bottom.
        rt.pointer_move(cx, mini[1] + 8.0 + (mini[3] - 16.0) * 0.45);
        rt.pointer_down(cx, mini[1] + 8.0 + (mini[3] - 16.0) * 0.45);
        pump(&mut rt, 1);
        rt.pointer_move(cx, mini[1] + 8.0 + (mini[3] - 16.0) * 0.72);
        pump(&mut rt, 1);
        rt.pointer_move(cx, mini[1] + 8.0 + (mini[3] - 16.0) * 0.95);
        pump(&mut rt, 1);
        rt.pointer_up(cx, mini[1] + 8.0 + (mini[3] - 16.0) * 0.95);
        pump(&mut rt, 2);
        let dragged = rt.scroll_offset_f64("scroll").map(|(_, y)| y).unwrap_or(0.0);
        assert!(dragged > clicked, "minimap drag moved further: {clicked} -> {dragged}");
        let anchor_after_drag = rt.state.tabs[0].layout.read_anchor().unwrap().line;
        assert!(anchor_after_drag > anchor_after_click, "drag advanced anchor: {anchor_after_click} -> {anchor_after_drag}");
        let thumb3 = minimap_rect(&rt, "minimap-thumb");
        assert!(thumb3[1] > thumb2[1], "thumb followed drag: {thumb2:?} -> {thumb3:?}");

        // Clicking near the top returns near the start; wheel over the minimap forwards to editor.
        rt.pointer_move(cx, mini[1] + 9.0);
        rt.pointer_down(cx, mini[1] + 9.0);
        pump(&mut rt, 1);
        rt.pointer_up(cx, mini[1] + 9.0);
        pump(&mut rt, 2);
        let top_offset = rt.scroll_offset_f64("scroll").map(|(_, y)| y).unwrap_or(99.0);
        assert!(top_offset < 12.0, "minimap top jumps near start: {top_offset}");
        rt.wheel_event(rune::WheelEvent::new(0.0, -240.0).at(cx, mini[1] + mini[3] * 0.5));
        pump(&mut rt, 20);
        let forwarded = rt.scroll_offset_f64("scroll").map(|(_, y)| y).unwrap_or(0.0);
        assert!(forwarded > 0.0, "wheel over minimap forwards to editor: {forwarded}");

        // Toggling the command hides the minimap and widens the editor; toggling back restores it.
        rt.update(|s, tx| {
            app::run_palette_row(
                s,
                app::PaletteRow::Command {
                    id: "toggle-minimap",
                    label: "View: Toggle minimap",
                    shortcut: "",
                },
                tx,
            );
        });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(!rt.state.minimap);
        assert!(rt.find("minimap").is_none(), "minimap hidden");
        let editor_wide = minimap_rect(&rt, "editor");
        assert!(editor_wide[2] > editor[2] + 50.0, "editor takes minimap width when hidden: {editor:?} -> {editor_wide:?}");
        rt.update(|s, _| s.toggle_minimap());
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.find("minimap").is_some(), "minimap shown again");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn minimap_click_maps_drawn_height_for_short_documents() {
        let dir = std::env::temp_dir().join(format!("tinta-minimap-short-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let body: String = (0..64).map(|i| format!("line {i:02} of a short document\n")).collect();
        std::fs::write(dir.join("short.txt"), body).unwrap();
        let mut app = App::load(dir.clone(), Some("short.txt".to_string()));
        app.dark_override = Some(true);
        app.minimap = true;
        let mut rt = rune::Runtime::new(app, ui::view, (1180.0, 760.0), Env::new(true, 1.0));
        let pump = |rt: &mut rune::Runtime<App>, frames: usize| {
            for _ in 0..frames {
                rt.update(|s, tx| {
                    app::poll(s, 1.0 / 60.0, tx);
                });
                rt.frame(1.0 / 60.0);
            }
        };
        rt.frame(0.0);
        pump(&mut rt, 4);
        let mini = minimap_rect(&rt, "minimap");
        let snap = rt.state.tabs[0].layout.snapshot().expect("minimap layout snapshot");
        let content_h = snap.total_height().max(1.0) + 16.0;
        let track_h = (mini[3] - 16.0).max(8.0);
        let scale = (track_h / content_h).min(0.35).max(0.001);
        let drawn_h = (content_h * scale).min(track_h).max(8.0);
        assert!(drawn_h < track_h - 20.0, "short document uses capped scale: {drawn_h} vs {track_h}");
        let cx = mini[0] + mini[2] * 0.5;
        let bottom_of_drawn = mini[1] + 8.0 + drawn_h - 2.0;
        rt.pointer_move(cx, bottom_of_drawn);
        rt.pointer_down(cx, bottom_of_drawn);
        pump(&mut rt, 1);
        rt.pointer_up(cx, bottom_of_drawn);
        pump(&mut rt, 2);
        let offset = rt.scroll_offset_f64("scroll").map(|(_, y)| y).unwrap_or(0.0);
        let max_scroll = (content_h - mini[3]).max(0.0) as f64;
        assert!(
            offset > max_scroll * 0.8,
            "clicking bottom of drawn bars jumps near end: offset={offset} max={max_scroll}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn split_editor_groups_have_independent_minimaps() {
        let dir = std::env::temp_dir().join(format!("tinta-minimap-split-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let body: String = (0..220).map(|i| format!("line {i:03} of content\n")).collect();
        std::fs::write(dir.join("left.txt"), &body).unwrap();
        std::fs::write(dir.join("right.txt"), &body).unwrap();
        let mut app = App::load(dir.clone(), Some("left.txt".to_string()));
        app.open_file("right.txt");
        app.toggle_split_editor();
        app.dark_override = Some(true);
        app.minimap = true;
        let mut rt = rune::Runtime::new(app, ui::view, (1180.0, 760.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.find("minimap").is_some() && rt.find("minimap-1").is_some(), "one minimap per group");
        assert!(rt.find("minimap-thumb").is_some() && rt.find("minimap-thumb-1").is_some());
        let right_mini = minimap_rect(&rt, "minimap-1");
        let cx = right_mini[0] + right_mini[2] * 0.5;
        let cy = right_mini[1] + 8.0 + (right_mini[3] - 16.0) * 0.7;
        rt.pointer_move(cx, cy);
        rt.pointer_down(cx, cy);
        rt.frame(1.0 / 60.0);
        rt.pointer_up(cx, cy);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        let left_off = rt.state.group_tabs(app::GroupId::Left)[0].layout.scroll_offset()[1];
        let right_off = rt.state.group_tabs(app::GroupId::Right)[0].layout.scroll_offset()[1];
        assert!(right_off > 400.0, "right minimap scrubbed right editor: {right_off}");
        assert!(left_off < 1.0, "left editor stayed put: {left_off}");
        // Wheel over the right minimap forwards to the right editor viewport only.
        rt.wheel_event(rune::WheelEvent::new(0.0, -240.0).at(cx, right_mini[1] + 12.0));
        for _ in 0..20 {
            rt.update(|s, tx| { app::poll(s, 1.0 / 60.0, tx); });
            rt.frame(1.0 / 60.0);
        }
        let right_after_wheel = rt.state.group_tabs(app::GroupId::Right)[0].layout.scroll_offset()[1];
        let left_after_wheel = rt.state.group_tabs(app::GroupId::Left)[0].layout.scroll_offset()[1];
        assert!(right_after_wheel > right_off + 20.0, "wheel over minimap scrolls right editor: {right_off} -> {right_after_wheel}");
        assert!(left_after_wheel < 1.0, "left editor unaffected by right minimap wheel: {left_after_wheel}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn preview_mode_hides_minimap_and_returns_it_in_source_and_split() {
        let dir = std::env::temp_dir().join(format!("tinta-minimap-preview-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let body: String = (0..160)
            .map(|i| format!("## Heading {i}\n\nParagraph {i} with **bold** text and `code`.\n\n"))
            .collect();
        std::fs::write(dir.join("doc.md"), &body).unwrap();
        let mut app = App::load(dir.clone(), Some("doc.md".to_string()));
        app.dark_override = Some(true);
        app.minimap = true;
        let mut rt = rune::Runtime::new(app, ui::view, (1180.0, 760.0), Env::new(true, 1.0));
        let pump = |rt: &mut rune::Runtime<App>, frames: usize| {
            for _ in 0..frames {
                rt.update(|s, tx| { app::poll(s, 1.0 / 60.0, tx); });
                rt.frame(1.0 / 60.0);
            }
        };
        rt.frame(0.0);
        pump(&mut rt, 3);
        assert!(rt.find("minimap").is_some(), "source mode shows minimap");
        rt.update(|s, tx| app::run_palette_row(s, app::PaletteRow::Command { id: "view-preview", label: "View: Preview / diagram", shortcut: "" }, tx));
        pump(&mut rt, 3);
        assert!(rt.find("minimap").is_none(), "preview mode hides minimap");
        assert!(rt.find("md-scroll").is_some(), "preview scroll viewport present");
        assert!(rt.find("md-preview").is_some());
        rt.update(|s, tx| app::run_palette_row(s, app::PaletteRow::Command { id: "view-split", label: "View: Split", shortcut: "" }, tx));
        pump(&mut rt, 3);
        assert!(rt.find("minimap").is_some(), "split mode restores editor minimap");
        assert!(rt.find("md-scroll").is_some(), "split mode still shows preview");
        rt.update(|s, tx| app::run_palette_row(s, app::PaletteRow::Command { id: "view-source", label: "View: Source", shortcut: "" }, tx));
        pump(&mut rt, 3);
        assert!(rt.find("minimap").is_some(), "source mode minimap returns");
        assert!(rt.find("md-scroll").is_none(), "source mode hides preview");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn session_restore_reapplies_scroll_and_caret_after_first_layout() {
        let dir = std::env::temp_dir().join(format!("tinta-restore-scroll-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let body: String = (0..260).map(|i| format!("fn f_{i}() -> usize {{ {i} }}\n")).collect();
        std::fs::write(dir.join("long.rs"), &body).unwrap();
        let mut app = App::load(dir.clone(), Some("long.rs".to_string()));
        app.dark_override = Some(true);
        let mut rt = rune::Runtime::new(app, ui::view, (1180.0, 760.0), Env::new(true, 1.0));
        let pump = |rt: &mut rune::Runtime<App>, frames: usize| {
            for _ in 0..frames {
                rt.update(|s, tx| {
                    app::poll(s, 1.0 / 60.0, tx);
                });
                rt.frame(1.0 / 60.0);
            }
        };
        rt.frame(0.0);
        pump(&mut rt, 4);
        rt.update(|s, tx| s.go_to_line(120, 1, tx));
        pump(&mut rt, 6);
        let anchor_line = rt.state.tabs[0].layout.read_anchor().map(|a| a.line).unwrap_or(0);
        assert!(anchor_line > 60, "scrolled anchor line recorded: {anchor_line}");
        let saved = rt.state.snapshot_session_settings();
        let round = crate::settings::Settings::parse(&saved.render());
        let layout = round.tab_layouts.iter().find(|l| l.rel == "long.rs").expect("layout saved");
        assert!(layout.scroll_line.unwrap_or(0) > 60, "scroll line persisted: {:?}", layout.scroll_line);
        let saved_caret = layout.caret.expect("caret saved");

        // Restore into a fresh app/runtime; poll applies the queued scroll once layout exists.
        let mut fresh = App::load(dir.clone(), None);
        fresh.dark_override = Some(true);
        fresh.apply_settings(&round, true);
        let mut rt2 = rune::Runtime::new(fresh, ui::view, (1180.0, 760.0), Env::new(true, 1.0));
        rt2.frame(0.0);
        for _ in 0..8 {
            rt2.update(|s, tx| {
                app::poll(s, 1.0 / 60.0, tx);
            });
            rt2.frame(1.0 / 60.0);
        }
        let restored_y = rt2.scroll_offset_f64("scroll").map(|(_, y)| y).unwrap_or(0.0);
        assert!(restored_y > 500.0, "restored scroll offset applied: {restored_y}");
        assert_eq!(rt2.state.tabs[0].edit.focus, saved_caret, "caret restored");
        let restored_anchor = rt2.state.tabs[0].layout.read_anchor().map(|a| a.line).unwrap_or(0);
        assert!(restored_anchor + 5 >= layout.scroll_line.unwrap_or(0), "anchor restored: {restored_anchor}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn editor_scroll_updates_minimap_without_rebuilding_the_view() {
        let mut rt = runtime();
        rt.update(|s, _| {
            s.minimap = true;
            s.show_changes = false;
            s.show_history = false;
            s.palette = None;
            s.find = None;
            if let Some(i) = s.tabs.iter().position(|t| t.rel == "README.md") {
                s.activate_tab(i);
                if let Some(tab) = s.tabs.get_mut(i) {
                    tab.view = app::ViewMode::Source;
                }
            }
        });
        for _ in 0..4 {
            rt.frame(1.0 / 60.0);
        }
        assert!(rt.find("minimap-thumb").is_some());
        let (ex, ey) = rt.find("editor").expect("editor");
        let scroll_before = rt.scroll_offset_f64("scroll").map(|(_, y)| y).unwrap_or(0.0);
        let builds_before = ui::view_builds();
        let thumb_before = minimap_rect(&rt, "minimap-thumb");
        rt.wheel(ex, ey, -360.0);
        for _ in 0..40 {
            rt.frame(1.0 / 60.0);
        }
        let scroll_after = rt.scroll_offset_f64("scroll").map(|(_, y)| y).unwrap_or(0.0);
        assert!(scroll_after > scroll_before + 10.0, "wheel scrolled editor: {scroll_before} -> {scroll_after}");
        let thumb_after = minimap_rect(&rt, "minimap-thumb");
        assert!(thumb_after[1] > thumb_before[1] + 0.5, "minimap thumb followed live: {thumb_before:?} -> {thumb_after:?}");
        assert_eq!(
            ui::view_builds(),
            builds_before,
            "scrolling must only update live minimap state, not rebuild the full view"
        );
    }

    #[test]
    fn minimap_scene_renders_headlessly() {
        let mut rt = runtime();
        rt.update(|s, _| scene_minimap(s));
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.find("minimap").is_some(), "minimap rendered in scene");
        assert!(rt.find("minimap-canvas").is_some());
        assert!(rt.find("minimap-thumb").is_some());
    }

    #[test]
    fn font_shortcuts_change_and_reset_the_editor_font_size() {
        let mut rt = runtime();
        let cmd = |c: char| KeyEvent { key: Key::Command(c), mods: Mods::CMD };
        rt.key(cmd('='));
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.font_size, 14.0);
        rt.key(cmd('='));
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.font_size, 15.0);
        rt.key(cmd('-'));
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.font_size, 14.0);
        rt.key(cmd('0'));
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.font_size, 13.0);
    }

    #[test]
    fn top_bar_clears_traffic_lights_when_titlebar_inset_is_reported() {
        let mut rt = runtime();
        let key_left = |rt: &rune::Runtime<App>, key: &str| {
            rt.elements()
                .iter()
                .find(|e| e.key.as_deref() == Some(key))
                .map(|e| e.rect[0])
                .unwrap_or_else(|| panic!("missing key {key}"))
        };
        let before = key_left(&rt, "brand");
        let default_leading = before - 12.0;
        assert!(default_leading >= 0.0, "brand sits after the traffic-light inset, got {before}");
        rt.set_titlebar_inset(96.0);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        let after = key_left(&rt, "brand");
        assert!(
            (after - 96.0 - 12.0).abs() < 2.0,
            "brand follows the inset to 96 + 12 pt: {before} -> {after}"
        );
        // With the inset applied, the tabs still fit before the action buttons on a 1180 pt window.
        let last_tab_right = rt
            .elements()
            .iter()
            .find(|e| e.key.as_deref() == Some("tab-5"))
            .map(|e| e.rect[0] + e.rect[2])
            .expect("last tab rendered");
        assert!(last_tab_right < 1040.0, "tabs must not run under the right-hand controls: {last_tab_right}");
    }

    #[test]
    fn branch_palette_opens_from_status_bar_and_checks_out_with_enter() {
        let dir = std::env::temp_dir().join(format!("tinta-branchui-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let run = |args: &[&str]| {
            let out = test_git().arg("-C").arg(&dir).args(args).output().expect("git runs");
            assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        };
        run(&["init", "-q", "-b", "main"]);
        run(&["config", "core.autocrlf", "false"]);
        run(&["config", "user.email", "t@example.com"]);
        run(&["config", "user.name", "T"]);
        std::fs::write(dir.join("README.md"), "# Main\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-q", "-m", "main"]);
        run(&["checkout", "-q", "-b", "feature"]);
        std::fs::write(dir.join("feature.txt"), "on feature\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-q", "-m", "feature"]);
        run(&["checkout", "-q", "main"]);

        let mut app = App::load(dir.clone(), Some("README.md".to_string()));
        app.dark_override = Some(true);
        let mut rt = rune::Runtime::new(app, ui::view, (1180.0, 760.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.branch, "main");
        let (bx, by) = rt.find("status-branch").expect("branch pill in status bar");
        rt.pointer_down(bx, by);
        rt.pointer_up(bx, by);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.palette.as_ref().map(|p| p.kind), Some(PaletteKind::Branches));
        rt.update(|s, _| {
            if let Some(p) = &mut s.palette {
                p.query.replace_text("feature");
            }
        });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.palette.is_none(), "Enter picks the branch and closes the palette");
        assert_eq!(rt.state.branch, "feature", "git checkout ran from the palette");
        assert!(dir.join("feature.txt").exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn scm_ui_stage_and_commit_clicks_work_end_to_end() {
        let dir = std::env::temp_dir().join(format!("tinta-scmui-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let run = |args: &[&str]| -> String {
            let out = test_git().arg("-C").arg(&dir).args(args).output().expect("git runs");
            assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
            String::from_utf8_lossy(&out.stdout).into_owned()
        };
        run(&["init", "-q", "-b", "main"]);
        run(&["config", "core.autocrlf", "false"]);
        run(&["config", "user.email", "t@example.com"]);
        run(&["config", "user.name", "T"]);
        std::fs::write(dir.join("README.md"), "# One\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-q", "-m", "init"]);
        std::fs::write(dir.join("README.md"), "# One\n\nUI-driven edit.\n").unwrap();

        let mut app = App::load(dir.clone(), Some("README.md".to_string()));
        app.dark_override = Some(true);
        app.sidebar_open = true;
        app.sidebar_tab = app::SidebarTab::Changes;
        let mut rt = rune::Runtime::new(app, ui::view, (1180.0, 760.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.staged.len(), 0);
        assert_eq!(rt.state.unstaged.len(), 1);

        // Click the "+" stage button on the first unstaged row.
        let (sx, sy) = rt.find("stage-0").expect("stage button rendered");
        rt.pointer_down(sx, sy);
        rt.pointer_up(sx, sy);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.staged.len(), 1, "clicking + stages the file");
        assert_eq!(rt.state.unstaged.len(), 0);

        // Type a commit message, then click Commit.
        rt.update(|s, _| {
            s.commit_msg = rune::TextEdit::new("docs: ui-driven commit");
        });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        let (cx, cy) = rt.find("commit-button").expect("commit button rendered");
        rt.pointer_down(cx, cy);
        rt.pointer_up(cx, cy);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.staged.len(), 0, "commit clears staged changes");
        assert_eq!(rt.state.unstaged.len(), 0);
        assert_eq!(run(&["log", "-1", "--pretty=%s"]).trim(), "docs: ui-driven commit");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn commit_box_accepts_multiline_body_and_cmd_enter_submits() {
        let dir = std::env::temp_dir().join(format!("tinta-commit-multiline-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let run = |args: &[&str]| -> String {
            let out = test_git().arg("-C").arg(&dir).args(args).output().expect("git runs");
            assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
            String::from_utf8_lossy(&out.stdout).into_owned()
        };
        run(&["init", "-q", "-b", "main"]);
        run(&["config", "core.autocrlf", "false"]);
        run(&["config", "user.email", "t@example.com"]);
        run(&["config", "user.name", "T"]);
        std::fs::write(dir.join("a.txt"), "one\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-q", "-m", "init"]);
        std::fs::write(dir.join("a.txt"), "two\n").unwrap();
        let mut app = App::load(dir.clone(), Some("a.txt".to_string()));
        app.dark_override = Some(true);
        app.sidebar_open = true;
        app.sidebar_tab = app::SidebarTab::Changes;
        app.stage_file("a.txt");
        app.commit_msg = rune::TextEdit::new("subject line");
        let mut rt = rune::Runtime::new(app, ui::view, (1180.0, 760.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        let (ix, iy) = rt.find("commit-input").expect("commit box rendered");
        rt.pointer_down(ix, iy);
        rt.pointer_up(ix, iy);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.commit_msg.text, "subject line\n", "plain Enter adds a newline");
        rt.key(KeyEvent { key: Key::Text("body text".into()), mods: Mods::default() });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.commit_msg.text, "subject line\nbody text");
        assert!(!rt.state.staged.is_empty(), "typing a body did not commit");
        rt.key(KeyEvent { key: Key::Enter, mods: Mods::CMD });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.staged.is_empty(), "Cmd+Enter commits staged changes");
        let body = run(&["log", "-1", "--pretty=%B"]);
        assert!(body.contains("subject line") && body.contains("body text"), "commit body: {body:?}");
        assert!(rt.state.commit_msg.text.is_empty(), "commit message clears after success");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn find_bar_shortcut_searches_and_steps_through_matches() {
        let mut rt = runtime();
        rt.update(|s, _| {
            s.activate_tab(0);
            if let Some(t) = s.tabs.get_mut(0) {
                t.view = app::ViewMode::Source;
            }
        });
        rt.frame(1.0 / 60.0);
        rt.key(KeyEvent { key: Key::Command('f'), mods: Mods::CMD });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.find.is_some(), "⌘F opens the find bar");
        assert!(rt.find("find-bar").is_some());
        rt.update(|s, _| {
            if let Some(f) = &mut s.find {
                f.query.replace_text("Mermaid");
            }
        });
        rt.update(|s, tx| s.update_find(tx));
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        let matches = rt.state.find.as_ref().unwrap().matches.clone();
        assert!(matches.len() >= 2, "README has several Mermaid mentions: {}", matches.len());
        let active = rt.state.active;
        assert_eq!(rt.state.tabs[active].edit.range(), matches[0], "first match is selected");
        // Enter moves to the next match (the find input keeps focus).
        rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.find.as_ref().unwrap().index, 1);
        assert_eq!(rt.state.tabs[active].edit.range(), matches[1], "selection follows the match");
        // Shift+Enter goes back.
        rt.key(KeyEvent { key: Key::Enter, mods: Mods::SHIFT });
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.find.as_ref().unwrap().index, 0);
        // Escape closes the find bar.
        rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.find.is_none(), "Esc closes the find bar");
    }

    #[test]
    fn sidebar_grip_drag_resizes_and_clamps() {
        let mut rt = runtime();
        let sidebar_width = |rt: &rune::Runtime<App>| {
            rt.elements()
                .iter()
                .find(|e| e.key.as_deref() == Some("sidebar"))
                .map(|e| e.rect[2])
                .expect("sidebar rendered")
        };
        assert!((sidebar_width(&rt) - crate::app::SIDEBAR_DEFAULT).abs() < 1.0);
        let grip = rt
            .elements()
            .iter()
            .find(|e| e.key.as_deref() == Some("sidebar-grip"))
            .map(|e| e.rect)
            .expect("sidebar grip rendered");
        let (gx, gy) = (grip[0] + grip[2] * 0.5, grip[1] + 40.0);
        rt.pointer_down(gx, gy);
        rt.pointer_move(gx + 80.0, gy);
        rt.frame(1.0 / 60.0);
        rt.pointer_up(gx + 80.0, gy);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!((rt.state.sidebar_w - 344.0).abs() < 1.5, "drag right widens sidebar: {}", rt.state.sidebar_w);
        assert!((sidebar_width(&rt) - rt.state.sidebar_w).abs() < 1.0, "sidebar element follows the width");
        rt.update(|s, _| {
            s.sidebar_drag_begin();
            s.sidebar_drag_to(-10_000.0);
        });
        assert_eq!(rt.state.sidebar_w, crate::app::SIDEBAR_MIN);
        rt.update(|s, _| s.sidebar_drag_to(10_000.0));
        assert_eq!(rt.state.sidebar_w, crate::app::SIDEBAR_MAX);
        rt.update(|s, _| s.reset_sidebar_width());
        assert_eq!(rt.state.sidebar_w, crate::app::SIDEBAR_DEFAULT);
    }

    #[test]
    fn split_grip_drags_ratio_clamps_and_double_click_resets() {
        let dir = std::env::temp_dir().join(format!("tinta-split-grip-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), "alpha\n").unwrap();
        std::fs::write(dir.join("b.txt"), "beta\n").unwrap();
        let mut app = App::load(dir.clone(), Some("a.txt".to_string()));
        app.open_file("b.txt");
        app.toggle_split_editor();
        app.dark_override = Some(true);
        let mut rt = rune::Runtime::new(app, ui::view, (1180.0, 760.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        let pane_width = |rt: &rune::Runtime<App>, key: &str| {
            rt.elements()
                .iter()
                .find(|e| e.key.as_deref() == Some(key))
                .map(|e| e.rect[2])
                .unwrap_or_else(|| panic!("missing pane {key}"))
        };
        let left_before = pane_width(&rt, "editor-group");
        let right_before = pane_width(&rt, "editor-group-1");
        assert!((left_before - right_before).abs() < 3.0, "starts even: {left_before} vs {right_before}");
        let grip = rt
            .elements()
            .iter()
            .find(|e| e.key.as_deref() == Some("split-grip"))
            .map(|e| e.rect)
            .expect("split grip rendered");
        let (gx, gy) = (grip[0] + grip[2] * 0.5, grip[1] + 80.0);
        rt.pointer_down(gx, gy);
        rt.pointer_move(gx + 120.0, gy);
        rt.frame(1.0 / 60.0);
        rt.pointer_up(gx + 120.0, gy);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.split_ratio > 0.55, "drag right widens left group: {}", rt.state.split_ratio);
        assert!(rt.state.snapshot_settings().split_ratio.unwrap() > 0.55, "ratio is part of snapshot");
        let left_after = pane_width(&rt, "editor-group");
        let right_after = pane_width(&rt, "editor-group-1");
        assert!(left_after > left_before + 80.0, "left pane grew: {left_before} → {left_after}");
        assert!(right_after < right_before - 80.0, "right pane shrank: {right_before} → {right_after}");

        // Clamp both extremes through the drag API.
        rt.update(|s, _| {
            s.split_width.set(600.0);
            s.split_drag_begin();
            s.split_drag_to(-10_000.0);
        });
        assert_eq!(rt.state.split_ratio, app::SPLIT_MIN);
        rt.update(|s, _| s.split_drag_to(10_000.0));
        assert_eq!(rt.state.split_ratio, app::SPLIT_MAX);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);

        // Double-click the grip to reset the split to even.
        let grip = rt
            .elements()
            .iter()
            .find(|e| e.key.as_deref() == Some("split-grip"))
            .map(|e| e.rect)
            .expect("split grip rendered");
        let (gx, gy) = (grip[0] + grip[2] * 0.5, grip[1] + 80.0);
        rt.pointer_move(gx, gy);
        rt.pointer_down(gx, gy);
        rt.pointer_up(gx, gy);
        rt.frame(1.0 / 60.0);
        rt.pointer_down(gx, gy);
        rt.pointer_up(gx, gy);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!((rt.state.split_ratio - app::SPLIT_DEFAULT).abs() < 1e-5, "double click resets ratio: {}", rt.state.split_ratio);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn opening_a_workspace_search_hit_scrolls_to_its_line() {
        let dir = std::env::temp_dir().join(format!("tinta-searchscroll-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("first.txt"), "nothing here\n").unwrap();
        let mut deep = String::new();
        for i in 0..240 {
            if i == 220 {
                deep.push_str("needle target\n");
            } else {
                deep.push_str(&format!("line {i:03}\n"));
            }
        }
        std::fs::write(dir.join("deep.txt"), deep).unwrap();
        let mut app = App::load(dir.clone(), Some("first.txt".to_string()));
        app.dark_override = Some(true);
        let mut rt = rune::Runtime::new(app, ui::view, (1180.0, 760.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        rt.update(|s, _| {
            s.sidebar_tab = app::SidebarTab::Search;
            s.search_query = TextEdit::new("needle");
            s.run_search();
        });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.search_hits.len(), 1);
        assert!(rt.find("search-hit-0").is_some());
        rt.update(|s, tx| s.open_search_hit(0, tx));
        for _ in 0..24 {
            rt.frame(1.0 / 60.0);
        }
        let active = rt.state.active;
        assert_eq!(rt.state.tabs[active].rel, "deep.txt");
        let sel = rt.state.tabs[active].edit.range();
        assert_eq!(&rt.state.tabs[active].edit.text[sel.0..sel.1], "needle");
        let top_line = rt.state.tabs[active].layout.read_anchor().map(|a| a.line);
        assert!(
            top_line.is_some_and(|l| l >= 190),
            "opening a search hit scrolls the freshly opened editor to the matched line; top line: {top_line:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn motion_is_disabled_for_a_snappy_interface() {
        let rt = runtime();
        assert!(rt.reduced_motion(), "view requests reduced motion (no springs/transitions)");
        assert!(!rt.wheel_glide(), "wheel easing disabled");
    }

    #[test]
    fn find_scrolls_the_editor_to_a_match_far_below() {
        let dir = std::env::temp_dir().join(format!("tinta-findscroll-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut body = String::new();
        for i in 0..240 {
            body.push_str(&format!("line {i:03} of the scroll test\n"));
        }
        std::fs::write(dir.join("long.txt"), &body).unwrap();
        let mut app = App::load(dir.clone(), Some("long.txt".to_string()));
        app.dark_override = Some(true);
        let mut rt = rune::Runtime::new(app, ui::view, (1180.0, 760.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        rt.update(|s, tx| s.open_find(tx));
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        rt.update(|s, _| {
            if let Some(f) = &mut s.find {
                f.query.replace_text("line 219");
            }
        });
        rt.update(|s, tx| s.update_find(tx));
        for _ in 0..20 {
            rt.frame(1.0 / 60.0);
        }
        let top_line = rt.state.tabs[0].layout.read_anchor().map(|a| a.line);
        assert!(
            top_line.is_some_and(|l| l >= 200),
            "editor scrolls down to the match near line 220; top visible line: {top_line:?}, offset: {:?}",
            rt.scroll_offset_f64("scroll")
        );
        let sel = rt.state.tabs[0].edit.range();
        assert_eq!(&rt.state.tabs[0].edit.text[sel.0..sel.1], "line 219");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn middle_click_on_a_tab_closes_it_and_primary_click_activates() {
        let mut rt = runtime();
        let initial: Vec<String> = rt.state.tabs.iter().map(|t| t.rel.clone()).collect();
        assert!(initial.len() >= 4);
        let rect = |rt: &rune::Runtime<App>, key: &str| {
            rt.elements()
                .iter()
                .find(|e| e.key.as_deref() == Some(key))
                .map(|e| e.rect)
                .unwrap_or_else(|| panic!("missing {key}"))
        };
        // Primary click on tab 2 activates it.
        let r2 = rect(&rt, "tab-2");
        let (c2x, c2y) = (r2[0] + r2[2] * 0.5, r2[1] + r2[3] * 0.5);
        rt.pointer_down(c2x, c2y);
        rt.pointer_up(c2x, c2y);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.active, 2);
        // Middle click on tab 1 closes it without changing tabs.
        let r1 = rect(&rt, "tab-1");
        let (c1x, c1y) = (r1[0] + r1[2] * 0.5, r1[1] + r1[3] * 0.5);
        rt.button_down(c1x, c1y, PointerButton::Middle);
        rt.pointer_move(c1x + 1.0, c1y);
        rt.frame(1.0 / 60.0);
        rt.button_up(c1x + 1.0, c1y, PointerButton::Middle);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.tabs.len(), initial.len() - 1, "middle-click closes the tab");
        assert_eq!(rt.state.tabs[1].rel, initial[2], "the remaining tabs preserve order after tab 1 closed");
    }

    #[test]
    fn new_file_prompt_via_shortcut_creates_and_opens_the_file() {
        let dir = std::env::temp_dir().join(format!("tinta-promptui-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("README.md"), "# Temp\n").unwrap();
        let app = App::load(dir.clone(), None);
        let mut rt = rune::Runtime::new(app, ui::view, (1180.0, 760.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        // The Cmd+N binding itself is asserted in the headless Runtime with AppSpec (the binding
        // lives in AppSpec::on_key); here we exercise the prompt UI rendered by that shortcut.
        rt.update(|s, tx| s.open_new_file_prompt(None, tx));
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.prompt.is_some(), "new-file prompt is open");
        assert!(rt.find("prompt-card").is_some());
        rt.update(|s, _| {
            if let Some(p) = &mut s.prompt {
                p.input.replace_text("notes/todo.md");
            }
        });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.prompt.is_none(), "Enter submits the prompt");
        assert!(dir.join("notes/todo.md").is_file());
        assert!(rt.state.tabs.iter().any(|t| t.rel == "notes/todo.md"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn clicking_an_scm_row_opens_only_that_file_diff() {
        let dir = std::env::temp_dir().join(format!("tinta-scmrow-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let run = |args: &[&str]| {
            let out = test_git().arg("-C").arg(&dir).args(args).output().expect("git runs");
            assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        };
        run(&["init", "-q", "-b", "main"]);
        run(&["config", "core.autocrlf", "false"]);
        run(&["config", "user.email", "t@example.com"]);
        run(&["config", "user.name", "T"]);
        std::fs::write(dir.join("a.txt"), "one\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-q", "-m", "init"]);
        std::fs::write(dir.join("a.txt"), "one\ntwo\n").unwrap();
        std::fs::write(dir.join("b.txt"), "fresh\n").unwrap();
        let mut app = App::load(dir.clone(), Some("a.txt".to_string()));
        app.dark_override = Some(true);
        app.sidebar_open = true;
        app.sidebar_tab = app::SidebarTab::Changes;
        let mut rt = rune::Runtime::new(app, ui::view, (1180.0, 760.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.diff.files().len(), 2);
        let (x, y) = rt.find("scm-row-unstaged-b.txt").expect("unstaged row rendered");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.change_filter, Some((false, "b.txt".to_string())));
        assert_eq!(rt.state.diff.files().len(), 1);
        assert_eq!(rt.state.diff.files()[0].path(), "b.txt");
        assert!(rt.find("changes-diff").is_some(), "diff view rendered for the selected file");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn right_click_on_tree_row_opens_the_file_actions_menu() {
        let dir = std::env::temp_dir().join(format!("tinta-ctxmenu-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("README.md"), "# Menu\n").unwrap();
        std::fs::write(dir.join("note.txt"), "note\n").unwrap();
        let app = App::load(dir.clone(), None);
        let mut rt = rune::Runtime::new(app, ui::view, (1180.0, 760.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        let row = rt
            .elements()
            .iter()
            .find(|e| e.key.as_deref().is_some_and(|k| k.contains("note.txt")))
            .map(|e| e.rect)
            .unwrap_or_else(|| {
                let keys: Vec<_> = rt.elements().iter().filter_map(|e| e.key.clone()).collect();
                panic!("no tree row key for note.txt; keys: {keys:?}");
            });
        let (x, y) = (row[0] + row[2] * 0.5, row[1] + row[3] * 0.5);
        rt.button_down(x, y, PointerButton::Secondary);
        rt.frame(1.0 / 60.0);
        rt.button_up(x, y, PointerButton::Secondary);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.tree_menu.as_ref().map(|(id, _)| id.as_str()), Some("note.txt"));
        let texts: Vec<_> = rt
            .elements()
            .iter()
            .filter_map(|e| e.text.clone())
            .collect();
        assert!(texts.iter().any(|t| t.contains("New File")), "context menu items rendered: {texts:?}");
        assert!(texts.iter().any(|t| t.contains("Rename")), "rename item rendered");
        assert!(texts.iter().any(|t| t.contains("Duplicate")), "duplicate item rendered");
        assert!(texts.iter().any(|t| t.contains("Delete")), "delete item rendered");
        rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
        rt.frame(1.0 / 60.0);
        assert!(rt.state.tree_menu.is_none(), "Esc closes the context menu");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn typing_saves_and_undo_round_trips_through_a_real_tab() {
        let dir = std::env::temp_dir().join(format!("tinta-type-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("note.md"), "hello\n").unwrap();
        let mut app = App::load(dir.clone(), Some("note.md".to_string()));
        app.dark_override = Some(true);
        let env = Env::new(true, 1.0);
        let mut rt = rune::Runtime::new(app, ui::view, (1180.0, 760.0), env);
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        // Focus the code editor by clicking in its text area, then type.
        let (x, y) = rt.find("editor").expect("editor element");
        rt.pointer_down(x + 60.0, y + 30.0);
        rt.pointer_up(x + 60.0, y + 30.0);
        rt.frame(1.0 / 60.0);
        rt.key(KeyEvent { key: Key::Text("X".into()), mods: Mods::default() });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.tabs[0].edit.text.contains('X'), "typed text reaches the tab: {:?}", rt.state.tabs[0].edit.text);
        assert!(rt.state.tabs[0].dirty(), "tab is marked unsaved");
        // ⌘Z undoes the typed character.
        rt.key(KeyEvent { key: Key::Command('z'), mods: Mods::CMD });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.tabs[0].edit.text, "hello\n", "undo restores the text");
        // ⌘S writes the buffer to disk.
        rt.key(KeyEvent { key: Key::Command('s'), mods: Mods::CMD });
        rt.frame(1.0 / 60.0);
        assert!(!rt.state.tabs[0].dirty());
        assert_eq!(std::fs::read_to_string(dir.join("note.md")).unwrap(), "hello\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn export_svg_writes_next_to_the_mermaid_file() {
        let dir = std::env::temp_dir().join(format!("tinta-export-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("docs")).unwrap();
        std::fs::write(dir.join("docs/flow.mmd"), "flowchart LR\n  Start --> Done\n").unwrap();
        let mut app = App::load(dir.clone(), Some("docs/flow.mmd".to_string()));
        assert_eq!(app.tabs[0].kind, app::DocKind::Mermaid);
        app.tabs[0].diagram_style = 2;
        let k = rune_kit::Kit::neutral(true);
        assert!(app.export_active_diagram_svg(&k));
        let svg = std::fs::read_to_string(dir.join("docs/flow.svg")).unwrap();
        assert!(svg.contains("<svg"), "exported file is SVG");
        assert!(svg.contains("Start"), "exported SVG carries the node labels");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn mermaid_editor_and_diagram_scroll_in_sync_both_ways() {
        let dir = std::env::temp_dir().join(format!("tinta-mermaid-sync-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut diagram = String::from("flowchart TD\n");
        for i in 0..80 {
            diagram.push_str(&format!("  N{i}[Node {i}] --> N{}\n", i + 1));
        }
        diagram.push_str("  N80[End]\n");
        std::fs::write(dir.join("long.mmd"), diagram).unwrap();
        let mut app = App::load(dir.clone(), Some("long.mmd".to_string()));
        app.dark_override = Some(true);
        assert_eq!(app.tabs[0].view, app::ViewMode::Split);
        let mut rt = rune::Runtime::new(app, ui::view, (1180.0, 760.0), Env::new(true, 1.0));
        rt.frame(0.0);
        pump_runtime(&mut rt, 6);
        assert!(rt.find("diagram-card").is_some(), "valid Mermaid diagram rendered in split view");
        let (ex, ey) = rt.find("editor").expect("editor element");
        rt.wheel(ex, ey, -240.0);
        pump_runtime(&mut rt, 30);
        let diagram_y = rt
            .scroll_offset_f64("md-scroll")
            .map(|(_, y)| y)
            .unwrap_or(0.0);
        assert!(diagram_y > 20.0, "editor scroll mirrors into diagram, got {diagram_y}");
        let editor_line = rt.state.tabs[0].layout.read_anchor().map(|a| a.line).unwrap_or(0);
        assert!(editor_line > 0, "editor scrolled before diagram check");
        let (mx, my) = rt.find("md-scroll").expect("diagram scroll viewport");
        rt.wheel(mx, my, -320.0);
        pump_runtime(&mut rt, 30);
        let new_line = rt.state.tabs[0].layout.read_anchor().map(|a| a.line).unwrap_or(0);
        assert!(
            new_line > editor_line,
            "diagram scroll drives the editor: line {editor_line} -> {new_line}, diagram y={:?}",
            rt.scroll_offset_f64("md-scroll")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn mermaid_preview_only_scroll_restores_across_tabs() {
        let dir = std::env::temp_dir().join(format!("tinta-mermaid-tabs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut diagram = String::from("flowchart TD\n");
        for i in 0..60 {
            diagram.push_str(&format!("  N{i}[Node {i}] --> N{}\n", i + 1));
        }
        diagram.push_str("  N60[End]\n");
        std::fs::write(dir.join("a.mmd"), &diagram).unwrap();
        std::fs::write(dir.join("b.mmd"), &diagram).unwrap();
        let mut app = App::load(dir.clone(), Some("a.mmd".to_string()));
        app.open_file("b.mmd");
        for t in app.tabs.iter_mut() {
            t.view = app::ViewMode::Preview;
        }
        app.activate_tab(0);
        app.dark_override = Some(true);
        let mut rt = rune::Runtime::new(app, ui::view, (1180.0, 760.0), Env::new(true, 1.0));
        rt.frame(0.0);
        pump_runtime(&mut rt, 6);
        let (mx, my) = rt.find("md-scroll").expect("mermaid preview viewport");
        rt.wheel(mx, my, -420.0);
        pump_runtime(&mut rt, 8);
        let y_a = rt.scroll_offset_f64("md-scroll").map(|(_, y)| y).unwrap_or(0.0);
        assert!(y_a > 30.0, "mermaid preview a scrolled: {y_a}");
        rt.update(|s, _| {
            let i = s.tabs.iter().position(|t| t.rel == "b.mmd").unwrap();
            s.activate_tab(i);
        });
        pump_runtime(&mut rt, 8);
        let y_b = rt.scroll_offset_f64("md-scroll").map(|(_, y)| y).unwrap_or(-1.0);
        assert!(y_b < 5.0, "mermaid preview b starts near top: {y_b}");
        rt.update(|s, _| {
            let i = s.tabs.iter().position(|t| t.rel == "a.mmd").unwrap();
            s.activate_tab(i);
        });
        pump_runtime(&mut rt, 12);
        let y_a2 = rt.scroll_offset_f64("md-scroll").map(|(_, y)| y).unwrap_or(0.0);
        assert!((y_a2 - y_a).abs() < 12.0, "mermaid preview a offset restored: {y_a} -> {y_a2}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn invalid_mermaid_preview_and_export_are_safe() {
        let dir = std::env::temp_dir().join(format!("tinta-bad-mermaid-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("bad.mmd"), "not a diagram @@\n").unwrap();
        let mut app = App::load(dir.clone(), Some("bad.mmd".to_string()));
        app.dark_override = Some(true);
        app.tabs[0].view = app::ViewMode::Preview;
        let mut rt = rune::Runtime::new(app, ui::view, (1180.0, 760.0), Env::new(true, 1.0));
        rt.frame(0.0);
        pump_runtime(&mut rt, 4);
        assert!(rt.find("diagram-error").is_some(), "invalid diagram shows an inline error card");
        assert!(rt.find("diagram-card").is_none(), "no diagram card for invalid source");
        rt.update(|s, _| s.tabs[0].view = app::ViewMode::Split);
        pump_runtime(&mut rt, 4);
        assert!(rt.find("diagram-error").is_some(), "split preview also renders the error card");

        let mut app = App::load(dir.clone(), Some("bad.mmd".to_string()));
        let k = rune_kit::Kit::neutral(true);
        assert!(!app.export_active_diagram_svg(&k), "invalid diagram export fails cleanly");
        assert!(
            app.status.as_ref().is_some_and(|(m, _)| m.contains("Diagram export failed")),
            "export error reported: {:?}",
            app.status
        );
        assert!(!dir.join("bad.svg").exists(), "no SVG written for invalid diagram");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn markdown_editor_and_preview_scroll_in_sync_both_ways() {
        let mut rt = runtime();
        rt.update(|s, _| {
            s.active = 0;
            s.tabs[0].view = app::ViewMode::Split;
            s.scroll_sync = true;
            s.reset_scroll_sync();
        });
        for _ in 0..6 {
            rt.frame(1.0 / 60.0);
        }
        let (ex, ey) = rt.find("editor").expect("editor element");
        rt.wheel(ex, ey, -480.0);
        for _ in 0..30 {
            rt.frame(1.0 / 60.0);
        }
        let preview_y = rt
            .scroll_offset_f64("md-scroll")
            .map(|(_, y)| y)
            .unwrap_or(0.0);
        assert!(preview_y > 20.0, "editor scroll mirrors into preview, got {preview_y}");
        assert!(rt.state.preview_block_count() > 0, "Markdown top-level blocks were keyed for sync fallback");
        assert!(
            rt.state.preview_line_anchor_count() > 10,
            "line-level highlight anchors populated: {}",
            rt.state.preview_line_anchor_count()
        );
        let editor_line = rt.state.tabs[0].layout.read_anchor().map(|a| a.line).unwrap_or(0);
        assert!(editor_line > 0, "editor scrolled before preview check");

        // Preview-driven scroll updates the editor too.
        let (mx, my) = rt.find("md-scroll").expect("markdown preview viewport");
        rt.wheel(mx, my, -600.0);
        for _ in 0..30 {
            rt.frame(1.0 / 60.0);
        }
        let new_line = rt.state.tabs[0].layout.read_anchor().map(|a| a.line).unwrap_or(0);
        assert!(
            new_line > editor_line,
            "preview scroll drives the editor: line {editor_line} -> {new_line}, preview y={:?}",
            rt.scroll_offset_f64("md-scroll")
        );
    }

    #[test]
    fn find_replace_updates_matches_all_and_undo_restores() {
        let dir = std::env::temp_dir().join(format!("tinta-replace-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("note.md"), "foo Foo food foo\n").unwrap();
        let mut app = App::load(dir.clone(), Some("note.md".to_string()));
        app.tabs[0].view = app::ViewMode::Source;
        let mut tx = rune::Tx::default();
        app.open_replace(&mut tx);
        {
            let f = app.find.as_mut().unwrap();
            f.query.replace_text("foo");
            f.replace.replace_text("bar");
            f.whole_word = true;
        }
        app.update_find(&mut tx);
        assert_eq!(app.find.as_ref().unwrap().matches.len(), 3, "whole-word skips food");
        app.replace_all(&mut tx);
        assert_eq!(app.tabs[0].edit.text, "bar bar food bar\n");
        app.tabs[0].edit.undo();
        assert_eq!(app.tabs[0].edit.text, "foo Foo food foo\n", "replace all is one undo step");
        // Match-case toggle: default smart-case already exact for uppercase; lowercase + match_case
        // leaves only the exact-lowercase occurrence.
        app.find.as_mut().unwrap().whole_word = true;
        app.find.as_mut().unwrap().match_case = true;
        app.find.as_mut().unwrap().query.replace_text("foo");
        app.update_find(&mut tx);
        assert_eq!(app.find.as_ref().unwrap().matches.len(), 2, "foo and foo, not Foo/food");

        // Editing the buffer refreshes find offsets without stale ranges.
        app.find = None;
        app.tabs[0].edit.replace_text("foo foo\n".to_string());
        app.open_find(&mut tx);
        app.find.as_mut().unwrap().query.replace_text("foo");
        app.update_find(&mut tx);
        app.tabs[0].edit.set_caret(0);
        app.tabs[0].edit.insert("X ");
        app.sync_find_after_edit();
        let matches = app.find.as_ref().unwrap().matches.clone();
        assert_eq!(matches.len(), 2);
        for (a, b) in matches {
            assert_eq!(&app.tabs[0].edit.text[a..b], "foo");
        }

        // Regex replace uses capture groups, applies Replace current once, and reports errors.
        app.find = None;
        app.tabs[0].edit.replace_text("foo_bar baz_qux\n".to_string());
        app.open_replace(&mut tx);
        {
            let f = app.find.as_mut().unwrap();
            f.regex = true;
            f.query.replace_text(r"(\w+)_(\w+)");
            f.replace.replace_text("$2-$1");
        }
        app.update_find(&mut tx);
        assert_eq!(app.find.as_ref().unwrap().matches.len(), 2);
        app.replace_current(&mut tx);
        assert_eq!(app.tabs[0].edit.text, "bar-foo baz_qux\n");
        app.replace_all(&mut tx);
        assert_eq!(app.tabs[0].edit.text, "bar-foo qux-baz\n");
        app.tabs[0].edit.undo();
        assert_eq!(app.tabs[0].edit.text, "bar-foo baz_qux\n");
        app.find.as_mut().unwrap().query.replace_text("(");
        app.update_find(&mut tx);
        assert!(app.find.as_ref().unwrap().error.is_some(), "invalid regex sets error");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn go_to_line_places_caret_and_scrolls() {
        let dir = std::env::temp_dir().join(format!("tinta-goto-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let body: String = (0..240).map(|i| format!("line {i:03}\n")).collect();
        std::fs::write(dir.join("long.txt"), body).unwrap();
        let mut app = App::load(dir.clone(), Some("long.txt".to_string()));
        app.dark_override = Some(true);
        let mut rt = rune::Runtime::new(app, ui::view, (1180.0, 760.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        let goto = KeyEvent { key: Key::Command('g'), mods: Mods { ctrl: true, ..Mods::default() } };
        rt.update(|s, tx| {
            app::on_key(s, &goto, tx);
        });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(matches!(rt.state.prompt.as_ref().map(|p| &p.kind), Some(app::PromptKind::GoToLine)));
        rt.update(|s, _| {
            if let Some(p) = &mut s.prompt {
                p.input.replace_text("200:5");
            }
        });
        rt.frame(1.0 / 60.0);
        rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
        for _ in 0..10 {
            rt.frame(1.0 / 60.0);
        }
        assert!(rt.state.prompt.is_none());
        let active = rt.state.active;
        let pos = rt.state.tabs[active].edit.range().0;
        let line = rt.state.tabs[active].edit.line_of_byte(pos);
        let col = pos - rt.state.tabs[active].edit.line_range(line).start;
        assert_eq!((line, col), (199, 4), "caret lands on line 200, column 5");
        let top = rt.state.tabs[active].layout.read_anchor().map(|a| a.line);
        assert!(top.is_some_and(|l| l >= 180 && l <= 200), "editor scrolls near line 200: {top:?}");
        let texts: Vec<_> = rt.elements().iter().filter_map(|e| e.text.clone()).collect();
        assert!(texts.iter().any(|t| t.contains("Ln 200, Col 5")), "status shows caret: {texts:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn closing_dirty_tab_prompts_and_resolves_save_or_discard() {
        let dir = std::env::temp_dir().join(format!("tinta-close-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), "alpha\n").unwrap();
        std::fs::write(dir.join("b.txt"), "beta\n").unwrap();
        let mut app = App::load(dir.clone(), Some("a.txt".to_string()));
        app.open_file("b.txt");
        app.tabs[0].edit.replace_text("changed\n".to_string());
        app.dark_override = Some(true);
        let mut rt = rune::Runtime::new(app, ui::view, (1180.0, 760.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        rt.update(|s, tx| s.request_close_tab(0, tx));
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(matches!(rt.state.prompt.as_ref().map(|p| &p.kind), Some(app::PromptKind::CloseTab { index: 0 })));
        assert!(rt.find("prompt-card").is_some());
        assert!(rt.find("prompt-discard").is_some());
        assert!(rt.find("prompt-save").is_some());
        // Cancel keeps the tab and its text.
        rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
        rt.frame(1.0 / 60.0);
        assert!(rt.state.prompt.is_none());
        assert_eq!(rt.state.tabs.len(), 2);
        assert_eq!(rt.state.tabs[0].edit.text, "changed\n");
        // Discard closes without writing.
        rt.update(|s, tx| s.request_close_tab(0, tx));
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
        rt.frame(1.0 / 60.0);
        rt.update(|s, tx| s.request_close_tab(0, tx));
        rt.frame(1.0 / 60.0);
        let (dx, dy) = rt.find("prompt-discard").expect("discard button");
        rt.pointer_down(dx, dy);
        rt.pointer_up(dx, dy);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.tabs.len(), 1);
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "alpha\n");
        // Save prompt writes before closing.
        rt.update(|s, _| {
            s.tabs[0].edit.replace_text("beta changed\n".to_string());
        });
        rt.update(|s, tx| s.request_close_tab(0, tx));
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.tabs.is_empty());
        assert_eq!(std::fs::read_to_string(dir.join("b.txt")).unwrap(), "beta changed\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn settings_persist_and_restore_session_tabs() {
        let dir = std::env::temp_dir().join(format!("tinta-persist-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("one.txt"), "one\n").unwrap();
        std::fs::write(dir.join("two.txt"), "two\n").unwrap();
        let mut app = App::load(dir.clone(), Some("one.txt".to_string()));
        app.open_file("two.txt");
        app.set_font_size(16.0);
        app.sidebar_w = 330.0;
        app.dark_override = Some(true);
        app.scroll_sync = false;
        app.word_wrap = true;
        let path = dir.join("state.conf");
        app.enable_persistence(path.clone(), crate::settings::Settings::default(), false);
        app.mark_settings_dirty();
        app.flush_settings();
        let saved = crate::settings::Settings::load(&path);
        assert_eq!(saved.font_size, Some(16.0));
        assert_eq!(saved.open_files, vec!["one.txt".to_string(), "two.txt".to_string()]);
        assert_eq!(saved.active_file.as_deref(), Some("two.txt"));

        let mut restored = App::load(dir.clone(), None);
        restored.enable_persistence(path.clone(), saved, true);
        assert_eq!(restored.font_size, 16.0);
        assert_eq!(restored.sidebar_w, 330.0);
        assert_eq!(restored.dark_override, Some(true));
        assert!(!restored.scroll_sync);
        assert!(restored.word_wrap);
        let rels: Vec<_> = restored.tabs.iter().map(|t| t.rel.clone()).collect();
        assert_eq!(rels, vec!["one.txt".to_string(), "two.txt".to_string()]);
        assert_eq!(restored.tabs[restored.active].rel, "two.txt");

        // CLI file opening wins over restored session tabs.
        let mut cli = App::load(dir.clone(), Some("one.txt".to_string()));
        cli.enable_persistence(path.clone(), crate::settings::Settings::load(&path), false);
        assert_eq!(cli.tabs.len(), 1);
        assert_eq!(cli.tabs[0].rel, "one.txt");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn scm_ui_discard_button_confirms_and_hunk_button_stages_selection() {
        let dir = std::env::temp_dir().join(format!("tinta-scm2-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let run = |args: &[&str]| {
            let out = test_git().arg("-C").arg(&dir).args(args).output().expect("git runs");
            assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        };
        let base: String = (0..30).map(|i| format!("line {i:02}\n")).collect();
        run(&["init", "-q", "-b", "main"]);
        run(&["config", "core.autocrlf", "false"]);
        run(&["config", "user.email", "t@example.com"]);
        run(&["config", "user.name", "T"]);
        std::fs::write(dir.join("a.txt"), &base).unwrap();
        run(&["add", "."]);
        run(&["commit", "-q", "-m", "init"]);
        let mut new_text: Vec<String> = (0..30).map(|i| format!("line {i:02}\n")).collect();
        new_text[2] = "line 02 edited\n".to_string();
        new_text[25] = "line 25 edited\n".to_string();
        std::fs::write(dir.join("a.txt"), new_text.concat()).unwrap();
        std::fs::write(dir.join("u.txt"), "untracked\n").unwrap();
        let mut app = App::load(dir.clone(), Some("a.txt".to_string()));
        app.dark_override = Some(true);
        app.sidebar_open = true;
        app.sidebar_tab = app::SidebarTab::Changes;
        let mut rt = rune::Runtime::new(app, ui::view, (1180.0, 760.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.unstaged.len(), 2);
        // Click discard on the untracked row (second row), see confirmation, cancel.
        let (dx, dy) = rt.find("discard-row-1").expect("discard button rendered");
        rt.pointer_down(dx, dy);
        rt.pointer_up(dx, dy);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(matches!(
            rt.state.prompt.as_ref().map(|p| &p.kind),
            Some(app::PromptKind::Discard { request: app::DiscardRequest::UntrackedFile { .. } })
        ));
        let texts: Vec<_> = rt.elements().iter().filter_map(|e| e.text.clone()).collect();
        assert!(texts.iter().any(|t| t.contains("Delete untracked file u.txt?")), "dialog copy: {texts:?}");
        rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(dir.join("u.txt").exists(), "cancel leaves untracked file");

        // Open the a.txt diff, select a hunk line, and click Stage hunk.
        rt.update(|s, _| s.open_change("a.txt", false));
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        rt.update(|s, _| {
            use rune_kit::diff::{DiffLine, LineRef, Side};
            s.diff.set_cursor(Some(DiffLine { file: 0, at: LineRef::new(Side::New, 3) }));
        });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        let (sx, sy) = rt.find("stage-hunk").expect("stage-hunk button");
        rt.pointer_down(sx, sy);
        rt.pointer_up(sx, sy);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.staged.iter().any(|e| e.rel == "a.txt"), "hunk staged via UI");
        let index = test_git()
            .arg("-C")
            .arg(&dir)
            .args(["show", ":a.txt"])
            .output()
            .unwrap();
        let index = String::from_utf8_lossy(&index.stdout);
        assert!(index.contains("line 02 edited"));
        assert!(!index.contains("line 25 edited"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn scm_ui_stage_and_unstage_line_buttons_act_on_only_the_selected_line() {
        let dir = std::env::temp_dir().join(format!("tinta-scm-lines-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let run = |args: &[&str]| {
            let out = test_git().arg("-C").arg(&dir).args(args).output().expect("git runs");
            assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        };
        let base: String = (0..20).map(|i| format!("line {i:02}\n")).collect();
        run(&["init", "-q", "-b", "main"]);
        run(&["config", "core.autocrlf", "false"]);
        run(&["config", "user.email", "t@example.com"]);
        run(&["config", "user.name", "T"]);
        std::fs::write(dir.join("a.txt"), &base).unwrap();
        run(&["add", "."]);
        run(&["commit", "-q", "-m", "init"]);
        let mut changed: Vec<String> = (0..20).map(|i| format!("line {i:02}\n")).collect();
        changed[2] = "line 02 edited\n".to_string();
        changed[4] = "line 04 edited\n".to_string();
        std::fs::write(dir.join("a.txt"), changed.concat()).unwrap();
        let mut app = App::load(dir.clone(), Some("a.txt".to_string()));
        app.dark_override = Some(true);
        app.sidebar_open = true;
        app.sidebar_tab = app::SidebarTab::Changes;
        let mut rt = rune::Runtime::new(app, ui::view, (1180.0, 760.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        rt.update(|s, _| s.open_change("a.txt", false));
        rt.update(|s, _| {
            use rune_kit::diff::{DiffLine, LineRef, Side};
            s.diff.set_cursor(Some(DiffLine { file: 0, at: LineRef::new(Side::New, 3) }));
        });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.find("stage-lines").is_some(), "Stage line button rendered");
        let (sx, sy) = rt.find("stage-lines").expect("stage-lines button");
        rt.pointer_down(sx, sy);
        rt.pointer_up(sx, sy);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        let index = test_git()
            .arg("-C")
            .arg(&dir)
            .args(["show", ":a.txt"])
            .output()
            .unwrap();
        let index = String::from_utf8_lossy(&index.stdout);
        assert!(index.contains("line 02 edited"), "selected line staged via UI");
        assert!(!index.contains("line 04 edited"), "same-hunk unselected line stays unstaged");

        rt.update(|s, _| s.open_change("a.txt", true));
        rt.update(|s, _| {
            use rune_kit::diff::{DiffLine, LineRef, Side};
            s.diff.set_cursor(Some(DiffLine { file: 0, at: LineRef::new(Side::New, 3) }));
        });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        let (ux, uy) = rt.find("unstage-lines").expect("unstage-lines button");
        rt.pointer_down(ux, uy);
        rt.pointer_up(ux, uy);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        let index = test_git()
            .arg("-C")
            .arg(&dir)
            .args(["show", ":a.txt"])
            .output()
            .unwrap();
        let index = String::from_utf8_lossy(&index.stdout);
        assert!(index.contains("line 02\n") && !index.contains("line 02 edited"), "selected line unstaged via UI");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn search_replace_undo_button_renders_and_reverts_workspace_edits() {
        let dir = std::env::temp_dir().join(format!("tinta-search-undo-ui-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), "foo
").unwrap();
        std::fs::write(dir.join("b.txt"), "foo
").unwrap();
        let mut app = App::load(dir.clone(), Some("a.txt".to_string()));
        app.dark_override = Some(true);
        app.sidebar_tab = app::SidebarTab::Search;
        app.sidebar_open = true;
        app.search_query = TextEdit::new("foo");
        app.search_replace = TextEdit::new("bar");
        let mut rt = rune::Runtime::new(app, ui::view, (1180.0, 760.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        rt.update(|s, tx| {
            s.replace_in_workspace(tx);
        });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(std::fs::read_to_string(dir.join("b.txt")).unwrap(), "bar
");
        assert!(rt.find("search-replace-row").is_some());
        let texts: Vec<_> = rt.elements().iter().filter_map(|e| e.text.clone()).collect();
        assert!(texts.iter().any(|t| t == "Undo"), "Undo button shown after replace: {texts:?}");
        let undo_pos = rt
            .elements()
            .into_iter()
            .find(|e| e.text.as_deref() == Some("Undo") && !e.exiting)
            .map(|e| (e.rect[0] + e.rect[2] * 0.5, e.rect[1] + e.rect[3] * 0.5))
            .expect("undo text rect");
        rt.pointer_down(undo_pos.0, undo_pos.1);
        rt.pointer_up(undo_pos.0, undo_pos.1);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(std::fs::read_to_string(dir.join("b.txt")).unwrap(), "foo
", "Undo restored disk");
        assert_eq!(rt.state.tabs[rt.state.active].edit.text, "foo
", "Undo restored buffer");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn history_load_more_and_loading_states_render() {
        let mut rt = runtime();
        rt.update(|s, _| {
            scene_history(s);
            s.history_has_more = true;
            s.history_more_loading = false;
        });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.find("history-load-more").is_some(), "load-more row rendered");
        let texts: Vec<_> = rt.elements().iter().filter_map(|e| e.text.clone()).collect();
        assert!(texts.iter().any(|t| t.contains("Load more commits")), "load-more label: {texts:?}");
        assert!(texts.iter().any(|t| t.contains("commits loaded")), "header shows loaded count");
        rt.update(|s, _| {
            s.history_more_loading = true;
            s.history_patch_loading = true;
        });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        let texts: Vec<_> = rt.elements().iter().filter_map(|e| e.text.clone()).collect();
        assert!(texts.iter().any(|t| t.contains("Loading…")), "load-more loading label: {texts:?}");
        assert!(rt.find("history-loading-diff").is_some(), "commit diff loading placeholder");
        assert!(texts.iter().any(|t| t.contains("Loading commit diff…")));
        rt.update(|s, _| {
            s.history_patch_loading = false;
            s.history_loading = true;
            s.history_more_loading = false;
            s.history.clear();
        });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.find("history-loading").is_some(), "history loading placeholder");
        let texts: Vec<_> = rt.elements().iter().filter_map(|e| e.text.clone()).collect();
        assert!(texts.iter().any(|t| t.contains("Loading commit history…")));
    }

    #[test]
    fn history_pane_clicking_commit_shows_files_and_diff() {
        let dir = std::env::temp_dir().join(format!("tinta-history-ui-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let run = |args: &[&str]| {
            let out = test_git().arg("-C").arg(&dir).args(args).output().expect("git runs");
            assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        };
        run(&["init", "-q", "-b", "main"]);
        run(&["config", "core.autocrlf", "false"]);
        run(&["config", "user.email", "t@example.com"]);
        run(&["config", "user.name", "T"]);
        std::fs::write(dir.join("a.txt"), "one\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-q", "-m", "initial"]);
        std::fs::write(dir.join("a.txt"), "one\ntwo\n").unwrap();
        std::fs::write(dir.join("b.txt"), "bee\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-q", "-m", "second commit"]);
        let mut app = App::load(dir.clone(), Some("a.txt".to_string()));
        app.dark_override = Some(true);
        app.sidebar_open = true;
        app.sidebar_tab = app::SidebarTab::Changes;
        let mut rt = rune::Runtime::new(app, ui::view, (1180.0, 760.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        let (hx, hy) = rt.find("scm-history").expect("history toolbar button");
        rt.pointer_down(hx, hy);
        rt.pointer_up(hx, hy);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.show_history);
        assert_eq!(rt.state.history_selected, Some(0), "newest commit selected on open");
        assert_eq!(rt.state.history_diff.files().len(), 2);
        assert!(rt.find("history-header").is_some());
        assert!(rt.find("history-diff").is_some(), "commit diff rendered");
        assert!(rt.find("history-file-0").is_some(), "changed file chip rendered");
        assert!(rt.find("history-file-1").is_some());

        // Clicking the root commit selects its diff (a.txt added).
        let (rx, ry) = rt.find("history-row-1").expect("root commit row");
        rt.pointer_down(rx, ry);
        rt.pointer_up(rx, ry);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.history_selected, Some(1));
        let files = rt.state.history_diff.files();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].path(), "a.txt");
        assert!(rt.find("history-diff").is_some());
        let (fx, fy) = rt.find("history-file-0").expect("root commit file chip");
        rt.pointer_down(fx, fy);
        rt.pointer_up(fx, fy);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.history_file_selected, Some(0));
        let texts: Vec<_> = rt.elements().iter().filter_map(|e| e.text.clone()).collect();
        assert!(texts.iter().any(|t| t.contains("initial")), "commit subject rendered");
        assert!(texts.iter().any(|t| t.contains("a.txt")), "changed file listed");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn commit_context_menus_copy_ids_compare_and_switch_to_blame() {
        let dir = std::env::temp_dir().join(format!("tinta-commit-menu-ui-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let run = |args: &[&str]| {
            let out = test_git().arg("-C").arg(&dir).args(args).output().expect("git runs");
            assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
            String::from_utf8_lossy(&out.stdout).into_owned()
        };
        run(&["init", "-q", "-b", "main"]);
        run(&["config", "core.autocrlf", "false"]);
        run(&["config", "user.email", "t@example.com"]);
        run(&["config", "user.name", "T"]);
        std::fs::write(dir.join("a.txt"), "one\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-q", "-m", "initial"]);
        let root_hash = run(&["rev-parse", "HEAD"]).trim().to_string();
        std::fs::write(dir.join("a.txt"), "one\ntwo\n").unwrap();
        std::fs::write(dir.join("b.txt"), "bee\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-q", "-m", "second"]);
        let head_hash = run(&["rev-parse", "HEAD"]).trim().to_string();
        let head_short = run(&["rev-parse", "--short", "HEAD"]).trim().to_string();
        std::fs::write(dir.join("a.txt"), "one\ntwo\nthree\n").unwrap();

        let mut app = App::load(dir.clone(), Some("a.txt".to_string()));
        app.dark_override = Some(true);
        app.sidebar_open = true;
        app.sidebar_tab = app::SidebarTab::Changes;
        app.show_history_view();
        assert_eq!(app.history.len(), 2);
        assert_eq!(app.history_selected, Some(0));
        let mut rt = rune::Runtime::new(app, ui::view, (1180.0, 760.0), Env::new(true, 1.0));
        let clip = rune::clipboard::memory();
        rt.use_clipboard(&clip);
        for _ in 0..3 {
            rt.frame(1.0 / 60.0);
        }
        let secondary = |rt: &mut rune::Runtime<App>, (x, y): (f32, f32)| {
            rt.button_down(x, y, PointerButton::Secondary);
            rt.frame(1.0 / 60.0);
            rt.button_up(x, y, PointerButton::Secondary);
            for _ in 0..4 {
                rt.frame(1.0 / 60.0);
            }
        };
        let secondary_key = |rt: &mut rune::Runtime<App>, key: &str| {
            let rect = rt
                .elements()
                .into_iter()
                .find(|e| !e.exiting && e.key.as_deref() == Some(key))
                .map(|e| e.rect)
                .unwrap_or_else(|| panic!("missing click target {key}"));
            secondary(rt, (rect[0] + rect[2] * 0.5, rect[1] + rect[3] * 0.5));
        };
        let menu_click = |rt: &mut rune::Runtime<App>, label: &str| {
            let rect = rt
                .elements()
                .into_iter()
                .find(|e| !e.exiting && e.text.as_deref() == Some(label) && e.rect[2] > 0.0 && e.rect[3] > 0.0)
                .map(|e| e.rect)
                .unwrap_or_else(|| panic!("missing commit menu item {label}"));
            let (x, y) = (rect[0] + rect[2] * 0.5, rect[1] + rect[3] * 0.5);
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
            for _ in 0..4 {
                rt.frame(1.0 / 60.0);
            }
        };

        // Right-click a history row: copy the full or short ID for that exact commit.
        secondary_key(&mut rt, "history-row-1");
        assert!(matches!(
            rt.state.commit_menu.as_ref().map(|(target, _)| target),
            Some(app::CommitMenuTarget::Commit { index: 1, hash, .. }) if hash == &root_hash
        ));
        let texts = element_texts(&rt);
        for label in [
            "Copy Commit ID",
            "Copy Short Commit ID",
            "Compare with Working Tree",
            "Compare with HEAD",
            "Compare a.txt with This Commit",
        ] {
            assert!(texts.iter().any(|t| t == label), "commit menu item {label:?}: {texts:?}");
        }
        menu_click(&mut rt, "Copy Commit ID");
        assert!(rt.state.commit_menu.is_none());
        assert_eq!(clip.text().as_deref().map(String::as_str), Some(root_hash.as_str()));
        assert!(rt.state.status.as_ref().is_some_and(|(m, _)| m == &format!("Copied commit ID: {root_hash}")));

        secondary_key(&mut rt, "history-row-0");
        menu_click(&mut rt, "Copy Short Commit ID");
        assert_eq!(clip.text().as_deref().map(String::as_str), Some(head_short.as_str()));
        assert!(rt.state.status.as_ref().is_some_and(|(m, _)| m == &format!("Copied short commit ID: {head_short}")));

        // Compare the selected commit with the working tree; the detail pane explains the mode.
        secondary_key(&mut rt, "history-row-0");
        menu_click(&mut rt, "Compare with Working Tree");
        assert_eq!(rt.state.history_compare, Some(app::HistoryCompare::WorkingTree));
        assert!(rt.find("history-compare-bar").is_some(), "comparison bar rendered");
        let texts = element_texts(&rt);
        assert!(texts.iter().any(|t| t == "All files · vs working tree"), "compare label: {texts:?}");
        assert_eq!(rt.state.history_diff.files().len(), 1);
        assert!(rt.state.history_diff.files()[0].hunks.iter().any(|h| h.lines.iter().any(|l| l.text == "three")));
        let commit_btn = rt
            .elements()
            .into_iter()
            .find(|e| e.role == "button" && e.label.as_deref() == Some("Commit diff"))
            .map(|e| e.rect)
            .expect("Commit diff button");
        rt.pointer_down(commit_btn[0] + commit_btn[2] * 0.5, commit_btn[1] + commit_btn[3] * 0.5);
        rt.pointer_up(commit_btn[0] + commit_btn[2] * 0.5, commit_btn[1] + commit_btn[3] * 0.5);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.history_compare.is_none(), "Commit diff returns to the parent diff");
        assert!(rt.find("history-compare-bar").is_none());

        // Right-click the selected commit header.
        let head_rect = rt
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("history-selected"))
            .expect("history selected header")
            .rect;
        secondary(&mut rt, (head_rect[0] + 54.0, head_rect[1] + head_rect[3] * 0.5));
        assert!(matches!(
            rt.state.commit_menu.as_ref().map(|(target, _)| target),
            Some(app::CommitMenuTarget::Commit { index: 0, hash, .. }) if hash == &head_hash
        ));
        rt.key(KeyEvent { key: Key::Escape, mods: Mods::NONE });
        for _ in 0..3 {
            rt.frame(1.0 / 60.0);
        }
        assert!(rt.state.commit_menu.is_none(), "Escape closes the commit menu");

        // Right-click a changed-file chip: compare that file against working tree or HEAD.
        secondary_key(&mut rt, "history-file-0");
        assert!(matches!(
            rt.state.commit_menu.as_ref().map(|(target, _)| target),
            Some(app::CommitMenuTarget::File { rel, .. }) if rel == "a.txt"
        ));
        let texts = element_texts(&rt);
        assert!(texts.iter().any(|t| t == "Compare File with Working Tree"));
        assert!(texts.iter().any(|t| t == "Compare File with HEAD"));
        assert!(texts.iter().any(|t| t == "Copy File Path"));
        menu_click(&mut rt, "Compare File with Working Tree");
        assert_eq!(rt.state.history_compare, Some(app::HistoryCompare::FileWorkingTree("a.txt".into())));
        assert_eq!(rt.state.history_diff.files().len(), 1);
        assert_eq!(rt.state.history_diff.files()[0].path(), "a.txt");

        // Blame rows expose the same copy-ID menu for the commit on that line.
        rt.update(|s, _| s.set_git_pane_tab(app::GitPaneTab::Blame));
        for _ in 0..4 {
            rt.frame(1.0 / 60.0);
        }
        assert!(rt.find("blame-row-0").is_some(), "blame loaded");
        secondary_key(&mut rt, "blame-row-0");
        assert!(matches!(
            rt.state.commit_menu.as_ref().map(|(target, _)| target),
            Some(app::CommitMenuTarget::Blame { hash, .. }) if hash == &root_hash
        ));
        menu_click(&mut rt, "Copy Commit ID");
        assert_eq!(clip.text().as_deref().map(String::as_str), Some(root_hash.as_str()));

        // Command-backed HEAD copy shares the same behavior.
        rt.update(|s, tx| s.copy_head_commit_id(false, tx));
        rt.frame(1.0 / 60.0);
        assert_eq!(clip.text().as_deref().map(String::as_str), Some(head_hash.as_str()));
        rt.update(|s, tx| s.copy_head_commit_id(true, tx));
        rt.frame(1.0 / 60.0);
        assert_eq!(clip.text().as_deref().map(String::as_str), Some(head_short.as_str()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn file_compare_tree_menu_previous_and_commit_search_palette() {
        let dir = std::env::temp_dir().join(format!("tinta-file-compare-ui-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        let run = |args: &[&str]| {
            let out = test_git().arg("-C").arg(&dir).args(args).output().expect("git runs");
            assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
            String::from_utf8_lossy(&out.stdout).into_owned()
        };
        run(&["init", "-q", "-b", "main"]);
        run(&["config", "core.autocrlf", "false"]);
        run(&["config", "user.email", "t@example.com"]);
        run(&["config", "user.name", "T"]);
        std::fs::write(dir.join("src/canvasPool.ts"), "one\n").unwrap();
        std::fs::write(dir.join("other.txt"), "other\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-q", "-m", "Initial canvas pool"]);
        let first_hash = run(&["rev-parse", "HEAD"]).trim().to_string();
        std::fs::write(dir.join("src/canvasPool.ts"), "one\ntwo\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-q", "--author=Maya Dev <maya@example.com>", "-m", "Add pool sizing"]);
        let second_hash = run(&["rev-parse", "HEAD"]).trim().to_string();
        std::fs::write(dir.join("src/canvasPool.ts"), "one\ntwo\nthree\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-q", "-m", "Tune allocation"]);
        let third_hash = run(&["rev-parse", "HEAD"]).trim().to_string();
        let third_short = run(&["rev-parse", "--short", "HEAD"]).trim().to_string();
        std::fs::write(dir.join("other.txt"), "other changed\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-q", "-m", "Unrelated change"]);
        std::fs::write(dir.join("src/canvasPool.ts"), "one\ntwo\nthree\nfour\n").unwrap();

        let mut app = App::load(dir.clone(), Some("src/canvasPool.ts".to_string()));
        app.dark_override = Some(true);
        app.sidebar_open = true;
        app.sidebar_tab = app::SidebarTab::Files;
        app.tree.expand_to("src/canvasPool.ts");
        app.tree.select("src/canvasPool.ts");
        let mut rt = rune::Runtime::new(app, ui::view, (1180.0, 760.0), Env::new(true, 1.0));
        for _ in 0..3 {
            rt.frame(1.0 / 60.0);
        }
        let right_click_file = |rt: &mut rune::Runtime<App>| {
            let (x, y) = tree_row_center(rt, "src/canvasPool.ts");
            rt.button_down(x, y, PointerButton::Secondary);
            rt.frame(1.0 / 60.0);
            rt.button_up(x, y, PointerButton::Secondary);
            for _ in 0..4 {
                rt.frame(1.0 / 60.0);
            }
        };
        let click_text = |rt: &mut rune::Runtime<App>, label: &str| {
            let rect = rt
                .elements()
                .into_iter()
                .find(|e| !e.exiting && e.text.as_deref() == Some(label) && e.rect[2] > 0.0 && e.rect[3] > 0.0)
                .map(|e| e.rect)
                .unwrap_or_else(|| panic!("missing menu item {label}"));
            let (x, y) = (rect[0] + rect[2] * 0.5, rect[1] + rect[3] * 0.5);
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
            for _ in 0..4 {
                rt.frame(1.0 / 60.0);
            }
        };
        let click_button = |rt: &mut rune::Runtime<App>, path: &str, label: &str| {
            let rect = rt
                .elements()
                .into_iter()
                .find(|e| e.role == "button" && e.label.as_deref() == Some(label) && e.path.contains(path))
                .map(|e| e.rect)
                .unwrap_or_else(|| panic!("missing button {label} in {path}"));
            let (x, y) = (rect[0] + rect[2] * 0.5, rect[1] + rect[3] * 0.5);
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
            for _ in 0..4 {
                rt.frame(1.0 / 60.0);
            }
        };

        // File context menu exposes both compare actions.
        right_click_file(&mut rt);
        assert_eq!(rt.state.tree_menu.as_ref().map(|(id, _)| id.as_str()), Some("src/canvasPool.ts"));
        let texts = element_texts(&rt);
        assert!(texts.iter().any(|t| t == "Compare with Previous"), "previous item: {texts:?}");
        assert!(texts.iter().any(|t| t == "Compare with Specific…"), "specific item: {texts:?}");

        // Compare with Previous compares the working tree file against HEAD.
        click_text(&mut rt, "Compare with Previous");
        let compare = rt.state.file_compare.as_ref().expect("previous comparison open");
        assert_eq!(compare.rel, "src/canvasPool.ts");
        assert_eq!(compare.target, app::FileCompareTarget::Previous);
        assert_eq!(compare.diff.files().len(), 1);
        assert_eq!(compare.diff.files()[0].path(), "src/canvasPool.ts");
        assert!(compare.diff.files()[0].hunks.iter().any(|h| h.lines.iter().any(|l| l.text == "four")));
        assert!(rt.find("file-compare-header").is_some());
        assert!(rt.find("file-compare-diff").is_some());
        let texts = element_texts(&rt);
        assert!(texts.iter().any(|t| t == "vs HEAD · previous"), "previous target shown: {texts:?}");
        click_button(&mut rt, "file-compare-close", "Close");
        assert!(rt.state.file_compare.is_none(), "Close returns to the editor");

        // Compare with Specific opens a commit search popup scoped to this file.
        right_click_file(&mut rt);
        click_text(&mut rt, "Compare with Specific…");
        assert_eq!(rt.state.palette.as_ref().map(|p| p.kind), Some(app::PaletteKind::FileCompare));
        assert_eq!(rt.state.compare_file_rel.as_deref(), Some("src/canvasPool.ts"));
        assert_eq!(rt.state.compare_file_history.len(), 3, "only commits touching the file are listed");
        assert!(
            rt.state.compare_file_history.iter().all(|c| c.subject != "Unrelated change"),
            "unrelated commits stay out of file compare search"
        );
        assert!(rt.elements().iter().any(|e| e.focused && e.path.contains("palette-input")));
        assert!(rt.find("palette-row-0").is_some() && rt.find("palette-row-2").is_some());
        assert!(rt.find("palette-row-3").is_none());

        // Keyboard arrows wrap and move selection while the search input keeps focus.
        rt.key(KeyEvent { key: Key::Down, mods: Mods::NONE });
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.palette.as_ref().unwrap().sel, 1);
        rt.key(KeyEvent { key: Key::Down, mods: Mods::NONE });
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.palette.as_ref().unwrap().sel, 2);
        rt.key(KeyEvent { key: Key::Up, mods: Mods::NONE });
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.palette.as_ref().unwrap().sel, 1);
        rt.key(KeyEvent { key: Key::Up, mods: Mods::NONE });
        rt.frame(1.0 / 60.0);
        rt.key(KeyEvent { key: Key::Up, mods: Mods::NONE });
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.palette.as_ref().unwrap().sel, 2, "Up wraps from first to last");

        // Search filters by commit message and Enter selects.
        rt.key(KeyEvent { key: Key::Text("tune".into()), mods: Mods::NONE });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.palette.as_ref().unwrap().query.text, "tune");
        assert_eq!(rt.state.palette.as_ref().unwrap().sel, 0);
        assert_eq!(app::palette_rows(&rt.state).len(), 1);
        let texts = element_texts(&rt);
        assert!(texts.iter().any(|t| t.contains("Tune allocation")), "filtered commit row: {texts:?}");
        rt.key(KeyEvent { key: Key::Enter, mods: Mods::NONE });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.palette.is_none(), "Enter selects the commit and closes the popup");
        let compare = rt.state.file_compare.as_ref().expect("specific comparison open");
        assert!(matches!(
            &compare.target,
            app::FileCompareTarget::Commit { hash, .. } if hash == &third_hash
        ));
        assert_eq!(compare.diff.files().len(), 1);
        assert!(compare.diff.files()[0].hunks.iter().any(|h| h.lines.iter().any(|l| l.text == "four")));
        let texts = element_texts(&rt);
        assert!(
            texts.iter().any(|t| t == &format!("vs {third_short} · Tune allocation")),
            "specific target summary shown: {texts:?}"
        );
        click_button(&mut rt, "file-compare-close", "Close");

        // Mouse hover selects and click opens the hovered result after a search.
        right_click_file(&mut rt);
        click_text(&mut rt, "Compare with Specific…");
        rt.key(KeyEvent { key: Key::Text("pool".into()), mods: Mods::NONE });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        let filtered = app::palette_rows(&rt.state);
        assert_eq!(filtered.len(), 2, "subject search matches both pool commits");
        assert!(filtered.iter().any(|row| matches!(row, app::PaletteRow::Commit { hash, .. } if hash == &second_hash)));
        let (rx, ry) = rt.find("palette-row-1").expect("second filtered commit row");
        rt.pointer_move(rx, ry);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.palette.as_ref().unwrap().sel, 1, "mouse hover selects the row");
        rt.pointer_down(rx, ry);
        rt.pointer_up(rx, ry);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.palette.is_none(), "click selects the commit");
        let compare = rt.state.file_compare.as_ref().expect("mouse-selected comparison open");
        assert!(matches!(
            &compare.target,
            app::FileCompareTarget::Commit { hash, .. } if hash == &first_hash
        ));
        assert_eq!(compare.diff.files().len(), 1);
        assert!(compare.diff.files()[0].hunks.iter().any(|h| h.lines.iter().any(|l| l.text == "four")));
        click_button(&mut rt, "file-compare-close", "Close");

        // No-match state and Escape close the popup cleanly.
        right_click_file(&mut rt);
        click_text(&mut rt, "Compare with Specific…");
        rt.key(KeyEvent { key: Key::Text("zzzz".into()), mods: Mods::NONE });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(app::palette_rows(&rt.state).is_empty());
        let texts = element_texts(&rt);
        assert!(texts.iter().any(|t| t == "No matching commits"), "no-match message: {texts:?}");
        rt.key(KeyEvent { key: Key::Escape, mods: Mods::NONE });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.palette.is_none());
        assert!(rt.state.file_compare.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn git_blame_and_history_ui_navigate_and_render() {
        let dir = std::env::temp_dir().join(format!("tinta-blame-ui-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let run = |args: &[&str]| {
            let out = test_git().arg("-C").arg(&dir).args(args).output().expect("git runs");
            assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        };
        run(&["init", "-q", "-b", "main"]);
        run(&["config", "core.autocrlf", "false"]);
        run(&["config", "user.email", "t@example.com"]);
        run(&["config", "user.name", "T"]);
        std::fs::write(dir.join("a.txt"), "one\ntwo\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-q", "-m", "initial"]);
        std::fs::write(dir.join("a.txt"), "one\nTWO\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-q", "-m", "second commit"]);
        let mut app = App::load(dir.clone(), Some("a.txt".to_string()));
        app.dark_override = Some(true);
        app.sidebar_open = true;
        app.sidebar_tab = app::SidebarTab::Changes;
        let mut rt = rune::Runtime::new(app, ui::view, (1180.0, 760.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);

        // Open history: commit rows render without a graph glyph rail.
        let (hx, hy) = rt.find("scm-history").expect("history toolbar button");
        rt.pointer_down(hx, hy);
        rt.pointer_up(hx, hy);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.show_history);
        assert_eq!(rt.state.git_pane_tab, app::GitPaneTab::History);
        assert!(rt.find("history-row-0").is_some(), "first commit row rendered");
        assert!(rt.find("history-row-1").is_some(), "second commit row rendered");
        assert!(rt.find("history-graph-0").is_none(), "graph glyph rail removed from history rows");
        let texts: Vec<_> = rt.elements().iter().filter_map(|e| e.text.clone()).collect();
        assert!(texts.iter().any(|t| t == "History"), "history tab button present");
        assert!(texts.iter().any(|t| t == "Blame"), "blame tab button present");

        // Switch to Blame inside the Git pane; sync fallback loads porcelain blame.
        let (bx, by) = rt.find("git-pane-blame").expect("blame tab");
        rt.pointer_down(bx, by);
        rt.pointer_up(bx, by);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.git_pane_tab, app::GitPaneTab::Blame);
        assert!(rt.find("blame-body").is_some());
        assert!(rt.find("blame-row-0").is_some());
        assert!(rt.find("blame-row-1").is_some());
        let texts: Vec<_> = rt.elements().iter().filter_map(|e| e.text.clone()).collect();
        assert!(texts.iter().any(|t| t == "File blame"), "blame header shown: {texts:?}");
        assert!(texts.iter().any(|t| t.contains("a.txt · 2 lines")), "blame summary shown");
        assert!(texts.iter().any(|t| t.contains("second commit")), "blame commit summary shown");
        assert!(texts.iter().any(|t| t.contains("initial")), "blame initial summary shown");

        // Clicking the second blame row closes the pane and lands the caret on line 2.
        let (rx, ry) = rt.find("blame-row-1").expect("second blame row");
        rt.pointer_down(rx, ry);
        rt.pointer_up(rx, ry);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(!rt.state.show_history, "clicking blame row returns to editor");
        assert_eq!(rt.state.tabs[0].edit.line_of_byte(rt.state.tabs[0].edit.focus), 1);
        assert!(rt.state.status.as_ref().is_some_and(|(m, _)| m.contains("second commit")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn blame_and_history_scenes_render_headlessly() {
        let mut rt = runtime();
        rt.update(|s, _| scene_git_graph(s));
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.find("history-header").is_some());
        assert!(rt.find("history-row-0").is_some(), "first history row rendered");
        assert!(rt.find("history-search-input").is_some(), "history search field rendered");
        assert!(rt.find("history-graph-0").is_none(), "graph glyph rail removed from history rows");
        assert!(rt.find("git-pane-blame").is_some(), "blame tab button rendered");
        let texts: Vec<_> = rt.elements().iter().filter_map(|e| e.text.clone()).collect();
        assert!(texts.iter().any(|t| t.contains("Merge pull request")), "merge commit subject rendered");
        assert!(texts.iter().any(|t| t.contains("feat/review-notes")), "branch ref rendered");

        let mut rt = runtime();
        rt.update(|s, _| scene_blame(s));
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.git_pane_tab, app::GitPaneTab::Blame);
        assert!(rt.find("blame-body").is_some());
        assert!(rt.find("blame-row-0").is_some());
        assert!(rt.find("git-pane-history").is_some(), "history tab button rendered");
        let texts: Vec<_> = rt.elements().iter().filter_map(|e| e.text.clone()).collect();
        assert!(texts.iter().any(|t| t == "File blame"));
        assert!(texts.iter().any(|t| t.contains("README.md · 67 lines")));
        assert!(texts.iter().any(|t| t.contains("Add LSP hover cards")), "blame summary rendered");
        assert!(texts.iter().any(|t| t.contains("# Tinta")), "blame code preview rendered");
    }

    #[test]
    fn auto_save_debounces_after_typing_and_toggles_from_status_bar() {
        let dir = std::env::temp_dir().join(format!("tinta-autosave-ui-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), "one\n").unwrap();
        let mut app = App::load(dir.clone(), Some("a.txt".to_string()));
        app.auto_save = true;
        app.dark_override = Some(true);
        let mut rt = rune::Runtime::new(app, ui::view, (1180.0, 760.0), Env::new(true, 1.0));
        let step = 1.0 / 60.0;
        let pump = |rt: &mut rune::Runtime<App>, frames: usize| {
            for _ in 0..frames {
                rt.update(|s, tx| {
                    app::poll(s, step, tx);
                });
                rt.frame(step);
            }
        };
        rt.frame(0.0);
        pump(&mut rt, 2);
        let (ex, ey) = rt.find("editor").expect("editor element");
        rt.pointer_down(ex + 100.0, ey + 70.0);
        rt.pointer_up(ex + 100.0, ey + 70.0);
        pump(&mut rt, 2);
        rt.update(|s, _| {
            let len = s.tabs[0].edit.text.len();
            s.tabs[0].edit.set_caret(len);
        });
        rt.frame(step);
        rt.key(KeyEvent { key: Key::Text("X".into()), mods: Mods::default() });
        pump(&mut rt, 2);
        assert!(rt.state.tabs[0].dirty(), "typing marks the tab dirty");
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "one\n", "not saved immediately");

        // Half a second idle: still waiting for the one-second debounce.
        pump(&mut rt, 30);
        assert!(rt.state.tabs[0].dirty(), "auto save waits for an idle second");
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "one\n");

        // Typing again resets the idle timer.
        rt.key(KeyEvent { key: Key::Text("Y".into()), mods: Mods::default() });
        pump(&mut rt, 45);
        assert!(rt.state.tabs[0].dirty(), "second edit restarted the debounce window");
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "one\n");

        // Once the timer elapses the buffer is written and becomes clean.
        pump(&mut rt, 30);
        assert!(!rt.state.tabs[0].dirty(), "auto save clears the dirty marker");
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "one\nXY");
        assert!(rt.state.status.as_ref().is_some_and(|(m, _)| m.contains("Auto-saved 1 file")));

        // A modal prompt pauses auto-save so Don't Save/Cancel semantics stay intact.
        rt.key(KeyEvent { key: Key::Text("Z".into()), mods: Mods::default() });
        pump(&mut rt, 2);
        assert!(rt.state.tabs[0].dirty());
        rt.update(|s, tx| s.open_save_as_prompt(tx));
        pump(&mut rt, 70);
        assert!(rt.state.tabs[0].dirty(), "prompt pauses the idle save");
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "one\nXY");
        rt.update(|s, tx| s.cancel_prompt(tx));
        pump(&mut rt, 70);
        assert!(!rt.state.tabs[0].dirty(), "save resumes after the prompt closes");
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "one\nXYZ");

        // Status bar pill toggles the preference off.
        let (sx, sy) = rt.find("status-auto-save").expect("auto save status pill");
        rt.pointer_down(sx, sy);
        rt.pointer_up(sx, sy);
        pump(&mut rt, 2);
        assert!(!rt.state.auto_save, "status pill toggles auto save off");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn scm_ui_conflict_row_editor_bar_and_sidebar_buttons_resolve_conflicts() {
        let make_conflict = |tag: &str| {
            let dir = std::env::temp_dir().join(format!("tinta-conflict-ui-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let run = |args: &[&str]| {
                let out = test_git().arg("-C").arg(&dir).args(args).output().expect("git runs");
                assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
            };
            run(&["init", "-q", "-b", "main"]);
            run(&["config", "core.autocrlf", "false"]);
            run(&["config", "user.email", "t@example.com"]);
            run(&["config", "user.name", "T"]);
            std::fs::write(dir.join("a.txt"), "line 1\ncommon\nline 3\n").unwrap();
            run(&["add", "."]);
            run(&["commit", "-q", "-m", "base"]);
            let branch = String::from_utf8_lossy(
                &test_git().arg("-C").arg(&dir).args(["rev-parse", "--abbrev-ref", "HEAD"]).output().unwrap().stdout,
            )
            .trim()
            .to_string();
            run(&["checkout", "-q", "-b", "feature"]);
            std::fs::write(dir.join("a.txt"), "line 1\nTHEIRS\nline 3\n").unwrap();
            run(&["add", "."]);
            run(&["commit", "-q", "-m", "theirs"]);
            run(&["checkout", "-q", &branch]);
            std::fs::write(dir.join("a.txt"), "line 1\nOURS\nline 3\n").unwrap();
            run(&["add", "."]);
            run(&["commit", "-q", "-m", "ours"]);
            let out = test_git().arg("-C").arg(&dir).args(["merge", "--no-edit", "feature"]).output().unwrap();
            assert!(!out.status.success(), "merge conflicts");
            dir
        };

        // Editor conflict bar + sidebar conflict row.
        let dir = make_conflict("bar");
        let mut app = App::load(dir.clone(), Some("a.txt".to_string()));
        app.dark_override = Some(true);
        app.sidebar_open = true;
        app.sidebar_tab = app::SidebarTab::Changes;
        let mut rt = rune::Runtime::new(app, ui::view, (1180.0, 760.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.conflicts.len(), 1);
        assert!(rt.find("scm-row-conflict-a.txt").is_some(), "conflict row rendered");
        assert!(rt.find("conflict-ours-0").is_some());
        assert!(rt.find("conflict-theirs-0").is_some());
        assert!(rt.find("conflict-both-0").is_some());
        let texts: Vec<_> = rt.elements().iter().filter_map(|e| e.text.clone()).collect();
        assert!(texts.iter().any(|t| t.contains("MERGE CHANGES")), "conflict section header: {texts:?}");
        assert!(texts.iter().any(|t| t.contains("conflict")));
        let (cx, cy) = rt.find("scm-row-conflict-a.txt").expect("conflict row");
        rt.pointer_down(cx, cy);
        rt.pointer_up(cx, cy);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.active_tab().map(|t| t.rel.as_str()), Some("a.txt"));
        assert!(rt.find("conflict-bar").is_some(), "editor conflict bar rendered");
        let texts: Vec<_> = rt.elements().iter().filter_map(|e| e.text.clone()).collect();
        assert!(texts.iter().any(|t| t.contains("Merge conflict · 1 block")), "conflict block count: {texts:?}");
        let (tx, ty) = rt.find("conflict-bar-theirs").expect("Theirs button");
        rt.pointer_down(tx, ty);
        rt.pointer_up(tx, ty);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "line 1\nTHEIRS\nline 3\n");
        assert!(rt.state.conflicts.is_empty());
        assert!(rt.find("conflict-bar").is_none());
        assert!(rt.find("scm-row-conflict-a.txt").is_none());
        let _ = std::fs::remove_dir_all(&dir);

        // Sidebar Both button resolves without opening the file first.
        let dir = make_conflict("both");
        let mut app = App::load(dir.clone(), None);
        app.dark_override = Some(true);
        app.sidebar_open = true;
        app.sidebar_tab = app::SidebarTab::Changes;
        let mut rt = rune::Runtime::new(app, ui::view, (1180.0, 760.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        let (bx, by) = rt.find("conflict-both-0").expect("Both button");
        rt.pointer_down(bx, by);
        rt.pointer_up(bx, by);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(
            std::fs::read_to_string(dir.join("a.txt")).unwrap(),
            "line 1\nOURS\nTHEIRS\nline 3\n"
        );
        assert!(rt.state.conflicts.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn scm_ui_rebase_cherry_pick_banner_continue_and_abort() {
        let make_cherry_conflict = |tag: &str| {
            let dir = std::env::temp_dir().join(format!("tinta-ops-ui-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let run = |args: &[&str]| {
                let out = test_git().arg("-C").arg(&dir).args(args).output().expect("git runs");
                assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
            };
            run(&["init", "-q", "-b", "main"]);
            run(&["config", "core.autocrlf", "false"]);
            run(&["config", "user.email", "t@example.com"]);
            run(&["config", "user.name", "T"]);
            std::fs::write(dir.join("a.txt"), "base\n").unwrap();
            run(&["add", "."]);
            run(&["commit", "-q", "-m", "base"]);
            let base_branch = String::from_utf8_lossy(
                &test_git().arg("-C").arg(&dir).args(["rev-parse", "--abbrev-ref", "HEAD"]).output().unwrap().stdout,
            )
            .trim()
            .to_string();
            run(&["checkout", "-q", "-b", "side"]);
            std::fs::write(dir.join("a.txt"), "side\n").unwrap();
            run(&["add", "."]);
            run(&["commit", "-q", "-m", "side change"]);
            let side = String::from_utf8_lossy(
                &test_git().arg("-C").arg(&dir).args(["rev-parse", "HEAD"]).output().unwrap().stdout,
            )
            .trim()
            .to_string();
            run(&["checkout", "-q", &base_branch]);
            std::fs::write(dir.join("a.txt"), "main\n").unwrap();
            run(&["add", "."]);
            run(&["commit", "-q", "-m", "main change"]);
            let out = test_git().arg("-C").arg(&dir).args(["cherry-pick", &side]).output().unwrap();
            assert!(!out.status.success(), "cherry-pick conflicts");
            dir
        };

        // Cherry-pick banner: Continue disabled until conflicts are resolved, then finishes.
        let dir = make_cherry_conflict("continue");
        let mut app = App::load(dir.clone(), Some("a.txt".to_string()));
        app.dark_override = Some(true);
        app.sidebar_open = true;
        app.sidebar_tab = app::SidebarTab::Changes;
        let mut rt = rune::Runtime::new(app, ui::view, (1180.0, 760.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.find("git-operation").is_some(), "operation banner rendered");
        assert!(rt.find("git-continue").is_some() && rt.find("git-abort").is_some());
        let texts: Vec<_> = rt.elements().iter().filter_map(|e| e.text.clone()).collect();
        assert!(texts.iter().any(|t| t == "Cherry-pick"), "banner title: {texts:?}");
        // Clicking Continue while conflicts remain is rejected without aborting the operation.
        rt.update(|s, _| {
            s.continue_git_operation();
        });
        assert_eq!(rt.state.git_operation, app::GitOperation::CherryPick);
        let (rx, ry) = rt.find("conflict-theirs-0").expect("conflict resolution button");
        rt.pointer_down(rx, ry);
        rt.pointer_up(rx, ry);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.conflicts.is_empty());
        assert_eq!(rt.state.git_operation, app::GitOperation::CherryPick);
        let (cx, cy) = rt.find("git-continue").expect("Continue button");
        rt.pointer_down(cx, cy);
        rt.pointer_up(cx, cy);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.git_operation, app::GitOperation::None);
        assert!(rt.find("git-operation").is_none());
        let log = test_git()
            .arg("-C")
            .arg(&dir)
            .args(["log", "-1", "--format=%s"])
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&log.stdout).trim(), "side change");
        assert!(rt.state.status.as_ref().is_some_and(|(m, _)| m.contains("Cherry-pick continued")));
        let _ = std::fs::remove_dir_all(&dir);

        // Abort button cancels the operation and leaves HEAD/worktree intact.
        let dir = make_cherry_conflict("abort");
        let before = test_git()
            .arg("-C")
            .arg(&dir)
            .args(["rev-parse", "HEAD"])
            .output()
            .unwrap();
        let before = String::from_utf8_lossy(&before.stdout).trim().to_string();
        let mut app = App::load(dir.clone(), Some("a.txt".to_string()));
        app.dark_override = Some(true);
        app.sidebar_open = true;
        app.sidebar_tab = app::SidebarTab::Changes;
        let mut rt = rune::Runtime::new(app, ui::view, (1180.0, 760.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        let (ax, ay) = rt.find("git-abort").expect("Abort button");
        rt.pointer_down(ax, ay);
        rt.pointer_up(ax, ay);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.git_operation, app::GitOperation::None);
        assert!(rt.state.conflicts.is_empty());
        assert!(rt.find("git-operation").is_none());
        let after = test_git()
            .arg("-C")
            .arg(&dir)
            .args(["rev-parse", "HEAD"])
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&after.stdout).trim(), before);
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "main\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn scm_ui_rebase_skip_confirm_and_edit_todo() {
        let dir = std::env::temp_dir().join(format!("tinta-ops-ui-skip-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let run = |args: &[&str]| {
            let out = test_git().arg("-C").arg(&dir).args(args).output().expect("git runs");
            assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        };
        run(&["init", "-q", "-b", "main"]);
        run(&["config", "core.autocrlf", "false"]);
        run(&["config", "user.email", "t@example.com"]);
        run(&["config", "user.name", "T"]);
        std::fs::write(dir.join("a.txt"), "base\n").unwrap();
        std::fs::write(dir.join("b.txt"), "base\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-q", "-m", "base"]);
        let base_branch = String::from_utf8_lossy(
            &test_git().arg("-C").arg(&dir).args(["rev-parse", "--abbrev-ref", "HEAD"]).output().unwrap().stdout,
        )
        .trim()
        .to_string();
        run(&["checkout", "-q", "-b", "feature"]);
        std::fs::write(dir.join("a.txt"), "feature-a\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-q", "-m", "feat a"]);
        std::fs::write(dir.join("b.txt"), "feature-b\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-q", "-m", "feat b"]);
        run(&["checkout", "-q", &base_branch]);
        std::fs::write(dir.join("a.txt"), "main-a\n").unwrap();
        std::fs::write(dir.join("b.txt"), "main-b\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-q", "-m", "main change"]);
        run(&["checkout", "-q", "feature"]);
        let out = test_git().arg("-C").arg(&dir).args(["rebase", "main"]).output().unwrap();
        assert!(!out.status.success(), "rebase conflicts");

        let mut app = App::load(dir.clone(), Some("a.txt".to_string()));
        app.dark_override = Some(true);
        app.sidebar_open = true;
        app.sidebar_tab = app::SidebarTab::Changes;
        let mut rt = rune::Runtime::new(app, ui::view, (1180.0, 760.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.find("git-operation").is_some());
        assert!(rt.find("git-continue").is_some() && rt.find("git-abort").is_some());
        assert!(rt.find("git-skip").is_some(), "Skip button rendered for rebase");
        assert!(rt.find("git-edit-todo").is_some(), "Edit Todo button rendered");

        // Edit Todo opens the todo file in the editor.
        let (ex, ey) = rt.find("git-edit-todo").expect("Edit Todo button");
        rt.pointer_down(ex, ey);
        rt.pointer_up(ex, ey);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        let todo_rel = rt.state.rebase_todo.clone().expect("todo path");
        assert_eq!(rt.state.tabs.get(rt.state.active).map(|t| t.rel.as_str()), Some(todo_rel.as_str()));
        assert!(rt.find("editor").is_some());
        let texts: Vec<_> = rt.elements().iter().filter_map(|e| e.text.clone()).collect();
        assert!(texts.iter().any(|t| t.contains("pick ")), "todo content rendered: {texts:?}");

        // Skip asks for confirmation; Cancel leaves the operation untouched.
        let (sx, sy) = rt.find("git-skip").expect("Skip button");
        rt.pointer_down(sx, sy);
        rt.pointer_up(sx, sy);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(matches!(rt.state.prompt.as_ref().map(|p| &p.kind), Some(app::PromptKind::SkipOperation)));
        assert!(rt.find("prompt-card").is_some());
        let (kx, ky) = rt.find("prompt-cancel").expect("Cancel button");
        rt.pointer_down(kx, ky);
        rt.pointer_up(kx, ky);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.prompt.is_none());
        assert_eq!(rt.state.git_operation, app::GitOperation::Rebase);
        assert_eq!(rt.state.conflicts.len(), 1);

        // Confirming Skip stops at the next conflict and refreshes the banner/conflict list.
        let (sx, sy) = rt.find("git-skip").expect("Skip button");
        rt.pointer_down(sx, sy);
        rt.pointer_up(sx, sy);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        let (cx, cy) = rt.find("prompt-confirm").expect("Skip confirm button");
        rt.pointer_down(cx, cy);
        rt.pointer_up(cx, cy);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.prompt.is_none(), "confirmation closes");
        assert_eq!(rt.state.git_operation, app::GitOperation::Rebase);
        assert_eq!(rt.state.conflicts.len(), 1);
        assert_eq!(rt.state.conflicts[0].rel, "b.txt");
        assert!(rt.find("git-skip").is_some());
        assert!(rt.state.status.as_ref().is_some_and(|(m, _)| m.contains("Skip stopped with 1 conflict")));

        // Skipping again finishes the rebase, closes the todo tab, and hides the banner.
        let (sx, sy) = rt.find("git-skip").expect("Skip button");
        rt.pointer_down(sx, sy);
        rt.pointer_up(sx, sy);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        let (cx, cy) = rt.find("prompt-confirm").expect("Skip confirm button");
        rt.pointer_down(cx, cy);
        rt.pointer_up(cx, cy);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.git_operation, app::GitOperation::None);
        assert!(rt.state.conflicts.is_empty());
        assert!(rt.find("git-operation").is_none(), "banner disappears after finishing");
        assert!(!rt.state.tabs.iter().any(|t| t.rel == todo_rel), "todo tab closed");
        assert!(rt.state.status.as_ref().is_some_and(|(m, _)| m.contains("Skipped rebase commit")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn scm_ui_push_options_prompt_validates_and_applies() {
        let dir = std::env::temp_dir().join(format!("tinta-ui-pushopts-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let run = |args: &[&str]| {
            let out = test_git().arg("-C").arg(&dir).args(args).output().expect("git runs");
            assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        };
        run(&["init", "-q", "-b", "main"]);
        run(&["config", "core.autocrlf", "false"]);
        run(&["config", "user.email", "t@example.com"]);
        run(&["config", "user.name", "T"]);
        std::fs::write(dir.join("a.txt"), "one\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-q", "-m", "one"]);
        let mut app = App::load(dir.clone(), Some("a.txt".to_string()));
        app.dark_override = Some(true);
        let mut rt = rune::Runtime::new(app, ui::view, (1180.0, 760.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        rt.update(|s, tx| s.open_push_options_prompt(tx));
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.find("prompt-card").is_some());
        assert!(rt.find("prompt-input").is_some());
        let texts: Vec<_> = rt.elements().iter().filter_map(|e| e.text.clone()).collect();
        assert!(texts.iter().any(|t| t == "Push with options"), "prompt title: {texts:?}");
        assert!(texts.iter().any(|t| t.contains("Space-separated")), "prompt hint shown");

        // Invalid leading -o stays in the prompt with an inline error.
        rt.update(|s, _| {
            s.prompt.as_mut().expect("prompt open").input.replace_text("-o ci.skip");
        });
        rt.frame(1.0 / 60.0);
        let (bx, by) = rt.find("prompt-submit").expect("Push button");
        rt.pointer_down(bx, by);
        rt.pointer_up(bx, by);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.prompt.is_some(), "invalid options keep the prompt open");
        assert!(rt.state.prompt.as_ref().and_then(|p| p.error.as_deref()).is_some_and(|e| e.contains("without -o")));
        let texts: Vec<_> = rt.elements().iter().filter_map(|e| e.text.clone()).collect();
        assert!(texts.iter().any(|t| t.contains("without -o")), "inline error rendered: {texts:?}");

        // Valid options are saved and the push is attempted.
        rt.update(|s, _| {
            s.prompt.as_mut().expect("prompt open").input.replace_text("ci.skip merge_request.target=main");
        });
        rt.frame(1.0 / 60.0);
        let (bx, by) = rt.find("prompt-submit").expect("Push button");
        rt.pointer_down(bx, by);
        rt.pointer_up(bx, by);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.prompt.is_none(), "valid options close the prompt");
        assert_eq!(rt.state.push_options, "ci.skip merge_request.target=main");
        assert!(
            rt.state.status.as_ref().is_some_and(|(m, _)| m.contains("Push failed")),
            "missing remote surfaces in status: {:?}",
            rt.state.status
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rebase_todo_and_push_options_scenes_render_headlessly() {
        let mut rt = runtime();
        rt.update(|s, _| scene_rebase_todo(s));
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.find("git-edit-todo").is_some(), "Edit Todo action rendered");
        assert!(rt.find("git-skip").is_some(), "Skip action rendered");
        assert!(rt.state.tabs.get(rt.state.active).map(|t| t.rel.as_str()) == Some(".git/rebase-merge/git-rebase-todo"));
        let texts: Vec<_> = rt.elements().iter().filter_map(|e| e.text.clone()).collect();
        assert!(texts.iter().any(|t| t.contains("pick ")), "todo content rendered");

        let mut rt = runtime();
        rt.update(|s, _| scene_push_options(s));
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.find("prompt-card").is_some());
        let texts: Vec<_> = rt.elements().iter().filter_map(|e| e.text.clone()).collect();
        assert!(texts.iter().any(|t| t == "Push with options"));
        assert!(texts.iter().any(|t| t.contains("ci.skip merge_request.create")), "saved options prefilled: {texts:?}");
    }

    #[test]
    fn workspace_search_debounces_and_delivers_results_in_background() {
        let mut rt = runtime();
        rt.update(|s, tx| {
            s.sidebar_tab = app::SidebarTab::Search;
            s.search_query = TextEdit::new("Mermaid");
            s.search_query_changed(tx);
        });
        assert!(rt.state.search_pending, "typing arms the debounce");
        assert!(rt.state.search_hits.is_empty(), "old/empty hits are cleared immediately");
        rt.frame(0.10);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let mut frames = 0;
        while rt.state.search_pending && std::time::Instant::now() < deadline && frames < 400 {
            std::thread::sleep(std::time::Duration::from_millis(2));
            rt.frame(1.0 / 60.0);
            frames += 1;
        }
        assert!(!rt.state.search_pending, "background worker finishes");
        assert!(rt.state.search_hits.len() >= 2, "demo README matches Mermaid: {}", rt.state.search_hits.len());
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.find("search-hit-0").is_some(), "results render after delivery");

        // Invalid regex fails before spawning and reports immediately.
        rt.update(|s, tx| {
            s.search_regex = true;
            s.search_query = TextEdit::new("(");
            s.search_query_changed(tx);
        });
        assert!(!rt.state.search_pending);
        assert!(rt.state.search_error.is_some());
        assert!(rt.state.search_hits.is_empty());
    }

    #[test]
    fn workspace_search_filters_and_keyboard_navigation_ui() {
        let dir = std::env::temp_dir().join(format!("tinta-search-ui-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), "needle one\n").unwrap();
        std::fs::write(dir.join("b.txt"), "needle two\n").unwrap();
        let mut app = App::load(dir.clone(), Some("a.txt".to_string()));
        app.dark_override = Some(true);
        app.search_query = rune::TextEdit::new("needle");
        app.run_search();
        assert_eq!(app.search_hits.len(), 2);
        let second_rel = app.search_hits[1].rel.clone();
        let mut rt = rune::Runtime::new(app, ui::view, (1180.0, 760.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.update(|s, tx| s.focus_search(tx));
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.find("search-include").is_some() && rt.find("search-exclude").is_some());
        assert!(rt.find("search-hit-0").is_some() && rt.find("search-hit-1").is_some());
        rt.key(KeyEvent { key: Key::Down, mods: Mods::default() });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.search_selected, 1, "Down selects next result");
        rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.active_tab().map(|t| t.rel.as_str()), Some(second_rel.as_str()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn workspace_search_progress_and_cancel_ui() {
        let mut rt = runtime();
        rt.update(|s, _| scene_search_progress(s));
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.find("search-progress").is_some(), "live progress row rendered");
        assert!(rt.find("search-replace").is_some(), "replace input rendered");
        let texts: Vec<_> = rt.elements().iter().filter_map(|e| e.text.clone()).collect();
        assert!(texts.iter().any(|t| t == "Replace All"), "Replace All button rendered: {texts:?}");
        assert!(rt.find("search-cancel").is_some(), "Cancel button rendered");
        let texts: Vec<_> = rt.elements().iter().filter_map(|e| e.text.clone()).collect();
        assert!(
            texts.iter().any(|t| t.contains("Scanning 17/42 files")),
            "live scan count shown: {texts:?}"
        );
        let (cx, cy) = rt.find("search-cancel").expect("Cancel button");
        rt.pointer_down(cx, cy);
        rt.pointer_up(cx, cy);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(!rt.state.search_pending, "Cancel stops the pending search");
        assert!(rt.state.search_cancelled);
        assert!(rt.state.status.as_ref().is_some_and(|(m, _)| m.contains("Search cancelled")));
        assert!(!rt.state.search_hits.is_empty(), "partial hits remain after cancel");
        let texts: Vec<_> = rt.elements().iter().filter_map(|e| e.text.clone()).collect();
        assert!(
            texts.iter().any(|t| t.contains("Search cancelled · 17/42 files")),
            "cancelled progress remains visible: {texts:?}"
        );
        assert!(rt.find("search-cancel").is_none(), "Cancel button hides once cancelled");

        // Escape inside the query input cancels a running search too.
        let mut rt = runtime();
        rt.update(|s, _| scene_search_progress(s));
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        let (ix, iy) = rt.find("search-input").expect("search input");
        rt.pointer_down(ix, iy);
        rt.pointer_up(ix, iy);
        rt.frame(1.0 / 60.0);
        rt.key(KeyEvent { key: Key::Escape, mods: Mods::NONE });
        rt.frame(1.0 / 60.0);
        assert!(rt.state.search_cancelled, "Esc cancels the search from its input");
        assert!(!rt.state.search_pending);
    }

    #[test]
    fn workspace_search_limit_banner_explains_truncation() {
        let mut rt = runtime();
        rt.update(|s, _| {
            scene_search(s);
            s.search_truncated = true;
            s.search_files_truncated = true;
        });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.find("search-truncated").is_some(), "truncation banner rendered");
        let texts: Vec<_> = rt.elements().iter().filter_map(|e| e.text.clone()).collect();
        assert!(texts.iter().any(|t| t.contains("Showing the first 200 matches.")), "hit cap explained: {texts:?}");
        assert!(texts.iter().any(|t| t.contains("Only the first 3000 matching files were scanned.")));
        assert!(texts.iter().any(|t| t.contains("Narrow include/exclude filters to see more.")));
        rt.update(|s, _| {
            s.search_truncated = false;
            s.search_files_truncated = false;
        });
        rt.frame(1.0 / 60.0);
        assert!(rt.find("search-truncated").is_none(), "banner hides without truncation");
    }

    #[test]
    fn workspace_search_finds_unsaved_text_and_respects_options() {
        let dir = std::env::temp_dir().join(format!("tinta-searchbuf-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), "alpha beta\n").unwrap();
        let mut app = App::load(dir.clone(), Some("a.txt".to_string()));
        app.tabs[0].edit.replace_text("unsaved needle\n".to_string());
        app.search_query = rune::TextEdit::new("needle");
        app.run_search();
        assert_eq!(app.search_hits.len(), 1, "dirty open buffer is searched instead of stale disk");
        app.tabs[0].edit.replace_text("Needle needle\n".to_string());
        app.search_match_case = true;
        app.run_search();
        assert_eq!(app.search_hits.len(), 1, "match case filters");
        assert_eq!(&app.tabs[0].edit.text[app.search_hits[0].start..app.search_hits[0].end], "needle");
        app.search_match_case = false;
        app.search_regex = true;
        app.search_query = TextEdit::new(r"N\w+");
        app.run_search();
        assert_eq!(app.search_hits.len(), 1);
        assert_eq!(&app.tabs[0].edit.text[app.search_hits[0].start..app.search_hits[0].end], "Needle");
        app.search_query = TextEdit::new("(");
        app.run_search();
        assert!(app.search_error.is_some());
        assert!(app.search_hits.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn binary_only_change_does_not_render_clean_state() {
        let dir = std::env::temp_dir().join(format!("tinta-bin-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let run = |args: &[&str]| {
            let out = test_git().arg("-C").arg(&dir).args(args).output().expect("git runs");
            assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        };
        run(&["init", "-q", "-b", "main"]);
        run(&["config", "core.autocrlf", "false"]);
        run(&["config", "user.email", "t@example.com"]);
        run(&["config", "user.name", "T"]);
        std::fs::write(dir.join("img.bin"), [0u8, 1, 2, 3]).unwrap();
        run(&["add", "."]);
        run(&["commit", "-q", "-m", "init"]);
        std::fs::write(dir.join("img.bin"), [0u8, 9, 9, 9]).unwrap();
        let mut app = App::load(dir.clone(), None);
        app.show_changes_view();
        assert_eq!(app.change_count(), 1);
        assert!(app.diff.files().is_empty(), "binary files have no text diff");
        app.dark_override = Some(true);
        let mut rt = rune::Runtime::new(app, ui::view, (1180.0, 760.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        let texts: Vec<_> = rt.elements().iter().filter_map(|e| e.text.clone()).collect();
        assert!(texts.iter().any(|t| t.contains("img.bin")), "binary file listed: {texts:?}");
        assert!(!texts.iter().any(|t| t.contains("Working tree clean")), "not reported clean: {texts:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn palette_keeps_selection_visible_beyond_first_twelve_rows() {
        let mut rt = runtime();
        rt.key(KeyEvent { key: Key::Function(1), mods: Mods::default() });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.palette.as_ref().map(|p| p.kind), Some(PaletteKind::Commands));
        rt.update(|s, _| {
            let p = s.palette.as_mut().unwrap();
            p.query.replace_text("");
            p.sel = 16;
        });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.find("palette-row-16").is_some(), "selected command beyond row 12 is rendered");
        assert!(rt.find("palette-row-0").is_none(), "window scrolls off the top rows");
        let _ = rt;
    }

    #[test]
    fn cmd_t_indexes_workspace_symbols_and_jumps_to_a_match() {
        let mut rt = runtime();
        rt.key(KeyEvent { key: Key::Command('t'), mods: Mods::CMD });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(
            rt.state.palette.as_ref().map(|p| p.kind),
            Some(PaletteKind::WorkspaceSymbols),
            "Cmd+T opens the workspace symbol palette"
        );
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let mut frames = 0;
        while rt.state.workspace_symbols_pending && std::time::Instant::now() < deadline && frames < 400 {
            std::thread::sleep(std::time::Duration::from_millis(2));
            rt.frame(1.0 / 60.0);
            frames += 1;
        }
        assert!(!rt.state.workspace_symbols_pending, "background workspace symbol index finishes");
        assert!(!rt.state.workspace_symbols.is_empty(), "demo open buffers contribute symbols");
        assert!(rt.find("palette-row-0").is_some(), "indexed rows render");
        let texts: Vec<_> = rt.elements().iter().filter_map(|e| e.text.clone()).collect();
        assert!(
            texts.iter().any(|t| t.contains("scripts/demo.py:") || t.contains("src/main.rs:") || t.contains("README.md:")),
            "symbol row meta carries path and line: {texts:?}"
        );
        rt.update(|s, _| {
            s.palette.as_mut().unwrap().query.replace_text("pending");
        });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        let rows = app::palette_rows(&rt.state);
        assert!(
            rows.iter().any(|r| matches!(
                r,
                app::PaletteRow::WorkspaceSymbol { rel, symbol }
                    if rel == "scripts/demo.py" && symbol.name == "pending"
            )),
            "query filters workspace symbols: {rows:?}"
        );
        rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.palette.is_none(), "Enter closes the workspace symbol palette");
        assert_eq!(rt.state.active_tab().map(|t| t.rel.as_str()), Some("scripts/demo.py"));
        assert_eq!(rt.state.active_tab().unwrap().edit.selected(), "pending");
    }

    #[test]
    fn completion_popup_filters_accepts_escapes_and_undoes_from_editor() {
        let dir = std::env::temp_dir().join(format!("tinta-completion-ui-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let src = "def calculate_total(items):\n    return sum(items)\n\ndef calculate_tax(items):\n    return 0\n\ndef main():\n    calc\n";
        std::fs::write(dir.join("complete.py"), src).unwrap();
        let mut app = App::load(dir.clone(), Some("complete.py".to_string()));
        app.dark_override = Some(true);
        let mut rt = rune::Runtime::new(app, ui::view, (1180.0, 760.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        let (ex, ey) = rt.find("editor").expect("editor element");
        rt.pointer_down(ex + 110.0, ey + 70.0);
        rt.pointer_up(ex + 110.0, ey + 70.0);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        let caret = rt.state.tabs[0].edit.text.find("    calc\n").unwrap() + "    calc".len();
        rt.update(|s, _| s.tabs[0].edit.set_caret(caret));
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);

        let ctrl_space = KeyEvent { key: Key::Text(" ".into()), mods: Mods::CTRL };
        rt.key(ctrl_space.clone());
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        let state = rt.state.completion.as_ref().expect("Ctrl+Space opens completion");
        assert_eq!(state.prefix, "calc");
        let labels: Vec<_> = state.items.iter().map(|i| i.label.clone()).collect();
        assert!(
            labels.contains(&"calculate_total".to_string()) && labels.contains(&"calculate_tax".to_string()),
            "symbol candidates filtered by prefix: {labels:?}"
        );
        assert!(rt.state.tabs[0].edit.text.contains("    calc\n"), "trigger key inserted no space");
        assert!(rt.find("completion-popup").is_some(), "completion popup rendered as a layer");
        assert!(rt.find("completion-row-0").is_some(), "first completion row rendered");

        // Escape dismisses without editing.
        rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.completion.is_none(), "Escape dismisses completion");
        assert!(rt.find("completion-popup").is_none());

        // Reopen, keep typing to filter live, move selection, and accept with Enter.
        rt.key(ctrl_space);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.completion.is_some());
        rt.key(KeyEvent { key: Key::Text("u".into()), mods: Mods::default() });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        let state = rt.state.completion.as_ref().expect("popup stays open while typing");
        assert_eq!(state.prefix, "calcu", "typed character updates the filtering prefix");
        assert!(rt.state.tabs[0].edit.text.contains("    calcu\n"), "typed character reached the editor");
        assert!(state.items.len() >= 2, "both calculate_* symbols still match");
        let picked = state.items[1].label.clone();
        rt.key(KeyEvent { key: Key::Down, mods: Mods::default() });
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.completion.as_ref().map(|c| c.selected), Some(1));
        rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.completion.is_none(), "Enter accepts and closes");
        let text = rt.state.tabs[0].edit.text.clone();
        assert!(text.contains(&format!("    {picked}\n")), "accepted label replaces typed prefix: {text:?}");
        assert!(text.contains("def calculate_total(items):"), "unrelated symbol untouched");

        // One undo restores the typed prefix.
        rt.key(KeyEvent { key: Key::Command('z'), mods: Mods::CMD });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.tabs[0].edit.text.contains("    calcu\n"), "completion accept is one undo step");

        // Pointer selection also works without stealing editor focus.
        let after = rt.state.tabs[0].edit.text.find("    calcu\n").unwrap() + "    calcu".len();
        rt.update(|s, _| s.tabs[0].edit.set_caret(after));
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        rt.key(KeyEvent { key: Key::Text(" ".into()), mods: Mods::CTRL });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        let clicked_label = rt.state.completion.as_ref().expect("reopened popup").items[0].label.clone();
        let (cx, cy) = rt.find("completion-row-0").expect("clickable completion row");
        rt.pointer_down(cx, cy);
        rt.pointer_up(cx, cy);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.completion.is_none(), "clicking a row accepts and closes");
        assert!(
            rt.state.tabs[0].edit.text.contains(&format!("    {clicked_label}\n")),
            "clicked completion inserted: {}",
            rt.state.tabs[0].edit.text
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn clear_buttons_clear_recommended_fields_and_keep_focus() {
        use crate::app::{FindState, SidebarTab};
        let dir = std::env::temp_dir().join(format!("tinta-clear-fields-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("alpha.txt"), "alpha beta\nalpha\n").unwrap();
        std::fs::write(dir.join("beta.txt"), "beta\n").unwrap();
        let mut app = App::load(dir.clone(), Some("alpha.txt".to_string()));
        app.dark_override = Some(true);
        app.filter = TextEdit::new("alp");
        app.apply_tree_filter();
        app.search_query = TextEdit::new("alpha");
        app.search_replace = TextEdit::new("beta");
        app.search_include = TextEdit::new("src/");
        app.search_exclude = TextEdit::new("vendor/");
        app.find = Some(FindState::new(
            TextEdit::new("alpha"),
            Some(TextEdit::new("omega")),
            true,
        ));
        let mut rt = rune::Runtime::new(app, ui::view, (1180.0, 760.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        let click_clear = |rt: &mut rune::Runtime<App>, label: &str| {
            let el = rt
                .elements()
                .into_iter()
                .find(|e| e.role == "button" && e.label.as_deref() == Some(label))
                .unwrap_or_else(|| panic!("missing clear button {label}"));
            assert!(el.rect[2] > 0.0 && el.rect[3] > 0.0, "clear button {label} has a box");
            let (x, y) = (el.rect[0] + el.rect[2] * 0.5, el.rect[1] + el.rect[3] * 0.5);
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
            rt.frame(1.0 / 60.0);
            rt.frame(1.0 / 60.0);
        };
        // Files filter.
        click_clear(&mut rt, "Clear file filter");
        assert!(rt.state.filter.text.is_empty(), "files filter cleared");
        assert!(rt.state.tree.get("beta.txt").is_some(), "tree filter reset to full tree");
        let is_focused = |rt: &rune::Runtime<App>, field: &str| {
            rt.elements().iter().any(|e| e.focused && !e.exiting && e.path.contains(field))
        };
        assert!(is_focused(&rt, "files-filter"), "files filter keeps focus after clear");
        assert!(
            rt.elements().iter().all(|e| e.exiting || e.label.as_deref() != Some("Clear file filter")),
            "files filter clear button hides when empty"
        );

        // Find query and replace: query clear updates matches, replace clear keeps query.
        click_clear(&mut rt, "Clear find query");
        let find = rt.state.find.as_ref().expect("find bar stays open");
        assert!(find.query.text.is_empty(), "find query cleared");
        assert!(find.matches.is_empty(), "find matches cleared");
        assert_eq!(find.replace.text, "omega", "find replace untouched by query clear");
        assert!(is_focused(&rt, "find-input"), "find query keeps focus after clear");
        click_clear(&mut rt, "Clear replace field");
        let find = rt.state.find.as_ref().expect("find bar stays open");
        assert!(find.replace.text.is_empty(), "find replace cleared");
        assert!(is_focused(&rt, "replace-input"), "find replace keeps focus after clear");
        assert!(rt.elements().iter().any(|e| e.rect[2] > 0.0 && e.path.contains("find-input")), "find bar remains visible");

        // Workspace search query and filters.
        rt.update(|s, _| s.sidebar_tab = SidebarTab::Search);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        click_clear(&mut rt, "Clear workspace search");
        assert!(rt.state.search_query.text.is_empty(), "workspace search cleared");
        assert!(is_focused(&rt, "search-input"), "workspace search keeps focus after clear");
        rt.update(|s, _| {
            s.search_replace = TextEdit::new("beta");
            s.search_include = TextEdit::new("src/");
            s.search_exclude = TextEdit::new("vendor/");
        });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        click_clear(&mut rt, "Clear include filter");
        assert!(rt.state.search_include.text.is_empty(), "include filter cleared");
        assert_eq!(rt.state.search_exclude.text, "vendor/", "exclude filter untouched");
        assert!(is_focused(&rt, "search-include"), "include filter keeps focus after clear");
        click_clear(&mut rt, "Clear exclude filter");
        assert!(rt.state.search_exclude.text.is_empty(), "exclude filter cleared");
        assert_eq!(rt.state.search_replace.text, "beta", "workspace replace untouched");
        assert!(is_focused(&rt, "search-exclude"), "exclude filter keeps focus after clear");
        click_clear(&mut rt, "Clear workspace replacement");
        assert!(rt.state.search_replace.text.is_empty(), "workspace replacement cleared");
        assert!(is_focused(&rt, "search-replace"), "workspace replace keeps focus after clear");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn long_sidebar_and_status_content_stays_inside_panels() {
        use crate::app::{ChangedEntry, GroupId, SidebarTab};
        use crate::lsp::{Diagnostic, Position, Range, Severity};
        let assert_inside = |rt: &rune::Runtime<App>, key: &str, what: &str| {
            let elements = rt.elements();
            let container = elements
                .iter()
                .find(|e| !e.exiting && e.key.as_deref() == Some(key) && e.rect[2] > 0.0)
                .unwrap_or_else(|| panic!("{what}: missing {key}"));
            let bounds = container.rect;
            let prefix = format!("{}/", container.path.trim_end_matches('/'));
            for el in &elements {
                if el.exiting || el.rect[2] <= 0.0 || el.rect[3] <= 0.0 || !el.path.starts_with(&prefix) {
                    continue;
                }
                let r = el.rect;
                assert!(
                    r[0] >= bounds[0] - 0.75
                        && r[1] >= bounds[1] - 0.75
                        && r[0] + r[2] <= bounds[0] + bounds[2] + 0.75
                        && r[1] + r[3] <= bounds[1] + bounds[3] + 0.75,
                    "{what}: {} overflows {key} {:?} > {bounds:?} ({:?})",
                    el.path,
                    r,
                    el.text
                );
            }
        };
        let mut rt = build_app(true).headless_runtime((900.0, 560.0), Env::new(false, 1.0));
        rt.update(|s, _| {
            s.sidebar_open = true;
            s.sidebar_tab = SidebarTab::Files;
            s.project_name = "an-extremely-long-workspace-project-name-that-would-otherwise-push-the-top-bar-controls-out-of-the-window".into();
            s.branch = "feature/very-long-branch-name-that-used-to-push-toolbar-buttons".into();
            s.is_git = true;
            s.status = Some((
                "A very long status message that must truncate instead of pushing status items out of the window. ".repeat(3),
                std::time::Instant::now(),
            ));
            if let Some(tab) = s.tabs.first_mut() {
                let len = tab.edit.text.len();
                tab.edit.set_selection(0, len.min(1000));
            }
        });
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert_inside(&rt, "sidebar", "files footer (long status + actions)");
        assert_inside(&rt, "status-bar", "long status message");
        let elements = rt.elements();
        let brand = elements
            .iter()
            .find(|e| e.key.as_deref() == Some("brand"))
            .expect("brand element");
        assert!(brand.rect[2] <= 220.0 && brand.rect[2] > 0.0, "long project name is bounded: {:?}", brand.rect);
        let top = elements
            .iter()
            .find(|e| e.key.as_deref() == Some("top"))
            .expect("top bar element");
        for el in &elements {
            if el.exiting || el.rect[2] <= 0.0 || el.rect[3] <= 0.0 {
                continue;
            }
            if el.path.contains("/top/") && !el.path.contains("/tabs") {
                let r = el.rect;
                let b = top.rect;
                assert!(
                    r[0] >= b[0] - 0.75 && r[0] + r[2] <= b[0] + b[2] + 0.75,
                    "top-bar child {} overflows with a long project name: {:?} > {:?}",
                    el.path,
                    r,
                    b
                );
            }
        }
        assert!(
            elements.iter().any(|e| e.key.as_deref() == Some("refresh-all") && e.rect[2] >= 20.0 && e.rect[3] >= 20.0),
            "refresh button remains visible in the files footer"
        );
        assert!(
            elements.iter().any(|e| e.key.as_deref() == Some("files-footer-status")
                && e.text.as_deref().is_some_and(|t| t.contains("files"))),
            "file count stays visible on its own footer row"
        );

        rt.update(|s, _| {
            s.sidebar_tab = SidebarTab::Changes;
            s.staged = vec![ChangedEntry {
                rel: "nested/very/long/directory/path/with/an/extremely_long_filename_that_should_truncate.rs".into(),
                status: 'M',
                added: 12345,
                deleted: 6789,
                binary: false,
            }];
            s.unstaged = vec![ChangedEntry {
                rel: "another/very/long/path/file_with_a_long_name.ts".into(),
                status: 'U',
                added: 1,
                deleted: 0,
                binary: false,
            }];
        });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert_inside(&rt, "sidebar", "long SCM names and branch");
        let elements = rt.elements();
        for key in ["scm-branch", "scm-fetch", "scm-pull", "scm-push", "scm-history"] {
            assert!(
                elements.iter().any(|e| e.key.as_deref() == Some(key) && e.rect[2] > 0.0 && e.rect[3] > 0.0),
                "SCM toolbar {key} stays visible with a long branch name"
            );
        }

        rt.update(|s, _| {
            s.sidebar_tab = SidebarTab::Problems;
            s.diagnostics.insert(
                "nested/very/long/path/and_filename_with_a_long_component.rs".into(),
                vec![Diagnostic {
                    range: Range { start: Position { line: 0, character: 0 }, end: Position { line: 0, character: 1 } },
                    severity: Severity::Error,
                    message: "a very long diagnostic message that should truncate rather than push its line number outside the sidebar".into(),
                    source: "rustc".into(),
                    code: Some("E0308".into()),
                }],
            );
            let _ = GroupId::Left;
        });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert_inside(&rt, "sidebar", "long problem path and message");

        rt.update(|s, _| {
            s.sidebar_tab = SidebarTab::Search;
            s.search_ran = true;
            s.search_error = Some("a very long invalid regular expression explanation that must not overflow the search panel when displayed as the summary".into());
        });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert_inside(&rt, "sidebar", "long search error summary");
        assert!(
            rt.elements().iter().any(|e| e.key.as_deref() == Some("search-summary") && e.text.as_deref().is_some_and(|t| t.contains("Invalid regex"))),
            "search summary is rendered on its own row"
        );
    }

    #[test]
    fn completion_popup_layout_columns_docs_hover_and_deprecation() {
        let dir = std::env::temp_dir().join(format!("tinta-completion-layout-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let src = "def calculate_total(items):\n    return sum(items)\n\ndef calculate_tax(items):\n    return 0\n\ncalc\n";
        std::fs::write(dir.join("complete.py"), src).unwrap();
        let mut app = App::load(dir.clone(), Some("complete.py".to_string()));
        app.dark_override = Some(true);
        let mut rt = rune::Runtime::new(app, ui::view, (1180.0, 760.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        let caret = rt.state.tabs[0].edit.text.rfind("calc\n").unwrap() + 4;
        rt.update(|s, _| {
            s.tabs[0].edit.set_caret(caret);
            let (start, end, prefix) = app::completion_context(&s.tabs[0].edit.text, caret, caret);
            let item = |label: &'static str, detail: &'static str, docs: &'static str, deprecated: bool| app::CompletionItem {
                label: label.into(),
                detail: detail.into(),
                kind: app::CompletionKind::Lsp("fn"),
                template: None,
                insert_text: Some(format!("{label}()")),
                filter_text: None,
                sort_text: None,
                edit_range: None,
                documentation: Some(docs.into()),
                deprecated,
            };
            let items = vec![
                item(
                    "calculate_total",
                    "fn(items) -> int",
                    "Returns the total for all items. [MDN Reference](https://developer.mozilla.org/docs)",
                    false,
                ),
                item("calculate_tax", "fn(items) -> int", "Legacy tax helper.", true),
            ];
            s.completion = Some(app::CompletionState {
                all: items.clone(),
                items,
                selected: 0,
                start,
                end,
                prefix,
                group: app::GroupId::Left,
            });
        });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        let elements = rt.elements();
        let rect_of = |key: &str| {
            elements
                .iter()
                .find(|e| e.key.as_deref() == Some(key))
                .map(|e| e.rect)
                .unwrap_or_else(|| panic!("missing element {key}"))
        };
        let popup = rect_of("completion-popup");
        let editor = rt.state.editor_rects[0];
        assert!(
            popup[0] >= editor[0] - 1.0
                && popup[1] >= editor[1] - 1.0
                && popup[0] + popup[2] <= editor[0] + editor[2] + 1.0
                && popup[1] + popup[3] <= editor[1] + editor[3] + 1.0,
            "completion popup {popup:?} stays inside editor {editor:?}"
        );
        let kind0 = rect_of("completion-kind-0");
        let kind1 = rect_of("completion-kind-1");
        assert!((kind0[0] - kind1[0]).abs() < 0.75 && (kind0[2] - kind1[2]).abs() < 0.75, "kind badges align: {kind0:?} vs {kind1:?}");
        let detail0 = rect_of("completion-detail-0");
        let detail1 = rect_of("completion-detail-1");
        assert!(
            ((detail0[0] + detail0[2]) - (detail1[0] + detail1[2])).abs() < 1.0,
            "detail column right edges align: {detail0:?} vs {detail1:?}"
        );
        let doc = rect_of("completion-doc");
        assert!(doc[3] > 20.0, "selected documentation panel has height: {doc:?}");
        let all_text = elements.iter().filter_map(|e| e.text.as_deref()).collect::<Vec<_>>().join(" ");
        assert!(all_text.contains("Returns the total"), "selected docs render: {all_text}");
        assert!(
            elements.iter().any(|e| e.key.as_deref() == Some("completion-detail-1") && e.text.as_deref().is_some_and(|t| t.contains("deprecated"))),
            "deprecated item is labelled"
        );
        let docs_url = "https://developer.mozilla.org/docs";
        let (dx, dy) = rt.find(docs_url).expect("completion documentation link");
        rt.pointer_move(dx, dy);
        rt.pointer_down(dx, dy);
        rt.pointer_up(dx, dy);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.take_url_requests(), vec![docs_url.to_string()], "completion docs link opens");
        let (cx, cy) = rt.find("completion-row-1").expect("second completion row");
        rt.pointer_move(cx, cy);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(
            rt.state.completion.as_ref().map(|c| c.selected),
            Some(1),
            "pointer hover selects the completion row without accepting it"
        );
        let texts_after = rt
            .elements()
            .into_iter()
            .filter_map(|e| e.text)
            .collect::<Vec<_>>()
            .join(" ");
        assert!(texts_after.contains("Legacy tax helper"), "docs follow hover selection: {texts_after}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn completion_popup_overflow_header_keeps_selection_visible_and_in_bounds() {
        let dir = std::env::temp_dir().join(format!("tinta-completion-overflow-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let src = "def calculate_total():\n    pass\n\ncalc\n";
        std::fs::write(dir.join("complete.py"), src).unwrap();
        let mut app = App::load(dir.clone(), Some("complete.py".to_string()));
        app.dark_override = Some(true);
        let mut rt = rune::Runtime::new(app, ui::view, (900.0, 560.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        let caret = rt.state.tabs[0].edit.text.rfind("calc\n").unwrap() + 4;
        rt.update(|s, _| {
            s.tabs[0].edit.set_caret(caret);
            let (start, end, prefix) = app::completion_context(&s.tabs[0].edit.text, caret, caret);
            let items: Vec<app::CompletionItem> = (0..30)
                .map(|i| app::CompletionItem {
                    label: format!("calculate_{i:02}"),
                    detail: "fn()".into(),
                    kind: app::CompletionKind::Symbol,
                    template: None,
                    insert_text: None,
                    filter_text: None,
                    sort_text: None,
                    edit_range: None,
                    documentation: None,
                    deprecated: false,
                })
                .collect();
            s.completion = Some(app::CompletionState {
                all: items.clone(),
                items,
                selected: 25,
                start,
                end,
                prefix,
                group: app::GroupId::Left,
            });
        });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        let elements = rt.elements();
        let find = |key: &str| elements.iter().find(|e| e.key.as_deref() == Some(key));
        let popup = find("completion-popup").map(|e| e.rect).expect("popup");
        let editor = rt.state.editor_rects[0];
        assert!(
            popup[0] >= editor[0] - 1.0
                && popup[1] >= editor[1] - 1.0
                && popup[0] + popup[2] <= editor[0] + editor[2] + 1.0
                && popup[1] + popup[3] <= editor[1] + editor[3] + 1.0,
            "overflow popup {popup:?} stays inside editor {editor:?}"
        );
        assert!(find("completion-header").is_some(), "overflow header row rendered");
        let header = find("completion-header-label").expect("overflow header label");
        assert!(header.text.as_deref().is_some_and(|t| t.starts_with("17–26 of 30")), "range header: {:?}", header.text);
        assert!(find("completion-row-16").is_some(), "window scrolls minimally to keep selected row visible");
        assert!(find("completion-row-25").is_some(), "selected row rendered");
        assert!(find("completion-row-29").is_none(), "rows past the selection stay outside the window");
        assert!(find("completion-row-0").is_none(), "off-window rows are not rendered");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn snippet_completion_selects_placeholder_and_typing_replaces_it() {
        let dir = std::env::temp_dir().join(format!("tinta-snippet-ui-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.rs"), "fn main() {\n    \n}\n").unwrap();
        let mut app = App::load(dir.clone(), Some("a.rs".to_string()));
        app.dark_override = Some(true);
        let mut rt = rune::Runtime::new(app, ui::view, (1180.0, 760.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        let (ex, ey) = rt.find("editor").expect("editor element");
        rt.pointer_down(ex + 100.0, ey + 80.0);
        rt.pointer_up(ex + 100.0, ey + 80.0);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        let pos = rt.state.tabs[0].edit.text.find("    \n").unwrap() + 4;
        rt.update(|s, _| s.tabs[0].edit.set_caret(pos));
        rt.frame(1.0 / 60.0);
        rt.key(KeyEvent { key: Key::Text("f".into()), mods: Mods::default() });
        rt.key(KeyEvent { key: Key::Text("n".into()), mods: Mods::default() });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        rt.key(KeyEvent { key: Key::Text(" ".into()), mods: Mods::CTRL });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        let state = rt.state.completion.as_ref().expect("completion popup open");
        assert_eq!(state.prefix, "fn");
        let idx = state
            .items
            .iter()
            .position(|i| i.label == "fn" && i.kind == app::CompletionKind::Snippet)
            .expect("snippet candidate present");
        assert!(rt.find("completion-popup").is_some());
        let texts: Vec<_> = rt.elements().iter().filter_map(|e| e.text.clone()).collect();
        assert!(texts.iter().any(|t| t == "snippet"), "snippet detail rendered: {texts:?}");
        if idx != 0 {
            rt.update(|s, _| {
                s.completion.as_mut().unwrap().selected = idx;
            });
            rt.frame(1.0 / 60.0);
        }
        rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.completion.is_none());
        assert_eq!(
            rt.state.tabs[0].edit.text,
            "fn main() {\n    fn name() {\n        \n    }\n}\n"
        );
        assert_eq!(rt.state.tabs[0].edit.selected(), "name", "placeholder is selected");
        for ch in "greet".chars() {
            rt.key(KeyEvent { key: Key::Text(ch.to_string()), mods: Mods::default() });
        }
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(
            rt.state.tabs[0].edit.text,
            "fn main() {\n    fn greet() {\n        \n    }\n}\n",
            "typing replaces the selected placeholder"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn long_signature_popup_wraps_and_clamps_inside_editor_pane() {
        let dir = std::env::temp_dir().join(format!("tinta-long-sig-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let src = "fn editor_pane(g: GroupId, tab: &Tab, k: &Kit, height: f32, font_size: f32, wrap: bool, indent_width: u32, use_tabs: bool, folds: &[FoldRange], highlights: Vec<rune::TextHighlight>, diags: &[Diagnostic], minimap: Option<(&Live<[f32; 2]>, &Cell<MinimapMetrics>)>) -> El {
    el()
}

fn main() {
    editor_pane(g, tab, k, 1.0, 2.0, true, 4, false, &folds, highlights, diags, minimap);
}
";
        std::fs::write(dir.join("long.rs"), src).unwrap();
        let mut app = App::load(dir.clone(), Some("long.rs".to_string()));
        app.dark_override = Some(true);
        let mut rt = rune::Runtime::new(app, ui::view, (1180.0, 760.0), Env::new(true, 1.0));
        let step = 1.0 / 60.0;
        rt.frame(0.0);
        for _ in 0..3 {
            rt.update(|s, tx| {
                app::poll(s, step, tx);
            });
            rt.frame(step);
        }
        let (ex, ey) = rt.find("editor").expect("editor element");
        rt.pointer_down(ex + 160.0, ey + 160.0);
        rt.pointer_up(ex + 160.0, ey + 160.0);
        for _ in 0..2 {
            rt.update(|s, tx| {
                app::poll(s, step, tx);
            });
            rt.frame(step);
        }
        let call_arg = src.find("editor_pane(").unwrap() + "editor_pane(".len() + 2;
        rt.update(|s, _| s.tabs[0].edit.set_caret(call_arg));
        for _ in 0..4 {
            rt.update(|s, tx| {
                app::poll(s, step, tx);
            });
            rt.frame(step);
        }
        let sig = rt.state.signature.as_ref().expect("long signature help active");
        assert_eq!(sig.name, "editor_pane");
        let elements = rt.elements();
        let popup = elements
            .iter()
            .find(|e| e.key.as_deref() == Some("signature-popup"))
            .expect("signature popup rendered")
            .rect;
        let text_el = elements
            .iter()
            .find(|e| e.key.as_deref() == Some("signature-text"))
            .expect("signature text rendered");
        let area = rt.state.editor_rects[0];
        assert!(area[2] > 0.0 && area[3] > 0.0, "editor area laid out: {area:?}");
        assert!(popup[0] >= area[0] - 1.0, "popup starts inside editor: {popup:?} in {area:?}");
        assert!(
            popup[0] + popup[2] <= area[0] + area[2] + 1.0,
            "popup width clamped to editor: {popup:?} in {area:?}"
        );
        assert!(
            popup[1] + popup[3] <= area[1] + area[3] + 1.0,
            "popup height clamped to editor: {popup:?} in {area:?}"
        );
        assert!(popup[3] > 36.0, "long signature wraps to multiple lines: {popup:?}");
        assert!(text_el.rect[3] > 20.0, "signature text is wrapped: {:?}", text_el.rect);
        let text = text_el.text.clone().unwrap_or_default();
        assert!(text.contains("minimap: Option") && text.contains("-> El"), "full signature kept: {text}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn signature_popup_tracks_arguments_and_hides_outside_calls() {
        let dir = std::env::temp_dir().join(format!("tinta-signature-ui-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let src = "fn add(a: i32, b: i32) -> i32 {\n    a + b\n}\n\nfn main() {\n    let x = add(1, );\n}\n";
        std::fs::write(dir.join("s.rs"), src).unwrap();
        let mut app = App::load(dir.clone(), Some("s.rs".to_string()));
        app.dark_override = Some(true);
        let mut rt = rune::Runtime::new(app, ui::view, (1180.0, 760.0), Env::new(true, 1.0));
        let step = 1.0 / 60.0;
        let pump = |rt: &mut rune::Runtime<App>, frames: usize| {
            for _ in 0..frames {
                rt.update(|s, tx| {
                    app::poll(s, step, tx);
                });
                rt.frame(step);
            }
        };
        rt.frame(0.0);
        pump(&mut rt, 2);
        let (ex, ey) = rt.find("editor").expect("editor element");
        rt.pointer_down(ex + 100.0, ey + 100.0);
        rt.pointer_up(ex + 100.0, ey + 100.0);
        pump(&mut rt, 2);
        let second_arg = src.find("add(1, ").unwrap() + "add(1, ".len();
        rt.update(|s, _| s.tabs[0].edit.set_caret(second_arg));
        pump(&mut rt, 3);
        let sig = rt.state.signature.as_ref().expect("signature help active");
        assert_eq!(sig.name, "add");
        assert_eq!(sig.params, vec!["a: i32", "b: i32"]);
        assert_eq!(sig.return_type.as_deref(), Some("i32"));
        assert_eq!(sig.active_param, 1);
        assert!(rt.find("signature-popup").is_some(), "signature popup rendered");
        let texts: Vec<_> = rt.elements().iter().filter_map(|e| e.text.clone()).collect();
        assert!(
            texts.iter().any(|t| t.contains("add(a: i32, b: i32) -> i32")),
            "signature text present: {texts:?}"
        );

        let first_arg = src.find("add(1, ").unwrap() + "add(".len();
        rt.update(|s, _| s.tabs[0].edit.set_caret(first_arg));
        pump(&mut rt, 3);
        assert_eq!(rt.state.signature.as_ref().map(|s| s.active_param), Some(0));

        // Opening completion temporarily hides signature help; dismissing restores it.
        rt.update(|s, _| s.tabs[0].edit.set_caret(second_arg));
        pump(&mut rt, 3);
        rt.key(KeyEvent { key: Key::Text(" ".into()), mods: Mods::CTRL });
        rt.frame(step);
        rt.frame(step);
        assert!(rt.state.completion.is_some());
        assert!(rt.state.signature.is_none(), "completion hides signature popup");
        rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
        pump(&mut rt, 3);
        assert!(rt.state.completion.is_none());
        assert!(rt.state.signature.is_some(), "signature returns after completion closes");

        // Moving past the closing parenthesis hides the popup.
        let after_call = src.find(");\n").unwrap() + 2;
        rt.update(|s, _| s.tabs[0].edit.set_caret(after_call));
        pump(&mut rt, 3);
        assert!(rt.state.signature.is_none());
        assert!(rt.find("signature-popup").is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn f2_renames_symbol_and_cmd_shift_o_jumps_to_symbol_from_editor() {
        let dir = std::env::temp_dir().join(format!("tinta-symbols-ui-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let src = "fn calculate_total(items: &[i32]) -> i32 {\n    items.iter().sum()\n}\n\nfn main() {\n    let total = calculate_total(&[1, 2]);\n    let other = calculate_totals(1);\n    println!(\"{total} {other}\");\n}\n";
        std::fs::write(dir.join("symbols.rs"), src).unwrap();
        let mut app = App::load(dir.clone(), Some("symbols.rs".to_string()));
        app.dark_override = Some(true);
        let mut rt = rune::Runtime::new(app, ui::view, (1180.0, 760.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        let (ex, ey) = rt.find("editor").expect("editor element");
        rt.pointer_down(ex + 110.0, ey + 90.0);
        rt.pointer_up(ex + 110.0, ey + 90.0);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        let call = rt.state.tabs[0].edit.text.find("calculate_total(&[1").unwrap() + 4;
        rt.update(|s, _| s.tabs[0].edit.set_caret(call));
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);

        rt.key(KeyEvent { key: Key::Function(2), mods: Mods::default() });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(
            matches!(
                rt.state.prompt.as_ref().map(|p| &p.kind),
                Some(app::PromptKind::RenameSymbol { old }) if old == "calculate_total"
            ),
            "F2 in editor opens the symbol rename prompt: {:?}",
            rt.state.prompt.as_ref().map(|p| &p.kind as *const _)
        );
        rt.update(|s, _| {
            s.prompt.as_mut().unwrap().input.replace_text("sum");
        });
        rt.frame(1.0 / 60.0);
        rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.prompt.is_none(), "Enter submits rename");
        let text = rt.state.tabs[0].edit.text.clone();
        assert!(text.contains("fn sum(items"), "definition renamed: {text}");
        assert_eq!(text.matches(" sum(&[").count(), 1, "call site renamed");
        assert!(text.contains("calculate_totals(1)"), "substring identifiers untouched");

        // Focus returns to the editor, where Cmd+Shift+O opens the symbol palette.
        rt.key(KeyEvent { key: Key::Command('o'), mods: Mods { shift: true, ..Mods::CMD } });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(
            rt.state.palette.as_ref().map(|p| p.kind),
            Some(PaletteKind::Symbols),
            "Cmd+Shift+O opens in-file symbols"
        );
        let rows = app::palette_rows(&rt.state);
        assert!(rows.iter().any(|r| matches!(r, app::PaletteRow::Symbol(s) if s.name == "sum")));
        assert!(rows.iter().any(|r| matches!(r, app::PaletteRow::Symbol(s) if s.name == "main")));
        assert!(rt.find("palette-row-0").is_some());
        rt.key(KeyEvent { key: Key::Down, mods: Mods::default() });
        rt.frame(1.0 / 60.0);
        rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.palette.is_none());
        assert_eq!(rt.state.tabs[0].edit.selected(), "main", "selected symbol jumps and selects its name");
        assert_eq!(rt.state.tabs[0].edit.line_of_byte(rt.state.tabs[0].edit.focus), 4);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn new_window_requests_resolve_file_workspace_and_directory_targets() {
        let dir = std::env::temp_dir().join(format!("tinta-newwin-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("a.txt"), "alpha\n").unwrap();
        std::fs::write(dir.join("sub/c.txt"), "gamma\n").unwrap();
        let mut app = App::load(dir.clone(), Some("a.txt".to_string()));
        let canon = crate::paths::canonicalize_existing(&dir).unwrap();
        app.open_active_in_new_window();
        let (root, rel) = app.window_request.take().expect("file window request");
        assert_eq!(root, canon);
        assert_eq!(rel.as_deref(), Some("a.txt"));
        let state = secondary_state(root, rel, None, "secondary-1");
        assert_eq!(state.tabs[0].rel, "a.txt", "new window opens the requested file");

        app.open_new_window(None);
        let (root, rel) = app.window_request.take().expect("workspace window request");
        assert_eq!(root, canon);
        assert_eq!(rel, None);

        app.open_path_in_new_window("sub");
        let (root, rel) = app.window_request.take().expect("directory window request");
        assert_eq!(root, canon.join("sub"));
        assert_eq!(rel, None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn open_folder_prompt_resolves_paths_and_requests_a_new_window() {
        let dir = std::env::temp_dir().join(format!("tinta-open-folder-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::create_dir_all(dir.join("other")).unwrap();
        std::fs::write(dir.join("file.txt"), "x\n").unwrap();
        let mut app = App::load(dir.clone(), None);
        let mut tx = rune::Tx::default();

        app.open_open_folder_prompt(&mut tx);
        assert!(matches!(
            app.prompt.as_ref().map(|p| &p.kind),
            Some(app::PromptKind::OpenFolder)
        ));
        app.prompt.as_mut().unwrap().input.replace_text("sub".to_string());
        app.submit_prompt(&mut tx);
        let (root, rel) = app.window_request.take().expect("new window request");
        assert_eq!(root, crate::paths::canonicalize_existing(dir.join("sub")).unwrap());
        assert_eq!(rel, None);
        assert!(app.prompt.is_none(), "prompt closes after valid folder");

        // Files and missing paths keep the prompt open with an error.
        app.open_open_folder_prompt(&mut tx);
        app.prompt.as_mut().unwrap().input.replace_text("file.txt".to_string());
        app.submit_prompt(&mut tx);
        assert!(app.window_request.is_none());
        assert!(app
            .prompt
            .as_ref()
            .is_some_and(|p| p.error.as_deref().is_some_and(|e| e.contains("not a folder"))));
        app.prompt.as_mut().unwrap().input.replace_text("missing-dir".to_string());
        app.submit_prompt(&mut tx);
        assert!(app.window_request.is_none());
        assert!(app.prompt.as_ref().is_some_and(|p| p.error.is_some()));

        // Absolute paths open directly.
        app.prompt.as_mut().unwrap().input.replace_text(
            crate::paths::canonicalize_existing(dir.join("other"))
                .unwrap()
                .to_string_lossy()
                .into_owned(),
        );
        app.submit_prompt(&mut tx);
        let (root, rel) = app.window_request.take().expect("absolute folder request");
        assert_eq!(root, crate::paths::canonicalize_existing(dir.join("other")).unwrap());
        assert_eq!(rel, None);

        // The prompt renders its folder-specific title and placeholder.
        app.open_open_folder_prompt(&mut tx);
        app.dark_override = Some(true);
        let mut rt = rune::Runtime::new(app, ui::view, (1180.0, 760.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.find("prompt-card").is_some());
        let texts: Vec<_> = rt.elements().iter().filter_map(|e| e.text.clone()).collect();
        let joined = texts.join(" ");
        assert!(joined.contains("Open folder"), "open folder prompt rendered: {joined:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn native_window_fixture_root() -> PathBuf {
        std::env::temp_dir().join(format!("tinta-native-window-{}", std::process::id()))
    }

    fn native_window_fixture_init() -> App {
        let root = native_window_fixture_root();
        App::load(root, Some("a.txt".to_string()))
    }

    fn native_window_fixture_scene(_: &mut App) {
        let root = native_window_fixture_root();
        let _ = open_editor_window(root, Some("a.txt".to_string()), None);
    }

    #[test]
    fn restore_plan_filters_missing_roots_duplicates_and_explicit_launches() {
        let base = std::env::temp_dir().join(format!("tinta-restore-plan-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let ws = base.join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::write(ws.join("file.txt"), "x\n").unwrap();
        let canon = crate::paths::canonicalize_existing(&ws).unwrap();
        let missing = base.join("missing");
        let registry = settings::WindowRegistry {
            next_secondary: 9,
            windows: vec![
                settings::WindowRecord {
                    id: "secondary-1".into(),
                    root: ws.to_string_lossy().into_owned(),
                    open_rel: Some("file.txt".into()),
                },
                settings::WindowRecord {
                    id: "secondary-1".into(),
                    root: canon.to_string_lossy().into_owned(),
                    open_rel: None,
                },
                settings::WindowRecord {
                    id: "secondary-2".into(),
                    root: missing.to_string_lossy().into_owned(),
                    open_rel: None,
                },
                settings::WindowRecord {
                    id: "secondary-3".into(),
                    root: canon.join("file.txt").to_string_lossy().into_owned(),
                    open_rel: None,
                },
            ],
        };
        let plan = restore_plan(registry.clone(), false);
        assert_eq!(plan.len(), 1, "duplicates, missing dirs, and file roots dropped");
        assert_eq!(plan[0].id, "secondary-1");
        assert_eq!(plan[0].root, canon.to_string_lossy());
        assert_eq!(plan[0].open_rel.as_deref(), Some("file.txt"));
        assert!(restore_plan(registry.clone(), true).is_empty(), "explicit file launch restores nothing");

        let mut many = settings::WindowRegistry { next_secondary: 20, windows: Vec::new() };
        for n in 1..=12u32 {
            many.windows.push(settings::WindowRecord {
                id: format!("secondary-{n}"),
                root: canon.to_string_lossy().into_owned(),
                open_rel: None,
            });
        }
        assert_eq!(restore_plan(many, false).len(), settings::MAX_SECONDARY_WINDOWS);
        let _ = std::fs::remove_dir_all(&base);
    }

    fn native_restore_fixture_root() -> PathBuf {
        std::env::temp_dir().join(format!("tinta-native-restore-{}", std::process::id()))
    }

    fn native_restore_init() -> App {
        let root = native_restore_fixture_root();
        let canon = crate::paths::canonicalize(&root);
        let state = root.join("state.conf");
        let saved = settings::Settings::load(&state);
        let mut app = App::load(root, Some("main.txt".to_string()));
        app.enable_persistence(state, saved, false);
        app.restore_queue = vec![settings::WindowRecord {
            id: "secondary-1".to_string(),
            root: canon.to_string_lossy().into_owned(),
            open_rel: None,
        }];
        app
    }

    fn native_restore_scene(_: &mut App) {}

    // Rune's headless `--snap`/`--tree` tooling is only compiled into debug builds.
    #[cfg(debug_assertions)]
    #[test]
    fn native_restored_secondary_window_opens_and_captures_its_saved_tab() {
        let root = native_restore_fixture_root();
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("main.txt"), "main window content\n").unwrap();
        std::fs::write(root.join("restored.txt"), "restored window content\n").unwrap();
        let canon = crate::paths::canonicalize_existing(&root).unwrap();
        let state = root.join("state.conf");
        settings::Settings::default().save(&state).unwrap();
        let session = settings::session_path(&state, "secondary-1", &canon.to_string_lossy());
        let session_settings = settings::Settings {
            root: Some(canon.to_string_lossy().into_owned()),
            open_files: vec!["restored.txt".into()],
            active_file: Some("restored.txt".into()),
            session_saved: Some(true),
            window_placement: Some("100,120,900,600,1,0,0".into()),
            ..settings::Settings::default()
        };
        session_settings.save(&session).unwrap();
        let snap = root.join("restored.png");
        let tree = root.join("restored.json");

        let spec = rune::AppSpec {
            scenes: &[("restore-native", native_restore_scene)],
            fonts: rune_theme_opencode::FONTS,
            families: rune_theme_opencode::FAMILIES,
            setup: Some(setup),
            poll: Some(poll),
            on_key: Some(on_key),
            ..rune::AppSpec::new("tinta-restore-test", (1180.0, 760.0), native_restore_init, ui::view)
        };
        let app = configure_app(rune::App::new(spec));
        let args = [
            "--scene",
            "restore-native",
            "--window",
            "editor-1",
            "--scale",
            "1",
            "--snap",
            snap.to_str().unwrap(),
            "--tree",
            tree.to_str().unwrap(),
        ];
        rune::try_run_windows_with_args(rune::RunOptions::default(), args.map(String::from), move |_| {
            vec![rune::WindowSpec::from_app("main", app)]
        })
        .expect("headless run should restore and host the secondary window");

        let image = std::fs::read(&snap).expect("restored secondary window snapshot written");
        assert!(image.len() > 10_000, "snapshot rendered: {} bytes", image.len());
        let tree_text = std::fs::read_to_string(&tree).expect("restored window tree written");
        assert!(tree_text.contains("restored.txt"), "restored saved tab: {tree_text}");
        assert!(tree_text.contains("restored window content"), "restored file rendered");
        assert!(!tree_text.contains("main window content"), "main window is not selected");
        let _ = std::fs::remove_dir_all(&root);
    }

    // Rune's headless `--snap`/`--tree` tooling is only compiled into debug builds.
    #[cfg(debug_assertions)]
    #[test]
    fn native_secondary_window_opens_and_captures_its_file_headlessly() {
        let root = native_window_fixture_root();
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("a.txt"), "secondary window content\n").unwrap();
        let snap = root.join("secondary.png");
        let tree = root.join("secondary.json");

        let spec = rune::AppSpec {
            scenes: &[("open-native", native_window_fixture_scene)],
            fonts: rune_theme_opencode::FONTS,
            families: rune_theme_opencode::FAMILIES,
            setup: Some(setup),
            poll: Some(poll),
            on_key: Some(on_key),
            ..rune::AppSpec::new("tinta-native-test", (1180.0, 760.0), native_window_fixture_init, ui::view)
        };
        let app = configure_app(rune::App::new(spec));
        let args = [
            "--scene",
            "open-native",
            "--window",
            "editor-1",
            "--scale",
            "1",
            "--snap",
            snap.to_str().unwrap(),
            "--tree",
            tree.to_str().unwrap(),
        ];
        rune::try_run_windows_with_args(rune::RunOptions::default(), args.map(String::from), move |_| {
            vec![rune::WindowSpec::from_app("main", app)]
        })
        .expect("headless run should host the dynamically opened secondary window");

        let image = std::fs::read(&snap).expect("secondary window snapshot written");
        assert!(image.len() > 10_000, "snapshot has rendered pixels: {} bytes", image.len());
        let tree_text = std::fs::read_to_string(&tree).expect("secondary window tree written");
        assert!(tree_text.contains("a.txt"), "secondary window opened requested file: {tree_text}");
        assert!(tree_text.contains("secondary window content"), "secondary editor rendered file text");
        assert!(!tree_text.contains("tinta-native-test"), "captured tree is the secondary window, not main");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn split_groups_render_two_editors_and_route_typing_to_the_focused_group() {
        let dir = std::env::temp_dir().join(format!("tinta-split-ui-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for (name, body) in [("a.txt", "alpha\n"), ("b.txt", "beta\n"), ("c.txt", "gamma\n")] {
            std::fs::write(dir.join(name), body).unwrap();
        }
        let mut app = App::load(dir.clone(), Some("a.txt".to_string()));
        app.open_file("b.txt");
        app.open_file("c.txt");
        app.toggle_split_editor();
        app.dark_override = Some(true);
        assert_eq!(app.active_group, app::GroupId::Right);
        let mut rt = rune::Runtime::new(app, ui::view, (1180.0, 760.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.find("editor").is_some(), "left editor rendered");
        let (rx, ry) = rt.find("editor-1").expect("right editor rendered");
        assert!(rt.find("tab-0").is_some() && rt.find("tab-1-0").is_some(), "both tab strips rendered");
        assert!(rt.find("split-groups").is_some(), "split container keyed");
        rt.pointer_down(rx + 70.0, ry + 35.0);
        rt.pointer_up(rx + 70.0, ry + 35.0);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        rt.key(KeyEvent { key: Key::Text("X".into()), mods: Mods::default() });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.active_group, app::GroupId::Right);
        let right_text = rt.state.group_tabs(app::GroupId::Right)[0].edit.text.clone();
        assert!(right_text.contains('X'), "typing reaches the focused right tab: {right_text:?}");
        assert_eq!(rt.state.group_tabs(app::GroupId::Left)[0].edit.text, "alpha\n");
        assert_eq!(rt.state.group_tabs(app::GroupId::Left)[1].edit.text, "beta\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn long_markdown_list_populates_line_level_anchors_and_syncs() {
        let dir = std::env::temp_dir().join(format!("tinta-longlist-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut md = String::from("# Long list\n\n");
        for i in 0..90 {
            md.push_str(&format!("- item {i:02} with some wrapping words to make a realistic list entry\n"));
        }
        std::fs::write(dir.join("list.md"), md).unwrap();
        let mut app = App::load(dir.clone(), Some("list.md".to_string()));
        app.tabs[0].view = app::ViewMode::Split;
        app.dark_override = Some(true);
        let mut rt = rune::Runtime::new(app, ui::view, (1180.0, 760.0), Env::new(true, 1.0));
        rt.frame(0.0);
        for _ in 0..12 {
            rt.update(|s, tx| {
                app::poll(s, 0.016, tx);
            });
            rt.frame(1.0 / 60.0);
        }
        let blocks = rt.state.preview_block_count();
        let lines = rt.state.preview_line_anchor_count();
        assert!(blocks >= 1 && blocks <= 4, "long list is one/few top-level blocks: {blocks}");
        assert!(lines > 40, "line-level highlight anchors populated inside the list: {lines}");
        // Scroll editor to the middle of the list and verify the preview follows.
        let line_height = (rt.state.font_size * 1.55).round().max(1.0);
        rt.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, 45.0 * line_height));
        for _ in 0..20 {
            rt.update(|s, tx| {
                app::poll(s, 0.016, tx);
            });
            rt.frame(1.0 / 60.0);
        }
        let preview_y = rt.scroll_offset_f64("md-scroll").map(|(_, y)| y).unwrap_or(0.0);
        assert!(preview_y > 20.0, "editor scroll mirrors to the long list preview: {preview_y}");
        let top = rt.state.tabs[0].layout.read_anchor().map(|a| a.line).unwrap_or(0);
        assert!(top >= 30, "editor scrolled into the list: {top}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn editor_line_editing_shortcuts_comment_move_copy_and_delete() {
        let dir = std::env::temp_dir().join(format!("tinta-line-keys-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("code.rs"), "one\ntwo\nthree\nfour\n").unwrap();
        let mut app = App::load(dir.clone(), Some("code.rs".to_string()));
        app.dark_override = Some(true);
        app.tabs[0].edit.set_caret(4);
        let mut rt = rune::Runtime::new(app, ui::view, (1180.0, 760.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        rt.update(|s, tx| s.focus_editor(tx));
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        let pump = |rt: &mut rune::Runtime<App>| {
            for _ in 0..3 {
                rt.frame(1.0 / 60.0);
            }
        };

        // Cmd+/ toggles a line comment; Cmd+Shift+K deletes the line.
        rt.key(KeyEvent { key: Key::Command('/'), mods: Mods::CMD });
        pump(&mut rt);
        assert_eq!(rt.state.tabs[0].edit.text, "one\n// two\nthree\nfour\n");
        rt.key(KeyEvent { key: Key::Command('/'), mods: Mods::CMD });
        pump(&mut rt);
        assert_eq!(rt.state.tabs[0].edit.text, "one\ntwo\nthree\nfour\n");

        // Option+Up/Down moves lines, Shift+Option+Down copies a line.
        rt.key(KeyEvent { key: Key::Up, mods: Mods::ALT });
        pump(&mut rt);
        assert_eq!(rt.state.tabs[0].edit.text, "two\none\nthree\nfour\n");
        rt.key(KeyEvent { key: Key::Down, mods: Mods::ALT });
        pump(&mut rt);
        assert_eq!(rt.state.tabs[0].edit.text, "one\ntwo\nthree\nfour\n");
        rt.key(KeyEvent { key: Key::Down, mods: Mods { shift: true, ..Mods::ALT } });
        pump(&mut rt);
        assert_eq!(rt.state.tabs[0].edit.text, "one\ntwo\ntwo\nthree\nfour\n");
        rt.key(KeyEvent { key: Key::Command('k'), mods: Mods { shift: true, ..Mods::CMD } });
        pump(&mut rt);
        assert_eq!(rt.state.tabs[0].edit.text, "one\ntwo\nthree\nfour\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn editor_vertical_multi_cursor_shortcuts_add_carets() {
        let mut rt = runtime();
        rt.update(|s, _| {
            scene_source(s);
            if let Some(t) = s.tabs.get_mut(s.active) {
                let line = t.edit.line_range(4).start + 2;
                t.edit.set_caret(line);
            }
        });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        let (x, y) = rt.find("editor").expect("editor element");
        rt.pointer_down(x + 80.0, y + 80.0);
        rt.pointer_up(x + 80.0, y + 80.0);
        rt.frame(1.0 / 60.0);
        // Restore a deterministic caret after the click, then use the editor key handler.
        rt.update(|s, _| {
            if let Some(t) = s.tabs.get_mut(s.active) {
                t.edit.set_caret(t.edit.line_range(4).start + 2);
            }
        });
        rt.frame(1.0 / 60.0);
        rt.key(KeyEvent {
            key: Key::Down,
            mods: Mods { cmd: true, alt: true, ..Mods::default() },
        });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        let active = rt.state.active;
        assert!(rt.state.tabs[active].edit.carets().len() >= 2, "Alt+Cmd+Down adds a caret below");
        rt.key(KeyEvent {
            key: Key::Up,
            mods: Mods { cmd: true, alt: true, ..Mods::default() },
        });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.tabs[active].edit.carets().len() >= 3, "Alt+Cmd+Up adds a caret above");
        rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(!rt.state.tabs[active].edit.has_extra_carets(), "Esc clears extra carets");
    }

    #[test]
    fn gutter_fold_button_toggles_and_collapses_the_block() {
        let mut rt = runtime();
        rt.update(|s, _| scene_source(s));
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        let fold_el = rt
            .elements()
            .iter()
            .find(|e| e.key.as_deref().is_some_and(|k| k.starts_with("fold-")))
            .map(|e| (e.key.clone().unwrap(), e.rect))
            .expect("fold disclosure button in gutter");
        assert!(!rt.state.folds.get("src/main.rs").is_some_and(|f| f.iter().any(|r| r.collapsed)));
        let (x, y) = (fold_el.1[0] + fold_el.1[2] * 0.5, fold_el.1[1] + fold_el.1[3] * 0.5);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(
            rt.state.folds.get("src/main.rs").is_some_and(|f| f.iter().any(|r| r.collapsed)),
            "clicking {} collapses its block",
            fold_el.0
        );
    }

    #[test]
    fn right_clicking_a_tab_opens_its_close_and_reveal_menu() {
        let mut rt = runtime();
        let r = rt
            .elements()
            .iter()
            .find(|e| e.key.as_deref() == Some("tab-0"))
            .map(|e| e.rect)
            .expect("tab-0");
        let (x, y) = (r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
        rt.button_down(x, y, PointerButton::Secondary);
        rt.frame(1.0 / 60.0);
        rt.button_up(x, y, PointerButton::Secondary);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.tab_menu.as_ref().map(|(i, _)| *i), Some(0));
        let texts: Vec<_> = rt.elements().iter().filter_map(|e| e.text.clone()).collect();
        assert!(texts.iter().any(|t| t.contains("Close Other Tabs")), "tab menu rendered: {texts:?}");
        assert!(texts.iter().any(|t| t == "Show in Files"), "Show in Files item rendered: {texts:?}");
        assert!(
            texts.iter().any(|t| t.contains(ui::reveal_in_label())),
            "OS reveal item rendered: {texts:?}"
        );
        let tab_count = rt.state.tabs.len();
        assert!(tab_count > 1, "demo has multiple tabs");
        for i in 0..tab_count {
            let key = format!("tab-{i}");
            let rect = rt
                .elements()
                .into_iter()
                .find(|e| !e.exiting && e.key.as_deref() == Some(key.as_str()))
                .map(|e| e.rect)
                .unwrap_or_else(|| panic!("{key} vanished while the tab menu was open"));
            assert!(rect[2] > 1.0 && rect[3] > 1.0, "{key} collapsed to {rect:?}");
        }
        rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.tab_menu.is_none(), "Esc closes the tab menu");

        // Show in Files reveals an inactive tab's file without switching the active editor tab.
        let active_before = rt.state.active;
        let active_rel_before = rt.state.active_tab().map(|tab| tab.rel.clone());
        let target_rel = rt.state.tabs[1].rel.clone();
        rt.update(|s, _| {
            s.sidebar_open = false;
            s.sidebar_tab = app::SidebarTab::Search;
            s.filter = TextEdit::new("zzzz");
            s.apply_tree_filter();
        });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        let r = rt
            .elements()
            .iter()
            .find(|e| !e.exiting && e.key.as_deref() == Some("tab-1"))
            .map(|e| e.rect)
            .expect("tab-1");
        let (x, y) = (r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
        rt.button_down(x, y, PointerButton::Secondary);
        rt.frame(1.0 / 60.0);
        rt.button_up(x, y, PointerButton::Secondary);
        for _ in 0..4 {
            rt.frame(1.0 / 60.0);
        }
        assert_eq!(rt.state.tab_menu.as_ref().map(|(i, _)| *i), Some(1));
        let item = rt
            .elements()
            .into_iter()
            .find(|e| !e.exiting && e.text.as_deref() == Some("Show in Files"))
            .expect("Show in Files menu item")
            .rect;
        rt.pointer_down(item[0] + item[2] * 0.5, item[1] + item[3] * 0.5);
        rt.pointer_up(item[0] + item[2] * 0.5, item[1] + item[3] * 0.5);
        for _ in 0..4 {
            rt.frame(1.0 / 60.0);
        }
        assert_eq!(rt.state.active, active_before, "Show in Files keeps the current editor tab active");
        assert_eq!(rt.state.active_tab().map(|tab| tab.rel.clone()), active_rel_before);
        assert!(rt.state.sidebar_open, "Show in Files opens the sidebar");
        assert_eq!(rt.state.sidebar_tab, app::SidebarTab::Files);
        assert!(rt.state.filter.text.is_empty(), "Show in Files clears a hidden-file filter");
        assert_eq!(rt.state.tree.cursor().map(str::to_string), Some(target_rel.clone()));
        assert!(rt.state.tree.is_expanded("src") || !target_rel.contains('/'));
        assert!(
            rt.state.status.as_ref().is_some_and(|(message, _)| message.contains("Showing") && message.contains(&target_rel)),
            "status confirms the revealed file: {:?}",
            rt.state.status
        );
        assert!(rt.find("sidebar").is_some(), "Files sidebar is visible");
    }

    #[test]
    fn modifier_shortcuts_open_replace_search_explorer_save_as_and_palette() {
        let mut rt = runtime();
        let cmd_alt = |c: char| KeyEvent { key: Key::Command(c), mods: Mods { alt: true, ..Mods::CMD } };
        let cmd_shift = |c: char| KeyEvent { key: Key::Command(c), mods: Mods { shift: true, ..Mods::CMD } };
        rt.key(cmd_alt('f'));
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.find.as_ref().is_some_and(|f| f.show_replace), "Cmd+Alt+F shows replace");
        assert!(rt.find("replace-input").is_some());
        rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
        rt.frame(1.0 / 60.0);
        rt.key(cmd_shift('f'));
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.sidebar_tab, app::SidebarTab::Search);
        assert!(rt.find("search-input").is_some());
        rt.key(cmd_shift('e'));
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.sidebar_tab, app::SidebarTab::Files);
        rt.key(KeyEvent { key: Key::Function(1), mods: Mods::default() });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.palette.as_ref().map(|p| p.kind), Some(PaletteKind::Commands));
        rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
        rt.frame(1.0 / 60.0);
        rt.key(cmd_shift('s'));
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(matches!(rt.state.prompt.as_ref().map(|p| &p.kind), Some(app::PromptKind::SaveAs)));
        rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
        rt.frame(1.0 / 60.0);
        assert!(rt.state.prompt.is_none());
        rt.key(KeyEvent { key: Key::Command('g'), mods: Mods { ctrl: true, ..Mods::default() } });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(matches!(rt.state.prompt.as_ref().map(|p| &p.kind), Some(app::PromptKind::GoToLine)));
        rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
        rt.frame(1.0 / 60.0);
    }

    #[test]
    fn save_as_reopen_and_single_tab_shortcuts_work() {
        let dir = std::env::temp_dir().join(format!("tinta-tabs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("one.txt"), "one\n").unwrap();
        let mut app = App::load(dir.clone(), Some("one.txt".to_string()));
        app.dark_override = Some(true);
        let mut rt = rune::Runtime::new(app, ui::view, (1180.0, 760.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        rt.update(|s, _| {
            s.tabs[0].edit.replace_text("saved as\n".to_string());
        });
        rt.update(|s, tx| s.open_save_as_prompt(tx));
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        rt.update(|s, _| {
            s.prompt.as_mut().unwrap().input.replace_text("copy.txt");
        });
        rt.frame(1.0 / 60.0);
        rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.prompt.is_none());
        assert_eq!(rt.state.tabs[0].rel, "copy.txt");
        assert!(!rt.state.tabs[0].dirty());
        assert_eq!(std::fs::read_to_string(dir.join("copy.txt")).unwrap(), "saved as\n");
        assert_eq!(std::fs::read_to_string(dir.join("one.txt")).unwrap(), "one\n");
        assert!(rt.state.files.contains(&"copy.txt".to_string()));
        let close = KeyEvent { key: Key::Command('w'), mods: Mods::CMD };
        rt.update(|s, tx| {
            app::on_key(s, &close, tx);
        });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.tabs.is_empty());
        let reopen = KeyEvent { key: Key::Command('t'), mods: Mods { shift: true, ..Mods::CMD } };
        rt.update(|s, tx| {
            app::on_key(s, &reopen, tx);
        });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.tabs.len(), 1);
        assert_eq!(rt.state.tabs[0].rel, "copy.txt");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tab_switching_reveals_active_chip_and_open_tabs_palette() {
        let dir = std::env::temp_dir().join(format!("tinta-tabs-nav-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut names = Vec::new();
        for i in 0..12 {
            let name = format!("long-file-name-{i:02}.txt");
            std::fs::write(dir.join(&name), format!("file {i}\n")).unwrap();
            names.push(name);
        }
        let mut app = App::load(dir.clone(), Some(names[0].clone()));
        for name in &names[1..] {
            app.open_file(name);
        }
        app.dark_override = Some(true);
        app.sidebar_open = true;
        let mut rt = rune::Runtime::new(app, ui::view, (1180.0, 760.0), Env::new(true, 1.0));
        let pump = |rt: &mut rune::Runtime<App>, frames: usize| {
            for _ in 0..frames {
                rt.update(|s, tx| {
                    app::poll(s, 1.0 / 60.0, tx);
                });
                rt.frame(1.0 / 60.0);
            }
        };
        rt.frame(0.0);
        pump(&mut rt, 5);
        assert_eq!(rt.state.tabs.get(rt.state.active).map(|t| t.rel.as_str()), Some(names[11].as_str()));
        let scrolled = rt.scroll_offset_f64("tabs").map(|(x, _)| x).unwrap_or(0.0);
        assert!(scrolled > 0.0, "active last tab chip is scrolled into view: {scrolled}");
        let last_chip = rt
            .elements()
            .iter()
            .find(|e| e.key.as_deref() == Some("tab-11"))
            .map(|e| e.rect)
            .expect("last tab chip rendered");
        let strip = rt
            .elements()
            .iter()
            .find(|e| e.key.as_deref() == Some("tabs"))
            .map(|e| e.rect)
            .expect("tab strip rendered");
        assert!(
            last_chip[0] >= strip[0] - 1.0 && last_chip[0] + last_chip[2] <= strip[0] + strip[2] + 1.0,
            "last chip visible in strip: chip={last_chip:?} strip={strip:?}"
        );

        // Ctrl+Tab wraps to the first tab and scrolls back to the start.
        rt.update(|s, tx| {
            let ev = KeyEvent { key: Key::Tab, mods: Mods::CTRL };
            assert!(app::on_key(s, &ev, tx));
        });
        pump(&mut rt, 5);
        assert_eq!(rt.state.tabs.get(rt.state.active).map(|t| t.rel.as_str()), Some(names[0].as_str()));
        let start_offset = rt.scroll_offset_f64("tabs").map(|(x, _)| x).unwrap_or(99.0);
        assert!(start_offset < 1.0, "first tab chip is revealed: {start_offset}");

        // Ctrl+Shift+Tab wraps back to the last tab.
        rt.update(|s, tx| {
            let ev = KeyEvent { key: Key::Tab, mods: Mods { shift: true, ..Mods::CTRL } };
            assert!(app::on_key(s, &ev, tx));
        });
        pump(&mut rt, 5);
        assert_eq!(rt.state.tabs.get(rt.state.active).map(|t| t.rel.as_str()), Some(names[11].as_str()));

        // Open-tabs palette lists the active group's tabs and selects one.
        rt.update(|s, tx| {
            app::run_palette_row(
                s,
                app::PaletteRow::Command {
                    id: "open-tabs",
                    label: "View: Show open tabs…",
                    shortcut: "",
                },
                tx,
            );
        });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(
            rt.state
                .palette
                .as_ref()
                .is_some_and(|p| p.kind == app::PaletteKind::OpenTabs)
        );
        let rows = app::palette_rows(&rt.state);
        assert_eq!(rows.len(), names.len());
        assert!(rows.iter().any(|r| ui::row_title(r) == names[5]));
        let row = rows
            .iter()
            .find(|r| ui::row_title(r) == names[5])
            .cloned()
            .unwrap();
        rt.update(|s, tx| app::run_palette_row(s, row, tx));
        pump(&mut rt, 4);
        assert_eq!(rt.state.tabs.get(rt.state.active).map(|t| t.rel.as_str()), Some(names[5].as_str()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tab_strip_drag_reorders_tabs() {
        let mut rt = runtime();
        let before: Vec<String> = rt.state.tabs.iter().map(|t| t.rel.clone()).collect();
        let r = rt
            .elements()
            .iter()
            .find(|e| e.key.as_deref() == Some("tab-0"))
            .map(|e| e.rect)
            .expect("tab-0");
        let (x, y) = (r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
        rt.pointer_move(x, y);
        rt.frame(1.0 / 60.0);
        rt.pointer_down(x, y);
        rt.frame(1.0 / 60.0);
        rt.pointer_move(x + 140.0, y);
        rt.frame(1.0 / 60.0);
        rt.pointer_up(x + 140.0, y);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        let after: Vec<String> = rt.state.tabs.iter().map(|t| t.rel.clone()).collect();
        assert_ne!(before, after, "dragging tab 0 right changes tab order: {after:?}");
        assert_eq!(after.len(), before.len());
        assert_eq!(after[1], before[0]);
        assert_eq!(
            rt.state.tabs.get(rt.state.active).map(|t| t.rel.clone()).as_deref(),
            Some(before[0].as_str()),
            "the dragged tab stays active"
        );
    }

    #[test]
    fn quit_guard_offers_to_save_dirty_buffers() {
        let dir = std::env::temp_dir().join(format!("tinta-quit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), "a\n").unwrap();
        let mut app = App::load(dir.clone(), Some("a.txt".to_string()));
        app.tabs[0].edit.replace_text("changed by quit test\n".to_string());
        let mut tx = rune::Tx::default();
        assert!(matches!(app::on_quit_request(&mut app, &mut tx), rune::QuitResponse::Defer));
        assert!(matches!(app.prompt.as_ref().map(|p| &p.kind), Some(app::PromptKind::Quit)));
        app.submit_prompt(&mut tx);
        assert!(!app.tabs[0].dirty());
        assert!(app.prompt.is_none());
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "changed by quit test\n");
        // Clean buffers quit immediately.
        assert!(matches!(app::on_quit_request(&mut app, &mut tx), rune::QuitResponse::Quit));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn close_window_guard_prompts_saves_or_discards_dirty_buffers() {
        let dir = std::env::temp_dir().join(format!("tinta-close-guard-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), "a\n").unwrap();
        let mut app = App::load(dir.clone(), Some("a.txt".to_string()));
        let mut tx = rune::Tx::default();
        assert!(matches!(app::on_close_request(&mut app, &mut tx), rune::CloseResponse::Close));
        app.tabs[0].edit.replace_text("changed by close test\n".to_string());
        assert!(matches!(app::on_close_request(&mut app, &mut tx), rune::CloseResponse::Defer));
        assert!(matches!(
            app.prompt.as_ref().map(|p| &p.kind),
            Some(app::PromptKind::CloseWindow)
        ));
        app.submit_prompt(&mut tx);
        assert!(app.prompt.is_none());
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "changed by close test\n");

        // Discard closes without writing, and Cancel leaves the window open.
        app.tabs[0].edit.replace_text("discard me\n".to_string());
        let mut tx2 = rune::Tx::default();
        assert!(matches!(app::on_close_request(&mut app, &mut tx2), rune::CloseResponse::Defer));
        app.prompt_key(&KeyEvent { key: Key::Escape, mods: Mods::default() }, &mut tx2);
        assert!(app.prompt.is_none());
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "changed by close test\n");
        let mut tx3 = rune::Tx::default();
        assert!(matches!(app::on_close_request(&mut app, &mut tx3), rune::CloseResponse::Defer));
        app.discard_close_window(&mut tx3);
        assert!(app.prompt.is_none(), "discard closes the prompt");
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "changed by close test\n");
        let mut rt = rune::Runtime::new(app, ui::view, (1180.0, 760.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.update(|s, tx| {
            assert!(matches!(app::on_close_request(s, tx), rune::CloseResponse::Defer));
        });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        let texts: Vec<_> = rt.elements().iter().filter_map(|e| e.text.clone()).collect();
        assert!(
            texts.iter().any(|t| t.contains("closing this window")),
            "close dialog rendered: {texts:?}"
        );
        assert!(rt.find("prompt-save").is_some() && rt.find("prompt-discard").is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn markdown_preview_loads_local_images_and_renders_math() {
        let dir = std::env::temp_dir().join(format!("tinta-mdmedia-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::copy("assets/icon.png", dir.join("pic.png")).unwrap();
        std::fs::write(
            dir.join("doc.md"),
            "# Media\n\n![Tinta icon](pic.png)\n\nInline math $x^2 + y^2$.\n\n```math\n\\frac{1}{2}\n```\n",
        )
        .unwrap();
        let mut app = App::load(dir.clone(), Some("doc.md".to_string()));
        app.tabs[0].view = app::ViewMode::Preview;
        app.dark_override = Some(true);
        let mut rt = rune::Runtime::new(app, ui::view, (1180.0, 760.0), Env::new(true, 1.0));
        rt.update(|s, _| s.set_media_waker(std::sync::Arc::new(|| {})));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
        while std::time::Instant::now() < deadline {
            rt.update(|s, tx| {
                app::poll(s, 0.016, tx);
            });
            rt.frame(1.0 / 60.0);
            if rt.state.image_store.ready_count() > 0 && rt.state.math_updates > 0 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(rt.state.image_store.ready_count() > 0, "local PNG decoded");
        assert!(rt.state.image_updates > 0, "image readiness polled");
        assert!(rt.state.math_updates > 0, "LaTeX math rendered by the math client");
        for _ in 0..3 {
            rt.frame(1.0 / 60.0);
        }
        let roles: Vec<_> = rt.elements().iter().map(|e| e.role).collect();
        assert!(roles.contains(&"image"), "rendered Markdown contains an image element: {roles:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn markdown_task_checkbox_toggles_source_and_undoes() {
        let dir = std::env::temp_dir().join(format!("tinta-task-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("todo.md"), "- [ ] first\n- [x] second\n").unwrap();
        let mut app = App::load(dir.clone(), Some("todo.md".to_string()));
        let offset = app.tabs[0].edit.text.find('[').unwrap();
        let mut tx = Tx::default();
        assert!(app.toggle_markdown_task_with_tx(offset, true, &mut tx));
        assert_eq!(app.tabs[0].edit.text, "- [x] first\n- [x] second\n");
        assert!(app.tabs[0].dirty());
        app.tabs[0].edit.undo();
        assert_eq!(app.tabs[0].edit.text, "- [ ] first\n- [x] second\n");
        assert!(!app.toggle_markdown_task_with_tx(usize::MAX, true, &mut tx));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn creating_a_branch_validates_names_and_checks_out() {
        let dir = std::env::temp_dir().join(format!("tinta-newbranch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let run = |args: &[&str]| {
            let out = test_git().arg("-C").arg(&dir).args(args).output().expect("git runs");
            assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        };
        run(&["init", "-q", "-b", "main"]);
        run(&["config", "core.autocrlf", "false"]);
        run(&["config", "user.email", "t@example.com"]);
        run(&["config", "user.name", "T"]);
        std::fs::write(dir.join("a.txt"), "a\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-q", "-m", "init"]);
        let mut app = App::load(dir.clone(), Some("a.txt".to_string()));
        assert!(!app.create_branch("bad name"));
        assert!(!app.create_branch("-evil"));
        assert!(app.create_branch("feat/polish"));
        assert_eq!(app.branch, "feat/polish");
        assert!(app.branches.iter().any(|b| b.name == "feat/polish" && b.current));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    #[cfg(unix)]
    fn lsp_diagnostics_completion_quick_fix_and_problems_ui() {
        let Some(python) = test_python() else {
            return;
        };
        let dir = std::env::temp_dir().join(format!("tinta-lsp-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let source = "fn main() {\n    let x: i32 = \"bad\";\n    x\n}\n";
        std::fs::write(dir.join("main.rs"), source).unwrap();
        let script = dir.join("fake_lsp.py");
        std::fs::write(
            &script,
            r#"import sys, json
def read_msg():
    headers = {}
    while True:
        line = sys.stdin.buffer.readline()
        if not line:
            return None
        if line in (b"\r\n", b"\n"):
            break
        k, v = line.decode().split(":", 1)
        headers[k.lower()] = v.strip()
    n = int(headers.get("content-length", "0"))
    return json.loads(sys.stdin.buffer.read(n))
def send(obj):
    b = json.dumps(obj).encode()
    sys.stdout.buffer.write(b"Content-Length: " + str(len(b)).encode() + b"\r\n\r\n" + b)
    sys.stdout.buffer.flush()
uri = None
while True:
    msg = read_msg()
    if msg is None:
        break
    method = msg.get("method")
    mid = msg.get("id")
    if method == "initialize":
        send({"jsonrpc": "2.0", "id": mid, "result": {"capabilities": {"completionProvider": {}, "codeActionProvider": True, "textDocumentSync": 1}}})
    elif method == "textDocument/didOpen":
        uri = msg["params"]["textDocument"]["uri"]
        send({"jsonrpc": "2.0", "method": "textDocument/publishDiagnostics", "params": {"uri": uri, "diagnostics": [
            {"range": {"start": {"line": 1, "character": 17}, "end": {"line": 1, "character": 22}}, "severity": 1, "source": "fake-lsp", "code": "E001", "message": "expected i32, found string"},
            {"range": {"start": {"line": 2, "character": 4}, "end": {"line": 2, "character": 5}}, "severity": 2, "source": "fake-lsp", "message": "unused binding"}
        ]}})
    elif method == "textDocument/completion":
        send({"jsonrpc": "2.0", "id": mid, "result": {"isIncomplete": False, "items": [
            {"label": "typed_fn", "kind": 3, "detail": "fn(i32) -> String", "insertText": "typed_fn($1)", "insertTextFormat": 2, "sortText": "0"},
            {"label": "typed_value", "kind": 6, "detail": "i32", "insertText": "typed_value", "sortText": "1"}
        ]}})
    elif method == "textDocument/codeAction":
        send({"jsonrpc": "2.0", "id": mid, "result": [{"title": "Replace string with 42", "kind": "quickfix", "isPreferred": True, "edit": {"changes": {uri: [{"range": {"start": {"line": 1, "character": 17}, "end": {"line": 1, "character": 22}}, "newText": "42"}]}}}]})
    elif method == "shutdown":
        send({"jsonrpc": "2.0", "id": mid, "result": None})
    elif method == "exit":
        break
"#,
        )
        .unwrap();
        let mut app = App::load(dir.clone(), Some("main.rs".to_string()));
        app.dark_override = Some(true);
        let script_arg = script.to_string_lossy().into_owned();
        app.set_lsp_server_override("rust", &python, &[script_arg.as_str()]);
        app.enable_lsp();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while std::time::Instant::now() < deadline {
            let mut tx = rune::Tx::default();
            app::poll(&mut app, 0.016, &mut tx);
            if app.lsp.is_ready("rust") && app.total_problems() == 2 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(app.lsp.is_ready("rust"), "fake language server initialized");
        assert_eq!(app.diagnostic_counts(), (1, 1, 0));
        let diags = app.diagnostics.get("main.rs").expect("diagnostics for main.rs");
        assert_eq!(diags[0].severity, lsp::Severity::Error);
        assert_eq!(diags[0].message, "expected i32, found string");
        assert_eq!(diags[1].severity, lsp::Severity::Warning);

        // F8 navigates to the first problem and selects its range.
        let mut tx = rune::Tx::default();
        assert!(app.jump_diagnostic(1, &mut tx));
        assert_eq!(app.tabs[0].edit.line_of_byte(app.tabs[0].edit.focus), 1);
        assert_eq!(app.tabs[0].edit.selected(), "\"bad\"");

        // Type-aware completion: LSP items feed the existing popup and snippet insertion.
        let line_end = app.tabs[0].edit.line_range(1).end;
        app.tabs[0].edit.set_caret(line_end);
        assert!(app.open_completion(&mut tx));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::time::Instant::now() < deadline && app.completion.is_none() {
            app::poll(&mut app, 0.016, &mut tx);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let state = app.completion.as_ref().expect("LSP completion popup");
        let typed = state.items.iter().find(|i| i.label == "typed_fn").expect("typed_fn item");
        assert_eq!(typed.detail, "fn(i32) -> String");
        assert_eq!(typed.kind, app::CompletionKind::Lsp("fn"));
        let idx = state.items.iter().position(|i| i.label == "typed_fn").unwrap();
        assert!(app.accept_completion_at(idx));
        assert!(app.tabs[0].edit.text.contains("typed_fn()"), "snippet expanded: {:?}", app.tabs[0].edit.text);

        // Quick-fix request opens the palette and applying it edits the buffer as one undo step.
        let bad = app.tabs[0].edit.text.find("\"bad\"").unwrap();
        app.tabs[0].edit.set_caret(bad);
        assert!(app.request_quick_fix(&mut tx));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::time::Instant::now() < deadline
            && app.palette.as_ref().map(|p| p.kind) != Some(app::PaletteKind::QuickFixes)
        {
            app::poll(&mut app, 0.016, &mut tx);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(app.palette.as_ref().map(|p| p.kind), Some(app::PaletteKind::QuickFixes));
        assert_eq!(app.quick_fixes.len(), 1);
        assert!(app.quick_fixes[0].preferred);
        assert_eq!(app.quick_fixes[0].title, "Replace string with 42");
        app::run_palette_selection(&mut app, &mut tx);
        assert!(app.palette.is_none());
        assert!(app.tabs[0].edit.text.contains("let x: i32 = 42;"), "edit applied: {:?}", app.tabs[0].edit.text);
        assert!(app.status.as_ref().is_some_and(|(m, _)| m.contains("Applied quick fix")));

        // Problems panel and status pill render from the diagnostics map.
        app.sidebar_open = true;
        app.sidebar_tab = app::SidebarTab::Problems;
        let mut rt = rune::Runtime::new(app, ui::view, (1180.0, 860.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.find("side-tab-problems").is_some(), "Problems tab rendered");
        assert!(rt.find("problems-panel").is_some(), "Problems panel rendered");
        assert!(rt.find("problem-main.rs-0").is_some(), "first diagnostic row rendered");
        assert!(rt.find("problem-main.rs-1").is_some(), "second diagnostic row rendered");
        assert!(rt.find("status-problems").is_some(), "status problem pill rendered");
        let texts: Vec<_> = rt.elements().iter().filter_map(|e| e.text.clone()).collect();
        assert!(texts.iter().any(|t| t.contains("expected i32, found string")), "message shown: {texts:?}");
        assert!(texts.iter().any(|t| t.contains("1 error") && t.contains("1 warning")), "summary: {texts:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn problems_and_quick_fix_scenes_render_headlessly() {
        let mut rt = runtime();
        rt.update(|s, _| scene_problems(s));
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.find("problems-panel").is_some(), "Problems panel rendered");
        assert!(rt.find("problem-src/main.rs-0").is_some(), "error row rendered");
        assert!(rt.find("status-problems").is_some(), "status problem pill rendered");
        let texts: Vec<_> = rt.elements().iter().filter_map(|e| e.text.clone()).collect();
        assert!(texts.iter().any(|t| t.contains("mismatched types")), "diagnostic message rendered: {texts:?}");
        assert!(texts.iter().any(|t| t.contains("1 error") && t.contains("2 warnings")), "summary rendered: {texts:?}");

        let mut rt = runtime();
        rt.update(|s, _| scene_quick_fix(s));
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.find("palette-card").is_some(), "quick-fix palette rendered");
        assert!(rt.find("palette-row-0").is_some(), "first quick fix rendered");
        let texts: Vec<_> = rt.elements().iter().filter_map(|e| e.text.clone()).collect();
        assert!(texts.iter().any(|t| t.contains("Wrap with PathBuf")), "quick fix title rendered: {texts:?}");
        assert!(texts.iter().any(|t| t == "preferred"), "preferred marker rendered: {texts:?}");
    }

    #[test]
    #[cfg(unix)]
    fn lsp_document_formatting_shortcut_undo_stale_and_errors() {
        let Some(python) = test_python() else {
            return;
        };
        let dir = std::env::temp_dir().join(format!("tinta-lsp-format-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let source = "fn main(){let x=1;// 😀\n}\n";
        let formatted = "fn main() {\n    let x = 1; // 😀\n}\n";
        std::fs::write(dir.join("main.rs"), source).unwrap();
        let script = dir.join("fake_lsp_format.py");
        std::fs::write(
            &script,
            r#"import sys, json
def read_msg():
    headers = {}
    while True:
        line = sys.stdin.buffer.readline()
        if not line:
            return None
        if line in (b"\r\n", b"\n"):
            break
        k, v = line.decode().split(":", 1)
        headers[k.lower()] = v.strip()
    n = int(headers.get("content-length", "0"))
    return json.loads(sys.stdin.buffer.read(n))
def send(obj):
    b = json.dumps(obj).encode()
    sys.stdout.buffer.write(b"Content-Length: " + str(len(b)).encode() + b"\r\n\r\n" + b)
    sys.stdout.buffer.flush()
current = ""
while True:
    msg = read_msg()
    if msg is None:
        break
    method = msg.get("method")
    mid = msg.get("id")
    params = msg.get("params") or {}
    if method == "initialize":
        send({"jsonrpc": "2.0", "id": mid, "result": {"capabilities": {"documentFormattingProvider": True, "textDocumentSync": 1}}})
    elif method == "textDocument/didOpen":
        current = params["textDocument"]["text"]
    elif method == "textDocument/didChange":
        changes = params.get("contentChanges", [])
        if changes:
            current = changes[-1].get("text", current)
    elif method == "textDocument/formatting":
        opts = params.get("options", {})
        if opts.get("tabSize") != 4 or opts.get("insertSpaces") is not True:
            send({"jsonrpc": "2.0", "id": mid, "error": {"code": -32602, "message": "bad options"}})
        elif "FAIL_FORMAT" in current:
            send({"jsonrpc": "2.0", "id": mid, "error": {"code": -32603, "message": "format boom"}})
        elif "NO_CHANGES" in current:
            send({"jsonrpc": "2.0", "id": mid, "result": []})
        else:
            lines = current.split("\n")
            end_line = len(lines) - 1
            end_char = len(lines[-1].encode("utf-16-le")) // 2
            send({"jsonrpc": "2.0", "id": mid, "result": [{"range": {"start": {"line": 0, "character": 0}, "end": {"line": end_line, "character": end_char}}, "newText": "fn main() {\n    let x = 1; // 😀\n}\n"}]})
    elif method == "shutdown":
        send({"jsonrpc": "2.0", "id": mid, "result": None})
    elif method == "exit":
        break
"#,
        )
        .unwrap();
        let mut app = App::load(dir.clone(), Some("main.rs".to_string()));
        app.dark_override = Some(true);
        let script_arg = script.to_string_lossy().into_owned();
        app.set_lsp_server_override("rust", &python, &[script_arg.as_str()]);
        app.enable_lsp();
        let mut tx = rune::Tx::default();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while std::time::Instant::now() < deadline && !app.lsp.is_ready("rust") {
            app::poll(&mut app, 0.016, &mut tx);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(app.lsp.is_ready("rust"), "fake formatter initialized");
        // Let didOpen reach the fake server before requesting.
        app::poll(&mut app, 0.016, &mut tx);
        let wait_format = |app: &mut App, tx: &mut Tx| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while std::time::Instant::now() < deadline && app.formatting_in_flight() {
                app::poll(app, 0.016, tx);
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            assert!(!app.formatting_in_flight(), "formatting response delivered");
        };

        // Caret on line 0 is preserved at its line after whole-document replacement.
        let caret = app.tabs[0].edit.text.find("let x").unwrap();
        app.tabs[0].edit.set_caret(caret);
        app::run_palette_row(
            &mut app,
            app::PaletteRow::Command {
                id: "format-document",
                label: "Editor: Format document",
                shortcut: "⇧⌥⌘F",
            },
            &mut tx,
        );
        assert!(app.formatting_in_flight(), "formatting request tracked");
        wait_format(&mut app, &mut tx);
        assert_eq!(app.tabs[0].edit.text, formatted, "server edits applied");
        assert_eq!(app.tabs[0].edit.line_of_byte(app.tabs[0].edit.focus), 0, "caret stays on its line");
        assert!(app.tabs[0].dirty(), "formatted buffer stays dirty until saved");
        assert_eq!(std::fs::read_to_string(dir.join("main.rs")).unwrap(), source, "formatting does not write disk");
        assert!(app.status.as_ref().is_some_and(|(m, _)| m.contains("Formatted main.rs")));
        app.tabs[0].edit.undo();
        assert_eq!(app.tabs[0].edit.text, source, "one undo restores pre-format text");
        assert!(!app.tabs[0].dirty(), "undo returns to saved state");
        app.lsp_document_changed(app::GroupId::Left);

        // Shift+Option+Cmd+F shortcut (and plain Text alt+shift fallback) formats.
        let format_key = KeyEvent {
            key: Key::Command('f'),
            mods: Mods { cmd: true, alt: true, shift: true, ..Mods::default() },
        };
        assert!(app::on_key(&mut app, &format_key, &mut tx), "format shortcut handled");
        wait_format(&mut app, &mut tx);
        assert_eq!(app.tabs[0].edit.text, formatted);
        app.tabs[0].edit.undo();
        app.lsp_document_changed(app::GroupId::Left);
        let alt_f = KeyEvent {
            key: Key::Text("F".into()),
            mods: Mods { alt: true, shift: true, ..Mods::default() },
        };
        assert!(app::on_key(&mut app, &alt_f, &mut tx), "plain Alt+Shift+F handled");
        wait_format(&mut app, &mut tx);
        assert_eq!(app.tabs[0].edit.text, formatted);
        app.tabs[0].edit.undo();
        app.lsp_document_changed(app::GroupId::Left);

        // Editing while a request is in flight cancels it and leaves the typed text intact.
        assert!(app.format_document(&mut tx));
        app.tabs[0].edit.replace_text("changed mid-format\n".to_string());
        wait_format(&mut app, &mut tx);
        assert_eq!(app.tabs[0].edit.text, "changed mid-format\n", "stale result not applied");
        app.tabs[0].edit.replace_text(source.to_string());
        app.lsp_document_changed(app::GroupId::Left);
        // A direct buffer mutation without lsp_document_changed is still caught by fingerprint.
        assert!(app.format_document(&mut tx));
        app.tabs[0].edit.replace_text("changed without notification\n".to_string());
        wait_format(&mut app, &mut tx);
        assert_eq!(app.tabs[0].edit.text, "changed without notification\n");
        assert!(
            app.status.as_ref().is_some_and(|(m, _)| m.contains("discarded")),
            "stale format message: {:?}",
            app.status
        );
        app.tabs[0].edit.replace_text(source.to_string());
        app.lsp_document_changed(app::GroupId::Left);

        // Server errors surface and leave the buffer untouched.
        app.tabs[0].edit.replace_text("FAIL_FORMAT\n".to_string());
        app.lsp_document_changed(app::GroupId::Left);
        assert!(app.format_document(&mut tx));
        wait_format(&mut app, &mut tx);
        assert_eq!(app.tabs[0].edit.text, "FAIL_FORMAT\n");
        assert!(
            app.status.as_ref().is_some_and(|(m, _)| m.contains("Formatting failed: format boom")),
            "format error status: {:?}",
            app.status
        );

        // Empty/null result reports no changes without touching the buffer.
        app.tabs[0].edit.replace_text("NO_CHANGES\n".to_string());
        app.lsp_document_changed(app::GroupId::Left);
        assert!(app.format_document(&mut tx));
        wait_format(&mut app, &mut tx);
        assert_eq!(app.tabs[0].edit.text, "NO_CHANGES\n");
        assert!(app.status.as_ref().is_some_and(|(m, _)| m.contains("No formatting changes")));

        // Non-code files report the missing language server.
        app.tabs[0].rel = "README.md".to_string();
        assert!(!app.format_document(&mut tx));
        assert!(app.status.as_ref().is_some_and(|(m, _)| m.contains("No language server")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn external_formatter_adapters_format_async_and_report_failures() {
        let Some(python) = test_python() else {
            return;
        };
        let dir = std::env::temp_dir().join(format!("tinta-ext-format-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("hello.py"), "x=1\r\n").unwrap();
        let script = dir.join("fake_formatter.py");
        std::fs::write(
            &script,
            r#"import sys, time
if sys.argv[1:] != ["--stdin-filename", "hello.py"]:
    sys.stderr.write("bad args: " + repr(sys.argv[1:]) + "\n")
    sys.exit(2)
text = sys.stdin.read()
if "FAIL_FMT" in text:
    sys.stderr.write("syntax error line 2\n")
    sys.exit(1)
if "EMPTY_OUT" in text:
    sys.exit(0)
if "SLEEP_FMT" in text:
    time.sleep(0.15)
sys.stdout.write(text.replace("x=1", "x = 1"))
"#,
        )
        .unwrap();
        let script_arg = script.to_string_lossy().into_owned();
        let mut app = App::load(dir.clone(), Some("hello.py".to_string()));
        app.set_formatter_override(
            "py",
            &python,
            &[script_arg.as_str(), "--stdin-filename", "{file}"],
        );
        let mut tx = Tx::default();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let wait_format = |app: &mut App, tx: &mut Tx| {
            while std::time::Instant::now() < deadline && app.formatting_in_flight() {
                app::poll(app, 0.016, tx);
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            assert!(!app.formatting_in_flight(), "external formatter finished");
        };

        // Synchronous path (no runtime waker): CRLF preserved, `{file}` substituted, disk untouched.
        assert!(app.format_document(&mut tx));
        assert_eq!(app.tabs[0].edit.text, "x = 1\r\n");
        assert!(app.tabs[0].dirty());
        assert_eq!(std::fs::read_to_string(dir.join("hello.py")).unwrap(), "x=1\r\n");
        assert!(app.status.as_ref().is_some_and(|(m, _)| m.contains("Formatted hello.py")));
        app.tabs[0].edit.undo();
        assert_eq!(app.tabs[0].edit.text, "x=1\r\n", "formatting is one undo step");

        // Async path through a worker thread and poll drain.
        app.set_format_waker(std::sync::Arc::new(|| {}));
        assert!(app.format_document(&mut tx));
        assert!(app.formatting_in_flight());
        wait_format(&mut app, &mut tx);
        assert_eq!(app.tabs[0].edit.text, "x = 1\r\n");
        app.tabs[0].edit.undo();
        app.lsp_document_changed(app::GroupId::Left);

        // Stale async result is discarded when the buffer changed without notification.
        app.tabs[0].edit.replace_text("SLEEP_FMT\r\n".to_string());
        assert!(app.format_document(&mut tx));
        app.tabs[0].edit.replace_text("edited while formatting\n".to_string());
        wait_format(&mut app, &mut tx);
        assert_eq!(app.tabs[0].edit.text, "edited while formatting\n");
        assert!(app.status.as_ref().is_some_and(|(m, _)| m.contains("discarded")), "status: {:?}", app.status);

        // Formatter failure reports stderr and leaves the buffer untouched.
        app.tabs[0].edit.replace_text("FAIL_FMT\r\n".to_string());
        app.lsp_document_changed(app::GroupId::Left);
        assert!(app.format_document(&mut tx));
        wait_format(&mut app, &mut tx);
        assert_eq!(app.tabs[0].edit.text, "FAIL_FMT\r\n");
        assert!(
            app.status.as_ref().is_some_and(|(m, _)| m.contains("syntax error line 2")),
            "error status: {:?}",
            app.status
        );

        // Empty stdout from a non-empty input is an error.
        app.tabs[0].edit.replace_text("EMPTY_OUT\r\n".to_string());
        app.lsp_document_changed(app::GroupId::Left);
        assert!(app.format_document(&mut tx));
        wait_format(&mut app, &mut tx);
        assert_eq!(app.tabs[0].edit.text, "EMPTY_OUT\r\n");
        assert!(
            app.status.as_ref().is_some_and(|(m, _)| m.contains("produced no output")),
            "error status: {:?}",
            app.status
        );

        // Built-in JSON formatting still wins over an external override for .json.
        std::fs::write(dir.join("data.json"), "{\"a\":1}\n").unwrap();
        app.set_formatter_override("json", &python, &[script_arg.as_str()]);
        app.open_file("data.json");
        assert!(app.format_document(&mut tx));
        assert_eq!(app.tabs[app.active].edit.text, "{\n    \"a\": 1\n}\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn formatting_scene_renders_command_setting() {
        let mut rt = runtime();
        rt.update(|s, _| scene_formatting(s));
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.find("palette-card").is_some(), "command palette rendered");
        let texts: Vec<_> = rt.elements().iter().filter_map(|e| e.text.clone()).collect();
        let joined = texts.join(" ");
        assert!(joined.contains("Format document"), "format command visible: {joined:?}");
        assert!(
            joined.contains(&ui::key_label("⇧⌥⌘F")),
            "format shortcut visible: {joined:?}"
        );
        assert!(joined.contains("Formatted src/main.rs"), "formatted status visible: {joined:?}");
    }

    #[test]
    fn lsp_definition_references_navigation_palette_and_stale_discard() {
        let Some(python) = test_python() else {
            return;
        };
        let dir = std::env::temp_dir().join(format!("tinta-lsp-nav-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let main_src = "fn main() {\n    let old_name = 1;\n    println!(\"{old_name}\");\n}\n";
        let lib_src = "pub fn old_name() -> i32 { 1 }\n";
        std::fs::write(dir.join("main.rs"), main_src).unwrap();
        std::fs::write(dir.join("lib.rs"), lib_src).unwrap();
        std::fs::write(dir.join("other.rs"), "fn other() {}\n").unwrap();
        let script = dir.join("fake_lsp_nav.py");
        std::fs::write(
            &script,
            r#"import sys, json
def read_msg():
    headers = {}
    while True:
        line = sys.stdin.buffer.readline()
        if not line:
            return None
        if line in (b"\r\n", b"\n"):
            break
        k, v = line.decode().split(":", 1)
        headers[k.lower()] = v.strip()
    n = int(headers.get("content-length", "0"))
    return json.loads(sys.stdin.buffer.read(n))
def send(obj):
    b = json.dumps(obj).encode()
    sys.stdout.buffer.write(b"Content-Length: " + str(len(b)).encode() + b"\r\n\r\n" + b)
    sys.stdout.buffer.flush()
main_uri = None
while True:
    msg = read_msg()
    if msg is None:
        break
    method = msg.get("method")
    mid = msg.get("id")
    params = msg.get("params") or {}
    if method == "initialize":
        send({"jsonrpc": "2.0", "id": mid, "result": {"capabilities": {"definitionProvider": True, "referencesProvider": True, "textDocumentSync": 1}}})
    elif method == "textDocument/didOpen":
        uri = params["textDocument"]["uri"]
        if main_uri is None or uri.endswith("/main.rs"):
            main_uri = uri
    elif method == "textDocument/definition":
        line = params["position"]["line"]
        if line == 0:
            send({"jsonrpc": "2.0", "id": mid, "result": None})
        else:
            base = main_uri.rsplit("/", 1)[0]
            send({"jsonrpc": "2.0", "id": mid, "result": {
                "uri": base + "/lib.rs",
                "range": {"start": {"line": 0, "character": 7}, "end": {"line": 0, "character": 15}}
            }})
    elif method == "textDocument/references":
        base = main_uri.rsplit("/", 1)[0]
        refs = params.get("context", {})
        if refs.get("includeDeclaration") is not True:
            send({"jsonrpc": "2.0", "id": mid, "error": {"code": -32602, "message": "missing declaration"}})
        else:
            send({"jsonrpc": "2.0", "id": mid, "result": [
                {"uri": main_uri, "range": {"start": {"line": 1, "character": 8}, "end": {"line": 1, "character": 16}}},
                {"uri": base + "/lib.rs", "range": {"start": {"line": 0, "character": 7}, "end": {"line": 0, "character": 15}}}
            ]})
    elif method in ("textDocument/typeDefinition", "textDocument/implementation", "textDocument/declaration"):
        base = main_uri.rsplit("/", 1)[0]
        send({"jsonrpc": "2.0", "id": mid, "result": {"uri": base + "/lib.rs", "range": {"start": {"line": 0, "character": 7}, "end": {"line": 0, "character": 15}}}})
    elif method == "textDocument/documentSymbol":
        uri = params["textDocument"]["uri"]
        if uri.endswith("other.rs"):
            send({"jsonrpc": "2.0", "id": mid, "result": []})
        else:
            send({"jsonrpc": "2.0", "id": mid, "result": [
                {"name": "ServerSymbol", "kind": 12,
                 "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 10}},
                 "selectionRange": {"start": {"line": 0, "character": 3}, "end": {"line": 0, "character": 8}},
                 "children": [
                     {"name": "NestedSymbol", "kind": 6,
                      "range": {"start": {"line": 1, "character": 0}, "end": {"line": 1, "character": 12}},
                      "selectionRange": {"start": {"line": 1, "character": 4}, "end": {"line": 1, "character": 8}}}
                 ]}
            ]})
    elif method == "textDocument/codeAction":
        only = (params.get("context") or {}).get("only") or []
        if "source.organizeImports" in only:
            send({"jsonrpc": "2.0", "id": mid, "result": [
                {"title": "Organize imports", "kind": "source.organizeImports", "edit": {"changes": {main_uri: [
                    {"range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 0}}, "newText": "// organized\n"}
                ]}}}
            ]})
        elif "source" in only:
            send({"jsonrpc": "2.0", "id": mid, "result": [
                {"title": "Server source action", "kind": "source.refactor", "edit": {"changes": {main_uri: [
                    {"range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 0}}, "newText": "// refactored\n"}
                ]}}}
            ]})
        else:
            send({"jsonrpc": "2.0", "id": mid, "result": []})
    elif method == "workspace/symbol":
        base = main_uri.rsplit("/", 1)[0]
        send({"jsonrpc": "2.0", "id": mid, "result": [
            {"name": "WorkspaceFn", "kind": 12, "location": {"uri": base + "/lib.rs", "range": {"start": {"line": 0, "character": 7}, "end": {"line": 0, "character": 15}}}},
            {"name": "MainFn", "kind": 12, "location": {"uri": main_uri, "range": {"start": {"line": 2, "character": 4}, "end": {"line": 2, "character": 8}}}}
        ]})
    elif method == "shutdown":
        send({"jsonrpc": "2.0", "id": mid, "result": None})
    elif method == "exit":
        break
"#,
        )
        .unwrap();
        let mut app = App::load(dir.clone(), Some("main.rs".to_string()));
        app.dark_override = Some(true);
        let script_arg = script.to_string_lossy().into_owned();
        app.set_lsp_server_override("rust", &python, &[script_arg.as_str()]);
        app.enable_lsp();
        let mut tx = rune::Tx::default();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while std::time::Instant::now() < deadline && !app.lsp.is_ready("rust") {
            app::poll(&mut app, 0.016, &mut tx);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(app.lsp.is_ready("rust"), "fake navigation server initialized");
        app::poll(&mut app, 0.016, &mut tx);

        let old_pos = app.tabs[0].edit.text.find("old_name").unwrap();
        app.tabs[0].edit.set_caret(old_pos + 2);
        let f12 = KeyEvent { key: Key::Function(12), mods: Mods::default() };
        assert!(app::on_key(&mut app, &f12, &mut tx), "F12 handled");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::time::Instant::now() < deadline
            && app.active_tab().map(|t| t.rel.as_str()) != Some("lib.rs")
        {
            app::poll(&mut app, 0.016, &mut tx);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(app.active_tab().map(|t| t.rel.as_str()), Some("lib.rs"), "definition opened lib.rs");
        let byte = crate::lsp::position_to_byte(
            &app.tabs[app.active].edit.text,
            crate::lsp::Position { line: 0, character: 7 },
        );
        assert_eq!(app.tabs[app.active].edit.focus, byte, "caret lands on definition");
        assert!(
            app.status.as_ref().is_some_and(|(m, _)| m.contains("lib.rs:1:8")),
            "definition status: {:?}",
            app.status
        );

        // Shift+F12 opens a location palette for multiple references, then navigates.
        app.open_file("main.rs");
        let old_pos = app.tabs[app.active].edit.text.find("old_name").unwrap();
        app.tabs[app.active].edit.set_caret(old_pos + 2);
        let shift_f12 = KeyEvent {
            key: Key::Function(12),
            mods: Mods { shift: true, ..Mods::default() },
        };
        assert!(app::on_key(&mut app, &shift_f12, &mut tx), "Shift+F12 handled");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::time::Instant::now() < deadline
            && !app
                .palette
                .as_ref()
                .is_some_and(|p| p.kind == app::PaletteKind::Locations)
        {
            app::poll(&mut app, 0.016, &mut tx);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(
            app.palette
                .as_ref()
                .is_some_and(|p| p.kind == app::PaletteKind::Locations),
            "references open location palette"
        );
        let rows = app::palette_rows(&app);
        assert_eq!(rows.len(), 2, "two references listed");
        let lib_row = rows
            .iter()
            .find(|r| ui::row_title(r).starts_with("lib.rs:1:8"))
            .cloned()
            .expect("lib.rs reference row");
        app::run_palette_row(&mut app, lib_row, &mut tx);
        assert_eq!(app.active_tab().map(|t| t.rel.as_str()), Some("lib.rs"));
        assert_eq!(app.tabs[app.active].edit.focus, byte);

        // Type definition and implementation commands reuse the same navigation pipeline.
        assert!(app::COMMANDS.iter().any(|c| c.id == "go-type-definition"));
        assert!(app::COMMANDS.iter().any(|c| c.id == "go-implementation"));
        app.open_file("main.rs");
        let old_pos = app.tabs[app.active].edit.text.find("old_name").unwrap();
        app.tabs[app.active].edit.set_caret(old_pos + 2);
        assert!(app.go_to_type_definition_at_caret(&mut tx), "type definition request sent");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::time::Instant::now() < deadline
            && app.active_tab().map(|t| t.rel.as_str()) != Some("lib.rs")
        {
            app::poll(&mut app, 0.016, &mut tx);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(app.active_tab().map(|t| t.rel.as_str()), Some("lib.rs"), "type definition opened lib.rs");
        app.open_file("main.rs");
        let old_pos = app.tabs[app.active].edit.text.find("old_name").unwrap();
        app.tabs[app.active].edit.set_caret(old_pos + 2);
        assert!(app::COMMANDS.iter().any(|c| c.id == "go-declaration"));
        app.open_file("main.rs");
        let old_pos = app.tabs[app.active].edit.text.find("old_name").unwrap();
        app.tabs[app.active].edit.set_caret(old_pos + 2);
        assert!(app.go_to_declaration_at_caret(&mut tx), "declaration request sent");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::time::Instant::now() < deadline
            && app.active_tab().map(|t| t.rel.as_str()) != Some("lib.rs")
        {
            app::poll(&mut app, 0.016, &mut tx);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(app.active_tab().map(|t| t.rel.as_str()), Some("lib.rs"), "declaration opened lib.rs");
        app.open_file("main.rs");
        let old_pos = app.tabs[app.active].edit.text.find("old_name").unwrap();
        app.tabs[app.active].edit.set_caret(old_pos + 2);
        assert!(app.go_to_implementation_at_caret(&mut tx), "implementation request sent");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::time::Instant::now() < deadline
            && app.active_tab().map(|t| t.rel.as_str()) != Some("lib.rs")
        {
            app::poll(&mut app, 0.016, &mut tx);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(app.active_tab().map(|t| t.rel.as_str()), Some("lib.rs"), "implementation opened lib.rs");

        // Server-backed document symbols upgrade the palette; an empty response keeps heuristics.
        app.close_palette(&mut tx);
        app.open_file("main.rs");
        app.open_symbol_palette(&mut tx);
        assert!(app.palette.as_ref().is_some_and(|p| p.kind == app::PaletteKind::Symbols));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::time::Instant::now() < deadline
            && !app.symbols.iter().any(|s| s.name == "ServerSymbol")
        {
            app::poll(&mut app, 0.016, &mut tx);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(
            app.symbols.iter().any(|s| s.name == "ServerSymbol" && s.kind.label() == "fn"),
            "server document symbol loaded: {:?}",
            app.symbols
        );
        assert!(
            app.symbols.iter().any(|s| s.name == "NestedSymbol" && s.kind.label() == "method"),
            "nested server symbol flattened with kind mapping"
        );
        assert!(app.status.as_ref().is_some_and(|(m, _)| m.contains("from language server")));
        app.close_palette(&mut tx);
        app.open_file("other.rs");
        app.open_symbol_palette(&mut tx);
        assert!(app.symbols.iter().any(|s| s.name == "other"), "heuristic symbols shown immediately");
        for _ in 0..40 {
            app::poll(&mut app, 0.016, &mut tx);
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert!(
            app.symbols.iter().any(|s| s.name == "other"),
            "empty server documentSymbol response keeps heuristic fallback"
        );
        app.close_palette(&mut tx);

        // Server-backed workspace symbols replace heuristic hits when the server answers.
        app.open_file("main.rs");
        app.open_workspace_symbol_palette(&mut tx);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::time::Instant::now() < deadline
            && !app.workspace_symbols.iter().any(|h| h.symbol.name == "WorkspaceFn")
        {
            app::poll(&mut app, 0.016, &mut tx);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(
            app.workspace_symbols.iter().any(|h| h.rel == "lib.rs" && h.symbol.name == "WorkspaceFn"),
            "workspace symbol from server: {:?}",
            app.workspace_symbols
        );
        assert!(app.workspace_symbols.iter().any(|h| h.rel == "main.rs" && h.symbol.name == "MainFn"));
        assert!(
            !app.workspace_symbols.iter().any(|h| h.symbol.name == "old_name"),
            "server workspace symbols replace heuristic ones"
        );
        assert!(app.status.as_ref().is_some_and(|(m, _)| m.contains("workspace symbols from language server")));
        app.close_palette(&mut tx);

        // Server-backed organize-imports refactor action applies its workspace edit.
        app.close_palette(&mut tx);
        app.open_file("main.rs");
        assert!(app::COMMANDS.iter().any(|c| c.id == "organize-imports"));
        assert!(app.organize_imports(&mut tx), "organize imports request sent");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::time::Instant::now() < deadline
            && !app.palette.as_ref().is_some_and(|p| p.kind == app::PaletteKind::QuickFixes)
        {
            app::poll(&mut app, 0.016, &mut tx);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(
            app.palette.as_ref().is_some_and(|p| p.kind == app::PaletteKind::QuickFixes),
            "organize imports opens the code action palette"
        );
        assert!(app.quick_fixes.iter().any(|a| a.title == "Organize imports"));
        assert!(app.apply_quick_fix(0, &mut tx), "organize imports action applied");
        assert!(app.tabs[app.active].edit.text.starts_with("// organized\n"));
        app.tabs[app.active].edit.undo();
        app.close_palette(&mut tx);

        // Generic server source actions open in the code-action palette and apply their edits.
        app.open_file("main.rs");
        assert!(app::COMMANDS.iter().any(|c| c.id == "source-actions"));
        assert!(app.source_actions(&mut tx), "source actions request sent");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::time::Instant::now() < deadline
            && !app.quick_fixes.iter().any(|a| a.title == "Server source action")
        {
            app::poll(&mut app, 0.016, &mut tx);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(app.quick_fixes.iter().any(|a| a.title == "Server source action"));
        assert!(app.palette.as_ref().is_some_and(|p| p.kind == app::PaletteKind::QuickFixes));
        assert!(app.apply_quick_fix(0, &mut tx), "source action applied");
        assert!(app.tabs[app.active].edit.text.starts_with("// refactored\n"));
        assert!(app.status.as_ref().is_some_and(|(m, _)| m.contains("Applied source action")));
        app.tabs[app.active].edit.undo();
        app.close_palette(&mut tx);

        // Switching tabs while a request is in flight still accepts the response for its file.
        app.open_file("main.rs");
        let old_pos = app.tabs[app.active].edit.text.find("old_name").unwrap();
        app.tabs[app.active].edit.set_caret(old_pos + 2);
        assert!(app.go_to_definition_at_caret(&mut tx));
        app.open_file("other.rs");
        assert_eq!(app.active_tab().map(|t| t.rel.as_str()), Some("other.rs"));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::time::Instant::now() < deadline
            && app.active_tab().map(|t| t.rel.as_str()) != Some("lib.rs")
        {
            app::poll(&mut app, 0.016, &mut tx);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(app.active_tab().map(|t| t.rel.as_str()), Some("lib.rs"));
        assert!(app.status.as_ref().is_some_and(|(m, _)| m.contains("lib.rs:1:8")));

        // No definition reports a status and keeps the current tab.
        app.open_file("main.rs");
        app.tabs[app.active].edit.set_caret(0);
        assert!(app.go_to_definition_at_caret(&mut tx));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::time::Instant::now() < deadline
            && !app
                .status
                .as_ref()
                .is_some_and(|(m, _)| m.contains("No definition found"))
        {
            app::poll(&mut app, 0.016, &mut tx);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(app.active_tab().map(|t| t.rel.as_str()), Some("main.rs"));

        // A response for a buffer edited before delivery is discarded.
        let old_pos = app.tabs[app.active].edit.text.find("old_name").unwrap();
        app.tabs[app.active].edit.set_caret(old_pos + 2);
        assert!(app.go_to_definition_at_caret(&mut tx));
        app.tabs[app.active].edit.replace_text("edited while navigating\n".to_string());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::time::Instant::now() < deadline
            && !app
                .status
                .as_ref()
                .is_some_and(|(m, _)| m.contains("discarded"))
        {
            app::poll(&mut app, 0.016, &mut tx);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(app.active_tab().map(|t| t.rel.as_str()), Some("main.rs"), "stale result did not navigate");
        assert!(
            app.status.as_ref().is_some_and(|(m, _)| m.contains("discarded")),
            "stale result feedback: {:?}",
            app.status
        );

        // Non-code files report the missing language server.
        app.tabs[app.active].rel = "README.md".to_string();
        assert!(!app.go_to_definition_at_caret(&mut tx));
        assert!(app.status.as_ref().is_some_and(|(m, _)| m.contains("No language server")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    #[cfg(unix)]
    fn lsp_hover_and_cross_file_rename() {
        let Some(python) = test_python() else {
            return;
        };
        let dir = std::env::temp_dir().join(format!("tinta-lsp-rename-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let main_src = "fn main() {\n    let old_name = 1;\n    println!(\"{old_name}\");\n}\n";
        let lib_src = "pub fn old_name() -> i32 { 1 }\n";
        std::fs::write(dir.join("main.rs"), main_src).unwrap();
        std::fs::write(dir.join("lib.rs"), lib_src).unwrap();
        let script = dir.join("fake_lsp_hover.py");
        std::fs::write(
            &script,
            r#"import sys, json
def read_msg():
    headers = {}
    while True:
        line = sys.stdin.buffer.readline()
        if not line:
            return None
        if line in (b"\r\n", b"\n"):
            break
        k, v = line.decode().split(":", 1)
        headers[k.lower()] = v.strip()
    n = int(headers.get("content-length", "0"))
    return json.loads(sys.stdin.buffer.read(n))
def send(obj):
    b = json.dumps(obj).encode()
    sys.stdout.buffer.write(b"Content-Length: " + str(len(b)).encode() + b"\r\n\r\n" + b)
    sys.stdout.buffer.flush()
main_uri = None
while True:
    msg = read_msg()
    if msg is None:
        break
    method = msg.get("method")
    mid = msg.get("id")
    if method == "initialize":
        send({"jsonrpc": "2.0", "id": mid, "result": {"capabilities": {"hoverProvider": True, "renameProvider": {"prepareProvider": True}}}})
    elif method == "textDocument/didOpen":
        main_uri = msg["params"]["textDocument"]["uri"]
    elif method == "textDocument/hover":
        send({"jsonrpc": "2.0", "id": mid, "result": {"contents": {"kind": "markdown", "value": "```rust\nfn old_name() -> i32\n```\n\n**old_name** — returns a value."}, "range": {"start": {"line": 1, "character": 8}, "end": {"line": 1, "character": 16}}}})
    elif method == "textDocument/prepareRename":
        send({"jsonrpc": "2.0", "id": mid, "result": {"range": {"start": {"line": 1, "character": 8}, "end": {"line": 1, "character": 16}}, "placeholder": "old_name"}})
    elif method == "textDocument/rename":
        base = main_uri.rsplit("/", 1)[0]
        lib_uri = base + "/lib.rs"
        send({"jsonrpc": "2.0", "id": mid, "result": {"changes": {
            main_uri: [
                {"range": {"start": {"line": 1, "character": 8}, "end": {"line": 1, "character": 16}}, "newText": "new_name"},
                {"range": {"start": {"line": 2, "character": 15}, "end": {"line": 2, "character": 23}}, "newText": "new_name"}
            ],
            lib_uri: [
                {"range": {"start": {"line": 0, "character": 7}, "end": {"line": 0, "character": 15}}, "newText": "new_name"}
            ]
        }}})
    elif method == "shutdown":
        send({"jsonrpc": "2.0", "id": mid, "result": None})
    elif method == "exit":
        break
"#,
        )
        .unwrap();
        let mut app = App::load(dir.clone(), Some("main.rs".to_string()));
        app.dark_override = Some(true);
        let script_arg = script.to_string_lossy().into_owned();
        app.set_lsp_server_override("rust", &python, &[script_arg.as_str()]);
        app.enable_lsp();
        let mut tx = rune::Tx::default();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while std::time::Instant::now() < deadline && !app.lsp.is_ready("rust") {
            app::poll(&mut app, 0.016, &mut tx);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(app.lsp.is_ready("rust"), "fake language server initialized");

        // Cmd+I hover requests Markdown from the server.
        let old_pos = app.tabs[0].edit.text.find("old_name").unwrap();
        app.tabs[0].edit.set_caret(old_pos + 2);
        let hover_key = KeyEvent { key: Key::Command('i'), mods: Mods::CMD };
        assert!(app::on_key(&mut app, &hover_key, &mut tx), "Cmd+I handled");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::time::Instant::now() < deadline && app.hover.is_none() {
            app::poll(&mut app, 0.016, &mut tx);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let hover = app.hover.as_ref().expect("hover card populated");
        assert!(hover.markdown.contains("fn old_name() -> i32"), "hover markdown: {}", hover.markdown);
        assert!(hover.markdown.contains("returns a value"));
        assert!(hover.range.is_some());
        assert!(hover.sticky);

        // A forward-selected identifier still prepares rename instead of being discarded.
        app.tabs[0]
            .edit
            .set_selection(old_pos, old_pos + "old_name".len());
        app.open_rename_symbol_prompt(&mut tx);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::time::Instant::now() < deadline && app.prompt.is_none() {
            app::poll(&mut app, 0.016, &mut tx);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(
            matches!(app.prompt.as_ref().map(|p| &p.kind), Some(app::PromptKind::RenameSymbol { old }) if old == "old_name"),
            "selected identifier prepares rename"
        );
        app.cancel_prompt(&mut tx);

        // PrepareRename opens the prompt; submitting Rename applies workspace edits across files.
        app.tabs[0].edit.set_caret(old_pos + 2);
        app.open_rename_symbol_prompt(&mut tx);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::time::Instant::now() < deadline && app.prompt.is_none() {
            app::poll(&mut app, 0.016, &mut tx);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let prompt = app.prompt.as_ref().expect("rename prompt opened");
        assert!(matches!(&prompt.kind, app::PromptKind::RenameSymbol { old } if old == "old_name"));
        assert_eq!(prompt.input.text, "old_name");
        assert!(app.rename_lsp.is_some(), "LSP rename context active");
        app.prompt.as_mut().unwrap().input.replace_text("new_name".to_string());
        app.submit_prompt(&mut tx);
        assert!(app.prompt.is_none());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::time::Instant::now() < deadline && app.renaming_in_flight() {
            app::poll(&mut app, 0.016, &mut tx);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(!app.renaming_in_flight(), "rename response delivered");
        assert!(app.tabs[0].edit.text.contains("let new_name = 1;"), "open buffer edited: {:?}", app.tabs[0].edit.text);
        assert!(app.tabs[0].edit.text.contains("println!(\"{new_name}\");"));
        assert!(app.tabs[0].dirty());
        assert_eq!(std::fs::read_to_string(dir.join("lib.rs")).unwrap(), "pub fn new_name() -> i32 { 1 }\n");
        assert!(
            app.status.as_ref().is_some_and(|(m, _)| m.contains("Renamed old_name") && m.contains("2 files")),
            "status: {:?}",
            app.status
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn markdown_links_open_external_urls_from_hover_and_preview() {
        const DOCS: &str = "https://developer.mozilla.org/en-US/docs/Web/API/Storage/setItem";
        let mut rt = runtime();
        rt.update(|s, _| {
            scene_hover(s);
            if let Some(hover) = s.hover.as_mut() {
                hover.markdown =
                    format!("Sets a storage item.\n\n[MDN Reference]({DOCS})\n\n[Local doc](notes.md)\n");
            }
        });
        for _ in 0..3 {
            rt.frame(1.0 / 60.0);
        }
        assert!(
            rt.elements()
                .iter()
                .any(|e| e.role == "link" && e.label.as_deref() == Some("MDN Reference")),
            "hover documentation link rendered as a link"
        );
        assert!(
            !rt.elements()
                .iter()
                .any(|e| e.role == "link" && e.label.as_deref() == Some("Local doc")),
            "relative link stays plain text instead of pretending to be openable"
        );
        let (hx, hy) = rt.find(DOCS).expect("hover docs link hit target");
        rt.pointer_move(hx, hy);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.cursor(), rune::Cursor::Pointer, "hover link shows a pointer cursor");
        rt.pointer_down(hx, hy);
        rt.pointer_up(hx, hy);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.take_url_requests(), vec![DOCS.to_string()], "hover link opens in the browser");

        const RUNE: &str = "https://github.com/anomalyco/rune";
        let mut rt = runtime();
        rt.update(|s, _| scene_preview(s));
        for _ in 0..3 {
            rt.frame(1.0 / 60.0);
        }
        let (px, py) = rt.find(RUNE).expect("Markdown preview link hit target");
        rt.pointer_move(px, py);
        rt.pointer_down(px, py);
        rt.pointer_up(px, py);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.take_url_requests(), vec![RUNE.to_string()], "preview link opens in the browser");
    }

    #[test]
    fn hover_and_rename_scenes_render_headlessly() {
        let mut rt = runtime();
        rt.update(|s, _| scene_hover(s));
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.find("hover-popup").is_some(), "hover card rendered");
        assert!(rt.find("hover-scroll").is_some(), "hover content scroll rendered");
        let texts: Vec<_> = rt.elements().iter().filter_map(|e| e.text.clone()).collect();
        let joined = texts.join(" ");
        assert!(joined.contains("PathBuf"), "hover content rendered: {joined:?}");
        assert!(joined.contains("path buffer"), "hover docs rendered: {joined:?}");

        let mut rt = runtime();
        rt.update(|s, _| scene_rename(s));
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.find("prompt-card").is_some(), "rename prompt rendered");
        assert!(rt.find("prompt-input").is_some(), "rename input rendered");
        assert!(rt.state.rename_lsp.is_some());
        let texts: Vec<_> = rt.elements().iter().filter_map(|e| e.text.clone()).collect();
        let joined = texts.join(" ");
        assert!(joined.contains("Rename this symbol across the workspace"), "LSP rename hint: {joined:?}");
    }

    fn tree_row_center(rt: &rune::Runtime<App>, id: &str) -> (f32, f32) {
        let rect = rt
            .elements()
            .into_iter()
            .find(|e| !e.exiting && e.role == "treeitem" && e.key.as_deref() == Some(id))
            .map(|e| e.rect)
            .unwrap_or_else(|| {
                let keys: Vec<_> = rt.elements().iter().filter_map(|e| e.key.clone()).collect();
                panic!("no tree row for {id}; keys: {keys:?}")
            });
        (rect[0] + rect[2] * 0.5, rect[1] + rect[3] * 0.5)
    }

    #[test]
    fn tree_inline_rename_validation_escape_and_context_menu() {
        let dir = std::env::temp_dir().join(format!("tinta-tree-rename-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::create_dir_all(dir.join("docs")).unwrap();
        std::fs::write(dir.join("README.md"), "# Readme\n").unwrap();
        std::fs::write(dir.join("src/main.rs"), "fn main() {}\n").unwrap();
        std::fs::write(dir.join("docs/guide.md"), "# Guide\n").unwrap();
        let mut app = App::load(dir.clone(), Some("src/main.rs".to_string()));
        app.dark_override = Some(true);
        app.sidebar_open = true;
        app.sidebar_tab = app::SidebarTab::Files;
        let mut rt = rune::Runtime::new(app, ui::view, (1180.0, 760.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);

        // Context-menu Rename starts inline editing, selecting only the file stem.
        let (rx, ry) = tree_row_center(&rt, "README.md");
        rt.button_down(rx, ry, PointerButton::Secondary);
        rt.frame(1.0 / 60.0);
        rt.button_up(rx, ry, PointerButton::Secondary);
        for _ in 0..20 {
            rt.frame(1.0 / 60.0);
        }
        assert_eq!(rt.state.tree_menu.as_ref().map(|(id, _)| id.as_str()), Some("README.md"));
        let item = rt
            .elements()
            .into_iter()
            .find(|e| !e.exiting && e.key.as_deref() == Some("tree-menu-item3"))
            .expect("Rename menu item")
            .rect;
        let (ix, iy) = (item[0] + item[2] * 0.5, item[1] + item[3] * 0.5);
        rt.pointer_down(ix, iy);
        rt.pointer_up(ix, iy);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.tree.editing(), Some("README.md"));
        assert!(
            rt.find("files-edit").is_some(),
            "inline rename editor mounted; keys: {:?}",
            rt.elements().iter().filter_map(|e| e.key.clone()).filter(|k| k.contains("tree")).collect::<Vec<_>>()
        );
        assert!(rt.state.tree.editor().expect("editor").focused);
        assert_eq!(rt.state.tree.editor().expect("editor").selected(), "README");

        // Typing replaces the selected stem; Enter commits to disk and returns to the tree.
        rt.key(KeyEvent { key: Key::Text("NOTES".into()), mods: Mods::NONE });
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.tree.editor().expect("editor").text, "NOTES.md");
        rt.key(KeyEvent { key: Key::Enter, mods: Mods::NONE });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.tree.editing(), None);
        assert!(dir.join("NOTES.md").is_file());
        assert!(!dir.join("README.md").exists());
        assert!(rt.state.tree.get("NOTES.md").is_some());
        assert!(rt.state.status.as_ref().is_some_and(|(m, _)| m.contains("Renamed README.md")));

        // Escape cancels inline rename without touching disk.
        rt.update(|s, _| assert!(s.begin_tree_rename("src/main.rs")));
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.tree.editor().expect("editor").selected(), "main");
        rt.key(KeyEvent { key: Key::Text("discard".into()), mods: Mods::NONE });
        rt.frame(1.0 / 60.0);
        rt.key(KeyEvent { key: Key::Escape, mods: Mods::NONE });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.tree.editing(), None);
        assert!(dir.join("src/main.rs").is_file());
        assert!(rt.state.status.as_ref().is_some_and(|(m, _)| m.contains("Rename cancelled")));

        // Invalid path keeps the inline editor open; a valid name then commits and updates the tab.
        rt.update(|s, _| assert!(s.begin_tree_rename("src/main.rs")));
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        rt.update(|s, _| {
            s.tree.editor_mut().expect("inline editor").replace_text("../escape.rs");
        });
        rt.frame(1.0 / 60.0);
        rt.key(KeyEvent { key: Key::Enter, mods: Mods::NONE });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.tree.editing(), Some("src/main.rs"), "validation reopens inline edit");
        assert!(rt.state.tree.editor().expect("editor").focused);
        assert!(dir.join("src/main.rs").is_file());
        assert!(!dir.join("escape.rs").exists());
        assert!(rt.state.status.as_ref().is_some_and(|(m, _)| m.contains("..")));
        rt.update(|s, _| {
            s.tree.editor_mut().expect("inline editor").replace_text("app.rs");
        });
        rt.frame(1.0 / 60.0);
        rt.key(KeyEvent { key: Key::Enter, mods: Mods::NONE });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.tree.editing(), None);
        assert!(dir.join("src/app.rs").is_file());
        assert!(!dir.join("src/main.rs").exists());
        assert!(rt.state.tabs.iter().any(|t| t.rel == "src/app.rs"), "open tab follows inline rename");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tree_drag_drop_moves_files_and_folders_and_cancel_restores() {
        let dir = std::env::temp_dir().join(format!("tinta-tree-drag-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src/sub")).unwrap();
        std::fs::create_dir_all(dir.join("dest")).unwrap();
        std::fs::write(dir.join("src/a.txt"), "a\n").unwrap();
        std::fs::write(dir.join("src/keep.txt"), "keep\n").unwrap();
        std::fs::write(dir.join("src/sub/c.txt"), "c\n").unwrap();
        std::fs::write(dir.join("dest/b.txt"), "b\n").unwrap();
        std::fs::write(dir.join("root.txt"), "root\n").unwrap();
        let mut app = App::load(dir.clone(), Some("src/a.txt".to_string()));
        app.dark_override = Some(true);
        app.sidebar_open = true;
        app.sidebar_tab = app::SidebarTab::Files;
        app.open_file("src/sub/c.txt");
        let mut rt = rune::Runtime::new(app, ui::view, (1180.0, 760.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        rt.update(|s, _| {
            s.tree.expand_to("src/sub/c.txt");
            s.tree.expand_to("src/a.txt");
        });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);

        // Drag a file onto a folder row.
        let (sx, sy) = tree_row_center(&rt, "src/a.txt");
        let (dx, dy) = tree_row_center(&rt, "dest");
        rt.pointer_down(sx, sy);
        rt.pointer_move((sx + dx) * 0.5, (sy + dy) * 0.5);
        rt.frame(1.0 / 60.0);
        rt.pointer_move(dx, dy);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.tree_drop_target.as_deref(), Some("dest"), "folder highlighted");
        rt.pointer_up(dx, dy);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(dir.join("dest/a.txt").is_file(), "file moved into folder");
        assert!(!dir.join("src/a.txt").exists());
        assert!(rt.state.tabs.iter().any(|t| t.rel == "dest/a.txt"), "open tab followed drag");
        assert!(rt.state.tree.get("dest/a.txt").is_some());
        assert_eq!(rt.state.tree_drop_target, None);
        assert!(rt.state.status.as_ref().is_some_and(|(m, _)| m.contains("Moved src/a.txt → dest/a.txt")));

        // Drag a folder onto another folder: tabs under it follow too.
        rt.update(|s, _| {
            s.tree.expand_to("src/sub/c.txt");
        });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        let (sx, sy) = tree_row_center(&rt, "src");
        let (dx, dy) = tree_row_center(&rt, "dest");
        rt.pointer_down(sx, sy);
        rt.pointer_move((sx + dx) * 0.5, (sy + dy) * 0.5);
        rt.frame(1.0 / 60.0);
        rt.pointer_move(dx, dy);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.tree_drop_target.as_deref(), Some("dest"));
        rt.pointer_up(dx, dy);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(dir.join("dest/src/sub/c.txt").is_file(), "folder moved into folder");
        assert!(!dir.join("src").exists());
        assert!(rt.state.tabs.iter().any(|t| t.rel == "dest/src/sub/c.txt"), "nested tab followed folder drag");

        // Dropping onto a file targets that file's parent folder.
        rt.update(|s, _| {
            s.tree.expand_to("dest/src/sub/c.txt");
        });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        let (sx, sy) = tree_row_center(&rt, "root.txt");
        let (dx, dy) = tree_row_center(&rt, "dest/src");
        // Drop on the folder row itself (dest/src); root.txt moves inside it.
        rt.pointer_down(sx, sy);
        rt.pointer_move(dx, dy);
        rt.frame(1.0 / 60.0);
        rt.pointer_up(dx, dy);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(dir.join("dest/src/root.txt").is_file());
        assert!(!dir.join("root.txt").exists());

        // Escape cancels an active drag without moving the source.
        let (sx, sy) = tree_row_center(&rt, "dest/a.txt");
        let (dx, dy) = tree_row_center(&rt, "dest");
        rt.pointer_down(sx, sy);
        rt.pointer_move(dx, dy);
        rt.frame(1.0 / 60.0);
        rt.key(KeyEvent { key: Key::Escape, mods: Mods::NONE });
        rt.frame(1.0 / 60.0);
        rt.pointer_up(dx, dy);
        rt.frame(1.0 / 60.0);
        assert!(dir.join("dest/a.txt").is_file());
        assert_eq!(rt.state.tree_drop_target, None);

        // Validation refuses self/descendant/current-parent moves.
        rt.update(|s, _| {
            assert!(!s.can_move_tree_entry("dest", "dest"));
            assert!(!s.can_move_tree_entry("dest", "dest/src"));
            assert!(!s.can_move_tree_entry("dest/a.txt", "dest"));
            assert!(!s.can_move_tree_entry("dest/a.txt", "missing-dir"));
            assert!(s.can_move_tree_entry("dest/a.txt", "dest/src"));
        });
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tree_drag_copy_duplicates_on_alt_and_duplicate_command_creates_copy() {
        let dir = std::env::temp_dir().join(format!("tinta-tree-copy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src/empty")).unwrap();
        std::fs::create_dir_all(dir.join("dest")).unwrap();
        std::fs::write(dir.join("src/a.txt"), "alpha\n").unwrap();
        std::fs::write(dir.join("dest/a.txt"), "existing\n").unwrap();
        let mut app = App::load(dir.clone(), Some("src/a.txt".to_string()));
        app.dark_override = Some(true);
        app.sidebar_open = true;
        app.sidebar_tab = app::SidebarTab::Files;
        // Empty folders are listed even without files inside.
        assert!(app.folders.iter().any(|d| d == "src/empty"));
        assert!(app.tree.get("src/empty").is_some_and(|n| n.dir));
        let mut rt = rune::Runtime::new(app, ui::view, (1180.0, 760.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        rt.update(|s, _| {
            s.tree.expand_to("src/a.txt");
        });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);

        // Option/Alt-drag copies into a folder; an existing name gets a "copy" suffix.
        let (sx, sy) = tree_row_center(&rt, "src/a.txt");
        let (dx, dy) = tree_row_center(&rt, "dest");
        rt.physical_input(PhysicalInput::Modifiers(Mods { alt: true, ..Mods::default() }));
        rt.pointer_down(sx, sy);
        rt.pointer_move((sx + dx) * 0.5, (sy + dy) * 0.5);
        rt.frame(1.0 / 60.0);
        rt.pointer_move(dx, dy);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.tree_drop_target.as_deref(), Some("dest"));
        assert!(rt.state.tree_drop_copy, "Alt sets copy mode");
        let texts: Vec<_> = rt.elements().iter().filter_map(|e| e.text.clone()).collect();
        assert!(texts.iter().any(|t| t.contains("Copy to dest")), "copy footer: {texts:?}");
        rt.pointer_up(dx, dy);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(dir.join("src/a.txt").is_file(), "source remains after copy");
        assert_eq!(std::fs::read_to_string(dir.join("dest/a.txt")).unwrap(), "existing\n");
        assert_eq!(std::fs::read_to_string(dir.join("dest/a copy.txt")).unwrap(), "alpha\n");
        assert!(rt.state.status.as_ref().is_some_and(|(m, _)| m.contains("Copied src/a.txt → dest/a copy.txt")));

        // Copying onto its current folder duplicates beside the source.
        rt.update(|s, _| s.tree.expand_to("src/a.txt"));
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        let (sx, sy) = tree_row_center(&rt, "src/a.txt");
        let (dx, dy) = tree_row_center(&rt, "src");
        rt.pointer_down(sx, sy);
        rt.pointer_move(dx, dy);
        rt.frame(1.0 / 60.0);
        rt.pointer_up(dx, dy);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(std::fs::read_to_string(dir.join("src/a copy.txt")).unwrap(), "alpha\n");
        assert_eq!(std::fs::read_to_string(dir.join("src/a.txt")).unwrap(), "alpha\n");

        // Duplicate action uses the same collision-safe copy naming for folders too.
        rt.update(|s, tx| {
            assert!(s.duplicate_tree_entry("src/empty", tx));
        });
        assert!(dir.join("src/empty copy").is_dir());
        assert!(dir.join("src/empty").is_dir());
        assert!(rt.state.status.as_ref().is_some_and(|(m, _)| m.contains("Duplicated")));
        rt.physical_input(PhysicalInput::Modifiers(Mods::default()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tree_explorer_scenes_render_headlessly() {
        let mut rt = runtime();
        rt.update(|s, _| scene_tree_rename(s));
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.tree.editing(), Some("README.md"));
        assert!(rt.find("files-edit").is_some(), "inline tree rename input rendered");
        assert!(rt.state.tree.editor().expect("inline editor").focused);

        let mut rt = runtime();
        rt.update(|s, _| scene_tree_drag(s));
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.tree_drop_target.as_deref(), Some("docs"));
        assert!(!rt.state.tree_drop_copy);
        assert!(rt.find("tree-drop-root").is_some(), "tree drop wrapper rendered");
        let texts: Vec<_> = rt.elements().iter().filter_map(|e| e.text.clone()).collect();
        assert!(texts.iter().any(|t| t.contains("Drop onto a folder")), "drag hint status: {texts:?}");
        assert!(texts.iter().any(|t| t.contains("Move to docs")), "move footer hint rendered: {texts:?}");
        assert!(texts.iter().any(|t| t.contains("drafts")), "empty folder listed in demo tree: {texts:?}");

        let mut rt = runtime();
        rt.update(|s, _| scene_tree_copy(s));
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.tree_drop_target.as_deref(), Some("docs"));
        assert!(rt.state.tree_drop_copy, "copy state rendered");
        let texts: Vec<_> = rt.elements().iter().filter_map(|e| e.text.clone()).collect();
        assert!(texts.iter().any(|t| t.contains("Copy to docs")), "copy footer hint rendered: {texts:?}");
    }

    #[test]
    fn saving_writes_to_disk_and_clears_the_dirty_marker() {
        let dir = std::env::temp_dir().join(format!("tinta-save-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("note.md"), "# Note\n").unwrap();
        let mut app = App::load(dir.clone(), Some("note.md".to_string()));
        let tab = &mut app.tabs[0];
        tab.edit.replace_text("# Note\n\nEdited.\n".to_string());
        assert!(tab.dirty());
        assert!(app.save_active());
        assert!(!app.tabs[0].dirty());
        assert_eq!(std::fs::read_to_string(dir.join("note.md")).unwrap(), "# Note\n\nEdited.\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn prune_registry_drops_stale_entries_from_plan_and_registry() {
        let base = std::env::temp_dir().join(format!("tinta-prune-registry-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let valid = base.join("valid");
        std::fs::create_dir_all(&valid).unwrap();
        let stale = base.join("missing");
        let mut registry = settings::WindowRegistry {
            next_secondary: 4,
            windows: vec![
                settings::WindowRecord {
                    id: "secondary-1".into(),
                    root: stale.to_string_lossy().into_owned(),
                    open_rel: None,
                },
                settings::WindowRecord {
                    id: "secondary-2".into(),
                    root: valid.to_string_lossy().into_owned(),
                    open_rel: None,
                },
            ],
        };
        let plan = prune_registry(&mut registry);
        assert_eq!(plan.len(), 1);
        assert_eq!(plan[0].id, "secondary-2");
        assert_eq!(registry.windows.len(), 1);
        assert_eq!(
            registry.windows[0].root,
            crate::paths::canonicalize_existing(&valid).unwrap().to_string_lossy()
        );
        let _ = std::fs::remove_dir_all(&base);
    }


    fn pump_runtime(rt: &mut rune::Runtime<App>, frames: usize) {
        for _ in 0..frames {
            rt.update(|s, tx| {
                app::poll(s, 1.0 / 60.0, tx);
            });
            rt.frame(1.0 / 60.0);
        }
    }

    #[test]
    fn tab_switches_restore_editor_scroll_and_preview_only_scroll() {
        let dir = std::env::temp_dir().join(format!("tinta-tab-scroll-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let text: String = (0..220).map(|i| format!("line {i:03}\n")).collect();
        let md: String = (0..80)
            .map(|i| format!("## Section {i}\n\nParagraph body {i} with enough words to wrap and form a scrollable preview.\n\n"))
            .collect();
        std::fs::write(dir.join("a.txt"), &text).unwrap();
        std::fs::write(dir.join("b.txt"), &text).unwrap();
        std::fs::write(dir.join("a.md"), &md).unwrap();
        std::fs::write(dir.join("b.md"), &md).unwrap();

        let mut app = App::load(dir.clone(), Some("a.txt".to_string()));
        app.open_file("b.txt");
        app.activate_tab(0);
        app.dark_override = Some(true);
        let mut rt = rune::Runtime::new(app, ui::view, (1180.0, 760.0), Env::new(true, 1.0));
        rt.frame(0.0);
        pump_runtime(&mut rt, 4);
        let (ex, ey) = rt.find("editor").expect("editor");
        rt.wheel(ex, ey, -420.0);
        pump_runtime(&mut rt, 8);
        let line_a = rt.state.tabs[0].layout.read_anchor().map(|a| a.line).unwrap_or(0);
        assert!(line_a > 10, "a scrolled: {line_a}");

        rt.update(|s, _| s.activate_tab(1));
        pump_runtime(&mut rt, 6);
        let line_b = rt.state.tabs[1].layout.read_anchor().map(|a| a.line).unwrap_or(0);
        assert!(line_b < 5, "switching to b does not inherit a's scroll: {line_b}");
        rt.wheel(ex, ey, -300.0);
        pump_runtime(&mut rt, 8);
        let line_b2 = rt.state.tabs[1].layout.read_anchor().map(|a| a.line).unwrap_or(0);
        assert!(line_b2 > 5, "b scrolled: {line_b2}");
        rt.update(|s, _| s.activate_tab(0));
        pump_runtime(&mut rt, 8);
        let line_a2 = rt.state.tabs[0].layout.read_anchor().map(|a| a.line).unwrap_or(0);
        assert!(line_a2.abs_diff(line_a) <= 4, "a restored: {line_a} -> {line_a2}");

        // Preview-only tabs keep independent preview offsets too.
        rt.update(|s, _| {
            s.open_file("a.md");
            s.tabs[s.active].view = app::ViewMode::Preview;
            s.open_file("b.md");
            s.tabs[s.active].view = app::ViewMode::Preview;
            s.activate_tab(s.tabs.iter().position(|t| t.rel == "a.md").unwrap());
        });
        pump_runtime(&mut rt, 6);
        let (mx, my) = rt.find("md-scroll").expect("markdown preview");
        rt.wheel(mx, my, -600.0);
        pump_runtime(&mut rt, 8);
        let y_a = rt.scroll_offset_f64("md-scroll").map(|(_, y)| y).unwrap_or(0.0);
        assert!(y_a > 30.0, "preview a scrolled: {y_a}");
        rt.update(|s, _| {
            let i = s.tabs.iter().position(|t| t.rel == "b.md").unwrap();
            s.activate_tab(i);
        });
        pump_runtime(&mut rt, 8);
        let y_b = rt.scroll_offset_f64("md-scroll").map(|(_, y)| y).unwrap_or(-1.0);
        assert!(y_b < 5.0, "preview b starts near top: {y_b}");
        rt.update(|s, _| {
            let i = s.tabs.iter().position(|t| t.rel == "a.md").unwrap();
            s.activate_tab(i);
        });
        pump_runtime(&mut rt, 10);
        let y_a2 = rt.scroll_offset_f64("md-scroll").map(|(_, y)| y).unwrap_or(0.0);
        assert!((y_a2 - y_a).abs() < 12.0, "preview a offset restored: {y_a} -> {y_a2}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn restored_session_restores_scroll_for_inactive_tabs_on_switch() {
        let dir = std::env::temp_dir().join(format!("tinta-session-scroll-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let text: String = (0..220).map(|i| format!("line {i:03}\n")).collect();
        std::fs::write(dir.join("a.txt"), &text).unwrap();
        std::fs::write(dir.join("b.txt"), &text).unwrap();
        let canon = crate::paths::canonicalize_existing(&dir).unwrap().to_string_lossy().into_owned();
        let state = dir.join("config/state.conf");
        let session = settings::session_path(&state, "main", &canon);
        let session_settings = settings::Settings {
            root: Some(canon),
            open_files: vec!["a.txt".into(), "b.txt".into()],
            active_file: Some("b.txt".into()),
            session_saved: Some(true),
            tab_layouts: vec![
                settings::TabLayout {
                    rel: "a.txt".into(),
                    view: "source".into(),
                    diagram_style: 0,
                    caret: Some(0),
                    scroll_line: Some(70),
                    collapsed_folds: Vec::new(),
                    preview_scroll: None,
                    zoom: None,
                },
                settings::TabLayout {
                    rel: "b.txt".into(),
                    view: "source".into(),
                    diagram_style: 0,
                    caret: Some(0),
                    scroll_line: Some(40),
                    collapsed_folds: Vec::new(),
                    preview_scroll: None,
                    zoom: None,
                },
            ],
            ..settings::Settings::default()
        };
        session_settings.save(&session).unwrap();
        let mut app = App::load(dir.clone(), None);
        app.enable_persistence(state.clone(), settings::Settings::default(), true);
        app.dark_override = Some(true);
        assert_eq!(app.tabs[app.active].rel, "b.txt");
        let mut rt = rune::Runtime::new(app, ui::view, (1180.0, 760.0), Env::new(true, 1.0));
        rt.frame(0.0);
        pump_runtime(&mut rt, 8);
        let b_line = rt.state.tabs.iter().find(|t| t.rel == "b.txt").unwrap().layout.read_anchor().map(|a| a.line).unwrap_or(0);
        assert!((b_line as i64 - 40).abs() <= 5, "active restored tab at saved line: {b_line}");
        rt.update(|s, _| {
            let i = s.tabs.iter().position(|t| t.rel == "a.txt").unwrap();
            s.activate_tab(i);
        });
        pump_runtime(&mut rt, 8);
        let a_line = rt.state.tabs.iter().find(|t| t.rel == "a.txt").unwrap().layout.read_anchor().map(|a| a.line).unwrap_or(0);
        assert!((a_line as i64 - 70).abs() <= 5, "inactive restored tab at saved line after switch: {a_line}");
        let _ = std::fs::remove_dir_all(&dir);
    }


    #[test]
    fn typing_auto_opens_completion_and_modified_arrows_navigate() {
        let dir = std::env::temp_dir().join(format!("tinta-autocomplete-ui-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let src = "def calculate_total(items):\n    return sum(items)\n\ndef calculate_tax(items):\n    return 0\n\ndef main():\n    \n";
        std::fs::write(dir.join("auto.py"), src).unwrap();
        let mut app = App::load(dir.clone(), Some("auto.py".to_string()));
        app.dark_override = Some(true);
        let mut rt = rune::Runtime::new(app, ui::view, (1180.0, 760.0), Env::new(true, 1.0));
        let step = 1.0 / 60.0;
        let pump = |rt: &mut rune::Runtime<App>, frames: usize| {
            for _ in 0..frames {
                rt.update(|s, tx| {
                    app::poll(s, step, tx);
                });
                rt.frame(step);
            }
        };
        rt.frame(0.0);
        pump(&mut rt, 2);
        let (ex, ey) = rt.find("editor").expect("editor element");
        rt.pointer_down(ex + 120.0, ey + 80.0);
        rt.pointer_up(ex + 120.0, ey + 80.0);
        pump(&mut rt, 2);
        let caret = rt.state.tabs[0].edit.text.rfind("    ").unwrap() + 4;
        rt.update(|s, _| s.tabs[0].edit.set_caret(caret));
        pump(&mut rt, 2);
        rt.key(KeyEvent { key: Key::Text("c".into()), mods: Mods::default() });
        pump(&mut rt, 1);
        assert!(rt.state.completion.is_none(), "debounce waits before popping");
        pump(&mut rt, 12);
        let state = rt.state.completion.as_ref().expect("auto-completion opens after debounce");
        assert_eq!(state.prefix, "c");
        assert!(state.items.iter().any(|i| i.label == "calculate_total"));
        assert!(rt.state.tabs[0].edit.text.ends_with("    c\n"));
        let before = state.selected;
        rt.key(KeyEvent { key: Key::Down, mods: Mods { ctrl: true, ..Mods::default() } });
        pump(&mut rt, 1);
        assert_ne!(
            rt.state.completion.as_ref().map(|c| c.selected),
            Some(before),
            "Down navigates even while Ctrl is still held"
        );
        rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
        pump(&mut rt, 1);
        assert!(rt.state.completion.is_none());

        // Auto-open works again for the next typed prefix, and Enter accepts; plain Enter with
        // the popup closed still inserts a newline.
        rt.key(KeyEvent { key: Key::Text("a".into()), mods: Mods::default() });
        pump(&mut rt, 1);
        assert!(rt.state.completion.is_none());
        pump(&mut rt, 12);
        let state = rt.state.completion.as_ref().expect("auto-completion reopens for ca");
        assert_eq!(state.prefix, "ca");
        assert!(state.items.len() >= 2);
        let expected = state.items[0].label.clone();
        rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
        pump(&mut rt, 1);
        assert!(rt.state.completion.is_none());
        assert!(rt.state.tabs[0].edit.text.contains(&format!("    {expected}
")), "auto completion accepts on Enter");
        rt.key(KeyEvent { key: Key::Text(" ".into()), mods: Mods::CTRL });
        pump(&mut rt, 1);
        assert!(rt.state.completion.is_none(), "Ctrl+Space does not open when prefix space");
        rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
        pump(&mut rt, 1);
        assert!(rt.state.tabs[0].edit.text.ends_with("
    
") || rt.state.tabs[0].edit.text.ends_with("

"), "plain Enter inserts newline with popup closed");
        let _ = std::fs::remove_dir_all(&dir);
    }


    #[test]
    fn welcome_shows_recent_files_and_folders_and_click_opens_file() {
        let dir = std::env::temp_dir().join(format!("tinta-welcome-recent-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("notes.txt");
        std::fs::write(&file, "hello\n").unwrap();
        let mut app = App::load(dir.clone(), None);
        assert!(app.tabs.is_empty(), "plain workspace starts on welcome view");
        app.dark_override = Some(true);
        app.recent_files = vec![file.to_string_lossy().into_owned()];
        app.recent_folders = vec![dir.to_string_lossy().into_owned()];
        let mut rt = rune::Runtime::new(app, ui::view, (1180.0, 760.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.find("welcome").is_some());
        assert!(rt.find("welcome-recent").is_some(), "recent block rendered");
        let (x, y) = rt.find("welcome-recent-file-0").expect("recent file row");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.tabs.get(rt.state.active).map(|t| t.rel.as_str()), Some("notes.txt"));
        let _ = std::fs::remove_dir_all(&dir);
    }


    #[test]
    fn diagnostics_use_underlines_without_adding_gutter_width() {
        let dir = std::env::temp_dir().join(format!("tinta-diag-width-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.rs"), "fn main() {\n    let x = 1;\n}\n").unwrap();
        let mut app = App::load(dir.clone(), Some("a.rs".to_string()));
        app.dark_override = Some(true);
        let mut rt = rune::Runtime::new(app, ui::view, (1180.0, 760.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        let before = rt.state.tabs[0].layout.text_rect().expect("editor text rect");
        rt.update(|s, _| {
            s.diagnostics.insert(
                "a.rs".to_string(),
                vec![crate::lsp::Diagnostic {
                    range: crate::lsp::Range {
                        start: crate::lsp::Position { line: 1, character: 4 },
                        end: crate::lsp::Position { line: 1, character: 9 },
                    },
                    severity: crate::lsp::Severity::Error,
                    message: "bad symbol".into(),
                    source: "test".into(),
                    code: None,
                }],
            );
        });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        let after = rt.state.tabs[0].layout.text_rect().expect("editor text rect after diagnostics");
        assert!((before[0] - after[0]).abs() < 0.5, "diagnostics do not shift text: {before:?} -> {after:?}");
        assert!(rt.find("editor").is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }


    #[test]
    fn scrolled_diagnostic_hover_stays_visible_and_anchored_near_pointer() {
        let dir = std::env::temp_dir().join(format!("tinta-hover-diag-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut src = String::new();
        for i in 0..100 {
            if i == 55 {
                src.push_str("const needle_token = 1;
");
            } else {
                src.push_str(&format!("const line_{i:03} = {i};
"));
            }
        }
        std::fs::write(dir.join("a.ts"), &src).unwrap();
        let mut app = App::load(dir.clone(), Some("a.ts".to_string()));
        app.dark_override = Some(true);
        app.diagnostics.insert(
            "a.ts".to_string(),
            vec![crate::lsp::Diagnostic {
                range: crate::lsp::Range {
                    start: crate::lsp::Position { line: 55, character: 6 },
                    end: crate::lsp::Position { line: 55, character: 18 },
                },
                severity: crate::lsp::Severity::Warning,
                message: "`needle_token` is declared but its value is never read".into(),
                source: "typescript".into(),
                code: Some("6133".into()),
            }],
        );
        let mut rt = rune::Runtime::new(app, ui::view, (1180.0, 760.0), Env::new(true, 1.0));
        let step = 1.0 / 60.0;
        let advance = |rt: &mut rune::Runtime<App>, frames: usize| {
            for _ in 0..frames {
                rt.update(|s, tx| {
                    app::poll(s, step, tx);
                });
                rt.frame(step);
            }
        };
        rt.frame(0.0);
        advance(&mut rt, 3);
        rt.update(|s, tx| {
            let _ = s.tabs[0].layout.scroll_to_anchor(
                tx,
                app::GroupId::Left.scroll_key(),
                rune_kit::SourceAnchor::at_line(52),
            );
        });
        advance(&mut rt, 6);
        let line_start = src[..src.find("const needle_token").unwrap()].rfind('\n').map(|i| i + 1).unwrap_or(0);
        let byte = line_start + "const nee".len();
        let (ix, iy, iw, ih, p_local, line_h) = {
            let tab = &rt.state.tabs[0];
            let el = rt
                .elements()
                .into_iter()
                .find(|e| e.key.as_deref() == Some("input") && e.path.contains("editor"))
                .expect("editor input");
            let p = tab.layout.position_for_byte(byte).expect("position for byte");
            let lh = (rt.state.font_size * 1.55).round().max(1.0);
            (el.rect[0], el.rect[1], el.rect[2], el.rect[3], p, lh)
        };
        assert!(iw > 50.0 && ih > 50.0, "editor laid out: {ix},{iy},{iw},{ih}");
        let px = ix + p_local[0] + 3.0;
        let py = iy + p_local[1] + line_h * 0.5;
        assert!(px > 0.0 && py > 0.0 && px < 1180.0 && py < 760.0, "pointer in window: {px},{py}");

        // Hovering after a vertical scroll waits for the 450 ms dwell; tiny jitter within 4 px on
        // the same byte does not restart the timer or cause an early popup.
        rt.pointer_move(px, py);
        advance(&mut rt, 24);
        assert!(rt.state.hover.is_none(), "hover does not appear before the 450 ms dwell");
        rt.pointer_move(px + 1.0, py);
        advance(&mut rt, 6);
        let hover = rt.state.hover.as_ref().expect("scrolled diagnostic hover appears");
        assert_eq!(hover.anchor_byte, byte, "hover maps the pointer to the scrolled byte");
        let popup = rt
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("hover-popup"))
            .expect("hover popup rendered")
            .rect;
        assert!(popup[2] > 50.0 && popup[3] > 20.0);
        assert!(
            !(px >= popup[0]
                && px <= popup[0] + popup[2]
                && py >= popup[1]
                && py <= popup[1] + popup[3]),
            "popup must not cover the pointer: pointer=({px},{py}) popup={popup:?}"
        );
        assert!(
            (popup[0] - (px - 20.0)).abs() < 180.0,
            "popup horizontally near pointer: pointer=({px},{py}) popup={popup:?}"
        );
        assert!(
            popup[1] > py && popup[1] < py + line_h * 4.0,
            "popup sits just below hovered line: pointer=({px},{py}) popup={popup:?}"
        );

        // Resting over the same token keeps the card through subsequent layout/repaint frames.
        advance(&mut rt, 30);
        assert!(rt.state.hover.is_some(), "diagnostic hover stays visible while resting");
        assert!(
            rt.elements().into_iter().any(|e| e.key.as_deref() == Some("hover-popup")),
            "hover popup remains rendered"
        );

        // Moving the pointer onto the popup keeps it open with no flicker or premature dismissal.
        rt.pointer_move(popup[0] + popup[2] * 0.5, popup[1] + popup[3] * 0.5);
        advance(&mut rt, 30);
        assert!(rt.state.hover.is_some(), "hover stays open while pointer is over popup");
        assert!(
            rt.elements().into_iter().any(|e| e.key.as_deref() == Some("hover-popup")),
            "popup remains rendered while hovered"
        );

        // Moving to plain text away from the diagnostic starts the hide grace and clears the card.
        let plain_byte = src.find("const line_057").unwrap();
        let plain = rt.state.tabs[0].layout.position_for_byte(plain_byte).expect("plain row position");
        rt.pointer_move(ix + plain[0] + 20.0, iy + plain[1] + line_h * 0.5);
        advance(&mut rt, 30);
        assert!(rt.state.hover.is_none(), "hover clears after leaving the diagnostic range");
        assert!(
            !rt.elements().into_iter().any(|e| e.key.as_deref() == Some("hover-popup")),
            "popup removed after hide grace"
        );

        // Returning to the token shows again; clicking the editor dismisses immediately.
        rt.pointer_move(px, py);
        advance(&mut rt, 32);
        assert!(rt.state.hover.is_some(), "hover returns when pointer re-enters the token");
        rt.pointer_down(px, py);
        rt.pointer_up(px, py);
        rt.frame(step);
        assert!(rt.state.hover.is_none(), "clicking the editor dismisses pointer hover");

        // Leaving the editor also clears the card after the hide grace.
        rt.pointer_move(px, py);
        advance(&mut rt, 32);
        assert!(rt.state.hover.is_some(), "hover shows again after the click");
        rt.pointer_move(100.0, 300.0);
        advance(&mut rt, 30);
        assert!(rt.state.hover.is_none(), "hover clears after leaving the editor area");

        // Dragging/selecting with the button held must not open a pointer card.
        rt.pointer_move(px, py);
        advance(&mut rt, 32);
        assert!(rt.state.hover.is_some(), "hover shows before press");
        rt.pointer_down(px, py);
        rt.pointer_move(px + 1.0, py);
        advance(&mut rt, 30);
        assert!(rt.state.hover.is_none(), "hover suppressed while pressing or dragging");
        rt.pointer_up(px + 1.0, py);

        // Scrolling under a resting pointer removes the card instead of leaving it at a stale spot.
        rt.pointer_move(px + 2.0, py);
        advance(&mut rt, 32);
        assert!(rt.state.hover.is_some(), "hover shows after releasing the pointer");
        rt.update(|s, tx| {
            let _ = s.tabs[0].layout.scroll_to_anchor(
                tx,
                app::GroupId::Left.scroll_key(),
                rune_kit::SourceAnchor::at_line(48),
            );
        });
        advance(&mut rt, 3);
        assert!(rt.state.hover.is_none(), "scrolling hides the pointer hover card");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn confirmation_dialog_traps_focus_and_enter_on_cancel_does_not_confirm() {
        let dir = std::env::temp_dir().join(format!("tinta-confirm-focus-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), "alpha\n").unwrap();
        let mut app = App::load(dir.clone(), Some("a.txt".to_string()));
        app.tabs[0].edit.replace_text("changed\n".to_string());
        app.dark_override = Some(true);
        let mut rt = rune::Runtime::new(app, ui::view, (1180.0, 760.0), Env::new(true, 1.0));
        let step = 1.0 / 60.0;
        rt.frame(0.0);
        rt.frame(step);
        rt.update(|s, tx| s.request_close_tab(0, tx));
        rt.frame(step);
        rt.frame(step);
        assert!(matches!(rt.state.prompt.as_ref().map(|p| &p.kind), Some(app::PromptKind::CloseTab { index: 0 })));
        let tab = KeyEvent { key: Key::Tab, mods: Mods::default() };
        let mut cancel_focused = false;
        for _ in 0..10 {
            rt.key(tab.clone());
            rt.frame(step);
            rt.frame(step);
            let focused = rt.elements().into_iter().find(|e| e.focused);
            if let Some(el) = &focused {
                assert!(
                    el.path.contains("prompt-card"),
                    "Tab focus stays trapped in dialog: {}",
                    el.path
                );
                if el.path.contains("prompt-cancel") {
                    cancel_focused = true;
                    break;
                }
            }
        }
        assert!(cancel_focused, "Tab reaches the Cancel button");
        rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
        rt.frame(step);
        rt.frame(step);
        assert!(rt.state.prompt.is_none(), "Enter on Cancel closes the dialog");
        assert_eq!(rt.state.tabs.len(), 1, "tab stays open");
        assert_eq!(rt.state.tabs[0].edit.text, "changed\n");
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "alpha\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolve_picked_path_handles_bare_relative_filenames() {
        let (root, name) = resolve_picked_path(PathBuf::from("note.md"), true);
        assert_eq!(root, PathBuf::from("."));
        assert_eq!(name.as_deref(), Some("note.md"));
        let (root, name) = resolve_picked_path(PathBuf::from("docs/note.md"), true);
        assert_eq!(root, PathBuf::from("docs"));
        assert_eq!(name.as_deref(), Some("note.md"));
        let (root, name) = resolve_picked_path(PathBuf::from(""), false);
        assert_eq!(root, PathBuf::from("."));
        assert!(name.is_none());
        #[cfg(unix)]
        {
            let (_, name) = resolve_picked_path(PathBuf::from(r"a\b.txt"), true);
            assert_eq!(name.as_deref(), Some(r"a\b.txt"), "Unix backslash filename preserved");
        }
    }

    fn current_rss_mib() -> Option<f64> {
        #[cfg(unix)]
        {
            let out = std::process::Command::new("ps")
                .args(["-o", "rss=", "-p", &std::process::id().to_string()])
                .output()
                .ok()?;
            let kb: f64 = String::from_utf8_lossy(&out.stdout).trim().parse().ok()?;
            return Some(kb / 1024.0);
        }
        #[cfg(not(unix))]
        {
            None
        }
    }

    fn percentile(sorted: &[f64], p: f64) -> f64 {
        if sorted.is_empty() {
            return 0.0;
        }
        let idx = ((sorted.len() - 1) as f64 * p).round() as usize;
        sorted[idx]
    }

    #[test]
    #[ignore = "performance benchmark; run with cargo test --release benchmark_core_workflows -- --ignored --nocapture"]
    fn benchmark_core_workflows() {
        let dir = std::env::temp_dir().join(format!("tinta-bench-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        {
            let mut file = String::new();
            for line in 0..80 {
                if line == 40 {
                    file.push_str("let needle_value: usize = 42;\n");
                } else {
                    file.push_str(&format!(
                        "fn helper_{line}(value: usize) -> usize {{ value.wrapping_mul(31).wrapping_add({line}) }}\n"
                    ));
                }
            }
            for n in 0..260 {
                std::fs::write(dir.join(format!("src/file_{n:03}.rs")), &file).unwrap();
            }
            let mut big = String::with_capacity(1024 * 1024);
            let mut line_no = 0usize;
            while big.len() < 1024 * 1024 {
                big.push_str(&format!(
                    "{line_no:05}: The quick brown fox jumps over the lazy dog near the river bank; ordinary text line for editing.\n"
                ));
                line_no += 1;
            }
            std::fs::write(dir.join("big.txt"), big).unwrap();
            let mut markdown = String::new();
            for n in 0..120 {
                markdown.push_str(&format!(
                    "## Section {n}\n\nParagraph {n} with **bold**, `code`, and enough text to wrap across several lines in the preview pane.\n\n- item one\n- item two\n\n"
                ));
            }
            std::fs::write(dir.join("doc.md"), markdown).unwrap();
        }

        let rss_before = current_rss_mib();
        let t = std::time::Instant::now();
        let mut app = App::load(dir.clone(), Some("src/file_000.rs".to_string()));
        let startup_load_ms = t.elapsed().as_secs_f64() * 1000.0;
        app.dark_override = Some(true);
        let t = std::time::Instant::now();
        let mut rt = rune::Runtime::new(app, ui::view, (1180.0, 760.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        let startup_frame_ms = t.elapsed().as_secs_f64() * 1000.0;
        let rss_startup = current_rss_mib();

        // File open + first layout frame for a 1 MiB text file.
        let t = std::time::Instant::now();
        rt.update(|s, _| s.open_file("big.txt"));
        let file_open_ms = t.elapsed().as_secs_f64() * 1000.0;
        let t = std::time::Instant::now();
        rt.frame(1.0 / 60.0);
        let file_open_frame_ms = t.elapsed().as_secs_f64() * 1000.0;
        let rss_big = current_rss_mib();
        let big_len = rt.state.active_tab().map(|t| t.edit.text.len()).unwrap_or(0);
        assert!(big_len >= 1024 * 1024, "benchmark file open: {big_len}");

        // Steady-state typing latency on the 1 MiB buffer.
        let (ex, ey) = rt.find("editor").expect("editor element");
        rt.pointer_down(ex + 110.0, ey + 70.0);
        rt.pointer_up(ex + 110.0, ey + 70.0);
        rt.frame(1.0 / 60.0);
        for _ in 0..5 {
            rt.key(KeyEvent { key: Key::Text("w".into()), mods: Mods::NONE });
            rt.frame(1.0 / 60.0);
        }
        let mut key_ms = Vec::new();
        for _ in 0..60 {
            let t = std::time::Instant::now();
            rt.key(KeyEvent { key: Key::Text("x".into()), mods: Mods::NONE });
            rt.frame(1.0 / 60.0);
            key_ms.push(t.elapsed().as_secs_f64() * 1000.0);
        }
        let key_avg = key_ms.iter().sum::<f64>() / key_ms.len() as f64;
        let mut key_sorted = key_ms.clone();
        key_sorted.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let key_p95 = percentile(&key_sorted, 0.95);

        // Code editor scrolling.
        let mut scroll_ms = Vec::new();
        for _ in 0..60 {
            rt.wheel(ex, ey, -48.0);
            let t = std::time::Instant::now();
            rt.frame(1.0 / 60.0);
            scroll_ms.push(t.elapsed().as_secs_f64() * 1000.0);
        }
        let scroll_avg = scroll_ms.iter().sum::<f64>() / scroll_ms.len() as f64;
        let mut scroll_sorted = scroll_ms.clone();
        scroll_sorted.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let scroll_p95 = percentile(&scroll_sorted, 0.95);

        // Markdown split preview scrolling (layout + two-way sync work per frame).
        rt.update(|s, _| {
            s.open_file("doc.md");
            if let Some(tab) = s.tabs.get_mut(s.active) {
                tab.view = app::ViewMode::Split;
            }
            s.scroll_sync = true;
            s.reset_scroll_sync();
        });
        for _ in 0..6 {
            rt.frame(1.0 / 60.0);
        }
        let (mx, my) = rt.find("md-scroll").expect("markdown preview");
        let mut md_scroll_ms = Vec::new();
        for _ in 0..40 {
            rt.wheel(mx, my, -64.0);
            let t = std::time::Instant::now();
            rt.frame(1.0 / 60.0);
            md_scroll_ms.push(t.elapsed().as_secs_f64() * 1000.0);
        }
        let md_scroll_avg = md_scroll_ms.iter().sum::<f64>() / md_scroll_ms.len() as f64;
        let mut md_sorted = md_scroll_ms.clone();
        md_sorted.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let md_scroll_p95 = percentile(&md_sorted, 0.95);

        // Workspace search across the generated files.
        let t = std::time::Instant::now();
        rt.update(|s, _| {
            s.search_query = rune::TextEdit::new("needle");
            s.run_search();
        });
        let search_ms = t.elapsed().as_secs_f64() * 1000.0;
        let search_hits = rt.state.search_hits.len();
        let search_files = rt.state.search_files;
        assert!(search_hits > 0, "benchmark search produced hits");

        println!("BENCH rss_before_mib={:?}", rss_before);
        println!("BENCH startup_load_ms={startup_load_ms:.2}");
        println!("BENCH startup_first_frame_ms={startup_frame_ms:.2}");
        println!("BENCH rss_startup_mib={:?}", rss_startup);
        println!("BENCH file_open_1mib_ms={file_open_ms:.2}");
        println!("BENCH file_open_first_frame_ms={file_open_frame_ms:.2}");
        println!("BENCH rss_big_file_mib={:?}", rss_big);
        println!("BENCH typing_avg_ms={key_avg:.3}");
        println!("BENCH typing_p95_ms={key_p95:.3}");
        println!("BENCH editor_scroll_avg_ms={scroll_avg:.3}");
        println!("BENCH editor_scroll_p95_ms={scroll_p95:.3}");
        println!("BENCH markdown_scroll_avg_ms={md_scroll_avg:.3}");
        println!("BENCH markdown_scroll_p95_ms={md_scroll_p95:.3}");
        println!("BENCH workspace_search_ms={search_ms:.2}");
        println!("BENCH workspace_search_files={search_files} hits={search_hits}");

        let _ = std::fs::remove_dir_all(&dir);
    }


    fn ui_rect_inside(rect: [f32; 4], bounds: [f32; 4]) -> bool {
        rect[0] >= bounds[0] - 0.75
            && rect[1] >= bounds[1] - 0.75
            && rect[2] <= bounds[2] + 0.75
            && rect[3] <= bounds[3] + 0.75
    }

    #[test]
    fn ui_audit_scenes_fit_min_large_themes_scales_and_font_sizes() {
        struct AuditConfig {
            name: &'static str,
            w: f32,
            h: f32,
            dark: bool,
            scale: f32,
            font: f32,
        }
        let configs = [
            AuditConfig { name: "min-dark-1x", w: 900.0, h: 560.0, dark: true, scale: 1.0, font: 13.0 },
            AuditConfig { name: "large-light-1x", w: 1600.0, h: 1000.0, dark: false, scale: 1.0, font: 13.0 },
            AuditConfig { name: "min-light-1.5x-font18", w: 900.0, h: 560.0, dark: false, scale: 1.5, font: 18.0 },
            AuditConfig { name: "large-dark-2x", w: 1440.0, h: 900.0, dark: true, scale: 2.0, font: 13.0 },
        ];
        let overlay_keys = [
            "prompt-card",
            "palette-card",
            "shortcuts-card",
            "hover-popup",
            "completion-popup",
            "signature-popup",
            "conflict-bar",
            "find-bar",
            "git-error-card",
            "coverage-popover",
        ];
        let mut failures: Vec<String> = Vec::new();
        for (scene_name, scene) in DEMO_SCENES {
            for cfg in &configs {
                let mut rt = build_app(true)
                    .headless_runtime((cfg.w, cfg.h), Env::new(cfg.dark, cfg.scale));
                rt.update(|s, _| {
                    scene(s);
                    if cfg.font != 13.0 {
                        s.font_size = cfg.font;
                    }
                });
                rt.frame(0.0);
                rt.frame(1.0 / 60.0);
                rt.frame(1.0 / 60.0);
                let elements = rt.elements();
                let live = |key: &str| {
                    elements
                        .iter()
                        .find(|e| !e.exiting && e.key.as_deref() == Some(key))
                };
                let window = [0.0, 0.0, cfg.w, cfg.h];
                let where_ = || format!("{scene_name} [{}]", cfg.name);
                if let Some(app) = live("app") {
                    let r = app.rect;
                    if (r[0]).abs() > 0.75
                        || (r[1]).abs() > 0.75
                        || (r[2] - cfg.w).abs() > 1.0
                        || (r[3] - cfg.h).abs() > 1.0
                    {
                        failures.push(format!("{} app rect {r:?} != window {window:?}", where_()));
                    }
                } else {
                    failures.push(format!("{} missing app root", where_()));
                }
                let mut top_bottom = None;
                let mut body_range = None;
                let mut status_top = None;
                for (key, label) in [("top", "top bar"), ("body", "body"), ("status-bar", "status bar")] {
                    if let Some(el) = live(key) {
                        if el.rect[2] <= 0.0 || el.rect[3] <= 0.0 || !ui_rect_inside(el.rect, window) {
                            failures.push(format!("{} {label} out of window: {:?}", where_(), el.rect));
                        }
                        match key {
                            "top" => top_bottom = Some(el.rect[1] + el.rect[3]),
                            "body" => {
                                body_range = Some((
                                    el.rect[1],
                                    el.rect[1] + el.rect[3],
                                    el.rect[0],
                                    el.rect[0] + el.rect[2],
                                ))
                            }
                            "status-bar" => status_top = Some(el.rect[1]),
                            _ => {}
                        }
                    } else {
                        failures.push(format!("{} missing {label}", where_()));
                    }
                }
                if let (Some(tb), Some((bt, bb, _, _))) = (top_bottom, body_range) {
                    if bt < tb - 0.75 {
                        failures.push(format!("{} top bar overlaps body: {tb} > {bt}", where_()));
                    }
                    if bb > status_top.unwrap_or(cfg.h) + 0.75 {
                        failures.push(format!(
                            "{} body overlaps status bar: body bottom {bb} > status top {:?}",
                            where_(),
                            status_top
                        ));
                    }
                }
                if let (Some((bt, bb, bl, br)), Some(side)) = (body_range, live("sidebar")) {
                    let bounds = [bl, bt, br, bb];
                    if !ui_rect_inside(side.rect, bounds) {
                        failures.push(format!(
                            "{} sidebar {:?} outside body {bounds:?}",
                            where_(),
                            side.rect
                        ));
                    }
                }
                if let (Some((bt, bb, bl, br)), Some(main)) = (body_range, live("main")) {
                    let bounds = [bl, bt, br, bb];
                    if !ui_rect_inside(main.rect, bounds) || main.rect[2] <= 0.0 || main.rect[3] <= 0.0 {
                        failures.push(format!("{} main pane {:?} outside body {bounds:?}", where_(), main.rect));
                    }
                }
                for key in overlay_keys {
                    if let Some(el) = live(key) {
                        if el.rect[2] <= 0.0 || el.rect[3] <= 0.0 || !ui_rect_inside(el.rect, window) {
                            failures.push(format!(
                                "{} overlay {key} out of window: {:?}",
                                where_(),
                                el.rect
                            ));
                        }
                    }
                }
                // Sidebar and status bar content must stay inside their containers: long file
                // names, branch names, messages, or problem summaries must not push controls
                // outside the panel or window.
                // Every visible button must remain fully inside the window: this catches
                // toolbars that push controls off-screen on narrow panes or long labels.
                for el in &elements {
                    if el.exiting || el.role != "button" || el.rect[2] <= 0.0 || el.rect[3] <= 0.0 {
                        continue;
                    }
                    if !ui_rect_inside(el.rect, window) {
                        failures.push(format!(
                            "{} button out of window: {} {:?} ({:?})",
                            where_(),
                            el.path,
                            el.rect,
                            el.text
                        ));
                    }
                }
                for key in ["sidebar", "status-bar", "history-selected"] {
                    if let Some(container) = live(key) {
                        let bounds = container.rect;
                        let prefix = format!("{}/", container.path.trim_end_matches('/'));
                        for el in &elements {
                            if el.exiting || el.rect[2] <= 0.0 || el.rect[3] <= 0.0 {
                                continue;
                            }
                            if !el.path.starts_with(&prefix) {
                                continue;
                            }
                            if !ui_rect_inside(el.rect, bounds) {
                                failures.push(format!(
                                    "{} {key} descendant overflows {:?} > {:?}: {} ({:?})",
                                    where_(),
                                    el.rect,
                                    bounds,
                                    el.path,
                                    el.text
                                ));
                            }
                        }
                    }
                }
                if let Some(card) = live("diagram-card") {
                    let viewport = live("md-scroll")
                        .or_else(|| live("md-scroll-1"))
                        .map(|e| e.rect);
                    if let Some(vp) = viewport {
                        let card_right = card.rect[0] + card.rect[2];
                        let vp_right = vp[0] + vp[2];
                        if card.rect[0] < vp[0] - 1.0 || card_right > vp_right + 1.0 {
                            failures.push(format!(
                                "{} diagram card clips horizontally: card {:?} vs viewport {vp:?}",
                                where_(),
                                card.rect
                            ));
                        }
                    }
                }
                if live("shortcuts-card").is_some() {
                    for el in &elements {
                        if el.exiting || !el.path.contains("shortcuts-card") || el.text.is_none() {
                            continue;
                        }
                        if el.text_cut {
                            failures.push(format!(
                                "{} shortcuts text clipped: {:?} in {}",
                                where_(),
                                el.text,
                                el.path
                            ));
                        }
                    }
                }
                if live("prompt-card").is_some()
                    || live("palette-card").is_some()
                    || live("shortcuts-card").is_some()
                {
                    let focused = elements
                        .iter()
                        .find(|e| e.focused && !e.exiting && !e.inert);
                    match focused {
                        Some(el) => {
                            if !ui_rect_inside(el.rect, window) {
                                failures.push(format!(
                                    "{} modal focused element {} out of window: {:?}",
                                    where_(),
                                    el.path,
                                    el.rect
                                ));
                            }
                        }
                        None => failures.push(format!("{} modal open without focus", where_())),
                    }
                }
                // Any visible interactive button must have a real drawn box inside the window.
                for el in &elements {
                    if el.exiting || el.inert || el.role != "button" {
                        continue;
                    }
                    if el.rect[2] <= 0.0 || el.rect[3] <= 0.0 {
                        failures.push(format!(
                            "{} button {} zero-sized rect {:?}",
                            where_(),
                            el.path,
                            el.rect
                        ));
                    } else if !ui_rect_inside(el.rect, window) && el.visible[2] > 0.5 && el.visible[3] > 0.5 {
                        failures.push(format!(
                            "{} visible button {} spills outside window: {:?}",
                            where_(),
                            el.path,
                            el.rect
                        ));
                    }
                }
            }
        }
        assert!(
            failures.is_empty(),
            "UI audit found {} issue(s):\n{}",
            failures.len(),
            failures.iter().take(80).cloned().collect::<Vec<_>>().join("\n")
        );
    }


    fn wait_for_viewer_image(rt: &mut rune::Runtime<App>, rel: &str) -> bool {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
        while std::time::Instant::now() < deadline {
            rt.update(|s, tx| {
                crate::app::poll(s, 0.016, tx);
            });
            rt.frame(1.0 / 60.0);
            let ready = rt.state.image_store.ready_count() > 0
                && rt
                    .state
                    .tabs
                    .iter()
                    .find(|t| t.rel == rel)
                    .and_then(|t| rt.state.image_natural_for(t))
                    .is_some();
            if ready {
                rt.update(|s, tx| {
                    crate::app::poll(s, 0.016, tx);
                });
                for _ in 0..3 {
                    rt.frame(1.0 / 60.0);
                }
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        false
    }

    fn element_texts(rt: &rune::Runtime<App>) -> Vec<String> {
        rt.elements()
            .into_iter()
            .filter(|e| !e.exiting)
            .filter_map(|e| e.text)
            .collect()
    }

    #[test]
    fn image_viewer_ui_renders_zooms_wheel_pinch_pans_and_shows_status() {
        let dir = std::env::temp_dir().join(format!("tinta-image-ui-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("pic.png"), demo::DEMO_PNG).unwrap();
        std::fs::write(dir.join("notes.txt"), "hello\n").unwrap();
        std::fs::copy("assets/icon-1024.png", dir.join("big.png")).unwrap();
        let mut app = App::load(dir.clone(), Some("pic.png".to_string()));
        app.open_file("notes.txt");
        app.activate_tab(0);
        let mut rt = rune::Runtime::new(app, ui::view, (1180.0, 760.0), Env::new(true, 1.0));
        rt.update(|s, _| s.set_media_waker(std::sync::Arc::new(|| {})));
        rt.frame(0.0);
        assert!(wait_for_viewer_image(&mut rt, "pic.png"), "PNG decoded");
        let elements = rt.elements();
        let roles: Vec<_> = elements.iter().map(|e| e.role).collect();
        assert!(roles.contains(&"image"));
        assert!(rt.find("image-pane").is_some(), "image pane rendered");
        assert!(rt.find("image-content").is_some(), "image content rendered");
        assert!(rt.find("editor").is_none(), "raster image tab has no text editor");
        let texts = element_texts(&rt);
        assert!(texts.iter().any(|t| t == "16 × 16"), "dimensions in status bar: {texts:?}");
        assert!(texts.iter().any(|t| t == "PNG"), "format in status bar");
        assert!(texts.iter().any(|t| t == "Fit (100%)"), "fit percentage in status bar");
        // The viewer pane owns focus when the tab opens.
        rt.update(|s, tx| s.focus_editor(tx));
        rt.frame(1.0 / 60.0);
        let pane_focused = rt
            .elements()
            .iter()
            .any(|e| e.key.as_deref() == Some("image-pane") && e.focused);
        assert!(pane_focused, "image pane receives focus");

        // Cmd+/-/0/1 zoom the image instead of changing the font or switching tabs.
        let press = |rt: &mut rune::Runtime<App>, key: Key| {
            rt.update(|s, tx| {
                assert!(
                    app::on_key(s, &rune::KeyEvent { key, mods: Mods::CMD }, tx),
                    "shortcut consumed"
                );
            });
            rt.frame(1.0 / 60.0);
        };
        press(&mut rt, Key::Command('-'));
        let zoom = rt.state.tabs[0].image_view.manual_zoom.unwrap();
        assert!((zoom - 1.0 / std::f32::consts::SQRT_2).abs() < 1e-3);
        assert!(element_texts(&rt).iter().any(|t| t == "71%"), "zoom status updates");
        press(&mut rt, Key::Command('1'));
        assert_eq!(rt.state.tabs[0].image_view.manual_zoom, Some(1.0));
        assert_eq!(rt.state.active, 0, "Cmd+1 zooms image instead of switching to tab 1");
        assert!(element_texts(&rt).iter().any(|t| t == "100%"));
        press(&mut rt, Key::Command('0'));
        assert!(rt.state.tabs[0].image_view.manual_zoom.is_none());
        for _ in 0..20 {
            press(&mut rt, Key::Command('='));
        }
        assert_eq!(rt.state.tabs[0].image_view.manual_zoom, Some(16.0));
        assert!(element_texts(&rt).iter().any(|t| t == "1600%"));
        for _ in 0..40 {
            press(&mut rt, Key::Command('-'));
        }
        assert_eq!(rt.state.tabs[0].image_view.manual_zoom, Some(0.1));
        assert!(element_texts(&rt).iter().any(|t| t == "10%"));
        press(&mut rt, Key::Command('0'));

        let (px, py) = rt.find("image-pane").expect("image pane");
        // Cmd/Ctrl + wheel zooms about the pointer.
        rt.wheel_event(
            rune::WheelEvent::new(0.0, -20.0)
                .at(px, py)
                .mods(Mods { cmd: true, ..Mods::NONE }),
        );
        rt.frame(1.0 / 60.0);
        let wheel_zoom = rt.state.tabs[0].image_view.manual_zoom.expect("wheel zoom sets manual zoom");
        assert!(wheel_zoom > 1.0, "Cmd+wheel up zooms in: {wheel_zoom}");
        // Trackpad pinch zooms too.
        press(&mut rt, Key::Command('0'));
        rt.magnify_event(rune::MagnifyEvent::new(0.25).at(px, py));
        rt.frame(1.0 / 60.0);
        let pinch_zoom = rt.state.tabs[0].image_view.manual_zoom.expect("pinch sets manual zoom");
        assert!((pinch_zoom - 1.25).abs() < 1e-3, "pinch zooms in: {pinch_zoom}");

        // Open a large image so 100% overflows the pane: plain wheel and drag pan it.
        rt.update(|s, _| s.open_file("big.png"));
        rt.frame(1.0 / 60.0);
        assert!(wait_for_viewer_image(&mut rt, "big.png"), "large PNG decoded");
        let big_index = rt.state.tabs.iter().position(|t| t.rel == "big.png").unwrap();
        press(&mut rt, Key::Command('1'));
        assert_eq!(rt.state.tabs[big_index].image_view.manual_zoom, Some(1.0));
        let pane_rect = rt
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("image-pane"))
            .expect("large image pane")
            .rect;
        let (cx, cy) = (pane_rect[0] + pane_rect[2] * 0.5, pane_rect[1] + pane_rect[3] * 0.5);
        rt.wheel_event(rune::WheelEvent::new(20.0, 30.0).at(cx, cy));
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.tabs[big_index].image_view.pan, [20.0, 30.0]);
        rt.pointer_move(cx, cy);
        rt.pointer_down(cx, cy);
        rt.frame(1.0 / 60.0);
        rt.pointer_move(cx + 60.0, cy + 30.0);
        rt.frame(1.0 / 60.0);
        rt.pointer_up(cx + 60.0, cy + 30.0);
        rt.frame(1.0 / 60.0);
        let pan = rt.state.tabs[big_index].image_view.pan;
        assert!(pan[0] > 20.0 && pan[1] > 30.0, "drag pans the zoomed image: {pan:?}");
        // Fit resets pan and zoom.
        press(&mut rt, Key::Command('0'));
        assert!(rt.state.tabs[big_index].image_view.manual_zoom.is_none());
        assert_eq!(rt.state.tabs[big_index].image_view.pan, [0.0, 0.0]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn svg_tab_ui_toggles_source_preview_formats_and_updates_live() {
        let dir = std::env::temp_dir().join(format!("tinta-svg-ui-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let source = r##"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><rect width="8" height="8" fill="#00ff00"/></svg>"##;
        std::fs::write(dir.join("badge.svg"), source).unwrap();
        let app = App::load(dir.clone(), Some("badge.svg".to_string()));
        let mut rt = rune::Runtime::new(app, ui::view, (1180.0, 760.0), Env::new(true, 1.0));
        rt.update(|s, _| s.set_media_waker(std::sync::Arc::new(|| {})));
        rt.frame(0.0);
        assert!(wait_for_viewer_image(&mut rt, "badge.svg"), "SVG preview rendered");
        assert!(rt.find("image-pane").is_some(), "SVG opens in rendered preview");
        assert!(rt.find("editor").is_none());
        let texts = element_texts(&rt);
        assert!(texts.iter().any(|t| t == "8 × 8"));
        assert!(texts.iter().any(|t| t == "SVG"));
        assert!(texts.iter().any(|t| t == "Fit (100%)"));

        // Header segmented control switches to source editing, and the XML formatter works there.
        rt.update(|s, _| s.set_view_for_group(app::GroupId::Left, app::ViewMode::Source));
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.find("editor").is_some(), "SVG source editor rendered");
        assert!(rt.find("image-pane").is_none());
        rt.update(|s, tx| {
            assert!(app::on_key(
                s,
                &rune::KeyEvent {
                    key: Key::Text("f".into()),
                    mods: Mods { cmd: true, alt: true, shift: true, ..Mods::NONE },
                },
                tx
            ));
        });
        rt.frame(1.0 / 60.0);
        let formatted = rt.state.tabs[0].edit.text.clone();
        assert_ne!(formatted, source);
        assert!(formatted.contains("\n"));
        assert!(rt.state.status.as_ref().is_some_and(|(m, _)| m.contains("Formatted badge.svg")));

        // Back to preview, edit the live buffer: the preview re-renders with new dimensions.
        rt.update(|s, _| s.set_view_for_group(app::GroupId::Left, app::ViewMode::Preview));
        rt.frame(1.0 / 60.0);
        let edited = r##"<svg xmlns="http://www.w3.org/2000/svg" width="12" height="6"><rect width="12" height="6" fill="#f80"/></svg>"##;
        rt.update(|s, _| s.tabs[0].edit.replace_text(edited.to_string()));
        assert!(wait_for_viewer_image(&mut rt, "badge.svg"), "edited SVG rendered");
        let texts = element_texts(&rt);
        assert!(texts.iter().any(|t| t == "12 × 6"), "live dimensions update: {texts:?}");

        // Broken source surfaces an explicit decoder error in the pane.
        rt.update(|s, _| s.tabs[0].edit.replace_text("<svg><rect".to_string()));
        rt.frame(1.0 / 60.0);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            rt.update(|s, tx| {
                crate::app::poll(s, 0.016, tx);
            });
            rt.frame(1.0 / 60.0);
            if element_texts(&rt).iter().any(|t| t.contains("Could not display image")) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(
            element_texts(&rt).iter().any(|t| t.contains("Could not display image")),
            "decode failure message shown"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn image_tab_renders_in_right_split_group_and_status_tracks_active_group() {
        let dir = std::env::temp_dir().join(format!("tinta-image-split-ui-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("pic.png"), demo::DEMO_PNG).unwrap();
        std::fs::write(dir.join("notes.txt"), "hello\n").unwrap();
        let mut app = App::load(dir.clone(), Some("notes.txt".to_string()));
        app.open_file("pic.png");
        app.toggle_split_editor();
        let mut rt = rune::Runtime::new(app, ui::view, (1180.0, 760.0), Env::new(true, 1.0));
        rt.update(|s, _| s.set_media_waker(std::sync::Arc::new(|| {})));
        rt.frame(0.0);
        assert!(wait_for_viewer_image(&mut rt, "pic.png"), "split image decoded");
        assert!(rt.find("image-pane-1").is_some(), "right-group image pane rendered");
        assert!(rt.find("image-content-1").is_some(), "right-group image content rendered");
        let texts = element_texts(&rt);
        assert!(texts.iter().any(|t| t == "16 × 16"));
        assert!(texts.iter().any(|t| t == "PNG"));
        rt.update(|s, tx| {
            assert!(app::on_key(
                s,
                &rune::KeyEvent { key: Key::Command('1'), mods: Mods::CMD },
                tx
            ));
        });
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.active_group, app::GroupId::Right);
        assert_eq!(rt.state.active_tab().unwrap().image_view.manual_zoom, Some(1.0));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn palette_and_completion_selection_wrap_and_accept_pointer_navigation() {
        let mut rt = runtime();
        rt.key(KeyEvent { key: Key::Function(1), mods: Mods::default() });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        let rows = app::palette_rows(&rt.state);
        assert!(rows.len() > 12, "command palette has enough rows to window");
        let n = rows.len();

        // Arrows wrap around at both ends.
        assert_eq!(rt.state.palette.as_ref().unwrap().sel, 0);
        rt.key(KeyEvent { key: Key::Up, mods: Mods::default() });
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.palette.as_ref().unwrap().sel, n - 1, "Up from first wraps to last");
        rt.key(KeyEvent { key: Key::Down, mods: Mods::default() });
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.palette.as_ref().unwrap().sel, 0, "Down from last wraps to first");

        // Arrow navigation still works when focus is not in the palette input.
        rt.update(|_, tx| tx.blur());
        rt.key(KeyEvent { key: Key::Down, mods: Mods::default() });
        rt.frame(1.0 / 60.0);
        rt.key(KeyEvent { key: Key::Down, mods: Mods::default() });
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.palette.as_ref().unwrap().sel, 2, "global arrows move selection without input focus");

        // Hovering a row selects it and keeps the window anchored under the pointer.
        let (hx, hy) = rt.find("palette-row-5").expect("hover row");
        rt.pointer_move(hx, hy);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.palette.as_ref().unwrap().sel, 5, "hover selects the row");
        assert!(rt.find("palette-row-5").is_some(), "window stays stable while hovering");
        assert_eq!(rt.state.palette.as_ref().unwrap().sel, 5, "no hover runaway on redraw");

        // Mouse wheel moves the selection over the palette.
        rt.wheel_event(rune::WheelEvent::new(0.0, 24.0).at(hx, hy));
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.palette.as_ref().unwrap().sel, 6, "wheel down selects next row");
        rt.wheel_event(rune::WheelEvent::new(0.0, -24.0).at(hx, hy));
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.palette.as_ref().unwrap().sel, 5, "wheel up selects previous row");

        // Completion popup wraps arrows, selects by hover without runaway, and supports wheel.
        rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
        rt.frame(1.0 / 60.0);
        let mut rt = runtime();
        rt.update(|s, _| {
            s.focus_group(app::GroupId::Left);
            let idx = s.group_active(app::GroupId::Left);
            let tab = s.tab_mut_in(app::GroupId::Left, idx).unwrap();
            tab.edit.replace_text("x".to_string());
            tab.edit.set_caret(1);
            let items: Vec<_> = (0..15)
                .map(|i| app::CompletionItem {
                    label: format!("item_{i:02}"),
                    detail: String::new(),
                    kind: app::CompletionKind::Word,
                    template: None,
                    insert_text: None,
                    filter_text: None,
                    sort_text: None,
                    edit_range: None,
                    documentation: None,
                    deprecated: false,
                })
                .collect();
            s.completion_start.set(0);
            s.completion = Some(app::CompletionState {
                all: items.clone(),
                items,
                selected: 0,
                start: 0,
                end: 1,
                prefix: "x".to_string(),
                group: app::GroupId::Left,
            });
        });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        rt.key(KeyEvent { key: Key::Up, mods: Mods::default() });
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.completion.as_ref().unwrap().selected, 14, "completion Up wraps to last");
        rt.key(KeyEvent { key: Key::Down, mods: Mods::default() });
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.completion.as_ref().unwrap().selected, 0, "completion Down wraps to first");
        let (cx, cy) = rt.find("completion-row-6").expect("visible completion row");
        rt.pointer_move(cx, cy);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.completion.as_ref().unwrap().selected, 6, "completion hover selects row");
        assert!(rt.find("completion-row-6").is_some(), "completion window stays under pointer");
        rt.wheel_event(rune::WheelEvent::new(0.0, 24.0).at(cx, cy));
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.completion.as_ref().unwrap().selected, 7, "completion wheel moves selection");
        let _ = n;
    }

    #[test]
    fn git_error_status_opens_details_card_and_actions_dismiss_cleanly() {
        let mut rt = build_app(true).headless_runtime((900.0, 560.0), Env::new(true, 1.0));
        let detail = "To /tmp/remote.git\n ! [rejected]        main -> main (fetch first)\nerror: failed to push some refs to '/tmp/remote.git'\nhint: Updates were rejected because the remote contains work that you do not have";
        rt.update(|s, _| {
            s.git_error = Some(app::GitErrorState {
                summary: "Push rejected: remote has newer commits".to_string(),
                detail: detail.to_string(),
                recovery: Some(app::GitRecovery::NonFastForwardPush),
                open: false,
                copied: false,
            });
            s.set_status("Push rejected: remote has newer commits");
        });
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.find("status-git-error").is_some(), "persistent Git error pill rendered");
        assert!(rt.find("git-error-card").is_none(), "details card starts closed");
        let texts = element_texts(&rt);
        assert!(texts.iter().any(|t| t == "Push rejected: remote has newer commits"));
        assert!(texts.iter().any(|t| t == "Details"));

        // Clicking the status summary opens the detail card with the full stderr and recovery.
        let (sx, sy) = rt.find("status-git-error").expect("Git error status pill");
        rt.pointer_down(sx, sy);
        rt.pointer_up(sx, sy);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.git_error.as_ref().unwrap().open);
        assert!(rt.find("git-error-card").is_some());
        let texts = element_texts(&rt);
        assert!(texts.iter().any(|t| t.contains("Updates were rejected")), "full stderr shown");
        assert!(texts.iter().any(|t| t.contains("Fetch and inspect")));
        assert!(texts.iter().any(|t| t.contains("esc close")));
        let window = [0.0, 0.0, 900.0, 560.0];
        for key in [
            "git-error-card",
            "git-error-scroll",
            "git-error-detail",
            "git-error-fetch-inspect",
            "git-error-copy",
            "git-error-close",
        ] {
            let rect = rt
                .elements()
                .into_iter()
                .find(|e| !e.exiting && e.key.as_deref() == Some(key))
                .unwrap_or_else(|| panic!("missing {key}"))
                .rect;
            assert!(
                rect[0] >= window[0] - 0.75
                    && rect[1] >= window[1] - 0.75
                    && rect[0] + rect[2] <= window[2] + 0.75
                    && rect[1] + rect[3] <= window[3] + 0.75,
                "{key} fits in minimum window: {rect:?}"
            );
        }

        // Copy marks the button as copied without closing the card.
        let (cx, cy) = rt.find("git-error-copy").expect("Copy button");
        rt.pointer_down(cx, cy);
        rt.pointer_up(cx, cy);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.git_error.as_ref().unwrap().copied);
        assert!(element_texts(&rt).iter().any(|t| t == "Copied ✓"));

        // Escape closes the card and dismisses the persistent error.
        rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.git_error.is_none());
        assert!(rt.find("git-error-card").is_none());
        assert!(rt.find("status-git-error").is_none());
        assert!(!rt.state.status.as_ref().is_some_and(|(m, _)| m.contains("Push rejected")));

        // Recovery buttons render for each known failure class.
        for (recovery, key, label) in [
            (app::GitRecovery::DivergedPull, "git-error-pull-rebase", "Pull with rebase"),
            (app::GitRecovery::DivergedPull, "git-error-pull-merge", "Pull with merge"),
            (app::GitRecovery::DivergedPull, "git-error-pull-strategy", "Pull strategy…"),
            (app::GitRecovery::Conflicts, "git-error-open-conflicts", "Open conflicts"),
            (app::GitRecovery::NonFastForwardPush, "git-error-fetch-inspect", "Fetch and inspect"),
            (app::GitRecovery::Auth, "git-error-copy-remote", "Copy remote URL"),
        ] {
            rt.update(|s, _| {
                s.git_error = Some(app::GitErrorState {
                    summary: "Git command failed".to_string(),
                    detail: "fatal: example failure\nhint: next step".to_string(),
                    recovery: Some(recovery),
                    open: true,
                    copied: false,
                });
            });
            rt.frame(1.0 / 60.0);
            rt.frame(1.0 / 60.0);
            assert!(rt.find(key).is_some(), "action {key} rendered");
            let texts = element_texts(&rt);
            assert!(texts.iter().any(|t| t.contains(label)), "label {label} shown");
        }
    }

    #[test]
    fn history_match_ranges_highlight_all_terms_without_overlaps() {
        assert_eq!(ui::history_match_ranges("Keep Needle in Subject", "needle"), vec![(5, 11)]);
        assert_eq!(
            ui::history_match_ranges("Maya Dev fixed zebra-marker", "MAYA zebra"),
            vec![(0, 4), (15, 20)]
        );
        assert_eq!(
            ui::history_match_ranges("foobar", "foo bar"),
            vec![(0, 6)],
            "overlapping terms merge into one range"
        );
        assert_eq!(ui::history_match_ranges("a1b2c3d subject", "b2c3"), vec![(2, 6)]);
        assert!(ui::history_match_ranges("abc", "zzz").is_empty());
        assert!(ui::history_match_ranges("abc", "   ").is_empty());
    }

    #[test]
    fn history_search_ui_debounces_filters_clears_and_shows_empty_state() {
        let dir = std::env::temp_dir().join(format!("tinta-history-search-ui-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let run = |args: &[&str]| {
            let out = test_git().arg("-C").arg(&dir).args(args).output().expect("git runs");
            assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        };
        run(&["init", "-q", "-b", "main"]);
        run(&["config", "core.autocrlf", "false"]);
        run(&["config", "user.email", "t@example.com"]);
        run(&["config", "user.name", "T"]);
        std::fs::write(dir.join("a.txt"), "one\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-q", "-m", "init"]);
        run(&["commit", "-q", "--allow-empty", "-m", "Keep needle in subject"]);
        run(&[
            "commit",
            "-q",
            "--allow-empty",
            "--author=Maya Dev <maya@example.com>",
            "-m",
            "Other change",
        ]);
        let mut app = App::load(dir.clone(), Some("a.txt".to_string()));
        app.dark_override = Some(true);
        app.show_history_view();
        let mut rt = configure_app(rune::App::new(editor_spec(init)).with_state(app))
            .headless_runtime((1180.0, 760.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.find("history-search-input").is_some(), "history search input rendered");
        assert_eq!(rt.state.history.len(), 3);
        let has_clear = |rt: &rune::Runtime<App>| {
            rt.elements()
                .iter()
                .any(|e| e.role == "button" && e.label.as_deref() == Some("Clear history search"))
        };
        assert!(!has_clear(&rt), "clear button hidden while query is empty");
        let wait_for = |rt: &mut rune::Runtime<App>, pred: &dyn Fn(&App) -> bool| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
            while std::time::Instant::now() < deadline {
                rt.frame(1.0 / 60.0);
                if pred(&rt.state) {
                    for _ in 0..2 {
                        rt.frame(1.0 / 60.0);
                    }
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(4));
            }
            panic!("timed out waiting for history search result");
        };

        // Cmd+F focuses history search; typing waits for the debounce before updating results.
        rt.key(KeyEvent { key: Key::Command('f'), mods: Mods::CMD });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        let focused = |rt: &rune::Runtime<App>| {
            rt.elements()
                .iter()
                .any(|e| e.focused && !e.exiting && e.path.contains("history-search-input"))
        };
        assert!(focused(&rt), "Cmd+F focuses the history search field");
        rt.key(KeyEvent { key: Key::Text("needle".into()), mods: Mods::NONE });
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.history_query.text, "needle");
        assert_eq!(rt.state.history.len(), 3, "results wait for the debounce");
        wait_for(&mut rt, &|s| s.history.len() == 1 && s.history[0].subject == "Keep needle in subject");
        let texts = element_texts(&rt);
        assert!(texts.iter().any(|t| t.contains("1 match")), "match count shown: {texts:?}");
        assert!(rt.find("history-row-0").is_some());
        assert!(has_clear(&rt), "clear button appears for a non-empty query");
        assert_eq!(rt.state.history_selected, Some(0));

        // Clearing restores full history and removes the clear button.
        let (cx, cy) = rt
            .elements()
            .into_iter()
            .find(|e| e.role == "button" && e.label.as_deref() == Some("Clear history search"))
            .map(|e| (e.rect[0] + e.rect[2] * 0.5, e.rect[1] + e.rect[3] * 0.5))
            .unwrap();
        rt.pointer_down(cx, cy);
        rt.pointer_up(cx, cy);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.history_query.text.is_empty(), "clear button empties query");
        wait_for(&mut rt, &|s| s.history.len() == 3);
        assert!(!has_clear(&rt), "clear button hides again after clearing");

        // Author search works too.
        rt.update(|s, tx| {
            s.history_query = TextEdit::new("maya");
            s.history_query_changed(tx);
        });
        wait_for(&mut rt, &|s| s.history.len() == 1 && s.history[0].subject == "Other change");

        // Multiple words are ANDed and can match across author and message fields.
        rt.update(|s, tx| {
            s.history_query = TextEdit::new("maya other");
            s.history_query_changed(tx);
        });
        wait_for(&mut rt, &|s| s.history.len() == 1 && s.history[0].subject == "Other change");
        rt.update(|s, tx| {
            s.history_query = TextEdit::new("keep subject");
            s.history_query_changed(tx);
        });
        wait_for(&mut rt, &|s| s.history.len() == 1 && s.history[0].subject == "Keep needle in subject");
        rt.update(|s, tx| {
            s.history_query = TextEdit::new("maya needle");
            s.history_query_changed(tx);
        });
        wait_for(&mut rt, &|s| s.history.is_empty() && !s.history_loading && s.history_query.text == "maya needle");

        // No-match state renders a clear action.
        rt.update(|s, tx| {
            s.history_query = TextEdit::new("no-such-commit");
            s.history_query_changed(tx);
        });
        wait_for(&mut rt, &|s| s.history_query.text == "no-such-commit" && s.history.is_empty() && !s.history_loading);
        let texts = element_texts(&rt);
        assert!(texts.iter().any(|t| t.contains("No commits match")), "no-match message shown: {texts:?}");
        assert!(texts.iter().any(|t| t == "Clear search"), "empty state offers Clear search");

        // Escape clears a non-empty query while keeping History open; a second Escape closes it.
        rt.key(KeyEvent { key: Key::Command('f'), mods: Mods::CMD });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        rt.key(KeyEvent { key: Key::Escape, mods: Mods::NONE });
        rt.frame(1.0 / 60.0);
        assert!(rt.state.history_query.text.is_empty(), "first Escape clears search");
        assert!(rt.state.show_history, "first Escape keeps History open");
        wait_for(&mut rt, &|s| s.history.len() == 3);
        rt.key(KeyEvent { key: Key::Escape, mods: Mods::NONE });
        rt.frame(1.0 / 60.0);
        assert!(!rt.state.show_history, "second Escape closes History");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn coverage_overlay_status_popover_toggle_clear_and_stale_ui() {
        let dir = std::env::temp_dir().join(format!("tinta-coverage-ui-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::create_dir_all(dir.join("coverage")).unwrap();
        std::fs::write(dir.join("src/app.ts"), "const a = 1;\nconst b = 2;\nconst c = 3;\n").unwrap();
        std::fs::write(dir.join("src/other.ts"), "export const x = 1;\n").unwrap();
        std::fs::write(
            dir.join("coverage/lcov.info"),
            "SF:src/app.ts\nDA:1,3\nDA:2,0\nDA:3,2\nBRDA:3,0,0,1\nBRDA:3,0,1,0\nend_of_record\nSF:src/other.ts\nDA:1,5\nend_of_record\n",
        )
        .unwrap();
        let mut app = App::load(dir.clone(), Some("src/app.ts".to_string()));
        app.dark_override = Some(true);
        app.start_initial_coverage();
        assert!(app.coverage.is_some(), "auto-detected report loaded synchronously without a waker");
        let mut rt = configure_app(rune::App::new(editor_spec(init)).with_state(app))
            .headless_runtime((1180.0, 760.0), Env::new(true, 1.0));
        for _ in 0..3 {
            rt.frame(1.0 / 60.0);
        }
        let texts = element_texts(&rt);
        assert!(texts.iter().any(|t| t == "Coverage 67%"), "status summary shown: {texts:?}");
        assert!(rt.find("status-coverage").is_some(), "coverage status pill clickable");
        assert!(rt.find("gutter-line-fill-bar-0").is_some(), "covered gutter bar rendered");
        assert!(rt.find("gutter-line-fill-bar-1").is_some(), "uncovered gutter bar rendered");
        assert!(rt.find("gutter-line-fill-bar-2").is_some(), "partial gutter bar rendered");
        let marker_help: Vec<String> = rt
            .elements()
            .iter()
            .filter(|e| e.help.as_deref().is_some_and(|h| h.starts_with("Line ")))
            .filter_map(|e| e.help.clone())
            .collect();
        assert!(marker_help.iter().any(|h| h.contains("Line 1: covered · 3 hits")), "covered marker help: {marker_help:?}");
        assert!(marker_help.iter().any(|h| h.contains("Line 2: uncovered · 0 hits")), "uncovered marker help: {marker_help:?}");
        assert!(
            marker_help.iter().any(|h| h.contains("Line 3: partial · 2 hits · branches 1/2")),
            "partial branch tooltip: {marker_help:?}"
        );

        let click = |rt: &mut rune::Runtime<App>, (x, y): (f32, f32)| {
            rt.pointer_move(x, y);
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
            rt.frame(1.0 / 60.0);
            rt.frame(1.0 / 60.0);
        };
        let (sx, sy) = rt.find("status-coverage").expect("coverage pill");
        click(&mut rt, (sx, sy));
        assert!(rt.state.coverage_popover_open, "clicking status pill opens coverage actions");
        assert!(rt.find("coverage-popover").is_some());
        let texts = element_texts(&rt);
        for expected in [
            "Active file",
            "Workspace",
            "67% lines · 50% branches",
            "75% lines · 50% branches",
            "Load Report…",
            "Refresh",
            "Hide overlay",
            "Clear",
        ] {
            assert!(texts.iter().any(|t| t == expected), "popover text {expected:?} missing: {texts:?}");
        }

        let click_button = |rt: &mut rune::Runtime<App>, label: &str| {
            let rect = rt
                .elements()
                .into_iter()
                .find(|e| e.role == "button" && e.label.as_deref() == Some(label) && e.path.contains("coverage-popover"))
                .map(|e| e.rect)
                .unwrap_or_else(|| panic!("missing coverage button {label}"));
            click(rt, (rect[0] + rect[2] * 0.5, rect[1] + rect[3] * 0.5));
        };

        click_button(&mut rt, "Hide overlay");
        assert!(!rt.state.coverage_visible, "toggle hides the overlay");
        assert!(rt.state.coverage_popover_open, "actions stay open after toggling");
        assert!(rt.find("gutter-line-fill-bar-0").is_none(), "gutter bar and overlay disappear when hidden");
        let texts = element_texts(&rt);
        assert!(texts.iter().any(|t| t == "Coverage hidden"), "status reflects hidden overlay: {texts:?}");
        assert!(texts.iter().any(|t| t == "Show overlay"), "button label flips: {texts:?}");
        click_button(&mut rt, "Show overlay");
        assert!(rt.state.coverage_visible);
        assert!(rt.find("gutter-line-fill-bar-0").is_some());

        // Editing marks stale; overlay stays but dims and the popover explains why.
        rt.update(|s, tx| {
            s.tabs[0].edit.insert("// edit\n");
            s.note_edit(tx);
        });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.coverage_is_stale("src/app.ts"));
        let texts = element_texts(&rt);
        assert!(texts.iter().any(|t| t == "Coverage 67% stale"), "status shows stale: {texts:?}");
        assert!(
            texts.iter().any(|t| t.contains("Coverage may be stale")),
            "popover explains stale state: {texts:?}"
        );
        assert!(
            rt.elements().iter().any(|e| e.help.as_deref().is_some_and(|h| h.contains("stale"))),
            "line tooltip marks stale"
        );

        // Escape closes the popover before any other Escape handling.
        rt.key(KeyEvent { key: Key::Escape, mods: Mods::NONE });
        rt.frame(1.0 / 60.0);
        assert!(!rt.state.coverage_popover_open);
        assert!(rt.state.coverage.is_some());
        let (sx, sy) = rt.find("status-coverage").expect("coverage pill");
        click(&mut rt, (sx, sy));
        click_button(&mut rt, "Clear");
        assert!(rt.state.coverage.is_none(), "Clear unloads the report");
        assert!(!rt.state.coverage_popover_open);
        assert!(rt.find("status-coverage").is_none(), "status pill disappears when cleared");
        let _ = std::fs::remove_dir_all(&dir);
    }

}
