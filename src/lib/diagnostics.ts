import { srtCredentials, encodeQueryValue, normalizeEscapes as normalize } from "./srtUrl";
import { STREAM_PLATFORMS, streamUrlBaseForStorage } from "./streamPlatforms";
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
class Secrets {
  private forms = new Set<string>();
  add(value?: string | null) {
    if (!value?.trim()) return;
    for (const raw of decoded(value)) {
      for (const s of new Set([raw, raw.trim()])) {
        if (!s) continue;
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
    const parts = /^(rtmps?|srt):\/\/([^/?#]*)([^?#]*)(?:\?([^#]*))?(?:#(.*))?/i.exec(raw.trim());
    if (!parts) return;
    const [, scheme, authority = "", path = "", query = "", fragment] = parts;
    if (authority.includes("@"))
      authority
        .slice(0, authority.lastIndexOf("@"))
        .split(":")
        .forEach((v) => this.add(v));
    if (scheme?.toLowerCase() !== "srt") {
      const tail = path.split("/").slice(2);
      this.add(tail.join("/"));
      tail.forEach((v) => this.add(v));
    }
    for (const pair of query.split("&")) if (pair.includes("=")) this.add(pair.slice(pair.indexOf("=") + 1));
    for (const value of srtCredentials(raw)) this.add(value);
    this.add(fragment);
  }
  text(value?: string | null) {
    if (!value) return;
    for (const s of decoded(value)) {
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
    i.secretCandidates?.forEach((s) => secrets.add(s));
    function endpoint(raw?: string | null) {
      secrets.url(raw);
      const base = streamUrlBaseForStorage(raw ?? "");
      // Storage reduction lowercases the scheme and validates IPv6 and decimal ports.
      const scheme = /^(rtmps?|srt):\/\/(?:[\w.-]+|\[[\da-f:.]+\])(?::\d+)?(?:\/|$)/i.exec(base)?.[1];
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
    if (secrets.hits(bytes) || secrets.hits(bundle)) throw new Error(EXPORT_FAILURE);
    return bytes;
  } catch {
    throw new Error(EXPORT_FAILURE);
  }
}
