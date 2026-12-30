import { afterEach, expect, it, vi } from "vitest";
import { createBrowserApi } from "../lib/browserEngine";
import { buildDiagnosticBundle, EXPORT_FAILURE } from "../lib/diagnostics";
import { targetRate } from "../lib/streamTelemetry";
import { resetStudio, useStudio } from "../store/studio";

afterEach(() => {
  vi.restoreAllMocks();
});

async function queueRetry() {
  const api = createBrowserApi();
  await resetStudio(api);
  const retry = vi.spyOn(api, "retryStreamReconnect").mockResolvedValue(await api.getOutputStats());
  let release!: () => void;
  const blocked = new Promise<void>((resolve) => { release = resolve; });
  const save = vi.spyOn(api, "setStreamTargets").mockImplementationOnce(async () => {
    await blocked;
    return [];
  });
  const studio = useStudio.getState();
  const saving = studio.saveStreamTargets([]);
  await vi.waitFor(() => expect(save).toHaveBeenCalledOnce());
  const queued = studio.retryStreamReconnect();
  return { studio, retry, release, saving, queued };
}

const state = useStudio.getState;

async function pollRecordingWarning() {
  const api = createBrowserApi();
  await resetStudio(api);
  const stats = await api.getOutputStats();
  const stopped = { ...stats, recordingError: "Encoder failed" };
  const poll = vi.spyOn(api, "getOutputStats")
    .mockResolvedValueOnce({ ...stopped, recording: { ...stats.recording, live: true } })
    .mockResolvedValue(stopped);
  await state().pollOutput();
  return { poll, stopped };
}

it("reports a recording warning as an interruption exactly once when recording stops unexpectedly", async () => {
  const { poll, stopped } = await pollRecordingWarning();
  poll.mockResolvedValue({ ...stopped, recordingInterrupted: true });
  const warning = { tone: "info", message: "Encoder failed" };
  expect(state().toasts).toMatchObject([warning]);

  await state().pollOutput();
  const interruption = { tone: "error", message: "録画が中断しました: Encoder failed" };
  expect(state().toasts).toMatchObject([warning, interruption]);

  await state().pollOutput();
  expect(state().toasts).toMatchObject([warning, interruption]);
});

it("keeps a retained warning informational after an external stop", async () => {
  await pollRecordingWarning();
  await state().pollOutput();
  expect(state().output?.recording.live).toBe(false);
  expect(state().toasts).toMatchObject([{ tone: "info", message: "Encoder failed" }]);
});

it.each([{}, { recordingInterrupted: false }])(
  "does not mistake a warning first seen at clean external stop for a failure (%j)",
  async (flags) => {
    const api = createBrowserApi();
    await resetStudio(api);
    const stats = await api.getOutputStats();
    const stopped = { ...stats, recordingError: "Encoder failed", ...flags };
    vi.spyOn(api, "getOutputStats")
      .mockResolvedValueOnce({ ...stats, recording: { ...stats.recording, live: true } })
      .mockResolvedValueOnce(stopped)
      .mockResolvedValue({ ...stopped, recordingInterrupted: true });

    await state().pollOutput();
    await state().pollOutput();
    expect(state().output?.recording.live).toBe(false);
    expect(state().toasts).toHaveLength(0);

    // Finalization can fail after the first stopped snapshot, with the same message.
    await state().pollOutput();
    await state().pollOutput();
    expect(state().toasts).toMatchObject([{ tone: "error", message: "録画が中断しました: Encoder failed" }]);
  },
);

it.each(["Encoder failed", "Finalization warning"])(
  "remembers a manual stop when the periodic poll supersedes the final poll (%s)",
  async (recordingError) => {
    const { poll, stopped } = await pollRecordingWarning();
    const stop = vi.spyOn(state().api, "stopRecording").mockResolvedValue(stopped.recording);
    let resolveA!: () => void;
    let resolveB!: () => void;
    poll.mockClear()
      .mockImplementationOnce(() => new Promise(resolve => { resolveA = () => resolve(stopped); }))
      .mockImplementationOnce(() => new Promise(resolve => { resolveB = () => resolve({ ...stopped, recordingError }); }));

    const toggle = state().toggleRecording();
    await vi.waitFor(() => expect(poll).toHaveBeenCalledOnce());
    const periodic = state().pollOutput();
    resolveA();
    await toggle;
    expect(state().pending.recording).toBe(false);
    expect(state().output?.recording.live).toBe(true);
    await state().toggleRecording();
    expect(stop).toHaveBeenCalledOnce();
    resolveB();
    await periodic;
    expect(state().output?.recording.live).toBe(false);
    expect(state().toasts).toMatchObject([{ tone: "info" }, { tone: "success" }]);
  },
);

