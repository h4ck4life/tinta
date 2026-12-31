//! Built-in formatters for structured data files (JSON, YAML, XML).
//!
//! These formatters are deliberately strict about corrupting content:
//! - JSON is parsed fully and rejected with line/column errors if invalid.
//! - XML tags are balanced and mixed/text content is never reflowed.
//! - YAML normalizes indentation while preserving comments, block scalars and line content.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// Formats JSON, YAML, XML or SVG-as-XML when `rel` has a supported extension. Other files return
/// `None` so callers can fall back to LSP formatting.
pub fn format_builtin(
    rel: &str,
    text: &str,
    indent_width: usize,
    use_tabs: bool,
) -> Option<Result<String, String>> {
    let ext = Path::new(rel).extension()?.to_str()?.to_ascii_lowercase();
    let width = indent_width.clamp(1, 16);
    let indent = if use_tabs { "\t".to_string() } else { " ".repeat(width) };
    let eol = if text.contains("\r\n") { "\r\n" } else { "\n" };
    match ext.as_str() {
        "json" => Some(format_json(text, &indent, eol, width)),
        "yaml" | "yml" => Some(format_yaml(text, &indent, eol, width, use_tabs)),
        "xml" | "svg" => Some(format_xml(text, &indent, eol)),
        _ => None,
    }
}

fn line_col(text: &str, pos: usize) -> (usize, usize) {
    let prefix = &text[..pos.min(text.len())];
    let line = prefix.bytes().filter(|b| *b == b'\n').count() + 1;
    let col = prefix.rsplit('\n').next().map(|s| s.chars().count()).unwrap_or(0) + 1;
    (line, col)
}

fn push_indent(out: &mut String, unit: &str, depth: usize) {
    for _ in 0..depth {
        out.push_str(unit);
    }
}

// ---------------------------------------------------------------------------
// JSON
// ---------------------------------------------------------------------------

struct JsonParser<'a> {
    text: &'a str,
    bytes: &'a [u8],
    pos: usize,
    indent: &'a str,
    eol: &'a str,
}

impl<'a> JsonParser<'a> {
    fn error(&self, message: impl AsRef<str>) -> String {
        let (line, col) = line_col(self.text, self.pos);
        format!("There is a mistake in the JSON at line {line}, column {col}: {}.", message.as_ref())
    }

    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len() && matches!(self.bytes[self.pos], b' ' | b'\n' | b'\r' | b'\t') {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn parse_string(&mut self) -> Result<&'a str, String> {
        if self.peek() != Some(b'"') {
            return Err(self.error("expected a string"));
        }
        let start = self.pos;
        self.pos += 1;
        while self.pos < self.bytes.len() {
            match self.bytes[self.pos] {
                b'"' => {
                    self.pos += 1;
                    return Ok(&self.text[start..self.pos]);
                }
                b'\\' => {
                    self.pos += 1;
                    let Some(esc) = self.peek() else {
                        return Err(self.error("escape sequence is never closed"));
                    };
                    match esc {
                        b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't' => self.pos += 1,
                        b'u' => {
                            self.pos += 1;
                            for _ in 0..4 {
                                if !self.peek().is_some_and(|b| b.is_ascii_hexdigit()) {
                                    return Err(self.error("invalid unicode escape"));
                                }
                                self.pos += 1;
                            }
                        }
                        _ => return Err(self.error("invalid escape sequence")),
                    }
                }
                b if b < 0x20 => return Err(self.error("unescaped control character in string")),
                _ => self.pos += 1,
            }
        }
        Err(self.error("string is never closed"))
    }

    fn parse_number(&mut self, out: &mut String) -> Result<(), String> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        match self.peek() {
            Some(b'0') => {
                self.pos += 1;
                if self.peek().is_some_and(|b| b.is_ascii_digit()) {
                    return Err(self.error("leading zeros are not allowed in numbers"));
                }
            }
            Some(b'1'..=b'9') => {
                while self.peek().is_some_and(|b| b.is_ascii_digit()) {
                    self.pos += 1;
                }
            }
            _ => return Err(self.error("expected a number")),
        }
        if self.peek() == Some(b'.') {
            self.pos += 1;
            if !self.peek().is_some_and(|b| b.is_ascii_digit()) {
                return Err(self.error("expected digits after the decimal point"));
            }
            while self.peek().is_some_and(|b| b.is_ascii_digit()) {
                self.pos += 1;
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            if !self.peek().is_some_and(|b| b.is_ascii_digit()) {
                return Err(self.error("expected digits in the exponent"));
            }
            while self.peek().is_some_and(|b| b.is_ascii_digit()) {
                self.pos += 1;
            }
        }
        out.push_str(&self.text[start..self.pos]);
        Ok(())
    }

