import { readFileSync } from "node:fs";
import { act, cleanup, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { AudioMatrix } from "../components/AudioMatrix";
import { createBrowserApi } from "../lib/browserEngine";
import { defaultAudioSource, emptyProject } from "../lib/presets";
import { parseProject, serializeProject } from "../lib/projectJson";
import { createTauriApi, type StudioApi } from "../lib/studioApi";
import type {
  AudioPluginCatalog,
  AudioPluginSlot,
  AudioSourceConfig,
  DiscoveredAudioPlugin,
} from "../lib/types";
import { flushWrites, resetStudio, useStudio } from "../store/studio";

const room = { pluginId: "vst3-0123456789abcdef", name: "Room EQ", format: "vst3" } as const;
const tape = { pluginId: "clap-0011223344556677", name: "Tape", format: "clap" } as const;
const otherRoom = { ...room, pluginId: "vst3-fedcba9876543210" } as const;
const hall = { pluginId: "vst3-7766554433221100", name: "Hall", format: "vst3" } as const;
const blank = { text: "プラグインを選択", value: "" };
const unavailable = { available: false, scanned: false, truncated: false, plugins: [] };
const unscanned = { ...unavailable, available: true };
const inventory = (...plugins: DiscoveredAudioPlugin[]): AudioPluginCatalog =>
  ({ available: true, scanned: true, truncated: false, plugins });
const truncatedEmpty = { ...inventory(), truncated: true };
const alertText = "プラグイン一覧を更新できませんでした";
const catalogNote = "検出したプラグインはチェーンに登録できます。ネイティブ処理は未対応です。";

const primary = defaultAudioSource({
  id: "scan-primary",
  name: "Primary microphone",
  kind: "virtual",
  gain_db: -6,
});
const secondary = defaultAudioSource({
  id: "scan-secondary",
  name: "Secondary microphone",
  kind: "virtual",
  gain_db: -12,
  buses: { ...primary.buses, stream: false },
});

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (reason: unknown) => void;
  const promise = new Promise<T>((accept, fail) => {
    resolve = accept;
    reject = fail;
  });
  return { promise, resolve, reject };
}

async function browserWith(...audio_sources: AudioSourceConfig[]) {
  const browser = createBrowserApi();
  await browser.importProjectJson(JSON.stringify({ ...emptyProject("VST discovery"), audio_sources }));
  return browser;
}

async function desktopWith(...sources: AudioSourceConfig[]) {
  const browser = await browserWith(...sources);
  const getDiscoveredAudioPlugins = vi.fn<StudioApi["getDiscoveredAudioPlugins"]>()
    .mockResolvedValue(inventory());
  const scanAudioPlugins = vi.fn<StudioApi["scanAudioPlugins"]>().mockResolvedValue(inventory());
  const updateAudioSource = vi.fn<StudioApi["updateAudioSource"]>((source) =>
    browser.updateAudioSource(source));
  const api: StudioApi = {
    ...browser,
    backend: "tauri",
    getDiscoveredAudioPlugins,
    scanAudioPlugins,
    updateAudioSource,
  };
  return { api, getDiscoveredAudioPlugins, scanAudioPlugins, updateAudioSource };
}

const panel = () => within(screen.getByRole("region", { name: "オーディオプラグイン" }));
const rescan = () => panel().getByRole("button", { name: "プラグインを再スキャン" });
const disclosure = () => panel().getByRole("button", { name: "検出したプラグイン" });
const chainName = (source: AudioSourceConfig) => `${source.name} の DSP プラグインチェーン`;
const chain = (source = primary) => within(screen.getByRole("region", { name: chainName(source) }));
const heading = (source = primary) => screen.getByRole("heading", { name: chainName(source), level: 4 });
const picker = (source = primary) => chain(source).getByRole<HTMLSelectElement>(
  "combobox", { name: "追加するプラグイン" },
);
const add = (source = primary) => chain(source).getByRole("button", { name: "プラグインを追加" });
const chainRows = (source = primary) => within(chain(source).getByRole("list")).getAllByRole("listitem");
const sourceState = (id: string) => useStudio.getState().project.audio_sources
  .find((source) => source.id === id)!;
const disabled = (control: HTMLElement) => expect(control).toHaveAttribute("disabled");

function expectStatus(text: string) {
  expect(panel().getAllByRole("status").map((status) => status.textContent).join(" ")).toContain(text);
}

