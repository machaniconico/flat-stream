// src-tauri/src/engine.rs + output.rs と同じ契約で動くブラウザ内エンジン。
// 録画・配信はシミュレーション(ファイル出力も送信もしない)。クリップ書き出しだけは ClipSink 経由で実ファイルを作る。
import { defaultAudioSource, presetProject } from "./presets";
import { clampCanvasSize, parseProject } from "./projectJson";
import { clamp, finiteOr, sanitizeAudio, sanitizeLayer, snapRectToCanvas } from "./scene";
import type { StudioApi } from "./studioApi";
import type {
  AudioSourceConfig,
  CaptureStatus,
  CommentItem,
  ExportInfo,
  MeterReading,
  OutputStats,
  Project,
} from "./types";

export interface ClipSink {
  /** endAt で終わる durationMs 分を書き出す。該当フレームが無ければ null */
  export(options: {
    path: string;
    vertical: boolean;
    endAt: number;
    durationMs: number;
  }): Promise<{ width: number; height: number; frameCount: number; durationMs: number } | null>;
}

const SILENCE_DB = -96;
const HIGHLIGHT_SECONDS = 15;

const SAMPLE_COMMENTS: [string, string, string][] = [
  ["youtube", "みなと", "今の切り返し、すごすぎる！"],
  ["twitch", "kuro_neko", "nice clutch, chat is going wild"],
  ["youtube", "あおい", "音量ちょうど良いです、聞きやすい"],
  ["twitch", "haru_dev", "そのレイアウト切り替えどうやってるの？"],
  ["youtube", "Sora", "初見です。よろしくお願いします"],
  ["twitch", "mugi", "カメラの位置いいね"],
];

const clone = <T>(value: T): T => structuredClone(value);

/** 幅・高さを正の整数にしてから projectJson と同じ clampCanvasSize で出力上限へ丸める */
const withCanvasSize = <T extends { width: number; height: number }>(spec: T): T => {
  const side = (value: number) => Math.round(finiteOr(value, 1));
  const [width, height] = clampCanvasSize(side(spec.width), side(spec.height));
  return { ...spec, width, height };
};

const emptyStats = (): OutputStats => ({
  video_frames: 0,
  audio_blocks: 0,
  video_bytes: 0,
  audio_bytes: 0,
  bytes_written: 0,
  dropped_frames: 0,
  started_at_ms: 0,
  elapsed_ms: 0,
  live: false,
});

export interface BrowserEngineOptions {
  now?: () => number;
  clip?: ClipSink;
}

