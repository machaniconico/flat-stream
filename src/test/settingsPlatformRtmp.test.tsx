import { useState } from "react";
import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, it, vi } from "vitest";
import { MultiStreamForm } from "../components/MultiStreamForm";
import { PreflightModal } from "../components/PreflightModal";
import { SettingsModal } from "../components/SettingsModal";
import { createBrowserApi } from "../lib/browserEngine";
import type { OutputConfig } from "../lib/types";
import { resetStudio, useStudio } from "../store/studio";

const state = useStudio.getState;
const stream = () => within(screen.getByRole("group", { name: "配信エンコード" }));
const record = () => within(screen.getByRole("group", { name: "録画エンコード" }));
const button = (name: string | RegExp) => screen.getByRole("button", { name });
const save = () => button("設定を保存");
const enhanced = () => stream().getByRole("checkbox", { name: "Enhanced RTMP" });
const dynamic = () => stream().getByRole("checkbox", { name: "動的ビットレート" });
const floorLabel = "最低映像ビットレート (kbps)";
const floor = () => stream().getByLabelText(floorLabel) as HTMLInputElement;
const KEY = "synthetic-masked-stream-key";
const QUERY = "synthetic-masked-query";
const TWITCH = `rtmps://ingest.global-contribute.live-video.net/live/${KEY}?token=${QUERY}`;
const UNKNOWN = `rtmps://relay.example.test/live/${KEY}`;
const separate = "録画エンコードを配信と分ける";
const codec = "映像コーデック";
const audio = "音声コーデック";
type User = ReturnType<typeof userEvent.setup>;

beforeEach(async () => {
  localStorage.clear();
  await resetStudio(createBrowserApi());
});

async function setup(overrides: Partial<OutputConfig> = {}) {
  const { api, project } = state();
  await api.updateOutputConfig({
    ...project.output, encoder: "x264", video_codec: "h264", audio_codec: "aac",
    rate_control: "cbr", video_bitrate_kbps: 6000, audio_bitrate_kbps: 160,
    keyframe_interval_secs: 2, ...overrides,
  });
  await resetStudio(api);
  return api;
}

async function openOutput(user: User) {
  const onClose = vi.fn();
  const modal = render(<SettingsModal onClose={onClose} />);
  await user.click(button("出力"));
  return { ...modal, onClose };
}

async function keyboardSave(user: User) {
  save().focus();
  await user.keyboard("{Enter}");
}

async function toggle(user: User, checkbox: HTMLElement) {
  checkbox.focus();
  await user.keyboard(" ");
  expect(checkbox).toHaveFocus();
}

function setFloor(value: string) {
  fireEvent.change(floor(), { target: { value } });
  fireEvent.blur(floor());
}

async function saveAndClose(user: User, modal: Awaited<ReturnType<typeof openOutput>>) {
  await keyboardSave(user);
  await waitFor(() => expect(modal.onClose).toHaveBeenCalledOnce());
  modal.unmount();
}

function expectSparse(output: OutputConfig) {
  for (const key of ["enhanced_rtmp", "dynamic_bitrate", "dynamic_bitrate_min_kbps"]) {
    expect(output).not.toHaveProperty(key);
  }
}

