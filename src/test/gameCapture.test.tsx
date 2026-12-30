import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { act, cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, expect, it, vi } from "vitest";
import { LayerPanel } from "../components/LayerPanel";
import { createBrowserApi } from "../lib/browserEngine";
import { createTauriApi, type StudioApi } from "../lib/studioApi";
import type {
  GameCaptureCapability,
  GameCaptureStartRequest,
  GameCaptureStatus,
  Layer,
  VideoCaptureTarget,
} from "../lib/types";
import { currentSlide, resetStudio, useStudio } from "../store/studio";

const WINDOW_MODE = "ウィンドウキャプチャ";
const AUTO_MODE = "ゲームキャプチャ（自動：フック失敗時は WGC へ安全フォールバック）";
const MODE_GROUP = "キャプチャ方式";
const STATUS_LABEL = "ゲームキャプチャ状態";
const STOP_LABEL = "自動モードを終了";
const FALLBACK = "WGC で安全にキャプチャ中";
const ACTION_ERROR = "ゲームキャプチャの操作に失敗しました。";

const target: VideoCaptureTarget = {
  id: "game",
  kind: "window",
  sourceSpec: "wgc:window:0x1a",
  name: "Sample Game",
  width: 1280,
  height: 720,
};
const legacy: VideoCaptureTarget = {
  id: "legacy",
  kind: "window",
  sourceSpec: "window-42",
  name: "Legacy Window",
};
const layer: Layer = {
  id: "s7-game",
  name: target.name,
  group_id: null,
  kind: { kind: "window", source_id: target.sourceSpec, title: target.name },
  transform: {
    x: 0, y: 0, width: 1280, height: 720, opacity: 1, corner_radius: 0,
    rotation: 0, z_index: 0, visible: true, locked: false, blur_radius: 0,
    crop: { left: 0, top: 0, right: 0, bottom: 0 },
  },
};
const supported: GameCaptureCapability = {
  available: true, wgcAvailable: true, hookAvailable: false, defaultMode: "auto", reason: null,
};
const unsupported: GameCaptureCapability = {
  available: false, wgcAvailable: false, hookAvailable: false,
  defaultMode: "auto", reason: "unsupported_platform",
};
const idle: GameCaptureStatus = { generation: 0, mode: "auto", state: "idle", reason: null };
const starting: GameCaptureStatus = { generation: 1, mode: "auto", state: "starting", reason: null };
const fallback: GameCaptureStatus = {
  generation: 1, mode: "auto", state: "wgc_fallback", reason: "unsigned_hook",
};
const stopped: GameCaptureStatus = { ...idle, generation: 1 };

const state = useStudio.getState;
const layers = () => currentSlide(state())!.layers;
const picker = () => within(screen.getByRole("dialog", { name: "ウィンドウを選択" }));
const search = () => picker().getByRole("searchbox", { name: "ウィンドウを検索" });
const list = () => picker().getByRole("listbox", { name: "開いているウィンドウ" });
const confirm = () => picker().getByRole("button", { name: "追加" });
const live = () => picker().getByRole("status", { name: STATUS_LABEL });
const option = (name: string) => within(list()).getByRole("option", { name: new RegExp(name) });

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (error: unknown) => void;
  const promise = new Promise<T>((ok, fail) => {
    resolve = ok;
    reject = fail;
  });
  return { promise, resolve, reject };
}

async function setupDesktop(options: {
  availability?: Promise<GameCaptureCapability>;
  withPrivacy?: boolean;
} = {}) {
  const browser = createBrowserApi();
  if (options.withPrivacy) {
    const project = await browser.getProject();
    await browser.addLayer(project.slides[0]!.id, {
      ...layer,
      id: "privacy-mask",
      name: "Privacy mask",
      group_id: "privacy",
      kind: { kind: "color_card", color: "#008000" },
    });
  }
  const persist = async ({ slideId, layer: newLayer }: GameCaptureStartRequest) => {
    await browser.addLayer(slideId, newLayer);
    return starting;
  };
  const api: StudioApi = {
    ...browser,
    backend: "tauri",
    listVideoTargets: vi.fn().mockResolvedValue([target, legacy]),
    getSystemCapabilities: async () => ({
      ...await browser.getSystemCapabilities(),
      gameCaptureAvailable: true,
    }),
    getGameCaptureCapability: vi.fn(() => options.availability ?? Promise.resolve(supported)),
    getGameCaptureStatus: vi.fn().mockResolvedValue(idle),
    startGameCapture: vi.fn(persist),
    stopGameCapture: vi.fn().mockResolvedValue(stopped),
    addLayer: vi.fn(browser.addLayer),
  };
  await resetStudio(api);
  return { api, persist };
}

