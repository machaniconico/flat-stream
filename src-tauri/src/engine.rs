#![forbid(unsafe_code)]
use flat_audio::{AudioPluginControlError, AudioPluginEditorMode, AudioPluginEditorState,
    AudioPluginParamDescriptor, AudioPluginParamSnapshot};
use flat_audio::AudioPluginControls;
use crate::chat::{ChatConnectConfig, ChatManager, ChatStatus};
use crate::os_hooks::{OsAutomationEvaluator, OsMonitorManager};
use crate::output::{OutputPipeline, Worker};
use crate::whisper::{AudioTap, LiveSubtitleState, WhisperConfig, WhisperManager, WhisperStatus};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use flat_audio::{
    discover_audio_targets, AudioBus, AudioCapture, AudioCaptureTarget, AudioMixer, BusOutputs,
    GuestAudioSource, MeterReading,
};
use flat_core::{
    ObsImportResult, TransitionKind,
    interpolate_at_elapsed, interpolate_with_transition, snap_rect_to_canvas, AudioSourceConfig,
    CommentItem, Easing,
    DualCanvasConfig, HighlightMarker, Layer, LayerKind, MagicMoveTransition, OutputConfig,
    PresetKind, Project, Rect, Slide, SmartZoomConfig, SnapResult, SubtitleEntry, TopicItem, Transform,
};
use flat_output::SubtitleCue;
use flat_render::{BackendPreference, CompositorRenderer, Frame, GpuDeviceType, RendererInfo};
use serde::Serialize;
use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    sync::{Arc, Mutex, MutexGuard, OnceLock, TryLockError},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

pub mod browser_source;
mod capture;
#[doc(hidden)]
pub mod game_capture;
mod companion;
pub(crate) use companion::stream_configured;
pub use companion::CompanionStudioState;
mod guest;
pub(crate) mod obs;
mod stills;
mod stinger;
pub use stinger::StingerTestClock;
mod soundboard;
mod vst_scan;
pub use guest::*;
use capture::{AudioInput, CaptureDevices, MediaInput, VideoInput, VideoKind};
pub use capture::{CaptureMode, CaptureStatus};

pub type StudioResult<T> = Result<T, String>;

const SUBTITLE_HISTORY_CAPACITY: usize = 200;
const SUBTITLE_DISPLAY_MS: u64 = 3500;
const PREVIEW_MAX_EDGE: u32 = 960;
const RAW_PREVIEW_HEADER_LEN: u16 = 36;

fn preview_render_size(size: (u32, u32)) -> (u32, u32) {
    let (width, height) = size;
    let long = width.max(height);
    let short = width.min(height);
    if long <= PREVIEW_MAX_EDGE || short == 0 {
        return size;
    }

    // Round in two-pixel units so the scaled edge stays even.
    let half_short = f64::from(short) * f64::from(PREVIEW_MAX_EDGE) / (2.0 * f64::from(long));
    let scaled_short = 2 * (half_short.round() as u32).max(1);
    if width >= height {
        (PREVIEW_MAX_EDGE, scaled_short)
    } else {
        (scaled_short, PREVIEW_MAX_EDGE)
    }
}

struct PreviewTiming {
    start: Instant,
    lock_wait: Duration,
    capture: Duration,
    packet_start: Instant,
    renderer: &'static str,
}

#[derive(Default)]
struct PreviewProfile {
    start: Option<Instant>,
    frames: u64,
    lock_wait: Duration,
    capture: Duration,
    compose: Duration,
    packet: Duration,
}

impl PreviewProfile {
    fn from_env() -> Option<Mutex<Self>> {
        (std::env::var("FLAT_STREAM_PREVIEW_PROFILE").as_deref() == Ok("1")).then(Mutex::default)
    }

    fn record(&mut self, timing: PreviewTiming, now: Instant) -> Option<String> {
        let elapsed = now.duration_since(*self.start.get_or_insert(timing.start));
        self.frames += 1;
        self.lock_wait += timing.lock_wait;
        self.capture += timing.capture;
        self.compose += timing
            .packet_start
            .duration_since(timing.start)
            .saturating_sub(timing.lock_wait + timing.capture);
        self.packet += now.duration_since(timing.packet_start);
        if elapsed < Duration::from_secs(1) {
            return None;
        }
        let mean_ms = |d: Duration| d.as_secs_f64() * 1000.0 / self.frames as f64;
        let line = format!(
            "preview renderer_kind={} fps={:.2} scene_lock_ms={:.3} capture_ms={:.3} compose_ms={:.3} packet_ms={:.3}",
            timing.renderer, self.frames as f64 / elapsed.as_secs_f64(),
            mean_ms(self.lock_wait), mean_ms(self.capture), mean_ms(self.compose), mean_ms(self.packet),
        );
        *self = Self {
            start: Some(now),
            ..Self::default()
        };
        Some(line)
    }
}

pub struct StudioEngine {
    discovery: vst_scan::Discovery,
    game_driver: Option<Arc<dyn game_capture::GameCaptureDriver>>,
    pub(crate) whip_bridge: Arc<crate::whip::Bridge>,
    pub(crate) whip_factory: Mutex<Option<Arc<crate::whip::WhipMediaFactory>>>,
    pub(crate) models_dir: OnceLock<std::path::PathBuf>,
    pub(crate) subtitle_export_dir: OnceLock<std::path::PathBuf>,
    preview_profile: Option<Mutex<PreviewProfile>>,
    // Keep discovery off the scene lock. Capabilities reuse the latest picker scan.
    video_specs: Mutex<Option<Vec<String>>>,
    pub(crate) os_monitor: Arc<Mutex<OsMonitorManager>>,
    pub(crate) whisper: Mutex<WhisperManager>,
    pub(crate) chat: Mutex<ChatManager>,
    pub(crate) scene: Arc<Mutex<StudioState>>,
    pub(crate) updater: Mutex<Option<crate::updater::UpdateCheck>>,
    pub(crate) manual_output: bool,
    pub(crate) fail_retry_worker: std::sync::atomic::AtomicBool,
    pub(crate) worker: Mutex<Option<Worker>>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviewFrame {
    pub data_url: String,
    pub width: u32,
    pub height: u32,
    pub interpolating: bool,
    pub privacy_masked: bool,
    pub zoom_override: Option<flat_core::SmartZoomConfig>,
}

struct MonitorFrame {
    frame: Frame,
    interpolating: bool,
    privacy_masked: bool,
    zoom_override: Option<SmartZoomConfig>,
}

impl MonitorFrame {
    fn into_raw_packet(self) -> StudioResult<Vec<u8>> {
        let Frame { width, height, data } = self.frame;
        if !(1..=PREVIEW_MAX_EDGE).contains(&width) || !(1..=PREVIEW_MAX_EDGE).contains(&height) {
            return Err("Invalid raw preview dimensions".into());
        }
        let payload_len = width
            .checked_mul(height)
            .and_then(|pixels| pixels.checked_mul(4))
            .ok_or("Raw preview payload length overflow")?;
        let packet_len = (payload_len as usize)
            .checked_add(usize::from(RAW_PREVIEW_HEADER_LEN))
            .ok_or("Raw preview packet length overflow")?;
        if data.len() != payload_len as usize {
            return Err("Invalid raw preview payload length".into());
        }

        let mut flags = u8::from(self.interpolating) | (u8::from(self.privacy_masked) << 1);
        let zoom = if let Some(zoom) = self.zoom_override {
            if !(1.0..=3.0).contains(&zoom.scale)
                || !(0.0..=1.0).contains(&zoom.focus_x)
                || !(0.0..=1.0).contains(&zoom.focus_y)
                || !(0.05..=1.0).contains(&zoom.smoothing)
            {
                return Err("Invalid raw preview zoom override".into());
            }
            flags |= (1 << 2) | (u8::from(zoom.enabled) << 3);
            [zoom.scale, zoom.focus_x, zoom.focus_y, zoom.smoothing]
        } else {
            [0.0; 4]
        };

        let mut packet = Vec::with_capacity(packet_len);
        packet.extend_from_slice(b"FSPR");
        packet.extend_from_slice(&[1, flags]);
        packet.extend_from_slice(&RAW_PREVIEW_HEADER_LEN.to_le_bytes());
        packet.extend_from_slice(&width.to_le_bytes());
        packet.extend_from_slice(&height.to_le_bytes());
        packet.extend_from_slice(&payload_len.to_le_bytes());
        for value in zoom {
            packet.extend_from_slice(&value.to_le_bytes());
        }
        packet.extend_from_slice(&data);
        Ok(packet)
    }
}

#[derive(Serialize)]
pub struct AudioMeters {
    pub sources: BTreeMap<String, MeterReading>,
    pub monitor: MeterReading,
    pub stream: MeterReading,
    pub record: MeterReading,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StudioModeState {
    pub enabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selected_slide_id: Option<String>,
    pub program_slide_id: String,
    pub program_slide: Option<Slide>,
    pub transitioning: bool,
}

struct Transition {
    visual: Option<Arc<stinger::Visual>>,
    cue: Option<stinger::Cue>,
    sampled_ms: u64,
    outgoing_media: HashMap<String, MediaInput>,
    timing: Option<MagicMoveTransition>,
    from: Slide,
    started: Instant,
}

impl Transition {
    fn elapsed(&self, now: Instant) -> u64 {
        now.saturating_duration_since(self.started).as_millis() as u64
    }

