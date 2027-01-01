// flat-core (model.rs / magic_move.rs / snap.rs) と engine.rs の add_overlays を写した純関数。
import { normalizePluginChain } from "./audioPlugins";
import type {
  AudioSourceConfig,
  CommentItem,
  Easing,
  Layer,
  LayerKind,
  LayerFilterKind,
  LiveSubtitleState,
  MagicMoveTransition,
  StingerConfig,
  ProgramTakeOptions,
  StudioModeState,
  OutputConfig,
  Project,
  Rect,
  Slide,
  SubtitleStyle,
  SnapResult,
  Transform,
  Widget,
} from "./types";

export const clamp = (value: number, min: number, max: number) =>
  Math.min(max, Math.max(min, value));

export const finiteOr = (value: number, fallback: number) =>
  Number.isFinite(value) ? value : fallback;

export const SNAP_THRESHOLD = 14;
export const PRIVACY_GROUP = "privacy";
/** x/y/width/height の絶対値上限(flat-core model.rs の COORD_LIMIT と同じ値) */
export const COORD_LIMIT = 1_000_000;
/**
 * Magic Move の目隠し外接矩形(union)の width/height 上限(flat-core model.rs の MAGIC_UNION_EXTENT_LIMIT と同じ値)。
 * union は x/y が ±COORD_LIMIT、両端の右端・下端が最大 2×COORD_LIMIT なので幅は最大 3×COORD_LIMIT。
 * COORD_LIMIT で切り詰めると遠い左端から伸びる union の右端が手前にずれ、秘密が露出する
 */
export const MAGIC_UNION_EXTENT_LIMIT = 4 * COORD_LIMIT;

export function defaultTransform(patch: Partial<Transform> = {}): Transform {
  return {
    x: 0,
    y: 0,
    width: 1920,
    height: 1080,
    opacity: 1,
    corner_radius: 0,
    rotation: 0,
    z_index: 0,
    visible: true,
    locked: false,
    blur_radius: 0,
    crop: { left: 0, top: 0, right: 0, bottom: 0 },
    ...patch,
  };
}

export function sanitizeTransform(input: Transform): Transform {
  const crop = {
    left: clamp(finiteOr(input.crop.left, 0), 0, 1),
    top: clamp(finiteOr(input.crop.top, 0), 0, 1),
    right: clamp(finiteOr(input.crop.right, 0), 0, 1),
    bottom: clamp(finiteOr(input.crop.bottom, 0), 0, 1),
  };
  if (crop.left + crop.right > 1) {
    const sum = crop.left + crop.right;
    crop.left /= sum;
    crop.right /= sum;
  }
  if (crop.top + crop.bottom > 1) {
    const sum = crop.top + crop.bottom;
    crop.top /= sum;
    crop.bottom /= sum;
  }
  return {
    ...input,
    x: clamp(finiteOr(input.x, 0), -COORD_LIMIT, COORD_LIMIT),
    y: clamp(finiteOr(input.y, 0), -COORD_LIMIT, COORD_LIMIT),
    width: clamp(finiteOr(input.width, 0), 0, COORD_LIMIT),
    height: clamp(finiteOr(input.height, 0), 0, COORD_LIMIT),
    opacity: clamp(finiteOr(input.opacity, 1), 0, 1),
    corner_radius: Math.max(0, finiteOr(input.corner_radius, 0)),
    rotation: finiteOr(input.rotation, 0),
    z_index: Math.round(finiteOr(input.z_index, 0)),
    blur_radius: clamp(finiteOr(input.blur_radius, 0), 0, 512),
    crop,
  };
}

export const cleanRoomId = (id: string) => id.replace(/[^a-zA-Z0-9_-]/g, "").slice(0, 64);
export const cleanGuestName = (name: string) => Array.from(name.replace(/\p{Cc}/gu, "")).slice(0, 80).join("");

export const validBrowserUrl = (url: string) =>
  url === "" || url.startsWith("https://") || url.startsWith("http://");

export const filterDefaults = {
  chroma_key: { type: "chroma_key", key_color: "#00b140", similarity: 0.35, smoothness: 0.1, spill: 0.2 },
  color_correction: { type: "color_correction", brightness: 0, contrast: 0, saturation: 0, gamma: 1 },
  sharpen: { type: "sharpen", amount: 0.5 },
  flip: { type: "flip", horizontal: false, vertical: false },
  luma_key: { type: "luma_key", luma_min: 0, luma_max: 1, luma_min_smooth: 0, luma_max_smooth: 0 },
  color_key: { type: "color_key", key_color: [0, 177, 64], similarity: 0.1, smoothness: 0.1 },
  color_grade: { type: "color_grade", preset: "sepia", intensity: 1 },
  scroll: { type: "scroll", offset_x: 0, offset_y: 0 },
  vignette: { type: "vignette", strength: 0.5, softness: 0.5 },
  background_removal: { type: "background_removal", mode: "transparent", strength: 1,
    edge_feather: 0.25, temporal_smoothing: 0.5, background_blur: 0.5, background_color: "#00b140" },
} satisfies Record<LayerFilterKind["type"], LayerFilterKind>;

const keyColor = (color: string) => /^#[0-9a-f]{6}$/i.test(color) ? color : filterDefaults.chroma_key.key_color;

