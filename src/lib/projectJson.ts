import { hasWhipScheme, storedWhip } from "./whipUrl";
import { sanitizeTargets, streamUrlBaseForStorage } from "./streamPlatforms";
import { encoderPresets } from "./encoderPresets";
// Project::from_json 相当(ブラウザ単体実行用)。壊れた入力は文字列の Error で拒否する。
import { defaultDirector, defaultDualCanvas, defaultOutput, defaultRecordingEncoder, sparseQuality, withoutStreamingOptions, emptyProject } from "./presets";
import { normalizeTransition, defaultWidget, clamp, finiteOr, filterDefaults, normalizeFontFamily, sanitizeAudio, sanitizeLayer, sparseBrowser } from "./scene";
import { SUBTITLE_STYLES, MAX_RECORD_SPLIT_MINUTES, MAX_RECORD_SPLIT_SIZE_MB, H264_PROFILES, NVENC_MULTIPASS, COLOR_METADATA_MODES, RATE_CONTROL_MODES, type RecordingEncoderConfig, widgetKinds, type Rgba, TRANSITION_KINDS, AUDIO_CODECS, VIDEO_CODECS, RECORD_FORMATS, colorGradePresets } from "./types";
import type { MacroStep, SoundPad, StudioMacro, DirectorConfig, LayerFilter, LayerFilterKind, LayerKindName, OutputConfig, Project, Slide, VideoEncoderKind } from "./types";

type Json = Record<string, unknown>;

const LAYER_KINDS: LayerKindName[] = [
  "screen",
  "window",
  "guest",
  "camera",
  "image",
  "media",
  "browser",
  "text",
  "color_card",
  "comment_pin",
  "subtitle_overlay",
  "widget",
];

const ENCODERS: readonly VideoEncoderKind[] = [
  "auto",
  "x264",
  "nvenc",
  "amf",
  "qsv",
  "vaapi",
  "video_toolbox",
];

const U16_MAX = 0xffff;
const U32_MAX = 0xffffffff;
const I32_MAX = 0x7fffffff;

/** 出力キャンバスの長辺・短辺の上限(flat-core の MAX_CANVAS_LONG_SIDE / MAX_CANVAS_SHORT_SIDE と同じ値) */
export const MAX_CANVAS_LONG_SIDE = 7680;
export const MAX_CANVAS_SHORT_SIDE = 4320;

/** 出力キャンバスの大きさが上限内か(flat-core の canvas_size_supported と同じ。向きは問わない) */
export const canvasSizeSupported = (width: number, height: number) =>
  width > 0 &&
  height > 0 &&
  Math.max(width, height) <= MAX_CANVAS_LONG_SIDE &&
  Math.min(width, height) <= MAX_CANVAS_SHORT_SIDE;

/**
 * flat-core の clamp_canvas_size と同じ丸め。各辺を 1..=長辺上限 に収め、
 * 両辺が短辺上限を超える場合は短い方(同じなら高さ)を短辺上限にする
 */
export function clampCanvasSize(width: number, height: number): [number, number] {
  const w = clamp(width, 1, MAX_CANVAS_LONG_SIDE);
  const h = clamp(height, 1, MAX_CANVAS_LONG_SIDE);
  if (Math.min(w, h) <= MAX_CANVAS_SHORT_SIDE) return [w, h];
  return w >= h ? [w, MAX_CANVAS_SHORT_SIDE] : [MAX_CANVAS_SHORT_SIDE, h];
}

const fail = (reason: string): never => {
  throw new Error(`invalid project: ${reason}`);
};

const isObject = (value: unknown): value is Json =>
  typeof value === "object" && value !== null && !Array.isArray(value);

const object = (value: unknown, where: string): Json =>
  isObject(value) ? value : fail(`${where} must be an object`);

const list = (value: unknown, where: string): Json[] => {
  if (value === undefined) return [];
  if (!Array.isArray(value)) return fail(`${where} must be an array`);
  return value.map((item, index) => object(item, `${where}[${index}]`));
};

const str = (value: unknown, where: string, fallback?: string): string => {
  if (value === undefined && fallback !== undefined) return fallback;
  return typeof value === "string" ? value : fail(`${where} must be a string`);
};

const num = (value: unknown, where: string, fallback?: number): number => {
  if (value === undefined && fallback !== undefined) return fallback;
  return typeof value === "number" ? value : fail(`${where} must be a number`);
};

/** serde の整数型と同じく、小数と範囲外は型違いとして拒否する */
const integer = (
  value: unknown,
  where: string,
  fallback?: number,
  max = Number.MAX_SAFE_INTEGER,
  min = 0,
): number => {
  const n = num(value, where, fallback);
  return Number.isInteger(n) && n >= min && n <= max
    ? n
    : fail(`${where} must be an integer between ${min} and ${max}`);
};

