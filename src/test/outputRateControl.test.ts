import { expect, it } from "vitest";
import { createBrowserApi } from "../lib/browserEngine";
import { codecError, effectiveRecordingConfig } from "../lib/codecs";
import { defaultOutput, defaultRecordingEncoder } from "../lib/presets";
import { parseOutput, parseProject, serializeProject } from "../lib/projectJson";
import type { OutputConfig } from "../lib/types";

const streamUrl = "rtmps://example.test/live/acceptance";
const rateKeys = ["rate_control", "max_bitrate_kbps", "bufsize_kbps", "crf_or_qp", "recording_encoder"] as const;

const recordingDefaults = {
  encoder: "auto",
  video_codec: "h264",
  audio_codec: "aac",
  encoder_preset: "veryfast",
  rate_control: "cbr",
  video_bitrate_kbps: 6000,
  audio_bitrate_kbps: 160,
  keyframe_interval_secs: 2,
} as const;

function load(output: unknown) {
  return parseProject(JSON.stringify({ output }));
}

function savedOutput(project: ReturnType<typeof parseProject>) {
  return (JSON.parse(serializeProject(project)) as { output: Record<string, unknown> }).output;
}

it("loads legacy output and omits default rate control keys", () => {
  const legacy = { video_bitrate_kbps: 4500, record_path: "custom recording.mp4" };
  for (const output of [
    legacy,
    { ...legacy, rate_control: "cbr", max_bitrate_kbps: null, bufsize_kbps: null, crf_or_qp: null, recording_encoder: null },
  ]) {
    const project = load(output);
    expect(project.output.rate_control ?? "cbr").toBe("cbr");
    expect(project.output).toMatchObject(legacy);
    const saved = savedOutput(project);
    expect(saved).toMatchObject(legacy);
    for (const key of rateKeys) {
      expect(project.output).not.toHaveProperty(key);
      expect(saved).not.toHaveProperty(key);
    }
  }
  const defaults = defaultOutput();
  expect(defaults).toMatchObject({ fps: 60, video_bitrate_kbps: 6000 });
  const project = { ...load({}), output: defaults };
  for (const key of rateKeys) {
    expect(defaults).not.toHaveProperty(key);
    expect(savedOutput(project)).not.toHaveProperty(key);
  }
  expect(savedOutput({ ...project, output: { ...defaults, rate_control: "cbr", recording_encoder: recordingDefaults } }))
    .toMatchObject({ recording_encoder: {} });
  expect(savedOutput({ ...project, output: { ...defaults, rate_control: "cbr" } })).not.toHaveProperty("rate_control");
  expect(defaultRecordingEncoder()).toEqual(recordingDefaults);
});

it("clamps streaming and recording rate control independently", () => {
  const project = load({
    rate_control: "cbr",
    video_bitrate_kbps: 0,
    max_bitrate_kbps: 2,
    bufsize_kbps: 500000,
    crf_or_qp: 255,
    audio_bitrate_kbps: 0,
    keyframe_interval_secs: 0,
    encoder_preset: "VERYFAST",
    recording_encoder: {
      rate_control: "vbr",
      video_bitrate_kbps: 200000,
      max_bitrate_kbps: 200000,
      bufsize_kbps: 50,
      crf_or_qp: 0,
      audio_bitrate_kbps: 3000,
      keyframe_interval_secs: 20,
      encoder_preset: " SLOW ",
    },
  });
  expect(project.output.rate_control ?? "cbr").toBe("cbr");
  expect(project.output).toMatchObject({
    video_bitrate_kbps: 100,
    max_bitrate_kbps: 100,
    bufsize_kbps: 400000,
    crf_or_qp: 51,
    audio_bitrate_kbps: 16,
    keyframe_interval_secs: 1,
    encoder_preset: "veryfast",
    recording_encoder: {
      rate_control: "vbr",
      video_bitrate_kbps: 199999,
      max_bitrate_kbps: 200000,
      bufsize_kbps: 100,
      crf_or_qp: 0,
      audio_bitrate_kbps: 2048,
      keyframe_interval_secs: 10,
    },
  });
  expect(project.output.recording_encoder).not.toHaveProperty("encoder_preset");
  expect(effectiveRecordingConfig(project.output).encoder_preset).toBe("veryfast");
  expect(parseOutput(JSON.parse(JSON.stringify(project.output)))).toEqual(project.output);
  expect(parseProject(serializeProject(project)).output).toEqual(project.output);

  for (const max_bitrate_kbps of [10, 6000]) {
    const vbr = { rate_control: "vbr", video_bitrate_kbps: 6000, max_bitrate_kbps };
    expect(parseOutput({ ...vbr, recording_encoder: vbr })).toMatchObject({
      max_bitrate_kbps: 6001,
      recording_encoder: { max_bitrate_kbps: 6001 },
    });
  }
});

