import { useEffect, useRef, useState } from "react";
import { localSettings } from "../lib/localSettings";
import { loadHotkeys, saveHotkeys } from "../lib/hotkeys";
import { HotkeySettings } from "./HotkeySettings";
import { RECORD_FORMATS, type ObsWsStatus, type OutputConfig, type RecordFormat, type VideoEncoderKind } from "../lib/types";
import { isOnAir, useStudio } from "../store/studio";
import { Modal, NumberField, RecordingTracks, Segmented } from "./ui";

const sections = ["出力", "映像", "リプレイ", "一般", "ホットキー", "外部連携"] as const;
const resolutions = ["1920x1080", "1280x720", "2560x1440", "3840x2160"];

export function SettingsModal({ onClose }: { onClose: () => void }) {
  const [tab, setTab] = useState<(typeof sections)[number]>("出力");
  const [initialBindings] = useState(loadHotkeys);
  const [bindings, setBindings] = useState(initialBindings);
  const [config, setConfig] = useState(() => useStudio.getState().project.output);
  const [auto, setAuto] = useState(() => useStudio.getState().project.dual_canvas.auto_reframe);
  const [error, setError] = useState<string | null>(null);
  const busy = useStudio((s) => s.pending.project);
  const active = useStudio((s) => isOnAir(s.output));
  const available = useStudio((s) => s.capabilities?.availableEncoders);
  const size = `${config.width}x${config.height}`;
  const patch = (changes: Partial<OutputConfig>) => {
    setConfig((current) => ({ ...current, ...changes }));
    setError(null);
  };
  const changeFormat = (record_format: RecordFormat) => {
    const stem = config.record_path.replace(/\.[^./\\]+$/, "");
    patch({ record_format, record_path: stem ? `${stem}.${record_format}` : "" });
  };
  const save = async () => {
    if (!config.record_path.toLowerCase().endsWith("." + config.record_format)) {
      setTab("出力");
      setError(`録画先のファイル名は .${config.record_format} で終わるようにしてください。`);
      return;
    }
    const { dual_canvas, output } = useStudio.getState().project;
    const { width, height, fps } = config;
    const resized = width !== output.width || height !== output.height;
    const failure = config === output && auto === dual_canvas.auto_reframe ? null : await useStudio.getState().saveSettings(config, {
      ...dual_canvas,
      auto_reframe: auto,
      landscape: { ...dual_canvas.landscape, ...(resized && { width, height }), fps },
      portrait: { ...dual_canvas.portrait, ...(resized && { width: height, height: width }), fps },
    });
    if (failure) setError(failure);
    else {
      if (bindings !== initialBindings && !saveHotkeys(bindings)) {
        useStudio.getState().notify("error", "ホットキーはこのセッションでのみ有効です。");
      }
      onClose();
    }
  };

  return (
    <Modal title="設定" onClose={() => !busy && onClose()}>
      <div className="[&_.seg]:flex-wrap"><Segmented label="設定カテゴリ" value={tab} onChange={setTab} focusFirst
        options={sections.map((value) => ({ value, label: value }))} /></div>
      {tab === "外部連携" ? <ObsWebsocketSettings /> : <>
      <fieldset disabled={active || busy} className="my-4 grid min-h-48 grid-cols-2 content-start gap-3">
        {tab === "ホットキー" && <HotkeySettings bindings={bindings} onChange={setBindings} />}
        {tab === "出力" && <>
          <label className="label">録画形式
            <select className="field" value={config.record_format}
              onChange={(e) => changeFormat(e.target.value as RecordFormat)}>
              {RECORD_FORMATS.map((f) => <option key={f} value={f}>{f.toUpperCase()}</option>)}
            </select>
          </label>
          <label className="label">録画先
            <input className="field" value={config.record_path}
              onChange={(e) => patch({ record_path: e.target.value })} />
          </label>
          <label className="label">映像エンコーダー
            <select className="field" value={config.encoder} disabled={!available}
              onChange={(e) => patch({ encoder: e.target.value as VideoEncoderKind })}>
              <option value="auto">{available ? "自動 (Auto)" : "検出中…"}</option>
              {config.encoder !== "auto" && !available?.includes(config.encoder) &&
                <option disabled value={config.encoder}>{config.encoder}（未検出）</option>}
              {available?.map((kind) => <option key={kind} value={kind}>{kind.toUpperCase()}</option>)}
            </select>
          </label>
          <label className="label">エンコーダープリセット
            <select className="field" value={config.encoder_preset}
              onChange={(e) => patch({ encoder_preset: e.target.value })}>
              {Array.from(new Set(["ultrafast", "veryfast", "fast", "medium", "slow", config.encoder_preset]))
                .map((preset) => <option key={preset}>{preset}</option>)}
            </select>
          </label>
          {config.record_format === "webm" && <p className="col-span-2 text-muted">WebM 録画は VP9 / Opus を使用します。上の設定は配信に適用されます。</p>}
          <RecordingTracks output mask={config.record_audio_tracks}
            onChange={(record_audio_tracks) => patch({ record_audio_tracks })} />
          <NumberField label="映像ビットレート (kbps)" value={config.video_bitrate_kbps} min={100} max={200000}
            onCommit={(v) => patch({ video_bitrate_kbps: Math.round(v) })} />
          <NumberField label="音声ビットレート (kbps)" value={config.audio_bitrate_kbps} min={16} max={2048}
            onCommit={(v) => patch({ audio_bitrate_kbps: Math.round(v) })} />
          <NumberField label="キーフレーム間隔 (秒)" value={config.keyframe_interval_secs} min={1} max={10}
            onCommit={(v) => patch({ keyframe_interval_secs: Math.round(v) })} />
          <p className="self-end text-xs text-muted">標準の録画先では日時をファイル名に使います。指定したファイルは上書きされます。</p>
        </>}
        {tab === "映像" && <>
          <label className="label">キャンバス解像度
            <select className="field num" value={size} onChange={(e) => {
              const [width, height] = e.target.value.split("x").map(Number);
              patch({ width, height });
            }}>
              {Array.from(new Set([...resolutions, size])).map((v) =>
                <option key={v} value={v}>{v.replace("x", " × ")}</option>)}
            </select>
          </label>
          <label className="label">フレームレート (FPS)
            <select className="field num" value={config.fps} onChange={(e) => patch({ fps: Number(e.target.value) })}>
              {Array.from(new Set([24, 30, 60, config.fps])).map((v) => <option key={v}>{v}</option>)}
            </select>
          </label>
        </>}
        {tab === "リプレイ" && <>
          <NumberField label="リプレイ保存時間 (秒)" value={config.replay_buffer_seconds} min={5} max={300}
            onCommit={(v) => patch({ replay_buffer_seconds: Math.round(v) })} />
          <p className="col-span-2 text-muted">5〜300 秒。長く設定すると、メモリ使用量を抑えるため映像の解像度が下がります。</p>
        </>}
        {tab === "一般" && <label className="col-span-2 flex items-center gap-2 rounded-md bg-raised p-3">
          <input type="checkbox" checked={auto} onChange={(e) => setAuto(e.target.checked)} />
          デュアルキャンバスの自動リフレーム
        </label>}
      </fieldset>
      {active && <p className="mb-3 text-warn">変更するには録画・配信・仮想カメラ・リプレイを停止してください。</p>}
      </>}
      {error && <p role="alert" className="mb-3 text-rec">{error}</p>}
      <div className="flex justify-end gap-2 border-t border-line pt-3">
        <button className="btn" disabled={busy} onClick={onClose}>キャンセル</button>
        <button className="btn btn-primary" disabled={active || busy} onClick={() => void save()}>
          {busy ? "保存中…" : "設定を保存"}
        </button>
      </div>
    </Modal>
  );
}

