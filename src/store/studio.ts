import { create } from "zustand";
import { browserClipSink, clearClipFrames } from "../lib/clipBuffer";
import { defaultAudioSource, emptyProject } from "../lib/presets";
import {
  defaultTransform,
  initialSubtitle,
  isPrivacyLayer,
  PRIVACY_GROUP,
  sampleTransition,
  SNAP_THRESHOLD,
  sortByZ,
  type SubtitleDisplay,
} from "../lib/scene";
import { createStudioApi, type StudioApi } from "../lib/studioApi";
import type {
  AudioMeters,
  AudioSourceConfig,
  AudioSourceKind,
  DualCanvasConfig,
  Layer,
  MagicMoveTransition,
  OutputConfig,
  OutputStatus,
  PresetKind,
  Project,
  Rect,
  Slide,
  SystemCapabilities,
} from "../lib/types";

export type ViewMode = "landscape" | "portrait" | "dual";
export type SidebarTab = "inspector" | "audio" | "cockpit";
export type NewLayerType = "screen" | "camera" | "text" | "color_card" | "privacy";

export interface Toast {
  id: number;
  tone: "info" | "success" | "error";
  message: string;
  action?: { label: string; run: () => void };
}

export interface StudioState {
  api: StudioApi;
  status: "loading" | "ready" | "failed";
  loadError: string | null;
  project: Project;
  currentSlideId: string;
  selectedLayerId: string | null;
  transition: { from: Slide; startedAt: number } | null;
  viewMode: ViewMode;
  subtitle: SubtitleDisplay;
  subtitleEnabled: boolean;
  activeTopicId: string | null;
  completedTopicIds: string[];
  output: OutputStatus | null;
  recordingPath: string | null;
  capabilities: SystemCapabilities | null;
  meters: AudioMeters | null;
  tab: SidebarTab;
  toasts: Toast[];
  pending: { recording: boolean; streaming: boolean; exporting: boolean; project: boolean };

  init(): Promise<void>;
  setTab(tab: SidebarTab): void;
  notify(tone: Toast["tone"], message: string, action?: Toast["action"]): void;
  dismissToast(id: number): void;

  applyPreset(preset: PresetKind): Promise<void>;
  exportJson(): Promise<string | null>;
  importJson(json: string): Promise<string | null>;

  selectSlide(slideId: string): Promise<void>;
  addSlide(): Promise<void>;
  deleteSlide(slideId: string): Promise<void>;
  updateTransition(patch: Partial<MagicMoveTransition>): void;
  replayTransition(): Promise<void>;

  selectLayer(layerId: string | null): void;
  addLayer(type: NewLayerType): Promise<void>;
  /** onlySlideId を指定すると、その ID の層でも指定スライドだけを更新する(目隠しの全スライド同期をしない) */
  patchLayer(layerId: string, patch: (layer: Layer) => Layer, onlySlideId?: string): void;
  commitRect(layerId: string, rect: Rect, snap: boolean): Promise<void>;
  moveLayer(layerId: string, direction: 1 | -1): void;
  deleteLayer(layerId: string): Promise<void>;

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
  exportClip(vertical: boolean, markerId: string | null, path: string): Promise<void>;
  pushSubtitle(input: { speaker: string; text: string; translation: string }): Promise<boolean>;
  clearSubtitle(): Promise<void>;
  toggleSubtitleOverlay(): Promise<void>;

  setViewMode(mode: ViewMode): void;
  setAutoReframe(value: boolean): void;
  toggleRecording(): Promise<void>;
  startStreaming(url: string, config: Partial<OutputConfig>): Promise<string | null>;
  stopStreaming(): Promise<void>;
  pollOutput(): Promise<void>;
}

const PRIVACY_Z = 100000;
const I32_MAX = 2147483647;

let counter = 0;
export const makeId = (prefix: string) =>
  `${prefix}-${Date.now().toString(36)}-${(counter++).toString(36)}`;

// 書き込みは直列化して順序逆転を防ぐ。同じ key の連続更新(スライダー等)は最新値だけ送る
let chain: Promise<unknown> = Promise.resolve();
const latest = new Map<string, () => Promise<unknown>>();

