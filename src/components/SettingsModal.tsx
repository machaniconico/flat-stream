import { AccountLinks } from "./AccountLinks";
import { useEffect, useRef, useState } from "react";
import { CompanionDeck } from "./CompanionDeck";
import { EngineSummary } from "./EngineSummary";
import { encoderPresets } from "../lib/encoderPresets";
import { localSettings, validPort, textureName, textureSettings, validTextureName } from "../lib/localSettings";
import { loadHotkeys, saveHotkeys } from "../lib/hotkeys";
import { HotkeySettings } from "./HotkeySettings";
import { audioLabels, codecError, videoLabels } from "../lib/codecs";
import { type RendererPreference, type OptimizeGoal, type OutputOptimization, VIDEO_CODECS, AUDIO_CODECS, type VideoCodec, type AudioCodec, RECORD_FORMATS, type ObsWsStatus, type OutputConfig, type RecordFormat, type VideoEncoderKind } from "../lib/types";
import { isOnAir, useStudio } from "../store/studio";
import { Modal, NumberField, RecordingTracks, Segmented } from "./ui";

const encoders: VideoEncoderKind[] = ["nvenc", "video_toolbox", "qsv", "amf", "vaapi", "x264"];
const sections = ["出力", "映像", "診断・最適化", "リプレイ", "一般", "ホットキー", "外部連携", "スマホ操作"] as const;
const resolutions: Record<string, string> = {
  "1280x720": "720p HD (1280×720)",
  "1920x1080": "1080p フルHD (1920×1080)",
  "2560x1440": "2K WQHD (2560×1440)",
  "3840x2160": "4K UHD (3840×2160)",
};

function setOutputConfig(config: OutputConfig, auto?: boolean) {
  const { project: { dual_canvas, output }, saveSettings } = useStudio.getState();
  const { width, height, fps } = config;
  const resized = width !== output.width || height !== output.height;
  return saveSettings(config, {
    ...dual_canvas,
    auto_reframe: auto ?? dual_canvas.auto_reframe,
    landscape: { ...dual_canvas.landscape, ...(resized && { width, height }), fps },
    portrait: { ...dual_canvas.portrait, ...(resized && { width: height, height: width }), fps },
  });
}

async function applyRecommendation(recommended: OutputConfig, patch?: (changes: Partial<OutputConfig>) => void) {
  const { output, project } = useStudio.getState();
  if (isOnAir(output)) return "出力を停止してから適用してください。";
  const { width, height, fps, video_bitrate_kbps, audio_bitrate_kbps, encoder_preset, keyframe_interval_secs } = recommended;
  const changes = { width, height, fps, video_bitrate_kbps, audio_bitrate_kbps, encoder_preset, keyframe_interval_secs };
  // 未保存の録画先などは下書きにだけ残し、診断対象の項目だけを保存する。
  const failure = await setOutputConfig({ ...project.output, ...changes });
  if (!failure) patch?.(changes);
  return failure;
}

function TextureSettings() {
  const [name, setName] = useState(textureName);
  const valid = validTextureName(name);
  const [temporary, setTemporary] = useState(false);
  function commit() {
    if (valid) setTemporary(!textureSettings.write(name));
  }
  return <section aria-label="テクスチャ共有" className="section space-y-2">
    <h3 className="heading">テクスチャ共有</h3>
    <label className="block">
      <span className="label">送信者名</span>
      <input className="field" value={name} aria-invalid={!valid} aria-describedby="texture-name-hint"
        onChange={(e) => setName(e.target.value)}
        onBlur={commit}
        onKeyDown={(e) => { if (e.key === "Escape" || e.key === "Enter") commit(); }} />
    </label>
    <p id="texture-name-hint" aria-live="polite" className={!valid ? "text-rec" : temporary ? "text-warn" : "text-muted"}>
      {!valid ? "半角英数字を含む64文字以内で入力してください（途中空白・-・_ 可）。"
        : temporary ? "保存できなかったため、このセッションでのみ有効です。" : "次回の共有開始時に使用します。"}
    </p>
  </section>;
}

