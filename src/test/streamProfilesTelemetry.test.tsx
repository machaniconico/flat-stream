import { cleanup, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, it, describe, vi } from "vitest";
import { SettingsModal } from "../components/SettingsModal";
import { StatusBar } from "../components/StatusBar";
import { createBrowserApi } from "../lib/browserEngine";
import { STREAM_PROFILES, applyStreamProfile, type StreamProfileId } from "../lib/streamProfiles";
import {
  buildSparklinePoints,
  pushTelemetrySample,
  summarizeTelemetry,
  type TelemetrySample,
} from "../lib/streamTelemetry";
import type { OutputConfig, OutputStatus } from "../lib/types";
import { resetStudio, useStudio } from "../store/studio";

const state = useStudio.getState;

function baseConfig(overrides: Partial<OutputConfig> = {}): OutputConfig {
  return {
    record_format: "mkv",
    keyframe_interval_secs: 2,
    replay_buffer_seconds: 90,
    encoder_preset: "veryfast",
    width: 1920,
    height: 1080,
    fps: 60,
    video_bitrate_kbps: 6000,
    audio_bitrate_kbps: 160,
    audio_sample_rate: 48000,
    audio_channels: 2,
    encoder: "nvenc",
    record_enabled: true,
    stream_enabled: true,
    record_path: "recording.mkv",
    rtmp_url: "rtmp://live.twitch.tv/app",
    video_codec: "h264",
    audio_codec: "aac",
    rate_control: "cbr",
    dynamic_bitrate: true,
    dynamic_bitrate_min_kbps: 2500,
    recording_encoder: {
      video_codec: "h265",
      encoder: "nvenc",
      video_bitrate_kbps: 4000,
    },
    ...overrides,
  };
}

const expectedProfiles: Record<StreamProfileId, {
  video_codec: OutputConfig["video_codec"];
  audio_codec: OutputConfig["audio_codec"];
  rate_control: OutputConfig["rate_control"];
  video_bitrate_kbps: number;
  audio_bitrate_kbps: number;
  keyframe_interval_secs: number;
  fps: number;
  output_width: number;
  output_height: number;
  enhanced_rtmp: boolean;
}> = {
  twitch_1080p60: {
    video_codec: "h264", audio_codec: "aac", rate_control: "cbr",
    video_bitrate_kbps: 6000, audio_bitrate_kbps: 160, keyframe_interval_secs: 2, fps: 60,
    output_width: 1920, output_height: 1080, enhanced_rtmp: false,
  },
  youtube_1080p60: {
    video_codec: "h264", audio_codec: "aac", rate_control: "cbr",
    video_bitrate_kbps: 9000, audio_bitrate_kbps: 192, keyframe_interval_secs: 2, fps: 60,
    output_width: 1920, output_height: 1080, enhanced_rtmp: false,
  },
  youtube_1440p60_av1: {
    video_codec: "av1", audio_codec: "aac", rate_control: "cbr",
    video_bitrate_kbps: 12000, audio_bitrate_kbps: 192, keyframe_interval_secs: 2, fps: 60,
    output_width: 2560, output_height: 1440, enhanced_rtmp: true,
  },
  kick_1080p60: {
    video_codec: "h264", audio_codec: "aac", rate_control: "cbr",
    video_bitrate_kbps: 8000, audio_bitrate_kbps: 160, keyframe_interval_secs: 2, fps: 60,
    output_width: 1920, output_height: 1080, enhanced_rtmp: false,
  },
  niconico_720p30: {
    video_codec: "h264", audio_codec: "aac", rate_control: "cbr",
    video_bitrate_kbps: 6000, audio_bitrate_kbps: 192, keyframe_interval_secs: 2, fps: 30,
    output_width: 1280, output_height: 720, enhanced_rtmp: false,
  },
};

beforeEach(async () => {
  localStorage.clear();
  await resetStudio(createBrowserApi());
});