    // Preview timing follows inspector edits. Program timing is fixed at take time.
    fn sample(&mut self, target: &Slide, now: Instant) -> Option<Slide> {
        let elapsed = self.elapsed(now);
        self.sampled_ms = elapsed;
        let timing = self.timing.as_ref().unwrap_or(&target.transition);
        if elapsed >= timing.duration_ms || timing.kind == TransitionKind::Cut {
            return None;
        }
        if timing.kind != TransitionKind::MagicMove {
            return Some(target.clone());
        }
        Some(if self.timing.is_some() {
            let progress = elapsed as f32 / timing.duration_ms as f32;
            interpolate_with_transition(&self.from, target, progress, timing.clone())
        } else {
            interpolate_at_elapsed(&self.from, target, elapsed)
        })
    }
}

enum SubtitleDisplay {
    Slide,
    Live(SubtitleEntry),
    Cleared,
}

impl SubtitleDisplay {
    fn to_live_state(&self) -> LiveSubtitleState {
        match self {
            Self::Slide => LiveSubtitleState::Slide,
            Self::Live(entry) => LiveSubtitleState::Live {
                entry: entry.clone(),
            },
            Self::Cleared => LiveSubtitleState::Cleared,
        }
    }
}

#[cfg(windows)]
pub(crate) struct SurfaceSample {
    pub subtitle_style: flat_core::SubtitleStyle,
    pub slide: Slide,
    pub frames: HashMap<String, Frame>,
    pub comment: Option<CommentItem>,
    pub source: (u32, u32),
    pub target: (u32, u32),
    pub cover: bool,
    pub zoom: SmartZoomConfig,
}

pub(crate) struct StudioState {
    pub(crate) browser: browser_source::Manager,
    game: game_capture::Session,
    pub(crate) obs: obs::ObsState,
    pub(crate) os_evaluator: OsAutomationEvaluator,
    pub(crate) os_simulation_time: (u64, Instant),
    pub(crate) os_privacy_masked: bool,
    pub(crate) os_smart_zoom_override: Option<flat_core::SmartZoomConfig>,
    pub(crate) project: Project,
    selected: Option<String>,
    transition: Option<Transition>,
    pub(crate) studio_mode: bool,
    program_slide: Option<Slide>,
    program_transition: Option<Transition>,
    pending_swap: Option<String>,
    preview_media: HashMap<String, MediaInput>,
    pub(crate) renderer: CompositorRenderer,
    capture_devices: CaptureDevices,
    media_sources: HashMap<String, MediaInput>,
    assets: stinger::Assets,
    stills: stills::ImageCache,
    guest_frames: HashMap<String, (Instant, Frame)>,
    video_sources: HashMap<(VideoKind, String), VideoInput>,
    pub(crate) whisper_tap: Option<AudioTap>,
    guests: HashMap<String, (GuestAudioSource, Instant)>,
    guest_mix: HashMap<String, GuestMixSettings>,
    mixer: AudioMixer,
    soundboard: flat_audio::SoundboardPlayer,
    project_epoch: u64,
    audio_sources: HashMap<String, AudioInput>,
    active_topic: Option<String>,
    subtitle_overlay: bool,
    subtitle: SubtitleDisplay,
    pub(crate) subtitle_history: VecDeque<SubtitleCue>,
    keystroke: Option<(String, Instant)>,
    detector: flat_core::HighlightDetector,
    recent_chat: Vec<u64>,
    last_scene_switch_ms: Option<u64>,
    started: Instant,
    next_id: u64,
    pub(crate) output: OutputPipeline,
}

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

pub(crate) fn err(error: impl std::fmt::Display) -> String {
    error.to_string()
}

pub(crate) fn epoch_ms() -> u64 {
    static CLOCK: OnceLock<(Instant, u64)> = OnceLock::new();
    let (start, epoch) = CLOCK.get_or_init(|| {
        let start = Instant::now();
        let epoch = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |duration| duration.as_millis() as u64);
        (start, epoch)
    });
    epoch.saturating_add(start.elapsed().as_millis() as u64)
}

impl Default for StudioEngine {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RendererStatus {
    pub preference: String,
    pub backend: String,
    pub adapter_name: Option<String>,
    pub adapter_backend: Option<String>,
    pub device_type: Option<String>,
    pub fallback_reason: Option<String>,
    pub gpu_error_count: u64,
}

impl From<RendererInfo> for RendererStatus {
    fn from(info: RendererInfo) -> Self {
        let adapter = info.adapter;
        Self {
            preference: match info.preference {
                BackendPreference::Auto => "auto",
                BackendPreference::PreferWgpu => "gpu",
                BackendPreference::ForceSoftware => "software",
            }.into(),
            backend: info.kind.as_str().into(),
            adapter_name: adapter.as_ref().map(|a| a.name.clone()),
            adapter_backend: adapter.as_ref().map(|a| a.backend.clone()),
            device_type: adapter.map(|a| {
                match a.device_type {
                    GpuDeviceType::Discrete => "discrete",
                    GpuDeviceType::Integrated => "integrated",
                    GpuDeviceType::Virtual => "virtual",
                    GpuDeviceType::Cpu => "cpu",
                    GpuDeviceType::Other => "other",
                }.into()
            }),
            fallback_reason: info.fallback_reason,
            gpu_error_count: info.gpu_error_count,
        }
    }
}

impl StudioEngine {
    pub fn native_audio_capability(&self) -> flat_audio::NativeAudioCapability {
        if cfg!(test) {
            flat_audio::detect_native_audio_capability_with(flat_audio::NativeAudioPolicy::Off)
        } else {
            flat_audio::detect_native_audio_capability()
        }
    }

    pub fn native_capture_capability(&self) -> flat_capture::NativeCaptureCapability {
        if cfg!(test) {
            flat_capture::detect_native_capture_capability_with(flat_capture::NativeCapturePolicy::Off)
        } else {
            flat_capture::detect_native_capture_capability()
        }
    }

    pub fn renderer_info(&self) -> RendererStatus {
        lock(&self.scene).renderer.info().into()
    }

    pub fn select_renderer_backend(&self, preference: BackendPreference) -> RendererStatus {
        self.try_select_renderer_backend(preference)
            .unwrap_or_else(|_| self.renderer_info())
    }

    pub(crate) fn try_select_renderer_backend(
        &self,
        preference: BackendPreference,
    ) -> StudioResult<RendererStatus> {
        const BUSY: &str = "録画・配信・仮想カメラ・リプレイを停止してからレンダラーを切り替えてください。";
        if self.is_on_air() {
            return Err(BUSY.into());
        }
        let renderer = CompositorRenderer::new(preference);
        let status = renderer.info().into();
        // Keep device creation and destruction outside the scene lock.
        let mut scene = lock(&self.scene);
        // Output may have started while the GPU was initializing.
        if scene.output.on_air_snapshot().is_on_air() {
            return Err(BUSY.into());
        }
        let previous = std::mem::replace(&mut scene.renderer, renderer);
        drop(scene);
        drop(previous);
        Ok(status)
    }

    pub fn new() -> Self {
        Self::with_capture_devices(CaptureDevices::detect())
    }

    pub fn new_with_audio_plugin_host_options(
        options: flat_audio::AudioPluginHostOptions,
    ) -> StudioResult<Self> {
        let mixer = AudioMixer::with_plugin_host(48_000, 2, options).map_err(err)?;
        Ok(Self::with_mixer(CaptureDevices::detect(), mixer))
    }

    pub(crate) fn shutdown_plugins(&self) {
        let probe = lock(&self.scene).mixer.shutdown_plugins();
        probe.wait_for_shutdown();
    }

    pub(crate) fn plugin_host_available(&self) -> bool {
        let probe = lock(&self.scene).mixer.host_probe();
        probe.available()
    }

    fn plugin_control<T, U>(
        &self, source_id: &str, slot_id: &str,
        request: impl FnOnce(&AudioPluginControls) -> Result<T, AudioPluginControlError>,
        finish: impl FnOnce(&mut StudioState, T) -> Result<U, AudioPluginControlError>,
    ) -> StudioResult<U> {
        let (epoch, controls) = {
            let scene = lock(&self.scene);
            if !scene.project.audio_sources.iter().any(|source|
                source.id == source_id && source.plugin_chain.iter().any(|slot| slot.id == slot_id)
            ) {
                return Err(err(AudioPluginControlError::SlotMissing));
            }
            let controls = scene.mixer.audio_plugin_controls(source_id, slot_id).map_err(err)?;
            (scene.project_epoch, controls)
        };
        let result = request(&controls);
        let mut scene = lock(&self.scene);
        let current = scene.mixer.audio_plugin_controls_are_current(&controls);
        // A failed transaction can itself have revoked the peer.
        if epoch != scene.project_epoch || (!current && !matches!(result, Err(AudioPluginControlError::Failed))) {
            return Err(err(AudioPluginControlError::Unavailable));
        }
        finish(&mut scene, result.map_err(err)?).map_err(err)
    }

    pub fn get_audio_plugin_params(&self, source_id: &str, slot_id: &str)
        -> StudioResult<Vec<AudioPluginParamDescriptor>> {
        self.plugin_control(source_id, slot_id, AudioPluginControls::get_audio_plugin_params, |_, rows| Ok(rows))
    }

    pub fn set_audio_plugin_param(&self, source_id: &str, slot_id: &str, param_id: &str, value: f64)
        -> StudioResult<AudioPluginParamSnapshot> {
        self.plugin_control(source_id, slot_id, |c| c.prepare_audio_plugin_param(param_id, value), |scene, edit| {
            let slot = scene.project.audio_sources.iter_mut().find(|s| s.id == source_id)
                .and_then(|s| s.plugin_chain.iter_mut().find(|slot| slot.id == slot_id))
                .ok_or(AudioPluginControlError::Unavailable)?;
            let snapshot = scene.mixer.commit_audio_plugin_param(edit)?;
            slot.state_b64 = Some(snapshot.state_b64.clone());
            Ok(snapshot)
        })
    }

    pub fn open_audio_plugin_editor(&self, source_id: &str, slot_id: &str, mode: AudioPluginEditorMode)
        -> StudioResult<AudioPluginEditorState> {
        self.plugin_control(source_id, slot_id, |c| c.open_audio_plugin_editor(mode), |_, state| Ok(state))
    }

    pub fn close_audio_plugin_editor(&self, source_id: &str, slot_id: &str)
        -> StudioResult<AudioPluginEditorState> {
        self.plugin_control(source_id, slot_id, AudioPluginControls::close_audio_plugin_editor, |_, state| Ok(state))
    }

    pub fn get_audio_plugin_editor_state(&self, source_id: &str, slot_id: &str)
        -> StudioResult<AudioPluginEditorState> {
        match self.plugin_control(source_id, slot_id, AudioPluginControls::get_audio_plugin_editor_state, |_, state| Ok(state)) {
            Err(e) if e == AudioPluginControlError::Unavailable.to_string() => Ok(AudioPluginEditorState::Unavailable),
            result => result,
        }
    }

    pub fn get_audio_plugin_status(&self) -> flat_audio::AudioPluginHostStatus {
        lock(&self.scene).mixer.audio_plugin_status()
    }

    pub fn restart_audio_plugin_host(&self, source_id: &str, slot_id: &str)
        -> StudioResult<flat_audio::AudioPluginHostStatus> {
        lock(&self.scene).mixer.restart_audio_plugin_host(source_id, slot_id).map_err(err)
    }

    fn with_capture_devices(capture_devices: CaptureDevices) -> Self {
        Self::with_mixer(capture_devices, AudioMixer::new(48_000, 2))
    }

    fn with_mixer(capture_devices: CaptureDevices, mixer: AudioMixer) -> Self {
        let mut scene = StudioState {
            browser: Default::default(),
            obs: Default::default(),
            os_evaluator: Default::default(),
            os_simulation_time: (0, Instant::now()),
            os_privacy_masked: false,
            os_smart_zoom_override: None,
            project: Project::default(),
            selected: None,
            transition: None,
            studio_mode: false,
            program_slide: None,
            program_transition: None,
            pending_swap: None,
            preview_media: HashMap::new(),
            renderer: CompositorRenderer::software(),
            capture_devices,
            media_sources: HashMap::new(),
            assets: Default::default(),
            stills: stills::ImageCache::default(),
            guest_frames: HashMap::new(),
            video_sources: HashMap::new(),
            whisper_tap: None,
            soundboard: Default::default(),
            game: Default::default(),
            project_epoch: 0,
            guests: HashMap::new(),
            guest_mix: HashMap::new(),
            mixer,
            audio_sources: HashMap::new(),
            active_topic: None,
            subtitle_overlay: true,
            subtitle: SubtitleDisplay::Slide,
            subtitle_history: VecDeque::with_capacity(SUBTITLE_HISTORY_CAPACITY),
            started: Instant::now(),
            keystroke: None,
            detector: Default::default(),
            recent_chat: Vec::new(),
            last_scene_switch_ms: None,
            next_id: 0,
            output: OutputPipeline::default(),
        };
        scene
            .replace_project(Project::starter())
            .expect("the starter project has valid audio sources");
        let scene = Arc::new(Mutex::new(scene));
        lock(&scene).browser.scene = Arc::downgrade(&scene);
        Self {
            discovery: Default::default(),
            game_driver: None,
            whip_bridge: Arc::default(),
            whip_factory: Mutex::default(),
            os_monitor: Arc::new(Mutex::new(OsMonitorManager::new(scene.clone()))),
            preview_profile: PreviewProfile::from_env(),
            video_specs: Mutex::default(),
            models_dir: OnceLock::new(),
            subtitle_export_dir: OnceLock::new(),
            whisper: Mutex::default(),
            chat: Mutex::default(),
            scene,
            updater: Mutex::new(None),
            worker: Mutex::new(None),
            manual_output: false,
            fail_retry_worker: Default::default(),
        }
    }

