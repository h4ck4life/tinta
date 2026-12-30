//! `.editorconfig` files: which settings apply to a file (https://spec.editorconfig.org).

use std::collections::HashMap;
use std::path::Path;

use regex::Regex;
use serde::Serialize;

const MAX_BYTES: u64 = 256 * 1024;

/// Settings that are absent leave the editor's own choice in place.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FileStyle {
    pub use_tabs: Option<bool>,
    pub indent_width: Option<u32>,
    pub eol: Option<&'static str>,
    pub trim: Option<bool>,
    pub final_newline: Option<bool>,
}

/// The style for `file`, an absolute path. Closer files win, and later sections win within a file.
pub fn style_for(file: &Path) -> FileStyle {
    let mut found = Vec::new();
    for dir in file.ancestors().skip(1) {
        let path = dir.join(".editorconfig");
        if !std::fs::metadata(&path).is_ok_and(|m| m.is_file() && m.len() <= MAX_BYTES) {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&path) else { continue };
        let (root, properties) = matching(&text, dir, file);
        found.push(properties);
        if root {
            break;
        }
    }
    let mut all = HashMap::new();
    for properties in found.into_iter().rev() {
        all.extend(properties);
    }
    style(&all)
}

/// Whether the file says `root = true`, and the properties of its sections that match `file`.
fn matching(text: &str, dir: &Path, file: &Path) -> (bool, HashMap<String, String>) {
    let rel = file.strip_prefix(dir).unwrap_or(file).to_string_lossy().replace('\\', "/");
    let (mut root, mut section, mut out) = (false, None, HashMap::new());
    for line in text.trim_start_matches('\u{feff}').lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with(['#', ';']) {
            continue;
        }
        if let Some(glob) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            section = Some(matches(glob, &rel));
            continue;
        }
        let Some((key, value)) = line.split_once('=') else { continue };
        let (key, value) = (key.trim().to_lowercase(), value.trim().to_lowercase());
        match section {
            None => root |= key == "root" && value == "true",
            Some(true) => {
                out.insert(key, value);
            }
            Some(false) => {}
        }
    }
    (root, out)
}

fn style(properties: &HashMap<String, String>) -> FileStyle {
    let get = |key: &str| properties.get(key).map(String::as_str);
    let flag = |key| match get(key) {
        Some("true") => Some(true),
        Some("false") => Some(false),
        _ => None,
    };
    let number = |key| get(key).and_then(|v| v.parse::<u32>().ok()).filter(|n| (1..=16).contains(n));
    let use_tabs = match get("indent_style") {
        Some("tab") => Some(true),
        Some("space") => Some(false),
        _ => None,
    };
    FileStyle {
        use_tabs,
        // `indent_size = tab`, or none at all, means the width of a tab.
        indent_width: number("indent_size").or_else(|| number("tab_width")),
        eol: match get("end_of_line") {
            Some("lf") => Some("\n"),
            Some("crlf") => Some("\r\n"),
            _ => None,
        },
        trim: flag("trim_trailing_whitespace"),
        final_newline: flag("insert_final_newline"),
    }
}

/// Whether a section name covers `rel`, a path below the folder of the `.editorconfig`.
fn matches(glob: &str, rel: &str) -> bool {
    // Without a slash the pattern may match in any folder.
    let anywhere = !glob.contains('/');
    let glob = glob.strip_prefix('/').unwrap_or(glob);
    let mut ranges = Vec::new();
    let body = to_regex(glob, &mut ranges);
    let pattern = format!("^{}{body}$", if anywhere { "(?:.*/)?" } else { "" });
    let Some(found) = Regex::new(&pattern).ok().and_then(|re| re.captures(rel)) else { return false };
    ranges.iter().enumerate().all(|(i, (low, high))| {
        found
            .get(i + 1)
            .is_none_or(|m| m.as_str().parse::<i64>().is_ok_and(|n| (*low..=*high).contains(&n)))
    })
}

