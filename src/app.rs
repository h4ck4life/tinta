//! Application state and the pure, testable half of Tinta: workspace scanning, git working-tree
//! diffs built from text pairs, tab management, fuzzy file ranking and the command palette.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Instant, SystemTime};

use rune::{Key, KeyEvent, PointerPress, TextEdit, Tx};
use rune_kit::diff::{DiffMode, DiffState, FileDiff};
use rune_kit::{CodeLayoutHandle, FileNode, FileTree, SourceAnchor, TreeModel};

pub type FileModel = TreeModel<FileNode<()>>;

const MAX_FILES: usize = 20_000;
const STATUS_TTL_SECS: f32 = 5.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DocKind {
    Markdown,
    Mermaid,
    Code,
    Text,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewMode {
    Source,
    Split,
    Preview,
}

pub struct Tab {
    /// Path relative to the workspace root, using `/` separators.
    pub rel: String,
    pub edit: TextEdit,
    /// The text as last read from or written to disk.
    pub saved: String,
    pub kind: DocKind,
    pub view: ViewMode,
    /// Index into [`crate::theme::DIAGRAM_PRESETS`].
    pub diagram_style: usize,
    pub mtime: Option<SystemTime>,
    /// Layout snapshot handle shared with the CodeEditor, used to scroll the editor to a find hit.
    pub layout: CodeLayoutHandle,
}

impl Tab {
    pub fn dirty(&self) -> bool {
        self.edit.text != self.saved
    }
}

#[derive(Clone, Debug)]
pub struct ChangedEntry {
    pub rel: String,
    /// `M` modified, `A` added, `D` deleted, `R` renamed, `C` copied, `U` untracked.
    pub status: char,
    pub added: usize,
    pub deleted: usize,
    pub binary: bool,
}

#[derive(Clone, Debug)]
pub struct BranchInfo {
    pub name: String,
    pub current: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SidebarTab {
    Files,
    Search,
    Changes,
}

#[derive(Clone, Debug)]
pub enum PromptKind {
    NewFile,
    NewFolder,
    Rename { path: String },
    Delete { path: String },
}

pub struct Prompt {
    pub kind: PromptKind,
    pub input: TextEdit,
    pub error: Option<String>,
}

pub struct FindState {
    pub query: TextEdit,
    pub matches: Vec<(usize, usize)>,
    pub index: usize,
}

#[derive(Clone, Debug)]
pub struct SearchHit {
    pub rel: String,
    pub line: usize,
    pub start: usize,
    pub end: usize,
    pub preview: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaletteKind {
    Files,
    Commands,
    Branches,
}

pub struct Palette {
    pub kind: PaletteKind,
    pub query: TextEdit,
    pub sel: usize,
}

#[derive(Clone, Debug)]
pub enum PaletteRow {
    File { rel: String },
    Command { id: &'static str, label: &'static str, shortcut: &'static str },
    Branch { name: String, current: bool },
}

pub struct CommandSpec {
    pub id: &'static str,
    pub label: &'static str,
    pub shortcut: &'static str,
}

pub const FONT_MIN: f32 = 10.0;
pub const FONT_MAX: f32 = 24.0;
pub const FONT_DEFAULT: f32 = 13.0;
const FONT_BASE: f32 = 13.0;
pub const SIDEBAR_DEFAULT: f32 = 264.0;
pub const SIDEBAR_MIN: f32 = 190.0;
pub const SIDEBAR_MAX: f32 = 560.0;

pub const COMMANDS: &[CommandSpec] = &[
    CommandSpec { id: "open-file", label: "Open file…", shortcut: "⌘P" },
    CommandSpec { id: "find", label: "Find in file", shortcut: "⌘F" },
    CommandSpec { id: "search", label: "Search in files", shortcut: "" },
    CommandSpec { id: "new-file", label: "File: New file…", shortcut: "⌘N" },
    CommandSpec { id: "new-folder", label: "File: New folder…", shortcut: "⌘⇧N" },
    CommandSpec { id: "rename", label: "File: Rename…", shortcut: "F2" },
    CommandSpec { id: "delete", label: "File: Delete…", shortcut: "⌘⌫" },
    CommandSpec { id: "save", label: "Save file", shortcut: "⌘S" },
    CommandSpec { id: "close-tab", label: "Close tab", shortcut: "⌘W" },
    CommandSpec { id: "toggle-sidebar", label: "Toggle sidebar", shortcut: "⌘B" },
    CommandSpec { id: "changes", label: "Show working-tree changes", shortcut: "⌘⇧G" },
    CommandSpec { id: "view-source", label: "View: Source", shortcut: "" },
    CommandSpec { id: "view-split", label: "View: Split", shortcut: "" },
    CommandSpec { id: "view-preview", label: "View: Preview / diagram", shortcut: "" },
    CommandSpec { id: "git-checkout", label: "Git: Checkout branch…", shortcut: "" },
    CommandSpec { id: "git-stage-all", label: "Git: Stage all changes", shortcut: "" },
    CommandSpec { id: "git-unstage-all", label: "Git: Unstage all changes", shortcut: "" },
    CommandSpec { id: "git-commit", label: "Git: Commit staged changes", shortcut: "" },
    CommandSpec { id: "font-inc", label: "Font size: Increase", shortcut: "⌘+" },
    CommandSpec { id: "font-dec", label: "Font size: Decrease", shortcut: "⌘−" },
    CommandSpec { id: "font-reset", label: "Font size: Reset", shortcut: "⌘0" },
    CommandSpec { id: "reload", label: "Reload workspace and open files", shortcut: "⌘R" },
    CommandSpec { id: "reload-file", label: "Reload current file from disk", shortcut: "" },
];

pub struct App {
    pub root: PathBuf,
    pub project_name: String,
    pub branch: String,
    pub branches: Vec<BranchInfo>,
    pub files: Vec<String>,
    pub tree: FileModel,
    pub filter: TextEdit,
    pub sidebar_open: bool,
    pub sidebar_w: f32,
    pub sidebar_drag_from: f32,
    pub sidebar_tab: SidebarTab,
    pub tabs: Vec<Tab>,
    pub active: usize,
    pub show_changes: bool,
    pub diff: DiffState,
    pub diff_mode: DiffMode,
    pub diff_all: Vec<FileDiff>,
    pub diff_staged: Vec<FileDiff>,
    pub diff_unstaged: Vec<FileDiff>,
    /// When set, the diff pane shows only this staged/unstaged file's diff.
    pub change_filter: Option<(bool, String)>,
    pub staged: Vec<ChangedEntry>,
    pub unstaged: Vec<ChangedEntry>,
    pub commit_msg: TextEdit,
    pub font_size: f32,
    pub find: Option<FindState>,
    pub search_query: TextEdit,
    pub search_hits: Vec<SearchHit>,
    pub search_files: usize,
    pub search_truncated: bool,
    pub search_ran: bool,
    pub prompt: Option<Prompt>,
    pub tree_menu: Option<(String, PointerPress)>,
    pub palette: Option<Palette>,
    pub dark_override: Option<bool>,
    pub status: Option<(String, Instant)>,
    pub demo: bool,
    pub git_sig: String,
    pub is_git: bool,
    poll_acc: f64,
}

impl App {
    pub(crate) fn skeleton(root: PathBuf, files: Vec<String>, tree: FileModel) -> App {
        App {
            project_name: root
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| root.display().to_string()),
            root,
            branch: String::new(),
            branches: Vec::new(),
            files,
            tree,
            filter: TextEdit::new(""),
            sidebar_open: true,
            sidebar_w: SIDEBAR_DEFAULT,
            sidebar_drag_from: SIDEBAR_DEFAULT,
            sidebar_tab: SidebarTab::Files,
            tabs: Vec::new(),
            active: 0,
            show_changes: false,
            diff: DiffState::new(Vec::new()),
            diff_mode: DiffMode::Unified,
            diff_all: Vec::new(),
            diff_staged: Vec::new(),
            diff_unstaged: Vec::new(),
            change_filter: None,
            staged: Vec::new(),
            unstaged: Vec::new(),
            commit_msg: TextEdit::new(""),
            font_size: FONT_DEFAULT,
            find: None,
            search_query: TextEdit::new(""),
            search_hits: Vec::new(),
            search_files: 0,
            search_truncated: false,
            search_ran: false,
            prompt: None,
            tree_menu: None,
            palette: None,
            dark_override: None,
            status: None,
            demo: false,
            git_sig: String::new(),
            is_git: false,
            poll_acc: 0.0,
        }
    }

    /// Loads a real workspace directory.
    pub fn load(root: PathBuf, open_rel: Option<String>) -> App {
        let root = std::fs::canonicalize(&root).unwrap_or(root);
        let files = list_files(&root);
        let tree = build_tree(&files);
        let mut app = App::skeleton(root.clone(), files, tree);
        app.is_git = git(&root, &["rev-parse", "--git-dir"]).is_some();
        app.read_branch();
        app.load_branches();
        app.rebuild_changes();
        if let Some(rel) = open_rel {
            app.open_file(&rel);
        } else if app.files.iter().any(|f| f == "README.md") {
            app.open_file("README.md");
        } else {
            let readme = app
                .files
                .iter()
                .find(|f| !f.contains('/') && f.to_ascii_lowercase().ends_with(".md"))
                .cloned();
            if let Some(rel) = readme {
                app.open_file(&rel);
            }
        }
        app
    }

    fn read_branch(&mut self) {
        self.is_git = git(&self.root, &["rev-parse", "--git-dir"]).is_some();
        self.branch = if self.is_git {
            git(&self.root, &["rev-parse", "--abbrev-ref", "HEAD"])
                .map(|s| s.trim().trim_end_matches('\n').to_string())
                .unwrap_or_default()
        } else {
            String::new()
        };
    }

    pub fn change_count(&self) -> usize {
        self.staged.len() + self.unstaged.len()
    }

    // ---- workspace tree ----

    pub fn apply_tree_filter(&mut self) {
        let q = self.filter.text.trim().to_lowercase();
        if q.is_empty() {
            self.tree.clear_filter();
            return;
        }
        self.tree.filter(move |n| n.name.to_lowercase().contains(&q));
    }

    pub fn refresh_files(&mut self) {
        self.files = list_files(&self.root);
        self.tree = build_tree(&self.files);
        self.apply_tree_filter();
        self.read_branch();
    }

    /// Re-reads clean tabs whose files changed on disk, returning how many were reloaded.
    pub fn reload_clean_tabs(&mut self) -> usize {
        let mut reloaded = 0usize;
        for tab in &mut self.tabs {
            let abs = self.root.join(&tab.rel);
            let meta = std::fs::metadata(&abs).ok().and_then(|m| m.modified().ok());
            tab.mtime = meta;
            if let Ok(bytes) = std::fs::read(&abs) {
                if let Ok(text) = String::from_utf8(bytes) {
                    if text != tab.saved && !tab.dirty() {
                        tab.edit.replace_text(text.clone());
                        tab.saved = text;
                        reloaded += 1;
                    }
                }
            }
        }
        reloaded
    }

    /// Re-scans the tree, git changes, and reloads clean tabs whose files changed on disk.
    pub fn refresh_all(&mut self) {
        self.refresh_files();
        self.rebuild_changes();
        let reloaded = self.reload_clean_tabs();
        let msg = if reloaded > 0 {
            format!("Refreshed workspace · reloaded {reloaded} file(s)")
        } else {
            "Refreshed workspace".to_string()
        };
        self.set_status(msg);
    }

    // ---- tabs ----

    /// Switches to a tab (used by the tab strip and shortcuts) and clears any in-file find state.
    pub fn activate_tab(&mut self, i: usize) {
        if i < self.tabs.len() {
            self.active = i;
            self.show_changes = false;
            self.find = None;
        }
    }

    pub fn open_file(&mut self, rel: &str) {
        if let Some(i) = self.tabs.iter().position(|t| t.rel == rel) {
            self.activate_tab(i);
            return;
        }
        let abs = self.root.join(rel);
        let bytes = match std::fs::read(&abs) {
            Ok(b) => b,
            Err(e) => {
                self.set_status(format!("Could not open {rel}: {e}"));
                return;
            }
        };
        let text = match String::from_utf8(bytes) {
            Ok(t) => t,
            Err(_) => {
                self.set_status(format!("{rel} is not UTF-8 text"));
                return;
            }
        };
        let kind = kind_for(rel);
        let view = match kind {
            DocKind::Markdown | DocKind::Mermaid => ViewMode::Split,
            _ => ViewMode::Source,
        };
        let mtime = std::fs::metadata(&abs).ok().and_then(|m| m.modified().ok());
        self.tabs.push(Tab {
            rel: rel.to_string(),
            edit: TextEdit::new(text.clone()),
            saved: text,
            kind,
            view,
            diagram_style: 0,
            mtime,
            layout: CodeLayoutHandle::new(),
        });
        self.active = self.tabs.len() - 1;
        self.show_changes = false;
        self.find = None;
        self.status = None;
        self.tree.select(rel);
    }

    pub fn close_tab(&mut self, idx: usize) {
        if idx >= self.tabs.len() {
            return;
        }
        if idx == self.active || self.tabs.len() == 1 {
            self.find = None;
        }
        self.tabs.remove(idx);
        if self.tabs.is_empty() {
            self.active = 0;
        } else if self.active > idx {
            self.active -= 1;
        } else if self.active >= self.tabs.len() {
            self.active = self.tabs.len() - 1;
        }
    }

    pub fn save_active(&mut self) -> bool {
        if self.show_changes {
            return false;
        }
        let Some(tab) = self.tabs.get_mut(self.active) else { return false };
        let abs = self.root.join(&tab.rel);
        match std::fs::write(&abs, tab.edit.text.as_bytes()) {
            Ok(()) => {
                tab.saved = tab.edit.text.clone();
                tab.mtime = std::fs::metadata(&abs).ok().and_then(|m| m.modified().ok());
                let rel = tab.rel.clone();
                self.set_status(format!("Saved {rel}"));
                let _ = self.git_sig_update();
                true
            }
            Err(e) => {
                let rel = tab.rel.clone();
                self.set_status(format!("Save failed for {rel}: {e}"));
                false
            }
        }
    }

    pub fn reload_active(&mut self) {
        if self.show_changes {
            return;
        }
        let root = self.root.clone();
        let Some(tab) = self.tabs.get_mut(self.active) else { return };
        let abs = root.join(&tab.rel);
        match std::fs::read(&abs).ok().and_then(|b| String::from_utf8(b).ok()) {
            Some(text) => {
                tab.edit.replace_text(text.clone());
                tab.saved = text;
                tab.mtime = std::fs::metadata(&abs).ok().and_then(|m| m.modified().ok());
                let rel = tab.rel.clone();
                self.set_status(format!("Reloaded {rel} from disk"));
            }
            None => {
                let rel = tab.rel.clone();
                self.set_status(format!("Could not reload {rel}"));
            }
        }
    }

    pub fn set_status(&mut self, msg: impl Into<String>) {
        self.status = Some((msg.into(), Instant::now()));
    }

    pub fn toggle_changes(&mut self) {
        self.show_changes = !self.show_changes;
        if self.show_changes {
            self.sidebar_open = true;
            self.sidebar_tab = SidebarTab::Changes;
            self.palette = None;
            self.change_filter = None;
            if !self.demo {
                self.refresh_changes_if_stale();
                self.apply_change_filter();
            } else {
                self.apply_change_filter();
            }
        }
    }

    /// Shows the working-tree diff for every changed file.
    pub fn show_changes_view(&mut self) {
        self.show_changes = true;
        self.sidebar_open = true;
        self.sidebar_tab = SidebarTab::Changes;
        self.palette = None;
        self.change_filter = None;
        if !self.demo {
            self.rebuild_changes();
        } else {
            self.apply_change_filter();
        }
    }

    /// Opens the diff for one Source Control row: staged rows show index vs HEAD, unstaged rows
    /// show worktree vs index.
    pub fn open_change(&mut self, rel: &str, staged: bool) {
        self.show_changes = true;
        self.sidebar_open = true;
        self.sidebar_tab = SidebarTab::Changes;
        self.palette = None;
        self.change_filter = Some((staged, rel.to_string()));
        self.apply_change_filter();
    }

    fn apply_change_filter(&mut self) {
        let filtered = match &self.change_filter {
            Some((staged, rel)) => {
                let src = if *staged { &self.diff_staged } else { &self.diff_unstaged };
                let matched: Vec<FileDiff> = src.iter().filter(|d| d.path() == rel).cloned().collect();
                (!matched.is_empty()).then_some(matched)
            }
            None => None,
        };
        let files = match filtered {
            Some(files) => files,
            None => {
                // No filter, or the selected change disappeared: show the whole working tree.
                self.change_filter = None;
                self.diff_all.clone()
            }
        };
        self.diff = DiffState::new(files);
        self.diff.set_mode(self.diff_mode);
    }

    pub fn set_sidebar_tab(&mut self, tab: SidebarTab) {
        self.sidebar_tab = tab;
        if tab == SidebarTab::Changes && self.is_git {
            self.git_sig_update();
        }
    }

    // ---- resizable sidebar ----

    pub fn sidebar_drag_begin(&mut self) {
        self.sidebar_drag_from = self.sidebar_w;
    }

    pub fn sidebar_drag_to(&mut self, dx: f32) {
        if dx.is_finite() {
            self.sidebar_w = (self.sidebar_drag_from + dx).clamp(SIDEBAR_MIN, SIDEBAR_MAX);
        }
    }

    pub fn reset_sidebar_width(&mut self) {
        self.sidebar_w = SIDEBAR_DEFAULT;
    }

    // ---- font size ----

    pub fn set_font_size(&mut self, size: f32) {
        if !size.is_finite() {
            return;
        }
        self.font_size = size.clamp(FONT_MIN, FONT_MAX);
        let shown = if (self.font_size.fract()).abs() < 0.01 {
            format!("{}", self.font_size.round() as i32)
        } else {
            format!("{:.1}", self.font_size)
        };
        self.set_status(format!("Font size {shown} pt"));
    }

    pub fn adjust_font(&mut self, delta: f32) {
        self.set_font_size(self.font_size + delta);
    }

    pub fn reset_font(&mut self) {
        self.set_font_size(FONT_DEFAULT);
    }

    /// Scale factor against the 13 pt design base (used for Markdown and diagrams).
    pub fn font_scale(&self) -> f32 {
        self.font_size / FONT_BASE
    }

    /// Writes the active Mermaid tab to a standalone `.svg` next to its source using the
    /// tab's selected style preset. Returns true when the file was written.
    pub fn export_active_diagram_svg(&mut self, k: &rune_kit::Kit) -> bool {
        if self.show_changes {
            return false;
        }
        let Some(tab) = self.tabs.get(self.active) else { return false };
        if tab.kind != DocKind::Mermaid {
            self.set_status("Export SVG works on .mmd / .mermaid tabs");
            return false;
        }
        let preset = tab.diagram_style.min(crate::theme::DIAGRAM_PRESETS.len() - 1);
        let src = tab.edit.text.clone();
        let rel = tab.rel.clone();
        match crate::theme::render_svg(k, preset, &src) {
            Ok(svg) => {
                let out_rel = swap_ext(&rel, "svg");
                let abs = self.root.join(&out_rel);
                if let Some(parent) = abs.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                match std::fs::write(&abs, svg) {
                    Ok(()) => {
                        self.set_status(format!("Exported {out_rel}"));
                        true
                    }
                    Err(e) => {
                        self.set_status(format!("Export failed: {e}"));
                        false
                    }
                }
            }
            Err(e) => {
                self.set_status(format!("Diagram export failed: {e}"));
                false
            }
        }
    }

    // ---- in-file find ----

    pub fn open_find(&mut self, tx: &mut Tx) {
        if self.show_changes {
            return;
        }
        let Some(tab) = self.tabs.get_mut(self.active) else { return };
        if tab.view == ViewMode::Preview {
            tab.view = ViewMode::Split;
        }
        if self.find.is_some() {
            tx.focus_when_shown("find-input", true);
            return;
        }
        let mut query = TextEdit::new("");
        query.focused = true;
        self.find = Some(FindState { query, matches: Vec::new(), index: 0 });
        self.prompt = None;
        self.palette = None;
        tx.focus_when_shown("find-input", true);
    }

    pub fn close_find(&mut self, tx: &mut Tx) {
        self.find = None;
        if !self.show_changes && self.tabs.get(self.active).is_some() {
            tx.focus_when_shown("editor", false);
        } else {
            tx.blur();
        }
    }

    /// Recomputes matches for the active tab's text and selects the first one.
    pub fn update_find(&mut self, tx: &mut Tx) {
        let Some(tab) = self.tabs.get(self.active) else { return };
        let text = tab.edit.text.clone();
        let Some(f) = self.find.as_mut() else { return };
        f.matches = find_matches(&text, &f.query.text);
        f.index = 0;
        self.jump_to_find_match(tx);
    }

    pub fn find_step(&mut self, forward: bool, tx: &mut Tx) {
        let Some(f) = self.find.as_mut() else { return };
        if f.matches.is_empty() {
            return;
        }
        let len = f.matches.len();
        f.index = if forward { (f.index + 1) % len } else { (f.index + len - 1) % len };
        self.jump_to_find_match(tx);
    }

    fn jump_to_find_match(&mut self, tx: &mut Tx) {
        let Some(f) = self.find.as_ref() else { return };
        let Some(&(start, end)) = f.matches.get(f.index) else { return };
        let Some(tab) = self.tabs.get_mut(self.active) else { return };
        let len = tab.edit.text.len();
        let (start, end) = (start.min(len), end.min(len));
        tab.edit.set_selection(start, end);
        let line = tab.edit.text[..start].bytes().filter(|b| *b == b'\n').count();
        let anchor = SourceAnchor::at_line(line.saturating_sub(2));
        // The viewport's element key is `scroll` (a direct key match survives the scroll-bar
        // wrapper, which inserts a `scroll-scroll-area` ancestor between it and `editor`).
        let _ = tab.layout.scroll_to_anchor(tx, "scroll", anchor);
    }

    // ---- workspace text search ----

    pub fn focus_search(&mut self, tx: &mut Tx) {
        self.sidebar_open = true;
        self.sidebar_tab = SidebarTab::Search;
        self.search_query.focused = true;
        self.prompt = None;
        self.palette = None;
        tx.focus_when_shown("search-input", true);
    }

    /// Scans workspace text files for the query (smart-case, capped at 200 hits).
    pub fn run_search(&mut self) {
        self.search_hits.clear();
        self.search_files = 0;
        self.search_truncated = false;
        let query = self.search_query.text.trim().to_string();
        self.search_ran = !query.is_empty();
        if query.is_empty() {
            return;
        }
        const MAX_HITS: usize = 200;
        const MAX_FILE_BYTES: u64 = 512 * 1024;
        const MAX_FILES: usize = 3000;
        let mut file_set: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
        'files: for rel in self.files.iter().take(MAX_FILES) {
            let abs = self.root.join(rel);
            let Ok(meta) = std::fs::metadata(&abs) else { continue };
            if !meta.is_file() || meta.len() > MAX_FILE_BYTES {
                continue;
            }
            let Ok(bytes) = std::fs::read(&abs) else { continue };
            let Ok(text) = String::from_utf8(bytes) else { continue };
            if find_matches(&text, &query).is_empty() {
                continue;
            }
            for (start, end) in find_matches(&text, &query) {
                if self.search_hits.len() >= MAX_HITS {
                    self.search_truncated = true;
                    break 'files;
                }
                let line = text[..start].bytes().filter(|b| *b == b'\n').count() + 1;
                let line_start = text[..start].rfind('\n').map(|p| p + 1).unwrap_or(0);
                let line_end = text[start..].find('\n').map(|p| start + p).unwrap_or(text.len());
                let preview: String = text[line_start..line_end].trim().chars().take(140).collect();
                file_set.insert(rel.clone());
                self.search_hits.push(SearchHit { rel: rel.clone(), line, start, end, preview });
            }
        }
        self.search_files = file_set.len();
    }

    pub fn open_search_hit(&mut self, index: usize, tx: &mut Tx) {
        let Some(hit) = self.search_hits.get(index).cloned() else { return };
        self.open_file(&hit.rel);
        let line = hit.line.saturating_sub(1);
        if let Some(tab) = self.tabs.get_mut(self.active) {
            let len = tab.edit.text.len();
            tab.edit.set_selection(hit.start.min(len), hit.end.min(len));
            // If the editor is already laid out, land exactly on the matched line.
            let anchor = SourceAnchor::at_line(line.saturating_sub(2));
            let _ = tab.layout.scroll_to_anchor(tx, "scroll", anchor);
        }
        // A freshly opened tab has no layout snapshot yet: queue an approximate jump (line height
        // matches the editor style in ui.rs) so the first rendered frame is already at the hit.
        let line_height = (self.font_size * 1.55).round().max(1.0);
        let y = (line as f32 * line_height).max(0.0);
        tx.scroll_to_instant("scroll", 0.0, y);
        tx.focus_when_shown("editor", false);
        self.set_status(format!("{}:{}", hit.rel, hit.line));
    }

    // ---- prompt (new file / folder, rename, delete) ----

    fn open_prompt(&mut self, prompt: Prompt, tx: &mut Tx) {
        self.palette = None;
        self.tree_menu = None;
        self.prompt = Some(prompt);
        tx.focus_when_shown("prompt-input", true);
    }

    pub fn open_new_file_prompt(&mut self, dir_hint: Option<&str>, tx: &mut Tx) {
        let base = dir_hint
            .map(|d| format!("{}/", d.trim_end_matches('/')))
            .filter(|d| d != "/")
            .unwrap_or_default();
        let mut input = TextEdit::new(base.clone());
        input.focused = true;
        input.set_selection(base.len(), base.len());
        self.open_prompt(Prompt { kind: PromptKind::NewFile, input, error: None }, tx);
    }

    pub fn open_new_folder_prompt(&mut self, dir_hint: Option<&str>, tx: &mut Tx) {
        let base = dir_hint
            .map(|d| format!("{}/", d.trim_end_matches('/')))
            .filter(|d| d != "/")
            .unwrap_or_default();
        let mut input = TextEdit::new(base.clone());
        input.focused = true;
        input.set_selection(base.len(), base.len());
        self.open_prompt(Prompt { kind: PromptKind::NewFolder, input, error: None }, tx);
    }

    pub fn open_rename_prompt(&mut self, path: String, tx: &mut Tx) {
        let mut input = TextEdit::new(path.clone());
        input.focused = true;
        input.set_selection(0, path.len());
        self.open_prompt(Prompt { kind: PromptKind::Rename { path }, input, error: None }, tx);
    }

    pub fn open_delete_prompt(&mut self, path: String, tx: &mut Tx) {
        self.palette = None;
        self.tree_menu = None;
        self.prompt = Some(Prompt {
            kind: PromptKind::Delete { path },
            input: TextEdit::new(""),
            error: None,
        });
        tx.focus_when_shown("prompt-card", false);
    }

    pub fn cancel_prompt(&mut self, tx: &mut Tx) {
        self.prompt = None;
        if !self.show_changes && self.tabs.get(self.active).is_some() {
            tx.focus_when_shown("editor", false);
        } else {
            tx.blur();
        }
    }

    pub fn prompt_key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool {
        match &ev.key {
            Key::Escape => {
                self.cancel_prompt(tx);
                true
            }
            Key::Enter => {
                self.submit_prompt(tx);
                true
            }
            _ => false,
        }
    }

    fn prompt_error(&mut self, msg: impl Into<String>) {
        if let Some(p) = &mut self.prompt {
            p.error = Some(msg.into());
        }
    }

    pub fn submit_prompt(&mut self, tx: &mut Tx) {
        let Some(prompt) = self.prompt.as_ref() else { return };
        let kind = prompt.kind.clone();
        let input_text = prompt.input.text.clone();
        match kind {
            PromptKind::NewFile => {
                let rel = match normalize_rel(&input_text, false) {
                    Ok(r) => r,
                    Err(e) => {
                        self.prompt_error(e);
                        return;
                    }
                };
                let abs = self.root.join(&rel);
                if abs.exists() {
                    self.prompt_error(format!("{rel} already exists"));
                    return;
                }
                if let Some(parent) = abs.parent() {
                    if let Err(e) = std::fs::create_dir_all(parent) {
                        self.prompt_error(format!("Could not create folder: {e}"));
                        return;
                    }
                }
                if let Err(e) = std::fs::write(&abs, "") {
                    self.prompt_error(format!("Could not create file: {e}"));
                    return;
                }
                self.prompt = None;
                self.sidebar_tab = SidebarTab::Files;
                self.refresh_files();
                self.open_file(&rel);
                tx.focus_when_shown("editor", false);
                self.set_status(format!("Created {rel}"));
            }
            PromptKind::NewFolder => {
                let rel = match normalize_rel(&input_text, true) {
                    Ok(r) => r,
                    Err(e) => {
                        self.prompt_error(e);
                        return;
                    }
                };
                let abs = self.root.join(&rel);
                if abs.exists() {
                    self.prompt_error(format!("{rel} already exists"));
                    return;
                }
                if let Err(e) = std::fs::create_dir_all(&abs) {
                    self.prompt_error(format!("Could not create folder: {e}"));
                    return;
                }
                self.prompt = None;
                self.sidebar_tab = SidebarTab::Files;
                self.refresh_files();
                self.set_status(format!("Created folder {rel}"));
            }
            PromptKind::Rename { path } => {
                let is_dir = self
                    .tree
                    .get(&path)
                    .map(|n| n.dir)
                    .unwrap_or_else(|| self.root.join(&path).is_dir());
                let new_rel = match normalize_rel(&input_text, is_dir) {
                    Ok(r) => r,
                    Err(e) => {
                        self.prompt_error(e);
                        return;
                    }
                };
                if new_rel == path {
                    self.prompt = None;
                    return;
                }
                let old_abs = self.root.join(&path);
                let new_abs = self.root.join(&new_rel);
                if !old_abs.exists() {
                    self.refresh_files();
                    self.prompt_error(format!("{path} no longer exists"));
                    return;
                }
                if new_abs.exists() {
                    self.prompt_error(format!("{new_rel} already exists"));
                    return;
                }
                if let Some(parent) = new_abs.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                if let Err(e) = std::fs::rename(&old_abs, &new_abs) {
                    self.prompt_error(format!("Rename failed: {e}"));
                    return;
                }
                let prefix = format!("{path}/");
                for tab in &mut self.tabs {
                    if tab.rel == path {
                        tab.rel = new_rel.clone();
                    } else if let Some(rest) = tab.rel.strip_prefix(&prefix) {
                        tab.rel = format!("{new_rel}/{rest}");
                    }
                }
                self.prompt = None;
                self.find = None;
                self.refresh_files();
                if !self.demo {
                    self.rebuild_changes();
                }
                self.set_status(format!("Renamed {path} → {new_rel}"));
            }
            PromptKind::Delete { path } => {
                let abs = self.root.join(&path);
                let is_dir = abs.is_dir();
                let res = if is_dir { std::fs::remove_dir_all(&abs) } else { std::fs::remove_file(&abs) };
                if let Err(e) = res {
                    self.prompt_error(format!("Delete failed: {e}"));
                    return;
                }
                self.prompt = None;
                let prefix = format!("{path}/");
                let mut i = 0;
                while i < self.tabs.len() {
                    let rel = self.tabs[i].rel.clone();
                    if rel == path || rel.starts_with(&prefix) {
                        if i == self.active {
                            self.find = None;
                        }
                        self.tabs.remove(i);
                        if self.active > i {
                            self.active -= 1;
                        }
                    } else {
                        i += 1;
                    }
                }
                if self.tabs.is_empty() {
                    self.active = 0;
                } else if self.active >= self.tabs.len() {
                    self.active = self.tabs.len() - 1;
                }
                self.refresh_files();
                if !self.demo {
                    self.rebuild_changes();
                }
                let what = if is_dir { format!("folder {path}") } else { path.clone() };
                self.set_status(format!("Deleted {what}"));
            }
        }
    }

    /// The tree-selected path when Files is showing, else the active tab's path.
    pub fn target_path(&self) -> Option<String> {
        if self.sidebar_tab == SidebarTab::Files {
            if let Some(id) = self.tree.cursor() {
                if self.tree.get(id).is_some() {
                    return Some(id.to_string());
                }
            }
        }
        self.tabs.get(self.active).map(|t| t.rel.clone())
    }

    // ---- git: working tree, staging, commits and branches ----

    fn git_sig_update(&mut self) -> bool {
        if !self.is_git {
            self.is_git = git(&self.root, &["rev-parse", "--git-dir"]).is_some();
            if !self.is_git {
                return false;
            }
            self.load_branches();
        }
        let sig = status_sig(&self.root);
        let branch_now = git(&self.root, &["rev-parse", "--abbrev-ref", "HEAD"])
            .map(|s| s.trim().trim_end_matches('\n').to_string())
            .unwrap_or_default();
        if sig == self.git_sig && branch_now == self.branch {
            return false;
        }
        self.git_sig = sig;
        self.branch = branch_now;
        self.rebuild_changes_inner();
        self.load_branches();
        true
    }

    fn refresh_changes_if_stale(&mut self) {
        self.git_sig_update();
    }

    pub fn rebuild_changes(&mut self) {
        self.is_git = git(&self.root, &["rev-parse", "--git-dir"]).is_some();
        self.git_sig = status_sig(&self.root);
        self.read_branch();
        self.rebuild_changes_inner();
    }

    fn rebuild_changes_inner(&mut self) {
        let set = working_tree_changes(&self.root);
        self.staged = set.staged;
        self.unstaged = set.unstaged;
        self.diff_all = set.all_diffs;
        self.diff_staged = set.staged_diffs;
        self.diff_unstaged = set.unstaged_diffs;
        self.apply_change_filter();
    }

    fn after_git_change(&mut self, msg: String, _ok: bool) {
        self.git_sig = status_sig(&self.root);
        self.read_branch();
        self.load_branches();
        self.rebuild_changes_inner();
        self.set_status(msg);
    }

    pub fn stage_file(&mut self, rel: &str) {
        match git_run(&self.root, &["add", "--", rel]) {
            Ok(_) => self.after_git_change(format!("Staged {rel}"), true),
            Err(e) => self.set_status(format!("Could not stage {rel}: {e}")),
        }
    }

    pub fn unstage_file(&mut self, rel: &str) {
        let attempts: [&[&str]; 3] = [
            &["restore", "--staged", "--", rel],
            &["reset", "-q", "HEAD", "--", rel],
            &["rm", "--cached", "-q", "--", rel],
        ];
        let mut last_err = String::new();
        for args in attempts {
            match git_run(&self.root, args) {
                Ok(_) => {
                    self.after_git_change(format!("Unstaged {rel}"), true);
                    return;
                }
                Err(e) => last_err = e,
            }
        }
        self.set_status(format!("Could not unstage {rel}: {last_err}"));
    }

    pub fn stage_all(&mut self) {
        match git_run(&self.root, &["add", "-A"]) {
            Ok(_) => self.after_git_change("Staged all changes".to_string(), true),
            Err(e) => self.set_status(format!("Stage all failed: {e}")),
        }
    }

    pub fn unstage_all(&mut self) {
        let attempts: [&[&str]; 3] = [
            &["restore", "--staged", "."],
            &["reset", "-q"],
            &["rm", "-r", "--cached", "-q", "--", "."],
        ];
        let mut last_err = String::new();
        for args in attempts {
            match git_run(&self.root, args) {
                Ok(_) => {
                    self.after_git_change("Unstaged all changes".to_string(), true);
                    return;
                }
                Err(e) => last_err = e,
            }
        }
        self.set_status(format!("Unstage all failed: {last_err}"));
    }

    pub fn commit_staged(&mut self) -> bool {
        let msg = self.commit_msg.text.trim().to_string();
        if msg.is_empty() {
            self.set_status("Write a commit message first");
            return false;
        }
        if self.staged.is_empty() {
            self.set_status("Stage changes before committing");
            return false;
        }
        match git_run(&self.root, &["commit", "-m", &msg]) {
            Ok(_) => {
                self.commit_msg = TextEdit::new("");
                let shown: String = msg.chars().take(60).collect();
                self.after_git_change(format!("Committed: {shown}"), true);
                true
            }
            Err(e) => {
                self.set_status(format!("Commit failed: {e}"));
                false
            }
        }
    }

    pub fn load_branches(&mut self) {
        if !self.is_git {
            self.branches.clear();
            return;
        }
        let out = git(
            &self.root,
            &["branch", "--sort=-committerdate", "--format=%(HEAD)\t%(refname:short)"],
        )
        .unwrap_or_default();
        self.branches = out
            .lines()
            .filter_map(|line| {
                let (head, name) = line.split_once('\t')?;
                let name = name.trim();
                if name.is_empty() {
                    return None;
                }
                Some(BranchInfo { name: name.to_string(), current: head.trim() == "*" })
            })
            .collect();
    }

    pub fn open_branches_palette(&mut self, tx: &mut Tx) {
        if !self.is_git {
            self.set_status("This folder is not a git repository");
            return;
        }
        self.load_branches();
        self.open_palette(PaletteKind::Branches, tx);
    }

    pub fn checkout_branch(&mut self, name: &str) -> bool {
        if name.is_empty() {
            return false;
        }
        if name == self.branch {
            self.load_branches();
            self.set_status(format!("Already on branch {name}"));
            return true;
        }
        match git_run(&self.root, &["checkout", name]) {
            Ok(_) => {
                self.load_branches();
                self.refresh_files();
                self.rebuild_changes();
                let reloaded = self.reload_clean_tabs();
                let msg = if reloaded > 0 {
                    format!("Switched to branch {name} · reloaded {reloaded} file(s)")
                } else {
                    format!("Switched to branch {name}")
                };
                self.set_status(msg);
                true
            }
            Err(e) => {
                self.set_status(format!("Checkout failed: {e}"));
                false
            }
        }
    }

    pub fn set_diff_mode(&mut self, mode: DiffMode) {
        self.diff_mode = mode;
        self.diff.set_mode(mode);
    }

    // ---- command palette ----

    pub fn open_palette(&mut self, kind: PaletteKind, tx: &mut Tx) {
        let mut query = TextEdit::new("");
        query.focused = true;
        self.palette = Some(Palette { kind, query, sel: 0 });
        tx.focus_when_shown("palette-input", true);
    }

    pub fn close_palette(&mut self, tx: &mut Tx) {
        self.palette = None;
        if !self.show_changes && self.tabs.get(self.active).is_some() {
            tx.focus_when_shown("editor", false);
        } else {
            tx.blur();
        }
    }
}

pub fn view_index(v: ViewMode) -> usize {
    match v {
        ViewMode::Source => 0,
        ViewMode::Split => 1,
        ViewMode::Preview => 2,
    }
}

pub fn view_from_index(i: usize) -> ViewMode {
    match i {
        0 => ViewMode::Source,
        1 => ViewMode::Split,
        _ => ViewMode::Preview,
    }
}

/// Replaces (or appends) the file extension of a workspace-relative path.
pub fn swap_ext(rel: &str, ext: &str) -> String {
    let (dir, name) = match rel.rsplit_once('/') {
        Some((d, n)) => (format!("{d}/"), n),
        None => (String::new(), rel),
    };
    let stem = match name.rsplit_once('.') {
        Some((s, _)) if !s.is_empty() => s,
        _ => name,
    };
    format!("{dir}{stem}.{ext}")
}

pub fn file_name(rel: &str) -> &str {
    rel.rsplit('/').next().unwrap_or(rel)
}

pub fn kind_for(rel: &str) -> DocKind {
    let ext = extension(rel);
    match ext.as_str() {
        "md" | "markdown" | "mdx" => DocKind::Markdown,
        "mmd" | "mermaid" => DocKind::Mermaid,
        _ if language_for(rel).is_some() => DocKind::Code,
        _ => DocKind::Text,
    }
}

fn extension(rel: &str) -> String {
    Path::new(rel).extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase()
}

pub fn language_for(rel: &str) -> Option<&'static str> {
    Some(match extension(rel).as_str() {
        "rs" => "rust",
        "py" => "python",
        "go" => "go",
        "c" | "h" => "c",
        "cc" | "cpp" | "cxx" | "hpp" | "hh" => "cpp",
        "js" | "mjs" | "cjs" => "javascript",
        "ts" => "typescript",
        "tsx" => "tsx",
        "jsx" => "jsx",
        "json" | "jsonc" => "json",
        "toml" => "toml",
        "yaml" | "yml" => "yaml",
        "md" | "markdown" | "mdx" => "markdown",
        "html" | "htm" => "html",
        "css" => "css",
        "scss" => "scss",
        "sh" | "bash" | "zsh" => "bash",
        "sql" => "sql",
        "swift" => "swift",
        "kt" | "kts" => "kotlin",
        "java" => "java",
        "rb" => "ruby",
        "php" => "php",
        "lua" => "lua",
        "zig" => "zig",
        "xml" => "xml",
        "diff" | "patch" => "diff",
        "csv" => "csv",
        "dockerfile" => "dockerfile",
        "nix" => "nix",
        "hs" => "haskell",
        "ex" | "exs" => "elixir",
        "dart" => "dart",
        "vue" => "vue",
        "svelte" => "svelte",
        _ => return None,
    })
}

// ---- filesystem scanning ----

fn git(root: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git").arg("-C").arg(root).args(args).output().ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn git_bytes(root: &Path, args: &[&str]) -> Option<Vec<u8>> {
    let out = Command::new("git").arg("-C").arg(root).args(args).output().ok()?;
    if !out.status.success() {
        return None;
    }
    Some(out.stdout)
}

/// Runs a git command and returns stdout, or a human-readable first line of stderr.
fn git_run(root: &Path, args: &[&str]) -> Result<String, String> {
    match Command::new("git").arg("-C").arg(root).args(args).output() {
        Ok(out) if out.status.success() => Ok(String::from_utf8_lossy(&out.stdout).into_owned()),
        Ok(out) => {
            let err = String::from_utf8_lossy(&out.stderr);
            let line = err
                .lines()
                .map(str::trim)
                .find(|l| !l.is_empty())
                .unwrap_or("git command failed");
            let line = line
                .strip_prefix("fatal: ")
                .or_else(|| line.strip_prefix("error: "))
                .unwrap_or(line);
            Err(line.to_string())
        }
        Err(e) => Err(format!("could not run git: {e}")),
    }
}

/// Lists workspace files, preferring `git ls-files` (so `.gitignore` is honoured) and falling
/// back to a small directory walk outside a git repository.
pub fn list_files(root: &Path) -> Vec<String> {
    if let Some(out) = git(root, &["ls-files", "-z", "--cached", "--others", "--exclude-standard"]) {
        let mut v: Vec<String> = out
            .split('\0')
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .filter(|rel| root.join(rel).is_file())
            .collect();
        v.sort();
        v.dedup();
        v.truncate(MAX_FILES);
        if !v.is_empty() {
            return v;
        }
    }
    let mut v = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for entry in rd.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') && name != ".github" && name != ".gitignore" {
                continue;
            }
            if matches!(name.as_str(), "node_modules" | "target" | "dist" | "build" | "vendor" | "__pycache__") {
                if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                    continue;
                }
            }
            let path = entry.path();
            let Ok(ft) = entry.file_type() else { continue };
            if ft.is_dir() {
                stack.push(path);
            } else if ft.is_file() {
                if let Ok(rel) = path.strip_prefix(root) {
                    v.push(rel.to_string_lossy().replace('\\', "/"));
                    if v.len() >= MAX_FILES {
                        break;
                    }
                }
            }
        }
    }
    v.sort();
    v
}

