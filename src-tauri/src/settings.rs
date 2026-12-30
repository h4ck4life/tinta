//! Tiny human-readable state file for session/user preferences.
//!
//! The on-disk file is a flat `key=value` list with escaped strings, so older/newer builds can
//! share it. Serde derives expose the same state to the Tauri webview.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

static SAVE_SEQ: AtomicU64 = AtomicU64::new(0);
static LOCK_SEQ: AtomicU64 = AtomicU64::new(0);

/// Persisted per-tab display state (view mode, diagram preset, caret and fold/scroll position)
/// keyed by relative path.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TabLayout {
    pub rel: String,
    /// "source", "split" or "preview"; validated by the app when restoring.
    pub view: String,
    pub diagram_style: usize,
    /// Caret byte offset, clamped to the reloaded text.
    pub caret: Option<usize>,
    /// 0-based line restored as the editor scroll anchor.
    pub scroll_line: Option<usize>,
    /// Start lines of collapsed fold ranges. Older files simply have none.
    pub collapsed_folds: Vec<usize>,
    /// Preview-only scroll offset in points, clamped to the rendered maximum on restore.
    pub preview_scroll: Option<f32>,
    /// Image-viewer natural zoom scale (`None` = fit to pane).
    pub zoom: Option<f32>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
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
    pub minimap: Option<bool>,
    /// Indentation width in columns (1–16); defaults to 4.
    pub indent_width: Option<u32>,
    /// Whether Tab inserts literal tabs instead of spaces; defaults to false.
    pub use_tabs: Option<bool>,
    /// Workspace-search scan cap (files) and match cap (hits); defaults are 100000 / 2000.
    pub search_max_files: Option<usize>,
    pub search_max_hits: Option<usize>,
    pub auto_save: Option<bool>,
    /// Git pull strategy: "ff-only", "merge" or "rebase".
    pub pull_mode: Option<String>,
    /// Space-separated Git push options (stored without `-o`).
    pub push_options: Option<String>,
    /// Last loaded coverage report for this workspace (absolute path).
    pub coverage_report: Option<String>,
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
    /// Encoded native window placement (`position,size,scale,maximized,full_screen[,restore…]`).
    pub window_placement: Option<String>,
}

impl Settings {
    /// Global user preferences shared by every window (excludes per-workspace tabs/session).
    pub fn global_prefs(&self) -> Settings {
        Settings {
            font_size: self.font_size,
            sidebar_w: self.sidebar_w,
            sidebar_open: self.sidebar_open,
            sidebar_tab: self.sidebar_tab.clone(),
            split_ratio: self.split_ratio,
            dark_override: self.dark_override,
            scroll_sync: self.scroll_sync,
            word_wrap: self.word_wrap,
            minimap: self.minimap,
            indent_width: self.indent_width,
            use_tabs: self.use_tabs,
            search_max_files: self.search_max_files,
            search_max_hits: self.search_max_hits,
            auto_save: self.auto_save,
            pull_mode: self.pull_mode.clone(),
            ..Settings::default()
        }
    }

    /// Applies global preference fields present in `from` (None fields leave current values).
    pub fn apply_prefs(&mut self, from: &Settings) {
        if let Some(v) = from.font_size {
            self.font_size = Some(v);
        }
        if let Some(v) = from.sidebar_w {
            self.sidebar_w = Some(v);
        }
        if let Some(v) = from.sidebar_open {
            self.sidebar_open = Some(v);
        }
        if let Some(v) = &from.sidebar_tab {
            self.sidebar_tab = Some(v.clone());
        }
        if let Some(v) = from.split_ratio {
            self.split_ratio = Some(v);
        }
        if let Some(v) = from.dark_override {
            self.dark_override = Some(v);
        }
        if let Some(v) = from.scroll_sync {
            self.scroll_sync = Some(v);
        }
        if let Some(v) = from.word_wrap {
            self.word_wrap = Some(v);
        }
        if let Some(v) = from.minimap {
            self.minimap = Some(v);
        }
        if let Some(v) = from.indent_width {
            self.indent_width = Some(v);
        }
        if let Some(v) = from.use_tabs {
            self.use_tabs = Some(v);
        }
        if let Some(v) = from.search_max_files {
            self.search_max_files = Some(v);
        }
        if let Some(v) = from.search_max_hits {
            self.search_max_hits = Some(v);
        }
        if let Some(v) = from.auto_save {
            self.auto_save = Some(v);
        }
        if let Some(v) = &from.pull_mode {
            self.pull_mode = Some(v.clone());
        }
    }