    fn parse_value(&mut self, depth: usize, out: &mut String) -> Result<(), String> {
        if depth > 512 {
            return Err(self.error("nesting is too deep"));
        }
        self.skip_ws();
        match self.peek() {
            Some(b'{') => {
                self.pos += 1;
                self.skip_ws();
                if self.peek() == Some(b'}') {
                    self.pos += 1;
                    out.push_str("{}");
                    return Ok(());
                }
                out.push('{');
                out.push_str(self.eol);
                loop {
                    self.skip_ws();
                    let key = self.parse_string()?;
                    push_indent(out, self.indent, depth + 1);
                    out.push_str(key);
                    self.skip_ws();
                    if self.peek() != Some(b':') {
                        return Err(self.error("expected `:` after object key"));
                    }
                    self.pos += 1;
                    out.push_str(": ");
                    self.parse_value(depth + 1, out)?;
                    self.skip_ws();
                    match self.peek() {
                        Some(b',') => {
                            self.pos += 1;
                            out.push(',');
                            out.push_str(self.eol);
                        }
                        Some(b'}') => {
                            self.pos += 1;
                            out.push_str(self.eol);
                            push_indent(out, self.indent, depth);
                            out.push('}');
                            return Ok(());
                        }
                        _ => return Err(self.error("expected `,` or `}` in object")),
                    }
                }
            }
            Some(b'[') => {
                self.pos += 1;
                self.skip_ws();
                if self.peek() == Some(b']') {
                    self.pos += 1;
                    out.push_str("[]");
                    return Ok(());
                }
                out.push('[');
                out.push_str(self.eol);
                loop {
                    push_indent(out, self.indent, depth + 1);
                    self.parse_value(depth + 1, out)?;
                    self.skip_ws();
                    match self.peek() {
                        Some(b',') => {
                            self.pos += 1;
                            out.push(',');
                            out.push_str(self.eol);
                        }
                        Some(b']') => {
                            self.pos += 1;
                            out.push_str(self.eol);
                            push_indent(out, self.indent, depth);
                            out.push(']');
                            return Ok(());
                        }
                        _ => return Err(self.error("expected `,` or `]` in array")),
                    }
                }
            }
            Some(b'"') => {
                let s = self.parse_string()?;
                out.push_str(s);
                Ok(())
            }
            Some(b'-' | b'0'..=b'9') => self.parse_number(out),
            Some(b't') => {
                if self.text[self.pos..].starts_with("true") {
                    self.pos += 4;
                    out.push_str("true");
                    Ok(())
                } else {
                    Err(self.error("expected a JSON value"))
                }
            }
            Some(b'f') => {
                if self.text[self.pos..].starts_with("false") {
                    self.pos += 5;
                    out.push_str("false");
                    Ok(())
                } else {
                    Err(self.error("expected a JSON value"))
                }
            }
            Some(b'n') => {
                if self.text[self.pos..].starts_with("null") {
                    self.pos += 4;
                    out.push_str("null");
                    Ok(())
                } else {
                    Err(self.error("expected a JSON value"))
                }
            }
            Some(_) => Err(self.error("expected a JSON value")),
            None => Err(self.error("the file ends too early")),
        }
    }
}

