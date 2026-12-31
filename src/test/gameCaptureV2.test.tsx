import { act, cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, expect, it, vi } from "vitest";
import { LayerPanel } from "../components/LayerPanel";
import { createBrowserApi } from "../lib/browserEngine";
import { createTauriApi, type StudioApi } from "../lib/studioApi";
import type { GameCaptureCapability, GameCaptureStartRequest, GameCaptureStatus, VideoCaptureTarget } from "../lib/types";
import { currentSlide, resetStudio, useStudio } from "../store/studio";

const AUTO = "ゲームキャプチャ（自動：フック失敗時は WGC へ安全フォールバック）";
const WINDOW = "ウィンドウキャプチャ";
const APIS = "対応 API：DirectX 11 / DirectX 12 / Vulkan";
const GUIDANCE = "HDR 映像は自動で SDR に変換されます。";
const HDR = "HDR → SDR 変換中";
const STOP = "自動モードを終了";
const FALLBACK = "WGC で安全にキャプチャ中";
const PRIVATE = "C:\\Users\\Phase5A2Private\\capture.exe --session-dir private HWND=0xdead";
const LAYERS = {
  ready: "Vulkan レイヤー：準備済み",
  missing: "Vulkan レイヤー：未登録",
  invalid: "Vulkan レイヤー：設定を確認できません",
  disabled: "Vulkan レイヤー：無効",
  unsupported: "Vulkan レイヤー：利用できません",
};
type Api = StudioApi & { getGameCaptureDetailsV2?: () => Promise<unknown> };

const capable: GameCaptureCapability = {
  available: true, wgcAvailable: true, hookAvailable: true, defaultMode: "auto", reason: null,
};
const idle: GameCaptureStatus = { generation: 0, mode: "auto", state: "idle", reason: null };
const starting: GameCaptureStatus = { ...idle, generation: 7, state: "starting" };
const active: GameCaptureStatus = { ...starting, state: "hook_active" };
const fallback: GameCaptureStatus = { ...starting, state: "wgc_fallback", reason: "unsigned_hook" };
const hdrFrame = { graphicsApi: "dx12", colorSpace: "hdr10_pq", toneMap: "hdr_to_sdr", sdrWhiteNits: 203 };
const sdrFrame = { graphicsApi: "vulkan", colorSpace: "sdr_srgb", toneMap: "none", sdrWhiteNits: null };
const target: VideoCaptureTarget = {
  id: "s7-v2-game", kind: "window", sourceSpec: "wgc:window:0x1a", name: "Sample Game",
  width: 1280, height: 720,
};
const second: VideoCaptureTarget = {
  ...target, id: "s7-v2-second", sourceSpec: "wgc:window:0x1b", name: "Second Game",
};

function snapshot(status = idle, frame: typeof hdrFrame | typeof sdrFrame | null = null,
  vulkanLayer: keyof typeof LAYERS = "ready") {
  return { schemaVersion: 2, supportedGraphicsApis: ["dx11", "dx12", "vulkan"], vulkanLayer, status, frame };
}

function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((done) => { resolve = done; });
  return { resolve, promise };
}

async function desktop(details?: Api["getGameCaptureDetailsV2"], capability = capable) {
  const browser = createBrowserApi();
  const persist = async ({ slideId, layer }: GameCaptureStartRequest) => {
    await browser.addLayer(slideId, layer);
    return starting;
  };
  const api = {
    ...browser,
    backend: "tauri" as const,
    listVideoTargets: vi.fn().mockResolvedValue([target, second]),
    getSystemCapabilities: async () => ({ ...await browser.getSystemCapabilities(), gameCaptureAvailable: capability.available }),
    getGameCaptureCapability: vi.fn().mockResolvedValue(capability),
    getGameCaptureStatus: vi.fn().mockResolvedValue(idle),
    startGameCapture: vi.fn(persist),
    stopGameCapture: vi.fn().mockResolvedValue({ ...idle, generation: 7 }),
    addLayer: vi.fn(browser.addLayer),
    ...(details ? { getGameCaptureDetailsV2: details } : {}),
  };
  await resetStudio(api);
  return { api, persist };
}

const dialog = () => screen.getByRole("dialog", { name: "ウィンドウを選択" });
const picker = () => within(dialog());
const trigger = () => screen.getByRole("button", { name: "ウィンドウ" });
const search = () => picker().getByRole("searchbox", { name: "ウィンドウを検索" });
const list = () => picker().getByRole("listbox", { name: "開いているウィンドウ" });
const live = () => picker().getByRole("status", { name: "ゲームキャプチャ状態" });
const radio = (name: string) => picker().getByRole("radio", { name });
const layerCount = () => currentSlide(useStudio.getState())!.layers.length;