    pub fn set_guest_frame(&self, room_id: String, jpeg: Option<String>) -> StudioResult<()> {
        let Some(data) = jpeg else {
            lock(&self.scene).guest_frames.remove(&room_id);
            return Ok(());
        };
        if data.len() > MAX_GUEST_FRAME_BASE64 {
            return Err("Guest frame too large".into());
        }
        let epoch = {
            let scene = lock(&self.scene);
            if guest::guest_name(&scene.project, &room_id).is_none() {
                return Ok(());
            }
            scene.project_epoch
        };
        let frame = Frame::decode_guest_jpeg(&STANDARD.decode(data).map_err(err)?).map_err(err)?;
        lock(&self.scene).commit_guest_frame(room_id, epoch, frame)
    }

    pub fn get_project(&self) -> Project {
        lock(&self.scene).project.clone()
    }

    pub fn get_studio_mode(&self) -> StudioModeState {
        let mut scene = lock(&self.scene);
        let mut state = scene.mode_state();
        state.selected_slide_id = scene.selected.clone();
        state
    }

    pub fn set_studio_mode(&self, enabled: bool) -> StudioModeState {
        let mut scene = lock(&self.scene);
        if scene.studio_mode != enabled {
            if !enabled && scene.program_slide.as_ref().map(|s| &s.id) != scene.selected.as_ref() {
                scene.note_scene_switch();
            }
            if let Some(t) = &mut scene.transition {
                t.cue = None;
            }
            scene.studio_mode = enabled;
            scene.program_slide = if enabled {
                scene.selected_slide().cloned()
            } else {
                None
            };
            scene.program_transition = None;
            scene.pending_swap = None;
            scene.preview_media.clear();
            if !enabled {
                scene.prune_media();
            }
        }
        scene.publish_selection();
        let mut state = scene.mode_state();
        state.selected_slide_id = scene.selected.clone();
        state
    }

    pub fn transition_to_program(
        &self,
        duration_ms: Option<u32>,
        easing: Option<Easing>,
    ) -> StudioModeState {
        self.transition_to_program_with_options(duration_ms, easing, None, false)
    }

    pub fn transition_to_program_with_options(
        &self,
        duration_ms: Option<u32>,
        easing: Option<Easing>,
        kind: Option<TransitionKind>,
        swap: bool,
    ) -> StudioModeState {
        let mut scene = lock(&self.scene);
        scene.take_program(duration_ms, easing, kind, swap)
    }

    pub fn apply_preset(&self, preset: PresetKind) -> StudioResult<Project> {
        self.replace_project(Project::from_preset(preset))
    }

    pub fn export_project_json(&self) -> StudioResult<String> {
        let scene = lock(&self.scene);
        if scene.output.has_transient_session() {
            // A runtime SRT or WHIP session must not change the saved output preferences.
            let mut project = scene.project.clone();
            project.output.stream_enabled = false;
            return project.to_json().map_err(err);
        }
        scene.project.to_json().map_err(err)
    }

    pub fn import_obs_collection(&self, json: &str) -> StudioResult<ObsImportResult> {
        let mut result = flat_core::import_obs_scene_collection(json)?;
        result.project = self.replace_project(result.project)?;
        Ok(result)
    }

    pub fn import_project_json(&self, json: &str) -> StudioResult<Project> {
        self.replace_project(Project::from_json(json).map_err(err)?)
    }

    fn replace_project(&self, project: Project) -> StudioResult<Project> {
        let _worker = lock(&self.worker);
        let mut scene = lock(&self.scene);
        scene.replace_project(project)?;
        Ok(scene.project.clone())
    }

    pub fn selected_slide_id(&self) -> Option<String> {
        lock(&self.scene).selected.clone()
    }

    pub fn select_slide(&self, slide_id: &str) -> StudioResult<Slide> {
        let mut scene = lock(&self.scene);
        let target = scene.select(slide_id)?;
        scene.publish_selection();
        Ok(target)
    }

    pub fn rename_slide(&self, slide_id: &str, name: String) -> StudioResult<()> {
        lock(&self.scene).slide_mut(slide_id)?.name = name;
        Ok(())
    }

    /// Replace editable slides without rebuilding audio or interrupting live program.
    pub fn replace_slides(&self, mut slides: Vec<Slide>, slide_id: &str) -> StudioResult<()> {
        validate_slides(&slides)?;
        let selected = if slides.is_empty() && slide_id.is_empty() {
            None
        } else if slides.iter().any(|s| s.id == slide_id) {
            Some(slide_id.to_owned())
        } else {
            return Err(missing("slide", slide_id));
        };
        for slide in &mut slides {
            slide.sanitize();
        }
        let mut scene = lock(&self.scene);
        scene.project.slides = slides;
        scene.select_for_output(selected);
        scene.transition = None;
        scene.prune_media();
        scene.publish_selection();
        scene.publish_items();
        Ok(())
    }

    pub fn add_slide(&self, mut slide: Slide) -> StudioResult<Slide> {
        let mut scene = lock(&self.scene);
        if scene.project.slide(&slide.id).is_some() {
            return Err(duplicate("slide", &slide.id));
        }
        validate_layer_ids(&slide)?;
        slide.sanitize();
        scene.selected.get_or_insert_with(|| slide.id.clone());
        scene.project.slides.push(slide.clone());
        scene.publish_selection();
        scene.publish_items();
        Ok(slide)
    }

    pub fn delete_slide(&self, slide_id: &str) -> StudioResult<()> {
        let mut scene = lock(&self.scene);
        let index = scene
            .project
            .slides
            .iter()
            .position(|s| s.id == slide_id)
            .ok_or_else(|| missing("slide", slide_id))?;
        scene.project.slides.remove(index);
        if scene.pending_swap.as_deref() == Some(slide_id) {
            scene.pending_swap = None;
        }
        scene.prune_media();
        if scene.selected.as_deref() == Some(slide_id) {
            let replacement =
                index.saturating_sub(usize::from(index == scene.project.slides.len()));
            let selected = scene
                .project
                .slides
                .get(replacement)
                .map(|slide| slide.id.clone());
            scene.select_for_output(selected);
            scene.transition = None;
        }
        scene.publish_selection();
        scene.publish_items();
        Ok(())
    }

    pub fn update_transition(
        &self,
        slide_id: &str,
        mut transition: MagicMoveTransition,
    ) -> StudioResult<Slide> {
        let mut scene = lock(&self.scene);
        let slide = scene.slide_mut(slide_id)?;
        transition.sanitize();
        slide.transition = transition;
        let slide = slide.clone();
        if scene.selected.as_deref() == Some(slide_id) {
            scene.prepare_stinger(false, &slide.transition, false);
            scene.sync_browser();
        }
        Ok(slide)
    }

    pub fn add_layer(&self, slide_id: &str, mut layer: Layer) -> StudioResult<Layer> {
        let mut scene = lock(&self.scene);
        let slide = scene.slide_mut(slide_id)?;
        if slide.layers.iter().any(|value| value.id == layer.id) {
            return Err(duplicate("layer", &layer.id));
        }
        layer.validate_filter_ids().map_err(err)?;
        layer.sanitize();
        slide.layers.push(layer.clone());
        scene.publish_items();
        Ok(layer)
    }

    pub fn update_layer(&self, slide_id: &str, layer: Layer) -> StudioResult<()> {
        self.update_layer_and_get(slide_id, layer).map(drop)
    }

    pub fn update_layer_and_get(&self, slide_id: &str, mut layer: Layer) -> StudioResult<Layer> {
        let mut scene = lock(&self.scene);
        let existing = scene
            .slide_mut(slide_id)?
            .layers
            .iter_mut()
            .find(|value| value.id == layer.id)
            .ok_or_else(|| missing("layer", &layer.id))?;
        layer.validate_filter_ids().map_err(err)?;
        layer.sanitize();
        *existing = layer.clone();
        scene.prune_media();
        scene.publish_visibility(slide_id, &layer.id, layer.transform.visible);
        Ok(layer)
    }

    pub fn delete_layer(&self, slide_id: &str, layer_id: &str) -> StudioResult<()> {
        let mut scene = lock(&self.scene);
        let layers = &mut scene.slide_mut(slide_id)?.layers;
        let index = layers
            .iter()
            .position(|layer| layer.id == layer_id)
            .ok_or_else(|| missing("layer", layer_id))?;
        layers.remove(index);
        scene.prune_media();
        scene.publish_items();
        Ok(())
    }

    pub fn snap_layer_rect(&self, rect: Rect, vertical: bool, threshold: f32) -> SnapResult {
        let scene = lock(&self.scene);
        let canvas = scene.canvas(vertical);
        snap_rect_to_canvas(rect, canvas.0 as f32, canvas.1 as f32, threshold)
    }

    pub fn render_preview_frame(&self, vertical: bool) -> StudioResult<PreviewFrame> {
        self.render_monitor(vertical, false)
    }

    pub fn render_monitor(&self, vertical: bool, program: bool) -> StudioResult<PreviewFrame> {
        let (monitor, timing) = self.compose_monitor(vertical, program, !program)?;
        let MonitorFrame {
            frame,
            interpolating,
            privacy_masked,
            zoom_override,
        } = monitor;
        let jpeg = frame
            .encode_jpeg(if program { 80 } else { 75 })
            .map_err(err)?;
        let packet = PreviewFrame {
            data_url: format!("data:image/jpeg;base64,{}", STANDARD.encode(jpeg)),
            width: frame.width,
            height: frame.height,
            interpolating,
            privacy_masked,
            zoom_override,
        };
        self.finish_preview(timing);
        Ok(packet)
    }

    pub fn render_monitor_raw(&self, vertical: bool, program: bool) -> StudioResult<Vec<u8>> {
        let (monitor, timing) = self.compose_monitor(vertical, program, true)?;
        let packet = monitor.into_raw_packet()?;
        self.finish_preview(timing);
        Ok(packet)
    }

