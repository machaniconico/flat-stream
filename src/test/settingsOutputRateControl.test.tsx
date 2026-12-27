import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, it, vi } from "vitest";
import { SettingsModal } from "../components/SettingsModal";
import { createBrowserApi } from "../lib/browserEngine";
import { codecError } from "../lib/codecs";
import { serializeProject } from "../lib/projectJson";
import type { OutputConfig } from "../lib/types";
import { resetStudio, useStudio } from "../store/studio";

const state = useStudio.getState;
const button = (name: string) => screen.getByRole("button", { name });
const streaming = () => within(screen.getByRole("group", { name: "配信エンコード" }));
const recording = () => within(screen.getByRole("group", { name: "録画エンコード" }));
const save = () => button("設定を保存");

const video = "映像コーデック";
const audio = "音声コーデック";
const encoder = "映像エンコーダー";
const preset = "エンコーダープリセット";
const mode = "レート制御";
const target = "映像ビットレート (kbps)";
const peak = "最大ビットレート (kbps)";
const buffer = "VBV バッファー (kbit)";
const quality = "品質 (CRF / QP)";
const audioRate = "音声ビットレート (kbps)";
const keyframes = "キーフレーム間隔 (秒)";
const toggleLabel = "録画エンコードを配信と分ける";

beforeEach(async () => {
  localStorage.clear();
  await resetStudio(createBrowserApi());
});

async function renderOutput(user: ReturnType<typeof userEvent.setup>) {
  const onClose = vi.fn();
  const view = render(<SettingsModal onClose={onClose} />);
  await user.click(button("出力"));
  return { ...view, onClose };
}

async function setOutput(patch: Partial<OutputConfig>) {
  const { api, project } = state();
  await api.updateOutputConfig({ ...project.output, ...patch });
  await resetStudio(api);
}

async function setNumber(
  user: ReturnType<typeof userEvent.setup>,
  field: HTMLElement,
  value: string,
) {
  await user.clear(field);
  if (value) await user.type(field, value);
  await user.tab();
}

function expectHidden(group: ReturnType<typeof within>, label: string) {
  const field = group.queryByLabelText(label);
  if (field) expect(field).not.toBeVisible();
}

function descriptions(field: Element) {
  const ids = (field.getAttribute("aria-describedby") ?? "").split(/\s+/).filter(Boolean);
  return ids.map((id) => {
    const matches = Array.from(document.querySelectorAll("[id]")).filter((node) => node.id === id);
    expect(matches, `description ID ${id}`).toHaveLength(1);
    return matches[0]!;
  });
}

function expectValidDescriptions() {
  for (const name of ["配信エンコード", "録画エンコード"]) {
    const group = screen.getByRole("group", { name });
    for (const field of [group, ...group.querySelectorAll("[aria-describedby]")]) {
      descriptions(field);
    }
  }
}

function serializedOutput() {
  return (JSON.parse(serializeProject(state().project)) as { output: Record<string, unknown> }).output;
}

