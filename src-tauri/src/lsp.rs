//! Lean JSON-RPC/LSP client over stdio (std-only).
//!
//! One server process per language, spawned on first document open. A dedicated
//! reader thread frames messages, auto-replies to server->client requests, and
//! wakes the UI; `LspManager::poll` turns responses/notifications into `Event`s.

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

pub type Waker = Arc<dyn Fn() + Send + Sync>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    Error,
    Warning,
    Information,
    Hint,
}

impl Severity {
    pub fn label(self) -> &'static str {
        match self {
            Severity::Error => "error",
            Severity::Warning => "warning",
            Severity::Information => "info",
            Severity::Hint => "hint",
        }
    }

    pub fn rank(self) -> u8 {
        match self {
            Severity::Error => 0,
            Severity::Warning => 1,
            Severity::Information => 2,
            Severity::Hint => 3,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Position {
    pub line: u32,
    pub character: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Range {
    pub start: Position,
    pub end: Position,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diagnostic {
    pub range: Range,
    pub severity: Severity,
    pub message: String,
    pub source: String,
    pub code: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompletionEntry {
    pub label: String,
    pub detail: String,
    pub kind_label: &'static str,
    pub insert_text: String,
    pub is_snippet: bool,
    pub filter_text: Option<String>,
    pub sort_text: Option<String>,
    /// LSP `textEdit.range` / `itemDefaults.editRange`: the exact source range the insertion
    /// replaces (some servers include a leading member-access dot in both the range and text).
    pub edit_range: Option<Range>,
    /// LSP `documentation` (string or MarkupContent.value), rendered in the completion popup.
    pub documentation: Option<String>,
    pub deprecated: bool,
    pub preselect: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextEdit {
    pub range: Range,
    pub new_text: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileEdits {
    pub rel: String,
    pub edits: Vec<TextEdit>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CodeAction {
    pub title: String,
    pub kind: Option<String>,
    pub preferred: bool,
    pub edits: Vec<FileEdits>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hover {
    pub markdown: String,
    pub range: Option<Range>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Location {
    pub rel: String,
    pub range: Range,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DocumentSymbolEntry {
    pub name: String,
    pub kind: u32,
    pub line: u32,
    pub character: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceSymbolEntry {
    pub rel: String,
    pub name: String,
    pub kind: u32,
    pub line: u32,
    pub character: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RenameTarget {
    pub range: Range,
    pub placeholder: String,
    /// LSP 3.16 `{ defaultBehavior: true }` means the server supports rename at this position
    /// but leaves the range/placeholder to the client.
    pub default_behavior: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FormattingOptions {
    pub tab_size: u32,
    pub insert_spaces: bool,
}

#[derive(Debug)]
#[allow(dead_code)] // fields stay part of the public event contract used by tests/UI extensions
pub enum Event {
    Initialized {
        language: String,
    },
    Diagnostics {
        language: String,
        rel: String,
        version: Option<i64>,
        diagnostics: Vec<Diagnostic>,
    },
    Completion {
        token: u64,
        language: String,
        rel: String,
        entries: Vec<CompletionEntry>,
        /// The server left some matches out; ask again as the user types.
        incomplete: bool,
        /// Details and documentation can be fetched per entry.
        resolvable: bool,
    },
    CompletionResolved {
        token: u64,
        entry: Option<CompletionEntry>,
    },
    CompletionFailed {
        token: u64,
        language: String,
        rel: String,
        message: String,
    },
    CodeActions {
        token: u64,
        language: String,
        rel: String,
        actions: Vec<CodeAction>,
    },
    CodeActionsFailed {
        token: u64,
        language: String,
        rel: String,
        message: String,
    },
    Hover {
        token: u64,
        language: String,
        rel: String,
        result: Result<Option<Hover>, String>,
    },
    PrepareRename {
        token: u64,
        language: String,
        rel: String,
        result: Result<Option<RenameTarget>, String>,
    },
    Rename {
        token: u64,
        language: String,
        rel: String,
        result: Result<Vec<FileEdits>, String>,
    },
    Formatting {
        token: u64,
        language: String,
        rel: String,
        result: Result<Vec<TextEdit>, String>,
    },
    Definition {
        token: u64,
        language: String,
        rel: String,
        result: Result<Vec<Location>, String>,
    },
    References {
        token: u64,
        language: String,
        rel: String,
        result: Result<Vec<Location>, String>,
    },
    DocumentSymbols {
        token: u64,
        language: String,
        rel: String,
        result: Result<Vec<DocumentSymbolEntry>, String>,
    },
    WorkspaceSymbols {
        token: u64,
        language: String,
        result: Result<Vec<WorkspaceSymbolEntry>, String>,
    },
    ServerUnavailable {
        language: String,
        command: String,
        message: String,
    },
    ServerError {
        language: String,
        message: String,
    },
}

// ---------------------------------------------------------------------------
// Minimal JSON value, parser and writer
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
enum Json {
    Null,
    Bool(bool),
    Number(String),
    String(String),
    Array(Vec<Json>),
    Object(Vec<(String, Json)>),
}

impl Json {
    fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Json::Object(pairs) => pairs
                .iter()
                .rev()
                .find(|(k, _)| k.as_str() == key)
                .map(|(_, v)| v),
            _ => None,
        }
    }

    fn as_str(&self) -> Option<&str> {
        match self {
            Json::String(s) => Some(s.as_str()),
            _ => None,
        }
    }

    fn as_bool(&self) -> Option<bool> {
        match self {
            Json::Bool(b) => Some(*b),
            _ => None,
        }
    }

    fn as_i64(&self) -> Option<i64> {
        match self {
            Json::Number(raw) => raw.parse::<i64>().ok().or_else(|| {
                raw.parse::<f64>()
                    .ok()
                    .filter(|f| {
                        f.is_finite()
                            && f.fract() == 0.0
                            && *f >= i64::MIN as f64
                            && *f <= i64::MAX as f64
                    })
                    .map(|f| f as i64)
            }),
            _ => None,
        }
    }

    fn as_array(&self) -> Option<&[Json]> {
        match self {
            Json::Array(items) => Some(items.as_slice()),
            _ => None,
        }
    }

    fn as_object(&self) -> Option<&[(String, Json)]> {
        match self {
            Json::Object(pairs) => Some(pairs.as_slice()),
            _ => None,
        }
    }

    fn is_null(&self) -> bool {
        matches!(self, Json::Null)
    }

    fn is_object(&self) -> bool {
        matches!(self, Json::Object(_))
    }
}

fn jstr(s: impl Into<String>) -> Json {
    Json::String(s.into())
}

fn jint(n: i64) -> Json {
    Json::Number(n.to_string())
}

fn jobj(pairs: Vec<(&str, Json)>) -> Json {
    Json::Object(
        pairs
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect(),
    )
}

const HEX: &[u8; 16] = b"0123456789ABCDEF";

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

fn parse_json(input: &str) -> Result<Json, String> {
    let mut parser = JsonParser {
        bytes: input.as_bytes(),
        pos: 0,
    };
    parser.skip_ws();
    let value = parser.parse_value(0)?;
    parser.skip_ws();
    if parser.pos != parser.bytes.len() {
        return Err(format!("trailing data at byte {}", parser.pos));
    }
    Ok(value)
}

impl<'a> JsonParser<'a> {
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn skip_ws(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.pos += 1;
        }
    }

    fn expect(&mut self, expected: u8) -> Result<(), String> {
        if self.peek() == Some(expected) {
            self.pos += 1;
            Ok(())
        } else {
            Err(format!("expected '{}' at byte {}", expected as char, self.pos))
        }
    }

    fn expect_literal(&mut self, literal: &[u8]) -> Result<(), String> {
        if self.bytes.get(self.pos..self.pos + literal.len()) == Some(literal) {
            self.pos += literal.len();
            Ok(())
        } else {
            Err(format!("invalid literal at byte {}", self.pos))
        }
    }

    fn parse_value(&mut self, depth: usize) -> Result<Json, String> {
        if depth > 200 {
            return Err("JSON nesting too deep".into());
        }
        match self.peek() {
            Some(b'{') => self.parse_object(depth + 1),
            Some(b'[') => self.parse_array(depth + 1),
            Some(b'"') => self.parse_string().map(Json::String),
            Some(b't') => {
                self.expect_literal(b"true")?;
                Ok(Json::Bool(true))
            }
            Some(b'f') => {
                self.expect_literal(b"false")?;
                Ok(Json::Bool(false))
            }
            Some(b'n') => {
                self.expect_literal(b"null")?;
                Ok(Json::Null)
            }
            Some(b'-' | b'0'..=b'9') => self.parse_number(),
            Some(other) => Err(format!("unexpected byte '{}' at {}", other as char, self.pos)),
            None => Err("unexpected end of JSON".into()),
        }
    }

    fn parse_object(&mut self, depth: usize) -> Result<Json, String> {
        self.expect(b'{')?;
        let mut pairs: Vec<(String, Json)> = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(Json::Object(pairs));
        }
        loop {
            self.skip_ws();
            if self.peek() != Some(b'"') {
                return Err(format!("expected object key at byte {}", self.pos));
            }
            let key = self.parse_string()?;
            self.skip_ws();
            self.expect(b':')?;
            self.skip_ws();
            let value = self.parse_value(depth)?;
            if let Some(slot) = pairs.iter_mut().find(|(k, _)| k == &key) {
                slot.1 = value;
            } else {
                pairs.push((key, value));
            }
            self.skip_ws();
            match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                    self.skip_ws();
                    if self.peek() == Some(b'}') {
                        return Err("trailing comma in object".into());
                    }
                }
                Some(b'}') => {
                    self.pos += 1;
                    break;
                }
                _ => return Err(format!("expected ',' or '}}' at byte {}", self.pos)),
            }
        }
        Ok(Json::Object(pairs))
    }

    fn parse_array(&mut self, depth: usize) -> Result<Json, String> {
        self.expect(b'[')?;
        let mut items: Vec<Json> = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(Json::Array(items));
        }
        loop {
            self.skip_ws();
            let value = self.parse_value(depth)?;
            items.push(value);
            self.skip_ws();
            match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                    self.skip_ws();
                    if self.peek() == Some(b']') {
                        return Err("trailing comma in array".into());
                    }
                }
                Some(b']') => {
                    self.pos += 1;
                    break;
                }
                _ => return Err(format!("expected ',' or ']' at byte {}", self.pos)),
            }
        }
        Ok(Json::Array(items))
    }

    fn parse_hex4(&mut self) -> Result<u16, String> {
        if self.pos + 4 > self.bytes.len() {
            return Err("truncated \\u escape".into());
        }
        let mut value: u16 = 0;
        for &b in &self.bytes[self.pos..self.pos + 4] {
            let digit = hex_val(b).ok_or_else(|| "invalid \\u escape".to_string())?;
            value = (value << 4) | digit as u16;
        }
        self.pos += 4;
        Ok(value)
    }

    fn parse_string(&mut self) -> Result<String, String> {
        self.expect(b'"')?;
        let mut out = String::new();
        let mut chunk_start = self.pos;
        loop {
            let Some(&b) = self.bytes.get(self.pos) else {
                return Err("unterminated string".into());
            };
            match b {
                b'"' => {
                    if self.pos > chunk_start {
                        let chunk = std::str::from_utf8(&self.bytes[chunk_start..self.pos])
                            .map_err(|_| "invalid UTF-8 in string".to_string())?;
                        out.push_str(chunk);
                    }
                    self.pos += 1;
                    return Ok(out);
                }
                b'\\' => {
                    if self.pos > chunk_start {
                        let chunk = std::str::from_utf8(&self.bytes[chunk_start..self.pos])
                            .map_err(|_| "invalid UTF-8 in string".to_string())?;
                        out.push_str(chunk);
                    }
                    self.pos += 1;
                    let esc = *self
                        .bytes
                        .get(self.pos)
                        .ok_or_else(|| "unterminated escape".to_string())?;
                    self.pos += 1;
                    match esc {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{0008}'),
                        b'f' => out.push('\u{000c}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let unit = self.parse_hex4()?;
                            if (0xD800..=0xDBFF).contains(&unit) {
                                if self.bytes.get(self.pos) == Some(&b'\\')
                                    && self.bytes.get(self.pos + 1) == Some(&b'u')
                                {
                                    let save = self.pos;
                                    self.pos += 2;
                                    let low = self.parse_hex4()?;
                                    if (0xDC00..=0xDFFF).contains(&low) {
                                        let cp = 0x10000
                                            + (((unit as u32) - 0xD800) << 10)
                                            + ((low as u32) - 0xDC00);
                                        out.push(char::from_u32(cp).unwrap_or('\u{FFFD}'));
                                    } else {
                                        out.push('\u{FFFD}');
                                        self.pos = save;
                                    }
                                } else {
                                    out.push('\u{FFFD}');
                                }
                            } else if (0xDC00..=0xDFFF).contains(&unit) {
                                out.push('\u{FFFD}');
                            } else {
                                out.push(char::from_u32(unit as u32).unwrap_or('\u{FFFD}'));
                            }
                        }
                        _ => return Err("invalid escape sequence".into()),
                    }
                    chunk_start = self.pos;
                }
                0x00..=0x1F => return Err("raw control character in string".into()),
                _ => self.pos += 1,
            }
        }
    }

    fn parse_number(&mut self) -> Result<Json, String> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        match self.peek() {
            Some(b'0') => {
                self.pos += 1;
                if matches!(self.peek(), Some(b'0'..=b'9')) {
                    return Err("leading zero in number".into());
                }
            }
            Some(b'1'..=b'9') => {
                while matches!(self.peek(), Some(b'0'..=b'9')) {
                    self.pos += 1;
                }
            }
            _ => return Err(format!("invalid number at byte {}", self.pos)),
        }
        if self.peek() == Some(b'.') {
            self.pos += 1;
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err("invalid fraction".into());
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err("invalid exponent".into());
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        let raw = std::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|_| "invalid number".to_string())?;
        Ok(Json::Number(raw.to_string()))
    }
}

fn write_json_string(s: &str, out: &mut String) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{0008}' => out.push_str("\\b"),
            '\u{000c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => {
                out.push_str("\\u00");
                out.push(HEX[((c as u32) >> 4) as usize & 0x0f] as char);
                out.push(HEX[(c as u32) as usize & 0x0f] as char);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn write_json(value: &Json, out: &mut String) {
    match value {
        Json::Null => out.push_str("null"),
        Json::Bool(true) => out.push_str("true"),
        Json::Bool(false) => out.push_str("false"),
        Json::Number(raw) => out.push_str(raw),
        Json::String(s) => write_json_string(s, out),
        Json::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_json(item, out);
            }
            out.push(']');
        }
        Json::Object(pairs) => {
            out.push('{');
            for (i, (key, value)) in pairs.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_json_string(key, out);
                out.push(':');
                write_json(value, out);
            }
            out.push('}');
        }
    }
}

fn json_to_string(value: &Json) -> String {
    let mut out = String::new();
    write_json(value, &mut out);
    out
}

// ---------------------------------------------------------------------------
// UTF-16 position helpers
// ---------------------------------------------------------------------------

struct LineSpan {
    start: usize,
    content_end: usize,
    next_start: usize,
}

fn line_spans(text: &str) -> Vec<LineSpan> {
    let bytes = text.as_bytes();
    let mut spans = Vec::new();
    let mut start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'\r' => {
                let content_end = i;
                let next = if bytes.get(i + 1) == Some(&b'\n') {
                    i + 2
                } else {
                    i + 1
                };
                spans.push(LineSpan {
                    start,
                    content_end,
                    next_start: next,
                });
                i = next;
                start = next;
            }
            b'\n' => {
                let next = i + 1;
                spans.push(LineSpan {
                    start,
                    content_end: i,
                    next_start: next,
                });
                i = next;
                start = next;
            }
            _ => i += 1,
        }
    }
    spans.push(LineSpan {
        start,
        content_end: bytes.len(),
        next_start: bytes.len(),
    });
    spans
}

fn clamp_byte(text: &str, byte: usize) -> usize {
    let mut b = byte.min(text.len());
    while b > 0 && !text.is_char_boundary(b) {
        b -= 1;
    }
    b
}

fn utf16_len(s: &str) -> u32 {
    s.chars().map(|c| c.len_utf16() as u32).sum()
}

pub fn byte_to_position(text: &str, byte: usize) -> Position {
    let byte = clamp_byte(text, byte);
    let spans = line_spans(text);
    for (line, span) in spans.iter().enumerate() {
        if byte <= span.content_end {
            return Position {
                line: line as u32,
                character: utf16_len(&text[span.start..byte]),
            };
        }
        if byte < span.next_start {
            // Byte inside a line terminator: clamp to end of the line's content.
            return Position {
                line: line as u32,
                character: utf16_len(&text[span.start..span.content_end]),
            };
        }
    }
    let line = spans.len().saturating_sub(1);
    let span = &spans[line];
    Position {
        line: line as u32,
        character: utf16_len(&text[span.start..span.content_end]),
    }
}

pub fn position_to_byte(text: &str, pos: Position) -> usize {
    let spans = line_spans(text);
    let Some(span) = spans.get(pos.line as usize) else {
        return text.len();
    };
    let target = pos.character;
    let mut units: u32 = 0;
    for (offset, ch) in text[span.start..span.content_end].char_indices() {
        if units >= target {
            return span.start + offset;
        }
        let len = ch.len_utf16() as u32;
        if units + len > target {
            return span.start + offset;
        }
        units += len;
    }
    span.content_end
}

pub fn range_to_bytes(text: &str, range: &Range) -> (usize, usize) {
    (
        position_to_byte(text, range.start),
        position_to_byte(text, range.end),
    )
}

fn position_is_valid(text: &str, pos: Position) -> bool {
    let spans = line_spans(text);
    let Some(span) = spans.get(pos.line as usize) else {
        return false;
    };
    pos.character <= utf16_len(&text[span.start..span.content_end])
}

pub fn normalize_edits_for_text(
    edits: &[TextEdit],
    text: &str,
) -> Vec<(std::ops::Range<usize>, String)> {
    let mut normalized: Vec<(usize, std::ops::Range<usize>, String)> = Vec::new();
    for (index, edit) in edits.iter().enumerate() {
        if !position_is_valid(text, edit.range.start)
            || !position_is_valid(text, edit.range.end)
        {
            continue;
        }
        let start = position_to_byte(text, edit.range.start);
        let end = position_to_byte(text, edit.range.end);
        if start > end {
            continue;
        }
        normalized.push((index, start..end, edit.new_text.clone()));
    }
    // Apply right-to-left so earlier byte offsets stay valid. Equal-position zero-length
    // inserts are reversed so applying them in list order preserves the server's input order.
    normalized.sort_by(|a, b| {
        b.1.start
            .cmp(&a.1.start)
            .then_with(|| b.1.end.cmp(&a.1.end))
            .then_with(|| b.0.cmp(&a.0))
    });
    let normalized: Vec<(std::ops::Range<usize>, String)> =
        normalized.into_iter().map(|(_, range, text)| (range, text)).collect();
    // Overlapping edits cannot be applied safely as byte-range replacements; reject the batch.
    if normalized.windows(2).any(|w| w[1].0.end > w[0].0.start) {
        return Vec::new();
    }
    normalized
}

// ---------------------------------------------------------------------------
// URI helpers
// ---------------------------------------------------------------------------

fn percent_encode_path(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for &b in path.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~' | b'/' | b':') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0f) as usize] as char);
        }
    }
    out
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn path_to_uri(path: &Path) -> String {
    let path = crate::paths::strip_verbatim_prefix(path);
    let raw = path.to_string_lossy().replace('\\', "/");
    if let Some(rest) = raw.strip_prefix("//") {
        let (host, tail) = match rest.split_once('/') {
            Some((host, rest)) => (host, format!("/{}", rest)),
            None => (rest, String::new()),
        };
        return format!("file://{}{}", host, percent_encode_path(&tail));
    }
    if raw.starts_with('/') {
        return format!("file://{}", percent_encode_path(&raw));
    }
    let bytes = raw.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return format!("file:///{}", percent_encode_path(&raw));
    }
    format!("file:///{}", percent_encode_path(raw.trim_start_matches('/')))
}

