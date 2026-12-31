//! Workspace filesystem commands for Tauri.

use crate::explain::{detailed, why};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use base64::Engine as _;
use serde::Serialize;

use crate::paths;
use crate::trash;

pub const MAX_OPEN_BYTES: u64 = 8 * 1024 * 1024;
pub const MAX_IMAGE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_TREE_FILES: usize = 100_000;
const MAX_TREE_FOLDERS: usize = 50_000;

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TreeEntry {
    pub rel: String,
    pub name: String,
    pub is_dir: bool,
    pub depth: usize,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FileText {
    pub rel: String,
    pub text: String,
    pub mtime: Option<u64>,
    pub size: u64,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FileStat {
    pub exists: bool,
    pub is_dir: bool,
    pub is_file: bool,
    pub mtime: Option<u64>,
    pub size: u64,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LaunchInfo {
    pub root: String,
    pub open_rel: Option<String>,
    pub read_only: bool,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaData {
    pub rel: String,
    pub mime: String,
    pub base64: String,
    pub size: u64,
}

pub fn mtime_ms(meta: &std::fs::Metadata) -> Option<u64> {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as u64)
}

/// Rejects absolute paths, `..` and `.git` components and normalizes separators.
pub fn normalize_rel(input: &str, allow_dir: bool) -> Result<String, String> {
    let trimmed = input.trim().replace('\\', "/");
    if trimmed.is_empty() {
        return Err("Enter a name first.".into());
    }
    if trimmed.starts_with('/') || trimmed.as_bytes().get(1) == Some(&b':') {
        return Err("Use a path inside the open folder, such as notes/todo.md.".into());
    }
    let mut parts: Vec<&str> = Vec::new();
    for part in trimmed.split('/') {
        match part {
            "" | "." => {}
            ".." => return Err("The path must stay inside the open folder, so it cannot contain \"..\".".into()),
            p => {
                if p.contains('\0') {
                    return Err("This name has a character that is not allowed.".into());
                }
                let stem = p.trim_end_matches([' ', '.']);
                if stem.eq_ignore_ascii_case(".git") {
                    return Err("The .git folder belongs to Git, so Tinta does not change it.".into());
                }
                parts.push(p);
            }
        }
    }
    if parts.is_empty() {
        return Err("Enter a name first.".into());
    }
    if !allow_dir && parts.len() > 1 {
        // Files may still live in subfolders.
    }
    Ok(parts.join("/"))
}

/// Rejects workspace-relative paths that traverse or end at an existing symlink.
pub fn ensure_no_symlink_path(root: &Path, rel: &str) -> Result<(), String> {
    let parts: Vec<&str> = rel.split('/').collect();
    let mut cur = root.to_path_buf();
    for (i, part) in parts.iter().enumerate() {
        cur.push(part);
        match std::fs::symlink_metadata(&cur) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(format!(
                        "{rel} uses a symbolic link; choose a path inside the workspace"
                    ));
                }
                if i + 1 < parts.len() && !meta.is_dir() {
                    return Err(format!("{part} is a file, so nothing can be put inside it."));
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => break,
            Err(e) => return Err(why(&e)),
        }
    }
    Ok(())
}

pub fn workspace_path(root: &str, rel: &str) -> Result<(PathBuf, String), String> {
    let root_path = paths::canonicalize(root);
    let rel = normalize_rel(rel, true)?;
    ensure_no_symlink_path(&root_path, &rel)?;
    Ok((root_path.join(&rel), rel))
}

/// Resolves a path for reading. Symlinks may be followed here; writes go through `workspace_path`.
fn readable_path(root: &str, rel: &str) -> Result<(PathBuf, String), String> {
    let rel = normalize_rel(rel, true)?;
    Ok((paths::canonicalize(root).join(&rel), rel))
}

/// Resolves a file for saving. A link is followed, so saving changes the file it points to; one
/// that leaves the workspace needs `allow_outside`.
fn save_path(root: &str, rel: &str, allow_outside: bool) -> Result<(PathBuf, String), String> {
    let root_path = paths::canonicalize(root);
    let rel = normalize_rel(rel, true)?;
    if ensure_no_symlink_path(&root_path, &rel).is_ok() {
        return Ok((root_path.join(&rel), rel));
    }
    let target = std::fs::canonicalize(root_path.join(&rel))
        .map(paths::canonicalize)
        .map_err(|e| why(&e))?;
    if target.components().any(|part| part.as_os_str().eq_ignore_ascii_case(".git")) {
        return Err("The .git folder belongs to Git, so Tinta does not change it.".into());
    }
    if !target.starts_with(&root_path) && !allow_outside {
        return Err(format!("outside-link:{}", target.display()));
    }
    Ok((target, rel))
}

/// Replaces a file in one step, so a crash or full disk cannot leave it truncated.
pub fn write_atomic(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    static SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let tmp = path.with_file_name(format!(".{name}.tinta-{}-{seq}", std::process::id()));
    let existing = std::fs::metadata(path).ok();
    if existing.as_ref().is_some_and(|m| m.permissions().readonly()) {
        return Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "file is read-only"));
    }
    // The folder may forbid new files.
    let Ok(mut file) = std::fs::OpenOptions::new().write(true).create_new(true).open(&tmp) else {
        return overwrite(path, contents);
    };
    let written = file.write_all(contents).and_then(|()| file.sync_all()).and_then(|()| match &existing {
        Some(meta) => std::fs::set_permissions(&tmp, meta.permissions()),
        None => Ok(()),
    });
    drop(file);
    if let Err(err) = written {
        // Most likely a full disk. The file itself has not been touched.
        let _ = std::fs::remove_file(&tmp);
        return Err(err);
    }
    if std::fs::rename(&tmp, path).is_err() {
        // Another program may hold the file open.
        let _ = std::fs::remove_file(&tmp);
        return overwrite(path, contents);
    }
    Ok(())
}

