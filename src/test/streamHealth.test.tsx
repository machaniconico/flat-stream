import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import App from "../App";
import { StatusBar } from "../components/StatusBar";
import { createBrowserApi } from "../lib/browserEngine";
import { buildDiagnosticBundle, type DiagnosticBundleInput } from "../lib/diagnostics";
import {
  buildStreamSparkline, deriveStreamHealth, isCurrentStreamOutput, resetStreamTelemetry,
  sampleStreamOutput, selectStreamMetricSeries, streamDropBreakdown,
} from "../lib/streamTelemetry";
import type { OutputStats, OutputStatus, StreamTargetRequest, StreamTargetStatus } from "../lib/types";
import { resetStudio, useStudio } from "../store/studio";
import golden from "./fixtures/stream-health-diagnostic-v1.json";
import packageMetadata from "../../package.json";

const references = { fps: 30, video_bitrate_kbps: 6000 };
const FIXED_TIME = 1_700_000_000_000;
const CONFIG_URL = "rtmp://confHost.example/protected-app/CONF_KEY_92";
const SINGLE_URL = "srt://runHost.example:9000/?passphrase=SRT_PASS_92&streamid=SRT_ID_92";
const TARGET_URL = "rtmps://user92:pw92@targetHost.example/live/ROW_KEY_92?access_token=OAUTH_92#private-frag-92";
const NEEDLES = [
  "CONF_KEY_92", "ROW_KEY_92", "SRT_PASS_92", "SRT_ID_92", "user92", "pw92", "OAUTH_92",
  "Bearer BEARER_92", "BEARER_92", "sk-synthetic92", "ghp_synthetic92", "AIzaSynthetic92",
  "private-frag-92", "Payroll Window 92", 'Quote"and\\slash92',
];
const OMITTED = [
  "confHost.example", "runHost.example", "targetHost.example", "protected-app",
  "private_target_92", "Private target 92", "capture-private-92", "record-private-92.mp4",
  "warning-private-92", "adapter-private-92", "fallback-private-92",
];
const RAW_ERROR = `${CONFIG_URL} ${SINGLE_URL} ${TARGET_URL} ${NEEDLES.join(" ")}`;
const SAFE_EXPORT_ERROR = "Could not export a safe diagnostic bundle";
const INVALID_NUMBERS = [NaN, Infinity, -Infinity, -1, 1.25, Number.MAX_SAFE_INTEGER + 1, "12"];

let api: ReturnType<typeof createBrowserApi>;
let idle: OutputStatus;
let now: number;
const state = useStudio.getState;

beforeEach(async () => {
  localStorage.clear();
  sessionStorage.clear();
  now = FIXED_TIME;
  api = createBrowserApi({ now: () => now });
  idle = await api.getOutputStats();
});

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

function live(stats: Partial<OutputStats> = {}, patch: Partial<OutputStatus> = {}): OutputStatus {
  return {
    ...idle, singleStreamLive: true,
    streaming: {
      ...idle.streaming, live: true, video_frames: 90, elapsed_ms: 1000, started_at_ms: 10,
      actual_fps: 30, actual_bitrate_kbps: 1600, ...stats,
    },
    ...patch,
  };
}

function waiting(patch: Partial<OutputStatus> = {}): OutputStatus {
  return live({}, { singleStreamLive: false, reconnecting: true, nextRetryInMs: 750, ...patch });
}

function row(id: string, patch: Partial<StreamTargetStatus> = {}): StreamTargetStatus {
  return {
    id, name: `Private name ${id}`, platform: "custom", orientation: "landscape",
    endpoint: `rtmp://private-${id}.example/live`, width: 160, height: 90,
    video_bitrate_kbps: 6000, frames_written: 90, dropped_frames: 0, elapsed_ms: 1000,
    live: true, last_error: null, ...patch,
  };
}

const cursor = (outputSeq: number, projectEpoch = 2) => ({ projectEpoch, outputSeq });
const sample = (
  seq: number, output: OutputStatus, history = resetStreamTelemetry(),
) => sampleStreamOutput(history, cursor(seq), output, references);

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (reason: unknown) => void;
  const promise = new Promise<T>((ok, fail) => { resolve = ok; reject = fail; });
  return { promise, resolve, reject };
}

function noLeaks(raw: string, needles = NEEDLES, decoded: unknown = raw) {
  const fields: string[] = [raw];
  function collect(value: unknown) {
    if (typeof value === "string") fields.push(value);
    if (value && typeof value === "object") {
      for (const [key, child] of Object.entries(value)) {
        fields.push(key);
        collect(child);
      }
    }
  }
  collect(decoded);
  for (const needle of needles) {
    const encoded = encodeURIComponent(needle);
    const lowerHex = encoded.replace(/%[0-9A-F]{2}/g, (part) => part.toLowerCase());
    const forms = new Set([needle, encoded, lowerHex, JSON.stringify(needle).slice(1, -1)]);
    for (const field of fields) {
      for (const form of forms) expect(field).not.toContain(form);
    }
  }
}

it("calculates known drop causes and an unattributed residual without inventing counts", () => {
  const counts = { dropped_frames: 11, render_dropped_frames: 3, encode_dropped_frames: 2, network_dropped_frames: null };
  expect(streamDropBreakdown(counts)).toEqual({ total: 11, render: 3, encode: 2, network: null, unattributed: 6 });
  expect(streamDropBreakdown({
    dropped_frames: 0, render_dropped_frames: 0, encode_dropped_frames: null, network_dropped_frames: 0,
  })).toEqual({ total: 0, render: 0, encode: null, network: 0, unattributed: 0 });
  expect(streamDropBreakdown({ ...counts, dropped_frames: 1, encode_dropped_frames: 4 }))
    .toEqual({ total: 1, render: 3, encode: 4, network: null, unattributed: 0 });
  expect(streamDropBreakdown({ ...counts, dropped_frames: NaN }).unattributed).toBeNull();
  expect(streamDropBreakdown(undefined)).toEqual({ total: null, render: null, encode: null, network: null, unattributed: null });
  for (const value of INVALID_NUMBERS) {
    const invalid = value as number;
    expect(streamDropBreakdown({
      dropped_frames: 11, render_dropped_frames: invalid, encode_dropped_frames: invalid, network_dropped_frames: invalid,
    })).toEqual({ total: 11, render: null, encode: null, network: null, unattributed: 11 });
  }
});

