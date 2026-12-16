import { X } from "lucide-react";
import { useEffect } from "react";
import { CanvasStage } from "./components/CanvasStage";
import { LayerPanel } from "./components/LayerPanel";
import { Sidebar } from "./components/Sidebar";
import { SlideBar } from "./components/SlideBar";
import { TopBar } from "./components/TopBar";
import { CLIP_FPS, CLIP_HEIGHT, CLIP_WIDTH, nextClipFrame } from "./lib/clipBuffer";
import { composeProgram } from "./lib/compositor";
import { displaySlide, isOnAir, useStudio } from "./store/studio";

/** 前の呼び出しが終わるまで次を始めないポーリング */
function usePolling(task: () => Promise<void> | void, interval: number, enabled: boolean) {
  useEffect(() => {
    if (!enabled) return;
    let busy = false;
    const timer = setInterval(async () => {
      if (busy) return;
      busy = true;
      try {
        await task();
      } finally {
        busy = false;
      }
    }, interval);
    return () => clearInterval(timer);
  }, [task, interval, enabled]);
}

const pollMeters = () => useStudio.getState().pollMeters();
const pollOutput = () => useStudio.getState().pollOutput();

/** ブラウザ版の Instant Replay 用に、出力中の番組映像を溜める */
const captureProgram = () => {
  const state = useStudio.getState();
  const shown = displaySlide(state);
  if (!shown) return;
  const ctx = nextClipFrame(Date.now()).getContext("2d");
  if (!ctx) return;
  const { width, height } = state.project.dual_canvas.landscape;
  ctx.setTransform(CLIP_WIDTH / width, 0, 0, CLIP_HEIGHT / height, 0, 0);
  composeProgram(ctx, {
    project: state.project,
    slide: shown.slide,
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

export default function App() {
  const status = useStudio((s) => s.status);
  const loadError = useStudio((s) => s.loadError);
  const ready = status === "ready";
  const capturing = useStudio((s) => s.api.backend === "browser" && isOnAir(s.output));
  const metering = useStudio((s) => s.tab === "audio");

  useEffect(() => {
    if (useStudio.getState().status !== "ready") void useStudio.getState().init();
  }, []);
  usePolling(pollMeters, 100, ready && metering);
  usePolling(pollOutput, 500, ready);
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
      <TopBar />
      <div className="flex min-h-0 flex-1 max-[1023px]:flex-col max-[1023px]:overflow-y-auto">
        <div className="order-2 flex min-w-0 flex-1 flex-col max-[1023px]:order-1 max-[1023px]:flex-none">
          <CanvasStage />
          <SlideBar />
        </div>
        <div className="order-1 flex min-h-0 max-[1023px]:order-2 max-[1023px]:flex-none">
          <LayerPanel />
        </div>
        <div className="order-3 flex min-h-0 max-[1023px]:flex-none">
          <Sidebar />
        </div>
      </div>
      <Toasts />
    </div>
  );
}