fn to_regex(glob: &str, ranges: &mut Vec<(i64, i64)>) -> String {
    let chars: Vec<char> = glob.chars().collect();
    let literal = |c: char| regex::escape(&c.to_string());
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '\\' if i + 1 < chars.len() => {
                i += 1;
                out.push_str(&literal(chars[i]));
            }
            '*' if chars.get(i + 1) == Some(&'*') => {
                i += 1;
                // `a/**/b` also means `a/b`.
                if out.ends_with('/') && chars.get(i + 1) == Some(&'/') {
                    i += 1;
                    out.push_str("(?:.*/)?");
                } else {
                    out.push_str(".*");
                }
            }
            '*' => out.push_str("[^/]*"),
            '?' => out.push_str("[^/]"),
            '[' => match chars[i + 1..].iter().position(|c| *c == ']').filter(|n| *n > 0) {
                Some(len) if !chars[i + 1..i + 1 + len].contains(&'/') => {
                    let mut set = &chars[i + 1..i + 1 + len];
                    out.push('[');
                    if set[0] == '!' && set.len() > 1 {
                        out.push('^');
                        set = &set[1..];
                    }
                    for c in set {
                        if *c != '-' {
                            out.push_str(&if c.is_alphanumeric() { c.to_string() } else { format!("\\{c}") });
                        } else {
                            out.push('-');
                        }
                    }
                    out.push(']');
                    i += len + 1;
                }
                _ => out.push_str("\\["),
            },
            '{' => match closing(&chars, i) {
                Some(end) => {
                    let inner = &chars[i + 1..end];
                    let text: String = inner.iter().collect();
                    let range = text
                        .split_once("..")
                        .and_then(|(a, b)| Some((a.parse::<i64>().ok()?, b.parse::<i64>().ok()?)));
                    let parts = alternatives(inner);
                    if let Some((a, b)) = range {
                        ranges.push((a.min(b), a.max(b)));
                        out.push_str("([+-]?\\d+)");
                    } else if parts.len() > 1 {
                        let parts: Vec<_> = parts.iter().map(|p| to_regex(p, ranges)).collect();
                        out.push_str(&format!("(?:{})", parts.join("|")));
                    } else {
                        // `{name}` stands for itself.
                        out.push_str(&format!("\\{{{}\\}}", to_regex(&text, ranges)));
                    }
                    i = end;
                }
                None => out.push_str("\\{"),
            },
            c => out.push_str(&literal(c)),
        }
        i += 1;
    }
    out
}

fn closing(chars: &[char], open: usize) -> Option<usize> {
    let mut depth = 0;
    for (i, c) in chars.iter().enumerate().skip(open) {
        match c {
            '{' => depth += 1,
            '}' => depth -= 1,
            _ => {}
        }
        if depth == 0 {
            return Some(i);
        }
    }
    None
}

/// Splits `a,b{c,d}` at its outer commas.
fn alternatives(chars: &[char]) -> Vec<String> {
    let (mut out, mut depth) = (vec![String::new()], 0);
    for c in chars {
        match c {
            '{' => depth += 1,
            '}' => depth -= 1,
            ',' if depth == 0 => {
                out.push(String::new());
                continue;
            }
            _ => {}
        }
        out.last_mut().unwrap().push(*c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn section_names_match_like_the_specification() {
        for (glob, path, expected) in [
            ("*", "a/b.rs", true),
            ("*.rs", "a/b.rs", true),
            ("*.rs", "a/b.rsx", false),
            ("*.{js,ts}", "x/y.ts", true),
            ("*.{js,ts}", "x/y.tsx", false),
            ("Makefile", "sub/Makefile", true),
            ("/Makefile", "sub/Makefile", false),
            ("lib/**.js", "lib/a/b.js", true),
            ("lib/*.js", "lib/a/b.js", false),
            ("a/**/b.txt", "a/b.txt", true),
            ("a/**/b.txt", "a/x/y/b.txt", true),
            ("[ab].txt", "b.txt", true),
            ("[!ab].txt", "b.txt", false),
            ("v{1..12}.txt", "v7.txt", true),
            ("v{1..12}.txt", "v13.txt", false),
            ("{a,b{c,d}}.x", "bd.x", true),
            ("{single}.b", "{single}.b", true),
            ("a.b", "axb", false),
            ("[unclosed", "[unclosed", true),
        ] {
            assert_eq!(matches(glob, path), expected, "{glob} on {path}");
        }
    }

    #[test]
    fn nearer_files_win_and_root_stops_the_search() {
        let dir = std::env::temp_dir().join(format!("tinta-editorconfig-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("in/sub")).unwrap();
        std::fs::write(dir.join(".editorconfig"), "[*]\ninsert_final_newline = true\n").unwrap();
        std::fs::write(
            dir.join("in/.editorconfig"),
            "root = true\n; note\n[*]\nindent_style = space\nindent_size = 2\nend_of_line = CRLF\ntrim_trailing_whitespace = true\n[*.md]\ntrim_trailing_whitespace = false\n[Makefile]\nindent_style = tab\nindent_size = tab\ntab_width = 8\n",
        )
        .unwrap();
        std::fs::write(dir.join("in/sub/.editorconfig"), "[*.py]\nindent_size = 4\nend_of_line = unset\n").unwrap();
        let py = style_for(&dir.join("in/sub/a.py"));
        assert_eq!(py, FileStyle { use_tabs: Some(false), indent_width: Some(4), eol: None, trim: Some(true), final_newline: None });
        let md = style_for(&dir.join("in/sub/a.md"));
        assert_eq!((md.trim, md.eol, md.indent_width), (Some(false), Some("\r\n"), Some(2)));
        let make = style_for(&dir.join("in/Makefile"));
        assert_eq!((make.use_tabs, make.indent_width), (Some(true), Some(8)));
        assert_eq!(style_for(&dir.join("other.txt")).final_newline, Some(true));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
