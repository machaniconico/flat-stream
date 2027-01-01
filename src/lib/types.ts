// crates/flat-core/src/model.rs と src-tauri の Serde 表現を写した型。
// Rust 側を変更したら必ずここも合わせる(src/test/contract.test.ts がコマンド名と引数を照合する)。

export interface CropRect {
  left: number;
  top: number;
  right: number;
  bottom: number;
}

export interface Transform {
  x: number;
  y: number;
  width: number;
  height: number;
  opacity: number;
  corner_radius: number;
  rotation: number;
  z_index: number;
  visible: boolean;
  locked: boolean;
  blur_radius: number;
  crop: CropRect;
}

export const widgetKinds = ["countdown", "stopwatch", "chat_alert"] as const;
export type WidgetKind = typeof widgetKinds[number];
export type Rgba = [number, number, number, number];
export interface Widget {
  kind: "widget";
  widget_kind: WidgetKind;
  label: string;
  duration_sec: number;
  running: boolean;
  started_at_ms?: number;
  elapsed_ms: number;
  accent_color: Rgba;
  bg_color: Rgba;
  text_color: Rgba;
}

export type LayerKind =
  | Widget
  | { kind: "screen"; source_id: string }
  | { kind: "window"; source_id: string; title: string }
  | { kind: "guest"; room_id: string; guest_name: string; invite_url: string; audio_enabled: boolean; muted: boolean }
  | { kind: "camera"; device_id: string }
  | { kind: "media"; path: string; looping: boolean; playing: boolean; volume: number; muted: boolean }
  | { kind: "browser"; url: string; width: number; height: number; css: string; fps: number;
      shutdown_when_hidden?: boolean; refresh_on_activate?: boolean; local_html?: boolean;
      audio_routing?: "disabled" | "monitor" | "stream" | "record" }
  | { kind: "image"; path: string }
  | { kind: "text"; text: string; font_family?: string; font_size: number; color: string }
  | { kind: "color_card"; color: string }
  | { kind: "comment_pin"; comment_id: string; author: string; message: string }
  | { kind: "subtitle_overlay"; text: string; language: string | null };

export type LayerKindName = LayerKind["kind"];

export const colorGradePresets = ["sepia", "mono", "vintage", "cinema", "warm", "cool"] as const;
export type ColorGradePreset = typeof colorGradePresets[number];

export type LayerFilterKind =
  | { type: "luma_key"; luma_min: number; luma_max: number; luma_min_smooth: number; luma_max_smooth: number }
  | { type: "color_key"; key_color: [number, number, number]; similarity: number; smoothness: number }
  | { type: "color_grade"; preset: ColorGradePreset; intensity: number }
  | { type: "scroll"; offset_x: number; offset_y: number }
  | { type: "vignette"; strength: number; softness: number }
  | { type: "background_removal"; mode: "transparent" | "blur" | "color"; strength: number;
      edge_feather: number; temporal_smoothing: number; background_blur: number; background_color: string }
  | { type: "chroma_key"; key_color: string; similarity: number; smoothness: number; spill: number }
  | { type: "color_correction"; brightness: number; contrast: number; saturation: number; gamma: number }
  | { type: "sharpen"; amount: number }
  | { type: "flip"; horizontal: boolean; vertical: boolean };

export interface LayerFilter {
  id: string;
  enabled: boolean;
  kind: LayerFilterKind;
}

export interface Layer {
  filters?: LayerFilter[];
  id: string;
  name: string;
  group_id: string | null;
  transform: Transform;
  kind: LayerKind;
}

export type Easing = "linear" | "ease_in_out" | "spring";