function sanitizeFilter(k: LayerFilterKind): LayerFilterKind {
  const limit = (v: number, fallback: number, min = 0, max = 1) => clamp(finiteOr(v, fallback), min, max);
  switch (k.type) {
    case "luma_key": {
      const min = limit(k.luma_min, 0);
      return { type: k.type, luma_min: min, luma_max: limit(k.luma_max, 1, min),
        luma_min_smooth: limit(k.luma_min_smooth, 0), luma_max_smooth: limit(k.luma_max_smooth, 0) };
    }
    case "color_key": {
      const byte = (i: number) => Math.round(limit(k.key_color[i]!, filterDefaults.color_key.key_color[i]!, 0, 255));
      return { type: k.type, key_color: [byte(0), byte(1), byte(2)],
        similarity: limit(k.similarity, 0.1), smoothness: limit(k.smoothness, 0.1) };
    }
    case "color_grade":
      return { ...k, intensity: limit(k.intensity, 1) };
    case "scroll":
      return { type: k.type, offset_x: limit(k.offset_x, 0, -1), offset_y: limit(k.offset_y, 0, -1) };
    case "vignette":
      return { type: k.type, strength: limit(k.strength, 0.5), softness: limit(k.softness, 0.5) };
    case "background_removal": {
      const d = filterDefaults.background_removal;
      const unit = (v: number, fallback: number, max = 1) =>
        limit(Number.isFinite(Math.fround(v)) ? v : fallback, fallback, 0, max);
      return { ...k, strength: unit(k.strength, d.strength),
        edge_feather: unit(k.edge_feather, d.edge_feather),
        temporal_smoothing: unit(k.temporal_smoothing, d.temporal_smoothing, 0.95),
        background_blur: unit(k.background_blur, d.background_blur),
        background_color: keyColor(k.background_color) };
    }
    case "chroma_key": {
      const d = filterDefaults.chroma_key;
      return {
        type: k.type,
        key_color: keyColor(k.key_color),
        similarity: limit(k.similarity, d.similarity),
        smoothness: limit(k.smoothness, d.smoothness),
        spill: limit(k.spill, d.spill),
      };
    }
    case "color_correction":
      return {
        type: k.type,
        brightness: limit(k.brightness, 0, -1),
        contrast: limit(k.contrast, 0, -1),
        saturation: limit(k.saturation, 0, -1),
        gamma: limit(k.gamma, 1, 0.1, 3),
      };
    case "sharpen":
      return { type: k.type, amount: limit(k.amount, filterDefaults.sharpen.amount, 0, 2) };
    case "flip":
      return { ...k };
  }
}

export const widgetLabels = {
  countdown: "まもなく配信開始",
  stopwatch: "経過時間",
  chat_alert: "NEW COMMENT",
};

export const defaultWidget = (): Widget => ({
  kind: "widget", widget_kind: "countdown", label: widgetLabels.countdown,
  duration_sec: 300, running: false, elapsed_ms: 0,
  accent_color: [122, 167, 255, 255], bg_color: [15, 18, 23, 224], text_color: [233, 236, 242, 255],
});

export function widgetElapsed(widget: Widget, now: number) {
  const delta = widget.running ? Math.max(0, now - (widget.started_at_ms ?? now)) : 0;
  return clamp(widget.elapsed_ms + delta, 0, 86_400_000);
}

export function formatWidgetClock(widget: Widget, now = Date.now()) {
  if (widget.widget_kind === "chat_alert") return "";
  const elapsed = Math.floor(widgetElapsed(widget, now) / 1000);
  const seconds = widget.widget_kind === "countdown"
    ? Math.max(0, clamp(widget.duration_sec, 1, 86400) - elapsed) : elapsed;
  const fields = [Math.floor(seconds / 60) % 60, seconds % 60];
  if (seconds >= 3600) fields.unshift(Math.floor(seconds / 3600));
  return fields.map((value) => String(value).padStart(2, "0")).join(":");
}

/** Match Rust str::trim (Unicode White_Space, excluding the BOM). */
export function normalizeFontFamily(value?: string | null): string | undefined {
  if (value == null) return undefined;
  if (typeof value !== "string" || /\p{Cs}/u.test(value)) throw new Error("Invalid font_family");
  // Stop after 128 retained scalars even for an unusually large import.
  let clean = "";
  let count = 0;
  for (const ch of value) {
    if (/\p{Cc}/u.test(ch) || (!count && /\p{White_Space}/u.test(ch))) continue;
    clean += ch;
    if (++count === 128) break;
  }
  return clean.replace(/\p{White_Space}+$/u, "") || undefined;
}

export function sparseBrowser(kind: Extract<LayerKind, { kind: "browser" }>) {
  const { url, width, height, css, fps, audio_routing } = kind;
  return {
    kind: "browser" as const, url, width, height, css, fps,
    ...(kind.shutdown_when_hidden === true && { shutdown_when_hidden: true }),
    ...(kind.refresh_on_activate === true && { refresh_on_activate: true }),
    ...(audio_routing && ["monitor", "stream", "record"].includes(audio_routing) && { audio_routing }),
    ...(kind.local_html === true && { local_html: true }),
  };
}

