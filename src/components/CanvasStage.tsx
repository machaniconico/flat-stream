import { usePreviewSurface } from "./usePreviewSurface";
import { ArrowRightLeft } from "lucide-react";
import { useCallback, useEffect, useMemo, useRef, useState, type KeyboardEvent, type MouseEvent, type PointerEvent } from "react";
import { composeProgram, drawOverlaysOnRendered, viewTransform } from "../lib/compositor";
import { cropByDrag, hitTest, resizeRect, visibleRect, visibleRectToFullRect, type DragMode } from "../lib/interaction";
import { decodePreviewRaw } from "../lib/previewRaw";
import {
  QUICK_FADE,
  studioStatus,
  isPrivacyLayer,
  needsNonAsciiGlyphs,
  resolveOverlays,
  SNAP_THRESHOLD,
  snapRectToCanvas,
  sortByZ,
} from "../lib/scene";
import type { CropRect, Rect, SmartZoomConfig } from "../lib/types";
import { currentSlide, displaySlide, programSlide, useStudio } from "../store/studio";
import { LayerContextMenu, layerMoveFlags, type MenuAnchor } from "./LayerContextMenu";

type PreviewImage = {
  bitmap: HTMLImageElement | HTMLCanvasElement;
  masked: boolean;
  zoom?: SmartZoomConfig | null;
};
type PreviewImages = { landscape: PreviewImage | null; portrait: PreviewImage | null };

const PREVIEW_FRAME_INTERVAL = 1000 / 60;
const PREVIEW_FRAME_MARGIN = 2;
const PREVIEW_FPS_UPDATE_INTERVAL = 250;

export function previewFrameDelay(elapsed: number): number {
  return Number.isFinite(elapsed)
    ? Math.max(0, PREVIEW_FRAME_INTERVAL - Math.max(0, elapsed))
    : PREVIEW_FRAME_INTERVAL;
}

export function shouldFetchPreviewFrame(now: number, nextFrameAt: number): boolean {
  return now + PREVIEW_FRAME_MARGIN >= nextFrameAt;
}

export function nextPreviewFrameAt(now: number, scheduledAt: number): number {
  const next = scheduledAt + PREVIEW_FRAME_INTERVAL;
  // Restart the phase after missing a slot so late frames don't queue a burst.
  return next > now ? next : now + PREVIEW_FRAME_INTERVAL;
}

