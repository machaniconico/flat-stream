import { canvasSizeSupported } from "./projectJson";
import { defaultRecordingEncoder, sparseQuality } from "./presets";
import type { AudioCodec, OutputConfig, RecordingEncoderConfig, VideoCodec } from "./types";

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
  const output = sparseQuality(shared, !!recording_encoder);
  if (recording_encoder) {
    delete output.max_bitrate_kbps;
    delete output.bufsize_kbps;
    delete output.crf_or_qp;
    return { ...output, ...defaultRecordingEncoder(), ...sparseQuality(recording_encoder) };
  }
  if (output.record_format === "webm" && (output.video_codec ?? "h264") === "h264"
    && (output.audio_codec ?? "aac") === "aac") {
    return { ...output, video_codec: "vp9", audio_codec: "opus" };
  }
  return output;
}

export function codecError(config: OutputConfig, url?: string) {
  const { video_codec: video = "h264", audio_codec: audio = "aac" } = url === undefined ? effectiveRecordingConfig(config) : config;
  if (url !== undefined && /^srt:/i.test(url.trim())) {
    if ((video !== "h264" && video !== "h265") || (audio !== "aac" && audio !== "opus"))
      return "SRT (MPEG-TS) は映像に H.264 または H.265、音声に AAC または Opus を選択してください。";
    return;
  }
  switch (url !== undefined ? "flv" : config.record_format) {
    case "webm":
      if ((video !== "vp9" && video !== "av1") || audio !== "opus")
        return "WebM は VP9 または AV1 と Opus を選択してください。";
      break;
    case "mp4":
      if (video === "vp9" || audio === "pcm") return "MP4 で VP9 と PCM は使用できません。MKV を選択してください。";
      break;
    case "flv":
      if (audio !== "aac" || video !== "h264") return "FLV / RTMP は H.264 と AAC を選択してください。";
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