    // Both packet encoders finish after compose_monitor releases the scene.
    fn finish_preview(&self, timing: Option<PreviewTiming>) {
        let (Some(profile), Some(timing)) = (&self.preview_profile, timing) else {
            return;
        };
        let line = lock(profile).record(timing, Instant::now());
        if let Some(line) = line {
            Self::log_preview(&line);
        }
    }

    pub(crate) fn log_preview(line: &str) {
        use std::io::Write;
        let _ = writeln!(std::io::stderr(), "{line}");
        if let Some(path) = std::env::var_os("FLAT_STREAM_PREVIEW_PROFILE_LOG") {
            if let Ok(mut file) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
            {
                let _ = writeln!(file, "{line}");
            }
        }
    }

    fn compose_monitor(
        &self,
        vertical: bool,
        program: bool,
        scaled: bool,
    ) -> StudioResult<(MonitorFrame, Option<PreviewTiming>)> {
        let start = self.preview_profile.as_ref().map(|_| Instant::now());
        let mut scene = lock(&self.scene);
        let mut timing = start.map(|start| PreviewTiming {
            start,
            lock_wait: start.elapsed(),
            capture: Duration::ZERO,
            packet_start: start,
            renderer: "",
        });
        // Injected CPU feeds render at the project's logical resolution so
        // monitor samples do not depend on the desktop dual-output preset.
        let full_size = if self.game_driver.is_some() && !vertical {
            (scene.project.canvas_width, scene.project.canvas_height)
        } else {
            scene.monitor_canvas(vertical)
        };
        let size = if scaled {
            preview_render_size(full_size)
        } else {
            full_size
        };
        let (frame, interpolating) = if size == full_size && timing.is_none() {
            if program {
                scene.render_program(size)?
            } else {
                scene.render(size)?
            }
        } else {
            let effect_scale = if size == full_size {
                1.0
            } else {
                (size.0 as f32 / full_size.0 as f32).min(size.1 as f32 / full_size.1 as f32)
            };
            scene.render_monitor_scaled(size, program, effect_scale, timing.as_mut())?
        };
        let monitor = MonitorFrame {
            frame,
            interpolating,
            privacy_masked: scene.os_privacy_masked && scene.project.privacy_guard.enabled,
            zoom_override: scene
                .os_smart_zoom_override
                .filter(|_| scene.project.smart_zoom.enabled),
        };
        if let Some(t) = &mut timing {
            t.renderer = scene.renderer.backend_kind().as_str();
            t.packet_start = Instant::now();
        }
        Ok((monitor, timing))
    }

    pub fn list_video_targets(&self) -> Vec<flat_capture::VideoCaptureTarget> {
        let (exclude, epoch) = {
            let scene = lock(&self.scene);
            (scene.output.texture_name(), scene.project_epoch)
        };
        let targets = flat_capture::devices::list_video_targets_excluding(exclude);
        lock(&self.scene).retry_video(epoch, &targets);
        let mut specs = lock(&self.video_specs);
        *specs = Some(
            targets.iter().map(|target| target.source_spec.clone()).collect(),
        );
        targets
    }

    pub(crate) fn video_specs(&self) -> Vec<String> {
        lock(&self.video_specs)
            .get_or_insert_with(|| {
                flat_capture::list_video_targets()
                    .into_iter()
                    .map(|target| target.source_spec)
                    .collect()
            })
            .clone()
    }

    pub fn list_audio_targets(&self) -> Vec<AudioCaptureTarget> {
        let epoch = lock(&self.scene).project_epoch;
        let targets = discover_audio_targets();
        lock(&self.scene).retry_audio(epoch, &targets);
        targets
    }

    pub fn get_audio_state(&self) -> Vec<AudioSourceConfig> {
        lock(&self.scene).project.audio_sources.clone()
    }

    pub fn set_audio_source_muted(&self, id: &str, muted: Option<bool>) -> StudioResult<bool> {
        let mut scene = lock(&self.scene);
        scene.set_mute(id, muted)
    }

    pub fn update_audio_source(
        &self,
        mut source: AudioSourceConfig,
    ) -> StudioResult<AudioSourceConfig> {
        let mut scene = lock(&self.scene);
        let index = scene
            .project
            .audio_sources
            .iter()
            .position(|existing| existing.id == source.id)
            .ok_or_else(|| missing("audio source", &source.id))?;
        source.sanitize();
        let id = &source.id;
        let previous = &scene.project.audio_sources[index];
        let rebind = previous.kind != source.kind || previous.device_spec != source.device_spec;
        let mixer_source = scene
            .mixer
            .source_mut(id)
            .ok_or_else(|| missing("audio source", id))?;
        mixer_source.config = source.clone();
        if source.muted || rebind {
            mixer_source.reset_processing();
        }
        scene.mixer.reconcile_plugins();
        if rebind {
            let input = scene.audio_input(&source);
            scene.audio_sources.insert(id.clone(), input);
        }
        let old = std::mem::replace(&mut scene.project.audio_sources[index], source.clone());
        scene.obs.audio_change(&source, old.muted, old.gain_db);
        Ok(source)
    }

    pub fn add_audio_source(
        &self,
        mut source: AudioSourceConfig,
    ) -> StudioResult<AudioSourceConfig> {
        let mut scene = lock(&self.scene);
        source.sanitize();
        if source.id.starts_with(GUEST_SOURCE_PREFIX) {
            return Err("Reserved guest source id".into());
        }
        scene.mixer.add_source(source.clone()).map_err(err)?;
        let input = scene.audio_input(&source);
        scene.audio_sources.insert(source.id.clone(), input);
        scene.project.audio_sources.push(source.clone());
        Ok(source)
    }

    pub fn remove_audio_source(&self, source_id: &str) -> StudioResult<()> {
        let mut scene = lock(&self.scene);
        if source_id.starts_with(GUEST_SOURCE_PREFIX) {
            return Err("Reserved guest source id".into());
        }
        if !scene.mixer.remove_source(source_id) {
            return Err(missing("audio source", source_id));
        }
        scene.audio_sources.remove(source_id);
        scene
            .project
            .audio_sources
            .retain(|source| source.id != source_id);
        Ok(())
    }

    pub fn poll_audio_meters(&self) -> StudioResult<AudioMeters> {
        let mut scene = lock(&self.scene);
        if !scene.output.capturing() && scene.whisper_tap.is_none() {
            let frames = scene.mixer.sample_rate() / 50;
            scene.mix(frames as usize)?;
        }
        let mixer = &scene.mixer;
        Ok(AudioMeters {
            sources: mixer
                .source_ids()
                .into_iter()
                .filter_map(|id| mixer.source_meter(&id).map(|meter| (id, meter)))
                .collect(),
            monitor: mixer.bus_meter(AudioBus::Monitor),
            stream: mixer.bus_meter(AudioBus::Stream),
            record: mixer.bus_meter(AudioBus::Record),
        })
    }

    pub fn start_whisper_subtitles(&self, config: WhisperConfig) -> StudioResult<WhisperStatus> {
        let mut status = lock(&self.whisper).start(config, Arc::clone(&self.scene))?;
        status.live_subtitle = lock(&self.scene).subtitle.to_live_state();
        Ok(status)
    }

    pub fn stop_whisper_subtitles(&self) -> WhisperStatus {
        let mut status = lock(&self.whisper).stop();
        status.live_subtitle = lock(&self.scene).subtitle.to_live_state();
        status
    }

    pub fn get_whisper_status(&self) -> WhisperStatus {
        let mut status = lock(&self.whisper).status();
        status.live_subtitle = lock(&self.scene).subtitle.to_live_state();
        status
    }

    pub fn connect_chat(&self, config: ChatConnectConfig) -> StudioResult<ChatStatus> {
        lock(&self.chat).connect(config, Arc::clone(&self.scene))
    }

    pub fn connect_chat_with_oauth(
        &self,
        oauth: &Arc<crate::oauth::OAuthManager>,
        provider: crate::oauth::OAuthProvider,
    ) -> StudioResult<ChatStatus> {
        use crate::{chat::ChatPlatform, oauth::OAuthProvider};
        let (generation, target) = oauth.account(provider)?;
        let config = ChatConnectConfig {
            platform: match provider {
                OAuthProvider::Twitch => ChatPlatform::Twitch,
                OAuthProvider::Youtube => ChatPlatform::YouTube,
            },
            target,
            api_key: None,
            endpoint_override: oauth.chat_endpoint(),
        };
        lock(&self.chat).connect_oauth(config, self.scene.clone(), oauth.clone(), generation)
    }

    pub fn chat_status(&self) -> ChatStatus {
        self.get_chat_status()
    }

    pub fn disconnect_chat(&self) -> ChatStatus {
        lock(&self.chat).disconnect()
    }

    pub fn get_chat_status(&self) -> ChatStatus {
        lock(&self.chat).status()
    }

    pub fn push_keystroke(&self, text: String) {
        let mut scene = lock(&self.scene);
        scene.keystroke = (scene.project.keystroke_overlay.enabled && !text.trim().is_empty())
            .then(|| (text.chars().take(64).collect(), Instant::now()));
    }

    pub fn add_comment(&self, comment: CommentItem) -> StudioResult<CommentItem> {
        lock(&self.scene).add_comment(comment)
    }

    pub fn simulate_comment(&self) -> CommentItem {
        let mut scene = lock(&self.scene);
        loop {
            scene.next_id += 1;
            let mut comment = CommentItem::new(
                format!("simulated-{}", scene.next_id),
                "Demo viewer",
                "Hello from the studio!",
            );
            comment.platform = "demo".into();
            if let Ok(comment) = scene.add_comment(comment) {
                return comment;
            }
        }
    }

    pub fn pin_comment(&self, comment_id: &str, pinned: bool) -> StudioResult<CommentItem> {
        let mut scene = lock(&self.scene);
        let comment = scene
            .project
            .comments
            .iter_mut()
            .find(|item| item.id == comment_id)
            .ok_or_else(|| missing("comment", comment_id))?;
        comment.pinned = pinned;
        Ok(comment.clone())
    }

    pub fn add_topic(&self, topic: TopicItem) -> StudioResult<TopicItem> {
        let mut scene = lock(&self.scene);
        if scene.project.topics.iter().any(|item| item.id == topic.id) {
            return Err(duplicate("topic", &topic.id));
        }
        scene.project.topics.push(topic.clone());
        Ok(topic)
    }

    pub fn toggle_topic(&self, topic_id: &str) -> StudioResult<Option<String>> {
        let mut scene = lock(&self.scene);
        let next = (scene.active_topic.as_deref() != Some(topic_id)).then_some(topic_id);
        scene.set_topic(next)
    }

    pub fn set_active_topic(&self, topic_id: Option<&str>) -> StudioResult<Option<String>> {
        lock(&self.scene).set_topic(topic_id)
    }

    pub fn add_highlight_marker(
        &self,
        mut marker: HighlightMarker,
    ) -> StudioResult<HighlightMarker> {
        let mut scene = lock(&self.scene);
        if scene
            .project
            .highlights
            .iter()
            .any(|item| item.id == marker.id)
        {
            return Err(duplicate("highlight", &marker.id));
        }
        if marker.timestamp_ms == 0 {
            marker.timestamp_ms = scene.started.elapsed().as_millis() as u64;
        }
        scene.output.mark(&marker.id);
        scene.project.highlights.push(marker.clone());
        Ok(marker)
    }