const savedPort = localSettings("flat-stream.obsWebsocket.port");
const validPort = (port: number) => Number.isInteger(port) && port >= 1024 && port <= 65535;

function ObsWebsocketSettings() {
  const api = useStudio((s) => s.api);
  const { startObsWebsocket: start, stopObsWebsocket: stop, getObsWebsocketStatus: getStatus } = api;
  const available = Boolean(start && stop && getStatus);
  const [port, setPort] = useState(() => {
    const value = savedPort.read();
    return String(typeof value === "number" && validPort(value) ? value : 4455);
  });
  const [password, setPassword] = useState("");
  const [visible, setVisible] = useState(false);
  const [status, setStatus] = useState<ObsWsStatus>();
  const [pending, setPending] = useState(false);
  const [pollFailed, setPollFailed] = useState(false);
  const [error, setError] = useState("");
  const generation = useRef(0);

  useEffect(() => {
    if (!available || !getStatus || pending) return;
    const refresh = async () => {
      const request = ++generation.current;
      try {
        const current = await getStatus();
        if (request !== generation.current) return;
        setStatus(current);
        setPollFailed(false);
      } catch {
        if (request === generation.current) setPollFailed(true);
      }
    };
    void refresh();
    const timer = window.setInterval(refresh, 2000);
    return () => {
      generation.current++;
      window.clearInterval(timer);
    };
  }, [available, getStatus, pending]);

  const running = Boolean(status?.running);
  const invalidPort = !validPort(Number(port));
  const tooLong = new TextEncoder().encode(password).length > 256;
  const toggle = async () => {
    if (!start || !stop || pending || !status) return;
    generation.current++;
    setPending(true);
    setError("");
    setVisible(false);
    try {
      const next = running ? await stop() : await start(Number(port), password || null);
      setStatus(next);
      setPassword("");
      setPollFailed(false);
    } catch (cause) {
      const message = String(cause);
      setError(password && message.includes(password) ? "操作に失敗しました。設定を確認してください。" : message);
    } finally {
      setPending(false);
    }
  };

  const state = !available ? "デスクトップ版でのみ利用できます"
    : pending ? (running ? "停止処理中…" : "起動中…")
    : pollFailed ? "状態を取得できません。2 秒ごとに再確認します。"
    : !status ? "状態を確認中…"
    : running ? `稼働中 · ${status.address} · 接続 ${status.connections}` : "停止中";

  return (
    <section aria-label="OBS WebSocket" className="my-4 grid gap-3">
      <div className="rounded-md bg-raised px-3 pb-3">
        <label className="flex min-h-11 items-center gap-2 font-semibold">
          <input type="checkbox" role="switch" checked={running} aria-describedby="obs-status obs-note"
            disabled={!available || !status || pending || pollFailed || (!running && (invalidPort || tooLong))}
            onChange={() => void toggle()} />
          OBS WebSocket を有効にする
        </label>
        <p id="obs-status" role="status" aria-atomic="true">{state}</p>
        {(error || status?.lastError) && <p role="alert" className="mt-2 wrap-anywhere text-rec">
          {error || status?.lastError}
        </p>}
      </div>
      <fieldset disabled={!available || running || pending || !status}
        className="grid min-w-0 gap-3 sm:grid-cols-[8rem_1fr] disabled:opacity-60">
        <div>
          <label className="label text-xs" htmlFor="obs-port">ポート</label>
          <input id="obs-port" type="number" min={1024} max={65535} className="field num min-h-11"
            value={running ? status?.port ?? port : port} aria-invalid={invalidPort}
            aria-describedby={invalidPort ? "obs-port-error" : undefined}
            onChange={(e) => {
              const value = e.target.value;
              setPort(value);
              setError("");
              if (validPort(Number(value))) savedPort.write(Number(value));
            }} />
          {invalidPort && <p id="obs-port-error" className="mt-1 text-rec">1024〜65535 の整数を入力してください。</p>}
        </div>
        <div className="min-w-0">
          <label className="label text-xs" htmlFor="obs-password">パスワード</label>
          <div className="flex gap-2">
            <input id="obs-password" type={visible ? "text" : "password"} maxLength={256}
              autoComplete="off" spellCheck={false} className="field min-h-11" value={password}
              placeholder={running && status?.authRequired ? "設定済み" : "任意"}
              aria-invalid={tooLong} aria-describedby={tooLong ? "obs-length" : "obs-note"}
              onChange={(e) => { setPassword(e.target.value); setError(""); }} />
            <button type="button" className="btn min-h-11 min-w-14" aria-controls="obs-password"
              onClick={() => setVisible(!visible)}>{visible ? "隠す" : "表示"}</button>
          </div>
          {tooLong && <p id="obs-length" className="mt-1 text-rec">UTF-8 で 256 バイト以内にしてください。</p>}
        </div>
      </fieldset>
      <div id="obs-note" className="grid gap-1 text-xs text-muted">
        {available && status && (running ? !status.authRequired : !password) &&
          <p className="text-warn">認証なしでは、この端末の他のアプリからも録画や配信を操作できます。</p>}
        {available && <p>切り替えはすぐに反映されます。保存されるのはポートだけです。</p>}
      </div>
    </section>
  );
}
