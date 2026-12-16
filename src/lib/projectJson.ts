// Project::from_json 相当(ブラウザ単体実行用)。壊れた入力は文字列の Error で拒否する。
import { defaultDualCanvas, defaultOutput, emptyProject } from "./presets";
import { clamp, sanitizeAudio, sanitizeLayer } from "./scene";
import type { LayerKindName, OutputConfig, Project, Slide, VideoEncoderKind } from "./types";

type Json = Record<string, unknown>;

const LAYER_KINDS: LayerKindName[] = [
  "screen",
  "window",
  "camera",
  "image",
  "text",
  "color_card",
  "comment_pin",
  "subtitle_overlay",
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

const unique = (ids: string[], what: string) => {
  if (new Set(ids).size !== ids.length) fail(`Duplicate ${what} id`);
};

function parseLayer(raw: Json, where: string) {
  const kindRaw = object(raw.kind, `${where}.kind`);
  const kind = oneOf(kindRaw.kind, LAYER_KINDS, `${where}.kind.kind`);
  const s = (key: string, fallback = "") => str(kindRaw[key], `${where}.kind.${key}`, fallback);
  const layerKind =
    kind === "screen"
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
  return sanitizeLayer({
    id: str(raw.id, `${where}.id`),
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
  const layers = list(raw.layers, `${where}.layers`).map((layer, i) =>
    parseLayer(layer, `${where}.layers[${i}]`),
  );
  unique(layers.map((layer) => layer.id), "layer");
  return {
    id: str(raw.id, `${where}.id`),
    name: str(raw.name, `${where}.name`),
    background: str(raw.background, `${where}.background`, "#101014"),
    layers,
    transition: {
      duration_ms: Math.min(integer(transition.duration_ms, `${where}.duration_ms`, 450), 60000),
      easing: oneOf(
        transition.easing,
        ["linear", "ease_in_out", "spring"] as const,
        `${where}.easing`,
        "ease_in_out",
      ),
    },
  };
}

/** OutputConfig の型を 1 項目ずつ確認し、flat-core の sanitize と同じ範囲に丸める */
function parseOutput(raw: Json): OutputConfig {
  const base = defaultOutput();
  const u = (
    key:
      | "width"
      | "height"
      | "fps"
      | "video_bitrate_kbps"
      | "audio_bitrate_kbps"
      | "audio_sample_rate"
      | "audio_channels",
    min: number,
    max: number,
    typeMax = U32_MAX,
  ) => clamp(integer(raw[key], `output.${key}`, base[key], typeMax), min, max);
  // Rust と同じく型は確認したうえで、録画・配信の状態は引き継がない
  bool(raw.record_enabled, "output.record_enabled", false);
  bool(raw.stream_enabled, "output.stream_enabled", false);
  const [width, height] = clampCanvasSize(u("width", 1, U32_MAX), u("height", 1, U32_MAX));
  return {
    width,
    height,
    fps: u("fps", 1, 240),
    video_bitrate_kbps: u("video_bitrate_kbps", 100, 200000),
    audio_bitrate_kbps: u("audio_bitrate_kbps", 16, 2048),
    audio_sample_rate: u("audio_sample_rate", 8000, 192000),
    audio_channels: u("audio_channels", 1, 8, U16_MAX),
    encoder: oneOf(raw.encoder, ENCODERS, "output.encoder", base.encoder),
    record_enabled: false,
    stream_enabled: false,
    record_path: str(raw.record_path, "output.record_path", base.record_path),
    rtmp_url: optional(raw.rtmp_url, "output.rtmp_url"),
  };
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
    name: str(raw.name, "name", "Untitled").trim() || "Untitled",
    canvas_width: canvasWidth,
    canvas_height: canvasHeight,
    slides: list(raw.slides, "slides").map(parseSlide),
    audio_sources: list(raw.audio_sources, "audio_sources").map((s, i) => {
      const where = `audio_sources[${i}]`;
      const buses = s.buses === undefined ? {} : object(s.buses, `${where}.buses`);
      return sanitizeAudio({
        id: str(s.id, `${where}.id`),
        name: str(s.name, `${where}.name`),
        app_name: optional(s.app_name, `${where}.app_name`),
        kind: oneOf(
          s.kind,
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
        noise_gate_db: num(s.noise_gate_db, `${where}.noise_gate_db`, -50),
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
    subtitles: list(raw.subtitles, "subtitles").map((s) => {
      const start_ms = integer(s.start_ms, "subtitle.start_ms");
      return {
        id: str(s.id, "subtitle.id"),
        start_ms,
        end_ms: Math.max(start_ms, integer(s.end_ms, "subtitle.end_ms")),
        text: str(s.text, "subtitle.text"),
        language: optional(s.language, "subtitle.language"),
        translation: optional(s.translation, "subtitle.translation"),
      };
    }),
  };
  unique(project.slides.map((slide) => slide.id), "slide");
  unique(project.audio_sources.map((source) => source.id), "audio source");
  return project;
}
