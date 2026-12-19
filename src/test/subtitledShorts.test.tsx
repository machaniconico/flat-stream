import { act, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it, vi } from "vitest";
import { Cockpit } from "../components/Cockpit";
import { createBrowserApi, type ClipSink } from "../lib/browserEngine";
import { browserClipSink, clearClipFrames, nextClipFrame } from "../lib/clipBuffer";
import { resetStudio, useStudio } from "../store/studio";

function browserReplay() {
  let clock = 10_000;
  const encode = vi.fn<ClipSink["export"]>(async ({ vertical }) => ({
    width: vertical ? 270 : 480,
    height: vertical ? 480 : 270,
    frameCount: 10,
    durationMs: 1000,
  }));
  return {
    api: createBrowserApi({ now: () => clock, clip: { export: encode } }),
    encode,
    at: (ms: number) => { clock = ms; },
  };
}

const subtitle = (id: string, text: string) => ({
  id, speaker: null, text, translation: null, language: "ja", start_ms: 0, end_ms: 0,
});

it("counts only live cues overlapping the exported 9:16 marker", async () => {
  const { api, encode, at } = browserReplay();
  await api.pushSubtitle(subtitle("old", "範囲外"));
  at(20_000);
  await api.startReplayBuffer();
  at(20_100);
  await api.pushSubtitle(subtitle("first", "こんにちは"));
  at(20_600);
  await api.pushSubtitle(subtitle("second", "次の字幕"));
  at(21_000);
  await api.addHighlightMarker({ id: "mark", timestamp_ms: 0, label: "見どころ", duration_ms: 1000 });
  at(21_100);
  await api.pushSubtitle(subtitle("later", "マーカーの後"));
  await api.stopReplayBuffer();

  const info = await api.exportHighlightClip("play-short.mp4", true, "mark", true);
  expect(info).toMatchObject({
    path: "play-short.webm", orientation: "portrait", width: 270, height: 480, subtitleCount: 2,
  });
  expect(encode).toHaveBeenCalledWith(expect.objectContaining({
    vertical: true,
    endAt: 21_000,
    durationMs: 1000,
    subtitleHistory: expect.arrayContaining([
      { start_ms: 20_100, end_ms: 20_600, text: "こんにちは" },
    ]),
  }));
  const plain = await api.exportHighlightClip("plain.mp4", true, "mark");
  expect(plain.subtitleCount ?? 0).toBe(0);
  expect(encode).toHaveBeenLastCalledWith({
    path: "plain.webm", vertical: true, endAt: 21_000, durationMs: 1000,
  });
});

it("enables subtitle export from Cockpit by keyboard and reports the count", async () => {
  const user = userEvent.setup();
  const { api, at } = browserReplay();
  await resetStudio(api);
  const exported = vi.spyOn(api, "exportHighlightClip");
  render(<Cockpit />);
  const highlights = within(screen.getByRole("region", { name: "ハイライト" }));
  const toggle = highlights.getByRole("checkbox", { name: "字幕を含める" });
  expect(toggle).not.toBeChecked();
  expect(highlights.getByRole("button", { name: "直近の映像を縦型ショートで書き出し" })).toBeDisabled();

  await act(async () => {
    await api.startReplayBuffer();
    at(10_200);
    await api.pushSubtitle(subtitle("one", "字幕テスト"));
    at(11_000);
    await useStudio.getState().pollOutput();
  });
  await user.type(highlights.getByRole("textbox", { name: "書き出しファイル名" }), "test");
  await user.tab();
  expect(toggle).toHaveFocus();
  await user.keyboard(" ");
  expect(toggle).toBeChecked();
  await user.tab();
  expect(highlights.getByRole("button", {
    name: "直近の映像を字幕付き 9:16 ショートで書き出し",
  })).toHaveFocus();
  await user.keyboard("{Enter}");
  expect(exported).toHaveBeenCalledWith("test-short.mp4", true, null, true);
  await waitFor(() => {
    expect(useStudio.getState().toasts.at(-1)?.message).toContain("test-short.webm（字幕 1 件）");
  });

  await user.click(toggle);
  await user.click(highlights.getByRole("button", { name: "直近の映像を縦型ショートで書き出し" }));
  expect(exported).toHaveBeenLastCalledWith("test-short.mp4", true, null, false);
});

it("burns browser subtitles and downloads an SRT timed to the captured frames", async () => {
  vi.useFakeTimers();
  const captureStream = Object.getOwnPropertyDescriptor(HTMLCanvasElement.prototype, "captureStream");
  try {
    const fillText = vi.fn();
    const context = { drawImage: vi.fn(), strokeText: vi.fn(), fillText } as unknown as CanvasRenderingContext2D;
    vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue(context);
    Object.defineProperty(HTMLCanvasElement.prototype, "captureStream", {
      configurable: true, value: vi.fn(),
    });
    vi.stubGlobal("MediaRecorder", class {
      onstop?: () => void;
      start() {}
      stop() { this.onstop?.(); }
    });
    const blobs: Blob[] = [];
    vi.stubGlobal("URL", class extends URL {
      static createObjectURL(blob: Blob) {
        blobs.push(blob);
        return `blob:${blobs.length}`;
      }
      static revokeObjectURL() {}
    });
    const downloads: string[] = [];
    vi.spyOn(HTMLAnchorElement.prototype, "click").mockImplementation(function (this: HTMLAnchorElement) {
      downloads.push(this.download);
    });
    nextClipFrame(1000, 5);
    nextClipFrame(1100, 5);
    nextClipFrame(5000, 5);
    const exported = browserClipSink.export({
      path: "clip-short.webm", vertical: true, endAt: 5000, durationMs: 5000,
      subtitleHistory: [
        { start_ms: 2000, end_ms: 4000, text: "収録中断" },
        { start_ms: 4900, end_ms: 5100, text: "再開" },
      ],
    });
    await vi.runAllTimersAsync();
    expect(await exported).toMatchObject({
      width: 270, height: 480, durationMs: 300, subtitleCount: 1, subtitlePath: "clip-short.srt",
    });
    expect(fillText).toHaveBeenCalledTimes(1);
    expect(fillText).toHaveBeenCalledWith("再開", expect.any(Number), expect.any(Number), expect.any(Number));
    expect(downloads).toEqual(["clip-short.webm", "clip-short.srt"]);
    const [srt] = blobs.slice(1);
    expect(await srt!.text()).toBe("1\n00:00:00,200 --> 00:00:00,300\n再開\n\n");
  } finally {
    if (captureStream) Object.defineProperty(HTMLCanvasElement.prototype, "captureStream", captureStream);
    else Reflect.deleteProperty(HTMLCanvasElement.prototype, "captureStream");
    clearClipFrames();
    vi.unstubAllGlobals();
    vi.useRealTimers();
  }
});
