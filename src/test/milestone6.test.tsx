import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, it, vi } from "vitest";
import App from "../App";
import { AudioMatrix } from "../components/AudioMatrix";
import { Cockpit } from "../components/Cockpit";
import { SettingsModal } from "../components/SettingsModal";
import { StatusBar } from "../components/StatusBar";
import { TopBar } from "../components/TopBar";
import { createBrowserApi } from "../lib/browserEngine";
import { composeProgram, viewTransform } from "../lib/compositor";
import { parseProject, serializeProject } from "../lib/projectJson";
import { flushWrites, resetStudio, useStudio } from "../store/studio";
import fixture from "./fixtures/rust-core.json";

const state = useStudio.getState;
const button = (name: string) => screen.getByRole("button", { name });
beforeEach(async () => {
  localStorage.clear();
  await resetStudio(createBrowserApi());
});

it("restores omitted Rust defaults and preserves the legacy wire format", () => {
  for (const preset of Object.values(fixture.presets)) {
    const project = parseProject(JSON.stringify(preset));
    expect(project).toMatchObject({
      smart_zoom: { enabled: false, scale: 2, focus_x: 0.5, focus_y: 0.5, smoothing: 0.2 },
      keystroke_overlay: { enabled: false, position: "bottom_center", font_size: 28, fade_ms: 1500 },
      auto_highlight: { enabled: false, audio_peak_db: -6, chat_rate_per_min: 12, cooldown_sec: 30 },
      output: { record_audio_tracks: 1 },
    });
    expect(project.audio_sources.every((s) => s.record_tracks === 1)).toBe(true);
    expect(JSON.parse(serializeProject(project))).toEqual(preset);
  }
});

it("sanitizes non-finite values, bounds, positions and six-bit masks", () => {
  const parse = (scale: number) => parseProject(JSON.stringify({
    smart_zoom: { scale, focus_x: -1, focus_y: 4, smoothing: 0 },
    keystroke_overlay: { position: "top", font_size: 100, fade_ms: 0 },
    auto_highlight: { audio_peak_db: -50, chat_rate_per_min: 555, cooldown_sec: 0 },
    audio_sources: [{ id: "mic", name: "Mic", record_tracks: 192 }],
    output: { record_audio_tracks: 128 },
  }));
  expect(parse(5)).toMatchObject({
    smart_zoom: { scale: 3, focus_x: 0, focus_y: 1, smoothing: 0.05 },
    keystroke_overlay: { position: "bottom_center", font_size: 48, fade_ms: 500 },
    auto_highlight: { audio_peak_db: -30, chat_rate_per_min: 300, cooldown_sec: 5 },
    audio_sources: [{ record_tracks: 0 }], output: { record_audio_tracks: 1 },
  });
  expect(parse(NaN).smart_zoom?.scale).toBe(1);
  expect(parseProject('{"smart_zoom":{"focus_x":1e400},"auto_highlight":{"audio_peak_db":-1e400}}'))
    .toMatchObject({ smart_zoom: { focus_x: 0.5 }, auto_highlight: { audio_peak_db: -6 } });
});

it("routes all six source tracks independently, including no tracks", async () => {
  render(<AudioMatrix />);
  const source = state().project.audio_sources[0]!;
  const channel = within(screen.getByRole("listitem", { name: source.name }));
  fireEvent.click(channel.getByRole("button", { name: "詳細 DSP / 同期" }));
  let mask = 1;
  for (let n = 1; n <= 6; n++) {
    const track = channel.getByRole("button", { name: `Track ${n}` });
    fireEvent.click(track);
    mask ^= 1 << (n - 1);
    expect(track).toHaveAttribute("aria-pressed", String(n !== 1));
    expect(state().project.audio_sources[0]?.record_tracks).toBe(mask);
  }
  await flushWrites();
  expect((await state().api.getProject()).audio_sources[0]?.record_tracks).toBe(62);
});

