import { useEffect, useId, useRef, useState } from "react";
import { Copy, UserRoundPlus } from "lucide-react";
import type { GuestInviteOptions, IceServerConfig } from "../lib/types";
import { ICE_INPUT_ERROR } from "../lib/iceServers";
import { QR_TOO_LONG, qrPath } from "../lib/qr";
import { cleanRoomId } from "../lib/scene";
import {
  buildGuestInviteUrl, defaultInvite, fetchSignal, fetchSignalOffer, guestMediaConstraints, GuestPeerSession, rememberGuestPage,
  SIGNAL_JOIN_TIMEOUT_MS, SIGNAL_POLL_MS,
} from "../lib/webrtcGuest";
import {
  applyAnswer, disconnectGuest, editAnswer, setGuestMix, startGuest, startSignalRoom,
  clearIceServers, setIceServers, useIceServers, setGuestOptions, useGuestOptions,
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

function InviteSettings({ room }: { room: string }) {
  const { quality = "standard", cameraOnly = false } = useGuestOptions(room);
  return <fieldset className="min-w-0 space-y-2">
    <legend className="label">画質</legend>
    <div className="seg w-full flex-wrap gap-2!">
      {([["standard", "標準 360p"], ["hd", "HD 720p"], ["fullhd", "フル HD 1080p"]] as const)
        .map(([id, label]) => <button key={id} type="button" className="min-w-11 flex-1 whitespace-normal! px-1!"
          aria-pressed={quality === id} onClick={() => setGuestOptions(room, { quality: id })}>{label}</button>)}
    </div>
    <label className="flex items-center gap-2">
      <input type="checkbox" checked={cameraOnly} onChange={(e) => setGuestOptions(room, { cameraOnly: e.target.checked })} />
      スマホカメラとして招待
    </label>
    <p className="text-muted">変更は次のルーム作成から反映されます。</p>
  </fieldset>;
}

const blankServer = { url: "", username: "", credential: "" };
function IceSettings() {
  const servers = useIceServers();
  const [rows, setRows] = useState(() => servers.length ? servers.map((s) =>
    ({ url: s.urls.join(", "), username: s.username ?? "", credential: s.credential ?? "" })) : [blankServer]);
  const [message, setMessage] = useState("");
  const [invalid, setInvalid] = useState(false);
  function apply() {
    try {
      setIceServers(rows.filter((r) => r.url || r.username || r.credential).map(({ url, username, credential }) => ({
        urls: url.split(",").map((s) => s.trim()), ...(username && { username }), ...(credential && { credential }),
      })));
      setInvalid(false);
      setMessage("次の接続から適用します。");
    } catch {
      setInvalid(true);
      setMessage(ICE_INPUT_ERROR);
    }
  }
  return <Disclosure title="STUN / TURN 設定" status={<span className="text-muted">{servers.length} 件</span>}>
    <div className="space-y-2">
      <p className="text-muted">全ルーム共通です。設定は保存されません。消去時は参照を外しますが、メモリのゼロ消去は保証しません。</p>
      <p>認証済みゲストは TURN の認証情報を読めます。切断しても取り消せないため、期限付きの認証情報を使ってください。</p>
      <p className="text-muted">HTTPS トンネルの運営者は SDP、トークン、ICE 設定を読める場合があります。</p>
      <p>同じ認証情報の URL はカンマで区切ります（各 4 件、合計 8 件まで）。</p>
      {rows.map((row, i) => <fieldset key={i} className="min-w-0 space-y-2 border-t border-line">
        <legend className="label">サーバー {i + 1}</legend>
        {([["url", "URL"], ["username", "ユーザー名"], ["credential", "パスワード"]] as const)
          .map(([key, label]) => <label key={key} className="block">
            <span className="label">{label}</span>
            <PrivateInput className="field" type={key === "credential" ? "password" : "text"}
              value={row[key]} onChange={(e) => {
                setRows(rows.map((r, index) => index === i ? { ...r, [key]: e.target.value } : r));
                setMessage("未適用の変更があります。");
                setInvalid(false);
              }} />
          </label>)}
      </fieldset>)}
      <button type="button" className="btn w-full" disabled={rows.length >= 4}
        onClick={() => setRows([...rows, blankServer])}>サーバーを追加</button>
      <button type="button" className="btn w-full" onClick={apply}>設定を適用</button>
      <button type="button" className="btn w-full" onClick={() => {
        clearIceServers();
        setRows([blankServer]);
        setInvalid(false);
        setMessage("設定を消去しました。");
      }}>設定を消去</button>
      {message && <p role={invalid ? "alert" : "status"} className={invalid ? "text-warn" : "text-muted"}>{message}</p>}
    </div>
  </Disclosure>;
}

function InviteQr({ inviteUrl, signalUrl, expiresAtMs }: { inviteUrl: string; signalUrl: string; expiresAtMs: number }) {
  const [qr, setQr] = useState<ReturnType<typeof qrPath>>();
  const [expired, setExpired] = useState(() => Date.now() >= expiresAtMs);
  const [error, setError] = useState("");
  useEffect(() => {
    const timer = setTimeout(() => { setExpired(true); setQr(undefined); }, expiresAtMs - Date.now());
    return () => clearTimeout(timer);
  }, [expiresAtMs]);
  if (expired) return <p role="status">有効期限が切れました。ルームを再作成してください。</p>;
  const secure = [inviteUrl, signalUrl].every((url) => /^https:\/\//i.test(url));
  return <>
    <button type="button" className="btn w-full" aria-expanded={!!qr} disabled={!secure} onClick={() => {
      try { setQr(qr ? undefined : qrPath(inviteUrl)); }
      catch { setError(QR_TOO_LONG); }
    }}>{qr ? "QR コードを隠す" : "QR コードを表示"}</button>
    {!secure && <p className="text-warn">スマホからの参加には、参加ページとシグナリング先の両方に HTTPS が必要です。</p>}
    <p className="text-muted">QR コードにはトークンが含まれます。配信画面に映さないでください。</p>
    {error && <p role="alert" className="text-warn">{error}</p>}
    {qr && <svg role="img" aria-label="参加用 QR コード" className="mx-auto w-full max-w-xs"
      viewBox={`0 0 ${qr.size} ${qr.size}`} shapeRendering="crispEdges">
      <rect width="100%" height="100%" fill="white" />
      <path d={qr.path} fill="black" />
    </svg>}
  </>;
}

function SignalControls({ room }: { room: string }) {
  const call = useGuestCall(room);
  const [relay, setRelay] = useState("");
  const [revealed, setRevealed] = useState(false);
  const signal = call?.signal;
  const servers = useIceServers();
  const [consent, setConsent] = useState(false);
  useEffect(() => setConsent(false), [servers, relay]);
  return <div className="space-y-2 border-b border-line pb-3">
    <p className="text-muted">スマホには HTTPS の参加ページと、HTTPS のトンネルまたは互換リレーが必要です。</p>
    <label className="block">
      <span className="label">外部リレー URL(任意)</span>
      <PrivateInput type="url" className="field" value={relay} placeholder="https://"
        onChange={(e) => setRelay(e.target.value)} />
    </label>
    {relay.trim() && servers.length > 0 && <label className="flex items-center gap-2">
      <input type="checkbox" checked={consent} onChange={(e) => setConsent(e.target.checked)} />
      このリレーに STUN / TURN の認証情報を預ける
    </label>}
    {signal?.hostOnly && <p role="status">STUN / TURN は配信者側だけに適用されます。</p>}
    <button type="button" disabled={call?.busy} className="btn btn-primary w-full whitespace-normal!"
      onClick={() => { setRevealed(false); void startSignalRoom(room, relay.trim() || undefined, consent); }}>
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
      {!call?.applied && call?.status !== "接続中" && <InviteQr key={signal.inviteUrl} {...signal} />}
      {signal.signalUrl.startsWith("http://") &&
        <p className="text-warn">この接続先は同じ端末専用です。別の端末には HTTPS の接続先が必要です。</p>}
    </>}
  </div>;
}

function GuestMix({ guest }: { guest: Guest }) {
  const id = guest.room_id;
  const name = guest.guest_name || id;
  const mix = useGuestMix(id);
  return <fieldset className="min-w-0 space-y-2 [&_.grid-cols-6]:grid-cols-3">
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
    <IceSettings />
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
  const options = useGuestOptions(room);
  const automatic = useStudio((s) => !!s.api.createSignalRoom);
  const pageUrl = defaultInvite(room, name, desktop, guest.invite_url)
    || (automatic && location.hostname !== "tauri.localhost" ? defaultInvite(room, name, false) : "");
  const invite = pageUrl && buildGuestInviteUrl(room, name, pageUrl, call?.options ?? options);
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
    <InviteSettings room={room} />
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

export function GuestJoin({ roomId, guestName, signal, quality = "standard", cameraOnly }: GuestInviteOptions & { roomId: string; guestName: string; signal?: { signalUrl: string; token: string } | null }) {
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
  const [microphone, setMicrophone] = useState(false);
  const [front, setFront] = useState(false);
  const [switching, setSwitching] = useState(false);
  const [connected, setConnected] = useState(false);
  useEffect(() => {
    if (!cameraOnly || !connected || !navigator.wakeLock) return;
    let cancelled = false;
    let pending = false;
    let lock: WakeLockSentinel | undefined;
    async function acquire() {
      if (document.hidden || pending || (lock && !lock.released)) return;
      pending = true;
      try {
        lock = await navigator.wakeLock.request("screen");
        if (cancelled) await lock.release();
      } catch { /* Screen wake lock is best effort. */ }
      finally { pending = false; }
    }
    void acquire();
    document.addEventListener("visibilitychange", acquire);
    return () => {
      cancelled = true;
      document.removeEventListener("visibilitychange", acquire);
      if (lock && !lock.released) void lock.release().catch(() => {});
    };
  }, [cameraOnly, connected]);

  async function switchCamera() {
    const session = peer.current;
    if (!session || switching) return;
    setSwitching(true);
    setError("");
    const stream = preview.current?.srcObject as MediaStream | null;
    stream?.getVideoTracks().forEach((track) => track.stop());
    for (const next of [!front, front]) {
      let replacement: MediaStream | undefined;
      try {
        replacement = await navigator.mediaDevices.getUserMedia(
          guestMediaConstraints({ quality, cameraOnly }, next ? "user" : "environment"));
        const track = replacement.getVideoTracks()[0];
        if (!track || peer.current !== session) throw Error();
        await session.replaceVideoTrack(track);
        if (peer.current !== session) throw Error();
        if (preview.current) preview.current.srcObject = replacement;
        const facing = track.getSettings?.().facingMode;
        setFront(facing ? facing === "user" : next);
        setSwitching(false);
        if (next === front) setError("切り替えられなかったため、元のカメラに戻しました。");
        return;
      } catch {
        replacement?.getTracks().forEach((track) => track.stop());
        if (peer.current !== session) return;
      }
    }
    stop();
    setError("カメラを切り替えられません。接続を確認して再試行してください。");
  }

  function release() {
    generation.current++;
    clearTimeout(expiry.current);
    peer.current?.disconnect();
    peer.current = null;
    if (preview.current) preview.current.srcObject = null;
  }
  useEffect(() => {
    if (invite) history.replaceState(history.state, "", location.pathname + location.search);
    window.addEventListener("pagehide", stop);
    return () => { window.removeEventListener("pagehide", stop); release(); };
  }, []);
  function stop() {
    release();
    setActive(false);
    setConnected(false);
    setSwitching(false);
    setFront(false);
    setAnswer("");
    setStatus("切断しました");
  }
  async function join(automatic = false) {
    const attempt = ++generation.current;
    setActive(true);
    setError("");
    setStatus(cameraOnly && !microphone ? "カメラの許可待ち…" : "カメラとマイクの許可待ち…");
    try {
      if (typeof RTCPeerConnection === "undefined" || !navigator.mediaDevices?.getUserMedia) {
        throw Error("WebRTC 対応ブラウザで HTTPS の参加ページを開いてください。");
      }
      const stream = await navigator.mediaDevices.getUserMedia(guestMediaConstraints({ quality, cameraOnly }, "environment", microphone));
      if (generation.current !== attempt) {
        stream.getTracks().forEach((track) => track.stop());
        return;
      }
      const session = new GuestPeerSession(stream, () => {
        if (generation.current !== attempt) return;
        const state = session.getState();
        setConnected(state === "connected");
        if (state === "connected") setStatus("接続中");
        if (state === "disconnected") setStatus("再接続待ち");
        if (state === "failed" || state === "closed") {
          stop();
          setError("接続が終了しました。新しい Offer で再試行してください。");
        }
      });
      peer.current = session;
      if (cameraOnly) setFront(stream.getVideoTracks()[0]?.getSettings?.().facingMode === "user");
      if (preview.current) preview.current.srcObject = stream;
      let remote = offer;
      let servers: IceServerConfig[] = [];
      if (automatic && invite) {
        setStatus("Offer 待ち…");
        expiry.current = setTimeout(() => {
          if (generation.current !== attempt) return;
          stop();
          setError("シグナリングに接続できません。手動接続をお試しください。");
        }, SIGNAL_JOIN_TIMEOUT_MS);
        for (;;) {
          if (generation.current !== attempt) return;
          const next = await fetchSignalOffer(invite.signalUrl, roomId, invite.token);
          if (generation.current !== attempt) return;
          if (next !== null) { clearTimeout(expiry.current); remote = next.sdp; servers = next.iceServers; break; }
          await new Promise((resolve) => setTimeout(resolve, SIGNAL_POLL_MS));
        }
      }
      setStatus("Answer 作成中…");
      const sdp = await session.acceptOfferAndCreateAnswer(remote, servers);
      if (generation.current !== attempt) return;
      void session.setVideoQuality(quality);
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
      if (cameraOnly && !acquired && reason instanceof DOMException && reason.name === "NotAllowedError") {
        setError("カメラの権限を確認してください。");
        return;
      }
      if (automatic) {
        const message = reason instanceof Error ? reason.message : "";
        if (message === "signal:ice") setError(ICE_INPUT_ERROR);
        else if (message === "signal:401") setError("招待リンクが無効です。");
        else if (message === "signal:404") setError("ルームの有効期限が切れました。");
        else if (cameraOnly && !acquired) setError("カメラと HTTPS の参加ページを確認してください。");
        else setError(cameraOnly ? "接続できません。配信者に新しいリンクを依頼してください。" :
          "シグナリングに接続できません。手動接続をお試しください。");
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
    <h1 className="text-lg font-semibold">{cameraOnly ? "スマホカメラ" : "URL コラボに参加"}</h1>
    <p className="break-all">{guestName || "ゲスト"} ・ {roomId}</p>
    <p role="status" className="text-select">{switching ? "カメラを切り替えています…" : status}</p>
    <video ref={preview} autoPlay playsInline muted hidden={!active} style={{ transform: front ? "scaleX(-1)" : undefined }}
      className={cameraOnly ? "max-h-[55dvh] w-full rounded-md bg-obsidian object-contain" : "aspect-video w-full rounded-md bg-obsidian"} />
    {cameraOnly && !active && <>
      <p>開始すると配信者にカメラ映像を送ります。</p>
      <label className="flex items-center gap-2">
        <input type="checkbox" checked={microphone} onChange={(e) => setMicrophone(e.target.checked)} />
        マイクも使う
      </label>
      {!invite && <label className="block">
        <span className="label">Offer を貼り付け</span>
        <textarea className="field font-mono" rows={3} spellCheck={false} value={offer}
          onChange={(e) => setOffer(e.target.value)} />
      </label>}
      <button type="button" className="btn btn-primary w-full whitespace-normal!" disabled={!invite && !offer.trim()}
        onClick={() => void join(!!invite)}>カメラを開始</button>
    </>}
    {cameraOnly && connected && <button type="button" className="btn w-full whitespace-normal!"
      disabled={switching} onClick={() => void switchCamera()}>
      {front ? "背面カメラに切り替え" : "前面カメラに切り替え"}
    </button>}
    {!cameraOnly && !answer && (invite ? <>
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