pub fn build_tree(files: &[String]) -> FileModel {
    let mut tree: FileModel = FileTree::new()
        .compact_folders(true)
        .dirs_first(true)
        .build(files.iter().map(|p| (p.as_str(), ())));
    // Open a common prefix of directories so a repo does not start as one closed folder.
    let prefixes = ["src", "docs", "lib", "app", "crates", "packages", "examples", "tests"];
    for p in prefixes {
        if files.iter().any(|f| f.starts_with(&format!("{p}/"))) {
            tree.set_expanded(p, true);
        }
    }
    tree
}

fn status_sig(root: &Path) -> String {
    git(root, &["status", "--porcelain=v1", "-z", "--untracked-files=all"]).unwrap_or_default()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatusEntry {
    pub x: char,
    pub y: char,
    pub rel: String,
    pub orig: Option<String>,
}

fn parse_status(out: &str) -> Vec<StatusEntry> {
    let mut entries = Vec::new();
    let mut it = out.split('\0');
    while let Some(entry) = it.next() {
        if entry.len() < 4 {
            continue;
        }
        let b = entry.as_bytes();
        let x = b[0] as char;
        let y = b[1] as char;
        let rel = entry[3..].to_string();
        let mut orig = None;
        if matches!(x, 'R' | 'C') || matches!(y, 'R' | 'C') {
            // With -z the source path follows as its own NUL-terminated field.
            orig = it.next().filter(|s| !s.is_empty()).map(str::to_string);
        }
        if !rel.is_empty() {
            entries.push(StatusEntry { x, y, rel, orig });
        }
    }
    entries
}

#[derive(Clone, Debug)]
enum FileText {
    Missing,
    Binary,
    Text(String),
}

impl FileText {
    fn from_bytes(bytes: Option<Vec<u8>>) -> FileText {
        match bytes {
            None => FileText::Missing,
            Some(b) => match String::from_utf8(b) {
                Ok(t) => FileText::Text(t),
                Err(_) => FileText::Binary,
            },
        }
    }
    fn text(&self) -> Option<&str> {
        match self {
            FileText::Text(t) => Some(t.as_str()),
            _ => None,
        }
    }
    fn exists(&self) -> bool {
        !matches!(self, FileText::Missing)
    }
    fn binary(&self) -> bool {
        matches!(self, FileText::Binary)
    }
}

fn read_worktree(root: &Path, rel: &str) -> FileText {
    FileText::from_bytes(std::fs::read(root.join(rel)).ok())
}

/// Builds one change entry (and optionally its diff) for a file whose old/new versions are known.
fn build_entry(rel: &str, status: char, old: &FileText, new: &FileText) -> (ChangedEntry, Option<FileDiff>) {
    let binary = old.binary() || new.binary();
    if binary {
        return (
            ChangedEntry { rel: rel.to_string(), status, added: 0, deleted: 0, binary: true },
            None,
        );
    }
    if !old.exists() && !new.exists() {
        return (
            ChangedEntry { rel: rel.to_string(), status, added: 0, deleted: 0, binary: false },
            None,
        );
    }
    let old_path = old.exists().then(|| rel.to_string());
    let new_path = new.exists().then(|| rel.to_string());
    let old_text = old.text().unwrap_or("");
    let new_text = new.text().unwrap_or("");
    let diff = FileDiff::between(old_path, new_path, old_text, new_text);
    let entry = ChangedEntry {
        rel: rel.to_string(),
        status,
        added: diff.additions(),
        deleted: diff.deletions(),
        binary: false,
    };
    (entry, Some(diff))
}

/// The working tree split into staged (`HEAD` → index) and unstaged (index → worktree) entries,
/// plus one combined diff per changed path against `HEAD` for the diff pane.
#[derive(Default)]
pub struct ChangeSet {
    pub staged: Vec<ChangedEntry>,
    pub unstaged: Vec<ChangedEntry>,
    /// One diff per changed path: worktree vs HEAD.
    pub all_diffs: Vec<FileDiff>,
    /// Staged diffs: index vs HEAD.
    pub staged_diffs: Vec<FileDiff>,
    /// Unstaged diffs: worktree vs index.
    pub unstaged_diffs: Vec<FileDiff>,
}

pub fn working_tree_changes(root: &Path) -> ChangeSet {
    let mut set = ChangeSet::default();
    let Some(status_out) = git(root, &["status", "--porcelain=v1", "-z", "--untracked-files=all"]) else {
        return set;
    };
    let entries = parse_status(&status_out);

    // One lookup per path, shared between the staged view, the unstaged view and the HEAD diff.
    let mut cache: std::collections::BTreeMap<String, (FileText, FileText, FileText)> =
        std::collections::BTreeMap::new();
    for e in &entries {
        cache.entry(e.rel.clone()).or_insert_with(|| {
            let head = FileText::from_bytes(git_bytes(root, &["show", &format!("HEAD:{}", e.rel)]));
            let index = FileText::from_bytes(git_bytes(root, &["show", &format!(":{}", e.rel)]));
            let work = read_worktree(root, &e.rel);
            (head, index, work)
        });
    }

    // Combined working tree vs HEAD diff (BTreeMap keeps the file order stable).
    for (rel, (head, _, work)) in &cache {
        if !head.exists() && !work.exists() {
            continue;
        }
        let (_, diff) = build_entry(rel, 'M', head, work);
        if let Some(d) = diff {
            set.all_diffs.push(d);
        }
    }

    for e in &entries {
        let Some((head, index, work)) = cache.get(&e.rel) else { continue };
        // Staged side: X column, HEAD -> index.
        if e.x != ' ' && e.x != '?' && e.x != '!' {
            let status = match e.x {
                'A' => 'A',
                'D' => 'D',
                'R' => 'R',
                'C' => 'C',
                _ => 'M',
            };
            let (entry, diff) = build_entry(&e.rel, status, head, index);
            if let Some(d) = diff {
                set.staged_diffs.push(d);
            }
            set.staged.push(entry);
        }
        // Unstaged side: Y column (or untracked), index -> worktree.
        if e.x == '?' && e.y == '?' {
            let (entry, diff) = build_entry(&e.rel, 'U', &FileText::Missing, work);
            if let Some(d) = diff {
                set.unstaged_diffs.push(d);
            }
            set.unstaged.push(entry);
        } else if e.y != ' ' && e.y != '!' {
            let status = match e.y {
                'D' => 'D',
                _ => 'M',
            };
            let (entry, diff) = build_entry(&e.rel, status, index, work);
            if let Some(d) = diff {
                set.unstaged_diffs.push(d);
            }
            set.unstaged.push(entry);
        }
    }
    set
}

// ---- text search ----

fn char_eq_fold(hay: char, needle: char, case_sensitive: bool) -> bool {
    if case_sensitive || hay == needle {
        hay == needle
    } else if hay.is_ascii() && needle.is_ascii() {
        hay.eq_ignore_ascii_case(&needle)
    } else {
        hay.to_lowercase().eq(needle.to_lowercase())
    }
}

/// Non-overlapping smart-case matches: case-insensitive unless the query contains an uppercase
/// letter. Returns UTF-8 byte ranges into `text`.
pub fn find_matches(text: &str, query: &str) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    if query.is_empty() {
        return out;
    }
    let case_sensitive = query.chars().any(|c| c.is_uppercase());
    let q_chars: Vec<char> = query.chars().collect();
    let t_chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut i = 0usize;
    while i + q_chars.len() <= t_chars.len() {
        let mut matched = true;
        for (k, &qc) in q_chars.iter().enumerate() {
            if !char_eq_fold(t_chars[i + k].1, qc, case_sensitive) {
                matched = false;
                break;
            }
        }
        if matched {
            let start = t_chars[i].0;
            let end = t_chars.get(i + q_chars.len()).map(|&(b, _)| b).unwrap_or(text.len());
            out.push((start, end));
            i += q_chars.len();
            if out.len() >= 20_000 {
                break;
            }
        } else {
            i += 1;
        }
    }
    out
}

