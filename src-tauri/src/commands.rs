#![forbid(unsafe_code)]
use crate::{
    companion::{CompanionAccess, CompanionConfig, CompanionManager, CompanionStatus},
    chat::{ChatConnectConfig, ChatStatus},
    engine::{err, AudioMeters, PreviewFrame, StudioEngine, StudioModeState, StudioResult},
    engine::{GuestAudioStatus, GuestMixSettings},
    obs_ws::{ObsWsConfig, ObsWsManager, ObsWsStatus},
    os_hooks::{OsMonitorStatus, OsSnapshot},
    output::{
        DigestExportResult, OptimizeGoal, OutputOptimization, OutputStatus, PreflightReport,
        SystemCapabilities,
    },
    preview_surface::{PreviewSurfaceLayout, PreviewSurfaceManager, PreviewSurfaceStats},
    signaling::{SignalRoom, SignalingConfig, SignalingManager, SignalingStatus},
    updater::{UpdateCheckResult, UpdateInstallPlan},
    whisper::{WhisperConfig, WhisperStatus},
    RendererStatus, StreamTargetRequest, StreamTargetStatus,
};
use flat_audio::{AudioPluginControlError, AudioPluginEditorState,
    AudioPluginParamDescriptor, AudioPluginParamSnapshot};
use flat_audio::AudioCaptureTarget;
use flat_capture::VideoCaptureTarget;
use flat_core::{
    AudioSourceConfig, CommentItem, DualCanvasConfig, Easing, HighlightMarker, Layer,
    MagicMoveTransition, ObsImportResult, OutputConfig, PresetKind, Project, Rect, Slide,
    SnapResult, StreamTarget, SubtitleEntry, TopicItem, TransitionKind,
};
use flat_output::{ExportInfo, OutputStats};
use flat_render::BackendPreference;
use std::{path::PathBuf, sync::Arc};
use tauri::{async_runtime::spawn_blocking, State};

type PreviewStudio<'a> = State<'a, (Arc<StudioEngine>, Arc<PreviewSurfaceManager>)>;

#[tauri::command]
pub fn set_preview_surface_layout(
    studio: PreviewStudio<'_>,
    layout: PreviewSurfaceLayout,
) -> StudioResult<PreviewSurfaceStats> {
    studio.1.set_layout(layout)
}

#[tauri::command]
pub fn get_preview_surface_stats(studio: PreviewStudio<'_>) -> PreviewSurfaceStats {
    studio.1.stats()
}

type Studio<'a> = State<'a, Arc<StudioEngine>>;

async fn blocking<T: Send + 'static>(
    studio: Studio<'_>,
    call: impl FnOnce(&StudioEngine) -> StudioResult<T> + Send + 'static,
) -> StudioResult<T> {
    let engine = Arc::clone(studio.inner());
    spawn_blocking(move || call(&engine)).await.map_err(err)?
}

fn renderer_preference(value: &str) -> StudioResult<BackendPreference> {
    match value.to_ascii_lowercase().as_str() {
        "auto" => Ok(BackendPreference::Auto),
        "gpu" => Ok(BackendPreference::PreferWgpu),
        "software" => Ok(BackendPreference::ForceSoftware),
        _ => Err("レンダラーには auto、gpu、software のいずれかを指定してください。".into()),
    }
}

#[tauri::command]
pub async fn select_renderer_backend(
    studio: PreviewStudio<'_>,
    preference: String,
) -> StudioResult<RendererStatus> {
    let preference = renderer_preference(&preference)?;
    let (engine, manager) = studio.inner().clone();
    spawn_blocking(move || {
        let status = engine.try_select_renderer_backend(preference)?;
        manager.select(engine, status.backend == "wgpu");
        Ok(status)
    }).await.map_err(err)?
}

#[tauri::command]
pub async fn check_for_updates(studio: Studio<'_>) -> StudioResult<UpdateCheckResult> {
    blocking(studio, StudioEngine::check_for_updates).await
}

#[tauri::command]
pub async fn prepare_update_install(
    studio: Studio<'_>,
    version: String,
) -> StudioResult<UpdateInstallPlan> {
    blocking(studio, move |engine| {
        engine.prepare_update_install(&version)
    })
    .await
}

#[tauri::command]
pub async fn open_update_page(studio: Studio<'_>) -> StudioResult<()> {
    blocking(studio, StudioEngine::open_update_page).await
}

#[tauri::command]
pub async fn set_guest_frame(
    studio: Studio<'_>,
    room_id: String,
    jpeg: Option<String>,
) -> StudioResult<()> {
    blocking(studio, move |engine| engine.set_guest_frame(room_id, jpeg)).await
}

#[tauri::command]
pub fn get_project(studio: Studio<'_>) -> Project {
    studio.get_project()
}

#[tauri::command]
pub fn get_studio_mode(studio: Studio<'_>) -> StudioModeState {
    studio.get_studio_mode()
}

#[tauri::command]
pub fn set_studio_mode(studio: Studio<'_>, enabled: bool) -> StudioModeState {
    studio.set_studio_mode(enabled)
}

#[tauri::command]
pub fn transition_to_program(
    studio: Studio<'_>,
    duration_ms: Option<u32>,
    easing: Option<Easing>,
    kind: Option<TransitionKind>,
    swap: Option<bool>,
) -> StudioModeState {
    studio.transition_to_program_with_options(duration_ms, easing, kind, swap.unwrap_or_default())
}

#[tauri::command]
pub fn apply_preset(studio: Studio<'_>, preset: PresetKind) -> StudioResult<Project> {
    studio.apply_preset(preset)
}

