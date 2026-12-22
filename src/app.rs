//! Application state and the pure, testable half of Tinta: workspace scanning, git working-tree
//! diffs built from text pairs, tab management, fuzzy file ranking and the command palette.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Instant, SystemTime};

use rune::{Key, KeyEvent, TextEdit, Tx};
use rune_kit::diff::{DiffMode, DiffState, FileDiff};
use rune_kit::{FileNode, FileTree, TreeModel};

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
    Changes,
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

pub const COMMANDS: &[CommandSpec] = &[
    CommandSpec { id: "open-file", label: "Open file…", shortcut: "⌘P" },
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
    pub sidebar_tab: SidebarTab,
    pub tabs: Vec<Tab>,
    pub active: usize,
    pub show_changes: bool,
    pub diff: DiffState,
    pub diff_mode: DiffMode,
    pub staged: Vec<ChangedEntry>,
    pub unstaged: Vec<ChangedEntry>,
    pub commit_msg: TextEdit,
    pub font_size: f32,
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
            sidebar_tab: SidebarTab::Files,
            tabs: Vec::new(),
            active: 0,
            show_changes: false,
            diff: DiffState::new(Vec::new()),
            diff_mode: DiffMode::Unified,
            staged: Vec::new(),
            unstaged: Vec::new(),
            commit_msg: TextEdit::new(""),
            font_size: FONT_DEFAULT,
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

    pub fn open_file(&mut self, rel: &str) {
        if let Some(i) = self.tabs.iter().position(|t| t.rel == rel) {
            self.active = i;
            self.show_changes = false;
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
        });
        self.active = self.tabs.len() - 1;
        self.show_changes = false;
        self.status = None;
        self.tree.select(rel);
    }

    pub fn close_tab(&mut self, idx: usize) {
        if idx >= self.tabs.len() {
            return;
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
            if !self.demo {
                self.refresh_changes_if_stale();
            }
        }
    }

    pub fn show_changes_view(&mut self) {
        self.show_changes = true;
        self.sidebar_open = true;
        self.sidebar_tab = SidebarTab::Changes;
        self.palette = None;
        if !self.demo {
            self.rebuild_changes();
        }
    }

    /// Opens the working-tree diff (from a Source Control row click).
    pub fn open_change(&mut self, _rel: &str) {
        self.show_changes = true;
        self.palette = None;
    }

    pub fn set_sidebar_tab(&mut self, tab: SidebarTab) {
        self.sidebar_tab = tab;
        if tab == SidebarTab::Changes && self.is_git {
            self.git_sig_update();
        }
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
        self.diff = DiffState::new(set.diffs);
        self.diff.set_mode(self.diff_mode);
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
    pub diffs: Vec<FileDiff>,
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
            set.diffs.push(d);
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
            let (entry, _) = build_entry(&e.rel, status, head, index);
            set.staged.push(entry);
        }
        // Unstaged side: Y column (or untracked), index -> worktree.
        if e.x == '?' && e.y == '?' {
            let (entry, _) = build_entry(&e.rel, 'U', &FileText::Missing, work);
            set.unstaged.push(entry);
        } else if e.y != ' ' && e.y != '!' {
            let status = match e.y {
                'D' => 'D',
                _ => 'M',
            };
            let (entry, _) = build_entry(&e.rel, status, index, work);
            set.unstaged.push(entry);
        }
    }
    set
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
    if let Key::Command(c) = &ev.key {
        if let Some(d) = c.to_digit(10) {
            if d >= 1 && !ev.mods.shift {
                let idx = (d as usize) - 1;
                if idx < s.tabs.len() {
                    s.active = idx;
                    s.show_changes = false;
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
        assert_eq!(set.diffs.len(), 3);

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
        assert_eq!(set.diffs.len(), 3);

        // Committing clears both columns and the diff.
        run(&["commit", "-q", "-m", "second"]);
        let set = working_tree_changes(&dir);
        assert!(set.staged.is_empty());
        assert!(set.unstaged.is_empty());
        assert!(set.diffs.is_empty());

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
}
