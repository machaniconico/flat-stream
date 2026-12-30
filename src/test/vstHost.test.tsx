import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { invoke } from "@tauri-apps/api/core";
import { act, cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { AudioDock } from "../components/AudioDock";
import { createBrowserApi } from "../lib/browserEngine";
import { buildDiagnosticBundle, redactUserProfilePaths } from "../lib/diagnostics";
import { defaultAudioSource, emptyProject } from "../lib/presets";
import { parseProject, serializeProject } from "../lib/projectJson";
import { createTauriApi, type StudioApi } from "../lib/studioApi";
import type {
  AudioPluginHostStatus,
  AudioPluginSlot,
  AudioPluginSlotStatus,
  AudioSourceConfig,
} from "../lib/types";
import { flushWrites, resetStudio, useStudio } from "../store/studio";

vi.mock("@tauri-apps/api/core", async (original) => ({
  ...await original<typeof import("@tauri-apps/api/core")>(),
  invoke: vi.fn(),
}));

const badge = "プラグイン応答停止（バイパス中）";
const feedback = "プラグインホストを再起動できませんでした";
const unavailable = { available: false, slots: [] };
const slot = (id: string, overrides: Partial<AudioPluginSlot> = {}): AudioPluginSlot => ({
  id,
  plugin_id: "mock.gain",
  name: "Gain",
  format: "vst3",
  enabled: true,
  bypass_on_error: true,
  ...overrides,
});
const primary = defaultAudioSource({ id: "primary", name: "Primary microphone", kind: "virtual" });
const secondary = defaultAudioSource({ id: "secondary", name: "Second microphone", kind: "virtual" });
const documentWithSources = (...audio_sources: AudioSourceConfig[]) =>
  JSON.stringify({ ...emptyProject("Plugin host"), audio_sources });

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (reason: unknown) => void;
  const promise = new Promise<T>((accept, fail) => {
    resolve = accept;
    reject = fail;
  });
  return { promise, resolve, reject };
}

function status(sourceId: string, slotId: string, patch: Partial<AudioPluginSlotStatus> = {}): AudioPluginSlotStatus {
  return {
    sourceId,
    slotId,
    state: "bypassed_timeout",
    failure: "timeout",
    recovery: "scheduled",
    autoRestartAttempts: 0,
    retryInMs: 100,
    canRestart: true,
    ...patch,
  };
}

const snapshot = (...slots: AudioPluginSlotStatus[]): AudioPluginHostStatus => ({ available: true, slots });
const active = (sourceId: string, slotId: string) =>
  status(sourceId, slotId, { state: "active", failure: null, recovery: "idle", retryInMs: null });
const starting = (sourceId: string, slotId: string) =>
  status(sourceId, slotId, { recovery: "starting", retryInMs: null, canRestart: false });
const restartName = (source: string, name: string, id?: string) =>
  `${source} / ${name}${id ? ` (${id})` : ""} のプラグインホストを再起動`;
const muteButton = (source: string) =>
  screen.getByRole("button", { name: `ミキサー: ${source} をミュート` });
const mixer = () => within(screen.getByRole("region", { name: "音声ミキサー" }));

async function desktop(sources: AudioSourceConfig[]) {
  const browser = createBrowserApi();
  await browser.importProjectJson(documentWithSources(...sources));
  const getAudioPluginStatus = vi.fn<StudioApi["getAudioPluginStatus"]>().mockResolvedValue(snapshot());
  const restartAudioPluginHost = vi.fn<StudioApi["restartAudioPluginHost"]>();
  const api: StudioApi = {
    ...browser,
    backend: "tauri",
    getSystemCapabilities: async () => ({ ...await browser.getSystemCapabilities(), vstHostAvailable: true }),
    getAudioPluginStatus,
    restartAudioPluginHost,
  };
  await resetStudio(api);
  return { api, getAudioPluginStatus, restartAudioPluginHost };
}

