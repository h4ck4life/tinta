//! Tiny human-readable state file for session/user preferences.
//!
//! Tinta deliberately avoids a serialization dependency: the file is a flat `key=value` list
//! with escaped strings. Unknown keys are ignored so older/newer builds can share the file.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicU64;

static SAVE_SEQ: AtomicU64 = AtomicU64::new(0);

/// Persisted per-tab display state (view mode and diagram preset) keyed by relative path.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TabLayout {
    pub rel: String,
    /// "source", "split" or "preview"; validated by the app when restoring.
    pub view: String,
    pub diagram_style: usize,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Settings {
    pub font_size: Option<f32>,
    pub sidebar_w: Option<f32>,
    pub sidebar_open: Option<bool>,
    pub sidebar_tab: Option<String>,
    /// Fraction of the editor area used by the left split group (0.2–0.8).
    pub split_ratio: Option<f32>,
    pub dark_override: Option<bool>,
    pub scroll_sync: Option<bool>,
    pub word_wrap: Option<bool>,
    pub auto_save: Option<bool>,
    /// Git pull strategy: "ff-only", "merge" or "rebase".
    pub pull_mode: Option<String>,
    /// Space-separated Git push options (stored without `-o`).
    pub push_options: Option<String>,
    /// Workspace-relative files that were open in the left group, in tab order.
    pub open_files: Vec<String>,
    /// Workspace-relative path of the active left tab.
    pub active_file: Option<String>,
    /// Workspace-relative files in the right split group (empty when unsplit).
    pub right_open_files: Vec<String>,
    pub right_active_file: Option<String>,
    /// Focused group when split: "left" or "right".
    pub active_group: Option<String>,
    /// Workspace this state belongs to (absolute path). Prevents restoring tabs into another repo.
    pub root: Option<String>,
    /// True when tab lists were explicitly saved (including an intentionally empty session).
    pub session_saved: Option<bool>,
    /// Per-tab view mode and diagram preset. Unknown/missing entries use defaults.
    pub tab_layouts: Vec<TabLayout>,
}

