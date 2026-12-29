import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { act, fireEvent, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import App from "../App";
import { AudioMatrix } from "../components/AudioMatrix";
import { createBrowserApi } from "../lib/browserEngine";
import { defaultAudioSource, emptyProject, presetProject } from "../lib/presets";
import { parseProject, serializeProject } from "../lib/projectJson";
import type { AudioSourceConfig, PresetKind, Project } from "../lib/types";
import { flushWrites, resetStudio, useStudio } from "../store/studio";

const correctionKeys = ["sync_offset_ms", "eq_low_db", "eq_mid_db", "eq_high_db"] as const;
const presets = [
  { name: "フラット", patch: { eq_low_db: 0, eq_mid_db: 0, eq_high_db: 0 } },
  { name: "声くっきり", patch: { eq_low_db: -2, eq_mid_db: 3, eq_high_db: 2 } },
  { name: "ラジオ風", patch: { eq_low_db: 4, eq_mid_db: -1, eq_high_db: 1 } },
  { name: "低音カット", patch: { eq_low_db: -6, eq_mid_db: 1, eq_high_db: 1 } },
] as const;
const mic = defaultAudioSource({
  id: "theme3-mic",
  name: "Theme 3 Primary Microphone with a long display name",
});
const second = defaultAudioSource({ id: "theme3-second", name: "Theme 3 Secondary Microphone" });
const originalPatchAudio = useStudio.getState().patchAudio;

beforeEach(() => localStorage.clear());
afterEach(() => useStudio.setState({ patchAudio: originalPatchAudio }));

function assertSparse(source: unknown) {
  for (const key of correctionKeys) expect(source).not.toHaveProperty(key);
}

function expectFixtureParity(actual: unknown, expected: unknown, path: string) {
  if (typeof expected === "number") {
    expect(actual, path).toBeCloseTo(expected, 2);
  } else if (expected !== null && typeof expected === "object") {
    expect(actual, path).not.toBeNull();
    expect(typeof actual, path).toBe("object");
    expect(Object.keys(actual as object).sort(), path).toEqual(Object.keys(expected).sort());
    for (const [key, value] of Object.entries(expected)) {
      expectFixtureParity((actual as Record<string, unknown>)[key], value, `${path}.${key}`);
    }
  } else {
    expect(actual, path).toEqual(expected);
  }
}

async function studioWithSources(...audio_sources: AudioSourceConfig[]) {
  const api = createBrowserApi();
  await api.importProjectJson(JSON.stringify({ ...emptyProject("Audio Theme 3"), audio_sources }));
  await resetStudio(api);
  return api;
}

const sourceState = (id: string) => useStudio.getState().project.audio_sources.find((source) => source.id === id)!;
const matrixChannel = (name: string) => within(screen.getByRole("listitem", { name }));
const presetGroup = (channel: ReturnType<typeof within>) => channel.getByRole("group", { name: "EQ プリセット" });
const delayField = (channel: ReturnType<typeof within>) => channel.getByLabelText("同期オフセット (ms)");

function observePatches() {
  const patchAudio = vi.fn(originalPatchAudio);
  useStudio.setState({ patchAudio });
  return patchAudio;
}

function expectPressed(group: HTMLElement, pressed?: string) {
  for (const preset of presets) {
    expect(within(group).getByRole("button", { name: preset.name }))
      .toHaveAttribute("aria-pressed", String(preset.name === pressed));
  }
}

function expectPresetWrapping(group: HTMLElement) {
  const classes = group.classList;
  const grid = classes.contains("grid") && classes.contains("grid-cols-2");
  const flex = classes.contains("flex") && classes.contains("flex-wrap");
  expect(grid || flex).toBe(true);
  expect(group).toHaveClass("gap-1");
}

async function tabTo(user: ReturnType<typeof userEvent.setup>, field: HTMLElement) {
  for (let count = 0; count < 50 && document.activeElement !== field; count++) await user.tab();
  expect(field).toHaveFocus();
  expect(field.matches(":focus-visible")).toBe(true);
}

it("parses_legacy_negative_and_u32_sync_offsets_and_omits_explicit_zeros_on_serialize", () => {
  const projectWithOffset = (value: unknown) => JSON.stringify({
    ...emptyProject(),
    audio_sources: [{ ...mic, sync_offset_ms: value }],
  });

  for (const value of [-2147483648, -500, -1, 0]) {
    const parsed = parseProject(projectWithOffset(value));
    expect(parsed.audio_sources[0], String(value)).not.toHaveProperty("sync_offset_ms");
    assertSparse(JSON.parse(serializeProject(parsed)).audio_sources[0]);
  }
  for (const value of [1, 2000, 2001, 4294967295]) {
    const parsed = parseProject(projectWithOffset(value));
    const expected = Math.min(2000, value);
    expect(parsed.audio_sources[0], String(value)).toHaveProperty("sync_offset_ms", expected);
    expect(JSON.parse(serializeProject(parsed)).audio_sources[0]).toHaveProperty("sync_offset_ms", expected);
  }
  for (const invalid of ["100", 1.5, -2147483649, 4294967296, false, true, null]) {
    expect(() => parseProject(projectWithOffset(invalid)), JSON.stringify(invalid))
      .toThrow(/sync_offset_ms/);
  }

  const zeroed: AudioSourceConfig = {
    ...mic, sync_offset_ms: 0, eq_low_db: 0, eq_mid_db: -0, eq_high_db: 0,
  };
  const negativeZeros: AudioSourceConfig = {
    ...second, sync_offset_ms: -0, eq_low_db: -0, eq_mid_db: 0, eq_high_db: -0,
  };
  const input: Project = { ...emptyProject(), audio_sources: [zeroed, negativeZeros] };
  const originalSources = input.audio_sources;
  const snapshot = structuredClone(input);
  Object.freeze(zeroed);
  Object.freeze(negativeZeros);
  Object.freeze(originalSources);
  Object.freeze(input);
  const saved = JSON.parse(serializeProject(input));
  for (const source of saved.audio_sources) assertSparse(source);
  const neutral = JSON.parse(serializeProject({ ...snapshot, audio_sources: [mic, second] }));
  expect(saved.audio_sources).toEqual(neutral.audio_sources);
  expect(input).toStrictEqual(snapshot);
  expect(input.audio_sources).toBe(originalSources);
  expect(input.audio_sources[0]).toBe(zeroed);
  expect(input.audio_sources[1]).toBe(negativeZeros);

  const rawFixture = readFileSync(`${process.cwd()}/src/test/fixtures/rust-core.json`);
  expect(createHash("sha256").update(rawFixture).digest("hex"))
    .toBe("67d323ecdfc581dded765cf729b3c9df0f3aeb2bab44e66502b2f0bcdb58468c");
  const fixture = JSON.parse(rawFixture.toString("utf8")) as { presets: Record<PresetKind, Project> };
  for (const kind of Object.keys(fixture.presets) as PresetKind[]) {
    const expected = fixture.presets[kind];
    for (const project of [presetProject(kind), parseProject(JSON.stringify(expected))]) {
      const roundTrip = JSON.parse(serializeProject(project));
      expectFixtureParity(roundTrip, expected, kind);
      for (const source of roundTrip.audio_sources) assertSparse(source);
    }
  }
});

it("applies_four_japanese_eq_presets_in_single_patch_derives_custom_and_clears_only_eq_on_flat", async () => {
  const almostRadio = { ...second, eq_low_db: 4.00005, eq_mid_db: -1, eq_high_db: 1 };
  const api = await studioWithSources({ ...mic, sync_offset_ms: 120, balance: 0.4 }, almostRadio);
  const patchAudio = observePatches();
  const updateAudioSource = vi.spyOn(api, "updateAudioSource");
  const user = userEvent.setup();
  render(<AudioMatrix />);

  const primary = matrixChannel(mic.name);
  const secondary = matrixChannel(second.name);
  for (const channel of [primary, secondary]) {
    await user.click(channel.getByRole("button", { name: /詳細 DSP \/ 同期/ }));
  }

  const primaryGroup = presetGroup(primary);
  const secondaryGroup = presetGroup(secondary);
  expectPresetWrapping(primaryGroup);
  expect(within(primaryGroup).getAllByRole("button").map((button) => button.textContent?.trim()))
    .toEqual(presets.map(({ name }) => name));
  expect(primary.queryByRole("button", { name: "EQ をリセット" })).not.toBeInTheDocument();
  expectPressed(primaryGroup, "フラット");
  expectPressed(secondaryGroup, "ラジオ風");
  expect(primary.queryByText("カスタム", { exact: true })).not.toBeInTheDocument();
  expect(secondary.queryByText("カスタム", { exact: true })).not.toBeInTheDocument();

  for (const name of ["Low 120 Hz", "Mid 1 kHz", "High 8 kHz"]) {
    const slider = primary.getByRole("slider", { name });
    expect(slider).toHaveAttribute("min", "-12");
    expect(slider).toHaveAttribute("max", "12");
    expect(slider).toHaveAttribute("step", "0.5");
    expect(slider).toHaveAttribute("aria-valuetext", "0.0 dB");
  }

  const clickPreset = async ({ name, patch }: (typeof presets)[number]) => {
    patchAudio.mockClear();
    updateAudioSource.mockClear();
    const button = within(primaryGroup).getByRole("button", { name });
    expect(button).toHaveAttribute("type", "button");
    await user.click(button);
    await act(flushWrites);
    expect(patchAudio).toHaveBeenCalledExactlyOnceWith(mic.id, patch);
    expect(updateAudioSource).toHaveBeenCalledExactlyOnceWith(sourceState(mic.id));
    const saved = (await api.getAudioState()).find((source) => source.id === mic.id)!;
    expect(correctionKeys.slice(1).map((key) => saved[key] ?? 0)).toEqual(Object.values(patch));
    expect(saved).toMatchObject({ sync_offset_ms: 120, balance: 0.4 });
    expectPressed(primaryGroup, name);
    expect(primary.queryByText("カスタム", { exact: true })).not.toBeInTheDocument();
    expectPressed(secondaryGroup, "ラジオ風");
    expect(sourceState(second.id)).toEqual(almostRadio);
  };

  for (const preset of presets.slice(1)) await clickPreset(preset);

  fireEvent.change(primary.getByRole("slider", { name: "High 8 kHz" }), { target: { value: "0.5" } });
  await act(flushWrites);
  expect(sourceState(mic.id).eq_high_db).toBe(0.5);
  expectPressed(primaryGroup);
  const custom = primary.getByText("カスタム", { exact: true });
  expect(custom).toBeVisible();
  expect(custom).toHaveClass("text-[11px]", "text-muted");
  expect(secondary.queryByText("カスタム", { exact: true })).not.toBeInTheDocument();

  await clickPreset(presets[0]);
  for (const key of correctionKeys.slice(1)) expect(sourceState(mic.id)).not.toHaveProperty(key);
});

it("enforces_delay_0_to_2000_integer_bounds_and_keyboard_accessibility_in_matrix", async () => {
  await studioWithSources({ ...mic, sync_offset_ms: 40 });
  const patchAudio = observePatches();
  const user = userEvent.setup();
  render(<AudioMatrix />);

  const channel = matrixChannel(mic.name);
  const disclosure = channel.getByRole("button", { name: /詳細 DSP \/ 同期/ });
  await tabTo(user, disclosure);
  await user.keyboard("{Enter}");
  const offset = delayField(channel);
  expect(offset).toHaveAttribute("inputmode", "numeric");
  expect(offset).toHaveAttribute("aria-valuetext", "40 ms");
  await tabTo(user, offset);

  const draft = async (text: string, key = "{Enter}") => {
    await user.clear(offset);
    await user.keyboard(text);
    await user.keyboard(key);
  };

  await draft("-54");
  expect(patchAudio).toHaveBeenLastCalledWith(mic.id, { sync_offset_ms: 0 });
  expect(offset).toHaveValue("0");
  expect(offset).toHaveAttribute("aria-valuetext", "0 ms");
  await draft("2001");
  expect(patchAudio).toHaveBeenLastCalledWith(mic.id, { sync_offset_ms: 2000 });
  expect(offset).toHaveValue("2000");
  expect(offset).toHaveAttribute("aria-valuetext", "2000 ms");
  await draft("125");
  expect(patchAudio).toHaveBeenLastCalledWith(mic.id, { sync_offset_ms: 125 });

  patchAudio.mockClear();
  await draft("1.5");
  expect(offset).toHaveValue("125");
  await draft("600", "{Escape}");
  expect(offset).toHaveValue("125");
  expect(patchAudio).not.toHaveBeenCalled();
  expect(offset).toHaveFocus();

  const group = presetGroup(channel);
  const voice = within(group).getByRole("button", { name: "声くっきり" });
  const radio = within(group).getByRole("button", { name: "ラジオ風" });
  await tabTo(user, voice);
  await user.keyboard("{Enter}");
  expectPressed(group, "声くっきり");
  await user.tab();
  expect(radio).toHaveFocus();
  expect(radio.matches(":focus-visible")).toBe(true);
  await user.keyboard(" ");
  expectPressed(group, "ラジオ風");
  expect(channel.getByRole("slider", { name: "Mid 1 kHz" })).toHaveAttribute("aria-valuetext", "-1.0 dB");
  await act(flushWrites);

  // Exercise the disclosure's legacy warning branch even if persisted values are already clamped.
  act(() => {
    const project = useStudio.getState().project;
    useStudio.setState({ project: { ...project, audio_sources: [{ ...sourceState(mic.id), sync_offset_ms: -1 }] } });
  });
  expect(channel.queryByText(/負の値は保存されますが、音声を早めることはできません/)).not.toBeInTheDocument();
});

it("updates_compact_audiodock_status_badge_and_prevents_narrow_panel_horizontal_overflow", async () => {
  await studioWithSources(mic, second);
  const user = userEvent.setup();
  render(<App />);
  const dock = screen.getByRole("region", { name: "音声ミキサー" });
  expect(dock).toHaveClass("min-[1280px]:w-[320px]", "min-w-0");
  await user.click(within(dock).getByRole("button", { name: "詳細" }));
  const panel = screen.getByRole("tabpanel", { name: "音声" });
  const channel = matrixChannel(mic.name);
  await user.click(channel.getByRole("button", { name: /詳細 DSP \/ 同期/ }));

  function expectBadge(text?: string) {
    for (const source of [mic, second]) {
      const title = within(dock).getByTitle(source.name);
      expect(title).toHaveTextContent(source.name);
      expect(title).toHaveClass("min-w-0", "truncate");
      const badge = within(dock).queryByTestId(`dock-dsp-badge-${source.id}`);
      if (source.id === mic.id && text) {
        expect(badge, `DSP badge for ${source.name}: ${text}`).toBeInTheDocument();
        expect(badge).toBeVisible();
        expect(badge?.textContent?.trim()).toBe(text);
        expect(badge).toHaveAttribute("aria-label", `${source.name} の補正: ${text}`);
        expect(badge).toHaveClass("border", "border-line", "bg-raised", "text-muted", "num", "text-[10px]", "flex-none");
        expect(badge?.parentElement).toBe(title.parentElement);
      } else {
        expect(badge).not.toBeInTheDocument();
      }
    }
  }

  const editDelay = async (ms: string) => {
    const field = delayField(channel);
    await user.clear(field);
    await user.type(field, ms);
    await user.keyboard("{Enter}");
  };
  expectBadge();
  await editDelay("120");
  expectBadge("120 ms");
  await editDelay("0");
  await user.click(within(presetGroup(channel)).getByRole("button", { name: "声くっきり" }));
  expectBadge("EQ");
  await editDelay("120");
  expectBadge("120 ms · EQ");

  // Under jsdom, the wrapping and shrinkability classes are the layout contract.
  const group = presetGroup(channel);
  expect(panel).toContainElement(group);
  expectPresetWrapping(group);
  if (dock.clientWidth > 0) {
    dock.style.width = "320px";
    for (const width of [280, 320]) {
      panel.style.width = `${width}px`;
      for (const element of [dock, panel, group]) {
        expect(element.scrollWidth).toBeLessThanOrEqual(element.clientWidth);
      }
    }
  }
  await editDelay("0");
  await user.click(within(group).getByRole("button", { name: "フラット" }));
  expectBadge();
  await act(flushWrites);
});