describe("streamProfiles", () => {
  it("defines all five profiles with the expected settings", () => {
    expect(STREAM_PROFILES.map((profile) => profile.id)).toEqual([
      "twitch_1080p60", "youtube_1080p60", "youtube_1440p60_av1", "kick_1080p60", "niconico_720p30",
    ]);
    const labels: Record<StreamProfileId, string> = {
      twitch_1080p60: "Twitch 1080p60",
      youtube_1080p60: "YouTube 1080p60",
      youtube_1440p60_av1: "YouTube 1440p60 AV1",
      kick_1080p60: "Kick 1080p60",
      niconico_720p30: "ニコ生 720p30",
    };
    for (const profile of STREAM_PROFILES) {
      expect(profile).toMatchObject({ ...expectedProfiles[profile.id], label: labels[profile.id] });
    }
  });

  it("applies every profile while preserving URL, recording, replay and dynamic bitrate settings", () => {
    for (const profile of STREAM_PROFILES) {
      const base = baseConfig();
      const next = applyStreamProfile(base, profile.id);
      expect(next).toMatchObject({
        ...expectedProfiles[profile.id],
        rtmp_url: base.rtmp_url,
        record_format: base.record_format,
        record_path: base.record_path,
        replay_buffer_seconds: base.replay_buffer_seconds,
        recording_encoder: base.recording_encoder,
        dynamic_bitrate: true,
        dynamic_bitrate_min_kbps: 2500,
        encoder: base.encoder,
        encoder_preset: base.encoder_preset,
        width: base.width,
        height: base.height,
      });
      // Input config must not be mutated.
      expect(base.video_bitrate_kbps).toBe(6000);
      expect(base.video_codec).toBe("h264");
    }
    expect(applyStreamProfile(baseConfig(), "youtube_1440p60_av1").enhanced_rtmp).toBe(true);
    expect(applyStreamProfile(baseConfig(), "twitch_1080p60").enhanced_rtmp).toBe(false);
  });
});

describe("streamTelemetry", () => {
  it("sanitizes samples and trims to maxSamples", () => {
    const sanitized = pushTelemetrySample([], {
      bitrateKbps: Number.NaN,
      dropRatePercent: 150,
    });
    expect(sanitized).toEqual([{ bitrateKbps: 0, dropRatePercent: 100 }]);

    const negative = pushTelemetrySample([], { bitrateKbps: -100, dropRatePercent: -5 });
    expect(negative).toEqual([{ bitrateKbps: 0, dropRatePercent: 0 }]);

    const nonFinite = pushTelemetrySample([], {
      bitrateKbps: Number.POSITIVE_INFINITY,
      dropRatePercent: Number.NaN,
    });
    expect(nonFinite).toEqual([{ bitrateKbps: 0, dropRatePercent: 0 }]);

    let history: TelemetrySample[] = [];
    for (let i = 1; i <= 3; i++) {
      history = pushTelemetrySample(history, { bitrateKbps: i * 1000, dropRatePercent: i }, 2);
    }
    expect(history).toEqual([
      { bitrateKbps: 2000, dropRatePercent: 2 },
      { bitrateKbps: 3000, dropRatePercent: 3 },
    ]);

    let capped: TelemetrySample[] = [];
    for (let i = 0; i < 61; i++) {
      capped = pushTelemetrySample(capped, { bitrateKbps: i, dropRatePercent: 0 });
    }
    expect(capped).toHaveLength(60);
    expect(capped[0]!.bitrateKbps).toBe(1);
    expect(capped.at(-1)!.bitrateKbps).toBe(60);
  });

  it("summarizes bitrate statistics and classifies drop health", () => {
    expect(summarizeTelemetry([])).toEqual({
      avgBitrateKbps: 0,
      minBitrateKbps: 0,
      maxBitrateKbps: 0,
      latestDropRatePercent: 0,
      health: "good",
    });

    const summary = summarizeTelemetry([
      { bitrateKbps: 4000, dropRatePercent: 0 },
      { bitrateKbps: 6000, dropRatePercent: 12 },
      { bitrateKbps: 5000, dropRatePercent: 2 },
    ]);
    expect(summary).toEqual({
      avgBitrateKbps: 5000,
      minBitrateKbps: 4000,
      maxBitrateKbps: 6000,
      latestDropRatePercent: 2,
      health: "warn",
    });

    expect(summarizeTelemetry([{ bitrateKbps: 5000, dropRatePercent: 0.99 }]).health).toBe("good");
    expect(summarizeTelemetry([{ bitrateKbps: 5000, dropRatePercent: 1 }]).health).toBe("warn");
    expect(summarizeTelemetry([{ bitrateKbps: 5000, dropRatePercent: 4.99 }]).health).toBe("warn");
    expect(summarizeTelemetry([{ bitrateKbps: 5000, dropRatePercent: 5 }]).health).toBe("critical");
  });

  it("builds safe sparkline points for empty, single and multiple values", () => {
    expect(buildSparklinePoints([], 56, 16)).toBe("");
    expect(buildSparklinePoints([5000], 56, 16)).toBe("0,8 56,8");

    const points = buildSparklinePoints([1000, 3000, 2000], 100, 20);
    const pairs = points.split(" ").map((pair) => pair.split(",").map(Number) as [number, number]);
    expect(pairs).toHaveLength(3);
    expect(pairs.map(([x]) => x)).toEqual([0, 50, 100]);
    for (const [, y] of pairs) {
      expect(y).toBeGreaterThanOrEqual(1);
      expect(y).toBeLessThanOrEqual(19);
    }
    expect(pairs[0]![1]).toBe(19);
    expect(pairs[1]![1]).toBe(1);

    const flat = buildSparklinePoints([2000, 2000], 50, 10);
    expect(flat).toBe("0,5 50,5");

    const sanitized = buildSparklinePoints([Number.NaN, 1000], 10, 10);
    expect(sanitized).not.toMatch(/NaN/);
  });

  it("keeps sparkline coordinates finite for extreme values of opposite signs", () => {
    const points = buildSparklinePoints([-1e308, 1e308], 56, 16);
    expect(points).not.toMatch(/NaN|Infinity/);
    expect(points).toBe("0,15 56,1");
  });
});

