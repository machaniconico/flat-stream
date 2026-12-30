import { srtCredentials, encodeQueryValue, normalizeEscapes as normalize } from "./srtUrl";
import { STREAM_PLATFORMS, streamUrlBaseForStorage } from "./streamPlatforms";
import { hasWhipScheme } from "./whipUrl";
import { counter, measurement } from "./streamTelemetry";
import {
  AUDIO_CODECS,
  VIDEO_CODECS,
  RATE_CONTROL_MODES,
  RECORD_FORMATS,
  type OutputErrorCode,
  type OutputStats,
  type StreamTargetStatus,
} from "./types";
import type { OutputConfig, OutputStatus, RendererStatus, SystemCapabilities } from "./types";

import { redactUserProfilePaths } from "./profilePaths";
export { redactUserProfilePaths };

export interface DiagnosticBundleInput {
  mode: "desktop" | "browser";
  os: "linux" | "windows" | "macos" | "other" | "browser";
  appVersion?: string | null;
  exportedAtMs: number;
  outputSettings: OutputConfig;
  outputStatus: OutputStatus;
  capabilities?: SystemCapabilities | null;
  renderer?: (Omit<RendererStatus, "preference"> & { preference: RendererStatus["preference"] | "cpu" }) | null;
  singleStreamUrl?: string | null;
  streamTargetUrls?: readonly (string | null)[];
  secretCandidates?: readonly string[];
}

export const EXPORT_FAILURE = "Could not export a safe diagnostic bundle";
const messages: Record<OutputErrorCode, string> = {
  connection_failed: "Connection failed",
  all_targets_failed: "All stream targets failed",
  render_failed: "Render failed",
  encoder_failed: "Encoder failed",
  stop_unconfirmed: "配信エンコーダーの停止を確認できませんでした。",
  output_error: "[REDACTED]",
};
function* decoded(value: string) {
  while (true) {
    yield value;
    try {
      const next = decodeURIComponent(value);
      if (next === value) return;
      value = next;
    } catch {
      return;
    }
  }
}
/** Length of the unquoted token at the start of `text`. JSON `\/` and `\uXXXX` spell one character of it. */
function tokenLength(text: string, stop: RegExp) {
  for (const m of text.matchAll(/\\+(?:\/|u([\da-f]{4}))|[^]/giu)) {
    if (stop.test(m[1] ? String.fromCharCode(parseInt(m[1], 16)) : m[0].slice(-1))) return m.index;
  }
  return text.length;
}
/** The offset of every `quote` in `text` and the number of backslashes directly before it. */
function* marks(text: string, quote: string) {
  for (let index = text.indexOf(quote); index >= 0; index = text.indexOf(quote, index + quote.length)) {
    let slashes = 0;
    while (text[index - slashes - 1] === "\\") slashes++;
    yield { index, slashes };
  }
}
/**
 * The string layer that a quote after `slashes` backslashes delimits: 1 for `"`, 2 for `\"` and 4 for
 * `\\\"`. The other backslashes are escaped data, so `\\"` delimits layer 1.
 */
const quoteLayer = (slashes: number) => (slashes + 1) & -(slashes + 1);
/** The sum of the string layers that are open at the end of `before`, looking only at its last line. */
function openLayers(before: string, mark: string) {
  const line = before.slice(Math.max(before.lastIndexOf("\n"), before.lastIndexOf("\r")) + 1);
  let open = 0;
  for (const { slashes } of marks(line, mark)) {
    const layer = quoteLayer(slashes);
    // A quote also ends every deeper layer.
    open = (open & (layer - 1)) | (~open & layer);
  }
  return open;
}
/** The innermost string layer that is open at the end of `before`, or 0 outside a string. */
function innermostLayer(before: string) {
  const open = openLayers(before, '"');
  return open && 1 << (31 - Math.clz32(open));
}
/** The offset of every `"` in `text` that delimits string layer `layer` or one around it. */
const stringDelimiters = (text: string, layer: number) =>
  [...marks(text, '"')].filter(({ slashes }) => quoteLayer(slashes) <= layer).map(({ index }) => index);