it("samples actual rates and encoder references independently", () => {
  expect(sample(1, live({
    actual_fps: 29.5, actual_bitrate_kbps: 1234.5, video_bytes: 999999,
  }, { effectiveVideoBitrateKbps: 5000 })).samples).toEqual([{
    framesWritten: 90, elapsedMs: 1000, startedAtMs: 10,
    drops: { total: 0, render: null, encode: null, network: null, unattributed: 0 },
    actualFps: 29.5, targetFps: 30, actualBitrateKbps: 1234.5, targetBitrateKbps: 5000,
  }]);
  expect(sample(1, live({}, { effectiveVideoBitrateKbps: 0 })).samples[0]?.targetBitrateKbps).toBe(0);
  expect(sample(1, live({ actual_fps: Infinity, actual_bitrate_kbps: -5 }, { effectiveVideoBitrateKbps: NaN })).samples[0])
    .toMatchObject({ targetBitrateKbps: 6000, actualFps: null, actualBitrateKbps: null });
  const rows = [
    row("t1", { effective_video_bitrate_kbps: 1500, actual_fps: 99 }),
    row("t2", { video_bitrate_kbps: 900 }),
    row("t3", { live: false, reconnecting: true, effective_video_bitrate_kbps: 1000 }),
  ];
  expect(sample(1, live({ actual_fps: 20, actual_bitrate_kbps: 2000 }, { streamTargets: rows })).samples[0])
    .toMatchObject({ targetBitrateKbps: 2400, actualFps: 20, actualBitrateKbps: 2000 });
  expect(sample(1, live({}, {
    streamTargets: rows.map((r) => ({ ...r, live: false, reconnecting: true })),
  })).samples[0]).toMatchObject({ targetBitrateKbps: 3400, actualFps: null, actualBitrateKbps: null });
  expect(sample(1, live({}, {
    streamTargets: rows.slice(0, 2).map((r) => ({ ...r, effective_video_bitrate_kbps: Number.MAX_VALUE })),
  })).samples[0]?.targetBitrateKbps).toBeNull();
});

it("keeps sixty accepted samples in FIFO order including null gaps", () => {
  const states = [resetStreamTelemetry()];
  for (let seq = 0; seq <= 60; seq++) {
    states.push(sample(seq, live({ video_frames: seq, elapsed_ms: 1000 + seq, actual_fps: seq === 2 ? null : seq }), states[seq]));
  }
  const last = states[61]!;
  expect(last.samples.map((s) => s.framesWritten)).toEqual(Array.from({ length: 60 }, (_, i) => i + 1));
  expect(selectStreamMetricSeries(last.samples, "fps")).toEqual({
    actual: Array.from({ length: 60 }, (_, i) => i === 1 ? null : i + 1),
    target: Array(60).fill(30),
  });
  expect(states[0]?.samples).toEqual([]);
  expect(states[1]?.samples.map((s) => s.actualFps)).toEqual([0]);
  expect(states[60]?.samples.map((s) => s.framesWritten)).toEqual(Array.from({ length: 60 }, (_, i) => i));
  expect(sample(60, live(), last)).toBe(last);
  const recordingOnly = sample(61, { ...idle, recording: { ...idle.recording, live: true } }, last);
  expect(recordingOnly.samples).toEqual(last.samples);
  expect(recordingOnly.cursor).toEqual(cursor(61));
});

it("rejects stale or invalid cursors and fences earlier projects", () => {
  const current = cursor(7);
  expect(isCurrentStreamOutput(cursor(7), current)).toBe(true);
  expect(isCurrentStreamOutput(cursor(6), current)).toBe(false);
  expect(isCurrentStreamOutput(cursor(7, 1), current)).toBe(false);
  const fence = resetStreamTelemetry(current);
  expect(fence).toEqual({ cursor: current, mode: null, samples: [] });
  for (const value of INVALID_NUMBERS) {
    for (const invalid of [cursor(value as number), cursor(7, value as number)]) {
      expect(isCurrentStreamOutput(invalid, invalid)).toBe(false);
      expect(isCurrentStreamOutput(current, invalid)).toBe(false);
      expect(sampleStreamOutput(fence, invalid, live(), references)).toBe(fence);
    }
  }
  for (const old of [cursor(7), cursor(6), cursor(100, 1)]) {
    expect(sampleStreamOutput(fence, old, live(), references)).toBe(fence);
  }
  const previous = sample(8, live(), fence);
  const next = sampleStreamOutput(previous, cursor(0, 3), live({ video_frames: 1 }), references);
  expect(next.cursor).toEqual(cursor(0, 3));
  expect(next.samples.map((s) => s.framesWritten)).toEqual([1]);
});

it("resets history on counter rollback or a new session but retains reconnect gaps", () => {
  const counters = { video_frames: 90, dropped_frames: 4, elapsed_ms: 1000, started_at_ms: 10 };
  const first = sample(1, live(counters));
  const gap = sample(2, { ...waiting(), streaming: { ...live(counters).streaming, live: false } }, first);
  const resumed = sample(3, live({ ...counters, video_frames: 91, elapsed_ms: 1100 }), gap);
  expect(selectStreamMetricSeries(resumed.samples, "fps").actual).toEqual([30, null, 30]);
  for (const change of [{ video_frames: 89 }, { dropped_frames: 3 }, { elapsed_ms: 999 }, { started_at_ms: 20 }]) {
    expect(sample(2, live({ ...counters, ...change }), first).samples)
      .toEqual(sample(2, live({ ...counters, ...change })).samples);
  }
  for (const started_at_ms of [0, NaN]) {
    const unknown = sample(1, live({ ...counters, started_at_ms, video_frames: NaN }));
    expect(sample(2, live(counters), unknown).samples).toHaveLength(2);
  }
  const terminal = sample(4, { ...idle, streamingErrorCode: "connection_failed" }, resumed);
  expect(terminal.samples).toEqual(resumed.samples);
  const multi = sample(5, live({ ...counters, video_frames: 92, elapsed_ms: 1200 }, { streamTargets: [row("t1")] }), terminal);
  expect(multi.mode).toBe("multi");
  expect(multi.samples.map((s) => s.framesWritten)).toEqual([92]);
});

