//! Heuristic editor intelligence, formatting and coverage commands.

use std::path::PathBuf;

use serde::Serialize;
use serde_json::{Value, json};

use crate::coverage::{self, CoverageReport};
use crate::editor_logic;
use crate::offsets::{to_byte, to_utf16};
use crate::format;
use crate::paths;

// ---------------------------------------------------------------------------
// Heuristic intelligence
// ---------------------------------------------------------------------------

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CompletionContext {
    pub start: usize,
    pub end: usize,
    pub prefix: String,
}

#[tauri::command(async)]
pub fn heuristic_context(text: String, anchor: usize, focus: usize) -> CompletionContext {
    let (start, end, prefix) =
        editor_logic::completion_context(&text, to_byte(&text, anchor), to_byte(&text, focus));
    CompletionContext { start: to_utf16(&text, start), end: to_utf16(&text, end), prefix }
}

#[tauri::command(async)]
pub fn heuristic_completions(text: String, rel: String, prefix: String, member: bool) -> Vec<Value> {
    editor_logic::completions_for(&text, &rel, &prefix, member)
        .into_iter()
        .map(|item| {
            // A symbol's detail is what it is.
            let symbol = item.kind == editor_logic::CompletionKind::Symbol;
            json!({
                "label": item.label,
                "detail": if symbol { "" } else { &item.detail },
                "kind": if symbol { &item.detail } else { item.kind.label() },
                "template": item.template,
                "insertText": item.insert_text,
            })
        })
        .collect()
}

#[tauri::command(async)]
pub fn heuristic_symbols(text: String, rel: String) -> Vec<Value> {
    editor_logic::document_symbols(&text, &rel)
        .into_iter()
        .map(|sym| {
            json!({
                "name": sym.name,
                "kind": sym.kind.label(),
                "line": sym.line,
                "offset": to_utf16(&text, sym.byte),
            })
        })
        .collect()
}

#[tauri::command(async)]
pub fn heuristic_signature(text: String, rel: String, caret: usize) -> Option<Value> {
    editor_logic::signature_help_at(&text, &rel, to_byte(&text, caret)).map(|sig| {
        json!({
            "name": sig.name,
            "params": sig.params,
            "returnType": sig.return_type,
            "activeParam": sig.active_param,
        })
    })
}

#[tauri::command(async)]
pub fn heuristic_identifier_at(text: String, caret: usize) -> Option<Value> {
    editor_logic::identifier_at_caret(&text, to_byte(&text, caret)).map(|(start, end, name)| {
        json!({ "start": to_utf16(&text, start), "end": to_utf16(&text, end), "name": name })
    })
}

#[tauri::command(async)]
pub fn heuristic_rename_occurrences(text: String, rel: String, name: String) -> Vec<Value> {
    // Occurrences are ascending, so convert incrementally instead of rescanning from the start.
    let (mut byte, mut units) = (0, 0);
    editor_logic::find_code_occurrences(&text, &rel, &name)
        .into_iter()
        .map(|(start, end)| {
            units += to_utf16(&text[byte..], start - byte);
            byte = start;
            json!({ "start": units, "end": units + to_utf16(&text[start..], end - start) })
        })
        .collect()
}