function advance(ms: number) {
  return act(async () => { await vi.advanceTimersByTimeAsync(ms); });
}

async function tabTo(user: ReturnType<typeof userEvent.setup>, button: HTMLElement) {
  for (let tab = 0; tab < 30 && document.activeElement !== button; tab++) await user.tab();
  expect(button).toHaveFocus();
  expect(button.matches(":focus-visible")).toBe(true);
}

beforeEach(() => {
  localStorage.clear();
  vi.mocked(invoke).mockClear();
});

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.restoreAllMocks();
});

it("sparsely round-trips legacy and populated plugin chains", () => {
  const writeRaw = (chain: unknown) => JSON.stringify({
    ...emptyProject(),
    audio_sources: [{ ...primary, plugin_chain: chain }],
  });
  for (const empty of [undefined, null, {}, "none", [], [null, false, {}, { id: "bad" }]]) {
    const project = parseProject(writeRaw(empty));
    expect(project.audio_sources[0]).not.toHaveProperty("plugin_chain");
    expect(JSON.parse(serializeProject(project)).audio_sources[0]).not.toHaveProperty("plugin_chain");
  }

  const maxState = "YWJj".repeat(65_536);
  const required = { id: "State", plugin_id: "Vendor.State-1", format: "vst3" };
  const maxId = "S".repeat(64);
  const maxPluginId = "P".repeat(128);
  const raw = [
    { ...required, format: "VST3" },
    { ...required, name: "  Echo 名 前  ", enabled: false, bypass_on_error: false, state_b64: maxState, ignored: "x" },
    { ...required, name: "Duplicate", plugin_id: "ignored.duplicate" },
    { ...required, id: maxId, plugin_id: maxPluginId, format: "clap", name: "名".repeat(42) + " ab", enabled: 0, bypass_on_error: "false" },
    { ...required, id: "second", format: "vst2", state_b64: "Zg==" },
    { ...required, id: "State2", name: "Z".repeat(128), state_b64: "YWJj" },
    { ...required, id: "State3", name: "Z".repeat(129), state_b64: null },
    { ...required, id: "State4", name: "\ud800", state_b64: maxState + "A" },
    { ...required, id: "State5", name: "control\u0085", state_b64: "Zh==" },
    { ...required, id: "State6", name: "  ", enabled: true, bypass_on_error: true },
    { ...required, id: "overflow" },
  ];
  const expected = [
    { ...required, name: "Echo 名 前", enabled: false, bypass_on_error: false, state_b64: maxState },
    { ...required, id: maxId, plugin_id: maxPluginId, format: "clap", name: maxPluginId, enabled: true, bypass_on_error: true },
    { ...required, id: "second", format: "vst2", name: required.plugin_id, enabled: true, bypass_on_error: true, state_b64: "Zg==" },
    { ...required, id: "State2", name: "Z".repeat(128), enabled: true, bypass_on_error: true, state_b64: "YWJj" },
    ...["State3", "State4", "State5", "State6"].map((id) => ({
      ...required, id, name: required.plugin_id, enabled: true, bypass_on_error: true,
    })),
  ];
  const parsed = parseProject(writeRaw(raw));
  expect(parsed.audio_sources[0]?.plugin_chain).toEqual(expected);
  const saved = JSON.parse(serializeProject(parsed));
  expect(saved.audio_sources[0].plugin_chain).toEqual(expected);
  expect(Object.keys(saved.audio_sources[0].plugin_chain[0])).toEqual([
    "id", "plugin_id", "name", "format", "enabled", "bypass_on_error", "state_b64",
  ]);

  for (const id of ["", "x".repeat(65), "-bad", " id", "id ", "a/b", "a\\b", "a:b", "a\n", "é"]) {
    expect(parseProject(writeRaw([{ ...required, id }])).audio_sources[0]).not.toHaveProperty("plugin_chain");
  }
  for (const plugin_id of [undefined, "", "x".repeat(129), ".bad", "https://plugin", "a\0", 42]) {
    expect(parseProject(writeRaw([{ ...required, plugin_id }])).audio_sources[0]).not.toHaveProperty("plugin_chain");
  }
  for (const state_b64 of ["", "Zg", "Z=g=", "Zh==", "ZXJ=", "YW J", "Zg==\n", "_w==", 3, {}, null, "\ud800"]) {
    const normalized = parseProject(writeRaw([{ ...required, state_b64 }]));
    expect(normalized.audio_sources[0]?.plugin_chain?.[0]).not.toHaveProperty("state_b64");
  }
  for (const name of ["x\u0000y", "x\u007fy", "\tGain", "\udc00", null, 12]) {
    expect(parseProject(writeRaw([{ ...required, name }])).audio_sources[0]?.plugin_chain?.[0]?.name)
      .toBe(required.plugin_id);
  }
  const typed = Object.freeze({
    ...emptyProject(),
    audio_sources: [Object.freeze({ ...primary, plugin_chain: [slot("same"), slot("same"), slot("bad/id")] })],
  });
  const before = structuredClone(typed);
  expect(JSON.parse(serializeProject(typed)).audio_sources[0].plugin_chain).toEqual([slot("same")]);
  expect(typed).toEqual(before);

  const fixture = readFileSync(new URL("./fixtures/rust-core.json", import.meta.url));
  expect(createHash("sha256").update(fixture).digest("hex"))
    .toBe("67d323ecdfc581dded765cf729b3c9df0f3aeb2bab44e66502b2f0bcdb58468c");
});

