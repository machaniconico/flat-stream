import { fireEvent, render, screen } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { CanvasStage } from "../components/CanvasStage";
import { createBrowserApi } from "../lib/browserEngine";
import { cropByDrag, hitTest, MIN_LAYER_SIZE, resizeRect, visibleRect, visibleRectToFullRect } from "../lib/interaction";
import { defaultTransform, PRIVACY_GROUP } from "../lib/scene";
import type { Layer, Transform } from "../lib/types";
import { currentSlide, flushWrites, resetStudio, useStudio } from "../store/studio";

const origin = { x: 100, y: 100, width: 400, height: 200 };
const emptyCrop = defaultTransform().crop;

describe("cropByDrag", () => {
  it.each([
    ["nw", 40, 40, { left: 0.1, top: 0.2 }],
    ["n", 40, 40, { top: 0.2 }],
    ["ne", -40, 40, { right: 0.1, top: 0.2 }],
    ["e", -40, 40, { right: 0.1 }],
    ["se", -40, -40, { right: 0.1, bottom: 0.2 }],
    ["s", 40, -40, { bottom: 0.2 }],
    ["sw", 40, -40, { left: 0.1, bottom: 0.2 }],
    ["w", 40, 40, { left: 0.1 }],
  ] as const)("crops the sides touched by %s", (handle, dx, dy, expected) => {
    expect(cropByDrag(origin, emptyCrop, handle, dx, dy)).toEqual({ ...emptyCrop, ...expected });
    expect(emptyCrop).toEqual({ left: 0, top: 0, right: 0, bottom: 0 });
  });

  it("clamps inward drags to the minimum visible size and outward drags to zero", () => {
    const original = { left: 0.1, top: 0.25, right: 0.25, bottom: 0.25 };
    const crop = cropByDrag(origin, original, "nw", 1000, 1000);
    expect(crop).toMatchObject({ right: 0.25, bottom: 0.25 });
    expect(visibleRect({ ...origin, crop }).width).toBeCloseTo(MIN_LAYER_SIZE);
    expect(visibleRect({ ...origin, crop }).height).toBeCloseTo(MIN_LAYER_SIZE);
    expect(cropByDrag(origin, original, "se", 1000, 1000)).toEqual({
      ...emptyCrop, left: 0.1, top: 0.25,
    });
    expect(original).toEqual({ left: 0.1, top: 0.25, right: 0.25, bottom: 0.25 });
  });

  it("keeps the minimum visible size on large layers", () => {
    const large = { ...origin, width: 8000, height: 8000 };
    const crop = cropByDrag(large, emptyCrop, "se", -8000, -8000);
    const visible = visibleRect({ ...large, crop });
    expect(visible.width).toBeCloseTo(MIN_LAYER_SIZE);
    expect(visible.height).toBeCloseTo(MIN_LAYER_SIZE);
  });

  it("handles nonpositive dimensions", () => {
    expect(cropByDrag({ ...origin, width: 0, height: -10 }, emptyCrop, "nw", 40, 40)).toEqual(emptyCrop);
    expect(cropByDrag({ ...origin, width: 0 }, emptyCrop, "nw", 40, 40)).toEqual({ ...emptyCrop, top: 0.2 });
  });

  it.each([[400, 200], [30, 40]])("preserves existing crop when dragging south on a %i × %i layer", (width, height) => {
    const rect = { ...origin, width, height };
    const crop = { left: 0.2, top: 0.85, right: 0.15, bottom: 0.1 };
    expect(cropByDrag(rect, crop, "s", 0, -20)).toEqual(crop);
    expect(cropByDrag(rect, crop, "s", 0, height)).toEqual({ ...crop, bottom: 0 });
  });
});

