import { act, cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, expect, it, vi } from "vitest";
import { SlideBar } from "../components/SlideBar";
import { createBrowserApi } from "../lib/browserEngine";
import { composeProgram } from "../lib/compositor";
import { emptyProject, slide } from "../lib/presets";
import { parseProject, serializeProject } from "../lib/projectJson";
import { sampleTransition } from "../lib/scene";
import { createTauriApi } from "../lib/studioApi";
import { TRANSITION_KINDS, type MagicMoveTransition, type Slide, type StingerConfig } from "../lib/types";
import { displaySlide, flushWrites, programSlide, resetStudio, useStudio } from "../store/studio";

const RED = "#ff0000";
const BLUE = "#0000ff";
const LEGACY = { duration_ms: 450, easing: "ease_in_out" } as const;
const EXPLICIT: StingerConfig = {
  path: "clip.webp", cut_point_ms: 123, audio_enabled: true, audio_volume: 0.75,
};

const state = useStudio.getState;

function stinger(path = "", cut_point_ms = 300, duration_ms = 1000): MagicMoveTransition {
  return {
    kind: "stinger", duration_ms, easing: "spring",
    stinger: { path, cut_point_ms, audio_enabled: false, audio_volume: 1 },
  };
}

function scenes(timing = stinger()) {
  const from = slide("a", "A", RED, []);
  const to = slide("b", "B", BLUE, []);
  to.transition = timing;
  const project = emptyProject();
  project.slides = [from, to];
  project.canvas_width = 4;
  project.canvas_height = 2;
  Object.assign(project.dual_canvas.landscape, { width: 4, height: 2 });
  return { from, to, project };
}

function parseTiming(transition: unknown) {
  return parseProject(JSON.stringify({ slides: [{ id: "b", name: "B", transition }] }));
}

function exportedTiming(project: ReturnType<typeof parseProject>) {
  return JSON.parse(serializeProject(project)).slides[0].transition;
}

class ControlledImage extends EventTarget {
  src = "";
  naturalWidth = 0;
  naturalHeight = 0;
  complete = false;
  onload: ((event: Event) => void) | null = null;
  onerror: ((event: Event) => void) | null = null;

  constructor(register: (image: ControlledImage) => void) {
    super();
    register(this);
  }

  decode(): Promise<void> {
    if (this.complete) {
      return this.naturalWidth && this.naturalHeight ? Promise.resolve() : Promise.reject(Error("decode failed"));
    }
    return new Promise((resolve, reject) => {
      this.addEventListener("load", () => resolve(), { once: true });
      this.addEventListener("error", () => reject(Error("decode failed")), { once: true });
    });
  }

  load(width = 2, height = 2) {
    this.naturalWidth = width;
    this.naturalHeight = height;
    this.complete = true;
    const event = new Event("load");
    this.dispatchEvent(event);
    this.onload?.(event);
  }

  fail() {
    this.complete = true;
    const event = new Event("error");
    this.dispatchEvent(event);
    this.onerror?.(event);
  }
}

function controlImages() {
  const images: ControlledImage[] = [];
  vi.stubGlobal("Image", class extends ControlledImage {
    constructor() {
      super((image) => images.push(image));
    }
  });
  const resolve = (path: string) => new URL(path, document.baseURI).href;
  const imageFor = (path: string) => {
    const matches = images.filter((image) => image.src && resolve(image.src) === resolve(path));
    expect(matches, path).toHaveLength(1);
    return matches[0]!;
  };
  return { images, imageFor };
}

type ProgramSample = Pick<Parameters<typeof composeProgram>[1], "slide" | "blend">;
type Draw = {
  kind: "image";
  source: unknown;
  args: number[];
  alpha: number;
  composite: GlobalCompositeOperation;
};
type Paint = { kind: "fill"; color: string; rect: number[] } | Draw;

