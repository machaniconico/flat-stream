import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import App from "../App";
import { createBrowserApi } from "../lib/browserEngine";
import * as compositor from "../lib/compositor";
import { DEFAULT_HOTKEYS, loadHotkeys } from "../lib/hotkeys";
import type { StudioApi } from "../lib/studioApi";
import type { Slide } from "../lib/types";
import { flushWrites, programSlide, resetStudio, useStudio } from "../store/studio";

const state = useStudio.getState;
const button = (name: string) => screen.getByRole("button", { name });
const stage = () => screen.getByRole("main", { name: "マルチビュー" });
const stageQuery = () => screen.queryByRole("main", { name: "マルチビュー" });
const tile = (index: number, name: string) => button(`スライド ${index}: ${name}`);
const list = () => within(stage()).getByRole("list", { name: "スライド一覧" });
const openMultiview = () => fireEvent.click(button("マルチビュー"));
const flush = () => act(async () => { await flushWrites(); });

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (reason: Error) => void;
  const promise = new Promise<T>((yes, no) => { resolve = yes; reject = no; });
  return { promise, resolve, reject };
}

function slidesNamed(names: string[]): Slide[] {
  return names.map((name, i) => ({
    id: `mv-${i + 1}`,
    name,
    background: "#171b23",
    layers: [],
    transition: { kind: "fade", duration_ms: 480, easing: "linear" },
  }));
}

async function setupProject(slides: Slide[], api = createBrowserApi()) {
  await api.replaceSlides(slides, slides[0]?.id ?? "");
  await resetStudio(api);
}

async function openStudioMultiview() {
  render(<App />);
  openMultiview();
  fireEvent.click(button("スタジオモード"));
  await flush();
}

beforeEach(() => localStorage.clear());
afterEach(() => vi.restoreAllMocks());

it("MV-01 opens and restores focus, with hotkey capture, modal and editable precedence", async () => {
  await setupProject(slidesNamed(["A", "B", "C"]));
  render(<App />);
  const toggle = button("マルチビュー");
  expect(DEFAULT_HOTKEYS.toggle_multiview).toBe("");
  expect(loadHotkeys().toggle_multiview).toBe("");
  fireEvent.keyDown(window, { key: "v", ctrlKey: true, altKey: true });
  expect(toggle).toHaveAttribute("aria-pressed", "false");
  fireEvent.click(toggle);
  expect(toggle).toHaveAttribute("aria-pressed", "true");
  expect(toggle).toHaveAttribute("aria-controls", stage().id);
  expect(stage()).toHaveFocus();
  fireEvent.keyDown(stage(), { key: "Escape" });
  expect(stageQuery()).not.toBeInTheDocument();
  expect(toggle).toHaveAttribute("aria-pressed", "false");
  expect(toggle).toHaveFocus();

  fireEvent.click(button("設定"));
  fireEvent.click(button("ホットキー"));
  const capture = button("マルチビュー切替 のキー 未設定");
  fireEvent.click(capture);
  fireEvent.keyDown(capture, { key: "v", ctrlKey: true, altKey: true });
  expect(button("マルチビュー切替 のキー Ctrl+Alt+V")).toBeVisible();
  const dialog = screen.getByRole("dialog", { name: "設定" });
  fireEvent.keyDown(dialog, { key: "v", ctrlKey: true, altKey: true });
  expect(stageQuery()).not.toBeInTheDocument();
  fireEvent.click(button("設定を保存"));
  await waitFor(() => expect(dialog).not.toBeInTheDocument());
  expect(loadHotkeys().toggle_multiview).toBe("Ctrl+Alt+V");
  fireEvent.keyDown(window, { key: "v", ctrlKey: true, altKey: true });
  expect(stage()).toHaveFocus();

  const input = document.createElement("input");
  stage().append(input);
  try {
    input.focus();
    fireEvent.keyDown(input, { key: "Escape" });
    fireEvent.keyDown(input, { key: "v", ctrlKey: true, altKey: true });
    expect(stage()).toBeVisible();
  } finally {
    input.remove();
  }
  stage().focus();
  fireEvent.keyDown(stage(), { key: "Escape", isComposing: true });
  fireEvent.keyDown(stage(), { key: "Escape", keyCode: 229 });
  expect(stage()).toBeVisible();

  fireEvent.click(button("設定"));
  fireEvent.keyDown(screen.getByRole("dialog", { name: "設定" }), { key: "Escape" });
  expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  expect(toggle).toHaveAttribute("aria-pressed", "true");
  fireEvent.keyDown(window, { key: "v", ctrlKey: true, altKey: true });
  expect(stageQuery()).not.toBeInTheDocument();
  expect(toggle).toHaveFocus();
});

