import { platformGuides } from "../lib/platformGuides";
import { STREAM_PROFILES, applyStreamProfile } from "../lib/streamProfiles";
import { PlatformGuide } from "./PlatformGuide";
import { ChevronDown } from "lucide-react";
import { sparseQuality } from "../lib/presets";
import type { H264Profile, NvencMultipass } from "../lib/types";
import { AccountLinks } from "./AccountLinks";
import { useEffect, useId, useLayoutEffect, useRef, useState } from "react";
import { CompanionDeck } from "./CompanionDeck";
import { EngineSummary } from "./EngineSummary";
import { encoderPresets } from "../lib/encoderPresets";
import { localSettings, validPort, textureName, textureSettings, validTextureName } from "../lib/localSettings";
import { loadHotkeys, saveHotkeys } from "../lib/hotkeys";
import { HotkeySettings } from "./HotkeySettings";
import { audioLabels, codecError, codecIssue, configuredDestinations, destinationError, effectiveRecordingConfig, exceedsSvtLimit, isSvt, qualityControls, videoLabels } from "../lib/codecs";
import { parseEncoder, parseOutput } from "../lib/projectJson";
import { MAX_RECORD_SPLIT_MINUTES, MAX_RECORD_SPLIT_SIZE_MB, recordFormatExtension, RATE_CONTROL_MODES, type RateControlMode, type RecordingEncoderConfig, type RendererPreference, type OptimizeGoal, type OutputOptimization, VIDEO_CODECS, AUDIO_CODECS, type VideoCodec, type AudioCodec, RECORD_FORMATS, type ObsWsStatus, type OutputConfig, type RecordFormat, type VideoEncoderKind } from "../lib/types";
import { isOnAir, useStudio } from "../store/studio";
import { Modal, NumberField, RecordingTracks, Segmented } from "./ui";

const encoders: VideoEncoderKind[] = ["nvenc", "video_toolbox", "qsv", "amf", "vaapi", "x264"];
const sections = ["出力", "映像", "診断・最適化", "リプレイ", "一般", "ホットキー", "外部連携", "スマホ操作"] as const;
const resolutions: Record<string, string> = {
  "1280x720": "720p HD (1280×720)",
  "1920x1080": "1080p フルHD (1920×1080)",
  "2560x1440": "2K WQHD (2560×1440)",
  "3840x2160": "4K UHD (3840×2160)",
};

function setOutputConfig(config: OutputConfig, auto?: boolean) {
  const { project: { dual_canvas, output }, saveSettings } = useStudio.getState();
  const { width, height, fps } = config;
  const resized = width !== output.width || height !== output.height;
  const fpsChanged = fps !== output.fps;
  const next = parseOutput({ ...config });
  if (!resized && !fpsChanged && (auto === undefined || auto === dual_canvas.auto_reframe)) {
    return saveSettings(next);
  }
  return saveSettings(next, {
    ...dual_canvas,
    auto_reframe: auto ?? dual_canvas.auto_reframe,
    landscape: { ...dual_canvas.landscape, ...(resized && { width, height }), ...(fpsChanged && { fps }) },
    portrait: { ...dual_canvas.portrait, ...(resized && { width: height, height: width }), ...(fpsChanged && { fps }) },
  });
}

async function applyRecommendation(recommended: OutputConfig, patch?: (changes: Partial<OutputConfig>) => void) {
  const { output, project } = useStudio.getState();
  if (isOnAir(output)) return "出力を停止してから適用してください。";
  const problem = destinationError(recommended, project.stream_targets);
  if (problem) return problem.message;
  const { width, height, fps, video_bitrate_kbps, audio_bitrate_kbps, encoder_preset, keyframe_interval_secs } = recommended;
  const changes = { width, height, fps, video_bitrate_kbps, audio_bitrate_kbps, encoder_preset, keyframe_interval_secs };
  // 未保存の録画先などは下書きにだけ残し、診断対象の項目だけを保存する。
  const failure = await setOutputConfig({ ...project.output, ...changes });
  if (!failure) patch?.(changes);
  return failure;
}

function TextureSettings() {
  const [name, setName] = useState(textureName);
  const valid = validTextureName(name);
  const [temporary, setTemporary] = useState(false);
  function commit() {
    if (valid) setTemporary(!textureSettings.write(name));
  }
  return <section aria-label="テクスチャ共有" className="section space-y-2">
    <h3 className="heading">テクスチャ共有</h3>
    <label className="block">
      <span className="label">送信者名</span>
      <input className="field" value={name} aria-invalid={!valid} aria-describedby="texture-name-hint"
        onChange={(e) => setName(e.target.value)}
        onBlur={commit}
        onKeyDown={(e) => { if (e.key === "Escape" || e.key === "Enter") commit(); }} />
    </label>
    <p id="texture-name-hint" aria-live="polite" className={!valid ? "text-rec" : temporary ? "text-warn" : "text-muted"}>
      {!valid ? "半角英数字を含む64文字以内で入力してください（途中空白・-・_ 可）。"
        : temporary ? "保存できなかったため、このセッションでのみ有効です。" : "次回の共有開始時に使用します。"}
    </p>
  </section>;
}

const sizes = Object.keys(resolutions);
const portraitSizes = sizes.map((size) => size.split("x").reverse().join("x"));
const sizeLabels = ["720p", "1080p", "1440p", "4K"];
const qualityFields = ["h264_profile", "b_frames", "nvenc_multipass", "nvenc_lookahead",
  "nvenc_spatial_aq", "nvenc_temporal_aq", "color_metadata"] as const;

