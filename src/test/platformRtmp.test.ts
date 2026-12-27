import { beforeEach, expect, it, vi } from "vitest";
import { createBrowserApi } from "../lib/browserEngine";
import { codecError, effectiveRecordingConfig } from "../lib/codecs";
import { defaultOutput, defaultRecordingEncoder } from "../lib/presets";
import { parseOutput, parseProject, serializeProject } from "../lib/projectJson";
import { inferPlatformFromUrl, streamLimits } from "../lib/streamPlatforms";
import type { OutputConfig, StreamPlatform } from "../lib/types";

const OPTION_KEYS = ["enhanced_rtmp", "dynamic_bitrate", "dynamic_bitrate_min_kbps"] as const;
const KEY = "synthetic-stream-key";
const QUERY = "synthetic-query-secret";
const UNKNOWN = `rtmps://example.test/live/${KEY}`;
const TWITCH = `rtmps://ingest.global-contribute.live-video.net/live/${KEY}?token=${QUERY}`;
const YOUTUBE = `rtmps://a.rtmps.youtube.com/live2/${KEY}`;
const SRT = "srt://127.0.0.1:9000?mode=caller";
const ENHANCED_ERROR = "Enhanced RTMP は H.264、H.265、AV1 のいずれかと AAC を選択してください。";

type BrowserApi = ReturnType<typeof createBrowserApi>;
type Definition = Parameters<BrowserApi["setStreamTargets"]>[0][number];

beforeEach(() => localStorage.clear());

const load = (output: unknown) => parseProject(JSON.stringify({ output }));
const savedOutput = (project: ReturnType<typeof load>) =>
  JSON.parse(serializeProject(project)).output as Record<string, unknown>;

function assertSparse(profile: object) {
  for (const key of OPTION_KEYS) expect(Object.hasOwn(profile, key)).toBe(false);
}

function config(overrides: Partial<OutputConfig> = {}): OutputConfig {
  return {
    ...defaultOutput(), encoder: "x264", video_codec: "h264", audio_codec: "aac",
    width: 320, height: 180, fps: 30, rate_control: "cbr", video_bitrate_kbps: 6000,
    audio_bitrate_kbps: 160, keyframe_interval_secs: 2, ...overrides,
  };
}

function definition(id: string, platform: StreamPlatform, url_base: string, overrides: Partial<Definition> = {}): Definition {
  return { id, name: `private-name-${id}`, enabled: true, orientation: "landscape", platform, url_base, ...overrides };
}

const request = (id: string, url: string, video_bitrate_kbps?: number) => ({
  id, name: id, enabled: true, orientation: "landscape", platform: "custom", url, video_bitrate_kbps,
} as const);

