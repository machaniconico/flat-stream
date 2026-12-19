import type { ColorGradePreset, LayerFilter, Rect } from "./types";

const luma = (r: number, g: number, b: number) => 0.2126 * r + 0.7152 * g + 0.0722 * b;

const gradeMatrices: Record<ColorGradePreset, [number, number, number, number][]> = {
  sepia: [[0.393, 0.769, 0.189, 0.0], [0.349, 0.686, 0.168, 0.0], [0.272, 0.534, 0.131, 0.0]],
  mono: [[0.2126, 0.7152, 0.0722, 0.0], [0.2126, 0.7152, 0.0722, 0.0], [0.2126, 0.7152, 0.0722, 0.0]],
  vintage: [[0.88, 0.08, 0.0, 18.0], [0.04, 0.84, 0.04, 10.0], [0.05, 0.05, 0.7, 20.0]],
  cinema: [[1.12, 0.0, 0.0, -14.0], [0.0, 1.06, 0.0, -5.0], [0.0, 0.0, 1.04, 9.0]],
  warm: [[1.1, 0.0, 0.0, 6.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 0.88, 0.0]],
  cool: [[0.88, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.1, 6.0]],
};

function ramp(distance: number, width: number) {
  if (distance < 0) return 0;
  if (distance >= width) return 1;
  const t = distance / width;
  return t * t * (3 - 2 * t);
}

// Match Rust round() for negative half-pixel shifts.
function shift(offset: number, size: number) {
  return (size + Math.sign(offset) * Math.round(Math.abs(Math.fround(Math.fround(offset) * size)))) % size;
}

// Canvas reflects during paint. Walk backwards to find the visible source
// window in that reflected image. Only clipped axes need tiled painting.
export function sourceWindow(local: Rect, width: number, height: number, filters: LayerFilter[]) {
  const fullW = Math.max(width, Math.round(local.width));
  const fullH = Math.max(height, Math.round(local.height));
  const left = Math.min(fullW - width, Math.max(0, Math.round(-local.x)));
  const top = Math.min(fullH - height, Math.max(0, Math.round(-local.y)));
  let x = left, y = top, signX = 1, signY = 1;
  for (let i = filters.length - 1; i >= 0; i--) {
    const { enabled, kind } = filters[i]!;
    if (!enabled) continue;
    if (kind.type === "flip") {
      if (kind.horizontal) signX *= -1;
      if (kind.vertical) signY *= -1;
    } else if (kind.type === "scroll") {
      if (width < fullW) x = (x + fullW - shift(kind.offset_x * signX, fullW)) % fullW;
      if (height < fullH) y = (y + fullH - shift(kind.offset_y * signY, fullH)) % fullH;
    }
  }
  return { x, y, fullW, fullH, signX, signY, dx: left - x, dy: top - y };
}

export function filterPixels(data: Uint8ClampedArray, width: number, filters: LayerFilter[], window?: ReturnType<typeof sourceWindow>) {
  if (!data.length || width <= 0) return;
  const height = data.length / (4 * width);
  const region = window ?? sourceWindow({ x: 0, y: 0, width, height }, width, height, filters);
  const { fullW, fullH } = region;
  let { x: left, y: top, signX, signY } = region;
  for (const { enabled, kind: k } of filters) {
    if (!enabled) continue;
    switch (k.type) {
      case "flip":
        if (k.horizontal) signX *= -1;
        if (k.vertical) signY *= -1;
        break;
      case "luma_key":
        for (let i = 0; i < data.length; i += 4) {
          const y = Math.min(1, luma(data[i]!, data[i + 1]!, data[i + 2]!) / 255);
          const mask = ramp(y - k.luma_min, k.luma_min_smooth) * ramp(k.luma_max - y, k.luma_max_smooth);
          data[i + 3] = Math.round(data[i + 3]! * mask);
        }
        break;
      case "color_key": {
        const [r, g, b] = k.key_color;
        for (let i = 0; i < data.length; i += 4) {
          const dr = data[i]! - r, dg = data[i + 1]! - g, db = data[i + 2]! - b;
          const d = Math.sqrt((dr * dr + dg * dg + db * db) / (3 * 255 * 255)) - k.similarity;
          data[i + 3] = d <= 0 ? 0 : Math.round(data[i + 3]! * ramp(d, k.smoothness));
        }
        break;
      }
      case "color_grade": {
        const matrix = gradeMatrices[k.preset];
        for (let i = 0; i < data.length; i += 4) {
          const r = data[i]!, g = data[i + 1]!, b = data[i + 2]!;
          for (let c = 0; c < 3; c++) {
            const row = matrix[c]!;
            const graded = Math.min(255, Math.max(0, row[0] * r + row[1] * g + row[2] * b + row[3]));
            data[i + c] = Math.round(data[i + c]! + (graded - data[i + c]!) * k.intensity);
          }
        }
        break;
      }
      case "scroll": {
        const sx = shift(k.offset_x * signX, fullW), sy = shift(k.offset_y * signY, fullH);
        if (width < fullW) left = (left + sx) % fullW;
        if (height < fullH) top = (top + sy) % fullH;
        const dx = width === fullW ? sx * 4 : 0, dy = height === fullH ? sy : 0;
        if (!dx && !dy) break;
        const stride = width * 4;
        const src = data.slice();
        for (let row = 0; row < height; row++) {
          const start = ((row + height - dy) % height) * stride;
          const split = start + stride - dx;
          data.set(src.subarray(split, start + stride), row * stride);
          data.set(src.subarray(start, split), row * stride + dx);
        }
        break;
      }
      case "vignette":
        for (let i = 0; i < data.length; i += 4) {
          const x = (2 * ((left + (i / 4) % width) % fullW) + 1) / fullW - 1;
          const y = (2 * ((top + Math.floor(i / (4 * width))) % fullH) + 1) / fullH - 1;
          const gain = 1 - k.strength * ramp(Math.sqrt(x * x + y * y) - (1 - k.softness), k.softness);
          for (let c = i; c < i + 3; c++) data[c] = Math.round(data[c]! * gain);
        }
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