it("maps desktop IPC and returns deterministic browser fallback", async () => {
  const failed = snapshot(status("primary", "fx"));
  const pending = snapshot(starting("primary", "fx"));
  const call = vi.fn().mockResolvedValueOnce(failed).mockResolvedValueOnce(pending);
  const tauri = createTauriApi(call);
  expect(await tauri.getAudioPluginStatus()).toStrictEqual(failed);
  expect(await tauri.restartAudioPluginHost("primary", "fx")).toStrictEqual(pending);
  expect(call.mock.calls).toStrictEqual([
    ["get_audio_plugin_status"],
    ["restart_audio_plugin_host", { sourceId: "primary", slotId: "fx" }],
  ]);

  const browser = createBrowserApi();
  const chain = [slot("saved", { plugin_id: "unknown.clap", format: "clap", bypass_on_error: false, state_b64: "Zg==" })];
  await browser.importProjectJson(documentWithSources({ ...primary, plugin_chain: chain }));
  const before = await browser.exportProjectJson();
  expect((await browser.getSystemCapabilities()).vstHostAvailable).toBe(false);
  expect(await browser.getAudioPluginStatus()).toStrictEqual(unavailable);
  try {
    await browser.restartAudioPluginHost(primary.id, "saved");
    expect.unreachable("browser restart resolved");
  } catch (error) {
    expect(error instanceof Error ? error.message : error).toBe("Audio plugin host unavailable");
  }
  expect(await browser.exportProjectJson()).toBe(before);
  expect(JSON.parse(before).audio_sources[0].plugin_chain).toEqual(chain);
  expect(invoke).not.toHaveBeenCalled();
});