it("edits and saves sparse Enhanced RTMP and Dynamic Bitrate options in the Streaming group", async () => {
  const user = userEvent.setup();
  const api = await setup();
  expectSparse((await api.getProject()).output);
  let modal = await openOutput(user);
  expect(enhanced()).not.toBeChecked();
  expect(dynamic()).not.toBeChecked();
  expect(floor()).toBeDisabled();
  expect(enhanced()).toHaveAccessibleDescription(/RTMP.*H\.265.*AV1.*AAC/);
  expect(dynamic()).toHaveAccessibleDescription(/映像/);
  expect(dynamic()).toHaveAccessibleDescription(/切断.*再接続/);
  expect(dynamic()).toHaveAccessibleDescription(/単一配信.*自動再接続.*終了/);
  expect(dynamic()).toHaveAccessibleDescription(/上限/);
  expect(screen.getAllByRole("status")).toHaveLength(1);
  expect(screen.queryAllByRole("alert")).toHaveLength(0);
  for (const label of ["Enhanced RTMP", "動的ビットレート", floorLabel]) {
    expect(record().queryByLabelText(label)).not.toBeInTheDocument();
  }

  await toggle(user, enhanced());
  await toggle(user, dynamic());
  expect(floor()).toBeEnabled();
  expect(floor().value).toBe("");
  expect(floor()).toHaveAttribute("step", "1");
  const auto = [
    floor().placeholder,
    ...((floor().getAttribute("aria-describedby") ?? "").split(/\s+/).filter(Boolean)
      .map((id) => document.getElementById(id)?.textContent ?? "")),
  ].join(" ");
  expect(auto).toMatch(/3[,.]?000/);

  const update = vi.spyOn(api, "updateOutputConfig");
  for (const invalid of ["xyz", "1e3", "-200", "+200", "10.5"]) {
    setFloor(invalid);
    await keyboardSave(user);
    expect(update).not.toHaveBeenCalled();
    expect(modal.onClose).not.toHaveBeenCalled();
    expect(floor()).toHaveAttribute("aria-invalid", "true");
    expect(floor()).toHaveFocus();
    expect(floor()).toHaveAccessibleDescription(/整数|数字/);
  }
  setFloor(" 00085 ");
  expect(Number(floor().value)).toBe(100);
  setFloor("999999999999999999999999999999999999999999999");
  expect(Number(floor().value)).toBe(6000);
  setFloor("5500");
  const nominal = stream().getByLabelText("映像ビットレート (kbps)");
  fireEvent.change(nominal, { target: { value: "4000" } });
  fireEvent.blur(nominal);
  expect(Number(floor().value)).toBe(4000);

  await user.click(button("一般"));
  await user.click(button("出力"));
  expect(Number(floor().value)).toBe(4000);
  await saveAndClose(user, modal);
  expect(update).toHaveBeenCalledOnce();
  expect((await api.getProject()).output).toMatchObject({
    enhanced_rtmp: true, dynamic_bitrate: true, dynamic_bitrate_min_kbps: 4000, video_bitrate_kbps: 4000,
  });

  const reopenedApi = createBrowserApi();
  await resetStudio(reopenedApi);
  modal = await openOutput(user);
  expect(enhanced()).toBeChecked();
  expect(dynamic()).toBeChecked();
  expect(Number(floor().value)).toBe(4000);
  setFloor("2000");
  await user.click(button("キャンセル"));
  expect(modal.onClose).toHaveBeenCalledOnce();
  modal.unmount();
  expect((await reopenedApi.getProject()).output).toHaveProperty("dynamic_bitrate_min_kbps", 4000);

  modal = await openOutput(user);
  setFloor("");
  await toggle(user, enhanced());
  await toggle(user, dynamic());
  await saveAndClose(user, modal);
  expectSparse((await reopenedApi.getProject()).output);

  await setup({
    enhanced_rtmp: true, dynamic_bitrate: true, dynamic_bitrate_min_kbps: 90000,
    video_bitrate_kbps: 90000, rtmp_url: TWITCH,
  });
  const optimizerApi = state().api;
  const optimizeUpdate = vi.spyOn(optimizerApi, "updateOutputConfig");
  modal = await openOutput(user);
  await user.click(button("診断・最適化"));
  await user.click(button("PC スペックを診断"));
  await user.click(await screen.findByRole("button", { name: "おすすめ設定を自動適用" }));
  await waitFor(async () => {
    const saved = (await optimizerApi.getProject()).output;
    expect(saved.video_bitrate_kbps).toBeLessThan(90000);
    expect(saved).toMatchObject({
      enhanced_rtmp: true, dynamic_bitrate: true, dynamic_bitrate_min_kbps: saved.video_bitrate_kbps,
    });
  });
  expect(optimizeUpdate).toHaveBeenCalledOnce();
  const committed = (await optimizerApi.getProject()).output;
  modal.unmount();

  const realDiagnosis = optimizerApi.diagnoseAndOptimizeOutput.bind(optimizerApi);
  const diagnosis = vi.spyOn(optimizerApi, "diagnoseAndOptimizeOutput").mockImplementation(async (goal) => {
    const result = await realDiagnosis(goal);
    return { ...result, recommended: { ...result.recommended, video_codec: "vp9" } };
  });
  try {
    modal = await openOutput(user);
    await user.click(button("診断・最適化"));
    await user.click(button("PC スペックを診断"));
    await user.click(await screen.findByRole("button", { name: "おすすめ設定を自動適用" }));
    expect(await screen.findByText(/Enhanced RTMP は H\.264、H\.265、AV1 のいずれかと AAC/)).toBeVisible();
    expect((await optimizerApi.getProject()).output).toStrictEqual(committed);
    expect(modal.onClose).not.toHaveBeenCalled();
  } finally {
    diagnosis.mockRestore();
    optimizeUpdate.mockRestore();
  }
}, 15000);