async function openPicker() {
  const view = render(<LayerPanel />);
  await act(async () => {
    fireEvent.click(screen.getByRole("button", { name: "ウィンドウ" }));
  });
  return view;
}

async function advance(ms: number) {
  await act(async () => {
    await vi.advanceTimersByTimeAsync(ms);
  });
}

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.restoreAllMocks();
});

it("maps_exact_game_capture_invoke_contract", async () => {
  const request: GameCaptureStartRequest = { slideId: "first", layer, mode: "auto" };
  const invoke = vi.fn()
    .mockResolvedValueOnce(supported)
    .mockResolvedValueOnce(idle)
    .mockResolvedValueOnce(starting)
    .mockResolvedValueOnce(stopped);
  const api = createTauriApi(invoke);

  expect(await api.getGameCaptureCapability()).toStrictEqual({
    available: true, wgcAvailable: true, hookAvailable: false, defaultMode: "auto", reason: null,
  });
  expect(await api.getGameCaptureStatus()).toStrictEqual({
    generation: 0, mode: "auto", state: "idle", reason: null,
  });
  expect(await api.startGameCapture(request)).toStrictEqual({
    generation: 1, mode: "auto", state: "starting", reason: null,
  });
  expect(await api.stopGameCapture()).toStrictEqual({
    generation: 1, mode: "auto", state: "idle", reason: null,
  });
  expect(invoke.mock.calls).toStrictEqual([
    ["get_game_capture_capability"],
    ["get_game_capture_status"],
    ["start_game_capture", { request: { slideId: "first", layer, mode: "auto" } }],
    ["stop_game_capture"],
  ]);

  const fixture = readFileSync(`${process.cwd()}/src/test/fixtures/rust-core.json`);
  expect(createHash("sha256").update(fixture).digest("hex"))
    .toBe("67d323ecdfc581dded765cf729b3c9df0f3aeb2bab44e66502b2f0bcdb58468c");
});

it("browser_game_capture_is_always_unavailable", async () => {
  const api = createBrowserApi();
  vi.spyOn(api, "listVideoTargets").mockResolvedValue([legacy]);
  await resetStudio(api);
  const slideId = state().currentSlideId!;
  const before = layers().length;
  const project = await api.getProject();
  expect(await api.getGameCaptureCapability()).toStrictEqual(unsupported);
  expect((await api.getSystemCapabilities()).gameCaptureAvailable).toBe(false);

  const initial = await api.getGameCaptureStatus();
  expect(initial).toStrictEqual(idle);
  for (const request of [{ slideId, layer }, { slideId, layer, mode: "auto" as const }]) {
    await expect(api.startGameCapture(request)).rejects.toBe("GAME_CAPTURE_UNAVAILABLE");
  }
  const stop = await api.stopGameCapture();
  const after = await api.getGameCaptureStatus();
  expect(stop).toStrictEqual(idle);
  expect(after).toStrictEqual(idle);
  expect(stop).not.toBe(initial);
  expect(after).not.toBe(initial);
  expect(after).not.toBe(stop);
  expect(await api.getProject()).toStrictEqual(project);
  expect(layers()).toHaveLength(before);

  const user = userEvent.setup();
  await openPicker();
  expect(picker().queryByRole("radio", { name: AUTO_MODE })).not.toBeInTheDocument();
  await user.click(option(legacy.name));
  await user.click(confirm());
  expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  expect(layers()).toHaveLength(before + 1);
  expect(layers().at(-1)?.kind).toStrictEqual({
    kind: "window", source_id: legacy.sourceSpec, title: legacy.name,
  });
});

