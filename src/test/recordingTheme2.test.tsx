import { fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, it, vi } from "vitest";
import { SettingsModal } from "../components/SettingsModal";
import { createBrowserApi } from "../lib/browserEngine";
import { emptyProject } from "../lib/presets";
import { parseProject, serializeProject } from "../lib/projectJson";
import { createTauriApi } from "../lib/studioApi";
import type { AudioCodec, OutputConfig, OutputStats, RecordFormat, VideoCodec } from "../lib/types";
import { resetStudio, useStudio } from "../store/studio";

const state = useStudio.getState;
const codecWarning = "MP4 で VP9 と PCM は使用できません。MKV を選択してください。";
const remuxLabel = "録画停止後に MP4 へ変換";
const fmp4: RecordFormat = "fmp4";
const recording = () => within(screen.getByRole("group", { name: "録画エンコード" }));
const formatField = () => recording().getByLabelText("録画形式");
const save = () => screen.getByRole("button", { name: "設定を保存" });

beforeEach(async () => {
  localStorage.clear();
  await resetStudio(createBrowserApi());
});

async function openOutput(user: ReturnType<typeof userEvent.setup>) {
  const onClose = vi.fn();
  const view = render(<SettingsModal onClose={onClose} />);
  await user.click(screen.getByRole("button", { name: "出力" }));
  return { ...view, onClose };
}

async function tabTo(user: ReturnType<typeof userEvent.setup>, field: HTMLElement) {
  for (let tabs = 0; tabs < 100 && document.activeElement !== field; tabs++) {
    await user.tab();
  }
  expect(field).toHaveFocus();
}

it("validates fMP4 .mp4 paths case-insensitively, rejects .fmp4, and shares MP4 codec rules", async () => {
  const user = userEvent.setup();
  for (const path of ["capture.mp4", "capture.MP4"]) {
    const modal = await openOutput(user);
    await user.selectOptions(formatField(), fmp4);
    expect(recording().getByRole("option", { name: "fMP4（クラッシュ対策）" })).toHaveValue(fmp4);
    expect(formatField()).toHaveValue(fmp4);
    expect(recording().getByText("異常終了時も、書き込み済みの断片は再生できる場合があります。")).toBeVisible();
    const field = screen.getByLabelText("録画先");

    fireEvent.change(field, { target: { value: "capture.fmp4" } });
    await user.click(save());
    expect(modal.onClose).not.toHaveBeenCalled();
    expect(state().project.output.record_path).not.toBe("capture.fmp4");

    fireEvent.change(field, { target: { value: path } });
    await user.click(save());
    await waitFor(() => expect(modal.onClose).toHaveBeenCalledOnce());
    expect(state().project.output).toMatchObject({ record_format: fmp4, record_path: path });
    modal.unmount();
  }

  const api = createBrowserApi();
  const { output } = await api.getProject();
  await api.updateOutputConfig({ ...output, record_format: fmp4 });
  await expect(api.startRecording("capture.fmp4")).rejects.toMatch(/\.mp4/i);
  expect((await api.getOutputStats()).recording.live).toBe(false);
  for (const path of ["capture.mp4", "capture.MP4"]) {
    await expect(api.startRecording(path)).resolves.toMatchObject({ live: true });
    await api.stopRecording();
  }

  const incompatible: Array<{ video_codec: VideoCodec; audio_codec: AudioCodec }> = [
    { video_codec: "vp9", audio_codec: "aac" },
    { video_codec: "h264", audio_codec: "pcm" },
  ];
  for (const codecs of incompatible) {
    const modal = await openOutput(user);
    const video = screen.getByRole("group", { name: "配信エンコード" });
    fireEvent.change(within(video).getByLabelText("映像コーデック"), { target: { value: codecs.video_codec } });
    fireEvent.change(within(video).getByLabelText("音声コーデック"), { target: { value: codecs.audio_codec } });
    await user.click(save());
    expect(screen.getByRole("alert")).toHaveTextContent(codecWarning);
    expect(modal.onClose).not.toHaveBeenCalled();
    await user.selectOptions(formatField(), "mkv");
    await user.click(save());
    await waitFor(() => expect(modal.onClose).toHaveBeenCalledOnce());
    modal.unmount();

    // Import the persisted configuration to exercise startRecording validation directly.
    for (const format of [fmp4, "mp4", "mkv"] as const) {
      const path = format === "mkv" ? "capture.mkv" : "capture.mp4";
      await api.importProjectJson(JSON.stringify({
        ...emptyProject(),
        output: { ...output, ...codecs, record_format: format, record_path: path },
      }));
      if (format === "mkv") {
        await expect(api.startRecording(path)).resolves.toMatchObject({ live: true });
        await api.stopRecording();
      } else {
        await expect(api.startRecording(path)).rejects.toMatch(/MP4.*VP9.*PCM/i);
        expect((await api.getOutputStats()).recording.live).toBe(false);
      }
    }
    // Restore compatible codecs and fMP4 before testing the other incompatible codec in the modal.
    await api.updateOutputConfig({ ...output, record_format: fmp4, record_path: "capture.mp4" });
    await resetStudio(api);
  }

  await api.updateOutputConfig({ ...output, record_format: "mp4" });
  await expect(api.startRecording("ordinary.MP4")).resolves.toMatchObject({ live: true });
  await api.stopRecording();
});

