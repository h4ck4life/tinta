//! Language server bridge between the Tauri frontend and the existing std-only LSP manager.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use tauri::State;

use crate::lsp::{self, LspManager};
use crate::offsets::to_byte;

#[derive(Default)]
pub struct LspState {
    /// One per window and workspace. Windows hold different unsaved text, and a shared server
    /// would answer one window with the other's.
    managers: Mutex<HashMap<(String, String), Arc<Mutex<LspManager>>>>,
    /// Told whenever a server has sent something, so windows need not poll quickly.
    pub waker: std::sync::OnceLock<lsp::Waker>,
}

fn with_manager<T>(state: &State<'_, LspState>, window: &tauri::Window, root: &str, f: impl FnOnce(&mut LspManager) -> T) -> T {
    let folder = crate::paths::canonicalize(root).to_string_lossy().into_owned();
    let key = (window.label().to_string(), folder.clone());
    let mut guard = state.managers.lock().unwrap_or_else(|p| p.into_inner());
    let manager = guard.entry(key).or_insert_with(|| {
        let mut m = LspManager::new(std::path::PathBuf::from(&folder));
        if let Some(waker) = state.waker.get() {
            m.set_waker(waker.clone());
        }
        for lang in ["rust", "cpp", "python", "typescript", "go", "java", "kotlin"] {
            let env_key = match lang {
                "rust" => "TINTA_LSP_RUST",
                "cpp" => "TINTA_LSP_CLANGD",
                "python" => "TINTA_LSP_PYTHON",
                "typescript" => "TINTA_LSP_TYPESCRIPT",
                "go" => "TINTA_LSP_GO",
                "java" => "TINTA_LSP_JAVA",
                "kotlin" => "TINTA_LSP_KOTLIN",
                _ => continue,
            };
            if let Ok(value) = std::env::var(env_key) {
                let mut parts = value.split_whitespace();
                if let Some(program) = parts.next() {
                    m.set_server_override(lang, program.to_string(), parts.map(|s| s.to_string()).collect());
                }
            }
        }
        Arc::new(Mutex::new(m))
    });
    // Let go of the list first, so a stuck server holds up only its own window.
    let manager = Arc::clone(manager);
    drop(guard);
    f(&mut manager.lock().unwrap_or_else(|p| p.into_inner()))
}

impl LspState {
    /// Stops a window's servers: those of one workspace, or all of them.
    pub fn stop(&self, label: &str, root: Option<&str>) {
        let root = root.map(|root| crate::paths::canonicalize(root).to_string_lossy().into_owned());
        let mut stopped = Vec::new();
        self.managers.lock().unwrap_or_else(|p| p.into_inner()).retain(|(window, folder), manager| {
            let stop = window == label && root.as_ref().is_none_or(|root| root == folder);
            if stop {
                stopped.push(Arc::clone(manager));
            }
            !stop
        });
        for manager in stopped {
            manager.lock().unwrap_or_else(|p| p.into_inner()).shutdown();
        }
    }
}

fn pos(p: &lsp::Position) -> Value {
    json!({ "line": p.line, "character": p.character })
}

fn range(r: &lsp::Range) -> Value {
    json!({ "start": pos(&r.start), "end": pos(&r.end) })
}

fn diagnostic(d: &lsp::Diagnostic) -> Value {
    json!({
        "range": range(&d.range),
        "severity": d.severity.label(),
        "message": d.message,
        "source": d.source,
        "code": d.code,
    })
}

fn completion(e: &lsp::CompletionEntry) -> Value {
    json!({
        "label": e.label,
        "detail": e.detail,
        "kindLabel": e.kind_label,
        "insertText": e.insert_text,
        "isSnippet": e.is_snippet,
        "filterText": e.filter_text,
        "sortText": e.sort_text,
        "editRange": e.edit_range.as_ref().map(range),
        "documentation": e.documentation,
        "deprecated": e.deprecated,
        "preselect": e.preselect,
    })
}