function paint(project: ReturnType<typeof scenes>["project"], sample: ProgramSample, checkState = false) {
  const operations: Paint[] = [];
  const initial = {
    globalAlpha: checkState ? 0.4 : 1,
    globalCompositeOperation: (checkState ? "multiply" : "source-over") as GlobalCompositeOperation,
    imageSmoothingEnabled: false,
    fillStyle: "#123456",
  };
  const stack: (typeof initial)[] = [];
  const ctx = {
    ...initial,
    canvas: { width: 4, height: 2 },
    save() {
      const { globalAlpha, globalCompositeOperation, imageSmoothingEnabled, fillStyle } = this;
      stack.push({ globalAlpha, globalCompositeOperation, imageSmoothingEnabled, fillStyle });
    },
    restore() {
      expect(stack.length, "restore without a matching save").toBeGreaterThan(0);
      Object.assign(this, stack.pop());
    },
    fillRect(...rect: number[]) {
      operations.push({ kind: "fill", color: this.fillStyle, rect });
    },
    drawImage(source: unknown, ...args: number[]) {
      operations.push({
        kind: "image", source, args, alpha: this.globalAlpha, composite: this.globalCompositeOperation,
      });
    },
    setTransform: vi.fn(),
    resetTransform: vi.fn(),
    clearRect: vi.fn(),
    translate: vi.fn(),
    scale: vi.fn(),
    beginPath: vi.fn(),
    rect: vi.fn(),
    clip: vi.fn(),
  };
  composeProgram(ctx as unknown as CanvasRenderingContext2D, {
    ...sample, project, vertical: false, time: 0,
    subtitle: { state: "slide" }, subtitleEnabled: false,
  });
  expect(stack).toHaveLength(0);
  if (checkState) expect(ctx).toMatchObject(initial);
  return operations;
}

function fill(color: string): Paint {
  return { kind: "fill", color, rect: [0, 0, 4, 2] };
}

function frameWithOverlay(operations: Paint[], color: string, source: ControlledImage) {
  expect(operations).toHaveLength(2);
  expect(operations[0]).toEqual(fill(color));
  const overlay = operations[1] as Draw;
  expect(overlay).toMatchObject({ kind: "image", alpha: 1, composite: "source-over" });
  expect(overlay.source).toBe(source);
  return overlay;
}

function activeFrame(from: Slide, to: Slide, progress: number): ProgramSample {
  return { slide: to, blend: { from, progress } };
}

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

it("stinger JSON round-trips normalized settings and omits absent configs", () => {
  const legacy = parseTiming({});
  expect(legacy.slides[0]!.transition).toMatchObject(LEGACY);
  expect(exportedTiming(legacy)).toEqual(LEGACY);
  for (const config of [{}, { stinger: null }]) {
    const project = parseTiming({ kind: "stinger", duration_ms: 450, ...config });
    const saved = exportedTiming(project);
    expect(saved).toEqual({ ...LEGACY, kind: "stinger" });
    expect(Object.hasOwn(saved, "stinger")).toBe(false);
  }

  const prefix = "x".repeat(4095);
  const path = `\u0085  ${prefix}😀尾  \u0085`;
  const project = parseTiming({
    kind: "stinger", duration_ms: 90_000,
    stinger: { ...EXPLICIT, path, cut_point_ms: 80_000, audio_volume: 3 },
  });
  const normalized = {
    kind: "stinger", duration_ms: 60_000, easing: "ease_in_out",
    stinger: { ...EXPLICIT, path: prefix + "😀", cut_point_ms: 60_000, audio_volume: 2 },
  };
  expect(project.slides[0]!.transition).toMatchObject(normalized);
  expect(exportedTiming(project)).toEqual(normalized);
  expect(Array.from(exportedTiming(project).stinger.path)).toHaveLength(4096);
  const unnormalized = structuredClone(project);
  Object.assign(unnormalized.slides[0]!.transition, {
    duration_ms: 90_000, stinger: { ...EXPLICIT, path, cut_point_ms: 80_000, audio_volume: 3 },
  });
  const beforeExport = structuredClone(unnormalized);
  expect(exportedTiming(unnormalized)).toEqual(normalized);
  expect(unnormalized).toEqual(beforeExport);

  const explicit = { ...LEGACY, kind: "stinger", stinger: EXPLICIT };
  const saved = parseTiming(explicit);
  expect(exportedTiming(saved)).toEqual(explicit);
  expect(parseProject(serializeProject(saved))).toEqual(saved);

  for (const cut_point_ms of [-1, 1.5, "123", Number.MAX_SAFE_INTEGER + 1]) {
    expect(() => parseTiming({ ...explicit, stinger: { ...EXPLICIT, cut_point_ms } })).toThrow();
  }
  for (const key of Object.keys(EXPLICIT) as (keyof StingerConfig)[]) {
    const incomplete: Partial<StingerConfig> = { ...EXPLICIT };
    delete incomplete[key];
    expect(() => parseTiming({ ...explicit, stinger: incomplete })).toThrow();
  }
  expect(() => parseTiming({ ...explicit, stinger: { ...EXPLICIT, audio_enabled: "true" } })).toThrow();
  expect(() => parseTiming({ ...explicit, kind: "unknown" })).toThrow();

  const tooLargeForF32 = { ...explicit, stinger: { ...EXPLICIT, audio_volume: 1e39 } };
  expect(exportedTiming(parseTiming(tooLargeForF32)).stinger.audio_volume).toBe(0);
});

