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
  const health: TelemetryHealth = latestDropRatePercent >= 5
    ? "critical"
    : latestDropRatePercent >= 1
      ? "warn"
      : "good";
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