/** Tauri: PREVIEW と PROGRAM はそれぞれフレーム取得を直列に行い、最大 60fps を目指す */
function useTauriPreview(images: React.RefObject<PreviewImages>, pause: boolean, program = false, landscapeOnly = false) {
  const [state, setState] = useState<{ fps: number; error: string | null }>({ fps: 0, error: null });
  // An invoke can outlive its effect when the API or studio mode changes.
  const inFlight = useRef(false);
  const api = useStudio((s) => s.api);
  const ready = useStudio((s) => s.status === "ready");
  const studioEnabled = useStudio((s) => s.studioMode.enabled);
  useEffect(() => {
    setState((s) => s.fps === 0 && s.error === null ? s : { fps: 0, error: null });
    if (pause || api.backend !== "tauri" || !ready || (program && !studioEnabled && !landscapeOnly)) return;
    let stopped = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    let frame: number | undefined;
    let nextFrameAt = performance.now();
    let lastFpsUpdate = -Infinity;
    let lastError: string | null = null;
    let rawAvailable = !!api.renderPreviewRaw;
    const surfaces: Partial<Record<keyof PreviewImages, CanvasRenderingContext2D>> = {};
    const stamps: number[] = [];
    const isCurrent = () => {
      const state = useStudio.getState();
      return !stopped && state.api === api && state.status === "ready" &&
        state.studioMode.enabled === studioEnabled;
    };
    const onFrame = (now: number) => {
      frame = undefined;
      if (!isCurrent()) return;
      if (inFlight.current || !shouldFetchPreviewFrame(now, nextFrameAt)) {
        frame = requestAnimationFrame(onFrame);
        return;
      }
      void tick(now);
    };
    const tick = async (started: number) => {
      inFlight.current = true;
      nextFrameAt = nextPreviewFrameAt(started, nextFrameAt);
      try {
        const { viewMode, studioMode } = useStudio.getState();
        const mode = landscapeOnly || (studioMode.enabled && viewMode === "dual") ? "landscape" : viewMode;
        for (const vertical of [false, true]) {
          if (mode === (vertical ? "landscape" : "portrait")) continue;
          const orientation = vertical ? "portrait" : "landscape";
          if (rawAvailable && api.renderPreviewRaw) {
            let packet: ArrayBuffer | undefined;
            try {
              packet = await api.renderPreviewRaw(vertical, program);
            } catch (error) {
              if (!isCurrent()) return;
              // Tauri's invoke rejection for an unregistered app command.
              const message = error instanceof Error ? error.message : error;
              if (message !== "Command render_preview_raw not found") throw error;
            }
            if (!isCurrent()) return;
            if (packet instanceof ArrayBuffer) {
              const { image, masked, zoom } = decodePreviewRaw(packet);
              let surface = surfaces[orientation];
              if (!surface) {
                const canvas = document.createElement("canvas");
                const context = canvas.getContext("2d");
                if (!context) throw new Error("Raw preview canvas is unavailable");
                surfaces[orientation] = surface = context;
              }
              const canvas = surface.canvas;
              if (canvas.width !== image.width) canvas.width = image.width;
              if (canvas.height !== image.height) canvas.height = image.height;
              surface.putImageData(image, 0, 0);
              images.current[orientation] = { bitmap: canvas, masked, zoom };
              continue;
            }
            rawAvailable = false;
          }
          const frame = await api.renderPreviewFrame(vertical, program);
          if (!isCurrent()) return;
          const image = new Image();
          image.src = frame.dataUrl;
          await image.decode();
          if (!isCurrent()) return;
          images.current[orientation] = { bitmap: image, masked: !!frame.privacyMasked, zoom: frame.zoomOverride };
        }
        const now = performance.now();
        stamps.push(now);
        while (stamps[0]! < now - 1000) stamps.shift();
        if (lastError !== null || now - lastFpsUpdate >= PREVIEW_FPS_UPDATE_INTERVAL) {
          const fps = stamps.length;
          lastFpsUpdate = now;
          lastError = null;
          setState((s) => s.fps === fps && s.error === null ? s : { fps, error: null });
        }
        if (shouldFetchPreviewFrame(now, nextFrameAt)) {
          timer = setTimeout(() => {
            timer = undefined;
            if (isCurrent()) void tick(performance.now());
          }, 0);
        } else {
          frame = requestAnimationFrame(onFrame);
        }
      } catch (error) {
        if (!isCurrent()) return;
        const message = String(error);
        if (lastError !== message) {
          lastError = message;
          setState({ fps: 0, error: message });
        }
        timer = setTimeout(() => {
          timer = undefined;
          if (!isCurrent()) return;
          nextFrameAt = performance.now();
          void tick(nextFrameAt);
        }, 2000);
      } finally {
        inFlight.current = false;
      }
    };
    if (inFlight.current) frame = requestAnimationFrame(onFrame);
    else void tick(nextFrameAt);
    return () => {
      stopped = true;
      images.current = { landscape: null, portrait: null };
      if (frame !== undefined) cancelAnimationFrame(frame);
      clearTimeout(timer);
    };
  }, [api, ready, images, program, studioEnabled, pause, landscapeOnly]);
  return state;
}

interface Drag {
  mode: DragMode;
  layerId: string;
  /** ドラッグ開始時のスライド ID。途中で切り替わったら中止する */
  startSlideId: string;
  group: symbol;
  pointerId: number;
  start: { x: number; y: number };
  point: Drag["start"];
  origin: Rect;
  originCrop: CropRect;
  hasCrop: boolean;
  canCrop: boolean;
  rect: Rect;
  moved: boolean;
  cropping: boolean;
  snapping: boolean;
}

type Modifiers = Pick<PointerEvent, "altKey" | "shiftKey" | "ctrlKey" | "metaKey">;

const handles = {
  nw: "left-0 top-0 cursor-nwse-resize",
  n: "left-1/2 top-0 cursor-ns-resize",
  ne: "left-full top-0 cursor-nesw-resize",
  e: "left-full top-1/2 cursor-ew-resize",
  se: "left-full top-full cursor-nwse-resize",
  s: "left-1/2 top-full cursor-ns-resize",
  sw: "left-0 top-full cursor-nesw-resize",
  w: "left-0 top-1/2 cursor-ew-resize",
};

const cropEdges = [
  ["top", "border-t"],
  ["right", "border-r"],
  ["bottom", "border-b"],
  ["left", "border-l"],
] as const;