/** Whether `s` starts inside a word, so that a `'` before it is an apostrophe or an escaped quote. */
const startsWord = (s: string) => /^[\p{Alphabetic}\p{N}]/u.test(s);
/**
 * The backslashes before a `'` that closes a value come in multiples of this number, if `slashes`
 * backslashes escape the opening `'`: 2 for `'` and `\'`, 4 for `\\'` and 8 for `\\\\'`.
 */
const singleQuoteStride = (slashes: number) => (slashes ? 2 << (31 - Math.clz32(slashes)) : 2);
/**
 * Whether a `'` after `slashes` backslashes closes a `'...'` string that is open at the end of `before`,
 * as in `{"log":"msg='credential=\\\\'"}`. `rest` follows the quote.
 */
function closesSingleQuote(before: string, slashes: number, rest: string) {
  const line = before.slice(Math.max(before.lastIndexOf("\n"), before.lastIndexOf("\r")) + 1);
  // Only the innermost JSON string counts, and it doubles the backslashes inside it.
  const layer = innermostLayer(line);
  const text = line.slice((stringDelimiters(line, layer).at(-1) ?? -1) + 1);
  let single = false;
  for (const { index, slashes: n } of marks(text, "'")) {
    // An even number closes the string, as in `dir='C:\\'`, except inside a word. The apostrophe of a
    // word such as `can't` does not open a string.
    single = single
      ? n % 2 !== 0 || startsWord(text.slice(index + 1))
      : n === 0 && !/[\p{Alphabetic}\p{N}]$/u.test(text.slice(Math.max(index - 2, 0), index));
  }
  if (!single || startsWord(rest)) return false;
  if (slashes % (layer ? 4 * layer : 2) === 0) return true;
  // An escaped quote opens a value only if the same quote closes it inside the JSON string.
  const quote = "\\".repeat(slashes) + "'";
  const inside = rest.slice(0, stringDelimiters(rest, layer)[0]);
  return ![...marks(inside, quote)].some(
    ({ index, slashes: n }) => n % singleQuoteStride(slashes) === 0 && !startsWord(rest.slice(index + quote.length)),
  );
}
/**
 * How many of the backslashes that start `value` are data before the quote that closes the string around it,
 * as in `{"log":"credential=\\","x":1}`. An opening quote has no such backslashes, and without an open
 * string the quote cannot close one.
 */
