import type { LayerFilter } from "./types";

const luma = (r: number, g: number, b: number) => 0.2126 * r + 0.7152 * g + 0.0722 * b;

// Mirrors flat-render/filters.rs. Reflection commutes with point operations
// and the symmetric sharpen kernel, so Canvas can mirror at draw time.
export function filterPixels(data: Uint8ClampedArray, width: number, filters: LayerFilter[]) {
  for (const { enabled, kind: k } of filters) {
    if (!enabled) continue;
    switch (k.type) {
      case "flip":
        break;
      case "chroma_key": {
        const key = parseInt(k.key_color.slice(1), 16);
        const red = key >> 16, blue = key & 255;
        const keyY = luma(red, (key >> 8) & 255, blue);
        for (let i = 0; i < data.length; i += 4) {
          const y = luma(data[i]!, data[i + 1]!, data[i + 2]!);
          const cb = (data[i + 2]! - y - (blue - keyY)) / (255 * 1.8556);
          const cr = (data[i]! - y - (red - keyY)) / (255 * 1.5748);
          const d = Math.sqrt(cb * cb + cr * cr) - k.similarity;
          if (d <= 0) {
            data[i + 3] = 0;
            continue;
          }
          if (d < k.smoothness) {
            const t = d / k.smoothness;
            data[i + 3] = Math.round(data[i + 3]! * t * t * (3 - 2 * t));
          }
          if (d < k.spill) {
            for (let c = i; c < i + 3; c++) data[c] = Math.round(y + (data[c]! - y) * d / k.spill);
          }
        }
        break;
      }
      case "color_correction": {
        const lut = Float32Array.from({ length: 256 }, (_, i) =>
          ((i / 255) ** (1 / k.gamma) - 0.5) * (1 + k.contrast) + 0.5 + k.brightness);
        for (let i = 0; i < data.length; i += 4) {
          const y = luma(lut[data[i]!]!, lut[data[i + 1]!]!, lut[data[i + 2]!]!);
          for (let c = i; c < i + 3; c++) {
            const v = lut[data[c]!]!;
            data[c] = Math.round((v + (v - y) * k.saturation) * 255);
          }
        }
        break;
      }
      case "sharpen": {
        if (!k.amount) break;
        const src = data.slice();
        const stride = width * 4;
        for (let i = 0; i < data.length; i += 4) {
          const left = i % stride === 0 ? i : i - 4;
          const right = (i + 4) % stride === 0 ? i : i + 4;
          const up = i < stride ? i : i - stride;
          const down = i + stride >= data.length ? i : i + stride;
          for (let c = 0; c < 3; c++) {
            const v = src[i + c]!;
            const edge = 4 * v - src[left + c]! - src[right + c]! - src[up + c]! - src[down + c]!;
            data[i + c] = Math.round(v + k.amount * edge);
          }
        }
        break;
      }
    }
  }
}