it("shows only the rate fields for the selected mode and preserves explicit values", async () => {
  const user = userEvent.setup();
  const modal = await renderOutput(user);
  const stream = streaming();
  const selector = stream.getByRole("combobox", { name: mode });
  expect(selector).toHaveValue("cbr");
  const assertAlwaysVisible = () => {
    for (const label of [video, audio, encoder, preset, audioRate, keyframes]) {
      expect(stream.getByLabelText(label)).toBeVisible();
    }
  };
  const assertMode = (visible: string[], hidden: string[]) => {
    for (const label of visible) expect(stream.getByLabelText(label)).toBeVisible();
    for (const label of hidden) expectHidden(stream, label);
    assertAlwaysVisible();
    expectValidDescriptions();
  };
  assertMode([target, buffer], [peak, quality]);

  await setNumber(user, stream.getByLabelText(target), "6001");
  await user.selectOptions(selector, "vbr");
  expect(selector).toHaveFocus();
  assertMode([target, peak, buffer], [quality]);
  expect(stream.getByLabelText(peak)).toHaveAttribute("placeholder", "自動 (9002)");
  expect(stream.getByLabelText(buffer)).toHaveAttribute("placeholder", "自動 (18004)");
  expect(stream.getByLabelText(peak)).toHaveAccessibleDescription();
  expect(stream.getByLabelText(buffer)).toHaveAccessibleDescription();
  await setNumber(user, stream.getByLabelText(peak), "8300");
  await setNumber(user, stream.getByLabelText(buffer), "7300");

  await user.selectOptions(selector, "cqp");
  expect(selector).toHaveFocus();
  assertMode([quality], [target, peak, buffer]);
  expect(stream.getByLabelText(quality)).toHaveAttribute("placeholder", "自動 (23)");
  await setNumber(user, stream.getByLabelText(quality), "0");
  await user.click(button("映像"));
  await user.click(button("出力"));
  expect((streaming().getByLabelText(quality) as HTMLInputElement).value).toBe("0");

  const vbr = streaming().getByRole("combobox", { name: mode });
  await user.selectOptions(vbr, "vbr");
  expect(vbr).toHaveFocus();
  expect((streaming().getByLabelText(peak) as HTMLInputElement).value).toBe("8300");
  expect((streaming().getByLabelText(buffer) as HTMLInputElement).value).toBe("7300");
  await setNumber(user, streaming().getByLabelText(peak), "");
  expect(streaming().getByLabelText(peak)).toHaveAttribute("placeholder", "自動 (9002)");
  await user.click(save());
  await waitFor(() => expect(modal.onClose).toHaveBeenCalledOnce());
  expect(serializedOutput()).toMatchObject({
    rate_control: "vbr", video_bitrate_kbps: 6001, bufsize_kbps: 7300, crf_or_qp: 0,
  });
  expect(serializedOutput()).not.toHaveProperty("max_bitrate_kbps");
  modal.unmount();

  await setOutput({ rate_control: "cbr", encoder: "x264", video_codec: "av1" });
  const capabilities = await state().api.getSystemCapabilities();
  useStudio.setState({
    capabilities: {
      ...capabilities,
      availableEncoders: ["x264", "video_toolbox"],
      encodersByCodec: { ...capabilities.encodersByCodec, av1: ["x264"], h264: ["x264", "video_toolbox"] },
    },
  });
  const svt = await renderOutput(user);
  const updates = vi.spyOn(state().api, "updateOutputConfig");
  const svtTarget = streaming().getByLabelText(target);
  await setNumber(user, svtTarget, "100001");
  expect(svtTarget).toHaveAttribute("aria-invalid", "true");
  expect(svtTarget).toHaveAccessibleDescription(/100[ ,]?000/);
  expect(streaming().getByLabelText(buffer)).toHaveAccessibleDescription(/20.*10000.*ms/);
  await user.click(button("映像"));
  await user.click(save());
  expect(svt.onClose).not.toHaveBeenCalled();
  expect(updates).not.toHaveBeenCalled();
  expect(streaming().getByLabelText(target)).toHaveFocus();
  expect(state().project.output.video_bitrate_kbps).toBe(6001);

  await user.selectOptions(streaming().getByLabelText(video), "h264");
  await user.selectOptions(streaming().getByLabelText(encoder), "video_toolbox");
  expect(streaming().getByLabelText(buffer)).toBeDisabled();
  expect(streaming().getByLabelText(buffer))
    .toHaveAccessibleDescription(/VideoToolbox は VBV バッファー容量を指定できません。/);
  expectValidDescriptions();
  updates.mockRestore();
  svt.unmount();

  const override = {
    video_codec: "vp9", audio_codec: "opus", rate_control: "cqp", crf_or_qp: 0, bufsize_kbps: 4200,
  } as const;
  await setOutput({
    rate_control: "vbr", video_bitrate_kbps: 6000, max_bitrate_kbps: 8000,
    bufsize_kbps: 7300, crf_or_qp: 0, recording_encoder: override,
    record_format: "webm", record_path: "capture.webm",
  });
  const before = serializedOutput();
  await renderOutput(user);
  await user.click(button("診断・最適化"));
  await user.selectOptions(screen.getByLabelText("配信用途"), "quality_4k");
  await user.click(button("PC スペックを診断"));
  await user.click(await screen.findByRole("button", { name: "おすすめ設定を自動適用" }));
  await screen.findByText("おすすめ設定を適用しました。");
  expect(serializedOutput()).toMatchObject({
    rate_control: "vbr", video_bitrate_kbps: 22000, max_bitrate_kbps: 22001, bufsize_kbps: 7300, crf_or_qp: 0,
  });
  expect(serializedOutput().recording_encoder).toEqual(before.recording_encoder);
}, 15000);