it("MV-02 switches Program or Preview according to Studio Mode and labels every tally state", async () => {
  await setupProject(slidesNamed(["A", "B", "C"]));
  render(<App />);
  openMultiview();
  expect(within(stage()).getByText("待機")).toBeVisible();
  expect(within(stage()).queryByRole("img", { name: /^PREVIEW/ })).not.toBeInTheDocument();
  fireEvent.click(tile(2, "B"));
  expect(state().currentSlideId).toBe("mv-2");
  await flush();
  expect(programSlide(state())?.slide.name).toBe("B");
  expect(within(stage()).getByRole("img", { name: "PROGRAM B" })).toBeVisible();
  expect(tile(2, "B").closest("li")).toHaveAttribute("data-tally", "program");
  expect(tile(1, "A").closest("li")).toHaveAttribute("data-tally", "neutral");

  fireEvent.click(button("スタジオモード"));
  await flush();
  const shared = tile(2, "B").closest("li")!;
  expect(shared).toHaveAttribute("data-tally", "program");
  expect(within(shared).getByText("PREVIEW")).toBeVisible();
  expect(within(shared).getByText("PROGRAM")).toBeVisible();
  fireEvent.click(tile(3, "C"));
  expect(state().currentSlideId).toBe("mv-3");
  await flush();
  expect(within(stage()).getByRole("img", { name: "PREVIEW C" })).toBeVisible();
  expect(within(stage()).getByRole("img", { name: "PROGRAM B" })).toBeVisible();
  expect(tile(3, "C").closest("li")).toHaveAttribute("data-tally", "preview");
  expect(tile(2, "B").closest("li")).toHaveAttribute("data-tally", "program");

  fireEvent.click(button("スタジオモード"));
  await flush();
  expect(stage()).toBeVisible();
  expect(within(stage()).getByRole("img", { name: `PROGRAM ${programSlide(state())?.slide.name}` })).toBeVisible();
  expect(within(stage()).queryByRole("button", { name: /送出|クイック/ })).not.toBeInTheDocument();
});

describe.each(["double-click", "send"] as const)("MV-03 %s", (gesture) => {
  it.each(["acknowledged", "rejected", "deleted", "superseded", "mode changed", "project changed"] as const)(
    "handles a selection that is %s", async (outcome) => {
      const slides = slidesNamed(["A", "B", "C"]);
      await setupProject(slides);
      await openStudioMultiview();
      const api = state().api;
      const realSelect = api.selectSlide.bind(api);
      const selection = deferred<void>();
      const select = vi.spyOn(api, "selectSlide").mockImplementation(async (id) => {
        if (id === "mv-2") await selection.promise;
        return realSelect(id);
      });
      const take = vi.spyOn(api, "transitionToProgram");
      const user = userEvent.setup();
      act(() => state().setSwapAfterTransition(true));
      if (gesture === "double-click") {
        await user.dblClick(tile(2, "B"));
      } else {
        // Tile Send can follow an already in-flight Preview click.
        fireEvent.click(tile(2, "B"));
        await user.click(button("スライド 2: B を送出"));
      }
      expect(select).toHaveBeenCalledExactlyOnceWith("mv-2");
      expect(take).not.toHaveBeenCalled();
      expect(button("クイックテイク")).toBeDisabled();
      expect(button("クイックフェード")).toBeDisabled();
      expect(button("スライド 1: A を送出")).toBeDisabled();

      let concurrent: Promise<unknown> | undefined;
      if (outcome === "deleted") act(() => { concurrent = state().deleteSlide("mv-2"); });
      if (outcome === "superseded") fireEvent.click(tile(3, "C"));
      if (outcome === "mode changed") fireEvent.click(button("スタジオモード"));
      if (outcome === "project changed") act(() => { concurrent = state().applyPreset("talk_camera"); });
      await act(async () => {
        if (outcome === "rejected") selection.reject(new Error("selection rejected"));
        else selection.resolve();
        await concurrent;
        await flushWrites();
      });
      await flush();
      if (outcome === "acknowledged") {
        expect(take).toHaveBeenCalledExactlyOnceWith(undefined, undefined, undefined, true);
        expect(state().studioMode.programSlide?.name).toBe("B");
        expect(state().programTransition?.timing).toMatchObject(slides[1]!.transition);
        expect(select.mock.calls.filter(([id]) => id === "mv-2")).toHaveLength(1);
      } else {
        expect(take).not.toHaveBeenCalled();
      }
      expect(state().pending.slideTake).toBe(false);
    },
  );
});