fn normalize_drive_path(path: &str) -> String {
    let bytes = path.as_bytes();
    if bytes.len() >= 3
        && bytes[0] == b'/'
        && bytes[1].is_ascii_alphabetic()
        && bytes[2] == b':'
        && (bytes.len() == 3 || bytes[3] == b'/')
    {
        path[1..].to_string()
    } else {
        path.to_string()
    }
}

fn uri_to_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    let (authority, path_part) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, ""),
    };
    let decoded_path = percent_decode(path_part);
    let combined = if authority.is_empty() || authority.eq_ignore_ascii_case("localhost") {
        decoded_path
    } else {
        let host = percent_decode(authority);
        let hb = host.as_bytes();
        if hb.len() == 2 && hb[0].is_ascii_alphabetic() && hb[1] == b':' {
            // file://C:/path (non-standard but seen in the wild)
            format!("{}{}", host, decoded_path)
        } else {
            format!("//{}{}", host, decoded_path)
        }
    };
    Some(PathBuf::from(normalize_drive_path(&combined)))
}

fn rel_from_uri(root: &Path, uri: &str) -> Option<String> {
    let path = uri_to_path(uri)?;
    let rel = path.strip_prefix(root).ok()?;
    let mut out = String::new();
    for component in rel.components() {
        match component {
            Component::Normal(part) => {
                if !out.is_empty() {
                    out.push('/');
                }
                out.push_str(&part.to_string_lossy());
            }
            Component::CurDir => {}
            _ => return None,
        }
    }
    if out.is_empty() { None } else { Some(out) }
}

fn rel_to_uri(root: &Path, rel: &str) -> String {
    path_to_uri(&root.join(rel))
}

// ---------------------------------------------------------------------------
// JSON-RPC framing and wire helpers
// ---------------------------------------------------------------------------

fn make_request(id: i64, method: &str, params: Json) -> Json {
    jobj(vec![
        ("jsonrpc", jstr("2.0")),
        ("id", jint(id)),
        ("method", jstr(method)),
        ("params", params),
    ])
}

fn make_notification(method: &str, params: Json) -> Json {
    jobj(vec![
        ("jsonrpc", jstr("2.0")),
        ("method", jstr(method)),
        ("params", params),
    ])
}

fn send_json(stdin: &Arc<Mutex<ChildStdin>>, message: &Json) -> bool {
    let body = json_to_string(message);
    let frame = format!("Content-Length: {}\r\n\r\n{}", body.len(), body);
    let mut writer = match stdin.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    match writer.write_all(frame.as_bytes()) {
        Ok(()) => writer.flush().is_ok(),
        Err(_) => false,
    }
}

fn params_items_len(message: &Json) -> usize {
    message
        .get("params")
        .and_then(|p| p.get("items"))
        .and_then(|items| items.as_array())
        .map(|items| items.len())
        .unwrap_or(0)
}

fn trim_ascii_eol(mut line: &[u8]) -> &[u8] {
    if line.ends_with(b"\n") {
        line = &line[..line.len() - 1];
    }
    if line.ends_with(b"\r") {
        line = &line[..line.len() - 1];
    }
    line
}

fn reader_loop(
    stdout: ChildStdout,
    stdin: Arc<Mutex<ChildStdin>>,
    inbox: Arc<Mutex<VecDeque<Incoming>>>,
    waker: Arc<Mutex<Option<Waker>>>,
    language: String,
    generation: u64,
    reader_dead: Arc<AtomicBool>,
) {
    let mut reader = BufReader::new(stdout);
    loop {
        let mut content_length: Option<usize> = None;
        loop {
            let mut line = Vec::new();
            match reader.read_until(b'\n', &mut line) {
                Ok(0) => {
                    reader_dead.store(true, Ordering::SeqCst);
                    return;
                }
                Ok(_) => {}
                Err(_) => {
                    reader_dead.store(true, Ordering::SeqCst);
                    return;
                }
            }
            let line = trim_ascii_eol(&line);
            if line.is_empty() {
                break;
            }
            if let Ok(text) = std::str::from_utf8(line) {
                if let Some((name, value)) = text.split_once(':') {
                    if name.trim().eq_ignore_ascii_case("content-length") {
                        if let Ok(len) = value.trim().parse::<usize>() {
                            content_length = Some(len);
                        }
                    }
                }
            }
        }
        let Some(len) = content_length else {
            continue;
        };
        if len > 64 * 1024 * 1024 {
            reader_dead.store(true, Ordering::SeqCst);
            return;
        }
        let mut body = vec![0u8; len];
        if reader.read_exact(&mut body).is_err() {
            reader_dead.store(true, Ordering::SeqCst);
            return;
        }
        let Ok(text) = std::str::from_utf8(&body) else {
            continue;
        };
        let Ok(message) = parse_json(text) else {
            continue;
        };

        // Server -> client requests are answered immediately so servers never hang.
        let auto_reply = match message.get("method").and_then(|m| m.as_str()) {
            Some(method) => message.get("id").map(|id| {
                let result = if method == "workspace/configuration" {
                    Json::Array(vec![Json::Null; params_items_len(&message)])
                } else {
                    Json::Null
                };
                jobj(vec![
                    ("jsonrpc", jstr("2.0")),
                    ("id", id.clone()),
                    ("result", result),
                ])
            }),
            None => None,
        };
        if let Some(reply) = auto_reply {
            let _ = send_json(&stdin, &reply);
        }

        {
            let mut queue = match inbox.lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            queue.push_back(Incoming {
                language: language.clone(),
                generation,
                message,
            });
        }
        let callback = {
            let guard = match waker.lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            guard.clone()
        };
        if let Some(callback) = callback {
            callback();
        }
    }
}

// ---------------------------------------------------------------------------
// LSP payload parsing
// ---------------------------------------------------------------------------

fn nonneg_u32(value: Option<&Json>) -> Option<u32> {
    match value.and_then(|v| v.as_i64()) {
        Some(n) if n >= 0 => Some(n.min(u32::MAX as i64) as u32),
        _ => None,
    }
}

fn parse_position(value: &Json) -> Option<Position> {
    if !value.is_object() {
        return None;
    }
    Some(Position {
        line: nonneg_u32(value.get("line"))?,
        character: nonneg_u32(value.get("character"))?,
    })
}

fn parse_range(value: &Json) -> Option<Range> {
    if !value.is_object() {
        return None;
    }
    let start = parse_position(value.get("start")?)?;
    let end = parse_position(value.get("end")?)?;
    Some(Range { start, end })
}

fn parse_diagnostic(value: &Json) -> Option<Diagnostic> {
    if !value.is_object() {
        return None;
    }
    let range = parse_range(value.get("range")?)?;
    let severity = match value.get("severity").and_then(|v| v.as_i64()) {
        Some(2) => Severity::Warning,
        Some(3) => Severity::Information,
        Some(4) => Severity::Hint,
        _ => Severity::Error,
    };
    let message = value
        .get("message")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let source = value
        .get("source")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let code = match value.get("code") {
        Some(Json::String(s)) => Some(s.clone()),
        Some(Json::Number(n)) => Some(n.clone()),
        _ => None,
    };
    Some(Diagnostic {
        range,
        severity,
        message,
        source,
        code,
    })
}

fn parse_diagnostics_notification(
    root: &Path,
    params: &Json,
) -> Option<(String, Option<i64>, Vec<Diagnostic>)> {
    let uri = params.get("uri")?.as_str()?;
    let rel = rel_from_uri(root, uri)?;
    let version = params.get("version").and_then(|v| v.as_i64());
    let diagnostics = params
        .get("diagnostics")
        .and_then(|v| v.as_array())
        .map(|items| items.iter().filter_map(parse_diagnostic).collect())
        .unwrap_or_default();
    Some((rel, version, diagnostics))
}

fn completion_kind_label(kind: Option<i64>) -> &'static str {
    const KINDS: [&str; 25] = [
        "text", "method", "fn", "constructor", "field", "var", "class", "interface", "module",
        "property", "unit", "value", "enum", "keyword", "snippet", "color", "file", "reference",
        "folder", "enum member", "const", "struct", "event", "operator", "type parameter",
    ];
    kind.and_then(|k| usize::try_from(k - 1).ok()).and_then(|k| KINDS.get(k)).copied().unwrap_or("text")
}

/// Parse an LSP range that may be either a plain `Range` or an `InsertReplaceEdit`-style
/// `{insert, replace}` object. Tinta accepts using the insert range.
fn parse_edit_range(value: &Json) -> Option<Range> {
    if let Some(range) = parse_range(value) {
        return Some(range);
    }
    if let Some(range) = value.get("range").and_then(parse_range) {
        return Some(range);
    }
    value
        .get("insert")
        .and_then(parse_range)
        .or_else(|| value.get("replace").and_then(parse_range))
}

fn parse_completion_documentation(value: Option<&Json>) -> Option<String> {
    let text = match value? {
        Json::String(s) => s.clone(),
        Json::Object(_) => markup_text(value?)?,
        _ => return None,
    };
    (!text.trim().is_empty()).then_some(text)
}

#[derive(Clone, Copy, Default)]
struct CompletionDefaults {
    edit_range: Option<Range>,
    insert_text_format: Option<i64>,
}

impl CompletionDefaults {
    fn from_list(result: &Json) -> Self {
        let Some(defaults) = result.get("itemDefaults").filter(|v| v.is_object()) else {
            return Self::default();
        };
        Self {
            edit_range: defaults.get("editRange").and_then(parse_edit_range),
            insert_text_format: defaults.get("insertTextFormat").and_then(|v| v.as_i64()),
        }
    }
}

fn parse_completion_item(value: &Json, defaults: CompletionDefaults) -> Option<CompletionEntry> {
    if !value.is_object() {
        return None;
    }
    let label = value.get("label")?.as_str()?.to_string();
    let mut detail_parts: Vec<&str> = Vec::new();
    if let Some(text) = value.get("detail").and_then(|v| v.as_str()) {
        detail_parts.push(text);
    }
    if let Some(details) = value.get("labelDetails").filter(|v| v.is_object()) {
        for key in ["detail", "description"] {
            if let Some(text) = details.get(key).and_then(|v| v.as_str()) {
                if !text.trim().is_empty() && !detail_parts.contains(&text) {
                    detail_parts.push(text);
                }
            }
        }
    }
    let detail = detail_parts.join(" · ");
    let kind_label = completion_kind_label(value.get("kind").and_then(|v| v.as_i64()));
    let text_edit = value.get("textEdit").filter(|v| v.is_object());
    let edit_range = text_edit
        .and_then(parse_edit_range)
        .or(defaults.edit_range);
    let text_edit_new = text_edit.and_then(|te| te.get("newText")).and_then(|v| v.as_str());
    let insert_text = if let Some(text) = text_edit_new {
        text.to_string()
    } else if let Some(text) = value.get("insertText").and_then(|v| v.as_str()) {
        text.to_string()
    } else {
        label.clone()
    };
    let format = value
        .get("insertTextFormat")
        .and_then(|v| v.as_i64())
        .or(defaults.insert_text_format);
    let is_snippet = format == Some(2);
    let filter_text = value
        .get("filterText")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    let sort_text = value
        .get("sortText")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    let documentation = parse_completion_documentation(value.get("documentation"));
    let deprecated = value.get("deprecated").and_then(|v| v.as_bool()) == Some(true)
        || value
            .get("tags")
            .and_then(|v| v.as_array())
            .is_some_and(|tags| tags.iter().any(|tag| tag.as_i64() == Some(1)));
    let preselect = value.get("preselect").and_then(|v| v.as_bool()) == Some(true);
    Some(CompletionEntry {
        label,
        detail,
        kind_label,
        insert_text,
        is_snippet,
        filter_text,
        sort_text,
        edit_range,
        documentation,
        deprecated,
        preselect,
    })
}

const MAX_COMPLETIONS: usize = 3000;

/// The entries of a completion response, the raw items they came from (for resolving), and
/// whether the list is partial and must be requested again as the user types.
fn parse_completion_list(result: &Json) -> (Vec<CompletionEntry>, Vec<Json>, bool) {
    let items: &[Json] = match result {
        Json::Array(items) => items.as_slice(),
        Json::Object(_) => result.get("items").and_then(|v| v.as_array()).map_or(&[], |v| v),
        _ => &[],
    };
    let defaults = CompletionDefaults::from_list(result);
    let (entries, raw) = items
        .iter()
        .filter_map(|item| Some((parse_completion_item(item, defaults)?, item.clone())))
        .take(MAX_COMPLETIONS)
        .unzip();
    let partial = result.get("isIncomplete").and_then(|v| v.as_bool()) == Some(true);
    (entries, raw, partial || items.len() > MAX_COMPLETIONS)
}

#[cfg(test)]
fn parse_completion_result(result: &Json) -> Vec<CompletionEntry> {
    parse_completion_list(result).0
}

fn parse_text_edit(value: &Json) -> Option<TextEdit> {
    if !value.is_object() {
        return None;
    }
    let range = parse_range(value.get("range")?)?;
    let new_text = value
        .get("newText")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    Some(TextEdit { range, new_text })
}

fn add_document_edits(
    root: &Path,
    groups: &mut Vec<FileEdits>,
    uri: &str,
    edits_value: &Json,
) {
    let Some(rel) = rel_from_uri(root, uri) else {
        return;
    };
    let Some(items) = edits_value.as_array() else {
        return;
    };
    let mut parsed: Vec<TextEdit> = Vec::new();
    for item in items {
        if let Some(edit) = parse_text_edit(item) {
            if !parsed.contains(&edit) {
                parsed.push(edit);
            }
        }
    }
    if parsed.is_empty() {
        return;
    }
    if let Some(group) = groups.iter_mut().find(|g| g.rel == rel) {
        for edit in parsed {
            if !group.edits.contains(&edit) {
                group.edits.push(edit);
            }
        }
    } else {
        groups.push(FileEdits {
            rel,
            edits: parsed,
        });
    }
}

fn parse_workspace_edit(root: &Path, edit: &Json) -> Vec<FileEdits> {
    if !edit.is_object() {
        return Vec::new();
    }
    let mut groups: Vec<FileEdits> = Vec::new();
    if let Some(changes) = edit.get("changes").and_then(|v| v.as_object()) {
        for (uri, edits_value) in changes {
            add_document_edits(root, &mut groups, uri.as_str(), edits_value);
        }
    }
    if let Some(document_changes) = edit.get("documentChanges").and_then(|v| v.as_array()) {
        for item in document_changes {
            let Some(uri) = item
                .get("textDocument")
                .and_then(|td| td.get("uri"))
                .and_then(|u| u.as_str())
            else {
                continue;
            };
            let Some(edits_value) = item.get("edits") else {
                continue;
            };
            add_document_edits(root, &mut groups, uri, edits_value);
        }
    }
    groups
}

fn merge_file_edits(dst: &mut Vec<FileEdits>, src: Vec<FileEdits>) {
    for file in src {
        if let Some(group) = dst.iter_mut().find(|g| g.rel == file.rel) {
            for edit in file.edits {
                if !group.edits.contains(&edit) {
                    group.edits.push(edit);
                }
            }
        } else {
            dst.push(file);
        }
    }
}

#[derive(Debug)]
struct ParsedCodeAction {
    action: CodeAction,
    data: Option<Json>,
    raw: Json,
}

fn parse_code_action(root: &Path, value: &Json) -> Option<ParsedCodeAction> {
    if !value.is_object() {
        return None;
    }
    if let Some(disabled) = value.get("disabled") {
        if !disabled.is_null() && disabled.as_bool() != Some(false) {
            return None;
        }
    }
    let title = value
        .get("title")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let kind = value
        .get("kind")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    let preferred = value
        .get("isPreferred")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let edits = value
        .get("edit")
        .filter(|v| !v.is_null())
        .map(|edit| parse_workspace_edit(root, edit))
        .unwrap_or_default();
    let data = value.get("data").filter(|v| !v.is_null()).cloned();
    Some(ParsedCodeAction {
        action: CodeAction {
            title,
            kind,
            preferred,
            edits,
        },
        data,
        raw: value.clone(),
    })
}

fn parse_code_actions(root: &Path, result: &Json) -> Vec<ParsedCodeAction> {
    let Some(items) = result.as_array() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in items {
        if out.len() >= 60 {
            break;
        }
        if let Some(action) = parse_code_action(root, item) {
            out.push(action);
        }
    }
    out
}

/// Popovers render Markdown, so plain text has its punctuation escaped and its line breaks kept.
fn plain_to_markdown(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 16);
    let mut lines = text.lines().peekable();
    while let Some(line) = lines.next() {
        let content = line.trim_start();
        out.extend(std::iter::repeat_n('\u{a0}', if content.is_empty() { 0 } else { line.len() - content.len() }));
        for ch in content.trim_end().chars() {
            if ch.is_ascii_punctuation() {
                out.push('\\');
            }
            out.push(ch);
        }
        if let Some(next) = lines.peek() {
            if !content.is_empty() && !next.trim().is_empty() {
                out.push('\\');
            }
            out.push('\n');
        }
    }
    out
}

/// The text of a MarkupContent value as Markdown.
fn markup_text(value: &Json) -> Option<String> {
    let text = value.get("value").and_then(|v| v.as_str())?;
    let plain = value.get("kind").and_then(|v| v.as_str()) == Some("plaintext");
    Some(if plain { plain_to_markdown(text) } else { text.to_string() })
}

fn collect_hover_parts(value: &Json, parts: &mut Vec<String>) {
    match value {
        Json::String(text) => {
            if !text.is_empty() {
                parts.push(text.clone());
            }
        }
        Json::Array(items) => {
            for item in items {
                collect_hover_parts(item, parts);
            }
        }
        Json::Object(_) => {
            if value.get("kind").and_then(|v| v.as_str()).is_some() {
                // MarkupContent: { kind, value }
                if let Some(text) = markup_text(value) {
                    if !text.is_empty() {
                        parts.push(text);
                    }
                }
            } else if let Some(language) = value.get("language").and_then(|v| v.as_str()) {
                // MarkedString with language: fenced code block
                if let Some(code) = value.get("value").and_then(|v| v.as_str()) {
                    if !code.is_empty() {
                        parts.push(format!("```{}\n{}\n```", language, code));
                    }
                }
            } else if let Some(text) = value.get("value").and_then(|v| v.as_str()) {
                if !text.is_empty() {
                    parts.push(text.to_string());
                }
            }
        }
        _ => {}
    }
}

fn parse_hover_result(result: &Json) -> Option<Hover> {
    if result.is_null() || !result.is_object() {
        return None;
    }
    let contents = result.get("contents")?;
    let mut parts = Vec::new();
    collect_hover_parts(contents, &mut parts);
    if parts.is_empty() {
        return None;
    }
    let markdown = parts.join("\n\n");
    if markdown.is_empty() {
        return None;
    }
    let range = result.get("range").and_then(parse_range);
    Some(Hover { markdown, range })
}

fn parse_prepare_rename_result(result: &Json) -> Option<RenameTarget> {
    if !result.is_object() {
        return None;
    }
    if let Some(range_value) = result.get("range") {
        let range = parse_range(range_value)?;
        let placeholder = result
            .get("placeholder")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        return Some(RenameTarget {
            range,
            placeholder,
            default_behavior: false,
        });
    }
    if result.get("defaultBehavior").and_then(|v| v.as_bool()) == Some(true) {
        return Some(RenameTarget {
            range: Range {
                start: Position { line: 0, character: 0 },
                end: Position { line: 0, character: 0 },
            },
            placeholder: String::new(),
            default_behavior: true,
        });
    }
    let range = parse_range(result)?;
    Some(RenameTarget {
        range,
        placeholder: String::new(),
        default_behavior: false,
    })
}

fn parse_formatting_result(result: &Json) -> Vec<TextEdit> {
    let Some(items) = result.as_array() else {
        return Vec::new();
    };
    let mut edits = Vec::new();
    for item in items {
        if edits.len() >= 10_000 {
            break;
        }
        if let Some(edit) = parse_text_edit(item) {
            if !edits.contains(&edit) {
                edits.push(edit);
            }
        }
    }
    edits
}

fn parse_rename_result(root: &Path, result: &Json) -> Vec<FileEdits> {
    if result.is_null() {
        return Vec::new();
    }
    parse_workspace_edit(root, result)
}