/// Writes over a file that cannot be replaced, putting its contents back if that fails.
fn overwrite(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    let before = match std::fs::read(path) {
        Ok(before) => Some(before),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
        Err(err) => return Err(err),
    };
    std::fs::write(path, contents).inspect_err(|_| {
        if let Some(before) = &before {
            let _ = std::fs::write(path, before);
        }
    })
}

fn same_file(a: &Path, b: &Path) -> bool {
    matches!((std::fs::canonicalize(a), std::fs::canonicalize(b)), (Ok(a), Ok(b)) if a == b)
}

pub fn is_git_repo(root: &Path) -> bool {
    if !crate::trust::is_trusted(root) {
        return false;
    }
    root.join(".git").exists()
        || crate::proc::command("git")
            .args(["-C", &root.to_string_lossy(), "rev-parse", "--is-inside-work-tree"])
            .output()
            .is_ok_and(|o| o.status.success() && String::from_utf8_lossy(&o.stdout).trim() == "true")
}

fn walk_dir(
    root: &Path,
    dir: &Path,
    depth: usize,
    files: &mut usize,
    folders: &mut usize,
    out: &mut Vec<TreeEntry>,
) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let mut items: Vec<(String, PathBuf, bool)> = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == ".git" {
            continue;
        }
        let Ok(meta) = entry.metadata() else { continue };
        items.push((name, entry.path(), meta.is_dir()));
    }
    items.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| a.0.to_lowercase().cmp(&b.0.to_lowercase())));
    for (name, path, is_dir) in items {
        let rel = path
            .strip_prefix(root)
            .unwrap_or(&path)
            .to_string_lossy()
            .replace('\\', "/");
        if is_dir {
            *folders += 1;
            out.push(TreeEntry { rel, name, is_dir: true, depth });
            // Past the limit, what is beside the open folders is still listed but not entered.
            if *folders < MAX_TREE_FOLDERS && *files < MAX_TREE_FILES {
                walk_dir(root, &path, depth + 1, files, folders, out);
            }
        } else {
            *files += 1;
            out.push(TreeEntry { rel, name, is_dir: false, depth });
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct TreeListing {
    pub entries: Vec<TreeEntry>,
    /// The workspace has more files or folders than are listed.
    pub truncated: bool,
}

pub fn build_tree(root: &Path) -> Vec<TreeEntry> {
    list_workspace(root).entries
}

/// Lists a workspace tree, using Git's ignore rules for repositories.
pub fn list_workspace(root: &Path) -> TreeListing {
    if is_git_repo(root) {
        let output = crate::proc::command("git")
            .arg("-C")
            .arg(root)
            .args(["ls-files", "--cached", "--others", "--exclude-standard", "-z"])
            .output();
        if let Ok(out) = output {
            if out.status.success() {
                let listed = String::from_utf8_lossy(&out.stdout);
                let mut truncated = listed.split('\0').filter(|s| !s.is_empty()).count() > MAX_TREE_FILES;
                let mut file_rels: Vec<String> = listed
                    .split('\0')
                    .filter(|s| !s.is_empty())
                    .map(|s| s.replace('\\', "/"))
                    .filter(|s| !s.starts_with(".git/"))
                    .take(MAX_TREE_FILES)
                    .collect();
                file_rels.sort_by(|a, b| a.to_lowercase().cmp(&b.to_lowercase()));
                // Build a nested tree preserving folder ordering.
                let mut out = Vec::new();
                let mut folders: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
                for rel in &file_rels {
                    let parts: Vec<&str> = rel.split('/').collect();
                    for i in 1..parts.len() {
                        let dir = parts[..i].join("/");
                        if !folders.insert(dir) {
                            continue;
                        }
                        truncated |= folders.len() > MAX_TREE_FOLDERS;
                        if folders.len() <= MAX_TREE_FOLDERS {
                            let name = parts[i - 1].to_string();
                            out.push(TreeEntry { rel: parts[..i].join("/"), name, is_dir: true, depth: i - 1 });
                        }
                    }
                    let name = parts.last().unwrap_or(&"").to_string();
                    out.push(TreeEntry { rel: rel.clone(), name, is_dir: false, depth: parts.len() - 1 });
                }
                out.sort_by(|a, b| {
                    let ap: Vec<&str> = a.rel.split('/').collect();
                    let bp: Vec<&str> = b.rel.split('/').collect();
                    // Compare directory-by-directory; dirs before files at each level.
                    let n = ap.len().min(bp.len());
                    for i in 0..n {
                        let a_dir = i + 1 < ap.len() || a.is_dir;
                        let b_dir = i + 1 < bp.len() || b.is_dir;
                        if i + 1 == ap.len() && i + 1 == bp.len() {
                            return a.is_dir.cmp(&b.is_dir).reverse().then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
                        }
                        if ap[i] != bp[i] {
                            if a_dir && b_dir {
                                return ap[i].to_lowercase().cmp(&bp[i].to_lowercase());
                            }
                            return a_dir.cmp(&b_dir).reverse();
                        }
                    }
                    a.rel.len().cmp(&b.rel.len())
                });
                out.dedup_by(|a, b| a.rel == b.rel);
                return TreeListing { entries: out, truncated };
            }
        }
    }
    let mut out = Vec::new();
    let mut files = 0;
    let mut folders = 0;
    walk_dir(root, root, 0, &mut files, &mut folders, &mut out);
    TreeListing { entries: out, truncated: files >= MAX_TREE_FILES || folders >= MAX_TREE_FOLDERS }
}

/// Resolves the folder/file argument passed to the app at launch.
pub fn resolve_launch() -> LaunchInfo {
    let mut picked: Option<PathBuf> = None;
    if let Some(root) = std::env::var_os("TINTA_ROOT") {
        if !root.is_empty() {
            picked = Some(PathBuf::from(root));
        }
    }
    if picked.is_none() {
        let mut args: Vec<String> = std::env::args().skip(1).collect();
        // Skip Tauri/webview internal flags and any flag with a value.
        let mut i = 0;
        while i < args.len() {
            let a = args[i].clone();
            if a == "--" {
                if let Some(next) = args.get(i + 1) {
                    picked = Some(PathBuf::from(next));
                }
                break;
            }
            if a.starts_with('-') {
                i += 1;
                continue;
            }
            picked = Some(PathBuf::from(&a));
            break;
        }
        args.clear();
    }
    if let Ok(open) = std::env::var("TINTA_OPEN") {
        if !open.is_empty() && picked.is_some() {
            return finish_launch(picked.unwrap(), Some(open));
        }
    }
    let path = picked.unwrap_or_else(|| {
        let here = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        if here.parent().is_some() { here } else { last_folder().unwrap_or(here) }
    });
    finish_launch(path, None)
}

/// The folder to show when the app was opened from Finder or a launcher, which start it at `/`.
fn last_folder() -> Option<PathBuf> {
    let state = crate::settings::default_path()?;
    crate::settings::RecentLists::load(&crate::settings::recent_path(&state))
        .folders
        .into_iter()
        .map(PathBuf::from)
        .chain(crate::settings::Settings::load(&state).root.map(PathBuf::from))
        .find(|folder| folder.is_dir() && folder.parent().is_some())
}

fn finish_launch(path: PathBuf, explicit_open: Option<String>) -> LaunchInfo {
    let is_file = path.is_file();
    if is_file {
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().replace('\\', "/"));
        return LaunchInfo {
            root: paths::canonicalize(&parent).to_string_lossy().into_owned(),
            open_rel: name,
            read_only: false,
        };
    }
    let root = if path.as_os_str().is_empty() { PathBuf::from(".") } else { path };
    LaunchInfo {
        root: paths::canonicalize(&root).to_string_lossy().into_owned(),
        open_rel: explicit_open,
        read_only: false,
    }
}

#[tauri::command(async)]
pub fn launch_info() -> LaunchInfo {
    resolve_launch()
}

#[tauri::command(async)]
pub fn list_tree(root: String) -> Result<TreeListing, String> {
    let root_path = PathBuf::from(&root);
    if !root_path.is_dir() {
        return Err(format!("The folder {root} no longer exists. It may have been moved, renamed or deleted."));
    }
    Ok(list_workspace(&paths::canonicalize(&root_path)))
}

#[tauri::command(async)]
pub fn read_text_file(root: String, rel: String) -> Result<FileText, String> {
    let (abs, rel) = readable_path(&root, &rel)?;
    let meta = std::fs::metadata(&abs).map_err(|e| why(&e))?;
    if meta.is_dir() {
        return Err("It is a folder, not a file.".to_string());
    }
    if meta.len() > MAX_OPEN_BYTES {
        return Err(format!(
            "{rel} is too large to open ({:.1} MB; limit 8 MB)",
            meta.len() as f64 / (1024.0 * 1024.0)
        ));
    }
    let bytes = std::fs::read(&abs).map_err(|e| why(&e))?;
    let text = String::from_utf8(bytes).map_err(|_| "It is not a text file, or it uses an old text encoding. Tinta opens UTF-8 text.".to_string())?;
    Ok(FileText {
        rel,
        text,
        mtime: mtime_ms(&meta),
        size: meta.len(),
    })
}

#[tauri::command(async)]
pub fn read_media(root: String, rel: String) -> Result<MediaData, String> {
    let (abs, rel) = readable_path(&root, &rel)?;
    let meta = std::fs::metadata(&abs).map_err(|e| why(&e))?;
    if meta.len() > MAX_IMAGE_BYTES {
        return Err(format!(
            "{rel} is too large ({:.1} MB; limit 64 MB)",
            meta.len() as f64 / (1024.0 * 1024.0)
        ));
    }
    let ext = Path::new(&rel)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let mime = match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        "ico" => "image/x-icon",
        "svg" => "image/svg+xml",
        _ => "application/octet-stream",
    };
    let bytes = std::fs::read(&abs).map_err(|e| why(&e))?;
    Ok(MediaData {
        rel,
        mime: mime.to_string(),
        base64: base64::engine::general_purpose::STANDARD.encode(&bytes),
        size: meta.len(),
    })
}