function options(source = primary) {
  return within(picker(source)).getAllByRole<HTMLOptionElement>("option")
    .map((option) => ({ text: option.textContent, value: option.value }));
}

function choice(plugin: DiscoveredAudioPlugin, disambiguate = false) {
  const text = `${plugin.name} (${plugin.format.toUpperCase()})`;
  return { text: disambiguate ? `${text} — ${plugin.pluginId}` : text, value: plugin.pluginId };
}

function catalogLabels() {
  return within(panel().getByRole("list")).getAllByRole("listitem")
    .map((item) => item.textContent?.trim());
}

function slot(id: string, plugin: DiscoveredAudioPlugin, extras: Partial<AudioPluginSlot> = {}): AudioPluginSlot {
  return {
    id,
    plugin_id: plugin.pluginId,
    name: plugin.name,
    format: plugin.format,
    enabled: true,
    bypass_on_error: true,
    ...extras,
  };
}

function expectChainRows(source: AudioSourceConfig, slots: AudioPluginSlot[]) {
  const rows = chainRows(source);
  expect(rows).toHaveLength(slots.length);
  slots.forEach((entry, index) => {
    const row = rows[index]!;
    expect(row).toHaveTextContent(entry.name);
    expect(row).toHaveTextContent(entry.format.toUpperCase());
    const enabled = within(row).getByRole("checkbox", { name: `${entry.name} (${index + 1}) を有効にする` });
    if (entry.enabled) expect(enabled).toBeChecked();
    else expect(enabled).not.toBeChecked();
  });
}

async function tabTo(user: ReturnType<typeof userEvent.setup>, control: HTMLElement) {
  for (let tab = 0; tab < 100 && document.activeElement !== control; tab++) await user.tab();
  expect(control).toHaveFocus();
  expect(control.matches(":focus-visible")).toBe(true);
}

async function expectSaved(
  desktop: Awaited<ReturnType<typeof desktopWith>>,
  expected: AudioSourceConfig,
  callCount: number,
) {
  await act(flushWrites);
  expect(desktop.updateAudioSource).toHaveBeenCalledTimes(callCount);
  expect(desktop.updateAudioSource).toHaveBeenLastCalledWith(expected);
  expect(sourceState(expected.id)).toStrictEqual(expected);
  const persisted = (await desktop.api.getAudioState()).find((source) => source.id === expected.id);
  expect(persisted).toStrictEqual(expected);
}

function expectNewSlot(entry: AudioPluginSlot, plugin: DiscoveredAudioPlugin) {
  expect(entry.id).toMatch(/^[A-Za-z0-9_.:-]{1,64}$/);
  expect(entry).toStrictEqual(slot(entry.id, plugin));
}

beforeEach(() => localStorage.clear());
afterEach(cleanup);