export function sanitizeLayer(layer: Layer): Layer {
  let { kind } = layer;
  if (kind.kind === "widget") {
    kind = {
      ...kind,
      duration_sec: clamp(Math.round(finiteOr(kind.duration_sec, 300)), 1, 86400),
      elapsed_ms: clamp(Math.round(finiteOr(kind.elapsed_ms, 0)), 0, 86_400_000),
    };
  } else if (kind.kind === "text") {
    const family = normalizeFontFamily(kind.font_family);
    kind = { ...kind, font_size: clamp(finiteOr(kind.font_size, 32), 1, 1024) };
    if (family) kind.font_family = family;
    else delete kind.font_family;
  } else if (kind.kind === "media") {
    kind = { ...kind, path: kind.path.replace(/\p{Cc}/gu, ""), volume: clamp(finiteOr(kind.volume, 1), 0, 2) };
  } else if (kind.kind === "guest") {
    const url = kind.invite_url.replace(/\p{Cc}/gu, "");
    kind = { ...kind, room_id: cleanRoomId(kind.room_id) || "room", guest_name: cleanGuestName(kind.guest_name),
      invite_url: validBrowserUrl(url) ? url : "" };
  } else if (kind.kind === "browser") {
    const url = kind.url.replace(/\p{Cc}/gu, "");
    kind = {
      ...sparseBrowser(kind),
      url: validBrowserUrl(url) ? url : "",
      width: clamp(Math.round(finiteOr(kind.width, 1280)), 64, 3840),
      height: clamp(Math.round(finiteOr(kind.height, 720)), 64, 3840),
      fps: clamp(Math.round(finiteOr(kind.fps, 30)), 1, 60),
    };
  }
  const { filters, ...base } = layer;
  return {
    ...base, group_id: layer.group_id ?? null, transform: sanitizeTransform(layer.transform), kind,
    ...(filters?.length ? { filters: filters.map((f) => ({ ...f, kind: sanitizeFilter(f.kind) })) } : {}),
  };
}

export function withLoudnessTarget(output: OutputConfig, target: number | null): OutputConfig {
  const next = { ...output };
  if (target === null || !Number.isFinite(target)) delete next.loudness_target_lufs;
  else next.loudness_target_lufs = clamp(target, -24, -9);
  return next;
}

export function sanitizeAudio(
  source: Omit<AudioSourceConfig, "plugin_chain"> & { plugin_chain?: unknown },
): AudioSourceConfig {
  const { device_spec, plugin_chain, ...rest } = source;
  const slots = normalizePluginChain(plugin_chain);
  rest.record_tracks = finiteOr(source.record_tracks ?? 1, 1) & 0x3f;
  for (const key of ["sync_offset_ms", "balance", "eq_low_db", "eq_mid_db", "eq_high_db"] as const) {
    const value = finiteOr(source[key] ?? 0, 0);
    const limit = key === "balance" ? 1 : 12;
    const next = key === "sync_offset_ms" ? clamp(Math.round(value), 0, 2000) : clamp(value, -limit, limit);
    if (next) rest[key] = next;
    else delete rest[key];
  }
  for (const [key, fallback, min, max] of [
    ["ducking_amount_db", -12, -30, 0], ["ducking_threshold_db", -32, -60, -6],
    ["pre_gain_db", 0, -30, 30], ["high_pass_hz", 0, 20, 500], ["low_pass_hz", 0, 1000, 20000],
    ["expander_threshold_db", -80, -80, 0], ["expander_ratio", 1, 1, 10], ["noise_suppression", 0, 0, 1],
  ] as const) {
    const value = finiteOr(source[key] ?? fallback, fallback);
    const next = key.endsWith("_hz") && value <= 0 ? 0 : clamp(value, min, max);
    if (next === fallback) delete rest[key];
    else rest[key] = next;
  }
  if (source.ducking_enabled !== true) delete rest.ducking_enabled;
  if (source.invert_polarity !== true) delete rest.invert_polarity;
  if (source.mono_downmix !== true) delete rest.mono_downmix;
  // model.rs の sanitize と同じく、空になった指定は項目ごと落とす
  const cleaned = device_spec?.replace(/\p{Cc}/gu, "").trim();
  const spec = cleaned?.startsWith("dshow:") && cleaned !== device_spec ? "dshow:" : cleaned;
  return {
    ...rest,
    ...(spec ? { device_spec: spec } : {}),
    ...(slots.length ? { plugin_chain: slots } : {}),
    gain_db: clamp(finiteOr(source.gain_db, 0), -96, 24),
    noise_gate_db: clamp(finiteOr(source.noise_gate_db, -50), -120, -1),
  };
}

export function ease(easing: Easing, t: number): number {
  const x = Number.isFinite(t) ? clamp(t, 0, 1) : 0;
  if (easing === "linear") return x;
  if (easing === "ease_in_out") return x * x * (3 - 2 * x);
  if (x <= 0) return 0;
  if (x >= 1) return 1;
  return clamp(1 - Math.exp(-6 * x) * Math.cos(8 * x), 0, 1);
}

const lerp = (a: number, b: number, t: number) => a + (b - a) * t;