function QualityFields({ profile, change, scope, prefix, open, toggle, inherited, invalidId }: {
  profile: OutputConfig;
  change: (patch: RecordingEncoderConfig) => void;
  scope: "stream" | "record";
  prefix: string;
  open: boolean;
  toggle: () => void;
  inherited?: string;
  invalidId?: string;
}) {
  const id = prefix + "-" + scope + "-";
  const trigger = useRef<HTMLButtonElement>(null);
  const focused = useRef<HTMLElement | null>(null);
  useLayoutEffect(() => {
    if (focused.current && !focused.current.isConnected) {
      focused.current = null;
      if (document.activeElement === document.body) trigger.current?.focus({ preventScroll: true });
    }
  });
  const { codec, latency, baseline, bFrames, nvenc, cqp } = qualityControls(profile);
  const locked = !!inherited;
  const toolbox = profile.encoder === "video_toolbox";
  const forced = latency || baseline;
  const count = forced ? 0 : toolbox && profile.b_frames !== 0 ? "" : profile.b_frames ?? "";
  const size = profile.output_width == null ? "" : `${profile.output_width}x${profile.output_height}`;
  const attrs = (key: string, help?: string, disabled = false) => {
    const invalid = invalidId === id + key;
    return {
      id: id + key, disabled: locked || disabled,
      "aria-invalid": invalid,
      "aria-describedby": [inherited, help && id + help, invalid && prefix + "-error"].filter(Boolean).join(" ") || undefined,
    };
  };
  const lookahead = attrs("nvenc_lookahead", "nvenc-help", cqp || latency);
  return <div className="grid min-w-0 grid-cols-1 gap-2 wrap-anywhere [&_label]:min-w-0 [&_.field:disabled]:opacity-60">
    <label className="label" htmlFor={id + "size"}>出力解像度
      <select className="field num" {...attrs("size", "size-help")} value={size}
        onChange={(event) => {
          const [output_width, output_height] = event.target.value ? event.target.value.split("x").map(Number) : [];
          change({ output_width, output_height });
        }}>
        <option value="">キャンバスに合わせる</option>
        {[sizes, portraitSizes].map((group, i) => <optgroup key={i} label={i ? "縦向き" : "横向き"}>
          {group.map((value, j) => <option key={value} value={value}>{sizeLabels[j]}（{value.replace("x", " × ")}）</option>)}
        </optgroup>)}
        {size && !sizes.includes(size) && !portraitSizes.includes(size) &&
          <option value={size}>{size.replace("x", " × ")}</option>}
      </select>
    </label>
    <p id={id + "size-help"} className="text-xs leading-relaxed text-muted">
      キャンバス（{profile.width} × {profile.height}）を保ち、出力だけを正方形ピクセルで拡大・縮小します。
      縦横比が違うと映像が伸び縮みします。
      {scope === "stream" && "マルチ配信では配信先のキャンバスの向きに合わせて長辺と短辺を配置します。"}
    </p>
    <button type="button" ref={trigger} aria-expanded={open} aria-controls={id + "panel"}
      className="btn min-h-11 min-w-0 justify-between whitespace-normal text-left transition-none active:transform-none"
      onClick={(event) => { event.currentTarget.focus({ preventScroll: true }); toggle(); }}>
      詳細画質・互換性設定
      <ChevronDown size={16} aria-hidden="true" className={open ? "rotate-180" : ""} />
    </button>
    <div id={id + "panel"} hidden={!open} onFocus={(event) => { focused.current = event.target; }}>
      {open && <div className="grid min-w-0 grid-cols-1 gap-3 py-1">
        {codec === "h264" && <label className="label" htmlFor={id + "h264_profile"}>H.264 プロファイル
          <select className="field" {...attrs("h264_profile")} value={profile.h264_profile ?? ""}
            onChange={(e) => change({ h264_profile: e.target.value as H264Profile || undefined })}>
            <option value="">自動</option>
            <option value="high">High</option><option value="main">Main</option><option value="baseline">Baseline</option>
          </select>
        </label>}
        {bFrames && <div>
          <label className="label" htmlFor={id + "b_frames"}>最大 B フレーム数
            <select className="field" {...attrs("b_frames", "b-help", forced)} value={count}
              onChange={(e) => change({ b_frames: e.target.value ? Number(e.target.value) : undefined })}>
              <option value="">自動</option>
              {(toolbox ? [0] : [0, 1, 2, 3]).map((n) => <option key={n}>{n}</option>)}
            </select>
          </label>
          <p id={id + "b-help"} className="mt-1 text-xs text-muted">
            {forced ? "Baseline または低遅延プリセットでは 0 に固定されます。" : "自動ではエンコーダーが決定します。"}
            {toolbox && "VideoToolbox では自動と 0 のみ選べます。"}
            {codec === "av1" && profile.encoder === "auto" && "AV1 では対応するハードウェアエンコーダーに限り適用されます。"}
          </p>
        </div>}
        {nvenc && <>
          <label className="label" htmlFor={id + "nvenc_multipass"}>NVENC マルチパス
            <select className="field" {...attrs("nvenc_multipass", "nvenc-help", cqp || latency)}
              value={profile.nvenc_multipass ?? ""}
              onChange={(e) => change({ nvenc_multipass: e.target.value as NvencMultipass || undefined })}>
              <option value="">自動</option><option value="disabled">無効</option>
              <option value="qres">1/4 解像度</option><option value="fullres">フル解像度</option>
            </select>
          </label>
          <NumberField integer label="NVENC 先読み (フレーム)" id={lookahead.id} min={0} max={32}
            describedBy={lookahead["aria-describedby"]} invalid={lookahead["aria-invalid"]} disabled={lookahead.disabled}
            value={profile.nvenc_lookahead} onClear={() => change({ nvenc_lookahead: undefined })}
            onCommit={(nvenc_lookahead) => change({ nvenc_lookahead })} />
          {(["nvenc_spatial_aq", "nvenc_temporal_aq"] as const).map((key) =>
            <label key={key} htmlFor={id + key} className="flex min-h-11 items-center gap-2 has-disabled:text-muted">
              <input type="checkbox" {...attrs(key, "nvenc-help", cqp || (latency && key === "nvenc_temporal_aq"))}
                checked={profile[key] ?? false} onChange={(e) => change({ [key]: e.target.checked })} />
              {key === "nvenc_spatial_aq" ? "NVENC 空間 AQ" : "NVENC 時間 AQ"}
            </label>)}
          <p id={id + "nvenc-help"} className="text-xs leading-relaxed text-muted">
            {profile.encoder === "auto" && "自動選択で NVENC が使われる場合に適用されます。"}
            {cqp ? "CQP では NVENC の画質設定は無効です。" : latency
              ? "低遅延プリセットでは空間 AQ のみ使えます。" : "先読みは 0〜32 フレームで、空欄は自動です。"}
          </p>
        </>}
        <label className="label" htmlFor={id + "color_metadata"}>色メタデータ
          <select className="field" {...attrs("color_metadata")} value={profile.color_metadata ?? "auto"}
            onChange={(e) => change({ color_metadata: e.target.value === "bt709" ? "bt709" : undefined })}>
            <option value="auto">自動</option><option value="bt709">BT.709（リミテッド）</option>
          </select>
        </label>
      </div>}
    </div>
  </div>;
}