it("renders and keyboard-restarts only the failed plugin slot", async () => {
  const sources = [
    { ...primary, plugin_chain: [slot("healthy", { name: " Gain " }), slot("failed")] },
    { ...secondary, plugin_chain: [slot("single", { name: "Single" }), slot("off", { enabled: false }), slot("unknown", { plugin_id: "vendor.unknown" })] },
    defaultAudioSource({ id: "empty", name: "Empty channel" }),
  ];
  const rig = await desktop(sources);
  const healthy = active(primary.id, "healthy");
  const first = status(primary.id, "failed");
  const single = status(secondary.id, "single", { state: "bypassed_crashed", failure: "crashed" });
  const off = status(secondary.id, "off", { state: "disabled", failure: null, recovery: "idle", retryInMs: null, canRestart: false });
  const unsupported = status(secondary.id, "unknown", { state: "unavailable", failure: "plugin_unavailable", recovery: "idle", retryInMs: null, canRestart: false });
  const poll = deferred<AudioPluginHostStatus>();
  const restart = deferred<AudioPluginHostStatus>();
  rig.getAudioPluginStatus.mockReturnValueOnce(poll.promise);
  rig.restartAudioPluginHost.mockReturnValueOnce(restart.promise);
  vi.useFakeTimers();
  const user = userEvent.setup({ advanceTimers: vi.advanceTimersByTime });
  render(<AudioDock />);
  expect(mixer().queryByText(badge)).not.toBeInTheDocument();
  expect(mixer().queryByRole("button", { name: /プラグインホストを再起動/ })).not.toBeInTheDocument();
  await act(async () => poll.resolve(snapshot(healthy, first, single, off, unsupported)));

  expect(mixer().getAllByText(badge, { exact: true })).toHaveLength(2);
  const failed = mixer().getByRole("button", { name: restartName(primary.name, "Gain", "failed") });
  const unique = mixer().getByRole("button", { name: restartName(secondary.name, "Single") });
  expect(mixer().getAllByRole("button", { name: /プラグインホストを再起動/ })).toEqual([failed, unique]);
  expect(failed).toHaveTextContent(/^再起動$/);
  expect(failed).toHaveAttribute("type", "button");
  expect(mixer().getByText("Gain", { exact: true })).toBeVisible();
  const live = mixer().getAllByText(badge, { exact: true }).map((element) =>
    element.closest('[aria-live="polite"], [role="status"]') ??
      mixer().getByRole("status"),
  );
  expect(live.every((element) => element.isConnected)).toBe(true);
  await tabTo(user, failed);
  await user.keyboard("{Enter}");
  expect(rig.restartAudioPluginHost).toHaveBeenCalledExactlyOnceWith(primary.id, "failed");
  expect(failed).toHaveAttribute("aria-disabled", "true");
  expect(failed).not.toHaveAttribute("disabled");
  expect(failed).toHaveFocus();
  await user.keyboard(" ");
  await user.keyboard("{Enter}");
  fireEvent.click(failed);
  expect(rig.restartAudioPluginHost).toHaveBeenCalledTimes(1);
  await act(async () => restart.resolve(snapshot(healthy, active(primary.id, "failed"), single, off, unsupported)));
  expect(failed).not.toBeInTheDocument();
  expect(muteButton(primary.name)).toHaveFocus();

  rig.restartAudioPluginHost.mockResolvedValueOnce(snapshot(healthy, active(primary.id, "failed"), active(secondary.id, "single")));
  await tabTo(user, unique);
  await user.keyboard(" ");
  expect(rig.restartAudioPluginHost).toHaveBeenLastCalledWith(secondary.id, "single");
  expect(rig.restartAudioPluginHost).toHaveBeenCalledTimes(2);
  expect(mixer().queryByText(badge)).not.toBeInTheDocument();
  expect(muteButton(secondary.name)).toHaveFocus();
  fireEvent.click(muteButton(primary.name));
  fireEvent.change(mixer().getByRole("slider", { name: `ミキサー: ${primary.name} の音量` }), { target: { value: "-12.5" } });
  await act(flushWrites);
  expect((await rig.api.getAudioState()).find((source) => source.id === primary.id))
    .toMatchObject({ muted: true, gain_db: -12.5 });
  expect(mixer().getByRole("meter", { name: `ミキサー: ${primary.name} のレベル` })).toBeInTheDocument();

  cleanup();
  const browser = createBrowserApi();
  await browser.importProjectJson(documentWithSources(...sources));
  const browserPoll = vi.spyOn(browser, "getAudioPluginStatus");
  await resetStudio(browser);
  render(<AudioDock />);
  await advance(750);
  expect(browserPoll).not.toHaveBeenCalled();
  expect(invoke).not.toHaveBeenCalled();
  expect(mixer().queryByText(badge)).not.toBeInTheDocument();
  expect(mixer().queryByRole("button", { name: /プラグインホストを再起動/ })).not.toBeInTheDocument();
});