export function SettingsModal({ onClose }: { onClose: () => void }) {
  const [tab, setTab] = useState<(typeof sections)[number]>("出力");
  const immediateTab = tab === "診断・最適化" || tab === "スマホ操作" || tab === "外部連携";
  const [initialBindings] = useState(loadHotkeys);
  const [bindings, setBindings] = useState(initialBindings);
  const [config, setConfig] = useState(() => useStudio.getState().project.output);
  const [auto, setAuto] = useState(() => useStudio.getState().project.dual_canvas.auto_reframe);
  const [error, setError] = useState<string | null>(null);
  const switching = useStudio((s) => s.pending.renderer);
  const busy = useStudio((s) => s.pending.project || s.pending.renderer);
  const preference = useStudio((s) => s.rendererPreference);
  const canSelect = useStudio((s) => !!s.api.selectRendererBackend);
  const active = useStudio((s) => isOnAir(s.output));
  const capabilities = useStudio((s) => s.capabilities);
  const renderer = capabilities?.renderer;
  const encodersFor = (codec: VideoCodec) => capabilities?.encodersByCodec?.[codec]
    ?? (codec === "h264" ? capabilities?.availableEncoders : capabilities?.availableEncoders.filter((k) => k === "x264"));
  const size = `${config.width}x${config.height}`;
  const patch = (changes: Partial<OutputConfig>) => {
    setConfig((current) => ({ ...current, ...changes }));
    setError(null);
  };
  const changeFormat = (record_format: RecordFormat) => {
    const stem = config.record_path.replace(/\.[^./\\]+$/, "");
    patch({ record_format, record_path: stem ? `${stem}.${record_format}` : "" });
  };
  const video = config.video_codec ?? "h264";
  const audio = config.audio_codec ?? "aac";
  const available = encodersFor(video);
  const incompatible = codecError(config);
  const codecDescription = incompatible ? "codec-error" : "codec-hint";
  const changeVideo = (video_codec: VideoCodec) => {
    const options = encodersFor(video_codec);
    const encoder = options && !options.includes(config.encoder) ? "auto" : config.encoder;
    patch({ video_codec, encoder });
  };
  const save = async () => {
    if (incompatible) {
      setTab("出力");
      setError(null);
      return;
    }
    if (!config.record_path.toLowerCase().endsWith("." + config.record_format)) {
      setTab("出力");
      setError(`録画先のファイル名は .${config.record_format} で終わるようにしてください。`);
      return;
    }
    const { dual_canvas, output } = useStudio.getState().project;
    const failure = config === output && auto === dual_canvas.auto_reframe ? null : await setOutputConfig(config, auto);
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
      <div className="[&_.seg]:grid [&_.seg]:grid-cols-2 min-[460px]:[&_.seg]:grid-cols-4 [&_.seg]:gap-2 [&_.seg>button]:min-h-11 [&_.seg>button]:min-w-11"><Segmented label="設定カテゴリ" value={tab} onChange={setTab} focusFirst
        options={sections.map((value) => ({ value, label: value }))} /></div>
      {tab === "診断・最適化" ? <OptimizationPanel active={active} patch={patch} />
        : tab === "スマホ操作" ? <CompanionDeck />
        : tab === "外部連携" ? <><TextureSettings /><AccountLinks /><ObsWebsocketSettings /></> : <>
      <fieldset disabled={active || busy} className="my-4 grid min-h-48 grid-cols-2 content-start gap-3">
        {tab === "ホットキー" && <HotkeySettings bindings={bindings} onChange={setBindings} />}
        {tab === "出力" && <>
          <label className="label">録画形式
            <select className="field" value={config.record_format} aria-invalid={!!incompatible} aria-describedby={codecDescription}
              onChange={(e) => changeFormat(e.target.value as RecordFormat)}>
              {RECORD_FORMATS.map((f) => <option key={f} value={f}>{f.toUpperCase()}</option>)}
            </select>
          </label>
          <label className="label">録画先
            <input className="field" value={config.record_path}
              onChange={(e) => patch({ record_path: e.target.value })} />
          </label>
          <label className="label col-span-2 min-w-0">映像コーデック
            <select className="field" value={video} aria-invalid={!!incompatible} aria-describedby={codecDescription}
              onChange={(e) => changeVideo(e.target.value as VideoCodec)}>
              {VIDEO_CODECS.map((key) => <option key={key} value={key}>{videoLabels[key]}</option>)}
            </select>
          </label>
          <label className="label col-span-2 min-w-0">音声コーデック
            <select className="field" value={audio} aria-invalid={!!incompatible} aria-describedby={codecDescription}
              onChange={(e) => patch({ audio_codec: e.target.value as AudioCodec })}>
              {AUDIO_CODECS.map((key) => <option key={key} value={key}>{audioLabels[key]}</option>)}
            </select>
          </label>
          {incompatible && <p id="codec-error" role="alert" className="col-span-2 text-xs text-warn">{incompatible}</p>}
          <p id="codec-hint" role="status" className="col-span-2 text-xs text-muted">
            {config.record_format === "webm" && video === "h264" && audio === "aac"
              ? "既定の設定では WebM 録画に VP9 と Opus、RTMP 配信に H.264 と AAC を使います。"
              : "RTMP 配信には H.264 と AAC が必要です。MKV はすべての組み合わせに対応します。"}
          </p>
          <label className="label col-span-2">映像エンコーダー
            <select className="field" value={config.encoder} disabled={!available || video === "vp9"}
              onChange={(e) => patch({ encoder: e.target.value as VideoEncoderKind })}>
              <option value="auto">{available ? "自動 (Auto)" : "検出中…"}</option>
              {encoders.map((kind) => (
                <option key={kind} value={kind} disabled={!available?.includes(kind)}>
                  {kind === "x264" && video !== "h264" ? "ソフトウェア (CPU)" : kind.toUpperCase()}
                </option>
              ))}
            </select>
          </label>
          {(video === "vp9" || (video === "av1" && config.encoder === "video_toolbox")) &&
            <p className="col-span-2 text-xs text-muted">この設定では CPU で {video === "vp9" ? "VP9" : "AV1"} をエンコードします。</p>}
          <label className="label col-span-2 min-w-0">エンコーダープリセット
            <select className="field" value={config.encoder_preset} aria-describedby="preset-description"
              onChange={(e) => patch({ encoder_preset: e.target.value })}>
              {Object.entries(encoderPresets).map(([preset, description]) =>
                <option key={preset} value={preset}>{preset} ｜ {description}</option>)}
            </select>
          </label>
          <div id="preset-description" className="col-span-2 text-xs leading-relaxed">
            <strong>{config.encoder_preset} ｜ {encoderPresets[config.encoder_preset]}</strong>
            <p className="text-muted">遅延を抑えたいときは低負荷、細部を鮮明に残したいときは高画質を選びます。負荷が高すぎるとコマ落ちが発生します。</p>
          </div>

          <RecordingTracks output mask={config.record_audio_tracks}
            onChange={(record_audio_tracks) => patch({ record_audio_tracks })} />
          <NumberField label="映像ビットレート (kbps)" value={config.video_bitrate_kbps} min={100} max={200000}
            onCommit={(v) => patch({ video_bitrate_kbps: Math.round(v) })} />
          {audio === "aac" || audio === "opus" ? (
            <NumberField label="音声ビットレート (kbps)" value={config.audio_bitrate_kbps} min={16} max={2048}
              onCommit={(v) => patch({ audio_bitrate_kbps: Math.round(v) })} />
          ) : <p className="self-end text-xs text-muted">音声ビットレートは自動で決まります。</p>}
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
              {Array.from(new Set([...Object.keys(resolutions), size])).map((v) =>
                <option key={v} value={v}>{resolutions[v] ?? v.replace("x", " × ")}</option>)}
            </select>
          </label>
          <label className="label">フレームレート (FPS)
            <select className="field num" value={config.fps} onChange={(e) => patch({ fps: Number(e.target.value) })}>
              {Array.from(new Set([24, 30, 60, config.fps])).map((v) => <option key={v}>{v}</option>)}
            </select>
          </label>
          <div className="col-span-2 space-y-1.5 border-t border-line pt-3 text-xs">
            <label className="label">レンダラーバックエンド
              <select className="field disabled:opacity-50" value={preference}
                disabled={!canSelect || !capabilities} aria-describedby={active ? "renderer-status output-lock" : "renderer-status"}
                onChange={async (event) => {
                  const field = event.currentTarget;
                  await useStudio.getState().selectRendererBackend(field.value as RendererPreference);
                  if (document.activeElement === document.body) field.focus();
                }}>
                <option value="auto">自動 (Auto)</option>
                <option value="gpu">GPU (wgpu)</option>
                <option value="software">ソフトウェア (CPU)</option>
              </select>
            </label>
            <div id="renderer-status" aria-live="polite" className="wrap-anywhere text-muted">
              {switching ? "切替中…" : renderer ? (
                <>
                  稼働中　<span className="font-semibold text-ink">{renderer.backend === "wgpu" ? "GPU (wgpu)" : "CPU (software)"}</span>
                  {renderer.adapterName && <span> · {renderer.adapterName}</span>}
                  {renderer.fallbackReason && <p className="text-xs text-warn">{renderer.fallbackReason}</p>}
                </>
              ) : "稼働状態は未確認です。"}
              <p>{canSelect ? "選択するとすぐに反映されます。キャンセルしても元に戻りません。" : "この環境では切り替えられません。"}</p>
            </div>
          </div>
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
      {active && <p id="output-lock" className="mb-3 text-warn">変更するには録画・配信・仮想カメラ・リプレイを停止してください。</p>}
      </>}
      {error && <p role="alert" className="mb-3 text-rec">{error}</p>}
      <div className="flex justify-end gap-2 border-t border-line pt-3 [&>button]:min-h-11">
        <button className="btn" disabled={busy} onClick={onClose}>{immediateTab ? "閉じる" : "キャンセル"}</button>
        {!immediateTab && <button className="btn btn-primary" disabled={active || busy} onClick={() => void save()}>
          {switching ? "切替中…" : busy ? "保存中…" : "設定を保存"}
        </button>}
      </div>
    </Modal>
  );
}

export function OptimizationPanel({ active, patch, fixedGoal }: {
  fixedGoal?: OptimizeGoal;
  active: boolean;
  patch?: (changes: Partial<OutputConfig>) => void;
}) {
  const api = useStudio((s) => s.api);
  const busy = useStudio((s) => s.pending.project);
  const [goal, setGoal] = useState<OptimizeGoal>(fixedGoal ?? "auto");
  const [result, setResult] = useState<OutputOptimization>();
  const [pending, setPending] = useState(false);
  const [error, setError] = useState("");
  const [applied, setApplied] = useState(false);
  const diagnose = async (next: OptimizeGoal) => {
    setPending(true);
    setError("");
    setApplied(false);
    setResult(undefined);
    try {
      setResult(await api.diagnoseAndOptimizeOutput(next));
    } catch (e) {
      setError(`診断に失敗しました。もう一度お試しください。 ${String(e)}`);
    } finally {
      setPending(false);
    }
  };
  const specs = result?.specs;
  const config = result?.recommended;
  return (
    <section aria-label="診断・最適化" className="my-4 grid gap-3 text-xs leading-relaxed">
      <div className="flex flex-wrap items-end gap-2">
        {!fixedGoal && <label className="label min-w-36 flex-1">配信用途
          <select className="field" value={goal} disabled={pending || busy} onChange={(event) => {
            const next = event.target.value as OptimizeGoal;
            setGoal(next);
            if (result) void diagnose(next);
          }}>
            <option value="auto">自動</option>
            <option value="game">ゲーム配信</option>
            <option value="talk">雑談・カメラ</option>
            <option value="presentation">技術解説</option>
            <option value="quality_2k">2K 高画質</option>
            <option value="quality_4k">4K 超高画質</option>
          </select>
        </label>}
        <button className="btn mb-[3px]" disabled={pending || busy} onClick={() => void diagnose(goal)}>
          {pending ? "診断中…" : "PC スペックを診断"}
        </button>
      </div>
      {!result && !error && <p role="status" className="text-muted">
        {pending ? "CPU・メモリ・エンコーダーを確認しています。" : "診断すると、用途に合った出力設定を適用前に確認できます。"}
      </p>}
      {result && specs && config && <>
        <div className="border-y border-line py-3">
          <div className="mb-2 flex items-center justify-between">
            <h3 className="font-semibold">PC スペック</h3>
            <span className="rounded bg-select/15 px-2 font-semibold text-select">性能ティア {specs.tier.toUpperCase()}</span>
          </div>
          <dl className="grid grid-cols-[auto_1fr] gap-x-4 gap-y-1 [overflow-wrap:anywhere]">
            <dt className="text-muted">CPU / メモリ</dt>
            <dd>{specs.cpuCores} コア / {specs.totalMemoryMb ? `${Number((specs.totalMemoryMb / 1024).toFixed(1))} GB` : "容量不明"}</dd>
            <dt className="text-muted">OS</dt><dd>{specs.os}</dd>
            <dt className="text-muted">HW エンコーダー</dt>
            <dd>{specs.hardwareEncoder ?? (api.backend === "tauri" ? "未検出" : "未確認")}</dd>
          </dl>
        </div>
        <div aria-live="polite" className="grid gap-1">
          <h3 className="font-semibold">推奨設定</h3>
          <p className="num text-sm font-semibold">{result.summary}</p>
          <p>エンコーダー　{config.encoder === "auto" ? "自動" : config.encoder}</p>
          <p>{config.encoder_preset} ・ {encoderPresets[config.encoder_preset]}</p>
          <p className="text-muted">音声 {config.audio_bitrate_kbps} kbps ・ キーフレーム間隔 {config.keyframe_interval_secs} 秒</p>
          {result.reasons.map((reason) => <p key={reason}>{reason}</p>)}
          {result.warnings.map((warning) => <p key={warning} className="text-warn">注意　{warning}</p>)}
        </div>
        <button className="btn btn-primary" disabled={active || busy || applied} onClick={async () => {
          setError("");
          const failure = await applyRecommendation(config, patch);
          if (failure) setError(failure);
          else setApplied(true);
        }}>おすすめ設定を自動適用</button>
        {applied && <p role="status" className="text-select">おすすめ設定を適用しました。</p>}
      </>}
      {error && <p role="alert" className="text-rec">{error}</p>}
      {!fixedGoal && <EngineSummary />}
      {!fixedGoal && active && <p className="text-warn">適用するには録画・配信・仮想カメラ・リプレイを停止してください。</p>}
    </section>
  );
}

const savedPort = localSettings("flat-stream.obsWebsocket.port");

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

  const state = !available ? "OBS WebSocket はデスクトップ版専用です"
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
