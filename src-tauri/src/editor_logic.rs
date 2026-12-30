//! Pure editor intelligence: identifiers, symbol extraction, completion, snippets and
//! signature help. Shared by the built-in heuristics and the LSP bridge.

#![allow(dead_code)]

use std::collections::HashMap;
use std::path::Path;

use regex::Regex;

use crate::lsp;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SymbolKind {
    Function,
    Method,
    Property,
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
            SymbolKind::Property => "property",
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
    /// A word whose use in the file shows what it is, such as `.name(` for a method.
    Usage(SymbolKind),
    Lsp(&'static str),
}

impl CompletionKind {
    pub fn label(self) -> &'static str {
        match self {
            CompletionKind::Symbol => "symbol",
            CompletionKind::Snippet => "snippet",
            CompletionKind::Keyword => "keyword",
            CompletionKind::Word => "word",
            CompletionKind::Usage(kind) => kind.label(),
            CompletionKind::Lsp(label) => label,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompletionItem {
    pub label: String,
    pub detail: String,
    pub kind: CompletionKind,
    pub template: Option<String>,
    pub insert_text: Option<String>,
    pub filter_text: Option<String>,
    pub sort_text: Option<String>,
    pub edit_range: Option<lsp::Range>,
    pub documentation: Option<String>,
    pub deprecated: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SignatureHelp {
    pub name: String,
    pub params: Vec<String>,
    pub return_type: Option<String>,
    pub active_param: usize,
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
    // Declarations around the current line in other languages: (indent, holds members).
    let mut outer: Vec<(usize, bool)> = Vec::new();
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
                        Regex::new(r"^\s*(?:(?:public|private|protected|static|async|readonly|override|abstract|declare|get|set)\s+)*\*?\s*#?([\p{Alphabetic}_$][\p{Alphabetic}\p{Nd}_$]*)\s*(?:<[^>{}]*>)?\s*\([^)]*\)\s*(?:(?::[^;{]*)?\{|:[^;{]*;)").unwrap()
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
                    while outer.last().is_some_and(|(ind, _)| *ind >= indent) {
                        outer.pop();
                    }
                    let member = outer.last().is_some_and(|(_, holds)| *holds);
                    let kind = match &c[1] {
                        "fn" | "func" | "fun" | "def" | "function" | "sub" | "proc" if member => SymbolKind::Method,
                        "const" | "val" | "let" | "var" if member => SymbolKind::Property,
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
                    let value = matches!(&c[1], "const" | "val" | "let" | "var" | "type");
                    if !value {
                        let holds = !matches!(kind, SymbolKind::Function | SymbolKind::Method | SymbolKind::Module);
                        outer.push((indent, holds));
                    }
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
        "java" => &[
            "abstract", "boolean", "break", "byte", "case", "catch", "char", "class", "continue", "default",
            "do", "double", "else", "enum", "extends", "final", "finally", "float", "for", "if", "implements",
            "import", "instanceof", "int", "interface", "long", "new", "null", "package", "private",
            "protected", "public", "record", "return", "short", "static", "super", "switch", "synchronized",
            "this", "throw", "throws", "true", "false", "try", "var", "void", "while", "String",
        ],
        "kotlin" => &[
            "abstract", "as", "break", "by", "catch", "class", "companion", "const", "continue", "data", "do",
            "else", "enum", "false", "finally", "for", "fun", "if", "import", "in", "interface", "internal",
            "is", "lateinit", "null", "object", "open", "override", "package", "private", "protected",
            "public", "return", "sealed", "super", "suspend", "this", "throw", "true", "try", "typealias",
            "val", "var", "when", "while", "Boolean", "Double", "Int", "List", "Long", "Map", "String", "Unit",
        ],
        "markdown" => &[],
        _ => &[
            "if", "else", "for", "while", "return", "function", "class", "struct", "const", "let",
            "var", "true", "false", "null", "None", "import", "export", "type", "interface",
        ],
    }
}

/// Compact one-line preview of a snippet template for the completion detail column.
fn snippet_preview(template: &str) -> String {
    let (rendered, _, _) = render_snippet(template, "", " ");
    rendered.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Languages where `a.b` reads a member and `f(` calls something.
fn has_member_access(lang: &str) -> bool {
    !matches!(
        lang,
        "" | "markdown" | "json" | "toml" | "yaml" | "html" | "css" | "scss" | "bash" | "sql" | "xml"
            | "diff" | "csv" | "dockerfile" | "haskell"
    )
}

/// How often a word is used in each way.
#[derive(Clone, Copy, Default)]
struct WordUse {
    total: usize,
    members: usize,
    member_calls: usize,
    calls: usize,
}

impl WordUse {
    fn add(&mut self, source: &str, start: usize, end: usize) {
        self.total += 1;
        let line = &source[source[..start].rfind('\n').map_or(0, |i| i + 1)..start];
        if ["import ", "from ", "package ", "use ", "using "].iter().any(|k| line.trim_start().starts_with(k)) {
            return; // a module path, not member access
        }
        // `..` is a range or spread.
        let member = line.ends_with("->") || (line.ends_with('.') && !line.ends_with(".."));
        let called = source[end..].starts_with('(');
        self.members += usize::from(member);
        self.member_calls += usize::from(member && called);
        self.calls += usize::from(!member && called);
    }

    fn kind(&self) -> Option<SymbolKind> {
        if self.member_calls > 0 {
            Some(SymbolKind::Method)
        } else if self.members > 0 {
            Some(SymbolKind::Property)
        } else if self.calls > 0 {
            Some(SymbolKind::Function)
        } else {
            None
        }
    }
}

/// Local candidates for the current completion context. After a member-access dot, keywords and
/// snippets are not member names, so only methods, properties and unclassified words are offered.
fn local_completion_candidates_in(text: &str, rel: &str, member_context: bool) -> Vec<CompletionItem> {
    let mut all = completion_candidates(text, rel);
    if member_context {
        all.retain(|item| match item.kind {
            CompletionKind::Symbol => [SymbolKind::Method.label(), SymbolKind::Property.label()].contains(&item.detail.as_str()),
            CompletionKind::Usage(kind) => matches!(kind, SymbolKind::Method | SymbolKind::Property),
            CompletionKind::Word => true,
            _ => false,
        });
    }
    all
}

/// The editor narrows this list itself as the user types, so a word cut here could never be offered.
const MAX_LOCAL_COMPLETIONS: usize = 2000;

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
                documentation: None,
                deprecated: false,
            });
        }
    }
    for (label, template) in language_snippets(lang) {
        if seen.insert(label.to_string()) {
            items.push(CompletionItem {
                label: label.to_string(),
                detail: snippet_preview(template),
                kind: CompletionKind::Snippet,
                template: Some(template.to_string()),
                insert_text: None,
                filter_text: None,
                sort_text: None,
                edit_range: None,
                documentation: None,
                deprecated: false,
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
                documentation: None,
                deprecated: false,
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
        let mut counts: HashMap<String, WordUse> = HashMap::new();
        for m in re.find_iter(source) {
            let w = m.as_str();
            if w.chars().count() >= 2 {
                counts.entry(w.to_string()).or_default().add(source, m.start(), m.end());
            }
        }
        let classify = has_member_access(lang);
        let mut words: Vec<(String, WordUse)> = counts.into_iter().collect();
        words.sort_by(|a, b| b.1.total.cmp(&a.1.total).then_with(|| a.0.cmp(&b.0)));
        for (w, uses) in words {
            if items.len() >= MAX_LOCAL_COMPLETIONS {
                break;
            }
            if seen.insert(w.clone()) {
                items.push(CompletionItem {
                    label: w,
                    detail: format!("×{}", uses.total),
                    kind: uses.kind().filter(|_| classify).map_or(CompletionKind::Word, CompletionKind::Usage),
                    template: None,
                    insert_text: None,
                    filter_text: None,
                    sort_text: None,
                    edit_range: None,
                    documentation: None,
                    deprecated: false,
                });
            }
        }
    }
    items.truncate(MAX_LOCAL_COMPLETIONS);
    items
}

fn completion_match_score(query: &str, label: &str) -> Option<i32> {
    let q: Vec<char> = query.chars().flat_map(|c| c.to_lowercase()).collect();
    if q.is_empty() {
        return Some(0);
    }
    // Keep each lowercased query-matching character paired with its original character so
    // CamelCase and separator boundaries can score from the source casing.
    let mut l: Vec<(char, char)> = Vec::new();
    for ch in label.chars() {
        for lower in ch.to_lowercase() {
            l.push((lower, ch));
        }
    }
    let mut qi = 0usize;
    let mut score = 0i32;
    let mut last: Option<usize> = None;
    for (i, &(lower, original)) in l.iter().enumerate() {
        if qi >= q.len() {
            break;
        }
        if lower != q[qi] {
            continue;
        }
        let adjacent = last.is_some_and(|p| i == p + 1);
        let boundary = i > 0
            && (matches!(l[i - 1].1, '_' | '-' | '.' | '/' | ' ' | ':')
                || (original.is_uppercase() && l[i - 1].1.is_lowercase()));
        if i == 0 {
            score += 8;
        } else if boundary {
            score += 6;
        } else if adjacent {
            score += 5;
        } else {
            score += 1;
        }
        last = Some(i);
        qi += 1;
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
    let mut scored: Vec<(i32, usize, &CompletionItem, String, bool)> = all
        .iter()
        .enumerate()
        .filter_map(|(order, item)| {
            let hay = completion_haystack(item);
            let lower = hay.to_lowercase();
            let starts = p.is_empty() || lower.starts_with(&p);
            // Local snippets are trigger templates: matching them from the middle of a word
            // suggests surprising expansions (typing `ta` should not offer `dataclass`).
            if !p.is_empty() && item.kind == CompletionKind::Snippet && !starts {
                return None;
            }
            let score = completion_match_score(&p, hay)?;
            // Drop very weak scattered matches: they add noise without being an abbreviation
            // (for example `Iterable` matching `ta` through two unrelated letters).
            if !p.is_empty() && !starts && score < 4 {
                return None;
            }
            Some((score, order, item, lower, starts))
        })
        .collect();
    scored.sort_by(|a, b| {
        let sa = if a.4 { 0 } else { 1 };
        let sb = if b.4 { 0 } else { 1 };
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
            CompletionKind::Word | CompletionKind::Usage(_) => 3,
            CompletionKind::Lsp(_) => 0,
        };
        let kb = match b.2.kind {
            CompletionKind::Symbol => 0,
            CompletionKind::Snippet => 1,
            CompletionKind::Keyword => 2,
            CompletionKind::Word | CompletionKind::Usage(_) => 3,
            CompletionKind::Lsp(_) => 0,
        };
        sa.cmp(&sb)
            .then(ka.cmp(&kb))
            .then(b.0.cmp(&a.0))
            .then(a.1.cmp(&b.1))
            .then(a.2.label.chars().count().cmp(&b.2.label.chars().count()))
            .then(a.3.cmp(&b.3))
    });
    scored.into_iter().map(|(_, _, item, _, _)| item.clone()).collect()
}

fn visible_completion_items(all: &[CompletionItem], prefix: &str) -> Vec<CompletionItem> {
    let mut items = filter_completion_items(all, prefix);
    if !prefix.is_empty() {
        items.retain(|item| {
            item.label != prefix
                || item.kind == CompletionKind::Snippet
                || item.template.is_some()
                || item.insert_text.as_deref().is_some_and(|text| text != prefix)
        });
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



/// Completion items for a prefix, preserving ranking and snippet ordering.
pub fn completions_for(text: &str, rel: &str, prefix: &str, member: bool) -> Vec<CompletionItem> {
    let all = local_completion_candidates_in(text, rel, member);
    visible_completion_items(&all, prefix)
}

/// Formats a snippet template into plain text with placeholders resolved.
pub fn snippet_text(template: &str) -> String {
    render_snippet(template, "", "\n").0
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
        "svg" => "xml",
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceSymbolHit {
    pub rel: String,
    pub symbol: DocumentSymbol,
}

pub fn markdown_line_anchors(text: &str) -> Vec<(usize, std::ops::Range<usize>, String)> {
    const MAX_LINES: usize = 800;
    let mut out = Vec::new();
    let mut start = 0usize;
    for (line, part) in text.split('\n').enumerate() {
        if line >= MAX_LINES {
            break;
        }
        let content = part.strip_suffix('\r').unwrap_or(part);
        let end = start + content.len();
        if end > start {
            out.push((line, start..end, format!("mll-{line}")));
        }
        start += part.len() + 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn completion_filtering_ranks_prefix_camel_case_and_frequency() {
        let item = |label: &str, kind: CompletionKind, insert: Option<&str>, template: Option<&str>| {
            CompletionItem {
                label: label.into(),
                detail: String::new(),
                kind,
                template: template.map(str::to_string),
                insert_text: insert.map(str::to_string),
                filter_text: None,
                sort_text: None,
                edit_range: None,
                documentation: None,
                deprecated: false,
            }
        };
        let words = vec![
            item("frequent", CompletionKind::Word, None, None),
            item("rare", CompletionKind::Word, None, None),
        ];
        assert_eq!(
            filter_completion_items(&words, "")
                .iter()
                .map(|i| i.label.as_str())
                .collect::<Vec<_>>(),
            vec!["frequent", "rare"],
            "higher-frequency words keep their source order"
        );

        let pool = vec![
            item("parseFileTree", CompletionKind::Symbol, None, None),
            item("perfect", CompletionKind::Word, None, None),
            item("Iterable", CompletionKind::Word, None, None),
        ];
        assert_eq!(
            filter_completion_items(&pool, "ft")
                .iter()
                .map(|i| i.label.as_str())
                .collect::<Vec<_>>(),
            vec!["parseFileTree"],
            "CamelCase boundaries score above scattered weak matches"
        );
        assert!(!filter_completion_items(&pool, "ta").iter().any(|i| i.label == "Iterable"));

        let py = completion_candidates("", "a.py");
        assert!(
            !filter_completion_items(&py, "ta").iter().any(|i| i.label == "dataclass" && i.kind == CompletionKind::Snippet),
            "snippet triggers only match from the start of the trigger"
        );
        assert!(
            filter_completion_items(&py, "da").iter().any(|i| i.label == "dataclass" && i.kind == CompletionKind::Snippet),
            "prefix snippet trigger still matches"
        );

        let candidates = completion_candidates("value = 1\nvalue = 2\n", "a.rs");
        let value = candidates.iter().find(|i| i.label == "value").expect("word candidate");
        assert_eq!(value.detail, "×2", "word badge and use count are not duplicated");

        let exact_value = [item("print", CompletionKind::Keyword, Some("print($0)"), None)];
        assert_eq!(visible_completion_items(&exact_value, "print").len(), 1, "exact match stays when insertion differs");
        let exact_plain = [item("print", CompletionKind::Keyword, None, None)];
        assert!(visible_completion_items(&exact_plain, "print").is_empty(), "plain exact duplicate is hidden");
        let exact_snippet = [item("print", CompletionKind::Snippet, None, Some("print($0)"))];
        assert_eq!(visible_completion_items(&exact_snippet, "print").len(), 1, "snippet trigger stays");
    }

    #[test]
    fn local_completions_tell_methods_from_properties() {
        let ts = "import { join } from \"path\";\nclass Cart {\n  total(): number { return this.items.length; }\n  add(x) {\n    render(x);\n    this.items.push(x);\n    const all = [...extra];\n  }\n}\n";
        let kinds = |member: bool| -> HashMap<String, String> {
            completions_for(ts, "a.ts", "", member)
                .into_iter()
                .map(|i| (i.label, if i.kind == CompletionKind::Symbol { i.detail } else { i.kind.label().to_string() }))
                .collect()
        };
        let all = kinds(false);
        for (name, kind) in [
            ("Cart", "class"), ("total", "method"), ("add", "method"), ("push", "method"),
            ("items", "property"), ("length", "property"), ("render", "fn"), ("extra", "word"),
        ] {
            assert_eq!(all.get(name).map(String::as_str), Some(kind), "{name}");
        }
        let members = kinds(true);
        assert!(members.contains_key("items") && members.contains_key("add"));
        for name in ["Cart", "render", "return", "forof"] {
            assert!(!members.contains_key(name), "{name} is not a member");
        }

        let kt = "class Cart {\n    val items = mutableListOf<String>()\n    fun total(tax: Double): Double {\n        val sum = 1\n        return sum * tax\n    }\n}\nfun main() {\n    val cart = Cart()\n}\n";
        let members: Vec<(String, String)> = completions_for(kt, "k.kt", "", true)
            .into_iter()
            .filter(|i| i.kind != CompletionKind::Word)
            .map(|i| (i.label, i.detail))
            .collect();
        assert_eq!(members, [("items".into(), "property".into()), ("total".into(), "method".into())]);
        assert!(!completions_for(kt, "k.kt", "", true).iter().any(|i| i.label == "fun"));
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
            documentation: None,
            deprecated: false,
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
    fn signature_help_detects_calls_active_parameter_and_languages() {
        let rust_src = "fn greet(name: &str, count: usize) -> String {\n    String::new()\n}\nfn main() {\n    greet(\"x\", );\n}\n";
        let caret = rust_src.find("greet(\"x\", ").unwrap() + "greet(\"x\", ".len();
        let sig = signature_help_at(rust_src, "m.rs", caret).unwrap();
        assert_eq!(sig.name, "greet");
        assert_eq!(sig.params, vec!["name: &str", "count: usize"]);
        assert_eq!(sig.return_type.as_deref(), Some("String"));
        assert_eq!(sig.active_param, 1);
        let py = "def connect(host: str, port: int = 8080) -> bool:\n    return True\nconnect(\"x\", ";
        let sig = signature_help_at(py, "a.py", py.len()).unwrap();
        assert_eq!(sig.name, "connect");
        assert_eq!(sig.params, vec!["host: str", "port: int = 8080"]);
        assert_eq!(sig.active_param, 1);
        let ts = "export function send(url: string, retries: number): Promise<void> {}\nsend(\"a\", ";
        let sig = signature_help_at(ts, "a.ts", ts.len()).unwrap();
        assert_eq!(sig.name, "send");
        assert_eq!(sig.active_param, 1);
        let string_call = "fn greet(name: &str) {}\nfn main() { let s = \"greet(\"; }";
        let in_str = string_call.find("greet(\"").unwrap() + "greet(".len();
        assert!(signature_help_at(string_call, "s.rs", in_str).is_none());
        assert!(signature_help_at("fn greet(name: &str) {}\nunknown(", "s.rs", 35).is_none());
        assert!(signature_help_at("fn greet(name: &str) {}", "not.txt", 15).is_none());
        assert!(signature_help_at(rust_src, "m.rs", 0).is_none());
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

}
