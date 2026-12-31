import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { AudioMatrix } from "../components/AudioMatrix";
import { createBrowserApi } from "../lib/browserEngine";
import { defaultAudioSource, emptyProject } from "../lib/presets";
import { parseProject, serializeProject } from "../lib/projectJson";
import { createTauriApi, type StudioApi } from "../lib/studioApi";
import type {
  AudioPluginEditorState,
  AudioPluginParamDescriptor,
  AudioPluginParamSnapshot,
  AudioPluginSlot,
  AudioSourceConfig,
} from "../lib/types";
import { flushWrites, resetStudio, useStudio } from "../store/studio";

const minus12 = "RlMzR8AoAAAAAAAA";
const zero = "RlMzRwAAAAAAAAAA";
const six = "RlMzR0AYAAAAAAAA";
const half = "RlMzTT/gAAAAAAAA";
const legacy = "Zg==";
const closed = { state: "closed" } as const;
const floating = { state: "floating", width: 640, height: 480 } as const;
const embedded = { state: "embedded", width: 480, height: 320 } as const;
const unsupported = { state: "unsupported" } as const;
const unavailable = { state: "unavailable" } as const;
const hostUnavailable = "Audio plugin host unavailable";
const privateError = "/home/fixture-private/VST3/Secret.vst3 0xBADFACE RlMzRwAAAAAAAAAA";

const gain = (value = 0): AudioPluginParamDescriptor => ({
  id: "gain_db", name: "Gain", min: -24, max: 24, default_value: 0, value, unit: "dB",
});
const mix = (value = 1): AudioPluginParamDescriptor => ({
  id: "mix", name: "Mix", min: 0, max: 1, default_value: 1, value, unit: "",
});
const snapshot = (value: number, state_b64: string): AudioPluginParamSnapshot => ({
  param: gain(value), state_b64,
});
const slot = (overrides: Partial<AudioPluginSlot> = {}): AudioPluginSlot => ({
  id: "shared", name: "Room Gain", plugin_id: "mock.gain", format: "vst3",
  enabled: true, bypass_on_error: true, ...overrides,
});

const primary = defaultAudioSource({ id: "editor-primary", name: "Primary microphone", kind: "virtual" });
const secondary = defaultAudioSource({ id: "editor-secondary", name: "Secondary microphone", kind: "virtual" });
const configured = (base: AudioSourceConfig, ...plugin_chain: AudioPluginSlot[]): AudioSourceConfig => ({
  ...base, plugin_chain,
});
const store = () => useStudio.getState();
const pendingReplies = new Set<() => void>();

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (reason: unknown) => void;
  const promise = new Promise<T>((accept, fail) => { resolve = accept; reject = fail; });
  const cancel = () => reject(new Error("Test ended before the fixture replied"));
  pendingReplies.add(cancel);
  void promise.then(
    () => { pendingReplies.delete(cancel); },
    () => { pendingReplies.delete(cancel); },
  );
  return { promise, resolve, reject };
}

async function browserWith(...audio_sources: AudioSourceConfig[]) {
  const browser = createBrowserApi();
  await browser.importProjectJson(serializeProject({ ...emptyProject("Plugin editors"), audio_sources }));
  return browser;
}

async function desktopWith(...sources: AudioSourceConfig[]) {
  const browser = await browserWith(...sources);
  const editors = new Map<string, AudioPluginEditorState>();
  const key = (sourceId: string, slotId: string) => JSON.stringify([sourceId, slotId]);
  const getAudioPluginParams = vi.fn<StudioApi["getAudioPluginParams"]>().mockResolvedValue([gain()]);
  const getAudioPluginEditorState = vi.fn<StudioApi["getAudioPluginEditorState"]>(
    async (sourceId, slotId) => editors.get(key(sourceId, slotId)) ?? closed,
  );
  const openAudioPluginEditor = vi.fn<StudioApi["openAudioPluginEditor"]>(async (sourceId, slotId, mode) => {
    const state = mode === "embedded" ? embedded : floating;
    editors.set(key(sourceId, slotId), state);
    return state;
  });
  const closeAudioPluginEditor = vi.fn<StudioApi["closeAudioPluginEditor"]>(async (sourceId, slotId) => {
    editors.set(key(sourceId, slotId), closed);
    return closed;
  });
  const setAudioPluginParam = vi.fn<StudioApi["setAudioPluginParam"]>();
  const updateAudioSource = vi.fn<StudioApi["updateAudioSource"]>((source) => browser.updateAudioSource(source));
  const api: StudioApi = {
    ...browser, backend: "tauri",
    getSystemCapabilities: async () => ({ ...await browser.getSystemCapabilities(), vstHostAvailable: true }),
    getAudioPluginStatus: async () => ({ available: true, slots: [] }),
    getAudioPluginParams, getAudioPluginEditorState, openAudioPluginEditor, closeAudioPluginEditor,
    setAudioPluginParam, updateAudioSource,
  };

  async function persist(sourceId: string, slotId: string, acknowledgement: AudioPluginParamSnapshot) {
    const source = (await browser.getAudioState()).find((entry) => entry.id === sourceId)!;
    await browser.updateAudioSource({
      ...source,
      plugin_chain: source.plugin_chain!.map((entry) => entry.id === slotId
        ? { ...entry, state_b64: acknowledgement.state_b64 }
        : entry),
    });
    return acknowledgement;
  }

  return {
    api, editors, key, getAudioPluginParams, getAudioPluginEditorState, openAudioPluginEditor,
    closeAudioPluginEditor, setAudioPluginParam, updateAudioSource, persist,
  };
}