fn text_edit(e: &lsp::TextEdit) -> Value {
    json!({ "range": range(&e.range), "newText": e.new_text })
}

fn file_edits(e: &lsp::FileEdits) -> Value {
    json!({ "rel": e.rel, "edits": e.edits.iter().map(text_edit).collect::<Vec<_>>() })
}

fn code_action(a: &lsp::CodeAction) -> Value {
    json!({
        "title": a.title,
        "kind": a.kind,
        "preferred": a.preferred,
        "edits": a.edits.iter().map(file_edits).collect::<Vec<_>>(),
    })
}

fn hover(h: &lsp::Hover) -> Value {
    json!({ "markdown": h.markdown, "range": h.range.as_ref().map(range) })
}

fn location(l: &lsp::Location) -> Value {
    json!({ "rel": l.rel, "range": range(&l.range) })
}

fn event(value: &lsp::Event) -> Value {
    match value {
        lsp::Event::Initialized { language } => json!({ "kind": "initialized", "language": language }),
        lsp::Event::Diagnostics { language, rel, version, diagnostics } => json!({
            "kind": "diagnostics", "language": language, "rel": rel, "version": version,
            "diagnostics": diagnostics.iter().map(diagnostic).collect::<Vec<_>>(),
        }),
        lsp::Event::CompletionResolved { token, entry } => json!({
            "kind": "completionResolved", "token": token, "entry": entry.as_ref().map(completion),
        }),
        lsp::Event::Completion { token, language, rel, entries, incomplete, resolvable } => json!({
            "incomplete": incomplete, "resolvable": resolvable,
            "kind": "completion", "token": token, "language": language, "rel": rel,
            "entries": entries.iter().map(completion).collect::<Vec<_>>(),
        }),
        lsp::Event::CompletionFailed { token, language, rel, message } => json!({
            "kind": "completionFailed", "token": token, "language": language, "rel": rel, "message": message,
        }),
        lsp::Event::CodeActions { token, language, rel, actions } => json!({
            "kind": "codeActions", "token": token, "language": language, "rel": rel,
            "actions": actions.iter().map(code_action).collect::<Vec<_>>(),
        }),
        lsp::Event::CodeActionsFailed { token, language, rel, message } => json!({
            "kind": "codeActionsFailed", "token": token, "language": language, "rel": rel, "message": message,
        }),
        lsp::Event::Hover { token, language, rel, result } => json!({
            "kind": "hover", "token": token, "language": language, "rel": rel,
            "result": result.as_ref().map(|h| h.as_ref().map(hover)).map_err(|e| e.clone()),
        }),
        lsp::Event::PrepareRename { token, language, rel, result } => json!({
            "kind": "prepareRename", "token": token, "language": language, "rel": rel,
            "result": result.as_ref().map(|r| r.as_ref().map(|t| json!({
                "range": range(&t.range), "placeholder": t.placeholder, "defaultBehavior": t.default_behavior,
            }))).map_err(|e| e.clone()),
        }),
        lsp::Event::Rename { token, language, rel, result } => json!({
            "kind": "rename", "token": token, "language": language, "rel": rel,
            "result": result.as_ref().map(|edits| edits.iter().map(file_edits).collect::<Vec<_>>()).map_err(|e| e.clone()),
        }),
        lsp::Event::Formatting { token, language, rel, result } => json!({
            "kind": "formatting", "token": token, "language": language, "rel": rel,
            "result": result.as_ref().map(|edits| edits.iter().map(text_edit).collect::<Vec<_>>()).map_err(|e| e.clone()),
        }),
        lsp::Event::Definition { token, language, rel, result } => json!({
            "kind": "definition", "token": token, "language": language, "rel": rel,
            "result": result.as_ref().map(|locs| locs.iter().map(location).collect::<Vec<_>>()).map_err(|e| e.clone()),
        }),
        lsp::Event::References { token, language, rel, result } => json!({
            "kind": "references", "token": token, "language": language, "rel": rel,
            "result": result.as_ref().map(|locs| locs.iter().map(location).collect::<Vec<_>>()).map_err(|e| e.clone()),
        }),
        lsp::Event::DocumentSymbols { token, language, rel, result } => json!({
            "kind": "documentSymbols", "token": token, "language": language, "rel": rel,
            "result": result.as_ref().map(|syms| syms.iter().map(|s| json!({
                "name": s.name, "kind": s.kind, "line": s.line, "character": s.character,
            })).collect::<Vec<_>>()).map_err(|e| e.clone()),
        }),
        lsp::Event::WorkspaceSymbols { token, language, result } => json!({
            "kind": "workspaceSymbols", "token": token, "language": language,
            "result": result.as_ref().map(|syms| syms.iter().map(|s| json!({
                "rel": s.rel, "name": s.name, "kind": s.kind, "line": s.line, "character": s.character,
            })).collect::<Vec<_>>()).map_err(|e| e.clone()),
        }),
        lsp::Event::ServerUnavailable { language, command, message } => json!({
            "kind": "serverUnavailable", "language": language, "command": command, "message": message,
        }),
        lsp::Event::ServerError { language, message } => json!({
            "kind": "serverError", "language": language, "message": message,
        }),
    }
}