it("MV-03 sends an unselected tile when its engine selection is acknowledged", async () => {
  await setupProject(slidesNamed(["A", "B"]));
  await openStudioMultiview();
  const api = state().api;
  const select = vi.spyOn(api, "selectSlide");
  const take = vi.spyOn(api, "transitionToProgram");
  fireEvent.click(button("スライド 2: B を送出"));
  await flush();
  expect(select).toHaveBeenCalledExactlyOnceWith("mv-2");
  expect(take).toHaveBeenCalledTimes(1);
  expect(state().studioMode.programSlideId).toBe("mv-2");
});

it("MV-03 recovers Program after a lost transition response and a new Preview selection", async () => {
  await setupProject(slidesNamed(["A", "B", "C"]));
  await openStudioMultiview();
  fireEvent.click(tile(2, "B"));
  await flush();

  const api = state().api;
  const real = api.transitionToProgram.bind(api);
  vi.spyOn(api, "transitionToProgram").mockImplementationOnce(async (...args) => {
    await real(...args);
    throw new Error("lost");
  });
  vi.spyOn(api, "getStudioMode").mockRejectedValueOnce(new Error("read"));
  vi.useFakeTimers();
  try {
    await act(() => state().transitionToProgram({ duration_ms: 0 }));
    await act(() => state().selectSlide("mv-3"));
    await act(async () => { await vi.advanceTimersByTimeAsync(5000); });
    expect(state().studioMode.programSlideId).toBe("mv-2");
  } finally {
    vi.useRealTimers();
  }
});

it("MV-03 selects the next tile once during a swap-enabled fade", async () => {
  await setupProject(slidesNamed(["A", "B", "C"]));
  await openStudioMultiview();
  vi.useFakeTimers();
  try {
    const api = state().api;
    const select = vi.spyOn(api, "selectSlide");
    const take = vi.spyOn(api, "transitionToProgram");
    act(() => state().setSwapAfterTransition(true));
    await act(() => state().takeSlideToProgram("mv-2"));
    await act(async () => { await vi.advanceTimersByTimeAsync(240); });
    expect(state().studioMode).toMatchObject({ programSlideId: "mv-2", transitioning: true });
    expect(state().programTransition).toMatchObject({ swap: true, timing: { kind: "fade", duration_ms: 480 } });

    await act(() => state().takeSlideToProgram("mv-3"));
    expect(select.mock.calls).toEqual([["mv-2"], ["mv-3"]]);
    expect(take).toHaveBeenCalledTimes(2);
    expect(state().studioMode.programSlideId).toBe("mv-3");
    await act(async () => { await vi.advanceTimersByTimeAsync(480); });
    expect(state()).toMatchObject({ currentSlideId: "mv-2", programTransition: null });
  } finally {
    vi.useRealTimers();
  }
});

it.each(["クイックテイク", "クイックフェード"])("MV-04 aborts %s when the pending Preview selection rejects", async (control) => {
  await setupProject(slidesNamed(["A", "B", "C"]));
  await openStudioMultiview();
  fireEvent.click(tile(3, "C"));
  await flush();
  expect(state()).toMatchObject({ currentSlideId: "mv-3", studioMode: { programSlideId: "mv-1" } });

  const api = state().api;
  const selection = deferred<Awaited<ReturnType<StudioApi["selectSlide"]>>>();
  const entered = deferred<void>();
  const select = vi.spyOn(api, "selectSlide").mockImplementationOnce(() => {
    entered.resolve();
    return selection.promise;
  });
  const take = vi.spyOn(api, "transitionToProgram");
  fireEvent.click(tile(2, "B"));
  await entered.promise;
  expect(state().currentSlideId).toBe("mv-2");
  expect(button(control)).toBeEnabled();
  fireEvent.click(button(control));
  expect(take).not.toHaveBeenCalled();

  await act(async () => {
    selection.reject(new Error("selection rejected"));
    await flushWrites();
  });
  expect(take).not.toHaveBeenCalled();
  expect(select).toHaveBeenCalledExactlyOnceWith("mv-2");
  expect(state()).toMatchObject({ currentSlideId: "mv-3", studioMode: { programSlideId: "mv-1" } });
  expect(button(control)).toBeEnabled();
});

