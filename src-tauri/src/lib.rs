#![forbid(unsafe_code)]
//! Tinta — a lean, keyboard-first text editor built on Tauri.

mod commands;
mod conflict;
mod coverage;
mod editor_logic;
mod editorconfig;
mod explain;
mod format;
mod lsp;
mod offsets;
mod paths;
mod proc;
mod settings;
mod trash;
mod trust;

use tauri::Manager;

use commands::editor::{
    coverage_auto_detect, coverage_load, coverage_modified, file_style, format_document, heuristic_completions,
    heuristic_identifier_at, heuristic_rename_occurrences, heuristic_signature, heuristic_symbols,
    workspace_symbols,
};
use commands::fs::{
    copy_path, create_file, create_folder, delete_path, files_stat, launch_info,
    list_tree, move_path, open_external, pick_file, pick_folder, pick_save_path, read_media, read_text_file,
    rename_path, reveal_in_file_manager, write_text_file,
};
use commands::git::{
    git_discard_all, git_apply_lines, git_head_message, git_resolve_conflict, git_remote_branches, git_tags, git_review, git_default_base, git_checkout_remote, git_rename_branch, git_delete_branch, git_rebase_interactive, git_skip,
    git_abort, git_blame, git_checkout, git_cherry_pick, git_commit,
    git_commit_detail, git_commit_file_diff, git_continue, git_create_branch, git_diff,
    git_diff_range, git_discard, git_file_at_rev, git_file_history, git_history,
    git_merge, git_rebase, git_rebase_todo, git_revert, git_rev_parse,
    git_stage, git_stash, git_stash_drop, git_stash_files, git_stash_list, git_stash_restore, git_status, git_unstage, git_write_rebase_todo,
};
use commands::git_sync::{git_add_remote, git_cancel, git_fetch, git_force_push_preview, git_pull, git_push};
use commands::pulls::{pull_detail, pull_fetch, pull_list, pull_load_draft, pull_merge, pull_place, pull_resolve, pull_save_draft, pull_send_review};
use commands::lsp_cmds::{
    lsp_change, lsp_close, lsp_organize_imports, lsp_restart, lsp_code_actions, lsp_completion, lsp_definition, lsp_document_symbols,
    lsp_completion_resolve, lsp_formatting, lsp_hover, lsp_open, lsp_poll, lsp_prepare_rename, lsp_references, lsp_rename,
    lsp_rename_support, lsp_save, lsp_shutdown, LspState,
};
use commands::search::{
    search_cancel, search_progress, search_expand_replacement, workspace_replace_restore, workspace_replace, workspace_replace_redo, workspace_replace_undo,
    workspace_search, SearchState,
};
use commands::settings_cmds::{
    clear_recents, delete_note, load_drafts, load_notes, load_state, save_drafts, save_note, record_recent_file, record_recent_folder,
    save_state,
};
use commands::window_cmds::{
    answer_quit, apply_window_placement, close_window, guard_quit, QuitState, get_window_placement, open_editor_window,
    restore_windows,
};

/// The editor is one page. Anything that tries to take a window elsewhere is refused.
fn navigation_guard<R: tauri::Runtime>() -> tauri::plugin::TauriPlugin<R> {
    tauri::plugin::Builder::new("navigation-guard").on_navigation(|_, url| is_app_page(url)).build()
}

fn is_app_page(url: &tauri::Url) -> bool {
    let own = match url.scheme() {
        "tauri" => url.host_str() == Some("localhost"),
        "http" | "https" => url.host_str() == Some("tauri.localhost"),
        _ => false,
    };
    own && matches!(url.path(), "" | "/" | "/index.html")
}

/// The standard menu, except that Quit asks every window about unsaved work. The built-in item
/// ends the process straight away.
#[cfg(target_os = "macos")]
fn app_menu<R: tauri::Runtime>(app: &tauri::AppHandle<R>) -> tauri::Result<tauri::menu::Menu<R>> {
    use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
    let menu = Menu::default(app)?;
    if let Some(first) = menu.items()?.first().and_then(|item| item.as_submenu().cloned()) {
        let last = first.items()?.len().saturating_sub(1);
        first.remove_at(last)?;
        // After "About Tinta" and its separator, where macOS apps have it.
        let settings = MenuItem::with_id(app, "settings", "Settings…", true, Some("Cmd+,"))?;
        first.insert_items(&[&settings, &PredefinedMenuItem::separator(app)?], 2)?;
        first.append(&MenuItem::with_id(app, "quit", "Quit Tinta", true, Some("Cmd+Q"))?)?;
    }
    Ok(menu)
}

#[tauri::command]
fn app_version() -> String {
    // Release builds pass the tag they are built from; other builds use the crate version.
    let tag = option_env!("TINTA_VERSION").unwrap_or_default().trim_start_matches('v');
    if tag.is_empty() { env!("CARGO_PKG_VERSION") } else { tag }.to_string()
}

#[tauri::command]
fn platform_name() -> String {
    std::env::consts::OS.to_string()
}

/// The user's own folder, which paths show as `~`.
#[tauri::command]
fn home_dir() -> Option<String> {
    std::env::var("HOME").ok().filter(|home| home.len() > 1).map(|home| home.trim_end_matches('/').to_string())
}