async function openPicker() {
  const view = render(<LayerPanel />);
  await act(async () => { trigger().focus(); fireEvent.click(trigger()); });
  return view;
}

async function click(element: HTMLElement) {
  await act(async () => { fireEvent.click(element); });
}

async function advance(ms = 250) {
  await act(async () => { await vi.advanceTimersByTimeAsync(ms); });
}

async function selectGame() {
  await click(within(list()).getByRole("option", { name: /Sample Game/ }));
}

function noGuidance() {
  for (const text of [APIS, GUIDANCE, ...Object.values(LAYERS)]) {
    expect(picker().queryByText(text, { exact: true })).not.toBeInTheDocument();
  }
}

function noFrame() {
  expect(live()).not.toHaveTextContent(/取得 API：|HDR → SDR 変換中/);
}

async function tabCycle(user: ReturnType<typeof userEvent.setup>) {
  expect(search()).toHaveFocus();
  const stops = [search()];
  for (let i = 0; i < 30; i += 1) {
    await user.tab();
    const focused = document.activeElement as HTMLElement;
    expect(dialog()).toContainElement(focused);
    if (focused === search()) return stops;
    expect(stops).not.toContain(focused);
    stops.push(focused);
  }
  throw new Error("Tab did not return to the search field");
}

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.restoreAllMocks();
});

it("maps_game_capture_details_v2_to_argumentless_tauri_invoke", async () => {
  const payload = snapshot(active, hdrFrame);
  const invoke = vi.fn()
    .mockResolvedValueOnce(capable).mockResolvedValueOnce(idle)
    .mockResolvedValueOnce(starting).mockResolvedValueOnce(idle).mockResolvedValueOnce(payload);
  const api: Api = createTauriApi(invoke);
  const request: GameCaptureStartRequest = {
    slideId: "first", mode: "auto",
    layer: {
      id: target.id, name: target.name, group_id: null,
      kind: { kind: "window", source_id: target.sourceSpec, title: target.name },
      transform: {
        x: 0, y: 0, width: 1280, height: 720, opacity: 1, corner_radius: 0,
        rotation: 0, z_index: 0, visible: true, locked: false, blur_radius: 0,
        crop: { left: 0, top: 0, right: 0, bottom: 0 },
      },
    },
  };
  expect(await api.getGameCaptureCapability()).toStrictEqual(capable);
  expect(await api.getGameCaptureStatus()).toStrictEqual(idle);
  expect(await api.startGameCapture(request)).toStrictEqual(starting);
  expect(await api.stopGameCapture()).toStrictEqual(idle);
  expect(invoke.mock.calls).toStrictEqual([
    ["get_game_capture_capability"], ["get_game_capture_status"],
    ["start_game_capture", { request }], ["stop_game_capture"],
  ]);
  expect(typeof api.getGameCaptureDetailsV2).toBe("function");
  expect(await api.getGameCaptureDetailsV2?.()).toStrictEqual(payload);
  expect(invoke.mock.calls.slice(4)).toStrictEqual([["get_game_capture_details_v2"]]);
});

it("shows_supported_apis_hdr_guidance_and_each_vulkan_manifest_state_in_japanese", async () => {
  const details = vi.fn().mockResolvedValue(snapshot());
  await desktop(details, { ...capable, hookAvailable: false });
  const unavailable = await openPicker();
  expect(radio(AUTO)).toBeChecked();
  noGuidance();
  unavailable.unmount();

  await desktop(details);
  const pending = deferred<unknown>();
  details.mockReturnValueOnce(pending.promise);
  const user = userEvent.setup();
  await openPicker();
  expect(radio(AUTO)).toBeChecked();
  const before = await tabCycle(user);
  vi.useFakeTimers();
  await act(async () => pending.resolve(snapshot()));
  for (const [state, text] of Object.entries(LAYERS) as [keyof typeof LAYERS, string][]) {
    details.mockResolvedValue(snapshot(idle, null, state));
    if (state !== "ready") await advance();
    const descriptionIds = radio(AUTO).getAttribute("aria-describedby")?.split(/\s+/) ?? [];
    expect(descriptionIds.length).toBeGreaterThan(0);
    const descriptions = descriptionIds.map((id) => document.getElementById(id));
    for (const line of [APIS, GUIDANCE, text]) {
      const item = picker().getByText(line, { exact: true });
      expect(descriptions.some((node) => node?.contains(item))).toBe(true);
      expect(item.closest("[aria-live], [role=status], [role=alert], [role=log]")).toBeNull();
    }
    for (const other of Object.values(LAYERS).filter((line) => line !== text)) {
      expect(picker().queryByText(other, { exact: true })).not.toBeInTheDocument();
    }
    expect(search()).toHaveFocus();
  }
  await click(radio(WINDOW));
  noGuidance();
  await click(radio(AUTO));
  expect(picker().getByText(LAYERS.unsupported, { exact: true })).toBeVisible();
  vi.useRealTimers();
  expect(await tabCycle(user)).toEqual(before);
});