it("round trips sparse streaming options and validates floor types independently of recording", () => {
  assertSparse(defaultOutput());
  assertSparse(defaultRecordingEncoder());
  const legacy = load({ video_bitrate_kbps: 6000, record_path: "legacy.mp4" });
  const defaults = { enhanced_rtmp: false, dynamic_bitrate: false, dynamic_bitrate_min_kbps: null };
  const dirty = { ...legacy, output: { ...legacy.output, ...defaults } } as unknown as typeof legacy;
  expect(serializeProject(dirty)).toBe(serializeProject(legacy));
  assertSparse(savedOutput(dirty));
  assertSparse(savedOutput(load({ ...defaults })));

  for (const key of OPTION_KEYS.slice(0, 2)) {
    for (const invalid of [null, 0, 1, "true", [], {}]) {
      expect(() => parseOutput({ [key]: invalid })).toThrow(`output.${key}`);
    }
  }
  for (const invalid of [1.5, -1, 4294967296, "2500", true, false, [], {}]) {
    expect(() => parseOutput({ dynamic_bitrate_min_kbps: invalid })).toThrow("output.dynamic_bitrate_min_kbps");
  }
  for (const [target, mode, enabled, literal, normalizedTarget, expected] of [
    [6000, "cbr", true, "0", 6000, 100],
    [6000, "cbr", true, "2500.0", 6000, 2500],
    [6000, "cbr", true, "2.5e3", 6000, 2500],
    [6000, "cbr", false, "4294967295", 6000, 6000],
    [6000, "cqp", true, "2500", 6000, 2500],
    [200000, "vbr", true, "200000", 199999, 199999],
  ] as const) {
    const project = parseProject(`{"output":{"video_bitrate_kbps":${target},"rate_control":"${mode}","enhanced_rtmp":true,"dynamic_bitrate":${enabled},"dynamic_bitrate_min_kbps":${literal},"stream_enabled":true,"record_enabled":true}}`);
    const saved = savedOutput(project);
    expect(saved).toMatchObject({ video_bitrate_kbps: normalizedTarget, rate_control: mode,
      enhanced_rtmp: true, dynamic_bitrate_min_kbps: expected });
    expect(saved.dynamic_bitrate).toBe(enabled ? true : undefined);
    expect(project.output.stream_enabled).toBe(false);
    expect(project.output.record_enabled).toBe(false);
    expect(parseProject(serializeProject(project)).output).toStrictEqual(project.output);
  }

  const stream = config({ enhanced_rtmp: true, dynamic_bitrate: true, dynamic_bitrate_min_kbps: 2500 });
  const nested = { enhanced_rtmp: "ignored", dynamic_bitrate: null, dynamic_bitrate_min_kbps: -1,
    video_codec: "h265", audio_codec: "flac" } as const;
  const independent = load({ ...stream, recording_encoder: nested });
  expect(independent.output.recording_encoder).toStrictEqual({ video_codec: "h265", audio_codec: "flac" });
  const untyped = { ...independent, output: { ...independent.output, recording_encoder: nested } };
  expect(savedOutput(untyped as unknown as typeof independent).recording_encoder)
    .toStrictEqual(independent.output.recording_encoder);
  for (const [output, video_codec, audio_codec] of [
    [stream, "h264", "aac"],
    [independent.output, "h265", "flac"],
    [{ ...stream, record_format: "webm", record_path: "legacy.webm" }, "vp9", "opus"],
  ] as const) {
    const effective = effectiveRecordingConfig(output);
    assertSparse(effective);
    expect(effective).toMatchObject({ video_codec, audio_codec, width: 320, height: 180 });
    expect(output).toHaveProperty("dynamic_bitrate_min_kbps", 2500);
  }
});