fn parse_location_value(root: &Path, value: &Json) -> Option<Location> {
    if !value.is_object() {
        return None;
    }
    if let Some(uri) = value.get("targetUri").and_then(|v| v.as_str()) {
        let rel = rel_from_uri(root, uri)?;
        let range = value
            .get("targetSelectionRange")
            .or_else(|| value.get("targetRange"))
            .and_then(parse_range)?;
        return Some(Location { rel, range });
    }
    let uri = value.get("uri").and_then(|v| v.as_str())?;
    let rel = rel_from_uri(root, uri)?;
    let range = parse_range(value.get("range")?)?;
    Some(Location { rel, range })
}

fn json_pos(value: &Json) -> (u32, u32) {
    let line = value
        .get("line")
        .and_then(|v| v.as_i64())
        .unwrap_or(0)
        .max(0) as u32;
    let character = value
        .get("character")
        .and_then(|v| v.as_i64())
        .unwrap_or(0)
        .max(0) as u32;
    (line, character)
}

fn parse_document_symbols_result(result: &Json) -> Vec<DocumentSymbolEntry> {
    fn walk(items: &[Json], out: &mut Vec<DocumentSymbolEntry>, depth: usize) {
        if depth > 8 || out.len() >= 4000 {
            return;
        }
        for item in items {
            if out.len() >= 4000 {
                return;
            }
            let Some(name) = item.get("name").and_then(|v| v.as_str()) else {
                continue;
            };
            let kind = item
                .get("kind")
                .and_then(|v| v.as_i64())
                .unwrap_or(0)
                .clamp(0, 25) as u32;
            let range = item
                .get("selectionRange")
                .or_else(|| item.get("range"))
                .or_else(|| {
                    item.get("location")
                        .and_then(|loc| loc.get("range"))
                });
            let (line, character) = range
                .and_then(|r| r.get("start"))
                .map(json_pos)
                .unwrap_or((0, 0));
            if !name.trim().is_empty() {
                out.push(DocumentSymbolEntry {
                    name: name.to_string(),
                    kind,
                    line,
                    character,
                });
            }
            if let Some(children) = item.get("children").and_then(|v| v.as_array()) {
                walk(children, out, depth + 1);
            }
        }
    }
    let mut out = Vec::new();
    if let Some(items) = result.as_array() {
        walk(items, &mut out, 0);
    }
    out
}

fn parse_workspace_symbols_result(root: &Path, result: &Json) -> Vec<WorkspaceSymbolEntry> {
    let Some(items) = result.as_array() else {
        return Vec::new();
    };
    let mut out: Vec<WorkspaceSymbolEntry> = Vec::new();
    for item in items {
        if out.len() >= 5000 {
            break;
        }
        let Some(name) = item.get("name").and_then(|v| v.as_str()) else {
            continue;
        };
        if name.trim().is_empty() {
            continue;
        }
        let location = item.get("location");
        let uri = location
            .and_then(|loc| loc.get("uri"))
            .and_then(|v| v.as_str())
            .or_else(|| item.get("uri").and_then(|v| v.as_str()));
        let Some(rel) = uri.and_then(|uri| rel_from_uri(root, uri)) else {
            continue;
        };
        let range = location
            .and_then(|loc| loc.get("range"))
            .or_else(|| item.get("range"));
        let (line, character) = range
            .and_then(|r| r.get("start"))
            .map(json_pos)
            .unwrap_or((0, 0));
        let kind = item
            .get("kind")
            .and_then(|v| v.as_i64())
            .unwrap_or(0)
            .clamp(0, 25) as u32;
        out.push(WorkspaceSymbolEntry {
            rel,
            name: name.to_string(),
            kind,
            line,
            character,
        });
    }
    out
}

fn parse_locations_result(root: &Path, result: &Json) -> Vec<Location> {
    let mut out = Vec::new();
    let mut push = |loc: Location| {
        if out.len() < 500 && !out.contains(&loc) {
            out.push(loc);
        }
    };
    if let Some(items) = result.as_array() {
        for item in items {
            if let Some(loc) = parse_location_value(root, item) {
                push(loc);
            }
        }
    } else if let Some(loc) = parse_location_value(root, result) {
        push(loc);
    }
    out
}

fn json_error_message(value: &Json) -> String {
    if let Some(message) = value.get("message").and_then(|v| v.as_str()) {
        return message.to_string();
    }
    if let Some(message) = value.as_str() {
        return message.to_string();
    }
    json_to_string(value)
}

fn position_json(pos: Position) -> Json {
    jobj(vec![
        ("line", jint(pos.line as i64)),
        ("character", jint(pos.character as i64)),
    ])
}

fn range_json(range: &Range) -> Json {
    jobj(vec![
        ("start", position_json(range.start)),
        ("end", position_json(range.end)),
    ])
}

fn severity_number(severity: Severity) -> i64 {
    match severity {
        Severity::Error => 1,
        Severity::Warning => 2,
        Severity::Information => 3,
        Severity::Hint => 4,
    }
}

fn diagnostic_json(diagnostic: &Diagnostic) -> Json {
    let mut pairs = vec![
        ("range", range_json(&diagnostic.range)),
        ("severity", jint(severity_number(diagnostic.severity))),
        ("source", jstr(&diagnostic.source)),
        ("message", jstr(&diagnostic.message)),
    ];
    if let Some(code) = &diagnostic.code {
        pairs.push(("code", jstr(code)));
    }
    jobj(pairs)
}

fn did_open_notification(uri: &str, language: &str, version: i64, text: &str) -> Json {
    make_notification(
        "textDocument/didOpen",
        jobj(vec![(
            "textDocument",
            jobj(vec![
                ("uri", jstr(uri)),
                ("languageId", jstr(language)),
                ("version", jint(version)),
                ("text", jstr(text)),
            ]),
        )]),
    )
}

fn did_change_notification(uri: &str, version: i64, text: &str) -> Json {
    make_notification(
        "textDocument/didChange",
        jobj(vec![
            (
                "textDocument",
                jobj(vec![("uri", jstr(uri)), ("version", jint(version))]),
            ),
            (
                "contentChanges",
                Json::Array(vec![jobj(vec![("text", jstr(text))])]),
            ),
        ]),
    )
}

fn did_save_notification(uri: &str, text: Option<&str>) -> Json {
    let mut pairs = vec![(
        "textDocument",
        jobj(vec![("uri", jstr(uri))]),
    )];
    if let Some(text) = text {
        pairs.push(("text", jstr(text)));
    }
    make_notification("textDocument/didSave", jobj(pairs))
}

fn did_close_notification(uri: &str) -> Json {
    make_notification(
        "textDocument/didClose",
        jobj(vec![(
            "textDocument",
            jobj(vec![("uri", jstr(uri))]),
        )]),
    )
}

// ---------------------------------------------------------------------------
// Manager
// ---------------------------------------------------------------------------

struct Document {
    language: String,
    version: i64,
    #[allow(dead_code)]
    text: String,
    /// Server spawn generation this document was last opened/changed on.
    synced_generation: Option<u64>,
}

enum Pending {
    ResolveCompletion {
        token: u64,
    },
    Completion {
        token: u64,
        language: String,
        rel: String,
    },
    CodeActions {
        token: u64,
        language: String,
        rel: String,
    },
    Resolve {
        group_id: u64,
        index: usize,
    },
    Hover {
        token: u64,
        language: String,
        rel: String,
    },
    PrepareRename {
        token: u64,
        language: String,
        rel: String,
    },
    Rename {
        token: u64,
        language: String,
        rel: String,
    },
    Formatting {
        token: u64,
        language: String,
        rel: String,
    },
    Definition {
        token: u64,
        language: String,
        rel: String,
    },
    References {
        token: u64,
        language: String,
        rel: String,
    },
    DocumentSymbols {
        token: u64,
        language: String,
        rel: String,
    },
    WorkspaceSymbols {
        token: u64,
        language: String,
    },
}

struct ResolveGroup {
    token: u64,
    language: String,
    rel: String,
    actions: Vec<CodeAction>,
    remaining: usize,
}

struct Server {
    child: Child,
    command: String,
    generation: u64,
    stdin: Arc<Mutex<ChildStdin>>,
    initialized: bool,
    init_failed: bool,
    supports_rename: bool,
    supports_prepare_rename: bool,
    reader_dead: Arc<AtomicBool>,
    next_id: i64,
    pending: HashMap<i64, Pending>,
    queued: Vec<Json>,
    resolve_groups: HashMap<u64, ResolveGroup>,
    next_group: u64,
    supports_completion_resolve: bool,
    /// The latest completion request's token and raw items.
    completions: (u64, Vec<Json>),
}

impl Server {
    fn alloc_id(&mut self) -> i64 {
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        id
    }

    fn send_or_queue(&mut self, notification: Json) -> bool {
        if self.initialized && !self.init_failed {
            send_json(&self.stdin, &notification)
        } else if self.init_failed {
            false
        } else {
            self.queued.push(notification);
            true
        }
    }
}

struct Incoming {
    language: String,
    generation: u64,
    message: Json,
}

pub struct LspManager {
    root: PathBuf,
    root_uri: String,
    waker: Arc<Mutex<Option<Waker>>>,
    enabled: bool,
    servers: HashMap<String, Server>,
    unavailable: HashSet<String>,
    documents: HashMap<String, Document>,
    overrides: HashMap<String, (String, Vec<String>)>,
    next_generation: u64,
    inbox: Arc<Mutex<VecDeque<Incoming>>>,
    events: Vec<Event>,
}

impl LspManager {
    pub fn new(root: PathBuf) -> LspManager {
        let root = crate::paths::canonicalize(&root);
        let root_uri = path_to_uri(&root);
        LspManager {
            root,
            root_uri,
            waker: Arc::new(Mutex::new(None)),
            enabled: true,
            servers: HashMap::new(),
            unavailable: HashSet::new(),
            documents: HashMap::new(),
            overrides: HashMap::new(),
            next_generation: 1,
            inbox: Arc::new(Mutex::new(VecDeque::new())),
            events: Vec::new(),
        }
    }

