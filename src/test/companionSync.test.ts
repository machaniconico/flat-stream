// F3 Companion Deck デスクトップ再同期の独立受け入れテスト(SPEC §8.7 種別 S)。
import { beforeEach, describe, expect, it, vi } from "vitest";
import { createBrowserApi } from "../lib/browserEngine";
import type { Project, StudioModeState } from "../lib/types";
import { flushWrites, resetStudio, useStudio } from "../store/studio";

// 読み取り済み revision がテスト間で残っても衝突しないよう、単調増加させる。
let revision = 100;

const state = () => useStudio.getState();
const sync = () => state().syncCompanionDeck();

async function setup({ studioMode = false } = {}) {
  const base = createBrowserApi();
  const remote: { project: Project | null; mode: StudioModeState | null; running: boolean; revision: number } = {
    project: null,
    mode: null,
    running: true,
    revision: ++revision,
  };
  const spy = (name: string) => vi.fn((...args: unknown[]) => (base as any)[name](...args));
  const writes = {
    selectSlide: spy("selectSlide"),
    updateAudioSource: spy("updateAudioSource"),
    pinComment: spy("pinComment"),
    addHighlightMarker: spy("addHighlightMarker"),
    addComment: spy("addComment"),
    replaceSlides: spy("replaceSlides"),
  };
  const getProject = vi.fn(
    async (): Promise<Project> => (remote.project ? structuredClone(remote.project) : base.getProject()),
  );
  const getStudioMode = vi.fn(
    async (): Promise<StudioModeState> => (remote.mode ? structuredClone(remote.mode) : (base as any).getStudioMode()),
  );
  const getCompanionDeckStatus = vi.fn(async () => ({
    running: remote.running,
    port: remote.running ? 4466 : null,
    address: remote.running ? "127.0.0.1:4466" : null,
    allowLan: false,
    allowOutputControl: false,
    clientActive: false,
    revision: remote.revision,
    lastRecordingPath: null,
    lastError: null,
  }));
  const api = {
    ...base,
    ...writes,
    backend: "tauri" as const,
    getProject,
    getStudioMode,
    getCompanionDeckStatus,
  };

  await resetStudio(api as unknown as Parameters<typeof resetStudio>[0]);
  const first = state().currentSlideId;
  await state().addSlide();
  await flushWrites();
  const second = state().project.slides.find((slide) => slide.id !== first)!.id;
  await state().selectSlide(first);
  await state().addComment("視聴者", "既知のコメント");
  if (studioMode) await state().toggleStudioMode();
  await flushWrites();

  remote.project = structuredClone(state().project);
  remote.mode = {
    ...structuredClone(state().studioMode),
    enabled: studioMode,
    selectedSlideId: first,
  };
  await sync();
  await flushWrites();
  getProject.mockClear();
  for (const write of Object.values(writes)) write.mockClear();

  const source = state().project.audio_sources[0]!.id;
  const known = state().project.comments[0]!.id;

  return {
    remote,
    writes,
    getProject,
    getCompanionDeckStatus,
    first,
    second,
    source,
    known,
    /** スマホからの操作をエンジン側へ反映し、revision を進める。 */
    phone() {
      const project = remote.project!;
      project.audio_sources.find((item) => item.id === source)!.muted = true;
      project.comments.find((item) => item.id === known)!.pinned = true;
      project.comments.push({
        id: "remote-comment",
        author: "遠隔",
        message: "スマホ側で増えた",
        platform: "youtube",
        timestamp_ms: 1,
        pinned: false,
      });
      project.highlights.push({ id: "deck-1-1", timestamp_ms: 10, label: "スマホのマーカー", duration_ms: 30_000 });
      remote.mode = { ...remote.mode!, selectedSlideId: second };
      remote.revision = ++revision;
    },
    /** 次の getProject を手動で解放できるようにする。 */
    gate() {
      let release!: () => void;
      const blocked = new Promise<void>((resolve) => {
        release = resolve;
      });
      const snapshot = structuredClone(remote.project!);
      getProject.mockImplementationOnce(async () => {
        await blocked;
        return snapshot;
      });
      return release;
    },
  };
}

const audioOf = (id: string) => state().project.audio_sources.find((item) => item.id === id)!;
const commentOf = (id: string) => state().project.comments.find((item) => item.id === id);
const markerOf = (id: string) => state().project.highlights.find((item) => item.id === id);

beforeEach(() => {
  localStorage.clear();
  sessionStorage.clear();
});

