import { hasWhipScheme } from "./whipUrl";
import { buildDiagnosticBundle, EXPORT_FAILURE, safeOutputMessage } from "./diagnostics";
import { version } from "../../package.json";
import { validStreamUrl } from "./streamUrl";
export { validStreamUrl } from "./streamUrl";
import { platformGuides } from "./platformGuides";
// src-tauri/src/engine.rs + output.rs と同じ契約で動くブラウザ内エンジン。
// 録画・配信はシミュレーション(ファイル出力も送信もしない)。クリップ書き出しだけは ClipSink 経由で実ファイルを作る。
import { localSettings, validTextureName } from "./localSettings";
import { validStreamTargetId, presetFor, sanitizeTargets, streamUrlBaseForStorage, validateBitrate, validateIds, validateOrientation } from "./streamPlatforms";
import { validTranslationEndpoint } from "./translation";
import { composeProgram } from "./compositor";
import { formatSubtitles } from "./subtitleExport";
import { CLIP_FPS, downloadBlob, sliceClipSubtitles } from "./clipBuffer";
import { parseObsSceneCollection } from "./obsImport";
import { defaultAudioSource, presetProject, starterProject } from "./presets";
import { destinationError, codecError, encodedDimensions, effectiveRecordingConfig, exceedsSvtLimit } from "./codecs";
import { assertUniqueFilterIds, clampCanvasSize, parseDirector, parseMacro, parsePad, parseOutput, parseProject, serializeProject } from "./projectJson";
import { clamp, effectiveTiming, normalizeTransition, finiteOr, initialSubtitle, normalizeFontFamily, sanitizeAudio, sanitizeLayer, snapRectToCanvas, withLoudnessTarget } from "./scene";
import { SUBTITLE_STYLES, type WhisperModelInfo, recordFormatExtension, DIGEST_LIMIT, type DigestExportResult } from "./types";
import type { StudioApi } from "./studioApi";
import type {
  OptimizeGoal, OutputConfig, OutputOptimization,
  AudioCaptureTarget,
  GameCaptureCapability, GameCaptureStatus, GameCaptureStartRequest,
  VideoCaptureTarget,
  AudioSourceConfig,
  CaptureStatus,
  RendererStatus,
  ChatConnectConfig,
  ChatStatus, OsMonitorStatus, OsEventInput,
  CommentItem,
  ExportInfo,
  LiveSubtitleState,
  MeterReading,
  OutputStats, OutputStatus, SystemCapabilities,
  PreflightCheckItem,
  PreflightReport,
  Project,
  Slide,
  StudioModeState,
  StreamTargetRequest,
  StreamTargetStatus,
  SubtitleCue,
  WhisperConfig,
  WhisperStatus,
} from "./types";

