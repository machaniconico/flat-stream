import type { SubtitleCue, SubtitleFormat } from "./types";

export function cleanSubtitle(text: string) {
  return text.replace(/\r\n?/g, "\n").split("\n")
    .map((line) => line.replace(/\p{Cc}/gu, "").trim()).filter(Boolean).join("\n");
}

function timestamp(ms: number, format: SubtitleFormat) {
  const seconds = Math.floor(ms / 1000);
  const clock = [Math.floor(seconds / 3600), Math.floor(seconds / 60) % 60, seconds % 60]
    .map((unit) => String(unit).padStart(2, "0")).join(":");
  return clock + (format === "srt" ? "," : ".") + String(ms % 1000).padStart(3, "0");
}

export function formatSubtitles(cues: readonly SubtitleCue[], format: SubtitleFormat, session = false) {
  let payload = format === "vtt" ? "WEBVTT\n\n" : "";
  let cueCount = 0;
  let origin: number | undefined;
  for (const cue of cues) {
    let text = cleanSubtitle(cue.text);
    if (!text) continue;
    origin ??= session ? cue.start_ms : 0;
    const start = Math.max(0, cue.start_ms - origin);
    const rawEnd = cue.end_ms <= cue.start_ms ? cue.start_ms + 100 : cue.end_ms;
    const end = session ? Math.max(start + 100, rawEnd - origin) : rawEnd;
    cueCount++;
    if (format === "srt") payload += cueCount + "\n";
    else text = text.replaceAll("&", "&amp;").replaceAll("<", "&lt;").replaceAll(">", "&gt;");
    payload += `${timestamp(start, format)} --> ${timestamp(end, format)}\n${text}\n\n`;
  }
  const type = format === "srt" ? "application/x-subrip;charset=utf-8" : "text/vtt;charset=utf-8";
  return { payload, type, cueCount };
}
