mod commands;
pub mod engine;
mod output;

pub use output::{OutputStatus, SystemCapabilities};

use std::sync::Arc;

pub fn run() {
    let studio = Arc::new(engine::StudioEngine::new());
    tauri::Builder::default()
        .manage(studio.clone())
        .invoke_handler(tauri::generate_handler![
            commands::get_project,
            commands::apply_preset,
            commands::export_project_json,
            commands::import_project_json,
            commands::select_slide,
            commands::add_slide,
            commands::delete_slide,
            commands::update_transition,
            commands::add_layer,
            commands::update_layer,
            commands::delete_layer,
            commands::snap_layer_rect,
            commands::render_preview_frame,
            commands::get_audio_state,
            commands::update_audio_source,
            commands::add_audio_source,
            commands::remove_audio_source,
            commands::poll_audio_meters,
            commands::add_comment,
            commands::simulate_comment,
            commands::pin_comment,
            commands::add_topic,
            commands::toggle_topic,
            commands::set_active_topic,
            commands::add_highlight_marker,
            commands::export_highlight_clip,
            commands::push_subtitle,
            commands::clear_subtitle,
            commands::toggle_subtitle_overlay,
            commands::update_dual_canvas,
            commands::update_output_config,
            commands::start_recording,
            commands::stop_recording,
            commands::start_streaming,
            commands::stop_streaming,
            commands::get_output_stats,
            commands::get_system_capabilities,
        ])
        .build(tauri::generate_context!())
        .expect("failed to build the Flat Stream desktop app")
        .run(move |_, event| {
            if let tauri::RunEvent::Exit = event {
                for result in [studio.stop_recording(), studio.stop_streaming()] {
                    if let Err(error) = result {
                        eprintln!("Failed to finalize studio output: {error}");
                    }
                }
            }
        });
}
