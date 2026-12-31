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
  const game = legacy?.state ?? "idle";
  const [details, setDetails] = useState<GameCaptureDetailsV2 | null>(null);
  const [hook, setHook] = useState(false);
  const descriptionId = useId();
  const guidance = auto && hook && details?.supportedGraphicsApis.length ? details : null;
  const [failed, setFailed] = useState(false);
  const [pending, setPending] = useState<"add" | "stop" | null>(null);
  const adding = pending === "add";
  const busy = useRef(false);
  const revision = useRef(0);
  const searchInput = useRef<HTMLInputElement>(null);
  const list = useRef<HTMLUListElement>(null);
  const listId = useId();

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
          if (!closed && token === revision.current) setGame(result);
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
        if (result) setGame(result);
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
    && guidance.status.generation === legacy.generation && guidance.status.state === legacy.state
    && guidance.status.reason === legacy.reason ? guidance.frame : null;
  const status = scanning
    ? "開いているウィンドウを検出中…"
    : windows.length === 0
      ? "開いているウィンドウが見つかりません。"
      : matches.length === 0 ? "検索に一致するウィンドウがありません。" : "";

  return (
    <Modal title="ウィンドウを選択" onClose={onClose}>
      <div className="space-y-3">
        <div className="flex items-end gap-2">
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
          <button type="button" className="btn min-w-20 flex-none pointer-coarse:min-h-11"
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
                    <span className="num flex-none text-xs text-muted">{target.width}×{target.height}</span>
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
                      aria-describedby={index === 1 && guidance ? descriptionId : undefined}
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
            <div className="flex flex-wrap items-center justify-between gap-2">
              <span role="status" aria-label="ゲームキャプチャ状態" aria-live="polite" aria-atomic="true"
                className={game === "wgc_fallback" ? "text-warn" : "text-muted"}>
                {messages[game]}
                {frame && <span className="block">取得 API：{apiNames[frame.graphicsApi]}</span>}
                {frame?.toneMap === "hdr_to_sdr" && <span className="block">HDR → SDR 変換中</span>}
              </span>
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

        <div className="flex flex-wrap items-center justify-between gap-2">
          <button type="button" className="btn btn-quiet pointer-coarse:min-h-11"
            disabled={!!pending} onClick={() => void add()}>
            未指定のまま追加
          </button>
          <div className="ml-auto flex flex-wrap justify-end gap-2">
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