it("selects_auto_in_capable_picker_and_adds_with_keyboard", async () => {
  const availability = deferred<GameCaptureCapability>();
  const { api, persist } = await setupDesktop({ availability: availability.promise, withPrivacy: true });
  const inFlight = deferred<void>();
  const previousPoll = deferred<GameCaptureStatus>();
  vi.mocked(api.getGameCaptureStatus).mockReturnValueOnce(previousPoll.promise);
  vi.mocked(api.startGameCapture).mockImplementation(async (request) => {
    await inFlight.promise;
    return persist(request);
  });
  const before = layers().length;
  const user = userEvent.setup();
  await openPicker();

  expect(search()).toBeVisible();
  expect(search()).toHaveFocus();
  await user.click(option(legacy.name));
  expect(confirm()).toBeEnabled();
  await act(async () => availability.resolve(supported));
  const modes = within(picker().getByLabelText(MODE_GROUP));
  expect(modes.getByRole("radio", { name: WINDOW_MODE })).not.toBeChecked();
  expect(modes.getByRole("radio", { name: AUTO_MODE })).toBeChecked();
  expect(confirm()).toBeDisabled();
  expect(picker().getByRole("button", { name: "未指定のまま追加" })).toBeEnabled();

  await user.click(search());
  await user.type(search(), "Sample");
  await user.keyboard("{ArrowDown}");
  expect(list()).toHaveFocus();
  expect(within(list()).getByRole("option", { selected: true })).toHaveTextContent(target.name);

  fireEvent.keyDown(list(), { key: "Enter", isComposing: true });
  fireEvent.keyDown(list(), { key: "Enter", keyCode: 229 });
  expect(api.startGameCapture).not.toHaveBeenCalled();
  await user.keyboard("{Enter}");
  expect(picker().getByRole("button", { name: "追加中…" })).toBeDisabled();
  await user.dblClick(option(target.name));
  await user.keyboard("{Enter}");
  expect(api.startGameCapture).toHaveBeenCalledTimes(1);
  expect(api.addLayer).not.toHaveBeenCalled();
  expect(layers()).toHaveLength(before);

  const [request] = vi.mocked(api.startGameCapture).mock.calls[0]!;
  expect(request.slideId).toBe(state().currentSlideId);
  expect(request.mode ?? "auto").toBe("auto");
  expect(request.layer).toMatchObject({
    id: expect.any(String), name: target.name,
    kind: { kind: "window", source_id: target.sourceSpec, title: target.name },
  });
  await act(async () => inFlight.resolve());
  expect(screen.getByRole("dialog", { name: "ウィンドウを選択" })).toBeVisible();
  expect(layers()).toHaveLength(before + 1);
  const added = layers().find(({ id }) => id === request.layer.id)!;
  const mask = layers().find(({ id }) => id === "privacy-mask")!;
  expect(added.kind).toStrictEqual(request.layer.kind);
  expect(mask.transform.z_index).toBeGreaterThan(added.transform.z_index);
  await act(async () => previousPoll.resolve(stopped));
  expect(live()).toHaveTextContent(/^ゲームキャプチャを開始中…$/);
  await user.keyboard("{Escape}");
  expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  expect(api.stopGameCapture).not.toHaveBeenCalled();

  await user.click(screen.getByRole("button", { name: "ウィンドウ" }));
  expect(picker().getByRole("radio", { name: AUTO_MODE })).toBeChecked();
  await user.click(picker().getByRole("button", { name: "未指定のまま追加" }));
  expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  expect(api.startGameCapture).toHaveBeenCalledTimes(1);
  expect(api.addLayer).toHaveBeenCalledTimes(1);
  expect(layers()).toHaveLength(before + 2);
});

