import { act, fireEvent, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it, vi } from "vitest";
import { Cockpit } from "../components/Cockpit";
import { createBrowserApi } from "../lib/browserEngine";
import { parseProject, serializeProject } from "../lib/projectJson";
import { flushWrites, resetStudio, useStudio } from "../store/studio";
import fixture from "./fixtures/rust-core.json";

const parse = (privacy_guard: unknown) => parseProject(JSON.stringify({ privacy_guard })).privacy_guard!;

it("restores and omits default guard settings for legacy projects", () => {
  for (const preset of Object.values(fixture.presets)) {
    const project = parseProject(JSON.stringify(preset));
    expect(project.privacy_guard).toEqual({
      enabled: false, blur_notifications: true, blur_strength: 24,
      sensitive_window_keywords: ["1Password", "Bitwarden", ".env", "Keychain", "Stripe", "AWS"],
    });
    expect(JSON.parse(serializeProject(project))).toEqual(preset);
  }
});

it("applies Rust keyword and u8 bounds, preserving explicitly empty lists", () => {
  const words = ["  ", "\u0085", " A\nWS　", "😀".repeat(66), ...Array.from({ length: 40 }, (_, i) => String(i))];
  const config = parse({ sensitive_window_keywords: words, blur_strength: 255 });
  expect(config.blur_strength).toBe(48);
  expect(config.sensitive_window_keywords).toHaveLength(32);
  expect(config.sensitive_window_keywords.slice(0, 2)).toEqual(["AWS", "😀".repeat(64)]);
  expect(config.sensitive_window_keywords[31]).toBe("29");
  expect(parse({ sensitive_window_keywords: [], blur_strength: 0 })).toMatchObject({
    sensitive_window_keywords: [], blur_strength: 4,
  });
  for (const invalid of [null, { sensitive_window_keywords: [42] }, { blur_strength: 256 }, { blur_strength: 1.5 }]) {
    expect(() => parse(invalid)).toThrow();
  }
});

it("edits guard settings by keyboard and restores them after reopening the cockpit", async () => {
  const user = userEvent.setup();
  const api = createBrowserApi();
  await resetStudio(api);
  const view = render(<Cockpit />);
  const open = () => user.click(screen.getByRole("button", { name: "解説・AI ディレクター" }));
  await open();
  const toggle = screen.getByRole("checkbox", { name: "自動プライバシー保護" });
  expect(toggle).not.toBeChecked();
  toggle.focus();
  await user.keyboard(" ");
  await user.tab();
  const notifications = screen.getByRole("checkbox", { name: "通知をぼかす" });
  expect(notifications).toHaveFocus();
  expect(notifications).toBeChecked();
  await user.keyboard(" ");
  const keywords = screen.getByRole("textbox", { name: "機密ウィンドウキーワード" });
  await user.clear(keywords);
  await user.type(keywords, "Mail, ");
  expect(keywords).toHaveValue("Mail, ");
  await user.type(keywords, "Vault, ");
  await user.tab();
  expect(keywords).toHaveValue("Mail, Vault");
  const strength = screen.getByRole("slider", { name: "ぼかし強度" });
  expect(strength).toHaveFocus();
  expect(strength).toHaveAttribute("min", "4");
  expect(strength).toHaveAttribute("max", "48");
  fireEvent.change(strength, { target: { value: "41" } });
  const expected = { enabled: true, blur_notifications: false, sensitive_window_keywords: ["Mail", "Vault"], blur_strength: 41 };
  expect(useStudio.getState().project.privacy_guard).toEqual(expected);
  await act(async () => { await flushWrites(); });
  expect(parseProject(await api.exportProjectJson()).privacy_guard).toEqual(expected);
  view.unmount();
  await resetStudio(api);
  render(<Cockpit />);
  await open();
  expect(screen.getByRole("slider", { name: "ぼかし強度" })).toHaveValue("41");
  expect(screen.getByRole("checkbox", { name: "自動プライバシー保護" })).toBeChecked();
});

it("preserves guard edits across native-style imports and restores the last saved state on failure", async () => {
  const api = createBrowserApi();
  delete api.updateDirector;
  await resetStudio(api);
  const state = useStudio.getState;
  state().updatePrivacyGuard({ enabled: true, sensitive_window_keywords: [" Vault "] });
  state().updateSmartZoom({ scale: 3 });
  await flushWrites();
  const saved = (await api.getProject()).privacy_guard;
  expect(saved).toMatchObject({ enabled: true, sensitive_window_keywords: ["Vault"] });
  vi.spyOn(api, "importProjectJson").mockRejectedValueOnce("offline");
  state().updatePrivacyGuard({ enabled: false });
  await flushWrites();
  expect(state().project.privacy_guard).toEqual(saved);
  expect(state().toasts.at(-1)?.message).toContain("offline");
});