    pub fn set_waker(&mut self, waker: Waker) {
        let mut guard = match self.waker.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        *guard = Some(waker);
    }

    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
    }

    /// Lets a language whose server crashed or was missing be started again.
    pub fn restart(&mut self, language: &str) {
        self.unavailable.remove(language);
        if let Some(mut server) = self.servers.remove(language) {
            let _ = server.child.kill();
            let _ = server.child.wait();
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    pub fn is_ready(&self, language: &str) -> bool {
        match self.servers.get(language) {
            Some(server) => server.initialized && !server.init_failed,
            None => false,
        }
    }

    pub fn set_server_override(&mut self, language: &str, program: String, args: Vec<String>) {
        self.overrides
            .insert(language.to_string(), (program, args));
        self.unavailable.remove(language);
        if let Some(mut server) = self.servers.remove(language) {
            let _ = server.child.kill();
            let _ = server.child.wait();
        }
    }

    pub fn language_for_rel(rel: &str) -> Option<&'static str> {
        let ext = Path::new(rel).extension()?.to_str()?.to_ascii_lowercase();
        match ext.as_str() {
            "rs" => Some("rust"),
            "py" => Some("python"),
            "go" => Some("go"),
            "c" | "h" => Some("c"),
            "cc" | "cpp" | "cxx" | "hpp" | "hh" => Some("cpp"),
            "js" | "mjs" | "cjs" => Some("javascript"),
            "jsx" => Some("javascriptreact"),
            "ts" => Some("typescript"),
            "tsx" => Some("typescriptreact"),
            "java" => Some("java"),
            "kt" | "kts" => Some("kotlin"),
            _ => None,
        }
    }

    fn command_for(&self, language: &str) -> (String, Vec<String>) {
        if let Some((program, args)) = self.overrides.get(language) {
            return (program.clone(), args.clone());
        }
        let env_key = match language {
            "rust" => Some("TINTA_LSP_RUST"),
            "c" | "cpp" => Some("TINTA_LSP_CLANGD"),
            "python" => Some("TINTA_LSP_PYTHON"),
            "javascript" | "javascriptreact" | "typescript" | "typescriptreact" => {
                Some("TINTA_LSP_TYPESCRIPT")
            }
            "go" => Some("TINTA_LSP_GO"),
            "java" => Some("TINTA_LSP_JAVA"),
            "kotlin" => Some("TINTA_LSP_KOTLIN"),
            _ => None,
        };
        if let Some(key) = env_key {
            if let Ok(value) = std::env::var(key) {
                let mut parts = value.split_whitespace();
                if let Some(program) = parts.next() {
                    return (
                        program.to_string(),
                        parts.map(|s| s.to_string()).collect(),
                    );
                }
            }
        }
        match language {
            "rust" => ("rust-analyzer".to_string(), Vec::new()),
            "c" | "cpp" => ("clangd".to_string(), Vec::new()),
            "python" => (
                "pyright-langserver".to_string(),
                vec!["--stdio".to_string()],
            ),
            "javascript" | "javascriptreact" | "typescript" | "typescriptreact" => (
                "typescript-language-server".to_string(),
                vec!["--stdio".to_string()],
            ),
            "go" => ("gopls".to_string(), Vec::new()),
            "java" => ("jdtls".to_string(), Vec::new()),
            "kotlin" => ("kotlin-language-server".to_string(), Vec::new()),
            other => (other.to_string(), Vec::new()),
        }
    }

    fn initialize_params(&self) -> Json {
        let root_path = self.root.to_string_lossy().into_owned();
        let root_name = self
            .root
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| root_path.clone());
        jobj(vec![
            ("processId", Json::Null),
            (
                "clientInfo",
                jobj(vec![
                    ("name", jstr("Tinta")),
                    ("version", jstr("0.1.0")),
                ]),
            ),
            ("rootUri", jstr(&self.root_uri)),
            ("rootPath", jstr(root_path)),
            (
                "workspaceFolders",
                Json::Array(vec![jobj(vec![
                    ("uri", jstr(&self.root_uri)),
                    ("name", jstr(root_name)),
                ])]),
            ),
            (
                "capabilities",
                jobj(vec![
                    (
                        "workspace",
                        jobj(vec![
                            ("workspaceFolders", Json::Bool(true)),
                            ("configuration", Json::Bool(true)),
                        ]),
                    ),
                    (
                        "textDocument",
                        jobj(vec![
                            (
                                "synchronization",
                                jobj(vec![
                                    ("dynamicRegistration", Json::Bool(false)),
                                    ("didSave", Json::Bool(true)),
                                ]),
                            ),
                            (
                                "completion",
                                jobj(vec![
                                    (
                                        "completionItem",
                                        jobj(vec![
                                            ("snippetSupport", Json::Bool(true)),
                                            (
                                                "documentationFormat",
                                                Json::Array(vec![
                                                    jstr("markdown"),
                                                    jstr("plaintext"),
                                                ]),
                                            ),
                                            (
                                                "resolveSupport",
                                                jobj(vec![(
                                                    "properties",
                                                    Json::Array(vec![
                                                        jstr("documentation"),
                                                        jstr("detail"),
                                                    ]),
                                                )]),
                                            ),
                                        ]),
                                    ),
                                    ("contextSupport", Json::Bool(true)),
                                ]),
                            ),
                            (
                                "hover",
                                jobj(vec![(
                                    "contentFormat",
                                    Json::Array(vec![jstr("markdown"), jstr("plaintext")]),
                                )]),
                            ),
                            (
                                "formatting",
                                jobj(vec![("dynamicRegistration", Json::Bool(false))]),
                            ),
                            (
                                "publishDiagnostics",
                                jobj(vec![
                                    ("relatedInformation", Json::Bool(false)),
                                    ("versionSupport", Json::Bool(true)),
                                ]),
                            ),
                            (
                                "codeAction",
                                jobj(vec![
                                    (
                                        "codeActionLiteralSupport",
                                        jobj(vec![(
                                            "codeActionKind",
                                            jobj(vec![(
                                                "valueSet",
                                                Json::Array(vec![
                                                    jstr("quickfix"),
                                                    jstr("refactor"),
                                                    jstr("source"),
                                                ]),
                                            )]),
                                        )]),
                                    ),
                                    ("isPreferredSupport", Json::Bool(true)),
                                    ("dataSupport", Json::Bool(true)),
                                    (
                                        "resolveSupport",
                                        jobj(vec![(
                                            "properties",
                                            Json::Array(vec![jstr("edit")]),
                                        )]),
                                    ),
                                ]),
                            ),
                        ]),
                    ),
                    (
                        "general",
                        jobj(vec![(
                            "positionEncodings",
                            Json::Array(vec![jstr("utf-16")]),
                        )]),
                    ),
                ]),
            ),
        ])
    }

    fn spawn_server(&mut self, language: &str) -> bool {
        // Servers load code from the project, so they wait until it is trusted.
        if self.unavailable.contains(language) || !crate::trust::is_trusted(&self.root) {
            return false;
        }
        let (program, args) = self.command_for(language);
        let mut command = crate::proc::command(&program);
        command
            .args(&args)
            .current_dir(&self.root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(err) => {
                self.unavailable.insert(language.to_string());
                self.events.push(Event::ServerUnavailable {
                    language: language.to_string(),
                    command: program,
                    message: err.to_string(),
                });
                return false;
            }
        };
        let (stdin, stdout) = match (child.stdin.take(), child.stdout.take()) {
            (Some(stdin), Some(stdout)) => (stdin, stdout),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                self.unavailable.insert(language.to_string());
                self.events.push(Event::ServerUnavailable {
                    language: language.to_string(),
                    command: program,
                    message: "server did not expose stdio pipes".into(),
                });
                return false;
            }
        };
        let stdin = Arc::new(Mutex::new(stdin));
        let inbox = Arc::clone(&self.inbox);
        let waker = Arc::clone(&self.waker);
        let reader_stdin = Arc::clone(&stdin);
        let reader_language = language.to_string();
        let reader_dead = Arc::new(AtomicBool::new(false));
        let reader_dead_thread = Arc::clone(&reader_dead);
        let generation = self.next_generation;
        self.next_generation = self.next_generation.wrapping_add(1).max(1);
        thread::spawn(move || {
            reader_loop(
                stdout,
                reader_stdin,
                inbox,
                waker,
                reader_language,
                generation,
                reader_dead_thread,
            )
        });

        let mut server = Server {
            child,
            command: program,
            generation,
            stdin,
            initialized: false,
            init_failed: false,
            supports_rename: false,
            supports_prepare_rename: false,
            supports_completion_resolve: false,
            completions: (0, Vec::new()),
            reader_dead,
            next_id: 2,
            pending: HashMap::new(),
            queued: Vec::new(),
            resolve_groups: HashMap::new(),
            next_group: 1,
        };
        let init_request = make_request(1, "initialize", self.initialize_params());
        if !send_json(&server.stdin, &init_request) {
            let _ = server.child.kill();
            let _ = server.child.wait();
            self.unavailable.insert(language.to_string());
            self.events.push(Event::ServerError {
                language: language.to_string(),
                message: "failed to write initialize request".into(),
            });
            return false;
        }
        self.servers.insert(language.to_string(), server);
        true
    }

    pub fn open_document(&mut self, rel: &str, text: &str) -> bool {
        let Some(language) = Self::language_for_rel(rel) else {
            return false;
        };
        if !self.enabled || self.unavailable.contains(language) {
            return false;
        }
        if self.servers.get(language).is_some_and(|server| server.init_failed) {
            self.servers.remove(language);
        }
        if !self.servers.contains_key(language) && !self.spawn_server(language) {
            return false;
        }
        let uri = rel_to_uri(&self.root, rel);
        let server_generation = self.servers.get(language).map(|s| s.generation);
        let already_open = server_generation.is_some()
            && self
                .documents
                .get(rel)
                .is_some_and(|d| d.synced_generation == server_generation);
        let version = if let Some(doc) = self.documents.get_mut(rel) {
            doc.language = language.to_string();
            doc.version = if already_open { doc.version.saturating_add(1) } else { 1 };
            doc.text = text.to_string();
            doc.version
        } else {
            self.documents.insert(
                rel.to_string(),
                Document {
                    language: language.to_string(),
                    version: 1,
                    text: text.to_string(),
                    synced_generation: None,
                },
            );
            1
        };
        let notification = if already_open {
            did_change_notification(&uri, version, text)
        } else {
            did_open_notification(&uri, language, version, text)
        };
        let sent = match self.servers.get_mut(language) {
            Some(server) => server.send_or_queue(notification),
            None => false,
        };
        if sent {
            if let Some(doc) = self.documents.get_mut(rel) {
                doc.synced_generation = server_generation;
            }
        } else {
            self.events.push(Event::ServerError {
                language: language.to_string(),
                message: "failed to send document notification".into(),
            });
        }
        sent
    }

    pub fn change_document(&mut self, rel: &str, text: &str) -> bool {
        let Some(doc) = self.documents.get(rel) else {
            return false;
        };
        let language = doc.language.clone();
        let Some(server) = self.servers.get_mut(&language) else {
            return false;
        };
        let generation = server.generation;
        let already_open = self
            .documents
            .get(rel)
            .is_some_and(|d| d.synced_generation == Some(generation));
        let Some(doc) = self.documents.get_mut(rel) else {
            return false;
        };
        doc.version = if already_open { doc.version.saturating_add(1) } else { 1 };
        doc.text = text.to_string();
        let version = doc.version;
        let uri = rel_to_uri(&self.root, rel);
        let notification = if already_open {
            did_change_notification(&uri, version, text)
        } else {
            did_open_notification(&uri, &doc.language, version, text)
        };
        let sent = server.send_or_queue(notification);
        if sent {
            doc.synced_generation = Some(generation);
        } else {
            self.events.push(Event::ServerError {
                language,
                message: "failed to send document change".into(),
            });
        }
        sent
    }

    pub fn save_document(&mut self, rel: &str, text: Option<&str>) -> bool {
        let Some(doc) = self.documents.get(rel) else {
            return false;
        };
        let language = doc.language.clone();
        if !self.servers.contains_key(&language) {
            return false;
        }
        if let Some(text) = text {
            if let Some(doc) = self.documents.get_mut(rel) {
                doc.text = text.to_string();
            }
        }
        let uri = rel_to_uri(&self.root, rel);
        let notification = did_save_notification(&uri, text);
        let sent = match self.servers.get_mut(&language) {
            Some(server) => server.send_or_queue(notification),
            None => false,
        };
        if !sent {
            self.events.push(Event::ServerError {
                language,
                message: "failed to send didSave".into(),
            });
        }
        sent
    }

    pub fn close_document(&mut self, rel: &str) {
        let Some(doc) = self.documents.remove(rel) else {
            return;
        };
        let uri = rel_to_uri(&self.root, rel);
        let notification = did_close_notification(&uri);
        if let Some(server) = self.servers.get_mut(&doc.language) {
            let _ = server.send_or_queue(notification);
        }
    }

    pub fn request_completion(
        &mut self,
        rel: &str,
        text: &str,
        byte: usize,
        token: u64,
    ) -> bool {
        let language = match self.documents.get(rel) {
            Some(doc) => doc.language.clone(),
            None => match Self::language_for_rel(rel) {
                Some(language) => language.to_string(),
                None => return false,
            },
        };
        if !self.is_ready(&language) {
            return false;
        }
        let pos = byte_to_position(text, byte);
        let uri = rel_to_uri(&self.root, rel);
        let params = jobj(vec![
            (
                "textDocument",
                jobj(vec![("uri", jstr(uri))]),
            ),
            ("position", position_json(pos)),
            (
                "context",
                jobj(vec![("triggerKind", jint(1))]),
            ),
        ]);
        let Some(server) = self.servers.get_mut(&language) else {
            return false;
        };
        let id = server.alloc_id();
        let request = make_request(id, "textDocument/completion", params);
        if !send_json(&server.stdin, &request) {
            return false;
        }
        server.pending.insert(
            id,
            Pending::Completion {
                token,
                language,
                rel: rel.to_string(),
            },
        );
        true
    }

    /// Fetches the details of one entry of the completion list requested with `list`.
    pub fn request_completion_resolve(&mut self, rel: &str, list: u64, index: usize, token: u64) -> bool {
        let Some(language) = self.documents.get(rel).map(|doc| doc.language.clone()) else {
            return false;
        };
        let Some(server) = self.servers.get_mut(&language) else {
            return false;
        };
        if server.completions.0 != list {
            return false;
        }
        let Some(item) = server.completions.1.get(index).cloned() else {
            return false;
        };
        let id = server.alloc_id();
        if !send_json(&server.stdin, &make_request(id, "completionItem/resolve", item)) {
            return false;
        }
        server.pending.insert(id, Pending::ResolveCompletion { token });
        true
    }

    pub fn request_code_actions(
        &mut self,
        rel: &str,
        text: &str,
        byte_range: (usize, usize),
        diagnostics: &[Diagnostic],
        token: u64,
    ) -> bool {
        let language = match self.documents.get(rel) {
            Some(doc) => doc.language.clone(),
            None => match Self::language_for_rel(rel) {
                Some(language) => language.to_string(),
                None => return false,
            },
        };
        if !self.is_ready(&language) {
            return false;
        }
        let (start_byte, end_byte) = if byte_range.0 <= byte_range.1 {
            (byte_range.0, byte_range.1)
        } else {
            (byte_range.1, byte_range.0)
        };
        let start = byte_to_position(text, start_byte);
        let end = byte_to_position(text, end_byte);
        let uri = rel_to_uri(&self.root, rel);
        let params = jobj(vec![
            ("textDocument", jobj(vec![("uri", jstr(uri))])),
            ("range", range_json(&Range { start, end })),
            (
                "context",
                jobj(vec![(
                    "diagnostics",
                    Json::Array(diagnostics.iter().map(diagnostic_json).collect()),
                )]),
            ),
        ]);
        let Some(server) = self.servers.get_mut(&language) else {
            return false;
        };
        let id = server.alloc_id();
        let request = make_request(id, "textDocument/codeAction", params);
        if !send_json(&server.stdin, &request) {
            return false;
        }
        server.pending.insert(
            id,
            Pending::CodeActions {
                token,
                language,
                rel: rel.to_string(),
            },
        );
        true
    }

    /// Requests source-organize-imports code actions for the whole document.
    pub fn request_organize_imports(&mut self, rel: &str, text: &str, token: u64) -> bool {
        self.request_source_actions(rel, text, token, &["source.organizeImports"])
    }

    /// Requests server source actions limited to the given kinds (e.g. `["source"]` for all).
    pub fn request_source_actions(
        &mut self,
        rel: &str,
        text: &str,
        token: u64,
        only: &[&str],
    ) -> bool {
        let language = match self.documents.get(rel) {
            Some(doc) => doc.language.clone(),
            None => match Self::language_for_rel(rel) {
                Some(language) => language.to_string(),
                None => return false,
            },
        };
        if !self.is_ready(&language) {
            return false;
        }
        let uri = rel_to_uri(&self.root, rel);
        let range = Range {
            start: Position { line: 0, character: 0 },
            end: byte_to_position(text, text.len()),
        };
        let params = jobj(vec![
            ("textDocument", jobj(vec![("uri", jstr(uri))])),
            ("range", range_json(&range)),
            (
                "context",
                jobj(vec![
                    ("diagnostics", Json::Array(Vec::new())),
                    (
                        "only",
                        Json::Array(only.iter().map(|kind| jstr(*kind)).collect()),
                    ),
                ]),
            ),
        ]);
        let Some(server) = self.servers.get_mut(&language) else {
            return false;
        };
        let id = server.alloc_id();
        let request = make_request(id, "textDocument/codeAction", params);
        if !send_json(&server.stdin, &request) {
            return false;
        }
        server.pending.insert(
            id,
            Pending::CodeActions {
                token,
                language,
                rel: rel.to_string(),
            },
        );
        true
    }

    pub fn request_hover(
        &mut self,
        rel: &str,
        text: &str,
        byte: usize,
        token: u64,
    ) -> bool {
        let language = match self.documents.get(rel) {
            Some(doc) => doc.language.clone(),
            None => match Self::language_for_rel(rel) {
                Some(language) => language.to_string(),
                None => return false,
            },
        };
        if !self.is_ready(&language) {
            return false;
        }
        let pos = byte_to_position(text, byte);
        let uri = rel_to_uri(&self.root, rel);
        let params = jobj(vec![
            ("textDocument", jobj(vec![("uri", jstr(uri))])),
            ("position", position_json(pos)),
        ]);
        let Some(server) = self.servers.get_mut(&language) else {
            return false;
        };
        let id = server.alloc_id();
        let request = make_request(id, "textDocument/hover", params);
        if !send_json(&server.stdin, &request) {
            return false;
        }
        server.pending.insert(
            id,
            Pending::Hover {
                token,
                language,
                rel: rel.to_string(),
            },
        );
        true
    }

    /// Whether the ready server for `rel` advertises rename and prepareRename support.
    pub fn rename_support(&self, rel: &str) -> (bool, bool) {
        let language = self
            .documents
            .get(rel)
            .map(|d| d.language.as_str())
            .or_else(|| Self::language_for_rel(rel));
        let Some(server) = language.and_then(|lang| self.servers.get(lang)) else {
            return (false, false);
        };
        if !server.initialized || server.init_failed {
            return (false, false);
        }
        (server.supports_rename, server.supports_prepare_rename)
    }

    pub fn request_prepare_rename(
        &mut self,
        rel: &str,
        text: &str,
        byte: usize,
        token: u64,
    ) -> bool {
        let language = match self.documents.get(rel) {
            Some(doc) => doc.language.clone(),
            None => match Self::language_for_rel(rel) {
                Some(language) => language.to_string(),
                None => return false,
            },
        };
        if !self.is_ready(&language) {
            return false;
        }
        let pos = byte_to_position(text, byte);
        let uri = rel_to_uri(&self.root, rel);
        let params = jobj(vec![
            ("textDocument", jobj(vec![("uri", jstr(uri))])),
            ("position", position_json(pos)),
        ]);
        let Some(server) = self.servers.get_mut(&language) else {
            return false;
        };
        let id = server.alloc_id();
        let request = make_request(id, "textDocument/prepareRename", params);
        if !send_json(&server.stdin, &request) {
            return false;
        }
        server.pending.insert(
            id,
            Pending::PrepareRename {
                token,
                language,
                rel: rel.to_string(),
            },
        );
        true
    }

    pub fn request_rename(
        &mut self,
        rel: &str,
        text: &str,
        byte: usize,
        new_name: &str,
        token: u64,
    ) -> bool {
        let language = match self.documents.get(rel) {
            Some(doc) => doc.language.clone(),
            None => match Self::language_for_rel(rel) {
                Some(language) => language.to_string(),
                None => return false,
            },
        };
        if !self.is_ready(&language) {
            return false;
        }
        let pos = byte_to_position(text, byte);
        let uri = rel_to_uri(&self.root, rel);
        let params = jobj(vec![
            ("textDocument", jobj(vec![("uri", jstr(uri))])),
            ("position", position_json(pos)),
            ("newName", jstr(new_name)),
        ]);
        let Some(server) = self.servers.get_mut(&language) else {
            return false;
        };
        let id = server.alloc_id();
        let request = make_request(id, "textDocument/rename", params);
        if !send_json(&server.stdin, &request) {
            return false;
        }
        server.pending.insert(
            id,
            Pending::Rename {
                token,
                language,
                rel: rel.to_string(),
            },
        );
        true
    }

    /// Requests whole-document formatting for an open document (or a workspace file path known
    /// to a running language server). Returns `false` when no ready server can handle it.
    pub fn request_formatting(
        &mut self,
        rel: &str,
        options: FormattingOptions,
        token: u64,
    ) -> bool {
        let language = match self.documents.get(rel) {
            Some(doc) => doc.language.clone(),
            None => match Self::language_for_rel(rel) {
                Some(language) => language.to_string(),
                None => return false,
            },
        };
        if !self.is_ready(&language) {
            return false;
        }
        let uri = rel_to_uri(&self.root, rel);
        let params = jobj(vec![
            ("textDocument", jobj(vec![("uri", jstr(uri))])),
            (
                "options",
                jobj(vec![
                    ("tabSize", jint(options.tab_size as i64)),
                    ("insertSpaces", Json::Bool(options.insert_spaces)),
                ]),
            ),
        ]);
        let Some(server) = self.servers.get_mut(&language) else {
            return false;
        };
        let id = server.alloc_id();
        let request = make_request(id, "textDocument/formatting", params);
        if !send_json(&server.stdin, &request) {
            return false;
        }
        server.pending.insert(
            id,
            Pending::Formatting {
                token,
                language,
                rel: rel.to_string(),
            },
        );
        true
    }

    fn request_location_method(
        &mut self,
        method: &'static str,
        rel: &str,
        text: &str,
        byte: usize,
        token: u64,
    ) -> bool {
        let language = match self.documents.get(rel) {
            Some(doc) => doc.language.clone(),
            None => match Self::language_for_rel(rel) {
                Some(language) => language.to_string(),
                None => return false,
            },
        };
        if !self.is_ready(&language) {
            return false;
        }
        let pos = byte_to_position(text, byte);
        let uri = rel_to_uri(&self.root, rel);
        let params = jobj(vec![
            ("textDocument", jobj(vec![("uri", jstr(uri))])),
            ("position", position_json(pos)),
        ]);
        let Some(server) = self.servers.get_mut(&language) else {
            return false;
        };
        let id = server.alloc_id();
        let request = make_request(id, method, params);
        if !send_json(&server.stdin, &request) {
            return false;
        }
        server.pending.insert(
            id,
            Pending::Definition {
                token,
                language,
                rel: rel.to_string(),
            },
        );
        true
    }

    /// Requests the definition location(s) at a byte offset.
    pub fn request_definition(
        &mut self,
        rel: &str,
        text: &str,
        byte: usize,
        token: u64,
    ) -> bool {
        self.request_location_method("textDocument/definition", rel, text, byte, token)
    }

    /// Requests the type definition location(s) at a byte offset.
    pub fn request_type_definition(
        &mut self,
        rel: &str,
        text: &str,
        byte: usize,
        token: u64,
    ) -> bool {
        self.request_location_method("textDocument/typeDefinition", rel, text, byte, token)
    }

    /// Requests implementation location(s) at a byte offset.
    pub fn request_implementation(
        &mut self,
        rel: &str,
        text: &str,
        byte: usize,
        token: u64,
    ) -> bool {
        self.request_location_method("textDocument/implementation", rel, text, byte, token)
    }

    /// Requests declaration location(s) at a byte offset.
    pub fn request_declaration(
        &mut self,
        rel: &str,
        text: &str,
        byte: usize,
        token: u64,
    ) -> bool {
        self.request_location_method("textDocument/declaration", rel, text, byte, token)
    }

    /// Requests reference locations at a byte offset, including declarations.
    pub fn request_references(
        &mut self,
        rel: &str,
        text: &str,
        byte: usize,
        token: u64,
    ) -> bool {
        let language = match self.documents.get(rel) {
            Some(doc) => doc.language.clone(),
            None => match Self::language_for_rel(rel) {
                Some(language) => language.to_string(),
                None => return false,
            },
        };
        if !self.is_ready(&language) {
            return false;
        }
        let pos = byte_to_position(text, byte);
        let uri = rel_to_uri(&self.root, rel);
        let params = jobj(vec![
            ("textDocument", jobj(vec![("uri", jstr(uri))])),
            ("position", position_json(pos)),
            ("context", jobj(vec![("includeDeclaration", Json::Bool(true))])),
        ]);
        let Some(server) = self.servers.get_mut(&language) else {
            return false;
        };
        let id = server.alloc_id();
        let request = make_request(id, "textDocument/references", params);
        if !send_json(&server.stdin, &request) {
            return false;
        }
        server.pending.insert(
            id,
            Pending::References {
                token,
                language,
                rel: rel.to_string(),
            },
        );
        true
    }

    /// Requests hierarchical document symbols for a file.
    pub fn request_document_symbols(
        &mut self,
        rel: &str,
        _text: &str,
        token: u64,
    ) -> bool {
        let language = match self.documents.get(rel) {
            Some(doc) => doc.language.clone(),
            None => match Self::language_for_rel(rel) {
                Some(language) => language.to_string(),
                None => return false,
            },
        };
        if !self.is_ready(&language) {
            return false;
        }
        let uri = rel_to_uri(&self.root, rel);
        let params = jobj(vec![("textDocument", jobj(vec![("uri", jstr(uri))]))]);
        let Some(server) = self.servers.get_mut(&language) else {
            return false;
        };
        let id = server.alloc_id();
        let request = make_request(id, "textDocument/documentSymbol", params);
        if !send_json(&server.stdin, &request) {
            return false;
        }
        server.pending.insert(
            id,
            Pending::DocumentSymbols {
                token,
                language,
                rel: rel.to_string(),
            },
        );
        true
    }

    /// Requests workspace symbols from the first ready language server, returning the language
    /// that accepted the request so callers can discard it when that server later fails.
    pub fn request_workspace_symbols(&mut self, query: &str, token: u64) -> Option<String> {
        let language = self
            .servers
            .iter()
            .find(|(_, server)| server.initialized && !server.init_failed)
            .map(|(language, _)| language.clone())?;
        let params = jobj(vec![("query", jstr(query))]);
        let server = self.servers.get_mut(&language)?;
        let id = server.alloc_id();
        let request = make_request(id, "workspace/symbol", params);
        if !send_json(&server.stdin, &request) {
            return None;
        }
        server.pending.insert(
            id,
            Pending::WorkspaceSymbols { token, language: language.clone() },
        );
        Some(language)
    }

    pub fn poll(&mut self) -> Vec<Event> {
        let mut out: Vec<Event> = self.events.drain(..).collect();
        let mut exited: Vec<(String, String, String)> = Vec::new();
        for (language, server) in self.servers.iter_mut() {
            if server.init_failed {
                continue;
            }
            if let Ok(Some(status)) = server.child.try_wait() {
                server.init_failed = true;
                exited.push((language.clone(), server.command.clone(), status.to_string()));
            } else if server.reader_dead.load(Ordering::SeqCst) {
                server.init_failed = true;
                exited.push((
                    language.clone(),
                    server.command.clone(),
                    "protocol reader stopped".to_string(),
                ));
            }
        }
        for (language, command, status) in exited {
            self.unavailable.insert(language.clone());
            if let Some(mut server) = self.servers.remove(&language) {
                // A dead protocol reader usually means a hung/broken server process; make sure
                // it cannot linger after we drop it from the table.
                let _ = server.child.kill();
                let _ = server.child.wait();
            }
            out.push(Event::ServerUnavailable {
                language,
                command,
                message: format!("server exited: {status}"),
            });
        }
        let mut dead_after_error: Vec<String> = Vec::new();
        let incoming: Vec<Incoming> = {
            let mut queue = match self.inbox.lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            queue.drain(..).collect()
        };
        let root = self.root.clone();
        for item in incoming {
            let language = item.language;
            let Some(current_generation) = self.servers.get(&language).map(|s| s.generation) else {
                continue;
            };
            if item.generation != current_generation {
                continue;
            }
            let message = item.message;

            if let Some(method) = message.get("method").and_then(|v| v.as_str()) {
                if method == "textDocument/publishDiagnostics" {
                    if let Some(params) = message.get("params") {
                        if let Some((rel, version, diagnostics)) =
                            parse_diagnostics_notification(&root, params)
                        {
                            // Drop diagnostics for a document version we have already moved past.
                            if let Some(published) = version {
                                if self
                                    .documents
                                    .get(&rel)
                                    .is_some_and(|doc| doc.version > published)
                                {
                                    continue;
                                }
                            }
                            out.push(Event::Diagnostics {
                                language,
                                rel,
                                version,
                                diagnostics,
                            });
                        }
                    }
                }
                continue;
            }

            let Some(id) = message.get("id").and_then(|v| v.as_i64()) else {
                continue;
            };
            let Some(server) = self.servers.get_mut(&language) else {
                continue;
            };

            if id == 1 && !server.initialized && !server.init_failed {
                if let Some(error) = message.get("error").filter(|e| !e.is_null()) {
                    server.init_failed = true;
                    dead_after_error.push(language.clone());
                    out.push(Event::ServerError {
                        language: language.clone(),
                        message: json_error_message(error),
                    });
                    out.push(Event::ServerUnavailable {
                        language: language.clone(),
                        command: server.command.clone(),
                        message: format!("initialize failed: {}", json_error_message(error)),
                    });
                    continue;
                }
                server.initialized = true;
                server.supports_completion_resolve = message
                    .get("result")
                    .and_then(|r| r.get("capabilities"))
                    .and_then(|c| c.get("completionProvider"))
                    .and_then(|c| c.get("resolveProvider"))
                    .and_then(|v| v.as_bool())
                    == Some(true);
                let rename_provider = message
                    .get("result")
                    .and_then(|r| r.get("capabilities"))
                    .and_then(|c| c.get("renameProvider"));
                match rename_provider {
                    Some(Json::Bool(true)) => {
                        server.supports_rename = true;
                    }
                    Some(Json::Object(_)) => {
                        server.supports_rename = true;
                        server.supports_prepare_rename = rename_provider
                            .and_then(|v| v.get("prepareProvider"))
                            .and_then(|v| v.as_bool())
                            == Some(true);
                    }
                    _ => {}
                }
                out.push(Event::Initialized {
                    language: language.clone(),
                });
                let mut write_ok = send_json(
                    &server.stdin,
                    &make_notification("initialized", jobj(vec![])),
                );
                let queued = std::mem::take(&mut server.queued);
                for notification in queued {
                    if !send_json(&server.stdin, &notification) {
                        write_ok = false;
                    }
                }
                if !write_ok {
                    server.init_failed = true;
                    dead_after_error.push(language.clone());
                    out.push(Event::ServerError {
                        language: language.clone(),
                        message: "failed to write to LSP server".into(),
                    });
                }
                continue;
            }

            let Some(pending) = server.pending.remove(&id) else {
                continue;
            };
            let error = message.get("error").filter(|e| !e.is_null());
            match pending {
                Pending::Completion {
                    token,
                    language: pending_language,
                    rel,
                } => {
                    if let Some(error) = error {
                        out.push(Event::CompletionFailed {
                            token,
                            language: pending_language,
                            rel,
                            message: json_error_message(error),
                        });
                    } else {
                        let result = message.get("result").unwrap_or(&Json::Null);
                        let (entries, raw, incomplete) = parse_completion_list(result);
                        server.completions = (token, raw);
                        out.push(Event::Completion {
                            token,
                            language: pending_language,
                            rel,
                            entries,
                            incomplete,
                            resolvable: server.supports_completion_resolve,
                        });
                    }
                }
                Pending::ResolveCompletion { token } => {
                    let entry = match error {
                        Some(_) => None,
                        None => message
                            .get("result")
                            .and_then(|item| parse_completion_item(item, CompletionDefaults::default())),
                    };
                    out.push(Event::CompletionResolved { token, entry });
                }
                Pending::CodeActions {
                    token,
                    language: pending_language,
                    rel,
                } => {
                    if let Some(error) = error {
                        out.push(Event::CodeActionsFailed {
                            token,
                            language: pending_language,
                            rel,
                            message: json_error_message(error),
                        });
                    } else {
                        let result = message.get("result").unwrap_or(&Json::Null);
                        let parsed = parse_code_actions(&root, result);
                        let actions: Vec<CodeAction> =
                            parsed.iter().map(|p| p.action.clone()).collect();
                        let jobs: Vec<(usize, Json)> = parsed
                            .iter()
                            .enumerate()
                            .filter(|(_, p)| p.action.edits.is_empty() && p.data.is_some())
                            .map(|(index, p)| (index, p.raw.clone()))
                            .collect();
                        if jobs.is_empty() {
                            out.push(Event::CodeActions {
                                token,
                                language: pending_language,
                                rel,
                                actions,
                            });
                        } else {
                            let group_id = server.next_group;
                            server.next_group = server.next_group.wrapping_add(1);
                            let remaining = jobs.len();
                            server.resolve_groups.insert(
                                group_id,
                                ResolveGroup {
                                    token,
                                    language: pending_language,
                                    rel,
                                    actions,
                                    remaining,
                                },
                            );
                            for (index, raw_action) in jobs {
                                let resolve_id = server.alloc_id();
                                let request =
                                    make_request(resolve_id, "codeAction/resolve", raw_action);
                                if send_json(&server.stdin, &request) {
                                    server.pending.insert(
                                        resolve_id,
                                        Pending::Resolve { group_id, index },
                                    );
                                } else {
                                    finish_resolve(server, group_id, &mut out);
                                }
                            }
                        }
                    }
                }
                Pending::Resolve { group_id, index } => {
                    if error.is_none() {
                        if let Some(result) = message.get("result") {
                            let edit_value = if let Some(edit) = result.get("edit") {
                                Some(edit)
                            } else if result.get("changes").is_some()
                                || result.get("documentChanges").is_some()
                            {
                                Some(result)
                            } else {
                                None
                            };
                            if let Some(edit_value) = edit_value {
                                let parsed = parse_workspace_edit(&root, edit_value);
                                if !parsed.is_empty() {
                                    if let Some(group) =
                                        server.resolve_groups.get_mut(&group_id)
                                    {
                                        if let Some(action) = group.actions.get_mut(index) {
                                            merge_file_edits(&mut action.edits, parsed);
                                        }
                                    }
                                }
                            }
                        }
                    }
                    finish_resolve(server, group_id, &mut out);
                }
                Pending::Hover {
                    token,
                    language: pending_language,
                    rel,
                } => {
                    let result = match error {
                        Some(error) => Err(json_error_message(error)),
                        None => Ok(parse_hover_result(
                            message.get("result").unwrap_or(&Json::Null),
                        )),
                    };
                    out.push(Event::Hover {
                        token,
                        language: pending_language,
                        rel,
                        result,
                    });
                }
                Pending::PrepareRename {
                    token,
                    language: pending_language,
                    rel,
                } => {
                    let result = match error {
                        Some(error) => Err(json_error_message(error)),
                        None => Ok(parse_prepare_rename_result(
                            message.get("result").unwrap_or(&Json::Null),
                        )),
                    };
                    out.push(Event::PrepareRename {
                        token,
                        language: pending_language,
                        rel,
                        result,
                    });
                }
                Pending::Rename {
                    token,
                    language: pending_language,
                    rel,
                } => {
                    let result = match error {
                        Some(error) => Err(json_error_message(error)),
                        None => Ok(parse_rename_result(
                            &root,
                            message.get("result").unwrap_or(&Json::Null),
                        )),
                    };
                    out.push(Event::Rename {
                        token,
                        language: pending_language,
                        rel,
                        result,
                    });
                }
                Pending::Formatting {
                    token,
                    language: pending_language,
                    rel,
                } => {
                    let result = match error {
                        Some(error) => Err(json_error_message(error)),
                        None => Ok(parse_formatting_result(
                            message.get("result").unwrap_or(&Json::Null),
                        )),
                    };
                    out.push(Event::Formatting {
                        token,
                        language: pending_language,
                        rel,
                        result,
                    });
                }
                Pending::Definition {
                    token,
                    language: pending_language,
                    rel,
                } => {
                    let result = match error {
                        Some(error) => Err(json_error_message(error)),
                        None => Ok(parse_locations_result(
                            &root,
                            message.get("result").unwrap_or(&Json::Null),
                        )),
                    };
                    out.push(Event::Definition {
                        token,
                        language: pending_language,
                        rel,
                        result,
                    });
                }
                Pending::References {
                    token,
                    language: pending_language,
                    rel,
                } => {
                    let result = match error {
                        Some(error) => Err(json_error_message(error)),
                        None => Ok(parse_locations_result(
                            &root,
                            message.get("result").unwrap_or(&Json::Null),
                        )),
                    };
                    out.push(Event::References {
                        token,
                        language: pending_language,
                        rel,
                        result,
                    });
                }
                Pending::DocumentSymbols {
                    token,
                    language: pending_language,
                    rel,
                } => {
                    let result = match error {
                        Some(error) => Err(json_error_message(error)),
                        None => Ok(parse_document_symbols_result(
                            message.get("result").unwrap_or(&Json::Null),
                        )),
                    };
                    out.push(Event::DocumentSymbols {
                        token,
                        language: pending_language,
                        rel,
                        result,
                    });
                }
                Pending::WorkspaceSymbols {
                    token,
                    language: pending_language,
                } => {
                    let result = match error {
                        Some(error) => Err(json_error_message(error)),
                        None => Ok(parse_workspace_symbols_result(
                            &root,
                            message.get("result").unwrap_or(&Json::Null),
                        )),
                    };
                    out.push(Event::WorkspaceSymbols {
                        token,
                        language: pending_language,
                        result,
                    });
                }
            }
        }
        for language in dead_after_error {
            self.unavailable.insert(language.clone());
            if let Some(mut server) = self.servers.remove(&language) {
                let _ = server.child.kill();
                let _ = server.child.wait();
            }
        }
        out
    }

    pub fn shutdown(&mut self) {
        let servers: Vec<Server> = self.servers.drain().map(|(_, server)| server).collect();
        self.documents.clear();
        {
            let mut queue = match self.inbox.lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            queue.clear();
        }
        for mut server in servers {
            let shutdown_request = make_request(0, "shutdown", Json::Null);
            let _ = send_json(&server.stdin, &shutdown_request);
            let exit_notification = make_notification("exit", Json::Null);
            let _ = send_json(&server.stdin, &exit_notification);
            let _ = server.child.kill();
            let _ = server.child.wait();
        }
    }
}