function sourceState(sourceId = primary.id) {
  return store().project.audio_sources.find((source) => source.id === sourceId)!;
}

const readStoreSlot = (sourceId = primary.id, slotId = "shared") =>
  sourceState(sourceId).plugin_chain!.find((entry) => entry.id === slotId)!;
const chain = (source = primary) =>
  within(screen.getByRole("region", { name: `${source.name} の DSP プラグインチェーン` }));
const disclosureName = (label: string) => `${label} のエディタとパラメータ`;
const disclosure = (source = primary, label = "Room Gain (1)") =>
  chain(source).getByRole("button", { name: disclosureName(label) });
const panel = (source = primary, label = "Room Gain (1)") =>
  within(chain(source).getByRole("region", { name: disclosureName(label) }));
const mode = (group = panel()) => group.getByRole<HTMLSelectElement>("combobox", { name: "エディタ表示モード" });
const open = (group = panel()) => group.getByRole("button", { name: "エディタを開く" });
const close = (group = panel()) => group.getByRole("button", { name: "エディタを閉じる" });
const range = (group = panel(), name = "Gain") => group.getByRole<HTMLInputElement>("slider", { name });
const apply = (group = panel(), name = "Gain") => group.getByRole("button", { name: `${name} を適用` });
const reset = (group = panel(), name = "Gain") => group.getByRole("button", { name: `${name} を既定値に戻す` });
const exact = { exact: true } as const;

function status(group: ReturnType<typeof panel>, text: string) {
  expect(group.getAllByRole<HTMLElement>("status").map((entry) => entry.textContent).join(" ")).toContain(text);
}

function storage() {
  return Object.fromEntries(Array.from({ length: localStorage.length }, (_, index) => {
    const key = localStorage.key(index)!;
    return [key, localStorage.getItem(key)];
  }));
}

async function keyboard(user: ReturnType<typeof userEvent.setup>, control: HTMLElement, key = "{Enter}") {
  control.focus();
  expect(control).toHaveFocus();
  await user.keyboard(key);
}

async function expand(user: ReturnType<typeof userEvent.setup>, source = primary, label = "Room Gain (1)") {
  const trigger = disclosure(source, label);
  await keyboard(user, trigger);
  expect(trigger).toHaveAttribute("aria-expanded", "true");
  expect(trigger).toHaveFocus();
  expect(document.getElementById(trigger.getAttribute("aria-controls")!)).toHaveAccessibleName(disclosureName(label));
  return panel(source, label);
}

function expectPending(button: HTMLElement) {
  expect(button).toHaveFocus();
  expect(button).toHaveAttribute("aria-disabled", "true");
  expect(button).not.toBeDisabled();
}

async function renderWith(api: StudioApi) {
  await resetStudio(api);
  return render(<AudioMatrix />);
}

beforeEach(() => localStorage.clear());
afterEach(async () => {
  cleanup();
  for (const cancel of pendingReplies) cancel();
  vi.useRealTimers();
  await flushWrites();
  vi.restoreAllMocks();
});