function lerpTransform(a: Transform, b: Transform, p: number): Transform {
  return {
    x: lerp(a.x, b.x, p),
    y: lerp(a.y, b.y, p),
    width: Math.max(0, lerp(a.width, b.width, p)),
    height: Math.max(0, lerp(a.height, b.height, p)),
    opacity: clamp(lerp(a.opacity, b.opacity, p), 0, 1),
    corner_radius: Math.max(0, lerp(a.corner_radius, b.corner_radius, p)),
    rotation: lerp(a.rotation, b.rotation, p),
    z_index: Math.round(lerp(a.z_index, b.z_index, p)),
    visible: a.visible || b.visible,
    locked: b.locked,
    blur_radius: Math.max(0, lerp(a.blur_radius, b.blur_radius, p)),
    crop: {
      left: clamp(lerp(a.crop.left, b.crop.left, p), 0, 1),
      top: clamp(lerp(a.crop.top, b.crop.top, p), 0, 1),
      right: clamp(lerp(a.crop.right, b.crop.right, p), 0, 1),
      bottom: clamp(lerp(a.crop.bottom, b.crop.bottom, p), 0, 1),
    },
  };
}

export function interpolateSlides(from: Slide, to: Slide, t: number): Slide {
  if (to.transition.kind === "cut") return to;
  // Spring は遷移途中で 1 に達するので、端点の判定には生の進捗を使う。
  const raw = clamp(finiteOr(t, 0), 0, 1);
  if (raw <= 0) return from;
  if (raw >= 1) return to;
  const easing = to.transition.easing;
  const fade = ease(easing, raw);
  const layers: Layer[] = to.layers.flatMap((target): Layer[] => {
    const source = from.layers.find((layer) => layer.id === target.id);
    if (!source) {
      // 目隠しはフェードインさせない(途中の半透明で秘密が透ける)。raw > 0 なら本来の opacity をそのまま使う
      const factor = isPrivacyLayer(target) ? 1 : fade;
      const opacity = clamp(target.transform.opacity * factor, 0, 1);
      return [
        {
          ...target,
          transform: { ...target.transform, opacity, visible: target.transform.visible && factor > 0 },
        },
      ];
    }
    // 片側でも目隠しなら遷移中は目隠しとして扱う(privacy -> 別グループでも途中で透けない。描画順も保つ)
    const privacy = isPrivacyLayer(source) || isPrivacyLayer(target);
    const { filters, ...base } = target;
    const stack = raw < 0.5 ? source.filters : filters;
    const merged = { ...base, ...(stack?.length ? { filters: stack } : {}), group_id: privacy ? PRIVACY_GROUP : (target.group_id ?? source.group_id) };
    // 同じ ID の目隠しも遷移途中は薄くしない。1 -> 0 の補間で半透明になると秘密が透けるので、
    // 両端の opacity の大きい方を保つ(flat-core と同じ。raw = 0 / 1 は上で両端そのものを返す)。
    // visible と z_index も両端の値から決める。退場中の秘密レイヤーより手前に目隠しを保つ
    const src = sanitizeTransform(source.transform);
    const dst = sanitizeTransform(target.transform);
    const transform = lerpTransform(src, dst, fade);
    // 位置・サイズ・角丸・crop が両端で同じ目隠しだけ 1 枚で出す。異なるなら下で 3 枚に分ける(flat-core と同じ)
    const sameShape =
      src.x === dst.x &&
      src.y === dst.y &&
      src.width === dst.width &&
      src.height === dst.height &&
      src.corner_radius === dst.corner_radius &&
      src.crop.left === dst.crop.left &&
      src.crop.top === dst.crop.top &&
      src.crop.right === dst.crop.right &&
      src.crop.bottom === dst.crop.bottom;
    if (privacy) {
      if (sameShape) transform.blur_radius = Math.min(src.blur_radius, dst.blur_radius);
      transform.opacity = Math.max(src.opacity, dst.opacity);
      transform.visible = src.visible || dst.visible;
      transform.z_index = Math.max(src.z_index, dst.z_index);
      // 遷移途中は両端の矩形を覆う外接矩形にする(補間で動く間に元の位置の秘密が露出しない)。
      // crop は 0 にして矩形全体を塗る(flat-core と同じ)。
      // 形が違う場合、外接矩形は追加の覆い。網羅は下の magic-from- / magic-to- の 2 枚で保証する
      const left = Math.min(src.x, dst.x);
      const top = Math.min(src.y, dst.y);
      const right = Math.max(src.x + src.width, dst.x + dst.width);
      const bottom = Math.max(src.y + src.height, dst.y + dst.height);
      transform.x = left;
      transform.y = top;
      // width/height は COORD_LIMIT で切り詰めない(x=-999900 / width=1000000 -> x=200 / width=100 の union 幅
      // 1000200 を 1000000 にすると右端 100..200 が露出する。flat-core と同じ。描画側は可視域でクリップする)
      transform.width = clamp(right - left, 0, MAGIC_UNION_EXTENT_LIMIT);
      transform.height = clamp(bottom - top, 0, MAGIC_UNION_EXTENT_LIMIT);
      transform.crop = { left: 0, top: 0, right: 0, bottom: 0 };
    }
    // 形が変わる目隠しは外接矩形(元の ID)に加えて、遷移中は両端の矩形をそれぞれそのまま塗る(角丸の補間で角が欠けたり、
    // 外接矩形のクランプで覆う範囲が消えたりしない)。kind・色・group_id は目隠しのもの、z_index は両端の大きい方(flat-core と同じ)
    // 両方 privacy で kind の種類が違う(空 Text -> 不透明 ColorCard など)。flat-core と同じ
    const bothPrivacyKindDiffers =
      isPrivacyLayer(source) && isPrivacyLayer(target) && source.kind.kind !== target.kind.kind;
    // 両方 privacy で kind の種類が違うときは、各端の矩形にその端の kind(色・内容)をそのまま使う
    // (空 Text -> 不透明 ColorCard で magic-to- が空 Text になり遷移先の遮蔽が失われない。flat-core と同じ)
    const split = (layer: Layer): Layer[] => {
      if (!privacy || sameShape) return [layer];
      const z_index = Math.max(src.z_index, dst.z_index);
      return [
        layer,
        {
          ...layer,
          id: `magic-from-${layer.id}`,
          transform: { ...src, z_index },
          kind: bothPrivacyKindDiffers ? source.kind : layer.kind,
        },
        {
          ...layer,
          id: `magic-to-${layer.id}`,
          transform: { ...dst, z_index },
          kind: bothPrivacyKindDiffers ? target.kind : layer.kind,
        },
      ];
    };
    // 両方 privacy で kind の種類が違うなら遮蔽力の強い側(同等なら from 側。空 Text -> ColorCard は ColorCard)。
    // それ以外は目隠し側の kind を遷移中は維持する(ColorCard(privacy) -> 空 Text で途中に目隠しが消えない)。
    // 両方 privacy なら from 側(flat-core と同じ。raw = 0 / 1 は上で両端そのものを返す)
    const kind = bothPrivacyKindDiffers
      ? occlusionRank(target.kind) > occlusionRank(source.kind)
        ? target.kind
        : source.kind
      : isPrivacyLayer(source)
        ? source.kind
        : isPrivacyLayer(target)
          ? target.kind
          : raw >= 0.5
            ? target.kind
            : source.kind;
    // 色も同様: #000000 -> #00000000 のように透明側へ変わると kind の切替(raw >= 0.5)で遷移途中に
    // 目隠しが透明になり秘密が見える。両端のアルファが高い方(同値なら from)を保つ(flat-core と同じ)
    // kind が同じ種類のときだけ(flat-core と同じ)
    if (privacy && source.kind.kind === target.kind.kind && "color" in source.kind && "color" in target.kind && "color" in kind) {
      // 両方ともアルファ 0(transparent -> black のように色名・未知の文字列が 0 判定される場合を含む)なら、
      // どちらを保っても透けるので明示的に不透明な黒で塗る(flat-core と同じ)
      const fromAlpha = colorAlpha(source.kind.color);
      const toAlpha = colorAlpha(target.kind.color);
      const color =
        fromAlpha === 0 && toAlpha === 0
          ? "#000000"
          : toAlpha > fromAlpha
            ? target.kind.color
            : source.kind.color;
      return split({ ...merged, transform, kind: { ...kind, color } });
    }
    return split({ ...merged, transform, kind });
  });
  for (const source of from.layers) {
    if (to.layers.some((layer) => layer.id === source.id)) continue;
    // 退場する目隠しは遷移の終わりまで本来の opacity で残す(安全側。flat-core と同じ)
    const factor = isPrivacyLayer(source) ? 1 : 1 - fade;
    layers.push({
      ...source,
      transform: {
        ...source.transform,
        opacity: clamp(source.transform.opacity * factor, 0, 1),
        visible: source.transform.visible && factor > 0,
      },
    });
  }
  return { ...to, layers };
}