const bool = (value: unknown, where: string, fallback?: boolean): boolean => {
  if (value === undefined && fallback !== undefined) return fallback;
  return typeof value === "boolean" ? value : fail(`${where} must be a boolean`);
};

const optional = (value: unknown, where: string): string | null =>
  value === undefined || value === null ? null : str(value, where);

const oneOf = <T extends string>(value: unknown, allowed: readonly T[], where: string, fallback?: T): T => {
  if (value === undefined && fallback !== undefined) return fallback;
  return allowed.includes(value as T) ? (value as T) : fail(`${where} is not a known value`);
};

const unique = (ids: string[], what: string, describeId?: (id: string) => string) => {
  const seen = new Set<string>();
  for (const id of ids) {
    if (seen.has(id)) fail(`Duplicate ${what} id${describeId?.(id) ?? ""}`);
    seen.add(id);
  }
};

export function assertUniqueFilterIds(filters?: LayerFilter[], layerId?: string) {
  if (filters) {
    unique(filters.map((filter) => filter.id), "filter",
      layerId === undefined ? undefined : (id) => ` '${id}' in layer '${layerId}'`);
  }
}

function parseFilter(raw: Json, where: string): LayerFilter {
  const kind = object(raw.kind, `${where}.kind`);
  const type = oneOf(kind.type, Object.keys(filterDefaults) as LayerFilterKind["type"][], `${where}.kind.type`);
  const parsed: LayerFilterKind = { ...filterDefaults[type] };
  for (const [key, fallback] of Object.entries(parsed)) {
    if (key === "type") continue;
    const path = `${where}.kind.${key}`;
    if (parsed.type === "color_key" && key === "key_color") {
      const rgb = kind[key] === undefined ? parsed.key_color : kind[key];
      if (!Array.isArray(rgb) || rgb.length !== 3) return fail(`${path} must be an RGB triple`);
      parsed.key_color = [integer(rgb[0], path, 0, 255), integer(rgb[1], path, 0, 255), integer(rgb[2], path, 0, 255)];
      continue;
    }
    if (parsed.type === "background_removal" && key === "mode") {
      parsed.mode = oneOf(kind[key], ["transparent", "blur", "color"] as const, path, parsed.mode);
      continue;
    }
    if (parsed.type === "color_grade" && key === "preset") {
      parsed.preset = oneOf(kind[key], colorGradePresets, path, parsed.preset);
      continue;
    }
    const value = typeof fallback === "number" ? num(kind[key], path, fallback)
      : typeof fallback === "boolean" ? bool(kind[key], path, fallback)
      : str(kind[key], path, fallback);
    Object.assign(parsed, { [key]: value });
  }
  return { id: str(raw.id, `${where}.id`), enabled: bool(raw.enabled, `${where}.enabled`, true), kind: parsed };
}

function parseWidget(raw: Json, path: string) {
  const defaults = defaultWidget();
  const color = (key: "accent_color" | "bg_color" | "text_color"): Rgba => {
    const channels = raw[key];
    if (channels === undefined) return defaults[key];
    if (!Array.isArray(channels) || channels.length !== 4) return fail(path + "." + key + " must be RGBA");
    return channels.map((v) => integer(v, path + "." + key, undefined, 255)) as Rgba;
  };
  return {
    kind: defaults.kind,
    widget_kind: oneOf(raw.widget_kind, widgetKinds, path + ".widget_kind", defaults.widget_kind),
    label: str(raw.label, path + ".label", defaults.label),
    duration_sec: integer(raw.duration_sec, path + ".duration_sec", defaults.duration_sec, U32_MAX),
    running: bool(raw.running, path + ".running", false),
    ...(raw.started_at_ms == null ? {} : { started_at_ms: integer(raw.started_at_ms, path + ".started_at_ms") }),
    elapsed_ms: integer(raw.elapsed_ms, path + ".elapsed_ms", 0),
    accent_color: color("accent_color"), bg_color: color("bg_color"), text_color: color("text_color"),
  };
}

