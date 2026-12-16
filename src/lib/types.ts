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

export type LayerKind =
  | { kind: "screen"; source_id: string }
  | { kind: "window"; source_id: string; title: string }
  | { kind: "camera"; device_id: string }
  | { kind: "image"; path: string }
  | { kind: "text"; text: string; font_size: number; color: string }
  | { kind: "color_card"; color: string }
  | { kind: "comment_pin"; comment_id: string; author: string; message: string }
  | { kind: "subtitle_overlay"; text: string; language: string | null };

export type LayerKindName = LayerKind["kind"];

export interface Layer {
  id: string;
  name: string;
  group_id: string | null;
  transform: Transform;
  kind: LayerKind;
}

export type Easing = "linear" | "ease_in_out" | "spring";

export interface MagicMoveTransition {
  duration_ms: number;
  easing: Easing;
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

export interface AudioSourceConfig {
  id: string;
  name: string;
  app_name: string | null;
  kind: AudioSourceKind;
  gain_db: number;
  muted: boolean;
  buses: BusRouting;
  dsp_preset: DspPreset;
  noise_gate_db: number;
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

export interface OutputConfig {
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

export interface Project {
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
  dataUrl: string;
  width: number;
  height: number;
  interpolating: boolean;
}

export interface OutputStats {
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

export interface CaptureStatus {
  screen: Record<string, CaptureMode>;
  camera: Record<string, CaptureMode>;
  audio: Record<string, CaptureMode>;
}

/** OutputStatus / SystemCapabilities は Rust 側で camelCase */
export interface OutputStatus {
  recording: OutputStats;
  streaming: OutputStats;
  recordingError: string | null;
  streamingError: string | null;
  highlightSeconds: number;
  capture: CaptureStatus;
}

export interface SystemCapabilities {
  os: string;
  ffmpegAvailable: boolean;
  ffprobeAvailable: boolean;
  recordingAvailable: boolean;
  streamingAvailable: boolean;
  videoSources: string[];
  audioBuses: string[];
  capture: CaptureStatus;
}

export interface ExportInfo {
  path: string;
  orientation: "landscape" | "portrait";
  width: number;
  height: number;
  frame_count: number;
  duration_ms: number;
  stats: OutputStats;
}