    pub fn push_subtitle(&self, subtitle: SubtitleEntry) -> SubtitleEntry {
        lock(&self.scene).push_subtitle(subtitle, epoch_ms())
    }

    pub fn set_subtitle_style(&self, style: flat_core::SubtitleStyle) -> StudioResult<flat_core::SubtitleStyle> {
        lock(&self.scene).project.subtitle_style = style;
        Ok(style)
    }

    pub fn clear_subtitle(&self) {
        let mut scene = lock(&self.scene);
        scene.end_subtitle_cue(epoch_ms());
        scene.subtitle = SubtitleDisplay::Cleared;
    }

    pub fn toggle_subtitle_overlay(&self, enabled: Option<bool>) -> bool {
        let mut scene = lock(&self.scene);
        scene.subtitle_overlay = enabled.unwrap_or(!scene.subtitle_overlay);
        scene.subtitle_overlay
    }

    pub fn update_dual_canvas(&self, mut config: DualCanvasConfig) -> DualCanvasConfig {
        config.sanitize();
        lock(&self.scene).project.dual_canvas = config.clone();
        config
    }

    // Call before publishing the output, without holding the scene lock.
    pub(crate) fn start_output_privacy_monitor(&self) {
        if !lock(&self.scene).project.privacy_guard.enabled {
            return;
        }
        match self.os_monitor.try_lock() {
            Ok(mut monitor) => monitor.start_for_privacy_guard(),
            Err(TryLockError::Poisoned(error)) => error.into_inner().start_for_privacy_guard(),
            Err(TryLockError::WouldBlock) => {
                // A concurrent monitor command must not delay output startup.
                let monitor = self.os_monitor.clone();
                let _ = thread::Builder::new()
                    .name("os-monitor-start".into())
                    .spawn(move || lock(&monitor).start_for_privacy_guard());
            }
        }
    }

    // Only change the gain target. Keep capture, DSP history and live sinks running.
    pub fn set_loudness_target(&self, target: Option<f32>) {
        let mut scene = lock(&self.scene);
        scene.project.output.loudness_target_lufs = flat_core::sanitize_loudness_target(target);
        scene.mixer.set_loudness_target(target);
    }

    pub fn update_output_config(&self, mut config: OutputConfig) -> StudioResult<OutputConfig> {
        let _worker = lock(&self.worker);
        let mut scene = lock(&self.scene);
        scene.require_idle()?;
        config.sanitize();
        let stream = OutputPipeline::config(&config)?;
        OutputPipeline::config(&config.effective_recording_config())?;
        crate::multistream::validate_destinations(
            &stream,
            config.rtmp_url.as_deref(),
            &scene.project.stream_targets,
        )?;
        config.record_enabled = false;
        config.stream_enabled = false;
        let sources = scene.project.audio_sources.clone();
        scene.configure_audio(&config, &sources, true)?;
        scene.project.output = config.clone();
        scene.sync_browser();
        Ok(config)
    }
}

fn subtitle_text(entry: &SubtitleEntry) -> String {
    match entry.translation.as_deref().filter(|t| !t.trim().is_empty()) {
        Some(translation) => format!("{}\n{translation}", entry.text),
        None => entry.text.clone(),
    }
}

impl StudioState {
    pub(crate) fn set_mute(&mut self, id: &str, muted: Option<bool>) -> StudioResult<bool> {
        let StudioState { project, mixer, .. } = self;
        let source = project
            .audio_sources
            .iter_mut()
            .find(|source| source.id == id)
            .ok_or_else(|| missing("audio source", id))?;
        let channel = mixer
            .source_mut(id)
            .ok_or_else(|| missing("audio source", id))?;
        let previous = source.muted;
        let value = muted.unwrap_or(!previous);
        source.muted = value;
        channel.config.muted = value;
        if value {
            channel.reset_processing();
        }
        self.obs.audio_change(source, previous, source.gain_db);
        Ok(value)
    }

    // Keep the visible base (including its playback positions) on interruption.
    // Rendering itself must still receive the incoming slide as its second input.
    fn outgoing(&mut self, program: bool) -> Slide {
        let (sampled, _) = if program {
            self.sample_program()
        } else {
            self.sample_slide()
        };
        let slot = if program { &mut self.program_transition } else { &mut self.transition };
        if let Some(t) = slot {
            let timing = t.timing.as_ref().unwrap_or(&sampled.transition);
            if timing.kind == TransitionKind::Stinger && t.sampled_ms < timing.stinger_cut_ms() {
                let media = if !program && self.studio_mode {
                    &mut self.preview_media
                } else {
                    &mut self.media_sources
                };
                *media = std::mem::take(&mut t.outgoing_media);
                return t.from.clone();
            }
        }
        sampled
    }

    pub(crate) fn select(&mut self, slide_id: &str) -> StudioResult<Slide> {
        let target = self
            .project
            .slide(slide_id)
            .cloned()
            .ok_or_else(|| missing("slide", slide_id))?;
        self.pending_swap = None;
        if self.selected.as_deref() != Some(slide_id) {
            let from = self.outgoing(false);
            let animate = self.selected.is_some()
                && !target.transition.is_instant()
                && !browser_source::switch_bindings_only(&from, &target);
            self.transition = animate.then(|| Transition {
                visual: None,
                cue: None,
                sampled_ms: 0,
                timing: None,
                outgoing_media: if target.transition.kind.is_default() {
                    HashMap::new()
                } else if self.studio_mode {
                    std::mem::take(&mut self.preview_media)
                } else {
                    std::mem::take(&mut self.media_sources)
                },
                from,
                started: self.assets.now(),
            });
            self.prepare_stinger(false, &target.transition, true);
            self.select_for_output(Some(slide_id.into()));
            if self.transition.is_none() {
                self.prune_media();
            }
        }
        Ok(target)
    }

    pub(crate) fn take_program(
        &mut self,
        duration_ms: Option<u32>,
        easing: Option<Easing>,
        kind: Option<TransitionKind>,
        swap: bool,
    ) -> StudioModeState {
        if !self.studio_mode {
            return self.mode_state();
        }
        let Some(target) = self.selected_slide().cloned() else {
            return self.mode_state();
        };
        let mut timing = target.transition.clone();
        if let Some(ms) = duration_ms {
            timing.duration_ms = u64::from(ms);
        }
        timing.easing = easing.unwrap_or(timing.easing);
        timing.kind = kind.unwrap_or(timing.kind);
        timing.sanitize();
        self.pending_swap = None;
        // A second take starts at the frame currently on air.
        self.program_transition =
            (!timing.is_instant() && self.program_slide.is_some()).then(|| Transition {
                visual: None,
                cue: None,
                sampled_ms: 0,
                from: self.outgoing(true),
                outgoing_media: if timing.kind.is_default() {
                    HashMap::new()
                } else {
                    std::mem::take(&mut self.media_sources)
                },
                timing: Some(timing),
                started: self.assets.now(),
            });
        self.prepare_stinger(true, &target.transition, true);
        if self
            .program_slide
            .as_ref()
            .is_some_and(|s| s.id != target.id)
        {
            self.note_scene_switch();
        }
        if swap {
            self.pending_swap = self
                .program_slide
                .as_ref()
                .filter(|slide| slide.id != target.id)
                .map(|slide| slide.id.clone());
        }
        self.program_slide = Some(target);
        self.publish_selection();
        self.mode_state()
    }

    pub(crate) fn mix_for_whisper(&mut self) -> StudioResult<()> {
        if !self.output.active() {
            self.mix((self.mixer.sample_rate() / 10) as usize)?;
        }
        Ok(())
    }

    pub(crate) fn push_whisper(&mut self, mut entry: SubtitleEntry, confirmed_at_ms: u64) {
        loop {
            self.next_id += 1;
            entry.id = format!("whisper-{}", self.next_id);
            if !self.project.subtitles.iter().any(|s| s.id == entry.id) {
                break;
            }
        }
        self.push_subtitle(entry, confirmed_at_ms);
    }

    fn end_subtitle_cue(&mut self, at_ms: u64) {
        if !matches!(self.subtitle, SubtitleDisplay::Live(_)) {
            return;
        }
        if let Some(last) = self.subtitle_history.back_mut() {
            last.end_ms = last.end_ms.min(at_ms.max(last.start_ms.saturating_add(1)));
        }
    }

    pub(crate) fn push_subtitle(
        &mut self,
        mut subtitle: SubtitleEntry,
        confirmed_at_ms: u64,
    ) -> SubtitleEntry {
        subtitle.sanitize();
        self.end_subtitle_cue(confirmed_at_ms);
        let text = subtitle_text(&subtitle);
        if !text.trim().is_empty() {
            if self.subtitle_history.len() == SUBTITLE_HISTORY_CAPACITY {
                self.subtitle_history.pop_front();
            }
            self.subtitle_history.push_back(SubtitleCue {
                start_ms: confirmed_at_ms,
                end_ms: confirmed_at_ms.saturating_add(SUBTITLE_DISPLAY_MS),
                text,
            });
        }
        if let Some(existing) = self
            .project
            .subtitles
            .iter_mut()
            .find(|item| item.id == subtitle.id)
        {
            *existing = subtitle.clone();
        } else {
            self.project.subtitles.push(subtitle.clone());
        }
        self.subtitle = SubtitleDisplay::Live(subtitle.clone());
        subtitle
    }

    fn replace_project(&mut self, mut project: Project) -> StudioResult<()> {
        self.require_idle()?;
        validate_slides(&project.slides)?;
        self.configure_audio(&project.output, &project.audio_sources, false)?;
        self.guests.clear();
        self.guest_mix.clear();
        self.selected = project.slides.first().map(|slide| slide.id.clone());
        self.transition = None;
        self.program_slide = project.slides.first().filter(|_| self.studio_mode).cloned();
        self.program_transition = None;
        self.pending_swap = None;
        self.preview_media.clear();
        self.media_sources.clear();
        self.stills = stills::ImageCache::default();
        self.guest_frames.clear();
        self.video_sources.clear();
        self.active_topic = None;
        self.subtitle_overlay = true;
        self.subtitle_history.clear();
        self.subtitle = project
            .subtitles
            .last()
            .cloned()
            .map_or(SubtitleDisplay::Slide, SubtitleDisplay::Live);
        project.output.record_enabled = false;
        project.output.stream_enabled = false;
        self.keystroke = None;
        self.detector = Default::default();
        self.recent_chat.clear();
        self.last_scene_switch_ms = None;
        self.output.reset_idle();
        self.game.cancel();
        self.project_epoch += 1;
        let old = std::mem::replace(&mut self.project, project);
        self.publish_selection();
        let sources: HashMap<_, _> = old.audio_sources.iter().map(|s| (&s.id, s)).collect();
        for source in &self.project.audio_sources {
            if let Some(previous) = sources.get(&source.id) {
                self.obs
                    .audio_change(source, previous.muted, previous.gain_db);
            }
        }
        self.publish_items();
        Ok(())
    }