it("announces_only_current_hook_api_and_hdr_conversion", async () => {
  const details = vi.fn().mockResolvedValue(snapshot(starting));
  const { api } = await desktop(details);
  api.getGameCaptureStatus.mockResolvedValue(starting);
  vi.useFakeTimers();
  await openPicker();
  const region = live();
  expect(region).toHaveAttribute("aria-live", "polite");
  expect(region).toHaveAttribute("aria-atomic", "true");
  expect(region).toHaveTextContent(/^ゲームキャプチャを開始中…$/);
  noFrame();

  async function update(legacy: GameCaptureStatus, v2: unknown) {
    api.getGameCaptureStatus.mockResolvedValue(legacy);
    details.mockResolvedValue(v2);
    await advance();
    expect(live()).toBe(region);
    expect(search()).toHaveFocus();
  }
  await update(active, snapshot(active, hdrFrame));
  expect(region).toHaveTextContent("ゲームキャプチャ中");
  expect(region).toHaveTextContent("取得 API：DirectX 12");
  expect(region).toHaveTextContent(HDR);

  const changes = vi.fn();
  const observer = new MutationObserver(changes);
  observer.observe(region, { subtree: true, childList: true, characterData: true });
  try {
    await update({ ...active }, snapshot({ ...active }, { ...hdrFrame }));
    expect(observer.takeRecords()).toEqual([]);
    expect(changes).not.toHaveBeenCalled();
  } finally {
    observer.disconnect();
  }

  await update(active, snapshot(active, sdrFrame));
  expect(region).toHaveTextContent("取得 API：Vulkan");
  expect(region).not.toHaveTextContent(HDR);
  await update(active, snapshot(active, { ...hdrFrame, graphicsApi: "dx11" }));
  expect(region).toHaveTextContent("取得 API：DirectX 11");
  for (const mismatch of [{ ...active, generation: 6 }, starting, { ...active, reason: "unsigned_hook" }]) {
    await update(mismatch, snapshot(active, hdrFrame));
    noFrame();
  }
  for (const [status, text] of [
    [{ ...fallback, state: "wgc_starting" } as const, "WGC を開始中…"],
    [fallback, FALLBACK], [idle, ""],
    [{ ...fallback, state: "unavailable", reason: "wgc_unavailable" } as const, "ゲームキャプチャを利用できません。"],
  ] as const) {
    await update(status, snapshot(active, hdrFrame));
    noFrame();
    expect(region.textContent).toBe(text);
  }
  await update(active, snapshot(active));
  noFrame();
});

