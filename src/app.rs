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
    /// `M` modified, `A` added/untracked, `D` deleted, `R` renamed, `?` other.
    pub status: char,
    pub added: usize,
    pub deleted: usize,
    pub binary: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaletteKind {
    Files,
    Commands,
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
}

pub struct CommandSpec {
    pub id: &'static str,
    pub label: &'static str,
    pub shortcut: &'static str,
}

pub const COMMANDS: &[CommandSpec] = &[
    CommandSpec { id: "open-file", label: "Open file…", shortcut: "⌘P" },
    CommandSpec { id: "save", label: "Save file", shortcut: "⌘S" },
    CommandSpec { id: "close-tab", label: "Close tab", shortcut: "⌘W" },
    CommandSpec { id: "toggle-sidebar", label: "Toggle sidebar", shortcut: "⌘B" },
    CommandSpec { id: "changes", label: "Show working-tree changes", shortcut: "⌘⇧G" },
    CommandSpec { id: "view-source", label: "View: Source", shortcut: "" },
    CommandSpec { id: "view-split", label: "View: Split", shortcut: "" },
    CommandSpec { id: "view-preview", label: "View: Preview / diagram", shortcut: "" },
    CommandSpec { id: "reload", label: "Reload workspace and open files", shortcut: "⌘R" },
    CommandSpec { id: "reload-file", label: "Reload current file from disk", shortcut: "" },
];

