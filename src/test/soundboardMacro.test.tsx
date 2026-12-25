import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it, vi } from "vitest";
import { Cockpit } from "../components/Cockpit";
import { createBrowserApi } from "../lib/browserEngine";
import { resetStudio, useStudio } from "../store/studio";
import type { SoundPad } from "../lib/types";

const pad: SoundPad = {
  id: "p", name: "チャイム", kind: { type: "chime" }, gain_db: 22,
  routing: { monitor: true, stream: true, record: false },
};

it("round trips pads and runs all five steps on the selected slide in order", async () => {
  const api = createBrowserApi();
  await api.applyPreset("game_stream");
  const p = await api.upsertSoundPad(pad);
  expect(p.soundboard?.[0]?.gain_db).toBe(12);
  const slide = p.slides[1]!;
  const layer = slide.layers[0]!;
  const channel = p.audio_sources[0]!;
  await api.upsertStudioMacro({
    id: "m", name: "実行テスト",
    steps: [
      { type: "switch_slide", slide_id: slide.id },
      { type: "set_layer_visible", layer_id: layer.id, visible: !layer.transform.visible },
      { type: "delay", ms: 5 },
      { type: "set_audio_mute", channel_id: channel.id, muted: !channel.muted },
      { type: "play_sound", pad_id: pad.id },
    ],
  });
  const restored = createBrowserApi();
  await restored.importProjectJson(await api.exportProjectJson());
  const running = restored.runStudioMacro("m");
  expect((await restored.getAudioState())[0]?.muted).toBe(channel.muted);
  expect(await running).toBe(5);
  expect((await restored.getStudioMode()).selectedSlideId).toBe(slide.id);
  const result = await restored.getProject();
  expect(result.slides[1]!.layers[0]!.transform.visible).toBe(!layer.transform.visible);
  expect(result.audio_sources[0]!.muted).toBe(!channel.muted);
  await restored.removeSoundPad("p");
  await expect(restored.playSoundPad("p")).rejects.toContain("Unknown sound pad");
  await restored.removeStudioMacro("m");
  expect(JSON.parse(await restored.exportProjectJson())).not.toHaveProperty("macros");
});

it("plays a monitored Web Audio beep and respects monitor routing", async () => {
  const start = vi.fn();
  vi.stubGlobal("AudioContext", class {
    currentTime = 0;
    createOscillator() { return { frequency: {}, connect: vi.fn(), start, stop: vi.fn() }; }
    createGain() { return { gain: { exponentialRampToValueAtTime: vi.fn() }, connect: vi.fn() }; }
  });
  try {
    const api = createBrowserApi();
    await api.upsertSoundPad(pad);
    await api.playSoundPad("p");
    await api.upsertSoundPad({ ...pad, routing: { ...pad.routing, monitor: false } });
    await api.playSoundPad("p");
    expect(start).toHaveBeenCalledTimes(1);
  } finally {
    vi.unstubAllGlobals();
  }
});

it("adds the quick set, plays by keyboard, creates, runs and removes a macro in Cockpit", async () => {
  const user = userEvent.setup();
  const api = createBrowserApi();
  const play = vi.spyOn(api, "playSoundPad");
  await resetStudio(api);
  render(<Cockpit />);
  const button = (name: string | RegExp) => screen.getByRole("button", { name });
  await user.click(button("サウンド＆マクロ"));
  await user.click(button(/クイックセット/));
  await screen.findByRole("button", { name: "警告音 を再生" });
  expect(useStudio.getState().project.soundboard).toHaveLength(4);
  button("チャイム を再生").focus();
  await user.keyboard("{Enter}");
  expect(play).toHaveBeenCalledWith("pad-chime");
  const target = useStudio.getState().project.slides[1]!;
  await user.type(screen.getByLabelText("マクロ名"), "発表");
  await user.selectOptions(screen.getByLabelText("切替先スライド"), target.id);
  await user.selectOptions(screen.getByLabelText("効果音"), "pad-applause");
  await user.click(button("マクロを追加"));
  expect(useStudio.getState().project.macros?.[0]?.steps[1]).toEqual({ type: "play_sound", pad_id: "pad-applause" });
  await user.click(button("発表 を実行"));
  await waitFor(() => expect(useStudio.getState().currentSlideId).toBe(target.id));
  expect(screen.getByText(/発表 を実行しました/)).toBeVisible();
  await user.click(button("拍手 を削除"));
  expect(button("発表 を実行")).toBeDisabled();
  await user.click(button("発表 を削除"));
  expect(useStudio.getState().project.macros).toHaveLength(0);
});

it("shows intermediate macro changes and keeps pad triggers available during a delay", async () => {
  vi.useFakeTimers();
  try {
    const api = createBrowserApi();
    await resetStudio(api);
    const actions = useStudio.getState();
    await actions.upsertSoundPad(pad);
    const target = actions.project.slides[1]!;
    await actions.upsertStudioMacro({
      id: "delay", name: "待機", steps: [
        { type: "switch_slide", slide_id: target.id },
        { type: "delay", ms: 20000 },
        { type: "switch_slide", slide_id: actions.currentSlideId },
      ],
    });
    const running = actions.runStudioMacro("delay");
    await vi.advanceTimersByTimeAsync(150);
    expect(useStudio.getState().currentSlideId).toBe(target.id);
    await actions.playSoundPad(pad.id);
    await vi.advanceTimersByTimeAsync(9850);
    expect(await running).toBe(3);
    expect(useStudio.getState().currentSlideId).toBe(actions.currentSlideId);
  } finally {
    vi.useRealTimers();
  }
});
