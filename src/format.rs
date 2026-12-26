//! Built-in formatters for structured data files (JSON, YAML, XML).
//!
//! These formatters are deliberately strict about corrupting content:
//! - JSON is parsed fully and rejected with line/column errors if invalid.
//! - XML tags are balanced and mixed/text content is never reflowed.
//! - YAML normalizes indentation while preserving comments, block scalars and line content.

use std::collections::BTreeSet;
use std::path::Path;

/// Formats JSON, YAML or XML when `rel` has a supported extension. Other files return `None`
/// so callers can fall back to LSP formatting.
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
        "xml" => Some(format_xml(text, &indent, eol)),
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
        format!("Invalid JSON at line {line}, column {col}: {}", message.as_ref())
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
                        return Err(self.error("unterminated escape sequence"));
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
        Err(self.error("unterminated string"))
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
            None => Err(self.error("unexpected end of input")),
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

enum XmlNode {
    Element { open: String, close: Option<String>, self_closing: bool, children: Vec<XmlNode> },
    Raw(String),
    Text(String),
}

struct XmlParser<'a> {
    text: &'a str,
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> XmlParser<'a> {
    fn error_at(&self, pos: usize, message: impl AsRef<str>) -> String {
        let (line, col) = line_col(self.text, pos);
        format!("Invalid XML at line {line}, column {col}: {}", message.as_ref())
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
        Err(self.error_at(start, "unterminated tag"))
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
        Err(self.error_at(start, "unterminated declaration"))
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
                    return Err(self.error_at(start, "unterminated comment"));
                };
                self.pos = end + 3;
                nodes.push(XmlNode::Raw(self.text[start..self.pos].to_string()));
            } else if self.starts("<![CDATA[") {
                let start = self.pos;
                let Some(end) = self.find("]]>", self.pos + 9) else {
                    return Err(self.error_at(start, "unterminated CDATA section"));
                };
                self.pos = end + 3;
                nodes.push(XmlNode::Raw(self.text[start..self.pos].to_string()));
            } else if self.starts("<?") {
                let start = self.pos;
                let Some(end) = self.find("?>", self.pos + 2) else {
                    return Err(self.error_at(start, "unterminated processing instruction"));
                };
                self.pos = end + 2;
                nodes.push(XmlNode::Raw(self.text[start..self.pos].to_string()));
            } else if self.starts("<!") {
                let raw = self.parse_doctype_raw()?;
                nodes.push(XmlNode::Raw(raw));
            } else if self.starts("</") {
                let start = self.pos;
                let Some(end) = self.find(">", self.pos + 2) else {
                    return Err(self.error_at(start, "unterminated closing tag"));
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
        return Err("Invalid XML: document has no elements or declarations".to_string());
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
                "Invalid YAML at line {}: indentation uses a tab instead of spaces",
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
            assert!(err.starts_with("Invalid JSON at line "), "error for {bad:?}: {err}");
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
    }

    #[test]
    fn xml_reports_mismatched_unclosed_and_empty_documents() {
        for bad in ["<a><b></a>", "<a>", "</a>", "<a", "<!-- open", "<a><b/></a><"] {
            let err = format_builtin("bad.xml", bad, 2, false).unwrap().unwrap_err();
            assert!(err.starts_with("Invalid XML at line "), "error for {bad:?}: {err}");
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

    #[test]
    fn yaml_rejects_tab_indentation_and_handles_empty_input() {
        let err = format_builtin("bad.yaml", "a:\n\tb: 1\n", 2, false).unwrap().unwrap_err();
        assert!(err.contains("tab"), "{err}");
        assert_eq!(format_builtin("empty.yaml", "", 2, false).unwrap().unwrap(), "");
        assert_eq!(format_builtin("comment.yaml", "# hi\n", 2, false).unwrap().unwrap(), "# hi\n");
    }
}