describe("F3 Companion Deck 再同期", () => {
  it("revision が同じならプロジェクトを取得しない", async () => {
    const t = await setup();
    const before = state().project;
    await sync();
    await sync();
    await sync();
    await flushWrites();
    expect(t.getCompanionDeckStatus).toHaveBeenCalled();
    expect(t.getProject).toHaveBeenCalledTimes(0);
    expect(state().project).toEqual(before);
  });

  it("スマホの変更を画面へ反映しエコーしない", async () => {
    const t = await setup();
    t.phone();
    await sync();
    await flushWrites();
    expect(t.getProject).toHaveBeenCalledTimes(1);
    expect(state().currentSlideId).toBe(t.second);
    expect(audioOf(t.source).muted).toBe(true);
    expect(commentOf(t.known)?.pinned).toBe(true);
    expect(commentOf("remote-comment")?.message).toBe("スマホ側で増えた");
    expect(markerOf("deck-1-1")?.label).toBe("スマホのマーカー");
    for (const [name, write] of Object.entries(t.writes)) expect(write, name).toHaveBeenCalledTimes(0);

    const studio = await setup({ studioMode: true });
    studio.remote.mode = {
      ...studio.remote.mode!,
      enabled: true,
      selectedSlideId: studio.second,
      programSlideId: studio.second,
      programSlide: studio.remote.project!.slides.find((slide) => slide.id === studio.second)!,
    };
    studio.remote.revision = ++revision;
    await sync();
    await flushWrites();
    expect(state().studioMode.programSlideId).toBe(studio.second);
    for (const [name, write] of Object.entries(studio.writes)) expect(write, name).toHaveBeenCalledTimes(0);
  });

  it("同期後のデスクトップ編集がスマホの変更を戻さない", async () => {
    const t = await setup();
    t.phone();
    await sync();
    await flushWrites();
    state().patchAudio(t.source, { gain_db: -6 });
    await vi.waitFor(() => expect(t.writes.updateAudioSource).toHaveBeenCalled(), { timeout: 3000 });
    await flushWrites();
    expect(t.writes.updateAudioSource.mock.lastCall?.[0]).toMatchObject({ id: t.source, gain_db: -6, muted: true });
  });

  it("未送信のローカル編集を失わない", async () => {
    const t = await setup();
    // リモート側のスナップショットには、以下のローカル編集が入っていない。
    state().patchAudio(t.source, { gain_db: -9 });
    await state().renameSlide(t.first, "ローカルで改名");
    await flushWrites();
    t.phone();
    await sync();
    await flushWrites();
    expect(audioOf(t.source).gain_db).toBe(-9);
    expect(audioOf(t.source).muted).toBe(true);
    expect(state().project.slides.find((slide) => slide.id === t.first)?.name).toBe("ローカルで改名");

    // 取得中に対象配列が変わった場合は結果を捨て、次回やり直す。
    const again = await setup();
    again.phone();
    const release = again.gate();
    const running = sync();
    await vi.waitFor(() => expect(again.getProject).toHaveBeenCalledTimes(1));
    state().patchAudio(again.source, { gain_db: -12 });
    release();
    await running;
    await flushWrites();
    expect(audioOf(again.source).gain_db).toBe(-12);
    await sync();
    await flushWrites();
    expect(again.getProject).toHaveBeenCalledTimes(2);
    expect(audioOf(again.source).gain_db).toBe(-12);
  });

  it("同期中のプロジェクト切替では結果を破棄する", async () => {
    const t = await setup();
    const other = structuredClone(state().project);
    other.name = "別プロジェクト";
    other.comments = [];
    other.highlights = [];
    t.phone();
    const release = t.gate();
    const running = sync();
    await vi.waitFor(() => expect(t.getProject).toHaveBeenCalledTimes(1));
    const imported = state().importJson(JSON.stringify(other));
    release();
    await running;
    await imported;
    await flushWrites();
    expect(state().project.name).toBe("別プロジェクト");
    expect(markerOf("deck-1-1")).toBeUndefined();
    expect(commentOf("remote-comment")).toBeUndefined();
    expect(state().project.audio_sources.every((item) => !item.muted)).toBe(true);
  });

  it("同期失敗時は次回に再試行する", async () => {
    const t = await setup();
    t.phone();
    t.getProject.mockRejectedValueOnce(new Error("temporary"));
    await sync().catch(() => undefined);
    await flushWrites();
    expect(t.getProject).toHaveBeenCalledTimes(1);
    expect(markerOf("deck-1-1")).toBeUndefined();
    expect(audioOf(t.source).muted).toBe(false);

    await sync();
    await flushWrites();
    expect(t.getProject).toHaveBeenCalledTimes(2);
    expect(markerOf("deck-1-1")).toBeDefined();
    expect(audioOf(t.source).muted).toBe(true);

    await sync();
    await flushWrites();
    expect(t.getProject).toHaveBeenCalledTimes(2);
  });

  it("停止直前の変更も取り込む", async () => {
    const t = await setup();
    t.phone();
    t.remote.running = false;
    await sync();
    await flushWrites();
    expect(t.getProject).toHaveBeenCalledTimes(1);
    expect(markerOf("deck-1-1")).toBeDefined();
    expect(audioOf(t.source).muted).toBe(true);
    await sync();
    await sync();
    await flushWrites();
    expect(t.getProject).toHaveBeenCalledTimes(1);
  });
});

it("preserves a local Fade swap across a Companion revision during the transition", async () => {
  vi.useFakeTimers();
  try {
    const { remote, first, second } = await setup({ studioMode: true });
    await state().selectSlide(second);
    await state().transitionToProgram({ kind: "fade", duration_ms: 300, swap: true });
    remote.mode = null; // Read the actual browser engine's in-progress transition.
    remote.revision++;
    await sync();
    expect(state().companionRevision).toBe(remote.revision);
    expect(state().studioMode.transitioning).toBe(true);
    expect(state().currentSlideId).toBe(second);
    await vi.advanceTimersByTimeAsync(300);
    await flushWrites();
    expect(state().currentSlideId).toBe(first);
    expect(state().studioMode).toMatchObject({ selectedSlideId: first, programSlideId: second, transitioning: false });
  } finally {
    vi.useRealTimers();
  }
});
