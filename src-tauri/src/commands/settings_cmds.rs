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
    prefs.save(&settings::prefs_path(&state_path)).map_err(|e| e.to_string())?;
    if window_id == "main" {
        state.session_saved = Some(true);
        state.save(&state_path).map_err(|e| e.to_string())?;
    } else {
        settings::move_window(&state_path, &window_id, &root);
    }
    // Every window also keeps one session per workspace, which `load_state` prefers.
    state.save(&settings::session_path(&state_path, &window_id, &root)).map_err(|e| e.to_string())?;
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
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.to_string()),
            _ => Ok(()),
        };
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let json = serde_json::to_vec(&drafts).map_err(|e| e.to_string())?;
    crate::commands::fs::write_atomic(&path, &json).map_err(|e| e.to_string())
}

#[tauri::command(async)]
pub fn load_drafts(window_id: String, root: String) -> Vec<serde_json::Value> {
    drafts_path(&window_id, &root)
        .and_then(|path| std::fs::read(path).ok())
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

#[tauri::command]
pub fn save_global_prefs(settings: Settings) -> Result<(), String> {
    let Some(state_path) = settings::default_path() else {
        return Ok(());
    };
    let prefs = settings.global_prefs();
    prefs.save(&settings::prefs_path(&state_path)).map_err(|e| e.to_string())?;
    Ok(())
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