function useCanvasFeed(canvasRef: React.RefObject<HTMLCanvasElement | null>, {
  native = false, vertical = false, program, width, height, images, onFps, readOnly = false,
}: {
  native?: boolean;
  vertical?: boolean;
  program: boolean;
  width: number;
  height: number;
  images: React.RefObject<PreviewImages>;
  onFps?: (fps: number) => void;
  readOnly?: boolean;
}) {
  useEffect(() => {
    const canvas = canvasRef.current;
    const ctx = canvas?.getContext("2d");
    if (!canvas || !ctx) return;
    const reduced = window.matchMedia?.("(prefers-reduced-motion: reduce)").matches;
    let frame = 0;
    let last = 0;
    let count = 0;
    let windowStart = performance.now();
    const paint = (now: number) => {
      frame = requestAnimationFrame(paint);
      const state = useStudio.getState();
      if (state.api.backend !== "tauri" && !(program && state.programTransition) && now - last < 1000 / 31) return;
      last = now;
      const shown = program ? programSlide(state, now) : displaySlide(state, performance.now());
      if (!shown) {
        ctx.resetTransform();
        ctx.clearRect(0, 0, canvas.width, canvas.height);
        return;
      }
      const view = state.project.dual_canvas[vertical ? "portrait" : "landscape"];
      const ratio = readOnly ? 1 : window.devicePixelRatio || 1;
      const pw = Math.max(1, Math.round(width * ratio));
      const ph = Math.max(1, Math.round(height * ratio));
      if (canvas.width !== pw || canvas.height !== ph) {
        canvas.width = pw;
        canvas.height = ph;
      }
      ctx.setTransform(pw / view.width, 0, 0, ph / view.height, 0, 0);
      if (native) {
        ctx.clearRect(0, 0, view.width, view.height);
        const { stack } = resolveOverlays(state.project, shown.slide, state.subtitle, state.subtitleEnabled);
        const monitor = state.osMonitorStatus;
        const focus = monitor?.smartZoomFocus;
        const zoom = state.project.smart_zoom;
        const project = focus && zoom?.enabled ? { ...state.project, smart_zoom: {
          ...zoom, focus_x: focus[0], focus_y: focus[1], scale: monitor.smartZoomScale ?? zoom.scale,
        } } : state.project;
        drawOverlaysOnRendered(ctx, stack, project, vertical);
      } else if (state.api.backend === "tauri") {
        const image = images.current[vertical ? "portrait" : "landscape"];
        ctx.fillStyle = image?.bitmap instanceof HTMLCanvasElement ? "#000" : shown.slide.background;
        ctx.fillRect(0, 0, view.width, view.height);
        if (image) {
          ctx.drawImage(image.bitmap, 0, 0, view.width, view.height);
          const { stack } = resolveOverlays(
            state.project,
            shown.slide,
            state.subtitle,
            state.subtitleEnabled,
          );
          if (!image.masked && !("blend" in shown)) {
            const project = image.zoom ? { ...state.project, smart_zoom: image.zoom } : state.project;
            drawOverlaysOnRendered(ctx, stack, project, vertical);
          }
        }
      } else {
        composeProgram(ctx, {
          preview: !program,
          project: state.project,
          monitor: state.osMonitorStatus,
          slide: shown.slide,
          blend: !reduced && "blend" in shown ? shown.blend : undefined,
          keystroke: state.keystroke,
          subtitle: state.subtitle,
          subtitleEnabled: state.subtitleEnabled,
          vertical,
          time: reduced ? 0 : now,
        });
        count += 1;
        if (onFps && now - windowStart >= 1000) {
          onFps(Math.round((count * 1000) / (now - windowStart)));
          count = 0;
          windowStart = now;
        }
      }
    };
    frame = requestAnimationFrame(paint);
    return () => cancelAnimationFrame(frame);
  }, [vertical, width, height, images, onFps, program, native, canvasRef, readOnly]);
}

export function MonitorFeed({ program, label }: { program: boolean; label: string }) {
  const images = useRef<PreviewImages>({ landscape: null, portrait: null });
  const canvasRef = useRef<HTMLCanvasElement>(null);
  const { width, height } = useStudio((s) => s.project.dual_canvas.landscape);
  const scale = Math.min(1, 640 / width, 360 / height);
  const feed = useTauriPreview(images, false, program, true);
  useCanvasFeed(canvasRef, { program, width: width * scale, height: height * scale, images, readOnly: true });
  return (
    <>
      <canvas ref={canvasRef} role="img" aria-label={label} />
      {feed.error && <span role="status" className="multiview-feed-error" title={feed.error}>映像を再取得中</span>}
    </>
  );
}

