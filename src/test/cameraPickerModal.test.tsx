import { useRef } from "react";
import { Inspector } from "../components/Inspector";
import { usePreviewSurface } from "../components/usePreviewSurface";
import type { PreviewSurfaceLayout, PreviewSurfaceStats } from "../lib/studioApi";
import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, it, vi } from "vitest";
import { LayerPanel } from "../components/LayerPanel";
import { suggestedAudio } from "../components/CameraPickerModal";
import { createBrowserApi } from "../lib/browserEngine";
import type { AudioCaptureTarget, VideoCaptureTarget } from "../lib/types";
import { currentSlide, resetStudio, useStudio } from "../store/studio";

const name = "Live Gamer Ultra 2.1-Video";
const video = "dshow:video=" + name;
const mic = "HDMI/Line In (ＬＩＶＥ Gamer Ultra 2.1-Audio)";
const spec = "dshow:audio=" + mic;
const card: VideoCaptureTarget = { id: video, sourceSpec: video, name, kind: "camera" };
const camera: VideoCaptureTarget = { id: "camera-0", sourceSpec: "camera-0", name: "既定のカメラ", kind: "camera" };
const audio: AudioCaptureTarget = {
  id: spec, deviceSpec: spec, backend: "dshow", name: mic, kind: "microphone", appName: null, pid: null,
};
const state = useStudio.getState;
const layers = () => currentSlide(state())!.layers;
const dialog = () => within(screen.getByRole("dialog"));
const button = (name: string | RegExp) => dialog().getByRole("button", { name });
const select = () => dialog().getByRole("combobox");
const list = () => dialog().getByRole("listbox");

beforeEach(async () => {
  const api = createBrowserApi();
  await resetStudio(api);
  useStudio.setState({ api: {
    ...api, backend: "tauri",
    listVideoTargets: vi.fn(async () => [camera, card]),
    listAudioTargets: vi.fn(async () => [audio]),
  } });
});

async function open() {
  const user = userEvent.setup();
  render(<LayerPanel />);
  const trigger = screen.getByRole("button", { name: "カメラ" });
  await user.click(trigger);
  return { user, trigger };
}

it("IME 変換中は確定せず、矢印と Enter で映像のみを追加しフォーカスを戻す", async () => {
  const before = state().project.audio_sources;
  const { user, trigger } = await open();
  expect(list()).toHaveFocus();
  await user.keyboard("{ArrowDown}{ArrowDown}");
  expect(dialog().getByRole("option", { name })).toHaveAttribute("aria-selected", "true");
  expect(select()).toHaveValue("");
  fireEvent.keyDown(list(), { key: "Enter", isComposing: true });
  fireEvent.keyDown(list(), { key: "Escape", keyCode: 229 });
  expect(list()).toHaveFocus();
  await user.keyboard("{Enter}");
  expect(trigger).toHaveFocus();
  expect(layers().at(-1)).toMatchObject({
    name, kind: { kind: "camera", device_id: video },
    transform: { x: 320, y: 180, width: 1280, height: 720, corner_radius: 0 },
  });
  expect(state().project.audio_sources).toEqual(before);
});

it("既定カメラの位置と角丸を維持し、Tab を循環させる", async () => {
  const { user } = await open();
  await user.keyboard("{ArrowDown}");
  await user.tab({ shift: true });
  expect(button("閉じる")).toHaveFocus();
  await user.tab({ shift: true });
  expect(button("追加")).toHaveFocus();
  await user.keyboard("{Enter}");
  expect(layers().at(-1)).toMatchObject({
    name: "カメラ", kind: { device_id: "camera-0" },
    transform: { x: 1368, y: 762, width: 480, height: 270, corner_radius: 24 },
  });
});

it("一意な機種名のみ候補にする", () => {
  expect(suggestedAudio(card, [card], [audio])).toBe(audio);
  expect(suggestedAudio(card, [card], [{ ...audio, name: "live gamer ultra 2.1-Audio" }])).toBeTruthy();
  expect(suggestedAudio(card, [card, card], [audio])).toBeUndefined();
  expect(suggestedAudio(card, [card], [audio, audio])).toBeUndefined();
  expect(suggestedAudio(card, [card], [{ ...audio, ambiguous: true }])).toBeUndefined();
  expect(suggestedAudio(card, [card], [{ ...audio, name: "Ultra 2.1-Audio" }])).toBeUndefined();
});

