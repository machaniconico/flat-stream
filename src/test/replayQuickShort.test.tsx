import { act, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it, vi } from "vitest";
import { TopBar } from "../components/TopBar";
import { createBrowserApi, type ClipSink } from "../lib/browserEngine";
import { createTauriApi } from "../lib/studioApi";
import { resetStudio, useStudio } from "../store/studio";

it("enables quick shorts with footage and blocks both saves while exporting", async () => {
  const user = userEvent.setup();
  let now = 1000;
  let finish!: () => void;
  const pending = new Promise<void>((resolve) => { finish = resolve; });
  const api = createBrowserApi({
    now: () => now,
    clip: {
      async export() {
        await pending;
        return { width: 270, height: 480, frameCount: 10, durationMs: 1000 };
      },
    },
  });
  await resetStudio(api);
  const exported = vi.spyOn(api, "exportHighlightClip");
  render(<TopBar />);
  const short = screen.getByRole("button", { name: "9:16 ショートを保存" });
  const wide = screen.getByRole("button", { name: "リプレイを保存" });
  expect(short).toHaveAttribute("title", "直近 30 秒を 9:16 縦ショートで書き出し");
  expect(short).toBeDisabled();
  await act(async () => {
    await api.startReplayBuffer();
    now += 1000;
    await useStudio.getState().pollOutput();
  });
  expect(short).toBeEnabled();
  wide.focus();
  await user.tab();
  expect(short).toHaveFocus();
  await user.click(short);
  expect(exported).toHaveBeenCalledWith(expect.stringMatching(/^highlight-\d+-short\.mp4$/), true, null, false, 30);
  expect(short).toBeDisabled();
  expect(wide).toBeDisabled();
  await user.click(short);
  expect(exported).toHaveBeenCalledTimes(1);
  finish();
  await waitFor(() => expect(short).toBeEnabled());
  await user.click(wide);
  expect(exported).toHaveBeenLastCalledWith(expect.stringMatching(/-wide\.mp4$/), false, null, undefined);
});

it("clamps browser exports to the buffer and respects marker duration", async () => {
  let now = 1000;
  const encode = vi.fn<ClipSink["export"]>(async ({ durationMs }) => ({
    width: 270, height: 480, frameCount: durationMs / 100, durationMs,
  }));
  const api = createBrowserApi({ now: () => now, clip: { export: encode } });
  const { output } = await api.getProject();
  await api.updateOutputConfig({ ...output, replay_buffer_seconds: 60 });
  await api.startReplayBuffer();
  now += 65_000;
  await api.addHighlightMarker({ id: "m", timestamp_ms: 0, label: "", duration_ms: 1500 });
  now += 1000;
  await api.stopReplayBuffer();
  for (const [seconds, expected] of [[30, 30_000], [90, 60_000], [0, 60_000], [undefined, 60_000]] as const) {
    const info = await api.exportHighlightClip("clip.mp4", true, null, false, seconds);
    expect(info.duration_ms).toBe(expected);
    expect(encode).toHaveBeenLastCalledWith(expect.objectContaining({ endAt: now, durationMs: expected }));
  }
  expect(encode.mock.calls[0]![0].maxFrames).toBe(300);
  expect(encode.mock.calls[1]![0].maxFrames).toBe(600);
  expect(encode.mock.calls[2]![0].maxFrames).toBeUndefined();
  await api.exportHighlightClip("clip.mp4", true, "m", false, 1);
  expect(encode).toHaveBeenLastCalledWith(expect.objectContaining({ endAt: now - 1000, durationMs: 1500 }));
});

it("sends durationSecs to Tauri even when omitted", async () => {
  const invoke = vi.fn();
  const api = createTauriApi(invoke);
  const args = { path: "clip.mp4", vertical: true, markerId: null, includeSubtitles: false };
  await api.exportHighlightClip(args.path, true, null, false);
  expect(invoke.mock.calls[0]).toStrictEqual(["export_highlight_clip", { ...args, durationSecs: undefined }]);
  for (const durationSecs of [0, 30]) {
    await api.exportHighlightClip(args.path, true, null, false, durationSecs);
    expect(invoke).toHaveBeenLastCalledWith("export_highlight_clip", { ...args, durationSecs });
  }
});
