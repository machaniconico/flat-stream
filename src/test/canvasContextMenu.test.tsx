import { act, createEvent, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, it, vi } from "vitest";
import { CanvasStage } from "../components/CanvasStage";
import { createBrowserApi } from "../lib/browserEngine";
import { sortByZ } from "../lib/scene";
import { currentSlide, flushWrites, resetStudio, useStudio } from "../store/studio";

const state = useStudio.getState;
const layers = () => currentSlide(state())!.layers;
const camera = () => layers().find((layer) => layer.id === "camera")!;
const menu = () => screen.getByRole("menu");
const item = (name: string) => within(menu()).getByRole("menuitem", { name });
const preview = () => screen.getByRole("application");
const expectClosed = () => expect(screen.queryByRole("menu")).not.toBeInTheDocument();

function mockCanvasBounds(canvas: HTMLElement) {
  const width = parseFloat(canvas.style.width);
  const height = parseFloat(canvas.style.height);
  const bounds = new DOMRect(40, 24, width, height);
  vi.spyOn(canvas, "getBoundingClientRect").mockReturnValue(bounds);
  return bounds;
}

function canvasPoint(canvas: HTMLElement, x: number, y: number) {
  const { left, top, width } = canvas.getBoundingClientRect();
  const scale = width / state().project.canvas_width;
  return {
    clientX: Math.round(left + x * scale),
    clientY: Math.round(top + y * scale),
  };
}

function rightClick(canvas: HTMLElement, x = 1650, y = 800) {
  const event = createEvent.contextMenu(canvas, { button: 2, ...canvasPoint(canvas, x, y) }) as MouseEvent;
  fireEvent(canvas, event);
  return event;
}

beforeEach(async () => {
  const api = createBrowserApi();
  await api.applyPreset("game_stream");
  const { slides: [first] } = await api.getProject();
  const background = first!.layers.find(({ id }) => id === "screen")!;
  await api.updateLayer(first!.id, { ...background, transform: { ...background.transform, height: 850 } });
  await resetStudio(api);
});

it("selects the topmost layer under the pointer and opens its menu at the click", async () => {
  await state().toggleStudioMode();
  state().selectLayer("screen");
  render(<CanvasStage />);
  const canvas = preview();
  expect(canvas).toHaveAccessibleName(/^PREVIEW/);
  mockCanvasBounds(canvas);

  const event = rightClick(canvas);

  expect(event.defaultPrevented).toBe(true);
  expect(state().selectedLayerId).toBe("camera");
  expect(canvas).toHaveAttribute("aria-expanded", "true");
  expect(menu()).toHaveAccessibleName("Camera");
  expect(menu()).toHaveStyle({ left: `${event.clientX}px`, top: `${event.clientY}px` });
  expect(item("非表示にする")).toHaveFocus();
});

it("opens the selected layer's menu on empty space", () => {
  state().selectLayer("camera");
  render(<CanvasStage />);
  const canvas = preview();
  mockCanvasBounds(canvas);

  expect(rightClick(canvas, 1200, 930).defaultPrevented).toBe(true);
  expect(state().selectedLayerId).toBe("camera");
  expect(menu()).toHaveAccessibleName("Camera");
});

it("suppresses the context menu during an active drag", () => {
  state().selectLayer("screen");
  render(<CanvasStage />);
  const canvas = preview();
  mockCanvasBounds(canvas);
  const pointer = { button: 0, pointerId: 1, ...canvasPoint(canvas, 1650, 800) };

  fireEvent.pointerDown(canvas, pointer);
  expect(state().selectedLayerId).toBe("camera");
  expect(rightClick(canvas).defaultPrevented).toBe(true);
  expectClosed();

  fireEvent.pointerUp(canvas, pointer);
  expect(rightClick(canvas).defaultPrevented).toBe(true);
  expect(menu()).toHaveAccessibleName("Camera");
});

it("keeps the selection when macOS Ctrl-click opens its menu on empty space", () => {
  vi.spyOn(navigator, "platform", "get").mockReturnValue("MacIntel");
  state().selectLayer("camera");
  render(<CanvasStage />);
  const canvas = preview();
  mockCanvasBounds(canvas);
  const click = { button: 0, ctrlKey: true, ...canvasPoint(canvas, 1200, 930) };

  fireEvent.pointerDown(canvas, { ...click, pointerId: 1 });
  expect(state().selectedLayerId).toBe("camera");
  const event = createEvent.contextMenu(canvas, click);
  fireEvent(canvas, event);

  expect(event.defaultPrevented).toBe(true);
  expect(state().selectedLayerId).toBe("camera");
  expect(menu()).toHaveAccessibleName("Camera");
});

it("leaves empty space alone when there is no selected layer", () => {
  state().selectLayer(null);
  render(<CanvasStage />);
  const canvas = preview();
  mockCanvasBounds(canvas);

  expect(rightClick(canvas, 1200, 930).defaultPrevented).toBe(false);
  expect(state().selectedLayerId).toBeNull();
  expectClosed();
});