it("builds empty single zero and split sparkline segments on a shared scale", () => {
  expect(buildStreamSparkline({ actual: [], target: [] }, 120, 32)).toEqual({ actual: [], target: [] });
  expect(buildStreamSparkline({ actual: [0], target: [30] }, 120, 32))
    .toEqual({ actual: [[[60, 32]]], target: [[[60, 0]]] });
  expect(buildStreamSparkline({ actual: [15, null, 0], target: [30, 30, 30] }, 120, 32))
    .toEqual({ actual: [[[0, 16]], [[120, 32]]], target: [[[0, 0], [60, 0], [120, 0]]] });
  expect(buildStreamSparkline({ actual: [15], target: [null, 30, 30] }, 120, 32))
    .toEqual({ actual: [[[0, 16]]], target: [[[60, 0], [120, 0]]] });
  expect(buildStreamSparkline({ actual: [null, null], target: [0] }, 120, 32))
    .toEqual({ actual: [], target: [[[0, 32]]] });
});

it("keeps malformed sparkline values and dimensions out of coordinates", () => {
  const series = { actual: [NaN, Infinity, -Infinity, -1, Number.MAX_VALUE], target: [0, 10] };
  expect(buildStreamSparkline(series, NaN, -5)).toEqual({ actual: [[[0, 0]]], target: [[[0, 0], [0, 0]]] });
  const max = Number.MAX_VALUE;
  const geometry = buildStreamSparkline(series, max, max);
  expect(geometry.actual).toEqual([[[max, 0]]]);
  expect(geometry.target.map((run) => run.length)).toEqual([2]);
  for (const point of [...geometry.actual, ...geometry.target].flat()) {
    for (const value of point) {
      expect(Number.isFinite(value)).toBe(true);
      expect(value).toBeGreaterThanOrEqual(0);
      expect(value).toBeLessThanOrEqual(max);
    }
  }
});

it("derives idle live adjustment reconnect and failure health deterministically", () => {
  for (const [video_frames, dropped_frames, expected] of [
    [100, 0, "good"], [99, 1, "warn"], [95, 5, "critical"], [0, 0, "good"], [NaN, Infinity, "good"],
  ] as const) expect(deriveStreamHealth(live({ video_frames, dropped_frames }))).toBe(expected);
  expect(deriveStreamHealth(live({ dropped_frames: null as unknown as number }))).toBe("good");
  expect(deriveStreamHealth(undefined)).toBe("idle");
  expect(deriveStreamHealth(idle)).toBe("idle");
  expect(deriveStreamHealth({ ...idle, reconnecting: true })).toBe("reconnecting");
  expect(deriveStreamHealth(live({ dropped_frames: 100 }, { streamingAdjusting: true }))).toBe("adjusting");
  expect(deriveStreamHealth({
    ...idle, streamingAdjusting: true, streamingError: null, streamingErrorCode: "connection_failed",
  })).toBe("failed");
});

const opener = () => screen.getByRole("button", { name: "配信ヘルスを開く" });
const dialog = () => screen.getByRole("dialog", { name: "配信ヘルス" });
const modal = () => within(dialog());
const closeButton = () => modal().getByRole("button", { name: "閉じる" });
const retryButton = () => modal().getByRole("button", { name: "配信を再接続" });
const copyButton = () => modal().getByRole("button", { name: "診断 JSON をコピー" });
const downloadButton = () => modal().getByRole("button", { name: "診断 JSON をダウンロード" });
const result = () => modal().getByRole("status", { name: "配信ヘルス操作結果" });
const alert = () => modal().getByRole("alert", { name: "配信ヘルス操作エラー" });

async function storeHarness() {
  await resetStudio(api);
  const poll = vi.spyOn(api, "getOutputStats").mockResolvedValue(idle);
  const retry = vi.spyOn(api, "retryStreamReconnect").mockResolvedValue(idle);
  const exportBundle = vi.spyOn(api, "exportDiagnosticBundle").mockResolvedValue("{}");
  await api.updateOutputConfig({ ...(await api.getProject()).output, ...references });
  await resetStudio(api);
  poll.mockClear();
  retry.mockClear();
  exportBundle.mockClear();
  async function accept(output: OutputStatus) {
    poll.mockResolvedValueOnce(output);
    await act(async () => { await state().pollOutput(); });
  }
  return { poll, retry, exportBundle, accept };
}

it("ignores an older poll after a newer poll has updated output and history", async () => {
  const { poll } = await storeHarness();
  const older = deferred<OutputStatus>();
  const newer = deferred<OutputStatus>();
  poll.mockReturnValueOnce(older.promise).mockReturnValueOnce(newer.promise);
  const oldPoll = state().pollOutput();
  const newPoll = state().pollOutput();
  const latest = live({ elapsed_ms: 2000, actual_fps: 30 });
  await act(async () => { newer.resolve(latest); await newPoll; });
  const accepted = state().streamTelemetry;
  expect(state().output).toEqual(latest);
  expect(accepted.samples).toHaveLength(1);
  expect(accepted.samples[0]).toMatchObject({ elapsedMs: 2000, actualFps: 30 });

  await act(async () => { older.resolve(live({ elapsed_ms: 1000, actual_fps: 5 })); await oldPoll; });
  expect(state().output).toEqual(latest);
  expect(state().streamTelemetry).toEqual(accepted);
  poll.mockRejectedValueOnce(new Error(RAW_ERROR));
  await act(async () => { await state().pollOutput(); });
  expect(state().output).toEqual(latest);
  expect(state().streamTelemetry).toEqual(accepted);
});

