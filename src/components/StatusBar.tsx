import { formatClock } from "../lib/format";
import { useStudio } from "../store/studio";

export function StatusBar() {
  const output = useStudio((s) => s.output);
  const renderer = useStudio((s) => s.capabilities?.renderer);
  const config = useStudio((s) => s.project.output);
  const rec = output?.recording;
  const live = output?.streaming;
  const targets = output?.streamTargets ?? [];
  const errors = targets.filter((t) => t.last_error).length;
  const sinks = [rec, live].filter((sink) => sink?.live);
  const dropped = sinks.reduce((sum, sink) => sum + (sink?.dropped_frames ?? 0), 0);
  const total = sinks.reduce((sum, sink) => sum + (sink?.video_frames ?? 0), dropped);
  const encoder = rec?.live && !live?.live && config.record_format === "webm"
    ? "VP9" : (output?.activeEncoder ?? config.encoder).toUpperCase();
  return (
    <footer aria-label="出力ステータス" className="num flex flex-wrap items-center gap-x-4 gap-y-1 border-t border-line bg-panel px-3 py-1.5 text-xs text-muted">
      {output?.virtualCameraLive && <span role="status" title={output.virtualCameraDevice ?? undefined}
        className="rounded border border-mon px-1.5 font-semibold text-mon">VCAM</span>}
      {live?.live && <span className="font-semibold text-live">LIVE {targets.length > 0 && `${targets.filter((t) => t.live).length}/${targets.length} `}{formatClock(live.elapsed_ms)}</span>}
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
    </footer>
  );
}
