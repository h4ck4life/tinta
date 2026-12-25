//! Cross-platform path normalization helpers.

use std::path::{Path, PathBuf};

/// Strips the `\\?\` verbatim prefix `fs::canonicalize` adds on Windows so displayed,
/// copied, persisted, and LSP-facing paths use ordinary drive or UNC syntax.
pub fn strip_verbatim_prefix(path: impl AsRef<Path>) -> PathBuf {
    let path = path.as_ref();
    let text = path.as_os_str().to_string_lossy();
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{rest}"))
    } else if let Some(rest) = text.strip_prefix(r"\\?\") {
        PathBuf::from(rest)
    } else {
        path.to_path_buf()
    }
}

/// Canonicalizes `path`, falling back to the original path when it does not exist, and
/// removes platform-only verbatim prefixes.
pub fn canonicalize(path: impl AsRef<Path>) -> PathBuf {
    let path = path.as_ref();
    let canon = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    strip_verbatim_prefix(&canon)
}

/// Canonicalizes an existing path, returning `None` on failure, without verbatim prefixes.
pub fn canonicalize_existing(path: impl AsRef<Path>) -> Option<PathBuf> {
    std::fs::canonicalize(path.as_ref())
        .ok()
        .map(|canon| strip_verbatim_prefix(&canon))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_windows_verbatim_prefixes() {
        assert_eq!(
            strip_verbatim_prefix(Path::new(r"\\?\C:\Users\a\note.txt")),
            PathBuf::from(r"C:\Users\a\note.txt")
        );
        assert_eq!(
            strip_verbatim_prefix(Path::new(r"\\?\UNC\server\share\note.txt")),
            PathBuf::from(r"\\server\share\note.txt")
        );
        assert_eq!(strip_verbatim_prefix(Path::new("plain/path")), PathBuf::from("plain/path"));
    }
}