function EncoderFields({ profile, change, targetId, codecId, invalid, advisory, transport }: {
  profile: OutputConfig;
  change: (patch: RecordingEncoderConfig) => void;
  targetId: string;
  codecId?: string;
  invalid?: ReturnType<typeof codecIssue>;
  advisory?: string;
  transport?: ReturnType<typeof destinationError>;
}) {
  const id = useId();
  const capabilities = useStudio((s) => s.capabilities);
  const encodersFor = (codec: VideoCodec) => capabilities?.encodersByCodec?.[codec]
    ?? (codec === "h264" ? capabilities?.availableEncoders : capabilities?.availableEncoders.filter((k) => k === "x264"));
  const { encoder, video_codec: video = "h264", audio_codec: audio = "aac", encoder_preset: preset,
    rate_control: mode = "cbr", video_bitrate_kbps: target, max_bitrate_kbps: peak } = profile;
  const available = encodersFor(video);
  const vbr = mode === "vbr";
  const autoPeak = Math.min(200000, Math.ceil(3 * target / 2));
  const svt = isSvt(profile);
  const toolbox = encoder === "video_toolbox" && (video === "h264" || video === "h265");
  const badTarget = exceedsSvtLimit(profile);
  const rateHelp = id + "-rate";
  const codecDescription = [advisory && id + "-advisory", codecId].filter(Boolean).join(" ") || undefined;
  const backend = encoder === "auto" ? "自動選択されるエンコーダーによって制限が異なります。"
    : mode === "cqp" ? ""
    : toolbox ? "VideoToolbox は VBV バッファー容量を指定できません。"
    : svt && vbr ? "SVT-AV1 の VBR は平均ビットレートを使用します。"
    : svt ? "SVT-AV1 のバッファーは 20〜10000 ms に調整されます。" : "";

  return <div className="grid min-w-0 grid-cols-1 gap-3 min-[901px]:grid-cols-2 [&>label]:min-w-0">
    <label className="label col-span-full">映像コーデック
      <select className="field" id={targetId + "-video"} value={video} aria-invalid={invalid?.video || transport?.video} aria-describedby={codecDescription}
        onChange={(e) => {
          const video_codec = e.target.value as VideoCodec;
          const options = encodersFor(video_codec);
          change({ video_codec, encoder: options && !options.includes(encoder) ? "auto" : encoder });
        }}>
        {VIDEO_CODECS.map((key) => <option key={key} value={key}>{videoLabels[key]}</option>)}
      </select>
    </label>
    <label className="label col-span-full">音声コーデック
      <select className="field" id={targetId + "-audio"} value={audio} aria-invalid={invalid?.audio || transport?.audio} aria-describedby={codecDescription}
        onChange={(e) => change({ audio_codec: e.target.value as AudioCodec })}>
        {AUDIO_CODECS.map((key) => <option key={key} value={key}>{audioLabels[key]}</option>)}
      </select>
    </label>
    {advisory && <p id={id + "-advisory"} aria-live="polite" className="col-span-full text-xs text-warn">{advisory}</p>}
    {transport && <p className="col-span-full text-xs text-warn">録画だけ別コーデックにする場合は「録画エンコードを配信と分ける」を選択してください。</p>}
    <label className="label col-span-full">映像エンコーダー
      <select className="field" value={encoder} disabled={!available || video === "vp9"}
        onChange={(e) => change({ encoder: e.target.value as VideoEncoderKind })}>
        <option value="auto">{available ? "自動 (Auto)" : "検出中…"}</option>
        {encoders.map((kind) => <option key={kind} value={kind} disabled={!available?.includes(kind)}>
          {kind === "x264" && video !== "h264" ? "ソフトウェア (CPU)" : kind.toUpperCase()}
        </option>)}
      </select>
    </label>
    {(video === "vp9" || svt) &&
      <p className="col-span-full text-xs text-muted">この設定では CPU で {video === "vp9" ? "VP9" : "AV1"} をエンコードします。</p>}
    <label className="label col-span-full">エンコーダープリセット
      <select className="field" value={preset} aria-describedby={id + "-preset"}
        onChange={(e) => change({ encoder_preset: e.target.value })}>
        {Object.entries(encoderPresets).map(([key, description]) =>
          <option key={key} value={key}>{key} ｜ {description}</option>)}
      </select>
    </label>
    <div id={id + "-preset"} className="col-span-full text-xs leading-relaxed">
      <strong>{preset} ｜ {encoderPresets[preset]}</strong>
      <p className="text-muted">遅延を抑えたいときは低負荷、細部を鮮明に残したいときは高画質を選びます。負荷が高すぎるとコマ落ちが発生します。</p>
    </div>
    <label className="label col-span-full">レート制御
      <select className="field" value={mode} onChange={(e) => change({ rate_control: e.target.value as RateControlMode })}>
        {RATE_CONTROL_MODES.map((key) => <option key={key} value={key}>{key === "cqp" ? "CQP / CRF" : key.toUpperCase()}</option>)}
      </select>
    </label>
    <div className="col-span-full grid grid-cols-1 grid-rows-3 gap-3 min-[901px]:grid-cols-2 min-[901px]:grid-rows-2">
      {mode === "cqp" ? <NumberField key="quality" integer label="品質 (CRF / QP)" value={profile.crf_or_qp}
        min={0} max={51} automatic={23} describedBy={rateHelp}
        onClear={() => change({ crf_or_qp: undefined })} onCommit={(crf_or_qp) => change({ crf_or_qp })} /> : <>
        <NumberField integer id={targetId} label="映像ビットレート (kbps)" value={target}
          min={100} max={vbr ? 199999 : 200000} invalid={badTarget} describedBy={badTarget ? rateHelp : undefined}
          onCommit={(video_bitrate_kbps) => change({ video_bitrate_kbps })} />
        {vbr && <NumberField integer label="最大ビットレート (kbps)" value={peak}
          min={target + 1} max={200000} automatic={autoPeak} disabled={svt} describedBy={rateHelp}
          onClear={() => change({ max_bitrate_kbps: undefined })} onCommit={(max_bitrate_kbps) => change({ max_bitrate_kbps })} />}
        <NumberField integer label="VBV バッファー (kbit)" value={profile.bufsize_kbps}
          min={100} max={400000} automatic={2 * (vbr ? peak ?? autoPeak : target)}
          disabled={toolbox || (svt && vbr)} describedBy={rateHelp}
          onClear={() => change({ bufsize_kbps: undefined })} onCommit={(bufsize_kbps) => change({ bufsize_kbps })} />
      </>}
    </div>
    <div id={rateHelp} aria-live="polite" className="col-span-full min-h-20 text-xs leading-4 text-muted min-[460px]:min-h-12">
      {badTarget && <p className="text-rec">SVT-AV1 の映像ビットレートは 100000 kbps 以下にしてください。</p>}
      空欄は自動設定です。{mode === "cqp" && "値が小さいほど高画質になります。"}{backend}
    </div>
    {audio === "aac" || audio === "opus" ? (
      <NumberField integer label="音声ビットレート (kbps)" value={profile.audio_bitrate_kbps} min={16} max={2048}
        onCommit={(audio_bitrate_kbps) => change({ audio_bitrate_kbps })} />
    ) : <p className="self-end text-xs text-muted">音声ビットレートは自動で決まります。</p>}
    <NumberField integer label="キーフレーム間隔 (秒)" value={profile.keyframe_interval_secs} min={1} max={10}
      onCommit={(keyframe_interval_secs) => change({ keyframe_interval_secs })} />
  </div>;
}