it("announces_wgc_only_after_live_status_and_stops", async () => {
  const { api } = await setupDesktop();
  vi.useFakeTimers();
  const poll = vi.mocked(api.getGameCaptureStatus);
  const waiting = deferred<GameCaptureStatus>();
  poll.mockReturnValueOnce(waiting.promise);
  await openPicker();

  const region = live();
  expect(region.textContent).toBe("");
  expect(region).toHaveAttribute("aria-label", STATUS_LABEL);
  expect(region).toHaveAttribute("aria-live", "polite");
  expect(region).toHaveAttribute("aria-atomic", "true");
  expect(poll).toHaveBeenCalledTimes(1);
  await advance(500);
  expect(poll).toHaveBeenCalledTimes(1);
  await act(async () => waiting.resolve(starting));
  expect(region).toHaveTextContent(/^ゲームキャプチャを開始中…$/);

  poll.mockResolvedValueOnce({ ...starting, state: "hook_active" });
  await advance(249);
  expect(poll).toHaveBeenCalledTimes(1);
  expect(picker().queryByText(FALLBACK)).not.toBeInTheDocument();
  await advance(1);
  expect(region).toHaveTextContent(/^ゲームキャプチャ中$/);
  poll.mockResolvedValueOnce({ ...fallback, state: "wgc_starting" });
  await advance(250);
  expect(region).toHaveTextContent(/^WGC を開始中…$/);
  expect(picker().queryByText(FALLBACK)).not.toBeInTheDocument();
  poll.mockResolvedValueOnce(fallback);
  await advance(250);
  expect(live()).toBe(region);
  expect(region).toHaveTextContent(/^WGC で安全にキャプチャ中$/);
  expect(region).toHaveAccessibleName(STATUS_LABEL);

  poll.mockRejectedValueOnce(new Error("secret-driver-output"));
  await advance(250);
  expect(region).toHaveTextContent(/^WGC で安全にキャプチャ中$/);
  expect(picker().queryByText(/secret-driver-output/)).not.toBeInTheDocument();

  const pending = deferred<GameCaptureStatus>();
  vi.mocked(api.stopGameCapture).mockReturnValueOnce(pending.promise);
  const stop = picker().getByRole("button", { name: STOP_LABEL });
  stop.focus();
  fireEvent.click(stop);
  expect(stop).toBeDisabled();
  fireEvent.click(stop);
  expect(api.stopGameCapture).toHaveBeenCalledTimes(1);
  await act(async () => pending.resolve(stopped));
  expect(region.textContent).toBe("");
  expect(picker().queryByRole("button", { name: STOP_LABEL })).not.toBeInTheDocument();
  expect(search()).toHaveFocus();
  await act(async () => fireEvent.keyDown(search(), { key: "Escape" }));
  const callsAtClose = poll.mock.calls.length;
  await advance(1000);
  expect(poll).toHaveBeenCalledTimes(callsAtClose);
});

it("ignores_late_status_and_never_prints_native_errors", async () => {
  const { api } = await setupDesktop();
  const before = layers().length;
  vi.useFakeTimers();

  const old = deferred<GameCaptureStatus>();
  const poll = vi.mocked(api.getGameCaptureStatus);
  poll.mockResolvedValueOnce(fallback).mockReturnValueOnce(old.promise);
  const view = await openPicker();
  expect(live()).toHaveTextContent(FALLBACK);
  await advance(250);
  expect(poll).toHaveBeenCalledTimes(2);

  await act(async () => fireEvent.click(picker().getByRole("button", { name: STOP_LABEL })));
  expect(live().textContent).toBe("");
  await act(async () => old.resolve(fallback));
  expect(live().textContent).toBe("");
  expect(picker().queryByRole("button", { name: STOP_LABEL })).not.toBeInTheDocument();

  const error = "C:\\Users\\PrivateAccount\\capture.exe --session-dir /home/private/session HWND=0xdead";
  vi.mocked(api.startGameCapture).mockRejectedValueOnce(new Error(error));
  await act(async () => fireEvent.click(option(target.name)));
  await act(async () => fireEvent.click(confirm()));
  const alert = picker().getByRole("alert");
  expect(alert).toHaveTextContent(/^ゲームキャプチャの操作に失敗しました。$/);
  expect(alert.textContent).toBe(ACTION_ERROR);
  expect(screen.queryByText(/PrivateAccount|HWND=|session-dir/)).not.toBeInTheDocument();
  expect(layers()).toHaveLength(before);
  expect(api.addLayer).not.toHaveBeenCalled();

  poll.mockResolvedValueOnce({ ...stopped, state: "unavailable", reason: "wgc_unavailable" });
  await advance(250);
  expect(live()).toHaveTextContent(/^ゲームキャプチャを利用できません。$/);

  const afterUnmount = deferred<GameCaptureStatus>();
  poll.mockReturnValueOnce(afterUnmount.promise);
  const beforeUnmountPoll = poll.mock.calls.length;
  await advance(250);
  expect(poll).toHaveBeenCalledTimes(beforeUnmountPoll + 1);
  view.unmount();
  await act(async () => afterUnmount.resolve(fallback));
  await advance(1000);
  expect(screen.queryByRole("status", { name: STATUS_LABEL })).not.toBeInTheDocument();
  expect(poll).toHaveBeenCalledTimes(beforeUnmountPoll + 1);

  const previousApiPoll = deferred<GameCaptureStatus>();
  poll.mockReturnValueOnce(previousApiPoll.promise);
  await openPicker();
  const replacementPoll = vi.fn().mockResolvedValue(stopped);
  await act(async () => {
    useStudio.setState({ api: { ...api, getGameCaptureStatus: replacementPoll } });
  });
  expect(replacementPoll).toHaveBeenCalledTimes(1);
  await act(async () => previousApiPoll.resolve(fallback));
  expect(live().textContent).toBe("");
});