export const TRANSITION_KINDS = [
  "magic_move", "cut", "fade",
  "swipe_left", "swipe_right", "swipe_up", "swipe_down", "slide_left", "slide_right", "slide_up", "slide_down",
  "zoom_in", "zoom_out", "cross_zoom",
  "iris_open", "iris_close", "diamond_wipe", "clock_wipe", "barn_door_open", "barn_door_close", "diagonal_wipe", "blinds_horizontal", "blinds_vertical",
  "pixelate", "flash", "glitch",
  "stinger", "fade_to_color",
] as const;
export type TransitionKind = typeof TRANSITION_KINDS[number];
export const VIDEO_CODECS = ["h264", "h265", "av1", "vp9"] as const;
export type VideoCodec = typeof VIDEO_CODECS[number];
export const AUDIO_CODECS = ["aac", "opus", "flac", "alac", "pcm"] as const;
export type AudioCodec = typeof AUDIO_CODECS[number];

export interface StingerConfig {
  path: string;
  cut_point_ms: number;
  audio_enabled: boolean;
  audio_volume: number;
}

export interface MagicMoveTransition {
  stinger?: StingerConfig;
  kind?: TransitionKind;
  fade_color?: [number, number, number];
  duration_ms: number;
  easing: Easing;
}

export interface ObsWsStatus {
  running: boolean;
  port: number | null;
  address: string | null;
  authRequired: boolean;
  connections: number;
  identified: number;
  revision: number;
  lastError: string | null;
}

export interface ProgramTakeOptions {
  duration_ms?: number;
  easing?: Easing;
  kind?: TransitionKind;
  swap?: boolean;
}

export interface StudioModeState {
  enabled: boolean;
  selectedSlideId?: string | null;
  programSlideId: string;
  programSlide: Slide | null;
  transitioning: boolean;
}

export interface Slide {
  id: string;
  name: string;
  background: string;
  layers: Layer[];
  transition: MagicMoveTransition;
}

export type AudioSourceKind = "microphone" | "system_audio" | "application" | "virtual";
export type DspPreset = "off" | "talk" | "game" | "music";
export type BusName = "monitor" | "stream" | "record";
export type BusRouting = Record<BusName, boolean>;

export interface AudioPluginParamDescriptor {
  id: string;
  name: string;
  min: number;
  max: number;
  default_value: number;
  value: number;
  unit: string;
}
export type AudioPluginEditorMode = "floating" | "embedded";
export type AudioPluginEditorState =
  | { state: "closed" }
  | { state: "floating"; width: number; height: number }
  | { state: "embedded"; width: number; height: number }
  | { state: "unsupported" }
  | { state: "unavailable" };
export interface AudioPluginParamSnapshot {
  param: AudioPluginParamDescriptor;
  state_b64: string;
}

export type AudioPluginFormat = "vst3" | "clap" | "vst2";

export interface DiscoveredAudioPlugin {
  pluginId: string;
  name: string;
  format: Extract<AudioPluginFormat, "vst3" | "clap">;
}

export interface AudioPluginCatalog {
  available: boolean;
  scanned: boolean;
  truncated: boolean;
  plugins: DiscoveredAudioPlugin[];
}

export interface AudioPluginSlot {
  id: string;
  plugin_id: string;
  name: string;
  format: AudioPluginFormat;
  enabled: boolean;
  bypass_on_error: boolean;
  state_b64?: string;
}

export type AudioPluginSlotState =
  "disabled" | "unavailable" | "starting" | "active" |
  "bypassed_timeout" | "bypassed_crashed";
export type AudioPluginFailure =
  "host_unavailable" | "plugin_unavailable" | "capacity" | "timeout" |
  "crashed" | "protocol" | "ring" | "non_finite_output";
export type AudioPluginRecovery = "idle" | "scheduled" | "starting" | "cooldown" | "exhausted";
export interface AudioPluginSlotStatus {
  sourceId: string;
  slotId: string;
  state: AudioPluginSlotState;
  failure: AudioPluginFailure | null;
  recovery: AudioPluginRecovery;
  autoRestartAttempts: number;
  retryInMs: number | null;
  canRestart: boolean;
}
export interface AudioPluginHostStatus {
  available: boolean;
  slots: AudioPluginSlotStatus[];
}