it("rejects invalid rate control types before clamping", () => {
  const u32Fields = {
    video_bitrate_kbps: 200000,
    max_bitrate_kbps: 200000,
    bufsize_kbps: 400000,
    audio_bitrate_kbps: 2048,
    keyframe_interval_secs: 10,
  };

  for (const nested of [false, true]) {
    const wrap = (fields: string) => nested
      ? `{"output":{"recording_encoder":{${fields}}}}`
      : `{"output":{${fields}}}`;
    const prefix = nested ? "output.recording_encoder" : "output";
    const reject = (field: string, raw: string) => {
      expect(() => parseProject(wrap(`"${field}":${raw}`))).toThrow(`${prefix}.${field}`);
    };
    for (const raw of ['"CBR"', '"unknown"', "null"]) reject("rate_control", raw);
    for (const field of [...Object.keys(u32Fields), "crf_or_qp"]) {
      for (const raw of ['"23"', "-1", "23.5", "true", "[]", "{}", field === "crf_or_qp" ? "256" : "4294967296"]) {
        reject(field, raw);
      }
    }

    for (const [field, expected] of Object.entries(u32Fields)) {
      const project = parseProject(wrap(`"${field}":4294967295`));
      const profile = nested ? project.output.recording_encoder : project.output;
      expect(profile).toHaveProperty(field, expected);
    }
    for (const [raw, expected] of [["23.0", 23], ["23e0", 23], ["-0", 0]] as const) {
      const project = parseProject(wrap(`"crf_or_qp":${raw}`));
      const profile = nested ? project.output.recording_encoder : project.output;
      expect(Object.is(profile?.crf_or_qp, expected)).toBe(true);
      const saved = savedOutput(project);
      expect(nested ? saved.recording_encoder : saved).toHaveProperty("crf_or_qp", expected);
    }
  }

  for (const recording_encoder of [[], 1, true]) {
    expect(() => load({ recording_encoder })).toThrow("output.recording_encoder");
  }
  expect(() => load({ recording_encoder: { video_bitrate_kbps: null } }))
    .toThrow("output.recording_encoder.video_bitrate_kbps");
  const project = load({ recording_encoder: {
    bufsize_kbps: null, max_bitrate_kbps: null, crf_or_qp: null, unknown_key: 42,
  } });
  expect(project.output.recording_encoder).toEqual({});
  expect(savedOutput(project).recording_encoder).toEqual({});
});

it("resolves a whole recording profile and preserves legacy WebM inheritance", () => {
  const profile = {
    encoder: "nvenc",
    video_codec: "h264",
    audio_codec: "aac",
    encoder_preset: "slow",
    rate_control: "vbr",
    video_bitrate_kbps: 4500,
    max_bitrate_kbps: 7200,
    bufsize_kbps: 7100,
    crf_or_qp: 27,
    audio_bitrate_kbps: 192,
    keyframe_interval_secs: 3,
  } as const;
  const inherited = load({
    ...profile,
    record_format: "webm",
    record_path: "independent recording.webm",
    record_audio_tracks: 0x21,
    width: 1280,
    height: 720,
    fps: 30,
    audio_sample_rate: 44100,
    audio_channels: 1,
  }).output;
  for (const raw of [inherited, { ...inherited, recording_encoder: null }]) {
    const { output } = load(raw);
    expect(effectiveRecordingConfig(output)).toEqual({ ...output, video_codec: "vp9", audio_codec: "opus" });
    expect(codecError(output)).toBeUndefined();
  }

  const { max_bitrate_kbps, bufsize_kbps, crf_or_qp, ...withoutOptions } = inherited;
  const empty = load({ ...inherited, recording_encoder: {} });
  const effectiveEmpty = effectiveRecordingConfig(empty.output);
  expect({ ...effectiveEmpty, rate_control: effectiveEmpty.rate_control ?? "cbr" })
    .toEqual({ ...withoutOptions, ...recordingDefaults });
  expect(codecError(empty.output)).toMatch(/WebM.*(?:VP9|Opus)/);
  expect(savedOutput(empty).recording_encoder).toEqual({});
  expect(parseProject(serializeProject(empty)).output.recording_encoder).toEqual({});

  const partial = effectiveRecordingConfig({ ...inherited, recording_encoder: { crf_or_qp: 19 } });
  expect({ ...partial, rate_control: partial.rate_control ?? "cbr" })
    .toEqual({ ...withoutOptions, ...recordingDefaults, crf_or_qp: 19 });

  const recording = {
    encoder: "x264",
    video_codec: "av1",
    audio_codec: "opus",
    encoder_preset: "fast",
    rate_control: "cqp",
    video_bitrate_kbps: 3000,
    max_bitrate_kbps: 5000,
    bufsize_kbps: 5500,
    crf_or_qp: 0,
    audio_bitrate_kbps: 112,
    keyframe_interval_secs: 5,
  } as const;
  const input = load({ ...inherited, recording_encoder: recording }).output;
  const original = structuredClone(input);
  const resolved = effectiveRecordingConfig(input);
  expect(resolved).toEqual({ ...inherited, ...recording });
  expect(resolved.recording_encoder).toBeUndefined();
  expect(input).toEqual(original);
  expect(codecError(input)).toBeUndefined();

  const otherPair = { ...inherited, video_codec: "h265", audio_codec: "opus" } as const;
  expect(effectiveRecordingConfig(otherPair)).toEqual(otherPair);

  // Even a blank supplied URL chooses streaming. A trimmed, mixed-case SRT URL uses MPEG-TS.
  for (const url of ["", " \t ", streamUrl]) {
    expect(codecError(empty.output, url)).toBeUndefined();
    expect(codecError({ ...otherPair, recording_encoder: recording }, url)).toMatch(/RTMP|FLV/);
  }
  expect(codecError({ ...otherPair, recording_encoder: {} }, "  SrT://example.test:9000")).toBeUndefined();
  expect(codecError({ ...inherited, video_codec: "vp9", audio_codec: "opus" }, "  SrT://example.test:9000"))
    .toMatch(/SRT \(MPEG-TS\)/);
});