it("maps_editor_ipc_and_browser_fallback_without_changing_saved_state", async () => {
  const rows = [gain(0)];
  const acknowledgement = snapshot(-12, minus12);
  const invoke = vi.fn().mockResolvedValueOnce(rows).mockResolvedValueOnce(acknowledgement)
    .mockResolvedValueOnce(embedded).mockResolvedValueOnce(closed).mockResolvedValueOnce(floating);
  const api = createTauriApi(invoke);
  const sourceId = primary.id;
  const slotId = "shared";
  const address = { sourceId, slotId };
  expect(await api.getAudioPluginParams(sourceId, slotId)).toBe(rows);
  expect(await api.setAudioPluginParam(sourceId, slotId, "gain_db", -12)).toBe(acknowledgement);
  expect(await api.openAudioPluginEditor(sourceId, slotId, "embedded")).toBe(embedded);
  expect(await api.closeAudioPluginEditor(sourceId, slotId)).toBe(closed);
  expect(await api.getAudioPluginEditorState(sourceId, slotId)).toBe(floating);
  expect(invoke.mock.calls).toStrictEqual([
    ["get_audio_plugin_params", address],
    ["set_audio_plugin_param", { ...address, paramId: "gain_db", value: -12 }],
    ["open_audio_plugin_editor", { ...address, mode: "embedded" }],
    ["close_audio_plugin_editor", address],
    ["get_audio_plugin_editor_state", address],
  ]);

  const commands = readFileSync(resolve(process.cwd(), "src-tauri/src/commands.rs"), "utf8");
  const library = readFileSync(resolve(process.cwd(), "src-tauri/src/lib.rs"), "utf8");
  const entries = library.match(/tauri::generate_handler!\[([\s\S]*?)\]/)?.[1]
    ?.split(",").map((entry) => entry.trim());
  for (const [name] of invoke.mock.calls) {
    const annotations = [...commands.matchAll(new RegExp(
      `#\\[tauri::command\\]\\s*pub\\s+async\\s+fn\\s+${name}\\s*\\(([\\s\\S]*?)\\)\\s*->`, "g",
    ))];
    expect(annotations, name).toHaveLength(1);
    expect(annotations[0]?.[1]).toMatch(/source_id:\s*String\s*,\s*slot_id:\s*String/);
    if (name === "set_audio_plugin_param") {
      expect(annotations[0]?.[1]).toMatch(/param_id:\s*String\s*,\s*value:\s*(?:serde_json::)?Value/);
    }
    if (name === "open_audio_plugin_editor") expect(annotations[0]?.[1]).toMatch(/mode:\s*(?:serde_json::)?Value/);
    expect(entries?.filter((entry) => entry === `commands::${name}`)).toHaveLength(1);
  }

  const browser = await browserWith(configured(primary, slot({ state_b64: legacy })));
  const before = await browser.exportProjectJson();
  const stored = storage();
  expect(Object.values(stored).some((value) => value?.includes(legacy))).toBe(true);
  expect(await browser.getAudioPluginParams(sourceId, slotId)).toStrictEqual([]);
  expect(await browser.getAudioPluginEditorState(sourceId, slotId)).toStrictEqual(unavailable);
  await expect(browser.setAudioPluginParam(sourceId, slotId, "gain_db", -12)).rejects.toThrow(new Error(hostUnavailable));
  await expect(browser.openAudioPluginEditor(sourceId, slotId, "embedded")).rejects.toThrow(new Error(hostUnavailable));
  await expect(browser.closeAudioPluginEditor(sourceId, slotId)).rejects.toThrow(new Error(hostUnavailable));
  expect(await browser.exportProjectJson()).toBe(before);
  expect(storage()).toStrictEqual(stored);
});

