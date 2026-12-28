//! Coverage report parsing, workspace path mapping and summaries.
//!
//! Tinta reads existing LCOV and Cobertura XML reports. It never runs tests or instruments source
//! files. Reports are capped before parsing so a corrupt or accidentally huge file cannot stall or
//! exhaust the editor.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

use crate::format::{XmlNode, parse_xml_document};

/// Maximum report size read from disk.
pub const MAX_REPORT_BYTES: u64 = 32 * 1024 * 1024;
/// Maximum DA/BRDA/line records parsed from a report.
const MAX_REPORT_RECORDS: usize = 2_000_000;
/// Line numbers beyond this are treated as corrupt report data.
const MAX_LINE_NUMBER: usize = 2_000_000;

/// Standard locations checked when a workspace opens.
pub const AUTO_DETECT_PATHS: &[&str] = &[
    "coverage/lcov.info",
    "lcov.info",
    "coverage/lcov/lcov.info",
    "coverage/cobertura-coverage.xml",
    "coverage.xml",
    "cobertura.xml",
    "coverage/coverage.xml",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineState {
    Covered,
    Partial,
    Uncovered,
}

impl LineState {
    pub fn label(self) -> &'static str {
        match self {
            Self::Covered => "covered",
            Self::Partial => "partial",
            Self::Uncovered => "uncovered",
        }
    }
}

/// One executable line's coverage counts. Line numbers are stored separately by [`FileCoverage`]
/// as 0-based editor lines.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LineCoverage {
    pub hits: u64,
    pub branches_hit: Option<u64>,
    pub branches_total: Option<u64>,
}

impl LineCoverage {
    pub fn new(hits: u64, branches: Option<(u64, u64)>) -> Self {
        let (branches_hit, branches_total) = match branches {
            Some((hit, total)) if total > 0 => (Some(hit.min(total)), Some(total)),
            _ => (None, None),
        };
        Self { hits, branches_hit, branches_total }
    }

    pub fn branch_counts(&self) -> Option<(u64, u64)> {
        match (self.branches_hit, self.branches_total) {
            (Some(hit), Some(total)) if total > 0 => Some((hit.min(total), total)),
            _ => None,
        }
    }

    pub fn state(&self) -> LineState {
        if self.hits == 0 {
            LineState::Uncovered
        } else if self.branch_counts().is_some_and(|(hit, total)| hit < total) {
            LineState::Partial
        } else {
            LineState::Covered
        }
    }

    /// Human-readable line detail used by gutter marker tooltips and tests.
    pub fn detail(&self, line0: usize) -> String {
        let hits = if self.hits == 1 {
            "1 hit".to_string()
        } else {
            format!("{} hits", self.hits)
        };
        let mut out = format!("Line {}: {} · {hits}", line0 + 1, self.state().label());
        if let Some((hit, total)) = self.branch_counts() {
            out.push_str(&format!(" · branches {hit}/{total}"));
        }
        out
    }

