import { useLayoutEffect, useRef, useState } from "react";
import { getProjectEpoch, useStudio } from "../store/studio";
import { downloadBlob } from "../lib/clipBuffer";
import {
  buildStreamSparkline,
  counter,
  deriveStreamHealth,
  measurement,
  selectStreamMetricSeries,
  streamActive,
  streamDropBreakdown,
  targetRate,
  type StreamMetric,
  type StreamHealth,
} from "../lib/streamTelemetry";
import { Modal } from "./ui";

const unavailable = "\u2014";
const labels: Record<StreamHealth, string> = {
  idle: "未配信",
  good: "正常",
  warn: "ドロップ増加",
  critical: "ドロップ率警告",
  adjusting: "ビットレート調整中",
  reconnecting: "再接続中",
  failed: "配信エラー",
};
const button = "btn focus-visible:ring-2 focus-visible:ring-select";
const drops = [
  ["total", "合計"],
  ["render", "レンダー"],
  ["encode", "エンコード"],
  ["network", "ネットワーク"],
  ["unattributed", "原因未特定"],
] as const;
function Gauges({ rtt_ms: rtt, packet_loss_pct: loss }: Pick<import("../lib/types").OutputStats, "rtt_ms" | "packet_loss_pct">) {
  return <>
    {rtt != null && Number.isFinite(rtt) && rtt >= 0 && <span>RTT {rtt.toFixed(1)} ms</span>}
    {loss != null && Number.isFinite(loss) && loss >= 0 && loss <= 100 && <span>Packet Loss {loss.toFixed(1)}%</span>}
  </>;
}
function countdown(ms?: number | null) {
  const n = counter(ms);
  return n !== null && <span className="text-muted">待機時間: {n} ms</span>;
}
function Chart({ metric }: { metric: StreamMetric }) {
  const config = useStudio((s) => s.project.output);
  const output = useStudio((s) => s.output);
  const samples = useStudio((s) => s.streamTelemetry.samples);
  const series = selectStreamMetricSeries(samples, metric);
  const lines = buildStreamSparkline(series, 120, 32);
  const fps = metric === "fps";
  const active = streamActive(output) && samples.length > 0;
  const target = active
    ? series.target.at(-1)
    : fps
      ? measurement(config.fps)
      : targetRate(output, config.video_bitrate_kbps);
  const format = (v?: number | null) => (v == null ? unavailable : fps ? v.toFixed(1) + " fps" : Math.round(v) + " kbps");
  const label = fps ? " FPS" : "ビットレート";
  return (
    <figure className="min-w-0 rounded border border-line bg-obsidian p-3">
      <figcaption className="space-y-1">
        <div className="font-semibold text-mon">
          実測{label}: {format(active ? series.actual.at(-1) : null)}
        </div>
        <div className="text-muted">
          目標{label}: {format(target)}
        </div>
      </figcaption>
      <svg
        role="img"
        aria-label={fps ? "配信 FPS 推移" : "配信ビットレート実測・目標推移"}
        viewBox="0 0 120 32"
        className="mt-3 w-full overflow-visible"
      >
        {(["target", "actual"] as const).map((kind) => (
          <g key={kind} className={kind === "actual" ? "text-mon" : "text-muted"}>
            {lines[kind].map((run, i) =>
              run.length === 1 ? (
                <circle key={i} data-series={kind} cx={run[0]![0]} cy={run[0]![1]} r={1} fill="currentColor" />
              ) : (
                <polyline
                  key={i}
                  data-series={kind}
                  points={run.map(([x, y]) => x + "," + y).join(" ")}
                  fill="none"
                  stroke="currentColor"
                  strokeDasharray={kind === "target" ? "3 2" : undefined}
                />
              ),
            )}
          </g>
        ))}
      </svg>
    </figure>
  );
}
export function StreamHealthModal({ onClose }: { onClose: () => void }) {
  const epoch = useStudio(getProjectEpoch);
  return (
    <Modal title="配信ヘルス" onClose={onClose}>
      <HealthPanel key={epoch} epoch={epoch} />
    </Modal>
  );
}
function HealthPanel({ epoch }: { epoch: number }) {
  const output = useStudio((s) => s.output);
  const starting = useStudio((s) => s.pending.streaming);
  const retry = useStudio((s) => s.retryStreamReconnect);
  const api = useStudio((s) => s.api);
  const rows = output?.streamTargets ?? [];
  const health = deriveStreamHealth(output);
  const counts = streamDropBreakdown(output?.streaming);
  const [busy, setBusy] = useState(false);
  const [feedback, setFeedback] = useState<{ error: boolean; text: string } | null>(null);
  const mounted = useRef(false);
  useLayoutEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
    };
  }, []);
  async function act(action: "copy" | "download" | "retry", id?: string) {
    if (busy) return;
    setBusy(true);
    setFeedback(null);
    const current = () => mounted.current && epoch === getProjectEpoch();
    let failure = action === "retry" ? "再接続を要求できませんでした" : "安全な診断バンドルを作成できませんでした";
    try {
      let text = "再接続を要求しました";
      if (action === "retry") {
        await (id === undefined ? retry() : retry(id));
      } else {
        const json = await api.exportDiagnosticBundle();
        if (!current()) return;
        const method = action === "copy" ? "コピー" : "ダウンロード";
        failure = "診断 JSON を" + method + "できませんでした";
        if (action === "copy") await navigator.clipboard.writeText(json);
        else downloadBlob(new Blob([json], { type: "application/json" }), "flat-stream-diagnostic.json");
        text = "診断 JSON を" + method + "しました";
      }
      if (current()) setFeedback({ error: false, text });
    } catch {
      if (current()) setFeedback({ error: true, text: failure });
    } finally {
      if (current()) setBusy(false);
    }
  }
  return (
    <div className="num space-y-4 text-sm text-ink">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div role="status" aria-label="配信状態" className="flex flex-wrap items-center gap-2">
          <strong className={health === "good" ? "text-rcd" : health === "idle" ? "text-muted" : "text-warn"}>
            {labels[health]}
          </strong>
          {!rows.length && output?.streaming.live && output.streaming.packet_loss_pct === 0 && (health === "warn" || health === "critical") && (
            <span className="text-muted">直近のパケット受信は正常です</span>
          )}
          {output?.reconnecting && countdown(output.nextRetryInMs)}
        </div>
        {!rows.length && (
          <button
            className={button}
            disabled={busy || starting || output?.retryAvailable !== true}
            onClick={() => act("retry")}
          >
            配信を再接続
          </button>
        )}
      </div>
      {!rows.length && output && <div className="flex flex-wrap gap-2 empty:hidden"><Gauges {...output.streaming} /></div>}
      {!!rows.length && (
        <ul aria-label="配信先一覧" className="divide-y divide-line">
          {rows.map((row, i) => {
            const title = "配信先 " + (i + 1);
            const state = row.reconnecting
              ? "reconnecting"
              : row.adjusting
                ? "adjusting"
                : row.live
                  ? "good"
                  : row.last_error_code || row.last_error
                    ? "failed"
                    : "idle";
            return (
              <li key={row.id} aria-label={title} className="flex flex-wrap items-center gap-2 py-2">
                {title}
                {row.name && <span className="min-w-0 break-all">{row.name}</span>}
                <Gauges {...row} />
                <span className={state === "good" ? "text-rcd" : "text-warn"}>{labels[state]}</span>
                {row.reconnecting && countdown(row.next_retry_in_ms)}
                <button
                  className={button + " ml-auto"}
                  aria-label={title + " を再接続"}
                  disabled={busy || starting || row.retry_available !== true}
                  onClick={() => act("retry", row.id)}
                >
                  再接続
                </button>
              </li>
            );
          })}
        </ul>
      )}
      <div className="grid gap-3 text-xs sm:grid-cols-2">
        <Chart metric="fps" />
        <Chart metric="bitrate" />
      </div>
      <table aria-label="配信ドロップ内訳" className="w-full text-right">
        <caption className="pb-2 text-left font-semibold">ドロップフレーム</caption>
        <tbody>
          {drops.map(([key, label]) => (
            <tr key={key} className="border-t border-line">
              <th scope="row" className="py-1 text-left font-normal text-muted">
                {label}
              </th>
              <td>{counts[key] ?? unavailable}</td>
            </tr>
          ))}
        </tbody>
      </table>
      <section className="space-y-2 border-t border-line pt-3">
        <p className="text-xs text-muted">
          診断には出力設定と現在の統計が含まれます。配信先の URL とキーは除外されます。
        </p>
        <div className="flex flex-wrap gap-2">
          <button className={button} disabled={busy} onClick={() => act("copy")}>
            診断 JSON をコピー
          </button>
          <button className={button} disabled={busy} onClick={() => act("download")}>
            診断 JSON をダウンロード
          </button>
        </div>
        {feedback &&
          (feedback.error ? (
            <p role="alert" aria-label="配信ヘルス操作エラー" className="text-warn">
              {feedback.text}
            </p>
          ) : (
            <p role="status" aria-label="配信ヘルス操作結果" className="text-rcd">
              {feedback.text}
            </p>
          ))}
      </section>
    </div>
  );
}
