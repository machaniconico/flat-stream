import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, it, vi } from "vitest";
import { SettingsModal } from "../components/SettingsModal";
import { createBrowserApi } from "../lib/browserEngine";
import { parseOutput } from "../lib/projectJson";
import type { OutputConfig } from "../lib/types";
import { resetStudio, useStudio } from "../store/studio";

const state = useStudio.getState;
const button = (name: string) => screen.getByRole("button", { name });
const stream = () => within(screen.getByRole("group", { name: "配信エンコード" }));
const record = () => within(screen.getByRole("group", { name: "録画エンコード" }));
type Scope = ReturnType<typeof within>;

const disclosure = "詳細画質・互換性設定";
const resolution = "出力解像度";
const separate = "録画エンコードを配信と分ける";
const profile = "H.264 プロファイル";
const bFrames = "最大 B フレーム数";
const multipass = "NVENC マルチパス";
const lookahead = "NVENC 先読み (フレーム)";
const spatial = "NVENC 空間 AQ";
const temporal = "NVENC 時間 AQ";
const color = "色メタデータ";
const nvencFields = [multipass, lookahead, spatial, temporal];
const qualityKeys = [
  "h264_profile", "b_frames", "nvenc_multipass", "nvenc_lookahead",
  "nvenc_spatial_aq", "nvenc_temporal_aq", "color_metadata", "output_width", "output_height",
] as const;

beforeEach(async () => {
  localStorage.clear();
  await resetStudio(createBrowserApi());
});

async function openOutput(user: ReturnType<typeof userEvent.setup>) {
  const onClose = vi.fn();
  const modal = render(<SettingsModal onClose={onClose} />);
  await user.click(button("出力"));
  return { ...modal, onClose };
}

function trigger(group: Scope) {
  return group.getByRole("button", { name: disclosure });
}

function controlledPanel(button: HTMLElement): HTMLElement {
  const id = button.getAttribute("aria-controls");
  expect(id).toBeTruthy();
  const panel = document.getElementById(id!);
  expect(panel).toBeVisible();
  expect(Array.from(document.querySelectorAll("[id]")).filter((node) => node.id === id)).toHaveLength(1);
  return panel!;
}

function assertCollapsed(group: Scope) {
  const toggle = trigger(group);
  expect(toggle).toHaveAttribute("aria-expanded", "false");
  const id = toggle.getAttribute("aria-controls");
  expect(id).toBeTruthy();
  const panel = document.getElementById(id!);
  if (panel) {
    expect(panel).not.toBeVisible();
    expect(within(panel).queryAllByRole("combobox")).toHaveLength(0);
    expect(within(panel).queryAllByRole("checkbox")).toHaveLength(0);
    expect(panel.contains(document.activeElement)).toBe(false);
  }
  return panel;
}

function assertFieldsAndDescriptions(group: Scope, panel: HTMLElement) {
  const fields = [group.getByLabelText(resolution)];
  for (const label of [profile, bFrames, ...nvencFields, color]) {
    const field = within(panel).getByLabelText(label);
    expect(field).toBeVisible();
    fields.push(field);
  }
  for (const field of fields) {
    expect(field.id).toBeTruthy();
    expect(Array.from(document.querySelectorAll("[id]")).filter((node) => node.id === field.id)).toHaveLength(1);
    for (const id of (field.getAttribute("aria-describedby") ?? "").split(/\s+/).filter(Boolean)) {
      const matches = Array.from(document.querySelectorAll("[id]")).filter((node) => node.id === id);
      expect(matches, `help ID ${id}`).toHaveLength(1);
      expect(matches[0]).toBeVisible();
    }
  }
}

function assertHidden(group: Scope, labels: string[]) {
  for (const label of labels) {
    const field = group.queryByLabelText(label);
    if (field) expect(field).not.toBeVisible();
  }
}