describe("resizeRect", () => {
  it.each([
    ["nw", -100, 0, { x: 0, y: 50, width: 500, height: 250 }],
    ["ne", 100, 0, { x: 100, y: 50, width: 500, height: 250 }],
    ["sw", -100, 0, { x: 0, y: 100, width: 500, height: 250 }],
    ["se", 100, 0, { x: 100, y: 100, width: 500, height: 250 }],
    ["n", 100, -50, { x: 50, y: 50, width: 500, height: 250 }],
    ["s", 100, 50, { x: 50, y: 100, width: 500, height: 250 }],
    ["e", 100, 50, { x: 100, y: 75, width: 500, height: 250 }],
    ["w", -100, 50, { x: 0, y: 75, width: 500, height: 250 }],
  ] as const)("anchors the opposite corner or edge center for %s", (handle, dx, dy, expected) => {
    expect(resizeRect(origin, handle, dx, dy, 1920, 1080, 0, true).rect).toEqual(expected);
  });

  it("defaults to free resize and changes only the dragged axes", () => {
    expect(resizeRect(origin, "se", 90, 15, 1920, 1080, 0).rect).toEqual({ ...origin, width: 490, height: 215 });
    expect(resizeRect(origin, "n", 90, 15, 1920, 1080, 0, false).rect).toEqual({ ...origin, y: 115, height: 185 });
    expect(resizeRect(origin, "w", 90, 15, 1920, 1080, 0, false).rect).toEqual({ ...origin, x: 190, width: 310 });
  });

  it("snaps without distorting the aspect ratio or reporting a conflicting guide", () => {
    expect(resizeRect(origin, "se", 94, 47, 1200, 720, 14, true)).toEqual({
      rect: { ...origin, width: 500, height: 250 }, guide_x: 600, guide_y: null,
    });
    expect(resizeRect(origin, "se", 94, 47, 1200, 700, 14, true)).toEqual({
      rect: { ...origin, width: 500, height: 250 }, guide_x: 600, guide_y: 350,
    });
    expect(resizeRect(origin, "e", 94, 90, 1200, 700, 14, true)).toEqual({
      rect: { ...origin, y: 75, width: 500, height: 250 }, guide_x: 600, guide_y: null,
    });
  });

  it("honors the minimum on both axes when shrinking across the anchor", () => {
    expect(resizeRect(origin, "nw", 900, 900, 1920, 1080, 0, true).rect).toEqual({
      x: 420, y: 260, width: MIN_LAYER_SIZE * 2, height: MIN_LAYER_SIZE,
    });
    expect(resizeRect(origin, "e", -365, 0, 270, 1080, 14)).toEqual({
      rect: { ...origin, width: MIN_LAYER_SIZE }, guide_x: null, guide_y: null,
    });
  });

  it("clamps an inward aspect-locked resize of a 1920 × 20 layer at its starting size", () => {
    const thin = { ...origin, width: 1920, height: 20 };
    expect(resizeRect(thin, "e", -960, 0, 1920, 1080, 0, true).rect).toEqual(thin);
  });
});

it("uses the visible portion for hit testing, including overlap and fully cropped layers", () => {
  const back: Layer = {
    id: "back",
    name: "Back",
    group_id: null,
    kind: { kind: "screen", source_id: "screen" },
    transform: defaultTransform(origin),
  };
  const front = {
    ...back, id: "front",
    transform: defaultTransform({ ...origin, z_index: 1, crop: { left: 0.25, top: 0.25, right: 0.25, bottom: 0.25 } }),
  };
  expect(visibleRect(front.transform)).toEqual({ x: 200, y: 150, width: 200, height: 100 });
  for (const point of [{ x: 199, y: 160 }, { x: 401, y: 160 }, { x: 250, y: 149 }, { x: 250, y: 251 }]) {
    expect(hitTest([back, front], point)).toBe(back);
  }
  expect(hitTest([back, front], { x: 200, y: 150 })).toBe(front);
  front.transform.crop.right = 0.75;
  expect(hitTest([front], { x: 200, y: 150 })).toBeUndefined();
});

type PointerAction = "pointerDown" | "pointerMove" | "pointerUp";
type Modifiers = Pick<MouseEventInit, "altKey" | "shiftKey" | "ctrlKey" | "metaKey">;

async function setupCanvas(patch: Partial<Transform> = {}, privacy = false) {
  const api = createBrowserApi();
  await api.applyPreset("game_stream");
  const { slides } = await api.getProject();
  const slide = slides[0]!;
  const camera = slide.layers.find(({ id }) => id === "camera")!;
  await api.updateLayer(slide.id, {
    ...camera,
    ...(privacy && { group_id: PRIVACY_GROUP }),
    transform: defaultTransform({ ...origin, ...patch }),
  });
  await resetStudio(api);
  useStudio.getState().selectLayer(camera.id);
  render(<CanvasStage />);
  const canvas = screen.getByRole("application");
  const scale = parseFloat(canvas.style.width) / useStudio.getState().project.canvas_width;
  const transform = () => currentSlide(useStudio.getState())!.layers.find(({ id }) => id === camera.id)!.transform;
  const handle = (name: string) => canvas.querySelector<HTMLElement>(`[data-handle="${name}"]`)!;
  const pointer = (action: PointerAction, x: number, y: number, modifiers: Modifiers = {}, target = canvas) => {
    fireEvent[action](target, { button: 0, pointerId: 1, clientX: x * scale, clientY: y * scale, ...modifiers });
  };
  return { api, canvas, handle, pointer, transform, scale };
}