export interface AudioSourceConfig {
  plugin_chain?: AudioPluginSlot[];
  record_tracks?: number;
  id: string;
  name: string;
  app_name: string | null;
  /** 検出した入力の指定。Rust は未指定なら項目ごと省く */
  device_spec?: string | null;
  kind: AudioSourceKind;
  gain_db: number;
  muted: boolean;
  buses: BusRouting;
  dsp_preset: DspPreset;
  ducking_enabled?: boolean;
  ducking_amount_db?: number;
  ducking_threshold_db?: number;
  noise_gate_db: number;
  /** Whole milliseconds of delay (0–2000). Omitted at zero. */
  sync_offset_ms?: number;
  balance?: number;
  mono_downmix?: boolean;
  pre_gain_db?: number;
  invert_polarity?: boolean;
  high_pass_hz?: number;
  low_pass_hz?: number;
  expander_threshold_db?: number;
  expander_ratio?: number;
  noise_suppression?: number;
  eq_low_db?: number;
  eq_mid_db?: number;
  eq_high_db?: number;
  limiter_enabled: boolean;
}

export interface CommentItem {
  id: string;
  author: string;
  message: string;
  platform: string;
  timestamp_ms: number;
  pinned: boolean;
}

export interface TopicItem {
  id: string;
  title: string;
  description: string;
  color: string;
}

export interface HighlightMarker {
  id: string;
  timestamp_ms: number;
  label: string;
  duration_ms: number;
}

export interface SubtitleEntry {
  id: string;
  start_ms: number;
  end_ms: number;
  text: string;
  language: string | null;
  translation: string | null;
  speaker?: string | null;
}

export interface CanvasSpec {
  width: number;
  height: number;
  fps: number;
  enabled: boolean;
}

export interface DualCanvasConfig {
  landscape: CanvasSpec;
  portrait: CanvasSpec;
  auto_reframe: boolean;
}

export type VideoEncoderKind =
  | "auto"
  | "x264"
  | "nvenc"
  | "amf"
  | "qsv"
  | "vaapi"
  | "video_toolbox";

export const RECORD_FORMATS = ["mp4", "fmp4", "mkv", "webm", "flv"] as const;
export type RecordFormat = (typeof RECORD_FORMATS)[number];
export function recordFormatExtension(format: RecordFormat): "mp4" | "mkv" | "webm" | "flv" {
  return format === "fmp4" ? "mp4" : format;
}
export const MAX_RECORD_SPLIT_MINUTES = 1440;
export const MAX_RECORD_SPLIT_SIZE_MB = 1_048_576;

export type PcPerformanceTier = "ultra" | "high" | "standard" | "light";
export type OptimizeGoal = "auto" | "game" | "talk" | "presentation" | "quality_2k" | "quality_4k";

export interface PcSpecs {
  os: string;
  cpuCores: number;
  totalMemoryMb: number;
  ffmpegAvailable: boolean;
  ffprobeAvailable: boolean;
  availableEncoders: string[];
  hardwareEncoder: string | null;
  tier: PcPerformanceTier;
}

export interface OutputOptimization {
  specs: PcSpecs;
  goal: OptimizeGoal;
  recommended: OutputConfig;
  summary: string;
  reasons: string[];
  warnings: string[];
}

export const RATE_CONTROL_MODES = ["cbr", "vbr", "cqp"] as const;
export type RateControlMode = typeof RATE_CONTROL_MODES[number];

export const H264_PROFILES = ["high", "main", "baseline"] as const;
export const NVENC_MULTIPASS = ["disabled", "qres", "fullres"] as const;
export const COLOR_METADATA_MODES = ["auto", "bt709"] as const;
export type H264Profile = typeof H264_PROFILES[number];
export type NvencMultipass = typeof NVENC_MULTIPASS[number];
export type ColorMetadataMode = typeof COLOR_METADATA_MODES[number];

export interface OutputQualityTuning {
  h264_profile?: H264Profile;
  b_frames?: number;
  nvenc_multipass?: NvencMultipass;
  nvenc_lookahead?: number;
  nvenc_spatial_aq?: boolean;
  nvenc_temporal_aq?: boolean;
  color_metadata?: ColorMetadataMode;
  output_width?: number;
  output_height?: number;
}