export function createBrowserApi(options: BrowserEngineOptions = {}): StudioApi {
  const now = options.now ?? (() => Date.now());
  const started = now();
  let project: Project = presetProject("game_stream");
  let activeTopic: string | null = null;
  let subtitleEnabled = true;
  let nextComment = 0;
  let outputSince: number | null = null;
  let bufferedMs = 0;
  const marks = new Map<string, number>();
  type Sink = { stats: OutputStats; startedAt: number };
  const sinks: { recording: Sink; streaming: Sink } = {
    recording: { stats: emptyStats(), startedAt: 0 },
    streaming: { stats: emptyStats(), startedAt: 0 },
  };

  const active = () => sinks.recording.stats.live || sinks.streaming.stats.live;

  const captureStatus = (): CaptureStatus => {
    const layers = project.slides.flatMap((slide) => slide.layers);
    return {
      screen: Object.fromEntries(layers.flatMap(({ kind }) =>
        kind.kind === "screen" ? [[kind.source_id, "virtual"]] : [],
      )),
      camera: Object.fromEntries(layers.flatMap(({ kind }) =>
        kind.kind === "camera" ? [[kind.device_id, "virtual"]] : [],
      )),
      audio: Object.fromEntries(project.audio_sources.map(({ id }) => [id, "virtual"])),
    };
  };

  const missing = (kind: string, id: string) => `Unknown ${kind} '${id}'`;
  const duplicate = (kind: string, id: string) => `Duplicate ${kind} '${id}'`;

  const slideOf = (id: string) => {
    const slide = project.slides.find((item) => item.id === id);
    if (!slide) throw missing("slide", id);
    return slide;
  };

  const requireIdle = () => {
    if (active()) {
      throw "Stop recording and streaming before changing the project or output format";
    }
  };

  const replaceProject = (next: Project) => {
    requireIdle();
    project = next;
    activeTopic = null;
    subtitleEnabled = true;
    marks.clear();
    bufferedMs = 0;
    sinks.recording = { stats: emptyStats(), startedAt: 0 };
    sinks.streaming = { stats: emptyStats(), startedAt: 0 };
    return clone(project);
  };

  const snapshot = (sink: Sink): OutputStats => {
    const stats = { ...sink.stats };
    if (stats.live) {
      const elapsed = Math.max(0, now() - sink.startedAt);
      const frames = Math.floor((elapsed * project.output.fps) / 1000);
      stats.elapsed_ms = elapsed;
      stats.video_frames = frames;
      stats.audio_blocks = frames;
      stats.video_bytes = Math.floor((elapsed * project.output.video_bitrate_kbps) / 8);
      stats.audio_bytes = Math.floor((elapsed * project.output.audio_bitrate_kbps) / 8);
      stats.bytes_written = stats.video_bytes + stats.audio_bytes;
    }
    return stats;
  };

  const start = (mode: "recording" | "streaming") => {
    if (sinks[mode].stats.live) throw "Output is already running";
    const at = now();
    if (!active()) outputSince = at;
    sinks[mode] = { stats: { ...emptyStats(), live: true, started_at_ms: at }, startedAt: at };
    project.output[mode === "recording" ? "record_enabled" : "stream_enabled"] = true;
    return snapshot(sinks[mode]);
  };

  const stop = (mode: "recording" | "streaming") => {
    const stats = snapshot(sinks[mode]);
    stats.live = false;
    sinks[mode] = { stats, startedAt: sinks[mode].startedAt };
    project.output[mode === "recording" ? "record_enabled" : "stream_enabled"] = false;
    if (!active() && outputSince !== null) {
      bufferedMs = Math.min(HIGHLIGHT_SECONDS * 1000, bufferedMs + now() - outputSince);
      outputSince = null;
    }
    return { ...stats };
  };

  const highlightSeconds = () =>
    Math.min(
      HIGHLIGHT_SECONDS,
      (bufferedMs + (outputSince === null ? 0 : now() - outputSince)) / 1000,
    );

  const addComment = (input: CommentItem) => {
    if (project.comments.some((item) => item.id === input.id)) throw duplicate("comment", input.id);
    const comment = clone(input);
    comment.timestamp_ms ||= Math.max(1, now() - started);
    project.comments.push(comment);
    return clone(comment);
  };

  const meterFor = (source: AudioSourceConfig, index: number): MeterReading => {
    if (source.muted) return { rms_db: SILENCE_DB, peak_db: SILENCE_DB };
    const t = now() / 1000;
    const base = source.kind === "microphone" ? -22 : source.kind === "application" ? -18 : -24;
    const wobble =
      Math.sin(t * (5.1 + index * 1.7)) * 5 + Math.sin(t * (1.3 + index * 0.6) + index) * 6;
    const raw = base + wobble;
    if (raw < source.noise_gate_db) return { rms_db: SILENCE_DB, peak_db: SILENCE_DB };
    const rms = clamp(raw + source.gain_db, SILENCE_DB, source.limiter_enabled ? -3 : 6);
    const peak = clamp(rms + 6, SILENCE_DB, source.limiter_enabled ? -1 : 6);
    return { rms_db: rms, peak_db: peak };
  };

  const busMeter = (readings: MeterReading[]): MeterReading => {
    const sum = (key: keyof MeterReading) => {
      const power = readings
        .filter((reading) => reading[key] > SILENCE_DB)
        .reduce((total, reading) => total + 10 ** (reading[key] / 10), 0);
      return power > 0 ? clamp(10 * Math.log10(power), SILENCE_DB, 0) : SILENCE_DB;
    };
    return { rms_db: sum("rms_db"), peak_db: sum("peak_db") };
  };

  // Tauri の invoke と同じく、すべて非同期で返しエラーは文字列で reject する
  const call = <T>(run: () => T): Promise<T> =>
    new Promise((resolve, reject) => {
      try {
        resolve(run());
      } catch (error) {
        reject(error instanceof Error ? error.message : error);
      }
    });

  return {
    backend: "browser",
    getProject: () => call(() => clone(project)),
    applyPreset: (preset) => call(() => replaceProject(presetProject(preset))),
    exportProjectJson: () => call(() => JSON.stringify(project, null, 2)),
    importProjectJson: (json) => call(() => replaceProject(parseProject(json))),
    selectSlide: (slideId) => call(() => clone(slideOf(slideId))),
    addSlide: (slide) =>
      call(() => {
        if (project.slides.some((item) => item.id === slide.id)) throw duplicate("slide", slide.id);
        const next = { ...clone(slide), layers: slide.layers.map(sanitizeLayer) };
        if (new Set(next.layers.map((layer) => layer.id)).size !== next.layers.length) {
          throw duplicate("layer", slide.id);
        }
        project.slides.push(next);
        return clone(next);
      }),
    deleteSlide: (slideId) =>
      call(() => {
        slideOf(slideId);
        project.slides = project.slides.filter((slide) => slide.id !== slideId);
      }),
    updateTransition: (slideId, transition) =>
      call(() => {
        const slide = slideOf(slideId);
        slide.transition = {
          ...transition,
          duration_ms: clamp(transition.duration_ms, 0, 60000),
        };
        return clone(slide);
      }),
    addLayer: (slideId, layer) =>
      call(() => {
        const slide = slideOf(slideId);
        if (slide.layers.some((item) => item.id === layer.id)) throw duplicate("layer", layer.id);
        const next = sanitizeLayer(clone(layer));
        slide.layers.push(next);
        return clone(next);
      }),
    updateLayer: (slideId, layer) =>
      call(() => {
        const slide = slideOf(slideId);
        const index = slide.layers.findIndex((item) => item.id === layer.id);
        if (index < 0) throw missing("layer", layer.id);
        const next = sanitizeLayer(clone(layer));
        slide.layers[index] = next;
        return clone(next);
      }),
    deleteLayer: (slideId, layerId) =>
      call(() => {
        const slide = slideOf(slideId);
        if (!slide.layers.some((layer) => layer.id === layerId)) throw missing("layer", layerId);
        slide.layers = slide.layers.filter((layer) => layer.id !== layerId);
      }),
    snapLayerRect: (rect, vertical, threshold) =>
      call(() => {
        const spec = project.dual_canvas[vertical ? "portrait" : "landscape"];
        return snapRectToCanvas(rect, spec.width, spec.height, threshold);
      }),
    renderPreviewFrame: (vertical) =>
      call(() => {
        // ブラウザでは画面側の Canvas コンポジタが直接描画するため画像は返さない
        const spec = project.dual_canvas[vertical ? "portrait" : "landscape"];
        return { dataUrl: "", width: spec.width, height: spec.height, interpolating: false };
      }),
    getAudioState: () => call(() => clone(project.audio_sources)),
    updateAudioSource: (source) =>
      call(() => {
        const index = project.audio_sources.findIndex((item) => item.id === source.id);
        if (index < 0) throw missing("audio source", source.id);
        const next = sanitizeAudio(clone(source));
        project.audio_sources[index] = next;
        return clone(next);
      }),
    addAudioSource: (source) =>
      call(() => {
        if (project.audio_sources.some((item) => item.id === source.id)) {
          throw duplicate("audio source", source.id);
        }
        const next = sanitizeAudio(defaultAudioSource(clone(source)));
        project.audio_sources.push(next);
        return clone(next);
      }),
    removeAudioSource: (sourceId) =>
      call(() => {
        if (!project.audio_sources.some((item) => item.id === sourceId)) {
          throw missing("audio source", sourceId);
        }
        project.audio_sources = project.audio_sources.filter((item) => item.id !== sourceId);
      }),
    pollAudioMeters: () =>
      call(() => {
        const readings = project.audio_sources.map((source, index) => ({
          source,
          meter: meterFor(source, index),
        }));
        const bus = (name: "monitor" | "stream" | "record") =>
          busMeter(readings.filter((r) => r.source.buses[name]).map((r) => r.meter));
        return {
          sources: Object.fromEntries(readings.map((r) => [r.source.id, r.meter])),
          monitor: bus("monitor"),
          stream: bus("stream"),
          record: bus("record"),
        };
      }),
    addComment: (comment) => call(() => addComment(comment)),
    simulateComment: () =>
      call(() => {
        for (;;) {
          nextComment += 1;
          const [platform, author, message] =
            SAMPLE_COMMENTS[(nextComment - 1) % SAMPLE_COMMENTS.length]!;
          const id = `simulated-${nextComment}`;
          if (project.comments.some((item) => item.id === id)) continue;
          return addComment({ id, author, message, platform, timestamp_ms: 0, pinned: false });
        }
      }),
    pinComment: (commentId, pinned) =>
      call(() => {
        const comment = project.comments.find((item) => item.id === commentId);
        if (!comment) throw missing("comment", commentId);
        comment.pinned = pinned;
        return clone(comment);
      }),
    addTopic: (topic) =>
      call(() => {
        if (project.topics.some((item) => item.id === topic.id)) throw duplicate("topic", topic.id);
        project.topics.push(clone(topic));
        return clone(topic);
      }),
    toggleTopic: (topicId) =>
      call(() => {
        if (activeTopic === topicId) {
          activeTopic = null;
        } else {
          if (!project.topics.some((item) => item.id === topicId)) throw missing("topic", topicId);
          activeTopic = topicId;
        }
        return activeTopic;
      }),
    setActiveTopic: (topicId) =>
      call(() => {
        if (topicId !== null && !project.topics.some((item) => item.id === topicId)) {
          throw missing("topic", topicId);
        }
        activeTopic = topicId;
        return activeTopic;
      }),
    addHighlightMarker: (input) =>
      call(() => {
        if (project.highlights.some((item) => item.id === input.id)) {
          throw duplicate("highlight", input.id);
        }
        const marker = clone(input);
        marker.timestamp_ms ||= Math.max(1, now() - started);
        if (highlightSeconds() > 0) marks.set(marker.id, now());
        project.highlights.push(marker);
        return clone(marker);
      }),
    exportHighlightClip: async (path, vertical, markerId) => {
      if (!/\.mp4$/i.test(path)) throw "Select an output path ending in .mp4";
      if (highlightSeconds() <= 0) throw "The highlight buffer has no captured frames";
      let endAt = now();
      let durationMs = HIGHLIGHT_SECONDS * 1000;
      if (markerId !== null) {
        const marker = project.highlights.find((item) => item.id === markerId);
        if (!marker) throw missing("highlight", markerId);
        const mark = marks.get(markerId);
        if (mark === undefined) throw "The highlighted frames are no longer available";
        endAt = mark;
        if (marker.duration_ms > 0) durationMs = Math.min(durationMs, marker.duration_ms);
      }
      const webm = path.replace(/\.mp4$/i, ".webm");
      const result = await options.clip?.export({ path: webm, vertical, endAt, durationMs });
      if (!result) throw "The highlight buffer has no captured frames";
      return {
        path: webm,
        orientation: vertical ? "portrait" : "landscape",
        width: result.width,
        height: result.height,
        frame_count: result.frameCount,
        duration_ms: result.durationMs,
        stats: { ...emptyStats(), video_frames: result.frameCount },
      } satisfies ExportInfo;
    },
    pushSubtitle: (input) =>
      call(() => {
        const entry = { ...clone(input), end_ms: Math.max(input.start_ms, input.end_ms) };
        const index = project.subtitles.findIndex((item) => item.id === entry.id);
        if (index < 0) project.subtitles.push(entry);
        else project.subtitles[index] = entry;
        return clone(entry);
      }),
    clearSubtitle: () => call(() => undefined),
    toggleSubtitleOverlay: (enabled) =>
      call(() => {
        subtitleEnabled = enabled ?? !subtitleEnabled;
        return subtitleEnabled;
      }),
    updateDualCanvas: (config) =>
      call(() => {
        // Rust の sanitize / projectJson と同じく、各キャンバスを出力上限(長辺 7680・短辺 4320)へ丸める
        const next = clone(config);
        next.landscape = withCanvasSize(next.landscape);
        next.portrait = withCanvasSize(next.portrait);
        project.dual_canvas = next;
        return clone(next);
      }),
    updateOutputConfig: (config) =>
      call(() => {
        requireIdle();
        project.output = { ...withCanvasSize(clone(config)), record_enabled: false, stream_enabled: false };
        return clone(project.output);
      }),
    startRecording: (path) =>
      call(() => {
        if (!/\.mp4$/i.test(path ?? project.output.record_path)) {
          throw "Select an output path ending in .mp4";
        }
        return start("recording");
      }),
    stopRecording: () => call(() => stop("recording")),
    startStreaming: (url) =>
      call(() => {
        const target = url ?? project.output.rtmp_url;
        if (!target) throw "An RTMP URL is required";
        if (!/^rtmps?:\/\/[^\s/]+\/\S+$/i.test(target)) throw "Invalid RTMP URL";
        return start("streaming");
      }),
    stopStreaming: () => call(() => stop("streaming")),
    getOutputStats: () =>
      call(() => ({
        recording: snapshot(sinks.recording),
        streaming: snapshot(sinks.streaming),
        recordingError: null,
        streamingError: null,
        highlightSeconds: highlightSeconds(),
        capture: captureStatus(),
      })),
    getSystemCapabilities: () =>
      call(() => ({
        os: "browser",
        ffmpegAvailable: false,
        ffprobeAvailable: false,
        recordingAvailable: true,
        streamingAvailable: true,
        videoSources: ["screen-0", "camera-0", "color-bars"],
        audioBuses: ["monitor", "stream", "record"],
        capture: captureStatus(),
      })),
  };
}
