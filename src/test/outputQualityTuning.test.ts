import { expect, it } from "vitest";
import { createBrowserApi } from "../lib/browserEngine";
import { effectiveRecordingConfig } from "../lib/codecs";
import { defaultOutput, defaultRecordingEncoder } from "../lib/presets";
import { parseOutput, parseProject, serializeProject } from "../lib/projectJson";
import type { OutputConfig } from "../lib/types";

const qualityKeys = [
  "h264_profile", "b_frames", "nvenc_multipass", "nvenc_lookahead", "nvenc_spatial_aq",
  "nvenc_temporal_aq", "color_metadata", "output_width", "output_height",
] as const;

const wireDefaults = {
  h264_profile: null, b_frames: null, nvenc_multipass: null, nvenc_lookahead: null,
  nvenc_spatial_aq: false, nvenc_temporal_aq: false, color_metadata: "auto",
  output_width: null, output_height: null,
} as const;

const streamQuality = {
  h264_profile: "high", b_frames: 3, nvenc_multipass: "fullres", nvenc_lookahead: 24,
  nvenc_spatial_aq: true, nvenc_temporal_aq: true, color_metadata: "bt709",
  output_width: 1920, output_height: 1080,
} as const;

const recordingQuality = {
  h264_profile: "baseline", b_frames: 2, nvenc_multipass: "qres", nvenc_lookahead: 8,
  nvenc_temporal_aq: true, output_width: 2560, output_height: 1440,
} as const;

const URL = "rtmps://example.test/live/quality";

const load = (output: unknown) => parseProject(JSON.stringify({ output }));
const savedOutput = (project: ReturnType<typeof load>) =>
  (JSON.parse(serializeProject(project)) as { output: Record<string, unknown> }).output;

function ownQuality(value: object) {
  return Object.fromEntries(qualityKeys
    .filter((key) => Object.prototype.hasOwnProperty.call(value, key))
    .map((key) => [key, (value as Record<string, unknown>)[key]]));
}