it("opens_and_closes_only_the_target_editor_with_keyboard_and_pending_focus", async () => {
  const desktop = await desktopWith(configured(primary, slot()), configured(secondary, slot()));
  const user = userEvent.setup();
  const reply = deferred<AudioPluginEditorState>();
  desktop.openAudioPluginEditor.mockImplementationOnce(async (sourceId, slotId) => {
    const acknowledged = await reply.promise;
    desktop.editors.set(desktop.key(sourceId, slotId), acknowledged);
    return acknowledged;
  });
  await renderWith(desktop.api);
  const first = disclosure();
  const second = disclosure(secondary);
  for (const trigger of [first, second]) {
    expect(trigger).toHaveAttribute("type", "button");
    expect(trigger).toHaveAttribute("aria-expanded", "false");
    expect(trigger.getAttribute("aria-controls")).toBeTruthy();
  }
  expect(first.getAttribute("aria-controls")).not.toBe(second.getAttribute("aria-controls"));
  expect(screen.queryByRole("combobox", { name: "エディタ表示モード" })).toBeNull();
  expect(desktop.getAudioPluginEditorState).not.toHaveBeenCalled();
  expect(desktop.getAudioPluginParams).not.toHaveBeenCalled();

  const controlledId = first.getAttribute("aria-controls");
  const inspector = await expand(user);
  await inspector.findByText("クローズ", exact);
  await inspector.findByRole("slider", { name: "Gain" });
  status(inspector, "クローズ");
  expect(mode(inspector)).toHaveValue("floating");
  expect(within(mode(inspector)).getByRole("option", { name: "フローティング" })).toHaveValue("floating");
  expect(within(mode(inspector)).getByRole("option", { name: "埋め込み" })).toHaveValue("embedded");
  await user.selectOptions(mode(inspector), "embedded");
  expect(desktop.openAudioPluginEditor).not.toHaveBeenCalled();
  const toggle = open(inspector);
  await keyboard(user, toggle, " ");
  expectPending(toggle);
  status(inspector, "エディタを更新中");
  expect(mode(inspector)).toBeDisabled();
  await user.click(toggle);
  await user.keyboard("{Enter} ");
  expect(desktop.openAudioPluginEditor.mock.calls).toStrictEqual([[primary.id, "shared", "embedded"]]);

  await act(async () => { reply.resolve(embedded); });
  status(inspector, "埋め込み表示中");
  expect(inspector.getByText("エディタ表示はシミュレーションです", exact)).toBeVisible();
  expect(close(inspector)).toBe(toggle);
  expect(toggle).toHaveFocus();
  expect(mode(inspector)).toBeDisabled();
  expect(mode(inspector)).toHaveValue("embedded");

  await keyboard(user, toggle);
  await inspector.findByText("クローズ", exact);
  expect(open(inspector)).toBe(toggle);
  expect(toggle).toHaveFocus();
  expect(desktop.closeAudioPluginEditor.mock.calls).toStrictEqual([[primary.id, "shared"]]);
  await user.selectOptions(mode(inspector), "floating");
  await keyboard(user, toggle);
  await inspector.findByText("フローティング表示中", exact);
  expect(toggle).toHaveFocus();
  const reads = desktop.getAudioPluginEditorState.mock.calls.length;

  await keyboard(user, first, " ");
  expect(first).toHaveFocus();
  expect(first).toHaveAttribute("aria-expanded", "false");
  expect(chain().queryByRole("region", { name: disclosureName("Room Gain (1)") })).toBeNull();
  const reopened = await expand(user);
  expect(first).toHaveAttribute("aria-controls", controlledId);
  await reopened.findByText("フローティング表示中", exact);
  expect(desktop.getAudioPluginEditorState.mock.calls.length).toBeGreaterThan(reads);
  expect(desktop.getAudioPluginEditorState.mock.calls.every((args) =>
    args.length === 2 && args[0] === primary.id && args[1] === "shared")).toBe(true);
  expect(desktop.getAudioPluginParams.mock.calls.every((args) =>
    args.length === 2 && args[0] === primary.id && args[1] === "shared")).toBe(true);
  expect(desktop.openAudioPluginEditor.mock.calls).toStrictEqual([
    [primary.id, "shared", "embedded"], [primary.id, "shared", "floating"],
  ]);
  expect(desktop.closeAudioPluginEditor).toHaveBeenCalledTimes(1);
  expect(second).toHaveAttribute("aria-expanded", "false");
  expect(desktop.setAudioPluginParam).not.toHaveBeenCalled();
});

it("applies_and_resets_parameters_through_store_without_source_rewrite", async () => {
  const desktop = await desktopWith(configured(primary, slot()));
  const user = userEvent.setup();
  const reply = deferred<AudioPluginParamSnapshot>();
  desktop.setAudioPluginParam
    .mockImplementationOnce(async (sourceId, slotId) => desktop.persist(sourceId, slotId, await reply.promise))
    .mockImplementationOnce((sourceId, slotId) => desktop.persist(sourceId, slotId, snapshot(0, zero)));
  await renderWith(desktop.api);
  const inspector = await expand(user);
  const slider = await inspector.findByRole<HTMLInputElement>("slider", { name: "Gain" });
  expect(slider).toHaveAttribute("type", "range");
  expect(slider).toHaveAttribute("min", "-24");
  expect(slider).toHaveAttribute("max", "24");
  expect(slider).toHaveAttribute("step", "any");
  expect(slider).toHaveValue("0");
  expect(slider).toHaveAttribute("aria-valuetext", "0 dB");
  expect(apply(inspector)).toBeDisabled();

  slider.focus();
  fireEvent.change(slider, { target: { value: "-12" } });
  expect(slider).toHaveValue("-12");
  expect(slider).toHaveAttribute("aria-valuetext", "-12 dB");
  expect(desktop.setAudioPluginParam).not.toHaveBeenCalled();
  expect(readStoreSlot().state_b64).toBeUndefined();
  const applyButton = apply(inspector);
  await keyboard(user, applyButton);
  await waitFor(() => expect(desktop.setAudioPluginParam).toHaveBeenCalledExactlyOnceWith(primary.id, "shared", "gain_db", -12));
  expectPending(applyButton);
  status(inspector, "パラメータを保存中");
  expect(slider).toBeDisabled();
  expect(reset(inspector)).toBeDisabled();
  await user.click(applyButton);
  await user.keyboard(" ");
  expect(desktop.setAudioPluginParam).toHaveBeenCalledTimes(1);
  expect(readStoreSlot().state_b64).toBeUndefined();

  await act(async () => { reply.resolve(snapshot(-12, minus12)); await flushWrites(); });
  expect(slider).toHaveValue("-12");
  expect(readStoreSlot().state_b64).toBe(minus12);
  expect((await desktop.api.getAudioState()).find((source) => source.id === primary.id)?.plugin_chain?.[0]?.state_b64).toBe(minus12);
  expectPending(applyButton);
  await user.tab();
  expect(applyButton).toBeDisabled();
  const exported = (await store().exportJson())!;
  expect(parseProject(exported).audio_sources[0]?.plugin_chain?.[0]?.state_b64).toBe(minus12);
  expect(desktop.updateAudioSource).not.toHaveBeenCalled();

  await keyboard(user, reset(inspector), " ");
  await act(flushWrites);
  expect(desktop.setAudioPluginParam.mock.calls).toStrictEqual([
    [primary.id, "shared", "gain_db", -12], [primary.id, "shared", "gain_db", 0],
  ]);
  expect(slider).toHaveValue("0");
  expect(readStoreSlot().state_b64).toBe(zero);
  expect(desktop.updateAudioSource).not.toHaveBeenCalled();

  await act(async () => { await store().importJson(exported); await flushWrites(); });
  expect(readStoreSlot().state_b64).toBe(minus12);
  expect(parseProject((await store().exportJson())!).audio_sources[0]?.plugin_chain?.[0]?.state_b64).toBe(minus12);
  expect(desktop.updateAudioSource).not.toHaveBeenCalled();
});

