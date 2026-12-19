// ブラウザ版の Instant Replay。設定した秒数を 10fps・最大480x270 で保持し、WebM に再エンコードする(映像のみ)。
import type { ClipSink } from "./browserEngine";

export const CLIP_FPS = 10;
export const CLIP_WIDTH = 480;
export const CLIP_HEIGHT = 270;

export function clipPath(vertical: boolean, file = "") {
  const stem = file.trim().replace(/\.(mp4|webm)$/i, "") || `highlight-${Date.now()}`;
  return `${stem}-${vertical ? "short" : "wide"}.mp4`;
}

interface ClipFrame {
  at: number;
  canvas: HTMLCanvasElement;
}

const frames: ClipFrame[] = [];

/** 次に描き込む canvas を返す。満杯なら最古のものを再利用する */
export function nextClipFrame(at: number, seconds: number): HTMLCanvasElement {
  const capacity = CLIP_FPS * seconds;
  const scale = Math.min(1, Math.sqrt((128 * 1024 * 1024) / (capacity * CLIP_WIDTH * CLIP_HEIGHT * 4)));
  while (frames.length > capacity) frames.shift();
  const canvas =
    frames.length >= capacity ? frames.shift()!.canvas : document.createElement("canvas");
  canvas.width = Math.floor(CLIP_WIDTH * scale / 2) * 2;
  canvas.height = Math.floor(CLIP_HEIGHT * scale / 2) * 2;
  frames.push({ at, canvas });
  return canvas;
}

export function clearClipFrames() {
  frames.length = 0;
}

export function downloadBlob(blob: Blob, filename: string) {
  const url = URL.createObjectURL(blob);
  const anchor = document.createElement("a");
  anchor.href = url;
  anchor.download = filename.split(/[\\/]/).pop() || filename;
  anchor.click();
  setTimeout(() => URL.revokeObjectURL(url), 1000);
}

export const browserClipSink: ClipSink = {
  async export({ path, vertical, endAt, durationMs }) {
    const selected = frames.filter((f) => f.at <= endAt && f.at >= endAt - durationMs);
    if (selected.length === 0) return null;
    if (typeof MediaRecorder === "undefined") throw "This browser cannot encode video clips";
    const size = selected[0]!.canvas;
    const width = vertical ? size.height : size.width;
    const height = vertical ? size.width : size.height;
    // 書き出し中もバッファは回り続けるので、先に複製する
    const stills = selected.map((frame) => {
      const copy = document.createElement("canvas");
      copy.width = width;
      copy.height = height;
      const scale = Math.max(width / frame.canvas.width, height / frame.canvas.height);
      copy
        .getContext("2d")
        ?.drawImage(
          frame.canvas,
          (width - frame.canvas.width * scale) / 2,
          (height - frame.canvas.height * scale) / 2,
          frame.canvas.width * scale,
          frame.canvas.height * scale,
        );
      return copy;
    });
    const output = document.createElement("canvas");
    output.width = width;
    output.height = height;
    const ctx = output.getContext("2d");
    if (!ctx) throw "This browser cannot encode video clips";
    const recorder = new MediaRecorder(output.captureStream(CLIP_FPS), { mimeType: "video/webm" });
    const chunks: Blob[] = [];
    recorder.ondataavailable = (event) => chunks.push(event.data);
    const stopped = new Promise<void>((resolve) => (recorder.onstop = () => resolve()));
    recorder.start();
    for (const still of stills) {
      ctx.drawImage(still, 0, 0);
      await new Promise((resolve) => setTimeout(resolve, 1000 / CLIP_FPS));
    }
    recorder.stop();
    await stopped;
    downloadBlob(new Blob(chunks, { type: "video/webm" }), path);
    return {
      width,
      height,
      frameCount: stills.length,
      durationMs: Math.round((stills.length * 1000) / CLIP_FPS),
    };
  },
};
