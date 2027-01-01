import { AppWindow } from "lucide-react";
import { useEffect, useId, useRef, useState, type KeyboardEvent } from "react";
import { isGameCaptureDetailsV2 } from "../lib/gameCaptureDetails";
import type { GameCaptureDetailsV2, GameCaptureStatus, GameCaptureState, VideoCaptureTarget } from "../lib/types";
import { useStudio } from "../store/studio";
import { Modal } from "./ui";

const messages: Record<GameCaptureState, string> = {
  idle: "",
  starting: "ゲームキャプチャを開始中…",
  hook_active: "ゲームキャプチャ中",
  wgc_starting: "WGC を開始中…",
  wgc_fallback: "WGC で安全にキャプチャ中",
  unavailable: "ゲームキャプチャを利用できません。",
};

function fallbackHint({ state, reason }: GameCaptureStatus) {
  if (state === "wgc_starting" || state === "wgc_fallback") {
    if (reason === "anti_cheat_guard") return "アンチチート保護のため、WGC を使用します。";
    if (reason === "unsigned_hook") return "フックの署名を確認できないため、WGC を使用します。";
    if (reason === "hook_unavailable") return "フックの利用条件を確認できないため、WGC を使用します。";
  }
  if (state === "unavailable") {
    if (reason === "wgc_unavailable") return "映像が表示されない場合は、ゲームをウィンドウ表示またはボーダーレス表示に切り替えて、もう一度追加してください。";
    if (reason === "process_exited") return "対象のウィンドウを開き直し、再検出してから選択してください。";
  }
  return null;
}

const apiNames = { dx11: "DirectX 11", dx12: "DirectX 12", vulkan: "Vulkan" };
const layerStates = {
  ready: "準備済み", missing: "未登録", invalid: "設定を確認できません",
  disabled: "無効", unsupported: "利用できません",
};
const eligible = (target: VideoCaptureTarget) => /^wgc:window:0x[1-9a-f][0-9a-f]{0,7}$/.test(target.sourceSpec);