it("retains_acknowledged_params_and_state_after_private_errors", async () => {
  const desktop = await desktopWith(configured(primary, slot({ state_b64: zero })));
  const user = userEvent.setup();
  const initial = deferred<AudioPluginParamDescriptor[]>();
  desktop.getAudioPluginParams.mockReturnValueOnce(initial.promise);
  desktop.setAudioPluginParam
    .mockRejectedValueOnce(new Error(privateError))
    .mockResolvedValueOnce(snapshot(6, minus12))
    .mockResolvedValueOnce(snapshot(-12, minus12));
  desktop.openAudioPluginEditor.mockRejectedValueOnce(new Error(privateError));
  await renderWith(desktop.api);
  const notices = store().toasts;
  const inspector = await expand(user);
  await inspector.findByText("パラメータを読み込み中", exact);
  expect(inspector.queryByRole("slider", { name: "Gain" })).toBeNull();
  await act(async () => { initial.reject(new Error(privateError)); });
  expect(inspector.getByRole("alert")).toHaveTextContent("パラメータを読み込めませんでした");
  const retry = inspector.getByRole("button", { name: "再試行" });
  await keyboard(user, retry);
  const slider = await inspector.findByRole<HTMLInputElement>("slider", { name: "Gain" });
  expect(desktop.getAudioPluginParams.mock.calls.slice(0, 2)).toStrictEqual([
    [primary.id, "shared"], [primary.id, "shared"],
  ]);
  expect(slider).toHaveValue("0");

  function assertPrivate() {
    for (const word of privateError.split(" ")) {
      expect(document.body).not.toHaveTextContent(word);
      expect(JSON.stringify(store().toasts)).not.toContain(word);
    }
    expect(store().toasts).toEqual(notices);
  }
  assertPrivate();
  for (const [index, value] of [-12, -6].entries()) {
    fireEvent.change(slider, { target: { value: String(value) } });
    const button = apply(inspector);
    await keyboard(user, button);
    await act(flushWrites);
    expect(desktop.setAudioPluginParam).toHaveBeenNthCalledWith(index + 1, primary.id, "shared", "gain_db", value);
    expect(inspector.getByRole("alert")).toHaveTextContent("パラメータを保存できませんでした");
    expect(slider).toHaveValue("0");
    expect(slider).not.toHaveAttribute("aria-invalid", "true");
    expect(readStoreSlot().state_b64).toBe(zero);
    expectPending(button);
    assertPrivate();
  }

  fireEvent.change(slider, { target: { value: "-12" } });
  await keyboard(user, apply(inspector));
  await act(flushWrites);
  expect(desktop.setAudioPluginParam).toHaveBeenNthCalledWith(3, primary.id, "shared", "gain_db", -12);
  expect(slider).toHaveValue("-12");
  expect(readStoreSlot().state_b64).toBe(minus12);
  expect(inspector.queryByText("パラメータを保存できませんでした", exact)).toBeNull();
  expect(desktop.updateAudioSource).not.toHaveBeenCalled();

  const toggle = open(inspector);
  await keyboard(user, toggle);
  await inspector.findByText("エディタを更新できませんでした", exact);
  expect(inspector.getByRole("alert")).toHaveTextContent("エディタを更新できませんでした");
  status(inspector, "クローズ");
  expect(open(inspector)).toBe(toggle);
  expect(toggle).toHaveFocus();
  expect(toggle).not.toBeDisabled();
  expect(readStoreSlot().state_b64).toBe(minus12);
  assertPrivate();
  await keyboard(user, toggle);
  await inspector.findByText("フローティング表示中", exact);
  expect(close(inspector)).toHaveFocus();
});

