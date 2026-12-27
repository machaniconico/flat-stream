import type { AudioCodec, OutputConfig, RateControlMode, VideoCodec } from "./types";

export type StreamProfileId =
  | "twitch_1080p60"
  | "youtube_1080p60"
  | "youtube_1440p60_av1"
  | "kick_1080p60"
  | "niconico_720p30";

export interface StreamProfile {
  id: StreamProfileId;
  label: string;
  video_codec: VideoCodec;
  audio_codec: AudioCodec;
  rate_control: RateControlMode;
  video_bitrate_kbps: number;
  audio_bitrate_kbps: number;
  keyframe_interval_secs: number;
  fps: number;
  output_width: number;
  output_height: number;
  enhanced_rtmp: boolean;
}

export const STREAM_PROFILES: readonly StreamProfile[] = [
  {
    id: "twitch_1080p60",
    label: "Twitch 1080p60",
    video_codec: "h264",
    audio_codec: "aac",
    rate_control: "cbr",
    video_bitrate_kbps: 6000,
    audio_bitrate_kbps: 160,
    keyframe_interval_secs: 2,
    fps: 60,
    output_width: 1920,
    output_height: 1080,
    enhanced_rtmp: false,
  },
  {
    id: "youtube_1080p60",
    label: "YouTube 1080p60",
    video_codec: "h264",
    audio_codec: "aac",
    rate_control: "cbr",
    video_bitrate_kbps: 9000,
    audio_bitrate_kbps: 192,
    keyframe_interval_secs: 2,
    fps: 60,
    output_width: 1920,
    output_height: 1080,
    enhanced_rtmp: false,
  },
  {
    id: "youtube_1440p60_av1",
    label: "YouTube 1440p60 AV1",
    video_codec: "av1",
    audio_codec: "aac",
    rate_control: "cbr",
    video_bitrate_kbps: 12000,
    audio_bitrate_kbps: 192,
    keyframe_interval_secs: 2,
    fps: 60,
    output_width: 2560,
    output_height: 1440,
    enhanced_rtmp: true,
  },
  {
    id: "kick_1080p60",
    label: "Kick 1080p60",
    video_codec: "h264",
    audio_codec: "aac",
    rate_control: "cbr",
    video_bitrate_kbps: 8000,
    audio_bitrate_kbps: 160,
    keyframe_interval_secs: 2,
    fps: 60,
    output_width: 1920,
    output_height: 1080,
    enhanced_rtmp: false,
  },
  {
    id: "niconico_720p30",
    label: "ニコ生 720p30",
    video_codec: "h264",
    audio_codec: "aac",
    rate_control: "cbr",
    video_bitrate_kbps: 6000,
    audio_bitrate_kbps: 192,
    keyframe_interval_secs: 2,
    fps: 30,
    output_width: 1280,
    output_height: 720,
    enhanced_rtmp: false,
  },
];

export function applyStreamProfile(config: OutputConfig, profileId: StreamProfileId): OutputConfig {
  const profile = STREAM_PROFILES.find((candidate) => candidate.id === profileId) ?? STREAM_PROFILES[0]!;
  return {
    ...config,
    video_codec: profile.video_codec,
    audio_codec: profile.audio_codec,
    rate_control: profile.rate_control,
    video_bitrate_kbps: profile.video_bitrate_kbps,
    audio_bitrate_kbps: profile.audio_bitrate_kbps,
    keyframe_interval_secs: profile.keyframe_interval_secs,
    fps: profile.fps,
    output_width: profile.output_width,
    output_height: profile.output_height,
    enhanced_rtmp: profile.enhanced_rtmp,
  };
}
