import { sortByZ } from "./scene";
import type { Layer, Rect } from "./types";

export type DragMode = "move" | "nw" | "ne" | "sw" | "se";

export const MIN_LAYER_SIZE = 40;

/** 最前面の可視レイヤーを返す */
export function hitTest(layers: Layer[], point: { x: number; y: number }) {
  return sortByZ(layers)
    .reverse()
    .find(({ transform: t }) => {
      if (!t.visible) return false;
      return (
        point.x >= t.x &&
        point.x <= t.x + t.width &&
        point.y >= t.y &&
        point.y <= t.y + t.height
      );
    });
}

/** 対角を固定した四隅リサイズ。掴んだ角はキャンバスの端と中央に吸着する */
export function resizeRect(
  origin: Rect,
  mode: Exclude<DragMode, "move">,
  dx: number,
  dy: number,
  canvasWidth: number,
  canvasHeight: number,
  threshold: number,
) {
  const west = mode.endsWith("w");
  const north = mode.startsWith("n");
  const snap = (value: number, extent: number) => {
    const guide = [0, extent / 2, extent].find(
      (line) => threshold > 0 && Math.abs(line - value) <= threshold,
    );
    return { value: guide ?? value, guide: guide ?? null };
  };
  const right = origin.x + origin.width;
  const bottom = origin.y + origin.height;
  const h = snap((west ? origin.x : right) + dx, canvasWidth);
  const v = snap((north ? origin.y : bottom) + dy, canvasHeight);
  const x0 = west ? Math.min(h.value, right - MIN_LAYER_SIZE) : origin.x;
  const x1 = west ? right : Math.max(h.value, origin.x + MIN_LAYER_SIZE);
  const y0 = north ? Math.min(v.value, bottom - MIN_LAYER_SIZE) : origin.y;
  const y1 = north ? bottom : Math.max(v.value, origin.y + MIN_LAYER_SIZE);
  return {
    rect: { x: x0, y: y0, width: x1 - x0, height: y1 - y0 },
    guide_x: h.guide,
    guide_y: v.guide,
  };
}