pub fn run() {
    let builder = tauri::Builder::default()
        .plugin(navigation_guard())
        .manage(QuitState::default())
        .manage(LspState::default())
        .manage(SearchState::default())
        .setup(|app| {
            #[cfg(target_os = "macos")]
            {
                if let Some(window) = app.get_webview_window("main") {
                    let _ = window.set_title("Tinta");
                }
            }
            let handle = app.handle().clone();
            let _ = app.state::<LspState>().waker.set(std::sync::Arc::new(move || {
                let _ = tauri::Emitter::emit(&handle, "tinta-lsp", ());
            }));
            Ok(())
        })
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::Destroyed = event {
                let label = window.label();
                let quit = window.state::<QuitState>();
                quit.window_closed(label);
                window.state::<LspState>().stop(label, None);
                if label != "main" && !quit.is_quitting() {
                    if let Some(state_path) = settings::default_path() {
                        settings::unregister_window(&state_path, label);
                    }
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            app_version,
            frontend_log,
            platform_name,
            home_dir,
            launch_info,
            trust::folder_trusted,
            trust::trust_folder,
            list_tree,
            read_text_file,
            read_media,
            files_stat,
            write_text_file,
            create_file,
            create_folder,
            rename_path,
            move_path,
            copy_path,
            delete_path,
            reveal_in_file_manager,
            pick_folder,
            pick_file,
            pick_save_path,
            open_external,
            workspace_search,
            search_cancel,
            search_progress,
            workspace_replace,
            workspace_replace_undo,
            workspace_replace_redo,
            workspace_replace_restore,
            search_expand_replacement,
            git_status,
            git_diff,
            git_diff_range,
            git_stage,
            git_unstage,
            git_stash,
            git_stash_drop,
            git_stash_files,
            git_stash_list,
            git_stash_restore,
            git_discard,
            git_commit,
            git_history,
            git_commit_detail,
            git_commit_file_diff,
            git_file_at_rev,
            git_file_history,
            git_blame,
            git_checkout,
            git_create_branch,
            git_fetch,
            git_pull,
            git_push,
            git_force_push_preview,
            git_add_remote,
            git_cancel,
            pull_detail,
            pull_fetch,
            pull_list,
            pull_load_draft,
            pull_merge,
            pull_place,
            pull_resolve,
            pull_save_draft,
            pull_send_review,
            git_merge,
            git_rebase,
            git_cherry_pick,
            git_revert,
            git_continue,
            git_abort,
            git_rebase_todo,
            git_write_rebase_todo,
            git_rev_parse,
            git_discard_all,
            git_apply_lines,
            git_head_message,
            git_resolve_conflict,
            git_remote_branches,
            git_tags,
            git_review,
            git_default_base,
            git_checkout_remote,
            git_rename_branch,
            git_delete_branch,
            git_rebase_interactive,
            git_skip,
            load_state,
            save_state,
            save_drafts,
            save_note,
            delete_note,
            load_notes,
            load_drafts,
            record_recent_file,
            record_recent_folder,
            clear_recents,
            open_editor_window,
            restore_windows,
            close_window,
            get_window_placement,
            apply_window_placement,
            guard_quit,
            answer_quit,
            heuristic_completions,
            heuristic_symbols,
            heuristic_signature,
            heuristic_identifier_at,
            heuristic_rename_occurrences,
            workspace_symbols,
            file_style,
            format_document,
            coverage_auto_detect,
            coverage_load,
            coverage_modified,
            lsp_open,
            lsp_change,
            lsp_save,
            lsp_close,
            lsp_completion,
            lsp_completion_resolve,
            lsp_hover,
            lsp_definition,
            lsp_references,
            lsp_document_symbols,
            lsp_rename_support,
            lsp_prepare_rename,
            lsp_rename,
            lsp_formatting,
            lsp_code_actions,
            lsp_organize_imports,
            lsp_restart,
            lsp_poll,
            lsp_shutdown,
        ]);
    #[cfg(target_os = "macos")]
    let builder = builder.menu(app_menu).on_menu_event(|app, event| {
        if event.id() == "quit" {
            commands::window_cmds::request_quit(app);
        } else if event.id() == "settings" {
            let _ = tauri::Emitter::emit(app, "tinta-settings", ());
        }
    });
    builder.build(tauri::generate_context!()).expect("error while running Tinta").run(|_, event| {
        if let tauri::RunEvent::Exit = event {
            commands::git_sync::stop_all();
        }
    });
}

/// Diagnostic hook used by the frontend boot guard to report errors to stderr/log files.
#[tauri::command]
fn frontend_log(message: String) {
    eprintln!("[frontend] {message}");
    if let Ok(path) = std::env::var("TINTA_FRONTEND_LOG") {
        use std::io::Write;
        if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
            let _ = writeln!(file, "{message}");
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn windows_only_ever_show_the_app_page() {
        let ok = |url: &str| super::is_app_page(&tauri::Url::parse(url).unwrap());
        assert!(ok("tauri://localhost") && ok("tauri://localhost/index.html#x") && ok("http://tauri.localhost/"));
        for url in ["https://example.com/", "tauri://localhost/docs/a.md", "file:///etc/passwd", "about:blank", "data:text/html,x"] {
            assert!(!ok(url), "{url}");
        }
    }
}
