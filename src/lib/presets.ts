// crates/flat-core/src/preset.rs の写し(ブラウザ単体実行用)。
import { defaultTransform } from "./scene";
import type {
  AudioSourceConfig,
  DirectorConfig,
  Easing,
  Layer,
  LayerKind,
  OutputConfig,
  OutputQualityTuning,
  PresetKind,
  Project,
  Slide,
  Transform,
} from "./types";

export const defaultDirector = (): DirectorConfig => ({
  smart_zoom: { enabled: false, scale: 2, focus_x: 0.5, focus_y: 0.5, smoothing: 0.2 },
  keystroke_overlay: { enabled: false, position: "bottom_center", font_size: 28, fade_ms: 1500 },
  privacy_guard: {
    enabled: false,
    blur_notifications: true,
    sensitive_window_keywords: ["1Password", "Bitwarden", ".env", "Keychain", "Stripe", "AWS"],
    blur_strength: 24,
  },
  auto_highlight: { enabled: false, audio_peak_db: -6, chat_rate_per_min: 12, cooldown_sec: 30 },
});

// Both profiles omit encoder defaults. Keep explicit zero and disabled multipass.
const qualityKeys = [
  "h264_profile", "b_frames", "nvenc_multipass", "nvenc_lookahead", "nvenc_spatial_aq",
  "nvenc_temporal_aq", "color_metadata", "output_width", "output_height",
] as const satisfies readonly (keyof OutputQualityTuning)[];

export function sparseQuality<T extends OutputQualityTuning>(profile: T, clear = false): T {
  const copy = { ...profile };
  for (const key of qualityKeys) {
    const value = copy[key];
    if (clear || value == null || value === false || value === "auto") delete copy[key];
  }
  return copy;
}

export function withoutStreamingOptions<T extends object>(profile: T): T {
  const copy: T & Partial<OutputConfig> = { ...profile };
  delete copy.enhanced_rtmp;
  delete copy.dynamic_bitrate;
  delete copy.dynamic_bitrate_min_kbps;
  return copy;
}

export const defaultRecordingEncoder = () => ({
  encoder: "auto",
  video_codec: "h264",
  audio_codec: "aac",
  encoder_preset: "veryfast",
  rate_control: "cbr",
  video_bitrate_kbps: 6000,
  audio_bitrate_kbps: 160,
  keyframe_interval_secs: 2,
} as const);

export const defaultOutput = (): OutputConfig => ({
  width: 1920,
  height: 1080,
  fps: 60,
  video_bitrate_kbps: 6000,
  audio_bitrate_kbps: 160,
  audio_sample_rate: 48000,
  audio_channels: 2,
  encoder: "auto",
  record_audio_tracks: 1,
  record_format: "mp4",
  encoder_preset: "veryfast",
  keyframe_interval_secs: 2,
  replay_buffer_seconds: 30,
  record_enabled: false,
  stream_enabled: false,
  record_path: "recording.mp4",
  rtmp_url: null,
});

export const defaultDualCanvas = () => ({
  landscape: { width: 1920, height: 1080, fps: 60, enabled: true },
  portrait: { width: 1080, height: 1920, fps: 60, enabled: true },
  auto_reframe: true,
});

export const defaultAudioSource = (
  patch: Partial<AudioSourceConfig> & Pick<AudioSourceConfig, "id" | "name">,
): AudioSourceConfig => ({
  record_tracks: 1,
  app_name: null,
  kind: "virtual",
  gain_db: 0,
  muted: false,
  buses: { monitor: true, stream: true, record: true },
  dsp_preset: "off",
  noise_gate_db: -50,
  limiter_enabled: true,
  ...patch,
});

export const emptyProject = (name = "Untitled"): Project => ({
  name,
  canvas_width: 1920,
  canvas_height: 1080,
  slides: [],
  audio_sources: [],
  ...defaultDirector(),
  output: defaultOutput(),
  dual_canvas: defaultDualCanvas(),
  comments: [],
  topics: [],
  highlights: [],
  subtitles: [],
});

const layer = (id: string, name: string, kind: LayerKind, transform: Partial<Transform>): Layer => ({
  id,
  name,
  group_id: null,
  kind,
  transform: defaultTransform(transform),
});

export const slide = (
  id: string,
  name: string,
  background: string,
  layers: Layer[],
  duration_ms = 450,
  easing: Easing = "ease_in_out",
): Slide => ({ id, name, background, layers, transition: { duration_ms, easing } });

const screen = (name: string, transform: Partial<Transform> = {}) =>
  layer("screen", name, { kind: "screen", source_id: "screen-0" }, transform);

const camera = (x: number, y: number, width: number, height: number) =>
  layer(
    "camera",
    "Camera",
    { kind: "camera", device_id: "camera-0" },
    { x, y, width, height, corner_radius: 24, z_index: 10 },
  );

const text = (
  id: string,
  name: string,
  value: string,
  font_size: number,
  color: string,
  transform: Partial<Transform>,
) => layer(id, name, { kind: "text", text: value, font_size, color }, transform);

