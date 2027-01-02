// デュアルバックエンドアダプタ。Tauri では src-tauri/src/commands.rs を invoke し、
// ブラウザ単体では browserEngine が同じ契約で応答する。
import { invoke as tauriInvoke, isTauri } from "@tauri-apps/api/core";
import { createBrowserApi, type BrowserEngineOptions } from "./browserEngine";
import type {
  GuestAudioStatus, GuestMixSettings, IceServerConfig, SignalRoom, SignalingStatus,
  SubtitleStyle, SubtitleFormat, SubtitleExportResult, WhisperModelInfo,
  SoundPad,
  StudioMacro,
  AudioCaptureTarget,
  VideoCaptureTarget,
  AudioMeters,
  AudioPluginCatalog, AudioPluginParamDescriptor, AudioPluginParamSnapshot, AudioPluginEditorMode, AudioPluginEditorState,
  AudioPluginHostStatus,
  AudioSourceConfig,
  OAuthClientRequest, OAuthProvider, OAuthStatus, OAuthStreamKey,
  ChatConnectConfig,
  ChatStatus, OsMonitorStatus, OsEventInput,
  CommentItem,
  DirectorConfig,
  DualCanvasConfig,
  Easing,
  TransitionKind,
  StudioModeState,
  DigestExportResult,
  ExportInfo,
  HighlightMarker,
  Layer,
  MagicMoveTransition,
  ObsImportResult,
  UpdateCheckResult, UpdateInstallPlan,
  ObsWsStatus,
  CompanionStatus,
  CompanionAccess,
  OptimizeGoal,
  OutputOptimization,
  OutputConfig,
  StreamTarget, StreamTargetRequest, StreamTargetStatus,
  OutputStats,
  OutputStatus,
  PreflightReport,
  PresetKind,
  PreviewFrame,
  Project,
  Rect,
  Slide,
  SnapResult,
  SubtitleEntry,
  RendererPreference,
  RendererStatus,
  GameCaptureDetailsV2, GameCaptureCapability, GameCaptureStatus, GameCaptureStartRequest,
  SystemCapabilities,
  TextureShareCapability,
  VirtualCameraCapability,
  TopicItem,
  WhisperConfig,
  WhisperStatus,
} from "./types";

export interface PreviewSurfaceLayout {
  generation: number;
  seq: number;
  clientWidth: number;
  clientHeight: number;
  visible: boolean;
  panes: Array<Rect & { vertical: boolean; program: boolean }>;
}
export interface PreviewSurfaceStats {
  mode: "native" | "legacy";
  reason: string | null;
  generation: number;
  presentedSeq: number;
  fps: number;
  lastPresentAgeMs: number | null;
}

export interface BrowserAudioStatus {
  routing: "disabled" | "monitor" | "stream" | "record";
  muted: boolean;
  state: "disabled" | "muted" | "silent" | "unavailable" | "starved" | "waiting" | "active";
}

export interface BrowserSourceStatus {
  state: "unconfigured" | "blocked" | "unavailable" | "stopped" | "starting" | "ready" | "restarting" | "failed";
  reason: null | "css_invalid" | "browser_open_too_large" | "empty_url" | "local_html_required" | "url_denied" | "localhost_approval_required"
    | "host_unavailable" | "native_unavailable" | "browser_only" | "inactive" | "hidden" | "crashed"
    | "timeout" | "protocol_error" | "ring_error" | "host_failed" | "retry_exhausted";
}