function parseLayer(raw: Json, where: string) {
  const kindRaw = object(raw.kind, `${where}.kind`);
  const kind = oneOf(kindRaw.kind, LAYER_KINDS, `${where}.kind.kind`);
  const s = (key: string, fallback = "") => str(kindRaw[key], `${where}.kind.${key}`, fallback);
  const flag = (key: string, fallback: boolean) => bool(kindRaw[key], `${where}.kind.${key}`, fallback);
  const uint = (key: string, fallback: number) => integer(kindRaw[key], `${where}.kind.${key}`, fallback, U32_MAX);
  const layerKind =
    kind === "widget" ? parseWidget(kindRaw, where + ".kind") : kind === "guest" ? {
      kind, room_id: str(kindRaw.room_id, where + ".kind.room_id"),
      guest_name: str(kindRaw.guest_name, where + ".kind.guest_name"),
      invite_url: s("invite_url"), audio_enabled: flag("audio_enabled", true), muted: flag("muted", false),
    } : kind === "media" ? {
      kind, path: s("path"), looping: flag("looping", true), playing: flag("playing", true),
      volume: num(kindRaw.volume, `${where}.kind.volume`, 1), muted: flag("muted", false),
    } : kind === "browser" ? {
      kind, url: s("url"), width: uint("width", 1280), height: uint("height", 720),
      css: s("css"), fps: uint("fps", 30),
      shutdown_when_hidden: flag("shutdown_when_hidden", false),
      refresh_on_activate: flag("refresh_on_activate", false),
      local_html: flag("local_html", false),
      audio_routing: oneOf(kindRaw.audio_routing, ["disabled", "monitor", "stream", "record"] as const,
        "browser.audio_routing", "disabled"),
    } : kind === "screen"
      ? { kind, source_id: s("source_id") }
      : kind === "window"
        ? { kind, source_id: s("source_id"), title: s("title") }
        : kind === "camera"
          ? { kind, device_id: s("device_id") }
          : kind === "image"
            ? { kind, path: s("path") }
            : kind === "text"
              ? {
                  kind,
                  text: s("text"),
                  font_family: kindRaw.font_family == null ? undefined : s("font_family"),
                  font_size: num(kindRaw.font_size, `${where}.kind.font_size`, 32),
                  color: s("color", "#f5f5f7"),
                }
              : kind === "color_card"
                ? { kind, color: s("color", "#2f6fed") }
                : kind === "comment_pin"
                  ? { kind, comment_id: s("comment_id"), author: s("author"), message: s("message") }
                  : { kind, text: s("text"), language: optional(kindRaw.language, `${where}.language`) };

  const t = raw.transform === undefined ? undefined : object(raw.transform, `${where}.transform`);
  const n = (key: string, fallback: number) => (t ? num(t[key], `${where}.transform.${key}`) : fallback);
  const crop = t ? object(t.crop, `${where}.transform.crop`) : {};
  const filters = list(raw.filters, `${where}.filters`).map((f, i) => parseFilter(f, `${where}.filters[${i}]`));
  const id = str(raw.id, `${where}.id`);
  assertUniqueFilterIds(filters, id);
  return sanitizeLayer({
    filters,
    id,
    name: str(raw.name, `${where}.name`),
    group_id: optional(raw.group_id, `${where}.group_id`),
    kind: layerKind,
    transform: {
      x: n("x", 0),
      y: n("y", 0),
      width: n("width", 1920),
      height: n("height", 1080),
      opacity: n("opacity", 1),
      corner_radius: n("corner_radius", 0),
      rotation: n("rotation", 0),
      z_index: t ? integer(t.z_index, `${where}.transform.z_index`, undefined, I32_MAX, -I32_MAX - 1) : 0,
      visible: t ? bool(t.visible, `${where}.transform.visible`) : true,
      locked: t ? bool(t.locked, `${where}.transform.locked`) : false,
      blur_radius: n("blur_radius", 0),
      crop: {
        left: num(crop.left, "crop.left", 0),
        top: num(crop.top, "crop.top", 0),
        right: num(crop.right, "crop.right", 0),
        bottom: num(crop.bottom, "crop.bottom", 0),
      },
    },
  });
}

function parseSlide(raw: Json, index: number): Slide {
  const where = `slides[${index}]`;
  const transition = raw.transition === undefined ? {} : object(raw.transition, `${where}.transition`);
  const stinger = transition.stinger == null ? null : object(transition.stinger, `${where}.transition.stinger`);
  const color = transition.fade_color;
  if (color != null && (!Array.isArray(color) || color.length !== 3)) {
    return fail(`${where}.transition.fade_color must be an RGB triple`);
  }
  const layers = list(raw.layers, `${where}.layers`).map((layer, i) =>
    parseLayer(layer, `${where}.layers[${i}]`),
  );
  unique(layers.map((layer) => layer.id), "layer");
  return {
    id: str(raw.id, `${where}.id`),
    name: str(raw.name, `${where}.name`),
    background: str(raw.background, `${where}.background`, "#101014"),
    layers,
    transition: normalizeTransition({
      ...(stinger && { stinger: {
        path: str(stinger.path, `${where}.stinger.path`),
        cut_point_ms: integer(stinger.cut_point_ms, `${where}.stinger.cut_point_ms`),
        audio_enabled: bool(stinger.audio_enabled, `${where}.stinger.audio_enabled`),
        audio_volume: num(stinger.audio_volume, `${where}.stinger.audio_volume`),
      } }),
      ...(transition.kind !== undefined && { kind: oneOf(transition.kind, TRANSITION_KINDS, `${where}.transition.kind`) }),
      ...(color != null && { fade_color: color.map((c) =>
        integer(c, `${where}.transition.fade_color`, undefined, 255)) as [number, number, number] }),
      duration_ms: Math.min(integer(transition.duration_ms, `${where}.duration_ms`, 450), 60000),
      easing: oneOf(
        transition.easing,
        ["linear", "ease_in_out", "spring"] as const,
        `${where}.easing`,
        "ease_in_out",
      ),
    }),
  };
}