export const QUICK_FADE = { kind: "fade", duration_ms: 300 } as const;

export function stingerConfig(timing: MagicMoveTransition): StingerConfig {
  return timing.stinger ?? {
    path: "", cut_point_ms: Math.floor(timing.duration_ms / 2), audio_enabled: false, audio_volume: 1,
  };
}

export function beforeStingerCut(timing: MagicMoveTransition, progress: number) {
  return progress < Math.min(stingerConfig(timing).cut_point_ms, timing.duration_ms) / timing.duration_ms;
}

export function normalizeTransition({ stinger, ...timing }: MagicMoveTransition): MagicMoveTransition {
  const duration_ms = clamp(Math.round(finiteOr(timing.duration_ms, 0)), 0, 60000);
  if (!stinger) return { ...timing, duration_ms };
  const trimmed = stinger.path.replace(/^[\p{White_Space}]+|[\p{White_Space}]+$/gu, "");
  return {
    ...timing, duration_ms,
    stinger: {
      path: Array.from(trimmed).slice(0, 4096).join("").replace(/\p{White_Space}+$/u, ""),
      cut_point_ms: clamp(Math.round(finiteOr(stinger.cut_point_ms, 0)), 0, duration_ms),
      audio_enabled: stinger.audio_enabled,
      audio_volume: clamp(finiteOr(Math.fround(Number(stinger.audio_volume)), 0), 0, 2),
    },
  };
}