it("warns only for streaming CQP in preflight", async () => {
  const api = createBrowserApi();
  const project = await api.applyPreset("game_stream");
  const base = { ...project.output, rtmp_url: streamUrl };
  await api.updateOutputConfig(base);
  const baseline = await api.runPreflightCheck();
  expect(baseline.checks.find((check) => check.id === "ffmpeg")?.severity).toBe("fail");

  await api.updateOutputConfig({ ...base, rate_control: "cqp", video_bitrate_kbps: 100 });
  const report = await api.runPreflightCheck();
  const bitrateIndex = report.checks.findIndex((check) => check.id === "bitrate_fps");
  expect(bitrateIndex).toBeGreaterThanOrEqual(0);
  const bitrate = report.checks[bitrateIndex]!;
  expect(bitrate).toMatchObject({ detail: `${base.fps} fps / CQP / CRF`, severity: "pass" });
  expect(bitrate.hint ?? undefined).toBeUndefined();
  expect(report.checks.filter((check) => check.id === "stream_rate_control")).toHaveLength(1);
  expect(report.checks[bitrateIndex + 1]).toEqual({
    id: "stream_rate_control",
    label: "配信レート制御",
    severity: "warn",
    detail: "配信に CQP / CRF が設定されています",
    hint: "配信先が固定ビットレートを要求する場合は CBR を選択してください",
  });
  expect(report).toMatchObject({
    overall: "fail",
    warnCount: baseline.warnCount + 1,
    passCount: baseline.passCount,
    failCount: baseline.failCount,
  });
  await expect(api.startStreaming(streamUrl)).resolves.toMatchObject({ live: true });
  await api.stopStreaming();

  for (const rate_control of ["cbr", "vbr"] as const) {
    await api.updateOutputConfig({ ...base, rate_control, recording_encoder: { rate_control: "cqp" } });
    expect((await api.runPreflightCheck()).checks.some((check) => check.id === "stream_rate_control")).toBe(false);
  }
});

it("starts recording with the effective codecs and streaming with top-level codecs", async () => {
  const api = createBrowserApi();
  const project = await api.getProject();
  const base: OutputConfig = {
    ...project.output,
    record_format: "webm",
    record_path: "capture.webm",
    video_codec: "h264",
    audio_codec: "aac",
    rate_control: "vbr",
    video_bitrate_kbps: 6000,
  };
  await api.updateOutputConfig({ ...base, recording_encoder: {} });
  await expect(api.startRecording("capture.webm")).rejects.toMatch(/WebM.*(?:VP9|Opus)/);
  await expect(api.startStreaming(streamUrl)).resolves.toMatchObject({ live: true });
  await api.stopStreaming();

  await api.updateOutputConfig({
    ...base,
    recording_encoder: { video_codec: "vp9", audio_codec: "opus", rate_control: "cqp", video_bitrate_kbps: 3333 },
  });
  await expect(api.startRecording("capture.webm")).resolves.toMatchObject({ live: true });
  await expect(api.startStreaming(streamUrl)).resolves.toMatchObject({ live: true });
  await api.stopRecording();
  await api.stopStreaming();

  const statuses = await api.startMultiStream([
    { id: "ceiling", name: "Ceiling", enabled: true, platform: "custom",
      orientation: "landscape", url: streamUrl, video_bitrate_kbps: 200000 },
    { id: "base", name: "Base", enabled: true, platform: "custom",
      orientation: "landscape", url: `${streamUrl}/secondary` },
  ]);
  expect(statuses).toHaveLength(2);
  expect(statuses.find(({ id }) => id === "ceiling")).toMatchObject({ live: true, video_bitrate_kbps: 199999 });
  expect(statuses.find(({ id }) => id === "base")).toMatchObject({ live: true, video_bitrate_kbps: 6000 });
  await api.stopStreaming();

  await api.updateOutputConfig(base);
  expect((await api.getProject()).output.recording_encoder).toBeUndefined();
  await expect(api.startRecording("capture.webm")).resolves.toMatchObject({ live: true });
  await api.stopRecording();
});
