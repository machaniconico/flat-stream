import { Sparkles, RefreshCw, Video, Undo2, Redo2, Library, Captions, CaptionsOff, Circle, Columns2, Download, History, Pause, Play, Settings, FolderOpen, Radio, Save, ShieldCheck, Smartphone, Square } from "lucide-react";
import { useEffect, useId, useState, type Ref } from "react";
import { loadHotkeys } from "../lib/hotkeys";
import { CollectionsModal } from "./CollectionsModal";
import { clipPath } from "../lib/clipBuffer";
import { formatClock } from "../lib/format";
import { PRESETS } from "../lib/studioPresets";
import { OnboardingModal } from "./OnboardingModal";
import { isOnAir, useStudio, type ViewMode } from "../store/studio";
import { ExportModal, ImportModal, StreamModal } from "./Modals";
import { PreflightModal } from "./PreflightModal";
import { SettingsModal } from "./SettingsModal";
import { UpdateModal } from "./UpdateModal";
import { Segmented } from "./ui";

const VIEWS: { value: ViewMode; label: string }[] = [
  { value: "landscape", label: "横 16:9" },
  { value: "portrait", label: "縦 9:16" },
  { value: "dual", label: "デュアル" },
];

export function TopBar({ multiview }: {
  multiview?: { open: boolean; onToggle: () => void; buttonRef: Ref<HTMLButtonElement> };
}) {
  const name = useStudio((s) => s.project.name);
  const preset = PRESETS.find((p) => p.name === name);
  const studioMode = useStudio((s) => s.studioMode);
  const viewMode = useStudio((s) => s.viewMode);
  const subtitleEnabled = useStudio((s) => s.subtitleEnabled);
  const output = useStudio((s) => s.output);
  const pending = useStudio((s) => s.pending);
  const capabilities = useStudio((s) => s.capabilities);
  const { applyPreset, setViewMode, toggleSubtitleOverlay, toggleRecording, stopStreaming, pauseRecording, resumeRecording, startReplayBuffer, stopReplayBuffer, exportClip } =
    useStudio.getState();
  const hasUpdater = useStudio((s) => !!s.api.checkForUpdates);
  const update = useStudio((s) => s.updateCheck);
  const updateDescription = useId();
  const available = update?.status === "updateAvailable";
  const [modal, setModal] = useState<"onboarding" | "update" | "collections" | "settings" | "export" | "import" | "stream" | "preflight" | null>(null);
  const [confirmStop, setConfirmStop] = useState(false);
  const recording = output?.recording.live ?? false;
  const targets = output?.streamTargets ?? [];
  const streaming = output?.streaming.live ?? false;
  const virtualCameraLive = output?.virtualCameraLive ?? false;
  const simulated = useStudio((s) => s.api.backend === "browser");
  const camera = useStudio((s) => s.cameraCapability);
  const texture = useStudio((s) => s.textureShareCapability);
  const textureLive = !!output?.textureShareLive;
  const textureDescription = useId();
  const textureHint = !simulated && !textureLive && !texture?.outputAvailable ? texture?.setupHint : null;
  const cameraDescription = useId();
  const cameraHint = simulated ? camera?.setupHint ?? "仮想カメラ（デモ）"
    : virtualCameraLive ? `仮想カメラを停止（${output?.virtualCameraDevice ?? ""}）`
    : camera?.setupHint ?? (camera ? `仮想カメラを開始（${camera.defaultDevice}）` : undefined);
  const onAir = isOnAir(output);
  const liveReason = textureLive ? "テクスチャ共有中" : virtualCameraLive ? "仮想カメラ出力中" : "録画・配信・リプレイ中";
  const historyBlocked = pending.project || pending.recording || pending.streaming || pending.replay || pending.virtualCamera || pending.textureShare || onAir;
  const canUndo = useStudio((s) => s.canUndo);
  const canRedo = useStudio((s) => s.canRedo);
  const bindings = loadHotkeys();
  const paused = output?.recordingPaused;
  const replay = output?.replayBufferActive ?? false;

  useEffect(() => {
    if (!confirmStop) return;
    const timer = setTimeout(() => setConfirmStop(false), 4000);
    return () => clearTimeout(timer);
  }, [confirmStop]);

  const recordBlocked = !recording && capabilities?.recordingAvailable === false;
  const streamBlocked = !streaming && capabilities?.streamingAvailable === false && !capabilities.whipAvailable;
  const blockedReason = "この環境では利用できません（FFmpeg と映像エンコーダー が必要です）";

  return (
    <header className="flex flex-none flex-wrap items-center gap-x-2 gap-y-1.5 border-b border-line bg-panel p-2 text-xs pointer-coarse:py-1 [&_.seg>button]:px-1.5 pointer-coarse:[&_.btn]:min-h-11 pointer-coarse:[&_.btn-icon]:w-11 pointer-coarse:[&_.seg>button]:min-h-11">
      <div className="shrink-0 leading-tight">
        <h1 className="text-[13px] font-semibold tracking-tight" title={name}>
          flat-stream <span className="font-normal text-muted">Studio</span>
        </h1>
        {!preset && <p className="max-w-28 truncate text-xs text-muted" title={name}>{name}</p>}
      </div>
      <div className="flex gap-0.5 border-l border-line-strong pl-2">
        <button className="btn btn-icon btn-quiet" aria-label="編集を元に戻す"
          title={onAir ? `${liveReason}は元に戻すを使えません` : `元に戻す ${bindings.undo}`.trim()} disabled={!canUndo || historyBlocked}
          onClick={() => void useStudio.getState().undo()}><Undo2 size={15} /></button>
        <button className="btn btn-icon btn-quiet" aria-label="編集をやり直す"
          title={onAir ? `${liveReason}はやり直すを使えません` : `やり直す ${bindings.redo}`.trim()} disabled={!canRedo || historyBlocked}
          onClick={() => void useStudio.getState().redo()}><Redo2 size={15} /></button>
      </div>
      <span className="flex" title={onAir ? `${liveReason}はプリセットを切り替えられません` : undefined}>
        <Segmented
          label="プリセット"
          value={preset?.value ?? null}
          options={PRESETS}
          onChange={(preset) => void applyPreset(preset)}
          disabled={onAir || pending.project}
        />
      </span>
      <div className="flex flex-wrap items-center gap-1.5 border-l border-line-strong pl-2">
        <Segmented label="プレビュー画角" value={viewMode} options={VIEWS} onChange={setViewMode} />
        <button
          type="button"
          className="btn px-1.5"
          aria-pressed={studioMode.enabled}
          disabled={pending.studio || pending.project}
          title={studioMode.enabled ? "解除するとプレビューがそのまま出力されます" : "プレビューと番組出力を分けて編集"}
          onClick={() => void useStudio.getState().toggleStudioMode()}
        >
          <Columns2 size={15} aria-hidden="true" className="hidden 2xl:block" />
          スタジオモード
        </button>
        {multiview && (
          <button
            ref={multiview.buttonRef}
            type="button"
            className="btn px-1.5 aria-pressed:border-select"
            aria-pressed={multiview.open}
            aria-controls="multiview-stage"
            onClick={multiview.onToggle}
          >
            マルチビュー
          </button>
        )}
        <button
          type="button"
          className="btn px-1.5"
          aria-pressed={subtitleEnabled}
          onClick={() => void toggleSubtitleOverlay()}
        >
          {subtitleEnabled ? (
            <Captions size={15} className="hidden 2xl:block" />
          ) : (
            <CaptionsOff size={15} className="hidden text-faint 2xl:block" />
          )}
          AI字幕 {subtitleEnabled ? "ON" : "OFF"}
        </button>
      </div>
      <div className="ml-auto flex flex-wrap items-center gap-2 max-[1600px]:w-full max-[1600px]:border-t max-[1600px]:border-line max-[1600px]:pt-1.5">
        <div role="group" aria-label="プロジェクト操作" className="flex gap-1">
          <button type="button" className="btn btn-icon btn-quiet" aria-label="クイックセットアップ"
            title="クイックセットアップ" aria-haspopup="dialog" onClick={() => setModal("onboarding")}>
            <Sparkles size={15} aria-hidden="true" />
          </button>
          {hasUpdater && (
            <button
              type="button"
              className="btn btn-icon btn-quiet pointer-coarse:min-h-11 pointer-coarse:w-11 relative"
              aria-label="アップデートを確認"
              title="アップデートを確認"
              aria-haspopup="dialog"
              aria-describedby={available ? updateDescription : undefined}
              onClick={() => {
                setModal("update");
                if (!update && !pending.update) void useStudio.getState().checkForUpdates();
              }}
            >
              <RefreshCw size={16} aria-hidden="true" />
              {available && (
                <>
                  <span data-testid="update-badge" aria-hidden="true" className="absolute top-0.5 right-0.5 size-1.5 rounded-full bg-warn" />
                  <span id={updateDescription} className="sr-only">新しいバージョン {update.latestVersion} があります</span>
                </>
              )}
            </button>
          )}
          <button type="button" className="btn btn-icon btn-quiet pointer-coarse:min-h-11 pointer-coarse:w-11" aria-label="配信前診断" title="配信前診断" aria-haspopup="dialog" onClick={() => setModal("preflight")}>
            <ShieldCheck size={16} aria-hidden="true" />
          </button>
          <button type="button" className="btn btn-icon btn-quiet" aria-label="コレクション" title="コレクション" onClick={() => setModal("collections")}>
            <Library size={16} />
          </button>
          <button type="button" className="btn btn-icon btn-quiet" aria-label="設定" title="設定" onClick={() => setModal("settings")}>
            <Settings size={16} />
          </button>
          <button type="button" className="btn btn-icon btn-quiet" aria-label="保存" title="保存" onClick={() => setModal("export")}>
            <Save size={16} />
          </button>
          <button type="button" className="btn btn-icon btn-quiet" aria-label="読込" title="読込" onClick={() => setModal("import")}>
            <FolderOpen size={16} />
          </button>
        </div>
        <div role="group" aria-label="出力操作" className="ml-auto flex flex-wrap items-center justify-end gap-1.5 border-l border-line-strong pl-2">
          <button type="button" aria-label="仮想カメラ" aria-pressed={virtualCameraLive}
            aria-describedby={cameraHint ? cameraDescription : undefined}
            className="btn px-1.5 pointer-coarse:min-h-11"
            disabled={pending.virtualCamera || pending.project} aria-busy={pending.virtualCamera}
            onClick={() => void useStudio.getState().toggleVirtualCamera()}>
            <Video size={15} aria-hidden className="hidden 2xl:block" />
            VCAM{simulated && " デモ"} {pending.virtualCamera ? "…" : virtualCameraLive ? "ON" : "OFF"}
          </button>
          {(simulated || texture?.backend) && <>
            <button type="button" className="btn whitespace-nowrap px-1.5 pointer-coarse:min-h-11"
              aria-label="テクスチャ共有" aria-pressed={textureLive} aria-busy={pending.textureShare}
              aria-describedby={textureHint ? textureDescription : undefined} title={textureHint ?? output?.textureShareName ?? undefined}
              disabled={pending.textureShare || pending.project || (!simulated && !textureLive && !texture?.outputAvailable)}
              onClick={() => void useStudio.getState().toggleTextureShare()}>
              {simulated ? "共有 デモ" : texture?.backend === "spout" ? "Spout" : "Syphon"} {pending.textureShare ? "…" : textureLive ? "ON" : "OFF"}
            </button>
            {textureHint && <span className="sr-only" id={textureDescription}>{textureHint}</span>}
          </>}
          {cameraHint && <span className="sr-only" id={cameraDescription}>{cameraHint}</span>}
          <button type="button" className="btn px-1.5" aria-pressed={replay} disabled={pending.replay}
            onClick={() => void (replay ? stopReplayBuffer() : startReplayBuffer())}>
            <History size={15} />リプレイ
          </button>
          <button type="button" className="btn btn-icon" aria-label="リプレイを保存" title="直近リプレイを書き出し"
            disabled={pending.exporting || !output?.highlightSeconds}
            onClick={() => void exportClip(false, null, clipPath(false))}>
            <Download size={15} />
          </button>
          <button type="button" className="btn btn-icon" aria-label="9:16 ショートを保存" title="直近 30 秒を 9:16 縦ショートで書き出し"
            disabled={pending.exporting || !output?.highlightSeconds}
            onClick={() => void exportClip(true, null, clipPath(true), false, 30)}>
            <Smartphone size={15} aria-hidden="true" />
          </button>
          <button
            type="button"
            className={`btn ml-1 min-w-28 px-2 ${recording ? "!border-rec !bg-rec/15" : ""}`}
            onClick={() => void toggleRecording()}
            disabled={pending.recording || recordBlocked}
            title={recordBlocked ? blockedReason : undefined}
            aria-label={recording ? "録画を停止" : "録画を開始"}
          >
            {recording ? (
              <Square size={12} className="fill-rec text-rec" />
            ) : (
              <Circle size={12} className="fill-rec text-rec" />
            )}
            <span className="font-semibold">REC</span>
            <span className="num text-muted" data-testid="rec-clock">
              {formatClock(recording ? (output?.recording.elapsed_ms ?? 0) : 0)}
            </span>
          </button>
          {recording && <button type="button" className="btn btn-icon" disabled={pending.recording}
            aria-label={paused ? "録画を再開" : "録画を一時停止"} title={paused ? "録画を再開" : "録画を一時停止"}
            onClick={() => void (paused ? resumeRecording() : pauseRecording())}>
            {paused ? <Play size={15} className="text-warn" /> : <Pause size={15} />}
          </button>}
          <button
            type="button"
            className={`btn min-w-28 px-2 font-semibold ${
              streaming ? "!border-live !bg-live !text-obsidian" : "!border-live/60 !text-live"
            }`}
            disabled={pending.streaming || streamBlocked}
            title={streamBlocked ? blockedReason : undefined}
            onClick={() => {
              if (!streaming) setModal("stream");
              else if (!confirmStop) setConfirmStop(true);
              else {
                setConfirmStop(false);
                void stopStreaming();
              }
            }}
          >
            <Radio size={15} />
            {!streaming ? (
              "GO LIVE"
            ) : confirmStop ? (
              "停止を確定"
            ) : (
              <>
                LIVE <span className="num">{formatClock(output?.streaming.elapsed_ms ?? 0)}</span>
              </>
            )}
          </button>
          {targets.length > 0 && <button type="button" className="btn num !text-live"
            aria-label="配信ターゲットの状態を表示" aria-haspopup="dialog" onClick={() => setModal("stream")}>
            · {targets.filter((t) => t.live).length}/{targets.length}
          </button>}
        </div>
      </div>

      {modal === "onboarding" && <OnboardingModal onClose={() => setModal(null)} />}
      {modal === "update" && <UpdateModal onClose={() => setModal(null)} />}
      {modal === "collections" && <CollectionsModal onClose={() => setModal(null)} />}
      {modal === "settings" && <SettingsModal onClose={() => setModal(null)} />}
      {modal === "export" && <ExportModal onClose={() => setModal(null)} />}
      {modal === "import" && <ImportModal onClose={() => setModal(null)} />}
      {modal === "stream" && <StreamModal onClose={() => setModal(null)} />}
      {modal === "preflight" && <PreflightModal onClose={() => setModal(null)} />}
    </header>
  );
}