    fn merge(&mut self, incoming: LineCoverage) {
        self.hits = self.hits.max(incoming.hits);
        match (self.branch_counts(), incoming.branch_counts()) {
            (Some((h0, t0)), Some((h1, t1))) => {
                let (hit, total) = if t1 > t0 {
                    (h1, t1)
                } else if t0 > t1 {
                    (h0, t0)
                } else {
                    (h0.max(h1), t0)
                };
                self.branches_hit = Some(hit);
                self.branches_total = Some(total);
            }
            (None, Some((hit, total))) => {
                self.branches_hit = Some(hit);
                self.branches_total = Some(total);
            }
            _ => {}
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CoverageSummary {
    pub lines_total: usize,
    pub lines_hit: usize,
    pub branches_total: usize,
    pub branches_hit: usize,
}

impl CoverageSummary {
    pub fn line_percent(&self) -> Option<f32> {
        (self.lines_total > 0).then(|| self.lines_hit as f32 * 100.0 / self.lines_total as f32)
    }

    pub fn branch_percent(&self) -> Option<f32> {
        (self.branches_total > 0).then(|| self.branches_hit as f32 * 100.0 / self.branches_total as f32)
    }

    fn add(&mut self, other: CoverageSummary) {
        self.lines_total += other.lines_total;
        self.lines_hit += other.lines_hit;
        self.branches_total += other.branches_total;
        self.branches_hit += other.branches_hit;
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct FileCoverage {
    /// Executable lines keyed by 0-based line number.
    pub lines: BTreeMap<usize, LineCoverage>,
}

impl FileCoverage {
    pub fn summary(&self) -> CoverageSummary {
        let mut out = CoverageSummary::default();
        for line in self.lines.values() {
            out.lines_total += 1;
            if line.hits > 0 {
                out.lines_hit += 1;
            }
            if let Some((hit, total)) = line.branch_counts() {
                out.branches_hit += hit as usize;
                out.branches_total += total as usize;
            }
        }
        out
    }

    fn merge_line(&mut self, line0: usize, incoming: LineCoverage) {
        self.lines
            .entry(line0)
            .and_modify(|existing| existing.merge(incoming))
            .or_insert(incoming);
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct CoverageReport {
    /// Workspace-relative paths normalized with `/`.
    pub files: BTreeMap<String, FileCoverage>,
}

impl CoverageReport {
    pub fn file(&self, rel: &str) -> Option<&FileCoverage> {
        self.files.get(rel)
    }

    pub fn summary(&self) -> CoverageSummary {
        let mut out = CoverageSummary::default();
        for file in self.files.values() {
            out.add(file.summary());
        }
        out
    }

    fn merge_file(&mut self, rel: String, lines: BTreeMap<usize, LineCoverage>) {
        let file = self.files.entry(rel).or_default();
        for (line0, line) in lines {
            file.merge_line(line0, line);
        }
    }
}

/// A parsed report plus the metadata used to detect later reloads.
#[derive(Clone, Debug)]
pub struct LoadedCoverage {
    pub report: CoverageReport,
    pub modified: Option<SystemTime>,
    pub bytes: u64,
}

pub fn auto_detect_report(root: &Path) -> Option<PathBuf> {
    AUTO_DETECT_PATHS
        .iter()
        .map(|rel| root.join(rel))
        .find(|path| path.is_file())
}

/// Short report path shown in the status popover.
pub fn report_label(root: &Path, path: &Path) -> String {
    if let Ok(rel) = path.strip_prefix(root) {
        let rel = rel.to_string_lossy().replace('\\', "/");
        if !rel.is_empty() {
            return rel;
        }
    }
    path.display().to_string()
}

pub fn load_report(root: &Path, path: &Path) -> Result<LoadedCoverage, String> {
    let root = crate::paths::canonicalize(root);
    let mut file = File::open(path).map_err(|e| format!("Could not open {}: {e}", path.display()))?;
    let meta = file.metadata().map_err(|e| format!("Could not read {}: {e}", path.display()))?;
    if meta.len() > MAX_REPORT_BYTES {
        return Err(format!(
            "Coverage report is too large ({:.1} MB; limit 32 MB)",
            meta.len() as f64 / (1024.0 * 1024.0)
        ));
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    file.by_ref()
        .take(MAX_REPORT_BYTES.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|e| format!("Could not read {}: {e}", path.display()))?;
    if bytes.len() as u64 > MAX_REPORT_BYTES {
        return Err("Coverage report is too large (limit 32 MB)".to_string());
    }
    if bytes.is_empty() {
        return Err("Coverage report is empty".to_string());
    }
    let text = String::from_utf8(bytes).map_err(|_| "Coverage report is not UTF-8 text".to_string())?;
    let report = parse_report(&root, &text)?;
    if report.files.is_empty() {
        return Err("Coverage report has no files inside this workspace".to_string());
    }
    Ok(LoadedCoverage {
        report,
        modified: meta.modified().ok(),
        bytes: meta.len(),
    })
}

fn parse_report(root: &Path, text: &str) -> Result<CoverageReport, String> {
    let trimmed = text.trim_start_matches('\u{feff}').trim_start();
    if trimmed.is_empty() {
        return Err("Coverage report is empty".to_string());
    }
    if trimmed.starts_with('<') {
        parse_cobertura(root, text)
    } else {
        parse_lcov(root, text)
    }
}

// ---------------------------------------------------------------------------
// LCOV
// ---------------------------------------------------------------------------

#[derive(Default)]
struct LcovSection {
    hits: BTreeMap<usize, u64>,
    branches: BTreeMap<usize, BTreeMap<(String, String), u64>>,
}

impl LcovSection {
    fn finish(self) -> BTreeMap<usize, LineCoverage> {
        let mut lines: BTreeMap<usize, LineCoverage> = BTreeMap::new();
        for (line0, hits) in self.hits {
            lines.insert(line0, LineCoverage::new(hits, None));
        }
        for (line0, branches) in self.branches {
            if branches.is_empty() {
                continue;
            }
            let total = branches.len() as u64;
            let hit = branches.values().filter(|taken| **taken > 0).count() as u64;
            let entry = lines
                .entry(line0)
                .or_insert_with(|| LineCoverage::new(0, None));
            entry.branches_hit = Some(hit);
            entry.branches_total = Some(total);
        }
        lines
    }
}

fn parse_lcov_line_number(raw: &str) -> Option<usize> {
    let number = raw.trim().parse::<usize>().ok()?;
    (number > 0 && number <= MAX_LINE_NUMBER).then_some(number - 1)
}

fn parse_lcov(root: &Path, text: &str) -> Result<CoverageReport, String> {
    let mut entries: Vec<(String, BTreeMap<usize, LineCoverage>)> = Vec::new();
    let mut current: Option<(String, LcovSection)> = None;
    let mut records = 0usize;

    let flush = |current: &mut Option<(String, LcovSection)>,
                 entries: &mut Vec<(String, BTreeMap<usize, LineCoverage>)>| {
        if let Some((path, section)) = current.take() {
            let lines = section.finish();
            if !lines.is_empty() {
                entries.push((path, lines));
            }
        }
    };

    for raw_line in text.lines() {
        let line = raw_line.trim_end_matches('\r');
        if let Some(path) = line.strip_prefix("SF:") {
            flush(&mut current, &mut entries);
            let path = path.trim();
            if !path.is_empty() {
                current = Some((path.to_string(), LcovSection::default()));
            }
            continue;
        }
        if line.trim() == "end_of_record" {
            flush(&mut current, &mut entries);
            continue;
        }
        let Some((_, section)) = current.as_mut() else { continue };
        if let Some(rest) = line.strip_prefix("DA:") {
            let mut parts = rest.split(',');
            let Some(line0) = parts.next().and_then(parse_lcov_line_number) else { continue };
            let Some(hits) = parts.next().and_then(|v| v.trim().parse::<u64>().ok()) else { continue };
            records += 1;
            if records > MAX_REPORT_RECORDS {
                return Err("Coverage report has too many records (limit 2,000,000)".to_string());
            }
            section
                .hits
                .entry(line0)
                .and_modify(|existing| *existing = (*existing).max(hits))
                .or_insert(hits);
        } else if let Some(rest) = line.strip_prefix("BRDA:") {
            let parts: Vec<&str> = rest.split(',').collect();
            if parts.len() < 4 {
                continue;
            }
            let Some(line0) = parse_lcov_line_number(parts[0]) else { continue };
            let block = parts[1].trim().to_string();
            let branch = parts[2].trim().to_string();
            let taken = if parts[3].trim() == "-" {
                0
            } else {
                parts[3].trim().parse::<u64>().unwrap_or(0)
            };
            records += 1;
            if records > MAX_REPORT_RECORDS {
                return Err("Coverage report has too many records (limit 2,000,000)".to_string());
            }
            section
                .branches
                .entry(line0)
                .or_default()
                .entry((block, branch))
                .and_modify(|existing| *existing = (*existing).max(taken))
                .or_insert(taken);
        }
    }
    flush(&mut current, &mut entries);
    if entries.is_empty() {
        return Err("LCOV report contains no source line records".to_string());
    }
    Ok(normalize_entries(root, entries, &[]))
}

// ---------------------------------------------------------------------------
// Cobertura XML
// ---------------------------------------------------------------------------

fn tag_name(open: &str) -> &str {
    open.trim_start_matches('<')
        .split(|c: char| c.is_whitespace() || c == '/' || c == '>')
        .next()
        .unwrap_or("")
}

fn xml_attrs(open: &str) -> Vec<(&str, &str)> {
    let mut out = Vec::new();
    let bytes = open.as_bytes();
    let mut i = 1usize;
    while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'>' && bytes[i] != b'/' {
        i += 1;
    }
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] == b'>' || bytes[i] == b'/' {
            break;
        }
        let name_start = i;
        while i < bytes.len()
            && !bytes[i].is_ascii_whitespace()
            && bytes[i] != b'='
            && bytes[i] != b'>'
            && bytes[i] != b'/'
        {
            i += 1;
        }
        let name = &open[name_start..i];
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != b'=' {
            break;
        }
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let quote = bytes[i];
        let value = if quote == b'"' || quote == b'\'' {
            i += 1;
            let start = i;
            while i < bytes.len() && bytes[i] != quote {
                i += 1;
            }
            let value = &open[start..i.min(open.len())];
            if i < bytes.len() {
                i += 1;
            }
            value
        } else {
            let start = i;
            while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'>' {
                i += 1;
            }
            &open[start..i]
        };
        if !name.is_empty() {
            out.push((name, value));
        }
    }
    out
}

fn attr<'a>(open: &'a str, key: &str) -> Option<&'a str> {
    xml_attrs(open)
        .into_iter()
        .find(|(name, _)| *name == key)
        .map(|(_, value)| value)
}

fn decode_xml_entities(raw: &str) -> String {
    if !raw.contains('&') {
        return raw.to_string();
    }
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(start) = rest.find('&') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        let Some(end) = after.find(';') else {
            out.push('&');
            rest = after;
            continue;
        };
        let entity = &after[..end];
        let decoded = match entity {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                u32::from_str_radix(&entity[2..], 16).ok().and_then(char::from_u32)
            }
            _ if entity.starts_with('#') => entity[1..].parse::<u32>().ok().and_then(char::from_u32),
            _ => None,
        };
        if let Some(ch) = decoded {
            out.push(ch);
        } else {
            out.push('&');
            out.push_str(entity);
            out.push(';');
        }
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    out
}

fn node_text(nodes: &[XmlNode]) -> String {
    let mut out = String::new();
    for node in nodes {
        match node {
            XmlNode::Text(text) => out.push_str(text),
            XmlNode::Element { open, children, .. } if tag_name(open) == "source" => out.push_str(&node_text(children)),
            _ => {}
        }
    }
    out
}

fn collect_sources(nodes: &[XmlNode], out: &mut Vec<String>) {
    for node in nodes {
        let XmlNode::Element { open, children, .. } = node else { continue };
        if tag_name(open) == "source" {
            let source = decode_xml_entities(&node_text(children)).trim().to_string();
            if !source.is_empty() {
                out.push(source);
            }
        } else {
            collect_sources(children, out);
        }
    }
}

fn condition_coverage(raw: &str) -> Option<(u64, u64)> {
    let open = raw.find('(')?;
    let rest = &raw[open + 1..];
    let close = rest.find(')')?;
    let (hit, total) = rest[..close].split_once('/')?;
    let hit = hit.trim().parse::<u64>().ok()?;
    let total = total.trim().parse::<u64>().ok()?;
    (total > 0).then_some((hit.min(total), total))
}

fn parse_cobertura_line(open: &str) -> Option<(usize, LineCoverage)> {
    let number = attr(open, "number")?.trim().parse::<usize>().ok()?;
    if number == 0 || number > MAX_LINE_NUMBER {
        return None;
    }
    let hits = attr(open, "hits")
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(0);
    let branches = attr(open, "condition-coverage").and_then(condition_coverage);
    Some((number - 1, LineCoverage::new(hits, branches)))
}

fn collect_cobertura_classes(
    nodes: &[XmlNode],
    entries: &mut Vec<(String, BTreeMap<usize, LineCoverage>)>,
    records: &mut usize,
) -> Result<(), String> {
    for node in nodes {
        let XmlNode::Element { open, children, .. } = node else { continue };
        if tag_name(open) == "class" {
            let Some(filename) = attr(open, "filename") else { continue };
            let filename = decode_xml_entities(filename).trim().to_string();
            if filename.is_empty() {
                continue;
            }
            let mut lines: BTreeMap<usize, LineCoverage> = BTreeMap::new();
            for child in children {
                let XmlNode::Element { open: child_open, children: lines_children, .. } = child else { continue };
                if tag_name(child_open) != "lines" {
                    continue;
                }
                for line_node in lines_children {
                    let XmlNode::Element { open: line_open, .. } = line_node else { continue };
                    if tag_name(line_open) != "line" {
                        continue;
                    }
                    let Some((line0, coverage)) = parse_cobertura_line(line_open) else { continue };
                    *records += 1;
                    if *records > MAX_REPORT_RECORDS {
                        return Err("Coverage report has too many records (limit 2,000,000)".to_string());
                    }
                    lines
                        .entry(line0)
                        .and_modify(|existing| existing.merge(coverage))
                        .or_insert(coverage);
                }
            }
            if !lines.is_empty() {
                entries.push((filename, lines));
            }
        } else {
            collect_cobertura_classes(children, entries, records)?;
        }
    }
    Ok(())
}

fn parse_cobertura(root: &Path, text: &str) -> Result<CoverageReport, String> {
    let nodes = parse_xml_document(text)?;
    let Some(coverage_node) = nodes.iter().find(|node| {
        matches!(node, XmlNode::Element { open, .. } if tag_name(open) == "coverage")
    }) else {
        return Err("Coverage XML is not a Cobertura report (missing <coverage>)".to_string());
    };
    let identity = std::slice::from_ref(coverage_node);
    let mut sources = Vec::new();
    collect_sources(identity, &mut sources);
    let mut entries = Vec::new();
    let mut records = 0usize;
    collect_cobertura_classes(identity, &mut entries, &mut records)?;
    if entries.is_empty() {
        return Err("Cobertura report contains no class line records".to_string());
    }
    Ok(normalize_entries(root, entries, &sources))
}

// ---------------------------------------------------------------------------
// Workspace path mapping
// ---------------------------------------------------------------------------

fn lexical_normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn rel_slash(path: &Path) -> Option<String> {
    let components: Vec<String> = path
        .components()
        .filter_map(|component| match component {
            Component::Normal(part) => Some(part.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect();
    if components.is_empty() {
        return None;
    }
    Some(components.join("/"))
}

fn strip_under_root(root: &Path, candidate: &Path) -> Option<String> {
    // Shared helper strips Windows verbatim prefixes so paths match the canonical root.
    if let Some(canon) = crate::paths::canonicalize_existing(candidate) {
        return canon.strip_prefix(root).ok().and_then(rel_slash);
    }
    let normalized = lexical_normalize(candidate);
    normalized.strip_prefix(root).ok().and_then(rel_slash)
}

fn resolve_report_path(root: &Path, raw: &str, sources: &[String]) -> Option<String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    let normalized_raw = raw.replace('\\', "/");
    let raw_path = Path::new(&normalized_raw);
    let mut candidates: Vec<PathBuf> = Vec::new();
    if raw_path.is_absolute() {
        candidates.push(raw_path.to_path_buf());
    } else {
        for source in sources {
            let source = source.trim();
            if source.is_empty() {
                continue;
            }
            let source_path = PathBuf::from(source.replace('\\', "/"));
            let base = if source_path.is_absolute() {
                source_path
            } else {
                root.join(source_path)
            };
            candidates.push(base.join(raw_path));
        }
        candidates.push(root.join(raw_path));
    }
    candidates
        .into_iter()
        .find_map(|candidate| strip_under_root(root, &candidate))
}

fn normalize_entries(
    root: &Path,
    entries: Vec<(String, BTreeMap<usize, LineCoverage>)>,
    sources: &[String],
) -> CoverageReport {
    let mut report = CoverageReport::default();
    for (raw_path, lines) in entries {
        let Some(rel) = resolve_report_path(root, &raw_path, sources) else { continue };
        report.merge_file(rel, lines);
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn temp_root(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("tinta-coverage-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("src")).unwrap();
        crate::paths::canonicalize(root)
    }

    #[test]
    fn lcov_parses_line_branch_counts_merges_duplicates_and_maps_paths() {
        let root = temp_root("lcov");
        fs::write(root.join("src/app.js"), "one\ntwo\nthree\n").unwrap();
        fs::write(root.join("src/lib.js"), "one\n").unwrap();
        let absolute = root.join("src/lib.js").to_string_lossy().replace('\\', "/");
        let report = format!(
            "TN:\nSF:src/app.js\n\
             DA:1,3,checksum\nDA:2,0\nDA:2,4\nDA:3,1\n\
             BRDA:3,0,0,1\nBRDA:3,0,1,0\nBRDA:3,0,0,1\n\
             end_of_record\n\
             SF:{absolute}\nDA:1,1\nend_of_record\n\
             SF:src\\util.js\nDA:1,0\nend_of_record\n\
             SF:../outside.js\nDA:1,9\nend_of_record\n"
        );
        let path = root.join("coverage.info");
        fs::write(&path, report).unwrap();
        let loaded = load_report(&root, &path).unwrap();
        let report = loaded.report;
        assert_eq!(
            report.files.keys().cloned().collect::<Vec<_>>(),
            vec!["src/app.js", "src/lib.js", "src/util.js"]
        );
        let app = report.file("src/app.js").unwrap();
        assert_eq!(app.lines.get(&0).unwrap().hits, 3);
        assert_eq!(app.lines.get(&1).unwrap().hits, 4, "duplicate DA keeps max hits");
        let line3 = app.lines.get(&2).unwrap();
        assert_eq!(line3.branch_counts(), Some((1, 2)), "duplicate BRDA keys are not double-counted");
        assert_eq!(line3.state(), LineState::Partial);
        assert_eq!(line3.detail(2), "Line 3: partial · 1 hit · branches 1/2");
        assert_eq!(app.summary(), CoverageSummary { lines_total: 3, lines_hit: 3, branches_total: 2, branches_hit: 1 });
        assert_eq!(report.summary(), CoverageSummary { lines_total: 5, lines_hit: 4, branches_total: 2, branches_hit: 1 });
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn cobertura_parses_sources_branch_conditions_entities_and_ignores_method_duplicates() {
        let root = temp_root("cobertura");
        fs::write(root.join("src/a&b.py"), "one\ntwo\nthree\nfour\n").unwrap();
        let xml = format!(
            r#"<?xml version="1.0"?>
<!DOCTYPE coverage SYSTEM "http://cobertura.sourceforge.net/xml/coverage-04.dtd">
<coverage version="7.0">
  <sources><source>{}</source></sources>
  <packages><package name="src"><classes>
    <class name="a" filename="src/a&amp;b.py">
      <methods><method name="ignored"><lines><line number="99" hits="1"/></lines></method></methods>
      <lines>
        <line number="1" hits="2"/>
        <line number="2" hits="0" branch="true" condition-coverage="50% (1/2)"/>
        <line number="3" hits="1" branch="true" condition-coverage="100% (2/2)"/>
        <line number="4" hits="1" condition-coverage="50% (1/2)"/>
      </lines>
    </class>
    <class name="outside" filename="../outside.py"><lines><line number="1" hits="9"/></lines></class>
  </classes></package></packages>
</coverage>"#,
            root.display()
        );
        let path = root.join("cobertura.xml");
        fs::write(&path, xml).unwrap();
        let loaded = load_report(&root, &path).unwrap();
        let report = loaded.report;
        assert_eq!(report.files.keys().cloned().collect::<Vec<_>>(), vec!["src/a&b.py"]);
        let file = report.file("src/a&b.py").unwrap();
        assert_eq!(file.lines.len(), 4, "method lines are not double-counted");
        assert!(file.lines.get(&98).is_none());
        assert_eq!(file.lines.get(&0).unwrap().state(), LineState::Covered);
        assert_eq!(file.lines.get(&1).unwrap().state(), LineState::Uncovered);
        assert_eq!(file.lines.get(&1).unwrap().branch_counts(), Some((1, 2)));
        assert_eq!(file.lines.get(&2).unwrap().state(), LineState::Covered);
        assert_eq!(file.lines.get(&2).unwrap().branch_counts(), Some((2, 2)));
        assert_eq!(file.lines.get(&3).unwrap().state(), LineState::Partial);
        assert_eq!(report.summary(), CoverageSummary { lines_total: 4, lines_hit: 3, branches_total: 6, branches_hit: 4 });
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn missing_invalid_and_non_workspace_reports_fail_clearly() {
        let root = temp_root("errors");
        let empty = root.join("empty.info");
        fs::write(&empty, "").unwrap();
        assert!(load_report(&root, &empty).unwrap_err().contains("empty"));
        let bad = root.join("bad.info");
        fs::write(&bad, "garbage\n").unwrap();
        assert!(load_report(&root, &bad).unwrap_err().contains("no source line records"));
        let xml = root.join("other.xml");
        fs::write(&xml, "<report><x/></report>").unwrap();
        assert!(load_report(&root, &xml).unwrap_err().contains("not a Cobertura"));
        let outside = root.join("outside.info");
        fs::write(&outside, "SF:../outside.js\nDA:1,1\nend_of_record\n").unwrap();
        assert!(load_report(&root, &outside).unwrap_err().contains("no files inside this workspace"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn auto_detection_prefers_standard_paths_and_reports_relative_label() {
        let root = temp_root("detect");
        assert!(auto_detect_report(&root).is_none());
        fs::create_dir_all(root.join("coverage")).unwrap();
        fs::write(root.join("coverage/lcov.info"), "SF:src/app.js\nDA:1,1\nend_of_record\n").unwrap();
        let found = auto_detect_report(&root).unwrap();
        assert_eq!(found, root.join("coverage/lcov.info"));
        assert_eq!(report_label(&root, &found), "coverage/lcov.info");
        let outside = std::env::temp_dir().join("elsewhere.info");
        assert_eq!(report_label(&root, &outside), outside.display().to_string());
        let _ = fs::remove_dir_all(&root);
    }
}
