import { isCurrentStreamOutput, resetStreamTelemetry, sampleStreamOutput, type StreamTelemetryState, type StreamOutputCursor } from "../lib/streamTelemetry";
import { samePluginChains, pluginInstance, retainPluginInstance, validState, validParam } from "../lib/audioPlugins";
import { textureName } from "../lib/localSettings";
import { definition, streamError } from "../lib/streamPlatforms";
import { oauthError, streamProvider } from "../lib/oauth";
import { recordFormatExtension } from "../lib/types";
import type { OAuthStatus, OAuthStreamKey, StreamPlatform, StreamTarget, StreamTargetRequest } from "../lib/types";
import { defaultInvite, createRoomId } from "../lib/webrtcGuest";
import { create } from "zustand";
import { browserClipSink, clearClipFrames } from "../lib/clipBuffer";
import { parseDirector, serializeProject } from "../lib/projectJson";
import { defaultAudioSource, emptyProject } from "../lib/presets";
import {
  beforeStingerCut,
  normalizeTransition,
  effectiveTiming,
  defaultTransform,
  defaultWidget,
  initialSubtitle,
  isPrivacyLayer,
  PRIVACY_GROUP,
  sampleTransition,
  sanitizeAudio,
  sanitizeLayer,
  SNAP_THRESHOLD,
  sortByZ,
  withLoudnessTarget,
  type SubtitleDisplay,
} from "../lib/scene";
import { createStudioApi, type StudioApi } from "../lib/studioApi";
import type {
  SoundPad,
  StudioMacro,
  AudioCaptureTarget,
  VideoCaptureTarget, GameCaptureStatus,
  AudioMeters,
  AudioPluginHostStatus, AudioPluginParamSnapshot,
  AudioSourceConfig,
  AudioSourceKind,
  ChatConnectConfig,
  ChatStatus, OsMonitorStatus, OsEventInput,
  DirectorConfig,
  Keystroke,
  DualCanvasConfig,
  ProgramTakeOptions,
  StudioModeState,
  Layer,
  MagicMoveTransition,
  ObsImportReport,
  CompanionStatus,
  OutputConfig,
  OutputStatus,
  PresetKind,
  Project,
  Rect,
  Slide,
  RendererPreference,
  SystemCapabilities,
  TextureShareCapability,
  VirtualCameraCapability,
  UpdateCheckResult, UpdateInstallPlan,
  SubtitleStyle,
  WhisperConfig,
  WhisperStatus,
} from "../lib/types";
import { updateErrorMessage } from "../lib/updater";

export type ViewMode = "landscape" | "portrait" | "dual";
export type SidebarTab = "inspector" | "audio" | "cockpit";
export type NewLayerType = "widget" | "guest" | "window" | "image" | "media" | "browser" | "screen" | "camera" | "text" | "color_card" | "privacy";

export interface Toast {
  id: number;
  tone: "info" | "success" | "error";
  message: string;
  action?: { label: string; run: () => void };
}

export interface StudioState {
  oauthStatus: OAuthStatus | null;
  refreshOauth(): Promise<void>;
  fetchStreamKeyFromAccount(targetId: string, platform: StreamPlatform, streamId?: string, signal?: AbortSignal):
    Promise<Omit<OAuthStreamKey, "streamKey">>;
  streamSecrets: Record<string, string>;
  setStreamSecret(id: string, key: string): void;
  saveStreamTargets(targets: StreamTarget[]): Promise<string | null>;
  startMultiStream(requests: StreamTargetRequest[], config?: { fps?: number }): Promise<string | null>;
  stopStreamTarget(id: string): Promise<string | null>;
  api: StudioApi;
  updateCheck: UpdateCheckResult | null;
  updatePlan: UpdateInstallPlan | null;
  updateError: string | null;
  checkForUpdates(): Promise<void>;
  prepareUpdateInstall(): Promise<void>;
  openUpdatePage(): Promise<void>;
  status: "loading" | "ready" | "failed";
  loadError: string | null;
  project: Project;
  currentSlideId: string;
  studioMode: StudioModeState;
  programTransition: { from: Slide; startedAt: number; timing: MagicMoveTransition; swap?: boolean } | null;
  toggleStudioMode(): Promise<void>;
  swapAfterTransition: boolean;
  setSwapAfterTransition(value: boolean): void;
  transitionToProgram(opts?: ProgramTakeOptions, intendedPreviewId?: string): Promise<void>;
  takeSlideToProgram(slideId: string, acknowledgement?: Promise<boolean | undefined>): Promise<void>;
  selectedLayerId: string | null;
  transition: { from: Slide; startedAt: number } | null;
  viewMode: ViewMode;
  subtitle: SubtitleDisplay;
  subtitleEnabled: boolean;
  activeTopicId: string | null;
  completedTopicIds: string[];
  keystroke: Keystroke | null;
  pushKeystroke(text: string): Promise<void>;
  toggleTextureShare(name?: string | null): Promise<void>;
  toggleVirtualCamera(device?: string | null): Promise<void>;
  updateSmartZoom(patch: Partial<DirectorConfig["smart_zoom"]>): void;
  updateKeystrokeOverlay(patch: Partial<DirectorConfig["keystroke_overlay"]>): void;
  updatePrivacyGuard(patch: Partial<DirectorConfig["privacy_guard"]>): void;
  updateAutoHighlight(patch: Partial<DirectorConfig["auto_highlight"]>): void;
  output: OutputStatus | null;
  streamTelemetry: StreamTelemetryState;
  retryStreamReconnect(targetId?: string | null): Promise<void>;
  recordingPath: string | null;
  rendererPreference: RendererPreference;
  selectRendererBackend(preference: RendererPreference): Promise<void>;
  capabilities: SystemCapabilities | null;
  textureShareCapability: TextureShareCapability | null;
  cameraCapability: VirtualCameraCapability | null;
  meters: AudioMeters | null;
  pluginStatus: AudioPluginHostStatus | null;
  pluginPending: { sourceId: string; slotId: string } | null;
  pluginError: { sourceId: string; slotId: string } | null;
  setAudioPluginParam(sourceId: string, slotId: string, paramId: string, value: number): Promise<AudioPluginParamSnapshot | undefined>;
  watchPlugins(): () => void;
  restartPlugin(sourceId: string, slotId: string): Promise<void>;
  tab: SidebarTab;
  toasts: Toast[];
  osMonitorStatus: OsMonitorStatus | null;
  osMonitorPending: boolean;
  osMonitorError: string | null;
  startOsMonitor(): Promise<void>;
  stopOsMonitor(): Promise<void>;
  getOsMonitorStatus(): Promise<void>;
  simulateOsEvent(event: OsEventInput): Promise<void>;
  chatStatus: ChatStatus | null;
  /** connect_chat は接続完了前に返る。connected か lastError が出るまで true */
  chatConnecting: boolean;
  whisperStatus: WhisperStatus | null;
  /** エンジンからの取り込みに失敗し、再試行が必要な間は true */
  liveSyncPending: boolean;
  videoTargets: VideoCaptureTarget[];
  audioTargets: AudioCaptureTarget[];
  pending: {
    renderer: boolean;
    update: boolean;
    textureShare: boolean;
    virtualCamera: boolean;
    studio: boolean;
    slideTake: boolean;
    replay: boolean;
    recording: boolean;
    streaming: boolean;
    exporting: boolean;
    project: boolean;
    chat: boolean;
    whisper: boolean;
    videoTargets: boolean;
    targets: boolean;
  };

  init(): Promise<void>;
  setTab(tab: SidebarTab): void;
  notify(tone: Toast["tone"], message: string, action?: Toast["action"]): void;
  dismissToast(id: number): void;

  applyPreset(preset: PresetKind): Promise<boolean>;
  exportJson(): Promise<string | null>;
  importObsCollection(json: string, success?: Pick<Toast, "message" | "action">): Promise<ObsImportReport>;
  importJson(json: string, success?: Pick<Toast, "message" | "action">): Promise<string | null>;

  playSoundPad(padId: string): Promise<void>;
  upsertSoundPad(pad: SoundPad): Promise<void>;
  removeSoundPad(padId: string): Promise<void>;
  upsertStudioMacro(studioMacro: StudioMacro): Promise<void>;
  removeStudioMacro(macroId: string): Promise<void>;
  runStudioMacro(macroId: string): Promise<number | undefined>;
  selectSlide(slideId: string): Promise<boolean | undefined>;
  canUndo: boolean;
  canRedo: boolean;
  undo(): Promise<void>;
  redo(): Promise<void>;
  duplicateLayer(layerId: string): Promise<void>;
  duplicateSlide(slideId?: string): Promise<void>;
  renameSlide(slideId: string, name: string): Promise<void>;
  addSlide(copyOf?: Slide): Promise<void>;
  deleteSlide(slideId: string): Promise<void>;
  updateTransition(patch: Partial<MagicMoveTransition>, group?: symbol): void;
  replayTransition(): Promise<void>;

  selectLayer(layerId: string | null): void;
  addGameCaptureLayer(target: Pick<VideoCaptureTarget, "sourceSpec" | "name">): Promise<GameCaptureStatus | null>;
  addLayer(type: NewLayerType, target?: Pick<VideoCaptureTarget, "sourceSpec" | "name">): Promise<boolean>;
  /** onlySlideId を指定すると、その ID の層でも指定スライドだけを更新する(目隠しの全スライド同期をしない) */
  patchLayer(layerId: string, patch: (layer: Layer) => Layer, onlySlideId?: string, group?: symbol): void;
  commitRect(layerId: string, rect: Rect, snap: boolean, group?: symbol): Promise<void>;
  moveLayer(layerId: string, direction: 1 | -1): void;
  deleteLayer(layerId: string): Promise<void>;

  setLoudnessTarget(target: number | null): void;
  patchAudio(sourceId: string, patch: Partial<AudioSourceConfig>): void;
  addAudio(name: string, kind: AudioSourceKind): Promise<void>;
  removeAudio(sourceId: string): Promise<void>;
  pollMeters(): Promise<void>;

  simulateComment(): Promise<void>;
  addComment(author: string, message: string): Promise<void>;
  togglePin(commentId: string): Promise<void>;
  addTopic(title: string): Promise<void>;
  toggleActiveTopic(topicId: string): Promise<void>;
  toggleTopicDone(topicId: string): Promise<void>;
  addMarker(label: string): Promise<void>;
  exportHighlightDigest(outputDir: string | null, vertical: boolean, markerIds: string[], includeSubtitles?: boolean): Promise<void>;
  exportClip(vertical: boolean, markerId: string | null, path: string, includeSubtitles?: boolean, durationSecs?: number): Promise<void>;
  pushSubtitle(input: { speaker: string; text: string; translation: string }): Promise<boolean>;
  setSubtitleStyle(style: SubtitleStyle): Promise<void>;
  clearSubtitle(): Promise<void>;
  toggleSubtitleOverlay(): Promise<void>;

  setViewMode(mode: ViewMode): void;
  setAutoReframe(value: boolean): void;
  pauseRecording(): Promise<void>;
  resumeRecording(): Promise<void>;
  startReplayBuffer(): Promise<void>;
  stopReplayBuffer(): Promise<void>;
  saveSettings(output: OutputConfig, dual?: DualCanvasConfig): Promise<string | null>;
  toggleRecording(): Promise<void>;
  startWhipStreaming(url: string, config: Partial<OutputConfig>, bearerToken?: string): Promise<string | null>;
  startStreaming(url: string, config: Partial<OutputConfig>): Promise<string | null>;
  stopStreaming(): Promise<void>;
  companionStatus: CompanionStatus | null;
  companionRevision: number;
  companionUnavailable: boolean;
  syncCompanionDeck(): Promise<void>;
  pollOutput(): Promise<void>;

  /** 成功なら null、失敗ならエラー文言 */
  connectChat(config: ChatConnectConfig, linked?: boolean): Promise<string | null>;
  disconnectChat(): Promise<void>;
  refreshChat(): Promise<void>;
  startWhisper(config: WhisperConfig): Promise<string | null>;
  stopWhisper(): Promise<void>;
  refreshWhisper(): Promise<void>;
  /** チャット接続中・文字起こし中の状態、コメント、字幕を取り込む */
  pollLive(): Promise<void>;
  refreshVideoTargets(): Promise<VideoCaptureTarget[] | undefined>;
  refreshAudioTargets(): Promise<AudioCaptureTarget[] | undefined>;
  /** null で割り当てを解除する */
  bindAudioTarget(sourceId: string, target: AudioCaptureTarget | null): void;
  addAudioSourceFromTarget(target: AudioCaptureTarget): Promise<boolean>;
}

const PRIVACY_Z = 100000;
const I32_MAX = 2147483647;

let counter = 0;
export const makeId = (prefix: string) =>
  `${prefix}-${Date.now().toString(36)}-${(counter++).toString(36)}`;

// 書き込みは直列化して順序逆転を防ぐ。同じ key の連続更新(スライダー等)は最新値だけ送る
let chain: Promise<unknown> = Promise.resolve();
const latest = new Map<string, () => Promise<unknown>>();

// 同期待ち中に値や参照が元に戻る操作も検出するため、実行時ではなく投入時に進める (SYNC-6)
let companionSyncLocalSeq = 0;

function enqueue<T>(task: () => Promise<T>, kind: "write" | "read" = "write"): Promise<T> {
  if (kind === "write") companionSyncLocalSeq++;
  const next = chain.then(task);
  chain = next.catch(() => undefined);
  return next;
}

/** テストと画面遷移用: 保留中の書き込みが終わるまで待つ */
export const flushWrites = () => chain;