it("does not report a retained recording warning as an interruption after a manual stop", async () => {
  await pollRecordingWarning();
  vi.spyOn(state().api, "stopRecording").mockResolvedValue({ ...state().output!.recording, live: false });
  await state().toggleRecording();
  await state().pollOutput();
  expect(state().toasts).toMatchObject([{ tone: "info" }, { tone: "success" }]);
});

it.each([
  ["stopStreaming", () => state().stopStreaming()],
  ["stopStreamTarget", () => state().stopStreamTarget("t1")],
  ["startStreaming", () => state().startStreaming("rtmp://example.com/live/key", {})],
  ["startMultiStream", () => state().startMultiStream([])],
] as const)("skips a queued retry when %s is requested before dispatch", async (_, act) => {
  const { retry, release, saving, queued } = await queueRetry();
  const action = act();
  release();
  await Promise.all([saving, queued, action]);
  expect(retry).not.toHaveBeenCalled();
});

it("still dispatches a queued retry after a background poll", async () => {
  const { studio, retry, release, saving, queued } = await queueRetry();
  await studio.pollOutput();
  release();
  await Promise.all([saving, queued]);
  expect(retry).toHaveBeenCalledOnce();
});

async function diagnosticInput() {
  const api = createBrowserApi();
  return {
    mode: "browser" as const,
    os: "browser" as const,
    exportedAtMs: 0,
    appVersion: "1.0.0-sk-Flat.AIzaFlat",
    outputSettings: (await api.getProject()).output,
    outputStatus: await api.getOutputStats(),
  };
}

it("validates reduced authorities and normalizes supported schemes", async () => {
  const input = await diagnosticInput();
  for (const [singleStreamUrl, expected] of [
    ["RTMP://example.com:1/live/private92", "rtmp://[REDACTED]"],
    ["RtMpS://alice:secret92@[::1]:65535/live/private92", "rtmps://[REDACTED]"],
    ["SRT://[::ffff:192.0.2.1]:9000", "srt://[REDACTED]"],
    ["https://example.com", null],
    ["rtmp://:1", null],
    ["rtmp://bad!host", null],
    ["rtmp://host:", null],
    ["rtmp://host:0", null],
    ["rtmp://host:99999", null],
    ["rtmp://host:abc", null],
    ["rtmp://host:+1", null],
    ["rtmp://[:::bad]", null],
    ["srt://[::1]:65536", null],
  ] as const) {
    const bundle = JSON.parse(buildDiagnosticBundle({ ...input, singleStreamUrl }));
    expect(bundle.output_status.single_stream_endpoint, singleStreamUrl).toBe(expected);
  }
});

it.each(["recording", "streaming"] as const)("scans %s warnings before export", async (kind) => {
  const input = await diagnosticInput();
  for (const warning of ["api_key=Flat", 'bad key "sk-Flat"', "AIzaFlat."]) {
    input.outputStatus[kind] = { ...input.outputStatus[kind], warning };
    expect(() => buildDiagnosticBundle(input)).toThrow(EXPORT_FAILURE);
  }
});

it("uses the configured target for a non-adaptive single stream", async () => {
  const api = createBrowserApi();
  const { output } = await api.getProject();
  await api.updateOutputConfig({ ...output, dynamic_bitrate: false, video_bitrate_kbps: 6000 });
  await api.startStreaming("rtmp://example.com/live/private92");
  const status = await api.getOutputStats();
  expect(status.singleStreamLive).toBe(true);
  expect(status.effectiveVideoBitrateKbps).toBeUndefined();
  expect(targetRate(status, 6000)).toBe(6000);
  await api.stopStreaming();
});
