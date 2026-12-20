import { useEffect, useId, useRef, useState } from "react";
import { Copy, UserRoundPlus } from "lucide-react";
import { cleanRoomId } from "../lib/scene";
import {
  buildGuestInviteUrl, defaultInvite, fetchSignal, GuestPeerSession, rememberGuestPage,
  SIGNAL_JOIN_TIMEOUT_MS, SIGNAL_POLL_MS,
} from "../lib/webrtcGuest";
import {
  applyAnswer, disconnectGuest, editAnswer, setGuestMix, startGuest, startSignalRoom,
  useGuestCall, useGuestMix, type Guest,
} from "../store/guests";
import { currentSlide, useStudio } from "../store/studio";
import { PrivateInput } from "./PrivateInput";
import { Disclosure, RecordingTracks, StatusPill } from "./ui";

function CopyField({ label, value, display }: { label: string; value: string; display?: string }) {
  const field = useRef<HTMLTextAreaElement>(null);
  const [pending, setPending] = useState(false);
  const [result, setResult] = useState("");
  const [failed, setFailed] = useState(false);
  const copy = async () => {
    setPending(true);
    setFailed(false);
    try {
      await navigator.clipboard.writeText(value);
      setResult(label + " をコピーしました。");
    } catch {
      setFailed(true);
      if (display) { setResult("コピーできませんでした。クリップボードの権限を確認してください。"); return; }
      field.current?.focus();
      field.current?.select();
      setResult("コピーできませんでした。選択した内容を手動でコピーしてください。");
    } finally { setPending(false); }
  };
  useEffect(() => setResult(""), [value]);
  return <div className="space-y-2">
    <label className="block">
      <span className="label">{label}</span>
      <textarea ref={field} className="field font-mono" rows={2} readOnly value={display ?? value} onFocus={(e) => e.target.select()} />
    </label>
    <button type="button" className="btn w-full" disabled={pending || !value} onClick={copy}>
      <Copy size={14} aria-hidden />{pending ? "コピー中…" : label + " をコピー"}
    </button>
    <p role={failed ? "alert" : "status"} className={failed ? "text-warn empty:hidden" : "text-muted empty:hidden"}>{result}</p>
  </div>;
}

function SignalControls({ room }: { room: string }) {
  const call = useGuestCall(room);
  const [relay, setRelay] = useState("");
  const [revealed, setRevealed] = useState(false);
  const signal = call?.signal;
  return <div className="space-y-2 border-b border-line pb-3">
    <label className="block">
      <span className="label">外部リレー URL(任意)</span>
      <PrivateInput type="url" className="field" value={relay} placeholder="https://"
        onChange={(e) => setRelay(e.target.value)} />
    </label>
    <button type="button" disabled={call?.busy} className="btn btn-primary w-full whitespace-normal!"
      onClick={() => { setRevealed(false); void startSignalRoom(room, relay.trim() || undefined); }}>
      シグナリング起動 / ルーム作成
    </button>
    {signal?.inviteUrl && <>
      <dl className="space-y-1">
        <dt className="label">ルーム ID</dt>
        <dd className="break-all font-mono">{room}</dd>
        <dt className="label">ルームトークン</dt>
        <dd className="break-all font-mono">{revealed ? signal.token : "••••••••" + signal.token.slice(-4)}</dd>
      </dl>
      <button type="button" className="btn w-full" aria-pressed={revealed} onClick={() => setRevealed(!revealed)}>
        {revealed ? "トークンを隠す" : "トークンを表示"}
      </button>
      <CopyField label="招待 URL(トークン付き)" value={signal.inviteUrl}
        display={signal.inviteUrl.replace(/&token=.*/, "&token=••••")} />
      <p className="text-muted">招待 URL はゲスト本人にだけ送ってください。</p>
      {signal.signalUrl.startsWith("http://") &&
        <p className="text-warn">この接続先は同じ端末専用です。別の端末には HTTPS の接続先が必要です。</p>}
    </>}
  </div>;
}

function GuestMix({ guest }: { guest: Guest }) {
  const id = guest.room_id;
  const name = guest.guest_name || id;
  const mix = useGuestMix(id);
  return <fieldset className="min-w-0 space-y-2">
    <legend className="label">ゲスト音声</legend>
    <div className="flex flex-wrap gap-2">
      {([["monitor", "Monitor"], ["stream", "Stream"], ["record", "Archive"]] as const).map(([key, label]) =>
        <button key={key} type="button" className="btn flex-1 px-1 aria-pressed:underline"
          aria-pressed={mix.buses[key]} aria-label={name + " " + label + " バス"}
          onClick={() => setGuestMix(id, { buses: { ...mix.buses, [key]: !mix.buses[key] } })}>{label}</button>)}
    </div>
    <label className="block">
      <span className="flex justify-between">音量<span className="num">{mix.gainDb.toFixed(1)} dB</span></span>
      <input className="w-full" type="range" min={-60} max={12} step={0.5} aria-label={name + " の音量 (dB)"}
        value={mix.gainDb} onChange={(e) => setGuestMix(id, { gainDb: e.target.valueAsNumber })} />
    </label>
    <RecordingTracks mask={mix.recordTracks} onChange={(recordTracks) => setGuestMix(id, { recordTracks })} />
  </fieldset>;
}

