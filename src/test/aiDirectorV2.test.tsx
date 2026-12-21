import { act, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it, vi } from "vitest";
import App from "../App";
import { createBrowserApi, type ClipSink } from "../lib/browserEngine";
import { resetStudio, useStudio } from "../store/studio";

const state = useStudio.getState;

function replay() {
  let now = 1000;
  const encode = vi.fn<ClipSink["export"]>(async () => ({
    width: 480, height: 270, frameCount: 10, durationMs: 1000,
  }));
  const api = createBrowserApi({ now: () => now, clip: { export: encode } });
  return {
    api, encode,
    capture: async () => {
      await api.startReplayBuffer();
      now += 1000;
      await api.stopReplayBuffer();
    },
  };
}

it("requires buffered video and markers, blocks reentry and announces digest results", async () => {
  const user = userEvent.setup();
  const { api, capture, encode } = replay();
  await resetStudio(api);
  const digest = vi.spyOn(api, "exportHighlightDigest");
  useStudio.setState({ tab: "cockpit" });
  render(<App />);
  const panel = within(screen.getByRole("region", { name: "ハイライト" }));
  const button = panel.getByRole("button", { name: "ダイジェスト一括書き出し（0 件）" });
  expect(button).toBeDisabled();
  await act(async () => {
    await capture();
    await state().pollOutput();
  });
  expect(button).toBeDisabled();
  await act(async () => {
    await state().addMarker("冒頭");
    await state().addMarker("最後");
  });
  const ids = state().project.highlights.map((marker) => marker.id);
  expect(button).toHaveAccessibleName("ダイジェスト一括書き出し（2 件）");
  expect(button).toBeEnabled();
  const output = state().output!;
  act(() => useStudio.setState({ output: { ...output, highlightSeconds: 0 } }));
  expect(button).toBeDisabled();
  act(() => useStudio.setState({ output }));

  let resume!: () => void;
  const waiting = new Promise<void>((resolve) => { resume = resolve; });
  encode.mockImplementationOnce(async () => {
    await waiting;
    return { width: 270, height: 480, frameCount: 10, durationMs: 1000 };
  });
  button.focus();
  await user.keyboard("{Enter}");
  expect(digest).toHaveBeenCalledWith(null, true, ids, false);
  expect(button).toBeDisabled();
  expect(panel.getByRole("status")).toHaveTextContent("書き出し中");
  await user.click(button);
  expect(digest).toHaveBeenCalledTimes(1);
  await act(async () => resume());
  expect((await screen.findByText(/成功 2 件、失敗 0 件/)).closest("[role]")).toHaveAttribute("role", "status");
  expect(button).toBeEnabled();

  await user.click(panel.getByRole("checkbox", { name: "字幕を含める" }));
  const orientation = within(panel.getByRole("group", { name: "一括書き出しの向き" }));
  await user.click(orientation.getByRole("button", { name: "横型" }));
  encode.mockRejectedValueOnce("映像がありません");
  await user.click(button);
  expect(digest).toHaveBeenLastCalledWith(null, false, ids, true);
  expect((await screen.findByText(/成功 1 件、失敗 1 件/)).closest("[role]")).toHaveAttribute("role", "alert");
  expect(encode).toHaveBeenLastCalledWith(expect.objectContaining({ vertical: false, subtitleHistory: [] }));
  expect(button).toBeEnabled();
});

it("sanitizes downloads, continues after missing IDs and limits automatic batches to 32", async () => {
  const { api, capture } = replay();
  await expect(api.exportHighlightDigest(null, true, [])).rejects.toContain("マーカー");
  await capture();
  for (let i = 0; i < 33; i++) {
    await api.addHighlightMarker({ id: `../${i}`, label: "", timestamp_ms: 0, duration_ms: 0 });
  }
  const result = await api.exportHighlightDigest(null, true, ["missing", "../0"]);
  expect(result.failed).toEqual([{ markerId: "missing", reason: expect.any(String) }]);
  expect(result.exported).toMatchObject([{ path: "highlight-02-___0.webm" }]);
  expect((await api.exportHighlightDigest(null, true, [])).exported).toHaveLength(32);
});