it("keeps focus and ignores stale polls during restart or project replacement", async () => {
  const source = { ...primary, plugin_chain: [slot("fx")] };
  const rig = await desktop([source]);
  const failed = status(primary.id, "fx");
  const oldPoll = deferred<AudioPluginHostStatus>();
  const firstRestart = deferred<AudioPluginHostStatus>();
  const nextPoll = deferred<AudioPluginHostStatus>();
  const cooldown = status(primary.id, "fx", { recovery: "cooldown", autoRestartAttempts: 3, retryInMs: 30_000, canRestart: false });
  rig.getAudioPluginStatus
    .mockResolvedValueOnce(snapshot(failed))
    .mockReturnValueOnce(oldPoll.promise)
    .mockReturnValueOnce(nextPoll.promise)
    .mockResolvedValue(snapshot(failed));
  rig.restartAudioPluginHost.mockReturnValueOnce(firstRestart.promise);
  vi.useFakeTimers();
  await act(async () => { render(<AudioDock />); });
  expect(rig.getAudioPluginStatus).toHaveBeenCalledTimes(1);
  const button = mixer().getByRole("button", { name: restartName(primary.name, "Gain") });
  const originalBadge = mixer().getByText(badge, { exact: true });
  button.focus();
  await advance(250);
  expect(rig.getAudioPluginStatus).toHaveBeenCalledTimes(2);
  fireEvent.click(button);
  expect(button).toHaveFocus();
  expect(button).toHaveAttribute("aria-disabled", "true");

  // Eligibility in the returned snapshot differs from the pending dispatch state.
  // It must become actionable immediately, even with the old call still in flight.
  await act(async () => firstRestart.resolve(snapshot(failed)));
  expect(button).not.toHaveAttribute("aria-disabled", "true");
  expect(rig.getAudioPluginStatus).toHaveBeenCalledTimes(2);
  await advance(249);
  expect(rig.getAudioPluginStatus).toHaveBeenCalledTimes(2);
  await advance(1);
  expect(rig.getAudioPluginStatus).toHaveBeenCalledTimes(2);
  await act(async () => oldPoll.resolve(snapshot(active(primary.id, "fx"))));
  expect(rig.getAudioPluginStatus).toHaveBeenCalledTimes(3);
  expect(button).toHaveFocus();
  expect(originalBadge).toBeVisible();

  await act(async () => nextPoll.resolve(snapshot(starting(primary.id, "fx"))));
  expect(button).toHaveAttribute("aria-disabled", "true");
  expect(button).not.toHaveAttribute("disabled");
  expect(button).toHaveFocus();
  expect(originalBadge).toBeVisible();
  rig.getAudioPluginStatus.mockResolvedValueOnce(snapshot(cooldown));
  await advance(250);
  expect(button).toHaveAttribute("aria-disabled", "true");
  expect(button).toHaveFocus();
  expect(originalBadge).toBeVisible();
  fireEvent.click(button);
  expect(rig.restartAudioPluginHost).toHaveBeenCalledTimes(1);

  await advance(250);
  expect(button).not.toHaveAttribute("aria-disabled", "true");
  const rawError = "vendor stack /Users/privateUser92/fx state=UFJJVkFURTky";
  rig.restartAudioPluginHost.mockRejectedValueOnce(new Error(rawError));
  await act(async () => { fireEvent.click(button); });
  expect(screen.getByText(feedback, { exact: true })).toBeVisible();
  expect(document.body).not.toHaveTextContent(rawError);
  expect(screen.queryByLabelText(/privateUser92|UFJJVkFURTky/)).not.toBeInTheDocument();
  expect(button).toHaveFocus();
  expect(button).not.toHaveAttribute("aria-disabled", "true");
  expect(originalBadge).toBeVisible();

  // With no in-flight call, the delay is measured from the restart response.
  const current = deferred<AudioPluginHostStatus>();
  rig.restartAudioPluginHost.mockReturnValueOnce(current.promise);
  fireEvent.click(button);
  const beforeResolution = rig.getAudioPluginStatus.mock.calls.length;
  await act(async () => current.resolve(snapshot(active(primary.id, "fx"))));
  expect(originalBadge).not.toBeInTheDocument();
  expect(button).not.toBeInTheDocument();
  expect(muteButton(primary.name)).toHaveFocus();
  expect(rig.getAudioPluginStatus).toHaveBeenCalledTimes(beforeResolution);
  const obsolete = deferred<AudioPluginHostStatus>();
  rig.getAudioPluginStatus.mockReturnValueOnce(obsolete.promise);
  await advance(249);
  expect(rig.getAudioPluginStatus).toHaveBeenCalledTimes(beforeResolution);
  await advance(1);
  expect(rig.getAudioPluginStatus).toHaveBeenCalledTimes(beforeResolution + 1);

  rig.getAudioPluginStatus.mockResolvedValue(snapshot(active(primary.id, "fx")));
  await act(async () => {
    const replacement = { ...source, plugin_chain: [slot("fx", { plugin_id: "mock.invert", name: "Replacement" })] };
    expect(await useStudio.getState().importJson(documentWithSources(replacement))).toBeNull();
  });
  await act(async () => obsolete.resolve(snapshot(failed)));
  await advance(250);
  expect(mixer().queryByText(badge)).not.toBeInTheDocument();
  expect(mixer().queryByRole("button", { name: /プラグインホストを再起動/ })).not.toBeInTheDocument();
  rig.getAudioPluginStatus.mockRejectedValueOnce(new Error("unknown command"));
  await advance(250);
  expect(muteButton(primary.name)).toBeEnabled();
});