it("matches platform data and infers only recognized RTMP hosts", () => {
  for (const [platform, videoRec, videoHard, audioMin, audioMax, audioRec, keyMin, keyMax, keyRec, rateControl, rtmpVideo] of [
    ["twitch", 6000, 8000, undefined, 320, 160, 2, 2, 2, "cbr_recommended", "enhanced_limited"],
    ["youtube", undefined, 51000, 128, 384, undefined, 2, 4, 2, "cbr_recommended", "enhanced_supported"],
    ["youtube_shorts", undefined, 51000, 128, 384, undefined, 2, 4, 2, "cbr_recommended", "enhanced_supported"],
    ["kick", undefined, 8000, undefined, 320, undefined, 2, 2, 2, "cbr_required", "h264_only"],
    ["x", 9000, 12000, undefined, 128, 128, 2, 3, 3, "any", "h264_only"],
    ["facebook", 6000, undefined, undefined, 128, 128, 2, 2, 2, "cbr_recommended", "h264_only"],
    ["tiktok", 6000, undefined, undefined, 320, 160, 2, 2, 2, "cbr_recommended", "h264_only"],
    ["niconico", 6000, undefined, undefined, 192, 128, 2, 2, 2, "cbr_recommended", "h264_only"],
    ["twitcasting", 6000, undefined, 128, 256, undefined, 2, 2, 2, "cbr_recommended", "h264_only"],
    ["bilibili", 6000, undefined, undefined, 320, 160, 2, 2, 2, "cbr_recommended", "h264_only"],
  ] as const) {
    const limits = streamLimits(platform)!;
    expect(limits, platform).toBeDefined();
    expect([
      limits.recommendedVideoMaxKbps, limits.hardVideoMaxKbps, limits.audioMinKbps,
      limits.audioMaxKbps, limits.recommendedAudioKbps, limits.keyframeMinSecs,
      limits.keyframeMaxSecs, limits.recommendedKeyframeSecs, limits.rateControl, limits.rtmpVideo,
    ], platform).toEqual([videoRec, videoHard, audioMin, audioMax, audioRec, keyMin, keyMax, keyRec, rateControl, rtmpVideo]);
  }
  expect(streamLimits("custom")).toBeUndefined();
  for (const [suffix, platform] of [
    ["youtube.com", "youtube"], ["twitch.tv", "twitch"], ["contribute.live-video.net", "twitch"],
    ["kick.com", "kick"], ["x.com", "x"], ["twitter.com", "x"], ["pscp.tv", "x"], ["pscp.com", "x"],
    ["facebook.com", "facebook"], ["tiktok.com", "tiktok"], ["tiktokv.com", "tiktok"],
    ["tiktokcdn.com", "tiktok"], ["nicovideo.jp", "niconico"], ["twitcasting.tv", "twitcasting"],
    ["bilibili.com", "bilibili"], ["live-push.bilivideo.com", "bilibili"],
  ] as const) {
    for (const host of [suffix, `edge.${suffix}`]) {
      const url = ` rtmps://${host}:65535/twitch.tv/youtube_shorts/${KEY}?secret=${QUERY} `;
      expect(inferPlatformFromUrl(url), url).toBe(platform);
    }
  }
  expect(inferPlatformFromUrl(" RTMPS://A.RTMPS.YouTube.COM.:443/live2/key ")).toBe("youtube");
  expect(inferPlatformFromUrl("rtmp://a.rtmp.youtube.com:1/live2/key")).toBe("youtube");
  expect(inferPlatformFromUrl(TWITCH)).toBe("twitch");
  expect(inferPlatformFromUrl("rtmp://liveorigin.dlive.nicovideo.jp/live/input")).toBe("niconico");
  for (const url of [
    "", "rtmp://", "rtmp:///twitch.tv", "rtmp://bad-twitch.tv/live", "rtmp://twitch.tv.example.test/live",
    "rtmp://example.test/twitch.tv?site=twitch.tv", "rtmp://abc123.global-contribute.live-video.net/live",
    "rtmp://sub.ingest.global-contribute.live-video.net/live", "rtmp://global-contribute.live-video.net/live",
    "https://twitch.tv/live", "srt://twitch.tv:9000", "rtmp://127.0.0.1/twitch.tv", "rtmp://[::1]/live",
    "rtmp://user:fake-password@twitch.tv/live", "rtmp://twitch.tv:/live", "rtmp://twitch.tv:0/live",
    "rtmp://twitch.tv:65536/live", "rtmp://twitch.tv:+1/live", "rtmp://twitch.tv:443x/live",
    "rtmp://twitch.tv/live#fake", "rtmp://twitch.tv/live fake", "rtmp://twitch.tv/live\nkey",
    "rtmp://twitch.tv../live", "rtmp://x..twitch.tv/live", "rtmp://-x.twitch.tv/live",
    "rtmp://x-.twitch.tv/live", "rtmp://x_.twitch.tv/live", "rtmp://é.twitch.tv/live", "rtmp://%74witch.tv/live",
  ]) expect(inferPlatformFromUrl(url), url).toBeUndefined();
});