it("clears stream history after successful stop and project replacement", async () => {
  const { accept, poll } = await storeHarness();
  const snapshot = live({ video_frames: 90, elapsed_ms: 2000 });
  await accept(snapshot);
  const original = state().streamTelemetry.samples;
  expect(original).toHaveLength(1);

  const stop = vi.spyOn(api, "stopStreaming");
  stop.mockRejectedValueOnce(new Error(RAW_ERROR));
  poll.mockResolvedValue(snapshot);
  await act(async () => { await state().stopStreaming(); });
  expect(state().streamTelemetry.samples).toEqual(original);
  expect(state().output).toEqual(snapshot);

  const preStop = deferred<OutputStatus>();
  poll.mockResolvedValue(idle).mockReturnValueOnce(preStop.promise);
  const oldPoll = state().pollOutput();
  stop.mockResolvedValueOnce(idle.streaming);
  await act(async () => { await state().stopStreaming(); });
  expect(state().streamTelemetry.samples).toEqual([]);
  await act(async () => { await state().pollOutput(); preStop.resolve(snapshot); await oldPoll; });
  expect(state().output?.streaming.live).toBe(false);
  expect(state().streamTelemetry.samples).toEqual([]);

  await accept(live({ video_frames: 1, elapsed_ms: 50, started_at_ms: 20 }));
  expect(state().streamTelemetry.samples.map((s) => s.framesWritten)).toEqual([1]);
  await accept(idle);
  expect(state().streamTelemetry.samples.map((s) => s.framesWritten)).toEqual([1]);

  const oldProject = deferred<OutputStatus>();
  const view = render(<App />);
  const preset = await screen.findByRole("button", { name: "雑談・カメラ" });
  const apply = vi.spyOn(api, "applyPreset");
  poll.mockReturnValueOnce(oldProject.promise);
  const prePreset = state().pollOutput();
  await act(async () => { fireEvent.click(preset); });
  await waitFor(() => expect(apply).toHaveBeenCalledWith("talk_camera"));
  await screen.findByRole("button", { name: "スライド 1: Talk" });
  await act(async () => { oldProject.resolve(snapshot); await prePreset; });
  expect(state().streamTelemetry.samples).toEqual([]);
  expect(state().output?.streaming.live ?? false).toBe(false);
  view.unmount();
});

it("adopts a current retry response and ignores one superseded by a poll", async () => {
  const { accept, retry } = await storeHarness();
  await accept(live());
  const acknowledged = waiting({ nextRetryInMs: 0, retryAvailable: false });
  retry.mockResolvedValueOnce(acknowledged);
  await act(async () => { await state().retryStreamReconnect(); });
  expect(state().output).toEqual(acknowledged);
  expect(state().streamTelemetry.samples.map((s) => s.actualFps)).toEqual([30, null]);

  const oldRetry = deferred<OutputStatus>();
  retry.mockReturnValueOnce(oldRetry.promise);
  const pending = state().retryStreamReconnect();
  await waitFor(() => expect(retry).toHaveBeenCalledTimes(2));
  const newer = live({ video_frames: 91, elapsed_ms: 2000, actual_fps: 28 });
  await accept(newer);
  const history = state().streamTelemetry;
  await act(async () => { oldRetry.resolve(acknowledged); await pending; });
  expect(state().output).toEqual(newer);
  expect(state().streamTelemetry).toEqual(history);

  const preStop = deferred<OutputStatus>();
  retry.mockReturnValueOnce(preStop.promise);
  const dispatched = state().retryStreamReconnect();
  await waitFor(() => expect(retry).toHaveBeenCalledTimes(3));
  vi.spyOn(api, "stopStreaming").mockResolvedValueOnce(idle.streaming);
  await act(async () => {
    const stopped = state().stopStreaming();
    // Output commands serialize. The stop request fences the older retry before dispatching.
    preStop.resolve(acknowledged);
    await Promise.all([dispatched, stopped]);
  });
  expect(state().output?.streaming.live).toBe(false);
  expect(state().streamTelemetry.samples).toEqual([]);
});

it("opens and closes stream health before during and after streaming", async () => {
  const { accept, retry, exportBundle } = await storeHarness();
  useStudio.setState({ output: null });
  const user = userEvent.setup();
  render(<StatusBar />);
  for (const [status, label] of [[null, "未配信"], [live(), "正常"], [idle, "未配信"]] as const) {
    if (status) await accept(status);
    expect(opener()).toBeEnabled();
    expect(opener()).toHaveAttribute("aria-haspopup", "dialog");
    await user.click(opener());
    expect(dialog()).toHaveAttribute("aria-modal", "true");
    expect(closeButton()).toHaveFocus();
    expect(modal().getByRole("status", { name: "配信状態" })).toHaveTextContent(label);
    await user.keyboard("{Escape}");
    expect(screen.queryByRole("dialog", { name: "配信ヘルス" })).toBeNull();
    expect(opener()).toHaveFocus();
    await user.click(opener());
    await user.click(closeButton());
    expect(screen.queryByRole("dialog", { name: "配信ヘルス" })).toBeNull();
    expect(opener()).toHaveFocus();
  }
  expect(retry).not.toHaveBeenCalled();
  expect(exportBundle).not.toHaveBeenCalled();
});

it("shows attributed drops and both actual target charts with gaps", async () => {
  const { accept } = await storeHarness();
  const metrics = {
    video_frames: 89, dropped_frames: 11, render_dropped_frames: 3,
    encode_dropped_frames: 2, network_dropped_frames: null,
  };
  const view = render(<StatusBar />);
  fireEvent.click(opener());
  const chartNames = ["配信 FPS 推移", "配信ビットレート実測・目標推移"];
  const chart = (name: string) => modal().getByRole("img", { name });
  for (const name of chartNames) expect(chart(name).querySelector("[data-series]")).toBeNull();
  await accept(live({ ...metrics, actual_fps: 15, actual_bitrate_kbps: 800 }, { effectiveVideoBitrateKbps: 6000 }));
  await accept(live({ ...metrics, elapsed_ms: 1500, actual_fps: null, actual_bitrate_kbps: null }, { effectiveVideoBitrateKbps: 6000 }));
  await accept(live({ ...metrics, elapsed_ms: 2000 }, { effectiveVideoBitrateKbps: 6000 }));

  const table = within(modal().getByRole("table", { name: "配信ドロップ内訳" }));
  const labels = ["合計", "レンダー", "エンコード", "ネットワーク", "原因未特定"];
  expect(table.getAllByRole("rowheader").map((cell) => cell.textContent)).toEqual(labels);
  labels.forEach((label, index) => {
    const header = table.getByRole("rowheader", { name: label });
    expect(within(header.closest("tr")!).getByRole("cell").textContent).toBe(["11", "3", "2", "—", "6"][index]);
  });
  for (const name of chartNames) {
    expect(chart(name)).toHaveAttribute("viewBox", "0 0 120 32");
    const actual = [...chart(name).querySelectorAll('circle[data-series="actual"]')];
    expect(actual.map((node) => node.getAttribute("cx"))).toEqual(["0", "120"]);
    expect(actual.every((node) => node.getAttribute("r") === "1")).toBe(true);
    const target = chart(name).querySelectorAll('polyline[data-series="target"]');
    expect(target).toHaveLength(1);
    expect(target[0]).toHaveAttribute("points", "0,0 60,0 120,0");
  }
  expect(modal().getByText("実測 FPS: 30.0 fps")).toBeVisible();
  expect(modal().getByText("目標ビットレート: 6000 kbps")).toBeVisible();
  await accept(idle);
  expect(modal().getByText("実測 FPS: —")).toBeVisible();
  expect(modal().getByText("実測ビットレート: —")).toBeVisible();
  view.unmount();
  await resetStudio(api);
  render(<StatusBar />);
  fireEvent.click(opener());
  for (const name of chartNames) expect(chart(name).querySelector("[data-series]")).toBeNull();
});