export function WindowPickerModal({ onClose }: { onClose: () => void }) {
  const targets = useStudio((s) => s.videoTargets);
  const scanning = useStudio((s) => s.pending.videoTargets);
  const [query, setQuery] = useState("");
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const api = useStudio((s) => s.api);
  const [available, setAvailable] = useState(false);
  const [choice, setChoice] = useState<boolean | null>(null);
  const auto = available && (choice ?? true);
  const [legacy, setGame] = useState<GameCaptureStatus | null>(null);
  const [reportedGeneration, setReportedGeneration] = useState<number | null>(null);
  const game = legacy?.state ?? "idle";
  const [details, setDetails] = useState<GameCaptureDetailsV2 | null>(null);
  const [hook, setHook] = useState(false);
  const descriptionId = useId();
  const policyId = useId();
  const hintId = useId();
  const fallback = game === "wgc_starting" || game === "wgc_fallback";
  const guidance = auto && (hook || fallback) && details?.supportedGraphicsApis.length ? details : null;
  const [failed, setFailed] = useState(false);
  const [pending, setPending] = useState<"add" | "stop" | null>(null);
  const hint = auto && !pending && legacy ? fallbackHint(legacy) : null;
  const adding = pending === "add";
  const busy = useRef(false);
  const revision = useRef(0);
  const searchInput = useRef<HTMLInputElement>(null);
  const list = useRef<HTMLUListElement>(null);
  const listId = useId();

  const confirmStatus = (result: GameCaptureStatus) => {
    // A stale poll cannot replace a newer explanation or confirm v2 frame metadata.
    setReportedGeneration(result.generation);
    setGame(current => current && current.generation > result.generation && result.state !== "idle"
      ? current : result);
  };

  useEffect(() => {
    void useStudio.getState().refreshVideoTargets();
  }, []);

  const windows = targets.filter((target) => target.kind === "window");
  const search = query.trim().toLowerCase();
  const matches = windows.filter((target) => target.name.toLowerCase().includes(search));
  const selectedIndex = matches.findIndex((target) => target.id === selectedId);
  const selected = matches[selectedIndex];

  useEffect(() => {
    let closed = false;
    let timer: ReturnType<typeof setTimeout>;
    setAvailable(false);
    setFailed(false);
    setGame(null);
    setHook(false);
    setDetails(null);
    let detailsTimer: ReturnType<typeof setTimeout>;
    const pollDetails = async () => {
      if (!api.getGameCaptureDetailsV2 || closed) return;
      const token = revision.current;
      if (!busy.current) {
        try {
          const value = await api.getGameCaptureDetailsV2();
          if (!closed && token === revision.current) setDetails(isGameCaptureDetailsV2(value) ? value : null);
        } catch {
          if (!closed && token === revision.current) setDetails(null);
        }
      }
      if (!closed) detailsTimer = setTimeout(pollDetails, 250);
    };
    busy.current = false;
    setPending(null);

    const poll = async () => {
      const token = revision.current;
      if (!busy.current) {
        try {
          const result = await api.getGameCaptureStatus();
          if (!closed && token === revision.current) confirmStatus(result);
        } catch {
          // Keep the last confirmed state until a fresh poll succeeds.
        }
      }
      if (!closed) timer = setTimeout(poll, 250);
    };
    if (api.backend === "tauri") {
      void api.getGameCaptureCapability().then((cap) => {
        if (closed || !cap.available) return;
        setAvailable(true);
        setHook(cap.hookAvailable === true);
        void poll();
        void pollDetails();
      }).catch(() => {});
    }
    return () => {
      closed = true;
      revision.current++;
      clearTimeout(timer);
      clearTimeout(detailsTimer);
    };
  }, [api]);

  const act = async (action: "add" | "stop", target?: VideoCaptureTarget) => {
    if (busy.current || (auto && target && !eligible(target))) return;
    busy.current = true;
    const token = ++revision.current;
    searchInput.current?.focus({ preventScroll: true });
    setPending(action);
    setDetails(old => old && { ...old, frame: null });
    setFailed(false);
    try {
      if (action === "add" && (!auto || !target)) {
        await useStudio.getState().addLayer("window", target);
        if (token === revision.current) onClose();
        return;
      }
      const result = action === "stop"
        ? await api.stopGameCapture()
        : await useStudio.getState().addGameCaptureLayer(target!);
      if (token === revision.current) {
        if (result) confirmStatus(result);
        else setFailed(true);
      }
    } catch {
      if (token === revision.current) setFailed(true);
    } finally {
      if (token === revision.current) {
        busy.current = false;
        setPending(null);
      }
    }
  };
  const add = (target?: VideoCaptureTarget) => act("add", target);

  const navigate = (event: KeyboardEvent) => {
    if (event.nativeEvent.isComposing || event.keyCode === 229 || pending) return;
    if (event.key === "Enter" && selected) {
      event.preventDefault();
      void add(selected);
    }
    if (!matches.length || (event.key !== "ArrowUp" && event.key !== "ArrowDown")) return;
    event.preventDefault();
    const index = event.key === "ArrowDown"
      ? Math.min(selectedIndex + 1, matches.length - 1)
      : selectedIndex < 0 ? matches.length - 1 : Math.max(selectedIndex - 1, 0);
    setSelectedId(matches[index]!.id);
    list.current?.focus({ preventScroll: true });
    list.current?.children[index]?.scrollIntoView?.({ block: "nearest" });
  };

  const frame = !pending && guidance && legacy?.state === "hook_active"
    && reportedGeneration === legacy.generation
    && guidance.status.generation === legacy.generation && guidance.status.state === legacy.state
    && guidance.status.reason === legacy.reason ? guidance.frame : null;
  const status = scanning
    ? "開いているウィンドウを検出中…"
    : windows.length === 0
      ? "開いているウィンドウが見つかりません。"
      : matches.length === 0 ? "検索に一致するウィンドウがありません。" : "";

  return (
    <Modal title="ウィンドウを選択" onClose={onClose} fixedControls="compact">
      <div className="flex min-h-0 flex-col gap-3 [overflow-wrap:anywhere] [&_button]:max-w-full [&_button]:whitespace-normal">
        <div className="min-h-0 space-y-3 overflow-y-auto p-1">
          <div className="flex items-end gap-2 max-sm:flex-col max-sm:items-stretch">
            <label className="min-w-0 flex-1">
              <span className="label">ウィンドウを検索</span>
              <input
                ref={searchInput}
                className="field pointer-coarse:min-h-11"
                type="search"
                autoComplete="off"
                data-autofocus
                aria-controls={listId}
                value={query}
                onChange={(event) => {
                  setQuery(event.target.value);
                  setSelectedId(null);
                }}
                onKeyDown={navigate}
              />
            </label>
            <button type="button" className="btn sm:min-w-20 flex-none pointer-coarse:min-h-11"
              disabled={scanning || !!pending} onClick={() => {
                searchInput.current?.focus({ preventScroll: true });
                void useStudio.getState().refreshVideoTargets();
              }}>
              {scanning ? "検出中…" : "再検出"}
            </button>
          </div>

          <div className="rounded-md border border-line bg-obsidian">
            <p role="status" className={status ? "px-3 py-2 text-muted" : "sr-only"}>{status}</p>
            <ul
              ref={list}
              id={listId}
              role="listbox"
              aria-label="開いているウィンドウ"
              aria-busy={scanning}
              aria-activedescendant={selected ? `${listId}-${selectedIndex}` : undefined}
              tabIndex={matches.length ? 0 : undefined}
              onKeyDown={navigate}
              className={matches.length ? "max-h-[min(16rem,40vh)] space-y-0.5 overflow-y-auto rounded-md p-1" : undefined}
            >
              {matches.map((target, index) => {
                const title = target.name.trim() || "タイトルなし";
                return (
                  <li
                    key={target.id}
                    id={`${listId}-${index}`}
                    role="option"
                    aria-selected={index === selectedIndex}
                    className={`flex min-h-9 cursor-pointer items-center gap-2 rounded-md border px-2 pointer-coarse:min-h-11 ${index === selectedIndex ? "selected-row" : "border-transparent hover:bg-hover"}`}
                    onClick={() => {
                      setSelectedId(target.id);
                      list.current?.focus({ preventScroll: true });
                    }}
                    onDoubleClick={() => void add(target)}
                  >
                    <AppWindow size={16} className="flex-none text-muted" aria-hidden />
                    <span className="min-w-0 flex-1 truncate" title={title}>{title}</span>
                    {target.width && target.height ? (
                      <span className="num min-w-0 max-w-[45%] text-xs text-muted max-sm:hidden">{target.width}×{target.height}</span>
                    ) : null}
                  </li>
                );
              })}
            </ul>
          </div>

          {available && (
            <div className="space-y-2">
              <fieldset aria-label="キャプチャ方式" disabled={!!pending} className="flex min-w-0 flex-wrap gap-x-4 gap-y-1">
                {(["ウィンドウキャプチャ", "ゲームキャプチャ（自動：フック失敗時は WGC へ安全フォールバック）"] as const)
                  .map((label, index) => (
                    <label key={label} className="flex min-w-0 cursor-pointer items-center gap-2 pointer-coarse:min-h-11">
                      <input type="radio" name={listId} className="flex-none"
                        aria-describedby={index === 1 && auto ? (guidance ? `${descriptionId} ${policyId}` : policyId) : undefined}
                        checked={auto === (index === 1)} onChange={() => setChoice(index === 1)} />
                      <span className="min-w-0 whitespace-normal">{label}</span>
                    </label>
                  ))}
              </fieldset>
              {guidance && (
                <div id={descriptionId} className="min-w-0 text-muted leading-relaxed [overflow-wrap:anywhere]">
                  <p>対応 API：DirectX 11 / DirectX 12 / Vulkan</p>
                  <p>HDR 映像は自動で SDR に変換されます。</p>
                  <p>Vulkan レイヤー：{layerStates[guidance.vulkanLayer]}</p>
                </div>
              )}
              {auto && (
                <p id={policyId} className="text-muted leading-relaxed">
                  アンチチートで保護されているゲームや、フックの署名・承認を確認できない場合は、WGC（Windows のウィンドウキャプチャ）に自動で切り替えます。
                </p>
              )}
              <div className="flex flex-wrap items-center justify-between gap-2">
                <span role="status" aria-label="ゲームキャプチャ状態" aria-live="polite" aria-atomic="true"
                  aria-describedby={hint ? hintId : undefined}
                  className={game === "wgc_fallback" ? "text-warn" : "text-muted"}>
                  {messages[game]}
                  {frame && <span className="block">取得 API：{apiNames[frame.graphicsApi]}</span>}
                  {frame?.toneMap === "hdr_to_sdr" && <span className="block">HDR → SDR 変換中</span>}
                </span>
                {hint && <p id={hintId} className="basis-full text-muted leading-relaxed">{hint}</p>}
                {game !== "idle" && (
                  <button type="button" className="btn btn-quiet pointer-coarse:min-h-11"
                    disabled={!!pending} onClick={() => void act("stop")}>
                    自動モードを終了
                  </button>
                )}
              </div>
              {failed && <p role="alert" className="text-warn">ゲームキャプチャの操作に失敗しました。</p>}
            </div>
          )}
        </div>
        <div className="flex shrink-0 flex-wrap items-center justify-between gap-2">
          <button type="button" className="btn btn-quiet pointer-coarse:min-h-11"
            disabled={!!pending} onClick={() => void add()}>
            未指定のまま追加
          </button>
          <div className="ml-auto flex min-w-0 flex-wrap justify-end gap-2">
            <button type="button" className="btn pointer-coarse:min-h-11" onClick={onClose}>キャンセル</button>
            <button type="button" className="btn btn-primary pointer-coarse:min-h-11"
              disabled={!selected || !!pending || (auto && !eligible(selected))} onClick={() => selected && void add(selected)}>
              {adding ? "追加中…" : "追加"}
            </button>
          </div>
        </div>
      </div>
    </Modal>
  );
}
