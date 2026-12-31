//! Folders the user has said they trust. A folder can carry code that runs by itself: Git runs
//! programs named in a repository's settings, language servers load project files, and formatters
//! come from the project. None of them start until its folder is trusted.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use crate::{paths, settings};

fn list_path() -> Option<PathBuf> {
    Some(settings::default_path()?.with_file_name("trusted.json"))
}

fn trusted() -> &'static Mutex<BTreeSet<PathBuf>> {
    static TRUSTED: OnceLock<Mutex<BTreeSet<PathBuf>>> = OnceLock::new();
    TRUSTED.get_or_init(|| Mutex::new(load()))
}

fn load() -> BTreeSet<PathBuf> {
    list_path()
        .and_then(|path| std::fs::read(path).ok())
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

/// Whether `folder` or one it is inside of is on the list. Trusting a home folder or a drive says
/// nothing about what gets unpacked below it, so those cover only themselves.
fn covers(list: &BTreeSet<PathBuf>, folder: &Path, home: Option<&Path>) -> bool {
    list.contains(folder)
        || folder.ancestors().skip(1).any(|up| up.parent().is_some() && Some(up) != home && list.contains(up))
}

pub fn is_trusted(folder: &Path) -> bool {
    if cfg!(test) {
        return !folder.components().any(|part| part.as_os_str() == "untrusted");
    }
    let folder = paths::canonicalize(folder);
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(paths::canonicalize);
    covers(&trusted().lock().unwrap_or_else(|p| p.into_inner()), &folder, home.as_deref())
}

#[tauri::command(async)]
pub fn folder_trusted(root: String) -> bool {
    is_trusted(Path::new(&root))
}

#[tauri::command(async)]
pub fn trust_folder(root: String) -> Result<(), String> {
    let mut list = trusted().lock().unwrap_or_else(|p| p.into_inner());
    // Another copy of the app may have added some.
    list.extend(load());
    list.insert(paths::canonicalize(&root));
    let Some(path) = list_path() else { return Ok(()) };
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| crate::explain::why(&e))?;
    }
    let json = serde_json::to_vec_pretty(&*list).map_err(|e| e.to_string())?;
    crate::commands::fs::write_atomic(&path, &json).map_err(|e| crate::explain::why(&e))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trust_covers_subfolders_but_not_everything_below_home() {
        let list: BTreeSet<PathBuf> = ["/home/me", "/home/me/dev/app", "/"].iter().map(PathBuf::from).collect();
        let home = Some(Path::new("/home/me"));
        let ok = |folder: &str| covers(&list, Path::new(folder), home);
        assert!(ok("/home/me") && ok("/home/me/dev/app") && ok("/home/me/dev/app/web"));
        assert!(!ok("/home/me/Downloads/thing") && !ok("/home/me/dev/app2") && !ok("/tmp/x"));
    }
}