export function parseEncoder(raw: RecordingEncoderConfig, path = "output") {
  const base = defaultRecordingEncoder();
  const mode = oneOf(raw.rate_control, RATE_CONTROL_MODES, path + ".rate_control", base.rate_control);
  const preset = str(raw.encoder_preset, path + ".encoder_preset", base.encoder_preset)
    .replace(/[A-Z]/g, (letter) => letter.toLowerCase());
  const unsigned = (key: keyof RecordingEncoderConfig, fallback?: number) =>
    integer(raw[key], path + "." + key, fallback, key === "crf_or_qp" ? 255 : U32_MAX);
  // Validate each side even when its partner is absent.
  const w = raw.output_width == null ? undefined : unsigned("output_width");
  const h = raw.output_height == null ? undefined : unsigned("output_height");
  const size = w != null && h != null ? clampCanvasSize(w, h) : undefined;
  const tuning = (value: number, key: string, max: number) =>
    clamp(integer(value, path + "." + key, undefined, 255), 0, max);
  const color = oneOf(raw.color_metadata, COLOR_METADATA_MODES, path + ".color_metadata", "auto");
  const vbr = mode === "vbr";
  const target = clamp(unsigned("video_bitrate_kbps", base.video_bitrate_kbps), 100, vbr ? 199999 : 200000);
  return {
    ...(raw.h264_profile != null && { h264_profile: oneOf(raw.h264_profile, H264_PROFILES, path + ".h264_profile") }),
    ...(raw.b_frames != null && { b_frames: tuning(raw.b_frames, "b_frames", 3) }),
    ...(raw.nvenc_multipass != null && { nvenc_multipass: oneOf(raw.nvenc_multipass, NVENC_MULTIPASS, path + ".nvenc_multipass") }),
    ...(raw.nvenc_lookahead != null && { nvenc_lookahead: tuning(raw.nvenc_lookahead, "nvenc_lookahead", 32) }),
    ...(bool(raw.nvenc_spatial_aq, path + ".nvenc_spatial_aq", false) && { nvenc_spatial_aq: true }),
    ...(bool(raw.nvenc_temporal_aq, path + ".nvenc_temporal_aq", false) && { nvenc_temporal_aq: true }),
    ...(color !== "auto" && { color_metadata: color }),
    ...(size && { output_width: Math.max(2, size[0] & ~1), output_height: Math.max(2, size[1] & ~1) }),
    video_bitrate_kbps: target,
    audio_bitrate_kbps: clamp(unsigned("audio_bitrate_kbps", base.audio_bitrate_kbps), 16, 2048),
    keyframe_interval_secs: clamp(unsigned("keyframe_interval_secs", base.keyframe_interval_secs), 1, 10),
    encoder: oneOf(raw.encoder, ENCODERS, path + ".encoder", base.encoder),
    encoder_preset: Object.hasOwn(encoderPresets, preset) ? preset : base.encoder_preset,
    ...(raw.video_codec !== undefined && { video_codec: oneOf(raw.video_codec, VIDEO_CODECS, path + ".video_codec") }),
    ...(raw.audio_codec !== undefined && { audio_codec: oneOf(raw.audio_codec, AUDIO_CODECS, path + ".audio_codec") }),
    ...(mode !== "cbr" && { rate_control: mode }),
    ...(raw.max_bitrate_kbps != null && { max_bitrate_kbps: clamp(unsigned("max_bitrate_kbps"), target + Number(vbr), 200000) }),
    ...(raw.bufsize_kbps != null && { bufsize_kbps: clamp(unsigned("bufsize_kbps"), 100, 400000) }),
    ...(raw.crf_or_qp != null && { crf_or_qp: clamp(unsigned("crf_or_qp"), 0, 51) }),
  };
}

function sparseRecording(profile: RecordingEncoderConfig, keepCodecs = false): RecordingEncoderConfig {
  const defaults: RecordingEncoderConfig = defaultRecordingEncoder();
  return Object.fromEntries(Object.entries(profile).filter(([key, value]) =>
    value != null && (value !== defaults[key as keyof RecordingEncoderConfig]
      || (keepCodecs && (key === "video_codec" || key === "audio_codec")))));
}

