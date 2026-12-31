//! Secondary editor windows and window lifecycle.

use std::collections::HashSet;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use tauri::{Emitter, Manager, WebviewUrl, WebviewWindowBuilder};

use crate::settings;

static FALLBACK_WINDOW_N: AtomicUsize = AtomicUsize::new(1);

fn escape_js_json(value: &serde_json::Value) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "null".into())
}

fn build_secondary(
    app: &tauri::AppHandle,
    window_id: &str,
    root: &str,
    open_rel: Option<&str>,
) -> Result<(), String> {
    if app.get_webview_window(window_id).is_some() {
        if let Some(win) = app.get_webview_window(window_id) {
            let _ = win.set_focus();
        }
        return Ok(());
    }
    let boot = serde_json::json!({
        "windowId": window_id,
        "root": root,
        "openRel": open_rel,
    });
    let script = format!("window.__TINTA_BOOT__ = {};", escape_js_json(&boot));
    let builder = WebviewWindowBuilder::new(app, window_id, WebviewUrl::App("index.html".into()));
    // As the main window in tauri.conf.json: the top bar takes the place of the title bar.
    #[cfg(target_os = "macos")]
    let builder = builder
        .title_bar_style(tauri::TitleBarStyle::Overlay)
        .hidden_title(true)
        .traffic_light_position(tauri::LogicalPosition::new(14.0, 20.0));
    // As in tauri.windows.conf.json: the page draws the window's buttons. The shadow also gives
    // the rounded corners of Windows 11.
    #[cfg(windows)]
    let builder = builder.decorations(false).shadow(true);
    builder
        .title("Tinta")
        .inner_size(1180.0, 760.0)
        .min_inner_size(900.0, 560.0)
        // Tauri's own file-drop handling would swallow drags inside the file tree.
        .disable_drag_drop_handler()
        .initialization_script(&script)
        .build()
        .map_err(|e| crate::explain::detailed("The system did not open a new window.", e))?;
    Ok(())
}

/// Opens an independent editor window on a workspace or file.
#[tauri::command]
pub fn open_editor_window(
    app: tauri::AppHandle,
    root: String,
    open_rel: Option<String>,
    secondary: Option<bool>,
) -> Result<String, String> {
    let root_canon = crate::paths::canonicalize(&root);
    let root_str = root_canon.to_string_lossy().into_owned();
    if !root_canon.is_dir() {
        return Err(format!("The folder {root} no longer exists. It may have been moved, renamed or deleted."));
    }
    let secondary = secondary.unwrap_or(true);
    if !secondary {
        build_secondary(&app, "main", &root_str, open_rel.as_deref())?;
        return Ok("main".into());
    }
    let (id, record) = if let Some(state_path) = settings::default_path() {
        let record = settings::register_open_window(&state_path, &root_str, open_rel.as_deref())?;
        (record.id.clone(), Some(record))
    } else {
        let n = FALLBACK_WINDOW_N.fetch_add(1, Ordering::SeqCst);
        (format!("secondary-{n}"), None)
    };
    if let Err(err) = build_secondary(&app, &id, &root_str, open_rel.as_deref()) {
        if let Some(state_path) = settings::default_path() {
            settings::unregister_window(&state_path, &id);
        }
        return Err(err);
    }
    let _ = record;
    Ok(id)
}

/// Lists secondary windows that should be restored at startup.
#[tauri::command]
pub fn restore_windows(app: tauri::AppHandle) -> Vec<String> {
    let Some(state_path) = settings::default_path() else {
        return Vec::new();
    };
    let registry_path = settings::windows_path(&state_path);
    let _lock = settings::acquire_file_lock(&registry_path.with_extension("lock"));
    let mut registry = settings::WindowRegistry::load(&registry_path);
    let before = registry.windows.clone();
    let mut opened = Vec::new();
    let mut keep = Vec::new();
    for record in registry.windows.drain(..) {
        let Some(canon) = crate::paths::canonicalize_existing(&record.root) else { continue };
        if !canon.is_dir() {
            continue;
        }
        let mut record = record;
        record.root = canon.to_string_lossy().into_owned();
        let session_file = settings::session_path(&state_path, &record.id, &record.root);
        let session_exists = session_file.is_file() && settings::Settings::load(&session_file).has_session_data();
        let target = if session_exists {
            None
        } else {
            record
                .open_rel
                .as_ref()
                .filter(|rel| canon.join(rel).is_file())
                .cloned()
        };
        match build_secondary(&app, &record.id, &record.root, target.as_deref()) {
            Ok(()) => {
                opened.push(record.id.clone());
                keep.push(record);
            }
            Err(_) => {}
        }
    }
    registry.windows = keep;
    if registry.windows != before && _lock.is_some() {
        let _ = registry.save(&registry_path);
    }
    opened
}