it("toggles visibility and lock and restores focus after each action", async () => {
  state().selectLayer("camera");
  render(<CanvasStage />);
  const canvas = preview();
  mockCanvasBounds(canvas);

  for (const [label, field, value] of [
    ["非表示にする", "visible", false],
    ["表示する", "visible", true],
    ["ロック", "locked", true],
    ["ロック解除", "locked", false],
  ] as const) {
    rightClick(canvas, 1200, 930);
    fireEvent.click(item(label));
    expect(camera().transform[field]).toBe(value);
    expectClosed();
    expect(canvas).toHaveFocus();
  }
  await act(flushWrites);
});

it("moves the layer forward and backward and restores focus after each move", async () => {
  render(<CanvasStage />);
  const canvas = preview();
  mockCanvasBounds(canvas);
  const order = () => sortByZ(layers()).map(({ id }) => id);
  const initial = order();

  rightClick(canvas);
  fireEvent.click(item("前面へ移動"));
  expect(order()).toEqual(["screen", "comment-pin", "camera", "topic-bar"]);
  expectClosed();
  expect(canvas).toHaveFocus();

  rightClick(canvas);
  fireEvent.click(item("背面へ移動"));
  expect(order()).toEqual(initial);
  expectClosed();
  expect(canvas).toHaveFocus();
  await act(flushWrites);
});

it("duplicates and deletes a layer from the menu and keeps focus on the canvas", async () => {
  render(<CanvasStage />);
  const canvas = preview();
  mockCanvasBounds(canvas);
  const count = layers().length;

  rightClick(canvas);
  fireEvent.click(item("複製"));
  expectClosed();
  expect(canvas).toHaveFocus();
  await waitFor(() => expect(layers()).toHaveLength(count + 1));
  const copy = layers().find(({ name }) => name === "Camera のコピー")!;

  rightClick(canvas, 1674, 824);
  expect(menu()).toHaveAccessibleName(copy.name);
  await act(async () => {
    fireEvent.click(item("削除"));
    await flushWrites();
  });
  expect(layers()).toHaveLength(count);
  expect(layers().some(({ id }) => id === copy.id)).toBe(false);
  expect(camera()).toBeDefined();
  expectClosed();
  expect(canvas).toHaveFocus();
});

it.each([
  ["{Shift>}{F10}{/Shift}", true],
  ["{ContextMenu}", false],
] as const)("opens with %s and restores canvas focus on Escape", async (keys, visible) => {
  state().selectLayer("camera");
  if (!visible) state().patchLayer("camera", (layer) => ({ ...layer, transform: { ...layer.transform, visible } }));
  const user = userEvent.setup();
  render(<CanvasStage />);
  const canvas = preview();
  const bounds = mockCanvasBounds(canvas);
  canvas.focus();

  await user.keyboard(keys);

  expect(menu()).toHaveAccessibleName("Camera");
  expect(item(visible ? "非表示にする" : "表示する")).toHaveFocus();
  const selection = screen.queryByTestId("selection-box");
  expect(!!selection).toBe(visible);
  const anchorX = selection
    ? bounds.left + parseFloat(selection.style.left) + parseFloat(selection.style.width) / 2
    : bounds.left + bounds.width / 2;
  const anchorY = selection
    ? bounds.top + parseFloat(selection.style.top) + parseFloat(selection.style.height) / 2
    : bounds.top + bounds.height / 2;
  expect(parseFloat(menu().style.left)).toBeCloseTo(anchorX);
  expect(parseFloat(menu().style.top)).toBeCloseTo(anchorY);

  await user.keyboard("{Escape}");
  expectClosed();
  expect(canvas).toHaveFocus();
  expect(state().selectedLayerId).toBe("camera");
  await act(flushWrites);
});

it("closes when the target disappears or the slide changes", async () => {
  render(<CanvasStage />);
  const canvas = preview();
  mockCanvasBounds(canvas);
  rightClick(canvas);
  expect(menu()).toHaveAccessibleName("Camera");

  await act(() => state().selectSlide("game-focus"));
  expect(camera()).toBeDefined();
  expectClosed();

  act(() => state().selectLayer("camera"));
  fireEvent.keyDown(canvas, { key: "ContextMenu" });
  expect(menu()).toHaveAccessibleName("Camera");
  await act(() => state().deleteLayer("camera"));
  expectClosed();
});

it("leaves the PROGRAM pane read-only", async () => {
  await state().toggleStudioMode();
  state().selectLayer("screen");
  render(<CanvasStage />);
  const program = screen.getByRole("img", { name: /^PROGRAM/ });
  mockCanvasBounds(program);

  expect(rightClick(program).defaultPrevented).toBe(false);
  fireEvent.keyDown(program, { key: "ContextMenu" });
  fireEvent.keyDown(program, { key: "F10", shiftKey: true });
  expectClosed();
  expect(state().selectedLayerId).toBe("screen");
});
