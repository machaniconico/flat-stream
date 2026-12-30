import { useEffect, useState } from "react";
import { actions, DEFAULT_HOTKEYS, formatEventCombo, needsModifier, type HotkeyAction, type Hotkeys } from "../lib/hotkeys";

const labels: Partial<Hotkeys> = {
  toggle_recording: "録画を開始・停止",
  toggle_pause_recording: "録画を一時停止・再開",
  save_replay: "リプレイを保存",
  toggle_multiview: "マルチビュー切替",
  toggle_studio_mode: "スタジオモード切替",
  studio_transition: "トランジション",
  studio_cut: "カット",
  studio_fade: "クイックフェード",
  toggle_mic_mute: "マイクのミュート切替",
  undo: "元に戻す",
  redo: "やり直す",
};
const label = (action: HotkeyAction) => labels[action] ?? `スライド ${action.slice(6)}`;

export function HotkeySettings({ bindings, onChange }: { bindings: Hotkeys; onChange: (next: Hotkeys) => void }) {
  const [capture, setCapture] = useState<HotkeyAction | null>(null);
  const [error, setError] = useState("");
  useEffect(() => {
    if (!capture) return;
    const record = (e: KeyboardEvent) => {
      const combo = formatEventCombo(e);
      // Tab と Shift+Tab は通常のフォーカス移動を妨げない。
      const reserved = needsModifier(combo);
      if (e.key !== "Tab" || !reserved) {
        e.stopPropagation();
        e.preventDefault();
      }
      if (e.key === "Escape") {
        setError("");
        setCapture(null);
        return;
      }
      if (e.repeat || e.isComposing || !combo) return;
      if (reserved) {
        setError("Enter / Space / Tab は修飾キー（Ctrl / Alt / Meta）と組み合わせてください");
        return;
      }
      const used = actions.find((a) => a !== capture && bindings[a] === combo);
      if (used) return setError(`${combo} は「${label(used)}」で使用中です。`);
      onChange({ ...bindings, [capture]: combo });
      setError("");
      setCapture(null);
    };
    window.addEventListener("keydown", record, true);
    return () => window.removeEventListener("keydown", record, true);
  }, [bindings, capture, onChange]);

  return (
    <div className="col-span-2 min-w-0">
      <div className="mb-2 flex flex-wrap items-center justify-between gap-2">
        <span role="status" className="text-muted">{capture ? "キーを押してください（Esc で取消）" : "キーを選んで変更"}</span>
        <button className="btn" onClick={() => { setError(""); onChange({ ...DEFAULT_HOTKEYS }); }}>すべて初期化</button>
      </div>
      {error && <p role="alert" className="text-warn">{error}</p>}
      <ul className="max-h-[45vh] overflow-y-auto p-1">
        {actions.map((action) => (
          <li key={action} className="flex flex-wrap items-center gap-2 border-b border-line py-1">
            <span className="flex-1">{label(action)}</span>
            <button className="btn num min-w-32 aria-pressed:border-select"
              aria-label={`${label(action)} のキー ${bindings[action] || "未設定"}`}
              aria-pressed={capture === action}
              onBlur={() => setCapture(null)}
              onClick={() => { setError(""); setCapture(capture === action ? null : action); }}>
              {capture === action ? "入力待ち…" : bindings[action] || "未設定"}
            </button>
            <button className="btn btn-quiet" disabled={!bindings[action]} aria-label={`${label(action)} をクリア`}
              onClick={() => { setError(""); onChange({ ...bindings, [action]: "" }); }}>クリア</button>
          </li>
        ))}
      </ul>
    </div>
  );
}
