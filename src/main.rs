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
    let (root, mut open_rel) = resolve_root();
    if open_rel.is_none() {
        if let Ok(open) = std::env::var("TINTA_OPEN") {
            if !open.is_empty() {
                open_rel = Some(open);
            }
        }
    }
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
            ("diff-one", scene_diff_one),
            ("find", scene_find),
            ("search", scene_search),
            ("newfile", scene_newfile),
            ("delete", scene_delete),
            ("palette", scene_palette),
            ("commands", scene_commands),
            ("branches", scene_branches),
            ("scm", scene_scm),
            ("python", scene_python),
            ("typescript", scene_typescript),
            ("bigfont", scene_bigfont),
            ("bigpreview", scene_bigpreview),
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
    rune::App::new(spec)
        .modifier_keys()
        // No wheel easing / trackpad coasting: scrolling lands exactly where the gesture ends.
        .wheel_glide(false)
        .trackpad_momentum(false)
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
    s.find = Some(app::FindState { query, matches, index: 0 });
}

fn scene_search(s: &mut App) {
    s.show_changes = false;
    s.sidebar_open = true;
    s.sidebar_tab = app::SidebarTab::Search;
    s.search_query = TextEdit::new("mermaid");
    s.run_search();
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

fn scene_scm(s: &mut App) {
    s.show_changes = false;
    s.sidebar_open = true;
    s.sidebar_tab = app::SidebarTab::Changes;
    s.active = 0;
    if let Some(t) = s.tabs.get_mut(0) {
        t.view = app::ViewMode::Split;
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

fn on_key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    app::on_key(s, ev, tx)
}

fn poll(s: &mut App, dt: f64, tx: &mut Tx) -> bool {
    app::poll(s, dt, tx)
}

fn main() {
    // Dock / taskbar / window icon: on macOS Rune applies this to NSApplication once the app
    // launches; on Windows and Linux it applies to windows opened after this call.
    let _ = rune::set_app_icon(include_bytes!("../assets/icon.png").to_vec());
    build_app(false).run();
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune::{Env, Key, Mods, PointerButton};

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
            let out = std::process::Command::new("git").arg("-C").arg(&dir).args(args).output().expect("git runs");
            assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        };
        run(&["init", "-q"]);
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
            let out = std::process::Command::new("git").arg("-C").arg(&dir).args(args).output().expect("git runs");
            assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
            String::from_utf8_lossy(&out.stdout).into_owned()
        };
        run(&["init", "-q"]);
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
            let out = std::process::Command::new("git").arg("-C").arg(&dir).args(args).output().expect("git runs");
            assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        };
        run(&["init", "-q"]);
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