export function effectiveTiming(saved: MagicMoveTransition, opts: ProgramTakeOptions): MagicMoveTransition {
  return normalizeTransition({
    ...saved,
    kind: opts.kind ?? saved.kind ?? "magic_move",
    duration_ms: opts.duration_ms ?? saved.duration_ms,
    easing: opts.easing ?? saved.easing,
  });
}

// Compare serialized fields by name, preserving array order and ignoring absent optional values.
function sameFields(a: unknown, b: unknown): boolean {
  if (a === b || (a == null && b == null)) return true;
  if (Array.isArray(a) || Array.isArray(b)) {
    return Array.isArray(a) && Array.isArray(b) && a.length === b.length &&
      a.every((value, i) => sameFields(value, b[i]));
  }
  if (!a || !b || typeof a !== "object" || typeof b !== "object") return false;
  for (const key of new Set([...Object.keys(a), ...Object.keys(b)])) {
    if (!sameFields(Reflect.get(a, key), Reflect.get(b, key))) return false;
  }
  return true;
}

export function studioStatus(preview: Slide | null | undefined, mode: StudioModeState) {
  const program = mode.programSlide;
  if (!mode.enabled || !preview || !program) return null;
  if (preview.id !== program.id) return "別シーン選択中";
  const timing = ({ transition }: Slide) => ({
    ...transition,
    kind: transition.kind ?? "magic_move",
    fade_color: transition.fade_color ?? [0, 0, 0],
  });
  const layers = (slide: Slide) => slide.layers.map(layer => ({ ...layer, filters: layer.filters ?? [] }));
  return preview.background === program.background && sameFields(timing(preview), timing(program)) &&
    sameFields(layers(preview), layers(program)) ? "同期済み" : "未送出の変更あり";
}

/** `elapsedMs` 経過時点のスライド。duration 0 は即座に完了。第4引数は既存呼び出しとの互換用。 */
export function sampleTransition(from: Slide, to: Slide, elapsedMs: number, _rustParity?: boolean) {
  const { duration_ms } = to.transition;
  if (to.transition.kind === "cut" || duration_ms === 0 || elapsedMs >= duration_ms) return { slide: to, interpolating: false };
  const raw = clamp(elapsedMs / duration_ms, 0, 1);
  if (to.transition.kind && to.transition.kind !== "magic_move") {
    const progress = to.transition.kind === "stinger" ? raw : ease(to.transition.easing, raw);
    return { slide: to, interpolating: true, blend: { from, progress } };
  }
  return { slide: interpolateSlides(from, to, raw), interpolating: true };
}

export function snapRectToCanvas(
  rect: Rect,
  canvasWidth: number,
  canvasHeight: number,
  threshold: number,
): SnapResult {
  const width = Math.max(0, finiteOr(rect.width, 0));
  const height = Math.max(0, finiteOr(rect.height, 0));
  const x = finiteOr(rect.x, 0);
  const y = finiteOr(rect.y, 0);
  const limit = Math.max(0, finiteOr(threshold, 0));
  const axis = (position: number, size: number, extent: number) => {
    let best = Number.POSITIVE_INFINITY;
    let guide: number | null = null;
    if (limit > 0) {
      for (const line of [0, extent * 0.5, extent]) {
        for (const edge of [position, position + size * 0.5, position + size]) {
          const delta = line - edge;
          if (Math.abs(delta) <= limit && Math.abs(delta) < Math.abs(best)) {
            best = delta;
            guide = line;
          }
        }
      }
    }
    return { position: guide === null ? position : position + best, guide };
  };
  const h = axis(x, width, canvasWidth);
  const v = axis(y, height, canvasHeight);
  return {
    x: h.position,
    y: v.position,
    width,
    height,
    snapped_x: h.guide !== null,
    snapped_y: v.guide !== null,
    guide_x: h.guide,
    guide_y: v.guide,
  };
}

/** flat-render の mapping と同じ。cover=auto_reframe */
export function canvasMapping(
  sourceW: number,
  sourceH: number,
  targetW: number,
  targetH: number,
  cover: boolean,
) {
  const sx = targetW / Math.max(1, sourceW);
  const sy = targetH / Math.max(1, sourceH);
  const scale = cover ? Math.max(sx, sy) : Math.min(sx, sy);
  return {
    scale,
    offsetX: (targetW - sourceW * scale) * 0.5,
    offsetY: (targetH - sourceH * scale) * 0.5,
  };
}

/** engine.rs の SubtitleDisplay。WhisperStatus.liveSubtitle と同じ形 */
export type SubtitleDisplay = LiveSubtitleState;

export function initialSubtitle(project: Project): SubtitleDisplay {
  const entry = project.subtitles.at(-1);
  return entry ? { state: "live", entry } : { state: "slide" };
}

export type Overlay =
  | { type: "comment"; key: string; comment: Pick<CommentItem, "author" | "message" | "platform">; layer: Layer }
  | { type: "subtitle"; style: SubtitleStyle; key: string; text: string; translation: string | null; layer: Layer };

export type StackItem = Overlay | { type: "layer"; key: string; layer: Layer };

/**
 * engine.rs の add_overlays と同じ配置規則で、コメントピンと字幕を取り出す。
 * 戻り値の `base` はオーバーレイ系レイヤーを除いたスライド。
 * `stack` は両者を flat-render と同じ背面→前面の順に並べたもので、描画はこの順に行う。
 */