it("seeds a recording profile, edits it independently, and restores inheritance", async () => {
  const user = userEvent.setup();
  await setOutput({
    record_format: "webm", record_path: "capture.webm", video_codec: "h264", audio_codec: "aac",
    rate_control: "vbr", video_bitrate_kbps: 6001, max_bitrate_kbps: 8300,
    bufsize_kbps: 7300, audio_bitrate_kbps: 192, keyframe_interval_secs: 3,
  });
  const { api } = state();
  const persisted = (await api.getProject()).output;
  const modal = await renderOutput(user);
  const toggle = recording().getByRole("checkbox", { name: toggleLabel });
  expect(toggle).not.toBeChecked();
  expect(recording().getByText(/VP9.*Opus/)).toBeVisible();
  const editorId = toggle.getAttribute("aria-controls");
  expect(editorId).toBeTruthy();
  const editor = document.getElementById(editorId!);
  expect(editor).toHaveAttribute("hidden");
  expect(within(editor!).queryByRole("combobox")).toBeNull();
  toggle.focus();
  await user.tab();
  expect(editor).not.toContainElement(document.activeElement as HTMLElement);

  toggle.focus();
  await user.keyboard(" ");
  expect(toggle).toBeChecked();
  expect(toggle).toHaveFocus();
  expect(document.getElementById(editorId!)).toBe(editor);
  expect(editor).not.toHaveAttribute("hidden");
  const checkSeed = (bitrate: string) => {
    const group = recording();
    expect(group.getByLabelText(video)).toHaveValue("vp9");
    expect(group.getByLabelText(audio)).toHaveValue("opus");
    expect(group.getByLabelText(mode)).toHaveValue("vbr");
    expect((group.getByLabelText(target) as HTMLInputElement).value).toBe(bitrate);
    expect((group.getByLabelText(peak) as HTMLInputElement).value).toBe("8300");
    expect((group.getByLabelText(buffer) as HTMLInputElement).value).toBe("7300");
    expect((group.getByLabelText(audioRate) as HTMLInputElement).value).toBe("192");
    expect((group.getByLabelText(keyframes) as HTMLInputElement).value).toBe("3");
  };
  checkSeed("6001");
  const recordMode = recording().getByLabelText(mode);
  await user.selectOptions(recordMode, "cqp");
  expect(recordMode).toHaveFocus();
  await setNumber(user, recording().getByLabelText(quality), "19");
  expect((recording().getByLabelText(quality) as HTMLInputElement).value).toBe("19");
  expect(streaming().getByLabelText(mode)).toHaveValue("vbr");
  expect(streaming().getByLabelText(video)).toHaveValue("h264");
  expectHidden(streaming(), quality);
  await setNumber(user, streaming().getByLabelText(target), "6500");
  expect((recording().getByLabelText(quality) as HTMLInputElement).value).toBe("19");
  expectValidDescriptions();

  await user.click(toggle);
  expect(toggle).not.toBeChecked();
  expect(toggle).toHaveFocus();
  expect(editor).toHaveAttribute("hidden");
  expect(recording().getByText(/VP9.*Opus/)).toBeVisible();
  await user.click(toggle);
  checkSeed("6500");
  await user.selectOptions(recording().getByLabelText(mode), "cqp");
  expect((recording().getByLabelText(quality) as HTMLInputElement).value).toBe("");
  expect(recording().getByLabelText(quality)).toHaveAttribute("placeholder", "自動 (23)");
  await setNumber(user, recording().getByLabelText(quality), "11");

  await user.click(button("キャンセル"));
  expect(modal.onClose).toHaveBeenCalledOnce();
  modal.unmount();
  expect((await api.getProject()).output).toEqual(persisted);
  expect(state().project.output).toEqual(persisted);
});