it("enables single retry only for retryAvailable and handles a rejected command", async () => {
  const { accept, retry } = await storeHarness();
  render(<StatusBar />);
  fireEvent.click(opener());
  const legacy = waiting();
  delete legacy.retryAvailable;
  for (const snapshot of [legacy, waiting({ retryAvailable: false })]) {
    await accept(snapshot);
    expect(retryButton()).toBeDisabled();
  }
  await accept(waiting({ retryAvailable: true }));
  expect(retryButton()).toBeEnabled();
  const pending = deferred<OutputStatus>();
  retry.mockReturnValueOnce(pending.promise);
  fireEvent.click(retryButton());
  await waitFor(() => expect(retry.mock.calls).toEqual([[]]));
  expect(retryButton()).toBeDisabled();
  fireEvent.click(retryButton());
  expect(retry).toHaveBeenCalledTimes(1);
  await act(async () => { pending.reject(new Error(RAW_ERROR)); });
  expect(await modal().findByRole("alert", { name: "配信ヘルス操作エラー" })).toHaveTextContent(/^再接続を要求できませんでした$/);
  expect(dialog()).toBeVisible();
  expect(retryButton()).toBeEnabled();
  noLeaks(dialog().textContent ?? "");

  retry.mockResolvedValueOnce(waiting({ nextRetryInMs: 0, retryAvailable: false }));
  await act(async () => { fireEvent.click(retryButton()); });
  expect(result()).toHaveTextContent(/^再接続を要求しました$/);
  expect(modal().getByText("待機時間: 0 ms")).toBeVisible();
  expect(retryButton()).toBeDisabled();
});

it("scopes retry to the eligible target and preserves ordinal accessible names", async () => {
  const { accept, retry } = await storeHarness();
  const rows = [
    row("t1"),
    row("t2", { live: false, retry_available: true, last_error_code: "connection_failed", last_error: RAW_ERROR }),
    row("t3", { live: false, reconnecting: true, retry_available: false, next_retry_in_ms: 0 }),
  ];
  const output = live({}, { singleStreamLive: false, streamTargets: rows });
  await accept(output);
  render(<StatusBar />);
  fireEvent.click(opener());
  const list = within(modal().getByRole("list", { name: "配信先一覧" }));
  const buttons = rows.map((target, i) => {
    const ordinal = i + 1;
    const item = list.getByRole("listitem", { name: `配信先 ${ordinal}` });
    expect(item).toHaveAccessibleName(`配信先 ${ordinal}`);
    noLeaks(item.getAttribute("aria-label") ?? "", [target.id, target.name, target.endpoint!]);
    return within(item).getByRole("button", { name: `配信先 ${ordinal} を再接続` });
  });
  expect(buttons[0]).toBeDisabled();
  expect(buttons[1]).toBeEnabled();
  expect(buttons[2]).toBeDisabled();
  expect(modal().queryByRole("button", { name: "配信を再接続" })).toBeNull();
  expect(list.getByRole("listitem", { name: "配信先 2" })).toHaveTextContent("配信エラー");
  noLeaks(dialog().textContent ?? "");

  const response = deferred<OutputStatus>();
  retry.mockReturnValueOnce(response.promise);
  fireEvent.click(buttons[1]!);
  await waitFor(() => expect(retry.mock.calls).toEqual([["t2"]]));
  expect(buttons[1]).toBeDisabled();
  const updated = {
    ...rows[1]!, reconnecting: true, reconnect_attempts: 1, next_retry_in_ms: 0, retry_available: false,
  };
  await act(async () => { response.resolve({ ...output, streamTargets: [rows[0]!, updated, rows[2]!] }); });
  await waitFor(() => expect(state().output?.streamTargets).toEqual([rows[0], updated, rows[2]]));
  expect(buttons[1]).toBeDisabled();
  expect(list.getByRole("listitem", { name: "配信先 2" })).toHaveTextContent("待機時間: 0 ms");
});

function clipboard(writeText: ((value: string) => Promise<void>) | undefined) {
  // userEvent installs an own clipboard getter in jsdom.
  const descriptor = Object.getOwnPropertyDescriptor(navigator, "clipboard");
  Object.defineProperty(navigator, "clipboard", { configurable: true, value: writeText && { writeText } });
  return () => {
    if (descriptor) Object.defineProperty(navigator, "clipboard", descriptor);
    else Reflect.deleteProperty(navigator, "clipboard");
  };
}

function downloads() {
  const create = vi.fn((_blob: Blob) => "blob:stream-health-test");
  vi.stubGlobal("URL", class extends URL {
    static createObjectURL = create;
    static revokeObjectURL = vi.fn();
  });
  const filenames: string[] = [];
  const click = vi.spyOn(HTMLAnchorElement.prototype, "click").mockImplementation(function (this: HTMLAnchorElement) {
    filenames.push(this.download);
  });
  return { create, click, filenames };
}

