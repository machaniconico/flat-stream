import type { OutputConfig, OutputStatus, OutputStats, StreamTargetStatus } from "./types";

export interface TelemetrySample {
  bitrateKbps: number;
  dropRatePercent: number;
}

function sanitizeBitrate(value: number): number {
  return Number.isFinite(value) && value > 0 ? value : 0;
}

function sanitizeDropRate(value: number): number {
  if (!Number.isFinite(value) || value <= 0) return 0;
  return Math.min(100, value);
}

export function pushTelemetrySample(
  history: readonly TelemetrySample[],
  sample: TelemetrySample,
  maxSamples = 60,
): TelemetrySample[] {
  const limit = Number.isFinite(maxSamples) ? Math.max(0, Math.floor(maxSamples)) : 60;
  if (limit === 0) return [];
  const next = [
    ...history,
    {
      bitrateKbps: sanitizeBitrate(sample.bitrateKbps),
      dropRatePercent: sanitizeDropRate(sample.dropRatePercent),
    },
  ];
  return next.length > limit ? next.slice(next.length - limit) : next;
}

export type TelemetryHealth = "good" | "warn" | "critical";

export function summarizeTelemetry(history: readonly TelemetrySample[]) {
  if (history.length === 0) {
    return {
      avgBitrateKbps: 0,
      minBitrateKbps: 0,
      maxBitrateKbps: 0,
      latestDropRatePercent: 0,
      health: "good" as TelemetryHealth,
    };
  }
  let sum = 0;
  let min = Infinity;
  let max = -Infinity;
  for (const sample of history) {
    const bitrate = sanitizeBitrate(sample.bitrateKbps);
    sum += bitrate;
    if (bitrate < min) min = bitrate;
    if (bitrate > max) max = bitrate;
  }
  const latestDropRatePercent = sanitizeDropRate(history[history.length - 1]!.dropRatePercent);
  const health: TelemetryHealth =
    latestDropRatePercent >= 5 ? "critical" : latestDropRatePercent >= 1 ? "warn" : "good";
  return {
    avgBitrateKbps: sum / history.length,
    minBitrateKbps: min,
    maxBitrateKbps: max,
    latestDropRatePercent,
    health,
  };
}

function round(value: number): number {
  return Math.round(value * 100) / 100;
}

export function buildSparklinePoints(values: readonly number[], width: number, height: number): string {
  if (values.length === 0) return "";
  const safeWidth = Number.isFinite(width) ? Math.max(0, width) : 0;
  const safeHeight = Number.isFinite(height) ? Math.max(0, height) : 0;
  if (values.length === 1) {
    const y = round(safeHeight / 2);
    return `0,${y} ${round(safeWidth)},${y}`;
  }
  const finite = values.map((value) => (Number.isFinite(value) ? value : 0));
  const min = Math.min(...finite);
  const max = Math.max(...finite);
  const halfMin = min / 2;
  const halfMax = max / 2;
  const halfSpan = halfMax - halfMin;
  const usable = Math.max(0, safeHeight - 2);
  const top = Math.min(safeHeight, Math.max(1, safeHeight - 1));
  return finite
    .map((value, index) => {
      const x = round((safeWidth * index) / (finite.length - 1));
      const ratio = halfSpan > 0 ? (value / 2 - halfMin) / halfSpan : 0.5;
      const y = round(top - (Number.isFinite(ratio) ? ratio : 0.5) * usable);
      return `${x},${y}`;
    })
    .join(" ");
}

export const MAX_STREAM_HEALTH_SAMPLES = 60;
export const STREAM_HEALTH_WARN_PERCENT = 1;
export const STREAM_HEALTH_CRITICAL_PERCENT = 5;

export interface StreamOutputCursor {
  readonly projectEpoch: number;
  readonly outputSeq: number;
}

export interface DropBreakdown {
  readonly total: number | null;
  readonly render: number | null;
  readonly encode: number | null;
  readonly network: number | null;
  readonly unattributed: number | null;
}

export type StreamHealth = "idle" | "good" | "warn" | "critical" | "adjusting" | "reconnecting" | "failed";