it("retains the dynamic floor through CQP and respects the on-air lock", async () => {
  const user = userEvent.setup();
  await setup({ dynamic_bitrate: true, dynamic_bitrate_min_kbps: 2500, rtmp_url: UNKNOWN });
  const modal = await openOutput(user);
  const mode = stream().getByLabelText("レート制御");
  await user.selectOptions(mode, "cqp");
  expect(enhanced()).toBeEnabled();
  expect(dynamic()).toBeDisabled();
  expect(dynamic()).toBeChecked();
  expect(floor()).toBeDisabled();
  expect(Number(floor().value)).toBe(2500);
  expect(dynamic()).toHaveAccessibleDescription(/CQP では動的ビットレートを使用できません/);
  expect(floor()).toHaveAccessibleDescription(/CQP/);
  expect(dynamic()).toHaveAccessibleDescription(/切断.*再接続/);
  await user.selectOptions(mode, "vbr");
  expect(dynamic()).toBeEnabled();
  expect(floor()).toBeEnabled();
  expect(Number(floor().value)).toBe(2500);
  await toggle(user, dynamic());
  expect(floor()).toBeDisabled();
  expect(Number(floor().value)).toBe(2500);
  await toggle(user, dynamic());
  expect(Number(floor().value)).toBe(2500);

  const locked = () => {
    expect(enhanced()).toBeDisabled();
    expect(dynamic()).toBeDisabled();
    expect(floor()).toBeDisabled();
    expect(save()).toBeDisabled();
  };
  await act(async () => { await state().toggleRecording(); });
  try {
    locked();
  } finally {
    await act(async () => { await state().toggleRecording(); });
  }
  await act(async () => { await state().startStreaming(UNKNOWN, {}); });
  try {
    locked();
  } finally {
    await act(async () => { await state().stopStreaming(); });
  }
  const api = state().api;
  let finish!: () => void;
  const pending = new Promise<void>((resolve) => { finish = resolve; });
  const original = api.updateOutputConfig.bind(api);
  const update = vi.spyOn(api, "updateOutputConfig").mockImplementation(async (output) => {
    await pending;
    return original(output);
  });
  try {
    await keyboardSave(user);
    await waitFor(() => expect(update).toHaveBeenCalledOnce());
    locked();
  } finally {
    finish();
    await waitFor(() => expect(modal.onClose).toHaveBeenCalledOnce());
    update.mockRestore();
  }
});

