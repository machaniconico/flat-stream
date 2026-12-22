import { useEffect, useId, useRef, useState } from "react";
import { localSettings, validPort } from "../lib/localSettings";
import { qrPath } from "../lib/qr";
import type { CompanionStatus } from "../lib/types";
import { useStudio } from "../store/studio";
import { Disclosure, StatusPill } from "./ui";

const savedPort = localSettings("flat-stream.companionDeck.port");

export function CompanionDeck() {
  const api = useStudio(s => s.api);
  const status = useStudio(s => s.companionStatus);
  const unavailable = useStudio(s => s.companionUnavailable);
  const [port, setPort] = useState(() => {
    const value = savedPort.read();
    return String(typeof value === "number" && validPort(value) ? value : 4466);
  });
  const [lan, setLan] = useState(false);
  const [output, setOutput] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const [confirmRotate, setConfirmRotate] = useState(false);
  const [expanded, setExpanded] = useState(false);
  const [qr, setQr] = useState<ReturnType<typeof qrPath>>();
  const generation = useRef(0);
  const qrId = useId();
  const running = !!status?.running;
  const locked = running || busy;
  const invalid = !validPort(Number(port));
  const state = !status ? "確認中" : !running ? "停止中" : status.clientActive ? "スマホ接続中" : "待受中";

  function hide() {
    generation.current++;
    setExpanded(false);
    setQr(undefined);
  }

  useEffect(() => {
    if (status?.running) {
      setPort(String(status.port));
      setLan(status.allowLan);
      setOutput(status.allowOutputControl);
    } else {
      hide();
      setConfirmRotate(false);
    }
  }, [status?.running, status?.port, status?.allowLan, status?.allowOutputControl]);
  useEffect(() => () => { generation.current++; }, []);

  async function run(command: () => Promise<CompanionStatus>) {
    if (busy) return;
    hide();
    setConfirmRotate(false);
    setBusy(true);
    setError("");
    setNotice("");
    try {
      const next = await command();
      if (next.running) savedPort.write(next.port);
      if (useStudio.getState().api === api) {
        useStudio.setState({ companionStatus: next, companionUnavailable: false });
      }
    } catch {
      setError("スマホ操作の設定を変更できませんでした。接続状態とポートを確認してください。");
    } finally {
      setBusy(false);
    }
  }

  async function access(copy: boolean) {
    if (!copy && expanded) return hide();
    const request = generation.current;
    setError("");
    setNotice("");
    if (!copy) setExpanded(true);
    try {
      const { url } = await api.getCompanionDeckAccess!();
      if (request !== generation.current) return;
      if (copy) {
        await navigator.clipboard.writeText(url);
        if (request === generation.current) setNotice("接続 URL をコピーしました。");
      } else setQr(qrPath(url));
    } catch {
      if (request !== generation.current) return;
      if (!copy) hide();
      setError(copy ? "コピーできませんでした。クリップボードの権限を確認してください。" : "QR コードを表示できませんでした。");
    }
  }

  if (!api.getCompanionDeckStatus) {
    return <section aria-label="スマホ操作" className="my-4 text-muted">デスクトップ版でのみ利用できます。</section>;
  }

  const warning = error || (unavailable ? "スマホ操作の状態を確認できませんでした。" :
    status?.lastError ? "スマホからの操作に失敗しました。" :
    running && !status?.address ? "LAN アドレスを取得できませんでした。" : "");

  return (
    <section aria-label="スマホ操作" className="my-4 grid min-w-0 grid-cols-1 gap-3 [overflow-wrap:anywhere] [&_button]:min-h-11">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div role="status" aria-atomic="true">
          <StatusPill tone={!running ? "idle" : status?.clientActive ? "on" : "wait"}>{state}</StatusPill>
          {running && <span className="num">{status?.address}</span>}
        </div>
        {running
          ? <button className="btn min-h-11" disabled={busy} onClick={() => run(api.stopCompanionDeck!)}>停止</button>
          : <button className="btn btn-primary min-h-11" disabled={busy || invalid || !status}
              onClick={() => run(() => api.startCompanionDeck!(Number(port), lan, output))}>起動</button>}
      </div>
      <Disclosure title="接続設定" defaultOpen status={<span className="text-xs text-muted">{lan ? "LAN 公開" : "この PC のみ"}</span>}>
        <div className="grid gap-2">
          <label className="label" htmlFor="deck-port">ポート</label>
          <input id="deck-port" className="field num min-h-11" type="number" min={1024} max={65535}
            disabled={locked} value={port} onChange={e => setPort(e.target.value)} aria-invalid={invalid}
            aria-describedby={invalid ? "deck-port-error" : undefined} />
          {invalid && <p role="alert" id="deck-port-error" className="text-warn">1024〜65535 の整数を入力してください。</p>}
          <label className="flex min-h-11 cursor-pointer items-center gap-2">
            <input type="checkbox" role="switch" checked={lan} disabled={locked} onChange={e => setLan(e.target.checked)} />
            同じネットワークに公開
          </label>
          <label className="flex min-h-11 cursor-pointer items-center gap-2">
            <input type="checkbox" role="switch" checked={output} disabled={locked} onChange={e => setOutput(e.target.checked)} />
            録画・配信の操作を許可
          </label>
          {running && <p className="text-muted">変更するには停止してください。</p>}
        </div>
      </Disclosure>
      {lan && <div className="grid gap-1 text-warn">
        <p>通信は暗号化されません。同じネットワークにいる人に操作を乗っ取られる可能性があります。自宅など信頼できるネットワークでのみ使ってください。</p>
        <p className="text-muted">VPN 使用時は、表示されるアドレスが実際の LAN と異なることがあります。</p>
      </div>}
      {running && <>
        {!status?.allowLan && <p className="text-muted">この PC のブラウザーからのみ開けます。</p>}
        <div className="flex flex-wrap gap-2">
          {status?.allowLan && <button className="btn min-h-11" disabled={busy || !status.address}
            aria-expanded={expanded} aria-controls={qrId} onClick={() => access(false)}>{expanded ? "QR を隠す" : "QR を表示"}</button>}
          <button className="btn min-h-11" disabled={busy || !status?.address} onClick={() => access(true)}>接続 URL をコピー</button>
          <button className="btn min-h-11" disabled={busy || confirmRotate}
            onClick={() => setConfirmRotate(true)}>トークンを再生成</button>
        </div>
        {confirmRotate && <div className="grid gap-2 rounded-md border border-line p-2">
          <p className="text-warn">接続中のスマホは切断されます。トークンを再生成しますか？</p>
          <div className="flex flex-wrap gap-2">
            <button autoFocus className="btn min-h-11" onClick={() => setConfirmRotate(false)}>キャンセル</button>
            <button className="btn min-h-11" onClick={() => run(api.rotateCompanionDeckToken!)}>再生成する</button>
          </div>
        </div>}
        <div id={qrId} hidden={!expanded}>
          <p className="mb-2 text-warn">QR コードにはトークンが含まれます。配信画面に映さないでください。</p>
          {qr ? <svg role="img" aria-label="スマホ接続用 QR コード" className="mx-auto w-56 max-w-full"
            viewBox={`0 0 ${qr.size} ${qr.size}`} shapeRendering="crispEdges">
            <rect width="100%" height="100%" fill="white" />
            <path d={qr.path} fill="black" />
          </svg> : "読み込み中"}
        </div>
      </>}
      {status?.lastRecordingPath && <p>録画の保存先　{status.lastRecordingPath}</p>}
      {warning && <p role="alert" className="text-warn">{warning}</p>}
      <p aria-live="polite" className="text-mon empty:hidden">{notice}</p>
    </section>
  );
}
