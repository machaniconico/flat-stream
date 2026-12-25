import { AppWindow } from "lucide-react";
import { useEffect, useId, useRef, useState, type KeyboardEvent } from "react";
import type { VideoCaptureTarget } from "../lib/types";
import { useStudio } from "../store/studio";
import { Modal } from "./ui";

export function WindowPickerModal({ onClose }: { onClose: () => void }) {
  const targets = useStudio((s) => s.videoTargets);
  const scanning = useStudio((s) => s.pending.videoTargets);
  const [query, setQuery] = useState("");
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [adding, setAdding] = useState(false);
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

  const add = async (target?: VideoCaptureTarget) => {
    if (adding) return;
    searchInput.current?.focus({ preventScroll: true });
    setAdding(true);
    await useStudio.getState().addLayer("window", target);
    if (searchInput.current) onClose();
  };

  const navigate = (event: KeyboardEvent) => {
    if (event.nativeEvent.isComposing || adding) return;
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
            disabled={scanning || adding} onClick={() => {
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

        <div className="flex flex-wrap items-center justify-between gap-2">
          <button type="button" className="btn btn-quiet pointer-coarse:min-h-11"
            disabled={adding} onClick={() => void add()}>
            未指定のまま追加
          </button>
          <div className="ml-auto flex gap-2">
            <button type="button" className="btn pointer-coarse:min-h-11" onClick={onClose}>キャンセル</button>
            <button type="button" className="btn btn-primary pointer-coarse:min-h-11"
              disabled={!selected || adding} onClick={() => selected && void add(selected)}>
              {adding ? "追加中…" : "追加"}
            </button>
          </div>
        </div>
      </div>
    </Modal>
  );
}