#[tauri::command]
pub fn export_project_json(studio: Studio<'_>) -> StudioResult<String> {
    studio.export_project_json()
}

#[tauri::command]
pub fn import_obs_collection(studio: Studio<'_>, json: String) -> StudioResult<ObsImportResult> {
    studio.import_obs_collection(&json)
}

#[tauri::command]
pub fn import_project_json(studio: Studio<'_>, json: String) -> StudioResult<Project> {
    studio.import_project_json(&json)
}

#[tauri::command]
pub fn select_slide(studio: Studio<'_>, slide_id: String) -> StudioResult<Slide> {
    studio.select_slide(&slide_id)
}

#[tauri::command]
pub fn rename_slide(studio: Studio<'_>, slide_id: String, name: String) -> StudioResult<()> {
    studio.rename_slide(&slide_id, name)
}

#[tauri::command]
pub fn replace_slides(
    studio: Studio<'_>,
    slides: Vec<Slide>,
    slide_id: String,
) -> StudioResult<()> {
    studio.replace_slides(slides, &slide_id)
}

#[tauri::command]
pub fn add_slide(studio: Studio<'_>, slide: Slide) -> StudioResult<Slide> {
    studio.add_slide(slide)
}

#[tauri::command]
pub fn delete_slide(studio: Studio<'_>, slide_id: String) -> StudioResult<()> {
    studio.delete_slide(&slide_id)
}

#[tauri::command]
pub fn update_transition(
    studio: Studio<'_>,
    slide_id: String,
    transition: MagicMoveTransition,
) -> StudioResult<Slide> {
    studio.update_transition(&slide_id, transition)
}

#[tauri::command]
pub fn add_layer(studio: Studio<'_>, slide_id: String, layer: Layer) -> StudioResult<Layer> {
    studio.add_layer(&slide_id, layer)
}

#[tauri::command]
pub fn update_layer(studio: Studio<'_>, slide_id: String, layer: Layer) -> StudioResult<Layer> {
    studio.update_layer_and_get(&slide_id, layer)
}

#[tauri::command]
pub fn delete_layer(studio: Studio<'_>, slide_id: String, layer_id: String) -> StudioResult<()> {
    studio.delete_layer(&slide_id, &layer_id)
}

#[tauri::command]
pub fn snap_layer_rect(
    studio: Studio<'_>,
    rect: Rect,
    vertical: bool,
    threshold: f32,
) -> SnapResult {
    studio.snap_layer_rect(rect, vertical, threshold)
}

#[tauri::command]
pub async fn render_preview_frame(
    studio: Studio<'_>,
    vertical: bool,
    program: Option<bool>,
) -> StudioResult<PreviewFrame> {
    blocking(studio, move |engine| {
        engine.render_monitor(vertical, program.unwrap_or(false))
    })
    .await
}

#[tauri::command]
pub async fn render_preview_raw(
    studio: Studio<'_>,
    vertical: bool,
    program: Option<bool>,
) -> StudioResult<tauri::ipc::Response> {
    let bytes = blocking(studio, move |engine| {
        engine.render_monitor_raw(vertical, program.unwrap_or(false))
    })
    .await?;
    Ok(tauri::ipc::Response::new(bytes))
}

#[tauri::command]
pub async fn list_system_fonts() -> StudioResult<Vec<String>> {
    spawn_blocking(flat_render::list_system_font_families).await.map_err(err)
}

#[tauri::command]
pub async fn list_video_targets(studio: Studio<'_>) -> StudioResult<Vec<VideoCaptureTarget>> {
    blocking(studio, |engine| Ok(engine.list_video_targets())).await
}

#[tauri::command]
pub async fn list_audio_targets(studio: Studio<'_>) -> StudioResult<Vec<AudioCaptureTarget>> {
    blocking(studio, |engine| Ok(engine.list_audio_targets())).await
}

#[tauri::command]
pub fn get_audio_state(studio: Studio<'_>) -> Vec<AudioSourceConfig> {
    studio.get_audio_state()
}

#[tauri::command]
pub fn set_loudness_target(studio: Studio<'_>, target: Option<f32>) {
    studio.set_loudness_target(target);
}

#[tauri::command]
pub async fn get_discovered_audio_plugins(
    studio: Studio<'_>,
) -> StudioResult<flat_audio::AudioPluginCatalog> {
    blocking(studio, StudioEngine::get_discovered_audio_plugins)
        .await
        .map_err(|_| "Audio plugin discovery failed".into())
}

#[tauri::command]
pub async fn scan_audio_plugins(
    studio: Studio<'_>,
) -> StudioResult<flat_audio::AudioPluginCatalog> {
    blocking(studio, StudioEngine::scan_audio_plugins)
        .await
        .map_err(|error| match error.as_str() {
            "Audio plugin scan already in progress" => error,
            _ => "Audio plugin discovery failed".into(),
        })
}

async fn plugin_control<T: Send + 'static>(
    studio: Studio<'_>,
    call: impl FnOnce(&StudioEngine) -> StudioResult<T> + Send + 'static,
) -> StudioResult<T> {
    let engine = Arc::clone(studio.inner());
    spawn_blocking(move || call(&engine)).await.map_err(|_| err(AudioPluginControlError::Failed))?
}