it("supports keyboard navigation, inline validation focus on offending split fields, and dormant MKV remux", async () => {
  const user = userEvent.setup();
  const modal = await openOutput(user);
  await tabTo(user, formatField());
  await user.selectOptions(formatField(), "mkv");

  const remux = recording().getByRole("checkbox", { name: remuxLabel });
  await tabTo(user, remux);
  await user.keyboard(" ");
  expect(remux).toBeChecked();

  const minutes = recording().getByLabelText(/(?:^分$|時間|[（(]分[）)])/);
  const size = recording().getByLabelText(/MB/i);
  for (const [field, drafts, valid] of [
    [minutes, ["-1", "1.5", "1441", "abc"], "1440"],
    [size, ["-1", "1.5", "1048577", "abc"], "1048576"],
  ] as const) {
    await tabTo(user, field);
    for (const draft of drafts) {
      await user.keyboard("{Control>}a{/Control}{Backspace}");
      await user.keyboard(draft);
      await tabTo(user, save());
      await user.keyboard("{Enter}");
      expect(modal.onClose).not.toHaveBeenCalled();
      expect(field).toHaveFocus();
      expect(field).toHaveAttribute("aria-invalid", "true");
      expect((field as HTMLInputElement).value).toBe(draft);
    }
    await user.keyboard("{Control>}a{/Control}{Backspace}");
    await user.keyboard(valid);
  }

  await tabTo(user, formatField());
  await user.selectOptions(formatField(), fmp4);
  expect(recording().queryByRole("checkbox", { name: remuxLabel })).not.toBeInTheDocument();
  await tabTo(user, save());
  await user.keyboard("{Enter}");
  await waitFor(() => expect(modal.onClose).toHaveBeenCalledOnce());
  expect(state().project.output).toMatchObject({
    record_format: fmp4, auto_remux_mp4: true, split_minutes: 1440, split_size_mb: 1_048_576,
  });
  modal.unmount();

  await openOutput(user);
  await user.selectOptions(formatField(), "mkv");
  expect(recording().getByRole("checkbox", { name: remuxLabel })).toBeChecked();
});

it("round-trips fMP4, auto_remux_mp4, split_minutes, and split_size_mb through browser engine and project JSON", async () => {
  let time = 10_000;
  const api = createBrowserApi({ now: () => time });
  const legacy = emptyProject();
  const defaults: OutputConfig = { ...legacy.output, auto_remux_mp4: false, split_minutes: 0, split_size_mb: 0 };
  for (const output of [legacy.output, defaults]) {
    const raw = JSON.parse(serializeProject({ ...legacy, output })).output;
    expect(raw.record_format).toBe("mp4");
    for (const key of ["auto_remux_mp4", "split_minutes", "split_size_mb"]) {
      expect(raw).not.toHaveProperty(key);
    }
  }
  for (const key of ["split_minutes", "split_size_mb"]) {
    for (const invalid of [-1, 1.5, "1", "abc", true, 4_294_967_296]) {
      expect(() => parseProject(JSON.stringify({
        ...legacy, output: { ...legacy.output, [key]: invalid },
      }))).toThrow();
    }
  }

  const optedIn: OutputConfig = {
    ...defaults, record_format: fmp4, auto_remux_mp4: true, split_minutes: 12, split_size_mb: 34,
  };
  expect(await api.updateOutputConfig(optedIn)).toMatchObject(optedIn);
  const exported = await api.exportProjectJson();
  expect(parseProject(exported).output).toMatchObject({
    record_format: fmp4, auto_remux_mp4: true, split_minutes: 12, split_size_mb: 34,
  });
  const loaded = await api.importProjectJson(JSON.stringify({
    ...parseProject(exported),
    output: { ...optedIn, split_minutes: 1441, split_size_mb: 1_048_577 },
  }));
  const expected = {
    record_format: fmp4, auto_remux_mp4: true, split_minutes: 1440, split_size_mb: 1_048_576,
  };
  expect(loaded.output).toMatchObject(expected);
  expect(JSON.parse(await api.exportProjectJson()).output).toMatchObject(expected);

  await expect(api.startRecording("browser.MP4")).resolves.toMatchObject({ live: true });
  time += 1000;
  await api.pauseRecording();
  time += 2000;
  expect((await api.getOutputStats()).recording.elapsed_ms).toBe(1000);
  await api.resumeRecording();
  time += 500;
  expect(await api.stopRecording()).toMatchObject({ live: false, elapsed_ms: 1500 });
  expect((await api.getProject()).output).toMatchObject(expected);
});

it("identifies actual split/remuxed files and surfaces remux or rollover warnings in desktop save notifications", async () => {
  const browser = state().api;
  const idle = await browser.getOutputStats();
  const outputs = {
    recording_files: [
      { path: "/recordings/session_part001.mkv", remux_path: "/recordings/session_part001.mp4" },
      { path: "/recordings/session_part002.mkv", warning: "Could not remux part 002" },
    ],
    warning: "Rollover failed while preparing part 003",
  };
  const stopped: OutputStats = { ...idle.recording, ...outputs, live: false, video_frames: 30 };
  const invoke = vi.fn(async (command: string) => {
    if (command === "stop_recording") return stopped;
    if (command === "get_output_stats") return { ...idle, recording: stopped };
    throw new Error(`Unexpected desktop command: ${command}`);
  });
  const desktop = createTauriApi(invoke as Parameters<typeof createTauriApi>[0]);
  useStudio.setState({
    api: desktop,
    output: { ...idle, recording: { ...idle.recording, live: true } },
    recordingPath: "/recordings/session.mkv",
  });

  await state().toggleRecording();

  expect(invoke).toHaveBeenCalledWith("stop_recording");
  const messages = state().toasts.map((toast) => toast.message).join("\n");
  for (const value of ["session_part001.mkv", "session_part001.mp4", "session_part002.mkv", outputs.warning, outputs.recording_files[1]!.warning!]) {
    expect(messages).toContain(value);
  }
  expect(messages).not.toContain("session.mkv");
});