function HostPeer({ room }: { room: string }) {
  const call = useGuestCall(room);
  const automatic = useStudio((s) => !!s.api.createSignalRoom);
  const errorId = useId();
  return <div className="space-y-2 rounded-md border border-line p-2">
    <h4 className="font-semibold">WebRTC P2P 接続</h4>
    <p className="text-select" role="status">{call?.status ?? "接続待機中"}</p>
    {automatic && <SignalControls key={room} room={room} />}
    {!call?.applied && <>
      <p className="text-muted">招待 URL と Offer を相手に送り、返信された Answer を貼り付けます。</p>
      {(!call?.offer || call.signal) && <button type="button" className="btn w-full" disabled={call?.busy}
        onClick={() => void startGuest(room)}>Offer 作成</button>}
      {call?.offer && <>
        <CopyField label="Offer" value={call.offer} />
        <label className="block">
          <span className="label">Answer を貼り付け</span>
          <textarea className="field font-mono" rows={3} spellCheck={false} value={call.answer ?? ""}
            disabled={call.busy} aria-invalid={!!call.error} aria-describedby={call.error ? errorId : undefined}
            onChange={(e) => editAnswer(room, e.target.value)} />
        </label>
        <button type="button" className="btn w-full" disabled={call.busy || !call.answer?.trim()}
          onClick={() => void applyAnswer(room)}>Answer を適用</button>
      </>}
    </>}
    {call?.error && <p role="alert" id={errorId} className="break-words text-warn">{call.error}</p>}
    {call?.video && call.error && <button type="button" className="btn" onClick={() =>
      void call.video?.play().then(() => editAnswer(room, "")).catch(() => useStudio.getState().notify("error", "再生できません。再接続してください。"))}>再生</button>}
    {call && <button type="button" className="btn w-full" onClick={() => disconnectGuest(room)}>切断</button>}
  </div>;
}

export function GuestEditor({ guest, change }: { guest: Guest; change: (guest: Guest) => void }) {
  const { room_id: room, guest_name: name } = guest;
  const call = useGuestCall(room);
  const desktop = useStudio((s) => s.api.backend === "tauri");
  const hasMix = useStudio((s) => !!s.api.setGuestAudioMix);
  const [draft, setDraft] = useState<string>();
  const [page, setPage] = useState("");
  const [error, setError] = useState("");
  const errorId = useId();
  const invite = guest.invite_url || defaultInvite(room, name, desktop);
  const rename = (room_id: string, guest_name: string) => {
    change({ ...guest, room_id, guest_name, invite_url: defaultInvite(room_id, guest_name, desktop, guest.invite_url) });
  };
  return <div className="guest-controls space-y-3">
    <label className="block">
      <span className="label">ゲスト名</span>
      <input className="field" value={name} onChange={(e) => rename(room, e.target.value)} />
    </label>
    <label className="block">
      <span className="label">ルーム ID</span>
      <input className="field font-mono" spellCheck={false} value={draft ?? room} readOnly={!!call}
        onChange={(e) => setDraft(cleanRoomId(e.target.value))}
        onKeyDown={(e) => { if (e.key === "Escape") setDraft(undefined); if (e.key === "Enter") e.currentTarget.blur(); }}
        onBlur={() => { if (draft && draft !== room) rename(draft, name); setDraft(undefined); }} />
    </label>
    {invite ? <CopyField label="招待 URL" value={invite} /> :
      <button type="button" className="btn w-full" disabled>招待 URL をコピー</button>}
    {/^http[s]?:\/\/(localhost|127\.0\.0\.1|\[::1\])(:|\/)/.test(invite) &&
      <p className="text-warn">この URL は同じ端末専用です。別の端末には公開 HTTPS URL を設定してください。</p>}
    <details open={!invite || undefined}>
      <summary className="cursor-pointer text-muted">参加ページの設定</summary>
      <p className="text-muted">指定したページを次回の招待にも使用します。</p>
      <label className="block py-2">
        <span className="label">相手が開ける Flat Stream の公開 URL</span>
        <input type="url" className="field" value={page} placeholder="https://" aria-invalid={!!error}
          aria-describedby={error ? errorId : undefined} onChange={(e) => { setPage(e.target.value); setError(""); }} />
      </label>
      {error && <p id={errorId} role="alert" className="text-warn">{error}</p>}
      <button type="button" className="btn" disabled={!page.trim()} onClick={() => {
        try {
          const invite_url = buildGuestInviteUrl(room, name, page.trim());
          rememberGuestPage(invite_url);
          change({ ...guest, invite_url });
        } catch { setError("有効な HTTP(S) URL を指定してください。"); }
      }}>招待 URL を生成</button>
    </details>
    <div className="flex flex-wrap gap-3">
      <label className="flex items-center gap-2"><input type="checkbox" checked={guest.audio_enabled}
        onChange={(e) => change({ ...guest, audio_enabled: e.target.checked })} />音声有効</label>
      {hasMix ? <button type="button" className="btn" aria-label={(name || room) + " のミュート"}
        aria-pressed={guest.muted} onClick={() => change({ ...guest, muted: !guest.muted })}>
        {guest.muted ? "ミュート解除" : "ミュート"}
      </button> : <label className="flex items-center gap-2"><input type="checkbox" checked={guest.muted}
        onChange={(e) => change({ ...guest, muted: e.target.checked })} />ミュート</label>}
    </div>
    <HostPeer room={room} />
    {hasMix && <>
      <GuestMix guest={guest} />
      <p className="text-muted">デスクトップ音声を配信に含める場合は Monitor をオフにしてください(二重音声防止)。</p>
    </>}
  </div>;
}