it("stinger browser edits and take overrides use the same clamp", async () => {
  const api = createBrowserApi({ now: () => 1000 });
  const { project } = scenes();
  await api.importProjectJson(serializeProject(project));
  const timing = stinger("\u0085  ./My Clip.WEBP  \u0085", 1200);
  for (const [input, expected] of [
    [NaN, 0], [Infinity, 0], [-Infinity, 0], [1e39, 0], [-0.5, 0], [0.1, Math.fround(0.1)], [1, 1],
  ] as const) {
    await api.updateTransition("b", { ...timing, stinger: { ...timing.stinger!, audio_volume: input } });
    expect((await api.getProject()).slides[1]!.transition).toMatchObject({
      duration_ms: 1000,
      stinger: { path: "./My Clip.WEBP", cut_point_ms: 1000, audio_volume: expected },
    });
  }
  await resetStudio(api);
  await state().toggleStudioMode();
  await state().selectSlide("b");
  await state().transitionToProgram({ kind: "stinger", duration_ms: 600 });
  expect(state().programTransition!.timing).toMatchObject({
    kind: "stinger", duration_ms: 600, stinger: { cut_point_ms: 600 },
  });
  expect((await api.getProject()).slides[1]!.transition).toMatchObject({
    kind: "stinger", duration_ms: 1000, stinger: { cut_point_ms: 1000 },
  });

  await state().selectSlide("a");
  await state().transitionToProgram({ duration_ms: 0 });
  await state().selectSlide("b");
  await state().transitionToProgram({ kind: "fade", duration_ms: 600, easing: "linear" });
  const fade = state().programTransition!;
  expect(fade.timing).toMatchObject({
    kind: "fade", duration_ms: 600, stinger: { cut_point_ms: 600 },
  });
  expect(programSlide(state(), fade.startedAt + 150)).toMatchObject({
    interpolating: true, slide: { id: "b", transition: { kind: "fade" } },
    blend: { from: { id: "a" }, progress: 0.25 },
  });
});

