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

export function filterPixels(data: Uint8ClampedArray, width: number, filters: LayerFilter[], window?: ReturnType<typeof sourceWindow>, mattes?: Map<string, Matte>) {
  if (!data.length || width <= 0) return;
  const height = data.length / (4 * width);
  const region = window ?? sourceWindow({ x: 0, y: 0, width, height }, width, height, filters);
  const { fullW, fullH } = region;
  let { x: left, y: top, signX, signY } = region;
  for (const { id, enabled, kind: k } of filters) {
    if (!enabled) continue;
    switch (k.type) {
      case "flip":
        if (k.horizontal) signX *= -1;
        if (k.vertical) signY *= -1;
        break;
      case "background_removal": {
        const matte = mattes?.get(id);
        if (!matte || !k.strength) break;
        const { w, h, alpha, background } = matte;
        // Remaining flips have already been painted into the tile, but not into this matte.
        const axis = (x: number, sign: number, size: number, full: number) => {
          const pos = sign < 0 ? full - 1 - x : x;
          return size === full ? pos : Math.max(0, Math.min(size - 1, (pos + 0.5) * size / full - 0.5));
        };
        for (let row = 0; row < height; row++) {
          const y = axis((top + row) % fullH, signY, h, fullH);
          for (let col = 0; col < width; col++) {
            const x = axis((left + col) % fullW, signX, w, fullW);
            const i = (row * width + col) * 4;
            const keep = 1 - k.strength * (1 - sample(alpha, w, h, x, y) / 255);
            if (!background) data[i + 3] = Math.round(data[i + 3]! * keep);
            else for (let c = 0; c < 3; c++) {
              data[i + c] = Math.round(data[i + c]! * keep + sample(background[c]!, w, h, x, y) * (1 - keep));
            }
          }
        }
        break;
      }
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

export function proxySize(w: number, h: number): [number, number] {
  if (Math.min(w, h) <= 0) return [0, 0];
  const m = Math.max(w, h);
  const side = (s: number) => Math.max(1, Math.round(s * 256 / m));
  return m <= 256 ? [w, h] : [side(w), side(h)];
}

export function heuristicMatte(data: Uint8ClampedArray, w: number, h: number) {
  const b = Math.max(1, Math.floor(Math.min(w, h) / 16));
  const end = Math.max(b, Math.floor(2 * h / 3));
  const refs: number[][] = [];
  for (const [x0, x1, y0, y1] of [[0, w, 0, b], [0, b, b, end], [w - b, w, b, end]] as const) {
    let r = 0, g = 0, blue = 0, n = 0;
    for (let y = y0; y < y1; y++) for (let x = x0; x < x1; x++) {
      const i = 4 * (y * w + x);
      if (data[i + 3]! >= 128) {
        r += data[i]!; g += data[i + 1]!; blue += data[i + 2]!; n++;
      }
    }
    if (n) refs.push([r, g, blue].map((sum) => Math.floor(sum / n)));
  }
  const raw = new Uint8Array(w * h);
  if (!refs.length) return raw.fill(255);
  for (let i = 0; i < raw.length; i++) {
    let d = 144;
    for (const ref of refs) {
      d = Math.min(d, Math.abs(data[i * 4]! - ref[0]!) + Math.abs(data[i * 4 + 1]! - ref[1]!)
        + Math.abs(data[i * 4 + 2]! - ref[2]!));
    }
    raw[i] = Math.max(0, d - 48) * 255 / 96;
  }
  const median = new Uint8Array(9);
  return raw.map((_, i) => {
    const x = i % w, y = Math.floor(i / w);
    let n = 0;
    for (let j = y - 1; j <= y + 1; j++) for (let k = x - 1; k <= x + 1; k++) {
      median[n++] = raw[Math.max(0, Math.min(h - 1, j)) * w + Math.max(0, Math.min(w - 1, k))]!;
    }
    return median.sort()[4]!;
  });
}

export const smoothingQ = (s: number) => Math.round(Math.max(0, Math.min(0.95, s)) * 256);
export function emaStep(state: Uint16Array, raw: Uint8Array, q: number) {
  return raw.map((v, i) => {
    state[i] = (state[i]! * q + (v << 8) * (256 - q) + 128) >> 8;
    return Math.min(255, (state[i]! + 128) >> 8);
  });
}
export const featherRadius = (f: number, w: number, h: number) =>
  Math.min(8, Math.round(f * Math.min(w, h) / 16));

function spatial(data: Uint8Array, w: number, h: number, r: number, minimum = false) {
  const n = 2 * r + 1;
  for (const [lines, len, step, pitch] of [[h, w, 1, w], [w, h, w, 1]] as const) {
    const out = new Uint8Array(data.length);
    for (let j = 0; j < lines; j++) {
      const at = (i: number) => data[j * pitch + Math.max(0, Math.min(len - 1, i)) * step]!;
      let sum = 0;
      for (let k = -r; k <= r; k++) sum += at(k);
      for (let i = 0; i < len; i++) {
        let v = 255;
        if (minimum) {
          for (let k = i - r; k <= i + r && v; k++) v = Math.min(v, at(k));
        } else {
          v = Math.round(sum / n);
          sum += at(i + r + 1) - at(i - r);
        }
        out[j * pitch + i * step] = v;
      }
    }
    data = out;
  }
  return data;
}

export function featherMatte(mask: Uint8Array, w: number, h: number, r: number) {
  return r ? spatial(spatial(mask, w, h, r, true), w, h, r) : mask.slice();
}

interface Matte {
  w: number;
  h: number;
  alpha: Uint8Array;
  background?: Uint8Array[];
}
export interface MatteState {
  tick: number;
  hash: string;
  raw: Uint8Array;
  ema: Uint16Array;
}

// FNV-1a 64, split into words to avoid per-byte BigInt allocation.
function fingerprint(data: Uint8ClampedArray) {
  let hi = 0xcbf29ce4, lo = 0x84222325;
  for (const byte of data) {
    lo = (lo ^ byte) >>> 0;
    const product = lo * 435;
    hi = (Math.imul(hi, 435) + (lo << 8) + Math.floor(product / 2 ** 32)) >>> 0;
    lo = product >>> 0;
  }
  return hi + "/" + lo;
}

type Segment = (data: Uint8ClampedArray, w: number, h: number, mask: Uint8Array) => void;
export function backgroundMattes(layerId: string, proxy: Uint8ClampedArray, w: number, h: number,
  filters: LayerFilter[], tick: number, states: Map<string, MatteState>,
  segment: Segment = (pixels, w, h, mask) => mask.set(heuristicMatte(pixels, w, h))) {
  const mattes = new Map<string, Matte>();
  const pixels = proxy.slice();
  for (const filter of filters) {
    if (!filter.enabled) continue;
    const k = filter.kind;
    if (k.type === "flip") {
      // Canvas flips the visible tile during paint. Here the segmenter needs the actual pixels.
      const src = pixels.slice();
      for (let y = 0; y < h; y++) for (let x = 0; x < w; x++) {
        const i = 4 * ((k.vertical ? h - y - 1 : y) * w + (k.horizontal ? w - x - 1 : x));
        pixels.set(src.subarray(i, i + 4), 4 * (y * w + x));
      }
      continue;
    }
    if (k.type === "background_removal" && k.strength > 0) {
      const key = JSON.stringify([layerId, filter.id, w, h]);
      const hash = fingerprint(pixels);
      const old = states.get(key);
      let raw = old?.raw ?? new Uint8Array(w * h);
      if (old?.hash !== hash) {
        const next = new Uint8Array(w * h);
        try {
          segment(pixels.slice(), w, h, next);
          raw = next;
        } catch {
          // Retain the last complete result, or treat the entire layer as background.
        }
      }
      const ema = old?.ema ?? new Uint16Array(w * h);
      const smooth = emaStep(ema, raw, !old ? 0 : old.tick === tick && old.hash === hash ? 256 : smoothingQ(k.temporal_smoothing));
      states.delete(key);
      states.set(key, { tick, hash, raw, ema });
      while (states.size > 64) states.delete(states.keys().next().value!);
      const matte: Matte = { w, h, alpha: featherMatte(smooth, w, h, featherRadius(k.edge_feather, w, h)) };
      if (k.mode === "color") {
        const rgb = parseInt(k.background_color.slice(1), 16);
        matte.background = [16, 8, 0].map((shift) => Uint8Array.of(rgb >> shift));
      } else if (k.mode === "blur") {
        const r = Math.min(64, Math.max(1, Math.round(k.background_blur * Math.min(w, h) / 8)));
        matte.background = [0, 1, 2].map((c) => {
          const channel = raw.map((_, i) => pixels[i * 4 + c]!);
          return spatial(spatial(channel, w, h, r), w, h, r);
        });
      }
      mattes.set(filter.id, matte);
    }
    filterPixels(pixels, w, [filter], undefined, mattes);
  }
  return mattes;
}

function sample(data: Uint8Array, w: number, h: number, x: number, y: number) {
  if (data.length === 1) return data[0]!;
  const i = Math.floor(x), j = Math.floor(y);
  const a = j * w + i, b = a + (i + 1 < w ? 1 : 0), dy = j + 1 < h ? w : 0;
  const fx = x - i, fy = y - j;
  return (data[a]! * (1 - fx) + data[b]! * fx) * (1 - fy)
    + (data[a + dy]! * (1 - fx) + data[b + dy]! * fx) * fy;
}