export interface RecordingEncoderConfig extends OutputQualityTuning {
  encoder?: VideoEncoderKind;
  video_codec?: VideoCodec;
  audio_codec?: AudioCodec;
  encoder_preset?: string;
  rate_control?: RateControlMode;
  video_bitrate_kbps?: number;
  max_bitrate_kbps?: number;
  bufsize_kbps?: number;
  crf_or_qp?: number;
  audio_bitrate_kbps?: number;
  keyframe_interval_secs?: number;
}

export interface OutputConfig extends OutputQualityTuning {
  enhanced_rtmp?: boolean;
  dynamic_bitrate?: boolean;
  dynamic_bitrate_min_kbps?: number;
  rate_control?: RateControlMode;
  max_bitrate_kbps?: number;
  bufsize_kbps?: number;
  crf_or_qp?: number;
  recording_encoder?: RecordingEncoderConfig;
  video_codec?: VideoCodec;
  audio_codec?: AudioCodec;
  loudness_target_lufs?: number;
  record_audio_tracks?: number;
  record_format: RecordFormat;
  auto_remux_mp4?: boolean;
  split_minutes?: number;
  split_size_mb?: number;
  keyframe_interval_secs: number;
  replay_buffer_seconds: number;
  encoder_preset: string;
  width: number;
  height: number;
  fps: number;
  video_bitrate_kbps: number;
  audio_bitrate_kbps: number;
  audio_sample_rate: number;
  audio_channels: number;
  encoder: VideoEncoderKind;
  record_enabled: boolean;
  stream_enabled: boolean;
  record_path: string;
  rtmp_url: string | null;
}

export interface SmartZoomConfig {
  enabled: boolean;
  scale: number;
  focus_x: number;
  focus_y: number;
  smoothing: number;
}

export interface KeystrokeOverlayConfig {
  enabled: boolean;
  position: "bottom_left" | "bottom_center" | "bottom_right";
  font_size: number;
  fade_ms: number;
}

export interface AutoHighlightConfig {
  enabled: boolean;
  audio_peak_db: number;
  chat_rate_per_min: number;
  cooldown_sec: number;
}

export interface PrivacyGuardConfig {
  enabled: boolean;
  blur_notifications: boolean;
  sensitive_window_keywords: string[];
  blur_strength: number;
}

export type DirectorConfig = Required<Pick<Project, "smart_zoom" | "keystroke_overlay" | "auto_highlight" | "privacy_guard">>;
export interface Keystroke { text: string; timestamp: number }

export type SoundPadKind =
  | { type: "chime" | "applause" | "drumroll" | "alert" }
  | { type: "file"; path: string };

export interface SoundPad {
  id: string;
  name: string;
  kind: SoundPadKind;
  gain_db: number;
  routing: BusRouting;
}

export type MacroStep =
  | { type: "switch_slide"; slide_id: string }
  | { type: "set_layer_visible"; layer_id: string; visible: boolean }
  | { type: "set_audio_mute"; channel_id: string; muted: boolean }
  | { type: "play_sound"; pad_id: string }
  | { type: "delay"; ms: number };

export interface StudioMacro {
  id: string;
  name: string;
  steps: MacroStep[];
}

export const SUBTITLE_STYLES = ["classic", "outline", "youtube", "cinema"] as const;
export type SubtitleStyle = typeof SUBTITLE_STYLES[number];
export type SubtitleFormat = "srt" | "vtt";
export interface SubtitleExportResult {
  path: string;
  cueCount: number;
}
export interface WhisperModelInfo {
  id: string;
  label: string;
  fileName: string;
  sizeBytes: number;
  installed: boolean;
  modelPath: string | null;
  installedBytes: number | null;
  downloading: boolean;
  downloadedBytes: number;
  totalBytes: number | null;
}