it("shows_unsupported_unavailable_and_empty_without_mutating_slots", async () => {
  vi.useFakeTimers();
  const user = userEvent.setup({ advanceTimers: vi.advanceTimersByTime });
  const invert = slot({ id: "invert", name: "Invert", plugin_id: "mock.invert" });
  const disabled = slot({ id: "disabled", name: "Disabled", enabled: false, state_b64: legacy });
  const paramsOnly = slot({ id: "params-only", name: "Params Only" });
  const desktop = await desktopWith(configured(primary, invert, slot(), disabled, paramsOnly));
  let recovering = true;
  desktop.getAudioPluginEditorState.mockImplementation(async (_sourceId, slotId) => {
    if (slotId === "invert" || slotId === "params-only") return unsupported;
    return recovering ? unavailable : closed;
  });
  desktop.getAudioPluginParams.mockImplementation(async (_sourceId, slotId) => {
    if (slotId === "invert") return [];
    if (slotId === "shared" && recovering) throw new Error(hostUnavailable);
    return [gain()];
  });
  const view = await renderWith(desktop.api);
  const baseline = sourceState();
  async function inspect(label: string) {
    await act(async () => { await keyboard(user, disclosure(primary, label)); });
    return panel(primary, label);
  }

  const noEditor = await inspect("Invert (1)");
  status(noEditor, "ネイティブエディタ未対応");
  expect(noEditor.getByText("編集できるパラメータがありません", exact)).toBeVisible();
  const fault = await inspect("Room Gain (2)");
  status(fault, "プラグインホストを利用できません");
  expect(fault.queryByRole("slider")).toBeNull();
  const dormant = await inspect("Disabled (3)");
  expect(dormant.getByText("プラグインは無効です", exact)).toBeVisible();
  const independent = await inspect("Params Only (4)");
  status(independent, "ネイティブエディタ未対応");
  expect(range(independent)).toBeEnabled();
  expect(reset(independent)).toBeEnabled();
  for (const inspector of [noEditor, fault, dormant, independent]) {
    expect(mode(inspector)).toBeDisabled();
    const button = open(inspector);
    expect(button).toBeDisabled();
    await act(async () => { await user.click(button); await user.keyboard("{Enter} "); });
  }
  expect(desktop.getAudioPluginEditorState.mock.calls.some(([, id]) => id === "disabled")).toBe(false);
  expect(desktop.getAudioPluginParams.mock.calls.some(([, id]) => id === "disabled")).toBe(false);

  const readCount = () => desktop.getAudioPluginParams.mock.calls.filter(([, id]) => id === "shared").length;
  expect(readCount()).toBe(1);
  recovering = false;
  await act(async () => { await vi.advanceTimersByTimeAsync(250); });
  status(fault, "クローズ");
  expect(open(fault)).toBeEnabled();
  expect(mode(fault)).toBeEnabled();
  expect(range(fault)).toBeEnabled();
  expect(readCount()).toBe(2);
  expect(sourceState()).toStrictEqual(baseline);
  expect(desktop.openAudioPluginEditor).not.toHaveBeenCalled();
  expect(desktop.closeAudioPluginEditor).not.toHaveBeenCalled();
  expect(desktop.setAudioPluginParam).not.toHaveBeenCalled();
  expect(desktop.updateAudioSource).not.toHaveBeenCalled();
  view.unmount();

  const browser = await browserWith(configured(primary, slot({ state_b64: legacy })));
  const readEditor = vi.spyOn(browser, "getAudioPluginEditorState");
  const readParams = vi.spyOn(browser, "getAudioPluginParams");
  const mutate = [
    vi.spyOn(browser, "openAudioPluginEditor"), vi.spyOn(browser, "closeAudioPluginEditor"),
    vi.spyOn(browser, "setAudioPluginParam"), vi.spyOn(browser, "updateAudioSource"),
  ];
  const saved = await browser.exportProjectJson();
  const persisted = storage();
  await renderWith(browser);
  const browserPanel = await inspect("Room Gain (1)");
  expect(browserPanel.getByText("この環境ではプラグインを操作できません", exact)).toBeVisible();
  expect(mode(browserPanel)).toBeDisabled();
  expect(open(browserPanel)).toBeDisabled();
  expect(browserPanel.queryByRole("slider")).toBeNull();
  await act(async () => { await user.click(open(browserPanel)); await user.keyboard("{Enter} "); });
  await act(async () => { await vi.advanceTimersByTimeAsync(500); });
  for (const spy of [readEditor, readParams, ...mutate]) expect(spy).not.toHaveBeenCalled();
  expect(readStoreSlot().state_b64).toBe(legacy);
  expect(await browser.exportProjectJson()).toBe(saved);
  expect(storage()).toStrictEqual(persisted);
});