it("focuses incompatible saved stream codecs and saves after Enhanced RTMP is enabled", async () => {
  const user = userEvent.setup();
  const api = await setup({ rtmp_url: TWITCH, dynamic_bitrate: true, record_format: "flv",
    recording_encoder: { video_codec: "h264", audio_codec: "aac" } });
  const update = vi.spyOn(api, "updateOutputConfig");
  let modal = await openOutput(user);
  await user.selectOptions(stream().getByLabelText(codec), "h265");
  await keyboardSave(user);
  expect(stream().getByLabelText(codec)).toHaveAttribute("aria-invalid", "true");
  expect(stream().getByLabelText(audio)).not.toHaveAttribute("aria-invalid", "true");
  expect(stream().getByLabelText(codec)).toHaveAccessibleDescription(/H\.264.*AAC/);
  expect(stream().getByText(new RegExp(separate))).toBeVisible();
  expect(record().getByLabelText(codec)).not.toHaveAttribute("aria-invalid", "true");
  await user.selectOptions(stream().getByLabelText(audio), "opus");
  await keyboardSave(user);
  expect(stream().getByLabelText(audio)).toHaveAttribute("aria-invalid", "true");
  setFloor("1e3");
  await user.selectOptions(record().getByLabelText(codec), "h265");
  await keyboardSave(user);
  expect(record().getByLabelText(codec)).toHaveFocus();
  expect(record().getByLabelText(codec)).toHaveAccessibleDescription(/FLV.*H\.264|H\.264.*FLV/);
  expect(update).not.toHaveBeenCalled();

  await user.selectOptions(record().getByLabelText(codec), "h264");
  await keyboardSave(user);
  expect(stream().getByLabelText(codec)).toHaveFocus();
  await toggle(user, enhanced());
  await keyboardSave(user);
  expect(stream().getByLabelText(codec)).not.toHaveAttribute("aria-invalid", "true");
  expect(stream().getByLabelText(audio)).toHaveAttribute("aria-invalid", "true");
  expect(stream().getByLabelText(audio)).toHaveFocus();
  await user.selectOptions(stream().getByLabelText(audio), "aac");
  await keyboardSave(user);
  expect(floor()).toHaveFocus();
  expect(update).not.toHaveBeenCalled();
  expect(modal.onClose).not.toHaveBeenCalled();

  setFloor("2500");
  await saveAndClose(user, modal);
  expect(update).toHaveBeenCalledOnce();
  expect((await api.getProject()).output).toMatchObject({
    video_codec: "h265", audio_codec: "aac", enhanced_rtmp: true,
    recording_encoder: { video_codec: "h264", audio_codec: "aac" },
  });
  await resetStudio(createBrowserApi());
  modal = await openOutput(user);
  expect(enhanced()).toBeChecked();
  expect(stream().getByLabelText(codec)).toHaveValue("h265");
  expect(record().getByLabelText(codec)).toHaveValue("h264");
  expect(record().getByLabelText(codec)).toBeValid();
  modal.unmount();
  update.mockRestore();
}, 15000);

it("shows per-target platform advisories and displays committed effective bitrate", async () => {
  const user = userEvent.setup();
  const api = await setup({ enhanced_rtmp: true, video_codec: "h265", video_bitrate_kbps: 6500 });
  const common = { enabled: true, name: "", orientation: "landscape" } as const;
  const definitions = [
    { ...common, id: "first", platform: "custom", url_base: "rtmps://edge.twitch.tv/live" },
    { ...common, id: "shorts", platform: "youtube_shorts", orientation: "portrait",
      url_base: "rtmps://relay.example.test/shorts", video_bitrate_kbps: 51001 },
    { ...common, id: "kick", platform: "kick", url_base: "rtmps://relay.example.test/kick", video_bitrate_kbps: 8000 },
  ] as const;
  await api.setStreamTargets([...definitions]);
  await resetStudio(api);
  render(<MultiStreamForm onClose={vi.fn()} />);
  const row = (n: number) => within(screen.getByRole("group", { name: `ターゲット ${n}` }));
  const rates = [1, 2, 3].map((n) => row(n).getByLabelText("映像ビットレート (kbps)"));
  expect(rates[0]).toHaveAccessibleDescription(/Twitch/);
  expect(rates[0]).toHaveAccessibleDescription(/6[,.]?500/);
  expect(rates[0]).toHaveAccessibleDescription(/推奨/);
  expect(rates[0]).toHaveAccessibleDescription(/6[,.]?000/);
  expect(rates[1]).toHaveAccessibleDescription(/YouTube Shorts/);
  expect(rates[1]).toHaveAccessibleDescription(/51[,.]?001/);
  expect(rates[1]).toHaveAccessibleDescription(/上限/);
  expect(rates[1]).toHaveAccessibleDescription(/51[,.]?000/);
  expect(rates[2]).toHaveAccessibleDescription(/Kick/);
  expect(row(3).getByText(/H\.264.*AAC/)).toBeVisible();
  const toggleFirst = row(1).getByRole("checkbox", { name: "有効" });
  await user.click(toggleFirst);
  expect(rates[0]).not.toHaveAccessibleDescription(/確認.*H\.264|6[,.]?500.*6[,.]?000/);
  await user.click(toggleFirst);
  const base = row(1).getByLabelText("サーバー URL");
  await user.clear(base);
  await user.type(base, "rtmps://relay.example.test/unknown");
  expect(rates[0]).not.toHaveAccessibleDescription(/Twitch/);
  await user.selectOptions(row(1).getByLabelText("プラットフォーム"), "twitch");
  expect(rates[0]).toHaveAccessibleDescription(/Twitch/);
  await user.clear(base);
  expect(rates[0]).toHaveAccessibleDescription(/Twitch/);
  await user.click(toggleFirst);
  await user.click(row(2).getByRole("checkbox", { name: "有効" }));

  await user.type(row(3).getByLabelText(/ストリームキー/), KEY);
  const start = button("同時配信を開始する");
  expect(start).toBeEnabled();
  const startApi = vi.spyOn(api, "startMultiStream");
  await user.click(start);
  await waitFor(() => expect(startApi).toHaveBeenCalledOnce());
  const [live] = await startApi.mock.results[0]!.value;
  expect(live).toMatchObject({ live: true });
  const runtime = await api.getOutputStats();
  const emit = async (target: NonNullable<typeof runtime.streamTargets>[number]) => {
    const poll = vi.spyOn(api, "getOutputStats").mockResolvedValue({ ...runtime, streamTargets: [target] });
    try {
      await act(async () => { await state().pollOutput(); });
    } finally {
      poll.mockRestore();
    }
  };
  const liveStatus = { ...live!, effective_video_bitrate_kbps: 4500, last_error: "調整を元に戻しました" };
  await emit(liveStatus);
  expect(await screen.findByText(/実効映像ビットレート\s*4[,.]?500\s*kbps/)).toBeVisible();
  expect(screen.getByText("調整を元に戻しました")).toBeVisible();
  expect(screen.queryByText("ビットレート調整中")).not.toBeInTheDocument();
  await emit({ ...liveStatus, live: false });
  expect(screen.queryByText("ビットレート調整中")).not.toBeInTheDocument();
  await emit({ ...liveStatus, live: false, adjusting: true });
  expect(screen.getByText("ビットレート調整中")).toBeVisible();
  expect(screen.getByText(/実効映像ビットレート\s*4[,.]?500\s*kbps/)).toBeVisible();
  const stop = screen.getAllByRole("button", { name: /停止/ }).find((control) => !(control as HTMLButtonElement).disabled);
  expect(stop).toBeDefined();
  const stopTarget = vi.spyOn(api, "stopStreamTarget");
  const stopAll = vi.spyOn(api, "stopStreaming");
  stop!.focus();
  expect(stop).toHaveFocus();
  await user.keyboard("{Enter}");
  await waitFor(() => expect(stopTarget.mock.calls.length + stopAll.mock.calls.length).toBe(1));
  expect(document.body.textContent).not.toContain(KEY);
  expect(document.body.textContent).not.toContain(UNKNOWN);
  await api.stopStreaming();
}, 15000);