/** OutputConfig の型を 1 項目ずつ確認し、flat-core の sanitize と同じ範囲に丸める */
export function parseOutput(raw: Json): OutputConfig {
  const base = defaultOutput();
  const u = (
    key:
      | "width"
      | "height"
      | "fps"
      | "replay_buffer_seconds"
      | "audio_sample_rate"
      | "audio_channels",
    min: number,
    max: number,
    typeMax = U32_MAX,
  ) => clamp(integer(raw[key], `output.${key}`, base[key], typeMax), min, max);
  // Rust と同じく型は確認したうえで、録画・配信の状態は引き継がない
  const split_minutes = Math.min(MAX_RECORD_SPLIT_MINUTES, integer(raw.split_minutes, "output.split_minutes", 0, U32_MAX));
  const split_size_mb = Math.min(MAX_RECORD_SPLIT_SIZE_MB, integer(raw.split_size_mb, "output.split_size_mb", 0, U32_MAX));
  bool(raw.record_enabled, "output.record_enabled", false);
  bool(raw.stream_enabled, "output.stream_enabled", false);
  const encoder = parseEncoder(raw);
  const [width, height] = clampCanvasSize(u("width", 1, U32_MAX), u("height", 1, U32_MAX));
  return {
    width,
    height,
    ...(raw.loudness_target_lufs != null && {
      loudness_target_lufs: clamp(num(raw.loudness_target_lufs, "output.loudness_target_lufs"), -24, -9),
    }),
    record_audio_tracks: (finiteOr(num(raw.record_audio_tracks ?? 1, "output.record_audio_tracks"), 1) & 0x3f) || 1,
    fps: u("fps", 1, 240),
    ...encoder,
    ...(bool(raw.enhanced_rtmp, "output.enhanced_rtmp", false) && { enhanced_rtmp: true }),
    ...(bool(raw.dynamic_bitrate, "output.dynamic_bitrate", false) && { dynamic_bitrate: true }),
    ...(raw.dynamic_bitrate_min_kbps != null && {
      dynamic_bitrate_min_kbps: clamp(integer(raw.dynamic_bitrate_min_kbps,
        "output.dynamic_bitrate_min_kbps", undefined, U32_MAX), 100, encoder.video_bitrate_kbps),
    }),
    ...(raw.recording_encoder != null && {
      recording_encoder: sparseRecording(parseEncoder(
        object(raw.recording_encoder, "output.recording_encoder"), "output.recording_encoder"), raw.enhanced_rtmp === true),
    }),
    audio_sample_rate: u("audio_sample_rate", 8000, 192000),
    audio_channels: u("audio_channels", 1, 8, U16_MAX),
    ...(bool(raw.auto_remux_mp4, "output.auto_remux_mp4", false) && { auto_remux_mp4: true }),
    ...(split_minutes && { split_minutes }),
    ...(split_size_mb && { split_size_mb }),
    record_format: oneOf(raw.record_format, RECORD_FORMATS, "output.record_format", base.record_format),
    replay_buffer_seconds: u("replay_buffer_seconds", 5, 300),
    record_enabled: false,
    stream_enabled: false,
    record_path: str(raw.record_path, "output.record_path", base.record_path),
    rtmp_url: typeof raw.rtmp_url === "string" && hasWhipScheme(raw.rtmp_url) ? storedWhip(raw.rtmp_url) || null : optional(raw.rtmp_url, "output.rtmp_url"),
  };
}

export function parseDirector(raw: Json): DirectorConfig {
  const { smart_zoom: zoom, keystroke_overlay: hud, auto_highlight: auto, privacy_guard: guard } = defaultDirector();
  const z = object(raw.smart_zoom ?? {}, "smart_zoom");
  const k = object(raw.keystroke_overlay ?? {}, "keystroke_overlay");
  const a = object(raw.auto_highlight ?? {}, "auto_highlight");
  const g = raw.privacy_guard === undefined ? {} : object(raw.privacy_guard, "privacy_guard");
  const words = g.sensitive_window_keywords === undefined ? guard.sensitive_window_keywords : g.sensitive_window_keywords;
  if (!Array.isArray(words)) return fail("sensitive_window_keywords must be an array");
  const keywords = words.map((word, i) => {
    const clean = str(word, `sensitive_window_keywords[${i}]`).replace(/\p{Cc}/gu, "")
      .replace(/^\p{White_Space}+/u, "");
    return Array.from(clean).slice(0, 64).join("").replace(/\p{White_Space}+$/u, "");
  }).filter(Boolean).slice(0, 32);
  const bounded = (value: unknown, key: string, fallback: number, min: number, max: number, invalid = fallback) =>
    clamp(value === null ? invalid : finiteOr(num(value, key, fallback), invalid), min, max);
  const position = str(k.position, "position", hud.position);
  return {
    smart_zoom: {
      enabled: bool(z.enabled, "smart_zoom.enabled", false),
      scale: bounded(z.scale, "scale", zoom.scale, 1, 3, 1),
      focus_x: bounded(z.focus_x, "focus_x", zoom.focus_x, 0, 1),
      focus_y: bounded(z.focus_y, "focus_y", zoom.focus_y, 0, 1),
      smoothing: bounded(z.smoothing, "smoothing", zoom.smoothing, 0.05, 1),
    },
    keystroke_overlay: {
      enabled: bool(k.enabled, "keystroke_overlay.enabled", false),
      position: position === "bottom_left" || position === "bottom_right" ? position : hud.position,
      font_size: Math.round(bounded(k.font_size, "font_size", hud.font_size, 14, 48)),
      fade_ms: Math.round(bounded(k.fade_ms, "fade_ms", hud.fade_ms, 500, 5000)),
    },
    privacy_guard: {
      enabled: bool(g.enabled, "privacy_guard.enabled", guard.enabled),
      blur_notifications: bool(g.blur_notifications, "blur_notifications", guard.blur_notifications),
      sensitive_window_keywords: keywords,
      blur_strength: clamp(integer(g.blur_strength, "blur_strength", guard.blur_strength, 255), 4, 48),
    },
    auto_highlight: {
      enabled: bool(a.enabled, "auto_highlight.enabled", false),
      audio_peak_db: bounded(a.audio_peak_db, "audio_peak_db", auto.audio_peak_db, -30, 0),
      chat_rate_per_min: Math.round(bounded(a.chat_rate_per_min, "chat_rate_per_min", auto.chat_rate_per_min, 1, 300)),
      cooldown_sec: Math.round(bounded(a.cooldown_sec, "cooldown_sec", auto.cooldown_sec, 5, 300)),
    },
  };
}