/// Validates a workspace-relative path for creating/renaming files and folders.
/// Rejects absolute paths, `..`, `.git`, and trailing `/` on file names.
pub fn normalize_rel(input: &str, allow_dir: bool) -> Result<String, String> {
    let trimmed = input.trim().replace('\\', "/");
    if trimmed.is_empty() {
        return Err("Enter a name".into());
    }
    if trimmed.starts_with('/') || trimmed.as_bytes().get(1) == Some(&b':') {
        return Err("Use a path relative to the workspace".into());
    }
    let mut parts: Vec<&str> = Vec::new();
    for part in trimmed.split('/') {
        match part {
            "" | "." => {}
            ".." => return Err("Path cannot contain ..".into()),
            ".git" => return Err("Cannot modify .git".into()),
            p => {
                if p.contains('\0') {
                    return Err("Invalid character in path".into());
                }
                parts.push(p);
            }
        }
    }
    if parts.is_empty() {
        return Err("Enter a name".into());
    }
    if !allow_dir && trimmed.ends_with('/') {
        return Err("Enter a file name, not a folder".into());
    }
    Ok(parts.join("/"))
}

// ---- fuzzy matching ----

fn token_score(token: &str, hay: &str) -> Option<i32> {
    let hchars: Vec<char> = hay.chars().collect();
    let mut hi = 0usize;
    let mut prev: Option<usize> = None;
    let mut score = 0i32;
    for tc in token.chars() {
        let mut found = None;
        let mut k = hi;
        while k < hchars.len() {
            if hchars[k] == tc {
                found = Some(k);
                break;
            }
            k += 1;
        }
        let f = found?;
        score += 1;
        if prev.map(|p| p + 1 == f).unwrap_or(false) {
            score += 4;
        }
        if f == 0 || matches!(hchars[f - 1], '/' | '_' | '-' | '.' | ' ') {
            score += 6;
        }
        prev = Some(f);
        hi = f + 1;
    }
    Some(score)
}