it("renders the platform preflight row and restores focus from the modal", async () => {
  const user = userEvent.setup();
  const api = await setup({ rtmp_url: UNKNOWN });
  function Launcher() {
    const [open, setOpen] = useState(false);
    return <>
      <button type="button" onClick={() => setOpen(true)}>配信前チェックを開く</button>
      {open && <PreflightModal onClose={() => setOpen(false)} />}
    </>;
  }
  render(<Launcher />);
  const trigger = button("配信前チェックを開く");
  await user.click(trigger);
  await waitFor(() => expect(screen.getAllByRole("listitem")).toHaveLength(6));
  expect(screen.queryByText("配信先プラットフォーム")).not.toBeInTheDocument();
  const baseline = await api.runPreflightCheck();
  const input = screen.getByLabelText(/配信先 URL/) as HTMLInputElement;
  expect(input).toHaveAttribute("type", "password");
  await user.clear(input);
  await user.type(input, TWITCH);
  await user.click(button("再診断"));
  expect(await screen.findByText("配信先プラットフォーム")).toBeVisible();
  expect(screen.getAllByText("配信先プラットフォーム")).toHaveLength(1);
  expect(screen.getByText(/単一配信.*Twitch|Twitch.*単一配信/)).toBeVisible();
  expect(screen.getAllByRole("listitem")).toHaveLength(7);
  const totals = screen.getByRole("status");
  expect(totals).toHaveTextContent(`合格 ${baseline.passCount + 1}`);
  expect(totals).toHaveTextContent(`要確認 ${baseline.warnCount}`);
  expect(totals).toHaveTextContent(`要対応 ${baseline.failCount}`);
  expect(document.body.textContent).not.toContain(KEY);
  expect(document.body.textContent).not.toContain(QUERY);
  expect(document.body.textContent).not.toContain(TWITCH);
  await user.keyboard("{Escape}");
  await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
  expect(trigger).toHaveFocus();
});