it("映像失敗時は音声を書かず、部分失敗後は音声のみ再試行し ID を保存する", async () => {
  const api = state().api;
  const save = vi.spyOn(api, "addLayer").mockRejectedValueOnce(new Error("video"));
  const add = vi.spyOn(api, "addAudioSource").mockRejectedValueOnce(new Error("audio"));
  const { user } = await open();
  await user.click(dialog().getByRole("option", { name }));
  await user.click(button(/候補/));
  expect(select()).toHaveValue(spec);
  expect(select()).toHaveFocus();
  await user.click(button("追加"));
  expect(dialog().getByText(/映像の追加に失敗/)).toBeVisible();
  expect(add).not.toHaveBeenCalled();
  await user.click(button("追加"));
  expect(dialog().getByText(/映像を追加済み/)).toBeVisible();
  await user.click(button("音声のみ再試行"));
  expect(save).toHaveBeenCalledTimes(2);
  expect(add).toHaveBeenCalledTimes(2);
  expect(screen.queryByRole("dialog")).toBeNull();
  const json = await api.exportProjectJson();
  await act(async () => { await state().importJson(json); });
  expect(layers().at(-1)?.kind).toMatchObject({ device_id: video });
  expect(state().project.audio_sources.filter((s) => s.device_spec === spec)).toHaveLength(1);
});

it("既存の音声設定を再利用し追加の連打を防ぐ", async () => {
  await state().addAudioSourceFromTarget(audio);
  const before = state().project.audio_sources;
  const api = state().api;
  const add = vi.spyOn(api, "addAudioSource");
  const persist = api.addLayer.bind(api);
  let finish!: () => void;
  const pending = new Promise<void>((resolve) => { finish = resolve; });
  const save = vi.spyOn(api, "addLayer").mockImplementation(async (...args) => {
    await pending;
    return persist(...args);
  });
  const { user } = await open();
  await user.click(dialog().getByRole("option", { name }));
  await user.selectOptions(select(), spec);
  await user.dblClick(button("追加"));
  expect(button("追加中…")).toBeDisabled();
  finish();
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  expect(save).toHaveBeenCalledTimes(1);
  expect(add).not.toHaveBeenCalled();
  expect(state().project.audio_sources).toEqual(before);
});

it("古い応答を破棄し、再検出で消えた選択を解除する", async () => {
  let resolve!: (v: VideoCaptureTarget[]) => void;
  const scan = vi.mocked(state().api.listVideoTargets).mockReturnValueOnce(new Promise((r) => { resolve = r; }));
  const { user, trigger } = await open();
  expect(list()).toHaveAttribute("aria-busy", "true");
  await user.click(button("再検出"));
  await user.click(dialog().getByRole("option", { name }));
  await user.selectOptions(select(), spec);
  await act(async () => resolve([]));
  expect(button("追加")).toBeEnabled();
  scan.mockResolvedValueOnce([]);
  vi.mocked(state().api.listAudioTargets).mockResolvedValueOnce([]);
  await user.click(button("再検出"));
  expect(button("追加")).toBeDisabled();
  expect(select()).toHaveValue("");
  expect(dialog().getByText(/映像入力が見つかりません/)).toBeVisible();
  await user.keyboard("{Escape}");
  expect(trigger).toHaveFocus();
});

it("後発の検出が重なっても古い成功・失敗を無視して最新の映像と音声を表示する", async () => {
  let finishVideo!: (targets: VideoCaptureTarget[]) => void;
  let failAudio!: (error: Error) => void;
  let finishAudio!: (targets: AudioCaptureTarget[]) => void;
  vi.mocked(state().api.listVideoTargets).mockReturnValueOnce(new Promise((r) => { finishVideo = r; }));
  vi.mocked(state().api.listAudioTargets)
    .mockReturnValueOnce(new Promise((_, reject) => { failAudio = reject; }))
    .mockReturnValueOnce(new Promise((r) => { finishAudio = r; }));
  const { user } = await open();
  let pending!: Promise<AudioCaptureTarget[] | undefined>;
  await act(async () => {
    pending = state().refreshAudioTargets();
    await state().refreshVideoTargets();
    finishVideo([]);
    failAudio(new Error("old"));
  });
  expect(list()).toHaveAttribute("aria-busy", "true");
  expect(dialog().queryByText(/検出に失敗/)).toBeNull();
  await act(async () => {
    finishAudio([audio]);
    await pending;
  });
  await user.click(dialog().getByRole("option", { name }));
  await user.selectOptions(select(), spec);
  expect(select()).toHaveValue(spec);
  expect(dialog().queryByText(/検出に失敗/)).toBeNull();
});