it("maps discovery IPC and exposes an unavailable browser catalog", async () => {
  const cached = inventory(room, tape);
  const rescanned = { ...inventory(tape), truncated: true };
  const invoke = vi.fn().mockResolvedValueOnce(cached).mockResolvedValueOnce(rescanned);
  const tauri = createTauriApi(invoke);
  expect(await tauri.getDiscoveredAudioPlugins()).toStrictEqual(cached);
  expect(await tauri.scanAudioPlugins()).toStrictEqual(rescanned);
  expect(invoke.mock.calls).toStrictEqual([["get_discovered_audio_plugins"], ["scan_audio_plugins"]]);

  const commands = readFileSync("src-tauri/src/commands.rs", "utf8");
  const registered = readFileSync("src-tauri/src/lib.rs", "utf8")
    .match(/tauri::generate_handler!\[([\s\S]*?)\]/)?.[1]
    ?.split(",").map((entry) => entry.trim());
  const declarations = [...commands.matchAll(
    /#\[tauri::command(?:\([^)]*\))?\]\s*pub (?:async )?fn (\w+)\(([\s\S]*?)\)\s*(?:->|\{)/g,
  )];
  for (const name of ["get_discovered_audio_plugins", "scan_audio_plugins"]) {
    const matching = declarations.filter((match) => match[1] === name);
    expect(matching).toHaveLength(1);
    const declaration = matching[0]!;
    expect(declaration[0]).toMatch(new RegExp(`\\bpub async fn ${name}\\(`));
    expect(declaration[0]).toMatch(/->$/);
    expect(commands.slice(declaration.index! + declaration[0].length))
      .toMatch(/^\s*StudioResult<flat_audio::AudioPluginCatalog>\s*\{/);
    expect(declaration[2]!.split(/,(?![^<]*>)/).map((arg) => arg.trim()).filter(Boolean))
      .toStrictEqual(["studio: Studio<'_>"]);
    expect(registered?.filter((entry) => entry === `commands::${name}`)).toHaveLength(1);
  }

  const existing = slot("saved", room);
  const browser = await browserWith({ ...primary, plugin_chain: [existing] });
  expect(await browser.getDiscoveredAudioPlugins()).toStrictEqual(unavailable);
  expect(await browser.scanAudioPlugins()).toStrictEqual(unavailable);
  await resetStudio(browser);
  const user = userEvent.setup();
  render(<AudioMatrix />);
  await panel().findByText("この環境ではプラグインを検出できません", { exact: true });
  expectStatus("この環境ではプラグインを検出できません");
  disabled(rescan());
  disabled(add());
  expect(rescan()).not.toHaveAttribute("aria-disabled");

  const enable = chain().getByRole("checkbox", { name: "Room EQ (1) を有効にする" });
  expect(enable).toBeChecked();
  await tabTo(user, enable);
  await user.keyboard("[Space]");
  expect(enable).not.toBeChecked();
  await act(flushWrites);
  const saved = (await browser.getAudioState()).find((source) => source.id === primary.id);
  expect(saved?.plugin_chain).toStrictEqual([{ ...existing, enabled: false }]);
});

it("loads the cached inventory once and rescans only on request", async () => {
  const existing = slot("existing", hall);
  const desktop = await desktopWith({ ...primary, plugin_chain: [existing] }, secondary);
  const cached = deferred<AudioPluginCatalog>();
  const rescanned = deferred<AudioPluginCatalog>();
  desktop.getDiscoveredAudioPlugins.mockReturnValueOnce(cached.promise);
  desktop.scanAudioPlugins.mockReturnValueOnce(rescanned.promise);
  await resetStudio(desktop.api);
  const user = userEvent.setup();
  render(<AudioMatrix />);

  expectStatus("プラグイン一覧を読み込み中");
  disabled(rescan());
  expect(rescan()).not.toHaveAttribute("aria-disabled");
  disabled(picker());
  disabled(add());
  expect(desktop.getDiscoveredAudioPlugins).toHaveBeenCalledTimes(1);
  expect(desktop.scanAudioPlugins).not.toHaveBeenCalled();
  await act(async () => cached.resolve(inventory(room, tape)));

  expectStatus("プラグインを 2 件検出");
  expect(panel().getByText(catalogNote, { exact: true })).toBeVisible();
  const toggle = disclosure();
  expect(toggle).toBeInstanceOf(HTMLButtonElement);
  expect(toggle).toHaveAttribute("type", "button");
  expect(toggle).toHaveAttribute("aria-expanded", "false");
  const controlled = document.getElementById(toggle.getAttribute("aria-controls") ?? "");
  expect(controlled).toBeInTheDocument();
  expect(controlled).not.toBeVisible();
  expect(panel().queryByRole("list")).not.toBeInTheDocument();
  await tabTo(user, toggle);
  await user.keyboard("{Enter}");
  expect(toggle).toHaveAttribute("aria-expanded", "true");
  const list = panel().getByRole("list");
  expect(list).toBeVisible();
  expect(controlled?.contains(list)).toBe(true);
  expect(catalogLabels()).toStrictEqual([choice(room).text, choice(tape).text]);
  await user.keyboard("[Space]");
  expect(toggle).toHaveAttribute("aria-expanded", "false");
  expect(controlled).not.toBeVisible();
  expect(panel().queryByRole("list")).not.toBeInTheDocument();
  await user.keyboard("{Enter}");
  expect(toggle).toHaveAttribute("aria-expanded", "true");
  expect(options()).toStrictEqual([blank, choice(room), choice(tape)]);
  expect(options(secondary)).toStrictEqual(options());
  await act(flushWrites);
  expect(desktop.updateAudioSource).not.toHaveBeenCalled();

  act(() => useStudio.getState().patchAudio(secondary.id, { gain_db: -9 }));
  await act(flushWrites);
  expect(desktop.updateAudioSource).toHaveBeenCalledTimes(1);
  expect(sourceState(secondary.id).gain_db).toBe(-9);
  desktop.updateAudioSource.mockClear();
  expect(desktop.getDiscoveredAudioPlugins).toHaveBeenCalledTimes(1);
  expect(desktop.scanAudioPlugins).not.toHaveBeenCalled();

  await user.selectOptions(picker(), tape.pluginId);
  const scanButton = rescan();
  await tabTo(user, scanButton);
  await user.keyboard("{Enter}");
  expectStatus("プラグインをスキャン中");
  expect(catalogLabels()).toStrictEqual([choice(room).text, choice(tape).text]);
  expect(scanButton).toHaveAttribute("aria-disabled", "true");
  expect(scanButton).not.toHaveAttribute("disabled");
  expect(scanButton).toHaveFocus();
  disabled(picker());
  disabled(add());
  expectChainRows(primary, [existing]);
  expect(chain().getByRole("checkbox", { name: "Hall (1) を有効にする" })).toBeEnabled();
  await user.click(scanButton);
  await user.keyboard("{Enter}[Space]");
  expect(scanButton).toHaveFocus();
  expect(desktop.scanAudioPlugins).toHaveBeenCalledTimes(1);

  await act(async () => rescanned.resolve(inventory(tape, hall)));
  expect(rescan()).not.toHaveAttribute("aria-disabled");
  expect(rescan()).toBeEnabled();
  expect(catalogLabels()).toStrictEqual([choice(tape).text, choice(hall).text]);
  expect(options()).toStrictEqual([blank, choice(tape), choice(hall)]);
  expect(picker()).toHaveValue(tape.pluginId);
  expect(add()).toBeEnabled();
  await act(flushWrites);
  expect(desktop.getDiscoveredAudioPlugins).toHaveBeenCalledTimes(1);
  expect(desktop.updateAudioSource).not.toHaveBeenCalled();
});

it("shows empty and bounded states and recovers from a private scan error", async () => {
  const desktop = await desktopWith(primary);
  desktop.getDiscoveredAudioPlugins.mockResolvedValueOnce(unscanned);
  const rejected = deferred<AudioPluginCatalog>();
  desktop.scanAudioPlugins
    .mockReturnValueOnce(rejected.promise)
    .mockResolvedValueOnce(truncatedEmpty);
  await resetStudio(desktop.api);
  const user = userEvent.setup();
  const cold = render(<AudioMatrix />);
  await panel().findByText("プラグインはまだスキャンされていません", { exact: true });
  expectStatus("プラグインはまだスキャンされていません");
  disabled(picker());
  disabled(add());
  expect(desktop.scanAudioPlugins).not.toHaveBeenCalled();

  cold.unmount();
  desktop.getDiscoveredAudioPlugins.mockResolvedValueOnce(inventory(room, tape));
  const view = render(<AudioMatrix />);
  await panel().findByText("プラグインを 2 件検出", { exact: true });
  await user.click(disclosure());
  await user.selectOptions(picker(), room.pluginId);
  const privateError = "/home/profile-scan-sentinel/Plugins/Room EQ.vst3";
  await user.click(rescan());
  await act(async () => rejected.reject(privateError));
  expect(desktop.scanAudioPlugins).toHaveBeenCalledTimes(1);
  const alert = panel().getByRole("alert");
  expect(alert.textContent?.trim()).toBe(alertText);
  expect(view.container).not.toHaveTextContent("profile-scan-sentinel");
  expect(view.container).not.toHaveTextContent(privateError);
  expect(catalogLabels()).toStrictEqual([choice(room).text, choice(tape).text]);
  expect(picker()).toHaveValue(room.pluginId);
  expect(add()).toBeEnabled();
  expect(rescan()).toBeEnabled();
  expect(rescan()).not.toHaveAttribute("aria-disabled");

  await user.click(rescan());
  await waitFor(() => {
    expectStatus("プラグインが見つかりません");
    expect(panel().getByText(/スキャン上限に達しました/)).toBeVisible();
  });
  expect(desktop.scanAudioPlugins).toHaveBeenCalledTimes(2);
  expect(panel().queryByRole("alert")).not.toBeInTheDocument();
  expect(picker()).toHaveValue("");
  expect(options()).toStrictEqual([blank]);
  disabled(picker());
  disabled(add());
  await act(flushWrites);
  expect(desktop.updateAudioSource).not.toHaveBeenCalled();

  view.unmount();
  const fresh = await desktopWith(primary);
  fresh.getDiscoveredAudioPlugins.mockRejectedValueOnce(privateError);
  fresh.scanAudioPlugins.mockResolvedValueOnce(inventory(tape));
  await resetStudio(fresh.api);
  const freshView = render(<AudioMatrix />);
  expect((await panel().findByRole("alert")).textContent?.trim()).toBe(alertText);
  expect(freshView.container).not.toHaveTextContent("profile-scan-sentinel");
  expect(rescan()).toBeEnabled();
  await user.click(rescan());
  await panel().findByText("プラグインを 1 件検出", { exact: true });
  expect(panel().queryByRole("alert")).not.toBeInTheDocument();
  expect(options()).toStrictEqual([blank, choice(tape)]);
  expect(fresh.scanAudioPlugins).toHaveBeenCalledTimes(1);
  await act(flushWrites);
  expect(fresh.updateAudioSource).not.toHaveBeenCalled();
});

it("keeps catalog choices distinct and appends isolated plugin instances", async () => {
  const desktop = await desktopWith(primary, secondary);
  desktop.getDiscoveredAudioPlugins.mockResolvedValueOnce(inventory(room, otherRoom, tape));
  await resetStudio(desktop.api);
  const baseline = sourceState(primary.id);
  const otherSource = sourceState(secondary.id);
  const user = userEvent.setup();
  render(<AudioMatrix />);
  await panel().findByText("プラグインを 3 件検出", { exact: true });
  const choices = [choice(room, true), choice(otherRoom, true), choice(tape)];
  expect(picker()).toBeInstanceOf(HTMLSelectElement);
  expect(picker().multiple).toBe(false);
  for (const source of [primary, secondary]) {
    expect(options(source)).toStrictEqual([blank, ...choices]);
    expect(chain(source).getByText("チェーンは空です", { exact: true })).toBeVisible();
  }
  await user.click(disclosure());
  expect(catalogLabels()).toStrictEqual(choices.map(({ text }) => text));

  await user.selectOptions(picker(secondary), tape.pluginId);
  await user.selectOptions(picker(), otherRoom.pluginId);
  await tabTo(user, add());
  await user.keyboard("{Enter}");
  const first = sourceState(primary.id).plugin_chain![0]!;
  expectNewSlot(first, otherRoom);
  expect(picker()).toHaveValue("");
  expect(picker()).toHaveFocus();
  expect(picker(secondary)).toHaveValue(tape.pluginId);
  await expectSaved(desktop, { ...baseline, plugin_chain: [first] }, 1);
  expect(sourceState(secondary.id)).toStrictEqual(otherSource);

  await user.selectOptions(picker(), otherRoom.pluginId);
  await user.click(add());
  const second = sourceState(primary.id).plugin_chain![1]!;
  expectNewSlot(second, otherRoom);
  expect(second.id).not.toBe(first.id);
  expect(picker()).toHaveValue("");
  expect(picker(secondary)).toHaveValue(tape.pluginId);
  const primaryWithChain = { ...baseline, plugin_chain: [first, second] };
  await expectSaved(desktop, primaryWithChain, 2);
  expect(sourceState(secondary.id)).toStrictEqual(otherSource);

  await user.selectOptions(picker(), room.pluginId);
  await user.click(add(secondary));
  const third = sourceState(secondary.id).plugin_chain![0]!;
  expectNewSlot(third, tape);
  expect(picker(secondary)).toHaveValue("");
  expect(picker()).toHaveValue(room.pluginId);
  await expectSaved(desktop, { ...otherSource, plugin_chain: [third] }, 3);
  expect(sourceState(primary.id)).toStrictEqual(primaryWithChain);
  expect(desktop.updateAudioSource.mock.calls.map(([source]) => source.id))
    .toStrictEqual([primary.id, primary.id, secondary.id]);
  expectChainRows(primary, [first, second]);
  expectChainRows(secondary, [third]);
});

it("reorders toggles and removes slots with keyboard focus and sparse persistence", async () => {
  const first = slot("slot-tape", tape, { state_b64: "AQ==", bypass_on_error: false });
  const second = slot("slot-room", room);
  const desktop = await desktopWith({ ...primary, plugin_chain: [first, second] }, secondary);
  await resetStudio(desktop.api);
  const { plugin_chain: originalChain, ...baseline } = sourceState(primary.id);
  expect(originalChain).toStrictEqual([first, second]);
  const otherSource = sourceState(secondary.id);
  const user = userEvent.setup();
  render(<AudioMatrix />);
  await panel().findByText("プラグインが見つかりません", { exact: true });
  const title = heading();
  expect(title).toHaveAttribute("tabindex", "-1");
  expectChainRows(primary, [first, second]);
  disabled(chain().getByRole("button", { name: "Tape (1) を上へ移動" }));
  disabled(chain().getByRole("button", { name: "Room EQ (2) を下へ移動" }));

  const moveDown = chain().getByRole("button", { name: "Tape (1) を下へ移動" });
  expect(moveDown).toHaveAttribute("type", "button");
  await tabTo(user, moveDown);
  await user.keyboard("{Enter}");
  expectChainRows(primary, [second, first]);
  disabled(chain().getByRole("button", { name: "Room EQ (1) を上へ移動" }));
  disabled(chain().getByRole("button", { name: "Tape (2) を下へ移動" }));
  expect(chain().getByRole("button", { name: "Tape (2) を上へ移動" })).toHaveFocus();
  await expectSaved(desktop, { ...baseline, plugin_chain: [second, first] }, 1);

  const enabled = chain().getByRole("checkbox", { name: "Tape (2) を有効にする" });
  expect(enabled).toBeInstanceOf(HTMLInputElement);
  expect(enabled).toHaveAttribute("type", "checkbox");
  await tabTo(user, enabled);
  await user.keyboard("[Space]");
  expect(enabled).not.toBeChecked();
  expect(enabled).toHaveFocus();
  const disabledTape = { ...first, enabled: false };
  const populated = { ...baseline, plugin_chain: [second, disabledTape] };
  await expectSaved(desktop, populated, 2);
  const orderedJson = serializeProject(useStudio.getState().project);
  expect(JSON.parse(orderedJson).audio_sources.find((source: AudioSourceConfig) =>
    source.id === primary.id).plugin_chain).toStrictEqual(populated.plugin_chain);
  expect(parseProject(orderedJson).audio_sources.find((source) => source.id === primary.id))
    .toStrictEqual(populated);

  await tabTo(user, chain().getByRole("button", { name: "Room EQ (1) を削除" }));
  await user.keyboard("{Enter}");
  expectChainRows(primary, [disabledTape]);
  disabled(chain().getByRole("button", { name: "Tape (1) を上へ移動" }));
  disabled(chain().getByRole("button", { name: "Tape (1) を下へ移動" }));
  expect(chain().getByRole("button", { name: "Tape (1) を削除" })).toHaveFocus();
  await expectSaved(desktop, { ...baseline, plugin_chain: [disabledTape] }, 3);

  await user.keyboard("[Space]");
  expect(chain().queryByRole("listitem")).not.toBeInTheDocument();
  expect(chain().getByText("チェーンは空です", { exact: true })).toBeVisible();
  disabled(picker());
  expect(title).toHaveFocus();
  await expectSaved(desktop, baseline, 4);
  expect(desktop.updateAudioSource.mock.lastCall?.[0]).not.toHaveProperty("plugin_chain");
  const emptyJson = serializeProject(useStudio.getState().project);
  expect(JSON.parse(emptyJson).audio_sources.find((source: AudioSourceConfig) => source.id === primary.id))
    .not.toHaveProperty("plugin_chain");
  expect(parseProject(emptyJson).audio_sources.find((source) => source.id === primary.id))
    .not.toHaveProperty("plugin_chain");
  expect(sourceState(secondary.id)).toStrictEqual(otherSource);
  expect(desktop.updateAudioSource.mock.calls.every(([source]) => source.id === primary.id)).toBe(true);
});

it("stops_at_eight_slots_and_keeps_missing_entries_editable", async () => {
  const legacy = slot("legacy", room, { plugin_id: "legacy.vst2", name: "Legacy Reverb", format: "vst2" });
  const earlier = [
    legacy,
    ...Array.from({ length: 6 }, (_, index) => slot(`imported-${index}`, tape, { name: `Imported ${index}` })),
  ];
  const desktop = await desktopWith({ ...primary, plugin_chain: earlier });
  desktop.getDiscoveredAudioPlugins.mockResolvedValueOnce(inventory(room));
  desktop.scanAudioPlugins.mockResolvedValueOnce(inventory(hall));
  await resetStudio(desktop.api);
  const baseline = sourceState(primary.id);
  const user = userEvent.setup();
  render(<AudioMatrix />);
  await panel().findByText("プラグインを 1 件検出", { exact: true });
  expectChainRows(primary, earlier);

  await user.selectOptions(picker(), room.pluginId);
  await tabTo(user, add());
  await user.keyboard("{Enter}");
  const eighth = sourceState(primary.id).plugin_chain![7]!;
  expectNewSlot(eighth, room);
  const full = [...earlier, eighth];
  expectChainRows(primary, full);
  expect(chain().getByText("最大 8 件", { exact: true })).toBeVisible();
  disabled(picker());
  disabled(add());
  const title = heading();
  expect(title).toHaveAttribute("tabindex", "-1");
  expect(title).toHaveFocus();
  const fullSource = { ...baseline, plugin_chain: full };
  await expectSaved(desktop, fullSource, 1);

  await user.keyboard("{Enter}[Space]{Enter}");
  await user.click(picker());
  await user.click(add());
  await user.click(add());
  await expectSaved(desktop, fullSource, 1);
  expectChainRows(primary, full);

  await user.click(rescan());
  expect(desktop.scanAudioPlugins).toHaveBeenCalledTimes(1);
  expect(options()).toStrictEqual([blank, choice(hall)]);
  expectChainRows(primary, full);
  await expectSaved(desktop, fullSource, 1);
  const move = chain().getByRole("button", { name: "Legacy Reverb (1) を下へ移動" });
  await tabTo(user, move);
  await user.keyboard("{Enter}");
  const reordered = [full[1]!, legacy, ...full.slice(2)];
  expectChainRows(primary, reordered);
  expect(chain().getByRole("button", { name: "Legacy Reverb (2) を下へ移動" })).toHaveFocus();
  await expectSaved(desktop, { ...baseline, plugin_chain: reordered }, 2);
});

it("ignores_a_late_catalog_from_the_previous_studio_api", async () => {
  const a = await desktopWith(primary);
  const b = await desktopWith(primary);
  const past = deferred<AudioPluginCatalog>();
  const current = deferred<AudioPluginCatalog>();
  const afterUnmount = deferred<AudioPluginCatalog>();
  a.getDiscoveredAudioPlugins.mockReturnValueOnce(past.promise);
  b.getDiscoveredAudioPlugins.mockReturnValueOnce(current.promise);
  b.scanAudioPlugins.mockReturnValueOnce(afterUnmount.promise);
  await resetStudio(a.api);
  const user = userEvent.setup();
  const view = render(<AudioMatrix />);
  expectStatus("プラグイン一覧を読み込み中");
  expect(a.getDiscoveredAudioPlugins).toHaveBeenCalledTimes(1);

  await act(async () => { await resetStudio(b.api); });
  expect(b.getDiscoveredAudioPlugins).toHaveBeenCalledTimes(1);
  await act(async () => current.resolve(inventory(tape)));
  expectStatus("プラグインを 1 件検出");
  await user.click(disclosure());
  await user.selectOptions(picker(), tape.pluginId);

  await act(async () => past.resolve({ ...inventory(room, hall), truncated: true }));
  expectStatus("プラグインを 1 件検出");
  expect(panel().queryByText(/プラグインを 2 件検出/)).not.toBeInTheDocument();
  expect(panel().queryByText(/スキャン上限に達しました/)).not.toBeInTheDocument();
  expect(catalogLabels()).toStrictEqual([choice(tape).text]);
  expect(options()).toStrictEqual([blank, choice(tape)]);
  expect(picker()).toHaveValue(tape.pluginId);

  await user.click(rescan());
  expect(b.scanAudioPlugins).toHaveBeenCalledExactlyOnceWith();
  expect(a.scanAudioPlugins).not.toHaveBeenCalled();
  expectStatus("プラグインをスキャン中");
  view.unmount();
  await act(async () => afterUnmount.resolve(inventory(hall)));
  await act(flushWrites);
  expect(a.updateAudioSource).not.toHaveBeenCalled();
  expect(b.updateAudioSource).not.toHaveBeenCalled();
  expect(sourceState(primary.id).plugin_chain).toBeUndefined();
});