function blobBytes(blob: Blob): Promise<Uint8Array> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => resolve(new Uint8Array(reader.result as ArrayBuffer));
    reader.onerror = () => reject(reader.error);
    reader.readAsArrayBuffer(blob);
  });
}

it("copies and downloads each fresh diagnostic bundle with exact bytes", async () => {
  const { exportBundle } = await storeHarness();
  const copied = vi.fn(async (_json: string) => {});
  const restore = clipboard(copied);
  const download = downloads();
  try {
    render(<StatusBar />);
    fireEvent.click(opener());
    const first = deferred<string>();
    exportBundle.mockReturnValueOnce(first.promise);
    fireEvent.click(copyButton());
    expect(copyButton()).toBeDisabled();
    expect(downloadButton()).toBeDisabled();
    const copyBytes = '{ "id": 1, "text": "猫" }\n';
    await act(async () => { first.resolve(copyBytes); });
    expect(copied.mock.calls).toEqual([[copyBytes]]);
    expect(download.create).not.toHaveBeenCalled();
    expect(result()).toHaveTextContent(/^診断 JSON をコピーしました$/);

    const second = deferred<string>();
    exportBundle.mockReturnValueOnce(second.promise);
    fireEvent.click(downloadButton());
    expect(copyButton()).toBeDisabled();
    expect(downloadButton()).toBeDisabled();
    expect(resultOrNull()).toBeNull();
    const downloadBytes = '{"text":"é","id":2}\r\n';
    await act(async () => { second.resolve(downloadBytes); });
    expect(exportBundle.mock.calls).toEqual([[], []]);
    expect(copied).toHaveBeenCalledTimes(1);
    expect(download.create).toHaveBeenCalledTimes(1);
    expect(download.filenames).toEqual(["flat-stream-diagnostic.json"]);
    const blob = download.create.mock.calls[0]![0];
    expect(blob.type).toBe("application/json");
    expect(await blobBytes(blob)).toEqual(new TextEncoder().encode(downloadBytes));
    expect(result()).toHaveTextContent(/^診断 JSON をダウンロードしました$/);
    expect(copyButton()).toBeEnabled();
    expect(downloadButton()).toBeEnabled();
  } finally {
    restore();
  }
});

const resultOrNull = () => modal().queryByRole("status", { name: "配信ヘルス操作結果" });

it("shows safe export clipboard and download errors without leaking bytes", async () => {
  const { exportBundle } = await storeHarness();
  const copied = vi.fn().mockRejectedValue(new Error(RAW_ERROR));
  const restore = clipboard(copied);
  const download = downloads();
  const bundle = '{"private_bundle_92":"data"}';
  const safeAlert = (message: string) => {
    expect(alert().textContent).toBe(message);
    expect(resultOrNull()).toBeNull();
    expect(dialog()).toBeVisible();
    expect(copyButton()).toBeEnabled();
    expect(downloadButton()).toBeEnabled();
    noLeaks(dialog().textContent ?? "", [...NEEDLES, bundle, "private_bundle_92"]);
  };
  try {
    render(<StatusBar />);
    fireEvent.click(opener());
    exportBundle.mockRejectedValueOnce(new Error(RAW_ERROR));
    await act(async () => { fireEvent.click(copyButton()); });
    safeAlert("安全な診断バンドルを作成できませんでした");
    expect(copied).not.toHaveBeenCalled();
    expect(download.create).not.toHaveBeenCalled();
    expect(download.click).not.toHaveBeenCalled();

    exportBundle.mockResolvedValue(bundle);
    await act(async () => { fireEvent.click(copyButton()); });
    safeAlert("診断 JSON をコピーできませんでした");
    expect(copied.mock.calls).toEqual([[bundle]]);
    const restoreAbsent = clipboard(undefined);
    try {
      await act(async () => { fireEvent.click(copyButton()); });
      safeAlert("診断 JSON をコピーできませんでした");
      expect(copied).toHaveBeenCalledTimes(1);
    } finally {
      restoreAbsent();
    }

    download.create.mockImplementationOnce(() => { throw new Error(RAW_ERROR); });
    await act(async () => { fireEvent.click(downloadButton()); });
    safeAlert("診断 JSON をダウンロードできませんでした");
    expect(exportBundle).toHaveBeenCalledTimes(4);
    expect(download.create).toHaveBeenCalledTimes(1);
    expect(download.click).not.toHaveBeenCalled();
  } finally {
    restore();
  }
});

it("discards deferred export and retry feedback from a closed or replaced dialog", async () => {
  const { accept, retry, exportBundle } = await storeHarness();
  const copied = vi.fn(async (_json: string) => {});
  const restore = clipboard(copied);
  try {
    await accept(waiting({ retryAvailable: true }));
    const first = render(<StatusBar />);
    fireEvent.click(opener());
    const pendingCopy = deferred<string>();
    exportBundle.mockReturnValueOnce(pendingCopy.promise);
    fireEvent.click(copyButton());
    expect(exportBundle).toHaveBeenCalledTimes(1);
    fireEvent.click(closeButton());
    fireEvent.click(opener());
    await act(async () => { pendingCopy.resolve('{"private_bundle_92":1}'); });
    expect(copied).not.toHaveBeenCalled();
    expect(resultOrNull()).toBeNull();
    expect(modal().queryByRole("alert")).toBeNull();

    const pendingRetry = deferred<OutputStatus>();
    retry.mockReturnValueOnce(pendingRetry.promise);
    fireEvent.click(retryButton());
    await waitFor(() => expect(retry).toHaveBeenCalledTimes(1));
    first.unmount();
    render(<StatusBar />);
    fireEvent.click(opener());
    await act(async () => { pendingRetry.reject(new Error(RAW_ERROR)); });
    expect(modal().queryByRole("alert")).toBeNull();
    expect(resultOrNull()).toBeNull();
    noLeaks(dialog().textContent ?? "", [...NEEDLES, "private_bundle_92"]);
  } finally {
    restore();
  }
});

const request = (id: string, url: string): StreamTargetRequest => ({
  id, url, name: `Private name ${id}`, enabled: true, platform: "custom", orientation: "landscape",
});

