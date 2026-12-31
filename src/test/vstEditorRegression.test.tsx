import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { AudioPluginEditor } from "../components/AudioPluginEditor";
import { createBrowserApi } from "../lib/browserEngine";
import { defaultAudioSource, emptyProject } from "../lib/presets";
import { serializeProject } from "../lib/projectJson";
import type { StudioApi } from "../lib/studioApi";
import type { AudioPluginEditorState } from "../lib/types";
import { flushWrites, resetStudio, useStudio } from "../store/studio";

const requested = 1.8999999999999986;
const acknowledged = 1.8999999999999984;
const state_b64 = "RlMzRz/+ZmZmZmZf";
const source = {
  ...defaultAudioSource({ id: "mic", name: "Mic", kind: "virtual" }),
  plugin_chain: [{
    id: "slot", plugin_id: "mock.gain", format: "vst3" as const, name: "Gain",
    enabled: true, bypass_on_error: true, state_b64: "RlMzRwAAAAAAAAAA",
  }],
};
const project = serializeProject({ ...emptyProject("Gain"), audio_sources: [source] });
const store = () => useStudio.getState();
const slot = () => store().project.audio_sources[0]!.plugin_chain![0]!;

async function setup(value: number) {
  const api = createBrowserApi();
  await api.importProjectJson(project);
  const snapshot = {
    param: { id: "gain_db", name: "Gain", min: -24, max: 24, default_value: 0, value, unit: "dB" },
    state_b64,
  };
  const updateAudioSource = vi.fn(api.updateAudioSource);
  await resetStudio({ ...api, backend: "tauri", updateAudioSource, setAudioPluginParam: async () => snapshot });
  return { snapshot, updateAudioSource };
}

afterEach(async () => {
  cleanup();
  vi.useRealTimers();
  await flushWrites();
  vi.restoreAllMocks();
});

it("keeps the native decimal acknowledgement and forwards its bytes on the next fader write", async () => {
  const { snapshot, updateAudioSource } = await setup(acknowledged);
  const edit = store().setAudioPluginParam("mic", "slot", "gain_db", requested);
  store().patchAudio("mic", { gain_db: -9 });
  await expect(edit).resolves.toEqual(snapshot);
  await flushWrites();
  expect(slot().state_b64).toBe(state_b64);
  expect(updateAudioSource).toHaveBeenCalledWith(expect.objectContaining({
    gain_db: -9, plugin_chain: [expect.objectContaining({ state_b64 })],
  }));
});

it.each([
  [requested, requested + 5 * Number.EPSILON],
  [24.000000000000004, 24],
  [24, 24.000000000000004],
  [0, NaN],
])("rejects invalid edit %s acknowledged as %s without updating state", async (input, reply) => {
  await setup(reply);
  const before = slot().state_b64;
  await expect(store().setAudioPluginParam("mic", "slot", "gain_db", input)).rejects.toThrow();
  expect(slot().state_b64).toBe(before);
});

it("persists browser plugin state on import and source edits while controls leave storage untouched", async () => {
  const key = "flat-stream.audio-plugin-states";
  localStorage.removeItem(key);
  const api = createBrowserApi();
  await api.importProjectJson(project);
  expect(localStorage.getItem(key)).toContain(source.plugin_chain[0]!.state_b64);
  await api.updateAudioSource({ ...source, gain_db: -9 });
  expect((await api.getAudioState())[0]!.plugin_chain).toEqual(source.plugin_chain);
  await api.updateAudioSource({ ...source, plugin_chain: [{ ...source.plugin_chain[0]!, state_b64 }] });
  expect(JSON.parse(localStorage.getItem(key)!)).toEqual([
    { source_id: "mic", slot_id: "slot", plugin_id: "mock.gain", state_b64 },
  ]);
  const before = await api.exportProjectJson();
  const read = vi.spyOn(Storage.prototype, "getItem");
  const write = vi.spyOn(Storage.prototype, "setItem");
  expect(await api.getAudioPluginParams("mic", "slot")).toEqual([]);
  expect(await api.getAudioPluginEditorState("mic", "slot")).toEqual({ state: "unavailable" });
  const unavailable = "Audio plugin host unavailable";
  await expect(api.setAudioPluginParam("mic", "slot", "gain_db", requested)).rejects.toThrow(unavailable);
  await expect(api.openAudioPluginEditor("mic", "slot", "embedded")).rejects.toThrow(unavailable);
  await expect(api.closeAudioPluginEditor("mic", "slot")).rejects.toThrow(unavailable);
  expect(await api.exportProjectJson()).toBe(before);
  expect(read).not.toHaveBeenCalled();
  expect(write).not.toHaveBeenCalled();
});

const hostUnavailable = "プラグインホストを利用できません";
const gain = { id: "gain_db", name: "Gain", min: -24, max: 24, default_value: 0, value: 0, unit: "dB" };
const tick = (ms: number) => act(async () => { await vi.advanceTimersByTimeAsync(ms); });

async function openInspector(replies: Pick<StudioApi, "getAudioPluginEditorState" | "getAudioPluginParams">) {
  const api = createBrowserApi();
  await api.importProjectJson(project);
  await resetStudio({ ...api, backend: "tauri", ...replies });
  vi.useFakeTimers();
  render(<AudioPluginEditor sourceId="mic" slot={slot()} label="Gain" />);
  fireEvent.click(screen.getByRole("button", { name: "Gain のエディタとパラメータ" }));
  await tick(0);
}