fn format_json(input: &str, indent: &str, eol: &str, _width: usize) -> Result<String, String> {
    let (bom, body) = match input.strip_prefix('\u{feff}') {
        Some(rest) => ("\u{feff}", rest),
        None => ("", input),
    };
    let had_trailing_newline = body.ends_with('\n');
    let mut out = String::new();
    out.push_str(bom);
    let mut parser = JsonParser { text: body, bytes: body.as_bytes(), pos: 0, indent, eol };
    parser.parse_value(0, &mut out)?;
    parser.skip_ws();
    if parser.pos != parser.bytes.len() {
        return Err(parser.error("unexpected content after the JSON value"));
    }
    if had_trailing_newline {
        out.push_str(eol);
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// XML
// ---------------------------------------------------------------------------

pub(crate) enum XmlNode {
    Element { open: String, close: Option<String>, self_closing: bool, children: Vec<XmlNode> },
    Raw(String),
    Text(String),
}

/// Parses an XML document into its top-level nodes. The XML formatter and Cobertura coverage
/// parser share the same balanced-tag, comment, CDATA and DOCTYPE handling.
pub(crate) fn parse_xml_document(input: &str) -> Result<Vec<XmlNode>, String> {
    let (_, body) = match input.strip_prefix('\u{feff}') {
        Some(rest) => ("\u{feff}", rest),
        None => ("", input),
    };
    let mut parser = XmlParser { text: body, bytes: body.as_bytes(), pos: 0 };
    parser.parse_nodes(None, 0)
}

struct XmlParser<'a> {
    text: &'a str,
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> XmlParser<'a> {
    fn error_at(&self, pos: usize, message: impl AsRef<str>) -> String {
        let (line, col) = line_col(self.text, pos);
        format!("There is a mistake in the XML at line {line}, column {col}: {}.", message.as_ref())
    }

    fn error(&self, message: impl AsRef<str>) -> String {
        self.error_at(self.pos, message)
    }

    fn starts(&self, s: &str) -> bool {
        self.text[self.pos..].starts_with(s)
    }

    fn find(&self, s: &str, from: usize) -> Option<usize> {
        self.text[from..].find(s).map(|i| from + i)
    }

    fn parse_tag_raw(&mut self) -> Result<String, String> {
        let start = self.pos;
        self.pos += 1; // '<'
        let mut quote: Option<u8> = None;
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if let Some(q) = quote {
                self.pos += 1;
                if b == q {
                    quote = None;
                }
            } else {
                match b {
                    b'"' | b'\'' => {
                        quote = Some(b);
                        self.pos += 1;
                    }
                    b'>' => {
                        self.pos += 1;
                        return Ok(self.text[start..self.pos].to_string());
                    }
                    b'<' => return Err(self.error("unexpected `<` inside tag")),
                    _ => self.pos += 1,
                }
            }
        }
        Err(self.error_at(start, "tag is never closed"))
    }

    fn parse_doctype_raw(&mut self) -> Result<String, String> {
        let start = self.pos;
        self.pos += 2; // <!
        let mut quote: Option<u8> = None;
        let mut brackets = 0usize;
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if let Some(q) = quote {
                if b == q {
                    quote = None;
                }
                self.pos += 1;
            } else {
                match b {
                    b'"' | b'\'' => {
                        quote = Some(b);
                        self.pos += 1;
                    }
                    b'[' => {
                        brackets += 1;
                        self.pos += 1;
                    }
                    b']' => {
                        brackets = brackets.saturating_sub(1);
                        self.pos += 1;
                    }
                    b'>' if brackets == 0 => {
                        self.pos += 1;
                        return Ok(self.text[start..self.pos].to_string());
                    }
                    _ => self.pos += 1,
                }
            }
        }
        Err(self.error_at(start, "declaration is never closed"))
    }

    fn parse_nodes(&mut self, stop_tag: Option<&str>, depth: usize) -> Result<Vec<XmlNode>, String> {
        if depth > 256 {
            return Err(self.error("nesting is too deep"));
        }
        let mut nodes = Vec::new();
        while self.pos < self.bytes.len() {
            if self.bytes[self.pos] != b'<' {
                let start = self.pos;
                while self.pos < self.bytes.len() && self.bytes[self.pos] != b'<' {
                    self.pos += 1;
                }
                nodes.push(XmlNode::Text(self.text[start..self.pos].to_string()));
                continue;
            }
            if self.starts("<!--") {
                let start = self.pos;
                let Some(end) = self.find("-->", self.pos + 4) else {
                    return Err(self.error_at(start, "comment is never closed"));
                };
                self.pos = end + 3;
                nodes.push(XmlNode::Raw(self.text[start..self.pos].to_string()));
            } else if self.starts("<![CDATA[") {
                let start = self.pos;
                let Some(end) = self.find("]]>", self.pos + 9) else {
                    return Err(self.error_at(start, "CDATA section is never closed"));
                };
                self.pos = end + 3;
                nodes.push(XmlNode::Raw(self.text[start..self.pos].to_string()));
            } else if self.starts("<?") {
                let start = self.pos;
                let Some(end) = self.find("?>", self.pos + 2) else {
                    return Err(self.error_at(start, "processing instruction is never closed"));
                };
                self.pos = end + 2;
                nodes.push(XmlNode::Raw(self.text[start..self.pos].to_string()));
            } else if self.starts("<!") {
                let raw = self.parse_doctype_raw()?;
                nodes.push(XmlNode::Raw(raw));
            } else if self.starts("</") {
                let start = self.pos;
                let Some(end) = self.find(">", self.pos + 2) else {
                    return Err(self.error_at(start, "closing tag is never closed"));
                };
                let name = self.text[self.pos + 2..end].trim().to_string();
                self.pos = end + 1;
                let Some(expected) = stop_tag else {
                    return Err(self.error_at(start, format!("unexpected closing tag </{name}>")));
                };
                if name != expected {
                    return Err(self.error_at(start, format!("expected </{expected}> but found </{name}>")));
                }
                return Ok(nodes);
            } else {
                let start = self.pos;
                let raw = self.parse_tag_raw()?;
                let inner = raw[1..raw.len() - 1].trim();
                let self_closing = inner.ends_with('/');
                let inner = if self_closing { inner[..inner.len() - 1].trim_end() } else { inner };
                let name: String = inner
                    .chars()
                    .take_while(|c| !c.is_whitespace() && !matches!(c, '/' | '>' | '<'))
                    .collect();
                if name.is_empty() {
                    return Err(self.error_at(start, "missing tag name"));
                }
                if self_closing {
                    nodes.push(XmlNode::Element {
                        open: normalize_xml_tag(&raw),
                        close: None,
                        self_closing: true,
                        children: Vec::new(),
                    });
                } else {
                    let children = self.parse_nodes(Some(&name), depth + 1)?;
                    nodes.push(XmlNode::Element {
                        open: normalize_xml_tag(&raw),
                        close: Some(format!("</{name}>")),
                        self_closing: false,
                        children,
                    });
                }
            }
        }
        if let Some(tag) = stop_tag {
            return Err(self.error(format!("unclosed <{tag}> element")));
        }
        Ok(nodes)
    }
}

/// Collapse whitespace between attributes while preserving quoted values and tag spelling.
fn normalize_xml_tag(raw: &str) -> String {
    let mut out = String::new();
    let mut quote: Option<char> = None;
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        if let Some(q) = quote {
            out.push(ch);
            if ch == q {
                quote = None;
            }
            continue;
        }
        match ch {
            '"' | '\'' => {
                quote = Some(ch);
                out.push(ch);
            }
            c if c.is_whitespace() => {
                if !out.is_empty() && !out.ends_with(' ') {
                    out.push(' ');
                }
            }
            '>' => {
                if out.ends_with(' ') {
                    out.pop();
                }
                out.push('>');
            }
            '/' if chars.peek() == Some(&'>') => {
                if out.ends_with(' ') {
                    out.pop();
                }
                out.push('/');
            }
            _ => out.push(ch),
        }
    }
    out
}