it("enforces browser retry selection and keeps failed targets scoped", async () => {
  const selection = async () => {
    const before = await api.getOutputStats();
    await expect(api.retryStreamReconnect("secret-id")).rejects.toStrictEqual(new Error("Unknown stream target"));
    expect(await api.retryStreamReconnect()).toEqual(before);
  };
  await selection();
  await api.startStreaming(CONFIG_URL);
  await selection();
  await api.stopStreaming();

  await api.startMultiStream([request("t1", CONFIG_URL), request("t2", "rtmp://bad.invalid/live/opaque-key")]);
  let terminal!: OutputStatus;
  await waitFor(async () => {
    terminal = await api.getOutputStats();
    expect(terminal.streamTargets?.[1]).toMatchObject({
      id: "t2", live: false, reconnecting: false, reconnect_attempts: 0, retry_available: true,
      next_retry_in_ms: null, last_error_code: "connection_failed", last_error: "Connection failed",
    });
  });
  expect(terminal.streamTargets?.[0]).toMatchObject({ id: "t1", live: true });
  await expect(api.retryStreamReconnect(null)).rejects.toStrictEqual(new Error("A stream target is required"));
  expect(await api.retryStreamReconnect("t1")).toEqual(terminal);
  const after = await api.retryStreamReconnect("t2");
  expect(after.streamTargets?.[0]).toEqual(terminal.streamTargets?.[0]);
  expect(after.streamTargets?.[1]).toMatchObject({
    live: false, reconnecting: false, reconnect_attempts: 1, next_retry_in_ms: null,
    retry_available: true, last_error: "Connection failed", last_error_code: "connection_failed",
  });
  noLeaks(JSON.stringify(after), [...NEEDLES, "opaque-key", "secret-id"], after);
  await api.stopStreamTarget("t2");
  await expect(api.retryStreamReconnect("t2")).rejects.toStrictEqual(new Error("Unknown stream target"));
  await api.stopStreaming();
  expect(await api.retryStreamReconnect()).toMatchObject({
    streaming: { live: false }, singleStreamLive: false, reconnecting: false,
    reconnectAttempts: 0, nextRetryInMs: null, retryAvailable: false,
  });
  expect((await api.getOutputStats()).streamTargets ?? []).toEqual([]);
});

it("exports browser diagnostics with the injected clock and runtime endpoint", async () => {
  const invoke = vi.fn();
  const fetch = vi.fn();
  vi.stubGlobal("__TAURI_INTERNALS__", { invoke });
  vi.stubGlobal("fetch", fetch);
  await api.updateOutputConfig({ ...(await api.getProject()).output, rtmp_url: CONFIG_URL });
  await api.startStreaming(SINGLE_URL);
  const output = await api.getOutputStats();
  const control = await api.getStudioMode();
  const project = await api.exportProjectJson();
  const storageWrites = vi.spyOn(Storage.prototype, "setItem");
  const removeWrites = vi.spyOn(Storage.prototype, "removeItem");
  const start = vi.spyOn(api, "startStreaming");
  const startMulti = vi.spyOn(api, "startMultiStream");
  const raw = await api.exportDiagnosticBundle();
  const bundle = JSON.parse(raw);
  expect(bundle).toMatchObject({
    schema_version: 1, exported_at_ms: FIXED_TIME, os: "browser",
    app: { name: "Flat Stream", version: packageMetadata.version, mode: "browser" },
    output_settings: { endpoint: "rtmp://[REDACTED]" },
    output_status: {
      single_stream_endpoint: "srt://[REDACTED]",
      streaming: { live: true, actual_fps: null, actual_bitrate_kbps: null },
    },
  });
  noLeaks(raw, [...NEEDLES, ...OMITTED], bundle);
  for (const spy of [invoke, fetch, storageWrites, removeWrites, start, startMulti]) {
    expect(spy).not.toHaveBeenCalled();
  }
  expect(await api.getOutputStats()).toEqual(output);
  expect(await api.getStudioMode()).toEqual(control);
  expect(await api.exportProjectJson()).toBe(project);
  now = NaN;
  await expect(api.exportDiagnosticBundle()).rejects.toStrictEqual(new Error(SAFE_EXPORT_ERROR));
});

async function diagnosticInput(): Promise<DiagnosticBundleInput> {
  const { output } = await api.getProject();
  return {
    mode: "desktop", os: "linux", appVersion: "0.4.0", exportedAtMs: FIXED_TIME,
    capabilities: null,
    renderer: {
      preference: "cpu", backend: "software", gpuErrorCount: 0,
      adapterName: null, adapterBackend: null, deviceType: null, fallbackReason: null,
    },
    outputSettings: {
      ...output, ...references, width: 160, height: 90, audio_bitrate_kbps: 128,
      video_codec: "h264", audio_codec: "aac", encoder: "x264", rate_control: "cbr",
      record_format: "mp4", dynamic_bitrate: true, rtmp_url: CONFIG_URL,
    },
    outputStatus: {
      ...idle, activeEncoder: "x264", effectiveVideoBitrateKbps: 5000,
      recordingPaused: false, replayBufferActive: false, textureShareLive: false,
      virtualCameraLive: false, streamingAdjusting: false, singleStreamLive: false,
      reconnecting: false, reconnectAttempts: 0, nextRetryInMs: null, retryAvailable: false,
      recordingError: RAW_ERROR, streamingError: RAW_ERROR, streamingErrorCode: "connection_failed",
      streaming: {
        ...idle.streaming, live: true, video_frames: 90, audio_blocks: 90, video_bytes: 100000,
        audio_bytes: 5000, bytes_written: 105000, dropped_frames: 10,
        started_at_ms: 1699999999999, elapsed_ms: 3000, render_dropped_frames: 2,
        encode_dropped_frames: 3, network_dropped_frames: 1, actual_fps: 29.5, actual_bitrate_kbps: 1600,
      },
      streamTargets: [row("private_target_92", {
        name: "Private target 92", endpoint: TARGET_URL, effective_video_bitrate_kbps: 5000,
        adjusting: false, dropped_frames: 10, elapsed_ms: 3000, reconnecting: false,
        reconnect_attempts: 0, next_retry_in_ms: null, retry_available: false, last_error: RAW_ERROR,
        last_error_code: "connection_failed", render_dropped_frames: 2, encode_dropped_frames: 3,
        network_dropped_frames: 1, actual_fps: 29.5, actual_bitrate_kbps: 1600,
      })],
    },
    singleStreamUrl: SINGLE_URL,
    streamTargetUrls: [TARGET_URL],
    secretCandidates: NEEDLES,
  };
}