/// Fuzzy path score: every whitespace-separated token must appear as a case-insensitive
/// subsequence, with bonuses for consecutive runs, word starts, basename prefixes and exact
/// substrings. Higher is better; `None` means no match.
pub fn fuzzy_score(query: &str, path: &str) -> Option<i32> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return Some(0);
    }
    let hay = path.to_lowercase();
    let mut total = 0;
    for token in q.split_whitespace() {
        total += token_score(token, &hay)?;
    }
    let base = hay.rsplit('/').next().unwrap_or("");
    if base.starts_with(q.as_str()) {
        total += 20;
    }
    if hay.contains(&q) {
        total += 12;
    }
    total -= (path.chars().count() as i32) / 12;
    Some(total)
}

pub fn rank_files(files: &[String], query: &str, limit: usize) -> Vec<(String, i32)> {
    let mut scored: Vec<(String, i32)> = files
        .iter()
        .filter_map(|f| fuzzy_score(query, f).map(|s| (f.clone(), s)))
        .collect();
    scored.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    scored.truncate(limit);
    scored
}

pub fn palette_rows(s: &App) -> Vec<PaletteRow> {
    let Some(p) = &s.palette else { return Vec::new() };
    let q = p.query.text.as_str();
    match p.kind {
        PaletteKind::Files => rank_files(&s.files, q, 60)
            .into_iter()
            .map(|(rel, _)| PaletteRow::File { rel })
            .collect(),
        PaletteKind::Commands => {
            let qt = q.trim().to_lowercase();
            COMMANDS
                .iter()
                .filter(|c| {
                    qt.is_empty()
                        || qt
                            .split_whitespace()
                            .all(|tok| c.label.to_lowercase().contains(tok))
                })
                .map(|c| PaletteRow::Command { id: c.id, label: c.label, shortcut: c.shortcut })
                .collect()
        }
        PaletteKind::Branches => {
            let qt = q.trim().to_lowercase();
            s.branches
                .iter()
                .filter(|b| {
                    qt.is_empty()
                        || qt
                            .split_whitespace()
                            .all(|tok| b.name.to_lowercase().contains(tok))
                })
                .map(|b| PaletteRow::Branch { name: b.name.clone(), current: b.current })
                .collect()
        }
    }
}

