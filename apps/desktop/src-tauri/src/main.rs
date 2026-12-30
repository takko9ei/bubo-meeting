mod commands;
#[cfg(test)]
mod notes_ipc;

use std::sync::Mutex;

use bubo_core::paths::AppPaths;
use commands::Desktop;
use tauri::Manager;

// macOS's predefined Quit sends terminate: directly, bypassing CloseRequested.
// Keep the default menus, but route Quit / Cmd-Q through our single window,
// just like its close button. The last window's destruction still drives Exit.
#[cfg(target_os = "macos")]
fn mac_menu(app: &tauri::AppHandle) -> tauri::Result<tauri::menu::Menu<tauri::Wry>> {
    use tauri::menu::{Menu, MenuItem, MenuItemKind};
    let menu = Menu::default(app)?;
    // In the pinned Tauri menu, Quit ends the first (application) submenu.
    if let Some(MenuItemKind::Submenu(application)) = menu.items()?.into_iter().next()
        && let Some(MenuItemKind::Predefined(quit)) = application.items()?.pop()
    {
        let guarded = MenuItem::with_id(
            app,
            "quit-after-save",
            quit.text()?,
            true,
            Some("CmdOrCtrl+Q"),
        )?;
        application.remove(&quit)?;
        application.append(&guarded)?;
    }
    Ok(menu)
}

fn main() {
    let builder = tauri::Builder::default();
    #[cfg(target_os = "macos")]
    let builder = builder.menu(mac_menu).on_menu_event(|app, event| {
        if event.id() == "quit-after-save"
            && let Some(window) = app.get_webview_window("main")
        {
            // A failed save needs a visible retry target even when minimized.
            let _ = app.show();
            let _ = window.unminimize();
            let _ = window.set_focus();
            let _ = window.close();
        }
    });
    builder
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            let (paths, store) = AppPaths::open(&app.path().app_local_data_dir()?)?;
            app.manage(Desktop {
                paths,
                store: Mutex::new(store),
                activity: Mutex::default(),
            });
            commands::probe_codex_at_startup(app.handle().clone());
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::bootstrap,
            commands::accept_privacy,
            commands::list_meetings,
            commands::open_meeting,
            commands::create_meeting,
            commands::rename_meeting,
            commands::meeting_audio_duration,
            commands::delete_meeting,
            commands::list_inputs,
            commands::start_recording,
            commands::test_microphone,
            commands::open_microphone_settings,
            commands::control_recording,
            commands::mark_speaker,
            commands::import_audio,
            commands::start_pipeline,
            commands::retry_diarization,
            commands::cancel_pipeline,
            commands::add_participant,
            commands::rename_participant,
            commands::rename_speaker,
            commands::correct_segment,
            commands::undo_segment_correction,
            commands::map_speaker,
            commands::merge_speakers,
            commands::save_notes,
            commands::set_summary_enabled,
            commands::set_asr_model,
            commands::set_preferences,
            commands::codex_status,
            commands::reprobe_codex,
            commands::generate_summary,
            commands::ask_meeting_question,
            commands::cancel_summary,
            commands::export_meeting,
        ])
        .build(tauri::generate_context!())
        .expect("无法启动 Bubo Meeting")
        .run(|app, event| {
            if matches!(event, tauri::RunEvent::Exit) {
                app.state::<Desktop>().shutdown();
            }
        });
}
