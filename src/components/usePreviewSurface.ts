import { useLayoutEffect, useState, useSyncExternalStore, type RefObject } from "react";
import type { PreviewSurfaceLayout, PreviewSurfaceStats } from "../lib/studioApi";
import { useStudio } from "../store/studio";

let modalCount = 0;
const listeners = new Set<() => void>();
const subscribe = (notify: () => void) => {
  listeners.add(notify);
  return () => { listeners.delete(notify); };
};
export function suspendPreview() {
  modalCount++;
  listeners.forEach((notify) => notify());
  return () => {
    modalCount--;
    listeners.forEach((notify) => notify());
  };
}

let generation = 0;
const legacy = { native: false, pause: false, fps: 0 };
const waiting = { ...legacy, pause: true };
const heartbeat = 1000;

export function usePreviewSurface(stage: RefObject<HTMLDivElement | null>) {
  const api = useStudio((s) => s.api);
  const enabled = api.backend === "tauri" && !!api.setPreviewSurfaceLayout && !!api.getPreviewSurfaceStats;
  const modal = useSyncExternalStore(subscribe, () => modalCount > 0);
  const [state, setState] = useState(enabled ? waiting : legacy);

  useLayoutEffect(() => {
    const node = stage.current;
    const setLayout = api.setPreviewSurfaceLayout;
    const stats = api.getPreviewSurfaceStats;
    if (!enabled || !node || !setLayout || !stats) {
      setState(legacy);
      return;
    }
    generation = Math.max(generation + 1, Date.now());
    const id = generation;
    let seq = 0;
    let last = "";
    let alive = true;
    let raf = 0;
    let visible = false;
    let pendingSince = performance.now();
    let request = 0;
    let latest = 0;
    let lastResponse = performance.now();
    const send = (promise: Promise<PreviewSurfaceStats>) => {
      const ticket = ++request;
      const expected = seq;
      const current = () => alive && visible && seq === expected && ticket > latest;
      return promise.then((result) => {
        if (!current()) return;
        latest = ticket;
        lastResponse = performance.now();
        if (result.mode !== "native" || result.generation !== id ||
          (result.lastPresentAgeMs ?? 0) > heartbeat) {
          setState(legacy);
        } else if (result.presentedSeq === expected && expected > 0) {
          setState({ native: true, pause: true, fps: Math.round(result.fps) });
        } else if (lastResponse - pendingSince > heartbeat) {
          setState(legacy);
        } else {
          setState(waiting);
        }
      }).catch(() => {
        if (!current()) return;
        latest = ticket;
        setState(legacy);
      });
    };

    // Position can change without a ResizeObserver notification (scroll,
    // dock changes, DPI). Only send a layout when physical pixels change.
    const measure = () => {
      raf = requestAnimationFrame(measure);
      const dpr = window.devicePixelRatio || 1;
      const px = (n: number) => Math.round(n * dpr);
      const clientWidth = px(window.innerWidth);
      const clientHeight = px(window.innerHeight);
      const panes = Array.from(node.querySelectorAll<HTMLElement>("[data-surface-pane]"), (el) => {
        const r = el.getBoundingClientRect();
        const x = px(r.left), y = px(r.top);
        return { x, y, width: px(r.right) - x, height: px(r.bottom) - y,
          vertical: el.dataset.vertical === "true", program: el.dataset.program === "true" };
      });
      const fits = panes.every((p) => p.x >= 0 && p.y >= 0 && p.width > 0 && p.height > 0 &&
        p.x + p.width <= clientWidth && p.y + p.height <= clientHeight);
      visible = !document.hidden && !modalCount && fits && panes.length > 0;
      const geometry = { clientWidth, clientHeight, visible, panes: visible ? panes : [] };
      const key = JSON.stringify([document.hidden, geometry]);
      if (key === last) return;
      last = key;
      const fill = "linear-gradient(black, black)";
      const holes = panes.map(({ x, y, width, height }) =>
        `${fill} ${x/dpr}px ${y/dpr}px / ${width/dpr}px ${height/dpr}px no-repeat`);
      document.documentElement.style.setProperty("--preview-mask", [fill, ...holes].join(", "));
      pendingSince = performance.now();
      setState(visible || modalCount || document.hidden ? waiting : legacy);
      const layout: PreviewSurfaceLayout = { ...geometry, generation: id, seq: ++seq };
      void send(setLayout(layout));
    };
    measure();
    const refresh = () => { cancelAnimationFrame(raf); measure(); };
    document.addEventListener("visibilitychange", refresh);
    let polling = false;
    const poll = setInterval(() => {
      if (!visible) return;
      if (performance.now() - lastResponse > heartbeat) setState(legacy);
      // A hung IPC call must close the hole without accumulating promises.
      if (polling) return;
      polling = true;
      void send(stats()).finally(() => { polling = false; });
    }, 250);
    return () => {
      alive = false;
      document.documentElement.style.removeProperty("--preview-mask");
      clearInterval(poll);
      cancelAnimationFrame(raf);
      document.removeEventListener("visibilitychange", refresh);
      void setLayout({ generation: id, seq: ++seq, clientWidth: 0, clientHeight: 0, visible: false, panes: [] }).catch(() => {});
    };
  }, [api, enabled, stage, modal]);

  const active = enabled && !modal && state.native;
  useLayoutEffect(() => {
    if (!active) return;
    const roots = [document.documentElement, document.body, document.getElementById("root")];
    roots.forEach((el) => el?.classList.add("native-preview"));
    return () => roots.forEach((el) => el?.classList.remove("native-preview"));
  }, [active]);
  return { native: active, pause: enabled && (modal || state.pause), fps: state.fps };
}