function GuestRow({ id, guest }: { id: string; guest: Guest }) {
  const call = useGuestCall(guest.room_id);
  const hasMix = useStudio((s) => !!s.api.setGuestAudioMix);
  const name = guest.guest_name || guest.room_id;
  const { selectLayer, patchLayer, deleteLayer } = useStudio.getState();
  return <li className="space-y-2 border-t border-line pt-2">
    <button type="button" className="block w-full rounded-md text-left hover:bg-hover" onClick={() => selectLayer(id)}>
      <span className="block truncate font-medium">{name}</span>
      <span role="status"><StatusPill tone={call?.video ? "on" : call ? "wait" : "idle"}>
        {(call?.status ?? "待機中") + " ・ " + guest.room_id}
      </StatusPill></span>
    </button>
    <div className="flex gap-2">
      <button type="button" className="btn flex-1" aria-label={name + " のミュート"} aria-pressed={guest.muted}
        onClick={() => patchLayer(id, (l) => ({ ...l, kind: { ...guest, muted: !guest.muted } }))}>
        {guest.muted ? "ミュート解除" : "ミュート"}
      </button>
      <button type="button" className="btn" aria-label={name + " のレイヤーを削除して切断"} onClick={() => void deleteLayer(id)}>削除</button>
    </div>
    {hasMix && <GuestMix guest={guest} />}
  </li>;
}

export function GuestList() {
  const slide = useStudio(currentSlide);
  const guests = slide?.layers.filter((l) => l.kind.kind === "guest") ?? [];
  return <div className="section guest-controls">
    <Disclosure title="URL コラボ" defaultOpen status={<span className="text-muted">{guests.length} 人</span>}>
      <button type="button" className="btn w-full" disabled={!slide} onClick={() => void useStudio.getState().addLayer("guest")}>
        <UserRoundPlus size={15} aria-hidden />ゲストを招待
      </button>
      {!guests.length ? <p className="mt-2 text-muted">このスライドにゲストはいません。</p> :
        <ul className="mt-2 space-y-2">{guests.map((l) => l.kind.kind === "guest" && <GuestRow key={l.id} id={l.id} guest={l.kind} />)}</ul>}
    </Disclosure>
  </div>;
}

