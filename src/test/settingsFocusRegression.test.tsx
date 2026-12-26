import { act, fireEvent, render, screen, within } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import { SettingsModal } from "../components/SettingsModal";
import { createBrowserApi } from "../lib/browserEngine";
import { resetStudio, useStudio } from "../store/studio";

it("restores focus once when quality details close and respects a subsequent blur", async () => {
  const api = createBrowserApi();
  await resetStudio(api);
  render(<SettingsModal onClose={vi.fn()} />);
  fireEvent.click(screen.getByRole("button", { name: "出力" }));
  const stream = within(screen.getByRole("group", { name: "配信エンコード" }));
  const trigger = stream.getByRole("button", { name: "詳細画質・互換性設定" });
  fireEvent.click(trigger);
  const control = stream.getByLabelText("色メタデータ");
  control.focus();
  expect(control).toHaveFocus();

  // Dispatch only the click so the control still has focus when the handler runs.
  const focus = vi.spyOn(trigger, "focus");
  fireEvent.click(trigger);
  expect(trigger).toHaveAttribute("aria-expanded", "false");
  expect(trigger).toHaveFocus();
  expect(focus).toHaveBeenCalledTimes(1);
  expect(focus).toHaveBeenCalledWith({ preventScroll: true });

  trigger.blur();
  expect(document.activeElement).toBe(document.body);
  const capabilities = await api.getSystemCapabilities();
  act(() => useStudio.setState({ capabilities: { ...capabilities } }));
  expect(document.activeElement).toBe(document.body);
  expect(focus).toHaveBeenCalledTimes(1);
});