function CanvasView({
  native,
  vertical,
  width,
  height,
  images,
  onFps,
  pane,
}: {
  native: boolean;
  pane?: "PREVIEW" | "PROGRAM";
  vertical: boolean;
  width: number;
  height: number;
  images: React.RefObject<PreviewImages>;
  onFps?: (fps: number) => void;
}) {
  const program = pane === "PROGRAM";
  const canvasRef = useRef<HTMLCanvasElement>(null);
  const project = useStudio((s) => s.project);
  const slide = useStudio((s) => program ? s.studioMode.programSlide : currentSlide(s));
  const selectedId = useStudio((s) => program ? null : s.selectedLayerId);
  const transition = useStudio((s) => program ? null : s.transition);
  const subtitle = useStudio((s) => s.subtitle);
  const subtitleEnabled = useStudio((s) => s.subtitleEnabled);
  const viewMode = useStudio((s) => s.viewMode);
  const [guides, setGuides] = useState<{ x: number | null; y: number | null }>({ x: null, y: null });
  const [settled, setSettled] = useState(true);
  const [menu, setMenu] = useState<(MenuAnchor & { layerId: string; slideId: string }) | null>(null);
  const closeMenu = useCallback(() => setMenu(null), []);
  const drag = useRef<Drag | null>(null);
  const { spec, scale, offsetX, offsetY } = viewTransform(project, vertical);
  const css = width / spec.width;
  const label = vertical ? "縦 9:16" : "横 16:9";
  const selected = slide?.layers.find((layer) => layer.id === selectedId);
  const menuLayers = !program && menu && slide && menu.slideId === slide.id
    ? sortByZ(slide.layers).reverse()
    : [];
  const menuIndex = menu ? menuLayers.findIndex((layer) => layer.id === menu.layerId) : -1;
  const menuLayer = menuLayers[menuIndex];

  useEffect(() => {
    if (menu && !menuLayer) closeMenu();
  }, [menu, menuLayer, closeMenu]);

  useEffect(() => {
    if (!transition || slide?.transition.kind === "cut") {
      setSettled(true);
      return;
    }
    setSettled(false);
    const duration = slide?.transition.duration_ms ?? 0;
    const remaining = duration - (performance.now() - transition.startedAt);
    const timer = setTimeout(() => setSettled(true), Math.max(0, remaining));
    return () => clearTimeout(timer);
  }, [transition, slide?.transition.duration_ms, slide?.transition.kind]);

  useCanvasFeed(canvasRef, { native, vertical, program, width, height, images, onFps });

  const overlays = useMemo(
    () => (slide ? resolveOverlays(project, slide, subtitle, subtitleEnabled).overlays : []),
    [project, slide, subtitle, subtitleEnabled],
  );

  const toProject = (event: MouseEvent<HTMLDivElement>) => {
    const box = event.currentTarget.getBoundingClientRect();
    return {
      x: ((event.clientX - box.left) / css - offsetX) / scale,
      y: ((event.clientY - box.top) / css - offsetY) / scale,
    };
  };

  const onContextMenu = (event: MouseEvent<HTMLDivElement>) => {
    if (drag.current) {
      event.preventDefault();
      return;
    }
    if (!slide) return;
    const hit = hitTest(slide.layers, toProject(event));
    const target = hit ?? selected;
    if (!target) return;
    event.preventDefault();
    if (target.id !== selectedId) useStudio.getState().selectLayer(target.id);
    setMenu({
      x: event.clientX,
      y: event.clientY,
      returnFocusTo: event.currentTarget,
      layerId: target.id,
      slideId: slide.id,
    });
  };

  const onPointerDown = (event: PointerEvent<HTMLDivElement>) => {
    if (event.button !== 0 || !slide || drag.current) return;
    if (event.ctrlKey && /Mac|iPhone|iPad|iPod/i.test(navigator.platform || "")) return;
    const point = toProject(event);
    const handle = (event.target as HTMLElement).dataset.handle as DragMode | undefined;
    const layer = handle
      ? slide.layers.find((l) => l.id === selectedId)
      : hitTest(slide.layers, point);
    useStudio.getState().selectLayer(layer?.id ?? null);
    event.currentTarget.focus();
    if (!layer || layer.transform.locked) return;
    const { x, y, width: w, height: h, crop } = layer.transform;
    const origin = { x, y, width: w, height: h };
    drag.current = {
      mode: handle ?? "move",
      layerId: layer.id,
      startSlideId: useStudio.getState().currentSlideId,
      group: Symbol(),
      pointerId: event.pointerId,
      start: point,
      point,
      origin,
      originCrop: crop,
      hasCrop: Object.values(crop).some((side) => side !== 0),
      canCrop: !isPrivacyLayer(layer),
      rect: origin,
      moved: false,
      cropping: false,
      snapping: true,
    };
    event.currentTarget.setPointerCapture?.(event.pointerId);
  };

  const updateDrag = (current: Drag, point: Drag["point"], modifiers: Modifiers) => {
    // 開始後にスライドが切り替わった(遷移再生など)ら、同じ ID の別スライドの層を上書きしないよう中止する
    if (useStudio.getState().currentSlideId !== current.startSlideId) {
      drag.current = null;
      setGuides({ x: null, y: null });
      return;
    }
    current.point = point;
    const dx = point.x - current.start.x;
    const dy = point.y - current.start.y;
    if (!current.moved && Math.hypot(dx, dy) * scale * css < 3) return;
    current.moved = true;
    current.snapping = !(modifiers.ctrlKey || modifiers.metaKey);
    current.cropping = false;
    const threshold = current.snapping ? SNAP_THRESHOLD : 0;
    let preview: Rect & { crop?: CropRect };
    if (current.mode === "move") {
      const moved = { ...current.origin, x: current.origin.x + dx, y: current.origin.y + dy };
      const visible = visibleRect({ ...moved, crop: current.originCrop });
      const snapped = snapRectToCanvas(
        visible,
        project.canvas_width,
        project.canvas_height,
        threshold,
      );
      setGuides({ x: snapped.guide_x, y: snapped.guide_y });
      preview = {
        ...moved,
        x: moved.x + (snapped.x - visible.x),
        y: moved.y + (snapped.y - visible.y),
      };
      current.rect = current.hasCrop ? preview : moved;
    } else if (modifiers.altKey && current.canCrop) {
      current.cropping = true;
      preview = {
        ...current.origin,
        crop: cropByDrag(current.origin, current.originCrop, current.mode, dx, dy),
      };
      setGuides({ x: null, y: null });
    } else {
      const resized = resizeRect(
        visibleRect({ ...current.origin, crop: current.originCrop }),
        current.mode,
        dx,
        dy,
        project.canvas_width,
        project.canvas_height,
        threshold,
        !modifiers.shiftKey,
      );
      const full = visibleRectToFullRect(resized.rect, current.originCrop);
      setGuides({ x: full ? resized.guide_x : null, y: full ? resized.guide_y : null });
      current.rect = full ?? current.origin;
      preview = { ...current.rect, crop: current.originCrop };
    }
    useStudio
      .getState()
      .patchLayer(current.layerId, (l) => ({ ...l, transform: { ...l.transform, ...preview } }), undefined, current.group);
  };

  const onPointerMove = (event: PointerEvent<HTMLDivElement>) => {
    const current = drag.current;
    if (current?.pointerId === event.pointerId) updateDrag(current, toProject(event), event);
  };

  const onModifierKey = (event: KeyboardEvent) => {
    if (!["Alt", "Shift", "Control", "Meta"].includes(event.key)) return false;
    const current = drag.current;
    if (current?.moved) updateDrag(current, current.point, event);
    return true;
  };

  const endDrag = (event: PointerEvent<HTMLDivElement>) => {
    const current = drag.current;
    if (!current || current.pointerId !== event.pointerId) return;
    drag.current = null;
    setGuides({ x: null, y: null });
    if (!current.moved || current.cropping) return;
    if (useStudio.getState().currentSlideId !== current.startSlideId) return;
    void useStudio
      .getState()
      .commitRect(current.layerId, current.rect, current.mode === "move" && current.snapping && !current.hasCrop, current.group);
  };

  const onKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    if (onModifierKey(event)) return;
    const layer = selected;
    if (!slide || !layer) return;
    if (event.key === "ContextMenu" || (event.shiftKey && event.key === "F10")) {
      event.preventDefault();
      const canvas = event.currentTarget.getBoundingClientRect();
      const center = selection ? box(selection) : { left: 0, top: 0, width: canvas.width, height: canvas.height };
      setMenu({
        x: canvas.left + center.left + center.width / 2,
        y: canvas.top + center.top + center.height / 2,
        returnFocusTo: event.currentTarget,
        layerId: layer.id,
        slideId: slide.id,
      });
      return;
    }
    const state = useStudio.getState();
    if (event.key === "Escape") return state.selectLayer(null);
    if (layer.transform.locked) return;
    if (event.key === "Delete" || event.key === "Backspace") {
      event.preventDefault();
      return void state.deleteLayer(layer.id);
    }
    const step = event.shiftKey ? 10 : 1;
    const delta: Record<string, [number, number]> = {
      ArrowLeft: [-step, 0],
      ArrowRight: [step, 0],
      ArrowUp: [0, -step],
      ArrowDown: [0, step],
    };
    const move = delta[event.key];
    if (!move) return;
    event.preventDefault();
    state.patchLayer(layer.id, (l) => ({
      ...l,
      transform: { ...l.transform, x: l.transform.x + move[0], y: l.transform.y + move[1] },
    }));
  };

  const bounds = selected?.transform.visible && settled ? visibleRect(selected.transform) : null;
  const selection = bounds && bounds.width > 0 && bounds.height > 0 ? bounds : null;
  const box = (rect: Rect) => ({
    left: (offsetX + rect.x * scale) * css,
    top: (offsetY + rect.y * scale) * css,
    width: rect.width * scale * css,
    height: rect.height * scale * css,
  });
  // デュアル時は横キャンバス上に縦の切り抜き範囲を示す
  const portraitCrop = (() => {
    if (program || vertical || viewMode !== "dual" || !project.dual_canvas.auto_reframe) return null;
    const p = viewTransform(project, true);
    return box({
      x: -p.offsetX / p.scale,
      y: -p.offsetY / p.scale,
      width: p.spec.width / p.scale,
      height: p.spec.height / p.scale,
    });
  })();

  return (
    <figure className="m-0 flex flex-col items-center gap-1.5">
      <figcaption className="flex w-full justify-between text-[11px] text-muted">
        {pane ? (
          <span className={`rounded-sm px-1.5 font-bold tracking-wider ${program ? "bg-rec/20 text-live" : "bg-select/15 text-select"}`}>
            {pane}
          </span>
        ) : <span className="font-semibold text-ink">{label}</span>}
        <span className="num">
          {spec.width}×{spec.height}
        </span>
      </figcaption>
      <div
        data-surface-pane=""
        data-vertical={vertical}
        data-program={program}
        className={`relative overflow-hidden ${native ? "native-pane" : "bg-black"} outline select-none ${program
          ? "outline-rec"
          : pane ? "touch-none outline-select" : "touch-none outline-line-strong"}`}
        style={{ width, height }}
        {...(program ? {
          role: "img",
          "aria-label": `PROGRAM ${slide?.name ?? ""} ${label}`,
        } : {
          role: "application",
          "aria-label": `${pane ? "PREVIEW " : ""}${label} キャンバス。矢印キーで選択ソースを移動、Delete で削除`,
          "aria-haspopup": "menu",
          "aria-expanded": !!menuLayer,
          tabIndex: 0,
          onContextMenu,
          onPointerDown,
          onPointerMove,
          onPointerUp: endDrag,
          onPointerCancel: endDrag,
          onKeyDown,
          onKeyUp: onModifierKey,
        })}
      >
        <canvas ref={canvasRef} aria-hidden="true" className="pointer-events-none size-full" />
        {portraitCrop && (
          <div
            className="pointer-events-none absolute border-x border-dashed border-white/45"
            style={portraitCrop}
          />
        )}
        {guides.x !== null && (
          <div
            className="pointer-events-none absolute inset-y-0 w-px bg-live"
            style={{ left: (offsetX + guides.x * scale) * css }}
          />
        )}
        {guides.y !== null && (
          <div
            className="pointer-events-none absolute inset-x-0 h-px bg-live"
            style={{ top: (offsetY + guides.y * scale) * css }}
          />
        )}
        {selected && selection && (
          <div
            className="pointer-events-none absolute"
            style={box(selection)}
            data-testid="selection-box"
            aria-hidden="true"
          >
            {cropEdges.map(([edge, border]) => (
              <span
                key={edge}
                data-selection-edge={edge}
                className={`absolute inset-0 ${border} ${selected.transform.crop[edge] > 0
                  ? "border-rcd border-dashed"
                  : "border-select border-solid"}`}
              />
            ))}
            {!selected.transform.locked &&
              Object.entries(handles).map(([handle, position]) => (
                <span
                  key={handle}
                  data-handle={handle}
                  className={`pointer-events-auto absolute size-2.5 -translate-1/2 rounded-[2px] border border-select bg-ink before:absolute before:-inset-2 before:content-[''] ${position}`}
                />
              ))}
          </div>
        )}
      </div>
      {menu && menuLayer && (
        <LayerContextMenu
          layer={menuLayer}
          anchor={menu}
          {...layerMoveFlags(menuLayers, menuIndex)}
          onClose={closeMenu}
          onDelete={() => {
            closeMenu();
            void useStudio.getState().deleteLayer(menuLayer.id);
            menu.returnFocusTo.focus({ preventScroll: true });
          }}
        />
      )}
      <ul className="sr-only" aria-label={`${pane ? pane + " " : ""}${label} のオーバーレイ`}>
        {overlays.map((overlay) => (
          <li key={overlay.key}>
            {overlay.type === "comment"
              ? `ピン留めコメント ${overlay.comment.author}: ${overlay.comment.message}`
              : `字幕 ${overlay.text}${overlay.translation ? ` / ${overlay.translation}` : ""}`}
          </li>
        ))}
      </ul>
    </figure>
  );
}