it("matches Rust quality JSON defaults, validation and whole recording inheritance", () => {
  expect(ownQuality(defaultOutput())).toStrictEqual({});
  expect(ownQuality(defaultRecordingEncoder())).toStrictEqual({});

  for (const recording of [
    {}, { recording_encoder: null }, { recording_encoder: {} }, { recording_encoder: wireDefaults },
  ]) {
    for (const defaults of [{}, wireDefaults]) {
      const raw = { video_bitrate_kbps: 4500, record_path: "legacy recording.mp4", ...defaults, ...recording };
      const project = load(raw);
      const saved = savedOutput(project);
      expect(project.output).toStrictEqual(parseOutput(raw));
      expect(project.output).toMatchObject({ video_bitrate_kbps: 4500, record_path: "legacy recording.mp4" });
      expect(ownQuality(project.output)).toStrictEqual({});
      expect(ownQuality(saved)).toStrictEqual({});
      if ("recording_encoder" in recording && recording.recording_encoder !== null) {
        expect(project.output.recording_encoder).toStrictEqual({});
        expect(saved.recording_encoder).toStrictEqual({});
      } else {
        expect(project.output).not.toHaveProperty("recording_encoder");
        expect(saved).not.toHaveProperty("recording_encoder");
      }
    }
  }

  const zeros = { b_frames: 0, nvenc_lookahead: 0, nvenc_multipass: "disabled" } as const;
  const zeroProject = load({ ...zeros, recording_encoder: zeros });
  expect(ownQuality(zeroProject.output)).toStrictEqual(zeros);
  expect(zeroProject.output.recording_encoder).toStrictEqual(zeros);
  expect(ownQuality(savedOutput(zeroProject))).toStrictEqual(zeros);
  expect(savedOutput(zeroProject).recording_encoder).toStrictEqual(zeros);

  for (const nested of [false, true]) {
    const wrap = (members: string) => nested
      ? `{"output":{"recording_encoder":{${members}}}}`
      : `{"output":{${members}}}`;
    const prefix = nested ? "output.recording_encoder" : "output";
    const reject = (field: string, raw: string, partner = "") => {
      expect(() => parseProject(wrap(`"${field}":${raw}${partner}`))).toThrow(`${prefix}.${field}`);
      const { output } = JSON.parse(wrap(`"${field}":${raw}${partner}`));
      expect(() => parseOutput(output)).toThrow(`${prefix}.${field}`);
    };
    const normalized = (members: string) => {
      const project = parseProject(wrap(members));
      const saved = savedOutput(project);
      expect(parseOutput(JSON.parse(wrap(members)).output)).toStrictEqual(project.output);
      expect(parseProject(serializeProject(project)).output).toStrictEqual(project.output);
      expect(parseOutput({ ...project.output })).toStrictEqual(project.output);
      return {
        model: (nested ? project.output.recording_encoder : project.output)!,
        saved: (nested ? saved.recording_encoder : saved) as object,
      };
    };

    for (const [field, largest, overflow, cap, partner] of [
      ["b_frames", "255", "256", 3, ""],
      ["nvenc_lookahead", "255", "256", 32, ""],
      ["output_width", "4294967295", "4294967296", 7680, ',"output_height":1080'],
      ["output_height", "4294967295", "4294967296", 7680, ',"output_width":1080'],
    ] as const) {
      for (const invalid of ['"2"', "-1", "2.5", "true", "{}", "[]", overflow]) reject(field, invalid);
      for (const [raw, expected] of [["2.0", 2], ["2e0", 2], ["-0", partner ? 2 : 0], [largest, cap]] as const) {
        const result = normalized(`"${field}":${raw}${partner}`);
        for (const profile of [result.model, result.saved]) {
          expect(Object.is(ownQuality(profile)[field], expected)).toBe(true);
        }
      }
    }

    for (const [field, invalids] of [
      ["h264_profile", ['"High"', '"unknown"', '"constrained_baseline"']],
      ["nvenc_multipass", ['"Qres"', '"unknown"', "1"]],
      ["color_metadata", ['"BT709"', '"unknown"', "null"]],
      ["nvenc_spatial_aq", ["1", '"true"', "null"]],
      ["nvenc_temporal_aq", ["0", '"false"', "null"]],
    ] as const) {
      for (const invalid of invalids) reject(field, invalid);
    }
    reject("output_height", '"1080"', ',"output_width":1920');
    reject("output_width", '"1920"', ',"output_height":null');
    reject("output_height", "4294967296", ',"output_width":null');
    for (const members of [
      '"output_width":1920', '"output_height":1080',
      '"output_width":1920,"output_height":null', '"output_width":null,"output_height":1080',
    ]) {
      const { model, saved } = normalized(members);
      expect(ownQuality(model)).toStrictEqual({});
      expect(ownQuality(saved)).toStrictEqual({});
    }
    for (const [width, height, output_width, output_height] of [
      [1921, 1081, 1920, 1080], [0, 1, 2, 2], [8001, 6001, 7680, 4320],
      [4321, 7681, 4320, 7680], [6000, 6000, 6000, 4320],
    ]) {
      const { model, saved } = normalized(`"output_width":${width},"output_height":${height}`);
      expect(ownQuality(model)).toStrictEqual({ output_width, output_height });
      expect(ownQuality(saved)).toStrictEqual({ output_width, output_height });
    }
  }

  const equal = { output_width: 1920, output_height: 1080 };
  const project = load({ width: 1920, height: 1080, ...equal, recording_encoder: equal });
  const restored = parseProject(serializeProject(project));
  expect(ownQuality(restored.output)).toStrictEqual(equal);
  expect(restored.output.recording_encoder).toStrictEqual(equal);
  restored.output.width = 3840;
  restored.output.height = 2160;
  const movedCanvas = savedOutput(restored);
  expect(ownQuality(movedCanvas)).toStrictEqual(equal);
  expect(movedCanvas.recording_encoder).toStrictEqual(equal);

  const rawDefaults = {
    ...project,
    output: { ...project.output, ...wireDefaults, recording_encoder: { ...wireDefaults, h264_profile: undefined } },
  };
  // Deliberately supply raw legacy defaults at the serializer boundary.
  const dirtyModel = rawDefaults as unknown as typeof project;
  const before = structuredClone(dirtyModel);
  expect(ownQuality(savedOutput(dirtyModel))).toStrictEqual({});
  expect(savedOutput(dirtyModel).recording_encoder).toStrictEqual({});
  expect(dirtyModel).toStrictEqual(before);

  const shared = {
    width: 3840, height: 2160, fps: 30, audio_sample_rate: 44100, audio_channels: 1,
    record_audio_tracks: 0x21, record_path: "quality recording.mp4", record_format: "mp4",
  } as const;
  const stream = { ...shared, ...streamQuality, encoder: "nvenc", video_codec: "h264", audio_codec: "aac" } as const;
  for (const raw of [stream, { ...stream, recording_encoder: null }]) {
    const output = load(raw).output;
    const effective = effectiveRecordingConfig(output);
    expect(effective).toStrictEqual(output);
    expect(effective).toMatchObject(shared);
    expect(ownQuality(effective)).toStrictEqual(streamQuality);
    expect(effective).not.toHaveProperty("recording_encoder");
  }

  const empty = load({ ...stream, recording_encoder: {} });
  const effectiveEmpty = effectiveRecordingConfig(empty.output);
  expect(effectiveEmpty).toMatchObject({ ...shared, encoder: "auto" });
  expect(effectiveEmpty).not.toHaveProperty("recording_encoder");
  expect(ownQuality(effectiveEmpty)).toStrictEqual({});
  expect(savedOutput(empty).recording_encoder).toStrictEqual({});

  const explicit = load({
    ...stream,
    recording_encoder: { ...recordingQuality, nvenc_spatial_aq: false, color_metadata: "auto" },
  });
  const original = structuredClone(explicit.output);
  const effective = effectiveRecordingConfig(explicit.output);
  expect(effective).toMatchObject(shared);
  expect(effective).not.toHaveProperty("recording_encoder");
  expect(ownQuality(effective)).toStrictEqual(recordingQuality);
  expect(explicit.output).toStrictEqual(original);
  expect(savedOutput(explicit).recording_encoder).toStrictEqual(recordingQuality);

  const webm = load({ ...stream, record_format: "webm", record_path: "quality recording.webm" }).output;
  expect(effectiveRecordingConfig(webm)).toStrictEqual({ ...webm, video_codec: "vp9", audio_codec: "opus" });
  expect(ownQuality(effectiveRecordingConfig(webm))).toStrictEqual(streamQuality);
  expect(effectiveRecordingConfig({ ...webm, recording_encoder: {} }))
    .toMatchObject({ video_codec: "h264", audio_codec: "aac" });
});