    /// Returns only global preference fields that differ from `baseline`.
    pub fn prefs_diff(&self, baseline: &Settings) -> Settings {
        let cur = self.global_prefs();
        let base = baseline.global_prefs();
        let mut out = Settings::default();
        if cur.font_size != base.font_size {
            out.font_size = cur.font_size;
        }
        if cur.sidebar_w != base.sidebar_w {
            out.sidebar_w = cur.sidebar_w;
        }
        if cur.sidebar_open != base.sidebar_open {
            out.sidebar_open = cur.sidebar_open;
        }
        if cur.sidebar_tab != base.sidebar_tab {
            out.sidebar_tab = cur.sidebar_tab.clone();
        }
        if cur.split_ratio != base.split_ratio {
            out.split_ratio = cur.split_ratio;
        }
        if cur.dark_override != base.dark_override {
            out.dark_override = cur.dark_override;
        }
        if cur.scroll_sync != base.scroll_sync {
            out.scroll_sync = cur.scroll_sync;
        }
        if cur.word_wrap != base.word_wrap {
            out.word_wrap = cur.word_wrap;
        }
        if cur.minimap != base.minimap {
            out.minimap = cur.minimap;
        }
        if cur.indent_width != base.indent_width {
            out.indent_width = cur.indent_width;
        }
        if cur.use_tabs != base.use_tabs {
            out.use_tabs = cur.use_tabs;
        }
        if cur.search_max_files != base.search_max_files {
            out.search_max_files = cur.search_max_files;
        }
        if cur.search_max_hits != base.search_max_hits {
            out.search_max_hits = cur.search_max_hits;
        }
        if cur.auto_save != base.auto_save {
            out.auto_save = cur.auto_save;
        }
        if cur.pull_mode != base.pull_mode {
            out.pull_mode = cur.pull_mode.clone();
        }
        out
    }

