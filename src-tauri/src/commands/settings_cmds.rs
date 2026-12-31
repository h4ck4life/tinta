//! Persisted preferences, session state, recents and multi-window registry.

use serde::Serialize;

use crate::settings::{self, RecentLists, Settings};

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LoadedState {
    pub settings: Settings,
    pub recent_files: Vec<String>,
    pub recent_folders: Vec<String>,
    pub state_path: Option<String>,
    pub window_id: String,
    pub root: String,
}

fn load_pref_base(state_path: &std::path::Path) -> Settings {
    let prefs_path = settings::prefs_path(state_path);
    if prefs_path.is_file() {
        return Settings::load(&prefs_path).global_prefs();
    }
    Settings::load(state_path).global_prefs()
}

fn merge_window_settings(window_id: &str, root: &str) -> Settings {
    let Some(state_path) = settings::default_path() else {
        return Settings::default();
    };
    let prefs = load_pref_base(&state_path);
    let session_file = settings::session_path(&state_path, window_id, root);
    // Versions before this one saved the main window only to `state.conf`, which can leave an older
    // session file behind. Use whichever was written last.
    let modified = |path: &std::path::Path| std::fs::metadata(path).and_then(|m| m.modified()).ok();
    let outdated = window_id == "main"
        && Settings::load(&state_path).root.as_deref() == Some(root)
        && modified(&state_path) > modified(&session_file);
    let session = if session_file.is_file() && !outdated {
        let loaded = Settings::load(&session_file);
        loaded.has_session_data().then_some(loaded)
    } else if window_id == "main" {
        let legacy = Settings::load(&state_path);
        let same_root = legacy.root.as_deref().is_none_or(|r| r == root);
        (same_root && legacy.has_session_data()).then_some(legacy)
    } else {
        None
    };
    let mut merged = session.unwrap_or_default();
    merged.apply_prefs(&prefs);
    if merged.root.is_none() {
        merged.root = Some(root.to_string());
    }
    merged
}

#[tauri::command]
pub fn load_state(window_id: String, root: String) -> LoadedState {
    let settings = merge_window_settings(&window_id, &root);
    let state_path = settings::default_path();
    let recents = state_path
        .as_ref()
        .map(|p| RecentLists::load(&settings::recent_path(p)))
        .unwrap_or_default();
    LoadedState {
        settings,
        recent_files: recents.files,
        recent_folders: recents.folders,
        state_path: state_path.map(|p| p.to_string_lossy().into_owned()),
        window_id,
        root,
    }
}

#[tauri::command]
pub fn save_state(window_id: String, root: String, mut state: Settings) -> Result<(), String> {
    let Some(state_path) = settings::default_path() else {
        return Ok(());
    };
    state.root = Some(root.clone());
    if let Some(parent) = state_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    // Global preferences are shared across windows and workspaces.
    let prefs = state.global_prefs();
    prefs.save(&settings::prefs_path(&state_path)).map_err(|e| crate::explain::why(&e))?;
    if window_id == "main" {
        state.session_saved = Some(true);
        state.save(&state_path).map_err(|e| crate::explain::why(&e))?;
    } else {
        settings::move_window(&state_path, &window_id, &root);
    }
    // Every window also keeps one session per workspace, which `load_state` prefers.
    state.save(&settings::session_path(&state_path, &window_id, &root)).map_err(|e| crate::explain::why(&e))?;
    Ok(())
}

/// Unsaved buffers, kept beside the session so a crash or forced quit cannot lose them.
fn drafts_path(window_id: &str, root: &str) -> Option<std::path::PathBuf> {
    Some(settings::session_path(&settings::default_path()?, window_id, root).with_extension("drafts.json"))
}

#[tauri::command(async)]
pub fn save_drafts(window_id: String, root: String, drafts: Vec<serde_json::Value>) -> Result<(), String> {
    let Some(path) = drafts_path(&window_id, &root) else { return Ok(()) };
    if drafts.is_empty() {
        return match std::fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(crate::explain::why(&e)),
            _ => Ok(()),
        };
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| crate::explain::why(&e))?;
    }
    let json = serde_json::to_vec(&drafts).map_err(|e| e.to_string())?;
    crate::commands::fs::write_atomic(&path, &json).map_err(|e| crate::explain::why(&e))
}

#[tauri::command(async)]
pub fn load_drafts(window_id: String, root: String) -> Vec<serde_json::Value> {
    drafts_path(&window_id, &root)
        .and_then(|path| std::fs::read(path).ok())
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

/// Notes are tabs without a file. Each one is a file of its own beside the settings, so windows, and
/// copies of Tinta running side by side, never write over each other's.
#[derive(Clone, Debug, PartialEq, Serialize, serde::Deserialize)]
pub struct Note {
    pub id: String,
    pub window: String,
    pub number: u32,
    pub text: String,
    pub eol: String,
}

fn notes_dir() -> Option<std::path::PathBuf> {
    Some(settings::default_path()?.with_file_name("notes"))
}

fn note_path(dir: &std::path::Path, id: &str) -> Result<std::path::PathBuf, String> {
    let plain = !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
    if plain { Ok(dir.join(format!("{id}.json"))) } else { Err("This note has a name Tinta did not give it.".into()) }
}

fn write_note(dir: &std::path::Path, note: &Note) -> Result<(), String> {
    let path = note_path(dir, &note.id)?;
    std::fs::create_dir_all(dir).map_err(|e| crate::explain::why(&e))?;
    let json = serde_json::to_vec(note).map_err(|e| e.to_string())?;
    crate::commands::fs::write_atomic(&path, &json).map_err(|e| crate::explain::why(&e))
}

/// The notes of one window. The main window also takes in those of windows that are gone.
fn read_notes(dir: &std::path::Path, window_id: &str, windows: &[String]) -> Result<Vec<Note>, String> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(crate::explain::why(&e)),
    };
    let mut notes: Vec<Note> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .filter_map(|path| serde_json::from_slice(&std::fs::read(path).ok()?).ok())
        .filter(|note: &Note| note.window == window_id || (window_id == "main" && !windows.contains(&note.window)))
        .collect();
    notes.sort_by(|a, b| a.number.cmp(&b.number).then_with(|| a.id.cmp(&b.id)));
    Ok(notes)
}

