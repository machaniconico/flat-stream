import { act, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it, vi } from "vitest";
import { Cockpit } from "../components/Cockpit";
import { createBrowserApi } from "../lib/browserEngine";
import { resetStudio, useStudio } from "../store/studio";

it("controls monitoring, hides sensitive titles and clears protection on a normal window", async () => {
  const user = userEvent.setup();
  await resetStudio(createBrowserApi());
  render(<Cockpit />);
  await user.click(screen.getByRole("button", { name: "解説・AI ディレクター" }));
  const panel = within(screen.getByRole("region", { name: "OS 監視" }));
  expect(panel.getByText("停止中")).toBeVisible();
  await user.click(panel.getByRole("button", { name: "OS 監視を開始" }));
  expect(panel.getByText("監視中")).toBeVisible();
  expect(panel.getByRole("status")).toHaveTextContent("非対応");
  await user.click(screen.getByRole("checkbox", { name: "自動プライバシー保護" }));
  const { simulateOsEvent } = useStudio.getState();
  await act(() => simulateOsEvent({ foregroundTitle: "aWs — private account sk-secret" }));
  expect(panel.getByText("保護発動中")).toBeVisible();
  expect(screen.getByRole("alert")).toHaveTextContent("AWS");
  expect(document.body.textContent).not.toMatch(/private account|sk-secret/);
  expect(useStudio.getState().osMonitorStatus?.activeWindowLabel).toBe("[保護対象ウィンドウ]");
  await act(() => simulateOsEvent({ foregroundTitle: "Editor ghp_secret" }));
  expect(panel.queryByText("保護発動中")).toBeNull();
  const title = panel.getByText("Editor [REDACTED]");
  expect(title).toBeVisible();
  expect(title.closest('[role="status"], [aria-live]')).toBeNull();
  expect(document.body.textContent).not.toContain("ghp_secret");
  await user.click(panel.getByRole("button", { name: "OS 監視を停止" }));
  expect(panel.getByText("停止中")).toBeVisible();
  expect(useStudio.getState().osMonitorStatus?.activeWindowLabel).toBeNull();
});

it("automatically starts monitoring when privacy guard is enabled", async () => {
  const user = userEvent.setup();
  const api = createBrowserApi();
  const start = vi.spyOn(api, "startOsMonitor");
  await resetStudio(api);
  render(<Cockpit />);
  await user.click(screen.getByRole("button", { name: "解説・AI ディレクター" }));
  expect(start).not.toHaveBeenCalled();
  await user.click(screen.getByRole("checkbox", { name: "自動プライバシー保護" }));
  await waitFor(() => expect(useStudio.getState().osMonitorStatus?.running).toBe(true));
  expect(start).toHaveBeenCalledTimes(1);
  expect((await api.getProject()).privacy_guard?.enabled).toBe(true);
});

it.each(["init", "importJson"] as const)("automatically starts monitoring for a protected project via %s", async (entry) => {
  const api = createBrowserApi();
  const project = await api.getProject();
  const json = JSON.stringify({ ...project, privacy_guard: { ...project.privacy_guard, enabled: true } });
  const start = vi.spyOn(api, "startOsMonitor");
  if (entry === "init") {
    await api.importProjectJson(json);
    await resetStudio(api);
  } else {
    await resetStudio(api);
    expect(start).not.toHaveBeenCalled();
    expect(await useStudio.getState().importJson(json)).toBeNull();
  }
  expect(useStudio.getState().osMonitorStatus?.running).toBe(true);
  expect(start).toHaveBeenCalledTimes(1);
  expect(await useStudio.getState().importJson(json)).toBeNull();
  expect(start).toHaveBeenCalledTimes(1);
});

it("labels notification blur as a saved setting with no implementation", async () => {
  const user = userEvent.setup();
  await resetStudio(createBrowserApi());
  render(<Cockpit />);
  await user.click(screen.getByRole("button", { name: "解説・AI ディレクター" }));
  const note = "（未対応: 現在は設定の保存のみ。OS 通知トーストの個別ぼかしは今後対応予定）";
  expect(screen.getByText(note)).toBeVisible();
  expect(screen.getByRole("checkbox", { name: "通知をぼかす" })).toHaveAccessibleDescription(note);
});

it("keeps the privacy warning and active mask alert visible with Director collapsed", async () => {
  const api = createBrowserApi();
  const project = await api.getProject();
  await api.importProjectJson(JSON.stringify({ ...project, privacy_guard: { ...project.privacy_guard, enabled: true } }));
  await resetStudio(api);
  render(<Cockpit />);
  expect(screen.getByRole("button", { name: "解説・AI ディレクター" })).toHaveAttribute("aria-expanded", "false");
  const warning = screen.getByText(/この環境では OS 監視の自動検出に対応していません。/);
  expect(warning).toBeVisible();
  expect(warning).toHaveAttribute("role", "status");
  expect(warning).toHaveTextContent("自動ぼかしは無効です。");
  expect(screen.queryByRole("alert")).toBeNull();
  await act(() => useStudio.getState().simulateOsEvent({ foregroundTitle: "AWS console" }));
  expect(screen.getByRole("alert")).toHaveTextContent("自動プライバシー保護が発動中（キーワード: AWS）");
  expect(screen.getByRole("alert")).toBeVisible();
  expect(screen.queryByText(/この環境では OS 監視の自動検出に対応していません。/)).toBeNull();
});

it("smooths a click, ignores held input, then returns to manual zoom", async () => {
  let now = 100;
  await resetStudio(createBrowserApi({ now: () => now }));
  const state = useStudio.getState;
  state().updateSmartZoom({ enabled: true });
  await state().startOsMonitor();
  await state().simulateOsEvent({ leftButtonDown: true, cursorNorm: [2, -1] });
  expect(state().osMonitorStatus?.smartZoomActive).toBe(true);
  const [x, y] = state().osMonitorStatus!.smartZoomFocus!;
  expect(x).toBeGreaterThan(0.5);
  expect(x).toBeLessThan(1);
  expect(y).toBeLessThan(0.5);
  now += 3400;
  await state().simulateOsEvent({ leftButtonDown: true, cursorNorm: [0, 1] });
  expect(state().osMonitorStatus!.smartZoomFocus![0]).toBeCloseTo(1);
  now += 1200;
  await state().getOsMonitorStatus();
  expect(state().osMonitorStatus).toMatchObject({ smartZoomActive: false, smartZoomFocus: null });
  await state().stopOsMonitor();
});