const splitFields = [
  { key: "split_minutes", label: "分割時間（分）", max: MAX_RECORD_SPLIT_MINUTES },
  { key: "split_size_mb", label: "分割サイズ（MB）", max: MAX_RECORD_SPLIT_SIZE_MB },
] as const;

export function SettingsModal({ onClose }: { onClose: () => void }) {
  const [tab, setTab] = useState<(typeof sections)[number]>("出力");
  const immediateTab = tab === "診断・最適化" || tab === "スマホ操作" || tab === "外部連携";
  const [initialBindings] = useState(loadHotkeys);
  const [bindings, setBindings] = useState(initialBindings);
  const [config, setConfig] = useState(() => {
    const output = useStudio.getState().project.output;
    return output.record_path === "recording.mp4" && output.record_format !== "mp4"
      ? { ...output, record_path: "recording." + recordFormatExtension(output.record_format) } : output;
  });
  const targets = useStudio((s) => s.project.stream_targets);
  const browser = useStudio((s) => s.api.backend !== "tauri");
  const [splitDrafts, setSplitDrafts] = useState(() => ({
    split_minutes: String(config.split_minutes ?? 0),
    split_size_mb: String(config.split_size_mb ?? 0),
  }));
  const [floorDraft, setFloorDraft] = useState<string>();
  const cqp = config.rate_control === "cqp";
  const floorEnabled = config.dynamic_bitrate && !cqp;
  const floorText = floorDraft ?? String(config.dynamic_bitrate_min_kbps ?? "");
  const invalidFloor = !!floorEnabled && !!floorText.trim() && !/^\d+$/.test(floorText.trim());
  const nominal = config.video_bitrate_kbps;
  const automatic = Math.min(nominal, Math.max(500, Math.floor(nominal / 2)));
  const [streamOpen, setStreamOpen] = useState(false);
  const [recordOpen, setRecordOpen] = useState(false);
  const [invalidId, setInvalidId] = useState<string>();
  const [auto, setAuto] = useState(() => useStudio.getState().project.dual_canvas.auto_reframe);
  const [error, setError] = useState<string | null>(null);
  const switching = useStudio((s) => s.pending.renderer);
  const busy = useStudio((s) => s.pending.project || s.pending.renderer);
  const preference = useStudio((s) => s.rendererPreference);
  const canSelect = useStudio((s) => !!s.api.selectRendererBackend);
  const active = useStudio((s) => isOnAir(s.output));
  const capabilities = useStudio((s) => s.capabilities);
  const renderer = capabilities?.renderer;
  const size = `${config.width}x${config.height}`;
  const patch = (changes: Partial<OutputConfig>) => {
    setConfig((current) => {
      const next = sparseQuality({ ...current, ...changes });
      if (!next.recording_encoder) delete next.recording_encoder;
      if (changes.rate_control !== undefined || changes.video_bitrate_kbps !== undefined) {
        Object.assign(next, parseEncoder(next));
        if (next.dynamic_bitrate_min_kbps != null)
          next.dynamic_bitrate_min_kbps = Math.min(next.dynamic_bitrate_min_kbps, next.video_bitrate_kbps);
      }
      return next;
    });
    if (changes.rate_control === "cqp" || changes.dynamic_bitrate === false) setFloorDraft(undefined);
    setError(null);
    setInvalidId(undefined);
  };
  const changeRecording = (changes: RecordingEncoderConfig) => {
    setConfig((current) => ({
      ...current, recording_encoder: parseEncoder({ ...effectiveRecordingConfig(current), ...changes }),
    }));
    setError(null);
    setInvalidId(undefined);
  };
  const changeFormat = (record_format: RecordFormat) => {
    const stem = config.record_path.replace(/\.[^./\\]+$/, "");
    patch({ record_format, record_path: stem ? `${stem}.${recordFormatExtension(record_format)}` : "" });
  };
  const id = useId();
  const recording = effectiveRecordingConfig(config);
  const separate = !!config.recording_encoder;
  const recordingIssue = codecIssue(config);
  const incompatible = recordingIssue?.message;
  const transport = destinationError(config, targets);
  const hasDestination = configuredDestinations(config, targets).length > 0;
  // Without a streaming destination, inherited recording errors apply to the pair.
  const inheritedIssue = recordingIssue && !hasDestination
    ? { ...recordingIssue, video: true, audio: true } : recordingIssue;
  const guides = platformGuides(config, targets);
  const codecId = incompatible ? id + "-codec-error" : undefined;
  const [focusId, setFocusId] = useState<string>();
  useLayoutEffect(() => {
    if (focusId) {
      document.getElementById(focusId)?.focus();
      setFocusId(undefined);
    }
  }, [focusId, tab]);
  const reportError = (message: string, field?: string) => {
    setError(message);
    setInvalidId(field);
    if (field) {
      setTab(field === id + "-canvas" ? "映像" : "出力");
      setFocusId(field);
    }
  };
  const save = async () => {
    const recordingField = separate && config.record_format === "flv"
      ? recordingIssue?.video ? "-record-target-video" : "-record-target-audio"
      : "-format";
    const invalid = incompatible ? recordingField : exceedsSvtLimit(config) ? "-stream-target"
      : separate && exceedsSvtLimit(recording) ? "-record-target" : undefined;
    if (invalid) {
      setTab("出力");
      setFocusId(id + invalid);
      setError(null);
      return;
    }
    for (const { key, label, max } of splitFields) {
      if (!/^\d+$/.test(splitDrafts[key]) || Number(splitDrafts[key]) > max) {
        reportError(`${label}は 0〜${max} の整数で入力してください。`, id + key);
        return;
      }
    }
    if (!config.record_path.toLowerCase().endsWith("." + recordFormatExtension(config.record_format))) {
      reportError(`録画先のファイル名は .${recordFormatExtension(config.record_format)} で終わるようにしてください。`, id + "-path");
      return;
    }
    if (transport || invalidFloor) {
      setTab("出力");
      setFocusId(id + (transport ? transport.video ? "-stream-target-video" : "-stream-target-audio" : "-floor"));
      return;
    }
    const { dual_canvas, output } = useStudio.getState().project;
    const saveOutput = tab === "出力" || config !== output || auto !== dual_canvas.auto_reframe;
    const failure = saveOutput ? await setOutputConfig(config, auto) : null;
    if (failure) {
      const scope = separate && failure.includes("recording_encoder") ? "record" : "stream";
      const key = qualityFields.find((key) => failure.includes(key));
      if (key) {
        (scope === "stream" ? setStreamOpen : setRecordOpen)(true);
        reportError(failure, id + "-" + scope + "-" + key);
      } else if (/output_width|output_height/.test(failure)) {
        reportError(failure, id + "-" + scope + "-size");
      } else if (/width and height|output dimensions|解像度/.test(failure)) {
        reportError(failure, id + "-canvas");
      } else reportError(failure);
    } else {
      if (bindings !== initialBindings && !saveHotkeys(bindings)) {
        useStudio.getState().notify("error", "ホットキーはこのセッションでのみ有効です。");
      }
      onClose();
    }
  };

  // A keyboard or assistive-technology click need not move focus. Allow
  // the active field's blur commit to render before validating the draft.
  const [saveRequested, setSaveRequested] = useState(false);
  useLayoutEffect(() => {
    if (!saveRequested) return;
    setSaveRequested(false);
    if (!active && !busy) void save();
  }, [saveRequested]);

  return (
    <Modal fixedControls title="設定" onClose={() => !busy && onClose()}>
      <div className="[&_.seg]:grid [&_.seg]:grid-cols-2 min-[460px]:[&_.seg]:grid-cols-4 [&_.seg]:gap-2 [&_.seg>button]:min-h-11 [&_.seg>button]:min-w-11"><Segmented label="設定カテゴリ" value={tab} onChange={setTab} focusFirst
        options={sections.map((value) => ({ value, label: value }))} /></div>
      <div key={tab} className="my-1 min-h-0 flex-1 overflow-y-auto px-1 [scrollbar-gutter:stable]">
      {tab === "診断・最適化" ? <OptimizationPanel active={active} patch={patch} />
        : tab === "スマホ操作" ? <CompanionDeck />
        : tab === "外部連携" ? <><TextureSettings /><AccountLinks /><ObsWebsocketSettings /></> : <>
      <fieldset disabled={active || busy} aria-describedby={active ? "output-lock" : undefined} className="my-4 grid min-w-0 min-h-48 [&_.field]:pointer-coarse:min-h-11 grid-cols-2 content-start gap-3">
        {tab === "ホットキー" && <HotkeySettings bindings={bindings} onChange={setBindings} />}
        {tab === "出力" && <>
          <fieldset className="col-span-full grid min-w-0 gap-2">
            <legend className="mb-1 text-sm font-semibold">配信プロファイル</legend>
            <div className="flex flex-wrap gap-2">
              {STREAM_PROFILES.map((profile) => <button key={profile.id} type="button"
                className="btn min-h-8 min-w-0 px-2 text-xs" disabled={active}
                onClick={() => {
                  setConfig((current) => applyStreamProfile(current, profile.id));
                  setError(null);
                  setInvalidId(undefined);
                }}>
                {profile.label}
              </button>)}
            </div>
          </fieldset>
          <fieldset className="col-span-full grid min-w-0 grid-cols-1 gap-3">
            <legend className="mb-3 text-sm font-semibold">配信エンコード</legend>
            <EncoderFields profile={config} change={patch} targetId={id + "-stream-target"}
              transport={transport} advisory={transport?.message ?? (hasDestination ? undefined : codecError(config, ""))}
              invalid={separate ? undefined : inheritedIssue} codecId={separate ? undefined : codecId} />
            <div className="grid min-w-0 gap-2 border-t border-line pt-2 text-xs leading-relaxed [overflow-wrap:anywhere]">
              <label className="flex min-h-8 items-center gap-2 font-medium pointer-coarse:min-h-11">
                <input type="checkbox" checked={!!config.enhanced_rtmp} aria-describedby={id + "-enhanced"}
                  onChange={(e) => patch({ enhanced_rtmp: e.target.checked })} />
                Enhanced RTMP
              </label>
              <p className="text-muted" id={id + "-enhanced"}>対応する RTMP / RTMPS 配信先で、映像に H.265 または AV1、音声に AAC を使用できます。</p>
              <label className="flex min-h-8 items-center gap-2 font-medium pointer-coarse:min-h-11">
                <input type="checkbox" checked={!!config.dynamic_bitrate} disabled={cqp} aria-describedby={id + "-dynamic"}
                  onChange={(e) => patch({ dynamic_bitrate: e.target.checked })} />
                動的ビットレート
              </label>
              <p className="text-muted" id={id + "-dynamic"}>
                設定値を上限に映像だけを調整します。調整時は一度切断して再接続します。単一配信や自動再接続が無効のターゲットでは、再接続に失敗すると配信が終了します。
                {browser && "ブラウザ版では設定値を表示し、実際の調整はデスクトップ版で行います。"}
                {cqp && <span className="block text-warn" id={id + "-cqp"}>CQP では動的ビットレートを使用できません。</span>}
              </p>
              <label htmlFor={id + "-floor"} className="label">最低映像ビットレート (kbps)</label>
              <input id={id + "-floor"} className="field num min-w-0" inputMode="numeric" step={1}
                disabled={!floorEnabled} value={floorText} placeholder={`自動（${automatic} kbps）`}
                aria-invalid={invalidFloor} aria-describedby={id + "-floor-help" + (cqp ? " " + id + "-cqp" : "")}
                onChange={(e) => setFloorDraft(e.target.value)}
                onBlur={() => {
                  if (invalidFloor) return;
                  patch({ dynamic_bitrate_min_kbps: floorText.trim() ? Math.max(100, Math.min(nominal, Number(floorText))) : undefined });
                  setFloorDraft(undefined);
                }} />
              <p id={id + "-floor-help"} className={invalidFloor ? "text-warn" : "text-muted"} aria-live="polite">
                {invalidFloor && "半角数字で整数を入力してください。"}100〜{nominal} kbps。空欄なら自動（{automatic} kbps）。
              </p>
            </div>
            {guides.map((guide) => <PlatformGuide key={guide.label} guide={guide} />)}
            <QualityFields prefix={id} scope="stream" profile={config} change={patch} invalidId={invalidId}
              open={streamOpen} toggle={() => setStreamOpen(!streamOpen)} />
          </fieldset>
          <fieldset className="col-span-full mt-3 grid min-w-0 grid-cols-1 gap-3 border-t border-line pt-3">
            <legend className="pr-3 text-sm font-semibold">録画エンコード</legend>
            <label className="label">録画形式
              <select id={id + "-format"} className="field" value={config.record_format}
                aria-invalid={!!incompatible} aria-describedby={codecId}
                onChange={(e) => changeFormat(e.target.value as RecordFormat)}>
                {RECORD_FORMATS.map((f) => <option key={f} value={f}>{f === "fmp4" ? "fMP4（クラッシュ対策）" : f.toUpperCase()}</option>)}
              </select>
            </label>
            {incompatible && <p id={codecId} role="alert" aria-live="polite" className="text-xs text-warn">{incompatible}</p>}
            {config.record_format === "fmp4" && <p className="text-xs text-muted">
              異常終了時も、書き込み済みの断片は再生できる場合があります。
            </p>}
            {config.record_format === "mkv" && <>
              <label className="flex min-h-11 cursor-pointer items-center gap-2">
                <input type="checkbox" checked={!!config.auto_remux_mp4} aria-describedby={id + "-remux-help"}
                  onChange={(e) => patch({ auto_remux_mp4: e.target.checked })} />
                録画停止後に MP4 へ変換
              </label>
              <p id={id + "-remux-help"} className="text-xs text-muted">元の MKV ファイルは残ります。</p>
            </>}
            <div className="grid min-w-0 grid-cols-1 gap-3 sm:grid-cols-2">
              {splitFields.map(({ key, label, max }) => <label key={key} className="label min-w-0">{label}
                <input className="field" id={id + key} inputMode="numeric" value={splitDrafts[key]}
                  aria-invalid={invalidId === id + key}
                  aria-describedby={id + "-split-help" + (invalidId === id + key ? " " + id + "-error" : "")}
                  onChange={(e) => {
                    const draft = e.target.value;
                    setSplitDrafts({ ...splitDrafts, [key]: draft });
                    patch(/^\d+$/.test(draft) && Number(draft) <= max ? { [key]: Number(draft) } : {});
                  }} />
              </label>)}
            </div>
            <p className="text-xs text-muted" id={id + "-split-help"}>
              自動分割は 0＝無効。時間かサイズのどちらかに達すると、次のファイルに切り替えます。
            </p>
            <label className="label min-w-0">録画先
              <input className="field" id={id + "-path"} value={config.record_path} aria-invalid={invalidId === id + "-path"}
                aria-describedby={id + "-path-help" + (invalidId === id + "-path" ? " " + id + "-error" : "")}
                onChange={(e) => patch({ record_path: e.target.value })} />
            </label>
            <p id={id + "-path-help"} className="text-xs text-muted">標準の録画先では日時をファイル名に使います。{config.split_minutes || config.split_size_mb ? "分割時はファイル名に連番を付けます。" : "指定したファイルは上書きされます。"}</p>
            <RecordingTracks output mask={config.record_audio_tracks}
              onChange={(record_audio_tracks) => patch({ record_audio_tracks })} />
            <label className="flex min-h-11 cursor-pointer items-center gap-2">
              <input type="checkbox" checked={separate} aria-controls={id + "-editor"}
                onChange={(e) => patch({ recording_encoder: e.target.checked ? parseEncoder(recording) : undefined })} />
              録画エンコードを配信と分ける
            </label>
            {!separate && <p id={id + "-inherit"} role="status" className="text-xs text-muted">
              {recording.video_codec !== config.video_codec
                ? "既定の設定では WebM 録画に VP9 と Opus、RTMP 配信に H.264 と AAC を使います。"
                : "配信と同じ設定で録画します。MKV はすべての組み合わせに対応します。"}
            </p>}
            <div id={id + "-editor"} hidden={!separate} className="min-w-0">
              {separate && <EncoderFields profile={recording} targetId={id + "-record-target"}
                change={changeRecording}
                invalid={recordingIssue} codecId={codecId} />}
            </div>
            <QualityFields prefix={id} scope="record" profile={recording} change={changeRecording}
              inherited={separate ? undefined : id + "-inherit"} invalidId={invalidId}
              open={recordOpen} toggle={() => setRecordOpen(!recordOpen)} />
          </fieldset>
        </>}
        {tab === "映像" && <>
          <label className="label">キャンバス解像度
            <select className="field num" id={id + "-canvas"} aria-invalid={invalidId === id + "-canvas"}
              aria-describedby={invalidId === id + "-canvas" ? id + "-error" : undefined} value={size} onChange={(e) => {
              const [width, height] = e.target.value.split("x").map(Number);
              patch({ width, height });
            }}>
              {Array.from(new Set([...Object.keys(resolutions), size])).map((v) =>
                <option key={v} value={v}>{resolutions[v] ?? v.replace("x", " × ")}</option>)}
            </select>
          </label>
          <label className="label">フレームレート (FPS)
            <select className="field num" value={config.fps} onChange={(e) => patch({ fps: Number(e.target.value) })}>
              {Array.from(new Set([24, 30, 60, config.fps])).map((v) => <option key={v}>{v}</option>)}
            </select>
          </label>
          <div className="col-span-2 space-y-1.5 border-t border-line pt-3 text-xs">
            <label className="label">レンダラーバックエンド
              <select className="field disabled:opacity-50" value={preference}
                disabled={!canSelect || !capabilities} aria-describedby={active ? "renderer-status output-lock" : "renderer-status"}
                onChange={async (event) => {
                  const field = event.currentTarget;
                  await useStudio.getState().selectRendererBackend(field.value as RendererPreference);
                  if (document.activeElement === document.body) field.focus();
                }}>
                <option value="auto">自動 (Auto)</option>
                <option value="gpu">GPU (wgpu)</option>
                <option value="software">ソフトウェア (CPU)</option>
              </select>
            </label>
            <div id="renderer-status" aria-live="polite" className="wrap-anywhere text-muted">
              {switching ? "切替中…" : renderer ? (
                <>
                  稼働中　<span className="font-semibold text-ink">{renderer.backend === "wgpu" ? "GPU (wgpu)" : "CPU (software)"}</span>
                  {renderer.adapterName && <span> · {renderer.adapterName}</span>}
                  {renderer.fallbackReason && <p className="text-xs text-warn">{renderer.fallbackReason}</p>}
                </>
              ) : "稼働状態は未確認です。"}
              <p>{canSelect ? "選択するとすぐに反映されます。キャンセルしても元に戻りません。" : "この環境では切り替えられません。"}</p>
            </div>
          </div>
        </>}
        {tab === "リプレイ" && <>
          <NumberField label="リプレイ保存時間 (秒)" value={config.replay_buffer_seconds} min={5} max={300}
            onCommit={(v) => patch({ replay_buffer_seconds: Math.round(v) })} />
          <p className="col-span-2 text-muted">5〜300 秒。長く設定すると、メモリ使用量を抑えるため映像の解像度が下がります。</p>
        </>}
        {tab === "一般" && <label className="col-span-2 flex items-center gap-2 rounded-md bg-raised p-3">
          <input type="checkbox" checked={auto} onChange={(e) => setAuto(e.target.checked)} />
          デュアルキャンバスの自動リフレーム
        </label>}
      </fieldset>
      {active && <p id="output-lock" className="mb-3 text-warn">変更するには録画・配信・仮想カメラ・リプレイを停止してください。</p>}
      </>}
      </div>
      {error && <p id={id + "-error"} role="alert" className="mb-3 max-h-24 overflow-y-auto wrap-anywhere text-rec">{error}</p>}
      <div className="flex justify-end gap-2 border-t border-line pt-3 [&>button]:min-h-11">
        <button className="btn" disabled={busy} onClick={onClose}>{immediateTab ? "閉じる" : "キャンセル"}</button>
        {!immediateTab && <button className="btn btn-primary" aria-label="設定を保存" disabled={active || busy} onClick={(event) => {
          event.currentTarget.focus();
          setSaveRequested(true);
        }}>
          {switching ? "切替中…" : busy ? "保存中…" : "設定を保存"}
        </button>}
      </div>
    </Modal>
  );
}