impl Settings {
    pub fn parse(text: &str) -> Settings {
        let mut s = Settings::default();
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((key, raw)) = line.split_once('=') else { continue };
            let val = unescape(raw.trim());
            match key.trim() {
                "font_size" => s.font_size = val.parse::<f32>().ok().filter(|v| v.is_finite()),
                "sidebar_w" => s.sidebar_w = val.parse::<f32>().ok().filter(|v| v.is_finite()),
                "sidebar_open" => s.sidebar_open = parse_bool(&val),
                "sidebar_tab" => s.sidebar_tab = (!val.is_empty()).then_some(val),
                "split_ratio" => s.split_ratio = val.parse::<f32>().ok().filter(|v| v.is_finite()),
                "dark_override" => s.dark_override = parse_bool(&val),
                "scroll_sync" => s.scroll_sync = parse_bool(&val),
                "word_wrap" => s.word_wrap = parse_bool(&val),
                "auto_save" => s.auto_save = parse_bool(&val),
                "pull_mode" => s.pull_mode = (!val.is_empty()).then_some(val),
                "push_options" => s.push_options = (!val.is_empty()).then_some(val),
                "root" => s.root = (!val.is_empty()).then_some(val),
                "active_file" => s.active_file = (!val.is_empty()).then_some(val),
                "right_active_file" => s.right_active_file = (!val.is_empty()).then_some(val),
                "active_group" => s.active_group = (!val.is_empty()).then_some(val),
                "session_saved" => s.session_saved = parse_bool(&val),
                "tab_layout" => {
                    let mut parts = raw.trim().splitn(3, '\t');
                    if let (Some(rel), Some(view)) = (parts.next(), parts.next()) {
                        let rel = unescape(rel);
                        let view = unescape(view);
                        if !rel.is_empty() && !view.is_empty() {
                            let diagram_style = parts.next().and_then(|v| v.parse().ok()).unwrap_or(0);
                            if let Some(existing) = s.tab_layouts.iter_mut().find(|l| l.rel == rel) {
                                existing.view = view;
                                existing.diagram_style = diagram_style;
                            } else {
                                s.tab_layouts.push(TabLayout { rel, view, diagram_style });
                            }
                        }
                    }
                }
                "open_file" => {
                    if !val.is_empty() {
                        s.open_files.push(val);
                    }
                }
                "right_open_file" => {
                    if !val.is_empty() {
                        s.right_open_files.push(val);
                    }
                }
                _ => {}
            }
        }
        dedup_in_place(&mut s.open_files);
        dedup_in_place(&mut s.right_open_files);
        s
    }

    pub fn render(&self) -> String {
        let mut out = String::from("# Tinta state — safe to delete\n");
        if let Some(v) = self.font_size {
            out.push_str(&format!("font_size={v}\n"));
        }
        if let Some(v) = self.sidebar_w {
            out.push_str(&format!("sidebar_w={v}\n"));
        }
        if let Some(v) = self.sidebar_open {
            out.push_str(&format!("sidebar_open={v}\n"));
        }
        if let Some(v) = &self.sidebar_tab {
            out.push_str(&format!("sidebar_tab={}\n", escape(v)));
        }
        if let Some(v) = self.split_ratio {
            out.push_str(&format!("split_ratio={v}\n"));
        }
        if let Some(v) = self.dark_override {
            out.push_str(&format!("dark_override={v}\n"));
        }
        if let Some(v) = self.scroll_sync {
            out.push_str(&format!("scroll_sync={v}\n"));
        }
        if let Some(v) = self.word_wrap {
            out.push_str(&format!("word_wrap={v}\n"));
        }
        if let Some(v) = self.auto_save {
            out.push_str(&format!("auto_save={v}\n"));
        }
        if let Some(v) = &self.pull_mode {
            out.push_str(&format!("pull_mode={}\n", escape(v)));
        }
        if let Some(v) = &self.push_options {
            out.push_str(&format!("push_options={}\n", escape(v)));
        }
        if let Some(v) = &self.root {
            out.push_str(&format!("root={}\n", escape(v)));
        }
        if let Some(v) = self.session_saved {
            out.push_str(&format!("session_saved={v}\n"));
        }
        for layout in &self.tab_layouts {
            out.push_str(&format!(
                "tab_layout={}\t{}\t{}\n",
                escape(&layout.rel),
                escape(&layout.view),
                layout.diagram_style
            ));
        }
        if let Some(v) = &self.active_file {
            out.push_str(&format!("active_file={}\n", escape(v)));
        }
        for f in &self.open_files {
            out.push_str(&format!("open_file={}\n", escape(f)));
        }
        if let Some(v) = &self.right_active_file {
            out.push_str(&format!("right_active_file={}\n", escape(v)));
        }
        if let Some(v) = &self.active_group {
            out.push_str(&format!("active_group={}\n", escape(v)));
        }
        for f in &self.right_open_files {
            out.push_str(&format!("right_open_file={}\n", escape(f)));
        }
        out
    }

    pub fn load(path: &Path) -> Settings {
        std::fs::read_to_string(path).map(|t| Settings::parse(&t)).unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        // Write to a unique sibling then rename, so concurrent windows/processes cannot
        // interleave temp files and a crash cannot leave a truncated state file.
        let seq = SAVE_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let tmp = path.with_extension(format!("tmp.{}.{seq}", std::process::id()));
        std::fs::write(&tmp, self.render())?;
        if let Err(err) = std::fs::rename(&tmp, path) {
            let _ = std::fs::remove_file(&tmp);
            return Err(err);
        }
        Ok(())
    }
}

fn dedup_in_place(v: &mut Vec<String>) {
    let mut seen = std::collections::HashSet::new();
    v.retain(|item| seen.insert(item.clone()));
}

fn parse_bool(s: &str) -> Option<bool> {
    match s {
        "true" | "1" | "yes" => Some(true),
        "false" | "0" | "no" => Some(false),
        _ => None,
    }
}

fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            _ => out.push(c),
        }
    }
    out
}

fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('t') => out.push('\t'),
            Some('\\') => out.push('\\'),
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            None => out.push('\\'),
        }
    }
    out
}