it("stinger sampling uses raw elapsed time with spring easing", () => {
  const { project, from, to } = scenes();
  for (const [ms, progress, color] of [
    [250, 0.25, RED], [299, 0.299, RED], [300, 0.3, BLUE], [301, 0.301, BLUE],
  ] as const) {
    const sample = sampleTransition(from, to, ms);
    expect(sample).toMatchObject({ interpolating: true, blend: { progress } });
    expect(paint(project, sample)).toEqual([fill(color)]);
  }
  const done = sampleTransition(from, to, 1000);
  expect(done).toEqual({ slide: to, interpolating: false });
  expect(paint(project, done)).toEqual([fill(BLUE)]);

  to.transition = stinger("", 35, 300);
  expect(paint(project, sampleTransition(from, to, 34))).toEqual([fill(RED)]);
  const exact = sampleTransition(from, to, 35);
  expect(exact.blend!.progress).toBe(35 / 300);
  expect(paint(project, exact)).toEqual([fill(BLUE)]);
});

it("stinger canvas draws one scene then its loaded overlay with source-over", async () => {
  const { imageFor } = controlImages();
  const path = "./bumper.webp";
  const { project, from, to } = scenes(stinger(path));
  const draw = (p: number) => paint(project, activeFrame(from, to, p), true);
  expect(draw(0.299)).toEqual([fill(RED)]);
  const overlay = imageFor(path);
  overlay.load();
  await Promise.resolve();
  for (const [progress, color] of [[0.299, RED], [0.3, BLUE]] as const) {
    const { args } = frameWithOverlay(draw(progress), color, overlay);
    if (args.length === 4) {
      // This centered destination is clipped by the 4×2 canvas.
      expect(args).toEqual([0, -1, 4, 4]);
    } else {
      expect(args).toEqual([0, 0.5, 2, 1, 0, 0, 4, 2]);
    }
  }
  expect(draw(1)).toEqual([fill(BLUE)]);

  const pngBase64 = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+aKZkAAAAASUVORK5CYII=";
  for (const source of [
    `${window.location.origin}/same-origin.PNG?ignored=.wav#fragment`,
    "./query-case.WeBp?ignored=.jpg#anchor",
    `data:IMAGE/PNG;base64,${pngBase64}`,
    "data:image/webp;base64,UklGRiIAAABXRUJQVlA4TBYAAAAvP8APAAfQ//5H/wNAQvj/Xovof+oH",
  ]) {
    to.transition = stinger(source);
    expect(draw(0.299)).toEqual([fill(RED)]);
    const image = imageFor(source);
    image.load();
    await Promise.resolve();
    frameWithOverlay(draw(0.3), BLUE, image);
  }
});

it("stinger canvas keeps the timed cut for pending failed or native assets", async () => {
  const { images, imageFor } = controlImages();
  const { project, from, to } = scenes();
  const draw = (p: number) => paint(project, activeFrame(from, to, p));
  const cleanCut = () => {
    expect(draw(0.299)).toEqual([fill(RED)]);
    expect(draw(0.3)).toEqual([fill(BLUE)]);
  };
  const failing = "./unavailable.png";
  to.transition = stinger(failing);
  cleanCut();
  cleanCut();
  expect(images).toHaveLength(1);
  imageFor(failing).fail();
  await Promise.resolve();
  cleanCut();
  cleanCut();
  expect(images).toHaveLength(1);

  for (const path of [
    "", "/tmp/bumper.png", "C:\\media\\bumper.PNG", "\\\\host\\share\\bumper.webp",
    "./directory/", "./audio.wav", "../parent.png", "bare.webp",
    "https://example.invalid/remote.png", "./other.jpg?f=.png",
    "data:image/gif;base64,AA==", "data:image/png,AA==",
  ]) {
    to.transition = stinger(path);
    cleanCut();
    expect(images, path).toHaveLength(1);
  }
  for (const [path, width, height] of [
    ["./zero-width.png", 0, 2], ["./zero-height.webp", 2, 0],
  ] as const) {
    to.transition = stinger(path);
    cleanCut();
    imageFor(path).load(width, height);
    await Promise.resolve();
    cleanCut();
  }

  const first = "./first.png";
  const second = "./second.png";
  to.transition = stinger(first);
  cleanCut();
  to.transition = stinger(second);
  cleanCut();
  imageFor(first).load();
  await Promise.resolve();
  cleanCut();
  const current = imageFor(second);
  current.load();
  await Promise.resolve();
  frameWithOverlay(draw(0.299), RED, current);
  frameWithOverlay(draw(0.3), BLUE, current);
});