it("matches codec validation across browser save and single and multi starts", async () => {
  for (const enhanced_rtmp of [false, true]) {
    for (const video_codec of ["h264", "h265", "av1", "vp9"] as const) {
      for (const audio_codec of ["aac", "opus", "flac", "alac", "pcm"] as const) {
        const settings = config({ enhanced_rtmp, video_codec, audio_codec, record_format: "flv" });
        const rtmpAllowed = audio_codec === "aac" && (video_codec === "h264" || (enhanced_rtmp && video_codec !== "vp9"));
        for (const url of [`rtmp://example.test/live/${KEY}`, TWITCH, ""]) {
          const error = codecError(settings, url);
          expect(Boolean(error), `${url} ${enhanced_rtmp} ${video_codec}/${audio_codec}`).toBe(!rtmpAllowed);
          if (!rtmpAllowed) {
            if (enhanced_rtmp) expect(error).toBe(ENHANCED_ERROR);
            else expect(error).toMatch(/H\.264.*AAC/);
          }
        }
        expect(Boolean(codecError(settings))).toBe(video_codec !== "h264" || audio_codec !== "aac");
        expect(Boolean(codecError(settings, SRT))).toBe(
          !["h264", "h265"].includes(video_codec) || !["aac", "opus"].includes(audio_codec),
        );
      }
    }
  }
  const api = createBrowserApi();
  const hevc = config({ video_codec: "h265" });
  const staged = await api.updateOutputConfig(hevc);
  await expect(api.updateOutputConfig({ ...hevc, rtmp_url: UNKNOWN, audio_bitrate_kbps: 192 })).rejects.toMatch(/H\.264.*AAC/);
  expect((await api.getProject()).output).toStrictEqual(staged);
  await expect(api.updateOutputConfig({ ...hevc, rtmp_url: TWITCH })).rejects.toMatch(/H\.264.*AAC/);
  await api.updateOutputConfig({ ...hevc, rtmp_url: "incomplete" });
  await expect(api.startStreaming(null)).rejects.toBeDefined();

  const srt = await api.updateOutputConfig({ ...hevc, rtmp_url: SRT });
  await expect(api.startStreaming(UNKNOWN)).rejects.toMatch(/H\.264.*AAC/);
  await expect(api.startStreaming(null)).resolves.toMatchObject({ live: true });
  await api.stopStreaming();
  await expect(api.startMultiStream([request("valid", SRT), request("invalid", UNKNOWN)])).rejects.toBeDefined();
  expect((await api.getOutputStats()).streamTargets ?? []).toEqual([]);
  expect((await api.getOutputStats()).streaming.live).toBe(false);
  expect((await api.getProject()).output).toStrictEqual(srt);

  const base = definition("private-id", "custom", "rtmp://example.test/live");
  await api.setStreamTargets([{ ...base, enabled: false }, definition("draft", "twitch", "incomplete")]);
  const oldTargets = (await api.getProject()).stream_targets;
  await expect(api.setStreamTargets([base])).rejects.toMatch(/H\.264.*AAC/);
  expect((await api.getProject()).stream_targets).toStrictEqual(oldTargets);
  const historical = (await api.getProject());
  for (const repair of ["codec", "enhanced", "clear", "disable"] as const) {
    const output = { ...hevc, rtmp_url: repair === "disable" ? null : TWITCH };
    await api.importProjectJson(JSON.stringify({
      ...historical, output, stream_targets: repair === "disable" ? [base] : [],
    }));
    const loaded = await api.getProject();
    expect(loaded.output.video_codec).toBe("h265");
    expect(loaded.output.rtmp_url).toBe(output.rtmp_url);
    await expect(api.updateOutputConfig({ ...loaded.output, audio_bitrate_kbps: 192 })).rejects.toMatch(/H\.264.*AAC/);
    expect((await api.getProject()).output).toStrictEqual(loaded.output);
    if (repair === "disable") {
      await api.setStreamTargets([{ ...base, enabled: false }]);
      expect((await api.getProject()).stream_targets).toEqual([expect.objectContaining({ enabled: false })]);
      await expect(api.updateOutputConfig(loaded.output)).resolves.toMatchObject({ video_codec: "h265" });
    } else {
      const fixed = repair === "codec" ? { video_codec: "h264" } as const
        : repair === "enhanced" ? { enhanced_rtmp: true } : { rtmp_url: null };
      await expect(api.updateOutputConfig({ ...loaded.output, ...fixed })).resolves.toMatchObject(
        repair === "clear" ? { video_codec: "h265" } : fixed,
      );
      if (repair === "clear") expect((await api.getProject()).output.rtmp_url).toBeNull();
    }
  }

  for (const video_codec of ["h265", "av1"] as const) {
    const output = config({ video_codec, rtmp_url: TWITCH, enhanced_rtmp: true });
    await expect(api.updateOutputConfig({ ...output, enhanced_rtmp: false })).rejects.toMatch(/H\.264.*AAC/);
    await api.updateOutputConfig(output);
    await expect(api.startStreaming(null)).resolves.toMatchObject({ live: true });
    await api.stopStreaming();
    await expect(api.startStreaming("rtmps://ingest.kick.com/live/fake-key")).resolves.toMatchObject({ live: true });
    await api.stopStreaming();
    await expect(api.startMultiStream([request("enhanced", TWITCH)])).resolves.toMatchObject([{ live: true }]);
    await api.stopStreaming();
  }
  const before = (await api.getProject()).output;
  for (const changes of [{ video_codec: "vp9" }, { audio_codec: "opus" }] as const) {
    await expect(api.updateOutputConfig({ ...before, ...changes })).rejects.toBe(ENHANCED_ERROR);
    expect((await api.getProject()).output).toStrictEqual(before);
  }
  await expect(api.updateOutputConfig({ ...before, enhanced_rtmp: false, video_bitrate_kbps: 100001 }))
    .rejects.toMatch(/libsvtav1|video_bitrate_kbps/);

  await api.updateOutputConfig({ ...before, record_path: "synthetic.flv", record_format: "flv" });
  await expect(api.startRecording("synthetic.flv")).rejects.toMatch(/H\.264.*AAC/);
  await api.updateOutputConfig({ ...before, record_path: "synthetic.flv", record_format: "flv",
    recording_encoder: { video_codec: "h264", audio_codec: "aac" } });
  await expect(api.startRecording("synthetic.flv")).resolves.toMatchObject({ live: true });
  await api.stopRecording();

  // Each mutation is valid in isolation. Exactly one can commit.
  for (const reverse of [false, true]) {
    await api.setStreamTargets([]);
    await api.updateOutputConfig(config());
    const operations = [
      () => api.updateOutputConfig(hevc),
      () => api.setStreamTargets([base]),
    ];
    if (reverse) operations.reverse();
    const result = await Promise.allSettled(operations.map((operation) => operation()));
    expect(result.map(({ status }) => status).sort()).toEqual(["fulfilled", "rejected"]);
    const committed = await api.getProject();
    if (committed.output.video_codec === "h265") expect(committed.stream_targets).toEqual([]);
    else expect(committed.stream_targets).toEqual([expect.objectContaining({ id: base.id })]);
  }
});

