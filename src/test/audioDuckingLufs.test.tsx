import { fireEvent, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it } from "vitest";
import { AudioMatrix } from "../components/AudioMatrix";
import { createBrowserApi } from "../lib/browserEngine";
import { parseProject, serializeProject } from "../lib/projectJson";
import { flushWrites, resetStudio, useStudio } from "../store/studio";

it("非マイクだけに自動ダッキングを表示し、減衰量を保存する", async () => {
  const api = createBrowserApi();
  await resetStudio(api);
  render(<AudioMatrix />);
  const panel = (mic: boolean) => {
    const source = useStudio.getState().project.audio_sources.find((s) => (s.kind === "microphone") === mic)!;
    const view = within(screen.getByRole("listitem", { name: source.name }));
    fireEvent.click(view.getByRole("button", { name: "詳細 DSP / 同期" }));
    return view;
  };
  const label = "マイク発言時に自動ダッキング";
  expect(panel(true).queryByLabelText(label)).toBeNull();
  const game = panel(false);
  const toggle = game.getByLabelText(label);
  expect(toggle).not.toBeChecked();
  toggle.focus();
  await userEvent.setup().keyboard(" ");
  const amount = game.getByLabelText("ダッキング減衰量");
  expect(amount).toHaveValue("-12");
  fireEvent.change(amount, { target: { value: "-20" } });
  await flushWrites();
  const saved = parseProject(serializeProject(await api.getProject()));
  expect(saved.audio_sources.find((s) => s.kind !== "microphone")).toMatchObject({
    ducking_enabled: true, ducking_amount_db: -20,
  });
  fireEvent.click(toggle);
  await flushWrites();
  expect(game.queryByLabelText("ダッキング減衰量")).toBeNull();
  expect((await api.getProject()).audio_sources.find((s) => s.kind !== "microphone")?.ducking_enabled).toBeUndefined();
});

it("配信中にラウドネス補正を切り替え、目標値を保存する", async () => {
  const api = createBrowserApi();
  await resetStudio(api);
  await api.startStreaming("rtmp://example.test/live/key");
  render(<AudioMatrix />);
  const toggle = screen.getByRole("checkbox", { name: /自動ラウドネス補正/ });
  const target = screen.getByLabelText("配信の目標ラウドネス");
  expect(target).toBeDisabled();
  fireEvent.click(toggle);
  expect(target).toHaveValue("-14");
  expect(target).toBeEnabled();
  fireEvent.change(target, { target: { value: "-16" } });
  await flushWrites();
  expect(parseProject(serializeProject(await api.getProject())).output.loudness_target_lufs).toBe(-16);
  fireEvent.click(toggle);
  await flushWrites();
  expect((await api.getProject()).output).not.toHaveProperty("loudness_target_lufs");
  await api.stopStreaming();
});

it("旧形式の既定値を省略し、範囲外の設定を丸める", () => {
  const project = (amount: number, threshold: number, target: number | null) => parseProject(JSON.stringify({
    audio_sources: [{ id: "a", name: "A", ducking_enabled: false, ducking_amount_db: amount, ducking_threshold_db: threshold }],
    output: { loudness_target_lufs: target },
  }));
  expect(serializeProject(project(-12, -32, null))).not.toMatch(/ducking_|loudness_target_lufs/);
  expect(project(-80, 0, -40).audio_sources[0]).toMatchObject({ ducking_amount_db: -30, ducking_threshold_db: -6 });
  expect(project(2, -90, 0).audio_sources[0]).toMatchObject({ ducking_amount_db: 0, ducking_threshold_db: -60 });
  expect(project(-80, 0, -40).output.loudness_target_lufs).toBe(-24);
  expect(project(2, -90, 0).output.loudness_target_lufs).toBe(-9);
});