it("MV-04 Quick Take sends the restored Preview when a rename fails before a queued add and selection", async () => {
  await setupProject(slidesNamed(["A"]));
  await openStudioMultiview();
  const api = state().api;
  const entered = deferred<void>();
  const rename = deferred<void>();
  vi.spyOn(api, "renameSlide").mockImplementationOnce(() => {
    entered.resolve();
    return rename.promise;
  });
  const take = vi.spyOn(api, "transitionToProgram");
  const addedId = await act(async () => {
    const renaming = state().renameSlide("mv-1", "Renamed A");
    await entered.promise;
    const adding = state().addSlide();
    const id = state().currentSlideId;
    rename.reject(new Error("rename rejected"));
    await Promise.all([renaming, adding]);
    return id;
  });
  expect(addedId).not.toBe("mv-1");
  expect((await api.getStudioMode()).selectedSlideId).toBe(addedId);
  expect(state().currentSlideId).toBe("mv-1");

  fireEvent.click(button("クイックテイク"));
  await flush();
  expect(take).toHaveBeenCalledTimes(1);
  expect(state().studioMode.programSlideId).toBe("mv-1");
});

it("MV-04 uses a zero-ms cut and a 300-ms fade with the current swap setting", async () => {
  await setupProject(slidesNamed(["A", "B", "C"]));
  await openStudioMultiview();
  const take = vi.spyOn(state().api, "transitionToProgram");
  act(() => state().setSwapAfterTransition(true));
  fireEvent.click(tile(2, "B"));
  fireEvent.click(button("クイックテイク"));
  await flush();
  expect(take).toHaveBeenNthCalledWith(1, 0, undefined, undefined, true);
  expect(state().studioMode.programSlideId).toBe("mv-2");
  expect(state().currentSlideId).toBe("mv-1");

  act(() => state().setSwapAfterTransition(false));
  fireEvent.click(tile(3, "C"));
  fireEvent.click(button("クイックフェード"));
  await flush();
  expect(take).toHaveBeenNthCalledWith(2, 300, undefined, "fade", false);
  expect(state().studioMode.programSlideId).toBe("mv-3");
});

it.each([
  ["recording", true, false, false, true],
  ["streaming", false, true, false, true],
  ["idle", false, false, false, false],
  ["replay", false, false, true, false],
] as const)("MV-04 displays ON AIR for %s as appropriate", async (_name, recording, streaming, replay, onAir) => {
  await setupProject(slidesNamed(["A"]));
  const output = state().output!;
  useStudio.setState({
    output: {
      ...output,
      recording: { ...output.recording, live: recording },
      streaming: { ...output.streaming, live: streaming },
      replayBufferActive: replay,
    },
  });
  render(<App />);
  openMultiview();
  expect(Boolean(within(stage()).queryByText("ON AIR"))).toBe(onAir);
});

it("MV-05 shows an empty grid and disables Takes", async () => {
  await setupProject([]);
  await openStudioMultiview();
  expect(within(stage()).getByText("スライドがありません")).toBeVisible();
  expect(within(stage()).queryByRole("listitem")).not.toBeInTheDocument();
  expect(button("クイックテイク")).toBeDisabled();
  expect(button("クイックフェード")).toBeDisabled();
});

it.each([1, 13])("MV-05 draws the ordered landscape thumbnail for each of %i slides", async (count) => {
  const slides = slidesNamed(Array.from({ length: count }, (_, i) => i < 2 ? "同じ名前" : `スライド ${i + 1}`));
  await setupProject(slides);
  const setTransform = vi.fn();
  vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockImplementation(function (this: HTMLCanvasElement) {
    return this.classList.contains("multiview-thumbnail")
      ? { canvas: this, setTransform } as unknown as CanvasRenderingContext2D : null;
  });
  const compose = vi.spyOn(compositor, "composeProgram").mockImplementation(() => {});
  render(<App />);
  openMultiview();
  expect(button("自動")).toHaveAttribute("aria-pressed", "true");
  const items = within(list()).getAllByRole("listitem");
  expect(items).toHaveLength(count);
  expect(compose).toHaveBeenCalledTimes(count);
  items.forEach((item, i) => {
    expect(within(item).getByText(String(i + 1))).toHaveClass("num");
    expect(within(item).getByRole("button", { name: `スライド ${i + 1}: ${slides[i]!.name}` })).toBeVisible();
    expect(compose).toHaveBeenNthCalledWith(i + 1, expect.anything(), expect.objectContaining({
      slide: state().project.slides[i], vertical: false, time: 0,
    }));
    const canvas = item.querySelector("canvas")!;
    expect(canvas.width).toBeLessThanOrEqual(320);
    expect(canvas.height).toBeLessThanOrEqual(180);
  });
  fireEvent.click(button("4列"));
  expect(list()).toHaveAttribute("data-density", "4");
  expect(compose).toHaveBeenCalledTimes(count);
  openMultiview();
  openMultiview();
  expect(button("4列")).toHaveAttribute("aria-pressed", "true");
  expect(list()).toHaveAttribute("data-density", "4");
});