export function resolveOverlays(
  project: Project,
  slide: Slide,
  subtitle: SubtitleDisplay,
  subtitleEnabled: boolean,
): { base: Slide; overlays: Overlay[]; stack: StackItem[] } {
  const width = project.canvas_width;
  const height = project.canvas_height;
  const overlays: Overlay[] = [];
  const placed = new Set<string>();
  const live = subtitle.state === "live" ? subtitle.entry : null;
  const liveShown = live?.text.trim() || live?.translation?.trim() || "";
  let hasSubtitleLayer = false;
  const base: Layer[] = [];
  const placedInSlide: StackItem[] = [];
  const generated: Overlay[] = [];
  // 目隠し・ぼかしより 1 段下(該当が無ければ 1000)。生成オーバーレイが隠した内容の上に出ないようにする
  const overlayZ = slide.layers
    .filter(({ transform: t, group_id }) => t.visible && (t.blur_radius > 0 || group_id === PRIVACY_GROUP))
    .reduce((z, layer) => Math.min(z, layer.transform.z_index - 1), 1000);
  const place = (overlay: Overlay) => {
    overlays.push(overlay);
    placedInSlide.push(overlay);
  };
  const generate = (overlay: Overlay) => {
    overlays.push(overlay);
    generated.push(overlay);
  };
  const synthetic = (id: string, x: number, y: number, w: number, h: number): Layer => ({
    id,
    name: id,
    group_id: null,
    kind: { kind: "color_card", color: "#000000" },
    transform: defaultTransform({ x, y, width: w, height: h, z_index: overlayZ }),
  });

  for (const layer of slide.layers) {
    if (layer.kind.kind === "comment_pin") {
      const { comment_id, author, message } = layer.kind;
      const comment = project.comments.find((item) => item.id === comment_id);
      // 非表示でも「配置済み」にする。しないと別の位置に自動生成され、配信に残る
      placed.add(comment_id);
      const visible = layer.transform.visible && (comment ? comment.pinned : true);
      if (!visible) continue;
      place({
        type: "comment",
        key: layer.id,
        comment: comment ?? { author, message, platform: "" },
        layer,
      });
    } else if (layer.kind.kind === "subtitle_overlay") {
      const text = live ? liveShown : layer.kind.text;
      // 非表示・空・cleared でも「配置済み」。しないとフォールバック字幕が自動生成される
      hasSubtitleLayer = true;
      if (!layer.transform.visible || !subtitleEnabled || subtitle.state === "cleared") continue;
      if (live && !text.trim()) continue;
      place({
        type: "subtitle",
        style: project.subtitle_style ?? "classic",
        key: layer.id,
        text: live ? live.text : layer.kind.text,
        translation: live?.translation?.trim() || null,
        layer,
      });
    } else {
      base.push(layer);
      placedInSlide.push({ type: "layer", key: layer.id, layer });
    }
  }

  project.comments
    .filter((comment) => comment.pinned && !placed.has(comment.id))
    .forEach((comment, index) => {
      const y = height * (0.72 - index * 0.09);
      if (y < 0) return;
      generate({
        type: "comment",
        key: `pin-${comment.id}`,
        comment,
        layer: synthetic(comment.id, width * 0.3, y, width * 0.4, height * 0.08),
      });
    });

  if (live && subtitleEnabled && !hasSubtitleLayer && liveShown.trim()) {
    generate({
      type: "subtitle",
      style: project.subtitle_style ?? "classic",
      key: `live-${live.id}`,
      text: live.text,
      translation: live.translation?.trim() || null,
      layer: synthetic(live.id, width * 0.27, height * 0.84, width * 0.46, height * 0.1),
    });
  }
  // engine.rs は生成分を配列の先頭に入れてから flat-core の sort_layers_for_draw で安定ソートする。
  // privacy 目隠しは z に関係なく最前面のバンド、同じ z では 通常 < ぼかし の順(compareDrawOrder)
  const stack = [...generated, ...placedInSlide].sort((a, b) => compareDrawOrder(a.layer, b.layer));
  return { base: { ...slide, layers: base }, overlays, stack };
}

/** ビットマップ表示のオーバーレイ用 */
export const needsNonAsciiGlyphs = (value: string) => /[^\x20-\x7e\n]/.test(value);

export const isPrivacyLayer = (layer: Layer) => layer.group_id === PRIVACY_GROUP;

/**
 * 同じ z_index での描画優先度(大きいほど前面)。flat-core の Layer::privacy_priority と同じ。
 * 0 = 通常, 1 = ぼかし(blur_radius > 0), 2 = privacy グループの目隠し(ぼかしの有無に関わらず)。
 * ぼかし付きの秘密レイヤーが目隠しより前面に出ないようにする。
 */
export const privacyPriority = (layer: Layer) =>
  isPrivacyLayer(layer) ? 2 : layer.transform.blur_radius > 0 ? 1 : 0;

/**
 * 描画順(背面 -> 前面)の比較。flat-core の sort_layers_for_draw と同じキー
 * (is_privacy_group, z_index, privacy_priority)。privacy グループの専用目隠しは z_index に関係なく
 * 常に非 privacy 層より前面のバンドに置く(ぼかしだけの層は含めない)。
 */