function qualityPayload(config: object) {
  return Object.fromEntries(qualityKeys
    .filter((key) => Object.prototype.hasOwnProperty.call(config, key))
    .map((key) => [key, (config as Record<string, unknown>)[key]]));
}

it("opens scoped quality controls by keyboard and applies codec encoder and preset gates", async () => {
  const user = userEvent.setup();
  const { api, project } = state();
  await api.updateOutputConfig({ ...project.output, encoder: "auto", video_codec: "h264", encoder_preset: "veryfast" });
  await resetStudio(api);
  const capabilities = await api.getSystemCapabilities();
  useStudio.setState({
    capabilities: {
      ...capabilities,
      availableEncoders: ["x264", "nvenc", "amf", "qsv", "vaapi", "video_toolbox"],
      encodersByCodec: {
        ...capabilities.encodersByCodec,
        h264: ["x264", "nvenc", "amf", "qsv", "vaapi", "video_toolbox"],
        av1: ["x264", "nvenc", "amf", "qsv", "vaapi"],
      },
    },
  });

  await openOutput(user);
  const streamButton = trigger(stream());
  const recordButton = trigger(record());
  const collapsedStream = assertCollapsed(stream());
  assertCollapsed(record());
  expect(streamButton).toHaveAttribute("type", "button");
  expect(recordButton).toHaveAttribute("type", "button");
  expect(streamButton.getAttribute("aria-controls")).not.toBe(recordButton.getAttribute("aria-controls"));
  streamButton.focus();
  await user.tab();
  expect(collapsedStream?.contains(document.activeElement) ?? false).toBe(false);

  streamButton.focus();
  await user.keyboard("{Enter}");
  expect(streamButton).toHaveAttribute("aria-expanded", "true");
  expect(streamButton).toHaveFocus();
  const streamPanel = controlledPanel(streamButton);
  assertCollapsed(record());

  await user.click(record().getByRole("checkbox", { name: separate }));
  trigger(record()).focus();
  await user.keyboard(" ");
  expect(trigger(record())).toHaveAttribute("aria-expanded", "true");
  expect(trigger(record())).toHaveFocus();
  const recordPanel = controlledPanel(trigger(record()));
  expect(streamButton).toHaveAttribute("aria-expanded", "true");
  expect(streamPanel.id).not.toBe(recordPanel.id);
  assertFieldsAndDescriptions(stream(), streamPanel);
  assertFieldsAndDescriptions(record(), recordPanel);

  const count = () => stream().getByLabelText(bFrames);
  const profileField = () => stream().getByLabelText(profile);
  const preset = () => stream().getByLabelText("エンコーダープリセット");
  const codec = () => stream().getByLabelText("映像コーデック");
  const encoder = () => stream().getByLabelText("映像エンコーダー");
  const mode = () => stream().getByLabelText("レート制御");
  await user.selectOptions(count(), "2");
  await user.selectOptions(profileField(), "baseline");
  expect(count()).toBeDisabled();
  expect(count()).toHaveValue("0");
  expect(count()).toHaveAccessibleDescription();
  await user.selectOptions(profileField(), "high");
  expect(count()).toBeEnabled();
  expect(count()).toHaveValue("2");

  for (const latency of ["realtime_ultra", "low_latency"]) {
    await user.selectOptions(preset(), latency);
    expect(count()).toBeDisabled();
    expect(count()).toHaveValue("0");
    expect(count()).toHaveAccessibleDescription();
    await user.selectOptions(preset(), "veryfast");
    expect(count()).toBeEnabled();
    expect(count()).toHaveValue("2");
  }

  await user.selectOptions(codec(), "vp9");
  assertHidden(stream(), [profile, bFrames, ...nvencFields]);
  expect(record().getByLabelText(profile)).toBeVisible();
  await user.selectOptions(codec(), "av1");
  await user.selectOptions(encoder(), "auto");
  assertHidden(stream(), [profile]);
  expect(count()).toHaveAccessibleDescription(/ハードウェア|対応.*エンコーダー/);
  for (const label of nvencFields) {
    expect(stream().getByLabelText(label))
      .toHaveAccessibleDescription(/自動選択で NVENC が使われる場合に適用されます。/);
  }
  await user.selectOptions(encoder(), "x264");
  assertHidden(stream(), [bFrames, ...nvencFields]);
  await user.selectOptions(encoder(), "nvenc");
  await user.selectOptions(stream().getByLabelText(multipass), "fullres");
  await user.click(stream().getByLabelText(spatial));
  await user.click(stream().getByLabelText(temporal));
  await user.selectOptions(mode(), "cqp");
  for (const label of nvencFields) {
    expect(stream().getByLabelText(label)).toBeDisabled();
    expect(stream().getByLabelText(label)).toHaveAccessibleDescription();
  }
  await user.selectOptions(mode(), "vbr");
  for (const latency of ["realtime_ultra", "low_latency"]) {
    await user.selectOptions(preset(), latency);
    for (const label of [multipass, lookahead, temporal]) {
      expect(stream().getByLabelText(label)).toBeDisabled();
      expect(stream().getByLabelText(label)).toHaveAccessibleDescription();
    }
    expect(stream().getByLabelText(spatial)).toBeEnabled();
  }
  await user.selectOptions(preset(), "veryfast");
  for (const label of nvencFields) expect(stream().getByLabelText(label)).toBeEnabled();
  expect(stream().getByLabelText(multipass)).toHaveValue("fullres");
  expect(stream().getByLabelText(spatial)).toBeChecked();
  expect(stream().getByLabelText(temporal)).toBeChecked();

  trigger(record()).focus();
  await user.keyboard(" ");
  expect(trigger(record())).toHaveFocus();
  const collapsedRecord = assertCollapsed(record());
  await user.tab();
  expect(collapsedRecord?.contains(document.activeElement) ?? false).toBe(false);
  expect(trigger(stream())).toHaveAttribute("aria-expanded", "true");

  await state().toggleRecording();
  try {
    expect(stream().getByLabelText(resolution)).toBeDisabled();
    expect(stream().getByLabelText(multipass)).toBeDisabled();
    expect(record().getByLabelText(resolution)).toBeDisabled();
    expect(record().getByRole("checkbox", { name: separate })).toBeDisabled();
    expect(button("設定を保存")).toBeDisabled();
  } finally {
    await state().toggleRecording();
  }
}, 15000);

