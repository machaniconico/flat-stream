// ブラウザ版の Instant Replay。設定した秒数を 10fps・最大480x270 で保持し、WebM に再エンコードする(映像のみ)。
import type { ClipSink } from "./browserEngine";
import { FONT_STACK } from "./compositor";
import type { SubtitleCue } from "./types";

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

export function sliceClipSubtitles(history: readonly SubtitleCue[], start: number, end: number) {
  const cues: SubtitleCue[] = [];
  for (const cue of history) {
    const start_ms = Math.max(start, cue.start_ms) - start;
    const end_ms = Math.min(end, cue.end_ms) - start;
    if (end_ms <= start_ms) continue;
    const text = cue.text.replace(/\r\n?/g, "\n").split("\n")
      .map((line) => line.replace(/\p{Cc}/gu, "").trim()).filter(Boolean).join("\n");
    if (text) cues.push({ start_ms, end_ms, text });
  }
  return cues;
}

function srtTimestamp(ms: number) {
  const seconds = Math.floor(ms / 1000);
  const clock = [Math.floor(seconds / 3600), Math.floor(seconds / 60) % 60, seconds % 60]
    .map((unit) => String(unit).padStart(2, "0")).join(":");
  return `${clock},${String(ms % 1000).padStart(3, "0")}`;
}

function subtitlesForFrames(history: readonly SubtitleCue[], frames: ClipFrame[], frameMs: number) {
  const first = frames[0]!.at;
  const last = frames.at(-1)!.at;
  const offset = (relative: number) => {
    const at = first + relative;
    const after = frames.findIndex((frame) => frame.at > at);
    const next = after < 0 ? frames.length : after;
    const previous = frames[next - 1]!.at;
    const span = after < 0 ? frameMs : frames[after]!.at - previous;
    const step = span > 2 * frameMs ? frameMs : span;
    return (next - 1) * frameMs + Math.round(Math.min(at - previous, step) * frameMs / step);
  };
  return sliceClipSubtitles(history.filter((cue) => cue.start_ms <= last), first, last + frameMs)
    .map((cue) => ({ ...cue, start_ms: offset(cue.start_ms), end_ms: offset(cue.end_ms) }))
    .filter((cue) => cue.end_ms > cue.start_ms);
}

export const browserClipSink: ClipSink = {
  async export({ path, vertical, endAt, durationMs, maxFrames, subtitleHistory }) {
    const windowFrames = frames.filter((f) => f.at <= endAt && f.at >= endAt - durationMs);
    // 両端にフレームがある場合も、秒数指定時は最新の指定枚数までに収める。
    const selected = maxFrames === undefined ? windowFrames : windowFrames.slice(-maxFrames);
    if (selected.length === 0) return null;
    if (typeof MediaRecorder === "undefined") throw "This browser cannot encode video clips";
    const size = selected[0]!.canvas;
    const shortUnits = Math.max(1, Math.floor(size.width / 32));
    const width = vertical ? shortUnits * 18 : size.width;
    const height = vertical ? shortUnits * 32 : size.height;
    const frameMs = 1000 / CLIP_FPS;
    const renderedMs = selected.length * frameMs;
    const cues = subtitleHistory ? subtitlesForFrames(subtitleHistory, selected, frameMs) : [];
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
    for (const [index, still] of stills.entries()) {
      ctx.drawImage(still, 0, 0);
      const at = index * frameMs;
      const cue = cues.find((cue) => cue.start_ms <= at && cue.end_ms > at);
      if (cue) {
        const fontSize = Math.max(12, Math.round(height * 0.045));
        const lines = cue.text.split("\n").slice(-4);
        ctx.font = `600 ${fontSize}px ${FONT_STACK}`;
        ctx.textAlign = "center";
        ctx.textBaseline = "bottom";
        ctx.lineJoin = "round";
        ctx.lineWidth = 3;
        ctx.strokeStyle = "#000";
        ctx.fillStyle = "#fff";
        lines.forEach((line, i) => {
          const y = height * 0.93 - (lines.length - i - 1) * fontSize * 1.2;
          ctx.strokeText(line, width / 2, y, width * 0.9);
          ctx.fillText(line, width / 2, y, width * 0.9);
        });
      }
      await new Promise((resolve) => setTimeout(resolve, frameMs));
    }
    recorder.stop();
    await stopped;
    downloadBlob(new Blob(chunks, { type: "video/webm" }), path);
    const subtitlePath = cues.length ? path.replace(/\.webm$/i, ".srt") : null;
    if (subtitlePath) {
      const srt = cues.map(({ start_ms, end_ms, text }, i) =>
        `${i + 1}\n${srtTimestamp(start_ms)} --> ${srtTimestamp(end_ms)}\n${text}\n\n`).join("");
      downloadBlob(new Blob([srt], { type: "application/x-subrip;charset=utf-8" }), subtitlePath);
    }
    return {
      width,
      height,
      frameCount: stills.length,
      durationMs: renderedMs,
      subtitleCount: cues.length,
      subtitlePath,
    };
  },
};
