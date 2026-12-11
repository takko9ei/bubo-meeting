mod commands;

use std::sync::Mutex;

use bubo_core::paths::AppPaths;
use commands::Desktop;
use tauri::Manager;

fn main() {
    tauri::Builder::default()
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