export interface StudioApi {
  getBrowserAudioStatus(slideId: string, layerId: string): Promise<BrowserAudioStatus>;
  setBrowserAudioMuted(slideId: string, layerId: string, muted: boolean): Promise<void>;
  getBrowserSourceStatus(slideId: string, layerId: string): Promise<BrowserSourceStatus>;
  refreshBrowserSource(slideId: string, layerId: string): Promise<null>;
  beginBrowserSourceRegistration(slideId: string, layerId: string, kind: "localhost" | "local_html"): Promise<{ ticket: number } | number>;
  approveBrowserLocalhost(slideId: string, layerId: string, ticket: number): Promise<null | void>;
  registerBrowserLocalHtml(slideId: string, layerId: string, ticket: number, html: string): Promise<null>;
  readonly backend: "tauri" | "browser";
  startOsMonitor(): Promise<OsMonitorStatus>;
  stopOsMonitor(): Promise<OsMonitorStatus>;
  getOsMonitorStatus(): Promise<OsMonitorStatus>;
  simulateOsEvent(event: OsEventInput): Promise<OsMonitorStatus>;
  checkForUpdates?(): Promise<UpdateCheckResult>;
  prepareUpdateInstall?(version: string): Promise<UpdateInstallPlan>;
  openUpdatePage?(): Promise<void>;
  startCompanionDeck?(port: number, allowLan: boolean, allowOutputControl: boolean): Promise<CompanionStatus>;
  stopCompanionDeck?(): Promise<CompanionStatus>;
  getCompanionDeckStatus?(): Promise<CompanionStatus>;
  rotateCompanionDeckToken?(): Promise<CompanionStatus>;
  getCompanionDeckAccess?(): Promise<CompanionAccess>;
  startObsWebsocket?(port: number, password: string | null): Promise<ObsWsStatus>;
  stopObsWebsocket?(): Promise<ObsWsStatus>;
  getObsWebsocketStatus?(): Promise<ObsWsStatus>;
  startSignaling?(port: number, allowLan: boolean): Promise<SignalingStatus>;
  stopSignaling?(): Promise<SignalingStatus>;
  getSignalingStatus?(): Promise<SignalingStatus>;
  createSignalRoom?(roomId: string, relayUrl: string | null): Promise<SignalRoom>;
  setSignalRoomIce?(roomId: string, iceServers: IceServerConfig[], allowRelay: boolean): Promise<null>;
  closeSignalRoom?(roomId: string): Promise<boolean>;
  publishSignalOffer?(roomId: string, sdp: string): Promise<null>;
  pollSignalAnswer?(roomId: string): Promise<string | null>;
  pushGuestAudioPcm?(roomId: string, pcmBase64: string, sampleRate: number, channels: number): Promise<GuestAudioStatus>;
  setGuestAudioMix?(roomId: string, mix: GuestMixSettings): Promise<GuestMixSettings>;
  stopGuestAudio?(roomId: string): Promise<boolean>;
  setGuestFrame?(roomId: string, jpeg: string | null): Promise<void>;
  getTextureShareCapability(): Promise<TextureShareCapability>;
  startTextureShare(name: string | null): Promise<void>;
  stopTextureShare(): Promise<void>;
  getVirtualCameraCapability(): Promise<VirtualCameraCapability>;
  startVirtualCamera(device: string | null): Promise<void>;
  stopVirtualCamera(): Promise<void>;
  pushKeystroke(text: string): Promise<void>;
  /** ブラウザ版ではプロジェクトを再読込せずに反映できる。 */
  updateDirector?(config: DirectorConfig): Promise<void>;
  getStudioMode(): Promise<StudioModeState>;
  setStudioMode(enabled: boolean): Promise<StudioModeState>;
  transitionToProgram(durationMs?: number, easing?: Easing, kind?: TransitionKind, swap?: boolean): Promise<StudioModeState>;
  getProject(): Promise<Project>;
  applyPreset(preset: PresetKind): Promise<Project>;
  exportProjectJson(): Promise<string>;
  importObsCollection(json: string): Promise<ObsImportResult>;
  importProjectJson(json: string): Promise<Project>;
  playSoundPad(padId: string): Promise<void>;
  upsertSoundPad(pad: SoundPad): Promise<Project>;
  removeSoundPad(padId: string): Promise<Project>;
  upsertStudioMacro(studioMacro: StudioMacro): Promise<Project>;
  removeStudioMacro(macroId: string): Promise<Project>;
  runStudioMacro(macroId: string): Promise<number>;
  selectSlide(slideId: string): Promise<Slide>;
  renameSlide(slideId: string, name: string): Promise<void>;
  replaceSlides(slides: Slide[], slideId: string): Promise<void>;
  addSlide(slide: Slide): Promise<Slide>;
  deleteSlide(slideId: string): Promise<void>;
  updateTransition(slideId: string, transition: MagicMoveTransition): Promise<Slide>;
  addLayer(slideId: string, layer: Layer): Promise<Layer>;
  updateLayer(slideId: string, layer: Layer): Promise<Layer>;
  deleteLayer(slideId: string, layerId: string): Promise<void>;
  snapLayerRect(rect: Rect, vertical: boolean, threshold: number): Promise<SnapResult>;
  setPreviewSurfaceLayout?(layout: PreviewSurfaceLayout): Promise<PreviewSurfaceStats>;
  getPreviewSurfaceStats?(): Promise<PreviewSurfaceStats>;
  renderPreviewFrame(vertical: boolean, program?: boolean): Promise<PreviewFrame>;
  renderPreviewRaw?(vertical: boolean, program?: boolean): Promise<ArrayBuffer>;
  getDiscoveredAudioPlugins(): Promise<AudioPluginCatalog>;
  scanAudioPlugins(): Promise<AudioPluginCatalog>;
  getAudioPluginParams(sourceId: string, slotId: string): Promise<AudioPluginParamDescriptor[]>;
  setAudioPluginParam(sourceId: string, slotId: string, paramId: string, value: number): Promise<AudioPluginParamSnapshot>;
  openAudioPluginEditor(sourceId: string, slotId: string, mode: AudioPluginEditorMode): Promise<AudioPluginEditorState>;
  closeAudioPluginEditor(sourceId: string, slotId: string): Promise<AudioPluginEditorState>;
  getAudioPluginEditorState(sourceId: string, slotId: string): Promise<AudioPluginEditorState>;
  getAudioPluginStatus(): Promise<AudioPluginHostStatus>;
  restartAudioPluginHost(sourceId: string, slotId: string): Promise<AudioPluginHostStatus>;
  getAudioState(): Promise<AudioSourceConfig[]>;
  setLoudnessTarget(target: number | null): Promise<void>;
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
  exportHighlightDigest(outputDir: string | null, vertical: boolean, markerIds: string[], includeSubtitles?: boolean): Promise<DigestExportResult>;
  exportHighlightClip(path: string, vertical: boolean, markerId: string | null, includeSubtitles?: boolean, durationSecs?: number): Promise<ExportInfo>;
  listWhisperModels(): Promise<WhisperModelInfo[]>;
  downloadWhisperModel(modelId: string): Promise<WhisperModelInfo>;
  deleteWhisperModel(modelId: string): Promise<WhisperModelInfo>;
  setSubtitleStyle(style: SubtitleStyle): Promise<SubtitleStyle>;
  exportSubtitles(format: SubtitleFormat, path?: string | null): Promise<SubtitleExportResult>;
  pushSubtitle(subtitle: SubtitleEntry): Promise<SubtitleEntry>;
  clearSubtitle(): Promise<void>;
  toggleSubtitleOverlay(enabled: boolean | null): Promise<boolean>;
  updateDualCanvas(config: DualCanvasConfig): Promise<DualCanvasConfig>;
  diagnoseAndOptimizeOutput(goal?: OptimizeGoal): Promise<OutputOptimization>;
  updateOutputConfig(config: OutputConfig): Promise<OutputConfig>;
  startRecording(path: string | null): Promise<OutputStats>;
  pauseRecording(): Promise<void>;
  resumeRecording(): Promise<void>;
  startReplayBuffer(): Promise<void>;
  stopReplayBuffer(): Promise<void>;
  stopRecording(): Promise<OutputStats>;
  startMultiStream(targets: StreamTargetRequest[]): Promise<StreamTargetStatus[]>;
  stopStreamTarget(id: string): Promise<StreamTargetStatus>;
  setStreamTargets(targets: StreamTarget[]): Promise<StreamTarget[]>;
  startWhipStreaming(url: string | null, bearerToken?: string): Promise<OutputStats>;
  startStreaming(url: string | null): Promise<OutputStats>;
  stopStreaming(): Promise<OutputStats>;
  getOutputStats(): Promise<OutputStatus>;
  retryStreamReconnect(targetId?: string | null): Promise<OutputStatus>;
  exportDiagnosticBundle(): Promise<string>;
  selectRendererBackend?(preference: RendererPreference): Promise<RendererStatus>;
  getGameCaptureCapability(): Promise<GameCaptureCapability>;
  getGameCaptureDetailsV2?(): Promise<GameCaptureDetailsV2 | undefined>;
  getGameCaptureStatus(): Promise<GameCaptureStatus>;
  startGameCapture(request: GameCaptureStartRequest): Promise<GameCaptureStatus>;
  stopGameCapture(): Promise<GameCaptureStatus>;
  getSystemCapabilities(): Promise<SystemCapabilities>;
  runPreflightCheck(streamUrl?: string): Promise<PreflightReport>;
  getOauthStatus?(): Promise<OAuthStatus>;
  setOauthClient?(config: OAuthClientRequest): Promise<OAuthStatus>;
  beginOauthLogin?(provider: OAuthProvider): Promise<OAuthStatus>;
  cancelOauthLogin?(): Promise<OAuthStatus>;
  logoutOauth?(provider: OAuthProvider): Promise<OAuthStatus>;
  fetchOauthStreamKey?(provider: OAuthProvider, streamId?: string | null): Promise<OAuthStreamKey>;
  connectChatWithOauth?(provider: OAuthProvider): Promise<ChatStatus>;
  connectChat(config: ChatConnectConfig): Promise<ChatStatus>;
  disconnectChat(): Promise<ChatStatus>;
  getChatStatus(): Promise<ChatStatus>;
  startWhisperSubtitles(config: WhisperConfig): Promise<WhisperStatus>;
  stopWhisperSubtitles(): Promise<WhisperStatus>;
  getWhisperStatus(): Promise<WhisperStatus>;
  listVideoTargets(): Promise<VideoCaptureTarget[]>;
  listSystemFonts(): Promise<string[]>;
  listAudioTargets(): Promise<AudioCaptureTarget[]>;
}