describe("profile and telemetry UI", () => {
  it("applies a one-click stream profile in the output tab while keeping other settings", async () => {
    const user = userEvent.setup();
    const { api, project } = state();
    const base = baseConfig();
    await api.updateOutputConfig({ ...project.output, ...base });
    await resetStudio(api);

    const onClose = vi.fn();
    render(<SettingsModal onClose={onClose} />);
    const dialog = within(screen.getByRole("dialog", { name: "設定" }));
    await user.click(dialog.getByRole("button", { name: "YouTube 1440p60 AV1" }));

    const stream = within(dialog.getByRole("group", { name: "配信エンコード" }));
    expect(stream.getByLabelText("映像コーデック")).toHaveValue("av1");
    expect(stream.getByLabelText("音声コーデック")).toHaveValue("aac");
    expect(stream.getByLabelText("レート制御")).toHaveValue("cbr");
    expect(stream.getByLabelText("映像ビットレート (kbps)")).toHaveValue("12000");
    expect(stream.getByLabelText("音声ビットレート (kbps)")).toHaveValue("192");
    expect(stream.getByLabelText("キーフレーム間隔 (秒)")).toHaveValue("2");
    expect(stream.getByRole("checkbox", { name: "Enhanced RTMP" })).toBeChecked();
    expect(stream.getByLabelText("出力解像度")).toHaveValue("2560x1440");

    await user.click(dialog.getByRole("button", { name: "設定を保存" }));
    await waitFor(() => expect(onClose).toHaveBeenCalledOnce());
    expect((await api.getProject()).output).toMatchObject({
      video_codec: "av1",
      audio_codec: "aac",
      video_bitrate_kbps: 12000,
      audio_bitrate_kbps: 192,
      keyframe_interval_secs: 2,
      fps: 60,
      output_width: 2560,
      output_height: 1440,
      enhanced_rtmp: true,
      rtmp_url: base.rtmp_url,
      record_format: "mkv",
      record_path: "recording.mkv",
      replay_buffer_seconds: 90,
      recording_encoder: base.recording_encoder,
      dynamic_bitrate: true,
      dynamic_bitrate_min_kbps: 2500,
    });
  });

  it("shows a telemetry sparkline while LIVE or REC and hides it when idle", async () => {
    const { api } = state();
    const base = await api.getOutputStats();
    const liveOutput: OutputStatus = {
      ...base,
      effectiveVideoBitrateKbps: 5500,
      recording: { ...base.recording, live: false, video_frames: 0, dropped_frames: 0 },
      streaming: { ...base.streaming, live: true, video_frames: 100, dropped_frames: 2, elapsed_ms: 1000 },
      streamTargets: [],
    };
    useStudio.setState({ output: liveOutput });
    render(<StatusBar />);
    const sparkline = await screen.findByRole("img", { name: "配信ビットレート推移" });
    expect(sparkline).toHaveAttribute("width", "56");
    expect(sparkline).toHaveAttribute("height", "16");
    const title = sparkline.querySelector("title");
    expect(title?.textContent).toContain("平均 5500 kbps");
    expect(title?.textContent).toContain("ドロップ 2.0%");
    expect(sparkline.querySelector("polyline")?.getAttribute("points")).toBe("0,8 56,8");
    cleanup();

    const recOutput: OutputStatus = {
      ...base,
      recording: { ...base.recording, live: true, video_frames: 50, dropped_frames: 0, elapsed_ms: 1000 },
      streaming: { ...base.streaming, live: false, video_frames: 0, dropped_frames: 0 },
    };
    useStudio.setState({ output: recOutput });
    render(<StatusBar />);
    expect(await screen.findByRole("img", { name: "配信ビットレート推移" })).toBeInTheDocument();
    cleanup();

    const idleOutput: OutputStatus = {
      ...base,
      recording: { ...base.recording, live: false, video_frames: 0, dropped_frames: 0 },
      streaming: { ...base.streaming, live: false, video_frames: 0, dropped_frames: 0 },
      virtualCameraLive: false,
    };
    useStudio.setState({ output: idleOutput });
    render(<StatusBar />);
    expect(screen.queryByRole("img", { name: "配信ビットレート推移" })).not.toBeInTheDocument();
    expect(screen.queryAllByRole("status")).toHaveLength(0);
    expect(screen.queryAllByRole("alert")).toHaveLength(0);
  });

  it("uses the default recording bitrate for recording-only telemetry with an empty recording encoder", async () => {
    const { api, project } = state();
    const base = await api.getOutputStats();
    useStudio.setState({
      project: { ...project, output: baseConfig({ video_bitrate_kbps: 9000, recording_encoder: {} }) },
      output: {
        ...base,
        recording: { ...base.recording, live: true },
        streaming: { ...base.streaming, live: false },
      },
    });

    render(<StatusBar />);
    const sparkline = await screen.findByRole("img", { name: "配信ビットレート推移" });
    expect(sparkline.querySelector("title")).toHaveTextContent("平均 6000 kbps");
  });

  it.each(["recording_override", "recording_encoder"] as const)(
    "uses %s for recording-only bitrate telemetry",
    async (key) => {
      const { api, project } = state();
      const base = await api.getOutputStats();
      const config = {
        ...baseConfig({ recording_encoder: undefined }),
        [key]: { video_bitrate_kbps: 4000 },
      };
      useStudio.setState({
        project: { ...project, output: config },
        output: {
          ...base,
          recording: { ...base.recording, live: true },
          streaming: { ...base.streaming, live: false },
        },
      });

      render(<StatusBar />);
      const sparkline = await screen.findByRole("img", { name: "配信ビットレート推移" });
      expect(sparkline.querySelector("title")).toHaveTextContent("平均 4000 kbps");
      expect(sparkline.querySelector("title")).not.toHaveTextContent("平均 6000 kbps");
    },
  );
});
