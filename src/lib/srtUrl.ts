import { validStreamUrl } from "./streamUrl";

export interface SrtUrlOptions {
  latencyMs?: number;
  streamId?: string;
  passphrase?: string;
}

export type BuildSrtUrlResult =
  | { ok: true; url: string }
  | { ok: false; field: "server" | "latency" | "streamid" | "passphrase"; message: string };

const reserved = new Set(["mode", "transtype", "latency", "pkt_size", "payload_size", "pbkeylen", "passphrase", "streamid"]);
const badQuery = { ok: false, field: "server", message: "SRT URL の接続オプションを確認してください。" } as const;

export function decodeFormValue(raw: string) {
  try { return decodeURIComponent(raw.replace(/\+/g, " ")); }
  catch { return undefined; }
}

export function encodeQueryValue(value: string) {
  return encodeURIComponent(value).replace(/[!'()*]/g, (c) => "%" + c.charCodeAt(0).toString(16).toUpperCase());
}

export const normalizeEscapes = (s: string) => s.replace(/%[\da-f]{2}/gi, (v) => v.toUpperCase());

function validSecret(value: string, passphrase: boolean) {
  if (!value || /[\p{Cs}\p{Cc}]/u.test(value)) return false;
  const bytes = new TextEncoder().encode(value).length;
  return !passphrase || (bytes >= 10 && bytes <= 79);
}

function comparable(key: string, raw: string) {
  switch (key) {
    case "mode": return ["caller", "listener", "rendezvous"].includes(raw) ? raw : undefined;
    case "transtype": return ["live", "file"].includes(raw) ? raw : undefined;
    case "latency":
    case "pkt_size":
    case "pbkeylen": {
      if (!/^\d+$/.test(raw)) return;
      const n = Number(raw);
      if (key === "latency") return n >= 20000 && n <= 8000000 ? n : undefined;
      if (key === "pkt_size") return n >= 188 && n <= 1456 ? n : undefined;
      return [0, 16, 24, 32].includes(n) ? n : undefined;
    }
    case "streamid":
    case "passphrase": {
      const value = decodeFormValue(raw);
      return value && validSecret(value, key === "passphrase") ? value : undefined;
    }
    default: return raw;
  }
}

export function buildSrtUrl(baseUrl: string, options: SrtUrlOptions = {}): BuildSrtUrlResult {
  const base = baseUrl.trim();
  if (!/^srt:\/\//i.test(base) || /\p{Cs}/u.test(base) || !validStreamUrl(base)) {
    return { ok: false, field: "server", message: "srt:// で始まる有効な URL を入力してください" };
  }
  const marker = base.indexOf("?");
  const segments = marker < 0 ? [] : base.slice(marker + 1).split("&");
  const seen = new Map<string, string | number>();
  for (const segment of segments) {
    if (!segment) continue;
    const equals = segment.indexOf("=");
    const name = equals < 0 ? segment : segment.slice(0, equals);
    const decoded = decodeFormValue(name);
    if (!name || (!reserved.has(name) && decoded && reserved.has(decoded.replace(/[A-Z]/g, c => c.toLowerCase())))) return badQuery;
    const key = name === "payload_size" ? "pkt_size" : name;
    const value = comparable(key, equals < 0 ? "" : segment.slice(equals + 1));
    if (value === undefined || (seen.has(key) && seen.get(key) !== value)) return badQuery;
    seen.set(key, value);
  }

  const { latencyMs, streamId, passphrase } = options;
  const edits = new Map<string, string>();
  if (latencyMs !== undefined && (!Number.isInteger(latencyMs) || latencyMs < 20 || latencyMs > 8000)) {
    return { ok: false, field: "latency", message: "レイテンシは 20〜8000 ms の整数で入力してください。" };
  }
  if (latencyMs !== undefined || !seen.has("latency")) edits.set("latency", String((latencyMs ?? 120) * 1000));
  if (streamId) {
    if (!validSecret(streamId, false)) return { ok: false, field: "streamid", message: "Stream ID に使用できない文字が含まれています。" };
    edits.set("streamid", encodeQueryValue(streamId));
  }
  if (passphrase) {
    if (!validSecret(passphrase, true)) {
      return { ok: false, field: "passphrase", message: "パスフレーズは UTF-8 で 10〜79 バイトで入力してください。制御文字は使用できません。" };
    }
    edits.set("passphrase", encodeQueryValue(passphrase));
  } else if (seen.get("pbkeylen") && !seen.has("passphrase")) {
    return { ok: false, field: "passphrase", message: "pbkeylen が 16、24、32 の場合はパスフレーズを入力してください。" };
  }

  // Keep untouched pairs and separators byte-for-byte, including opaque escapes.
  let query = segments;
  for (const [key, value] of edits) {
    const pair = key + "=" + value;
    if (seen.has(key)) {
      let replaced = false;
      query = query.flatMap(segment => {
        if (!segment.startsWith(key + "=")) return [segment];
        if (replaced) return [];
        replaced = true;
        return [pair];
      });
    } else if (query.at(-1) === "") query[query.length - 1] = pair;
    else query.push(pair);
  }
  return { ok: true, url: (marker < 0 ? base : base.slice(0, marker)) + "?" + query.join("&") };
}

// IPC may echo a credential on its own, even for a rejected request.
export function* srtCredentials(url: string) {
  const raw = url.trim();
  if (!/^srt:\/\//i.test(raw) || !raw.includes("?")) return;
  for (const pair of raw.slice(raw.indexOf("?") + 1).split("#", 1)[0]!.split("&")) {
    if (!/^(passphrase|streamid)=/i.test(pair)) continue;
    const value = pair.slice(pair.indexOf("=") + 1);
    if (!value) continue;
    yield value;
    const decoded = decodeFormValue(value);
    if (decoded) yield decoded;
  }
}
