import { fireEvent, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, it, vi } from "vitest";
import { AudioMatrix } from "../components/AudioMatrix";
import { Cockpit } from "../components/Cockpit";
import { PreflightModal } from "../components/PreflightModal";
import { SettingsModal } from "../components/SettingsModal";
import { StatusBar } from "../components/StatusBar";
import { createBrowserApi } from "../lib/browserEngine";
import { createTauriApi } from "../lib/studioApi";
import type { RendererStatus } from "../lib/types";
import { resetStudio, useStudio } from "../store/studio";

const state = useStudio.getState;
const gpu: RendererStatus = {
  preference: "gpu", backend: "wgpu", adapterName: "Studio GPU", adapterBackend: "vulkan",
  deviceType: "discrete", fallbackReason: null, gpuErrorCount: 0,
};

beforeEach(async () => {
  await resetStudio(createBrowserApi());
});

it("Tauri にレンダラーの希望を渡し、実際の稼働状態を返す", async () => {
  const invoke = vi.fn().mockResolvedValue(gpu);
  expect(await createTauriApi(invoke).selectRendererBackend!("gpu")).toEqual(gpu);
  expect(invoke).toHaveBeenCalledWith("select_renderer_backend", { preference: "gpu" });
});

it("ブラウザは CPU にフォールバックし、リプレイ中は変更を拒否する", async () => {
  const { api } = state();
  const result = await api.selectRendererBackend!("gpu");
  expect(result).toMatchObject({ backend: "software", fallbackReason: expect.stringContaining("デモ") });
  await api.startReplayBuffer();
  await expect(api.selectRendererBackend!("software")).rejects.toBeDefined();
  expect((await api.getSystemCapabilities()).renderer).toEqual(result);
});

it("映像設定の切替で稼働状態とバッジを更新し、失敗時は直前の選択を維持する", async () => {
  const user = userEvent.setup();
  const select = vi.spyOn(state().api, "selectRendererBackend").mockResolvedValueOnce(gpu)
    .mockRejectedValueOnce(new Error("変更不可"));
  render(<><StatusBar /><SettingsModal onClose={vi.fn()} /></>);
  expect(screen.getByText("CPU")).toHaveAttribute("title", expect.stringContaining("デモ"));
  await user.click(screen.getByRole("button", { name: "映像" }));
  const selector = screen.getByLabelText("レンダラーバックエンド");
  await user.selectOptions(selector, "gpu");
  expect(select).toHaveBeenCalledWith("gpu");
  expect(screen.getByText("GPU")).toHaveAttribute("title", "Studio GPU");
  expect(screen.getByText(/Studio GPU/)).toBeVisible();
  expect(state().toasts.at(-1)?.tone).toBe("success");
  await user.selectOptions(selector, "software");
  expect(selector).toHaveValue("gpu");
  expect(state().capabilities?.renderer).toEqual(gpu);
  expect(state().toasts.at(-1)).toMatchObject({ tone: "error", message: expect.stringContaining("変更不可") });
  expect(selector).toBeEnabled();
});

it("出力中は映像設定とストアの両方で切替を止める", async () => {
  const select = vi.spyOn(state().api, "selectRendererBackend");
  await state().startReplayBuffer();
  render(<SettingsModal onClose={vi.fn()} />);
  fireEvent.click(screen.getByRole("button", { name: "映像" }));
  expect(screen.getByLabelText("レンダラーバックエンド")).toBeDisabled();
  expect(screen.getByLabelText("レンダラーバックエンド")).toHaveAccessibleDescription(/停止してください/);
  await state().selectRendererBackend("gpu");
  expect(select).not.toHaveBeenCalled();
});

it("エンジンの応答に希望がなければ送信した希望を保持する", async () => {
  const { preference, ...renderer } = gpu;
  const invoke = vi.fn().mockResolvedValue(renderer);
  vi.spyOn(state().api, "selectRendererBackend")
    .mockImplementation(createTauriApi(invoke).selectRendererBackend!);
  await state().selectRendererBackend(preference);
  expect(state().rendererPreference).toBe(preference);
  expect(state().capabilities?.renderer).toEqual(renderer);
});

it("設定と配信前診断で基盤の可否を共有し、診断は6項目のまま", async () => {
  useStudio.setState({ capabilities: { ...state().capabilities!, renderer: gpu } });
  const view = render(<SettingsModal onClose={vi.fn()} />);
  fireEvent.click(screen.getByRole("button", { name: "診断・最適化" }));
  const summary = () => within(screen.getByRole("region", { name: "エンジン基盤" }));
  expect(summary().getByText("稼働中")).toBeVisible();
  expect(summary().getAllByText(/デスクトップ版/)).toHaveLength(2);
  view.unmount();
  render(<PreflightModal onClose={vi.fn()} />);
  expect(summary().getByText("GPU 合成")).toBeVisible();
  expect(summary().getAllByText("利用不可")).toHaveLength(2);
  expect(summary().getAllByText(/デスクトップ版/)).toHaveLength(2);
  expect(await screen.findAllByRole("listitem")).toHaveLength(6);
});