it("stinger canvas handles zero end and nonfinite progress", async () => {
  const { imageFor } = controlImages();
  const path = "./endpoints.png";
  const { project, from, to } = scenes(stinger(path, 0));
  const draw = (p: number) => paint(project, activeFrame(from, to, p));
  expect(draw(0)).toEqual([fill(BLUE)]);
  const image = imageFor(path);
  image.load();
  await Promise.resolve();
  frameWithOverlay(draw(0), BLUE, image);
  for (const p of [NaN, -0.1, -Infinity]) {
    expect(draw(p)).toEqual([fill(RED)]);
  }

  for (const cut of [1000, 1500]) {
    to.transition = stinger(path, cut);
    frameWithOverlay(draw(0.999), RED, image);
    for (const p of [1, 1.1, Infinity]) expect(draw(p)).toEqual([fill(BLUE)]);
  }
  to.transition = stinger(path, 1500, 0);
  expect(draw(NaN)).toEqual([fill(BLUE)]);

  to.transition = { kind: "stinger", duration_ms: 900, easing: "spring" };
  expect(draw(449 / 900)).toEqual([fill(RED)]);
  expect(draw(0.5)).toEqual([fill(BLUE)]);
});

it("stinger studio program keeps the take snapshot until the swap", async () => {
  vi.useFakeTimers();
  let now = 1000;
  vi.spyOn(performance, "now").mockImplementation(() => now);
  const api = createBrowserApi({ now: () => now });
  const { project } = scenes(stinger("", 700));
  const c = slide("c", "C", "#ff00ff", []);
  c.transition = stinger("", 500);
  project.slides.push(c);
  await api.importProjectJson(serializeProject(project));
  await resetStudio(api);
  await state().toggleStudioMode();
  await state().selectSlide("b");
  await state().transitionToProgram({ duration_ms: 600, swap: true });
  state().updateTransition({ stinger: { ...project.slides[1]!.transition.stinger!, cut_point_ms: 100 } });
  await flushWrites();

  const advance = async (ms: number) => {
    now += ms;
    await vi.advanceTimersByTimeAsync(ms);
  };
  for (const ms of [500, 99]) {
    await advance(ms);
    const preview = displaySlide(state(), now)!;
    const program = programSlide(state(), now)!;
    expect(paint(project, preview)).toEqual([fill(BLUE)]);
    expect(paint(project, program)).toEqual([fill(RED)]);
    expect(program.interpolating).toBe(true);
    expect(await api.getStudioMode()).toMatchObject({
      selectedSlideId: "b", programSlideId: "b", transitioning: true,
    });
  }
  await advance(1);
  await flushWrites();
  const completed = programSlide(state(), now)!;
  expect(completed).toMatchObject({ slide: { id: "b" }, interpolating: false });
  expect(completed.blend).toBeUndefined();
  expect(paint(project, completed)).toEqual([fill(BLUE)]);
  expect(state().currentSlideId).toBe("a");
  expect(await api.getStudioMode()).toMatchObject({
    selectedSlideId: "a", programSlideId: "b", transitioning: false,
  });
  expect((await api.getProject()).slides[1]!.transition).toMatchObject({
    kind: "stinger", duration_ms: 1000, stinger: { cut_point_ms: 100 },
  });

  await state().transitionToProgram({ duration_ms: 0 });
  await state().selectSlide("b");
  state().updateTransition({ stinger: { ...project.slides[1]!.transition.stinger!, cut_point_ms: 700 } });
  await flushWrites();
  await state().transitionToProgram();
  await advance(200);
  await state().selectSlide("c");
  await state().transitionToProgram();
  expect(paint(project, displaySlide(state(), now)!)).toEqual([fill(RED)]);
  expect(paint(project, programSlide(state(), now)!)).toEqual([fill(RED)]);
  await advance(499);
  expect(paint(project, programSlide(state(), now)!)).toEqual([fill(RED)]);
  await advance(1);
  expect(paint(project, programSlide(state(), now)!)).toEqual([fill(c.background)]);
});