it("redacts profile paths with native parity before diagnostic export", async () => {
  const cases = [
    ["plugin failed at /home/ren/.vst3/a.vst3", "plugin failed at /home/[REDACTED]/.vst3/a.vst3"],
    ['"/Users/名 前/Library/Plug-Ins/p" /opt/vst', '"/Users/[REDACTED]/Library/Plug-Ins/p" /opt/vst'],
    [String.raw`C:\\Users\\Ren\\AppData\\p.clap`, String.raw`C:\\Users\\[REDACTED]\\AppData\\p.clap`],
    ["d:/uSeRs/Ren/AppData", "d:/uSeRs/[REDACTED]/AppData"],
    ["file:///home/M%20K/.vst3/p", "file:///home/[REDACTED]/.vst3/p"],
    ["%2Fhome%2Fren%2Fp", "%2Fhome%2F[REDACTED]%2Fp"],
    ["/home/ren%2Fp", "/home/[REDACTED]%2Fp"],
    ["failed at /Users/ren", "failed at /Users/[REDACTED]"],
    ['checked "/Users/ren" and /usr/lib/vst3', 'checked "/Users/[REDACTED]" and /usr/lib/vst3'],
    ["/Users/ren, /usr/lib/vst3", "/Users/[REDACTED], /usr/lib/vst3"],
    ["/Users/ren /usr/lib/vst3", "/Users/[REDACTED] /usr/lib/vst3"],
    ['"/home/"', '"/home/"'],
    ["/Users/[REDACTED])", "/Users/[REDACTED])"],
    ["/home/[REDACTED]extra/p", "/home/[REDACTED]/p"],
    [String.raw`\/Users\/\u540D\u0020\u524D\/p`, String.raw`\/Users\/[REDACTED]\/p`],
    ["%252Fhome%252Fren%252Fp", "%252Fhome%252F[REDACTED]%252Fp"],
    [String.raw`/home/r\u00ZZ/p tail`, "/home/[REDACTED]"],
    ["/home/r%0Aen/p tail\nnext", "/home/[REDACTED]\nnext"],
    [String.raw`FILE://localhost/d:\uSeRs//Ren\p`, String.raw`FILE://localhost/d:\uSeRs//[REDACTED]\p`],
    ["/usr/lib/vst3 /Library/Audio/Plug-Ins/VST3", "/usr/lib/vst3 /Library/Audio/Plug-Ins/VST3"],
    [String.raw`C:\Program Files\Common Files\VST3 /srv/home/service/plugin`, String.raw`C:\Program Files\Common Files\VST3 /srv/home/service/plugin`],
    ["https://example.invalid/home/ren/plugin", "https://example.invalid/home/ren/plugin"],
  ] as const;
  for (const [input, expected] of cases) {
    expect(redactUserProfilePaths(input), input).toBe(expected);
    expect(redactUserProfilePaths(expected), expected).toBe(expected);
  }
  const before = '{"failed at /Users/ren":["failed at %2Fhome%2Fren","failed at /Users/ren"],"last":"failed at /Users/ren"}';
  const after = '{"failed at /Users/[REDACTED]":["failed at %2Fhome%2F[REDACTED]","failed at /Users/[REDACTED]"],"last":"failed at /Users/[REDACTED]"}';
  expect(redactUserProfilePaths(before)).toBe(after);
  expect(redactUserProfilePaths(after)).toBe(after);

  const api = createBrowserApi();
  const outputStatus = await api.getOutputStats();
  const input = {
    mode: "browser",
    os: "browser",
    exportedAtMs: 1,
    outputSettings: emptyProject().output,
    outputStatus: {
      ...outputStatus,
      recordingError: "vendor-error-92 /Users/privateUser92/p state=UFJJVkFURTky",
      streamingError: "failed at %2Fhome%2FprivateUser92",
    },
    singleStreamUrl: "srt://example.invalid:9000?passphrase=privatePass92",
  } as const;
  const raw = buildDiagnosticBundle(input);
  expect(JSON.parse(raw).output_status).toMatchObject({
    recording_error: { message: "[REDACTED]" },
    streaming_error: { message: "[REDACTED]" },
    single_stream_endpoint: "srt://[REDACTED]",
  });
  for (const secret of ["vendor-error-92", "privateUser92", "%2Fhome%2FprivateUser92", "UFJJVkFURTky", "privatePass92"]) {
    expect(raw).not.toContain(secret);
  }
  const failure = "Could not export a safe diagnostic bundle";
  for (const candidate of ["schema_version", "Flat%20Stream"]) {
    expect(() => buildDiagnosticBundle({ ...input, secretCandidates: [candidate] })).toThrow(failure);
  }

  // Inject only at serialization so the final-byte check sees data absent from the projection.
  const stringify = JSON.stringify;
  let serialized = after;
  const spy = vi.spyOn(JSON, "stringify").mockImplementation((value: unknown) => (
    typeof value === "object" && value !== null && "schema_version" in value
      ? serialized
      : stringify(value)
  ));
  try {
    expect(buildDiagnosticBundle(input)).toBe(after);
    expect(JSON.parse(buildDiagnosticBundle(input))).toEqual(JSON.parse(after));
    for (const invalid of [
      '{"path":"/Users/privateUser92"}',
      '{"/Users/privateUser92":"value"}',
      '["%252Fhome%252FprivateUser92"]',
      '{"\\u002fUsers\\u002fprivateUser92":"value"}',
      '{"path":"\\u002fUsers\\u002fprivateUser92"}',
      '{"path":',
    ]) {
      serialized = invalid;
      expect(() => buildDiagnosticBundle(input)).toThrow(failure);
    }
  } finally {
    spy.mockRestore();
  }
});