it.each(["pipewire:42", "wasapi:42"])("%s の分離可否と AI ノイズ抑制を表示する", (spec) => {
  const { project, capabilities } = state();
  const source = { ...project.audio_sources[0]!, kind: "application" as const, device_spec: spec };
  useStudio.setState({ project: { ...project, audio_sources: [source] }, capabilities: {
    ...capabilities!, nativeAudio: { ...capabilities!.nativeAudio!, available: true, perApp: true },
  } });
  const view = render(<AudioMatrix />);
  expect(screen.getByText("アプリ別音声分離（ネイティブ）")).toBeVisible();
  expect(screen.getByText(spec.startsWith("wasapi:")
    ? "フォールバック時は PC 全体の再生音が入るか、利用できない環境では無音になります。"
    : "フォールバック時は PC 全体の再生音が入ります。")).toBeVisible();
  fireEvent.click(screen.getByRole("button", { name: "詳細 DSP / 同期" }));
  expect(screen.getByRole("slider", { name: "AI ノイズ抑制" })).toBeVisible();
  view.unmount();
  useStudio.setState({ capabilities });
  render(<AudioMatrix />);
  if (spec.startsWith("wasapi:")) {
    expect(screen.getByText("この環境ではアプリ別に分離できません。PC 全体の再生音が入るか、利用できない環境では無音になります。")).toBeVisible();
  } else {
    expect(screen.getByText(/このアプリだけではなく/)).toBeVisible();
  }
});

it("コックピットを絞り込んでも字幕の下書きを保持する", async () => {
  const user = userEvent.setup();
  render(<Cockpit />);
  const filters = within(screen.getByRole("group", { name: "コックピットの絞り込み" }));
  const select = (name: string) => user.click(filters.getByRole("button", { name }));
  const visible = () => ["コメント", "AI字幕", "配信トピック", "サウンド＆マクロ", "ハイライト"]
    .filter((name) => screen.queryByRole("region", { name }));
  expect(visible()).toHaveLength(5);
  await select("配信・字幕");
  expect(visible()).toEqual(["コメント", "AI字幕", "配信トピック"]);
  await user.type(screen.getByLabelText("原文"), "下書き");
  await select("演出・クリップ");
  expect(visible()).toEqual(["サウンド＆マクロ", "ハイライト"]);
  expect(screen.queryByRole("button", { name: "ゲストを招待" })).toBeNull();
  await select("コラボ・保護");
  expect(visible()).toEqual([]);
  expect(screen.getByRole("button", { name: "ゲストを招待" })).toBeVisible();
  expect(screen.getByText("解説・AI ディレクター")).toBeVisible();
  await select("すべて");
  expect(screen.getByLabelText("原文")).toHaveValue("下書き");
});

it("起動時に CPU 稼働中でも GPU の希望を反映する", async () => {
  const api = createBrowserApi();
  await api.selectRendererBackend!("gpu");
  await resetStudio(api);
  render(<SettingsModal onClose={vi.fn()} />);
  fireEvent.click(screen.getByRole("button", { name: "映像" }));
  expect(screen.getByLabelText("レンダラーバックエンド")).toHaveValue("gpu");
  expect(screen.getByText("CPU (software)")).toBeVisible();
});

it("GPU を選んで CPU に切り替わった理由を info で通知する", async () => {
  await state().selectRendererBackend("gpu");
  expect(state().toasts.at(-1)).toMatchObject({ tone: "info", message: expect.stringMatching(/CPU.*デモ/) });
  render(<PreflightModal onClose={vi.fn()} />);
  expect(within(screen.getByRole("region", { name: "エンジン基盤" })).getByText(/デモ/)).toBeVisible();
  await screen.findAllByRole("listitem");
});

it("PulseAudio のアプリ入力では PC 全体の再生音について警告する", () => {
  const { project } = state();
  const source = { ...project.audio_sources[0]!, kind: "application" as const, device_spec: "pulse:sink-input:42" };
  useStudio.setState({ project: { ...project, audio_sources: [source] } });
  render(<AudioMatrix />);
  expect(screen.getByText(/PC 全体の再生音が入ります/)).toBeVisible();
});
