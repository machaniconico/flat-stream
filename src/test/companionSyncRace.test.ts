import { expect, it, vi } from "vitest";
import { createBrowserApi } from "../lib/browserEngine";
import { flushWrites, resetStudio, useStudio } from "../store/studio";

const state = useStudio.getState;

async function setup(getRevision = () => 1, statusDelay = 0) {
  const engine = createBrowserApi();
  await engine.applyPreset("game_stream");
  const selectSlide = vi.fn(engine.selectSlide);
  await resetStudio({
    ...engine,
    selectSlide,
    getCompanionDeckStatus: async () => {
      if (statusDelay) await new Promise((resolve) => setTimeout(resolve, statusDelay));
      return {
        running: true,
        port: 4466,
        address: "127.0.0.1:4466",
        allowLan: false,
        allowOutputControl: false,
        clientActive: false,
        revision: getRevision(),
        lastRecordingPath: null,
        lastError: null,
      };
    },
  });
  async function queueSync(local: string, remote?: string) {
    let release!: () => void;
    const gate = new Promise<void>((resolve) => { release = resolve; });
    selectSlide.mockImplementationOnce(async (id) => {
      await gate;
      const selected = await engine.selectSlide(id);
      // 先行書き込みの直後にスマホから選択を変更する。
      if (remote) await engine.selectSlide(remote);
      return selected;
    });
    const pending = state().selectSlide(local);
    const sync = state().syncCompanionDeck();
    // status 取得の継続を先に実行し、先行する selectSlide の後に同期を積む。
    await Promise.resolve();
    return async () => {
      release();
      await Promise.all([pending, sync, flushWrites()]);
    };
  }
  return { engine, queueSync };
}

it.each(["スライド切替", "ミュート変更", "ABA 切替"])("再同期のキュー待ち中の%sを保持し、次回再取得する", async (edit) => {
  const { engine, queueSync } = await setup();
  const first = state().currentSlideId;
  await state().addSlide();
  const second = state().currentSlideId;
  const source = state().project.audio_sources[0]!;
  const mute = edit === "ミュート変更";
  const aba = edit === "ABA 切替";
  if (aba) await state().addSlide();
  const third = state().currentSlideId;

  const finish = await queueSync(first, aba ? third : undefined);
  if (mute) state().patchAudio(source.id, { muted: !source.muted });
  else {
    void state().selectSlide(second);
    if (aba) void state().selectSlide(first);
  }
  await finish();

  expect(state().currentSlideId).toBe(mute || aba ? first : second);
  expect(state().project.audio_sources[0]!.muted).toBe(mute ? !source.muted : source.muted);
  expect(state().companionRevision).toBe(0);
  await state().syncCompanionDeck();
  expect(state().companionRevision).toBe(1);
  expect(state().currentSlideId).toBe((await engine.getStudioMode()).selectedSlideId);
  expect(state().project.audio_sources[0]!.muted).toBe((await engine.getProject()).audio_sources[0]!.muted);
});

it("再同期待ち中の undo → redo で選択と配列参照が元に戻っても同期を破棄する", async () => {
  const { engine, queueSync } = await setup();
  const first = state().currentSlideId;
  const second = state().project.slides[1]!.id;
  await state().renameSlide(first, "変更後");
  const slides = state().project.slides;
  const finish = await queueSync(second, first);
  const undo = state().undo();
  expect(state().currentSlideId).toBe(first);
  const redo = state().redo();
  expect(state().project.slides).toBe(slides);
  await Promise.all([finish(), undo, redo]);

  expect(state().companionRevision).toBe(0);
  expect(state().currentSlideId).toBe(second);
  expect((await engine.getStudioMode()).selectedSlideId).toBe(second);
});

it("再同期待ち中の replayTransition 連打で選択が元に戻っても同期を破棄する", async () => {
  const { engine, queueSync } = await setup();
  const first = state().currentSlideId;
  const second = state().project.slides[1]!.id;
  vi.useFakeTimers();
  try {
    const finish = await queueSync(second, first);
    const replay = state().replayTransition();
    expect(state().currentSlideId).toBe(first);
    const again = state().replayTransition();
    expect(state().currentSlideId).toBe(second);
    await finish();
    expect(state().companionRevision).toBe(0);
    expect(state().currentSlideId).toBe((await engine.getStudioMode()).selectedSlideId);
    await vi.runAllTimersAsync();
    await Promise.all([replay, again]);
    expect(state().currentSlideId).toBe((await engine.getStudioMode()).selectedSlideId);
  } finally {
    vi.useRealTimers();
  }
});

it.each([
  { first: "同期", next: "mergeLive", statusDelay: 0 },
  { first: "mergeLive", next: "同期", statusDelay: 5 },
])("$first の getProject 待ち中に毎回 $next が積まれても revision の更新とチャット取り込みを両立する", async ({ statusDelay }) => {
  let revision = 0;
  const { engine } = await setup(() => revision, statusDelay);
  const getProject = vi.spyOn(state().api, "getProject");
  const getChatStatus = vi.spyOn(state().api, "getChatStatus");
  vi.useFakeTimers();
  try {
    for (revision = 1; revision <= 3; revision++) {
      const id = `live-${revision}`;
      // 先行する読み取りだけを遅らせ、後続の読み取りをキューで待たせる。
      getProject.mockImplementationOnce(async () => {
        const snapshot = await engine.getProject();
        await new Promise((resolve) => setTimeout(resolve, 10));
        return snapshot;
      });
      getChatStatus.mockImplementationOnce(async () => {
        await new Promise((resolve) => setTimeout(resolve, 1));
        await engine.addComment({ id, platform: "twitch", author: "viewer", message: id, timestamp_ms: 0, pinned: false });
        return engine.getChatStatus();
      });

      const cycle = Promise.all([state().pollLive(), state().syncCompanionDeck()]);
      await vi.runAllTimersAsync();
      await cycle;
      expect(state().companionRevision).toBe(revision);
      expect(state().project.comments.some((comment) => comment.id === id)).toBe(true);
    }
  } finally {
    vi.useRealTimers();
    getProject.mockRestore();
    getChatStatus.mockRestore();
  }
});
