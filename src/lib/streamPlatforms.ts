import { hasWhipScheme, storedWhip, whipSpellings } from "./whipUrl";
import { srtCredentials, encodeQueryValue, normalizeEscapes } from "./srtUrl";
import { validStreamUrl } from "./streamUrl";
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
  if (hasWhipScheme(input)) return storedWhip(input);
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

// Keep ordinary server bases readable while masking integrated keys and SRT options.
export function serverInputType(input: string) {
  const raw = input.trim().replace(/\/+$/, "");
  if (/[?#@]/.test(raw)) return "password";
  return validStreamUrl(raw) && streamUrlBaseForStorage(raw) !== raw ? "password" : "text";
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

const whipErrors = [
  "Invalid WHIP endpoint URL",
  "Invalid WHIP Bearer token",
  "WHIP output is unavailable",
  "WHIP requires H.264 or AV1 video and Opus audio",
  "WHIP requires the desktop media transport",
  "Invalid WHIP SDP offer",
  "WHIP response must be application/sdp",
  "Invalid WHIP SDP answer",
  "WHIP response is missing Location",
  "WHIP response has an unsafe Location",
  "WHIP POST redirect rejected",
  "WHIP network request failed",
  "WHIP operation timed out",
  "WHIP authentication required (HTTP 401)",
  "WHIP access denied (HTTP 403)",
  "WHIP method not allowed (HTTP 405)",
  "WHIP answer format not acceptable (HTTP 406)",
  "WHIP offer media type unsupported (HTTP 415)",
  "WHIP rate limited (HTTP 429)",
  "WHIP media transport failed",
  "WHIP media transport stop could not be confirmed",
  "No stream target could be started"
];

// An IPC rejection can include the original arguments. Only present plain
// messages that do not contain a URL, a credential, or a query value.
export function streamError(error: unknown, requests: Partial<StreamTargetRequest>[] = []): string {
  if (requests.some(r => hasWhipScheme(r.url || "") || hasWhipScheme(r.url_base || ""))) {
    const message = error instanceof Error ? error.message : String(error);
    const allowed = whipErrors.includes(message) ||
      /^(?:WHIP server error|Unexpected WHIP response|WHIP session cleanup failed) \(HTTP \d{3}\)$/.test(message);
    const safe = allowed ? message : "WHIP media transport failed";
    const tokens = requests.flatMap(r => {
      const url = r.url || r.url_base || "";
      return [r.stream_key?.trim(), ...url.replace(/^\w+:\/\/[^/]*/, "").split(/[/?#&=]/)];
    }).filter(Boolean);
    return [safe, "[REDACTED]"].find(s => !tokens.some(t => [...whipSpellings(t!)].some(v => s.includes(v)))) ?? "";
  }
  const srt = requests.some(({ url, url_base }) =>
    [url, url_base].some(value => value && /^srt:\/\//i.test(value.trim())));
  const message = srt && error instanceof Error ? error.message : String(error);
  const normalized = normalizeEscapes(message);
  const fallback = "配信処理に失敗しました。接続先と認証情報を確認してください。";
  for (const value of whipSpellings(message)) {
    if (/\b(?:location|credential)["']?\s*[:=]|\bbearer\s+|\/whip\/resource\//i.test(value)) return fallback;
  }
  if (/\w+:\/\/|[?&]\S+=|stream_key|passphrase|streamid/i.test(message)) return fallback;
  for (const { stream_key, url, url_base } of requests) {
    if (stream_key && message.includes(stream_key)) return fallback;
    for (const input of [url, url_base]) {
      if (!input) continue;
      for (const secret of srtCredentials(input)) {
        const forms = /\p{Cs}/u.test(secret) ? [secret] : [secret, encodeQueryValue(secret)];
        for (const form of forms) {
          if (normalized.includes(normalizeEscapes(form)) ||
              normalized.includes(normalizeEscapes(JSON.stringify(form).slice(1, -1)))) return fallback;
        }
      }
    }
    const raw = url || url_base;
    if (!raw) continue;
    const base = streamUrlBaseForStorage(raw);
    const suffix = raw.startsWith(base) ? raw.slice(base.length) : raw;
    if (suffix.split(/[/?&=@:#]/).some((part) => part && message.includes(part))) return fallback;
  }
  return message;
}

export interface PlatformStreamLimits {
  recommendedVideoMaxKbps?: number;
  hardVideoMaxKbps?: number;
  audioMinKbps?: number;
  audioMaxKbps?: number;
  recommendedAudioKbps?: number;
  keyframeMinSecs: number;
  keyframeMaxSecs: number;
  recommendedKeyframeSecs: number;
  rateControl: "any" | "cbr_recommended" | "cbr_required";
  rtmpVideo: "h264_only" | "enhanced_limited" | "enhanced_supported";
}

export function streamLimits(platform: StreamPlatform): PlatformStreamLimits | undefined {
  const standard: PlatformStreamLimits = {
    recommendedVideoMaxKbps: 6000, audioMaxKbps: 320, recommendedAudioKbps: 160,
    keyframeMinSecs: 2, keyframeMaxSecs: 2, recommendedKeyframeSecs: 2,
    rateControl: "cbr_recommended", rtmpVideo: "h264_only",
  };
  switch (platform) {
    case "twitch": return { ...standard, hardVideoMaxKbps: 8000, rtmpVideo: "enhanced_limited" };
    case "youtube":
    case "youtube_shorts": return { ...standard, recommendedVideoMaxKbps: undefined, hardVideoMaxKbps: 51000,
      audioMinKbps: 128, audioMaxKbps: 384, recommendedAudioKbps: undefined, keyframeMaxSecs: 4, rtmpVideo: "enhanced_supported" };
    case "kick": return { ...standard, recommendedVideoMaxKbps: undefined, hardVideoMaxKbps: 8000,
      recommendedAudioKbps: undefined, rateControl: "cbr_required" };
    case "x": return { ...standard, recommendedVideoMaxKbps: 9000, hardVideoMaxKbps: 12000,
      audioMaxKbps: 128, recommendedAudioKbps: 128, keyframeMaxSecs: 3, recommendedKeyframeSecs: 3, rateControl: "any" };
    case "facebook": return { ...standard, audioMaxKbps: 128, recommendedAudioKbps: 128 };
    case "niconico": return { ...standard, audioMaxKbps: 192, recommendedAudioKbps: 128 };
    case "twitcasting": return { ...standard, audioMinKbps: 128, audioMaxKbps: 256, recommendedAudioKbps: undefined };
    case "tiktok":
    case "bilibili": return standard;
  }
}

const domains: [StreamPlatform, string[]][] = [
  ["youtube", ["youtube.com"]], ["twitch", ["twitch.tv", "contribute.live-video.net"]],
  ["kick", ["kick.com"]], ["x", ["x.com", "twitter.com", "pscp.tv", "pscp.com"]],
  ["facebook", ["facebook.com"]], ["tiktok", ["tiktok.com", "tiktokv.com", "tiktokcdn.com"]],
  ["niconico", ["nicovideo.jp"]], ["twitcasting", ["twitcasting.tv"]],
  ["bilibili", ["bilibili.com", "live-push.bilivideo.com"]],
];

export function inferPlatformFromUrl(url: string): StreamPlatform | undefined {
  const raw = url.trim();
  if (!validStreamUrl(raw) || !/^rtmps?:/i.test(raw)) return;
  const host = new URL(raw).hostname.toLowerCase().replace(/\.$/, "");
  if (host.length > 253 || host.split(".").some((label) =>
    !/^[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?$/.test(label))) return;
  if (host === "ingest.global-contribute.live-video.net") return "twitch";
  return domains.find(([, suffixes]) => suffixes.some((s) => host === s || host.endsWith("." + s)))?.[0];
}