#[tauri::command]
pub async fn get_audio_plugin_params(studio: Studio<'_>, source_id: String, slot_id: String)
    -> StudioResult<Vec<AudioPluginParamDescriptor>> {
    plugin_control(studio, move |engine| engine.get_audio_plugin_params(&source_id, &slot_id)).await
}

#[tauri::command]
pub async fn set_audio_plugin_param(
    studio: Studio<'_>, source_id: String, slot_id: String, param_id: String, value: serde_json::Value,
) -> StudioResult<AudioPluginParamSnapshot> {
    let value = value.as_f64().filter(|v| v.is_finite()).ok_or_else(|| err(AudioPluginControlError::InvalidParam))?;
    plugin_control(studio, move |engine| engine.set_audio_plugin_param(&source_id, &slot_id, &param_id, value)).await
}

#[tauri::command]
pub async fn open_audio_plugin_editor(
    studio: Studio<'_>, source_id: String, slot_id: String, mode: serde_json::Value,
) -> StudioResult<AudioPluginEditorState> {
    let mode = serde_json::from_value(mode).map_err(|_| err(AudioPluginControlError::InvalidMode))?;
    plugin_control(studio, move |engine| engine.open_audio_plugin_editor(&source_id, &slot_id, mode)).await
}

#[tauri::command]
pub async fn close_audio_plugin_editor(studio: Studio<'_>, source_id: String, slot_id: String)
    -> StudioResult<AudioPluginEditorState> {
    plugin_control(studio, move |engine| engine.close_audio_plugin_editor(&source_id, &slot_id)).await
}

#[tauri::command]
pub async fn get_audio_plugin_editor_state(studio: Studio<'_>, source_id: String, slot_id: String)
    -> StudioResult<AudioPluginEditorState> {
    plugin_control(studio, move |engine| engine.get_audio_plugin_editor_state(&source_id, &slot_id)).await
}

#[tauri::command]
pub fn get_audio_plugin_status(studio: Studio<'_>) -> flat_audio::AudioPluginHostStatus {
    studio.get_audio_plugin_status()
}

#[tauri::command]
pub fn restart_audio_plugin_host(
    studio: Studio<'_>, source_id: String, slot_id: String,
) -> StudioResult<flat_audio::AudioPluginHostStatus> {
    studio.restart_audio_plugin_host(&source_id, &slot_id)
}

#[tauri::command]
pub fn update_audio_source(
    studio: Studio<'_>,
    source: AudioSourceConfig,
) -> StudioResult<AudioSourceConfig> {
    studio.update_audio_source(source)
}

#[tauri::command]
pub fn add_audio_source(
    studio: Studio<'_>,
    source: AudioSourceConfig,
) -> StudioResult<AudioSourceConfig> {
    studio.add_audio_source(source)
}

#[tauri::command]
pub fn remove_audio_source(studio: Studio<'_>, source_id: String) -> StudioResult<()> {
    studio.remove_audio_source(&source_id)
}

#[tauri::command]
pub fn poll_audio_meters(studio: Studio<'_>) -> StudioResult<AudioMeters> {
    studio.poll_audio_meters()
}

#[tauri::command]
pub async fn start_whisper_subtitles(
    studio: Studio<'_>,
    config: WhisperConfig,
) -> StudioResult<WhisperStatus> {
    blocking(studio, move |engine| engine.start_whisper_subtitles(config)).await
}

#[tauri::command]
pub async fn stop_whisper_subtitles(studio: Studio<'_>) -> StudioResult<WhisperStatus> {
    blocking(studio, |engine| Ok(engine.stop_whisper_subtitles())).await
}

#[tauri::command]
pub async fn get_whisper_status(studio: Studio<'_>) -> StudioResult<WhisperStatus> {
    blocking(studio, |engine| Ok(engine.get_whisper_status())).await
}

#[tauri::command]
pub async fn connect_chat(
    studio: Studio<'_>,
    config: ChatConnectConfig,
) -> StudioResult<ChatStatus> {
    blocking(studio, move |engine| engine.connect_chat(config)).await
}

#[tauri::command]
pub async fn disconnect_chat(studio: Studio<'_>) -> StudioResult<ChatStatus> {
    blocking(studio, |engine| Ok(engine.disconnect_chat())).await
}

#[tauri::command]
pub fn get_chat_status(studio: Studio<'_>) -> ChatStatus {
    studio.get_chat_status()
}

#[tauri::command]
pub fn add_comment(studio: Studio<'_>, comment: CommentItem) -> StudioResult<CommentItem> {
    studio.add_comment(comment)
}

#[tauri::command]
pub fn simulate_comment(studio: Studio<'_>) -> CommentItem {
    studio.simulate_comment()
}

#[tauri::command]
pub fn pin_comment(
    studio: Studio<'_>,
    comment_id: String,
    pinned: bool,
) -> StudioResult<CommentItem> {
    studio.pin_comment(&comment_id, pinned)
}

#[tauri::command]
pub fn add_topic(studio: Studio<'_>, topic: TopicItem) -> StudioResult<TopicItem> {
    studio.add_topic(topic)
}

#[tauri::command]
pub fn toggle_topic(studio: Studio<'_>, topic_id: String) -> StudioResult<Option<String>> {
    studio.toggle_topic(&topic_id)
}

#[tauri::command]
pub fn set_active_topic(
    studio: Studio<'_>,
    topic_id: Option<String>,
) -> StudioResult<Option<String>> {
    studio.set_active_topic(topic_id.as_deref())
}

#[tauri::command]
pub fn add_highlight_marker(
    studio: Studio<'_>,
    marker: HighlightMarker,
) -> StudioResult<HighlightMarker> {
    studio.add_highlight_marker(marker)
}

#[tauri::command]
pub async fn export_highlight_digest(
    studio: Studio<'_>,
    output_dir: Option<PathBuf>,
    vertical: bool,
    marker_ids: Vec<String>,
    include_subtitles: Option<bool>,
) -> StudioResult<DigestExportResult> {
    blocking(studio, move |engine| {
        engine.export_highlight_digest(
            &output_dir.unwrap_or_default(),
            vertical,
            &marker_ids,
            include_subtitles.unwrap_or(false),
        )
    })
    .await
}

#[tauri::command]
pub async fn export_highlight_clip(
    studio: Studio<'_>,
    path: PathBuf,
    vertical: bool,
    marker_id: Option<String>,
    include_subtitles: Option<bool>,
    duration_secs: Option<u32>,
) -> StudioResult<ExportInfo> {
    blocking(studio, move |engine| {
        engine.export_highlight_clip_with_duration(
            path,
            vertical,
            marker_id.as_deref(),
            include_subtitles.unwrap_or(false),
            duration_secs,
        )
    })
    .await
}

#[tauri::command]
pub fn push_subtitle(studio: Studio<'_>, subtitle: SubtitleEntry) -> SubtitleEntry {
    studio.push_subtitle(subtitle)
}

#[tauri::command]
pub fn clear_subtitle(studio: Studio<'_>) {
    studio.clear_subtitle()
}

#[tauri::command]
pub fn toggle_subtitle_overlay(studio: Studio<'_>, enabled: Option<bool>) -> bool {
    studio.toggle_subtitle_overlay(enabled)
}

#[tauri::command]
pub fn update_dual_canvas(studio: Studio<'_>, config: DualCanvasConfig) -> DualCanvasConfig {
    studio.update_dual_canvas(config)
}

#[tauri::command]
pub fn update_output_config(
    studio: Studio<'_>,
    config: OutputConfig,
) -> StudioResult<OutputConfig> {
    studio.update_output_config(config)
}

#[tauri::command]
pub async fn start_recording(
    studio: Studio<'_>,
    path: Option<PathBuf>,
) -> StudioResult<OutputStats> {
    blocking(studio, move |engine| engine.start_recording(path)).await
}

#[tauri::command]
pub async fn pause_recording(studio: Studio<'_>) -> StudioResult<()> {
    blocking(studio, StudioEngine::pause_recording).await
}

#[tauri::command]
pub async fn resume_recording(studio: Studio<'_>) -> StudioResult<()> {
    blocking(studio, StudioEngine::resume_recording).await
}

#[tauri::command]
pub async fn start_replay_buffer(studio: Studio<'_>) -> StudioResult<()> {
    blocking(studio, StudioEngine::start_replay_buffer).await
}

#[tauri::command]
pub async fn stop_replay_buffer(studio: Studio<'_>) -> StudioResult<()> {
    blocking(studio, StudioEngine::stop_replay_buffer).await
}

#[tauri::command]
pub async fn stop_recording(studio: Studio<'_>) -> StudioResult<OutputStats> {
    blocking(studio, StudioEngine::stop_recording).await
}

#[tauri::command]
pub async fn start_multi_stream(
    studio: Studio<'_>,
    targets: Vec<StreamTargetRequest>,
) -> StudioResult<Vec<StreamTargetStatus>> {
    blocking(studio, move |engine| engine.start_multi_stream(targets)).await
}

#[tauri::command]
pub async fn stop_stream_target(
    studio: Studio<'_>,
    id: String,
) -> StudioResult<StreamTargetStatus> {
    blocking(studio, move |engine| engine.stop_stream_target(&id)).await
}

#[tauri::command]
pub async fn set_stream_targets(
    studio: Studio<'_>,
    targets: Vec<StreamTarget>,
) -> StudioResult<Vec<StreamTarget>> {
    blocking(studio, move |engine| engine.set_stream_targets(targets)).await
}

#[tauri::command]
pub async fn start_streaming(studio: Studio<'_>, url: Option<String>) -> StudioResult<OutputStats> {
    blocking(studio, move |engine| engine.start_streaming(url)).await
}

#[tauri::command]
pub async fn stop_streaming(studio: Studio<'_>) -> StudioResult<OutputStats> {
    blocking(studio, StudioEngine::stop_streaming).await
}

#[tauri::command]
pub async fn retry_stream_reconnect(
    studio: Studio<'_>,
    target_id: Option<String>,
) -> StudioResult<OutputStatus> {
    blocking(studio, move |engine| engine.retry_stream_reconnect(target_id)).await
}

#[tauri::command]
pub async fn export_diagnostic_bundle(studio: Studio<'_>) -> StudioResult<String> {
    blocking(studio, StudioEngine::export_diagnostic_bundle).await
}

#[tauri::command]
pub fn get_output_stats(studio: Studio<'_>) -> OutputStatus {
    studio.get_output_stats()
}

#[tauri::command]
pub async fn get_system_capabilities(studio: Studio<'_>) -> StudioResult<SystemCapabilities> {
    blocking(studio, |engine| Ok(engine.get_system_capabilities())).await
}

#[tauri::command]
pub async fn diagnose_and_optimize_output(
    studio: Studio<'_>,
    goal: Option<OptimizeGoal>,
) -> StudioResult<OutputOptimization> {
    blocking(studio, move |engine| {
        Ok(engine.diagnose_and_optimize_output(goal.unwrap_or(OptimizeGoal::Auto)))
    })
    .await
}

#[tauri::command]
pub async fn run_preflight_check(
    studio: Studio<'_>,
    stream_url: Option<String>,
) -> StudioResult<PreflightReport> {
    blocking(studio, move |engine| {
        Ok(engine.run_preflight_check(stream_url.as_deref()))
    })
    .await
}

#[tauri::command]
pub async fn get_texture_share_capability(
    studio: Studio<'_>,
) -> StudioResult<flat_capture::texture_share::TextureShareCapability> {
    blocking(studio, |_| {
        use flat_capture::texture_share::*;
        Ok(texture_share_capability_with(platform_texture_share_backend().as_deref()))
    }).await
}

#[tauri::command]
pub async fn start_texture_share(studio: Studio<'_>, name: Option<String>) -> StudioResult<()> {
    blocking(studio, move |engine| engine.start_texture_share(name)).await
}

#[tauri::command]
pub async fn stop_texture_share(studio: Studio<'_>) -> StudioResult<()> {
    blocking(studio, StudioEngine::stop_texture_share).await
}

#[tauri::command]
pub async fn get_virtual_camera_capability(
    studio: Studio<'_>,
) -> StudioResult<flat_output::VirtualCameraCapability> {
    blocking(studio, |_| {
        Ok(flat_output::detect_virtual_camera_capability())
    })
    .await
}

#[tauri::command]
pub async fn start_virtual_camera(studio: Studio<'_>, device: Option<String>) -> StudioResult<()> {
    blocking(studio, move |engine| engine.start_virtual_camera(device)).await
}

#[tauri::command]
pub async fn stop_virtual_camera(studio: Studio<'_>) -> StudioResult<()> {
    blocking(studio, StudioEngine::stop_virtual_camera).await
}

#[tauri::command]
pub fn push_keystroke(studio: Studio<'_>, text: String) {
    studio.push_keystroke(text);
}

type ObsManager<'a> = State<'a, Arc<ObsWsManager>>;
type ObsStudio<'a> = State<'a, (Arc<StudioEngine>, Arc<ObsWsManager>)>;

#[tauri::command]
pub async fn start_obs_websocket(
    studio: ObsStudio<'_>,
    port: u16,
    password: Option<String>,
) -> StudioResult<ObsWsStatus> {
    let config = ObsWsConfig::new(port, password)?;
    let (engine, manager) = studio.inner().clone();
    spawn_blocking(move || manager.start(engine, config))
        .await
        .map_err(err)?
}

#[tauri::command]
pub async fn stop_obs_websocket(studio: ObsManager<'_>) -> StudioResult<ObsWsStatus> {
    let manager = Arc::clone(studio.inner());
    spawn_blocking(move || manager.stop()).await.map_err(err)
}

#[tauri::command]
pub fn get_obs_websocket_status(studio: ObsManager<'_>) -> ObsWsStatus {
    studio.status()
}

#[tauri::command]
pub async fn play_sound_pad(studio: Studio<'_>, pad_id: String) -> StudioResult<()> {
    blocking(studio, move |engine| engine.play_sound_pad(pad_id)).await
}

#[tauri::command]
pub async fn upsert_sound_pad(
    studio: Studio<'_>,
    pad: flat_core::SoundPad,
) -> StudioResult<Project> {
    blocking(studio, move |engine| engine.upsert_sound_pad(pad)).await
}

#[tauri::command]
pub async fn remove_sound_pad(studio: Studio<'_>, pad_id: String) -> StudioResult<Project> {
    blocking(studio, move |engine| engine.remove_sound_pad(pad_id)).await
}

#[tauri::command]
pub async fn upsert_studio_macro(
    studio: Studio<'_>,
    studio_macro: flat_core::StudioMacro,
) -> StudioResult<Project> {
    blocking(studio, move |engine| {
        engine.upsert_studio_macro(studio_macro)
    })
    .await
}

#[tauri::command]
pub async fn remove_studio_macro(studio: Studio<'_>, macro_id: String) -> StudioResult<Project> {
    blocking(studio, move |engine| engine.remove_studio_macro(macro_id)).await
}

#[tauri::command]
pub async fn run_studio_macro(studio: Studio<'_>, macro_id: String) -> StudioResult<usize> {
    blocking(studio, move |engine| engine.run_studio_macro(macro_id)).await
}

#[tauri::command]
pub async fn start_os_monitor(studio: Studio<'_>) -> StudioResult<OsMonitorStatus> {
    blocking(studio, move |engine| {
        Ok(crate::engine::lock(&engine.os_monitor).start())
    })
    .await
}

#[tauri::command]
pub async fn stop_os_monitor(studio: Studio<'_>) -> StudioResult<OsMonitorStatus> {
    blocking(studio, move |engine| {
        Ok(crate::engine::lock(&engine.os_monitor).stop())
    })
    .await
}

#[tauri::command]
pub async fn get_os_monitor_status(studio: Studio<'_>) -> StudioResult<OsMonitorStatus> {
    blocking(studio, move |engine| {
        Ok(crate::engine::lock(&engine.os_monitor).status())
    })
    .await
}

#[tauri::command]
pub async fn simulate_os_event(
    studio: Studio<'_>,
    event: OsSnapshot,
) -> StudioResult<OsMonitorStatus> {
    blocking(studio, move |engine| {
        Ok(crate::engine::lock(&engine.os_monitor).simulate_event(event))
    })
    .await
}

type Signaling<'a> = State<'a, Arc<SignalingManager>>;

async fn signal_task<T: Send + 'static>(
    manager: Signaling<'_>,
    task: impl FnOnce(&SignalingManager) -> StudioResult<T> + Send + 'static,
) -> StudioResult<T> {
    let manager = manager.inner().clone();
    spawn_blocking(move || task(&manager))
        .await
        .map_err(|_| "Signaling task failed")?
}

#[tauri::command]
pub async fn start_signaling(
    studio: Signaling<'_>,
    port: u16,
    allow_lan: bool,
) -> StudioResult<SignalingStatus> {
    signal_task(studio, move |m| {
        m.start(SignalingConfig::new(port, allow_lan)?)
    })
    .await
}

#[tauri::command]
pub async fn stop_signaling(studio: Signaling<'_>) -> StudioResult<SignalingStatus> {
    signal_task(studio, move |m| Ok(m.stop())).await
}

#[tauri::command]
pub async fn get_signaling_status(studio: Signaling<'_>) -> StudioResult<SignalingStatus> {
    signal_task(studio, move |m| Ok(m.status())).await
}

#[tauri::command]
pub async fn create_signal_room(
    studio: Signaling<'_>,
    room_id: String,
    relay_url: Option<String>,
) -> StudioResult<SignalRoom> {
    signal_task(studio, move |m| {
        m.create_room(&room_id, relay_url.as_deref())
    })
    .await
}

#[tauri::command]
pub async fn close_signal_room(studio: Signaling<'_>, room_id: String) -> StudioResult<bool> {
    signal_task(studio, move |m| Ok(m.close_room(&room_id))).await
}

#[tauri::command]
pub async fn publish_signal_offer(
    studio: Signaling<'_>,
    room_id: String,
    sdp: String,
) -> StudioResult<()> {
    signal_task(studio, move |m| m.publish_offer(&room_id, &sdp)).await
}

#[tauri::command]
pub async fn poll_signal_answer(
    studio: Signaling<'_>,
    room_id: String,
) -> StudioResult<Option<String>> {
    signal_task(studio, move |m| m.poll_answer(&room_id)).await
}

#[tauri::command]
pub async fn push_guest_audio_pcm(
    studio: Studio<'_>,
    room_id: String,
    pcm_base64: String,
    sample_rate: u32,
    channels: u16,
) -> StudioResult<GuestAudioStatus> {
    blocking(studio, move |m| {
        m.push_guest_audio_pcm(&room_id, &pcm_base64, sample_rate, channels)
    })
    .await
}

#[tauri::command]
pub async fn set_guest_audio_mix(
    studio: Studio<'_>,
    room_id: String,
    mix: GuestMixSettings,
) -> StudioResult<GuestMixSettings> {
    blocking(studio, move |m| m.set_guest_audio_mix(&room_id, mix)).await
}

#[tauri::command]
pub async fn stop_guest_audio(studio: Studio<'_>, room_id: String) -> StudioResult<bool> {
    blocking(studio, move |m| Ok(m.stop_guest_audio(&room_id))).await
}

#[cfg(test)]
mod renderer_tests {
    use super::*;

    #[test]
    fn only_accepts_supported_preferences_case_insensitively() {
        assert_eq!(renderer_preference("AUTO"), Ok(BackendPreference::Auto));
        assert_eq!(
            renderer_preference("Gpu"),
            Ok(BackendPreference::PreferWgpu)
        );
        assert_eq!(
            renderer_preference("softWare"),
            Ok(BackendPreference::ForceSoftware)
        );
        for invalid in ["", "wgpu", "cpu", "auto!"] {
            assert!(renderer_preference(invalid).is_err());
        }
    }

    #[test]
    fn renderer_is_locked_until_replay_stops() {
        let engine = StudioEngine::new();
        let before = engine.renderer_info();
        engine.start_replay_buffer().unwrap();
        let error = engine
            .try_select_renderer_backend(BackendPreference::Auto)
            .unwrap_err();
        assert!(error.contains("リプレイ"));
        assert_eq!(engine.renderer_info(), before);
        engine.stop_replay_buffer().unwrap();
        let selected = engine
            .try_select_renderer_backend(BackendPreference::ForceSoftware)
            .unwrap();
        assert_eq!(selected.backend, "software");
        assert_eq!(engine.renderer_info(), selected);
    }
}

#[tauri::command]
pub async fn set_signal_room_ice(
    studio: Signaling<'_>,
    room_id: String,
    ice_servers: serde_json::Value,
    allow_relay: bool,
) -> StudioResult<()> {
    signal_task(studio, move |m| {
        m.set_room_ice(&room_id, crate::signaling::parse_ice_servers(&ice_servers)?, allow_relay)
    }).await
}

type Companion<'a> = State<'a, (Arc<StudioEngine>, Arc<CompanionManager>)>;

#[tauri::command]
pub async fn start_companion_deck(
    studio: Companion<'_>,
    port: u16,
    allow_lan: bool,
    allow_output_control: bool,
) -> StudioResult<CompanionStatus> {
    let (engine, manager) = studio.inner().clone();
    let config = CompanionConfig::new(port, allow_lan, allow_output_control)?;
    spawn_blocking(move || manager.start(engine, config)).await.map_err(err)?
}

#[tauri::command]
pub async fn stop_companion_deck(studio: Companion<'_>) -> StudioResult<CompanionStatus> {
    let manager = studio.1.clone();
    spawn_blocking(move || manager.stop()).await.map_err(err)
}

#[tauri::command]
pub async fn get_companion_deck_status(studio: Companion<'_>) -> StudioResult<CompanionStatus> {
    let manager = studio.1.clone();
    spawn_blocking(move || manager.status()).await.map_err(err)
}

#[tauri::command]
pub async fn rotate_companion_deck_token(studio: Companion<'_>) -> StudioResult<CompanionStatus> {
    let manager = studio.1.clone();
    spawn_blocking(move || manager.rotate_token()).await.map_err(err)?
}

#[tauri::command]
pub async fn get_companion_deck_access(studio: Companion<'_>) -> StudioResult<CompanionAccess> {
    let manager = studio.1.clone();
    spawn_blocking(move || manager.access()).await.map_err(err)?
}

use crate::oauth::{OAuthClientRequest, OAuthManager, OAuthProvider, OAuthStatus, OAuthStreamKey};
type OAuth<'a> = State<'a, Arc<OAuthManager>>;
type OAuthStudio<'a> = State<'a, (Arc<StudioEngine>, Arc<OAuthManager>)>;
const OAUTH_TASK: &str = "OAUTH_TASK: worker failed";

async fn oauth_task<T: Send + 'static>(
    studio: OAuth<'_>,
    run: impl FnOnce(&OAuthManager) -> StudioResult<T> + Send + 'static,
) -> StudioResult<T> {
    let manager = studio.inner().clone();
    spawn_blocking(move || run(&manager)).await.map_err(|_| OAUTH_TASK)?
}

#[tauri::command]
pub fn get_oauth_status(studio: OAuth<'_>) -> OAuthStatus {
    studio.status()
}

#[tauri::command]
pub async fn set_oauth_client(
    studio: OAuth<'_>,
    config: OAuthClientRequest,
) -> StudioResult<OAuthStatus> {
    oauth_task(studio, move |manager| manager.set_client(config)).await
}

#[tauri::command]
pub async fn begin_oauth_login(
    studio: OAuth<'_>,
    provider: OAuthProvider,
) -> StudioResult<OAuthStatus> {
    oauth_task(studio, move |manager| manager.begin_login(provider)).await
}

#[tauri::command]
pub async fn cancel_oauth_login(studio: OAuth<'_>) -> StudioResult<OAuthStatus> {
    oauth_task(studio, |manager| Ok(manager.cancel_login())).await
}

#[tauri::command]
pub async fn logout_oauth(
    studio: OAuth<'_>,
    provider: OAuthProvider,
) -> StudioResult<OAuthStatus> {
    oauth_task(studio, move |manager| manager.logout(provider)).await
}

#[tauri::command]
pub async fn fetch_oauth_stream_key(
    studio: OAuth<'_>,
    provider: OAuthProvider,
    stream_id: Option<String>,
) -> StudioResult<OAuthStreamKey> {
    oauth_task(studio, move |manager| manager.fetch_stream_key(provider, stream_id)).await
}

#[tauri::command]
pub async fn connect_chat_with_oauth(
    studio: OAuthStudio<'_>,
    provider: OAuthProvider,
) -> StudioResult<ChatStatus> {
    let (engine, manager) = studio.inner().clone();
    spawn_blocking(move || engine.connect_chat_with_oauth(&manager, provider))
        .await
        .map_err(|_| OAUTH_TASK)?
}

use crate::{subtitle_export::SubtitleExportResult, whisper_models::WhisperModelInfo};
use flat_core::SubtitleStyle;
use flat_output::SubtitleFormat;

#[tauri::command]
pub async fn list_whisper_models(studio: Studio<'_>) -> StudioResult<Vec<WhisperModelInfo>> {
    blocking(studio, StudioEngine::list_whisper_models).await
}

#[tauri::command]
pub async fn download_whisper_model(studio: Studio<'_>, model_id: String) -> StudioResult<WhisperModelInfo> {
    blocking(studio, move |engine| engine.download_whisper_model(&model_id)).await
}

#[tauri::command]
pub async fn delete_whisper_model(studio: Studio<'_>, model_id: String) -> StudioResult<WhisperModelInfo> {
    blocking(studio, move |engine| engine.delete_whisper_model(&model_id)).await
}

#[tauri::command]
pub fn set_subtitle_style(studio: Studio<'_>, style: SubtitleStyle) -> StudioResult<SubtitleStyle> {
    studio.set_subtitle_style(style)
}

#[tauri::command]
pub async fn export_subtitles(studio: Studio<'_>, format: SubtitleFormat, path: Option<String>) -> StudioResult<SubtitleExportResult> {
    blocking(studio, move |engine| engine.export_subtitles(format, path)).await
}

#[tauri::command]
pub async fn start_whip_streaming(
    studio: Studio<'_>,
    url: Option<String>,
    bearer_token: Option<String>,
) -> StudioResult<OutputStats> {
    blocking(studio, move |engine| {
        engine.start_whip_streaming(url, bearer_token)
    })
    .await
}

// Private WebView protocol. These commands are independent of the public StudioApi.
pub(crate) mod media_bridge {
    use super::{Studio, StudioResult};
    pub(super) fn require_main_webview(webview: &tauri::WebviewWindow) -> StudioResult<()> {
        if webview.label() != "main" {
            return Err("Invalid WHIP media bridge request".into());
        }
        Ok(())
    }

    #[tauri::command]
    pub fn whip_media_ready(
        studio: Studio<'_>,
        webview: tauri::WebviewWindow,
        available: bool,
    ) -> StudioResult<()> {
        require_main_webview(&webview)?;
        studio.set_whip_media_factory(studio.whip_bridge.ready(webview, available));
        Ok(())
    }

    #[tauri::command]
    pub fn whip_media_report(
        studio: Studio<'_>,
        webview: tauri::WebviewWindow,
        report: crate::whip::WhipMediaReport,
    ) -> StudioResult<()> {
        require_main_webview(&webview)?;
        studio.whip_bridge.report(report)
    }

    #[tauri::command]
    pub fn whip_media_pull(
        studio: Studio<'_>,
        webview: tauri::WebviewWindow,
        id: String,
    ) -> StudioResult<tauri::ipc::Response> {
        require_main_webview(&webview)?;
        studio.whip_bridge.pull(&id).map(tauri::ipc::Response::new)
    }
}

use flat_core::{GameCaptureCapability, GameCaptureStatus};

fn game_error(error: String) -> String {
    let fixed = match error.as_str() {
        "GAME_CAPTURE_INVALID_REQUEST" => "GAME_CAPTURE_INVALID_REQUEST",
        "GAME_CAPTURE_BUSY" => "GAME_CAPTURE_BUSY",
        _ => "GAME_CAPTURE_UNAVAILABLE",
    };
    crate::diagnostics::safe_display(&flat_core::redact_user_profile_paths(fixed), &[])
        .unwrap_or_else(|| "GAME_CAPTURE_UNAVAILABLE".into())
}

#[tauri::command]
pub async fn get_game_capture_capability(studio: Studio<'_>) -> StudioResult<GameCaptureCapability> {
    blocking(studio, |engine| Ok(engine.get_game_capture_capability())).await.map_err(game_error)
}

use flat_core::game_capture::GameCaptureDetailsV2;

#[tauri::command]
pub async fn get_game_capture_details_v2(studio: Studio<'_>) -> StudioResult<GameCaptureDetailsV2> {
    blocking(studio, |engine| Ok(engine.get_game_capture_details_v2())).await.map_err(game_error)
}

#[tauri::command]
pub async fn get_game_capture_status(studio: Studio<'_>) -> StudioResult<GameCaptureStatus> {
    blocking(studio, |engine| Ok(engine.get_game_capture_status())).await.map_err(game_error)
}

#[tauri::command]
pub async fn start_game_capture(
    studio: Studio<'_>,
    request: serde_json::Value,
) -> StudioResult<GameCaptureStatus> {
    blocking(studio, move |engine| {
        let request = serde_json::from_value(request).map_err(|_| "GAME_CAPTURE_INVALID_REQUEST")?;
        engine.start_game_capture(request)
    }).await.map_err(game_error)
}

#[tauri::command]
pub async fn stop_game_capture(studio: Studio<'_>) -> StudioResult<GameCaptureStatus> {
    blocking(studio, StudioEngine::stop_game_capture).await.map_err(game_error)
}

fn execute_browser_command(
    studio: Studio<'_>,
    command: &str,
    request: tauri::ipc::Request<'_>,
) -> StudioResult<serde_json::Value> {
    let tauri::ipc::InvokeBody::Json(args) = request.body() else {
        return Err("invalid_request".into());
    };
    crate::engine::browser_source::parse_browser_command(command, args)?.execute(&studio)
}

#[tauri::command]
pub fn get_browser_audio_status(
    studio: Studio<'_>,
    webview: tauri::WebviewWindow,
    request: tauri::ipc::Request<'_>,
) -> StudioResult<serde_json::Value> {
    media_bridge::require_main_webview(&webview).map_err(|_| "unavailable")?;
    execute_browser_command(studio, "get_browser_audio_status", request)
}

#[tauri::command]
pub fn set_browser_audio_muted(
    studio: Studio<'_>,
    webview: tauri::WebviewWindow,
    request: tauri::ipc::Request<'_>,
) -> StudioResult<serde_json::Value> {
    media_bridge::require_main_webview(&webview).map_err(|_| "unavailable")?;
    execute_browser_command(studio, "set_browser_audio_muted", request)
}

#[tauri::command]
pub fn get_browser_source_status(
    studio: Studio<'_>,
    webview: tauri::WebviewWindow,
    request: tauri::ipc::Request<'_>,
) -> StudioResult<serde_json::Value> {
    media_bridge::require_main_webview(&webview).map_err(|_| "unavailable")?;
    execute_browser_command(studio, "get_browser_source_status", request)
}

#[tauri::command]
pub fn refresh_browser_source(
    studio: Studio<'_>,
    webview: tauri::WebviewWindow,
    request: tauri::ipc::Request<'_>,
) -> StudioResult<serde_json::Value> {
    media_bridge::require_main_webview(&webview).map_err(|_| "unavailable")?;
    execute_browser_command(studio, "refresh_browser_source", request)
}

#[tauri::command]
pub fn begin_browser_source_registration(
    studio: Studio<'_>,
    webview: tauri::WebviewWindow,
    request: tauri::ipc::Request<'_>,
) -> StudioResult<serde_json::Value> {
    media_bridge::require_main_webview(&webview).map_err(|_| "unavailable")?;
    execute_browser_command(studio, "begin_browser_source_registration", request)
}

#[tauri::command]
pub fn approve_browser_localhost(
    studio: Studio<'_>,
    webview: tauri::WebviewWindow,
    request: tauri::ipc::Request<'_>,
) -> StudioResult<serde_json::Value> {
    media_bridge::require_main_webview(&webview).map_err(|_| "unavailable")?;
    execute_browser_command(studio, "approve_browser_localhost", request)
}

#[tauri::command]
pub fn register_browser_local_html(
    studio: Studio<'_>,
    webview: tauri::WebviewWindow,
    request: tauri::ipc::Request<'_>,
) -> StudioResult<serde_json::Value> {
    media_bridge::require_main_webview(&webview).map_err(|_| "unavailable")?;
    execute_browser_command(studio, "register_browser_local_html", request)
}