#[tauri::command(async)]
pub fn save_note(note: Note) -> Result<(), String> {
    write_note(&notes_dir().ok_or("There is no settings folder to keep notes in.")?, &note)
}

#[tauri::command(async)]
pub fn delete_note(id: String) -> Result<(), String> {
    let Some(dir) = notes_dir() else { return Ok(()) };
    match std::fs::remove_file(note_path(&dir, &id)?) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(crate::explain::why(&e)),
        _ => Ok(()),
    }
}

#[tauri::command(async)]
pub fn load_notes(window_id: String) -> Result<Vec<Note>, String> {
    let (Some(dir), Some(state_path)) = (notes_dir(), settings::default_path()) else { return Ok(Vec::new()) };
    let registry = settings::WindowRegistry::load(&settings::windows_path(&state_path));
    let windows: Vec<String> = registry.windows.into_iter().map(|w| w.id).collect();
    read_notes(&dir, &window_id, &windows)
}

#[tauri::command]
pub fn record_recent_file(path: String) -> RecentLists {
    let Some(state_path) = settings::default_path() else {
        return RecentLists::default();
    };
    settings::record_recent_file(&state_path, &path)
}

#[tauri::command]
pub fn record_recent_folder(path: String) -> RecentLists {
    let Some(state_path) = settings::default_path() else {
        return RecentLists::default();
    };
    settings::record_recent_folder(&state_path, &path)
}

#[tauri::command]
pub fn clear_recents() -> RecentLists {
    let Some(state_path) = settings::default_path() else {
        return RecentLists::default();
    };
    settings::update_recent(&state_path, |lists| {
        lists.files.clear();
        lists.folders.clear();
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notes_are_kept_apart_and_never_lost_with_their_window() {
        let dir = std::env::temp_dir().join(format!("tinta-notes-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let note = |id: &str, window: &str, number| Note { id: id.into(), window: window.into(), number, text: format!("text of {id}\n"), eol: "\n".into() };
        assert_eq!(read_notes(&dir, "main", &[]).unwrap(), vec![]);
        let all = [note("b2", "main", 2), note("a1", "main", 1), note("c3", "win-2", 1), note("d4", "closed", 3)];
        for n in &all {
            write_note(&dir, n).unwrap();
        }
        std::fs::write(dir.join("broken.json"), "{").unwrap();
        let ids = |window: &str| -> Vec<String> { read_notes(&dir, window, &["win-2".into()]).unwrap().into_iter().map(|n| n.id).collect() };
        assert_eq!(ids("main"), ["a1", "b2", "d4"]);
        assert_eq!(ids("win-2"), ["c3"]);
        assert_eq!(read_notes(&dir, "win-2", &["win-2".into()]).unwrap()[0], all[2]);
        for id in ["", "../state", "a/b", "a.b"] {
            assert!(note_path(&dir, id).is_err(), "{id}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn merged_settings_apply_saved_prefs_over_session() {
        let dir = std::env::temp_dir().join(format!("tinta-cmd-settings-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let state_path = dir.join("state.conf");
        let settings = Settings {
            font_size: Some(18.0),
            root: Some("/tmp/ws".into()),
            open_files: vec!["a.txt".into()],
            ..Settings::default()
        };
        settings.save(&state_path).unwrap();
        let prefs = Settings { font_size: Some(14.0), ..Settings::default() };
        prefs.save(&settings::prefs_path(&state_path)).unwrap();
        let session = settings::session_path(&state_path, "main", "/tmp/ws");
        std::fs::create_dir_all(session.parent().unwrap()).unwrap();
        let saved = Settings {
            root: Some("/tmp/ws".into()),
            open_files: vec!["b.txt".into()],
            font_size: Some(20.0),
            ..Settings::default()
        };
        saved.save(&session).unwrap();
        let mut merged = Settings::load(&session);
        let prefs_base = Settings::load(&settings::prefs_path(&state_path)).global_prefs();
        merged.apply_prefs(&prefs_base);
        assert_eq!(merged.open_files, vec!["b.txt".to_string()]);
        assert_eq!(merged.font_size, Some(14.0), "prefs win over stale session value");
        let recents = settings::record_recent_file(&state_path, "/tmp/ws/a.txt");
        assert_eq!(recents.files[0], "/tmp/ws/a.txt");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