it("ignores_stale_editor_reads_and_parameter_acks_after_slot_replacement", async () => {
  const original = slot({ state_b64: zero });
  const replacement = slot({ plugin_id: "mock.stateful", name: "Room Mix", state_b64: half });
  const desktopA = await desktopWith(configured(primary, original), configured(secondary, original));
  const desktopB = await desktopWith(configured(primary, slot({ state_b64: six })), configured(secondary, original));
  const user = userEvent.setup();
  const oldSet = deferred<AudioPluginParamSnapshot>();
  const oldEditor = deferred<AudioPluginEditorState>();
  const oldParams = deferred<AudioPluginParamDescriptor[]>();
  const gatedEditorRead = vi.fn(() => oldEditor.promise);
  let gateEditor = false;
  desktopA.getAudioPluginEditorState.mockImplementation(async (sourceId) =>
    gateEditor && sourceId === primary.id ? gatedEditorRead() : closed);
  desktopA.getAudioPluginParams.mockImplementation(async (sourceId) => {
    if (sourceId === secondary.id) return oldParams.promise;
    return readStoreSlot().plugin_id === "mock.stateful" ? [mix(0.5)] : [gain()];
  });
  desktopA.setAudioPluginParam.mockReturnValueOnce(oldSet.promise);
  desktopB.getAudioPluginEditorState.mockResolvedValue(embedded);
  desktopB.getAudioPluginParams.mockResolvedValue([gain(6)]);
  await renderWith(desktopA.api);

  const oldPanel = await expand(user);
  const oldSlider = await oldPanel.findByRole("slider", { name: "Gain" });
  fireEvent.change(oldSlider, { target: { value: "-12" } });
  await keyboard(user, apply(oldPanel));
  await waitFor(() => expect(desktopA.setAudioPluginParam).toHaveBeenCalledExactlyOnceWith(primary.id, "shared", "gain_db", -12));

  act(() => store().patchAudio(primary.id, { plugin_chain: [replacement] }));
  expect(readStoreSlot()).toStrictEqual(replacement);
  await act(async () => { oldSet.resolve(snapshot(-12, minus12)); await flushWrites(); });
  expect(readStoreSlot()).toStrictEqual(replacement);
  expect(desktopA.updateAudioSource).toHaveBeenCalledTimes(1);
  expect(desktopA.updateAudioSource.mock.calls[0]?.[0].plugin_chain).toStrictEqual([replacement]);
  const replacedTrigger = disclosure(primary, "Room Mix (1)");
  expect(replacedTrigger).toHaveAttribute("aria-expanded", "false");
  const replaced = await expand(user, primary, "Room Mix (1)");
  expect(await replaced.findByRole("slider", { name: "Mix" })).toHaveValue("0.5");
  expect(replaced.queryByRole("slider", { name: "Gain" })).toBeNull();

  await expand(user, secondary);
  await waitFor(() => expect(desktopA.getAudioPluginParams).toHaveBeenCalledWith(secondary.id, "shared"));
  await keyboard(user, replacedTrigger);
  gateEditor = true;
  await expand(user, primary, "Room Mix (1)");
  expect(gatedEditorRead).toHaveBeenCalledTimes(1);

  await act(async () => { await resetStudio(desktopB.api); });
  const bPanel = await expand(user);
  await bPanel.findByText("埋め込み表示中", exact);
  expect(await bPanel.findByRole("slider", { name: "Gain" })).toHaveValue("6");
  const bNotices = store().toasts;
  await act(async () => {
    oldEditor.resolve(floating);
    oldParams.reject(new Error(privateError));
  });
  status(bPanel, "埋め込み表示中");
  expect(bPanel.queryByText("フローティング表示中", exact)).toBeNull();
  expect(bPanel.queryByRole("alert")).toBeNull();
  expect(range(bPanel)).toHaveValue("6");
  expect(readStoreSlot().state_b64).toBe(six);
  expect(store().toasts).toEqual(bNotices);
  expect(desktopB.setAudioPluginParam).not.toHaveBeenCalled();

  const current = deferred<AudioPluginParamSnapshot>();
  desktopB.setAudioPluginParam.mockImplementationOnce(async (sourceId, slotId) =>
    desktopB.persist(sourceId, slotId, await current.promise));
  fireEvent.change(range(bPanel), { target: { value: "-12" } });
  await keyboard(user, apply(bPanel));
  await waitFor(() => expect(desktopB.setAudioPluginParam).toHaveBeenCalledExactlyOnceWith(primary.id, "shared", "gain_db", -12));
  await keyboard(user, disclosure());
  expect(disclosure()).toHaveAttribute("aria-expanded", "false");
  await act(async () => { current.resolve(snapshot(-12, minus12)); await flushWrites(); });
  expect(readStoreSlot().state_b64).toBe(minus12);
  expect(desktopB.updateAudioSource).not.toHaveBeenCalled();

  const late = deferred<AudioPluginEditorState>();
  const lateRead = vi.fn(() => late.promise);
  desktopB.getAudioPluginEditorState.mockImplementationOnce(lateRead);
  await expand(user);
  expect(lateRead).toHaveBeenCalledTimes(1);
  const browser = await browserWith(configured(primary, slot({ state_b64: legacy })));
  const before = await browser.exportProjectJson();
  await act(async () => { await resetStudio(browser); });
  const browserPanel = await expand(user);
  await act(async () => { late.reject(new Error(privateError)); });
  expect(browserPanel.getByText("この環境ではプラグインを操作できません", exact)).toBeVisible();
  expect(browserPanel.queryByRole("alert")).toBeNull();
  expect(browserPanel.queryByRole("slider")).toBeNull();
  expect(readStoreSlot().state_b64).toBe(legacy);
  expect(await browser.exportProjectJson()).toBe(before);
  expect(document.body).not.toHaveTextContent("0xBADFACE");
});