it("keeps the last output track and saves the selected mask", async () => {
  const close = vi.fn();
  render(<SettingsModal onClose={close} />);
  const first = button("Track 1");
  fireEvent.click(first);
  expect(first).toHaveAttribute("aria-pressed", "true");
  for (let n = 2; n <= 6; n++) fireEvent.click(button(`Track ${n}`));
  fireEvent.click(first);
  expect(first).toHaveAttribute("aria-pressed", "false");
  fireEvent.click(button("設定を保存"));
  await waitFor(() => expect(close).toHaveBeenCalled());
  expect(state().project.output.record_audio_tracks).toBe(62);
  expect((await state().api.getProject()).output.record_audio_tracks).toBe(62);
});

it("recovers from camera failure and toggles VCAM by keyboard without starting replay", async () => {
  const user = userEvent.setup();
  const start = vi.spyOn(state().api, "startVirtualCamera").mockRejectedValueOnce("device busy");
  render(<><TopBar /><StatusBar /></>);
  const toggle = button("仮想カメラ");
  fireEvent.click(toggle);
  expect(toggle).toBeDisabled();
  await waitFor(() => expect(toggle).toBeEnabled());
  expect(state().toasts.at(-1)?.message).toContain("device busy");
  expect(screen.queryByText("VCAM")).toBeNull();
  toggle.focus();
  await user.keyboard(" ");
  expect(await screen.findByText("VCAM")).toHaveAttribute("title", "/dev/video10");
  expect(start).toHaveBeenCalledTimes(2);
  expect(toggle).toHaveAttribute("aria-pressed", "true");
  expect(state().output?.highlightSeconds).toBe(0);
  await user.click(toggle);
  await waitFor(() => expect(screen.queryByText("VCAM")).toBeNull());
  expect(state().output?.virtualCameraDevice).toBeNull();
});

it("persists director edits without losing the selected slide", async () => {
  const id = state().project.slides[1]!.id;
  await state().selectSlide(id);
  render(<Cockpit />);
  fireEvent.click(button("解説・AI ディレクター"));
  for (const label of ["スマートズーム", "キーストローク表示 HUD", "自動ハイライト検知"]) {
    fireEvent.click(screen.getByLabelText(label));
  }
  for (const [label, value] of Object.entries({
    "倍率": "2.6", "フォーカス X": "0.8", "フォーカス Y": "0.1",
    "音声ピーク (dB)": "-12", "チャット急増 (件/分)": "18",
  })) {
    const input = screen.getByLabelText(label);
    fireEvent.change(input, { target: { value } });
    fireEvent.blur(input);
  }
  fireEvent.click(button("右下"));
  await flushWrites();
  const expected = {
    smart_zoom: { enabled: true, scale: 2.6, focus_x: 0.8, focus_y: 0.1 },
    keystroke_overlay: { enabled: true, position: "bottom_right" },
    auto_highlight: { enabled: true, audio_peak_db: -12, chat_rate_per_min: 18 },
  };
  expect(state().currentSlideId).toBe(id);
  expect(state().project).toMatchObject(expected);
  expect(parseProject((await state().exportJson())!)).toMatchObject(expected);
});

it("keeps password and editable input private and expires only the latest combo", async () => {
  const onKeystroke = vi.fn();
  await resetStudio(createBrowserApi({ onKeystroke }));
  state().updateKeystrokeOverlay({ enabled: true, fade_ms: 500 });
  await flushWrites();
  vi.useFakeTimers();
  try {
    render(<><App /><input type="password" aria-label="secret" /><textarea aria-label="edit" /></>);
    for (const name of ["secret", "edit"]) fireEvent.keyDown(screen.getByLabelText(name), { key: "q" });
    expect(onKeystroke).not.toHaveBeenCalled();
    fireEvent.keyDown(window, { key: "q", ctrlKey: true });
    expect(onKeystroke).toHaveBeenCalledWith("Ctrl+Q");
    act(() => vi.advanceTimersByTime(300));
    fireEvent.keyDown(window, { key: "b" });
    act(() => vi.advanceTimersByTime(200));
    expect(state().keystroke?.text).toBe("B");
    act(() => vi.advanceTimersByTime(300));
    expect(state().keystroke).toBeNull();
  } finally {
    vi.useRealTimers();
  }
});