type Report = Awaited<ReturnType<BrowserApi["runPreflightCheck"]>>;

function platformRow(report: Report) {
  const rows = report.checks.filter(({ id }) => id === "platform_limits");
  expect(rows).toHaveLength(1);
  expect(report.checks.at(-1)).toBe(rows[0]);
  expect(rows[0]?.label).toBe("配信先プラットフォーム");
  assertCounts(report);
  return rows[0]!;
}

function assertCounts(report: Report) {
  const count = (severity: string) => report.checks.filter((check) => check.severity === severity).length;
  expect([report.passCount, report.warnCount, report.failCount]).toEqual([count("pass"), count("warn"), count("fail")]);
  expect(report.overall).toBe(count("fail") ? "fail" : count("warn") ? "warn" : "pass");
}

it("aggregates browser platform preflight with native severity boundaries and redaction", async () => {
  const api = createBrowserApi();
  await api.updateOutputConfig(config({ rtmp_url: UNKNOWN }));
  const baseline = await api.runPreflightCheck();
  expect(baseline.checks.map(({ id }) => id)).toEqual([
    "ffmpeg", "encoder", "stream_url", "audio_stream_bus", "active_scene", "bitrate_fps",
  ]);
  expect([baseline.passCount, baseline.warnCount, baseline.failCount]).toEqual([3, 2, 1]);
  expect(baseline.checks.some(({ id }) => id === "platform_limits")).toBe(false);
  assertCounts(baseline);

  await api.updateOutputConfig(config({ rtmp_url: TWITCH }));
  const single = await api.runPreflightCheck("   ");
  expect(platformRow(single)).toMatchObject({ severity: "pass", hint: null });
  expect(platformRow(single).detail).toMatch(/単一配信.*Twitch|Twitch.*単一配信/);
  expect(single.checks.slice(0, -1)).toEqual(baseline.checks);
  expect(await api.runPreflightCheck(UNKNOWN)).toStrictEqual(baseline);
  expect((await api.runPreflightCheck("rtmp://")).checks).toHaveLength(6);
  expect(platformRow(await api.runPreflightCheck(YOUTUBE)).detail).toMatch(/YouTube/);

  const allPassTargets = [
    definition("private-shorts-pass", "youtube_shorts", "rtmps://relay.example.test/live", { orientation: "portrait" }),
    definition("private-inferred-pass", "custom", "rtmp://edge.twitch.tv/live"),
    definition("private-draft-pass", "kick", ""),
  ];
  await api.setStreamTargets(allPassTargets);
  const passing = platformRow(await api.runPreflightCheck());
  expect(passing).toMatchObject({ severity: "pass", hint: null });
  expect(passing.detail).toMatch(/単一配信[\s\S]*ターゲット\s*1[\s\S]*ターゲット\s*2[\s\S]*ターゲット\s*3/);
  expect(passing.detail).toMatch(/YouTube Shorts/);
  expect(passing.detail).toMatch(/Kick/);
  const targets = [
    definition("hidden-disabled", "kick", "", { enabled: false }),
    definition("hidden-shorts", "youtube_shorts", "rtmps://relay.example.test/live", { orientation: "portrait", video_bitrate_kbps: 51001 }),
    definition("hidden-inferred", "custom", "rtmp://edge.twitch.tv/live", { video_bitrate_kbps: 6001 }),
    definition("hidden-draft", "kick", ""),
  ];
  await api.setStreamTargets(targets);
  const combined = await api.runPreflightCheck();
  const combinedRow = platformRow(combined);
  expect(combinedRow.severity).toBe("fail");
  const detail = `${combinedRow.detail} ${combinedRow.hint ?? ""}`;
  expect(detail).toMatch(/ターゲット\s*2[\s\S]*ターゲット\s*3/);
  expect(detail).toMatch(/YouTube Shorts/);
  expect(detail).toMatch(/Twitch/);
  expect(detail).toMatch(/51[,.]?001/);
  expect(detail).toMatch(/6[,.]?001/);
  const redacted = JSON.stringify(combined);
  for (const secret of [KEY, QUERY, TWITCH, "relay.example.test", "edge.twitch.tv",
    ...targets.flatMap(({ id, name }) => [id, name])]) {
    expect(redacted).not.toContain(secret);
  }
  await api.setStreamTargets([
    definition("hidden-srt", "youtube", SRT),
    definition("hidden-malformed", "custom", "rtmps://bad..facebook.com/live"),
    definition("hidden-disabled", "kick", "", { enabled: false }),
  ]);
  expect(await api.runPreflightCheck(UNKNOWN)).toStrictEqual(baseline);
  await api.setStreamTargets([]);
  for (const [url, overrides, severity] of [
    [TWITCH, { video_bitrate_kbps: 6000 }, "pass"],
    [TWITCH, { video_bitrate_kbps: 6001 }, "warn"],
    [TWITCH, { video_bitrate_kbps: 8000 }, "warn"],
    [TWITCH, { video_bitrate_kbps: 8001 }, "fail"],
    [TWITCH, { audio_bitrate_kbps: 320 }, "pass"],
    [TWITCH, { audio_bitrate_kbps: 321 }, "warn"],
    [YOUTUBE, { video_bitrate_kbps: 51000, audio_bitrate_kbps: 128, keyframe_interval_secs: 4 }, "pass"],
    [YOUTUBE, { video_bitrate_kbps: 51001, audio_bitrate_kbps: 384 }, "fail"],
    [YOUTUBE, { audio_bitrate_kbps: 384, keyframe_interval_secs: 2 }, "pass"],
    [YOUTUBE, { audio_bitrate_kbps: 127 }, "warn"],
    [YOUTUBE, { audio_bitrate_kbps: 385 }, "warn"],
    [YOUTUBE, { keyframe_interval_secs: 1 }, "warn"],
    [YOUTUBE, { keyframe_interval_secs: 5 }, "warn"],
    ["rtmps://edge.kick.com/live/fake", { rate_control: "vbr" }, "fail"],
    ["rtmps://edge.kick.com/live/fake", { rate_control: "cqp" }, "fail"],
    [TWITCH, { rate_control: "vbr", max_bitrate_kbps: 200000 }, "warn"],
    [TWITCH, { rate_control: "cqp", video_bitrate_kbps: 200000 }, "warn"],
    ["rtmps://edge.x.com/live/fake", { audio_bitrate_kbps: 128, keyframe_interval_secs: 2 }, "pass"],
    ["rtmps://edge.x.com/live/fake", { audio_bitrate_kbps: 128, keyframe_interval_secs: 3 }, "pass"],
  ] as const) {
    await api.updateOutputConfig(config({ ...overrides, rtmp_url: null }));
    const report = await api.runPreflightCheck(url);
    expect(platformRow(report).severity, JSON.stringify([url, overrides])).toBe(severity);
    if ("rate_control" in overrides && overrides.rate_control === "cqp") {
      expect(report.checks.at(-2)?.id).toBe("stream_rate_control");
      expect(JSON.stringify(platformRow(report))).not.toMatch(/200[,.]?000/);
    }
  }
  for (const video_codec of ["h265", "av1"] as const) {
    for (const [enhanced_rtmp, url, severity, guidance] of [
      [false, YOUTUBE, "fail", /Enhanced RTMP/],
      [false, TWITCH, "fail", /Enhanced RTMP/],
      [true, TWITCH, "warn", /H\.264/],
      [true, YOUTUBE, "pass", /YouTube/],
      [true, "rtmp://kick.com/live/fake", "fail", /H\.264.*AAC/],
    ] as const) {
      await api.updateOutputConfig(config({ video_codec, enhanced_rtmp }));
      const row = platformRow(await api.runPreflightCheck(url));
      expect(row.severity).toBe(severity);
      expect(`${row.detail} ${row.hint ?? ""}`).toMatch(guidance);
    }
  }
});

