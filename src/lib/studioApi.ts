// デュアルバックエンドアダプタ。Tauri では src-tauri/src/commands.rs を invoke し、
// ブラウザ単体では browserEngine が同じ契約で応答する。
import { invoke as tauriInvoke, isTauri } from "@tauri-apps/api/core";
import { createBrowserApi, type BrowserEngineOptions } from "./browserEngine";
import type {
  AudioMeters,
  AudioSourceConfig,
  CommentItem,
  DualCanvasConfig,
  ExportInfo,
  HighlightMarker,
  Layer,
  MagicMoveTransition,
  OutputConfig,
  OutputStats,
  OutputStatus,
  PresetKind,
  PreviewFrame,
  Project,
  Rect,
  Slide,
  SnapResult,
  SubtitleEntry,
  SystemCapabilities,
  TopicItem,
} from "./types";

export interface StudioApi {
  readonly backend: "tauri" | "browser";
  getProject(): Promise<Project>;
  applyPreset(preset: PresetKind): Promise<Project>;
  exportProjectJson(): Promise<string>;
  importProjectJson(json: string): Promise<Project>;
  selectSlide(slideId: string): Promise<Slide>;
  addSlide(slide: Slide): Promise<Slide>;
  deleteSlide(slideId: string): Promise<void>;
  updateTransition(slideId: string, transition: MagicMoveTransition): Promise<Slide>;
  addLayer(slideId: string, layer: Layer): Promise<Layer>;
  updateLayer(slideId: string, layer: Layer): Promise<Layer>;
  deleteLayer(slideId: string, layerId: string): Promise<void>;
  snapLayerRect(rect: Rect, vertical: boolean, threshold: number): Promise<SnapResult>;
  renderPreviewFrame(vertical: boolean): Promise<PreviewFrame>;
  getAudioState(): Promise<AudioSourceConfig[]>;
  updateAudioSource(source: AudioSourceConfig): Promise<AudioSourceConfig>;
  addAudioSource(source: AudioSourceConfig): Promise<AudioSourceConfig>;
  removeAudioSource(sourceId: string): Promise<void>;
  pollAudioMeters(): Promise<AudioMeters>;
  addComment(comment: CommentItem): Promise<CommentItem>;
  simulateComment(): Promise<CommentItem>;
  pinComment(commentId: string, pinned: boolean): Promise<CommentItem>;
  addTopic(topic: TopicItem): Promise<TopicItem>;
  toggleTopic(topicId: string): Promise<string | null>;
  setActiveTopic(topicId: string | null): Promise<string | null>;
  addHighlightMarker(marker: HighlightMarker): Promise<HighlightMarker>;
  exportHighlightClip(path: string, vertical: boolean, markerId: string | null): Promise<ExportInfo>;
  pushSubtitle(subtitle: SubtitleEntry): Promise<SubtitleEntry>;
  clearSubtitle(): Promise<void>;
  toggleSubtitleOverlay(enabled: boolean | null): Promise<boolean>;
  updateDualCanvas(config: DualCanvasConfig): Promise<DualCanvasConfig>;
  updateOutputConfig(config: OutputConfig): Promise<OutputConfig>;
  startRecording(path: string | null): Promise<OutputStats>;
  stopRecording(): Promise<OutputStats>;
  startStreaming(url: string | null): Promise<OutputStats>;
  stopStreaming(): Promise<OutputStats>;
  getOutputStats(): Promise<OutputStatus>;
  getSystemCapabilities(): Promise<SystemCapabilities>;
}

type Invoke = <T>(command: string, args?: Record<string, unknown>) => Promise<T>;

// Tauri v2 はコマンド引数の snake_case を JS 側では camelCase で受ける
export function createTauriApi(invoke: Invoke = tauriInvoke): StudioApi {
  return {
    backend: "tauri",
    getProject: () => invoke("get_project"),
    applyPreset: (preset) => invoke("apply_preset", { preset }),
    exportProjectJson: () => invoke("export_project_json"),
    importProjectJson: (json) => invoke("import_project_json", { json }),
    selectSlide: (slideId) => invoke("select_slide", { slideId }),
    addSlide: (slide) => invoke("add_slide", { slide }),
    deleteSlide: (slideId) => invoke("delete_slide", { slideId }),
    updateTransition: (slideId, transition) =>
      invoke("update_transition", { slideId, transition }),
    addLayer: (slideId, layer) => invoke("add_layer", { slideId, layer }),
    updateLayer: (slideId, layer) => invoke("update_layer", { slideId, layer }),
    deleteLayer: (slideId, layerId) => invoke("delete_layer", { slideId, layerId }),
    snapLayerRect: (rect, vertical, threshold) =>
      invoke("snap_layer_rect", { rect, vertical, threshold }),
    renderPreviewFrame: (vertical) => invoke("render_preview_frame", { vertical }),
    getAudioState: () => invoke("get_audio_state"),
    updateAudioSource: (source) => invoke("update_audio_source", { source }),
    addAudioSource: (source) => invoke("add_audio_source", { source }),
    removeAudioSource: (sourceId) => invoke("remove_audio_source", { sourceId }),
    pollAudioMeters: () => invoke("poll_audio_meters"),
    addComment: (comment) => invoke("add_comment", { comment }),
    simulateComment: () => invoke("simulate_comment"),
    pinComment: (commentId, pinned) => invoke("pin_comment", { commentId, pinned }),
    addTopic: (topic) => invoke("add_topic", { topic }),
    toggleTopic: (topicId) => invoke("toggle_topic", { topicId }),
    setActiveTopic: (topicId) => invoke("set_active_topic", { topicId }),
    addHighlightMarker: (marker) => invoke("add_highlight_marker", { marker }),
    exportHighlightClip: (path, vertical, markerId) =>
      invoke("export_highlight_clip", { path, vertical, markerId }),
    pushSubtitle: (subtitle) => invoke("push_subtitle", { subtitle }),
    clearSubtitle: () => invoke("clear_subtitle"),
    toggleSubtitleOverlay: (enabled) => invoke("toggle_subtitle_overlay", { enabled }),
    updateDualCanvas: (config) => invoke("update_dual_canvas", { config }),
    updateOutputConfig: (config) => invoke("update_output_config", { config }),
    startRecording: (path) => invoke("start_recording", { path }),
    stopRecording: () => invoke("stop_recording"),
    startStreaming: (url) => invoke("start_streaming", { url }),
    stopStreaming: () => invoke("stop_streaming"),
    getOutputStats: () => invoke("get_output_stats"),
    getSystemCapabilities: () => invoke("get_system_capabilities"),
  };
}

export const runningInTauri = () =>
  isTauri() || (typeof window !== "undefined" && "__TAURI_INTERNALS__" in window);

export function createStudioApi(options: BrowserEngineOptions = {}): StudioApi {
  return runningInTauri() ? createTauriApi() : createBrowserApi(options);
}