// 非同期応答の世代。スライド切替・プロジェクト読込で進め、待っている間に世代が変わった応答は捨てる
let revision = 0;
// プロジェクトの世代。切替(読込・プリセット適用)で進める。書き込みは積んだ時の世代を捕捉し、
// 実行時・完了時に世代が変わっていたらエンジンへ送らず結果も「元に戻す」も捨てる(write / switchProject で一元判定)
let projectEpoch = 0;
let recordingStoppedManually = false;
export const getProjectEpoch = () => projectEpoch;
// レイヤーごとの最新の移動(commitRect)。同じ層への新しい移動が始まったら古いスナップ応答を捨てる
let moveSeq = 0;
const latestMove = new Map<string, number>();
// 直接の移動・変形(矢印キー・インスペクタ・ドラッグ中のプレビュー等)ごとに進める。
// commitRect のスナップ応答待ち中に直接編集が入ったら、古いスナップ結果で上書きしない
let layerEditSeq = 0;
// 状態取得の世代。操作の前後で進め、操作より古い応答で状態を巻き戻さない
let outputSeq = 0;
// ポーリングではキュー待ちの再接続を無効にしない
let streamActionEpoch = 0;
let updateSession = 0;
let chatSeq = 0;
let whisperSeq = 0;
// 字幕の表示を画面から変えた回数。それより前に始めた状態取得は表示を変えない
let subtitleSeq = 0;
// エンジンへ送信中の字幕操作(表示・消去)の数。送信中に始めた状態取得は操作前の表示を返しうるので表示に使わない
let subtitleWrites = 0;
// 字幕操作の送信中に取った状態の liveSubtitle を捨てた印。送信後にもう一度状態を取るまで取り込みを続ける
let liveSubtitleMissed = false;
// 送信中の消去より前の字幕表示。消去は先に画面へ反映するので、失敗時の戻し先にする(同時の消去でも最初の表示を保つ)
let subtitleBeforeClear: SubtitleDisplay | null = null;
// 字幕操作より前に始めた状態取得の liveSubtitle を捨てた印。消去が失敗したらもう一度状態を取らせる
let liveSubtitleSkipped = false;

const initialData = () => ({
  companionStatus: null,
  companionRevision: 0,
  companionUnavailable: false,
  updateCheck: null,
  updatePlan: null,
  updateError: null,
  oauthStatus: null,
  streamSecrets: {} as Record<string, string>,
  status: "loading" as const,
  loadError: null,
  canUndo: false,
  canRedo: false,
  project: emptyProject(),
  currentSlideId: "",
  studioMode: { enabled: false, programSlideId: "", programSlide: null, transitioning: false },
  swapAfterTransition: false,
  programTransition: null,
  selectedLayerId: null,
  transition: null,
  viewMode: "landscape" as ViewMode,
  subtitle: { state: "slide" } as SubtitleDisplay,
  subtitleEnabled: true,
  activeTopicId: null,
  completedTopicIds: [] as string[],
  keystroke: null,
  output: null,
  streamTelemetry: resetStreamTelemetry(),
  recordingPath: null,
  rendererPreference: "auto" as RendererPreference,
  capabilities: null,
  textureShareCapability: null,
  cameraCapability: null,
  meters: null,
  pluginStatus: null,
  pluginPending: null,
  pluginError: null,
  tab: "inspector" as SidebarTab,
  toasts: [] as Toast[],
  osMonitorStatus: null,
  osMonitorPending: false,
  osMonitorError: null,
  chatStatus: null,
  chatConnecting: false,
  whisperStatus: null,
  liveSyncPending: false,
  videoTargets: [] as VideoCaptureTarget[],
  audioTargets: [] as AudioCaptureTarget[],
  pending: {
    renderer: false,
    update: false,
    textureShare: false,
    virtualCamera: false,
    studio: false,
    slideTake: false,
    replay: false,
    recording: false,
    streaming: false,
    exporting: false,
    project: false,
    chat: false,
    whisper: false,
    videoTargets: false,
    targets: false,
  },
});

const sameValue = (a: unknown, b: unknown) => Object.is(a, b) || JSON.stringify(a) === JSON.stringify(b);

// Match native controls across decimal JSON hops. Signed magnitudes count
// representable steps from zero, including when the signs differ.
function matchesParamValue(requested: number, acknowledged: number) {
  if (requested === acknowledged) return true;
  const bits = new DataView(new ArrayBuffer(8));
  const rank = (value: number) => {
    bits.setFloat64(0, Math.abs(value));
    const magnitude = bits.getBigUint64(0);
    return value < 0 ? -magnitude : magnitude;
  };
  const distance = rank(requested) - rank(acknowledged);
  return distance >= -4n && distance <= 4n;
}

/**
 * before → after で実際に変わった項目だけを own(別スライドの同一 ID の層)に適用する。
 * transform は項目ごと、それ以外(kind など)は値全体で比較する。変化が無ければ null。
 * 別スライドの座標などを現在のスライドの値で丸ごと上書きしないため
 */
function applyLayerDiff(before: Layer, after: Layer, own: Layer): Layer | null {
  const result: Record<string, unknown> = { ...own };
  const source = after as unknown as Record<string, unknown>;
  const base = before as unknown as Record<string, unknown>;
  let changed = false;
  for (const key of new Set([...Object.keys(base), ...Object.keys(source)])) {
    if (key === "transform") continue;
    if (sameValue(base[key], source[key])) continue;
    changed = true;
    if (key in source) result[key] = source[key];
    else delete result[key];
  }
  const transform: Record<string, unknown> = { ...own.transform };
  const t0 = before.transform as unknown as Record<string, unknown>;
  const t1 = after.transform as unknown as Record<string, unknown>;
  for (const key of new Set([...Object.keys(t0), ...Object.keys(t1)])) {
    if (sameValue(t0[key], t1[key])) continue;
    changed = true;
    if (key in t1) transform[key] = t1[key];
    else delete transform[key];
  }
  result.transform = transform;
  return changed ? (result as unknown as Layer) : null;
}

export const currentSlide = (state: Pick<StudioState, "project" | "currentSlideId">) =>
  state.project.slides.find((slide) => slide.id === state.currentSlideId) ??
  state.project.slides[0];

/** Magic Move 中は補間済みスライドを返す */
export function displaySlide(state: StudioState, now = performance.now()) {
  const slide = currentSlide(state);
  if (!slide) return null;
  if (!state.transition) return { slide, interpolating: false };
  return sampleTransition(state.transition.from, slide, now - state.transition.startedAt);
}

export function programSlide(state: StudioState, now = performance.now()) {
  if (!state.studioMode.enabled) return displaySlide(state, now);
  const slide = state.studioMode.programSlide;
  if (!slide) return null;
  const take = state.programTransition;
  if (take && now - take.startedAt < take.timing.duration_ms) {
    return sampleTransition(take.from, { ...slide, transition: take.timing }, now - take.startedAt);
  }
  return { slide, interpolating: false };
}

function visibleBase(sample: ReturnType<typeof displaySlide>) {
  if (!sample) return;
  const { slide, blend } = sample;
  return blend && slide.transition.kind === "stinger" && beforeStingerCut(slide.transition, blend.progress)
    ? blend.from : slide;
}

export const isCapturing = (output: OutputStatus | null) =>
  Boolean(output?.recording.live || output?.streaming.live || output?.replayBufferActive);

export const isOnAir = (output: OutputStatus | null) => isCapturing(output) || !!output?.virtualCameraLive || !!output?.textureShareLive;

/** チャット接続中か文字起こし中、または取り込みの再試行が残っている間は、エンジン側で増える内容を取り込み続ける */
export const needsLivePolling = (
  state: Pick<StudioState, "chatStatus" | "chatConnecting" | "whisperStatus" | "liveSyncPending">,
) =>
  Boolean(
    state.chatStatus?.connected ||
      state.chatConnecting ||
      state.whisperStatus?.running ||
      state.liveSyncPending,
  );