fn xml_nodes_have_text(nodes: &[XmlNode]) -> bool {
    nodes.iter().any(|n| match n {
        XmlNode::Text(t) => !t.trim().is_empty(),
        XmlNode::Raw(raw) => raw.starts_with("<![CDATA["),
        _ => false,
    })
}

fn render_xml_inline(nodes: &[XmlNode], out: &mut String) {
    for node in nodes {
        match node {
            XmlNode::Text(t) => out.push_str(t),
            XmlNode::Raw(raw) => out.push_str(raw),
            XmlNode::Element { open, close, self_closing, children } => {
                out.push_str(open);
                if !*self_closing {
                    render_xml_inline(children, out);
                    if let Some(close) = close {
                        out.push_str(close);
                    }
                }
            }
        }
    }
}

fn render_xml_node(node: &XmlNode, depth: usize, out: &mut String, indent: &str, eol: &str) {
    match node {
        XmlNode::Text(t) => {
            if !t.trim().is_empty() {
                out.push_str(t.trim());
            }
        }
        XmlNode::Raw(raw) => out.push_str(raw),
        XmlNode::Element { open, close, self_closing, children, .. } => {
            out.push_str(open);
            if *self_closing {
                return;
            }
            let meaningful: Vec<&XmlNode> = children
                .iter()
                .filter(|n| !matches!(n, XmlNode::Text(t) if t.trim().is_empty()))
                .collect();
            if xml_nodes_have_text(children) {
                // Mixed or text content: preserve exact text whitespace inside the element.
                render_xml_inline(children, out);
                if let Some(close) = close {
                    out.push_str(close);
                }
            } else if meaningful.is_empty() {
                if let Some(close) = close {
                    out.push_str(close);
                }
            } else {
                out.push_str(eol);
                for child in meaningful {
                    push_indent(out, indent, depth + 1);
                    render_xml_node(child, depth + 1, out, indent, eol);
                    out.push_str(eol);
                }
                push_indent(out, indent, depth);
                if let Some(close) = close {
                    out.push_str(close);
                }
            }
        }
    }
}