describe("CanvasStage pointer interactions", () => {
  it.each([
    ["width", { ...emptyCrop, left: 0.7, right: 0.3 }],
    ["height", { ...emptyCrop, top: 0.7, bottom: 0.3 }],
  ] as const)("hides selection and prevents resizing when rounding leaves a tiny %s", async (dimension, crop) => {
    const { canvas, transform } = await setupCanvas({ crop });
    const visible = visibleRect(transform());
    expect(visible[dimension]).toBe(0);
    expect(visibleRectToFullRect(visible, crop)).toBeNull();
    expect(transform()).toMatchObject({ ...origin, crop });
    expect(screen.queryByTestId("selection-box")).toBeNull();
    expect(canvas.querySelector("[data-handle]")).toBeNull();
  });

  it("places eight handles on the visible bounds and styles each selection edge independently", async () => {
    const { canvas, handle, pointer, transform, scale, api } = await setupCanvas();
    const selection = screen.getByTestId("selection-box");
    const edges = (edge: string) => selection.querySelector(`[data-selection-edge="${edge}"]`);
    expect(Array.from(canvas.querySelectorAll<HTMLElement>("[data-handle]"), ({ dataset }) => dataset.handle))
      .toEqual(["nw", "n", "ne", "e", "se", "s", "sw", "w"]);
    expect(handle("n")).toHaveClass("left-1/2", "top-0", "cursor-ns-resize");
    expect(handle("e")).toHaveClass("left-full", "top-1/2", "cursor-ew-resize");

    pointer("pointerDown", 100, 100, { altKey: true }, handle("nw"));
    pointer("pointerMove", 180, 140, { altKey: true });
    pointer("pointerUp", 180, 140, { altKey: true });
    expect(transform()).toMatchObject(origin);
    expect(transform().crop.left).toBeCloseTo(0.2);
    expect(transform().crop.top).toBeCloseTo(0.2);
    expect(parseFloat(selection.style.left)).toBeCloseTo(180 * scale);
    expect(parseFloat(selection.style.top)).toBeCloseTo(140 * scale);
    expect(parseFloat(selection.style.width)).toBeCloseTo(320 * scale);
    expect(parseFloat(selection.style.height)).toBeCloseTo(160 * scale);
    expect(edges("left")).toHaveClass("border-l", "border-rcd", "border-dashed");
    expect(edges("top")).toHaveClass("border-t", "border-rcd", "border-dashed");
    expect(edges("right")).toHaveClass("border-r", "border-select", "border-solid");
    expect(edges("bottom")).toHaveClass("border-b", "border-select", "border-solid");
    await flushWrites();
    const saved = (await api.getProject()).slides[0]!.layers.find(({ id }) => id === "camera")!;
    expect(saved.transform).toEqual(transform());
  });

  it("switches among aspect resize, crop, and Shift stretch from the same origin", async () => {
    const crop = { ...emptyCrop, left: 0.1 };
    const resizedWidth = origin.width - 46 / (1 - crop.left);
    const { canvas, handle, pointer, transform } = await setupCanvas({ crop });
    pointer("pointerDown", 500, 300, {}, handle("se"));
    pointer("pointerMove", 454, 288);
    expect(transform().width).toBeCloseTo(resizedWidth);
    expect(transform().height).toBeCloseTo(resizedWidth / 2);

    pointer("pointerMove", 454, 288, { altKey: true });
    expect(transform()).toMatchObject(origin);
    expect(transform().crop.right).toBeCloseTo(46 / 400);
    expect(transform().crop.bottom).toBeCloseTo(12 / 200);
    expect(canvas.querySelector(".bg-live")).toBeNull();

    fireEvent.keyUp(canvas, { key: "Alt", shiftKey: true });
    expect(transform().width).toBeCloseTo(resizedWidth);
    expect(transform().height).toBeCloseTo(188);
    expect(transform().crop).toEqual(crop);

    fireEvent.keyUp(canvas, { key: "Shift" });
    expect(transform().height).toBeCloseTo(resizedWidth / 2);
    pointer("pointerUp", 454, 288);
    expect(transform().width).toBeCloseTo(resizedWidth);
  });

  it("anchors the cropped visible edge and tracks the resize pointer until the visible minimum", async () => {
    const { handle, pointer, transform } = await setupCanvas({ crop: { ...emptyCrop, left: 0.5 } });
    pointer("pointerDown", 500, 200, {}, handle("e"));
    pointer("pointerMove", 560, 200);
    const expanded = visibleRect(transform());
    expect(expanded.x).toBeCloseTo(300);
    expect(expanded.x + expanded.width).toBeCloseTo(560);

    pointer("pointerMove", 320, 200);
    pointer("pointerUp", 320, 200);
    const contracted = visibleRect(transform());
    expect(contracted.x).toBeCloseTo(300);
    expect(contracted.width).toBeCloseTo(MIN_LAYER_SIZE);
  });

  it("snaps a cropped move at its visible edge and commits without backend snapping", async () => {
    const crop = { ...emptyCrop, left: 0.4 };
    const { api, canvas, pointer, transform } = await setupCanvas({ crop });
    const snap = vi.spyOn(api, "snapLayerRect");
    const commit = vi.spyOn(useStudio.getState(), "commitRect");
    try {
      pointer("pointerDown", 350, 190);
      pointer("pointerMove", 94, 190);
      expect(visibleRect(transform()).x).toBeCloseTo(0);
      expect(canvas.querySelector(".bg-live")).toHaveStyle({ left: "0px" });

      pointer("pointerUp", 94, 190);
      expect(commit).toHaveBeenCalledWith("camera", { ...origin, x: -160 }, false, expect.any(Symbol));
      expect(snap).not.toHaveBeenCalled();
      await flushWrites();
      const saved = (await api.getProject()).slides[0]!.layers.find(({ id }) => id === "camera")!;
      expect(visibleRect(saved.transform).x).toBeCloseTo(0);
    } finally {
      commit.mockRestore();
    }
  });

  it.each(["ctrlKey", "metaKey"] as const)("%s bypasses snapping when moving and resizing", async (modifier) => {
    const { api, canvas, handle, pointer, transform } = await setupCanvas();
    const snap = vi.spyOn(api, "snapLayerRect");
    pointer("pointerDown", 200, 200);
    pointer("pointerMove", 104, 200, { altKey: true });
    expect(transform().x).toBeCloseTo(0);
    expect(canvas.querySelector(".bg-live")).toBeInTheDocument();
    pointer("pointerMove", 104, 200, { [modifier]: true });
    expect(transform().x).toBeCloseTo(4);
    expect(canvas.querySelector(".bg-live")).toBeNull();
    pointer("pointerUp", 104, 200, { [modifier]: true });
    expect(snap).not.toHaveBeenCalled();
    expect(transform().x).toBeCloseTo(4);

    pointer("pointerDown", 404, 200, {}, handle("e"));
    pointer("pointerMove", 954, 200);
    expect(transform().x + transform().width).toBeCloseTo(960);
    expect(canvas.querySelector(".bg-live")).toBeInTheDocument();
    pointer("pointerMove", 954, 200, { [modifier]: true });
    expect(transform().x + transform().width).toBeCloseTo(954);
    expect(canvas.querySelector(".bg-live")).toBeNull();
    pointer("pointerUp", 954, 200, { [modifier]: true });
    expect(transform().x + transform().width).toBeCloseTo(954);
  });

  it("keeps Alt as a normal resize on a privacy layer", async () => {
    const { canvas, handle, pointer, transform } = await setupCanvas({}, true);
    pointer("pointerDown", 500, 200, { altKey: true }, handle("e"));
    pointer("pointerMove", 580, 200, { altKey: true });
    pointer("pointerUp", 580, 200, { altKey: true });
    expect(transform().width).toBeCloseTo(480);
    expect(transform().height).toBeCloseTo(240);
    expect(transform().crop).toEqual(emptyCrop);
    expect(canvas.querySelector(".border-rcd")).toBeNull();
  });

  it("preserves the final crop when ending a gesture that began with a resize", async () => {
    const { handle, pointer, transform } = await setupCanvas();
    pointer("pointerDown", 500, 200, {}, handle("e"));
    pointer("pointerMove", 540, 200);
    expect(transform().width).toBeCloseTo(440);
    pointer("pointerMove", 452, 200, { altKey: true });
    pointer("pointerUp", 452, 200, { altKey: true });
    expect(transform()).toMatchObject(origin);
    expect(transform().crop.right).toBeCloseTo(0.12);
  });
});