it("clamps the zoom crop and paints the fading HUD in output coordinates", () => {
  const project = state().project;
  const slide = { ...project.slides[0]!, layers: [] };
  const ctx = {
    save: vi.fn(), restore: vi.fn(), beginPath: vi.fn(), roundRect: vi.fn(), fill: vi.fn(),
    fillText: vi.fn(), fillRect: vi.fn(), measureText: () => ({ width: 100 }), globalAlpha: 1,
  };
  const timestamp = 10000;
  vi.spyOn(Date, "now").mockReturnValue(timestamp + 1250);
  const { width, height } = project.dual_canvas.landscape;
  for (const position of ["bottom_left", "bottom_center", "bottom_right"] as const) {
    const zoomed = { ...project, smart_zoom: { ...project.smart_zoom!, enabled: true, focus_x: 1, focus_y: 0 },
      keystroke_overlay: { ...project.keystroke_overlay!, enabled: true, position } };
    expect(viewTransform(zoomed, false)).toMatchObject({ scale: 2, offsetX: -width, offsetY: 0 });
    composeProgram(ctx as unknown as CanvasRenderingContext2D, {
      project: zoomed, slide, time: 0, subtitle: { state: "slide" }, subtitleEnabled: false,
      vertical: false, keystroke: { timestamp, text: "Ctrl+Q" },
    });
    expect(ctx.globalAlpha).toBeCloseTo(0.5);
    expect(ctx.fillText).toHaveBeenLastCalledWith("Ctrl+Q",
      position === "bottom_left" ? 74 : position === "bottom_center" ? width / 2 : width - 74, height - 34, 100);
  }
});

it("shares the cooldown across audio peaks and chat arrivals, excluding the 60s boundary", async () => {
  let now = 0;
  await resetStudio(createBrowserApi({ now: () => now }));
  state().updateAutoHighlight({ enabled: true, audio_peak_db: -30, chat_rate_per_min: 2 });
  await state().startReplayBuffer();
  now = 100;
  await state().pollOutput();
  expect(state().project.highlights.map((m) => m.label)).toEqual(["Audio peak"]);
  for (const s of state().project.audio_sources) state().patchAudio(s.id, { muted: true });
  await state().api.simulateComment();
  await state().api.simulateComment();
  await flushWrites();
  now += 29999;
  await state().pollOutput();
  expect(state().project.highlights).toHaveLength(1);
  now++;
  await state().pollOutput();
  now += 30000;
  await state().pollOutput();
  expect(state().project.highlights.map((m) => m.label)).toEqual(["Audio peak", "Chat surge"]);
});

it("restores selection after a native-style settings import and rolls back failed writes", async () => {
  const api = createBrowserApi();
  delete api.updateDirector;
  await resetStudio(api);
  const id = state().project.slides[1]!.id;
  await state().selectSlide(id);
  const select = vi.spyOn(api, "selectSlide");
  const load = vi.spyOn(api, "importProjectJson");
  state().updateSmartZoom({ scale: 3 });
  state().updateKeystrokeOverlay({ enabled: true });
  await flushWrites();
  expect(load).toHaveBeenCalledTimes(1);
  expect(select).toHaveBeenCalledWith(id);
  expect(await api.getProject()).toMatchObject({ smart_zoom: { scale: 3 }, keystroke_overlay: { enabled: true } });
  load.mockRejectedValueOnce("offline");
  state().updateSmartZoom({ scale: 1.5 });
  await flushWrites();
  expect(state().project.smart_zoom?.scale).toBe(3);
  expect(state().toasts.at(-1)?.message).toContain("offline");
  await state().toggleVirtualCamera("/dev/video12");
  expect(state().output?.virtualCameraDevice).toBe("/dev/video12");
  render(<Cockpit />);
  fireEvent.click(button("解説・AI ディレクター"));
  expect(screen.getByLabelText("倍率")).toBeDisabled();
  await act(async () => state().toggleVirtualCamera());
  expect(screen.getByLabelText("倍率")).toBeEnabled();
});

