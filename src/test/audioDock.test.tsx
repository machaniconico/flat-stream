import { act, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import App from "../App";
import { createBrowserApi } from "../lib/browserEngine";
import { flushWrites, resetStudio, useStudio } from "../store/studio";

const mixer = () => within(screen.getByRole("region", { name: "音声ミキサー" }));

afterEach(() => vi.useRealTimers());

it("初期画面で全ソースを表示し、メーターをすぐに取得して 100 ms ごとに更新する", async () => {
  const api = createBrowserApi();
  await resetStudio(api);
  const sources = useStudio.getState().project.audio_sources;
  const mic = sources.find((source) => source.kind === "microphone")!;
  const reading = { rms_db: -30, peak_db: -18 };
  const first = { sources: { [mic.id]: reading }, monitor: reading, stream: reading, record: reading };
  const poll = vi.spyOn(api, "pollAudioMeters")
    .mockResolvedValueOnce(first)
    .mockResolvedValue({
      ...first,
      sources: { [mic.id]: { rms_db: -20, peak_db: -9 } },
    });

  vi.useFakeTimers();
  await act(async () => { render(<App />); });

  expect(screen.getByRole("tab", { name: "インスペクタ" })).toHaveAttribute("aria-selected", "true");
  expect(mixer().getAllByRole("listitem")).toHaveLength(sources.length);
  for (const source of sources) {
    expect(mixer().getByTitle(source.name)).toHaveTextContent(source.name);
    expect(mixer().getByRole("meter", { name: `ミキサー: ${source.name} のレベル` })).toBeInTheDocument();
  }
  const meter = mixer().getByRole("meter", { name: `ミキサー: ${mic.name} のレベル` });
  expect(poll).toHaveBeenCalledTimes(1);
  expect(meter).toHaveAttribute("aria-valuenow", "-18");

  await act(async () => { await vi.advanceTimersByTimeAsync(100); });
  expect(poll).toHaveBeenCalledTimes(2);
  expect(meter).toHaveAttribute("aria-valuenow", "-9");
});

it("ミュートと音量を保存し、フェーダーのダブルクリックで 0 dB に戻す", async () => {
  const api = createBrowserApi();
  await resetStudio(api);
  render(<App />);

  const mute = mixer().getByRole("button", { name: "ミキサー: Microphone をミュート" });
  const fader = mixer().getByRole("slider", { name: "ミキサー: Microphone の音量" });
  const savedMic = async () => (await api.getAudioState()).find((source) => source.kind === "microphone");
  expect(mute).toHaveAttribute("aria-pressed", "false");
  expect(fader).toHaveAttribute("min", "-60");
  expect(fader).toHaveAttribute("max", "12");
  expect(fader).toHaveAttribute("step", "0.5");

  fireEvent.click(mute);
  fireEvent.change(fader, { target: { value: "-12.5" } });
  expect(mute).toHaveAttribute("aria-pressed", "true");
  expect(fader).toHaveValue("-12.5");
  expect(mixer().getByText("-12.5 dB")).toBeVisible();
  await act(flushWrites);
  expect(await savedMic()).toMatchObject({ muted: true, gain_db: -12.5 });

  fireEvent.doubleClick(fader);
  fireEvent.click(mute);
  expect(fader).toHaveValue("0");
  expect(fader).toHaveAttribute("aria-valuetext", "0.0 dB");
  expect(mute).toHaveAttribute("aria-pressed", "false");
  await act(flushWrites);
  expect(await savedMic()).toMatchObject({ muted: false, gain_db: 0 });
});

it("詳細ボタンで音声タブを開き、両方の操作を名前で区別できる", async () => {
  await resetStudio(createBrowserApi());
  render(<App />);

  const details = mixer().getByRole("button", { name: "詳細" });
  expect(details).toHaveAttribute("aria-pressed", "false");
  fireEvent.click(details);

  expect(screen.getByRole("tab", { name: "音声" })).toHaveAttribute("aria-selected", "true");
  expect(details).toHaveAttribute("aria-pressed", "true");
  for (const prefix of ["", "ミキサー: "]) {
    expect(screen.getByRole("meter", { name: `${prefix}Microphone のレベル` })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: `${prefix}Microphone をミュート` })).toBeInTheDocument();
    expect(screen.getByRole("slider", { name: `${prefix}Microphone の音量` })).toBeInTheDocument();
  }
});

it("ソースが空のときは案内を表示し、音声設定を開ける", async () => {
  const api = createBrowserApi();
  for (const source of await api.getAudioState()) await api.removeAudioSource(source.id);
  await resetStudio(api);
  const poll = vi.spyOn(api, "pollAudioMeters");
  render(<App />);

  expect(mixer().getByText("音声ソースがありません。")).toBeVisible();
  expect(mixer().queryByRole("meter")).not.toBeInTheDocument();
  expect(poll).not.toHaveBeenCalled();
  await act(async () => {
    fireEvent.click(mixer().getByRole("button", { name: "音声設定を開く" }));
  });
  expect(screen.getByRole("tab", { name: "音声" })).toHaveAttribute("aria-selected", "true");
  expect(poll).toHaveBeenCalled();
});