export interface Project {
  subtitle_style?: SubtitleStyle;
  soundboard?: SoundPad[];
  macros?: StudioMacro[];
  stream_targets?: StreamTarget[];
  smart_zoom?: SmartZoomConfig;
  keystroke_overlay?: KeystrokeOverlayConfig;
  auto_highlight?: AutoHighlightConfig;
  privacy_guard?: PrivacyGuardConfig;
  name: string;
  canvas_width: number;
  canvas_height: number;
  slides: Slide[];
  audio_sources: AudioSourceConfig[];
  output: OutputConfig;
  dual_canvas: DualCanvasConfig;
  comments: CommentItem[];
  topics: TopicItem[];
  highlights: HighlightMarker[];
  subtitles: SubtitleEntry[];
}

export type PresetKind = "game_stream" | "talk_camera" | "tech_presentation";

export interface Rect {
  x: number;
  y: number;
  width: number;
  height: number;
}

export interface SnapResult extends Rect {
  snapped_x: boolean;
  snapped_y: boolean;
  guide_x: number | null;
  guide_y: number | null;
}

export interface MeterReading {
  rms_db: number;
  peak_db: number;
}

export interface AudioMeters {
  sources: Record<string, MeterReading>;
  monitor: MeterReading;
  stream: MeterReading;
  record: MeterReading;
}

/** PreviewFrame は Rust 側で camelCase */
export interface PreviewFrame {
  privacyMasked?: boolean;
  zoomOverride?: SmartZoomConfig | null;
  dataUrl: string;
  width: number;
  height: number;
  interpolating: boolean;
}

export type StreamPlatform = "youtube" | "youtube_shorts" | "twitch" | "tiktok" | "kick"
  | "niconico" | "twitcasting" | "x" | "facebook" | "bilibili" | "custom";
export type StreamOrientation = "landscape" | "portrait";
export interface StreamTarget {
  id: string; platform: StreamPlatform; name: string; url_base: string;
  orientation: StreamOrientation; enabled: boolean; video_bitrate_kbps?: number;
}
export interface StreamTargetRequest {
  id: string; platform: StreamPlatform; name: string; orientation: StreamOrientation; enabled: boolean;
  // stream_key is the transient Bearer token on tagged WHIP destinations.
  url_base?: string; stream_key?: string; url?: string; video_bitrate_kbps?: number;
}
export type OutputErrorCode = "connection_failed" | "all_targets_failed" | "render_failed" | "encoder_failed" | "stop_unconfirmed" | "output_error";

interface OutputMeasurements {
  rtt_ms?: number | null;
  packet_loss_pct?: number | null;
  render_dropped_frames?: number | null;
  encode_dropped_frames?: number | null;
  network_dropped_frames?: number | null;
  actual_fps?: number | null;
  actual_bitrate_kbps?: number | null;
}

export interface StreamTargetStatus extends OutputMeasurements {
  retry_available?: boolean;
  last_error_code?: OutputErrorCode | null;
  effective_video_bitrate_kbps?: number;
  adjusting?: boolean;
  id: string; name: string; platform: StreamPlatform; orientation: StreamOrientation;
  endpoint: string; width: number; height: number; video_bitrate_kbps: number;
  live: boolean; frames_written: number; dropped_frames: number; elapsed_ms: number;
  last_error: string | null;
  reconnecting?: boolean;
  reconnect_attempts?: number;
  next_retry_in_ms?: number | null;
}

export interface RecordingFileResult {
  path: string;
  remux_path?: string;
  warning?: string;
}

export interface OutputStats extends OutputMeasurements {
  recording_files?: RecordingFileResult[];
  warning?: string;
  video_frames: number;
  audio_blocks: number;
  video_bytes: number;
  audio_bytes: number;
  bytes_written: number;
  dropped_frames: number;
  started_at_ms: number;
  elapsed_ms: number;
  live: boolean;
}

export type CaptureMode = "live" | "virtual" | "fallback";

export type VideoTargetKind = "screen" | "window" | "camera";

export interface VideoCaptureTarget {
  ambiguous?: boolean;
  id: string;
  name: string;
  kind: VideoTargetKind;
  sourceSpec: string;
  width?: number | null;
  height?: number | null;
}