    fn require_idle(&self) -> StudioResult<()> {
        if self.output.active() {
            return Err(
                "Stop recording, streaming, virtual camera and replay before changing the project or output format".into(),
            );
        }
        Ok(())
    }

    fn configure_audio(
        &mut self,
        output: &OutputConfig,
        sources: &[AudioSourceConfig],
        preserve_guests: bool,
    ) -> StudioResult<()> {
        let mut mixer = AudioMixer::new(output.audio_sample_rate, output.audio_channels);
        mixer.set_loudness_target(output.loudness_target_lufs);
        let mut inputs = HashMap::new();
        for source in sources {
            mixer.stage_source(source.clone()).map_err(err)?;
            inputs.insert(
                source.id.clone(),
                AudioInput::new(&self.capture_devices, source, mixer.sample_rate(), mixer.channels()),
            );
        }
        if preserve_guests {
            self.rebuild_guests(&mut mixer)?;
        }
        if let Some(tap) = &mut self.whisper_tap {
            tap.reset();
        }
        self.soundboard = Default::default();
        mixer.adopt_plugin_host(&mut self.mixer, preserve_guests);
        self.mixer = mixer;
        self.audio_sources = inputs;
        Ok(())
    }

    fn retry_video(&mut self, epoch: u64, targets: &[flat_capture::VideoCaptureTarget]) {
        if epoch != self.project_epoch { return; }
        // Reopen lazily on the next render, after the failed child has been dropped.
        self.video_sources.retain(|(kind, id), input| {
            let Some(selector) = id.strip_prefix("dshow:video=") else { return true };
            !(*kind == VideoKind::Camera
                && targets.iter().any(|t| {
                    t.source_spec == *id
                        || t.alternative_name.as_deref() == Some(selector)
                        || t.name == selector
                })
                && input.failed())
        });
    }

    fn retry_audio(&mut self, epoch: u64, targets: &[AudioCaptureTarget]) {
        if epoch != self.project_epoch { return; }
        for source in &self.project.audio_sources {
            let spec = source.device_spec.as_deref().unwrap_or(&source.id);
            let Some(selector) = spec.strip_prefix("dshow:audio=") else { continue };
            if targets.iter().any(|t| {
                t.device_spec == spec
                    || t.alternative_name.as_deref() == Some(selector)
                    || t.name == selector
            })
                && self.audio_sources.get(&source.id).is_some_and(AudioInput::failed)
            {
                let input = self.audio_input(source);
                self.audio_sources.insert(source.id.clone(), input);
            }
        }
    }

    fn audio_input(&self, source: &AudioSourceConfig) -> AudioInput {
        AudioInput::new(
            &self.capture_devices,
            source,
            self.mixer.sample_rate(),
            self.mixer.channels(),
        )
    }

    pub(crate) fn capture_status(&self) -> CaptureStatus {
        let mut status = CaptureStatus {
            audio: self.audio_sources.iter().map(|(id, input)| (id.clone(), input.mode())).collect(),
            ..CaptureStatus::default()
        };
        for (id, input) in self.preview_media.iter().chain(&self.media_sources) {
            status.media.insert(id.clone(), input.mode());
        }
        for ((kind, id), input) in &self.video_sources {
            match kind {
                VideoKind::Screen => status.screen.insert(id.clone(), input.mode()),
                VideoKind::Camera => status.camera.insert(id.clone(), input.mode()),
                VideoKind::Window => status.window.insert(id.clone(), input.mode()),
            };
        }
        status
    }

    fn monitor_canvas(&self, vertical: bool) -> (u32, u32) {
        let project = &self.project;
        let logical = (project.canvas_width, project.canvas_height);
        // Avoid upscaling a custom canvas to the untouched landscape preset
        // when the project and its output already agree on a smaller size.
        if !vertical
            && project.dual_canvas.landscape == flat_core::CanvasSpec::landscape_16_9()
            && logical == (project.output.width, project.output.height)
            && logical.0 <= project.dual_canvas.landscape.width
            && logical.1 <= project.dual_canvas.landscape.height
        {
            return logical;
        }
        self.canvas(vertical)
    }

    fn canvas(&self, vertical: bool) -> (u32, u32) {
        let dual = &self.project.dual_canvas;
        let spec = if vertical {
            &dual.portrait
        } else {
            &dual.landscape
        };
        (spec.width, spec.height)
    }

    fn slide_mut(&mut self, id: &str) -> StudioResult<&mut Slide> {
        self.project
            .slide_mut(id)
            .ok_or_else(|| missing("slide", id))
    }

    pub(crate) fn selected_slide(&self) -> Option<&Slide> {
        self.selected.as_deref().and_then(|id| self.project.slide(id))
    }

    pub(crate) fn program(&self) -> Option<&Slide> {
        if self.studio_mode {
            self.program_slide.as_ref()
        } else {
            self.selected_slide()
        }
    }

    pub(crate) fn finish_due_swap(&mut self) -> Option<String> {
        if self.program_transition.as_ref().is_some_and(|t| {
            t.timing.as_ref().is_some_and(|timing| t.elapsed(self.assets.now()) >= timing.duration_ms)
        }) {
            self.program_transition = None;
        }
        self.finish_swap()
    }

    fn mode_state(&mut self) -> StudioModeState {
        StudioModeState {
            enabled: self.studio_mode,
            selected_slide_id: self.finish_due_swap(),
            program_slide_id: self.program_slide.as_ref().map(|s| s.id.clone()).unwrap_or_default(),
            program_slide: self.program_slide.clone(),
            transitioning: self.program_transition.is_some(),
        }
    }

    fn sample_program(&mut self) -> (Slide, bool) {
        let sample = Self::sample(self.program_slide.as_ref(), &mut self.program_transition, self.assets.now());
        self.finish_swap();
        sample
    }

    fn finish_swap(&mut self) -> Option<String> {
        if self.program_transition.is_some() {
            return None;
        }
        let id = self.pending_swap.take()?;
        self.project.slide(&id)?;
        self.select_for_output(Some(id.clone()));
        self.transition = None;
        self.prune_media();
        self.publish_selection();
        Some(id)
    }

    fn sample_slide(&mut self) -> (Slide, bool) {
        let slide = self.selected.as_deref().and_then(|id| self.project.slide(id));
        Self::sample(slide, &mut self.transition, self.assets.now())
    }

    fn sample(slide: Option<&Slide>, transition: &mut Option<Transition>, now: Instant) -> (Slide, bool) {
        let Some(slide) = slide else {
            return (Slide::new("", ""), false);
        };
        if let Some(frame) = transition.as_mut().and_then(|t| t.sample(slide, now)) {
            return (frame, true);
        }
        *transition = None;
        (slide.clone(), false)
    }

    fn prune_media(&mut self) {
        self.game.reconcile(&self.project);
        let slide = self.selected.as_deref().and_then(|id| self.project.slide(id));
        let inputs = if self.studio_mode { &mut self.preview_media } else { &mut self.media_sources };
        Self::retain_media(inputs, slide);
    }

    fn retain_media(inputs: &mut HashMap<String, MediaInput>, slide: Option<&Slide>) {
        inputs.retain(|id, input| {
            slide.is_some_and(|s| s.layers.iter().any(|layer| {
                layer.id == *id && layer.transform.visible && matches!(&layer.kind,
                    LayerKind::Media { path, looping, playing: true, .. }
                    if *path == input.path && *looping == input.looping)
            }))
        });
    }

    pub(crate) fn render(&mut self, size: (u32, u32)) -> StudioResult<(Frame, bool)> {
        self.render_monitor_scaled(size, false, 1.0, None)
    }

    pub(crate) fn render_program(&mut self, size: (u32, u32)) -> StudioResult<(Frame, bool)> {
        self.render_monitor_scaled(size, true, 1.0, None)
    }

    fn render_monitor_scaled(
        &mut self,
        size: (u32, u32),
        program: bool,
        effect_scale: f32,
        timing: Option<&mut PreviewTiming>,
    ) -> StudioResult<(Frame, bool)> {
        let sample = if program && self.studio_mode {
            self.sample_program()
        } else {
            self.sample_slide()
        };
        self.render_transition(size, sample, program, effect_scale, timing)
    }

    fn render_transition(
        &mut self,
        size: (u32, u32),
        sample: (Slide, bool),
        program: bool,
        effect_scale: f32,
        mut profile: Option<&mut PreviewTiming>,
    ) -> StudioResult<(Frame, bool)> {
        let slot = if self.studio_mode && program {
            &mut self.program_transition
        } else {
            &mut self.transition
        };
        let Some(t) = slot.as_mut() else {
            return self.render_sample(size, sample, !program, false, effect_scale, profile);
        };
        let timing = t.timing.as_ref().unwrap_or(&sample.0.transition);
        if timing.kind.is_default() {
            return self.render_sample(size, sample, !program, false, effect_scale, profile);
        }
        let elapsed = t.sampled_ms;
        let (kind, color) = (timing.kind, timing.fade_color.unwrap_or_default());
        let (duration, cut) = (timing.duration_ms, timing.stinger_cut_ms());
        let progress = timing.progress(elapsed);
        let overlay = t.overlay(&mut self.assets, &sample.0.transition, elapsed);
        let from = t.from.clone();
        let (from, _) = self.render_sample(
            size,
            (from, true),
            !program,
            true,
            effect_scale,
            profile.as_deref_mut(),
        )?;
        let (to, _) = self.render_sample(size, sample, !program, false, effect_scale, profile)?;
        let frame = if kind == TransitionKind::Stinger {
            flat_render::composite_stinger_transition(
                &from, &to, elapsed as f64 / duration as f64, duration, cut, overlay.as_deref(),
            )
        } else {
            flat_render::composite_transition(&from, &to, progress, kind, color)
        };
        Ok((frame, true))
    }

    fn render_sample(
        &mut self,
        size: (u32, u32),
        (mut slide, interpolating): (Slide, bool),
        monitor_preview: bool,
        outgoing: bool,
        effect_scale: f32,
        timing: Option<&mut PreviewTiming>,
    ) -> StudioResult<(Frame, bool)> {
        self.add_overlays(&mut slide);
        let (frames, comment) = self.capture_sample(&mut slide, monitor_preview, outgoing, timing)?;
        let project = &self.project;
        let canvas = (project.canvas_width, project.canvas_height);
        let mut frame = self
            .renderer
            .render_with_widgets(
                &slide,
                canvas,
                size,
                project.dual_canvas.auto_reframe,
                &frames,
                flat_render::WidgetSnapshot::new(comment.as_ref()).with_subtitle_style(project.subtitle_style),
            )
            .map_err(err)?;
        let zoom = self.os_smart_zoom_override.as_ref()
            .filter(|_| project.smart_zoom.enabled)
            .unwrap_or(&project.smart_zoom);
        flat_render::apply_smart_zoom(&mut frame, zoom);
        if let Some((text, start)) = &self.keystroke {
            let elapsed = start.elapsed().as_millis() as u64;
            let cfg = &project.keystroke_overlay;
            if elapsed >= u64::from(cfg.fade_ms) {
                self.keystroke = None;
            } else {
                flat_render::renderer::draw_scaled_keystroke_hud_at(
                    &mut frame, text, cfg, elapsed, effect_scale,
                );
            }
        }
        if self.os_privacy_masked && project.privacy_guard.enabled {
            flat_render::renderer::apply_scaled_privacy_blur(
                &mut frame,
                project.privacy_guard.blur_strength.into(),
                effect_scale,
            );
        }
        Ok((frame, interpolating))
    }