// Browser preview accepts explicit snapshots only. Never retain the original title.
function redactWindowLabel(text: string) {
  return text
    .replace(/(rtmps?:\/\/[^/\s]+\/[^/\s]+\/)[^\s"',;(){}]+/gi, "$1[REDACTED]")
    .replace(/(bearer[ \t]+)[\w.~+\/=-]+/gi, "$1[REDACTED]")
    .replace(/(?:sk-|ghp_|AIza)[\w.~+\/=-]+/g, "[REDACTED]");
}

function stoppedMonitor(): OsMonitorStatus {
  return {
    running: false, supported: false, privacyMasked: false, matchedKeyword: null,
    activeWindowLabel: null, smartZoomActive: false, smartZoomFocus: null, lastError: null,
  };
}

export interface ClipSink {
  /** endAt で終わる durationMs 分を書き出す。該当フレームが無ければ null */
  export(options: {
    path: string;
    vertical: boolean;
    endAt: number;
    durationMs: number;
    maxFrames?: number;
    subtitleHistory?: readonly SubtitleCue[];
  }): Promise<{
    width: number;
    height: number;
    frameCount: number;
    durationMs: number;
    subtitleCount?: number;
    subtitlePath?: string | null;
  } | null>;
}

const SILENCE_DB = -96;
const SUBTITLE_HISTORY_CAPACITY = 200;
const SUBTITLE_DISPLAY_MS = 3500;
const SAMPLE_COMMENTS: [string, string, string][] = [
  ["youtube", "みなと", "今の切り返し、すごすぎる！"],
  ["twitch", "kuro_neko", "nice clutch, chat is going wild"],
  ["youtube", "あおい", "音量ちょうど良いです、聞きやすい"],
  ["twitch", "haru_dev", "そのレイアウト切り替えどうやってるの？"],
  ["youtube", "Sora", "初見です。よろしくお願いします"],
  ["twitch", "mugi", "カメラの位置いいね"],
];

const clone = <T>(value: T): T => structuredClone(value);

/** ブラウザ単体でも音声入力の割り当てを試せるデモ対象 */
const VIDEO_TARGETS: VideoCaptureTarget[] = [
  { id: "screen-0", sourceSpec: "screen-0", kind: "screen", name: "仮想画面", width: null, height: null },
  { id: "camera-0", sourceSpec: "camera-0", kind: "camera", name: "仮想カメラ", width: null, height: null },
  { id: "color-bars", sourceSpec: "color-bars", kind: "screen", name: "カラーバー", width: null, height: null },
  { id: "window-0", sourceSpec: "window-0", kind: "window", name: "仮想ウィンドウ", width: 1280, height: 720 },
];

const DEMO_TARGETS: AudioCaptureTarget[] = (
  [
    ["discord", "Discord", "application", "Discord"],
    ["game-audio", "Game Audio", "system_audio", null],
    ["usb-mic", "USB Mic", "microphone", null],
  ] as const
).map(([slug, name, kind, appName]) => ({
  id: `virtual:${slug}`,
  name,
  kind,
  backend: "virtual",
  deviceSpec: `virtual:${slug}`,
  appName,
  pid: null,
}));

// 以下の検証とエラー文言は chat.rs / whisper.rs の validate に合わせる
const validateChat = ({ platform, target: raw, apiKey }: ChatConnectConfig): string => {
  if (/\p{Cc}/u.test(raw)) throw "Invalid chat target";
  const target = raw.trim();
  if (platform === "twitch") {
    const channel = target.replace(/^#/, "").trim();
    if (!/^[A-Za-z0-9_]{1,32}$/.test(channel)) throw "Invalid Twitch channel";
    return channel.toLowerCase();
  }
  if (!/^[A-Za-z0-9_-]{3,128}$/.test(target)) throw "Invalid YouTube video or chat ID";
  if (!apiKey?.trim() || /\p{Cc}/u.test(apiKey)) throw "A valid YouTube API key is required";
  return target;
};

const isLoopbackUrl = (url: string) => {
  const port = /^http:\/\/(?:127\.0\.0\.1|localhost):(\d+)(?:\/|$)/.exec(url)?.[1];
  return !/[\\#\s\p{Cc}]/u.test(url) && Number(port) >= 1 && Number(port) <= 65535;
};

const validateWhisper = (config: WhisperConfig) => {
  if (!/^[A-Za-z]{2,8}$/.test(config.language)) throw "Invalid Whisper language";
  if (!Number.isFinite(config.segmentSeconds) || !Number.isFinite(config.vadThresholdDb)) {
    throw "Invalid Whisper audio settings";
  }
  const translation = config.translation;
  if (translation && translation.provider !== "off") {
    if (!/^[A-Za-z0-9-]{2,10}$/.test(translation.targetLanguage)) throw "Invalid translation language";
    if (translation.endpointUrl != null && !validTranslationEndpoint(translation.endpointUrl)) {
      throw "Invalid translation endpoint";
    }
    if (/\p{Cc}/u.test(translation.apiKey ?? "")) throw "Invalid translation API key";
  }
  if (config.mode === "cli") {
    const model = config.modelPath ?? "";
    if (!model.trim() || /\p{Cc}/u.test(model)) throw "Whisper requires an existing model file";
  } else if (!isLoopbackUrl(config.serverUrl ?? "")) {
    throw "Whisper requires a loopback HTTP URL with a port";
  }
};

/** 幅・高さを正の整数にしてから projectJson と同じ clampCanvasSize で出力上限へ丸める */
const withCanvasSize = <T extends { width: number; height: number }>(spec: T): T => {
  const side = (value: number) => Math.round(finiteOr(value, 1));
  const [width, height] = clampCanvasSize(side(spec.width), side(spec.height));
  return { ...spec, width, height };
};

const emptyStats = (): OutputStats => ({
  video_frames: 0,
  audio_blocks: 0,
  video_bytes: 0,
  audio_bytes: 0,
  bytes_written: 0,
  dropped_frames: 0,
  started_at_ms: 0,
  elapsed_ms: 0,
  live: false,
});

export interface BrowserEngineOptions {
  now?: () => number;
  clip?: ClipSink;
  onKeystroke?: (text: string) => void;
}

// ブラウザからは実機の HW エンコーダーを検証できないため、CPU のみで推定。
function browserOptimization(current: OutputConfig, goal: OptimizeGoal): OutputOptimization {
  const nav = typeof navigator === "undefined" ? undefined : navigator as Navigator & { deviceMemory?: number };
  const cpuCores = nav?.hardwareConcurrency || 1;
  const deviceMemory = nav?.deviceMemory ?? 0;
  const totalMemoryMb = deviceMemory * 1024;
  const tier = cpuCores >= 12 && deviceMemory >= 8 ? "high"
    : cpuCores >= 4 && deviceMemory >= 8 ? "standard" : "light";
  const high = tier === "high";
  const light = tier === "light";
  type Profile = [width: number, fps: number, bitrate: number, preset: string, reason: string];
  const profiles: Record<OptimizeGoal, Profile> = {
    auto: light ? [1280, 30, 3000, "low_latency", "720p で CPU 負荷を抑えます。"]
      : high ? [1920, 60, 8000, "balanced_stream", "画質と滑らかさを両立します。"]
      : [1920, 30, 6000, "veryfast", "30 fps でフル HD の安定性を優先します。"],
    game: [high ? 1920 : 1280, 60, high ? 8000 : 5000, high ? "faster" : "low_latency", "速い動きを滑らかに見せるため 60 fps を優先します。"],
    talk: [light ? 1280 : 1920, 30, light ? 3000 : 5000, "veryfast", "カメラ映像を安定して配信できるよう 30 fps に抑えます。"],
    presentation: [high ? 2560 : 1920, 30, high ? 12000 : 6000, high ? "high_quality" : "balanced_stream", "画面共有の文字を読みやすくするため、解像度を優先します。"],
    quality_2k: [2560, high ? 60 : 30, high ? 14000 : 10000, high ? "fast" : "veryfast", "細部を保つために映像ビットレートを高めに設定します。"],
    quality_4k: [3840, 30, 22000, high ? "fast" : "veryfast", "4K の処理負荷を抑えるため 30 fps に設定します。"],
  };
  const [width, fps, video_bitrate_kbps, encoder_preset, reason] = profiles[goal];
  const height = width * 9 / 16;
  const warnings = ["ブラウザでの推定値です。HW エンコーダーの確認にはデスクトップ版を使用してください。"];
  if (width >= 2560) warnings.push("CPU 負荷が高くなるため、配信前にテスト録画をおすすめします。");
  return {
    goal, specs: { os: nav?.platform || "browser", cpuCores, totalMemoryMb, tier,
      ffmpegAvailable: false, ffprobeAvailable: false, hardwareEncoder: null, availableEncoders: [] },
    summary: `${width}×${height} · ${fps} fps · ${video_bitrate_kbps} kbps`,
    recommended: parseOutput({ ...current, width, height, fps, video_bitrate_kbps, encoder_preset,
      audio_bitrate_kbps: width >= 2560 ? 192 : 160, keyframe_interval_secs: 2 }),
    reasons: [reason], warnings,
  };
}

function validateEncoder(profile: OutputConfig) {
  if (!encodedDimensions(profile)) throw "配信出力の解像度が無効です";
  if (exceedsSvtLimit(profile)) throw "libsvtav1 video_bitrate_kbps exceeds 100000";
}

// Remember only the settings that give the opt-ins meaning. Never store endpoints or paths.
function streamPreferences(config: Partial<OutputConfig>) {
  const { enhanced_rtmp, dynamic_bitrate, dynamic_bitrate_min_kbps, video_bitrate_kbps, rate_control,
    video_codec, audio_codec, recording_encoder } = config;
  return {
    enhanced_rtmp, dynamic_bitrate, dynamic_bitrate_min_kbps,
    ...((dynamic_bitrate || dynamic_bitrate_min_kbps != null) && { video_bitrate_kbps, rate_control }),
    ...(enhanced_rtmp && { video_codec, audio_codec, recording_encoder }),
  };
}

const outputPreferences = localSettings("flat-stream.output");
const pluginStates = localSettings("flat-stream.audio-plugin-states");

export const browserUnavailable = () => Promise.reject(new Error("unavailable"));

export function createBrowserApi(options: BrowserEngineOptions = {}): StudioApi {
  const now = options.now ?? (() => Date.now());
  const started = now();
  let project = starterProject();
  const persistPluginStates = () => {
    pluginStates.write(project.audio_sources.flatMap(({ id: source_id, plugin_chain }) =>
      (plugin_chain ?? []).flatMap(({ id: slot_id, plugin_id, state_b64 }) =>
        state_b64 === undefined ? [] : [{ source_id, slot_id, plugin_id, state_b64 }],
      ),
    ));
  };
  const preferences = outputPreferences.read();
  if (preferences && typeof preferences === "object") {
    try {
      project.output = parseOutput({ ...project.output, ...streamPreferences(preferences) });
    } catch { /* Ignore malformed local preferences. */ }
  }
  let monitor = stoppedMonitor();
  let down = false;
  let target: [number, number] | null = null;
  let holdUntil = 0;
  let lastTick = 0;
  let clockOffset = 0;
  const monitorStatus = (time = now() + clockOffset) => {
    if (!project.privacy_guard?.enabled) {
      monitor.privacyMasked = false;
      monitor.matchedKeyword = null;
    }
    const zoom = project.smart_zoom;
    if (!zoom?.enabled) target = null;
    if (zoom && target) {
      const returning = time >= holdUntil;
      const elapsed = time - (returning ? Math.max(lastTick, holdUntil) : lastTick);
      const weight = 1 - (1 - zoom.smoothing) ** (Math.max(1, elapsed) / 16);
      const [x, y] = monitor.smartZoomFocus ?? [zoom.focus_x, zoom.focus_y];
      const [tx, ty] = returning ? [zoom.focus_x, zoom.focus_y] : target;
      const focus: [number, number] = [x + (tx - x) * weight, y + (ty - y) * weight];
      monitor.smartZoomFocus = focus;
      const scale = monitor.smartZoomScale ?? zoom.scale;
      const goal = returning ? zoom.scale : Math.min(3, zoom.scale * 1.5);
      monitor.smartZoomScale = scale + (goal - scale) * weight;
      if (returning && Math.max(Math.abs(focus[0] - tx), Math.abs(focus[1] - ty),
        Math.abs(monitor.smartZoomScale - goal)) < 0.001) target = null;
    }
    lastTick = time;
    monitor.smartZoomActive = !!target;
    if (!target) {
      monitor.smartZoomFocus = null;
      delete monitor.smartZoomScale;
    }
    return clone(monitor);
  };

  const simulateOsEvent = (event: OsEventInput) => {
    monitor.running = true;
    const title = event.foregroundTitle ?? null;
    const privacy = project.privacy_guard;
    const lower = title?.toLowerCase();
    const match = privacy?.sensitive_window_keywords.find((word) => word.trim() && lower?.includes(word.trim().toLowerCase()));
    monitor.privacyMasked = !!(privacy?.enabled && match);
    monitor.matchedKeyword = monitor.privacyMasked && match ? redactWindowLabel(match) : null;
    monitor.activeWindowLabel = match ? "[保護対象ウィンドウ]" : title && redactWindowLabel(title);
    const at = now();
    const time = event.timestampMs ?? at;
    clockOffset = time - at;
    const cursor = event.cursorNorm;
    if (project.smart_zoom?.enabled && !down && event.leftButtonDown && cursor?.every(Number.isFinite)) {
      target = [clamp(cursor[0], 0, 1), clamp(cursor[1], 0, 1)];
      holdUntil = time + 3500;
      lastTick = time - 16;
    }
    down = !!event.leftButtonDown;
    return monitorStatus(time);
  };

  let selected = project.slides[0];
  let studioMode = false;
  let program: Slide | null = null;
  let lastSceneSwitch: number | null = null;
  let pendingSwap: string | undefined;
  const selectForOutput = (target: Slide | undefined) => {
    pendingSwap = undefined;
    if (!studioMode && selected?.id !== target?.id) lastSceneSwitch = now();
    selected = target;
  };
  let transitionEnd = 0;
  const snapshotProgram = (duration = 0, swap = false) => {
    pendingSwap = swap && program?.id !== selected?.id ? program?.id : undefined;
    if (program && program.id !== selected?.id) lastSceneSwitch = now();
    transitionEnd = duration && program ? now() + duration : 0;
    program = studioMode && selected ? clone(selected) : null;
  };
  const modeState = (): StudioModeState => {
    const transitioning = transitionEnd > now();
    const state = {
      enabled: studioMode, programSlideId: program?.id ?? "", programSlide: clone(program), transitioning,
    };
    if (!transitioning && pendingSwap != null) {
      const previous = project.slides.find(slide => slide.id === pendingSwap);
      pendingSwap = undefined;
      if (previous) {
        selectForOutput(previous);
        return { ...state, selectedSlideId: previous.id };
      }
    }
    return state;
  };
  let activeTopic: string | null = null;
  let subtitleEnabled = true;
  // engine.rs の scene.subtitle と同じ。起動直後は slide、読込時は最後の字幕、push で live、clear で cleared
  let liveSubtitle: LiveSubtitleState = { state: "slide" };
  const subtitleHistory: SubtitleCue[] = [];
  const endSubtitleCue = (at: number) => {
    const last = subtitleHistory.at(-1);
    if (liveSubtitle.state === "live" && last) {
      last.end_ms = Math.min(last.end_ms, Math.max(at, last.start_ms + 1));
    }
  };
  let nextComment = 0;
  let outputSince: number | null = null;
  let bufferedMs = 0;
  let lastCapture = 0;
  const marks = new Map<string, number>();
  // チャット接続と文字起こしはプロジェクトに属さないので、切替後も保つ
  let chat: ChatStatus = {
    connected: false,
    platform: null,
    target: null,
    receivedCount: 0,
    lastError: null,
  };
  const models: WhisperModelInfo[] = ([
    ["tiny", "軽量・高速", 77_691_713],
    ["base", "速度と精度のバランス", 147_951_465],
    ["small", "精度重視", 487_601_967],
    ["medium", "高精度・高負荷", 1_533_774_781],
  ] as const).map(([id, label, sizeBytes]) => ({
    id, label, sizeBytes, fileName: `ggml-${id}.bin`, installed: false, installedBytes: null,
    modelPath: null, downloading: false, downloadedBytes: 0, totalBytes: null,
  }));
  let activeModel: string | null = null;
  const modelById = (id: string) => {
    const model = models.find((m) => m.id === id);
    if (!model || model.downloading) throw new Error("モデルを操作できません");
    return model;
  };
  let whisper: WhisperStatus = {
    running: false,
    mode: null,
    language: "",
    lastTranscript: null,
    segmentsProcessed: 0,
    lastError: null,
    cliAvailable: false,
  };
  type Sink = { stats: OutputStats; startedAt: number };
  const sinks: { recording: Sink; streaming: Sink } = {
    recording: { stats: emptyStats(), startedAt: 0 },
    streaming: { stats: emptyStats(), startedAt: 0 },
  };

  const whisperStatus = (): WhisperStatus => clone({ ...whisper, liveSubtitle });

  let replayBufferActive = false;
  let pausedAt: number | null = null;
  const demoCamera = "/dev/video10";
  let textureShareName: string | null = null;
  let virtualCameraDevice: string | null = null;
  let lastTrigger: number | null = null;
  let nextMarker = 0;
  const arrivals: number[] = [];
  let singleStreamUrl: string | null = null;
  type Target = Sink & { url: string; status: StreamTargetStatus; invalid: boolean; secrets: string[] };
  let targets: Target[] = [];
  const streamLive = () => sinks.streaming.stats.live || targets.some((t) => t.stats.live);
  const capturing = () => replayBufferActive || sinks.recording.stats.live || streamLive();

  const captureStatus = (): CaptureStatus => {
    const layers = project.slides.flatMap((slide) => slide.layers);
    return {
      window: Object.fromEntries(layers.flatMap(({ kind }) =>
        kind.kind === "window" && kind.source_id ? [[kind.source_id, "virtual"]] : [],
      )),
      media: Object.fromEntries(layers.flatMap(({ id, kind, transform }) =>
        kind.kind === "media" && kind.playing && kind.path && transform.visible ? [[id, "virtual"]] : [],
      )),
      screen: Object.fromEntries(layers.flatMap(({ kind }) =>
        kind.kind === "screen" ? [[kind.source_id, "virtual"]] : [],
      )),
      camera: Object.fromEntries(layers.flatMap(({ kind }) =>
        kind.kind === "camera" ? [[kind.device_id, "virtual"]] : [],
      )),
      audio: Object.fromEntries(project.audio_sources.map(({ id }) => [id, "virtual"])),
    };
  };

  const missing = (kind: string, id: string) => `Unknown ${kind} '${id}'`;
  const duplicate = (kind: string, id: string) => `Duplicate ${kind} '${id}'`;

  const slideOf = (id: string) => {
    const slide = project.slides.find((item) => item.id === id);
    if (!slide) throw missing("slide", id);
    return slide;
  };

  const demoFallback = "ブラウザのデモでは GPU 合成を利用できません。";
  const renderer: RendererStatus = {
    preference: "auto",
    backend: "software", adapterName: null, adapterBackend: null, deviceType: null,
    fallbackReason: demoFallback, gpuErrorCount: 0,
  };
  const requireIdle = () => {
    if (capturing() || textureShareName !== null || virtualCameraDevice !== null) {
      throw "Stop recording, streaming, virtual camera and replay before changing the project or output format";
    }
  };

  const replaceProject = (next: Project) => {
    requireIdle();
    project = next;
    persistPluginStates();
    selected = project.slides[0];
    snapshotProgram();
    activeTopic = null;
    subtitleEnabled = true;
    liveSubtitle = initialSubtitle(next);
    subtitleHistory.length = 0;
    marks.clear();
    arrivals.length = 0;
    lastTrigger = null;
    lastSceneSwitch = null;
    bufferedMs = 0;
    targets = [];
    singleStreamUrl = null;
    sinks.recording = { stats: emptyStats(), startedAt: 0 };
    sinks.streaming = { stats: emptyStats(), startedAt: 0 };
    return clone(project);
  };

  const adaptive = () => project.output.dynamic_bitrate && project.output.rate_control !== "cqp";
  const snapshot = (sink: Sink, rate = project.output.video_bitrate_kbps): OutputStats => {
    const stats = { ...sink.stats };
    if (stats.live) {
      const elapsed = Math.max(0, (sink === sinks.recording ? pausedAt ?? now() : now()) - sink.startedAt);
      const frames = Math.floor((elapsed * project.output.fps) / 1000);
      stats.elapsed_ms = elapsed;
      stats.video_frames = frames;
      stats.audio_blocks = frames;
      stats.video_bytes = Math.floor((elapsed * rate) / 8);
      stats.audio_bytes = Math.floor((elapsed * project.output.audio_bitrate_kbps) / 8);
      stats.bytes_written = stats.video_bytes + stats.audio_bytes;
    }
    return stats;
  };

  const resolveTarget = (t: StreamTargetRequest, at: number): Target => {
    validateOrientation(t);
    const { id, platform, orientation, url = "", stream_key: key = "" } = t;
    const base = (t.url_base ?? "").trim();
    const label = `Stream target '${id}'`;
    const srt = /^srt:\/\//i.test(base);
    if ((url && (base || key)) || (srt && key)) throw `${label} must use either url or url_base with stream_key`;
    if (!url && !base) throw `${label} requires a stream URL`;
    if (!url && !srt && presetFor(platform).keyRequired && !key) throw `${label} requires a stream key`;
    const raw = url || (key ? base.replace(/\/+$/, "") + "/" + key.replace(/^\/+/, "") : base);
    if (!validStreamUrl(raw)) throw `${label} has an invalid stream URL`;
    const error = codecError(project.output, raw);
    if (error) throw error;
    validateBitrate(t);
    const canvas = project.dual_canvas[orientation];
    const size = encodedDimensions(project.output, canvas);
    if (!size) {
      const { width, height } = canvas;
      throw `${label}: ${orientation} canvas ${width}x${height} is not a supported output size`;
    }
    const rate = Math.min(t.video_bitrate_kbps ?? project.output.video_bitrate_kbps,
      project.output.rate_control === "vbr" ? 199999 : 200000);
    validateEncoder({ ...project.output, video_bitrate_kbps: rate });
    const parsed = new URL(raw);
    return {
      url: raw, startedAt: at, stats: { ...emptyStats(), live: true, started_at_ms: at },
      secrets: [key, ...parsed.pathname.split("/").filter(Boolean).slice(1),
        ...parsed.searchParams.values()].filter(Boolean),
      invalid: parsed.hostname.toLowerCase().endsWith(".invalid"),
      status: {
        id, platform, orientation, ...size, name: sanitizeTargets([t])[0]!.name,
        endpoint: streamUrlBaseForStorage(url || base),
        video_bitrate_kbps: rate,
        ...(adaptive() && { effective_video_bitrate_kbps: rate }),
        reconnecting: false, reconnect_attempts: 0, next_retry_in_ms: null, retry_available: false, last_error_code: null,
        live: true, frames_written: 0, dropped_frames: 0, elapsed_ms: 0, last_error: null,
      },
    };
  };

  const message = (code: "connection_failed" | "all_targets_failed") =>
    safeOutputMessage(code, [project.output.rtmp_url ?? "", ...targets.map(t => t.url)], targets.flatMap(t => t.secrets));
  const refreshTarget = (t: Target, stopping = false) => {
    const stats = snapshot(t, t.status.video_bitrate_kbps);
    if (t.invalid && !stopping) {
      t.status.last_error = message("connection_failed");
      t.status.last_error_code = "connection_failed";
    }
    t.status.retry_available = t.invalid && !stopping;
    stats.live = !stopping && !t.invalid && stats.live;
    t.stats = stats;
    t.status = {
      ...t.status, live: stats.live, frames_written: stats.video_frames,
      dropped_frames: stats.dropped_frames, elapsed_ms: stats.elapsed_ms,
    };
    if (!stats.live) delete t.status.effective_video_bitrate_kbps;
    return { ...t.status };
  };

  const aggregate = (stopping = false, rows = targets, commit = true) => {
    const sum = emptyStats();
    sum.started_at_ms = Math.min(...rows.map((t) => t.startedAt));
    for (const t of rows) {
      refreshTarget(t, stopping);
      sum.live ||= t.stats.live;
      sum.elapsed_ms = Math.max(sum.elapsed_ms, t.stats.elapsed_ms);
      for (const key of ["video_frames", "audio_blocks", "video_bytes", "audio_bytes", "bytes_written", "dropped_frames"] as const) {
        sum[key] += t.stats[key];
      }
    }
    if (commit) {
      project.output.stream_enabled = sum.live;
      freezeBufferIfIdle();
    }
    return sum;
  };

  const start = (mode: "recording" | "streaming") => {
    if (sinks[mode].stats.live) throw "Output is already running";
    const at = now();
    if (!capturing()) outputSince = at;
    sinks[mode] = { stats: { ...emptyStats(), live: true, started_at_ms: at }, startedAt: at };
    project.output[mode === "recording" ? "record_enabled" : "stream_enabled"] = true;
    return snapshot(sinks[mode]);
  };

  const stop = (mode: "recording" | "streaming") => {
    const stats = snapshot(sinks[mode]);
    stats.live = false;
    sinks[mode] = { stats, startedAt: sinks[mode].startedAt };
    project.output[mode === "recording" ? "record_enabled" : "stream_enabled"] = false;
    if (mode === "recording") pausedAt = null;
    freezeBufferIfIdle();
    return { ...stats };
  };

  const freezeBufferIfIdle = () => {
    if (!capturing() && outputSince !== null) {
      bufferedMs = Math.min(project.output.replay_buffer_seconds * 1000, bufferedMs + now() - outputSince);
      lastCapture = now();
      outputSince = null;
    }
  };

  const highlightSeconds = () =>
    Math.min(
      project.output.replay_buffer_seconds,
      (bufferedMs + (outputSince === null ? 0 : now() - outputSince)) / 1000,
    );

  const addComment = (input: CommentItem) => {
    if (project.comments.some((item) => item.id === input.id)) throw duplicate("comment", input.id);
    const comment = clone(input);
    comment.timestamp_ms ||= Math.max(1, now() - started);
    project.comments.push(comment);
    arrivals.push(now());
    if (arrivals.length > 300) arrivals.shift();
    return clone(comment);
  };

  const meterFor = (source: AudioSourceConfig, index: number): MeterReading => {
    if (source.muted) return { rms_db: SILENCE_DB, peak_db: SILENCE_DB };
    const t = now() / 1000;
    const base = source.kind === "microphone" ? -22 : source.kind === "application" ? -18 : -24;
    const wobble =
      Math.sin(t * (5.1 + index * 1.7)) * 5 + Math.sin(t * (1.3 + index * 0.6) + index) * 6;
    const input = base + wobble + (source.pre_gain_db ?? 0);
    const threshold = source.expander_threshold_db ?? -80;
    const raw = threshold > -80 && input < threshold
      ? threshold + (input - threshold) * (source.expander_ratio ?? 1) : input;
    if (raw < source.noise_gate_db) return { rms_db: SILENCE_DB, peak_db: SILENCE_DB };
    const rms = clamp(raw + source.gain_db, SILENCE_DB, source.limiter_enabled ? -3 : 6);
    const peak = clamp(rms + 6, SILENCE_DB, source.limiter_enabled ? -1 : 6);
    return { rms_db: rms, peak_db: peak };
  };

  const busMeter = (readings: MeterReading[]): MeterReading => {
    const sum = (key: keyof MeterReading) => {
      const power = readings
        .filter((reading) => reading[key] > SILENCE_DB)
        .reduce((total, reading) => total + 10 ** (reading[key] / 10), 0);
      return power > 0 ? clamp(10 * Math.log10(power), SILENCE_DB, 0) : SILENCE_DB;
    };
    return { rms_db: sum("rms_db"), peak_db: sum("peak_db") };
  };

  const routedToRecord = (source: AudioSourceConfig, mask = project.output.record_audio_tracks ?? 1) =>
    source.buses.record && Boolean((source.record_tracks ?? 1) & mask);

  // The output poll acts as the browser simulation's audio tick, even outside the mixer tab.
  const detectHighlight = () => {
    const cfg = project.auto_highlight;
    const at = now();
    if (!capturing() || !cfg?.enabled || highlightSeconds() <= 0 ||
        (lastTrigger !== null && at - lastTrigger < cfg.cooldown_sec * 1000)) return;
    const readings = project.audio_sources.map(meterFor);
    const peak = (route: (source: AudioSourceConfig) => boolean) =>
      busMeter(readings.filter((_, i) => route(project.audio_sources[i]!))).peak_db;
    const db = streamLive() ? peak((s) => s.buses.stream)
      : sinks.recording.stats.live
        ? Math.max(...[1, 2, 4, 8, 16, 32].filter((bit) => bit & (project.output.record_audio_tracks ?? 1))
            .map((bit) => peak((s) => routedToRecord(s, bit))))
        : peak((s) => routedToRecord(s));
    const audio = Number.isFinite(db) && db >= cfg.audio_peak_db;
    const chatThreshold = Number.isFinite(cfg.chat_rate_per_min)
      ? Math.max(1, Math.round(cfg.chat_rate_per_min))
      : 1;
    const chat = arrivals.filter((t) => t <= at && at - t < 60000).length / chatThreshold;
    const volume = Number.isFinite(db) ? clamp((db - (cfg.audio_peak_db - 6)) / 6, 0, 1) : 0;
    const bonus = lastSceneSwitch !== null && lastSceneSwitch <= at && at - lastSceneSwitch <= 5000 ? 0.25 : 0;
    if (!audio && chat < 1 && volume * 0.55 + chat * 0.55 + bonus < 1) return;
    lastTrigger = at;
    let id: string;
    do { id = `auto-${++nextMarker}`; } while (project.highlights.some((m) => m.id === id));
    marks.set(id, at);
    project.highlights.push({
      id, timestamp_ms: at - started, duration_ms: 0,
      label: audio ? "Audio peak" : chat >= 1 ? "Chat surge" : "盛り上がり（複合検知）",
    });
  };

  let context: AudioContext | undefined;
  const play = (padId: string) => {
    const pad = project.soundboard?.find((p) => p.id === padId);
    if (!pad) throw missing("sound pad", padId);
    if (!pad.routing.monitor || typeof AudioContext === "undefined") return;
    context ??= new AudioContext();
    const ctx = context;
    if (ctx.state === "suspended") void ctx.resume().catch(() => {});
    const tone = ctx.createOscillator();
    const volume = ctx.createGain();
    tone.frequency.value = { chime: 880, applause: 660, drumroll: 165, alert: 1040, file: 440 }[pad.kind.type];
    volume.gain.value = 0.15 * 10 ** (pad.gain_db / 20);
    volume.gain.exponentialRampToValueAtTime(0.00001, ctx.currentTime + 0.4);
    tone.connect(volume);
    volume.connect(ctx.destination);
    tone.start();
    tone.stop(ctx.currentTime + 0.4);
  };

  const upsert = <T extends { id: string }>(items: T[], item: T) => {
    const index = items.findIndex((x) => x.id === item.id);
    if (index >= 0) items[index] = item;
    else if (items.length < 32) items.push(item);
    else throw "Maximum 32 entries";
    return clone(project);
  };
  const remove = (items: { id: string }[], id: string, kind: string) => {
    const index = items.findIndex((x) => x.id === id);
    if (index < 0) throw missing(kind, id);
    items.splice(index, 1);
    return clone(project);
  };

  // Tauri の invoke と同じく、すべて非同期で返しエラーは文字列で reject する
  const call = <T>(run: () => T): Promise<T> =>
    new Promise((resolve, reject) => {
      try {
        resolve(run());
      } catch (error) {
        reject(error instanceof Error ? error.message : error);
      }
    });

  const idleGameCapture = async (): Promise<GameCaptureStatus> => ({
    generation: 0, mode: "auto", state: "idle", reason: null,
  });

  const capabilities = (): SystemCapabilities => ({
    vstHostAvailable: false,
    whipAvailable: false,
    backgroundRemoval: { backend: "builtin-heuristic", model: false },
    availableEncoders: ["x264"],
    encodersByCodec: { h264: ["x264"], h265: ["x264"], av1: ["x264"], vp9: ["x264"] },
    os: "browser",
    renderer: { ...renderer },
    gameCaptureAvailable: false,
    nativeCapture: {
      backend: null, available: false, screen: false, window: false, permission: "unknown",
      reason: "デスクトップ版で利用できます。",
    },
    nativeAudio: {
      backend: null, available: false, perApp: false, exclude: false, system: false,
      reason: "デスクトップ版で利用できます。",
    },
    whisperCliAvailable: false,
    ffmpegAvailable: false,
    ffprobeAvailable: false,
    srtAvailable: false,
    recordingAvailable: true,
    streamingAvailable: true,
    videoSources: VIDEO_TARGETS.map((target) => target.sourceSpec),
    audioBuses: ["monitor", "stream", "record"],
    capture: captureStatus(),
  });
  const outputSnapshot = (commit: boolean): OutputStatus => {
    const rows = commit ? targets : targets.map(t => ({ ...t, status: { ...t.status }, stats: { ...t.stats } }));
    const streaming = rows.length ? aggregate(false, rows, commit) : snapshot(sinks.streaming);
    if (commit) detectHighlight();
    return {
      ...(!rows.length && streaming.live && adaptive() && { effectiveVideoBitrateKbps: project.output.video_bitrate_kbps }),
      streamTargets: rows.map((t) => ({ ...t.status })),
      textureShareLive: textureShareName !== null, textureShareName,
      virtualCameraLive: virtualCameraDevice !== null,
      virtualCameraDevice,
      recordingPaused: pausedAt !== null,
      replayBufferActive,
      activeEncoder: project.output.encoder === "auto" && (streaming.live || sinks.recording.stats.live)
        ? "x264" : project.output.encoder,
      recording: snapshot(sinks.recording),
      streaming,
      recordingError: null, recordingErrorCode: null,
      singleStreamLive: !rows.length && streaming.live, reconnecting: false, reconnectAttempts: 0,
      nextRetryInMs: null, retryAvailable: false,
      streamingErrorCode: rows.length && !streaming.live ? "all_targets_failed" : null,
      streamingError: rows.length && !streaming.live ? message("all_targets_failed") : null,
      highlightSeconds: highlightSeconds(),
      capture: captureStatus(),
    };
  };

  const api: StudioApi = {
    backend: "browser",
    async getBrowserAudioStatus(slideId, layerId) {
      const layer = project.slides.find(s => s.id === slideId)?.layers.find(l => l.id === layerId);
      if (layer?.kind.kind !== "browser") throw new Error("not_found");
      const routing = layer.kind.audio_routing ?? "disabled";
      return { routing, muted: false, state: routing === "disabled" ? "disabled" : "unavailable" };
    },
    setBrowserAudioMuted: browserUnavailable,
    async getBrowserSourceStatus(slideId, layerId) {
      const layer = project.slides.find(s => s.id === slideId)?.layers.find(l => l.id === layerId);
      if (layer?.kind.kind !== "browser") throw new Error("not_found");
      return { state: "unavailable", reason: "browser_only" };
    },
    refreshBrowserSource: () => Promise.reject(new Error("unavailable")),
    beginBrowserSourceRegistration: browserUnavailable,
    approveBrowserLocalhost: () => Promise.reject(new Error("unavailable")),
    registerBrowserLocalHtml: () => Promise.reject(new Error("unavailable")),
    startOsMonitor: () => call(() => {
      monitor.running = true;
      return monitorStatus();
    }),
    stopOsMonitor: () => call(() => {
      monitor = stoppedMonitor();
      down = false;
      target = null;
      clockOffset = 0;
      return clone(monitor);
    }),
    getOsMonitorStatus: () => call(() => monitorStatus()),
    simulateOsEvent: (event) => call(() => simulateOsEvent(event)),
    updateDirector: (config) => call(() => {
      Object.assign(project, parseDirector(config));
    }),
    getTextureShareCapability: () => call(() => ({
      backend: null, inputAvailable: false, outputAvailable: false, defaultName: "Flat Stream",
      setupHint: "デスクトップ版で利用できます。",
    })),
    startTextureShare: (name) => call(() => {
      if (textureShareName !== null) throw new Error("Texture share is already running");
      if (!validTextureName(name ?? "Flat Stream")) throw new Error("Invalid texture sender name");
      textureShareName = name ?? "Flat Stream";
    }),
    stopTextureShare: () => call(() => { textureShareName = null; }),
    getVirtualCameraCapability: () => call(() => ({
      backend: "v4l2",
      available: false,
      defaultDevice: demoCamera,
      detectedDevices: [],
      setupHint: "ブラウザー版はデモです。外部アプリへの出力にはデスクトップ版を使用してください。",
    })),
    startVirtualCamera: (device) => call(() => {
      if (virtualCameraDevice !== null) throw "Virtual camera is already running";
      virtualCameraDevice = device ?? demoCamera;
    }),
    stopVirtualCamera: () => call(() => {
      virtualCameraDevice = null;
    }),
    pushKeystroke: (text) => call(() => {
      if (project.keystroke_overlay?.enabled) options.onKeystroke?.([...text.trim()].slice(0, 64).join(""));
    }),
    getStudioMode: () => call(() => ({ ...modeState(), selectedSlideId: selected?.id ?? null })),
    setStudioMode: (enabled) =>
      call(() => {
        if (enabled !== studioMode) {
          studioMode = enabled;
          snapshotProgram();
        }
        return { ...modeState(), selectedSlideId: selected?.id ?? null };
      }),
    transitionToProgram: (duration_ms, easing, kind, swap) =>
      call(() => {
        if (studioMode && selected) {
          const timing = effectiveTiming(selected.transition, { duration_ms, easing, kind });
          snapshotProgram(timing.kind === "cut" ? 0 : timing.duration_ms, swap);
        }
        return modeState();
      }),
    getProject: () => call(() => clone(project)),
    applyPreset: (preset) => call(() => replaceProject(presetProject(preset))),
    exportProjectJson: () => call(() => serializeProject(project)),
    importObsCollection: (json) => call(() => {
      const { project, report } = parseObsSceneCollection(json);
      return { project: replaceProject(project), report };
    }),
    importProjectJson: (json) => call(() => replaceProject(parseProject(json))),
    playSoundPad: (id) => call(() => play(id)),
    upsertSoundPad: (pad) => call(() => {
      const pads = project.soundboard ??= [];
      return upsert(pads, parsePad({ ...pad }, pads.length));
    }),
    removeSoundPad: (id) => call(() => remove(project.soundboard ?? [], id, "sound pad")),
    upsertStudioMacro: (item) => call(() => {
      const macros = project.macros ??= [];
      return upsert(macros, parseMacro({ ...item }, macros.length));
    }),
    removeStudioMacro: (id) => call(() => remove(project.macros ?? [], id, "macro")),
    async runStudioMacro(id) {
      const owner = project;
      const macro = project.macros?.find((m) => m.id === id);
      if (!macro) throw missing("macro", id);
      for (const step of macro.steps) {
        if (project !== owner) throw "Project changed";
        switch (step.type) {
          case "switch_slide":
            selectForOutput(slideOf(step.slide_id));
            break;
          case "set_layer_visible": {
            const layer = selected?.layers.find((l) => l.id === step.layer_id);
            if (!layer) throw missing("layer", step.layer_id);
            layer.transform.visible = step.visible;
            break;
          }
          case "set_audio_mute": {
            const source = project.audio_sources.find((s) => s.id === step.channel_id);
            if (!source) throw missing("audio source", step.channel_id);
            source.muted = step.muted;
            break;
          }
          case "play_sound":
            play(step.pad_id);
            break;
          case "delay":
            await new Promise((resolve) => setTimeout(resolve, step.ms));
            break;
        }
      }
      return macro.steps.length;
    },
    selectSlide: (slideId) =>
      call(() => {
        const target = slideOf(slideId);
        selectForOutput(target);
        return clone(target);
      }),
    renameSlide: (slideId, name) => call(() => {
      slideOf(slideId).name = name;
    }),
    replaceSlides: (slides, slideId) =>
      call(() => {
        const next = parseProject(JSON.stringify({ slides })).slides;
        const target = next.find((s) => s.id === slideId);
        if (!target && (next.length || slideId)) throw missing("slide", slideId);
        project.slides = next;
        selectForOutput(target);
      }),
    addSlide: (slide) =>
      call(() => {
        if (project.slides.some((item) => item.id === slide.id)) throw duplicate("slide", slide.id);
        if (new Set(slide.layers.map((layer) => layer.id)).size !== slide.layers.length) {
          throw duplicate("layer", slide.id);
        }
        for (const layer of slide.layers) {
          assertUniqueFilterIds(layer.filters, layer.id);
        }
        const next = { ...clone(slide), layers: slide.layers.map(sanitizeLayer) };
        project.slides.push(next);
        selected ??= next;
        return clone(next);
      }),
    deleteSlide: (slideId) =>
      call(() => {
        const slide = slideOf(slideId);
        const index = project.slides.indexOf(slide);
        project.slides.splice(index, 1);
        if (pendingSwap === slideId) pendingSwap = undefined;
        if (selected === slide) selectForOutput(project.slides[index] ?? project.slides[index - 1]);
      }),
    updateTransition: (slideId, transition) =>
      call(() => {
        const slide = slideOf(slideId);
        slide.transition = normalizeTransition(transition);
        return clone(slide);
      }),
    addLayer: (slideId, layer) =>
      call(() => {
        const slide = slideOf(slideId);
        if (slide.layers.some((item) => item.id === layer.id)) throw duplicate("layer", layer.id);
        assertUniqueFilterIds(layer.filters, layer.id);
        const next = sanitizeLayer(clone(layer));
        slide.layers.push(next);
        return clone(next);
      }),
    updateLayer: (slideId, layer) =>
      call(() => {
        const slide = slideOf(slideId);
        const index = slide.layers.findIndex((item) => item.id === layer.id);
        if (index < 0) throw missing("layer", layer.id);
        assertUniqueFilterIds(layer.filters, layer.id);
        const next = sanitizeLayer(clone(layer));
        slide.layers[index] = next;
        return clone(next);
      }),
    deleteLayer: (slideId, layerId) =>
      call(() => {
        const slide = slideOf(slideId);
        if (!slide.layers.some((layer) => layer.id === layerId)) throw missing("layer", layerId);
        slide.layers = slide.layers.filter((layer) => layer.id !== layerId);
      }),
    snapLayerRect: (rect, vertical, threshold) =>
      call(() => {
        const spec = project.dual_canvas[vertical ? "portrait" : "landscape"];
        return snapRectToCanvas(rect, spec.width, spec.height, threshold);
      }),
    renderPreviewFrame: (vertical) =>
      call(() => {
        const spec = project.dual_canvas[vertical ? "portrait" : "landscape"];
        const frame = { dataUrl: "", width: spec.width, height: spec.height, interpolating: false };
        if (selected && typeof document !== "undefined") {
          const canvas = document.createElement("canvas");
          canvas.width = spec.width;
          canvas.height = spec.height;
          const ctx = canvas.getContext("2d");
          if (ctx) {
            composeProgram(ctx, { project, slide: selected, subtitle: liveSubtitle, subtitleEnabled,
              vertical, preview: true, time: now() });
            frame.dataUrl = canvas.toDataURL("image/png");
          }
        }
        return frame;
      }),
    getAudioState: () => call(() => clone(project.audio_sources)),
    setLoudnessTarget: (target) => call(() => {
      project.output = withLoudnessTarget(project.output, target);
    }),
    updateAudioSource: (source) =>
      call(() => {
        const index = project.audio_sources.findIndex((item) => item.id === source.id);
        if (index < 0) throw missing("audio source", source.id);
        const next = sanitizeAudio(clone(source));
        project.audio_sources[index] = next;
        persistPluginStates();
        return clone(next);
      }),
    addAudioSource: (source) =>
      call(() => {
        if (project.audio_sources.some((item) => item.id === source.id)) {
          throw duplicate("audio source", source.id);
        }
        const next = sanitizeAudio(defaultAudioSource(clone(source)));
        project.audio_sources.push(next);
        persistPluginStates();
        return clone(next);
      }),
    removeAudioSource: (sourceId) =>
      call(() => {
        if (!project.audio_sources.some((item) => item.id === sourceId)) {
          throw missing("audio source", sourceId);
        }
        project.audio_sources = project.audio_sources.filter((item) => item.id !== sourceId);
        persistPluginStates();
      }),
    pollAudioMeters: () =>
      call(() => {
        const readings = project.audio_sources.map((source, index) => ({
          source,
          meter: meterFor(source, index),
        }));
        const bus = (name: "monitor" | "stream" | "record") =>
          busMeter(readings.filter((r) => name === "record" ? routedToRecord(r.source) : r.source.buses[name]).map((r) => r.meter));
        return {
          sources: Object.fromEntries(readings.map((r) => [r.source.id, r.meter])),
          monitor: bus("monitor"),
          stream: bus("stream"),
          record: bus("record"),
        };
      }),
    addComment: (comment) => call(() => addComment(comment)),
    simulateComment: () =>
      call(() => {
        for (;;) {
          nextComment += 1;
          const [platform, author, message] =
            SAMPLE_COMMENTS[(nextComment - 1) % SAMPLE_COMMENTS.length]!;
          const id = `simulated-${nextComment}`;
          if (project.comments.some((item) => item.id === id)) continue;
          return addComment({ id, author, message, platform, timestamp_ms: 0, pinned: false });
        }
      }),
    pinComment: (commentId, pinned) =>
      call(() => {
        const comment = project.comments.find((item) => item.id === commentId);
        if (!comment) throw missing("comment", commentId);
        comment.pinned = pinned;
        return clone(comment);
      }),
    addTopic: (topic) =>
      call(() => {
        if (project.topics.some((item) => item.id === topic.id)) throw duplicate("topic", topic.id);
        project.topics.push(clone(topic));
        return clone(topic);
      }),
    toggleTopic: (topicId) =>
      call(() => {
        if (activeTopic === topicId) {
          activeTopic = null;
        } else {
          if (!project.topics.some((item) => item.id === topicId)) throw missing("topic", topicId);
          activeTopic = topicId;
        }
        return activeTopic;
      }),
    setActiveTopic: (topicId) =>
      call(() => {
        if (topicId !== null && !project.topics.some((item) => item.id === topicId)) {
          throw missing("topic", topicId);
        }
        activeTopic = topicId;
        return activeTopic;
      }),
    addHighlightMarker: (input) =>
      call(() => {
        if (project.highlights.some((item) => item.id === input.id)) {
          throw duplicate("highlight", input.id);
        }
        const marker = clone(input);
        marker.timestamp_ms ||= Math.max(1, now() - started);
        if (highlightSeconds() > 0) marks.set(marker.id, now());
        project.highlights.push(marker);
        return clone(marker);
      }),
    exportHighlightDigest: async (_outputDir, vertical, markerIds, includeSubtitles) => {
      // Browser downloads use the user's download directory.
      const ids = markerIds.length ? markerIds.slice(0, DIGEST_LIMIT)
        : project.highlights.slice(0, DIGEST_LIMIT).map((marker) => marker.id);
      if (!project.highlights.length) throw "書き出すハイライトマーカーがありません。";
      const result: DigestExportResult = { exported: [], failed: [] };
      for (const [index, markerId] of ids.entries()) {
        const safe = Array.from(markerId).slice(0, 80).join("").replace(/[^a-zA-Z0-9_-]/gu, "_");
        const path = `highlight-${String(index + 1).padStart(2, "0")}-${safe}.mp4`;
        try {
          result.exported.push(await api.exportHighlightClip(path, vertical, markerId, includeSubtitles));
        } catch (error) {
          result.failed.push({ markerId, reason: String(error) });
        }
      }
      return result;
    },
    exportHighlightClip: async (path, vertical, markerId, includeSubtitles, durationSecs) => {
      if (!/\.mp4$/i.test(path)) throw "Select an output path ending in .mp4";
      if (highlightSeconds() <= 0) throw "The highlight buffer has no captured frames";
      let endAt = capturing() ? now() : lastCapture;
      let durationMs = project.output.replay_buffer_seconds * 1000;
      let maxFrames: number | undefined;
      if (markerId !== null) {
        const marker = project.highlights.find((item) => item.id === markerId);
        if (!marker) throw missing("highlight", markerId);
        const mark = marks.get(markerId);
        if (mark === undefined) throw "The highlighted frames are no longer available";
        endAt = mark;
        if (marker.duration_ms > 0) durationMs = Math.min(durationMs, marker.duration_ms);
      } else if (durationSecs && durationSecs > 0) {
        durationMs = Math.min(durationMs, durationSecs * 1000);
        maxFrames = Math.ceil(durationMs * CLIP_FPS / 1000);
      }
      const webm = path.replace(/\.mp4$/i, ".webm");
      const history = includeSubtitles ? subtitleHistory.map((cue) => ({ ...cue })) : undefined;
      const result = await options.clip?.export({
        path: webm, vertical, endAt, durationMs,
        ...(maxFrames !== undefined && { maxFrames }),
        ...(history && { subtitleHistory: history }),
      });
      if (!result) throw "The highlight buffer has no captured frames";
      return {
        path: webm,
        orientation: vertical ? "portrait" : "landscape",
        width: result.width,
        height: result.height,
        frame_count: result.frameCount,
        duration_ms: result.durationMs,
        stats: { ...emptyStats(), video_frames: result.frameCount },
        ...(history && {
          subtitleCount: result.subtitleCount ??
            sliceClipSubtitles(history, endAt - result.durationMs, endAt).length,
          subtitlePath: result.subtitlePath ?? null,
        }),
      } satisfies ExportInfo;
    },
    listWhisperModels: () => call(() => clone(models)),
    downloadWhisperModel: async (id) => {
      const model = modelById(id);
      if (model.installed) throw new Error("導入済みです");
      model.downloading = true;
      model.totalBytes = model.sizeBytes;
      await Promise.resolve();
      model.installed = true;
      model.installedBytes = model.sizeBytes;
      model.modelPath = `/models/${model.fileName}`;
      model.downloading = false;
      model.totalBytes = null;
      return clone(model);
    },
    deleteWhisperModel: (id) => call(() => {
      const model = modelById(id);
      if (!model.installed || activeModel === model.modelPath) throw new Error("モデルを削除できません");
      model.installed = false;
      model.installedBytes = null;
      model.modelPath = null;
      return clone(model);
    }),
    setSubtitleStyle: (style) => call(() => {
      if (!SUBTITLE_STYLES.includes(style)) throw new Error("無効な字幕スタイルです");
      project.subtitle_style = style;
      return style;
    }),
    exportSubtitles: (format) => call(() => {
      const { payload, type, cueCount } = formatSubtitles(subtitleHistory, format, true);
      if (!cueCount) throw new Error("書き出せる字幕がありません");
      const path = `subtitles-${now()}.${format}`;
      downloadBlob(new Blob([payload], { type }), path);
      return { path, cueCount };
    }),
    pushSubtitle: (input) =>
      call(() => {
        const entry = { ...clone(input), end_ms: Math.max(input.start_ms, input.end_ms) };
        const index = project.subtitles.findIndex((item) => item.id === entry.id);
        if (index < 0) project.subtitles.push(entry);
        else project.subtitles[index] = entry;
        const at = now();
        endSubtitleCue(at);
        const text = entry.translation?.trim() ? `${entry.text}\n${entry.translation}` : entry.text;
        if (text.trim()) {
          if (subtitleHistory.length === SUBTITLE_HISTORY_CAPACITY) subtitleHistory.shift();
          subtitleHistory.push({ start_ms: at, end_ms: at + SUBTITLE_DISPLAY_MS, text });
        }
        liveSubtitle = { state: "live", entry: clone(entry) };
        return clone(entry);
      }),
    clearSubtitle: () =>
      call(() => {
        endSubtitleCue(now());
        liveSubtitle = { state: "cleared" };
      }),
    toggleSubtitleOverlay: (enabled) =>
      call(() => {
        subtitleEnabled = enabled ?? !subtitleEnabled;
        return subtitleEnabled;
      }),
    updateDualCanvas: (config) =>
      call(() => {
        // Rust の sanitize / projectJson と同じく、各キャンバスを出力上限(長辺 7680・短辺 4320)へ丸める
        const next = clone(config);
        next.landscape = withCanvasSize(next.landscape);
        next.portrait = withCanvasSize(next.portrait);
        project.dual_canvas = next;
        return clone(next);
      }),
    diagnoseAndOptimizeOutput: (goal = "auto") => call(() => browserOptimization(project.output, goal)),
    updateOutputConfig: (config) =>
      call(() => {
        requireIdle();
        const next = parseOutput({ ...config });
        validateEncoder(next);
        validateEncoder(effectiveRecordingConfig(next));
        const problem = destinationError(next, project.stream_targets);
        if (problem) throw problem.message;
        project.output = next;
        if (next.enhanced_rtmp || next.dynamic_bitrate || next.dynamic_bitrate_min_kbps != null || outputPreferences.read())
          outputPreferences.write(streamPreferences(next));
        return clone(project.output);
      }),
    startRecording: (path) =>
      call(() => {
        validateEncoder(effectiveRecordingConfig(project.output));
        const error = codecError(project.output);
        if (error) throw error;
        const extension = "." + recordFormatExtension(project.output.record_format);
        if (!(path ?? project.output.record_path).toLowerCase().endsWith(extension)) {
          throw "Select an output path ending in " + extension;
        }
        return start("recording");
      }),
    pauseRecording: () => call(() => {
      if (!sinks.recording.stats.live) throw "Recording is not running";
      pausedAt ??= now();
    }),
    resumeRecording: () => call(() => {
      if (!sinks.recording.stats.live) throw "Recording is not running";
      if (pausedAt !== null) sinks.recording.startedAt += now() - pausedAt;
      pausedAt = null;
    }),
    startReplayBuffer: () => call(() => {
      if (!capturing()) outputSince = now();
      replayBufferActive = true;
    }),
    stopReplayBuffer: () => call(() => {
      replayBufferActive = false;
      freezeBufferIfIdle();
    }),
    stopRecording: () => call(() => stop("recording")),
    setStreamTargets: (values) => call(() => {
      validateIds(values);
      for (const value of values) {
        validateOrientation(value);
        validateBitrate(value);
      }
      const targets = sanitizeTargets(values);
      const problem = destinationError(project.output, targets, false);
      if (problem) throw problem.message;
      project.stream_targets = targets;
      return clone(project.stream_targets);
    }),
    startMultiStream: (requests) => call(() => {
      if (!requests.length) throw "At least one stream target is required";
      validateIds(requests);
      const enabled = requests.filter((t) => t.enabled !== false);
      if (!enabled.length) throw "At least one enabled stream target is required";
      if (streamLive()) throw "Output is already running";
      const at = now();
      for (const t of enabled) {
        const tagged = [t.url, t.url_base].find(v => v && hasWhipScheme(v));
        if (tagged) {
          if (!validStreamUrl(tagged) || (t.url && t.url_base)) throw "Invalid WHIP endpoint URL";
          throw "WHIP output is unavailable";
        }
      }
      const resolved = enabled.map((t) => resolveTarget(t, at));
      if (!capturing()) outputSince = at;
      sinks.streaming = { stats: emptyStats(), startedAt: 0 };
      singleStreamUrl = null;
      targets = resolved;
      project.output.stream_enabled = true;
      return targets.map((t) => ({ ...t.status }));
    }),
    stopStreamTarget: (id) => call(() => {
      const target = targets.find((t) => t.status.id === id);
      if (!target) {
        const hidden = targets.some((t) => t.secrets.some((secret) => id.includes(secret))) || !validStreamTargetId(id);
        throw missing("stream target", hidden ? "***" : id);
      }
      targets = targets.filter((t) => t !== target);
      project.output.stream_enabled = streamLive();
      freezeBufferIfIdle();
      return refreshTarget(target, true);
    }),
    startWhipStreaming: (url) => call(() => {
      const target = url ?? project.output.rtmp_url;
      if (!target || !hasWhipScheme(target) || !validStreamUrl(target)) throw "Invalid WHIP endpoint URL";
      throw "WHIP output is unavailable";
    }),
    startStreaming: (url) =>
      call(() => {
        if (streamLive()) throw "Output is already running";
        const target = url ?? project.output.rtmp_url;
        if (!target) throw "An RTMP URL is required";
        if (!validStreamUrl(target)) throw "Invalid RTMP or SRT URL";
        if (hasWhipScheme(target)) throw "WHIP output is unavailable";
        validateEncoder(project.output);
        const error = codecError(project.output, target);
        if (error) throw error;
        targets = [];
        singleStreamUrl = target;
        return start("streaming");
      }),
    stopStreaming: () => call(() => {
      singleStreamUrl = null;
      if (!targets.length) return stop("streaming");
      const stats = aggregate(true);
      targets = [];
      return stats;
    }),
    getOutputStats: () => call(() => outputSnapshot(true)),
    async retryStreamReconnect(targetId) {
      if (targetId == null) {
        if (targets.length) throw new Error("A stream target is required");
      } else {
        const t = targets.find(t => t.status.id === targetId);
        if (!t) throw new Error("Unknown stream target");
        if (t.invalid) {
          t.status.reconnect_attempts = Math.min(0xffffffff, (t.status.reconnect_attempts ?? 0) + 1);
          refreshTarget(t);
        }
      }
      return outputSnapshot(false);
    },
    async exportDiagnosticBundle() {
      try {
        return buildDiagnosticBundle({
          mode: "browser", os: "browser", appVersion: version, exportedAtMs: now(),
          outputSettings: project.output, outputStatus: outputSnapshot(false), renderer,
          capabilities: capabilities(), singleStreamUrl, streamTargetUrls: targets.map(t => t.url),
          secretCandidates: targets.flatMap(t => t.secrets),
        });
      } catch {
        throw new Error(EXPORT_FAILURE);
      }
    },
    selectRendererBackend: (preference) => call(() => {
      requireIdle();
      renderer.preference = preference;
      renderer.fallbackReason = preference === "software" ? null : demoFallback;
      return { ...renderer };
    }),
    getDiscoveredAudioPlugins: async () => ({ available: false, scanned: false, truncated: false, plugins: [] }),
    scanAudioPlugins: async () => ({ available: false, scanned: false, truncated: false, plugins: [] }),
    getAudioPluginParams: async () => [],
    setAudioPluginParam: async () => { throw new Error("Audio plugin host unavailable"); },
    openAudioPluginEditor: async () => { throw new Error("Audio plugin host unavailable"); },
    closeAudioPluginEditor: async () => { throw new Error("Audio plugin host unavailable"); },
    getAudioPluginEditorState: async () => ({ state: "unavailable" }),
    getAudioPluginStatus: async () => ({ available: false, slots: [] }),
    restartAudioPluginHost: async () => { throw new Error("Audio plugin host unavailable"); },
    getGameCaptureCapability: async (): Promise<GameCaptureCapability> => ({
      available: false, wgcAvailable: false, hookAvailable: false,
      defaultMode: "auto", reason: "unsupported_platform",
    }),
    getGameCaptureStatus: idleGameCapture,
    stopGameCapture: idleGameCapture,
    startGameCapture: (_request: GameCaptureStartRequest) => Promise.reject("GAME_CAPTURE_UNAVAILABLE"),
    getSystemCapabilities: () => call(capabilities),
    runPreflightCheck: (streamUrl) =>
      call<PreflightReport>(() => {
        const { rtmp_url, fps, video_bitrate_kbps } = project.output;
        const target = streamUrl?.trim() || rtmp_url?.trim();
        const size = encodedDimensions(project.output);
        const { width, height } = size ?? { width: 0, height: 0 };
        const long = Math.max(width, height);
        const short = Math.min(width, height);
        const uhd = long >= 3840 && short >= 2160;
        const checks: PreflightCheckItem[] = [
          {
            id: "ffmpeg", label: "FFmpeg / ffprobe", severity: "fail",
            detail: "ブラウザのデモ環境では FFmpeg / ffprobe を使用できません",
            hint: "実際の配信環境はデスクトップ版で診断してください",
          },
          {
            id: "encoder", label: "映像エンコーダー", severity: "warn",
            detail: "デモでは libx264 相当のエンコーダーをシミュレートします",
            hint: uhd ? "4K は CPU 負荷が高いため、実機で HW エンコーダーを確認してください" : "実際に使えるエンコーダーはデスクトップ版で確認してください",
          },
        ];
        const add = (id: string, label: string, severity: PreflightCheckItem["severity"], detail: string, hint: string | null = null) => {
          checks.push({ id, label, severity, detail, hint });
        };
        if ((target && hasWhipScheme(target)) || project.stream_targets?.some(t => t.enabled && hasWhipScheme(t.url_base))) {
          add("whip_support", "WHIP 出力", "fail", "WHIP output is unavailable", "WHIP に対応したデスクトップ環境を使用してください。");
        }
        // Report the protocol and validation result only. The URL can contain credentials.
        if (!target) {
          add("stream_url", "配信先 URL", "warn", "配信先URL未設定", "配信先の URL を入力して再診断してください");
        } else if (!validStreamUrl(target)) {
          add("stream_url", "配信先 URL", "fail", "配信先 URL の形式が無効です", "RTMPS、RTMP、SRT の URL を確認してください");
        } else if (/^rtmp:/i.test(target)) {
          add("stream_url", "配信先 URL", "warn", "RTMP は平文で送信します", "配信先が対応している場合は RTMPS を使用してください");
        } else {
          add("stream_url", "配信先 URL", "pass", hasWhipScheme(target) ? "WHIP の URL 形式は有効です" : /^srt:/i.test(target) ? "SRT の URL 形式は有効です" : "RTMPS の URL 形式は有効です");
        }

        if (project.audio_sources.some((channel) => channel.buses.stream && !channel.muted)) {
          add("audio_stream_bus", "配信音声", "pass", "配信バスに有効な音声チャンネルがあります");
        } else {
          add("audio_stream_bus", "配信音声", "warn", "配信バスへ出力される有効な音声がありません", "音声ミキサーで配信バスを有効にし、ミュートを解除してください");
        }
        if (selected?.layers.some((layer) => layer.transform.visible)) {
          add("active_scene", "アクティブシーン", "pass", "アクティブシーンに可視ソースがあります");
        } else {
          add("active_scene", "アクティブシーン", "warn", "アクティブシーンに可視ソースがありません", "シーンを選択し、配信に使うソースを表示してください");
        }

        const quality = project.output.rate_control === "cqp";
        const detail = quality ? `${fps} fps / CQP / CRF` : `${fps} fps / ${video_bitrate_kbps} kbps`;
        const hints = [];
        if (quality) {
          if (fps < 1 || fps > 120) hints.push("出力設定を 1〜120 fps に調整してください");
        } else if (fps < 1 || fps > 120 || video_bitrate_kbps < 500) hints.push("出力設定を 1〜120 fps、500 kbps 以上に調整してください");
        if (uhd) {
          if (!quality && video_bitrate_kbps < 15000) hints.push("4K の画質を保つには 15000 kbps 以上を推奨します");
          hints.push("4K は CPU 負荷が高いため、実機で HW エンコーダーを確認してください");
        } else if (!quality && long >= 2560 && short >= 1440 && video_bitrate_kbps < 8000) {
          hints.push("2K の画質を保つには 8000 kbps 以上を推奨します");
        }
        if (!size) add("bitrate_fps", "ビットレート / FPS", "fail", "配信出力の解像度が無効です",
          "キャンバス解像度と配信の出力解像度を確認してください");
        else add("bitrate_fps", "ビットレート / FPS", hints.length ? "warn" : "pass", detail, hints.join("。") || null);

        if (quality) add("stream_rate_control", "配信レート制御", "warn", "配信に CQP / CRF が設定されています",
          "配信先が固定ビットレートを要求する場合は CBR を選択してください");

        const guides = platformGuides(project.output, project.stream_targets, target);
        if (guides.length) {
          const severity = guides.some((g) => g.severity === "fail") ? "fail"
            : guides.some((g) => g.severity === "warn") ? "warn" : "pass";
          add("platform_limits", "配信先プラットフォーム", severity,
            guides.map((g) => [g.label, ...g.issues].join(" ・ ")).join("。"));
        }
        const failCount = checks.filter((check) => check.severity === "fail").length;
        const warnCount = checks.filter((check) => check.severity === "warn").length;
        return {
          overall: failCount > 0 ? "fail" : warnCount > 0 ? "warn" : "pass",
          passCount: checks.length - failCount - warnCount,
          warnCount, failCount, checks,
        };
      }),
    connectChat: (config) =>
      call(() => {
        // Rust と同じく、検証に失敗しても前の接続は切れる
        chat = { ...chat, connected: false };
        const target = validateChat(config);
        chat = {
          connected: true,
          platform: config.platform,
          target,
          receivedCount: 0,
          lastError: null,
        };
        return clone(chat);
      }),
    disconnectChat: () =>
      call(() => {
        chat = { ...chat, connected: false };
        return clone(chat);
      }),
    getChatStatus: () => call(() => clone(chat)),
    startWhisperSubtitles: (config) =>
      call(() => {
        validateWhisper(config);
        activeModel = config.mode === "cli" ? config.modelPath ?? null : null;
        whisper = {
          ...whisper,
          running: true,
          mode: config.mode,
          language: config.language,
          lastTranscript: null,
          lastTranslation: null,
          translationError: null,
          translationTargetLanguage: config.translation && config.translation.provider !== "off"
            ? config.translation.targetLanguage : null,
          segmentsProcessed: 0,
          lastError: null,
        };
        return whisperStatus();
      }),
    stopWhisperSubtitles: () =>
      call(() => {
        activeModel = null;
        whisper = { ...whisper, running: false };
        return whisperStatus();
      }),
    getWhisperStatus: () => call(whisperStatus),
    listVideoTargets: () => call(() => clone(VIDEO_TARGETS)),
    async listSystemFonts() {
      const local = window as Window & { queryLocalFonts?: () => Promise<{ family: string }[]> };
      if (!local.queryLocalFonts) return [];
      const names = new Map<string, string>();
      for (const { family } of await local.queryLocalFonts()) {
        const name = normalizeFontFamily(family);
        if (name) names.set(name.toLowerCase(), name);
      }
      return [...names.values()].sort((a, b) => a.localeCompare(b, "ja"));
    },
    listAudioTargets: () => call(() => clone(DEMO_TARGETS)),
  };
  return api;
}