it("picker_survives_old_hosts_browser_and_failed_v2_without_leaking", async () => {
  const browser: Api = createBrowserApi();
  expect(browser.getGameCaptureDetailsV2).toBeUndefined();
  const unexpected = vi.fn().mockResolvedValue(snapshot());
  vi.spyOn(browser, "listVideoTargets").mockResolvedValue([target]);
  await resetStudio({ ...browser, getGameCaptureDetailsV2: unexpected } as Api);
  const browserView = await openPicker();
  noGuidance();
  expect(unexpected).not.toHaveBeenCalled();
  const before = layerCount();
  await selectGame();
  await click(picker().getByRole("button", { name: "追加" }));
  expect(layerCount()).toBe(before + 1);
  browserView.unmount();

  await desktop(unexpected, {
    ...capable, available: false, wgcAvailable: false, hookAvailable: false, reason: "unsupported_platform",
  });
  const unsupportedView = await openPicker();
  noGuidance();
  expect(unexpected).not.toHaveBeenCalled();
  unsupportedView.unmount();

  const old = await desktop();
  old.api.getGameCaptureStatus.mockResolvedValue(fallback);
  const oldView = await openPicker();
  noGuidance();
  expect(live()).toHaveTextContent(FALLBACK);
  await click(picker().getByRole("button", { name: STOP }));
  expect(old.api.stopGameCapture).toHaveBeenCalledTimes(1);
  oldView.unmount();

  const invoke = vi.fn().mockRejectedValue(new Error("unknown command get_game_capture_details_v2"));
  const tauri: Api = createTauriApi(invoke);
  const hostDetails = vi.fn(() => tauri.getGameCaptureDetailsV2?.() ?? Promise.resolve(undefined));
  await desktop(hostDetails);
  const hostView = await openPicker();
  noGuidance();
  hostView.unmount();

  const details = vi.fn().mockResolvedValue(snapshot());
  const { api } = await desktop(details);
  vi.useFakeTimers();
  await openPicker();
  expect(picker().getByText(APIS, { exact: true })).toBeVisible();
  expect(invoke.mock.calls).toEqual([["get_game_capture_details_v2"]]);
  const { frame: _missing, ...missingFrame } = snapshot();
  for (const invalid of [
    () => details.mockRejectedValueOnce(new Error(PRIVATE)),
    () => details.mockResolvedValueOnce({ ...snapshot(), vulkanLayer: PRIVATE }),
    () => details.mockResolvedValueOnce({ ...snapshot(), supportedGraphicsApis: [] }),
    () => details.mockResolvedValueOnce({ ...snapshot(), supportedGraphicsApis: ["dx12", "dx11", "vulkan"] }),
    () => details.mockResolvedValueOnce({ ...snapshot(), supportedGraphicsApis: ["dx11", "dx11", "vulkan"] }),
    () => details.mockResolvedValueOnce({ ...snapshot(), schemaVersion: 1 }),
    () => details.mockResolvedValueOnce({ ...snapshot(), extra: PRIVATE }),
    () => details.mockResolvedValueOnce(missingFrame),
    () => details.mockResolvedValueOnce({ ...snapshot(), status: { generation: 0, mode: "auto", state: "idle" } }),
    () => details.mockResolvedValueOnce(snapshot(active, { ...hdrFrame, toneMap: "none" })),
  ]) {
    invalid();
    await advance();
    noGuidance();
    noFrame();
    expect(dialog()).not.toHaveTextContent(/Phase5A2Private|session-dir|HWND=|unknown command/);
    await advance();
    expect(picker().getByText(APIS, { exact: true })).toBeVisible();
  }

  details.mockReturnValue(new Promise(() => {}));
  api.getGameCaptureStatus.mockResolvedValue(fallback);
  await advance();
  const calls = details.mock.calls.length;
  const polls = api.getGameCaptureStatus.mock.calls.length;
  await advance(750);
  expect(details).toHaveBeenCalledTimes(calls);
  expect(api.getGameCaptureStatus.mock.calls.length).toBeGreaterThanOrEqual(polls + 3);
  expect(live()).toHaveTextContent(FALLBACK);
  await click(picker().getByRole("button", { name: STOP }));
  expect(api.stopGameCapture).toHaveBeenCalledTimes(1);
  expect(live().textContent).toBe("");
  await selectGame();
  await click(picker().getByRole("button", { name: "追加" }));
  expect(api.startGameCapture).toHaveBeenCalledTimes(1);
});