it("プロジェクト切替中に検出した映像と音声の一覧を反映する", async () => {
  const json = JSON.parse(await state().api.exportProjectJson());
  json.name = `${state().project.name} (imported)`;
  let finishVideo!: (targets: VideoCaptureTarget[]) => void;
  let finishAudio!: (targets: AudioCaptureTarget[]) => void;
  vi.mocked(state().api.listVideoTargets).mockReturnValueOnce(new Promise((r) => { finishVideo = r; }));
  vi.mocked(state().api.listAudioTargets).mockReturnValueOnce(new Promise((r) => { finishAudio = r; }));
  const videoRefresh = state().refreshVideoTargets();
  const audioRefresh = state().refreshAudioTargets();

  expect(await state().importJson(JSON.stringify(json))).toBeNull();
  expect(state().project.name).toBe(json.name);
  expect(state().pending).toMatchObject({ videoTargets: true, targets: true });

  finishVideo([card]);
  finishAudio([audio]);
  await Promise.all([videoRefresh, audioRefresh]);
  expect(state().videoTargets).toEqual([card]);
  expect(state().audioTargets).toEqual([audio]);
  expect(state().pending).toMatchObject({ videoTargets: false, targets: false });
});

it("映像の検出失敗から再検出し、音声が失敗しても映像を追加できる", async () => {
  vi.mocked(state().api.listVideoTargets).mockRejectedValueOnce(new Error());
  vi.mocked(state().api.listAudioTargets).mockRejectedValue(new Error());
  const { user } = await open();
  expect(dialog().getByText(/映像入力の検出に失敗/)).toBeVisible();
  await user.click(button("再検出"));
  expect(dialog().getByText(/音声入力の検出に失敗/)).toBeVisible();
  await user.click(dialog().getByRole("option", { name }));
  await user.click(button("追加"));
  expect(layers().at(-1)?.kind).toMatchObject({ device_id: video });
});

it("プロジェクト切替後に旧ピッカーから書き込まない", async () => {
  const { user } = await open();
  await user.click(dialog().getByRole("option", { name }));
  await user.selectOptions(select(), spec);
  const json = await state().api.exportProjectJson();
  await act(async () => { await state().importJson(json); });
  expect(screen.queryByRole("dialog")).toBeNull();
  expect(state().project.audio_sources.some((s) => s.device_spec === spec)).toBe(false);
});

it("Inspector で未検出の ID を保持し、再検出後に別のカメラに切り替える", async () => {
  const user = userEvent.setup();
  await state().addLayer("camera", card);
  vi.mocked(state().api.listVideoTargets).mockResolvedValueOnce([camera]);
  await state().refreshVideoTargets();
  render(<Inspector />);
  expect(screen.getByRole("textbox", { name: "ソース ID" })).toHaveValue(video);
  await user.click(screen.getByRole("button", { name: "再検出" }));
  const picker = screen.getByRole("combobox", { name: "ソース" });
  expect(picker).toHaveDisplayValue(name);
  await user.selectOptions(picker, camera.sourceSpec);
  expect(layers().at(-1)?.kind).toMatchObject({ device_id: camera.sourceSpec });
});

it("ピッカー表示中はネイティブプレビューを隠し、キャンセルで復帰する", async () => {
  const user = userEvent.setup();
  let stats: PreviewSurfaceStats;
  const layout = vi.fn(async (l: PreviewSurfaceLayout) => {
    stats = { generation: l.generation, presentedSeq: l.seq, mode: "native", fps: 60, reason: null, lastPresentAgeMs: 4 };
    return stats;
  });
  useStudio.setState({ api: { ...state().api, setPreviewSurfaceLayout: layout, getPreviewSurfaceStats: async () => stats } });
  vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockReturnValue(new DOMRect(0, 0, 320, 180));
  function Stage() {
    const ref = useRef<HTMLDivElement>(null);
    usePreviewSurface(ref);
    return <div ref={ref}><div data-surface-pane /></div>;
  }
  render(<><Stage /><LayerPanel /></>);
  await waitFor(() => expect(document.body).toHaveClass("native-preview"));
  await user.click(screen.getByRole("button", { name: "カメラ" }));
  expect(layout.mock.calls.at(-1)![0].visible).toBe(false);
  expect(document.body).not.toHaveClass("native-preview");
  await user.click(button("キャンセル"));
  await waitFor(() => expect(document.body).toHaveClass("native-preview"));
  expect(layout.mock.calls.at(-1)![0].visible).toBe(true);
});
