import type { StreamOrientation, StreamPlatform, StreamTarget, StreamTargetRequest } from "./types";

export const MAX_STREAM_TARGETS = 4;
export interface StreamPlatformPreset {
  id: StreamPlatform; label: string; urlBase: string;
  orientations: readonly StreamOrientation[]; keyRequired: boolean;
}
export const STREAM_PLATFORMS: readonly StreamPlatformPreset[] = [
  { id: "youtube", label: "YouTube Live", urlBase: "rtmp://a.rtmp.youtube.com/live2", orientations: ["landscape"], keyRequired: true },
  { id: "youtube_shorts", label: "YouTube Shorts Live", urlBase: "rtmp://a.rtmp.youtube.com/live2", orientations: ["portrait"], keyRequired: true },
  { id: "twitch", label: "Twitch", urlBase: "rtmp://live.twitch.tv/app", orientations: ["landscape"], keyRequired: true },
  { id: "tiktok", label: "TikTok LIVE", urlBase: "", orientations: ["portrait"], keyRequired: true },
  { id: "kick", label: "Kick", urlBase: "", orientations: ["landscape"], keyRequired: true },
  { id: "niconico", label: "ニコニコ生放送", urlBase: "", orientations: ["landscape"], keyRequired: true },
  { id: "twitcasting", label: "ツイキャス", urlBase: "", orientations: ["landscape", "portrait"], keyRequired: true },
  { id: "x", label: "X (Twitter) Live", urlBase: "", orientations: ["landscape"], keyRequired: true },
  { id: "facebook", label: "Facebook Live", urlBase: "rtmps://live-api-s.facebook.com:443/rtmp", orientations: ["landscape"], keyRequired: true },
  { id: "bilibili", label: "Bilibili Live", urlBase: "", orientations: ["landscape"], keyRequired: true },
  { id: "custom", label: "カスタム RTMP/RTMPS/SRT", urlBase: "", orientations: ["landscape", "portrait"], keyRequired: false },
];

export function presetFor(platform: StreamPlatform) {
  return STREAM_PLATFORMS.find((p) => p.id === platform) ?? STREAM_PLATFORMS.at(-1)!;
}

export function validStreamTargetId(id: string) {
  return typeof id === "string" && /^[A-Za-z0-9_-]{1,64}$/.test(id);
}

export function streamUrlBaseForStorage(input: string): string {
  const match = /^(rtmps?|srt):\/\/([^/?#]*)([^?#]*)/i.exec(input.trim());
  if (!match) return "";
  const scheme = match[1]!.toLowerCase();
  const authority = match[2]!.split("@").at(-1)!;
  const host = /^(\[[\da-f:.]+\]|[^:\s\p{Cc}]+)(?::(\d+))?$/iu.exec(authority);
  if (!host || (host[2] && !(+host[2] > 0 && +host[2] <= 65535))) return "";
  if (authority.startsWith("[")) {
    try { new URL(`srt://${authority}`); } catch { return ""; }
  }
  const app = scheme !== "srt" && match[3]!.split("/").find(Boolean)?.trimEnd();
  return `${scheme}://${authority}${app ? "/" + app : ""}`;
}

// Always construct a fresh allowlisted object, even when serializing typed input.
export function definition(t: StreamTargetRequest): StreamTarget {
  return {
    id: t.id, platform: t.platform, name: t.name, orientation: t.orientation,
    enabled: t.enabled, url_base: streamUrlBaseForStorage(t.url_base || t.url || ""),
    ...(t.video_bitrate_kbps != null && { video_bitrate_kbps: t.video_bitrate_kbps }),
  };
}

export function sanitizeTargets(raw: unknown): StreamTarget[] {
  const targets: StreamTarget[] = [];
  if (!Array.isArray(raw)) return targets;
  for (const t of raw) {
    if (!validStreamTargetId(t?.id) || targets.some(({ id }) => id === t.id)) continue;
    const preset = presetFor(t.platform);
    targets.push({
      id: t.id, platform: preset.id,
      name: typeof t.name === "string" ? [...t.name.replace(/\p{Cc}/gu, "").trim()].slice(0, 64).join("") : "",
      url_base: typeof t.url_base === "string" ? streamUrlBaseForStorage(t.url_base) : "",
      enabled: t.enabled !== false,
      orientation: preset.orientations.includes(t.orientation) ? t.orientation : preset.orientations[0]!,
      ...(Number.isInteger(t.video_bitrate_kbps) && {
        video_bitrate_kbps: Math.min(200000, Math.max(100, t.video_bitrate_kbps)),
      }),
    });
    if (targets.length === MAX_STREAM_TARGETS) break;
  }
  return targets;
}

export function validateIds(targets: StreamTargetRequest[]) {
  if (targets.length > MAX_STREAM_TARGETS) throw "At most 4 stream targets are supported";
  if (targets.some((t) => !validStreamTargetId(t.id))) {
    throw "Stream target id must be 1-64 characters of A-Z, a-z, 0-9, '-' or '_'";
  }
  const seen = new Set<string>();
  for (const { id } of targets) {
    if (seen.has(id)) throw `Duplicate stream target id '${id}'`;
    seen.add(id);
  }
}

export function validateOrientation({ id, platform, orientation }: StreamTargetRequest) {
  if (!presetFor(platform).orientations.includes(orientation)) {
    throw `Stream target '${id}': ${platform} does not support ${orientation} output`;
  }
}

export function validateBitrate({ id, video_bitrate_kbps: rate }: StreamTargetRequest) {
  if (rate != null && (!Number.isInteger(rate) || rate < 100 || rate > 200000)) {
    throw `Stream target '${id}' video bitrate must be between 100 and 200000 kbps`;
  }
}

// An IPC rejection can include the original arguments. Only present plain
// messages that do not contain a URL, a credential, or a query value.
export function streamError(error: unknown, requests: Partial<StreamTargetRequest>[] = []): string {
  const message = String(error);
  const fallback = "配信処理に失敗しました。接続先と認証情報を確認してください。";
  if (/\w+:\/\/|[?&]\S+=|stream_key|passphrase|streamid/i.test(message)) return fallback;
  for (const { stream_key, url, url_base } of requests) {
    if (stream_key && message.includes(stream_key)) return fallback;
    const raw = url || url_base;
    if (!raw) continue;
    const base = streamUrlBaseForStorage(raw);
    const suffix = raw.startsWith(base) ? raw.slice(base.length) : raw;
    if (suffix.split(/[/?&=@:#]/).some((part) => part && message.includes(part))) return fallback;
  }
  return message;
}