export function OptimizationPanel({ active, patch, fixedGoal }: {
  fixedGoal?: OptimizeGoal;
  active: boolean;
  patch?: (changes: Partial<OutputConfig>) => void;
}) {
  const api = useStudio((s) => s.api);
  const busy = useStudio((s) => s.pending.project);
  const [goal, setGoal] = useState<OptimizeGoal>(fixedGoal ?? "auto");
  const [result, setResult] = useState<OutputOptimization>();
  const [pending, setPending] = useState(false);
  const [error, setError] = useState("");
  const [applied, setApplied] = useState(false);
  const diagnose = async (next: OptimizeGoal) => {
    setPending(true);
    setError("");
    setApplied(false);
    setResult(undefined);
    try {
      setResult(await api.diagnoseAndOptimizeOutput(next));
    } catch (e) {
      setError(`診断に失敗しました。もう一度お試しください。 ${String(e)}`);
    } finally {
      setPending(false);
    }
  };
  const specs = result?.specs;
  const config = result?.recommended;
  return (
    <section aria-label="診断・最適化" className="my-4 grid gap-3 text-xs leading-relaxed">
      <div className="flex flex-wrap items-end gap-2">
        {!fixedGoal && <label className="label min-w-36 flex-1">配信用途
          <select className="field" value={goal} disabled={pending || busy} onChange={(event) => {
            const next = event.target.value as OptimizeGoal;
            setGoal(next);
            if (result) void diagnose(next);
          }}>
            <option value="auto">自動</option>
            <option value="game">ゲーム配信</option>
            <option value="talk">雑談・カメラ</option>
            <option value="presentation">技術解説</option>
            <option value="quality_2k">2K 高画質</option>
            <option value="quality_4k">4K 超高画質</option>
          </select>
        </label>}
        <button className="btn mb-[3px]" disabled={pending || busy} onClick={() => void diagnose(goal)}>
          {pending ? "診断中…" : "PC スペックを診断"}
        </button>
      </div>
      {!result && !error && <p role="status" className="text-muted">
        {pending ? "CPU・メモリ・エンコーダーを確認しています。" : "診断すると、用途に合った出力設定を適用前に確認できます。"}
      </p>}
      {result && specs && config && <>
        <div className="border-y border-line py-3">
          <div className="mb-2 flex items-center justify-between">
            <h3 className="font-semibold">PC スペック</h3>
            <span className="rounded bg-select/15 px-2 font-semibold text-select">性能ティア {specs.tier.toUpperCase()}</span>
          </div>
          <dl className="grid grid-cols-[auto_1fr] gap-x-4 gap-y-1 [overflow-wrap:anywhere]">
            <dt className="text-muted">CPU / メモリ</dt>
            <dd>{specs.cpuCores} コア / {specs.totalMemoryMb ? `${Number((specs.totalMemoryMb / 1024).toFixed(1))} GB` : "容量不明"}</dd>
            <dt className="text-muted">OS</dt><dd>{specs.os}</dd>
            <dt className="text-muted">HW エンコーダー</dt>
            <dd>{specs.hardwareEncoder ?? (api.backend === "tauri" ? "未検出" : "未確認")}</dd>
          </dl>
        </div>
        <div aria-live="polite" className="grid gap-1">
          <h3 className="font-semibold">推奨設定</h3>
          <p className="num text-sm font-semibold">{result.summary}</p>
          <p>エンコーダー　{config.encoder === "auto" ? "自動" : config.encoder}</p>
          <p>{config.encoder_preset} ・ {encoderPresets[config.encoder_preset]}</p>
          <p className="text-muted">音声 {config.audio_bitrate_kbps} kbps ・ キーフレーム間隔 {config.keyframe_interval_secs} 秒</p>
          {result.reasons.map((reason) => <p key={reason}>{reason}</p>)}
          {result.warnings.map((warning) => <p key={warning} className="text-warn">注意　{warning}</p>)}
        </div>
        <button className="btn btn-primary" disabled={active || busy || applied} onClick={async () => {
          setError("");
          const failure = await applyRecommendation(config, patch);
          if (failure) setError(failure);
          else setApplied(true);
        }}>おすすめ設定を自動適用</button>
        {applied && <p role="status" className="text-select">おすすめ設定を適用しました。</p>}
      </>}
      {error && <p role="alert" className="text-rec">{error}</p>}
      {!fixedGoal && <EngineSummary />}
      {!fixedGoal && active && <p className="text-warn">適用するには録画・配信・仮想カメラ・リプレイを停止してください。</p>}
    </section>
  );
}

