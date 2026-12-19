import type { AudioCodec, OutputConfig, VideoCodec } from "./types";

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

export function codecError(config: OutputConfig, url?: string) {
  const { video_codec: video = "h264", audio_codec: audio = "aac" } = config;
  if (url && /^srt:/i.test(url.trim())) {
    if ((video !== "h264" && video !== "h265") || (audio !== "aac" && audio !== "opus"))
      return "SRT (MPEG-TS) は映像に H.264 または H.265、音声に AAC または Opus を選択してください。";
    return;
  }
  switch (url ? "flv" : config.record_format) {
    case "webm":
      if (video === "h264" && audio === "aac") return;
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