    fn capture_sample(
        &mut self,
        slide: &mut Slide,
        monitor_preview: bool,
        outgoing: bool,
        timing: Option<&mut PreviewTiming>,
    ) -> StudioResult<(HashMap<String, Frame>, Option<CommentItem>)> {
        let preview = self.studio_mode && monitor_preview;

        let capture_start = timing.as_ref().map(|_| Instant::now());
        let from = if self.studio_mode && !preview {
            &self.program_transition
        } else {
            &self.transition
        };
        let mut frames = HashMap::new();
        let magic = from.as_ref().filter(|t| !outgoing &&
            t.timing.as_ref().unwrap_or(&slide.transition).kind.is_default());
        let progress = magic.map_or(1.0, |t| {
            t.timing.as_ref().unwrap_or(&slide.transition).progress(t.sampled_ms)
        });
        self.browser.capture(slide, magic.map(|t| &t.from), progress, &mut frames);
        let managed = self.game.sample(slide, from.as_ref().map(|t| &t.from));
        // The outgoing scene can have different sources with identical layer IDs.
        let media = if outgoing {
            let transition = if self.studio_mode && !preview {
                &mut self.program_transition
            } else {
                &mut self.transition
            };
            &mut transition.as_mut().ok_or("Missing outgoing scene")?.outgoing_media
        } else if preview {
            &mut self.preview_media
        } else {
            &mut self.media_sources
        };

        // During a transition the sampled slide can still contain outgoing media.
        Self::retain_media(media, Some(slide));
        self.guest_frames.retain(|_, (at, _)| at.elapsed() <= guest::GUEST_FRAME_STALE);
        let mut bindings = Vec::new();
        for layer in slide.layers.iter_mut().filter(|layer| layer.transform.visible) {
            let (kind, source_id) = match &mut layer.kind {
                LayerKind::Image { path } => {
                    if let Some(frame) = self.stills.frame(path) {
                        frames.insert(layer.id.clone(), frame);
                    }
                    continue;
                }
                LayerKind::Guest { room_id, .. } => {
                    if let Some((_, frame)) = self.guest_frames.get(room_id) {
                        frames.insert(layer.id.clone(), frame.clone());
                    }
                    continue;
                }
                LayerKind::Media { path, playing: true, looping, .. } if !path.is_empty() => {
                    let input = media.entry(layer.id.clone())
                        .or_insert_with(|| MediaInput::new(&self.capture_devices, path, *looping));
                    if let Some(frame) = input.frame() {
                        frames.insert(layer.id.clone(), frame);
                    }
                    continue;
                }
                LayerKind::Screen { source_id } => (VideoKind::Screen, source_id),
                LayerKind::Camera { device_id } => (VideoKind::Camera, device_id),
                LayerKind::Window { source_id, .. } => (VideoKind::Window, source_id),
                _ => continue,
            };
            if let Some(sample) = &managed {
                if kind == VideoKind::Window && sample.matches(&layer.id, source_id) {
                    *source_id = sample.key.clone();
                    if let Some(frame) = &sample.frame {
                        frames.entry(sample.key.clone()).or_insert_with(|| frame.as_ref().clone());
                    }
                    continue;
                }
            }
            // The renderer indexes frames by string. Namespace the IDs in this sampled slide
            // so a screen and a camera can use the same project source ID independently.
            let frame_id = format!("{kind:?}:{source_id}");
            let id = std::mem::replace(source_id, frame_id.clone());
            if kind == VideoKind::Window
                && !id.starts_with("window:")
                && !capture::native_window_id(&id)
                && !matches!(id.as_str(), "screen-0" | "camera-0" | "color-bars")
            {
                continue;
            }
            bindings.push(((kind, id), frame_id));
        }
        // Keep the process and its latest frame while any project layer references it.
        // Include sampled bindings for sources still drawing from a transition snapshot.
        let mut referenced: HashSet<_> = bindings
            .iter()
            .map(|((kind, id), _)| (*kind, id.as_str()))
            .collect();
        referenced.extend(self.project.slides.iter()
            .chain(&self.program_slide)
            .chain(self.program_transition.iter().map(|t| &t.from))
            .flat_map(|slide| {
            slide.layers.iter().filter_map(|layer| match &layer.kind {
                LayerKind::Screen { source_id } => Some((VideoKind::Screen, source_id.as_str())),
                LayerKind::Camera { device_id } => Some((VideoKind::Camera, device_id.as_str())),
                LayerKind::Window { source_id, .. } => Some((VideoKind::Window, source_id.as_str())),
                _ => None,
            })
        }));
        self.video_sources
            .retain(|(kind, id), _| referenced.contains(&(*kind, id.as_str())));
        for (key, frame_id) in bindings {
            if let std::collections::hash_map::Entry::Vacant(frame) = frames.entry(frame_id) {
                let input = self.video_sources.entry(key).or_insert_with_key(|(kind, id)| {
                    VideoInput::new(&self.capture_devices, *kind, id)
                });
                frame.insert(input.frame().map_err(err)?);
            }
        }
        if let (Some(t), Some(start)) = (timing, capture_start) {
            t.capture += start.elapsed();
        }
        let project = &self.project;

        let sample = (monitor_preview && project.comments.is_empty() && slide.layers.iter().any(|l|
            matches!(l.kind, LayerKind::Widget { widget_kind: flat_core::WidgetKind::ChatAlert, .. })
        )).then(|| CommentItem::new("", "視聴者（見本）", "配信楽しみにしています！"));
        Ok((frames, project.comments.last().cloned().or(sample)))
    }

    #[cfg(windows)]
    pub(crate) fn surface_sample(&mut self, program: bool, vertical: bool) -> StudioResult<SurfaceSample> {
        if self.renderer.backend_kind() != flat_render::RendererBackendKind::Wgpu {
            return Err("software renderer".into());
        }
        // Effects applied to CPU pixels after composition must never be bypassed.
        if self.os_privacy_masked && self.project.privacy_guard.enabled ||
            self.keystroke.as_ref().is_some_and(|(_, start)| start.elapsed().as_millis()
                < u128::from(self.project.keystroke_overlay.fade_ms)) {
            return Err("CPU post-processing".into());
        }
        let (mut slide, transitioning) = if program && self.studio_mode {
            self.sample_program()
        } else {
            self.sample_slide()
        };
        let slot = if program && self.studio_mode { &self.program_transition } else { &self.transition };
        if transitioning && !slot.as_ref().and_then(|t| t.timing.as_ref()).unwrap_or(&slide.transition).kind.is_default() {
            return Err("CPU transition".into());
        }
        // WebView redraws comments and Classic captions using system fonts.
        let subtitle_style = self.project.subtitle_style;
        if !subtitle_style.is_default() {
            self.add_overlays(&mut slide);
        }
        slide.layers.retain(|l| match l.kind {
            LayerKind::CommentPin { .. } => false,
            LayerKind::SubtitleOverlay { .. } => !subtitle_style.is_default(),
            _ => true,
        });
        let (frames, comment) = self.capture_sample(&mut slide, !program, false, None)?;
        Ok(SurfaceSample {
            subtitle_style,
            slide, frames, comment,
            source: (self.project.canvas_width, self.project.canvas_height),
            target: preview_render_size(self.monitor_canvas(vertical)),
            cover: self.project.dual_canvas.auto_reframe,
            zoom: self.os_smart_zoom_override.filter(|_| self.project.smart_zoom.enabled)
                .unwrap_or(self.project.smart_zoom),
        })
    }

    fn add_overlays(&self, slide: &mut Slide) {
        let (width, height) = (
            self.project.canvas_width as f32,
            self.project.canvas_height as f32,
        );
        let overlay_z = slide
            .layers
            .iter()
            .filter(|layer| {
                layer.transform.visible
                    && (layer.transform.blur_radius > 0.0
                        || layer.group_id.as_deref() == Some("privacy"))
            })
            .map(|layer| layer.transform.z_index.saturating_sub(1))
            .fold(1_000, i32::min);
        let mut overlays = Vec::new();
        let mut placed_comments = std::collections::HashSet::new();
        for layer in &mut slide.layers {
            if let LayerKind::CommentPin {
                comment_id,
                author,
                message,
            } = &mut layer.kind
            {
                placed_comments.insert(comment_id.as_str());
                if let Some(comment) = self
                    .project
                    .comments
                    .iter()
                    .find(|item| item.id == *comment_id)
                {
                    layer.transform.visible &= comment.pinned;
                    author.clone_from(&comment.author);
                    message.clone_from(&comment.message);
                }
            }
        }
        let unplaced = self
            .project
            .comments
            .iter()
            .filter(|item| item.pinned && !placed_comments.contains(item.id.as_str()));
        for (index, comment) in unplaced.enumerate() {
            let kind = LayerKind::CommentPin {
                comment_id: comment.id.clone(),
                author: comment.author.clone(),
                message: comment.message.clone(),
            };
            let y = height * (0.72 - index as f32 * 0.09);
            if y < 0.0 {
                break;
            }
            overlays.push(overlay_layer(
                &comment.id,
                kind,
                (width * 0.30, y, width * 0.40, height * 0.08),
                overlay_z,
            ));
        }

        let mut has_subtitle_layer = false;
        let live = match &self.subtitle {
            SubtitleDisplay::Live(subtitle) => {
                let text = subtitle_text(subtitle);
                Some((subtitle.id.as_str(), text, &subtitle.language))
            }
            _ => None,
        };
        for layer in &mut slide.layers {
            if let LayerKind::SubtitleOverlay { text, language } = &mut layer.kind {
                layer.transform.visible &=
                    self.subtitle_overlay && !matches!(self.subtitle, SubtitleDisplay::Cleared);
                if let Some((_, live_text, live_language)) = &live {
                    text.clone_from(live_text);
                    language.clone_from(live_language);
                    layer.transform.visible &= !text.trim().is_empty();
                }
                // 非表示・空テキスト・cleared でも「配置済み」。しないとフォールバックが SECRET を出す
                has_subtitle_layer = true;
            }
        }
        if let Some((id, text, language)) = live.filter(|(_, text, _)| {
            self.subtitle_overlay && !has_subtitle_layer && !text.trim().is_empty()
        }) {
            let kind = LayerKind::SubtitleOverlay {
                text,
                language: language.clone(),
            };
            overlays.push(overlay_layer(
                id,
                kind,
                (width * 0.27, height * 0.84, width * 0.46, height * 0.10),
                overlay_z,
            ));
        }
        // With a stable z sort, even a mask at i32::MIN draws over the overlays.
        slide.layers.splice(..0, overlays);
    }