it("detects audio only on tracks selected for recording", async () => {
  let now = 1000;
  const api = createBrowserApi({ now: () => now });
  const project = await api.getProject();
  project.output.record_audio_tracks = 32;
  project.auto_highlight = { ...project.auto_highlight!, enabled: true, audio_peak_db: -30 };
  await api.importProjectJson(serializeProject(project));
  await api.startRecording("track6.mp4");
  now += 500;
  await api.getOutputStats();
  expect((await api.getProject()).highlights).toHaveLength(0);
  await api.updateAudioSource({ ...project.audio_sources[0]!, record_tracks: 32, gain_db: 24 });
  now += 500;
  await api.getOutputStats();
  expect((await api.getProject()).highlights).toMatchObject([{ label: "Audio peak" }]);
});

it("describes the simulated camera without claiming a detected device", async () => {
  const camera = await state().api.getVirtualCameraCapability();
  expect(camera).toMatchObject({ available: false, detectedDevices: [], defaultDevice: "/dev/video10" });
  render(<TopBar />);
  expect(button("仮想カメラ")).toHaveAccessibleDescription(/デモ/);
  expect(button("仮想カメラ")).toBeEnabled();
});

it("rechecks native camera setup on start and always allows stopping", async () => {
  const api = createBrowserApi();
  const camera = {
    backend: "macOsCoreMediaIo" as const, available: false, defaultDevice: "Flat Stream Virtual Camera",
    detectedDevices: [] as string[], setupHint: "CoreMediaIO を有効にしてください。",
  };
  const getVirtualCameraCapability = vi.fn().mockResolvedValue(camera);
  const startVirtualCamera = vi.fn(() => api.startVirtualCamera(camera.defaultDevice));
  await resetStudio({ ...api, backend: "tauri", getVirtualCameraCapability, startVirtualCamera });
  render(<TopBar />);
  const toggle = button("仮想カメラ");
  expect(toggle).toHaveAccessibleDescription(camera.setupHint);
  fireEvent.click(toggle);
  await waitFor(() => expect(toggle).toBeEnabled());
  expect(state().toasts.at(-1)?.message).toBe(camera.setupHint);
  expect(startVirtualCamera).not.toHaveBeenCalled();
  getVirtualCameraCapability.mockResolvedValue({ ...camera, available: true, setupHint: null });
  fireEvent.click(toggle);
  await waitFor(() => expect(toggle).toHaveAttribute("aria-pressed", "true"));
  expect(toggle).toHaveAccessibleDescription(/Flat Stream Virtual Camera/);
  const calls = getVirtualCameraCapability.mock.calls.length;
  fireEvent.click(toggle);
  await waitFor(() => expect(toggle).toHaveAttribute("aria-pressed", "false"));
  expect(getVirtualCameraCapability).toHaveBeenCalledTimes(calls);
});

it("starts the Windows shared-memory camera when DirectShow discovery finds no device", async () => {
  const api = createBrowserApi();
  const defaultDevice = "Unity Video Capture";
  const getVirtualCameraCapability = vi.fn().mockResolvedValue({
    backend: "windowsSharedMemory",
    available: false,
    defaultDevice,
    detectedDevices: [],
    setupHint: "DirectShow のデバイスを自動検出できませんでした。",
  });
  const startVirtualCamera = vi.fn(() => api.startVirtualCamera(defaultDevice));
  await resetStudio({ ...api, backend: "tauri", getVirtualCameraCapability, startVirtualCamera });
  render(<TopBar />);
  const toggle = button("仮想カメラ");
  fireEvent.click(toggle);
  await waitFor(() => expect(toggle).toHaveAttribute("aria-pressed", "true"));
  expect(startVirtualCamera).toHaveBeenCalledExactlyOnceWith(null);
  expect(state().output?.virtualCameraDevice).toBe(defaultDevice);
});