function dataBackslashes(before: string, value: string) {
  const slashes = /^\\*(?=["'])/.exec(value)?.[0].length ?? 0;
  if (value[slashes] === "'")
    return slashes && closesSingleQuote(before, slashes, value.slice(slashes + 1)) ? slashes : 0;
  const layer = quoteLayer(slashes);
  return openLayers(before, '"') & layer ? slashes + 1 - layer : 0;
}
/**
 * Index of the quote that closes `body`, which follows the opening `quote` after `before`. A single-quoted
 * value also ends with the JSON string around it.
 */
function closingQuote(before: string, quote: string, body: string) {
  // An escaped JSON layer doubles every backslash before the delimiter.
  if (quote.endsWith('"'))
    return [...marks(body, quote)].find(({ slashes }) => slashes % (2 * quote.length) === 0)?.index ?? body.length;
  const escapes = quote.length - 1;
  const stride = singleQuoteStride(escapes);
  // `\\\'` in a `\'` value is either a backslash and the closing quote or an escaped quote, which a word follows.
  const closer = (text: string) =>
    [...marks(text, quote)].find(
      ({ index, slashes }) =>
        slashes % stride === 0 &&
        (!escapes || slashes % (2 * stride) === 0 || !startsWord(body.slice(index + quote.length))),
    )?.index;
  const layer = innermostLayer(before);
  const delimiters = stringDelimiters(body, layer);
  const inside = body.slice(0, delimiters[0]);
  let inner = closer(inside);
  if (!escapes && layer) {
    // The JSON string around a `'` also doubles the backslashes, so its `\\'` is an escaped quote,
    // unless no other quote closes the value inside that string.
    const closers = (n: number) => [...marks(inside, quote)].filter(({ slashes }) => slashes % n === 0);
    inner = (closers(4 * layer)[0] ?? closers(2).at(-1))?.index;
  }
  if (inner !== undefined) return inner;
  // The `"` of a log such as `5" disk` opens no JSON string, so a later `"` that JSON punctuation does not
  // follow can be part of the value.
  const end = delimiters.find((index) => JSON_STRING_END.test(body.slice(index + 1))) ?? body.length;
  return closer(body.slice(0, end)) ?? end;
}
const unquote = (s: string) => s.replace(/\\([^])/g, "$1");
function jsonUnescape(s: string) {
  try {
    return JSON.parse(`"${s}"`) as string;
  } catch {
    return unquote(s);
  }
}
/**
 * `raw` and its spellings after removing up to `levels` layers of HTTP or JSON string escapes. `final` has
 * every JSON layer removed. Only `final` may be split as a URL, because `WHIP\/Resource\/` and
 * `WHIP\u002fResource\u002f` hide the resource prefix.
 */
function unescaped(raw: string, levels: number) {
  const spellings = [raw];
  let s = raw;
  // The JSON pass runs last, so `s` ends as the fully unescaped value.
  for (const decode of [unquote, jsonUnescape]) {
    s = raw;
    for (let level = 0; level < levels && s.includes("\\"); level++) {
      const next = decode(s);
      if (next === s) break;
      spellings.push((s = next));
    }
  }
  return { spellings, final: s };
}
/** Punctuation in an unquoted URL that may be data or its end. */
const URL_PUNCTUATION = /[,;)\]}']/;
/** Punctuation around or between the readings of an unquoted URL value, including opening marks. */
const CUTS = /[,;)\]}'"([{]/;
const MIN_PIECE = 4;
/** Longest reading in pieces, which bounds the work for a long list. */
const MAX_PIECES = 32;
/** The readings of a value that `CUTS` split, and whether each one starts the value. */
function readings(value: string) {
  const pieces = [...value.matchAll(/[^,;)\]}'"([{]+/g)].map((m) => ({ start: m.index, end: m.index + m[0].length }));
  const found: { reading: string; head: boolean }[] = [];
  pieces.forEach(({ start }, n) => {
    // The value may be enclosed, as in `'ab,cd'`, but the `x` of `);x` is other text.
    const head = n === 0 && (start === 0 || /['"([{]/.test(value[start - 1]!));
    for (const { end } of pieces.slice(n, n + MAX_PIECES)) {
      const reading = value.slice(start, end);
      const bare = reading.replace(/(?<!:):+$/, "");
      // The marker of a masked value and the scheme of a following URL are not secrets.
      if (bare.toUpperCase() === "REDACTED" || (bare !== reading && /^(?:whips?|rtmps?|srt)$/i.test(bare))) continue;
      if (head) {
        found.push({ reading, head });
        if (bare !== reading) found.push({ reading: bare, head });
      } else if (reading.length >= MIN_PIECE && bare === reading) {
        // A short piece such as the `2` of `v1,2` would match any bundle. A longer reading from the
        // same start adds nothing, because it contains this one.
        found.push({ reading, head });
        break;
      }
    }
  });
  return found;
}
/** A JSON escape such as `\n` is whitespace, although its letter hides a following word boundary. */
const SPACE_ESCAPE = String.raw`\\(?:[nrt]|u(?:00(?:0[9a-d]|20|85|a0)|1680|20(?:0[\da]|2[89f]|5f)|3000|feff))`;
const SPACE = String.raw`(?:[\s\x85]|\\*${SPACE_ESCAPE})`;
/** What can follow the `"` that ends a JSON string. */
const JSON_STRING_END = new RegExp(String.raw`^${SPACE}*(?:$|\\*[,:\]}"])`, "i");
/** The end of a quoted or unquoted key, before its `:` or `=`. */
const KEY_END = String.raw`(?:[\s\x85"'\\]|${SPACE_ESCAPE})*`;
const LINE_BREAK = /[\r\n]|\\(?:[nr]|u000[ad])/i;
const WHIP_FIELD = new RegExp(
  String.raw`(?:\b|(?<=${SPACE_ESCAPE}))(location|credential|username)${KEY_END}[:=](${SPACE}*)`,
  "gi",
);
/** A header or another secret field. After a line break it shows that the previous field was empty. */
const FIELD_START = new RegExp(
  String.raw`^(?:(?:location|credential|username)${KEY_END}[:=]|[a-z][\w-]*:(?:$|${SPACE}))`,
  "i",
);
const STRUCTURE = /^[\s\\"'[\]{}(),:;]*$/;
/** An unquoted JSON container or literal is not a secret, such as the `[` of `"location":[]`. */
const isJsonValue = (s: string) => /^(?:null|true|false|\s*)$/.test(s) || (/^[[{]/.test(s) && STRUCTURE.test(s));
/**
 * Whether `quote` after `before` ends the string around an empty field, as in `{"log":"Location: ","x":1}`,
 * so that `value` is the JSON structure after that string.
 */
function closesString(before: string, quote: string, value: string) {
  if (!STRUCTURE.test(value) || !/^\s*[,\]}]/.test(value)) return false;
  return (openLayers(before, quote.slice(-1)) & quoteLayer(quote.length - 1)) !== 0;
}
/** A URL or resource path in a field that otherwise holds an opaque value, where a `/` separates nothing. */
const isUrlShaped = (s: string) => s.includes("://") || s.startsWith("//") || s.toLowerCase().startsWith("/whip/resource/");
/** A value that is already masked. Its `]` may count as trailing punctuation. */
const MASKED = /^(?:whips?:\/\/)?\[REDACTED\]?$/i;
class Secrets {
  private forms = new Set<string>();
  add(value?: string | null) {
    if (!value?.trim()) return;
    for (const raw of decoded(value)) {
      for (const s of new Set([raw, raw.trim()])) {
        if (!s || MASKED.test(s.trim())) continue;
        const encoded = encodeQueryValue(s);
        for (const form of [s, encoded]) {
          this.forms.add(normalize(form));
          this.forms.add(normalize(JSON.stringify(form).slice(1, -1)));
        }
      }
    }
  }
  url(raw?: string | null) {
    this.add(raw);
    if (!raw) return;
    const parts = /^(rtmps?|srt|whips?):\/\/([^/?#]*)([^?#]*)(?:\?([^#]*))?(?:#(.*))?/i.exec(raw.trim());
    if (!parts) return;
    const [, scheme, authority = "", path = "", query = "", fragment] = parts;
    if (authority.includes("@"))
      authority
        .slice(0, authority.lastIndexOf("@"))
        .split(":")
        .forEach((v) => this.add(v));
    if (scheme?.toLowerCase().startsWith("whip")) this.resource(raw, true);
    else if (scheme?.toLowerCase() !== "srt") {
      const tail = path.split("/").slice(2);
      this.add(tail.join("/"));
      tail.forEach((v) => this.add(v));
    }
    for (const pair of query.split("&")) if (pair.includes("=")) this.add(pair.slice(pair.indexOf("=") + 1));
    for (const value of srtCredentials(raw)) this.add(value);
    this.add(fragment);
  }
  resource(raw: string, endpoint = false) {
    this.add(raw);
    const reference = raw.replace(/^(?:\w+:)?\/\/[^/?#]*/, "");
    const rawPath = reference.split(/[?#]/)[0]!;
    const path = endpoint ? rawPath : rawPath.replace(/^[^]*?(?:^|\/)whip\\*\/resource\\*\//i, "");
    this.add(path);
    for (const part of path.split("/")) {
      if (part !== "." && part !== "..") this.add(part);
      for (const form of decoded(part)) {
        if (!form.includes("/")) continue;
        for (const segment of form.split("/")) if (segment !== "." && segment !== "..") this.add(segment);
      }
    }
    for (const part of reference.slice(reference.split(/[?#]/)[0]!.length).split(/[?&#=]/)) {
      this.add(part);
      this.add(part.replaceAll("+", " "));
    }
  }
  /** Register a URL or resource path. Only a WHIP URL also has userinfo. */
  private whip(raw: string) {
    if (hasWhipScheme(raw)) this.url(raw);
    else this.resource(raw);
  }
  /** Register the shorter readings of an unquoted URL, for every path segment and query value. */
  private cuts(url: string, register: (url: string) => void) {
    const host = /^(?:\w+:)?\/\/\[[\da-f:.]+\]/i.exec(url)?.[0].length ?? 0;
    const cut = url.slice(host).search(URL_PUNCTUATION);
    if (cut >= 0) register(url.slice(0, host + cut));
    const reference = url.replace(/^(?:\w+:)?\/\/[^/?#]*/, "");
    const path = reference.split(/[?#]/)[0]!;
    for (const part of path.split("/")) {
      if (CUTS.test(part)) for (const { reading } of readings(part)) this.resource(reading, true);
    }
    const addForm = (value: string) => {
      this.add(value);
      this.add(value.replaceAll("+", " "));
    };
    for (const part of reference.slice(path.length).split(/[?&#]/)) {
      if (!CUTS.test(part)) continue;
      const first = part.indexOf("=");
      const start = CUTS.test(part.slice(0, Math.max(first, 0))) ? 0 : first + 1;
      for (const { reading: piece, head } of readings(part.slice(start))) {
        if (head) {
          addForm(piece);
          continue;
        }
        const equals = piece.indexOf("=");
        const value = piece.slice(equals + 1);
        // The key of a later `next=1` is not a value and could match any bundle, but the `=` of `sec==` is padding.
        const bare = piece.replace(/=+$/, "");
        for (const v of [piece, bare.includes("=") || equals < 0 ? value : bare])
          if (v.length >= MIN_PIECE && !v.endsWith(":")) addForm(v);
      }
    }
  }
  /** Register every spelling of the unquoted URL at `text[start]`. */
  private urlToken(text: string, start: number, register: (url: string) => void, from = start) {
    const rest = text.slice(start);
    const host = /^(?:\w+:)?\/\/\[[\da-f:.]+\]/i.exec(rest)?.[0].length ?? 0;
    const tail = rest.slice(host, host + tokenLength(rest.slice(host), /[\s\p{Cc}"<>\\]/u));
    // `{` alone opens an object, as in `"location":{"x":1}`.
    const trimmed = tail.replace(/[,;)\]}'{]+$/, "");
    const head = text.slice(from, start + host);
    const url = head + trimmed;
    if (isJsonValue(url)) return;
    const { spellings, final } = unescaped(url, Infinity);
    spellings.forEach((s) => this.add(s));
    register(final);
    if (text[from - 1] !== '"') this.cuts(final, register);
    // Only the whole token: a lone `,` or `}` as a path segment would match any bundle.
    this.add(head + tail);
  }
  private whipFields(text: string) {
    for (const m of text.matchAll(WHIP_FIELD)) {
      const start = m.index + m[0].length;
      if (LINE_BREAK.test(m[2]!) && FIELD_START.test(text.slice(start))) continue;
      const line = text.slice(start).split(/[\r\n]/, 1)[0]!;
      const register = (raw: string, levels: number, quoted = false) => {
        const { spellings, final } = unescaped(raw, levels);
        spellings.forEach((s) => this.add(s));
        if (m[1]!.toLowerCase() === "location") this.whip(final);
        else if (isUrlShaped(final)) {
          this.whip(final);
          if (!quoted) this.cuts(final, (url) => this.whip(url));
        }
      };
      const before = text.slice(0, start);
      const data = dataBackslashes(before, line);
      const quote = /^\\*["']/.exec(line)?.[0];
      if (data) register(line.slice(0, data), Infinity);
      else if (quote) {
        const body = line.slice(quote.length);
        const value = body.slice(0, closingQuote(before, quote, body));
        if (closesString(before, quote, value)) continue;
        // Each JSON layer around an escaped `"` adds one level of escaping to the value. A `'` is not
        // escaped by the layers around it, so they are unknown.
        register(value, quote.endsWith("'") ? Infinity : Math.floor(Math.log2(quote.length)) + 1, true);
      } else if (m[1]!.toLowerCase() === "location") this.urlToken(text, start, (raw) => this.whip(raw));
      else {
        const value = line.slice(0, tokenLength(line, /[\s\p{Cc};,"'\\)\]}<>]/u));
        if (!isJsonValue(value)) register(value, Infinity);
      }
    }
  }
  text(value?: string | null) {
    if (!value) return;
    for (const s of decoded(value)) {
      this.whipFields(s);
      for (const { index } of s.matchAll(/\/whip\/resource\//gi)) {
        const from = s.slice(0, index).search(/[^\s"'<>{}\]),;=\\]*$/);
        this.urlToken(s, index, (raw) => this.whip(raw), from);
      }
      for (const { index } of s.matchAll(/whips?:\/\//gi)) this.urlToken(s, index, (url) => this.url(url));
      for (const [url] of s.matchAll(/(?:rtmps?|srt):\/\/[^\s"']+/gi)) this.url(url);
      for (const m of s.matchAll(
        /(?:bearer\s+|(?:(?:access|refresh|oauth)[ _-]*token|client[ _-]*secret|(?:api|stream)[ _-]*key|pass[ _-]*phrase|stream[ _-]*id)\s*[:=]\s*)(?:"([^"]*)"|'([^']*)'|([^\t-\r &#,;]+))/gi,
      ))
        this.add(m[1] ?? m[2] ?? m[3]);
      for (const [token] of s.matchAll(/(?:sk-|ghp_|AIza)[\w.~+/=-]+/g)) {
        const key = token.replace(/\.+$/, "");
        if (key !== "sk-" && key !== "ghp_" && key !== "AIza") this.add(key);
      }
    }
  }
  hits(value: unknown): boolean {
    if (typeof value === "string") {
      if (redactUserProfilePaths(value) !== value) return true;
      const text = normalize(value);
      for (const form of this.forms) if (text.includes(form)) return true;
    } else if (Array.isArray(value)) return value.some((v) => this.hits(v));
    else if (value && typeof value === "object")
      return Object.entries(value).some(([k, v]) => this.hits(k) || this.hits(v));
    return false;
  }
}
export function safeOutputMessage(code: OutputErrorCode, urls: readonly string[], keys: readonly string[]) {
  const secrets = new Secrets();
  urls.forEach((s) => secrets.url(s));
  keys.forEach((s) => secrets.add(s));
  return [messages[code], messages.output_error].find((s) => !secrets.hits(s)) ?? null;
}
function required(v: unknown) {
  const n = counter(v);
  if (n === null) throw new Error(EXPORT_FAILURE);
  return n;
}
const ordinal = (v: number | undefined) => required(v === undefined ? 0 : v);
const known = (v: unknown, list: readonly string[]) => (typeof v === "string" && list.includes(v) ? v : null);
const encoder = (v: unknown) => known(v, ["auto", "x264", "nvenc", "amf", "qsv", "vaapi", "video_toolbox"]);
function health(s: OutputStats | StreamTargetStatus) {
  return {
    render_dropped_frames: counter(s.render_dropped_frames),
    encode_dropped_frames: counter(s.encode_dropped_frames),
    network_dropped_frames: counter(s.network_dropped_frames),
    actual_fps: measurement(s.actual_fps),
    actual_bitrate_kbps: measurement(s.actual_bitrate_kbps),
  };
}
function stats(s: OutputStats) {
  return {
    video_frames: required(s.video_frames),
    audio_blocks: required(s.audio_blocks),
    video_bytes: required(s.video_bytes),
    audio_bytes: required(s.audio_bytes),
    bytes_written: required(s.bytes_written),
    dropped_frames: required(s.dropped_frames),
    started_at_ms: required(s.started_at_ms),
    elapsed_ms: required(s.elapsed_ms),
    live: s.live === true,
    ...health(s),
  };
}
export function buildDiagnosticBundle(i: DiagnosticBundleInput): string {
  try {
    const secrets = new Secrets();
    i.secretCandidates?.forEach((s) => { secrets.add(s); secrets.text(s); });
    function endpoint(raw?: string | null) {
      secrets.url(raw);
      const base = streamUrlBaseForStorage(raw ?? "");
      // Storage reduction lowercases the scheme and validates IPv6 and decimal ports.
      const scheme = /^(rtmps?|srt|whips?):\/\/(?:[\w.-]+|\[[\da-f:.]+\])(?::\d+)?(?:\/|$)/i.exec(base)?.[1];
      return scheme ? scheme.toLowerCase() + "://[REDACTED]" : null;
    }
    function error(raw: string | null, value?: OutputErrorCode | null) {
      secrets.text(raw);
      const code =
        typeof value === "string" && Object.prototype.hasOwnProperty.call(messages, value) ? value : raw ? "output_error" : null;
      return code ? { code, message: messages[code] } : null;
    }
    const { outputStatus: o, outputSettings: s, capabilities: c, mode } = i;
    if (mode !== "desktop" && mode !== "browser") throw new Error(EXPORT_FAILURE);
    const r = i.renderer === undefined ? c?.renderer : i.renderer;
    secrets.text(o.recording.warning);
    secrets.text(o.streaming.warning);
    secrets.text(s.record_path);
    secrets.text(s.encoder_preset);
    const version =
      typeof i.appVersion === "string" &&
      /^\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?(?:\+[0-9A-Za-z.-]+)?$/.test(i.appVersion)
        ? i.appVersion
        : null;
    const bundle = {
      schema_version: 1,
      exported_at_ms: required(i.exportedAtMs),
      app: { name: "Flat Stream", version, mode },
      os: mode === "browser" ? "browser" : (known(i.os, ["linux", "macos", "windows"]) ?? "other"),
      capabilities: {
        ffmpeg_available: c?.ffmpegAvailable === true,
        ffprobe_available: c?.ffprobeAvailable === true,
        recording_available: c?.recordingAvailable === true,
        streaming_available: c?.streamingAvailable === true,
        available_encoders: [...new Set((c?.availableEncoders ?? []).filter(encoder))],
        native_capture: c?.nativeCapture?.available === true,
        native_audio: c?.nativeAudio?.available === true,
      },
      renderer: { backend: known(r?.backend, ["wgpu", "software"]), gpu_error_count: counter(r?.gpuErrorCount) },
      active_encoder: encoder(o.activeEncoder),
      output_settings: {
        width: required(s.width),
        height: required(s.height),
        fps: required(s.fps),
        video_bitrate_kbps: required(s.video_bitrate_kbps),
        audio_bitrate_kbps: required(s.audio_bitrate_kbps),
        video_codec: known(s.video_codec, VIDEO_CODECS),
        audio_codec: known(s.audio_codec, AUDIO_CODECS),
        encoder: encoder(s.encoder),
        rate_control: known(s.rate_control, RATE_CONTROL_MODES),
        record_format: known(s.record_format, RECORD_FORMATS),
        dynamic_bitrate: s.dynamic_bitrate === true,
        endpoint: endpoint(s.rtmp_url),
      },
      output_status: {
        recording_paused: o.recordingPaused === true,
        replay_buffer_active: o.replayBufferActive === true,
        texture_share_live: o.textureShareLive === true,
        virtual_camera_live: o.virtualCameraLive === true,
        streaming_adjusting: o.streamingAdjusting === true,
        effective_video_bitrate_kbps: counter(o.effectiveVideoBitrateKbps),
        single_stream_live: o.singleStreamLive === true,
        reconnecting: o.reconnecting === true,
        reconnect_attempts: ordinal(o.reconnectAttempts),
        next_retry_in_ms: counter(o.nextRetryInMs),
        retry_available: o.retryAvailable === true,
        single_stream_endpoint: endpoint(i.singleStreamUrl),
        recording_error: error(o.recordingError, o.recordingErrorCode),
        streaming_error: error(o.streamingError, o.streamingErrorCode),
        recording: stats(o.recording),
        streaming: stats(o.streaming),
      },
      stream_targets: (o.streamTargets ?? []).map((t, index) => {
        const raw = i.streamTargetUrls?.[index];
        return {
          target_index: index + 1,
          platform: known(
            t.platform,
            STREAM_PLATFORMS.map((p) => p.id),
          ),
          orientation: known(t.orientation, ["landscape", "portrait"]),
          endpoint: endpoint(raw === undefined ? t.endpoint : raw),
          width: required(t.width),
          height: required(t.height),
          video_bitrate_kbps: required(t.video_bitrate_kbps),
          effective_video_bitrate_kbps: counter(t.effective_video_bitrate_kbps),
          frames_written: required(t.frames_written),
          dropped_frames: required(t.dropped_frames),
          elapsed_ms: required(t.elapsed_ms),
          adjusting: t.adjusting === true,
          live: t.live === true,
          reconnecting: t.reconnecting === true,
          reconnect_attempts: ordinal(t.reconnect_attempts),
          next_retry_in_ms: counter(t.next_retry_in_ms),
          retry_available: t.retry_available === true,
          last_error: error(t.last_error, t.last_error_code),
          ...health(t),
        };
      }),
    };
    const bytes = JSON.stringify(bundle);
    if (secrets.hits(bytes) || secrets.hits(bundle) || secrets.hits(JSON.parse(bytes))) throw new Error(EXPORT_FAILURE);
    return bytes;
  } catch {
    throw new Error(EXPORT_FAILURE);
  }
}