it("shows scoped codec feedback for independent streaming and recording routes", async () => {
  const user = userEvent.setup();
  const streamUrl = "rtmps://example.test/live/acceptance";
  await setOutput({
    record_format: "webm", record_path: "capture.webm", rtmp_url: streamUrl,
    video_codec: "h264", audio_codec: "aac", recording_encoder: {},
  });
  const initial = state().project.output;
  const modal = await renderOutput(user);
  expect(recording().getByRole("checkbox", { name: toggleLabel })).toBeChecked();
  const recordingError = codecError(initial);
  expect(recordingError).toMatch(/WebM/);

  for (const label of ["録画形式", video, audio]) {
    const field = recording().getByLabelText(label);
    expect(field).toHaveAttribute("aria-invalid", "true");
    expect(field).toHaveAccessibleDescription(expect.stringContaining(recordingError!));
  }
  for (const label of [video, audio]) {
    expect(streaming().getByLabelText(label)).toBeValid();
    expect(streaming().getByLabelText(label)).not.toHaveAccessibleDescription(expect.stringContaining(recordingError!));
  }
  const update = vi.spyOn(state().api, "updateOutputConfig");
  await user.click(button("映像"));
  await user.click(save());
  expect(modal.onClose).not.toHaveBeenCalled();
  expect(update).not.toHaveBeenCalled();
  expect(recording().getByLabelText("録画形式")).toHaveFocus();

  await user.selectOptions(recording().getByLabelText(video), "vp9");
  await user.selectOptions(recording().getByLabelText(audio), "opus");
  await user.selectOptions(streaming().getByLabelText(video), "h265");
  const advisory = codecError({ ...initial, video_codec: "h265" }, streamUrl);
  expect(advisory).toMatch(/RTMP|FLV/);
  expect(streaming().getByText(advisory!)).toBeVisible();
  for (const label of [video, audio]) {
    expect(streaming().getByLabelText(label)).toHaveAccessibleDescription(expect.stringContaining(advisory!));
  }
  for (const label of ["録画形式", video, audio]) {
    const field = recording().getByLabelText(label);
    expect(field).toBeValid();
    expect(field).not.toHaveAccessibleDescription(expect.stringContaining(advisory!));
    expect(field).not.toHaveAccessibleDescription(expect.stringContaining(recordingError!));
  }
  expectValidDescriptions();
  await user.click(save());
  expect(modal.onClose).not.toHaveBeenCalled();
  expect(update).not.toHaveBeenCalled();
  expect(streaming().getByLabelText(video)).toHaveFocus();

  await user.click(streaming().getByRole("checkbox", { name: "Enhanced RTMP" }));
  await user.click(save());
  await waitFor(() => expect(modal.onClose).toHaveBeenCalledOnce());
  expect(update).toHaveBeenCalledOnce();
  expect(serializedOutput()).toMatchObject({
    video_codec: "h265", audio_codec: "aac", enhanced_rtmp: true,
    recording_encoder: { video_codec: "vp9", audio_codec: "opus" },
  });
  update.mockRestore();
  modal.unmount();

  await state().toggleRecording();
  try {
    await renderOutput(user);
    for (const group of [streaming(), recording()]) {
      for (const label of [video, audio, mode, target, buffer, keyframes]) {
        expect(group.getByLabelText(label)).toBeDisabled();
      }
    }
    const toggle = recording().getByRole("checkbox", { name: toggleLabel });
    expect(toggle).toBeDisabled();
    expect(recording().getByLabelText("録画形式")).toBeDisabled();
    for (const name of ["配信エンコード", "録画エンコード"]) {
      const group = screen.getByRole("group", { name });
      const lock = group.closest("fieldset[disabled]");
      const linked = [group, ...(lock && lock !== group ? [lock] : [])].flatMap(descriptions);
      expect(linked.some((node) => /停止|配信中|録画中/.test(node.textContent ?? ""))).toBe(true);
    }
  } finally {
    await state().toggleRecording();
  }
});