export interface StreamHealthSample {
  readonly framesWritten: number | null;
  readonly elapsedMs: number | null;
  readonly startedAtMs: number | null;
  readonly drops: DropBreakdown;
  readonly actualFps: number | null;
  readonly targetFps: number | null;
  readonly actualBitrateKbps: number | null;
  readonly targetBitrateKbps: number | null;
}

export interface StreamTelemetryState {
  readonly cursor: StreamOutputCursor | null;
  readonly mode: "single" | "multi" | null;
  readonly samples: readonly StreamHealthSample[];
}

export type StreamMetric = "fps" | "bitrate";
export interface StreamMetricSeries {
  readonly actual: readonly (number | null)[];
  readonly target: readonly (number | null)[];
}
export type SparklinePoint = readonly [x: number, y: number];
export interface StreamSparkline {
  readonly actual: readonly (readonly SparklinePoint[])[];
  readonly target: readonly (readonly SparklinePoint[])[];
}

export function measurement(v: unknown): number | null {
  return typeof v === "number" && Number.isFinite(v) && v >= 0 ? v || 0 : null;
}
export function counter(v: unknown): number | null {
  return Number.isSafeInteger(v) ? measurement(v) : null;
}
const valid = (c: StreamOutputCursor) => counter(c.projectEpoch) !== null && counter(c.outputSeq) !== null;
export function isCurrentStreamOutput(request: StreamOutputCursor, current: StreamOutputCursor) {
  return (
    valid(request) && request.projectEpoch === current.projectEpoch && request.outputSeq === current.outputSeq
  );
}
export function resetStreamTelemetry(cursor?: StreamOutputCursor | null): StreamTelemetryState {
  return { cursor: cursor && valid(cursor) ? cursor : null, mode: null, samples: [] };
}
export function streamDropBreakdown(
  stats:
    | Pick<
        OutputStats | StreamTargetStatus,
        "dropped_frames" | "render_dropped_frames" | "encode_dropped_frames" | "network_dropped_frames"
      >
    | null
    | undefined,
): DropBreakdown {
  const total = counter(stats?.dropped_frames),
    render = counter(stats?.render_dropped_frames),
    encode = counter(stats?.encode_dropped_frames),
    network = counter(stats?.network_dropped_frames);
  const unattributed =
    total === null ? null : [render, encode, network].reduce<number>((n, x) => Math.max(0, n - (x ?? 0)), total);
  return { total, render, encode, network, unattributed };
}
const installed = (t: StreamTargetStatus) => t.live && !t.adjusting;
const singleLive = (o: OutputStatus) =>
  !o.streamingAdjusting &&
  (typeof o.singleStreamLive === "boolean" ? o.singleStreamLive : o.streaming.live && !o.reconnecting);