pub fn palette_key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    match &ev.key {
        Key::Escape => {
            s.close_palette(tx);
            true
        }
        Key::Up => {
            if let Some(p) = &mut s.palette {
                p.sel = p.sel.saturating_sub(1);
            }
            true
        }
        Key::Down => {
            let n = palette_rows(s).len();
            if let Some(p) = &mut s.palette {
                if n > 0 {
                    p.sel = (p.sel + 1).min(n - 1);
                }
            }
            true
        }
        Key::Enter => {
            run_palette_selection(s, tx);
            true
        }
        _ => false,
    }
}

pub fn run_palette_selection(s: &mut App, tx: &mut Tx) {
    let Some(p) = &s.palette else { return };
    let sel = p.sel;
    let rows = palette_rows(s);
    let Some(row) = rows.get(sel).cloned() else {
        s.close_palette(tx);
        return;
    };
    run_palette_row(s, row, tx);
}

pub fn run_palette_row(s: &mut App, row: PaletteRow, tx: &mut Tx) {
    s.palette = None;
    match row {
        PaletteRow::File { rel } => {
            s.open_file(&rel);
            tx.focus_when_shown("editor", false);
        }
        PaletteRow::Branch { name, .. } => {
            s.checkout_branch(&name);
            if s.tabs.get(s.active).is_some() {
                tx.focus_when_shown("editor", false);
            }
        }
        PaletteRow::Command { id, .. } => match id {
            "open-file" => s.open_palette(PaletteKind::Files, tx),
            "find" => s.open_find(tx),
            "search" => s.focus_search(tx),
            "new-file" => s.open_new_file_prompt(None, tx),
            "new-folder" => s.open_new_folder_prompt(None, tx),
            "rename" => match s.target_path() {
                Some(path) => s.open_rename_prompt(path, tx),
                None => s.set_status("Select a file or folder to rename"),
            },
            "delete" => match s.target_path() {
                Some(path) => s.open_delete_prompt(path, tx),
                None => s.set_status("Select a file or folder to delete"),
            },
            "save" => {
                s.save_active();
                tx.focus_when_shown("editor", false);
            }
            "close-tab" => {
                s.close_tab(s.active);
                if !s.show_changes && s.tabs.get(s.active).is_some() {
                    tx.focus_when_shown("editor", false);
                }
            }
            "toggle-sidebar" => s.sidebar_open = !s.sidebar_open,
            "changes" => s.show_changes_view(),
            "view-source" => set_active_view(s, ViewMode::Source),
            "view-split" => set_active_view(s, ViewMode::Split),
            "view-preview" => set_active_view(s, ViewMode::Preview),
            "git-checkout" => s.open_branches_palette(tx),
            "git-stage-all" => s.stage_all(),
            "git-unstage-all" => s.unstage_all(),
            "git-commit" => {
                s.commit_staged();
            }
            "font-inc" => s.adjust_font(1.0),
            "font-dec" => s.adjust_font(-1.0),
            "font-reset" => s.reset_font(),
            "reload" => s.refresh_all(),
            "reload-file" => s.reload_active(),
            _ => {}
        },
    }
}

