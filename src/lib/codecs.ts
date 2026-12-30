import { hasWhipScheme } from "./whipUrl";
import { validStreamUrl } from "./streamUrl";
import { canvasSizeSupported } from "./projectJson";
import { defaultRecordingEncoder, sparseQuality, withoutStreamingOptions } from "./presets";
import type { AudioCodec, OutputConfig, RecordingEncoderConfig, StreamTarget, VideoCodec } from "./types";

export const videoLabels: Record<VideoCodec, string> = {
  h264: "H.264 ｜ RTMP 配信・幅広い機器に対応",
  h265: "H.265 HEVC ｜ 高解像度を小さく保存・対応機器向け",
  av1: "AV1 ｜ 高圧縮・新しいブラウザ向け",
  vp9: "VP9 ｜ WebM・MKV 録画向け",
};

export const audioLabels: Record<AudioCodec, string> = {
  aac: "AAC ｜ RTMP 配信・MP4 に対応",
  opus: "Opus ｜ 低遅延の音声・WebM 向け",
  flac: "FLAC ｜ 可逆圧縮・音源の保管向け",
  alac: "Apple Lossless (ALAC) ｜ Apple 機器向けの可逆圧縮",
  pcm: "PCM ｜ 無圧縮・MKV での編集向け",
};

export function isSvt(profile: RecordingEncoderConfig) {
  return profile.video_codec === "av1" && (profile.encoder === "x264" || profile.encoder === "video_toolbox");
}

export function exceedsSvtLimit(profile: OutputConfig) {
  return isSvt(profile) && profile.rate_control !== "cqp" && profile.video_bitrate_kbps > 100000;
}

export function effectiveRecordingConfig(settings: OutputConfig): OutputConfig {
  const { recording_encoder, ...shared } = settings;
  const output = sparseQuality(withoutStreamingOptions(shared), !!recording_encoder);
  if (recording_encoder) {
    delete output.max_bitrate_kbps;
    delete output.bufsize_kbps;
    delete output.crf_or_qp;
    return { ...output, ...defaultRecordingEncoder(), ...sparseQuality(withoutStreamingOptions(recording_encoder)) };
  }
  if (output.record_format === "webm" && (output.video_codec ?? "h264") === "h264"
    && (output.audio_codec ?? "aac") === "aac") {
    return { ...output, video_codec: "vp9", audio_codec: "opus" };
  }
  return output;
}

function issue(video: boolean, audio: boolean, message: string) {
  if (video || audio) return { video, audio, message };
}

export function codecIssue(config: OutputConfig, url?: string) {
  const { video_codec: video = "h264", audio_codec: audio = "aac" } = url === undefined ? effectiveRecordingConfig(config) : config;
  if (url && hasWhipScheme(url)) return issue(video !== "h264" && video !== "av1", false,
    "WHIP requires H.264 or AV1 video and Opus audio");
  if (url !== undefined && /^srt:/i.test(url.trim())) {
    return issue(video !== "h264" && video !== "h265", audio !== "aac" && audio !== "opus",
      "SRT (MPEG-TS) は映像に H.264 または H.265、音声に AAC または Opus を選択してください。");
  }
  if (url !== undefined && config.enhanced_rtmp && (!url || validStreamUrl(url.trim()))) {
    return issue(video === "vp9", audio !== "aac", "Enhanced RTMP は H.264、H.265、AV1 のいずれかと AAC を選択してください。");
  }
  switch (url !== undefined ? "flv" : config.record_format) {
    case "webm":
      return issue(video !== "vp9" && video !== "av1", audio !== "opus", "WebM は VP9 または AV1 と Opus を選択してください。");
    case "fmp4":
    case "mp4":
      return issue(video === "vp9", audio === "pcm", "MP4 で VP9 と PCM は使用できません。MKV を選択してください。");
    case "flv":
      return issue(video !== "h264", audio !== "aac", "FLV / RTMP は H.264 と AAC を選択してください。");
  }
}

export function codecError(config: OutputConfig, url?: string) {
  return codecIssue(config, url)?.message;
}

export function configuredDestinations(config: OutputConfig, targets: StreamTarget[] = [], includeSingle = true) {
  const urls = targets.filter((t) => t.enabled).map((t) => t.url_base);
  if (includeSingle && config.rtmp_url) urls.unshift(config.rtmp_url);
  return urls.map((url) => url.trim()).filter(validStreamUrl);
}

export function destinationError(config: OutputConfig, targets: StreamTarget[] = [], includeSingle = true) {
  for (const url of configuredDestinations(config, targets, includeSingle)) {
    const problem = codecIssue(config, url);
    if (problem) return problem;
  }
}

export function encodedDimensions(profile: OutputConfig, target?: { width: number; height: number }) {
  const { width, height } = target ?? profile;
  const valid = (w: number, h: number) => canvasSizeSupported(w, h) && w % 2 === 0 && h % 2 === 0;
  if (!valid(width, height)) return null;
  const { output_width: a, output_height: b } = profile;
  if (a == null && b == null) return { width, height };
  if (a == null || b == null || !valid(a, b)) return null;
  if (!target) return { width: a, height: b };
  const long = Math.max(a, b), short = Math.min(a, b);
  return width >= height ? { width: long, height: short } : { width: short, height: long };
}

export function qualityControls(profile: OutputConfig) {
  const { video_codec: codec = "h264", encoder, encoder_preset: preset } = profile;
  const latency = preset === "realtime_ultra" || preset === "low_latency";
  const baseline = codec === "h264" && profile.h264_profile === "baseline";
  const bFrames = codec !== "vp9" && !isSvt(profile) && !(codec === "h265" && encoder === "amf");
  const nvenc = codec !== "vp9" && (encoder === "nvenc" || encoder === "auto");
  return { codec, latency, baseline, bFrames, nvenc, cqp: profile.rate_control === "cqp" };
}