#[tauri::command(async)]
pub fn lsp_open(state: State<'_, LspState>, window: tauri::Window, root: String, rel: String, text: String) -> bool {
    with_manager(&state, &window, &root, |m| m.open_document(&rel, &text))
}

#[tauri::command(async)]
pub fn lsp_change(state: State<'_, LspState>, window: tauri::Window, root: String, rel: String, text: String) -> bool {
    with_manager(&state, &window, &root, |m| m.change_document(&rel, &text))
}

#[tauri::command(async)]
pub fn lsp_save(state: State<'_, LspState>, window: tauri::Window, root: String, rel: String, text: Option<String>) -> bool {
    with_manager(&state, &window, &root, |m| m.save_document(&rel, text.as_deref()))
}

#[tauri::command(async)]
pub fn lsp_close(state: State<'_, LspState>, window: tauri::Window, root: String, rel: String) {
    with_manager(&state, &window, &root, |m| m.close_document(&rel))
}

#[tauri::command(async)]
pub fn lsp_completion(
    state: State<'_, LspState>,
    window: tauri::Window,
    root: String,
    rel: String,
    text: String,
    byte: usize,
    token: u64,
) -> bool {
    let byte = to_byte(&text, byte);
    with_manager(&state, &window, &root, |m| m.request_completion(&rel, &text, byte, token))
}

#[tauri::command(async)]
pub fn lsp_completion_resolve(
    state: State<'_, LspState>,
    window: tauri::Window,
    root: String,
    rel: String,
    list: u64,
    index: usize,
    token: u64,
) -> bool {
    with_manager(&state, &window, &root, |m| m.request_completion_resolve(&rel, list, index, token))
}

#[tauri::command(async)]
pub fn lsp_hover(
    state: State<'_, LspState>,
    window: tauri::Window,
    root: String,
    rel: String,
    text: String,
    byte: usize,
    token: u64,
) -> bool {
    let byte = to_byte(&text, byte);
    with_manager(&state, &window, &root, |m| m.request_hover(&rel, &text, byte, token))
}

#[tauri::command(async)]
pub fn lsp_definition(
    state: State<'_, LspState>,
    window: tauri::Window,
    root: String,
    rel: String,
    text: String,
    byte: usize,
    kind: Option<String>,
    token: u64,
) -> bool {
    let byte = to_byte(&text, byte);
    with_manager(&state, &window, &root, |m| match kind.as_deref() {
        Some("type") => m.request_type_definition(&rel, &text, byte, token),
        Some("implementation") => m.request_implementation(&rel, &text, byte, token),
        Some("declaration") => m.request_declaration(&rel, &text, byte, token),
        _ => m.request_definition(&rel, &text, byte, token),
    })
}