#[tauri::command(async)]
pub fn markdown_anchors(text: String) -> Vec<Value> {
    editor_logic::markdown_line_anchors(&text)
        .into_iter()
        .enumerate()
        .map(|(i, (line, range, _id))| {
            json!({ "line": line, "start": range.start, "end": range.end, "index": i })
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Formatting
// ---------------------------------------------------------------------------

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FormatOutcome {
    pub text: String,
    pub source: String,
    pub formatter: Option<String>,
}

#[tauri::command(async)]
pub fn format_document(
    root: String,
    rel: String,
    text: String,
    indent_width: Option<usize>,
    use_tabs: Option<bool>,
    allow_external: Option<bool>,
) -> Result<FormatOutcome, String> {
    let width = indent_width.unwrap_or(4).clamp(1, 16);
    let tabs = use_tabs.unwrap_or(false);
    if let Some(result) = format::format_builtin(&rel, &text, width, tabs) {
        let formatted = result?;
        return Ok(FormatOutcome { text: formatted, source: "builtin".into(), formatter: None });
    }
    let root_path = paths::canonicalize(&root);
    // Formatters come from the project, or load plugins its settings name.
    if allow_external.unwrap_or(true) && !crate::trust::is_trusted(&root_path) {
        return Err("This folder is not trusted, so its formatter was not run".into());
    }
    if allow_external.unwrap_or(true) {
        if let Some(plan) = format::external_format_plan(&root_path, &rel) {
            let formatted = format::run_external_formatter(&root_path, &rel, &text, &plan)?;
            return Ok(FormatOutcome {
                text: formatted,
                source: "external".into(),
                formatter: Some(plan.name),
            });
        }
    }
    Err("No formatter available for this file".into())
}

// ---------------------------------------------------------------------------
// Coverage
// ---------------------------------------------------------------------------

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CoverageLine {
    pub line: usize,
    pub hits: u64,
    pub state: String,
    pub branches_hit: Option<u64>,
    pub branches_total: Option<u64>,
    pub detail: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CoverageFile {
    pub rel: String,
    pub summary: CoverageSummaryDto,
    pub lines: Vec<CoverageLine>,
}

#[derive(Clone, Copy, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct CoverageSummaryDto {
    pub lines_total: usize,
    pub lines_hit: usize,
    pub branches_total: usize,
    pub branches_hit: usize,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CoverageData {
    pub path: String,
    pub label: String,
    pub modified_ms: Option<u64>,
    pub bytes: u64,
    pub summary: CoverageSummaryDto,
    pub files: Vec<CoverageFile>,
}

fn summary_dto(report: &CoverageReport) -> CoverageSummaryDto {
    let s = report.summary();
    CoverageSummaryDto {
        lines_total: s.lines_total,
        lines_hit: s.lines_hit,
        branches_total: s.branches_total,
        branches_hit: s.branches_hit,
    }
}

#[tauri::command(async)]
pub fn coverage_auto_detect(root: String) -> Option<String> {
    let root_path = paths::canonicalize(&root);
    coverage::auto_detect_report(&root_path).map(|p| p.to_string_lossy().into_owned())
}

/// When a report was last written, so it is only read again after it changes.
#[tauri::command(async)]
pub fn coverage_modified(path: String) -> Option<u64> {
    crate::commands::fs::mtime_ms(&std::fs::metadata(path).ok()?)
}

#[tauri::command(async)]
pub fn coverage_load(root: String, path: Option<String>) -> Result<CoverageData, String> {
    let root_path = paths::canonicalize(&root);
    let report_path = match path {
        Some(p) if !p.trim().is_empty() => PathBuf::from(p),
        _ => coverage::auto_detect_report(&root_path)
            .ok_or_else(|| "No coverage report found in this workspace".to_string())?,
    };
    let loaded = coverage::load_report(&root_path, &report_path)?;
    let modified_ms = loaded
        .modified
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as u64);
    let summary = summary_dto(&loaded.report);
    let mut files = Vec::new();
    for (rel, file) in &loaded.report.files {
        let mut lines = Vec::new();
        for (line0, cov) in &file.lines {
            lines.push(CoverageLine {
                line: *line0 + 1,
                hits: cov.hits,
                state: cov.state().label().to_string(),
                branches_hit: cov.branch_counts().map(|(h, _)| h),
                branches_total: cov.branch_counts().map(|(_, t)| t),
                detail: cov.detail(*line0),
            });
        }
        files.push(CoverageFile { rel: rel.clone(), summary: summary_dto_file(file), lines });
    }
    Ok(CoverageData {
        path: report_path.to_string_lossy().into_owned(),
        label: coverage::report_label(&root_path, &report_path),
        modified_ms,
        bytes: loaded.bytes,
        summary,
        files,
    })
}

fn summary_dto_file(file: &coverage::FileCoverage) -> CoverageSummaryDto {
    let s = file.summary();
    CoverageSummaryDto {
        lines_total: s.lines_total,
        lines_hit: s.lines_hit,
        branches_total: s.branches_total,
        branches_hit: s.branches_hit,
    }
}

/// Heuristic workspace symbol search across up to 2000 code files under 128 KB each.
#[tauri::command(async)]
pub fn workspace_symbols(root: String, query: String) -> Vec<Value> {
    let root_path = paths::canonicalize(&root);
    let terms: Vec<String> = query.split_whitespace().map(|t| t.to_lowercase()).collect();
    let mut hits = Vec::new();
    let entries = crate::commands::fs::build_tree(&root_path);
    let mut scanned = 0usize;
    for entry in entries {
        if entry.is_dir || scanned >= 2000 || hits.len() >= 300 {
            continue;
        }
        let Some(_lang) = crate::editor_logic::language_for(&entry.rel) else { continue };
        let abs = root_path.join(&entry.rel);
        let Ok(meta) = std::fs::metadata(&abs) else { continue };
        if !meta.is_file() || meta.len() > 128 * 1024 {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&abs) else { continue };
        scanned += 1;
        for sym in crate::editor_logic::document_symbols(&text, &entry.rel) {
            let hay = sym.name.to_lowercase();
            if !terms.is_empty() && !terms.iter().all(|t| hay.contains(t)) {
                continue;
            }
            hits.push(json!({
                "rel": entry.rel,
                "name": sym.name,
                "kind": sym.kind.label(),
                "line": sym.line,
                "col": to_utf16(&text, sym.byte)
                    - to_utf16(&text, text[..sym.byte.min(text.len())].rfind('\n').map_or(0, |i| i + 1)),
            }));
            if hits.len() >= 300 {
                break;
            }
        }
    }
    hits
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn heuristic_commands_expose_symbols_and_completions() {
        let text = "fn greet(name: &str) -> String {\n    let message = \"hi\";\n    String::new()\n}\n";
        let context = heuristic_context(text.into(), text.find("greet").unwrap() + 3, text.find("greet").unwrap() + 3);
        assert_eq!(context.prefix, "gre");
        let items = heuristic_completions(text.into(), "src/main.rs".into(), "gre".into(), false);
        assert!(items.iter().any(|i| i["label"] == "greet"));
        let symbols = heuristic_symbols(text.into(), "src/main.rs".into());
        assert!(symbols.iter().any(|s| s["name"] == "greet"));
    }

    #[test]
    fn offsets_are_utf16_on_both_sides_of_the_command_boundary() {
        let text = "日本語 abc".to_string();
        for caret in 0..=7 {
            heuristic_context(text.clone(), caret, caret);
            heuristic_identifier_at(text.clone(), caret);
            heuristic_signature(text.clone(), "a.rs".into(), caret);
        }
        let ctx = heuristic_context(text, 7, 7);
        assert_eq!((ctx.start, ctx.end, ctx.prefix.as_str()), (4, 7, "abc"));
        let code = "// é 😀\nlet foo = 1;\nfoo + foo;\n";
        let utf16: Vec<u16> = code.encode_utf16().collect();
        let found = heuristic_rename_occurrences(code.into(), "a.rs".into(), "foo".into());
        assert_eq!(found.len(), 3);
        for hit in found {
            let (a, b) = (hit["start"].as_u64().unwrap() as usize, hit["end"].as_u64().unwrap() as usize);
            assert_eq!(String::from_utf16(&utf16[a..b]).unwrap(), "foo");
        }
    }

    #[test]
    fn format_document_uses_builtin_json_formatter() {
        let out = format_document(".".into(), "a.json".into(), "{\"b\":1,\"a\":[2]}".into(), Some(2), Some(false), Some(false)).unwrap();
        assert_eq!(out.source, "builtin");
        assert!(out.text.contains("\n  \"b\": 1"));
        assert!(format_document(".".into(), "a.unknown".into(), "x".into(), None, None, Some(false)).is_err());
    }

    #[test]
    fn coverage_reload_reflects_changed_report() {
        let dir = std::env::temp_dir().join(format!("tinta-cov-reload-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("src/a.rs"), "one\ntwo\n").unwrap();
        let report = dir.join("lcov.info");
        std::fs::write(&report, "SF:src/a.rs\nDA:1,1\nend_of_record\n").unwrap();
        let root = dir.to_string_lossy().into_owned();
        let first = coverage_load(root.clone(), Some(report.to_string_lossy().into_owned())).unwrap();
        assert_eq!(first.summary.lines_total, 1);
        assert_eq!(first.summary.lines_hit, 1);
        std::fs::write(&report, "SF:src/a.rs\nDA:1,1\nDA:2,0\nend_of_record\n").unwrap();
        let second = coverage_load(root, Some(report.to_string_lossy().into_owned())).unwrap();
        assert_eq!(second.summary.lines_total, 2);
        assert_eq!(second.summary.lines_hit, 1);
        assert!(second.bytes > first.bytes);
        assert_eq!(second.files[0].lines[1].state, "uncovered");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn coverage_command_loads_lcov_report() {
        let dir = std::env::temp_dir().join(format!("tinta-cov-cmd-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("src/a.rs"), "one\ntwo\n").unwrap();
        std::fs::write(dir.join("lcov.info"), "SF:src/a.rs\nDA:1,2\nDA:2,0\nend_of_record\n").unwrap();
        let root = dir.to_string_lossy().into_owned();
        let auto = coverage_auto_detect(root.clone());
        assert!(auto.is_some());
        let data = coverage_load(root, auto).unwrap();
        assert_eq!(data.summary.lines_total, 2);
        assert_eq!(data.summary.lines_hit, 1);
        assert_eq!(data.files[0].lines.len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
