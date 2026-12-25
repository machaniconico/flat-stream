import { fireEvent, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it, vi } from "vitest";
import { PreflightModal } from "../components/PreflightModal";
import { TopBar } from "../components/TopBar";
import { createBrowserApi } from "../lib/browserEngine";
import { createTauriApi } from "../lib/studioApi";
import type { PreflightReport } from "../lib/types";
import { resetStudio } from "../store/studio";

const check = (report: PreflightReport, id: string) => report.checks.find((item) => item.id === id);

it("diagnoses all six items in a fresh browser project", async () => {
  const api = createBrowserApi();
  const report = await api.runPreflightCheck();
  expect(report).toMatchObject({ overall: "fail", passCount: 2, warnCount: 3, failCount: 1 });
  expect(report.checks.map(({ id, severity }) => [id, severity])).toEqual([
    ["ffmpeg", "fail"], ["encoder", "warn"], ["stream_url", "warn"],
    ["audio_stream_bus", "pass"], ["active_scene", "warn"], ["bitrate_fps", "pass"],
  ]);
  expect(check(report, "stream_url")?.detail).toBe("配信先URL未設定");
});

it("uses the saved URL for blank input and keeps supplied credentials out of reports", async () => {
  const api = createBrowserApi();
  const { output } = await api.getProject();
  await api.updateOutputConfig({ ...output, rtmp_url: "rtmps://example.test/live/saved-secret" });
  for (const [input, severity] of [
    [undefined, "pass"],
    ["  ", "pass"],
    ["rtmp://example.test/live/override-secret", "warn"],
    ["srt://[::1]:9000?passphrase=override-secret", "pass"],
    ["rtmp://example.test:override-secret/live", "fail"],
  ] as const) {
    const report = await api.runPreflightCheck(input);
    expect(check(report, "stream_url")?.severity).toBe(severity);
    expect(JSON.stringify(report)).not.toMatch(/saved-secret|override-secret/);
  }
});

it("reports muted or unrouted audio, hidden layers on the selected slide, and output limits", async () => {
  const api = createBrowserApi();
  const { audio_sources, output, slides } = await api.applyPreset("game_stream");
  for (const [index, source] of audio_sources.entries()) {
    await api.updateAudioSource({
      ...source,
      muted: index === 0,
      buses: { ...source.buses, stream: index === 0 },
    });
  }
  const target = slides[1]!;
  target.layers = target.layers.map((layer) => ({ ...layer, transform: { ...layer.transform, visible: false } }));
  await api.replaceSlides(slides, target.id);
  await api.updateOutputConfig({ ...output, fps: 121, video_bitrate_kbps: 499 });
  const report = await api.runPreflightCheck();
  for (const id of ["audio_stream_bus", "active_scene", "bitrate_fps"]) {
    expect(check(report, id)?.severity).toBe("warn");
  }
  await api.updateOutputConfig({ ...output, fps: 120, video_bitrate_kbps: 500 });
  expect(check(await api.runPreflightCheck(), "bitrate_fps")?.severity).toBe("pass");
});

it("sends the optional URL using the Tauri command's camelCase argument", async () => {
  const report = await createBrowserApi().runPreflightCheck();
  const invoke = vi.fn();
  const api = createTauriApi(async <T,>(command: string, args?: Record<string, unknown>) => {
    invoke(command, args);
    return report as T;
  });
  await expect(api.runPreflightCheck()).resolves.toEqual(report);
  await api.runPreflightCheck("srt://example.test:9000");
  expect(invoke).toHaveBeenNthCalledWith(1, "run_preflight_check", { streamUrl: null });
  expect(invoke).toHaveBeenNthCalledWith(2, "run_preflight_check", { streamUrl: "srt://example.test:9000" });
});

it("opens from project actions, diagnoses automatically and restores focus on Escape", async () => {
  const user = userEvent.setup();
  await resetStudio(createBrowserApi());
  render(<TopBar />);
  const trigger = within(screen.getByRole("group", { name: "プロジェクト操作" }))
    .getByRole("button", { name: "配信前診断" });
  expect(trigger).toHaveAttribute("title", "配信前診断");
  trigger.focus();
  await user.keyboard("{Enter}");
  const dialog = within(screen.getByRole("dialog", { name: "配信前診断" }));
  expect(await dialog.findByText("総合判定")).toBeVisible();
  for (const summary of ["合格 2", "要確認 3", "要対応 1"]) {
    expect(dialog.getByRole("status")).toHaveTextContent(summary);
  }
  expect(dialog.getAllByRole("listitem")).toHaveLength(6);
  expect(dialog.getByText("配信先の URL を入力して再診断してください")).toBeVisible();
  await user.keyboard("{Escape}");
  expect(screen.queryByRole("dialog")).toBeNull();
  expect(trigger).toHaveFocus();
});

it("loads the saved URL, recovers from a failed run, and reruns with the edited URL", async () => {
  const api = createBrowserApi();
  const { output } = await api.getProject();
  const saved = "rtmps://example.test/live/saved-secret";
  await api.updateOutputConfig({ ...output, rtmp_url: saved });
  await resetStudio(api);
  const run = vi.spyOn(api, "runPreflightCheck").mockRejectedValueOnce("saved-secret");
  render(<PreflightModal onClose={vi.fn()} />);
  const input = screen.getByLabelText("配信先 URL （任意）");
  expect(input).toHaveValue(saved);
  expect(input).toHaveAttribute("type", "password");
  expect(screen.getByRole("status")).toHaveTextContent("診断中");
  expect(await screen.findByText("診断を実行できませんでした。再診断してください。")).toBeVisible();
  expect(screen.getByRole("status")).not.toHaveTextContent("saved-secret");
  const edited = "rtmp://example.test/live/override-secret";
  fireEvent.change(input, { target: { value: "https://example.test/override-secret" } });
  fireEvent.click(screen.getByRole("button", { name: "再診断" }));
  expect(await screen.findByText("配信先 URL の形式が無効です")).toBeVisible();
  expect(input).toHaveAccessibleDescription("配信先 URL の形式が無効です");
  fireEvent.change(input, { target: { value: edited } });
  fireEvent.click(screen.getByRole("button", { name: "再診断" }));
  expect(await screen.findByText("RTMP は平文で送信します")).toBeVisible();
  expect(input).not.toHaveAttribute("aria-invalid");
  expect(run.mock.calls).toEqual([[saved], ["https://example.test/override-secret"], [edited]]);
  expect(screen.getByRole("list", { name: "診断項目" })).not.toHaveTextContent(/saved-secret|override-secret/);
  expect((await api.getProject()).output.rtmp_url).toBe(saved);
});