export interface CaptureStatus {
  window: Record<string, CaptureMode>;
  media: Record<string, CaptureMode>;
  screen: Record<string, CaptureMode>;
  camera: Record<string, CaptureMode>;
  audio: Record<string, CaptureMode>;
}

/** OutputStatus / SystemCapabilities は Rust 側で camelCase */
export interface OutputStatus {
  reconnecting?: boolean;
  reconnectAttempts?: number;
  nextRetryInMs?: number | null;
  retryAvailable?: boolean;
  singleStreamLive?: boolean;
  streamingErrorCode?: OutputErrorCode | null;
  recordingErrorCode?: OutputErrorCode | null;
  effectiveVideoBitrateKbps?: number;
  streamingAdjusting?: boolean;
  textureShareLive?: boolean;
  textureShareName?: string | null;
  virtualCameraLive?: boolean;
  virtualCameraDevice?: string | null;
  recordingPaused: boolean;
  replayBufferActive: boolean;
  activeEncoder: VideoEncoderKind;
  recording: OutputStats;
  streaming: OutputStats;
  streamTargets?: StreamTargetStatus[];
  recordingError: string | null;
  recordingInterrupted?: boolean;
  streamingError: string | null;
  highlightSeconds: number;
  capture: CaptureStatus;
}

export interface TextureShareCapability {
  backend: "spout" | "syphon" | null;
  inputAvailable: boolean;
  outputAvailable: boolean;
  defaultName: string;
  setupHint: string | null;
}

export interface VirtualCameraCapability {
  backend: "v4l2" | "windowsSharedMemory" | "macOsCoreMediaIo";
  available: boolean;
  defaultDevice: string;
  detectedDevices: string[];
  setupHint: string | null;
}

export type RendererPreference = "auto" | "gpu" | "software";

export interface RendererStatus {
  preference: RendererPreference;
  backend: "wgpu" | "software";
  adapterName: string | null;
  adapterBackend: string | null;
  deviceType: "discrete" | "integrated" | "virtual" | "cpu" | "other" | null;
  fallbackReason: string | null;
  gpuErrorCount: number;
}

export interface NativeCaptureCapability {
  backend: "windowsGraphicsCapture" | "pipeWirePortal" | "screenCaptureKit" | null;
  available: boolean;
  screen: boolean;
  window: boolean;
  permission: "granted" | "denied" | "prompt" | "unknown";
  reason: string | null;
}

export interface NativeAudioCapability {
  backend: "wasapiProcessLoopback" | "pipeWire" | null;
  available: boolean;
  perApp: boolean;
  exclude: boolean;
  system: boolean;
  reason: string | null;
}

export type GameCaptureMode = "auto";
export type GameCaptureState = "idle" | "starting" | "hook_active" |
  "wgc_starting" | "wgc_fallback" | "unavailable";
export type GameCaptureReason = "unsupported_platform" | "wgc_unavailable" |
  "anti_cheat_guard" | "unsigned_hook" | "hook_timeout" | "hook_unavailable" |
  "process_exited";
export interface GameCaptureCapability {
  available: boolean;
  wgcAvailable: boolean;
  hookAvailable: boolean;
  defaultMode: GameCaptureMode;
  reason: GameCaptureReason | null;
}
// Legacy hosts may send an unrecognized reason. Never render the raw value.
export interface GameCaptureStatus<Reason extends string = string> {
  generation: number;
  mode: GameCaptureMode;
  state: GameCaptureState;
  reason: Reason | null;
}
export type GameGraphicsApi = "dx11" | "dx12" | "vulkan";
export interface GameCaptureDetailsV2 {
  schemaVersion: 2;
  supportedGraphicsApis: [] | ["dx11", "dx12", "vulkan"];
  vulkanLayer: "ready" | "missing" | "invalid" | "disabled" | "unsupported";
  status: GameCaptureStatus<GameCaptureReason>;
  frame: null | ({ graphicsApi: GameGraphicsApi } & (
    { colorSpace: "sdr_srgb"; toneMap: "none"; sdrWhiteNits: null } |
    { colorSpace: "hdr10_pq" | "hdr_scrgb_linear"; toneMap: "hdr_to_sdr"; sdrWhiteNits: number }
  ));
}
export interface GameCaptureStartRequest {
  slideId: string;
  layer: Layer;
  mode?: GameCaptureMode;
}