function fixedOption(group: Scope, width: number, height: number): HTMLOptionElement {
  return group.getByRole("option", { name: new RegExp(`${width}\\s*[×x]\\s*${height}`) }) as HTMLOptionElement;
}

it("saves independent rescale settings and restores recording inheritance without resizing the canvas", async () => {
  const user = userEvent.setup();
  const { api, project } = state();
  const dual = {
    ...project.dual_canvas,
    landscape: { width: 3840, height: 2160, fps: 50, enabled: true },
    portrait: { width: 2160, height: 3840, fps: 25, enabled: true },
  };
  await api.updateDualCanvas(dual);
  await api.updateOutputConfig({
    ...project.output, width: 3840, height: 2160, fps: 60, encoder: "auto", video_codec: "h264",
  });
  await resetStudio(api);
  const initial = state().project;
  const update = vi.spyOn(api, "updateOutputConfig");
  const updateDual = vi.spyOn(api, "updateDualCanvas");
  const assertSource = (output: OutputConfig) => {
    expect(output).toMatchObject({ width: 3840, height: 2160, fps: 60 });
    expect(state().project.dual_canvas).toStrictEqual(dual);
    expect(state().project.canvas_width).toBe(initial.canvas_width);
    expect(state().project.canvas_height).toBe(initial.canvas_height);
    expect(updateDual).not.toHaveBeenCalled();
  };

  try {
    const first = await openOutput(user);
    const streamSize = stream().getByLabelText(resolution);
    const recordingSize = record().getByLabelText(resolution);
    expect(recordingSize).toBeDisabled();
    expect(recordingSize).toHaveAccessibleDescription();
    await user.selectOptions(streamSize, fixedOption(stream(), 1920, 1080));
    expect(fixedOption(record(), 1920, 1080).selected).toBe(true);
    await user.click(record().getByRole("checkbox", { name: separate }));
    expect(record().getByLabelText(resolution)).toBeEnabled();
    expect(fixedOption(record(), 1920, 1080).selected).toBe(true);
    await user.selectOptions(record().getByLabelText(resolution), fixedOption(record(), 2560, 1440));
    await user.click(trigger(record()));
    await user.selectOptions(record().getByLabelText(color), record().getByRole("option", { name: "BT.709（リミテッド）" }));
    await user.click(button("設定を保存"));
    await waitFor(() => expect(first.onClose).toHaveBeenCalledOnce());
    expect(update).toHaveBeenCalledOnce();
    const payload = update.mock.calls[0]![0];
    assertSource(payload);
    expect(qualityPayload(payload)).toStrictEqual({ output_width: 1920, output_height: 1080 });
    expect(qualityPayload(payload.recording_encoder!))
      .toStrictEqual({ output_width: 2560, output_height: 1440, color_metadata: "bt709" });
    expect((await api.getProject()).output).toStrictEqual(parseOutput({ ...payload }));
    first.unmount();

    const second = await openOutput(user);
    assertCollapsed(stream());
    assertCollapsed(record());
    expect(fixedOption(stream(), 1920, 1080).selected).toBe(true);
    expect(fixedOption(record(), 2560, 1440).selected).toBe(true);
    const toggle = record().getByRole("checkbox", { name: separate });
    expect(toggle).toBeChecked();
    await user.click(trigger(record()));
    expect(record().getByLabelText(color)).toHaveValue("bt709");
    await user.click(toggle);
    expect(record().getByLabelText(resolution)).toBeDisabled();
    expect(fixedOption(record(), 1920, 1080).selected).toBe(true);
    const inheritedColor = record().getByLabelText(color) as HTMLSelectElement;
    expect(inheritedColor).toBeDisabled();
    expect(inheritedColor.selectedOptions[0]).toHaveTextContent("自動");
    await user.click(button("設定を保存"));
    await waitFor(() => expect(second.onClose).toHaveBeenCalledOnce());
    expect(update).toHaveBeenCalledTimes(2);
    const inherited = update.mock.calls[1]![0];
    assertSource(inherited);
    expect(qualityPayload(inherited)).toStrictEqual({ output_width: 1920, output_height: 1080 });
    expect(inherited).not.toHaveProperty("recording_encoder");
    expect((await api.getProject()).output).not.toHaveProperty("recording_encoder");
    second.unmount();

    await api.importProjectJson(JSON.stringify({
      ...(await api.getProject()),
      output: { ...inherited, output_width: 3840, output_height: 2160,
        recording_encoder: { output_width: 1234, output_height: 778 } },
    }));
    await resetStudio(api);
    const imported = await openOutput(user);
    expect(fixedOption(stream(), 3840, 2160).selected).toBe(true);
    expect(fixedOption(record(), 1234, 778).selected).toBe(true);
    await user.click(button("設定を保存"));
    await waitFor(() => expect(imported.onClose).toHaveBeenCalledOnce());
    expect(update).toHaveBeenCalledTimes(3);
    const custom = update.mock.calls[2]![0];
    assertSource(custom);
    expect(qualityPayload(custom)).toStrictEqual({ output_width: 3840, output_height: 2160 });
    expect(qualityPayload(custom.recording_encoder!)).toStrictEqual({ output_width: 1234, output_height: 778 });
  } finally {
    update.mockRestore();
    updateDual.mockRestore();
  }
}, 15000);