const CAPTION = 24;
const GAP = 16;

export function CanvasStage() {
  const stageRef = useRef<HTMLDivElement>(null);
  const images = useRef<PreviewImages>({ landscape: null, portrait: null });
  const [size, setSize] = useState({ width: 720, height: 420 });
  const [browserFps, setBrowserFps] = useState(0);
  const viewMode = useStudio((s) => s.viewMode);
  const project = useStudio((s) => s.project);
  const slide = useStudio((s) => currentSlide(s));
  const backend = useStudio((s) => s.api.backend);
  const subtitle = useStudio((s) => s.subtitle);
  const subtitleEnabled = useStudio((s) => s.subtitleEnabled);
  const surface = usePreviewSurface(stageRef);
  const preview = useTauriPreview(images, surface.pause);
  const programImages = useRef<PreviewImages>({ landscape: null, portrait: null });
  const monitor = useTauriPreview(programImages, surface.pause, true);
  const studio = useStudio((s) => s.studioMode.enabled);
  const take = useStudio((s) => s.programTransition);
  const busy = useStudio((s) => s.pending.studio || s.pending.project);
  const send = useStudio((s) => s.transitionToProgram);
  const swap = useStudio((s) => s.swapAfterTransition);
  const setSwap = useStudio((s) => s.setSwapAfterTransition);
  const mode = useStudio((s) => s.studioMode);
  const status = useMemo(() => studioStatus(slide, mode), [slide, mode]);
  const stripRef = useRef<HTMLDivElement>(null);
  const [stripHeight, setStripHeight] = useState(104);
  const stacked = studio && size.width < 640;
  const vertical = viewMode === "portrait";
  const spec = project.dual_canvas[vertical ? "portrait" : "landscape"];
  const aspect = spec.width / spec.height;
  const paneWidth = stacked ? size.width - 4 : (size.width - 144 - GAP * 2) / 2;
  useEffect(() => {
    const strip = stripRef.current;
    if (!stacked || !strip || typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(() => setStripHeight(strip.offsetHeight));
    observer.observe(strip);
    return () => observer.disconnect();
  }, [stacked]);
  const paneHeight = stacked ? (size.height - stripHeight - GAP * 2) / 2 : size.height;
  const height = Math.max(1, Math.floor(Math.min(paneHeight - CAPTION, paneWidth / aspect)));
  const dimensions = { vertical, height, width: Math.round(height * aspect) };

  useEffect(() => {
    const node = stageRef.current;
    if (!node || typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(([entry]) => {
      if (entry) setSize({ width: entry.contentRect.width, height: entry.contentRect.height });
    });
    observer.observe(node);
    return () => observer.disconnect();
  }, []);

  const views = viewMode === "dual" ? [false, true] : [viewMode === "portrait"];
  const aspects = views.map((vertical) => {
    const spec = project.dual_canvas[vertical ? "portrait" : "landscape"];
    return spec.width / spec.height;
  });
  const totalAspect = aspects.reduce((sum, a) => sum + a, 0);
  const viewHeight = Math.max(
    120,
    Math.floor(
      Math.min(size.height - CAPTION, (size.width - GAP * (views.length - 1)) / totalAspect),
    ),
  );

  const bitmapWarning = useMemo(() => {
    if (backend !== "tauri" || !slide) return false;
    const { overlays } = resolveOverlays(project, slide, subtitle, subtitleEnabled);
    return (
      overlays.some((o) =>
        needsNonAsciiGlyphs(
          o.type === "comment" ? o.comment.author + o.comment.message : (o.translation ?? o.text),
        ),
      )
    );
  }, [backend, project, slide, subtitle, subtitleEnabled]);

  const fps = surface.native ? surface.fps : backend === "tauri" ? preview.fps : browserFps;
  return (
    <section aria-label="キャンバス" className="flex min-h-0 min-w-0 flex-1 flex-col">
      <div
        ref={stageRef}
        className={`m-3 flex flex-1 items-center justify-center ${stacked
          ? "min-h-80 flex-col max-[1023px]:min-h-[440px]"
          : studio ? "min-h-64" : "min-h-56"} ${studio ? "overflow-auto" : "overflow-hidden"}`}
        style={{ gap: GAP }}
      >
        {studio ? (
          <>
            <CanvasView native={surface.native} pane="PREVIEW" {...dimensions} images={images} onFps={setBrowserFps} />
            <div
              ref={stripRef}
              role="group"
              aria-label="番組出力の切り替え"
              className={`flex shrink-0 items-center justify-center gap-2 ${stacked ? "w-full flex-wrap" : "w-36 flex-col"}`}
            >
              <button
                type="button"
                className="btn btn-primary min-h-11 min-w-20 self-stretch"
                disabled={!slide || busy}
                onClick={() => void send({ swap })}
              >
                <ArrowRightLeft size={16} aria-hidden="true" />送出
              </button>
              <button
                type="button"
                className="btn min-h-11 self-stretch"
                disabled={!slide || busy}
                onClick={() => void send({ duration_ms: 0, swap })}
              >
                カット <span className="num text-xs text-muted">0ms</span>
              </button>
              <button
                type="button"
                className="btn min-h-11 self-stretch"
                disabled={!slide || busy}
                onClick={() => void send({ ...QUICK_FADE, swap })}
              >
                フェード <span className="num text-xs text-muted">300ms</span>
              </button>
              <label className="flex min-h-11 cursor-pointer items-center gap-1.5 whitespace-nowrap text-xs">
                <input type="checkbox" checked={swap} onChange={(event) => setSwap(event.currentTarget.checked)} />
                送出後に入れ替え
              </label>
              {status && (
                <span role="status" aria-live="polite"
                  className={`whitespace-nowrap rounded-full border border-line px-2 py-0.5 text-xs ${status === "未送出の変更あり" ? "text-warn" : "text-ink"}`}>
                  {status}
                </span>
              )}
              <span role="status" className="num whitespace-nowrap text-xs text-muted">
                {take ? "送出中 " : ""}{take?.timing.duration_ms ?? slide?.transition.duration_ms ?? 0}ms
              </span>
            </div>
            <CanvasView native={surface.native} pane="PROGRAM" {...dimensions} images={programImages} />
          </>
        ) : views.map((vertical, index) => (
          <CanvasView
            native={surface.native}
            key={vertical ? "portrait" : "landscape"}
            vertical={vertical}
            height={viewHeight}
            width={Math.round(viewHeight * aspects[index]!)}
            images={images}
            onFps={index === 0 ? setBrowserFps : undefined}
          />
        ))}
      </div>
      {studio && monitor.error && (
        <p role="alert" className="border-t border-line px-3 py-1 text-rec">
          PROGRAM 映像を取得できません。2 秒ごとに再試行します: {monitor.error}
        </p>
      )}
      {preview.error && (
        <p role="alert" className="border-t border-line px-3 py-1 text-rec">
          プレビューを取得できません。2 秒ごとに再試行します: {preview.error}
        </p>
      )}
      {bitmapWarning && (
        <p role="status" className="border-t border-line px-3 py-1 text-warn">
          字幕やコメントの一部の文字は、配信・録画で代替表示される場合があります。
        </p>
      )}
      <dl className="num flex flex-wrap items-center gap-x-4 border-t border-line px-3 py-1 text-[11px] text-muted [&_dd]:inline [&_dd]:text-ink [&_dt]:mr-1 [&_dt]:inline">
        <div>
          <dt>プレビュー</dt>
          <dd>{fps} fps</dd>
        </div>
        {backend === "browser" && (
          <div className="font-sans text-warn">ブラウザ版: 録画と配信はシミュレーション</div>
        )}
      </dl>
    </section>
  );
}
