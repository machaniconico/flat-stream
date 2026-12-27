import { CircleAlert, CircleCheck, CircleX } from "lucide-react";
import { useEffect, useId, useState } from "react";
import type { PreflightReport, PreflightSeverity } from "../lib/types";
import { flushWrites, useStudio } from "../store/studio";
import { EngineSummary } from "./EngineSummary";
import { Modal } from "./ui";

const status = {
  pass: { label: "合格", color: "text-rcd", Icon: CircleCheck },
  warn: { label: "要確認", color: "text-warn", Icon: CircleAlert },
  fail: { label: "要対応", color: "text-rec", Icon: CircleX },
} satisfies Record<PreflightSeverity, { label: string; color: string; Icon: typeof CircleCheck }>;

function ResultStatus({ severity }: { severity: PreflightSeverity }) {
  const { label, color, Icon } = status[severity];
  return <span className={`inline-flex shrink-0 items-center gap-1.5 font-semibold ${color}`}>
    <Icon size={15} aria-hidden="true" /> {label}
  </span>;
}

type Request = { streamUrl: string };

export function PreflightModal({ onClose }: { onClose: () => void }) {
  const api = useStudio((s) => s.api);
  const [streamUrl, setStreamUrl] = useState(() => useStudio.getState().project.output.rtmp_url ?? "");
  const [request, setRequest] = useState<Request>(() => ({ streamUrl }));
  const [result, setResult] = useState<{ request: Request; report: PreflightReport | null }>();
  const inputId = useId();
  const pending = result?.request !== request;
  const report = pending ? null : result.report;
  const urlError = streamUrl === request.streamUrl &&
    report?.checks.some((check) => check.id === "stream_url" && check.severity === "fail");

  useEffect(() => {
    let current = true;
    void (async () => {
      try {
        await flushWrites();
        if (!current) return;
        const report = await api.runPreflightCheck(request.streamUrl.trim() || undefined);
        if (current) setResult({ request, report });
      } catch {
        if (current) setResult({ request, report: null });
      }
    })();
    return () => { current = false; };
  }, [api, request]);

  return (
    <Modal title="配信前診断" onClose={onClose}>
      <form className="space-y-1.5" onSubmit={(event) => {
        event.preventDefault();
        if (!pending) setRequest({ streamUrl });
      }}>
        <label htmlFor={inputId} className="block font-medium">配信先 URL <span className="font-normal text-muted">（任意）</span></label>
        <div className="flex items-stretch gap-2">
          <input
            id={inputId}
            type="password"
            className="field flex-1 pointer-coarse:min-h-11"
            autoComplete="off"
            spellCheck={false}
            placeholder="rtmps://"
            value={streamUrl}
            aria-invalid={urlError || undefined}
            aria-describedby={urlError ? `${inputId}-error` : undefined}
            onChange={(event) => setStreamUrl(event.target.value)}
          />
          <button type="submit" className="btn btn-primary aria-disabled:opacity-50 pointer-coarse:min-h-11" aria-disabled={pending}>
            再診断
          </button>
        </div>
      </form>

      <div role="status" className="mt-4 flex min-h-10 flex-wrap items-center justify-between gap-x-4 gap-y-1 rounded-md border border-line bg-panel px-3 py-2">
        {pending ? <span className="text-muted">診断中…</span> : report ? (
          <>
            <span className="inline-flex items-center gap-2"><span className="text-muted">総合判定</span><ResultStatus severity={report.overall} /></span>
            <span className="flex flex-wrap gap-x-3 text-xs">
              <span className="text-rcd">合格 {report.passCount}</span>
              <span className="text-warn">要確認 {report.warnCount}</span>
              <span className="text-rec">要対応 {report.failCount}</span>
            </span>
          </>
        ) : <span className="text-rec">診断を実行できませんでした。再診断してください。</span>}
      </div>

      <EngineSummary compact />
      {report && (
        <ul aria-label="診断項目" className="mt-2 divide-y divide-line">
          {report.checks.map((check) => (
            <li key={check.id} className="min-w-0 px-1 py-2.5 [overflow-wrap:anywhere]">
              <div className="flex flex-wrap items-center justify-between gap-x-3 gap-y-1">
                <h3 className="font-semibold">{check.label}</h3>
                <ResultStatus severity={check.severity} />
              </div>
              <p id={check.id === "stream_url" && urlError ? `${inputId}-error` : undefined} className="mt-0.5 text-muted">
                {check.detail}
              </p>
              {check.hint && <p className="mt-0.5 text-xs leading-relaxed text-muted">{check.hint}</p>}
            </li>
          ))}
        </ul>
      )}
    </Modal>
  );
}