#[tauri::command(async)]
pub fn lsp_references(
    state: State<'_, LspState>,
    window: tauri::Window,
    root: String,
    rel: String,
    text: String,
    byte: usize,
    token: u64,
) -> bool {
    let byte = to_byte(&text, byte);
    with_manager(&state, &window, &root, |m| m.request_references(&rel, &text, byte, token))
}

#[tauri::command(async)]
pub fn lsp_document_symbols(
    state: State<'_, LspState>,
    window: tauri::Window,
    root: String,
    rel: String,
    text: String,
    token: u64,
) -> bool {
    with_manager(&state, &window, &root, |m| m.request_document_symbols(&rel, &text, token))
}

#[tauri::command(async)]
pub fn lsp_workspace_symbols(
    state: State<'_, LspState>,
    window: tauri::Window,
    root: String,
    query: String,
    token: u64,
) -> bool {
    with_manager(&state, &window, &root, |m| m.request_workspace_symbols(&query, token).is_some())
}

#[tauri::command(async)]
pub fn lsp_rename_support(state: State<'_, LspState>, window: tauri::Window, root: String, rel: String) -> (bool, bool) {
    with_manager(&state, &window, &root, |m| m.rename_support(&rel))
}

#[tauri::command(async)]
pub fn lsp_prepare_rename(
    state: State<'_, LspState>,
    window: tauri::Window,
    root: String,
    rel: String,
    text: String,
    byte: usize,
    token: u64,
) -> bool {
    let byte = to_byte(&text, byte);
    with_manager(&state, &window, &root, |m| m.request_prepare_rename(&rel, &text, byte, token))
}

#[tauri::command(async)]
pub fn lsp_rename(
    state: State<'_, LspState>,
    window: tauri::Window,
    root: String,
    rel: String,
    text: String,
    byte: usize,
    new_name: String,
    token: u64,
) -> bool {
    let byte = to_byte(&text, byte);
    with_manager(&state, &window, &root, |m| m.request_rename(&rel, &text, byte, &new_name, token))
}

#[tauri::command(async)]
pub fn lsp_formatting(
    state: State<'_, LspState>,
    window: tauri::Window,
    root: String,
    rel: String,
    text: String,
    tab_size: u32,
    insert_spaces: bool,
    token: u64,
) -> bool {
    let opts = lsp::FormattingOptions { tab_size, insert_spaces };
    let _ = text;
    with_manager(&state, &window, &root, |m| m.request_formatting(&rel, opts, token))
}

#[tauri::command(async)]
pub fn lsp_code_actions(
    state: State<'_, LspState>,
    window: tauri::Window,
    root: String,
    rel: String,
    text: String,
    start: usize,
    end: usize,
    diagnostics: Vec<DiagnosticInput>,
    source_only: Option<bool>,
    token: u64,
) -> bool {
    let byte_range = (to_byte(&text, start.min(end)), to_byte(&text, start.max(end)));
    let diagnostics: Vec<lsp::Diagnostic> = diagnostics.into_iter().map(DiagnosticInput::into_lsp).collect();
    with_manager(&state, &window, &root, |m| {
        if source_only.unwrap_or(false) {
            m.request_source_actions(&rel, &text, token, &["source"])
        } else {
            m.request_code_actions(&rel, &text, byte_range, &diagnostics, token)
        }
    })
}

#[tauri::command(async)]
pub fn lsp_organize_imports(state: State<'_, LspState>, window: tauri::Window, root: String, rel: String, text: String, token: u64) -> bool {
    with_manager(&state, &window, &root, |m| m.request_organize_imports(&rel, &text, token))
}

#[derive(serde::Deserialize)]
pub struct PositionInput {
    line: u32,
    character: u32,
}

#[derive(serde::Deserialize)]
pub struct RangeInput {
    start: PositionInput,
    end: PositionInput,
}

/// A diagnostic previously sent to the frontend, returned so servers can match fixes to it.
#[derive(serde::Deserialize)]
pub struct DiagnosticInput {
    range: RangeInput,
    severity: String,
    message: String,
    #[serde(default)]
    source: String,
    code: Option<String>,
}

