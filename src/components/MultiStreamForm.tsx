import { hasWhipScheme, normalizeWhipEndpoint, validateWhipBearer, bearerLabel, whipUnavailable } from "../lib/whipUrl";
import { targetGuide } from "../lib/platformGuides";
import { PlatformGuide } from "./PlatformGuide";
import { Eye, EyeOff, Plus, Trash2 } from "lucide-react";
import { useEffect, useId, useRef, useState, type FormEvent } from "react";
import { validStreamUrl } from "../lib/streamUrl";
import { MAX_STREAM_TARGETS, presetFor, STREAM_PLATFORMS, serverInputType } from "../lib/streamPlatforms";
import { oauthError, streamProvider } from "../lib/oauth";
import type { OAuthStreamChoice, StreamOrientation, StreamPlatform, StreamTarget, StreamTargetRequest, StreamTargetStatus } from "../lib/types";
import { PrivateInput } from "./PrivateInput";
import { makeId, useStudio } from "../store/studio";

function newTarget(): StreamTarget {
  return { id: makeId("stream"), platform: "custom", name: "", orientation: "landscape", enabled: true, url_base: "" };
}

function SecretField({ whip, id, disabled, invalid, platform, onBase }: {
  whip: boolean; id: string; disabled: boolean; invalid: boolean; platform: StreamPlatform; onBase: (url: string) => void;
}) {
  const provider = streamProvider(platform);
  const available = useStudio((s) => !!s.api.fetchOauthStreamKey);
  const account = useStudio((s) => s.oauthStatus?.accounts.find((a) => a.provider === provider));
  const [choices, setChoices] = useState<OAuthStreamChoice[]>([]);
  const [success, setSuccess] = useState(false);
  const [error, setError] = useState("");
  const [pending, setPending] = useState(false);
  const request = useRef<AbortController | null>(null);
  const reasonId = useId();
  const trigger = useRef<HTMLButtonElement>(null);
  const selector = useRef<HTMLSelectElement>(null);
  const restore = useRef<HTMLElement | null>(null);
  useEffect(() => {
    if (pending || !restore.current) return;
    if (document.activeElement === document.body) {
      (restore.current.isConnected ? restore.current : trigger.current)?.focus();
    }
    restore.current = null;
  }, [pending]);
  useEffect(() => () => {
    if (whip) useStudio.getState().setStreamSecret(id, "");
  }, [whip, id]);
  const reason = disabled ? "配信中や接続処理中は取得できません。" : pending ? "配信キーを取得中です。"
    : account?.phase !== "connected" ? oauthError("OAUTH_NOT_CONNECTED") : "";
  useEffect(() => () => request.current?.abort(), []);
  const fetchKey = async (streamId?: string) => {
    if (request.current || reason) return;
    const controller = new AbortController();
    request.current = controller;
    restore.current = streamId ? selector.current : trigger.current;
    setVisible(false);
    setPending(true);
    setSuccess(false);
    setError("");
    try {
      const result = await useStudio.getState().fetchStreamKeyFromAccount(id, platform, streamId, controller.signal);
      if (controller.signal.aborted) return;
      onBase(result.urlBase);
      setChoices(result.alternatives);
      setSuccess(true);
    } catch (cause) {
      setError(oauthError(cause));
    } finally {
      request.current = null;
      setPending(false);
    }
  };
  const key = useStudio((s) => Object.hasOwn(s.streamSecrets, id) ? s.streamSecrets[id] : "");
  const [visible, setVisible] = useState(false);
  useEffect(() => { if (disabled) setVisible(false); }, [disabled]);
  return <div>
    <label className="label" htmlFor={`key-${id}`}>{whip ? bearerLabel : "ストリームキー（プロジェクトには保存しません）"}</label>
    <div className="flex gap-2">
      <PrivateInput value={key ?? ""} id={`key-${id}`} className="field num min-w-0" autoComplete="off"
        type={visible && !pending ? "text" : "password"} disabled={disabled || pending} aria-invalid={invalid}
        aria-describedby={invalid ? "target-error" : undefined}
        onChange={(e) => { setSuccess(false); useStudio.getState().setStreamSecret(id, e.target.value); }} />
      <button type="button" aria-controls={`key-${id}`} className="btn btn-icon !min-h-11 !min-w-11 focus-visible:ring-2 focus-visible:ring-select"
        disabled={disabled || pending} onClick={() => setVisible(!visible)} aria-label={whip ? (visible ? "Bearer トークンを隠す" : "Bearer トークンを表示") : visible ? "キーを隠す" : "キーを表示"}>
        {visible ? <EyeOff aria-hidden size={14} /> : <Eye aria-hidden size={14} />}
      </button>
    </div>
    {available && provider && <div className="mt-2 grid min-w-0 gap-2 text-xs" aria-busy={pending}>
      <button ref={trigger} type="button" className="btn max-w-full justify-self-start whitespace-normal pointer-coarse:min-h-11"
        disabled={!!reason} aria-describedby={reason ? reasonId : undefined}
        onClick={() => void fetchKey()}>連携アカウントからキーを取得</button>
      {reason && <p className="text-muted" id={reasonId}>{reason}</p>}
      {choices.length > 0 && <label className="label min-w-0">別の配信キーを選ぶ
        <select ref={selector} className="field min-w-0 pointer-coarse:min-h-11" disabled={!!reason}
          aria-describedby={reason ? reasonId : undefined} value="" onChange={(e) => void fetchKey(e.target.value)}>
          <option disabled value="">配信キーを選択</option>
          {choices.map((c) => <option key={c.id} value={c.id}>{c.title || c.id}</option>)}
        </select>
      </label>}
      <p aria-live="polite" className="text-live empty:hidden">{success && "配信キーを取得しました"}</p>
      {error && <p role="alert" className="text-rec">{error}</p>}
    </div>}
  </div>;
}