export interface TauriStudioApi extends StudioApi {
  getGameCaptureDetailsV2(): Promise<GameCaptureDetailsV2>;
  readonly backend: "tauri";
  getOutputStats(): Promise<OutputStatus & {
    textureShareLive: boolean;
    textureShareName: string | null;
    virtualCameraLive: boolean;
    virtualCameraDevice: string | null;
  }>;
}

type Invoke = <T>(command: string, args?: Record<string, unknown>) => Promise<T>;

// Tauri v2 はコマンド引数の snake_case を JS 側では camelCase で受ける
export function createTauriApi(invoke: Invoke = tauriInvoke): TauriStudioApi {
  return {
    backend: "tauri",
    getBrowserAudioStatus: (slideId, layerId) => invoke("get_browser_audio_status", { request: { slideId, layerId } }),
    setBrowserAudioMuted: (slideId, layerId, muted) => invoke("set_browser_audio_muted", { request: { slideId, layerId, muted } }),
    getBrowserSourceStatus: (slideId, layerId) => invoke("get_browser_source_status", { slideId, layerId }),
    refreshBrowserSource: (slideId, layerId) => invoke("refresh_browser_source", { slideId, layerId }),
    beginBrowserSourceRegistration: (slideId, layerId, kind) =>
      invoke("begin_browser_source_registration", { slideId, layerId, kind }),
    approveBrowserLocalhost: (slideId, layerId, ticket) =>
      invoke("approve_browser_localhost", { slideId, layerId, ticket }),
    registerBrowserLocalHtml: (slideId, layerId, ticket, html) =>
      invoke("register_browser_local_html", { slideId, layerId, ticket, html }),
    startOsMonitor: () => invoke("start_os_monitor"),
    stopOsMonitor: () => invoke("stop_os_monitor"),
    getOsMonitorStatus: () => invoke("get_os_monitor_status"),
    simulateOsEvent: (event) => invoke("simulate_os_event", { event }),
    checkForUpdates: () => invoke("check_for_updates"),
    prepareUpdateInstall: (version) => invoke("prepare_update_install", { version }),
    openUpdatePage: () => invoke("open_update_page"),
    startCompanionDeck: (port, allowLan, allowOutputControl) => invoke("start_companion_deck", { port, allowLan, allowOutputControl }),
    stopCompanionDeck: () => invoke("stop_companion_deck"),
    getCompanionDeckStatus: () => invoke("get_companion_deck_status"),
    rotateCompanionDeckToken: () => invoke("rotate_companion_deck_token"),
    getCompanionDeckAccess: () => invoke("get_companion_deck_access"),
    startObsWebsocket: (port, password) => invoke("start_obs_websocket", { port, password }),
    stopObsWebsocket: () => invoke("stop_obs_websocket"),
    getObsWebsocketStatus: () => invoke("get_obs_websocket_status"),
    startSignaling: (port, allowLan) => invoke("start_signaling", { port, allowLan }),
    stopSignaling: () => invoke("stop_signaling"),
    getSignalingStatus: () => invoke("get_signaling_status"),
    createSignalRoom: (roomId, relayUrl) => invoke("create_signal_room", { roomId, relayUrl }),
    setSignalRoomIce: (roomId, iceServers, allowRelay) => invoke("set_signal_room_ice", { roomId, iceServers, allowRelay }),
    closeSignalRoom: (roomId) => invoke("close_signal_room", { roomId }),
    publishSignalOffer: (roomId, sdp) => invoke("publish_signal_offer", { roomId, sdp }),
    pollSignalAnswer: (roomId) => invoke("poll_signal_answer", { roomId }),
    pushGuestAudioPcm: (roomId, pcmBase64, sampleRate, channels) => invoke("push_guest_audio_pcm", { roomId, pcmBase64, sampleRate, channels }),
    setGuestAudioMix: (roomId, mix) => invoke("set_guest_audio_mix", { roomId, mix }),
    stopGuestAudio: (roomId) => invoke("stop_guest_audio", { roomId }),
    setGuestFrame: (roomId, jpeg) => invoke("set_guest_frame", { roomId, jpeg }),
    getStudioMode: () => invoke("get_studio_mode"),
    setStudioMode: (enabled) => invoke("set_studio_mode", { enabled }),
    transitionToProgram: (durationMs, easing, kind, swap) =>
      invoke("transition_to_program", { durationMs, easing, kind, swap }),
    getProject: () => invoke("get_project"),
    applyPreset: (preset) => invoke("apply_preset", { preset }),
    exportProjectJson: () => invoke("export_project_json"),
    importObsCollection: (json) => invoke("import_obs_collection", { json }),
    importProjectJson: (json) => invoke("import_project_json", { json }),
    playSoundPad: (padId) => invoke("play_sound_pad", { padId }),
    upsertSoundPad: (pad) => invoke("upsert_sound_pad", { pad }),
    removeSoundPad: (padId) => invoke("remove_sound_pad", { padId }),
    upsertStudioMacro: (studioMacro) => invoke("upsert_studio_macro", { studioMacro }),
    removeStudioMacro: (macroId) => invoke("remove_studio_macro", { macroId }),
    runStudioMacro: (macroId) => invoke("run_studio_macro", { macroId }),
    selectSlide: (slideId) => invoke("select_slide", { slideId }),
    renameSlide: (slideId, name) => invoke("rename_slide", { slideId, name }),
    replaceSlides: (slides, slideId) => invoke("replace_slides", { slides, slideId }),
    addSlide: (slide) => invoke("add_slide", { slide }),
    deleteSlide: (slideId) => invoke("delete_slide", { slideId }),
    updateTransition: (slideId, transition) =>
      invoke("update_transition", { slideId, transition }),
    addLayer: (slideId, layer) => invoke("add_layer", { slideId, layer }),
    updateLayer: (slideId, layer) => invoke("update_layer", { slideId, layer }),
    deleteLayer: (slideId, layerId) => invoke("delete_layer", { slideId, layerId }),
    snapLayerRect: (rect, vertical, threshold) =>
      invoke("snap_layer_rect", { rect, vertical, threshold }),
    setPreviewSurfaceLayout: (layout) => invoke("set_preview_surface_layout", { layout }),
    getPreviewSurfaceStats: () => invoke("get_preview_surface_stats"),
    renderPreviewFrame: (vertical, program = false) => invoke("render_preview_frame", { vertical, program }),
    renderPreviewRaw: (vertical, program = false) => invoke<ArrayBuffer>("render_preview_raw", { vertical, program }),
    getAudioState: () => invoke("get_audio_state"),
    setLoudnessTarget: (target) => invoke("set_loudness_target", { target }),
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
    exportHighlightDigest: (outputDir, vertical, markerIds, includeSubtitles) =>
      invoke("export_highlight_digest", { outputDir, vertical, markerIds, includeSubtitles }),
    exportHighlightClip: (path, vertical, markerId, includeSubtitles, durationSecs) =>
      invoke("export_highlight_clip", { path, vertical, markerId, includeSubtitles, durationSecs }),
    listWhisperModels: () => invoke("list_whisper_models"),
    downloadWhisperModel: (modelId) => invoke("download_whisper_model", { modelId }),
    deleteWhisperModel: (modelId) => invoke("delete_whisper_model", { modelId }),
    setSubtitleStyle: (style) => invoke("set_subtitle_style", { style }),
    exportSubtitles: (format, path) => invoke("export_subtitles", { format, path: path ?? null }),
    pushSubtitle: (subtitle) => invoke("push_subtitle", { subtitle }),
    clearSubtitle: () => invoke("clear_subtitle"),
    toggleSubtitleOverlay: (enabled) => invoke("toggle_subtitle_overlay", { enabled }),
    updateDualCanvas: (config) => invoke("update_dual_canvas", { config }),
    diagnoseAndOptimizeOutput: (goal = "auto") => invoke("diagnose_and_optimize_output", { goal }),
    updateOutputConfig: (config) => invoke("update_output_config", { config }),
    getTextureShareCapability: () => invoke("get_texture_share_capability"),
    startTextureShare: (name) => invoke("start_texture_share", { name }),
    stopTextureShare: () => invoke("stop_texture_share"),
    getVirtualCameraCapability: () => invoke("get_virtual_camera_capability"),
    startVirtualCamera: (device) => invoke("start_virtual_camera", { device }),
    stopVirtualCamera: () => invoke("stop_virtual_camera"),
    pushKeystroke: (text) => invoke("push_keystroke", { text }),
    startRecording: (path) => invoke("start_recording", { path }),
    pauseRecording: () => invoke("pause_recording"),
    resumeRecording: () => invoke("resume_recording"),
    startReplayBuffer: () => invoke("start_replay_buffer"),
    stopReplayBuffer: () => invoke("stop_replay_buffer"),
    stopRecording: () => invoke("stop_recording"),
    startMultiStream: (targets) => invoke("start_multi_stream", { targets }),
    stopStreamTarget: (id) => invoke("stop_stream_target", { id }),
    setStreamTargets: (targets) => invoke("set_stream_targets", { targets }),
    startWhipStreaming: (url, bearerToken) => invoke("start_whip_streaming", { url, bearerToken: bearerToken ?? null }),
    startStreaming: (url) => invoke("start_streaming", { url }),
    stopStreaming: () => invoke("stop_streaming"),
    getOutputStats: () => invoke("get_output_stats"),
    retryStreamReconnect: (targetId) => invoke("retry_stream_reconnect", { targetId: targetId ?? null }),
    exportDiagnosticBundle: () => invoke("export_diagnostic_bundle"),
    selectRendererBackend: (preference) => invoke("select_renderer_backend", { preference }),
    getDiscoveredAudioPlugins: () => invoke("get_discovered_audio_plugins"),
    scanAudioPlugins: () => invoke("scan_audio_plugins"),
    getAudioPluginParams: (sourceId, slotId) => invoke("get_audio_plugin_params", { sourceId, slotId }),
    setAudioPluginParam: (sourceId, slotId, paramId, value) => invoke("set_audio_plugin_param", { sourceId, slotId, paramId, value }),
    openAudioPluginEditor: (sourceId, slotId, mode) => invoke("open_audio_plugin_editor", { sourceId, slotId, mode }),
    closeAudioPluginEditor: (sourceId, slotId) => invoke("close_audio_plugin_editor", { sourceId, slotId }),
    getAudioPluginEditorState: (sourceId, slotId) => invoke("get_audio_plugin_editor_state", { sourceId, slotId }),
    getAudioPluginStatus: () => invoke("get_audio_plugin_status"),
    restartAudioPluginHost: (sourceId, slotId) => invoke("restart_audio_plugin_host", { sourceId, slotId }),
    getGameCaptureCapability: () => invoke("get_game_capture_capability"),
    getGameCaptureDetailsV2: () => invoke("get_game_capture_details_v2"),
    getGameCaptureStatus: () => invoke("get_game_capture_status"),
    startGameCapture: (request) => invoke("start_game_capture", { request }),
    stopGameCapture: () => invoke("stop_game_capture"),
    getSystemCapabilities: () => invoke("get_system_capabilities"),
    runPreflightCheck: (streamUrl) => invoke("run_preflight_check", { streamUrl: streamUrl ?? null }),
    getOauthStatus: () => invoke("get_oauth_status"),
    setOauthClient: (config) => invoke("set_oauth_client", { config }),
    beginOauthLogin: (provider) => invoke("begin_oauth_login", { provider }),
    cancelOauthLogin: () => invoke("cancel_oauth_login"),
    logoutOauth: (provider) => invoke("logout_oauth", { provider }),
    fetchOauthStreamKey: (provider, streamId = null) => invoke("fetch_oauth_stream_key", { provider, streamId }),
    connectChatWithOauth: (provider) => invoke("connect_chat_with_oauth", { provider }),
    connectChat: (config) => invoke("connect_chat", { config }),
    disconnectChat: () => invoke("disconnect_chat"),
    getChatStatus: () => invoke("get_chat_status"),
    startWhisperSubtitles: (config) => invoke("start_whisper_subtitles", { config }),
    stopWhisperSubtitles: () => invoke("stop_whisper_subtitles"),
    getWhisperStatus: () => invoke("get_whisper_status"),
    listVideoTargets: () => invoke("list_video_targets"),
    listSystemFonts: () => invoke("list_system_fonts"),
    listAudioTargets: () => invoke("list_audio_targets"),
  };
}

export const runningInTauri = () =>
  isTauri() || (typeof window !== "undefined" && "__TAURI_INTERNALS__" in window);

export function createStudioApi(options: BrowserEngineOptions = {}): StudioApi {
  return runningInTauri() ? createTauriApi() : createBrowserApi(options);
}
