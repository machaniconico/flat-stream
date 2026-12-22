import type { IceServerConfig } from "./types";

export const ICE_INPUT_ERROR = "STUN / TURN の設定を確認してください。";
function invalid(): never { throw Error(ICE_INPUT_ERROR); }

function validHost(host: string) {
  if (host.startsWith("[")) {
    try { return !!new URL("http://" + host).hostname; }
    catch { return false; }
  }
  const labels = host.split(".");
  if (/^[0-9]+$/.test(labels.at(-1)!)) {
    return labels.length === 4 && labels.every((s) => /^(0|[1-9]\d{0,2})$/.test(s) && Number(s) <= 255);
  }
  return host.length <= 253 && labels.every((s) =>
    s.length <= 63 && /^[a-zA-Z0-9-]+$/.test(s) && !s.startsWith("-") && !s.endsWith("-"));
}

function iceUrl(input: unknown): string {
  if (typeof input !== "string" || input.length > 256 || /[^!-~]/.test(input)) invalid();
  const match = /^(stuns?|turns?):(\[[a-fA-F0-9:.]+\]|[a-zA-Z0-9.-]+)(?::([1-9]\d{0,4}))?(\?transport=(?:udp|tcp))?$/.exec(input);
  if (!match || !validHost(match[2]!) || Number(match[3]) > 65535 || (match[4] && !match[1]!.startsWith("turn"))) invalid();
  return input;
}

function auth(input: unknown, limit: number) {
  if (typeof input !== "string" || !input || /[\p{Cc}\p{Cs}]/u.test(input) || new TextEncoder().encode(input).length > limit) invalid();
  return input;
}

export function parseIceServers(value: unknown): IceServerConfig[] {
  if (!Array.isArray(value) || value.length > 4) invalid();
  let total = 0;
  return Array.from(value, (entry) => {
    if (!entry || typeof entry !== "object" || Array.isArray(entry) ||
        Object.keys(entry).some((key) => !["urls", "username", "credential"].includes(key)) ||
        !Array.isArray(entry.urls) || !entry.urls.length || entry.urls.length > 4) invalid();
    total += entry.urls.length;
    if (total > 8) invalid();
    const urls = Array.from(entry.urls, iceUrl);
    if (urls.some((url) => url.startsWith("turn"))) {
      return { urls, username: auth(entry.username, 256), credential: auth(entry.credential, 512) };
    }
    if ("username" in entry || "credential" in entry) invalid();
    return { urls };
  });
}
