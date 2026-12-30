import { fireEvent, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it, vi } from "vitest";
import { StreamModal } from "../components/Modals";
import { createBrowserApi } from "../lib/browserEngine";
import { resetStudio, useStudio } from "../store/studio";

it("submits the visible YouTube frame rate after selecting 24 fps on SRT", async () => {
  const api = createBrowserApi();
  const { output } = await api.getProject();
  await api.updateOutputConfig({ ...output, fps: 60 });
  await resetStudio(api);
  const launch = vi.spyOn(useStudio.getState(), "startStreaming").mockResolvedValue(null);
  const user = userEvent.setup();
  render(<StreamModal onClose={vi.fn()} />);

  await user.click(screen.getByRole("button", { name: "SRT" }));
  const fps = screen.getByLabelText<HTMLSelectElement>("フレームレート");
  await user.selectOptions(fps, "24");
  expect(fps).toHaveValue("24");
  await user.click(screen.getByRole("button", { name: "YouTube" }));
  const visibleFps = Number(fps.value);
  expect([30, 60]).toContain(visibleFps);
  fireEvent.change(screen.getByLabelText(/ストリームキー/), { target: { value: "test-key" } });
  await user.click(screen.getByRole("button", { name: "配信を開始する" }));
  expect(launch).toHaveBeenCalledWith(expect.any(String), expect.objectContaining({ fps: visibleFps }));
});

it("announces the connecting status while the SRT submit button is disabled", async () => {
  await resetStudio(createBrowserApi());
  useStudio.setState(({ pending }) => ({ pending: { ...pending, streaming: true } }));
  render(<StreamModal onClose={vi.fn()} />);
  fireEvent.click(screen.getByRole("button", { name: "SRT" }));
  const submit = screen.getByRole("button", { name: "配信を開始する" });
  expect(submit).toBeDisabled();
  expect(submit).toHaveAccessibleDescription("接続中...");
  expect(screen.getByRole("status")).toHaveTextContent("接続中...");
});
