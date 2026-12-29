#![forbid(unsafe_code)]
#![allow(dead_code)]
//! Tinta — a lean, keyboard-first text editor built on Tauri.

mod commands;
mod coverage;
mod editor_logic;
mod format;
mod image_view;
mod lsp;
mod paths;
mod settings;
mod trash;

use commands::editor::{
    coverage_auto_detect, coverage_load, format_document, heuristic_completions, heuristic_context,
    heuristic_identifier_at, heuristic_rename_occurrences, heuristic_signature, heuristic_symbols,
    markdown_anchors, workspace_symbols,
};
use commands::fs::{
    absolute_path, copy_path, create_file, create_folder, delete_path, file_stat, launch_info,
    list_tree, move_path, open_external, pick_file, pick_folder, read_media, read_text_file,
    rename_path, reveal_in_file_manager, write_text_file,
};
use commands::git::{
    git_abort, git_blame, git_branches, git_checkout, git_cherry_pick, git_commit,
    git_commit_detail, git_commit_file_diff, git_continue, git_create_branch, git_diff,
    git_diff_all, git_diff_range, git_discard, git_fetch, git_file_at_rev, git_file_history, git_history,
    git_merge, git_pull, git_push, git_rebase, git_rebase_todo, git_revert, git_rev_parse,
    git_stage, git_status, git_unstage, git_write_rebase_todo,
};
use commands::lsp_cmds::{
    lsp_change, lsp_close, lsp_code_actions, lsp_completion, lsp_definition, lsp_document_symbols,
    lsp_formatting, lsp_hover, lsp_open, lsp_poll, lsp_prepare_rename, lsp_references, lsp_rename,
    lsp_rename_support, lsp_save, lsp_shutdown, lsp_workspace_symbols, LspState,
};
use commands::search::{
    list_files, search_cancel, workspace_replace, workspace_replace_redo, workspace_replace_undo,
    workspace_search, SearchState,
};
use commands::settings_cmds::{
    clear_recents, load_state, record_recent_file, record_recent_folder, save_global_prefs,
    save_state,
};
use commands::window_cmds::{
    apply_window_placement, close_window, focus_window, get_window_placement, open_editor_window,
    restore_windows, unregister_editor_window,
};

#[tauri::command]
fn app_version() -> String {
    env!("CARGO_PKG_VERSION").to_string()
}

#[tauri::command]
fn platform_name() -> String {
    std::env::consts::OS.to_string()
}

pub fn run() {
    tauri::Builder::default()
        .manage(LspState::default())
        .manage(SearchState::default())
        .setup(|app| {
            #[cfg(target_os = "macos")]
            {
                use tauri::Manager;
                if let Some(window) = app.get_webview_window("main") {
                    let _ = window.set_title("Tinta");
                }
            }
            let _ = app;
            Ok(())
        })
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::Destroyed = event {
                let label = window.label();
                if label != "main" {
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
            launch_info,
            list_tree,
            list_files,
            read_text_file,
            read_media,
            file_stat,
            write_text_file,
            create_file,
            create_folder,
            rename_path,
            move_path,
            copy_path,
            delete_path,
            absolute_path,
            reveal_in_file_manager,
            pick_folder,
            pick_file,
            open_external,
            workspace_search,
            search_cancel,
            workspace_replace,
            workspace_replace_undo,
            workspace_replace_redo,
            git_status,
            git_diff,
            git_diff_all,
            git_diff_range,
            git_stage,
            git_unstage,
            git_discard,
            git_commit,
            git_history,
            git_commit_detail,
            git_commit_file_diff,
            git_file_at_rev,
            git_file_history,
            git_blame,
            git_branches,
            git_checkout,
            git_create_branch,
            git_fetch,
            git_pull,
            git_push,
            git_merge,
            git_rebase,
            git_cherry_pick,
            git_revert,
            git_continue,
            git_abort,
            git_rebase_todo,
            git_write_rebase_todo,
            git_rev_parse,
            load_state,
            save_state,
            save_global_prefs,
            record_recent_file,
            record_recent_folder,
            clear_recents,
            open_editor_window,
            unregister_editor_window,
            restore_windows,
            close_window,
            focus_window,
            get_window_placement,
            apply_window_placement,
            heuristic_context,
            heuristic_completions,
            heuristic_symbols,
            heuristic_signature,
            heuristic_identifier_at,
            heuristic_rename_occurrences,
            markdown_anchors,
            workspace_symbols,
            format_document,
            coverage_auto_detect,
            coverage_load,
            lsp_open,
            lsp_change,
            lsp_save,
            lsp_close,
            lsp_completion,
            lsp_hover,
            lsp_definition,
            lsp_references,
            lsp_document_symbols,
            lsp_workspace_symbols,
            lsp_rename_support,
            lsp_prepare_rename,
            lsp_rename,
            lsp_formatting,
            lsp_code_actions,
            lsp_poll,
            lsp_shutdown,
        ])
        .run(tauri::generate_context!())
        .expect("error while running Tinta");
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
