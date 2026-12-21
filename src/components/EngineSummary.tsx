import { useStudio } from "../store/studio";

export function EngineSummary({ compact = false }: { compact?: boolean }) {
  const capabilities = useStudio((s) => s.capabilities);
  if (!capabilities) return null;
  const { renderer, nativeCapture, nativeAudio } = capabilities;
  const rows = [
    {
      label: "GPU 合成",
      available: renderer && renderer.backend === "wgpu",
      reason: renderer?.fallbackReason,
      status: renderer?.backend === "wgpu" ? "稼働中" : "CPU 使用中",
    },
    {
      label: "ネイティブキャプチャ",
      available: nativeCapture?.available,
      reason: nativeCapture?.reason,
    },
    {
      label: "アプリ別音声",
      available: nativeAudio?.available && nativeAudio.perApp,
      reason: nativeAudio?.reason,
    },
  ];
  return (
    <section aria-label="エンジン基盤" className="mt-3 border-t border-line pt-2 text-xs">
      <h3 className="heading mb-1">エンジン基盤</h3>
      <dl className={compact ? "flex flex-wrap gap-x-4 gap-y-1" : "grid gap-1.5"}>
        {rows.map(({ label, available, reason, status }) => (
          <div key={label} className={compact ? "flex min-w-0 gap-1 [&_dt]:shrink-0" : "grid grid-cols-[9rem_1fr] gap-2"}>
            <dt className="text-muted">{label}</dt>
            <dd className="wrap-anywhere" title={reason ?? undefined}>
              <span className={available ? "text-rcd" : "text-muted"}>
                {available === undefined ? "未確認" : status ?? (available ? "利用可" : "利用不可")}
              </span>
              {reason && <span className={compact ? "block text-muted" : "ml-2 text-muted"}>{reason}</span>}
            </dd>
          </div>
        ))}
      </dl>
    </section>
  );
}