fn set_active_view(s: &mut App, view: ViewMode) {
    if let Some(tab) = s.tabs.get_mut(s.active) {
        tab.view = view;
    }
}

// ---- global key handling ----

pub fn on_key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if let Some(prompt) = &s.prompt {
        // Delete is a confirmation dialog with no text field: Enter confirms, Esc cancels.
        if matches!(prompt.kind, PromptKind::Delete { .. }) && matches!(ev.key, Key::Enter | Key::Escape) {
            return s.prompt_key(ev, tx);
        }
        return false;
    }
    if s.palette.is_some() {
        if ev.is_command('p') {
            if ev.mods.shift {
                if matches!(s.palette.as_ref().map(|p| p.kind), Some(PaletteKind::Commands)) {
                    s.close_palette(tx);
                } else {
                    s.open_palette(PaletteKind::Commands, tx);
                }
            } else {
                s.close_palette(tx);
            }
            return true;
        }
        return false;
    }
    if ev.is_command('p') {
        let kind = if ev.mods.shift { PaletteKind::Commands } else { PaletteKind::Files };
        s.open_palette(kind, tx);
        return true;
    }
    if ev.is_command('f') {
        s.open_find(tx);
        return true;
    }
    if ev.is_command('n') {
        if ev.mods.shift {
            s.open_new_folder_prompt(None, tx);
        } else {
            s.open_new_file_prompt(None, tx);
        }
        return true;
    }
    if matches!(ev.key, Key::Function(2)) && !ev.mods.cmd && !ev.mods.alt {
        match s.target_path() {
            Some(path) => s.open_rename_prompt(path, tx),
            None => s.set_status("Select a file or folder to rename"),
        }
        return true;
    }
    if ev.mods.cmd && matches!(ev.key, Key::Backspace) {
        match s.target_path() {
            Some(path) => s.open_delete_prompt(path, tx),
            None => s.set_status("Select a file or folder to delete"),
        }
        return true;
    }
    if ev.is_command('s') {
        s.save_active();
        return true;
    }
    if ev.is_command('w') {
        if !s.show_changes {
            s.close_tab(s.active);
        }
        return true;
    }
    if ev.is_command('b') {
        s.sidebar_open = !s.sidebar_open;
        return true;
    }
    if ev.is_command('g') && ev.mods.shift {
        s.toggle_changes();
        return true;
    }
    if ev.is_command('r') {
        s.refresh_all();
        return true;
    }
    // Font size: ⌘+ / ⌘= grows, ⌘− shrinks, ⌘0 resets.
    if ev.mods.cmd && !ev.mods.alt {
        match &ev.key {
            Key::Command('=') | Key::Command('+') => {
                s.adjust_font(1.0);
                return true;
            }
            Key::Command('-') | Key::Command('_') => {
                s.adjust_font(-1.0);
                return true;
            }
            Key::Command('0') if !ev.mods.shift => {
                s.reset_font();
                return true;
            }
            Key::Enter => {
                s.commit_staged();
                return true;
            }
            _ => {}
        }
    }
    if matches!(ev.key, Key::Escape) && s.find.is_some() {
        s.close_find(tx);
        return true;
    }
    if let Key::Command(c) = &ev.key {
        if let Some(d) = c.to_digit(10) {
            if d >= 1 && !ev.mods.shift {
                let idx = (d as usize) - 1;
                if idx < s.tabs.len() {
                    s.activate_tab(idx);
                    return true;
                }
            }
        }
    }
    if s.show_changes && s.diff.key(ev, tx) {
        return true;
    }
    false
}