/// Deterministic per-window/workspace session file beside the main state file. Each workspace
/// and secondary window gets its own file so one window never overwrites another's tabs/layout.
pub fn session_path(state_path: &Path, window_id: &str, root: &str) -> PathBuf {
    let mut hash: u64 = 0xcbf29ce484222325;
    let state_name = state_path.to_string_lossy();
    let key = format!("{state_name}\0{window_id}\0{root}");
    for &byte in key.as_bytes() {
        hash ^= byte as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    let dir = state_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    dir.join("sessions").join(format!("window-{hash:016x}.conf"))
}

/// Per-user state path, overridable with `TINTA_CONFIG` (handy for tests and portable setups).
pub fn default_path() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("TINTA_CONFIG") {
        if !p.is_empty() {
            return Some(PathBuf::from(p));
        }
    }
    if cfg!(target_os = "macos") {
        let home = std::env::var_os("HOME")?;
        return Some(PathBuf::from(home).join("Library/Application Support/tinta/state.conf"));
    }
    if cfg!(target_os = "windows") {
        let base = std::env::var_os("APPDATA").or_else(|| std::env::var_os("LOCALAPPDATA"))?;
        return Some(PathBuf::from(base).join("tinta").join("state.conf"));
    }
    if let Some(base) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(base).join("tinta").join("state.conf"));
    }
    let home = std::env::var_os("HOME")?;
    Some(PathBuf::from(home).join(".config/tinta/state.conf"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_all_fields_and_escapes() {
        let s = Settings {
            font_size: Some(15.0),
            sidebar_w: Some(320.0),
            sidebar_open: Some(false),
            sidebar_tab: Some("search".into()),
            split_ratio: Some(0.37),
            dark_override: Some(true),
            scroll_sync: Some(false),
            word_wrap: Some(true),
            auto_save: Some(true),
            pull_mode: Some("rebase".into()),
            push_options: Some("ci.skip merge_request.create".into()),
            open_files: vec!["src/main.rs".into(), "docs/a b=c\\d\n.md".into()],
            active_file: Some("src/main.rs".into()),
            right_open_files: vec!["web/app.ts".into()],
            right_active_file: Some("web/app.ts".into()),
            active_group: Some("right".into()),
            root: Some("/tmp/ws".into()),
            session_saved: Some(true),
            tab_layouts: vec![
                TabLayout { rel: "src/main.rs".into(), view: "split".into(), diagram_style: 2 },
                TabLayout { rel: "docs/a\tb.md".into(), view: "preview".into(), diagram_style: 0 },
            ],
        };
        let text = s.render();
        assert_eq!(Settings::parse(&text), s);
    }

    #[test]
    fn ignores_unknown_and_malformed_values() {
        let s = Settings::parse("unknown=1\nfont_size=nan\nsidebar_w=oops\nsidebar_open=yes\n# c\nopen_file=a\nopen_file=a\n");
        assert_eq!(s.font_size, None);
        assert_eq!(s.sidebar_w, None);
        assert_eq!(s.sidebar_open, Some(true));
        assert_eq!(s.open_files, vec!["a".to_string()]);
    }

    #[test]
    fn workspace_session_paths_are_stable_and_distinct() {
        let base = Path::new("/tmp/tinta-state/state.conf");
        let a = session_path(base, "main", "/tmp/ws-a");
        let b = session_path(base, "main", "/tmp/ws-b");
        let c = session_path(base, "secondary-1", "/tmp/ws-a");
        assert_eq!(a, session_path(base, "main", "/tmp/ws-a"));
        assert_ne!(a, b);
        assert_ne!(a, c);
        assert_eq!(a.parent().and_then(|p| p.file_name()), Some(std::ffi::OsStr::new("sessions")));
        assert_eq!(a.parent().and_then(|p| p.parent()), base.parent());
    }

    #[test]
    fn legacy_files_default_new_layout_fields_and_deduplicate_globally() {
        let s = Settings::parse("root=/tmp/ws\nopen_file=a\nopen_file=b\nopen_file=a\n");
        assert_eq!(s.split_ratio, None);
        assert_eq!(s.session_saved, None);
        assert!(s.tab_layouts.is_empty());
        assert_eq!(s.open_files, vec!["a".to_string(), "b".to_string()]);
        let bad = Settings::parse(
            "split_ratio=nan\nsplit_ratio=inf\ntab_layout=missing\ntab_layout=\tview\ntab_layout=a\tbogus\t7\n",
        );
        assert_eq!(bad.split_ratio, None);
        assert_eq!(bad.tab_layouts.len(), 1);
        assert_eq!(bad.tab_layouts[0].view, "bogus", "app validates view names");
        assert_eq!(bad.tab_layouts[0].diagram_style, 7);
    }

    #[test]
    fn save_and_load_are_atomic_and_missing_file_is_default() {
        let dir = std::env::temp_dir().join(format!("tinta-settings-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("state.conf");
        assert_eq!(Settings::load(&path), Settings::default());
        let s = Settings { font_size: Some(17.0), scroll_sync: Some(true), ..Settings::default() };
        s.save(&path).unwrap();
        assert_eq!(Settings::load(&path), s);
        assert!(!path.with_extension("tmp").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