it("rebases_queued_source_writes_onto_acknowledged_plugin_state", async () => {
  const target = slot({ state_b64: zero });
  const sibling = slot({ id: "legacy", name: "Mix", plugin_id: "mock.stateful", state_b64: legacy });
  const desktop = await desktopWith(configured(primary, target, sibling));
  const user = userEvent.setup();
  const pending = deferred<AudioPluginParamSnapshot>();
  desktop.setAudioPluginParam.mockImplementationOnce(async (sourceId, slotId) => {
    return desktop.persist(sourceId, slotId, await pending.promise);
  });
  await renderWith(desktop.api);
  const inspector = await expand(user);
  await inspector.findByRole("slider", { name: "Gain" });
  await keyboard(user, open(inspector));
  await inspector.findByText("フローティング表示中", exact);
  const trigger = disclosure();
  fireEvent.change(range(inspector), { target: { value: "-12" } });
  await keyboard(user, apply(inspector));
  await waitFor(() => expect(desktop.setAudioPluginParam).toHaveBeenCalledExactlyOnceWith(primary.id, "shared", "gain_db", -12));

  act(() => store().patchAudio(primary.id, { gain_db: -9 }));
  await keyboard(user, chain().getByRole("button", { name: "Room Gain (1) を下へ移動" }));
  expect(sourceState().gain_db).toBe(-9);
  expect(sourceState().plugin_chain?.map((entry) => entry.id)).toEqual(["legacy", "shared"]);
  expect(readStoreSlot().state_b64).toBe(zero);
  expect(desktop.updateAudioSource).not.toHaveBeenCalled();

  await act(async () => { pending.resolve(snapshot(-12, minus12)); await flushWrites(); });
  const writes = desktop.updateAudioSource.mock.calls.map(([source]) => source);
  expect(writes.length).toBeGreaterThanOrEqual(1);
  expect(writes.length).toBeLessThanOrEqual(2);
  let completed = 0;
  for (const write of writes) {
    expect(write.id).toBe(primary.id);
    expect(write.plugin_chain?.find((entry) => entry.id === "shared")).toStrictEqual({ ...target, state_b64: minus12 });
    expect(write.plugin_chain?.find((entry) => entry.id === "legacy")).toStrictEqual(sibling);
    const progress = Number(write.gain_db === -9) + Number(write.plugin_chain?.[0]?.id === "legacy");
    expect(progress).toBeGreaterThan(completed);
    completed = progress;
  }
  const expected = configured({ ...primary, gain_db: -9 }, sibling, { ...target, state_b64: minus12 });
  expect(writes.at(-1)).toMatchObject(expected);
  expect(sourceState()).toMatchObject(expected);
  expect((await desktop.api.getAudioState()).find((entry) => entry.id === primary.id)).toMatchObject(expected);
  expect(disclosure(primary, "Room Gain (2)")).toBe(trigger);
  expect(trigger).toHaveAttribute("aria-expanded", "true");
  const moved = panel(primary, "Room Gain (2)");
  status(moved, "フローティング表示中");
  expect(range(moved)).toHaveValue("-12");
  expect(desktop.setAudioPluginParam).toHaveBeenCalledTimes(1);
  expect(desktop.openAudioPluginEditor).toHaveBeenCalledTimes(1);
});