    pub(crate) fn mix(&mut self, frames: usize) -> StudioResult<BusOutputs> {
        self.mix_tracks(frames, 0).map(|(buses, _)| buses)
    }

    pub(crate) fn mix_tracks(
        &mut self,
        frames: usize,
        mask: u8,
    ) -> StudioResult<(BusOutputs, Vec<Vec<f32>>)> {
        self.prune_guests(GUEST_AUDIO_STALE);
        let mut inputs = self
            .audio_sources
            .iter_mut()
            .map(|(id, source)| Ok((id.clone(), source.samples(&self.capture_devices, frames).map_err(err)?)))
            .collect::<StudioResult<HashMap<_, _>>>()?;
        for (room, (source, _)) in &mut self.guests {
            inputs.insert(format!("{GUEST_SOURCE_PREFIX}{room}"), source.read_samples(frames).map_err(err)?);
        }
        let entries: Vec<_> = inputs
            .iter()
            .map(|(id, pcm)| (id.as_str(), pcm.as_slice()))
            .collect();
        self.enqueue_stinger();
        let pcm = self.browser_inputs(frames);
        let browser: Vec<_> = pcm.iter().map(|(routing, samples)| flat_audio::BrowserBusInput {
            routing: *routing, samples,
        }).collect();
        let (mut buses, mut tracks) = self
            .mixer
            .mix_with_browser_audio(&entries, mask, &mut self.soundboard, frames, &browser)
            .map_err(err)?;
        let samples = frames * self.mixer.channels() as usize;
        for bus in AudioBus::ALL {
            buses.bus_mut(bus).resize(samples, 0.0);
        }
        if let Some(tap) = &mut self.whisper_tap {
            let mic = self
                .project
                .audio_sources
                .iter()
                .find(|source| source.kind == flat_core::AudioSourceKind::Microphone);
            let audio = match mic {
                Some(source) if source.muted => None,
                Some(source) => inputs.get(&source.id).map(Vec::as_slice),
                None => Some(buses.bus(AudioBus::Stream)),
            };
            tap.feed(
                audio,
                samples,
                self.mixer.sample_rate(),
                self.mixer.channels(),
                self.started.elapsed().as_millis() as u64,
            );
        }
        for track in &mut tracks {
            track.resize(samples, 0.0);
        }
        Ok((buses, tracks))
    }

    fn note_scene_switch(&mut self) {
        self.last_scene_switch_ms = Some(self.started.elapsed().as_millis() as u64);
    }

    fn select_for_output(&mut self, selected: Option<String>) {
        if !self.studio_mode && self.selected != selected {
            self.note_scene_switch();
        }
        self.pending_swap = None;
        self.selected = selected;
    }

    pub(crate) fn detect_highlight(&mut self, peak_db: f32) {
        let now = self.started.elapsed().as_millis() as u64;
        let Some(trigger) = self.detector.evaluate_composite(
            now,
            peak_db,
            &self.recent_chat,
            self.last_scene_switch_ms,
            &self.project.auto_highlight,
        ) else {
            return;
        };
        let id = loop {
            self.next_id += 1;
            let id = format!("auto-{}", self.next_id);
            if !self.project.highlights.iter().any(|marker| marker.id == id) {
                break id;
            }
        };
        let label = match trigger {
            flat_core::HighlightTrigger::AudioPeak => "Audio peak",
            flat_core::HighlightTrigger::ChatSurge => "Chat surge",
            flat_core::HighlightTrigger::Combined => "盛り上がり（複合検知）",
        };
        self.output.mark(&id);
        self.project.highlights.push(HighlightMarker {
            id,
            timestamp_ms: now,
            label: label.into(),
            duration_ms: 0,
        });
    }

    pub(crate) fn add_comment(&mut self, mut comment: CommentItem) -> StudioResult<CommentItem> {
        if self
            .project
            .comments
            .iter()
            .any(|item| item.id == comment.id)
        {
            return Err(duplicate("comment", &comment.id));
        }
        if comment.timestamp_ms == 0 {
            comment.timestamp_ms = self.started.elapsed().as_millis() as u64;
        }
        // Arrival times share the detector clock even when a provider sends epoch timestamps.
        if self.recent_chat.len() == 300 {
            self.recent_chat.remove(0);
        }
        self.recent_chat
            .push(self.started.elapsed().as_millis() as u64);
        self.project.comments.push(comment.clone());
        Ok(comment)
    }

    fn set_topic(&mut self, topic_id: Option<&str>) -> StudioResult<Option<String>> {
        if let Some(id) = topic_id {
            if !self.project.topics.iter().any(|item| item.id == id) {
                return Err(missing("topic", id));
            }
        }
        self.active_topic = topic_id.map(str::to_owned);
        Ok(self.active_topic.clone())
    }
}

fn validate_slides(slides: &[Slide]) -> StudioResult<()> {
    let mut ids = HashSet::new();
    for slide in slides {
        if !ids.insert(&slide.id) {
            return Err(duplicate("slide", &slide.id));
        }
        validate_layer_ids(slide)?;
    }
    Ok(())
}

fn validate_layer_ids(slide: &Slide) -> StudioResult<()> {
    let mut ids = std::collections::HashSet::new();
    for layer in &slide.layers {
        if !ids.insert(&layer.id) {
            return Err(duplicate("layer", &layer.id));
        }
        layer.validate_filter_ids().map_err(err)?;
    }
    Ok(())
}

fn overlay_layer(id: &str, kind: LayerKind, rect: (f32, f32, f32, f32), z_index: i32) -> Layer {
    let mut transform = Transform::new(rect.0, rect.1, rect.2, rect.3);
    transform.z_index = z_index;
    Layer::new(id, id, kind).with_transform(transform)
}

pub(crate) fn missing(kind: &str, id: &str) -> String {
    format!("Unknown {kind} '{id}'")
}

fn duplicate(kind: &str, id: &str) -> String {
    format!("Duplicate {kind} '{id}'")
}

#[cfg(test)]
mod tests;

#[cfg(test)]
#[test]
fn preview_and_program_composite_the_selected_transition() {
    let engine = StudioEngine::new();
    let mut a = Slide::new("a", "A");
    a.background = "#ff0000".into();
    a.transition.kind = TransitionKind::Cut;
    let mut b = Slide::new("b", "B");
    b.background = "#0000ff".into();
    b.transition = MagicMoveTransition {
        kind: TransitionKind::SlideLeft,
        ..MagicMoveTransition::new(60_000, Easing::Linear)
    };
    engine.replace_slides(vec![a, b], "a").unwrap();
    engine.set_studio_mode(true);
    engine.select_slide("b").unwrap();
    assert!(engine.transition_to_program(None, None).transitioning);
    {
        let mut scene = lock(&engine.scene);
        let half = Instant::now() - std::time::Duration::from_secs(30);
        scene.transition.as_mut().unwrap().started = half;
        scene.program_transition.as_mut().unwrap().started = half;
        for (frame, active) in [scene.render((8, 4)).unwrap(), scene.render_program((8, 4)).unwrap()] {
            assert!(active);
            assert_eq!(frame.pixel(0, 0), Some([0, 0, 255, 255]));
            assert_eq!(frame.pixel(7, 0), Some([255, 0, 0, 255]));
        }
    }
    engine.select_slide("a").unwrap();
    assert!(!engine.transition_to_program(None, None).transitioning);
    assert!(!lock(&engine.scene).render((8, 4)).unwrap().1);

    let fixture: serde_json::Value =
        serde_json::from_str(include_str!("../../src/test/fixtures/transition-parity.json")).unwrap();
    let red = Frame::filled(8, 4, [255, 0, 0, 255]);
    let blue = Frame::filled(8, 4, [0, 0, 255, 255]);
    for name in fixture["samples"].as_object().unwrap().keys() {
        let kind = serde_json::from_value(name.clone().into()).unwrap();
        lock(&engine.scene).project.slides[1].transition.kind = kind;
        engine.select_slide("b").unwrap();
        assert!(engine.transition_to_program(None, None).transitioning);
        for seconds in [0, 15, 30, 45, 60] {
            let mut scene = lock(&engine.scene);
            let started = Instant::now() - std::time::Duration::from_secs(seconds);
            scene.transition.as_mut().unwrap().started = started;
            scene.program_transition.as_mut().unwrap().started = started;
            let p = seconds as f32 / 60.0;
            let expected = flat_render::composite_transition(&red, &blue, p, kind, [0; 3]);
            for (frame, active) in [scene.render((8, 4)).unwrap(), scene.render_program((8, 4)).unwrap()] {
                assert_eq!(active, seconds < 60);
                // Rendering can advance the linear clock by a few milliseconds.
                assert_eq!(frame.data.len(), expected.data.len());
                assert!(
                    frame.data.iter().zip(&expected.data).all(|(a, b)| a.abs_diff(*b) <= 1),
                    "{kind:?} at {p}"
                );
            }
        }
        engine.select_slide("a").unwrap();
        assert!(!engine.transition_to_program(None, None).transitioning);
    }
}

#[test]
fn chat_widget_sample_is_preview_only() {
    let engine = StudioEngine::new();
    let kind = serde_json::from_str(r#"{"kind":"widget","widget_kind":"chat_alert"}"#).unwrap();
    let layer = Layer::new("w", "widget", kind)
        .with_transform(Transform::new(300.0, 200.0, 1200.0, 480.0));
    let slide = Slide::new("s", "slide").with_layers(vec![layer]);
    engine.replace_slides(vec![slide], "s").unwrap();
    for studio_mode in [false, true] {
        engine.set_studio_mode(studio_mode);
        let mut scene = lock(&engine.scene);
        scene.project.comments.clear();
        let preview = scene.render((320, 180)).unwrap().0;
        let program = scene.render_program((320, 180)).unwrap().0;
        assert!(preview.data != program.data);
        scene.add_comment(CommentItem::new("1", "視聴者", "こんにちは")).unwrap();
        let live = scene.render_program((320, 180)).unwrap().0;
        assert!(live.data != program.data && live.data != preview.data);
        assert!(live.data == scene.render((320, 180)).unwrap().0.data);
    }
}

#[test]
fn preview_profile_averages_disjoint_phases_and_resets_each_second() {
    let mut profile = PreviewProfile::default();
    let origin = Instant::now();
    let sample = |ms| {
        let start = origin + Duration::from_millis(ms);
        PreviewTiming {
            start,
            lock_wait: Duration::from_millis(1),
            capture: Duration::from_millis(2),
            packet_start: start + Duration::from_millis(7),
            renderer: "wgpu",
        }
    };
    let end = |ms| origin + Duration::from_millis(ms);
    assert!(profile.record(sample(0), end(10)).is_none());
    let line = profile.record(sample(990), end(1000)).unwrap();
    assert_eq!(
        line,
        "preview renderer_kind=wgpu fps=2.00 scene_lock_ms=1.000 capture_ms=2.000 compose_ms=4.000 packet_ms=3.000"
    );
    assert!(profile.record(sample(1000), end(1010)).is_none());
    assert_eq!(profile.frames, 1);
}