export function starterProject(): Project {
  return {
    ...emptyProject("Flat Stream"),
    slides: [
      slide("scene-main", "メイン", "#0b0d12", []),
      slide("scene-standby", "待機中", "#0b0d12", []),
      slide("scene-ending", "エンディング", "#0b0d12", []),
    ],
    audio_sources: [
      defaultAudioSource({
        id: "mic",
        name: "Microphone",
        kind: "microphone",
        dsp_preset: "talk",
        noise_gate_db: -45,
      }),
      defaultAudioSource({
        id: "desktop-audio",
        name: "Desktop Audio",
        kind: "system_audio",
        dsp_preset: "game",
        noise_gate_db: -55,
      }),
    ],
  };
}

function gameStream(): Project {
  const pin = () =>
    layer(
      "comment-pin",
      "Pinned Comment",
      { kind: "comment_pin", comment_id: "comment-1", author: "Viewer", message: "Nice play!" },
      { x: 48, y: 48, width: 420, height: 120, corner_radius: 16, z_index: 20 },
    );
  const project = emptyProject("Game Stream");
  project.slides = [
    slide("game-main", "Gameplay", "#0b0d12", [
      screen("Game Screen"),
      camera(1440, 720, 420, 280),
      pin(),
      text("topic-bar", "Topic", "LIVE NOW", 40, "#ffffff", {
        x: 48,
        y: 960,
        width: 500,
        height: 72,
        z_index: 30,
      }),
    ]),
    slide(
      "game-focus",
      "Focus",
      "#0b0d12",
      [screen("Game Screen"), camera(640, 560, 640, 420), pin()],
      500,
      "spring",
    ),
  ];
  project.audio_sources = [
    defaultAudioSource({
      id: "mic",
      name: "Microphone",
      kind: "microphone",
      dsp_preset: "talk",
      noise_gate_db: -45,
    }),
    defaultAudioSource({
      id: "game-audio",
      name: "Game Audio",
      app_name: "game",
      kind: "application",
      dsp_preset: "game",
      noise_gate_db: -55,
    }),
  ];
  project.comments = [
    {
      id: "comment-1",
      author: "Viewer",
      message: "Nice play!",
      platform: "youtube",
      timestamp_ms: 12000,
      pinned: true,
    },
  ];
  return project;
}

function talkCamera(): Project {
  const backdrop = () => layer("backdrop", "Backdrop", { kind: "color_card", color: "#1d1a2b" }, {});
  const project = emptyProject("Talk Camera");
  project.slides = [
    slide("talk-main", "Talk", "#14110f", [
      backdrop(),
      camera(420, 140, 1080, 720),
      text("title", "Title", "TALK", 56, "#f6efe6", {
        x: 80,
        y: 80,
        width: 300,
        height: 80,
        z_index: 30,
      }),
      layer(
        "subtitle",
        "Subtitle",
        { kind: "subtitle_overlay", text: "Welcome to the stream", language: "ja" },
        { x: 260, y: 900, width: 1400, height: 110, z_index: 40 },
      ),
    ]),
    slide(
      "talk-wide",
      "Wide",
      "#14110f",
      [
        backdrop(),
        camera(160, 180, 760, 520),
        layer(
          "comment-pin",
          "Comment",
          { kind: "comment_pin", comment_id: "talk-1", author: "Chat", message: "Hello!" },
          { x: 1060, y: 240, width: 620, height: 180, corner_radius: 20, z_index: 25 },
        ),
      ],
      420,
    ),
  ];
  project.audio_sources = [
    defaultAudioSource({
      id: "mic",
      name: "Microphone",
      kind: "microphone",
      dsp_preset: "talk",
      noise_gate_db: -42,
    }),
  ];
  return project;
}

function techPresentation(): Project {
  const demo = () =>
    screen("Demo Screen", { x: 120, y: 120, width: 1680, height: 840, corner_radius: 18 });
  const heading = (value: string) =>
    text("heading", "Heading", value, 48, "#111111", {
      x: 120,
      y: 980,
      width: 700,
      height: 72,
      z_index: 20,
    });
  const project = emptyProject("Tech Presentation");
  project.slides = [
    slide("tech-intro", "Intro", "#f4f2ee", [
      demo(),
      heading("ARCHITECTURE"),
      layer(
        "subtitle",
        "Subtitle",
        { kind: "subtitle_overlay", text: "Flat scene graph explained", language: "en" },
        { x: 320, y: 900, width: 1280, height: 100, z_index: 30 },
      ),
    ]),
    slide("tech-detail", "Detail", "#f4f2ee", [demo(), heading("MAGIC MOVE")], 400, "linear"),
  ];
  project.audio_sources = [
    defaultAudioSource({
      id: "mic",
      name: "Microphone",
      kind: "microphone",
      dsp_preset: "talk",
      noise_gate_db: -48,
    }),
  ];
  project.topics = [
    {
      id: "topic-1",
      title: "Flat Scene Graph",
      description: "No nested scene hierarchy",
      color: "#2f6fed",
    },
  ];
  return project;
}

export function presetProject(kind: PresetKind): Project {
  if (kind === "talk_camera") return talkCamera();
  if (kind === "tech_presentation") return techPresentation();
  return gameStream();
}
