pub mod companion;
pub mod chat;
pub mod signaling;
mod commands;
mod preview_surface;
pub mod engine;
#[doc(hidden)]
pub use engine::game_capture;
pub use flat_core::{
    GameCaptureCapability, GameCaptureMode, GameCaptureReason, GameCaptureStartRequest,
    GameCaptureState, GameCaptureStatus,
};
pub use engine::RendererStatus;
pub mod obs_ws;
pub mod oauth;
pub mod os_hooks;
#[doc(hidden)]
pub mod multistream;
pub use multistream::{StreamTargetRequest, StreamTargetStatus};
mod output;
#[doc(hidden)]
pub mod diagnostics;
#[doc(hidden)]
pub use output::OutputTickFault;
#[doc(hidden)]
pub use output::RecordingProbe;
pub mod updater;
#[doc(hidden)]
pub mod whip;
pub mod whisper;
pub mod whisper_models;
pub mod subtitle_export;

pub use output::{
    DigestExportFailure, DigestExportResult, OutputStatus, PreflightCheckItem, PreflightReport,
    PreflightSeverity, SystemCapabilities,
};

use std::sync::Arc;

pub fn run() {
    #![forbid(unsafe_code)]
    // Start the shared font index before the first preview asks for a text layer.
    std::thread::spawn(flat_render::list_system_font_families);
    let studio = Arc::new(engine::StudioEngine::new());
    studio.select_renderer_backend(flat_render::BackendPreference::from_env());
    let signaling = Arc::new(signaling::SignalingManager::default());
    let obs = Arc::new(obs_ws::ObsWsManager::default());
    let companion = Arc::new(companion::CompanionManager::new());
    let oauth = Arc::new(oauth::OAuthManager::new());
    #[cfg(windows)]
    wry::enable_windows_composition_preview("main");
    tauri::Builder::default()
        .manage(oauth.clone())
        .manage((studio.clone(), oauth.clone()))
        .setup(|app| {
            use tauri::Manager;
            let engine = app.state::<Arc<engine::StudioEngine>>().inner().clone();
            engine.set_audio_plugin_cache_dir(app.path().app_cache_dir().ok());
            if let Ok(dir) = app.path().app_local_data_dir().or_else(|_| app.path().app_data_dir()) {
                engine.set_whisper_models_dir(dir.join("models"));
            }
            if let Ok(dir) = app.path().download_dir().or_else(|_| app.path().app_local_data_dir()) {
                engine.set_subtitle_export_dir(dir);
            }
            let preview = Arc::new(preview_surface::PreviewSurfaceManager::new(engine.clone()));
            app.manage((engine.clone(), preview.clone()));
            app.manage(preview.clone());
            if let Some(window) = app.get_webview_window("main") {
                let handle = window.clone();
                window.on_window_event(move |event| match event {
                    tauri::WindowEvent::Resized(size) => preview.resize(
                        size.width == 0 || size.height == 0 || handle.is_minimized().unwrap_or(false)
                    ),
                    tauri::WindowEvent::CloseRequested { .. } => preview.stop(),
                    tauri::WindowEvent::Destroyed => {
                        engine.set_whip_media_factory(None);
                        engine.whip_bridge.destroy();
                        preview.stop();
                    }
                    _ => {}
                });
            }
            if let Ok(dir) = app.path().app_config_dir() {
                let _ = app.state::<Arc<oauth::OAuthManager>>().set_store_dir(dir);
            }
            Ok(())
        })
        .manage(studio.clone())
        .manage(signaling.clone())
        .manage(obs.clone())
        .manage((studio.clone(), companion.clone()))
        .manage((studio.clone(), obs.clone()))
        .invoke_handler(tauri::generate_handler![
            commands::get_game_capture_capability,
            commands::get_game_capture_status,
            commands::get_game_capture_details_v2,
            commands::start_game_capture,
            commands::stop_game_capture,
            commands::set_preview_surface_layout,
            commands::get_preview_surface_stats,
            commands::select_renderer_backend,
            commands::check_for_updates,
            commands::prepare_update_install,
            commands::open_update_page,
            commands::start_os_monitor,
            commands::stop_os_monitor,
            commands::get_os_monitor_status,
            commands::simulate_os_event,
            commands::start_companion_deck,
            commands::stop_companion_deck,
            commands::get_companion_deck_status,
            commands::rotate_companion_deck_token,
            commands::get_companion_deck_access,
            commands::start_obs_websocket,
            commands::stop_obs_websocket,
            commands::get_obs_websocket_status,
            commands::play_sound_pad,
            commands::upsert_sound_pad,
            commands::remove_sound_pad,
            commands::upsert_studio_macro,
            commands::remove_studio_macro,
            commands::run_studio_macro,
            commands::get_project,
            commands::get_studio_mode,
            commands::set_studio_mode,
            commands::transition_to_program,
            commands::apply_preset,
            commands::export_project_json,
            commands::import_project_json,
            commands::import_obs_collection,
            commands::select_slide,
            commands::rename_slide,
            commands::replace_slides,
            commands::add_slide,
            commands::delete_slide,
            commands::update_transition,
            commands::add_layer,
            commands::update_layer,
            commands::delete_layer,
            commands::snap_layer_rect,
            commands::start_signaling,
            commands::stop_signaling,
            commands::get_signaling_status,
            commands::create_signal_room,
            commands::set_signal_room_ice,
            commands::close_signal_room,
            commands::publish_signal_offer,
            commands::poll_signal_answer,
            commands::push_guest_audio_pcm,
            commands::set_guest_audio_mix,
            commands::stop_guest_audio,
            commands::set_guest_frame,
            commands::render_preview_frame,
            commands::render_preview_raw,
            commands::list_video_targets,
            commands::list_system_fonts,
            commands::list_audio_targets,
            commands::get_audio_state,
            commands::set_loudness_target,
            commands::update_audio_source,
            commands::add_audio_source,
            commands::remove_audio_source,
            commands::poll_audio_meters,
            commands::list_whisper_models,
            commands::download_whisper_model,
            commands::delete_whisper_model,
            commands::set_subtitle_style,
            commands::export_subtitles,
            commands::start_whisper_subtitles,
            commands::stop_whisper_subtitles,
            commands::get_whisper_status,
            commands::get_oauth_status,
            commands::set_oauth_client,
            commands::begin_oauth_login,
            commands::cancel_oauth_login,
            commands::logout_oauth,
            commands::fetch_oauth_stream_key,
            commands::connect_chat_with_oauth,
            commands::connect_chat,
            commands::disconnect_chat,
            commands::get_chat_status,
            commands::add_comment,
            commands::simulate_comment,
            commands::pin_comment,
            commands::add_topic,
            commands::toggle_topic,
            commands::set_active_topic,
            commands::add_highlight_marker,
            commands::export_highlight_clip,
            commands::export_highlight_digest,
            commands::get_browser_source_status,
            commands::get_browser_audio_status,
            commands::set_browser_audio_muted,
            commands::refresh_browser_source,
            commands::begin_browser_source_registration,
            commands::approve_browser_localhost,
            commands::register_browser_local_html,
            commands::push_subtitle,
            commands::clear_subtitle,
            commands::toggle_subtitle_overlay,
            commands::update_dual_canvas,
            commands::update_output_config,
            commands::get_texture_share_capability,
            commands::start_texture_share,
            commands::stop_texture_share,
            commands::get_virtual_camera_capability,
            commands::start_virtual_camera,
            commands::stop_virtual_camera,
            commands::push_keystroke,
            commands::start_recording,
            commands::pause_recording,
            commands::resume_recording,
            commands::start_replay_buffer,
            commands::stop_replay_buffer,
            commands::stop_recording,
            commands::start_multi_stream,
            commands::stop_stream_target,
            commands::set_stream_targets,
            commands::start_streaming,
            commands::start_whip_streaming,
            whip::media_bridge::whip_media_ready,
            whip::media_bridge::whip_media_report,
            whip::media_bridge::whip_media_pull,
            commands::stop_streaming,
            commands::get_output_stats,
            commands::retry_stream_reconnect,
            commands::export_diagnostic_bundle,
            commands::get_system_capabilities,
            commands::get_discovered_audio_plugins,
            commands::scan_audio_plugins,
            commands::get_audio_plugin_params,
            commands::set_audio_plugin_param,
            commands::open_audio_plugin_editor,
            commands::close_audio_plugin_editor,
            commands::get_audio_plugin_editor_state,
            commands::get_audio_plugin_status,
            commands::restart_audio_plugin_host,
            commands::diagnose_and_optimize_output,
            commands::run_preflight_check,
        ])
        .build(tauri::generate_context!())
        .expect("failed to build the Flat Stream desktop app")
        .run(move |app, event| {
            if let tauri::RunEvent::Exit = event {
                use tauri::Manager;
                app.state::<Arc<preview_surface::PreviewSurfaceManager>>().stop();
                oauth.shutdown();
                signaling.stop();
                obs.stop();
                companion.stop();
                let _ = studio.stop_game_capture();
                studio.stop_whisper_subtitles();
                studio.disconnect_chat();
                let _ = studio.stop_texture_share();
                let _ = studio.stop_virtual_camera();
                let _ = studio.stop_replay_buffer();
                for result in [studio.stop_recording(), studio.stop_streaming()] {
                    if let Err(error) = result {
                        eprintln!("Failed to finalize studio output: {error}");
                    }
                }
                studio.shutdown_browser();
                studio.shutdown_plugins();
            }
        });
}