function enqueue<T>(task: () => Promise<T>): Promise<T> {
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
// レイヤーごとの最新の移動(commitRect)。同じ層への新しい移動が始まったら古いスナップ応答を捨てる
let moveSeq = 0;
const latestMove = new Map<string, number>();
// 直接の移動・変形(矢印キー・インスペクタ・ドラッグ中のプレビュー等)ごとに進める。
// commitRect のスナップ応答待ち中に直接編集が入ったら、古いスナップ結果で上書きしない
let layerEditSeq = 0;

const initialData = () => ({
  status: "loading" as const,
  loadError: null,
  project: emptyProject(),
  currentSlideId: "",
  selectedLayerId: null,
  transition: null,
  viewMode: "landscape" as ViewMode,
  subtitle: { state: "slide" } as SubtitleDisplay,
  subtitleEnabled: true,
  activeTopicId: null,
  completedTopicIds: [] as string[],
  output: null,
  recordingPath: null,
  capabilities: null,
  meters: null,
  tab: "inspector" as SidebarTab,
  toasts: [] as Toast[],
  pending: { recording: false, streaming: false, exporting: false, project: false },
});

const sameValue = (a: unknown, b: unknown) => Object.is(a, b) || JSON.stringify(a) === JSON.stringify(b);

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

export const isOnAir = (output: OutputStatus | null) =>
  Boolean(output?.recording.live || output?.streaming.live);

export const useStudio = create<StudioState>()((set, get) => {
  const api = () => get().api;

  const notify: StudioState["notify"] = (tone, message, action) => {
    const id = ++counter;
    set((s) => ({ toasts: [...s.toasts.slice(-3), { id, tone, message, action }] }));
    if (tone !== "error") setTimeout(() => get().dismissToast(id), action ? 8000 : 4000);
  };

  const resync = async () => {
    try {
      const project = await api().getProject();
      set((s) => ({
        project,
        currentSlideId: project.slides.some((x) => x.id === s.currentSlideId)
          ? s.currentSlideId
          : (project.slides[0]?.id ?? ""),
      }));
    } catch (error) {
      notify("error", `状態の再取得に失敗しました: ${String(error)}`);
    }
  };

  /**
   * 失敗時は通知してエンジンの状態に巻き戻す。
   * 積んだ時の世代を捕捉し、実行直前に世代が変わっていたら(間にプロジェクト切替が入った)エンジンへ送らない。
   * 完了後に世代が変わっていた場合も結果を捨てて undefined を返す(呼び出し側は状態反映・Undo 登録をしない)
   */
  const write = <T>(label: string, task: () => Promise<T>): Promise<T | undefined> => {
    const epoch = projectEpoch;
    return enqueue(async () => {
      if (epoch !== projectEpoch) return undefined;
      try {
        const result = await task();
        return epoch === projectEpoch ? result : undefined;
      } catch (error) {
        // 旧プロジェクトの失敗で新プロジェクトを巻き戻したり通知したりしない
        if (epoch !== projectEpoch) return undefined;
        notify("error", `${label}: ${String(error)}`);
        // 後続の書き込みより先に巻き戻す
        await resync();
        return undefined;
      }
    });
  };

  /**
   * プロジェクト切替。エンジンの切替が成功した直後に(キューの中で)世代を進め、
   * 切替より前に積まれてまだ実行されていない旧プロジェクトの書き込みを write の判定で無効にする。
   * label を渡すと失敗時は write と同じく通知・巻き戻しして undefined を返し、省略時は例外をそのまま投げる
   */
  function switchProject(task: () => Promise<Project>): Promise<Project>;
  function switchProject(task: () => Promise<Project>, label: string): Promise<Project | undefined>;
  function switchProject(task: () => Promise<Project>, label?: string) {
    return enqueue(async () => {
      try {
        const project = await task();
        projectEpoch++;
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

  const coalesced = (key: string, label: string, task: () => Promise<unknown>) => {
    // 枠は世代ごとに分ける。切替前の未送信の枠に新プロジェクトの更新が合流して一緒に捨てられないようにする
    const epoch = projectEpoch;
    const slot = `${epoch}:${key}`;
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
  const keepPrivacyOnTop = () => {
    const slide = currentSlide(get());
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
      get().patchLayer(mask.id, (l) => ({ ...l, transform: { ...l.transform, z_index } }), slide.id);
    }
  };

  const loadProject = (project: Project, completed: string[] = []) => {
    clearClipFrames();
    revision++;
    projectEpoch++;
    set((s) => ({
      project,
      currentSlideId: project.slides[0]?.id ?? "",
      selectedLayerId: null,
      transition: null,
      subtitle: initialSubtitle(project),
      subtitleEnabled: true,
      activeTopicId: null,
      completedTopicIds: completed,
      viewMode: get().viewMode,
      // 旧プロジェクトの「元に戻す」(削除の復元など)は新しいプロジェクトに混入させない
      toasts: s.toasts.filter((t) => !t.action),
    }));
  };

  const setPending = (key: keyof StudioState["pending"], value: boolean) =>
    set((s) => ({ pending: { ...s.pending, [key]: value } }));

  const sendDualCanvas = (patch: (config: DualCanvasConfig) => DualCanvasConfig) => {
    const config = patch(get().project.dual_canvas);
    patchProject(() => ({ dual_canvas: config }));
    coalesced("dual", "キャンバス設定に失敗しました", () => api().updateDualCanvas(config));
  };

  return {
    api: createStudioApi({ clip: browserClipSink }),
    ...initialData(),

    async init() {
      set({ status: "loading", loadError: null });
      try {
        const project = await api().getProject();
        loadProject(project);
        // エンジン側にしかない状態(選択スライド・字幕表示・話題)を画面に合わせる
        const first = project.slides[0];
        if (first) await api().selectSlide(first.id);
        await api().toggleSubtitleOverlay(true);
        await api().setActiveTopic(null);
        const [audio_sources, output] = await Promise.all([
          api().getAudioState(),
          api().getOutputStats(),
        ]);
        patchProject(() => ({ audio_sources }));
        set({ output, status: "ready" });
      } catch (error) {
        set({ status: "failed", loadError: String(error) });
        return;
      }
      // ffmpeg の探索は時間がかかるので画面表示を待たせない
      api()
        .getSystemCapabilities()
        .then((capabilities) => set({ capabilities }))
        .catch((error) => notify("error", `環境情報の取得に失敗しました: ${String(error)}`));
    },

    setTab: (tab) => set({ tab }),
    notify,
    dismissToast: (id) => set((s) => ({ toasts: s.toasts.filter((t) => t.id !== id) })),

    async applyPreset(preset) {
      if (isOnAir(get().output)) {
        notify("error", "録画・配信を停止してからプリセットを切り替えてください");
        return;
      }
      setPending("project", true);
      const previous = await get().exportJson();
      const project = await switchProject(() => api().applyPreset(preset), "プリセットの適用に失敗しました");
      setPending("project", false);
      if (!project) return;
      loadProject(project);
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

    async importJson(json) {
      if (isOnAir(get().output)) return "録画・配信を停止してから読み込んでください";
      setPending("project", true);
      try {
        const project = await switchProject(() => api().importProjectJson(json));
        let completed: unknown;
        try {
          completed = JSON.parse(json)?.studio_ui?.completed_topic_ids;
        } catch {
          completed = undefined;
        }
        loadProject(
          project,
          Array.isArray(completed) ? completed.filter((x) => typeof x === "string") : [],
        );
        notify("success", `「${project.name}」を読み込みました`);
        return null;
      } catch (error) {
        return String(error);
      } finally {
        setPending("project", false);
      }
    },

    async selectSlide(slideId) {
      const state = get();
      if (slideId === state.currentSlideId) return;
      const target = state.project.slides.find((slide) => slide.id === slideId);
      if (!target) return;
      const from = displaySlide(state)?.slide;
      revision++;
      set({
        currentSlideId: slideId,
        transition:
          from && target.transition.duration_ms > 0
            ? { from, startedAt: performance.now() }
            : null,
        selectedLayerId: target.layers.some((l) => l.id === state.selectedLayerId)
          ? state.selectedLayerId
          : null,
      });
      await write("スライドの切り替えに失敗しました", () => api().selectSlide(slideId));
    },

    async addSlide() {
      const base = currentSlide(get());
      const count = get().project.slides.length + 1;
      const slide: Slide = base
        ? { ...structuredClone(base), id: makeId("slide"), name: `Slide ${count}` }
        : {
            id: makeId("slide"),
            name: `Slide ${count}`,
            background: "#101014",
            layers: [],
            transition: { duration_ms: 450, easing: "ease_in_out" },
          };
      const added = await write("スライドの追加に失敗しました", () => api().addSlide(slide));
      if (!added) return;
      patchProject((p) => ({ slides: [...p.slides, added] }));
      await get().selectSlide(added.id);
    },

    async deleteSlide(slideId) {
      const { slides } = get().project;
      if (slides.length <= 1) {
        notify("error", "最後の1枚は削除できません");
        return;
      }
      const index = slides.findIndex((slide) => slide.id === slideId);
      if (index < 0) return;
      if (slideId === get().currentSlideId) {
        await get().selectSlide(slides[index === 0 ? 1 : index - 1]!.id);
      }
      patchProject((p) => ({ slides: p.slides.filter((slide) => slide.id !== slideId) }));
      await write("スライドの削除に失敗しました", () => api().deleteSlide(slideId));
    },

    updateTransition(patch) {
      const slide = currentSlide(get());
      if (!slide) return;
      const transition = { ...slide.transition, ...patch };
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
      revision++;
      set({ currentSlideId: previous.id, transition: null });
      await write("遷移の再生に失敗しました", () => api().selectSlide(previous.id));
      await new Promise((resolve) => setTimeout(resolve, previous.transition.duration_ms + 30));
      if (get().currentSlideId === previous.id) await get().selectSlide(target.id);
    },

    selectLayer: (selectedLayerId) =>
      set(selectedLayerId ? { selectedLayerId, tab: "inspector" } : { selectedLayerId }),

    async addLayer(type) {
      const slide = currentSlide(get());
      if (!slide) return;
      // 既定の目隠し(PRIVACY_Z)より前面には置かない。置くと隠した内容が露出し得る
      // (それより低い z の目隠しは keepPrivacyOnTop で繰り上げる)
      const z = Math.min(
        PRIVACY_Z - 1,
        Math.max(0, ...slide.layers.filter((l) => !isPrivacyLayer(l)).map((l) => l.transform.z_index)) + 10,
      );
      const base = { id: makeId(type), group_id: null as string | null };
      const layers: Record<NewLayerType, () => Layer> = {
        screen: () => ({
          ...base,
          name: "画面キャプチャ",
          kind: { kind: "screen", source_id: "screen-0" },
          transform: defaultTransform({ x: 320, y: 180, width: 1280, height: 720, z_index: z }),
        }),
        camera: () => ({
          ...base,
          name: "カメラ",
          kind: { kind: "camera", device_id: "camera-0" },
          transform: defaultTransform({
            x: 1368,
            y: 762,
            width: 480,
            height: 270,
            corner_radius: 24,
            z_index: z,
          }),
        }),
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
      const layer = layers[type]();
      const targets = type === "privacy" ? get().project.slides.map((s) => s.id) : [slide.id];
      for (const slideId of targets) {
        patchSlide(slideId, (s) => ({ ...s, layers: [...s.layers, layer] }));
      }
      // 追加した層の z が既存の目隠し以上なら目隠しを繰り上げる
      if (type !== "privacy") keepPrivacyOnTop();
      set({ selectedLayerId: layer.id, tab: "inspector" });
      await write("レイヤーの追加に失敗しました", async () => {
        for (const slideId of targets) await api().addLayer(slideId, layer);
      });
    },

    patchLayer(layerId, patch, onlySlideId) {
      const slide = onlySlideId
        ? get().project.slides.find((s) => s.id === onlySlideId)
        : currentSlide(get());
      const current = slide?.layers.find((layer) => layer.id === layerId);
      if (!current || !slide) return;
      const next = patch(current);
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
        coalesced(`layer:${slideId}:${layerId}`, "レイヤーの更新に失敗しました", () =>
          api().updateLayer(slideId, layer),
        );
      }
    },

    async commitRect(layerId, rect, snap) {
      // 開始時のスライドと世代を捕捉し、スナップ応答の到着時に変わっていたら捨てる
      // (切替後のスライドや、同じ層への新しい移動を古い応答で上書きしない)
      const slideId = get().currentSlideId;
      const startRevision = revision;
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
        get().currentSlideId !== slideId ||
        latestMove.get(key) !== seq ||
        // スナップ応答待ち中に直接の移動・変形が入った(その値を優先する)
        layerEditSeq !== startEdit;
      if (latestMove.get(key) === seq) latestMove.delete(key);
      if (stale) return;
      get().patchLayer(layerId, (l) => ({ ...l, transform: { ...l.transform, ...target } }));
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
      let z = 0;
      for (const layer of ordered) {
        if (isPrivacyLayer(layer)) continue;
        const z_index = z;
        z += 10;
        if (layer.transform.z_index !== z_index) {
          get().patchLayer(layer.id, (l) => ({ ...l, transform: { ...l.transform, z_index } }), slide.id);
        }
      }
      keepPrivacyOnTop();
    },

    async deleteLayer(layerId) {
      const slide = currentSlide(get());
      const layer = findLayer(layerId);
      if (!slide || !layer) return;
      const targets = isPrivacyLayer(layer) ? privacySlidesWith(layerId).map((s) => s.id) : [slide.id];
      // 元に戻す時は各スライド自身の層を戻す(現在のスライドの座標で他スライドを上書きしない)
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
        "レイヤーの削除に失敗しました",
        async () => {
          for (const slideId of targets) await api().deleteLayer(slideId, layerId);
        },
        `「${layer.name}」を削除しました`,
        () => {
          const alive = targets.filter((id) => get().project.slides.some((s) => s.id === id));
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

    patchAudio(sourceId, patch) {
      const current = get().project.audio_sources.find((s) => s.id === sourceId);
      if (!current) return;
      const next = { ...current, ...patch };
      patchProject((p) => ({
        audio_sources: p.audio_sources.map((s) => (s.id === sourceId ? next : s)),
      }));
      coalesced(`audio:${sourceId}`, "音声設定の更新に失敗しました", () =>
        api().updateAudioSource(next),
      );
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
      if (comment) patchProject((p) => ({ comments: [...p.comments, comment] }));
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
      if (comment) patchProject((p) => ({ comments: [...p.comments, comment] }));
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
          duration_ms: 15000,
        }),
      );
      if (marker) {
        patchProject((p) => ({ highlights: [...p.highlights, marker] }));
        notify("success", `マーカー「${marker.label}」を打ちました`);
      }
    },

    async exportClip(vertical, markerId, path) {
      if (get().pending.exporting) return;
      setPending("exporting", true);
      try {
        // 書き出しは長いので書き込みキューを塞がない
        const info = await api().exportHighlightClip(path, vertical, markerId);
        notify("success", `クリップを書き出しました: ${info.path}`);
      } catch (error) {
        notify("error", `クリップを書き出せません: ${String(error)}`);
      } finally {
        setPending("exporting", false);
      }
    },

    async pushSubtitle({ speaker, text, translation }) {
      if (!text.trim()) return false;
      const now = Math.round(performance.now());
      const entry = await write("字幕の表示に失敗しました", () =>
        api().pushSubtitle({
          id: makeId("sub"),
          start_ms: now,
          end_ms: now + 4000,
          text: speaker.trim() ? `${speaker.trim()}： ${text.trim()}` : text.trim(),
          language: "ja",
          translation: translation.trim() || null,
        }),
      );
      if (!entry) return false;
      patchProject((p) => ({ subtitles: [...p.subtitles, entry] }));
      set({ subtitle: { state: "live", entry } });
      return true;
    },

    async clearSubtitle() {
      set({ subtitle: { state: "cleared" } });
      await write("字幕の消去に失敗しました", () => api().clearSubtitle());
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

    async toggleRecording() {
      if (get().pending.recording) return;
      setPending("recording", true);
      try {
        if (get().output?.recording.live) {
          const stats = await enqueue(() => api().stopRecording());
          notify(
            "success",
            api().backend === "tauri"
              ? `録画を保存しました: ${get().recordingPath ?? "録画ファイル"}`
              : `録画シミュレーションを終了しました（${stats.video_frames} フレーム）`,
          );
        } else {
          const stamp = new Date().toISOString().replace(/[-:]/g, "").replace("T", "-").slice(0, 15);
          const path = `flat-stream-${stamp}.mp4`;
          await enqueue(() => api().startRecording(path));
          set({ recordingPath: path });
        }
      } catch (error) {
        notify("error", `録画: ${String(error)}`);
      } finally {
        await get().pollOutput();
        setPending("recording", false);
      }
    },

    async startStreaming(url, config) {
      setPending("streaming", true);
      try {
        if (!isOnAir(get().output)) {
          // ストリームキーは保存対象の設定に入れない(JSON 書き出しで漏れるため)
          const next = await enqueue(() =>
            api().updateOutputConfig({ ...get().project.output, ...config }),
          );
          patchProject(() => ({ output: next }));
        }
        await enqueue(() => api().startStreaming(url));
        return null;
      } catch (error) {
        return String(error);
      } finally {
        await get().pollOutput();
        setPending("streaming", false);
      }
    },

    async stopStreaming() {
      setPending("streaming", true);
      try {
        await enqueue(() => api().stopStreaming());
      } catch (error) {
        notify("error", `配信の停止: ${String(error)}`);
      } finally {
        await get().pollOutput();
        setPending("streaming", false);
      }
    },

    async pollOutput() {
      try {
        const before = get().output;
        const output = await api().getOutputStats();
        set({ output });
        if (output.recordingError && output.recordingError !== before?.recordingError) {
          notify("error", `録画が中断しました: ${output.recordingError}`);
        }
        if (output.streamingError && output.streamingError !== before?.streamingError) {
          notify("error", `配信が中断しました: ${output.streamingError}`);
        }
      } catch {
        // 次の周期で再試行する
      }
    },
  };
});

/** 指定バックエンドで初期状態に戻す(テスト用) */
export async function resetStudio(api: StudioApi) {
  await chain;
  latest.clear();
  latestMove.clear();
  useStudio.setState({ ...initialData(), api });
  await useStudio.getState().init();
}
