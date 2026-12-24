//! Tiny human-readable state file for session/user preferences.
//!
//! Tinta deliberately avoids a serialization dependency: the file is a flat `key=value` list
//! with escaped strings. Unknown keys are ignored so older/newer builds can share the file.

use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Settings {
    pub font_size: Option<f32>,
    pub sidebar_w: Option<f32>,
    pub sidebar_open: Option<bool>,
    pub sidebar_tab: Option<String>,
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
        s.open_files.dedup();
        s.right_open_files.dedup();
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
        // Write to a sibling then rename, so a crash cannot leave a truncated state file.
        let tmp = path.with_extension("tmp");
        std::fs::write(&tmp, self.render())?;
        std::fs::rename(&tmp, path)
    }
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