/** Match serde skip_serializing_if while keeping explicit defaults in the editor. */
export function serializeProject(project: Project): string {
  const { stream_targets, ...rest } = project;
  if (rest.subtitle_style === "classic") delete rest.subtitle_style;
  rest.slides = project.slides.map(slide => ({ ...slide, transition: normalizeTransition(slide.transition) }));
  rest.audio_sources = project.audio_sources.map(sanitizeAudio);
  rest.output = sparseQuality(project.output);
  if (rest.output.rtmp_url && /^(?:srt|whips?):\/\//i.test(rest.output.rtmp_url.trim())) {
    rest.output.rtmp_url = streamUrlBaseForStorage(rest.output.rtmp_url) || null;
  }
  if (!rest.output.auto_remux_mp4) delete rest.output.auto_remux_mp4;
  if (!rest.output.split_minutes) delete rest.output.split_minutes;
  if (!rest.output.split_size_mb) delete rest.output.split_size_mb;
  if (!rest.output.enhanced_rtmp) delete rest.output.enhanced_rtmp;
  if (!rest.output.dynamic_bitrate) delete rest.output.dynamic_bitrate;
  if (rest.output.dynamic_bitrate_min_kbps == null) {
    delete rest.output.dynamic_bitrate_min_kbps;
    if (rest.output.rate_control === "cbr") delete rest.output.rate_control;
  } else {
    // Keep the mode explicit alongside a saved floor, including dormant CQP.
    rest.output.rate_control ??= "cbr";
    rest.output.dynamic_bitrate_min_kbps = clamp(rest.output.dynamic_bitrate_min_kbps, 100, rest.output.video_bitrate_kbps);
  }
  // Keep explicit streaming codecs when two independent profiles are present.
  if (rest.output.recording_encoder) {
    rest.output.recording_encoder = sparseRecording(withoutStreamingOptions(sparseQuality(rest.output.recording_encoder)), rest.output.enhanced_rtmp);
  } else {
    delete rest.output.recording_encoder;
    if (rest.output.video_codec === "h264") delete rest.output.video_codec;
    if (rest.output.audio_codec === "aac") delete rest.output.audio_codec;
  }
  const targets = sanitizeTargets(stream_targets);
  const entries: [string, unknown][] = Object.entries(rest);
  if (targets.length) {
    const index = entries.findIndex(([key]) => key === "macros");
    entries.splice(index < 0 ? entries.length : index + 1, 0, ["stream_targets", targets]);
  }
  const defaults = defaultDirector();
  return JSON.stringify(Object.fromEntries(entries), (key, value) => {
    if (key === "kind" && value?.kind === "browser") return sparseBrowser(value);
    if (key === "font_family") return normalizeFontFamily(value);
    if (key === "kind" && value === "magic_move") return undefined;
    if ((key === "soundboard" || key === "macros") && !value?.length) return undefined;
    if ((key === "record_tracks" || key === "record_audio_tracks") && value === 1) return undefined;
    if (key === "smart_zoom" || key === "keystroke_overlay" || key === "auto_highlight" || key === "privacy_guard") {
      if (Object.entries(defaults[key]).every(([field, expected]) =>
        Array.isArray(expected) ? JSON.stringify(value[field]) === JSON.stringify(expected) : value[field] === expected)) return undefined;
    }
    return value;
  }, 2);
}