export interface SystemCapabilities {
  gameCaptureAvailable: boolean;
  vstHostAvailable?: boolean;
  whipAvailable?: boolean;
  backgroundRemoval?: { backend: string; model: boolean };
  availableEncoders: VideoEncoderKind[];
  encodersByCodec?: Partial<Record<VideoCodec, VideoEncoderKind[]>>;
  os: string;
  whisperCliAvailable: boolean;
  ffmpegAvailable: boolean;
  ffprobeAvailable: boolean;
  srtAvailable: boolean;
  recordingAvailable: boolean;
  streamingAvailable: boolean;
  videoSources: string[];
  audioBuses: string[];
  capture: CaptureStatus;
  renderer?: RendererStatus;
  nativeCapture?: NativeCaptureCapability;
  nativeAudio?: NativeAudioCapability;
}

export type PreflightSeverity = "pass" | "warn" | "fail";

export interface PreflightCheckItem {
  id: string;
  label: string;
  severity: PreflightSeverity;
  detail: string;
  hint: string | null;
}

export interface PreflightReport {
  overall: PreflightSeverity;
  passCount: number;
  warnCount: number;
  failCount: number;
  checks: PreflightCheckItem[];
}

export interface SubtitleCue {
  start_ms: number;
  end_ms: number;
  text: string;
}

export const DIGEST_LIMIT = 32;

export interface DigestExportFailure {
  markerId: string;
  reason: string;
}

export interface DigestExportResult {
  exported: ExportInfo[];
  failed: DigestExportFailure[];
}

export interface ExportInfo {
  path: string;
  orientation: "landscape" | "portrait";
  width: number;
  height: number;
  frame_count: number;
  duration_ms: number;
  stats: OutputStats;
  subtitleCount?: number;
  subtitlePath?: string | null;
}

/** chat.rs / whisper.rs は camelCase */
export type ChatPlatform = "twitch" | "youtube";

export interface ChatConnectConfig {
  platform: ChatPlatform;
  target: string;
  apiKey?: string | null;
  endpointOverride?: string | null;
}

export interface ChatStatus {
  connected: boolean;
  platform: ChatPlatform | null;
  target: string | null;
  receivedCount: number;
  lastError: string | null;
}

export type WhisperMode = "cli" | "server";

export type TranslationProvider = "off" | "open_ai_compatible" | "deep_l";

export interface TranslationConfig {
  provider: TranslationProvider;
  targetLanguage: string;
  endpointUrl?: string | null;
  model?: string | null;
  apiKey?: string | null;
  timeoutMs?: number;
}

export interface WhisperConfig {
  translation?: TranslationConfig | null;
  mode: WhisperMode;
  binaryPath?: string | null;
  modelPath?: string | null;
  serverUrl?: string | null;
  language: string;
  speaker?: string | null;
  segmentSeconds: number;
  vadThresholdDb: number;
}

export interface WhisperStatus {
  running: boolean;
  mode: WhisperMode | null;
  language: string;
  lastTranscript: string | null;
  lastTranslation?: string | null;
  translationError?: string | null;
  translationTargetLanguage?: string | null;
  segmentsProcessed: number;
  lastError: string | null;
  cliAvailable: boolean;
  /** engine の現在の字幕表示(正本)。Rust 側は #[serde(default)] で slide */
  liveSubtitle?: LiveSubtitleState;
}

/** whisper.rs の LiveSubtitleState(serde tag="state", lowercase) */
export type LiveSubtitleState =
  | { state: "slide" }
  | { state: "live"; entry: SubtitleEntry }
  | { state: "cleared" };

/** devices.rs は enum が snake_case(PipeWire は "pipe_wire")、struct が camelCase */
export type AudioTargetKind = "application" | "microphone" | "system_audio";
export type AudioBackendKind = "pulse" | "pipe_wire" | "wasapi" | "dshow" | "virtual";