export function streamActive(o?: OutputStatus | null) {
  return !!(
    o &&
    (o.streaming.live ||
      o.reconnecting ||
      o.streamingAdjusting ||
      o.streamTargets?.some((t) => t.live || t.reconnecting || t.adjusting))
  );
}
export function targetRate(o: OutputStatus | null, configured: number) {
  const rows = o?.streamTargets;
  if (!rows?.length) return measurement(o?.effectiveVideoBitrateKbps) ?? measurement(configured);
  const live = rows.filter(installed);
  let sum = 0;
  for (const row of live.length ? live : rows) {
    const rate = measurement(row.effective_video_bitrate_kbps) ?? measurement(row.video_bitrate_kbps);
    if (rate === null) return null;
    sum += rate;
  }
  return measurement(sum);
}
export function sampleStreamOutput(
  state: StreamTelemetryState,
  cursor: StreamOutputCursor,
  output: OutputStatus,
  config: Pick<OutputConfig, "fps" | "video_bitrate_kbps">,
): StreamTelemetryState {
  const prev = state.cursor;
  if (
    !valid(cursor) ||
    (prev &&
      (cursor.projectEpoch < prev.projectEpoch ||
        (cursor.projectEpoch === prev.projectEpoch && cursor.outputSeq <= prev.outputSeq)))
  )
    return state;
  const base = prev && cursor.projectEpoch > prev.projectEpoch ? resetStreamTelemetry() : state;
  if (!streamActive(output)) return { ...base, cursor };
  const rows = output.streamTargets ?? [],
    s = output.streaming;
  const mode = rows.length ? "multi" : "single",
    live = rows.length ? rows.some(installed) : singleLive(output);
  const sample: StreamHealthSample = {
    framesWritten: counter(s.video_frames),
    elapsedMs: counter(s.elapsed_ms),
    startedAtMs: counter(s.started_at_ms),
    drops: streamDropBreakdown(s),
    actualFps: live ? measurement(s.actual_fps) : null,
    actualBitrateKbps: live ? measurement(s.actual_bitrate_kbps) : null,
    targetFps: measurement(config.fps),
    targetBitrateKbps: targetRate(output, config.video_bitrate_kbps),
  };
  const last = base.samples.at(-1);
  const decreased = (a: number | null, b: number | null) => a !== null && b !== null && a > b;
  const reset =
    base.mode !== mode ||
    (last &&
      (decreased(last.framesWritten, sample.framesWritten) ||
        decreased(last.elapsedMs, sample.elapsedMs) ||
        decreased(last.drops.total, sample.drops.total) ||
        (last.startedAtMs && sample.startedAtMs && last.startedAtMs !== sample.startedAtMs)));
  return {
    cursor,
    mode,
    samples: reset ? [sample] : [...base.samples.slice(1 - MAX_STREAM_HEALTH_SAMPLES), sample],
  };
}
export function deriveStreamHealth(o: OutputStatus | null | undefined): StreamHealth {
  if (!o) return "idle";
  const rows = o.streamTargets ?? [];
  if (o.reconnecting || rows.some((t) => t.reconnecting)) return "reconnecting";
  if (
    o.streamingErrorCode ||
    o.streamingError ||
    rows.some((t) => !t.live && !t.adjusting && (t.last_error_code || t.last_error))
  )
    return "failed";
  if (o.streamingAdjusting || rows.some((t) => t.adjusting)) return "adjusting";
  if (!(rows.length ? rows.some(installed) : singleLive(o))) return "idle";
  const dropped = counter(o.streaming.dropped_frames),
    written = counter(o.streaming.video_frames);
  const percent = dropped && written !== null ? (dropped / (written + dropped)) * 100 : 0;
  return percent >= STREAM_HEALTH_CRITICAL_PERCENT
    ? "critical"
    : percent >= STREAM_HEALTH_WARN_PERCENT
      ? "warn"
      : "good";
}
export function selectStreamMetricSeries(
  samples: readonly StreamHealthSample[],
  metric: StreamMetric,
): StreamMetricSeries {
  return {
    actual: samples.map((s) => (metric === "fps" ? s.actualFps : s.actualBitrateKbps)),
    target: samples.map((s) => (metric === "fps" ? s.targetFps : s.targetBitrateKbps)),
  };
}
export function buildStreamSparkline(series: StreamMetricSeries, width: number, height: number): StreamSparkline {
  const w = measurement(width) ?? 0,
    h = measurement(height) ?? 0,
    n = Math.max(series.actual.length, series.target.length);
  const ceiling =
    [...series.actual, ...series.target].reduce<number>((m, v) => Math.max(m, measurement(v) ?? 0), 0) || 1;
  const round = (x: number, max: number) => Math.min(max, Number(x.toFixed(2)));
  function segments(values: readonly (number | null)[]) {
    const result: SparklinePoint[][] = [];
    let run: SparklinePoint[] | undefined;
    for (let i = 0; i < n; i++) {
      const v = measurement(values[i]);
      if (v === null) {
        run = undefined;
        continue;
      }
      if (!run) {
        run = [];
        result.push(run);
      }
      run.push([round(n === 1 ? w / 2 : w * (i / (n - 1)), w), round(h * (1 - v / ceiling), h)]);
    }
    return result;
  }
  return { actual: segments(series.actual), target: segments(series.target) };
}
