import { useEffect, useRef, useState } from "react";
import type { BrowserSourceStatus } from "../lib/studioApi";
import type { LayerKind } from "../lib/types";
import { currentSlide, getProjectEpoch, useStudio } from "../store/studio";

type Browser = Extract<LayerKind, { kind: "browser" }>;
const labels: Record<BrowserSourceStatus["state"], string> = {
  starting: "起動中", ready: "表示中", restarting: "再起動中", failed: "起動に失敗しました",
  blocked: "読み込みをブロックしました", unconfigured: "未設定", unavailable: "利用できません", stopped: "停止中",
};
const reasons: Record<NonNullable<BrowserSourceStatus["reason"]>, string> = {
  empty_url: "URL を入力してください", local_html_required: "HTML ファイルを選択してください",
  url_denied: "この URL は許可されていません", localhost_approval_required: "localhost の許可が必要です",
  host_unavailable: "ブラウザホストが見つかりません", native_unavailable: "この環境ではページを表示できません",
  browser_only: "ページの表示はデスクトップ版専用です", inactive: "シーンの選択待ち", hidden: "非表示",
  crashed: "ホストが終了しました", timeout: "応答がありません", protocol_error: "通信エラー",
  ring_error: "映像の受信エラー", host_failed: "ホストの起動エラー", retry_exhausted: "再試行の上限に達しました",
};

export function BrowserControls({ layerId, source }: { layerId: string; source: Browser }) {
  const slideId = useStudio(s => currentSlide(s)?.id ?? "");
  const epoch = useStudio(getProjectEpoch);
  const local = !!source.local_html;
  const target = JSON.stringify([epoch, slideId, layerId, local ? null : source.url, source.width, source.height, source.fps]);
  return <Session key={target} slide={slideId} layer={layerId} local={local} />;
}

function Session({ slide, layer, local }: { slide: string; layer: string; local: boolean }) {
  const api = useStudio(s => s.api);
  const [status, setStatus] = useState<BrowserSourceStatus>();
  const [error, setError] = useState("");
  const [pending, setPending] = useState(false);
  const [localhostTicket, setLocalhostTicket] = useState<number | null>(null);
  const input = useRef<HTMLInputElement>(null);
  const selection = useRef<Promise<{ ticket: number } | null> | null>(null);
  const active = useRef(false);
  const busy = useRef(false);
  const poll = useRef(() => {});

  useEffect(() => {
    let disposed = false, reading = false, again = false;
    let timer: ReturnType<typeof setTimeout>;
    active.current = true;
    const read = async () => {
      clearTimeout(timer);
      if (reading) { again = true; return; }
      reading = true;
      try {
        const next = await api.getBrowserSourceStatus(slide, layer);
        if (!Object.hasOwn(labels, next.state) || (next.reason !== null && !Object.hasOwn(reasons, next.reason))) throw Error();
        if (!disposed && !again) setStatus(next);
      } catch {
        if (!disposed) setStatus(undefined);
      } finally {
        reading = false;
        if (!disposed) {
          if (again) { again = false; void read(); }
          else timer = setTimeout(read, 500);
        }
      }
    };
    poll.current = read;
    void read();
    const file = input.current;
    const cancel = () => { selection.current = null; };
    file?.addEventListener("cancel", cancel);
    return () => {
      disposed = true;
      active.current = false;
      cancel();
      file?.removeEventListener("cancel", cancel);
      clearTimeout(timer);
    };
  }, [api, slide, layer]);

  const run = async (operation: () => Promise<unknown>) => {
    if (busy.current || !active.current) return;
    busy.current = true;
    setPending(true);
    setError("");
    try { await operation(); }
    catch { if (active.current) setError("操作に失敗しました。もう一度お試しください。"); }
    finally {
      busy.current = false;
      if (active.current) { setPending(false); poll.current(); }
    }
  };
  const requestApproval = () => run(async () => {
    const { ticket } = await api.beginBrowserSourceRegistration(slide, layer, "localhost");
    if (active.current) setLocalhostTicket(ticket);
  });
  const approve = () => {
    if (localhostTicket === null) return;
    setLocalhostTicket(null);
    void run(() => api.approveBrowserLocalhost(slide, layer, localhostTicket));
  };
  const choose = () => {
    setError("");
    // Keep the picker inside the trusted user gesture.
    selection.current = api.beginBrowserSourceRegistration(slide, layer, "local_html").catch(() => null);
    input.current?.click();
  };
  const register = async (file?: File) => {
    const issued = selection.current;
    selection.current = null;
    if (!issued || !file) return;
    await run(async () => {
      let html: string;
      try {
        if (!/\.html?$/i.test(file.name) || !file.size || file.size > 1048576) throw Error();
        html = new TextDecoder("utf-8", { fatal: true, ignoreBOM: true }).decode(await file.arrayBuffer());
        if (html.includes("\0")) throw Error();
      } catch {
        setError("1 MB 以下の空でない UTF-8 の HTML ファイルを選択してください。");
        return;
      }
      const registration = await issued;
      if (!registration) throw Error();
      if (active.current) await api.registerBrowserLocalHtml(slide, layer, registration.ticket, html);
    });
  };
  const disabled = pending || api.backend !== "tauri";
  const refresh = status && ["starting", "ready", "restarting", "failed"].includes(status.state);
  return (
    <div className="space-y-2">
      <p role="status" aria-atomic="true" className="text-xs leading-relaxed">
        {error || (pending ? "処理中…" : status
          ? [labels[status.state], status.reason && reasons[status.reason]].filter(Boolean).join("　")
          : "状態を確認できません")}
      </p>
      <div className="flex flex-wrap gap-2">
        <button type="button" className="btn" disabled={disabled || !refresh}
          onClick={() => void run(() => api.refreshBrowserSource(slide, layer))}>再読み込み</button>
        {!local && localhostTicket === null && status?.reason === "localhost_approval_required" &&
          <button type="button" className="btn" disabled={disabled} onClick={requestApproval}>localhost を許可</button>}
        {localhostTicket !== null &&
          <div role="dialog" aria-modal="false" aria-label="localhost への接続確認" className="space-y-2 text-xs">
            <p>このページから localhost への接続を許可しますか？</p>
            <div className="flex gap-2">
              <button type="button" className="btn" disabled={disabled} onClick={approve}>許可</button>
              <button type="button" className="btn" onClick={() => setLocalhostTicket(null)}>キャンセル</button>
            </div>
          </div>}
        {local && <button type="button" className="btn" disabled={disabled} onClick={choose}>HTML ファイルを選択</button>}
        <input hidden type="file" accept=".html,.htm" ref={input} disabled={!local || disabled}
          onChange={e => {
            const file = e.currentTarget.files?.[0];
            e.currentTarget.value = "";
            void register(file);
          }} />
      </div>
    </div>
  );
}