it("browser output routes use encoded target sizes and streaming preflight geometry", async () => {
  localStorage.clear();
  const api = createBrowserApi();
  const project = await api.applyPreset("game_stream");
  const dual = {
    ...project.dual_canvas,
    landscape: { width: 3840, height: 2160, fps: 60, enabled: true },
    portrait: { width: 2160, height: 3840, fps: 30, enabled: true },
  };
  await api.updateDualCanvas(dual);
  const settings: OutputConfig = {
    ...project.output,
    ...streamQuality,
    width: 3840, height: 2160, fps: 60, video_bitrate_kbps: 6000,
    rate_control: "cbr", rtmp_url: URL, encoder: "x264", video_codec: "h264", audio_codec: "aac",
    recording_encoder: { ...recordingQuality, output_width: 3840, output_height: 2160 },
  };
  const saved = await api.updateOutputConfig(settings);
  expect(ownQuality(saved)).toStrictEqual(streamQuality);
  expect(ownQuality(saved.recording_encoder!)).toStrictEqual({
    ...recordingQuality, output_width: 3840, output_height: 2160,
  });
  const defaults = {
    ...settings,
    h264_profile: undefined, b_frames: undefined, nvenc_multipass: undefined,
    nvenc_lookahead: undefined, nvenc_spatial_aq: false, nvenc_temporal_aq: false,
    color_metadata: "auto", output_width: undefined, output_height: undefined,
    recording_encoder: {
      encoder: "auto", nvenc_spatial_aq: false, nvenc_temporal_aq: false, color_metadata: "auto",
    },
  } as const;
  const defaultSave = await api.updateOutputConfig(defaults);
  expect(ownQuality(defaultSave)).toStrictEqual({});
  expect(ownQuality(defaultSave.recording_encoder!)).toStrictEqual({});
  expect((await api.getProject()).output).toStrictEqual(defaultSave);
  expect(await api.updateOutputConfig(settings)).toStrictEqual(saved);
  const bitrate = async () => (await api.runPreflightCheck()).checks.find(({ id }) => id === "bitrate_fps");
  expect(await bitrate()).toMatchObject({ severity: "pass" });

  const targets = [
    { id: "landscape", name: "Landscape", enabled: true, platform: "custom",
      orientation: "landscape", url: URL },
    { id: "portrait", name: "Portrait", enabled: true, platform: "custom",
      orientation: "portrait", url: `${URL}/portrait` },
  ] as const;
  const statuses = await api.startMultiStream([...targets]);
  expect(statuses).toHaveLength(2);
  expect(statuses.find(({ id }) => id === "landscape")).toMatchObject({ live: true, width: 1920, height: 1080 });
  expect(statuses.find(({ id }) => id === "portrait")).toMatchObject({ live: true, width: 1080, height: 1920 });
  await api.stopStreaming();
  expect((await api.getProject()).dual_canvas).toStrictEqual(dual);
  expect((await api.getProject()).output).toStrictEqual(saved);

  for (const [width, height, output_width, output_height, expectedWidth, expectedHeight] of [
    [180, 320, 160, 90, 90, 160],
    [256, 256, 90, 160, 160, 90],
  ] as const) {
    const shaped = { ...dual, landscape: { ...dual.landscape, width, height } };
    await api.updateDualCanvas(shaped);
    const configured = await api.updateOutputConfig({ ...settings, output_width, output_height });
    const [status] = await api.startMultiStream([targets[0]]);
    expect(status).toMatchObject({ live: true, width: expectedWidth, height: expectedHeight });
    await api.stopStreaming();
    const persisted = await api.getProject();
    expect(persisted.dual_canvas).toStrictEqual(shaped);
    expect(persisted.output).toStrictEqual(configured);
    expect(ownQuality(persisted.output)).toStrictEqual({ ...streamQuality, output_width, output_height });
  }
  await api.updateDualCanvas(dual);

  const { output_width: _w, output_height: _h, ...native } = settings;
  const persistedNative = await api.updateOutputConfig(native);
  expect(await bitrate()).toMatchObject({ severity: "warn" });
  const nativeStatuses = await api.startMultiStream([...targets]);
  expect(nativeStatuses.find(({ id }) => id === "landscape")).toMatchObject({ width: 3840, height: 2160 });
  expect(nativeStatuses.find(({ id }) => id === "portrait")).toMatchObject({ width: 2160, height: 3840 });
  await api.stopStreaming();
  expect((await api.getProject()).output).toStrictEqual(persistedNative);

  const committed = await api.updateOutputConfig(settings);
  await expect(api.updateOutputConfig({ ...settings, width: 3839 })).rejects.toBeDefined();
  expect((await api.getProject()).output).toStrictEqual(committed);
  const svt = { encoder: "x264", video_codec: "av1", rate_control: "cbr", video_bitrate_kbps: 100001 } as const;
  await expect(api.updateOutputConfig({ ...settings, ...svt })).rejects.toMatch(/libsvtav1|video_bitrate_kbps/);
  expect((await api.getProject()).output).toStrictEqual(committed);
  await expect(api.updateOutputConfig({ ...settings, recording_encoder: svt })).rejects.toMatch(/libsvtav1|video_bitrate_kbps/);
  expect((await api.getProject()).output).toStrictEqual(committed);

  const webm = { ...settings, record_format: "webm", record_path: "quality recording.webm" } as const;
  await api.updateOutputConfig({ ...webm, recording_encoder: {} });
  await expect(api.startRecording(webm.record_path)).rejects.toMatch(/WebM.*(?:VP9|Opus)/);
  const explicit = await api.updateOutputConfig({
    ...webm,
    recording_encoder: { ...recordingQuality, video_codec: "vp9", audio_codec: "opus" },
  });
  await expect(api.startRecording(webm.record_path)).resolves.toMatchObject({ live: true });
  await expect(api.startStreaming(URL)).resolves.toMatchObject({ live: true });
  await api.stopRecording();
  await api.stopStreaming();
  const persisted = await api.getProject();
  expect(persisted.output).toStrictEqual(explicit);
  expect(ownQuality(persisted.output)).toStrictEqual(streamQuality);
  expect(ownQuality(persisted.output.recording_encoder!)).toStrictEqual(recordingQuality);
  expect(persisted.dual_canvas).toStrictEqual(dual);
});