impl Drop for LspManager {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn finish_resolve(server: &mut Server, group_id: u64, out: &mut Vec<Event>) {
    let completed = if let Some(group) = server.resolve_groups.get_mut(&group_id) {
        group.remaining = group.remaining.saturating_sub(1);
        group.remaining == 0
    } else {
        false
    };
    if completed {
        if let Some(group) = server.resolve_groups.remove(&group_id) {
            out.push(Event::CodeActions {
                token: group.token,
                language: group.language,
                rel: group.rel,
                actions: group.actions,
            });
        }
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn pos(line: u32, character: u32) -> Position {
        Position { line, character }
    }

    fn range(sl: u32, sc: u32, el: u32, ec: u32) -> Range {
        Range {
            start: pos(sl, sc),
            end: pos(el, ec),
        }
    }

    #[test]
    fn json_roundtrip_unicode_and_escapes() {
        let input = r#"{"a":[1,-2.5,true,false,null],"b":"hi\n\"x\"\\/\u0041\u00e9\ud83d\ude00","c":{}}"#;
        let value = parse_json(input).unwrap();
        assert_eq!(
            value.get("b").and_then(|v| v.as_str()),
            Some("hi\n\"x\"\\/Aé😀")
        );
        let serialized = json_to_string(&value);
        assert_eq!(parse_json(&serialized).unwrap(), value);

        let tricky = Json::String("a\"b\\c\n\r\t\u{8}\u{c}\u{1f}😀".into());
        assert_eq!(
            json_to_string(&tricky),
            "\"a\\\"b\\\\c\\n\\r\\t\\b\\f\\u001F😀\""
        );
        assert_eq!(parse_json(&json_to_string(&tricky)).unwrap(), tricky);

        assert_eq!(parse_json(r#""\ud83d""#).unwrap(), Json::String("�".into()));
        assert_eq!(parse_json(r#""\udc00""#).unwrap(), Json::String("�".into()));
        assert_eq!(
            parse_json(r#""\ud83d\u0041""#).unwrap(),
            Json::String("�A".into())
        );

        assert_eq!(
            parse_json(" \n\t [ 1 , 2 ] \r\n").unwrap(),
            Json::Array(vec![Json::Number("1".into()), Json::Number("2".into())])
        );
        assert_eq!(parse_json("123456789012345678901234567890").unwrap().as_i64(), None);
        assert!(parse_json("{").is_err());
        assert!(parse_json("[1,]").is_err());
        assert!(parse_json("{\"a\":1,}").is_err());
        assert!(parse_json("\"abc").is_err());
        assert!(parse_json("01").is_err());
        assert!(parse_json("").is_err());
        assert!(parse_json("tru").is_err());
        assert!(parse_json("\"\\x\"").is_err());
    }

    #[test]
    fn severity_labels_and_ranks() {
        assert_eq!(Severity::Error.label(), "error");
        assert_eq!(Severity::Warning.label(), "warning");
        assert_eq!(Severity::Information.label(), "info");
        assert_eq!(Severity::Hint.label(), "hint");
        assert_eq!(Severity::Error.rank(), 0);
        assert_eq!(Severity::Warning.rank(), 1);
        assert_eq!(Severity::Information.rank(), 2);
        assert_eq!(Severity::Hint.rank(), 3);
        assert!(Severity::Error < Severity::Warning);
    }

    #[test]
    fn positions_utf16_emoji_and_newlines() {
        let text = "a😀b\né\n";
        assert_eq!(byte_to_position(text, 0), pos(0, 0));
        assert_eq!(byte_to_position(text, 1), pos(0, 1));
        assert_eq!(byte_to_position(text, 2), pos(0, 1)); // inside emoji: floor
        assert_eq!(byte_to_position(text, 5), pos(0, 3));
        assert_eq!(byte_to_position(text, 6), pos(0, 4));
        assert_eq!(byte_to_position(text, 7), pos(1, 0));
        assert_eq!(byte_to_position(text, 9), pos(1, 1));
        assert_eq!(byte_to_position(text, 10), pos(2, 0));
        assert_eq!(byte_to_position(text, 999), pos(2, 0));

        assert_eq!(position_to_byte(text, pos(0, 0)), 0);
        assert_eq!(position_to_byte(text, pos(0, 1)), 1);
        assert_eq!(position_to_byte(text, pos(0, 2)), 1);
        assert_eq!(position_to_byte(text, pos(0, 3)), 5);
        assert_eq!(position_to_byte(text, pos(0, 99)), 6);
        assert_eq!(position_to_byte(text, pos(1, 1)), 9);
        assert_eq!(position_to_byte(text, pos(2, 0)), 10);
        assert_eq!(position_to_byte(text, pos(9, 0)), text.len());

        for (byte, expected) in [
            (0usize, pos(0, 0)),
            (1, pos(0, 1)),
            (5, pos(0, 3)),
            (6, pos(0, 4)),
            (7, pos(1, 0)),
            (9, pos(1, 1)),
            (10, pos(2, 0)),
        ] {
            assert_eq!(byte_to_position(text, byte), expected);
        }
    }

    #[test]
    fn positions_crlf_and_empty() {
        let text = "ab\r\ncd\r\n😀x";
        assert_eq!(byte_to_position(text, 0), pos(0, 0));
        assert_eq!(byte_to_position(text, 2), pos(0, 2));
        assert_eq!(byte_to_position(text, 3), pos(0, 2)); // \n of CRLF
        assert_eq!(byte_to_position(text, 4), pos(1, 0));
        assert_eq!(byte_to_position(text, 6), pos(1, 2));
        assert_eq!(byte_to_position(text, 7), pos(1, 2));
        assert_eq!(byte_to_position(text, 8), pos(2, 0));
        assert_eq!(byte_to_position(text, 12), pos(2, 2));
        assert_eq!(byte_to_position(text, 13), pos(2, 3));

        assert_eq!(position_to_byte(text, pos(0, 2)), 2);
        assert_eq!(position_to_byte(text, pos(0, 3)), 2);
        assert_eq!(position_to_byte(text, pos(1, 2)), 6);
        assert_eq!(position_to_byte(text, pos(2, 2)), 12);
        assert_eq!(position_to_byte(text, pos(2, 3)), 13);

        assert_eq!(byte_to_position("", 0), pos(0, 0));
        assert_eq!(byte_to_position("", 42), pos(0, 0));
        assert_eq!(position_to_byte("", pos(0, 5)), 0);
        assert_eq!(position_to_byte("", pos(3, 0)), 0);
        assert_eq!(byte_to_position("x\n", 2), pos(1, 0));
        assert_eq!(position_to_byte("x\n", pos(1, 0)), 2);
        assert_eq!(byte_to_position("x\r\n", 3), pos(1, 0));
        assert_eq!(position_to_byte("x\r\n", pos(1, 0)), 3);
    }

    #[test]
    fn range_and_normalize_edits() {
        let text = "a😀b\ncd\n";
        let emoji_range = range(0, 1, 0, 3);
        assert_eq!(range_to_bytes(text, &emoji_range), (1, 5));
        assert_eq!(range_to_bytes(text, &range(1, 0, 1, 2)), (7, 9));

        let edits = vec![
            TextEdit {
                range: range(0, 0, 0, 1),
                new_text: "X".into(),
            },
            TextEdit {
                range: emoji_range,
                new_text: "Y".into(),
            },
            TextEdit {
                range: range(1, 0, 1, 2),
                new_text: "ZZ".into(),
            },
            TextEdit {
                range: range(9, 0, 9, 1),
                new_text: "bad".into(),
            },
            TextEdit {
                range: range(0, 3, 0, 1),
                new_text: "rev".into(),
            },
            TextEdit {
                range: range(0, 0, 0, 99),
                new_text: "oob".into(),
            },
        ];
        let normalized = normalize_edits_for_text(&edits, text);
        assert_eq!(normalized.len(), 3);
        assert_eq!(normalized[0], (7..9, "ZZ".into()));
        assert_eq!(normalized[1], (1..5, "Y".into()));
        assert_eq!(normalized[2], (0..1, "X".into()));
        assert!(normalized
            .windows(2)
            .all(|pair| pair[0].0.start >= pair[1].0.start));

        let mut result = text.to_string();
        for (span, replacement) in &normalized {
            result.replace_range(span.clone(), replacement);
        }
        assert_eq!(result, "XYb\nZZ\n");

        let crlf = "ab\r\ncd";
        let crlf_edits = vec![
            TextEdit {
                range: range(1, 0, 1, 2),
                new_text: "NEW".into(),
            },
            TextEdit {
                range: range(0, 2, 0, 2),
                new_text: "X".into(),
            },
            TextEdit {
                range: range(0, 3, 0, 3),
                new_text: "drop".into(),
            },
        ];
        let normalized = normalize_edits_for_text(&crlf_edits, crlf);
        assert_eq!(normalized, vec![(4..6, "NEW".into()), (2..2, "X".into())]);
        let mut result = crlf.to_string();
        for (span, replacement) in &normalized {
            result.replace_range(span.clone(), replacement);
        }
        assert_eq!(result, "abX\r\nNEW");

        let insertions = vec![
            TextEdit {
                range: range(0, 0, 0, 0),
                new_text: "a".into(),
            },
            TextEdit {
                range: range(0, 0, 0, 0),
                new_text: "b".into(),
            },
        ];
        let normalized = normalize_edits_for_text(&insertions, "xyz");
        assert_eq!(normalized.len(), 2);
        assert!(normalized[0].0.start >= normalized[1].0.start);
    }

    #[test]
    fn uris_and_relative_paths() {
        let path = Path::new("/tmp/my root/a b#c%d/é.rs");
        let uri = path_to_uri(path);
        assert_eq!(
            uri,
            "file:///tmp/my%20root/a%20b%23c%25d/%C3%A9.rs"
        );
        assert_eq!(uri_to_path(&uri).unwrap(), path);
        assert_eq!(
            path_to_uri(Path::new(r"\\?\C:\Users\a b\main.rs")),
            "file:///C:/Users/a%20b/main.rs"
        );

        assert_eq!(
            uri_to_path("file:///tmp/a%20b/%23/%25").unwrap(),
            PathBuf::from("/tmp/a b/#/%")
        );
        assert_eq!(
            uri_to_path("file:///C:/Users/a%20b/main.rs").unwrap(),
            PathBuf::from("C:/Users/a b/main.rs")
        );
        assert_eq!(
            uri_to_path("file://C:/x.rs").unwrap(),
            PathBuf::from("C:/x.rs")
        );
        assert_eq!(
            uri_to_path("file://server/share/a%20b.rs").unwrap(),
            PathBuf::from("//server/share/a b.rs")
        );
        assert_eq!(
            uri_to_path("file://localhost/tmp/x.rs").unwrap(),
            PathBuf::from("/tmp/x.rs")
        );
        assert_eq!(
            uri_to_path("file:///tmp/100%25%zz.rs").unwrap(),
            PathBuf::from("/tmp/100%%zz.rs")
        );
        assert!(uri_to_path("http://example.com/x").is_none());
        assert!(uri_to_path("relative/path").is_none());

        let root = Path::new("/work/project");
        assert_eq!(
            rel_from_uri(root, "file:///work/project/src/a%20b.rs").as_deref(),
            Some("src/a b.rs")
        );
        assert_eq!(
            rel_from_uri(root, "file:///work/project/a%23b%25c.rs").as_deref(),
            Some("a#b%c.rs")
        );
        assert_eq!(
            rel_from_uri(root, "file:///work/project/src/%C3%A9.rs").as_deref(),
            Some("src/é.rs")
        );
        assert_eq!(rel_from_uri(root, "file:///work/project2/a.rs"), None);
        assert_eq!(rel_from_uri(root, "file:///other/a.rs"), None);
        assert_eq!(rel_from_uri(root, "file:///work/project"), None);
        assert_eq!(rel_from_uri(root, "file:///work/project/"), None);
        assert_eq!(
            rel_to_uri(root, "src/a b.rs"),
            "file:///work/project/src/a%20b.rs"
        );
    }

    #[test]
    fn language_mapping() {
        assert_eq!(LspManager::language_for_rel("src/main.rs"), Some("rust"));
        assert_eq!(LspManager::language_for_rel("a/b.py"), Some("python"));
        assert_eq!(LspManager::language_for_rel("main.go"), Some("go"));
        assert_eq!(LspManager::language_for_rel("a.c"), Some("c"));
        assert_eq!(LspManager::language_for_rel("a.h"), Some("c"));
        assert_eq!(LspManager::language_for_rel("a.cc"), Some("cpp"));
        assert_eq!(LspManager::language_for_rel("a.cpp"), Some("cpp"));
        assert_eq!(LspManager::language_for_rel("a.cxx"), Some("cpp"));
        assert_eq!(LspManager::language_for_rel("a.hpp"), Some("cpp"));
        assert_eq!(LspManager::language_for_rel("a.hh"), Some("cpp"));
        assert_eq!(LspManager::language_for_rel("a.js"), Some("javascript"));
        assert_eq!(LspManager::language_for_rel("a.mjs"), Some("javascript"));
        assert_eq!(LspManager::language_for_rel("a.cjs"), Some("javascript"));
        assert_eq!(
            LspManager::language_for_rel("a.jsx"),
            Some("javascriptreact")
        );
        assert_eq!(LspManager::language_for_rel("a.ts"), Some("typescript"));
        assert_eq!(
            LspManager::language_for_rel("a.tsx"),
            Some("typescriptreact")
        );
        assert_eq!(LspManager::language_for_rel("a.java"), Some("java"));
        assert_eq!(LspManager::language_for_rel("a.kt"), Some("kotlin"));
        assert_eq!(LspManager::language_for_rel("build.gradle.kts"), Some("kotlin"));
        assert_eq!(LspManager::language_for_rel("a.RS"), Some("rust"));
        assert_eq!(LspManager::language_for_rel("README.md"), None);
        assert_eq!(LspManager::language_for_rel("Makefile"), None);
        let manager = LspManager::new(PathBuf::from("/tmp"));
        assert_eq!(manager.command_for("java").0, "jdtls");
        assert_eq!(manager.command_for("kotlin").0, "kotlin-language-server");
    }

    #[test]
    fn parses_diagnostics() {
        let value = parse_json(
            r#"{"range":{"start":{"line":1,"character":2},"end":{"line":1,"character":5}},"severity":2,"message":"bad","source":"rustc","code":"E0001"}"#,
        )
        .unwrap();
        let diag = parse_diagnostic(&value).unwrap();
        assert_eq!(diag.range, range(1, 2, 1, 5));
        assert_eq!(diag.severity, Severity::Warning);
        assert_eq!(diag.message, "bad");
        assert_eq!(diag.source, "rustc");
        assert_eq!(diag.code.as_deref(), Some("E0001"));

        let defaulted = parse_diagnostic(
            &parse_json(
                r#"{"range":{"start":{"line":0,"character":0},"end":{"line":0,"character":1}},"message":"m"}"#,
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(defaulted.severity, Severity::Error);
        assert_eq!(defaulted.source, "");
        assert_eq!(defaulted.code, None);

        let hint = parse_diagnostic(
            &parse_json(
                r#"{"range":{"start":{"line":0,"character":0},"end":{"line":0,"character":1}},"severity":4,"message":"h","code":123}"#,
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(hint.severity, Severity::Hint);
        assert_eq!(hint.code.as_deref(), Some("123"));

        let info = parse_diagnostic(
            &parse_json(
                r#"{"range":{"start":{"line":0,"character":0},"end":{"line":0,"character":1}},"severity":3,"message":"i"}"#,
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(info.severity, Severity::Information);
        assert_eq!(parse_diagnostic(&parse_json("null").unwrap()), None);
        assert_eq!(parse_diagnostic(&parse_json("[]").unwrap()), None);

        let root = Path::new("/proj");
        let params = parse_json(
            r#"{"uri":"file:///proj/src/main.rs","version":7,"diagnostics":[{"range":{"start":{"line":0,"character":0},"end":{"line":0,"character":1}},"message":"x"}]}"#,
        )
        .unwrap();
        let (rel, version, diagnostics) =
            parse_diagnostics_notification(root, &params).unwrap();
        assert_eq!(rel, "src/main.rs");
        assert_eq!(version, Some(7));
        assert_eq!(diagnostics.len(), 1);

        let outside = parse_json(r#"{"uri":"file:///other/main.rs","diagnostics":[]}"#).unwrap();
        assert!(parse_diagnostics_notification(root, &outside).is_none());
        let no_version = parse_json(r#"{"uri":"file:///proj/a.rs","diagnostics":[]}"#).unwrap();
        let (rel, version, diagnostics) =
            parse_diagnostics_notification(root, &no_version).unwrap();
        assert_eq!(rel, "a.rs");
        assert_eq!(version, None);
        assert!(diagnostics.is_empty());
    }

    #[test]
    fn parses_completions() {
        let result = parse_json(
            r#"[
              {"label":"foo","kind":3,"detail":"fn()","insertText":"foo()","insertTextFormat":2,"filterText":"fo","sortText":"1"},
              {"label":"bar","kind":6,"textEdit":{"newText":"bar_edit"},"insertText":"ignored"},
              {"label":"baz","kind":999,"detail":123}
            ]"#,
        )
        .unwrap();
        let entries = parse_completion_result(&result);
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].label, "foo");
        assert_eq!(entries[0].detail, "fn()");
        assert_eq!(entries[0].kind_label, "fn");
        assert_eq!(entries[0].insert_text, "foo()");
        assert!(entries[0].is_snippet);
        assert_eq!(entries[0].filter_text.as_deref(), Some("fo"));
        assert_eq!(entries[0].sort_text.as_deref(), Some("1"));

        assert_eq!(entries[1].insert_text, "bar_edit");
        assert_eq!(entries[1].kind_label, "var");
        assert!(!entries[1].is_snippet);
        assert_eq!(entries[1].detail, "");

        assert_eq!(entries[2].insert_text, "baz");
        assert_eq!(entries[2].kind_label, "text");
        assert_eq!(entries[2].detail, "");
        assert_eq!(entries[2].filter_text, None);
        assert_eq!(entries[2].sort_text, None);

        let wrapped = parse_json(
            r#"{"items":[{"label":"x","kind":15,"insertTextFormat":2}]}"#,
        )
        .unwrap();
        let entries = parse_completion_result(&wrapped);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].kind_label, "snippet");
        assert!(entries[0].is_snippet);
        assert!(parse_completion_result(&Json::Null).is_empty());
        assert!(parse_completion_result(&parse_json("{}").unwrap()).is_empty());

        let expected = [
            "text", "method", "fn", "constructor", "field", "var", "class", "interface", "module",
            "property", "unit", "value", "enum", "keyword", "snippet", "color", "file", "reference",
            "folder", "enum member", "const", "struct", "event", "operator", "type parameter",
        ];
        for (i, label) in expected.iter().enumerate() {
            assert_eq!(
                completion_kind_label(Some(i as i64 + 1)),
                *label,
                "kind {}",
                i + 1
            );
        }
        assert_eq!(completion_kind_label(None), "text");
        assert_eq!(completion_kind_label(Some(0)), "text");
        assert_eq!(completion_kind_label(Some(26)), "text");

        let many: Vec<Json> = (0..3100)
            .map(|i| jobj(vec![("label", jstr(format!("item{}", i)))]))
            .collect();
        let (entries, raw, partial) = parse_completion_list(&Json::Array(many));
        assert_eq!((entries.len(), raw.len()), (3000, 3000));
        assert!(partial, "a shortened list must be requested again");
        assert!(parse_completion_list(&parse_json(r#"{"isIncomplete":true,"items":[]}"#).unwrap()).2);
    }

    #[test]
    fn parses_code_actions_and_workspace_edits() {
        let root = Path::new("/proj");
        let result = parse_json(
            r#"[
              {
                "title":"Fix","kind":"quickfix","isPreferred":true,
                "edit":{"changes":{
                  "file:///proj/a.rs":[
                    {"range":{"start":{"line":0,"character":0},"end":{"line":0,"character":1}},"newText":"x"}
                  ],
                  "file:///other/b.rs":[
                    {"range":{"start":{"line":0,"character":0},"end":{"line":0,"character":1}},"newText":"no"}
                  ]
                }}
              },
              {
                "title":"Document changes",
                "edit":{"documentChanges":[
                  {"textDocument":{"uri":"file:///proj/a.rs"},"edits":[
                    {"range":{"start":{"line":1,"character":0},"end":{"line":1,"character":1}},"newText":"y"}
                  ]},
                  {"textDocument":{"uri":"file:///proj/src/c%20file.rs"},"edits":[
                    {"range":{"start":{"line":0,"character":0},"end":{"line":0,"character":0}},"newText":"z"}
                  ]},
                  {"textDocument":{"uri":"file:///outside/d.rs"},"edits":[
                    {"range":{"start":{"line":0,"character":0},"end":{"line":0,"character":0}},"newText":"no"}
                  ]}
                ]}
              },
              {"title":"Disabled","disabled":{"reason":"nope"},"edit":{"changes":{}}},
              {"title":"Needs resolve","data":{"id":7}},
              {
                "title":"Both","edit":{
                  "changes":{"file:///proj/a.rs":[
                    {"range":{"start":{"line":2,"character":0},"end":{"line":2,"character":1}},"newText":"dup"}
                  ]},
                  "documentChanges":[
                    {"textDocument":{"uri":"file:///proj/a.rs"},"edits":[
                      {"range":{"start":{"line":2,"character":0},"end":{"line":2,"character":1}},"newText":"dup"}
                    ]}
                  ]
                }
              }
            ]"#,
        )
        .unwrap();
        let parsed = parse_code_actions(root, &result);
        assert_eq!(parsed.len(), 4);

        let fix = &parsed[0].action;
        assert_eq!(fix.title, "Fix");
        assert_eq!(fix.kind.as_deref(), Some("quickfix"));
        assert!(fix.preferred);
        assert_eq!(fix.edits.len(), 1);
        assert_eq!(fix.edits[0].rel, "a.rs");
        assert_eq!(fix.edits[0].edits.len(), 1);
        assert_eq!(fix.edits[0].edits[0].new_text, "x");

        let changes = &parsed[1].action;
        assert_eq!(changes.edits.len(), 2);
        assert_eq!(changes.edits[0].rel, "a.rs");
        assert_eq!(changes.edits[0].edits[0].new_text, "y");
        assert_eq!(changes.edits[1].rel, "src/c file.rs");
        assert_eq!(changes.edits[1].edits[0].new_text, "z");

        let needs = &parsed[2];
        assert_eq!(needs.action.title, "Needs resolve");
        assert!(needs.action.edits.is_empty());
        assert!(needs.data.is_some());
        assert_eq!(needs.raw.get("title").and_then(|v| v.as_str()), Some("Needs resolve"));

        let both = &parsed[3].action;
        assert_eq!(both.edits.len(), 1);
        assert_eq!(both.edits[0].rel, "a.rs");
        assert_eq!(both.edits[0].edits.len(), 1);
        assert_eq!(both.edits[0].edits[0].new_text, "dup");

        // Resolve merge helper merges by rel and appends distinct edits.
        let mut dst = vec![FileEdits {
            rel: "a.rs".into(),
            edits: vec![TextEdit {
                range: range(0, 0, 0, 1),
                new_text: "x".into(),
            }],
        }];
        let src = vec![
            FileEdits {
                rel: "a.rs".into(),
                edits: vec![
                    TextEdit {
                        range: range(0, 0, 0, 1),
                        new_text: "x".into(),
                    },
                    TextEdit {
                        range: range(0, 1, 0, 2),
                        new_text: "q".into(),
                    },
                ],
            },
            FileEdits {
                rel: "b.rs".into(),
                edits: vec![TextEdit {
                    range: range(0, 0, 0, 0),
                    new_text: "b".into(),
                }],
            },
        ];
        merge_file_edits(&mut dst, src);
        assert_eq!(dst.len(), 2);
        assert_eq!(dst[0].edits.len(), 2);
        assert_eq!(dst[1].rel, "b.rs");

        // Cap at 60 actions.
        let many: Vec<Json> = (0..70)
            .map(|i| jobj(vec![("title", jstr(format!("a{}", i)))]))
            .collect();
        let parsed = parse_code_actions(root, &Json::Array(many));
        assert_eq!(parsed.len(), 60);
        assert_eq!(parsed[59].action.title, "a59");
    }

    #[test]
    #[cfg(unix)]
    fn exiting_server_is_reported_once_and_marks_language_unavailable() {
        let root = std::env::temp_dir().join(format!(
            "tinta-lsp-exit-test-{}",
            std::process::id()
        ));
        let _ = fs::create_dir_all(&root);
        let mut manager = LspManager::new(root.clone());
        manager.set_server_override(
            "rust",
            "sh".into(),
            vec!["-c".into(), "exit 7".into()],
        );
        assert!(manager.open_document("src/main.rs", "fn main() {}"));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        let mut saw = None;
        while std::time::Instant::now() < deadline && saw.is_none() {
            for ev in manager.poll() {
                if let Event::ServerUnavailable { language, command, message } = ev {
                    saw = Some((language, command, message));
                }
            }
            if saw.is_none() {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }
        let (language, command, message) = saw.expect("exited server reported");
        assert_eq!(language, "rust");
        assert_eq!(command, "sh");
        assert!(message.contains("exited"), "message: {message}");
        assert!(!manager.is_ready("rust"));
        assert!(manager.poll().is_empty(), "exit reported once");
        assert!(!manager.open_document("src/lib.rs", ""));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn spawn_failure_emits_once_and_disabled_guards() {
        let root = std::env::temp_dir().join(format!(
            "tinta-lsp-spawn-test-{}",
            std::process::id()
        ));
        let _ = fs::create_dir_all(&root);
        let mut manager = LspManager::new(root.clone());
        let missing = root
            .join("definitely-not-a-real-lsp-binary")
            .to_string_lossy()
            .into_owned();
        manager.set_server_override("rust", missing.clone(), Vec::new());
        assert!(manager.is_enabled());
        assert!(!manager.is_ready("rust"));
        assert!(!manager.open_document("src/main.rs", "fn main() {}"));

        let events = manager.poll();
        assert_eq!(events.len(), 1);
        match &events[0] {
            Event::ServerUnavailable {
                language,
                command,
                message,
            } => {
                assert_eq!(language, "rust");
                assert_eq!(command, &missing);
                assert!(!message.is_empty());
            }
            other => panic!("unexpected event: {:?}", other),
        }

        assert!(!manager.open_document("src/main.rs", "fn main() {}"));
        assert!(manager.poll().is_empty());
        assert!(!manager.is_ready("rust"));
        assert!(!manager.request_completion("src/main.rs", "", 0, 1));
        assert!(!manager.request_code_actions("src/main.rs", "", (0, 0), &[], 2));
        assert!(!manager.change_document("src/main.rs", ""));
        assert!(!manager.save_document("src/main.rs", None));

        manager.set_enabled(false);
        assert!(!manager.is_enabled());
        assert!(!manager.open_document("src/lib.rs", ""));
        manager.set_enabled(true);
        assert!(!manager.open_document("README.md", "# hi"));
        assert!(!manager.open_document("src/lib.rs", ""));

        manager.shutdown();
        let _ = fs::remove_dir_all(&root);
    }

    fn test_python() -> Option<String> {
        let candidates: &[&str] = if cfg!(windows) {
            &["python", "python3"]
        } else {
            &["python3", "python"]
        };
        for candidate in candidates {
            let probe = std::process::Command::new(candidate)
                .args([
                    "-c",
                    "import sys; raise SystemExit(0 if sys.version_info[0] == 3 else 1)",
                ])
                .output();
            if matches!(probe, Ok(out) if out.status.success()) {
                return Some((*candidate).to_string());
            }
        }
        None
    }

    fn drive_until<F: Fn(&[Event]) -> bool>(
        manager: &mut LspManager,
        timeout_ms: u64,
        predicate: F,
    ) -> Vec<Event> {
        use std::time::{Duration, Instant};
        let started = Instant::now();
        let mut all = Vec::new();
        loop {
            all.extend(manager.poll());
            if predicate(&all) {
                return all;
            }
            if started.elapsed() > Duration::from_millis(timeout_ms) {
                panic!("timed out waiting for LSP event; got: {:?}", all);
            }
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn fake_server_roundtrip() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let Some(python) = test_python() else {
            return;
        };
        let root = std::env::temp_dir().join(format!(
            "tinta-lsp-fake-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("src")).unwrap();
        let script_path = root.join("fake_lsp.py");
        let script = r#"
import sys, json

stdin = sys.stdin.buffer
stdout = sys.stdout.buffer

def read_msg():
    headers = {}
    while True:
        line = stdin.readline()
        if not line:
            return None
        if line in (b"\r\n", b"\n"):
            break
        text = line.decode("utf-8", "replace").strip()
        if ":" in text:
            k, v = text.split(":", 1)
            headers[k.strip().lower()] = v.strip()
    length = int(headers.get("content-length", "0"))
    body = stdin.read(length)
    if len(body) < length:
        return None
    try:
        return json.loads(body.decode("utf-8"))
    except Exception:
        return None

def send(msg):
    body = json.dumps(msg).encode("utf-8")
    stdout.write(("Content-Length: %d\r\n\r\n" % len(body)).encode("ascii"))
    stdout.write(body)
    stdout.flush()

def notify(method, params):
    send({"jsonrpc": "2.0", "method": method, "params": params})

config_ok = False
main_uri = None
initialized_seen = False

while True:
    msg = read_msg()
    if msg is None:
        break
    if "method" not in msg:
        if msg.get("id") == 99:
            config_ok = (msg.get("result") == [None, None])
        continue
    method = msg.get("method")
    mid = msg.get("id")
    params = msg.get("params") or {}
    if method == "initialize":
        send({"jsonrpc": "2.0", "id": 99, "method": "workspace/configuration", "params": {"items": [{"section": "a"}, {"section": "b"}]}})
        send({"jsonrpc": "2.0", "id": mid, "result": {"capabilities": {}}})
    elif method == "initialized":
        initialized_seen = True
    elif method == "textDocument/didOpen":
        td = params.get("textDocument", {})
        main_uri = td.get("uri")
        message = "config_ok" if config_ok else "config_bad"
        if not initialized_seen:
            message += ":uninitialized"
        if td.get("text") != "fn main() {}":
            message += ":bad_text"
        notify("textDocument/publishDiagnostics", {"uri": main_uri, "version": td.get("version"), "diagnostics": [{"range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 1}}, "severity": 1, "message": message, "source": "fake", "code": "E1"}]})
    elif method == "textDocument/didChange":
        td = params.get("textDocument", {})
        changes = params.get("contentChanges", [])
        text = changes[0].get("text") if changes else ""
        if td.get("version") == 2:
            notify("textDocument/publishDiagnostics", {"uri": td.get("uri"), "version": 1, "diagnostics": [{"range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 1}}, "message": "stale:v1"}]})
        notify("textDocument/publishDiagnostics", {"uri": td.get("uri"), "version": td.get("version"), "diagnostics": [{"range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 1}}, "message": "changed:" + text}]})
    elif method == "textDocument/didSave":
        td = params.get("textDocument", {})
        if "text" in params:
            message = "saved:yes:" + params.get("text", "")
        else:
            message = "saved:no"
        notify("textDocument/publishDiagnostics", {"uri": td.get("uri"), "version": None, "diagnostics": [{"range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 1}}, "message": message}]})
    elif method == "textDocument/didClose":
        notify("textDocument/publishDiagnostics", {"uri": main_uri, "version": None, "diagnostics": []})
    elif method == "textDocument/completion":
        if mid is not None:
            send({"jsonrpc": "2.0", "id": mid, "result": {"items": [{"label": "hello", "kind": 3, "detail": "fn", "insertText": "hello()", "insertTextFormat": 2}, {"label": "world", "kind": 6}]}})
    elif method == "textDocument/codeAction":
        if mid is not None:
            actions = [
                {"title": "Immediate", "kind": "quickfix", "isPreferred": True, "edit": {"changes": {main_uri: [{"range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 1}}, "newText": "I"}]}}},
                {"title": "ResolveMe", "data": {"k": 1}},
            ]
            send({"jsonrpc": "2.0", "id": mid, "result": actions})
    elif method == "codeAction/resolve":
        if mid is not None:
            send({"jsonrpc": "2.0", "id": mid, "result": {"title": "ResolveMe", "edit": {"changes": {main_uri: [{"range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 1}}, "newText": "R"}]}}}})
    elif method == "shutdown":
        if mid is not None:
            send({"jsonrpc": "2.0", "id": mid, "result": None})
    elif method == "exit":
        break
"#;
        fs::write(&script_path, script).unwrap();

        let mut manager = LspManager::new(root.clone());
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_clone = Arc::clone(&hits);
        manager.set_waker(Arc::new(move || {
            hits_clone.fetch_add(1, Ordering::SeqCst);
        }));
        manager.set_server_override(
            "rust",
            python,
            vec![script_path.to_string_lossy().into_owned()],
        );

        assert!(manager.open_document("src/main.rs", "fn main() {}"));
        assert!(!manager.is_ready("rust"));
        assert!(!manager.request_completion("src/main.rs", "fn main() {}", 0, 1));

        let events = drive_until(&mut manager, 5000, |events| {
            events.iter().any(|e| matches!(e, Event::Initialized { .. }))
                && events.iter().any(|e| matches!(e, Event::Diagnostics { .. }))
        });
        let init_idx = events
            .iter()
            .position(|e| matches!(e, Event::Initialized { language } if language == "rust"))
            .unwrap();
        let diag_idx = events
            .iter()
            .position(|e| matches!(e, Event::Diagnostics { .. }))
            .unwrap();
        assert!(init_idx < diag_idx);
        assert!(manager.is_ready("rust"));
        assert!(hits.load(Ordering::SeqCst) >= 2);
        match &events[diag_idx] {
            Event::Diagnostics {
                language,
                rel,
                version,
                diagnostics,
            } => {
                assert_eq!(language, "rust");
                assert_eq!(rel, "src/main.rs");
                assert_eq!(*version, Some(1));
                assert_eq!(diagnostics.len(), 1);
                assert_eq!(diagnostics[0].message, "config_ok");
                assert_eq!(diagnostics[0].severity, Severity::Error);
                assert_eq!(diagnostics[0].source, "fake");
                assert_eq!(diagnostics[0].code.as_deref(), Some("E1"));
            }
            other => panic!("unexpected event: {:?}", other),
        }

        assert!(manager.change_document("src/main.rs", "fn main() { let x = 1; }"));
        let mut events = drive_until(&mut manager, 5000, |events| {
            events.iter().any(|e| match e {
                Event::Diagnostics {
                    version: Some(2),
                    diagnostics,
                    ..
                } => diagnostics
                    .first()
                    .map(|d| d.message == "changed:fn main() { let x = 1; }")
                    .unwrap_or(false),
                _ => false,
            })
        });
        assert!(events.iter().any(|e| matches!(
            e,
            Event::Diagnostics {
                version: Some(2),
                ..
            }
        )));
        // A late publish for an older document version must be dropped.
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(250);
        while std::time::Instant::now() < deadline {
            events.extend(manager.poll());
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(
            !events.iter().any(|e| matches!(
                e,
                Event::Diagnostics { diagnostics, .. }
                    if diagnostics.first().is_some_and(|d| d.message == "stale:v1")
            )),
            "stale version diagnostics should be filtered: {events:?}"
        );

        assert!(manager.save_document("src/main.rs", Some("saved text")));
        drive_until(&mut manager, 5000, |events| {
            events.iter().any(|e| matches!(
                e,
                Event::Diagnostics { diagnostics, .. }
                    if diagnostics
                        .first()
                        .map(|d| d.message == "saved:yes:saved text")
                        .unwrap_or(false)
            ))
        });
        assert!(manager.save_document("src/main.rs", None));
        drive_until(&mut manager, 5000, |events| {
            events.iter().any(|e| matches!(
                e,
                Event::Diagnostics { diagnostics, .. }
                    if diagnostics
                        .first()
                        .map(|d| d.message == "saved:no")
                        .unwrap_or(false)
            ))
        });

        assert!(manager.request_completion("src/main.rs", "a😀b", 5, 77));
        let events = drive_until(&mut manager, 5000, |events| {
            events
                .iter()
                .any(|e| matches!(e, Event::Completion { token: 77, .. }))
        });
        let completion = events
            .iter()
            .find_map(|e| match e {
                Event::Completion {
                    token: 77,
                    language,
                    rel,
                    entries,
                    ..
                } => Some((language, rel, entries)),
                _ => None,
            })
            .unwrap();
        assert_eq!(completion.0, "rust");
        assert_eq!(completion.1, "src/main.rs");
        assert_eq!(completion.2.len(), 2);
        assert_eq!(completion.2[0].label, "hello");
        assert_eq!(completion.2[0].kind_label, "fn");
        assert_eq!(completion.2[0].insert_text, "hello()");
        assert!(completion.2[0].is_snippet);
        assert_eq!(completion.2[1].label, "world");
        assert_eq!(completion.2[1].kind_label, "var");
        assert_eq!(completion.2[1].insert_text, "world");

        let diagnostics = vec![Diagnostic {
            range: range(0, 0, 0, 1),
            severity: Severity::Warning,
            message: "diag".into(),
            source: "fake".into(),
            code: Some("W1".into()),
        }];
        assert!(manager.request_code_actions(
            "src/main.rs",
            "abc",
            (0, 1),
            &diagnostics,
            88
        ));
        let events = drive_until(&mut manager, 5000, |events| {
            events
                .iter()
                .any(|e| matches!(e, Event::CodeActions { token: 88, .. }))
        });
        let actions = events
            .iter()
            .find_map(|e| match e {
                Event::CodeActions {
                    token: 88,
                    language,
                    rel,
                    actions,
                } => Some((language, rel, actions)),
                _ => None,
            })
            .unwrap();
        assert_eq!(actions.0, "rust");
        assert_eq!(actions.1, "src/main.rs");
        assert_eq!(actions.2.len(), 2);
        assert_eq!(actions.2[0].title, "Immediate");
        assert_eq!(actions.2[0].kind.as_deref(), Some("quickfix"));
        assert!(actions.2[0].preferred);
        assert_eq!(actions.2[0].edits.len(), 1);
        assert_eq!(actions.2[0].edits[0].rel, "src/main.rs");
        assert_eq!(actions.2[0].edits[0].edits[0].new_text, "I");
        assert_eq!(actions.2[1].title, "ResolveMe");
        assert_eq!(actions.2[1].edits.len(), 1);
        assert_eq!(actions.2[1].edits[0].rel, "src/main.rs");
        assert_eq!(actions.2[1].edits[0].edits[0].new_text, "R");

        manager.close_document("src/main.rs");
        drive_until(&mut manager, 5000, |events| {
            events.iter().any(|e| matches!(
                e,
                Event::Diagnostics { diagnostics, .. } if diagnostics.is_empty()
            ))
        });
        assert!(!manager.change_document("src/main.rs", "x"));
        assert!(!manager.save_document("src/main.rs", None));

        manager.shutdown();
        drop(manager);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn parses_definition_and_reference_locations() {
        let root = Path::new("/proj");
        let parse = |input: &str| parse_locations_result(root, &parse_json(input).unwrap());
        let one = parse(
            r#"{"uri":"file:///proj/src/a.rs","range":{"start":{"line":2,"character":4},"end":{"line":2,"character":8}}}"#,
        );
        assert_eq!(one.len(), 1);
        assert_eq!(one[0].rel, "src/a.rs");
        assert_eq!(one[0].range, range(2, 4, 2, 8));

        let many = parse(
            r#"[
              {"uri":"file:///proj/src/a.rs","range":{"start":{"line":0,"character":0},"end":{"line":0,"character":1}}},
              {"uri":"file:///other/out.rs","range":{"start":{"line":0,"character":0},"end":{"line":0,"character":1}}},
              {"uri":"file:///proj/src/a.rs","range":{"start":{"line":0,"character":0},"end":{"line":0,"character":1}}},
              {"uri":"file:///proj/src/b.rs","range":{"start":{"line":1,"character":2},"end":{"line":1,"character":5}}}
            ]"#,
        );
        assert_eq!(many.len(), 2, "outside workspace and duplicate locations dropped");
        assert_eq!(many[1].rel, "src/b.rs");

        let links = parse(
            r#"[{"targetUri":"file:///proj/src/lib.rs","targetRange":{"start":{"line":0,"character":0},"end":{"line":0,"character":5}},"targetSelectionRange":{"start":{"line":0,"character":3},"end":{"line":0,"character":8}}}]"#,
        );
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].rel, "src/lib.rs");
        assert_eq!(links[0].range, range(0, 3, 0, 8), "LocationLink uses selection range");
        assert!(parse("null").is_empty());
        assert!(parse("{}").is_empty());
    }

    #[test]
    fn parses_hover_results() {
        let hover = |input: &str| parse_hover_result(&parse_json(input).unwrap());

        let plain = hover(r#"{"contents":"plain text"}"#).unwrap();
        assert_eq!(plain.markdown, "plain text");
        assert_eq!(plain.range, None);

        let ranged = hover(
            r#"{"contents":"**bold**","range":{"start":{"line":1,"character":2},"end":{"line":1,"character":6}}}"#,
        )
        .unwrap();
        assert_eq!(ranged.markdown, "**bold**");
        assert_eq!(ranged.range, Some(range(1, 2, 1, 6)));

        let markup = hover(r##"{"contents":{"kind":"markdown","value":"# Title\nbody"}}"##).unwrap();
        assert_eq!(markup.markdown, "# Title\nbody");
        assert_eq!(markup.range, None);

        let marked = hover(r#"{"contents":{"language":"rust","value":"let x = 1;"}}"#).unwrap();
        assert_eq!(marked.markdown, "```rust\nlet x = 1;\n```");

        let array = hover(
            r#"{"contents":["","Intro",{"kind":"plaintext","value":"Details"},{"language":"rs","value":"fn f() {}"},{"kind":"markdown","value":""}]}"#,
        )
        .unwrap();
        assert_eq!(
            array.markdown,
            "Intro\n\nDetails\n\n```rs\nfn f() {}\n```"
        );

        let plaintext = hover(r#"{"contents":{"kind":"plaintext","value":"int\nArgs:\n  - a_b\n\nEnd"}}"#).unwrap();
        assert_eq!(plaintext.markdown, "int\\\nArgs\\:\\\n\u{a0}\u{a0}\\- a\\_b\n\nEnd");

        let strings = hover(r#"{"contents":["one","two"]}"#).unwrap();
        assert_eq!(strings.markdown, "one\n\ntwo");

        assert_eq!(hover("null"), None);
        assert_eq!(hover(r#"{"contents":""}"#), None);
        assert_eq!(hover(r#"{"contents":[]}"#), None);
        assert_eq!(hover(r#"{"contents":[""]}"#), None);
        assert_eq!(hover(r#"{"contents":{"kind":"markdown","value":""}}"#), None);
        assert_eq!(hover(r#"{"contents":{"kind":"markdown"}}"#), None);
        assert_eq!(hover(r#"{"contents":null}"#), None);
        assert_eq!(hover("{}"), None);
        assert_eq!(hover("[]"), None);
        assert_eq!(
            parse_hover_result(&parse_json(r#""not an object""#).unwrap()),
            None
        );
    }

    #[test]
    fn parses_prepare_rename_results() {
        let prepare = |input: &str| parse_prepare_rename_result(&parse_json(input).unwrap());

        assert_eq!(
            prepare(
                r#"{"range":{"start":{"line":0,"character":1},"end":{"line":0,"character":4}},"placeholder":"foo"}"#,
            ),
            Some(RenameTarget {
                range: range(0, 1, 0, 4),
                placeholder: "foo".into(),
                default_behavior: false,
            })
        );
        assert_eq!(
            prepare(
                r#"{"range":{"start":{"line":2,"character":0},"end":{"line":2,"character":3}}}"#,
            ),
            Some(RenameTarget {
                range: range(2, 0, 2, 3),
                placeholder: String::new(),
                default_behavior: false,
            })
        );
        assert_eq!(
            prepare(r#"{"start":{"line":5,"character":1},"end":{"line":5,"character":2}}"#),
            Some(RenameTarget {
                range: range(5, 1, 5, 2),
                placeholder: String::new(),
                default_behavior: false,
            })
        );
        assert_eq!(
            prepare(
                r#"{"range":{"start":{"line":0,"character":0},"end":{"line":0,"character":1}},"placeholder":7}"#,
            ),
            Some(RenameTarget {
                range: range(0, 0, 0, 1),
                placeholder: String::new(),
                default_behavior: false,
            })
        );
        assert_eq!(
            prepare(r#"{"defaultBehavior":true}"#),
            Some(RenameTarget {
                range: range(0, 0, 0, 0),
                placeholder: String::new(),
                default_behavior: true,
            })
        );
        assert_eq!(prepare("null"), None);
        assert_eq!(prepare("{}"), None);
        assert_eq!(prepare("[]"), None);
        assert_eq!(prepare(r#"{"range":null}"#), None);
        assert_eq!(prepare(r#"{"placeholder":"x"}"#), None);
        assert_eq!(
            prepare(r#"{"range":{"start":{"line":0,"character":0}}}"#),
            None
        );
    }

    #[test]
    fn parses_rename_workspace_edits() {
        let root = Path::new("/proj");
        let parse = |input: &str| parse_rename_result(root, &parse_json(input).unwrap());

        assert!(parse("null").is_empty());
        assert!(parse("{}").is_empty());
        assert!(parse("[]").is_empty());
        assert!(parse(r#"{"changes":{}}"#).is_empty());
        assert!(parse(r#"{"changes":{"file:///proj/a.rs":[]}}"#).is_empty());
        assert!(parse(r#"{"changes":{"file:///proj/a.rs":[{"newText":"x"}]}}"#).is_empty());

        let changes = parse(
            r#"{"changes":{
              "file:///proj/src/a.rs":[
                {"range":{"start":{"line":0,"character":0},"end":{"line":0,"character":3}},"newText":"bar"},
                {"range":{"start":{"line":2,"character":4},"end":{"line":2,"character":7}},"newText":"bar"}
              ],
              "file:///other/b.rs":[
                {"range":{"start":{"line":0,"character":0},"end":{"line":0,"character":1}},"newText":"no"}
              ]
            }}"#,
        );
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].rel, "src/a.rs");
        assert_eq!(changes[0].edits.len(), 2);
        assert_eq!(changes[0].edits[0].range, range(0, 0, 0, 3));
        assert_eq!(changes[0].edits[0].new_text, "bar");
        assert_eq!(changes[0].edits[1].range, range(2, 4, 2, 7));
        assert_eq!(changes[0].edits[1].new_text, "bar");

        let document_changes = parse(
            r#"{"documentChanges":[
              {"textDocument":{"uri":"file:///proj/src/a.rs","version":2},"edits":[
                {"range":{"start":{"line":0,"character":0},"end":{"line":0,"character":1}},"newText":"x"}
              ]},
              {"kind":"rename","oldUri":"file:///proj/src/a.rs","newUri":"file:///proj/src/b.rs"},
              {"textDocument":{"uri":"file:///proj/src/b%20c.rs"},"edits":[
                {"range":{"start":{"line":1,"character":0},"end":{"line":1,"character":2}},"newText":"y"}
              ]},
              {"textDocument":{"uri":"file:///outside/c.rs"},"edits":[
                {"range":{"start":{"line":0,"character":0},"end":{"line":0,"character":1}},"newText":"no"}
              ]}
            ]}"#,
        );
        assert_eq!(document_changes.len(), 2);
        assert_eq!(document_changes[0].rel, "src/a.rs");
        assert_eq!(document_changes[0].edits[0].new_text, "x");
        assert_eq!(document_changes[1].rel, "src/b c.rs");
        assert_eq!(document_changes[1].edits[0].new_text, "y");
    }

    #[test]
    fn parses_formatting_results() {
        let edits = parse_formatting_result(&parse_json("null").unwrap());
        assert!(edits.is_empty(), "null means no edits");
        assert!(parse_formatting_result(&parse_json("{}").unwrap()).is_empty());
        let parsed = parse_formatting_result(
            &parse_json(
                r#"[
                  {"range":{"start":{"line":0,"character":0},"end":{"line":1,"character":3}},"newText":"formatted 😀"},
                  {"range":{"start":{"line":0,"character":0},"end":{"line":1,"character":3}},"newText":"formatted 😀"},
                  {"range":{"start":{"line":2,"character":0},"end":{"line":2,"character":1}}},
                  {"newText":"missing range"},
                  {"range":{"start":{"line":2,"character":0},"end":{"line":2,"character":1}},"newText":"ok"}
                ]"#,
            )
            .unwrap(),
        );
        assert_eq!(parsed.len(), 3, "duplicates and missing-range edits are dropped");
        assert_eq!(parsed[0].new_text, "formatted 😀");
        assert_eq!(parsed[0].range.start.line, 0);
        assert_eq!(parsed[0].range.end.line, 1);
        assert_eq!(parsed[1].new_text, "", "missing newText is treated as deletion");
        assert_eq!(parsed[2].new_text, "ok");
    }

    #[test]
    fn hover_and_rename_requests_require_ready_server() {
        let root = std::env::temp_dir().join(format!(
            "tinta-lsp-hover-guard-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let _ = fs::create_dir_all(&root);
        let mut manager = LspManager::new(root.clone());

        assert!(!manager.request_hover("src/main.rs", "fn main() {}", 0, 1));
        assert!(!manager.request_prepare_rename("src/main.rs", "fn main() {}", 0, 2));
        assert!(!manager.request_rename("src/main.rs", "fn main() {}", 0, "new", 3));
        let options = FormattingOptions { tab_size: 4, insert_spaces: true };
        assert!(!manager.request_formatting("src/main.rs", options, 14));
        assert!(!manager.request_hover("README.md", "x", 0, 4));
        assert!(!manager.request_formatting("README.md", options, 15));
        let init = json_to_string(&manager.initialize_params());
        assert!(init.contains("\"formatting\""), "client advertises formatting capability");

        manager.set_enabled(false);
        assert!(!manager.open_document("src/main.rs", "fn main() {}"));
        assert!(!manager.request_hover("src/main.rs", "fn main() {}", 0, 5));
        assert!(!manager.request_formatting("src/main.rs", options, 16));

        manager.set_enabled(true);
        let missing = root
            .join("definitely-not-a-real-lsp-binary")
            .to_string_lossy()
            .into_owned();
        manager.set_server_override("rust", missing, Vec::new());
        assert!(!manager.open_document("src/main.rs", "fn main() {}"));
        assert!(!manager.request_hover("src/main.rs", "fn main() {}", 0, 6));
        assert!(!manager.request_prepare_rename("src/main.rs", "fn main() {}", 0, 7));
        assert!(!manager.request_rename("src/main.rs", "fn main() {}", 0, "new", 8));
        assert!(!manager.request_formatting("src/main.rs", options, 17));
        let events = manager.poll();
        assert_eq!(events.len(), 1);
        assert!(matches!(events[0], Event::ServerUnavailable { .. }));

        manager.shutdown();
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn fake_server_hover_rename_roundtrip() {
        let Some(python) = test_python() else {
            return;
        };
        let root = std::env::temp_dir().join(format!(
            "tinta-lsp-hover-fake-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("src")).unwrap();
        let script_path = root.join("fake_hover_lsp.py");
        let script = r#"
import sys, json

stdin = sys.stdin.buffer
stdout = sys.stdout.buffer

def read_msg():
    headers = {}
    while True:
        line = stdin.readline()
        if not line:
            return None
        if line in (b"\r\n", b"\n"):
            break
        text = line.decode("utf-8", "replace").strip()
        if ":" in text:
            k, v = text.split(":", 1)
            headers[k.strip().lower()] = v.strip()
    length = int(headers.get("content-length", "0"))
    body = stdin.read(length)
    if len(body) < length:
        return None
    try:
        return json.loads(body.decode("utf-8"))
    except Exception:
        return None

def send(msg):
    body = json.dumps(msg).encode("utf-8")
    stdout.write(("Content-Length: %d\r\n\r\n" % len(body)).encode("ascii"))
    stdout.write(body)
    stdout.flush()

while True:
    msg = read_msg()
    if msg is None:
        break
    if "method" not in msg:
        continue
    method = msg.get("method")
    mid = msg.get("id")
    params = msg.get("params") or {}
    if method == "initialize":
        send({"jsonrpc": "2.0", "id": mid, "result": {"capabilities": {}}})
    elif method == "textDocument/hover":
        pos = params.get("position", {})
        line = pos.get("line", 0)
        char = pos.get("character", 0)
        if char == 4:
            send({"jsonrpc": "2.0", "id": mid, "result": None})
        else:
            send({"jsonrpc": "2.0", "id": mid, "result": {"contents": {"kind": "markdown", "value": "hover at %s:%s" % (line, char)}, "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 1}}}})
    elif method == "textDocument/prepareRename":
        send({"jsonrpc": "2.0", "id": mid, "result": {"range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 3}}, "placeholder": "foo"}})
    elif method == "textDocument/rename":
        new_name = params.get("newName")
        if new_name == "boom":
            send({"jsonrpc": "2.0", "id": mid, "error": {"code": -32603, "message": "rename boom"}})
        else:
            uri = params.get("textDocument", {}).get("uri")
            send({"jsonrpc": "2.0", "id": mid, "result": {"changes": {uri: [{"range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 1}}, "newText": new_name}]}}})
    elif method == "textDocument/formatting":
        opts = params.get("options", {})
        if opts.get("tabSize") != 4 or opts.get("insertSpaces") is not True:
            send({"jsonrpc": "2.0", "id": mid, "error": {"code": -32602, "message": "bad format options"}})
        else:
            send({"jsonrpc": "2.0", "id": mid, "result": [{"range": {"start": {"line": 0, "character": 1}, "end": {"line": 0, "character": 4}}, "newText": "FORMATTED"}]})
    elif method == "shutdown":
        if mid is not None:
            send({"jsonrpc": "2.0", "id": mid, "result": None})
    elif method == "exit":
        break
"#;
        fs::write(&script_path, script).unwrap();

        let mut manager = LspManager::new(root.clone());
        manager.set_server_override(
            "rust",
            python,
            vec![script_path.to_string_lossy().into_owned()],
        );
        assert!(manager.open_document("src/main.rs", "a😀b"));
        drive_until(&mut manager, 5000, |events| {
            events
                .iter()
                .any(|e| matches!(e, Event::Initialized { language } if language == "rust"))
        });
        assert!(manager.is_ready("rust"));

        // Byte 5 is after "a😀" => line 0, UTF-16 character 3.
        assert!(manager.request_hover("src/main.rs", "a😀b", 5, 10));
        let events = drive_until(&mut manager, 5000, |events| {
            events
                .iter()
                .any(|e| matches!(e, Event::Hover { token: 10, .. }))
        });
        let hover = events
            .iter()
            .find_map(|e| match e {
                Event::Hover {
                    token: 10,
                    language,
                    rel,
                    result,
                } => Some((language, rel, result)),
                _ => None,
            })
            .unwrap();
        assert_eq!(hover.0, "rust");
        assert_eq!(hover.1, "src/main.rs");
        assert_eq!(
            hover.2,
            &Ok(Some(Hover {
                markdown: "hover at 0:3".into(),
                range: Some(range(0, 0, 0, 1)),
            }))
        );

        assert!(manager.request_hover("src/main.rs", "a😀b", 100, 99));
        let events = drive_until(&mut manager, 5000, |events| {
            events
                .iter()
                .any(|e| matches!(e, Event::Hover { token: 99, .. }))
        });
        assert!(events.iter().any(|e| matches!(
            e,
            Event::Hover {
                token: 99,
                result: Ok(None),
                ..
            }
        )));

        assert!(manager.request_prepare_rename("src/main.rs", "a😀b", 0, 11));
        let events = drive_until(&mut manager, 5000, |events| {
            events
                .iter()
                .any(|e| matches!(e, Event::PrepareRename { token: 11, .. }))
        });
        assert!(events.iter().any(|e| matches!(
            e,
            Event::PrepareRename {
                token: 11,
                result: Ok(Some(target)),
                ..
            } if target.range == range(0, 0, 0, 3) && target.placeholder == "foo"
        )));

        assert!(manager.request_rename("src/main.rs", "a😀b", 0, "renamed", 12));
        let events = drive_until(&mut manager, 5000, |events| {
            events
                .iter()
                .any(|e| matches!(e, Event::Rename { token: 12, .. }))
        });
        assert!(events.iter().any(|e| matches!(
            e,
            Event::Rename {
                token: 12,
                language,
                rel,
                result: Ok(edits),
            } if language == "rust"
                && rel == "src/main.rs"
                && edits.len() == 1
                && edits[0].rel == "src/main.rs"
                && edits[0].edits[0].new_text == "renamed"
        )));

        assert!(manager.request_rename("src/main.rs", "a😀b", 0, "boom", 13));
        let events = drive_until(&mut manager, 5000, |events| {
            events
                .iter()
                .any(|e| matches!(e, Event::Rename { token: 13, .. }))
        });
        assert!(events.iter().any(|e| matches!(
            e,
            Event::Rename {
                token: 13,
                result: Err(message),
                ..
            } if message == "rename boom"
        )));

        assert!(manager.request_formatting(
            "src/main.rs",
            FormattingOptions { tab_size: 4, insert_spaces: true },
            14
        ));
        let events = drive_until(&mut manager, 5000, |events| {
            events
                .iter()
                .any(|e| matches!(e, Event::Formatting { token: 14, .. }))
        });
        assert!(events.iter().any(|e| matches!(
            e,
            Event::Formatting {
                token: 14,
                language,
                rel,
                result: Ok(edits),
            } if language == "rust"
                && rel == "src/main.rs"
                && edits.len() == 1
                && edits[0].new_text == "FORMATTED"
                && edits[0].range == range(0, 1, 0, 4)
        )));

        manager.shutdown();
        drop(manager);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn parses_document_and_workspace_symbols_with_fallbacks() {
        let doc = parse_json(
            r#"[
              {"name":"Root","kind":12,"range":{"start":{"line":0,"character":0},"end":{"line":2,"character":1}},"selectionRange":{"start":{"line":0,"character":4},"end":{"line":0,"character":8}},"children":[
                {"name":"Child","kind":6,"selectionRange":{"start":{"line":1,"character":2},"end":{"line":1,"character":5}}}
              ]},
              {"name":"Legacy","kind":23,"location":{"uri":"file:///proj/src/a.rs","range":{"start":{"line":3,"character":1},"end":{"line":3,"character":4}}}}
            ]"#,
        )
        .unwrap();
        let entries = parse_document_symbols_result(&doc);
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].name, "Root");
        assert_eq!(entries[0].kind, 12);
        assert_eq!(entries[0].line, 0);
        assert_eq!(entries[0].character, 4);
        assert_eq!(entries[1].name, "Child");
        assert_eq!(entries[1].kind, 6);
        assert_eq!(entries[1].line, 1);
        assert_eq!(entries[2].name, "Legacy");
        assert_eq!(entries[2].kind, 23);
        assert_eq!(entries[2].line, 3);

        let root = Path::new("/proj");
        let ws = parse_json(
            r#"[
              {"name":"Full","kind":12,"location":{"uri":"file:///proj/src/a.rs","range":{"start":{"line":2,"character":5},"end":{"line":2,"character":8}}}},
              {"name":"UriOnly","kind":5,"location":{"uri":"file:///proj/src/b.rs"}},
              {"name":"Outside","kind":12,"location":{"uri":"file:///other/c.rs","range":{"start":{"line":0,"character":0},"end":{"line":0,"character":1}}}},
              {"kind":12}
            ]"#,
        )
        .unwrap();
        let ws_entries = parse_workspace_symbols_result(root, &ws);
        assert_eq!(ws_entries.len(), 2);
        assert_eq!(ws_entries[0].rel, "src/a.rs");
        assert_eq!(ws_entries[0].line, 2);
        assert_eq!(ws_entries[0].character, 5);
        assert_eq!(ws_entries[1].rel, "src/b.rs");
        assert_eq!(ws_entries[1].line, 0);
        assert!(parse_workspace_symbols_result(root, &Json::Null).is_empty());
        assert!(parse_document_symbols_result(&Json::Null).is_empty());
    }


    #[test]
    fn rejects_malformed_positions_and_overlapping_edits() {
        let bad_type = parse_json(r#"{"line":"10","character":0}"#).unwrap();
        assert!(parse_position(&bad_type).is_none());
        let negative = parse_json(r#"{"line":-1,"character":0}"#).unwrap();
        assert!(parse_position(&negative).is_none());
        let missing = parse_json("{}").unwrap();
        assert!(parse_position(&missing).is_none());
        let good = parse_json(r#"{"line":1,"character":2}"#).unwrap();
        assert_eq!(parse_position(&good), Some(Position { line: 1, character: 2 }));

        let overlapping = vec![
            TextEdit { range: range(0, 1, 0, 2), new_text: "x".into() },
            TextEdit { range: range(0, 0, 0, 2), new_text: "y".into() },
        ];
        assert!(normalize_edits_for_text(&overlapping, "aéb").is_empty());
        let adjacent = vec![
            TextEdit { range: range(0, 0, 0, 1), new_text: "A".into() },
            TextEdit { range: range(0, 1, 0, 2), new_text: "E".into() },
        ];
        assert_eq!(normalize_edits_for_text(&adjacent, "aéb").len(), 2);
        // Equal-position zero-length inserts keep server order when applied right-to-left.
        let same = vec![
            TextEdit { range: range(0, 0, 0, 0), new_text: "A".into() },
            TextEdit { range: range(0, 0, 0, 0), new_text: "B".into() },
        ];
        let norm = normalize_edits_for_text(&same, "x");
        assert_eq!(norm.len(), 2);
        let mut applied = "x".to_string();
        for (r, t) in &norm {
            applied.replace_range(r.clone(), t);
        }
        assert_eq!(applied, "ABx");
    }

    #[test]
    fn dead_reader_reports_unavailable_and_override_can_restart_server() {
        let Some(python) = test_python() else {
            return;
        };
        let root = std::env::temp_dir().join(format!(
            "tinta-lsp-dead-reader-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let good_script = root.join("good_lsp.py");
        fs::write(
            &good_script,
            r#"import sys, json, os
def log(method):
    with open(os.path.join(os.path.dirname(os.path.abspath(__file__)), "received.log"), "a") as f:
        f.write(method + "\n")
def read_msg():
    headers = {}
    while True:
        line = sys.stdin.buffer.readline()
        if not line:
            return None
        if line in (b"\r\n", b"\n"):
            break
        text = line.decode("utf-8", "replace").strip()
        if ":" in text:
            k, v = text.split(":", 1)
            headers[k.strip().lower()] = v.strip()
    n = int(headers.get("content-length", "0"))
    body = sys.stdin.buffer.read(n)
    return json.loads(body.decode("utf-8")) if len(body) == n else None
def send(obj):
    body = json.dumps(obj).encode("utf-8")
    sys.stdout.buffer.write(b"Content-Length: %d\r\n\r\n" % len(body))
    sys.stdout.buffer.write(body)
    sys.stdout.buffer.flush()
while True:
    msg = read_msg()
    if msg is None:
        break
    method = msg.get("method")
    if method:
        log(method)
    if method == "initialize":
        send({"jsonrpc": "2.0", "id": msg.get("id"), "result": {"capabilities": {}}})
    elif method == "shutdown":
        send({"jsonrpc": "2.0", "id": msg.get("id"), "result": None})
    elif method == "exit":
        break
"#,
        )
        .unwrap();
        let bad_script = root.join("bad_reader.py");
        fs::write(
            &bad_script,
            "import time, sys\nsys.stdout.buffer.write(b'Content-Length: 999999999\\r\\n\\r\\n')\nsys.stdout.buffer.flush()\ntime.sleep(5)\n",
        )
        .unwrap();
        let mut manager = LspManager::new(root.clone());
        manager.set_server_override(
            "rust",
            python.clone(),
            vec![bad_script.to_string_lossy().into_owned()],
        );
        assert!(manager.open_document("src/main.rs", "fn main() {}"));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let mut saw_unavailable = false;
        while std::time::Instant::now() < deadline && !saw_unavailable {
            for event in manager.poll() {
                if matches!(event, Event::ServerUnavailable { ref language, .. } if language == "rust") {
                    saw_unavailable = true;
                }
            }
            if !saw_unavailable {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }
        assert!(saw_unavailable, "dead reader reported unavailable");
        assert!(!manager.is_ready("rust"));
        assert!(manager.servers.is_empty(), "dead server entry removed for respawn");

        manager.set_server_override(
            "rust",
            python,
            vec![good_script.to_string_lossy().into_owned()],
        );
        assert!(manager.open_document("src/main.rs", "fn main() {}"), "override respawns server");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::time::Instant::now() < deadline && !manager.is_ready("rust") {
            let _ = manager.poll();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(manager.is_ready("rust"), "restarted server becomes ready");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        let mut log = String::new();
        while std::time::Instant::now() < deadline {
            log = fs::read_to_string(root.join("received.log")).unwrap_or_default();
            if log.contains("textDocument/didOpen") {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(
            log.contains("textDocument/didOpen"),
            "restarted server receives didOpen, got: {log:?}"
        );
        manager.shutdown();
        let _ = fs::remove_dir_all(&root);
    }


    #[test]
    fn real_typescript_language_server_completion_smoke() {
        // Opt-in local smoke (needs typescript-language-server + a workspace with node_modules/typescript).
        let Some(workspace) = std::env::var_os("TINTA_TEST_TS_WORKSPACE") else { return };
        let workspace = PathBuf::from(workspace);
        if !workspace.join("node_modules/typescript/lib/tsserver.js").is_file() {
            return;
        }
        if std::process::Command::new("typescript-language-server").arg("--version").output().is_err() {
            return;
        }
        let root = std::env::temp_dir().join(format!("tinta-real-tsls-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        #[cfg(unix)]
        let _ = std::os::unix::fs::symlink(workspace.join("node_modules"), root.join("node_modules"));
        #[cfg(windows)]
        let _ = std::os::windows::fs::symlink_dir(
            workspace.join("node_modules"),
            root.join("node_modules"),
        );
        fs::write(
            root.join("tsconfig.json"),
            r#"{"compilerOptions":{"strict":true,"target":"ES2020","module":"ESNext"}}"#,
        )
        .unwrap();
        let src = "interface User { name: string; age: number }\nconst user: User = { name: \"a\", age: 1 };\nuser.\n";
        fs::write(root.join("app.ts"), src).unwrap();
        let mut manager = LspManager::new(root.clone());
        assert!(manager.open_document("app.ts", src), "typescript server starts");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(12);
        while std::time::Instant::now() < deadline && !manager.is_ready("typescript") {
            let _ = manager.poll();
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(manager.is_ready("typescript"), "typescript server initializes");
        let caret = src.len();
        assert!(manager.request_completion("app.ts", src, caret, 91));
        let mut labels: Vec<String> = Vec::new();
        let mut kinds: Vec<&str> = Vec::new();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(12);
        while std::time::Instant::now() < deadline && labels.is_empty() {
            for event in manager.poll() {
                if let Event::Completion { token: 91, entries, .. } = event {
                    kinds = entries.iter().map(|e| e.kind_label).collect();
                    labels = entries.into_iter().map(|e| e.label).collect();
                }
            }
            if labels.is_empty() {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        }
        assert!(labels.iter().any(|l| l == "name"), "member completion includes name: {labels:?}");
        assert!(labels.iter().any(|l| l == "age"), "member completion includes age: {labels:?}");
        let index = labels.iter().position(|l| l == "name").unwrap();
        assert!(["field", "property"].contains(&kinds[index]), "a property says so: {}", kinds[index]);
        assert!(manager.request_completion_resolve("app.ts", 91, index, 92));
        let events = drive_until(&mut manager, 12000, |events| {
            events.iter().any(|e| matches!(e, Event::CompletionResolved { token: 92, .. }))
        });
        let detail = events.iter().find_map(|e| match e {
            Event::CompletionResolved { token: 92, entry: Some(entry) } => Some(entry.detail.clone()),
            _ => None,
        });
        assert!(detail.as_deref().is_some_and(|d| d.contains("string")), "resolved detail: {detail:?}");
        manager.shutdown();
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn completion_entry_parses_docs_deprecation_defaults_and_insert_replace_edits() {
        let result = parse_json(
            r#"{
              "itemDefaults": {
                "editRange": {"start": {"line": 0, "character": 2}, "end": {"line": 0, "character": 5}},
                "insertTextFormat": 2
              },
              "items": [
                {"label": "alpha", "documentation": "Plain **docs**", "deprecated": true},
                {"label": "beta", "documentation": {"kind": "markdown", "value": "Markdown docs"}, "tags": [1], "preselect": true},
                {"label": "gamma", "labelDetails": {"detail": "()", "description": "module"}, "textEdit": {"insert": {"start": {"line": 1, "character": 0}, "end": {"line": 1, "character": 4}}, "newText": "gamma(${1:x})"}},
                {"label": "delta", "documentation": {"kind": "plaintext", "value": "   "}}
              ]
            }"#,
        )
        .unwrap();
        let entries = parse_completion_result(&result);
        assert_eq!(entries.len(), 4);
        assert_eq!(entries[0].documentation.as_deref(), Some("Plain **docs**"));
        assert!(entries[0].deprecated);
        assert!(entries[0].is_snippet);
        assert_eq!(
            entries[0].edit_range,
            Some(Range { start: Position { line: 0, character: 2 }, end: Position { line: 0, character: 5 } })
        );
        assert_eq!(entries[1].documentation.as_deref(), Some("Markdown docs"));
        assert!(entries[1].deprecated);
        assert!(entries[1].preselect);
        assert_eq!(entries[2].detail, "() · module");
        assert_eq!(
            entries[2].edit_range,
            Some(Range { start: Position { line: 1, character: 0 }, end: Position { line: 1, character: 4 } })
        );
        assert_eq!(entries[2].insert_text, "gamma(${1:x})");
        assert!(entries[2].is_snippet);
        assert_eq!(entries[3].documentation, None);
        assert!(!entries[3].deprecated);
    }

    #[test]
    fn completion_entry_preserves_text_edit_range_and_filter_text() {
        let json = parse_json(
            r#"{"label":"abs","kind":2,"insertTextFormat":1,"filterText":".abs","sortText":"11","textEdit":{"range":{"start":{"line":0,"character":14},"end":{"line":0,"character":15}},"newText":".abs"}}"#,
        )
        .unwrap();
        let entries = parse_completion_result(&Json::Array(vec![json]));
        assert_eq!(entries.len(), 1);
        let e = &entries[0];
        assert_eq!(e.label, "abs");
        assert_eq!(e.insert_text, ".abs");
        assert_eq!(e.filter_text.as_deref(), Some(".abs"));
        assert_eq!(e.sort_text.as_deref(), Some("11"));
        let r = e.edit_range.expect("textEdit.range preserved");
        assert_eq!((r.start.line, r.start.character, r.end.line, r.end.character), (0, 14, 0, 15));
    }

}