export function GuestJoin({ roomId, guestName, signal }: { roomId: string; guestName: string; signal?: { signalUrl: string; token: string } | null }) {
  const [invite] = useState(signal);
  const [manualOpen, setManualOpen] = useState(false);
  const expiry = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  const [offer, setOffer] = useState("");
  const [answer, setAnswer] = useState("");
  const [status, setStatus] = useState("参加待ち");
  const [error, setError] = useState("");
  const [active, setActive] = useState(false);
  const peer = useRef<GuestPeerSession | null>(null);
  const generation = useRef(0);
  const preview = useRef<HTMLVideoElement>(null);
  function release() {
    generation.current++;
    clearTimeout(expiry.current);
    peer.current?.disconnect();
    peer.current = null;
    if (preview.current) preview.current.srcObject = null;
  }
  useEffect(() => {
    if (invite) history.replaceState(history.state, "", location.pathname + location.search);
    window.addEventListener("pagehide", release);
    return () => { window.removeEventListener("pagehide", release); release(); };
  }, []);
  function stop() {
    release();
    setActive(false);
    setAnswer("");
    setStatus("切断しました");
  }
  async function join(automatic = false) {
    const attempt = ++generation.current;
    setActive(true);
    setError("");
    setStatus("カメラとマイクの許可待ち…");
    try {
      if (typeof RTCPeerConnection === "undefined" || !navigator.mediaDevices?.getUserMedia) {
        throw Error("WebRTC 対応ブラウザで HTTPS の参加ページを開いてください。");
      }
      const stream = await navigator.mediaDevices.getUserMedia({ video: true, audio: true });
      if (generation.current !== attempt) {
        stream.getTracks().forEach((track) => track.stop());
        return;
      }
      const session = new GuestPeerSession(stream, () => {
        if (generation.current !== attempt) return;
        const state = session.getState();
        if (state === "connected") setStatus("接続中");
        if (state === "disconnected") setStatus("再接続待ち");
        if (state === "failed" || state === "closed") {
          stop();
          setError("接続が終了しました。新しい Offer で再試行してください。");
        }
      });
      peer.current = session;
      if (preview.current) preview.current.srcObject = stream;
      let remote = offer;
      if (automatic && invite) {
        setStatus("Offer 待ち…");
        expiry.current = setTimeout(() => {
          if (generation.current !== attempt) return;
          stop();
          setError("シグナリングに接続できません。手動接続をお試しください。");
        }, SIGNAL_JOIN_TIMEOUT_MS);
        for (;;) {
          if (generation.current !== attempt) return;
          const next = await fetchSignal(invite.signalUrl, roomId, invite.token, "offer");
          if (generation.current !== attempt) return;
          if (next !== null) { clearTimeout(expiry.current); remote = next; break; }
          await new Promise((resolve) => setTimeout(resolve, SIGNAL_POLL_MS));
        }
      }
      setStatus("Answer 作成中…");
      const sdp = await session.acceptOfferAndCreateAnswer(remote);
      if (generation.current !== attempt) return;
      if (automatic && invite) {
        await fetchSignal(invite.signalUrl, roomId, invite.token, "answer", sdp);
        if (generation.current === attempt) setStatus(session.getState() === "connected" ? "接続中" : "接続を確認中…");
        return;
      }
      setAnswer(sdp);
      setStatus("Answer を配信者に返してください");
    } catch (reason) {
      if (generation.current !== attempt) return;
      const acquired = !!peer.current;
      stop();
      if (automatic) {
        const message = reason instanceof Error ? reason.message : "";
        setError(message === "signal:401" ? "招待リンクが無効です。" : message === "signal:404" ?
          "ルームの有効期限が切れました。" : "シグナリングに接続できません。手動接続をお試しください。");
        return;
      }
      setError(acquired ? "Offer の全文を確認して再試行してください。" :
        reason instanceof DOMException ? "カメラとマイクの接続とブラウザの権限を確認してください。" : "WebRTC 対応ブラウザで HTTPS の参加ページを開いてください。");
    }
  }
  const manual = <>
      <p>信頼できる配信者から届いた Offer を貼り付けます。接続するとカメラ映像とマイク音声が相手に送信されます。</p>
      <label className="block">
        <span className="label">Offer を貼り付け</span>
        <textarea className="field font-mono" rows={5} spellCheck={false} value={offer} disabled={active}
          onChange={(e) => { setOffer(e.target.value); setError(""); }} />
      </label>
      <button type="button" className="btn btn-primary w-full whitespace-normal! py-2!" disabled={active || !offer.trim()} onClick={() => void join()}>
        カメラとマイクを有効にして Answer 作成
      </button>
  </>;
  return <main className="guest-controls mx-auto h-full max-w-lg space-y-4 overflow-auto p-5">
    <h1 className="text-lg font-semibold">URL コラボに参加</h1>
    <p className="break-all">{guestName || "ゲスト"} ・ {roomId}</p>
    <p role="status" className="text-select">{status}</p>
    <video ref={preview} autoPlay playsInline muted hidden={!active} className="aspect-video w-full rounded-md bg-obsidian" />
    {!answer && (invite ? <>
      <button type="button" className="btn btn-primary w-full whitespace-normal! py-2!" disabled={active}
        onClick={() => void join(true)}>カメラとマイクを有効にして参加</button>
      <details className="space-y-3" onToggle={(e) => setManualOpen(e.currentTarget.open)}>
        <summary className="cursor-pointer text-muted">手動で接続</summary>
        <div className="space-y-3" hidden={!manualOpen}>{manual}</div>
      </details>
    </> : manual)}
    {error && <p role="alert" className="text-warn">{error}</p>}
    {answer && <CopyField label="Answer" value={answer} />}
    {active && <button type="button" className="btn w-full" onClick={stop}>切断</button>}
  </main>;
}