it("MV-05 follows add/delete and retains the Program snapshot after deleting its source", async () => {
  await setupProject(slidesNamed(["A", "B"]));
  await openStudioMultiview();
  await act(() => state().addSlide());
  const added = state().project.slides[2]!;
  expect(tile(3, added.name).closest("li")).toHaveAttribute("data-tally", "preview");
  await act(() => state().deleteSlide("mv-1"));
  expect(within(list()).getAllByRole("listitem")).toHaveLength(2);
  expect(tile(1, "B").closest("li")).toHaveAttribute("data-tally", "neutral");
  expect(tile(2, added.name).closest("li")).toHaveAttribute("data-tally", "preview");
  expect(stage().querySelector('.multiview-tile[data-tally="program"]')).toBeNull();
  expect(state().studioMode.programSlide?.name).toBe("A");
  expect(within(stage()).getByRole("img", { name: "PROGRAM A" })).toBeVisible();
});

it("MV-06 routes the paced desktop feeds and resumes the editor surface on close", async () => {
  const frames = new Map<number, FrameRequestCallback>();
  let frameId = 0;
  vi.spyOn(window, "requestAnimationFrame").mockImplementation(callback => {
    frames.set(++frameId, callback);
    return frameId;
  });
  vi.spyOn(window, "cancelAnimationFrame").mockImplementation(id => { frames.delete(id); });
  let generation = 0;
  let seq = 0;
  const stats = () => ({ mode: "native" as const, generation, presentedSeq: seq, fps: 60, reason: null, lastPresentAgeMs: 0 });
  const layout = vi.fn<NonNullable<StudioApi["setPreviewSurfaceLayout"]>>(async (update) => {
    generation = update.generation;
    seq = update.seq;
    return stats();
  });
  // Model an IPC response that's still in flight when the stage closes.
  const packets = [deferred<ArrayBuffer>(), deferred<ArrayBuffer>(), deferred<ArrayBuffer>()];
  const raw = vi.fn<NonNullable<StudioApi["renderPreviewRaw"]>>()
    .mockReturnValueOnce(packets[0]!.promise)
    .mockReturnValueOnce(packets[1]!.promise)
    .mockReturnValueOnce(packets[2]!.promise);
  const fallback = vi.fn<StudioApi["renderPreviewFrame"]>();
  const api = {
    ...createBrowserApi(), backend: "tauri" as const, renderPreviewRaw: raw,
    renderPreviewFrame: fallback, setPreviewSurfaceLayout: layout,
    getPreviewSurfaceStats: async () => stats(),
  };
  const rect = new DOMRect(10, 10, 320, 180);
  vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockReturnValue(rect);
  await setupProject(slidesNamed(Array.from({ length: 13 }, (_, i) => `Slide ${i + 1}`)), api);
  act(() => state().setViewMode("portrait"));
  render(<App />);
  await waitFor(() => expect(document.documentElement).toHaveClass("native-preview"));
  expect(layout).toHaveBeenLastCalledWith(expect.objectContaining({ visible: true }));
  expect(raw).not.toHaveBeenCalled();

  openMultiview();
  expect(layout).toHaveBeenLastCalledWith(expect.objectContaining({ visible: false }));
  expect(raw).toHaveBeenCalledExactlyOnceWith(false, true);
  expect(within(list()).getAllByRole("listitem")).toHaveLength(13);

  fireEvent.click(button("スタジオモード"));
  await flush();
  // Release the old-mode Program request so its surviving hook can fetch the new one.
  await act(async () => packets[0]!.resolve(new ArrayBuffer(0)));
  await act(async () => {
    const pending = [...frames.values()];
    frames.clear();
    const now = performance.now();
    pending.forEach(callback => callback(now));
  });
  expect(raw).toHaveBeenCalledTimes(3);
  expect(raw.mock.calls.slice(1)).toEqual([[false, false], [false, true]]);
  expect(fallback).not.toHaveBeenCalled();

  openMultiview();
  await waitFor(() => expect(document.documentElement).toHaveClass("native-preview"));
  expect(layout).toHaveBeenLastCalledWith(expect.objectContaining({
    visible: true, panes: [expect.objectContaining({ vertical: true, program: false }), expect.objectContaining({ vertical: true, program: true })],
  }));
  await act(async () => {
    packets[1]!.resolve(new ArrayBuffer(0));
    packets[2]!.resolve(new ArrayBuffer(0));
  });
  expect(raw).toHaveBeenCalledTimes(3);
  expect(fallback).not.toHaveBeenCalled();
});