/// Stats several files at once so open tabs can notice changes made by other programs.
#[tauri::command(async)]
pub fn files_stat(root: String, rels: Vec<String>) -> Vec<Option<u64>> {
    rels.iter()
        .map(|rel| {
            let (abs, _) = readable_path(&root, rel).ok()?;
            std::fs::metadata(abs).ok().filter(|m| m.is_file()).as_ref().and_then(mtime_ms)
        })
        .collect()
}

#[tauri::command(async)]
pub fn write_text_file(
    root: String,
    rel: String,
    text: String,
    expected_mtime: Option<u64>,
    create_new: Option<bool>,
    allow_outside: Option<bool>,
) -> Result<FileStat, String> {
    let (abs, _) = save_path(&root, &rel, allow_outside.unwrap_or(false))?;
    if create_new.unwrap_or(false) && abs.exists() {
        return Err("already-exists".into());
    }
    if let Some(expected) = expected_mtime {
        match std::fs::metadata(&abs) {
            Ok(meta) => {
                if let Some(actual) = mtime_ms(&meta) {
                    if actual != expected {
                        return Err(format!("disk-conflict:{actual}"));
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err("disk-missing".into()),
            Err(e) => return Err(why(&e)),
        }
    }
    if let Some(parent) = abs.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| why(&e))?;
    }
    write_atomic(&abs, text.as_bytes()).map_err(|e| why(&e))?;
    let meta = std::fs::metadata(&abs).map_err(|e| why(&e))?;
    Ok(FileStat {
        exists: true,
        is_dir: meta.is_dir(),
        is_file: meta.is_file(),
        mtime: mtime_ms(&meta),
        size: meta.len(),
    })
}

#[tauri::command(async)]
pub fn create_file(root: String, rel: String) -> Result<String, String> {
    let (abs, rel) = workspace_path(&root, &rel)?;
    if abs.exists() {
        return Err(format!("{rel} already exists. Choose another name."));
    }
    if let Some(parent) = abs.parent() {
        std::fs::create_dir_all(parent).map_err(|e| why(&e))?;
    }
    std::fs::write(&abs, b"").map_err(|e| why(&e))?;
    Ok(rel)
}

#[tauri::command(async)]
pub fn create_folder(root: String, rel: String) -> Result<String, String> {
    let (abs, rel) = workspace_path(&root, &rel)?;
    if abs.exists() {
        return Err(format!("{rel} already exists. Choose another name."));
    }
    std::fs::create_dir_all(&abs).map_err(|e| why(&e))?;
    Ok(rel)
}

#[tauri::command(async)]
pub fn rename_path(root: String, from: String, to: String) -> Result<String, String> {
    let (abs_from, from) = workspace_path(&root, &from)?;
    let (abs_to, to) = workspace_path(&root, &to)?;
    if !abs_from.exists() {
        return Err(format!("{from} no longer exists. It may have been moved, renamed or deleted."));
    }
    // A case-only rename finds the same file on case-insensitive disks.
    if abs_to.exists() && !same_file(&abs_from, &abs_to) {
        return Err(format!("{to} already exists. Choose another name."));
    }
    if let Some(parent) = abs_to.parent() {
        std::fs::create_dir_all(parent).map_err(|e| why(&e))?;
    }
    std::fs::rename(&abs_from, &abs_to).map_err(|e| why(&e))?;
    Ok(to)
}

#[tauri::command(async)]
pub fn move_path(root: String, from: String, to: String) -> Result<String, String> {
    let (abs_from, from) = workspace_path(&root, &from)?;
    let (abs_to, to) = workspace_path(&root, &to)?;
    if !abs_from.exists() {
        return Err(format!("{from} no longer exists. It may have been moved, renamed or deleted."));
    }
    if abs_to.exists() {
        return Err(format!("{to} already exists. Choose another name."));
    }
    if let Some(parent) = abs_to.parent() {
        std::fs::create_dir_all(parent).map_err(|e| why(&e))?;
    }
    if abs_from.is_dir() {
        std::fs::rename(&abs_from, &abs_to).map_err(|e| why(&e))?;
    } else if std::fs::rename(&abs_from, &abs_to).is_err() {
        std::fs::copy(&abs_from, &abs_to).map_err(|e| why(&e))?;
        std::fs::remove_file(&abs_from).map_err(|e| why(&e))?;
    }
    Ok(to)
}

#[tauri::command(async)]
pub fn copy_path(root: String, from: String, to: String) -> Result<String, String> {
    let (abs_from, from) = workspace_path(&root, &from)?;
    let (abs_to, to) = workspace_path(&root, &to)?;
    if !abs_from.exists() {
        return Err(format!("{from} no longer exists. It may have been moved, renamed or deleted."));
    }
    if abs_to.exists() {
        return Err(format!("{to} already exists. Choose another name."));
    }
    if let Some(parent) = abs_to.parent() {
        std::fs::create_dir_all(parent).map_err(|e| why(&e))?;
    }
    if abs_from.is_dir() {
        copy_dir_recursive(&abs_from, &abs_to).map_err(|e| why(&e))?;
    } else {
        std::fs::copy(&abs_from, &abs_to).map_err(|e| why(&e))?;
    }
    Ok(to)
}

fn copy_dir_recursive(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        if entry.metadata()?.is_dir() {
            copy_dir_recursive(&entry.path(), &target)?;
        } else {
            std::fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

#[tauri::command(async)]
pub fn delete_path(root: String, rel: String) -> Result<String, String> {
    let (abs, rel) = workspace_path(&root, &rel)?;
    if !abs.exists() {
        return Err(format!("{rel} no longer exists. It may have been moved, renamed or deleted."));
    }
    trash::move_to_trash(&abs).map_err(|e| detailed("It could not be moved to the Trash.", e))?;
    Ok(rel)
}

/// Shows a file or folder in Finder or File Explorer. An empty `rel` is the open folder itself.
#[tauri::command(async)]
pub fn reveal_in_file_manager(root: String, rel: String) -> Result<(), String> {
    let mut path = paths::canonicalize(&root);
    if !rel.is_empty() {
        path.push(normalize_rel(&rel, true)?);
    }
    // Explorer would open another folder without a word.
    std::fs::symlink_metadata(&path).map_err(|e| why(&e))?;
    reveal(&path)
}

/// Asks Explorer itself. Its command line opens Documents for paths it does not understand, and
/// does not always select the item.
#[cfg(windows)]
fn reveal(path: &Path) -> Result<(), String> {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "shell32")]
    extern "system" {
        fn ILCreateFromPathW(path: *const u16) -> *mut c_void;
        fn ILFree(item: *mut c_void);
        fn SHOpenFolderAndSelectItems(folder: *const c_void, count: u32, items: *const *const c_void, flags: u32) -> i32;
    }
    #[link(name = "ole32")]
    extern "system" {
        fn CoInitializeEx(reserved: *const c_void, mode: u32) -> i32;
        fn CoUninitialize();
    }
    const APARTMENT_THREADED: u32 = 2;
    let wide: Vec<u16> = windows_path(path).encode_wide().chain([0]).collect();
    // On a thread of its own, as the call needs one that is set up for it.
    let shown = std::thread::spawn(move || {
        // SAFETY: `wide` ends in a zero and outlives the calls, and the item is checked and freed once.
        unsafe {
            let ready = CoInitializeEx(std::ptr::null(), APARTMENT_THREADED) >= 0;
            let item = ILCreateFromPathW(wide.as_ptr());
            let shown = !item.is_null() && SHOpenFolderAndSelectItems(item, 0, std::ptr::null(), 0) >= 0;
            if !item.is_null() {
                ILFree(item);
            }
            if ready {
                CoUninitialize();
            }
            shown
        }
    });
    if shown.join().unwrap_or(false) {
        Ok(())
    } else {
        Err("File Explorer did not open.".into())
    }
}

/// Paths in the workspace are kept with `/`, which Explorer does not take.
#[cfg(any(windows, test))]
fn windows_path(path: &Path) -> std::ffi::OsString {
    path.to_string_lossy().replace('/', "\\").into()
}

#[cfg(not(windows))]
fn reveal(path: &Path) -> Result<(), String> {
    let mut command;
    if cfg!(target_os = "macos") {
        // Plain `open` would start an app, which is a folder on a Mac.
        command = crate::proc::command("open");
        command.arg("-R").arg(path);
    } else {
        command = crate::proc::command("xdg-open");
        command.arg(if path.is_dir() { path } else { path.parent().unwrap_or(path) });
    }
    let mut child = command.stdin(std::process::Stdio::null()).spawn().map_err(|e| why(&e))?;
    std::thread::spawn(move || child.wait());
    Ok(())
}

#[tauri::command]
pub async fn pick_folder(window: tauri::WebviewWindow, dir: Option<String>) -> Result<Option<String>, String> {
    pick(window, Pick::Folder, dir).await
}

#[tauri::command]
pub async fn pick_file(window: tauri::WebviewWindow, dir: Option<String>) -> Result<Option<String>, String> {
    pick(window, Pick::File, dir).await
}

/// Asks where to save a file, starting with `name` in `dir`. The dialog asks before replacing one.
#[tauri::command]
pub async fn pick_save_path(window: tauri::WebviewWindow, dir: String, name: String) -> Result<Option<String>, String> {
    pick(window, Pick::Save(name), Some(dir)).await
}

enum Pick {
    Folder,
    File,
    Save(String),
}

/// Has the Mac's save panel show the ending of a name. Hidden, it would turn "a.md" into "a.md.txt".
#[cfg(any(target_os = "macos", windows))]
fn show_endings() {
    #[cfg(target_os = "macos")]
    {
        use objc2_foundation::{NSUserDefaults, ns_string};
        NSUserDefaults::standardUserDefaults().setBool_forKey(false, ns_string!("NSNavLastUserSetHideExtensionButtonState"));
    }
}

/// A chosen path as the open folder is named: dialogs give `/tmp/a` for `/private/tmp/a`. A link
/// itself keeps its name, and so does a file that does not exist yet.
fn real_path(path: &Path) -> String {
    match (path.parent(), path.file_name()) {
        (Some(dir), Some(name)) => paths::canonicalize(dir).join(name).to_string_lossy().into_owned(),
        _ => path.to_string_lossy().into_owned(),
    }
}

/// Shows the system's own dialog, attached to the window that asks.
#[cfg(any(target_os = "macos", windows))]
async fn pick(window: tauri::WebviewWindow, what: Pick, dir: Option<String>) -> Result<Option<String>, String> {
    let (send, receive) = std::sync::mpsc::channel();
    let parent = window.clone();
    // Dialogs are made on the main thread, and waited for elsewhere.
    window
        .run_on_main_thread(move || {
            let mut dialog = rfd::AsyncFileDialog::new().set_parent(&parent);
            if let Some(dir) = dir.map(paths::strip_verbatim_prefix).filter(|dir| dir.is_dir()) {
                dialog = dialog.set_directory(dir);
            }
            let answer: std::pin::Pin<Box<dyn Future<Output = Option<rfd::FileHandle>> + Send>> = match what {
                Pick::Folder => Box::pin(dialog.pick_folder()),
                Pick::File => Box::pin(dialog.pick_file()),
                Pick::Save(name) => {
                    show_endings();
                    Box::pin(dialog.set_file_name(name).save_file())
                }
            };
            tauri::async_runtime::spawn(async move {
                let _ = send.send(answer.await.map(|file| real_path(file.path())));
            });
        })
        .map_err(|e| detailed("The window to choose a file could not be shown.", e))?;
    tauri::async_runtime::spawn_blocking(move || receive.recv())
        .await
        .ok()
        .and_then(Result::ok)
        .ok_or_else(|| "The window to choose a file could not be shown.".to_string())
}

#[cfg(not(any(target_os = "macos", windows)))]
async fn pick(_window: tauri::WebviewWindow, what: Pick, dir: Option<String>) -> Result<Option<String>, String> {
    let (zenity, kdialog, name) = match what {
        Pick::Folder => ("--file-selection --directory", "--getexistingdirectory", String::new()),
        Pick::File => ("--file-selection", "--getopenfilename", String::new()),
        Pick::Save(name) => ("--file-selection --save --confirm-overwrite", "--getsavefilename", name),
    };
    let script = format!(
        "if command -v zenity >/dev/null 2>&1; then exec zenity {zenity} --filename=\"$1\"; elif command -v kdialog >/dev/null 2>&1; then exec kdialog {kdialog} \"$1\"; else echo 'no folder picker available (install zenity or kdialog)' >&2; exit 2; fi"
    );
    let start = format!("{}/{name}", dir.unwrap_or_else(|| ".".into()));
    let out = tauri::async_runtime::spawn_blocking(move || {
        crate::proc::command("sh").args(["-c", &script, "sh", &start]).stdin(std::process::Stdio::null()).output()
    })
    .await
    .map_err(|e| detailed("The window to choose a file could not be shown.", e))?
    .map_err(|e| detailed("The window to choose a file could not be shown.", e))?;
    picked(out.status.success(), &String::from_utf8_lossy(&out.stdout), &String::from_utf8_lossy(&out.stderr))
}

/// The chosen path, or `None` when the dialog was cancelled.
#[cfg(any(test, not(any(target_os = "macos", windows))))]
fn picked(ok: bool, stdout: &str, stderr: &str) -> Result<Option<String>, String> {
    let (path, problem) = (stdout.trim(), stderr.trim());
    if ok {
        return Ok((!path.is_empty()).then(|| real_path(Path::new(path))));
    }
    // Cancelling fails too, silently.
    if problem.is_empty() {
        return Ok(None);
    }
    Err(detailed("The window to choose a file could not be shown.", problem))
}

/// Opens an http(s)/mailto URL in the user's default browser.
#[tauri::command(async)]
pub fn open_external(url: String) -> Result<(), String> {
    let lower = url.to_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://") || lower.starts_with("mailto:")) {
        return Err("Tinta only opens web and email links.".into());
    }
    if url.chars().any(|c| c.is_control() || c.is_whitespace() || matches!(c, '"' | '<' | '>' | '\\')) {
        return Err("The address has characters that are not allowed in a link.".into());
    }
    let (program, args): (String, Vec<String>) = if cfg!(target_os = "macos") {
        ("open".into(), vec![url])
    } else if cfg!(target_os = "windows") {
        // Never through `cmd`, which would run anything after an `&` in the address.
        ("rundll32".into(), vec!["url.dll,FileProtocolHandler".into(), url])
    } else {
        ("xdg-open".into(), vec![url])
    };
    crate::proc::command(program)
        .args(&args)
        .stdin(std::process::Stdio::null())
        .spawn()
        .map_err(|e| why(&e))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_open_folder_and_what_is_in_it_can_be_revealed() {
        assert_eq!(windows_path(Path::new("C:\\My Work\\src/main.rs")), "C:\\My Work\\src\\main.rs");
        let root = temp_root("reveal");
        let r = root.to_string_lossy().into_owned();
        let missing = reveal_in_file_manager(r.clone(), "gone.txt".into()).unwrap_err();
        assert!(!missing.contains("name first"), "{missing}");
        assert!(reveal_in_file_manager(r, "../x".into()).is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Opens real Explorer windows and asks them what is selected. Run on Windows by hand:
    /// `cargo test explorer_selects -- --ignored`
    #[cfg(windows)]
    #[test]
    #[ignore]
    fn explorer_selects_what_was_asked_for() {
        let root = temp_root("reveal real").join("My Work, 2");
        std::fs::create_dir_all(root.join("src dir")).unwrap();
        std::fs::write(root.join("src dir/a file.txt"), "a").unwrap();
        let r = paths::canonicalize(&root).to_string_lossy().into_owned();
        for (rel, wanted) in [("", r.clone()), ("src dir/a file.txt", format!("{r}\\src dir\\a file.txt"))] {
            reveal_in_file_manager(r.clone(), rel.into()).unwrap();
            let mut seen = String::new();
            for _ in 0..20 {
                std::thread::sleep(std::time::Duration::from_secs(1));
                let out = std::process::Command::new("powershell")
                    .args(["-NoProfile", "-Command", "(New-Object -ComObject Shell.Application).Windows() | % { $_.Document.SelectedItems() | % { $_.Path } }"])
                    .output()
                    .unwrap();
                seen = String::from_utf8_lossy(&out.stdout).into_owned();
                if seen.lines().any(|line| line.trim().eq_ignore_ascii_case(&wanted)) {
                    break;
                }
            }
            println!("wanted {wanted}\nselected {seen}");
            assert!(seen.lines().any(|line| line.trim().eq_ignore_ascii_case(&wanted)), "wanted {wanted}, got {seen}");
        }
    }

    #[test]
    fn writes_guard_existing_missing_and_moved_targets() {
        let root = temp_root("guards");
        let r = root.to_string_lossy().into_owned();
        std::fs::create_dir_all(root.join("dir")).unwrap();
        std::fs::write(root.join("a.txt"), "a").unwrap();
        std::fs::write(root.join("dir/a.txt"), "keep").unwrap();
        assert!(move_path(r.clone(), "a.txt".into(), "dir/a.txt".into()).is_err());
        assert_eq!(std::fs::read_to_string(root.join("dir/a.txt")).unwrap(), "keep");
        let write = |rel: &str, mtime, new| write_text_file(r.clone(), rel.into(), "x".into(), mtime, new, None);
        assert_eq!(write("a.txt", None, Some(true)).unwrap_err(), "already-exists");
        assert_eq!(write("gone.txt", Some(1), None).unwrap_err(), "disk-missing");
        assert!(write("a.txt", Some(1), None).unwrap_err().starts_with("disk-conflict:"));
        write("a.txt", None, None).unwrap();
        assert_eq!(std::fs::read_to_string(root.join("a.txt")).unwrap(), "x");
        assert!(std::fs::read_dir(&root).unwrap().flatten().all(|e| !e.file_name().to_string_lossy().contains("tinta-")));
        rename_path(r.clone(), "a.txt".into(), "A.txt".into()).unwrap();
        assert!(files_stat(r, vec!["A.txt".into(), "nope".into()])[1].is_none());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn cancelling_a_file_dialog_is_not_an_error() {
        // Compared as paths, as Windows joins them with its own slash.
        let chosen = picked(true, "/no such place/b.txt\n", "").unwrap().unwrap();
        assert_eq!(Path::new(&chosen), Path::new("/no such place/b.txt"));
        #[cfg(target_os = "macos")]
        assert_eq!(real_path(Path::new("/tmp/new file.txt")), "/private/tmp/new file.txt");
        assert_eq!(picked(false, "", ""), Ok(None));
        assert!(picked(false, "", "no display").unwrap_err().ends_with("\nDetails: no display"));
    }

    #[cfg(unix)]
    #[test]
    fn saving_through_a_link_changes_its_target_and_keeps_the_link() {
        use std::os::unix::fs::symlink;
        let root = temp_root("links");
        let outside = temp_root("links-outside");
        let r = root.to_string_lossy().into_owned();
        std::fs::write(root.join("real.md"), "hi").unwrap();
        std::fs::write(outside.join("far.md"), "far").unwrap();
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::write(root.join(".git/config"), "safe").unwrap();
        symlink("real.md", root.join("link.md")).unwrap();
        symlink(outside.join("far.md"), root.join("far.md")).unwrap();
        symlink(".git/config", root.join("sneaky")).unwrap();
        let write = |rel: &str, outside| write_text_file(r.clone(), rel.into(), "x".into(), None, None, outside);
        assert_eq!(read_text_file(r.clone(), "link.md".into()).unwrap().text, "hi");
        write("link.md", None).unwrap();
        assert!(std::fs::symlink_metadata(root.join("link.md")).unwrap().is_symlink());
        assert_eq!(std::fs::read_to_string(root.join("real.md")).unwrap(), "x");
        assert!(write("far.md", None).unwrap_err().starts_with("outside-link:"));
        assert_eq!(std::fs::read_to_string(outside.join("far.md")).unwrap(), "far");
        write("far.md", Some(true)).unwrap();
        assert_eq!(std::fs::read_to_string(outside.join("far.md")).unwrap(), "x");
        assert!(write("sneaky", Some(true)).is_err());
        assert_eq!(std::fs::read_to_string(root.join(".git/config")).unwrap(), "safe");
        for dir in [root, outside] {
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[cfg(unix)]
    #[test]
    fn files_in_folders_that_refuse_new_files_can_still_be_saved() {
        use std::os::unix::fs::PermissionsExt;
        let root = temp_root("locked");
        let file = root.join("a.txt");
        std::fs::write(&file, "before").unwrap();
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o555)).unwrap();
        let saved = write_atomic(&file, b"after");
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).unwrap();
        saved.unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "after");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Point `TINTA_TEST_SMALL_DISK` at a disk with less than 4 MB free.
    #[test]
    fn a_full_disk_leaves_the_file_as_it_was() {
        let Some(disk) = std::env::var_os("TINTA_TEST_SMALL_DISK") else { return };
        let file = PathBuf::from(disk).join("a.txt");
        std::fs::write(&file, "before").unwrap();
        assert!(write_atomic(&file, &vec![b'x'; 4 * 1024 * 1024]).is_err());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "before");
        assert_eq!(std::fs::read_dir(file.parent().unwrap()).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().contains("tinta-")).count(), 0);
    }

    #[test]
    fn open_external_rejects_shell_like_addresses() {
        for url in ["file:///etc/passwd", "https://x/ calc", "https://x/\"&calc", "https://x/\n"] {
            assert!(open_external(url.into()).is_err(), "{url}");
        }
    }

    fn temp_root(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "tinta-fs-{name}-{}-{}",
            process_id(),
            std::time::SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn process_id() -> u32 {
        std::process::id()
    }

    #[test]
    fn normalize_rel_rejects_unsafe_paths() {
        assert_eq!(normalize_rel("src/main.rs", false).unwrap(), "src/main.rs");
        assert_eq!(normalize_rel("./a\\b.txt", false).unwrap(), "a/b.txt");
        assert!(normalize_rel("/etc/passwd", false).is_err());
        assert!(normalize_rel("../x", false).is_err());
        assert!(normalize_rel(".git/config", true).is_err());
        assert!(normalize_rel("", false).is_err());
    }

    #[test]
    fn reads_writes_creates_renames_and_copies() {
        let root = temp_root("rw");
        let root_s = root.to_string_lossy().into_owned();
        create_folder(root_s.clone(), "src".into()).unwrap();
        create_file(root_s.clone(), "src/main.rs".into()).unwrap();
        let saved = write_text_file(root_s.clone(), "src/main.rs".into(), "fn main() {}\n".into(), None, None, None).unwrap();
        assert_eq!(saved.size, 13);
        let read = read_text_file(root_s.clone(), "src/main.rs".into()).unwrap();
        assert_eq!(read.text, "fn main() {}\n");
        let moved = rename_path(root_s.clone(), "src/main.rs".into(), "src/app.rs".into()).unwrap();
        assert_eq!(moved, "src/app.rs");
        copy_path(root_s.clone(), "src/app.rs".into(), "src/copy.rs".into()).unwrap();
        assert!(root.join("src/copy.rs").is_file());
        assert_eq!(read_text_file(root_s.clone(), "src/copy.rs".into()).unwrap().text, "fn main() {}\n");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn build_tree_lists_workspace_entries_without_git_metadata() {
        let root = temp_root("tree");
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::write(root.join("README.md"), "hi").unwrap();
        std::fs::write(root.join("src/main.rs"), "fn main() {}").unwrap();
        std::fs::write(root.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        let tree = build_tree(&root);
        let rels: Vec<&str> = tree.iter().map(|t| t.rel.as_str()).collect();
        assert!(rels.contains(&"README.md"));
        assert!(rels.contains(&"src"));
        assert!(rels.contains(&"src/main.rs"));
        assert!(!rels.iter().any(|r| r.starts_with(".git")));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn delete_path_refuses_missing_and_git_paths() {
        let root = temp_root("delete");
        let root_s = root.to_string_lossy().into_owned();
        assert!(delete_path(root_s.clone(), "missing.txt".into()).is_err());
        assert!(delete_path(root_s, ".git/config".into()).is_err());
        let _ = std::fs::remove_dir_all(&root);
    }
}