pub struct App {
    pub root: PathBuf,
    pub project_name: String,
    pub branch: String,
    pub files: Vec<String>,
    pub tree: FileModel,
    pub filter: TextEdit,
    pub sidebar_open: bool,
    pub tabs: Vec<Tab>,
    pub active: usize,
    pub show_changes: bool,
    pub diff: DiffState,
    pub diff_mode: DiffMode,
    pub changed: Vec<ChangedEntry>,
    pub palette: Option<Palette>,
    pub dark_override: Option<bool>,
    pub status: Option<(String, Instant)>,
    pub demo: bool,
    pub git_sig: String,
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
            files,
            tree,
            filter: TextEdit::new(""),
            sidebar_open: true,
            tabs: Vec::new(),
            active: 0,
            show_changes: false,
            diff: DiffState::new(Vec::new()),
            diff_mode: DiffMode::Unified,
            changed: Vec::new(),
            palette: None,
            dark_override: None,
            status: None,
            demo: false,
            git_sig: String::new(),
            poll_acc: 0.0,
        }
    }

    /// Loads a real workspace directory.
    pub fn load(root: PathBuf, open_rel: Option<String>) -> App {
        let root = std::fs::canonicalize(&root).unwrap_or(root);
        let files = list_files(&root);
        let tree = build_tree(&files);
        let mut app = App::skeleton(root.clone(), files, tree);
        app.branch = git(&root, &["rev-parse", "--abbrev-ref", "HEAD"])
            .map(|s| s.trim().trim_end_matches('\n').to_string())
            .unwrap_or_default();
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
        self.branch = git(&self.root, &["rev-parse", "--abbrev-ref", "HEAD"])
            .map(|s| s.trim().trim_end_matches('\n').to_string())
            .unwrap_or_default();
    }

    /// Re-scans the tree, git changes, and reloads clean tabs whose files changed on disk.
    pub fn refresh_all(&mut self) {
        self.refresh_files();
        self.rebuild_changes();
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
            self.palette = None;
            if !self.demo {
                self.refresh_changes_if_stale();
            }
        }
    }

    pub fn show_changes_view(&mut self) {
        self.show_changes = true;
        self.palette = None;
        if !self.demo {
            self.rebuild_changes();
        }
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

    // ---- git working-tree changes ----

    fn git_sig_update(&mut self) -> bool {
        let sig = status_sig(&self.root);
        if sig == self.git_sig {
            return false;
        }
        self.git_sig = sig;
        self.rebuild_changes_inner();
        true
    }

    fn refresh_changes_if_stale(&mut self) {
        self.git_sig_update();
    }

    pub fn rebuild_changes(&mut self) {
        self.git_sig = status_sig(&self.root);
        self.rebuild_changes_inner();
    }

    fn rebuild_changes_inner(&mut self) {
        let (entries, files) = working_tree_changes(&self.root);
        self.changed = entries;
        self.diff = DiffState::new(files);
        self.diff.set_mode(self.diff_mode);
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
        self.show_changes_keep();
        tx.focus_when_shown("palette-input", true);
    }

    fn show_changes_keep(&mut self) {
        // Opening a palette over the diff keeps the diff underneath; nothing to change.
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

fn parse_status(out: &str) -> Vec<(char, String)> {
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
        if matches!(x, 'R' | 'C') || matches!(y, 'R' | 'C') {
            // With -z the original path follows as its own NUL-terminated field.
            let _ = it.next();
        }
        let status = if x == '?' {
            'A'
        } else if x == 'A' {
            'A'
        } else if x == 'D' || y == 'D' {
            'D'
        } else if x == 'R' || y == 'R' {
            'R'
        } else if x == 'M' || y == 'M' || x == 'T' || y == 'T' {
            'M'
        } else {
            '?'
        };
        if !rel.is_empty() {
            entries.push((status, rel));
        }
    }
    entries
}

/// Returns the working-tree change list and the matching read-only diffs against `HEAD`.
pub fn working_tree_changes(root: &Path) -> (Vec<ChangedEntry>, Vec<FileDiff>) {
    let Some(status_out) = git(root, &["status", "--porcelain=v1", "-z", "--untracked-files=all"]) else {
        return (Vec::new(), Vec::new());
    };
    let mut entries = Vec::new();
    let mut files = Vec::new();
    for (status, rel) in parse_status(&status_out) {
        let abs = root.join(&rel);
        let new_bytes = std::fs::read(&abs).ok();
        let new_text = new_bytes.as_ref().and_then(|b| String::from_utf8(b.clone()).ok());
        let binary = new_bytes.is_some() && new_text.is_none();
        let old_bytes = git_bytes(root, &["show", &format!("HEAD:{rel}")]);
        let old_text = old_bytes.as_ref().and_then(|b| String::from_utf8(b.clone()).ok());
        let mut added = 0;
        let mut deleted = 0;
        if !binary {
            if let Some(new_text) = &new_text {
                // Untracked and added files have no HEAD copy.
                let old = match status {
                    'A' => None,
                    _ => old_text.as_deref(),
                };
                let old_path = old.map(|_| rel.clone());
                let diff = FileDiff::between(old_path, Some(rel.clone()), old.unwrap_or(""), new_text);
                added = diff.additions();
                deleted = diff.deletions();
                files.push(diff);
            } else if status == 'D' {
                if let Some(old_text) = &old_text {
                    let diff = FileDiff::between(Some(rel.clone()), None, old_text, "");
                    added = diff.additions();
                    deleted = diff.deletions();
                    files.push(diff);
                }
            }
        }
        entries.push(ChangedEntry { rel, status, added, deleted, binary });
    }
    (entries, files)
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
        assert_eq!(
            got,
            vec![
                ('M', "src/app.rs".to_string()),
                ('A', "docs/new.md".to_string()),
                ('R', "src/new.rs".to_string()),
                ('A', "added.txt".to_string()),
                ('D', "gone.txt".to_string()),
            ]
        );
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

        let (entries, files) = working_tree_changes(&dir);
        let find = |rel: &str| entries.iter().find(|e| e.rel == rel).unwrap_or_else(|| panic!("missing {rel}"));
        assert_eq!(find("keep.rs").status, 'M');
        assert_eq!(find("keep.rs").added, 1);
        assert_eq!(find("keep.rs").deleted, 1);
        assert_eq!(find("gone.txt").status, 'D');
        assert_eq!(find("new.md").status, 'A');
        assert_eq!(find("new.md").added, 3);
        assert_eq!(files.len(), 3);

        let files_list = list_files(&dir);
        assert!(files_list.contains(&"keep.rs".to_string()));
        assert!(files_list.contains(&"new.md".to_string()));
        assert!(!files_list.contains(&"gone.txt".to_string()));

        // Saving a file updates the diff view: clean tree after commit.
        run(&["add", "-A"]);
        run(&["commit", "-q", "-m", "second"]);
        let (entries, files) = working_tree_changes(&dir);
        assert!(entries.is_empty());
        assert!(files.is_empty());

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
        assert!(app.changed.is_empty());

        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(dir.join("README.md"), "# Two\n\nEdited outside the editor.\n").unwrap();
        std::fs::write(dir.join("new.txt"), "fresh\n").unwrap();
        let mut tx = Tx::default();
        let changed = poll(&mut app, 2.0, &mut tx);
        assert!(changed);
        assert_eq!(app.tabs[0].saved, "# Two\n\nEdited outside the editor.\n");
        assert!(!app.tabs[0].dirty(), "a clean tab reloads from disk");
        assert!(app.changed.iter().any(|c| c.rel == "README.md"));
        assert!(app.changed.iter().any(|c| c.rel == "new.txt"));

        // A dirty tab is never overwritten by the poll.
        app.tabs[0].edit.replace_text("local unsaved edit".to_string());
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(dir.join("README.md"), "# Three\n").unwrap();
        poll(&mut app, 2.0, &mut tx);
        assert_eq!(app.tabs[0].edit.text, "local unsaved edit");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
