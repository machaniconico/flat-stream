import { localSettings } from "./localSettings";

export const DEFAULT_HOTKEYS = {
  toggle_recording: "Ctrl+Alt+R",
  toggle_pause_recording: "Ctrl+Alt+P",
  save_replay: "Ctrl+Alt+S",
  toggle_multiview: "",
  toggle_studio_mode: "Ctrl+Alt+M",
  studio_transition: "Ctrl+Enter",
  studio_cut: "Ctrl+Shift+Enter",
  studio_fade: "",
  toggle_mic_mute: "Ctrl+Alt+U",
  undo: "Ctrl+Z",
  redo: "Ctrl+Shift+Z",
  slide_1: "Alt+1",
  slide_2: "Alt+2",
  slide_3: "Alt+3",
  slide_4: "Alt+4",
  slide_5: "Alt+5",
  slide_6: "Alt+6",
  slide_7: "Alt+7",
  slide_8: "Alt+8",
  slide_9: "Alt+9",
};
export type HotkeyAction = keyof typeof DEFAULT_HOTKEYS;
export type Hotkeys = Record<HotkeyAction, string>;
export const actions = Object.keys(DEFAULT_HOTKEYS) as HotkeyAction[];
const storage = localSettings("flat-stream.hotkeys.v1");

export const needsModifier = (combo: string) => /^(Shift\+)?(Enter|Space|Tab)$/.test(combo);

export function loadHotkeys(): Hotkeys {
  const saved = storage.read() as Partial<Hotkeys> | null;
  const bindings = { ...DEFAULT_HOTKEYS };
  for (const action of actions) {
    const combo = saved?.[action];
    if (typeof combo !== "string" || needsModifier(combo)) continue;
    if (combo === "" || /^(Ctrl\+)?(Alt\+)?(Shift\+)?(Meta\+)?[^+\s]{1,24}$/.test(combo)) {
      bindings[action] = combo;
    }
  }
  return bindings;
}

export const saveHotkeys = (bindings: Hotkeys) => storage.write(bindings);

export function formatEventCombo(e: KeyboardEvent): string {
  if (!e.key || ["Control", "Alt", "Shift", "Meta", "AltGraph", "Dead", "Process", "Unidentified"].includes(e.key)) return "";
  // Option/Alt can produce a symbol instead of the requested digit on some layouts.
  const key = e.altKey && /^Digit[0-9]$/.test(e.code) ? e.code.slice(-1) :
    e.key === " " ? "Space" : e.key === "+" ? "Plus" :
    e.key.length === 1 ? e.key.toUpperCase() : e.key;
  return [e.ctrlKey && "Ctrl", e.altKey && "Alt", e.shiftKey && "Shift", e.metaKey && "Meta", key]
    .filter(Boolean).join("+");
}

export function isEditableTarget(el: EventTarget | null): boolean {
  return typeof Element !== "undefined" && el instanceof Element &&
    !!el.closest('input, textarea, select, [contenteditable]:not([contenteditable="false"]), [role="textbox"]');
}
