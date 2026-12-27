import type { targetGuide } from "../lib/platformGuides";

export function PlatformGuide({ guide, id }: { guide: NonNullable<ReturnType<typeof targetGuide>>; id?: string }) {
  const { label, summary, severity, issues } = guide;
  return <div id={id} className="min-w-0 space-y-1 border-l-2 border-line-strong pl-3 text-xs leading-relaxed [overflow-wrap:anywhere]">
    <strong>{label}</strong>
    <p className="text-muted">{summary}</p>
    <p aria-live="polite" className={severity === "fail" ? "text-rec" : "text-warn"}>
      {issues.length > 0 && (severity === "fail" ? "要対応 · " : "要確認 · ") + issues.join("。")}
    </p>
  </div>;
}
