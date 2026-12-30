import { GuestJoin } from "./components/Guest";
import { parseGuestJoinParams, parseSignalParams } from "./lib/webrtcGuest";
import { disconnectGuests } from "./store/guests";
import { X } from "lucide-react";
import { useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import { AudioDock } from "./components/AudioDock";
import { CanvasStage } from "./components/CanvasStage";
import { LayerPanel } from "./components/LayerPanel";
import { MultiviewStage, type MultiviewDensity } from "./components/MultiviewStage";
import { Sidebar } from "./components/Sidebar";
import { SlideBar } from "./components/SlideBar";
import { StatusBar } from "./components/StatusBar";
import { TopBar } from "./components/TopBar";
import { actions, DEFAULT_HOTKEYS, formatEventCombo, isEditableTarget, loadHotkeys } from "./lib/hotkeys";
import { clipPath, CLIP_FPS, nextClipFrame } from "./lib/clipBuffer";
import { QUICK_FADE } from "./lib/scene";
import { composeProgram } from "./lib/compositor";
import { programSlide, isCapturing, isOnAir, needsLivePolling, useStudio } from "./store/studio";

/** 前の呼び出しが終わるまで次を始めないポーリング */
function usePolling(task: () => Promise<void> | void, interval: number, enabled: boolean, immediate = false) {
  useEffect(() => {
    if (!enabled) return;
    let busy = false;
    const run = async () => {
      if (busy) return;
      busy = true;
      try {
        await task();
      } finally {
        busy = false;
      }
    };
    if (immediate) void run();
    const timer = setInterval(run, interval);
    return () => clearInterval(timer);
  }, [task, interval, enabled, immediate]);
}

const pollMeters = () => useStudio.getState().pollMeters();
const pollOutput = () => useStudio.getState().pollOutput();
const pollLive = () => useStudio.getState().pollLive();

/** ブラウザ版の Instant Replay 用に、出力中の番組映像を溜める */
const captureProgram = () => {
  const state = useStudio.getState();
  const shown = programSlide(state);
  if (!shown) return;
  const ctx = nextClipFrame(Date.now(), state.project.output.replay_buffer_seconds).getContext("2d");
  if (!ctx) return;
  const { width, height } = state.project.dual_canvas.landscape;
  ctx.setTransform(ctx.canvas.width / width, 0, 0, ctx.canvas.height / height, 0, 0);
  composeProgram(ctx, {
    project: state.project,
    monitor: state.osMonitorStatus,
    slide: shown.slide,
    blend: "blend" in shown ? shown.blend : undefined,
    keystroke: state.keystroke,
    subtitle: state.subtitle,
    subtitleEnabled: state.subtitleEnabled,
    vertical: false,
    time: performance.now(),
  });
};

function Toasts() {
  const toasts = useStudio((s) => s.toasts);
  return (
    <div className="pointer-events-none fixed right-3 bottom-3 z-50 flex w-80 flex-col gap-2">
      {toasts.map((toast) => (
        <div
          key={toast.id}
          role={toast.tone === "error" ? "alert" : "status"}
          className={`enter pointer-events-auto flex items-start gap-2 rounded-md border bg-raised p-2.5 shadow-xl shadow-black/50 ${
            toast.tone === "error"
              ? "border-rec"
              : toast.tone === "success"
                ? "border-rcd/70"
                : "border-line-strong"
          }`}
        >
          <p className="min-w-0 flex-1 break-words">{toast.message}</p>
          {toast.action && (
            <button
              type="button"
              className="btn !min-h-6"
              onClick={() => {
                toast.action!.run();
                useStudio.getState().dismissToast(toast.id);
              }}
            >
              {toast.action.label}
            </button>
          )}
          <button
            type="button"
            className="btn btn-quiet btn-icon !min-h-6 !w-6"
            aria-label="通知を閉じる"
            onClick={() => useStudio.getState().dismissToast(toast.id)}
          >
            <X size={13} />
          </button>
        </div>
      ))}
    </div>
  );
}

function handleHotkey(event: KeyboardEvent, multiviewOpen: boolean, toggleMultiview: () => void) {
  const s = useStudio.getState();
  if (event.defaultPrevented || event.repeat || event.isComposing || event.keyCode === 229 ||
      event.composedPath().some(isEditableTarget) || document.querySelector('[aria-modal="true"]')) return;
  const combo = formatEventCombo(event);
  if (multiviewOpen && combo === "Escape") {
    event.preventDefault();
    event.stopPropagation();
    toggleMultiview();
    return;
  }
  if (s.pending.project) return;
  if (!combo) return;
  if (s.project.keystroke_overlay?.enabled) {
    void s.pushKeystroke(combo);
  }
  const bindings = loadHotkeys();
  let action = actions.find((key) => bindings[key] === combo);
  if (!action && bindings.undo === DEFAULT_HOTKEYS.undo && combo === "Meta+Z") action = "undo";
  if (!action && bindings.redo === DEFAULT_HOTKEYS.redo && ["Shift+Meta+Z", "Ctrl+Y", "Meta+Y"].includes(combo)) {
    action = "redo";
  }
  if (!action) return;
  event.preventDefault();
  event.stopPropagation();
  switch (action) {
    case "toggle_recording":
      if (s.output?.recording.live || s.capabilities?.recordingAvailable !== false) void s.toggleRecording();
      break;
    case "toggle_pause_recording":
      if (s.output?.recording.live) void (s.output.recordingPaused ? s.resumeRecording() : s.pauseRecording());
      break;
    case "save_replay":
      if (s.output?.highlightSeconds && !s.pending.exporting) void s.exportClip(false, null, clipPath(false));
      break;
    case "toggle_multiview": toggleMultiview(); break;
    case "toggle_studio_mode": void s.toggleStudioMode(); break;
    case "studio_transition": void s.transitionToProgram({ swap: s.swapAfterTransition }); break;
    case "studio_fade": void s.transitionToProgram({ ...QUICK_FADE, swap: s.swapAfterTransition }); break;
    case "studio_cut": void s.transitionToProgram({ duration_ms: 0, swap: s.swapAfterTransition }); break;
    case "toggle_mic_mute": {
      const mic = s.project.audio_sources.find((source) => source.kind === "microphone");
      if (mic) s.patchAudio(mic.id, { muted: !mic.muted });
      else s.notify("info", "マイクがありません");
      break;
    }
    case "undo":
    case "redo":
      if (isOnAir(s.output)) s.notify("info", s.output?.virtualCameraLive
        ? "仮想カメラ出力中は元に戻す／やり直すを使えません" : "録画・配信・リプレイ中は元に戻す／やり直すを使えません");
      else void s[action]();
      break;
    default: {
      const slide = s.project.slides[Number(action.slice(6)) - 1];
      if (slide) void s.selectSlide(slide.id);
    }
  }
}

export default function App() {
  const guest = parseGuestJoinParams(window.location.search);
  if (guest) return <GuestJoin {...guest} signal={parseSignalParams(location.hash)} />;
  if (new URLSearchParams(window.location.search).has("guest")) {
    return <main role="alert" className="p-6">招待 URL が無効です。配信者に再発行を依頼してください。</main>;
  }
  return <Studio />;
}

function Studio() {
  const [multiviewOpen, setMultiviewOpen] = useState(false);
  const [density, setDensity] = useState<MultiviewDensity>("auto");
  const toggleMultiview = useCallback(() => setMultiviewOpen(open => !open), []);
  const stageRef = useRef<HTMLElement>(null);
  const toggleRef = useRef<HTMLButtonElement>(null);
  const wasMultiviewOpen = useRef(false);
  useLayoutEffect(() => {
    if (multiviewOpen) stageRef.current?.focus({ preventScroll: true });
    else if (wasMultiviewOpen.current) toggleRef.current?.focus({ preventScroll: true });
    wasMultiviewOpen.current = multiviewOpen;
  }, [multiviewOpen]);

  useEffect(() => {
    window.addEventListener("pagehide", disconnectGuests);
    return () => {
      window.removeEventListener("pagehide", disconnectGuests);
      disconnectGuests();
    };
  }, []);
  const status = useStudio((s) => s.status);
  const loadError = useStudio((s) => s.loadError);
  const ready = status === "ready";
  const capturing = useStudio((s) => s.api.backend === "browser" && isCapturing(s.output));
  const keystroke = useStudio((s) => s.keystroke);
  const fade = useStudio((s) => s.project.keystroke_overlay?.fade_ms);
  useEffect(() => {
    if (!keystroke || !fade) return;
    const timer = setTimeout(() => {
      if (useStudio.getState().keystroke === keystroke) useStudio.setState({ keystroke: null });
    }, Math.max(0, keystroke.timestamp + fade - Date.now()));
    return () => clearTimeout(timer);
  }, [keystroke, fade]);
  const metering = useStudio((s) => s.tab === "audio" || s.project.audio_sources.length > 0);

  useEffect(() => {
    if (useStudio.getState().status !== "ready") void useStudio.getState().init();
  }, []);
  useEffect(() => {
    if (!ready) return;
    const onKeyDown = (event: KeyboardEvent) => handleHotkey(event, multiviewOpen, toggleMultiview);
    window.addEventListener("keydown", onKeyDown, true);
    return () => window.removeEventListener("keydown", onKeyDown, true);
  }, [ready, multiviewOpen, toggleMultiview]);
  const monitoring = useStudio((s) => !!s.osMonitorStatus?.running);
  const pollMonitor = useStudio((s) => s.getOsMonitorStatus);
  const previewZoom = useStudio((s) => s.api.backend === "browser" && s.osMonitorStatus?.smartZoomActive);
  usePolling(pollMonitor, previewZoom ? 32 : 200, ready && monitoring);
  usePolling(pollMeters, 100, ready && metering, true);
  usePolling(pollOutput, 500, ready);
  const syncDeck = useStudio((s) => s.syncCompanionDeck);
  const pollDeck = useStudio((s) => !!s.api.getCompanionDeckStatus &&
    (!s.companionStatus || s.companionStatus.running || s.companionStatus.revision !== s.companionRevision));
  useEffect(() => { if (ready) void syncDeck(); }, [ready, syncDeck]);
  usePolling(syncDeck, 1000, ready && pollDeck);
  // ブラウザ版はエンジン側で内容が増えないので、Tauri だけで回す
  const listening = useStudio((s) => s.api.backend === "tauri" && needsLivePolling(s));
  usePolling(pollLive, 1000, ready && listening);
  usePolling(captureProgram, 1000 / CLIP_FPS, ready && capturing);

  if (status === "failed") {
    return (
      <main className="grid h-full place-items-center p-6 text-center">
        <div role="alert">
          <h1 className="mb-1 text-sm font-semibold">スタジオを開始できませんでした</h1>
          <p className="mb-3 text-muted">{loadError}</p>
          <button type="button" className="btn" onClick={() => void useStudio.getState().init()}>
            もう一度読み込む
          </button>
        </div>
      </main>
    );
  }
  if (!ready) {
    return (
      <main className="grid h-full place-items-center text-muted">
        <p role="status">スタジオを読み込んでいます</p>
      </main>
    );
  }

  return (
    <div className="flex h-full flex-col">
      <TopBar multiview={{ open: multiviewOpen, onToggle: toggleMultiview, buttonRef: toggleRef }} />
      {multiviewOpen ? (
        <MultiviewStage ref={stageRef} density={density} onDensityChange={setDensity} />
      ) : (
        <div className="flex min-h-0 flex-1 max-[1023px]:flex-col max-[1023px]:overflow-y-auto">
          <div className="order-2 flex min-w-0 flex-1 flex-col max-[1023px]:order-1 max-[1023px]:flex-none">
            <CanvasStage />
            <div className="flex flex-none flex-col border-t border-line min-[1280px]:flex-row">
              <SlideBar />
              <AudioDock />
            </div>
          </div>
          <div className="order-1 flex min-h-0 max-[1023px]:order-2 max-[1023px]:flex-none">
            <LayerPanel />
          </div>
          <div className="order-3 flex min-h-0 max-[1023px]:flex-none">
            <Sidebar />
          </div>
        </div>
      )}
      <StatusBar />
      <Toasts />
    </div>
  );
}
