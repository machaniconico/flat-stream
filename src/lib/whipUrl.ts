export type WhipInputFailure = {
  ok: false;
  field: "server" | "bearer";
  message: string;
};
export type WhipUrlResult = { ok: true; url: string } | WhipInputFailure;
export type WhipBearerResult = { ok: true; bearerToken?: string } | WhipInputFailure;

export const whipUnavailable = "WHIP を使用するには、WebRTC に対応したデスクトップ環境が必要です。";
export const bearerLabel = "Bearer トークン（任意・保存しません）";
export function hasWhipScheme(input: string) {
  return /^whips?:\/\//i.test(input.trimStart());
}

export function normalizeWhipEndpoint(input: string): WhipUrlResult {
  const invalid: WhipInputFailure = { ok: false, field: "server", message: "Invalid WHIP endpoint URL" };
  const match = /^(?:whip|http)(s?):\/\/(\[[\da-f:.]+\]|[a-z0-9.-]+)(?::(\d+))?(\/[a-z0-9._~!$&'()*+,;=:@%/-]*)?$/i.exec(input.trim());
  if (!match) return invalid;
  const [, secure, raw, port, path = "/"] = match;
  let host = raw!.toLowerCase();
  if (!secure && !["localhost", "127.0.0.1", "[::1]"].includes(host)) return invalid;
  if (port && !(+port > 0 && +port <= 65535)) return invalid;
  if (host.startsWith("[")) {
    try { host = new URL("https://" + host).hostname; } catch { return invalid; }
  } else {
    const labels = host.split(".");
    if (host.length > 253 || labels.some(l => !/^[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?$/.test(l))) return invalid;
    if (/^(?:\d+|0x[\da-f]*)$/.test(labels.at(-1)!) &&
      !(labels.length === 4 && labels.every(l => String(+l) === l && +l <= 255))) return invalid;
  }
  if (/%(?![\da-f]{2})|%(?:[01][\da-f]|7f|5c|2f)/i.test(path) ||
    path.replace(/%2e/gi, ".").split("/").some(s => s === "." || s === "..")) return invalid;
  return { ok: true, url: (secure ? "whips://" : "whip://") + host + (port ? ":" + Number(port) : "") + path };
}

export function storedWhip(input: string): string {
  const clean = input.trim().split(/[?#]/)[0]!.replace(/^(whips?:\/\/)[^/]*@/i, "$1");
  const result = normalizeWhipEndpoint(clean);
  return result.ok ? result.url : "";
}

export function* whipSpellings(value: string) {
  for (;;) {
    yield value;
    const next = value.replace(/%([\da-f]{2})/gi, (_, byte) => String.fromCharCode(parseInt(byte, 16)));
    if (value === next) return;
    value = next;
  }
}
export function validateWhipBearer(input: string, endpointUrl?: string): WhipBearerResult {
  const bearerToken = input.replace(/^[ \t]+|[ \t]+$/g, "");
  if (!bearerToken) return { ok: true };
  const invalid: WhipInputFailure = { ok: false, field: "bearer", message: "Invalid WHIP Bearer token" };
  if (bearerToken.length > 4096 || !/^[\w.~+/-]+=*$/.test(bearerToken)) return invalid;
  for (const url of whipSpellings(endpointUrl ?? "")) {
    const [host, ...path] = url.replace(/^\w+:\/\//, "").split("/");
    if (host!.toLowerCase().split(/[.:]/).includes(bearerToken.toLowerCase()) ||
      path.includes(bearerToken) || (bearerToken.length >= 8 && url.includes(bearerToken))) return invalid;
  }
  return { ok: true, bearerToken };
}