it("picker_ignores_stale_v2_after_actions_unmount_and_api_replacement", async () => {
  vi.useFakeTimers();
  for (const action of ["start", "stop", "unmount", "replace"] as const) {
    const stale = deferred<unknown>();
    const actionDone = deferred<void>();
    const details = vi.fn().mockResolvedValueOnce(snapshot(active, hdrFrame))
      .mockReturnValueOnce(stale.promise).mockResolvedValue(snapshot());
    const { api, persist } = await desktop(details);
    api.getGameCaptureStatus.mockResolvedValue(active);
    const view = await openPicker();
    expect(live()).toHaveTextContent(HDR);
    await advance();
    const polls = api.getGameCaptureStatus.mock.calls.length;
    await advance(750);
    expect(details).toHaveBeenCalledTimes(2);
    expect(api.getGameCaptureStatus.mock.calls.length).toBeGreaterThanOrEqual(polls + 3);

    const next = { ...active, generation: 8 };
    const currentFrame = { ...sdrFrame, graphicsApi: "dx11" };
    const current = deferred<unknown>();
    let replacement: ReturnType<typeof vi.fn> | undefined;
    if (action === "start") {
      api.startGameCapture.mockImplementationOnce(async (request) => {
        await actionDone.promise;
        await persist(request);
        return next;
      });
      await selectGame();
      await click(picker().getByRole("button", { name: "追加" }));
      expect(api.startGameCapture).toHaveBeenCalledTimes(1);
    } else if (action === "stop") {
      api.stopGameCapture.mockImplementationOnce(async () => {
        await actionDone.promise;
        return { ...idle, generation: 7 };
      });
      await click(picker().getByRole("button", { name: STOP }));
      expect(api.stopGameCapture).toHaveBeenCalledTimes(1);
    } else if (action === "replace") {
      replacement = vi.fn().mockReturnValue(current.promise);
      await act(async () => {
        useStudio.setState({ api: {
          ...api, getGameCaptureDetailsV2: replacement,
          getGameCaptureStatus: vi.fn().mockResolvedValue(next),
        } as Api });
      });
      noGuidance();
    } else {
      view.unmount();
    }

    if (action !== "unmount") noFrame();
    const oldCalls = details.mock.calls.length;
    details.mockReturnValue(current.promise);
    await act(async () => stale.resolve(snapshot(active, { ...hdrFrame, graphicsApi: "vulkan" })));
    if (action === "unmount") {
      await advance(1000);
      expect(details).toHaveBeenCalledTimes(oldCalls);
      expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
      continue;
    }
    noFrame();
    api.getGameCaptureStatus.mockResolvedValue(next);
    await act(async () => actionDone.resolve());
    await advance(500);
    noFrame();
    await act(async () => current.resolve(snapshot(next, currentFrame)));
    await advance(250);
    expect(live()).toHaveTextContent("取得 API：DirectX 11");
    expect(live()).not.toHaveTextContent(/取得 API：Vulkan|HDR → SDR 変換中/);
    if (replacement) {
      expect(replacement).toHaveBeenCalled();
      expect(details).toHaveBeenCalledTimes(oldCalls);
    }
    view.unmount();
  }
});

it("picker_keeps_keyboard_ime_focus_and_accessible_fallback_flow", async () => {
  const details = deferred<unknown>();
  const start = deferred<void>();
  const { api, persist } = await desktop(vi.fn().mockReturnValue(details.promise));
  api.startGameCapture.mockImplementationOnce(async (request) => {
    await start.promise;
    return persist(request);
  });
  const user = userEvent.setup();
  await openPicker();
  expect(search()).toHaveFocus();
  const baseline = await tabCycle(user);
  await act(async () => details.resolve(snapshot()));
  expect(picker().getByText(APIS, { exact: true })).toBeVisible();
  expect(picker().getByText(GUIDANCE, { exact: true })).toBeVisible();
  expect(await tabCycle(user)).toEqual(baseline);
  await user.tab({ shift: true });
  expect(baseline.at(-1)).toHaveFocus();
  await user.tab();
  expect(search()).toHaveFocus();

  await user.keyboard("{ArrowDown}");
  expect(list()).toHaveFocus();
  await user.keyboard("{ArrowDown}{ArrowUp}");
  const selected = within(list()).getByRole("option", { selected: true });
  expect(selected.id).not.toBe("");
  expect(list()).toHaveAttribute("aria-activedescendant", selected.id);
  fireEvent.keyDown(list(), { key: "Enter", isComposing: true });
  fireEvent.keyDown(list(), { key: "Enter", keyCode: 229 });
  expect(api.startGameCapture).not.toHaveBeenCalled();
  await user.keyboard("{Enter}{Enter}");
  await user.dblClick(selected);
  expect(picker().getByRole("button", { name: "追加中…" })).toBeDisabled();
  expect(api.startGameCapture).toHaveBeenCalledTimes(1);

  api.getGameCaptureStatus.mockResolvedValue(fallback);
  await act(async () => start.resolve());
  expect(await within(live()).findByText(FALLBACK)).toBeVisible();
  noFrame();
  const stop = picker().getByRole("button", { name: STOP });
  stop.focus();
  await user.keyboard("{Enter}");
  expect(api.stopGameCapture).toHaveBeenCalledTimes(1);
  expect(live().textContent).toBe("");
  expect(search()).toHaveFocus();
  await user.keyboard("{Escape}");
  expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  expect(trigger()).toHaveFocus();
});
