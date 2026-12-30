import { StreamHealthModal } from "./StreamHealthModal";
import { useEffect, useState } from "react";
import { effectiveRecordingConfig } from "../lib/codecs";
import { formatClock } from "../lib/format";
import { buildSparklinePoints, pushTelemetrySample, summarizeTelemetry, type TelemetrySample } from "../lib/streamTelemetry";
import type { OutputConfig, RecordingEncoderConfig } from "../lib/types";
import { useStudio } from "../store/studio";

export const DROP_RATE_WARN_PERCENT = 5;
export const DROP_RATE_MIN_FRAMES = 100;

export function StatusBar() {
  const [healthOpen, setHealthOpen] = useState(false);
  const output = useStudio((s) => s.output);
  const renderer = useStudio((s) => s.capabilities?.renderer);
  const config: OutputConfig & { recording_override?: RecordingEncoderConfig } = useStudio((s) => s.project.output);
  const rec = output?.recording;
  const live = output?.streaming;
  const targets = output?.streamTargets ?? [];
  const reconnecting = targets.filter((t) => t.reconnecting).length + Number(!!output?.reconnecting);
  const errors = targets.filter((t) => t.last_error && !t.reconnecting && !t.live && !t.adjusting).length;
  const sinks = [rec, live].filter((sink) => sink?.live);
  const dropped = sinks.reduce((sum, sink) => sum + (sink?.dropped_frames ?? 0), 0);
  const total = sinks.reduce((sum, sink) => sum + (sink?.video_frames ?? 0), dropped);
  const warnDrops = total >= DROP_RATE_MIN_FRAMES && dropped * 100 >= DROP_RATE_WARN_PERCENT * total;
  const encoder = rec?.live && !live?.live && config.record_format === "webm"
    ? "VP9" : (output?.activeEncoder ?? config.encoder).toUpperCase();
  const active = sinks.length > 0;
  const bitrateKbps = rec?.live && !live?.live
    ? config.recording_override?.video_bitrate_kbps ?? effectiveRecordingConfig(config).video_bitrate_kbps
    : output?.effectiveVideoBitrateKbps ?? config.video_bitrate_kbps;
  const dropRatePercent = total > 0 ? (dropped * 100) / total : 0;
  const [telemetry, setTelemetry] = useState<TelemetrySample[]>([]);
  useEffect(() => {
    if (!active) {
      setTelemetry((current) => (current.length > 0 ? [] : current));
      return;
    }
    setTelemetry((current) => pushTelemetrySample(current, { bitrateKbps, dropRatePercent }));
  }, [active, bitrateKbps, dropRatePercent, total]);
  const telemetrySummary = summarizeTelemetry(telemetry);
  const sparkline = active && telemetry.length > 0
    ? buildSparklinePoints(telemetry.map((sample) => sample.bitrateKbps), 56, 16)
    : "";
  return (
    <>
    <footer aria-label="出力ステータス" className="num flex flex-wrap items-center gap-x-4 gap-y-1 border-t border-line bg-panel px-3 py-1.5 text-xs text-muted">
      {output?.virtualCameraLive && <span role="status" title={output.virtualCameraDevice ?? undefined}
        className="rounded border border-mon px-1.5 font-semibold text-mon">VCAM</span>}
      {live?.live && <span className="font-semibold text-live">LIVE {targets.length > 0 && `${targets.filter((t) => t.live).length}/${targets.length} `}{formatClock(live.elapsed_ms)}</span>}
      {output?.effectiveVideoBitrateKbps != null && <span>実効映像ビットレート {output.effectiveVideoBitrateKbps.toLocaleString("ja-JP")} kbps</span>}
      {(output?.streamingAdjusting || targets.some((t) => t.adjusting && !t.reconnecting)) &&
        <span role="status" className="text-warn">ビットレート調整中</span>}
      {live?.live && output?.streamingError && <span className="text-warn">{output.streamingError}</span>}
      {reconnecting > 0 && <span role="status" aria-atomic="true" className="whitespace-nowrap text-warn">再接続中 {reconnecting}</span>}
      {errors > 0 && <span role="status" className="text-rec">配信エラー {errors}</span>}
      {rec?.live && <span className={output?.recordingPaused ? "text-warn" : "text-rec"}>
        {output?.recordingPaused ? "PAUSED" : "REC"} {formatClock(rec.elapsed_ms)}
      </span>}
      <span className={output?.replayBufferActive ? "text-mon" : ""}>
        REPLAY {output?.replayBufferActive ? "ON" : "OFF"} {(output?.highlightSeconds ?? 0).toFixed(1)} / {config.replay_buffer_seconds} s
      </span>
      {renderer && (
        <span title={[renderer.adapterName, renderer.fallbackReason].filter(Boolean).join(" · ") || renderer.backend}
          className={`rounded border border-line-strong px-1.5 font-semibold ${renderer.backend === "wgpu" ? "text-rcd" : renderer.fallbackReason ? "text-warn" : "text-muted"}`}>
          {renderer.backend === "wgpu" ? "GPU" : "CPU"}
        </span>
      )}
      <span className="ml-auto" title="出力設定">
        出力 <span className="text-ink">{encoder}</span>{" "}
        <span>{config.fps} fps · {config.video_bitrate_kbps} kbps</span>
      </span>
      <span className={dropped ? "text-warn" : ""}>DROP {dropped} ({(total ? dropped * 100 / total : 0).toFixed(1)}%)</span>
      {sparkline && <svg role="img" aria-label="配信ビットレート推移" width={56} height={16}
        viewBox="0 0 56 16" className={telemetrySummary.health === "critical" ? "text-rec"
          : telemetrySummary.health === "warn" ? "text-warn" : "text-muted"}>
        <title>{`平均 ${Math.round(telemetrySummary.avgBitrateKbps)} kbps · ドロップ ${telemetrySummary.latestDropRatePercent.toFixed(1)}%`}</title>
        <polyline points={sparkline} fill="none" stroke="currentColor" strokeWidth={1.5} strokeLinecap="round" strokeLinejoin="round" />
      </svg>}
      {warnDrops && <span role="status" className="whitespace-nowrap font-semibold text-warn">ドロップ率警告</span>}
      <button type="button" aria-label="配信ヘルスを開く" aria-haspopup="dialog"
        className="btn btn-quiet text-ink focus-visible:ring-2 focus-visible:ring-select"
        onClick={() => setHealthOpen(true)}>配信ヘルス</button>
    </footer>
    {healthOpen && <StreamHealthModal onClose={() => setHealthOpen(false)} />}
    </>
  );
}
