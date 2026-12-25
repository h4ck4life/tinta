//! Application state and the pure, testable half of Tinta: workspace scanning, git working-tree
//! diffs built from text pairs, tab management, fuzzy file ranking and the command palette.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Instant, SystemTime};

use regex::{Regex, RegexBuilder};
use rune::{Key, KeyEvent, Live, PointerPress, ScrollPos, ScrollSource, TextEdit, Tx, WakeKey, Waker, WindowPlacement};
use rune_kit::code_editor::{toggle_fold as toggle_fold_range, FoldRange};
use rune_kit::diff::{DiffMode, DiffState, FileDiff, LineKind, LineRef, Side};
use rune_kit::{CodeLayoutHandle, FileNode, FileTree, SourceAnchor, TreeModel};

use crate::lsp::{self, LspManager};
use crate::settings::{Settings, TabLayout};

pub type FileModel = TreeModel<FileNode<()>>;

const MAX_FILES: usize = 20_000;
const MAX_FOLDERS: usize = 10_000;
const WS_MAX_FILES: usize = 2000;
const WS_MAX_BYTES: usize = 128 * 1024;
const WS_PER_FILE: usize = 300;
const WS_MAX_HITS: usize = 5000;
const STATUS_TTL_SECS: f32 = 5.0;
const SEARCH_DEBOUNCE: f64 = 0.09;
const SEARCH_PROGRESS_EVERY: usize = 8;
pub const SEARCH_MAX_FILES: usize = 3000;
pub const SEARCH_MAX_HITS: usize = 200;
pub const SEARCH_MAX_FILES_LIMIT: usize = 50_000;
pub const SEARCH_MAX_HITS_LIMIT: usize = 5_000;
const SEARCH_MAX_FILE_BYTES: u64 = 512 * 1024;
const MAX_OPEN_BYTES: u64 = 8 * 1024 * 1024;

enum TextReadError {
    TooLarge(f64),
    NotUtf8,
    Io(String),
}

fn read_text_bounded(path: &Path) -> Result<String, TextReadError> {
    let meta = std::fs::metadata(path).map_err(|e| TextReadError::Io(e.to_string()))?;
    if meta.len() > MAX_OPEN_BYTES {
        return Err(TextReadError::TooLarge(meta.len() as f64 / (1024.0 * 1024.0)));
    }
    let bytes = std::fs::read(path).map_err(|e| TextReadError::Io(e.to_string()))?;
    String::from_utf8(bytes).map_err(|_| TextReadError::NotUtf8)
}

/// Rejects workspace-relative paths that traverse or end at an existing symlink, so file and
/// folder creation never follows a workspace link outside the root.
fn ensure_no_symlink_path(root: &Path, rel: &str) -> Result<(), String> {
    let parts: Vec<&str> = rel.split('/').collect();
    let mut cur = root.to_path_buf();
    for (i, part) in parts.iter().enumerate() {
        cur.push(part);
        match std::fs::symlink_metadata(&cur) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(format!(
                        "{rel} uses a symbolic link; choose a path inside the workspace"
                    ));
                }
                if i + 1 < parts.len() && !meta.is_dir() {
                    return Err(format!("Cannot create {rel}: {part} is not a directory"));
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => break,
            Err(e) => return Err(format!("Could not check {rel}: {e}")),
        }
    }
    Ok(())
}

/// Inclusive byte span of the word (identifier-like run) under `byte`, used as a stable hover
/// range when a language server omits `Hover.range`.
fn hover_word_bounds(text: &str, byte: usize) -> (usize, usize) {
    let mut anchor = byte.min(text.len());
    while anchor > 0 && !text.is_char_boundary(anchor) {
        anchor -= 1;
    }
    let is_word = |c: char| c.is_alphanumeric() || c == '_';
    let Some(first) = text[anchor..].chars().next() else {
        return (anchor, anchor);
    };
    if !is_word(first) {
        return (anchor, anchor);
    }
    let mut start = anchor;
    for (i, c) in text[..anchor].char_indices().rev() {
        if is_word(c) {
            start = i;
        } else {
            break;
        }
    }
    let mut end = anchor;
    for (i, c) in text[anchor..].char_indices() {
        if is_word(c) {
            end = anchor + i + c.len_utf8() - 1;
        } else {
            break;
        }
    }
    (start, end)
}

fn text_read_message(rel: &str, err: &TextReadError) -> String {
    match err {
        TextReadError::TooLarge(mb) => {
            format!("{rel} is too large to open ({mb:.1} MB; limit 8 MB)")
        }
        TextReadError::NotUtf8 => format!("{rel} is not UTF-8 text"),
        TextReadError::Io(e) => format!("Could not open {rel}: {e}"),
    }
}
const SEARCH_WAKE: WakeKey = WakeKey::new(1);
const AUTO_SAVE_DELAY: f64 = 1.0;
const AUTO_SAVE_WAKE: WakeKey = WakeKey::new(2);
const HOVER_DEBOUNCE: f64 = 0.22;
const HOVER_HIDE_DELAY: f64 = 0.25;
const HOVER_WAKE: WakeKey = WakeKey::new(3);
const COMPLETION_WAKE: WakeKey = WakeKey::new(4);
const COMPLETION_DELAY: f64 = 0.14;

#[derive(Clone, Debug)]
struct SearchOutcome {
    hits: Vec<SearchHit>,
    files: usize,
    truncated: bool,
    error: Option<String>,
}

#[derive(Clone, Copy, Debug, Default)]
struct SearchProgress {
    scanned: usize,
    total: usize,
    files: usize,
    truncated: bool,
}

enum SearchMessage {
    Progress {
        generation: u64,
        scanned: usize,
        total: usize,
        files: usize,
        new_hits: Vec<SearchHit>,
        truncated: bool,
    },
    Done {
        generation: u64,
        outcome: SearchOutcome,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceSymbolHit {
    pub rel: String,
    pub symbol: DocumentSymbol,
}

struct WorkspaceSymbolOutcome {
    hits: Vec<WorkspaceSymbolHit>,
    truncated: bool,
    error: Option<String>,
}

/// Local Markdown image handles backed by Rune's async `ImageCache`.
/// Images are restricted to files inside the workspace and decoded off the UI thread.
pub struct ImageStore {
    cache: rune::ImageCache,
    images: RefCell<HashMap<PathBuf, rune::Image>>,
    states: RefCell<HashMap<PathBuf, bool>>,
}

impl ImageStore {
    pub fn new(waker: Waker) -> ImageStore {
        ImageStore {
            cache: rune::ImageCache::new(waker),
            images: RefCell::new(HashMap::new()),
            states: RefCell::new(HashMap::new()),
        }
    }

    pub(crate) fn resolve(&self, root: &Path, doc_rel: &str, src: &str) -> Option<rune::Image> {
        let src = src.trim();
        let src = src.strip_prefix("file://").unwrap_or(src);
        if src.is_empty() || src.starts_with("//") || src.contains("://") || src.starts_with("data:") {
            return None;
        }
        let decoded = percent_decode(src);
        let doc_dir = match doc_rel.rsplit_once('/') {
            Some((dir, _)) => root.join(dir),
            None => root.to_path_buf(),
        };
        let candidate = doc_dir.join(&decoded);
        let canon = std::fs::canonicalize(&candidate).ok()?;
        let root_canon = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
        if !canon.starts_with(&root_canon) || !canon.is_file() {
            return None;
        }
        if let Some(img) = self.images.borrow().get(&canon) {
            return Some(img.clone());
        }
        let img = self.cache.file_scaled(&canon, 720.0, 2.0);
        self.images.borrow_mut().insert(canon, img.clone());
        Some(img)
    }

    /// True once when a decoded image becomes ready (or fails).
    pub fn changed(&self) -> bool {
        let mut changed = false;
        let mut states = self.states.borrow_mut();
        for (path, img) in self.images.borrow().iter() {
            let state = img.is_ready() || img.error().is_some();
            if states.insert(path.clone(), state) != Some(state) {
                changed = true;
            }
        }
        changed
    }

    #[allow(dead_code)] // used by headless integration tests
    pub fn ready_count(&self) -> usize {
        self.images.borrow().values().filter(|img| img.is_ready()).count()
    }
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).ok();
            if let Some(v) = hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GroupId {
    Left,
    Right,
}

impl GroupId {
    pub fn index(self) -> usize {
        match self {
            GroupId::Left => 0,
            GroupId::Right => 1,
        }
    }
    pub fn suffix(self) -> &'static str {
        match self {
            GroupId::Left => "",
            GroupId::Right => "-1",
        }
    }
    pub fn editor_key(self) -> &'static str {
        match self {
            GroupId::Left => "editor",
            GroupId::Right => "editor-1",
        }
    }
    /// Key path to this group's CodeEditor vertical viewport. The editor root key
    /// (`editor` / `editor-1`) uniquely identifies the group; the inner keys come from
    /// CodeEditor's scroll wrapper (`scroll-scroll-area/scroll`). Key paths match contiguous
    /// keyed ancestors, so the full chain is required to disambiguate split editors.
    pub fn scroll_key(self) -> &'static str {
        match self {
            GroupId::Left => "editor/scroll-scroll-area/scroll",
            GroupId::Right => "editor-1/scroll-scroll-area/scroll",
        }
    }
    pub fn md_scroll_key(self) -> &'static str {
        match self {
            GroupId::Left => "md-scroll",
            GroupId::Right => "md-scroll-1",
        }
    }
    pub fn md_preview_key(self) -> &'static str {
        match self {
            GroupId::Left => "md-preview",
            GroupId::Right => "md-preview-1",
        }
    }
}

#[derive(Default)]
pub struct EditorGroup {
    pub tabs: Vec<Tab>,
    pub active: usize,
}

#[derive(Default)]
struct ScrollSyncState {
    preview_scroll_max: f32,
    preview_scroll_y: f32,
    preview_max_known: bool,
    preview_blocks: Vec<(usize, f32, f32)>,
    preview_line_keys: Vec<(usize, String)>,
    preview_line_blocks: Vec<(usize, Vec<(f32, f32)>)>,
    preview_anchors_rel: String,
    last_sync_editor_line: Option<usize>,
    sync_guard_line: Option<usize>,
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
    /// The file changed on disk while this tab had unsaved edits.
    pub disk_conflict: bool,
    /// Layout snapshot handle shared with the CodeEditor, used to scroll the editor to a find hit.
    pub layout: CodeLayoutHandle,
    /// Top source line last observed/restored for this tab (per-tab scroll position).
    pub scroll_line: Option<usize>,
    /// Line waiting to be applied once this tab becomes active and has a layout snapshot.
    pub pending_scroll: Option<usize>,
    /// Preview scroll offset last observed for this tab (used in preview-only mode).
    pub preview_scroll_y: Option<f32>,
    /// Whether a preview-only tab still needs its saved preview offset restored.
    pub pending_preview_restore: bool,
}

impl Tab {
    pub fn dirty(&self) -> bool {
        self.edit.text != self.saved
    }
}

#[derive(Clone, Debug)]
pub struct ChangedEntry {
    pub rel: String,
    /// `M` modified, `A` added, `D` deleted, `R` renamed, `C` copied, `U` untracked,
    /// `!` unresolved merge conflict.
    pub status: char,
    pub added: usize,
    pub deleted: usize,
    pub binary: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConflictChoice {
    Ours,
    Theirs,
    Both,
}

impl ConflictChoice {
    pub fn label(self) -> &'static str {
        match self {
            ConflictChoice::Ours => "ours",
            ConflictChoice::Theirs => "theirs",
            ConflictChoice::Both => "both",
        }
    }
}

/// One parsed conflict marker block; contents include their original line endings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConflictBlock {
    pub ours_label: String,
    pub base_label: Option<String>,
    pub theirs_label: String,
    pub ours: String,
    pub base: Option<String>,
    pub theirs: String,
}

#[derive(Clone, Debug)]
pub struct BranchInfo {
    pub name: String,
    pub current: bool,
    /// True for remote-tracking branches (`origin/feature`).
    pub remote: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PullMode {
    FfOnly,
    Merge,
    Rebase,
}

impl PullMode {
    pub const ALL: [PullMode; 3] = [PullMode::FfOnly, PullMode::Merge, PullMode::Rebase];

    pub fn key(self) -> &'static str {
        match self {
            PullMode::FfOnly => "ff-only",
            PullMode::Merge => "merge",
            PullMode::Rebase => "rebase",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            PullMode::FfOnly => "fast-forward only",
            PullMode::Merge => "merge",
            PullMode::Rebase => "rebase",
        }
    }

    pub fn from_key(s: &str) -> Option<PullMode> {
        match s.trim().to_ascii_lowercase().as_str() {
            "ff-only" | "ff" | "fast-forward" => Some(PullMode::FfOnly),
            "merge" => Some(PullMode::Merge),
            "rebase" => Some(PullMode::Rebase),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GitOperation {
    None,
    Merge,
    Rebase,
    CherryPick,
    Revert,
}

impl GitOperation {
    pub fn in_progress(self) -> bool {
        !matches!(self, GitOperation::None)
    }

    pub fn label(self) -> &'static str {
        match self {
            GitOperation::None => "operation",
            GitOperation::Merge => "merge",
            GitOperation::Rebase => "rebase",
            GitOperation::CherryPick => "cherry-pick",
            GitOperation::Revert => "revert",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            GitOperation::None => "No Git operation",
            GitOperation::Merge => "Merge in progress",
            GitOperation::Rebase => "Rebase in progress",
            GitOperation::CherryPick => "Cherry-pick in progress",
            GitOperation::Revert => "Revert in progress",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SidebarTab {
    Files,
    Search,
    Changes,
    Problems,
}

#[derive(Clone, Debug)]
pub enum DiscardRequest {
    UnstagedFile { rel: String },
    StagedFile { rel: String },
    UntrackedFile { rel: String },
    Hunk { rel: String, hunks: Vec<usize> },
    Lines { rel: String, lines: Vec<HunkLineRef> },
    All,
}

/// A changed line inside a working-tree diff: `hunk` indexes `FileDiff::hunks`, `line` indexes
/// `Hunk::lines`. Paired removed/added lines are staged/unstaged together for replacements.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct HunkLineRef {
    pub hunk: usize,
    pub line: usize,
}

#[derive(Clone, Debug)]
pub struct CommitInfo {
    pub hash: String,
    pub short: String,
    pub author: String,
    pub date: String,
    pub refs: String,
    pub subject: String,
    /// Parent commit hashes, newest-first (two entries for merge commits).
    pub parents: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GitPaneTab {
    History,
    Blame,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlameLine {
    /// 1-based line number in the file.
    pub line: usize,
    pub hash: String,
    pub short: String,
    pub author: String,
    pub date: String,
    pub summary: String,
    pub code: String,
}

#[derive(Clone, Debug)]
pub struct BlameState {
    pub rel: String,
    pub lines: Vec<BlameLine>,
    pub loading: bool,
    pub error: Option<String>,
}

struct BlameOutcome {
    generation: u64,
    rel: String,
    result: Result<Vec<BlameLine>, String>,
}

#[derive(Clone, Debug)]
enum GitJob {
    StageFile(String),
    UnstageFile(String),
    StageAll,
    UnstageAll,
    Commit { msg: String, amend: bool },
    Discard(DiscardRequest),
    ApplyPatch { patch: String, flags: Vec<&'static str>, success: String },
    ResolveConflict { rel: String, choice: ConflictChoice },
    Checkout(String),
    CheckoutRemote(String),
    CreateBranch(String),
    RenameBranch { old: String, new: String },
    DeleteBranch(String),
    ForceDeleteBranch(String),
    ContinueOperation(GitOperation),
    AbortOperation(GitOperation),
    SkipOperation(GitOperation),
    Fetch,
    Pull(PullMode),
    Push(Vec<String>),
    StartInteractiveRebase(String),
}

impl GitJob {
    fn label(&self) -> String {
        match self {
            GitJob::StageFile(rel) => format!("Stage {rel}"),
            GitJob::UnstageFile(rel) => format!("Unstage {rel}"),
            GitJob::StageAll => "Stage all".to_string(),
            GitJob::UnstageAll => "Unstage all".to_string(),
            GitJob::Commit { amend: true, .. } => "Amend commit".to_string(),
            GitJob::Commit { .. } => "Commit".to_string(),
            GitJob::Discard(_) => "Discard changes".to_string(),
            GitJob::ApplyPatch { .. } => "Apply hunk".to_string(),
            GitJob::ResolveConflict { rel, .. } => format!("Resolve conflict in {rel}"),
            GitJob::Checkout(name) => format!("Checkout {name}"),
            GitJob::CheckoutRemote(name) => format!("Checkout {name}"),
            GitJob::CreateBranch(name) => format!("Create branch {name}"),
            GitJob::RenameBranch { old, new } => format!("Rename {old} → {new}"),
            GitJob::DeleteBranch(name) => format!("Delete branch {name}"),
            GitJob::ForceDeleteBranch(name) => format!("Force delete branch {name}"),
            GitJob::ContinueOperation(op) => format!("Continue {}", op.label()),
            GitJob::AbortOperation(op) => format!("Abort {}", op.label()),
            GitJob::SkipOperation(op) => format!("Skip {}", op.label()),
            GitJob::Fetch => "Fetch".to_string(),
            GitJob::Pull(mode) => format!("Pull ({})", mode.label()),
            GitJob::Push(options) => {
                if options.is_empty() { "Push".to_string() } else { "Push with options".to_string() }
            }
            GitJob::StartInteractiveRebase(upstream) => format!("Interactive rebase onto {upstream}"),
        }
    }

    fn refresh_workspace(&self) -> bool {
        matches!(
            self,
            GitJob::Checkout(_)
                | GitJob::CheckoutRemote(_)
                | GitJob::CreateBranch(_)
                | GitJob::Pull(_)
                | GitJob::StartInteractiveRebase(_)
                | GitJob::ContinueOperation(_)
                | GitJob::AbortOperation(_)
                | GitJob::SkipOperation(_)
                | GitJob::Discard(_)
                | GitJob::ResolveConflict { .. }
        )
    }

    fn reload_tabs(&self) -> bool {
        matches!(
            self,
            GitJob::Checkout(_)
                | GitJob::CheckoutRemote(_)
                | GitJob::CreateBranch(_)
                | GitJob::Pull(_)
                | GitJob::StartInteractiveRebase(_)
                | GitJob::ContinueOperation(_)
                | GitJob::AbortOperation(_)
                | GitJob::SkipOperation(_)
                | GitJob::Discard(_)
                | GitJob::ResolveConflict { .. }
        ) || matches!(self, GitJob::ApplyPatch { flags, .. } if flags.contains(&"--reverse") && !flags.contains(&"--cached"))
    }

    fn commit_snapshot(&self) -> Option<(String, bool)> {
        match self {
            GitJob::Commit { msg, amend } => Some((msg.clone(), *amend)),
            _ => None,
        }
    }
}

struct GitSnapshot {
    is_git: bool,
    git_sig: String,
    branch: String,
    branches: Vec<BranchInfo>,
    staged: Vec<ChangedEntry>,
    unstaged: Vec<ChangedEntry>,
    conflicts: Vec<ChangedEntry>,
    diff_all: Vec<FileDiff>,
    diff_staged: Vec<FileDiff>,
    diff_unstaged: Vec<FileDiff>,
    history: Option<Vec<CommitInfo>>,
    history_has_more: bool,
    files: Vec<String>,
    folders: Vec<String>,
    merge_in_progress: bool,
    git_operation: GitOperation,
    rebase_todo: Option<String>,
}

struct GitJobDone {
    generation: u64,
    result: Result<String, String>,
    snapshot: GitSnapshot,
    refresh_workspace: bool,
    reload_tabs: bool,
    refresh_on_error: bool,
    commit_snapshot: Option<(String, bool)>,
    started_interactive_rebase: bool,
}

/// Snapshot of the fields the background poll compares to decide whether Git state changed.
#[derive(Clone)]
struct GitPollExpected {
    is_git: bool,
    sig: String,
    branch: String,
    operation: GitOperation,
    todo: Option<String>,
}

struct HistoryPage {
    commits: Vec<CommitInfo>,
    has_more: bool,
}

/// Read-only Git work results delivered off the UI thread. Each carries its own generation (or
/// state generation for polling) so stale responses are dropped before touching app state.
enum GitInfoDone {
    Poll {
        state_gen: u64,
        snapshot: Option<GitSnapshot>,
    },
    History {
        generation: u64,
        append: bool,
        skip: usize,
        result: Result<HistoryPage, String>,
    },
    Patch {
        generation: u64,
        hash: String,
        result: Result<String, String>,
    },
}

const HISTORY_PAGE_SIZE: usize = 50;
const GIT_POLL_INTERVAL_SECS: f64 = 2.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NativePickerKind {
    Folder,
    File,
}

struct PickerOutcome {
    kind: NativePickerKind,
    result: Result<String, String>,
}

#[derive(Clone)]
struct WorkspaceReplaceEntry {
    rel: String,
    before: String,
    after: String,
    count: usize,
    was_open: bool,
}

struct WorkspaceReplaceDone {
    entries: Vec<WorkspaceReplaceEntry>,
    failures: usize,
}

struct WorkspaceReplaceUndo {
    entries: Vec<WorkspaceReplaceEntry>,
}

#[derive(Clone, Debug)]
pub enum PromptKind {
    NewFile,
    NewFolder,
    OpenFolder,
    Rename { path: String },
    Delete { path: String },
    Discard { request: DiscardRequest },
    RenameBranch { old: String },
    DeleteBranch { name: String },
    ForceDeleteBranch { name: String },
    RenameSymbol { old: String },
    SaveAs,
    GoToLine,
    NewBranch,
    CloseTab { index: usize },
    PushOptions,
    SkipOperation,
    Quit,
    CloseWindow,
}

pub struct Prompt {
    pub kind: PromptKind,
    pub input: TextEdit,
    pub error: Option<String>,
}

pub struct FindState {
    pub query: TextEdit,
    pub replace: TextEdit,
    pub matches: Vec<(usize, usize)>,
    pub index: usize,
    pub show_replace: bool,
    /// Explicit case sensitivity. When false, smart-case applies (lowercase query ignores case).
    pub match_case: bool,
    pub whole_word: bool,
    pub regex: bool,
    /// Compile error for an invalid regular expression (shown in the find bar).
    pub error: Option<String>,
}

impl FindState {
    pub fn new(query: TextEdit, replace: Option<TextEdit>, show_replace: bool) -> FindState {
        FindState {
            query,
            replace: replace.unwrap_or_else(|| TextEdit::new("")),
            matches: Vec::new(),
            index: 0,
            show_replace,
            match_case: false,
            whole_word: false,
            regex: false,
            error: None,
        }
    }

    pub fn opts(&self) -> MatchOpts {
        MatchOpts { match_case: self.match_case, whole_word: self.whole_word, regex: self.regex }
    }
}

/// A restorable editor location for back/forward navigation history.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NavPoint {
    pub group: GroupId,
    pub rel: String,
    pub offset: usize,
}

/// A tab closed by the user, kept so `⌘⇧T` can reopen it (including unsaved text).
#[derive(Clone, Debug)]
pub struct ClosedTab {
    pub rel: String,
    pub text: String,
    pub saved: String,
    pub kind: DocKind,
    pub view: ViewMode,
    pub diagram_style: usize,
}

#[derive(Clone, Debug)]
pub struct SearchHit {
    pub rel: String,
    pub line: usize,
    pub start: usize,
    #[allow(dead_code)]
    pub end: usize,
    pub preview: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaletteKind {
    Files,
    Commands,
    Branches,
    RebaseInteractive,
    RenameBranch,
    DeleteBranch,
    PullMode,
    Symbols,
    WorkspaceSymbols,
    Locations,
    OpenTabs,
    QuickFixes,
    Recent,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SymbolKind {
    Function,
    Method,
    Struct,
    Enum,
    Trait,
    Type,
    Const,
    Variable,
    Module,
    Class,
    Interface,
    Heading,
    Other,
}

impl SymbolKind {
    pub fn label(self) -> &'static str {
        match self {
            SymbolKind::Function => "fn",
            SymbolKind::Method => "method",
            SymbolKind::Struct => "struct",
            SymbolKind::Enum => "enum",
            SymbolKind::Trait => "trait",
            SymbolKind::Type => "type",
            SymbolKind::Const => "const",
            SymbolKind::Variable => "var",
            SymbolKind::Module => "mod",
            SymbolKind::Class => "class",
            SymbolKind::Interface => "interface",
            SymbolKind::Heading => "heading",
            SymbolKind::Other => "symbol",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DocumentSymbol {
    pub name: String,
    pub kind: SymbolKind,
    pub line: usize,
    pub col: usize,
    pub byte: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompletionKind {
    Symbol,
    Snippet,
    Keyword,
    Word,
    Lsp(&'static str),
}

impl CompletionKind {
    pub fn label(self) -> &'static str {
        match self {
            CompletionKind::Symbol => "symbol",
            CompletionKind::Snippet => "snippet",
            CompletionKind::Keyword => "keyword",
            CompletionKind::Word => "word",
            CompletionKind::Lsp(label) => label,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompletionItem {
    pub label: String,
    pub detail: String,
    pub kind: CompletionKind,
    /// Snippet template for `CompletionKind::Snippet`; normal items insert `label`.
    pub template: Option<String>,
    /// Plain insertion text when it differs from `label` (for example LSP `insertText`).
    pub insert_text: Option<String>,
    /// LSP filterText used for matching when present.
    pub filter_text: Option<String>,
    /// LSP sortText used to preserve server relevance ordering.
    pub sort_text: Option<String>,
    /// LSP textEdit replacement range, when the server sent one.
    pub edit_range: Option<lsp::Range>,
}

#[derive(Clone, Debug)]
pub struct CompletionState {
    pub all: Vec<CompletionItem>,
    pub items: Vec<CompletionItem>,
    pub selected: usize,
    pub start: usize,
    pub end: usize,
    pub prefix: String,
    /// Editor-group that owns the popup. Changes in any other group dismiss it.
    pub group: GroupId,
}

/// Floating type/documentation card returned by a language server for a source position.
#[derive(Clone, Debug)]
pub struct HoverState {
    pub markdown: String,
    pub range: Option<lsp::Range>,
    pub anchor_byte: usize,
    pub group: GroupId,
    pub rel: String,
    /// Editor scroll offset when the hover was opened, so scrolling hides a pointer card instead
    /// of leaving it anchored to a stale location.
    pub scroll_offset: [f32; 2],
    /// True for an explicit keyboard/Cmd+I request, which stays until Escape or editing.
    pub sticky: bool,
}

/// Prepared language-server rename target shown in the rename prompt.
#[derive(Clone, Debug)]
pub struct RenameContext {
    pub rel: String,
    pub byte: usize,
}

/// In-flight whole-document formatting request with a snapshot fingerprint so stale results
/// are never applied after the buffer changed.
#[derive(Clone, Debug)]
struct FormatPending {
    token: u64,
    rel: String,
    text_len: usize,
    text_hash: u64,
}

#[derive(Clone, Debug)]
struct NavPending {
    token: u64,
    rel: String,
    text_len: usize,
    text_hash: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NavRequestKind {
    Definition,
    References,
    TypeDefinition,
    Implementation,
    Declaration,
}

#[derive(Clone, Debug)]
pub struct NavLocation {
    pub rel: String,
    /// 0-based LSP line.
    pub line: usize,
    /// 0-based LSP UTF-16 character column.
    pub col: usize,
    pub preview: String,
}

/// In-app drag payload for moving or copying a file or folder in the Explorer tree. The
/// workspace root keeps drags from one Tinta window from being accepted by another workspace's
/// window.
#[derive(Clone, Debug)]
pub struct TreeDrag {
    pub root: PathBuf,
    pub rel: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SignatureHelp {
    pub name: String,
    pub params: Vec<String>,
    pub return_type: Option<String>,
    pub active_param: usize,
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
    Branch { name: String, current: bool, remote: bool },
    PullMode { mode: PullMode, current: bool },
    Symbol(DocumentSymbol),
    WorkspaceSymbol { rel: String, symbol: DocumentSymbol },
    Location { rel: String, line: usize, col: usize, preview: String },
    Tab { rel: String, index: usize, current: bool },
    QuickFix { index: usize, title: String, preferred: bool },
    RecentFile { path: String },
    RecentFolder { path: String },
}

pub struct CommandSpec {
    pub id: &'static str,
    pub label: &'static str,
    pub shortcut: &'static str,
}

pub(crate) const SPLIT_DEFAULT: f32 = 0.5;
pub(crate) const SPLIT_MIN: f32 = 0.2;
pub(crate) const SPLIT_MAX: f32 = 0.8;

pub const FONT_MIN: f32 = 10.0;
pub const FONT_MAX: f32 = 24.0;
pub const FONT_DEFAULT: f32 = 13.0;
const FONT_BASE: f32 = 13.0;
pub const SIDEBAR_DEFAULT: f32 = 264.0;
pub const SIDEBAR_MIN: f32 = 190.0;
pub const SIDEBAR_MAX: f32 = 560.0;

pub const COMMANDS: &[CommandSpec] = &[
    CommandSpec { id: "open-file", label: "Open file…", shortcut: "⌘P" },
    CommandSpec { id: "new-window", label: "File: New window", shortcut: "" },
    CommandSpec { id: "new-window-file", label: "File: Open active file in new window", shortcut: "" },
    CommandSpec { id: "find", label: "Find in file", shortcut: "⌘F" },
    CommandSpec { id: "replace", label: "Find and replace in file", shortcut: "⌥⌘F" },
    CommandSpec { id: "goto-line", label: "Go to line…", shortcut: "Ctrl+G" },
    CommandSpec { id: "go-to-symbol", label: "Go to symbol in file…", shortcut: "⇧⌘O" },
    CommandSpec { id: "workspace-symbol", label: "Go to symbol in workspace…", shortcut: "⌘T" },
    CommandSpec { id: "trigger-completion", label: "Editor: Trigger completion", shortcut: "Ctrl+Space" },
    CommandSpec { id: "show-hover", label: "Editor: Show hover", shortcut: "⌘I" },
    CommandSpec { id: "quick-fix", label: "Editor: Quick Fix…", shortcut: "⌘." },
    CommandSpec { id: "format-document", label: "Editor: Format document", shortcut: "⇧⌥⌘F" },
    CommandSpec { id: "next-problem", label: "View: Go to next problem", shortcut: "F8" },
    CommandSpec { id: "previous-problem", label: "View: Go to previous problem", shortcut: "⇧F8" },
    CommandSpec { id: "show-problems", label: "View: Show Problems", shortcut: "⇧⌘M" },
    CommandSpec { id: "rename-symbol", label: "Editor: Rename symbol…", shortcut: "F2" },
    CommandSpec { id: "search", label: "Search in files", shortcut: "⇧⌘F" },
    CommandSpec { id: "focus-explorer", label: "Focus file explorer", shortcut: "⇧⌘E" },
    CommandSpec { id: "new-file", label: "File: New file…", shortcut: "⌘N" },
    CommandSpec { id: "new-folder", label: "File: New folder…", shortcut: "⌘⇧N" },
    CommandSpec { id: "open-folder", label: "File: Open folder by path…", shortcut: "" },
    CommandSpec { id: "open-folder-picker", label: "File: Open folder (system picker)…", shortcut: "" },
    CommandSpec { id: "open-file-picker", label: "File: Open file (system picker)…", shortcut: "" },
    CommandSpec { id: "open-recent", label: "File: Open Recent…", shortcut: "" },
    CommandSpec { id: "clear-recent", label: "File: Clear Recent", shortcut: "" },
    CommandSpec { id: "reveal-file", label: "File: Reveal active file in Finder", shortcut: "" },
    CommandSpec { id: "copy-path", label: "File: Copy path of active file", shortcut: "" },
    CommandSpec { id: "copy-relative-path", label: "File: Copy relative path of active file", shortcut: "" },
    CommandSpec { id: "rename", label: "File: Rename…", shortcut: "F2" },
    CommandSpec { id: "duplicate", label: "File: Duplicate", shortcut: "" },
    CommandSpec { id: "delete", label: "File: Delete…", shortcut: "⌘⌫" },
    CommandSpec { id: "save", label: "Save file", shortcut: "⌘S" },
    CommandSpec { id: "save-as", label: "File: Save as…", shortcut: "⇧⌘S" },
    CommandSpec { id: "save-all", label: "File: Save all", shortcut: "⌥⌘S" },
    CommandSpec { id: "toggle-auto-save", label: "File: Toggle auto save", shortcut: "" },
    CommandSpec { id: "close-tab", label: "Close tab", shortcut: "⌘W" },
    CommandSpec { id: "close-other-tabs", label: "Close other tabs", shortcut: "" },
    CommandSpec { id: "reopen-tab", label: "Reopen closed tab", shortcut: "⇧⌘T" },
    CommandSpec { id: "toggle-sidebar", label: "Toggle sidebar", shortcut: "⌘B" },
    CommandSpec { id: "toggle-split", label: "View: Toggle split editor", shortcut: "⌘\\" },
    CommandSpec { id: "next-tab", label: "View: Next tab", shortcut: "Ctrl+Tab" },
    CommandSpec { id: "prev-tab", label: "View: Previous tab", shortcut: "Ctrl+Shift+Tab" },
    CommandSpec { id: "open-tabs", label: "View: Show open tabs…", shortcut: "" },
    CommandSpec { id: "move-tab-other-group", label: "View: Move tab to other group", shortcut: "" },
    CommandSpec { id: "focus-other-group", label: "View: Focus other editor group", shortcut: "" },
    CommandSpec { id: "changes", label: "Show working-tree changes", shortcut: "⌘⇧G" },
    CommandSpec { id: "view-source", label: "View: Source", shortcut: "" },
    CommandSpec { id: "view-split", label: "View: Split", shortcut: "" },
    CommandSpec { id: "view-preview", label: "View: Preview / diagram", shortcut: "" },
    CommandSpec { id: "toggle-scroll-sync", label: "View: Toggle Markdown scroll sync", shortcut: "" },
    CommandSpec { id: "toggle-word-wrap", label: "View: Toggle word wrap", shortcut: "" },
    CommandSpec { id: "toggle-minimap", label: "View: Toggle minimap", shortcut: "" },
    CommandSpec { id: "add-next-occurrence", label: "Editor: Add next occurrence (multi-cursor)", shortcut: "⌘D" },
    CommandSpec { id: "add-caret-above", label: "Editor: Add caret above", shortcut: "⌥⌘↑" },
    CommandSpec { id: "add-caret-below", label: "Editor: Add caret below", shortcut: "⌥⌘↓" },
    CommandSpec { id: "go-definition", label: "Go: Go to definition", shortcut: "F12" },
    CommandSpec { id: "go-type-definition", label: "Go: Go to type definition", shortcut: "" },
    CommandSpec { id: "go-implementation", label: "Go: Go to implementation", shortcut: "" },
    CommandSpec { id: "go-declaration", label: "Go: Go to declaration", shortcut: "" },
    CommandSpec { id: "organize-imports", label: "Editor: Organize imports", shortcut: "" },
    CommandSpec { id: "source-actions", label: "Editor: Source actions…", shortcut: "" },
    CommandSpec { id: "nav-back", label: "Go: Back", shortcut: if cfg!(target_os = "macos") { "⌃-" } else { "⌥←" } },
    CommandSpec { id: "nav-forward", label: "Go: Forward", shortcut: if cfg!(target_os = "macos") { "⌃⇧-" } else { "⌥→" } },
    CommandSpec { id: "find-references", label: "Go: Find all references", shortcut: "⇧F12" },
    CommandSpec { id: "toggle-comment", label: "Editor: Toggle line comment", shortcut: "⌘/" },
    CommandSpec { id: "move-line-up", label: "Editor: Move line up", shortcut: "⌥↑" },
    CommandSpec { id: "move-line-down", label: "Editor: Move line down", shortcut: "⌥↓" },
    CommandSpec { id: "copy-line-up", label: "Editor: Copy line up", shortcut: "⇧⌥↑" },
    CommandSpec { id: "copy-line-down", label: "Editor: Copy line down", shortcut: "⇧⌥↓" },
    CommandSpec { id: "delete-line", label: "Editor: Delete line", shortcut: "⇧⌘K" },
    CommandSpec { id: "fold-all", label: "View: Fold all", shortcut: "" },
    CommandSpec { id: "unfold-all", label: "View: Unfold all", shortcut: "" },
    CommandSpec { id: "fold-at-cursor", label: "View: Fold at cursor", shortcut: "⌥⌘[" },
    CommandSpec { id: "unfold-at-cursor", label: "View: Unfold at cursor", shortcut: "⌥⌘]" },
    CommandSpec { id: "toggle-indent-tabs", label: "Editor: Toggle indentation tabs / spaces", shortcut: "" },
    CommandSpec { id: "indent-width-2", label: "Editor: Indent width 2", shortcut: "" },
    CommandSpec { id: "indent-width-4", label: "Editor: Indent width 4", shortcut: "" },
    CommandSpec { id: "indent-width-8", label: "Editor: Indent width 8", shortcut: "" },
    CommandSpec { id: "change-eol", label: "Editor: Convert line endings (LF / CRLF)", shortcut: "" },
    CommandSpec { id: "undo-workspace-replace", label: "Search: Undo last workspace replace", shortcut: "" },
    CommandSpec { id: "redo-workspace-replace", label: "Search: Redo workspace replace", shortcut: "" },
    CommandSpec { id: "replace-search-hit", label: "Search: Replace selected match", shortcut: "" },
    CommandSpec { id: "search-limits-default", label: "Search: Use default limits (3,000 files / 200 hits)", shortcut: "" },
    CommandSpec { id: "search-limits-extended", label: "Search: Use extended limits (10,000 files / 1,000 hits)", shortcut: "" },
    CommandSpec { id: "search-limits-max", label: "Search: Use maximum limits (50,000 files / 5,000 hits)", shortcut: "" },
    CommandSpec { id: "toggle-theme", label: "Toggle light / dark theme", shortcut: "" },
    CommandSpec { id: "git-checkout", label: "Git: Checkout branch…", shortcut: "" },
    CommandSpec { id: "git-rebase-interactive", label: "Git: Rebase (interactive)…", shortcut: "" },
    CommandSpec { id: "git-new-branch", label: "Git: Create branch…", shortcut: "" },
    CommandSpec { id: "git-rename-branch", label: "Git: Rename branch…", shortcut: "" },
    CommandSpec { id: "git-delete-branch", label: "Git: Delete branch…", shortcut: "" },
    CommandSpec { id: "git-fetch", label: "Git: Fetch from remote", shortcut: "" },
    CommandSpec { id: "git-pull", label: "Git: Pull", shortcut: "" },
    CommandSpec { id: "git-pull-mode", label: "Git: Set pull strategy…", shortcut: "" },
    CommandSpec { id: "git-continue", label: "Git: Continue operation", shortcut: "" },
    CommandSpec { id: "git-skip", label: "Git: Skip current operation commit…", shortcut: "" },
    CommandSpec { id: "git-edit-todo", label: "Git: Edit rebase todo", shortcut: "" },
    CommandSpec { id: "git-abort", label: "Git: Abort operation", shortcut: "" },
    CommandSpec { id: "git-push", label: "Git: Push", shortcut: "" },
    CommandSpec { id: "git-push-options", label: "Git: Push with options…", shortcut: "" },
    CommandSpec { id: "git-history", label: "Git: Show commit history", shortcut: "" },
    CommandSpec { id: "git-blame", label: "Git: Show file blame", shortcut: "" },
    CommandSpec { id: "git-stage-all", label: "Git: Stage all changes", shortcut: "" },
    CommandSpec { id: "git-unstage-all", label: "Git: Unstage all changes", shortcut: "" },
    CommandSpec { id: "git-commit", label: "Git: Commit staged changes", shortcut: "⌘⏎" },
    CommandSpec { id: "git-toggle-amend", label: "Git: Toggle amend commit", shortcut: "" },
    CommandSpec { id: "git-discard-all", label: "Git: Discard all changes…", shortcut: "" },
    CommandSpec { id: "font-inc", label: "Font size: Increase", shortcut: "⌘+" },
    CommandSpec { id: "font-dec", label: "Font size: Decrease", shortcut: "⌘−" },
    CommandSpec { id: "font-reset", label: "Font size: Reset", shortcut: "⌘0" },
    CommandSpec { id: "reload", label: "Reload workspace and open files", shortcut: "⌘R" },
    CommandSpec { id: "reload-file", label: "Reload current file from disk", shortcut: "" },
    CommandSpec { id: "shortcuts", label: "Help: Keyboard shortcuts", shortcut: "" },
];

#[derive(Clone, Copy, Default)]
pub(crate) struct MinimapMetrics {
    pub scale: f32,
    pub content_px: f32,
    pub vp_h: f32,
    pub max_scroll: f32,
}

pub struct App {
    pub root: PathBuf,
    pub project_name: String,
    pub branch: String,
    pub branches: Vec<BranchInfo>,
    pub files: Vec<String>,
    /// All visible workspace-relative folders, including empty ones.
    pub folders: Vec<String>,
    pub tree: FileModel,
    pub filter: TextEdit,
    pub sidebar_open: bool,
    pub sidebar_w: f32,
    pub sidebar_drag_from: f32,
    /// Fraction of the editor area occupied by the left split group (0.2–0.8).
    pub split_ratio: f32,
    pub split_drag_from: f32,
    /// Last rendered available editor-area width, used to translate split grip drags.
    pub split_width: Cell<f32>,
    pub sidebar_tab: SidebarTab,
    pub tabs: Vec<Tab>,
    pub active: usize,
    /// Optional right editor group. When `Some`, both groups are non-empty.
    pub right: Option<EditorGroup>,
    pub active_group: GroupId,
    pub show_changes: bool,
    /// Git history/blame pane visibility and active sub-view.
    pub show_history: bool,
    pub git_pane_tab: GitPaneTab,
    pub blame: Option<BlameState>,
    /// Workspace-relative path to an interactive rebase todo list when one is active.
    pub rebase_todo: Option<String>,
    /// Set when an interactive rebase stopped at its initial break and should open its todo.
    open_rebase_todo_pending: bool,
    blame_gen: u64,
    blame_tx: std::sync::mpsc::Sender<BlameOutcome>,
    blame_rx: std::sync::mpsc::Receiver<BlameOutcome>,
    pub history: Vec<CommitInfo>,
    /// Selected commit index, its parsed diff view, and optional load error.
    pub history_selected: Option<usize>,
    pub history_diff: DiffState,
    pub history_file_selected: Option<usize>,
    pub history_error: Option<String>,
    /// True while the first history page is loading in the background.
    pub history_loading: bool,
    /// True while an older page is loading in the background.
    pub history_more_loading: bool,
    /// Whether the repository has older commits beyond the loaded history.
    pub history_has_more: bool,
    history_gen: u64,
    history_patch_gen: u64,
    /// True while the selected commit's diff is loading in the background.
    pub history_patch_loading: bool,
    /// Read-only Git worker channel (polling, history pages, commit patches).
    git_info_tx: std::sync::mpsc::Sender<GitInfoDone>,
    git_info_rx: std::sync::mpsc::Receiver<GitInfoDone>,
    /// Background native folder/file picker results.
    picker_tx: std::sync::mpsc::Sender<PickerOutcome>,
    picker_rx: std::sync::mpsc::Receiver<PickerOutcome>,
    /// Background workspace Replace All job state and reversible history stack.
    workspace_replace_pending: bool,
    workspace_replace_tx: std::sync::mpsc::Sender<WorkspaceReplaceDone>,
    workspace_replace_rx: std::sync::mpsc::Receiver<WorkspaceReplaceDone>,
    workspace_undo_stack: Vec<WorkspaceReplaceUndo>,
    workspace_redo_stack: Vec<WorkspaceReplaceUndo>,
    git_state_gen: u64,
    git_poll_in_flight: bool,
    git_poll_acc: f64,
    /// Label of a running background Git mutation (blocks concurrent mutations).
    pub git_busy: Option<String>,
    /// Pending request for the host shell to open an independent editor window.
    pub window_request: Option<(PathBuf, Option<String>)>,
    git_waker: Option<Waker>,
    git_gen: u64,
    git_tx: std::sync::mpsc::Sender<GitJobDone>,
    git_rx: std::sync::mpsc::Receiver<GitJobDone>,
    pub diff: DiffState,
    pub diff_mode: DiffMode,
    pub diff_all: Vec<FileDiff>,
    pub diff_staged: Vec<FileDiff>,
    pub diff_unstaged: Vec<FileDiff>,
    /// When set, the diff pane shows only this staged/unstaged file's diff.
    pub change_filter: Option<(bool, String)>,
    pub staged: Vec<ChangedEntry>,
    pub unstaged: Vec<ChangedEntry>,
    pub conflicts: Vec<ChangedEntry>,
    pub merge_in_progress: bool,
    pub git_operation: GitOperation,
    /// Diagnostics keyed by workspace-relative path; supplied by external language servers.
    pub diagnostics: BTreeMap<String, Vec<lsp::Diagnostic>>,
    /// Language servers that could not be started, keyed by LSP language id.
    pub lsp_unavailable: HashMap<String, String>,
    /// External language-server manager (auto-starts servers for installed language tooling).
    pub lsp: LspManager,
    lsp_completion_token: u64,
    lsp_completion_pending: Option<(u64, GroupId)>,
    /// Debounced auto-completion wake deadline.
    completion_due: Option<f64>,
    /// Whether the in-flight LSP completion request was auto-triggered (no failure status).
    lsp_completion_auto: bool,
    /// Code actions returned for the current quick-fix request.
    pub quick_fixes: Vec<lsp::CodeAction>,
    lsp_code_action_organize: bool,
    lsp_code_action_source: bool,
    lsp_quickfix_token: u64,
    lsp_quickfix_pending: Option<(u64, GroupId, String)>,
    /// Floating hover card for the focused editor, if present.
    pub hover: Option<HoverState>,
    hover_token: u64,
    hover_pending: Option<(u64, GroupId, String, usize, bool)>,
    hover_due: Option<(f64, GroupId, String, usize)>,
    hover_hide_due: Option<f64>,
    /// Actual pointer regions tracked from editor/popup hover callbacks, so leaving the text
    /// range starts a grace timer while moving onto the card keeps it open.
    hover_pointer_in_editor: bool,
    hover_pointer_on_popup: bool,
    hover_pointer_pos: Option<(GroupId, f32, f32)>,
    /// Language-server rename context active while the rename prompt is open.
    pub rename_lsp: Option<RenameContext>,
    lsp_rename_token: u64,
    lsp_rename_prepare_pending: Option<(u64, GroupId, String, usize)>,
    lsp_rename_pending: Option<(u64, String, String, String)>,
    lsp_format_token: u64,
    lsp_format_pending: Option<FormatPending>,
    lsp_definition_token: u64,
    lsp_definition_pending: Option<NavPending>,
    lsp_references_token: u64,
    lsp_references_pending: Option<NavPending>,
    /// Definition/reference candidates shown in the Locations palette.
    pub locations: Vec<NavLocation>,
    pub commit_msg: TextEdit,
    /// When enabled, the next commit amends HEAD (`git commit --amend -m …`).
    pub commit_amend: bool,
    pub font_size: f32,
    pub find: Option<FindState>,
    pub search_query: TextEdit,
    pub search_replace: TextEdit,
    pub search_include: TextEdit,
    pub search_exclude: TextEdit,
    pub search_selected: usize,
    pub search_hits: Vec<SearchHit>,
    pub search_files: usize,
    pub search_truncated: bool,
    /// True when the include/exclude-filtered file list exceeded `SEARCH_MAX_FILES`.
    pub search_files_truncated: bool,
    pub search_ran: bool,
    pub search_match_case: bool,
    pub search_whole_word: bool,
    pub search_regex: bool,
    pub search_error: Option<String>,
    /// Configurable workspace-search caps (persisted global preferences).
    pub search_max_files: usize,
    pub search_max_hits: usize,
    /// True while a debounced or background search is pending.
    pub search_pending: bool,
    /// True after the user cancelled the current search; partial hits remain visible.
    pub search_cancelled: bool,
    pub search_scanned: usize,
    pub search_total: usize,
    search_waker: Option<Waker>,
    search_gen: u64,
    search_due: Option<f64>,
    search_cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    search_tx: std::sync::mpsc::Sender<SearchMessage>,
    search_rx: std::sync::mpsc::Receiver<SearchMessage>,
    pub prompt: Option<Prompt>,
    pub tree_menu: Option<(String, PointerPress)>,
    /// Folder row currently highlighted as an Explorer drop target (empty string = root).
    pub tree_drop_target: Option<String>,
    /// True while the active tree drop will copy (Option/Alt held) rather than move.
    pub tree_drop_copy: bool,
    /// Test-only replacement trash directory; when set, deletes move entries there instead of
    /// invoking the platform Trash service.
    pub trash_override_dir: Option<PathBuf>,
    pub tab_menu: Option<(usize, PointerPress)>,
    pub tab_menu_group: GroupId,
    pub palette: Option<Palette>,
    pub symbols: Vec<DocumentSymbol>,
    lsp_symbols_token: u64,
    lsp_symbols_pending: Option<(u64, String, u64)>,
    pub workspace_symbols: Vec<WorkspaceSymbolHit>,
    workspace_symbols_prefer_lsp: bool,
    lsp_workspace_symbols_token: u64,
    lsp_workspace_symbols_pending: Option<(u64, u64)>,
    pub workspace_symbols_pending: bool,
    pub workspace_symbols_truncated: bool,
    pub workspace_symbols_error: Option<String>,
    workspace_symbols_gen: u64,
    workspace_symbols_cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    workspace_symbols_tx: std::sync::mpsc::Sender<(u64, WorkspaceSymbolOutcome)>,
    workspace_symbols_rx: std::sync::mpsc::Receiver<(u64, WorkspaceSymbolOutcome)>,
    pub completion: Option<CompletionState>,
    pub signature: Option<SignatureHelp>,
    pub editor_field_focused: bool,
    signature_cache: Option<((usize, String, usize, usize), Option<SignatureHelp>)>,
    /// Last laid-out editor pane rect `[x, y, w, h]` per group, used as a completion popup
    /// fallback before the editor has published its inner text rect.
    pub editor_rects: [[f32; 4]; 2],
    pub dark_override: Option<bool>,
    /// Last effective appearance reported by the renderer (used by palette theme toggle).
    pub system_dark: Cell<bool>,
    pub status: Option<(String, Instant)>,
    pub demo: bool,
    pub git_sig: String,
    pub is_git: bool,
    /// Keep the Markdown source editor and rendered preview aligned while scrolling in Split.
    pub scroll_sync: bool,
    pub word_wrap: bool,
    pub minimap: bool,
    /// Indentation width in columns and whether Tab emits literal tabs.
    pub indent_width: u32,
    pub use_tabs: bool,
    /// Live vertical translation of each group's minimap viewport thumb; updated on scroll
    /// without re-running the whole view.
    minimap_offsets: [Live<[f32; 2]>; 2],
    minimap_metrics: [Cell<MinimapMetrics>; 2],
    /// Save edited buffers automatically after a short idle delay (persisted preference).
    pub auto_save: bool,
    pub pull_mode: PullMode,
    /// Persisted space-separated Git push options (without `-o`), applied by Push.
    pub push_options: String,
    auto_save_due: Option<f64>,
    auto_save_paused: bool,
    /// Fold ranges per workspace-relative file, preserving collapsed state across edits.
    pub folds: std::collections::BTreeMap<String, Vec<FoldRange>>,
    /// Active tab rel last seen per group, used to detect tab switches for scroll restore.
    active_scroll_rel: [Option<String>; 2],
    /// Independent Markdown scroll-sync state per editor group.
    sync: [ScrollSyncState; 2],
    /// Async math renderer for Markdown (`$…$`, ```math```).
    pub math: rune_kit::math::Client,
    /// Local Markdown image cache (replaced with the setup waker in real runtimes).
    pub image_store: Rc<ImageStore>,
    /// Observability counters for async media readiness (used by tests and poll).
    pub math_updates: usize,
    pub image_updates: usize,

    /// Whether the help/shortcuts overlay is showing.
    pub shortcuts_open: bool,
    /// Most recently closed tabs, newest last, for `⌘⇧T`.
    pub closed_tabs: Vec<ClosedTab>,
    /// Navigation history stacks for go back/forward (oldest first / next first).
    nav_back: Vec<NavPoint>,
    nav_forward: Vec<NavPoint>,
    /// (original index, current index) while a tab is being dragged in the strip.
    tab_drag: Option<(usize, usize)>,
    /// Active tab whose chip should be scrolled into view on the next poll.
    reveal_tab: Option<(GroupId, usize)>,
    /// Measured tab chip rectangles per group, used for drag reorder steps.
    pub(crate) tab_rects: [Vec<[f32; 4]>; 2],
    tab_drag_step: f32,
    /// Optional settings file; enabled by the real entry point (tests opt in explicitly).
    pub persist_path: Option<PathBuf>,
    /// Recent files/folders shared through `recent.conf` across windows.
    pub recent_files: Vec<String>,
    pub recent_folders: Vec<String>,
    /// Last global preference snapshot this window wrote/observed in prefs.conf.
    synced_prefs: Settings,
    /// Last saved per-tab layout snapshot (caret/scroll/folds) for dirty detection.
    saved_tab_layouts: Vec<TabLayout>,
    /// Persistent window identity: "main" or "secondary-N" (separate from Rune's transient key).
    pub window_id: String,
    /// Saved secondary windows waiting to be reopened by the main window's poll loop.
    pub restore_queue: Vec<crate::settings::WindowRecord>,
    /// Last observed/restored native window placement for this window.
    pub window_placement: Option<WindowPlacement>,
    settings_dirty: bool,
    poll_acc: f64,
}

impl App {
    pub(crate) fn skeleton(root: PathBuf, files: Vec<String>, tree: FileModel) -> App {
        let (search_tx, search_rx) = std::sync::mpsc::channel();
        let (git_tx, git_rx) = std::sync::mpsc::channel();
        let (git_info_tx, git_info_rx) = std::sync::mpsc::channel();
        let (picker_tx, picker_rx) = std::sync::mpsc::channel();
        let (workspace_replace_tx, workspace_replace_rx) = std::sync::mpsc::channel();
        let (ws_tx, ws_rx) = std::sync::mpsc::channel();
        let (blame_tx, blame_rx) = std::sync::mpsc::channel();
        let noop_waker: Waker = std::sync::Arc::new(|| {});
        let mut lsp = LspManager::new(root.clone());
        lsp.set_enabled(false);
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
            folders: Vec::new(),
            tree,
            filter: TextEdit::new(""),
            sidebar_open: true,
            sidebar_w: SIDEBAR_DEFAULT,
            sidebar_drag_from: SIDEBAR_DEFAULT,
            split_ratio: SPLIT_DEFAULT,
            split_drag_from: SPLIT_DEFAULT,
            split_width: Cell::new(0.0),
            sidebar_tab: SidebarTab::Files,
            tabs: Vec::new(),
            active: 0,
            right: None,
            active_group: GroupId::Left,
            show_changes: false,
            show_history: false,
            git_pane_tab: GitPaneTab::History,
            blame: None,
            rebase_todo: None,
            open_rebase_todo_pending: false,
            blame_gen: 0,
            blame_tx,
            blame_rx,
            history: Vec::new(),
            history_selected: None,
            history_diff: DiffState::new(Vec::new()),
            history_file_selected: None,
            history_error: None,
            history_loading: false,
            history_more_loading: false,
            history_has_more: false,
            history_gen: 0,
            history_patch_gen: 0,
            history_patch_loading: false,
            git_info_tx,
            git_info_rx,
            picker_tx,
            picker_rx,
            workspace_replace_pending: false,
            workspace_replace_tx,
            workspace_replace_rx,
            workspace_undo_stack: Vec::new(),
            workspace_redo_stack: Vec::new(),
            git_state_gen: 0,
            git_poll_in_flight: false,
            git_poll_acc: 0.0,
            git_busy: None,
            window_request: None,
            git_waker: None,
            git_gen: 0,
            git_tx,
            git_rx,
            diff: DiffState::new(Vec::new()),
            diff_mode: DiffMode::Unified,
            diff_all: Vec::new(),
            diff_staged: Vec::new(),
            diff_unstaged: Vec::new(),
            change_filter: None,
            staged: Vec::new(),
            unstaged: Vec::new(),
            conflicts: Vec::new(),
            merge_in_progress: false,
            git_operation: GitOperation::None,
            diagnostics: BTreeMap::new(),
            lsp_unavailable: HashMap::new(),
            lsp,
            lsp_completion_token: 0,
            lsp_completion_pending: None,
            completion_due: None,
            lsp_completion_auto: false,
            quick_fixes: Vec::new(),
            lsp_code_action_organize: false,
            lsp_code_action_source: false,
            lsp_quickfix_token: 0,
            lsp_quickfix_pending: None,
            hover: None,
            hover_token: 0,
            hover_pending: None,
            hover_due: None,
            hover_hide_due: None,
            hover_pointer_in_editor: false,
            hover_pointer_on_popup: false,
            hover_pointer_pos: None,
            rename_lsp: None,
            lsp_rename_token: 0,
            lsp_rename_prepare_pending: None,
            lsp_rename_pending: None,
            lsp_format_token: 0,
            lsp_format_pending: None,
            lsp_definition_token: 0,
            lsp_definition_pending: None,
            lsp_references_token: 0,
            lsp_references_pending: None,
            locations: Vec::new(),
            commit_msg: TextEdit::new(""),
            commit_amend: false,
            font_size: FONT_DEFAULT,
            find: None,
            search_query: TextEdit::new(""),
            search_replace: TextEdit::new(""),
            search_include: TextEdit::new(""),
            search_exclude: TextEdit::new(""),
            search_selected: 0,
            search_hits: Vec::new(),
            search_files: 0,
            search_truncated: false,
            search_files_truncated: false,
            search_ran: false,
            search_match_case: false,
            search_whole_word: false,
            search_regex: false,
            search_error: None,
            search_max_files: SEARCH_MAX_FILES,
            search_max_hits: SEARCH_MAX_HITS,
            search_pending: false,
            search_cancelled: false,
            search_scanned: 0,
            search_total: 0,
            search_waker: None,
            search_gen: 0,
            search_due: None,
            search_cancel: None,
            search_tx,
            search_rx,
            prompt: None,
            tree_menu: None,
            tree_drop_target: None,
            tree_drop_copy: false,
            trash_override_dir: None,
            tab_menu: None,
            tab_menu_group: GroupId::Left,
            palette: None,
            symbols: Vec::new(),
            lsp_symbols_token: 0,
            lsp_symbols_pending: None,
            workspace_symbols: Vec::new(),
            workspace_symbols_prefer_lsp: false,
            lsp_workspace_symbols_token: 0,
            lsp_workspace_symbols_pending: None,
            workspace_symbols_pending: false,
            workspace_symbols_truncated: false,
            workspace_symbols_error: None,
            workspace_symbols_gen: 0,
            workspace_symbols_cancel: None,
            workspace_symbols_tx: ws_tx,
            workspace_symbols_rx: ws_rx,
            completion: None,
            signature: None,
            editor_field_focused: false,
            signature_cache: None,
            editor_rects: [[0.0; 4]; 2],
            dark_override: None,
            system_dark: Cell::new(false),
            status: None,
            demo: false,
            git_sig: String::new(),
            is_git: false,
            scroll_sync: true,
            word_wrap: false,
            minimap: true,
            indent_width: 4,
            use_tabs: false,
            minimap_offsets: [Live::new([0.0, 0.0]), Live::new([0.0, 0.0])],
            minimap_metrics: [Cell::new(MinimapMetrics::default()), Cell::new(MinimapMetrics::default())],
            auto_save: false,
            pull_mode: PullMode::FfOnly,
            push_options: String::new(),
            auto_save_due: None,
            auto_save_paused: false,
            folds: std::collections::BTreeMap::new(),
            active_scroll_rel: [None, None],
            sync: [ScrollSyncState::default(), ScrollSyncState::default()],
            math: rune_kit::math::Client::default(),
            image_store: Rc::new(ImageStore::new(noop_waker)),
            math_updates: 0,
            image_updates: 0,
            shortcuts_open: false,
            closed_tabs: Vec::new(),
            nav_back: Vec::new(),
            nav_forward: Vec::new(),
            tab_drag: None,
            reveal_tab: None,
            tab_rects: [Vec::new(), Vec::new()],
            tab_drag_step: 132.0,
            persist_path: None,
            recent_files: Vec::new(),
            recent_folders: Vec::new(),
            synced_prefs: Settings::default(),
            saved_tab_layouts: Vec::new(),
            window_id: "main".to_string(),
            restore_queue: Vec::new(),
            window_placement: None,
            settings_dirty: false,
            poll_acc: 0.0,
        }
    }

    /// Logical group tabs. `self.tabs` always stores the focused group's data; `self.right`
    /// stores the other group when split, so focusing a pane swaps the two storage slots.
    pub fn group_tabs(&self, g: GroupId) -> &[Tab] {
        if g == self.active_group {
            &self.tabs
        } else {
            self.right.as_ref().map(|r| r.tabs.as_slice()).unwrap_or(&[])
        }
    }

    fn group_tabs_mut(&mut self, g: GroupId) -> Option<&mut Vec<Tab>> {
        if g == self.active_group {
            Some(&mut self.tabs)
        } else {
            self.right.as_mut().map(|r| &mut r.tabs)
        }
    }

    pub fn group_active(&self, g: GroupId) -> usize {
        if g == self.active_group {
            self.active.min(self.tabs.len().saturating_sub(1))
        } else {
            self.right
                .as_ref()
                .map(|r| r.active.min(r.tabs.len().saturating_sub(1)))
                .unwrap_or(0)
        }
    }

    #[allow(dead_code)]
    pub fn set_group_active(&mut self, g: GroupId, i: usize) {
        if g == self.active_group {
            self.active = i.min(self.tabs.len().saturating_sub(1));
        } else if let Some(r) = &mut self.right {
            r.active = i.min(r.tabs.len().saturating_sub(1));
        }
    }

    pub fn active_group_exists(&self, g: GroupId) -> bool {
        if g == self.active_group {
            !self.tabs.is_empty()
        } else {
            self.right.as_ref().is_some_and(|r| !r.tabs.is_empty())
        }
    }

    fn swap_focus_storage(&mut self, to: GroupId) {
        if to == self.active_group || self.right.is_none() {
            return;
        }
        if let Some(r) = &mut self.right {
            std::mem::swap(&mut self.tabs, &mut r.tabs);
            std::mem::swap(&mut self.active, &mut r.active);
            self.active_group = to;
        }
    }

    pub fn tab_in(&self, g: GroupId, idx: usize) -> Option<&Tab> {
        self.group_tabs(g).get(idx)
    }

    pub fn tab_mut_in(&mut self, g: GroupId, idx: usize) -> Option<&mut Tab> {
        self.group_tabs_mut(g).and_then(|tabs| tabs.get_mut(idx))
    }

    pub fn active_tab(&self) -> Option<&Tab> {
        self.tab_in(self.active_group, self.group_active(self.active_group))
    }

    #[allow(dead_code)] // used by tests/public API
    pub fn active_tab_mut(&mut self) -> Option<&mut Tab> {
        let g = self.active_group;
        let i = self.group_active(g);
        self.tab_mut_in(g, i)
    }

    pub fn active_tab_in(&self, g: GroupId) -> Option<&Tab> {
        self.tab_in(g, self.group_active(g))
    }

    pub fn active_tab_in_mut(&mut self, g: GroupId) -> Option<&mut Tab> {
        let i = self.group_active(g);
        self.tab_mut_in(g, i)
    }

    fn active_rel(&self) -> Option<String> {
        self.active_tab().map(|t| t.rel.clone())
    }

    fn find_tab(&self, rel: &str) -> Option<(GroupId, usize)> {
        if let Some(i) = self.tabs.iter().position(|t| t.rel == rel) {
            return Some((self.active_group, i));
        }
        let other = match self.active_group {
            GroupId::Left => GroupId::Right,
            GroupId::Right => GroupId::Left,
        };
        self.right
            .as_ref()
            .and_then(|r| r.tabs.iter().position(|t| t.rel == rel).map(|i| (other, i)))
    }

    fn any_tab_dirty(&self) -> bool {
        self.tabs.iter().any(|t| t.dirty())
            || self.right.as_ref().is_some_and(|r| r.tabs.iter().any(|t| t.dirty()))
    }

    pub fn dirty_rels(&self) -> Vec<String> {
        let mut v: Vec<String> = self.tabs.iter().filter(|t| t.dirty()).map(|t| t.rel.clone()).collect();
        if let Some(r) = &self.right {
            v.extend(r.tabs.iter().filter(|t| t.dirty()).map(|t| t.rel.clone()));
        }
        v
    }

    /// Keeps split invariants: the right group exists only when both sides have tabs, and if the
    /// left side empties the right side is promoted into it.
    pub fn normalize_groups(&mut self) {
        if let Some(r) = &mut self.right {
            r.active = r.active.min(r.tabs.len().saturating_sub(1));
            if r.tabs.is_empty() {
                self.right = None;
            }
        }
        if self.tabs.is_empty() {
            if let Some(r) = self.right.take() {
                self.tabs = r.tabs;
                self.active = r.active.min(self.tabs.len().saturating_sub(1));
            } else {
                self.active = 0;
            }
            self.active_group = GroupId::Left;
        }
        self.active = self.active.min(self.tabs.len().saturating_sub(1));
        if self.right.is_none() {
            self.active_group = GroupId::Left;
        }
    }

    pub fn focus_group(&mut self, g: GroupId) {
        if !self.active_group_exists(g) {
            return;
        }
        if self.active_group != g {
            self.swap_focus_storage(g);
            self.cancel_hover();
            self.sync_find_after_edit();
            self.tab_menu = None;
            self.completion = None;
            self.mark_settings_dirty();
        }
        if let Some(rel) = self.active_rel() {
            self.tree.expand_to(&rel);
            self.tree.select(&rel);
        }
    }

    /// Called by a pane's focus-within handler; ignores focus changes while a modal is open.
    pub fn editor_focused(&mut self, g: GroupId) {
        if self.prompt.is_some() || self.palette.is_some() || self.shortcuts_open {
            return;
        }
        if self.active_group_exists(g) && self.active_group != g {
            self.focus_group(g);
        }
    }

    fn focus_editor_in(&mut self, g: GroupId, tx: &mut Tx) {
        if !self.active_group_exists(g) {
            tx.blur();
            return;
        }
        // Clear stale model focus on every tab, then mark the focused group's active buffer.
        // Rune lets a text field focused through `TextEdit::focused` win over the deferred
        // composite focus, so this lands on the real CodeEditor input instead of its first
        // focusable child (the fold gutter button).
        for tab in self.tabs.iter_mut().chain(self.right.iter_mut().flat_map(|r| r.tabs.iter_mut())) {
            tab.edit.focused = false;
        }
        let idx = self.group_active(g);
        if let Some(tab) = self.tab_mut_in(g, idx) {
            tab.edit.focused = true;
        }
        tx.focus_when_shown(g.editor_key(), false);
    }

    pub fn focus_editor(&mut self, tx: &mut Tx) {
        self.focus_editor_in(self.active_group, tx);
    }

    /// Toggles a two-group split: unsplit moves the focused tab into a new right group; already
    /// split merges the right group back into the left.
    pub fn toggle_split_editor(&mut self) {
        if self.right.is_none() {
            if self.tabs.len() < 2 {
                self.set_status("Open another file before splitting");
                return;
            }
            let idx = self.active.min(self.tabs.len() - 1);
            let tab = self.tabs.remove(idx);
            let remaining_active = self.active.min(self.tabs.len().saturating_sub(1));
            let remaining = std::mem::take(&mut self.tabs);
            // Storage invariant: `self.tabs` holds the focused group (now the new Right group),
            // and `self.right` holds the other (Left) group.
            self.tabs = vec![tab];
            self.active = 0;
            self.right = Some(EditorGroup { tabs: remaining, active: remaining_active });
            self.active_group = GroupId::Right;
            self.reset_scroll_sync_in(GroupId::Left);
            self.reset_scroll_sync_in(GroupId::Right);
            self.find = None;
            self.tab_menu = None;
            self.mark_settings_dirty();
            self.sync_preview_anchors_in(GroupId::Left);
            self.sync_preview_anchors_in(GroupId::Right);
        } else {
            let focused_rel = self.active_rel();
            if self.active_group == GroupId::Right {
                self.swap_focus_storage(GroupId::Left);
                self.active_group = GroupId::Left;
            }
            let right = self.right.take().unwrap();
            for tab in right.tabs {
                if self.tabs.iter().any(|t| t.rel == tab.rel) {
                    continue;
                }
                self.tabs.push(tab);
            }
            if let Some(rel) = focused_rel {
                if let Some(i) = self.tabs.iter().position(|t| t.rel == rel) {
                    self.active = i;
                }
            }
            self.active = self.active.min(self.tabs.len().saturating_sub(1));
            self.active_group = GroupId::Left;
            self.reset_scroll_sync_in(GroupId::Left);
            self.find = None;
            self.tab_menu = None;
            self.mark_settings_dirty();
            self.sync_preview_anchors_in(GroupId::Left);
        }
        self.normalize_groups();
    }

    pub fn move_active_to_other_group(&mut self, tx: &mut Tx) {
        if self.right.is_none() {
            self.toggle_split_editor();
            if self.tabs.get(self.active).is_some() {
                self.focus_editor(tx);
            }
            return;
        }
        let from = self.active_group;
        let to = match from {
            GroupId::Left => GroupId::Right,
            GroupId::Right => GroupId::Left,
        };
        let idx = self.active.min(self.tabs.len().saturating_sub(1));
        if self.tabs.is_empty() {
            return;
        }
        let tab = self.tabs.remove(idx);
        self.active = self.active.min(self.tabs.len().saturating_sub(1));
        if let Some(other) = &mut self.right {
            other.tabs.push(tab);
            other.active = other.tabs.len() - 1;
        }
        if self.tabs.is_empty() {
            // Source emptied: normalize promotes the destination tabs back to single-left.
            self.normalize_groups();
        } else {
            self.swap_focus_storage(to);
            self.active = self.active.min(self.tabs.len().saturating_sub(1));
            self.normalize_groups();
        }
        self.find = None;
        self.tab_menu = None;
        self.reset_scroll_sync_in(GroupId::Left);
        self.reset_scroll_sync_in(GroupId::Right);
        self.mark_settings_dirty();
        if self.tabs.get(self.active).is_some() {
            self.focus_editor(tx);
        }
    }

    pub fn focus_other_group(&mut self, tx: &mut Tx) {
        if self.right.is_none() {
            self.set_status("No split editor group");
            return;
        }
        let target = match self.active_group {
            GroupId::Left => GroupId::Right,
            GroupId::Right => GroupId::Left,
        };
        self.focus_group(target);
        self.focus_editor_in(target, tx);
    }

    /// Loads a real workspace directory.
    pub fn load(root: PathBuf, open_rel: Option<String>) -> App {
        let root = std::fs::canonicalize(&root).unwrap_or(root);
        let files = list_files(&root);
        let folders = list_folders(&root);
        let tree = build_tree_with_dirs(&files, &folders);
        let mut app = App::skeleton(root.clone(), files, tree);
        app.folders = folders;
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

    /// Enables state persistence and applies saved preferences. Saved tabs are restored only when
    /// `restore_tabs` is true and the state belongs to the same workspace.
    pub fn enable_persistence(&mut self, path: PathBuf, saved: Settings, restore_tabs: bool) {
        self.enable_window_persistence(path, saved, restore_tabs, "main");
    }

    /// Enables persistence for a specific window identity. Main windows keep the legacy
    /// workspace slot in `state.conf`; every window shares global preferences through
    /// `prefs.conf`, and secondary windows own only their session file.
    pub fn enable_window_persistence(
        &mut self,
        path: PathBuf,
        saved: Settings,
        restore_tabs: bool,
        window_id: &str,
    ) {
        self.window_id = window_id.to_string();
        self.persist_path = Some(path.clone());
        self.apply_settings(&saved, false);
        let prefs_path = crate::settings::prefs_path(&path);
        if prefs_path.is_file() {
            let prefs = Settings::load(&prefs_path);
            self.apply_settings(&prefs, false);
        }
        let root = self.root.to_string_lossy().into_owned();
        let session_path = crate::settings::session_path(&path, &self.window_id, &root);
        let mut restored_session = false;
        if session_path.is_file() {
            let session = Settings::load(&session_path);
            if session.has_session_data() {
                self.apply_settings(&session, restore_tabs);
                if let Some(placement) = session
                    .window_placement
                    .as_deref()
                    .and_then(placement_from_string)
                {
                    self.window_placement = Some(placement);
                }
                restored_session = true;
            }
        }
        if !restored_session && restore_tabs && self.window_id == "main" {
            // Migrate legacy single-workspace state (or recover from a corrupt session file).
            self.apply_settings(&saved, true);
        }
        let recent = crate::settings::RecentLists::load(&crate::settings::recent_path(&path));
        self.recent_files = recent.files;
        self.recent_folders = recent.folders;
        let lists = crate::settings::record_recent_folder(&path, &root);
        self.recent_files = lists.files;
        self.recent_folders = lists.folders;
        self.synced_prefs = self.snapshot_prefs();
        self.saved_tab_layouts = self.snapshot_tab_layouts();
        self.load_replace_journal();
        self.settings_dirty = false;
    }

    /// Per-tab display/navigation state shared by the session and full snapshots.
    fn snapshot_tab_layouts(&self) -> Vec<TabLayout> {
        self.group_tabs(GroupId::Left)
            .iter()
            .chain(self.group_tabs(GroupId::Right).iter())
            .map(|tab| TabLayout {
                rel: tab.rel.clone(),
                view: match tab.view {
                    ViewMode::Source => "source",
                    ViewMode::Split => "split",
                    ViewMode::Preview => "preview",
                }
                .to_string(),
                diagram_style: tab.diagram_style,
                caret: Some(tab.edit.focus.min(tab.edit.text.len())),
                scroll_line: if tab.pending_scroll.is_some() {
                    tab.scroll_line.or(tab.pending_scroll)
                } else {
                    tab.layout.read_anchor().map(|a| a.line).or(tab.scroll_line)
                },
                collapsed_folds: self
                    .folds
                    .get(&tab.rel)
                    .map(|list| {
                        list.iter()
                            .filter(|f| f.collapsed)
                            .map(|f| f.start_line)
                            .collect()
                    })
                    .unwrap_or_default(),
            })
            .collect()
    }

    /// Session-only part of the snapshot written to the per-workspace session file.
    pub fn snapshot_session_settings(&self) -> Settings {
        let left = self.group_tabs(GroupId::Left);
        let right = self.group_tabs(GroupId::Right);
        let left_active = self.active_tab_in(GroupId::Left);
        let right_active = self.active_tab_in(GroupId::Right);
        Settings {
            push_options: Some(self.push_options.clone()),
            open_files: left.iter().map(|t| t.rel.clone()).collect(),
            active_file: left_active.map(|t| t.rel.clone()),
            right_open_files: right.iter().map(|t| t.rel.clone()).collect(),
            right_active_file: right_active.map(|t| t.rel.clone()),
            active_group: Some(
                if self.right.is_some() && self.active_group == GroupId::Right {
                    "right"
                } else {
                    "left"
                }
                .to_string(),
            ),
            root: Some(self.root.to_string_lossy().into_owned()),
            session_saved: Some(true),
            tab_layouts: self.snapshot_tab_layouts(),
            window_placement: self.window_placement.as_ref().and_then(placement_to_string),
            ..Settings::default()
        }
    }

    pub fn apply_settings(&mut self, saved: &Settings, restore_tabs: bool) {
        if let Some(size) = saved.font_size {
            let size = size.clamp(FONT_MIN, FONT_MAX);
            if size.is_finite() {
                self.font_size = size;
            }
        }
        if let Some(w) = saved.sidebar_w {
            if w.is_finite() {
                self.sidebar_w = w.clamp(SIDEBAR_MIN, SIDEBAR_MAX);
            }
        }
        if let Some(open) = saved.sidebar_open {
            self.sidebar_open = open;
        }
        if let Some(tab) = &saved.sidebar_tab {
            self.sidebar_tab = match tab.as_str() {
                "search" => SidebarTab::Search,
                "changes" => SidebarTab::Changes,
                "problems" => SidebarTab::Problems,
                _ => SidebarTab::Files,
            };
        }
        if let Some(ratio) = saved.split_ratio.filter(|v| v.is_finite()) {
            self.split_ratio = ratio.clamp(SPLIT_MIN, SPLIT_MAX);
        }
        if saved.dark_override.is_some() {
            self.dark_override = saved.dark_override;
        }
        if let Some(sync) = saved.scroll_sync {
            self.scroll_sync = sync;
        }
        if let Some(wrap) = saved.word_wrap {
            self.word_wrap = wrap;
        }
        if let Some(minimap) = saved.minimap {
            self.minimap = minimap;
        }
        if let Some(width) = saved.indent_width {
            self.indent_width = width.clamp(1, 16);
        }
        if let Some(tabs) = saved.use_tabs {
            self.use_tabs = tabs;
        }
        if let Some(files) = saved.search_max_files {
            self.search_max_files = files.clamp(100, SEARCH_MAX_FILES_LIMIT);
        }
        if let Some(hits) = saved.search_max_hits {
            self.search_max_hits = hits.clamp(20, SEARCH_MAX_HITS_LIMIT);
        }
        if let Some(auto_save) = saved.auto_save {
            self.auto_save = auto_save;
        }
        if let Some(mode) = saved.pull_mode.as_deref().and_then(PullMode::from_key) {
            self.pull_mode = mode;
        }
        let same_root = saved.root.as_deref() == Some(self.root.to_string_lossy().as_ref());
        if same_root {
            if let Some(options) = &saved.push_options {
                self.push_options = normalize_push_options(options)
                    .map(|v| v.join(" "))
                    .unwrap_or_default();
            }
            if restore_tabs {
                if let Some(raw) = &saved.window_placement {
                    if let Some(placement) = placement_from_string(raw) {
                        self.window_placement = Some(placement);
                    }
                }
            }
        }
        let has_saved_session = saved
            .session_saved
            .unwrap_or(!saved.open_files.is_empty() || !saved.right_open_files.is_empty());
        if restore_tabs && same_root && has_saved_session {
            let load_tab = |rel: &String| -> Option<Tab> {
                let abs = self.root.join(rel);
                let text = read_text_bounded(&abs).ok()?;
                let kind = kind_for(rel);
                let default_view = match kind {
                    DocKind::Markdown | DocKind::Mermaid => ViewMode::Split,
                    _ => ViewMode::Source,
                };
                let layout = saved.tab_layouts.iter().find(|l| &l.rel == rel);
                let (view, diagram_style) = match layout {
                    Some(layout) => {
                        let view = match layout.view.as_str() {
                            "source" => ViewMode::Source,
                            "split" => ViewMode::Split,
                            "preview" => ViewMode::Preview,
                            _ => default_view,
                        };
                        let style = layout
                            .diagram_style
                            .min(crate::theme::DIAGRAM_PRESETS.len().saturating_sub(1));
                        (view, style)
                    }
                    None => (default_view, 0),
                };
                let mtime = std::fs::metadata(&abs).ok().and_then(|m| m.modified().ok());
                let mut edit = TextEdit::new(text.clone());
                if let Some(caret) = layout.and_then(|l| l.caret) {
                    let mut off = caret.min(edit.text.len());
                    while off > 0 && !edit.text.is_char_boundary(off) {
                        off -= 1;
                    }
                    edit.set_caret(off);
                }
                Some(Tab {
                    rel: rel.to_string(),
                    edit,
                    saved: text,
                    kind,
                    view,
                    diagram_style,
                    mtime,
                    disk_conflict: false,
                    layout: CodeLayoutHandle::new(),
                    scroll_line: layout.and_then(|l| l.scroll_line),
                    pending_scroll: None,
                    preview_scroll_y: None,
                    pending_preview_restore: false,
                })
            };
            let restored: Vec<Tab> = saved.open_files.iter().filter_map(load_tab).collect();
            let right_tabs: Vec<Tab> = saved
                .right_open_files
                .iter()
                .filter(|rel| !saved.open_files.iter().any(|left| left == *rel))
                .filter_map(load_tab)
                .collect();
            if !restored.is_empty() || !right_tabs.is_empty() {
                if restored.is_empty() {
                    // Legacy/incomplete state with only right-group tabs: promote them.
                    let right_active = saved
                        .right_active_file
                        .as_ref()
                        .and_then(|a| right_tabs.iter().position(|t| &t.rel == a))
                        .unwrap_or(0);
                    self.tabs = right_tabs;
                    self.active = right_active;
                    self.right = None;
                    self.active_group = GroupId::Left;
                } else {
                    self.tabs = restored;
                    self.active = saved
                        .active_file
                        .as_ref()
                        .and_then(|a| self.tabs.iter().position(|t| &t.rel == a))
                        .unwrap_or(0);
                    self.right = None;
                    self.active_group = GroupId::Left;
                    if !right_tabs.is_empty() {
                        let right_active = saved
                            .right_active_file
                            .as_ref()
                            .and_then(|a| right_tabs.iter().position(|t| &t.rel == a))
                            .unwrap_or(0);
                        self.right = Some(EditorGroup { tabs: right_tabs, active: right_active });
                        if saved.active_group.as_deref() == Some("right") {
                            self.swap_focus_storage(GroupId::Right);
                        }
                    }
                }
                self.show_changes = false;
                self.show_history = false;
                if let Some(rel) = self.active_rel() {
                    self.tree.select(&rel);
                }
                self.normalize_groups();
            } else if saved.open_files.is_empty() && saved.right_open_files.is_empty() {
                // Saved session intentionally has no open tabs (all closed).
                self.tabs.clear();
                self.right = None;
                self.active = 0;
                self.active_group = GroupId::Left;
                self.show_changes = false;
                self.show_history = false;
            }
            // Otherwise every saved tab file disappeared on disk: leave the defaults loaded
            // by App::load rather than presenting a misleading explicit empty session.
        }
        self.recompute_all_folds();
        if restore_tabs && same_root && has_saved_session {
            for layout in &saved.tab_layouts {
                if layout.collapsed_folds.is_empty() {
                    continue;
                }
                if let Some(list) = self.folds.get_mut(&layout.rel) {
                    for f in list.iter_mut() {
                        if layout.collapsed_folds.contains(&f.start_line) {
                            f.collapsed = true;
                        }
                    }
                }
            }
        }
    }

    /// Detects active-tab changes and resets per-group scroll sync so the new tab's stored
    /// scroll line is restored instead of inheriting the previous tab's viewport.
    fn poll_active_tab_scroll(&mut self) {
        for g in [GroupId::Left, GroupId::Right] {
            let current = self.active_tab_in(g).map(|t| t.rel.clone());
            if current == self.active_scroll_rel[g.index()] {
                continue;
            }
            let was_known = self.active_scroll_rel[g.index()].is_some();
            self.active_scroll_rel[g.index()] = current;
            self.reset_scroll_sync_in(g);
            if let Some(tab) = self.active_tab_in_mut(g) {
                // On first poll keep an already-scrolled initial tab as-is unless it carries a
                // restored line; later switches use the stored line (or reset fresh tabs to 0).
                if let Some(line) = tab.scroll_line {
                    tab.pending_scroll = Some(line);
                } else if was_known {
                    tab.pending_scroll = Some(0);
                }
                tab.pending_preview_restore = tab.view == ViewMode::Preview
                    && (was_known || tab.preview_scroll_y.is_some());
            }
        }
    }

    /// Applies each active tab's pending editor/preview scroll once its layout snapshot exists.
    fn poll_restore_scroll(&mut self, tx: &mut Tx) -> bool {
        let mut changed = false;
        for g in [GroupId::Left, GroupId::Right] {
            let Some(tab) = self.active_tab_in(g) else { continue };
            if tab.view == ViewMode::Preview {
                if tab.pending_preview_restore && self.sync[g.index()].preview_max_known {
                    let max_scroll = self.sync[g.index()].preview_scroll_max.max(0.0);
                    let y = tab.preview_scroll_y.unwrap_or(0.0).clamp(0.0, max_scroll);
                    let key = g.md_scroll_key();
                    tx.scroll_to_instant(key, 0.0, y);
                    self.sync[g.index()].preview_scroll_y = y;
                    if let Some(tab) = self.active_tab_in_mut(g) {
                        tab.pending_preview_restore = false;
                    }
                    changed = true;
                }
                continue;
            }
            let Some(line) = tab.pending_scroll else {
                if let Some(anchor) = tab.layout.read_anchor() {
                    if tab.scroll_line != Some(anchor.line) {
                        if let Some(tab) = self.active_tab_in_mut(g) {
                            tab.scroll_line = Some(anchor.line);
                        }
                    }
                }
                continue;
            };
            if tab.layout.snapshot().is_none() {
                continue;
            }
            let key = g.scroll_key();
            let applied = self
                .active_tab_in_mut(g)
                .is_some_and(|tab| tab.layout.scroll_to_anchor(tx, key, SourceAnchor::at_line(line)).is_some());
            if applied {
                if let Some(tab) = self.active_tab_in_mut(g) {
                    tab.pending_scroll = None;
                    tab.scroll_line = Some(line);
                }
                changed = true;
            } else {
                let line_height = (self.font_size * 1.55).round().max(1.0);
                tx.scroll_to_instant(key, 0.0, line as f32 * line_height);
                if let Some(tab) = self.active_tab_in_mut(g) {
                    tab.pending_scroll = None;
                    tab.scroll_line = Some(line);
                }
                changed = true;
            }
        }
        changed
    }

    fn snapshot_prefs(&self) -> Settings {
        Settings {
            font_size: Some(self.font_size),
            sidebar_w: Some(self.sidebar_w),
            sidebar_open: Some(self.sidebar_open),
            sidebar_tab: Some(
                match self.sidebar_tab {
                    SidebarTab::Files => "files",
                    SidebarTab::Search => "search",
                    SidebarTab::Changes => "changes",
                    SidebarTab::Problems => "problems",
                }
                .to_string(),
            ),
            split_ratio: Some(self.split_ratio),
            dark_override: self.dark_override,
            scroll_sync: Some(self.scroll_sync),
            word_wrap: Some(self.word_wrap),
            minimap: Some(self.minimap),
            indent_width: Some(self.indent_width),
            use_tabs: Some(self.use_tabs),
            search_max_files: Some(self.search_max_files),
            search_max_hits: Some(self.search_max_hits),
            auto_save: Some(self.auto_save),
            pull_mode: Some(self.pull_mode.key().to_string()),
            ..Settings::default()
        }
    }

    /// Merges local global-preference changes into prefs.conf and applies preference updates
    /// written by other windows, so every window sees the same authoritative preferences.
    fn sync_preferences(&mut self, path: &Path) -> bool {
        let prefs_path = crate::settings::prefs_path(path);
        let _lock = crate::settings::acquire_file_lock(&prefs_path.with_extension("lock"));
        let prefs_file = Settings::load(&prefs_path);
        let current = self.snapshot_prefs();
        if current != self.synced_prefs {
            let mut merged = self.synced_prefs.clone();
            merged.apply_prefs(&prefs_file);
            let changed = current.prefs_diff(&self.synced_prefs);
            merged.apply_prefs(&changed);
            if merged.save(&prefs_path).is_ok() {
                self.apply_settings(&merged, false);
                self.synced_prefs = merged;
                return true;
            }
            false
        } else {
            let mut disk = self.synced_prefs.clone();
            disk.apply_prefs(&prefs_file);
            if disk != self.synced_prefs {
                self.apply_settings(&disk, false);
                self.synced_prefs = disk;
                return true;
            }
            false
        }
    }

    pub fn snapshot_settings(&self) -> Settings {
        let left = self.group_tabs(GroupId::Left);
        let right = self.group_tabs(GroupId::Right);
        let left_active = self.active_tab_in(GroupId::Left);
        let right_active = self.active_tab_in(GroupId::Right);
        Settings {
            font_size: Some(self.font_size),
            sidebar_w: Some(self.sidebar_w),
            sidebar_open: Some(self.sidebar_open),
            sidebar_tab: Some(
                match self.sidebar_tab {
                    SidebarTab::Files => "files",
                    SidebarTab::Search => "search",
                    SidebarTab::Changes => "changes",
                    SidebarTab::Problems => "problems",
                }
                .to_string(),
            ),
            split_ratio: Some(self.split_ratio),
            dark_override: self.dark_override,
            scroll_sync: Some(self.scroll_sync),
            word_wrap: Some(self.word_wrap),
            minimap: Some(self.minimap),
            indent_width: Some(self.indent_width),
            use_tabs: Some(self.use_tabs),
            search_max_files: Some(self.search_max_files),
            search_max_hits: Some(self.search_max_hits),
            auto_save: Some(self.auto_save),
            pull_mode: Some(self.pull_mode.key().to_string()),
            push_options: Some(self.push_options.clone()),
            open_files: left.iter().map(|t| t.rel.clone()).collect(),
            active_file: left_active.map(|t| t.rel.clone()),
            right_open_files: right.iter().map(|t| t.rel.clone()).collect(),
            right_active_file: right_active.map(|t| t.rel.clone()),
            active_group: Some(
                if self.right.is_some() && self.active_group == GroupId::Right {
                    "right"
                } else {
                    "left"
                }
                .to_string(),
            ),
            root: Some(self.root.to_string_lossy().into_owned()),
            session_saved: Some(true),
            tab_layouts: self.snapshot_tab_layouts(),
            window_placement: self.window_placement.as_ref().and_then(placement_to_string),
        }
    }

    pub fn mark_settings_dirty(&mut self) {
        self.settings_dirty = true;
    }

    /// Writes pending state now. Returns true when state changed from syncing preferences or
    /// flushing data. Called from the periodic poll and by tests.
    fn sync_recent_files(&mut self, path: &Path) -> bool {
        let disk = crate::settings::RecentLists::load(&crate::settings::recent_path(path));
        if disk.files == self.recent_files && disk.folders == self.recent_folders {
            return false;
        }
        self.recent_files = disk.files;
        self.recent_folders = disk.folders;
        true
    }

    fn remember_recent_file(&mut self, abs: &str) {
        if let Some(path) = self.persist_path.clone() {
            let lists = crate::settings::record_recent_file(&path, abs);
            self.recent_files = lists.files;
            self.recent_folders = lists.folders;
        } else {
            let mut lists = crate::settings::RecentLists {
                files: std::mem::take(&mut self.recent_files),
                folders: std::mem::take(&mut self.recent_folders),
            };
            lists.add_file(abs);
            self.recent_files = lists.files;
            self.recent_folders = lists.folders;
        }
    }

    fn remember_recent_folder(&mut self, abs: &str) {
        if let Some(path) = self.persist_path.clone() {
            let lists = crate::settings::record_recent_folder(&path, abs);
            self.recent_files = lists.files;
            self.recent_folders = lists.folders;
        } else {
            let mut lists = crate::settings::RecentLists {
                files: std::mem::take(&mut self.recent_files),
                folders: std::mem::take(&mut self.recent_folders),
            };
            lists.add_folder(abs);
            self.recent_files = lists.files;
            self.recent_folders = lists.folders;
        }
    }

    fn forget_recent(&mut self, path: &str, folder: bool) {
        if let Some(state) = self.persist_path.clone() {
            let lists = crate::settings::update_recent(&state, |lists| {
                if folder {
                    lists.folders.retain(|item| item != path);
                } else {
                    lists.files.retain(|item| item != path);
                }
            });
            self.recent_files = lists.files;
            self.recent_folders = lists.folders;
        } else if folder {
            self.recent_folders.retain(|item| item != path);
        } else {
            self.recent_files.retain(|item| item != path);
        }
    }

    /// Opens a recent file. Files inside the current workspace open in this window; files from
    /// another workspace open a new window rooted at their parent folder.
    pub fn open_recent_file(&mut self, path: &str, tx: &mut Tx) {
        let raw = PathBuf::from(path);
        let abs = std::fs::canonicalize(&raw).unwrap_or(raw);
        if !abs.is_file() {
            self.forget_recent(path, false);
            self.set_status(format!("Recent file no longer exists: {path}"));
            return;
        }
        let canonical = abs.to_string_lossy().into_owned();
        self.remember_recent_file(&canonical);
        if let Ok(rel) = abs.strip_prefix(&self.root) {
            let rel = rel.to_string_lossy().replace('\\', "/");
            if !rel.is_empty() {
                self.open_file(&rel);
                self.focus_editor(tx);
                return;
            }
        }
        let parent = abs.parent().map(Path::to_path_buf);
        let name = abs.file_name().map(|n| n.to_string_lossy().into_owned());
        if let (Some(parent), Some(name)) = (parent, name) {
            self.window_request = Some((parent, Some(name)));
            self.set_status(format!("Opening {path} in a new window…"));
        } else {
            self.set_status(format!("Could not open recent file: {path}"));
        }
    }

    /// Opens a recent folder in a new window (Tinta keeps one workspace per window).
    pub fn open_recent_folder(&mut self, path: &str) {
        let p = PathBuf::from(path);
        if !p.is_dir() {
            self.forget_recent(path, true);
            self.set_status(format!("Recent folder no longer exists: {path}"));
            return;
        }
        let canonical = std::fs::canonicalize(&p).unwrap_or(p);
        let canonical = canonical.to_string_lossy().into_owned();
        self.remember_recent_folder(&canonical);
        if let Err(e) = self.open_folder_in_new_window(&canonical) {
            self.set_status(e);
        }
    }

    pub fn clear_recent(&mut self) {
        if let Some(state) = self.persist_path.clone() {
            let _ = crate::settings::update_recent(&state, |lists| {
                lists.files.clear();
                lists.folders.clear();
            });
        }
        self.recent_files.clear();
        self.recent_folders.clear();
        self.set_status("Cleared recent files and folders");
    }

    pub fn flush_settings(&mut self) -> bool {
        let Some(path) = self.persist_path.clone() else {
            self.settings_dirty = false;
            return false;
        };
        if self.demo {
            return false;
        }
        let mut changed = self.sync_preferences(&path);
        changed |= self.sync_recent_files(&path);
        let layouts = self.snapshot_tab_layouts();
        if !self.settings_dirty && layouts != self.saved_tab_layouts {
            self.settings_dirty = true;
        }
        if !self.settings_dirty {
            return changed;
        }
        let session = self.snapshot_session_settings();
        let root = self.root.to_string_lossy().into_owned();
        let session_path = crate::settings::session_path(&path, &self.window_id, &root);
        let saved = if self.window_id == "main" {
            let state = self.snapshot_settings();
            session.save(&session_path).is_ok() && state.save(&path).is_ok()
        } else {
            // Secondary windows own only their session record; global prefs go to prefs.conf.
            session.save(&session_path).is_ok()
        };
        if saved {
            self.settings_dirty = false;
            self.saved_tab_layouts = layouts;
        }
        changed |= saved;
        changed
    }

    /// Records a native placement sample. Minimized/zero-size/bogus samples are ignored so a
    /// bad reading can never become an unrestorable saved geometry.
    pub fn record_window_placement(&mut self, placement: WindowPlacement) -> bool {
        if placement_guarded(&placement).is_none() {
            return false;
        }
        if self.window_placement == Some(placement) {
            return false;
        }
        self.window_placement = Some(placement);
        self.mark_settings_dirty();
        true
    }

    /// Flushes session/preferences and removes this secondary window from the open-window
    /// registry unless the whole app is quitting (so quitting keeps windows for next launch).
    pub fn handle_window_close(&mut self, quitting: bool) {
        self.flush_settings();
        if self.window_id != "main" && !quitting {
            if let Some(path) = self.persist_path.clone() {
                crate::settings::unregister_window(&path, &self.window_id);
            }
        }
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
        self.staged.len() + self.unstaged.len() + self.conflicts.len()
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
        self.tree_drop_target = None;
        self.tree_drop_copy = false;
        let expanded: Vec<String> = (0..self.tree.visible_len())
            .filter_map(|row| {
                let id = self.tree.visible_id(row)?.to_string();
                (self.tree.get(&id).is_some_and(|n| n.dir) && self.tree.is_expanded(&id))
                    .then_some(id)
            })
            .collect();
        self.files = list_files(&self.root);
        self.folders = list_folders(&self.root);
        self.tree = build_tree_with_dirs(&self.files, &self.folders);
        for id in expanded {
            if self.tree.get(&id).is_some_and(|n| n.dir) {
                self.tree.set_expanded(&id, true);
            }
        }
        if let Some(rel) = self.active_rel() {
            if self.files.iter().any(|f| f == &rel) {
                self.tree.expand_to(&rel);
                self.tree.select(&rel);
            }
        }
        self.apply_tree_filter();
        self.read_branch();
    }

    /// Re-reads clean tabs whose files changed on disk, returning how many were reloaded.
    /// Dirty tabs are never overwritten; they are flagged as conflicting with disk instead.
    pub fn reload_clean_tabs(&mut self) -> usize {
        let mut reloaded = 0usize;
        let mut reloaded_rels: Vec<String> = Vec::new();
        let root = self.root.clone();
        let tabs = self
            .tabs
            .iter_mut()
            .chain(self.right.iter_mut().flat_map(|r| r.tabs.iter_mut()));
        for tab in tabs {
            let abs = root.join(&tab.rel);
            let meta = std::fs::metadata(&abs).ok().and_then(|m| m.modified().ok());
            if meta == tab.mtime {
                if meta.is_none() && !tab.disk_conflict {
                    tab.disk_conflict = true;
                }
                continue;
            }
            if tab.dirty() {
                tab.disk_conflict = true;
                continue;
            }
            match meta {
                None => {
                    tab.mtime = None;
                    tab.disk_conflict = true;
                }
                Some(_) => match read_text_bounded(&abs) {
                    Ok(text) => {
                        tab.mtime = meta;
                        tab.disk_conflict = false;
                        if text != tab.saved {
                            replace_text_preserving_carets(&mut tab.edit, text.clone());
                            tab.saved = text;
                            reloaded += 1;
                            reloaded_rels.push(tab.rel.clone());
                        }
                    }
                    Err(_) => {
                        tab.mtime = meta;
                        tab.disk_conflict = true;
                    }
                },
            }
        }
        if reloaded > 0 {
            self.recompute_all_folds();
            self.signature_cache = None;
            self.sync_find_after_edit();
            self.invalidate_workspace_symbols();
            for rel in &reloaded_rels {
                self.lsp_sync_rel(rel);
            }
        }
        reloaded
    }

    /// Re-scans the tree, git changes, and reloads clean tabs whose files changed on disk.
    pub fn refresh_all(&mut self) {
        if self.git_busy.is_some() {
            self.set_status("Git operation in progress; refresh when it finishes");
            return;
        }
        if self.tree.editing().is_some() {
            self.set_status("Finish or cancel the rename before refreshing");
            return;
        }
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
    pub fn activate_tab_in(&mut self, g: GroupId, i: usize) {
        if !self.active_group_exists(g) || i >= self.group_tabs(g).len() {
            return;
        }
        self.focus_group(g);
        self.activate_tab(i);
    }

    pub fn activate_tab(&mut self, i: usize) {
        self.cancel_auto_completion();
        if i < self.tabs.len() {
            self.active = i;
            self.cancel_hover();
            self.show_changes = false;
            self.show_history = false;
            self.shortcuts_open = false;
            self.tab_menu = None;
            self.reset_scroll_sync();
            self.sync_active_folds();
            self.sync_find_after_edit();
            if let Some(rel) = self.tabs.get(i).map(|t| t.rel.clone()) {
                self.tree.expand_to(&rel);
                self.tree.select(&rel);
            }
            self.reveal_tab = Some((self.active_group, i));
            self.mark_settings_dirty();
        }
    }

    /// Cycles to the next/previous tab in the active group with wrap-around.
    pub fn step_tab(&mut self, delta: i32) -> bool {
        let n = self.group_tabs(self.active_group).len();
        if n == 0 {
            return false;
        }
        let cur = self.group_active(self.active_group) as isize;
        let next = (cur + delta as isize).rem_euclid(n as isize) as usize;
        self.activate_tab_in(self.active_group, next);
        true
    }

    /// Opens a palette listing the active group's open tabs in strip order.
    pub fn open_tabs_palette(&mut self, tx: &mut Tx) {
        if self.group_tabs(self.active_group).is_empty() {
            self.set_status("No open tabs");
            return;
        }
        self.open_palette(PaletteKind::OpenTabs, tx);
    }

    fn poll_reveal_tab(&mut self, tx: &mut Tx) -> bool {
        let Some((g, i)) = self.reveal_tab.take() else { return false };
        let key = match g {
            GroupId::Left => format!("tabs/tab-{i}"),
            GroupId::Right => format!("tabs-1/tab-1-{i}"),
        };
        tx.scroll_into_view(key);
        true
    }

    pub fn open_file(&mut self, rel: &str) {
        self.cancel_auto_completion();
        self.cancel_hover();
        if let Some((g, i)) = self.find_tab(rel) {
            if g != self.active_group {
                self.swap_focus_storage(g);
                self.active_group = g;
            }
            self.active = i;
            self.show_changes = false;
            self.show_history = false;
            self.tab_menu = None;
            let abs = self.root.join(rel).to_string_lossy().into_owned();
            self.remember_recent_file(&abs);
            self.reset_scroll_sync();
            self.sync_active_folds();
            self.sync_find_after_edit();
            self.reveal_tab = Some((self.active_group, i));
            let rel = rel.to_string();
            self.tree.expand_to(&rel);
            self.tree.select(&rel);
            self.mark_settings_dirty();
            return;
        }
        let abs = self.root.join(rel);
        let text = match read_text_bounded(&abs) {
            Ok(t) => t,
            Err(err) => {
                self.set_status(text_read_message(rel, &err));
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
            disk_conflict: false,
            layout: CodeLayoutHandle::new(),
            scroll_line: None,
            pending_scroll: None,
            preview_scroll_y: None,
            pending_preview_restore: false,
        });
        self.active = self.tabs.len() - 1;
        self.show_changes = false;
        self.show_history = false;
        self.status = None;
        self.tab_menu = None;
        self.reset_scroll_sync();
        self.sync_find_after_edit();
        self.reveal_tab = Some((self.active_group, self.active));
        self.tree.expand_to(rel);
        self.tree.select(rel);
        self.sync_active_folds();
        let abs = self.root.join(rel).to_string_lossy().into_owned();
        self.remember_recent_file(&abs);
        self.mark_settings_dirty();
        if self.lsp.is_enabled() {
            let text = self.tabs.last().map(|t| t.edit.text.clone()).unwrap_or_default();
            self.lsp.open_document(rel, &text);
        }
    }

    pub fn request_close_tab_in(&mut self, g: GroupId, idx: usize, tx: &mut Tx) {
        if !self.active_group_exists(g) || idx >= self.group_tabs(g).len() {
            return;
        }
        if g != self.active_group {
            self.focus_group(g);
            self.active = idx;
        }
        self.request_close_tab(idx, tx);
    }

    /// Requests closing a tab. A dirty tab opens a Save / Don't Save / Cancel dialog first.
    pub fn request_close_tab(&mut self, idx: usize, tx: &mut Tx) {
        let Some(tab) = self.tabs.get(idx) else { return };
        if tab.dirty() {
            self.palette = None;
            self.tree_menu = None;
            self.prompt = Some(Prompt {
                kind: PromptKind::CloseTab { index: idx },
                input: TextEdit::new(""),
                error: None,
            });
            tx.focus_when_shown("prompt-card", true);
        } else {
            self.close_tab(idx);
        }
    }

    /// Force-closes a tab without prompting (callers must handle unsaved changes first).
    /// Removes a clean tab by path from either group without adding it to the reopen stack.
    /// Used to drop the rebase todo tab once Git finishes or aborts the rebase.
    fn discard_clean_tab(&mut self, rel: &str) {
        let mut removed = false;
        if let Some(i) = self.tabs.iter().position(|t| t.rel == rel && !t.dirty()) {
            self.tabs.remove(i);
            if self.tabs.is_empty() {
                self.active = 0;
            } else if self.active > i {
                self.active -= 1;
            } else if self.active >= self.tabs.len() {
                self.active = self.tabs.len() - 1;
            }
            removed = true;
        }
        if let Some(r) = &mut self.right {
            if let Some(i) = r.tabs.iter().position(|t| t.rel == rel && !t.dirty()) {
                r.tabs.remove(i);
                if r.tabs.is_empty() {
                    r.active = 0;
                } else if r.active > i {
                    r.active -= 1;
                } else if r.active >= r.tabs.len() {
                    r.active = r.tabs.len() - 1;
                }
                removed = true;
            }
        }
        if removed {
            self.normalize_groups();
            self.reset_scroll_sync();
            self.sync_active_folds();
            self.mark_settings_dirty();
            self.lsp_close_if_unused(rel);
        }
    }

    pub fn close_tab(&mut self, idx: usize) {
        self.cancel_auto_completion();
        if idx >= self.tabs.len() {
            return;
        }
        self.cancel_hover();
        let closing_active = idx == self.active;
        let only_tab = self.tabs.len() == 1;
        let removed = self.tabs.remove(idx);
        let closed_rel = removed.rel.clone();
        if self.lsp_format_pending.as_ref().is_some_and(|p| p.rel == closed_rel) {
            self.cancel_formatting();
        }
        self.closed_tabs.push(ClosedTab {
            rel: removed.rel,
            text: removed.edit.text.clone(),
            saved: removed.saved,
            kind: removed.kind,
            view: removed.view,
            diagram_style: removed.diagram_style,
        });
        while self.closed_tabs.len() > 30 {
            self.closed_tabs.remove(0);
        }
        // Keep the reopen stack bounded in memory as well as count: closed large files should
        // not retain hundreds of MB across many tabs in an idle window.
        const CLOSED_TAB_BYTES: usize = 8 * 1024 * 1024;
        let mut total: usize = self
            .closed_tabs
            .iter()
            .map(|t| t.text.len() + t.saved.len())
            .sum();
        while self.closed_tabs.len() > 1 && total > CLOSED_TAB_BYTES {
            if let Some(old) = self.closed_tabs.first() {
                total = total.saturating_sub(old.text.len() + old.saved.len());
            }
            self.closed_tabs.remove(0);
        }
        let _ = (closing_active, only_tab);
        if self.tabs.is_empty() {
            self.active = 0;
        } else if self.active > idx {
            self.active -= 1;
        } else if self.active >= self.tabs.len() {
            self.active = self.tabs.len() - 1;
        }
        self.normalize_groups();
        if let Some(rel) = self.tabs.get(self.active).map(|t| t.rel.clone()) {
            self.tree.select(&rel);
        }
        if !self.tabs.is_empty() {
            self.reveal_tab = Some((self.active_group, self.active));
        }
        self.reset_scroll_sync();
        self.sync_active_folds();
        self.sync_find_after_edit();
        self.mark_settings_dirty();
        self.lsp_close_if_unused(&closed_rel);
    }

    pub fn tab_drag_begin_in(&mut self, g: GroupId, index: usize) {
        if !self.active_group_exists(g) || index >= self.group_tabs(g).len() {
            return;
        }
        self.focus_group(g);
        self.tab_drag_begin(index);
    }

    /// Starts dragging a tab in the strip (pointer position is tracked through `tab_drag_move`).
    pub fn tab_drag_begin(&mut self, index: usize) {
        if index < self.tabs.len() {
            let step = self.tab_rects[self.active_group.index()]
                .get(index)
                .map(|r| r[2] + 3.0)
                .filter(|w| w.is_finite() && *w > 24.0)
                .unwrap_or(132.0);
            self.tab_drag_step = step;
            self.tab_drag = Some((index, index));
        }
    }

    pub fn tab_drag_move(&mut self, dx: f32) {
        let Some((origin, current)) = self.tab_drag else { return };
        if !dx.is_finite() || self.tabs.is_empty() {
            return;
        }
        let delta = (dx / self.tab_drag_step.max(24.0)).round() as isize;
        let target = (origin as isize + delta).clamp(0, self.tabs.len() as isize - 1) as usize;
        if target == current || target >= self.tabs.len() {
            return;
        }
        let active_rel = self.tabs.get(self.active).map(|t| t.rel.clone());
        let tab = self.tabs.remove(current);
        self.tabs.insert(target, tab);
        if let Some(rel) = active_rel {
            if let Some(pos) = self.tabs.iter().position(|t| t.rel == rel) {
                self.active = pos;
            }
        }
        self.tab_drag = Some((origin, target));
        self.find = None;
        self.mark_settings_dirty();
    }

    pub fn tab_drag_end(&mut self) {
        self.tab_drag = None;
    }

    pub fn reveal_tab_in_explorer_in(&mut self, g: GroupId, index: usize) {
        self.tab_menu = None;
        if !self.active_group_exists(g) || index >= self.group_tabs(g).len() {
            return;
        }
        self.focus_group(g);
        self.activate_tab(index);
        self.sidebar_open = true;
        self.sidebar_tab = SidebarTab::Files;
        if let Some(rel) = self.active_rel() {
            self.tree.expand_to(&rel);
            self.tree.select(&rel);
        }
        self.mark_settings_dirty();
    }

    /// Selects the tab for `index` and reveals its file in the Explorer tree.
    #[allow(dead_code)]
    pub fn reveal_tab_in_explorer(&mut self, index: usize) {
        self.reveal_tab_in_explorer_in(self.active_group, index);
    }

    #[allow(dead_code)]
    pub fn close_other_tabs_in(&mut self, g: GroupId) {
        self.focus_group(g);
        self.close_other_tabs();
    }

    pub fn close_other_tabs(&mut self) {
        if self.tabs.is_empty() {
            return;
        }
        if self
            .tabs
            .iter()
            .enumerate()
            .any(|(i, t)| i != self.active && t.dirty())
        {
            self.set_status("Save or close other unsaved files before closing them");
            return;
        }
        let keep = self.tabs[self.active].rel.clone();
        let mut i = self.tabs.len();
        while i > 0 {
            i -= 1;
            if i != self.active {
                self.close_tab(i);
            }
        }
        if let Some(pos) = self.tabs.iter().position(|t| t.rel == keep) {
            self.active = pos;
        }
        self.find = None;
        self.mark_settings_dirty();
    }

    /// Restores the most recently closed tab with its in-memory text (including unsaved edits).
    pub fn reopen_closed_tab(&mut self, tx: &mut Tx) {
        let Some(closed) = self.closed_tabs.pop() else {
            self.set_status("No closed tabs to reopen");
            return;
        };
        if let Some((g, i)) = self.find_tab(&closed.rel) {
            self.focus_group(g);
            self.activate_tab(i);
            self.focus_editor(tx);
            return;
        }
        let abs = self.root.join(&closed.rel);
        let mtime = std::fs::metadata(&abs).ok().and_then(|m| m.modified().ok());
        let was_clean = closed.text == closed.saved;
        let (text, saved, disk_conflict) = match read_text_bounded(&abs) {
            Ok(disk) if was_clean => (disk.clone(), disk, false),
            Ok(disk) => {
                let conflict = disk != closed.saved;
                (closed.text, closed.saved, conflict)
            }
            Err(_) => (closed.text, closed.saved, true),
        };
        self.tabs.push(Tab {
            rel: closed.rel,
            edit: TextEdit::new(text),
            saved,
            kind: closed.kind,
            view: closed.view,
            diagram_style: closed.diagram_style,
            mtime,
            disk_conflict,
            layout: CodeLayoutHandle::new(),
            scroll_line: None,
            pending_scroll: None,
            preview_scroll_y: None,
            pending_preview_restore: false,
        });
        self.active = self.tabs.len() - 1;
        self.show_changes = false;
        self.find = None;
        let rel = self.tabs[self.active].rel.clone();
        self.reveal_tab = Some((self.active_group, self.active));
        self.tree.select(&rel);
        self.reset_scroll_sync();
        self.sync_active_folds();
        self.mark_settings_dirty();
        if self.lsp.is_enabled() {
            let text = self.tabs[self.active].edit.text.clone();
            self.lsp.open_document(&rel, &text);
        }
        self.focus_editor(tx);
    }

    fn refresh_blame_after_save(&mut self, saved_rels: &[String]) {
        if !self.show_history || self.git_pane_tab != GitPaneTab::Blame {
            return;
        }
        let active_rel = self.active_tab().map(|t| t.rel.clone());
        if let Some(rel) = active_rel {
            if saved_rels.iter().any(|r| r == &rel) {
                self.load_blame();
            }
        }
    }

    fn write_tab(&mut self, idx: usize) -> Result<String, String> {
        let root = self.root.clone();
        let Some(tab) = self.tabs.get_mut(idx) else {
            return Err("No such tab".to_string());
        };
        write_tab_to_disk(&root, tab)
    }

    pub fn save_active(&mut self) -> bool {
        if self.show_changes {
            return false;
        }
        match self.write_tab(self.active) {
            Ok(rel) => {
                self.lsp_save_rel(&rel);
                self.set_status(format!("Saved {rel}"));
                let _ = self.git_sig_update();
                let saved = vec![rel];
                self.refresh_blame_after_save(&saved);
                true
            }
            Err(e) => {
                self.set_status(e);
                false
            }
        }
    }

    /// Saves every dirty tab in both groups, reporting the first failure (if any).
    pub fn save_all(&mut self) -> bool {
        let root = self.root.clone();
        let tabs = self
            .tabs
            .iter_mut()
            .chain(self.right.iter_mut().flat_map(|r| r.tabs.iter_mut()))
            .filter(|t| t.dirty());
        let mut saved = 0usize;
        let mut first_err = None;
        let mut saved_rels = Vec::new();
        for tab in tabs {
            match write_tab_to_disk(&root, tab) {
                Ok(_) => {
                    saved += 1;
                    saved_rels.push(tab.rel.clone());
                }
                Err(e) => {
                    if first_err.is_none() {
                        first_err = Some(e);
                    }
                }
            }
        }
        for rel in &saved_rels {
            self.lsp_save_rel(rel);
        }
        if !saved_rels.is_empty() {
            self.refresh_blame_after_save(&saved_rels);
        }
        if saved == 0 && first_err.is_none() {
            self.set_status("No unsaved files");
            return true;
        }
        if let Some(e) = first_err {
            self.set_status(e);
            false
        } else {
            self.set_status(format!("Saved {saved} file{}", if saved == 1 { "" } else { "s" }));
            let _ = self.git_sig_update();
            true
        }
    }

    /// Toggles debounced auto-save for dirty buffer tabs and persists the preference.
    pub fn toggle_auto_save(&mut self) {
        self.auto_save = !self.auto_save;
        self.auto_save_due = None;
        self.auto_save_paused = false;
        self.mark_settings_dirty();
        self.set_status(if self.auto_save {
            "Auto save enabled (saves after 1s idle)"
        } else {
            "Auto save disabled"
        });
    }

    /// Called when the editor content changes: restarts the auto-save idle timer.
    pub fn note_edit(&mut self, tx: &mut Tx) {
        if !self.auto_save || self.demo {
            return;
        }
        self.auto_save_paused = false;
        self.signature_cache = None;
        let due = tx.clock() + AUTO_SAVE_DELAY;
        self.auto_save_due = Some(due);
        tx.wake_at_key(AUTO_SAVE_WAKE, due);
    }

    fn auto_save_dirty(&mut self) -> bool {
        let root = self.root.clone();
        let mut saved = 0usize;
        let mut skipped = 0usize;
        let mut first_err = None;
        let mut saved_rels = Vec::new();
        {
            let tabs = self
                .tabs
                .iter_mut()
                .chain(self.right.iter_mut().flat_map(|r| r.tabs.iter_mut()));
            for tab in tabs {
                if !tab.dirty() {
                    continue;
                }
                if tab.disk_conflict {
                    skipped += 1;
                    continue;
                }
                // Close the window between an external edit/delete and the next poll scan: do
                // not silently overwrite an externally changed file or recreate a deleted one.
                let abs = root.join(&tab.rel);
                let current_mtime = match std::fs::metadata(&abs) {
                    Ok(meta) => Some(meta.modified().ok()).flatten(),
                    Err(_) => None,
                };
                if current_mtime.is_none()
                    || tab.mtime.is_some_and(|saved_mtime| current_mtime != Some(saved_mtime))
                {
                    tab.disk_conflict = true;
                    skipped += 1;
                    continue;
                }
                match write_tab_to_disk(&root, tab) {
                    Ok(_) => {
                        saved += 1;
                        saved_rels.push(tab.rel.clone());
                    }
                    Err(e) => {
                        if first_err.is_none() {
                            first_err = Some(e);
                        }
                    }
                }
            }
        }
        for rel in &saved_rels {
            self.lsp_save_rel(rel);
        }
        if !saved_rels.is_empty() {
            self.refresh_blame_after_save(&saved_rels);
        }
        let mut changed = false;
        if saved > 0 {
            self.set_status(format!(
                "Auto-saved {saved} file{}",
                if saved == 1 { "" } else { "s" }
            ));
            let _ = self.git_sig_update();
            changed = true;
        }
        if let Some(e) = first_err {
            self.set_status(e);
            self.auto_save_paused = true;
            changed = true;
        } else if skipped > 0 {
            self.set_status(format!(
                "Auto-save skipped {skipped} conflicting file{}",
                if skipped == 1 { "" } else { "s" }
            ));
            self.auto_save_paused = true;
            changed = true;
        }
        changed
    }

    fn poll_auto_save(&mut self, now: f64, tx: &mut Tx) -> bool {
        if !self.auto_save || self.demo {
            self.auto_save_due = None;
            return false;
        }
        if !self.any_tab_dirty() {
            self.auto_save_due = None;
            return false;
        }
        if self.auto_save_paused || self.prompt.is_some() || self.git_busy.is_some() {
            return false;
        }
        match self.auto_save_due {
            None => {
                let due = now + AUTO_SAVE_DELAY;
                self.auto_save_due = Some(due);
                tx.wake_at_key(AUTO_SAVE_WAKE, due);
                false
            }
            Some(due) if now + 1e-9 >= due => {
                self.auto_save_due = None;
                self.auto_save_dirty()
            }
            _ => false,
        }
    }

    pub fn open_save_as_prompt(&mut self, tx: &mut Tx) {
        if self.show_changes {
            return;
        }
        let Some(tab) = self.tabs.get(self.active) else { return };
        let rel = tab.rel.clone();
        let mut input = TextEdit::new(rel.clone());
        input.focused = true;
        input.set_selection(0, rel.len());
        self.open_prompt(Prompt { kind: PromptKind::SaveAs, input, error: None }, tx);
    }

    pub fn reload_active(&mut self) {
        if self.show_changes {
            return;
        }
        if self.tabs.get(self.active).is_some_and(|t| t.dirty()) {
            self.set_status("Save or undo your changes before reloading from disk");
            return;
        }
        let root = self.root.clone();
        let rel = self.tabs.get(self.active).map(|t| t.rel.clone());
        let mut reloaded = false;
        let msg = {
            let Some(tab) = self.tabs.get_mut(self.active) else { return };
            let abs = root.join(&tab.rel);
            let rel_name = tab.rel.clone();
            match read_text_bounded(&abs) {
                Ok(text) => {
                    replace_text_preserving_carets(&mut tab.edit, text.clone());
                    tab.saved = text;
                    tab.mtime = std::fs::metadata(&abs).ok().and_then(|m| m.modified().ok());
                    tab.disk_conflict = false;
                    reloaded = true;
                    format!("Reloaded {rel_name} from disk")
                }
                Err(err) => {
                    tab.disk_conflict = true;
                    text_read_message(&rel_name, &err)
                }
            }
        };
        self.sync_active_folds();
        self.signature_cache = None;
        if reloaded {
            if let Some(rel) = rel.as_deref() {
                self.lsp_sync_rel(rel);
            }
            self.sync_find_after_edit();
            self.invalidate_workspace_symbols();
        }
        self.set_status(msg);
    }

    pub fn set_status(&mut self, msg: impl Into<String>) {
        self.status = Some((msg.into(), Instant::now()));
    }

    pub fn toggle_changes(&mut self) {
        self.show_changes = !self.show_changes;
        if self.show_changes {
            self.mark_settings_dirty();
            self.show_history = false;
            self.sidebar_open = true;
            self.sidebar_tab = SidebarTab::Changes;
            self.palette = None;
            self.find = None;
            self.shortcuts_open = false;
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
        self.mark_settings_dirty();
        self.show_history = false;
        self.sidebar_open = true;
        self.sidebar_tab = SidebarTab::Changes;
        self.palette = None;
        self.find = None;
        self.shortcuts_open = false;
        self.change_filter = None;
        if !self.demo && self.git_busy.is_none() {
            self.rebuild_changes();
        } else {
            self.apply_change_filter();
        }
        self.reset_scroll_sync();
    }

    /// Opens the diff for one Source Control row: staged rows show index vs HEAD, unstaged rows
    /// show worktree vs index.
    pub fn open_change(&mut self, rel: &str, staged: bool) {
        self.show_changes = true;
        self.mark_settings_dirty();
        self.show_history = false;
        self.sidebar_open = true;
        self.sidebar_tab = SidebarTab::Changes;
        self.palette = None;
        self.find = None;
        self.shortcuts_open = false;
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

    /// Requests a new independent window for this workspace (or a specific workspace-relative file).
    pub fn open_new_window(&mut self, rel: Option<String>) {
        let target = match rel {
            Some(rel) => self.root.join(&rel),
            None => self.root.clone(),
        };
        let (root, open_rel) = if target.is_file() {
            let parent = target.parent().map(PathBuf::from).unwrap_or_else(|| self.root.clone());
            let name = target.file_name().map(|n| n.to_string_lossy().into_owned());
            (parent, name)
        } else {
            (target, None)
        };
        self.window_request = Some((root, open_rel));
        self.set_status("Opening new window…");
    }

    pub fn open_path_in_new_window(&mut self, rel: &str) {
        self.open_new_window(Some(rel.to_string()));
    }

    pub fn open_active_in_new_window(&mut self) {
        let rel = self.tabs.get(self.active).map(|t| t.rel.clone());
        self.open_new_window(rel);
    }

    pub fn reveal_in_file_manager(&mut self, rel: &str) {
        let abs = self.root.join(rel);
        let is_dir = rel.is_empty() || abs.is_dir();
        let (program, args, shown) = reveal_command(&abs, is_dir);
        match std::process::Command::new(&program).args(&args).spawn() {
            Ok(_) => self.set_status(format!("Revealed {shown}")),
            Err(e) => self.set_status(format!("Could not reveal {shown}: {e}")),
        }
    }

    pub fn copy_path(&mut self, rel: &str, absolute: bool, tx: &mut Tx) {
        let text = if absolute {
            self.root.join(rel).display().to_string()
        } else if rel.is_empty() {
            ".".to_string()
        } else {
            rel.to_string()
        };
        tx.copy(text.clone());
        self.set_status(format!(
            "Copied {} path: {text}",
            if absolute { "absolute" } else { "relative" }
        ));
    }

    pub fn reveal_active_in_file_manager(&mut self) {
        let rel = self.tabs.get(self.active).map(|t| t.rel.clone()).unwrap_or_default();
        self.reveal_in_file_manager(&rel);
    }

    pub fn copy_active_path(&mut self, absolute: bool, tx: &mut Tx) {
        let rel = self.tabs.get(self.active).map(|t| t.rel.clone()).unwrap_or_default();
        self.copy_path(&rel, absolute, tx);
    }

    /// Opens the commit history pane and reloads the log.
    pub fn show_history_view(&mut self) {
        if let Some(busy) = self.git_busy.clone() {
            self.set_status(format!("Git busy: {busy}"));
            return;
        }
        self.show_history = true;
        self.git_pane_tab = GitPaneTab::History;
        self.show_changes = false;
        self.palette = None;
        self.find = None;
        self.shortcuts_open = false;
        self.tab_menu = None;
        self.tree_menu = None;
        self.load_history();
    }

    /// Opens the blame view for the active tab inside the Git pane.
    pub fn show_blame_view(&mut self) {
        if let Some(busy) = self.git_busy.clone() {
            self.set_status(format!("Git busy: {busy}"));
            return;
        }
        if !self.is_git {
            self.set_status("This folder is not a git repository");
            return;
        }
        self.show_history = true;
        self.git_pane_tab = GitPaneTab::Blame;
        self.show_changes = false;
        self.palette = None;
        self.find = None;
        self.shortcuts_open = false;
        self.tab_menu = None;
        self.tree_menu = None;
        self.load_blame();
    }

    pub fn set_git_pane_tab(&mut self, tab: GitPaneTab) {
        if self.git_pane_tab == tab && self.show_history {
            return;
        }
        self.git_pane_tab = tab;
        self.show_history = true;
        match tab {
            GitPaneTab::History => self.load_history(),
            GitPaneTab::Blame => self.load_blame(),
        }
    }

    pub fn refresh_git_pane(&mut self) {
        match self.git_pane_tab {
            GitPaneTab::History => self.load_history(),
            GitPaneTab::Blame => self.load_blame(),
        }
    }

    pub fn close_history_view(&mut self) {
        self.show_history = false;
        if self.tabs.get(self.active).is_some() && !self.show_changes {
            self.set_status("Closed history");
        }
    }

    /// Loads `git blame --line-porcelain` for the active tab, asynchronously when a waker is wired.
    pub fn load_blame(&mut self) {
        self.blame_gen = self.blame_gen.wrapping_add(1);
        let generation = self.blame_gen;
        let Some(tab) = self.active_tab() else {
            self.blame = None;
            return;
        };
        let rel = tab.rel.clone();
        if self.demo {
            if self.blame.as_ref().is_none_or(|b| b.rel != rel) {
                self.blame = None;
            }
            return;
        }
        if !self.is_git {
            self.blame = None;
            return;
        }
        if let Some(waker) = self.git_waker.clone() {
            self.blame = Some(BlameState { rel: rel.clone(), lines: Vec::new(), loading: true, error: None });
            let root = self.root.clone();
            let sender = self.blame_tx.clone();
            let worker_rel = rel.clone();
            let spawned = std::thread::Builder::new()
                .name("tinta-blame".into())
                .spawn(move || {
                    let result = git_run(&root, &["blame", "--line-porcelain", "--", &worker_rel])
                        .map(|out| parse_blame_porcelain(&out));
                    if sender.send(BlameOutcome { generation, rel: worker_rel, result }).is_ok() {
                        waker();
                    }
                });
            if spawned.is_ok() {
                return;
            }
        }
        let result = git_run(&self.root, &["blame", "--line-porcelain", "--", &rel])
            .map(|out| parse_blame_porcelain(&out));
        match result {
            Ok(lines) => {
                self.blame = Some(BlameState { rel, lines, loading: false, error: None });
            }
            Err(e) => {
                self.blame = Some(BlameState {
                    rel,
                    lines: Vec::new(),
                    loading: false,
                    error: Some(e),
                });
            }
        }
    }

    fn drain_blame_results(&mut self) -> bool {
        let mut changed = false;
        while let Ok(out) = self.blame_rx.try_recv() {
            if out.generation != self.blame_gen {
                continue;
            }
            let matches_active = self.active_tab().is_some_and(|t| t.rel == out.rel);
            if !matches_active {
                continue;
            }
            self.blame = Some(match out.result {
                Ok(lines) => BlameState { rel: out.rel, lines, loading: false, error: None },
                Err(e) => BlameState { rel: out.rel, lines: Vec::new(), loading: false, error: Some(e) },
            });
            changed = true;
        }
        changed
    }

    /// Opens the file at a blame row's line and returns to the editor.
    pub fn open_blame_line(&mut self, index: usize, tx: &mut Tx) -> bool {
        let Some(blame) = self.blame.as_ref() else { return false };
        let Some(line) = blame.lines.get(index).cloned() else { return false };
        let rel = blame.rel.clone();
        self.show_history = false;
        self.open_file(&rel);
        if self.active_tab().map(|t| t.rel.as_str()) != Some(rel.as_str()) {
            return false;
        }
        self.go_to_line(line.line, 1, tx);
        self.set_status(format!("{} {} · {} · {}", line.short, line.author, line.date, line.summary));
        true
    }

    pub fn load_history(&mut self) {
        self.history_gen = self.history_gen.wrapping_add(1);
        let generation = self.history_gen;
        self.history_loading = false;
        self.history_more_loading = false;
        self.history_patch_gen = self.history_patch_gen.wrapping_add(1);
        self.history_patch_loading = false;
        if self.demo {
            let selected_hash = self
                .history_selected
                .and_then(|i| self.history.get(i).map(|c| c.hash.clone()));
            self.revalidate_history_selection(selected_hash);
            return;
        }
        if !self.is_git {
            self.history.clear();
            self.history_has_more = false;
            self.revalidate_history_selection(None);
            return;
        }
        let selected_hash = self
            .history_selected
            .and_then(|i| self.history.get(i).map(|c| c.hash.clone()));
        if let Some(waker) = self.git_waker.clone() {
            self.history_loading = true;
            self.history_error = None;
            let root = self.root.clone();
            let sender = self.git_info_tx.clone();
            let spawned = std::thread::Builder::new()
                .name("tinta-history".into())
                .spawn(move || {
                    let result = git_log_page(&root, 0, HISTORY_PAGE_SIZE);
                    if sender
                        .send(GitInfoDone::History {
                            generation,
                            append: false,
                            skip: 0,
                            result,
                        })
                        .is_ok()
                    {
                        waker();
                    }
                });
            if spawned.is_ok() {
                return;
            }
            self.history_loading = false;
        }
        match git_log_page(&self.root, 0, HISTORY_PAGE_SIZE) {
            Ok(page) => {
                self.history = page.commits;
                self.history_has_more = page.has_more;
                self.history_error = None;
                self.revalidate_history_selection(selected_hash);
            }
            Err(e) => {
                self.history.clear();
                self.history_has_more = false;
                self.history_selected = None;
                self.history_file_selected = None;
                self.history_diff = DiffState::new(Vec::new());
                self.history_error = Some(e.clone());
                self.set_status(format!("Could not load commit history: {e}"));
            }
        }
    }

    /// Loads the next page of older commits, appending them to the history list.
    pub fn load_more_history(&mut self) {
        if self.demo
            || !self.is_git
            || !self.history_has_more
            || self.history_loading
            || self.history_more_loading
        {
            return;
        }
        self.history_gen = self.history_gen.wrapping_add(1);
        let generation = self.history_gen;
        let skip = self.history.len();
        if let Some(waker) = self.git_waker.clone() {
            self.history_more_loading = true;
            let root = self.root.clone();
            let sender = self.git_info_tx.clone();
            let spawned = std::thread::Builder::new()
                .name("tinta-history-more".into())
                .spawn(move || {
                    let result = git_log_page(&root, skip, HISTORY_PAGE_SIZE);
                    if sender
                        .send(GitInfoDone::History {
                            generation,
                            append: true,
                            skip,
                            result,
                        })
                        .is_ok()
                    {
                        waker();
                    }
                });
            if spawned.is_ok() {
                return;
            }
            self.history_more_loading = false;
        }
        match git_log_page(&self.root, skip, HISTORY_PAGE_SIZE) {
            Ok(page) => {
                self.history.extend(page.commits);
                self.history_has_more = page.has_more;
            }
            Err(e) => self.set_status(format!("Could not load more commits: {e}")),
        }
    }

    fn revalidate_history_selection(&mut self, selected_hash: Option<String>) {
        let idx = selected_hash
            .and_then(|hash| self.history.iter().position(|c| c.hash == hash))
            .or_else(|| (!self.history.is_empty()).then_some(0));
        if let Some(idx) = idx {
            self.select_history_commit(idx);
        } else {
            self.history_selected = None;
            self.history_file_selected = None;
            self.history_error = None;
            self.history_diff = DiffState::new(Vec::new());
        }
    }

    /// Loads the selected commit's first-parent patch into the read-only history diff view.
    pub fn select_history_commit(&mut self, idx: usize) {
        let Some(commit) = self.history.get(idx).cloned() else { return };
        self.history_selected = Some(idx);
        self.history_file_selected = None;
        self.history_error = None;
        self.history_patch_gen = self.history_patch_gen.wrapping_add(1);
        let generation = self.history_patch_gen;
        self.history_patch_loading = false;
        if self.demo {
            let files = match idx {
                0 => self.diff_staged.clone(),
                1 => self.diff_unstaged.clone(),
                _ => self.diff_all.clone(),
            };
            self.history_diff = DiffState::new(files);
            self.history_diff.set_mode(self.diff_mode);
            return;
        }
        if let Some(waker) = self.git_waker.clone() {
            self.history_patch_loading = true;
            self.history_diff = DiffState::new(Vec::new());
            let root = self.root.clone();
            let sender = self.git_info_tx.clone();
            let hash = commit.hash.clone();
            let worker_hash = commit.hash.clone();
            let spawned = std::thread::Builder::new()
                .name("tinta-commit-diff".into())
                .spawn(move || {
                    let result = commit_patch(&root, &worker_hash);
                    if sender
                        .send(GitInfoDone::Patch {
                            generation,
                            hash,
                            result,
                        })
                        .is_ok()
                    {
                        waker();
                    }
                });
            if spawned.is_ok() {
                return;
            }
            self.history_patch_loading = false;
        }
        match commit_patch(&self.root, &commit.hash) {
            Ok(patch) => {
                self.history_diff = DiffState::new(rune_kit::diff::parse(&patch));
                self.history_diff.set_mode(self.diff_mode);
            }
            Err(e) => {
                self.history_diff = DiffState::new(Vec::new());
                self.history_error = Some(e.clone());
                self.set_status(format!("Could not load commit {}: {e}", commit.short));
            }
        }
    }

    pub fn set_sidebar_tab(&mut self, tab: SidebarTab) {
        self.sidebar_tab = tab;
        if tab != SidebarTab::Files {
            self.tree_menu = None;
        }
        if tab == SidebarTab::Changes && self.is_git {
            self.git_sig_update();
        }
        self.mark_settings_dirty();
    }

    // ---- resizable sidebar ----

    pub fn sidebar_drag_begin(&mut self) {
        self.sidebar_drag_from = self.sidebar_w;
    }

    pub fn sidebar_drag_to(&mut self, dx: f32) {
        if dx.is_finite() {
            self.sidebar_w = (self.sidebar_drag_from + dx).clamp(SIDEBAR_MIN, SIDEBAR_MAX);
            self.mark_settings_dirty();
        }
    }

    pub fn reset_sidebar_width(&mut self) {
        self.sidebar_w = SIDEBAR_DEFAULT;
        self.mark_settings_dirty();
    }

    pub fn split_drag_begin(&mut self) {
        self.split_drag_from = self.split_ratio;
    }

    pub fn split_drag_to(&mut self, dx: f32) {
        if !dx.is_finite() {
            return;
        }
        let width = (self.split_width.get() - 8.0).max(1.0);
        self.split_ratio = (self.split_drag_from + dx / width).clamp(SPLIT_MIN, SPLIT_MAX);
        self.mark_settings_dirty();
    }

    pub fn reset_split_ratio(&mut self) {
        self.split_ratio = SPLIT_DEFAULT;
        self.mark_settings_dirty();
    }

    pub fn toggle_sidebar(&mut self) {
        self.sidebar_open = !self.sidebar_open;
        self.mark_settings_dirty();
    }

    pub fn toggle_theme(&mut self, dark_now: bool) {
        self.dark_override = Some(!dark_now);
        self.mark_settings_dirty();
    }

    pub fn toggle_scroll_sync(&mut self) {
        self.scroll_sync = !self.scroll_sync;
        self.set_status(if self.scroll_sync {
            "Markdown scroll sync on"
        } else {
            "Markdown scroll sync off"
        });
        if self.scroll_sync {
            self.reset_scroll_sync_in(GroupId::Left);
            self.reset_scroll_sync_in(GroupId::Right);
        }
        self.mark_settings_dirty();
    }

    /// Adds the next occurrence of the selection/caret word as an extra multi-caret.
    pub fn add_next_occurrence(&mut self) -> bool {
        let Some(tab) = self.tabs.get_mut(self.active) else { return false };
        let changed = tab.edit.add_next_occurrence();
        if changed {
            self.set_status("Added next occurrence · Esc clears extra carets");
        } else {
            self.set_status("No further occurrence");
        }
        changed
    }

    /// Adds a caret one logical line above the primary caret (multi-cursor).
    pub fn add_caret_above(&mut self) -> bool {
        let Some(tab) = self.tabs.get_mut(self.active) else { return false };
        tab.edit.add_caret_above(None)
    }

    /// Adds a caret one logical line below the primary caret (multi-cursor).
    pub fn add_caret_below(&mut self) -> bool {
        let Some(tab) = self.tabs.get_mut(self.active) else { return false };
        tab.edit.add_caret_below(None)
    }

    pub fn clear_extra_carets(&mut self) -> bool {
        let Some(tab) = self.tabs.get_mut(self.active) else { return false };
        tab.edit.clear_extra_carets()
    }

    fn after_editor_command(&mut self, tx: &mut Tx) {
        self.sync_find_after_edit();
        self.sync_active_folds();
        self.lsp_document_changed(self.active_group);
        self.note_edit(tx);
    }

    /// Toggles line comments on every line touched by each caret/selection.
    pub fn toggle_line_comment(&mut self, tx: &mut Tx) -> bool {
        let Some(tab) = self.active_tab_mut() else { return false };
        let rel = tab.rel.clone();
        let kind = tab.kind;
        let Some(style) = comment_style_for(&rel, kind) else {
            self.set_status("No line comment for this file type");
            return false;
        };
        let changed = toggle_comment_in_edit(&mut tab.edit, style);
        if changed {
            self.after_editor_command(tx);
            self.set_status("Toggled line comment");
        }
        changed
    }

    fn move_lines(&mut self, dir: i32, tx: &mut Tx) -> bool {
        let Some(tab) = self.active_tab_mut() else { return false };
        let changed = move_lines_in_edit(&mut tab.edit, dir);
        if changed {
            self.after_editor_command(tx);
            self.set_status(if dir < 0 { "Moved line up" } else { "Moved line down" });
        }
        changed
    }

    pub fn move_line_up(&mut self, tx: &mut Tx) -> bool {
        self.move_lines(-1, tx)
    }

    pub fn move_line_down(&mut self, tx: &mut Tx) -> bool {
        self.move_lines(1, tx)
    }

    fn copy_lines(&mut self, dir: i32, tx: &mut Tx) -> bool {
        let Some(tab) = self.active_tab_mut() else { return false };
        let changed = duplicate_lines_in_edit(&mut tab.edit, dir);
        if changed {
            self.after_editor_command(tx);
            self.set_status(if dir < 0 { "Copied line up" } else { "Copied line down" });
        }
        changed
    }

    pub fn copy_line_up(&mut self, tx: &mut Tx) -> bool {
        self.copy_lines(-1, tx)
    }

    pub fn copy_line_down(&mut self, tx: &mut Tx) -> bool {
        self.copy_lines(1, tx)
    }

    pub fn delete_line(&mut self, tx: &mut Tx) -> bool {
        let Some(tab) = self.active_tab_mut() else { return false };
        let changed = delete_lines_in_edit(&mut tab.edit);
        if changed {
            self.after_editor_command(tx);
            self.set_status("Deleted line");
        }
        changed
    }

    /// Recomputes active-tab folds, preserving the collapsed state of matching ranges.
    pub fn sync_active_folds(&mut self) {
        let Some(tab) = self.tabs.get(self.active) else { return };
        let rel = tab.rel.clone();
        let mut new = compute_folds(&tab.edit.text, tab.kind);
        if let Some(prev) = self.folds.get(&rel) {
            for f in &mut new {
                if let Some(p) = prev
                    .iter()
                    .find(|p| p.start_line == f.start_line && p.end_line == f.end_line)
                {
                    f.collapsed = p.collapsed;
                }
            }
        }
        self.folds.insert(rel, new);
        self.sync_preview_anchors();
    }

    pub fn recompute_all_folds(&mut self) {
        let tabs: Vec<(String, String, DocKind)> = self
            .tabs
            .iter()
            .chain(self.right.iter().flat_map(|r| r.tabs.iter()))
            .map(|t| (t.rel.clone(), t.edit.text.clone(), t.kind))
            .collect();
        for (rel, text, kind) in tabs {
            let mut new = compute_folds(&text, kind);
            if let Some(prev) = self.folds.get(&rel) {
                for f in &mut new {
                    if let Some(p) = prev
                        .iter()
                        .find(|p| p.start_line == f.start_line && p.end_line == f.end_line)
                    {
                        f.collapsed = p.collapsed;
                    }
                }
            }
            self.folds.insert(rel, new);
        }
        self.sync_preview_anchors_in(GroupId::Left);
        self.sync_preview_anchors_in(GroupId::Right);
    }

    pub fn sync_folds_in(&mut self, g: GroupId) {
        let Some(tab) = self.active_tab_in(g) else { return };
        let rel = tab.rel.clone();
        let mut new = compute_folds(&tab.edit.text, tab.kind);
        if let Some(prev) = self.folds.get(&rel) {
            for f in &mut new {
                if let Some(p) = prev
                    .iter()
                    .find(|p| p.start_line == f.start_line && p.end_line == f.end_line)
                {
                    f.collapsed = p.collapsed;
                }
            }
        }
        self.folds.insert(rel, new);
        self.sync_preview_anchors_in(g);
    }

    pub fn toggle_fold_in(&mut self, g: GroupId, start_line: usize) {
        let Some(tab) = self.active_tab_in(g) else { return };
        let rel = tab.rel.clone();
        if let Some(list) = self.folds.get_mut(&rel) {
            toggle_fold_range(list, start_line);
        }
    }

    #[allow(dead_code)] // used by tests/public API
    pub fn toggle_fold(&mut self, start_line: usize) {
        self.toggle_fold_in(self.active_group, start_line);
    }

    pub fn fold_all(&mut self, collapsed: bool) {
        let Some(tab) = self.tabs.get(self.active) else { return };
        let rel = tab.rel.clone();
        if let Some(list) = self.folds.get_mut(&rel) {
            for f in list.iter_mut() {
                f.collapsed = collapsed;
            }
        }
        self.mark_settings_dirty();
        self.set_status(if collapsed { "Folded all ranges" } else { "Unfolded all ranges" });
    }

    /// 0-based line containing the primary caret in the active tab.
    pub fn caret_line(&self) -> usize {
        let Some(tab) = self.tabs.get(self.active) else { return 0 };
        let off = tab.edit.carets().first().map(|c| c.focus).unwrap_or(0).min(tab.edit.text.len());
        tab.edit.text[..off].bytes().filter(|b| *b == b'\n').count()
    }

    /// Collapses or expands the innermost fold range containing the caret. For folding, prefers
    /// the innermost expanded range so repeated presses fold outward; unfolding targets the
    /// innermost collapsed range.
    pub fn fold_at_caret(&mut self, collapse: bool) -> bool {
        let Some(tab) = self.tabs.get(self.active) else { return false };
        let line = self.caret_line();
        let rel = tab.rel.clone();
        let Some(list) = self.folds.get_mut(&rel) else { return false };
        let containing = |list: &[FoldRange]| {
            list.iter()
                .filter(|f| f.start_line <= line && line <= f.end_line)
                .count()
        };
        let pick = if collapse {
            list.iter()
                .enumerate()
                .filter(|(_, f)| f.start_line <= line && line <= f.end_line && !f.collapsed)
                .max_by_key(|(_, f)| f.start_line)
                .map(|(i, _)| i)
        } else {
            list.iter()
                .enumerate()
                .filter(|(_, f)| f.start_line <= line && line <= f.end_line && f.collapsed)
                .max_by_key(|(_, f)| f.start_line)
                .map(|(i, _)| i)
        };
        let Some(idx) = pick else {
            let msg = if containing(list) == 0 {
                "No fold range at caret"
            } else if collapse {
                "Already folded at caret"
            } else {
                "Nothing collapsed at caret"
            };
            self.set_status(msg);
            return false;
        };
        list[idx].collapsed = collapse;
        let start = list[idx].start_line;
        self.mark_settings_dirty();
        self.set_status(format!(
            "{} at line {}",
            if collapse { "Folded" } else { "Unfolded" },
            start + 1
        ));
        true
    }

    pub fn toggle_word_wrap(&mut self) {
        self.word_wrap = !self.word_wrap;
        self.set_status(if self.word_wrap { "Word wrap on" } else { "Word wrap off" });
        self.mark_settings_dirty();
    }

    pub fn toggle_indent_tabs(&mut self) {
        self.use_tabs = !self.use_tabs;
        self.mark_settings_dirty();
        self.set_status(self.indent_status());
    }

    pub fn set_indent_width(&mut self, width: u32) {
        self.indent_width = width.clamp(1, 16);
        self.mark_settings_dirty();
        self.set_status(self.indent_status());
    }

    fn indent_status(&self) -> String {
        if self.use_tabs {
            format!("Indentation: Tabs (width {})", self.indent_width)
        } else {
            format!("Indentation: Spaces ({})", self.indent_width)
        }
    }

    /// Converts the active buffer between LF and CRLF in one undo step, preserving the caret's
    /// line and column. Mixed files normalize to LF first; files with no line breaks are left alone.
    pub fn toggle_line_endings(&mut self, tx: &mut Tx) -> bool {
        let Some(tab) = self.active_tab_mut() else { return false };
        let text = tab.edit.text.clone();
        let has_crlf = text.contains("\r\n");
        let converted = if has_crlf {
            text.replace("\r\n", "\n")
        } else if text.contains('\n') {
            text.replace('\n', "\r\n")
        } else {
            self.set_status("File has no line breaks to convert");
            return false;
        };
        if converted == text {
            return false;
        }
        let carets = tab.edit.carets();
        let mapped = map_carets_via_lines(&carets, &text, &converted, |_end, line, col| (line, col));
        apply_text_with_carets(&mut tab.edit, converted, mapped);
        self.after_editor_command(tx);
        self.set_status(if has_crlf {
            "Converted line endings to LF"
        } else {
            "Converted line endings to CRLF"
        });
        true
    }

    pub(crate) fn minimap_ui(
        &self,
        g: GroupId,
    ) -> Option<(&Live<[f32; 2]>, &Cell<MinimapMetrics>)> {
        self.minimap.then(|| {
            (
                &self.minimap_offsets[g.index()],
                &self.minimap_metrics[g.index()],
            )
        })
    }

    pub fn toggle_minimap(&mut self) {
        self.minimap = !self.minimap;
        self.set_status(if self.minimap { "Minimap shown" } else { "Minimap hidden" });
        self.mark_settings_dirty();
    }

    /// Jumps the group's editor so the document fraction clicked/dragged on the minimap is
    /// centred in the viewport. Uses the settled layout snapshot when available.
    pub fn scroll_editor_from_minimap(
        &mut self,
        g: GroupId,
        fraction: f32,
        viewport_h: f32,
        tx: &mut Tx,
    ) -> bool {
        if !fraction.is_finite() {
            return false;
        }
        let fraction = fraction.clamp(0.0, 1.0);
        let Some(tab) = self.active_tab_in_mut(g) else { return false; };
        let Some(snapshot) = tab.layout.snapshot() else { return false; };
        let pad = 16.0f32;
        let total = snapshot.total_height().max(1.0);
        let content_h = total + pad;
        let viewport = viewport_h.max(1.0);
        let max_scroll = (content_h - viewport).max(0.0);
        let target_content_y = fraction * content_h;
        let scroll_y = (target_content_y - viewport * 0.5).clamp(0.0, max_scroll);
        let anchor_y = (scroll_y + viewport * 0.5).clamp(0.0, total);
        let mut anchor = snapshot.anchor_at_text_y(anchor_y);
        anchor.pixel_offset = viewport * 0.5;
        let key = g.scroll_key();
        if tab.layout.scroll_to_anchor(tx, key, anchor).is_none() {
            tx.scroll_to_instant(key, 0.0, scroll_y);
        }
        self.sync_minimap_offset(g);
        true
    }

    fn sync_minimap_offset(&mut self, g: GroupId) {
        let metrics = self.minimap_metrics[g.index()].get();
        if metrics.scale <= 0.0 || metrics.content_px <= 0.0 {
            return;
        }
        let Some(scroll) = self
            .active_tab_in(g)
            .map(|tab| tab.layout.scroll_offset()[1].clamp(0.0, metrics.max_scroll))
        else {
            return;
        };
        let max_y = (metrics.content_px - metrics.vp_h).max(0.0);
        let y = (scroll * metrics.scale).clamp(0.0, max_y);
        let _ = self.minimap_offsets[g.index()].set([0.0, y]);
    }

    /// Keeps the minimap viewport thumb in sync with CodeEditor scroll offsets through a live
    /// offset binding, without rebuilding the full view on every animated scroll frame.
    fn poll_minimap_scroll(&mut self) -> bool {
        if !self.minimap || self.show_changes || self.show_history {
            return false;
        }
        for g in [GroupId::Left, GroupId::Right] {
            self.sync_minimap_offset(g);
        }
        false
    }

    pub fn reset_scroll_sync(&mut self) {
        self.reset_scroll_sync_in(self.active_group);
    }

    pub fn reset_scroll_sync_in(&mut self, g: GroupId) {
        self.sync[g.index()] = ScrollSyncState::default();
    }

    /// Rebuilds the transparent line-highlight keys for the focused Markdown tab.
    pub fn sync_preview_anchors(&mut self) {
        self.sync_preview_anchors_in(self.active_group);
    }

    pub fn sync_preview_anchors_in(&mut self, g: GroupId) {
        let Some(tab) = self.active_tab_in(g) else {
            let st = &mut self.sync[g.index()];
            st.preview_line_keys.clear();
            st.preview_anchors_rel.clear();
            return;
        };
        if tab.kind != DocKind::Markdown {
            let st = &mut self.sync[g.index()];
            st.preview_line_keys.clear();
            st.preview_anchors_rel.clear();
            return;
        }
        let keys: Vec<(usize, String)> = markdown_line_anchors_g(&tab.edit.text, g)
            .into_iter()
            .map(|(line, _, key)| (line, key))
            .collect();
        let rel = tab.rel.clone();
        let st = &mut self.sync[g.index()];
        st.preview_line_keys = keys;
        st.preview_anchors_rel = rel;
    }

    fn update_preview_lines(&mut self, g: GroupId, tx: &mut Tx) {
        let Some(tab) = self.active_tab_in(g) else { return };
        if tab.kind != DocKind::Markdown || self.sync[g.index()].preview_anchors_rel != tab.rel {
            self.sync_preview_anchors_in(g);
            return;
        }
        if self.sync[g.index()].preview_line_keys.is_empty() {
            return;
        }
        let keys: Vec<String> =
            self.sync[g.index()].preview_line_keys.iter().map(|(_, key)| key.clone()).collect();
        let viewport = g.md_scroll_key();
        tx.read_highlights_after_layout(viewport, keys, move |s: &mut App, batch, tx| {
            let offset_y = batch.scroll_offset[1];
            let st = &mut s.sync[g.index()];
            let mut lines: Vec<(usize, Vec<(f32, f32)>)> = Vec::new();
            for ((line, _), hl) in st.preview_line_keys.iter().zip(batch.highlights.iter()) {
                let Some(hl) = hl else { continue };
                let mut rows: Vec<(f32, f32)> = hl
                    .lines
                    .iter()
                    .filter(|r| r[3] > 0.5)
                    .map(|r| {
                        let top = r[1] + offset_y;
                        (top, top + r[3])
                    })
                    .collect();
                if rows.is_empty() {
                    let rect = hl.content_rect(batch.scroll_offset);
                    if rect[3] > 0.5 {
                        rows.push((rect[1], rect[1] + rect[3]));
                    }
                }
                if rows.is_empty() {
                    continue;
                }
                rows.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
                lines.push((*line, rows));
            }
            lines.sort_by_key(|l| l.0);
            if let Some(top) = lines
                .iter()
                .flat_map(|(_, rows)| rows.iter().map(|r| r.0))
                .fold(None, |acc: Option<f32>, v| Some(acc.map_or(v, |a| a.min(v))))
            {
                for (_, rows) in &mut lines {
                    for r in rows {
                        r.0 -= top;
                        r.1 -= top;
                    }
                }
            }
            if lines != st.preview_line_blocks {
                st.preview_line_blocks = lines;
            }
            tx.live_only();
        });
    }

    fn line_anchor_top(blocks: &[(usize, Vec<(f32, f32)>)], idx: usize) -> f32 {
        blocks[idx]
            .1
            .iter()
            .map(|r| r.0)
            .fold(f32::INFINITY, f32::min)
    }

    /// Preview content Y for a 0-based source line using line-level highlights, interpolating
    /// across blank/unmapped lines and clipping to the first/last anchored line.
    fn preview_y_for_line(&self, g: GroupId, line: usize) -> Option<f32> {
        let blocks = &self.sync[g.index()].preview_line_blocks;
        if blocks.is_empty() {
            return None;
        }
        if let Some(idx) = blocks.iter().position(|(l, _)| *l == line) {
            return Some(Self::line_anchor_top(blocks, idx));
        }
        let prev = blocks.iter().rposition(|(l, _)| *l < line);
        let next = blocks.iter().position(|(l, _)| *l > line);
        match (prev, next) {
            (Some(p), Some(n)) => {
                let (pl, nl) = (blocks[p].0, blocks[n].0);
                let (pt, nt) = (Self::line_anchor_top(blocks, p), Self::line_anchor_top(blocks, n));
                let span = (nl - pl).max(1) as f32;
                let frac = (line - pl) as f32 / span;
                Some(pt + frac * (nt - pt))
            }
            // Beyond the capped line-anchor window: let the preview block/ratio fallback map it.
            (Some(_), None) => None,
            (None, Some(_)) => None,
            (None, None) => None,
        }
    }

    fn source_line_for_preview_y(&self, g: GroupId, y: f32) -> Option<usize> {
        let blocks = &self.sync[g.index()].preview_line_blocks;
        let mut spans: Vec<(f32, f32, usize)> = Vec::new();
        for (line, rows) in blocks {
            for &(top, bottom) in rows {
                spans.push((top, bottom, *line));
            }
        }
        if spans.is_empty() {
            return None;
        }
        spans.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
        // Inside a rendered visual row (including wrapped rows and table cells).
        if let Some(&(_, _, line)) = spans.iter().find(|(top, bottom, _)| *top <= y && y <= *bottom) {
            return Some(line);
        }
        // In a gap between rows: interpolate by source line between surrounding anchors.
        let prev = spans.iter().rposition(|(top, _, _)| *top <= y);
        let next = spans.iter().position(|(top, _, _)| *top > y);
        match (prev, next) {
            (Some(p), Some(n)) => {
                let (pt, _, pl) = spans[p];
                let (nt, _, nl) = spans[n];
                if pl == nl {
                    return Some(pl);
                }
                if nt - pt <= 0.5 {
                    return Some(pl);
                }
                let frac = ((y - pt) / (nt - pt)).clamp(0.0, 1.0);
                let line_span = (nl.saturating_sub(pl)).max(1) as f32;
                Some(pl + (frac * line_span).round() as usize)
            }
            (Some(_), None) => None,
            (None, Some(_)) => None,
            (None, None) => None,
        }
    }

    fn update_preview_blocks(&mut self, g: GroupId, tx: &mut Tx) {
        let viewport_key = g.md_scroll_key();
        let preview_key = g.md_preview_key();
        let block_prefix = match g {
            GroupId::Left => "md-l",
            GroupId::Right => "md-l1-",
        };
        tx.read_elements(move |s: &mut App, els, _tx| {
            let Some(vp) = els
                .iter()
                .find(|e| !e.exiting && e.key.as_deref() == Some(viewport_key))
            else {
                s.sync[g.index()].preview_blocks.clear();
                return;
            };
            let vp_top = vp.rect[1] + vp.scrolled[1];
            let mut blocks: Vec<(usize, f32, f32)> = Vec::new();
            for e in els.iter().filter(|e| !e.exiting && !e.virtual_extent) {
                let Some(key) = e.key.as_deref() else { continue };
                let Some(rest) = key.strip_prefix(block_prefix) else { continue };
                let Ok(line) = rest.parse::<usize>() else { continue };
                if !e.path.split('/').any(|seg| seg == preview_key) {
                    continue;
                }
                let rel_y = (e.rect[1] + e.scrolled[1]) - vp_top;
                blocks.push((line, rel_y, e.rect[3].max(1.0)));
            }
            blocks.sort_by_key(|b| b.0);
            if let Some(top) = blocks.first().map(|b| b.1) {
                for b in &mut blocks {
                    b.1 -= top;
                }
            }
            s.sync[g.index()].preview_blocks = blocks;
        });
    }

    #[allow(dead_code)] // used by headless integration tests
    pub fn preview_block_count(&self) -> usize {
        self.sync[self.active_group.index()].preview_blocks.len()
    }

    #[allow(dead_code)] // used by tests/public API
    pub fn preview_line_anchor_count(&self) -> usize {
        self.sync[self.active_group.index()].preview_line_blocks.len()
    }

    fn line_span_for_block(&self, g: GroupId, index: usize) -> usize {
        let blocks = &self.sync[g.index()].preview_blocks;
        let tab_lines = self
            .active_tab_in(g)
            .map(|t| t.edit.text.split('\n').count().max(1))
            .unwrap_or(1);
        let start = blocks[index].0;
        let next = blocks.get(index + 1).map(|b| b.0).unwrap_or(tab_lines);
        next.saturating_sub(start).max(1)
    }

    pub fn is_markdown_split(&self, g: GroupId) -> bool {
        !self.show_changes
            && !self.show_history
            && self
                .active_tab_in(g)
                .is_some_and(|t| t.kind == DocKind::Markdown && t.view == ViewMode::Split)
    }

    fn sync_line_bounds(&self, g: GroupId) -> Option<(usize, usize)> {
        let tab = self.active_tab_in(g)?;
        let lines = tab.edit.text.split('\n').count().max(1);
        // Progress is measured across top-line positions (0 … last line). This is stable
        // regardless of folds/wrapping and maps the end of the preview to the end of the file.
        Some(((lines - 1).max(1), lines))
    }

    /// Scroll callback for a Markdown preview viewport. Preview scrolls drive that group's editor;
    /// editor changes are mirrored back from `poll_scroll_sync`, so programmatic callbacks are
    /// ignored to avoid feedback loops.
    pub fn on_preview_scroll(&mut self, g: GroupId, pos: ScrollPos, tx: &mut Tx) {
        {
            let st = &mut self.sync[g.index()];
            st.preview_scroll_y = pos.offset[1];
            st.preview_scroll_max = pos.max[1];
            st.preview_max_known = true;
        }
        if !matches!(pos.source, ScrollSource::None) {
            if let Some(tab) = self.active_tab_in_mut(g) {
                tab.preview_scroll_y = Some(pos.offset[1]);
            }
        }
        match pos.source {
            ScrollSource::None => {
                // Fresh layout/mount: align the preview to wherever the editor currently is.
                self.sync[g.index()].last_sync_editor_line = None;
            }
            ScrollSource::Direct | ScrollSource::Momentum => {
                if !self.scroll_sync || !self.is_markdown_split(g) || pos.max[1] <= 0.0 {
                    return;
                }
                let max_scroll = pos.max[1];
                let blocks = self.sync[g.index()].preview_blocks.clone();
                let target = if let Some(line) =
                    self.source_line_for_preview_y(g, pos.offset[1].max(0.0))
                {
                    line
                } else if !blocks.is_empty() {
                    let y = pos.offset[1].max(0.0);
                    let i = blocks.iter().rposition(|b| b.1 <= y).unwrap_or(0);
                    let (start, top, height) = blocks[i];
                    let span = self.line_span_for_block(g, i) as f32;
                    let within = ((y - top) / height.max(1.0)).clamp(0.0, 1.0);
                    (start as f32 + within * span).round() as usize
                } else {
                    let Some((max_top, _)) = self.sync_line_bounds(g) else { return };
                    let ratio = (pos.offset[1] / max_scroll).clamp(0.0, 1.0);
                    (ratio * max_top as f32).round() as usize
                };
                let scroll_key = g.scroll_key();
                let Some(tab) = self.active_tab_in_mut(g) else { return };
                let anchor = SourceAnchor::at_line(target);
                if tab.layout.scroll_to_anchor(tx, scroll_key, anchor).is_none() {
                    let line_height = (self.font_size * 1.55).round().max(1.0);
                    tx.scroll_to_instant(scroll_key, 0.0, target as f32 * line_height);
                }
                let st = &mut self.sync[g.index()];
                st.last_sync_editor_line = Some(target);
                st.sync_guard_line = Some(target);
            }
            _ => {}
        }
    }

    fn mirror_editor_to_preview(&mut self, g: GroupId, tx: &mut Tx) -> bool {
        let max_scroll = self.sync[g.index()].preview_scroll_max;
        if !self.scroll_sync || !self.is_markdown_split(g) || max_scroll <= 0.0 {
            return false;
        }
        let Some(tab) = self.active_tab_in(g) else { return false };
        let Some(anchor) = tab.layout.read_anchor() else { return false };
        if self.sync[g.index()].sync_guard_line.take().is_some() {
            // A preview-driven scroll requested this editor update. Accept whatever anchor the
            // editor clamped to (top/bottom edge, short document) instead of mirroring it back
            // to the preview, which would snap the preview to the stale position.
            self.sync[g.index()].last_sync_editor_line = Some(anchor.line);
            return false;
        }
        if self.sync[g.index()].last_sync_editor_line == Some(anchor.line) {
            return false;
        }
        let blocks = self.sync[g.index()].preview_blocks.clone();
        let target_y = if let Some(y) = self.preview_y_for_line(g, anchor.line) {
            y.clamp(0.0, max_scroll)
        } else if !blocks.is_empty() {
            let i = blocks.iter().rposition(|b| b.0 <= anchor.line).unwrap_or(0);
            let (start, top, height) = blocks[i];
            let span = self.line_span_for_block(g, i) as f32;
            let within = ((anchor.line.saturating_sub(start)) as f32 / span).clamp(0.0, 1.0);
            (top + within * height).clamp(0.0, max_scroll)
        } else {
            let Some((max_top, _)) = self.sync_line_bounds(g) else { return false };
            let progress = (anchor.line.min(max_top) as f32 / max_top as f32).clamp(0.0, 1.0);
            progress * max_scroll
        };
        tx.scroll_to_y(g.md_scroll_key(), target_y);
        self.sync[g.index()].last_sync_editor_line = Some(anchor.line);
        true
    }

    /// Mirrors editor scrolling into each split Markdown preview (called every frame from `poll`).
    fn poll_scroll_sync(&mut self, tx: &mut Tx) -> bool {
        if !self.scroll_sync {
            return false;
        }
        let mut changed = false;
        let groups: Vec<GroupId> = match &self.right {
            Some(_) => vec![GroupId::Left, GroupId::Right],
            None => vec![GroupId::Left],
        };
        for g in groups {
            if !self.is_markdown_split(g) {
                // Preview-only tabs have no split sync, but still need the viewport measured
                // once after a tab switch so their saved preview offset can be restored.
                if self.active_tab_in(g).is_some_and(|t| {
                    t.view == ViewMode::Preview && t.pending_preview_restore
                }) && !self.sync[g.index()].preview_max_known
                {
                    let key = g.md_scroll_key();
                    tx.read_scroll_offset(
                        key,
                        move |s: &mut App, pos: Option<ScrollPos>, _tx: &mut Tx| {
                            if let Some(pos) = pos {
                                let st = &mut s.sync[g.index()];
                                st.preview_scroll_max = pos.max[1];
                                st.preview_scroll_y = pos.offset[1];
                                st.preview_max_known = true;
                            }
                        },
                    );
                }
                continue;
            }
            self.update_preview_blocks(g, tx);
            self.update_preview_lines(g, tx);
            if self.sync[g.index()].preview_scroll_max <= 0.0 {
                // Layout observers can be quiet until the first user scroll in headless/initial
                // frames, so read the viewport's range directly and seed the preview maximum.
                let key = g.md_scroll_key();
                tx.read_scroll_offset(key, move |s: &mut App, pos: Option<ScrollPos>, tx: &mut Tx| {
                    if let Some(pos) = pos {
                        let st = &mut s.sync[g.index()];
                        st.preview_scroll_max = pos.max[1];
                        st.preview_scroll_y = pos.offset[1];
                        st.preview_max_known = true;
                        if st.preview_scroll_max > 0.0 {
                            s.mirror_editor_to_preview(g, tx);
                        }
                    }
                });
            } else if self.mirror_editor_to_preview(g, tx) {
                changed = true;
            }
        }
        changed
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
        self.mark_settings_dirty();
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
                if let Err(e) = ensure_no_symlink_path(&self.root, &out_rel) {
                    self.set_status(format!("Export failed: {e}"));
                    return false;
                }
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
        self.open_find_with_replace(false, tx);
    }

    pub fn open_replace(&mut self, tx: &mut Tx) {
        self.open_find_with_replace(true, tx);
    }

    fn open_find_with_replace(&mut self, show_replace: bool, tx: &mut Tx) {
        if self.show_changes {
            return;
        }
        let Some(tab) = self.tabs.get_mut(self.active) else { return };
        if tab.view == ViewMode::Preview {
            tab.view = ViewMode::Split;
        }
        self.tab_menu = None;
        self.tree_menu = None;
        if let Some(f) = &mut self.find {
            if show_replace {
                f.show_replace = true;
                f.replace.focused = true;
                f.query.focused = false;
                self.prompt = None;
                self.palette = None;
                tx.focus_when_shown("replace-input", true);
            } else {
                f.query.focused = true;
                f.replace.focused = false;
                let len = f.query.text.len();
                f.query.set_selection(0, len);
                self.prompt = None;
                self.palette = None;
                tx.focus_when_shown("find-input", true);
            }
            return;
        }
        let selection = tab.edit.selected().to_string();
        let seed = (!selection.is_empty()
            && !selection.contains('\n')
            && !selection.contains('\r')
            && selection.chars().count() <= 200)
            .then_some(selection)
            .unwrap_or_default();
        let seeded = !seed.is_empty();
        let mut query = TextEdit::new(seed);
        query.focused = true;
        self.find = Some(FindState::new(query, None, show_replace));
        self.prompt = None;
        self.palette = None;
        if seeded {
            self.update_find(tx);
        }
        tx.focus_when_shown("find-input", true);
    }

    pub fn close_find(&mut self, tx: &mut Tx) {
        self.find = None;
        if !self.show_changes && self.tabs.get(self.active).is_some() {
            self.focus_editor(tx);
        } else {
            tx.blur();
        }
    }

    /// Refreshes find match offsets after the editor buffer changes (typing, paste, undo, redo)
    /// without moving the caret or stealing focus from the editor.
    pub fn sync_find_after_edit(&mut self) {
        let text = self.tabs.get(self.active).map(|tab| tab.edit.text.clone());
        let Some(f) = self.find.as_mut() else { return };
        let Some(text) = text else {
            f.matches.clear();
            f.error = None;
            f.index = 0;
            return;
        };
        let old_index = f.index;
        match find_matches_with(&text, &f.query.text, f.opts()) {
            Ok(matches) => {
                f.matches = matches;
                f.error = None;
                f.index = old_index.min(f.matches.len().saturating_sub(1));
            }
            Err(e) => {
                f.matches.clear();
                f.error = Some(e);
                f.index = 0;
            }
        }
    }

    /// Recomputes matches for the active tab's text and selects the first one.
    pub fn update_find(&mut self, tx: &mut Tx) {
        let Some(tab) = self.tabs.get(self.active) else { return };
        let text = tab.edit.text.clone();
        let Some(f) = self.find.as_mut() else { return };
        match find_matches_with(&text, &f.query.text, f.opts()) {
            Ok(matches) => {
                f.matches = matches;
                f.error = None;
            }
            Err(e) => {
                f.matches.clear();
                f.error = Some(e);
            }
        }
        f.index = 0;
        self.jump_to_find_match(tx);
    }

    pub fn toggle_find_case(&mut self, tx: &mut Tx) {
        if let Some(f) = &mut self.find {
            f.match_case = !f.match_case;
        }
        self.update_find(tx);
    }

    pub fn toggle_find_whole_word(&mut self, tx: &mut Tx) {
        if let Some(f) = &mut self.find {
            f.whole_word = !f.whole_word;
        }
        self.update_find(tx);
    }

    pub fn toggle_find_regex(&mut self, tx: &mut Tx) {
        if let Some(f) = &mut self.find {
            f.regex = !f.regex;
        }
        self.update_find(tx);
    }

    pub fn set_find_replace_shown(&mut self, show: bool, tx: &mut Tx) {
        if let Some(f) = &mut self.find {
            f.show_replace = show;
        }
        if show {
            tx.focus_when_shown("replace-input", true);
        }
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

    fn recompute_find_at(&mut self, prefer_byte: Option<usize>) {
        let Some(tab) = self.tabs.get(self.active) else { return };
        let text = tab.edit.text.clone();
        let Some(f) = &mut self.find else { return };
        match find_matches_with(&text, &f.query.text, f.opts()) {
            Ok(matches) => {
                f.matches = matches;
                f.error = None;
            }
            Err(e) => {
                f.matches.clear();
                f.error = Some(e);
                f.index = 0;
                return;
            }
        }
        if f.matches.is_empty() {
            f.index = 0;
        } else if let Some(at) = prefer_byte {
            f.index = f.matches.iter().position(|&(a, _)| a >= at).unwrap_or(0);
        } else {
            f.index = f.index.min(f.matches.len() - 1);
        }
    }

    /// Replaces the currently selected match and advances to the next one. Undoable in one step.
    pub fn replace_current(&mut self, tx: &mut Tx) -> bool {
        let Some(f) = self.find.as_ref() else { return false };
        let Some(&(start, end)) = f.matches.get(f.index) else {
            self.set_status("No matches to replace");
            return false;
        };
        let query = f.query.text.clone();
        let opts = f.opts();
        let template = f.replace.text.clone();
        let Some(tab) = self.tabs.get(self.active) else { return false };
        let len = tab.edit.text.len();
        let (start, end) = (start.min(len), end.min(len));
        let replacement = match expand_replacement(&tab.edit.text, &query, opts, start, end, &template) {
            Ok(r) => r,
            Err(e) => {
                self.set_status(format!("Replace failed: {e}"));
                return false;
            }
        };
        let Some(tab) = self.tabs.get_mut(self.active) else { return false };
        tab.edit.undo_group(|edit| {
            edit.set_selection(start, end);
            edit.insert(&replacement);
        });
        let next_at = start + replacement.len();
        self.recompute_find_at(Some(next_at));
        self.sync_active_folds();
        self.jump_to_find_match(tx);
        self.lsp_document_changed(self.active_group);
        self.invalidate_workspace_symbols();
        tx.focus_when_shown("replace-input", true);
        true
    }

    /// Replaces every current match in one undo step. Returns how many were replaced.
    pub fn replace_all(&mut self, tx: &mut Tx) -> usize {
        let Some(f) = self.find.as_ref() else { return 0 };
        let matches = f.matches.clone();
        if matches.is_empty() {
            self.set_status("No matches to replace");
            return 0;
        }
        let query = f.query.text.clone();
        let opts = f.opts();
        let template = f.replace.text.clone();
        let count = matches.len();
        let Some(tab) = self.tabs.get(self.active) else { return 0 };
        let original = tab.edit.text.clone();
        if opts.regex {
            let replaced = match replace_all_regex(&original, &query, opts, &template) {
                Ok(r) => r,
                Err(e) => {
                    self.set_status(format!("Replace failed: {e}"));
                    return 0;
                }
            };
            let Some(tab) = self.tabs.get_mut(self.active) else { return 0 };
            tab.edit.undo_group(|edit| {
                edit.set_selection(0, original.len());
                edit.insert(&replaced);
            });
        } else {
            let Some(tab) = self.tabs.get_mut(self.active) else { return 0 };
            tab.edit.undo_group(|edit| {
                for &(start, end) in matches.iter().rev() {
                    let len = edit.text.len();
                    edit.set_selection(start.min(len), end.min(len));
                    edit.insert(&template);
                }
            });
        }
        self.recompute_find_at(None);
        self.sync_active_folds();
        self.jump_to_find_match(tx);
        self.lsp_document_changed(self.active_group);
        self.invalidate_workspace_symbols();
        self.set_status(format!("Replaced {count} occurrence{}", if count == 1 { "" } else { "s" }));
        tx.focus_when_shown("replace-input", true);
        count
    }

    /// Opens the go-to-line prompt (`line` or `line:column`).
    pub fn open_goto_line_prompt(&mut self, tx: &mut Tx) {
        if self.show_changes || self.tabs.get(self.active).is_none() {
            return;
        }
        let mut input = TextEdit::new("");
        input.focused = true;
        self.open_prompt(Prompt { kind: PromptKind::GoToLine, input, error: None }, tx);
    }

    // ---- navigation history ----

    /// Current caret location, or `None` when no editor tab is active.
    pub fn current_nav_point(&self) -> Option<NavPoint> {
        let tab = self.active_tab_in(self.active_group)?;
        Some(NavPoint {
            group: self.active_group,
            rel: tab.rel.clone(),
            offset: tab.edit.focus.min(tab.edit.text.len()),
        })
    }

    fn commit_nav_jump(&mut self, origin: Option<NavPoint>) {
        let Some(from) = origin else { return };
        let Some(to) = self.current_nav_point() else { return };
        if from == to {
            return;
        }
        self.nav_back.push(from);
        if self.nav_back.len() > 100 {
            self.nav_back.remove(0);
        }
        self.nav_forward.clear();
    }

    fn restore_nav_point(&mut self, p: NavPoint, tx: &mut Tx) -> bool {
        let mut group = p.group;
        if group == GroupId::Right && self.right.is_none() {
            group = GroupId::Left;
        }
        let in_group = self.group_tabs(group).iter().position(|t| t.rel == p.rel);
        if let Some(i) = in_group {
            self.activate_tab_in(group, i);
        } else {
            if self.active_group != GroupId::Left {
                self.focus_group(GroupId::Left);
            }
            self.open_file(&p.rel);
        }
        let g = self.active_group;
        let Some(tab) = self.active_tab_in_mut(g) else { return false };
        if tab.rel != p.rel {
            return false;
        }
        let len = tab.edit.text.len();
        let mut off = p.offset.min(len);
        while off > 0 && !tab.edit.text.is_char_boundary(off) {
            off -= 1;
        }
        tab.edit.set_caret(off);
        let line = tab.edit.text[..off].bytes().filter(|b| *b == b'\n').count();
        let anchor = SourceAnchor::at_line(line.saturating_sub(2));
        let key = g.scroll_key();
        if tab.layout.scroll_to_anchor(tx, key, anchor).is_none() {
            let line_height = (self.font_size * 1.55).round().max(1.0);
            tx.scroll_to_instant(key, 0.0, (line as f32 * line_height).max(0.0));
        }
        self.focus_editor(tx);
        self.set_status(format!("{}:{}", p.rel, line + 1));
        true
    }

    /// Returns to the previous navigation location (LSP jump, symbol, search hit, diagnostic).
    pub fn navigate_back(&mut self, tx: &mut Tx) -> bool {
        loop {
            let Some(prev) = self.nav_back.pop() else {
                self.set_status("No previous location");
                return false;
            };
            let current = self.current_nav_point();
            if self.restore_nav_point(prev, tx) {
                if let Some(cur) = current {
                    self.nav_forward.push(cur);
                }
                return true;
            }
        }
    }

    /// Moves forward to the location you came back from.
    pub fn navigate_forward(&mut self, tx: &mut Tx) -> bool {
        loop {
            let Some(next) = self.nav_forward.pop() else {
                self.set_status("No next location");
                return false;
            };
            let current = self.current_nav_point();
            if self.restore_nav_point(next, tx) {
                if let Some(cur) = current {
                    self.nav_back.push(cur);
                }
                return true;
            }
        }
    }

    // ---- language server integration (diagnostics, completion, quick fixes) ----

    /// Wires the run-loop waker into the language-server manager.
    pub fn set_lsp_waker(&mut self, waker: Waker) {
        self.lsp.set_waker(waker);
    }

    /// Enables auto-starting installed language servers and opens every currently open tab.
    pub fn enable_lsp(&mut self) {
        self.lsp.set_enabled(true);
        let mut seen = HashSet::new();
        let docs: Vec<(String, String)> = self
            .tabs
            .iter()
            .chain(self.right.iter().flat_map(|r| r.tabs.iter()))
            .filter(|t| seen.insert(t.rel.clone()))
            .map(|t| (t.rel.clone(), t.edit.text.clone()))
            .collect();
        for (rel, text) in docs {
            self.lsp.open_document(&rel, &text);
        }
    }

    pub fn lsp_enabled(&self) -> bool {
        self.lsp.is_enabled()
    }

    #[allow(dead_code)] // used by tests and explicit language-server configuration
    pub fn set_lsp_server_override(&mut self, language: &str, program: &str, args: &[&str]) {
        self.lsp.set_server_override(
            language,
            program.to_string(),
            args.iter().map(|s| s.to_string()).collect(),
        );
    }

    /// Sends the focused group's buffer to its language server if enabled.
    pub fn lsp_document_changed(&mut self, g: GroupId) {
        if self.lsp_completion_pending.is_some() {
            self.lsp_completion_token = self.lsp_completion_token.wrapping_add(1);
            self.lsp_completion_pending = None;
        }
        if self.lsp_quickfix_pending.is_some() {
            self.lsp_quickfix_token = self.lsp_quickfix_token.wrapping_add(1);
            self.lsp_quickfix_pending = None;
            self.lsp_code_action_organize = false;
            self.lsp_code_action_source = false;
        }
        if self.hover.is_some() || self.hover_pending.is_some() || self.hover_due.is_some() {
            self.cancel_hover();
        }
        if self.lsp_rename_prepare_pending.is_some() || self.lsp_rename_pending.is_some() {
            self.lsp_rename_token = self.lsp_rename_token.wrapping_add(1);
            self.lsp_rename_prepare_pending = None;
            self.lsp_rename_pending = None;
        }
        self.cancel_formatting();
        if self.show_changes || self.show_history || self.demo || !self.lsp.is_enabled() {
            return;
        }
        let (idx, tabs) = if g == self.active_group {
            (self.active, &self.tabs)
        } else {
            match &self.right {
                Some(r) => (r.active, &r.tabs),
                None => return,
            }
        };
        let Some(tab) = tabs.get(idx.min(tabs.len().saturating_sub(1))) else { return };
        if lsp::LspManager::language_for_rel(&tab.rel).is_none() {
            return;
        }
        self.lsp.change_document(&tab.rel, &tab.edit.text);
    }

    fn lsp_save_rel(&mut self, rel: &str) {
        if !self.lsp.is_enabled() {
            return;
        }
        let text = self
            .tabs
            .iter()
            .chain(self.right.iter().flat_map(|r| r.tabs.iter()))
            .find(|t| t.rel == rel)
            .map(|t| t.edit.text.clone());
        if let Some(text) = text {
            self.lsp.save_document(rel, Some(&text));
        }
    }

    fn lsp_close_if_unused(&mut self, rel: &str) {
        let still_open = self
            .tabs
            .iter()
            .chain(self.right.iter().flat_map(|r| r.tabs.iter()))
            .any(|t| t.rel == rel);
        if !still_open {
            self.lsp.close_document(rel);
        }
    }

    fn lsp_sync_rel(&mut self, rel: &str) {
        if !self.lsp.is_enabled() {
            return;
        }
        let text = self
            .tabs
            .iter()
            .chain(self.right.iter().flat_map(|r| r.tabs.iter()))
            .find(|t| t.rel == rel)
            .map(|t| t.edit.text.clone());
        if let Some(text) = text {
            self.lsp.change_document(rel, &text);
        }
    }

    /// Total errors, warnings and information/hint diagnostics across the workspace.
    pub fn diagnostic_counts(&self) -> (usize, usize, usize) {
        let mut errors = 0;
        let mut warnings = 0;
        let mut infos = 0;
        for d in self.diagnostics.values().flatten() {
            match d.severity {
                lsp::Severity::Error => errors += 1,
                lsp::Severity::Warning => warnings += 1,
                lsp::Severity::Information | lsp::Severity::Hint => infos += 1,
            }
        }
        (errors, warnings, infos)
    }

    pub fn total_problems(&self) -> usize {
        let (e, w, i) = self.diagnostic_counts();
        e + w + i
    }

    pub fn open_problems(&mut self, tx: &mut Tx) {
        self.sidebar_open = true;
        self.sidebar_tab = SidebarTab::Problems;
        self.mark_settings_dirty();
        let _ = tx;
    }

    fn go_to_diagnostic(&mut self, rel: &str, range: lsp::Range, tx: &mut Tx) -> bool {
        let origin = self.current_nav_point();
        self.open_file(rel);
        let g = self.active_group;
        let line_height = (self.font_size * 1.55).round().max(1.0);
        let Some(tab) = self.active_tab_in_mut(g) else { return false };
        let (a, b) = lsp::range_to_bytes(&tab.edit.text, &range);
        tab.edit.set_selection(a, b);
        let line = range.start.line as usize;
        let anchor = SourceAnchor::at_line(line.saturating_sub(2));
        let key = g.scroll_key();
        if tab.layout.scroll_to_anchor(tx, key, anchor).is_none() {
            tx.scroll_to_instant(key, 0.0, (line as f32 * line_height).max(0.0));
        }
        self.focus_editor(tx);
        self.commit_nav_jump(origin);
        true
    }

    /// Opens a diagnostic from the Problems panel and moves the caret to it.
    pub fn open_problem(&mut self, rel: &str, index: usize, tx: &mut Tx) -> bool {
        let Some(d) = self.diagnostics.get(rel).and_then(|v| v.get(index)).cloned() else {
            return false;
        };
        if !self.go_to_diagnostic(rel, d.range, tx) {
            return false;
        }
        self.set_status(format!("{}: {}", d.severity.label(), d.message));
        true
    }

    /// Moves to the next (or previous) diagnostic in workspace order, wrapping around.
    pub fn jump_diagnostic(&mut self, direction: isize, tx: &mut Tx) -> bool {
        let mut list: Vec<(String, lsp::Diagnostic)> = Vec::new();
        for (rel, ds) in &self.diagnostics {
            for d in ds {
                list.push((rel.clone(), d.clone()));
            }
        }
        if list.is_empty() {
            self.set_status("No problems");
            return false;
        }
        list.sort_by(|a, b| {
            a.0.cmp(&b.0)
                .then(a.1.range.start.line.cmp(&b.1.range.start.line))
                .then(a.1.range.start.character.cmp(&b.1.range.start.character))
                .then(a.1.severity.rank().cmp(&b.1.severity.rank()))
        });
        let current = self
            .active_tab()
            .map(|t| (t.rel.clone(), lsp::byte_to_position(&t.edit.text, t.edit.focus)));
        let key = current.map(|(r, p)| (r, p.line, p.character));
        let target = if direction >= 0 {
            let pos = key.as_ref().and_then(|k| {
                list.iter().position(|(r, d)| {
                    (r.as_str(), d.range.start.line, d.range.start.character) > (k.0.as_str(), k.1, k.2)
                })
            });
            pos.unwrap_or(0)
        } else {
            let pos = key.as_ref().and_then(|k| {
                list.iter().rposition(|(r, d)| {
                    (r.as_str(), d.range.start.line, d.range.start.character) < (k.0.as_str(), k.1, k.2)
                })
            });
            pos.unwrap_or(list.len() - 1)
        };
        let (rel, d) = list[target].clone();
        if !self.go_to_diagnostic(&rel, d.range, tx) {
            return false;
        }
        self.set_status(format!("{}: {}", d.severity.label(), d.message));
        true
    }

    /// Requests language-server code actions at the caret/selection and opens the quick-fix palette.
    pub fn request_quick_fix(&mut self, tx: &mut Tx) -> bool {
        if self.show_changes
            || self.show_history
            || self.prompt.is_some()
            || self.palette.is_some()
            || self.completion.is_some()
        {
            return false;
        }
        let Some(tab) = self.active_tab() else { return false };
        let rel = tab.rel.clone();
        let Some(lang) = lsp::LspManager::language_for_rel(&rel) else {
            self.set_status("No language server for this file");
            return false;
        };
        if !self.lsp.is_ready(lang) {
            self.set_status(format!("Language server for {lang} is not ready"));
            return false;
        }
        let (a, b) = tab.edit.range();
        let focus = tab.edit.focus;
        let range = if a == b { (focus, focus) } else { (a, b) };
        let line = tab.edit.line_of_byte(focus);
        let text = tab.edit.text.clone();
        let diags: Vec<lsp::Diagnostic> = self
            .diagnostics
            .get(&rel)
            .map(|ds| {
                ds.iter()
                    .filter(|d| d.range.start.line as usize <= line && line <= d.range.end.line as usize)
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        self.lsp_quickfix_token = self.lsp_quickfix_token.wrapping_add(1);
        let token = self.lsp_quickfix_token;
        self.lsp_code_action_organize = false;
        self.lsp_code_action_source = false;
        let g = self.active_group;
        if self.lsp.request_code_actions(&rel, &text, range, &diags, token) {
            self.lsp_quickfix_pending = Some((token, g, rel));
            self.set_status("Finding quick fixes…");
            let _ = tx;
            true
        } else {
            self.set_status("No quick fixes available");
            false
        }
    }

    /// Requests server-provided source-organizeImports refactor actions for the active file and
    /// opens the code-action palette with any returned edits.
    pub fn organize_imports(&mut self, tx: &mut Tx) -> bool {
        if self.show_changes
            || self.show_history
            || self.prompt.is_some()
            || self.palette.is_some()
            || self.completion.is_some()
        {
            return false;
        }
        let Some(tab) = self.active_tab() else { return false };
        let rel = tab.rel.clone();
        let Some(lang) = lsp::LspManager::language_for_rel(&rel) else {
            self.set_status("No language server for this file");
            return false;
        };
        if !self.lsp.is_ready(lang) {
            self.set_status(format!("Language server for {lang} is not ready"));
            return false;
        }
        let text = tab.edit.text.clone();
        self.lsp_quickfix_token = self.lsp_quickfix_token.wrapping_add(1);
        let token = self.lsp_quickfix_token;
        self.lsp_code_action_organize = true;
        self.lsp_code_action_source = false;
        let g = self.active_group;
        if self.lsp.request_organize_imports(&rel, &text, token) {
            self.lsp_quickfix_pending = Some((token, g, rel));
            self.set_status("Organizing imports…");
            let _ = tx;
            true
        } else {
            self.lsp_code_action_organize = false;
            self.set_status("Organize imports request failed");
            false
        }
    }

    /// Requests all server `source.*` refactor actions for the active file and opens the palette
    /// with any returned workspace edits.
    pub fn source_actions(&mut self, tx: &mut Tx) -> bool {
        if self.show_changes
            || self.show_history
            || self.prompt.is_some()
            || self.palette.is_some()
            || self.completion.is_some()
        {
            return false;
        }
        let Some(tab) = self.active_tab() else { return false };
        let rel = tab.rel.clone();
        let Some(lang) = lsp::LspManager::language_for_rel(&rel) else {
            self.set_status("No language server for this file");
            return false;
        };
        if !self.lsp.is_ready(lang) {
            self.set_status(format!("Language server for {lang} is not ready"));
            return false;
        }
        let text = tab.edit.text.clone();
        self.lsp_quickfix_token = self.lsp_quickfix_token.wrapping_add(1);
        let token = self.lsp_quickfix_token;
        self.lsp_code_action_source = true;
        self.lsp_code_action_organize = false;
        let g = self.active_group;
        if self.lsp.request_source_actions(&rel, &text, token, &["source"]) {
            self.lsp_quickfix_pending = Some((token, g, rel));
            self.set_status("Finding source actions…");
            let _ = tx;
            true
        } else {
            self.lsp_code_action_source = false;
            self.set_status("Source action request failed");
            false
        }
    }

    /// Requests whole-document formatting from the active file's ready language server.
    pub fn format_document(&mut self, tx: &mut Tx) -> bool {
        if self.show_changes
            || self.show_history
            || self.prompt.is_some()
            || self.palette.is_some()
            || self.completion.is_some()
        {
            return false;
        }
        let Some(tab) = self.active_tab() else {
            self.set_status("Open a file to format");
            return false;
        };
        let rel = tab.rel.clone();
        let Some(lang) = lsp::LspManager::language_for_rel(&rel) else {
            self.set_status("No language server for this file");
            return false;
        };
        if !self.lsp.is_ready(lang) {
            self.set_status(format!("Language server for {lang} is not ready"));
            return false;
        }
        let text_len = tab.edit.text.len();
        let text_hash = text_fingerprint(&tab.edit.text);
        self.lsp_format_token = self.lsp_format_token.wrapping_add(1);
        let token = self.lsp_format_token;
        let options = lsp::FormattingOptions {
            tab_size: self.indent_width,
            insert_spaces: !self.use_tabs,
        };
        if self.lsp.request_formatting(&rel, options, token) {
            self.lsp_format_pending = Some(FormatPending {
                token,
                rel: rel.clone(),
                text_len,
                text_hash,
            });
            self.set_status(format!("Formatting {rel}…"));
            let _ = tx;
            true
        } else {
            self.set_status(format!("Could not request formatting for {rel}"));
            false
        }
    }

    #[allow(dead_code)] // used by tests and external host integrations
    pub fn formatting_in_flight(&self) -> bool {
        self.lsp_format_pending.is_some()
    }

    fn cancel_formatting(&mut self) {
        if self.lsp_format_pending.take().is_some() {
            self.lsp_format_token = self.lsp_format_token.wrapping_add(1);
        }
    }

    /// Applies document-formatting TextEdits to one tab as a single undoable edit while keeping
    /// the caret's line and approximate column.
    fn apply_formatting_edits(&mut self, g: GroupId, idx: usize, edits: &[lsp::TextEdit]) -> bool {
        let Some(tab) = self.tab_mut_in(g, idx) else { return false; };
        let normalized = lsp::normalize_edits_for_text(edits, &tab.edit.text);
        if normalized.is_empty() {
            return false;
        }
        let mut formatted = tab.edit.text.clone();
        for (range, new_text) in &normalized {
            if range.end > formatted.len()
                || range.start > range.end
                || !formatted.is_char_boundary(range.start)
                || !formatted.is_char_boundary(range.end)
            {
                return false;
            }
            formatted.replace_range(range.clone(), new_text);
        }
        if formatted == tab.edit.text {
            return false;
        }
        let (anchor_line, anchor_col) = line_col_at(&tab.edit.text, tab.edit.anchor);
        let (focus_line, focus_col) = line_col_at(&tab.edit.text, tab.edit.focus);
        tab.edit.undo_group(|edit| {
            for (range, new_text) in &normalized {
                edit.set_selection(range.start, range.end);
                edit.insert(new_text);
            }
            let anchor = byte_at_line_col(&edit.text, anchor_line, anchor_col);
            let focus = byte_at_line_col(&edit.text, focus_line, focus_col);
            edit.set_selection(anchor, focus);
        });
        true
    }

    fn apply_workspace_edits(&mut self, edits: &[lsp::FileEdits]) -> Result<usize, String> {
        let mut changed_files = 0usize;
        let mut changed_rels: Vec<String> = Vec::new();
        let mut disk_changed = false;
        for fe in edits {
            if let Some((g, i)) = self.find_tab(&fe.rel) {
                let normalized = {
                    let Some(tab) = self.tab_in(g, i) else { continue };
                    lsp::normalize_edits_for_text(&fe.edits, &tab.edit.text)
                };
                if normalized.is_empty() {
                    continue;
                }
                if let Some(tab) = self.tab_mut_in(g, i) {
                    let min_start = normalized.last().map(|(r, _)| r.start).unwrap_or(0);
                    tab.edit.undo_group(|edit| {
                        for (range, new_text) in &normalized {
                            edit.set_selection(range.start, range.end);
                            edit.insert(new_text);
                        }
                        edit.set_caret(min_start.min(edit.text.len()));
                    });
                }
                changed_rels.push(fe.rel.clone());
                changed_files += 1;
            } else {
                let abs = self.root.join(&fe.rel);
                let text = std::fs::read_to_string(&abs)
                    .map_err(|e| format!("Could not read {}: {e}", fe.rel))?;
                let normalized = lsp::normalize_edits_for_text(&fe.edits, &text);
                if normalized.is_empty() {
                    continue;
                }
                let mut new_text = text;
                for (range, new_text_part) in &normalized {
                    if range.end > new_text.len()
                        || range.start > range.end
                        || !new_text.is_char_boundary(range.start)
                        || !new_text.is_char_boundary(range.end)
                    {
                        return Err(format!("Invalid edit range for {}", fe.rel));
                    }
                    new_text.replace_range(range.clone(), new_text_part);
                }
                std::fs::write(&abs, new_text)
                    .map_err(|e| format!("Could not write {}: {e}", fe.rel))?;
                disk_changed = true;
                changed_files += 1;
            }
        }
        for rel in &changed_rels {
            self.lsp_sync_rel(rel);
        }
        if !changed_rels.is_empty() {
            self.signature_cache = None;
            self.recompute_all_folds();
            self.sync_active_folds();
        }
        if disk_changed {
            self.refresh_files();
            if !self.demo {
                self.rebuild_changes();
            }
        }
        Ok(changed_files)
    }

    pub fn organize_imports_active(&self) -> bool {
        self.lsp_code_action_organize
    }

    pub fn source_actions_active(&self) -> bool {
        self.lsp_code_action_source
    }

    /// Applies a code action from the last code-action response to open buffers or workspace files.
    pub fn apply_quick_fix(&mut self, index: usize, tx: &mut Tx) -> bool {
        let Some(action) = self.quick_fixes.get(index).cloned() else { return false };
        let organize = self.lsp_code_action_organize;
        let source = self.lsp_code_action_source;
        self.lsp_code_action_organize = false;
        self.lsp_code_action_source = false;
        if action.edits.is_empty() {
            self.set_status(if organize {
                "Organize imports action has no workspace edits"
            } else if source {
                "Source action has no workspace edits"
            } else {
                "Quick fix has no workspace edits"
            });
            return false;
        }
        match self.apply_workspace_edits(&action.edits) {
            Ok(n) if n > 0 => {
                self.set_status(if organize {
                    format!("Applied code action: {}", action.title)
                } else if source {
                    format!("Applied source action: {}", action.title)
                } else {
                    format!("Applied quick fix: {}", action.title)
                });
                if !self.show_changes && self.active_tab().is_some() {
                    self.focus_editor(tx);
                }
                true
            }
            Ok(_) => {
                self.set_status(if organize {
                    "Organize imports made no changes"
                } else if source {
                    "Source action made no changes"
                } else {
                    "Quick fix made no changes"
                });
                false
            }
            Err(e) => {
                self.set_status(e);
                false
            }
        }
    }

    fn handle_lsp_event(&mut self, ev: lsp::Event, tx: &mut Tx) {
        match ev {
            lsp::Event::Initialized { language } => {
                self.lsp_unavailable.remove(&language);
            }
            lsp::Event::Diagnostics { rel, diagnostics, .. } => {
                if diagnostics.is_empty() {
                    self.diagnostics.remove(&rel);
                } else {
                    self.diagnostics.insert(rel, diagnostics);
                }
            }
            lsp::Event::Completion { token, rel, entries, .. } => {
                let Some((_, g)) = self.lsp_completion_pending else { return };
                if token != self.lsp_completion_token {
                    return;
                }
                self.lsp_completion_pending = None;
                self.lsp_completion_auto = false;
                let Some(tab) = self.active_tab_in(g) else { return };
                if tab.rel != rel {
                    return;
                }
                let (start, end, prefix) = completion_context(&tab.edit.text, tab.edit.anchor, tab.edit.focus);
                let mut all: Vec<CompletionItem> = entries
                    .into_iter()
                    .map(|e| {
                        let snippet = e.is_snippet;
                        let template = if snippet { Some(e.insert_text.clone()) } else { None };
                        let insert_text = if !snippet && e.insert_text != e.label {
                            Some(e.insert_text)
                        } else {
                            None
                        };
                        CompletionItem {
                            label: e.label,
                            detail: e.detail,
                            kind: CompletionKind::Lsp(e.kind_label),
                            template,
                            insert_text,
                            filter_text: e.filter_text,
                            sort_text: e.sort_text,
                            edit_range: e.edit_range,
                        }
                    })
                    .collect();
                if all.len() < 220 {
                    let local = completion_candidates(&tab.edit.text, &tab.rel);
                    let mut seen: HashSet<String> = all.iter().map(|i| i.label.clone()).collect();
                    for item in local {
                        if all.len() >= 220 {
                            break;
                        }
                        if seen.insert(item.label.clone()) {
                            all.push(item);
                        }
                    }
                }
                let items = visible_completion_items(&all, &prefix);
                if items.is_empty() {
                    self.set_status("No completions");
                } else {
                    self.completion = Some(CompletionState {
                        all,
                        items,
                        selected: 0,
                        start,
                        end,
                        prefix,
                        group: g,
                    });
                    self.signature = None;
                }
            }
            lsp::Event::CompletionFailed { token, rel, message, .. } => {
                let Some((_, g)) = self.lsp_completion_pending else { return };
                if token != self.lsp_completion_token {
                    return;
                }
                self.lsp_completion_pending = None;
                let auto = self.lsp_completion_auto;
                self.lsp_completion_auto = false;
                if self.open_local_completion_in(g) {
                    if !auto {
                        self.set_status(format!("Completion fallback: {message}"));
                    }
                } else if !auto {
                    self.set_status(format!("Completion failed for {rel}: {message}"));
                }
            }
            lsp::Event::CodeActions { token, rel, actions, .. } => {
                let Some((_, g, pending_rel)) = self.lsp_quickfix_pending.clone() else { return };
                if token != self.lsp_quickfix_token {
                    return;
                }
                self.lsp_quickfix_pending = None;
                if pending_rel != rel || self.active_tab_in(g).map(|t| t.rel.as_str()) != Some(rel.as_str()) {
                    return;
                }
                let actions: Vec<lsp::CodeAction> =
                    actions.into_iter().filter(|a| !a.edits.is_empty()).collect();
                if actions.is_empty() {
                    self.set_status(if self.lsp_code_action_organize {
                        "No organize imports action available"
                    } else if self.lsp_code_action_source {
                        "No source actions available"
                    } else {
                        "No quick fixes available"
                    });
                } else {
                    self.quick_fixes = actions;
                    self.open_palette(PaletteKind::QuickFixes, tx);
                }
            }
            lsp::Event::CodeActionsFailed { token, rel, message, .. } => {
                let Some(_) = self.lsp_quickfix_pending else { return };
                if token != self.lsp_quickfix_token {
                    return;
                }
                self.lsp_quickfix_pending = None;
                self.set_status(if self.lsp_code_action_organize {
                    format!("Organize imports failed for {rel}: {message}")
                } else if self.lsp_code_action_source {
                    format!("Source action failed for {rel}: {message}")
                } else {
                    format!("Quick fixes failed for {rel}: {message}")
                });
            }
            lsp::Event::Hover { token, rel, result, .. } => {
                let Some((_, g, pending_rel, anchor, sticky)) = self.hover_pending.clone() else {
                    return;
                };
                if token != self.hover_token {
                    return;
                }
                self.hover_pending = None;
                self.hover_hide_due = None;
                if pending_rel != rel
                    || self.active_tab_in(g).map(|t| t.rel.as_str()) != Some(rel.as_str())
                {
                    return;
                }
                let scroll_offset = self
                    .active_tab_in(g)
                    .map(|t| t.layout.scroll_offset())
                    .unwrap_or([0.0, 0.0]);
                match result {
                    Ok(Some(h)) if !h.markdown.trim().is_empty() => {
                        self.hover = Some(HoverState {
                            markdown: h.markdown,
                            range: h.range,
                            anchor_byte: anchor,
                            group: g,
                            rel,
                            scroll_offset,
                            sticky,
                        });
                    }
                    Ok(_) => {
                        self.hover = None;
                        self.hover_pointer_on_popup = false;
                        if sticky {
                            self.set_status("No hover information");
                        }
                    }
                    Err(e) => {
                        self.hover = None;
                        self.hover_pointer_on_popup = false;
                        if sticky {
                            self.set_status(format!("Hover failed: {e}"));
                        }
                    }
                }
            }
            lsp::Event::PrepareRename { token, rel, result, .. } => {
                let Some((_, g, pending_rel, byte)) = self.lsp_rename_prepare_pending.clone() else {
                    return;
                };
                if token != self.lsp_rename_token {
                    return;
                }
                self.lsp_rename_prepare_pending = None;
                if pending_rel != rel || self.active_group != g {
                    return;
                }
                let computed: Result<Option<String>, String> = {
                    let Some(tab) = self.active_tab_in(g) else { return };
                    if tab.rel != rel || tab.edit.focus != byte {
                        return;
                    }
                    match result {
                        Ok(Some(target)) => {
                            let (a, b) = lsp::range_to_bytes(&tab.edit.text, &target.range);
                            let old = if !target.placeholder.trim().is_empty() {
                                target.placeholder
                            } else {
                                tab.edit.text.get(a..b).unwrap_or("").to_string()
                            };
                            let old = if old.is_empty() {
                                identifier_at_caret(&tab.edit.text, byte)
                                    .map(|(_, _, name)| name)
                                    .unwrap_or_default()
                            } else {
                                old
                            };
                            Ok((!old.is_empty()).then_some(old))
                        }
                        Ok(None) => Ok(None),
                        Err(e) => Err(e),
                    }
                };
                match computed {
                    Ok(Some(old)) => {
                        self.rename_lsp = Some(RenameContext { rel, byte });
                        self.open_rename_symbol_input(old, tx);
                    }
                    Ok(None) => self.set_status("Cannot rename this element"),
                    Err(e) => self.set_status(format!("Rename failed: {e}")),
                }
            }
            lsp::Event::Rename { token, result, .. } => {
                let Some((_, rel, old, new)) = self.lsp_rename_pending.clone() else { return };
                if token != self.lsp_rename_token {
                    return;
                }
                self.lsp_rename_pending = None;
                match result {
                    Ok(edits) if !edits.is_empty() => match self.apply_workspace_edits(&edits) {
                        Ok(n) if n > 0 => {
                            self.set_status(format!(
                                "Renamed {old} → {new} in {n} file{}",
                                if n == 1 { "" } else { "s" }
                            ));
                            if !self.show_changes && self.active_tab().is_some() {
                                self.focus_editor(tx);
                            }
                        }
                        Ok(_) => self.set_status(format!("No rename edits applied for {rel}")),
                        Err(e) => self.set_status(e),
                    },
                    Ok(_) => self.set_status(format!("No rename edits returned for {rel}")),
                    Err(e) => self.set_status(format!("Rename failed: {e}")),
                }
            }
            lsp::Event::Definition { token, rel, result, .. } => {
                let Some(pending) = self.lsp_definition_pending.clone() else { return };
                if token != pending.token || token != self.lsp_definition_token {
                    return;
                }
                self.lsp_definition_pending = None;
                if pending.rel != rel {
                    return;
                }
                let still_same = self
                    .find_tab(&pending.rel)
                    .and_then(|(g, i)| self.tab_in(g, i))
                    .is_some_and(|tab| {
                        tab.edit.text.len() == pending.text_len
                            && text_fingerprint(&tab.edit.text) == pending.text_hash
                    });
                if !still_same {
                    self.set_status("Definition result discarded because the file changed or closed");
                    return;
                }
                match result {
                    Ok(locs) => self.show_navigation_locations(locs, false, tx),
                    Err(e) => self.set_status(format!("Definition failed: {e}")),
                }
            }
            lsp::Event::References { token, rel, result, .. } => {
                let Some(pending) = self.lsp_references_pending.clone() else { return };
                if token != pending.token || token != self.lsp_references_token {
                    return;
                }
                self.lsp_references_pending = None;
                if pending.rel != rel {
                    return;
                }
                let still_same = self
                    .find_tab(&pending.rel)
                    .and_then(|(g, i)| self.tab_in(g, i))
                    .is_some_and(|tab| {
                        tab.edit.text.len() == pending.text_len
                            && text_fingerprint(&tab.edit.text) == pending.text_hash
                    });
                if !still_same {
                    self.set_status("References result discarded because the file changed or closed");
                    return;
                }
                match result {
                    Ok(locs) => self.show_navigation_locations(locs, true, tx),
                    Err(e) => self.set_status(format!("References failed: {e}")),
                }
            }
            lsp::Event::Formatting { token, rel, result, .. } => {
                let Some(pending) = self.lsp_format_pending.clone() else { return };
                if token != pending.token || token != self.lsp_format_token {
                    return;
                }
                self.lsp_format_pending = None;
                if pending.rel != rel {
                    return;
                }
                let Some((g, idx)) = self.find_tab(&pending.rel) else { return };
                let still_same = self.tab_in(g, idx).is_some_and(|tab| {
                    tab.edit.text.len() == pending.text_len
                        && text_fingerprint(&tab.edit.text) == pending.text_hash
                });
                if !still_same {
                    self.set_status("Formatting result discarded because the file changed");
                    return;
                }
                match result {
                    Ok(edits) if edits.is_empty() => {
                        self.set_status(format!("No formatting changes for {rel}"));
                    }
                    Ok(edits) => {
                        if self.apply_formatting_edits(g, idx, &edits) {
                            if self.lsp_completion_pending.is_some() {
                                self.lsp_completion_token = self.lsp_completion_token.wrapping_add(1);
                                self.lsp_completion_pending = None;
                            }
                            if self.lsp_quickfix_pending.is_some() {
                                self.lsp_quickfix_token = self.lsp_quickfix_token.wrapping_add(1);
                                self.lsp_quickfix_pending = None;
                            }
                            if self.lsp_rename_prepare_pending.is_some()
                                || self.lsp_rename_pending.is_some()
                            {
                                self.lsp_rename_token = self.lsp_rename_token.wrapping_add(1);
                                self.lsp_rename_prepare_pending = None;
                                self.lsp_rename_pending = None;
                            }
                            self.cancel_hover();
                            self.lsp_sync_rel(&pending.rel);
                            self.signature_cache = None;
                            self.sync_find_after_edit();
                            self.recompute_all_folds();
                            if self.active_group == g && self.group_active(g) == idx {
                                self.sync_active_folds();
                            }
                            self.invalidate_workspace_symbols();
                            self.note_edit(tx);
                            self.set_status(format!("Formatted {rel}"));
                            if !self.show_changes && self.active_tab().is_some() {
                                self.focus_editor(tx);
                            }
                        } else {
                            self.set_status(format!("No formatting changes for {rel}"));
                        }
                    }
                    Err(e) => self.set_status(format!("Formatting failed: {e}")),
                }
            }
            lsp::Event::DocumentSymbols { token, rel, result, .. } => {
                let Some((pending_token, pending_rel, hash)) = self.lsp_symbols_pending.clone() else {
                    return;
                };
                if token != pending_token || token != self.lsp_symbols_token || pending_rel != rel {
                    return;
                }
                self.lsp_symbols_pending = None;
                if self.palette.as_ref().map(|p| p.kind) != Some(PaletteKind::Symbols) {
                    return;
                }
                let Some(tab) = self.active_tab() else { return };
                if tab.rel != rel || text_fingerprint(&tab.edit.text) != hash {
                    return;
                }
                if let Ok(entries) = result {
                    let symbols = convert_lsp_document_symbols(&tab.edit.text, &entries);
                    if !symbols.is_empty() {
                        self.symbols = symbols;
                        if let Some(palette) = self.palette.as_mut() {
                            palette.sel = 0;
                        }
                        self.set_status(format!(
                            "{} symbol{} from language server",
                            self.symbols.len(),
                            if self.symbols.len() == 1 { "" } else { "s" }
                        ));
                    } else {
                        self.set_status("Using heuristic symbols");
                    }
                }
            }
            lsp::Event::WorkspaceSymbols { token, result, .. } => {
                let Some((pending_token, generation)) = self.lsp_workspace_symbols_pending else {
                    return;
                };
                if token != pending_token || token != self.lsp_workspace_symbols_token {
                    return;
                }
                self.lsp_workspace_symbols_pending = None;
                if generation != self.workspace_symbols_gen {
                    return;
                }
                if self.palette.as_ref().map(|p| p.kind) != Some(PaletteKind::WorkspaceSymbols) {
                    return;
                }
                if let Ok(entries) = result {
                    let open: HashMap<String, String> = self
                        .tabs
                        .iter()
                        .chain(self.right.iter().flat_map(|r| r.tabs.iter()))
                        .map(|t| (t.rel.clone(), t.edit.text.clone()))
                        .collect();
                    let hits = convert_lsp_workspace_symbols(&self.root, &open, &entries);
                    if !hits.is_empty() {
                        self.workspace_symbols = hits;
                        self.workspace_symbols_prefer_lsp = true;
                        self.workspace_symbols_pending = false;
                        if let Some(cancel) = self.workspace_symbols_cancel.take() {
                            cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                        }
                        self.workspace_symbols_truncated = false;
                        self.workspace_symbols_error = None;
                        if let Some(palette) = self.palette.as_mut() {
                            palette.sel = 0;
                        }
                        self.set_status(format!(
                            "{} workspace symbol{} from language server",
                            self.workspace_symbols.len(),
                            if self.workspace_symbols.len() == 1 { "" } else { "s" }
                        ));
                    }
                }
            }
            lsp::Event::ServerUnavailable { language, command, message } => {
                self.lsp_unavailable.insert(language.clone(), format!("{command}: {message}"));
                if self.lsp_completion_pending.is_some() {
                    self.lsp_completion_token = self.lsp_completion_token.wrapping_add(1);
                    self.lsp_completion_pending = None;
                }
                if self.lsp_quickfix_pending.is_some() {
                    self.lsp_quickfix_token = self.lsp_quickfix_token.wrapping_add(1);
                    self.lsp_quickfix_pending = None;
                }
                self.cancel_hover();
                if self.lsp_rename_prepare_pending.is_some() || self.lsp_rename_pending.is_some() {
                    self.lsp_rename_token = self.lsp_rename_token.wrapping_add(1);
                    self.lsp_rename_prepare_pending = None;
                    self.lsp_rename_pending = None;
                }
                self.cancel_formatting();
                self.lsp_definition_token = self.lsp_definition_token.wrapping_add(1);
                self.lsp_definition_pending = None;
                self.lsp_references_token = self.lsp_references_token.wrapping_add(1);
                self.lsp_references_pending = None;
                self.set_status(format!("Language server {command} unavailable for {language}"));
            }
            lsp::Event::ServerError { language, message } => {
                self.set_status(format!("Language server {language}: {message}"));
            }
        }
    }

    fn drain_lsp_events(&mut self, tx: &mut Tx) -> bool {
        let events = self.lsp.poll();
        if events.is_empty() {
            return false;
        }
        for ev in events {
            self.handle_lsp_event(ev, tx);
        }
        true
    }

    // ---- lean code intelligence: symbols, completion, rename ----

    /// Opens the in-file symbol palette with heuristic symbols immediately and, when a ready
    /// language server supports `textDocument/documentSymbol`, upgrades the list when its
    /// response arrives (kept only if the file/text still match).
    pub fn open_symbol_palette(&mut self, tx: &mut Tx) {
        if self.show_changes || self.show_history {
            return;
        }
        let Some(tab) = self.active_tab() else { return };
        let symbols = document_symbols(&tab.edit.text, &tab.rel);
        let rel = tab.rel.clone();
        let text = tab.edit.text.clone();
        let hash = text_fingerprint(&text);
        let mut requested = false;
        if let Some(language) = lsp::LspManager::language_for_rel(&rel) {
            if self.lsp.is_ready(language) {
                self.lsp_symbols_token = self.lsp_symbols_token.wrapping_add(1);
                let token = self.lsp_symbols_token;
                if self.lsp.request_document_symbols(&rel, &text, token) {
                    self.lsp_symbols_pending = Some((token, rel.clone(), hash));
                    requested = true;
                }
            }
        }
        if symbols.is_empty() && !requested {
            self.set_status("No symbols found in this file");
            return;
        }
        self.symbols = symbols;
        self.open_palette(PaletteKind::Symbols, tx);
        if requested {
            self.set_status("Loading symbols…");
        }
    }

    /// Jumps to a document symbol, selecting its name and scrolling it into view.
    pub fn go_to_symbol(&mut self, symbol: DocumentSymbol, tx: &mut Tx) {
        let origin = self.current_nav_point();
        let g = self.active_group;
        let Some(tab) = self.active_tab_in_mut(g) else { return };
        let len = tab.edit.text.len();
        let byte = symbol.byte.min(len);
        let end = (byte + symbol.name.len()).min(len);
        tab.edit.set_selection(byte, end);
        let anchor = SourceAnchor::at_line(symbol.line.saturating_sub(2));
        let key = g.scroll_key();
        if tab.layout.scroll_to_anchor(tx, key, anchor).is_none() {
            let line_height = (self.font_size * 1.55).round().max(1.0);
            tx.scroll_to_instant(key, 0.0, (symbol.line as f32 * line_height).max(0.0));
        }
        self.focus_editor(tx);
        self.set_status(format!("{} {} · Ln {}", symbol.kind.label(), symbol.name, symbol.line + 1));
        self.commit_nav_jump(origin);
    }

    fn invalidate_workspace_symbols(&mut self) {
        self.workspace_symbols_gen = self.workspace_symbols_gen.wrapping_add(1);
        self.workspace_symbols_pending = false;
        self.workspace_symbols_prefer_lsp = false;
        self.lsp_workspace_symbols_token = self.lsp_workspace_symbols_token.wrapping_add(1);
        self.lsp_workspace_symbols_pending = None;
        if let Some(cancel) = self.workspace_symbols_cancel.take() {
            cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// Opens the workspace-symbol palette and starts a bounded background index of workspace
    /// files plus unsaved open buffers (or indexes synchronously without a setup waker).
    pub fn open_workspace_symbol_palette(&mut self, tx: &mut Tx) {
        self.invalidate_workspace_symbols();
        self.workspace_symbols.clear();
        self.workspace_symbols_truncated = false;
        self.workspace_symbols_error = None;
        self.workspace_symbols_prefer_lsp = false;
        let generation = self.workspace_symbols_gen;
        self.workspace_symbols_pending = true;
        if self.lsp.is_enabled() {
            self.lsp_workspace_symbols_token = self.lsp_workspace_symbols_token.wrapping_add(1);
            let token = self.lsp_workspace_symbols_token;
            if self.lsp.request_workspace_symbols("", token) {
                self.lsp_workspace_symbols_pending = Some((token, generation));
            }
        }
        let files: Vec<String> = self.files.iter().take(WS_MAX_FILES).cloned().collect();
        let open: HashMap<String, String> = self
            .tabs
            .iter()
            .chain(self.right.iter().flat_map(|r| r.tabs.iter()))
            .filter(|t| t.edit.text.len() <= WS_MAX_BYTES)
            .map(|t| (t.rel.clone(), t.edit.text.clone()))
            .collect();
        let root = self.root.clone();
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        self.workspace_symbols_cancel = Some(cancel.clone());
        if let Some(waker) = self.search_waker.clone() {
            let sender = self.workspace_symbols_tx.clone();
            let spawned = std::thread::Builder::new()
                .name("tinta-symbols".into())
                .spawn(move || {
                    let outcome = workspace_symbols_scan(&root, &files, &open, &cancel);
                    if sender.send((generation, outcome)).is_ok() {
                        waker();
                    }
                });
            if spawned.is_ok() {
                self.open_palette(PaletteKind::WorkspaceSymbols, tx);
                return;
            }
            self.workspace_symbols_cancel = None;
            self.workspace_symbols_pending = false;
            self.workspace_symbols_error = Some("Could not start workspace symbol indexer".to_string());
        } else {
            let never = std::sync::atomic::AtomicBool::new(false);
            let outcome = workspace_symbols_scan(&root, &files, &open, &never);
            self.workspace_symbols_cancel = None;
            self.apply_workspace_symbol_outcome(generation, outcome);
        }
        self.open_palette(PaletteKind::WorkspaceSymbols, tx);
    }

    fn apply_workspace_symbol_outcome(
        &mut self,
        generation: u64,
        outcome: WorkspaceSymbolOutcome,
    ) -> bool {
        if generation != self.workspace_symbols_gen {
            return false;
        }
        if self.workspace_symbols_prefer_lsp {
            return false;
        }
        self.workspace_symbols_pending = false;
        self.workspace_symbols_cancel = None;
        self.workspace_symbols = outcome.hits;
        self.workspace_symbols_truncated = outcome.truncated;
        self.workspace_symbols_error = outcome.error;
        true
    }

    fn drain_workspace_symbol_results(&mut self) -> bool {
        let mut changed = false;
        while let Ok((generation, outcome)) = self.workspace_symbols_rx.try_recv() {
            if generation != self.workspace_symbols_gen {
                continue;
            }
            let active = self
                .palette
                .as_ref()
                .is_some_and(|p| p.kind == PaletteKind::WorkspaceSymbols);
            if !active {
                self.workspace_symbols_pending = false;
                self.workspace_symbols_cancel = None;
                continue;
            }
            if self.workspace_symbols_prefer_lsp {
                self.workspace_symbols_pending = false;
                self.workspace_symbols_cancel = None;
                continue;
            }
            if self.apply_workspace_symbol_outcome(generation, outcome) {
                changed = true;
            }
        }
        changed
    }

    /// Opens `rel` and jumps to a cached workspace symbol, revalidating its byte offset against
    /// the current buffer (stale indexes fall back to a fresh symbol match or the remembered line).
    pub fn go_to_workspace_symbol(&mut self, rel: String, symbol: DocumentSymbol, tx: &mut Tx) {
        let origin = self.current_nav_point();
        self.open_file(&rel);
        let g = self.active_group;
        if self.active_tab_in(g).map(|t| t.rel.as_str()) != Some(rel.as_str()) {
            return;
        }
        let target: Option<(usize, usize, usize)> = {
            let Some(tab) = self.active_tab_in(g) else { return };
            let text = &tab.edit.text;
            let valid = symbol.byte <= text.len()
                && text.is_char_boundary(symbol.byte)
                && symbol
                    .byte
                    .checked_add(symbol.name.len())
                    .is_some_and(|end| end <= text.len() && &text[symbol.byte..end] == symbol.name);
            if valid {
                Some((symbol.byte, symbol.byte + symbol.name.len(), symbol.line))
            } else {
                let syms = document_symbols(text, &rel);
                syms.into_iter()
                    .filter(|s| s.name == symbol.name)
                    .min_by_key(|s| (u8::from(s.kind != symbol.kind), s.line.abs_diff(symbol.line)))
                    .map(|s| (s.byte, s.byte + s.name.len(), s.line))
            }
        };
        let line_height = (self.font_size * 1.55).round().max(1.0);
        if let Some((start, end, line)) = target {
            let len = self.active_tab_in(g).map(|t| t.edit.text.len()).unwrap_or(0);
            let (start, end) = (start.min(len), end.min(len));
            if let Some(tab) = self.active_tab_in_mut(g) {
                tab.edit.set_selection(start, end);
                let anchor = SourceAnchor::at_line(line.saturating_sub(2));
                let key = g.scroll_key();
                if tab.layout.scroll_to_anchor(tx, key, anchor).is_none() {
                    tx.scroll_to_instant(key, 0.0, (line as f32 * line_height).max(0.0));
                }
            }
            self.focus_editor(tx);
            self.set_status(format!("{} {} · {rel}:{}", symbol.kind.label(), symbol.name, line + 1));
        } else {
            let line_count = self
                .active_tab_in(g)
                .map(|t| t.edit.text.split('\n').count().max(1))
                .unwrap_or(1);
            let line = symbol.line.min(line_count.saturating_sub(1));
            self.go_to_line_inner(line + 1, 1, tx);
            self.set_status(format!("Opened {rel}:{} — symbol {} no longer present", line + 1, symbol.name));
        }
        self.commit_nav_jump(origin);
    }

    // ---- hover and language-server rename ----

    fn cancel_hover(&mut self) {
        self.hover = None;
        self.hover_due = None;
        self.hover_pending = None;
        self.hover_hide_due = None;
        self.hover_pointer_on_popup = false;
        self.hover_token = self.hover_token.wrapping_add(1);
    }

    pub fn dismiss_hover(&mut self) {
        self.cancel_hover();
    }

    #[cfg(test)]
    pub fn renaming_in_flight(&self) -> bool {
        self.lsp_rename_pending.is_some()
    }

    /// Builds a hover card for any diagnostic under `anchor` in `rel` (works without a ready
    /// language server because diagnostics are cached locally).
    fn diagnostic_hover_at(
        &self,
        g: GroupId,
        rel: &str,
        anchor: usize,
        sticky: bool,
    ) -> Option<HoverState> {
        let tab = self.active_tab_in(g)?;
        if tab.rel != rel {
            return None;
        }
        let diags = self.diagnostics.get(rel)?;
        let text = &tab.edit.text;
        let mut matching: Vec<&lsp::Diagnostic> = diags
            .iter()
            .filter(|d| {
                let (a, b) = lsp::range_to_bytes(text, &d.range);
                if a == b {
                    anchor == a
                } else {
                    anchor >= a && anchor <= b
                }
            })
            .collect();
        if matching.is_empty() {
            return None;
        }
        matching.sort_by_key(|d| d.severity.rank());
        let mut markdown = String::new();
        for (i, d) in matching.iter().take(4).enumerate() {
            if i > 0 {
                markdown.push_str("\n\n---\n\n");
            }
            let title = match d.severity {
                lsp::Severity::Error => "Error",
                lsp::Severity::Warning => "Warning",
                lsp::Severity::Information => "Info",
                lsp::Severity::Hint => "Hint",
            };
            markdown.push_str(&format!("**{title}**"));
            let mut meta: Vec<String> = Vec::new();
            if !d.source.is_empty() {
                meta.push(d.source.clone());
            }
            if let Some(code) = &d.code {
                if !code.is_empty() {
                    meta.push(code.clone());
                }
            }
            if !meta.is_empty() {
                markdown.push_str(&format!(" · `{}`", meta.join(" ")));
            }
            markdown.push_str("

");
            markdown.push_str(&d.message);
        }
        Some(HoverState {
            markdown,
            range: Some(matching[0].range),
            anchor_byte: anchor,
            group: g,
            rel: rel.to_string(),
            scroll_offset: tab.layout.scroll_offset(),
            sticky,
        })
    }

    fn clear_pending_pointer_hover(&mut self) {
        self.hover_due = None;
        if self.hover_pending.as_ref().is_some_and(|p| !p.4) {
            self.hover_pending = None;
            self.hover_token = self.hover_token.wrapping_add(1);
        }
    }

    fn schedule_hover_hide(&mut self, tx: &mut Tx) {
        if self.hover.as_ref().is_some_and(|h| !h.sticky) {
            let due = tx.clock() + HOVER_HIDE_DELAY;
            self.hover_hide_due = Some(due);
            tx.wake_at_key(HOVER_WAKE, due);
        } else {
            self.hover_hide_due = None;
        }
    }

    fn update_hover_hide_timer(&mut self, tx: &mut Tx) {
        if self.hover.as_ref().is_some_and(|h| h.sticky) {
            self.hover_hide_due = None;
        } else if self.hover_pointer_on_popup {
            self.hover_hide_due = None;
        } else if !self.hover_pointer_in_editor {
            self.clear_pending_pointer_hover();
            if self.hover.as_ref().is_some_and(|h| !h.sticky) {
                self.schedule_hover_hide(tx);
            }
        }
        tx.live_only();
    }

    /// Tracks whether the pointer is over the editor area so leaving the editor starts a short
    /// hide grace period instead of snapping the card away.
    pub fn editor_hover_changed(&mut self, g: GroupId, inside: bool, tx: &mut Tx) {
        self.hover_pointer_in_editor = inside;
        if !inside {
            self.hover_pointer_pos = None;
        }
        if self.hover.as_ref().is_none_or(|h| h.group == g) {
            self.update_hover_hide_timer(tx);
        } else {
            tx.live_only();
        }
    }

    /// Maps a window-space pointer point to the source byte under it using the latest layout
    /// snapshot. Paint hit-test geometry can briefly lag behind layout while overlays are
    /// inserted or the editor scrolls, so pointer hover must not depend on it.
    fn hover_byte_at_window_point(&self, g: GroupId, wx: f32, wy: f32) -> Option<usize> {
        if !wx.is_finite() || !wy.is_finite() {
            return None;
        }
        let tab = self.active_tab_in(g)?;
        let text = tab.edit.text.as_str();
        let rect = tab.layout.text_rect()?;
        if !(rect[2].is_finite() && rect[3].is_finite() && rect[2] > 0.0 && rect[3] > 0.0) {
            return None;
        }
        let lx = wx - rect[0];
        let ly = wy - rect[1];
        if lx < 0.0 || ly < 0.0 || lx > rect[2] || ly > rect[3] {
            return None;
        }
        let snap = tab.layout.snapshot()?;
        let row = snap.visual_row_at_y(ly)?;
        if ly < row.y || ly > row.y + row.height {
            return None;
        }
        let start = row.byte_start.min(text.len());
        let end = row.byte_end.min(text.len());
        if start >= end || !text.is_char_boundary(start) || !text.is_char_boundary(end) {
            return None;
        }
        let slice = &text[start..end];
        // Long single-line minified rows: estimate the monospace cell from a short prefix rather
        // than shaping large prefixes for every binary-search probe on each pointer move.
        if slice.len() > 512 && slice.bytes().all(|b| (0x20..=0x7e).contains(&b)) {
            let x_start = snap.position_for_byte(start)[0];
            let probe = slice.len().min(32);
            let x_probe = snap.position_for_byte(start + probe)[0];
            let cell = (x_probe - x_start) / probe as f32;
            if cell.is_finite() && cell > 0.5 {
                let col = ((lx - x_start) / cell).floor();
                if !(0.0..slice.len() as f32).contains(&col) {
                    return None;
                }
                let b = start + col as usize;
                if slice.as_bytes()[col as usize].is_ascii_whitespace() {
                    return None;
                }
                let x0 = x_start + col * cell;
                return (lx >= x0 && lx <= x0 + cell).then_some(b);
            }
        }
        // Binary-search the last character boundary whose glyph starts at or left of the pointer.
        let mut lo = start;
        let mut hi = end;
        while lo < hi {
            let mid = lo + (hi - lo + 1) / 2;
            let mut rel = mid - start;
            while rel > 0 && !slice.is_char_boundary(rel) {
                rel -= 1;
            }
            let x = snap.position_for_byte(start + rel)[0];
            if x <= lx {
                lo = mid;
            } else {
                hi = mid - 1;
            }
        }
        let mut rel = lo.saturating_sub(start).min(slice.len());
        while rel > 0 && !slice.is_char_boundary(rel) {
            rel -= 1;
        }
        let b = start + rel;
        if b >= end {
            return None;
        }
        let c = text[b..].chars().next()?;
        if c.is_whitespace() {
            return None;
        }
        let x0 = snap.position_for_byte(b)[0];
        let next = b + c.len_utf8();
        let x1 = if next < end {
            snap.position_for_byte(next)[0]
        } else {
            snap.position_for_byte(end)[0]
        };
        (lx >= x0 && lx <= x1).then_some(b)
    }

    /// Called from the editor area's pointer-move handler with reliable window coordinates.
    pub fn editor_pointer_moved(&mut self, g: GroupId, wx: f32, wy: f32, pressing: bool, tx: &mut Tx) {
        self.hover_pointer_in_editor = true;
        self.hover_pointer_pos = Some((g, wx, wy));
        if self.show_changes || self.show_history || self.prompt.is_some() || self.palette.is_some() {
            return;
        }
        if self.hover.as_ref().is_some_and(|h| h.sticky) {
            return;
        }
        if pressing {
            // Selecting text or dragging a scrollbar must not open or keep a pointer card.
            self.clear_pending_pointer_hover();
            if self.hover.as_ref().is_some_and(|h| !h.sticky) {
                self.schedule_hover_hide(tx);
            }
            tx.live_only();
            return;
        }
        let byte = self.hover_byte_at_window_point(g, wx, wy);
        self.hover_pointer_moved(g, byte, tx);
    }

    /// A click in a source editor dismisses a pointer hover card immediately; the card itself
    /// keeps focus out of the editor so clicking its selectable content does not reach here.
    pub fn editor_pointer_pressed(&mut self) {
        if self.hover.as_ref().is_some_and(|h| !h.sticky) {
            self.cancel_hover();
        }
    }

    /// Keeps the card open while the pointer is over it; leaving starts the same hide grace.
    pub fn hover_popup_hovered(&mut self, g: GroupId, inside: bool, tx: &mut Tx) {
        if let Some(hover) = &self.hover {
            if hover.group != g {
                return;
            }
        } else {
            self.hover_pointer_on_popup = false;
            return;
        }
        self.hover_pointer_on_popup = inside;
        self.update_hover_hide_timer(tx);
    }

    /// Debounced pointer hover over source text: waits briefly before opening and grants a
    /// short grace period before closing, matching editor hover conventions.
    pub fn hover_pointer_moved(&mut self, g: GroupId, off: Option<usize>, tx: &mut Tx) {
        if self.show_changes || self.show_history || self.prompt.is_some() || self.palette.is_some() {
            return;
        }
        if self.hover.as_ref().is_some_and(|h| h.sticky) {
            return;
        }
        let Some(anchor) = off else {
            self.clear_pending_pointer_hover();
            if self.hover.as_ref().is_some_and(|h| !h.sticky) {
                self.schedule_hover_hide(tx);
            }
            tx.live_only();
            return;
        };
        let Some(tab) = self.active_tab_in(g) else { return };
        let rel = tab.rel.clone();
        let text = tab.edit.text.as_str();
        let within = self.hover.as_ref().is_some_and(|h| {
            if h.group != g || h.rel != rel {
                return false;
            }
            if let Some(range) = &h.range {
                let (a, b) = lsp::range_to_bytes(text, range);
                anchor >= a && anchor <= b
            } else {
                let (a, b) = hover_word_bounds(text, h.anchor_byte);
                anchor >= a && anchor <= b
            }
        });
        if within {
            self.hover_hide_due = None;
            self.clear_pending_pointer_hover();
            tx.live_only();
            return;
        }
        self.clear_pending_pointer_hover();
        if self.hover.as_ref().is_some_and(|h| !h.sticky) {
            self.schedule_hover_hide(tx);
        }
        let due = tx.clock() + HOVER_DEBOUNCE;
        self.hover_due = Some((due, g, rel, anchor));
        tx.wake_at_key(HOVER_WAKE, due);
        tx.live_only();
    }

    /// Called from the poll loop once the pointer has rested on a byte.
    fn show_pointer_hover(&mut self, g: GroupId, rel: &str, anchor: usize) {
        if self.hover.as_ref().is_some_and(|h| h.sticky) {
            return;
        }
        let Some(tab) = self.active_tab_in(g) else { return };
        if tab.rel != rel {
            return;
        }
        if let Some(hover) = self.diagnostic_hover_at(g, rel, anchor, false) {
            if self.hover_pending.as_ref().is_some_and(|p| !p.4) {
                self.hover_pending = None;
                self.hover_token = self.hover_token.wrapping_add(1);
            }
            self.hover = Some(hover);
            self.hover_hide_due = None;
            self.hover_pointer_on_popup = false;
            return;
        }
        self.request_hover_in(g, rel, anchor, false);
    }

    fn request_hover_in(&mut self, g: GroupId, rel: &str, anchor: usize, sticky: bool) -> bool {
        if !self.lsp.is_enabled() {
            return false;
        }
        let Some(lang) = lsp::LspManager::language_for_rel(rel) else { return false };
        if !self.lsp.is_ready(lang) {
            return false;
        }
        let text = {
            let Some(tab) = self.active_tab_in(g) else { return false };
            if tab.rel != rel {
                return false;
            }
            tab.edit.text.clone()
        };
        self.hover_token = self.hover_token.wrapping_add(1);
        let token = self.hover_token;
        if self.lsp.request_hover(rel, &text, anchor, token) {
            self.hover_pending = Some((token, g, rel.to_string(), anchor, sticky));
            self.hover_due = None;
            true
        } else {
            false
        }
    }

    /// Shows language-server hover information for the active caret position (Cmd+I).
    pub fn show_hover_at_caret(&mut self, tx: &mut Tx) -> bool {
        if self.show_changes
            || self.show_history
            || self.prompt.is_some()
            || self.palette.is_some()
            || self.completion.is_some()
        {
            return false;
        }
        let g = self.active_group;
        let Some(tab) = self.active_tab_in(g) else { return false };
        let rel = tab.rel.clone();
        let focus = tab.edit.focus;
        self.hover_pending = None;
        self.hover_token = self.hover_token.wrapping_add(1);
        self.hover_due = None;
        self.hover_hide_due = None;
        if let Some(hover) = self.diagnostic_hover_at(g, &rel, focus, true) {
            self.hover = Some(hover);
            return true;
        }
        let Some(lang) = lsp::LspManager::language_for_rel(&rel) else {
            self.set_status("No language server for this file");
            return false;
        };
        if !self.lsp.is_ready(lang) {
            self.set_status(format!("Language server for {lang} is not ready"));
            return false;
        }
        self.hover = None;
        if self.request_hover_in(g, &rel, focus, true) {
            let _ = tx;
            true
        } else {
            self.set_status("No hover information");
            false
        }
    }

    fn request_navigation(&mut self, kind: NavRequestKind, tx: &mut Tx) -> bool {
        if self.show_changes || self.show_history || self.prompt.is_some() || self.palette.is_some() {
            return false;
        }
        let g = self.active_group;
        let Some(tab) = self.active_tab_in(g) else { return false };
        let rel = tab.rel.clone();
        let focus = tab.edit.focus;
        let Some(lang) = lsp::LspManager::language_for_rel(&rel) else {
            self.set_status("No language server for this file");
            return false;
        };
        if !self.lsp.is_ready(lang) {
            self.set_status(format!("Language server for {lang} is not ready"));
            return false;
        }
        let text = tab.edit.text.clone();
        let pending = NavPending {
            token: 0,
            rel: rel.clone(),
            text_len: text.len(),
            text_hash: text_fingerprint(&text),
        };
        let (pending_status, failed_status) = match kind {
            NavRequestKind::Definition => ("Finding definition…", "Definition request failed"),
            NavRequestKind::References => ("Finding references…", "References request failed"),
            NavRequestKind::TypeDefinition => {
                ("Finding type definition…", "Type definition request failed")
            }
            NavRequestKind::Implementation => {
                ("Finding implementation…", "Implementation request failed")
            }
            NavRequestKind::Declaration => ("Finding declaration…", "Declaration request failed"),
        };
        let ok = if kind == NavRequestKind::References {
            self.lsp_references_token = self.lsp_references_token.wrapping_add(1);
            let token = self.lsp_references_token;
            let ok = self.lsp.request_references(&rel, &text, focus, token);
            self.lsp_references_pending = ok.then_some(NavPending { token, ..pending });
            ok
        } else {
            self.lsp_definition_token = self.lsp_definition_token.wrapping_add(1);
            let token = self.lsp_definition_token;
            let ok = match kind {
                NavRequestKind::TypeDefinition => {
                    self.lsp.request_type_definition(&rel, &text, focus, token)
                }
                NavRequestKind::Implementation => {
                    self.lsp.request_implementation(&rel, &text, focus, token)
                }
                NavRequestKind::Declaration => {
                    self.lsp.request_declaration(&rel, &text, focus, token)
                }
                _ => self.lsp.request_definition(&rel, &text, focus, token),
            };
            self.lsp_definition_pending = ok.then_some(NavPending { token, ..pending });
            ok
        };
        if ok {
            self.set_status(pending_status);
            let _ = tx;
            true
        } else {
            self.set_status(failed_status);
            false
        }
    }

    /// F12: jumps to the language-server definition at the caret.
    pub fn go_to_definition_at_caret(&mut self, tx: &mut Tx) -> bool {
        self.request_navigation(NavRequestKind::Definition, tx)
    }

    /// Shift+F12: lists and jumps to language-server references for the symbol at the caret.
    pub fn find_references_at_caret(&mut self, tx: &mut Tx) -> bool {
        self.request_navigation(NavRequestKind::References, tx)
    }

    /// Jumps to the language-server type definition at the caret.
    pub fn go_to_type_definition_at_caret(&mut self, tx: &mut Tx) -> bool {
        self.request_navigation(NavRequestKind::TypeDefinition, tx)
    }

    /// Jumps to language-server implementations of the symbol at the caret.
    pub fn go_to_implementation_at_caret(&mut self, tx: &mut Tx) -> bool {
        self.request_navigation(NavRequestKind::Implementation, tx)
    }

    /// Jumps to the language-server declaration at the caret.
    pub fn go_to_declaration_at_caret(&mut self, tx: &mut Tx) -> bool {
        self.request_navigation(NavRequestKind::Declaration, tx)
    }

    fn location_preview(&self, rel: &str, line: usize) -> String {
        let text = self
            .tabs
            .iter()
            .chain(self.right.iter().flat_map(|r| r.tabs.iter()))
            .find(|t| t.rel == rel)
            .map(|t| t.edit.text.clone())
            .or_else(|| std::fs::read_to_string(self.root.join(rel)).ok());
        let Some(text) = text else { return String::new() };
        let Some(raw) = text.lines().nth(line) else { return String::new() };
        raw.trim().chars().take(100).collect()
    }

    fn show_navigation_locations(
        &mut self,
        mut locs: Vec<lsp::Location>,
        references: bool,
        tx: &mut Tx,
    ) {
        if locs.is_empty() {
            self.set_status(if references {
                "No references found"
            } else {
                "No definition found"
            });
            return;
        }
        locs.truncate(200);
        if locs.len() == 1 {
            let loc = &locs[0];
            self.go_to_location(
                &loc.rel,
                loc.range.start.line as usize,
                loc.range.start.character as usize,
                tx,
            );
            return;
        }
        self.locations = locs
            .iter()
            .map(|loc| {
                let line = loc.range.start.line as usize;
                let col = loc.range.start.character as usize;
                NavLocation {
                    rel: loc.rel.clone(),
                    line,
                    col,
                    preview: self.location_preview(&loc.rel, line),
                }
            })
            .collect();
        let count = self.locations.len();
        self.open_palette(PaletteKind::Locations, tx);
        self.set_status(format!(
            "{count} {}",
            if references { "references" } else { "definitions" }
        ));
    }

    /// Opens a workspace-relative location and places the caret on its LSP position.
    pub fn go_to_location(&mut self, rel: &str, line: usize, col: usize, tx: &mut Tx) -> bool {
        let origin = self.current_nav_point();
        if self.active_rel().as_deref() != Some(rel) {
            self.open_file(rel);
        }
        let g = self.active_group;
        if self.active_tab_in(g).map(|t| t.rel.as_str()) != Some(rel) {
            if !self.status.as_ref().is_some_and(|(m, _)| m.contains("Could not open")) {
                self.set_status(format!("Could not open {rel}"));
            }
            return false;
        }
        let line = line.min(u32::MAX as usize) as u32;
        let col = col.min(u32::MAX as usize) as u32;
        let line_usize = line as usize;
        let Some(tab) = self.active_tab_in_mut(g) else { return false };
        let byte = lsp::position_to_byte(
            &tab.edit.text,
            lsp::Position { line, character: col },
        );
        tab.edit.set_selection(byte, byte);
        let anchor = SourceAnchor::at_line(line_usize.saturating_sub(2));
        let key = g.scroll_key();
        if tab.layout.scroll_to_anchor(tx, key, anchor).is_none() {
            let line_height = (self.font_size * 1.55).round().max(1.0);
            tx.scroll_to_instant(key, 0.0, (line_usize as f32 * line_height).max(0.0));
        }
        self.focus_editor(tx);
        self.set_status(format!("{rel}:{}:{}", line_usize + 1, col + 1));
        self.commit_nav_jump(origin);
        true
    }

    fn open_rename_symbol_input(&mut self, old: String, tx: &mut Tx) {
        let mut input = TextEdit::new(old.clone());
        input.focused = true;
        input.set_selection(0, old.len());
        self.open_prompt(Prompt { kind: PromptKind::RenameSymbol { old }, input, error: None }, tx);
    }

    /// Starts rename: asks a ready language server to prepare a workspace rename, otherwise
    /// falls back to the local in-file symbol rename prompt.
    pub fn open_rename_symbol_prompt(&mut self, tx: &mut Tx) {
        if self.show_changes || self.show_history {
            return;
        }
        let found = {
            let Some(tab) = self.active_tab() else { return };
            let text = &tab.edit.text;
            let rel = tab.rel.clone();
            let selected = tab.edit.selected();
            if is_in_masked_region(text, &rel, tab.edit.focus)
                || (!selected.is_empty() && is_in_masked_region(text, &rel, tab.edit.anchor))
            {
                self.set_status("Cannot rename inside a string or comment");
                return;
            }
            let (range_start, range_end) = tab.edit.range();
            let byte = if valid_identifier(selected) { range_start } else { tab.edit.focus };
            let old = if valid_identifier(selected) {
                selected.to_string()
            } else {
                match identifier_at_caret(text, tab.edit.focus) {
                    Some((_, _, name)) => name,
                    None => {
                        self.set_status("Place the caret on an identifier to rename");
                        return;
                    }
                }
            };
            let _ = range_end;
            (rel, text.clone(), old, byte)
        };
        let (rel, text, old, byte) = found;
        if let Some(lang) = lsp::LspManager::language_for_rel(&rel) {
            if self.lsp.is_ready(lang) {
                self.lsp_rename_token = self.lsp_rename_token.wrapping_add(1);
                let token = self.lsp_rename_token;
                if self.lsp.request_prepare_rename(&rel, &text, byte, token) {
                    self.lsp_rename_prepare_pending =
                        Some((token, self.active_group, rel, byte));
                    self.set_status("Preparing rename…");
                    let _ = tx;
                    return;
                }
            }
        }
        self.rename_lsp = None;
        self.open_rename_symbol_input(old, tx);
    }

    /// Renames every whole-word occurrence of `old` in the focused tab as one undoable edit.
    pub fn rename_symbol_in_active(&mut self, old: &str, new: &str) -> Result<usize, String> {
        if !valid_identifier(new) {
            return Err("Enter a valid identifier (letters, digits, _ or $, not starting with a digit)".into());
        }
        if new == old {
            return Ok(0);
        }
        let Some(tab) = self.tabs.get_mut(self.active) else {
            return Err("No active editor".into());
        };
        let rel = tab.rel.clone();
        let hits = find_code_occurrences(&tab.edit.text, &rel, old);
        if hits.is_empty() {
            return Err(format!("No occurrences of {old} in code"));
        }
        let old_caret = tab.edit.focus;
        let mut new_caret = old_caret;
        for &(start, end) in &hits {
            let delta = new.len() as isize - (end - start) as isize;
            if end <= old_caret {
                new_caret = (new_caret as isize + delta).max(0) as usize;
            } else if start < old_caret {
                new_caret = start + new.len();
                break;
            }
        }
        tab.edit.undo_group(|edit| {
            for (start, end) in hits.iter().rev() {
                edit.set_selection(*start, *end);
                edit.insert(new);
            }
            edit.set_caret(new_caret);
        });
        self.lsp_document_changed(self.active_group);
        Ok(hits.len())
    }

    fn open_local_completion_in(&mut self, g: GroupId) -> bool {
        let Some(tab) = self.active_tab_in(g) else { return false };
        let (start, end, prefix) = completion_context(&tab.edit.text, tab.edit.anchor, tab.edit.focus);
        let all = completion_candidates(&tab.edit.text, &tab.rel);
        let items = visible_completion_items(&all, &prefix);
        if items.is_empty() {
            return false;
        }
        self.completion = Some(CompletionState {
            all,
            items,
            selected: 0,
            start,
            end,
            prefix,
            group: g,
        });
        self.signature = None;
        true
    }

    /// Shows whether the caret is in a position where completion should pop up automatically:
    /// inside a typed identifier prefix or immediately after `.` in a code file.
    fn auto_completion_ready(&self) -> bool {
        if self.show_changes
            || self.show_history
            || self.prompt.is_some()
            || self.palette.is_some()
            || self.shortcuts_open
            || !self.editor_field_focused
        {
            return false;
        }
        let Some(tab) = self.active_tab_in(self.active_group) else { return false };
        if tab.kind != DocKind::Code {
            return false;
        }
        let text = &tab.edit.text;
        let focus = tab.edit.focus.min(text.len());
        if !text.is_char_boundary(focus) || is_in_masked_region(text, &tab.rel, focus) {
            return false;
        }
        let (_, _, prefix) = identifier_prefix_at(text, focus);
        let after_dot = text[..focus].chars().next_back() == Some('.');
        !prefix.is_empty() || after_dot
    }

    /// Schedules a debounced auto-completion popup after typing; focus/modal/tab changes cancel it.
    pub fn schedule_auto_completion(&mut self, tx: &mut Tx) {
        if !self.auto_completion_ready() {
            self.completion_due = None;
            return;
        }
        let Some(tab) = self.active_tab_in(self.active_group) else { return };
        let text = &tab.edit.text;
        let focus = tab.edit.focus.min(text.len());
        let (_, _, prefix) = identifier_prefix_at(text, focus);
        let after_dot = text[..focus].chars().next_back() == Some('.');
        // Keep refining an existing list locally; only `.` starts a new LSP request.
        if self.completion.is_some() && !after_dot {
            return;
        }
        if prefix.is_empty() && !after_dot {
            self.completion_due = None;
            return;
        }
        let due = tx.clock() + COMPLETION_DELAY;
        self.completion_due = Some(due);
        tx.wake_at_key(COMPLETION_WAKE, due);
    }

    pub fn cancel_auto_completion(&mut self) {
        self.completion_due = None;
    }

    fn poll_auto_completion(&mut self, now: f64, tx: &mut Tx) -> bool {
        let Some(due) = self.completion_due else { return false };
        if now + 1e-9 < due {
            return false;
        }
        self.completion_due = None;
        if !self.auto_completion_ready() {
            return false;
        }
        let Some(tab) = self.active_tab_in(self.active_group) else { return false };
        let text = &tab.edit.text;
        let focus = tab.edit.focus.min(text.len());
        let after_dot = text[..focus].chars().next_back() == Some('.');
        if self.completion.is_some() && !after_dot {
            return false;
        }
        self.open_completion_with(tx, false)
    }

    /// Recomputes completion candidates and prefix for the focused editor at its current caret.
    /// Uses a ready language server for type-aware items and falls back to local heuristics.
    /// Returns false when there is no prefix/candidate to show.
    pub fn open_completion(&mut self, tx: &mut Tx) -> bool {
        self.open_completion_with(tx, true)
    }

    fn open_completion_with(&mut self, tx: &mut Tx, manual: bool) -> bool {
        self.completion_due = None;
        if self.show_changes || self.show_history || self.prompt.is_some() || self.palette.is_some() {
            return false;
        }
        self.cancel_hover();
        let g = self.active_group;
        let Some(tab) = self.active_tab_in(g) else { return false };
        if is_in_masked_region(&tab.edit.text, &tab.rel, tab.edit.focus) {
            if manual {
                self.set_status("No completions inside strings or comments");
            }
            return false;
        }
        let rel = tab.rel.clone();
        let focus = tab.edit.focus;
        if let Some(lang) = lsp::LspManager::language_for_rel(&rel) {
            if self.lsp.is_ready(lang) {
                let text = tab.edit.text.clone();
                self.lsp_completion_token = self.lsp_completion_token.wrapping_add(1);
                let token = self.lsp_completion_token;
                if self.lsp.request_completion(&rel, &text, focus, token) {
                    self.lsp_completion_pending = Some((token, g));
                    self.lsp_completion_auto = !manual;
                    self.completion = None;
                    self.signature = None;
                    return true;
                }
            }
        }
        if self.open_local_completion_in(g) {
            return true;
        }
        if manual {
            self.set_status("No completions");
        }
        let _ = tx;
        false
    }

    /// Re-filters the open completion list after typing; dismisses it once the caret leaves the
    /// identifier or the list is empty.
    pub fn refresh_completion(&mut self) {
        let g = self.active_group;
        let Some(state) = &self.completion else { return };
        if state.group != g {
            self.completion = None;
            return;
        }
        let Some(tab) = self.active_tab_in(g) else {
            self.completion = None;
            return;
        };
        let (start, end, prefix) = completion_context(&tab.edit.text, tab.edit.anchor, tab.edit.focus);
        let after_dot = tab.edit.text[..tab.edit.focus.min(tab.edit.text.len())]
            .chars()
            .next_back()
            == Some('.');
        if prefix.is_empty() && !after_dot {
            self.completion = None;
            return;
        }
        let items = visible_completion_items(&state.all, &prefix);
        if items.is_empty() {
            self.completion = None;
            return;
        }
        let prefix_changed = state.prefix != prefix;
        if let Some(state) = &mut self.completion {
            state.start = start;
            state.end = end;
            state.prefix = prefix;
            state.items = items;
            if prefix_changed {
                state.selected = 0;
            } else {
                state.selected = state.selected.min(state.items.len().saturating_sub(1));
            }
        }
    }

    pub fn move_completion(&mut self, delta: isize) -> bool {
        let Some(state) = &mut self.completion else { return false };
        let len = state.items.len();
        if len == 0 {
            return false;
        }
        let cur = state.selected as isize;
        state.selected = (cur + delta).rem_euclid(len as isize) as usize;
        true
    }

    /// Accepts the selected completion, replacing the typed prefix in one undo step.
    pub fn accept_completion(&mut self) -> bool {
        self.completion_due = None;
        self.lsp_completion_auto = false;
        let Some(state) = self.completion.take() else { return false };
        if state.group != self.active_group {
            return false;
        }
        let Some(item) = state.items.get(state.selected).cloned() else { return false };
        let Some(tab) = self.tabs.get_mut(self.active) else { return false };
        let (ctx_start, ctx_end, prefix) = completion_context(&tab.edit.text, tab.edit.anchor, tab.edit.focus);
        if prefix != state.prefix {
            return false;
        }
        let len = tab.edit.text.len();
        let (ctx_start, ctx_end) = (ctx_start.min(len), ctx_end.min(len));
        let line_start = tab.edit.text[..ctx_start].rfind('\n').map(|i| i + 1).unwrap_or(0);
        let base_indent: String = tab.edit.text[line_start..ctx_start]
            .chars()
            .take_while(|c| *c == ' ' || *c == '\t')
            .collect();
        let eol = if tab.edit.text.contains("\r\n") { "\r\n" } else { "\n" };
        let (mut insert_text, placeholder, final_caret) = match &item.template {
            Some(template) => {
                let (rendered, placeholder, final_caret) = render_snippet(template, &base_indent, eol);
                (rendered, placeholder, final_caret)
            }
            None => (
                item.insert_text.clone().unwrap_or_else(|| item.label.clone()),
                None,
                None,
            ),
        };
        // Range-less member completions from servers that return `.member` as plain insertText
        // must not duplicate the dot the user already typed.
        if item.edit_range.is_none()
            && ctx_start > 0
            && tab.edit.text[..ctx_start].ends_with('.')
            && insert_text.starts_with('.')
        {
            insert_text = insert_text.trim_start_matches('.').to_string();
        }
        // Honour an LSP textEdit range while adapting to characters typed since the request.
        // TypeScript member completions often replace the existing `.` with newText `.member`.
        let (mut start, mut end) = (ctx_start, ctx_end);
        if let Some(range) = &item.edit_range {
            let (es, ee) = lsp::range_to_bytes(&tab.edit.text, range);
            let es = es.min(len);
            let ee = ee.min(len).max(es);
            if es <= ctx_end && ee >= ctx_start {
                if es < start
                    && tab.edit.text.is_char_boundary(es)
                    && insert_text.starts_with(&tab.edit.text[es..start])
                {
                    start = es;
                }
                if ee > end && tab.edit.text.is_char_boundary(ee) {
                    end = ee;
                }
            }
        }
        tab.edit.undo_group(|edit| {
            edit.set_selection(start, end);
            edit.insert(&insert_text);
            if let Some((a, b)) = placeholder {
                edit.set_selection(start + a, start + b);
            } else if let Some(caret) = final_caret {
                edit.set_caret(start + caret);
            }
        });
        self.signature_cache = None;
        self.sync_find_after_edit();
        self.sync_active_folds();
        self.lsp_document_changed(self.active_group);
        true
    }

    pub fn accept_completion_at(&mut self, index: usize) -> bool {
        let Some(state) = &mut self.completion else { return false };
        if index >= state.items.len() {
            return false;
        }
        state.selected = index;
        self.accept_completion()
    }

    pub fn dismiss_completion(&mut self) {
        self.completion = None;
        self.completion_due = None;
        self.lsp_completion_auto = false;
    }

    /// Dismisses parameter hints and drops the cached caret snapshot (used on editor blur).
    pub fn clear_signature(&mut self) {
        self.signature = None;
        self.signature_cache = None;
    }

    /// Keeps the open completion list consistent with caret moves/clicks between frames.
    pub fn sync_completion(&mut self) -> bool {
        let Some(state) = &self.completion else { return false };
        let g = state.group;
        let Some(tab) = self.active_tab_in(g) else {
            self.completion = None;
            return true;
        };
        let (start, end, prefix) = completion_context(&tab.edit.text, tab.edit.anchor, tab.edit.focus);
        if prefix != state.prefix || start != state.start || end != state.end {
            self.refresh_completion();
            return true;
        }
        false
    }

    /// Recomputes parameter hints for the focused editor; hidden while completion, palettes,
    /// prompts or non-editor views own the screen.
    pub fn sync_signature_help(&mut self) -> bool {
        if self.show_changes
            || self.show_history
            || self.prompt.is_some()
            || self.palette.is_some()
            || self.shortcuts_open
            || self.completion.is_some()
            || !self.editor_field_focused
        {
            if self.signature.is_some() {
                self.signature = None;
                return true;
            }
            return false;
        }
        let g = self.active_group;
        let next = if let Some(tab) = self.active_tab_in(g) {
            let key = (g.index(), tab.rel.clone(), tab.edit.anchor, tab.edit.focus);
            if let Some((cached_key, cached)) = &self.signature_cache {
                if cached_key == &key {
                    cached.clone()
                } else {
                    let value = signature_help_at(&tab.edit.text, &tab.rel, tab.edit.focus);
                    self.signature_cache = Some((key, value.clone()));
                    value
                }
            } else {
                let value = signature_help_at(&tab.edit.text, &tab.rel, tab.edit.focus);
                self.signature_cache = Some((key, value.clone()));
                value
            }
        } else {
            None
        };
        if self.signature != next {
            self.signature = next;
            true
        } else {
            false
        }
    }

    /// Toggles a GFM task-list checkbox clicked in the Markdown preview. `marker_offset` is the
    /// byte offset of `[` in the source's task marker.
    pub fn set_view_for_group(&mut self, g: GroupId, view: ViewMode) {
        self.focus_group(g);
        if let Some(tab) = self.tabs.get_mut(self.active) {
            tab.view = view;
        }
        self.mark_settings_dirty();
        self.reset_scroll_sync_in(g);
        self.sync_preview_anchors_in(g);
    }

    pub fn set_diagram_style_for_group(&mut self, g: GroupId, style: usize) {
        if g != self.active_group {
            self.focus_group(g);
        }
        if let Some(tab) = self.tabs.get_mut(self.active) {
            tab.diagram_style = style;
        }
        self.mark_settings_dirty();
    }

    /// Exports a Mermaid tab in any group to `<name>.svg` beside it.
    pub fn export_diagram_svg_in(&mut self, g: GroupId, k: &rune_kit::Kit) -> bool {
        if self.show_changes || self.show_history {
            return false;
        }
        self.focus_group(g);
        self.export_active_diagram_svg(k)
    }

    pub fn toggle_markdown_task_in(
        &mut self,
        g: GroupId,
        marker_offset: usize,
        checked: bool,
        tx: &mut Tx,
    ) -> bool {
        if g != self.active_group {
            self.focus_group(g);
        }
        self.toggle_markdown_task_with_tx(marker_offset, checked, tx)
    }

    #[allow(dead_code)] // convenience wrapper used by tests/integrations without a Tx
    pub fn toggle_markdown_task(&mut self, marker_offset: usize, checked: bool) -> bool {
        let mut tx = Tx::default();
        self.toggle_markdown_task_with_tx(marker_offset, checked, &mut tx)
    }

    pub fn toggle_markdown_task_with_tx(
        &mut self,
        marker_offset: usize,
        checked: bool,
        tx: &mut Tx,
    ) -> bool {
        let Some(tab) = self.tabs.get_mut(self.active) else { return false };
        let text = &tab.edit.text;
        let Some(next) = marker_offset.checked_add(1) else { return false };
        if next >= text.len() || text.as_bytes()[marker_offset] != b'[' {
            return false;
        }
        let marker = text.as_bytes()[marker_offset + 1];
        if !matches!(marker, b' ' | b'x' | b'X' | b'~') {
            return false;
        }
        let replacement = if checked { "x" } else { " " };
        tab.edit.undo_group(|edit| {
            edit.set_selection(marker_offset + 1, marker_offset + 2);
            edit.insert(replacement);
        });
        self.after_editor_command(tx);
        self.mark_settings_dirty();
        true
    }

    /// Moves the active editor caret to 1-based `line` / `col` and scrolls it into view.
    pub fn go_to_line(&mut self, line: usize, col: usize, tx: &mut Tx) {
        let origin = self.current_nav_point();
        self.go_to_line_inner(line, col, tx);
        self.commit_nav_jump(origin);
    }

    fn go_to_line_inner(&mut self, line: usize, col: usize, tx: &mut Tx) {
        let Some(tab) = self.tabs.get_mut(self.active) else { return };
        let line_count = tab.edit.text.split('\n').count().max(1);
        let line0 = line.saturating_sub(1).min(line_count - 1);
        let range = tab.edit.line_range(line0);
        let full_line: &str = &tab.edit.text[range.clone()];
        // Keep the caret before the CR of a CRLF ending instead of between CR and LF.
        let line_text = full_line.strip_suffix('\r').unwrap_or(full_line);
        let col_chars = col.saturating_sub(1);
        let offset = line_text
            .char_indices()
            .nth(col_chars)
            .map(|(i, _)| i)
            .unwrap_or(line_text.len());
        let pos = range.start + offset;
        tab.edit.set_caret(pos);
        let anchor = SourceAnchor::at_line(line0.saturating_sub(2));
        let key = self.active_group.scroll_key();
        let scrolled = tab.layout.scroll_to_anchor(tx, key, anchor);
        if scrolled.is_none() {
            let line_height = (self.font_size * 1.55).round().max(1.0);
            tx.scroll_to_instant(key, 0.0, (line0 as f32 * line_height).max(0.0));
        }
        self.focus_editor(tx);
        self.set_status(format!("Ln {}, Col {}", line0 + 1, col.max(1)));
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
        // The viewport's element key is the focused group's scroll viewport key (a direct key
        // match survives the scroll-bar wrapper's `scroll-scroll-area` ancestor).
        let key = self.active_group.scroll_key();
        let _ = tab.layout.scroll_to_anchor(tx, key, anchor);
    }

    // ---- workspace text search ----

    pub fn focus_search(&mut self, tx: &mut Tx) {
        self.sidebar_open = true;
        self.sidebar_tab = SidebarTab::Search;
        self.mark_settings_dirty();
        self.search_query.focused = true;
        self.prompt = None;
        self.palette = None;
        self.shortcuts_open = false;
        self.tree_menu = None;
        tx.focus_when_shown("search-input", true);
    }

    pub fn set_search_waker(&mut self, waker: Waker) {
        self.search_waker = Some(waker);
    }

    /// Wires the setup waker into all async workers (search fallback, images, math).
    pub fn set_media_waker(&mut self, waker: Waker) {
        self.image_store = Rc::new(ImageStore::new(waker.clone()));
        self.math.set_waker(waker);
    }

    pub fn set_git_waker(&mut self, waker: Waker) {
        self.git_waker = Some(waker);
    }

    fn search_opts(&self) -> MatchOpts {
        MatchOpts {
            match_case: self.search_match_case,
            whole_word: self.search_whole_word,
            regex: self.search_regex,
        }
    }

    fn filtered_search_files_capped(&self) -> (Vec<String>, bool) {
        let filtered =
            search_filter_files(self.files.iter().cloned(), &self.search_include.text, &self.search_exclude.text);
        let truncated = filtered.len() > self.search_max_files;
        (filtered.into_iter().take(self.search_max_files).collect(), truncated)
    }

    pub fn set_search_limits(&mut self, files: usize, hits: usize, tx: &mut Tx) {
        self.search_max_files = files.clamp(100, SEARCH_MAX_FILES_LIMIT);
        self.search_max_hits = hits.clamp(20, SEARCH_MAX_HITS_LIMIT);
        self.mark_settings_dirty();
        self.set_status(format!(
            "Search limits: {} files / {} hits",
            self.search_max_files, self.search_max_hits
        ));
        if self.search_ran && !self.search_query.text.trim().is_empty() {
            self.search_query_changed(tx);
        }
    }

    /// Moves the selected workspace-search result with wrap-around and reveals it.
    pub fn search_step(&mut self, delta: i32, tx: &mut Tx) -> bool {
        let n = self.search_hits.len();
        if n == 0 {
            return false;
        }
        let next = (self.search_selected as i64 + delta as i64).rem_euclid(n as i64) as usize;
        self.search_selected = next;
        tx.scroll_into_view(format!("search-hit-{next}"));
        true
    }

    pub fn open_selected_search_hit(&mut self, tx: &mut Tx) -> bool {
        if self.search_hits.is_empty() {
            return false;
        }
        let idx = self.search_selected.min(self.search_hits.len() - 1);
        self.open_search_hit(idx, tx);
        true
    }

    pub fn toggle_search_case(&mut self, tx: &mut Tx) {
        self.search_match_case = !self.search_match_case;
        self.search_query_changed(tx);
    }

    pub fn toggle_search_whole_word(&mut self, tx: &mut Tx) {
        self.search_whole_word = !self.search_whole_word;
        self.search_query_changed(tx);
    }

    pub fn toggle_search_regex(&mut self, tx: &mut Tx) {
        self.search_regex = !self.search_regex;
        self.search_query_changed(tx);
    }

    fn cancel_running_search(&mut self) {
        if let Some(cancel) = self.search_cancel.take() {
            cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// Called when the search query or a search option changes. Cancels older background jobs
    /// immediately, validates regexes, and arms a short logical-clock debounce when a polled
    /// runtime is available (tests with a bare `Runtime::new` fall back to running synchronously).
    pub fn search_query_changed(&mut self, tx: &mut Tx) {
        self.cancel_running_search();
        self.search_gen = self.search_gen.wrapping_add(1);
        self.search_due = None;
        self.search_pending = false;
        self.search_cancelled = false;
        self.search_hits.clear();
        self.search_selected = 0;
        self.search_files = 0;
        self.search_scanned = 0;
        let (filtered_files, files_truncated) = self.filtered_search_files_capped();
        self.search_total = filtered_files.len();
        self.search_files_truncated = files_truncated;
        self.search_truncated = false;
        self.search_error = None;
        let query = self.search_query.text.clone();
        self.search_ran = !query.trim().is_empty();
        if !self.search_ran {
            tx.cancel_wake(SEARCH_WAKE);
            return;
        }
        let opts = self.search_opts();
        if let Err(e) = compile_query(&query, opts) {
            self.search_error = Some(e);
            tx.cancel_wake(SEARCH_WAKE);
            return;
        }
        if self.search_waker.is_none() {
            self.run_search();
            return;
        }
        let due = tx.clock() + SEARCH_DEBOUNCE;
        self.search_due = Some(due);
        self.search_pending = true;
        tx.wake_at_key(SEARCH_WAKE, due);
    }

    /// Cancels a pending debounce or running background search, preserving partial hits.
    pub fn cancel_search(&mut self, tx: &mut Tx) {
        if !self.search_pending && self.search_cancel.is_none() {
            return;
        }
        self.cancel_running_search();
        self.search_gen = self.search_gen.wrapping_add(1);
        self.search_due = None;
        self.search_pending = false;
        self.search_cancelled = true;
        tx.cancel_wake(SEARCH_WAKE);
        self.set_status("Search cancelled");
    }

    fn apply_search_outcome(&mut self, out: SearchOutcome) {
        self.search_hits = out.hits;
        self.search_selected = self
            .search_selected
            .min(self.search_hits.len().saturating_sub(1));
        self.search_files = out.files;
        self.search_truncated = out.truncated;
        self.search_error = out.error;
        self.search_pending = false;
        self.search_due = None;
        self.search_cancelled = false;
        self.search_scanned = self.search_total;
        self.search_cancel = None;
    }

    fn drain_search_results(&mut self) -> bool {
        let mut changed = false;
        while let Ok(message) = self.search_rx.try_recv() {
            match message {
                SearchMessage::Progress {
                    generation,
                    scanned,
                    total,
                    files,
                    new_hits,
                    truncated,
                } => {
                    if generation != self.search_gen || !self.search_pending {
                        continue;
                    }
                    self.search_scanned = scanned;
                    self.search_total = total;
                    self.search_files = files;
                    self.search_truncated = truncated;
                    self.search_hits.extend(new_hits);
                    changed = true;
                }
                SearchMessage::Done { generation, outcome } => {
                    if generation != self.search_gen {
                        continue;
                    }
                    self.apply_search_outcome(outcome);
                    changed = true;
                }
            }
        }
        changed
    }

    fn spawn_search_job(&mut self) {
        let Some(waker) = self.search_waker.clone() else {
            self.run_search();
            return;
        };
        let generation = self.search_gen;
        let root = self.root.clone();
        let (files, files_truncated) = self.filtered_search_files_capped();
        self.search_files_truncated = files_truncated;
        self.search_total = files.len();
        self.search_scanned = 0;
        let open: std::collections::BTreeMap<String, String> = self
            .tabs
            .iter()
            .chain(self.right.iter().flat_map(|r| r.tabs.iter()))
            .map(|t| (t.rel.clone(), t.edit.text.clone()))
            .collect();
        let query = self.search_query.text.clone();
        let opts = self.search_opts();
        let max_files = self.search_max_files;
        let max_hits = self.search_max_hits;
        let sender = self.search_tx.clone();
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        self.search_cancel = Some(cancel.clone());
        let spawned = std::thread::Builder::new()
            .name("tinta-search".into())
            .spawn(move || {
                let mut last_hits = 0usize;
                let mut last_sent = 0usize;
                let mut pending_hits: Vec<SearchHit> = Vec::new();
                let out = search_workspace_inner(
                    &root,
                    &files,
                    &open,
                    &query,
                    opts,
                    max_files,
                    max_hits,
                    Some(cancel.as_ref()),
                    |progress, hits| {
                        if hits.len() > last_hits {
                            pending_hits.extend_from_slice(&hits[last_hits..]);
                            last_hits = hits.len();
                        }
                        let send_now = progress.scanned == 1
                            || progress.scanned == progress.total
                            || progress.scanned % SEARCH_PROGRESS_EVERY == 0
                            || !pending_hits.is_empty();
                        if send_now && progress.scanned != last_sent {
                            let new_hits = std::mem::take(&mut pending_hits);
                            let message = SearchMessage::Progress {
                                generation,
                                scanned: progress.scanned,
                                total: progress.total,
                                files: progress.files,
                                new_hits,
                                truncated: progress.truncated,
                            };
                            if sender.send(message).is_ok() {
                                waker();
                            }
                            last_sent = progress.scanned;
                        }
                    },
                );
                let _ = sender.send(SearchMessage::Done { generation, outcome: out });
                waker();
            });
        if spawned.is_err() {
            self.search_cancel = None;
            self.run_search();
        }
    }

    /// Runs the workspace scan synchronously (used by scenes/tests and as the no-waker fallback).
    pub fn run_search(&mut self) {
        self.cancel_running_search();
        self.search_gen = self.search_gen.wrapping_add(1);
        self.search_due = None;
        self.search_pending = false;
        self.search_cancelled = false;
        self.search_hits.clear();
        self.search_selected = 0;
        self.search_files = 0;
        self.search_scanned = 0;
        let (files, files_truncated) = self.filtered_search_files_capped();
        self.search_files_truncated = files_truncated;
        self.search_total = files.len();
        self.search_truncated = false;
        self.search_error = None;
        let query = self.search_query.text.clone();
        self.search_ran = !query.trim().is_empty();
        if !self.search_ran {
            return;
        }
        let opts = self.search_opts();
        if let Err(e) = compile_query(&query, opts) {
            self.search_error = Some(e);
            return;
        }
        let open: std::collections::BTreeMap<String, String> = self
            .tabs
            .iter()
            .chain(self.right.iter().flat_map(|r| r.tabs.iter()))
            .map(|t| (t.rel.clone(), t.edit.text.clone()))
            .collect();
        let out = search_workspace(
            &self.root,
            &files,
            &open,
            &query,
            opts,
            self.search_max_files,
            self.search_max_hits,
        );
        self.apply_search_outcome(out);
    }

    pub fn workspace_replace_pending(&self) -> bool {
        self.workspace_replace_pending
    }

    pub fn can_undo_workspace_replace(&self) -> bool {
        !self.workspace_undo_stack.is_empty()
    }

    pub fn can_redo_workspace_replace(&self) -> bool {
        !self.workspace_redo_stack.is_empty()
    }

    fn replace_journal_path(&self) -> Option<PathBuf> {
        let path = self.persist_path.as_ref()?;
        let root = self.root.to_string_lossy();
        Some(crate::settings::replace_journal_path(path, &self.window_id, &root))
    }

    /// Streams the undo/redo stacks to disk so workspace Replace All stays reversible across
    /// restarts without buffering large file contents in memory.
    fn save_replace_journal(&self) {
        let Some(path) = self.replace_journal_path() else { return };
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if self.workspace_undo_stack.is_empty() && self.workspace_redo_stack.is_empty() {
            let _ = std::fs::remove_file(&path);
            return;
        }
        let tmp = path.with_extension("journal.tmp");
        let result = (|| -> std::io::Result<()> {
            let file = std::fs::File::create(&tmp)?;
            let mut writer = BufWriter::new(file);
            write_replace_stacks(&mut writer, &self.workspace_undo_stack, &self.workspace_redo_stack)?;
            writer.flush()?;
            drop(writer);
            if std::fs::rename(&tmp, &path).is_err() {
                let _ = std::fs::remove_file(&path);
                std::fs::rename(&tmp, &path)?;
            }
            Ok(())
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
    }

    fn load_replace_journal(&mut self) {
        let Some(path) = self.replace_journal_path() else { return };
        let Ok(file) = std::fs::File::open(&path) else { return };
        let len = file.metadata().map(|m| m.len()).unwrap_or(0);
        let mut reader = BufReader::new(file);
        if let Some((undo, redo)) = read_replace_stacks(&mut reader, len) {
            self.workspace_undo_stack = undo;
            self.workspace_redo_stack = redo;
        }
    }

    /// Replaces every current query match across the filtered workspace files. With a search
    /// waker wired the scan/writes for closed files run on a worker thread; open buffers are
    /// edited on the UI thread when the result arrives. Keeps an undo snapshot per call.
    pub fn replace_in_workspace(&mut self, tx: &mut Tx) -> usize {
        if self.workspace_replace_pending {
            self.set_status("Workspace replace already running");
            return 0;
        }
        let query = self.search_query.text.clone();
        if query.trim().is_empty() {
            self.set_status("Enter a search query to replace");
            return 0;
        }
        let opts = self.search_opts();
        if let Err(e) = compile_query(&query, opts) {
            self.search_error = Some(e.clone());
            self.set_status(format!("Replace failed: {e}"));
            return 0;
        }
        let template = self.search_replace.text.clone();
        let (files, files_truncated) = self.filtered_search_files_capped();
        self.search_files_truncated = files_truncated;
        let open: std::collections::BTreeMap<String, String> = self
            .tabs
            .iter()
            .chain(self.right.iter().flat_map(|r| r.tabs.iter()))
            .map(|t| (t.rel.clone(), t.edit.text.clone()))
            .collect();
        if let Some(waker) = self.search_waker.clone() {
            self.workspace_replace_pending = true;
            self.set_status("Replacing across workspace…");
            let root = self.root.clone();
            let sender = self.workspace_replace_tx.clone();
            let worker_query = query.clone();
            let worker_template = template.clone();
            let worker_files = files.clone();
            let worker_open = open.clone();
            let spawned = std::thread::Builder::new()
                .name("tinta-replace".into())
                .spawn(move || {
                    let done = run_workspace_replace_job(
                        &root,
                        &worker_files,
                        &worker_open,
                        &worker_query,
                        opts,
                        &worker_template,
                    );
                    if sender.send(done).is_ok() {
                        waker();
                    }
                });
            if spawned.is_ok() {
                return 0;
            }
            self.workspace_replace_pending = false;
        }
        let done = run_workspace_replace_job(&self.root, &files, &open, &query, opts, &template);
        let count: usize = done.entries.iter().map(|e| e.count).sum();
        self.finish_workspace_replace(done, tx);
        count
    }

    fn finish_workspace_replace(&mut self, done: WorkspaceReplaceDone, tx: &mut Tx) -> usize {
        let WorkspaceReplaceDone { entries, failures } = done;
        if entries.is_empty() {
            self.set_status(if failures > 0 {
                "No matches replaced (some files could not be read or written)"
            } else {
                "No matches to replace"
            });
            return 0;
        }
        let mut applied: Vec<WorkspaceReplaceEntry> = Vec::new();
        let mut changed_open: Vec<String> = Vec::new();
        let mut changed_disk: Vec<String> = Vec::new();
        let mut skipped = 0usize;
        let mut occurrences = 0usize;
        for entry in entries {
            if entry.was_open {
                let mut edited = false;
                let original_len = entry.before.len();
                for tab in self.tabs.iter_mut() {
                    if tab.rel == entry.rel && tab.edit.text == entry.before {
                        tab.edit.undo_group(|edit| {
                            edit.set_selection(0, original_len);
                            edit.insert(&entry.after);
                        });
                        edited = true;
                    }
                }
                if let Some(right) = self.right.as_mut() {
                    for tab in right.tabs.iter_mut() {
                        if tab.rel == entry.rel && tab.edit.text == entry.before {
                            tab.edit.undo_group(|edit| {
                                edit.set_selection(0, original_len);
                                edit.insert(&entry.after);
                            });
                            edited = true;
                        }
                    }
                }
                if edited {
                    occurrences += entry.count;
                    changed_open.push(entry.rel.clone());
                    applied.push(entry);
                } else {
                    skipped += entry.count;
                }
            } else {
                occurrences += entry.count;
                changed_disk.push(entry.rel.clone());
                applied.push(entry);
            }
        }
        let applied_files = applied.len();
        if occurrences == 0 {
            self.set_status("No matches to replace");
            return 0;
        }
        self.workspace_undo_stack.push(WorkspaceReplaceUndo { entries: applied });
        if self.workspace_undo_stack.len() > 10 {
            self.workspace_undo_stack.remove(0);
        }
        self.workspace_redo_stack.clear();
        self.save_replace_journal();
        for rel in changed_open.iter().chain(changed_disk.iter()) {
            self.lsp_sync_rel(rel);
        }
        if !changed_open.is_empty() {
            self.signature_cache = None;
            self.note_edit(tx);
            self.sync_find_after_edit();
            self.sync_active_folds();
        }
        if !changed_disk.is_empty() {
            self.refresh_files();
            if !self.demo {
                self.rebuild_changes();
            }
        }
        self.recompute_all_folds();
        self.invalidate_workspace_symbols();
        self.run_search();
        let mut msg = format!(
            "Replaced {occurrences} occurrence{} in {applied_files} file{}",
            if occurrences == 1 { "" } else { "s" },
            if applied_files == 1 { "" } else { "s" }
        );
        if skipped > 0 {
            msg.push_str(&format!(" · skipped {skipped} changed"));
        }
        if failures > 0 {
            msg.push_str(&format!(" · {failures} unreadable"));
        }
        self.set_status(msg);
        occurrences
    }

    fn drain_workspace_replace(&mut self, tx: &mut Tx) -> bool {
        let mut changed = false;
        while let Ok(done) = self.workspace_replace_rx.try_recv() {
            self.workspace_replace_pending = false;
            self.finish_workspace_replace(done, tx);
            changed = true;
        }
        changed
    }

    /// Reverts the most recent workspace Replace All. Open buffers and closed files are restored
    /// only if they still match the text written by that replace; otherwise they are skipped as
    /// changed since. Repeated calls undo older stack entries.
    pub fn undo_workspace_replace(&mut self, tx: &mut Tx) -> usize {
        if self.workspace_replace_pending {
            self.set_status("Wait for workspace replace to finish");
            return 0;
        }
        let Some(undo) = self.workspace_undo_stack.pop() else {
            self.set_status("No workspace replace to undo");
            return 0;
        };
        let mut occurrences = 0usize;
        let mut files = 0usize;
        let mut skipped = 0usize;
        let mut changed_open: Vec<String> = Vec::new();
        let mut changed_disk: Vec<String> = Vec::new();
        let mut redo_entries: Vec<WorkspaceReplaceEntry> = Vec::new();
        for entry in undo.entries {
            let redo_entry = entry.clone();
            let open_now = self
                .tabs
                .iter()
                .chain(self.right.iter().flat_map(|r| r.tabs.iter()))
                .any(|t| t.rel == entry.rel);
            if open_now {
                let mut reverted = false;
                let original_len = entry.after.len();
                for tab in self.tabs.iter_mut() {
                    if tab.rel == entry.rel && tab.edit.text == entry.after {
                        tab.edit.undo_group(|edit| {
                            edit.set_selection(0, original_len);
                            edit.insert(&entry.before);
                        });
                        reverted = true;
                    }
                }
                if let Some(right) = self.right.as_mut() {
                    for tab in right.tabs.iter_mut() {
                        if tab.rel == entry.rel && tab.edit.text == entry.after {
                            tab.edit.undo_group(|edit| {
                                edit.set_selection(0, original_len);
                                edit.insert(&entry.before);
                            });
                            reverted = true;
                        }
                    }
                }
                if reverted {
                    occurrences += entry.count;
                    files += 1;
                    changed_open.push(entry.rel);
                    redo_entries.push(redo_entry);
                } else {
                    skipped += entry.count;
                }
            } else {
                let abs = self.root.join(&entry.rel);
                match std::fs::read_to_string(&abs) {
                    Ok(text) if text == entry.after && std::fs::write(&abs, &entry.before).is_ok() => {
                        occurrences += entry.count;
                        files += 1;
                        changed_disk.push(entry.rel);
                        redo_entries.push(redo_entry);
                    }
                    _ => skipped += entry.count,
                }
            }
        }
        if !redo_entries.is_empty() {
            self.workspace_redo_stack.push(WorkspaceReplaceUndo { entries: redo_entries });
            if self.workspace_redo_stack.len() > 10 {
                self.workspace_redo_stack.remove(0);
            }
            self.save_replace_journal();
        }
        if occurrences == 0 {
            self.set_status("Workspace files changed since replace; nothing undone");
            return 0;
        }
        for rel in changed_open.iter().chain(changed_disk.iter()) {
            self.lsp_sync_rel(rel);
        }
        if !changed_open.is_empty() {
            self.signature_cache = None;
            self.note_edit(tx);
            self.sync_find_after_edit();
            self.sync_active_folds();
        }
        if !changed_disk.is_empty() {
            self.refresh_files();
            if !self.demo {
                self.rebuild_changes();
            }
        }
        self.recompute_all_folds();
        self.invalidate_workspace_symbols();
        self.run_search();
        let mut msg = format!(
            "Undid workspace replace: reverted {occurrences} occurrence{} in {files} file{}",
            if occurrences == 1 { "" } else { "s" },
            if files == 1 { "" } else { "s" }
        );
        if skipped > 0 {
            msg.push_str(&format!(" · skipped {skipped} changed"));
        }
        self.set_status(msg);
        occurrences
    }

    /// Re-applies the most recently undone workspace replace, skipping files changed since.
    pub fn redo_workspace_replace(&mut self, tx: &mut Tx) -> usize {
        if self.workspace_replace_pending {
            self.set_status("Wait for workspace replace to finish");
            return 0;
        }
        let Some(redo) = self.workspace_redo_stack.pop() else {
            self.set_status("No workspace replace to redo");
            return 0;
        };
        let mut occurrences = 0usize;
        let mut files = 0usize;
        let mut skipped = 0usize;
        let mut changed_open: Vec<String> = Vec::new();
        let mut changed_disk: Vec<String> = Vec::new();
        let mut undo_entries: Vec<WorkspaceReplaceEntry> = Vec::new();
        for entry in redo.entries {
            let undo_entry = entry.clone();
            let open_now = self
                .tabs
                .iter()
                .chain(self.right.iter().flat_map(|r| r.tabs.iter()))
                .any(|t| t.rel == entry.rel);
            if open_now {
                let mut reverted = false;
                let original_len = entry.before.len();
                for tab in self.tabs.iter_mut() {
                    if tab.rel == entry.rel && tab.edit.text == entry.before {
                        tab.edit.undo_group(|edit| {
                            edit.set_selection(0, original_len);
                            edit.insert(&entry.after);
                        });
                        reverted = true;
                    }
                }
                if let Some(right) = self.right.as_mut() {
                    for tab in right.tabs.iter_mut() {
                        if tab.rel == entry.rel && tab.edit.text == entry.before {
                            tab.edit.undo_group(|edit| {
                                edit.set_selection(0, original_len);
                                edit.insert(&entry.after);
                            });
                            reverted = true;
                        }
                    }
                }
                if reverted {
                    occurrences += entry.count;
                    files += 1;
                    changed_open.push(entry.rel);
                    undo_entries.push(undo_entry);
                } else {
                    skipped += entry.count;
                }
            } else {
                let abs = self.root.join(&entry.rel);
                match std::fs::read_to_string(&abs) {
                    Ok(text) if text == entry.before && std::fs::write(&abs, &entry.after).is_ok() => {
                        occurrences += entry.count;
                        files += 1;
                        changed_disk.push(entry.rel);
                        undo_entries.push(undo_entry);
                    }
                    _ => skipped += entry.count,
                }
            }
        }
        if !undo_entries.is_empty() {
            self.workspace_undo_stack.push(WorkspaceReplaceUndo { entries: undo_entries });
            if self.workspace_undo_stack.len() > 10 {
                self.workspace_undo_stack.remove(0);
            }
            self.save_replace_journal();
        }
        if occurrences == 0 {
            self.set_status("Workspace files changed since replace; nothing redone");
            return 0;
        }
        for rel in changed_open.iter().chain(changed_disk.iter()) {
            self.lsp_sync_rel(rel);
        }
        if !changed_open.is_empty() {
            self.signature_cache = None;
            self.note_edit(tx);
            self.sync_find_after_edit();
            self.sync_active_folds();
        }
        if !changed_disk.is_empty() {
            self.refresh_files();
            if !self.demo {
                self.rebuild_changes();
            }
        }
        self.recompute_all_folds();
        self.invalidate_workspace_symbols();
        self.run_search();
        let mut msg = format!(
            "Redid workspace replace: applied {occurrences} occurrence{} in {files} file{}",
            if occurrences == 1 { "" } else { "s" },
            if files == 1 { "" } else { "s" }
        );
        if skipped > 0 {
            msg.push_str(&format!(" · skipped {skipped} changed"));
        }
        self.set_status(msg);
        occurrences
    }

    /// Replaces only the currently selected workspace-search result in its open buffer.
    pub fn replace_selected_search_hit(&mut self, tx: &mut Tx) -> bool {
        if self.search_hits.is_empty() {
            self.set_status("No search result selected");
            return false;
        }
        let idx = self.search_selected.min(self.search_hits.len() - 1);
        self.replace_search_hit(idx, tx)
    }

    /// Replaces a single workspace-search result. The file opens as a dirty buffer (undo with
    /// normal editor undo); stale byte offsets are revalidated against the current text first.
    pub fn replace_search_hit(&mut self, index: usize, tx: &mut Tx) -> bool {
        let Some(hit) = self.search_hits.get(index).cloned() else { return false };
        let query = self.search_query.text.clone();
        let opts = self.search_opts();
        if let Err(e) = compile_query(&query, opts) {
            self.search_error = Some(e.clone());
            self.set_status(format!("Replace failed: {e}"));
            return false;
        }
        self.open_file(&hit.rel);
        if self.active_tab().map(|t| t.rel.as_str()) != Some(hit.rel.as_str()) {
            self.set_status(format!("Could not open {} for replace", hit.rel));
            return false;
        }
        let template = self.search_replace.text.clone();
        let line = hit.line.saturating_sub(1);
        let Some(tab) = self.tabs.get_mut(self.active) else { return false };
        let text = tab.edit.text.clone();
        let matched = find_matches_with(&text, &query, opts).ok().and_then(|matches| {
            matches.into_iter().min_by_key(|&(s, _)| {
                let ml = line_col_at(&text, s).0;
                (ml.abs_diff(line), s.abs_diff(hit.start))
            })
        });
        let Some((start, end)) = matched else {
            self.set_status(format!("No matches for \"{query}\" in {}", hit.rel));
            return false;
        };
        let Some(replacement) = replacement_text_for_match(&text, &query, opts, &template, start, end)
        else {
            self.set_status("Could not resolve replacement for this match");
            return false;
        };
        tab.edit.undo_group(|edit| {
            edit.set_selection(start, end);
            edit.insert(&replacement);
        });
        let caret = start + replacement.len();
        tab.edit.set_caret(caret.min(tab.edit.text.len()));
        let new_line = line_col_at(&tab.edit.text, caret.min(tab.edit.text.len())).0 + 1;
        self.after_editor_command(tx);
        self.invalidate_workspace_symbols();
        self.run_search();
        self.set_status(format!("Replaced match in {}:{}", hit.rel, new_line));
        true
    }

    pub fn open_search_hit(&mut self, index: usize, tx: &mut Tx) {
        let Some(hit) = self.search_hits.get(index).cloned() else { return };
        let origin = self.current_nav_point();
        self.open_file(&hit.rel);
        self.search_selected = index;
        if self.active_tab().map(|t| t.rel.as_str()) != Some(hit.rel.as_str()) {
            self.set_status(format!("Could not open {}", hit.rel));
            return;
        }
        let query = self.search_query.text.clone();
        let opts = self.search_opts();
        let mut line = hit.line.saturating_sub(1);
        let mut found = false;
        let mut scrolled = false;
        let active_group = self.active_group;
        if let Some(tab) = self.tabs.get_mut(self.active) {
            let text = &tab.edit.text;
            let matched = find_matches_with(text, &query, opts).ok().and_then(|matches| {
                matches.into_iter().min_by_key(|&(s, _)| {
                    let ml = line_col_at(text, s).0;
                    (ml.abs_diff(line), s.abs_diff(hit.start))
                })
            });
            if let Some((start, end)) = matched {
                let line0 = line_col_at(text, start).0;
                tab.edit.set_selection(start, end);
                // If the editor is already laid out, land exactly on the matched line.
                let anchor = SourceAnchor::at_line(line0.saturating_sub(2));
                let key = active_group.scroll_key();
                scrolled = tab.layout.scroll_to_anchor(tx, key, anchor).is_some();
                line = line0;
                found = true;
            } else {
                let last_line = text.split('\n').count().saturating_sub(1);
                line = line.min(last_line);
                let start = byte_at_line_col(text, line, 0);
                tab.edit.set_caret(start);
                let anchor = SourceAnchor::at_line(line.saturating_sub(2));
                let key = active_group.scroll_key();
                scrolled = tab.layout.scroll_to_anchor(tx, key, anchor).is_some();
            }
        }
        // A freshly opened tab has no layout snapshot yet: queue an approximate jump (line height
        // matches the editor style in ui.rs) so the first rendered frame is already at the hit.
        if !scrolled {
            let line_height = (self.font_size * 1.55).round().max(1.0);
            let y = (line as f32 * line_height).max(0.0);
            let key = active_group.scroll_key();
            tx.scroll_to_instant(key, 0.0, y);
        }
        self.focus_editor(tx);
        if found {
            self.set_status(format!("{}:{}", hit.rel, line + 1));
        } else {
            self.set_status(format!("No matches for \"{query}\" in {}", hit.rel));
        }
        self.commit_nav_jump(origin);
    }

    // ---- prompt (new file / folder, rename, delete) ----

    fn open_prompt(&mut self, prompt: Prompt, tx: &mut Tx) {
        self.cancel_auto_completion();
        if !matches!(prompt.kind, PromptKind::RenameSymbol { .. }) {
            self.rename_lsp = None;
        }
        self.cancel_hover();
        self.palette = None;
        self.completion = None;
        self.tree_menu = None;
        self.tab_menu = None;
        self.shortcuts_open = false;
        let focus_card = matches!(
            prompt.kind,
            PromptKind::Delete { .. }
                | PromptKind::Discard { .. }
                | PromptKind::DeleteBranch { .. }
                | PromptKind::ForceDeleteBranch { .. }
                | PromptKind::CloseTab { .. }
                | PromptKind::SkipOperation
                | PromptKind::Quit
                | PromptKind::CloseWindow
        );
        self.prompt = Some(prompt);
        if focus_card {
            tx.focus_when_shown("prompt-card", true);
        } else {
            tx.focus_when_shown("prompt-input", true);
        }
    }

    pub fn open_new_branch_prompt(&mut self, tx: &mut Tx) {
        if !self.is_git {
            self.set_status("This folder is not a git repository");
            return;
        }
        let mut input = TextEdit::new("");
        input.focused = true;
        self.open_prompt(Prompt { kind: PromptKind::NewBranch, input, error: None }, tx);
    }

    pub fn open_rename_branch_prompt(&mut self, old: String, tx: &mut Tx) {
        let mut input = TextEdit::new(old.clone());
        input.focused = true;
        input.set_selection(0, old.len());
        self.open_prompt(Prompt { kind: PromptKind::RenameBranch { old }, input, error: None }, tx);
    }

    pub fn open_delete_branch_prompt(&mut self, name: String, tx: &mut Tx) {
        self.open_prompt(
            Prompt { kind: PromptKind::DeleteBranch { name }, input: TextEdit::new(""), error: None },
            tx,
        );
    }

    /// Dismisses the quit dialog and exits, discarding unsaved buffers intentionally.
    pub fn discard_quit(&mut self, tx: &mut Tx) {
        if !matches!(self.prompt.as_ref().map(|p| &p.kind), Some(PromptKind::Quit)) {
            return;
        }
        self.prompt = None;
        self.flush_settings();
        tx.quit();
    }

    /// Dismisses the close-window save dialog and closes only this window.
    pub fn discard_close_window(&mut self, tx: &mut Tx) {
        if !matches!(self.prompt.as_ref().map(|p| &p.kind), Some(PromptKind::CloseWindow)) {
            return;
        }
        self.prompt = None;
        self.flush_settings();
        tx.close_window();
    }

    /// Dismisses the close-tab save dialog without touching the tab.
    pub fn discard_close_prompt(&mut self, tx: &mut Tx) {
        let idx = match self.prompt.as_ref().map(|p| &p.kind) {
            Some(PromptKind::CloseTab { index }) => *index,
            _ => return,
        };
        self.prompt = None;
        self.close_tab(idx);
        if self.tabs.get(self.active).is_some() {
            self.focus_editor(tx);
        } else {
            tx.blur();
        }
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

    pub fn open_open_folder_prompt(&mut self, tx: &mut Tx) {
        let mut input = TextEdit::new("");
        input.focused = true;
        self.open_prompt(Prompt { kind: PromptKind::OpenFolder, input, error: None }, tx);
    }

    /// Opens a folder path in a new window. Relative paths resolve from the current workspace.
    pub fn open_folder_in_new_window(&mut self, raw: &str) -> Result<(), String> {
        let raw = raw.trim();
        if raw.is_empty() {
            return Err("Enter a folder path".to_string());
        }
        let home = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from);
        let expanded = if raw == "~" {
            home.ok_or_else(|| "Cannot resolve home folder".to_string())?
        } else if let Some(rest) = raw
            .strip_prefix("~/")
            .or_else(|| raw.strip_prefix("~\\"))
        {
            home.ok_or_else(|| "Cannot resolve home folder".to_string())?.join(rest)
        } else {
            PathBuf::from(raw)
        };
        let candidate = if expanded.is_absolute() {
            expanded
        } else {
            self.root.join(expanded)
        };
        let abs = std::fs::canonicalize(&candidate)
            .map_err(|e| format!("Cannot open {}: {e}", candidate.display()))?;
        if !abs.is_dir() {
            return Err(format!("{} is not a folder", abs.display()));
        }
        self.window_request = Some((abs, None));
        self.set_status("Opening folder in a new window…");
        Ok(())
    }

    /// Opens the system folder/file dialog on a worker thread and applies the result on poll.
    fn open_native_picker(&mut self, kind: NativePickerKind) -> bool {
        let waker = self.git_waker.clone();
        let sender = self.picker_tx.clone();
        self.set_status(match kind {
            NativePickerKind::Folder => "Opening folder picker…",
            NativePickerKind::File => "Opening file picker…",
        });
        let spawned = std::thread::Builder::new()
            .name("tinta-picker".into())
            .spawn(move || {
                let result = run_native_picker(kind);
                if sender.send(PickerOutcome { kind, result }).is_ok() {
                    if let Some(waker) = waker {
                        waker();
                    }
                }
            });
        if spawned.is_err() {
            self.set_status("Could not open the system picker");
            return false;
        }
        true
    }

    pub fn open_folder_picker(&mut self) -> bool {
        self.open_native_picker(NativePickerKind::Folder)
    }

    pub fn open_file_picker(&mut self) -> bool {
        self.open_native_picker(NativePickerKind::File)
    }

    fn apply_picker_outcome(&mut self, out: PickerOutcome) -> bool {
        match out.result {
            Ok(raw) => {
                let raw = raw.trim().to_string();
                if raw.is_empty() {
                    self.set_status("Picker cancelled");
                    return true;
                }
                let path = PathBuf::from(&raw);
                match out.kind {
                    NativePickerKind::Folder => match self.open_folder_in_new_window(&raw) {
                        Ok(()) => {}
                        Err(e) => self.set_status(e),
                    },
                    NativePickerKind::File => {
                        if !path.is_file() {
                            self.set_status(format!("{} is not a file", path.display()));
                        } else {
                            let parent = path.parent().map(PathBuf::from).unwrap_or_else(|| self.root.clone());
                            let name = path.file_name().map(|n| n.to_string_lossy().into_owned());
                            self.window_request = Some((parent, name));
                            self.set_status("Opening file in a new window…");
                        }
                    }
                }
            }
            Err(e) => {
                let lower = e.to_lowercase();
                let cancelled = lower.contains("cancel")
                    || lower.contains("user canceled")
                    || lower.contains("-128")
                    || lower.contains("exit 255")
                    || lower.contains("exit 1");
                if cancelled {
                    self.set_status("Picker cancelled");
                } else {
                    self.set_status(format!("Picker failed: {e}"));
                }
            }
        }
        true
    }

    fn drain_picker_results(&mut self) -> bool {
        let mut changed = false;
        while let Ok(out) = self.picker_rx.try_recv() {
            changed |= self.apply_picker_outcome(out);
        }
        changed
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
        self.open_prompt(
            Prompt { kind: PromptKind::Delete { path }, input: TextEdit::new(""), error: None },
            tx,
        );
    }

    fn send_path_to_trash(&self, rel: &str) -> Result<(), String> {
        let abs = self.root.join(rel);
        if self.trash_override_dir.is_none() && !crate::trash::platform_supported() {
            return Err("Trash is not available on this platform".to_string());
        }
        if let Some(dir) = &self.trash_override_dir {
            std::fs::create_dir_all(dir)
                .map_err(|e| format!("Could not create Trash folder: {e}"))?;
            let name = file_name(rel);
            let mut dest = dir.join(name);
            let mut n = 1usize;
            while dest.exists() {
                dest = dir.join(format!("{name}-{n}"));
                n += 1;
            }
            return std::fs::rename(&abs, &dest)
                .map_err(|e| format!("Could not move {rel} to Trash: {e}"));
        }
        crate::trash::move_to_trash(&abs)
    }

    /// Moves a file or folder (and any open tabs, folds, diagnostics and LSP documents under it)
    /// from one workspace-relative path to another, refreshing the Explorer and git state.
    pub fn move_path(&mut self, old_rel: &str, new_rel: &str) -> Result<(), String> {
        if old_rel == new_rel {
            return Ok(());
        }
        let old_abs = self.root.join(old_rel);
        let is_dir = old_abs.is_dir();
        let new_rel = normalize_rel(new_rel, is_dir)?;
        if new_rel == old_rel {
            return Ok(());
        }
        let new_abs = self.root.join(&new_rel);
        if !old_abs.exists() {
            self.refresh_files();
            return Err(format!("{old_rel} no longer exists"));
        }
        if is_dir && new_rel.starts_with(&format!("{old_rel}/")) {
            return Err(format!("Cannot move {old_rel} inside itself"));
        }
        // Collision detection must look at the directory entry itself: `exists()` follows
        // symlinks, so a dangling link or a link to the source would otherwise be replaced.
        let new_meta = std::fs::symlink_metadata(&new_abs).ok();
        let new_exists = new_meta.is_some();
        let same_file = match &new_meta {
            Some(meta) if !meta.file_type().is_symlink() => {
                match (std::fs::canonicalize(&old_abs), std::fs::canonicalize(&new_abs)) {
                    (Ok(a), Ok(b)) => a == b,
                    _ => false,
                }
            }
            _ => false,
        };
        if new_exists && !same_file {
            return Err(format!("{new_rel} already exists"));
        }
        let was_expanded = is_dir && self.tree.is_expanded(old_rel);
        ensure_no_symlink_path(&self.root, &new_rel)?;
        if let Some(parent) = new_abs.parent() {
            if let Err(e) = std::fs::create_dir_all(parent) {
                return Err(format!("Could not create folder for {new_rel}: {e}"));
            }
        }
        let rename_result = if same_file {
            // Case-only rename on a case-insensitive filesystem: move through a temporary name
            // so the case change is recorded instead of being rejected as a collision.
            let parent = new_abs.parent().map(Path::to_path_buf).unwrap_or_else(|| self.root.clone());
            let stamp = SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let tmp = parent.join(format!(".tinta-rename-{}-{stamp}", std::process::id()));
            match std::fs::rename(&old_abs, &tmp) {
                Ok(()) => match std::fs::rename(&tmp, &new_abs) {
                    Ok(()) => Ok(()),
                    Err(e) => {
                        let _ = std::fs::rename(&tmp, &old_abs);
                        Err(e)
                    }
                },
                Err(e) => Err(e),
            }
        } else {
            std::fs::rename(&old_abs, &new_abs)
        };
        if let Err(e) = rename_result {
            return Err(format!("Could not move {old_rel} → {new_rel}: {e}"));
        }
        let prefix = format!("{old_rel}/");
        let map_rel = |rel: &str| -> Option<String> {
            if rel == old_rel {
                Some(new_rel.clone())
            } else {
                rel.strip_prefix(&prefix).map(|rest| format!("{new_rel}/{rest}"))
            }
        };
        let renamed: Vec<(String, String)> = self
            .tabs
            .iter()
            .chain(self.right.iter().flat_map(|r| r.tabs.iter()))
            .filter_map(|tab| map_rel(&tab.rel).map(|next| (tab.rel.clone(), next)))
            .collect();
        for tab in self
            .tabs
            .iter_mut()
            .chain(self.right.iter_mut().flat_map(|r| r.tabs.iter_mut()))
        {
            if let Some(next) = map_rel(&tab.rel) {
                tab.rel = next;
                tab.kind = kind_for(&tab.rel);
            }
        }
        for (old, new) in &renamed {
            self.lsp.close_document(old);
            let text = self
                .tabs
                .iter()
                .chain(self.right.iter().flat_map(|r| r.tabs.iter()))
                .find(|t| &t.rel == new)
                .map(|t| t.edit.text.clone());
            if let Some(text) = text {
                self.lsp.open_document(new, &text);
            }
        }
        let old_diags = std::mem::take(&mut self.diagnostics);
        for (rel, ds) in old_diags {
            self.diagnostics.insert(map_rel(&rel).unwrap_or(rel), ds);
        }
        let old_folds = std::mem::take(&mut self.folds);
        for (rel, folds) in old_folds {
            self.folds.insert(map_rel(&rel).unwrap_or(rel), folds);
        }
        if let Some((staged, rel)) = self.change_filter.take() {
            self.change_filter = Some((staged, map_rel(&rel).unwrap_or(rel)));
        }
        self.tree_menu = None;
        self.find = None;
        self.tree_drop_target = None;
        self.tree_drop_copy = false;
        self.refresh_files();
        if was_expanded {
            self.tree.set_expanded(&new_rel, true);
        }
        self.tree.expand_to(&new_rel);
        self.tree.select(&new_rel);
        if !self.demo {
            self.rebuild_changes();
        }
        self.mark_settings_dirty();
        self.sync_active_folds();
        self.invalidate_workspace_symbols();
        Ok(())
    }

    /// Starts an inline rename of a tree row, selecting the filename stem for files.
    pub fn begin_tree_rename(&mut self, id: &str) -> bool {
        if self.show_changes || self.show_history || self.tree.editing().is_some() {
            return false;
        }
        if self.tree.get(id).is_none() {
            self.set_status("Select a file or folder to rename");
            return false;
        }
        let base = file_name(id).to_string();
        if !self.tree.begin_edit_stem(id, base) {
            self.set_status("Cannot rename this item");
            return false;
        }
        self.sidebar_open = true;
        self.sidebar_tab = SidebarTab::Files;
        self.mark_settings_dirty();
        self.tree_menu = None;
        self.tree_drop_target = None;
        self.tree_drop_copy = false;
        true
    }

    /// Commits an inline Explorer rename. Invalid or colliding names reopen the inline editor.
    pub fn finish_tree_rename(&mut self, id: &str, draft: &str, tx: &mut Tx) {
        let draft = draft.trim();
        let parent = id.rsplit_once('/').map(|(d, _)| d).unwrap_or("");
        let joined = if parent.is_empty() { draft.to_string() } else { format!("{parent}/{draft}") };
        let is_dir = self
            .tree
            .get(id)
            .map(|n| n.dir)
            .unwrap_or_else(|| self.root.join(id).is_dir());
        let new_rel = match normalize_rel(&joined, is_dir) {
            Ok(r) => r,
            Err(e) => {
                self.set_status(e);
                self.tree.begin_edit(id, draft);
                return;
            }
        };
        if new_rel == id {
            let _ = tx;
            return;
        }
        match self.move_path(id, &new_rel) {
            Ok(()) => {
                self.set_status(format!("Renamed {id} → {new_rel}"));
                let _ = tx;
            }
            Err(e) => {
                self.set_status(e);
                self.tree.begin_edit(id, draft);
            }
        }
    }

    /// Whether a tree drag may move `src` into the folder `target_dir` (empty = workspace root).
    pub fn can_move_tree_entry(&self, src: &str, target_dir: &str) -> bool {
        if src.is_empty() || self.tree.get(src).is_none() {
            return false;
        }
        let current_parent = src.rsplit_once('/').map(|(d, _)| d).unwrap_or("");
        if current_parent == target_dir {
            return false;
        }
        if src == target_dir
            || (!target_dir.is_empty() && target_dir.starts_with(&format!("{src}/")))
        {
            return false;
        }
        if !target_dir.is_empty() {
            let is_target_dir = self
                .tree
                .get(target_dir)
                .map(|n| n.dir)
                .unwrap_or_else(|| self.root.join(target_dir).is_dir());
            if !is_target_dir {
                return false;
            }
        }
        let dest = if target_dir.is_empty() {
            file_name(src).to_string()
        } else {
            format!("{target_dir}/{}", file_name(src))
        };
        self.tree.get(&dest).is_none() && !self.root.join(&dest).exists()
    }

    /// Moves a dragged Explorer file/folder into `target_dir` (empty = workspace root).
    pub fn move_tree_entry(&mut self, src: &str, target_dir: &str, tx: &mut Tx) -> bool {
        self.tree_drop_target = None;
        self.tree_drop_copy = false;
        if !self.can_move_tree_entry(src, target_dir) {
            let current_parent = src.rsplit_once('/').map(|(d, _)| d).unwrap_or("");
            let dest = if target_dir.is_empty() {
                file_name(src).to_string()
            } else {
                format!("{target_dir}/{}", file_name(src))
            };
            if current_parent != target_dir {
                if self.root.join(&dest).exists() || self.tree.get(&dest).is_some() {
                    self.set_status(format!("{dest} already exists"));
                } else {
                    self.set_status(format!("Cannot move {src} here"));
                }
            }
            return false;
        }
        let dest = if target_dir.is_empty() {
            file_name(src).to_string()
        } else {
            format!("{target_dir}/{}", file_name(src))
        };
        match self.move_path(src, &dest) {
            Ok(()) => {
                self.set_status(format!("Moved {src} → {dest}"));
                let _ = tx;
                true
            }
            Err(e) => {
                self.set_status(e);
                false
            }
        }
    }

    /// Whether a tree drag may copy `src` into `target_dir` (empty = workspace root).
    /// Copying into the same folder duplicates; name collisions get a unique "copy" suffix.
    pub fn can_copy_tree_entry(&self, src: &str, target_dir: &str) -> bool {
        if src.is_empty() || self.tree.get(src).is_none() {
            return false;
        }
        if src == target_dir
            || (!target_dir.is_empty() && target_dir.starts_with(&format!("{src}/")))
        {
            return false;
        }
        if !target_dir.is_empty() {
            let is_target_dir = self
                .tree
                .get(target_dir)
                .map(|n| n.dir)
                .unwrap_or_else(|| self.root.join(target_dir).is_dir());
            if !is_target_dir {
                return false;
            }
        }
        true
    }

    fn unique_copy_dest(&self, src: &str, target_dir: &str) -> String {
        let base = file_name(src);
        let src_parent = src.rsplit_once('/').map(|(d, _)| d).unwrap_or("");
        let is_dir = self
            .tree
            .get(src)
            .map(|n| n.dir)
            .unwrap_or_else(|| self.root.join(src).is_dir());
        let join = |name: &str| {
            if target_dir.is_empty() {
                name.to_string()
            } else {
                format!("{target_dir}/{name}")
            }
        };
        let occupied = |rel: &str| {
            std::fs::symlink_metadata(self.root.join(rel)).is_ok() || self.tree.get(rel).is_some()
        };
        let wants_copy_name = src_parent == target_dir;
        if !wants_copy_name {
            let plain = join(base);
            if !occupied(&plain) {
                return plain;
            }
        }
        for n in 0..10_000usize {
            let suffix = if n == 0 {
                " copy".to_string()
            } else {
                format!(" copy {}", n + 1)
            };
            let candidate = if is_dir {
                format!("{base}{suffix}")
            } else if let Some((stem, ext)) = base.rsplit_once('.') {
                if stem.is_empty() || ext.is_empty() {
                    format!("{base}{suffix}")
                } else {
                    format!("{stem}{suffix}.{ext}")
                }
            } else {
                format!("{base}{suffix}")
            };
            let dest = join(&candidate);
            if !occupied(&dest) {
                return dest;
            }
        }
        format!("{}{}", join(base), " copy")
    }

    fn copy_tree_entry_with_verb(
        &mut self,
        src: &str,
        target_dir: &str,
        verb: &str,
        tx: &mut Tx,
    ) -> bool {
        self.tree_drop_target = None;
        self.tree_drop_copy = false;
        if !self.can_copy_tree_entry(src, target_dir) {
            let dest = if target_dir.is_empty() {
                file_name(src).to_string()
            } else {
                format!("{target_dir}/{}", file_name(src))
            };
            if src == target_dir
                || (!target_dir.is_empty() && target_dir.starts_with(&format!("{src}/")))
            {
                self.set_status(format!("Cannot copy {src} inside itself"));
            } else if !target_dir.is_empty() && !self.root.join(target_dir).is_dir() {
                self.set_status(format!("{dest} is not a folder"));
            } else {
                self.set_status(format!("Cannot copy {src} here"));
            }
            return false;
        }
        let dest = self.unique_copy_dest(src, target_dir);
        if let Err(e) = copy_workspace_entry(&self.root, src, &dest) {
            self.set_status(e);
            self.refresh_files();
            return false;
        }
        let was_dir = self.root.join(&dest).is_dir();
        self.tree_menu = None;
        self.find = None;
        self.refresh_files();
        if !target_dir.is_empty() && self.tree.get(target_dir).is_some_and(|n| n.dir) {
            self.tree.set_expanded(target_dir, true);
        }
        if was_dir {
            self.tree.set_expanded(&dest, true);
        }
        self.tree.expand_to(&dest);
        self.tree.select(&dest);
        if !self.demo {
            self.rebuild_changes();
        }
        self.mark_settings_dirty();
        self.invalidate_workspace_symbols();
        self.set_status(format!("{verb} {src} → {dest}"));
        let _ = tx;
        true
    }

    /// Copies a dragged Explorer file/folder into `target_dir` (empty = workspace root).
    pub fn copy_tree_entry(&mut self, src: &str, target_dir: &str, tx: &mut Tx) -> bool {
        self.copy_tree_entry_with_verb(src, target_dir, "Copied", tx)
    }

    /// Duplicates an Explorer file or folder beside itself with a unique "copy" suffix.
    pub fn duplicate_tree_entry(&mut self, id: &str, tx: &mut Tx) -> bool {
        let parent = id.rsplit_once('/').map(|(d, _)| d).unwrap_or("").to_string();
        self.copy_tree_entry_with_verb(id, &parent, "Duplicated", tx)
    }

    pub fn cancel_prompt(&mut self, tx: &mut Tx) {
        self.prompt = None;
        self.rename_lsp = None;
        if !self.show_changes && self.tabs.get(self.active).is_some() {
            self.focus_editor(tx);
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
        if let Some(busy) = self.git_busy.clone() {
            self.prompt_error(format!("Git operation in progress: {busy}"));
            return;
        }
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
                if std::fs::symlink_metadata(&abs).is_ok() {
                    self.prompt_error(format!("{rel} already exists"));
                    return;
                }
                if let Err(e) = ensure_no_symlink_path(&self.root, &rel) {
                    self.prompt_error(e);
                    return;
                }
                if let Some(parent) = abs.parent() {
                    if let Err(e) = std::fs::create_dir_all(parent) {
                        self.prompt_error(format!("Could not create folder: {e}"));
                        return;
                    }
                }
                if let Err(e) = std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&abs)
                {
                    self.prompt_error(format!("Could not create file: {e}"));
                    return;
                }
                self.prompt = None;
                self.sidebar_tab = SidebarTab::Files;
                self.refresh_files();
                self.open_file(&rel);
                self.focus_editor(tx);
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
                if std::fs::symlink_metadata(&abs).is_ok() {
                    self.prompt_error(format!("{rel} already exists"));
                    return;
                }
                if let Err(e) = ensure_no_symlink_path(&self.root, &rel) {
                    self.prompt_error(e);
                    return;
                }
                if let Err(e) = std::fs::create_dir_all(&abs) {
                    self.prompt_error(format!("Could not create folder: {e}"));
                    return;
                }
                self.prompt = None;
                self.sidebar_tab = SidebarTab::Files;
                self.mark_settings_dirty();
                self.refresh_files();
                if self.tabs.get(self.active).is_some() && !self.show_changes {
                    self.focus_editor(tx);
                }
                self.set_status(format!("Created folder {rel}"));
            }
            PromptKind::OpenFolder => match self.open_folder_in_new_window(&input_text) {
                Ok(()) => self.prompt = None,
                Err(e) => self.prompt_error(e),
            },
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
                match self.move_path(&path, &new_rel) {
                    Ok(()) => {
                        self.prompt = None;
                        if !self.show_changes && self.tabs.get(self.active).is_some() {
                            self.focus_editor(tx);
                        }
                        self.set_status(format!("Renamed {path} → {new_rel}"));
                    }
                    Err(e) => self.prompt_error(e),
                }
            }
            PromptKind::Delete { path } => {
                let prefix = format!("{path}/");
                if self
                    .tabs
                    .iter()
                    .chain(self.right.iter().flat_map(|r| r.tabs.iter()))
                    .any(|t| (t.rel == path || t.rel.starts_with(&prefix)) && t.dirty())
                {
                    self.prompt_error("Save or close the unsaved file before deleting it");
                    return;
                }
                let abs = self.root.join(&path);
                let is_dir = abs.is_dir();
                if let Err(e) = self.send_path_to_trash(&path) {
                    self.prompt_error(format!("Move to Trash failed: {e}"));
                    return;
                }
                self.prompt = None;
                let active_removed = self
                    .active_rel()
                    .is_some_and(|rel| rel == path || rel.starts_with(&prefix));
                let removed_rels: Vec<String> = self
                    .tabs
                    .iter()
                    .chain(self.right.iter().flat_map(|r| r.tabs.iter()))
                    .filter(|t| t.rel == path || t.rel.starts_with(&prefix))
                    .map(|t| t.rel.clone())
                    .collect();
                remove_matching_tabs(&mut self.tabs, &mut self.active, &path, &prefix);
                if let Some(r) = &mut self.right {
                    remove_matching_tabs(&mut r.tabs, &mut r.active, &path, &prefix);
                }
                for rel in &removed_rels {
                    self.lsp.close_document(rel);
                    self.diagnostics.remove(rel);
                }
                if active_removed {
                    self.find = None;
                }
                self.normalize_groups();
                self.refresh_files();
                if !self.demo {
                    self.rebuild_changes();
                }
                let what = if is_dir { format!("folder {path}") } else { path.clone() };
                self.mark_settings_dirty();
                if !self.show_changes && self.active_tab().is_some() {
                    self.focus_editor(tx);
                }
                self.set_status(format!("Moved {what} to Trash"));
            }
            PromptKind::Discard { request } => {
                let job = match self.build_discard_job(&request) {
                    Ok(job) => job,
                    Err(e) => {
                        self.prompt_error(e);
                        return;
                    }
                };
                match self.enqueue_or_run_git(job) {
                    None | Some(Ok(_)) => {
                        self.prompt = None;
                        if !self.show_changes && self.tabs.get(self.active).is_some() {
                            self.focus_editor(tx);
                        }
                    }
                    Some(Err(e)) => self.prompt_error(e),
                }
            }
            PromptKind::RenameSymbol { old } => {
                let new = input_text.trim().to_string();
                if new == old {
                    self.prompt = None;
                    self.rename_lsp = None;
                    self.focus_editor(tx);
                    return;
                }
                if !valid_identifier(&new) {
                    self.prompt_error(
                        "Enter a valid identifier (letters, digits, _ or $, not starting with a digit)",
                    );
                    return;
                }
                if let Some(ctx) = self.rename_lsp.take() {
                    let text = self
                        .find_tab(&ctx.rel)
                        .and_then(|(g, i)| self.tab_in(g, i))
                        .map(|t| t.edit.text.clone());
                    if let Some(text) = text {
                        self.lsp_rename_token = self.lsp_rename_token.wrapping_add(1);
                        let token = self.lsp_rename_token;
                        if self.lsp.request_rename(&ctx.rel, &text, ctx.byte, &new, token) {
                            self.prompt = None;
                            self.completion = None;
                            self.lsp_rename_pending =
                                Some((token, ctx.rel, old.clone(), new.clone()));
                            self.set_status(format!("Renaming {old} → {new}…"));
                            self.focus_editor(tx);
                            return;
                        }
                    }
                }
                match self.rename_symbol_in_active(&old, &new) {
                    Ok(count) => {
                        self.prompt = None;
                        self.rename_lsp = None;
                        self.completion = None;
                        self.sync_find_after_edit();
                        self.sync_active_folds();
                        let rel = self.active_rel().unwrap_or_default();
                        self.set_status(format!(
                            "Renamed {old} → {new} in {count} occurrence{} of {rel}",
                            if count == 1 { "" } else { "s" }
                        ));
                        self.focus_editor(tx);
                    }
                    Err(e) => self.prompt_error(e),
                }
            }
            PromptKind::SaveAs => {
                let Some(tab) = self.tabs.get(self.active) else {
                    self.prompt = None;
                    return;
                };
                let new_rel = match normalize_rel(&input_text, false) {
                    Ok(r) => r,
                    Err(e) => {
                        self.prompt_error(e);
                        return;
                    }
                };
                let old_rel = tab.rel.clone();
                if new_rel == old_rel {
                    self.prompt = None;
                    return;
                }
                if self
                    .tabs
                    .iter()
                    .chain(self.right.iter().flat_map(|r| r.tabs.iter()))
                    .any(|t| t.rel == new_rel)
                {
                    self.prompt_error(format!("{new_rel} is already open in another tab"));
                    return;
                }
                if let Err(e) = ensure_no_symlink_path(&self.root, &new_rel) {
                    self.prompt_error(e);
                    return;
                }
                let abs = self.root.join(&new_rel);
                if abs.is_dir() {
                    self.prompt_error(format!("{new_rel} is a folder"));
                    return;
                }
                if std::fs::symlink_metadata(&abs).is_ok() {
                    self.prompt_error(format!("{new_rel} already exists"));
                    return;
                }
                if let Some(parent) = abs.parent() {
                    if let Err(e) = std::fs::create_dir_all(parent) {
                        self.prompt_error(format!("Could not create folder: {e}"));
                        return;
                    }
                }
                let text = tab.edit.text.clone();
                if let Err(e) = std::fs::write(&abs, text.as_bytes()) {
                    self.prompt_error(format!("Could not save {new_rel}: {e}"));
                    return;
                }
                let mtime = std::fs::metadata(&abs).ok().and_then(|m| m.modified().ok());
                if let Some(tab) = self.tabs.get_mut(self.active) {
                    tab.rel = new_rel.clone();
                    tab.kind = kind_for(&new_rel);
                    tab.saved = text.clone();
                    tab.mtime = mtime;
                    tab.disk_conflict = false;
                }
                self.prompt = None;
                self.diagnostics.remove(&old_rel);
                self.diagnostics.remove(&new_rel);
                if self.lsp.is_enabled() {
                    self.lsp.close_document(&old_rel);
                    self.lsp.open_document(&new_rel, &text);
                    self.lsp.save_document(&new_rel, Some(&text));
                }
                if let Some(folds) = self.folds.remove(&old_rel) {
                    self.folds.insert(new_rel.clone(), folds);
                }
                self.sync_active_folds();
                self.sync_find_after_edit();
                self.invalidate_workspace_symbols();
                self.refresh_files();
                if !self.demo {
                    self.rebuild_changes();
                }
                self.mark_settings_dirty();
                self.focus_editor(tx);
                self.set_status(format!("Saved {old_rel} as {new_rel}"));
            }
            PromptKind::GoToLine => {
                let raw = input_text.trim();
                let (line_s, col_s) = raw.split_once(':').unwrap_or((raw, "1"));
                let line = match line_s.trim().parse::<usize>() {
                    Ok(n) if n >= 1 => n,
                    _ => {
                        self.prompt_error("Enter a line number (for example 42 or 42:7)");
                        return;
                    }
                };
                let col = match col_s.trim().parse::<usize>() {
                    Ok(n) if n >= 1 => n,
                    _ => {
                        self.prompt_error("Column must be a positive number");
                        return;
                    }
                };
                self.prompt = None;
                self.go_to_line(line, col, tx);
            }
            PromptKind::NewBranch => {
                let name = match normalize_branch(&input_text) {
                    Ok(n) => n,
                    Err(e) => {
                        self.prompt_error(e);
                        return;
                    }
                };
                if !self.create_branch(&name) {
                    self.prompt_error(self.status.as_ref().map(|(m, _)| m.clone()).unwrap_or_default());
                    return;
                }
                self.prompt = None;
                self.focus_editor(tx);
            }
            PromptKind::RenameBranch { old } => {
                let new = match normalize_branch(&input_text) {
                    Ok(n) => n,
                    Err(e) => {
                        self.prompt_error(e);
                        return;
                    }
                };
                if new == old {
                    self.prompt = None;
                    return;
                }
                self.prompt = None;
                self.rename_branch(&old, &new);
                if self.tabs.get(self.active).is_some() && !self.show_changes {
                    self.focus_editor(tx);
                } else {
                    tx.blur();
                }
            }
            PromptKind::DeleteBranch { name } => {
                self.prompt = None;
                let local = self.branches.iter().any(|b| !b.remote && b.name == name)
                    || is_local_branch(&self.root, &name);
                if local
                    && name != self.branch
                    && !branch_is_merged_into_head(&self.root, &name)
                {
                    self.open_prompt(
                        Prompt {
                            kind: PromptKind::ForceDeleteBranch { name },
                            input: TextEdit::new(""),
                            error: None,
                        },
                        tx,
                    );
                    return;
                }
                self.delete_branch(&name);
                if self.tabs.get(self.active).is_some() && !self.show_changes {
                    self.focus_editor(tx);
                } else {
                    tx.blur();
                }
            }
            PromptKind::ForceDeleteBranch { name } => {
                self.prompt = None;
                self.force_delete_branch(&name);
                if self.tabs.get(self.active).is_some() && !self.show_changes {
                    self.focus_editor(tx);
                } else {
                    tx.blur();
                }
            }
            PromptKind::CloseTab { index } => {
                if index >= self.tabs.len() {
                    self.prompt = None;
                    return;
                }
                match self.write_tab(index) {
                    Ok(rel) => {
                        self.prompt = None;
                        self.close_tab(index);
                        self.set_status(format!("Saved and closed {rel}"));
                        if self.tabs.get(self.active).is_some() {
                            self.focus_editor(tx);
                        } else {
                            tx.blur();
                        }
                    }
                    Err(e) => self.prompt_error(e),
                }
            }
            PromptKind::SkipOperation => {
                self.prompt = None;
                let _ = self.skip_git_operation();
                if !self.show_changes && self.tabs.get(self.active).is_some() {
                    self.focus_editor(tx);
                } else {
                    tx.blur();
                }
            }
            PromptKind::PushOptions => {
                let options = match normalize_push_options(&input_text) {
                    Ok(options) => options,
                    Err(e) => {
                        self.prompt_error(e);
                        return;
                    }
                };
                self.push_options = options.join(" ");
                self.mark_settings_dirty();
                self.prompt = None;
                if !self.show_changes && !self.show_history && self.tabs.get(self.active).is_some() {
                    self.focus_editor(tx);
                }
                self.push_remote();
            }
            PromptKind::Quit | PromptKind::CloseWindow => {
                let closing_window = matches!(self.prompt.as_ref().map(|p| &p.kind), Some(PromptKind::CloseWindow));
                if !self.save_all() {
                    let msg = self
                        .status
                        .as_ref()
                        .map(|(m, _)| m.clone())
                        .unwrap_or_else(|| "Could not save all files".to_string());
                    self.prompt_error(msg);
                    return;
                }
                self.prompt = None;
                self.flush_settings();
                if closing_window {
                    tx.close_window();
                } else {
                    tx.quit();
                }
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
        self.active_rel()
    }

    // ---- git: working tree, staging, commits and branches ----

    /// Refreshes Git state. With a runtime waker wired, the probe runs on a read-only worker
    /// thread and the result is applied on a later poll; without one (tests/CLI helpers) it runs
    /// synchronously.
    fn git_sig_update(&mut self) -> bool {
        if self.git_busy.is_some() {
            return false;
        }
        if self.git_waker.is_some() {
            return self.start_git_poll();
        }
        self.git_sig_update_sync()
    }

    fn start_git_poll(&mut self) -> bool {
        if self.git_busy.is_some() || self.git_poll_in_flight {
            return false;
        }
        let Some(waker) = self.git_waker.clone() else {
            return self.git_sig_update_sync();
        };
        self.git_poll_in_flight = true;
        let state_gen = self.git_state_gen;
        let expected = GitPollExpected {
            is_git: self.is_git,
            sig: self.git_sig.clone(),
            branch: self.branch.clone(),
            operation: self.git_operation,
            todo: self.rebase_todo.clone(),
        };
        let root = self.root.clone();
        let sender = self.git_info_tx.clone();
        let spawned = std::thread::Builder::new()
            .name("tinta-git-poll".into())
            .spawn(move || {
                let snapshot = run_git_poll(&root, &expected);
                if sender
                    .send(GitInfoDone::Poll { state_gen, snapshot })
                    .is_ok()
                {
                    waker();
                }
            });
        if spawned.is_err() {
            self.git_poll_in_flight = false;
            return self.git_sig_update_sync();
        }
        false
    }

    fn git_sig_update_sync(&mut self) -> bool {
        if self.git_busy.is_some() {
            return false;
        }
        if !self.is_git {
            self.is_git = git(&self.root, &["rev-parse", "--git-dir"]).is_some();
            if !self.is_git {
                return false;
            }
            self.load_branches();
        }
        let sig = status_sig(&self.root);
        let branch_now = read_branch_at(&self.root);
        let op_now = detect_git_operation(&self.root);
        let todo_now = rebase_todo_rel_at(&self.root);
        if sig == self.git_sig
            && branch_now == self.branch
            && op_now == self.git_operation
            && todo_now == self.rebase_todo
        {
            return false;
        }
        self.git_sig = sig;
        self.branch = branch_now;
        self.git_operation = op_now;
        self.merge_in_progress = op_now == GitOperation::Merge;
        self.rebase_todo = todo_now;
        self.rebuild_changes_inner();
        self.load_branches();
        self.git_state_gen = self.git_state_gen.wrapping_add(1);
        true
    }

    fn refresh_changes_if_stale(&mut self) {
        self.git_sig_update();
    }

    pub fn rebuild_changes(&mut self) {
        self.is_git = git(&self.root, &["rev-parse", "--git-dir"]).is_some();
        self.git_sig = status_sig(&self.root);
        self.read_branch();
        self.git_operation = detect_git_operation(&self.root);
        self.merge_in_progress = self.git_operation == GitOperation::Merge;
        self.rebase_todo = rebase_todo_rel_at(&self.root);
        self.rebuild_changes_inner();
        self.git_state_gen = self.git_state_gen.wrapping_add(1);
    }

    fn rebuild_changes_inner(&mut self) {
        let set = working_tree_changes(&self.root);
        self.staged = set.staged;
        self.unstaged = set.unstaged;
        self.conflicts = set.conflicts;
        self.git_operation = detect_git_operation(&self.root);
        self.merge_in_progress = self.git_operation == GitOperation::Merge;
        self.diff_all = set.all_diffs;
        self.diff_staged = set.staged_diffs;
        self.diff_unstaged = set.unstaged_diffs;
        self.apply_change_filter();
    }

    fn apply_git_snapshot(&mut self, snapshot: GitSnapshot) {
        self.is_git = snapshot.is_git;
        self.git_sig = snapshot.git_sig;
        self.branch = snapshot.branch;
        self.branches = snapshot.branches;
        self.staged = snapshot.staged;
        self.unstaged = snapshot.unstaged;
        self.conflicts = snapshot.conflicts;
        self.merge_in_progress = snapshot.merge_in_progress;
        self.git_operation = snapshot.git_operation;
        self.rebase_todo = snapshot.rebase_todo;
        self.diff_all = snapshot.diff_all;
        self.diff_staged = snapshot.diff_staged;
        self.diff_unstaged = snapshot.diff_unstaged;
        let history_updated = snapshot.history.is_some();
        let selected_hash = self
            .history_selected
            .and_then(|i| self.history.get(i).map(|c| c.hash.clone()));
        if let Some(history) = snapshot.history {
            self.history = history;
            self.history_has_more = snapshot.history_has_more;
        }
        self.apply_change_filter();
        if history_updated && self.show_history && self.git_pane_tab == GitPaneTab::History {
            self.revalidate_history_selection(selected_hash);
        }
        self.git_state_gen = self.git_state_gen.wrapping_add(1);
    }

    fn apply_file_snapshot(&mut self, files: Vec<String>, folders: Vec<String>) {
        let expanded: Vec<String> = (0..self.tree.visible_len())
            .filter_map(|row| {
                let id = self.tree.visible_id(row)?.to_string();
                (self.tree.get(&id).is_some_and(|n| n.dir) && self.tree.is_expanded(&id))
                    .then_some(id)
            })
            .collect();
        self.files = files;
        self.folders = folders;
        self.tree = build_tree_with_dirs(&self.files, &self.folders);
        for id in expanded {
            if self.tree.get(&id).is_some_and(|n| n.dir) {
                self.tree.set_expanded(&id, true);
            }
        }
        if let Some(rel) = self.tabs.get(self.active).map(|t| t.rel.clone()) {
            if self.files.iter().any(|f| f == &rel) {
                self.tree.expand_to(&rel);
                self.tree.select(&rel);
            }
        }
        self.apply_tree_filter();
    }

    fn finish_git_done(&mut self, done: GitJobDone) {
        self.git_busy = None;
        let GitJobDone {
            result,
            snapshot,
            refresh_workspace,
            reload_tabs,
            refresh_on_error,
            commit_snapshot,
            started_interactive_rebase,
            ..
        } = done;
        let had_history = snapshot.history.is_some();
        let ok = result.is_ok();
        let refresh_allowed = ok || refresh_on_error;
        let new_files = (refresh_allowed && refresh_workspace)
            .then(|| (snapshot.files.clone(), snapshot.folders.clone()));
        let old_todo = self.rebase_todo.clone();
        self.apply_git_snapshot(snapshot);
        if ok {
            if let Some(old_todo) = old_todo {
                if self.rebase_todo.as_deref() != Some(old_todo.as_str()) {
                    self.discard_clean_tab(&old_todo);
                }
            }
            if started_interactive_rebase
                && self.git_operation == GitOperation::Rebase
                && self.rebase_todo.is_some()
            {
                self.open_rebase_todo_pending = true;
            }
        }
        if ok {
            if let Some((submitted, amend)) = commit_snapshot {
                if self.commit_msg.text.trim() == submitted && self.commit_amend == amend {
                    self.commit_msg = TextEdit::new("");
                    self.commit_amend = false;
                }
            }
        }
        if let Some((files, folders)) = new_files {
            self.apply_file_snapshot(files, folders);
        }
        let reloaded = if refresh_allowed && reload_tabs {
            self.reload_clean_tabs()
        } else {
            0
        };
        match result {
            Ok(mut msg) => {
                if reloaded > 0 {
                    msg.push_str(&format!(" · reloaded {reloaded} file(s)"));
                }
                if self.show_history && self.git_pane_tab == GitPaneTab::History && !had_history {
                    self.load_history();
                } else if ok && self.show_history && self.git_pane_tab == GitPaneTab::Blame {
                    self.load_blame();
                }
                self.set_status(msg);
            }
            Err(e) => self.set_status(e),
        }
    }

    fn drain_git_results(&mut self) -> bool {
        let mut changed = false;
        while let Ok(done) = self.git_rx.try_recv() {
            if done.generation != self.git_gen {
                continue;
            }
            self.finish_git_done(done);
            changed = true;
        }
        changed
    }

    /// Applies read-only Git worker results (poll snapshots, history pages, commit patches) only
    /// when their generation/state generation still matches the current UI state.
    fn drain_git_info_results(&mut self) -> bool {
        let mut changed = false;
        while let Ok(done) = self.git_info_rx.try_recv() {
            match done {
                GitInfoDone::Poll { state_gen, snapshot } => {
                    self.git_poll_in_flight = false;
                    if state_gen != self.git_state_gen || self.git_busy.is_some() {
                        continue;
                    }
                    if let Some(snapshot) = snapshot {
                        self.apply_git_snapshot(snapshot);
                        if self.show_history
                            && self.git_pane_tab == GitPaneTab::History
                            && !self.history_loading
                        {
                            self.load_history();
                        }
                        changed = true;
                    }
                }
                GitInfoDone::History {
                    generation,
                    append,
                    skip,
                    result,
                } => {
                    if generation != self.history_gen {
                        continue;
                    }
                    self.history_loading = false;
                    self.history_more_loading = false;
                    if append && skip != self.history.len() {
                        continue;
                    }
                    match result {
                        Ok(page) => {
                            let selected_hash = self.history_selected.and_then(|i| {
                                self.history.get(i).map(|c| c.hash.clone())
                            });
                            if append {
                                self.history.extend(page.commits);
                            } else {
                                self.history = page.commits;
                            }
                            self.history_has_more = page.has_more;
                            self.history_error = None;
                            if !append {
                                self.revalidate_history_selection(selected_hash);
                            }
                        }
                        Err(e) => {
                            if !append {
                                self.history.clear();
                                self.history_has_more = false;
                                self.history_selected = None;
                                self.history_file_selected = None;
                                self.history_diff = DiffState::new(Vec::new());
                            }
                            self.history_error = Some(e.clone());
                            self.set_status(format!("Could not load commit history: {e}"));
                        }
                    }
                    changed = true;
                }
                GitInfoDone::Patch {
                    generation,
                    hash,
                    result,
                } => {
                    if generation != self.history_patch_gen {
                        continue;
                    }
                    self.history_patch_loading = false;
                    let current_hash = self
                        .history_selected
                        .and_then(|i| self.history.get(i))
                        .map(|c| c.hash.clone());
                    if current_hash.as_deref() != Some(hash.as_str()) {
                        continue;
                    }
                    match result {
                        Ok(patch) => {
                            self.history_diff = DiffState::new(rune_kit::diff::parse(&patch));
                            self.history_diff.set_mode(self.diff_mode);
                            self.history_error = None;
                        }
                        Err(e) => {
                            self.history_diff = DiffState::new(Vec::new());
                            self.history_error = Some(e.clone());
                            let short: String = hash.chars().take(7).collect();
                            self.set_status(format!("Could not load commit {short}: {e}"));
                        }
                    }
                    changed = true;
                }
            }
        }
        changed
    }

    /// Runs a mutating Git job on a worker when a waker is installed (real app/headless
    /// `AppSpec`), or synchronously for direct `App::load` tests. Returns `None` when queued.
    fn enqueue_or_run_git(&mut self, job: GitJob) -> Option<Result<String, String>> {
        if let Some(busy) = self.git_busy.clone() {
            let msg = format!("Git busy: {busy}");
            self.set_status(msg.clone());
            return Some(Err(msg));
        }
        let label = job.label();
        let include_history = self.show_history && self.git_pane_tab == GitPaneTab::History;
        let started_interactive_rebase = matches!(job, GitJob::StartInteractiveRebase(_));
        if let Some(waker) = self.git_waker.clone() {
            self.git_gen = self.git_gen.wrapping_add(1);
            let generation = self.git_gen;
            self.git_state_gen = self.git_state_gen.wrapping_add(1);
            let root = self.root.clone();
            let sender = self.git_tx.clone();
            let worker_job = job.clone();
            self.git_busy = Some(label.clone());
            let spawned = std::thread::Builder::new()
                .name("tinta-git".into())
                .spawn(move || {
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        run_git_job(&root, &worker_job)
                    }))
                    .unwrap_or_else(|_| Err(format!("Git job failed: {}", worker_job.label())));
                    let snapshot = capture_git_snapshot(&root, include_history);
                    let done = GitJobDone {
                        generation,
                        result,
                        snapshot,
                        refresh_workspace: worker_job.refresh_workspace(),
                        reload_tabs: worker_job.reload_tabs(),
                        refresh_on_error: matches!(
                            worker_job,
                            GitJob::ContinueOperation(_)
                                | GitJob::SkipOperation(_)
                                | GitJob::Pull(_)
                                | GitJob::AbortOperation(_)
                        ),
                        commit_snapshot: worker_job.commit_snapshot(),
                        started_interactive_rebase,
                    };
                    if sender.send(done).is_ok() {
                        waker();
                    }
                });
            if spawned.is_ok() {
                self.set_status(format!("Git: {label}…"));
                return None;
            }
            self.git_busy = None;
        }
        let result = run_git_job(&self.root, &job);
        let snapshot = capture_git_snapshot(&self.root, include_history);
        let done = GitJobDone {
            generation: self.git_gen,
            result: result.clone(),
            snapshot,
            refresh_workspace: job.refresh_workspace(),
            reload_tabs: job.reload_tabs(),
            refresh_on_error: matches!(
                job,
                GitJob::ContinueOperation(_)
                    | GitJob::SkipOperation(_)
                    | GitJob::Pull(_)
                    | GitJob::AbortOperation(_)
            ),
            commit_snapshot: job.commit_snapshot(),
            started_interactive_rebase,
        };
        self.finish_git_done(done);
        Some(result)
    }

    pub fn stage_file(&mut self, rel: &str) {
        self.enqueue_or_run_git(GitJob::StageFile(rel.to_string()));
    }

    pub fn unstage_file(&mut self, rel: &str) {
        self.enqueue_or_run_git(GitJob::UnstageFile(rel.to_string()));
    }

    pub fn stage_all(&mut self) {
        self.enqueue_or_run_git(GitJob::StageAll);
    }

    pub fn unstage_all(&mut self) {
        self.enqueue_or_run_git(GitJob::UnstageAll);
    }

    pub fn toggle_commit_amend(&mut self) {
        if let Some(busy) = self.git_busy.clone() {
            self.set_status(format!("Git busy: {busy}"));
            return;
        }
        if self.git_operation.in_progress() {
            self.set_status(format!("Cannot amend during {}", self.git_operation.label()));
            return;
        }
        self.commit_amend = !self.commit_amend;
        if self.commit_amend {
            if let Some(head) = git(&self.root, &["log", "-1", "--pretty=%s"]) {
                let subject = head.trim_end_matches('\n');
                if !subject.is_empty() && self.commit_msg.text.trim().is_empty() {
                    self.commit_msg = TextEdit::new(subject);
                }
            }
        }
        self.set_status(if self.commit_amend { "Amend commit enabled" } else { "Amend commit off" });
    }

    pub fn commit_staged(&mut self) -> bool {
        if let Some(busy) = self.git_busy.clone() {
            self.set_status(format!("Git busy: {busy}"));
            return false;
        }
        if !self.conflicts.is_empty() {
            self.set_status(format!(
                "Resolve {} conflict{} before committing",
                self.conflicts.len(),
                if self.conflicts.len() == 1 { "" } else { "s" }
            ));
            return false;
        }
        if matches!(
            self.git_operation,
            GitOperation::Rebase | GitOperation::CherryPick | GitOperation::Revert
        ) {
            self.set_status(format!(
                "{} — use Continue or Abort",
                self.git_operation.title()
            ));
            return false;
        }
        let msg = self.commit_msg.text.trim().to_string();
        if msg.is_empty() {
            self.set_status("Write a commit message first");
            return false;
        }
        if self.staged.is_empty() && !self.commit_amend && !self.merge_in_progress {
            self.set_status("Stage changes before committing");
            return false;
        }
        match self.enqueue_or_run_git(GitJob::Commit { msg, amend: self.commit_amend }) {
            None => true,
            Some(Ok(_)) => true,
            Some(Err(_)) => false,
        }
    }

    pub fn load_branches(&mut self) {
        if !self.is_git {
            self.branches.clear();
            return;
        }
        self.branches = list_branches_at(&self.root);
    }

    pub fn open_branches_palette(&mut self, tx: &mut Tx) {
        self.open_branch_palette(PaletteKind::Branches, tx);
    }

    pub fn open_rebase_palette(&mut self, tx: &mut Tx) {
        if self.git_operation.in_progress() {
            self.set_status(format!(
                "Finish or abort the current {} before starting an interactive rebase",
                self.git_operation.label()
            ));
            return;
        }
        self.open_branch_palette(PaletteKind::RebaseInteractive, tx);
    }

    fn open_branch_palette(&mut self, kind: PaletteKind, tx: &mut Tx) {
        if let Some(busy) = self.git_busy.clone() {
            self.set_status(format!("Git busy: {busy}"));
            return;
        }
        if !self.is_git {
            self.set_status("This folder is not a git repository");
            return;
        }
        self.load_branches();
        self.open_palette(kind, tx);
    }

    pub fn open_rename_branch_palette(&mut self, tx: &mut Tx) {
        self.open_branch_palette(PaletteKind::RenameBranch, tx);
    }

    pub fn open_delete_branch_palette(&mut self, tx: &mut Tx) {
        self.open_branch_palette(PaletteKind::DeleteBranch, tx);
    }

    #[allow(dead_code)] // public helper used by tests; palette rows carry the remote flag explicitly
    pub fn checkout_branch(&mut self, name: &str) -> bool {
        let remote = is_remote_ref(&self.root, name)
            || self.branches.iter().any(|b| b.name == name && b.remote);
        self.checkout_branch_target(name, remote)
    }

    pub fn checkout_branch_target(&mut self, name: &str, remote: bool) -> bool {
        if let Some(busy) = self.git_busy.clone() {
            self.set_status(format!("Git busy: {busy}"));
            return false;
        }
        if name.is_empty() {
            return false;
        }
        if !remote && name == self.branch {
            self.load_branches();
            self.set_status(format!("Already on branch {name}"));
            return true;
        }
        let job = if remote {
            GitJob::CheckoutRemote(name.to_string())
        } else {
            GitJob::Checkout(name.to_string())
        };
        match self.enqueue_or_run_git(job) {
            None => true,
            Some(Ok(_)) => true,
            Some(Err(_)) => false,
        }
    }

    /// Creates a new local branch at HEAD and checks it out.
    pub fn create_branch(&mut self, name: &str) -> bool {
        if let Some(busy) = self.git_busy.clone() {
            self.set_status(format!("Git busy: {busy}"));
            return false;
        }
        let name = match normalize_branch(name) {
            Ok(n) => n,
            Err(e) => {
                self.set_status(e);
                return false;
            }
        };
        if !self.is_git {
            self.set_status("This folder is not a git repository");
            return false;
        }
        if self.branches.iter().any(|b| !b.remote && b.name == name) || is_local_branch(&self.root, &name) {
            self.set_status(format!("Branch {name} already exists"));
            return false;
        }
        match self.enqueue_or_run_git(GitJob::CreateBranch(name)) {
            None => true,
            Some(Ok(_)) => true,
            Some(Err(_)) => false,
        }
    }

    pub fn rename_branch(&mut self, old: &str, new: &str) -> bool {
        if let Some(busy) = self.git_busy.clone() {
            self.set_status(format!("Git busy: {busy}"));
            return false;
        }
        let new = match normalize_branch(new) {
            Ok(n) => n,
            Err(e) => {
                self.set_status(e);
                return false;
            }
        };
        if old.trim().is_empty() {
            self.set_status("No branch selected to rename");
            return false;
        }
        if self.branches.iter().any(|b| b.remote && b.name == old) || is_remote_ref(&self.root, old) {
            self.set_status(format!("Cannot rename remote-tracking branch {old}"));
            return false;
        }
        if old == new {
            self.set_status(format!("Branch is already named {new}"));
            return true;
        }
        match self.enqueue_or_run_git(GitJob::RenameBranch { old: old.to_string(), new }) {
            None => true,
            Some(Ok(_)) => true,
            Some(Err(_)) => false,
        }
    }

    pub fn delete_branch(&mut self, name: &str) -> bool {
        if let Some(busy) = self.git_busy.clone() {
            self.set_status(format!("Git busy: {busy}"));
            return false;
        }
        if name.is_empty() {
            return false;
        }
        if self.branches.iter().any(|b| b.remote && b.name == name) || is_remote_ref(&self.root, name) {
            self.set_status(format!("Cannot delete remote-tracking branch {name}"));
            return false;
        }
        if name == self.branch {
            self.set_status(format!("Cannot delete the current branch {name}"));
            return false;
        }
        match self.enqueue_or_run_git(GitJob::DeleteBranch(name.to_string())) {
            None => true,
            Some(Ok(_)) => true,
            Some(Err(_)) => false,
        }
    }

    pub fn force_delete_branch(&mut self, name: &str) -> bool {
        if let Some(busy) = self.git_busy.clone() {
            self.set_status(format!("Git busy: {busy}"));
            return false;
        }
        if name.is_empty() {
            return false;
        }
        if self.branches.iter().any(|b| b.remote && b.name == name) || is_remote_ref(&self.root, name) {
            self.set_status(format!("Cannot delete remote-tracking branch {name}"));
            return false;
        }
        if name == self.branch {
            self.set_status(format!("Cannot delete the current branch {name}"));
            return false;
        }
        if !is_local_branch(&self.root, name) {
            self.set_status(format!("No local branch named {name}"));
            return false;
        }
        match self.enqueue_or_run_git(GitJob::ForceDeleteBranch(name.to_string())) {
            None => true,
            Some(Ok(_)) => true,
            Some(Err(_)) => false,
        }
    }

    pub fn set_pull_mode(&mut self, mode: PullMode) {
        self.pull_mode = mode;
        self.mark_settings_dirty();
        self.set_status(format!("Pull strategy: {}", mode.label()));
    }

    pub fn open_pull_mode_palette(&mut self, tx: &mut Tx) {
        if let Some(busy) = self.git_busy.clone() {
            self.set_status(format!("Git busy: {busy}"));
            return;
        }
        self.open_palette(PaletteKind::PullMode, tx);
        if let Some(p) = &mut self.palette {
            p.sel = match self.pull_mode {
                PullMode::FfOnly => 0,
                PullMode::Merge => 1,
                PullMode::Rebase => 2,
            };
        }
    }

    pub fn fetch_remote(&mut self) -> bool {
        match self.enqueue_or_run_git(GitJob::Fetch) {
            None => true,
            Some(Ok(_)) => true,
            Some(Err(_)) => false,
        }
    }

    pub fn pull_remote(&mut self) -> bool {
        match self.enqueue_or_run_git(GitJob::Pull(self.pull_mode)) {
            None => true,
            Some(Ok(_)) => true,
            Some(Err(_)) => false,
        }
    }

    fn push_options_list(&self) -> Vec<String> {
        normalize_push_options(&self.push_options).unwrap_or_default()
    }

    /// Opens the one-line prompt for editing persisted Git push options, then pushes.
    pub fn open_push_options_prompt(&mut self, tx: &mut Tx) {
        if !self.is_git {
            self.set_status("This folder is not a git repository");
            return;
        }
        if let Some(busy) = self.git_busy.clone() {
            self.set_status(format!("Git busy: {busy}"));
            return;
        }
        let mut input = TextEdit::new(self.push_options.clone());
        input.focused = true;
        let len = input.text.len();
        input.set_selection(0, len);
        self.open_prompt(Prompt { kind: PromptKind::PushOptions, input, error: None }, tx);
    }

    pub fn push_remote(&mut self) -> bool {
        let options = self.push_options_list();
        match self.enqueue_or_run_git(GitJob::Push(options)) {
            None => true,
            Some(Ok(_)) => true,
            Some(Err(_)) => false,
        }
    }

    pub fn continue_git_operation(&mut self) -> bool {
        if let Some(busy) = self.git_busy.clone() {
            self.set_status(format!("Git busy: {busy}"));
            return false;
        }
        let op = self.git_operation;
        if !op.in_progress() {
            self.set_status("No Git operation in progress");
            return false;
        }
        if op == GitOperation::Merge {
            self.set_status("Commit to finish the merge");
            return false;
        }
        if !self.conflicts.is_empty() {
            self.set_status(format!(
                "Resolve {} conflict{} before continuing",
                self.conflicts.len(),
                if self.conflicts.len() == 1 { "" } else { "s" }
            ));
            return false;
        }
        if op == GitOperation::Rebase {
            if let Some(todo) = &self.rebase_todo {
                let todo_dirty = self
                    .tabs
                    .iter()
                    .chain(self.right.iter().flat_map(|r| r.tabs.iter()))
                    .any(|t| &t.rel == todo && t.dirty());
                if todo_dirty {
                    self.set_status("Save or discard changes in the rebase todo before continuing");
                    return false;
                }
            }
        }
        match self.enqueue_or_run_git(GitJob::ContinueOperation(op)) {
            None | Some(Ok(_)) => true,
            Some(Err(_)) => false,
        }
    }

    pub fn abort_git_operation(&mut self) -> bool {
        if let Some(busy) = self.git_busy.clone() {
            self.set_status(format!("Git busy: {busy}"));
            return false;
        }
        let op = self.git_operation;
        if !op.in_progress() {
            self.set_status("No Git operation in progress");
            return false;
        }
        if self.any_tab_dirty() {
            self.set_status(format!(
                "Save or discard unsaved edits before aborting the {}",
                op.label()
            ));
            return false;
        }
        match self.enqueue_or_run_git(GitJob::AbortOperation(op)) {
            None | Some(Ok(_)) => true,
            Some(Err(_)) => false,
        }
    }

    /// Opens a confirmation prompt before skipping the current operation commit.
    pub fn request_skip_git_operation(&mut self, tx: &mut Tx) {
        if let Some(busy) = self.git_busy.clone() {
            self.set_status(format!("Git busy: {busy}"));
            return;
        }
        let op = self.git_operation;
        if !matches!(op, GitOperation::Rebase | GitOperation::CherryPick | GitOperation::Revert) {
            self.set_status("Skip is only available during rebase, cherry-pick, or revert");
            return;
        }
        if self.any_tab_dirty() {
            self.set_status(format!(
                "Save or discard unsaved edits before skipping the {} commit",
                op.label()
            ));
            return;
        }
        self.open_prompt(
            Prompt { kind: PromptKind::SkipOperation, input: TextEdit::new(""), error: None },
            tx,
        );
    }

    /// Skips the current commit/patch of an in-progress rebase, cherry-pick, or revert.
    /// Allowed while conflicts remain; refuses when any open tab has unsaved edits.
    pub fn skip_git_operation(&mut self) -> bool {
        if let Some(busy) = self.git_busy.clone() {
            self.set_status(format!("Git busy: {busy}"));
            return false;
        }
        let op = self.git_operation;
        if !matches!(op, GitOperation::Rebase | GitOperation::CherryPick | GitOperation::Revert) {
            self.set_status("Skip is only available during rebase, cherry-pick, or revert");
            return false;
        }
        if self.any_tab_dirty() {
            self.set_status(format!(
                "Save or discard unsaved edits before skipping the {} commit",
                op.label()
            ));
            return false;
        }
        match self.enqueue_or_run_git(GitJob::SkipOperation(op)) {
            None | Some(Ok(_)) => true,
            Some(Err(_)) => false,
        }
    }

    /// Starts an interactive rebase of the current branch onto `upstream` and pauses before the
    /// first commit so the generated todo can be edited and saved in Tinta.
    pub fn start_interactive_rebase(&mut self, upstream: &str) -> bool {
        if let Some(busy) = self.git_busy.clone() {
            self.set_status(format!("Git busy: {busy}"));
            return false;
        }
        if !self.is_git {
            self.set_status("This folder is not a git repository");
            return false;
        }
        if self.git_operation.in_progress() {
            self.set_status(format!(
                "Finish or abort the current {} before starting an interactive rebase",
                self.git_operation.label()
            ));
            return false;
        }
        let upstream = upstream.trim();
        if upstream.is_empty() || upstream.starts_with('-') {
            self.set_status("Choose an upstream branch to rebase onto");
            return false;
        }
        if upstream == self.branch {
            self.set_status(format!("Cannot rebase {upstream} onto itself"));
            return false;
        }
        if self.any_tab_dirty() {
            self.set_status("Save or discard unsaved edits before starting an interactive rebase");
            return false;
        }
        match self.enqueue_or_run_git(GitJob::StartInteractiveRebase(upstream.to_string())) {
            None | Some(Ok(_)) => true,
            Some(Err(_)) => false,
        }
    }

    /// Opens the todo list after an interactive rebase start stops at its initial break.
    fn maybe_open_pending_rebase_todo(&mut self, tx: &mut Tx) -> bool {
        if !self.open_rebase_todo_pending {
            return false;
        }
        self.open_rebase_todo_pending = false;
        if self.git_operation == GitOperation::Rebase && self.rebase_todo.is_some() {
            return self.open_rebase_todo(tx);
        }
        false
    }

    /// Opens the active rebase todo list in the editor for editing, reordering, or dropping commits.
    pub fn open_rebase_todo(&mut self, tx: &mut Tx) -> bool {
        if let Some(busy) = self.git_busy.clone() {
            self.set_status(format!("Git busy: {busy}"));
            return false;
        }
        if self.git_operation != GitOperation::Rebase {
            self.set_status("Only a rebase in progress has an editable todo list");
            return false;
        }
        let Some(rel) = self.rebase_todo.clone() else {
            self.set_status("No rebase todo list is available for this backend");
            return false;
        };
        self.show_history = false;
        self.show_changes = false;
        self.find = None;
        self.palette = None;
        self.prompt = None;
        self.open_file(&rel);
        if self.active_tab().map(|t| t.rel.as_str()) != Some(rel.as_str()) {
            if !self.status.as_ref().is_some_and(|(m, _)| m.contains("Could not open")) {
                self.set_status(format!("Could not open rebase todo {rel}"));
            }
            return false;
        }
        self.focus_editor(tx);
        self.set_status("Edit the rebase todo, save (⌘S), then Continue or Abort");
        true
    }

    // ---- discard changes and hunk-level stage / unstage / discard ----

    pub fn request_discard_file(&mut self, rel: &str, staged: bool, tx: &mut Tx) {
        let entry = if staged {
            self.staged.iter().find(|e| e.rel == rel)
        } else {
            self.unstaged.iter().find(|e| e.rel == rel)
        };
        let Some(entry) = entry else {
            self.set_status(format!("No {} change for {rel}", if staged { "staged" } else { "unstaged" }));
            return;
        };
        let request = if !staged && entry.status == 'U' {
            DiscardRequest::UntrackedFile { rel: rel.to_string() }
        } else if staged {
            DiscardRequest::StagedFile { rel: rel.to_string() }
        } else {
            DiscardRequest::UnstagedFile { rel: rel.to_string() }
        };
        self.open_prompt(
            Prompt { kind: PromptKind::Discard { request }, input: TextEdit::new(""), error: None },
            tx,
        );
    }

    pub fn request_discard_all(&mut self, tx: &mut Tx) {
        if self.change_count() == 0 {
            self.set_status("Working tree clean");
            return;
        }
        self.open_prompt(
            Prompt {
                kind: PromptKind::Discard { request: DiscardRequest::All },
                input: TextEdit::new(""),
                error: None,
            },
            tx,
        );
    }

    /// The staged flag, path and hunk indices covering the diff view's selection/cursor.
    pub fn selected_hunk_target(&self) -> Option<(bool, String, Vec<usize>)> {
        let (staged, rel) = self.change_filter.as_ref()?;
        let file = self.diff.files().first()?;
        let hunk_for = |at: LineRef| -> Option<usize> {
            file.hunks.iter().position(|h| {
                let start = h.first(at.side) as u64;
                let end = h.end_u64(at.side);
                end > start && (start..end).contains(&(at.line as u64))
            })
        };
        let mut hunks: Vec<usize> = Vec::new();
        if let Some(sel) = self.diff.selection() {
            let a = hunk_for(sel.start);
            let b = hunk_for(sel.end);
            match (a, b) {
                (Some(a), Some(b)) => hunks.extend(a.min(b)..=a.max(b)),
                (Some(a), None) => hunks.push(a),
                (None, Some(b)) => hunks.push(b),
                (None, None) => {}
            }
        } else if let Some(cur) = self.diff.cursor() {
            if let Some(h) = hunk_for(cur.at) {
                hunks.push(h);
            }
        }
        if hunks.is_empty() {
            None
        } else {
            Some((*staged, rel.clone(), hunks))
        }
    }

    /// The staged flag, path and changed-line references covering the diff view's selection or
    /// cursor. Context lines map endpoints but are never included; a paired removed/added line is
    /// included so a modified line stages/unstages as one replacement.
    pub fn selected_line_target(&self) -> Option<(bool, String, Vec<HunkLineRef>)> {
        let (staged, rel) = self.change_filter.as_ref()?;
        let file = self.diff.files().first()?;
        let mut flat: Vec<(HunkLineRef, LineKind, Option<u32>, Option<u32>)> = Vec::new();
        for (hi, hunk) in file.hunks.iter().enumerate() {
            for (li, line) in hunk.lines.iter().enumerate() {
                flat.push((HunkLineRef { hunk: hi, line: li }, line.kind, line.old, line.new));
            }
        }
        let find_pos = |at: LineRef| -> Option<usize> {
            flat.iter().position(|(_, _, old, new)| match at.side {
                Side::Old => *old == Some(at.line),
                Side::New => *new == Some(at.line),
            })
        };
        let mut raw: Vec<HunkLineRef> = Vec::new();
        if let Some(sel) = self.diff.selection() {
            if sel.file != 0 {
                return None;
            }
            let a = find_pos(sel.start)?;
            let b = find_pos(sel.end)?;
            for item in &flat[a.min(b)..=a.max(b)] {
                if item.1 != LineKind::Context {
                    raw.push(item.0);
                }
            }
        } else if let Some(cur) = self.diff.cursor() {
            if cur.file != 0 {
                return None;
            }
            let pos = find_pos(cur.at)?;
            if flat[pos].1 != LineKind::Context {
                raw.push(flat[pos].0);
            }
        }
        if raw.is_empty() {
            return None;
        }
        let lines = expand_line_picks(file, &raw).ok()?;
        Some((*staged, rel.clone(), lines))
    }

    pub fn request_discard_selected_lines(&mut self, tx: &mut Tx) {
        let Some((staged, rel, lines)) = self.selected_line_target() else {
            self.set_status("Select an added or removed line in the diff first");
            return;
        };
        if staged {
            self.set_status("Switch to CHANGES to discard an unstaged line");
            return;
        }
        self.open_prompt(
            Prompt { kind: PromptKind::Discard { request: DiscardRequest::Lines { rel, lines } }, input: TextEdit::new(""), error: None },
            tx,
        );
    }

    pub fn stage_selected_lines(&mut self) -> bool {
        let Some((staged, rel, lines)) = self.selected_line_target() else {
            self.set_status("Select an added or removed line in the diff first");
            return false;
        };
        if staged {
            self.set_status("This line is already staged; use Unstage");
            return false;
        }
        match self.stage_lines(&rel, &lines) {
            Ok(()) => true,
            Err(e) => {
                self.set_status(e);
                false
            }
        }
    }

    pub fn unstage_selected_lines(&mut self) -> bool {
        let Some((staged, rel, lines)) = self.selected_line_target() else {
            self.set_status("Select an added or removed line in the diff first");
            return false;
        };
        if !staged {
            self.set_status("Select a changed line in STAGED CHANGES to unstage it");
            return false;
        }
        match self.unstage_lines(&rel, &lines) {
            Ok(()) => true,
            Err(e) => {
                self.set_status(e);
                false
            }
        }
    }

    pub fn request_discard_selected_hunk(&mut self, tx: &mut Tx) {
        let Some((staged, rel, hunks)) = self.selected_hunk_target() else {
            self.set_status("Select a line in a hunk first");
            return;
        };
        if staged {
            self.set_status("Switch to CHANGES to discard an unstaged hunk");
            return;
        }
        self.open_prompt(
            Prompt {
                kind: PromptKind::Discard { request: DiscardRequest::Hunk { rel, hunks } },
                input: TextEdit::new(""),
                error: None,
            },
            tx,
        );
    }

    pub fn stage_selected_hunk(&mut self) -> bool {
        let Some((staged, rel, hunks)) = self.selected_hunk_target() else {
            self.set_status("Select a line in a hunk first");
            return false;
        };
        if staged {
            self.set_status("This hunk is already staged; use Unstage");
            return false;
        }
        match self.stage_hunk(&rel, &hunks) {
            Ok(()) => true,
            Err(e) => {
                self.set_status(e);
                false
            }
        }
    }

    pub fn unstage_selected_hunk(&mut self) -> bool {
        let Some((staged, rel, hunks)) = self.selected_hunk_target() else {
            self.set_status("Select a line in a hunk first");
            return false;
        };
        if !staged {
            self.set_status("Select a hunk in STAGED CHANGES to unstage it");
            return false;
        }
        match self.unstage_hunk(&rel, &hunks) {
            Ok(()) => true,
            Err(e) => {
                self.set_status(e);
                false
            }
        }
    }

    fn build_hunk_job(
        &self,
        rel: &str,
        picked: &[usize],
        staged: bool,
        flags: Vec<&'static str>,
        success: String,
    ) -> Result<GitJob, String> {
        let diffs = if staged { &self.diff_staged } else { &self.diff_unstaged };
        let diff = diffs
            .iter()
            .find(|d| d.path() == rel)
            .ok_or_else(|| format!("No {} text diff for {rel}", if staged { "staged" } else { "unstaged" }))?;
        let patch = subset_patch(diff, picked)
            .map_err(|e| format!("Could not {} hunk in {rel}: {e}", if flags.contains(&"--reverse") && flags.contains(&"--cached") { "unstage" } else if flags.contains(&"--reverse") { "discard" } else { "stage" }))?;
        Ok(GitJob::ApplyPatch { patch, flags, success })
    }

    pub fn stage_hunk(&mut self, rel: &str, picked: &[usize]) -> Result<(), String> {
        let job = self.build_hunk_job(
            rel,
            picked,
            false,
            vec!["--cached"],
            format!("Staged hunk in {rel}"),
        )?;
        match self.enqueue_or_run_git(job) {
            None => Ok(()),
            Some(Ok(_)) => Ok(()),
            Some(Err(e)) => Err(e),
        }
    }

    pub fn unstage_hunk(&mut self, rel: &str, picked: &[usize]) -> Result<(), String> {
        let job = self.build_hunk_job(
            rel,
            picked,
            true,
            vec!["--cached", "--reverse"],
            format!("Unstaged hunk in {rel}"),
        )?;
        match self.enqueue_or_run_git(job) {
            None => Ok(()),
            Some(Ok(_)) => Ok(()),
            Some(Err(e)) => Err(e),
        }
    }

    fn build_line_patch_job(
        &self,
        rel: &str,
        picked: &[HunkLineRef],
        staged: bool,
        success: String,
    ) -> Result<GitJob, String> {
        let diffs = if staged { &self.diff_staged } else { &self.diff_unstaged };
        let diff = diffs
            .iter()
            .find(|d| d.path() == rel)
            .ok_or_else(|| format!("No {} text diff for {rel}", if staged { "staged" } else { "unstaged" }))?;
        let apply = if staged { LineApply::Unstage } else { LineApply::Stage };
        let patch = selected_lines_patch(diff, rel, picked, apply)?;
        Ok(GitJob::ApplyPatch { patch, flags: vec!["--cached"], success })
    }

    pub fn stage_lines(&mut self, rel: &str, picked: &[HunkLineRef]) -> Result<(), String> {
        let job = self.build_line_patch_job(rel, picked, false, format!("Staged lines in {rel}"))?;
        match self.enqueue_or_run_git(job) {
            None => Ok(()),
            Some(Ok(_)) => Ok(()),
            Some(Err(e)) => Err(e),
        }
    }

    pub fn unstage_lines(&mut self, rel: &str, picked: &[HunkLineRef]) -> Result<(), String> {
        let job = self.build_line_patch_job(rel, picked, true, format!("Unstaged lines in {rel}"))?;
        match self.enqueue_or_run_git(job) {
            None => Ok(()),
            Some(Ok(_)) => Ok(()),
            Some(Err(e)) => Err(e),
        }
    }

    /// True when an open tab for `rel` has unsaved edits that would make conflict resolution unsafe.
    pub fn conflict_dirty_open(&self, rel: &str) -> bool {
        self.tabs
            .iter()
            .chain(self.right.iter().flat_map(|r| r.tabs.iter()))
            .any(|t| t.rel == rel && t.dirty())
    }

    /// Resolves a conflicted file with ours/theirs/both. Marker files are rewritten atomically
    /// from the current worktree and staged; marker-less delete conflicts fall back to Git's
    /// stage checkout/removal. Refuses dirty open tabs, stale conflicts and malformed markers.
    pub fn resolve_conflict(&mut self, rel: &str, choice: ConflictChoice) -> Result<(), String> {
        if self.conflict_dirty_open(rel) {
            let msg = format!("Save or discard changes in {rel} before resolving the conflict");
            self.set_status(msg.clone());
            return Err(msg);
        }
        if !self.conflicts.iter().any(|e| e.rel == rel) {
            let msg = format!("{rel} has no unresolved conflict");
            self.set_status(msg.clone());
            return Err(msg);
        }
        let job = GitJob::ResolveConflict { rel: rel.to_string(), choice };
        match self.enqueue_or_run_git(job) {
            None | Some(Ok(_)) => Ok(()),
            Some(Err(e)) => {
                self.set_status(e.clone());
                Err(e)
            }
        }
    }

    #[allow(dead_code)] // public helper; UI discard-line goes through the confirmed prompt path
    pub fn discard_lines(&mut self, rel: &str, picked: &[HunkLineRef]) -> Result<(), String> {
        let job = self.build_discard_job(&DiscardRequest::Lines { rel: rel.to_string(), lines: picked.to_vec() })?;
        match self.enqueue_or_run_git(job) {
            None => Ok(()),
            Some(Ok(_)) => Ok(()),
            Some(Err(e)) => Err(e),
        }
    }

    #[allow(dead_code)] // public helper; UI discard-hunk goes through the confirmed prompt path
    pub fn discard_hunk(&mut self, rel: &str, picked: &[usize]) -> Result<(), String> {
        let job = self.build_hunk_job(
            rel,
            picked,
            false,
            vec!["--reverse"],
            format!("Discarded hunk in {rel}"),
        )?;
        match self.enqueue_or_run_git(job) {
            None => Ok(()),
            Some(Ok(_)) => Ok(()),
            Some(Err(e)) => Err(e),
        }
    }

    fn build_discard_job(&self, request: &DiscardRequest) -> Result<GitJob, String> {
        match request {
            DiscardRequest::Hunk { rel, hunks } => {
                self.build_hunk_job(rel, hunks, false, vec!["--reverse"], format!("Discarded hunk in {rel}"))
            }
            DiscardRequest::Lines { rel, lines } => {
                let diff = self
                    .diff_unstaged
                    .iter()
                    .find(|d| d.path() == rel)
                    .ok_or_else(|| format!("No unstaged text diff for {rel}"))?;
                selected_lines_patch(diff, rel, lines, LineApply::Discard)?;
                Ok(GitJob::Discard(request.clone()))
            }
            other => Ok(GitJob::Discard(other.clone())),
        }
    }

    pub fn set_diff_mode(&mut self, mode: DiffMode) {
        self.diff_mode = mode;
        self.diff.set_mode(mode);
        self.history_diff.set_mode(mode);
    }

    // ---- command palette ----

    pub fn open_palette(&mut self, kind: PaletteKind, tx: &mut Tx) {
        self.cancel_auto_completion();
        if kind != PaletteKind::WorkspaceSymbols {
            self.invalidate_workspace_symbols();
        }
        self.cancel_hover();
        self.completion = None;
        let mut query = TextEdit::new("");
        query.focused = true;
        self.tree_menu = None;
        self.tab_menu = None;
        self.shortcuts_open = false;
        self.palette = Some(Palette { kind, query, sel: 0 });
        tx.focus_when_shown("palette-input", true);
    }

    pub fn close_palette(&mut self, tx: &mut Tx) {
        if self.palette.as_ref().is_some_and(|p| p.kind == PaletteKind::WorkspaceSymbols) {
            self.invalidate_workspace_symbols();
        }
        self.palette = None;
        if !self.show_changes && self.tabs.get(self.active).is_some() {
            self.focus_editor(tx);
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

/// Transparent per-line source anchors for line-level Markdown preview scroll sync.
/// Blank lines are skipped; documents are capped to keep layout/paint work bounded.
fn remove_matching_tabs(tabs: &mut Vec<Tab>, active: &mut usize, path: &str, prefix: &str) {
    let active_rel = tabs.get(*active).map(|t| t.rel.clone());
    tabs.retain(|t| !(t.rel == path || t.rel.starts_with(prefix)));
    if let Some(rel) = active_rel {
        if let Some(i) = tabs.iter().position(|t| t.rel == rel) {
            *active = i;
        } else {
            *active = (*active).min(tabs.len().saturating_sub(1));
        }
    } else {
        *active = 0;
    }
}

pub fn is_identifier_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '$' || is_combining_mark(c)
}

fn is_combining_mark(c: char) -> bool {
    matches!(c as u32, 0x0300..=0x036F | 0x1AB0..=0x1AFF | 0x1DC0..=0x1DFF | 0x20D0..=0x20FF | 0xFE20..=0xFE2F)
}

/// Identifier-like word immediately before `caret` (byte offset), used for completion filtering.
pub fn identifier_prefix_at(text: &str, caret: usize) -> (usize, usize, String) {
    let mut end = caret.min(text.len());
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    let mut start = end;
    for (idx, ch) in text[..end].char_indices().rev() {
        if is_identifier_char(ch) {
            start = idx;
        } else {
            break;
        }
    }
    (start, end, text[start..end].to_string())
}

/// Replacement range for completion: an explicit identifier selection, else the whole identifier
/// touching the caret (so accepting mid-word never leaves a duplicated suffix), plus typed prefix.
pub fn completion_context(text: &str, anchor: usize, focus: usize) -> (usize, usize, String) {
    let len = text.len();
    let a = anchor.min(len);
    let f = focus.min(len);
    let (sel_start, sel_end) = (a.min(f), a.max(f));
    if sel_start < sel_end && text[sel_start..sel_end].chars().all(is_identifier_char) {
        return (sel_start, sel_end, text[sel_start..sel_end].to_string());
    }
    let (start, _, prefix) = identifier_prefix_at(text, f);
    let mut end = f;
    while end < len {
        let Some(ch) = text[end..].chars().next() else { break };
        if is_identifier_char(ch) {
            end += ch.len_utf8();
        } else {
            break;
        }
    }
    (start, end, prefix)
}

/// Identifier word containing or immediately adjacent to `caret` (for symbol rename).
pub fn identifier_at_caret(text: &str, caret: usize) -> Option<(usize, usize, String)> {
    let mut pos = caret.min(text.len());
    while pos > 0 && !text.is_char_boundary(pos) {
        pos -= 1;
    }
    if pos == text.len() || !text[pos..].chars().next().is_some_and(is_identifier_char) {
        if pos == 0 {
            return None;
        }
        let prev = text[..pos].chars().next_back()?;
        if !is_identifier_char(prev) {
            return None;
        }
        pos -= prev.len_utf8();
    }
    let mut start = pos;
    for (idx, ch) in text[..pos].char_indices().rev() {
        if is_identifier_char(ch) {
            start = idx;
        } else {
            break;
        }
    }
    let mut end = pos;
    for (idx, ch) in text[pos..].char_indices() {
        if is_identifier_char(ch) {
            end = pos + idx + ch.len_utf8();
        } else {
            break;
        }
    }
    if end > start {
        Some((start, end, text[start..end].to_string()))
    } else {
        None
    }
}

pub fn valid_identifier(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else { return false };
    (first.is_alphabetic() || first == '_' || first == '$')
        && chars.all(is_identifier_char)
}

/// Whole-word identifier occurrences (UTF-8 byte ranges) for symbol rename.
pub fn find_identifier_occurrences(text: &str, ident: &str) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    if ident.is_empty() {
        return out;
    }
    for (start, m) in text.match_indices(ident) {
        let end = start + m.len();
        let before_ok = text[..start]
            .chars()
            .next_back()
            .is_none_or(|c| !is_identifier_char(c));
        let after_ok = text[end..]
            .chars()
            .next()
            .is_none_or(|c| !is_identifier_char(c));
        if before_ok && after_ok {
            out.push((start, end));
        }
    }
    out
}

fn blank_bytes(out: &mut [u8], start: usize, end: usize) {
    let end = end.min(out.len());
    for b in &mut out[start.min(end)..end] {
        if *b != b'\n' && *b != b'\r' {
            *b = b' ';
        }
    }
}

/// Replaces strings and comments with spaces while keeping byte length and line breaks intact,
/// so symbol extraction, completion words and rename never see fakes inside prose or literals.
pub fn mask_source(text: &str, lang: &str) -> String {
    if lang.is_empty() || lang == "markdown" {
        return text.to_string();
    }
    let bytes = text.as_bytes();
    let n = bytes.len();
    let mut out = bytes.to_vec();
    let hash_comment = matches!(lang, "python" | "ruby" | "bash");
    let slash_comment = !matches!(
        lang,
        "python" | "ruby" | "bash" | "toml" | "yaml" | "lua" | "haskell" | "xml" | "html" | "csv" | "diff"
    );
    let block_comment = slash_comment || matches!(lang, "css" | "scss" | "sql" | "jsonc");
    let mut i = 0usize;
    while i < n {
        let b = bytes[i];
        if b == b'\n' || b == b'\r' {
            i += 1;
            continue;
        }
        if slash_comment && b == b'/' && i + 1 < n {
            if bytes[i + 1] == b'/' {
                let start = i;
                while i < n && bytes[i] != b'\n' {
                    i += 1;
                }
                blank_bytes(&mut out, start, i);
                continue;
            }
            if block_comment && bytes[i + 1] == b'*' {
                let start = i;
                let nested = matches!(lang, "rust" | "swift");
                let mut depth = 0usize;
                while i < n {
                    if nested && bytes[i] == b'/' && i + 1 < n && bytes[i + 1] == b'*' {
                        depth += 1;
                        i += 2;
                        continue;
                    }
                    if bytes[i] == b'*' && i + 1 < n && bytes[i + 1] == b'/' {
                        depth = depth.saturating_sub(1);
                        i += 2;
                        if depth == 0 {
                            break;
                        }
                        continue;
                    }
                    i += 1;
                }
                blank_bytes(&mut out, start, i);
                continue;
            }
        }
        if lang == "sql" && b == b'-' && i + 1 < n && bytes[i + 1] == b'-' {
            let start = i;
            while i < n && bytes[i] != b'\n' {
                i += 1;
            }
            blank_bytes(&mut out, start, i);
            continue;
        }
        if hash_comment && b == b'#' {
            let start = i;
            while i < n && bytes[i] != b'\n' {
                i += 1;
            }
            blank_bytes(&mut out, start, i);
            continue;
        }
        if lang == "rust" {
            let raw_start = if b == b'r' {
                Some(i + 1)
            } else if b == b'b' && bytes.get(i + 1) == Some(&b'r') {
                Some(i + 2)
            } else {
                None
            };
            if let Some(mut j) = raw_start {
                let mut hashes = 0usize;
                while j < n && bytes[j] == b'#' {
                    hashes += 1;
                    j += 1;
                }
                if j < n && bytes[j] == b'"' {
                    let start = i;
                    j += 1;
                    while j < n {
                        if bytes[j] == b'"' {
                            let mut k = j + 1;
                            let mut cnt = 0usize;
                            while k < n && cnt < hashes && bytes[k] == b'#' {
                                cnt += 1;
                                k += 1;
                            }
                            if cnt == hashes {
                                j = k;
                                break;
                            }
                        }
                        j += 1;
                    }
                    blank_bytes(&mut out, start, j);
                    i = j;
                    continue;
                }
            }
            if b == b'\'' {
                let mut j = i + 1;
                if j < n {
                    if bytes[j] == b'\\' {
                        j += 1;
                        if j < n {
                            j += 1;
                        }
                    } else if let Some(ch) = text[j..].chars().next() {
                        j += ch.len_utf8();
                    }
                    if j < n && bytes[j] == b'\'' {
                        blank_bytes(&mut out, i, j + 1);
                        i = j + 1;
                        continue;
                    }
                }
                // A lifetime tick is code, not a string.
                i += 1;
                continue;
            }
        }
        if lang == "python" && (b == b'"' || b == b'\'') {
            if i + 2 < n && bytes[i + 1] == b && bytes[i + 2] == b {
                let start = i;
                let mut j = i + 3;
                while j < n {
                    if bytes[j] == b'\\' {
                        j += 2;
                        continue;
                    }
                    if bytes[j] == b && j + 2 < n && bytes[j + 1] == b && bytes[j + 2] == b {
                        j += 3;
                        break;
                    }
                    j += 1;
                }
                blank_bytes(&mut out, start, j);
                i = j;
                continue;
            }
        }
        if b == b'`' && matches!(lang, "go" | "javascript" | "typescript" | "tsx" | "jsx" | "vue" | "svelte") {
            let start = i;
            let mut j = i + 1;
            while j < n {
                if lang != "go" && bytes[j] == b'\\' {
                    j += 2;
                    continue;
                }
                if bytes[j] == b'`' {
                    j += 1;
                    break;
                }
                j += 1;
            }
            blank_bytes(&mut out, start, j);
            i = j;
            continue;
        }
        if b == b'"' || b == b'\'' {
            let start = i;
            let mut j = i + 1;
            let mut closed = false;
            while j < n {
                if bytes[j] == b'\\' {
                    j += 2;
                    continue;
                }
                if bytes[j] == b {
                    j += 1;
                    closed = true;
                    break;
                }
                if bytes[j] == b'\n' {
                    break;
                }
                j += 1;
            }
            if closed || j > i + 1 {
                blank_bytes(&mut out, start, j);
                i = j;
                continue;
            }
        }
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| text.to_string())
}

/// True when `byte` sits inside a masked string/comment region for a code file.
pub fn is_in_masked_region(text: &str, rel: &str, byte: usize) -> bool {
    let Some(lang) = language_for(rel) else { return false };
    if lang == "markdown" {
        return false;
    }
    let masked = mask_source(text, lang);
    let orig = text.as_bytes();
    let mask = masked.as_bytes();
    let at = |i: usize| -> bool {
        i < orig.len()
            && !orig[i].is_ascii_whitespace()
            && orig[i] != b' '
            && mask.get(i) == Some(&b' ')
            && orig[i] != b' '
    };
    let idx = byte.min(orig.len());
    if at(idx) {
        return true;
    }
    idx > 0 && at(idx - 1)
}

/// Whole-word occurrences that lie in code (never inside strings or comments).
pub fn find_code_occurrences(text: &str, rel: &str, ident: &str) -> Vec<(usize, usize)> {
    let lang = language_for(rel).unwrap_or("");
    let masked = mask_source(text, lang);
    find_identifier_occurrences(&masked, ident)
}

fn push_symbol(
    out: &mut Vec<DocumentSymbol>,
    name: String,
    kind: SymbolKind,
    line: usize,
    line_start: usize,
    source_line: &str,
    match_start: usize,
) {
    if name.is_empty() || out.len() >= 2000 {
        return;
    }
    let ms = match_start.min(source_line.len());
    let byte = line_start + ms;
    let col = source_line[..ms].chars().count();
    if !out.iter().any(|s| s.line == line && s.byte == byte && s.name == name) {
        out.push(DocumentSymbol { name, kind, line, col, byte });
    }
}

fn indent_width(s: &str) -> usize {
    s.chars()
        .take_while(|c| *c == ' ' || *c == '\t')
        .map(|c| if c == '\t' { 4 } else { 1 })
        .sum()
}

/// Lean document symbol extraction for common languages (plus Markdown headings). Strings and
/// comments are masked out first; Markdown skips frontmatter, fences and HTML comments.
fn lsp_symbol_kind(kind: u32) -> SymbolKind {
    match kind {
        2 | 3 | 4 => SymbolKind::Module,
        5 => SymbolKind::Class,
        6 | 9 => SymbolKind::Method,
        7 | 8 | 13 => SymbolKind::Variable,
        10 => SymbolKind::Enum,
        11 => SymbolKind::Interface,
        12 => SymbolKind::Function,
        14 => SymbolKind::Const,
        23 => SymbolKind::Struct,
        26 => SymbolKind::Type,
        _ => SymbolKind::Other,
    }
}

fn convert_lsp_document_symbols(
    text: &str,
    entries: &[lsp::DocumentSymbolEntry],
) -> Vec<DocumentSymbol> {
    entries
        .iter()
        .filter_map(|entry| {
            let line = (entry.line as usize).min(u32::MAX as usize);
            let byte = lsp::position_to_byte(
                text,
                lsp::Position { line: entry.line, character: entry.character },
            )
            .min(text.len());
            Some(DocumentSymbol {
                name: entry.name.clone(),
                kind: lsp_symbol_kind(entry.kind),
                line,
                col: entry.character as usize,
                byte,
            })
        })
        .collect()
}

fn convert_lsp_workspace_symbols(
    root: &Path,
    open: &HashMap<String, String>,
    entries: &[lsp::WorkspaceSymbolEntry],
) -> Vec<WorkspaceSymbolHit> {
    let mut texts: HashMap<String, Option<String>> = HashMap::new();
    let mut out = Vec::new();
    for entry in entries {
        let text = texts
            .entry(entry.rel.clone())
            .or_insert_with(|| {
                open.get(&entry.rel)
                    .cloned()
                    .or_else(|| std::fs::read_to_string(root.join(&entry.rel)).ok())
            });
        let Some(text) = text.as_deref() else { continue };
        let mut byte = lsp::position_to_byte(
            text,
            lsp::Position { line: entry.line, character: entry.character },
        )
        .min(text.len());
        let mut line = entry.line as usize;
        let mut col = entry.character as usize;
        if entry.line == 0 && entry.character == 0 {
            if let Some(pos) = text.find(&entry.name) {
                byte = pos;
                line = text[..byte].bytes().filter(|b| *b == b'\n').count();
                let line_start = text[..byte].rfind('\n').map(|i| i + 1).unwrap_or(0);
                col = text[line_start..byte].chars().count();
            }
        }
        out.push(WorkspaceSymbolHit {
            rel: entry.rel.clone(),
            symbol: DocumentSymbol {
                name: entry.name.clone(),
                kind: lsp_symbol_kind(entry.kind),
                line,
                col,
                byte,
            },
        });
    }
    out
}

pub fn document_symbols(text: &str, rel: &str) -> Vec<DocumentSymbol> {
    let lang = language_for(rel).unwrap_or("");
    let is_markdown = lang == "markdown";
    let masked = if is_markdown || lang.is_empty() { String::new() } else { mask_source(text, lang) };
    let mut out = Vec::new();
    let mut offset = 0usize;
    let mut mask_lines = (!masked.is_empty()).then(|| masked.split('\n'));
    static RUST: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    static RUST_IMPL: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    static PY: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    static JS_DECL: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    static JS_VAR: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    static JS_METHOD: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    static GO_FUNC: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    static GO_TYPE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    static GO_VAR: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    static GENERIC: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    static SHELL_FN: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    static DEFINE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let mut md_fence: Option<(u8, usize)> = None;
    let mut md_frontmatter = false;
    let mut md_html_comment = false;
    let mut py_stack: Vec<(usize, bool)> = Vec::new();
    let mut rust_depth = 0usize;
    let mut rust_impl_depths: Vec<usize> = Vec::new();
    let mut rust_pending_impl = false;
    for (line_idx, raw_line) in text.split('\n').enumerate() {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        let masked_raw = mask_lines.as_mut().and_then(|it| it.next()).unwrap_or(raw_line);
        let code = masked_raw.strip_suffix('\r').unwrap_or(masked_raw);
        let line_start = offset;
        offset += raw_line.len() + 1;
        let trimmed = line.trim_start();
        if trimmed.is_empty() {
            continue;
        }
        if !is_markdown {
            let code_trimmed = code.trim_start();
            if code_trimmed.is_empty() {
                continue;
            }
        }
        let t = code.trim_start();
        let col_ws = code.len().saturating_sub(t.len());
        let indent = indent_width(code);
        match lang {
            "rust" => {
                rust_impl_depths.retain(|d| rust_depth >= *d);
                let re_impl = RUST_IMPL.get_or_init(|| {
                    Regex::new(r"^\s*(?:pub(?:\([^)]*\))?\s+)?(?:(?:unsafe|default)\s+)*(?:impl|trait)\b").unwrap()
                });
                let impl_header = re_impl.is_match(code);
                let re = RUST.get_or_init(|| {
                    Regex::new(r"^\s*(?:pub(?:\([^)]*\))?\s+)?(?:(?:const|async|unsafe|extern)\s+)*(fn|struct|enum|trait|type|const|static|mod|macro_rules!)\s+([\p{Alphabetic}_][\p{Alphabetic}\p{Nd}_]*)").unwrap()
                });
                if let Some(c) = re.captures(code) {
                    let kw = &c[1];
                    let name = c[2].to_string();
                    let kind = match kw {
                        "fn" => {
                            if rust_impl_depths.is_empty() {
                                SymbolKind::Function
                            } else {
                                SymbolKind::Method
                            }
                        }
                        "struct" => SymbolKind::Struct,
                        "enum" => SymbolKind::Enum,
                        "trait" => SymbolKind::Trait,
                        "type" => SymbolKind::Type,
                        "const" | "static" => SymbolKind::Const,
                        "mod" => SymbolKind::Module,
                        _ => SymbolKind::Other,
                    };
                    let m = c.get(2).unwrap();
                    push_symbol(&mut out, name, kind, line_idx, line_start, line, m.start());
                }
                if impl_header {
                    if code.contains('{') {
                        rust_impl_depths.push(rust_depth + 1);
                        rust_pending_impl = false;
                    } else {
                        rust_pending_impl = true;
                    }
                } else if rust_pending_impl && code.contains('{') {
                    rust_impl_depths.push(rust_depth + 1);
                    rust_pending_impl = false;
                }
                let opens = code.bytes().filter(|b| *b == b'{').count();
                let closes = code.bytes().filter(|b| *b == b'}').count();
                rust_depth = rust_depth.saturating_add(opens).saturating_sub(closes);
            }
            "python" => {
                while py_stack.last().is_some_and(|(ind, _)| *ind >= indent) {
                    py_stack.pop();
                }
                let re = PY.get_or_init(|| {
                    Regex::new(r"^\s*(?:async\s+)?(def|class)\s+([\p{Alphabetic}_][\p{Alphabetic}\p{Nd}_]*)").unwrap()
                });
                if let Some(c) = re.captures(code) {
                    let is_class = &c[1] == "class";
                    let kind = if is_class {
                        SymbolKind::Class
                    } else if py_stack.last().is_some_and(|(_, cls)| *cls) {
                        SymbolKind::Method
                    } else {
                        SymbolKind::Function
                    };
                    let m = c.get(2).unwrap();
                    push_symbol(&mut out, c[2].to_string(), kind, line_idx, line_start, line, m.start());
                    py_stack.push((indent, is_class));
                }
            }
            "javascript" | "typescript" | "tsx" | "jsx" | "vue" | "svelte" => {
                let re = JS_DECL.get_or_init(|| {
                    Regex::new(r"^\s*(?:export\s+)?(?:default\s+)?(?:declare\s+)?(?:abstract\s+)?(?:async\s+)?(function\*?|class|interface|type|enum|namespace|module)\s+([\p{Alphabetic}_$][\p{Alphabetic}\p{Nd}_$]*)").unwrap()
                });
                let re_var = JS_VAR.get_or_init(|| {
                    Regex::new(r"^\s*(?:export\s+)?(?:declare\s+)?(const|let|var)\s+([\p{Alphabetic}_$][\p{Alphabetic}\p{Nd}_$]*)\s*(?::[^=;\n]+)?=").unwrap()
                });
                let mut matched = false;
                if let Some(c) = re.captures(code) {
                    let kind = match &c[1] {
                        k if k.starts_with("function") => SymbolKind::Function,
                        "class" => SymbolKind::Class,
                        "interface" => SymbolKind::Interface,
                        "type" => SymbolKind::Type,
                        "enum" => SymbolKind::Enum,
                        _ => SymbolKind::Module,
                    };
                    let m = c.get(2).unwrap();
                    push_symbol(&mut out, c[2].to_string(), kind, line_idx, line_start, line, m.start());
                    matched = true;
                }
                if !matched && col_ws == 0 {
                    if let Some(c) = re_var.captures(code) {
                        let kind = if &c[1] == "const" { SymbolKind::Const } else { SymbolKind::Variable };
                        let m = c.get(2).unwrap();
                        push_symbol(&mut out, c[2].to_string(), kind, line_idx, line_start, line, m.start());
                        matched = true;
                    }
                }
                if !matched && col_ws > 0 {
                    let re_m = JS_METHOD.get_or_init(|| {
                        Regex::new(r"^\s*(?:(?:public|private|protected|static|async|readonly|override|abstract|declare|get|set)\s+)*\*?\s*#?([\p{Alphabetic}_$][\p{Alphabetic}\p{Nd}_$]*)\s*(?:<[^>{}]*>)?\s*\([^)]*\)\s*(?::[^;{]*)?(?:\{|;)").unwrap()
                    });
                    if let Some(c) = re_m.captures(code) {
                        let name = &c[1];
                        if !matches!(
                            name,
                            "if" | "for" | "while" | "switch" | "catch" | "with" | "function" | "return"
                                | "do" | "try" | "else" | "finally" | "await" | "yield" | "super" | "new"
                                | "class" | "interface" | "type" | "enum"
                        ) {
                            let m = c.get(1).unwrap();
                            push_symbol(&mut out, name.to_string(), SymbolKind::Method, line_idx, line_start, line, m.start());
                        }
                    }
                }
            }
            "go" => {
                let re_f = GO_FUNC.get_or_init(|| {
                    Regex::new(r"^\s*func\s+(?:\([^)]*\)\s*)?([\p{Alphabetic}_][\p{Alphabetic}\p{Nd}_]*)\s*(?:\[[^\]]*\])?\s*\(").unwrap()
                });
                if let Some(c) = re_f.captures(code) {
                    let kind = if code.trim_start().starts_with("func (") { SymbolKind::Method } else { SymbolKind::Function };
                    let m = c.get(1).unwrap();
                    push_symbol(&mut out, c[1].to_string(), kind, line_idx, line_start, line, m.start());
                } else {
                    let re_t = GO_TYPE.get_or_init(|| {
                        Regex::new(r"^\s*type\s+([\p{Alphabetic}_][\p{Alphabetic}\p{Nd}_]*)\s*(?:\[[^\]]*\])?\s*(struct|interface)?\b").unwrap()
                    });
                    if let Some(c) = re_t.captures(code) {
                        let kind = match c.get(2).map(|m| m.as_str()) {
                            Some("struct") => SymbolKind::Struct,
                            Some("interface") => SymbolKind::Interface,
                            _ => SymbolKind::Type,
                        };
                        let m = c.get(1).unwrap();
                        push_symbol(&mut out, c[1].to_string(), kind, line_idx, line_start, line, m.start());
                    } else if col_ws == 0 {
                        let re_v = GO_VAR.get_or_init(|| {
                            Regex::new(r"^\s*(const|var)\s+([\p{Alphabetic}_][\p{Alphabetic}\p{Nd}_]*)").unwrap()
                        });
                        if let Some(c) = re_v.captures(code) {
                            let kind = if &c[1] == "const" { SymbolKind::Const } else { SymbolKind::Variable };
                            let m = c.get(2).unwrap();
                            push_symbol(&mut out, c[2].to_string(), kind, line_idx, line_start, line, m.start());
                        }
                    }
                }
            }
            "markdown" => {
                let t = line.trim_start();
                if line_idx == 0 && (t == "---" || t == "+++") {
                    md_frontmatter = true;
                    continue;
                }
                if md_frontmatter {
                    if t == "---" || t == "..." || t == "+++" {
                        md_frontmatter = false;
                    }
                    continue;
                }
                if md_html_comment {
                    if t.contains("-->") {
                        md_html_comment = false;
                    }
                    continue;
                }
                if let Some((fch, flen)) = md_fence {
                    let cnt = t.bytes().take_while(|b| *b == fch).count();
                    if cnt >= flen && t[cnt..].trim().is_empty() {
                        md_fence = None;
                    }
                    continue;
                }
                if t.starts_with("```") || t.starts_with("~~~") {
                    let fch = t.as_bytes()[0];
                    let flen = t.bytes().take_while(|b| *b == fch).count();
                    md_fence = Some((fch, flen));
                    continue;
                }
                if t.starts_with("<!--") {
                    if !t.contains("-->") {
                        md_html_comment = true;
                    }
                    continue;
                }
                if t.starts_with('#') {
                    let hashes = t.bytes().take_while(|b| *b == b'#').count();
                    if (1..=6).contains(&hashes)
                        && t.as_bytes().get(hashes).is_some_and(|b| *b == b' ' || *b == b'\t')
                    {
                        let after = &t[hashes..];
                        let lead = after.len() - after.trim_start().len();
                        let mut name = after.trim().trim_end_matches('#').trim_end().to_string();
                        if name.is_empty() {
                            continue;
                        }
                        let _ = &mut name;
                        let match_start = col_ws + hashes + lead;
                        push_symbol(&mut out, name, SymbolKind::Heading, line_idx, line_start, line, match_start);
                    }
                }
            }
            "" => {}
            _ => {
                if let Some(c) = DEFINE.get_or_init(|| {
                    Regex::new(r"^\s*#\s*define\s+([\p{Alphabetic}_][\p{Alphabetic}\p{Nd}_]*)").unwrap()
                }).captures(code)
                {
                    let m = c.get(1).unwrap();
                    push_symbol(&mut out, c[1].to_string(), SymbolKind::Const, line_idx, line_start, line, m.start());
                    continue;
                }
                if lang == "bash" {
                    if let Some(c) = SHELL_FN.get_or_init(|| {
                        Regex::new(r"^\s*(?:function\s+)?([\p{Alphabetic}_][\p{Alphabetic}\p{Nd}_]*)\s*\(\s*\)\s*\{").unwrap()
                    }).captures(code)
                    {
                        let m = c.get(1).unwrap();
                        push_symbol(&mut out, c[1].to_string(), SymbolKind::Function, line_idx, line_start, line, m.start());
                        continue;
                    }
                }
                let re = GENERIC.get_or_init(|| {
                    Regex::new(r"^\s*(?:(?:export|public|private|protected|static|final|abstract|async|pub|local|declare)\s+)*(fn|func|fun|def|function|sub|proc|class|struct|interface|trait|enum|record|object|protocol|union|const|let|var|val|type|module|namespace)\s+([\p{Alphabetic}_][\p{Alphabetic}\p{Nd}_]*)").unwrap()
                });
                if let Some(c) = re.captures(code) {
                    let kind = match &c[1] {
                        "fn" | "func" | "fun" | "def" | "function" | "sub" | "proc" => SymbolKind::Function,
                        "class" => SymbolKind::Class,
                        "struct" | "record" | "union" => SymbolKind::Struct,
                        "interface" | "protocol" => SymbolKind::Interface,
                        "trait" => SymbolKind::Trait,
                        "enum" => SymbolKind::Enum,
                        "const" | "val" => SymbolKind::Const,
                        "let" | "var" => SymbolKind::Variable,
                        "type" => SymbolKind::Type,
                        _ => SymbolKind::Module,
                    };
                    let m = c.get(2).unwrap();
                    push_symbol(&mut out, c[2].to_string(), kind, line_idx, line_start, line, m.start());
                }
            }
        }
    }
    out
}

fn language_keywords(lang: &str) -> &'static [&'static str] {
    match lang {
        "rust" => &[
            "fn", "let", "mut", "pub", "struct", "enum", "impl", "trait", "match", "if", "else", "for",
            "while", "loop", "return", "use", "mod", "const", "static", "async", "await", "where",
            "Some", "None", "Ok", "Err", "self", "Self", "String", "Vec", "Option", "Result",
        ],
        "python" => &[
            "def", "class", "return", "import", "from", "as", "if", "elif", "else", "for", "while",
            "in", "not", "and", "or", "None", "True", "False", "try", "except", "finally", "with",
            "lambda", "yield", "async", "await", "self", "pass", "break", "continue", "list", "dict",
            "str", "int", "float", "bool",
        ],
        "javascript" | "typescript" | "tsx" | "jsx" | "vue" | "svelte" => &[
            "function", "const", "let", "var", "return", "if", "else", "for", "while", "class",
            "interface", "type", "import", "export", "from", "await", "async", "new", "this",
            "null", "undefined", "true", "false", "try", "catch", "finally", "switch", "case",
            "break", "continue", "throw", "extends", "implements", "public", "private", "protected",
            "readonly", "string", "number", "boolean", "Promise", "Array", "Object",
        ],
        "go" => &[
            "func", "package", "import", "var", "const", "type", "struct", "interface", "return",
            "if", "else", "for", "range", "switch", "case", "default", "go", "defer", "chan",
            "map", "select", "break", "continue", "nil", "true", "false", "string", "int", "error",
        ],
        "markdown" => &[],
        _ => &[
            "if", "else", "for", "while", "return", "function", "class", "struct", "const", "let",
            "var", "true", "false", "null", "None", "import", "export", "type", "interface",
        ],
    }
}

/// Built-in completion candidates: document symbols, language keywords and frequent code words.
pub fn completion_candidates(text: &str, rel: &str) -> Vec<CompletionItem> {
    let lang = language_for(rel).unwrap_or("");
    let is_markdown = lang == "markdown";
    let mut items: Vec<CompletionItem> = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    for sym in document_symbols(text, rel) {
        if sym.name.chars().all(is_identifier_char) && seen.insert(sym.name.clone()) {
            items.push(CompletionItem {
                label: sym.name,
                detail: sym.kind.label().to_string(),
                kind: CompletionKind::Symbol,
                template: None,
                insert_text: None,
                filter_text: None,
                sort_text: None,
                edit_range: None,
            });
        }
    }
    for (label, template) in language_snippets(lang) {
        if seen.insert(label.to_string()) {
            items.push(CompletionItem {
                label: label.to_string(),
                detail: String::new(),
                kind: CompletionKind::Snippet,
                template: Some(template.to_string()),
                insert_text: None,
                filter_text: None,
                sort_text: None,
                edit_range: None,
            });
        }
    }
    for kw in language_keywords(lang) {
        if seen.insert((*kw).to_string()) {
            items.push(CompletionItem {
                label: (*kw).to_string(),
                detail: lang.to_string(),
                kind: CompletionKind::Keyword,
                template: None,
                insert_text: None,
                filter_text: None,
                sort_text: None,
                edit_range: None,
            });
        }
    }
    if !is_markdown {
        let masked = if lang.is_empty() { None } else { Some(mask_source(text, lang)) };
        let source = masked.as_deref().unwrap_or(text);
        static WORD: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
        let re = WORD.get_or_init(|| {
            Regex::new(r"[\p{Alphabetic}_$][\p{Alphabetic}\p{Nd}_$]*").unwrap()
        });
        let mut counts: HashMap<String, usize> = HashMap::new();
        for m in re.find_iter(source) {
            let w = m.as_str();
            if w.chars().count() >= 2 {
                *counts.entry(w.to_string()).or_insert(0) += 1;
            }
        }
        let mut words: Vec<(String, usize)> = counts.into_iter().collect();
        words.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        for (w, count) in words {
            if items.len() >= 220 {
                break;
            }
            if seen.insert(w.clone()) {
                items.push(CompletionItem {
                    label: w,
                    detail: format!("word ×{count}"),
                    kind: CompletionKind::Word,
                    template: None,
                    insert_text: None,
                    filter_text: None,
                    sort_text: None,
                    edit_range: None,
                });
            }
        }
    }
    items.truncate(220);
    items
}

fn completion_match_score(query: &str, label: &str) -> Option<i32> {
    let q: Vec<char> = query.chars().flat_map(|c| c.to_lowercase()).collect();
    if q.is_empty() {
        return Some(0);
    }
    let l: Vec<char> = label.chars().flat_map(|c| c.to_lowercase()).collect();
    let mut qi = 0usize;
    let mut score = 0i32;
    let mut last: Option<usize> = None;
    for (i, ch) in l.iter().enumerate() {
        if qi < q.len() && *ch == q[qi] {
            score += 1;
            if last.is_some_and(|p| i == p + 1) {
                score += 4;
            }
            if i == 0 {
                score += 6;
            } else if matches!(l[i - 1], '_' | '-' | ' ') {
                score += 6;
            } else if l[i - 1].is_lowercase() && ch.is_uppercase() {
                score += 3;
            }
            last = Some(i);
            qi += 1;
        }
    }
    (qi == q.len()).then_some(score)
}

fn completion_haystack(item: &CompletionItem) -> &str {
    item.filter_text
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or(&item.label)
        .trim_start_matches('.')
}

fn filter_completion_items(all: &[CompletionItem], prefix: &str) -> Vec<CompletionItem> {
    let p = prefix.to_lowercase();
    let mut scored: Vec<(i32, usize, &CompletionItem)> = all
        .iter()
        .enumerate()
        .filter_map(|(order, item)| {
            let score = completion_match_score(&p, completion_haystack(item))?;
            Some((score, order, item))
        })
        .collect();
    scored.sort_by(|a, b| {
        let ha = completion_haystack(a.2).to_lowercase();
        let hb = completion_haystack(b.2).to_lowercase();
        let sa = if p.is_empty() || ha.starts_with(&p) { 0 } else { 1 };
        let sb = if p.is_empty() || hb.starts_with(&p) { 0 } else { 1 };
        let both_lsp = matches!(a.2.kind, CompletionKind::Lsp(_)) && matches!(b.2.kind, CompletionKind::Lsp(_));
        if both_lsp {
            return sa.cmp(&sb)
                .then_with(|| {
                    a.2.sort_text
                        .as_deref()
                        .unwrap_or("")
                        .cmp(b.2.sort_text.as_deref().unwrap_or(""))
                })
                .then(a.1.cmp(&b.1))
                .then(a.2.label.cmp(&b.2.label));
        }
        let ka = match a.2.kind {
            CompletionKind::Symbol => 0,
            CompletionKind::Snippet => 1,
            CompletionKind::Keyword => 2,
            CompletionKind::Word => 3,
            CompletionKind::Lsp(_) => 0,
        };
        let kb = match b.2.kind {
            CompletionKind::Symbol => 0,
            CompletionKind::Snippet => 1,
            CompletionKind::Keyword => 2,
            CompletionKind::Word => 3,
            CompletionKind::Lsp(_) => 0,
        };
        sa.cmp(&sb)
            .then(ka.cmp(&kb))
            .then(b.0.cmp(&a.0))
            .then(a.2.label.chars().count().cmp(&b.2.label.chars().count()))
            .then(ha.cmp(&hb))
    });
    scored.into_iter().take(50).map(|(_, _, item)| item.clone()).collect()
}

fn visible_completion_items(all: &[CompletionItem], prefix: &str) -> Vec<CompletionItem> {
    let mut items = filter_completion_items(all, prefix);
    if !prefix.is_empty() {
        items.retain(|item| item.label != prefix || item.kind == CompletionKind::Snippet);
    }
    items
}

/// Language snippet table: `(trigger, template)`; templates use `${n:default}`, `${n}`, `$n`
/// and `$0` for the final caret.
fn language_snippets(lang: &str) -> Vec<(&'static str, &'static str)> {
    match lang {
        "rust" => vec![
            ("fn", "fn ${1:name}(${2}) {\n    $0\n}"),
            ("test", "#[test]\nfn ${1:name}() {\n    $0\n}"),
            ("struct", "struct ${1:Name} {\n    $0\n}"),
            ("impl", "impl ${1:Type} {\n    $0\n}"),
            ("match", "match ${1:value} {\n    ${2:_} => ${0},\n}"),
            ("for", "for ${1:item} in ${2:iter} {\n    $0\n}"),
            ("main", "fn main() {\n    $0\n}"),
            ("println", "println!(\"${1}\");"),
        ],
        "python" => vec![
            ("def", "def ${1:name}(${2}):\n    $0"),
            ("class", "class ${1:Name}:\n    $0"),
            ("if", "if ${1:condition}:\n    $0"),
            ("for", "for ${1:item} in ${2:iterable}:\n    $0"),
            ("with", "with ${1:expr} as ${2:value}:\n    $0"),
            ("try", "try:\n    $0\nexcept ${1:Exception} as e:\n    ${2:pass}"),
            ("main", "if __name__ == \"__main__\":\n    $0"),
            ("dataclass", "@dataclass\nclass ${1:Name}:\n    $0"),
        ],
        "javascript" | "typescript" | "tsx" | "jsx" | "vue" | "svelte" => {
            let mut snippets = vec![
                ("function", "function ${1:name}(${2}) {\n    $0\n}"),
                ("class", "class ${1:Name} {\n    constructor(${2}) {\n        $0\n    }\n}"),
                ("if", "if (${1:condition}) {\n    $0\n}"),
                ("forof", "for (const ${1:item} of ${2:items}) {\n    $0\n}"),
                ("log", "console.log(${1});"),
                ("import", "import { ${1:name} } from \"${2:module}\";"),
                ("try", "try {\n    ${1}\n} catch (${2:err}) {\n    ${3}\n}"),
            ];
            if matches!(lang, "typescript" | "tsx") {
                snippets.push(("interface", "interface ${1:Name} {\n    $0\n}"));
                snippets.push(("type", "type ${1:Name} = ${0};"));
            }
            snippets
        }
        "go" => vec![
            ("func", "func ${1:name}(${2}) ${3} {\n    $0\n}"),
            ("iferr", "if err != nil {\n    return ${1:err}\n}"),
            ("forrange", "for ${1:i}, ${2:v} := range ${3:xs} {\n    $0\n}"),
            ("struct", "type ${1:Name} struct {\n    $0\n}"),
            ("interface", "type ${1:Name} interface {\n    $0\n}"),
            ("test", "func Test${1:Name}(t *testing.T) {\n    $0\n}"),
            ("main", "func main() {\n    $0\n}"),
        ],
        "markdown" => vec![
            ("h1", "# ${1:Title}\n\n${0}"),
            ("h2", "## ${1:Title}\n\n${0}"),
            ("h3", "### ${1:Title}\n\n${0}"),
            ("link", "[${1:text}](${2:url})"),
            ("img", "![${1:alt}](${2:path})"),
            ("code", "```${1:lang}\n${0}\n```"),
            ("table", "| ${1:Col} | ${2:Col} |\n| --- | --- |\n| ${0} |  |"),
            ("task", "- [ ] ${1:item}"),
            ("mermaid", "```mermaid\n${1:flowchart LR}\n${0}\n```"),
            ("frontmatter", "---\ntitle: ${1:Title}\n---\n${0}"),
        ],
        _ => Vec::new(),
    }
}

/// Renders a snippet template, choosing the lowest numbered placeholder (or `$0` caret when no
/// numbered placeholder exists). Multi-line templates get the current line's indentation.
pub fn render_snippet(
    template: &str,
    base_indent: &str,
    eol: &str,
) -> (String, Option<(usize, usize)>, Option<usize>) {
    let mut out = String::new();
    let mut chosen: Option<(usize, usize)> = None;
    let mut chosen_num = usize::MAX;
    let mut final_caret: Option<usize> = None;
    let bytes = template.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' && i + 1 < bytes.len() && bytes[i + 1] == b'$' {
            out.push('$');
            i += 2;
            continue;
        }
        if b == b'$' {
            if i + 1 < bytes.len() && bytes[i + 1] == b'{' {
                if let Some(rel) = template[i + 2..].find('}') {
                    let close = i + 2 + rel;
                    let inside = &template[i + 2..close];
                    let (num_part, default) = match inside.split_once(':') {
                        Some((n, d)) => (n, d),
                        None => (inside, ""),
                    };
                    if let Ok(num) = num_part.trim().parse::<usize>() {
                        let start = out.len();
                        out.push_str(&default.replace("\\$", "$"));
                        let end = out.len();
                        if num == 0 {
                            final_caret = Some(start);
                        } else if num < chosen_num {
                            chosen_num = num;
                            chosen = Some((start, end));
                        }
                        i = close + 1;
                        continue;
                    }
                }
            } else if i + 1 < bytes.len() && bytes[i + 1].is_ascii_digit() {
                let start_i = i + 1;
                let mut j = start_i;
                while j < bytes.len() && bytes[j].is_ascii_digit() {
                    j += 1;
                }
                if let Ok(num) = template[start_i..j].parse::<usize>() {
                    let pos = out.len();
                    if num == 0 {
                        final_caret = Some(pos);
                    } else if num < chosen_num {
                        chosen_num = num;
                        chosen = Some((pos, pos));
                    }
                    i = j;
                    continue;
                }
            }
        }
        if b == b'\n' {
            out.push_str(eol);
            i += 1;
            if i < bytes.len() && bytes[i] != b'\n' && bytes[i] != b'\r' {
                out.push_str(base_indent);
            }
            continue;
        }
        if b == b'\r' {
            i += 1;
            continue;
        }
        let ch = template[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    (out, chosen, final_caret)
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct SignatureInfo {
    name: String,
    params: Vec<String>,
    return_type: Option<String>,
}

fn split_signature_params(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut depth = 0i32;
    for (idx, ch) in raw.char_indices() {
        match ch {
            '(' | '[' | '{' | '<' => depth += 1,
            ')' | ']' | '}' | '>' => depth = (depth - 1).max(0),
            ',' if depth == 0 => {
                let part = raw[start..idx].split_whitespace().collect::<Vec<_>>().join(" ");
                if !part.is_empty() {
                    out.push(part);
                }
                start = idx + 1;
            }
            _ => {}
        }
    }
    let tail = raw[start..].split_whitespace().collect::<Vec<_>>().join(" ");
    if !tail.is_empty() {
        out.push(tail);
    }
    out
}

fn clean_signature_return_text(raw: &str) -> Option<String> {
    let raw = raw.split(" where ").next().unwrap_or(raw).trim();
    let raw = raw.trim_end_matches(|c| c == '{' || c == ';').trim();
    if raw.is_empty() {
        None
    } else {
        Some(raw.split_whitespace().collect::<Vec<_>>().join(" "))
    }
}

/// Given the index of an opening `(`, returns the index of its matching `)` in masked source.
fn balanced_close_paren(masked: &str, open: usize) -> Option<usize> {
    let bytes = masked.as_bytes();
    if bytes.get(open) != Some(&b'(') {
        return None;
    }
    let mut depth = 0i32;
    let mut i = open;
    while i < bytes.len() {
        match bytes[i] {
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            b'\0' => {}
            _ => {}
        }
        i += 1;
    }
    None
}

fn signature_from_open(
    masked: &str,
    open: usize,
    lang: &str,
    require_body: bool,
) -> Option<(Vec<String>, Option<String>)> {
    let close = balanced_close_paren(masked, open)?;
    let params = split_signature_params(&masked[open + 1..close]);
    let line_end = masked[close + 1..]
        .find('\n')
        .map(|i| close + 1 + i)
        .unwrap_or(masked.len());
    let tail = &masked[close + 1..line_end];
    if lang == "python" {
        let header = tail.trim_start();
        let ret = header.strip_prefix("->")?;
        let ret = ret.split(':').next().unwrap_or("").trim();
        return Some((params, clean_signature_return_text(ret)));
    }
    let body = tail.find('{').or_else(|| tail.find(';'));
    if require_body && body.is_none() {
        return None;
    }
    let before = match body {
        Some(pos) => &tail[..pos],
        None => tail,
    }
    .trim();
    let ret = if let Some(r) = before.strip_prefix("->") {
        Some(r.trim())
    } else if let Some(r) = before.strip_prefix(':') {
        Some(r.trim())
    } else if lang == "go" {
        Some(before)
    } else {
        None
    };
    Some((params, ret.and_then(clean_signature_return_text)))
}

fn push_signature_decl(
    out: &mut Vec<SignatureInfo>,
    masked: &str,
    name: &str,
    open: usize,
    lang: &str,
    require_body: bool,
) {
    let Some((params, return_type)) = signature_from_open(masked, open, lang, require_body) else {
        return;
    };
    if !out.iter().any(|s| s.name == name && s.params == params) {
        out.push(SignatureInfo { name: name.to_string(), params, return_type });
    }
}

fn document_signatures(text: &str, lang: &str) -> Vec<SignatureInfo> {
    if lang.is_empty() || lang == "markdown" {
        return Vec::new();
    }
    let masked = mask_source(text, lang);
    let mut out = Vec::new();
    static RUST: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    static PY: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    static JS_FN: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    static JS_METHOD: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    static GO: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    static GENERIC: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let mut collect = |re: &Regex, require_body: bool| {
        for caps in re.captures_iter(&masked) {
            let Some(full) = caps.get(0) else { continue };
            let Some(name) = caps.get(1).map(|m| m.as_str()) else { continue };
            let open = full.end().saturating_sub(1);
            push_signature_decl(&mut out, &masked, name, open, lang, require_body);
        }
    };
    match lang {
        "rust" => {
            let re = RUST.get_or_init(|| {
                Regex::new(r"(?m)^\s*(?:pub(?:\([^)]*\))?\s+)?(?:(?:const|async|unsafe|extern)\s+)*fn\s+([\p{Alphabetic}_][\p{Alphabetic}\p{Nd}_]*)\s*(?:<[^>{}]*>)?\s*\(").unwrap()
            });
            collect(re, false);
        }
        "python" => {
            let re = PY.get_or_init(|| {
                Regex::new(r"(?m)^\s*(?:async\s+)?def\s+([\p{Alphabetic}_][\p{Alphabetic}\p{Nd}_]*)\s*\(").unwrap()
            });
            collect(re, false);
        }
        "javascript" | "typescript" | "tsx" | "jsx" | "vue" | "svelte" => {
            let re = JS_FN.get_or_init(|| {
                Regex::new(r"(?m)^\s*(?:export\s+)?(?:default\s+)?(?:async\s+)?function\*?\s+([\p{Alphabetic}_$][\p{Alphabetic}\p{Nd}_$]*)\s*\(").unwrap()
            });
            collect(re, false);
            let re_m = JS_METHOD.get_or_init(|| {
                Regex::new(r"(?m)^\s*(?:(?:public|private|protected|static|async|readonly|override|abstract|get|set)\s+)*([\p{Alphabetic}_$][\p{Alphabetic}\p{Nd}_$]*)\s*\(").unwrap()
            });
            for caps in re_m.captures_iter(&masked) {
                let Some(full) = caps.get(0) else { continue };
                let Some(name) = caps.get(1).map(|m| m.as_str()) else { continue };
                if matches!(
                    name,
                    "if" | "for" | "while" | "switch" | "catch" | "with" | "function" | "return"
                        | "do" | "try" | "else" | "finally" | "await" | "yield" | "super" | "new"
                        | "class" | "interface" | "type" | "enum"
                ) {
                    continue;
                }
                // Method declarations have a body brace (possibly after a return annotation);
                // plain calls are rejected by this check.
                let open = full.end().saturating_sub(1);
                let Some(close) = balanced_close_paren(&masked, open) else { continue };
                let line_end = masked[close + 1..]
                    .find('\n')
                    .map(|i| close + 1 + i)
                    .unwrap_or(masked.len());
                let tail = &masked[close + 1..line_end];
                if tail.find('{').is_none() {
                    continue;
                }
                push_signature_decl(&mut out, &masked, name, open, lang, true);
            }
        }
        "go" => {
            let re = GO.get_or_init(|| {
                Regex::new(r"(?m)^\s*func\s+(?:\([^)]*\)\s*)?([\p{Alphabetic}_][\p{Alphabetic}\p{Nd}_]*)\s*(?:\[[^\]]*\])?\s*\(").unwrap()
            });
            collect(re, false);
        }
        _ => {
            let re = GENERIC.get_or_init(|| {
                Regex::new(r"(?m)^\s*(?:(?:export|public|private|protected|static|async|pub)\s+)*(?:fn|fun|def|function|func|sub|proc)\s+([\p{Alphabetic}_][\p{Alphabetic}\p{Nd}_]*)\s*\(").unwrap()
            });
            collect(re, false);
        }
    }
    out
}

/// Finds the call whose argument list contains `caret` and resolves its signature and active
/// parameter (comma count at the innermost call depth). String/comment text is masked out.
pub fn signature_help_at(text: &str, rel: &str, caret: usize) -> Option<SignatureHelp> {
    let lang = language_for(rel)?;
    if lang == "markdown" {
        return None;
    }
    let mut end = caret.min(text.len());
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    if !text[..end].contains('(') {
        return None;
    }
    if is_in_masked_region(text, rel, caret) {
        return None;
    }
    let masked = mask_source(text, lang);
    let mut end = caret.min(masked.len());
    while end > 0 && !masked.is_char_boundary(end) {
        end -= 1;
    }
    let prefix = &masked[..end];
    let lower = prefix.len().saturating_sub(4096);
    let mut paren = 0i32;
    let mut bracket = 0i32;
    let mut brace = 0i32;
    let mut open = None;
    let mut commas = 0usize;
    for (idx, ch) in prefix.char_indices().rev() {
        if idx < lower && paren == 0 && bracket == 0 && brace == 0 {
            break;
        }
        match ch {
            ')' => paren += 1,
            '(' => {
                if paren == 0 && bracket == 0 && brace == 0 {
                    open = Some(idx);
                    break;
                }
                if paren > 0 {
                    paren -= 1;
                }
            }
            ']' => bracket += 1,
            '[' => {
                if bracket > 0 {
                    bracket -= 1;
                }
            }
            '}' => brace += 1,
            '{' => {
                if brace > 0 {
                    brace -= 1;
                } else if paren == 0 && bracket == 0 {
                    break;
                }
            }
            ',' if paren == 0 && bracket == 0 && brace == 0 => commas += 1,
            ';' if paren == 0 && bracket == 0 && brace == 0 => break,
            _ => {}
        }
    }
    let open = open?;
    let before = masked[..open].trim_end();
    let name_end = before.len();
    let mut name_start = name_end;
    for (idx, ch) in before.char_indices().rev() {
        if is_identifier_char(ch) || ch == '$' {
            name_start = idx;
        } else {
            break;
        }
    }
    if name_start == name_end {
        return None;
    }
    let name = &before[name_start..name_end];
    let sigs = document_signatures(text, lang);
    let sig = sigs.into_iter().find(|s| s.name == name)?;
    let active_param = if sig.params.is_empty() {
        0
    } else {
        commas.min(sig.params.len() - 1)
    };
    Some(SignatureHelp {
        name: sig.name,
        params: sig.params,
        return_type: sig.return_type,
        active_param,
    })
}

fn write_tab_to_disk(root: &Path, tab: &mut Tab) -> Result<String, String> {
    let abs = root.join(&tab.rel);
    match std::fs::write(&abs, tab.edit.text.as_bytes()) {
        Ok(()) => {
            tab.saved = tab.edit.text.clone();
            tab.mtime = std::fs::metadata(&abs).ok().and_then(|m| m.modified().ok());
            tab.disk_conflict = false;
            Ok(tab.rel.clone())
        }
        Err(e) => Err(format!("Save failed for {}: {e}", tab.rel)),
    }
}

#[allow(dead_code)]
pub fn markdown_line_anchors(text: &str) -> Vec<(usize, std::ops::Range<usize>, String)> {
    markdown_line_anchors_g(text, GroupId::Left)
}

pub fn markdown_line_anchors_g(
    text: &str,
    g: GroupId,
) -> Vec<(usize, std::ops::Range<usize>, String)> {
    const MAX_LINES: usize = 800;
    let prefix = match g {
        GroupId::Left => "mll",
        GroupId::Right => "mll1",
    };
    let mut out = Vec::new();
    let mut start = 0usize;
    for (line, part) in text.split('\n').enumerate() {
        if line >= MAX_LINES {
            break;
        }
        let content = part.strip_suffix('\r').unwrap_or(part);
        let end = start + content.len();
        if end > start {
            out.push((line, start..end, format!("{prefix}-{line}")));
        }
        start += part.len() + 1;
    }
    out
}

/// Computes lean fold ranges from indentation, brace closers and Markdown headings.
/// Header lines stay visible; bodies are hidden by `CodeEditor` when collapsed.
pub fn compute_folds(text: &str, kind: DocKind) -> Vec<FoldRange> {
    let lines: Vec<&str> = text.split('\n').collect();
    if lines.len() < 2 {
        return Vec::new();
    }
    let indent_of = |line: &str| -> usize {
        line.chars()
            .take_while(|c| *c == ' ' || *c == '\t')
            .map(|c| if c == '\t' { 4 } else { 1 })
            .sum()
    };
    let blank = |line: &str| line.trim().is_empty();
    let mut ranges: Vec<FoldRange> = Vec::new();

    // Indentation blocks (works across languages with conventional formatting).
    for i in 0..lines.len() {
        if blank(lines[i]) {
            continue;
        }
        let base = indent_of(lines[i]);
        let Some(mut j) = (i + 1..lines.len()).find(|&j| !blank(lines[j])) else { continue };
        if indent_of(lines[j]) <= base {
            continue;
        }
        let mut end = j;
        let mut closing: Option<usize> = None;
        while j < lines.len() {
            if blank(lines[j]) {
                j += 1;
                continue;
            }
            let ind = indent_of(lines[j]);
            if ind <= base {
                let t = lines[j].trim_start();
                if ind == base && (t.starts_with('}') || t.starts_with(']') || t.starts_with(')')) {
                    closing = Some(j);
                }
                break;
            }
            end = j;
            j += 1;
        }
        if let Some(c) = closing {
            if c > end {
                end = c;
            }
        }
        if end > i {
            ranges.push(FoldRange::expanded(i, end));
        }
    }

    // Markdown heading sections.
    if kind == DocKind::Markdown {
        let heading = |line: &str| -> Option<usize> {
            let t = line.trim_start();
            let hashes = t.chars().take_while(|c| *c == '#').count();
            if (1..=6).contains(&hashes)
                && t.chars().nth(hashes).is_some_and(|c| c == ' ' || c == '\t')
            {
                Some(hashes)
            } else {
                None
            }
        };
        for i in 0..lines.len() {
            let Some(level) = heading(lines[i]) else { continue };
            let mut end = None;
            for j in i + 1..lines.len() {
                if let Some(next_level) = heading(lines[j]) {
                    if next_level <= level {
                        end = Some(j.saturating_sub(1));
                        break;
                    }
                }
            }
            let end = end.unwrap_or(lines.len().saturating_sub(1));
            if end > i {
                ranges.push(FoldRange::expanded(i, end));
            }
        }
    }

    // Stable order and one widest range per header line (FoldMap ignores duplicates too).
    ranges.sort_by_key(|r| (r.start_line, std::cmp::Reverse(r.end_line)));
    ranges.dedup_by_key(|r| r.start_line);
    ranges
}

/// Builds the native folder/file dialog command per platform. The worker runs it and sends the
/// selected absolute path back; a cancelled dialog exits non-zero and is reported as cancelled.
fn native_picker_command(kind: NativePickerKind) -> (String, Vec<String>) {
    if cfg!(target_os = "macos") {
        let script = match kind {
            NativePickerKind::Folder => "POSIX path of (choose folder with prompt \"Open folder in Tinta\")",
            NativePickerKind::File => "POSIX path of (choose file with prompt \"Open file in Tinta\")",
        };
        ("osascript".to_string(), vec!["-e".to_string(), script.to_string()])
    } else if cfg!(target_os = "windows") {
        let dialog = match kind {
            NativePickerKind::Folder => "New-Object System.Windows.Forms.FolderBrowserDialog",
            NativePickerKind::File => "New-Object System.Windows.Forms.OpenFileDialog",
        };
        let select = match kind {
            NativePickerKind::Folder => "$d.SelectedPath",
            NativePickerKind::File => "$d.FileName",
        };
        let script = format!(
            "Add-Type -AssemblyName System.Windows.Forms; $d = {dialog}; if ($d.ShowDialog() -eq 'OK') {{ {select} }} else {{ exit 1 }}"
        );
        ("powershell".to_string(), vec!["-NoProfile".to_string(), "-Command".to_string(), script])
    } else {
        let (zenity, kdialog) = match kind {
            NativePickerKind::Folder => ("--file-selection --directory", "--getexistingdirectory"),
            NativePickerKind::File => ("--file-selection", "--getopenfilename"),
        };
        let script = format!(
            "if command -v zenity >/dev/null 2>&1; then exec zenity {zenity}; elif command -v kdialog >/dev/null 2>&1; then exec kdialog {kdialog}; else echo 'no folder picker available (install zenity or kdialog)' >&2; exit 2; fi"
        );
        ("sh".to_string(), vec!["-c".to_string(), script])
    }
}

fn run_native_picker(kind: NativePickerKind) -> Result<String, String> {
    let (program, args) = native_picker_command(kind);
    let out = Command::new(&program)
        .args(&args)
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("could not run {program}: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    } else {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        if stderr.is_empty() {
            Err(format!("picker exited with status {}", out.status))
        } else {
            Err(stderr)
        }
    }
}

/// External file-manager reveal command for a path. `is_dir` selects the platform behavior:
/// Finder reveals the item in its folder, Explorer selects it, and Linux opens the containing
/// folder (or the folder itself).
fn reveal_command(abs: &std::path::Path, is_dir: bool) -> (String, Vec<String>, String) {
    let shown = abs.display().to_string();
    if cfg!(target_os = "macos") {
        ("open".to_string(), vec!["-R".to_string(), shown.clone()], shown)
    } else if cfg!(target_os = "windows") {
        ("explorer".to_string(), vec![format!("/select,{shown}")], shown)
    } else {
        let target = if is_dir {
            abs.to_path_buf()
        } else {
            abs.parent().map(std::path::Path::to_path_buf).unwrap_or_else(|| abs.to_path_buf())
        };
        let target_shown = target.display().to_string();
        ("xdg-open".to_string(), vec![target_shown.clone()], target_shown)
    }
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

fn first_stderr_line(stderr: &[u8]) -> String {
    let err = String::from_utf8_lossy(stderr);
    let line = err
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("git command failed");
    line.strip_prefix("fatal: ")
        .or_else(|| line.strip_prefix("error: "))
        .unwrap_or(line)
        .to_string()
}

/// Runs a git command and returns stdout, or a human-readable first line of stderr.
fn git_run(root: &Path, args: &[&str]) -> Result<String, String> {
    match Command::new("git").arg("-C").arg(root).args(args).output() {
        Ok(out) if out.status.success() => Ok(String::from_utf8_lossy(&out.stdout).into_owned()),
        Ok(out) => Err(first_stderr_line(&out.stderr)),
        Err(e) => Err(format!("could not run git: {e}")),
    }
}

/// Runs `git apply --unidiff-zero --whitespace=nowarn <flags> -` with `patch` on stdin.
fn git_apply(root: &Path, flags: &[&str], patch: &str) -> Result<String, String> {
    let mut child = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["apply", "--unidiff-zero", "--whitespace=nowarn"])
        .args(flags)
        .arg("-")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("could not run git: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(patch.as_bytes())
            .map_err(|e| format!("could not write patch: {e}"))?;
    }
    let out = child.wait_with_output().map_err(|e| format!("git apply failed: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        Err(first_stderr_line(&out.stderr))
    }
}

/// Extracts the file header and only the picked hunk blocks from a `FileDiff` patch.
fn subset_patch(diff: &FileDiff, picked: &[usize]) -> Result<String, String> {
    if diff.binary || diff.old_path.is_none() || diff.new_path.is_none() {
        return Err(
            "Hunk actions need a modified text file; use the file action for added, deleted or binary files"
                .to_string(),
        );
    }
    if picked.is_empty() {
        return Err("No hunk selected".to_string());
    }
    let mut wanted = std::collections::BTreeSet::new();
    for &i in picked {
        if i >= diff.hunks.len() {
            return Err("That hunk is no longer available; refresh and try again".to_string());
        }
        wanted.insert(i);
    }
    let full = diff.patch();
    let mut header = String::new();
    let mut blocks: Vec<String> = Vec::new();
    let mut in_hunks = false;
    for line in full.split_inclusive('\n') {
        if line.starts_with("@@ ") {
            in_hunks = true;
            blocks.push(line.to_string());
        } else if in_hunks {
            if let Some(block) = blocks.last_mut() {
                block.push_str(line);
            }
        } else {
            header.push_str(line);
        }
    }
    let mut out = header;
    for i in wanted {
        if let Some(block) = blocks.get(i) {
            out.push_str(block);
        }
    }
    Ok(out)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LineApply {
    Stage,
    Unstage,
    Discard,
}

fn split_segments(text: &str) -> Vec<&str> {
    if text.is_empty() {
        Vec::new()
    } else {
        text.split_inclusive('\n').collect()
    }
}

/// Validates picked changed lines and expands a paired removed/added line so staging one side of
/// a modified line replaces the line instead of leaving a duplicate.
fn expand_line_picks(diff: &FileDiff, picked: &[HunkLineRef]) -> Result<Vec<HunkLineRef>, String> {
    if picked.is_empty() {
        return Err("No changed lines selected".to_string());
    }
    let mut set = std::collections::BTreeSet::new();
    for p in picked {
        let hunk = diff
            .hunks
            .get(p.hunk)
            .ok_or_else(|| "That hunk is no longer available; refresh and try again".to_string())?;
        let line = hunk
            .lines
            .get(p.line)
            .ok_or_else(|| "That line is no longer available; refresh and try again".to_string())?;
        if line.kind == LineKind::Context {
            return Err("Selected line is unchanged; select an added or removed line".to_string());
        }
        set.insert((p.hunk, p.line));
        if let Some(pair) = line.pair {
            if let Some(paired) = hunk.lines.get(pair) {
                if paired.kind != LineKind::Context {
                    set.insert((p.hunk, pair));
                }
            }
        }
    }
    Ok(set.into_iter().map(|(hunk, line)| HunkLineRef { hunk, line }).collect())
}

/// Rebuilds the file from the old text while keeping only the changes accepted by
/// `include_change(hunk_index, line_index)`. Segments keep their original CR/LF endings.
fn build_line_target(
    diff: &FileDiff,
    old_text: &str,
    new_text: &str,
    include_change: impl Fn(usize, usize) -> bool,
) -> String {
    let old_lines = split_segments(old_text);
    let new_lines = split_segments(new_text);
    let mut out = String::with_capacity(old_text.len().max(new_text.len()));
    let mut old_pos = 0usize;
    for (hi, hunk) in diff.hunks.iter().enumerate() {
        let first_old = hunk
            .lines
            .iter()
            .find_map(|l| l.old)
            .unwrap_or_else(|| hunk.old_start.saturating_add(1));
        let before = first_old.saturating_sub(1) as usize;
        while old_pos < before.min(old_lines.len()) {
            out.push_str(old_lines[old_pos]);
            old_pos += 1;
        }
        for (li, line) in hunk.lines.iter().enumerate() {
            let keep = include_change(hi, li);
            match line.kind {
                LineKind::Context => {
                    if let Some(n) = line.old {
                        let idx = n.saturating_sub(1) as usize;
                        if let Some(seg) = old_lines.get(idx) {
                            out.push_str(seg);
                            old_pos = old_pos.max(idx + 1);
                        }
                    }
                }
                LineKind::Removed => {
                    if !keep {
                        if let Some(n) = line.old {
                            if let Some(seg) = old_lines.get(n.saturating_sub(1) as usize) {
                                out.push_str(seg);
                            }
                        }
                    }
                    if let Some(n) = line.old {
                        old_pos = old_pos.max(n as usize);
                    }
                }
                LineKind::Added => {
                    if keep {
                        if let Some(n) = line.new {
                            if let Some(seg) = new_lines.get(n.saturating_sub(1) as usize) {
                                out.push_str(seg);
                            }
                        }
                    }
                }
            }
        }
    }
    while old_pos < old_lines.len() {
        out.push_str(old_lines[old_pos]);
        old_pos += 1;
    }
    out
}

/// Writes a unified patch from a generated `FileDiff` while restoring raw line endings from the
/// source texts (Rune's `FileDiff::patch()` strips `\r`, which breaks CRLF repositories).
fn raw_patch_from_diff(diff: &FileDiff, old_text: &str, new_text: &str) -> Result<String, String> {
    if diff.hunks.is_empty() {
        return Err("No changed lines selected".to_string());
    }
    let full = diff.patch();
    let mut header_end = full.len();
    let mut offset = 0usize;
    for line in full.split_inclusive('\n') {
        if line.starts_with("@@ ") {
            header_end = offset;
            break;
        }
        offset += line.len();
    }
    let mut out = full[..header_end].to_string();
    let old_segs = split_segments(old_text);
    let new_segs = split_segments(new_text);
    let line_body = |segs: &[&str], n: Option<u32>, fallback: &str| -> String {
        let raw = n
            .and_then(|n| segs.get(n.saturating_sub(1) as usize).copied())
            .unwrap_or(fallback);
        raw.strip_suffix('\n').unwrap_or(raw).to_string()
    };
    for hunk in &diff.hunks {
        out.push_str(&hunk.header());
        out.push('\n');
        for line in &hunk.lines {
            let (prefix, body) = match line.kind {
                LineKind::Context => (' ', line_body(&old_segs, line.old, &line.text)),
                LineKind::Removed => ('-', line_body(&old_segs, line.old, &line.text)),
                LineKind::Added => ('+', line_body(&new_segs, line.new, &line.text)),
            };
            out.push(prefix);
            out.push_str(&body);
            out.push('\n');
            if line.no_newline {
                out.push_str("\\ No newline at end of file\n");
            }
        }
    }
    Ok(out)
}

/// Builds a forward patch for exactly the picked changed lines. Staging applies old→target to
/// the index; unstaging/discarding applies current→target forward as well (a reverse patch of
/// only the selected lines would conflict with unselected edits in the same hunk).
fn selected_lines_patch(
    diff: &FileDiff,
    rel: &str,
    picked: &[HunkLineRef],
    apply: LineApply,
) -> Result<String, String> {
    if diff.binary || diff.old_path.is_none() || diff.new_path.is_none() {
        return Err(
            "Line actions need a modified text file; use the file action for added, deleted or binary files"
                .to_string(),
        );
    }
    let picks = expand_line_picks(diff, picked)?;
    let picked_set: std::collections::BTreeSet<(usize, usize)> =
        picks.iter().map(|p| (p.hunk, p.line)).collect();
    let old_text = diff
        .text(Side::Old)
        .ok_or_else(|| format!("No source text for {rel}; refresh and try again"))?;
    let new_text = diff
        .text(Side::New)
        .ok_or_else(|| format!("No source text for {rel}; refresh and try again"))?;
    let (base, target) = match apply {
        LineApply::Stage => {
            let target = build_line_target(diff, old_text, new_text, |h, l| picked_set.contains(&(h, l)));
            if target == old_text {
                return Err("No changed lines selected".to_string());
            }
            (old_text.to_string(), target)
        }
        LineApply::Unstage | LineApply::Discard => {
            let target = build_line_target(diff, old_text, new_text, |h, l| !picked_set.contains(&(h, l)));
            if target == new_text {
                return Err("No changed lines selected".to_string());
            }
            (new_text.to_string(), target)
        }
    };
    let generated = FileDiff::between(Some(rel.to_string()), Some(rel.to_string()), &base, &target);
    if generated.hunks.is_empty() {
        return Err("No effective line change (the file may have changed on disk)".to_string());
    }
    raw_patch_from_diff(&generated, &base, &target)
}

fn run_discard_lines(root: &Path, rel: &str, lines: &[HunkLineRef]) -> Result<String, String> {
    let set = working_tree_changes(root);
    let diff = set
        .unstaged_diffs
        .iter()
        .find(|d| d.path() == rel)
        .cloned()
        .ok_or_else(|| format!("No unstaged text diff for {rel}"))?;
    let patch = selected_lines_patch(&diff, rel, lines, LineApply::Discard)?;
    git_apply(root, &[], &patch)
        .map_err(|e| format!("Could not discard lines in {rel}: {e}"))?;
    Ok(format!("Discarded lines in {rel}"))
}

#[derive(Clone, Debug)]
enum ConflictMarker {
    Start(usize, String),
    Base(usize, String),
    Separator(usize),
    End(usize, String),
}

fn conflict_marker(line: &str) -> Option<ConflictMarker> {
    let bytes = line.as_bytes();
    let first = *bytes.first()?;
    if !matches!(first, b'<' | b'|' | b'=' | b'>') {
        return None;
    }
    let count = bytes.iter().take_while(|b| **b == first).count();
    if count < 7 {
        return None;
    }
    let rest = &line[count..];
    if !(rest.is_empty() || rest.starts_with(' ') || rest.starts_with('\t')) {
        return None;
    }
    let label = rest.trim().to_string();
    match first {
        b'<' => Some(ConflictMarker::Start(count, label)),
        b'|' => Some(ConflictMarker::Base(count, label)),
        b'=' if label.is_empty() => Some(ConflictMarker::Separator(count)),
        b'>' => Some(ConflictMarker::End(count, label)),
        _ => None,
    }
}

#[derive(Clone, Debug)]
struct ConflictSpan {
    start: usize,
    end: usize,
    block: ConflictBlock,
}

fn conflict_spans(text: &str) -> Result<Vec<ConflictSpan>, String> {
    let mut spans = Vec::new();
    let mut offset = 0usize;
    let mut line_no = 0usize;
    let mut state = 0u8; // 0 outside, 1 ours, 2 base (diff3), 3 theirs
    let mut start = 0usize;
    let mut ours = String::new();
    let mut base: Option<String> = None;
    let mut theirs = String::new();
    let mut ours_label = String::new();
    let mut base_label: Option<String> = None;
    let mut marker_len = 0usize;
    for raw in text.split_inclusive('\n') {
        line_no += 1;
        let line_offset = offset;
        offset += raw.len();
        let no_nl = raw.strip_suffix('\n').unwrap_or(raw);
        let marker_line = no_nl.strip_suffix('\r').unwrap_or(no_nl);
        if let Some(marker) = conflict_marker(marker_line) {
            match state {
                0 => match marker {
                    ConflictMarker::Start(len, label) => {
                        state = 1;
                        start = line_offset;
                        marker_len = len;
                        ours.clear();
                        base = None;
                        theirs.clear();
                        ours_label = label;
                        base_label = None;
                    }
                    _ => return Err(format!("Unexpected conflict marker at line {line_no}")),
                },
                1 => match marker {
                    ConflictMarker::Start(_, _) => {
                        return Err(format!("Nested conflict marker at line {line_no}"))
                    }
                    ConflictMarker::Base(len, label) => {
                        if len != marker_len {
                            return Err(format!(
                                "Conflict marker length mismatch at line {line_no}"
                            ));
                        }
                        state = 2;
                        base = Some(String::new());
                        base_label = Some(label);
                    }
                    ConflictMarker::Separator(len) => {
                        if len != marker_len {
                            return Err(format!(
                                "Conflict marker length mismatch at line {line_no}"
                            ));
                        }
                        state = 3;
                    }
                    ConflictMarker::End(_, _) => {
                        return Err(format!(
                            "Conflict block is missing ======= separator before line {line_no}"
                        ))
                    }
                },
                2 => match marker {
                    ConflictMarker::Separator(len) => {
                        if len != marker_len {
                            return Err(format!(
                                "Conflict marker length mismatch at line {line_no}"
                            ));
                        }
                        state = 3;
                    }
                    ConflictMarker::Start(_, _) => {
                        return Err(format!("Nested conflict marker at line {line_no}"))
                    }
                    _ => {
                        return Err(format!(
                            "Unexpected marker inside diff3 base section at line {line_no}"
                        ))
                    }
                },
                _ => match marker {
                    ConflictMarker::End(len, label) => {
                        if len != marker_len {
                            return Err(format!(
                                "Conflict marker length mismatch at line {line_no}"
                            ));
                        }
                        spans.push(ConflictSpan {
                            start,
                            end: line_offset + raw.len(),
                            block: ConflictBlock {
                                ours_label: std::mem::take(&mut ours_label),
                                base_label: base_label.take(),
                                theirs_label: label,
                                ours: std::mem::take(&mut ours),
                                base: base.take(),
                                theirs: std::mem::take(&mut theirs),
                            },
                        });
                        state = 0;
                    }
                    ConflictMarker::Start(_, _) => {
                        return Err(format!("Nested conflict marker at line {line_no}"))
                    }
                    _ => {
                        return Err(format!(
                            "Unexpected conflict marker inside an open block at line {line_no}"
                        ))
                    }
                },
            }
        } else {
            match state {
                1 => ours.push_str(raw),
                2 => {
                    if let Some(b) = base.as_mut() {
                        b.push_str(raw);
                    }
                }
                3 => theirs.push_str(raw),
                _ => {}
            }
        }
    }
    if state != 0 {
        return Err("Unclosed conflict marker at end of file".to_string());
    }
    Ok(spans)
}

/// Parses standard Git conflict markers (`<<<<<<<`, optional diff3 `|||||||`, `=======`,
/// `>>>>>>>`) into blocks. Returns an error for malformed/nested/unclosed markers.
pub fn parse_conflict_blocks(text: &str) -> Result<Vec<ConflictBlock>, String> {
    Ok(conflict_spans(text)?.into_iter().map(|s| s.block).collect())
}

fn resolve_conflict_spans(text: &str, spans: &[ConflictSpan], choice: ConflictChoice) -> String {
    let mut out = String::with_capacity(text.len());
    let mut last = 0usize;
    for span in spans {
        out.push_str(&text[last..span.start]);
        match choice {
            ConflictChoice::Ours => out.push_str(&span.block.ours),
            ConflictChoice::Theirs => out.push_str(&span.block.theirs),
            ConflictChoice::Both => {
                out.push_str(&span.block.ours);
                out.push_str(&span.block.theirs);
            }
        }
        last = span.end;
    }
    out.push_str(&text[last..]);
    out
}

/// Resolves every conflict marker block in `text` with `choice`, preserving surrounding text and
/// non-conflict line endings. Returns `(resolved_text, block_count)`.
#[allow(dead_code)] // public helper used by tests and available to callers
pub fn resolve_conflict_text(text: &str, choice: ConflictChoice) -> Result<(String, usize), String> {
    let spans = conflict_spans(text)?;
    if spans.is_empty() {
        return Err("No conflict markers found".to_string());
    }
    let resolved = resolve_conflict_spans(text, &spans, choice);
    Ok((resolved, spans.len()))
}

fn unmerged_stages(root: &Path, rel: &str) -> Result<(bool, bool), String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["ls-files", "-u", "--", rel])
        .output()
        .map_err(|e| format!("could not run git: {e}"))?;
    if !out.status.success() {
        return Err(first_stderr_line(&out.stderr));
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut any = false;
    let mut ours = false;
    let mut theirs = false;
    for line in text.lines() {
        let Some((meta, _)) = line.split_once('\t') else { continue };
        let mut parts = meta.split_whitespace();
        let _mode = parts.next();
        let _hash = parts.next();
        match parts.next() {
            Some("2") => {
                any = true;
                ours = true;
            }
            Some("3") => {
                any = true;
                theirs = true;
            }
            Some(_) => any = true,
            None => {}
        }
    }
    if !any {
        return Err(format!("No unresolved conflict for {rel}"));
    }
    Ok((ours, theirs))
}

fn run_resolve_conflict(root: &Path, rel: &str, choice: ConflictChoice) -> Result<String, String> {
    let (has_ours, has_theirs) = unmerged_stages(root, rel)?;
    let abs = root.join(rel);
    let original = std::fs::read(&abs).ok();
    if let Some(bytes) = &original {
        if let Ok(text) = std::str::from_utf8(bytes) {
            let spans = conflict_spans(text)
                .map_err(|e| format!("Could not parse conflict markers in {rel}: {e}"))?;
            if !spans.is_empty() {
                let resolved = resolve_conflict_spans(text, &spans, choice);
                std::fs::write(&abs, resolved.as_bytes())
                    .map_err(|e| format!("Could not write resolved {rel}: {e}"))?;
                if let Err(e) = git_run(root, &["add", "--", rel]) {
                    let restored = std::fs::write(&abs, bytes).is_ok();
                    return Err(if restored {
                        format!("Could not stage resolved {rel}: {e}")
                    } else {
                        format!("Could not stage resolved {rel}: {e} (resolved content left in file)")
                    });
                }
                let count = spans.len();
                return Ok(format!(
                    "Resolved {rel} ({}, {count} block{})",
                    choice.label(),
                    if count == 1 { "" } else { "s" }
                ));
            }
        }
    }
    match choice {
        ConflictChoice::Ours | ConflictChoice::Theirs => {
            let take_ours = matches!(choice, ConflictChoice::Ours);
            let exists = if take_ours { has_ours } else { has_theirs };
            let side = if take_ours { "our" } else { "their" };
            if exists {
                let flag = if take_ours { "--ours" } else { "--theirs" };
                git_run(root, &["checkout", flag, "--", rel])
                    .map_err(|e| format!("Could not take {side} version of {rel}: {e}"))?;
                git_run(root, &["add", "--", rel])
                    .map_err(|e| format!("Could not stage resolved {rel}: {e}"))?;
            } else {
                git_run(root, &["rm", "-f", "-q", "--", rel])
                    .map_err(|e| format!("Could not delete {rel} for {side} resolution: {e}"))?;
            }
            Ok(format!("Resolved {rel} ({})", choice.label()))
        }
        ConflictChoice::Both => {
            if has_ours && has_theirs {
                Err(format!(
                    "No conflict markers found in {rel}; resolve manually or choose Ours/Theirs"
                ))
            } else if has_ours || has_theirs {
                let flag = if has_ours { "--ours" } else { "--theirs" };
                git_run(root, &["checkout", flag, "--", rel])
                    .map_err(|e| format!("Could not take remaining version of {rel}: {e}"))?;
                git_run(root, &["add", "--", rel])
                    .map_err(|e| format!("Could not stage resolved {rel}: {e}"))?;
                Ok(format!("Resolved {rel} (kept the only remaining side)"))
            } else {
                git_run(root, &["rm", "-f", "-q", "--", rel])
                    .map_err(|e| format!("Could not delete {rel}: {e}"))?;
                Ok(format!("Resolved {rel} (both sides deleted)"))
            }
        }
    }
}

fn git_network(root: &Path, args: &[&str]) -> Result<String, String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .arg("-c")
        .arg("credential.interactive=false")
        .args(args)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_OBJECT_DIRECTORY")
        .env_remove("GIT_ALTERNATE_OBJECT_DIRECTORIES")
        .env_remove("GIT_PREFIX")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GCM_INTERACTIVE", "never")
        .env("GIT_SSH_COMMAND", "ssh -oBatchMode=yes")
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("could not run git: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        Err(first_stderr_line(&out.stderr))
    }
}

fn read_branch_at(root: &Path) -> String {
    // During a rebase HEAD is detached; Git records the branch being rebased in head-name.
    for state in ["rebase-merge/head-name", "rebase-apply/head-name"] {
        if let Some(out) = git(root, &["rev-parse", "--git-path", state]) {
            let raw = out.trim();
            if !raw.is_empty() {
                let path = PathBuf::from(raw);
                let abs = if path.is_absolute() { path } else { root.join(path) };
                if let Ok(head_name) = std::fs::read_to_string(abs) {
                    let name = head_name.trim().trim_start_matches("refs/heads/");
                    if !name.is_empty() {
                        return name.to_string();
                    }
                }
            }
        }
    }
    git(root, &["rev-parse", "--abbrev-ref", "HEAD"])
        .map(|s| s.trim().trim_end_matches('\n').to_string())
        .unwrap_or_default()
}

fn list_branches_at(root: &Path) -> Vec<BranchInfo> {
    let mut out = Vec::new();
    let current_branch = read_branch_at(root);
    let locals = git(root, &["branch", "--sort=-committerdate", "--format=%(HEAD)\t%(refname:short)"])
        .unwrap_or_default();
    for line in locals.lines() {
        let Some((head, name)) = line.split_once('\t') else { continue };
        let name = name.trim();
        if !name.is_empty() && !name.starts_with('(') {
            let current = head.trim() == "*" || name == current_branch;
            out.push(BranchInfo { name: name.to_string(), current, remote: false });
        }
    }
    let remotes = git(
        root,
        &["for-each-ref", "--sort=-committerdate", "--format=%(refname)%00%(symref)", "refs/remotes"],
    )
    .unwrap_or_default();
    for line in remotes.lines() {
        let (full, symref) = line.split_once('\0').unwrap_or((line, ""));
        if !symref.trim().is_empty() {
            continue; // skip symbolic refs such as origin/HEAD
        }
        let Some(name) = full.trim().strip_prefix("refs/remotes/") else { continue };
        if name.is_empty() {
            continue;
        }
        out.push(BranchInfo { name: name.to_string(), current: false, remote: true });
    }
    out
}

/// Splits `origin/feature/x` into `(remote, local branch)` using configured remote names
/// (longest-prefix match), so remotes containing `/` still map to the right local branch.
fn split_remote_ref(root: &Path, remote_ref: &str) -> (String, String) {
    let remotes = git(root, &["remote"]).unwrap_or_default();
    let mut best: Option<&str> = None;
    for line in remotes.lines() {
        let name = line.trim();
        if name.is_empty() {
            continue;
        }
        if remote_ref
            .strip_prefix(name)
            .is_some_and(|rest| rest.starts_with('/') && rest.len() > 1)
            && best.is_none_or(|b| name.len() > b.len())
        {
            best = Some(name);
        }
    }
    if let Some(remote) = best {
        (remote.to_string(), remote_ref[remote.len() + 1..].to_string())
    } else if let Some((remote, branch)) = remote_ref.split_once('/') {
        (remote.to_string(), branch.to_string())
    } else {
        (String::new(), remote_ref.to_string())
    }
}

fn branch_is_merged_into_head(root: &Path, name: &str) -> bool {
    git(root, &["merge-base", "--is-ancestor", name, "HEAD"]).is_some()
}

fn is_local_branch(root: &Path, name: &str) -> bool {
    git(root, &["show-ref", "--verify", "--quiet", &format!("refs/heads/{name}")]).is_some()
}

fn is_remote_ref(root: &Path, name: &str) -> bool {
    git(root, &["show-ref", "--verify", "--quiet", &format!("refs/remotes/{name}")]).is_some()
}

/// First-parent patch for a commit (normal unified diff even for merges; root commits use
/// `show --root` so added files are included).
fn commit_patch(root: &Path, hash: &str) -> Result<String, String> {
    let parent = git(root, &["rev-parse", "--verify", "-q", &format!("{hash}^1")])
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    match parent {
        Some(parent) => git_run(
            root,
            &["diff", "--no-color", "--no-ext-diff", "--find-renames", &parent, hash, "--"],
        ),
        None => git_run(
            root,
            &["show", "--format=", "--no-color", "--no-ext-diff", "--root", "--patch", "--find-renames", hash, "--"],
        ),
    }
}

/// Loads one page of commits (newest first). Requests `limit + 1` rows to report whether older
/// commits remain without a separate count query.
fn git_log_page(root: &Path, skip: usize, limit: usize) -> Result<HistoryPage, String> {
    const FORMAT: &str = "%H%x00%h%x00%P%x00%an%x00%ad%x00%D%x00%s";
    if git(root, &["rev-parse", "--verify", "--quiet", "HEAD"]).is_none() {
        // Unborn/uninitialized HEAD is an empty repository, not a failure.
        return Ok(HistoryPage {
            commits: Vec::new(),
            has_more: false,
        });
    }
    let fetch = limit.saturating_add(1).to_string();
    let skip_arg = format!("--skip={skip}");
    let format_arg = format!("--pretty=format:{FORMAT}");
    let out = git_run(
        root,
        &[
            "log",
            "-z",
            "--no-color",
            "--no-show-signature",
            "--decorate=short",
            "--date-order",
            "-n",
            &fetch,
            &skip_arg,
            "--date=short",
            &format_arg,
            "HEAD",
            "--",
        ],
    )?;
    let mut fields: Vec<String> = out
        .split('\0')
        .map(str::to_string)
        .collect();
    if fields.last().is_some_and(|f| f.is_empty()) {
        fields.pop();
    }
    let mut commits: Vec<CommitInfo> = fields
        .chunks_exact(7)
        .filter_map(|c| {
            let hash = c[0].trim().to_string();
            if hash.is_empty() {
                return None;
            }
            Some(CommitInfo {
                hash,
                short: c[1].trim().to_string(),
                author: c[3].trim().to_string(),
                date: c[4].trim().to_string(),
                refs: c[5].trim().to_string(),
                subject: c[6].trim().to_string(),
                parents: c[2].split_whitespace().map(str::to_string).collect(),
            })
        })
        .collect();
    let has_more = commits.len() > limit;
    commits.truncate(limit);
    Ok(HistoryPage { commits, has_more })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GitGraphRow {
    pub graph: String,
    pub lanes: usize,
}

/// Computes a compact commit-graph rail for newest-first history records. Each row carries a
/// monospace glyph string (`●` commit node, `│` lane, `─` connection, corners for forks/merges).
pub fn commit_graph_rows(commits: &[CommitInfo]) -> Vec<GitGraphRow> {
    let mut lanes: Vec<Option<String>> = Vec::new();
    let mut rows = Vec::with_capacity(commits.len());
    for commit in commits {
        let node_lane = if let Some(i) = lanes.iter().position(|l| l.as_deref() == Some(commit.hash.as_str())) {
            i
        } else if let Some(i) = lanes.iter().position(|l| l.is_none()) {
            lanes[i] = Some(commit.hash.clone());
            i
        } else {
            lanes.push(Some(commit.hash.clone()));
            lanes.len() - 1
        };
        let before = lanes.clone();
        lanes[node_lane] = None;
        let mut target_lanes: Vec<usize> = Vec::new();
        for parent in &commit.parents {
            let target = if let Some(i) = lanes.iter().position(|l| l.as_deref() == Some(parent.as_str())) {
                i
            } else if target_lanes.is_empty() && lanes[node_lane].is_none() {
                lanes[node_lane] = Some(parent.clone());
                node_lane
            } else if let Some(i) = lanes.iter().position(|l| l.is_none()) {
                lanes[i] = Some(parent.clone());
                i
            } else {
                lanes.push(Some(parent.clone()));
                lanes.len() - 1
            };
            if !target_lanes.contains(&target) {
                target_lanes.push(target);
            }
        }
        let after = lanes.clone();
        let lane_count = before.len().max(after.len()).max(1);
        let mut cells = vec![' '; lane_count * 2 - 1];
        for j in 0..lane_count {
            let active_before = before.get(j).is_some_and(|l| l.is_some());
            let active_after = after.get(j).is_some_and(|l| l.is_some());
            if j != node_lane && (active_before || active_after) {
                cells[j * 2] = '│';
            }
        }
        cells[node_lane * 2] = '●';
        for &t in &target_lanes {
            if t == node_lane {
                continue;
            }
            let (lo, hi) = if t > node_lane { (node_lane, t) } else { (t, node_lane) };
            for cell in cells.iter_mut().take(hi * 2).skip(lo * 2 + 1) {
                if *cell == ' ' {
                    *cell = '─';
                } else if *cell == '│' {
                    *cell = '┼';
                }
            }
            cells[t * 2] = if t > node_lane { '┐' } else { '┌' };
        }
        let graph: String = cells.into_iter().collect::<String>().trim_end().to_string();
        rows.push(GitGraphRow { graph, lanes: lane_count });
        while lanes.last().is_some_and(|l| l.is_none()) {
            lanes.pop();
        }
    }
    rows
}

/// Parses `git blame --line-porcelain` into ordered line attribution records.
pub fn parse_blame_porcelain(output: &str) -> Vec<BlameLine> {
    let mut out = Vec::new();
    let mut hash = String::new();
    let mut final_line = 0usize;
    let mut author = String::new();
    let mut author_time: i64 = 0;
    let mut summary = String::new();
    let mut have_header = false;
    for raw in output.split_inclusive('\n') {
        let line = raw.strip_suffix('\n').unwrap_or(raw);
        let line = line.strip_suffix('\r').unwrap_or(line);
        if let Some(code) = line.strip_prefix('\t') {
            if have_header && final_line > 0 && !hash.is_empty() {
                let short = if hash.bytes().all(|b| b == b'0') {
                    "working".to_string()
                } else {
                    hash.chars().take(7).collect()
                };
                out.push(BlameLine {
                    line: final_line,
                    hash: hash.clone(),
                    short,
                    author: author.clone(),
                    date: format_unix_date(author_time),
                    summary: summary.clone(),
                    code: code.to_string(),
                });
            }
            have_header = false;
            hash.clear();
            final_line = 0;
            author.clear();
            author_time = 0;
            summary.clear();
            continue;
        }
        if let Some((first, rest)) = line.split_once(' ') {
            if matches!(first.len(), 40 | 64) && first.bytes().all(|b| b.is_ascii_hexdigit()) {
                let mut parts = rest.split_whitespace();
                let _orig = parts.next();
                final_line = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
                hash = first.to_string();
                have_header = true;
                continue;
            }
            match first {
                "author" => author = rest.to_string(),
                "author-time" => author_time = rest.trim().parse().unwrap_or(0),
                "summary" => summary = rest.to_string(),
                _ => {}
            }
        }
    }
    out
}

fn format_unix_date(secs: i64) -> String {
    if secs <= 0 {
        return String::new();
    }
    let days = secs.div_euclid(86_400);
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let mut y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    y += if m <= 2 { 1 } else { 0 };
    format!("{y:04}-{m:02}-{d:02}")
}

fn capture_git_snapshot(root: &Path, include_history: bool) -> GitSnapshot {
    let is_git = git(root, &["rev-parse", "--git-dir"]).is_some();
    if !is_git {
        return GitSnapshot {
            is_git: false,
            git_sig: String::new(),
            branch: String::new(),
            branches: Vec::new(),
            staged: Vec::new(),
            unstaged: Vec::new(),
            conflicts: Vec::new(),
            diff_all: Vec::new(),
            diff_staged: Vec::new(),
            diff_unstaged: Vec::new(),
            history: include_history.then(Vec::new),
            history_has_more: false,
            files: Vec::new(),
            folders: Vec::new(),
            merge_in_progress: false,
            git_operation: GitOperation::None,
            rebase_todo: None,
        };
    }
    let set = working_tree_changes(root);
    let git_operation = detect_git_operation(root);
    let (history, history_has_more) = if include_history {
        match git_log_page(root, 0, HISTORY_PAGE_SIZE) {
            Ok(page) => (Some(page.commits), page.has_more),
            Err(_) => (Some(Vec::new()), false),
        }
    } else {
        (None, false)
    };
    GitSnapshot {
        is_git: true,
        git_sig: status_sig(root),
        branch: read_branch_at(root),
        branches: list_branches_at(root),
        staged: set.staged,
        unstaged: set.unstaged,
        conflicts: set.conflicts,
        diff_all: set.all_diffs,
        diff_staged: set.staged_diffs,
        diff_unstaged: set.unstaged_diffs,
        history,
        history_has_more,
        files: list_files(root),
        folders: list_folders(root),
        merge_in_progress: git_operation == GitOperation::Merge,
        git_operation,
        rebase_todo: rebase_todo_rel_at(root),
    }
}

/// Background poll probe: returns a snapshot only when repository membership or the lightweight
/// status/branch/operation signature differs from what the UI already shows.
fn run_git_poll(root: &Path, expected: &GitPollExpected) -> Option<GitSnapshot> {
    let is_git = git(root, &["rev-parse", "--git-dir"]).is_some();
    if !is_git {
        if !expected.is_git {
            return None;
        }
        return Some(GitSnapshot {
            is_git: false,
            git_sig: String::new(),
            branch: String::new(),
            branches: Vec::new(),
            staged: Vec::new(),
            unstaged: Vec::new(),
            conflicts: Vec::new(),
            diff_all: Vec::new(),
            diff_staged: Vec::new(),
            diff_unstaged: Vec::new(),
            history: None,
            history_has_more: false,
            files: Vec::new(),
            folders: Vec::new(),
            merge_in_progress: false,
            git_operation: GitOperation::None,
            rebase_todo: None,
        });
    }
    let sig = status_sig(root);
    let branch = read_branch_at(root);
    let operation = detect_git_operation(root);
    let todo = rebase_todo_rel_at(root);
    if expected.is_git
        && sig == expected.sig
        && branch == expected.branch
        && operation == expected.operation
        && todo == expected.todo
    {
        return None;
    }
    let set = working_tree_changes(root);
    Some(GitSnapshot {
        is_git: true,
        git_sig: sig,
        branch,
        branches: list_branches_at(root),
        staged: set.staged,
        unstaged: set.unstaged,
        conflicts: set.conflicts,
        diff_all: set.all_diffs,
        diff_staged: set.staged_diffs,
        diff_unstaged: set.unstaged_diffs,
        history: None,
        history_has_more: false,
        files: Vec::new(),
        folders: Vec::new(),
        merge_in_progress: operation == GitOperation::Merge,
        git_operation: operation,
        rebase_todo: todo,
    })
}

fn run_discard_hunk(root: &Path, rel: &str, hunks: &[usize]) -> Result<String, String> {
    let set = working_tree_changes(root);
    let diff = set
        .unstaged_diffs
        .iter()
        .find(|d| d.path() == rel)
        .cloned()
        .ok_or_else(|| format!("No unstaged text diff for {rel}"))?;
    let patch = subset_patch(&diff, hunks)?;
    git_apply(root, &["--reverse"], &patch)
        .map_err(|e| format!("Could not discard hunk in {rel}: {e}"))?;
    Ok(format!("Discarded hunk in {rel}"))
}

fn run_discard(root: &Path, request: &DiscardRequest) -> Result<String, String> {
    match request {
        DiscardRequest::UnstagedFile { rel } => {
            if git(root, &["ls-files", "-u", "--", rel]).is_some_and(|s| !s.trim().is_empty()) {
                return Err(format!("Resolve conflict in {rel} with Ours/Theirs/Both first"));
            }
            git_run(root, &["restore", "--worktree", "--", rel])
                .or_else(|_| git_run(root, &["checkout", "--", rel]))?;
            Ok(format!("Discarded changes in {rel}"))
        }
        DiscardRequest::UntrackedFile { rel } => {
            let abs = root.join(rel);
            if abs.is_dir() {
                std::fs::remove_dir_all(&abs).map_err(|e| format!("Could not delete {rel}: {e}"))?;
            } else {
                std::fs::remove_file(&abs).map_err(|e| format!("Could not delete {rel}: {e}"))?;
            }
            Ok(format!("Deleted untracked {rel}"))
        }
        DiscardRequest::StagedFile { rel } => {
            if git(root, &["ls-files", "-u", "--", rel]).is_some_and(|s| !s.trim().is_empty()) {
                return Err(format!("Resolve conflict in {rel} with Ours/Theirs/Both first"));
            }
            let status = status_sig(root);
            let entries = parse_status(&status);
            let entry = entries
                .iter()
                .find(|e| &e.rel == rel && e.x != ' ' && e.x != '?' && e.x != '!')
                .ok_or_else(|| format!("{rel} is no longer staged"))?;
            let old_path = entry.orig.clone().unwrap_or_else(|| rel.clone());
            let in_head = git_bytes(root, &["show", &format!("HEAD:{old_path}")]).is_some();
            if in_head {
                let mut args: Vec<&str> =
                    vec!["restore", "--source=HEAD", "--staged", "--worktree", "--", rel.as_str()];
                if old_path != *rel {
                    args.push(old_path.as_str());
                }
                git_run(root, &args)?;
            } else {
                git_run(root, &["rm", "--cached", "-q", "--", rel])?;
                let abs = root.join(rel);
                if abs.exists() {
                    if abs.is_dir() {
                        let _ = std::fs::remove_dir_all(&abs);
                    } else {
                        let _ = std::fs::remove_file(&abs);
                    }
                }
            }
            Ok(format!("Discarded staged changes in {rel}"))
        }
        DiscardRequest::Hunk { rel, hunks } => run_discard_hunk(root, rel, hunks),
        DiscardRequest::Lines { rel, lines } => run_discard_lines(root, rel, lines),
        DiscardRequest::All => {
            match detect_git_operation(root) {
                GitOperation::Merge => {
                    let _ = git_run(root, &["merge", "--abort"]);
                }
                GitOperation::Rebase => {
                    let _ = git_run(root, &["rebase", "--abort"]);
                }
                GitOperation::CherryPick => {
                    let _ = git_run(root, &["cherry-pick", "--abort"]);
                }
                GitOperation::Revert => {
                    let _ = git_run(root, &["revert", "--abort"]);
                }
                GitOperation::None => {}
            }
            let entries = parse_status(&status_sig(root));
            let head = git(root, &["rev-parse", "--verify", "-q", "HEAD"]).is_some();
            if head {
                git_run(root, &["reset", "--hard", "-q", "HEAD"])?;
                let _ = git_run(root, &["clean", "-fd", "-q"]);
            } else {
                for e in &entries {
                    let abs = root.join(&e.rel);
                    if abs.is_dir() {
                        let _ = std::fs::remove_dir_all(&abs);
                    } else {
                        let _ = std::fs::remove_file(&abs);
                    }
                }
                let _ = git_run(root, &["rm", "-r", "--cached", "-q", "--", "."]);
            }
            Ok("Discarded all changes".to_string())
        }
    }
}

fn run_git_job(root: &Path, job: &GitJob) -> Result<String, String> {
    match job {
        GitJob::StageFile(rel) => {
            if unmerged_paths_count(root) > 0
                && git(root, &["ls-files", "-u", "--", rel]).is_some_and(|s| !s.trim().is_empty())
            {
                let abs = root.join(rel);
                match std::fs::read(&abs) {
                    Ok(bytes) => {
                        if let Ok(text) = std::str::from_utf8(&bytes) {
                            match parse_conflict_blocks(text) {
                                Ok(blocks) if !blocks.is_empty() => {
                                    return Err(format!("Resolve conflict markers in {rel} first"));
                                }
                                Ok(_) => {}
                                Err(e) => {
                                    return Err(format!(
                                        "Could not parse conflict markers in {rel}: {e}"
                                    ));
                                }
                            }
                        }
                        // Binary/non-UTF-8 content has no conflict markers to validate; the user's
                        // explicit Stage action accepts the current bytes.
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        // Deleted file is a valid modify/delete conflict resolution.
                    }
                    Err(e) => {
                        return Err(format!("Could not read {rel} to stage it: {e}"));
                    }
                }
            }
            git_run(root, &["add", "--", rel])
                .map(|_| format!("Staged {rel}"))
                .map_err(|e| format!("Could not stage {rel}: {e}"))
        }
        GitJob::UnstageFile(rel) => {
            let attempts: [&[&str]; 3] = [
                &["restore", "--staged", "--", rel],
                &["reset", "-q", "HEAD", "--", rel],
                &["rm", "--cached", "-q", "--", rel],
            ];
            let mut last_err = String::new();
            for args in attempts {
                match git_run(root, args) {
                    Ok(_) => return Ok(format!("Unstaged {rel}")),
                    Err(e) => last_err = e,
                }
            }
            Err(format!("Could not unstage {rel}: {last_err}"))
        }
        GitJob::StageAll => {
            let conflicts = unmerged_paths_count(root);
            if conflicts > 0 {
                return Err(format!(
                    "Resolve {conflicts} conflict{} before staging all",
                    if conflicts == 1 { "" } else { "s" }
                ));
            }
            git_run(root, &["add", "-A"])
                .map(|_| "Staged all changes".to_string())
                .map_err(|e| format!("Stage all failed: {e}"))
        }
        GitJob::UnstageAll => {
            let attempts: [&[&str]; 3] = [
                &["restore", "--staged", "."],
                &["reset", "-q"],
                &["rm", "-r", "--cached", "-q", "--", "."],
            ];
            let mut last_err = String::new();
            for args in attempts {
                match git_run(root, args) {
                    Ok(_) => return Ok("Unstaged all changes".to_string()),
                    Err(e) => last_err = e,
                }
            }
            Err(format!("Unstage all failed: {last_err}"))
        }
        GitJob::Commit { msg, amend } => {
            let conflicts = unmerged_paths_count(root);
            if conflicts > 0 {
                return Err(format!(
                    "Resolve {conflicts} conflict{} before committing",
                    if conflicts == 1 { "" } else { "s" }
                ));
            }
            let op = detect_git_operation(root);
            if matches!(
                op,
                GitOperation::Rebase | GitOperation::CherryPick | GitOperation::Revert
            ) {
                return Err(format!("{} — use Continue or Abort", op.title()));
            }
            let mut args: Vec<&str> = vec!["commit"];
            if *amend {
                args.push("--amend");
            }
            args.extend(["-m", msg]);
            match git_run(root, &args) {
                Ok(_) => {
                    let shown: String = msg.chars().take(60).collect();
                    Ok(if *amend {
                        format!("Amended commit: {shown}")
                    } else {
                        format!("Committed: {shown}")
                    })
                }
                Err(e) => Err(format!("Commit failed: {e}")),
            }
        }
        GitJob::Discard(request) => run_discard(root, request),
        GitJob::ApplyPatch { patch, flags, success } => {
            git_apply(root, flags, patch).map(|_| success.clone())
        }
        GitJob::ResolveConflict { rel, choice } => run_resolve_conflict(root, rel, *choice),
        GitJob::Checkout(name) => git_run(root, &["checkout", name])
            .map(|_| format!("Switched to branch {name}"))
            .map_err(|e| format!("Checkout failed: {e}")),
        GitJob::CheckoutRemote(remote) => {
            let (_, local) = split_remote_ref(root, remote);
            if local.is_empty() {
                return Err(format!("Could not derive a local branch name from {remote}"));
            }
            let remote_ref = format!("refs/remotes/{remote}");
            if is_local_branch(root, &local) {
                let upstream = git(
                    root,
                    &["for-each-ref", "--format=%(upstream)", &format!("refs/heads/{local}")],
                )
                .unwrap_or_default()
                .trim()
                .to_string();
                if upstream != remote_ref {
                    return Err(format!(
                        "Local branch {local} already exists but does not track {remote}"
                    ));
                }
                git_run(root, &["checkout", &local])
                    .map(|_| format!("Switched to branch {local}"))
                    .map_err(|e| format!("Checkout failed: {e}"))
            } else {
                git_run(root, &["checkout", "-b", &local, "--track", &remote_ref])
                    .map(|_| format!("Checked out {remote} as {local}"))
                    .map_err(|e| format!("Could not check out {remote}: {e}"))
            }
        }
        GitJob::CreateBranch(name) => git_run(root, &["checkout", "-b", name])
            .map(|_| format!("Created and switched to branch {name}"))
            .map_err(|e| format!("Could not create branch {name}: {e}")),
        GitJob::RenameBranch { old, new } => git_run(root, &["branch", "-m", "--", old, new])
            .map(|_| format!("Renamed branch {old} → {new}"))
            .map_err(|e| format!("Could not rename branch {old}: {e}")),
        GitJob::DeleteBranch(name) => {
            if read_branch_at(root) == *name {
                return Err(format!("Cannot delete the current branch {name}"));
            }
            git_run(root, &["branch", "-d", "--", name])
                .map(|_| format!("Deleted branch {name}"))
                .map_err(|e| format!("Could not delete branch {name}: {e}"))
        }
        GitJob::ForceDeleteBranch(name) => {
            if read_branch_at(root) == *name {
                return Err(format!("Cannot delete the current branch {name}"));
            }
            if !is_local_branch(root, name) {
                return Err(format!("No local branch named {name}"));
            }
            git_run(root, &["branch", "-D", "--", name])
                .map(|_| format!("Force deleted branch {name}"))
                .map_err(|e| format!("Could not force-delete branch {name}: {e}"))
        }
        GitJob::StartInteractiveRebase(upstream) => git_start_interactive_rebase(root, upstream),
        GitJob::ContinueOperation(op) => {
            let conflicts = unmerged_paths_count(root);
            if conflicts > 0 {
                return Err(format!(
                    "Resolve {conflicts} conflict{} before continuing",
                    if conflicts == 1 { "" } else { "s" }
                ));
            }
            let result = match op {
                GitOperation::Rebase => git_run_no_editor(root, &["rebase", "--continue"])
                    .map(|_| "Rebase continued".to_string())
                    .map_err(|e| format!("Rebase continue failed: {e}")),
                GitOperation::CherryPick => git_run_no_editor(root, &["cherry-pick", "--continue"])
                    .map(|_| "Cherry-pick continued".to_string())
                    .map_err(|e| format!("Cherry-pick continue failed: {e}")),
                GitOperation::Revert => git_run_no_editor(root, &["revert", "--continue"])
                    .map(|_| "Revert continued".to_string())
                    .map_err(|e| format!("Revert continue failed: {e}")),
                GitOperation::Merge | GitOperation::None => {
                    return Err("Nothing to continue; commit to finish a merge".to_string())
                }
            };
            if let Err(err) = result {
                let conflicts = unmerged_paths_count(root);
                if conflicts > 0 {
                    return Err(format!(
                        "Continue stopped with {conflicts} conflict{} — resolve and continue again",
                        if conflicts == 1 { "" } else { "s" }
                    ));
                }
                return Err(err);
            }
            result
        }
        GitJob::SkipOperation(op) => {
            let args: &[&str] = match op {
                GitOperation::Rebase => &["rebase", "--skip"],
                GitOperation::CherryPick => &["cherry-pick", "--skip"],
                GitOperation::Revert => &["revert", "--skip"],
                GitOperation::Merge | GitOperation::None => {
                    return Err("Nothing to skip for this Git operation".to_string())
                }
            };
            let result = git_run_no_editor(root, args).map(|_| format!("Skipped {} commit", op.label()));
            if let Err(err) = result {
                let conflicts = unmerged_paths_count(root);
                if conflicts > 0 {
                    return Err(format!(
                        "Skip stopped with {conflicts} conflict{} — resolve and continue or skip again",
                        if conflicts == 1 { "" } else { "s" }
                    ));
                }
                return Err(err);
            }
            result
        }
        GitJob::AbortOperation(op) => {
            let args: &[&str] = match op {
                GitOperation::Merge => &["merge", "--abort"],
                GitOperation::Rebase => &["rebase", "--abort"],
                GitOperation::CherryPick => &["cherry-pick", "--abort"],
                GitOperation::Revert => &["revert", "--abort"],
                GitOperation::None => return Err("No Git operation in progress".to_string()),
            };
            git_run(root, args)
                .map(|_| format!("Aborted {}", op.label()))
                .map_err(|e| format!("Abort {} failed: {e}", op.label()))
        }
        GitJob::Fetch => {
            let remotes_raw = git(root, &["remote"]).unwrap_or_default();
            let remotes: Vec<&str> = remotes_raw.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
            if remotes.is_empty() {
                return Err("Fetch failed: no remote configured".to_string());
            }
            let remote = if let Some(origin) = remotes.iter().find(|r| **r == "origin") {
                (*origin).to_string()
            } else if let Some((remote, _)) = git(
                root,
                &["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{u}"],
            )
            .and_then(|u| {
                let u = u.trim().to_string();
                u.split_once('/').map(|(r, b)| (r.to_string(), b.to_string()))
            })
            .filter(|(r, _)| remotes.contains(&r.as_str()))
            {
                remote
            } else if remotes.len() == 1 {
                remotes[0].to_string()
            } else {
                return Err("Fetch failed: multiple remotes; configure origin or an upstream".to_string());
            };
            git_network(root, &["fetch", "--prune", &remote])
                .map(|_| format!("Fetched {remote}"))
                .map_err(|e| format!("Fetch failed: {e}"))
        }
        GitJob::Pull(mode) => {
            let (args, summary): (&[&str], &str) = match mode {
                PullMode::FfOnly => (
                    &["pull", "--ff-only", "--no-rebase", "--no-autostash", "--no-edit"],
                    "Pulled (fast-forward)",
                ),
                PullMode::Merge => (
                    &["pull", "--no-rebase", "--ff", "--no-autostash", "--no-edit"],
                    "Pulled (merge)",
                ),
                PullMode::Rebase => (&["pull", "--rebase", "--no-autostash"], "Pulled (rebase)"),
            };
            git_network(root, args)
                .map(|_| summary.to_string())
                .map_err(|e| format!("Pull failed: {e}"))
        }
        GitJob::Push(options) => {
            let has_upstream = git(
                root,
                &["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{u}"],
            )
            .is_some();
            let mut args: Vec<String> = vec!["push".into(), "--no-follow-tags".into()];
            for option in options {
                args.push(format!("--push-option={option}"));
            }
            if has_upstream {
                let refs: Vec<&str> = args.iter().map(String::as_str).collect();
                git_network(root, &refs)
                    .map(|_| "Pushed changes".to_string())
                    .map_err(|e| format!("Push failed: {e}"))
            } else {
                let remotes = git(root, &["remote"]).unwrap_or_default();
                let remote = remotes.lines().map(str::trim).find(|l| !l.is_empty());
                let Some(remote) = remote else {
                    return Err("Push failed: no remote configured".to_string());
                };
                let branch = read_branch_at(root);
                if branch.is_empty() || branch == "HEAD" {
                    return Err("Push failed: detached HEAD".to_string());
                }
                let branch_label = branch.clone();
                args.push("--set-upstream".into());
                args.push(remote.to_string());
                args.push(branch);
                let refs: Vec<&str> = args.iter().map(String::as_str).collect();
                git_network(root, &refs)
                    .map(|_| format!("Pushed to {remote}/{branch_label}"))
                    .map_err(|e| format!("Push failed: {e}"))
            }
        }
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

/// Lists visible workspace folders, including empty ones, honouring `.gitignore` and the
/// explorer's hidden/build-directory exclusions. Sorted, capped, and normalized with `/`.
pub fn list_folders(root: &Path) -> Vec<String> {
    if git(root, &["rev-parse", "--git-dir"]).is_some() {
        let Some(out) = git(
            root,
            &["ls-files", "-z", "--others", "--directory", "--exclude-standard"],
        ) else {
            return Vec::new();
        };
        let mut dirs: Vec<String> = Vec::new();
        // Git reports each untracked directory root (including empty ones); walk inside those
        // roots so nested empty subdirectories are listed too without traversing ignored trees.
        for entry in out.split('\0') {
            let Some(rel) = entry.strip_suffix('/') else { continue };
            if rel.is_empty() || !root.join(rel).is_dir() {
                continue;
            }
            dirs.push(rel.to_string());
            let mut stack = vec![root.join(rel)];
            while let Some(dir) = stack.pop() {
                let Ok(rd) = std::fs::read_dir(&dir) else { continue };
                for child in rd.flatten() {
                    let name = child.file_name().to_string_lossy().into_owned();
                    if name.starts_with('.') && name != ".github" {
                        continue;
                    }
                    let Ok(ft) = child.file_type() else { continue };
                    if !ft.is_dir() {
                        continue;
                    }
                    if matches!(name.as_str(), "node_modules" | "target" | "dist" | "build" | "vendor" | "__pycache__") {
                        continue;
                    }
                    let path = child.path();
                    let Ok(rel) = path.strip_prefix(root) else { continue };
                    dirs.push(rel.to_string_lossy().replace('\\', "/"));
                    if dirs.len() >= MAX_FOLDERS {
                        break;
                    }
                    stack.push(path);
                }
                if dirs.len() >= MAX_FOLDERS {
                    break;
                }
            }
            if dirs.len() >= MAX_FOLDERS {
                break;
            }
        }
        dirs.sort();
        dirs.dedup();
        dirs.truncate(MAX_FOLDERS);
        return dirs;
    }
    let mut dirs = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    'walk: while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for entry in rd.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') && name != ".github" {
                continue;
            }
            let Ok(ft) = entry.file_type() else { continue };
            if !ft.is_dir() {
                continue;
            }
            if matches!(name.as_str(), "node_modules" | "target" | "dist" | "build" | "vendor" | "__pycache__") {
                continue;
            }
            let path = entry.path();
            let Ok(rel) = path.strip_prefix(root) else { continue };
            dirs.push(rel.to_string_lossy().replace('\\', "/"));
            if dirs.len() >= MAX_FOLDERS {
                break 'walk;
            }
            stack.push(path);
        }
    }
    dirs.sort();
    dirs
}

#[allow(dead_code)]
pub fn build_tree(files: &[String]) -> FileModel {
    build_tree_with_dirs(files, &[])
}

pub fn build_tree_with_dirs(files: &[String], folders: &[String]) -> FileModel {
    let mut tree: FileModel = FileTree::new()
        .compact_folders(true)
        .dirs_first(true)
        .dirs(folders.iter().map(String::as_str))
        .build(files.iter().map(|p| (p.as_str(), ())));
    // Open a common prefix of directories so a repo does not start as one closed folder.
    let prefixes = ["src", "docs", "lib", "app", "crates", "packages", "examples", "tests"];
    for p in prefixes {
        if files.iter().any(|f| f.starts_with(&format!("{p}/")))
            || folders.iter().any(|d| d == p || d.starts_with(&format!("{p}/")))
        {
            tree.set_expanded(p, true);
        }
    }
    tree
}

/// Native placement callback: saves geometry on move/resize without requesting redraws.
pub fn on_window_placement(s: &mut App, placement: WindowPlacement, _tx: &mut Tx) -> bool {
    if s.demo || s.persist_path.is_none() {
        return false;
    }
    s.record_window_placement(placement);
    false
}

fn placement_guarded(placement: &WindowPlacement) -> Option<()> {
    if placement.minimized {
        return None;
    }
    if placement.content_size.0 == 0
        || placement.content_size.1 == 0
        || placement.content_size.0 > 100_000
        || placement.content_size.1 > 100_000
    {
        return None;
    }
    if !placement.scale.is_finite() || placement.scale <= 0.0 || placement.scale > 16.0 {
        return None;
    }
    if let Some((_, (w, h))) = placement.restore {
        if w == 0 || h == 0 || w > 100_000 || h > 100_000 {
            return None;
        }
    }
    Some(())
}

fn placement_to_string(placement: &WindowPlacement) -> Option<String> {
    placement_guarded(placement)?;
    let mut out = format!(
        "{},{},{},{},{},{},{}",
        placement.position.0,
        placement.position.1,
        placement.content_size.0,
        placement.content_size.1,
        placement.scale,
        if placement.maximized { 1 } else { 0 },
        if placement.full_screen { 1 } else { 0 }
    );
    if let Some(((x, y), (w, h))) = placement.restore {
        out.push_str(&format!(",{x},{y},{w},{h}"));
    }
    Some(out)
}

fn placement_from_string(raw: &str) -> Option<WindowPlacement> {
    let parts: Vec<&str> = raw.trim().split(',').map(str::trim).collect();
    if parts.len() != 7 && parts.len() != 11 {
        return None;
    }
    let x: i32 = parts[0].parse().ok()?;
    let y: i32 = parts[1].parse().ok()?;
    let w: u32 = parts[2].parse().ok()?;
    let h: u32 = parts[3].parse().ok()?;
    let scale: f64 = parts[4].parse().ok()?;
    let maximized = match parts[5] {
        "1" | "true" => true,
        "0" | "false" => false,
        _ => return None,
    };
    let full_screen = match parts[6] {
        "1" | "true" => true,
        "0" | "false" => false,
        _ => return None,
    };
    let restore = if parts.len() == 11 {
        let rx: i32 = parts[7].parse().ok()?;
        let ry: i32 = parts[8].parse().ok()?;
        let rw: u32 = parts[9].parse().ok()?;
        let rh: u32 = parts[10].parse().ok()?;
        if rw == 0 || rh == 0 {
            return None;
        }
        Some(((rx, ry), (rw, rh)))
    } else {
        None
    };
    let placement = WindowPlacement {
        position: (x, y),
        content_position: (x, y),
        content_size: (w, h),
        scale,
        maximized,
        minimized: false,
        full_screen,
        restore,
        display: None,
        work_area: None,
    };
    placement_guarded(&placement)?;
    Some(placement)
}

fn text_fingerprint(text: &str) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for &byte in text.as_bytes() {
        hash ^= byte as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash ^ (text.len() as u64)
}

#[derive(Clone, Copy)]
enum CommentStyle {
    Line { bare: &'static str, insert: &'static str },
    Wrapped { open: &'static str, close: &'static str },
}

fn comment_style_for(rel: &str, kind: DocKind) -> Option<CommentStyle> {
    match kind {
        DocKind::Markdown => Some(CommentStyle::Wrapped { open: "<!--", close: "-->" }),
        DocKind::Mermaid => Some(CommentStyle::Line { bare: "%%", insert: "%% " }),
        DocKind::Text => None,
        DocKind::Code => match language_for(rel)? {
            _ if rel.to_ascii_lowercase().ends_with(".jsonc") => {
                Some(CommentStyle::Line { bare: "//", insert: "// " })
            }
            "rust" | "go" | "c" | "cpp" | "javascript" | "typescript" | "tsx" | "jsx"
            | "swift" | "kotlin" | "java" | "php" | "zig" | "dart" => {
                Some(CommentStyle::Line { bare: "//", insert: "// " })
            }
            "python" | "toml" | "yaml" | "bash" | "ruby" | "dockerfile" | "nix" | "elixir" => {
                Some(CommentStyle::Line { bare: "#", insert: "# " })
            }
            "sql" | "lua" | "haskell" => Some(CommentStyle::Line { bare: "--", insert: "-- " }),
            "html" | "xml" | "vue" | "svelte" | "markdown" => {
                Some(CommentStyle::Wrapped { open: "<!--", close: "-->" })
            }
            "css" | "scss" => Some(CommentStyle::Wrapped { open: "/*", close: "*/" }),
            _ => None,
        },
    }
}

#[derive(Clone)]
struct EditLine {
    text: String,
    eol: String,
}

fn split_edit_lines(text: &str) -> (Vec<EditLine>, bool, String) {
    let bytes = text.as_bytes();
    let mut lines = Vec::new();
    let mut start = 0usize;
    let mut default_eol = "\n".to_string();
    let mut saw_eol = false;
    for i in 0..bytes.len() {
        if bytes[i] == b'\n' {
            let content_end = if i > start && bytes[i - 1] == b'\r' { i - 1 } else { i };
            let eol = &text[content_end..i + 1];
            if !saw_eol {
                default_eol = eol.to_string();
                saw_eol = true;
            }
            lines.push(EditLine {
                text: text[start..content_end].to_string(),
                eol: eol.to_string(),
            });
            start = i + 1;
        }
    }
    lines.push(EditLine {
        text: text[start..].to_string(),
        eol: String::new(),
    });
    (lines, text.ends_with('\n'), default_eol)
}

fn join_edit_lines(mut lines: Vec<EditLine>, trailing_newline: bool, default_eol: &str) -> String {
    if lines.is_empty() {
        lines.push(EditLine { text: String::new(), eol: String::new() });
    }
    let pad_count = lines.len().saturating_sub(1);
    for line in &mut lines[..pad_count] {
        if line.eol.is_empty() {
            line.eol = default_eol.to_string();
        }
    }
    if let Some(last) = lines.last_mut() {
        if !trailing_newline {
            last.eol.clear();
        } else if last.eol.is_empty() && !last.text.is_empty() {
            last.eol = default_eol.to_string();
        }
    }
    let mut out = String::new();
    for line in lines {
        out.push_str(&line.text);
        out.push_str(&line.eol);
    }
    out
}

fn caret_line_ranges(text: &str, carets: &[rune::edit::Caret], line_count: usize) -> Vec<(usize, usize)> {
    carets
        .iter()
        .map(|caret| {
            let (a, b) = caret.range();
            let (sl, _) = line_col_at(text, a);
            let (mut el, ec) = line_col_at(text, b);
            if b > a && ec == 0 && el > sl {
                el -= 1;
            }
            let sl = sl.min(line_count.saturating_sub(1));
            let el = el.min(line_count.saturating_sub(1)).max(sl);
            (sl, el)
        })
        .collect()
}

fn merge_line_blocks(mut ranges: Vec<(usize, usize)>) -> Vec<(usize, usize)> {
    ranges.sort_unstable();
    let mut out: Vec<(usize, usize)> = Vec::new();
    for (s, e) in ranges {
        if let Some(last) = out.last_mut() {
            if s <= last.1 + 1 {
                last.1 = last.1.max(e);
                continue;
            }
        }
        out.push((s, e));
    }
    out
}

fn map_carets_via_lines(
    carets: &[rune::edit::Caret],
    old_text: &str,
    new_text: &str,
    map_pos: impl Fn(bool, usize, usize) -> (usize, usize),
) -> Vec<rune::edit::Caret> {
    let map_offset = |off: usize, selecting_to: bool| {
        let (line, col) = line_col_at(old_text, off);
        let (nl, nc) = map_pos(selecting_to, line, col);
        byte_at_line_col(new_text, nl, nc)
    };
    carets
        .iter()
        .map(|c| {
            let (start, end) = c.range();
            let mapped_start = map_offset(start, false);
            let mapped_end = if end > start {
                map_offset(end, true)
            } else {
                mapped_start
            };
            if c.anchor <= c.focus {
                rune::edit::Caret::selection(mapped_start, mapped_end)
            } else {
                rune::edit::Caret::selection(mapped_end, mapped_start)
            }
        })
        .collect()
}

fn apply_text_with_carets(
    edit: &mut TextEdit,
    new_text: String,
    carets: Vec<rune::edit::Caret>,
) -> bool {
    if new_text == edit.text {
        return false;
    }
    let old_len = edit.text.len();
    let primary = carets.first().copied().unwrap_or_else(|| rune::edit::Caret::caret(0));
    let secondary: Vec<rune::edit::Caret> = carets.iter().skip(1).copied().collect();
    edit.undo_group(|e| {
        e.set_selection(0, old_len);
        e.insert(&new_text);
        e.set_carets(primary, secondary);
    });
    true
}

/// Replaces buffer text from disk while preserving each caret/selection by line and byte column.
/// `TextEdit::replace_text` moves carets to EOF, which is wrong for reloads.
fn replace_text_preserving_carets(edit: &mut TextEdit, new_text: String) {
    if new_text == edit.text {
        return;
    }
    let old_text = edit.text.clone();
    let carets = edit.carets();
    let mapped = map_carets_via_lines(&carets, &old_text, &new_text, |_end, line, col| (line, col));
    edit.replace_text(new_text);
    let primary = mapped.first().copied().unwrap_or_else(|| rune::edit::Caret::caret(0));
    let secondary: Vec<rune::edit::Caret> = mapped.into_iter().skip(1).collect();
    edit.set_carets(primary, secondary);
}

fn map_col_with_edits(mut col: usize, edits: &[(usize, usize, usize)]) -> usize {
    let mut sorted: Vec<(usize, usize, usize)> = edits.to_vec();
    sorted.sort_unstable_by_key(|e| e.0);
    for (start, removed, inserted) in sorted.into_iter().rev() {
        if col >= start + removed {
            col = col - removed + inserted;
        } else if col > start {
            col = start + inserted;
        }
    }
    col
}

fn toggle_comment_in_edit(edit: &mut TextEdit, style: CommentStyle) -> bool {
    let old_text = edit.text.clone();
    let carets = edit.carets();
    let (mut lines, trailing_newline, default_eol) = split_edit_lines(&old_text);
    let ranges = caret_line_ranges(&old_text, &carets, lines.len());
    let blocks = merge_line_blocks(ranges);
    let mut affected = vec![false; lines.len()];
    for (s, e) in &blocks {
        for flag in &mut affected[*s..=*e] {
            *flag = true;
        }
    }
    let targets: Vec<usize> = affected
        .iter()
        .enumerate()
        .filter_map(|(i, &on)| (on && !lines[i].text.trim().is_empty()).then_some(i))
        .collect();
    if targets.is_empty() {
        return false;
    }
    let is_commented = |text: &str| -> bool {
        let indent = text.len() - text.trim_start().len();
        let rest = &text[indent..];
        match style {
            CommentStyle::Line { bare, .. } => rest.starts_with(bare),
            CommentStyle::Wrapped { open, close } => {
                rest.starts_with(open) && rest.trim_end().ends_with(close)
            }
        }
    };
    let uncomment = targets.iter().all(|&i| is_commented(&lines[i].text));
    let mut line_edits: Vec<Vec<(usize, usize, usize)>> = vec![Vec::new(); lines.len()];
    for &idx in &targets {
        let old = lines[idx].text.clone();
        match style {
            CommentStyle::Line { bare, insert } => {
                let indent = old.len() - old.trim_start().len();
                if uncomment {
                    if !old[indent..].starts_with(bare) {
                        continue;
                    }
                    let mut remove = bare.len();
                    if old.as_bytes().get(indent + remove) == Some(&b' ') {
                        remove += 1;
                    }
                    let mut new = String::with_capacity(old.len().saturating_sub(remove));
                    new.push_str(&old[..indent]);
                    new.push_str(&old[indent + remove..]);
                    lines[idx].text = new;
                    line_edits[idx].push((indent, remove, 0));
                } else {
                    let mut new = String::with_capacity(old.len() + insert.len());
                    new.push_str(&old[..indent]);
                    new.push_str(insert);
                    new.push_str(&old[indent..]);
                    lines[idx].text = new;
                    line_edits[idx].push((indent, 0, insert.len()));
                }
            }
            CommentStyle::Wrapped { open, close } => {
                let indent = old.len() - old.trim_start().len();
                let trim_end = old.trim_end().len();
                if uncomment {
                    let mut prefix_len = open.len();
                    if old[indent..].starts_with(open) {
                        if old.as_bytes().get(indent + prefix_len) == Some(&b' ') {
                            prefix_len += 1;
                        }
                    } else {
                        continue;
                    }
                    if trim_end < indent + prefix_len + close.len() {
                        continue;
                    }
                    let mut suffix_start = trim_end - close.len();
                    if suffix_start > indent + prefix_len && old.as_bytes()[suffix_start - 1] == b' ' {
                        suffix_start -= 1;
                    }
                    let mut new = String::new();
                    new.push_str(&old[..indent]);
                    new.push_str(&old[indent + prefix_len..suffix_start]);
                    new.push_str(&old[trim_end..]);
                    lines[idx].text = new;
                    line_edits[idx].push((indent, prefix_len, 0));
                    line_edits[idx].push((suffix_start, trim_end - suffix_start, 0));
                } else {
                    let open_insert = format!("{open} ");
                    let close_insert = format!(" {close}");
                    let mut new = String::with_capacity(old.len() + open_insert.len() + close_insert.len());
                    new.push_str(&old[..indent]);
                    new.push_str(&open_insert);
                    new.push_str(&old[indent..trim_end]);
                    new.push_str(&close_insert);
                    new.push_str(&old[trim_end..]);
                    lines[idx].text = new;
                    line_edits[idx].push((indent, 0, open_insert.len()));
                    line_edits[idx].push((trim_end, 0, close_insert.len()));
                }
            }
        }
    }
    let new_text = join_edit_lines(lines, trailing_newline, &default_eol);
    let mapped = map_carets_via_lines(&carets, &old_text, &new_text, |_end, line, col| {
        let new_col = if line < line_edits.len() && !line_edits[line].is_empty() {
            map_col_with_edits(col, &line_edits[line])
        } else {
            col
        };
        (line, new_col)
    });
    apply_text_with_carets(edit, new_text, mapped)
}

fn move_lines_in_edit(edit: &mut TextEdit, dir: i32) -> bool {
    if dir == 0 {
        return false;
    }
    let old_text = edit.text.clone();
    let carets = edit.carets();
    let (lines, trailing_newline, default_eol) = split_edit_lines(&old_text);
    let n = lines.len();
    let blocks = merge_line_blocks(caret_line_ranges(&old_text, &carets, n));
    let limit = if trailing_newline
        && n > 1
        && lines[n - 1].text.is_empty()
        && lines[n - 1].eol.is_empty()
    {
        n - 1
    } else {
        n
    };
    let mut order: Vec<usize> = (0..n).collect();
    let mut moved_any = false;
    for &(s, e) in &blocks {
        if s >= limit {
            continue;
        }
        let e = e.min(limit - 1);
        if dir < 0 {
            if s == 0 {
                continue;
            }
            for k in 0..=(e - s) {
                order[s - 1 + k] = s + k;
            }
            order[e] = s - 1;
            moved_any = true;
        } else {
            if e + 1 >= limit {
                continue;
            }
            order[s] = e + 1;
            for k in 0..=(e - s) {
                order[s + 1 + k] = s + k;
            }
            moved_any = true;
        }
    }
    if !moved_any {
        return false;
    }
    let mut old_to_new = vec![0usize; n];
    for (new_pos, &old_pos) in order.iter().enumerate() {
        old_to_new[old_pos] = new_pos;
    }
    let new_lines: Vec<EditLine> = order.iter().map(|&i| lines[i].clone()).collect();
    let new_text = join_edit_lines(new_lines, trailing_newline, &default_eol);
    let mapped = map_carets_via_lines(&carets, &old_text, &new_text, |end, line, col| {
        if end && col == 0 && line > 0 {
            let prev = old_to_new.get(line - 1).copied().unwrap_or(line - 1);
            (prev + 1, 0)
        } else {
            (old_to_new.get(line).copied().unwrap_or(line), col)
        }
    });
    apply_text_with_carets(edit, new_text, mapped)
}

fn duplicate_lines_in_edit(edit: &mut TextEdit, dir: i32) -> bool {
    if dir == 0 {
        return false;
    }
    let old_text = edit.text.clone();
    let carets = edit.carets();
    let (lines, trailing_newline, default_eol) = split_edit_lines(&old_text);
    let n = lines.len();
    let blocks = merge_line_blocks(caret_line_ranges(&old_text, &carets, n));
    let mut out: Vec<EditLine> = Vec::with_capacity(n + blocks.len());
    let mut old_to_new = vec![0usize; n];
    let mut bi = 0usize;
    let mut i = 0usize;
    while i < n {
        if bi < blocks.len() && i == blocks[bi].0 {
            let (s, e) = blocks[bi];
            if dir > 0 {
                for k in s..=e {
                    old_to_new[k] = out.len();
                    out.push(lines[k].clone());
                }
                let copy_start = out.len();
                for k in s..=e {
                    out.push(lines[k].clone());
                    old_to_new[k] = copy_start + (k - s);
                }
            } else {
                let copy_start = out.len();
                for k in s..=e {
                    out.push(lines[k].clone());
                    old_to_new[k] = copy_start + (k - s);
                }
                for k in s..=e {
                    out.push(lines[k].clone());
                }
            }
            i = e + 1;
            bi += 1;
        } else {
            old_to_new[i] = out.len();
            out.push(lines[i].clone());
            i += 1;
        }
    }
    let new_text = join_edit_lines(out, trailing_newline, &default_eol);
    let mapped = map_carets_via_lines(&carets, &old_text, &new_text, |end, line, col| {
        if end && col == 0 && line > 0 {
            let prev = old_to_new.get(line - 1).copied().unwrap_or(line - 1);
            (prev + 1, 0)
        } else {
            (old_to_new.get(line).copied().unwrap_or(line), col)
        }
    });
    apply_text_with_carets(edit, new_text, mapped)
}

fn delete_lines_in_edit(edit: &mut TextEdit) -> bool {
    let old_text = edit.text.clone();
    let carets = edit.carets();
    let (lines, trailing_newline, default_eol) = split_edit_lines(&old_text);
    let n = lines.len();
    let blocks = merge_line_blocks(caret_line_ranges(&old_text, &carets, n));
    let mut keep = vec![true; n];
    for &(s, e) in &blocks {
        for flag in &mut keep[s..=e] {
            *flag = false;
        }
    }
    let mut out: Vec<EditLine> = Vec::with_capacity(n);
    let mut old_to_new = vec![0usize; n];
    for i in 0..n {
        if keep[i] {
            old_to_new[i] = out.len();
            out.push(lines[i].clone());
        }
    }
    if out.is_empty() {
        out.push(EditLine { text: String::new(), eol: String::new() });
    }
    let out_len = out.len();
    let new_text = join_edit_lines(out, trailing_newline, &default_eol);
    let mapped = map_carets_via_lines(&carets, &old_text, &new_text, |_end, line, col| {
        if keep.get(line).copied().unwrap_or(true) {
            (old_to_new.get(line).copied().unwrap_or(line), col)
        } else {
            let (_, e) = blocks
                .iter()
                .copied()
                .find(|&(s, e)| line >= s && line <= e)
                .unwrap_or((line, line));
            let next = e + 1;
            let target = if next < n && keep[next] {
                old_to_new[next]
            } else {
                out_len.saturating_sub(1)
            };
            (target, 0)
        }
    });
    apply_text_with_carets(edit, new_text, mapped)
}

fn line_col_at(text: &str, byte: usize) -> (usize, usize) {
    let mut clamped = byte.min(text.len());
    while clamped > 0 && !text.is_char_boundary(clamped) {
        clamped -= 1;
    }
    let before = &text[..clamped];
    let line = before.bytes().filter(|&b| b == b'\n').count();
    let line_start = before.rfind('\n').map(|i| i + 1).unwrap_or(0);
    (line, clamped - line_start)
}

fn byte_at_line_col(text: &str, line: usize, col: usize) -> usize {
    let mut start = 0usize;
    for _ in 0..line {
        match text[start..].find('\n') {
            Some(offset) => start += offset + 1,
            None => return text.len(),
        }
    }
    let end = text[start..]
        .find('\n')
        .map(|offset| start + offset)
        .unwrap_or(text.len());
    let mut target = (start + col).min(end);
    while target > start && !text.is_char_boundary(target) {
        target -= 1;
    }
    target
}

/// Option on macOS, Ctrl (or Alt) on other platforms, copies during an Explorer drag.
pub fn drag_copy_modifier(mods: rune::Mods) -> bool {
    if cfg!(target_os = "macos") {
        mods.alt
    } else {
        mods.ctrl || mods.alt
    }
}

/// Recursively copies a workspace path without following symlinks, cleaning up partial output
/// if any nested entry fails.
fn copy_workspace_entry(root: &Path, src_rel: &str, dest_rel: &str) -> Result<(), String> {
    let src = root.join(src_rel);
    let dest = root.join(dest_rel);
    if src == dest {
        return Err("Cannot copy a path onto itself".to_string());
    }
    ensure_no_symlink_path(root, dest_rel)?;
    if std::fs::symlink_metadata(&dest).is_ok() {
        return Err(format!("{dest_rel} already exists"));
    }
    let result = copy_entry_inner(&src, &dest);
    if result.is_err() {
        let _ = if dest.is_dir() {
            std::fs::remove_dir_all(&dest)
        } else {
            std::fs::remove_file(&dest)
        };
    }
    result.map_err(|e| format!("Could not copy {src_rel} → {dest_rel}: {e}"))
}

fn copy_entry_inner(src: &Path, dest: &Path) -> Result<(), String> {
    let meta = std::fs::symlink_metadata(src).map_err(|e| e.to_string())?;
    if meta.file_type().is_symlink() {
        return Err("symlinks are not copied".to_string());
    }
    if meta.is_dir() {
        std::fs::create_dir(dest).map_err(|e| e.to_string())?;
        let mut entries: Vec<_> = std::fs::read_dir(src)
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            if entry.file_name() == ".git" {
                continue;
            }
            let ft = entry.file_type().map_err(|e| e.to_string())?;
            if ft.is_symlink() {
                return Err(format!("symlink {} is not copied", entry.file_name().to_string_lossy()));
            }
            copy_entry_inner(&entry.path(), &dest.join(entry.file_name()))?;
        }
        Ok(())
    } else if meta.is_file() {
        std::fs::copy(src, dest).map(|_| ()).map_err(|e| e.to_string())
    } else {
        Err("special files are not copied".to_string())
    }
}

fn status_sig(root: &Path) -> String {
    git(root, &["status", "--porcelain=v1", "-z", "--untracked-files=all"]).unwrap_or_default()
}

fn git_path_exists(root: &Path, name: &str) -> bool {
    let Some(out) = git(root, &["rev-parse", "--git-path", name]) else { return false };
    let raw = out.trim();
    if raw.is_empty() {
        return false;
    }
    let path = PathBuf::from(raw);
    if path.is_absolute() {
        path.exists()
    } else {
        root.join(path).exists()
    }
}

fn rebase_todo_rel_at(root: &Path) -> Option<String> {
    let out = git(root, &["rev-parse", "--git-path", "rebase-merge/git-rebase-todo"])?;
    let raw = out.trim();
    if raw.is_empty() {
        return None;
    }
    let path = PathBuf::from(raw);
    let abs = if path.is_absolute() { path } else { root.join(path) };
    let abs = std::fs::canonicalize(abs).ok()?;
    if !abs.is_file() {
        return None;
    }
    let root_canon = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let rel = relative_path(&root_canon, &abs);
    Some(rel.to_string_lossy().replace('\\', "/"))
}

/// Relative path from `from` to `to` (both absolute); falls back to `to` across Windows drives.
fn relative_path(from: &Path, to: &Path) -> PathBuf {
    if let Ok(rel) = to.strip_prefix(from) {
        return rel.to_path_buf();
    }
    let from_parts: Vec<_> = from.components().collect();
    let to_parts: Vec<_> = to.components().collect();
    let mut common = 0usize;
    while common < from_parts.len()
        && common < to_parts.len()
        && from_parts[common] == to_parts[common]
    {
        common += 1;
    }
    if common == 0 {
        return to.to_path_buf();
    }
    let mut out = PathBuf::new();
    for _ in common..from_parts.len() {
        out.push("..");
    }
    for part in &to_parts[common..] {
        out.push(part.as_os_str());
    }
    out
}

fn detect_git_operation(root: &Path) -> GitOperation {
    if git_path_exists(root, "rebase-merge") {
        return GitOperation::Rebase;
    }
    if git_path_exists(root, "rebase-apply")
        && !git_path_exists(root, "rebase-apply/applying")
    {
        return GitOperation::Rebase;
    }
    if git(root, &["rev-parse", "--verify", "-q", "CHERRY_PICK_HEAD"]).is_some() {
        return GitOperation::CherryPick;
    }
    if git(root, &["rev-parse", "--verify", "-q", "REVERT_HEAD"]).is_some() {
        return GitOperation::Revert;
    }
    if git(root, &["rev-parse", "--verify", "-q", "MERGE_HEAD"]).is_some() {
        return GitOperation::Merge;
    }
    GitOperation::None
}

fn git_start_interactive_rebase(root: &Path, upstream: &str) -> Result<String, String> {
    let upstream = upstream.trim();
    if upstream.is_empty() || upstream.starts_with('-') {
        return Err("Invalid upstream branch".to_string());
    }
    if detect_git_operation(root) != GitOperation::None {
        return Err("Finish or abort the current Git operation first".to_string());
    }
    if git(root, &["rev-parse", "--verify", "--quiet", &format!("{upstream}^{{commit}}")]).is_none() {
        return Err(format!("Unknown branch or commit {upstream}"));
    }
    let ahead = git(root, &["rev-list", "--count", &format!("{upstream}..HEAD")])
        .and_then(|s| s.trim().parse::<usize>().ok())
        .unwrap_or(0);
    if ahead == 0 {
        return Err(format!("No commits to rebase onto {upstream}"));
    }
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let script = std::env::temp_dir().join(format!(
        "tinta-rebase-editor-{}-{}.sh",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let script_body = "#!/bin/sh\nf=\"$1\"\nprintf 'break\\n' | cat - \"$f\" > \"$f.tinta-tmp\" && mv \"$f.tinta-tmp\" \"$f\"\n";
    std::fs::write(&script, script_body)
        .map_err(|e| format!("Could not prepare rebase editor: {e}"))?;
    let escaped = script
        .to_string_lossy()
        .replace('\\', "/")
        .replace('\'', "'\\''");
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["rebase", "-i", upstream])
        .env("GIT_SEQUENCE_EDITOR", format!("sh '{escaped}'"))
        .env("GIT_EDITOR", "true")
        .env("VISUAL", "true")
        .env("EDITOR", "true")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_OBJECT_DIRECTORY")
        .env_remove("GIT_ALTERNATE_OBJECT_DIRECTORIES")
        .env_remove("GIT_PREFIX")
        .stdin(Stdio::null())
        .output();
    let _ = std::fs::remove_file(&script);
    let out = out.map_err(|e| format!("could not run git: {e}"))?;
    if out.status.success() {
        Ok(format!("Interactive rebase started onto {upstream}"))
    } else {
        let msg = first_stderr_line(&out.stderr);
        Err(if msg.is_empty() {
            "Interactive rebase failed".to_string()
        } else {
            format!("Interactive rebase failed: {msg}")
        })
    }
}

fn git_run_no_editor(root: &Path, args: &[&str]) -> Result<String, String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .env("GIT_EDITOR", "true")
        .env("GIT_SEQUENCE_EDITOR", "true")
        .env("VISUAL", "true")
        .env("EDITOR", "true")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_OBJECT_DIRECTORY")
        .env_remove("GIT_ALTERNATE_OBJECT_DIRECTORIES")
        .env_remove("GIT_PREFIX")
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("could not run git: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        Err(first_stderr_line(&out.stderr))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatusEntry {
    pub x: char,
    pub y: char,
    pub rel: String,
    pub orig: Option<String>,
}

/// Porcelain v1 unmerged status pairs (UU, AA, DD, AU, UA, DU, UD).
pub fn is_conflict_status(x: char, y: char) -> bool {
    matches!(
        (x, y),
        ('D', 'D') | ('A', 'U') | ('U', 'D') | ('U', 'A') | ('D', 'U') | ('A', 'A') | ('U', 'U')
    )
}

fn unmerged_paths_count(root: &Path) -> usize {
    parse_status(&status_sig(root))
        .iter()
        .filter(|e| is_conflict_status(e.x, e.y))
        .count()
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
    Oversized,
    Text(String),
}

impl FileText {
    fn from_bytes(bytes: Option<Vec<u8>>) -> FileText {
        match bytes {
            None => FileText::Missing,
            Some(b) => {
                if b.contains(&0) {
                    FileText::Binary
                } else {
                    match String::from_utf8(b) {
                        Ok(t) => FileText::Text(t),
                        Err(_) => FileText::Binary,
                    }
                }
            }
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
        matches!(self, FileText::Binary | FileText::Oversized)
    }
}

fn git_blob_text(root: &Path, spec: &str) -> FileText {
    if let Some(size) = git(root, &["cat-file", "-s", spec])
        .and_then(|out| out.trim().parse::<u64>().ok())
    {
        if size > MAX_OPEN_BYTES {
            return FileText::Oversized;
        }
    }
    FileText::from_bytes(git_bytes(root, &["show", spec]))
}

fn read_worktree(root: &Path, rel: &str) -> FileText {
    let abs = root.join(rel);
    let Ok(meta) = std::fs::symlink_metadata(&abs) else {
        return FileText::Missing;
    };
    if meta.file_type().is_symlink() {
        // Git stores a symlink's blob as its target path string, not the target's contents.
        return match std::fs::read_link(&abs) {
            Ok(target) => FileText::from_bytes(Some(target.to_string_lossy().into_owned().into_bytes())),
            Err(_) => FileText::Missing,
        };
    }
    if meta.is_file() && meta.len() > MAX_OPEN_BYTES {
        return FileText::Oversized;
    }
    FileText::from_bytes(std::fs::read(abs).ok())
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
    pub conflicts: Vec<ChangedEntry>,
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
            // Renames/copies: HEAD holds the old path, the index/worktree hold the new path.
            let head_rel = e.orig.as_deref().unwrap_or(&e.rel);
            let head = git_blob_text(root, &format!("HEAD:{}", head_rel));
            let index = git_blob_text(root, &format!(":{}", e.rel));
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
        if is_conflict_status(e.x, e.y) {
            let binary = head.binary() || index.binary() || work.binary();
            set.conflicts.push(ChangedEntry {
                rel: e.rel.clone(),
                status: '!',
                added: 0,
                deleted: 0,
                binary,
            });
            continue;
        }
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

/// Shared find/search options for in-file find, replace and workspace search.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MatchOpts {
    pub match_case: bool,
    pub whole_word: bool,
    pub regex: bool,
}

/// Non-overlapping smart-case matches: case-insensitive unless the query contains an uppercase
/// letter. Returns UTF-8 byte ranges into `text`.
pub fn find_matches(text: &str, query: &str) -> Vec<(usize, usize)> {
    find_matches_opts(text, query, false, false)
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Find options used by the in-file find/replace bar and workspace search.
/// `match_case` forces exact case; otherwise smart-case applies. `whole_word` requires word
/// boundaries around each match.
pub fn find_matches_opts(
    text: &str,
    query: &str,
    match_case: bool,
    whole_word: bool,
) -> Vec<(usize, usize)> {
    find_matches_with(
        text,
        query,
        MatchOpts { match_case, whole_word, regex: false },
    )
    .unwrap_or_default()
}

/// Compiles the shared query (literal or regex) with smart-case unless Match Case is on.
fn compile_query(query: &str, opts: MatchOpts) -> Result<Option<regex::Regex>, String> {
    if query.is_empty() {
        return Ok(None);
    }
    let case_sensitive = opts.match_case || query.chars().any(|c| c.is_uppercase());
    if opts.regex {
        let re = RegexBuilder::new(query)
            .case_insensitive(!case_sensitive)
            .multi_line(true)
            .crlf(true)
            .size_limit(8 * 1024 * 1024)
            .build()
            .map_err(|e| {
                let msg = e.to_string();
                // regex errors append multi-line source context; keep the first line.
                msg.lines().next().unwrap_or("Invalid regular expression").to_string()
            })?;
        Ok(Some(re))
    } else {
        Ok(None)
    }
}

fn match_passes_word(text: &str, start: usize, end: usize) -> bool {
    let before_word = text[..start].chars().next_back().is_some_and(is_word_char);
    let after_word = text[end..].chars().next().is_some_and(is_word_char);
    !(before_word || after_word)
}

/// The shared matcher: literal subsequence (smart/exact case, optional whole-word) or Unicode
/// regex (with `^`/`$` per line). Returns UTF-8 byte ranges or a compile error for bad regex.
pub fn find_matches_with(
    text: &str,
    query: &str,
    opts: MatchOpts,
) -> Result<Vec<(usize, usize)>, String> {
    let mut out = Vec::new();
    if query.is_empty() {
        return Ok(out);
    }
    if let Some(re) = compile_query(query, opts)? {
        for m in re.find_iter(text) {
            let (start, end) = (m.start(), m.end());
            if opts.whole_word && start < end && !match_passes_word(text, start, end) {
                continue;
            }
            out.push((start, end));
            if out.len() >= 20_000 {
                break;
            }
        }
        return Ok(out);
    }
    let case_sensitive = opts.match_case || query.chars().any(|c| c.is_uppercase());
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
        if matched && opts.whole_word {
            let before_word = i > 0 && is_word_char(t_chars[i - 1].1);
            let after_word = t_chars.get(i + q_chars.len()).is_some_and(|&(_, c)| is_word_char(c));
            if before_word || after_word {
                matched = false;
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
    Ok(out)
}

/// Expands a regex replacement template (`$1`, `${name}`, `$$`) for one exact match range.
/// Literal search returns the template unchanged.
pub fn expand_replacement(
    text: &str,
    query: &str,
    opts: MatchOpts,
    start: usize,
    end: usize,
    template: &str,
) -> Result<String, String> {
    if !opts.regex {
        return Ok(template.to_string());
    }
    let Some(re) = compile_query(query, opts)? else {
        return Ok(template.to_string());
    };
    for caps in re.captures_iter(text) {
        let Some(m) = caps.get(0) else { continue };
        if m.start() == start && m.end() == end {
            let mut out = String::new();
            caps.expand(template, &mut out);
            return Ok(out);
        }
        if m.start() > start {
            break;
        }
    }
    Ok(template.to_string())
}

/// Pure workspace scan used by both the sync path and the background worker.
fn workspace_symbols_scan(
    root: &Path,
    files: &[String],
    open: &HashMap<String, String>,
    cancel: &std::sync::atomic::AtomicBool,
) -> WorkspaceSymbolOutcome {
    let mut hits: Vec<WorkspaceSymbolHit> = Vec::new();
    let mut truncated = files.len() > WS_MAX_FILES;
    for rel in files.iter().take(WS_MAX_FILES) {
        if cancel.load(std::sync::atomic::Ordering::Relaxed) {
            return WorkspaceSymbolOutcome { hits: Vec::new(), truncated: false, error: None };
        }
        if language_for(rel).is_none() {
            continue;
        }
        let text = if let Some(open_text) = open.get(rel) {
            if open_text.len() > WS_MAX_BYTES {
                truncated = true;
                continue;
            }
            open_text.clone()
        } else {
            let abs = root.join(rel);
            let Ok(meta) = std::fs::metadata(&abs) else { continue };
            if !meta.is_file() {
                continue;
            }
            if meta.len() as usize > WS_MAX_BYTES {
                truncated = true;
                continue;
            }
            let Ok(bytes) = std::fs::read(&abs) else { continue };
            let Ok(text) = String::from_utf8(bytes) else { continue };
            text
        };
        let syms = document_symbols(&text, rel);
        if syms.len() > WS_PER_FILE {
            truncated = true;
        }
        for sym in syms.into_iter().take(WS_PER_FILE) {
            if hits.len() >= WS_MAX_HITS {
                truncated = true;
                break;
            }
            hits.push(WorkspaceSymbolHit { rel: rel.clone(), symbol: sym });
        }
        if hits.len() >= WS_MAX_HITS {
            truncated = true;
            break;
        }
    }
    WorkspaceSymbolOutcome { hits, truncated, error: None }
}

fn trim_search_pattern(raw: &str) -> String {
    let chars: Vec<char> = raw.chars().collect();
    let mut start = 0usize;
    while start < chars.len() && chars[start].is_whitespace() {
        start += 1;
    }
    let mut end = chars.len();
    while end > start && chars[end - 1].is_whitespace() {
        let mut backslashes = 0usize;
        let mut i = end - 1;
        while i > 0 && chars[i - 1] == '\\' {
            backslashes += 1;
            i -= 1;
        }
        if backslashes % 2 == 1 {
            break;
        }
        end -= 1;
    }
    chars[start..end].iter().collect()
}

/// Parses comma-separated include/exclude patterns. Commas and braces inside escaped text or
/// `{a,b}` alternatives stay intact; leading `!` marks a re-include (last match wins).
fn parse_search_patterns(text: &str) -> Vec<(bool, String)> {
    let mut out: Vec<(bool, String)> = Vec::new();
    let mut current = String::new();
    let mut depth = 0i32;
    let mut chars = text.chars();
    let push_current = |current: &mut String, out: &mut Vec<(bool, String)>| {
        let trimmed = trim_search_pattern(current);
        current.clear();
        if trimmed.is_empty() {
            return;
        }
        let (negated, pat) = match trimmed.strip_prefix('!') {
            Some(rest) if !rest.trim().is_empty() => (true, rest.trim().to_string()),
            _ => (false, trimmed),
        };
        if !pat.is_empty() {
            out.push((negated, pat.to_lowercase()));
        }
    };
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => {
                current.push(ch);
                if let Some(next) = chars.next() {
                    match next {
                        '{' => depth += 1,
                        '}' => depth = (depth - 1).max(0),
                        _ => {}
                    }
                    current.push(next);
                }
            }
            '{' => {
                depth += 1;
                current.push(ch);
            }
            '}' => {
                depth = (depth - 1).max(0);
                current.push(ch);
            }
            ',' if depth == 0 => push_current(&mut current, &mut out),
            _ => current.push(ch),
        }
    }
    push_current(&mut current, &mut out);
    out
}

fn glob_char_class_matches(class: &[char], ch: char, case_insensitive: bool) -> bool {
    let (negated, chars) = match class.first() {
        Some('!') | Some('^') => (true, &class[1..]),
        _ => (false, class),
    };
    let eq = |a: char, b: char| {
        a == b
            || (case_insensitive
                && a.to_ascii_lowercase() == b.to_ascii_lowercase())
    };
    let mut matched = false;
    let mut i = 0;
    while i < chars.len() {
        if i + 2 < chars.len() && chars[i + 1] == '-' {
            let lo = chars[i];
            let hi = chars[i + 2];
            let c = if case_insensitive { ch.to_ascii_lowercase() } else { ch };
            let lo = if case_insensitive { lo.to_ascii_lowercase() } else { lo };
            let hi = if case_insensitive { hi.to_ascii_lowercase() } else { hi };
            if lo <= c && c <= hi {
                matched = true;
                break;
            }
            i += 3;
        } else {
            if eq(chars[i], ch) {
                matched = true;
                break;
            }
            i += 1;
        }
    }
    if negated { !matched } else { matched }
}

fn glob_match(pattern: &str, text: &str) -> bool {
    fn go(
        p: &[char],
        t: &[char],
        pi: usize,
        ti: usize,
        memo: &mut Vec<Vec<Option<bool>>>,
    ) -> bool {
        if let Some(hit) = memo[pi][ti] {
            return hit;
        }
        let result = if pi == p.len() {
            ti == t.len()
        } else if p[pi] == '*' {
            if pi + 1 < p.len() && p[pi + 1] == '*' {
                if pi + 2 < p.len() && p[pi + 2] == '/' {
                    // `**/` matches zero or more complete path segments.
                    go(p, t, pi + 3, ti, memo)
                        || (ti < t.len() && go(p, t, pi, ti + 1, memo))
                } else {
                    go(p, t, pi + 2, ti, memo)
                        || (ti < t.len() && go(p, t, pi, ti + 1, memo))
                }
            } else {
                go(p, t, pi + 1, ti, memo)
                    || (ti < t.len() && t[ti] != '/' && go(p, t, pi, ti + 1, memo))
            }
        } else if p[pi] == '\\' && pi + 1 < p.len() {
            ti < t.len() && p[pi + 1] == t[ti] && go(p, t, pi + 2, ti + 1, memo)
        } else if p[pi] == '[' {
            if let Some(close) = (pi + 1..p.len()).find(|&j| p[j] == ']') {
                ti < t.len()
                    && t[ti] != '/'
                    && glob_char_class_matches(&p[pi + 1..close], t[ti], true)
                    && go(p, t, close + 1, ti + 1, memo)
            } else {
                ti < t.len() && t[ti] == '[' && go(p, t, pi + 1, ti + 1, memo)
            }
        } else {
            ti < t.len()
                && (p[pi] == t[ti] || (p[pi] == '?' && t[ti] != '/'))
                && go(p, t, pi + 1, ti + 1, memo)
        };
        memo[pi][ti] = Some(result);
        result
    }
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let mut memo = vec![vec![None; t.len() + 1]; p.len() + 1];
    go(&p, &t, 0, 0, &mut memo)
}

fn expand_braces(pattern: &str) -> Vec<String> {
    let Some(open) = pattern.find('{') else {
        return vec![pattern.to_string()];
    };
    let Some(close_rel) = pattern[open..].find('}') else {
        return vec![pattern.to_string()];
    };
    let close = open + close_rel;
    let inner = &pattern[open + 1..close];
    if !inner.contains(',') {
        return vec![pattern.to_string()];
    }
    let mut out = Vec::new();
    for alt in inner.split(',') {
        let candidate = format!("{}{}{}", &pattern[..open], alt, &pattern[close + 1..]);
        for expanded in expand_braces(&candidate) {
            if !out.contains(&expanded) {
                out.push(expanded);
            }
            if out.len() >= 64 {
                return out;
            }
        }
    }
    out
}

fn search_filter_matches_single(rel_lower: &str, pat: &str, anchored: bool) -> bool {
    if pat.is_empty() {
        return false;
    }
    let has_glob = pat.contains('*')
        || pat.contains('?')
        || pat.contains('[')
        || pat.contains('\\');
    if has_glob {
        let base = rel_lower.rsplit('/').next().unwrap_or(rel_lower);
        if pat.contains('/') {
            glob_match(pat, rel_lower)
                || pat.strip_prefix("**/").is_some_and(|rest| glob_match(rest, rel_lower))
        } else if anchored {
            glob_match(pat, rel_lower)
        } else {
            glob_match(pat, base) || glob_match(pat, rel_lower)
        }
    } else if pat.contains('/') {
        glob_match(&format!("{pat}/**"), rel_lower) || glob_match(pat, rel_lower)
    } else if anchored {
        rel_lower == pat || rel_lower.starts_with(&format!("{pat}/"))
    } else {
        let base = rel_lower.rsplit('/').next().unwrap_or(rel_lower);
        rel_lower == pat
            || rel_lower.starts_with(&format!("{pat}/"))
            || rel_lower.contains(&format!("/{pat}/"))
            || base == pat
            || glob_match(&format!("*.{pat}"), base)
    }
}

fn search_filter_matches(rel_lower: &str, raw: &str) -> bool {
    let trimmed = raw.trim();
    let anchored = trimmed.starts_with('/') || trimmed.starts_with("./") || trimmed.ends_with('/');
    let pat = trimmed
        .trim_start_matches("./")
        .trim_start_matches('/')
        .trim_end_matches('/')
        .to_lowercase();
    if pat.is_empty() {
        return false;
    }
    expand_braces(&pat)
        .iter()
        .any(|expanded| search_filter_matches_single(rel_lower, expanded, anchored))
}

fn search_filter_files(
    files: impl Iterator<Item = String>,
    include: &str,
    exclude: &str,
) -> Vec<String> {
    let includes = parse_search_patterns(include);
    let excludes = parse_search_patterns(exclude);
    let has_positive_include = includes.iter().any(|(negated, _)| !negated);
    files
        .filter(|rel| {
            let lower = rel.to_lowercase();
            let mut included = !has_positive_include;
            for (negated, pat) in &includes {
                if search_filter_matches(&lower, pat) {
                    included = !negated;
                }
            }
            if !included {
                return false;
            }
            let mut excluded = false;
            for (negated, pat) in &excludes {
                if search_filter_matches(&lower, pat) {
                    excluded = !negated;
                }
            }
            !excluded
        })
        .collect()
}

fn search_workspace(
    root: &Path,
    files: &[String],
    open: &std::collections::BTreeMap<String, String>,
    query: &str,
    opts: MatchOpts,
    max_files: usize,
    max_hits: usize,
) -> SearchOutcome {
    search_workspace_inner(
        root,
        files,
        open,
        query,
        opts,
        max_files,
        max_hits,
        None,
        |_, _| {},
    )
}

fn search_workspace_inner(
    root: &Path,
    files: &[String],
    open: &std::collections::BTreeMap<String, String>,
    query: &str,
    opts: MatchOpts,
    max_files: usize,
    max_hits: usize,
    cancel: Option<&std::sync::atomic::AtomicBool>,
    mut on_progress: impl FnMut(SearchProgress, &[SearchHit]),
) -> SearchOutcome {
    let total = files.iter().take(max_files).count();
    let mut scanned = 0usize;
    let mut hits: Vec<SearchHit> = Vec::new();
    let mut file_set: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    let mut truncated = false;
    let cancelled = || {
        cancel.is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed))
    };
    'files: for rel in files.iter().take(max_files) {
        if cancelled() {
            break;
        }
        scanned += 1;
        on_progress(
            SearchProgress {
                scanned,
                total,
                files: file_set.len(),
                truncated,
            },
            &hits,
        );
        let text: String = if let Some(text) = open.get(rel) {
            text.clone()
        } else {
            let abs = root.join(rel);
            let Ok(meta) = std::fs::metadata(&abs) else { continue };
            if !meta.is_file() || meta.len() > SEARCH_MAX_FILE_BYTES {
                continue;
            }
            let Ok(bytes) = std::fs::read(&abs) else { continue };
            let Ok(text) = String::from_utf8(bytes) else { continue };
            text
        };
        let matches = match find_matches_with(&text, query, opts) {
            Ok(m) => m,
            Err(e) => {
                return SearchOutcome { hits: Vec::new(), files: 0, truncated: false, error: Some(e) };
            }
        };
        if matches.is_empty() {
            continue;
        }
        for (start, end) in matches {
            if cancelled() {
                break 'files;
            }
            if hits.len() >= max_hits {
                truncated = true;
                break 'files;
            }
            let line = text[..start].bytes().filter(|b| *b == b'\n').count() + 1;
            let line_start = text[..start].rfind('\n').map(|p| p + 1).unwrap_or(0);
            let line_end = text[start..].find('\n').map(|p| start + p).unwrap_or(text.len());
            let preview: String = text[line_start..line_end].trim().chars().take(140).collect();
            file_set.insert(rel.clone());
            hits.push(SearchHit { rel: rel.clone(), line, start, end, preview });
        }
    }
    if !cancelled() {
        on_progress(
            SearchProgress {
                scanned,
                total,
                files: file_set.len(),
                truncated,
            },
            &hits,
        );
    }
    SearchOutcome { hits, files: file_set.len(), truncated, error: None }
}

/// Replaces all regex matches in `text` using capture-aware `$n` expansion.
pub fn replace_all_regex(
    text: &str,
    query: &str,
    opts: MatchOpts,
    template: &str,
) -> Result<String, String> {
    let Some(re) = compile_query(query, opts)? else {
        return Ok(text.to_string());
    };
    let mut out = String::with_capacity(text.len());
    let mut last = 0usize;
    for caps in re.captures_iter(text) {
        let Some(m) = caps.get(0) else { continue };
        if opts.whole_word && m.start() < m.end() && !match_passes_word(text, m.start(), m.end()) {
            continue;
        }
        out.push_str(&text[last..m.start()]);
        caps.expand(template, &mut out);
        last = m.end();
    }
    out.push_str(&text[last..]);
    Ok(out)
}

fn replace_all_matches(
    text: &str,
    query: &str,
    opts: MatchOpts,
    template: &str,
    matches: &[(usize, usize)],
) -> Result<String, String> {
    if opts.regex {
        return replace_all_regex(text, query, opts, template);
    }
    let mut out = String::with_capacity(text.len());
    let mut last = 0usize;
    for &(start, end) in matches {
        if start < last || end > text.len() {
            continue;
        }
        out.push_str(&text[last..start]);
        out.push_str(template);
        last = end;
    }
    out.push_str(&text[last..]);
    Ok(out)
}

const REPLACE_JOURNAL_MAGIC: &[u8] = b"TINTA-WREPLACE-1\n";

fn write_replace_stacks<W: Write>(
    writer: &mut W,
    undo: &[WorkspaceReplaceUndo],
    redo: &[WorkspaceReplaceUndo],
) -> std::io::Result<()> {
    writer.write_all(REPLACE_JOURNAL_MAGIC)?;
    for stack in [undo, redo] {
        if stack.len() > 100 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "journal stack too deep",
            ));
        }
        writer.write_all(&(stack.len() as u32).to_le_bytes())?;
        for group in stack {
            if group.entries.len() > 10_000 {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "journal group too large",
                ));
            }
            writer.write_all(&(group.entries.len() as u32).to_le_bytes())?;
            for entry in &group.entries {
                for text in [&entry.rel, &entry.before, &entry.after] {
                    writer.write_all(&(text.len() as u64).to_le_bytes())?;
                    writer.write_all(text.as_bytes())?;
                }
                writer.write_all(&(entry.count as u32).to_le_bytes())?;
                writer.write_all(&[u8::from(entry.was_open)])?;
            }
        }
    }
    Ok(())
}

struct JournalReader<R: Read> {
    inner: R,
    remaining: u64,
}

impl<R: Read> JournalReader<R> {
    fn read_exact(&mut self, buf: &mut [u8]) -> Option<()> {
        if (buf.len() as u64) > self.remaining {
            return None;
        }
        self.inner.read_exact(buf).ok()?;
        self.remaining -= buf.len() as u64;
        Some(())
    }

    fn read_u32(&mut self) -> Option<u32> {
        let mut buf = [0u8; 4];
        self.read_exact(&mut buf)?;
        Some(u32::from_le_bytes(buf))
    }

    fn read_u64(&mut self) -> Option<u64> {
        let mut buf = [0u8; 8];
        self.read_exact(&mut buf)?;
        Some(u64::from_le_bytes(buf))
    }

    fn read_str(&mut self) -> Option<String> {
        let len = self.read_u64()?;
        if len > self.remaining {
            return None;
        }
        let len = usize::try_from(len).ok()?;
        let mut bytes = vec![0u8; len];
        self.read_exact(&mut bytes)?;
        Some(String::from_utf8_lossy(&bytes).into_owned())
    }

    fn read_stack(&mut self) -> Option<Vec<WorkspaceReplaceUndo>> {
        let groups = self.read_u32()? as usize;
        if groups > 100 {
            return None;
        }
        let mut stack = Vec::with_capacity(groups);
        for _ in 0..groups {
            let entries = self.read_u32()? as usize;
            if entries > 10_000 {
                return None;
            }
            let mut group = Vec::with_capacity(entries);
            for _ in 0..entries {
                let rel = self.read_str()?;
                let before = self.read_str()?;
                let after = self.read_str()?;
                let count = self.read_u32()? as usize;
                let mut open = [0u8; 1];
                self.read_exact(&mut open)?;
                if open[0] > 1 || rel.is_empty() {
                    return None;
                }
                group.push(WorkspaceReplaceEntry {
                    rel,
                    before,
                    after,
                    count,
                    was_open: open[0] == 1,
                });
            }
            stack.push(WorkspaceReplaceUndo { entries: group });
        }
        Some(stack)
    }
}

fn read_replace_stacks<R: Read>(
    reader: &mut R,
    total_len: u64,
) -> Option<(Vec<WorkspaceReplaceUndo>, Vec<WorkspaceReplaceUndo>)> {
    let mut jr = JournalReader { inner: reader, remaining: total_len };
    let mut magic = vec![0u8; REPLACE_JOURNAL_MAGIC.len()];
    jr.read_exact(&mut magic)?;
    if magic != REPLACE_JOURNAL_MAGIC {
        return None;
    }
    let undo = jr.read_stack()?;
    let redo = jr.read_stack()?;
    if jr.remaining != 0 {
        return None;
    }
    Some((undo, redo))
}

fn replacement_text_for_match(
    text: &str,
    query: &str,
    opts: MatchOpts,
    template: &str,
    start: usize,
    end: usize,
) -> Option<String> {
    if !opts.regex {
        if opts.whole_word && !match_passes_word(text, start, end) {
            return None;
        }
        return Some(template.to_string());
    }
    let re = compile_query(query, opts).ok()??;
    for caps in re.captures_iter(text) {
        let Some(m) = caps.get(0) else { continue };
        if m.start() == start && m.end() == end {
            if opts.whole_word && m.start() < m.end() && !match_passes_word(text, m.start(), m.end()) {
                continue;
            }
            let mut out = String::new();
            caps.expand(template, &mut out);
            return Some(out);
        }
        if m.start() > start {
            break;
        }
    }
    None
}

/// Computes and applies workspace replace edits. Closed files are written on the calling worker;
/// open buffers are returned as entries for the UI thread so each buffer stays a single undo step.
fn run_workspace_replace_job(
    root: &Path,
    files: &[String],
    open: &std::collections::BTreeMap<String, String>,
    query: &str,
    opts: MatchOpts,
    template: &str,
) -> WorkspaceReplaceDone {
    let mut entries: Vec<WorkspaceReplaceEntry> = Vec::new();
    let mut failures = 0usize;
    for rel in files {
        if let Some(text) = open.get(rel) {
            let Ok(matches) = find_matches_with(text, query, opts) else { continue };
            if matches.is_empty() {
                continue;
            }
            let Ok(new_text) = replace_all_matches(text, query, opts, template, &matches) else {
                continue;
            };
            if new_text != *text {
                entries.push(WorkspaceReplaceEntry {
                    rel: rel.clone(),
                    before: text.clone(),
                    after: new_text,
                    count: matches.len(),
                    was_open: true,
                });
            }
        } else {
            let abs = root.join(rel);
            let Ok(meta) = std::fs::metadata(&abs) else {
                failures += 1;
                continue;
            };
            if !meta.is_file() || meta.len() > SEARCH_MAX_FILE_BYTES {
                continue;
            }
            let Ok(bytes) = std::fs::read(&abs) else {
                failures += 1;
                continue;
            };
            let Ok(text) = String::from_utf8(bytes) else {
                failures += 1;
                continue;
            };
            let Ok(matches) = find_matches_with(&text, query, opts) else { continue };
            if matches.is_empty() {
                continue;
            }
            let Ok(new_text) = replace_all_matches(&text, query, opts, template, &matches) else {
                continue;
            };
            if new_text == text {
                continue;
            }
            if std::fs::write(&abs, &new_text).is_ok() {
                entries.push(WorkspaceReplaceEntry {
                    rel: rel.clone(),
                    before: text,
                    after: new_text,
                    count: matches.len(),
                    was_open: false,
                });
            } else {
                failures += 1;
            }
        }
    }
    WorkspaceReplaceDone { entries, failures }
}

/// Validates a git branch name before it is passed to `git checkout -b`.
pub fn normalize_branch(input: &str) -> Result<String, String> {
    let name = input.trim();
    if name.is_empty() {
        return Err("Enter a branch name".into());
    }
    if name.starts_with('-') || name.starts_with('/') || name.ends_with('/') || name.ends_with('.') {
        return Err("Invalid branch name".into());
    }
    if name == "HEAD" || name == "@" || name.contains("..") || name.contains("@{") || name.contains("//") {
        return Err("Invalid branch name".into());
    }
    if name.ends_with(".lock") || name.split('/').any(|p| p.is_empty() || p.starts_with('.')) {
        return Err("Invalid branch name".into());
    }
    if name.chars().any(|c| c.is_whitespace() || c.is_control() || "~^:?*[\\".contains(c)) {
        return Err("Branch names cannot contain spaces or ~ ^ : ? * [ \\".into());
    }
    Ok(name.to_string())
}

/// Parses space-separated Git push options supplied without `-o` / `--push-option`.
pub fn normalize_push_options(input: &str) -> Result<Vec<String>, String> {
    let mut out: Vec<String> = Vec::new();
    for raw in input.split_whitespace() {
        if raw.starts_with('-') {
            return Err("Enter push options without -o, for example ci.skip".into());
        }
        if raw.chars().any(|c| c.is_control()) {
            return Err("Push options cannot contain control characters".into());
        }
        if raw.len() > 512 {
            return Err("Push option is too long (max 512 characters)".into());
        }
        out.push(raw.to_string());
        if out.len() > 32 {
            return Err("Too many push options (max 32)".into());
        }
    }
    Ok(out)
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
        PaletteKind::Branches
        | PaletteKind::RebaseInteractive
        | PaletteKind::RenameBranch
        | PaletteKind::DeleteBranch => {
            let qt = q.trim().to_lowercase();
            s.branches
                .iter()
                .filter(|b| match p.kind {
                    PaletteKind::DeleteBranch => !b.current && !b.remote,
                    PaletteKind::RenameBranch => !b.remote,
                    PaletteKind::RebaseInteractive => !b.current,
                    _ => true,
                })
                .filter(|b| {
                    qt.is_empty()
                        || qt
                            .split_whitespace()
                            .all(|tok| b.name.to_lowercase().contains(tok))
                })
                .map(|b| PaletteRow::Branch {
                    name: b.name.clone(),
                    current: b.current,
                    remote: b.remote,
                })
                .collect()
        }
        PaletteKind::PullMode => {
            let qt = q.trim().to_lowercase();
            PullMode::ALL
                .iter()
                .filter(|mode| {
                    qt.is_empty()
                        || qt.split_whitespace().all(|tok| {
                            format!("{} {}", mode.label(), mode.key()).to_lowercase().contains(tok)
                        })
                })
                .map(|&mode| PaletteRow::PullMode { mode, current: mode == s.pull_mode })
                .collect()
        }
        PaletteKind::Symbols => {
            let mut scored: Vec<(i32, DocumentSymbol)> = s
                .symbols
                .iter()
                .filter_map(|sym| {
                    let hay = format!("{} {}", sym.kind.label(), sym.name);
                    fuzzy_score(q, &hay).map(|score| (score, sym.clone()))
                })
                .collect();
            scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.line.cmp(&b.1.line)));
            scored.into_iter().map(|(_, sym)| PaletteRow::Symbol(sym)).collect()
        }
        PaletteKind::Locations => {
            let qt = q.trim();
            s.locations
                .iter()
                .enumerate()
                .filter_map(|(index, loc)| {
                    let hay = format!(
                        "{}:{}:{} {}",
                        loc.rel,
                        loc.line + 1,
                        loc.col + 1,
                        loc.preview
                    );
                    if qt.is_empty() || fuzzy_score(qt, &hay).is_some() {
                        Some(PaletteRow::Location {
                            rel: loc.rel.clone(),
                            line: loc.line,
                            col: loc.col,
                            preview: loc.preview.clone(),
                        })
                    } else {
                        let _ = index;
                        None
                    }
                })
                .collect()
        }
        PaletteKind::OpenTabs => {
            let qt = q.trim();
            let active = s.group_active(s.active_group);
            s.group_tabs(s.active_group)
                .iter()
                .enumerate()
                .filter(|(_, tab)| {
                    qt.is_empty()
                        || qt
                            .split_whitespace()
                            .all(|tok| tab.rel.to_lowercase().contains(&tok.to_lowercase()))
                })
                .map(|(index, tab)| PaletteRow::Tab {
                    rel: tab.rel.clone(),
                    index,
                    current: index == active,
                })
                .collect()
        }
        PaletteKind::QuickFixes => {
            let qt = q.trim();
            s.quick_fixes
                .iter()
                .enumerate()
                .filter_map(|(index, action)| {
                    if qt.is_empty()
                        || fuzzy_score(qt, &action.title).is_some()
                        || action
                            .kind
                            .as_deref()
                            .is_some_and(|k| k.to_lowercase().contains(&qt.to_lowercase()))
                    {
                        Some(PaletteRow::QuickFix {
                            index,
                            title: action.title.clone(),
                            preferred: action.preferred,
                        })
                    } else {
                        None
                    }
                })
                .collect()
        }
        PaletteKind::Recent => {
            let qt = q.trim().to_lowercase();
            let matches = |path: &str| {
                qt.is_empty()
                    || qt
                        .split_whitespace()
                        .all(|tok| path.to_lowercase().contains(tok))
            };
            let mut rows: Vec<PaletteRow> = Vec::new();
            for path in &s.recent_files {
                if matches(path) {
                    rows.push(PaletteRow::RecentFile { path: path.clone() });
                }
            }
            for path in &s.recent_folders {
                if matches(path) {
                    rows.push(PaletteRow::RecentFolder { path: path.clone() });
                }
            }
            rows
        }
        PaletteKind::WorkspaceSymbols => {
            let qt = q.trim();
            if qt.is_empty() {
                return s
                    .workspace_symbols
                    .iter()
                    .take(100)
                    .map(|hit| PaletteRow::WorkspaceSymbol {
                        rel: hit.rel.clone(),
                        symbol: hit.symbol.clone(),
                    })
                    .collect();
            }
            let mut scored: Vec<(i32, &WorkspaceSymbolHit)> = s
                .workspace_symbols
                .iter()
                .filter_map(|hit| {
                    let sym = &hit.symbol;
                    let hay = format!("{} {} {}", sym.kind.label(), sym.name, hit.rel);
                    fuzzy_score(qt, &hay).map(|score| (score, hit))
                })
                .collect();
            scored.sort_by(|a, b| {
                b.0.cmp(&a.0)
                    .then(a.1.rel.cmp(&b.1.rel))
                    .then(a.1.symbol.line.cmp(&b.1.symbol.line))
                    .then(a.1.symbol.name.cmp(&b.1.symbol.name))
            });
            scored
                .into_iter()
                .take(100)
                .map(|(_, hit)| PaletteRow::WorkspaceSymbol {
                    rel: hit.rel.clone(),
                    symbol: hit.symbol.clone(),
                })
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
        Key::PageDown => {
            let n = palette_rows(s).len();
            if let Some(p) = &mut s.palette {
                if n > 0 {
                    p.sel = (p.sel + 10).min(n - 1);
                }
            }
            true
        }
        Key::PageUp => {
            if let Some(p) = &mut s.palette {
                p.sel = p.sel.saturating_sub(10);
            }
            true
        }
        Key::Home => {
            if let Some(p) = &mut s.palette {
                p.sel = 0;
            }
            true
        }
        Key::End => {
            let n = palette_rows(s).len();
            if let Some(p) = &mut s.palette {
                if n > 0 {
                    p.sel = n - 1;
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
    let rows = palette_rows(s);
    let sel = p.sel.min(rows.len().saturating_sub(1));
    let Some(row) = rows.get(sel).cloned() else {
        s.close_palette(tx);
        return;
    };
    run_palette_row(s, row, tx);
}

pub fn run_palette_row(s: &mut App, row: PaletteRow, tx: &mut Tx) {
    let palette_kind = s.palette.as_ref().map(|p| p.kind);
    s.palette = None;
    match row {
        PaletteRow::File { rel } => {
            s.open_file(&rel);
            s.focus_editor(tx);
        }
        PaletteRow::Symbol(symbol) => {
            s.go_to_symbol(symbol, tx);
        }
        PaletteRow::WorkspaceSymbol { rel, symbol } => {
            s.go_to_workspace_symbol(rel, symbol, tx);
        }
        PaletteRow::Location { rel, line, col, .. } => {
            s.go_to_location(&rel, line, col, tx);
        }
        PaletteRow::Tab { index, .. } => {
            s.activate_tab_in(s.active_group, index);
            if s.tabs.get(s.active).is_some() {
                s.focus_editor(tx);
            }
        }
        PaletteRow::QuickFix { index, .. } => {
            s.apply_quick_fix(index, tx);
        }
        PaletteRow::RecentFile { path } => {
            s.open_recent_file(&path, tx);
        }
        PaletteRow::RecentFolder { path } => {
            s.open_recent_folder(&path);
        }
        PaletteRow::Branch { name, remote, .. } => match palette_kind {
            Some(PaletteKind::RenameBranch) => s.open_rename_branch_prompt(name, tx),
            Some(PaletteKind::DeleteBranch) => s.open_delete_branch_prompt(name, tx),
            Some(PaletteKind::RebaseInteractive) => {
                if s.start_interactive_rebase(&name) {
                    s.maybe_open_pending_rebase_todo(tx);
                }
            }
            _ => {
                s.checkout_branch_target(&name, remote);
                if s.tabs.get(s.active).is_some() {
                    s.focus_editor(tx);
                }
            }
        },
        PaletteRow::PullMode { mode, .. } => {
            s.set_pull_mode(mode);
            if s.tabs.get(s.active).is_some() && !s.show_changes {
                s.focus_editor(tx);
            }
        }
        PaletteRow::Command { id, .. } => match id {
            "open-file" => s.open_palette(PaletteKind::Files, tx),
            "new-window" => s.open_new_window(None),
            "new-window-file" => s.open_active_in_new_window(),
            "find" => s.open_find(tx),
            "replace" => s.open_replace(tx),
            "goto-line" => s.open_goto_line_prompt(tx),
            "go-to-symbol" => s.open_symbol_palette(tx),
            "workspace-symbol" => s.open_workspace_symbol_palette(tx),
            "trigger-completion" => {
                if s.open_completion(tx) {
                    s.focus_editor(tx);
                }
            }
            "show-hover" => {
                s.show_hover_at_caret(tx);
            }
            "quick-fix" => {
                s.request_quick_fix(tx);
            }
            "format-document" => {
                s.format_document(tx);
            }
            "next-problem" => {
                s.jump_diagnostic(1, tx);
            }
            "previous-problem" => {
                s.jump_diagnostic(-1, tx);
            }
            "show-problems" => s.open_problems(tx),
            "rename-symbol" => s.open_rename_symbol_prompt(tx),
            "search" => s.focus_search(tx),
            "focus-explorer" => {
                s.sidebar_open = true;
                s.sidebar_tab = SidebarTab::Files;
                s.tree_menu = None;
                s.mark_settings_dirty();
                tx.focus_when_shown("files-filter", true);
            }
            "new-file" => s.open_new_file_prompt(None, tx),
            "new-folder" => s.open_new_folder_prompt(None, tx),
            "open-folder" => s.open_open_folder_prompt(tx),
            "open-folder-picker" => {
                s.open_folder_picker();
            }
            "open-file-picker" => {
                s.open_file_picker();
            }
            "open-recent" => s.open_palette(PaletteKind::Recent, tx),
            "clear-recent" => s.clear_recent(),
            "reveal-file" => s.reveal_active_in_file_manager(),
            "copy-path" => s.copy_active_path(true, tx),
            "copy-relative-path" => s.copy_active_path(false, tx),
            "rename" => {
                if s.sidebar_open
                    && s.sidebar_tab == SidebarTab::Files
                    && s.tree.cursor().is_some()
                {
                    if let Some(id) = s.tree.cursor().map(str::to_string) {
                        s.begin_tree_rename(&id);
                    }
                } else {
                    match s.target_path() {
                        Some(path) => s.open_rename_prompt(path, tx),
                        None => s.set_status("Select a file or folder to rename"),
                    }
                }
            }
            "duplicate" => match s.target_path() {
                Some(path) => {
                    s.duplicate_tree_entry(&path, tx);
                }
                None => s.set_status("Select a file or folder to duplicate"),
            },
            "delete" => match s.target_path() {
                Some(path) => s.open_delete_prompt(path, tx),
                None => s.set_status("Select a file or folder to delete"),
            },
            "save" => {
                s.save_active();
                s.focus_editor(tx);
            }
            "save-as" => s.open_save_as_prompt(tx),
            "save-all" => {
                s.save_all();
            }
            "toggle-auto-save" => s.toggle_auto_save(),
            "close-tab" => s.request_close_tab(s.active, tx),
            "close-other-tabs" => s.close_other_tabs(),
            "reopen-tab" => s.reopen_closed_tab(tx),
            "toggle-sidebar" => s.toggle_sidebar(),
            "toggle-split" => s.toggle_split_editor(),
            "next-tab" => {
                s.step_tab(1);
                if s.tabs.get(s.active).is_some() {
                    s.focus_editor(tx);
                }
            }
            "prev-tab" => {
                s.step_tab(-1);
                if s.tabs.get(s.active).is_some() {
                    s.focus_editor(tx);
                }
            }
            "open-tabs" => {
                s.open_tabs_palette(tx);
            }
            "move-tab-other-group" => s.move_active_to_other_group(tx),
            "focus-other-group" => s.focus_other_group(tx),
            "changes" => s.show_changes_view(),
            "view-source" => set_active_view(s, ViewMode::Source),
            "view-split" => set_active_view(s, ViewMode::Split),
            "view-preview" => set_active_view(s, ViewMode::Preview),
            "toggle-scroll-sync" => s.toggle_scroll_sync(),
            "toggle-word-wrap" => s.toggle_word_wrap(),
            "toggle-minimap" => s.toggle_minimap(),
            "add-next-occurrence" => {
                s.add_next_occurrence();
            }
            "add-caret-above" => {
                s.add_caret_above();
            }
            "add-caret-below" => {
                s.add_caret_below();
            }
            "go-definition" => {
                s.go_to_definition_at_caret(tx);
            }
            "go-type-definition" => {
                s.go_to_type_definition_at_caret(tx);
            }
            "go-implementation" => {
                s.go_to_implementation_at_caret(tx);
            }
            "go-declaration" => {
                s.go_to_declaration_at_caret(tx);
            }
            "nav-back" => {
                s.navigate_back(tx);
            }
            "nav-forward" => {
                s.navigate_forward(tx);
            }
            "find-references" => {
                s.find_references_at_caret(tx);
            }
            "toggle-comment" => {
                s.toggle_line_comment(tx);
            }
            "move-line-up" => {
                s.move_line_up(tx);
            }
            "move-line-down" => {
                s.move_line_down(tx);
            }
            "copy-line-up" => {
                s.copy_line_up(tx);
            }
            "copy-line-down" => {
                s.copy_line_down(tx);
            }
            "delete-line" => {
                s.delete_line(tx);
            }
            "fold-all" => s.fold_all(true),
            "unfold-all" => s.fold_all(false),
            "fold-at-cursor" => {
                s.fold_at_caret(true);
            }
            "unfold-at-cursor" => {
                s.fold_at_caret(false);
            }
            "toggle-indent-tabs" => s.toggle_indent_tabs(),
            "indent-width-2" => s.set_indent_width(2),
            "indent-width-4" => s.set_indent_width(4),
            "indent-width-8" => s.set_indent_width(8),
            "change-eol" => {
                s.toggle_line_endings(tx);
            }
            "undo-workspace-replace" => {
                s.undo_workspace_replace(tx);
            }
            "redo-workspace-replace" => {
                s.redo_workspace_replace(tx);
            }
            "replace-search-hit" => {
                s.replace_selected_search_hit(tx);
            }
            "organize-imports" => {
                s.organize_imports(tx);
            }
            "source-actions" => {
                s.source_actions(tx);
            }
            "search-limits-default" => s.set_search_limits(SEARCH_MAX_FILES, SEARCH_MAX_HITS, tx),
            "search-limits-extended" => s.set_search_limits(10_000, 1_000, tx),
            "search-limits-max" => s.set_search_limits(50_000, 5_000, tx),
            "toggle-theme" => {
                let dark_now = s.dark_override.unwrap_or_else(|| s.system_dark.get());
                s.toggle_theme(dark_now);
            }
            "git-checkout" => s.open_branches_palette(tx),
            "git-rebase-interactive" => s.open_rebase_palette(tx),
            "git-new-branch" => s.open_new_branch_prompt(tx),
            "git-rename-branch" => s.open_rename_branch_palette(tx),
            "git-delete-branch" => s.open_delete_branch_palette(tx),
            "git-fetch" => {
                s.fetch_remote();
            }
            "git-pull" => {
                s.pull_remote();
            }
            "git-pull-mode" => s.open_pull_mode_palette(tx),
            "git-continue" => {
                s.continue_git_operation();
            }
            "git-skip" => {
                s.request_skip_git_operation(tx);
            }
            "git-edit-todo" => {
                s.open_rebase_todo(tx);
            }
            "git-abort" => {
                s.abort_git_operation();
            }
            "git-push" => {
                s.push_remote();
            }
            "git-push-options" => {
                s.open_push_options_prompt(tx);
            }
            "git-history" => s.show_history_view(),
            "git-blame" => s.show_blame_view(),
            "git-stage-all" => s.stage_all(),
            "git-unstage-all" => s.unstage_all(),
            "git-commit" => {
                s.commit_staged();
            }
            "git-toggle-amend" => s.toggle_commit_amend(),
            "git-discard-all" => s.request_discard_all(tx),
            "font-inc" => s.adjust_font(1.0),
            "font-dec" => s.adjust_font(-1.0),
            "font-reset" => s.reset_font(),
            "reload" => s.refresh_all(),
            "reload-file" => s.reload_active(),
            "shortcuts" => {
                s.shortcuts_open = true;
            }
            _ => {}
        },
    }
}

fn set_active_view(s: &mut App, view: ViewMode) {
    if let Some(tab) = s.tabs.get_mut(s.active) {
        tab.view = view;
    }
    s.mark_settings_dirty();
}

// ---- global key handling ----

fn tree_has_focus(tx: &Tx) -> bool {
    tx.focused()
        .is_some_and(|k| k == "files" || k == "files-edit" || k == "files-filter" || k == "files-panel")
}

/// Quit guard: stops an interactive quit while unsaved buffers exist and offers
/// Save All / Don't Save / Cancel instead of silently dropping edits.
pub fn on_quit_request(s: &mut App, tx: &mut Tx) -> rune::QuitResponse {
    if s.demo || !s.any_tab_dirty() {
        s.flush_settings();
        return rune::QuitResponse::Quit;
    }
    open_save_guard_prompt(s, PromptKind::Quit, tx);
    rune::QuitResponse::Defer
}

/// Close guard: closing a window with unsaved buffers defers and asks Save All / Don't
/// Save / Cancel instead of dropping edits. Confirming closes only that window.
pub fn on_close_request(s: &mut App, tx: &mut Tx) -> rune::CloseResponse {
    if s.demo || !s.any_tab_dirty() {
        return rune::CloseResponse::Close;
    }
    open_save_guard_prompt(s, PromptKind::CloseWindow, tx);
    rune::CloseResponse::Defer
}

fn open_save_guard_prompt(s: &mut App, kind: PromptKind, tx: &mut Tx) {
    s.palette = None;
    s.tree_menu = None;
    s.tab_menu = None;
    s.shortcuts_open = false;
    s.prompt = Some(Prompt { kind, input: TextEdit::new(""), error: None });
    tx.focus_when_shown("prompt-card", true);
}

/// Ctrl+Space arrives as `Text(" ")`; Windows/Linux also set `mods.cmd` for Ctrl.
pub fn is_ctrl_space(ev: &KeyEvent) -> bool {
    let space = matches!(&ev.key, Key::Text(t) if t == " ") || matches!(ev.key, Key::Command(' '));
    space
        && ev.mods.ctrl
        && !ev.mods.alt
        && !ev.mods.shift
        && !ev.mods.logo
        && if cfg!(target_os = "macos") { !ev.mods.cmd } else { ev.mods.cmd }
}

pub fn on_key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if s.shortcuts_open {
        if matches!(ev.key, Key::Escape | Key::Enter) || ev.is_command('p') {
            s.shortcuts_open = false;
            if s.tabs.get(s.active).is_some() && !s.show_changes {
                s.focus_editor(tx);
            }
            return true;
        }
        return true;
    }
    if let Some(prompt) = &s.prompt {
        // Confirmation dialogs with no text field handle Enter globally; Escape closes any prompt
        // even if a click moved focus off the prompt input.
        if matches!(ev.key, Key::Escape) {
            return s.prompt_key(ev, tx);
        }
        if matches!(
            prompt.kind,
            PromptKind::Delete { .. }
                | PromptKind::Discard { .. }
                | PromptKind::DeleteBranch { .. }
                | PromptKind::ForceDeleteBranch { .. }
                | PromptKind::CloseTab { .. }
                | PromptKind::SkipOperation
                | PromptKind::Quit
                | PromptKind::CloseWindow
        ) && matches!(ev.key, Key::Enter)
        {
            return s.prompt_key(ev, tx);
        }
        return false;
    }
    if s.palette.is_some() {
        if matches!(ev.key, Key::Escape) {
            s.close_palette(tx);
            return true;
        }
        if ev.is_command('p') {
            let want = if ev.mods.shift { PaletteKind::Commands } else { PaletteKind::Files };
            if s.palette.as_ref().map(|p| p.kind) == Some(want) {
                s.close_palette(tx);
            } else {
                s.open_palette(want, tx);
            }
            return true;
        }
        return false;
    }
    if s.completion.is_some() {
        match &ev.key {
            Key::Up => {
                s.move_completion(-1);
                return true;
            }
            Key::Down => {
                s.move_completion(1);
                return true;
            }
            Key::Enter | Key::Tab if ev.mods.is_empty() => {
                if s.accept_completion() {
                    s.note_edit(tx);
                    return true;
                }
            }
            Key::Escape => {
                s.dismiss_completion();
                return true;
            }
            _ => {}
        }
    }
    if s.completion_due.is_some()
        && matches!(
            ev.key,
            Key::Escape | Key::Enter | Key::Tab | Key::Up | Key::Down | Key::Left | Key::Right
        )
    {
        s.cancel_auto_completion();
        if matches!(ev.key, Key::Escape) {
            return true;
        }
    }
    if matches!(ev.key, Key::Escape) && s.hover.is_some() {
        s.cancel_hover();
        return true;
    }
    if ev.is_command('p') {
        let kind = if ev.mods.shift { PaletteKind::Commands } else { PaletteKind::Files };
        s.open_palette(kind, tx);
        return true;
    }
    if matches!(ev.key, Key::Function(1)) && !ev.mods.alt {
        s.open_palette(PaletteKind::Commands, tx);
        return true;
    }
    if ev.is_command('o') && ev.mods.shift && !ev.mods.alt {
        s.open_symbol_palette(tx);
        return true;
    }
    if is_ctrl_space(ev) {
        s.open_completion(tx);
        return true;
    }
    if matches!(ev.key, Key::Tab) && ev.mods.ctrl && !ev.mods.alt {
        if s.step_tab(if ev.mods.shift { -1 } else { 1 }) && s.tabs.get(s.active).is_some() {
            s.focus_editor(tx);
        }
        return true;
    }
    if ev.is_command('i') && !ev.mods.alt && !ev.mods.shift {
        s.show_hover_at_caret(tx);
        return true;
    }
    if ev.is_command('.') && !ev.mods.alt && !ev.mods.shift {
        s.request_quick_fix(tx);
        return true;
    }
    if matches!(ev.key, Key::Function(8)) && !ev.mods.cmd && !ev.mods.alt {
        s.jump_diagnostic(if ev.mods.shift { -1 } else { 1 }, tx);
        return true;
    }
    if matches!(ev.key, Key::Function(12)) && !ev.mods.cmd && !ev.mods.alt {
        if ev.mods.shift {
            s.find_references_at_caret(tx);
        } else {
            s.go_to_definition_at_caret(tx);
        }
        return true;
    }
    if ev.is_command('m') && ev.mods.shift && !ev.mods.alt {
        s.open_problems(tx);
        return true;
    }
    // Format document: Shift+Option+F (macOS) / Shift+Alt+F (Windows/Linux).
    let is_f = match &ev.key {
        Key::Command(c) => c.eq_ignore_ascii_case(&'f'),
        Key::Text(t) => t.eq_ignore_ascii_case("f"),
        _ => false,
    };
    let format_chord = is_f
        && ev.mods.alt
        && ev.mods.shift
        && !ev.mods.ctrl
        && !ev.mods.logo
        && (ev.mods.cmd || matches!(&ev.key, Key::Text(_)));
    if format_chord {
        s.format_document(tx);
        return true;
    }
    // Find/replace family. Test replace before find because it carries the Alt modifier.
    if ev.is_command('f') {
        if ev.mods.shift {
            s.focus_search(tx);
        } else if ev.mods.alt {
            s.open_replace(tx);
        } else {
            s.open_find(tx);
        }
        return true;
    }
    if ev.is_command('e') && ev.mods.shift {
        s.sidebar_open = true;
        s.sidebar_tab = SidebarTab::Files;
        s.tree_menu = None;
        s.mark_settings_dirty();
        tx.focus_when_shown("files-filter", true);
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
    // File operations only target the tree when the tree itself owns focus; while typing in the
    // editor, F2 and Cmd+Backspace belong to the editor (rename symbol, delete to line start).
    let tree_focus = s.sidebar_open && s.sidebar_tab == SidebarTab::Files && tree_has_focus(tx);
    let editor_focus = tx.focus_within("editor") || tx.focus_within("editor-1");
    // Focus on an unrelated control (toolbar/status/sidebar buttons) must not make F2 or
    // Cmd+Backspace silently target the hidden active editor file. With no focus information at
    // all (startup/headless tests before first render), keep the active-file fallback.
    let unrelated_focus = tx.focused().is_some() && !tree_focus && !editor_focus;
    if matches!(ev.key, Key::Function(2)) && !ev.mods.cmd && !ev.mods.alt {
        if s.tree.editing().is_some() {
            return true;
        }
        if editor_focus {
            s.open_rename_symbol_prompt(tx);
            return true;
        }
        if unrelated_focus {
            return false;
        }
        if tree_focus {
            match s.target_path() {
                Some(path) => {
                    s.begin_tree_rename(&path);
                }
                None => s.set_status("Select a file or folder to rename"),
            }
            return true;
        }
        match s.target_path().or_else(|| s.active_rel()) {
            Some(path) => {
                s.open_rename_prompt(path, tx);
            }
            None => s.set_status("Select a file or folder to rename"),
        }
        return true;
    }
    if ev.mods.cmd && matches!(ev.key, Key::Backspace) && !editor_focus {
        if unrelated_focus {
            return false;
        }
        match s.target_path().or_else(|| s.active_rel()) {
            Some(path) => s.open_delete_prompt(path, tx),
            None => s.set_status("Select a file or folder to delete"),
        }
        return true;
    }
    if ev.is_command('s') {
        if ev.mods.shift {
            s.open_save_as_prompt(tx);
        } else if ev.mods.alt {
            s.save_all();
        } else {
            s.save_active();
        }
        return true;
    }
    if ev.is_command('w') {
        if !s.show_changes {
            s.request_close_tab(s.active, tx);
        }
        return true;
    }
    if ev.is_command('t') && ev.mods.shift {
        s.reopen_closed_tab(tx);
        return true;
    }
    if ev.is_command('t') && !ev.mods.shift && !ev.mods.alt {
        s.open_workspace_symbol_palette(tx);
        return true;
    }
    if ev.is_command('b') {
        s.toggle_sidebar();
        return true;
    }
    let nav_back_key = if cfg!(target_os = "macos") {
        ev.mods.ctrl
            && !ev.mods.cmd
            && !ev.mods.alt
            && !ev.mods.shift
            && ev.is_command('-')
    } else {
        ev.mods.alt
            && !ev.mods.cmd
            && !ev.mods.ctrl
            && !ev.mods.shift
            && matches!(ev.key, Key::Left)
    };
    let nav_forward_key = if cfg!(target_os = "macos") {
        ev.mods.ctrl
            && !ev.mods.cmd
            && !ev.mods.alt
            && ev.mods.shift
            && (ev.is_command('-') || ev.is_command('_'))
    } else {
        ev.mods.alt
            && !ev.mods.cmd
            && !ev.mods.ctrl
            && !ev.mods.shift
            && matches!(ev.key, Key::Right)
    };
    if nav_back_key {
        s.navigate_back(tx);
        return true;
    }
    if nav_forward_key {
        s.navigate_forward(tx);
        return true;
    }
    if ev.is_command('[') && ev.mods.alt {
        s.fold_at_caret(true);
        return true;
    }
    if ev.is_command(']') && ev.mods.alt {
        s.fold_at_caret(false);
        return true;
    }
    if ev.is_command('\\') && !ev.mods.shift && !ev.mods.alt {
        s.toggle_split_editor();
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
    // Go to line: Ctrl+G on macOS (⌘G is reserved for future find-next), primary+G elsewhere.
    let goto_line = if cfg!(target_os = "macos") {
        matches!(ev.key, Key::Command('g')) && ev.mods.ctrl && !ev.mods.cmd
    } else {
        ev.is_command('g') && !ev.mods.shift
    };
    if goto_line {
        s.open_goto_line_prompt(tx);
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
    if matches!(ev.key, Key::Escape)
        && s.search_pending
        && s.sidebar_open
        && s.sidebar_tab == SidebarTab::Search
    {
        s.cancel_search(tx);
        return true;
    }
    if s.show_history && s.git_pane_tab == GitPaneTab::History && s.history_diff.key(ev, tx) {
        return true;
    }
    if matches!(ev.key, Key::Escape) && s.show_history {
        s.close_history_view();
        return true;
    }
    if let Key::Command(c) = &ev.key {
        if let Some(d) = c.to_digit(10) {
            if d >= 1 && !ev.mods.shift {
                let idx = (d as usize) - 1;
                if idx < s.tabs.len() {
                    s.activate_tab(idx);
                    s.focus_editor(tx);
                    return true;
                }
            }
        }
    }
    if s.show_changes && matches!(ev.key, Key::Escape) && s.change_filter.is_some() {
        s.show_changes_view();
        return true;
    }
    if s.show_changes && s.diff.key(ev, tx) {
        return true;
    }
    false
}

/// Called from the app poll with the seconds since the last poll.
pub fn poll(s: &mut App, dt: f64, tx: &mut Tx) -> bool {
    let mut changed = false;
    s.git_poll_acc += dt.max(0.0);
    if s.drain_git_info_results() {
        tx.instant();
        changed = true;
    }
    if s.drain_picker_results() {
        tx.instant();
        changed = true;
    }
    if s.drain_workspace_replace(tx) {
        tx.instant();
        changed = true;
    }
    if s.drain_lsp_events(tx) {
        tx.instant();
        changed = true;
    }
    if s.drain_blame_results() {
        tx.instant();
        changed = true;
    }
    if s.drain_git_results() {
        tx.instant();
        changed = true;
    }
    if s.maybe_open_pending_rebase_todo(tx) {
        tx.instant();
        changed = true;
    }
    if s.poll_reveal_tab(tx) {
        changed = true;
    }
    // Background workspace search + symbol indexing: deliver matching generations only.
    if s.drain_search_results() {
        tx.instant();
        changed = true;
    }
    if s.drain_workspace_symbol_results() {
        tx.instant();
        changed = true;
    }
    // Async Markdown math and image decoding wake-ups.
    if s.math.changed() {
        s.math_updates += 1;
        changed = true;
    }
    if s.image_store.changed() {
        s.image_updates += 1;
        changed = true;
    }
    let now = tx.clock();
    if s.poll_auto_save(now, tx) {
        changed = true;
    }
    if s.poll_auto_completion(now, tx) {
        tx.instant();
        changed = true;
    }
    if s.search_due.is_some_and(|due| now + 1e-9 >= due) {
        s.search_due = None;
        s.spawn_search_job();
        changed = true;
    }
    if let Some((g, old_scroll)) = s
        .hover
        .as_ref()
        .filter(|h| !h.sticky)
        .map(|h| (h.group, h.scroll_offset))
    {
        let scrolled = s.active_tab_in(g).is_none_or(|t| {
            let cur = t.layout.scroll_offset();
            (cur[0] - old_scroll[0]).abs() > 0.5 || (cur[1] - old_scroll[1]).abs() > 0.5
        });
        if scrolled {
            s.hover = None;
            s.hover_hide_due = None;
            s.hover_pointer_on_popup = false;
            changed = true;
        }
    }
    if let Some((due, g, rel, anchor)) = s.hover_due.clone() {
        if now + 1e-9 >= due {
            s.hover_due = None;
            // If layout/scroll moved under a resting pointer, do not open a card at a stale byte.
            if s.hover_pointer_pos
                .is_some_and(|(pg, px, py)| pg == g && s.hover_byte_at_window_point(g, px, py) == Some(anchor))
            {
                s.show_pointer_hover(g, &rel, anchor);
            }
            changed = true;
        }
    }
    if s.hover_hide_due.is_some_and(|due| now + 1e-9 >= due) {
        s.hover_hide_due = None;
        if s.hover.as_ref().is_some_and(|h| !h.sticky) {
            s.hover = None;
            s.hover_pointer_on_popup = false;
            changed = true;
        }
    }
    // Reset scroll state when the active tab in a group changed so each tab restores its own
    // scroll position before sync runs.
    s.poll_active_tab_scroll();
    // Per-frame work: keep Markdown split scroll positions in sync and the completion popup
    // consistent with caret moves/clicks that do not fire an editor change.
    if s.poll_scroll_sync(tx) {
        changed = true;
    }
    if s.poll_minimap_scroll() {
        changed = true;
    }
    if s.poll_restore_scroll(tx) {
        changed = true;
    }
    if s.sync_completion() {
        changed = true;
    }
    if s.sync_signature_help() {
        changed = true;
    }
    s.poll_acc += dt.max(0.0);
    if s.poll_acc < 1.0 {
        return changed;
    }
    s.poll_acc = 0.0;
    if s.flush_settings() {
        changed = true;
    }
    // Poll is also the only guaranteed clock tick for the logical-clock search debounce.
    if s.search_due.is_some_and(|due| tx.clock() + 1e-9 >= due) {
        s.search_due = None;
        s.spawn_search_job();
        changed = true;
    }
    if let Some((_, at)) = &s.status {
        if at.elapsed().as_secs_f32() > STATUS_TTL_SECS {
            s.status = None;
            changed = true;
        }
    }
    if s.demo {
        return changed;
    }
    // Do not inspect intermediate worktree/index state while a mutating Git job is running.
    if s.git_busy.is_some() {
        return changed;
    }
    // Pick up external edits (an agent, a terminal) without disturbing dirty tabs.
    let mut reloaded = 0usize;
    let mut reloaded_rels: Vec<String> = Vec::new();
    let mut conflicts = 0usize;
    let mut deleted = 0usize;
    let root = s.root.clone();
    let tabs_iter = s
        .tabs
        .iter_mut()
        .chain(s.right.iter_mut().flat_map(|r| r.tabs.iter_mut()));
    for tab in tabs_iter {
        let abs = root.join(&tab.rel);
        let m = std::fs::metadata(&abs).ok().and_then(|m| m.modified().ok());
        if m == tab.mtime {
            if m.is_none() && !tab.disk_conflict {
                tab.disk_conflict = true;
            }
            continue;
        }
        if tab.dirty() {
            if !tab.disk_conflict {
                tab.disk_conflict = true;
                conflicts += 1;
            }
            continue;
        }
        match m {
            None => {
                tab.mtime = None;
                tab.disk_conflict = true;
                deleted += 1;
            }
            Some(_) => match read_text_bounded(&abs) {
                Ok(text) => {
                    tab.mtime = m;
                    tab.disk_conflict = false;
                    if text != tab.saved {
                        replace_text_preserving_carets(&mut tab.edit, text.clone());
                        tab.saved = text;
                        reloaded += 1;
                        reloaded_rels.push(tab.rel.clone());
                    }
                }
                Err(_) => {
                    tab.mtime = m;
                    if !tab.disk_conflict {
                        tab.disk_conflict = true;
                        conflicts += 1;
                    }
                }
            },
        }
    }
    if reloaded > 0 {
        s.recompute_all_folds();
        for rel in &reloaded_rels {
            s.lsp_sync_rel(rel);
        }
        s.sync_find_after_edit();
        s.invalidate_workspace_symbols();
        s.set_status(format!("Reloaded {reloaded} changed file(s) from disk"));
        changed = true;
    }
    if conflicts > 0 {
        s.set_status(format!(
            "{conflicts} unsaved file{} also changed on disk — saving will overwrite it",
            if conflicts == 1 { "" } else { "s" }
        ));
        changed = true;
    } else if deleted > 0 {
        s.set_status(format!("{deleted} open file{} deleted on disk", if deleted == 1 { "" } else { "s" }));
        changed = true;
    }
    if s.git_poll_acc >= GIT_POLL_INTERVAL_SECS {
        s.git_poll_acc = 0.0;
        if s.git_sig_update() {
            changed = true;
        }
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
    fn line_comment_toggle_supports_languages_blocks_html_and_undo() {
        let dir = temp_repo("line-comment");
        std::fs::write(
            dir.join("main.rs"),
            "fn main() {\n    let a = 1;\n    let b = 2;\n}\n",
        )
        .unwrap();
        let mut app = App::load(dir.clone(), Some("main.rs".to_string()));
        let mut tx = Tx::default();
        let original = app.tabs[app.active].edit.text.clone();
        let start = original.find("    let a").unwrap();
        let end = original.find("    let b").unwrap() + "    let b = 2;".len();
        app.tabs[app.active].edit.set_selection(start, end);
        assert!(app.toggle_line_comment(&mut tx));
        let commented = "fn main() {\n    // let a = 1;\n    // let b = 2;\n}\n";
        assert_eq!(app.tabs[app.active].edit.text, commented);
        assert!(app.toggle_line_comment(&mut tx));
        assert_eq!(app.tabs[app.active].edit.text, original, "toggle back restores exact text");
        // A toggle is one undo group.
        assert!(app.toggle_line_comment(&mut tx));
        assert_eq!(app.tabs[app.active].edit.text, commented);
        app.tabs[app.active].edit.undo();
        assert_eq!(app.tabs[app.active].edit.text, original, "undo reverts the whole toggle");

        // Python uses #, and a single caret comments the current line.
        std::fs::write(dir.join("main.py"), "print(1)\n").unwrap();
        app.open_file("main.py");
        app.tabs[app.active].edit.set_caret(0);
        assert!(app.toggle_line_comment(&mut tx));
        assert_eq!(app.tabs[app.active].edit.text, "# print(1)\n");
        assert!(app.toggle_line_comment(&mut tx));
        assert_eq!(app.tabs[app.active].edit.text, "print(1)\n");

        // JSONC shares the // line comment style.
        std::fs::write(dir.join("config.jsonc"), "{\"a\": 1}\n").unwrap();
        app.open_file("config.jsonc");
        app.tabs[app.active].edit.set_caret(0);
        assert!(app.toggle_line_comment(&mut tx));
        assert_eq!(app.tabs[app.active].edit.text, "// {\"a\": 1}\n");
        assert!(app.toggle_line_comment(&mut tx));
        assert_eq!(app.tabs[app.active].edit.text, "{\"a\": 1}\n");

        // Markdown uses HTML comment markers and skips blank lines.
        std::fs::write(dir.join("doc.md"), "# Title\n\nBody\n").unwrap();
        app.open_file("doc.md");
        let len = app.tabs[app.active].edit.text.len();
        app.tabs[app.active].edit.set_selection(0, len);
        assert!(app.toggle_line_comment(&mut tx));
        assert_eq!(app.tabs[app.active].edit.text, "<!-- # Title -->\n\n<!-- Body -->\n");
        assert!(app.toggle_line_comment(&mut tx));
        assert_eq!(app.tabs[app.active].edit.text, "# Title\n\nBody\n");

        // Plain text has no comment syntax.
        std::fs::write(dir.join("notes.txt"), "hello\n").unwrap();
        app.open_file("notes.txt");
        assert!(!app.toggle_line_comment(&mut tx));
        assert!(app.status.as_ref().is_some_and(|(m, _)| m.contains("No line comment")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn move_copy_and_delete_lines_preserve_crlf_carets_and_multi_cursor() {
        let dir = temp_repo("line-ops");
        std::fs::write(dir.join("lines.txt"), "a\r\nb\r\nc\r\n").unwrap();
        let mut app = App::load(dir.clone(), Some("lines.txt".to_string()));
        let mut tx = Tx::default();
        let b_at = app.tabs[app.active].edit.text.find('b').unwrap();
        app.tabs[app.active].edit.set_caret(b_at);
        assert!(app.move_line_up(&mut tx));
        assert_eq!(app.tabs[app.active].edit.text, "b\r\na\r\nc\r\n");
        assert_eq!(line_col_at(&app.tabs[app.active].edit.text, app.tabs[app.active].edit.focus), (0, 0));
        assert!(app.move_line_down(&mut tx));
        assert_eq!(app.tabs[app.active].edit.text, "a\r\nb\r\nc\r\n");
        assert_eq!(line_col_at(&app.tabs[app.active].edit.text, app.tabs[app.active].edit.focus), (1, 0));
        assert!(app.move_line_down(&mut tx));
        assert_eq!(app.tabs[app.active].edit.text, "a\r\nc\r\nb\r\n");
        assert!(!app.move_line_down(&mut tx), "last line cannot move down");
        let line1 = app.tabs[app.active].edit.text.find("c").unwrap();
        app.tabs[app.active].edit.set_caret(line1);
        assert!(app.copy_line_down(&mut tx));
        assert_eq!(app.tabs[app.active].edit.text, "a\r\nc\r\nc\r\nb\r\n");
        assert_eq!(
            line_col_at(&app.tabs[app.active].edit.text, app.tabs[app.active].edit.focus),
            (2, 0),
            "caret follows copied line"
        );
        assert!(app.delete_line(&mut tx));
        assert_eq!(app.tabs[app.active].edit.text, "a\r\nc\r\nb\r\n");

        // Selection move, and copying the final line without a trailing newline.
        std::fs::write(dir.join("tail.txt"), "x\ny").unwrap();
        app.open_file("tail.txt");
        let y_at = app.tabs[app.active].edit.text.find('y').unwrap();
        app.tabs[app.active].edit.set_caret(y_at);
        assert!(!app.move_line_down(&mut tx), "EOF line cannot move down");
        assert!(app.copy_line_down(&mut tx));
        assert_eq!(app.tabs[app.active].edit.text, "x\ny\ny");
        assert_eq!(line_col_at(&app.tabs[app.active].edit.text, app.tabs[app.active].edit.focus), (2, 0));

        // Moving a multi-line selection keeps the same lines selected.
        std::fs::write(dir.join("sel.txt"), "one\ntwo\nthree\n").unwrap();
        app.open_file("sel.txt");
        let three_at = app.tabs[app.active].edit.text.find("three").unwrap();
        app.tabs[app.active].edit.set_selection(0, three_at);
        assert!(app.move_line_down(&mut tx));
        assert_eq!(app.tabs[app.active].edit.text, "three\none\ntwo\n");
        assert_eq!(app.tabs[app.active].edit.selected(), "one\ntwo\n");
        assert!(app.move_line_up(&mut tx));
        assert_eq!(app.tabs[app.active].edit.text, "one\ntwo\nthree\n");
        assert_eq!(app.tabs[app.active].edit.selected(), "one\ntwo\n");
        assert!(app.copy_line_down(&mut tx));
        assert_eq!(app.tabs[app.active].edit.text, "one\ntwo\none\ntwo\nthree\n");
        assert_eq!(app.tabs[app.active].edit.selected(), "one\ntwo\n");

        // Multi-caret toggle comments and deletes each caret's line.
        std::fs::write(dir.join("multi.rs"), "a\nb\nc\nd\n").unwrap();
        app.open_file("multi.rs");
        app.tabs[app.active].edit.set_caret(0);
        app.tabs[app.active].edit.add_caret(4);
        assert!(app.toggle_line_comment(&mut tx));
        assert_eq!(app.tabs[app.active].edit.text, "// a\nb\n// c\nd\n");
        assert!(app.toggle_line_comment(&mut tx));
        assert_eq!(app.tabs[app.active].edit.text, "a\nb\nc\nd\n");
        app.tabs[app.active].edit.set_caret(0);
        app.tabs[app.active].edit.add_caret(4);
        assert!(app.delete_line(&mut tx));
        assert_eq!(app.tabs[app.active].edit.text, "b\nd\n");
        assert_eq!(app.tabs[app.active].edit.carets().len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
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
        run_palette_row(
            &mut app,
            PaletteRow::Branch { name: "feature".to_string(), current: false, remote: false },
            &mut tx,
        );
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
    fn fold_at_caret_targets_innermost_range_and_unfolds_it() {
        let dir = temp_repo("fold-caret");
        let code = "fn main() {\n    if true {\n        let x = 1;\n    }\n    let y = 2;\n}\n";
        std::fs::write(dir.join("a.rs"), code).unwrap();
        let mut app = App::load(dir.clone(), Some("a.rs".to_string()));
        assert!(app.folds[&"a.rs".to_string()].iter().all(|f| !f.collapsed));
        // Caret inside nested `if` body folds the innermost range first.
        app.tabs[0].edit.set_caret(code.find("let x").unwrap());
        assert!(app.fold_at_caret(true));
        let list = &app.folds["a.rs"];
        let inner = list.iter().find(|f| f.start_line == 1).unwrap();
        let outer = list.iter().find(|f| f.start_line == 0).unwrap();
        assert!(inner.collapsed && !outer.collapsed, "only innermost collapses: {list:?}");
        // Folding again collapses the enclosing range outward.
        assert!(app.fold_at_caret(true));
        let list = &app.folds["a.rs"];
        assert!(list.iter().all(|f| f.collapsed));
        assert!(matches!(&app.status, Some((m, _)) if m.contains("Folded at line 1")));
        // Unfold expands the innermost collapsed range first, then the outer one.
        assert!(app.fold_at_caret(false));
        let list = &app.folds["a.rs"];
        let inner = list.iter().find(|f| f.start_line == 1).unwrap();
        let outer = list.iter().find(|f| f.start_line == 0).unwrap();
        assert!(!inner.collapsed && outer.collapsed, "inner unfolds first");
        assert!(matches!(&app.status, Some((m, _)) if m.contains("Unfolded at line 2")));
        assert!(app.fold_at_caret(false));
        assert!(app.folds["a.rs"].iter().all(|f| !f.collapsed));
        // With every range expanded there is nothing to unfold.
        assert!(!app.fold_at_caret(false));
        assert!(matches!(&app.status, Some((m, _)) if m.contains("Nothing collapsed")));
        // Pressing fold on a line with no enclosing range reports no fold.
        app.fold_all(true);
        // Use a fresh file without folds for the no-target case.
        std::fs::write(dir.join("one.txt"), "single line\n").unwrap();
        let mut app = App::load(dir.clone(), Some("one.txt".to_string()));
        assert!(!app.fold_at_caret(true));
        assert!(matches!(&app.status, Some((m, _)) if m.contains("No fold range")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn folds_cover_indented_blocks_and_markdown_headings_and_preserve_state() {
        let dir = temp_repo("folds");
        let code = "fn main() {\n    let x = 1;\n    if x > 0 {\n        println!(\"hi\");\n    }\n}\n";
        std::fs::write(dir.join("a.rs"), code).unwrap();
        let mut app = App::load(dir.clone(), Some("a.rs".to_string()));
        let folds = app.folds.get("a.rs").cloned().unwrap_or_default();
        assert!(folds.iter().any(|f| f.start_line == 0 && f.end_line == 5), "fn fold includes closing brace: {folds:?}");
        assert!(folds.iter().any(|f| f.start_line == 2 && f.end_line == 4), "nested if fold: {folds:?}");
        app.toggle_fold(0);
        assert!(app.folds["a.rs"].iter().any(|f| f.start_line == 0 && f.collapsed));
        // Editing inside the file keeps the matching fold collapsed.
        app.tabs[0].edit.replace_text(format!("{code}// edited\n"));
        app.sync_active_folds();
        assert!(app.folds["a.rs"].iter().any(|f| f.start_line == 0 && f.collapsed));
        app.fold_all(true);
        assert!(app.folds["a.rs"].iter().all(|f| f.collapsed));
        app.fold_all(false);
        assert!(app.folds["a.rs"].iter().all(|f| !f.collapsed));

        let md = "# One\ntext\n\n## Two\nmore\n# Three\nend\n";
        let mf = compute_folds(md, DocKind::Markdown);
        assert!(mf.iter().any(|f| f.start_line == 0 && f.end_line == 4), "heading fold: {mf:?}");
        assert!(mf.iter().any(|f| f.start_line == 3 && f.end_line == 4), "subheading fold: {mf:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn add_next_occurrence_builds_and_clears_multi_cursor() {
        let dir = temp_repo("multicursor");
        std::fs::write(dir.join("a.txt"), "foo bar foo baz foo\n").unwrap();
        let mut app = App::load(dir.clone(), Some("a.txt".to_string()));
        app.tabs[0].edit.set_selection(0, 3);
        assert!(app.add_next_occurrence());
        assert_eq!(app.tabs[0].edit.carets().len(), 2, "second occurrence added as caret");
        assert!(app.add_next_occurrence());
        assert_eq!(app.tabs[0].edit.carets().len(), 3);
        app.tabs[0].edit.insert_user("X");
        assert_eq!(app.tabs[0].edit.text, "X bar X baz X\n", "typing replaces every caret selection");
        assert!(app.tabs[0].edit.has_extra_carets());
        assert!(app.clear_extra_carets());
        assert!(!app.tabs[0].edit.has_extra_carets());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn split_editor_groups_move_merge_close_and_persist() {
        let dir = temp_repo("splitgroups");
        for name in ["a.txt", "b.txt", "c.txt", "d.txt"] {
            std::fs::write(dir.join(name), format!("{name} content\n")).unwrap();
        }
        let mut app = App::load(dir.clone(), Some("a.txt".to_string()));
        app.open_file("b.txt");
        app.open_file("c.txt");
        app.toggle_split_editor();
        assert!(app.right.is_some(), "split created");
        assert_eq!(app.active_group, GroupId::Right);
        let left_rels: Vec<_> = app.group_tabs(GroupId::Left).iter().map(|t| t.rel.clone()).collect();
        assert_eq!(left_rels, vec!["a.txt", "b.txt"]);
        let right_rels: Vec<_> = app.group_tabs(GroupId::Right).iter().map(|t| t.rel.clone()).collect();
        assert_eq!(right_rels, vec!["c.txt"]);
        assert_eq!(app.active_tab().map(|t| t.rel.as_str()), Some("c.txt"));

        // Opening a file in the focused right group lands there; opening an existing file focuses
        // its owning group instead of duplicating.
        app.open_file("d.txt");
        assert_eq!(app.group_tabs(GroupId::Right).len(), 2);
        assert_eq!(app.group_tabs(GroupId::Left).len(), 2);
        app.open_file("a.txt");
        assert_eq!(app.active_group, GroupId::Left);
        assert_eq!(app.active_tab().map(|t| t.rel.as_str()), Some("a.txt"));
        assert_eq!(app.group_tabs(GroupId::Left).len() + app.group_tabs(GroupId::Right).len(), 4);

        // Move the dirty active tab to the other group; text and dirty state travel together.
        app.active_tab_mut().unwrap().edit.replace_text("a dirty\n".to_string());
        let mut tx = Tx::default();
        app.move_active_to_other_group(&mut tx);
        assert_eq!(app.active_group, GroupId::Right);
        assert_eq!(app.group_tabs(GroupId::Left).len(), 1);
        assert_eq!(app.group_tabs(GroupId::Left)[0].rel, "b.txt");
        let moved = app.active_tab().unwrap();
        assert_eq!(moved.rel, "a.txt");
        assert_eq!(moved.edit.text, "a dirty\n");
        assert!(moved.dirty());

        // Persistence stores logical left/right groups and focused group.
        let path = dir.join("state.conf");
        app.enable_persistence(path.clone(), Settings::default(), false);
        app.mark_settings_dirty();
        app.flush_settings();
        let saved = Settings::load(&path);
        assert_eq!(saved.open_files, vec!["b.txt".to_string()]);
        assert_eq!(saved.right_open_files, vec!["c.txt".to_string(), "d.txt".to_string(), "a.txt".to_string()]);
        assert_eq!(saved.active_group.as_deref(), Some("right"));
        assert_eq!(saved.right_active_file.as_deref(), Some("a.txt"));

        let mut restored = App::load(dir.clone(), None);
        restored.enable_persistence(path.clone(), saved, true);
        assert_eq!(restored.active_group, GroupId::Right);
        assert!(restored.right.is_some());
        let restored_left: Vec<_> = restored.group_tabs(GroupId::Left).iter().map(|t| t.rel.clone()).collect();
        assert_eq!(restored_left, vec!["b.txt"]);
        let restored_right: Vec<_> = restored.group_tabs(GroupId::Right).iter().map(|t| t.rel.clone()).collect();
        assert_eq!(restored_right, vec!["c.txt", "d.txt", "a.txt"]);
        assert_eq!(restored.active_tab().map(|t| t.rel.as_str()), Some("a.txt"));

        // Closing the only tab in the focused group collapses/promotes the split.
        let right_count = restored.group_tabs(GroupId::Right).len();
        for _ in 0..right_count {
            restored.close_tab(restored.active);
        }
        assert!(restored.right.is_none(), "closing a group's last tab collapses split");
        assert!(!restored.tabs.is_empty(), "other group promoted into single left");
        assert_eq!(restored.active_group, GroupId::Left);

        // Toggle split merges right back into left and keeps the focused tab active.
        let mut app2 = App::load(dir.clone(), Some("a.txt".to_string()));
        app2.open_file("b.txt");
        app2.toggle_split_editor();
        assert_eq!(app2.active_group, GroupId::Right);
        app2.toggle_split_editor();
        assert!(app2.right.is_none());
        assert_eq!(app2.active_group, GroupId::Left);
        let rels: Vec<_> = app2.tabs.iter().map(|t| t.rel.clone()).collect();
        assert_eq!(rels, vec!["a.txt", "b.txt"]);
        assert_eq!(app2.active_tab().map(|t| t.rel.as_str()), Some("b.txt"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn add_caret_above_and_below_build_vertical_multi_cursor() {
        let dir = temp_repo("vertical-caret");
        std::fs::write(dir.join("a.txt"), "alpha\nbeta\ngamma\n").unwrap();
        let mut app = App::load(dir.clone(), Some("a.txt".to_string()));
        let line1 = app.tabs[0].edit.line_range(1).start + 2;
        app.tabs[0].edit.set_caret(line1);
        assert!(app.add_caret_above(), "caret added on line above");
        assert_eq!(app.tabs[0].edit.carets().len(), 2);
        assert!(app.add_caret_below(), "caret added on line below");
        assert_eq!(app.tabs[0].edit.carets().len(), 3);
        app.tabs[0].edit.insert_user("X");
        assert!(app.tabs[0].edit.text.contains("alXpha"), "above line edited: {:?}", app.tabs[0].edit.text);
        assert!(app.tabs[0].edit.text.contains("beXta"), "primary line edited");
        assert!(app.tabs[0].edit.text.contains("gaXmma"), "below line edited");
        // At the top edge adding above fails gracefully without changing carets.
        app.clear_extra_carets();
        app.tabs[0].edit.set_caret(0);
        assert!(!app.add_caret_above());
        assert!(app.add_caret_below());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn find_seeds_selection_selects_on_reopen_and_persists_across_tabs() {
        let dir = temp_repo("find-persist");
        std::fs::write(dir.join("a.txt"), "alpha beta alpha\n").unwrap();
        std::fs::write(dir.join("b.txt"), "beta beta\n").unwrap();
        let mut app = App::load(dir.clone(), Some("a.txt".to_string()));
        let mut tx = Tx::default();

        // Cmd+F seeds a single-line editor selection.
        app.tabs[0].edit.set_selection(0, "alpha".len());
        app.open_find(&mut tx);
        let f = app.find.as_ref().expect("find open");
        assert_eq!(f.query.text, "alpha");
        assert!(!f.show_replace);
        assert_eq!(f.matches.len(), 2, "seeded selection computes matches immediately");
        app.update_find(&mut tx);
        assert_eq!(app.find.as_ref().unwrap().matches.len(), 2);

        // Reopening selects the existing query so typing replaces it.
        app.find.as_mut().unwrap().query.replace_text("beta");
        app.update_find(&mut tx);
        app.open_find(&mut tx);
        let f = app.find.as_ref().unwrap();
        assert_eq!(f.query.selected(), "beta");
        assert!(f.query.focused);

        // Switching tabs keeps the find query/options and re-syncs matches.
        app.open_file("b.txt");
        assert_eq!(app.find.as_ref().map(|f| f.query.text.as_str()), Some("beta"));
        assert_eq!(app.find.as_ref().unwrap().matches.len(), 2, "matches on new tab");
        app.activate_tab(0);
        assert_eq!(app.find.as_ref().unwrap().matches.len(), 1, "matches on original tab");

        // Cmd+Alt+F focuses and selects the replace field without losing the query.
        app.open_replace(&mut tx);
        let f = app.find.as_ref().unwrap();
        assert!(f.show_replace);
        assert!(f.replace.focused && !f.query.focused);

        // Closing and reopening is seeded fresh from the current selection.
        app.close_find(&mut tx);
        let beta_at = app.tabs[0].edit.text.find("beta").unwrap();
        app.tabs[0].edit.set_selection(beta_at, beta_at + "beta".len());
        app.open_replace(&mut tx);
        let f = app.find.as_ref().unwrap();
        assert_eq!(f.query.text, "beta");
        assert!(f.show_replace);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn replace_and_reload_refresh_find_matches_and_workspace_symbols() {
        let dir = temp_repo("replace-sync");
        std::fs::write(dir.join("a.txt"), "one foo two foo\n").unwrap();
        let mut app = App::load(dir.clone(), Some("a.txt".to_string()));
        let mut tx = Tx::default();
        app.open_replace(&mut tx);
        app.find.as_mut().unwrap().query.replace_text("foo");
        app.find.as_mut().unwrap().replace.replace_text("bar");
        app.update_find(&mut tx);
        app.workspace_symbols_gen = 10;
        app.workspace_symbols_pending = true;
        assert!(app.replace_current(&mut tx));
        assert_eq!(app.tabs[0].edit.text, "one bar two foo\n");
        assert_eq!(app.find.as_ref().unwrap().matches.len(), 1, "matches follow replacement");
        assert_eq!(app.workspace_symbols_gen, 11, "workspace symbols invalidated");
        assert!(!app.workspace_symbols_pending);

        app.workspace_symbols_pending = true;
        assert_eq!(app.replace_all(&mut tx), 1);
        assert_eq!(app.tabs[0].edit.text, "one bar two bar\n");
        assert_eq!(app.find.as_ref().unwrap().matches.len(), 0);
        assert_eq!(app.workspace_symbols_gen, 12);
        assert!(!app.workspace_symbols_pending);

        // Reloading from disk refreshes find matches and invalidates workspace symbols.
        app.find.as_mut().unwrap().query.replace_text("two");
        app.update_find(&mut tx);
        assert_eq!(app.find.as_ref().unwrap().matches.len(), 1);
        assert!(app.save_active());
        std::fs::write(dir.join("a.txt"), "prefix prefix two\n").unwrap();
        app.workspace_symbols_pending = true;
        app.reload_active();
        assert_eq!(app.tabs[0].edit.text, "prefix prefix two\n");
        let matches = &app.find.as_ref().unwrap().matches;
        assert_eq!(matches.len(), 1, "reload refreshes find offsets");
        assert_eq!(app.workspace_symbols_gen, 13);
        assert!(!app.workspace_symbols_pending);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn regex_find_and_capture_replace_share_options() {
        let text = "abc 123 def 456\nABC 789";
        let opts = MatchOpts { regex: true, ..MatchOpts::default() };
        let nums: Vec<_> = find_matches_with(text, r"\d+", opts)
            .unwrap()
            .into_iter()
            .map(|(a, b)| &text[a..b])
            .collect();
        assert_eq!(nums, vec!["123", "456", "789"]);
        let lines = find_matches_with(text, r"^abc", opts).unwrap();
        assert_eq!(lines.len(), 2, "multi-line ^ matches both lines, smart-case");
        let exact = MatchOpts { regex: true, match_case: true, ..MatchOpts::default() };
        assert_eq!(find_matches_with(text, "^ABC", exact).unwrap().len(), 1);
        assert_eq!(find_matches_with(text, "^abc", exact).unwrap().len(), 1);
        let whole = MatchOpts { regex: true, whole_word: true, ..MatchOpts::default() };
        assert_eq!(find_matches_with("cat category cat", r"cat", whole).unwrap().len(), 2);
        assert!(find_matches_with(text, "(", opts).is_err(), "invalid regex reports an error");

        let swapped = replace_all_regex("foo_bar baz_qux", r"(\w+)_(\w+)", opts, "$2-$1").unwrap();
        assert_eq!(swapped, "bar-foo qux-baz");
        assert_eq!(
            expand_replacement("foo_bar", r"(\w+)_(\w+)", opts, 0, 7, "$2:$1").unwrap(),
            "bar:foo"
        );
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
        let trash_dir = temp_repo("fileops-trash");
        std::fs::write(dir.join("README.md"), "# Ops\n").unwrap();
        let mut app = App::load(dir.clone(), Some("README.md".to_string()));
        app.trash_override_dir = Some(trash_dir.clone());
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
        // Moving a folder inside itself is rejected before any directories are created.
        app.open_rename_prompt("src".to_string(), &mut tx);
        app.prompt.as_mut().unwrap().input.replace_text("src/sub/new");
        app.submit_prompt(&mut tx);
        assert!(app.prompt.as_ref().is_some_and(|p| p.error.is_some()));
        assert!(dir.join("src/sub/a.txt").is_file());
        assert!(!dir.join("src/sub/new").exists());
        app.cancel_prompt(&mut tx);
        app.open_rename_prompt("src".to_string(), &mut tx);
        app.prompt.as_mut().unwrap().input.replace_text("lib");
        app.submit_prompt(&mut tx);
        assert!(!dir.join("src").exists());
        assert_eq!(std::fs::read_to_string(dir.join("lib/sub/a.txt")).unwrap(), "nested\n");
        assert!(app.tabs.iter().any(|t| t.rel == "lib/sub/a.txt"));

        // Delete a file: moved to Trash, its tab closes.
        app.open_delete_prompt("docs/renamed.md".to_string(), &mut tx);
        assert!(matches!(app.prompt.as_ref().map(|p| &p.kind), Some(PromptKind::Delete { .. })));
        app.submit_prompt(&mut tx);
        assert!(!dir.join("docs/renamed.md").exists());
        assert!(trash_dir.join("renamed.md").is_file(), "file moved to Trash");
        assert!(app.status.as_ref().is_some_and(|(m, _)| m.contains("to Trash")));
        assert!(!app.tabs.iter().any(|t| t.rel == "docs/renamed.md"));

        // Delete a folder recursively: moved to Trash and nested tab closes as well.
        app.open_delete_prompt("lib".to_string(), &mut tx);
        app.submit_prompt(&mut tx);
        assert!(!dir.join("lib").exists());
        assert!(trash_dir.join("lib/sub/a.txt").is_file(), "folder moved to Trash with contents");
        assert!(!app.tabs.iter().any(|t| t.rel == "lib/sub/a.txt"));
        assert_eq!(app.tabs.len(), 1);
        assert_eq!(app.tabs[0].rel, "README.md");

        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&trash_dir);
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
    fn workspace_search_filters_keyboard_selection_and_stale_offsets() {
        let dir = temp_repo("search-filters");
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::create_dir_all(dir.join("third")).unwrap();
        std::fs::create_dir_all(dir.join("docs")).unwrap();
        std::fs::write(dir.join("src/main.rs"), "hello main\n").unwrap();
        std::fs::write(dir.join("src/lib.rs"), "hello lib\n").unwrap();
        std::fs::write(dir.join("third/skip.rs"), "hello third\n").unwrap();
        std::fs::write(dir.join("docs/readme.md"), "hello docs\n").unwrap();
        let mut app = App::load(dir.clone(), Some("src/main.rs".to_string()));
        let mut tx = Tx::default();

        app.search_query = TextEdit::new("hello");
        app.search_include = TextEdit::new("src");
        app.run_search();
        assert_eq!(app.search_files, 2, "include dir filters to src/");
        assert!(app.search_hits.iter().all(|h| h.rel.starts_with("src/")));

        app.search_include = TextEdit::new("*.md");
        app.run_search();
        assert_eq!(app.search_hits.len(), 1);
        assert_eq!(app.search_hits[0].rel, "docs/readme.md");

        app.search_include = TextEdit::new("src, *.md");
        app.search_exclude = TextEdit::new("third");
        app.run_search();
        assert_eq!(app.search_hits.len(), 3, "comma include list and unlisted exclude");
        app.search_exclude = TextEdit::new("third, *.md");
        app.run_search();
        assert_eq!(app.search_hits.len(), 2);
        assert!(app.search_hits.iter().all(|h| h.rel.starts_with("src/")));

        // Include/exclude glob patterns match paths or basenames.
        app.search_include = TextEdit::new("src/**.rs");
        app.search_exclude = TextEdit::new("");
        app.run_search();
        assert_eq!(app.search_hits.len(), 2);
        app.search_include = TextEdit::new("src/**/*.rs");
        app.run_search();
        assert_eq!(app.search_hits.len(), 2, "nested **/ matches zero directories");
        app.search_include = TextEdit::new("rs");
        app.run_search();
        assert_eq!(app.search_hits.len(), 3, "extension shorthand matches basenames: {:?}", app.search_hits.iter().map(|h| h.rel.clone()).collect::<Vec<_>>());
        app.search_include = TextEdit::new("**/*.md");
        app.run_search();
        assert_eq!(app.search_hits.len(), 1);

        // Arrow-style navigation wraps the selected result and Enter opens it.
        app.search_include = TextEdit::new("src,*.md");
        app.search_exclude = TextEdit::new("");
        app.run_search();
        app.search_selected = 0;
        assert!(app.search_step(1, &mut tx));
        assert_eq!(app.search_selected, 1);
        assert!(app.search_step(-1, &mut tx));
        assert_eq!(app.search_selected, 0);
        assert!(app.search_step(-1, &mut tx));
        assert_eq!(app.search_selected, app.search_hits.len() - 1, "wraps backwards");
        assert!(app.open_selected_search_hit(&mut tx));
        assert_eq!(app.search_selected, app.search_hits.len() - 1);

        // A stale hit offset is re-located against the edited buffer before selecting.
        app.activate_tab(0);
        app.search_query = TextEdit::new("hello");
        app.search_include = TextEdit::new("src/main.rs");
        app.search_exclude = TextEdit::new("");
        app.run_search();
        assert_eq!(app.search_hits.len(), 1);
        assert_eq!(app.search_hits[0].line, 1);
        app.tabs[0].edit.replace_text("// inserted line\nhello moved\n".to_string());
        assert!(app.open_selected_search_hit(&mut tx));
        let tab = &app.tabs[app.active];
        assert_eq!(tab.edit.selected(), "hello", "selection uses current match offsets");
        assert_eq!(tab.edit.line_of_byte(tab.edit.focus), 1, "moved match line");
        assert!(app.status.as_ref().is_some_and(|(m, _)| m.contains("src/main.rs:2")));

        // If the query no longer matches after edits, do not select a stale range.
        app.tabs[app.active].edit.replace_text("nothing matching here\n".to_string());
        assert!(app.open_selected_search_hit(&mut tx));
        let tab = &app.tabs[app.active];
        assert!(tab.edit.selected().is_empty(), "stale range not selected");
        assert_eq!(tab.edit.line_of_byte(tab.edit.focus), 0, "caret at remembered line start");
        assert!(
            app.status
                .as_ref()
                .is_some_and(|(m, _)| m.contains("No matches for \"hello\" in src/main.rs")),
            "no-match feedback: {:?}",
            app.status
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn git_repo(tag: &str, files: &[(&str, &str)]) -> PathBuf {
        let dir = temp_repo(tag);
        let run = |args: &[&str]| -> String {
            let out = Command::new("git").arg("-C").arg(&dir).args(args).output().expect("git runs");
            assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
            String::from_utf8_lossy(&out.stdout).into_owned()
        };
        run(&["init", "-q"]);
        run(&["config", "user.email", "t@example.com"]);
        run(&["config", "user.name", "T"]);
        for (rel, body) in files {
            let abs = dir.join(rel);
            if let Some(parent) = abs.parent() {
                std::fs::create_dir_all(parent).unwrap();
            }
            std::fs::write(abs, body).unwrap();
        }
        run(&["add", "."]);
        run(&["commit", "-q", "-m", "init"]);
        dir
    }

    #[test]
    fn stale_background_search_results_are_dropped() {
        let mut app = App::skeleton(PathBuf::from("/tmp"), Vec::new(), build_tree(&[]));
        let hit = SearchHit {
            rel: "a.txt".into(),
            line: 1,
            start: 0,
            end: 3,
            preview: "old".into(),
        };
        let old = SearchOutcome {
            hits: vec![hit.clone()],
            files: 1,
            truncated: false,
            error: None,
        };
        app.search_gen = 12;
        app.search_pending = true;
        app.search_tx
            .send(SearchMessage::Done { generation: 11, outcome: old })
            .unwrap();
        assert!(!app.drain_search_results(), "stale generation is ignored");
        assert!(app.search_pending, "still waiting for the latest query");
        assert!(app.search_hits.is_empty());

        let fresh = SearchOutcome {
            hits: vec![SearchHit { preview: "new".into(), ..hit }],
            files: 1,
            truncated: false,
            error: None,
        };
        app.search_tx
            .send(SearchMessage::Done { generation: 12, outcome: fresh })
            .unwrap();
        assert!(app.drain_search_results());
        assert!(!app.search_pending);
        assert_eq!(app.search_hits.len(), 1);
        assert_eq!(app.search_hits[0].preview, "new");
    }

    #[test]
    fn search_progress_updates_and_cancel_discard_stale_results() {
        let mut app = App::skeleton(PathBuf::from("/tmp"), Vec::new(), build_tree(&[]));
        let hit = SearchHit {
            rel: "a.txt".into(),
            line: 1,
            start: 0,
            end: 6,
            preview: "needle".into(),
        };
        app.search_gen = 3;
        app.search_pending = true;
        app.search_total = 20;
        app.search_tx
            .send(SearchMessage::Progress {
                generation: 3,
                scanned: 5,
                total: 20,
                files: 1,
                new_hits: vec![hit],
                truncated: false,
            })
            .unwrap();
        assert!(app.drain_search_results());
        assert_eq!(app.search_scanned, 5);
        assert_eq!(app.search_total, 20);
        assert_eq!(app.search_files, 1);
        assert_eq!(app.search_hits.len(), 1);
        assert!(app.search_pending);

        let mut tx = Tx::default();
        let token = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        app.search_cancel = Some(token.clone());
        app.cancel_search(&mut tx);
        assert!(token.load(std::sync::atomic::Ordering::Relaxed), "running worker is signalled");
        assert!(!app.search_pending);
        assert!(app.search_cancelled);
        assert_eq!(app.search_hits.len(), 1, "partial hits stay visible after cancel");
        assert!(app.status.as_ref().is_some_and(|(m, _)| m.contains("Search cancelled")));

        // A Done from the cancelled generation is ignored and cannot overwrite progress state.
        app.search_tx
            .send(SearchMessage::Done {
                generation: 3,
                outcome: SearchOutcome {
                    hits: vec![SearchHit { preview: "late".into(), ..app.search_hits[0].clone() }],
                    files: 9,
                    truncated: false,
                    error: None,
                },
            })
            .unwrap();
        assert!(!app.drain_search_results());
        assert_eq!(app.search_hits[0].preview, "needle");

        // A fresh query that replaces a running worker cancels the old token immediately.
        app.search_cancelled = false;
        app.search_pending = true;
        let old_token = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        app.search_cancel = Some(old_token.clone());
        app.search_query = TextEdit::new("");
        app.search_query_changed(&mut tx);
        assert!(old_token.load(std::sync::atomic::Ordering::Relaxed));
        assert!(!app.search_pending);
    }

    #[test]
    fn search_workspace_inner_reports_progress_and_stops_when_cancelled() {
        let dir = temp_repo("search-cancel");
        let mut files = Vec::new();
        for i in 0..24 {
            let name = format!("f{i:02}.txt");
            std::fs::write(dir.join(&name), format!("needle {i}
")).unwrap();
            files.push(name);
        }
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let mut updates: Vec<(usize, usize, usize)> = Vec::new();
        let out = search_workspace_inner(
            &dir,
            &files,
            &std::collections::BTreeMap::new(),
            "needle",
            MatchOpts { match_case: false, whole_word: false, regex: false },
            SEARCH_MAX_FILES,
            SEARCH_MAX_HITS,
            Some(&cancel),
            |progress, hits| {
                updates.push((progress.scanned, progress.total, hits.len()));
                if progress.scanned == 3 {
                    cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                }
            },
        );
        assert_eq!(updates[0].1, 24, "total files reported up front");
        assert_eq!(updates.last().map(|u| u.0), Some(3), "cancellation stops scanning early");
        assert!(updates.len() >= 3);
        assert!(out.hits.len() < files.len(), "stopped before scanning every file");
        assert_eq!(out.error, None);

        // A background worker cancelled from App stops and its messages are discarded.
        let mut app = App::load(dir.clone(), None);
        app.search_waker = Some(std::sync::Arc::new(|| {}));
        app.search_query = TextEdit::new("needle");
        app.search_gen = 7;
        app.search_pending = true;
        app.search_total = 0;
        app.spawn_search_job();
        let mut tx = Tx::default();
        app.cancel_search(&mut tx);
        std::thread::sleep(std::time::Duration::from_millis(40));
        assert!(!app.drain_search_results(), "stale worker messages are ignored");
        assert!(app.search_cancelled);
        assert!(app.search_hits.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn hunk_line_pick(diff: &FileDiff, kind: LineKind, text: &str) -> HunkLineRef {
        for (hi, hunk) in diff.hunks.iter().enumerate() {
            for (li, line) in hunk.lines.iter().enumerate() {
                if line.kind == kind && line.text == text {
                    return HunkLineRef { hunk: hi, line: li };
                }
            }
        }
        panic!("line {kind:?} {text:?} not found in diff");
    }

    #[test]
    fn auto_save_preference_round_trips_and_skips_conflicting_tabs() {
        let dir = temp_repo("autosave");
        std::fs::write(dir.join("a.txt"), "one\n").unwrap();
        let mut app = App::load(dir.clone(), Some("a.txt".to_string()));
        assert!(!app.auto_save, "auto save is off by default");
        app.toggle_auto_save();
        assert!(app.auto_save);
        assert_eq!(app.snapshot_settings().auto_save, Some(true));
        app.tabs[0].edit.replace_text("edited\n".to_string());
        assert!(app.auto_save_dirty());
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "edited\n");
        assert!(!app.tabs[0].dirty());
        assert!(app.status.as_ref().is_some_and(|(m, _)| m.contains("Auto-saved 1 file")));

        // A dirty tab with an external disk conflict is skipped rather than overwritten.
        std::fs::write(dir.join("a.txt"), "external\n").unwrap();
        app.tabs[0].edit.replace_text("local dirty\n".to_string());
        app.tabs[0].disk_conflict = true;
        assert!(app.auto_save_dirty());
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "external\n");
        assert!(app.tabs[0].dirty(), "skipped tab remains dirty");
        assert!(app.auto_save_paused);
        assert!(app.status.as_ref().is_some_and(|(m, _)| m.contains("skipped 1 conflicting file")));

        // A file deleted on disk while dirty is never silently recreated by auto-save.
        std::fs::remove_file(dir.join("a.txt")).unwrap();
        app.tabs[0].disk_conflict = false;
        app.tabs[0].edit.replace_text("recreated?\n".to_string());
        assert!(app.auto_save_dirty());
        assert!(!dir.join("a.txt").exists(), "deleted file is not recreated");
        assert!(app.tabs[0].dirty() && app.tabs[0].disk_conflict);
        assert!(app.auto_save_paused);

        // apply_settings restores the persisted preference and command palette exposes the toggle.
        app.apply_settings(&Settings { auto_save: Some(false), ..Settings::default() }, false);
        assert!(!app.auto_save);
        assert!(COMMANDS.iter().any(|c| c.id == "toggle-auto-save"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn merge_conflict_repo(tag: &str, rel: &str, base: &str, ours: &str, theirs: &str) -> PathBuf {
        let dir = git_repo(tag, &[(rel, base)]);
        let branch = run_in(&dir, &["rev-parse", "--abbrev-ref", "HEAD"]).trim().to_string();
        run_in(&dir, &["checkout", "-q", "-b", "feature"]);
        std::fs::write(dir.join(rel), theirs).unwrap();
        run_in(&dir, &["add", "."]);
        run_in(&dir, &["commit", "-q", "-m", "feature change"]);
        run_in(&dir, &["checkout", "-q", &branch]);
        std::fs::write(dir.join(rel), ours).unwrap();
        run_in(&dir, &["add", "."]);
        run_in(&dir, &["commit", "-q", "-m", "main change"]);
        let out = Command::new("git")
            .arg("-C")
            .arg(&dir)
            .args(["merge", "--no-edit", "feature"])
            .output()
            .expect("git merge runs");
        assert!(!out.status.success(), "merge must conflict for the fixture");
        dir
    }

    #[test]
    fn conflict_marker_parser_handles_blocks_diff3_crlf_and_rejects_malformed() {
        let text = "before\n<<<<<<< HEAD\nours 1\nours 2\n=======\ntheirs 1\n>>>>>>> feature\nafter\n";
        let blocks = parse_conflict_blocks(text).unwrap();
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].ours_label, "HEAD");
        assert_eq!(blocks[0].theirs_label, "feature");
        assert_eq!(blocks[0].base_label, None);
        assert_eq!(blocks[0].ours, "ours 1\nours 2\n");
        assert_eq!(blocks[0].theirs, "theirs 1\n");
        assert_eq!(resolve_conflict_text(text, ConflictChoice::Ours).unwrap(), ("before\nours 1\nours 2\nafter\n".to_string(), 1));
        assert_eq!(resolve_conflict_text(text, ConflictChoice::Theirs).unwrap().0, "before\ntheirs 1\nafter\n");
        assert_eq!(
            resolve_conflict_text(text, ConflictChoice::Both).unwrap().0,
            "before\nours 1\nours 2\ntheirs 1\nafter\n"
        );

        // diff3 base section is parsed but never emitted by any choice.
        let diff3 = "A\n<<<<<<< HEAD\nour\n||||||| base\nbase\n=======\ntheir\n>>>>>>> other\nB\n";
        let blocks = parse_conflict_blocks(diff3).unwrap();
        assert_eq!(blocks[0].base_label.as_deref(), Some("base"));
        assert_eq!(blocks[0].base.as_deref(), Some("base\n"));
        for choice in [ConflictChoice::Ours, ConflictChoice::Theirs, ConflictChoice::Both] {
            let resolved = resolve_conflict_text(diff3, choice).unwrap().0;
            assert!(!resolved.contains("|||||||") && !resolved.contains("base"));
        }
        assert_eq!(resolve_conflict_text(diff3, ConflictChoice::Both).unwrap().0, "A\nour\ntheir\nB\n");

        // Multiple blocks, empty sections, CRLF preservation.
        let crlf = "top\r\n<<<<<<< HEAD\r\n=======\r\ntheir\r\n>>>>>>> x\r\nmid\r\n<<<<<<< HEAD\r\nour\r\n=======\r\n>>>>>>> x\r\nend\r\n";
        let blocks = parse_conflict_blocks(crlf).unwrap();
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0].ours, "");
        assert_eq!(blocks[1].theirs, "");
        let resolved = resolve_conflict_text(crlf, ConflictChoice::Both).unwrap().0;
        assert_eq!(resolved, "top\r\ntheir\r\nmid\r\nour\r\nend\r\n");
        assert!(!resolved.replace("\r\n", "").contains('\n'), "CRLF stays CRLF");

        // Missing final newline after closing marker is accepted; surrounding text stays intact.
        let no_eol = "pre\n<<<<<<< HEAD\nours\n=======\ntheirs\n>>>>>>> theirs";
        assert_eq!(resolve_conflict_text(no_eol, ConflictChoice::Theirs).unwrap().0, "pre\ntheirs\n");
        assert!(parse_conflict_blocks("plain text\n").unwrap().is_empty());
        assert!(resolve_conflict_text("plain text\n", ConflictChoice::Ours).is_err());

        for bad in [
            "<<<<<<< HEAD\nours\n",
            "<<<<<<< HEAD\nours\n>>>>>>> x\n",
            "=======\n",
            "<<<<<<< HEAD\n<<<<<<< nested\nours\n=======\nt\n>>>>>>> x\n",
            "<<<<<<< HEAD\nours\n||||||| base\nb\n||||||| again\n=======\nt\n>>>>>>> x\n",
            "<<<<<<< HEAD\nours\n=======\nt\n>>>>>>> x\n>>>>>>> extra\n",
            "<<<<<<< HEAD\nours\n=======\nt\n>>>>>>>> x\n",
            "<<<<<<< HEAD\nours\n||||||| base\nb\n>>>>>>> x\n",
        ] {
            assert!(parse_conflict_blocks(bad).is_err(), "malformed markers must be rejected: {bad:?}");
            assert!(resolve_conflict_text(bad, ConflictChoice::Ours).is_err());
        }
    }

    #[test]
    fn merge_conflict_detection_resolution_and_guards_are_safe() {
        let base = "line 1\ncommon\nline 3\n";
        let ours = "line 1\nOURS\nline 3\n";
        let theirs = "line 1\nTHEIRS\nline 3\n";
        let everything = |dir: &Path| {
            let out = Command::new("git")
                .arg("-C")
                .arg(dir)
                .args(["ls-files", "-u", "--", "a.txt"])
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stdout).into_owned()
        };

        // Detection + resolve with ours, dirty-tab refusal, clean tab reload, commit afterwards.
        let dir = merge_conflict_repo("conflict-ours", "a.txt", base, ours, theirs);
        let mut app = App::load(dir.clone(), Some("a.txt".to_string()));
        app.rebuild_changes();
        assert_eq!(app.conflicts.len(), 1);
        assert_eq!(app.conflicts[0].rel, "a.txt");
        assert_eq!(app.conflicts[0].status, '!');
        assert!(app.staged.is_empty() && app.unstaged.is_empty(), "conflict is not duplicated in normal lists");
        assert_eq!(app.change_count(), 1);
        assert!(app.diff_unstaged.is_empty() && app.diff_staged.is_empty());
        assert!(app.diff_all.iter().any(|d| d.path() == "a.txt"), "combined diff can still show conflict markers");
        assert!(app.tabs[0].edit.text.contains("<<<<<<<"));
        app.tabs[0].edit.replace_text("local edit\n".to_string());
        let err = app.resolve_conflict("a.txt", ConflictChoice::Ours).unwrap_err();
        assert!(err.contains("Save or discard"), "dirty tab refused: {err}");
        assert!(app.tabs[0].edit.text == "local edit\n");
        assert!(std::fs::read_to_string(dir.join("a.txt")).unwrap().contains("<<<<<<<"));
        let saved = app.tabs[0].saved.clone();
        app.tabs[0].edit.replace_text(saved);
        assert!(!app.conflict_dirty_open("a.txt"));
        assert!(app.resolve_conflict("a.txt", ConflictChoice::Ours).is_ok());
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), ours);
        assert_eq!(git(&dir, &["show", ":a.txt"]).unwrap(), ours, "resolution is staged");
        assert!(everything(&dir).is_empty(), "unmerged stages cleared");
        assert!(app.conflicts.is_empty());
        assert!(app.merge_in_progress, "merge still needs a commit after taking ours");
        assert_eq!(app.tabs[0].edit.text, ours, "clean open tab reloaded");
        assert!(!app.tabs[0].dirty());
        assert!(app.resolve_conflict("a.txt", ConflictChoice::Ours).is_err(), "stale conflict rejected");
        app.commit_msg = TextEdit::new("resolved");
        assert!(app.commit_staged(), "resolved conflict commits normally");
        assert!(!app.merge_in_progress, "merge commit concludes the merge");
        assert_eq!(app.change_count(), 0);
        let _ = std::fs::remove_dir_all(&dir);

        // Theirs and Both choices on fresh conflicts.
        let dir = merge_conflict_repo("conflict-theirs", "a.txt", base, ours, theirs);
        let mut app = App::load(dir.clone(), Some("a.txt".to_string()));
        app.rebuild_changes();
        app.resolve_conflict("a.txt", ConflictChoice::Theirs).unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), theirs);
        assert!(app.conflicts.is_empty());
        let _ = std::fs::remove_dir_all(&dir);

        let dir = merge_conflict_repo("conflict-both", "a.txt", base, ours, theirs);
        let mut app = App::load(dir.clone(), Some("a.txt".to_string()));
        app.rebuild_changes();
        app.resolve_conflict("a.txt", ConflictChoice::Both).unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.join("a.txt")).unwrap(),
            "line 1\nOURS\nTHEIRS\nline 3\n"
        );
        assert!(app.conflicts.is_empty());
        let _ = std::fs::remove_dir_all(&dir);

        // Malformed markers and stage/commit/discard guards leave files and index untouched.
        let dir = merge_conflict_repo("conflict-guards", "a.txt", base, ours, theirs);
        std::fs::write(dir.join("a.txt"), "<<<<<<< HEAD\nunclosed\n").unwrap();
        let mut app = App::load(dir.clone(), Some("a.txt".to_string()));
        app.rebuild_changes();
        let err = app.resolve_conflict("a.txt", ConflictChoice::Ours).unwrap_err();
        assert!(err.contains("parse conflict markers"), "malformed markers rejected: {err}");
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "<<<<<<< HEAD\nunclosed\n");
        assert_eq!(app.conflicts.len(), 1);
        app.stage_file("a.txt");
        assert!(app.conflicts.len() == 1 && !everything(&dir).is_empty(), "staging markers is refused");
        assert!(app.status.as_ref().is_some_and(|(m, _)| m.contains("conflict")));
        app.stage_all();
        assert!(app.status.as_ref().is_some_and(|(m, _)| m.contains("before staging all")));
        app.commit_msg = TextEdit::new("nope");
        assert!(!app.commit_staged());
        assert!(app.status.as_ref().is_some_and(|(m, _)| m.contains("before committing")));
        assert!(run_discard(&dir, &DiscardRequest::UnstagedFile { rel: "a.txt".into() }).is_err());
        assert!(run_discard(&dir, &DiscardRequest::StagedFile { rel: "a.txt".into() }).is_err());
        assert!(std::fs::read_to_string(dir.join("a.txt")).unwrap().contains("unclosed"));
        // Manually resolving markers (no markers left) then Stage marks it resolved.
        std::fs::write(dir.join("a.txt"), ours).unwrap();
        app.stage_file("a.txt");
        assert!(everything(&dir).is_empty());
        app.rebuild_changes();
        assert!(app.conflicts.is_empty() && app.merge_in_progress);
        let _ = std::fs::remove_dir_all(&dir);

        // Modify/delete conflict: Theirs resolves to deletion; Ours/Both keep our modified file.
        let dir = temp_repo("conflict-delete");
        run_in(&dir, &["init", "-q"]);
        run_in(&dir, &["config", "user.email", "t@example.com"]);
        run_in(&dir, &["config", "user.name", "T"]);
        std::fs::write(dir.join("gone.txt"), "base\n").unwrap();
        run_in(&dir, &["add", "."]);
        run_in(&dir, &["commit", "-q", "-m", "base"]);
        let branch = run_in(&dir, &["rev-parse", "--abbrev-ref", "HEAD"]).trim().to_string();
        run_in(&dir, &["checkout", "-q", "-b", "remove"]);
        std::fs::remove_file(dir.join("gone.txt")).unwrap();
        run_in(&dir, &["add", "-A"]);
        run_in(&dir, &["commit", "-q", "-m", "delete file"]);
        run_in(&dir, &["checkout", "-q", &branch]);
        std::fs::write(dir.join("gone.txt"), "modified by us\n").unwrap();
        run_in(&dir, &["add", "."]);
        run_in(&dir, &["commit", "-q", "-m", "modify file"]);
        let out = Command::new("git").arg("-C").arg(&dir).args(["merge", "--no-edit", "remove"]).output().unwrap();
        assert!(!out.status.success(), "modify/delete merge conflicts");
        let mut app = App::load(dir.clone(), None);
        app.rebuild_changes();
        assert_eq!(app.conflicts.len(), 1);
        app.resolve_conflict("gone.txt", ConflictChoice::Theirs).unwrap();
        assert!(!dir.join("gone.txt").exists(), "taking deleted side removes the file");
        assert!(app.conflicts.is_empty());
        assert!(app.staged.iter().any(|e| e.rel == "gone.txt" && e.status == 'D'));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn line_stage_unstage_and_discard_only_selected_changes() {
        use rune_kit::diff::{DiffLine, LineRef, Side};
        let base: String = (0..30).map(|i| format!("line {i:02}\n")).collect();
        let dir = git_repo("lines", &[("a.txt", &base)]);
        let mut changed: Vec<String> = (0..30).map(|i| format!("line {i:02}\n")).collect();
        changed[10] = "line 10 CHANGED\n".to_string();
        changed[12] = "line 12 CHANGED\n".to_string();
        let changed = changed.concat();
        std::fs::write(dir.join("a.txt"), &changed).unwrap();
        std::fs::write(dir.join("u.txt"), "fresh\n").unwrap();
        let mut app = App::load(dir.clone(), Some("a.txt".to_string()));
        app.rebuild_changes();
        app.open_change("a.txt", false);
        let diff = app.diff.files()[0].clone();
        assert_eq!(diff.hunks.len(), 1, "both edits sit in one hunk");
        let add10 = hunk_line_pick(&diff, LineKind::Added, "line 10 CHANGED");
        let new_line = diff.hunks[add10.hunk].lines[add10.line].new.unwrap();
        app.diff.set_cursor(Some(DiffLine { file: 0, at: LineRef::new(Side::New, new_line) }));
        let (staged, rel, picks) = app.selected_line_target().expect("selected added line maps to a target");
        assert!(!staged);
        assert_eq!(rel, "a.txt");
        assert_eq!(picks.len(), 2, "paired removed line travels with the replacement line: {picks:?}");
        assert!(app.stage_selected_lines(), "stage only the selected replacement line");
        let index = git(&dir, &["show", ":a.txt"]).unwrap();
        assert!(index.contains("line 10 CHANGED"));
        assert!(!index.contains("line 12 CHANGED"), "unselected edit in the same hunk stays unstaged");
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), changed, "worktree is untouched");

        // Stage the remaining line from the refreshed unstaged diff.
        app.open_change("a.txt", false);
        let diff = app.diff.files()[0].clone();
        let add12 = hunk_line_pick(&diff, LineKind::Added, "line 12 CHANGED");
        let new_line = diff.hunks[add12.hunk].lines[add12.line].new.unwrap();
        app.diff.set_cursor(Some(DiffLine { file: 0, at: LineRef::new(Side::New, new_line) }));
        assert!(app.stage_selected_lines());
        assert_eq!(git(&dir, &["show", ":a.txt"]).unwrap(), changed, "both selected lines are staged");

        // Unstage only line 10 from the staged diff; line 12 stays in the index.
        app.open_change("a.txt", true);
        let diff = app.diff.files()[0].clone();
        let add10 = hunk_line_pick(&diff, LineKind::Added, "line 10 CHANGED");
        let new_line = diff.hunks[add10.hunk].lines[add10.line].new.unwrap();
        app.diff.set_cursor(Some(DiffLine { file: 0, at: LineRef::new(Side::New, new_line) }));
        assert!(app.unstage_selected_lines());
        let index = git(&dir, &["show", ":a.txt"]).unwrap();
        assert!(index.contains("line 10\n") && !index.contains("line 10 CHANGED"), "line 10 restored in index");
        assert!(index.contains("line 12 CHANGED"), "line 12 remains staged");

        // Discard line 10 in the working tree through the confirmation prompt.
        app.open_change("a.txt", false);
        let diff = app.diff.files()[0].clone();
        let add10 = hunk_line_pick(&diff, LineKind::Added, "line 10 CHANGED");
        let new_line = diff.hunks[add10.hunk].lines[add10.line].new.unwrap();
        app.diff.set_cursor(Some(DiffLine { file: 0, at: LineRef::new(Side::New, new_line) }));
        let mut tx = Tx::default();
        app.request_discard_selected_lines(&mut tx);
        assert!(matches!(
            app.prompt.as_ref().map(|p| &p.kind),
            Some(PromptKind::Discard { request: DiscardRequest::Lines { rel, .. } }) if rel == "a.txt"
        ));
        app.submit_prompt(&mut tx);
        assert!(app.prompt.is_none());
        let work = std::fs::read_to_string(dir.join("a.txt")).unwrap();
        assert!(work.contains("line 10\n") && !work.contains("line 10 CHANGED"), "selected line reverted in worktree");
        assert!(work.contains("line 12 CHANGED"), "staged line 12 stays in worktree");

        // Context-only selection, added/deleted files and stale line refs fail clearly.
        app.open_change("a.txt", false);
        let ctx = app
            .diff
            .files()
            .first()
            .and_then(|d| d.hunks.first())
            .and_then(|h| h.lines.iter().find(|l| l.kind == LineKind::Context))
            .expect("a context line remains");
        let ctx_line = ctx.old.or(ctx.new).unwrap();
        let ctx_side = if ctx.old.is_some() { Side::Old } else { Side::New };
        app.diff.set_cursor(Some(DiffLine { file: 0, at: LineRef::new(ctx_side, ctx_line) }));
        assert!(app.selected_line_target().is_none(), "context lines are not stageable");
        let untracked = app.diff_unstaged.iter().find(|d| d.path() == "u.txt").expect("untracked diff");
        assert!(selected_lines_patch(untracked, "u.txt", &[HunkLineRef { hunk: 0, line: 0 }], LineApply::Stage)
            .unwrap_err()
            .contains("modified text file"));
        let diff = app.diff.files()[0].clone();
        let first_changed = diff.hunks[0]
            .lines
            .iter()
            .position(|l| l.kind != LineKind::Context)
            .unwrap();
        assert!(selected_lines_patch(&diff, "a.txt", &[HunkLineRef { hunk: 99, line: first_changed }], LineApply::Stage).is_err());
        assert!(selected_lines_patch(&diff, "a.txt", &[HunkLineRef { hunk: 0, line: first_changed - 1 }], LineApply::Stage).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn line_staging_preserves_crlf_and_missing_final_newline() {
        let crlf = "one\r\ntwo\r\nthree\r\n";
        let dir = git_repo("crlf", &[("crlf.txt", crlf), ("eof.txt", "a\nb")]);
        std::fs::write(dir.join("crlf.txt"), "one\r\nTWO\r\nthree\r\n").unwrap();
        std::fs::write(dir.join("eof.txt"), "a\nB").unwrap();
        let mut app = App::load(dir.clone(), Some("crlf.txt".to_string()));
        app.rebuild_changes();
        app.open_change("crlf.txt", false);
        let diff = app.diff.files()[0].clone();
        let pick = hunk_line_pick(&diff, LineKind::Added, "TWO");
        app.stage_lines("crlf.txt", &[pick]).unwrap();
        let index = git_bytes(&dir, &["show", ":crlf.txt"]).unwrap();
        assert_eq!(index, b"one\r\nTWO\r\nthree\r\n", "CRLF endings are preserved in the index patch");

        app.open_change("crlf.txt", true);
        let diff = app.diff.files()[0].clone();
        let pick = hunk_line_pick(&diff, LineKind::Added, "TWO");
        app.unstage_lines("crlf.txt", &[pick]).unwrap();
        let index = git_bytes(&dir, &["show", ":crlf.txt"]).unwrap();
        assert_eq!(index, crlf.as_bytes(), "unstage also preserves CRLF");

        app.open_change("eof.txt", false);
        let diff = app.diff.files()[0].clone();
        let pick = hunk_line_pick(&diff, LineKind::Added, "B");
        app.stage_lines("eof.txt", &[pick]).unwrap();
        let index = git_bytes(&dir, &["show", ":eof.txt"]).unwrap();
        assert_eq!(index, b"a\nB", "missing final newline is preserved");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn hunk_stage_unstage_and_discard_work_without_clobbering_other_changes() {
        use rune_kit::diff::{DiffLine, LineRef, LineRange, Side};
        let base: String = (0..40).map(|i| format!("line {i:02}\n")).collect();
        let dir = git_repo("hunks", &[("a.txt", &base), ("z.txt", "z\n")]);
        let mut changed: Vec<String> = (0..40).map(|i| format!("line {i:02}\n")).collect();
        changed[2] = "line 02 CHANGED\n".to_string();
        changed[35] = "line 35 CHANGED\n".to_string();
        let changed = changed.concat();
        std::fs::write(dir.join("a.txt"), &changed).unwrap();
        std::fs::write(dir.join("z.txt"), "z staged\n").unwrap();
        let mut app = App::load(dir.clone(), Some("a.txt".to_string()));
        app.stage_file("z.txt");
        app.rebuild_changes();
        let diff = app.diff_unstaged.iter().find(|d| d.path() == "a.txt").unwrap().clone();
        assert_eq!(diff.hunks.len(), 2, "two far-apart edits produce two hunks");

        // The diff view's cursor/selection selects the containing hunk(s) for header actions.
        app.open_change("a.txt", false);
        let at = |line| LineRef::new(Side::New, line);
        app.diff.set_cursor(Some(DiffLine { file: 0, at: at(3) }));
        assert_eq!(app.selected_hunk_target(), Some((false, "a.txt".to_string(), vec![0])));
        app.diff.set_selection(Some(LineRange { file: 0, start: at(3), end: at(36) }));
        assert_eq!(app.selected_hunk_target(), Some((false, "a.txt".to_string(), vec![0, 1])));
        app.diff.set_selection(None);
        app.diff.set_cursor(Some(DiffLine { file: 0, at: at(20) }));
        assert_eq!(app.selected_hunk_target(), None, "unchanged gap has no hunk");
        app.diff.set_cursor(None);
        app.show_changes_view();

        // Stage only the first hunk.
        app.stage_hunk("a.txt", &[0]).unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), changed, "worktree keeps both edits");
        let index = git(&dir, &["show", ":a.txt"]).unwrap();
        assert!(index.contains("line 02 CHANGED"));
        assert!(!index.contains("line 35 CHANGED"));
        assert_eq!(
            app.diff_unstaged.iter().find(|d| d.path() == "a.txt").map(|d| d.hunks.len()),
            Some(1),
            "one unstaged hunk remains"
        );
        assert!(app.diff_staged.iter().any(|d| d.path() == "a.txt"));
        assert!(app.staged.iter().any(|e| e.rel == "z.txt"), "unrelated staged file untouched");

        // Unstage that hunk back out of the index.
        app.unstage_hunk("a.txt", &[0]).unwrap();
        let index = git(&dir, &["show", ":a.txt"]).unwrap();
        assert!(index.contains("line 02"));
        assert!(!index.contains("line 02 CHANGED"));
        assert_eq!(
            app.diff_unstaged.iter().find(|d| d.path() == "a.txt").map(|d| d.hunks.len()),
            Some(2),
            "both edits are unstaged again"
        );

        // Stage both hunks, then unstage only the second one.
        app.stage_file("a.txt");
        app.rebuild_changes();
        let staged_diff = app.diff_staged.iter().find(|d| d.path() == "a.txt").unwrap().clone();
        assert_eq!(staged_diff.hunks.len(), 2);
        app.unstage_hunk("a.txt", &[1]).unwrap();
        let index = git(&dir, &["show", ":a.txt"]).unwrap();
        assert!(index.contains("line 02 CHANGED"));
        assert!(!index.contains("line 35 CHANGED"));

        // Discard the remaining unstaged hunk in the worktree: line 35 returns to the index
        // version, while the staged line 02 edit stays staged and present.
        let diff = app.diff_unstaged.iter().find(|d| d.path() == "a.txt").unwrap().clone();
        assert_eq!(diff.hunks.len(), 1);
        app.discard_hunk("a.txt", &[0]).unwrap();
        let work = std::fs::read_to_string(dir.join("a.txt")).unwrap();
        assert!(work.contains("line 02 CHANGED"));
        assert!(work.contains("line 35\n"));
        assert_eq!(
            app.diff_unstaged.iter().find(|d| d.path() == "a.txt").map(|d| d.hunks.len()),
            None,
            "no unstaged diff remains for a.txt"
        );
        assert!(app.staged.iter().any(|e| e.rel == "a.txt"));

        // Unsupported hunk targets fail cleanly.
        std::fs::write(dir.join("untracked.txt"), "new\n").unwrap();
        app.rebuild_changes();
        assert!(app.stage_hunk("untracked.txt", &[0]).is_err());
        assert!(app.stage_hunk("a.txt", &[99]).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn discard_changes_requires_confirmation_and_respects_scope() {
        let dir = git_repo("discard", &[("a.txt", "one\ntwo\n"), ("b.txt", "b\n")]);
        std::fs::write(dir.join("a.txt"), "one\ntwo\nstaged\n").unwrap();
        let run = |args: &[&str]| -> String {
            let out = Command::new("git").arg("-C").arg(&dir).args(args).output().expect("git runs");
            assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
            String::from_utf8_lossy(&out.stdout).into_owned()
        };
        run(&["add", "a.txt"]);
        std::fs::write(dir.join("a.txt"), "one\ntwo\nstaged\nunstaged\n").unwrap();
        std::fs::write(dir.join("b.txt"), "b changed\n").unwrap();
        std::fs::write(dir.join("u.txt"), "untracked\n").unwrap();
        let mut app = App::load(dir.clone(), Some("a.txt".to_string()));
        let mut tx = Tx::default();

        // Cancel leaves the file untouched.
        app.request_discard_file("a.txt", false, &mut tx);
        assert!(matches!(
            app.prompt.as_ref().map(|p| &p.kind),
            Some(PromptKind::Discard { request: DiscardRequest::UnstagedFile { .. } })
        ));
        app.cancel_prompt(&mut tx);
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "one\ntwo\nstaged\nunstaged\n");

        // Discard unstaged only: staged edit remains in index and worktree base.
        app.request_discard_file("a.txt", false, &mut tx);
        app.submit_prompt(&mut tx);
        assert!(app.prompt.is_none());
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "one\ntwo\nstaged\n");
        assert_eq!(run(&["show", ":a.txt"]), "one\ntwo\nstaged\n");
        assert_eq!(std::fs::read_to_string(dir.join("b.txt")).unwrap(), "b changed\n");
        assert!(app.staged.iter().any(|e| e.rel == "a.txt"));

        // Untracked discard deletes only the untracked file after confirmation.
        app.request_discard_file("u.txt", false, &mut tx);
        assert!(matches!(
            app.prompt.as_ref().map(|p| &p.kind),
            Some(PromptKind::Discard { request: DiscardRequest::UntrackedFile { .. } })
        ));
        app.submit_prompt(&mut tx);
        assert!(!dir.join("u.txt").exists());
        assert_eq!(std::fs::read_to_string(dir.join("b.txt")).unwrap(), "b changed\n");
        assert!(!app.files.iter().any(|f| f == "u.txt"), "discard refreshes explorer files");
        assert!(app.tree.get("u.txt").is_none(), "discarded file leaves the tree");

        // Staged discard restores HEAD for that file only; b.txt stays modified.
        app.request_discard_file("a.txt", true, &mut tx);
        app.submit_prompt(&mut tx);
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "one\ntwo\n");
        assert_eq!(std::fs::read_to_string(dir.join("b.txt")).unwrap(), "b changed\n");
        assert!(app.staged.is_empty());
        assert!(app.unstaged.iter().any(|e| e.rel == "b.txt"));

        // Discard all clears tracked and untracked changes, but keeps ignored files.
        std::fs::write(dir.join(".gitignore"), "ignored/\n").unwrap();
        std::fs::create_dir_all(dir.join("ignored")).unwrap();
        std::fs::write(dir.join("ignored/keep.bin"), "keep\n").unwrap();
        run(&["add", ".gitignore"]);
        run(&["commit", "-q", "-m", "ignore"]);
        std::fs::write(dir.join("new-untracked.txt"), "x\n").unwrap();
        app.rebuild_changes();
        app.request_discard_all(&mut tx);
        assert!(matches!(
            app.prompt.as_ref().map(|p| &p.kind),
            Some(PromptKind::Discard { request: DiscardRequest::All })
        ));
        app.submit_prompt(&mut tx);
        assert_eq!(std::fs::read_to_string(dir.join("b.txt")).unwrap(), "b\n");
        assert!(!dir.join("new-untracked.txt").exists());
        assert_eq!(std::fs::read_to_string(dir.join("ignored/keep.bin")).unwrap(), "keep\n");
        assert_eq!(app.change_count(), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn run_in(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git").arg("-C").arg(dir).args(args).output().expect("git runs");
        assert!(out.status.success(), "git -C {} {args:?}: {}", dir.display(), String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    fn init_repo_at(dir: &Path) {
        std::fs::create_dir_all(dir).unwrap();
        run_in(dir, &["init", "-q", "-b", "main"]);
        run_in(dir, &["config", "user.email", "t@example.com"]);
        run_in(dir, &["config", "user.name", "T"]);
    }

    #[test]
    fn fetch_push_and_pull_with_a_local_bare_remote() {
        let base = temp_repo("remote-flow");
        let bare = base.join("remote.git");
        let run_base = |args: &[&str]| {
            let out = Command::new("git").arg("-C").arg(&base).args(args).output().expect("git runs");
            assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
            String::from_utf8_lossy(&out.stdout).into_owned()
        };
        run_base(&["init", "--bare", "-q", "remote.git"]);
        let a = base.join("a");
        init_repo_at(&a);
        std::fs::write(a.join("a.txt"), "one\n").unwrap();
        run_in(&a, &["add", "."]);
        run_in(&a, &["commit", "-q", "-m", "one"]);
        run_in(&a, &["remote", "add", "origin", bare.to_str().unwrap()]);
        let hash1 = run_in(&a, &["rev-parse", "HEAD"]).trim().to_string();
        let mut app_a = App::load(a.clone(), Some("a.txt".to_string()));
        assert!(app_a.push_remote(), "first push sets upstream: {:?}", app_a.status);
        assert_eq!(
            run_in(&bare, &["rev-parse", "refs/heads/main"]).trim(),
            hash1,
            "bare remote received the branch"
        );
        assert_eq!(run_in(&a, &["rev-parse", "origin/main"]).trim(), hash1);
        let upstream = run_in(&a, &["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{u}"]);
        assert_eq!(upstream.trim(), "origin/main");

        // Clone B, commit and push through app B.
        let b = base.join("b");
        run_base(&["clone", "-q", "remote.git", "b"]);
        run_in(&b, &["config", "user.email", "t@example.com"]);
        run_in(&b, &["config", "user.name", "T"]);
        let mut app_b = App::load(b.clone(), Some("a.txt".to_string()));
        std::fs::write(b.join("b.txt"), "from b\n").unwrap();
        app_b.stage_file("b.txt");
        app_b.commit_msg = TextEdit::new("from b");
        assert!(app_b.commit_staged());
        assert!(app_b.push_remote(), "push from B: {:?}", app_b.status);
        let hash2 = run_in(&b, &["rev-parse", "HEAD"]).trim().to_string();
        assert_ne!(hash1, hash2);
        assert_eq!(run_in(&bare, &["rev-parse", "refs/heads/main"]).trim(), hash2);

        // Fetch in A: updates remote tracking only, preserving dirty worktree and HEAD.
        std::fs::write(a.join("local-note.txt"), "untracked\n").unwrap();
        assert!(app_a.fetch_remote(), "fetch: {:?}", app_a.status);
        assert_eq!(run_in(&a, &["rev-parse", "HEAD"]).trim(), hash1, "fetch leaves HEAD");
        assert_eq!(run_in(&a, &["rev-parse", "origin/main"]).trim(), hash2, "fetch updates origin/main");
        assert!(a.join("local-note.txt").exists(), "fetch leaves worktree untouched");

        // Pull fast-forwards, brings b.txt into the tree and keeps dirty files.
        assert!(app_a.pull_remote(), "pull: {:?}", app_a.status);
        assert_eq!(run_in(&a, &["rev-parse", "HEAD"]).trim(), hash2, "pull fast-forwards");
        assert_eq!(std::fs::read_to_string(a.join("b.txt")).unwrap(), "from b\n");
        assert!(a.join("local-note.txt").exists(), "non-conflicting untracked file survives pull");
        assert!(app_a.files.iter().any(|f| f == "b.txt"), "file tree snapshot refreshed");
        assert!(app_a.tabs.iter().any(|t| t.rel == "b.txt") || app_a.tabs.iter().any(|t| t.rel == "a.txt"));

        // Diverge: A local commit vs B remote commit → push rejected, pull --ff-only refused.
        std::fs::write(a.join("a2.txt"), "local\n").unwrap();
        app_a.stage_file("a2.txt");
        app_a.commit_msg = TextEdit::new("local diverge");
        assert!(app_a.commit_staged());
        let local_head = run_in(&a, &["rev-parse", "HEAD"]).trim().to_string();
        std::fs::write(b.join("b2.txt"), "remote\n").unwrap();
        run_in(&b, &["add", "."]);
        run_in(&b, &["commit", "-q", "-m", "remote diverge"]);
        run_in(&b, &["push", "-q"]);
        assert!(!app_a.push_remote(), "non-fast-forward push rejected");
        assert_eq!(run_in(&a, &["rev-parse", "HEAD"]).trim(), local_head);
        assert!(!app_a.pull_remote(), "diverged pull refused");
        assert_eq!(run_in(&a, &["rev-parse", "HEAD"]).trim(), local_head, "failed pull leaves HEAD");
        assert!(!run_in(&a, &["rev-list", "--merges", "HEAD"]).contains(&local_head));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn network_commands_fail_clearly_without_a_remote() {
        let dir = git_repo("noremote", &[("a.txt", "one\n")]);
        let mut app = App::load(dir.clone(), Some("a.txt".to_string()));
        assert!(!app.push_remote());
        assert!(app.status.as_ref().is_some_and(|(m, _)| m.contains("Push failed")));
        assert!(!app.pull_remote());
        assert!(app.status.as_ref().is_some_and(|(m, _)| m.contains("Pull failed") || m.contains("no tracking")));
        assert!(!app.fetch_remote());
        assert!(app.status.as_ref().is_some_and(|(m, _)| m.contains("Fetch failed")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn branch_rename_and_safe_delete_update_refs_and_lists() {
        let dir = git_repo("branches2", &[("a.txt", "one\n")]);
        run_in(&dir, &["branch", "feature"]);
        let mut app = App::load(dir.clone(), Some("a.txt".to_string()));
        assert!(app.branches.iter().any(|b| b.name == "feature" && !b.current));
        assert!(app.rename_branch("feature", "renamed"), "rename: {:?}", app.status);
        assert!(app.branches.iter().any(|b| b.name == "renamed" && !b.current));
        assert!(!app.branches.iter().any(|b| b.name == "feature"));
        assert_eq!(run_in(&dir, &["rev-parse", "refs/heads/renamed"]).trim().len(), 40);
        assert!(!app.rename_branch("renamed", "bad name"));
        assert!(app.status.as_ref().is_some_and(|(m, _)| m.contains("spaces")));
        assert!(app.branches.iter().any(|b| b.name == "renamed"), "invalid rename leaves branch");

        // Delete current branch is refused.
        assert!(!app.delete_branch("main"));
        assert!(app.status.as_ref().is_some_and(|(m, _)| m.contains("Cannot delete the current branch")));
        assert!(app.branches.iter().any(|b| b.name == "main" && b.current));

        // Merged branch deletes; unmerged branch is refused with git -d.
        assert!(app.delete_branch("renamed"), "merged branch deletes: {:?}", app.status);
        assert!(!app.branches.iter().any(|b| b.name == "renamed"));
        assert!(app.create_branch("feature2"));
        std::fs::write(dir.join("f.txt"), "feature only\n").unwrap();
        app.stage_file("f.txt");
        app.commit_msg = TextEdit::new("unmerged work");
        assert!(app.commit_staged());
        assert!(app.checkout_branch("main"));
        assert!(!app.delete_branch("feature2"), "unmerged branch must not be force-deleted");
        assert!(app.branches.iter().any(|b| b.name == "feature2"));
        assert_eq!(run_in(&dir, &["rev-parse", "refs/heads/feature2"]).trim().len(), 40);

        // Renaming the current branch updates HEAD and keeps the working tree.
        assert!(app.rename_branch("main", "trunk"));
        assert_eq!(app.branch, "trunk");
        assert_eq!(run_in(&dir, &["rev-parse", "--abbrev-ref", "HEAD"]).trim(), "trunk");
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "one\n");

        // Branch pickers exclude the current branch for deletion and open the right prompt.
        let mut tx = Tx::default();
        app.open_delete_branch_palette(&mut tx);
        assert_eq!(app.palette.as_ref().map(|p| p.kind), Some(PaletteKind::DeleteBranch));
        let rows = palette_rows(&app);
        assert!(rows.iter().all(|r| matches!(r, PaletteRow::Branch { current: false, .. })));
        let row = rows
            .into_iter()
            .find(|r| matches!(r, PaletteRow::Branch { name, .. } if name == "feature2"))
            .expect("non-current branch listed for deletion");
        run_palette_row(&mut app, row, &mut tx);
        assert!(matches!(
            app.prompt.as_ref().map(|p| &p.kind),
            Some(PromptKind::DeleteBranch { name }) if name == "feature2"
        ));
        app.cancel_prompt(&mut tx);
        app.open_rename_branch_palette(&mut tx);
        assert_eq!(app.palette.as_ref().map(|p| p.kind), Some(PaletteKind::RenameBranch));
        let row = palette_rows(&app)
            .into_iter()
            .find(|r| matches!(r, PaletteRow::Branch { name, .. } if name == "feature2"))
            .unwrap();
        run_palette_row(&mut app, row, &mut tx);
        assert!(matches!(
            app.prompt.as_ref().map(|p| &p.kind),
            Some(PromptKind::RenameBranch { old }) if old == "feature2"
        ));
        app.cancel_prompt(&mut tx);

        // Unmerged branch deletion requires an explicit second force-delete confirmation.
        assert!(app.create_branch("force-me"));
        std::fs::write(dir.join("force.txt"), "unmerged work\n").unwrap();
        app.stage_file("force.txt");
        app.commit_msg = TextEdit::new("unmerged force candidate");
        assert!(app.commit_staged());
        assert!(app.checkout_branch("trunk"));
        app.open_delete_branch_prompt("force-me".into(), &mut tx);
        app.submit_prompt(&mut tx);
        assert!(matches!(
            app.prompt.as_ref().map(|p| &p.kind),
            Some(PromptKind::ForceDeleteBranch { name }) if name == "force-me"
        ));
        assert!(app.branches.iter().any(|b| b.name == "force-me"), "safe delete did not force-delete");
        app.cancel_prompt(&mut tx);
        assert!(app.branches.iter().any(|b| b.name == "force-me"), "cancel keeps unmerged branch");
        app.open_delete_branch_prompt("force-me".into(), &mut tx);
        app.submit_prompt(&mut tx);
        assert!(matches!(app.prompt.as_ref().map(|p| &p.kind), Some(PromptKind::ForceDeleteBranch { .. })));
        app.submit_prompt(&mut tx);
        assert!(app.prompt.is_none());
        assert!(!app.branches.iter().any(|b| b.name == "force-me"), "force delete removes unmerged branch");
        assert!(git(&dir, &["show-ref", "--verify", "refs/heads/force-me"]).is_none());
        assert!(app.status.as_ref().is_some_and(|(m, _)| m.contains("Force deleted branch force-me")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rebase_conflict_continue_abort_and_guards() {
        let make_conflicted_rebase = |tag: &str| {
            let dir = git_repo(tag, &[("a.txt", "base\n")]);
            let base_branch = run_in(&dir, &["rev-parse", "--abbrev-ref", "HEAD"]).trim().to_string();
            run_in(&dir, &["checkout", "-q", "-b", "feature"]);
            std::fs::write(dir.join("a.txt"), "feature\n").unwrap();
            run_in(&dir, &["add", "."]);
            run_in(&dir, &["commit", "-q", "-m", "feature change"]);
            let feature_head = run_in(&dir, &["rev-parse", "HEAD"]).trim().to_string();
            run_in(&dir, &["checkout", "-q", &base_branch]);
            std::fs::write(dir.join("a.txt"), "main\n").unwrap();
            run_in(&dir, &["add", "."]);
            run_in(&dir, &["commit", "-q", "-m", "main change"]);
            run_in(&dir, &["checkout", "-q", "feature"]);
            let out = Command::new("git").arg("-C").arg(&dir).args(["rebase", "main"]).output().unwrap();
            assert!(!out.status.success(), "rebase must conflict");
            (dir, feature_head)
        };

        // Continue after resolving the conflict.
        let (dir, _) = make_conflicted_rebase("ops-rebase-continue");
        let mut app = App::load(dir.clone(), Some("a.txt".to_string()));
        app.rebuild_changes();
        assert_eq!(app.git_operation, GitOperation::Rebase);
        assert!(!app.merge_in_progress);
        assert_eq!(app.conflicts.len(), 1);
        assert!(!app.continue_git_operation(), "unresolved conflicts block continue");
        assert!(app.status.as_ref().is_some_and(|(m, _)| m.contains("Resolve 1 conflict")));
        app.resolve_conflict("a.txt", ConflictChoice::Theirs).unwrap();
        assert!(app.conflicts.is_empty());
        assert_eq!(app.git_operation, GitOperation::Rebase, "rebase stays active after resolving");
        app.commit_msg = TextEdit::new("during rebase");
        assert!(!app.commit_staged(), "commit box does not bypass Continue during rebase");
        assert!(app.status.as_ref().is_some_and(|(m, _)| m.contains("Rebase in progress")));
        assert!(app.continue_git_operation(), "continue succeeds after resolution: {:?}", app.status);
        assert_eq!(app.git_operation, GitOperation::None);
        assert!(app.conflicts.is_empty());
        assert_eq!(run_in(&dir, &["rev-parse", "--abbrev-ref", "HEAD"]).trim(), "feature");
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "feature\n");
        assert_eq!(run_in(&dir, &["log", "--format=%s"]).lines().next(), Some("feature change"));
        assert!(app.status.as_ref().is_some_and(|(m, _)| m.contains("Rebase continued")));
        let _ = std::fs::remove_dir_all(&dir);

        // Abort restores the original branch head and clears the operation.
        let (dir, feature_head) = make_conflicted_rebase("ops-rebase-abort");
        let mut app = App::load(dir.clone(), Some("a.txt".to_string()));
        app.rebuild_changes();
        assert_eq!(app.git_operation, GitOperation::Rebase);
        app.tabs[0].edit.replace_text("unsaved local edit\n".to_string());
        assert!(!app.abort_git_operation(), "dirty open tab blocks abort");
        assert!(app.status.as_ref().is_some_and(|(m, _)| m.contains("Save or discard unsaved edits")));
        let saved = app.tabs[0].saved.clone();
        app.tabs[0].edit.replace_text(saved);
        assert!(app.abort_git_operation(), "abort rebase: {:?}", app.status);
        assert_eq!(app.git_operation, GitOperation::None);
        assert!(app.conflicts.is_empty());
        assert_eq!(run_in(&dir, &["rev-parse", "HEAD"]).trim(), feature_head);
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "feature\n");
        assert!(app.status.as_ref().is_some_and(|(m, _)| m.contains("Aborted rebase")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cherry_pick_and_revert_conflicts_continue_and_abort() {
        let make_conflicted_cherry_pick = |tag: &str| {
            let dir = git_repo(tag, &[("a.txt", "base\n")]);
            let base_branch = run_in(&dir, &["rev-parse", "--abbrev-ref", "HEAD"]).trim().to_string();
            run_in(&dir, &["checkout", "-q", "-b", "side"]);
            std::fs::write(dir.join("a.txt"), "side\n").unwrap();
            run_in(&dir, &["add", "."]);
            run_in(&dir, &["commit", "-q", "-m", "side change"]);
            let side = run_in(&dir, &["rev-parse", "HEAD"]).trim().to_string();
            run_in(&dir, &["checkout", "-q", &base_branch]);
            std::fs::write(dir.join("a.txt"), "main\n").unwrap();
            run_in(&dir, &["add", "."]);
            run_in(&dir, &["commit", "-q", "-m", "main change"]);
            let out = Command::new("git")
                .arg("-C")
                .arg(&dir)
                .args(["cherry-pick", &side])
                .output()
                .unwrap();
            assert!(!out.status.success(), "cherry-pick must conflict");
            dir
        };

        let dir = make_conflicted_cherry_pick("ops-cherry-continue");
        let mut app = App::load(dir.clone(), Some("a.txt".to_string()));
        app.rebuild_changes();
        assert_eq!(app.git_operation, GitOperation::CherryPick);
        assert_eq!(app.conflicts.len(), 1);
        assert!(!app.continue_git_operation());
        app.resolve_conflict("a.txt", ConflictChoice::Theirs).unwrap();
        assert!(app.continue_git_operation(), "continue cherry-pick: {:?}", app.status);
        assert_eq!(app.git_operation, GitOperation::None);
        assert_eq!(run_in(&dir, &["log", "-1", "--format=%s"]).trim(), "side change");
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "side\n");
        assert!(app.status.as_ref().is_some_and(|(m, _)| m.contains("Cherry-pick continued")));
        let _ = std::fs::remove_dir_all(&dir);

        let dir = make_conflicted_cherry_pick("ops-cherry-abort");
        let before = run_in(&dir, &["rev-parse", "HEAD"]).trim().to_string();
        let mut app = App::load(dir.clone(), Some("a.txt".to_string()));
        app.rebuild_changes();
        assert_eq!(app.git_operation, GitOperation::CherryPick);
        assert!(app.abort_git_operation(), "abort cherry-pick: {:?}", app.status);
        assert_eq!(app.git_operation, GitOperation::None);
        assert!(app.conflicts.is_empty());
        assert_eq!(run_in(&dir, &["rev-parse", "HEAD"]).trim(), before);
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "main\n");
        assert!(app.status.as_ref().is_some_and(|(m, _)| m.contains("Aborted cherry-pick")));
        let _ = std::fs::remove_dir_all(&dir);

        // Revert conflict detection + abort (third commit touches the same line).
        let dir = git_repo("ops-revert", &[("a.txt", "base\n")]);
        std::fs::write(dir.join("a.txt"), "two\n").unwrap();
        run_in(&dir, &["add", "."]);
        run_in(&dir, &["commit", "-q", "-m", "two"]);
        let two = run_in(&dir, &["rev-parse", "HEAD"]).trim().to_string();
        std::fs::write(dir.join("a.txt"), "three\n").unwrap();
        run_in(&dir, &["add", "."]);
        run_in(&dir, &["commit", "-q", "-m", "three"]);
        let out = Command::new("git")
            .arg("-C")
            .arg(&dir)
            .args(["revert", "--no-edit", &two])
            .output()
            .unwrap();
        assert!(!out.status.success(), "revert must conflict");
        let mut app = App::load(dir.clone(), Some("a.txt".to_string()));
        app.rebuild_changes();
        assert_eq!(app.git_operation, GitOperation::Revert);
        assert!(app.abort_git_operation(), "abort revert: {:?}", app.status);
        assert_eq!(app.git_operation, GitOperation::None);
        assert!(app.conflicts.is_empty());
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "three\n");
        assert!(app.status.as_ref().is_some_and(|(m, _)| m.contains("Aborted revert")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn remote_branches_list_picker_and_tracking_checkout() {
        let base = temp_repo("remotebranches");
        let bare = base.join("remote.git");
        std::fs::create_dir_all(&bare).unwrap();
        run_in(&bare, &["init", "--bare", "-q"]);
        let seed = base.join("seed");
        init_repo_at(&seed);
        std::fs::write(seed.join("a.txt"), "one\n").unwrap();
        run_in(&seed, &["add", "."]);
        run_in(&seed, &["commit", "-q", "-m", "init"]);
        run_in(&seed, &["remote", "add", "origin", bare.to_str().unwrap()]);
        run_in(&seed, &["push", "-q", "-u", "origin", "main"]);
        let other = base.join("other");
        let clone_cmd = |args: &[&str], dest: &Path| {
            let out = Command::new("git").arg("clone").arg("-q").arg(&bare).arg(dest).args(args).output().unwrap();
            assert!(out.status.success(), "clone: {}", String::from_utf8_lossy(&out.stderr));
        };
        clone_cmd(&[], &other);
        run_in(&other, &["config", "user.email", "t@example.com"]);
        run_in(&other, &["config", "user.name", "T"]);
        run_in(&other, &["checkout", "-q", "-b", "feature/remote"]);
        std::fs::write(other.join("remote.txt"), "from remote branch\n").unwrap();
        run_in(&other, &["add", "."]);
        run_in(&other, &["commit", "-q", "-m", "remote feature"]);
        run_in(&other, &["push", "-q", "-u", "origin", "feature/remote"]);

        let local = base.join("local");
        clone_cmd(&[], &local);
        run_in(&local, &["config", "user.email", "t@example.com"]);
        run_in(&local, &["config", "user.name", "T"]);
        let mut app = App::load(local.clone(), Some("a.txt".to_string()));
        assert!(app.fetch_remote(), "fetch: {:?}", app.status);
        assert!(app.branches.iter().any(|b| b.name == "origin/feature/remote" && b.remote && !b.current));
        assert!(app.branches.iter().any(|b| b.name == "origin/main" && b.remote));
        assert!(!app.branches.iter().any(|b| b.name.ends_with("/HEAD")), "symbolic remote HEAD is skipped");

        let mut tx = Tx::default();
        app.open_branches_palette(&mut tx);
        let rows = palette_rows(&app);
        let remote_row = rows
            .iter()
            .find(|r| matches!(r, PaletteRow::Branch { name, remote: true, .. } if name == "origin/feature/remote"))
            .cloned()
            .expect("remote branch listed in picker");
        run_palette_row(&mut app, remote_row, &mut tx);
        assert_eq!(app.branch, "feature/remote", "remote branch checked out as local tracking branch");
        assert_eq!(std::fs::read_to_string(local.join("remote.txt")).unwrap(), "from remote branch\n");
        assert_eq!(
            run_in(&local, &["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{u}"]).trim(),
            "origin/feature/remote"
        );
        assert!(app.branches.iter().any(|b| b.name == "feature/remote" && b.current && !b.remote));
        assert!(app.branches.iter().any(|b| b.name == "origin/feature/remote" && b.remote));

        // Remote-tracking branches are not offered for rename/delete and are rejected programmatically.
        app.open_delete_branch_palette(&mut tx);
        assert!(palette_rows(&app).iter().all(|r| matches!(r, PaletteRow::Branch { remote: false, .. })));
        app.close_palette(&mut tx);
        app.open_rename_branch_palette(&mut tx);
        assert!(palette_rows(&app).iter().all(|r| matches!(r, PaletteRow::Branch { remote: false, .. })));
        app.close_palette(&mut tx);
        assert!(!app.delete_branch("origin/feature/remote"));
        assert!(app.status.as_ref().is_some_and(|(m, _)| m.contains("remote-tracking")));
        assert!(!app.force_delete_branch("origin/feature/remote"));
        assert!(!app.rename_branch("origin/feature/remote", "renamed-remote"));
        assert!(app.status.as_ref().is_some_and(|(m, _)| m.contains("remote-tracking")));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn pull_modes_merge_rebase_palette_and_persistence() {
        let base = temp_repo("pullmodes");
        let bare = base.join("remote.git");
        std::fs::create_dir_all(&bare).unwrap();
        run_in(&bare, &["init", "--bare", "-q"]);
        let a = base.join("a");
        init_repo_at(&a);
        std::fs::write(a.join("a.txt"), "one\n").unwrap();
        run_in(&a, &["add", "."]);
        run_in(&a, &["commit", "-q", "-m", "init"]);
        run_in(&a, &["remote", "add", "origin", bare.to_str().unwrap()]);
        run_in(&a, &["push", "-q", "-u", "origin", "main"]);
        let b = base.join("b");
        let out = Command::new("git").arg("clone").arg("-q").arg(&bare).arg(&b).output().unwrap();
        assert!(out.status.success());
        run_in(&b, &["config", "user.email", "t@example.com"]);
        run_in(&b, &["config", "user.name", "T"]);

        let mut app = App::load(a.clone(), Some("a.txt".to_string()));
        assert_eq!(app.pull_mode, PullMode::FfOnly, "fast-forward only is the default");
        assert_eq!(app.snapshot_settings().pull_mode.as_deref(), Some("ff-only"));

        // Diverge histories, choose merge mode through the pull-strategy palette, and pull.
        std::fs::write(b.join("remote1.txt"), "remote one\n").unwrap();
        run_in(&b, &["add", "."]);
        run_in(&b, &["commit", "-q", "-m", "remote one"]);
        run_in(&b, &["push", "-q"]);
        std::fs::write(a.join("local1.txt"), "local one\n").unwrap();
        app.stage_file("local1.txt");
        app.commit_msg = TextEdit::new("local one");
        assert!(app.commit_staged());
        let mut tx = Tx::default();
        run_in(&a, &["config", "pull.ff", "only"]);
        app.open_pull_mode_palette(&mut tx);
        assert_eq!(app.palette.as_ref().map(|p| p.kind), Some(PaletteKind::PullMode));
        let rows = palette_rows(&app);
        assert_eq!(rows.len(), 3);
        assert!(rows.iter().any(|r| matches!(r, PaletteRow::PullMode { mode: PullMode::FfOnly, current: true })));
        let merge_row = rows
            .iter()
            .find(|r| matches!(r, PaletteRow::PullMode { mode: PullMode::Merge, .. }))
            .cloned()
            .unwrap();
        run_palette_row(&mut app, merge_row, &mut tx);
        assert_eq!(app.pull_mode, PullMode::Merge);
        assert_eq!(app.snapshot_settings().pull_mode.as_deref(), Some("merge"));
        assert!(app.pull_remote(), "merge pull succeeds even with pull.ff=only configured: {:?}", app.status);
        assert_eq!(run_in(&a, &["rev-list", "--merges", "HEAD"]).lines().count(), 1);
        assert!(a.join("remote1.txt").exists() && a.join("local1.txt").exists());
        assert!(app.status.as_ref().is_some_and(|(m, _)| m.contains("Pulled (merge)")));
        let restored = App::load(a.clone(), None);
        let mut restored = restored;
        restored.apply_settings(&app.snapshot_settings(), false);
        assert_eq!(restored.pull_mode, PullMode::Merge, "merge pull mode persists through settings");

        // Rebase mode replays local work without adding a merge commit.
        std::fs::write(b.join("remote2.txt"), "remote two\n").unwrap();
        run_in(&b, &["add", "."]);
        run_in(&b, &["commit", "-q", "-m", "remote two"]);
        run_in(&b, &["push", "-q"]);
        std::fs::write(a.join("local2.txt"), "local two\n").unwrap();
        app.stage_file("local2.txt");
        app.commit_msg = TextEdit::new("local two");
        assert!(app.commit_staged());
        let merges_before = run_in(&a, &["rev-list", "--merges", "HEAD"]).lines().count();
        app.set_pull_mode(PullMode::Rebase);
        assert!(app.pull_remote(), "rebase pull: {:?}", app.status);
        assert!(a.join("remote2.txt").exists() && a.join("local2.txt").exists());
        let merges_after = run_in(&a, &["rev-list", "--merges", "HEAD"]).lines().count();
        assert_eq!(merges_after, 0, "rebase pull produces linear history without merge commits");
        assert!(merges_before >= 1, "fixture previously had a merge commit");
        let subjects = run_in(&a, &["log", "--format=%s"]);
        assert_eq!(subjects.lines().next(), Some("local two"), "local work is replayed on top");
        assert!(subjects.lines().any(|s| s == "remote two"), "remote work is in the rebased history");
        assert!(run_in(&a, &["merge-base", "--is-ancestor", "origin/main", "HEAD"]).trim().is_empty());
        assert!(app.status.as_ref().is_some_and(|(m, _)| m.contains("Pulled (rebase)")));
        let state_path = base.join("state.conf");
        app.enable_persistence(state_path.clone(), app.snapshot_settings(), false);
        app.set_pull_mode(PullMode::Rebase);
        app.flush_settings();
        assert_eq!(Settings::load(&state_path).pull_mode.as_deref(), Some("rebase"));
        let mut restored = App::load(a.clone(), None);
        restored.enable_persistence(state_path.clone(), Settings::load(&state_path), false);
        assert_eq!(restored.pull_mode, PullMode::Rebase);
        let mut bogus = App::load(a.clone(), None);
        bogus.apply_settings(&Settings::parse("pull_mode=bogus\n"), false);
        assert_eq!(bogus.pull_mode, PullMode::FfOnly, "invalid persisted pull mode keeps default");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn commit_history_parses_records_and_renders_in_the_history_pane() {
        let dir = git_repo("history", &[("a.txt", "one\n")]);
        std::fs::write(dir.join("a.txt"), "two\n").unwrap();
        run_in(&dir, &["add", "."]);
        run_in(&dir, &["commit", "-q", "-m", "second\twith tab"]);
        std::fs::write(dir.join("a.txt"), "three\n").unwrap();
        run_in(&dir, &["add", "."]);
        run_in(&dir, &["commit", "-q", "-m", "third with unicode — ✓"]);
        let mut app = App::load(dir.clone(), Some("a.txt".to_string()));
        app.show_history_view();
        assert!(app.show_history);
        assert_eq!(app.history.len(), 3, "three commits in history");
        assert_eq!(app.history[0].subject, "third with unicode — ✓");
        assert_eq!(app.history[1].subject, "second\twith tab");
        assert!(app.history[0].refs.contains("HEAD -> main"));
        assert!(!app.history[0].short.is_empty());
        assert!(app.history[0].hash.starts_with(&app.history[0].short));
        app.dark_override = Some(true);
        let mut rt = rune::Runtime::new(
            app,
            crate::ui::view,
            (1180.0, 760.0),
            rune::Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.find("history-header").is_some());
        assert!(rt.find("history-row-0").is_some());
        let texts: Vec<_> = rt.elements().iter().filter_map(|e| e.text.clone()).collect();
        assert!(texts.iter().any(|t| t.contains("Commit history")));
        assert!(texts.iter().any(|t| t.contains("third with unicode")));
        assert!(texts.iter().any(|t| t.contains("second\twith tab")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn history_selection_loads_commit_diffs_for_regular_root_empty_and_merge_commits() {
        use rune_kit::diff::FileStatus;
        let dir = git_repo("historydiff", &[("a.txt", "one\n")]);
        std::fs::write(dir.join("a.txt"), "two\n").unwrap();
        std::fs::write(dir.join("b.txt"), "bee\n").unwrap();
        run_in(&dir, &["add", "."]);
        run_in(&dir, &["commit", "-q", "-m", "second"]);
        std::fs::remove_file(dir.join("b.txt")).unwrap();
        std::fs::write(dir.join("c.txt"), "cee\n").unwrap();
        run_in(&dir, &["add", "-A"]);
        run_in(&dir, &["commit", "-q", "-m", "third"]);
        run_in(&dir, &["commit", "-q", "--allow-empty", "-m", "empty"]);
        let mut app = App::load(dir.clone(), Some("a.txt".to_string()));
        app.show_history_view();
        assert_eq!(app.history.len(), 4);
        assert_eq!(app.history_selected, Some(0), "newest commit auto-selected");
        assert!(app.history_diff.files().is_empty(), "empty commit has no file changes");
        assert!(app.history_error.is_none());

        // Third commit: b deleted, c added.
        app.select_history_commit(1);
        let files = app.history_diff.files();
        assert_eq!(files.len(), 2);
        assert!(files.iter().any(|f| f.path() == "b.txt" && f.status == FileStatus::Deleted));
        assert!(files.iter().any(|f| f.path() == "c.txt" && f.status == FileStatus::Added));
        assert_eq!(files.iter().map(|f| f.additions()).sum::<usize>(), 1);
        assert_eq!(files.iter().map(|f| f.deletions()).sum::<usize>(), 1);

        // Second commit: a modified, b added.
        app.select_history_commit(2);
        let files = app.history_diff.files();
        assert_eq!(files.len(), 2);
        assert!(files.iter().any(|f| f.path() == "a.txt" && f.status == FileStatus::Modified));
        assert!(files.iter().any(|f| f.path() == "b.txt" && f.status == FileStatus::Added));

        // Root commit uses --root so its added file has a diff.
        app.select_history_commit(3);
        let files = app.history_diff.files();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].path(), "a.txt");
        assert_eq!(files[0].status, FileStatus::Added);
        assert!(files[0].hunks.iter().any(|h| h.lines.iter().any(|l| l.text == "one")));

        // Split/unified mode applies to the history diff too.
        app.set_diff_mode(DiffMode::Split);
        assert_eq!(app.history_diff.mode(), DiffMode::Split);
        assert_eq!(app.diff.mode(), DiffMode::Split);

        // Refresh keeps the selected commit by hash even as indexes shift.
        let root_hash = app.history[3].hash.clone();
        run_in(&dir, &["commit", "-q", "--allow-empty", "-m", "another empty"]);
        app.load_history();
        assert_eq!(app.history_selected.and_then(|i| app.history.get(i)).map(|c| c.hash.as_str()), Some(root_hash.as_str()));
        let before = app.history_selected;
        app.select_history_commit(999);
        assert_eq!(app.history_selected, before, "invalid index leaves selection unchanged");

        // Escape clears a diff selection first, then closes the history pane.
        let line = app.history_diff.files()[0].hunks[0]
            .lines
            .iter()
            .find_map(|l| l.new.map(|n| (Side::New, n)).or_else(|| l.old.map(|n| (Side::Old, n))))
            .expect("root diff line");
        let lr = LineRef::new(line.0, line.1);
        app.history_diff.set_selection(Some(rune_kit::diff::LineRange { file: 0, start: lr, end: lr }));
        let mut tx = Tx::default();
        let esc = KeyEvent { key: Key::Escape, mods: Mods::default() };
        assert!(on_key(&mut app, &esc, &mut tx), "Escape clears the history diff selection");
        assert!(app.show_history, "history stays open while a selection was cleared");
        assert!(app.history_diff.selection().is_none());
        assert!(on_key(&mut app, &esc, &mut tx));
        assert!(!app.show_history, "second Escape closes history");

        // Merge commits diff against their first parent (no combined `diff --cc`).
        let branch = {
            let merge_dir = git_repo("historymerge", &[("a.txt", "one\n")]);
            let main_branch = run_in(&merge_dir, &["rev-parse", "--abbrev-ref", "HEAD"]).trim().to_string();
            std::fs::write(merge_dir.join("a.txt"), "main\n").unwrap();
            run_in(&merge_dir, &["add", "."]);
            run_in(&merge_dir, &["commit", "-q", "-m", "main change"]);
            run_in(&merge_dir, &["checkout", "-q", "-b", "feature", "HEAD~1"]);
            std::fs::write(merge_dir.join("feature.txt"), "feature\n").unwrap();
            run_in(&merge_dir, &["add", "."]);
            run_in(&merge_dir, &["commit", "-q", "-m", "feature work"]);
            run_in(&merge_dir, &["checkout", "-q", &main_branch]);
            run_in(&merge_dir, &["merge", "--no-ff", "-q", "-m", "merge feature", "feature"]);
            let mut merged = App::load(merge_dir.clone(), None);
            merged.show_history_view();
            assert_eq!(merged.history[0].subject, "merge feature");
            let files = merged.history_diff.files();
            assert!(
                files.iter().any(|f| f.path() == "feature.txt" && f.status == FileStatus::Added),
                "first-parent merge diff includes merged-in files: {:?}",
                files.iter().map(|f| f.path()).collect::<Vec<_>>()
            );
            let _ = std::fs::remove_dir_all(&merge_dir);
            main_branch
        };
        let _ = branch;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn commit_graph_rows_render_merge_branch_and_convergence() {
        let commit = |hash: &str, parents: &[&str]| CommitInfo {
            hash: hash.to_string(),
            short: hash.to_string(),
            author: "T".into(),
            date: "2026-01-01".into(),
            refs: String::new(),
            subject: hash.to_string(),
            parents: parents.iter().map(|p| p.to_string()).collect(),
        };
        let rows = commit_graph_rows(&[
            commit("merge", &["main", "topic"]),
            commit("main", &["base"]),
            commit("topic", &["base"]),
            commit("base", &[]),
        ]);
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[0].graph, "●─┐");
        assert_eq!(rows[0].lanes, 2);
        assert_eq!(rows[1].graph, "● │");
        assert_eq!(rows[2].graph, "┌─●");
        assert_eq!(rows[3].graph, "●");
        assert_eq!(rows[3].lanes, 1);

        let linear = commit_graph_rows(&[
            commit("c", &["b"]),
            commit("b", &["a"]),
            commit("a", &[]),
        ]);
        assert!(linear.iter().all(|r| r.graph == "●" && r.lanes == 1));
    }

    #[test]
    fn blame_porcelain_parser_handles_sha256_crlf_and_working_lines() {
        let sha256 = "a".repeat(64);
        let zero = "0".repeat(64);
        let fixture = format!(
            "{sha256} 1 1 1\nauthor Alice\nauthor-time 1700000000\nsummary Initial import\r\nfilename a.txt\n\tfirst\r\n{zero} 2 2 1\nauthor Not Committed Yet\nauthor-time 1700000001\nsummary Uncommitted changes\n\tsecond\n"
        );
        let lines = parse_blame_porcelain(&fixture);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].line, 1);
        assert_eq!(lines[0].short, "aaaaaaa");
        assert_eq!(lines[0].author, "Alice");
        assert_eq!(lines[0].date, "2023-11-14");
        assert_eq!(lines[0].summary, "Initial import");
        assert_eq!(lines[0].code, "first");
        assert_eq!(lines[1].line, 2);
        assert_eq!(lines[1].short, "working");
        assert_eq!(lines[1].author, "Not Committed Yet");
        assert_eq!(lines[1].code, "second");
    }

    #[test]
    fn blame_loads_live_history_synchronously_and_through_the_worker() {
        let dir = git_repo("blame", &[("a.txt", "one\ntwo\n")]);
        std::fs::write(dir.join("a.txt"), "one\nTWO\n").unwrap();
        run_in(&dir, &["add", "."]);
        run_in(&dir, &["commit", "-q", "-m", "second subject"]);
        let mut app = App::load(dir.clone(), Some("a.txt".to_string()));
        app.show_blame_view();
        assert!(app.show_history);
        assert_eq!(app.git_pane_tab, GitPaneTab::Blame);
        let blame = app.blame.as_ref().expect("sync blame loaded");
        assert_eq!(blame.rel, "a.txt");
        assert!(!blame.loading);
        assert!(blame.error.is_none());
        assert_eq!(blame.lines.len(), 2);
        assert_eq!(blame.lines[0].summary, "init");
        assert_eq!(blame.lines[0].author, "T");
        assert_eq!(blame.lines[0].code, "one");
        assert_eq!(blame.lines[0].date.len(), 10);
        assert_eq!(blame.lines[1].summary, "second subject");
        assert_eq!(blame.lines[1].code, "TWO");

        // Saving the active file while Blame is open reloads the blame view immediately.
        app.tabs[app.active]
            .edit
            .replace_text("one\nTWO\nthree\n".to_string());
        assert!(app.save_active());
        let blame = app.blame.as_ref().expect("blame still open");
        assert_eq!(blame.lines.len(), 3, "save refreshes blame line count");
        assert_eq!(blame.lines[2].code, "three");
        assert!(!blame.lines[2].summary.is_empty());

        // Async path wakes the runtime and ignores stale generations.
        let wakes = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let wakes2 = wakes.clone();
        app.set_git_waker(std::sync::Arc::new(move || {
            wakes2.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }));
        app.blame_gen = 10;
        app.blame_tx
            .send(BlameOutcome { generation: 9, rel: "a.txt".into(), result: Ok(Vec::new()) })
            .unwrap();
        assert!(!app.drain_blame_results(), "stale blame result ignored");
        app.load_blame();
        assert!(app.blame.as_ref().is_some_and(|b| b.loading));
        let mut tx = Tx::default();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while app.blame.as_ref().is_some_and(|b| b.loading) && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(2));
            poll(&mut app, 0.016, &mut tx);
        }
        assert!(!app.blame.as_ref().is_some_and(|b| b.loading), "worker blame completes");
        assert_eq!(app.blame.as_ref().unwrap().lines.len(), 3);
        assert!(wakes.load(std::sync::atomic::Ordering::SeqCst) >= 1, "blame worker wakes runtime");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn async_git_mutation_runs_off_thread_and_drops_busy_rejection() {
        let dir = git_repo("asyncgit", &[("a.txt", "a\n"), ("b.txt", "b\n")]);
        std::fs::write(dir.join("a.txt"), "a edited\n").unwrap();
        std::fs::write(dir.join("b.txt"), "b edited\n").unwrap();
        let mut app = App::load(dir.clone(), Some("a.txt".to_string()));
        let wakes = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let wakes2 = wakes.clone();
        app.set_git_waker(std::sync::Arc::new(move || {
            wakes2.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }));
        app.stage_file("a.txt");
        assert!(app.git_busy.is_some(), "mutating job queued");
        assert!(app.staged.is_empty(), "state changes only when poll drains the result");
        // A second mutation while busy is rejected without running.
        app.stage_file("b.txt");
        assert!(app.status.as_ref().is_some_and(|(m, _)| m.contains("Git busy")));
        let mut tx = Tx::default();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while app.git_busy.is_some() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(2));
            poll(&mut app, 0.016, &mut tx);
        }
        assert!(app.git_busy.is_none(), "job completes after poll");
        assert_eq!(app.staged.len(), 1);
        assert_eq!(app.staged[0].rel, "a.txt", "only the first job ran");
        assert!(app.unstaged.iter().any(|e| e.rel == "b.txt"), "busy-rejected second job did not run");
        assert!(wakes.load(std::sync::atomic::Ordering::SeqCst) >= 1, "worker wakes the runtime");
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "a edited\n");

        // Commit input edited while the job is in flight is not clobbered.
        app.stage_file("b.txt");
        while app.git_busy.is_some() {
            std::thread::sleep(std::time::Duration::from_millis(2));
            poll(&mut app, 0.016, &mut tx);
        }
        app.commit_msg = TextEdit::new("original message");
        assert!(app.commit_staged());
        assert!(app.git_busy.is_some());
        app.commit_msg = TextEdit::new("new draft");
        while app.git_busy.is_some() {
            std::thread::sleep(std::time::Duration::from_millis(2));
            poll(&mut app, 0.016, &mut tx);
        }
        assert_eq!(app.commit_msg.text, "new draft", "in-flight commit does not erase newer draft");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn amend_commit_reuses_message_and_includes_staged_changes() {
        let dir = git_repo("amend", &[("a.txt", "one\n")]);
        std::fs::write(dir.join("a.txt"), "one\ntwo\n").unwrap();
        let mut app = App::load(dir.clone(), Some("a.txt".to_string()));
        app.stage_file("a.txt");
        app.commit_amend = true;
        app.commit_msg = TextEdit::new("amended subject");
        assert!(app.commit_staged(), "amend commit succeeds");
        assert!(!app.commit_amend, "amend flag resets after commit");
        let out = Command::new("git")
            .arg("-C")
            .arg(&dir)
            .args(["log", "-1", "--pretty=%s"])
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "amended subject");
        assert_eq!(app.change_count(), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn masking_keeps_symbols_words_and_rename_out_of_strings_and_comments() {
        let rs = "fn real() {\n    let s = \"fn fake() { real(); }\";\n    let r = r#\"struct Nope; real();\"#;\n    // fn comment_real() { real(); }\n    /* real(); fn block_fake() {} */\n    real();\n}\n";
        let syms = document_symbols(rs, "m.rs");
        assert_eq!(syms.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), vec!["real"]);
        let pool = completion_candidates(rs, "m.rs");
        assert!(pool.iter().any(|i| i.label == "real"));
        assert!(!pool.iter().any(|i| i.label == "fake" || i.label == "comment_real" || i.label == "Nope"));
        let hits = find_code_occurrences(rs, "m.rs", "real");
        assert_eq!(hits.len(), 2, "definition and call only: {hits:?}");
        for (a, b) in hits {
            assert_eq!(&rs[a..b], "real");
        }
        assert!(is_in_masked_region(rs, "m.rs", rs.find("fake").unwrap()));
        assert!(!is_in_masked_region(rs, "m.rs", rs.find("fn real").unwrap() + 4));

        // Markdown fences, frontmatter and HTML comments never contribute headings.
        let md = "---\ntitle: x\n# Meta\n---\n# Real\n```rust\n# Not heading\nfn hidden() {}\n```\n## Second\n<!--\n# Hidden\n-->\n";
        let syms = document_symbols(md, "README.md");
        assert_eq!(syms.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), vec!["Real", "Second"]);

        // Nested functions stay functions; impl/trait methods are classified by container state.
        let rust = "fn outer() {\n    fn inner() {}\n}\nimpl A {\n    fn method(&self) {}\n}\n";
        let syms = document_symbols(rust, "n.rs");
        assert!(syms.iter().any(|s| s.name == "inner" && s.kind == SymbolKind::Function));
        assert!(syms.iter().any(|s| s.name == "method" && s.kind == SymbolKind::Method));

        // Python triple-quoted docstrings are masked and nested defs are not methods.
        let py = "class Service:\n    \"\"\"\ndef fake(): pass\n\"\"\"\n    def run(self):\n        def inner():\n            pass\n        return inner\n";
        let syms = document_symbols(py, "s.py");
        assert!(syms.iter().all(|s| s.name != "fake"));
        assert!(syms.iter().any(|s| s.name == "run" && s.kind == SymbolKind::Method));
        assert!(syms.iter().any(|s| s.name == "inner" && s.kind == SymbolKind::Function));

        // JS strings, templates and comments do not produce declarations.
        let js = "// function nope() {}\nconst msg = `function hidden() {}`;\nexport function ok() {}\n";
        let syms = document_symbols(js, "a.js");
        assert_eq!(syms.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), vec!["msg", "ok"]);
        // Plain text is not code: no generic symbol heuristics.
        assert!(document_symbols("function prose is nice\nclass story\n", "notes.txt").is_empty());
    }

    #[test]
    fn rename_prompt_refuses_strings_preserves_crlf_and_undoes_once() {
        let dir = temp_repo("renamemask");
        let src = "fn foo() {\r\n    let s = \"foo\";\r\n    /* foo */\r\n    foo();\r\n    foobar();\r\n}\r\n";
        std::fs::write(dir.join("code.rs"), src).unwrap();
        let mut app = App::load(dir.clone(), Some("code.rs".to_string()));
        let mut tx = Tx::default();
        let string_pos = app.tabs[0].edit.text.find("\"foo\"").unwrap() + 2;
        app.tabs[0].edit.set_caret(string_pos);
        app.open_rename_symbol_prompt(&mut tx);
        assert!(app.prompt.is_none(), "rename refuses a caret inside a string");
        assert!(app.status.as_ref().is_some_and(|(m, _)| m.contains("string or comment")));

        let call_pos = app.tabs[0].edit.text.find("    foo();").unwrap() + 5;
        app.tabs[0].edit.set_caret(call_pos);
        app.open_rename_symbol_prompt(&mut tx);
        assert!(matches!(
            app.prompt.as_ref().map(|p| &p.kind),
            Some(PromptKind::RenameSymbol { old }) if old == "foo"
        ));
        app.prompt.as_mut().unwrap().input.replace_text("bar");
        app.submit_prompt(&mut tx);
        let renamed = app.tabs[0].edit.text.clone();
        assert_eq!(
            renamed,
            "fn bar() {\r\n    let s = \"foo\";\r\n    /* foo */\r\n    bar();\r\n    foobar();\r\n}\r\n",
            "only whole-word code occurrences change; CRLF and strings/comments stay intact"
        );
        assert!(renamed.matches("\r\n").count() == src.matches("\r\n").count());
        app.tabs[0].edit.undo();
        assert_eq!(app.tabs[0].edit.text, src, "one undo restores the file exactly");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn snippet_renderer_expands_placeholders_indentation_and_escapes() {
        let (text, ph, caret) = render_snippet("fn ${1:name}(${2}) {\n    $0\n}", "    ", "\n");
        assert_eq!(text, "fn name() {\n        \n    }");
        let (a, b) = ph.expect("first placeholder selected");
        assert_eq!(&text[a..b], "name");
        let caret = caret.expect("final caret recorded");
        assert!(text[..caret].ends_with("        "), "final caret sits on indented body line");

        // Lowest numbered placeholder wins even when written later in the template.
        let (text, ph, _) = render_snippet("${2:second} ${1:first}", "", "\n");
        assert_eq!(text, "second first");
        let (a, b) = ph.unwrap();
        assert_eq!(&text[a..b], "first");
        // No numbered tabstop: final caret position is returned instead.
        let (text, ph, caret) = render_snippet("x = $0;", "", "\n");
        assert_eq!(text, "x = ;");
        assert!(ph.is_none());
        assert_eq!(caret, Some(4));
        // Empty placeholder gives an empty selection at its position.
        let (text, ph, _) = render_snippet("f(${1})", "", "\n");
        let (a, b) = ph.unwrap();
        assert_eq!(a, b);
        assert_eq!(text, "f()");
        // Escaped dollar and braces stay literal.
        let (text, ph, _) = render_snippet(r"cost \${1:5}", "", "\n");
        assert_eq!(text, "cost ${1:5}");
        assert!(ph.is_none());
        // CRLF files keep CRLF for every inserted line break and placeholder offset.
        let (text, ph, _) = render_snippet("fn ${1:name}() {\n    $0\n}", "  ", "\r\n");
        assert_eq!(text, "fn name() {\r\n      \r\n  }");
        let (a, b) = ph.unwrap();
        assert_eq!(&text[a..b], "name");
        assert!(!text.replace("\r\n", "").contains('\n'));
    }

    #[test]
    fn completion_snippets_keep_exact_triggers_insert_and_select_placeholders() {
        let rust = completion_candidates("", "a.rs");
        let fn_item = rust.iter().find(|i| i.label == "fn").expect("rust fn snippet");
        assert_eq!(fn_item.kind, CompletionKind::Snippet);
        assert!(fn_item.template.is_some());
        assert!(
            !rust.iter().any(|i| i.label == "fn" && i.kind == CompletionKind::Keyword),
            "snippet supersedes duplicate keyword"
        );
        let visible = visible_completion_items(&rust, "fn");
        assert!(
            visible.iter().any(|i| i.label == "fn" && i.kind == CompletionKind::Snippet),
            "exact snippet trigger is not hidden by the duplicate-prefix filter"
        );
        let ts = completion_candidates("", "a.ts");
        assert!(ts.iter().any(|i| i.label == "interface" && i.kind == CompletionKind::Snippet));
        assert!(ts.iter().any(|i| i.label == "type" && i.kind == CompletionKind::Snippet));
        let js = completion_candidates("", "a.js");
        assert!(!js.iter().any(|i| i.label == "interface" && i.kind == CompletionKind::Snippet));
        let md = completion_candidates("# Title\n", "README.md");
        assert!(md.iter().any(|i| i.label == "h2" && i.kind == CompletionKind::Snippet));
        assert!(completion_candidates("", "notes.txt")
            .iter()
            .all(|i| i.kind != CompletionKind::Snippet));

        let dir = temp_repo("snippets");
        std::fs::write(dir.join("a.rs"), "fn main() {\n    \n}\n").unwrap();
        let mut app = App::load(dir.clone(), Some("a.rs".to_string()));
        let pos = app.tabs[0].edit.text.find("    \n").unwrap() + 4;
        app.tabs[0].edit.undo_group(|edit| {
            edit.set_selection(pos, pos);
            edit.insert("fn");
        });
        let mut tx = Tx::default();
        assert!(app.open_completion(&mut tx));
        let state = app.completion.as_ref().unwrap();
        assert_eq!(state.prefix, "fn");
        assert!(state.items.iter().any(|i| i.label == "fn" && i.kind == CompletionKind::Snippet));
        let index = state.items.iter().position(|i| i.label == "fn").unwrap();
        app.completion.as_mut().unwrap().selected = index;
        assert!(app.accept_completion());
        assert_eq!(
            app.tabs[0].edit.text,
            "fn main() {\n    fn name() {\n        \n    }\n}\n"
        );
        assert_eq!(app.tabs[0].edit.selected(), "name", "first placeholder is selected");
        app.tabs[0].edit.insert("greet");
        assert_eq!(
            app.tabs[0].edit.text,
            "fn main() {\n    fn greet() {\n        \n    }\n}\n",
            "typing replaces the selected placeholder"
        );
        app.tabs[0].edit.undo();
        assert!(app.tabs[0].edit.text.contains("fn name() {"));
        app.tabs[0].edit.undo();
        assert!(app.tabs[0].edit.text.contains("    fn\n"), "snippet expansion is one undo step");

        // Snippet expansion preserves CRLF file line endings.
        std::fs::write(dir.join("crlf.rs"), "fn main() {\r\n    \r\n}\r\n").unwrap();
        let mut crlf = App::load(dir.clone(), Some("crlf.rs".to_string()));
        let pos = crlf.tabs[0].edit.text.find("    \r\n").unwrap() + 4;
        crlf.tabs[0].edit.undo_group(|edit| {
            edit.set_selection(pos, pos);
            edit.insert("fn");
        });
        assert!(crlf.open_completion(&mut tx));
        let idx = crlf
            .completion
            .as_ref()
            .unwrap()
            .items
            .iter()
            .position(|i| i.label == "fn")
            .unwrap();
        crlf.completion.as_mut().unwrap().selected = idx;
        assert!(crlf.accept_completion());
        assert_eq!(
            crlf.tabs[0].edit.text,
            "fn main() {\r\n    fn name() {\r\n        \r\n    }\r\n}\r\n"
        );
        assert_eq!(crlf.tabs[0].edit.selected(), "name");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn signature_help_detects_calls_active_parameter_and_languages() {
        let rust_src = "fn greet(name: &str, count: usize) -> String {\n    String::new()\n}\nfn main() {\n    greet(\"x\", );\n}\n";
        let caret = rust_src.find("greet(\"x\", ").unwrap() + "greet(\"x\", ".len();
        let sig = signature_help_at(rust_src, "m.rs", caret).unwrap();
        assert_eq!(sig.name, "greet");
        assert_eq!(sig.params, vec!["name: &str", "count: usize"]);
        assert_eq!(sig.return_type.as_deref(), Some("String"));
        assert_eq!(sig.active_param, 1);
        let first = rust_src.find("greet(").unwrap() + "greet(".len();
        assert_eq!(signature_help_at(rust_src, "m.rs", first).unwrap().active_param, 0);

        // Nested calls count only commas in the innermost call.
        let nested = "fn outer(a: i32, b: i32) -> i32 { a }\nfn inner(x: i32, y: i32) -> i32 { x }\nfn main() { outer(inner(1, 2), ) ; }";
        let caret = nested.find("outer(inner(1, 2), ").unwrap() + "outer(inner(1, 2), ".len();
        let sig = signature_help_at(nested, "n.rs", caret).unwrap();
        assert_eq!(sig.name, "outer");
        assert_eq!(sig.active_param, 1);

        let py = "def connect(host: str, port: int = 8080) -> bool:\n    return True\nconnect(\"x\", ";
        let sig = signature_help_at(py, "a.py", py.len()).unwrap();
        assert_eq!(sig.name, "connect");
        assert_eq!(sig.params, vec!["host: str", "port: int = 8080"]);
        assert_eq!(sig.return_type.as_deref(), Some("bool"));
        assert_eq!(sig.active_param, 1);

        let ts = "export function send(url: string, retries: number): Promise<void> {}\nsend(\"a\", ";
        let sig = signature_help_at(ts, "a.ts", ts.len()).unwrap();
        assert_eq!(sig.name, "send");
        assert_eq!(sig.params, vec!["url: string", "retries: number"]);
        assert_eq!(sig.return_type.as_deref(), Some("Promise<void>"));
        assert_eq!(sig.active_param, 1);

        let go = "package main\nfunc Add(a int, b int) int {\n    return a + b\n}\nfunc main() { Add(1, ";
        let sig = signature_help_at(go, "a.go", go.len()).unwrap();
        assert_eq!(sig.name, "Add");
        assert_eq!(sig.params, vec!["a int", "b int"]);
        assert_eq!(sig.return_type.as_deref(), Some("int"));
        assert_eq!(sig.active_param, 1);

        // Arrays, object/brace arguments and nested calls do not miscount outer commas.
        for call in ["foo([1, 2], ", "foo({ a: 1 }, ", "foo(bar[1, 2], "] {
            let src = format!("fn foo(a: i32, b: i32) {{}}\nfn main() {{ {call}) }}");
            let sig = signature_help_at(&src, "a.rs", src.find(call).unwrap() + call.len()).unwrap();
            assert_eq!(sig.name, "foo");
            assert_eq!(sig.active_param, 1, "call: {call}");
        }
        // Signature sync is gated on editor focus and caches unchanged caret snapshots.
        let focus_dir = temp_repo("sigfocus");
        std::fs::write(focus_dir.join("f.rs"), rust_src).unwrap();
        let mut app = App::load(focus_dir.clone(), Some("f.rs".to_string()));
        let call_caret = rust_src.find("greet(\"x\", ").unwrap() + "greet(\"x\", ".len();
        app.tabs[0].edit.set_caret(call_caret);
        app.editor_field_focused = true;
        assert!(app.sync_signature_help());
        assert_eq!(app.signature.as_ref().map(|s| s.name.as_str()), Some("greet"));
        assert!(!app.sync_signature_help(), "unchanged caret reuses cached signature");
        app.editor_field_focused = false;
        assert!(app.sync_signature_help());
        assert!(app.signature.is_none(), "blur hides signature help");
        app.editor_field_focused = true;
        assert!(app.sync_signature_help());
        assert!(app.signature.is_some(), "refocus restores cached signature");
        let _ = std::fs::remove_dir_all(&focus_dir);

        // Strings/comments, unknown functions, plain text and outside-call positions produce no hint.
        let string_call = "fn greet(name: &str) {}\nfn main() { let s = \"greet(\"; }";
        let in_str = string_call.find("greet(\"").unwrap() + "greet(".len();
        assert!(signature_help_at(string_call, "s.rs", in_str).is_none());
        assert!(signature_help_at("fn greet(name: &str) {}\nunknown(", "s.rs", 35).is_none());
        assert!(signature_help_at("fn greet(name: &str) {}", "not.txt", 15).is_none());
        assert!(signature_help_at(rust_src, "m.rs", 0).is_none());
    }

    #[test]
    fn completion_supports_fuzzy_abbreviations_midword_replacement_and_blocks_literals() {
        let pool = vec![
            CompletionItem { label: "parse_file_bytes".into(), detail: String::new(), kind: CompletionKind::Symbol, template: None, insert_text: None, filter_text: None, sort_text: None, edit_range: None },
            CompletionItem { label: "format".into(), detail: String::new(), kind: CompletionKind::Keyword, template: None, insert_text: None, filter_text: None, sort_text: None, edit_range: None },
        ];
        let filtered = filter_completion_items(&pool, "pfb");
        assert_eq!(filtered.first().map(|i| i.label.as_str()), Some("parse_file_bytes"));
        assert!(filter_completion_items(&pool, "zzz").is_empty());

        let dir = temp_repo("completionctx");
        let src = "fn parse_payload(x: i32) -> i32 { x }\nfn main() {\n    let y = parse_payload(1);\n    let s = \"parse\";\n}\n";
        std::fs::write(dir.join("ctx.rs"), src).unwrap();
        let mut app = App::load(dir.clone(), Some("ctx.rs".to_string()));
        let mut tx = Tx::default();
        let mid = app.tabs[0].edit.text.find("parse_payload(1)").unwrap() + 4;
        app.tabs[0].edit.set_caret(mid);
        assert!(app.open_completion(&mut tx));
        let state = app.completion.as_ref().unwrap();
        assert_eq!(state.prefix, "pars");
        assert_eq!(state.items[0].label, "parse_payload");
        assert!(app.accept_completion());
        assert!(
            app.tabs[0].edit.text.contains("let y = parse_payload(1);"),
            "mid-word accept replaces the whole identifier without duplicating its suffix: {}",
            app.tabs[0].edit.text
        );
        let in_string = app.tabs[0].edit.text.find("\"parse\"").unwrap() + 2;
        app.tabs[0].edit.set_caret(in_string);
        assert!(!app.open_completion(&mut tx), "completion is suppressed inside string literals");
        assert!(app.completion.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn document_symbols_extract_rust_python_js_go_and_markdown() {
        let rs = r#"pub struct Config {
}

impl Config {
    pub(crate) async fn load(&self) -> Self {
        Config {}
    }
}

const MAX: usize = 3;
mod util {
}
// fn commented_out() {}
"#;
        let syms = document_symbols(rs, "src/lib.rs");
        let pairs: Vec<(&str, SymbolKind)> = syms.iter().map(|s| (s.name.as_str(), s.kind)).collect();
        assert_eq!(
            pairs,
            vec![
                ("Config", SymbolKind::Struct),
                ("load", SymbolKind::Method),
                ("MAX", SymbolKind::Const),
                ("util", SymbolKind::Module),
            ]
        );
        for s in &syms {
            assert_eq!(&rs[s.byte..s.byte + s.name.len()], s.name, "byte offsets point at the symbol");
        }

        let py = "class Task:\n    def run(self):\n        pass\n\ndef helper():\n    pass\n";
        let syms = document_symbols(py, "demo.py");
        assert_eq!(
            syms.iter().map(|s| (s.name.as_str(), s.kind)).collect::<Vec<_>>(),
            vec![
                ("Task", SymbolKind::Class),
                ("run", SymbolKind::Method),
                ("helper", SymbolKind::Function),
            ]
        );

        let ts = "export async function load() {}\ninterface Row { id: number }\nclass Store {\n  get(id: number) { return id; }\n}\nconst count = 1;\n";
        let syms = document_symbols(ts, "web/app.ts");
        assert!(syms.iter().any(|s| s.name == "load" && s.kind == SymbolKind::Function));
        assert!(syms.iter().any(|s| s.name == "Row" && s.kind == SymbolKind::Interface));
        assert!(syms.iter().any(|s| s.name == "Store" && s.kind == SymbolKind::Class));
        assert!(syms.iter().any(|s| s.name == "get" && s.kind == SymbolKind::Method));
        assert!(syms.iter().any(|s| s.name == "count" && s.kind == SymbolKind::Const));

        let go = "package main\n\ntype Server struct {}\ntype Handler interface {}\nfunc (s *Server) Start() {}\nfunc main() {}\n";
        let syms = document_symbols(go, "main.go");
        assert!(syms.iter().any(|s| s.name == "Server" && s.kind == SymbolKind::Struct));
        assert!(syms.iter().any(|s| s.name == "Handler" && s.kind == SymbolKind::Interface));
        assert!(syms.iter().any(|s| s.name == "Start" && s.kind == SymbolKind::Method));
        assert!(syms.iter().any(|s| s.name == "main" && s.kind == SymbolKind::Function));

        let md = "# Title\n\n## Usage ##\nplain\n### Deep Dive\n";
        let syms = document_symbols(md, "README.md");
        assert_eq!(
            syms.iter().map(|s| (s.name.as_str(), s.kind, s.line)).collect::<Vec<_>>(),
            vec![
                ("Title", SymbolKind::Heading, 0),
                ("Usage", SymbolKind::Heading, 2),
                ("Deep Dive", SymbolKind::Heading, 4),
            ]
        );
    }

    #[test]
    fn identifier_helpers_handle_boundaries_and_unicode() {
        assert_eq!(identifier_prefix_at("let total = calc", 16).2, "calc");
        assert_eq!(identifier_prefix_at("let x = ", 8).2, "");
        let (a, b, name) = identifier_at_caret("fn greeter() {}", 5).unwrap();
        assert_eq!((a, b, name.as_str()), (3, 10, "greeter"));
        let text = "αβ αβγ αβ";
        assert_eq!(find_identifier_occurrences(text, "αβ").len(), 2, "Unicode whole-word occurrences");
        assert!(valid_identifier("_naïve1"));
        assert!(valid_identifier("$el"));
        assert!(!valid_identifier("1bad"));
        assert!(!valid_identifier("two words"));
        assert!(!valid_identifier(""));
        assert!(identifier_at_caret("   ", 2).is_none());
    }

    #[test]
    fn completion_filters_accepts_and_undoes_as_one_edit() {
        let dir = temp_repo("completion");
        let src = "fn calculate_total(items: &[i32]) -> i32 { items.iter().sum() }\nfn main() {\n    let x = calc;\n    let y = calculate_totals(1);\n}\n";
        std::fs::write(dir.join("calc.rs"), src).unwrap();
        let mut app = App::load(dir.clone(), Some("calc.rs".to_string()));
        let pos = app.tabs[0].edit.text.find("= calc;").unwrap() + "= calc".len();
        app.tabs[0].edit.set_caret(pos);
        let mut tx = Tx::default();
        assert!(app.open_completion(&mut tx), "completion opens for a typed prefix");
        let state = app.completion.as_ref().unwrap();
        assert_eq!(state.prefix, "calc");
        assert_eq!(state.items[0].label, "calculate_total", "symbol match ranked first");
        assert!(
            filter_completion_items(&state.all, "CALC").iter().any(|i| i.label == "calculate_total"),
            "filtering is case-insensitive"
        );
        assert!(!state.items.iter().any(|i| i.label == "calculate_totals" && i.label == "calculate_total"));
        assert!(app.accept_completion());
        assert!(app.completion.is_none());
        assert!(
            app.tabs[0].edit.text.contains("let x = calculate_total;"),
            "accepted completion replaces only the typed prefix: {}",
            app.tabs[0].edit.text
        );
        assert!(app.tabs[0].edit.text.contains("let y = calculate_totals(1);"));
        app.tabs[0].edit.undo();
        assert!(app.tabs[0].edit.text.contains("let x = calc;"), "accept is one undoable edit");
        // Whitespace prefix has no item after filtering keywords? 'zzzz' filters to nothing.
        app.tabs[0].edit.set_caret(pos);
        app.tabs[0].edit.replace_text("zzzz".to_string());
        app.tabs[0].edit.set_caret(4);
        assert!(!app.open_completion(&mut tx), "no candidates still open the popup");
        assert!(app.completion.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn workspace_symbols_filter_multiple_files_revalidate_jumps_and_discard_stale_results() {
        let dir = temp_repo("wssymbols");
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("src/a.rs"), "fn alpha() {}\nfn shared() {}\n").unwrap();
        std::fs::write(dir.join("src/b.py"), "def beta():\n    pass\n").unwrap();
        std::fs::write(dir.join("src/c.rs"), "fn shared() {}\n").unwrap();
        std::fs::write(dir.join("README.md"), "# Guide\n\n## Setup\n").unwrap();
        std::fs::write(dir.join("notes.txt"), "fn prose() {}\n").unwrap();
        let big = format!("fn big_hidden() {{}}\n{}", "x".repeat(WS_MAX_BYTES + 10));
        std::fs::write(dir.join("big.rs"), big).unwrap();
        std::fs::write(dir.join("bad.rs"), [0xff, 0xfe, 0x00, 0x01]).unwrap();

        let mut app = App::load(dir.clone(), Some("src/a.rs".to_string()));
        let mut tx = Tx::default();
        app.open_workspace_symbol_palette(&mut tx);
        assert_eq!(app.palette.as_ref().map(|p| p.kind), Some(PaletteKind::WorkspaceSymbols));
        assert!(!app.workspace_symbols_pending, "sync fallback indexes without a waker");
        assert!(app.workspace_symbols_error.is_none());
        assert!(app.workspace_symbols_truncated, "oversized file marks the index truncated");
        let rows = palette_rows(&app);
        let names: Vec<&str> = rows
            .iter()
            .filter_map(|r| match r {
                PaletteRow::WorkspaceSymbol { symbol, .. } => Some(symbol.name.as_str()),
                _ => None,
            })
            .collect();
        assert!(names.contains(&"alpha") && names.contains(&"beta") && names.contains(&"Guide") && names.contains(&"Setup"));
        assert!(!names.contains(&"prose"), "plain text files are not treated as code");
        assert!(!names.contains(&"big_hidden"), "oversized files are skipped");
        let shared: Vec<&str> = rows
            .iter()
            .filter_map(|r| match r {
                PaletteRow::WorkspaceSymbol { rel, symbol } if symbol.name == "shared" => Some(rel.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(shared.len(), 2, "same symbol name in two files stays two rows: {shared:?}");
        assert!(shared.contains(&"src/a.rs") && shared.contains(&"src/c.rs"));

        app.palette.as_mut().unwrap().query.replace_text("beta");
        let rows = palette_rows(&app);
        assert_eq!(rows.len(), 1);
        assert!(matches!(&rows[0], PaletteRow::WorkspaceSymbol { rel, symbol } if rel == "src/b.py" && symbol.name == "beta"));
        run_palette_row(&mut app, rows[0].clone(), &mut tx);
        assert_eq!(app.active_tab().map(|t| t.rel.as_str()), Some("src/b.py"));
        assert_eq!(app.active_tab().unwrap().edit.selected(), "beta");

        // A stale byte offset is revalidated against the current buffer after text moves.
        app.tabs[0].edit.replace_text("// moved\nfn alpha() {}\n".to_string());
        let stale = DocumentSymbol { name: "alpha".into(), kind: SymbolKind::Function, line: 0, col: 0, byte: 0 };
        app.go_to_workspace_symbol("src/a.rs".into(), stale, &mut tx);
        assert_eq!(app.active_tab().map(|t| t.rel.as_str()), Some("src/a.rs"));
        let tab = app.active_tab().unwrap();
        assert_eq!(tab.edit.selected(), "alpha");
        assert_eq!(tab.edit.line_of_byte(tab.edit.focus), 1, "jump follows the moved symbol");
        assert!(app.status.as_ref().is_some_and(|(m, _)| m.contains("src/a.rs:2")));

        // A symbol removed since indexing opens the file at the remembered line without selecting.
        let gone = DocumentSymbol { name: "gone".into(), kind: SymbolKind::Function, line: 0, col: 0, byte: 0 };
        app.go_to_workspace_symbol("src/a.rs".into(), gone, &mut tx);
        assert_eq!(app.active_tab().unwrap().edit.selected(), "");
        assert!(app.status.as_ref().is_some_and(|(m, _)| m.contains("no longer present")));

        // Close invalidates a pending result with the old generation; stale results are dropped.
        app.open_workspace_symbol_palette(&mut tx);
        let old_gen = app.workspace_symbols_gen;
        let old_hits = app.workspace_symbols.clone();
        app.close_palette(&mut tx);
        let fake = WorkspaceSymbolOutcome {
            hits: vec![WorkspaceSymbolHit {
                rel: "src/b.py".into(),
                symbol: DocumentSymbol { name: "ghost".into(), kind: SymbolKind::Function, line: 0, col: 0, byte: 0 },
            }],
            truncated: false,
            error: None,
        };
        app.workspace_symbols_tx.send((old_gen, fake)).unwrap();
        assert!(!app.drain_workspace_symbol_results());
        assert_eq!(app.workspace_symbols, old_hits, "stale generation ignored after close");

        // Pure scan honors cancellation and unsaved open-buffer text.
        let files = vec!["src/a.rs".to_string()];
        let cancelled = workspace_symbols_scan(
            &dir,
            &files,
            &HashMap::new(),
            &std::sync::atomic::AtomicBool::new(true),
        );
        assert!(cancelled.hits.is_empty(), "pre-cancelled scan returns no hits");
        let mut open = HashMap::new();
        open.insert("src/a.rs".to_string(), "fn unsaved_fn() {}\n".to_string());
        let shadowed = workspace_symbols_scan(
            &dir,
            &files,
            &open,
            &std::sync::atomic::AtomicBool::new(false),
        );
        assert_eq!(shadowed.hits.len(), 1);
        assert_eq!(shadowed.hits[0].symbol.name, "unsaved_fn");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn symbol_palette_navigates_and_rename_is_whole_word_and_undoable() {
        let dir = temp_repo("symbols");
        let src = "fn calculate_total(items: &[i32]) -> i32 {\n    items.iter().sum()\n}\n\nfn main() {\n    let total = calculate_total(&[1, 2]);\n    let other = calculate_totals(1);\n    let unused = calculate_total(&[3]);\n    println!(\"{total} {other} {unused}\");\n}\n";
        std::fs::write(dir.join("symbols.rs"), src).unwrap();
        let mut app = App::load(dir.clone(), Some("symbols.rs".to_string()));
        let mut tx = Tx::default();
        app.open_symbol_palette(&mut tx);
        assert_eq!(app.palette.as_ref().map(|p| p.kind), Some(PaletteKind::Symbols));
        let rows = palette_rows(&app);
        assert!(rows.iter().any(|r| matches!(r, PaletteRow::Symbol(s) if s.name == "calculate_total")));
        assert!(rows.iter().any(|r| matches!(r, PaletteRow::Symbol(s) if s.name == "main")));
        let main_row = rows
            .into_iter()
            .find(|r| matches!(r, PaletteRow::Symbol(s) if s.name == "main"))
            .unwrap();
        run_palette_row(&mut app, main_row, &mut tx);
        assert!(app.palette.is_none());
        assert_eq!(app.tabs[0].edit.selected(), "main", "symbol navigation selects the name");
        assert_eq!(app.tabs[0].edit.line_of_byte(app.tabs[0].edit.focus), 4);

        // Caret on a call-site identifier opens the rename prompt pre-filled.
        let call = app.tabs[0].edit.text.find("calculate_total(&[1").unwrap() + 4;
        app.tabs[0].edit.set_caret(call);
        app.open_rename_symbol_prompt(&mut tx);
        let prompt = app.prompt.as_ref().expect("rename prompt");
        assert!(matches!(&prompt.kind, PromptKind::RenameSymbol { old } if old == "calculate_total"));
        assert_eq!(prompt.input.text, "calculate_total");
        app.prompt.as_mut().unwrap().input.replace_text("sum");
        app.submit_prompt(&mut tx);
        assert!(app.prompt.is_none());
        let text = &app.tabs[0].edit.text;
        assert!(text.contains("fn sum(items"), "definition renamed: {text}");
        assert_eq!(text.matches(" sum(&[").count(), 2, "both whole-word call sites renamed: {text}");
        assert!(text.contains("items.iter().sum()"), "unrelated method name untouched");
        assert!(text.contains("calculate_totals(1)"), "longer identifier untouched: {text}");
        assert!(!text.contains("calculate_total("));
        app.tabs[0].edit.undo();
        assert!(app.tabs[0].edit.text.contains("fn calculate_total(items"), "rename undoes in one step");
        assert_eq!(find_identifier_occurrences(&app.tabs[0].edit.text, "calculate_total").len(), 3);

        let err = app.rename_symbol_in_active("main", "2bad").unwrap_err();
        assert!(err.contains("valid identifier"), "invalid name rejected: {err}");
        assert!(app.rename_symbol_in_active("does_not_exist", "x").is_err());
        assert!(app.tabs[0].edit.text.contains("fn main()"));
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
    #[test]
    fn push_options_validate_persist_per_root_and_feed_the_prompt() {
        assert_eq!(
            normalize_push_options("  ci.skip  merge_request.target=main ").unwrap(),
            vec!["ci.skip".to_string(), "merge_request.target=main".to_string()]
        );
        assert_eq!(
            normalize_push_options("ci.skip ci.skip").unwrap(),
            vec!["ci.skip".to_string(), "ci.skip".to_string()],
            "order and duplicates are preserved"
        );
        assert!(normalize_push_options("").unwrap().is_empty());
        assert!(normalize_push_options("-o ci.skip").unwrap_err().contains("without -o"));
        assert!(normalize_push_options("bad\u{7}option").is_err());
        assert!(normalize_push_options(&"x".repeat(513)).is_err());
        let too_many = (0..33).map(|i| format!("opt{i}")).collect::<Vec<_>>().join(" ");
        assert!(normalize_push_options(&too_many).is_err());

        let base = temp_repo("pushopts");
        let dir = git_repo("pushopts-repo", &[("a.txt", "one\n")]);
        let state = base.join("state.conf");
        let mut app = App::load(dir.clone(), Some("a.txt".to_string()));
        let mut tx = Tx::default();
        app.open_push_options_prompt(&mut tx);
        assert!(matches!(app.prompt.as_ref().map(|p| &p.kind), Some(PromptKind::PushOptions)));
        app.prompt.as_mut().unwrap().input.replace_text("  ci.skip  merge_request.target=main ");
        app.submit_prompt(&mut tx);
        assert!(app.prompt.is_none(), "valid options close the prompt");
        assert_eq!(app.push_options, "ci.skip merge_request.target=main");
        assert!(
            app.status.as_ref().is_some_and(|(m, _)| m.contains("Push failed")),
            "the synchronous test path reports the missing remote after saving options"
        );
        app.enable_persistence(state.clone(), app.snapshot_settings(), false);
        app.mark_settings_dirty();
        app.flush_settings();
        assert_eq!(
            Settings::load(&state).push_options.as_deref(),
            Some("ci.skip merge_request.target=main")
        );
        let mut restored = App::load(dir.clone(), None);
        restored.enable_persistence(state.clone(), Settings::load(&state), false);
        assert_eq!(restored.push_options, "ci.skip merge_request.target=main");

        // Options are scoped to the workspace recorded in the state file.
        let other = git_repo("pushopts-other", &[("b.txt", "one\n")]);
        let mut other_app = App::load(other.clone(), None);
        let mut foreign = Settings::load(&state);
        foreign.push_options = Some("foreign.option".into());
        other_app.apply_settings(&foreign, false);
        assert_eq!(other_app.push_options, "", "different root does not inherit push options");

        // Invalid input keeps the prompt open with an inline error.
        app.open_push_options_prompt(&mut tx);
        app.prompt.as_mut().unwrap().input.replace_text("-o ci.skip");
        app.submit_prompt(&mut tx);
        assert!(app.prompt.is_some());
        assert!(
            app.prompt.as_ref().and_then(|p| p.error.as_deref()).is_some_and(|e| e.contains("without -o")),
            "inline validation error shown"
        );
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&other);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[cfg(unix)]
    #[test]
    fn push_options_reach_the_remote_and_unsupported_servers_reject_the_push() {
        use std::os::unix::fs::PermissionsExt;

        let base = temp_repo("pushopts-remote");
        let bare = base.join("remote.git");
        run_in(&base, &["init", "--bare", "-q", "remote.git"]);
        run_in(&bare, &["config", "receive.advertisePushOptions", "true"]);
        let log = bare.join("push-options.log");
        let hook = bare.join("hooks/pre-receive");
        let quoted_log = log.to_string_lossy().replace('\'', "'\\''");
        let script = format!(
            "#!/bin/sh\n{{\n  echo \"count=$GIT_PUSH_OPTION_COUNT\"\n  i=0\n  while [ \"$i\" -lt \"$GIT_PUSH_OPTION_COUNT\" ]; do\n    eval \"v=\\$GIT_PUSH_OPTION_$i\"\n    echo \"opt[$i]=$v\"\n    i=$((i+1))\n  done\n}} >> '{quoted_log}'\n"
        );
        std::fs::write(&hook, script).unwrap();
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();

        let a = base.join("a");
        init_repo_at(&a);
        std::fs::write(a.join("a.txt"), "one\n").unwrap();
        run_in(&a, &["add", "."]);
        run_in(&a, &["commit", "-q", "-m", "one"]);
        run_in(&a, &["remote", "add", "origin", bare.to_str().unwrap()]);
        let mut app = App::load(a.clone(), Some("a.txt".to_string()));

        app.push_options = "ci.skip merge_request.target=main".into();
        assert!(app.push_remote(), "first push with options: {:?}", app.status);
        let text = std::fs::read_to_string(&log).unwrap();
        assert!(text.contains("count=2"), "two options delivered: {text}");
        assert!(text.contains("opt[0]=ci.skip"), "order preserved: {text}");
        assert!(text.contains("opt[1]=merge_request.target=main"), "value with = preserved: {text}");

        // Upstream push path also delivers options; values may contain additional `=`.
        std::fs::write(a.join("b.txt"), "two\n").unwrap();
        app.stage_file("b.txt");
        app.commit_msg = TextEdit::new("two");
        assert!(app.commit_staged());
        std::fs::remove_file(&log).unwrap();
        app.push_options = "ci.variable=KEY=VALUE".into();
        assert!(app.push_remote(), "upstream push with options: {:?}", app.status);
        let text = std::fs::read_to_string(&log).unwrap();
        assert!(text.contains("count=1") && text.contains("opt[0]=ci.variable=KEY=VALUE"), "{text}");

        // Plain push keeps sending no options.
        std::fs::write(a.join("c.txt"), "three\n").unwrap();
        app.stage_file("c.txt");
        app.commit_msg = TextEdit::new("three");
        assert!(app.commit_staged());
        std::fs::remove_file(&log).unwrap();
        app.push_options.clear();
        assert!(app.push_remote(), "plain push: {:?}", app.status);
        let text = std::fs::read_to_string(&log).unwrap();
        assert!(text.contains("count=0"), "no options sent by plain push: {text}");

        // A server that does not advertise push options rejects the whole push.
        run_in(&bare, &["config", "receive.advertisePushOptions", "false"]);
        std::fs::write(a.join("d.txt"), "four\n").unwrap();
        app.stage_file("d.txt");
        app.commit_msg = TextEdit::new("four");
        assert!(app.commit_staged());
        let local_head = run_in(&a, &["rev-parse", "HEAD"]).trim().to_string();
        let remote_before = run_in(&bare, &["rev-parse", "refs/heads/main"]).trim().to_string();
        app.push_options = "ci.skip".into();
        assert!(!app.push_remote(), "unsupported push options fail");
        assert!(
            app.status.as_ref().is_some_and(|(m, _)| m.contains("does not support push options")),
            "clear server error: {:?}",
            app.status
        );
        assert_eq!(run_in(&bare, &["rev-parse", "refs/heads/main"]).trim(), remote_before);
        assert_eq!(run_in(&a, &["rev-parse", "HEAD"]).trim(), local_head);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn rebase_skip_confirm_discards_conflicts_and_refreshes_the_next_conflict() {
        let make_two_conflicts = |tag: &str| {
            let dir = git_repo(tag, &[("a.txt", "base\n"), ("b.txt", "base\n")]);
            let base_branch = run_in(&dir, &["rev-parse", "--abbrev-ref", "HEAD"]).trim().to_string();
            run_in(&dir, &["checkout", "-q", "-b", "feature"]);
            std::fs::write(dir.join("a.txt"), "feature-a\n").unwrap();
            run_in(&dir, &["add", "."]);
            run_in(&dir, &["commit", "-q", "-m", "feat a"]);
            std::fs::write(dir.join("b.txt"), "feature-b\n").unwrap();
            run_in(&dir, &["add", "."]);
            run_in(&dir, &["commit", "-q", "-m", "feat b"]);
            run_in(&dir, &["checkout", "-q", &base_branch]);
            std::fs::write(dir.join("a.txt"), "main-a\n").unwrap();
            std::fs::write(dir.join("b.txt"), "main-b\n").unwrap();
            run_in(&dir, &["add", "."]);
            run_in(&dir, &["commit", "-q", "-m", "main change"]);
            run_in(&dir, &["checkout", "-q", "feature"]);
            let out = Command::new("git").arg("-C").arg(&dir).args(["rebase", "main"]).output().unwrap();
            assert!(!out.status.success(), "rebase must conflict");
            dir
        };

        // Guards outside an operation.
        let plain = git_repo("ops-skip-guard", &[("a.txt", "base\n")]);
        let mut plain_app = App::load(plain.clone(), Some("a.txt".to_string()));
        assert!(!plain_app.skip_git_operation());
        assert!(plain_app.status.as_ref().is_some_and(|(m, _)| m.contains("Skip is only available")));
        let mut tx = Tx::default();
        plain_app.request_skip_git_operation(&mut tx);
        assert!(plain_app.prompt.is_none(), "no confirmation without a skippable operation");
        let _ = std::fs::remove_dir_all(&plain);

        let dir = make_two_conflicts("ops-rebase-skip");
        let mut app = App::load(dir.clone(), Some("a.txt".to_string()));
        app.rebuild_changes();
        assert_eq!(app.git_operation, GitOperation::Rebase);
        assert_eq!(app.conflicts.len(), 1);
        assert_eq!(app.conflicts[0].rel, "a.txt");

        // Dirty open tabs are protected; Skip then opens a confirmation prompt.
        app.tabs[0].edit.replace_text("unsaved\n".to_string());
        assert!(!app.skip_git_operation());
        assert!(app.status.as_ref().is_some_and(|(m, _)| m.contains("Save or discard unsaved edits")));
        let saved = app.tabs[0].saved.clone();
        app.tabs[0].edit.replace_text(saved);
        app.request_skip_git_operation(&mut tx);
        assert!(matches!(app.prompt.as_ref().map(|p| &p.kind), Some(PromptKind::SkipOperation)));
        app.submit_prompt(&mut tx);
        assert!(app.prompt.is_none(), "confirmation closes after the skip attempt");
        assert_eq!(app.git_operation, GitOperation::Rebase, "second commit still conflicts");
        assert_eq!(app.conflicts.len(), 1);
        assert_eq!(app.conflicts[0].rel, "b.txt", "snapshot refreshed to the next conflict");
        assert!(
            app.status.as_ref().is_some_and(|(m, _)| m.contains("Skip stopped with 1 conflict")),
            "conflict feedback: {:?}",
            app.status
        );
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "main-a\n");
        assert_eq!(run_in(&dir, &["log", "--format=%s"]).lines().next(), Some("main change"));

        // Skipping again while conflicts remain finishes the rebase and drops the commit.
        assert!(app.skip_git_operation(), "skip with unresolved conflicts: {:?}", app.status);
        assert_eq!(app.git_operation, GitOperation::None);
        assert!(app.conflicts.is_empty());
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "main-a\n");
        assert_eq!(std::fs::read_to_string(dir.join("b.txt")).unwrap(), "main-b\n");
        assert_eq!(run_in(&dir, &["log", "--format=%s"]).lines().next(), Some("main change"));
        assert!(!run_in(&dir, &["log", "--format=%s"]).lines().any(|s| s.starts_with("feat ")));
        assert_eq!(run_in(&dir, &["rev-parse", "--abbrev-ref", "HEAD"]).trim(), "feature");
        assert!(app.status.as_ref().is_some_and(|(m, _)| m.contains("Skipped rebase commit")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cherry_pick_and_revert_skip_cancel_the_current_commit() {
        let dir = git_repo("ops-skip-cherry", &[("a.txt", "base\n")]);
        let base_branch = run_in(&dir, &["rev-parse", "--abbrev-ref", "HEAD"]).trim().to_string();
        run_in(&dir, &["checkout", "-q", "-b", "side"]);
        std::fs::write(dir.join("a.txt"), "side\n").unwrap();
        run_in(&dir, &["add", "."]);
        run_in(&dir, &["commit", "-q", "-m", "side change"]);
        let side = run_in(&dir, &["rev-parse", "HEAD"]).trim().to_string();
        run_in(&dir, &["checkout", "-q", &base_branch]);
        std::fs::write(dir.join("a.txt"), "main\n").unwrap();
        run_in(&dir, &["add", "."]);
        run_in(&dir, &["commit", "-q", "-m", "main change"]);
        let out = Command::new("git")
            .arg("-C")
            .arg(&dir)
            .args(["cherry-pick", &side])
            .output()
            .unwrap();
        assert!(!out.status.success());
        let mut app = App::load(dir.clone(), Some("a.txt".to_string()));
        app.rebuild_changes();
        assert_eq!(app.git_operation, GitOperation::CherryPick);
        assert!(app.skip_git_operation(), "skip cherry-pick: {:?}", app.status);
        assert_eq!(app.git_operation, GitOperation::None);
        assert!(app.conflicts.is_empty());
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "main\n");
        assert_eq!(run_in(&dir, &["log", "--format=%s"]).lines().next(), Some("main change"));
        assert!(app.status.as_ref().is_some_and(|(m, _)| m.contains("Skipped cherry-pick commit")));
        let _ = std::fs::remove_dir_all(&dir);

        let dir = git_repo("ops-skip-revert", &[("a.txt", "base\n")]);
        std::fs::write(dir.join("a.txt"), "two\n").unwrap();
        run_in(&dir, &["add", "."]);
        run_in(&dir, &["commit", "-q", "-m", "two"]);
        let two = run_in(&dir, &["rev-parse", "HEAD"]).trim().to_string();
        std::fs::write(dir.join("a.txt"), "three\n").unwrap();
        run_in(&dir, &["add", "."]);
        run_in(&dir, &["commit", "-q", "-m", "three"]);
        let out = Command::new("git")
            .arg("-C")
            .arg(&dir)
            .args(["revert", "--no-edit", &two])
            .output()
            .unwrap();
        assert!(!out.status.success());
        let mut app = App::load(dir.clone(), Some("a.txt".to_string()));
        app.rebuild_changes();
        assert_eq!(app.git_operation, GitOperation::Revert);
        assert!(app.skip_git_operation(), "skip revert: {:?}", app.status);
        assert_eq!(app.git_operation, GitOperation::None);
        assert!(app.conflicts.is_empty());
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "three\n");
        assert_eq!(run_in(&dir, &["log", "-1", "--format=%s"]).trim(), "three");
        assert!(app.status.as_ref().is_some_and(|(m, _)| m.contains("Skipped revert commit")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn interactive_rebase_start_ui_pauses_opens_todo_and_applies_edits() {
        let dir = git_repo("ops-rebase-start", &[("base.txt", "base\n")]);
        let base = run_in(&dir, &["rev-parse", "--abbrev-ref", "HEAD"]).trim().to_string();
        run_in(&dir, &["checkout", "-q", "-b", "feature"]);
        std::fs::write(dir.join("one.txt"), "one\n").unwrap();
        run_in(&dir, &["add", "."]);
        run_in(&dir, &["commit", "-q", "-m", "one"]);
        std::fs::write(dir.join("two.txt"), "two\n").unwrap();
        run_in(&dir, &["add", "."]);
        run_in(&dir, &["commit", "-q", "-m", "two"]);
        let mut app = App::load(dir.clone(), None);
        app.rebuild_changes();
        assert_eq!(app.branch, "feature");
        let mut tx = Tx::default();

        assert!(
            COMMANDS
                .iter()
                .any(|c| c.id == "git-rebase-interactive" && c.label.contains("Rebase (interactive)")),
            "command palette exposes start action"
        );
        app.open_rebase_palette(&mut tx);
        assert_eq!(
            app.palette.as_ref().map(|p| p.kind),
            Some(PaletteKind::RebaseInteractive)
        );
        let rows = palette_rows(&app);
        assert!(
            rows.iter().any(|r| matches!(r, PaletteRow::Branch { name, .. } if name == &base)),
            "upstream branches listed: {rows:?}"
        );
        assert!(
            !rows.iter().any(|r| matches!(r, PaletteRow::Branch { name, .. } if name == "feature")),
            "current branch excluded as upstream"
        );

        run_palette_row(
            &mut app,
            PaletteRow::Branch { name: base.clone(), current: false, remote: false },
            &mut tx,
        );
        assert_eq!(app.git_operation, GitOperation::Rebase, "rebase paused at break");
        assert_eq!(app.branch, "feature", "current branch stays visible during rebase");
        assert!(
            app.branches.iter().any(|b| b.name == "feature" && b.current),
            "branch picker marks feature current: {:?}",
            app.branches
        );
        assert!(
            !app.branches.iter().any(|b| b.name.starts_with('(')),
            "pseudo detached branch hidden: {:?}",
            app.branches
        );
        let todo_rel = app.rebase_todo.clone().expect("todo path discovered");
        assert_eq!(todo_rel, ".git/rebase-merge/git-rebase-todo");
        assert_eq!(
            app.active_rel().as_deref(),
            Some(todo_rel.as_str()),
            "todo opens automatically in the editor"
        );
        assert!(
            app.status
                .as_ref()
                .is_some_and(|(m, _)| m.contains("Edit the rebase todo")),
            "todo guidance status: {:?}",
            app.status
        );
        let todo_text = app.tabs[app.active].edit.text.clone();
        assert!(todo_text.contains("pick ") && todo_text.contains("one") && todo_text.contains("two"));
        assert!(!todo_text.contains("break"), "initial break is consumed: {todo_text}");
        assert!(app.conflicts.is_empty(), "paused before applying commits");

        // Drop the "one" commit line in the todo, save, and continue.
        let edited: String = todo_text
            .lines()
            .filter(|line| !line.split_whitespace().any(|tok| tok == "one"))
            .map(|line| format!("{line}\n"))
            .collect();
        app.tabs[app.active].edit.replace_text(edited);
        assert!(app.save_active());
        assert!(app.continue_git_operation(), "continue after todo edit: {:?}", app.status);
        assert_eq!(app.git_operation, GitOperation::None);
        assert!(app.rebase_todo.is_none());
        assert!(
            !app.tabs.iter().any(|t| t.rel == todo_rel),
            "clean todo tab closes when the rebase finishes"
        );
        let subjects = run_in(&dir, &["log", "--format=%s"]);
        let subjects: Vec<&str> = subjects.lines().take(3).collect();
        assert_eq!(subjects, vec!["two", "init"], "dropped commit omitted: {subjects:?}");
        assert_eq!(std::fs::read_to_string(dir.join("two.txt")).unwrap(), "two\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn interactive_rebase_start_async_opens_todo_after_poll() {
        let dir = git_repo("ops-rebase-start-async", &[("a.txt", "base\n")]);
        let base = run_in(&dir, &["rev-parse", "--abbrev-ref", "HEAD"]).trim().to_string();
        run_in(&dir, &["checkout", "-q", "-b", "feature"]);
        std::fs::write(dir.join("a.txt"), "feature\n").unwrap();
        run_in(&dir, &["add", "."]);
        run_in(&dir, &["commit", "-q", "-m", "feature"]);
        let mut app = App::load(dir.clone(), Some("a.txt".to_string()));
        app.rebuild_changes();
        let wakes = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let wakes2 = wakes.clone();
        app.set_git_waker(std::sync::Arc::new(move || {
            wakes2.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }));
        let mut tx = Tx::default();
        app.open_rebase_palette(&mut tx);
        run_palette_row(
            &mut app,
            PaletteRow::Branch { name: base, current: false, remote: false },
            &mut tx,
        );
        assert!(app.git_busy.is_some(), "rebase start runs on worker");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while app.git_busy.is_some() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(2));
            poll(&mut app, 0.016, &mut tx);
        }
        assert!(app.git_busy.is_none(), "async start finishes and pauses");
        assert_eq!(app.git_operation, GitOperation::Rebase);
        let todo_rel = app.rebase_todo.clone().expect("todo path");
        assert_eq!(
            app.active_rel().as_deref(),
            Some(todo_rel.as_str()),
            "poll opens todo after async start"
        );
        assert!(
            app.status
                .as_ref()
                .is_some_and(|(m, _)| m.contains("Edit the rebase todo")),
            "status after poll: {:?}",
            app.status
        );
        assert!(wakes.load(std::sync::atomic::Ordering::SeqCst) >= 1, "worker wakes runtime");
        assert!(app.abort_git_operation(), "abort paused rebase: {:?}", app.status);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while app.git_busy.is_some() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(2));
            poll(&mut app, 0.016, &mut tx);
        }
        assert_eq!(app.git_operation, GitOperation::None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn interactive_rebase_start_guards_dirty_tabs_operations_and_refs() {
        let dir = git_repo("ops-rebase-start-guards", &[("a.txt", "base\n")]);
        let base = run_in(&dir, &["rev-parse", "--abbrev-ref", "HEAD"]).trim().to_string();
        let mut app = App::load(dir.clone(), Some("a.txt".to_string()));
        app.rebuild_changes();
        let mut tx = Tx::default();

        assert!(!app.start_interactive_rebase(&base), "same branch rejected");
        assert!(
            app.status.as_ref().is_some_and(|(m, _)| m.contains("onto itself")),
            "self status: {:?}",
            app.status
        );
        assert!(!app.start_interactive_rebase("does-not-exist"));
        assert!(app.git_operation == GitOperation::None, "failed start leaves no operation");
        assert!(!app.start_interactive_rebase("-i"));
        assert!(app.status.as_ref().is_some_and(|(m, _)| m.contains("Choose an upstream")));

        // Dirty editor buffers block starting because rebasing rewrites the checkout.
        app.tabs[app.active].edit.replace_text("dirty\n".to_string());
        assert!(!app.start_interactive_rebase("HEAD~1"));
        assert!(
            app.status.as_ref().is_some_and(|(m, _)| m.contains("unsaved edits")),
            "dirty guard status: {:?}",
            app.status
        );
        app.tabs[app.active].edit.replace_text("base\n".to_string());

        // Operation-in-progress guard blocks opening the start palette.
        app.git_operation = GitOperation::Rebase;
        app.open_rebase_palette(&mut tx);
        assert!(app.palette.is_none());
        assert!(
            app.status.as_ref().is_some_and(|(m, _)| m.contains("Finish or abort")),
            "operation guard status: {:?}",
            app.status
        );
        app.git_operation = GitOperation::None;

        // Zero commits ahead is reported instead of starting a no-op rebase.
        run_in(&dir, &["branch", "same-head"]);
        assert!(!app.start_interactive_rebase("same-head"));
        assert!(
            app.status.as_ref().is_some_and(|(m, _)| m.contains("No commits to rebase")),
            "no-op status: {:?}",
            app.status
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rebase_todo_can_be_edited_in_the_editor_and_applied_on_continue() {
        let make_interactive_conflict = |tag: &str| {
            let dir = git_repo(tag, &[("a.txt", "base\n")]);
            let base_branch = run_in(&dir, &["rev-parse", "--abbrev-ref", "HEAD"]).trim().to_string();
            run_in(&dir, &["checkout", "-q", "-b", "feature"]);
            std::fs::write(dir.join("a.txt"), "one\n").unwrap();
            run_in(&dir, &["add", "."]);
            run_in(&dir, &["commit", "-q", "-m", "one"]);
            std::fs::write(dir.join("a.txt"), "two\n").unwrap();
            run_in(&dir, &["add", "."]);
            run_in(&dir, &["commit", "-q", "-m", "two"]);
            run_in(&dir, &["checkout", "-q", &base_branch]);
            std::fs::write(dir.join("a.txt"), "main\n").unwrap();
            run_in(&dir, &["add", "."]);
            run_in(&dir, &["commit", "-q", "-m", "main"]);
            run_in(&dir, &["checkout", "-q", "feature"]);
            let out = Command::new("git")
                .arg("-C")
                .arg(&dir)
                .args(["rebase", "-i", "main"])
                .env("GIT_SEQUENCE_EDITOR", "true")
                .output()
                .unwrap();
            assert!(!out.status.success(), "interactive rebase must conflict");
            dir
        };

        // Edit the todo to drop the remaining commit, then resolve and continue.
        let dir = make_interactive_conflict("ops-todo-drop");
        let mut app = App::load(dir.clone(), Some("a.txt".to_string()));
        app.rebuild_changes();
        assert_eq!(app.git_operation, GitOperation::Rebase);
        let todo_rel = app.rebase_todo.clone().expect("rebase todo path detected");
        assert_eq!(todo_rel, ".git/rebase-merge/git-rebase-todo");
        let mut tx = Tx::default();
        assert!(app.open_rebase_todo(&mut tx), "todo opens in editor: {:?}", app.status);
        assert_eq!(app.active_rel().as_deref(), Some(todo_rel.as_str()));
        let todo_text = app.tabs[app.active].edit.text.clone();
        assert!(todo_text.contains("pick "), "todo lists remaining commits: {todo_text}");
        let file_before = std::fs::read_to_string(dir.join(&todo_rel)).unwrap();
        assert!(!file_before.contains("drop "));
        let edited = todo_text.replacen("pick ", "drop ", 1);
        app.tabs[app.active].edit.replace_text(edited);
        app.resolve_conflict("a.txt", ConflictChoice::Theirs).unwrap();
        app.rebuild_changes();
        assert_eq!(app.git_operation, GitOperation::Rebase);
        assert!(!app.continue_git_operation(), "unsaved todo edits block Continue");
        assert!(
            app.status.as_ref().is_some_and(|(m, _)| m.contains("Save or discard changes in the rebase todo")),
            "dirty todo feedback: {:?}",
            app.status
        );
        assert!(app.save_active());
        let file_after = std::fs::read_to_string(dir.join(&todo_rel)).unwrap();
        assert!(file_after.contains("drop "), "edited todo saved to disk: {file_after}");
        assert!(app.continue_git_operation(), "continue applies edited todo: {:?}", app.status);
        assert_eq!(app.git_operation, GitOperation::None);
        assert!(app.rebase_todo.is_none());
        assert!(app.conflicts.is_empty());
        let subjects = run_in(&dir, &["log", "--format=%s"]);
        let subjects: Vec<&str> = subjects.lines().take(3).collect();
        assert_eq!(subjects, vec!["one", "main", "init"], "dropped commit omitted: {subjects:?}");
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "one\n");
        assert!(!app.tabs.iter().any(|t| t.rel == todo_rel), "clean todo tab closes when rebase finishes");
        assert!(app.status.as_ref().is_some_and(|(m, _)| m.contains("Rebase continued")));
        let _ = std::fs::remove_dir_all(&dir);

        // Invalid todo syntax fails Continue without losing the operation or the edited todo.
        let dir = make_interactive_conflict("ops-todo-invalid");
        let mut app = App::load(dir.clone(), Some("a.txt".to_string()));
        app.rebuild_changes();
        let todo_rel = app.rebase_todo.clone().expect("rebase todo path detected");
        assert!(app.open_rebase_todo(&mut tx));
        let original = app.tabs[app.active].edit.text.clone();
        app.tabs[app.active].edit.replace_text("bogus-command deadbeef\n".to_string());
        assert!(app.save_active());
        app.resolve_conflict("a.txt", ConflictChoice::Theirs).unwrap();
        assert!(!app.continue_git_operation(), "invalid todo must fail Continue");
        assert_eq!(app.git_operation, GitOperation::Rebase, "rebase remains active after failure");
        assert!(
            app.status.as_ref().is_some_and(|(m, _)| m.contains("Rebase continue failed")),
            "git validation error surfaced: {:?}",
            app.status
        );
        assert!(app.tabs.iter().any(|t| t.rel == todo_rel), "todo tab stays open for correction");
        let idx = app.tabs.iter().position(|t| t.rel == todo_rel).unwrap();
        app.activate_tab(idx);
        app.tabs[idx].edit.replace_text(original);
        assert!(app.save_active());
        assert!(app.continue_git_operation(), "fixed todo continues: {:?}", app.status);
        assert_eq!(app.git_operation, GitOperation::None);
        assert!(!app.tabs.iter().any(|t| t.rel == todo_rel));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rebase_todo_supports_linked_worktrees_and_noninteractive_rebases() {
        let dir = git_repo("ops-todo-worktree", &[("a.txt", "base\n")]);
        let base_branch = run_in(&dir, &["rev-parse", "--abbrev-ref", "HEAD"]).trim().to_string();
        run_in(&dir, &["checkout", "-q", "-b", "feature"]);
        std::fs::write(dir.join("a.txt"), "feature\n").unwrap();
        run_in(&dir, &["add", "."]);
        run_in(&dir, &["commit", "-q", "-m", "feature change"]);
        run_in(&dir, &["checkout", "-q", &base_branch]);
        std::fs::write(dir.join("a.txt"), "main\n").unwrap();
        run_in(&dir, &["add", "."]);
        run_in(&dir, &["commit", "-q", "-m", "main change"]);
        let wt = dir.parent().unwrap().join(format!(
            "{}-wt-{}",
            dir.file_name().unwrap().to_string_lossy(),
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&wt);
        run_in(&dir, &["worktree", "add", "-q", wt.to_str().unwrap(), "feature"]);
        let out = Command::new("git")
            .arg("-C")
            .arg(&wt)
            .args(["rebase", &base_branch])
            .output()
            .unwrap();
        assert!(!out.status.success(), "non-interactive rebase must conflict");
        let mut app = App::load(wt.clone(), Some("a.txt".to_string()));
        app.rebuild_changes();
        assert_eq!(app.git_operation, GitOperation::Rebase);
        let todo_rel = app.rebase_todo.clone().expect("worktree todo path detected");
        assert!(todo_rel.contains("rebase-merge/git-rebase-todo"), "todo path: {todo_rel}");
        let mut tx = Tx::default();
        assert!(app.open_rebase_todo(&mut tx), "worktree todo opens: {:?}", app.status);
        assert_eq!(app.active_rel().as_deref(), Some(todo_rel.as_str()));
        let disk_todo = std::fs::read_to_string(wt.join(&todo_rel)).unwrap();
        assert_eq!(app.tabs[app.active].edit.text, disk_todo, "editor shows the worktree todo");
        assert!(app.abort_git_operation(), "abort worktree rebase: {:?}", app.status);
        assert_eq!(app.git_operation, GitOperation::None);
        assert!(!app.tabs.iter().any(|t| t.rel == todo_rel), "todo tab closes after abort");
        let _ = std::fs::remove_dir_all(&wt);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn empty_folders_are_listed_filtered_and_respect_gitignore() {
        let dir = temp_repo("emptydirs");
        std::fs::create_dir_all(dir.join("empty/nested")).unwrap();
        std::fs::create_dir_all(dir.join(".hidden")).unwrap();
        std::fs::create_dir_all(dir.join("node_modules/pkg")).unwrap();
        std::fs::write(dir.join("root.txt"), "root\n").unwrap();

        // Non-git workspace: filesystem walk lists empty folders and skips hidden/build dirs.
        let mut app = App::load(dir.clone(), Some("root.txt".to_string()));
        assert!(app.folders.iter().any(|d| d == "empty"));
        assert!(app.folders.iter().any(|d| d == "empty/nested"));
        assert!(app.tree.get("empty/nested").is_some_and(|n| n.dir));
        assert!(app.tree.get(".hidden").is_none());
        assert!(app.tree.get("node_modules").is_none());
        assert_eq!(app.files, vec!["root.txt".to_string()], "folders stay out of the file list");

        // Tree filtering includes empty folders.
        app.filter = TextEdit::new("nested");
        app.apply_tree_filter();
        assert!(app.tree.get("empty/nested").is_some(), "filter matches an empty folder");
        app.filter = TextEdit::new("");
        app.apply_tree_filter();

        // Creating an empty folder refreshes and selects it in the tree.
        let mut tx = Tx::default();
        app.open_new_folder_prompt(None, &mut tx);
        app.prompt.as_mut().unwrap().input.replace_text("assets/img");
        app.submit_prompt(&mut tx);
        assert!(dir.join("assets/img").is_dir());
        assert!(app.folders.iter().any(|d| d == "assets/img"));
        assert!(app.tree.get("assets/img").is_some_and(|n| n.dir));

        // Git repository: tracked parents work, untracked empty dirs are found, ignored dirs are hidden.
        run_in(&dir, &["init", "-q"]);
        run_in(&dir, &["config", "user.email", "t@example.com"]);
        run_in(&dir, &["config", "user.name", "T"]);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("src/lib.rs"), "pub fn x() {}\n").unwrap();
        std::fs::write(dir.join(".gitignore"), "ignored/\n").unwrap();
        run_in(&dir, &["add", ".gitignore", "src/lib.rs"]);
        run_in(&dir, &["commit", "-q", "-m", "init"]);
        std::fs::create_dir_all(dir.join("src/empty/deep")).unwrap();
        std::fs::create_dir_all(dir.join("top/empty2")).unwrap();
        std::fs::create_dir_all(dir.join("ignored/empty")).unwrap();
        let app = App::load(dir.clone(), Some("src/lib.rs".to_string()));
        assert!(app.folders.iter().any(|d| d == "src/empty"), "empty dir inside tracked folder: {:?}", app.folders);
        assert!(app.folders.iter().any(|d| d == "src/empty/deep"), "nested empty dir: {:?}", app.folders);
        assert!(app.folders.iter().any(|d| d == "top/empty2"), "untracked empty dir: {:?}", app.folders);
        assert!(!app.folders.iter().any(|d| d.starts_with("ignored")), "ignored dirs are hidden: {:?}", app.folders);
        assert!(app.tree.get("src/empty/deep").is_some_and(|n| n.dir));
        assert!(app.tree.get("ignored").is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn copy_and_duplicate_entries_preserve_sources_and_auto_name_collisions() {
        let dir = temp_repo("treecopy");
        std::fs::create_dir_all(dir.join("src/sub")).unwrap();
        std::fs::create_dir_all(dir.join("src/empty")).unwrap();
        std::fs::create_dir_all(dir.join("dest")).unwrap();
        std::fs::write(dir.join("src/a.txt"), "alpha\n").unwrap();
        std::fs::write(dir.join("src/sub/b.txt"), "beta\n").unwrap();
        std::fs::write(dir.join("dest/a.txt"), "existing\n").unwrap();
        std::fs::write(dir.join("root.txt"), "root\n").unwrap();

        let mut app = App::load(dir.clone(), Some("src/a.txt".to_string()));
        let mut tx = Tx::default();
        assert!(app.can_copy_tree_entry("src/a.txt", "dest"));
        assert!(app.can_copy_tree_entry("src/a.txt", "src"), "same-parent copy is a duplicate");
        assert!(app.can_copy_tree_entry("root.txt", ""));
        assert!(!app.can_copy_tree_entry("src", "src"));
        assert!(!app.can_copy_tree_entry("src", "src/empty"));
        assert!(!app.can_copy_tree_entry("src/a.txt", "missing"));
        assert!(!app.can_copy_tree_entry("missing.txt", "dest"));

        // Duplicate files and folders beside themselves with collision-safe names.
        assert!(app.duplicate_tree_entry("src/a.txt", &mut tx));
        assert_eq!(std::fs::read_to_string(dir.join("src/a copy.txt")).unwrap(), "alpha\n");
        assert!(app.duplicate_tree_entry("src/a.txt", &mut tx));
        assert_eq!(std::fs::read_to_string(dir.join("src/a copy 2.txt")).unwrap(), "alpha\n");
        assert!(app.status.as_ref().is_some_and(|(m, _)| m.contains("Duplicated src/a.txt → src/a copy 2.txt")));
        assert!(app.duplicate_tree_entry("src/sub", &mut tx));
        assert_eq!(std::fs::read_to_string(dir.join("src/sub copy/b.txt")).unwrap(), "beta\n");
        assert!(app.duplicate_tree_entry("src/empty", &mut tx));
        assert!(dir.join("src/empty copy").is_dir());
        assert!(dir.join("root.txt").is_file());
        assert!(app.duplicate_tree_entry("root.txt", &mut tx));
        assert_eq!(std::fs::read_to_string(dir.join("root copy.txt")).unwrap(), "root\n");

        // Cross-folder copy never overwrites an existing target; it picks the next copy name.
        assert!(app.copy_tree_entry("src/a.txt", "dest", &mut tx));
        assert_eq!(std::fs::read_to_string(dir.join("dest/a.txt")).unwrap(), "existing\n");
        assert_eq!(std::fs::read_to_string(dir.join("dest/a copy.txt")).unwrap(), "alpha\n");
        assert!(app.status.as_ref().is_some_and(|(m, _)| m.contains("Copied src/a.txt → dest/a copy.txt")));
        assert!(app.tree.get("dest/a copy.txt").is_some());
        assert!(app.tabs.iter().any(|t| t.rel == "src/a.txt"), "open tab stays on the source");

        // Folder copy preserves nested files and empty directories, leaving the source intact.
        assert!(app.copy_tree_entry("src/sub", "dest", &mut tx));
        assert_eq!(std::fs::read_to_string(dir.join("dest/sub/b.txt")).unwrap(), "beta\n");
        assert!(dir.join("src/sub/b.txt").is_file());
        assert!(app.copy_tree_entry("src/empty", "dest", &mut tx));
        assert!(dir.join("dest/empty").is_dir());

        // Copies into self/descendants are rejected without creating anything.
        let before: Vec<String> = app.folders.clone();
        assert!(!app.copy_tree_entry("dest/sub", "dest/sub", &mut tx));
        assert!(app.status.as_ref().is_some_and(|(m, _)| m.contains("inside itself")));
        assert!(!dir.join("dest/sub/sub").exists());
        assert_eq!(app.folders, before);

        // A symlink inside a copied folder fails the copy and cleans up the partial destination.
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("b.txt", dir.join("src/sub/link.txt")).unwrap();
            assert!(!app.copy_tree_entry("src/sub", "dest", &mut tx));
            assert!(!dir.join("dest/sub copy").exists(), "partial copy removed");
            assert!(!dir.join("dest/sub copy 2").exists());
            assert!(dir.join("dest/sub").is_dir(), "existing earlier copy untouched");
            assert!(app.status.as_ref().is_some_and(|(m, _)| m.contains("not copied")));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn full_layout_persists_split_ratio_tab_views_and_empty_sessions() {
        let dir = temp_repo("layoutpersist");
        std::fs::write(dir.join("a.md"), "# A\n").unwrap();
        std::fs::write(dir.join("b.mmd"), "flowchart LR\n  A --> B\n").unwrap();
        std::fs::write(dir.join("c.txt"), "plain\n").unwrap();
        let mut app = App::load(dir.clone(), Some("a.md".to_string()));
        app.open_file("b.mmd");
        app.open_file("c.txt");
        app.toggle_split_editor();
        app.split_ratio = 0.34;
        app.split_width.set(900.0);
        app.split_drag_begin();
        app.split_drag_to(50.0);
        let dragged = app.split_ratio;
        assert!((dragged - (0.34 + 50.0 / 892.0)).abs() < 1e-4, "drag ratio: {dragged}");
        app.split_ratio = 0.35;
        // Custom per-tab views and diagram preset on tabs in both groups.
        let g_left = GroupId::Left;
        app.activate_tab_in(g_left, 0);
        app.set_view_for_group(g_left, ViewMode::Preview);
        let b_idx = app
            .group_tabs(g_left)
            .iter()
            .position(|t| t.rel == "b.mmd")
            .expect("b.mmd in left group");
        app.activate_tab_in(g_left, b_idx);
        app.set_diagram_style_for_group(g_left, 3);
        app.set_view_for_group(g_left, ViewMode::Preview);
        app.activate_tab_in(g_left, 0);
        app.mark_settings_dirty();

        let state_path = dir.join("state.conf");
        app.enable_persistence(state_path.clone(), Settings::default(), false);
        app.mark_settings_dirty();
        app.flush_settings();
        let saved = Settings::load(&state_path);
        assert_eq!(saved.split_ratio, Some(0.35));
        assert_eq!(saved.session_saved, Some(true));
        assert_eq!(saved.open_files.len() + saved.right_open_files.len(), 3);
        assert!(saved.tab_layouts.iter().any(|l| l.rel == "a.md" && l.view == "preview"));
        assert!(saved.tab_layouts.iter().any(|l| l.rel == "b.mmd" && l.view == "preview" && l.diagram_style == 3));

        let mut restored = App::load(dir.clone(), None);
        restored.enable_persistence(state_path.clone(), saved, true);
        assert!((restored.split_ratio - 0.35).abs() < 1e-5);
        assert!(restored.right.is_some(), "split groups restored");
        let a = restored.tabs.iter().chain(restored.right.iter().flat_map(|r| r.tabs.iter())).find(|t| t.rel == "a.md").unwrap();
        assert_eq!(a.view, ViewMode::Preview);
        let b = restored.tabs.iter().chain(restored.right.iter().flat_map(|r| r.tabs.iter())).find(|t| t.rel == "b.mmd").unwrap();
        assert_eq!(b.diagram_style, 3);
        assert_eq!(b.view, ViewMode::Preview);

        // Invalid persisted ratios clamp; out-of-range diagram presets clamp to available presets.
        let mut clamped = App::load(dir.clone(), None);
        clamped.apply_settings(&Settings::parse("split_ratio=9\n"), false);
        assert_eq!(clamped.split_ratio, SPLIT_MAX);
        let mut styles = App::load(dir.clone(), None);
        let saved_root = styles.root.to_string_lossy().into_owned();
        let text = format!(
            "root={saved_root}\nsession_saved=true\nopen_file=b.mmd\ntab_layout=b.mmd\tpreview\t999\n"
        );
        styles.apply_settings(&Settings::parse(&text), true);
        assert_eq!(styles.tabs.len(), 1);
        assert_eq!(styles.tabs[0].rel, "b.mmd");
        assert_eq!(styles.tabs[0].diagram_style, crate::theme::DIAGRAM_PRESETS.len() - 1);

        // Closing every tab persists an explicitly empty session instead of reopening README.
        app.tabs.clear();
        app.right = None;
        app.active = 0;
        app.active_group = GroupId::Left;
        app.normalize_groups();
        app.mark_settings_dirty();
        app.flush_settings();
        let empty_saved = Settings::load(&state_path);
        assert!(empty_saved.open_files.is_empty() && empty_saved.right_open_files.is_empty());
        assert_eq!(empty_saved.session_saved, Some(true));
        let mut empty_restored = App::load(dir.clone(), None);
        assert!(!empty_restored.tabs.is_empty(), "default load may auto-open a file");
        empty_restored.enable_persistence(state_path.clone(), empty_saved, true);
        assert!(empty_restored.tabs.is_empty(), "explicit empty session restores no tabs");
        assert!(empty_restored.right.is_none());

        // Legacy state without session_saved and no tabs keeps default loading behavior.
        let mut legacy = App::load(dir.clone(), None);
        let before = legacy.tabs.len();
        let legacy_text = format!("root={}\n", legacy.root.to_string_lossy());
        legacy.apply_settings(&Settings::parse(&legacy_text), true);
        assert_eq!(legacy.tabs.len(), before, "legacy empty state keeps default tab");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn layout_and_sidebar_mutations_mark_settings_dirty() {
        let dir = temp_repo("dirtylayout");
        std::fs::write(dir.join("a.md"), "# A\n").unwrap();
        std::fs::write(dir.join("b.mmd"), "flowchart LR\n  A --> B\n").unwrap();
        let mut app = App::load(dir.clone(), Some("a.md".to_string()));
        app.open_file("b.mmd");
        app.mark_settings_dirty();
        app.flush_settings();
        app.settings_dirty = false;
        app.focus_search(&mut Tx::default());
        assert!(app.settings_dirty, "focus_search persists sidebar tab");
        app.settings_dirty = false;
        app.set_view_for_group(GroupId::Left, ViewMode::Preview);
        assert!(app.settings_dirty, "view mode persists");
        app.settings_dirty = false;
        app.set_diagram_style_for_group(GroupId::Left, 2);
        assert!(app.settings_dirty, "diagram preset persists");
        app.settings_dirty = false;
        app.toggle_changes();
        assert!(app.settings_dirty, "toggle changes persists sidebar");
        app.settings_dirty = false;
        app.show_changes_view();
        assert!(app.settings_dirty, "show changes persists sidebar");
        app.show_changes = false;
        app.sidebar_tab = SidebarTab::Search;
        app.settings_dirty = false;
        assert!(app.begin_tree_rename("a.md"));
        assert!(app.settings_dirty, "rename focuses Files and persists sidebar");
        app.settings_dirty = false;
        app.split_drag_begin();
        app.split_width.set(1000.0);
        app.split_drag_to(-50.0);
        assert!(app.settings_dirty, "split drag persists ratio");
        app.settings_dirty = false;
        app.reset_split_ratio();
        assert!(app.settings_dirty, "split reset persists ratio");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn multiple_workspaces_and_secondary_windows_persist_independently() {
        let base = temp_repo("multisession");
        let a = base.join("ws-a");
        let b = base.join("ws-b");
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        std::fs::write(a.join("a1.md"), "# A1\n").unwrap();
        std::fs::write(a.join("a2.mmd"), "flowchart LR\n  A --> B\n").unwrap();
        std::fs::write(b.join("b1.md"), "# B1\n").unwrap();
        std::fs::write(b.join("b2.md"), "# B2\n").unwrap();
        let state = base.join("state.conf");

        // Workspace A saves its tab set, layout, preference, and push options.
        let mut app_a = App::load(a.clone(), Some("a1.md".to_string()));
        app_a.open_file("a2.mmd");
        let idx = app_a.tabs.iter().position(|t| t.rel == "a2.mmd").unwrap();
        app_a.tabs[idx].diagram_style = 2;
        app_a.tabs[idx].view = ViewMode::Preview;
        app_a.font_size = 15.0;
        app_a.push_options = "ci.skip".to_string();
        app_a.enable_persistence(state.clone(), Settings::default(), false);
        app_a.mark_settings_dirty();
        app_a.flush_settings();
        let session_a = crate::settings::session_path(&state, "main", &a.canonicalize().unwrap().to_string_lossy());
        assert!(session_a.is_file(), "main workspace session file written");

        // Switching to workspace B replaces the legacy slot but keeps A's session file.
        let mut app_b = App::load(b.clone(), Some("b1.md".to_string()));
        app_b.open_file("b2.md");
        app_b.push_options = "b.option".to_string();
        app_b.enable_persistence(state.clone(), Settings::load(&state), false);
        app_b.mark_settings_dirty();
        app_b.flush_settings();
        assert_eq!(
            Settings::load(&state).open_files,
            vec!["b1.md".to_string(), "b2.md".to_string()],
            "legacy mirror tracks the most recent main workspace"
        );
        let canon_a = std::fs::canonicalize(&a).unwrap();
        let canon_b = std::fs::canonicalize(&b).unwrap();
        let session_a = crate::settings::session_path(&state, "main", &canon_a.to_string_lossy());
        let session_b = crate::settings::session_path(&state, "main", &canon_b.to_string_lossy());
        assert!(session_a.is_file() && session_b.is_file());

        // Reloading A restores A from its own file even though state.conf names B.
        let mut restored_a = App::load(a.clone(), None);
        restored_a.enable_persistence(state.clone(), Settings::load(&state), true);
        let rels_a: Vec<_> = restored_a.tabs.iter().map(|t| t.rel.clone()).collect();
        assert_eq!(rels_a, vec!["a1.md".to_string(), "a2.mmd".to_string()]);
        let tab_a2 = restored_a.tabs.iter().find(|t| t.rel == "a2.mmd").unwrap();
        assert_eq!(tab_a2.view, ViewMode::Preview);
        assert_eq!(tab_a2.diagram_style, 2);
        assert_eq!(restored_a.push_options, "ci.skip");
        assert_eq!(restored_a.font_size, 15.0);

        let mut restored_b = App::load(b.clone(), None);
        restored_b.enable_persistence(state.clone(), Settings::load(&state), true);
        assert_eq!(
            restored_b.tabs.iter().map(|t| t.rel.clone()).collect::<Vec<_>>(),
            vec!["b1.md".to_string(), "b2.md".to_string()]
        );
        assert_eq!(restored_b.push_options, "b.option");

        // Secondary windows use their own session file and never clobber main's state.
        let before_main = Settings::load(&state);
        let mut secondary = App::load(a.clone(), None);
        secondary.enable_window_persistence(state.clone(), before_main.clone(), true, "secondary-1");
        secondary.tabs.clear();
        secondary.open_file("a2.mmd");
        let s_idx = secondary.tabs.iter().position(|t| t.rel == "a2.mmd").unwrap();
        secondary.tabs[s_idx].view = ViewMode::Preview;
        secondary.tabs[s_idx].diagram_style = 1;
        secondary.push_options = "secondary.option".to_string();
        secondary.mark_settings_dirty();
        secondary.flush_settings();
        let session_secondary = crate::settings::session_path(
            &state,
            "secondary-1",
            &canon_a.to_string_lossy(),
        );
        assert!(session_secondary.is_file(), "secondary session file written");
        let after_secondary = Settings::load(&state);
        assert_eq!(after_secondary, before_main, "secondary flush left state.conf untouched");

        let mut restored_secondary = App::load(a.clone(), None);
        restored_secondary.enable_window_persistence(
            state.clone(),
            Settings::load(&state),
            true,
            "secondary-1",
        );
        assert_eq!(
            restored_secondary.tabs.iter().map(|t| t.rel.clone()).collect::<Vec<_>>(),
            vec!["a2.mmd".to_string()],
            "secondary restores its own tab set"
        );
        assert_eq!(restored_secondary.tabs[0].view, ViewMode::Preview);
        assert_eq!(restored_secondary.tabs[0].diagram_style, 1);
        assert_eq!(restored_secondary.push_options, "secondary.option");

        // Secondary window opened with an explicit file skips restoring its saved tabs.
        let mut secondary_explicit = App::load(a.clone(), Some("a1.md".to_string()));
        secondary_explicit.enable_window_persistence(
            state.clone(),
            Settings::load(&state),
            false,
            "secondary-1",
        );
        assert_eq!(secondary_explicit.tabs.len(), 1);
        assert_eq!(secondary_explicit.tabs[0].rel, "a1.md");

        // Legacy state.conf without any session files still restores main tabs.
        let legacy_state = base.join("legacy.conf");
        let mut legacy_saved = Settings::default();
        legacy_saved.root = Some(canon_a.to_string_lossy().into_owned());
        legacy_saved.open_files = vec!["a1.md".to_string()];
        legacy_saved.active_file = Some("a1.md".to_string());
        legacy_saved.session_saved = Some(true);
        legacy_saved.save(&legacy_state).unwrap();
        let mut legacy = App::load(a.clone(), None);
        legacy.enable_persistence(legacy_state.clone(), Settings::load(&legacy_state), true);
        assert_eq!(legacy.tabs.len(), 1);
        assert_eq!(legacy.tabs[0].rel, "a1.md");

        // Main state still restores B after all secondary/legacy activity.
        let mut restored_b2 = App::load(b.clone(), None);
        restored_b2.enable_persistence(state.clone(), Settings::load(&state), true);
        assert_eq!(restored_b2.tabs.len(), 2);
        assert_eq!(restored_b2.tabs[0].rel, "b1.md");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn window_placement_is_guarded_persisted_per_window_and_close_unregisters() {
        let placement = WindowPlacement {
            position: (-500, -300),
            content_position: (-500, -300),
            content_size: (1200, 800),
            scale: 2.0,
            maximized: false,
            minimized: false,
            full_screen: false,
            restore: Some(((-510, -290), (1180, 790))),
            display: None,
            work_area: None,
        };
        let encoded = placement_to_string(&placement).expect("valid placement encodes");
        let decoded = placement_from_string(&encoded).expect("encoded placement decodes");
        assert_eq!(decoded, placement);
        let plain = WindowPlacement { restore: None, maximized: true, ..placement };
        let plain_encoded = placement_to_string(&plain).unwrap();
        assert_eq!(placement_from_string(&plain_encoded).unwrap(), plain);
        for bad in [
            "",
            "1,2,3",
            "0,0,0,0,1,0,0",
            "0,0,100,100,nan,0,0",
            "0,0,100,100,inf,0,0",
            "0,0,100,100,0,0,0",
            "0,0,100,100,1,2,0",
            "0,0,100,100,1,0,0,1,2,0,0",
            "0,0,1000000,100,1,0,0",
            "x,0,100,100,1,0,0",
        ] {
            assert!(placement_from_string(bad).is_none(), "invalid placement rejected: {bad}");
        }
        let minimized = WindowPlacement { minimized: true, ..placement };
        assert!(placement_to_string(&minimized).is_none());
        let zero = WindowPlacement { content_size: (0, 800), restore: None, ..placement };
        assert!(placement_to_string(&zero).is_none());

        let base = temp_repo("placement");
        let ws = base.join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::write(ws.join("a1.txt"), "alpha\n").unwrap();
        std::fs::write(ws.join("a2.txt"), "beta\n").unwrap();
        let state = base.join("state.conf");
        let mut app = App::load(ws.clone(), Some("a1.txt".to_string()));
        app.enable_persistence(state.clone(), Settings::default(), false);
        assert!(!app.record_window_placement(minimized), "minimized sample ignored");
        assert!(app.window_placement.is_none());
        assert!(!app.record_window_placement(zero), "zero-size sample ignored");
        assert!(app.record_window_placement(placement));
        assert_eq!(app.window_placement, Some(placement));
        assert!(!app.record_window_placement(placement), "duplicate sample does not dirty");
        app.mark_settings_dirty();
        app.flush_settings();
        let session_main = crate::settings::session_path(
            &state,
            "main",
            &app.root.to_string_lossy(),
        );
        assert_eq!(
            Settings::load(&session_main).window_placement.as_deref(),
            Some(encoded.as_str())
        );
        assert_eq!(
            Settings::load(&state).window_placement.as_deref(),
            Some(encoded.as_str()),
            "main legacy mirror also carries placement"
        );
        let mut restored_main = App::load(ws.clone(), None);
        restored_main.enable_persistence(state.clone(), Settings::load(&state), true);
        assert_eq!(restored_main.window_placement, Some(placement));

        // Secondary windows never inherit main geometry; their own session geometry restores
        // even when opened on an explicit file (restore_tabs=false).
        let secondary_placement = WindowPlacement {
            position: (120, 140),
            content_position: (120, 140),
            content_size: (980, 640),
            scale: 1.0,
            ..placement
        };
        let mut secondary = App::load(ws.clone(), None);
        secondary.enable_window_persistence(
            state.clone(),
            Settings::load(&state),
            true,
            "secondary-9",
        );
        assert!(secondary.window_placement.is_none(), "main geometry not inherited");
        secondary.tabs.clear();
        secondary.open_file("a2.txt");
        assert!(secondary.record_window_placement(secondary_placement));
        secondary.mark_settings_dirty();
        secondary.flush_settings();
        assert_eq!(
            Settings::load(&state).window_placement.as_deref(),
            Some(encoded.as_str()),
            "secondary flush does not touch main state"
        );
        let mut secondary_restored = App::load(ws.clone(), Some("a2.txt".to_string()));
        secondary_restored.enable_window_persistence(
            state.clone(),
            Settings::load(&state),
            false,
            "secondary-9",
        );
        assert_eq!(secondary_restored.window_placement, Some(secondary_placement));
        assert_eq!(secondary_restored.tabs.len(), 1);
        assert_eq!(secondary_restored.tabs[0].rel, "a2.txt");

        // Closing a secondary window individually flushes and unregisters it + its session file.
        let canon = std::fs::canonicalize(&ws).unwrap().to_string_lossy().into_owned();
        let record = crate::settings::register_open_window(&state, &canon, None).unwrap();
        assert_eq!(record.id, "secondary-1");
        let mut win = App::load(ws.clone(), Some("a1.txt".to_string()));
        win.enable_window_persistence(state.clone(), Settings::load(&state), false, &record.id);
        win.mark_settings_dirty();
        win.handle_window_close(false);
        assert!(
            crate::settings::WindowRegistry::load(&crate::settings::windows_path(&state))
                .windows
                .iter()
                .all(|w| w.id != record.id),
            "individually closed window removed from registry"
        );
        assert!(
            !crate::settings::session_path(&state, &record.id, &canon).exists(),
            "closed window session file removed"
        );

        // Quitting the whole app preserves registry entries and sessions for next launch.
        let record2 = crate::settings::register_open_window(&state, &canon, None).unwrap();
        assert_eq!(record2.id, "secondary-2", "ids are not reused after close");
        let mut win2 = App::load(ws.clone(), Some("a1.txt".to_string()));
        win2.enable_window_persistence(state.clone(), Settings::load(&state), false, &record2.id);
        win2.record_window_placement(secondary_placement);
        win2.mark_settings_dirty();
        win2.handle_window_close(true);
        let registry = crate::settings::WindowRegistry::load(&crate::settings::windows_path(&state));
        assert!(registry.windows.iter().any(|w| w.id == record2.id), "quit keeps registry entry");
        assert_eq!(registry.next_secondary, 3);
        let session2 = crate::settings::session_path(&state, &record2.id, &canon);
        assert_eq!(
            Settings::load(&session2).window_placement.as_deref(),
            placement_to_string(&secondary_placement).as_deref()
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn minimap_preference_toggles_persists_and_exposes_command() {
        let dir = temp_repo("minimap-pref");
        std::fs::write(dir.join("long.txt"), (0..80).map(|i| format!("line {i}\n")).collect::<String>()).unwrap();
        let mut app = App::load(dir.clone(), Some("long.txt".to_string()));
        assert!(app.minimap, "minimap enabled by default");
        assert_eq!(app.snapshot_settings().minimap, Some(true));
        assert!(COMMANDS.iter().any(|c| c.id == "toggle-minimap" && c.label.contains("minimap")));
        app.toggle_minimap();
        assert!(!app.minimap);
        assert_eq!(app.snapshot_settings().minimap, Some(false));
        assert!(app.status.as_ref().is_some_and(|(m, _)| m.contains("Minimap hidden")));
        let saved = app.snapshot_settings();
        let mut restored = App::load(dir.clone(), None);
        restored.apply_settings(&saved, false);
        assert!(!restored.minimap, "minimap preference restored");
        restored.apply_settings(&Settings { minimap: Some(true), ..Settings::default() }, false);
        assert!(restored.minimap);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rename_recomputes_tab_kind_and_path_helpers_report_workspace_paths() {
        let dir = temp_repo("rename-kind");
        std::fs::write(dir.join("notes.txt"), "# Notes\n\nbody\n").unwrap();
        let mut app = App::load(dir.clone(), Some("notes.txt".to_string()));
        assert_eq!(app.tabs[0].kind, DocKind::Text);
        app.move_path("notes.txt", "notes.md").unwrap();
        assert_eq!(app.tabs[0].rel, "notes.md");
        assert_eq!(app.tabs[0].kind, DocKind::Markdown, "rename updates tab kind");
        app.move_path("notes.md", "notes.rs").unwrap();
        assert_eq!(app.tabs[0].kind, DocKind::Code);

        // Copy path uses the absolute workspace path or the relative path.
        let mut tx = Tx::default();
        app.copy_path("notes.rs", true, &mut tx);
        let abs = dir.join("notes.rs").display().to_string();
        assert!(matches!(&app.status, Some((m, _)) if m.contains("Copied absolute path") && m.contains(&abs)));
        app.copy_path("notes.rs", false, &mut tx);
        assert!(matches!(&app.status, Some((m, _)) if m.contains("Copied relative path") && m.contains("notes.rs")));

        // Reveal command selects the item on macOS and opens the containing folder elsewhere.
        let abs = dir.join("notes.rs");
        let (program, args, shown) = reveal_command(&abs, false);
        assert_eq!(shown, abs.display().to_string());
        if cfg!(target_os = "macos") {
            assert_eq!(program, "open");
            assert_eq!(args, vec!["-R".to_string(), abs.display().to_string()]);
        } else if cfg!(target_os = "windows") {
            assert_eq!(program, "explorer");
            assert!(args[0].starts_with("/select,"));
        } else {
            assert_eq!(program, "xdg-open");
            assert_eq!(args, vec![dir.display().to_string()]);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn navigation_history_goes_back_and_forward_across_files() {
        let dir = temp_repo("nav-history");
        std::fs::write(dir.join("a.txt"), "alpha\nsecond\nthird\n").unwrap();
        std::fs::write(dir.join("b.txt"), "one\ntwo\nthree\nfour\n").unwrap();
        let mut app = App::load(dir.clone(), Some("a.txt".to_string()));
        let mut tx = Tx::default();
        // Place caret on line 2 of a.txt, then jump to line 3 of b.txt.
        app.go_to_line(2, 1, &mut tx);
        let a_line2 = app.tabs[0].edit.focus;
        app.go_to_location("b.txt", 2, 0, &mut tx);
        assert_eq!(app.active_tab().unwrap().rel, "b.txt");
        assert_eq!(app.caret_line(), 2);
        assert_eq!(app.nav_back.len(), 2, "go-to-line and cross-file jump recorded origins");

        // Back restores a.txt at the old caret; forward returns to b.txt line 2.
        assert!(app.navigate_back(&mut tx));
        assert_eq!(app.active_tab().unwrap().rel, "a.txt");
        assert_eq!(app.active_tab().unwrap().edit.focus, a_line2);
        assert!(app.navigate_forward(&mut tx));
        assert_eq!(app.active_tab().unwrap().rel, "b.txt");
        assert_eq!(app.caret_line(), 2);

        // A fresh jump clears the forward stack.
        assert!(app.navigate_back(&mut tx));
        app.go_to_location("b.txt", 3, 0, &mut tx);
        assert!(app.nav_forward.is_empty(), "new jump clears forward history");
        assert!(app.navigate_back(&mut tx));
        assert_eq!(app.active_tab().unwrap().rel, "a.txt");

        // Same-location jumps do not add history entries or duplicates.
        let before = app.nav_back.len();
        let cur = app.caret_line() + 1;
        app.go_to_line(cur, 1, &mut tx);
        assert_eq!(app.nav_back.len(), before, "jump to current caret is not recorded");
        let next = cur + 1;
        app.go_to_line(next, 1, &mut tx);
        assert_eq!(app.nav_back.len(), before + 1);
        app.go_to_line(next, 1, &mut tx);
        assert_eq!(app.nav_back.len(), before + 1, "repeat at same location is not duplicated");

        // Keyboard shortcut: Ctrl+- (macOS) / Alt+Left (elsewhere) goes back.
        let back = KeyEvent {
            key: if cfg!(target_os = "macos") { Key::Command('-') } else { Key::Left },
            mods: if cfg!(target_os = "macos") {
                Mods { ctrl: true, ..Mods::default() }
            } else {
                Mods { alt: true, ..Mods::default() }
            },
        };
        assert!(on_key(&mut app, &back, &mut tx), "back shortcut handled");
        assert!(app.status.as_ref().is_some_and(|(m, _)| m.contains("a.txt:") || m.contains("b.txt:")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn session_restore_keeps_caret_and_collapsed_folds() {
        let dir = temp_repo("restore-caret");
        let code = "fn main() {\n    let a = 1;\n    let b = 2;\n}\n";
        std::fs::write(dir.join("a.rs"), code).unwrap();
        let mut app = App::load(dir.clone(), Some("a.rs".to_string()));
        let caret = code.find("let b").unwrap() + 4;
        app.tabs[0].edit.set_caret(caret);
        app.toggle_fold(0);
        assert!(app.folds["a.rs"].iter().any(|f| f.start_line == 0 && f.collapsed));
        let saved = app.snapshot_session_settings();
        let layout = saved.tab_layouts.iter().find(|l| l.rel == "a.rs").unwrap();
        assert_eq!(layout.caret, Some(caret));
        assert_eq!(layout.collapsed_folds, vec![0]);
        let round = Settings::parse(&saved.render());
        let mut restored = App::load(dir.clone(), None);
        restored.apply_settings(&round, true);
        assert_eq!(restored.tabs[0].rel, "a.rs");
        assert_eq!(restored.tabs[0].edit.focus, caret);
        assert!(
            restored.folds["a.rs"].iter().any(|f| f.start_line == 0 && f.collapsed),
            "collapsed fold restored"
        );
        // A caret beyond a shortened file clamps to a valid char boundary.
        let saved_root = restored.root.to_string_lossy().into_owned();
        let text = format!(
            "root={saved_root}\nsession_saved=true\nopen_file=a.rs\ntab_layout=a.rs\tsource\t0\t99999\t-\t-\n"
        );
        let mut clamped = App::load(dir.clone(), None);
        clamped.apply_settings(&Settings::parse(&text), true);
        assert_eq!(clamped.tabs[0].edit.focus, code.len(), "caret clamps to text length");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn indentation_settings_persist_and_line_endings_convert_with_undo() {
        let dir = temp_repo("indent-eol");
        std::fs::write(dir.join("a.rs"), "fn main() {\n    let x = 1;\n}\n").unwrap();
        let mut app = App::load(dir.clone(), Some("a.rs".to_string()));
        let mut tx = Tx::default();
        assert_eq!(app.indent_width, 4);
        assert!(!app.use_tabs);
        app.set_indent_width(2);
        app.toggle_indent_tabs();
        assert_eq!(app.indent_width, 2);
        assert!(app.use_tabs);
        assert!(matches!(&app.status, Some((m, _)) if m.contains("Tabs (width 2)")));
        let saved = app.snapshot_settings();
        assert_eq!(saved.indent_width, Some(2));
        assert_eq!(saved.use_tabs, Some(true));
        let round = Settings::parse(&saved.render());
        assert_eq!(round.indent_width, Some(2));
        assert_eq!(round.use_tabs, Some(true));
        let mut restored = App::load(dir.clone(), None);
        restored.apply_settings(&round, false);
        assert_eq!(restored.indent_width, 2);
        assert!(restored.use_tabs);

        // CRLF conversion keeps line/column and marks the tab dirty; undo restores LF bytes.
        app.go_to_line(2, 5, &mut tx);
        let caret_before = app.tabs[0].edit.focus;
        let col_before = app.caret_line();
        assert!(app.toggle_line_endings(&mut tx));
        assert_eq!(app.tabs[0].edit.text, "fn main() {\r\n    let x = 1;\r\n}\r\n");
        assert!(app.tabs[0].dirty());
        assert_eq!(app.caret_line(), col_before);
        // Caret column should remain on line 2; byte offset differs only by inserted CRs.
        let text = &app.tabs[0].edit.text;
        let line_start = text[..app.tabs[0].edit.focus].rfind('\n').map(|i| i + 1).unwrap_or(0);
        assert_eq!(text[line_start..app.tabs[0].edit.focus].chars().count(), 4);
        let _ = caret_before;
        app.tabs[0].edit.undo();
        assert_eq!(app.tabs[0].edit.text, "fn main() {\n    let x = 1;\n}\n");
        // Toggle back to LF.
        app.tabs[0].edit.replace_text("a\r\nb\r\n".to_string());
        assert!(app.toggle_line_endings(&mut tx));
        assert_eq!(app.tabs[0].edit.text, "a\nb\n");
        assert!(matches!(&app.status, Some((m, _)) if m.contains("LF")));
        // A single-line file reports no line breaks.
        app.tabs[0].edit.replace_text("single".to_string());
        assert!(!app.toggle_line_endings(&mut tx));
        assert!(matches!(&app.status, Some((m, _)) if m.contains("no line breaks")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn workspace_replace_updates_open_buffers_and_disk_files_and_respects_filters() {
        let dir = temp_repo("ws-replace");
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("src/a.rs"), "foo foo\nlet foo = 1;\n").unwrap();
        std::fs::write(dir.join("src/b.rs"), "foo bar\n").unwrap();
        std::fs::write(dir.join("notes.md"), "foo outside\n").unwrap();
        let mut app = App::load(dir.clone(), Some("src/a.rs".to_string()));
        let mut tx = Tx::default();
        app.sidebar_tab = SidebarTab::Search;
        app.search_query = TextEdit::new("foo");
        app.search_replace = TextEdit::new("baz");
        app.search_include = TextEdit::new("src/");
        assert_eq!(app.replace_in_workspace(&mut tx), 4, "replaced in a.rs buffer and b.rs disk");
        // Open buffer is edited in memory (dirty), not written to disk yet.
        assert_eq!(app.tabs[0].edit.text, "baz baz\nlet baz = 1;\n");
        assert!(app.tabs[0].dirty());
        assert_eq!(std::fs::read_to_string(dir.join("src/a.rs")).unwrap(), "foo foo\nlet foo = 1;\n");
        // Closed in-scope file is written directly; excluded file is untouched.
        assert_eq!(std::fs::read_to_string(dir.join("src/b.rs")).unwrap(), "baz bar\n");
        assert_eq!(std::fs::read_to_string(dir.join("notes.md")).unwrap(), "foo outside\n");
        // Search reruns against new text: no matches for the old query.
        assert!(app.search_hits.is_empty(), "search results refresh after replace");
        assert!(matches!(&app.status, Some((m, _)) if m.contains("4 occurrences in 2 files")));
        // Undo restores the open buffer in one step.
        app.tabs[0].edit.undo();
        assert_eq!(app.tabs[0].edit.text, "foo foo\nlet foo = 1;\n");

        // Regex replacement expands captures in buffers and files.
        app.search_query = TextEdit::new("(f)(o+)");
        app.search_replace = TextEdit::new("$2$1");
        app.search_regex = true;
        app.search_include = TextEdit::new("");
        let n = app.replace_in_workspace(&mut tx);
        assert_eq!(n, 4, "3 in buffer + 1 in notes.md? files: a.rs (3), notes.md (1)");
        assert_eq!(app.tabs[0].edit.text, "oof oof\nlet oof = 1;\n");
        assert_eq!(std::fs::read_to_string(dir.join("notes.md")).unwrap(), "oof outside\n");
        assert_eq!(std::fs::read_to_string(dir.join("src/b.rs")).unwrap(), "baz bar\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn empty_snapshot_for_test(branch: &str) -> GitSnapshot {
        GitSnapshot {
            is_git: true,
            git_sig: "test".into(),
            branch: branch.into(),
            branches: Vec::new(),
            staged: Vec::new(),
            unstaged: Vec::new(),
            conflicts: Vec::new(),
            diff_all: Vec::new(),
            diff_staged: Vec::new(),
            diff_unstaged: Vec::new(),
            history: None,
            history_has_more: false,
            files: Vec::new(),
            folders: Vec::new(),
            merge_in_progress: false,
            git_operation: GitOperation::None,
            rebase_todo: None,
        }
    }

    #[test]
    fn history_pages_and_load_more_append_without_duplicates() {
        let dir = git_repo("history-pages", &[("a.txt", "initial\n")]);
        for i in 0..55 {
            run_in(&dir, &["commit", "-q", "--allow-empty", "-m", &format!("commit {i}")]);
        }
        let page1 = git_log_page(&dir, 0, 50).unwrap();
        assert_eq!(page1.commits.len(), 50);
        assert!(page1.has_more, "older commits remain after the first page");
        assert_eq!(page1.commits[0].subject, "commit 54");
        let page2 = git_log_page(&dir, 50, 50).unwrap();
        assert_eq!(page2.commits.len(), 6);
        assert!(!page2.has_more, "last page reports no more commits");
        assert_eq!(page2.commits[0].subject, "commit 4");
        assert_eq!(page2.commits[5].subject, "init");

        let mut app = App::load(dir.clone(), Some("a.txt".to_string()));
        app.show_history_view();
        assert_eq!(app.history.len(), 50, "first page loaded");
        assert!(app.history_has_more);
        let first_hash = app.history[0].hash.clone();
        app.load_more_history();
        assert_eq!(app.history.len(), 56, "second page appended");
        assert!(!app.history_has_more);
        let mut hashes: Vec<&str> = app.history.iter().map(|c| c.hash.as_str()).collect();
        hashes.sort();
        hashes.dedup();
        assert_eq!(hashes.len(), 56, "no duplicate commits after pagination");
        assert_eq!(app.history[0].hash, first_hash);
        app.load_more_history();
        assert_eq!(app.history.len(), 56);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn async_git_poll_detects_external_changes_and_drops_stale_results() {
        let dir = git_repo("async-poll", &[("a.txt", "one\n")]);
        let mut app = App::load(dir.clone(), Some("a.txt".to_string()));
        let wakes = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let wakes2 = wakes.clone();
        app.set_git_waker(std::sync::Arc::new(move || {
            wakes2.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }));
        assert!(!app.git_sig_update(), "async poll reports no immediate change");
        assert!(app.git_poll_in_flight);
        let mut tx = Tx::default();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while app.git_poll_in_flight && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(2));
            poll(&mut app, 0.016, &mut tx);
        }
        assert!(!app.git_poll_in_flight, "worker poll completed");
        assert!(app.unstaged.is_empty());
        assert!(wakes.load(std::sync::atomic::Ordering::SeqCst) >= 1, "poll worker wakes runtime");

        std::fs::write(dir.join("a.txt"), "two\n").unwrap();
        assert!(!app.git_sig_update());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !app.unstaged.iter().any(|e| e.rel == "a.txt") && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(2));
            poll(&mut app, 0.016, &mut tx);
        }
        assert!(app.unstaged.iter().any(|e| e.rel == "a.txt"), "external edit picked up off-thread");
        assert!(!app.git_poll_in_flight);

        let before_branch = app.branch.clone();
        app.git_info_tx
            .send(GitInfoDone::Poll {
                state_gen: app.git_state_gen.wrapping_sub(1),
                snapshot: Some(empty_snapshot_for_test("stale-branch")),
            })
            .unwrap();
        assert!(!app.drain_git_info_results());
        assert_eq!(app.branch, before_branch, "stale poll snapshot dropped");
        assert!(!app.git_poll_in_flight, "in-flight flag clears even for stale poll results");
        app.git_busy = Some("test job".into());
        app.git_info_tx
            .send(GitInfoDone::Poll {
                state_gen: app.git_state_gen,
                snapshot: Some(empty_snapshot_for_test("busy-branch")),
            })
            .unwrap();
        assert!(!app.drain_git_info_results());
        assert_eq!(app.branch, before_branch, "poll result ignored while git busy");
        app.git_busy = None;
        app.git_info_tx
            .send(GitInfoDone::Poll {
                state_gen: app.git_state_gen,
                snapshot: Some(empty_snapshot_for_test("fresh-branch")),
            })
            .unwrap();
        assert!(app.drain_git_info_results());
        assert_eq!(app.branch, "fresh-branch", "matching poll result applied");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn async_history_pagination_and_commit_diffs_guard_stale_results() {
        let dir = git_repo("async-history", &[("a.txt", "v0\n")]);
        for i in 0..53 {
            run_in(&dir, &["commit", "-q", "--allow-empty", "-m", &format!("empty {i}")]);
        }
        std::fs::write(dir.join("a.txt"), "last-a\n").unwrap();
        run_in(&dir, &["add", "a.txt"]);
        run_in(&dir, &["commit", "-q", "-m", "change a"]);
        std::fs::write(dir.join("b.txt"), "last-b\n").unwrap();
        run_in(&dir, &["add", "b.txt"]);
        run_in(&dir, &["commit", "-q", "-m", "add b"]);

        let mut app = App::load(dir.clone(), Some("a.txt".to_string()));
        let wakes = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let wakes2 = wakes.clone();
        app.set_git_waker(std::sync::Arc::new(move || {
            wakes2.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }));
        let mut tx = Tx::default();
        let pump_until = |app: &mut App, tx: &mut Tx, cond: &dyn Fn(&App) -> bool| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
            while !cond(app) && std::time::Instant::now() < deadline {
                std::thread::sleep(std::time::Duration::from_millis(2));
                poll(app, 0.016, tx);
            }
            assert!(cond(app), "condition not reached before timeout");
        };
        app.show_history_view();
        assert!(app.history_loading, "history request dispatched asynchronously");
        assert!(app.history.is_empty(), "history populates only after worker result");
        pump_until(&mut app, &mut tx, &|a| !a.history_loading && !a.history_patch_loading);
        assert_eq!(app.history.len(), 50, "first async page loaded");
        assert!(app.history_has_more);
        assert_eq!(app.history_selected, Some(0));
        assert!(app.history_error.is_none());
        assert!(app.history_diff.files().iter().any(|f| f.path() == "b.txt"));
        assert!(!app.history_diff.files().iter().any(|f| f.path() == "a.txt"));

        app.load_more_history();
        assert!(app.history_more_loading, "second page dispatched asynchronously");
        pump_until(&mut app, &mut tx, &|a| !a.history_more_loading);
        assert_eq!(app.history.len(), 56);
        assert!(!app.history_has_more);
        assert_eq!(app.history_selected, Some(0));
        assert!(app.history_error.is_none());

        app.select_history_commit(1);
        app.select_history_commit(0);
        assert!(app.history_patch_loading);
        pump_until(&mut app, &mut tx, &|a| !a.history_patch_loading);
        assert_eq!(app.history_selected, Some(0));
        assert!(app.history_diff.files().iter().any(|f| f.path() == "b.txt"));
        assert!(!app.history_diff.files().iter().any(|f| f.path() == "a.txt"), "stale patch dropped");
        app.select_history_commit(1);
        pump_until(&mut app, &mut tx, &|a| !a.history_patch_loading);
        assert_eq!(app.history_selected, Some(1));
        assert!(app.history_diff.files().iter().any(|f| f.path() == "a.txt"));

        let len_before = app.history.len();
        app.git_info_tx
            .send(GitInfoDone::History {
                generation: app.history_gen.wrapping_sub(1),
                append: false,
                skip: 0,
                result: Ok(HistoryPage { commits: Vec::new(), has_more: false }),
            })
            .unwrap();
        assert!(!app.drain_git_info_results());
        assert_eq!(app.history.len(), len_before, "stale history page ignored");
        let files_before = app.history_diff.files().len();
        app.git_info_tx
            .send(GitInfoDone::Patch {
                generation: app.history_patch_gen.wrapping_sub(1),
                hash: app.history[1].hash.clone(),
                result: Ok(String::new()),
            })
            .unwrap();
        assert!(!app.drain_git_info_results());
        assert_eq!(app.history_diff.files().len(), files_before, "stale patch ignored");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn native_picker_commands_and_results_open_windows_or_cancel() {
        let (program, args) = native_picker_command(NativePickerKind::Folder);
        assert!(!program.is_empty());
        assert!(!args.is_empty());
        if cfg!(target_os = "macos") {
            assert_eq!(program, "osascript");
            assert!(args[1].contains("choose folder"));
            let (_, file_args) = native_picker_command(NativePickerKind::File);
            assert!(file_args[1].contains("choose file"));
        } else if cfg!(target_os = "windows") {
            assert_eq!(program, "powershell");
            assert!(args[2].contains("FolderBrowserDialog"));
            let (_, file_args) = native_picker_command(NativePickerKind::File);
            assert!(file_args[2].contains("OpenFileDialog"));
        } else {
            assert_eq!(program, "sh");
            assert!(args[1].contains("zenity") && args[1].contains("kdialog"));
        }

        let base = temp_repo("native-picker");
        let folder = base.join("picked-folder");
        std::fs::create_dir_all(&folder).unwrap();
        let file = base.join("picked.txt");
        std::fs::write(&file, "picked\n").unwrap();
        let mut app = App::load(base.clone(), None);

        app.picker_tx
            .send(PickerOutcome {
                kind: NativePickerKind::Folder,
                result: Ok(folder.display().to_string()),
            })
            .unwrap();
        assert!(app.drain_picker_results());
        let (root, open) = app.window_request.take().expect("folder window request");
        assert_eq!(root, std::fs::canonicalize(&folder).unwrap());
        assert!(open.is_none());

        app.picker_tx
            .send(PickerOutcome {
                kind: NativePickerKind::File,
                result: Ok(file.display().to_string()),
            })
            .unwrap();
        assert!(app.drain_picker_results());
        let (root, open) = app.window_request.take().expect("file window request");
        assert_eq!(root, base);
        assert_eq!(open.as_deref(), Some("picked.txt"));

        // Cancellation is a quiet status, malformed paths report errors without a request.
        app.picker_tx
            .send(PickerOutcome {
                kind: NativePickerKind::Folder,
                result: Err("execution error: User canceled. (-128)".into()),
            })
            .unwrap();
        assert!(app.drain_picker_results());
        assert!(app.window_request.is_none());
        assert!(matches!(&app.status, Some((m, _)) if m.contains("Picker cancelled")));
        app.picker_tx
            .send(PickerOutcome {
                kind: NativePickerKind::Folder,
                result: Ok(base.join("missing").display().to_string()),
            })
            .unwrap();
        assert!(app.drain_picker_results());
        assert!(app.window_request.is_none());
        assert!(matches!(&app.status, Some((m, _)) if m.contains("Cannot open")));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn workspace_replace_undo_restores_buffers_and_disk_and_skips_modified_files() {
        let dir = temp_repo("ws-replace-undo");
        std::fs::write(dir.join("a.txt"), "foo foo\n").unwrap();
        std::fs::write(dir.join("b.txt"), "foo\n").unwrap();
        let mut app = App::load(dir.clone(), Some("a.txt".to_string()));
        let mut tx = Tx::default();
        app.set_sidebar_tab(SidebarTab::Search);
        app.search_query = TextEdit::new("foo");
        app.search_replace = TextEdit::new("bar");
        assert_eq!(app.replace_in_workspace(&mut tx), 3);
        assert_eq!(app.tabs[0].edit.text, "bar bar\n");
        assert_eq!(std::fs::read_to_string(dir.join("b.txt")).unwrap(), "bar\n");
        assert!(app.can_undo_workspace_replace());
        assert_eq!(app.undo_workspace_replace(&mut tx), 3);
        assert_eq!(app.tabs[0].edit.text, "foo foo\n");
        assert!(!app.tabs[0].dirty(), "undo returns buffer to saved text");
        assert_eq!(std::fs::read_to_string(dir.join("b.txt")).unwrap(), "foo\n");
        assert!(!app.can_undo_workspace_replace());
        assert!(matches!(&app.status, Some((m, _)) if m.contains("Undid workspace replace: reverted 3 occurrences in 2 files")));
        assert!(app.can_redo_workspace_replace());
        assert_eq!(app.redo_workspace_replace(&mut tx), 3);
        assert_eq!(app.tabs[0].edit.text, "bar bar\n");
        assert_eq!(std::fs::read_to_string(dir.join("b.txt")).unwrap(), "bar\n");
        assert!(matches!(&app.status, Some((m, _)) if m.contains("Redid workspace replace: applied 3 occurrences in 2 files")));
        assert!(!app.can_redo_workspace_replace());
        assert!(app.can_undo_workspace_replace());
        assert_eq!(app.undo_workspace_replace(&mut tx), 3);
        assert_eq!(app.tabs[0].edit.text, "foo foo\n");

        // Two replacements stack; repeated undo walks back in reverse order.
        assert_eq!(app.replace_in_workspace(&mut tx), 3);
        app.search_query = TextEdit::new("bar");
        app.search_replace = TextEdit::new("baz");
        assert_eq!(app.replace_in_workspace(&mut tx), 3);
        assert_eq!(app.tabs[0].edit.text, "baz baz\n");
        assert_eq!(app.undo_workspace_replace(&mut tx), 3);
        assert_eq!(app.tabs[0].edit.text, "bar bar\n");
        assert!(app.can_undo_workspace_replace());
        assert_eq!(app.undo_workspace_replace(&mut tx), 3);
        assert_eq!(app.tabs[0].edit.text, "foo foo\n");
        assert_eq!(std::fs::read_to_string(dir.join("b.txt")).unwrap(), "foo\n");
        assert!(!app.can_undo_workspace_replace());
        assert!(matches!(&app.status, Some((m, _)) if m.contains("Undid workspace replace")));
        assert_eq!(app.undo_workspace_replace(&mut tx), 0);
        assert!(matches!(&app.status, Some((m, _)) if m.contains("No workspace replace to undo")));

        // Files edited after the replace are skipped rather than overwritten.
        app.search_query = TextEdit::new("foo");
        app.search_replace = TextEdit::new("qux");
        assert_eq!(app.replace_in_workspace(&mut tx), 3);
        app.tabs[0].edit.replace_text("baz baz\nedited after replace\n".to_string());
        std::fs::write(dir.join("b.txt"), "changed on disk\n").unwrap();
        assert_eq!(app.undo_workspace_replace(&mut tx), 0);
        assert!(matches!(&app.status, Some((m, _)) if m.contains("nothing undone")));
        assert_eq!(app.tabs[0].edit.text, "baz baz\nedited after replace\n");
        assert_eq!(std::fs::read_to_string(dir.join("b.txt")).unwrap(), "changed on disk\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn async_workspace_replace_runs_on_worker_and_guards_pending() {
        let dir = temp_repo("ws-replace-async");
        std::fs::write(dir.join("a.txt"), "foo\n").unwrap();
        std::fs::write(dir.join("b.txt"), "foo\n").unwrap();
        let mut app = App::load(dir.clone(), Some("a.txt".to_string()));
        let wakes = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let wakes2 = wakes.clone();
        app.set_search_waker(std::sync::Arc::new(move || {
            wakes2.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }));
        app.search_query = TextEdit::new("foo");
        app.search_replace = TextEdit::new("baz");
        let mut tx = Tx::default();
        assert_eq!(app.replace_in_workspace(&mut tx), 0, "async start returns immediately");
        assert!(app.workspace_replace_pending());
        assert_eq!(app.tabs[0].edit.text, "foo\n", "open buffer untouched until worker result");
        assert_eq!(std::fs::read_to_string(dir.join("b.txt")).unwrap(), "foo\n");
        assert_eq!(app.replace_in_workspace(&mut tx), 0);
        assert!(matches!(&app.status, Some((m, _)) if m.contains("already running")));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while app.workspace_replace_pending() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(2));
            poll(&mut app, 0.016, &mut tx);
        }
        assert!(!app.workspace_replace_pending(), "worker result drained");
        assert_eq!(app.tabs[0].edit.text, "baz\n");
        assert!(app.tabs[0].dirty());
        assert_eq!(std::fs::read_to_string(dir.join("b.txt")).unwrap(), "baz\n");
        assert!(wakes.load(std::sync::atomic::Ordering::SeqCst) >= 1, "worker wakes runtime");
        assert!(matches!(&app.status, Some((m, _)) if m.contains("Replaced 2 occurrences in 2 files")));
        assert!(app.can_undo_workspace_replace());
        assert_eq!(app.undo_workspace_replace(&mut tx), 2);
        assert_eq!(app.tabs[0].edit.text, "foo\n");
        assert_eq!(std::fs::read_to_string(dir.join("b.txt")).unwrap(), "foo\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn global_preferences_sync_across_main_and_secondary_windows() {
        let dir = temp_repo("global-prefs");
        std::fs::write(dir.join("a.txt"), "alpha\n").unwrap();
        let state = dir.join("state.conf");
        let mut main = App::load(dir.clone(), Some("a.txt".to_string()));
        main.enable_persistence(state.clone(), Settings::default(), false);
        main.toggle_minimap();
        main.toggle_word_wrap();
        main.flush_settings();
        let prefs = crate::settings::prefs_path(&state);
        assert!(prefs.is_file(), "prefs.conf written");
        let saved_prefs = Settings::load(&prefs);
        assert_eq!(saved_prefs.minimap, Some(false));
        assert_eq!(saved_prefs.word_wrap, Some(true));
        assert!(saved_prefs.open_files.is_empty(), "prefs.conf excludes session tab lists");

        // A secondary window starts with the shared preferences and writes back its own edits.
        let mut secondary = App::load(dir.clone(), Some("a.txt".to_string()));
        secondary.enable_window_persistence(
            state.clone(),
            Settings::load(&state),
            true,
            "secondary-1",
        );
        assert!(!secondary.minimap);
        assert!(secondary.word_wrap);
        secondary.toggle_minimap();
        secondary.flush_settings();
        assert_eq!(Settings::load(&prefs).minimap, Some(true));
        assert_eq!(
            Settings::load(&state).minimap,
            Some(false),
            "secondary preference edits do not rewrite main workspace state.conf"
        );

        // Main picks up the secondary's preference edit on its next poll/sync tick and reports
        // the change so the runtime repaints.
        let mut tx = Tx::default();
        let changed = poll(&mut main, 1.0, &mut tx);
        assert!(changed, "preference sync from another window reports a repaint");
        assert!(main.minimap, "main synced secondary minimap preference");

        // Main edits font size; secondary picks it up without re-running enable.
        main.adjust_font(2.0);
        let font = main.font_size;
        main.flush_settings();
        secondary.flush_settings();
        assert!((secondary.font_size - font).abs() < 0.01, "secondary synced main font preference");

        // New windows inherit the merged preferences even if state.conf's legacy prefs are older.
        let mut third = App::load(dir.clone(), Some("a.txt".to_string()));
        third.enable_window_persistence(
            state.clone(),
            Settings::load(&state),
            true,
            "secondary-2",
        );
        assert!(third.minimap);
        assert!(third.word_wrap);
        assert!((third.font_size - font).abs() < 0.01);

        // Theme and indentation changes also round-trip through the shared file.
        secondary.toggle_theme(true);
        secondary.set_indent_width(2);
        secondary.toggle_indent_tabs();
        secondary.flush_settings();
        main.flush_settings();
        assert_eq!(main.dark_override, secondary.dark_override);
        assert_eq!(main.indent_width, 2);
        assert!(main.use_tabs);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn single_hit_workspace_replace_revalidates_and_supports_regex_captures() {
        let dir = temp_repo("ws-replace-single");
        std::fs::write(dir.join("a.txt"), "foo one\nfoo two\n").unwrap();
        std::fs::write(dir.join("b.txt"), "foo three\n").unwrap();
        let mut app = App::load(dir.clone(), Some("a.txt".to_string()));
        let mut tx = Tx::default();
        app.set_sidebar_tab(SidebarTab::Search);
        app.search_query = TextEdit::new("foo");
        app.search_replace = TextEdit::new("baz");
        app.run_search();
        assert_eq!(app.search_hits.len(), 3);
        let b_idx = app.search_hits.iter().position(|h| h.rel == "b.txt").unwrap();
        app.search_selected = b_idx;
        assert!(app.replace_selected_search_hit(&mut tx));
        assert_eq!(app.active_tab().map(|t| t.rel.as_str()), Some("b.txt"));
        assert_eq!(app.tabs[app.active].edit.text, "baz three\n");
        assert!(app.tabs[app.active].dirty(), "single-file replace edits the open buffer");
        assert_eq!(std::fs::read_to_string(dir.join("b.txt")).unwrap(), "foo three\n", "disk untouched until save");
        assert_eq!(app.search_hits.len(), 2, "remaining matches refreshed in a.txt");
        app.tabs[app.active].edit.undo();
        assert_eq!(app.tabs[app.active].edit.text, "foo three\n", "buffer undo restores single match");

        // Regex capture replacement applies only to the selected hit.
        app.open_file("a.txt");
        app.search_query = TextEdit::new("(foo) (one)");
        app.search_replace = TextEdit::new("$2-$1");
        app.search_regex = true;
        app.run_search();
        assert_eq!(app.search_hits.len(), 1);
        app.search_selected = 0;
        app.tabs[app.active].edit.replace_text("foo one\nfoo two\n".to_string());
        app.run_search();
        assert!(app.replace_selected_search_hit(&mut tx));
        assert_eq!(app.tabs[app.active].edit.text, "one-foo\nfoo two\n");
        assert_eq!(app.search_hits.len(), 0, "replaced hit no longer matches");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn workspace_replace_journal_survives_restart_and_handles_corruption() {
        let dir = temp_repo("ws-replace-journal");
        std::fs::write(dir.join("a.txt"), "foo foo\n").unwrap();
        std::fs::write(dir.join("b.txt"), "foo\n").unwrap();
        let state = dir.join("state.conf");
        let mut app = App::load(dir.clone(), Some("a.txt".to_string()));
        app.enable_persistence(state.clone(), Settings::default(), false);
        app.search_query = TextEdit::new("foo");
        app.search_replace = TextEdit::new("bar");
        let mut tx = Tx::default();
        assert_eq!(app.replace_in_workspace(&mut tx), 3);
        assert!(app.save_active(), "save open buffer so both files hold replaced text");
        let journal = crate::settings::replace_journal_path(
            &state,
            "main",
            &app.root.to_string_lossy(),
        );
        assert!(journal.is_file(), "replace journal written beside session file");

        // Restarting restores the undo stack from the journal; undo/redo affect open + disk files.
        let mut restored = App::load(dir.clone(), Some("a.txt".to_string()));
        restored.enable_persistence(state.clone(), Settings::load(&state), false);
        assert!(restored.can_undo_workspace_replace(), "undo stack restored after restart");
        assert_eq!(restored.undo_workspace_replace(&mut tx), 3);
        assert_eq!(restored.tabs[0].edit.text, "foo foo\n");
        assert_eq!(std::fs::read_to_string(dir.join("b.txt")).unwrap(), "foo\n");
        assert!(restored.can_redo_workspace_replace(), "redo stack persisted by undo");
        assert_eq!(restored.redo_workspace_replace(&mut tx), 3);
        assert_eq!(restored.tabs[0].edit.text, "bar bar\n");
        assert_eq!(std::fs::read_to_string(dir.join("b.txt")).unwrap(), "bar\n");

        // A corrupt journal is ignored without losing the ability to make new replacements.
        std::fs::write(&journal, b"not a journal").unwrap();
        let mut bad = App::load(dir.clone(), Some("a.txt".to_string()));
        bad.enable_persistence(state.clone(), Settings::load(&state), false);
        assert!(!bad.can_undo_workspace_replace());
        assert!(!bad.can_redo_workspace_replace());
        bad.search_query = TextEdit::new("bar");
        bad.search_replace = TextEdit::new("baz");
        assert_eq!(bad.replace_in_workspace(&mut tx), 3);
        let good = std::fs::read(&journal).expect("new valid journal overwrites corrupt data");
        let mut cursor = &good[..];
        assert!(read_replace_stacks(&mut cursor, good.len() as u64).is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }


    #[test]
    fn search_file_cap_reports_truncation_for_ux() {
        let files: Vec<String> = (0..3005).map(|i| format!("f{i}.txt")).collect();
        let mut app = App::skeleton(PathBuf::from("/tmp"), files.clone(), build_tree(&files));
        let (capped, truncated) = app.filtered_search_files_capped();
        assert_eq!(capped.len(), SEARCH_MAX_FILES);
        assert!(truncated, "file cap reports truncation");
        app.search_query = TextEdit::new("x");
        app.search_include = TextEdit::new("f1*");
        let (capped, truncated) = app.filtered_search_files_capped();
        assert!(capped.len() < SEARCH_MAX_FILES);
        assert!(!truncated, "narrow include filter clears truncation");
    }


    #[test]
    fn workspace_search_filters_support_braces_classes_and_anchoring() {
        let files = vec![
            "src/main.rs".to_string(),
            "src/lib.rs".to_string(),
            "src/util.rs".to_string(),
            "docs/src/notes.md".to_string(),
            "tests/test_a.js".to_string(),
            "tests/test_b.ts".to_string(),
            "notes.txt".to_string(),
        ];
        let names = |include: &str, exclude: &str| -> Vec<String> {
            search_filter_files(files.clone().into_iter(), include, exclude)
        };
        assert_eq!(
            names("src/{main,lib}.rs", ""),
            vec!["src/main.rs".to_string(), "src/lib.rs".to_string()]
        );
        assert_eq!(
            names("src/[ml]*.rs", ""),
            vec!["src/main.rs".to_string(), "src/lib.rs".to_string()]
        );
        assert_eq!(
            names("src/[!m]*.rs", ""),
            vec!["src/lib.rs".to_string(), "src/util.rs".to_string()]
        );
        // Anchored leading slash matches only from the workspace root.
        assert_eq!(
            names("/src/*.rs", ""),
            vec![
                "src/main.rs".to_string(),
                "src/lib.rs".to_string(),
                "src/util.rs".to_string()
            ]
        );
        assert_eq!(
            names("**/test_*.{js,ts}", ""),
            vec!["tests/test_a.js".to_string(), "tests/test_b.ts".to_string()]
        );
        assert_eq!(names("*.{rs,md}", "").len(), 4);
        assert_eq!(
            names("src/", "src/{lib,util}.rs"),
            vec!["src/main.rs".to_string()]
        );
        // Escaped wildcard matches a literal asterisk filename.
        assert!(search_filter_matches_single("weird*name.txt", "weird\\*name.txt", false));
        assert!(!search_filter_matches_single("weirdXname.txt", "weird\\*name.txt", false));
        // Negation uses last-match-wins, including re-including earlier excludes.
        assert_eq!(
            names("!tests/**", ""),
            vec![
                "src/main.rs".to_string(),
                "src/lib.rs".to_string(),
                "src/util.rs".to_string(),
                "docs/src/notes.md".to_string(),
                "notes.txt".to_string()
            ]
        );
        assert_eq!(
            names("", "src/**,!src/main.rs"),
            vec![
                "src/main.rs".to_string(),
                "docs/src/notes.md".to_string(),
                "tests/test_a.js".to_string(),
                "tests/test_b.ts".to_string(),
                "notes.txt".to_string()
            ]
        );
        assert_eq!(
            names("src/{main,lib}.rs,!src/lib.rs", ""),
            vec!["src/main.rs".to_string()]
        );
        // Escaped commas and whitespace stay literal in patterns.
        let special = vec![
            "weird,name.txt".to_string(),
            "notes one.txt".to_string(),
            "other.txt".to_string(),
        ];
        assert_eq!(
            search_filter_files(special.clone().into_iter(), "weird\\,name.txt", ""),
            vec!["weird,name.txt".to_string()]
        );
        assert_eq!(
            search_filter_files(special.into_iter(), "notes\\ one.txt", ""),
            vec!["notes one.txt".to_string()]
        );
    }

    #[test]
    fn configurable_search_limits_persist_and_drive_file_cap() {
        let files: Vec<String> = (0..600).map(|i| format!("f{i:03}.txt")).collect();
        let mut app = App::skeleton(PathBuf::from("/tmp"), files.clone(), build_tree(&files));
        let mut tx = Tx::default();
        app.set_search_limits(200, 50, &mut tx);
        assert_eq!(app.search_max_files, 200);
        assert_eq!(app.search_max_hits, 50);
        let (capped, truncated) = app.filtered_search_files_capped();
        assert_eq!(capped.len(), 200);
        assert!(truncated);
        let saved = app.snapshot_prefs();
        assert_eq!(saved.search_max_files, Some(200));
        assert_eq!(saved.search_max_hits, Some(50));
        let round = Settings::parse(&saved.render());
        let mut restored = App::skeleton(PathBuf::from("/tmp"), files, build_tree(&[]));
        restored.apply_settings(&round, false);
        assert_eq!(restored.search_max_files, 200);
        assert_eq!(restored.search_max_hits, 50);
        assert_eq!(restored.snapshot_prefs().search_max_files, Some(200));
        // Lower bounds clamp to safe minimums; presets exist in the command palette.
        app.set_search_limits(1, 1, &mut tx);
        assert_eq!(app.search_max_files, 100);
        assert_eq!(app.search_max_hits, 20);
        assert!(COMMANDS.iter().any(|c| c.id == "search-limits-extended"));
        assert!(COMMANDS.iter().any(|c| c.id == "search-limits-max"));
        assert!(COMMANDS.iter().any(|c| c.id == "search-limits-default"));
    }


    #[test]
    fn replace_journal_streams_large_entries_without_size_cap() {
        let dir = temp_repo("journal-stream");
        let big_before = "a".repeat(1024 * 1024);
        let big_after = "b".repeat(1024 * 1024);
        let undo = vec![WorkspaceReplaceUndo {
            entries: vec![WorkspaceReplaceEntry {
                rel: "big.txt".to_string(),
                before: big_before.clone(),
                after: big_after.clone(),
                count: 1,
                was_open: false,
            }],
        }];
        let redo: Vec<WorkspaceReplaceUndo> = Vec::new();
        let path = dir.join("large.journal");
        {
            let file = std::fs::File::create(&path).unwrap();
            let mut writer = std::io::BufWriter::new(file);
            write_replace_stacks(&mut writer, &undo, &redo).unwrap();
            writer.flush().unwrap();
        }
        let len = std::fs::metadata(&path).unwrap().len();
        assert!(len > 2 * 1024 * 1024, "journal streams multi-megabyte entries");
        let file = std::fs::File::open(&path).unwrap();
        let mut reader = std::io::BufReader::new(file);
        let (read_undo, read_redo) = read_replace_stacks(&mut reader, len).expect("large journal decodes");
        assert!(read_redo.is_empty());
        assert_eq!(read_undo[0].entries[0].before.len(), 1024 * 1024);
        assert_eq!(read_undo[0].entries[0].after, big_after);
        let file = std::fs::File::open(&path).unwrap();
        let mut reader = std::io::BufReader::new(file);
        assert!(read_replace_stacks(&mut reader, len - 1).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }


    #[test]
    fn stale_search_hits_do_not_open_or_replace_in_the_wrong_file() {
        let dir = temp_repo("stale-search-hit");
        std::fs::write(dir.join("a.txt"), "foo alpha\\n").unwrap();
        std::fs::write(dir.join("b.txt"), "foo beta\\n").unwrap();
        let mut app = App::load(dir.clone(), Some("a.txt".to_string()));
        let mut tx = Tx::default();
        app.search_query = TextEdit::new("foo");
        app.search_replace = TextEdit::new("bar");
        app.run_search();
        let b_idx = app.search_hits.iter().position(|h| h.rel == "b.txt").unwrap();
        std::fs::remove_file(dir.join("b.txt")).unwrap();
        app.search_selected = b_idx;
        assert!(!app.replace_selected_search_hit(&mut tx), "stale hit cannot replace");
        assert_eq!(app.tabs[app.active].rel, "a.txt");
        assert_eq!(app.tabs[app.active].edit.text, "foo alpha\\n", "other file untouched");
        assert!(matches!(&app.status, Some((m, _)) if m.contains("Could not open b.txt")));
        app.search_selected = b_idx;
        app.open_search_hit(b_idx, &mut tx);
        assert_eq!(app.tabs[app.active].rel, "a.txt", "stale hit cannot switch files");
        assert_eq!(app.tabs[app.active].edit.text, "foo alpha\\n");
        assert!(matches!(&app.status, Some((m, _)) if m.contains("Could not open b.txt")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn case_only_rename_updates_disk_and_tab_path() {
        let dir = temp_repo("case-rename");
        std::fs::write(dir.join("Foo.rs"), "fn main() {}\\n").unwrap();
        let mut app = App::load(dir.clone(), Some("Foo.rs".to_string()));
        app.move_path("Foo.rs", "foo.rs").expect("case-only rename succeeds");
        assert_eq!(app.tabs[0].rel, "foo.rs");
        assert_eq!(std::fs::read_to_string(dir.join("foo.rs")).unwrap(), "fn main() {}\\n");
        let names: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok().map(|e| e.file_name().to_string_lossy().into_owned()))
            .collect();
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        assert!(names.iter().any(|n| n == "foo.rs"));
        let _ = names;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn caret_change_marks_session_dirty_and_persists_layout() {
        let dir = temp_repo("caret-persist");
        let body: String = (0..20).map(|i| format!("line {i}\\n")).collect();
        std::fs::write(dir.join("a.txt"), &body).unwrap();
        let state = dir.join("state.conf");
        let mut app = App::load(dir.clone(), Some("a.txt".to_string()));
        app.enable_persistence(state.clone(), Settings::default(), false);
        let mut tx = Tx::default();
        app.go_to_line(7, 3, &mut tx);
        let caret = app.tabs[0].edit.focus;
        app.flush_settings();
        let session = crate::settings::session_path(
            &state,
            "main",
            &app.root.to_string_lossy(),
        );
        let saved = Settings::load(&session);
        let layout = saved.tab_layouts.iter().find(|l| l.rel == "a.txt").expect("layout saved");
        assert_eq!(layout.caret, Some(caret), "caret movement dirties session layout");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn markdown_scroll_sync_falls_back_beyond_line_anchor_cap() {
        let text: String = (0..900).map(|i| format!("line {i}\n")).collect();
        let anchors = markdown_line_anchors_g(&text, GroupId::Left);
        assert_eq!(anchors.len(), 800, "line anchors are capped for rendering cost");
        let mut app = App::skeleton(PathBuf::from("/tmp"), Vec::new(), build_tree(&[]));
        app.sync[GroupId::Left.index()].preview_line_blocks = anchors
            .iter()
            .enumerate()
            .map(|(line, _)| (line, vec![(line as f32 * 10.0, line as f32 * 10.0 + 8.0)]))
            .collect();
        assert!(app.preview_y_for_line(GroupId::Left, 799).is_some());
        assert!(
            app.preview_y_for_line(GroupId::Left, 800).is_none(),
            "beyond anchors returns None so preview block/ratio fallback maps it"
        );
        assert!(app.preview_y_for_line(GroupId::Left, 890).is_none());
        assert!(app.source_line_for_preview_y(GroupId::Left, 7995.0).is_some());
        assert!(
            app.source_line_for_preview_y(GroupId::Left, 10000.0).is_none(),
            "preview position beyond anchors uses block fallback"
        );
    }

    #[test]
    fn save_as_remaps_diagnostics_folds_and_kind() {
        let dir = temp_repo("save-as-remap");
        let code = "fn main() {\n    let x = 1;\n}\n";
        std::fs::write(dir.join("notes.txt"), code).unwrap();
        let mut app = App::load(dir.clone(), Some("notes.txt".to_string()));
        let mut tx = Tx::default();
        app.diagnostics.insert(
            "notes.txt".to_string(),
            vec![lsp::Diagnostic {
                range: lsp::Range {
                    start: lsp::Position { line: 0, character: 0 },
                    end: lsp::Position { line: 0, character: 1 },
                },
                severity: lsp::Severity::Warning,
                message: "old diagnostic".to_string(),
                source: "test".to_string(),
                code: None,
            }],
        );
        app.sync_active_folds();
        app.open_save_as_prompt(&mut tx);
        app.prompt.as_mut().unwrap().input.replace_text("notes.md".to_string());
        app.submit_prompt(&mut tx);
        assert_eq!(app.tabs[0].rel, "notes.md");
        assert_eq!(app.tabs[0].kind, DocKind::Markdown);
        assert!(!app.diagnostics.contains_key("notes.txt"), "old diagnostics removed");
        assert!(!app.folds.contains_key("notes.txt"), "old folds removed");
        assert_eq!(app.tabs[0].saved, code);
        let _ = std::fs::remove_dir_all(&dir);
    }


    #[test]
    fn open_file_rejects_binary_and_oversized_files_without_changing_tabs() {
        let dir = temp_repo("open-limits");
        std::fs::write(dir.join("ok.txt"), "fine\n").unwrap();
        std::fs::write(dir.join("bin.dat"), [0xff_u8, 0xfe, 0x00]).unwrap();
        std::fs::write(dir.join("huge.txt"), vec![b'a'; 8 * 1024 * 1024 + 1]).unwrap();
        let mut app = App::load(dir.clone(), Some("ok.txt".to_string()));
        assert_eq!(app.tabs.len(), 1);
        app.open_file("bin.dat");
        assert_eq!(app.tabs.len(), 1, "binary file not opened");
        assert!(matches!(&app.status, Some((m, _)) if m.contains("not UTF-8")));
        app.open_file("huge.txt");
        assert_eq!(app.tabs.len(), 1, "oversized file not opened");
        assert!(matches!(&app.status, Some((m, _)) if m.contains("too large")));
        assert_eq!(app.tabs[0].rel, "ok.txt");
        let _ = std::fs::remove_dir_all(&dir);
    }


    #[test]
    fn external_unreadable_and_oversized_changes_mark_conflict_and_clear_after_reload() {
        let dir = temp_repo("external-conflict");
        std::fs::write(dir.join("a.txt"), "one\n").unwrap();
        let mut app = App::load(dir.clone(), Some("a.txt".to_string()));
        let mut tx = Tx::default();
        assert!(!app.tabs[0].disk_conflict);

        // External binary replacement is rejected without advancing mtime or overwriting later.
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(dir.join("a.txt"), [0xff_u8, 0xfe, 0x00]).unwrap();
        poll(&mut app, 2.0, &mut tx);
        assert_eq!(app.tabs[0].edit.text, "one\n");
        assert!(app.tabs[0].disk_conflict, "unreadable external change flagged as conflict");
        // User edit + auto-save path must skip conflicted tab rather than overwrite binary file.
        app.tabs[0].edit.replace_text("local draft\n".to_string());
        app.auto_save = true;
        assert_eq!(app.auto_save_dirty(), true);
        assert_eq!(std::fs::read(dir.join("a.txt")).unwrap(), vec![0xff, 0xfe, 0x00]);
        app.tabs[0].edit.replace_text("one\n".to_string());

        // Restoring valid text clears the conflict after a successful reload.
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(dir.join("a.txt"), "two\n").unwrap();
        poll(&mut app, 2.0, &mut tx);
        assert_eq!(app.tabs[0].edit.text, "two\n");
        assert!(!app.tabs[0].disk_conflict, "successful reload clears conflict");

        // Explicit reload also rejects an oversized external file, then clears after a good reload.
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(dir.join("a.txt"), vec![b'a'; 8 * 1024 * 1024 + 1]).unwrap();
        app.reload_active();
        assert_eq!(app.tabs[0].edit.text, "two\n");
        assert!(app.tabs[0].disk_conflict);
        assert!(matches!(&app.status, Some((m, _)) if m.contains("too large")));
        app.tabs[0].disk_conflict = true;
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(dir.join("a.txt"), "three\n").unwrap();
        app.refresh_all();
        assert_eq!(app.tabs[0].edit.text, "three\n");
        assert!(!app.tabs[0].disk_conflict, "refresh reload clears conflict");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn workspace_replace_skips_closed_files_above_search_size_cap() {
        let dir = temp_repo("replace-size-cap");
        std::fs::write(dir.join("a.txt"), "foo alpha\n").unwrap();
        let big = format!("foo {}\n", "x".repeat(600 * 1024));
        std::fs::write(dir.join("big.txt"), &big).unwrap();
        let mut app = App::load(dir.clone(), Some("a.txt".to_string()));
        let mut tx = Tx::default();
        app.search_query = TextEdit::new("foo");
        app.search_replace = TextEdit::new("bar");
        app.run_search();
        assert!(app.search_hits.iter().all(|h| h.rel != "big.txt"), "search skips oversized file");
        assert_eq!(app.replace_in_workspace(&mut tx), 1);
        assert_eq!(app.tabs[0].edit.text, "bar alpha\n");
        assert_eq!(
            std::fs::read_to_string(dir.join("big.txt")).unwrap(),
            big,
            "replace does not mutate an oversized closed file search skipped"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn git_changes_mark_oversized_worktree_blob_binary_without_diff() {
        let dir = git_repo("huge-git", &[("a.txt", "one\n"), ("tracked.txt", "small\n")]);
        std::fs::write(dir.join("a.txt"), "two\n").unwrap();
        std::fs::write(dir.join("tracked.txt"), vec![b'x'; 8 * 1024 * 1024 + 1]).unwrap();
        let big = std::fs::File::create(dir.join("untracked.bin")).unwrap();
        big.set_len(8 * 1024 * 1024 + 1).unwrap();
        drop(big);
        let changes = working_tree_changes(&dir);
        assert!(
            changes.unstaged.iter().any(|e| e.rel == "tracked.txt" && e.binary),
            "oversized tracked file surfaces as binary entry"
        );
        assert!(
            changes.unstaged.iter().any(|e| e.rel == "untracked.bin" && e.binary),
            "oversized untracked file surfaces as binary entry"
        );
        assert!(
            changes.all_diffs.iter().all(|d| d.path() != "tracked.txt" && d.path() != "untracked.bin"),
            "oversized files produce no huge diff payload"
        );
        assert!(changes.unstaged_diffs.is_empty() || changes.unstaged_diffs.iter().all(|d| d.path() != "tracked.txt"));
    }


    #[test]
    fn file_shortcuts_ignore_unrelated_focus_and_focus_other_group_moves_editor_focus() {
        let dir = temp_repo("focus-routing");
        std::fs::write(dir.join("a.txt"), "alpha\n").unwrap();
        std::fs::write(dir.join("b.txt"), "beta\n").unwrap();
        let mut app = App::load(dir.clone(), Some("a.txt".to_string()));
        app.open_file("b.txt");
        let mut tx = Tx::default();
        // Focus other group updates active_group and marks the target group's buffer focused.
        app.toggle_split_editor();
        let before = app.active_group;
        app.focus_other_group(&mut tx);
        assert_ne!(app.active_group, before);
        assert!(app.active_tab().is_some_and(|t| t.edit.focused), "target editor marked focused");
        let _ = std::fs::remove_dir_all(&dir);
    }


    #[test]
    fn stage_file_accepts_deleted_and_binary_conflict_resolutions() {
        let dir = merge_conflict_repo("stage-del-conflict", "a.txt", "base\n", "ours\n", "theirs\n");
        let mut app = App::load(dir.clone(), Some("a.txt".to_string()));
        std::fs::remove_file(dir.join("a.txt")).unwrap();
        app.stage_file("a.txt");
        assert!(run_in(&dir, &["ls-files", "-u", "--", "a.txt"]).trim().is_empty());
        let _ = std::fs::remove_dir_all(&dir);

        let dir = merge_conflict_repo("stage-bin-conflict", "a.txt", "base\n", "ours\n", "theirs\n");
        let mut app = App::load(dir.clone(), Some("a.txt".to_string()));
        std::fs::write(dir.join("a.txt"), [0u8, 255, 1, 2]).unwrap();
        app.stage_file("a.txt");
        assert!(run_in(&dir, &["ls-files", "-u", "--", "a.txt"]).trim().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn git_changes_read_symlink_targets_without_following_them() {
        let dir = git_repo("symlink-diff", &[("a", "alpha\n"), ("b", "beta\n")]);
        std::os::unix::fs::symlink("a", dir.join("link")).unwrap();
        run_in(&dir, &["add", "link"]);
        run_in(&dir, &["commit", "-q", "-m", "symlink"]);
        std::fs::remove_file(dir.join("link")).unwrap();
        std::os::unix::fs::symlink("b", dir.join("link")).unwrap();
        let changes = working_tree_changes(&dir);
        let entry = changes.unstaged.iter().find(|e| e.rel == "link").expect("link modified");
        assert!(!entry.binary);
        let diff = changes.unstaged_diffs.iter().find(|d| d.path() == "link").expect("link diff");
        let patch = diff.patch();
        assert!(patch.contains("-a") && patch.contains("+b"), "link target diff: {patch}");
        assert!(!patch.contains("beta"), "does not follow symlink target contents");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn history_reports_corrupt_log_errors_but_unborn_head_is_empty() {
        let dir = git_repo("history-corrupt", &[("a.txt", "one\n")]);
        let head = run_in(&dir, &["rev-parse", "HEAD"]).trim().to_string();
        let obj = dir.join(".git/objects").join(&head[..2]).join(&head[2..]);
        std::fs::remove_file(&obj).unwrap();
        let mut app = App::load(dir.clone(), Some("a.txt".to_string()));
        app.show_history_view();
        assert!(app.history.is_empty());
        assert!(app.history_error.is_some(), "corrupt git log surfaces an error");
        let _ = std::fs::remove_dir_all(&dir);

        let dir = temp_repo("history-unborn");
        run_in(&dir, &["init", "-q", "-b", "main"]);
        let mut app = App::load(dir.clone(), Some("missing.txt".to_string()));
        app.show_history_view();
        assert!(app.history.is_empty());
        assert!(app.history_error.is_none(), "unborn HEAD is an empty history, not an error");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pull_conflict_refreshes_files_and_reloads_conflicted_tab() {
        let base = temp_repo("pull-conflict-refresh");
        let bare = base.join("remote.git");
        let run_base = |args: &[&str]| {
            let out = Command::new("git").arg("-C").arg(&base).args(args).output().expect("git runs");
            assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        };
        run_base(&["init", "--bare", "-q", "remote.git"]);
        let a = base.join("a");
        init_repo_at(&a);
        std::fs::write(a.join("a.txt"), "base\n").unwrap();
        run_in(&a, &["add", "."]);
        run_in(&a, &["commit", "-q", "-m", "base"]);
        run_in(&a, &["remote", "add", "origin", bare.to_str().unwrap()]);
        run_in(&a, &["push", "-q", "-u", "origin", "main"]);
        run_in(&base, &["clone", "-q", "remote.git", "b"]);
        let b = base.join("b");
        run_in(&b, &["config", "user.email", "t@example.com"]);
        run_in(&b, &["config", "user.name", "T"]);
        std::fs::write(b.join("a.txt"), "upstream\n").unwrap();
        std::fs::write(b.join("upstream.txt"), "new file\n").unwrap();
        run_in(&b, &["add", "."]);
        run_in(&b, &["commit", "-q", "-m", "upstream"]);
        run_in(&b, &["push", "-q"]);

        std::fs::write(a.join("a.txt"), "local\n").unwrap();
        run_in(&a, &["add", "a.txt"]);
        run_in(&a, &["commit", "-q", "-m", "local"]);
        let mut app = App::load(a.clone(), Some("a.txt".to_string()));
        app.pull_mode = PullMode::Merge;
        assert!(!app.pull_remote(), "conflicting merge pull fails");
        assert!(app.conflicts.iter().any(|e| e.rel == "a.txt"), "conflict recorded");
        assert!(app.files.iter().any(|f| f == "upstream.txt"), "pull failure refreshes explorer snapshot");
        assert!(app.tabs[0].edit.text.contains("<<<<<<<"), "conflicted tab reloaded from disk: {:?}", app.tabs[0].edit.text);
        let _ = std::fs::remove_dir_all(&base);
    }


    #[test]
    fn reload_clean_tabs_refreshes_find_matches() {
        let dir = temp_repo("reload-find");
        std::fs::write(dir.join("a.txt"), "alpha foo\n").unwrap();
        let mut app = App::load(dir.clone(), Some("a.txt".to_string()));
        let mut tx = Tx::default();
        app.find = Some(FindState::new(TextEdit::new("changed"), None, false));
        app.update_find(&mut tx);
        assert_eq!(app.find.as_ref().unwrap().matches.len(), 0);
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(dir.join("a.txt"), "changed once\n").unwrap();
        assert_eq!(app.reload_clean_tabs(), 1);
        assert_eq!(app.find.as_ref().unwrap().matches.len(), 1, "find recomputed after reload");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn grouped_edits_preserve_caret_through_undo_and_redo() {
        let dir = temp_repo("redo-caret");
        std::fs::write(dir.join("a.txt"), "line1\nline2\nline3\n").unwrap();
        let mut app = App::load(dir.clone(), Some("a.txt".to_string()));
        let mut tx = Tx::default();
        let careted = "line1\nli".len();
        app.tabs[0].edit.set_caret(careted);
        assert!(app.toggle_line_endings(&mut tx));
        assert!(app.tabs[0].edit.text.contains("\r\n"));
        assert_eq!(line_col_at(&app.tabs[0].edit.text, app.tabs[0].edit.focus), (1, 2));
        app.tabs[0].edit.undo();
        app.tabs[0].edit.redo();
        assert_eq!(
            line_col_at(&app.tabs[0].edit.text, app.tabs[0].edit.focus),
            (1, 2),
            "redo restores caret after line-ending conversion"
        );

        std::fs::write(dir.join("b.txt"), "abc\ndef\nghi\n").unwrap();
        app.open_file("b.txt");
        app.tabs[app.active].edit.set_caret("abc\nde".len());
        let edits = vec![lsp::TextEdit {
            range: lsp::Range {
                start: lsp::Position { line: 0, character: 0 },
                end: lsp::Position { line: 0, character: 3 },
            },
            new_text: "xyz".into(),
        }];
        assert!(app.apply_formatting_edits(GroupId::Left, app.active, &edits));
        assert_eq!(app.tabs[app.active].edit.text, "xyz\ndef\nghi\n");
        assert_eq!(line_col_at(&app.tabs[app.active].edit.text, app.tabs[app.active].edit.focus), (1, 2));
        app.tabs[app.active].edit.undo();
        app.tabs[app.active].edit.redo();
        assert_eq!(
            line_col_at(&app.tabs[app.active].edit.text, app.tabs[app.active].edit.focus),
            (1, 2),
            "redo restores caret after formatting"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn go_to_line_keeps_caret_before_crlf_and_regex_handles_crlf() {
        let dir = temp_repo("crlf-goto");
        std::fs::write(dir.join("a.txt"), "aa\r\nbb\r\n").unwrap();
        let mut app = App::load(dir.clone(), Some("a.txt".to_string()));
        let mut tx = Tx::default();
        app.go_to_line(1, 99, &mut tx);
        assert_eq!(app.tabs[0].edit.focus, 2, "caret sits before CR, not between CR and LF");
        let foo = find_matches_with(
            "foo\r\nbar\r\nfoo\r\n",
            "foo$",
            MatchOpts { match_case: false, whole_word: false, regex: true },
        )
        .unwrap();
        assert_eq!(foo, vec![(0, 3), (10, 13)], "$ matches before CRLF");
        let bar = find_matches_with(
            "foo\r\nbar\r\n",
            "^bar$",
            MatchOpts { match_case: false, whole_word: false, regex: true },
        )
        .unwrap();
        assert_eq!(bar, vec![(5, 8)]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_session_file_falls_back_to_legacy_state() {
        let dir = temp_repo("corrupt-session");
        std::fs::write(dir.join("a.txt"), "a\n").unwrap();
        std::fs::write(dir.join("b.txt"), "b\n").unwrap();
        let canon = std::fs::canonicalize(&dir).unwrap();
        let canon_str = canon.to_string_lossy().into_owned();
        let state = dir.join("config/state.conf");
        let mut saved = Settings::default();
        saved.root = Some(canon_str.clone());
        saved.open_files = vec!["a.txt".into(), "b.txt".into()];
        saved.active_file = Some("a.txt".into());
        saved.session_saved = Some(true);
        let session = crate::settings::session_path(&state, "main", &canon_str);
        std::fs::create_dir_all(session.parent().unwrap()).unwrap();
        std::fs::write(&session, "garbage\n").unwrap();
        let mut app = App::load(dir.clone(), None);
        app.enable_persistence(state.clone(), saved, true);
        let rels: Vec<&str> = app.tabs.iter().map(|t| t.rel.as_str()).collect();
        assert!(rels.contains(&"a.txt") && rels.contains(&"b.txt"), "legacy state restored: {rels:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn markdown_task_toggle_runs_edit_bookkeeping() {
        let dir = temp_repo("task-toggle");
        std::fs::write(dir.join("notes.md"), "- [ ] task\n").unwrap();
        let mut app = App::load(dir.clone(), Some("notes.md".to_string()));
        app.auto_save = true;
        app.find = Some(FindState::new(TextEdit::new("- [x] task"), None, false));
        let mut tx = Tx::default();
        app.sync_find_after_edit();
        assert_eq!(app.find.as_ref().unwrap().matches.len(), 0);
        let offset = app.tabs[0].edit.text.find('[').unwrap();
        assert!(app.toggle_markdown_task_with_tx(offset, true, &mut tx));
        assert_eq!(app.tabs[0].edit.text, "- [x] task\n");
        assert!(app.auto_save_due.is_some(), "task toggle arms auto-save timer");
        assert_eq!(app.find.as_ref().unwrap().matches.len(), 1, "find matches refresh after task toggle");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn poll_deletion_flags_conflict_and_reload_clears_conflict_after_recreate() {
        let dir = temp_repo("poll-delete");
        std::fs::write(dir.join("a.txt"), "one\n").unwrap();
        let mut app = App::load(dir.clone(), Some("a.txt".to_string()));
        let mut tx = Tx::default();
        app.tabs[0].mtime = std::fs::metadata(dir.join("a.txt")).ok().and_then(|m| m.modified().ok());
        std::fs::remove_file(dir.join("a.txt")).unwrap();
        poll(&mut app, 2.0, &mut tx);
        assert!(app.tabs[0].disk_conflict, "poll-detected deletion marks conflict");
        assert!(app.status.as_ref().is_some_and(|(m, _)| m.contains("deleted on disk")));
        app.tabs[0].disk_conflict = false;
        app.tabs[0].mtime = None;
        assert_eq!(app.reload_clean_tabs(), 0);
        assert!(app.tabs[0].disk_conflict, "missed deletion is still flagged");
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(dir.join("a.txt"), "two\n").unwrap();
        assert_eq!(app.reload_clean_tabs(), 1);
        assert!(!app.tabs[0].disk_conflict);
        assert_eq!(app.tabs[0].edit.text, "two\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn move_path_rejects_symlink_destination_collisions() {
        use std::os::unix::fs::symlink;
        let dir = temp_repo("rename-symlink");
        std::fs::write(dir.join("a.txt"), "hello\n").unwrap();
        symlink("a.txt", dir.join("link.txt")).unwrap();
        symlink("missing.txt", dir.join("dangling.txt")).unwrap();
        let mut app = App::load(dir.clone(), Some("a.txt".to_string()));
        for dest in ["link.txt", "dangling.txt"] {
            let err = app.move_path("a.txt", dest).unwrap_err();
            assert!(err.contains("already exists"), "{dest}: {err}");
            assert!(std::fs::symlink_metadata(dir.join(dest)).unwrap().file_type().is_symlink());
            assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "hello\n");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn new_file_and_folder_do_not_follow_symlinks() {
        use std::os::unix::fs::symlink;
        let dir = temp_repo("create-symlink");
        let outside = temp_repo("create-symlink-outside");
        let outside_file = outside.join("escaped.txt");
        symlink(&outside_file, dir.join("link.txt")).unwrap();
        let outside_dir = outside.join("linked-dir");
        symlink(&outside_dir, dir.join("linkdir")).unwrap();
        let mut app = App::load(dir.clone(), None);
        let mut tx = Tx::default();

        app.open_new_file_prompt(None, &mut tx);
        app.prompt.as_mut().unwrap().input = TextEdit::new("link.txt");
        app.submit_prompt(&mut tx);
        assert!(app.prompt.as_ref().and_then(|p| p.error.as_ref()).is_some());
        assert!(!outside_file.exists(), "dangling symlink destination not followed");

        app.prompt.as_mut().unwrap().input = TextEdit::new("linkdir/new.txt");
        app.submit_prompt(&mut tx);
        assert!(app.prompt.as_ref().and_then(|p| p.error.as_ref()).is_some());
        assert!(!outside_dir.join("new.txt").exists(), "parent symlink not followed for files");

        app.prompt = None;
        app.open_new_folder_prompt(None, &mut tx);
        app.prompt.as_mut().unwrap().input = TextEdit::new("linkdir/newdir");
        app.submit_prompt(&mut tx);
        assert!(app.prompt.as_ref().and_then(|p| p.error.as_ref()).is_some());
        assert!(!outside_dir.join("newdir").exists(), "parent symlink not followed for folders");
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&outside);
    }

    #[test]
    fn refresh_during_tree_rename_keeps_draft() {
        let dir = temp_repo("refresh-rename");
        std::fs::write(dir.join("a.txt"), "a\n").unwrap();
        let mut app = App::load(dir.clone(), Some("a.txt".to_string()));
        assert!(app.begin_tree_rename("a.txt"));
        let editing = app.tree.editing().map(str::to_string);
        assert!(editing.is_some());
        app.refresh_all();
        assert_eq!(app.tree.editing().map(str::to_string), editing, "draft stays active");
        assert!(app.status.as_ref().is_some_and(|(m, _)| m.contains("Finish or cancel the rename")));
        let _ = std::fs::remove_dir_all(&dir);
    }


    #[test]
    fn lsp_text_edit_range_prevents_double_dot_and_replaces_typed_prefix() {
        let dir = temp_repo("completion-textedit");
        let src = "const x = Math.\n";
        std::fs::write(dir.join("a.ts"), src).unwrap();
        let range = lsp::Range {
            start: lsp::Position { line: 0, character: 14 },
            end: lsp::Position { line: 0, character: 15 },
        };
        let item = CompletionItem {
            label: "abs".into(),
            detail: "(x: number): number".into(),
            kind: CompletionKind::Lsp("method"),
            template: None,
            insert_text: Some(".abs".into()),
            filter_text: Some(".abs".into()),
            sort_text: Some("11".into()),
            edit_range: Some(range),
        };
        assert_eq!(
            filter_completion_items(&[item.clone()], "ab").len(),
            1,
            "leading-dot filterText still matches typed member prefix"
        );
        let mut app = App::load(dir.clone(), Some("a.ts".to_string()));
        app.tabs[0].edit.set_caret(src.len() - 1);
        app.completion = Some(CompletionState {
            all: vec![item.clone()],
            items: vec![item.clone()],
            selected: 0,
            start: src.len() - 1,
            end: src.len() - 1,
            prefix: String::new(),
            group: GroupId::Left,
        });
        assert!(app.accept_completion());
        assert_eq!(app.tabs[0].edit.text, "const x = Math.abs\n", "no duplicated dot after `Math.`");

        // If the user typed more of the member while the list stayed open, the server's old
        // dot-only range is widened to cover the typed suffix.
        let typed = "const x = Math.ab\n";
        app.tabs[0].edit.replace_text(typed.to_string());
        app.tabs[0].edit.set_caret(typed.len() - 1);
        app.completion = Some(CompletionState {
            all: vec![item.clone()],
            items: vec![item.clone()],
            selected: 0,
            start: 15,
            end: 17,
            prefix: "ab".into(),
            group: GroupId::Left,
        });
        assert!(app.accept_completion());
        assert_eq!(app.tabs[0].edit.text, "const x = Math.abs\n", "typed member prefix replaced once");

        // Range-less `.member` insertText also avoids double dots.
        let mut no_range = item.clone();
        no_range.edit_range = None;
        app.tabs[0].edit.replace_text("const x = Math.\n".to_string());
        app.tabs[0].edit.set_caret(15);
        app.completion = Some(CompletionState {
            all: vec![no_range.clone()],
            items: vec![no_range],
            selected: 0,
            start: 15,
            end: 15,
            prefix: String::new(),
            group: GroupId::Left,
        });
        assert!(app.accept_completion());
        assert_eq!(app.tabs[0].edit.text, "const x = Math.abs\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn completion_respects_lsp_filter_and_sort_text() {
        let item = |label: &str, filter: Option<&str>, sort: Option<&str>| CompletionItem {
            label: label.to_string(),
            detail: String::new(),
            kind: CompletionKind::Lsp("fn"),
            template: None,
            insert_text: None,
            filter_text: filter.map(str::to_string),
            sort_text: sort.map(str::to_string),
            edit_range: None,
        };
        let all = vec![
            item("zebra", None, Some("b")),
            item("alpha", Some("beta_target"), Some("a")),
            item("gamma", None, Some("0")),
        ];
        let ranked = filter_completion_items(&all, "");
        assert_eq!(
            ranked.iter().map(|i| i.label.as_str()).collect::<Vec<_>>(),
            vec!["gamma", "alpha", "zebra"],
            "LSP sortText and server order beat label length/sort"
        );
        let filtered = filter_completion_items(&all, "bet");
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].label, "alpha", "filterText drives matching");
    }

    #[test]
    fn recent_files_and_folders_persist_sync_and_clear() {
        let dir = temp_repo("recent-app");
        let state_dir = temp_repo("recent-state");
        let state = state_dir.join("state.conf");
        std::fs::write(dir.join("a.txt"), "a\n").unwrap();
        std::fs::write(dir.join("b.txt"), "b\n").unwrap();
        let other = temp_repo("recent-other");
        let other_file = other.join("other.txt");
        std::fs::write(&other_file, "other\n").unwrap();
        let mut app = App::load(dir.clone(), Some("a.txt".to_string()));
        app.enable_persistence(state.clone(), Settings::default(), false);
        app.open_file("a.txt");
        let root = std::fs::canonicalize(&dir).unwrap();
        assert_eq!(app.recent_folders.first().map(String::as_str), Some(root.to_string_lossy().as_ref()));
        app.open_file("b.txt");
        assert!(app.recent_files[0].ends_with("b.txt"));
        assert!(app.recent_files.iter().any(|p| p.ends_with("a.txt")));
        // Another window sees updates on sync and the recent palette filters both kinds.
        app.open_recent_folder(&root.to_string_lossy());
        assert!(app.window_request.is_some());
        let mut second = App::load(dir.clone(), None);
        second.enable_persistence(state.clone(), Settings::default(), false);
        second.recent_files.clear();
        assert!(second.flush_settings());
        assert!(second.recent_files.iter().any(|p| p.ends_with("b.txt")), "synced from recent.conf");
        second.palette = Some(Palette { kind: PaletteKind::Recent, query: TextEdit::new("b.txt"), sel: 0 });
        let rows = palette_rows(&second);
        assert!(rows.iter().any(|r| matches!(r, PaletteRow::RecentFile { path } if path.ends_with("b.txt"))));
        let other_abs = std::fs::canonicalize(&other_file).unwrap().to_string_lossy().into_owned();
        second.open_recent_file(&other_abs, &mut Tx::default());
        assert!(second.window_request.is_some(), "file outside workspace opens a window");
        let missing = other.join("gone.txt").to_string_lossy().into_owned();
        second.recent_files.insert(0, missing.clone());
        second.open_recent_file(&missing, &mut Tx::default());
        assert!(!second.recent_files.contains(&missing), "missing recent file is dropped");
        second.clear_recent();
        assert!(second.recent_files.is_empty() && second.recent_folders.is_empty());
        assert!(crate::settings::RecentLists::load(&crate::settings::recent_path(&state)).files.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&state_dir);
        let _ = std::fs::remove_dir_all(&other);
    }


    #[test]
    fn local_completion_navigates_accepts_and_dismisses_through_global_keys() {
        let dir = temp_repo("completion-keys");
        let src = "def calculate_total(items):\n    return sum(items)\n\ndef calculate_tax(items):\n    return 0\n\ndef main():\n    calc\n";
        std::fs::write(dir.join("calc.py"), src).unwrap();
        let mut app = App::load(dir.clone(), Some("calc.py".to_string()));
        app.editor_field_focused = true;
        let caret = src.find("    calc\n").unwrap() + "    calc".len();
        app.tabs[0].edit.set_caret(caret);
        let mut tx = Tx::default();
        assert!(app.open_completion(&mut tx), "local completion opens without LSP");
        assert!(app.lsp_completion_pending.is_none());
        let len = app.completion.as_ref().unwrap().items.len();
        assert!(len >= 2);
        let down = KeyEvent { key: Key::Down, mods: Mods::CTRL };
        assert!(on_key(&mut app, &down, &mut tx));
        assert_eq!(app.completion.as_ref().map(|c| c.selected), Some(1));
        let up = KeyEvent { key: Key::Up, mods: Mods::default() };
        assert!(on_key(&mut app, &up, &mut tx));
        assert_eq!(app.completion.as_ref().map(|c| c.selected), Some(0));
        // Up from the first item wraps to the last item rather than closing.
        assert!(on_key(&mut app, &up, &mut tx));
        assert_eq!(app.completion.as_ref().map(|c| c.selected), Some(len - 1));
        assert!(on_key(&mut app, &down, &mut tx));
        assert_eq!(app.completion.as_ref().map(|c| c.selected), Some(0));

        let picked = app.completion.as_ref().unwrap().items[0].label.clone();
        let tab = KeyEvent { key: Key::Tab, mods: Mods::default() };
        assert!(on_key(&mut app, &tab, &mut tx));
        assert!(app.completion.is_none());
        assert!(app.tabs[0].edit.text.contains(&format!("    {picked}\n")), "Tab accepts local completion");

        app.tabs[0].edit.undo();
        let caret = app.tabs[0].edit.text.find("    calc\n").unwrap() + "    calc".len();
        app.tabs[0].edit.set_caret(caret);
        assert!(app.open_completion(&mut tx));
        let picked = app.completion.as_ref().unwrap().items[0].label.clone();
        let enter = KeyEvent { key: Key::Enter, mods: Mods::default() };
        assert!(on_key(&mut app, &enter, &mut tx));
        assert!(app.completion.is_none());
        assert!(app.tabs[0].edit.text.contains(&format!("    {picked}\n")), "Enter accepts local completion");

        app.tabs[0].edit.undo();
        let caret = app.tabs[0].edit.text.find("    calc\n").unwrap() + "    calc".len();
        app.tabs[0].edit.set_caret(caret);
        assert!(app.open_completion(&mut tx));
        let esc = KeyEvent { key: Key::Escape, mods: Mods::default() };
        assert!(on_key(&mut app, &esc, &mut tx));
        assert!(app.completion.is_none(), "Escape dismisses local completion");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn diagnostic_hover_shows_problem_message_without_language_server() {
        let dir = temp_repo("diag-hover");
        let src = "fn main() {\n    let unused = 1;\n}\n";
        std::fs::write(dir.join("a.rs"), src).unwrap();
        let mut app = App::load(dir.clone(), Some("a.rs".to_string()));
        let byte = src.find("unused").unwrap() + 2;
        app.diagnostics.insert(
            "a.rs".to_string(),
            vec![lsp::Diagnostic {
                range: lsp::Range {
                    start: lsp::Position { line: 1, character: 8 },
                    end: lsp::Position { line: 1, character: 14 },
                },
                severity: lsp::Severity::Warning,
                message: "`unused` is declared but its value is never read".into(),
                source: "typescript".into(),
                code: Some("6133".into()),
            }],
        );
        let mut tx = Tx::default();
        app.hover_pointer_moved(GroupId::Left, Some(byte), &mut tx);
        assert!(app.hover.is_none(), "pointer hover waits for debounce");
        app.show_pointer_hover(GroupId::Left, "a.rs", byte);
        let hover = app.hover.as_ref().expect("diagnostic hover shown");
        assert!(hover.markdown.contains("Warning"), "severity label: {}", hover.markdown);
        assert!(hover.markdown.contains("unused"), "problem message: {}", hover.markdown);
        assert!(hover.markdown.contains("typescript 6133"), "source/code: {}", hover.markdown);
        // Leaving the range starts a hide grace, then clears the non-sticky card.
        let far = src.find("fn main").unwrap();
        app.hover_pointer_moved(GroupId::Left, Some(far), &mut tx);
        assert!(app.hover.is_some(), "leaving range keeps hover during hide grace");
        app.hover_hide_due = Some(-1.0);
        poll(&mut app, 0.016, &mut tx);
        assert!(app.hover.is_none());

        // Cmd+I / caret hover also reports diagnostics even when no language server is running.
        app.tabs[0].edit.set_caret(byte);
        assert!(app.show_hover_at_caret(&mut tx));
        assert!(app.hover.as_ref().is_some_and(|h| h.sticky && h.markdown.contains("never read")));
        app.hover_pointer_moved(GroupId::Left, Some(far), &mut tx);
        assert!(
            app.hover.as_ref().is_some_and(|h| h.sticky && h.markdown.contains("never read")),
            "sticky Cmd+I hover is not replaced by pointer movement"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn save_as_export_and_copy_refuse_symlink_destinations() {
        use std::os::unix::fs::symlink;
        let dir = temp_repo("write-symlink");
        let outside = temp_repo("write-symlink-outside");
        std::fs::write(dir.join("a.txt"), "hello\n").unwrap();
        std::fs::write(dir.join("diagram.mmd"), "graph TD\nA-->B\n").unwrap();
        let outside_file = outside.join("escaped.txt");
        let outside_svg = outside.join("escaped.svg");
        symlink(&outside_file, dir.join("link.txt")).unwrap();
        symlink(&outside, dir.join("linkdir")).unwrap();
        symlink(&outside_svg, dir.join("diagram.svg")).unwrap();
        let mut app = App::load(dir.clone(), Some("a.txt".to_string()));
        let mut tx = Tx::default();

        app.open_save_as_prompt(&mut tx);
        app.prompt.as_mut().unwrap().input = TextEdit::new("link.txt");
        app.submit_prompt(&mut tx);
        assert!(app.prompt.as_ref().and_then(|p| p.error.as_ref()).is_some());
        assert!(!outside_file.exists(), "dangling Save As symlink not followed");
        app.prompt.as_mut().unwrap().input = TextEdit::new("linkdir/out.txt");
        app.submit_prompt(&mut tx);
        assert!(app.prompt.as_ref().and_then(|p| p.error.as_ref()).is_some());
        assert!(!outside.join("out.txt").exists(), "symlinked Save As parent not followed");
        app.prompt = None;

        app.open_file("diagram.mmd");
        let k = rune_kit::Kit::neutral(true);
        assert!(!app.export_active_diagram_svg(&k));
        assert!(!outside_svg.exists(), "SVG export does not follow symlink");

        assert!(copy_workspace_entry(&dir, "a.txt", "link.txt").is_err());
        assert!(!outside_file.exists());
        app.refresh_files();
        assert!(app.copy_tree_entry("a.txt", "", &mut tx));
        assert!(!outside_file.exists(), "copy skips dangling symlink destination");
        assert_eq!(std::fs::read_to_string(dir.join("a copy.txt")).unwrap(), "hello\n");
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&outside);
    }

    #[test]
    fn reopen_closed_tab_reloads_clean_disk_content_and_flags_dirty_conflicts() {
        let dir = temp_repo("reopen-closed");
        std::fs::write(dir.join("a.txt"), "old\n").unwrap();
        let mut app = App::load(dir.clone(), Some("a.txt".to_string()));
        let mut tx = Tx::default();
        app.close_tab(0);
        std::fs::write(dir.join("a.txt"), "new\n").unwrap();
        app.reopen_closed_tab(&mut tx);
        assert_eq!(app.tabs[0].edit.text, "new\n", "clean reopened tab takes current disk text");
        assert_eq!(app.tabs[0].saved, "new\n");
        assert!(!app.tabs[0].dirty());
        assert!(!app.tabs[0].disk_conflict);

        std::fs::write(dir.join("b.txt"), "base\n").unwrap();
        let mut app = App::load(dir.clone(), Some("b.txt".to_string()));
        app.tabs[0].edit.replace_text("local\n".to_string());
        app.close_tab(0);
        std::fs::write(dir.join("b.txt"), "external\n").unwrap();
        app.reopen_closed_tab(&mut tx);
        assert_eq!(app.tabs[0].edit.text, "local\n", "dirty reopened tab preserves unsaved text");
        assert_eq!(app.tabs[0].saved, "base\n");
        assert!(app.tabs[0].dirty());
        assert!(app.tabs[0].disk_conflict, "external disk change on dirty closed tab is flagged");

        // Clean closed tab whose file vanished still restores text but is marked conflicted.
        std::fs::write(dir.join("gone.txt"), "gone\n").unwrap();
        let mut gone = App::load(dir.clone(), Some("gone.txt".to_string()));
        gone.close_tab(0);
        std::fs::remove_file(dir.join("gone.txt")).unwrap();
        gone.reopen_closed_tab(&mut tx);
        assert_eq!(gone.tabs[0].edit.text, "gone\n");
        assert!(gone.tabs[0].disk_conflict);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reload_preserves_caret_and_selection_by_line_col() {
        let dir = temp_repo("reload-caret");
        std::fs::write(dir.join("a.txt"), "alpha\nbeta\ngamma\n").unwrap();
        let mut app = App::load(dir.clone(), Some("a.txt".to_string()));
        let mut tx = Tx::default();
        let beta = app.tabs[0].edit.text.find("beta").unwrap();
        app.tabs[0].edit.set_caret(beta + 2);
        std::fs::write(dir.join("a.txt"), "zero\nalpha\nbeta\ngamma\n").unwrap();
        poll(&mut app, 2.0, &mut tx);
        assert_eq!(app.tabs[0].edit.text, "zero\nalpha\nbeta\ngamma\n");
        assert_eq!(
            line_col_at(&app.tabs[0].edit.text, app.tabs[0].edit.focus),
            (1, 2),
            "external reload preserves line/column instead of jumping to EOF"
        );
        assert_eq!(app.tabs[0].edit.carets().len(), 1);

        // Manual reload preserves a forward selection mapped by line/column.
        let beta = app.tabs[0].edit.text.find("beta").unwrap();
        app.tabs[0].edit.set_selection(beta + 1, beta + 4);
        std::fs::write(dir.join("a.txt"), "zero\nalpha\nbeta\ngamma\nextra\n").unwrap();
        app.reload_active();
        assert_eq!(app.tabs[0].edit.selected(), "eta");
        assert_eq!(app.tabs[0].edit.carets().len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn toggle_line_endings_preserves_unicode_carets_and_selection() {
        let dir = temp_repo("eol-unicode");
        std::fs::write(dir.join("a.rs"), "éx\nfoo\n").unwrap();
        let mut app = App::load(dir.clone(), Some("a.rs".to_string()));
        let mut tx = Tx::default();
        app.tabs[0]
            .edit
            .set_carets(rune::edit::Caret::selection(0, 3), [rune::edit::Caret::caret(5)]);
        assert!(app.toggle_line_endings(&mut tx));
        assert_eq!(app.tabs[0].edit.text, "éx\r\nfoo\r\n");
        let carets = app.tabs[0].edit.carets();
        assert_eq!(carets.len(), 2, "secondary caret preserved");
        assert_eq!(carets[0], rune::edit::Caret::selection(0, 3), "unicode selection preserved");
        assert_eq!(carets[1], rune::edit::Caret::caret(6), "secondary caret mapped by line/col");
        app.tabs[0].edit.undo();
        assert_eq!(app.tabs[0].edit.text, "éx\nfoo\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fold_at_caret_uses_primary_caret_with_multi_cursor() {
        let dir = temp_repo("fold-primary");
        let code = "fn main() {\n    if true {\n        let x = 1;\n    }\n    let y = 2;\n}\n";
        std::fs::write(dir.join("a.rs"), code).unwrap();
        let mut app = App::load(dir.clone(), Some("a.rs".to_string()));
        app.tabs[0].edit.set_caret(0);
        assert!(app.add_caret_below());
        assert!(app.add_caret_below());
        assert_eq!(app.tabs[0].edit.carets().len(), 3);
        assert_eq!(app.caret_line(), 0, "caret_line reports the primary caret");
        assert!(app.fold_at_caret(true));
        let list = &app.folds["a.rs"];
        let outer = list.iter().find(|f| f.start_line == 0).unwrap();
        let inner = list.iter().find(|f| f.start_line == 1).unwrap();
        assert!(outer.collapsed && !inner.collapsed, "fold follows primary line 0: {list:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

}
