import { act, fireEvent, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, it, vi } from "vitest";
import { TopBar } from "../components/TopBar";
import { createBrowserApi } from "../lib/browserEngine";
import { resetStudio, useStudio } from "../store/studio";

const state = useStudio.getState;
const dialog = () => within(screen.getByRole("dialog", { name: "クイックセットアップ" }));
const button = (name: string) => dialog().getByRole("button", { name });

beforeEach(async () => {
  await resetStudio(createBrowserApi());
  await state().applyPreset("game_stream");
});

async function open() {
  const user = userEvent.setup();
  render(<TopBar />);
  expect(screen.queryByRole("dialog")).toBeNull();
  const opener = screen.getByRole("button", { name: "クイックセットアップ" });
  expect(opener).toHaveAttribute("aria-haspopup", "dialog");
  opener.focus();
  await user.keyboard("{Enter}");
  expect(dialog().getByRole("listitem", { current: "step" })).toHaveTextContent("配信スタイル");
  return { user, opener };
}

it("スタイルを適用し、診断結果を保存して入力を再検出する", async () => {
  const { api } = state();
  const diagnose = vi.spyOn(api, "diagnoseAndOptimizeOutput");
  const audio = vi.spyOn(api, "listAudioTargets");
  const video = vi.spyOn(api, "listVideoTargets");
  const { user, opener } = await open();
  expect(button("ゲーム配信")).toHaveAttribute("aria-pressed", "true");
  await user.click(button("技術解説"));
  await user.click(button("適用して次へ"));
  expect(state().project.name).toBe("Tech Presentation");
  expect(dialog().getByRole("listitem", { current: "step" })).toHaveTextContent("PC 診断");
  await user.click(button("PC スペックを診断"));
  expect(diagnose).toHaveBeenCalledWith("presentation");
  const result = await diagnose.mock.results[0]!.value;
  expect(dialog().getByText(result.summary)).toBeVisible();
  expect(dialog().getByText(/^エンコーダー/)).toBeVisible();
  await user.click(button("おすすめ設定を自動適用"));
  expect(dialog().getByText("おすすめ設定を適用しました。")).toBeVisible();
  expect((await api.getProject()).output).toEqual(result.recommended);
  await user.click(button("次へ"));
  expect(dialog().getByRole("region", { name: "エンジン基盤" })).toBeVisible();
  expect(dialog().getByText(/映像ソース.*音声ソース/)).toBeVisible();
  await user.click(button("再検出"));
  expect(audio).toHaveBeenCalledOnce();
  expect(video).toHaveBeenCalledOnce();
  await user.click(button("完了してスタジオへ"));
  expect(screen.queryByRole("dialog")).toBeNull();
  expect(opener).toHaveFocus();
});

it("出力中は確認だけを許可し、戻る・スキップで変更しない", async () => {
  await state().startReplayBuffer();
  const preset = vi.spyOn(state().api, "applyPreset");
  const save = vi.spyOn(state().api, "updateOutputConfig");
  const { user } = await open();
  expect(button("雑談・カメラ")).toBeDisabled();
  expect(dialog().getByText(/停止してください/)).toBeVisible();
  await user.click(button("次へ"));
  await user.click(button("PC スペックを診断"));
  expect(button("おすすめ設定を自動適用")).toBeDisabled();
  await user.click(button("戻る"));
  await user.click(button("スキップ"));
  expect(screen.queryByRole("dialog")).toBeNull();
  expect(preset).not.toHaveBeenCalled();
  expect(save).not.toHaveBeenCalled();
});

it("プリセット適用失敗後は選択を保持して再試行できる", async () => {
  vi.spyOn(state().api, "applyPreset").mockRejectedValueOnce(new Error("offline"));
  const { user } = await open();
  await user.click(button("雑談・カメラ"));
  await user.click(button("適用して次へ"));
  expect(dialog().getByRole("alert")).toHaveTextContent("もう一度");
  await user.click(button("適用して次へ"));
  expect(state().project.name).toBe("Talk Camera");
  await user.keyboard("{Escape}");
  expect(screen.queryByRole("dialog")).toBeNull();
});

it("再検出中は閉じる操作を抑止し、完了すると閉じられる", async () => {
  const { api } = state();
  const audioTargets = await api.listAudioTargets();
  let resolveDetection!: (targets: typeof audioTargets) => void;
  const detection = new Promise<typeof audioTargets>((resolve) => { resolveDetection = resolve; });
  vi.spyOn(api, "listAudioTargets").mockReturnValueOnce(detection);
  const { user } = await open();
  await user.click(button("次へ"));
  await user.click(button("次へ"));
  await user.click(button("再検出"));
  expect(button("完了してスタジオへ")).toBeDisabled();
  await user.keyboard("{Escape}");
  await user.click(button("閉じる"));
  const panel = screen.getByRole("dialog", { name: "クイックセットアップ" });
  fireEvent.pointerDown(panel.parentElement!);
  expect(panel).toBeVisible();
  await act(() => resolveDetection(audioTargets));
  expect(button("完了してスタジオへ")).toBeEnabled();
  await user.keyboard("{Escape}");
  expect(screen.queryByRole("dialog")).toBeNull();
});

it("出力状態やステップが変わっても同じステータス領域を更新する", async () => {
  const { user } = await open();
  const [restriction, deviceCount] = dialog().getAllByRole("status");
  expect(restriction).toBeEmptyDOMElement();
  expect(deviceCount).toBeEmptyDOMElement();
  await act(() => state().startReplayBuffer());
  expect(dialog().getByText(/停止してください/)).toBe(restriction);
  await act(() => state().stopReplayBuffer());
  expect(restriction).toBeEmptyDOMElement();
  await user.click(button("次へ"));
  await user.click(button("次へ"));
  expect(dialog().getByText(/映像ソース.*音声ソース/)).toBe(deviceCount);
});

it("独自プロジェクトの出力中も構成を変えずに自動診断へ進める", async () => {
  await state().startReplayBuffer();
  useStudio.setState({ project: { ...state().project, name: "特別番組" } });
  const diagnose = vi.spyOn(state().api, "diagnoseAndOptimizeOutput");
  const { user } = await open();
  expect(button("ゲーム配信")).toHaveAttribute("aria-pressed", "false");
  await user.click(button("次へ"));
  await user.click(button("PC スペックを診断"));
  expect(diagnose).toHaveBeenCalledWith("auto");
  expect(button("おすすめ設定を自動適用")).toBeDisabled();
  expect(state().project.name).toBe("特別番組");
});