#[tauri::command]
pub fn close_window(app: tauri::AppHandle, label: Option<String>) -> Result<(), String> {
    let label = label.unwrap_or_else(|| "main".into());
    if let Some(window) = app.get_webview_window(&label) {
        window.close().map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Reads the current native window placement in the same `x,y,w,h,scale,maximized,fullscreen`
/// format persisted in session state.
#[tauri::command]
pub fn get_window_placement(window: tauri::Window) -> Option<String> {
    let scale = window.scale_factor().unwrap_or(1.0);
    let size = window.inner_size().ok()?;
    let pos = window.outer_position().unwrap_or(tauri::PhysicalPosition::new(0, 0));
    let max = window.is_maximized().unwrap_or(false);
    let full = window.is_fullscreen().unwrap_or(false);
    Some(format!(
        "{},{},{},{},{},{},{}",
        pos.x,
        pos.y,
        size.width,
        size.height,
        scale,
        if max { 1 } else { 0 },
        if full { 1 } else { 0 }
    ))
}

/// Restores a previously saved native window placement.
#[tauri::command]
pub fn apply_window_placement(window: tauri::Window, placement: String) -> bool {
    let parts: Vec<&str> = placement.split(',').collect();
    if parts.len() < 5 {
        return false;
    }
    let nums: Vec<f64> = parts.iter().take(7).filter_map(|p| p.parse().ok()).collect();
    if nums.len() < 5 || nums[4] <= 0.0 {
        return false;
    }
    let scale = nums[4];
    let (x, y, w, h) = (nums[0], nums[1], nums[2], nums[3]);
    let max = nums.get(5).copied().unwrap_or(0.0) != 0.0;
    let full = nums.get(6).copied().unwrap_or(0.0) != 0.0;
    let _ = window.set_size(tauri::PhysicalSize::new(w, h));
    let _ = window.set_position(tauri::PhysicalPosition::new(x, y));
    if max {
        let _ = window.maximize();
    }
    if full {
        let _ = window.set_fullscreen(true);
    }
    let _ = scale;
    true
}

/// Quitting asks every window first. Nothing closes until all of them have agreed, so cancelling
/// in one window leaves the others open, and the set of open windows is kept for the next launch.
#[derive(Default)]
pub struct QuitState {
    guarded: Mutex<HashSet<String>>,
    waiting: Mutex<Option<HashSet<String>>>,
}

impl QuitState {
    pub fn is_quitting(&self) -> bool {
        self.waiting.lock().unwrap_or_else(|p| p.into_inner()).is_some()
    }

    pub fn window_closed(&self, label: &str) {
        self.guarded.lock().unwrap_or_else(|p| p.into_inner()).remove(label);
    }
}

/// Marks a window as able to answer `tinta-quit`; one that never got this far cannot block quitting.
#[tauri::command]
pub fn guard_quit(window: tauri::Window, state: tauri::State<'_, QuitState>) {
    state.guarded.lock().unwrap_or_else(|p| p.into_inner()).insert(window.label().to_string());
}

pub fn request_quit(app: &tauri::AppHandle) {
    let state = app.state::<QuitState>();
    let guarded = state.guarded.lock().unwrap_or_else(|p| p.into_inner()).clone();
    let waiting: HashSet<String> =
        app.webview_windows().into_keys().filter(|label| guarded.contains(label)).collect();
    if waiting.is_empty() {
        app.exit(0);
        return;
    }
    *state.waiting.lock().unwrap_or_else(|p| p.into_inner()) = Some(waiting);
    if app.emit("tinta-quit", ()).is_err() {
        *state.waiting.lock().unwrap_or_else(|p| p.into_inner()) = None;
    }
}

/// A window's answer: its work is safe (`ready`), or the user cancelled.
#[tauri::command]
pub fn answer_quit(window: tauri::Window, state: tauri::State<'_, QuitState>, ready: bool) {
    let mut waiting = state.waiting.lock().unwrap_or_else(|p| p.into_inner());
    if !ready {
        *waiting = None;
        let _ = window.app_handle().emit("tinta-quit-cancelled", ());
        return;
    }
    let done = waiting.as_mut().is_some_and(|labels| {
        labels.remove(window.label());
        labels.is_empty()
    });
    drop(waiting);
    if done {
        window.app_handle().exit(0);
    }
}
