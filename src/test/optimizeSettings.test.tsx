import { render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, it, vi } from "vitest";
import { SettingsModal } from "../components/SettingsModal";
import { createBrowserApi } from "../lib/browserEngine";
import { parseOutput } from "../lib/projectJson";
import { createTauriApi } from "../lib/studioApi";
import { resetStudio, useStudio } from "../store/studio";

const button = (name: string) => screen.getByRole("button", { name });
const state = useStudio.getState;
beforeEach(async () => {
  localStorage.clear();
  await resetStudio(createBrowserApi());
});

it("診断と用途変更はプレビューだけを更新し、ワンクリックで出力と縦横キャンバスを保存する", async () => {
  const user = userEvent.setup();
  const { api, project } = state();
  const diagnose = vi.spyOn(api, "diagnoseAndOptimizeOutput");
  render(<SettingsModal onClose={vi.fn()} />);
  await user.selectOptions(screen.getByLabelText("録画形式"), "mkv");
  button("診断・最適化").focus();
  await user.keyboard("{Enter}");
  screen.getByLabelText("配信用途").focus();
  await user.tab();
  expect(button("PC スペックを診断")).toHaveFocus();
  await user.keyboard("{Enter}");
  expect(await screen.findByText(/性能ティア/)).toBeVisible();
  expect(screen.getByText("CPU / メモリ")).toBeVisible();
  expect(screen.getByText("HW エンコーダー")).toBeVisible();
  expect(diagnose).toHaveBeenCalledWith("auto");
  await user.selectOptions(screen.getByLabelText("配信用途"), "quality_4k");
  expect(await screen.findByText(/3840×2160 · 30 fps · 22000 kbps/)).toBeVisible();
  expect(diagnose).toHaveBeenLastCalledWith("quality_4k");
  expect((await api.getProject()).output).toEqual(project.output);
  await user.click(button("おすすめ設定を自動適用"));
  expect(await screen.findByText("おすすめ設定を適用しました。")).toBeVisible();
  const saved = await api.getProject();
  expect(saved.output).toMatchObject({ width: 3840, height: 2160, fps: 30, video_bitrate_kbps: 22000,
    record_format: project.output.record_format, replay_buffer_seconds: project.output.replay_buffer_seconds });
  expect(saved.dual_canvas.portrait).toMatchObject({ width: 2160, height: 3840, fps: 30 });
  await user.click(button("出力"));
  expect(screen.getByLabelText("録画形式")).toHaveValue("mkv");
});

it("録画中は診断だけ可能で、診断失敗後も再試行できる", async () => {
  await state().toggleRecording();
  vi.spyOn(state().api, "diagnoseAndOptimizeOutput").mockRejectedValueOnce(new Error("offline"));
  const user = userEvent.setup();
  render(<SettingsModal onClose={vi.fn()} />);
  await user.click(button("診断・最適化"));
  await user.click(button("PC スペックを診断"));
  expect(await screen.findByRole("alert")).toHaveTextContent("offline");
  await user.click(button("PC スペックを診断"));
  expect(await screen.findByRole("button", { name: "おすすめ設定を自動適用" })).toBeDisabled();
});

it("14 種すべてに日本語説明があり、選択した説明を欄外にも表示する", async () => {
  const user = userEvent.setup();
  render(<SettingsModal onClose={vi.fn()} />);
  const field = screen.getByLabelText("エンコーダープリセット");
  const options = within(field).getAllByRole("option") as HTMLOptionElement[];
  expect(options.map((o) => o.value)).toEqual([
    "realtime_ultra", "ultrafast", "superfast", "low_latency", "veryfast", "faster", "balanced_stream",
    "fast", "medium", "high_quality", "slow", "slower", "veryslow", "archive_master",
  ]);
  for (const option of options) {
    expect(option.text).toMatch(/[一-龠]/);
    expect(parseOutput({ encoder_preset: option.value.toUpperCase() }).encoder_preset).toBe(option.value);
  }
  await user.selectOptions(field, "low_latency");
  expect(field).toHaveAccessibleDescription(/低負荷・低遅延（対戦ゲーム向け）/);
  await user.selectOptions(field, "high_quality");
  expect(field).toHaveAccessibleDescription(/高負荷・高画質（2K\/4K・文字くっきり）/);
});

it.each([[2560, 1440, "2K WQHD", 8000], [3840, 2160, "4K UHD", 15000]] as const)(
  "%i×%i を選択して保存し、低ビットレートの警告を確認する", async (width, height, label, minimum) => {
    const user = userEvent.setup();
    render(<SettingsModal onClose={vi.fn()} />);
    await user.click(button("映像"));
    await user.selectOptions(screen.getByLabelText("キャンバス解像度"), `${label} (${width}×${height})`);
    await user.click(button("設定を保存"));
    expect(state().project.output).toMatchObject({ width, height });
    const report = await state().api.runPreflightCheck();
    expect(report.checks.find((c) => c.id === "bitrate_fps")).toMatchObject({
      severity: "warn", hint: expect.stringContaining(String(minimum)),
    });
  },
);

it("Tauri に用途名をそのまま渡す", async () => {
  const invoke = vi.fn();
  const api = createTauriApi(invoke);
  await api.diagnoseAndOptimizeOutput("quality_2k");
  expect(invoke).toHaveBeenCalledWith("diagnose_and_optimize_output", { goal: "quality_2k" });
});