function TargetStats({ status, stop }: { status: StreamTargetStatus; stop: () => void }) {
  const busy = useStudio((s) => s.pending.streaming);
  return <div className="space-y-1 text-xs">
    <div className="flex flex-wrap items-center gap-2">
      <strong aria-live="polite" className={status.live ? "text-live" : status.adjusting || status.reconnecting ? "text-warn" : "text-rec"}>
        {status.reconnecting ? "再接続中" : status.adjusting ? "ビットレート調整中" : status.live ? "LIVE" : status.last_error ? "エラー" : "停止"}
      </strong>
      <span className="num">{status.frames_written} フレーム · DROP {status.dropped_frames}</span>
      <button type="button" className="btn ml-auto" disabled={busy} onClick={stop}>このターゲットを停止</button>
    </div>
    {status.effective_video_bitrate_kbps != null && <p className="num">実効映像ビットレート {status.effective_video_bitrate_kbps.toLocaleString("ja-JP")} kbps</p>}
    <p className="num break-all text-muted">{status.endpoint}</p>
    {status.last_error && <p role={status.live || status.adjusting ? "status" : "alert"} className={status.live || status.adjusting ? "text-warn" : "text-rec"}>{status.last_error}</p>}
  </div>;
}

export function MultiStreamForm({ onClose }: { onClose: () => void }) {
  const saved = useStudio((s) => s.project.stream_targets);
  useEffect(() => { void useStudio.getState().refreshOauth(); }, []);
  const statuses = useStudio((s) => s.output?.streamTargets);
  const busy = useStudio((s) => s.pending.streaming);
  const output = useStudio((s) => s.project.output);
  const prefix = useId();
  const [rows, setRows] = useState<StreamTarget[]>(() => {
    const definitions = [...(saved ?? [])];
    // Definitions may be edited separately from a running session.
    for (const status of statuses ?? []) {
      if (!definitions.some((t) => t.id === status.id)) {
        const { id, name, platform, orientation, endpoint, video_bitrate_kbps } = status;
        definitions.push({ id, name, platform, orientation, url_base: endpoint, video_bitrate_kbps, enabled: true });
      }
    }
    return definitions.length ? definitions : [newTarget()];
  });
  const [error, setError] = useState<string | null>(null);
  const [invalid, setInvalid] = useState("");
  const active = Boolean(statuses?.length);
  const wasActive = useRef(active);
  useEffect(() => {
    if (wasActive.current && !active) setRows(saved ?? []);
    wasActive.current = active;
  }, [active, saved]);
  const locked = active || busy;
  const available = useStudio(s => s.capabilities?.whipAvailable);
  const unavailable = available === false && rows.some(t => t.enabled && hasWhipScheme(t.url_base));
  const full = rows.length >= MAX_STREAM_TARGETS;
  const { startMultiStream, stopStreamTarget, stopStreaming, setStreamSecret, saveStreamTargets } = useStudio.getState();
  const update = (id: string, patch: Partial<StreamTarget>) => {
    const previous = rows.find(t => t.id === id);
    if (patch.url_base !== undefined && previous && hasWhipScheme(previous.url_base) !== hasWhipScheme(patch.url_base)) setStreamSecret(id, "");
    setRows((old) => old.map((row) => row.id === id ? { ...row, ...patch } : row));
    setError(null);
    setInvalid("");
  };
  const remove = (id: string) => {
    const next = rows.filter((row) => row.id !== id);
    setStreamSecret(id, "");
    setRows(next);
    setError(null);
    if (saved?.some((row) => row.id === id)) void saveStreamTargets(saved.filter((t) => t.id !== id)).then(setError);
  };
  const fail = (field: string, message: string) => {
    setInvalid(field);
    setError(message);
    document.getElementById(field)?.focus();
  };
  const submit = async (event: FormEvent) => {
    event.preventDefault();
    if (locked || unavailable) return;
    if (!rows.some((row) => row.enabled)) return fail(rows[0] ? `enable-${rows[0].id}` : "add-target", "配信ターゲットを1件以上有効にしてください");
    const requests: StreamTargetRequest[] = [];
    const { streamSecrets } = useStudio.getState();
    for (const t of rows) {
      const preset = presetFor(t.platform);
      const base = t.url_base.trim();
      const key = Object.hasOwn(streamSecrets, t.id) ? streamSecrets[t.id]?.trim() : "";
      if (hasWhipScheme(base)) {
        const endpoint = normalizeWhipEndpoint(base);
        if (t.enabled && (!endpoint.ok || t.platform !== "custom")) return fail("url-" + t.id, "Invalid WHIP endpoint URL");
        const token = validateWhipBearer(t.enabled ? streamSecrets[t.id] ?? "" : "", endpoint.ok ? endpoint.url : base);
        if (!token.ok) return fail("key-" + t.id, token.message);
        requests.push({ ...t, url_base: endpoint.ok ? endpoint.url : "", stream_key: token.bearerToken });
        continue;
      }
      const srt = /^srt:\/\//i.test(base);
      if (t.enabled) {
        if (!preset.orientations.includes(t.orientation)) return fail(`orientation-${t.id}`, "対応する向きを選択してください");
        if (!validStreamUrl(base)) return fail(`url-${t.id}`, "有効なサーバー URL を入力してください");
        if (!srt && preset.keyRequired && !key) return fail(`key-${t.id}`, "ストリームキーを入力してください");
        if (srt && key) return fail(`key-${t.id}`, "SRT の認証情報はサーバー URL に入力してください");
      }
      requests.push(srt ? { ...t, url_base: undefined, url: base } : { ...t, url_base: base, stream_key: t.enabled ? key : undefined });
    }
    const failure = await startMultiStream(requests);
    setError(failure === "" ? "[REDACTED]" : failure);
    if (failure === null) {
      rows.filter(t => hasWhipScheme(t.url_base)).forEach(t => setStreamSecret(t.id, ""));
      const stored = useStudio.getState().project.stream_targets;
      if (stored) setRows(stored);
    }
  };

  return <form className="space-y-3" onSubmit={(event) => void submit(event)}>
    {unavailable && <p role="alert" className="text-rec">{whipUnavailable}</p>}
    {error && (!invalid || invalid === "add-target") && <p id="target-error" role="alert" className="text-rec">{error}</p>}
    <ul aria-label="配信ターゲット" className="divide-y divide-line">
      {rows.map((t, index) => {
        const preset = presetFor(t.platform);
        const guide = targetGuide(output, t, index);
        const guideId = guide ? prefix + "-guide-" + index : undefined;
        const status = statuses?.find((s) => s.id === t.id);
        const label = t.name || `ターゲット ${index + 1}`;
        const change = (patch: Partial<StreamTarget>) => update(t.id, patch);
        return <li key={t.id} role="group" aria-label={`ターゲット ${index + 1}`} className="space-y-2 py-3">
          <div className="flex items-center gap-3">
            <strong className="min-w-0 flex-1 truncate text-sm">{index + 1}. {label}</strong>
            <label className="flex items-center gap-1.5 text-xs">
              <input type="checkbox" id={`enable-${t.id}`} checked={t.enabled} disabled={locked}
                onChange={(e) => change({ enabled: e.target.checked })} />有効
            </label>
            <button className="btn btn-icon btn-quiet pointer-coarse:min-h-11 pointer-coarse:w-11" type="button"
              aria-label={`${label} を削除`} disabled={locked} onClick={() => remove(t.id)}><Trash2 size={15} /></button>
          </div>
          {status ? <TargetStats status={status} stop={() => void stopStreamTarget(t.id).then(setError)} />
            : active && <span className="text-xs text-muted">停止</span>}
          <div className="grid grid-cols-2 gap-2 max-[440px]:grid-cols-1">
            <div>
              <label className="label" htmlFor={`platform-${t.id}`}>プラットフォーム</label>
              <select className="field" id={`platform-${t.id}`} aria-describedby={guideId} disabled={locked} value={t.platform}
                onChange={(e) => {
                  const next = presetFor(e.target.value as StreamPlatform);
                  setStreamSecret(t.id, "");
                  change({ platform: next.id, name: t.name.trim() ? t.name : next.label,
                    orientation: next.orientations[0]!, url_base: next.urlBase });
                }}>
                {STREAM_PLATFORMS.map((p) => <option key={p.id} value={p.id}>{p.id === "custom" ? p.label + "/WHIP" : p.label}</option>)}
              </select>
            </div>
            <div>
              <label className="label" htmlFor={`name-${t.id}`}>名前</label>
              <input id={`name-${t.id}`} className="field" disabled={locked} value={t.name}
                onChange={(e) => change({ name: [...e.target.value].slice(0, 64).join("") })} />
            </div>
            <div>
              <label className="label" htmlFor={`orientation-${t.id}`}>向き</label>
              <select className="field" id={`orientation-${t.id}`} disabled={locked} value={t.orientation}
                onChange={(e) => change({ orientation: e.target.value as StreamOrientation })}>
                <option value="landscape" disabled={!preset.orientations.includes("landscape")}>横 16:9</option>
                <option value="portrait" disabled={!preset.orientations.includes("portrait")}>縦 9:16</option>
              </select>
            </div>
            <div>
              <label className="label" htmlFor={`rate-${t.id}`}>映像ビットレート (kbps)</label>
              <input className="field num" id={`rate-${t.id}`} type="number" min={100} max={200000}
                disabled={locked} aria-describedby={guideId} placeholder={String(output.video_bitrate_kbps)} value={t.video_bitrate_kbps ?? ""}
                onChange={(e) => change({ video_bitrate_kbps: e.target.value ? Number(e.target.value) : undefined })} />
            </div>
          </div>
          {guide && <PlatformGuide id={guideId} guide={guide} />}
          <div>
            <label className="label" htmlFor={`url-${t.id}`}>サーバー URL</label>
            <PrivateInput id={`url-${t.id}`} className="field num"
              type={serverInputType(t.url_base)} value={t.url_base} disabled={locked}
              aria-invalid={invalid === `url-${t.id}`} aria-describedby={invalid === `url-${t.id}` ? "target-error" : guideId}
              autoComplete="off" placeholder="rtmp://example.com/live" onChange={(e) => change({ url_base: e.target.value })} />
          </div>
          <SecretField whip={hasWhipScheme(t.url_base)} key={t.platform + hasWhipScheme(t.url_base)} platform={t.platform} onBase={(url_base) => change({ url_base })}
            id={t.id} disabled={locked} invalid={invalid === `key-${t.id}`} />
          {error && invalid.slice(invalid.indexOf("-") + 1) === t.id && <p id="target-error" className="text-rec" role="alert">{error}</p>}
        </li>;
      })}
    </ul>
    <div className="flex flex-wrap items-center gap-2">
      <button id="add-target" type="button" className="btn" disabled={locked || full}
        onClick={() => setRows([...rows, newTarget()])}><Plus size={14} />ターゲットを追加</button>
      {full && <p className="text-xs text-muted">同時配信は最大 4 件までです</p>}
    </div>
    <div className="flex flex-wrap justify-end gap-2">
      <button type="button" className="btn" onClick={onClose}>{active ? "閉じる" : "やめる"}</button>
      {active ? <button type="button" className="btn !text-rec" disabled={busy}
        onClick={() => void stopStreaming()}>すべての配信を停止</button>
        : <button type="submit" className="btn !border-live !bg-live !text-obsidian" disabled={busy || unavailable} aria-busy={busy}>
          {busy ? "接続中..." : "同時配信を開始する"}
        </button>}
    </div>
  </form>;
}