export const compareDrawOrder = (a: Layer, b: Layer) =>
  Number(isPrivacyLayer(a)) - Number(isPrivacyLayer(b)) ||
  a.transform.z_index - b.transform.z_index ||
  privacyPriority(a) - privacyPriority(b);

/** 描画順(背面 -> 前面)に並べる。一覧・ヒットテスト・並べ替えも描画と同じ順にする */
export const sortByZ = (layers: Layer[]) => [...layers].sort(compareDrawOrder);

/**
 * Magic Move の目隠しで色の不透明さを比べるためのアルファ(0..255)。flat-core の color_alpha と同じ。
 * 解釈できない色は 0(透明扱い)にする安全側の判定(描画用の parse_color とは別物)。
 * 前後の空白(Rust の White_Space。BOM は含まない)を除いたうえで:
 * - transparent(大文字小文字不問)は 0
 * - # 始まり(# の重複可)は ASCII 16 進のみ: #RGB / #RRGGBB は 255、#RGBA は A×17、#RRGGBBAA は AA。
 *   それ以外の長さや 16 進でない文字(+・非 ASCII を含む)は 0
 * - rgb() / rgba()(大文字小文字不問、カンマ区切りか空白区切り)は 3 成分が数値か % であること。
 *   アルファはカンマ区切りなら 4 つ目、空白区切りなら / の後。無ければ 255、数値は
 *   round(clamp(a, 0, 1) × 255)、% は round(clamp(p, 0, 100) × 2.55)。形式不正は 0
 * - それ以外(色名・hsl・空文字など)は 0
 */
/** Rust の str::trim と同じ空白(Unicode White_Space)だけを両端から除く。String#trim は U+FEFF も除くので使わない */
const WHITE_SPACE_EDGES = /^[\t\n\v\f\r \u0085\u00a0\u1680\u2000-\u200a\u2028\u2029\u202f\u205f\u3000]+|[\t\n\v\f\r \u0085\u00a0\u1680\u2000-\u200a\u2028\u2029\u202f\u205f\u3000]+$/g;

/**
 * 目隠しとしての遮蔽力(大きいほど強い)。flat-core magic_move.rs の occlusion_rank と同じ。
 * 0 = 何も塗らない(SubtitleOverlay、空・空白だけの Text、アルファ 0 の Text / ColorCard)、1 = 文字だけ塗る Text、
 * 2 = 矩形を塗る(アルファ > 0 の ColorCard、映像・画像などその他)
 */
export function occlusionRank(kind: LayerKind): number {
  if (kind.kind === "subtitle_overlay") return 0;
  if (kind.kind === "color_card") return colorAlpha(kind.color) > 0 ? 2 : 0;
  if (kind.kind === "text") {
    return kind.text.replace(WHITE_SPACE_EDGES, "") === "" || colorAlpha(kind.color) === 0 ? 0 : 1;
  }
  return 2;
}

export function colorAlpha(value: string) {
  const ws = "[\\t\\n\\v\\f\\r \\u0085\\u00a0\\u1680\\u2000-\\u200a\\u2028\\u2029\\u202f\\u205f\\u3000]";
  const trim = (text: string) => text.replace(new RegExp(`^${ws}+|${ws}+$`, "g"), "");
  const s = trim(value);
  if (/^transparent$/i.test(s)) return 0;
  if (s.startsWith("#")) {
    const hex = s.replace(/^#+/, "");
    if (!/^[0-9a-f]*$/i.test(hex)) return 0;
    if (hex.length === 3 || hex.length === 6) return 255;
    if (hex.length === 4) return parseInt(hex[3]!, 16) * 17;
    if (hex.length === 8) return parseInt(hex.slice(6), 16);
    return 0;
  }
  const fn = /^rgba?\(([\s\S]*)\)$/i.exec(s);
  if (!fn) return 0;
  const inner = trim(fn[1]!);
  let channels: string[];
  let alpha: string | undefined;
  if (inner.includes(",")) {
    if (inner.includes("/")) return 0;
    const parts = inner.split(",").map(trim);
    if (parts.length !== 3 && parts.length !== 4) return 0;
    channels = parts.slice(0, 3);
    alpha = parts[3];
  } else {
    const slash = inner.indexOf("/");
    const left = slash < 0 ? inner : inner.slice(0, slash);
    alpha = slash < 0 ? undefined : trim(inner.slice(slash + 1));
    channels = left.split(new RegExp(`${ws}+`)).filter((part) => part !== "");
  }
  // flat-core の css_number と同じ文法(ASCII のみ。Infinity / NaN などは受け付けない)
  const number = (text: string) => {
    const m = /^([+-]?(?:\d+\.?\d*|\.\d+)(?:[eE][+-]?\d+)?)(%?)$/.exec(text);
    return m ? { value: Number(m[1]), percent: m[2] === "%" } : null;
  };
  if (channels.length !== 3 || !channels.every((c) => number(c))) return 0;
  if (alpha === undefined) return 255;
  const a = number(alpha);
  if (!a) return 0;
  return Math.round(a.percent ? clamp(a.value, 0, 100) * 2.55 : clamp(a.value, 0, 1) * 255);
}