function expectShape(actual: unknown, expected: unknown) {
  if (Array.isArray(expected)) {
    expect(Array.isArray(actual)).toBe(true);
    for (const value of actual as unknown[]) if (expected.length) expectShape(value, expected[0]);
  } else if (expected !== null && typeof expected === "object") {
    const object = actual as Record<string, unknown>;
    expect(Object.keys(object).sort()).toEqual(Object.keys(expected).sort());
    for (const [key, value] of Object.entries(expected)) expectShape(object[key], value);
  }
}

it("projects an exact snake case allowlist and omits raw secrets titles and urls", async () => {
  const input = await diagnosticInput();
  const sourceRows = input.outputStatus.streamTargets!;
  const outputStatus = {
    ...input.outputStatus,
    captureKeys: { "capture-private-92": "Payroll Window 92" },
    recordingPath: "/tmp/record-private-92.mp4",
    recording: { ...input.outputStatus.recording, warning: "warning-private-92" },
    streamTargets: [
      ...sourceRows,
      { ...sourceRows[0]!, id: "waiting-private-92", name: "Payroll Window 92", live: false, reconnecting: true },
      { ...sourceRows[0]!, id: "terminal-private-92", name: RAW_ERROR, live: false, retry_available: true },
    ],
  };
  const caps = await api.getSystemCapabilities();
  const raw = buildDiagnosticBundle({
    ...input, outputStatus, streamTargetUrls: [TARGET_URL, null, "srt://host.example:99999"],
    renderer: { ...input.renderer!, adapterName: "adapter-private-92", fallbackReason: "fallback-private-92" },
    capabilities: {
      ...caps, ffmpegAvailable: true, availableEncoders: ["x264", "unrecognized" as "x264", "x264", "nvenc"],
    },
  });
  const bundle = JSON.parse(raw);
  expectShape(bundle, golden);
  noLeaks(raw, [...NEEDLES, ...OMITTED, "waiting-private-92", "terminal-private-92", "unrecognized"], bundle);
  expect(bundle).toMatchObject({
    schema_version: 1, exported_at_ms: FIXED_TIME,
    capabilities: { ffmpeg_available: true, available_encoders: ["x264", "nvenc"] },
    renderer: golden.renderer, active_encoder: "x264",
    output_settings: golden.output_settings,
    output_status: {
      single_stream_endpoint: "srt://[REDACTED]",
      recording_error: { code: "output_error", message: "[REDACTED]" },
      streaming_error: { code: "connection_failed", message: "Connection failed" },
    },
  });
  expect(bundle.stream_targets).toEqual([
    golden.stream_targets[0],
    expect.objectContaining({ target_index: 2, live: false, reconnecting: true, endpoint: null }),
    expect.objectContaining({ target_index: 3, live: false, retry_available: true, endpoint: null }),
  ]);
  expect(JSON.parse(buildDiagnosticBundle({
    ...input, outputSettings: { ...input.outputSettings, rtmp_url: "http://invalid.example/live" },
  })).output_settings.endpoint).toBeNull();
});

it("fails closed for normalized secret collisions and invalid required integers", async () => {
  const input = await diagnosticInput();
  const failure = () => new Error(SAFE_EXPORT_ERROR);
  for (const candidate of [
    "schema_version", '"schema_version"', "Flat%20Stream", "Flat%2520Stream", "  Flat Stream  ", "Connection%20failed",
    "%e9%85%8d%e4%bf%a1", // Prefix of the typed stop-unconfirmed message.
  ]) {
    const outputStatus = candidate.startsWith("%e9")
      ? { ...input.outputStatus, streamingErrorCode: "stop_unconfirmed" as const }
      : input.outputStatus;
    expect(() => buildDiagnosticBundle({ ...input, outputStatus, secretCandidates: [candidate] })).toThrow(failure());
  }
  const escaped = ['Quote"and\\slash92', 'Quote\\"and\\\\slash92', "%e7%a7%98%e5%af%86", "秘密"];
  const output = buildDiagnosticBundle({ ...input, secretCandidates: ["", " ", "\u00a0", "\ufeff", ...escaped] });
  noLeaks(output, [...NEEDLES, ...escaped], JSON.parse(output));
  for (const invalid of INVALID_NUMBERS) {
    expect(() => buildDiagnosticBundle({ ...input, exportedAtMs: invalid as number })).toThrow(failure());
    expect(() => buildDiagnosticBundle({
      ...input, outputStatus: {
        ...input.outputStatus, streaming: { ...input.outputStatus.streaming, video_frames: invalid as number },
      },
    })).toThrow(failure());
  }
  for (const invalid of [NaN, Infinity, -Infinity, -1, "12"]) {
    const number = invalid as number;
    const raw = buildDiagnosticBundle({
      ...input, exportedAtMs: 0, outputStatus: {
        ...input.outputStatus, nextRetryInMs: number,
        streaming: {
          ...input.outputStatus.streaming, video_frames: 0, actual_fps: number, actual_bitrate_kbps: 0,
          render_dropped_frames: Number.MAX_SAFE_INTEGER + 1, encode_dropped_frames: number, network_dropped_frames: 0,
        },
      },
    });
    const parsed = JSON.parse(raw);
    expect(parsed.exported_at_ms).toBe(0);
    expect(parsed.output_status.next_retry_in_ms).toBeNull();
    expect(parsed.output_status.streaming).toMatchObject({
      video_frames: 0, actual_fps: null, actual_bitrate_kbps: 0,
      render_dropped_frames: null, encode_dropped_frames: null, network_dropped_frames: 0,
    });
    noLeaks(raw, NEEDLES, parsed);
  }
});

it("matches the native diagnostic projection fixture exactly", async () => {
  const raw = buildDiagnosticBundle(await diagnosticInput());
  const bundle = JSON.parse(raw);
  expect(bundle).toEqual(golden);
  noLeaks(raw, [...NEEDLES, ...OMITTED], bundle);
});