function parseStep(step: Json): MacroStep {
  const type = step.type;
  switch (type) {
    case "switch_slide": return { type, slide_id: str(step.slide_id, "slide_id") };
    case "play_sound": return { type, pad_id: str(step.pad_id, "pad_id") };
    case "set_layer_visible": return { type, layer_id: str(step.layer_id, "layer_id"), visible: bool(step.visible, "visible") };
    case "set_audio_mute": return { type, channel_id: str(step.channel_id, "channel_id"), muted: bool(step.muted, "muted") };
    case "delay": return { type, ms: Math.min(10000, integer(step.ms, "ms", undefined, U32_MAX)) };
    default: return fail("unknown macro step");
  }
}

function identity(item: Json, fallback: string) {
  const id = str(item.id, "id");
  const name = str(item.name, "name");
  const key = id.trim() ? id : fallback;
  return { id: key, name: name.trim() ? name : key };
}

export function parsePad(item: Json, index: number): SoundPad {
  const kind = object(item.kind, "kind");
  const type = oneOf(kind.type, ["chime", "applause", "drumroll", "alert", "file"] as const, "kind.type");
  const routing = object(item.routing, "routing");
  return {
    ...identity(item, `pad-${index + 1}`),
    kind: type === "file" ? { type, path: str(kind.path, "path") } : { type },
    gain_db: clamp(finiteOr(num(item.gain_db, "gain_db"), 0), -60, 12),
    routing: {
      monitor: bool(routing.monitor, "monitor", true),
      stream: bool(routing.stream, "stream", true),
      record: bool(routing.record, "record", true),
    },
  };
}

export function parseMacro(item: Json, index: number): StudioMacro {
  if (!Array.isArray(item.steps)) return fail("steps must be an array");
  return { ...identity(item, `macro-${index + 1}`), steps: list(item.steps, "steps").slice(0, 32).map(parseStep) };
}