    pub fn parse(text: &str) -> Settings {
        let mut s = Settings::default();
        for line in text.lines() {
            let line = line.strip_suffix('\r').unwrap_or(line);
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let Some((key, raw)) = line.split_once('=') else { continue };
            // String values keep leading/trailing spaces (file names may contain them);
            // numeric/bool values ignore surrounding padding.
            let raw_val = unescape(raw);
            let val = unescape(raw.trim());
            match key.trim() {
                "font_size" => s.font_size = val.parse::<f32>().ok().filter(|v| v.is_finite()),
                "sidebar_w" => s.sidebar_w = val.parse::<f32>().ok().filter(|v| v.is_finite()),
                "sidebar_open" => s.sidebar_open = parse_bool(&val),
                "sidebar_tab" => s.sidebar_tab = (!raw_val.is_empty()).then_some(raw_val),
                "split_ratio" => s.split_ratio = val.parse::<f32>().ok().filter(|v| v.is_finite()),
                "dark_override" => s.dark_override = parse_bool(&val),
                "scroll_sync" => s.scroll_sync = parse_bool(&val),
                "word_wrap" => s.word_wrap = parse_bool(&val),
                "minimap" => s.minimap = parse_bool(&val),
                "indent_width" => s.indent_width = val.parse::<u32>().ok().map(|v| v.clamp(1, 16)),
                "use_tabs" => s.use_tabs = parse_bool(&val),
                "search_max_files" => {
                    s.search_max_files = val.parse::<usize>().ok().filter(|v| *v > 0)
                }
                "search_max_hits" => {
                    s.search_max_hits = val.parse::<usize>().ok().filter(|v| *v > 0)
                }
                "auto_save" => s.auto_save = parse_bool(&val),
                "pull_mode" => s.pull_mode = (!raw_val.is_empty()).then_some(raw_val),
                "push_options" => s.push_options = (!raw_val.is_empty()).then_some(raw_val),
                "coverage_report" => s.coverage_report = (!raw_val.is_empty()).then_some(raw_val),
                "root" => s.root = (!raw_val.is_empty()).then_some(raw_val),
                "active_file" => s.active_file = (!raw_val.is_empty()).then_some(raw_val),
                "right_active_file" => s.right_active_file = (!raw_val.is_empty()).then_some(raw_val),
                "active_group" => s.active_group = (!raw_val.is_empty()).then_some(raw_val),
                "session_saved" => s.session_saved = parse_bool(&val),
                "window_placement" => s.window_placement = (!raw_val.is_empty()).then_some(raw_val),
                "tab_layout" => {
                    let parts: Vec<&str> = raw.split('\t').collect();
                    if parts.len() >= 2 {
                        let rel = unescape(parts[0]);
                        let view = unescape(parts[1]);
                        if !rel.is_empty() && !view.is_empty() {
                            let diagram_style = parts.get(2).and_then(|v| v.parse().ok()).unwrap_or(0);
                            let parse_opt = |v: Option<&&str>| -> Option<usize> {
                                v.filter(|v| **v != "-" && !v.is_empty()).and_then(|v| v.parse().ok())
                            };
                            let caret = parse_opt(parts.get(3));
                            let scroll_line = parse_opt(parts.get(4));
                            let collapsed_folds = parts
                                .get(5)
                                .filter(|v| **v != "-")
                                .map(|v| {
                                    v.split(',')
                                        .filter_map(|n| n.parse::<usize>().ok())
                                        .collect::<Vec<_>>()
                                })
                                .unwrap_or_default();
                            let preview_scroll = parts
                                .get(6)
                                .and_then(|v| v.parse::<f32>().ok())
                                .filter(|v| v.is_finite() && *v >= 0.0);
                            let zoom = parts
                                .get(7)
                                .and_then(|v| v.parse::<f32>().ok())
                                .filter(|v| v.is_finite() && *v > 0.0)
                                .map(|v| v.clamp(0.1, 16.0));
                            let incoming = TabLayout {
                                rel: rel.clone(),
                                view,
                                diagram_style,
                                caret,
                                scroll_line,
                                collapsed_folds,
                                preview_scroll,
                                zoom,
                            };
                            if let Some(existing) = s.tab_layouts.iter_mut().find(|l| l.rel == rel) {
                                *existing = incoming;
                            } else {
                                s.tab_layouts.push(incoming);
                            }
                        }
                    }
                }
                "open_file" => {
                    if !raw_val.is_empty() {
                        s.open_files.push(raw_val);
                    }
                }
                "right_open_file" => {
                    if !raw_val.is_empty() {
                        s.right_open_files.push(raw_val);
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
        if let Some(v) = self.minimap {
            out.push_str(&format!("minimap={v}\n"));
        }
        if let Some(v) = self.indent_width {
            out.push_str(&format!("indent_width={v}\n"));
        }
        if let Some(v) = self.use_tabs {
            out.push_str(&format!("use_tabs={v}\n"));
        }
        if let Some(v) = self.search_max_files {
            out.push_str(&format!("search_max_files={v}\n"));
        }
        if let Some(v) = self.search_max_hits {
            out.push_str(&format!("search_max_hits={v}\n"));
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
        if let Some(v) = &self.coverage_report {
            out.push_str(&format!("coverage_report={}\n", escape(v)));
        }
        if let Some(v) = &self.root {
            out.push_str(&format!("root={}\n", escape(v)));
        }
        if let Some(v) = self.session_saved {
            out.push_str(&format!("session_saved={v}\n"));
        }
        if let Some(v) = &self.window_placement {
            out.push_str(&format!("window_placement={}\n", escape(v)));
        }
        for layout in &self.tab_layouts {
            let caret = layout.caret.map(|v| v.to_string()).unwrap_or_else(|| "-".to_string());
            let scroll = layout
                .scroll_line
                .map(|v| v.to_string())
                .unwrap_or_else(|| "-".to_string());
            let folds = if layout.collapsed_folds.is_empty() {
                "-".to_string()
            } else {
                layout
                    .collapsed_folds
                    .iter()
                    .map(|v| v.to_string())
                    .collect::<Vec<_>>()
                    .join(",")
            };
            let preview = layout
                .preview_scroll
                .filter(|v| v.is_finite() && *v >= 0.0)
                .map(|v| v.to_string())
                .unwrap_or_else(|| "-".to_string());
            let zoom = layout
                .zoom
                .filter(|v| v.is_finite() && *v > 0.0)
                .map(|v| v.to_string())
                .unwrap_or_else(|| "-".to_string());
            out.push_str(&format!(
                "tab_layout={}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
                escape(&layout.rel),
                escape(&layout.view),
                layout.diagram_style,
                caret,
                scroll,
                folds,
                preview,
                zoom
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

    /// Whether this parsed file contains any session-level data (tabs, view state, placement).
    /// A corrupt/empty file parses to defaults and returns false so callers can fall back.
    pub fn has_session_data(&self) -> bool {
        self.session_saved.is_some()
            || self.root.is_some()
            || !self.open_files.is_empty()
            || !self.right_open_files.is_empty()
            || !self.tab_layouts.is_empty()
            || self.active_file.is_some()
            || self.right_active_file.is_some()
            || self.active_group.is_some()
            || self.window_placement.is_some()
            || self.coverage_report.is_some()
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        atomic_write(path, &self.render())
    }
}

fn atomic_write(path: &Path, contents: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    // Write to a unique sibling then rename, so concurrent windows/processes cannot
    // interleave temp files and a crash cannot leave a truncated state file.
    let seq = SAVE_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = path.with_extension(format!("tmp.{}.{seq}", std::process::id()));
    std::fs::write(&tmp, contents)?;
    if let Err(err) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(err);
    }
    Ok(())
}

pub const MAX_SECONDARY_WINDOWS: usize = 8;

/// One open secondary window persisted in `windows.conf`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WindowRecord {
    /// Stable persistent id: `secondary-<N>` (never `main`).
    pub id: String,
    /// Canonical workspace root.
    pub root: String,
    /// Explicit file target opened in that window, if any.
    pub open_rel: Option<String>,
}

/// Open secondary-window registry kept separate from main preferences so secondary windows
/// never need to read-modify-write `state.conf`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WindowRegistry {
    /// High-water mark for allocated ids; ids are never reused after a window closes.
    pub next_secondary: u32,
    pub windows: Vec<WindowRecord>,
}

impl WindowRegistry {
    pub fn parse(text: &str) -> WindowRegistry {
        let mut reg = WindowRegistry::default();
        for line in text.lines() {
            let line = line.strip_suffix('\r').unwrap_or(line);
            if line.trim().is_empty() || line.trim_start().starts_with('#') {
                continue;
            }
            let Some((key, raw)) = line.split_once('=') else { continue };
            match key.trim() {
                "next_secondary" => {
                    if let Ok(n) = raw.trim().parse::<u32>() {
                        reg.next_secondary = reg.next_secondary.max(n);
                    }
                }
                "window" => {
                    let mut parts = raw.splitn(3, '\t');
                    let (Some(id), Some(root)) = (parts.next(), parts.next()) else {
                        continue;
                    };
                    let rel = parts.next().unwrap_or("");
                    let id = unescape(id);
                    let root = unescape(root);
                    let rel = unescape(rel);
                    if !valid_secondary_id(&id)
                        || root.is_empty()
                        || reg.windows.iter().any(|w| w.id == id)
                        || reg.windows.len() >= MAX_SECONDARY_WINDOWS
                    {
                        continue;
                    }
                    reg.windows.push(WindowRecord {
                        id,
                        root,
                        open_rel: (!rel.is_empty()).then_some(rel),
                    });
                }
                _ => {}
            }
        }
        let max_suffix = reg
            .windows
            .iter()
            .filter_map(|w| w.id.strip_prefix("secondary-")?.parse::<u32>().ok())
            .max()
            .unwrap_or(0);
        reg.next_secondary = reg.next_secondary.max(max_suffix.saturating_add(1)).max(1);
        reg
    }

    pub fn render(&self) -> String {
        let mut out = String::from("# Tinta open windows — safe to delete\n");
        out.push_str(&format!("next_secondary={}\n", self.next_secondary.max(1)));
        for window in &self.windows {
            out.push_str(&format!(
                "window={}\t{}\t{}\n",
                escape(&window.id),
                escape(&window.root),
                escape(window.open_rel.as_deref().unwrap_or(""))
            ));
        }
        out
    }

    pub fn load(path: &Path) -> WindowRegistry {
        std::fs::read_to_string(path)
            .map(|text| WindowRegistry::parse(&text))
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        atomic_write(path, &self.render())
    }

    pub fn allocate_id(&mut self) -> Option<String> {
        if self.windows.len() >= MAX_SECONDARY_WINDOWS {
            return None;
        }
        let mut n = self.next_secondary.max(1);
        loop {
            let id = format!("secondary-{n}");
            if !self.windows.iter().any(|w| w.id == id) {
                self.next_secondary = match n.checked_add(1) {
                    Some(next) => next,
                    None => n,
                };
                return Some(id);
            }
            n = n.checked_add(1)?;
        }
    }
}

fn valid_secondary_id(id: &str) -> bool {
    let Some(suffix) = id.strip_prefix("secondary-") else { return false };
    suffix
        .parse::<u32>()
        .ok()
        .is_some_and(|n| n > 0 && format!("secondary-{n}") == id)
}

pub const RECENT_LIMIT: usize = 10;

/// Recent files and folders shared across all Tinta windows (`recent.conf` beside `state.conf`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RecentLists {
    pub files: Vec<String>,
    pub folders: Vec<String>,
}

fn push_recent_unique(list: &mut Vec<String>, path: String) {
    if path.is_empty() {
        return;
    }
    list.retain(|item| item != &path);
    list.insert(0, path);
    list.truncate(RECENT_LIMIT);
}

impl RecentLists {
    pub fn add_file(&mut self, path: &str) {
        push_recent_unique(&mut self.files, path.to_string());
    }

    pub fn add_folder(&mut self, path: &str) {
        push_recent_unique(&mut self.folders, path.to_string());
    }

    pub fn parse(text: &str) -> Self {
        let mut out = RecentLists::default();
        for line in text.lines() {
            let line = line.strip_suffix('\r').unwrap_or(line);
            if let Some(raw) = line.strip_prefix("file=") {
                let path = unescape(raw);
                if !path.is_empty()
                    && out.files.len() < RECENT_LIMIT
                    && !out.files.iter().any(|item| item == &path)
                {
                    out.files.push(path);
                }
            } else if let Some(raw) = line.strip_prefix("folder=") {
                let path = unescape(raw);
                if !path.is_empty()
                    && out.folders.len() < RECENT_LIMIT
                    && !out.folders.iter().any(|item| item == &path)
                {
                    out.folders.push(path);
                }
            }
        }
        out
    }

    pub fn render(&self) -> String {
        let mut out = String::from("# Tinta recent files and folders
");
        for path in self.files.iter().take(RECENT_LIMIT) {
            out.push_str(&format!("file={}
", escape(path)));
        }
        for path in self.folders.iter().take(RECENT_LIMIT) {
            out.push_str(&format!("folder={}
", escape(path)));
        }
        out
    }

    pub fn load(path: &Path) -> Self {
        std::fs::read_to_string(path)
            .map(|text| RecentLists::parse(&text))
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        atomic_write(path, &self.render())
    }
}

/// Sibling file holding recent files and folders shared across windows.
pub fn recent_path(state_path: &Path) -> PathBuf {
    let dir = state_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    dir.join("recent.conf")
}

/// Serialized read-modify-write of the shared recent list.
pub fn update_recent(state_path: &Path, update: impl FnOnce(&mut RecentLists)) -> RecentLists {
    let path = recent_path(state_path);
    let Some(_lock) = acquire_file_lock(&path.with_extension("lock")) else {
        return RecentLists::load(&path);
    };
    let mut lists = RecentLists::load(&path);
    update(&mut lists);
    let _ = lists.save(&path);
    lists
}

pub fn record_recent_file(state_path: &Path, path: &str) -> RecentLists {
    update_recent(state_path, |lists| lists.add_file(path))
}

pub fn record_recent_folder(state_path: &Path, path: &str) -> RecentLists {
    update_recent(state_path, |lists| lists.add_folder(path))
}

/// Best-effort cross-process lock using an exclusive sibling lock file. Stale locks older than
/// 30 seconds are reclaimed so a crashed process cannot block persistence forever.
pub struct FileLock {
    path: PathBuf,
    token: String,
}

impl Drop for FileLock {
    fn drop(&mut self) {
        // Only remove the lock if it is still ours; a stale-lock reclaimer may have replaced it.
        if std::fs::read_to_string(&self.path).ok().as_deref() == Some(self.token.as_str()) {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

pub fn acquire_file_lock(lock_path: &Path) -> Option<FileLock> {
    if let Some(parent) = lock_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let token = format!(
        "{}-{}",
        std::process::id(),
        LOCK_SEQ.fetch_add(1, Ordering::Relaxed)
    );
    for _ in 0..400 {
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(lock_path)
        {
            Ok(mut file) => {
                if file.write_all(token.as_bytes()).is_err() {
                    let _ = std::fs::remove_file(lock_path);
                    return None;
                }
                return Some(FileLock {
                    path: lock_path.to_path_buf(),
                    token,
                });
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                if let Ok(meta) = std::fs::metadata(lock_path) {
                    let stale = meta
                        .modified()
                        .ok()
                        .and_then(|m| m.elapsed().ok())
                        .is_some_and(|age| age.as_secs() > 30);
                    if stale {
                        // Re-check age right before reclaiming to narrow the stale-lock race.
                        if let Ok(again) = std::fs::metadata(lock_path)
                            && again.modified().ok() == meta.modified().ok()
                        {
                            let _ = std::fs::remove_file(lock_path);
                        }
                        continue;
                    }
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            Err(_) => return None,
        }
    }
    None
}

/// Sibling file holding authoritative global preferences shared by all windows.
pub fn prefs_path(state_path: &Path) -> PathBuf {
    let dir = state_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    dir.join("prefs.conf")
}

/// Sibling file holding open secondary-window registry entries.
pub fn windows_path(state_path: &Path) -> PathBuf {
    let dir = state_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    dir.join("windows.conf")
}

/// Registers a new secondary window and allocates a persistent id. Persists immediately.
pub fn register_open_window(
    state_path: &Path,
    root: &str,
    open_rel: Option<&str>,
) -> Result<WindowRecord, String> {
    let path = windows_path(state_path);
    let Some(_lock) = acquire_file_lock(&path.with_extension("lock")) else {
        return Err("Could not lock the window registry; try again".to_string());
    };
    let mut registry = WindowRegistry::load(&path);
    let Some(id) = registry.allocate_id() else {
        return Err(format!(
            "Too many secondary windows open (limit {MAX_SECONDARY_WINDOWS})"
        ));
    };
    let record = WindowRecord {
        id,
        root: root.to_string(),
        open_rel: open_rel.map(str::to_string),
    };
    registry.windows.push(record.clone());
    registry
        .save(&path)
        .map_err(|e| format!("Could not save window registry: {e}"))?;
    Ok(record)
}

/// Removes only the registry entry for a secondary window, leaving its session/journal files
/// intact (used when a window handle fails to open so the saved tabs are not destroyed).
pub fn remove_window_record(state_path: &Path, window_id: &str) -> bool {
    if window_id == "main" {
        return false;
    }
    let path = windows_path(state_path);
    let Some(_lock) = acquire_file_lock(&path.with_extension("lock")) else {
        return false;
    };
    let mut registry = WindowRegistry::load(&path);
    let Some(pos) = registry.windows.iter().position(|w| w.id == window_id) else {
        return false;
    };
    registry.windows.remove(pos);
    registry.save(&path).is_ok()
}

fn take_window_record(state_path: &Path, window_id: &str) -> Option<WindowRecord> {
    if window_id == "main" {
        return None;
    }
    let path = windows_path(state_path);
    let _lock = acquire_file_lock(&path.with_extension("lock"))?;
    let mut registry = WindowRegistry::load(&path);
    let pos = registry.windows.iter().position(|w| w.id == window_id)?;
    let removed = registry.windows.remove(pos);
    let _ = registry.save(&path);
    Some(removed)
}

/// Notes that a secondary window now shows another folder, so it comes back there.
pub fn move_window(state_path: &Path, window_id: &str, root: &str) {
    let path = windows_path(state_path);
    let moved = |registry: &WindowRegistry| registry.windows.iter().position(|w| w.id == window_id && w.root != root);
    if moved(&WindowRegistry::load(&path)).is_none() {
        return;
    }
    let Some(_lock) = acquire_file_lock(&path.with_extension("lock")) else { return };
    let mut registry = WindowRegistry::load(&path);
    if let Some(at) = moved(&registry) {
        registry.windows[at].root = root.to_string();
        registry.windows[at].open_rel = None;
        let _ = registry.save(&path);
    }
}

/// Removes a secondary window entry (and its orphaned session file) from the registry.
pub fn unregister_window(state_path: &Path, window_id: &str) -> bool {
    let Some(removed) = take_window_record(state_path, window_id) else {
        return false;
    };
    let session = session_path(state_path, window_id, &removed.root);
    let _ = std::fs::remove_file(&session);
    let _ = std::fs::remove_file(replace_journal_path(state_path, window_id, &removed.root));
    true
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

pub(crate) fn escape(s: &str) -> String {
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

/// Per-window undo journal for workspace Replace All beside that window's session file.
pub fn replace_journal_path(state_path: &Path, window_id: &str, root: &str) -> PathBuf {
    session_path(state_path, window_id, root).with_extension("journal")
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
            minimap: Some(false),
            indent_width: Some(2),
            use_tabs: Some(true),
            search_max_files: Some(10000),
            search_max_hits: Some(1000),
            auto_save: Some(true),
            pull_mode: Some("rebase".into()),
            push_options: Some("ci.skip merge_request.create".into()),
            coverage_report: Some("/tmp/ws/coverage/lcov.info".into()),
            open_files: vec!["src/main.rs".into(), "docs/a b=c\\d\n.md".into()],
            active_file: Some("src/main.rs".into()),
            right_open_files: vec!["web/app.ts".into()],
            right_active_file: Some("web/app.ts".into()),
            active_group: Some("right".into()),
            root: Some("/tmp/ws".into()),
            session_saved: Some(true),
            tab_layouts: vec![
                TabLayout {
                    rel: "src/main.rs".into(),
                    view: "split".into(),
                    diagram_style: 2,
                    caret: Some(120),
                    scroll_line: Some(7),
                    collapsed_folds: vec![3, 9],
                    preview_scroll: None,
                    zoom: None,
                },
                TabLayout {
                    rel: "docs/a\tb.md".into(),
                    view: "preview".into(),
                    diagram_style: 0,
                    caret: None,
                    scroll_line: None,
                    collapsed_folds: Vec::new(),
                    preview_scroll: Some(320.5),
                    zoom: Some(1.5),
                },
            ],
            window_placement: Some("-500,-300,1200,800,2,0,0".into()),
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
        assert_eq!(bad.tab_layouts[0].caret, None);
        assert_eq!(bad.tab_layouts[0].scroll_line, None);
        assert!(bad.tab_layouts[0].collapsed_folds.is_empty());
        // Old 3-column lines still parse; newer caret/scroll/fold columns round-trip.
        let old = Settings::parse("tab_layout=a.md\tpreview\t3\n");
        assert_eq!(old.tab_layouts[0].diagram_style, 3);
        assert_eq!(old.tab_layouts[0].caret, None);
        let new = Settings::parse("tab_layout=a.md\tsplit\t1\t42\t9\t2,5,11\n");
        assert_eq!(new.tab_layouts[0].caret, Some(42));
        assert_eq!(new.tab_layouts[0].scroll_line, Some(9));
        assert_eq!(new.tab_layouts[0].collapsed_folds, vec![2, 5, 11]);
        assert_eq!(new.tab_layouts[0].preview_scroll, None);
        let with_preview = Settings::parse("tab_layout=a.md\tpreview\t1\t42\t9\t-\t320.5\n");
        assert_eq!(with_preview.tab_layouts[0].preview_scroll, Some(320.5));
        assert_eq!(with_preview.tab_layouts[0].zoom, None);
        let with_zoom = Settings::parse("tab_layout=pic.png\tpreview\t0\t-\t-\t-\t-\t2.5\n");
        assert_eq!(with_zoom.tab_layouts[0].zoom, Some(2.5));
        let bad_zoom = Settings::parse("tab_layout=pic.png\tpreview\t0\t-\t-\t-\t-\t-5\n");
        assert_eq!(bad_zoom.tab_layouts[0].zoom, None);
        assert_eq!(Settings::parse(&with_preview.render()), with_preview);
        assert_eq!(Settings::parse(&new.render()), new);
    }

    #[test]
    fn window_registry_roundtrips_validates_and_allocates_never_reusing_ids() {
        let base = std::env::temp_dir().join(format!(
            "tinta-window-registry-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let state = base.join("state.conf");
        assert_eq!(windows_path(&state), base.join("windows.conf"));

        let text = "# header\nnext_secondary=2\nwindow=secondary-1\t/tmp/ws\\twith tab\t\nwindow=secondary-2\t/tmp/other\tsrc/main.rs\nwindow=main\t/tmp/no\t\nwindow=secondary-0\t/tmp/no\t\nwindow=secondary-1\t/tmp/dup\t\nwindow=secondary-3\t/tmp/three\t\nwindow=secondary-4\t\t\n";
        let reg = WindowRegistry::parse(text);
        assert_eq!(reg.windows.len(), 3, "malformed/main/duplicate ids skipped");
        assert_eq!(reg.windows[0].id, "secondary-1");
        assert_eq!(reg.windows[0].root, "/tmp/ws\twith tab");
        assert_eq!(reg.windows[0].open_rel, None);
        assert_eq!(reg.windows[1].open_rel.as_deref(), Some("src/main.rs"));
        assert_eq!(reg.next_secondary, 4, "high-water mark clamped above parsed suffix");
        assert_eq!(WindowRegistry::parse(&reg.render()), reg);

        let mut alloc = WindowRegistry::default();
        assert_eq!(alloc.allocate_id().as_deref(), Some("secondary-1"));
        alloc.windows.push(WindowRecord {
            id: "secondary-1".into(),
            root: "/tmp/a".into(),
            open_rel: None,
        });
        assert_eq!(alloc.allocate_id().as_deref(), Some("secondary-2"));
        alloc.windows.retain(|w| w.id != "secondary-1");
        assert_eq!(
            alloc.allocate_id().as_deref(),
            Some("secondary-3"),
            "closed ids are never reused"
        );

        let first = register_open_window(&state, "/tmp/ws\twith tab", None).unwrap();
        assert_eq!(first.id, "secondary-1");
        let second = register_open_window(&state, "/tmp/ws\twith tab", Some("src/main.rs")).unwrap();
        assert_eq!(second.id, "secondary-2");
        let loaded = WindowRegistry::load(&windows_path(&state));
        assert_eq!(loaded.windows.len(), 2);
        assert_eq!(loaded.windows[0].root, "/tmp/ws\twith tab");
        assert_eq!(loaded.windows[1].open_rel.as_deref(), Some("src/main.rs"));
        assert!(!unregister_window(&state, "main"), "main is implicit");
        assert!(unregister_window(&state, &second.id));
        assert_eq!(WindowRegistry::load(&windows_path(&state)).windows.len(), 1);
        let third = register_open_window(&state, "/tmp/ws", None).unwrap();
        assert_eq!(third.id, "secondary-3", "unregistered id is not reused");
        assert!(!base.join("windows.tmp").exists());

        // Capacity is enforced.
        let mut full = WindowRegistry::parse("next_secondary=20\n");
        for i in 1..=MAX_SECONDARY_WINDOWS {
            let n = i as u32;
            full.windows.push(WindowRecord {
                id: format!("secondary-{n}"),
                root: "/tmp/ws".into(),
                open_rel: None,
            });
        }
        assert!(full.allocate_id().is_none());
        let full_state = base.join("full.conf");
        full.save(&windows_path(&full_state)).unwrap();
        assert!(register_open_window(&full_state, "/tmp/x", None).is_err());
        let _ = std::fs::remove_dir_all(&base);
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
    #[test]
    fn global_prefs_diff_and_apply_ignores_session_fields() {
        let baseline = Settings {
            font_size: Some(13.0),
            minimap: Some(true),
            word_wrap: Some(false),
            open_files: vec!["a.txt".into()],
            root: Some("/ws".into()),
            ..Settings::default()
        };
        let current = Settings {
            font_size: Some(16.0),
            minimap: Some(false),
            word_wrap: Some(false),
            open_files: vec!["b.txt".into()],
            push_options: Some("ci.skip".into()),
            ..Settings::default()
        };
        let diff = current.prefs_diff(&baseline);
        assert_eq!(diff.font_size, Some(16.0));
        assert_eq!(diff.minimap, Some(false));
        assert_eq!(diff.word_wrap, None, "unchanged prefs omitted");
        assert!(diff.open_files.is_empty() && diff.push_options.is_none(), "session fields excluded");
        let mut merged = baseline.global_prefs();
        merged.apply_prefs(&diff);
        assert_eq!(merged.font_size, Some(16.0));
        assert_eq!(merged.minimap, Some(false));
        assert_eq!(merged.word_wrap, Some(false));
        assert!(merged.open_files.is_empty());
        assert_eq!(crate::settings::prefs_path(Path::new("/tmp/dir/state.conf")), Path::new("/tmp/dir/prefs.conf"));
    }


    #[test]
    fn allocate_id_exhaustion_does_not_loop_forever() {
        let mut reg = WindowRegistry::parse(
            "next_secondary=4294967295\nwindow=secondary-1\t/tmp/a\t\n",
        );
        assert_eq!(reg.next_secondary, u32::MAX);
        assert_eq!(reg.allocate_id().as_deref(), Some("secondary-4294967295"));
        reg.windows.push(WindowRecord {
            id: "secondary-4294967295".into(),
            root: "/tmp/a".into(),
            open_rel: None,
        });
        assert!(reg.allocate_id().is_none(), "exhausted id space returns None");
    }

    #[test]
    fn concurrent_registrations_are_serialized_with_unique_ids() {
        let dir = std::env::temp_dir().join(format!("tinta-registry-lock-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let state = dir.join("state.conf");
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(4));
        let mut handles = Vec::new();
        for _ in 0..4 {
            let state = state.clone();
            let barrier = std::sync::Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || {
                barrier.wait();
                register_open_window(&state, "/tmp/ws", None).expect("register succeeds")
            }));
        }
        let mut ids: Vec<String> = handles
            .into_iter()
            .map(|h| h.join().unwrap().id)
            .collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), 4, "all concurrent registrations kept with unique ids");
        let loaded = WindowRegistry::load(&windows_path(&state));
        assert_eq!(loaded.windows.len(), 4);
        let _ = std::fs::remove_dir_all(&dir);
    }


    #[test]
    fn settings_and_registry_preserve_path_whitespace() {
        let settings = Settings {
            root: Some("/tmp/ws ".into()),
            open_files: vec!["note ".into(), " lead".into()],
            active_file: Some("note ".into()),
            window_placement: Some("1,2,3,4,1,0,0".into()),
            push_options: Some("a b ".into()),
            ..Settings::default()
        };
        let parsed = Settings::parse(&settings.render());
        assert_eq!(parsed.root.as_deref(), Some("/tmp/ws "));
        assert_eq!(parsed.open_files, vec!["note ".to_string(), " lead".to_string()]);
        assert_eq!(parsed.active_file.as_deref(), Some("note "));
        assert_eq!(parsed.push_options.as_deref(), Some("a b "));
        assert!(!Settings::parse("garbage\n").has_session_data());

        let mut reg = WindowRegistry::default();
        reg.next_secondary = 2;
        reg.windows.push(WindowRecord {
            id: "secondary-1".into(),
            root: "/tmp/ws ".into(),
            open_rel: Some("note ".into()),
        });
        let parsed_reg = WindowRegistry::parse(&reg.render());
        assert_eq!(parsed_reg.windows.len(), 1);
        assert_eq!(parsed_reg.windows[0].root, "/tmp/ws ");
        assert_eq!(parsed_reg.windows[0].open_rel.as_deref(), Some("note "));
    }

    #[test]
    fn remove_window_record_preserves_saved_session_and_journal() {
        let dir = std::env::temp_dir().join(format!("tinta-remove-record-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let state = dir.join("state.conf");
        let rec = register_open_window(&state, "/tmp/ws", None).unwrap();
        let session = session_path(&state, &rec.id, &rec.root);
        std::fs::create_dir_all(session.parent().unwrap()).unwrap();
        std::fs::write(&session, "session").unwrap();
        let journal = replace_journal_path(&state, &rec.id, &rec.root);
        std::fs::write(&journal, "journal").unwrap();
        assert!(remove_window_record(&state, &rec.id));
        assert!(session.is_file(), "session survives failed window open");
        assert!(journal.is_file(), "journal survives failed window open");
        assert!(WindowRegistry::load(&windows_path(&state)).windows.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }


    #[test]
    fn recent_lists_dedupe_cap_preserve_spaces_and_save_atomically() {
        let dir = std::env::temp_dir().join(format!("tinta-recent-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let state = dir.join("state.conf");
        for i in 0..12 {
            record_recent_file(&state, &format!("/tmp/file {i}"));
        }
        let lists = record_recent_file(&state, "/tmp/file 5");
        assert_eq!(lists.files.len(), 10);
        assert_eq!(lists.files[0], "/tmp/file 5");
        assert_eq!(lists.files.iter().filter(|p| *p == "/tmp/file 5").count(), 1);
        let lists = record_recent_folder(&state, "/tmp/folder ");
        assert_eq!(lists.folders, vec!["/tmp/folder ".to_string()]);
        let loaded = RecentLists::load(&recent_path(&state));
        assert_eq!(loaded.files[0], "/tmp/file 5");
        assert_eq!(loaded.folders[0], "/tmp/folder ");
        let cleared = update_recent(&state, |lists| {
            lists.files.clear();
            lists.folders.clear();
        });
        assert!(cleared.files.is_empty() && cleared.folders.is_empty());
        assert!(RecentLists::load(&recent_path(&state)).files.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn file_lock_drop_does_not_remove_a_replaced_owner_lock() {
        let dir = std::env::temp_dir().join(format!("tinta-lock-token-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("state.lock");
        let lock = acquire_file_lock(&path).expect("lock acquired");
        assert!(std::fs::read_to_string(&path).is_ok_and(|t| t == lock.token));
        // Simulate stale-lock reclamation replacing the file with a new owner's token.
        std::fs::write(&path, "new-owner-token").unwrap();
        drop(lock);
        assert!(path.is_file(), "old owner must not remove new owner's lock");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "new-owner-token");
        let _ = std::fs::remove_dir_all(&dir);
    }

}
