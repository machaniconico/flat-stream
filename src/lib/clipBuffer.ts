// ブラウザ版の Instant Replay。直近 15 秒を 10fps・480x270 で保持し、WebM に再エンコードする(映像のみ)。
import type { ClipSink } from "./browserEngine";

export const CLIP_FPS = 10;
export const CLIP_WIDTH = 480;
export const CLIP_HEIGHT = 270;
const CAPACITY = CLIP_FPS * 15;

interface ClipFrame {
  at: number;
  canvas: HTMLCanvasElement;
}

const frames: ClipFrame[] = [];

/** 次に描き込む canvas を返す。満杯なら最古のものを再利用する */
export function nextClipFrame(at: number): HTMLCanvasElement {
  const canvas =
    frames.length >= CAPACITY ? frames.shift()!.canvas : document.createElement("canvas");
  canvas.width = CLIP_WIDTH;
  canvas.height = CLIP_HEIGHT;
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
    const width = vertical ? 270 : CLIP_WIDTH;
    const height = vertical ? 480 : CLIP_HEIGHT;
    // 書き出し中もバッファは回り続けるので、先に複製する
    const stills = selected.map((frame) => {
      const copy = document.createElement("canvas");
      copy.width = width;
      copy.height = height;
      const scale = Math.max(width / CLIP_WIDTH, height / CLIP_HEIGHT);
      copy
        .getContext("2d")
        ?.drawImage(
          frame.canvas,
          (width - CLIP_WIDTH * scale) / 2,
          (height - CLIP_HEIGHT * scale) / 2,
          CLIP_WIDTH * scale,
          CLIP_HEIGHT * scale,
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