export function parseProject(json: string): Project {
  let parsed: unknown;
  try {
    parsed = JSON.parse(json);
  } catch (error) {
    throw new Error(`failed to serialize project: ${(error as Error).message}`);
  }
  const raw = object(parsed, "project");
  const base = emptyProject();
  const int = (value: unknown, where: string, fallback: number, min: number, max: number) =>
    clamp(integer(value, where, fallback, U32_MAX), min, max);
  const output = raw.output === undefined ? {} : object(raw.output, "output");
  const dual = raw.dual_canvas === undefined ? {} : object(raw.dual_canvas, "dual_canvas");
  const defaults = defaultDualCanvas();
  const spec = (value: unknown, fallback: (typeof defaults)["landscape"], where: string) => {
    const s = value === undefined ? {} : object(value, where);
    const [width, height] = clampCanvasSize(
      int(s.width, `${where}.width`, fallback.width, 1, U32_MAX),
      int(s.height, `${where}.height`, fallback.height, 1, U32_MAX),
    );
    return {
      width,
      height,
      fps: int(s.fps, `${where}.fps`, fallback.fps, 1, 240),
      enabled: bool(s.enabled, `${where}.enabled`, fallback.enabled),
    };
  };

  // 0 は既定値にしてから、flat-core と同じく出力キャンバスの上限へ丸める
  const [canvasWidth, canvasHeight] = clampCanvasSize(
    int(raw.canvas_width, "canvas_width", base.canvas_width, 0, U32_MAX) || 1920,
    int(raw.canvas_height, "canvas_height", base.canvas_height, 0, U32_MAX) || 1080,
  );
  const project: Project = {
    ...parseDirector(raw),
    ...(raw.soundboard !== undefined && { soundboard: list(raw.soundboard, "soundboard").slice(0, 32).map(parsePad) }),
    ...(raw.macros !== undefined && { macros: list(raw.macros, "macros").slice(0, 32).map(parseMacro) }),
    ...(raw.stream_targets !== undefined && { stream_targets: sanitizeTargets(raw.stream_targets) }),
    name: str(raw.name, "name", "Untitled").trim() || "Untitled",
    canvas_width: canvasWidth,
    canvas_height: canvasHeight,
    slides: list(raw.slides, "slides").map(parseSlide),
    audio_sources: list(raw.audio_sources, "audio_sources").map((s, i) => {
      const where = `audio_sources[${i}]`;
      const device = isObject(s.kind) && s.kind.kind === "device" && typeof s.kind.device_id === "string"
        ? s.kind.device_id : undefined;
      const buses = s.buses === undefined ? {} : object(s.buses, `${where}.buses`);
      return sanitizeAudio({
        plugin_chain: s.plugin_chain,
        record_tracks: num(s.record_tracks ?? 1, `${where}.record_tracks`),
        id: str(s.id, `${where}.id`),
        name: str(s.name, `${where}.name`),
        app_name: optional(s.app_name, `${where}.app_name`),
        device_spec: optional(s.device_spec ?? device, `${where}.device_spec`),
        kind: oneOf(
          device === undefined ? s.kind : "system_audio",
          ["microphone", "system_audio", "application", "virtual"] as const,
          `${where}.kind`,
          "virtual",
        ),
        gain_db: num(s.gain_db, `${where}.gain_db`, 0),
        muted: bool(s.muted, `${where}.muted`, false),
        buses: {
          monitor: bool(buses.monitor, `${where}.monitor`, true),
          stream: bool(buses.stream, `${where}.stream`, true),
          record: bool(buses.record, `${where}.record`, true),
        },
        dsp_preset: oneOf(
          s.dsp_preset,
          ["off", "talk", "game", "music"] as const,
          `${where}.dsp_preset`,
          "off",
        ),
        ducking_enabled: bool(s.ducking_enabled, `${where}.ducking_enabled`, false),
        ducking_amount_db: num(s.ducking_amount_db, `${where}.ducking_amount_db`, -12),
        ducking_threshold_db: num(s.ducking_threshold_db, `${where}.ducking_threshold_db`, -32),
        noise_gate_db: num(s.noise_gate_db, `${where}.noise_gate_db`, -50),
        sync_offset_ms: integer(s.sync_offset_ms, `${where}.sync_offset_ms`, 0, U32_MAX, -I32_MAX - 1),
        balance: num(s.balance, `${where}.balance`, 0),
        mono_downmix: bool(s.mono_downmix, `${where}.mono_downmix`, false),
        pre_gain_db: num(s.pre_gain_db, `${where}.pre_gain_db`, 0),
        invert_polarity: bool(s.invert_polarity, `${where}.invert_polarity`, false),
        high_pass_hz: num(s.high_pass_hz, `${where}.high_pass_hz`, 0),
        low_pass_hz: num(s.low_pass_hz, `${where}.low_pass_hz`, 0),
        expander_threshold_db: num(s.expander_threshold_db, `${where}.expander_threshold_db`, -80),
        expander_ratio: num(s.expander_ratio, `${where}.expander_ratio`, 1),
        noise_suppression: num(s.noise_suppression, `${where}.noise_suppression`, 0),
        eq_low_db: num(s.eq_low_db, `${where}.eq_low_db`, 0),
        eq_mid_db: num(s.eq_mid_db, `${where}.eq_mid_db`, 0),
        eq_high_db: num(s.eq_high_db, `${where}.eq_high_db`, 0),
        limiter_enabled: bool(s.limiter_enabled, `${where}.limiter_enabled`, true),
      });
    }),
    output: parseOutput(output),
    dual_canvas: {
      landscape: spec(dual.landscape, defaults.landscape, "dual_canvas.landscape"),
      portrait: spec(dual.portrait, defaults.portrait, "dual_canvas.portrait"),
      auto_reframe: bool(dual.auto_reframe, "dual_canvas.auto_reframe", true),
    },
    comments: list(raw.comments, "comments").map((c) => ({
      id: str(c.id, "comment.id"),
      author: str(c.author, "comment.author", ""),
      message: str(c.message, "comment.message", ""),
      platform: str(c.platform, "comment.platform", ""),
      timestamp_ms: integer(c.timestamp_ms, "comment.timestamp_ms", 0),
      pinned: bool(c.pinned, "comment.pinned", false),
    })),
    topics: list(raw.topics, "topics").map((t) => ({
      id: str(t.id, "topic.id"),
      title: str(t.title, "topic.title"),
      description: str(t.description, "topic.description", ""),
      color: str(t.color, "topic.color", ""),
    })),
    highlights: list(raw.highlights, "highlights").map((h) => ({
      id: str(h.id, "highlight.id"),
      timestamp_ms: integer(h.timestamp_ms, "highlight.timestamp_ms"),
      label: str(h.label, "highlight.label", ""),
      duration_ms: integer(h.duration_ms, "highlight.duration_ms", 0),
    })),
    subtitle_style: oneOf(raw.subtitle_style, SUBTITLE_STYLES, "subtitle_style", "classic"),
    subtitles: list(raw.subtitles, "subtitles").map((s) => {
      const start_ms = integer(s.start_ms, "subtitle.start_ms");
      return {
        id: str(s.id, "subtitle.id"),
        start_ms,
        end_ms: Math.max(start_ms, integer(s.end_ms, "subtitle.end_ms")),
        text: str(s.text, "subtitle.text"),
        language: optional(s.language, "subtitle.language"),
        translation: optional(s.translation, "subtitle.translation"),
        ...(s.speaker === undefined || s.speaker === null
          ? {}
          : { speaker: str(s.speaker, "subtitle.speaker") }),
      };
    }),
  };
  unique(project.slides.map((slide) => slide.id), "slide");
  unique(project.audio_sources.map((source) => source.id), "audio source");
  return project;
}
