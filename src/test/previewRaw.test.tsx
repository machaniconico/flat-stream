import { act, cleanup, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { Modal } from "../components/ui";
import { CanvasStage } from "../components/CanvasStage";
import { createBrowserApi } from "../lib/browserEngine";
import { decodePreviewRaw } from "../lib/previewRaw";
import { createTauriApi, type StudioApi } from "../lib/studioApi";
import { resetStudio, useStudio } from "../store/studio";

// Same bytes as the fixture in engine/tests.rs.
const bytes = [
  70, 83, 80, 82, 1, 15, 36, 0, 2, 0, 0, 0, 1, 0, 0, 0, 8, 0, 0, 0,
  0, 0, 0, 64, 0, 0, 128, 62, 0, 0, 64, 63, 0, 0, 0, 63,
  255, 0, 0, 128, 0, 255, 0, 255,
];
const fixture = () => new Uint8Array(bytes).buffer;

beforeEach(() => {
  vi.stubGlobal("ImageData", class {
    constructor(
      readonly data: Uint8ClampedArray,
      readonly width: number,
      readonly height: number,
    ) {}
  });
});

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

it("invokes the binary command with the requested orientation and pane", async () => {
  const invoke = vi.fn((_command: string, _args?: Record<string, unknown>) => fixture());
  const api = createTauriApi(async <T,>(command: string, args?: Record<string, unknown>) =>
    invoke(command, args) as T);
  expect(await api.renderPreviewRaw!(true, true)).toEqual(fixture());
  expect(invoke).toHaveBeenCalledWith("render_preview_raw", { vertical: true, program: true });
});

it("decodes the Rust fixture with a zero-copy RGBA view and all metadata", () => {
  const packet = fixture();
  const { image, interpolating, masked, zoom } = decodePreviewRaw(packet);
  expect([image.width, image.height]).toEqual([2, 1]);
  expect(image.data.buffer).toBe(packet);
  expect(image.data.byteOffset).toBe(36);
  expect([...image.data]).toEqual(bytes.slice(36));
  expect(interpolating).toBe(true);
  expect(masked).toBe(true);
  expect(zoom).toEqual({ enabled: true, scale: 2, focus_x: 0.25, focus_y: 0.75, smoothing: 0.5 });

  const header = new DataView(packet);
  header.setUint8(5, 4);
  header.setFloat32(32, 0.05, true);
  expect(decodePreviewRaw(packet).zoom).toMatchObject({ enabled: false, smoothing: Math.fround(0.05) });
  new Uint8Array(packet).fill(0, 20, 36);
  header.setUint8(5, 0);
  expect(decodePreviewRaw(packet)).toMatchObject({ interpolating: false, masked: false, zoom: null });
});

it.each([
  ["empty", new ArrayBuffer(0)],
  ["short header", fixture().slice(0, 35)],
  ["truncated payload", fixture().slice(0, -1)],
  ["extra byte", new Uint8Array([...bytes, 0]).buffer],
])("rejects a packet with %s", (_label, packet) => {
  expect(() => decodePreviewRaw(packet)).toThrow();
});

it.each<[string, (header: DataView) => void]>([
  ["magic", (h) => h.setUint8(0, 0)],
  ["version", (h) => h.setUint8(4, 2)],
  ["header length", (h) => h.setUint16(6, 37, true)],
  ["reserved flags", (h) => h.setUint8(5, 0x8f)],
  ["enabled bit without zoom", (h) => h.setUint8(5, 8)],
  ["zero width", (h) => h.setUint32(8, 0, true)],
  ["zero height", (h) => h.setUint32(12, 0, true)],
  ["oversized width", (h) => h.setUint32(8, 961, true)],
  ["oversized height", (h) => h.setUint32(12, 961, true)],
  ["payload length", (h) => h.setUint32(16, 4, true)],
  ["NaN scale", (h) => h.setFloat32(20, NaN, true)],
  ["scale below range", (h) => h.setFloat32(20, 0.9, true)],
  ["scale above range", (h) => h.setFloat32(20, 3.1, true)],
  ["focus x", (h) => h.setFloat32(24, -0.1, true)],
  ["focus y", (h) => h.setFloat32(28, 1.1, true)],
  ["infinite smoothing", (h) => h.setFloat32(32, Infinity, true)],
  ["smoothing below range", (h) => h.setFloat32(32, 0.049, true)],
  ["smoothing above range", (h) => h.setFloat32(32, 1.1, true)],
  ["nonzero zoom fields without the flag", (h) => h.setUint8(5, 0)],
])("rejects an invalid %s", (_field, change) => {
  const packet = fixture();
  change(new DataView(packet));
  expect(() => decodePreviewRaw(packet)).toThrow();
});

function canvasContext(canvas: HTMLCanvasElement) {
  return {
    canvas,
    putImageData: vi.fn(),
    setTransform: vi.fn(),
    resetTransform: vi.fn(),
    clearRect: vi.fn(),
    fillStyle: "",
    fillRect: vi.fn(),
    drawImage: vi.fn(),
  };
}

describe("Tauri preview loop", () => {
  const contexts = new Map<HTMLCanvasElement, ReturnType<typeof canvasContext>>();
  const decode = vi.fn(async () => {});
  const jpeg = vi.fn(async () => ({ dataUrl: "data:image/jpeg;base64,AA==", width: 2, height: 1, interpolating: false, privacyMasked: true }));
  const raw = vi.fn<NonNullable<StudioApi["renderPreviewRaw"]>>();
  let api: StudioApi;

  const advance = (ms: number) => act(async () => { await vi.advanceTimersByTimeAsync(ms); });
  const offscreen = () => [...contexts.values()].filter(({ canvas }) => !canvas.isConnected);

  beforeEach(async () => {
    contexts.clear();
    decode.mockClear();
    jpeg.mockClear();
    raw.mockReset().mockImplementation(async () => fixture());
    const browser = createBrowserApi();
    await resetStudio(browser);
    api = { ...browser, backend: "tauri", renderPreviewFrame: jpeg, renderPreviewRaw: raw };
    useStudio.setState({ api });
    vi.useFakeTimers();
    vi.stubGlobal("Image", function () {
      return Object.assign(document.createElement("img"), { decode });
    });
    vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockImplementation(function (this: HTMLCanvasElement) {
      const context = canvasContext(this);
      contexts.set(this, context);
      return context as unknown as CanvasRenderingContext2D;
    });
  });

  function nativeApi() {
    const rect = vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockReturnValue(
      new DOMRect(12, 20, 320, 180),
    );
    let current: Awaited<ReturnType<NonNullable<StudioApi["getPreviewSurfaceStats"]>>>;
    const layout = vi.fn<NonNullable<StudioApi["setPreviewSurfaceLayout"]>>(async (l) => {
      current = { mode: "native", reason: null, generation: l.generation,
        presentedSeq: l.visible ? l.seq : 0, fps: 60, lastPresentAgeMs: 4 };
      return current;
    });
    const stats = vi.fn(async () => current);
    useStudio.setState({ api: { ...api, setPreviewSurfaceLayout: layout, getPreviewSurfaceStats: stats } });
    return { layout, stats, rect };
  }

  it("uses only stats IPC after presentation and closes both holes until the last modal closes", async () => {
    const { layout, stats } = nativeApi();
    useStudio.setState({ viewMode: "dual" });
    const view = (count: number) => <><CanvasStage />{Array.from({ length: count }, (_, i) =>
      <Modal key={i} title={String(i)} onClose={() => {}}>dialog</Modal>)}</>;
    const { rerender } = render(view(0));
    await advance(500);
    expect(layout.mock.calls[0]![0].panes.map((p) => p.vertical)).toEqual([false, true]);
    expect(stats).toHaveBeenCalledTimes(2);
    expect(document.body).toHaveClass("native-preview");
    expect(document.querySelectorAll(".native-pane")).toHaveLength(2);
    expect(screen.getByText("60 fps")).toBeInTheDocument();
    rerender(view(2));
    await advance(10);
    expect(document.body).not.toHaveClass("native-preview");
    expect(layout.mock.calls.at(-1)![0].visible).toBe(false);
    rerender(view(1));
    expect(layout.mock.calls.at(-1)![0].visible).toBe(false);
    rerender(view(0));
    await advance(20);
    expect(layout.mock.calls.at(-1)![0].visible).toBe(true);
    expect(document.body).toHaveClass("native-preview");
    expect(raw).not.toHaveBeenCalled();
    expect(jpeg).not.toHaveBeenCalled();
  });

  it("keeps raw preview while a pane overflows and resumes native after resize", async () => {
    const { layout, rect } = nativeApi();
    rect.mockReturnValue(new DOMRect(12, 20, 2000, 180));
    render(<CanvasStage />);
    await advance(500);
    expect(layout.mock.calls.at(-1)![0].visible).toBe(false);
    expect(document.body).not.toHaveClass("native-preview");
    expect(raw).toHaveBeenCalled();
    const calls = raw.mock.calls.length;
    await advance(100);
    expect(raw.mock.calls.length).toBeGreaterThan(calls);

    rect.mockReturnValue(new DOMRect(12, 20, 320, 180));
    await advance(50);
    expect(layout.mock.calls.at(-1)![0].visible).toBe(true);
    expect(document.body).toHaveClass("native-preview");
    raw.mockClear();
    await advance(500);
    expect(raw).not.toHaveBeenCalled();
  });

  it("keeps the pane opaque until this layout is presented", async () => {
    const { layout, stats } = nativeApi();
    const original = layout.getMockImplementation()!;
    layout.mockImplementationOnce(async (l) => ({ ...await original(l), presentedSeq: 0 }));
    render(<CanvasStage />);
    await advance(100);
    expect(document.body).not.toHaveClass("native-preview");
    expect(raw).not.toHaveBeenCalled();
    await advance(160);
    expect(stats).toHaveBeenCalledTimes(1);
    expect(document.body).toHaveClass("native-preview");
  });

  it("uses raw video when the layout command is unavailable", async () => {
    const { layout } = nativeApi();
    layout.mockRejectedValue(new Error("command not found"));
    render(<CanvasStage />);
    await advance(50);
    expect(document.body).not.toHaveClass("native-preview");
    expect(raw).toHaveBeenCalled();
  });

  it.each(["legacy", "error", "heartbeat", "timeout"])("returns to opaque raw preview on %s", async (reason) => {
    const { stats } = nativeApi();
    render(<CanvasStage />);
    await advance(20);
    expect(document.documentElement).toHaveClass("native-preview");
    const prior = await stats();
    if (reason === "timeout") stats.mockImplementation(() => new Promise(() => {}));
    else if (reason === "error") stats.mockRejectedValue(new Error("missing command"));
    else stats.mockResolvedValue({ ...prior, mode: reason === "legacy" ? "legacy" : "native",
      lastPresentAgeMs: reason === "heartbeat" ? 2000 : 0 });
    await advance(1300);
    expect(document.documentElement).not.toHaveClass("native-preview");
    expect(raw).toHaveBeenCalled();
  });

  it("draws both panes over black and reuses a canvas per pane and orientation", async () => {
    const state = useStudio.getState();
    const slide = state.project.slides[0]!;
    useStudio.setState({ studioMode: { ...state.studioMode, enabled: true, programSlide: slide } });
    const width = vi.spyOn(HTMLCanvasElement.prototype, "width", "set");
    render(<CanvasStage />);
    await advance(35);

    const preview = contexts.get(screen.getByRole("application", { name: /^PREVIEW/ }).querySelector("canvas")!)!;
    const program = contexts.get(screen.getByRole("img", { name: /^PROGRAM/ }).querySelector("canvas")!)!;
    const first = offscreen();
    expect(first).toHaveLength(2);
    for (const [i, context] of [preview, program].entries()) {
      expect(context.fillStyle).toBe("#000");
      expect(context.fillRect.mock.invocationCallOrder[0]).toBeLessThan(context.drawImage.mock.invocationCallOrder[0]!);
      expect(context.drawImage.mock.calls[0]?.[0]).toBe(first[i]!.canvas);
      expect(first[i]!.putImageData.mock.calls.length).toBeGreaterThan(1);
    }
    expect(width.mock.contexts.filter((canvas) => canvas === first[0]!.canvas)).toHaveLength(1);
    expect(raw).toHaveBeenCalledWith(false, false);
    expect(raw).toHaveBeenCalledWith(false, true);

    act(() => useStudio.setState({ viewMode: "portrait" }));
    await advance(35);
    expect(raw).toHaveBeenCalledWith(true, false);
    expect(raw).toHaveBeenCalledWith(true, true);
    expect(offscreen()).toHaveLength(4);
    const counts = first.map(({ putImageData }) => putImageData.mock.calls.length);

    act(() => useStudio.setState({ viewMode: "landscape" }));
    await advance(35);
    expect(offscreen()).toHaveLength(4);
    first.forEach(({ putImageData }, i) => {
      expect(putImageData.mock.calls.length).toBeGreaterThan(counts[i]!);
    });
    expect(jpeg).not.toHaveBeenCalled();
    expect(decode).not.toHaveBeenCalled();
  });

  it.each(["non-binary response", "unregistered command", "missing method"])("falls back on a %s", async (failure) => {
    if (failure === "non-binary response") raw.mockResolvedValue([] as unknown as ArrayBuffer);
    if (failure === "unregistered command") raw.mockRejectedValue("Command render_preview_raw not found");
    if (failure === "missing method") useStudio.setState({ api: { ...api, renderPreviewRaw: undefined } });
    render(<CanvasStage />);
    await advance(35);
    expect(raw).toHaveBeenCalledTimes(failure === "missing method" ? 0 : 1);
    expect(jpeg.mock.calls.length).toBeGreaterThan(1);
    expect(decode).toHaveBeenCalledTimes(jpeg.mock.calls.length);
    expect(offscreen()).toHaveLength(0);
  });

  it.each(["bad packet", "composition failure"])("retries a %s after two seconds without fallback", async (failure) => {
    if (failure === "bad packet") raw.mockResolvedValueOnce(new ArrayBuffer(0));
    else raw.mockRejectedValueOnce("Temporary composition failure");
    render(<CanvasStage />);
    await advance(0);
    expect(screen.getByRole("alert")).toHaveTextContent("2 秒ごとに再試行");
    expect(screen.getByText("0 fps")).toBeInTheDocument();
    await advance(1999);
    expect(raw).toHaveBeenCalledTimes(1);
    await advance(1);
    expect(raw).toHaveBeenCalledTimes(2);
    expect(screen.queryByRole("alert")).toBeNull();
    expect(screen.getByText("1 fps")).toBeInTheDocument();
    expect(jpeg).not.toHaveBeenCalled();
  });

  it("starts at least 45 preview requests in one second with 20 ms responses", async () => {
    useStudio.setState({ viewMode: "landscape" });
    raw.mockImplementation(() => new Promise((resolve) => {
      setTimeout(() => resolve(fixture()), 20);
    }));
    render(<CanvasStage />);
    await advance(1000);
    expect(raw.mock.calls.length).toBeGreaterThanOrEqual(45);
  });

  it("continues immediately after a late invoke and publishes FPS at 250 ms intervals", async () => {
    let resolve!: (packet: ArrayBuffer) => void;
    const promise = new Promise<ArrayBuffer>((finish) => { resolve = finish; });
    raw.mockReturnValueOnce(promise);
    const raf = vi.spyOn(globalThis, "requestAnimationFrame");
    render(<CanvasStage />);
    const paint = raf.mock.calls[0]![0];
    await advance(50);
    expect(raw).toHaveBeenCalledTimes(1);
    expect(raf.mock.calls.every(([callback]) => callback === paint)).toBe(true);

    await act(async () => { resolve(fixture()); });
    expect(raf.mock.calls.every(([callback]) => callback === paint)).toBe(true);
    expect(screen.getByText("1 fps")).toBeInTheDocument();
    await advance(1);
    expect(raw).toHaveBeenCalledTimes(2);
    await advance(239);
    expect(screen.getByText("1 fps")).toBeInTheDocument();
    await advance(32);
    expect(screen.queryByText("1 fps")).toBeNull();
  });

  it.each(["unmount", "API switch", "studio mode switch"])("ignores a pending response after %s", async (event) => {
    let resolve!: (packet: ArrayBuffer) => void;
    let finishCurrent!: (packet: ArrayBuffer) => void;
    raw.mockReturnValueOnce(new Promise((finish) => { resolve = finish; }));
    const current = vi.fn(() => new Promise<ArrayBuffer>((finish) => { finishCurrent = finish; }));
    const { unmount } = render(<CanvasStage />);
    expect(raw).toHaveBeenCalledTimes(1);
    if (event === "unmount") {
      unmount();
    } else if (event === "API switch") {
      act(() => useStudio.setState({ api: { ...api, renderPreviewRaw: current } }));
    } else {
      raw.mockImplementation((_, program) => program ? new Promise(() => {}) : current());
      act(() => useStudio.setState(({ studioMode }) => ({ studioMode: { ...studioMode, enabled: true } })));
    }
    await advance(32);
    expect(current).not.toHaveBeenCalled();
    await act(async () => { resolve(fixture()); });
    const written = () => offscreen().filter(({ putImageData }) => putImageData.mock.calls.length > 0);
    expect(written()).toHaveLength(0);
    if (event !== "unmount") expect(screen.getByText("0 fps")).toBeInTheDocument();
    await advance(32);
    const expectedCalls = event === "unmount" ? 0 : 1;
    expect(current).toHaveBeenCalledTimes(expectedCalls);
    if (expectedCalls) {
      await act(async () => { finishCurrent(fixture()); });
      expect(written()).toHaveLength(1);
      expect(screen.getByText("1 fps")).toBeInTheDocument();
    }
    if (event !== "studio mode switch") expect(raw).toHaveBeenCalledTimes(1);
    expect(jpeg).not.toHaveBeenCalled();
  });

  it.each(["unmount", "API switch"])("cancels a queued preview rAF after %s", async (event) => {
    const raf = vi.spyOn(globalThis, "requestAnimationFrame");
    const cancel = vi.spyOn(globalThis, "cancelAnimationFrame");
    const { unmount } = render(<CanvasStage />);
    await advance(0);
    const queuedFrame = raf.mock.results.at(-1)?.value;
    expect(queuedFrame).toBeDefined();
    if (event === "unmount") unmount();
    else act(() => useStudio.setState({ api: { ...api, renderPreviewRaw: () => new Promise(() => {}) } }));
    expect(cancel).toHaveBeenCalledWith(queuedFrame);
    await advance(35);
    expect(raw).toHaveBeenCalledTimes(1);
  });

  it("clears a queued immediate preview continuation on unmount", async () => {
    const timeout = vi.spyOn(globalThis, "setTimeout");
    const clear = vi.spyOn(globalThis, "clearTimeout");
    raw.mockImplementationOnce(() => new Promise((resolve) => {
      setTimeout(() => resolve(fixture()), 20);
    }));
    const { unmount } = render(<CanvasStage />);
    await advance(20);
    expect(timeout).toHaveBeenLastCalledWith(expect.any(Function), 0);
    const continuation = timeout.mock.results.at(-1)?.value;
    unmount();
    expect(clear).toHaveBeenCalledWith(continuation);
    await advance(35);
    expect(raw).toHaveBeenCalledTimes(1);
  });

  it.each(["unmount", "API switch"])("clears a queued error retry after %s", async (event) => {
    const timeout = vi.spyOn(globalThis, "setTimeout");
    const clear = vi.spyOn(globalThis, "clearTimeout");
    raw.mockRejectedValueOnce("Temporary composition failure");
    const { unmount } = render(<CanvasStage />);
    await advance(0);
    const retry = timeout.mock.calls.findIndex(([, delay]) => delay === 2000);
    expect(retry).toBeGreaterThanOrEqual(0);
    if (event === "unmount") unmount();
    else act(() => useStudio.setState({ api: { ...api, renderPreviewRaw: () => new Promise(() => {}) } }));
    expect(clear).toHaveBeenCalledWith(timeout.mock.results[retry]!.value);
    await advance(2000);
    expect(raw).toHaveBeenCalledTimes(1);
    expect(screen.queryByRole("alert")).toBeNull();
  });
});