it("reports optional effective rates only for simulated active CBR and VBR streams", async () => {
  vi.useFakeTimers({ toFake: ["Date", "performance"] });
  try {
    vi.setSystemTime(new Date("2026-01-01T00:00:00Z"));
    const api = createBrowserApi();
    for (const [rate_control, dynamic_bitrate] of [
      ["cbr", true], ["vbr", true], ["cqp", true], ["cbr", false],
    ] as const) {
      const adaptive = dynamic_bitrate && rate_control !== "cqp";
      await api.updateOutputConfig(config({ rate_control, dynamic_bitrate, dynamic_bitrate_min_kbps: 2500, rtmp_url: UNKNOWN }));
      const checkRate = (value: object, rateKey: string, adjustingKey: string, expected: number) => {
        if (adaptive) expect(value).toHaveProperty(rateKey, expected);
        else expect(value).not.toHaveProperty(rateKey);
        expect(value).not.toHaveProperty(adjustingKey);
      };
      await api.startStreaming(null);
      const first = await api.getOutputStats();
      checkRate(first, "effectiveVideoBitrateKbps", "streamingAdjusting", 6000);
      expect(first.streamTargets ?? []).toHaveLength(0);
      vi.advanceTimersByTime(65000);
      const later = await api.getOutputStats();
      expect(later.streaming.video_frames).toBeGreaterThan(first.streaming.video_frames);
      checkRate(later, "effectiveVideoBitrateKbps", "streamingAdjusting", 6000);
      await api.stopStreaming();
      const stopped = await api.getOutputStats();
      expect(stopped).not.toHaveProperty("effectiveVideoBitrateKbps");
      expect(stopped).not.toHaveProperty("streamingAdjusting");

      const requests = [request("inherited", UNKNOWN), request("overridden", SRT, 1800)];
      await expect(api.startMultiStream([request("out-of-range", UNKNOWN, 10)])).rejects.toBeDefined();
      const active = await api.startMultiStream([...requests, request("minimum", `${UNKNOWN}/low`, 100)]);
      expect(active).toHaveLength(3);
      for (const [i, rate] of [6000, 1800, 100].entries()) {
        checkRate(active[i]!, "effective_video_bitrate_kbps", "adjusting", rate);
        expect(active[i]!.video_bitrate_kbps).toBe(rate);
      }
      vi.advanceTimersByTime(65000);
      const multi = await api.getOutputStats();
      expect(multi).not.toHaveProperty("effectiveVideoBitrateKbps");
      for (const [i, rate] of [6000, 1800, 100].entries()) {
        checkRate(multi.streamTargets![i]!, "effective_video_bitrate_kbps", "adjusting", rate);
      }
      await api.stopStreamTarget("overridden");
      const remaining = await api.getOutputStats();
      const stoppedTarget = remaining.streamTargets?.find(({ id }) => id === "overridden");
      if (stoppedTarget) {
        expect(stoppedTarget.live).toBe(false);
        expect(stoppedTarget).not.toHaveProperty("effective_video_bitrate_kbps");
      }
      expect(remaining.streamTargets?.find(({ id }) => id === "inherited")?.live).toBe(true);
      await api.stopStreaming();
      const after = await api.getOutputStats();
      for (const target of after.streamTargets ?? []) expect(target).not.toHaveProperty("effective_video_bitrate_kbps");
      await expect(api.startStreaming("invalid URL")).rejects.toBeDefined();
      expect(await api.getOutputStats()).not.toHaveProperty("effectiveVideoBitrateKbps");
    }
  } finally {
    vi.useRealTimers();
  }
});