it.each([
  { state: ["closed"] }, { state: ["unsupported"] }, { state: null }, {}, null, "closed",
])("rejects the malformed editor reply %j and recovers through retry", async (reply) => {
  const getAudioPluginEditorState = vi.fn<StudioApi["getAudioPluginEditorState"]>()
    .mockResolvedValue(reply as unknown as AudioPluginEditorState);
  await openInspector({ getAudioPluginEditorState, getAudioPluginParams: async () => [gain] });
  expect(screen.getByRole("alert")).toHaveTextContent("エディタを更新できませんでした");
  expect(screen.getByRole("button", { name: "エディタを開く" })).toBeDisabled();
  expect(screen.queryByText("クローズ")).toBeNull();
  getAudioPluginEditorState.mockResolvedValue({ state: "closed" });
  fireEvent.click(screen.getByRole("button", { name: "再試行" }));
  await tick(0);
  expect(screen.queryByRole("alert")).toBeNull();
  expect(screen.getByText("クローズ")).toBeVisible();
  expect(screen.getByRole("button", { name: "エディタを開く" })).toBeEnabled();
});

it("reloads unavailable parameters at the poll rate while the editor stays closed", async () => {
  const getAudioPluginParams = vi.fn<StudioApi["getAudioPluginParams"]>()
    .mockRejectedValue(new Error("Audio plugin host unavailable"));
  await openInspector({ getAudioPluginEditorState: async () => ({ state: "closed" }), getAudioPluginParams });
  expect(getAudioPluginParams).toHaveBeenCalledTimes(1);
  expect(screen.getByText(hostUnavailable)).toBeVisible();
  for (let poll = 2; poll <= 5; poll++) {
    await tick(249);
    expect(getAudioPluginParams).toHaveBeenCalledTimes(poll - 1);
    await tick(1);
    expect(getAudioPluginParams).toHaveBeenCalledTimes(poll);
    expect(screen.getByText(hostUnavailable)).toBeVisible();
  }

  // A slow reply must not stack requests, and must not flicker the message.
  let reply!: (rows: typeof gain[]) => void;
  getAudioPluginParams.mockReturnValue(new Promise((resolve) => { reply = resolve; }));
  await tick(1000);
  expect(getAudioPluginParams).toHaveBeenCalledTimes(6);
  expect(screen.getByText(hostUnavailable)).toBeVisible();
  await act(async () => { reply([gain]); });
  expect(screen.getByRole("slider", { name: "Gain" })).toBeEnabled();
  expect(screen.queryByText(hostUnavailable)).toBeNull();
  await tick(1000);
  expect(getAudioPluginParams).toHaveBeenCalledTimes(6);
});

it("waits for queued writes before inspecting a slot whose plugin was swapped in place", async () => {
  const mix = { id: "mix", name: "Mix", min: 0, max: 1, default_value: 1, value: 0.5, unit: "" };
  // The host keeps serving the old plugin until the swap has been written.
  let hosted = "mock.gain";
  const releases: (() => void)[] = [];
  const updateAudioSource = vi.fn<StudioApi["updateAudioSource"]>(async (next) => {
    await new Promise<void>((resolve) => { releases.push(resolve); });
    hosted = next.plugin_chain![0]!.plugin_id;
    return next;
  });
  const getAudioPluginEditorState = vi.fn<StudioApi["getAudioPluginEditorState"]>(async () => ({ state: "closed" }));
  const getAudioPluginParams = vi.fn<StudioApi["getAudioPluginParams"]>(
    async () => hosted === "mock.stateful" ? [mix] : [gain]);
  const api = createBrowserApi();
  await api.importProjectJson(project);
  await resetStudio({ ...api, backend: "tauri", updateAudioSource, getAudioPluginEditorState, getAudioPluginParams });
  vi.useFakeTimers();
  const view = render(<AudioPluginEditor sourceId="mic" slot={slot()} label="Plugin" />);

  store().patchAudio("mic", {
    plugin_chain: [{ ...slot(), plugin_id: "mock.stateful", name: "Mix", state_b64: undefined }],
  });
  view.rerender(<AudioPluginEditor sourceId="mic" slot={slot()} label="Plugin" />);
  fireEvent.click(screen.getByRole("button", { name: "Plugin のエディタとパラメータ" }));
  await tick(500);
  expect(updateAudioSource).toHaveBeenCalledTimes(1);
  expect(getAudioPluginEditorState).not.toHaveBeenCalled();
  expect(getAudioPluginParams).not.toHaveBeenCalled();

  // A write queued during the wait must be drained as well.
  store().patchAudio("mic", { gain_db: -9 });
  releases[0]!();
  await tick(500);
  expect(updateAudioSource).toHaveBeenCalledTimes(2);
  expect(getAudioPluginEditorState).not.toHaveBeenCalled();
  expect(getAudioPluginParams).not.toHaveBeenCalled();

  releases[1]!();
  await tick(0);
  expect(screen.getByRole("slider", { name: "Mix" })).toBeEnabled();
  expect(screen.queryByRole("slider", { name: "Gain" })).toBeNull();
  await tick(1000);
  expect(getAudioPluginParams).toHaveBeenCalledTimes(1);
  expect(screen.getByRole("slider", { name: "Mix" })).toBeEnabled();
});
