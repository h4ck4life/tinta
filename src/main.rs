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
mod demo;
mod theme;
mod ui;

use std::path::PathBuf;

use rune::{AppSpec, KeyEvent, TextEdit, Tx};

use crate::app::{App, Palette, PaletteKind};

fn init() -> App {
    if std::env::var_os("TINTA_DEMO").is_some() {
        return demo::demo_app();
    }
    let (root, open_rel) = resolve_root();
    App::load(root, open_rel)
}

fn init_demo() -> App {
    demo::demo_app()
}

fn build_app(demo: bool) -> rune::App<App> {
    let spec = AppSpec {
        scenes: &[
            ("source", scene_source),
            ("preview", scene_preview),
            ("guide", scene_guide),
            ("diagram", scene_diagram),
            ("diagram-paper", scene_diagram_paper),
            ("diff", scene_diff),
            ("diff-split", scene_diff_split),
            ("palette", scene_palette),
            ("commands", scene_commands),
            ("light", scene_light),
            ("light-diff", scene_light_diff),
        ],
        fonts: rune_theme_opencode::FONTS,
        families: rune_theme_opencode::FAMILIES,
        setup: None,
        poll: Some(poll),
        on_key: Some(on_key),
        ..AppSpec::new("tinta", (1180.0, 760.0), if demo { init_demo } else { init }, ui::view)
    };
    rune::App::new(spec).modifier_keys()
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
    if path.is_file() {
        let parent = path.parent().map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
        let name = path.file_name().map(|n| n.to_string_lossy().replace('\\', "/"));
        (parent, name)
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

fn scene_light(s: &mut App) {
    s.dark_override = Some(false);
    scene_preview(s);
}

fn scene_light_diff(s: &mut App) {
    s.dark_override = Some(false);
    scene_diff(s);
}

fn on_key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    app::on_key(s, ev, tx)
}

fn poll(s: &mut App, dt: f64, tx: &mut Tx) -> bool {
    app::poll(s, dt, tx)
}

fn main() {
    build_app(false).run();
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune::{Env, Key, Mods};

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
}