fn format_xml(input: &str, indent: &str, eol: &str) -> Result<String, String> {
    let (bom, body) = match input.strip_prefix('\u{feff}') {
        Some(rest) => ("\u{feff}", rest),
        None => ("", input),
    };
    let had_trailing_newline = body.ends_with('\n');
    let mut parser = XmlParser { text: body, bytes: body.as_bytes(), pos: 0 };
    let nodes = parser.parse_nodes(None, 0)?;
    let meaningful: Vec<&XmlNode> = nodes
        .iter()
        .filter(|n| match n {
            XmlNode::Text(t) => !t.trim().is_empty(),
            _ => true,
        })
        .collect();
    if meaningful.is_empty() {
        return Err("The file has no XML in it.".to_string());
    }
    let mut out = String::new();
    out.push_str(bom);
    for (i, node) in meaningful.iter().enumerate() {
        if i > 0 {
            out.push_str(eol);
        }
        render_xml_node(node, 0, &mut out, indent, eol);
    }
    if had_trailing_newline {
        out.push_str(eol);
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// YAML
// ---------------------------------------------------------------------------

/// Cuts a YAML comment (`#` at line start or after whitespace) outside quotes.
fn yaml_without_comment(line: &str) -> &str {
    let mut quote: Option<char> = None;
    let mut chars = line.char_indices().peekable();
    while let Some((i, ch)) = chars.next() {
        match quote {
            Some('"') => {
                if ch == '\\' {
                    chars.next();
                } else if ch == '"' {
                    quote = None;
                }
            }
            Some('\'') => {
                if ch == '\'' {
                    if chars.peek().is_some_and(|(_, next)| *next == '\'') {
                        chars.next();
                    } else {
                        quote = None;
                    }
                }
            }
            _ => match ch {
                '"' | '\'' => quote = Some(ch),
                '#' if i == 0 || line[..i].chars().next_back().is_some_and(char::is_whitespace) => {
                    return &line[..i];
                }
                _ => {}
            },
        }
    }
    line
}

fn yaml_block_scalar_header(line: &str) -> bool {
    let code = yaml_without_comment(line).trim_end();
    let Some(token) = code.split_whitespace().next_back() else { return false };
    let mut chars = token.chars();
    let Some(first) = chars.next() else { return false };
    if !matches!(first, '|' | '>') {
        return false;
    }
    chars.all(|c| c.is_ascii_digit() || matches!(c, '+' | '-'))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum YamlKind {
    Blank,
    Comment,
    Structural,
    BlockContent { header_old: usize },
}

fn yaml_leading_spaces(line: &str) -> usize {
    line.bytes().take_while(|b| *b == b' ').count()
}

fn format_yaml(
    input: &str,
    indent: &str,
    eol: &str,
    width: usize,
    use_tabs: bool,
) -> Result<String, String> {
    let had_trailing_newline = input.ends_with('\n');
    let mut raw_lines: Vec<&str> = input.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l)).collect();
    if had_trailing_newline {
        raw_lines.pop();
    }
    let mut kinds: Vec<YamlKind> = Vec::with_capacity(raw_lines.len());
    let mut structural_levels: BTreeSet<usize> = BTreeSet::new();
    let mut block_header_old: Option<usize> = None;

    for (idx, raw) in raw_lines.iter().enumerate() {
        let indent = yaml_leading_spaces(raw);
        let rest = &raw[indent..];
        if let Some(header_old) = block_header_old {
            if rest.trim().is_empty() {
                kinds.push(YamlKind::BlockContent { header_old });
                continue;
            }
            if indent > header_old {
                kinds.push(YamlKind::BlockContent { header_old });
                continue;
            }
            block_header_old = None;
        }
        if rest.starts_with('\t') {
            return Err(format!(
                "There is a mistake in the YAML at line {}: it is indented with a tab, and YAML only allows spaces.",
                idx + 1
            ));
        }
        if rest.trim().is_empty() {
            kinds.push(YamlKind::Blank);
            continue;
        }
        let trimmed = raw.trim_end();
        if trimmed.starts_with('#') {
            // A comment after leading whitespace is handled by the same check below.
            kinds.push(YamlKind::Comment);
            continue;
        }
        if rest.starts_with('#') {
            kinds.push(YamlKind::Comment);
            continue;
        }
        structural_levels.insert(indent);
        kinds.push(YamlKind::Structural);
        if yaml_block_scalar_header(trimmed) {
            block_header_old = Some(indent);
        }
    }

    let levels: Vec<usize> = structural_levels.into_iter().collect();
    let depth_for = |indent: usize| -> usize {
        levels.iter().position(|l| *l == indent).unwrap_or(0)
    };
    let nearest_depth = |indent: usize| -> usize {
        levels
            .iter()
            .rposition(|l| *l <= indent)
            .map(|i| i)
            .unwrap_or(0)
    };

    let mut out = String::new();
    for (idx, raw) in raw_lines.iter().enumerate() {
        let kind = kinds[idx];
        if idx > 0 {
            out.push_str(eol);
        }
        match kind {
            YamlKind::Blank => {}
            YamlKind::Structural => {
                let indent_count = yaml_leading_spaces(raw);
                let depth = depth_for(indent_count);
                let line = raw.trim_end();
                let body = &line[indent_count..];
                if use_tabs {
                    out.push_str(&"\t".repeat(depth));
                } else {
                    out.push_str(&indent.repeat(depth));
                }
                out.push_str(body);
            }
            YamlKind::Comment => {
                let indent_count = yaml_leading_spaces(raw);
                let depth = nearest_depth(indent_count);
                if use_tabs {
                    out.push_str(&"\t".repeat(depth));
                } else {
                    out.push_str(&indent.repeat(depth));
                }
                out.push_str(raw.trim_end().trim_start());
            }
            YamlKind::BlockContent { header_old } => {
                // Find the new header column by locating the nearest preceding structural line.
                let header_new_cols = if let Some(line_idx) = (0..idx)
                    .rev()
                    .find(|i| kinds[*i] == YamlKind::Structural)
                {
                    let header_depth = depth_for(yaml_leading_spaces(raw_lines[line_idx]));
                    header_depth * width
                } else {
                    0
                };
                if raw.trim().is_empty() {
                    // Preserve trailing spaces on blank lines only if they were literal content.
                    out.push_str(raw.trim_end_matches('\r'));
                } else {
                    let lead = yaml_leading_spaces(raw);
                    let relative = lead.saturating_sub(header_old);
                    let new_lead = header_new_cols + relative;
                    out.push_str(&" ".repeat(new_lead));
                    out.push_str(&raw[lead..]);
                }
            }
        }
    }
    if had_trailing_newline {
        out.push_str(eol);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_formats_objects_arrays_and_preserves_tokens_and_eol() {
        let src = "{\"b\":[1,2,{\"c\":true,\"d\":null}],\"a\":\"x\\u00e9\\n\",\"num\":-1.25e+3,\"empty\":{},\"arr\":[]}\n";
        let out = format_builtin("config.json", src, 2, false).unwrap().unwrap();
        let expected = "{\n  \"b\": [\n    1,\n    2,\n    {\n      \"c\": true,\n      \"d\": null\n    }\n  ],\n  \"a\": \"x\\u00e9\\n\",\n  \"num\": -1.25e+3,\n  \"empty\": {},\n  \"arr\": []\n}\n";
        assert_eq!(out, expected);
        assert_eq!(format_builtin("config.json", &out, 2, false).unwrap().unwrap(), out, "idempotent");

        let crlf = "{\"a\":1}\r\n";
        let out_crlf = format_builtin("a.json", crlf, 4, false).unwrap().unwrap();
        assert_eq!(out_crlf, "{\r\n    \"a\": 1\r\n}\r\n");
        let tabs = format_builtin("a.json", "{\"a\":{\"b\":[]}}", 4, true).unwrap().unwrap();
        assert_eq!(tabs, "{\n\t\"a\": {\n\t\t\"b\": []\n\t}\n}");
        assert!(format_builtin("notes.txt", "x", 2, false).is_none());
    }

    #[test]
    fn json_rejects_invalid_and_deeply_nested_input_without_panicking() {
        for bad in ["", "{", "{\"a\":}", "[1,]", "{\"a\": 01}", "{\"a\": \"\\q\"}", "true false", "{\"a\":1} x"] {
            let err = format_builtin("bad.json", bad, 2, false).unwrap().unwrap_err();
            assert!(err.starts_with("There is a mistake in the JSON at line "), "error for {bad:?}: {err}");
        }
        let deep = format!("{}0{}", "[".repeat(600), "]".repeat(600));
        let err = format_builtin("deep.json", &deep, 2, false).unwrap().unwrap_err();
        assert!(err.contains("too deep"), "{err}");
    }

    #[test]
    fn xml_formats_structure_and_preserves_mixed_content_attributes_and_comments() {
        let src = "<?xml version=\"1.0\"?><root  a=\"1  2\"  b='3'><item>x</item><empty /><!-- note --><p>Hello <b>world</b> !</p><data><![CDATA[a < b]]></data></root>";
        let out = format_builtin("doc.xml", src, 2, false).unwrap().unwrap();
        let expected = "<?xml version=\"1.0\"?>\n<root a=\"1  2\" b='3'>\n  <item>x</item>\n  <empty/>\n  <!-- note -->\n  <p>Hello <b>world</b> !</p>\n  <data><![CDATA[a < b]]></data>\n</root>";
        assert_eq!(out, expected);
        assert_eq!(format_builtin("doc.xml", &out, 2, false).unwrap().unwrap(), out, "idempotent");

        let crlf = "<a>\n  <b/>\n</a>\r\n";
        let out_crlf = format_builtin("doc.xml", crlf, 4, false).unwrap().unwrap();
        assert_eq!(out_crlf, "<a>\r\n    <b/>\r\n</a>\r\n");
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><rect width="8" height="8" fill="#00ff00"/></svg>"##;
        let formatted_svg = format_builtin("icon.svg", svg, 2, false).unwrap().unwrap();
        assert!(formatted_svg.contains("\n  <rect width=\"8\" height=\"8\" fill=\"#00ff00\"/>\n"));
        assert_eq!(format_builtin("icon.svg", &formatted_svg, 2, false).unwrap().unwrap(), formatted_svg);
    }

    #[test]
    fn xml_reports_mismatched_unclosed_and_empty_documents() {
        for bad in ["<a><b></a>", "<a>", "</a>", "<a", "<!-- open", "<a><b/></a><"] {
            let err = format_builtin("bad.xml", bad, 2, false).unwrap().unwrap_err();
            assert!(err.starts_with("There is a mistake in the XML at line "), "error for {bad:?}: {err}");
        }
        assert!(format_builtin("empty.xml", "   \n", 2, false).unwrap().is_err());
    }

    #[test]
    fn yaml_normalizes_indentation_and_preserves_comments_block_scalars_and_eol() {
        let src = "root:\n  # comment\n  list:\n    - one\n    - two:\n        nested: true\n  script: |\n      line one\n        indented\n\n  tail: value   \n";
        let out = format_builtin("config.yaml", src, 2, false).unwrap().unwrap();
        let expected = "root:\n  # comment\n  list:\n    - one\n    - two:\n      nested: true\n  script: |\n      line one\n        indented\n\n  tail: value\n";
        assert_eq!(out, expected);
        assert_eq!(format_builtin("config.yaml", &out, 2, false).unwrap().unwrap(), out, "idempotent");

        let four = format_builtin("config.yml", src, 4, false).unwrap().unwrap();
        assert!(four.contains("\n    # comment\n    list:\n        - one"));
        assert!(four.contains("\n    script: |\n        line one\n          indented"));
        assert!(four.contains("\n    tail: value\n"));
        assert_eq!(format_builtin("config.yaml", &four, 4, false).unwrap().unwrap(), four, "idempotent");

        let crlf = "a:\n  b: 1\r\n";
        assert_eq!(
            format_builtin("a.yaml", crlf, 2, false).unwrap().unwrap(),
            "a:\r\n  b: 1\r\n"
        );
        let tabs = format_builtin("a.yaml", "a:\n  b:\n    - x\n", 4, true).unwrap().unwrap();
        assert_eq!(tabs, "a:\n\tb:\n\t\t- x\n");
    }

    #[cfg(unix)]
    #[test]
    fn external_plan_prefers_project_local_tools_and_builds_stdin_args() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("tinta-format-plan-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("node_modules/.bin")).unwrap();
        std::fs::create_dir_all(dir.join(".venv/bin")).unwrap();
        let prettier = dir.join("node_modules/.bin/prettier");
        let ruff = dir.join(".venv/bin/ruff");
        for path in [&prettier, &ruff] {
            std::fs::write(path, "#!/bin/sh\ncat\n").unwrap();
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let js = external_format_plan(&dir, "src/app.ts").expect("prettier plan");
        assert_eq!(js.name, "prettier");
        assert_eq!(js.program, prettier);
        assert_eq!(js.args, vec!["--stdin-filepath".to_string(), "{file}".to_string()]);
        let py = external_format_plan(&dir, "tool.py").expect("ruff plan");
        assert_eq!(py.name, "ruff");
        assert_eq!(py.program, ruff);
        assert_eq!(py.args, vec!["format".to_string(), "--stdin-filename".to_string(), "{file}".to_string(), "-".to_string()]);
        assert!(external_format_plan(&dir, "notes.txt").is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn yaml_rejects_tab_indentation_and_handles_empty_input() {
        let err = format_builtin("bad.yaml", "a:\n\tb: 1\n", 2, false).unwrap().unwrap_err();
        assert!(err.contains("tab"), "{err}");
        assert_eq!(format_builtin("empty.yaml", "", 2, false).unwrap().unwrap(), "");
        assert_eq!(format_builtin("comment.yaml", "# hi\n", 2, false).unwrap().unwrap(), "# hi\n");
    }
}

// ---------------------------------------------------------------------------
// External formatter adapters
// ---------------------------------------------------------------------------

/// A command-line formatter invocation. `{file}` in `args` is replaced with the
/// workspace-relative file path so tools that infer a parser or config from the filename work.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FormatterPlan {
    pub name: String,
    pub program: PathBuf,
    pub args: Vec<String>,
}

impl FormatterPlan {
    pub fn new(name: &str, program: impl Into<PathBuf>, args: &[&str]) -> Self {
        Self {
            name: name.to_string(),
            program: program.into(),
            args: args.iter().map(|s| s.to_string()).collect(),
        }
    }
}

fn ext_of(rel: &str) -> Option<String> {
    Path::new(rel).extension()?.to_str().map(|s| s.to_ascii_lowercase())
}

fn formatter_env_key(ext: &str) -> Option<&'static str> {
    Some(match ext {
        "rs" => "RUST",
        "py" => "PYTHON",
        "js" | "mjs" | "cjs" | "jsx" => "JAVASCRIPT",
        "ts" | "tsx" => "TYPESCRIPT",
        "go" => "GO",
        "c" | "h" | "cc" | "cpp" | "cxx" | "hpp" | "hh" => "CPP",
        "java" => "JAVA",
        "lua" => "LUA",
        "sh" | "bash" | "zsh" => "SHELL",
        "css" | "scss" => "CSS",
        "html" | "htm" => "HTML",
        "md" | "markdown" | "mdx" => "MARKDOWN",
        "jsonc" => "JSONC",
        _ => return None,
    })
}

fn env_formatter_plan(ext: &str) -> Option<FormatterPlan> {
    let key = format!("TINTA_FORMAT_{}", formatter_env_key(ext)?);
    let raw = std::env::var(key).ok()?;
    let mut parts = raw.split_whitespace();
    let program = parts.next()?.to_string();
    let args: Vec<String> = parts.map(str::to_string).collect();
    let name = Path::new(&program)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("formatter")
        .to_string();
    Some(FormatterPlan { name, program: PathBuf::from(program), args })
}

fn executable_name(name: &str) -> Vec<String> {
    if cfg!(windows) {
        vec![
            format!("{name}.exe"),
            format!("{name}.cmd"),
            format!("{name}.bat"),
            name.to_string(),
        ]
    } else {
        vec![name.to_string()]
    }
}

fn find_on_path(name: &str) -> Option<PathBuf> {
    for dir in std::env::split_paths(crate::proc::search_path()) {
        for candidate in executable_name(name) {
            let p = dir.join(&candidate);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

fn local_tool_paths(root: &Path, tool: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for base in [".venv", "venv"] {
        for sub in ["bin", "Scripts"] {
            for name in executable_name(tool) {
                out.push(root.join(base).join(sub).join(&name));
            }
        }
    }
    out.into_iter().filter(|p| p.is_file()).collect()
}

fn find_local_prettier(root: &Path) -> Option<PathBuf> {
    for name in executable_name("prettier") {
        let p = root.join("node_modules").join(".bin").join(name);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

fn rustfmt_edition(root: &Path) -> String {
    let Ok(cargo) = std::fs::read_to_string(root.join("Cargo.toml")) else {
        return "2021".to_string();
    };
    let mut in_package = false;
    for line in cargo.lines() {
        let t = line.trim();
        if t.starts_with('[') {
            in_package = t == "[package]";
        }
        if in_package && t.starts_with("edition") {
            if let Some(start) = t.find('"') {
                if let Some(end) = t[start + 1..].find('"') {
                    let ed = &t[start + 1..start + 1 + end];
                    if matches!(ed, "2015" | "2018" | "2021" | "2024") {
                        return ed.to_string();
                    }
                }
            }
        }
    }
    "2021".to_string()
}

/// Auto-detects an external formatter for `rel` using project-local binaries first
/// (`node_modules/.bin`, `.venv`, `venv`) and then `PATH`. Runs with the workspace root as the
/// working directory so tools pick up project configuration automatically.
pub fn external_format_plan(root: &Path, rel: &str) -> Option<FormatterPlan> {
    let ext = ext_of(rel)?;
    if let Some(env_plan) = env_formatter_plan(&ext) {
        return Some(env_plan);
    }
    match ext.as_str() {
        "rs" => {
            let program = find_on_path("rustfmt")?;
            let edition = rustfmt_edition(root);
            Some(FormatterPlan::new("rustfmt", program, &["--edition", &edition]))
        }
        "py" => {
            let mut candidates: Vec<FormatterPlan> = Vec::new();
            // Project-local tools win over tools elsewhere on PATH.
            for (tool, run) in [("ruff", "ruff"), ("black", "black")] {
                if let Some(program) = local_tool_paths(root, tool).into_iter().next() {
                    let args = if run == "ruff" {
                        vec!["format", "--stdin-filename", "{file}", "-"]
                    } else {
                        vec!["-q", "--stdin-filename", "{file}", "-"]
                    };
                    candidates.push(FormatterPlan::new(tool, program, &args));
                }
            }
            if candidates.is_empty() {
                for (tool, run) in [("ruff", "ruff"), ("black", "black")] {
                    if let Some(program) = find_on_path(tool) {
                        let args = if run == "ruff" {
                            vec!["format", "--stdin-filename", "{file}", "-"]
                        } else {
                            vec!["-q", "--stdin-filename", "{file}", "-"]
                        };
                        candidates.push(FormatterPlan::new(tool, program, &args));
                    }
                }
            }
            candidates.into_iter().next()
        }
        "js" | "mjs" | "cjs" | "jsx" | "ts" | "tsx" | "css" | "scss" | "html" | "htm"
        | "md" | "markdown" | "mdx" | "vue" | "jsonc" => {
            if let Some(program) = find_local_prettier(root).or_else(|| find_on_path("prettier")) {
                return Some(FormatterPlan::new("prettier", program, &["--stdin-filepath", "{file}"]));
            }
            if matches!(ext.as_str(), "js" | "mjs" | "cjs" | "jsx" | "ts" | "tsx") {
                if let Some(program) = find_on_path("clang-format") {
                    return Some(FormatterPlan::new("clang-format", program, &["--assume-filename", "{file}"]));
                }
            }
            None
        }
        "go" => Some(FormatterPlan::new("gofmt", find_on_path("gofmt")?, &[])),
        "c" | "h" | "cc" | "cpp" | "cxx" | "hpp" | "hh" | "java" => Some(FormatterPlan::new(
            "clang-format",
            find_on_path("clang-format")?,
            &["--assume-filename", "{file}"],
        )),
        "lua" => Some(FormatterPlan::new("stylua", find_on_path("stylua")?, &["-"])),
        "sh" | "bash" | "zsh" => Some(FormatterPlan::new("shfmt", find_on_path("shfmt")?, &[])),
        _ => None,
    }
}

fn first_nonempty_line(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("").chars().take(240).collect()
}

fn format_stdin_with_plan(
    root: &Path,
    rel: &str,
    text: &str,
    plan: &FormatterPlan,
    timeout: Duration,
) -> Result<String, String> {
    let mut args: Vec<OsString> = plan
        .args
        .iter()
        .map(|arg| OsString::from(arg.replace("{file}", rel)))
        .collect();
    let is_batch = cfg!(windows)
        && plan
            .program
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("cmd") || e.eq_ignore_ascii_case("bat"));
    let mut cmd = if is_batch {
        let mut c = crate::proc::command("cmd");
        c.arg("/C").arg(&plan.program);
        c
    } else {
        crate::proc::command(&plan.program)
    };
    if is_batch {
        let mut all: Vec<OsString> = Vec::new();
        all.extend(args.drain(..));
        cmd.args(all);
    } else {
        cmd.args(args);
    }
    if root.is_dir() {
        cmd.current_dir(root);
    }
    cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd
        .spawn()
        .map_err(|e| crate::explain::detailed(&format!("The formatter {} could not be started.", plan.name), e))?;
    let Some(mut stdin) = child.stdin.take() else {
        let _ = child.kill();
        return Err(format!("The formatter {} could not be started.", plan.name));
    };
    let input = text.as_bytes().to_vec();
    let writer = std::thread::spawn(move || {
        let _ = stdin.write_all(&input);
        let _ = stdin.flush();
    });
    let mut stdout_pipe = child.stdout.take();
    let mut stderr_pipe = child.stderr.take();
    let (tx_out, rx_out) = mpsc::channel();
    let (tx_err, rx_err) = mpsc::channel();
    if let Some(pipe) = stdout_pipe.take() {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let mut reader = pipe;
            let _ = reader.read_to_end(&mut buf);
            let _ = tx_out.send(buf);
        });
    }
    if let Some(pipe) = stderr_pipe.take() {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let mut reader = pipe;
            let _ = reader.read_to_end(&mut buf);
            let _ = tx_err.send(buf);
        });
    }
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(5)),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(crate::explain::detailed(&format!("The formatter {} stopped unexpectedly.", plan.name), e));
            }
        }
    };
    let _ = writer.join();
    let stdout = rx_out.recv_timeout(Duration::from_secs(1)).unwrap_or_default();
    let stderr = rx_err.recv_timeout(Duration::from_secs(1)).unwrap_or_default();
    let Some(status) = status else {
        return Err(format!("The formatter {} took longer than {} seconds.", plan.name, timeout.as_secs()));
    };
    let refused = |said: String, otherwise: String| {
        let plain = format!("The formatter {} could not read the file. There may be a mistake in the code.", plan.name);
        crate::explain::detailed(&plain, if said.is_empty() { otherwise } else { said })
    };
    if !status.success() {
        return Err(refused(first_nonempty_line(&stderr), format!("{} exited with {status}", plan.name)));
    }
    if stdout.is_empty() && !text.is_empty() {
        return Err(refused(first_nonempty_line(&stderr), format!("{} produced no output", plan.name)));
    }
    let mut out = String::from_utf8(stdout).map_err(|_| format!("The formatter {} returned something that is not text.", plan.name))?;
    let had_bom = text.starts_with('\u{feff}');
    if had_bom && !out.starts_with('\u{feff}') {
        out.insert(0, '\u{feff}');
    }
    if text.contains("\r\n") {
        out = out.replace("\r\n", "\n").replace('\n', "\r\n");
    }
    Ok(out)
}

/// Runs a formatter command with `text` on stdin and returns its formatted stdout.
pub fn run_external_formatter(
    root: &Path,
    rel: &str,
    text: &str,
    plan: &FormatterPlan,
) -> Result<String, String> {
    format_stdin_with_plan(root, rel, text, plan, Duration::from_secs(10))
}