it("stinger SlideBar exposes labeled controls and saves a clamped cut", async () => {
  const api = createBrowserApi();
  const { project } = scenes(stinger("./next.webp", 200, 700));
  project.slides[0]!.transition = { duration_ms: 1000, easing: "spring" };
  await api.importProjectJson(serializeProject(project));
  await resetStudio(api);
  const update = vi.spyOn(api, "updateTransition");
  const user = userEvent.setup();
  const saved = async () => (await api.getProject()).slides[0]!.transition;
  const flush = () => act(async () => { await flushWrites(); });
  render(<SlideBar />);

  const picker = screen.getByLabelText("トランジション種別");
  const option = screen.getByRole("option", { name: "スティンガー" });
  expect(option.parentElement).toHaveAttribute("label", "基本");
  expect(TRANSITION_KINDS.slice(-2)).toEqual(["stinger", "fade_to_color"]);
  await user.selectOptions(picker, option);
  const path = () => screen.getByRole("textbox", { name: "スティンガーパス" });
  const cut = () => screen.getByRole("spinbutton", { name: "カット位置 (ms)" });
  const audio = () => screen.getByRole("checkbox", { name: "スティンガー音声" });
  const volume = () => screen.getByRole("spinbutton", { name: "音量" });
  const easings = () => within(screen.getByLabelText("イージング")).getAllByRole("button");
  const duration = () => screen.getByRole("slider", { name: /遷移時間/ });
  expect(path()).toHaveValue("");
  expect(cut()).toHaveValue(500);
  expect(cut()).toHaveAttribute("min", "0");
  expect(cut()).toHaveAttribute("max", "1000");
  expect(cut()).toHaveAttribute("step", "1");
  expect(audio()).not.toBeChecked();
  expect(volume()).toHaveValue(1);
  expect(volume()).toBeDisabled();
  expect(volume()).toHaveAttribute("min", "0");
  expect(volume()).toHaveAttribute("max", "2");
  expect(volume()).toHaveAttribute("step", "0.01");
  easings().forEach((button) => expect(button).toBeDisabled());
  expect(duration()).toBeEnabled();
  expect(screen.getByRole("button", { name: "遷移を再生" })).toBeEnabled();

  await flush();
  path().focus();
  expect(path()).toHaveFocus();
  fireEvent.compositionStart(path());
  fireEvent.change(path(), { target: { value: "  ./bumper.png  " } });
  fireEvent.keyDown(path(), { key: "Enter", isComposing: true });
  expect(path()).toHaveValue("  ./bumper.png  ");
  await flush();
  expect((await saved()).stinger!.path).toBe("");
  fireEvent.compositionEnd(path());
  fireEvent.blur(path());
  fireEvent.change(cut(), { target: { value: "1200" } });
  fireEvent.keyDown(cut(), { key: "Enter" });
  await user.click(audio());
  expect(volume()).toBeEnabled();
  fireEvent.change(volume(), { target: { value: "3" } });
  fireEvent.blur(volume());
  await flush();
  expect((await saved()).stinger).toEqual({
    path: "./bumper.png", cut_point_ms: 1000, audio_enabled: true, audio_volume: 2,
  });

  fireEvent.change(path(), { target: { value: "./discard.webp" } });
  fireEvent.keyDown(path(), { key: "Escape" });
  expect(path()).toHaveValue("./bumper.png");
  fireEvent.change(cut(), { target: { value: "" } });
  await flush();
  expect(cut()).toHaveValue(null);
  expect((await saved()).stinger!.cut_point_ms).toBe(1000);
  fireEvent.blur(cut());
  expect(cut()).toHaveValue(1000);
  fireEvent.change(cut(), { target: { value: "-10" } });
  fireEvent.blur(cut());
  await flush();
  expect((await saved()).stinger!.cut_point_ms).toBe(0);
  fireEvent.change(cut(), { target: { value: "222.75" } });
  fireEvent.keyDown(cut(), { key: "Enter" });
  await flush();
  const wholeMs = (await saved()).stinger!.cut_point_ms;
  expect(Number.isInteger(wholeMs)).toBe(true);
  expect(Math.abs(wholeMs - 222.75)).toBeLessThan(1);
  fireEvent.change(cut(), { target: { value: "700" } });
  await flush();
  expect((await saved()).stinger!.cut_point_ms).toBe(700);

  update.mockClear();
  fireEvent.change(duration(), { target: { value: "400" } });
  expect(cut()).toHaveValue(400);
  expect(cut()).toHaveAttribute("max", "400");
  await flush();
  expect(update).toHaveBeenCalledTimes(1);
  expect(update).toHaveBeenCalledWith("a", expect.objectContaining({
    duration_ms: 400,
    stinger: { path: "./bumper.png", cut_point_ms: 400, audio_enabled: true, audio_volume: 2 },
  }));
  expect(await saved()).toMatchObject({ duration_ms: 400, stinger: { cut_point_ms: 400 } });

  await user.click(audio());
  await flush();
  expect(volume()).toBeDisabled();
  expect(volume()).toHaveValue(2);
  await user.selectOptions(picker, "fade");
  await flush();
  expect(screen.queryByLabelText("スティンガーパス")).toBeNull();
  expect(screen.queryByLabelText("カット位置 (ms)")).toBeNull();
  expect(screen.queryByLabelText("スティンガー音声")).toBeNull();
  expect(screen.queryByLabelText("音量")).toBeNull();
  easings().forEach((button) => expect(button).toBeEnabled());
  const dormant = { path: "./bumper.png", cut_point_ms: 400, audio_enabled: false, audio_volume: 2 };
  expect(await saved()).toMatchObject({ kind: "fade", easing: "spring", stinger: dormant });
  await user.selectOptions(picker, option);
  await flush();
  expect(await saved()).toMatchObject({ kind: "stinger", easing: "spring", stinger: dormant });
  expect(path()).toHaveValue(dormant.path);
  expect(cut()).toHaveValue(dormant.cut_point_ms);
  expect(audio()).not.toBeChecked();
  expect(volume()).toHaveValue(dormant.audio_volume);

  await act(async () => { await state().selectSlide("b"); });
  expect(path()).toHaveValue("./next.webp");
  expect(cut()).toHaveValue(200);
  expect(cut()).toHaveAttribute("max", "700");
  fireEvent.change(path(), { target: { value: " ./updated.webp " } });
  fireEvent.keyDown(path(), { key: "Enter" });
  await flush();
  expect(path()).toHaveValue("./updated.webp");
  await act(async () => { await state().undo(); });
  expect(path()).toHaveValue("./next.webp");
  await act(async () => { await state().redo(); });
  expect(path()).toHaveValue("./updated.webp");
});

it("stinger IPC uses the existing transition update and program take payloads", async () => {
  const invoke = vi.fn().mockResolvedValue(null);
  const api = createTauriApi(invoke);
  const kind = "stinger";
  await api.updateTransition("b", { ...LEGACY, kind, stinger: EXPLICIT });
  await api.transitionToProgram(300, "linear", kind, true);
  expect(invoke.mock.calls).toStrictEqual([
    ["update_transition", {
      slideId: "b",
      transition: {
        kind: "stinger", duration_ms: 450, easing: "ease_in_out",
        stinger: { path: "clip.webp", cut_point_ms: 123, audio_enabled: true, audio_volume: 0.75 },
      },
    }],
    ["transition_to_program", { durationMs: 300, easing: "linear", kind: "stinger", swap: true }],
  ]);
  expect(TRANSITION_KINDS).toContain(kind);
});