export interface AudioCaptureTarget {
  ambiguous?: boolean;
  id: string;
  name: string;
  kind: AudioTargetKind;
  backend: AudioBackendKind;
  deviceSpec: string;
  appName: string | null;
  pid: number | null;
}

export interface ObsImportReport {
  imported_slides: number;
  imported_layers: number;
  warnings: string[];
  unsupported_sources: string[];
}

export interface ObsImportResult {
  project: Project;
  report: ObsImportReport;
}

export interface OsEventInput {
  foregroundTitle?: string | null;
  cursorNorm?: [number, number] | null;
  leftButtonDown?: boolean;
  timestampMs?: number;
}

export interface OsMonitorStatus {
  running: boolean;
  supported: boolean;
  privacyMasked: boolean;
  matchedKeyword: string | null;
  activeWindowLabel: string | null;
  smartZoomActive: boolean;
  smartZoomFocus: [number, number] | null;
  /** Browser preview renders the zoom itself. Native frames arrive already scaled. */
  smartZoomScale?: number;
  lastError: string | null;
}

export type UpdateStatus = "upToDate" | "updateAvailable";
export type UpdateIntegrity = "verified" | "unverified";
export type UpdateSource = "manifest" | "githubRelease";

export interface UpdateCheckResult {
  status: UpdateStatus;
  currentVersion: string;
  latestVersion: string;
  source: UpdateSource;
  integrity: UpdateIntegrity;
  installAllowed: boolean;
  notes: string | null;
  publishedAt: string | null;
  releaseUrl: string;
  target: string;
  prerelease: boolean;
}

export interface UpdateInstallPlan {
  version: string;
  target: string;
  downloadUrl: string;
  sha256: string | null;
  signature: string | null;
  integrity: "verified";
}

export interface SignalingStatus {
  running: boolean;
  port: number | null;
  address: string | null;
  allowLan: boolean;
  rooms: number;
  connections: number;
  lastError: string | null;
}
export interface SignalRoom {
  roomId: string;
  roomToken: string;
  transport: "local" | "relay";
  signalUrl: string;
  expiresAtMs: number;
}
export interface GuestAudioStatus {
  roomId: string;
  sourceId: string;
  bufferedMs: number;
  droppedFrames: number;
  underruns: number;
  muted: boolean;
}
export interface GuestMixSettings {
  muted: boolean;
  gainDb: number;
  buses: BusRouting;
  recordTracks: number;
}

export interface IceServerConfig { urls: string[]; username?: string; credential?: string }
export type GuestQuality = "standard" | "hd" | "fullhd";
export interface GuestInviteOptions { quality?: GuestQuality; cameraOnly?: boolean }

export interface CompanionStatus {
  running: boolean;
  port: number | null;
  address: string | null;
  allowLan: boolean;
  allowOutputControl: boolean;
  clientActive: boolean;
  revision: number;
  lastRecordingPath: string | null;
  lastError: string | null;
}

export interface CompanionAccess { url: string }

export type OAuthProvider = "youtube" | "twitch";
export type OAuthPhase = "disconnected" | "pending" | "connected" | "needsReauth";
export interface OAuthAccountStatus {
  provider: OAuthProvider;
  phase: OAuthPhase;
  clientId: string | null;
  clientSecretSet: boolean;
  redirectPort: number | null;
  accountId: string | null;
  accountName: string | null;
  scopes: string[];
  lastError: string | null;
}
export interface OAuthStatus {
  accounts: OAuthAccountStatus[];
  revision: number;
}
export interface OAuthClientRequest {
  provider: OAuthProvider;
  clientId: string;
  clientSecret?: string | null;
  redirectPort?: number | null;
}
export interface OAuthStreamChoice { id: string; title: string }
export interface OAuthStreamKey {
  provider: OAuthProvider;
  platform: StreamPlatform;
  urlBase: string;
  streamKey: string;
  streamId: string | null;
  title: string | null;
  alternatives: OAuthStreamChoice[];
}