/// Called from the app poll with the seconds since the last poll.
pub fn poll(s: &mut App, dt: f64, _tx: &mut Tx) -> bool {
    s.poll_acc += dt.max(0.0);
    if s.poll_acc < 1.0 {
        return false;
    }
    s.poll_acc = 0.0;
    let mut changed = false;
    if let Some((_, at)) = &s.status {
        if at.elapsed().as_secs_f32() > STATUS_TTL_SECS {
            s.status = None;
            changed = true;
        }
    }
    if s.demo {
        return changed;
    }
    // Pick up external edits (an agent, a terminal) without disturbing dirty tabs.
    let mut reloaded = 0usize;
    for tab in &mut s.tabs {
        let abs = s.root.join(&tab.rel);
        let m = std::fs::metadata(&abs).ok().and_then(|m| m.modified().ok());
        if m.is_some() && m != tab.mtime {
            tab.mtime = m;
            if !tab.dirty() {
                if let Ok(bytes) = std::fs::read(&abs) {
                    if let Ok(text) = String::from_utf8(bytes) {
                        if text != tab.saved {
                            tab.edit.replace_text(text.clone());
                            tab.saved = text;
                            reloaded += 1;
                        }
                    }
                }
            }
        }
    }
    if reloaded > 0 {
        s.set_status(format!("Reloaded {reloaded} changed file(s) from disk"));
        changed = true;
    }
    if s.git_sig_update() {
        changed = true;
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune::Mods;

    #[test]
    fn fuzzy_ranks_basename_prefix_first() {
        let files = vec![
            "src/app.rs".to_string(),
            "src/main.rs".to_string(),
            "docs/appendix.md".to_string(),
            "src/tabs/active_pane.rs".to_string(),
        ];
        let ranked = rank_files(&files, "app", 10);
        assert_eq!(ranked[0].0, "src/app.rs");
        assert!(ranked.iter().any(|(f, _)| f == "docs/appendix.md"));
        assert!(fuzzy_score("zzz", "src/app.rs").is_none());
        assert!(fuzzy_score("smr", "src/main.rs").is_some());
        // Tokens narrow the set: "app rs" matches app.rs but not appendix.md.
        let ranked = rank_files(&files, "app rs", 10);
        assert!(ranked.iter().all(|(f, _)| f.ends_with(".rs")));
        assert_eq!(ranked[0].0, "src/app.rs");
    }

    #[test]
    fn swap_ext_keeps_directories_and_handles_extensionless_names() {
        assert_eq!(swap_ext("docs/flow.mmd", "svg"), "docs/flow.svg");
        assert_eq!(swap_ext("flow.mermaid", "svg"), "flow.svg");
        assert_eq!(swap_ext("docs/Makefile", "svg"), "docs/Makefile.svg");
        assert_eq!(swap_ext("a/b.tar.gz", "svg"), "a/b.tar.svg");
    }

    #[test]
    fn kinds_and_languages() {
        assert_eq!(kind_for("README.md"), DocKind::Markdown);
        assert_eq!(kind_for("docs/flow.mmd"), DocKind::Mermaid);
        assert_eq!(kind_for("src/main.rs"), DocKind::Code);
        assert_eq!(kind_for("notes.txt"), DocKind::Text);
        assert_eq!(language_for("src/main.rs"), Some("rust"));
        assert_eq!(language_for("a.b.tsx"), Some("tsx"));
        assert_eq!(language_for("Makefile"), None);
    }

    #[test]
    fn status_z_parsing_handles_renames_and_untracked() {
        let s = " M src/app.rs\0?? docs/new.md\0R  src/new.rs\0src/old.rs\0A  added.txt\0 D gone.txt\0";
        let got = parse_status(s);
        let name = |e: &StatusEntry| e.rel.clone();
        assert_eq!(got.iter().map(name).collect::<Vec<_>>(), vec!["src/app.rs", "docs/new.md", "src/new.rs", "added.txt", "gone.txt"]);
        assert_eq!((got[0].x, got[0].y), (' ', 'M'));
        assert_eq!((got[1].x, got[1].y), ('?', '?'));
        assert_eq!(got[2].orig.as_deref(), Some("src/old.rs"));
        assert_eq!(got[2].rel, "src/new.rs");
        assert_eq!((got[3].x, got[3].y), ('A', ' '));
        assert_eq!((got[4].x, got[4].y), (' ', 'D'));
    }

    #[test]
    fn font_size_adjusts_clamps_and_resets() {
        let mut app = App::skeleton(PathBuf::from("/tmp"), Vec::new(), build_tree(&[]));
        assert_eq!(app.font_size, FONT_DEFAULT);
        app.adjust_font(2.0);
        assert_eq!(app.font_size, 15.0);
        app.adjust_font(100.0);
        assert_eq!(app.font_size, FONT_MAX);
        app.adjust_font(-100.0);
        assert_eq!(app.font_size, FONT_MIN);
        app.reset_font();
        assert_eq!(app.font_size, FONT_DEFAULT);
        app.set_font_size(f32::NAN);
        assert_eq!(app.font_size, FONT_DEFAULT);
    }

    fn temp_repo(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "tinta-test-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn working_tree_changes_builds_diffs_for_modified_added_and_deleted() {
        let dir = temp_repo("git");
        let run = |args: &[&str]| {
            let out = Command::new("git").arg("-C").arg(&dir).args(args).output().expect("git runs");
            assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        };
        run(&["init", "-q"]);
        run(&["config", "user.email", "t@example.com"]);
        run(&["config", "user.name", "T"]);
        std::fs::write(dir.join("keep.rs"), "fn main() {\n    println!(\"hi\");\n}\n").unwrap();
        std::fs::write(dir.join("gone.txt"), "old line\nsecond\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-q", "-m", "init"]);

        std::fs::write(dir.join("keep.rs"), "fn main() {\n    println!(\"hello\");\n}\n").unwrap();
        std::fs::remove_file(dir.join("gone.txt")).unwrap();
        std::fs::write(dir.join("new.md"), "# New\n\nbody\n").unwrap();

        let set = working_tree_changes(&dir);
        let find = |entries: &[ChangedEntry], rel: &str| {
            entries.iter().find(|e| e.rel == rel).unwrap_or_else(|| panic!("missing {rel}")).clone()
        };
        // Before staging, everything sits in the unstaged column: index -> worktree.
        assert!(set.staged.is_empty());
        assert_eq!(find(&set.unstaged, "keep.rs").status, 'M');
        assert_eq!(find(&set.unstaged, "keep.rs").added, 1);
        assert_eq!(find(&set.unstaged, "keep.rs").deleted, 1);
        assert_eq!(find(&set.unstaged, "gone.txt").status, 'D');
        assert_eq!(find(&set.unstaged, "new.md").status, 'U');
        assert_eq!(find(&set.unstaged, "new.md").added, 3);
        assert_eq!(set.all_diffs.len(), 3);
        assert!(set.staged_diffs.is_empty());
        assert_eq!(set.unstaged_diffs.len(), 3);

        let files_list = list_files(&dir);
        assert!(files_list.contains(&"keep.rs".to_string()));
        assert!(files_list.contains(&"new.md".to_string()));
        assert!(!files_list.contains(&"gone.txt".to_string()));

        // After staging, the same changes move up into the staged column (HEAD -> index).
        run(&["add", "-A"]);
        let set = working_tree_changes(&dir);
        assert!(set.unstaged.is_empty());
        assert_eq!(find(&set.staged, "keep.rs").status, 'M');
        assert_eq!(find(&set.staged, "keep.rs").added, 1);
        assert_eq!(find(&set.staged, "keep.rs").deleted, 1);
        assert_eq!(find(&set.staged, "gone.txt").status, 'D');
        assert_eq!(find(&set.staged, "new.md").status, 'A');
        assert_eq!(find(&set.staged, "new.md").added, 3);
        assert_eq!(set.all_diffs.len(), 3);
        assert_eq!(set.staged_diffs.len(), 3);
        assert!(set.unstaged_diffs.is_empty());

        // Committing clears both columns and the diff.
        run(&["commit", "-q", "-m", "second"]);
        let set = working_tree_changes(&dir);
        assert!(set.staged.is_empty());
        assert!(set.unstaged.is_empty());
        assert!(set.all_diffs.is_empty());
        assert!(set.staged_diffs.is_empty());
        assert!(set.unstaged_diffs.is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stage_unstage_and_commit_flow_keeps_status_in_sync() {
        let dir = temp_repo("ops");
        let run = |args: &[&str]| -> String {
            let out = Command::new("git").arg("-C").arg(&dir).args(args).output().expect("git runs");
            assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
            String::from_utf8_lossy(&out.stdout).into_owned()
        };
        run(&["init", "-q"]);
        run(&["config", "user.email", "t@example.com"]);
        run(&["config", "user.name", "T"]);
        std::fs::write(dir.join("README.md"), "# One\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-q", "-m", "init"]);

        std::fs::write(dir.join("README.md"), "# One\n\nedited\n").unwrap();
        std::fs::write(dir.join("new.txt"), "fresh\n").unwrap();
        let mut app = App::load(dir.clone(), Some("README.md".to_string()));
        assert!(app.is_git);
        assert_eq!(app.branch, "main");
        assert_eq!(app.staged.len(), 0);
        assert_eq!(app.unstaged.len(), 2);

        app.stage_file("README.md");
        assert_eq!(app.staged.len(), 1);
        assert_eq!(app.staged[0].rel, "README.md");
        assert_eq!(app.unstaged.len(), 1);
        assert_eq!(app.unstaged[0].rel, "new.txt");

        app.stage_all();
        assert_eq!(app.staged.len(), 2);
        assert_eq!(app.unstaged.len(), 0);

        app.unstage_file("README.md");
        assert_eq!(app.staged.len(), 1);
        assert_eq!(app.unstaged.len(), 1);
        assert_eq!(app.unstaged[0].rel, "README.md");
        assert_eq!(app.unstaged[0].status, 'M');

        app.unstage_all();
        assert_eq!(app.staged.len(), 0);
        assert_eq!(app.unstaged.len(), 2);

        // Committing needs both staged files and a message.
        app.commit_msg = TextEdit::new("no staged files");
        assert!(!app.commit_staged());
        app.stage_all();
        app.commit_msg = TextEdit::new("   ");
        assert!(!app.commit_staged());
        app.commit_msg = TextEdit::new("feat: stage and commit");
        assert!(app.commit_staged(), "commit succeeds");
        assert_eq!(app.staged.len(), 0);
        assert_eq!(app.unstaged.len(), 0);
        assert_eq!(app.commit_msg.text, "");
        assert_eq!(run(&["log", "-1", "--pretty=%s"]).trim(), "feat: stage and commit");
        assert_eq!(app.change_count(), 0);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn branch_list_and_checkout_switches_branch() {
        let dir = temp_repo("branch");
        let run = |args: &[&str]| -> String {
            let out = Command::new("git").arg("-C").arg(&dir).args(args).output().expect("git runs");
            assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
            String::from_utf8_lossy(&out.stdout).into_owned()
        };
        run(&["init", "-q"]);
        run(&["config", "user.email", "t@example.com"]);
        run(&["config", "user.name", "T"]);
        std::fs::write(dir.join("a.txt"), "main\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-q", "-m", "main"]);
        run(&["checkout", "-q", "-b", "feature"]);
        std::fs::write(dir.join("b.txt"), "feature\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-q", "-m", "feature"]);
        run(&["checkout", "-q", "main"]);

        let mut app = App::load(dir.clone(), Some("a.txt".to_string()));
        assert_eq!(app.branch, "main");
        let names: Vec<_> = app.branches.iter().map(|b| (b.name.clone(), b.current)).collect();
        assert!(names.contains(&("main".to_string(), true)));
        assert!(names.contains(&("feature".to_string(), false)));

        assert!(app.checkout_branch("feature"));
        assert_eq!(app.branch, "feature");
        assert!(app.branches.iter().any(|b| b.name == "feature" && b.current));
        assert!(dir.join("b.txt").exists(), "checked-out branch's files are on disk");
        assert!(dir.join("a.txt").exists(), "inherited file stays across branches");

        assert!(app.checkout_branch("main"));
        assert_eq!(app.branch, "main");
        assert!(dir.join("a.txt").exists());
        assert!(!dir.join("b.txt").exists());

        assert!(!app.checkout_branch("does-not-exist"));
        assert!(app.status.as_ref().is_some_and(|(m, _)| m.contains("Checkout failed")));

        // The branches palette lists branches and runs checkout through the shared row runner.
        let mut tx = Tx::default();
        app.open_branches_palette(&mut tx);
        let rows = palette_rows(&app);
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().any(|r| matches!(r, PaletteRow::Branch { name, .. } if name == "feature")));
        run_palette_row(&mut app, PaletteRow::Branch { name: "feature".to_string(), current: false }, &mut tx);
        assert_eq!(app.branch, "feature");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn poll_reloads_clean_tabs_and_picks_up_new_changes() {
        let dir = temp_repo("poll");
        let run = |args: &[&str]| {
            let out = Command::new("git").arg("-C").arg(&dir).args(args).output().expect("git runs");
            assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        };
        run(&["init", "-q"]);
        run(&["config", "user.email", "t@example.com"]);
        run(&["config", "user.name", "T"]);
        std::fs::write(dir.join("README.md"), "# One\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-q", "-m", "init"]);

        let mut app = App::load(dir.clone(), Some("README.md".to_string()));
        assert_eq!(app.tabs.len(), 1);
        assert_eq!(app.tabs[0].saved, "# One\n");
        assert_eq!(app.change_count(), 0);

        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(dir.join("README.md"), "# Two\n\nEdited outside the editor.\n").unwrap();
        std::fs::write(dir.join("new.txt"), "fresh\n").unwrap();
        let mut tx = Tx::default();
        let changed = poll(&mut app, 2.0, &mut tx);
        assert!(changed);
        assert_eq!(app.tabs[0].saved, "# Two\n\nEdited outside the editor.\n");
        assert!(!app.tabs[0].dirty(), "a clean tab reloads from disk");
        assert!(app.staged.is_empty());
        assert!(app.unstaged.iter().any(|c| c.rel == "README.md" && c.status == 'M'));
        assert!(app.unstaged.iter().any(|c| c.rel == "new.txt" && c.status == 'U'));

        // A dirty tab is never overwritten by the poll.
        app.tabs[0].edit.replace_text("local unsaved edit".to_string());
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(dir.join("README.md"), "# Three\n").unwrap();
        poll(&mut app, 2.0, &mut tx);
        assert_eq!(app.tabs[0].edit.text, "local unsaved edit");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn find_matches_is_smart_case_and_non_overlapping() {
        let text = "Hello hello HELLO\nworld hello";
        assert_eq!(find_matches(text, "hello").len(), 4, "lowercase query ignores case");
        let exact = find_matches(text, "Hello");
        assert_eq!(exact.len(), 1, "uppercase query is case-sensitive");
        assert_eq!(exact[0], (0, 5));
        assert_eq!(find_matches("aaaa", "aa"), vec![(0, 2), (2, 4)]);
        assert!(find_matches("abc", "zz").is_empty());
        assert!(find_matches("abc", "").is_empty());
        assert_eq!(find_matches("café CAFÉ", "café").len(), 2, "unicode case folding");
        let src = "let a = 1;\nlet b = 2;";
        let hit = find_matches(src, "b = 2")[0];
        assert_eq!(&src[hit.0..hit.1], "b = 2");
    }

    #[test]
    fn normalize_rel_rejects_unsafe_paths() {
        assert_eq!(normalize_rel("docs/new.md", false).unwrap(), "docs/new.md");
        assert_eq!(normalize_rel("./a//b/c.txt", false).unwrap(), "a/b/c.txt");
        assert_eq!(normalize_rel("assets/img/", true).unwrap(), "assets/img");
        assert!(normalize_rel("notes.md/", false).is_err());
        assert!(normalize_rel("/etc/passwd", false).is_err());
        assert!(normalize_rel("C:\\temp\\x", false).is_err());
        assert!(normalize_rel("../escape", false).is_err());
        assert!(normalize_rel("a/../b", false).is_err());
        assert!(normalize_rel(".git/config", false).is_err());
        assert!(normalize_rel("sub/.git", true).is_err());
        assert!(normalize_rel("   ", false).is_err());
    }

    #[test]
    fn create_rename_and_delete_files_and_folders() {
        let dir = temp_repo("fileops");
        std::fs::write(dir.join("README.md"), "# Ops\n").unwrap();
        let mut app = App::load(dir.clone(), Some("README.md".to_string()));
        let mut tx = Tx::default();

        // Keyboard bindings: ⌘N new file, ⌘⇧N new folder, F2 rename, ⌘⌫ delete.
        assert!(on_key(&mut app, &KeyEvent { key: Key::Command('n'), mods: Mods::CMD }, &mut tx));
        assert!(matches!(app.prompt.as_ref().map(|p| &p.kind), Some(PromptKind::NewFile)));
        app.cancel_prompt(&mut tx);
        assert!(on_key(
            &mut app,
            &KeyEvent { key: Key::Command('n'), mods: Mods { shift: true, ..Mods::CMD } },
            &mut tx
        ));
        assert!(matches!(app.prompt.as_ref().map(|p| &p.kind), Some(PromptKind::NewFolder)));
        app.cancel_prompt(&mut tx);
        assert!(on_key(&mut app, &KeyEvent { key: Key::Function(2), mods: Mods::default() }, &mut tx));
        assert!(matches!(app.prompt.as_ref().map(|p| &p.kind), Some(PromptKind::Rename { .. })));
        app.cancel_prompt(&mut tx);
        assert!(on_key(&mut app, &KeyEvent { key: Key::Backspace, mods: Mods::CMD }, &mut tx));
        assert!(matches!(app.prompt.as_ref().map(|p| &p.kind), Some(PromptKind::Delete { .. })));
        app.cancel_prompt(&mut tx);

        // New file (with a missing parent folder) opens in a tab.
        app.open_new_file_prompt(None, &mut tx);
        assert!(matches!(app.prompt.as_ref().map(|p| &p.kind), Some(PromptKind::NewFile)));
        app.prompt.as_mut().unwrap().input.replace_text("docs/note.md");
        app.submit_prompt(&mut tx);
        assert!(dir.join("docs/note.md").is_file());
        assert!(app.prompt.is_none());
        assert_eq!(app.tabs.last().unwrap().rel, "docs/note.md");
        assert_eq!(app.tabs.last().unwrap().edit.text, "");
        assert!(app.files.contains(&"docs/note.md".to_string()));

        // Invalid or existing paths keep the prompt open with an error.
        app.open_new_file_prompt(None, &mut tx);
        app.prompt.as_mut().unwrap().input.replace_text("../evil.txt");
        app.submit_prompt(&mut tx);
        assert!(app.prompt.as_ref().is_some_and(|p| p.error.is_some()));
        assert!(!dir.parent().unwrap().join("evil.txt").exists());
        app.prompt.as_mut().unwrap().input.replace_text("README.md");
        app.submit_prompt(&mut tx);
        assert!(app.prompt.as_ref().is_some_and(|p| p.error.as_deref().unwrap_or("").contains("exists")));
        app.cancel_prompt(&mut tx);
        assert!(app.prompt.is_none());

        // New folder.
        app.open_new_folder_prompt(None, &mut tx);
        app.prompt.as_mut().unwrap().input.replace_text("assets/img");
        app.submit_prompt(&mut tx);
        assert!(dir.join("assets/img").is_dir());
        assert!(app.prompt.is_none());

        // Save content, then rename the file: disk + open tab follow.
        app.tabs.last_mut().unwrap().edit.replace_text("hello ops\n".to_string());
        assert!(app.save_active());
        app.open_rename_prompt("docs/note.md".to_string(), &mut tx);
        assert_eq!(app.prompt.as_ref().unwrap().input.text, "docs/note.md");
        app.prompt.as_mut().unwrap().input.replace_text("docs/renamed.md");
        app.submit_prompt(&mut tx);
        assert!(!dir.join("docs/note.md").exists());
        assert_eq!(std::fs::read_to_string(dir.join("docs/renamed.md")).unwrap(), "hello ops\n");
        assert!(app.tabs.iter().any(|t| t.rel == "docs/renamed.md"));
        assert!(!app.tabs.iter().any(|t| t.rel == "docs/note.md"));

        // Rename a folder: nested files and their tabs move too.
        std::fs::create_dir_all(dir.join("src/sub")).unwrap();
        std::fs::write(dir.join("src/sub/a.txt"), "nested\n").unwrap();
        app.refresh_files();
        app.open_file("src/sub/a.txt");
        app.open_rename_prompt("src".to_string(), &mut tx);
        app.prompt.as_mut().unwrap().input.replace_text("lib");
        app.submit_prompt(&mut tx);
        assert!(!dir.join("src").exists());
        assert_eq!(std::fs::read_to_string(dir.join("lib/sub/a.txt")).unwrap(), "nested\n");
        assert!(app.tabs.iter().any(|t| t.rel == "lib/sub/a.txt"));

        // Delete a file: removed from disk, its tab closes.
        app.open_delete_prompt("docs/renamed.md".to_string(), &mut tx);
        assert!(matches!(app.prompt.as_ref().map(|p| &p.kind), Some(PromptKind::Delete { .. })));
        app.submit_prompt(&mut tx);
        assert!(!dir.join("docs/renamed.md").exists());
        assert!(!app.tabs.iter().any(|t| t.rel == "docs/renamed.md"));

        // Delete a folder recursively: nested tab closes as well.
        app.open_delete_prompt("lib".to_string(), &mut tx);
        app.submit_prompt(&mut tx);
        assert!(!dir.join("lib").exists());
        assert!(!app.tabs.iter().any(|t| t.rel == "lib/sub/a.txt"));
        assert_eq!(app.tabs.len(), 1);
        assert_eq!(app.tabs[0].rel, "README.md");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn workspace_search_finds_hits_and_opens_them_at_the_match() {
        let dir = temp_repo("search");
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("src/main.rs"), "hello world\nfn main() {}\nhello again\n").unwrap();
        std::fs::write(dir.join("notes.md"), "Hello there\n").unwrap();
        std::fs::write(dir.join("blob.bin"), [0xffu8, 0xfe, 0x00, 0x68]).unwrap();
        let mut app = App::load(dir.clone(), None);
        app.search_query = TextEdit::new("hello");
        app.run_search();
        assert!(app.search_ran);
        assert_eq!(app.search_files, 2);
        assert_eq!(app.search_hits.len(), 3);
        let main_hits: Vec<_> = app.search_hits.iter().filter(|h| h.rel == "src/main.rs").collect();
        assert_eq!(main_hits.len(), 2);
        assert_eq!((main_hits[0].line, main_hits[1].line), (1, 3));
        assert_eq!(main_hits[0].preview, "hello world");
        let idx = app.search_hits.iter().position(|h| h.rel == "src/main.rs" && h.line == 3).unwrap();
        let hit = app.search_hits[idx].clone();
        let mut tx = Tx::default();
        app.open_search_hit(idx, &mut tx);
        assert_eq!(app.tabs[app.active].rel, "src/main.rs");
        assert_eq!(app.tabs[app.active].edit.range(), (hit.start, hit.end));
        assert_eq!(&app.tabs[app.active].edit.text[hit.start..hit.end], "hello");

        app.search_query = TextEdit::new("Hello");
        app.run_search();
        assert_eq!(app.search_hits.len(), 1, "smart-case: uppercase query is exact");
        assert_eq!(app.search_hits[0].rel, "notes.md");

        app.search_query = TextEdit::new("");
        app.run_search();
        assert!(!app.search_ran);
        assert!(app.search_hits.is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn clicking_a_change_selects_its_own_staged_or_unstaged_diff() {
        let dir = temp_repo("difffilter");
        let run = |args: &[&str]| {
            let out = Command::new("git").arg("-C").arg(&dir).args(args).output().expect("git runs");
            assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        };
        run(&["init", "-q"]);
        run(&["config", "user.email", "t@example.com"]);
        run(&["config", "user.name", "T"]);
        std::fs::write(dir.join("README.md"), "one\ntwo\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-q", "-m", "init"]);

        std::fs::write(dir.join("README.md"), "one\ntwo staged\n").unwrap();
        let mut app = App::load(dir.clone(), Some("README.md".to_string()));
        app.stage_file("README.md");
        // Stage a change, then edit the file again so staged and unstaged diffs differ.
        std::fs::write(dir.join("README.md"), "one\ntwo staged\ntwo working\n").unwrap();
        std::fs::write(dir.join("new.txt"), "fresh\n").unwrap();
        app.rebuild_changes();
        assert_eq!(app.staged.len(), 1);
        assert_eq!(app.unstaged.len(), 2);
        assert_eq!(app.diff.files().len(), 2, "full view has every changed file");

        app.open_change("README.md", true);
        assert_eq!(app.diff.files().len(), 1);
        assert_eq!(app.diff.files()[0].path(), "README.md");
        assert_eq!(app.diff.files()[0].additions(), 1, "staged diff is index vs HEAD only");
        assert_eq!(app.diff.files()[0].deletions(), 1);

        app.open_change("README.md", false);
        assert_eq!(app.diff.files().len(), 1);
        assert_eq!(app.diff.files()[0].additions(), 1, "unstaged diff is worktree vs index only");
        assert_eq!(app.diff.files()[0].deletions(), 0);

        app.open_change("new.txt", false);
        assert_eq!(app.diff.files().len(), 1);
        assert_eq!(app.diff.files()[0].path(), "new.txt");

        app.show_changes_view();
        assert!(app.change_filter.is_none());
        assert_eq!(app.diff.files().len(), 2);
        assert_eq!(app.show_changes, true);

        // Unstaging removes the staged filter target: the view falls back to all changes.
        app.open_change("README.md", true);
        app.unstage_file("README.md");
        assert!(app.change_filter.is_none(), "filter clears when the selected change is gone");
        assert_eq!(app.diff.files().len(), 2);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
