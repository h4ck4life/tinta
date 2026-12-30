//! Workspace search and replace commands.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use regex::{Regex, RegexBuilder};
use serde::{Deserialize, Serialize};

use crate::paths;
use crate::commands::fs::{build_tree, ensure_no_symlink_path, write_atomic};

const SEARCH_MAX_FILE_BYTES: u64 = 512 * 1024;
const DEFAULT_MAX_FILES: usize = 3_000;
const DEFAULT_MAX_HITS: usize = 200;

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchHit {
    pub rel: String,
    pub line: usize,
    pub column: usize,
    pub start: usize,
    pub end: usize,
    pub preview: String,
    pub line_text: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchResult {
    pub hits: Vec<SearchHit>,
    pub files_scanned: usize,
    pub files_total: usize,
    pub files_truncated: bool,
    pub hits_truncated: bool,
    pub cancelled: bool,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Default, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SearchOptions {
    pub match_case: bool,
    pub whole_word: bool,
    pub regex: bool,
    pub include: String,
    pub exclude: String,
    pub max_files: Option<usize>,
    pub max_hits: Option<usize>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplaceResult {
    pub files_changed: usize,
    pub replacements: usize,
    pub rels: Vec<String>,
    pub error: Option<String>,
    pub undo_id: Option<String>,
    pub redo_id: Option<String>,
    /// Files left alone because they changed since the replace.
    pub skipped: usize,
    /// More files matched the filters than the configured limit allows.
    pub files_truncated: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct ReplaceFile {
    rel: String,
    before: String,
    after: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct ReplaceEntry {
    root: String,
    files: Vec<ReplaceFile>,
}

#[derive(Default)]
struct ReplaceJournal {
    seq: u64,
    entries: HashMap<String, ReplaceEntry>,
}

impl ReplaceJournal {
    fn store(&mut self, root: &str, files: Vec<ReplaceFile>) -> Option<String> {
        if files.is_empty() {
            return None;
        }
        self.seq += 1;
        let id = format!("replace-{}-{}", std::process::id(), self.seq);
        if self.entries.len() >= 32 {
            if let Some(oldest) = self.entries.keys().next().cloned() {
                self.entries.remove(&oldest);
            }
        }
        self.entries.insert(id.clone(), ReplaceEntry { root: root.to_string(), files });
        Some(id)
    }

    fn take(&mut self, id: &str) -> Option<ReplaceEntry> {
        self.entries.remove(id)
    }
}

/// Shared state for cancellable workspace searches and undoable Replace All journals.
#[derive(Default)]
pub struct SearchState {
    searches: Mutex<HashMap<u64, Arc<AtomicBool>>>,
    /// Files scanned, files to scan and hits so far for each running search.
    progress: Mutex<HashMap<u64, [usize; 3]>>,
    replaces: Mutex<ReplaceJournal>,
}

impl SearchState {
    fn begin(&self, id: u64) -> Arc<AtomicBool> {
        let flag = Arc::new(AtomicBool::new(false));
        self.searches.lock().unwrap_or_else(|p| p.into_inner()).insert(id, Arc::clone(&flag));
        flag
    }

    fn end(&self, id: u64) {
        self.searches.lock().unwrap_or_else(|p| p.into_inner()).remove(&id);
        self.progress.lock().unwrap_or_else(|p| p.into_inner()).remove(&id);
    }

    fn cancel(&self, id: u64) -> bool {
        if let Some(flag) = self.searches.lock().unwrap_or_else(|p| p.into_inner()).get(&id) {
            flag.store(true, Ordering::SeqCst);
            return true;
        }
        false
    }

    fn store_replace(&self, root: &str, files: Vec<ReplaceFile>) -> Option<String> {
        self.replaces.lock().unwrap_or_else(|p| p.into_inner()).store(root, files)
    }

    fn take_replace(&self, id: &str) -> Option<ReplaceEntry> {
        self.replaces.lock().unwrap_or_else(|p| p.into_inner()).take(id)
    }
}

/// One comma-separated filter. Without a slash it matches any file or folder name on the path;
/// with one it is anchored at the workspace root. Either way a matching folder covers its contents.
fn compile_filter(pattern: &str) -> Option<Regex> {
    let pattern = pattern.trim_start_matches("./").trim_matches('/');
    let mut out = String::from(if pattern.contains('/') { "^" } else { "(?:^|/)" });
    let mut rest = pattern;
    while let Some(ch) = rest.chars().next() {
        if let Some(tail) = rest.strip_prefix("**/") {
            out.push_str("(?:.*/)?");
            rest = tail;
            continue;
        }
        if let Some(tail) = rest.strip_prefix("**") {
            out.push_str(".*");
            rest = tail;
            continue;
        }
        match ch {
            '*' => out.push_str("[^/]*"),
            '?' => out.push_str("[^/]"),
            c => out.push_str(&regex::escape(&c.to_string())),
        }
        rest = &rest[ch.len_utf8()..];
    }
    out.push_str("(?:/|$)");
    Regex::new(&out).ok()
}

struct Filters {
    include: Vec<Regex>,
    exclude: Vec<Regex>,
}

impl Filters {
    fn new(opts: &SearchOptions) -> Self {
        let compile = |raw: &str| split_patterns(raw).iter().filter_map(|p| compile_filter(p)).collect();
        Filters { include: compile(&opts.include), exclude: compile(&opts.exclude) }
    }

    fn matches(&self, rel: &str) -> bool {
        (self.include.is_empty() || self.include.iter().any(|r| r.is_match(rel)))
            && !self.exclude.iter().any(|r| r.is_match(rel))
    }
}

fn split_patterns(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

fn build_regex(query: &str, opts: &SearchOptions) -> Result<Regex, String> {
    let pattern = if opts.regex {
        query.to_string()
    } else {
        regex::escape(query)
    };
    let pattern = if opts.whole_word {
        format!(r"\b(?:{pattern})\b")
    } else {
        pattern
    };
    RegexBuilder::new(&pattern)
        .case_insensitive(!opts.match_case)
        .multi_line(true)
        .build()
        .map_err(|e| format!("Invalid search pattern: {e}"))
}

fn workspace_files(root: &std::path::Path) -> Vec<String> {
    build_tree(root)
        .into_iter()
        .filter(|entry| !entry.is_dir)
        .map(|entry| entry.rel)
        .collect()
}

pub fn search_impl(root: &str, query: &str, opts: SearchOptions) -> SearchResult {
    search_impl_with(root, query, opts, &mut |_| false)
}

pub fn search_impl_with(
    root: &str,
    query: &str,
    opts: SearchOptions,
    should_cancel: &mut dyn FnMut([usize; 3]) -> bool,
) -> SearchResult {
    let root_path = paths::canonicalize(root);
    let files: Vec<String> = workspace_files(&root_path);
    let max_files = opts.max_files.unwrap_or(DEFAULT_MAX_FILES).max(1);
    let max_hits = opts.max_hits.unwrap_or(DEFAULT_MAX_HITS).max(1);
    let filters = Filters::new(&opts);
    let mut files_truncated = false;
    let mut selected = Vec::new();
    for rel in files {
        if !filters.matches(&rel) {
            continue;
        }
        if selected.len() >= max_files {
            files_truncated = true;
            break;
        }
        selected.push(rel);
    }
    let mut result = SearchResult {
        hits: Vec::new(),
        files_scanned: 0,
        files_total: selected.len(),
        files_truncated,
        hits_truncated: false,
        cancelled: false,
        error: None,
    };
    if query.is_empty() {
        return result;
    }
    let re = match build_regex(query, &opts) {
        Ok(re) => re,
        Err(err) => {
            result.error = Some(err);
            return result;
        }
    };
    'files: for rel in selected {
        if should_cancel([result.files_scanned, result.files_total, result.hits.len()]) {
            result.cancelled = true;
            break;
        }
        let Some(abs) = paths::canonicalize_existing(root_path.join(&rel)) else { continue };
        if !abs.starts_with(&root_path) {
            continue;
        }
        let Ok(meta) = std::fs::metadata(&abs) else { continue };
        if !meta.is_file() || meta.len() > SEARCH_MAX_FILE_BYTES {
            continue;
        }
        let Ok(bytes) = std::fs::read(&abs) else { continue };
        if bytes.contains(&0) {
            continue;
        }
        let Ok(text) = String::from_utf8(bytes) else { continue };
        result.files_scanned += 1;
        for (line_idx, line) in text.split('\n').enumerate() {
            if line_idx % 128 == 0 && should_cancel([result.files_scanned, result.files_total, result.hits.len()]) {
                result.cancelled = true;
                break 'files;
            }
            let line_text = line.strip_suffix('\r').unwrap_or(line);
            for m in re.find_iter(line_text) {
                if m.start() == m.end() {
                    continue;
                }
                let column = crate::offsets::to_utf16(line_text, m.start()) + 1;
                let mut preview = line_text.trim().to_string();
                let max_len = 240usize;
                if preview.chars().count() > max_len {
                    // Keep the match in view with a simple leading trim when possible.
                    let skip = line_text[..m.start()].chars().count().saturating_sub(80);
                    preview = line_text.chars().skip(skip).take(max_len).collect();
                }
                result.hits.push(SearchHit {
                    rel: rel.clone(),
                    line: line_idx + 1,
                    column,
                    start: column - 1,
                    end: column - 1 + m.as_str().encode_utf16().count(),
                    preview,
                    line_text: line_text.to_string(),
                });
                if result.hits.len() >= max_hits {
                    result.hits_truncated = true;
                    break 'files;
                }
            }
        }
    }
    result
}


/// Runs workspace search off the main thread. Pass the same `id` to `search_cancel` to stop it.
#[tauri::command]
pub async fn workspace_search(
    app: tauri::AppHandle,
    state: tauri::State<'_, SearchState>,
    id: Option<u64>,
    root: String,
    query: String,
    options: Option<SearchOptions>,
) -> Result<SearchResult, String> {
    let id = id.unwrap_or(0);
    let cancel = state.begin(id);
    let root_c = root.clone();
    let query_c = query.clone();
    let opts = options.unwrap_or_default();
    let result = tauri::async_runtime::spawn_blocking(move || {
        let state = tauri::Manager::state::<SearchState>(&app);
        search_impl_with(&root_c, &query_c, opts, &mut |progress| {
            state.progress.lock().unwrap_or_else(|p| p.into_inner()).insert(id, progress);
            cancel.load(Ordering::SeqCst)
        })
    })
    .await;
    state.end(id);
    Ok(result.unwrap_or_else(|err| SearchResult {
        hits: Vec::new(),
        files_scanned: 0,
        files_total: 0,
        files_truncated: false,
        hits_truncated: false,
        cancelled: true,
        error: Some(format!("Search worker failed: {err}")),
    }))
}

/// `[files scanned, files to scan, hits]` for a running search.
#[tauri::command]
pub fn search_progress(state: tauri::State<'_, SearchState>, id: u64) -> Option<[usize; 3]> {
    state.progress.lock().unwrap_or_else(|p| p.into_inner()).get(&id).copied()
}

/// Requests cancellation of an in-flight workspace search by id.
#[tauri::command]
pub fn search_cancel(state: tauri::State<'_, SearchState>, id: u64) -> bool {
    state.cancel(id)
}

fn replace_impl_tracked(
    root: &str,
    query: &str,
    replacement: &str,
    opts: SearchOptions,
) -> (ReplaceResult, Vec<ReplaceFile>) {
    let root_path = paths::canonicalize(root);
    let files = workspace_files(&root_path);
    let filters = Filters::new(&opts);
    let max_files = opts.max_files.unwrap_or(DEFAULT_MAX_FILES).max(1);
    let mut out = ReplaceResult {
        files_changed: 0,
        replacements: 0,
        rels: Vec::new(),
        error: None,
        undo_id: None,
        redo_id: None,
        skipped: 0,
        files_truncated: false,
    };
    let mut journal = Vec::new();
    if query.is_empty() {
        return (out, journal);
    }
    let re = match build_regex(query, &opts) {
        Ok(re) => re,
        Err(err) => {
            out.error = Some(err);
            return (out, journal);
        }
    };
    let replacement = if opts.regex {
        replacement.to_string()
    } else {
        // In literal mode `$` in the replacement should stay literal.
        replacement.replace('$', "$$")
    };
    let mut scanned = 0;
    for rel in files {
        if !filters.matches(&rel) {
            continue;
        }
        if scanned >= max_files {
            out.files_truncated = true;
            break;
        }
        scanned += 1;
        let Some(abs) = paths::canonicalize_existing(root_path.join(&rel)) else { continue };
        if !abs.starts_with(&root_path) {
            continue;
        }
        if ensure_no_symlink_path(&root_path, &rel).is_err() {
            continue;
        }
        let Ok(meta) = std::fs::metadata(&abs) else { continue };
        if !meta.is_file() || meta.len() > SEARCH_MAX_FILE_BYTES {
            continue;
        }
        let Ok(bytes) = std::fs::read(&abs) else { continue };
        if bytes.contains(&0) {
            continue;
        }
        let Ok(text) = String::from_utf8(bytes) else { continue };
        let count = re.find_iter(&text).filter(|m| m.start() != m.end()).count();
        if count == 0 {
            continue;
        }
        let next = re.replace_all(&text, replacement.as_str()).into_owned();
        if next != text && write_atomic(&abs, next.as_bytes()).is_ok() {
            out.files_changed += 1;
            out.replacements += count;
            out.rels.push(rel.clone());
            journal.push(ReplaceFile { rel, before: text, after: next });
        }
    }
    (out, journal)
}

pub fn replace_impl(root: &str, query: &str, replacement: &str, opts: SearchOptions) -> ReplaceResult {
    replace_impl_tracked(root, query, replacement, opts).0
}

#[tauri::command(async)]
pub fn workspace_replace(
    state: tauri::State<'_, SearchState>,
    root: String,
    query: String,
    replacement: String,
    options: Option<SearchOptions>,
) -> ReplaceResult {
    let root_canon = paths::canonicalize(&root).to_string_lossy().into_owned();
    let (mut result, journal) = replace_impl_tracked(&root, &query, &replacement, options.unwrap_or_default());
    if !journal.is_empty() {
        let undo_id = state.store_replace(&root_canon, journal);
        result.undo_id = undo_id;
        persist_undo(&state, &root_canon, result.undo_id.as_deref());
    }
    result
}

/// Writes `before` back to each file that still holds `after`; files edited since are skipped.
fn apply_replace_entry(entry: &ReplaceEntry) -> (ReplaceResult, Vec<ReplaceFile>) {
    let root_path = paths::canonicalize(&entry.root);
    let mut out = ReplaceResult {
        files_changed: 0,
        replacements: 0,
        rels: Vec::new(),
        error: None,
        undo_id: None,
        redo_id: None,
        skipped: 0,
        files_truncated: false,
    };
    let mut swapped = Vec::new();
    for file in &entry.files {
        let abs = root_path.join(&file.rel);
        let unchanged = ensure_no_symlink_path(&root_path, &file.rel).is_ok()
            && std::fs::read_to_string(&abs).is_ok_and(|text| text == file.after);
        if !unchanged || write_atomic(&abs, file.before.as_bytes()).is_err() {
            out.skipped += 1;
            continue;
        }
        out.files_changed += 1;
        out.replacements += 1;
        out.rels.push(file.rel.clone());
        swapped.push(ReplaceFile { rel: file.rel.clone(), before: file.after.clone(), after: file.before.clone() });
    }
    (out, swapped)
}

fn swap_impl(state: &SearchState, id: &str, action: &str) -> (ReplaceResult, Option<String>) {
    let Some(entry) = state.take_replace(id) else {
        return (
            ReplaceResult {
                files_changed: 0,
                replacements: 0,
                rels: Vec::new(),
                error: Some(format!("Replace {action} history is no longer available")),
                undo_id: None,
                redo_id: None,
                skipped: 0,
                files_truncated: false,
            },
            None,
        );
    };
    let (result, swapped) = apply_replace_entry(&entry);
    let next = state.store_replace(&entry.root, swapped);
    (result, next)
}

fn undo_impl(state: &SearchState, undo_id: String) -> ReplaceResult {
    let (mut result, next) = swap_impl(state, &undo_id, "undo");
    result.redo_id = next;
    result
}

fn redo_impl(state: &SearchState, redo_id: String) -> ReplaceResult {
    let (mut result, next) = swap_impl(state, &redo_id, "redo");
    result.undo_id = next;
    result
}

/// The latest undoable replace is also kept on disk, so it survives a restart.
fn journal_path(root: &str) -> Option<PathBuf> {
    let state = crate::settings::default_path()?;
    Some(crate::settings::session_path(&state, "replace", root).with_extension("replace.json"))
}

fn persist_undo(state: &SearchState, root: &str, undo_id: Option<&str>) {
    let Some(path) = journal_path(root) else { return };
    let entry = undo_id.and_then(|id| {
        state.replaces.lock().unwrap_or_else(|p| p.into_inner()).entries.get(id).cloned()
    });
    match entry.and_then(|e| serde_json::to_vec(&e).ok()) {
        Some(json) => {
            if let Some(parent) = path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let _ = write_atomic(&path, &json);
        }
        None => {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Reloads the replace that can still be undone after a restart. Returns its undo token.
#[tauri::command(async)]
pub fn workspace_replace_restore(state: tauri::State<'_, SearchState>, root: String) -> Option<String> {
    let root = paths::canonicalize(&root).to_string_lossy().into_owned();
    let entry: ReplaceEntry = serde_json::from_slice(&std::fs::read(journal_path(&root)?).ok()?).ok()?;
    if entry.root != root || entry.files.iter().any(|f| crate::commands::fs::workspace_path(&root, &f.rel).is_err()) {
        return None;
    }
    state.store_replace(&root, entry.files)
}

/// Restores the original file contents from a previous Replace All. Returns a redo token.
#[tauri::command(async)]
pub fn workspace_replace_undo(state: tauri::State<'_, SearchState>, root: String, undo_id: String) -> ReplaceResult {
    let result = undo_impl(&state, undo_id);
    persist_undo(&state, &paths::canonicalize(&root).to_string_lossy(), None);
    result
}

/// Reapplies a Replace All that was undone. Returns a fresh undo token.
#[tauri::command(async)]
pub fn workspace_replace_redo(state: tauri::State<'_, SearchState>, root: String, redo_id: String) -> ReplaceResult {
    let result = redo_impl(&state, redo_id);
    persist_undo(&state, &paths::canonicalize(&root).to_string_lossy(), result.undo_id.as_deref());
    result
}

/// Expands the replacement for the single match starting at UTF-16 offset `start` of `line`.
#[tauri::command(async)]
pub fn search_expand_replacement(
    line: String,
    start: usize,
    query: String,
    replacement: String,
    options: SearchOptions,
) -> Result<String, String> {
    if !options.regex {
        return Ok(replacement);
    }
    let re = build_regex(&query, &options)?;
    let at = crate::offsets::to_byte(&line, start);
    let caps = re
        .captures_iter(&line)
        .find(|c| c.get(0).is_some_and(|m| m.start() == at))
        .ok_or("The match changed; search again")?;
    let mut out = String::new();
    caps.expand(&replacement, &mut out);
    Ok(out)
}

/// Lists workspace files for quick open.
#[tauri::command(async)]
pub fn list_files(root: String) -> Result<Vec<String>, String> {
    let root_path = PathBuf::from(&root);
    if !root_path.is_dir() {
        return Err(format!("Workspace not found: {root}"));
    }
    Ok(workspace_files(&root_path))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::UNIX_EPOCH;

    fn temp_root(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "tinta-search-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn search_finds_matches_honours_filters_and_caps() {
        let root = temp_root("filters");
        std::fs::write(root.join("main.rs"), "fn main() {\n    let need = 1;\n}\n").unwrap();
        std::fs::write(root.join("other.txt"), "need\nneed\n").unwrap();
        std::fs::create_dir_all(root.join("skip")).unwrap();
        std::fs::write(root.join("skip/ignored.rs"), "need\n").unwrap();
        let res = search_impl(
            &root.to_string_lossy(),
            "need",
            SearchOptions { include: "*.rs".into(), exclude: "skip/*".into(), ..Default::default() },
        );
        assert_eq!(res.hits.len(), 1);
        assert_eq!(res.hits[0].rel, "main.rs");
        assert_eq!(res.hits[0].line, 2);
        assert_eq!(res.hits[0].column, 9);
        let capped = search_impl(
            &root.to_string_lossy(),
            "need",
            SearchOptions { max_hits: Some(1), ..Default::default() },
        );
        assert_eq!(capped.hits.len(), 1);
        assert!(capped.hits_truncated);
        let bad = search_impl(&root.to_string_lossy(), "(", SearchOptions { regex: true, ..Default::default() });
        assert!(bad.error.is_some());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn search_state_tracks_and_clears_cancel_flags() {
        let state = SearchState::default();
        let flag = state.begin(7);
        assert!(!flag.load(Ordering::SeqCst));
        assert!(state.cancel(7));
        assert!(flag.load(Ordering::SeqCst));
        state.end(7);
        assert!(!state.cancel(7), "finished searches are removed from the registry");
    }

    #[test]
    fn search_cancellation_stops_mid_scan_and_reports_partial_hits() {
        let root = temp_root("cancel");
        for i in 0..6 {
            std::fs::write(root.join(format!("f{i}.txt")), "needle\n").unwrap();
        }
        let mut seen = 0;
        let res = search_impl_with(&root.to_string_lossy(), "needle", SearchOptions::default(), &mut |_| {
            seen += 1;
            seen > 3
        });
        assert!(res.cancelled);
        assert!(res.hits.len() < 6, "search should stop before scanning every file");
    }

    #[test]
    fn replace_undo_and_redo_restore_exact_contents() {
        let root = temp_root("undo");
        let a = root.join("a.txt");
        let b = root.join("b.txt");
        std::fs::write(&a, "alpha one\nalpha two\n").unwrap();
        std::fs::write(&b, "keep\nalpha\n").unwrap();
        let state = SearchState::default();
        let root_s = root.to_string_lossy().into_owned();
        let (mut result, journal) = replace_impl_tracked(&root_s, "alpha", "beta", SearchOptions::default());
        result.undo_id = state.store_replace(&root_s, journal);
        assert_eq!(result.files_changed, 2);
        assert_eq!(result.replacements, 3);
        assert_eq!(std::fs::read_to_string(&a).unwrap(), "beta one\nbeta two\n");
        let undo_id = result.undo_id.unwrap();
        let undo = undo_impl(&state, undo_id);
        assert_eq!(undo.files_changed, 2);
        assert_eq!(std::fs::read_to_string(&a).unwrap(), "alpha one\nalpha two\n");
        assert_eq!(std::fs::read_to_string(&b).unwrap(), "keep\nalpha\n");
        let redo_id = undo.redo_id.unwrap();
        let redo = redo_impl(&state, redo_id);
        assert_eq!(redo.files_changed, 2);
        assert_eq!(std::fs::read_to_string(&a).unwrap(), "beta one\nbeta two\n");
        assert!(redo.undo_id.is_some());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn undo_skips_files_edited_since_the_replace() {
        let root = temp_root("undo-skip");
        std::fs::write(root.join("a.txt"), "alpha\n").unwrap();
        std::fs::write(root.join("b.txt"), "alpha\n").unwrap();
        let root_s = root.to_string_lossy().into_owned();
        let state = SearchState::default();
        let (_, journal) = replace_impl_tracked(&root_s, "alpha", "beta", SearchOptions::default());
        let id = state.store_replace(&root_s, journal).unwrap();
        std::fs::write(root.join("a.txt"), "beta and later work\n").unwrap();
        let undo = undo_impl(&state, id);
        assert_eq!((undo.files_changed, undo.skipped), (1, 1));
        assert_eq!(std::fs::read_to_string(root.join("a.txt")).unwrap(), "beta and later work\n");
        assert_eq!(std::fs::read_to_string(root.join("b.txt")).unwrap(), "alpha\n");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn filters_behave_like_globs() {
        let ok = |include: &str, exclude: &str, rel: &str| {
            Filters::new(&SearchOptions { include: include.into(), exclude: exclude.into(), ..Default::default() }).matches(rel)
        };
        assert!(ok("src/**/*.rs", "", "src/main.rs") && ok("src/**/*.rs", "", "src/a/b.rs"));
        assert!(ok("src/", "", "src/a/b.rs") && ok("src", "", "src/a.rs") && !ok("src/", "", "lib/a.rs"));
        assert!(ok("*.js", "", "a/b.js") && !ok("*.js", "", "a/b.json"));
        assert!(!ok("", "node_modules", "web/node_modules/x.js") && ok("", "*.js", "a.json"));
    }

    #[test]
    fn replace_updates_files_atomically_and_counts() {
        let root = temp_root("replace");
        let file = root.join("note.md");
        std::fs::write(&file, "alpha beta alpha\n").unwrap();
        let out = replace_impl(&root.to_string_lossy(), "alpha", "gamma", SearchOptions::default());
        assert_eq!(out.files_changed, 1);
        assert_eq!(out.replacements, 2);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "gamma beta gamma\n");
        let literal = replace_impl(
            &root.to_string_lossy(),
            "gamma",
            "$1",
            SearchOptions::default(),
        );
        assert_eq!(literal.replacements, 2);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "$1 beta $1\n");
        let _ = std::fs::remove_dir_all(&root);
    }
}