export const useStudio = create<StudioState>()((set, get) => {
  const api = () => get().api;
  // The dock owns the subscription. A restart invalidates any outstanding
  // read, but the next read waits for both that call and the new timer.
  let pluginTimer: ReturnType<typeof setTimeout> | undefined;
  let pluginGeneration = 0;
  let polling = false;
  let due = false;
  let mounted = 0;
  let pluginApi: StudioApi | undefined;
  let pluginEpoch = -1;
  let pluginSources: AudioSourceConfig[] = [];

  function schedulePlugins(delay: number) {
    clearTimeout(pluginTimer);
    due = false;
    pluginTimer = setTimeout(() => { due = true; void pollPlugins(); }, delay);
  }

  async function pollPlugins() {
    if (!due || polling || !pluginApi || get().pluginPending) return;
    const engine = pluginApi;
    const generation = pluginGeneration;
    polling = true;
    due = false;
    try {
      const pluginStatus = await engine.getAudioPluginStatus();
      if (generation === pluginGeneration && engine === api() && pluginEpoch === projectEpoch) {
        set({ pluginStatus });
      }
    } catch {
      // Older desktop versions may lack the command. Keep the current snapshot.
    } finally {
      polling = false;
      if (generation === pluginGeneration) schedulePlugins(250);
      else if (due) void pollPlugins();
    }
  }

  function syncPlugins() {
    const { project, status, api: engine } = get();
    const sources = project.audio_sources;
    const backend = mounted && status === "ready" && engine.backend === "tauri" ? engine : undefined;
    if (pluginApi === backend && pluginEpoch === projectEpoch && pluginSources === sources) return;
    const previous = pluginSources;
    pluginSources = sources;
    if (pluginApi === backend && pluginEpoch === projectEpoch && samePluginChains(sources, previous)) return;
    pluginGeneration++;
    pluginApi = backend;
    pluginEpoch = projectEpoch;
    clearTimeout(pluginTimer);
    due = !!backend && sources.some((s) => s.plugin_chain?.length);
    set({ pluginStatus: null, pluginPending: null, pluginError: null });
    if (due) void pollPlugins();
  }

  function watchPlugins() {
    mounted++;
    const unsubscribe = useStudio.subscribe(syncPlugins);
    syncPlugins();
    return () => {
      unsubscribe();
      mounted--;
      syncPlugins();
    };
  }

  async function restartPlugin(sourceId: string, slotId: string) {
    const { pluginStatus, pluginPending } = get();
    const row = pluginStatus?.slots.find((s) => s.sourceId === sourceId && s.slotId === slotId);
    if (!pluginApi || pluginPending || !row?.canRestart) return;
    const engine = pluginApi;
    const generation = ++pluginGeneration;
    const current = () => generation === pluginGeneration && engine === api() && pluginEpoch === projectEpoch;
    clearTimeout(pluginTimer);
    due = false;
    const target = { sourceId, slotId };
    set({ pluginPending: target, pluginError: null });
    try {
      const status = await engine.restartAudioPluginHost(sourceId, slotId);
      if (current()) set({ pluginStatus: status, pluginPending: null });
    } catch {
      if (current()) set({ pluginError: target, pluginPending: null });
    } finally {
      if (current()) schedulePlugins(250);
    }
  }

  async function startSingle(url: string, config: Partial<OutputConfig>, whip: boolean, bearerToken?: string) {
    if (get().pending.streaming) return "配信処理中です";
    beginStreamAction();
    try {
      if (!isOnAir(get().output)) {
        // ストリームキーは保存対象の設定に入れない(JSON 書き出しで漏れるため)
        const next = await enqueue(() =>
          api().updateOutputConfig({ ...get().project.output, ...config }),
        );
        patchProject(() => ({ output: next }));
      }
      await enqueue(() => whip ? api().startWhipStreaming(url, bearerToken) : api().startStreaming(url));
      return null;
    } catch (error) {
      return streamError(error, [{ url, stream_key: bearerToken }]);
    } finally {
      await get().pollOutput();
      setPending("streaming", false);
    }
  }

  const beginStreamAction = () => {
    streamActionEpoch++;
    outputSeq++;
    setPending("streaming", true);
  };
  const outputRequest = () => ({ projectEpoch, outputSeq: ++outputSeq });
  function acceptOutput(cursor: StreamOutputCursor, output: OutputStatus) {
    if (!isCurrentStreamOutput(cursor, { projectEpoch, outputSeq })) return false;
    const state = get();
    if (output.recording.live) recordingStoppedManually = false;
    const streamSecrets = { ...state.streamSecrets };
    for (const old of state.output?.streamTargets ?? []) {
      if (!output.streamTargets?.some(t => t.id === old.id)) delete streamSecrets[old.id];
    }
    set({ output, streamSecrets, streamTelemetry: sampleStreamOutput(state.streamTelemetry, cursor, output, state.project.output) });
    return true;
  }
  let monitorSeq = 0;
  let monitorChange: Promise<void> | undefined;
  const monitorRequest = (request: (engine: StudioApi) => Promise<OsMonitorStatus>, poll = false): Promise<void> => {
    if (get().osMonitorPending) return Promise.resolve();
    const engine = api();
    const seq = ++monitorSeq;
    if (!poll) set({ osMonitorPending: true, osMonitorError: null });
    const run = async () => {
      try {
        const osMonitorStatus = await request(engine);
        if (seq === monitorSeq && engine === api()) set({ osMonitorStatus, osMonitorError: null });
      } catch {
        if (seq === monitorSeq && engine === api()) set({ osMonitorError: "OS 監視の状態を確認できませんでした。再試行してください。" });
      } finally {
        if (!poll && engine === api()) {
          monitorChange = undefined;
          set({ osMonitorPending: false });
        }
      }
    };
    const result = run();
    if (!poll) monitorChange = result;
    return result;
  };

  const ensurePrivacyMonitor = async () => {
    if (!get().project.privacy_guard?.enabled) return;
    const engine = api();
    if (get().osMonitorPending) await monitorChange;
    if (engine === api() && get().project.privacy_guard?.enabled && !get().osMonitorStatus?.running) {
      await get().startOsMonitor();
    }
  };

  const notify: StudioState["notify"] = (tone, message, action) => {
    const id = ++counter;
    set((s) => ({ toasts: [...s.toasts.slice(-3), { id, tone, message, action }] }));
    if (tone !== "error") setTimeout(() => get().dismissToast(id), action ? 8000 : 4000);
  };

  // Slide edits are immutable. Keep shared references to unchanged layers, never audio/output state.
  const snapshot = () => {
    const { project, currentSlideId, selectedLayerId } = get();
    return { slides: project.slides, currentSlideId, selectedLayerId };
  };
  type Snapshot = ReturnType<typeof snapshot>;
  const past: Snapshot[] = [];
  const future: Snapshot[] = [];
  let lastGroup: symbol | undefined;
  const clearHistory = () => {
    past.length = future.length = 0;
    lastGroup = undefined;
    set({ canUndo: false, canRedo: false });
  };
  const checkpoint = (group?: symbol) => {
    if (group && group === lastGroup) return;
    lastGroup = group;
    past.push(snapshot());
    if (past.length > 50) past.shift();
    future.length = 0;
    set({ canUndo: true, canRedo: false });
  };

  type SlideSelection = { sequence: number; previewId: string };

  const resync = async (selection?: SlideSelection) => {
    try {
      const project = await api().getProject();
      const validPreview = (id: string) => project.slides.some((slide) => slide.id === id)
        ? id
        : (project.slides[0]?.id ?? "");
      if (selection) selection.previewId = validPreview(selection.previewId);
      clearHistory();
      set((s) => ({
        project,
        currentSlideId: validPreview(s.currentSlideId),
      }));
      void ensurePrivacyMonitor();
    } catch (error) {
      notify("error", `状態の再取得に失敗しました: ${String(error)}`);
    }
  };

  let selectionDirty: { epoch: number; canReconcileSelection?: () => boolean } | undefined;

  /**
   * 失敗時は通知してエンジンの状態に巻き戻す。
   * 積んだ時の世代を捕捉し、実行直前に世代が変わっていたら(間にプロジェクト切替が入った)エンジンへ送らない。
   * 完了後に世代が変わっていた場合も結果を捨てて undefined を返す(呼び出し側は状態反映・Undo 登録をしない)
   */
  const write = <T>(label: string, task: () => Promise<T>, selection?: SlideSelection): Promise<T | undefined> => {
    const epoch = projectEpoch;
    return enqueue(async () => {
      if (epoch !== projectEpoch) return undefined;
      try {
        const result = await task();
        return epoch === projectEpoch ? result : undefined;
      } catch (error) {
        // 旧プロジェクトの失敗で新プロジェクトを巻き戻したり通知したりしない
        if (epoch !== projectEpoch) return undefined;
        // A failed write may have changed engine selection or rolled back Preview.
        if (selectionDirty?.epoch !== epoch) selectionDirty = { epoch };
        notify("error", `${label}: ${String(error)}`);
        // 後続の書き込みより先に巻き戻す
        await resync(selection);
        return undefined;
      }
    });
  };

  /**
   * プロジェクト切替。エンジンの切替が成功した直後に(キューの中で)世代を進め、
   * 切替より前に積まれてまだ実行されていない旧プロジェクトの書き込みを write の判定で無効にする。
   * label を渡すと失敗時は write と同じく通知・巻き戻しして undefined を返し、省略時は例外をそのまま投げる
   */
  function switchProject<T>(task: () => Promise<T>): Promise<T>;
  function switchProject(task: () => Promise<Project>, label: string): Promise<Project | undefined>;
  function switchProject<T>(task: () => Promise<T>, label?: string) {
    return enqueue(async () => {
      try {
        const project = await task();
        projectEpoch++;
        recordingStoppedManually = false;
        return project;
      } catch (error) {
        if (label === undefined) throw error;
        notify("error", `${label}: ${String(error)}`);
        await resync();
        return undefined;
      }
    });
  }

  /**
   * 削除の書き込みと「元に戻す」の登録。書き込みと同時に世代を捕捉し、
   * 書き込みが世代違いで送られなかった・完了時に世代が変わっていた場合は登録しない。
   * 登録後に別プロジェクトへ切り替わったら restore は実行しない
   */
  const writeWithUndo = async (
    label: string,
    task: () => Promise<unknown>,
    message: string,
    restore: () => void,
  ) => {
    const epoch = projectEpoch;
    await write(label, task);
    if (epoch !== projectEpoch) return;
    notify("info", message, {
      label: "元に戻す",
      run: () => {
        if (epoch === projectEpoch) restore();
      },
    });
  };

  let takeSequence = 0;
  let coalescingSequence = 0;
  let runningWaitOnlyMacro = false;
  // A take can follow an already queued selection. Only an acknowledged selection
  // requested after that take supersedes its swap.
  let slideSelectionSequence = 0;
  let slideSelectionRevision = 0;
  let transitionSelectionRevision = 0;
  let pendingSlideSelection: SlideSelection | undefined;
  let selecting: { slideId: string; epoch: number; sequence: number; acknowledgement: Promise<boolean | undefined> } | undefined;
  const selectionAcknowledgement = (slideId: string) =>
    selecting?.slideId === slideId && selecting.epoch === projectEpoch &&
    selecting.sequence === slideSelectionSequence ? selecting.acknowledgement : undefined;
  const pendingSlideSelectionSequence = () => pendingSlideSelection?.sequence ?? 0;
  const recoverStudioMode = (label: string, error: unknown) => {
    notify("error", `${label}: ${String(error)}`);
    return api().getStudioMode().catch(() => undefined);
  };

  const coalesced = (key: string, label: string, task: () => Promise<unknown>) => {
    // 枠は世代ごとに分ける。切替前の未送信の枠に新プロジェクトの更新が合流して一緒に捨てられないようにする
    const epoch = projectEpoch;
    const slot = `${epoch}:${coalescingSequence}:${key}`;
    const scheduled = latest.has(slot);
    latest.set(slot, task);
    if (scheduled) return;
    void write(label, async () => {
      const run = latest.get(slot)!;
      latest.delete(slot);
      return run();
    }).finally(() => {
      // 世代違いで送信を飛ばした枠を片付ける(旧世代の枠には以後誰も書き込まない)
      if (epoch !== projectEpoch) latest.delete(slot);
    });
  };

  const reconcileRejectedSelection = async (
    epoch: number, selection: SlideSelection, startRevision: number, replacingSlides = false,
  ) => {
    // A swap can settle while an optimistic selection is queued.
    const { previewId } = selection;
    const sameRevision = () => epoch === projectEpoch && revision === startRevision;
    const stillCurrent = () => pendingSlideSelection === selection && get().currentSlideId === previewId;
    if (!sameRevision() || (!stillCurrent() && pendingSlideSelectionSequence() <= selection.sequence)) return;
    const mode = await api().getStudioMode().catch(() => undefined);
    const id = mode?.selectedSlideId;
    if (sameRevision() && id && id !== previewId) {
      // A queued take may still hold this selection after a newer one updates the UI.
      selection.previewId = id;
      if (stillCurrent() && (replacingSlides || get().project.slides.some(slide => slide.id === id))) {
        set({ currentSlideId: id, selectedLayerId: null, transition: null });
      }
    }
  };

  const selectSlide = async (slideId: string, replay = false, confirm = false) => {
    const state = get();
    const reselect = slideId === state.currentSlideId;
    if (reselect && !confirm) {
      // Re-selecting Preview while a take is pending also cancels its swap.
      if (!state.studioMode.enabled || (!state.pending.studio && !state.programTransition)) {
        return selectionAcknowledgement(slideId) ?? true;
      }
    }
    const target = state.project.slides.find((slide) => slide.id === slideId);
    if (!target) return;
    const epoch = projectEpoch;
    const startRevision = revision;
    const selection = { sequence: ++slideSelectionSequence, previewId: slideId };
    pendingSlideSelection = selection;
    if (replay) {
      set({ currentSlideId: slideId, transition: null });
    } else if (!reselect) {
      const from = visibleBase(displaySlide(state));
      set({
        currentSlideId: slideId,
        transition:
          from && target.transition.kind !== "cut" && target.transition.duration_ms > 0
            ? { from, startedAt: performance.now() }
            : null,
        selectedLayerId: target.layers.some((l) => l.id === state.selectedLayerId)
          ? state.selectedLayerId
          : null,
      });
    }
    const acknowledgement = write(replay ? "遷移の再生に失敗しました" : "スライドの切り替えに失敗しました", async () => {
      try {
        await api().selectSlide(slideId);
        if (epoch === projectEpoch) {
          slideSelectionRevision = selection.sequence;
          // An earlier failed write may have rolled Preview back while this selection was queued.
          if (get().currentSlideId === slideId && !selectionDirty?.canReconcileSelection) selectionDirty = undefined;
        }
        return true;
      } catch (error) {
        await reconcileRejectedSelection(epoch, selection, startRevision);
        throw error;
      }
    }, selection);
    selecting = { slideId, epoch, sequence: selection.sequence, acknowledgement };
    try {
      return await acknowledgement;
    } finally {
      if (pendingSlideSelection === selection) pendingSlideSelection = undefined;
      if (selecting?.acknowledgement === acknowledgement) selecting = undefined;
    }
  };

  const restore = async (from: Snapshot[], to: Snapshot[]) => {
    const { pending, output } = get();
    if (pending.project || pending.recording || pending.streaming || pending.replay || pending.virtualCamera || pending.textureShare || isOnAir(output)) return;
    const target = from.pop();
    if (!target) return;
    to.push(snapshot());
    lastGroup = undefined;
    // Later coalesced edits must not overtake this snapshot.
    coalescingSequence++;
    const epoch = projectEpoch;
    const startRevision = revision;
    const selection = { sequence: ++slideSelectionSequence, previewId: target.currentSlideId };
    pendingSlideSelection = selection;
    set((s) => ({
      project: { ...s.project, slides: target.slides },
      currentSlideId: target.currentSlideId,
      selectedLayerId: target.selectedLayerId,
      transition: null,
      canUndo: past.length > 0,
      canRedo: future.length > 0,
    }));
    try {
      await write("スライドの同期に失敗しました", async () => {
        try {
          await api().replaceSlides(target.slides, target.currentSlideId);
          if (epoch === projectEpoch) slideSelectionRevision = selection.sequence;
        } catch (error) {
          await reconcileRejectedSelection(epoch, selection, startRevision, true);
          throw error;
        }
      }, selection);
    } finally {
      if (pendingSlideSelection === selection) pendingSlideSelection = undefined;
    }
  };

  const patchProject = (patch: (project: Project) => Partial<Project>) =>
    set((s) => ({ project: { ...s.project, ...patch(s.project) } }));

  const patchSlide = (slideId: string, patch: (slide: Slide) => Slide) =>
    patchProject((p) => ({
      slides: p.slides.map((slide) => (slide.id === slideId ? patch(slide) : slide)),
    }));

  // 目隠しの同期先: 同じ ID の層が「目隠しとして」あるスライドだけ。別スライドで同じ ID の通常レイヤーには触れない
  const privacySlidesWith = (layerId: string) =>
    get().project.slides.filter((slide) =>
      slide.layers.some((layer) => layer.id === layerId && isPrivacyLayer(layer)),
    );

  const findLayer = (layerId: string) =>
    currentSlide(get())?.layers.find((layer) => layer.id === layerId);

  // 不変条件: 全スライドで privacy 層の z_index > 全非 privacy 層の z_index。
  // 非 privacy 層の追加・並べ替えで z が目隠しに届いたら、目隠しを相対順を保ったまま繰り上げる
  // (描画順は z に関係なく目隠しが最前面だが、保存データの z も目隠しを最前面に保つ)
  // 更新は現在のスライド内の層だけに限定する(patchLayer の onlySlideId)。同じ ID の目隠しが別スライドにあっても
  // 座標・z_index を現在のスライドの値で上書きしない(他スライドの目隠しはそのスライド自身の編集で保つ)
  const keepPrivacyOnTop = (group: symbol, slide = currentSlide(get())) => {
    if (!slide) return;
    const masks = slide.layers.filter(isPrivacyLayer);
    const others = slide.layers.filter((l) => !isPrivacyLayer(l));
    const top = Math.max(...others.map((l) => l.transform.z_index));
    if (masks.length === 0 || !Number.isFinite(top)) return;
    const lowest = Math.min(...masks.map((l) => l.transform.z_index));
    if (lowest > top) return;
    const shift = top + 1 - lowest;
    for (const mask of masks) {
      const z_index = Math.min(I32_MAX, mask.transform.z_index + shift);
      get().patchLayer(mask.id, (l) => ({ ...l, transform: { ...l.transform, z_index } }), slide.id, group);
    }
  };

  const makeLayer = (slide: Slide, type: NewLayerType, target?: Pick<VideoCaptureTarget, "sourceSpec" | "name">) => {
    // 既定の目隠し(PRIVACY_Z)より前面には置かない。置くと隠した内容が露出し得る
    // (それより低い z の目隠しは keepPrivacyOnTop で繰り上げる)
    const z = Math.min(
      PRIVACY_Z - 1,
      Math.max(0, ...slide.layers.filter((l) => !isPrivacyLayer(l)).map((l) => l.transform.z_index)) + 10,
    );
    const base = { id: makeId(type), group_id: null as string | null };
    const sourceLayer = (name: string, kind: Layer["kind"]): Layer => ({
      ...base, name, kind,
      transform: defaultTransform({ x: 320, y: 180, width: 1280, height: 720, z_index: z }),
    });
    const layers: Record<NewLayerType, () => Layer> = {
      widget: () => {
        const { canvas_width, canvas_height } = get().project;
        const width = Math.min(canvas_width * 0.85, canvas_height * 0.48);
        return {
          ...base, name: "ウィジェット", kind: defaultWidget(),
          transform: defaultTransform({
            x: (canvas_width - width) / 2, y: canvas_height * 0.1,
            width, height: width * 0.36, z_index: z,
          }),
        };
      },
      screen: () => sourceLayer("画面キャプチャ", { kind: "screen", source_id: "screen-0" }),
      window: () => sourceLayer(target?.name.trim() || "ウィンドウ", {
        kind: "window", source_id: target?.sourceSpec ?? "", title: target?.name ?? "",
      }),
      image: () => sourceLayer("画像", { kind: "image", path: "" }),
      media: () => sourceLayer("メディア", {
        kind: "media", path: "", playing: true, looping: true, volume: 1, muted: false,
      }),
      browser: () => sourceLayer("ブラウザ", {
        kind: "browser", url: "", width: 1280, height: 720, fps: 30, css: "",
      }),
      guest: () => {
        const room_id = createRoomId();
        const guest_name = "ゲスト " + (slide.layers.filter((l) => l.kind.kind === "guest").length + 1);
        const invite_url = defaultInvite(room_id, guest_name, api().backend === "tauri");
        return sourceLayer(guest_name, { kind: "guest", room_id, guest_name, invite_url, audio_enabled: true, muted: false });
      },
      camera: () => {
        const device_id = target?.sourceSpec ?? "camera-0";
        const name = target && device_id !== "camera-0" ? target.name : "カメラ";
        const kind = { kind: "camera" as const, device_id };
        if (device_id.startsWith("dshow:video=")) return sourceLayer(name, kind);
        return {
          ...base, name, kind,
          transform: defaultTransform({
            x: 1368, y: 762, width: 480, height: 270, corner_radius: 24, z_index: z,
          }),
        };
      },
      text: () => ({
        ...base,
        name: "テキスト",
        kind: { kind: "text", text: "NEW TEXT", font_size: 64, color: "#ffffff" },
        transform: defaultTransform({ x: 710, y: 500, width: 500, height: 90, z_index: z }),
      }),
      color_card: () => ({
        ...base,
        name: "カラーカード",
        kind: { kind: "color_card", color: "#1f4e5f" },
        transform: defaultTransform({ x: 640, y: 360, width: 640, height: 360, z_index: z }),
      }),
      privacy: () => ({
        ...base,
        group_id: PRIVACY_GROUP,
        name: "プライバシー目隠し",
        kind: { kind: "color_card", color: "#262d3a" },
        // Magic Move のフェードで中身が透けないよう、全スライドの既存最大 z より前面に置く(i32 上限でクランプ)
        transform: defaultTransform({
          x: 1320,
          y: 60,
          width: 540,
          height: 160,
          z_index: Math.min(
            I32_MAX,
            Math.max(
              PRIVACY_Z,
              ...get().project.slides.flatMap((s) => s.layers.map((l) => l.transform.z_index + 1)),
            ),
          ),
        }),
      }),
    };
    return layers[type]();
  };

  const insertLocal = (slide: Slide, layer: Layer) => {
    const group = Symbol();
    checkpoint(group);
    const privacy = isPrivacyLayer(layer);
    const targets = privacy ? get().project.slides.map((s) => s.id) : [slide.id];
    for (const slideId of targets) {
      patchSlide(slideId, (s) => ({ ...s, layers: [...s.layers, layer] }));
    }
    // 追加した層の z が既存の目隠し以上なら目隠しを繰り上げる
    if (!privacy) keepPrivacyOnTop(group, get().project.slides.find((s) => s.id === slide.id));
    if (get().currentSlideId === slide.id) set({ selectedLayerId: layer.id, tab: "inspector" });
    return targets;
  };

  const insertLayer = async (slide: Slide, layer: Layer) => {
    const targets = insertLocal(slide, layer);
    return (await write("ソースの追加に失敗しました", async () => {
      for (const slideId of targets) await api().addLayer(slideId, layer);
      return true;
    })) ?? false;
  };

  const loadProject = (project: Project, completed: string[] = []) => {
    clearHistory();
    clearClipFrames();
    revision++;
    projectEpoch++;
    recordingStoppedManually = false;
    liveSubtitleMissed = false;
    liveSubtitleSkipped = false;
    subtitleBeforeClear = null;
    set((s) => ({
      project,
      output: null,
      streamTelemetry: resetStreamTelemetry({ projectEpoch, outputSeq: ++outputSeq }),
      streamSecrets: {},
      keystroke: null,
      currentSlideId: project.slides[0]?.id ?? "",
      programTransition: null,
      studioMode: s.studioMode.enabled ? {
        enabled: true,
        programSlideId: project.slides[0]?.id ?? "",
        programSlide: structuredClone(project.slides[0] ?? null),
        transitioning: false,
      } : s.studioMode,
      selectedLayerId: null,
      transition: null,
      subtitle: initialSubtitle(project),
      subtitleEnabled: true,
      activeTopicId: null,
      completedTopicIds: completed,
      liveSyncPending: false,
      viewMode: get().viewMode,
      // 旧プロジェクトの「元に戻す」(削除の復元など)は新しいプロジェクトに混入させない
      toasts: s.toasts.filter((t) => !t.action),
    }));
    return ensurePrivacyMonitor();
  };

  const persistTargets = async (targets: StreamTargetRequest[]) => {
    const saved = await api().setStreamTargets(targets.map(definition));
    set((s) => ({
      project: { ...s.project, stream_targets: saved },
      streamSecrets: Object.fromEntries(Object.entries(s.streamSecrets)
        .filter(([id]) => saved.some((t) => t.id === id))),
    }));
  };

  const setPending = (key: keyof StudioState["pending"], value: boolean) =>
    set((s) => ({ pending: { ...s.pending, [key]: value } }));

  function targetRefresh<T>(
    key: "videoTargets" | "targets",
    label: string,
    list: () => Promise<T[]>,
    apply: (targets: T[]) => void,
  ) {
    let seq = 0;
    let latest: Promise<T[] | undefined>;
    async function refresh(request: number): Promise<T[] | undefined> {
      setPending(key, true);
      try {
        const targets = await list();
        // init() や別の画面が再検出した場合、元の呼び出しにも最新の結果を返す。
        if (request !== seq) return latest;
        apply(targets);
        return targets;
      } catch (error) {
        if (request !== seq) return latest;
        notify("error", `${label}入力の検出に失敗しました: ${String(error)}`);
      } finally {
        if (request === seq) setPending(key, false);
      }
    }
    return () => {
      latest = refresh(++seq);
      return latest;
    };
  }

  const runUpdate = async (run: () => Promise<Partial<Pick<StudioState, "updateCheck" | "updatePlan">>>) => {
    if (get().pending.update) return;
    const session = updateSession;
    setPending("update", true);
    set({ updateError: null, updatePlan: null });
    try {
      const result = await run();
      if (session === updateSession) set(result);
    } catch (error) {
      if (session === updateSession) set({ updateError: updateErrorMessage(error) });
    } finally {
      if (session === updateSession) setPending("update", false);
    }
  };

  const refreshCameraCapability = async () => {
    const engine = api();
    const cameraCapability = await engine.getVirtualCameraCapability().catch(() => null);
    if (engine === api()) set({ cameraCapability });
    return cameraCapability;
  };

  const changeOutput = async (key: "recording" | "replay" | "virtualCamera" | "textureShare", run: () => Promise<void>) => {
    if (get().pending[key]) return;
    setPending(key, true);
    try {
      await enqueue(run);
    } catch (error) {
      notify("error", String(error));
    } finally {
      await get().pollOutput();
      setPending(key, false);
    }
  };

  const updateDirector = <K extends keyof DirectorConfig>(key: K, patch: Partial<DirectorConfig[K]>) => {
    const { project, pending, output, studioMode } = get();
    if (pending.project) return;
    if (!api().updateDirector && (isOnAir(output) || studioMode.enabled || pending.studio)) {
      notify("info", "出力とスタジオモードを停止してから変更してください");
      return;
    }
    const config = parseDirector({ ...project, [key]: { ...project[key], ...patch } });
    patchProject(() => config);
    if (!config.keystroke_overlay.enabled) set({ keystroke: null });
    coalesced("director", "解説設定の更新に失敗しました", async () => {
      const engine = api();
      if (engine.updateDirector) return engine.updateDirector(config);
      // Tauri has no per-director command. Merge into the latest engine snapshot
      // so pending slide/audio edits and live comments survive the round trip.
      const snapshot = await engine.getProject();
      const { currentSlideId, activeTopicId, subtitleEnabled, subtitle } = get();
      await engine.importProjectJson(serializeProject({ ...snapshot, ...config }));
      clearClipFrames();
      if (currentSlideId && snapshot.slides[0]?.id !== currentSlideId) await engine.selectSlide(currentSlideId);
      if (activeTopicId) await engine.setActiveTopic(activeTopicId);
      if (!subtitleEnabled) await engine.toggleSubtitleOverlay(false);
      if (subtitle.state === "cleared") await engine.clearSubtitle();
      await get().pollOutput();
    });
  };

  const sendDualCanvas = (patch: (config: DualCanvasConfig) => DualCanvasConfig) => {
    const config = patch(get().project.dual_canvas);
    patchProject(() => ({ dual_canvas: config }));
    coalesced("dual", "キャンバス設定に失敗しました", () => api().updateDualCanvas(config));
  };

  const appendNew = <T extends { id: string }>(current: T[], incoming: T[]) => {
    const known = new Set(current.map((item) => item.id));
    const fresh = incoming.filter((item) => !known.has(item.id));
    return fresh.length ? [...current, ...fresh] : current;
  };

  /**
   * エンジンの並び(正本)に揃えつつ、既知の項目は画面側の値(ピン留めなど)を保つ。
   * 画面にだけある項目は、直前に並んでいたエンジン側の項目の後ろに相対位置を保って残す。
   * 先に画面へ足された新しい項目のせいで履歴が [B, A] に逆転しないようにする
   */
  const mergeOrdered = <T extends { id: string }>(current: T[], incoming: T[]) => {
    const order = new Map(incoming.map((item, index) => [item.id, index]));
    const local = new Map(current.map((item) => [item.id, item]));
    const merged: T[] = [];
    let next = 0;
    const emitThrough = (end: number) => {
      for (const item of incoming.slice(next, end + 1)) merged.push(local.get(item.id) ?? item);
      next = Math.max(next, end + 1);
    };
    for (const item of current) {
      const index = order.get(item.id);
      if (index === undefined) merged.push(item);
      else emitThrough(index);
    }
    emitThrough(incoming.length - 1);
    const same = merged.length === current.length && merged.every((item, i) => item === current[i]);
    return same ? current : merged;
  };

  // エンジン側で増えた分を履歴に足し、並びはエンジンに揃える。ピン留めなど画面で変えた値は上書きしない。表示は変えない
  const absorbLive = (engine: Project) =>
    set((s) => ({
      // 送信中に捨てた liveSubtitle があれば、送信後にもう一度状態を取るまで取り込みを続ける
      liveSyncPending: liveSubtitleMissed,
      project: {
        ...s.project,
        comments: mergeOrdered(s.project.comments, engine.comments),
        subtitles: mergeOrdered(s.project.subtitles, engine.subtitles),
      },
    }));

  /** 状態取得を始める直前に呼び、応答の字幕表示を使ってよいかの印を取る */
  const liveToken = () => ({ seq: subtitleWrites ? null : subtitleSeq, epoch: projectEpoch });

  /**
   * WhisperStatus.liveSubtitle(エンジンの字幕表示の正本)を画面に写す。
   * 取得を始めてから画面で字幕を操作した・プロジェクトを切り替えた・送信中の字幕操作があった場合は古いので使わない。
   * live の字幕は履歴にも足し、getProject() が失敗していても履歴と表示を揃える
   */
  const applyLiveSubtitle = (status: WhisperStatus, token: ReturnType<typeof liveToken>) => {
    const live = status.liveSubtitle;
    if (!live || token.epoch !== projectEpoch) return;
    if (token.seq === null) {
      // 字幕操作の送信中に始めた取得は操作前の表示を返しうる。停止直後でももう一度状態を取らせる
      liveSubtitleMissed = true;
      set({ liveSyncPending: true });
      return;
    }
    if (token.seq !== subtitleSeq) {
      // 取得中に字幕操作が入った表示は使わない。再取得は消去が失敗した時だけ求める
      liveSubtitleSkipped = true;
      return;
    }
    liveSubtitleMissed = false;
    liveSubtitleSkipped = false;
    set((s) => ({
      subtitle: live,
      ...(live.state === "live"
        ? { project: { ...s.project, subtitles: appendNew(s.project.subtitles, [live.entry]) } }
        : {}),
    }));
  };

  // 書き込みキューに積むことで、プロジェクト切替と重ならないようにする
  const mergeLive = () => {
    const epoch = projectEpoch;
    return enqueue(async () => {
      if (epoch !== projectEpoch) return;
      const engine = await api().getProject();
      if (epoch !== projectEpoch) return;
      absorbLive(engine);
    }, "read").catch(() => {
      // 次の周期で再試行する。停止・切断の直後でも needsLivePolling が true のままになる
      if (epoch === projectEpoch) set({ liveSyncPending: true });
    });
  };

  const applyChat = (chatStatus: ChatStatus) =>
    set((s) => ({
      chatStatus,
      chatConnecting: s.chatConnecting && !chatStatus.connected && chatStatus.lastError === null,
    }));

  const transitionToProgram = async (opts: ProgramTakeOptions = {}, intendedPreviewId?: string, canTake?: () => boolean) => {
    const state = get();
    if (!state.studioMode.enabled || state.pending.studio ||
        (state.pending.slideTake && !canTake) || !currentSlide(state)) return;
    const { currentSlideId } = state;
    if (intendedPreviewId !== undefined && intendedPreviewId !== currentSlideId) return;
    const previewSelection = pendingSlideSelection?.previewId === currentSlideId ? pendingSlideSelection : undefined;
    const acknowledgement = intendedPreviewId === undefined ? undefined : selectionAcknowledgement(intendedPreviewId);
    setPending("studio", true);
    coalescingSequence++;
    const epoch = projectEpoch;
    const slideSelection = slideSelectionSequence;
    const label = "送出に失敗しました";
    await write(label, async () => {
      if (acknowledgement && (!await acknowledgement || epoch !== projectEpoch)) return;
      if (canTake && !canTake()) return;
      const previewId = previewSelection?.previewId ?? currentSlideId;
      if (intendedPreviewId !== undefined && (previewId !== intendedPreviewId ||
          !get().project.slides.some(slide => slide.id === intendedPreviewId))) return;
      const { programTransition: activeTransition } = get();
      const selection = revision;
      let sequence = takeSequence;
      const canReconcileSelection = () =>
        epoch === projectEpoch && sequence === takeSequence && selection === revision &&
        slideSelectionRevision <= slideSelection;
      const canSwap = () => opts.swap && canReconcileSelection() && get().studioMode.enabled;
      const dirty = () => selectionDirty?.epoch === epoch ? selectionDirty : undefined;
      const finish = (mode: StudioModeState) => {
        const id = mode.selectedSlideId;
        const reconcile = dirty()?.canReconcileSelection?.() ?? (canSwap() && pendingSlideSelectionSequence() <= slideSelection);
        const selected = reconcile && id && get().project.slides.some(slide => slide.id === id);
        const change = selected && id !== get().currentSlideId;
        if (selected) selectionDirty = undefined;
        if (change) revision++;
        set({
          studioMode: mode,
          programTransition: null,
          ...(change && { currentSlideId: id, selectedLayerId: null, transition: null }),
        });
      };
      const completeAfter = (programTransition: StudioState["programTransition"], delay: number) => {
        const initialDirty = dirty();
        const active = () => epoch === projectEpoch && get().programTransition === programTransition &&
          (programTransition !== null || (sequence === takeSequence && dirty() === initialDirty));
        const needsRead = () => dirty() || canSwap();
        const canReadSwap = () => runningWaitOnlyMacro && canSwap() && !dirty() && !get().pending.studio &&
          pendingSlideSelectionSequence() <= slideSelection;
        let retryDelay = 100;
        const settle = async (outsideQueue: boolean) => {
          if (!active()) return;
          const settled = { ...get().studioMode, transitioning: false };
          if (!needsRead()) return finish(settled);
          try {
            const mode = await api().getStudioMode();
            if (!active()) return;
            if ((outsideQueue && !canReadSwap()) ||
                ((mode.transitioning || get().pending.studio || pendingSlideSelection) && needsRead())) {
              setTimeout(complete, 16);
              return;
            }
            finish(needsRead() ? mode : settled);
          } catch (error) {
            if (!active()) return;
            if (outsideQueue && !canReadSwap()) {
              setTimeout(complete, 16);
              return;
            }
            if (!needsRead()) return finish(settled);
            if (retryDelay === 100) notify("error", `送出後の状態を取得できませんでした: ${String(error)}`);
            setTimeout(complete, retryDelay);
            retryDelay = Math.min(retryDelay * 2, 2000);
          }
        };
        const complete = () => {
          if (!active()) return;
          // A wait-only macro leaves Preview to the swap. Other macros can
          // change Preview themselves, so keep their refreshes ordered with it.
          if (canReadSwap()) void settle(true);
          else if (runningWaitOnlyMacro) setTimeout(complete, 16);
          else void enqueue(() => settle(false), "read");
        };
        setTimeout(complete, delay);
      };
      let startedAt: number | undefined;
      let from: Slide | undefined;
      let studioMode: StudioModeState;
      try {
        // An acknowledged selection after the previous take has already canceled its engine swap.
        const swapMayChangeSelection = activeTransition?.swap && slideSelectionRevision === transitionSelectionRevision;
        if (dirty() || swapMayChangeSelection || (previewSelection?.sequence ?? 0) > slideSelectionRevision) {
          await api().selectSlide(previewId);
          if (canTake && !canTake()) return;
        }
        startedAt = performance.now();
        from = visibleBase(programSlide(get(), startedAt));
        studioMode = await api().transitionToProgram(opts.duration_ms, opts.easing, opts.kind, opts.swap);
        if (epoch !== projectEpoch) return;
        sequence = ++takeSequence;
        // The take reports the selected slide explicitly when a swap has settled.
        // Otherwise the Program target is the slide the engine selected for this take.
        const engineSelection = studioMode.selectedSlideId ?? studioMode.programSlideId;
        const { currentSlideId: livePreviewId, project } = get();
        selectionDirty = engineSelection !== livePreviewId ? { epoch } : undefined;
        const canRestorePreview = !opts.swap || (!studioMode.transitioning && engineSelection === studioMode.programSlideId);
        if (selectionDirty && canRestorePreview && project.slides.some(slide => slide.id === livePreviewId)) {
          // Restore Preview before another queued command reads the engine selection.
          try {
            await api().selectSlide(livePreviewId);
            studioMode = { ...studioMode, selectedSlideId: livePreviewId };
            selectionDirty = undefined;
          } catch (error) {
            notify("error", `プレビューの選択を復元できませんでした: ${String(error)}`);
          }
        }
      } catch (error) {
        if (epoch !== projectEpoch) return;
        // Either command can fail before applying or lose its response after applying.
        selectionDirty = {
          epoch,
          canReconcileSelection: () => canReconcileSelection() && pendingSlideSelectionSequence() <= slideSelection,
        };
        const mode = await recoverStudioMode(label, error);
        if (epoch !== projectEpoch) return;
        if (mode && !mode.transitioning) return finish(mode);
        // An existing timer will read the dirty selection when it completes.
        if (get().programTransition || !mode?.programSlide || !from || startedAt === undefined) {
          if (mode) set({ studioMode: mode });
          if (!get().programTransition) completeAfter(null, mode ? 16 : 100);
          return;
        }
        studioMode = mode;
      }
      const target = studioMode.programSlide;
      if (!studioMode.transitioning || !from || !target || startedAt === undefined) {
        finish(studioMode);
        return;
      }
      const timing = effectiveTiming(target.transition, opts);
      const programTransition = { from, startedAt, timing, swap: opts.swap };
      transitionSelectionRevision = slideSelectionRevision;
      set({ studioMode, programTransition });
      completeAfter(programTransition, Math.max(0, timing.duration_ms - (performance.now() - startedAt)));
    });
    setPending("studio", false);
  };

  return {
    api: createStudioApi({ clip: browserClipSink }),
    ...initialData(),
    watchPlugins,
    restartPlugin,

    async checkForUpdates() {
      const { checkForUpdates } = api();
      if (!checkForUpdates) return;
      await runUpdate(async () => {
        set({ updateCheck: null });
        return { updateCheck: await checkForUpdates() };
      });
    },

    async prepareUpdateInstall() {
      const { prepareUpdateInstall } = api();
      const { updateCheck, output } = get();
      if (!prepareUpdateInstall || !updateCheck?.installAllowed || isOnAir(output) || output?.recordingPaused) return;
      await runUpdate(async () => ({ updatePlan: await prepareUpdateInstall(updateCheck.latestVersion) }));
    },

    async openUpdatePage() {
      const session = updateSession;
      try {
        await api().openUpdatePage?.();
      } catch (error) {
        if (session === updateSession) set({ updateError: updateErrorMessage(error) });
      }
    },

    startOsMonitor: () => monitorRequest(async (engine) => {
      await flushWrites();
      return engine.startOsMonitor();
    }),
    stopOsMonitor: () => monitorRequest((engine) => engine.stopOsMonitor()),
    getOsMonitorStatus: () => monitorRequest((engine) => engine.getOsMonitorStatus(), true),
    simulateOsEvent: (event) => monitorRequest(async (engine) => {
      await flushWrites();
      return engine.simulateOsEvent(event);
    }),

    async init() {
      set({ status: "loading", loadError: null });
      try {
        const project = await api().getProject();
        // エンジン側にしかない状態(選択スライド・字幕表示・話題)を画面に合わせる
        const first = project.slides[0];
        if (first) await api().selectSlide(first.id);
        const monitor = loadProject(project);
        await api().toggleSubtitleOverlay(true);
        await api().setActiveTopic(null);
        const [audio_sources, output, studioMode] = await Promise.all([
          api().getAudioState(),
          api().getOutputStats(),
          api().getStudioMode(),
        ]);
        patchProject(() => ({ audio_sources }));
        set({ output, studioMode, status: "ready" });
        await monitor;
        await get().getOsMonitorStatus();
      } catch (error) {
        set({ status: "failed", loadError: String(error) });
        return;
      }
      // ffmpeg の探索は時間がかかるので画面表示を待たせない
      void refreshCameraCapability();
      const engine = api();
      void engine.getTextureShareCapability().then((textureShareCapability) => {
        if (engine === api()) set({ textureShareCapability });
      }).catch(() => { if (engine === api()) set({ textureShareCapability: null }); });
      api()
        .getSystemCapabilities()
        .then((capabilities) => set({ capabilities, rendererPreference: capabilities.renderer?.preference ?? "auto" }))
        .catch((error) => notify("error", `環境情報の取得に失敗しました: ${String(error)}`));
      // どれも失敗は内部で処理するので、起動は止まらない
      await Promise.all([get().refreshOauth(), get().refreshChat(), get().refreshWhisper(), get().refreshAudioTargets(), get().refreshVideoTargets()]);
    },

    async selectRendererBackend(preference) {
      const { pending, output, capabilities } = get();
      const select = api().selectRendererBackend;
      if (pending.renderer) return;
      if (!select || !capabilities) {
        notify("error", "レンダラーを変更できません。環境情報を確認してください。");
        return;
      }
      if (isOnAir(output)) {
        notify("error", "レンダラーを変更するには出力を停止してください。");
        return;
      }
      setPending("renderer", true);
      try {
        const renderer = await enqueue(() => select(preference));
        set((state) => ({
          rendererPreference: renderer.preference ?? preference,
          capabilities: state.capabilities && { ...state.capabilities, renderer },
        }));
        if (preference === "gpu" && renderer.backend === "software") {
          notify("info", `GPU を利用できないため CPU で合成しています。理由: ${renderer.fallbackReason || "不明"}`);
        } else {
          notify("success", renderer.backend === "wgpu" ? "GPU で合成しています" : "CPU で合成しています");
        }
      } catch (error) {
        notify("error", `レンダラーの変更に失敗しました: ${String(error)}`);
      } finally {
        setPending("renderer", false);
      }
    },

    setTab: (tab) => set({ tab }),
    notify,
    dismissToast: (id) => set((s) => ({ toasts: s.toasts.filter((t) => t.id !== id) })),

    async applyPreset(preset) {
      if (isOnAir(get().output)) {
        notify("error", "録画・配信・仮想カメラ・リプレイを停止してからプリセットを切り替えてください");
        return false;
      }
      setPending("project", true);
      const previous = await get().exportJson();
      const project = await switchProject(() => api().applyPreset(preset), "プリセットの適用に失敗しました");
      setPending("project", false);
      if (!project) return false;
      await loadProject(project);
      if (previous !== null) {
        notify("info", "プリセットを切り替えました", {
          label: "元に戻す",
          run: () => {
            void get()
              .importJson(previous)
              .then((failure) => failure && notify("error", failure));
          },
        });
      }
      return true;
    },

    async exportJson() {
      const json = await write("JSON の書き出しに失敗しました", () => api().exportProjectJson());
      if (json === undefined) return null;
      // 話題の完了状態は Rust のモデルに無いので、Rust が無視する追加フィールドとして保存する
      return JSON.stringify(
        { ...JSON.parse(json), studio_ui: { completed_topic_ids: get().completedTopicIds } },
        null,
        2,
      );
    },

    async importObsCollection(json, success) {
      if (isOnAir(get().output)) throw new Error("録画・配信・仮想カメラ・リプレイを停止してから読み込んでください");
      setPending("project", true);
      try {
        const { project, report } = await switchProject(() => api().importObsCollection(json));
        await loadProject(project);
        notify("success", success?.message ?? `「${project.name}」を読み込みました`, success?.action);
        return report;
      } finally {
        setPending("project", false);
      }
    },

    async importJson(json, success) {
      if (isOnAir(get().output)) return "録画・配信・仮想カメラ・リプレイを停止してから読み込んでください";
      setPending("project", true);
      try {
        const project = await switchProject(() => api().importProjectJson(json));
        let completed: unknown;
        try {
          completed = JSON.parse(json)?.studio_ui?.completed_topic_ids;
        } catch {
          completed = undefined;
        }
        await loadProject(
          project,
          Array.isArray(completed) ? completed.filter((x) => typeof x === "string") : [],
        );
        notify("success", success?.message ?? `「${project.name}」を読み込みました`, success?.action);
        return null;
      } catch (error) {
        return String(error);
      } finally {
        setPending("project", false);
      }
    },

    async toggleStudioMode() {
      if (get().pending.studio) return;
      setPending("studio", true);
      // Edits queued after this snapshot must not replace earlier coalesced writes.
      coalescingSequence++;
      const sequence = takeSequence;
      const epoch = projectEpoch;
      const selection = revision;
      const slideSelection = slideSelectionSequence;
      const label = "スタジオモードの切り替えに失敗しました";
      let recovered = false;
      const studioMode = await write(label, async () => {
        try {
          const mode = await api().setStudioMode(!get().studioMode.enabled);
          if (epoch === projectEpoch) takeSequence++;
          return mode;
        } catch (error) {
          if (epoch !== projectEpoch) return;
          recovered = true;
          const mode = await recoverStudioMode(label, error);
          if (!mode || !mode.transitioning) selectionDirty = { epoch };
          return mode;
        }
      });
      if (studioMode) {
        const { currentSlideId, project } = get();
        const id = studioMode.selectedSlideId;
        const change = selection === revision && pendingSlideSelectionSequence() <= slideSelection &&
          slideSelectionRevision <= slideSelection && id && id !== currentSlideId &&
          (!recovered || sequence === takeSequence) &&
          project.slides.some(slide => slide.id === id);
        if (!recovered || (!studioMode.transitioning && (change || id === currentSlideId))) {
          selectionDirty = undefined;
        }
        if (change) revision++;
        set({
          studioMode,
          ...((!recovered || !studioMode.transitioning) && { programTransition: null }),
          ...(change && { currentSlideId: id, selectedLayerId: null, transition: null }),
        });
      }
      setPending("studio", false);
    },

    setSwapAfterTransition(swapAfterTransition) {
      set({ swapAfterTransition });
    },

    transitionToProgram,

    async takeSlideToProgram(slideId, acknowledgement) {
      const { pending, studioMode, project } = get();
      if (!studioMode.enabled || pending.studio || pending.slideTake || pending.project ||
          !project.slides.some(slide => slide.id === slideId) ||
          (acknowledgement && get().currentSlideId !== slideId)) return;
      const epoch = projectEpoch;
      setPending("slideTake", true);
      try {
        const inFlight = get().currentSlideId === slideId ? selectionAcknowledgement(slideId) : undefined;
        const selected = acknowledgement ?? inFlight ?? selectSlide(slideId, false, selectionDirty?.epoch === epoch);
        const intent = slideSelectionSequence;
        const canTake = () => {
          const state = get();
          return epoch === projectEpoch && intent === slideSelectionSequence &&
            state.studioMode.enabled && !state.pending.project && state.currentSlideId === slideId &&
            state.project.slides.some(slide => slide.id === slideId);
        };
        if (await selected && canTake() && !get().pending.studio) {
          await transitionToProgram({ swap: get().swapAfterTransition }, slideId, canTake);
        }
      } finally {
        setPending("slideTake", false);
      }
    },

    async playSoundPad(padId) {
      // Keep live pad triggers independent of queued edits and macro delays.
      try {
        await api().playSoundPad(padId);
      } catch (error) {
        notify("error", `効果音を再生できませんでした: ${String(error)}`);
      }
    },

    async upsertSoundPad(pad) {
      const result = await write("効果音を保存できませんでした", () => api().upsertSoundPad(pad));
      if (result) patchProject(() => ({ soundboard: result.soundboard }));
    },
    async removeSoundPad(padId) {
      const result = await write("効果音を削除できませんでした", () => api().removeSoundPad(padId));
      if (result) patchProject(() => ({ soundboard: result.soundboard }));
    },
    async upsertStudioMacro(studioMacro) {
      const result = await write("マクロを保存できませんでした", () => api().upsertStudioMacro(studioMacro));
      if (result) patchProject(() => ({ macros: result.macros }));
    },
    async removeStudioMacro(macroId) {
      const result = await write("マクロを削除できませんでした", () => api().removeStudioMacro(macroId));
      if (result) patchProject(() => ({ macros: result.macros }));
    },
    async runStudioMacro(macroId) {
      const slideSelection = slideSelectionSequence;
      return write("マクロを実行できませんでした", async () => {
        const engine = api();
        const macro = get().project.macros?.find((item) => item.id === macroId);
        const switchesSlide = macro?.steps.some((step) => step.type === "switch_slide");
        // Show intermediate cues during delays without overwriting optimistic edits.
        let { slides, audio_sources } = get().project;
        let selected = get().currentSlideId;
        let engineSelected: StudioModeState["selectedSlideId"];
        let sequence = 0;
        const refresh = async () => {
          const request = ++sequence;
          const [project, mode] = await Promise.all([engine.getProject(), engine.getStudioMode()]);
          if (request !== sequence) return;
          const state = get();
          const next = { ...state.project };
          if (next.slides === slides) next.slides = slides = project.slides;
          if (next.audio_sources === audio_sources) next.audio_sources = audio_sources = project.audio_sources;
          const engineSelectionChanged = mode.selectedSlideId !== engineSelected;
          engineSelected = mode.selectedSlideId;
          if (
            switchesSlide && pendingSlideSelectionSequence() <= slideSelection &&
            engineSelectionChanged && state.currentSlideId === selected && mode.selectedSlideId && mode.selectedSlideId !== selected
          ) {
            selected = mode.selectedSlideId;
            revision++;
            set({ project: next, currentSlideId: selected, selectedLayerId: null, transition: null });
          } else {
            set({ project: next });
          }
        };
        const hasDelay = macro?.steps.some((step) => step.type === "delay" && step.ms > 0);
        let timer: ReturnType<typeof setInterval> | undefined;
        runningWaitOnlyMacro = !!hasDelay && !!macro?.steps.every((step) => step.type === "delay");
        try {
          engineSelected = (await engine.getStudioMode().catch(() => null))?.selectedSlideId;
          if (hasDelay) timer = setInterval(() => void refresh().catch(() => {}), 100);
          return await engine.runStudioMacro(macroId);
        } finally {
          clearInterval(timer);
          // A failed step can still leave earlier steps applied.
          await refresh().finally(() => { runningWaitOnlyMacro = false; });
        }
      });
    },

    selectSlide: (slideId) => selectSlide(slideId),

    undo: () => restore(past, future),
    redo: () => restore(future, past),

    async renameSlide(slideId, name) {
      const slide = get().project.slides.find((s) => s.id === slideId);
      const trimmed = name.trim();
      if (!slide || !trimmed || slide.name === trimmed) return;
      checkpoint();
      patchSlide(slideId, (s) => ({ ...s, name: trimmed }));
      set({ transition: null });
      await write("スライド名の変更に失敗しました", () => api().renameSlide(slideId, trimmed));
    },

    async duplicateSlide(slideId = get().currentSlideId) {
      const slide = get().project.slides.find((s) => s.id === slideId);
      if (slide) await get().addSlide(slide);
    },

    async addSlide(copyOf) {
      const base = copyOf ?? currentSlide(get());
      const count = get().project.slides.length + 1;
      const slide: Slide = base
        ? { ...structuredClone(base), id: makeId("slide"), name: copyOf ? `${copyOf.name} のコピー` : `Slide ${count}` }
        : {
            id: makeId("slide"),
            name: `Slide ${count}`,
            background: "#101014",
            layers: [],
            transition: { duration_ms: 450, easing: "ease_in_out" },
          };
      checkpoint();
      patchProject((p) => ({ slides: [...p.slides, slide] }));
      void write("スライドの追加に失敗しました", () => api().addSlide(slide));
      await get().selectSlide(slide.id);
    },

    async deleteSlide(slideId) {
      const { project: { slides }, currentSlideId, pending, programTransition, studioMode } = get();
      if (slides.length <= 1) {
        notify("error", "最後の1枚は削除できません");
        return;
      }
      const index = slides.findIndex((slide) => slide.id === slideId);
      if (index < 0) return;
      checkpoint();
      if (slideId === currentSlideId) {
        void get().selectSlide(slides[index === 0 ? 1 : index - 1]!.id);
      } else if ((programTransition?.swap && programTransition.from.id === slideId) ||
                 (pending.studio && studioMode.programSlideId === slideId)) {
        // The engine may already have selected this slide. Reassert the visible
        // Preview before deletion so the engine cannot choose its own fallback.
        void get().selectSlide(currentSlideId);
      }
      patchProject((p) => ({ slides: p.slides.filter((slide) => slide.id !== slideId) }));
      await write("スライドの削除に失敗しました", async () => {
        if (pending.studio && slideId !== currentSlideId) {
          // A queued mode change may have kept the engine's completed swap.
          const mode = await api().getStudioMode();
          if (mode.selectedSlideId === slideId) await api().selectSlide(currentSlideId);
        }
        await api().deleteSlide(slideId);
      });
    },

    updateTransition(patch, group) {
      const slide = currentSlide(get());
      if (!slide) return;
      const transition = normalizeTransition({ ...slide.transition, ...patch });
      if (sameValue(slide.transition, transition)) return;
      checkpoint(group);
      patchSlide(slide.id, (s) => ({ ...s, transition }));
      coalesced(`transition:${slide.id}`, "遷移の更新に失敗しました", () =>
        api().updateTransition(slide.id, transition),
      );
    },

    async replayTransition() {
      const target = currentSlide(get());
      if (!target) return;
      const { slides } = get().project;
      const index = slides.findIndex((slide) => slide.id === target.id);
      const previous = slides[(index - 1 + slides.length) % slides.length];
      if (!previous || previous.id === target.id) return;
      // duration 0 で直前のスライドに戻してから、もう一度遷移する
      if (!await selectSlide(previous.id, true)) return;
      await new Promise((resolve) => setTimeout(resolve, (previous.transition.kind === "cut" ? 0 : previous.transition.duration_ms) + 30));
      if (get().currentSlideId === previous.id) await get().selectSlide(target.id);
    },

    selectLayer: (selectedLayerId) =>
      set(selectedLayerId ? { selectedLayerId, tab: "inspector" } : { selectedLayerId }),

    async duplicateLayer(layerId) {
      const slide = currentSlide(get());
      const original = findLayer(layerId);
      if (!slide || !original) return;
      const copy = structuredClone(original);
      copy.id = makeId("layer");
      copy.name += " のコピー";
      copy.transform.x += 24;
      copy.transform.y += 24;
      copy.transform.z_index = Math.min(I32_MAX, copy.transform.z_index + 1);
      await insertLayer(slide, sanitizeLayer(copy));
    },

    async addLayer(type, target) {
      const slide = currentSlide(get());
      if (!slide) return false;
      return insertLayer(slide, makeLayer(slide, type, target));
    },

    async addGameCaptureLayer(target) {
      const slide = currentSlide(get());
      if (!slide) return null;
      const layer = makeLayer(slide, "window", target);
      const engine = api();
      const epoch = projectEpoch;
      const current = () => epoch === projectEpoch && engine === api();
      return enqueue(async () => {
        if (!current()) return null;
        const status = await engine.startGameCapture({ slideId: slide.id, layer, mode: "auto" }).catch(() => null);
        if (!current() || !status) return null;
        insertLocal(slide, layer);
        return status;
      });
    },

    patchLayer(layerId, patch, onlySlideId, group) {
      const slide = onlySlideId
        ? get().project.slides.find((s) => s.id === onlySlideId)
        : currentSlide(get());
      const current = slide?.layers.find((layer) => layer.id === layerId);
      if (!current || !slide) return;
      const edited = patch(current);
      const next = ["guest", "media", "browser", "widget", "text"].includes(edited.kind.kind)
        ? sanitizeLayer(edited)
        : edited;
      if (sameValue(current, next)) return;
      checkpoint(group);
      layerEditSeq++;
      // 目隠しの変更は同じ ID の目隠しがある他スライドへ同期する(onlySlideId 指定時は対象スライドだけ更新する)。
      // 他スライドで同じ ID が通常レイヤーなら別の層なので触れない。
      // 他スライドへは実際に変わった項目だけを、そのスライド自身の層に適用する(ロック切替で座標を上書きしない)
      const targets =
        !onlySlideId && isPrivacyLayer(current) ? privacySlidesWith(layerId).map((s) => s.id) : [slide.id];
      for (const slideId of targets) {
        let written: Layer | null = next;
        if (slideId !== slide.id) {
          const own = get()
            .project.slides.find((s) => s.id === slideId)
            ?.layers.find((l) => l.id === layerId);
          written = own ? applyLayerDiff(current, next, own) : null;
        }
        if (!written) continue;
        const layer = written;
        patchSlide(slideId, (s) => ({
          ...s,
          layers: s.layers.map((l) => (l.id === layerId ? layer : l)),
        }));
        coalesced(`layer:${slideId}:${layerId}`, "ソースの更新に失敗しました", () =>
          api().updateLayer(slideId, layer),
        );
      }
    },

    async commitRect(layerId, rect, snap, group) {
      // 開始時のスライドと世代を捕捉し、スナップ応答の到着時に変わっていたら捨てる
      // (切替後のスライドや、同じ層への新しい移動を古い応答で上書きしない)
      const slideId = get().currentSlideId;
      const startRevision = revision;
      const startSlideSelection = slideSelectionSequence;
      const key = `${slideId}:${layerId}`;
      const seq = ++moveSeq;
      latestMove.set(key, seq);
      let target = rect;
      const startEdit = layerEditSeq;
      if (snap) {
        try {
          // 編集座標は横キャンバス(プロジェクト座標)なので vertical=false
          const result = await api().snapLayerRect(rect, false, SNAP_THRESHOLD);
          target = { x: result.x, y: result.y, width: result.width, height: result.height };
        } catch (error) {
          notify("error", `スナップに失敗しました: ${String(error)}`);
        }
      }
      const stale =
        revision !== startRevision ||
        slideSelectionSequence !== startSlideSelection ||
        get().currentSlideId !== slideId ||
        latestMove.get(key) !== seq ||
        // スナップ応答待ち中に直接の移動・変形が入った(その値を優先する)
        layerEditSeq !== startEdit;
      if (latestMove.get(key) === seq) latestMove.delete(key);
      if (stale) return;
      get().patchLayer(layerId, (l) => ({ ...l, transform: { ...l.transform, ...target } }), undefined, group);
    },

    moveLayer(layerId, direction) {
      const slide = currentSlide(get());
      if (!slide) return;
      const ordered = sortByZ(slide.layers);
      const index = ordered.findIndex((l) => l.id === layerId);
      const other = index + direction;
      if (index < 0 || other < 0 || other >= ordered.length) return;
      if (isPrivacyLayer(ordered[index]!) || isPrivacyLayer(ordered[other]!)) return;
      [ordered[index], ordered[other]] = [ordered[other]!, ordered[index]!];
      const group = Symbol();
      let z = 0;
      for (const layer of ordered) {
        if (isPrivacyLayer(layer)) continue;
        const z_index = z;
        z += 10;
        if (layer.transform.z_index !== z_index) {
          get().patchLayer(layer.id, (l) => ({ ...l, transform: { ...l.transform, z_index } }), slide.id, group);
        }
      }
      keepPrivacyOnTop(group);
    },

    async deleteLayer(layerId) {
      const slide = currentSlide(get());
      const layer = findLayer(layerId);
      if (!slide || !layer) return;
      const targets = isPrivacyLayer(layer) ? privacySlidesWith(layerId).map((s) => s.id) : [slide.id];
      // 元に戻す時は各スライド自身の層を戻す(現在のスライドの座標で他スライドを上書きしない)
      checkpoint();
      const owned = new Map<string, Layer>();
      for (const s of get().project.slides) {
        const own = s.layers.find((l) => l.id === layerId);
        if (own && targets.includes(s.id)) owned.set(s.id, own);
      }
      for (const slideId of targets) {
        patchSlide(slideId, (s) => ({ ...s, layers: s.layers.filter((l) => l.id !== layerId) }));
      }
      set((s) => ({
        selectedLayerId: s.selectedLayerId === layerId ? null : s.selectedLayerId,
      }));
      await writeWithUndo(
        "ソースの削除に失敗しました",
        async () => {
          for (const slideId of targets) await api().deleteLayer(slideId, layerId);
        },
        `「${layer.name}」を削除しました`,
        () => {
          const alive = targets.filter((id) => get().project.slides.some(
            (s) => s.id === id && !s.layers.some((l) => l.id === layerId),
          ));
          if (!alive.length) return;
          checkpoint();
          for (const slideId of alive) {
            const own = owned.get(slideId) ?? layer;
            patchSlide(slideId, (s) => ({ ...s, layers: [...s.layers, own] }));
          }
          void write("復元に失敗しました", async () => {
            for (const slideId of alive) await api().addLayer(slideId, owned.get(slideId) ?? layer);
          });
        },
      );
    },

    setLoudnessTarget(target) {
      const output = withLoudnessTarget(get().project.output, target);
      patchProject(() => ({ output }));
      coalesced("loudness", "ラウドネス補正の更新に失敗しました", () =>
        api().setLoudnessTarget(output.loudness_target_lufs ?? null),
      );
    },

    setAudioPluginParam(sourceId, slotId, paramId, value) {
      const engine = api();
      const epoch = projectEpoch;
      const find = () => get().project.audio_sources.find((s) => s.id === sourceId)
        ?.plugin_chain?.find((slot) => slot.id === slotId);
      const initial = find();
      const current = () => {
        const slot = find();
        return epoch === projectEpoch && engine === api() && initial && slot &&
          pluginInstance(initial) === pluginInstance(slot);
      };
      // A later fader edit must not coalesce into a write ahead of this set.
      coalescingSequence++;
      return enqueue(async () => {
        if (!current()) return;
        const failure = new Error("Audio plugin control failed");
        try {
          if (!Number.isFinite(value)) throw failure;
          const snapshot = await engine.setAudioPluginParam(sourceId, slotId, paramId, value);
          if (!current()) return;
          const { param, state_b64 } = snapshot;
          if (Object.keys(snapshot).length !== 2 || !validParam(param) || param.id !== paramId ||
            value < param.min || value > param.max || !matchesParamValue(value, param.value) ||
            !validState(state_b64)) throw failure;
          patchProject((p) => ({
            audio_sources: p.audio_sources.map((source) => source.id !== sourceId ? source : {
              ...source, plugin_chain: source.plugin_chain?.map((slot) => slot.id === slotId
                ? retainPluginInstance(slot, { ...slot, state_b64 }) : slot),
            }),
          }));
          return snapshot;
        } catch {
          if (current()) throw failure;
        }
      });
    },

    patchAudio(sourceId, patch) {
      const current = get().project.audio_sources.find((s) => s.id === sourceId);
      if (!current) return;
      const next = sanitizeAudio({ ...current, ...patch });
      for (const slot of next.plugin_chain ?? []) {
        const old = current.plugin_chain?.find((s) => s.id === slot.id);
        if (old && old.plugin_id === slot.plugin_id && old.format === slot.format &&
          old.state_b64 === slot.state_b64) retainPluginInstance(old, slot);
      }
      patchProject((p) => ({
        audio_sources: p.audio_sources.map((s) => (s.id === sourceId ? next : s)),
      }));
      coalesced(`audio:${sourceId}`, "音声設定の更新に失敗しました", () => {
        if (!next.plugin_chain) return api().updateAudioSource(next);
        const latestChain = get().project.audio_sources.find((s) => s.id === sourceId)?.plugin_chain;
        const plugin_chain = next.plugin_chain.map((slot) => {
          const live = latestChain?.find((s) => pluginInstance(slot) === pluginInstance(s));
          return live?.state_b64 ? { ...slot, state_b64: live.state_b64 } : slot;
        });
        return api().updateAudioSource({ ...next, plugin_chain });
      });
    },

    async addAudio(name, kind) {
      const source = defaultAudioSource({ id: makeId("audio"), name, kind });
      const added = await write("音声ソースの追加に失敗しました", () => api().addAudioSource(source));
      if (added) patchProject((p) => ({ audio_sources: [...p.audio_sources, added] }));
    },

    async removeAudio(sourceId) {
      const source = get().project.audio_sources.find((s) => s.id === sourceId);
      if (!source) return;
      patchProject((p) => ({ audio_sources: p.audio_sources.filter((s) => s.id !== sourceId) }));
      await writeWithUndo(
        "音声ソースの削除に失敗しました",
        () => api().removeAudioSource(sourceId),
        `「${source.name}」を削除しました`,
        () => {
          void write("復元に失敗しました", () => api().addAudioSource(source)).then((added) => {
            if (added) patchProject((p) => ({ audio_sources: [...p.audio_sources, added] }));
          });
        },
      );
    },

    async pollMeters() {
      try {
        set({ meters: await api().pollAudioMeters() });
      } catch {
        set({ meters: null });
      }
    },

    async simulateComment() {
      const comment = await write("コメントの受信に失敗しました", () => api().simulateComment());
      if (comment) patchProject((p) => ({ comments: appendNew(p.comments, [comment]) }));
    },

    async addComment(author, message) {
      const comment = await write("コメントの追加に失敗しました", () =>
        api().addComment({
          id: makeId("comment"),
          author,
          message,
          platform: "studio",
          timestamp_ms: 0,
          pinned: false,
        }),
      );
      if (comment) patchProject((p) => ({ comments: appendNew(p.comments, [comment]) }));
    },

    async togglePin(commentId) {
      const target = get().project.comments.find((c) => c.id === commentId);
      if (!target) return;
      const pinned = !target.pinned;
      // 画面のピンは常に1件。新しく留めるときは他を外す
      const others = pinned
        ? get().project.comments.filter((c) => c.pinned && c.id !== commentId)
        : [];
      patchProject((p) => ({
        comments: p.comments.map((c) =>
          c.id === commentId ? { ...c, pinned } : pinned ? { ...c, pinned: false } : c,
        ),
      }));
      await write("ピン留めに失敗しました", async () => {
        for (const other of others) await api().pinComment(other.id, false);
        await api().pinComment(commentId, pinned);
      });
    },

    async addTopic(title) {
      const topic = await write("トピックの追加に失敗しました", () =>
        api().addTopic({ id: makeId("topic"), title, description: "", color: "#38c6e0" }),
      );
      if (topic) patchProject((p) => ({ topics: [...p.topics, topic] }));
    },

    async toggleActiveTopic(topicId) {
      const active = await write("トピックの切り替えに失敗しました", () =>
        api().toggleTopic(topicId),
      );
      if (active !== undefined) set({ activeTopicId: active });
    },

    async toggleTopicDone(topicId) {
      const done = get().completedTopicIds.includes(topicId);
      set((s) => ({
        completedTopicIds: done
          ? s.completedTopicIds.filter((id) => id !== topicId)
          : [...s.completedTopicIds, topicId],
      }));
      if (!done && get().activeTopicId === topicId) {
        const active = await write("トピックの切り替えに失敗しました", () =>
          api().setActiveTopic(null),
        );
        if (active !== undefined) set({ activeTopicId: active });
      }
    },

    async addMarker(label) {
      const count = get().project.highlights.length + 1;
      const marker = await write("マーカーの追加に失敗しました", () =>
        api().addHighlightMarker({
          id: makeId("mark"),
          timestamp_ms: 0,
          label: label || `ハイライト ${count}`,
          duration_ms: get().project.output.replay_buffer_seconds * 1000,
        }),
      );
      if (marker) {
        patchProject((p) => ({ highlights: appendNew(p.highlights, [marker]) }));
        notify("success", `マーカー「${marker.label}」を打ちました`);
      }
    },

    async exportHighlightDigest(outputDir, vertical, markerIds, includeSubtitles) {
      if (get().pending.exporting) return;
      setPending("exporting", true);
      try {
        const { exported, failed } = await api().exportHighlightDigest(outputDir, vertical, markerIds, includeSubtitles);
        const summary = `ダイジェスト書き出し　成功 ${exported.length} 件、失敗 ${failed.length} 件`;
        if (failed[0]) notify("error", `${summary}（${failed[0].reason}）`);
        else notify("success", summary);
      } catch (error) {
        notify("error", `ダイジェストを書き出せませんでした（${String(error)}）`);
      } finally {
        setPending("exporting", false);
      }
    },

    async exportClip(vertical, markerId, path, includeSubtitles, durationSecs) {
      if (get().pending.exporting) return;
      setPending("exporting", true);
      try {
        // 書き出しは長いので書き込みキューを塞がない
        const info = durationSecs === undefined
          ? await api().exportHighlightClip(path, vertical, markerId, includeSubtitles)
          : await api().exportHighlightClip(path, vertical, markerId, includeSubtitles, durationSecs);
        const subtitles = info.subtitleCount ? `（字幕 ${info.subtitleCount} 件）` : "";
        notify("success", `クリップを書き出しました: ${info.path}${subtitles}`);
      } catch (error) {
        notify("error", `クリップを書き出せません: ${String(error)}`);
      } finally {
        setPending("exporting", false);
      }
    },

    async pushSubtitle({ speaker, text, translation }) {
      if (!text.trim()) return false;
      const now = Math.round(performance.now());
      const seq = ++subtitleSeq;
      const epoch = projectEpoch;
      subtitleWrites++;
      const entry = await write("字幕の表示に失敗しました", () =>
        api().pushSubtitle({
          id: makeId("sub"),
          start_ms: now,
          end_ms: now + 4000,
          text: speaker.trim() ? `${speaker.trim()}： ${text.trim()}` : text.trim(),
          language: "ja",
          translation: translation.trim() || null,
        }),
      ).finally(() => subtitleWrites--);
      if (!entry) return false;
      patchProject((p) => ({ subtitles: appendNew(p.subtitles, [entry]) }));
      // 応答待ちの間に消去・別の表示操作が入ったら、古い表示で上書きしない
      if (seq === subtitleSeq && epoch === projectEpoch) set({ subtitle: { state: "live", entry } });
      return true;
    },

    async setSubtitleStyle(style) {
      const epoch = projectEpoch;
      const applied = await write("字幕スタイルの変更に失敗しました", () => api().setSubtitleStyle(style));
      if (applied && epoch === projectEpoch) patchProject(() => ({ subtitle_style: applied }));
    },

    async clearSubtitle() {
      // 表示の正本はエンジンの liveSubtitle。画面は先に消し、失敗したら送信前の表示へ戻す
      const seq = ++subtitleSeq;
      const epoch = projectEpoch;
      if (subtitleWrites === 0) subtitleBeforeClear = get().subtitle;
      set({ subtitle: { state: "cleared" } });
      subtitleWrites++;
      const ok = await write("字幕の消去に失敗しました", async () => {
        await api().clearSubtitle();
        return true;
      }).finally(() => {
        subtitleWrites--;
      });
      if (ok) {
        if (subtitleWrites === 0) {
          subtitleBeforeClear = null;
          liveSubtitleSkipped = false;
        }
        return;
      }
      if (seq === subtitleSeq && epoch === projectEpoch) {
        // 最後の字幕操作が失敗した。同時の消去がすべて失敗しても最初の表示へ戻す
        const fallback = subtitleBeforeClear;
        subtitleBeforeClear = null;
        if (fallback) set({ subtitle: fallback });
        if (liveSubtitleSkipped) {
          // 消去前に始めた取得の表示を捨てていたので、エンジンの表示をもう一度取り込む
          liveSubtitleSkipped = false;
          liveSubtitleMissed = true;
          set({ liveSyncPending: true });
        }
      } else if (subtitleWrites === 0) {
        subtitleBeforeClear = null;
      }
    },

    async toggleSubtitleOverlay() {
      const enabled = await write("字幕表示の切り替えに失敗しました", () =>
        api().toggleSubtitleOverlay(!get().subtitleEnabled),
      );
      if (enabled !== undefined) set({ subtitleEnabled: enabled });
    },

    setViewMode(viewMode) {
      set({ viewMode });
      sendDualCanvas((config) => ({
        ...config,
        landscape: { ...config.landscape, enabled: viewMode !== "portrait" },
        portrait: { ...config.portrait, enabled: viewMode !== "landscape" },
      }));
    },

    setAutoReframe(auto_reframe) {
      sendDualCanvas((config) => ({ ...config, auto_reframe }));
    },

    updateSmartZoom: (patch) => updateDirector("smart_zoom", patch),
    updateKeystrokeOverlay: (patch) => updateDirector("keystroke_overlay", patch),
    updatePrivacyGuard(patch) {
      updateDirector("privacy_guard", patch);
      if (patch.enabled === true) void ensurePrivacyMonitor();
    },
    updateAutoHighlight: (patch) => updateDirector("auto_highlight", patch),
    toggleTextureShare: (name = textureName()) => changeOutput("textureShare", async () => {
      if (get().output?.textureShareLive) return api().stopTextureShare();
      await api().startTextureShare(name);
    }),
    toggleVirtualCamera: (device = null) => changeOutput("virtualCamera", async () => {
      if (get().output?.virtualCameraLive) return api().stopVirtualCamera();
      const camera = device === null && api().backend === "tauri" ? await refreshCameraCapability() : null;
      // Windows and V4L2 device discovery is advisory.
      if (camera?.backend === "macOsCoreMediaIo" && !camera.available) {
        notify("info", camera.setupHint ?? "仮想カメラが見つかりません。");
        return;
      }
      try {
        await api().startVirtualCamera(device);
      } catch (error) {
        if (camera?.setupHint) throw new Error(`${camera.setupHint} ${String(error)}`);
        throw error;
      }
    }),
    async pushKeystroke(text) {
      if (!get().project.keystroke_overlay?.enabled) return;
      const value = [...text.trim()].slice(0, 64).join("");
      set({ keystroke: value ? { text: value, timestamp: Date.now() } : null });
      try {
        await api().pushKeystroke(value);
      } catch (error) {
        notify("error", `キー表示に失敗しました: ${String(error)}`);
      }
    },

    pauseRecording: () => changeOutput("recording", () => api().pauseRecording()),
    resumeRecording: () => changeOutput("recording", () => api().resumeRecording()),
    startReplayBuffer: () => changeOutput("replay", () => api().startReplayBuffer()),
    stopReplayBuffer: () => changeOutput("replay", () => api().stopReplayBuffer()),

    async saveSettings(output, dual) {
      setPending("project", true);
      try {
        await enqueue(async () => {
          const next = await api().updateOutputConfig(output);
          patchProject(() => ({ output: next }));
          if (dual) {
            const dual_canvas = await api().updateDualCanvas(dual);
            patchProject(() => ({ dual_canvas }));
          }
        });
        await get().pollOutput();
        return null;
      } catch (error) {
        return String(error);
      } finally {
        setPending("project", false);
      }
    },

    async toggleRecording() {
      // A superseding poll can leave the previous live snapshot visible after stop.
      if (get().pending.recording || (recordingStoppedManually && get().output?.recording.live)) return;
      setPending("recording", true);
      try {
        if (get().output?.recording.live) {
          const stats = await enqueue(() => api().stopRecording());
          recordingStoppedManually = true;
          const files = stats.recording_files ?? [];
          const paths = files.flatMap((file) => file.remux_path ? [file.path, file.remux_path] : [file.path]);
          const warnings = [...new Set([stats.warning, ...files.map((file) => file.warning)].filter(Boolean))];
          const saved = paths.join("、") || get().recordingPath || "録画ファイル";
          notify(
            "success",
            api().backend === "tauri"
              ? [`録画を保存しました: ${saved}`, ...warnings].join("\n")
              : `録画シミュレーションを終了しました（${stats.video_frames} フレーム）`,
          );
        } else {
          const stamp = new Date().toISOString().replace(/[-:]/g, "").replace("T", "-").slice(0, 15);
          const { record_format, record_path } = get().project.output;
          const extension = recordFormatExtension(record_format);
          const path = record_path === `recording.${extension}`
            ? `flat-stream-${stamp}.${extension}` : record_path;
          await enqueue(() => api().startRecording(path));
          recordingStoppedManually = false;
          set({ recordingPath: path });
        }
      } catch (error) {
        notify("error", `録画: ${String(error)}`);
      } finally {
        await get().pollOutput();
        setPending("recording", false);
      }
    },

    async refreshOauth() {
      const engine = api();
      if (!engine.getOauthStatus) return;
      try {
        const status = await engine.getOauthStatus();
        if (engine === api() && status.revision >= (get().oauthStatus?.revision ?? 0)) set({ oauthStatus: status });
      } catch {
        // Settings retries independently and reports a failed poll inline.
      }
    },

    async fetchStreamKeyFromAccount(targetId, platform, streamId, signal) {
      const provider = streamProvider(platform);
      const engine = api();
      const account = () => get().oauthStatus?.accounts.find((a) => a.provider === provider && a.phase === "connected");
      const linked = account();
      if (!linked || !provider || !engine.fetchOauthStreamKey) throw "OAUTH_NOT_CONNECTED";
      try {
        const { streamKey, ...choice } = await engine.fetchOauthStreamKey(provider, streamId ?? null);
        if (signal?.aborted || engine !== api() || account()?.accountId !== linked.accountId ||
            get().pending.streaming || get().output?.streamTargets?.length) throw "OAUTH_CANCELLED";
        get().setStreamSecret(targetId, streamKey);
        return choice;
      } catch (error) {
        void get().refreshOauth();
        throw streamError(error, [{ stream_key: get().streamSecrets[targetId] }]);
      }
    },

    setStreamSecret(id, key) {
      set((s) => {
        const streamSecrets = { ...s.streamSecrets, [id]: key };
        if (!key) delete streamSecrets[id];
        return { streamSecrets };
      });
    },

    async saveStreamTargets(targets) {
      try {
        await enqueue(() => persistTargets(targets));
        return null;
      } catch (error) {
        return streamError(error, targets);
      }
    },

    async startMultiStream(requests, config) {
      if (get().pending.streaming) return "配信処理中です";
      beginStreamAction();
      try {
        await enqueue(async () => {
          await persistTargets(requests);
          if (config?.fps !== undefined && !isOnAir(get().output)) {
            const output = await api().updateOutputConfig({ ...get().project.output, fps: config.fps });
            patchProject(() => ({ output }));
          }
          await api().startMultiStream(requests);
        });
        return null;
      } catch (error) {
        return streamError(error, requests);
      } finally {
        await get().pollOutput();
        setPending("streaming", false);
      }
    },

    async stopStreamTarget(id) {
      if (get().pending.streaming) return "配信処理中です";
      beginStreamAction();
      try {
        const stopped = await enqueue(() => api().stopStreamTarget(id));
        get().setStreamSecret(id, "");
        return stopped.last_error;
      } catch (error) {
        return streamError(error, [{ stream_key: get().streamSecrets[id] }]);
      } finally {
        await get().pollOutput();
        setPending("streaming", false);
      }
    },

    startStreaming: (url, config) => startSingle(url, config, false),
    startWhipStreaming: (url, config, token) => startSingle(url, config, true, token),

    async stopStreaming() {
      beginStreamAction();
      try {
        const epoch = projectEpoch;
        const streaming = await enqueue(() => api().stopStreaming());
        if (epoch !== projectEpoch) return;
        const cursor = outputRequest();
        set(({ output }) => ({
          streamSecrets: {}, streamTelemetry: resetStreamTelemetry(cursor),
          output: output && { ...output, streaming: { ...streaming, live: false }, streamTargets: [],
            singleStreamLive: false, reconnecting: false, reconnectAttempts: 0, nextRetryInMs: null,
            retryAvailable: false, streamingAdjusting: false, effectiveVideoBitrateKbps: undefined,
            streamingError: null, streamingErrorCode: null },
        }));
        await get().pollOutput();
      } catch {
        notify("error", "配信を停止できませんでした");
      } finally {
        setPending("streaming", false);
      }
    },

    async syncCompanionDeck() {
      const engine = api();
      if (!engine.getCompanionDeckStatus) return;
      const previous = get().companionStatus;
      const epoch = projectEpoch;
      try {
        const status = await engine.getCompanionDeckStatus();
        // 起動・停止コマンドの結果を古いポーリング応答で戻さない。
        if (engine !== api() || previous !== get().companionStatus) return;
        set({ companionStatus: status, companionUnavailable: false });
        if (status.revision === get().companionRevision) return;
        // キュー待ち中のローカル編集も検出する。
        const localSeq = companionSyncLocalSeq;
        await enqueue(async () => {
          if (epoch !== projectEpoch || get().companionStatus !== status) return;
          // 先行する mergeLive のコメント取り込み後を比較の基準にする。
          const before = get();
          const [remote, mode] = await Promise.all([engine.getProject(), engine.getStudioMode()]);
          const now = get();
          const local = now.project;
          if (epoch !== projectEpoch || now.companionStatus !== status || localSeq !== companionSyncLocalSeq ||
              local.audio_sources !== before.project.audio_sources || local.comments !== before.project.comments ||
              local.highlights !== before.project.highlights || local.slides !== before.project.slides ||
              now.currentSlideId !== before.currentSlideId || now.studioMode !== before.studioMode) return;

          const muted = new Map(remote.audio_sources.map(item => [item.id, item.muted]));
          const pins = new Map(remote.comments.map(item => [item.id, item.pinned]));
          const selected = mode.selectedSlideId;
          const change = selected && selected !== now.currentSlideId && local.slides.some(s => s.id === selected);
          if (change) revision++;
          set({
            companionRevision: status.revision,
            project: {
              ...local,
              audio_sources: local.audio_sources.map(item => ({ ...item, muted: muted.get(item.id) ?? item.muted })),
              comments: mergeOrdered(local.comments, remote.comments).map(item =>
                ({ ...item, pinned: pins.get(item.id) ?? item.pinned })),
              highlights: mergeOrdered(local.highlights, remote.highlights),
            },
            ...(change && { currentSlideId: selected, selectedLayerId: null, transition: null }),
            studioMode: mode,
            // The completion timer is tied to this local transition's identity.
            programTransition: mode.transitioning && mode.programSlideId === now.studioMode.programSlideId
              ? now.programTransition : null,
          });
        }, "read");
      } catch {
        // 未同期の revision を残し、次の周期で再取得する。
        if (engine === api()) set({ companionUnavailable: true });
      }
    },

    async retryStreamReconnect(targetId) {
      const epoch = projectEpoch;
      const actionEpoch = streamActionEpoch;
      await enqueue(async () => {
        if (epoch !== projectEpoch || actionEpoch !== streamActionEpoch) return;
        const cursor = outputRequest();
        const output = await (targetId === undefined ? api().retryStreamReconnect() : api().retryStreamReconnect(targetId));
        acceptOutput(cursor, output);
      });
    },

    async pollOutput() {
      try {
        const cursor = outputRequest();
        const before = get().output;
        const output = await api().getOutputStats();
        if (!acceptOutput(cursor, output)) return;
        if (api().backend === "tauri" && isCapturing(output) &&
          get().project.privacy_guard?.enabled && !get().osMonitorStatus?.running) {
          // Native output startup can restart the monitor after a manual stop.
          void get().getOsMonitorStatus();
        }
        if (output.recordingError) {
          const changed = output.recordingError !== before?.recordingError;
          if (output.recording.live) {
            if (changed) notify("info", output.recordingError);
          } else if (output.recordingInterrupted === true &&
            (!before?.recordingInterrupted || before.recording.live || changed)) {
            notify("error", `録画が中断しました: ${output.recordingError}`);
          }
        }
        for (const target of output.streamTargets ?? []) {
          if (target.last_error && target.last_error !== before?.streamTargets?.find((t) => t.id === target.id)?.last_error) {
            if (target.live || target.adjusting) notify("info", target.last_error);
            else notify("error", `「${target.name || target.id}」の配信が中断しました: ${target.last_error}`);
          }
        }
        if (output.streamingError && output.streamingError !== before?.streamingError) {
          if (output.streaming.live) notify("info", output.streamingError);
          else notify("error", `配信が中断しました: ${output.streamingError}`);
        }
        if (get().project.auto_highlight?.enabled && (isCapturing(output) || isCapturing(before))) {
          const { highlights } = await api().getProject();
          if (!isCurrentStreamOutput(cursor, { projectEpoch, outputSeq })) return;
          const current = get().project.highlights;
          if (appendNew(current, highlights) !== current) {
            patchProject((p) => ({ highlights: mergeOrdered(p.highlights, highlights) }));
          }
        }
      } catch {
        // 次の周期で再試行する
      }
    },

    async connectChat(config, linked = false) {
      if (get().pending.chat) return null;
      chatSeq++;
      setPending("chat", true);
      try {
        const chatStatus = linked
          ? await api().connectChatWithOauth!(config.platform)
          : await api().connectChat(config);
        chatSeq++;
        set({ chatStatus, chatConnecting: !chatStatus.connected && chatStatus.lastError === null });
        return null;
      } catch (error) {
        set({ chatConnecting: false });
        // 失敗しても前の接続は切れているので、実際の状態を取り直す
        await get().refreshChat();
        if (linked) {
          void get().refreshOauth();
          return oauthError(error);
        }
        return String(error);
      } finally {
        setPending("chat", false);
      }
    },

    async disconnectChat() {
      if (get().pending.chat) return;
      chatSeq++;
      setPending("chat", true);
      try {
        const chatStatus = await api().disconnectChat();
        chatSeq++;
        set({ chatStatus, chatConnecting: false });
        await mergeLive();
      } catch (error) {
        notify("error", `チャットの切断: ${String(error)}`);
      } finally {
        setPending("chat", false);
      }
    },

    async refreshChat() {
      const seq = ++chatSeq;
      try {
        const chatStatus = await api().getChatStatus();
        if (seq === chatSeq) applyChat(chatStatus);
      } catch {
        // 状態が取れなくても操作は続けられる
      }
    },

    async startWhisper(config) {
      if (get().pending.whisper) return null;
      whisperSeq++;
      setPending("whisper", true);
      try {
        const token = liveToken();
        const whisperStatus = await api().startWhisperSubtitles(config);
        whisperSeq++;
        set({ whisperStatus });
        applyLiveSubtitle(whisperStatus, token);
        return null;
      } catch (error) {
        await get().refreshWhisper();
        return String(error);
      } finally {
        setPending("whisper", false);
      }
    },

    async stopWhisper() {
      if (get().pending.whisper) return;
      whisperSeq++;
      setPending("whisper", true);
      try {
        const token = liveToken();
        const whisperStatus = await api().stopWhisperSubtitles();
        whisperSeq++;
        set({ whisperStatus });
        applyLiveSubtitle(whisperStatus, token);
        // 直前の周期以降に確定した字幕を取りこぼさない
        await mergeLive();
      } catch (error) {
        notify("error", `自動字幕の停止: ${String(error)}`);
      } finally {
        setPending("whisper", false);
      }
    },

    async refreshWhisper() {
      const seq = ++whisperSeq;
      const token = liveToken();
      try {
        const whisperStatus = await api().getWhisperStatus();
        if (seq !== whisperSeq) return;
        set({ whisperStatus });
        applyLiveSubtitle(whisperStatus, token);
      } catch {
        // 状態が取れなくても操作は続けられる
      }
    },

    async pollLive() {
      const epoch = projectEpoch;
      // 自分より前に始めた取得の応答が後から届いても、新しい状態を巻き戻さない
      const chat = ++chatSeq;
      const whisper = ++whisperSeq;
      const token = liveToken();
      // 片方の取得失敗で、もう片方の状態更新と取り込みを止めない
      const [chatResult, whisperResult] = await Promise.allSettled([
        api().getChatStatus(),
        api().getWhisperStatus(),
      ]);
      if (epoch !== projectEpoch) return;
      if (chatResult.status === "fulfilled" && chat === chatSeq) applyChat(chatResult.value);
      if (whisperResult.status === "fulfilled" && whisper === whisperSeq) {
        set({ whisperStatus: whisperResult.value });
        applyLiveSubtitle(whisperResult.value, token);
      }
      // 両方失敗したらエンジンに届いていない。取り込みは次の周期に任せる
      if (chatResult.status === "rejected" && whisperResult.status === "rejected") return;
      // 状態より後に取ることで、停止を検知した周期でも最後の分まで入る
      await mergeLive();
    },

    refreshVideoTargets: targetRefresh("videoTargets", "映像", () => api().listVideoTargets(), (videoTargets) => {
      set(({ capabilities }) => ({
        videoTargets,
        capabilities: capabilities && { ...capabilities, videoSources: videoTargets.map((t) => t.sourceSpec) },
      }));
    }),

    refreshAudioTargets: targetRefresh("targets", "音声", () => api().listAudioTargets(), (audioTargets) => {
      set({ audioTargets });
    }),

    bindAudioTarget(sourceId, target) {
      // kind が virtual のままだとエンジンは実デバイスを開かないので、対象の種類に合わせる
      get().patchAudio(
        sourceId,
        target
          ? { device_spec: target.deviceSpec, app_name: target.appName, kind: target.kind }
          : { device_spec: null, app_name: null },
      );
    },

    async addAudioSourceFromTarget(target) {
      if (target.backend === "dshow" && get().project.audio_sources.some((s) => s.device_spec === target.deviceSpec)) {
        return true;
      }
      const source = defaultAudioSource({
        id: makeId("audio"),
        name: target.name,
        kind: target.kind,
        app_name: target.appName,
        device_spec: target.deviceSpec,
      });
      const added = await write("音声ソースの追加に失敗しました", () => api().addAudioSource(source));
      if (added) patchProject((p) => ({ audio_sources: [...p.audio_sources, added] }));
      return !!added;
    },
  };
});

/** 指定バックエンドで初期状態に戻す(テスト用) */
export async function resetStudio(api: StudioApi) {
  latest.clear();
  latestMove.clear();
  updateSession++;
  projectEpoch++;
  recordingStoppedManually = false;
  const initial = initialData();
  const epoch = projectEpoch;
  useStudio.setState({ ...initial, api });
  // Queue a synchronously supplied browser project before selection and layer writes.
  const seeded = await enqueue(async () => {
    if (epoch !== projectEpoch) return true;
    const { project } = useStudio.getState();
    if (api.backend !== "browser" || project === initial.project) return false;
    await api.importProjectJson(serializeProject(project));
    return true;
  });
  if (!seeded && epoch === projectEpoch) await useStudio.getState().init();
}
