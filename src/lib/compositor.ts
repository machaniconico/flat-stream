// Canvas 2D コンポジタ。座標変換とレイヤー順は flat-render に合わせる。
import {
  beforeStingerCut,
  formatWidgetClock,
  canvasMapping,
  clamp,
  isPrivacyLayer,
  privacyPriority,
  resolveOverlays,
  type Overlay,
  type StackItem,
  type SubtitleDisplay,
} from "./scene";
import { visibleRect } from "./interaction";
import { drawGuestVideo, getGuestVideo, guestVideoAvailable } from "./webrtcGuest";
import { backgroundMattes, filterPixels, type MatteState, proxySize, sourceWindow } from "./filters";
import { canvasSizeSupported } from "./projectJson";
import type { TransitionKind, Rgba, Widget, CommentItem, Keystroke, OsMonitorStatus, Layer, Project, Rect, Slide } from "./types";

export const FONT_STACK = '"Geist Variable", "Noto Sans JP Variable", "Yu Gothic UI", sans-serif';
function quotedFamily(name: string) {
  return "'" + name.replace(/['"\\\p{Cc}]/gu, (ch) => "\\" + ch.charCodeAt(0).toString(16) + " ") + "'";
}

export const MONO_STACK = '"Geist Mono Variable", "Noto Sans JP Variable", monospace';

export interface ComposeInput {
  preview?: boolean;
  monitor?: OsMonitorStatus | null;
  project: Project;
  slide: Slide;
  blend?: { from: Slide; progress: number };
  subtitle: SubtitleDisplay;
  subtitleEnabled: boolean;
  vertical: boolean;
  /** アニメーション用の経過時間(ms) */
  time: number;
  keystroke?: Keystroke | null;
}

/** 出力 spec 座標系での配置変換。view はそこからさらに scale する */
export function viewTransform(project: Project, vertical: boolean) {
  const spec = project.dual_canvas[vertical ? "portrait" : "landscape"];
  const mapping = canvasMapping(project.canvas_width, project.canvas_height,
    spec.width, spec.height, project.dual_canvas.auto_reframe);
  const zoom = project.smart_zoom;
  if (!zoom?.enabled || zoom.scale <= 1.01) return { spec, ...mapping };
  // Apply the crop to the shared mapping so hit tests and overlays follow the picture.
  const origin = (size: number, focus: number) =>
    clamp(size * (focus * zoom.scale - 0.5), 0, size * (zoom.scale - 1));
  return {
    spec,
    scale: mapping.scale * zoom.scale,
    offsetX: mapping.offsetX * zoom.scale - origin(spec.width, zoom.focus_x),
    offsetY: mapping.offsetY * zoom.scale - origin(spec.height, zoom.focus_y),
  };
}

function roundedPath(ctx: CanvasRenderingContext2D, rect: Rect, radius: number) {
  const r = Math.max(0, Math.min(radius, rect.width / 2, rect.height / 2));
  ctx.beginPath();
  ctx.roundRect(rect.x, rect.y, rect.width, rect.height, r);
}

function fillText(
  ctx: CanvasRenderingContext2D,
  value: string,
  x: number,
  y: number,
  maxWidth: number,
) {
  let text = value;
  if (ctx.measureText(text).width > maxWidth) {
    const chars = Array.from(text);
    while (chars.length > 1 && ctx.measureText(`${chars.join("")}…`).width > maxWidth) chars.pop();
    text = `${chars.join("")}…`;
  }
  ctx.fillText(text, x, y);
}

function drawGame(ctx: CanvasRenderingContext2D, r: Rect, time: number) {
  const t = time / 1000;
  const horizon = r.y + r.height * 0.46;
  const sky = ctx.createLinearGradient(0, r.y, 0, horizon);
  sky.addColorStop(0, "#0d1726");
  sky.addColorStop(1, "#27415c");
  ctx.fillStyle = sky;
  ctx.fillRect(r.x, r.y, r.width, r.height);
  ctx.fillStyle = "#101c27";
  ctx.fillRect(r.x, horizon, r.width, r.y + r.height - horizon);

  ctx.strokeStyle = "rgba(108, 186, 214, 0.28)";
  ctx.lineWidth = Math.max(1, r.width / 900);
  const cx = r.x + r.width / 2 + Math.sin(t * 0.5) * r.width * 0.08;
  ctx.beginPath();
  for (let i = -8; i <= 8; i++) {
    ctx.moveTo(cx, horizon);
    ctx.lineTo(cx + i * r.width * 0.16, r.y + r.height);
  }
  for (let i = 0; i < 9; i++) {
    const k = ((i + t * 0.9) % 9) / 9;
    const y = horizon + k * k * (r.y + r.height - horizon);
    ctx.moveTo(r.x, y);
    ctx.lineTo(r.x + r.width, y);
  }
  ctx.stroke();

  for (let i = 0; i < 5; i++) {
    const x = r.x + r.width * (0.14 + i * 0.18) + Math.sin(t * 0.9 + i * 2) * r.width * 0.04;
    const h = r.height * (0.1 + ((i * 7) % 5) * 0.025);
    ctx.fillStyle = i % 2 ? "#3b5f7a" : "#2f4a66";
    ctx.fillRect(x, horizon - h, r.width * 0.05, h);
  }
  // プレイヤーと照準
  const px = r.x + r.width / 2 + Math.sin(t * 1.3) * r.width * 0.12;
  const py = r.y + r.height * 0.72 + Math.cos(t * 2.1) * r.height * 0.03;
  const s = r.height * 0.06;
  ctx.fillStyle = "#e9b44c";
  ctx.beginPath();
  ctx.moveTo(px, py - s);
  ctx.lineTo(px + s * 0.8, py + s);
  ctx.lineTo(px - s * 0.8, py + s);
  ctx.closePath();
  ctx.fill();
  ctx.strokeStyle = "rgba(255,255,255,0.75)";
  ctx.beginPath();
  ctx.arc(r.x + r.width / 2, r.y + r.height * 0.44, s * 0.55, 0, Math.PI * 2);
  ctx.stroke();
  // HUD
  ctx.fillStyle = "rgba(6,10,16,0.62)";
  ctx.fillRect(r.x + r.width * 0.76, r.y + r.height * 0.05, r.width * 0.2, r.height * 0.075);
  ctx.fillStyle = "#35c98e";
  ctx.fillRect(
    r.x + r.width * 0.77,
    r.y + r.height * 0.075,
    r.width * 0.18 * (0.65 + Math.sin(t * 0.7) * 0.2),
    r.height * 0.025,
  );
}

function drawCamera(ctx: CanvasRenderingContext2D, r: Rect) {
  ctx.fillStyle = "#12141a";
  ctx.fillRect(r.x, r.y, r.width, r.height);
}

function drawColorBars(ctx: CanvasRenderingContext2D, r: Rect) {
  const colors = ["#c0c0c0", "#c0c000", "#00c0c0", "#00c000", "#c000c0", "#c00000", "#0000c0"];
  colors.forEach((color, i) => {
    ctx.fillStyle = color;
    ctx.fillRect(r.x + (r.width / 7) * i, r.y, r.width / 7 + 1, r.height);
  });
}

function sourceTag(ctx: CanvasRenderingContext2D, r: Rect, label: string, scale: number) {
  const size = Math.max(9, 20 * scale);
  ctx.save();
  ctx.font = `500 ${size}px ${MONO_STACK}`;
  const w = ctx.measureText(label).width;
  const pill = [r.x + size * 0.6, r.y + r.height - size * 2.2, w + size, size * 1.6] as const;
  ctx.fillStyle = "rgba(6,8,12,0.86)";
  ctx.fillRect(...pill);
  ctx.lineWidth = 1;
  ctx.strokeStyle = "rgba(255,255,255,0.22)";
  ctx.strokeRect(...pill);
  ctx.fillStyle = "#e9ecf2";
  ctx.textBaseline = "middle";
  ctx.textAlign = "left";
  ctx.fillText(label, r.x + size * 1.1, r.y + r.height - size * 1.4);
  ctx.restore();
}

/** 目隠しの斜線の本数上限(巨大な矩形でもループを有限にする保険) */
const MAX_HATCH_LINES = 4096;

/** `bounds` は描画先キャンバスの範囲(r と同じ座標系)。巨大な矩形の斜線をこの範囲に限る */
function drawContent(
  ctx: CanvasRenderingContext2D,
  layer: Layer,
  r: Rect,
  scale: number,
  time: number,
  bounds: Rect,
) {
  const { kind } = layer;
  ctx.textBaseline = "top";
  ctx.textAlign = "left";
  switch (kind.kind) {
    case "screen":
      if (kind.source_id === "color-bars") drawColorBars(ctx, r);
      else drawGame(ctx, r, time);
      sourceTag(ctx, r, `仮想ソース ${kind.source_id}`, scale);
      break;
    case "guest": {
      const video = getGuestVideo(kind.room_id);
      if (video && video.readyState >= 2 && guestVideoAvailable(video)) {
        drawGuestVideo(ctx, video, r.x, r.y, r.width, r.height);
        break;
      }
      const unit = Math.min(r.height, r.width * 0.7);
      const left = r.x + r.width * 0.08;
      ctx.fillStyle = "#171d29";
      ctx.fillRect(r.x, r.y, r.width, r.height);
      ctx.fillStyle = "#67debe";
      ctx.fillRect(left, r.y + unit * 0.18, unit * 0.15, unit * 0.012);
      ctx.font = `500 ${unit * 0.05}px ${MONO_STACK}`;
      fillText(ctx, `GUEST / ${kind.room_id}`, left, r.y + r.height * 0.27, r.width * 0.84);
      ctx.fillStyle = "#ebf0fa";
      ctx.font = `600 ${unit * 0.12}px ${FONT_STACK}`;
      fillText(ctx, kind.guest_name || "ゲスト", left, r.y + r.height * 0.43, r.width * 0.84);
      ctx.fillStyle = "#bdc8db";
      ctx.font = `500 ${unit * 0.06}px ${FONT_STACK}`;
      fillText(ctx, "接続待機中", left, r.y + r.height * 0.69, r.width * 0.84);
      break;
    }
    case "camera":
      drawCamera(ctx, r);
      break;
    case "window":
      ctx.fillStyle = "#1c212b";
      ctx.fillRect(r.x, r.y, r.width, r.height);
      ctx.fillStyle = "#2b3240";
      ctx.fillRect(r.x, r.y, r.width, r.height * 0.14);
      ctx.fillStyle = "#e6e9f0";
      ctx.font = `600 ${r.height * 0.07}px ${FONT_STACK}`;
      fillText(ctx, kind.title || "Window", r.x + r.height * 0.05, r.y + r.height * 0.035, r.width * 0.9);
      break;
    case "media":
    case "browser": {
      const media = kind.kind === "media";
      const bar = r.height * 0.18;
      const pad = Math.min(r.width * 0.05, bar * 0.3);
      // Hide credentials, query strings and overlay tokens from the program feed.
      const hostname = media ? "" : kind.url.split("://", 2)[1]?.split(/[/?#]/, 1)[0]?.split("@").pop();
      const title = media ? kind.path.split(/[\\/]/).pop() || "ファイル未指定" : hostname || "URL 未指定";
      const detail = media
        ? `${kind.playing ? "▶ 再生" : "Ⅱ 一時停止"}${kind.looping ? "  /  ループ" : ""}`
        : `${kind.width} × ${kind.height}  /  ${kind.fps} FPS`;
      const accent = media ? "#67debe" : "#91bdff";
      ctx.fillStyle = "#171d29";
      ctx.fillRect(r.x, r.y, r.width, r.height);
      ctx.fillStyle = "#2a3447";
      ctx.fillRect(r.x, r.y, r.width, bar);
      ctx.fillStyle = accent;
      ctx.fillRect(r.x, r.y, pad * 0.2, bar);
      ctx.font = `600 ${bar * 0.38}px ${FONT_STACK}`;
      fillText(ctx, detail, r.x + pad, r.y + r.height * 0.55, r.width - pad * 2);
      ctx.fillStyle = "#ebf0fa";
      fillText(ctx, title.slice(0, 128), r.x + pad, r.y + bar * 0.3, r.width - pad * 2);
      break;
    }
    case "image":
      ctx.fillStyle = "#262b36";
      ctx.fillRect(r.x, r.y, r.width, r.height);
      sourceTag(ctx, r, kind.path || "画像未指定", scale);
      break;
    case "color_card":
      ctx.fillStyle = kind.color;
      ctx.fillRect(r.x, r.y, r.width, r.height);
      if (isPrivacyLayer(layer)) {
        ctx.strokeStyle = "rgba(255,255,255,0.09)";
        ctx.lineWidth = Math.max(1, 6 * scale);
        const step = Math.max(8, 36 * scale);
        // 斜線は x + y = origin + k * step。height = 1e20 などで x += step が進まなくならないよう、
        // 矩形と描画範囲(上下左右にキャンバス 1 枚分の余白)の交差だけに引き、本数も上限で打ち切る。
        // 位相は元の矩形から取るので、見える範囲の斜線の位置は従来と同じ
        const left = Math.max(r.x, bounds.x - bounds.width);
        const top = Math.max(r.y, bounds.y - bounds.height);
        const right = Math.min(r.x + r.width, bounds.x + bounds.width * 2);
        const bottom = Math.min(r.y + r.height, bounds.y + bounds.height * 2);
        const origin = r.x + r.y;
        const first = Math.max(0, Math.ceil((left + top - origin) / step));
        const count = Math.min(MAX_HATCH_LINES, Math.ceil((right + bottom - origin) / step) - first);
        ctx.beginPath();
        if (right > left && bottom > top) {
          for (let i = 0; i < count; i++) {
            const c = origin + (first + i) * step;
            ctx.moveTo(c - bottom, bottom);
            ctx.lineTo(c - top, top);
          }
        }
        ctx.stroke();
        ctx.font = `600 ${Math.min(r.height * 0.3, 34 * scale)}px ${FONT_STACK}`;
        ctx.fillStyle = "#c4ccd8";
        ctx.textAlign = "center";
        ctx.textBaseline = "middle";
        ctx.fillText("非公開", r.x + r.width / 2, r.y + r.height / 2);
      }
      break;
    case "text": {
      const raw = clamp(Number.isFinite(kind.font_size) ? kind.font_size : 32, 1, 1024) * scale;
      const size = Number.isFinite(raw) ? clamp(raw, 1, 1024) : 32;
      const family = kind.font_family ? quotedFamily(kind.font_family) + ", " : "";
      ctx.font = `400 ${size}px ${family}${FONT_STACK}`;
      ctx.textBaseline = "alphabetic";
      ctx.fillStyle = kind.color;
      // Bound work even for a pasted transcript, without splitting a surrogate pair.
      const text = kind.text.length <= 4096 ? kind.text : [...kind.text.slice(0, 8192)].slice(0, 4096).join("");
      for (const [i, line] of text.split(/\r?\n/).entries()) {
        const top = 2 + i * size * 1.25;
        if (top > r.height) break;
        ctx.fillText(line, r.x + 2, r.y + top + size);
      }
      break;
    }
    default:
      break;
  }
}

let scratch: HTMLCanvasElement | null = null;

/** 出力座標系でのぼかし半径の上限(flat-render の MAX_BLUR_RADIUS と同じ値) */
export const MAX_BLUR_RADIUS = 256;

/** 出力座標系でのぼかし半径。巨大な scale でも MAX_BLUR_RADIUS で頭打ちにする */
export function outputBlurRadius(blurRadius: number, scale: number): number {
  const blur = blurRadius * scale * 0.5;
  return Number.isFinite(blur) ? Math.min(Math.max(0, blur), MAX_BLUR_RADIUS) : 0;
}

/**
 * ぼかし用 scratch canvas の作業領域(出力座標)。
 * 「レイヤー矩形 ∩ (キャンバスを各辺 pad 広げた領域)」で、pad = min(2*blur, MAX_BLUR_RADIUS)。
 * 幅・高さはキャンバス + 2*MAX_BLUR_RADIUS を超えない。交差しなければ null
 */
export function blurWorkArea(r: Rect, canvas: Rect, blur: number) {
  const pad = Math.min(blur * 2, MAX_BLUR_RADIUS);
  const x = Math.max(r.x, canvas.x - pad);
  const y = Math.max(r.y, canvas.y - pad);
  const width = Math.min(r.x + r.width, canvas.x + canvas.width + pad) - x;
  const height = Math.min(r.y + r.height, canvas.y + canvas.height + pad) - y;
  if (!(width > 0 && height > 0)) return null;
  return {
    x,
    y,
    width: Math.max(1, Math.min(Math.round(width), canvas.width + 2 * MAX_BLUR_RADIUS)),
    height: Math.max(1, Math.min(Math.round(height), canvas.height + 2 * MAX_BLUR_RADIUS)),
  };
}

type WidgetOverlay = {
  type: "widget";
  widget: Widget;
  comment?: Pick<CommentItem, "author" | "message">;
};

function drawWidget(ctx: CanvasRenderingContext2D, { widget, comment }: WidgetOverlay, r: Rect) {
  const chat = widget.widget_kind === "chat_alert";
  if (chat && !comment) return;
  const css = ([red, green, blue, alpha]: Rgba) => `rgba(${red},${green},${blue},${alpha / 255})`;
  const unit = Math.min(r.height, r.width / 2);
  const pad = unit / 7;
  const width = r.width - pad * 2;
  roundedPath(ctx, r, unit * 0.1);
  ctx.fillStyle = css(widget.bg_color);
  ctx.fill();
  ctx.clip();
  ctx.fillStyle = css(widget.accent_color);
  ctx.fillRect(r.x, r.y + pad, unit / 24, r.height - pad * 2);
  ctx.textAlign = "left";
  ctx.textBaseline = "middle";
  const line = (text: string, y: number, size: number, font = FONT_STACK) => {
    ctx.font = `600 ${size}px ${font}`;
    fillText(ctx, text.slice(0, 512), r.x + pad, r.y + r.height * y, width);
  };
  line(widget.label, chat ? 0.2 : 0.25, unit * 0.18);
  ctx.fillStyle = css(widget.text_color);
  if (chat && comment) {
    line(comment.author, 0.45, unit * 0.19);
    line(comment.message, 0.75, unit * 0.23);
  } else {
    const clock = formatWidgetClock(widget);
    line(clock, 2 / 3, Math.min(unit * 0.52, width / (clock.length * 0.63)), MONO_STACK);
  }
}

export function effectiveFilters(layer: Layer) {
  return privacyPriority(layer) > 0 ? [] : layer.filters?.filter((f) => f.enabled) ?? [];
}

const matteStates = new Map<string, MatteState>();
let proxyCanvas: HTMLCanvasElement | undefined;

function drawLayer(
  ctx: CanvasRenderingContext2D,
  layer: Layer,
  r: Rect,
  scale: number,
  time: number,
  canvas: Rect,
  overlay?: Overlay | WidgetOverlay,
) {
  const paint = (target: CanvasRenderingContext2D, rect: Rect, bounds: Rect) => {
    if (overlay?.type === "widget") drawWidget(target, overlay, rect);
    else if (overlay) drawOverlayContent(target, overlay, rect, canvas.width, Math.max(layer.transform.corner_radius * scale, r.height * 0.12));
    else drawContent(target, layer, rect, scale, time, bounds);
  };
  const t = layer.transform;
  const visible = visibleRect({ ...r, crop: t.crop });
  if (visible.width <= 0 || visible.height <= 0) return;
  // ぼかし半径は出力座標系で MAX_BLUR_RADIUS に頭打ち(元キャンバスが極端に小さく scale が巨大でも膨らまない)
  const blur = outputBlurRadius(t.blur_radius, scale);
  ctx.save();
  ctx.globalAlpha = t.opacity;
  const filters = effectiveFilters(layer);
  if (blur > 0 || filters?.length) {
    // flat-render と同じく「レイヤー自身」をぼかす(背後の映像はぼかさない)。
    // scratch はレイヤー全体ではなく「レイヤー矩形 ∩ (キャンバスを各辺 pad 広げた領域)」だけ確保する。
    // 巨大なレイヤーでも (キャンバス + 2*MAX_BLUR_RADIUS) 四方に収まる
    const area = blurWorkArea(r, canvas, blur);
    if (area) {
      const { x: ix, y: iy } = area;
      scratch ??= document.createElement("canvas");
      scratch.width = area.width;
      scratch.height = area.height;
      const off = scratch.getContext("2d");
      if (off) {
        // ローカル座標の原点は交差矩形の左上(ix, iy)
        const local = { x: r.x - ix, y: r.y - iy, width: r.width, height: r.height };
        // Blur needs the clipped source. Other filters sample before the
        // crop so sharpen can read neighbors outside the final mask.
        if (blur > 0) {
          roundedPath(off, { ...visible, x: visible.x - ix, y: visible.y - iy }, t.corner_radius * scale);
          off.clip();
        } else {
          roundedPath(ctx, visible, t.corner_radius * scale);
          ctx.clip();
        }
        const region = sourceWindow(local, area.width, area.height, filters ?? []);
        const { x, y, fullW, fullH, dx, dy, signX, signY } = region;
        const bounds = { ...canvas, x: canvas.x - ix, y: canvas.y - iy };
        // At most four tiles, regardless of the original layer size.
        for (const tx of x + area.width > fullW ? [dx, dx + fullW] : [dx]) {
          for (const ty of y + area.height > fullH ? [dy, dy + fullH] : [dy]) {
            off.save();
            if (tx || ty) off.translate(tx, ty);
            if (signX < 0 || signY < 0) {
              off.translate?.(signX < 0 ? local.x * 2 + local.width : 0, signY < 0 ? local.y * 2 + local.height : 0);
              off.scale?.(signX, signY);
            }
            paint(off, local, bounds);
            off.restore();
          }
        }
        if (filters?.some((f) => f.kind.type !== "flip") && off.getImageData && off.putImageData) {
          const image = off.getImageData(0, 0, area.width, area.height);
          if (image?.data?.length === area.width * area.height * 4) {
            let mattes;
            if (filters.some((f) => f.kind.type === "background_removal" && f.kind.strength > 0)) {
              const [w, h] = proxySize(fullW, fullH);
              proxyCanvas ??= document.createElement("canvas");
              proxyCanvas.width = w;
              proxyCanvas.height = h;
              const proxy = proxyCanvas.getContext("2d", { willReadFrequently: true });
              if (!proxy) {
                ctx.restore();
                return;
              }
              proxy.scale(w / r.width, h / r.height);
              paint(proxy, { ...r, x: 0, y: 0 }, { ...canvas, x: canvas.x - r.x, y: canvas.y - r.y });
              mattes = backgroundMattes(layer.id, proxy.getImageData(0, 0, w, h).data, w, h, filters, time, matteStates);
            }
            filterPixels(image.data, area.width, filters, region, mattes);
            off.putImageData(image, 0, 0);
          }
        }
        if (blur > 0) ctx.filter = `blur(${blur}px)`;
        ctx.drawImage(scratch, ix, iy);
      }
    }
  } else {
    roundedPath(ctx, visible, t.corner_radius * scale);
    ctx.clip();
    paint(ctx, r, canvas);
  }
  ctx.restore();
}

const PLATFORM_COLORS: Record<string, string> = {
  youtube: "#ff7a59",
  twitch: "#a9a4ff",
};

/**
 * コメントカードと字幕。Tauri の映像には内蔵フォントのカードが焼き込まれているため、
 * 同じ矩形を不透明で覆う(radius も Rust 側の corner_radius に合わせる)。
 */
export function drawOverlays(
  ctx: CanvasRenderingContext2D,
  overlays: Overlay[],
  project: Project,
  vertical: boolean,
  exactCover: boolean,
) {
  const { spec, scale, offsetX, offsetY } = viewTransform(project, vertical);
  for (const overlay of overlays) {
    if (exactCover && overlay.type === "subtitle" && (project.subtitle_style ?? "classic") !== "classic") continue;
    const t = overlay.layer.transform;
    // 内容は flat-render と同じく画面外クランプ前の矩形に配置する
    const r = { x: offsetX + t.x * scale, y: offsetY + t.y * scale, width: t.width * scale, height: t.height * scale };
    if (!(r.width > 0 && r.height > 0)) continue;
    if (effectiveFilters(overlay.layer).length) {
      // Native output already contains the filtered card. Painting it twice
      // would fill keyed holes or compound partial alpha.
      if (!exactCover) drawLayer(ctx, overlay.layer, r, scale, 0, { x: 0, y: 0, width: spec.width, height: spec.height }, overlay);
      continue;
    }
    // 通常レイヤー(drawLayer)と同じ crop 領域・blur をオーバーレイにも適用する。
    // crop は元の矩形に適用してから画面と交差させる(先にクランプすると、画面外へ出た分だけ crop がずれて見えてしまう)
    const { crop } = t;
    const left = Math.max(0, r.x + r.width * crop.left);
    const top = Math.max(0, r.y + r.height * crop.top);
    const right = Math.min(spec.width, r.x + r.width * (1 - crop.right));
    const bottom = Math.min(spec.height, r.y + r.height * (1 - crop.bottom));
    const visible: Rect = { x: left, y: top, width: right - left, height: bottom - top };
    if (!(visible.width > 0 && visible.height > 0)) continue;
    const blur = outputBlurRadius(t.blur_radius, scale);
    const radius = exactCover ? t.corner_radius * scale : Math.max(t.corner_radius * scale, r.height * 0.12);
    ctx.save();
    ctx.globalAlpha = t.opacity;
    ctx.beginPath();
    ctx.rect(visible.x, visible.y, visible.width, visible.height);
    ctx.clip();
    if (blur > 0) ctx.filter = `blur(${blur}px)`;
    drawOverlayContent(ctx, overlay, r, spec.width, radius);
    ctx.restore();
  }
}

function drawStyledSubtitle(ctx: CanvasRenderingContext2D, overlay: Extract<Overlay, { type: "subtitle" }>, r: Rect) {
  const { style, text, translation } = overlay;
  const lines = translation ? [text, translation] : text.split(/\r?\n/, 2);
  const top = style === "cinema" ? r.height / 4 : 0;
  const height = r.height - top;
  const cx = r.x + r.width / 2;
  ctx.beginPath();
  ctx.rect(r.x, r.y + top, r.width, height);
  ctx.clip();
  if (style === "cinema") {
    ctx.fillStyle = "rgba(8,10,14,0.77)";
    ctx.fillRect(r.x, r.y + top, r.width, height);
  }
  ctx.textAlign = "center";
  ctx.textBaseline = "middle";
  const step = height / lines.length;
  const pad = Math.min(r.width * 0.08, step * 0.16);
  const limit = r.width - pad * 2;
  lines.forEach((line, i) => {
    if (!line) return;
    const cy = r.y + top + step * (i + 0.5);
    const size = height * (lines.length === 1 ? 0.42 : i ? 0.27 : 0.34);
    ctx.font = `${i ? 500 : 700} ${size}px ${FONT_STACK}`;
    if (style === "youtube") {
      const width = Math.min(r.width, ctx.measureText(line).width + 2 * pad);
      const boxHeight = Math.min(step, size * 1.36);
      ctx.fillStyle = "rgba(8,8,12,0.85)";
      ctx.fillRect(cx - width / 2, cy - boxHeight / 2, width, boxHeight);
    } else if (style === "outline") {
      ctx.strokeStyle = "rgba(8,10,14,0.96)";
      ctx.lineWidth = Math.max(1, size / 8);
      ctx.lineJoin = "round";
      ctx.strokeText(line, cx, cy, limit);
    }
    ctx.fillStyle = i ? "#8fdcec" : "#ffffff";
    ctx.fillText(line, cx, cy, limit);
  });
}

function drawOverlayContent(ctx: CanvasRenderingContext2D, overlay: Overlay, r: Rect, canvasWidth: number, radius: number) {
  if (overlay.type === "subtitle" && overlay.style !== "classic") {
    drawStyledSubtitle(ctx, overlay, r);
    return;
  }
  roundedPath(ctx, r, radius);
  ctx.fillStyle = "#10141b";
  ctx.fill();
  ctx.strokeStyle = "rgba(255,255,255,0.16)";
  ctx.lineWidth = Math.max(1, canvasWidth / 1280);
  ctx.stroke();
  ctx.clip();
  ctx.textBaseline = "middle";
  const pad = r.height * 0.18;
  if (overlay.type === "comment") {
    const { author, message, platform } = overlay.comment;
    ctx.fillStyle = PLATFORM_COLORS[platform] ?? "#38c6e0";
    ctx.fillRect(r.x, r.y, Math.max(3, r.height * 0.06), r.height);
    ctx.textAlign = "left";
    ctx.font = `600 ${r.height * 0.24}px ${FONT_STACK}`;
    ctx.fillStyle = "#9aa6b8";
    fillText(ctx, platform ? `${author}  ${platform}` : author, r.x + pad, r.y + r.height * 0.28, r.width - pad * 1.5);
    ctx.font = `600 ${r.height * 0.34}px ${FONT_STACK}`;
    ctx.fillStyle = "#f4f6fa";
    fillText(ctx, message, r.x + pad, r.y + r.height * 0.68, r.width - pad * 1.5);
  } else {
    ctx.textAlign = "center";
    const cx = r.x + r.width / 2;
    const two = Boolean(overlay.translation);
    ctx.font = `700 ${r.height * (two ? 0.34 : 0.42)}px ${FONT_STACK}`;
    ctx.fillStyle = "#ffffff";
    fillText(ctx, overlay.text, cx, r.y + r.height * (two ? 0.33 : 0.5), r.width - pad * 2);
    if (overlay.translation) {
      ctx.font = `500 ${r.height * 0.27}px ${FONT_STACK}`;
      ctx.fillStyle = "#8fdcec";
      fillText(ctx, overlay.translation, cx, r.y + r.height * 0.74, r.width - pad * 2);
    }
  }
}

/**
 * Tauri の映像(Rust が合成済み)へオーバーレイを描き直す。
 * 上に重なるレイヤー(目隠しなど)の矩形はくり抜き、Rust の映像をそのまま見せる。
 */
export function drawOverlaysOnRendered(
  ctx: CanvasRenderingContext2D,
  stack: StackItem[],
  project: Project,
  vertical: boolean,
) {
  const { spec, scale, offsetX, offsetY } = viewTransform(project, vertical);
  stack.forEach((item, index) => {
    if (item.type === "layer") return;
    ctx.save();
    for (const above of stack.slice(index + 1)) {
      const t = above.layer.transform;
      if (above.type !== "layer" || !t.visible || t.opacity <= 0) continue;
      // 1 枚ずつ clip すると、重なった目隠し同士でも穴が戻らない
      ctx.beginPath();
      ctx.rect(0, 0, spec.width, spec.height);
      ctx.rect(offsetX + t.x * scale, offsetY + t.y * scale, t.width * scale, t.height * scale);
      ctx.clip("evenodd");
    }
    drawOverlays(ctx, [item], project, vertical, true);
    ctx.restore();
  });
}

// Reuse one surface for flattened scenes so opacity applies to the whole picture.
let sceneBuffer: HTMLCanvasElement | undefined;

/** spec 座標系(例 1920x1080)へ描画する。呼び出し側で ctx.scale しておく */
export function composeProgram(ctx: CanvasRenderingContext2D, input: ComposeInput) {
  const { monitor, project } = input;
  const spec = project.dual_canvas[input.vertical ? "portrait" : "landscape"];
  if (!canvasSizeSupported(spec.width, spec.height) || ctx.canvas?.width === 0 || ctx.canvas?.height === 0 ||
      (input.blend && !canvasSizeSupported(ctx.canvas.width, ctx.canvas.height))) return;
  const focus = monitor?.smartZoomFocus;
  const zoom = project.smart_zoom;
  if (focus && zoom?.enabled) {
    const smart_zoom = { ...zoom, focus_x: focus[0], focus_y: focus[1], scale: monitor.smartZoomScale ?? zoom.scale };
    input = { ...input, project: { ...project, smart_zoom } };
  }
  paintProgram(ctx, input);
  if (monitor?.privacyMasked && project.privacy_guard?.enabled) {
    ctx.save();
    ctx.resetTransform();
    ctx.globalCompositeOperation = "copy";
    ctx.filter = `blur(${project.privacy_guard.blur_strength}px)`;
    ctx.drawImage(ctx.canvas, 0, 0);
    ctx.restore();
    ctx.save();
    ctx.resetTransform();
    ctx.fillStyle = "rgba(10, 12, 18, 0.47)";
    ctx.fillRect(0, 0, ctx.canvas.width, ctx.canvas.height);
    ctx.restore();
  }
}

let mixBuffer: HTMLCanvasElement | undefined;

function bands(size: number, visit: (i: number, start: number, length: number, count: number) => void) {
  const n = Math.min(8, size);
  for (let i = 0; i < n; i++) {
    const start = Math.floor(i * size / n);
    visit(i, start, Math.floor((i + 1) * size / n) - start, n);
  }
}

function revealMask(ctx: CanvasRenderingContext2D, kind: TransitionKind, p: number, w: number, h: number) {
  const x = w / 2, y = h / 2;
  const radius = Math.hypot(x, y);
  ctx.beginPath();
  switch (kind) {
    case "iris_open":
    case "iris_close":
      ctx.arc(x, y, radius * (kind === "iris_open" ? p : 1 - p), 0, 2 * Math.PI);
      if (kind === "iris_close") ctx.rect(0, 0, w, h);
      break;
    case "clock_wipe":
      ctx.moveTo(x, y);
      ctx.arc(x, y, radius, -Math.PI / 2, (2 * p - 0.5) * Math.PI);
      ctx.closePath();
      break;
    case "diamond_wipe":
      ctx.moveTo(x, y - h * p);
      ctx.lineTo(x + w * p, y);
      ctx.lineTo(x, y + h * p);
      ctx.lineTo(x - w * p, y);
      break;
    case "diagonal_wipe":
      ctx.moveTo(0, 0);
      ctx.lineTo(2 * w * p, 0);
      ctx.lineTo(0, 2 * h * p);
      break;
    case "barn_door_open":
      ctx.rect(x * (1 - p), 0, w * p, h);
      break;
    case "barn_door_close":
      ctx.rect(0, 0, x * p, h);
      ctx.rect(w - x * p, 0, x * p, h);
      break;
    case "blinds_horizontal":
      bands(h, (_, start, length) => ctx.rect(0, start, w, Math.round(length * p)));
      break;
    case "blinds_vertical":
      bands(w, (_, start, length) => ctx.rect(start, 0, Math.round(length * p), h));
      break;
  }
  ctx.clip("evenodd");
}

// Render each source once. The second surface isolates additive blending from
// the previous frame and doubles as the reduced-resolution mosaic grid.
function paintEffect(
  ctx: CanvasRenderingContext2D, kind: TransitionKind, p: number,
  width: number, height: number, source: (incoming: boolean) => HTMLCanvasElement,
) {
  const { width: w, height: h } = ctx.canvas;
  const q = 1 - Math.abs(2 * p - 1);
  const block = kind === "pixelate" ? 1 + (Math.max(1, Math.min(w, h) / 24) - 1) * q : 1;
  const cols = Math.ceil(w / block), rows = Math.ceil(h / block);
  const buffer = mixBuffer ??= document.createElement("canvas");
  if (buffer.width !== cols) buffer.width = cols;
  if (buffer.height !== rows) buffer.height = rows;
  const mix = buffer.getContext("2d");
  if (!mix) return false;
  mix.save();
  try {
    mix.clearRect(0, 0, cols, rows);
    mix.imageSmoothingEnabled = false;
    if (kind === "glitch") {
      const shift = Math.round(0.06 * w * q);
      for (const incoming of [false, true]) {
        const image = source(incoming);
        bands(h, (i, start, length, n) => {
          const even = i % 2 === 0;
          const rank = Math.floor(i / 2) + (even ? 0 : Math.ceil(n / 2));
          if ((p * n >= rank + 0.5) !== incoming) return;
          const dx = even ? shift : -shift;
          mix.drawImage(image, 0, start, w, length, dx, start, w, length);
          if (shift) mix.drawImage(image, 0, start, w, length, dx + (even ? -w : w), start, w, length);
        });
      }
    } else if (kind === "zoom_in" || kind === "zoom_out" || kind === "cross_zoom" ||
               kind === "pixelate" || kind === "flash") {
      mix.globalCompositeOperation = "lighter";
      const draw = (incoming: boolean, weight: number, scale: number) => {
        mix.globalAlpha = weight;
        mix.drawImage(source(incoming), cols * (1 - scale) / 2, rows * (1 - scale) / 2,
          cols * scale, rows * scale);
      };
      draw(false, 1 - p, kind === "zoom_in" || kind === "cross_zoom" ? 1 + 0.6 * p : 1);
      draw(true, p, kind === "zoom_out" || kind === "cross_zoom" ? 1 + 0.6 * (1 - p) : 1);
      if (kind === "flash") {
        mix.globalCompositeOperation = "source-over";
        mix.globalAlpha = 0.3 * q * q;
        mix.fillStyle = "#fff";
        mix.fillRect(0, 0, w, h);
      }
    } else {
      mix.drawImage(source(false), 0, 0);
      revealMask(mix, kind, p, w, h);
      mix.globalCompositeOperation = "copy";
      mix.drawImage(source(true), 0, 0);
    }
  } finally {
    mix.restore();
  }
  ctx.imageSmoothingEnabled = false;
  ctx.globalCompositeOperation = "copy";
  ctx.drawImage(buffer, 0, 0, width, height);
  return true;
}

const stingerImages = new Map<string, { image?: HTMLImageElement }>();

function stingerImage(path: string) {
  let src: string;
  if (/^data:image\/(png|webp);base64,/i.test(path)) {
    src = path;
  } else {
    if (!path.startsWith("./") && !/^https?:\/\//i.test(path)) return;
    try {
      const url = new URL(path, document.baseURI);
      if (url.origin !== window.location.origin || !/\.(png|webp)$/i.test(url.pathname)) return;
      src = url.href;
    } catch { return; }
  }
  const cached = stingerImages.get(src);
  if (cached) return cached.image;
  if (stingerImages.size >= 64) stingerImages.delete(stingerImages.keys().next().value!);
  // Keep pending and failed entries cached. Eviction also invalidates late loads.
  const entry: { image?: HTMLImageElement } = {};
  stingerImages.set(src, entry);
  const image = new Image();
  image.onload = () => {
    if (image.naturalWidth && image.naturalHeight) entry.image = image;
  };
  image.src = src;
}

function paintProgram(ctx: CanvasRenderingContext2D, input: ComposeInput) {
  const { blend, slide, project, vertical } = input;
  const { kind, fade_color, duration_ms } = slide.transition;
  if (!blend || !kind || kind === "magic_move") return paintScene(ctx, input);
  const { width, height } = project.dual_canvas[vertical ? "portrait" : "landscape"];
  const { from, progress } = blend;
  ctx.save();
  try {
    if (kind === "cut") return paintScene(ctx, input);
    const endpoint = (scene: Slide) => {
      ctx.clearRect(0, 0, width, height);
      paintScene(ctx, { ...input, slide: scene });
    };
    if (kind === "stinger") {
      ctx.globalAlpha = 1;
      ctx.globalCompositeOperation = "source-over";
      if (!duration_ms || progress >= 1) return endpoint(slide);
      if (!(progress >= 0)) return endpoint(from);
      endpoint(beforeStingerCut(slide.transition, progress) ? from : slide);
      const image = stingerImage(slide.transition.stinger?.path ?? "");
      if (!image) return;
      const scale = Math.max(width / image.naturalWidth, height / image.naturalHeight);
      const w = image.naturalWidth * scale, h = image.naturalHeight * scale;
      ctx.beginPath();
      ctx.rect(0, 0, width, height);
      ctx.clip();
      ctx.drawImage(image, (width - w) / 2, (height - h) / 2, w, h);
      return;
    }
    if (duration_ms === 0 || progress >= 1) return endpoint(slide);
    if (!(progress > 0)) return endpoint(from);
    if (kind === "fade_to_color") {
      paintScene(ctx, { ...input, slide: progress < 0.5 ? from : slide });
      ctx.globalAlpha = 1 - Math.abs(2 * progress - 1);
      ctx.fillStyle = `rgb(${(fade_color ?? [0, 0, 0]).join(",")})`;
      ctx.fillRect(0, 0, width, height);
      return;
    }
    const buffer = sceneBuffer ??= document.createElement("canvas");
    if (buffer.width !== ctx.canvas.width) buffer.width = ctx.canvas.width;
    if (buffer.height !== ctx.canvas.height) buffer.height = ctx.canvas.height;
    const off = buffer.getContext("2d");
    if (!off) return endpoint(slide);
    const source = (incoming: boolean) => {
      off.setTransform(buffer.width / width, 0, 0, buffer.height / height, 0, 0);
      off.clearRect(0, 0, width, height);
      paintScene(off, { ...input, slide: incoming ? slide : from });
      return buffer;
    };
    if (kind !== "fade" && !kind.startsWith("slide_") && !kind.startsWith("swipe_")) {
      off.save();
      try {
        if (!paintEffect(ctx, kind, progress, width, height, source)) endpoint(slide);
      } finally {
        off.restore();
      }
      return;
    }
    const dx = kind.endsWith("_left") ? width : kind.endsWith("_right") ? -width : 0;
    const dy = kind.endsWith("_up") ? height : kind.endsWith("_down") ? -height : 0;
    const x = Math.round(progress * dx);
    const y = Math.round(progress * dy);
    if (kind.startsWith("slide_")) ctx.drawImage(source(false), x, y, width, height);
    else paintScene(ctx, { ...input, slide: from });
    if (kind === "fade") ctx.globalAlpha = progress;
    ctx.drawImage(source(true), x - dx, y - dy, width, height);
  } finally {
    ctx.restore();
  }
}

function paintScene(ctx: CanvasRenderingContext2D, input: ComposeInput) {
  const { project, slide, vertical, time } = input;
  const { spec, scale, offsetX, offsetY } = viewTransform(project, vertical);
  const { base, stack } = resolveOverlays(
    project,
    slide,
    input.subtitle,
    input.subtitleEnabled,
  );
  ctx.fillStyle = base.background;
  ctx.fillRect(0, 0, spec.width, spec.height);
  for (const item of stack) {
    if (item.type !== "layer") {
      drawOverlays(ctx, [item], project, vertical, false);
      continue;
    }
    const { layer } = item;
    const t = layer.transform;
    if (!t.visible || t.opacity <= 0 || t.width <= 0 || t.height <= 0) continue;
    drawLayer(
      ctx,
      layer,
      {
        x: offsetX + t.x * scale,
        y: offsetY + t.y * scale,
        width: t.width * scale,
        height: t.height * scale,
      },
      scale,
      time,
      { x: 0, y: 0, width: spec.width, height: spec.height },
      layer.kind.kind === "widget" ? {
        type: "widget", widget: layer.kind,
        comment: project.comments.at(-1) ?? (input.preview
          ? { author: "視聴者（見本）", message: "配信楽しみにしています！" } : undefined),
      } : undefined,
    );
  }

  const hud = project.keystroke_overlay;
  const key = input.keystroke;
  if (!hud?.enabled || !key?.text) return;
  const remaining = hud.fade_ms - (Date.now() - key.timestamp);
  if (remaining <= 0) return;
  ctx.save();
  ctx.globalAlpha = Math.min(1, 3 * remaining / hud.fade_ms);
  ctx.font = `600 ${hud.font_size}px ${MONO_STACK}`;
  const width = Math.min(Math.max(1, spec.width - 24), ctx.measureText(key.text).width + 24);
  const height = hud.font_size + 16;
  const space = spec.width - width;
  const x = hud.position === "bottom_center" ? space / 2 : hud.position === "bottom_left" ? 12 : space - 12;
  const y = Math.max(0, spec.height - height - 12);
  roundedPath(ctx, { x, y, width, height }, height / 2);
  ctx.fillStyle = "rgba(16,20,28,0.86)";
  ctx.fill();
  ctx.fillStyle = "#fff";
  ctx.textAlign = "center";
  ctx.textBaseline = "middle";
  ctx.fillText(key.text, x + width / 2, y + height / 2, Math.max(1, width - 24));
  ctx.restore();
}