impl DiagnosticInput {
    fn into_lsp(self) -> lsp::Diagnostic {
        let at = |p: &PositionInput| lsp::Position { line: p.line, character: p.character };
        lsp::Diagnostic {
            range: lsp::Range { start: at(&self.range.start), end: at(&self.range.end) },
            severity: match self.severity.as_str() {
                "error" => lsp::Severity::Error,
                "warning" => lsp::Severity::Warning,
                "hint" => lsp::Severity::Hint,
                _ => lsp::Severity::Information,
            },
            message: self.message,
            source: self.source,
            code: self.code,
        }
    }
}

#[tauri::command(async)]
pub fn lsp_restart(state: State<'_, LspState>, window: tauri::Window, root: String, language: String) {
    with_manager(&state, &window, &root, |m| m.restart(&language))
}

#[tauri::command(async)]
pub fn lsp_poll(state: State<'_, LspState>, window: tauri::Window, root: String) -> Vec<Value> {
    with_manager(&state, &window, &root, |m| m.poll().iter().map(event).collect())
}

#[tauri::command(async)]
pub fn lsp_shutdown(state: State<'_, LspState>, window: tauri::Window, root: Option<String>) {
    state.stop(window.label(), root.as_deref());
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::lsp::{
        Diagnostic, FileEdits, Hover, Position, Range, RenameTarget, TextEdit,
    };

    fn range(sl: u32, sc: u32, el: u32, ec: u32) -> Range {
        Range { start: Position { line: sl, character: sc }, end: Position { line: el, character: ec } }
    }

    #[test]
    fn event_payloads_match_frontend_contract() {
        let diag = lsp::Event::Diagnostics {
            language: "rust".into(),
            rel: "src/main.rs".into(),
            version: Some(1),
            diagnostics: vec![Diagnostic {
                range: range(0, 0, 0, 4),
                severity: lsp::Severity::Error,
                message: "bad".into(),
                source: "rustc".into(),
                code: Some("E1".into()),
            }],
        };
        let v = event(&diag);
        assert_eq!(v["kind"], "diagnostics");
        assert_eq!(v["diagnostics"][0]["severity"], "error");
        assert_eq!(v["diagnostics"][0]["range"]["start"]["line"], 0);

        let hover = lsp::Event::Hover {
            token: 3,
            language: "rust".into(),
            rel: "src/main.rs".into(),
            result: Ok(Some(Hover { markdown: "**hover**".into(), range: None })),
        };
        let v = event(&hover);
        assert_eq!(v["kind"], "hover");
        assert_eq!(v["result"]["Ok"]["markdown"], "**hover**");

        let prepare = lsp::Event::PrepareRename {
            token: 4,
            language: "rust".into(),
            rel: "src/main.rs".into(),
            result: Ok(Some(RenameTarget {
                range: range(0, 3, 0, 7),
                placeholder: "main".into(),
                default_behavior: false,
            })),
        };
        let v = event(&prepare);
        assert_eq!(v["result"]["Ok"]["placeholder"], "main");

        let rename = lsp::Event::Rename {
            token: 5,
            language: "rust".into(),
            rel: "src/main.rs".into(),
            result: Ok(vec![FileEdits {
                rel: "src/main.rs".into(),
                edits: vec![TextEdit { range: range(0, 3, 0, 7), new_text: "entry".into() }],
            }]),
        };
        let v = event(&rename);
        assert_eq!(v["result"]["Ok"][0]["edits"][0]["newText"], "entry");

        let formatting = lsp::Event::Formatting {
            token: 6,
            language: "rust".into(),
            rel: "src/main.rs".into(),
            result: Ok(vec![TextEdit { range: range(0, 0, 0, 1), new_text: "x".into() }]),
        };
        let v = event(&formatting);
        assert_eq!(v["result"]["Ok"][0]["newText"], "x");
    }
}
