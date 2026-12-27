import { codecError, videoLabels } from "./codecs";
import { inferPlatformFromUrl, presetFor, streamLimits } from "./streamPlatforms";
import { validStreamUrl } from "./streamUrl";
import type { OutputConfig, PreflightSeverity, StreamPlatform, StreamTarget } from "./types";

function evaluate(config: OutputConfig, platform: StreamPlatform, slot: string, override?: number) {
  const limits = streamLimits(platform);
  if (!limits) return;
  const { recommendedVideoMaxKbps: recommended, hardVideoMaxKbps: hard, audioMinKbps: min,
    audioMaxKbps: max, rtmpVideo, rateControl, keyframeMinSecs, keyframeMaxSecs, recommendedKeyframeSecs } = limits;
  const { video_codec: video = "h264", audio_codec: audio = "aac", rate_control: mode = "cbr",
    audio_bitrate_kbps: sound, keyframe_interval_secs: seconds } = config;
  const rate = Math.max(100, Math.min(override ?? config.video_bitrate_kbps, mode === "vbr" ? 199999 : 200000));
  const issues: string[] = [];
  let failed = false;
  const fail = (message: string) => { failed = true; issues.push(message); };
  const codec = videoLabels[video].split(" ")[0];
  const error = codecError(config, "");
  if ((video === "h265" || video === "av1") && audio === "aac") {
    if (rtmpVideo === "h264_only") fail(`${codec} ではなく H.264 と AAC を使用してください`);
    else if (!config.enhanced_rtmp) fail(`${codec} には Enhanced RTMP が必要です`);
    else if (rtmpVideo === "enhanced_limited") issues.push(`${codec} の受信対応を確認してください（標準は H.264 と AAC）`);
  } else if (error) fail(`${codec} / ${audio.toUpperCase()}：${error}`);
  if (mode !== "cqp") {
    if (hard && rate > hard) fail(`映像 ${rate} kbps は上限 ${hard} kbps を超えています`);
    else if (recommended && rate > recommended) issues.push(`映像 ${rate} kbps は推奨上限 ${recommended} kbps を超えています`);
  }
  if (min && sound < min) issues.push(`音声 ${sound} kbps を ${min} kbps 以上にしてください`);
  if (max && sound > max) issues.push(`音声 ${sound} kbps を ${max} kbps 以下にしてください`);
  if (seconds < keyframeMinSecs || seconds > keyframeMaxSecs)
    issues.push(`キーフレーム ${seconds} 秒を推奨の ${recommendedKeyframeSecs} 秒にしてください`);
  if (mode !== "cbr") {
    if (rateControl === "cbr_required") fail(`${mode.toUpperCase()} を使用中。CBR が必要です`);
    if (rateControl === "cbr_recommended") issues.push(`${mode.toUpperCase()} を使用中。CBR を推奨します`);
  }
  const severity: PreflightSeverity = failed ? "fail" : issues.length ? "warn" : "pass";
  const label = `${slot}（${presetFor(platform).label}）`;
  const summary = [
    mode !== "cqp" && `映像 ${rate} kbps`,
    recommended && `推奨 ${recommended} kbps 以下`, hard && `上限 ${hard} kbps`,
    `音声 ${min ? min + "〜" : ""}${max} kbps${min ? "" : " 以下"}`,
    `キーフレーム推奨 ${recommendedKeyframeSecs} 秒`,
    rateControl !== "any" && (rateControl === "cbr_required" ? "CBR 必須" : "CBR 推奨"),
    rtmpVideo === "enhanced_supported" ? "Enhanced RTMP 対応"
      : rtmpVideo === "enhanced_limited" ? "Enhanced RTMP は一部対応" : video === "h264" && audio === "aac" && "H.264 と AAC",
  ].filter(Boolean).join(" · ");
  return { label, severity, issues, summary };
}

export function targetGuide(config: OutputConfig, target: StreamTarget, index: number) {
  const base = target.url_base.trim();
  if (!target.enabled || (base && (!validStreamUrl(base) || /^srt:/i.test(base)))) return;
  const platform = target.platform === "custom" ? inferPlatformFromUrl(base) : target.platform;
  if (platform) return evaluate(config, platform, `ターゲット ${index + 1}`, target.video_bitrate_kbps);
}

export function platformGuides(config: OutputConfig, targets: StreamTarget[] = [], url = config.rtmp_url) {
  const single = inferPlatformFromUrl(url ?? "");
  return [
    single && evaluate(config, single, "単一配信"),
    ...targets.map((target, i) => targetGuide(config, target, i)),
  ].filter((guide) => guide !== undefined);
}