const savedPort = localSettings("flat-stream.obsWebsocket.port");

function ObsWebsocketSettings() {
  const api = useStudio((s) => s.api);
  const { startObsWebsocket: start, stopObsWebsocket: stop, getObsWebsocketStatus: getStatus } = api;
  const available = Boolean(start && stop && getStatus);
  const [port, setPort] = useState(() => {
    const value = savedPort.read();
    return String(typeof value === "number" && validPort(value) ? value : 4455);
  });
  const [password, setPassword] = useState("");
  const [visible, setVisible] = useState(false);
  const [status, setStatus] = useState<ObsWsStatus>();
  const [pending, setPending] = useState(false);
  const [pollFailed, setPollFailed] = useState(false);
  const [error, setError] = useState("");
  const generation = useRef(0);

  useEffect(() => {
    if (!available || !getStatus || pending) return;
    const refresh = async () => {
      const request = ++generation.current;
      try {
        const current = await getStatus();
        if (request !== generation.current) return;
        setStatus(current);
        setPollFailed(false);
      } catch {
        if (request === generation.current) setPollFailed(true);
      }
    };
    void refresh();
    const timer = window.setInterval(refresh, 2000);
    return () => {
      generation.current++;
      window.clearInterval(timer);
    };
  }, [available, getStatus, pending]);

  const running = Boolean(status?.running);
  const invalidPort = !validPort(Number(port));
  const tooLong = new TextEncoder().encode(password).length > 256;
  const toggle = async () => {
    if (!start || !stop || pending || !status) return;
    generation.current++;
    setPending(true);
    setError("");
    setVisible(false);
    try {
      const next = running ? await stop() : await start(Number(port), password || null);
      setStatus(next);
      setPassword("");
      setPollFailed(false);
    } catch (cause) {
      const message = String(cause);
      setError(password && message.includes(password) ? "操作に失敗しました。設定を確認してください。" : message);
    } finally {
      setPending(false);
    }
  };

  const state = !available ? "OBS WebSocket はデスクトップ版専用です"
    : pending ? (running ? "停止処理中…" : "起動中…")
    : pollFailed ? "状態を取得できません。2 秒ごとに再確認します。"
    : !status ? "状態を確認中…"
    : running ? `稼働中 · ${status.address} · 接続 ${status.connections}` : "停止中";

  return (
    <section aria-label="OBS WebSocket" className="my-4 grid gap-3">
      <div className="rounded-md bg-raised px-3 pb-3">
        <label className="flex min-h-11 items-center gap-2 font-semibold">
          <input type="checkbox" role="switch" checked={running} aria-describedby="obs-status obs-note"
            disabled={!available || !status || pending || pollFailed || (!running && (invalidPort || tooLong))}
            onChange={() => void toggle()} />
          OBS WebSocket を有効にする
        </label>
        <p id="obs-status" role="status" aria-atomic="true">{state}</p>
        {(error || status?.lastError) && <p role="alert" className="mt-2 wrap-anywhere text-rec">
          {error || status?.lastError}
        </p>}
      </div>
      <fieldset disabled={!available || running || pending || !status}
        className="grid min-w-0 gap-3 sm:grid-cols-[8rem_1fr] disabled:opacity-60">
        <div>
          <label className="label text-xs" htmlFor="obs-port">ポート</label>
          <input id="obs-port" type="number" min={1024} max={65535} className="field num min-h-11"
            value={running ? status?.port ?? port : port} aria-invalid={invalidPort}
            aria-describedby={invalidPort ? "obs-port-error" : undefined}
            onChange={(e) => {
              const value = e.target.value;
              setPort(value);
              setError("");
              if (validPort(Number(value))) savedPort.write(Number(value));
            }} />
          {invalidPort && <p id="obs-port-error" className="mt-1 text-rec">1024〜65535 の整数を入力してください。</p>}
        </div>
        <div className="min-w-0">
          <label className="label text-xs" htmlFor="obs-password">パスワード</label>
          <div className="flex gap-2">
            <input id="obs-password" type={visible ? "text" : "password"} maxLength={256}
              autoComplete="off" spellCheck={false} className="field min-h-11" value={password}
              placeholder={running && status?.authRequired ? "設定済み" : "任意"}
              aria-invalid={tooLong} aria-describedby={tooLong ? "obs-length" : "obs-note"}
              onChange={(e) => { setPassword(e.target.value); setError(""); }} />
            <button type="button" className="btn min-h-11 min-w-14" aria-controls="obs-password"
              onClick={() => setVisible(!visible)}>{visible ? "隠す" : "表示"}</button>
          </div>
          {tooLong && <p id="obs-length" className="mt-1 text-rec">UTF-8 で 256 バイト以内にしてください。</p>}
        </div>
      </fieldset>
      <div id="obs-note" className="grid gap-1 text-xs text-muted">
        {available && status && (running ? !status.authRequired : !password) &&
          <p className="text-warn">認証なしでは、この端末の他のアプリからも録画や配信を操作できます。</p>}
        {available && <p>切り替えはすぐに反映されます。保存されるのはポートだけです。</p>}
      </div>
    </section>
  );
}
