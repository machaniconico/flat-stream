import { clamp, sortByZ } from "./scene";
import type { CropRect, Layer, Rect } from "./types";

export type DragMode = "move" | "n" | "s" | "e" | "w" | "nw" | "ne" | "sw" | "se";
type Handle = Exclude<DragMode, "move">;

export const MIN_LAYER_SIZE = 40;
const CROP_SPAN_EPSILON = 1e-6;

function cropSpan(start: number, end: number): number {
  const span = 1 - start - end;
  return span <= CROP_SPAN_EPSILON ? 0 : span;
}

export function visibleRect({ x, y, width, height, crop }: Rect & { crop: CropRect }): Rect {
  return {
    x: x + width * crop.left,
    y: y + height * crop.top,
    width: width * cropSpan(crop.left, crop.right),
    height: height * cropSpan(crop.top, crop.bottom),
  };
}

export function visibleRectToFullRect(visible: Rect, crop: CropRect): Rect | null {
  const spanX = cropSpan(crop.left, crop.right);
  const spanY = cropSpan(crop.top, crop.bottom);
  if (spanX === 0 || spanY === 0) return null;

  const width = visible.width / spanX;
  const height = visible.height / spanY;
  return {
    x: visible.x - width * crop.left,
    y: visible.y - height * crop.top,
    width,
    height,
  };
}

/** 最前面の可視レイヤーを返す */
export function hitTest(layers: Layer[], point: { x: number; y: number }) {
  return sortByZ(layers)
    .reverse()
    .find(({ transform: t }) => {
      if (!t.visible) return false;
      const { x, y, width, height } = visibleRect(t);
      return width > 0 && height > 0 &&
        point.x >= x && point.x <= x + width &&
        point.y >= y && point.y <= y + height;
    });
}

export function cropByDrag(origin: Rect, originCrop: CropRect, mode: Handle, dx: number, dy: number): CropRect {
  const crop = { ...originCrop };
  const adjust = (side: keyof CropRect, opposite: keyof CropRect, delta: number, size: number) => {
    if (size <= 0) return;
    const minSpan = Math.min(MIN_LAYER_SIZE, size) / size;
    const max = Math.min(1, Math.max(originCrop[side], Math.max(0, 1 - originCrop[opposite] - minSpan)));
    crop[side] = clamp(originCrop[side] + delta / size, 0, max);
  };
  if (mode.includes("w")) adjust("left", "right", dx, origin.width);
  if (mode.includes("e")) adjust("right", "left", -dx, origin.width);
  if (mode.includes("n")) adjust("top", "bottom", dy, origin.height);
  if (mode.includes("s")) adjust("bottom", "top", -dy, origin.height);
  return crop;
}

/** Resize around the opposite corner or the center of the opposite edge. */
export function resizeRect(
  origin: Rect,
  mode: Handle,
  dx: number,
  dy: number,
  canvasWidth: number,
  canvasHeight: number,
  threshold: number,
  keepAspect = false,
) {
  const horizontal = mode.includes("w") ? -1 : mode.includes("e") ? 1 : 0;
  const vertical = mode.includes("n") ? -1 : mode.includes("s") ? 1 : 0;
  const anchorX = origin.x + origin.width * (1 - horizontal) / 2;
  const anchorY = origin.y + origin.height * (1 - vertical) / 2;
  const guideFor = (value: number, extent: number, valid: (line: number) => boolean) =>
    [0, extent / 2, extent].find(
      (line) => threshold > 0 && Math.abs(line - value) <= threshold && valid(line),
    ) ?? null;

  let width = origin.width + dx * horizontal;
  let height = origin.height + dy * vertical;
  let guide_x: number | null = null;
  let guide_y: number | null = null;
  if (keepAspect && origin.width > 0 && origin.height > 0) {
    const scaleX = width / origin.width;
    const scaleY = height / origin.height;
    const minW = Math.min(MIN_LAYER_SIZE, origin.width);
    const minH = Math.min(MIN_LAYER_SIZE, origin.height);
    const minScale = Math.max(minW / origin.width, minH / origin.height);
    // A corner follows the axis with the greater proportional change. An edge follows its own axis.
    let scale = Math.max(minScale, Math.abs(scaleX - 1) >= Math.abs(scaleY - 1) ? scaleX : scaleY);
    const x = anchorX + horizontal * origin.width * scale;
    const y = anchorY + vertical * origin.height * scale;
    if (horizontal) guide_x = guideFor(x, canvasWidth, (line) => (line - anchorX) * horizontal / origin.width >= minScale);
    if (vertical) guide_y = guideFor(y, canvasHeight, (line) => (line - anchorY) * vertical / origin.height >= minScale);
    // One scale must satisfy both axes. Prefer the closer guide if they disagree.
    if (guide_x !== null && (guide_y === null || Math.abs(guide_x - x) <= Math.abs(guide_y - y))) {
      scale = (guide_x - anchorX) * horizontal / origin.width;
    } else if (guide_y !== null) {
      scale = (guide_y - anchorY) * vertical / origin.height;
    }
    width = Math.max(minW, origin.width * scale);
    height = Math.max(minH, origin.height * scale);
    if (guide_x !== null && Math.abs(anchorX + horizontal * width - guide_x) > 1e-8) guide_x = null;
    if (guide_y !== null && Math.abs(anchorY + vertical * height - guide_y) > 1e-8) guide_y = null;
  } else {
    if (horizontal) {
      guide_x = guideFor(anchorX + horizontal * width, canvasWidth, (line) => (line - anchorX) * horizontal >= MIN_LAYER_SIZE);
      width = guide_x === null ? Math.max(MIN_LAYER_SIZE, width) : (guide_x - anchorX) * horizontal;
    }
    if (vertical) {
      guide_y = guideFor(anchorY + vertical * height, canvasHeight, (line) => (line - anchorY) * vertical >= MIN_LAYER_SIZE);
      height = guide_y === null ? Math.max(MIN_LAYER_SIZE, height) : (guide_y - anchorY) * vertical;
    }
  }
  return {
    rect: {
      x: anchorX - width * (1 - horizontal) / 2,
      y: anchorY - height * (1 - vertical) / 2,
      width,
      height,
    },
    guide_x,
    guide_y,
  };
}
