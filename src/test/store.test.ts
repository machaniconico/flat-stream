import { beforeEach, describe, expect, it, vi } from "vitest";
import { createBrowserApi } from "../lib/browserEngine";
import {
  blurWorkArea,
  composeProgram,
  drawOverlays,
  drawOverlaysOnRendered,
  MAX_BLUR_RADIUS,
  outputBlurRadius,
  viewTransform,
} from "../lib/compositor";
import {
  canvasMapping,
  colorAlpha,
  compareDrawOrder,
  COORD_LIMIT,
  defaultTransform,
  filterDefaults,
  ease,
  interpolateSlides,
  privacyPriority,
  resolveOverlays,
  sampleTransition,
  studioStatus,
  QUICK_FADE,
  sanitizeTransform,
  sortByZ,
} from "../lib/scene";
import { parseProject } from "../lib/projectJson";
import type { ChatStatus, Layer, WhisperConfig } from "../lib/types";
import type { StudioApi } from "../lib/studioApi";
import { displaySlide, programSlide, flushWrites, needsLivePolling, resetStudio, useStudio } from "../store/studio";

let api: StudioApi;
const state = () => useStudio.getState();
const engine = () => api.getProject();

async function useGameStream() {
  await api.applyPreset("game_stream");
  await resetStudio(api);
}

beforeEach(async () => {
  api = createBrowserApi();
  await resetStudio(api);
});

describe("ストア", () => {
  it("プリセットを切り替え、元に戻せる", async () => {
    await state().addTopic("今日の話");
    await state().applyPreset("tech_presentation");
    expect(state().project.name).toBe("Tech Presentation");
    expect(state().currentSlideId).toBe("tech-intro");

    state().toasts.find((t) => t.action)!.action!.run();
    await vi.waitFor(() => expect(state().project.name).toBe("Flat Stream"));
    expect(state().project.topics.map((t) => t.title)).toEqual(["今日の話"]);
  });

  it("録画中はプリセットを切り替えない", async () => {
    await state().toggleRecording();
    await state().applyPreset("talk_camera");
    expect(state().project.name).toBe("Flat Stream");
    expect(state().toasts.at(-1)).toMatchObject({ tone: "error" });
    await state().toggleRecording();
    expect(state().output?.recording.live).toBe(false);
  });

  it("3 バスの切替がエンジンに反映され、連続操作は最新値が残る", async () => {
    state().patchAudio("mic", { buses: { monitor: false, stream: true, record: true } });
    for (const gain_db of [-3, -9, -14.5]) state().patchAudio("mic", { gain_db });
    state().patchAudio("mic", { dsp_preset: "music" });
    await flushWrites();
    expect((await engine()).audio_sources[0]).toMatchObject({
      gain_db: -14.5,
      dsp_preset: "music",
      buses: { monitor: false, stream: true, record: true },
    });
  });

  it("音声ソースの追加・削除・復元", async () => {
    await state().addAudio("BGM", "virtual");
    const id = state().project.audio_sources.at(-1)!.id;
    await state().removeAudio(id);
    expect((await engine()).audio_sources.map((s) => s.name)).not.toContain("BGM");
    state().toasts.at(-1)!.action!.run();
    await flushWrites();
    expect((await engine()).audio_sources.map((s) => s.name)).toContain("BGM");
  });

  it("ピン留めは常に 1 件", async () => {
    await state().simulateComment();
    const id = state().project.comments.at(-1)!.id;
    await state().togglePin(id);
    const pinned = (await engine()).comments.filter((c) => c.pinned);
    expect(pinned.map((c) => c.id)).toEqual([id]);
    await state().togglePin(id);
    expect((await engine()).comments.filter((c) => c.pinned)).toHaveLength(0);
  });

  it("字幕の送出・消去・表示切替", async () => {
    expect(await state().pushSubtitle({ speaker: "", text: "   ", translation: "" })).toBe(false);
    await state().pushSubtitle({ speaker: "MC", text: "始めます", translation: "Let's start" });
    expect(state().subtitle).toMatchObject({
      state: "live",
      entry: { text: "MC： 始めます", translation: "Let's start" },
    });
    await state().clearSubtitle();
    expect(state().subtitle.state).toBe("cleared");
    await state().toggleSubtitleOverlay();
    expect(state().subtitleEnabled).toBe(false);
  });

  it("スライド切替は Magic Move で補間する", async () => {
    await useGameStream();
    const camera = () => displaySlide(state(), now)!.slide.layers.find((l) => l.id === "camera")!;
    let now = 1000;
    vi.spyOn(performance, "now").mockReturnValue(now);
    await state().selectSlide("game-focus");
    // 開始直後は遷移元の位置
    expect(displaySlide(state(), now)!.interpolating).toBe(true);
    expect(camera().transform.x).toBe(1440);
    now = 1050;
    expect(displaySlide(state(), now)!.interpolating).toBe(true);
    expect(camera().transform.x).toBeGreaterThan(640);
    expect(camera().transform.x).toBeLessThan(1440);
    now = 1500;
    expect(displaySlide(state(), now)!.interpolating).toBe(false);
    expect(camera().transform.x).toBe(640);
  });

  it("遷移設定と、スライドの追加・削除", async () => {
    state().updateTransition({ easing: "linear", duration_ms: 800 });
    await state().addSlide();
    expect(state().project.slides).toHaveLength(4);
    const added = state().currentSlideId;
    await state().deleteSlide(added);
    await flushWrites();
    const saved = await engine();
    expect(saved.slides).toHaveLength(3);
    expect(saved.slides[0]!.transition).toEqual({ easing: "linear", duration_ms: 800 });
    for (const slide of saved.slides) await state().deleteSlide(slide.id);
    expect(state().project.slides).toHaveLength(1);
  });

  it("目隠しは全スライドに同じ位置で置かれ、最前面を保つ", async () => {
    await state().addLayer("privacy");
    const id = state().selectedLayerId!;
    state().patchLayer(id, (l) => ({ ...l, transform: { ...l.transform, x: 10 } }));
    await state().addLayer("text");
    const textId = state().selectedLayerId!;
    state().moveLayer(textId, 1);
    await flushWrites();
    const saved = await engine();
    for (const slide of saved.slides) {
      const mask = slide.layers.find((l) => l.id === id)!;
      expect(mask.transform).toMatchObject({ x: 10, opacity: 1, blur_radius: 0 });
      expect(Math.max(...slide.layers.map((l) => l.transform.z_index))).toBe(mask.transform.z_index);
    }
    await state().addLayer("screen");
    const screenZ = state().project.slides[0]!.layers.at(-1)!.transform.z_index;
    expect(screenZ).toBeLessThan(100000);
    await state().deleteLayer(id);
    expect((await engine()).slides.flatMap((s) => s.layers).some((l) => l.id === id)).toBe(false);
  });

  it("同一 ID の目隠しが別スライドにあっても、画面追加は現在のスライドの層だけを更新する", async () => {
    if (state().project.slides.length < 2) await state().addSlide();
    const [a, b] = state().project.slides;
    await state().selectSlide(a!.id);
    // 目隠しは全スライドに同じ ID で置かれる。スライドごとに x を変えて z は同じ 2 にする(スライド指定の更新)
    await state().addLayer("privacy");
    const id = state().selectedLayerId!;
    const place = (slideId: string, x: number) =>
      state().patchLayer(id, (l) => ({ ...l, transform: { ...l.transform, x, z_index: 2 } }), slideId);
    place(a!.id, 0);
    place(b!.id, 800);
    await flushWrites();
    const layersOf = (project: { slides: { id: string; layers: Layer[] }[] }, slideId: string) =>
      project.slides.find((s) => s.id === slideId)!.layers;
    expect(layersOf(state().project, a!.id).find((l) => l.id === id)!.transform).toMatchObject({ x: 0, z_index: 2 });
    const before = structuredClone(layersOf(state().project, b!.id));
    expect(before.find((l) => l.id === id)!.transform).toMatchObject({ x: 800, z_index: 2 });

    await state().addLayer("screen");
    await flushWrites();
    // スライド B は座標・z を含め全プロパティ不変(ストアとエンジンの両方)
    expect(layersOf(state().project, b!.id)).toEqual(before);
    expect(layersOf(await engine(), b!.id)).toEqual(before);
    // スライド A の目隠しは画面より前面へ繰り上がり、x は A のまま
    const slideA = layersOf(state().project, a!.id);
    const maskA = slideA.find((l) => l.id === id)!;
    const screenA = slideA.find((l) => l.id === state().selectedLayerId)!;
    expect(maskA.transform.x).toBe(0);
    expect(maskA.transform.z_index).toBeGreaterThan(screenA.transform.z_index);
  });

  describe("同一 ID の目隠しがスライドごとに別座標(A x=1320 / B x=50)", () => {
    const layersOf = (project: { slides: { id: string; layers: Layer[] }[] }, slideId: string) =>
      project.slides.find((s) => s.id === slideId)!.layers;
    /** A と B に同じ ID の目隠しを別の x で置き、A を選択した状態にする */
    const twoMasks = async () => {
      if (state().project.slides.length < 2) await state().addSlide();
      const [a, b] = state().project.slides;
      await state().selectSlide(a!.id);
      await state().addLayer("privacy");
      const id = state().selectedLayerId!;
      state().patchLayer(id, (l) => ({ ...l, transform: { ...l.transform, x: 1320 } }), a!.id);
      state().patchLayer(id, (l) => ({ ...l, transform: { ...l.transform, x: 50 } }), b!.id);
      await flushWrites();
      return { a: a!.id, b: b!.id, id };
    };
    /** ストアとエンジンの両方で各スライドの目隠しを返す */
    const masks = async (id: string, a: string, b: string) => {
      const saved = await engine();
      return [state().project, saved].map((project) => ({
        a: layersOf(project, a).find((l) => l.id === id)!,
        b: layersOf(project, b).find((l) => l.id === id)!,
      }));
    };

    it("A でロックを切り替えても B の x は 50 のまま(ロックは同期)", async () => {
      const { a, b, id } = await twoMasks();
      // LayerPanel と同じ、スライド指定なしの更新
      state().patchLayer(id, (l) => ({ ...l, transform: { ...l.transform, locked: !l.transform.locked } }));
      await flushWrites();
      for (const m of await masks(id, a, b)) {
        expect(m.a.transform).toMatchObject({ x: 1320, locked: true });
        expect(m.b.transform).toMatchObject({ x: 50, locked: true });
      }
    });

    it("A で表示を切り替えても B の x は 50 のまま(表示は同期)", async () => {
      const { a, b, id } = await twoMasks();
      state().patchLayer(id, (l) => ({ ...l, transform: { ...l.transform, visible: !l.transform.visible } }));
      await flushWrites();
      for (const m of await masks(id, a, b)) {
        expect(m.a.transform).toMatchObject({ x: 1320, visible: false });
        expect(m.b.transform).toMatchObject({ x: 50, visible: false });
      }
    });

    it("A で色・名前を変えても B の x は 50 のまま(変えた項目だけ同期)", async () => {
      const { a, b, id } = await twoMasks();
      state().patchLayer(id, (l) => ({ ...l, name: "顔隠し", kind: { kind: "color_card", color: "#000000" } }));
      state().patchLayer(id, (l) => ({ ...l, transform: { ...l.transform, y: 300 } }));
      await flushWrites();
      for (const m of await masks(id, a, b)) {
        expect(m.a).toMatchObject({ name: "顔隠し", kind: { color: "#000000" }, transform: { x: 1320, y: 300 } });
        expect(m.b).toMatchObject({ name: "顔隠し", kind: { color: "#000000" }, transform: { x: 50, y: 300 } });
      }
    });

    it("A で削除して元に戻すと、各スライド自身の座標で戻る", async () => {
      const { a, b, id } = await twoMasks();
      await state().deleteLayer(id);
      await flushWrites();
      expect((await engine()).slides.flatMap((s) => s.layers).some((l) => l.id === id)).toBe(false);
      state().toasts.find((t) => t.action?.label === "元に戻す")!.action!.run();
      await flushWrites();
      for (const m of await masks(id, a, b)) {
        expect(m.a.transform.x).toBe(1320);
        expect(m.b.transform.x).toBe(50);
      }
    });
  });

  describe("スライド A の目隠しとスライド B の同一 ID の通常レイヤー(操作は対象スライドだけ)", () => {
    const layersOf = (project: { slides: { id: string; layers: Layer[] }[] }, slideId: string) =>
      project.slides.find((s) => s.id === slideId)!.layers;
    /** A に目隠し、B に同じ ID の通常レイヤーを置き、A を選択した状態にする */
    const maskAndPlain = async () => {
      if (state().project.slides.length < 2) await state().addSlide();
      const [a, b] = state().project.slides;
      await state().selectSlide(a!.id);
      await state().addLayer("privacy");
      const id = state().selectedLayerId!;
      // B 側だけを通常レイヤーにする(スライド指定の更新)
      state().patchLayer(
        id,
        (l) => ({
          ...l,
          group_id: null,
          name: "通常",
          kind: { kind: "color_card", color: "#123456" },
          transform: { ...l.transform, x: 50, z_index: 5 },
        }),
        b!.id,
      );
      await flushWrites();
      expect(layersOf(state().project, a!.id).find((l) => l.id === id)!.group_id).toBe("privacy");
      expect(layersOf(state().project, b!.id).find((l) => l.id === id)!.group_id).toBeNull();
      return { a: a!.id, b: b!.id, id };
    };
    /** スライドの層がストアとエンジンの両方で before と同じ */
    const expectUnchanged = async (slideId: string, before: Layer[]) => {
      await flushWrites();
      expect(layersOf(state().project, slideId)).toEqual(before);
      expect(layersOf(await engine(), slideId)).toEqual(before);
    };
    const maskOf = (slideId: string, id: string) => layersOf(state().project, slideId).find((l) => l.id === id);

    it("A の目隠しをロックしても B の通常レイヤーはロックされない", async () => {
      const { a, b, id } = await maskAndPlain();
      const before = structuredClone(layersOf(state().project, b));
      state().patchLayer(id, (l) => ({ ...l, transform: { ...l.transform, locked: true } }));
      await expectUnchanged(b, before);
      expect(maskOf(a, id)!.transform.locked).toBe(true);
    });

    it("A の目隠しの表示を切り替えても B の通常レイヤーは変わらない", async () => {
      const { a, b, id } = await maskAndPlain();
      const before = structuredClone(layersOf(state().project, b));
      state().patchLayer(id, (l) => ({ ...l, transform: { ...l.transform, visible: false } }));
      await expectUnchanged(b, before);
      expect(maskOf(a, id)!.transform.visible).toBe(false);
    });

    it("A の目隠しの名前・色・座標を更新しても(移動の確定を含む) B の通常レイヤーは変わらない", async () => {
      const { a, b, id } = await maskAndPlain();
      const before = structuredClone(layersOf(state().project, b));
      state().patchLayer(id, (l) => ({ ...l, name: "顔隠し", kind: { kind: "color_card", color: "#000000" } }));
      await state().commitRect(id, { x: 700, y: 300, width: 200, height: 100 }, false);
      await expectUnchanged(b, before);
      expect(maskOf(a, id)).toMatchObject({ name: "顔隠し", transform: { x: 700, y: 300 } });
    });

    it("A の目隠しを削除しても B の通常レイヤーは残り、元に戻しても B に重複しない", async () => {
      const { a, b, id } = await maskAndPlain();
      const before = structuredClone(layersOf(state().project, b));
      await state().deleteLayer(id);
      await expectUnchanged(b, before);
      expect(maskOf(a, id)).toBeUndefined();
      state().toasts.filter((t) => t.action?.label === "元に戻す").at(-1)!.action!.run();
      await expectUnchanged(b, before);
      expect(maskOf(a, id)!.group_id).toBe("privacy");
      expect((await engine()).slides.find((s) => s.id === a)!.layers.filter((l) => l.id === id)).toHaveLength(1);
    });

    it("A で並べ替えても B の通常レイヤーは変わらない", async () => {
      const { a, b, id } = await maskAndPlain();
      const before = structuredClone(layersOf(state().project, b));
      await state().addLayer("text");
      const textId = state().selectedLayerId!;
      state().moveLayer(textId, -1);
      state().moveLayer(textId, 1);
      await expectUnchanged(b, before);
      const slideA = layersOf(state().project, a);
      expect(sortByZ(slideA).at(-1)!.id).toBe(id);
    });

    it("B の通常レイヤーをロック・表示切替・更新・並べ替え・削除しても A の目隠しは変わらない", async () => {
      const { a, b, id } = await maskAndPlain();
      const before = structuredClone(layersOf(state().project, a));
      await state().selectSlide(b);
      state().patchLayer(id, (l) => ({ ...l, transform: { ...l.transform, locked: true } }));
      state().patchLayer(id, (l) => ({ ...l, transform: { ...l.transform, visible: false } }));
      state().patchLayer(id, (l) => ({ ...l, name: "B の層", kind: { kind: "color_card", color: "#ff0000" } }));
      await state().commitRect(id, { x: 10, y: 20, width: 30, height: 40 }, false);
      state().moveLayer(id, -1);
      await expectUnchanged(a, before);
      await state().deleteLayer(id);
      await expectUnchanged(a, before);
      expect(maskOf(b, id)).toBeUndefined();
    });
  });

  /** 現在のスライドを 秘密 z=0 / 通常 z=1 / privacy 目隠し z=2 だけにする(z は直接書き換える) */
  const lowMaskSlide = async () => {
    for (const layer of currentSlideLayers()) await state().deleteLayer(layer.id);
    const add = async (type: "color_card" | "privacy", z_index: number) => {
      await state().addLayer(type);
      const id = state().selectedLayerId!;
      state().patchLayer(id, (l) => ({ ...l, transform: { ...l.transform, z_index } }));
      return id;
    };
    const secret = await add("color_card", 0);
    const normal = await add("color_card", 1);
    const mask = await add("privacy", 2);
    // 目隠しの z の更新は全スライド同期のため、他スライドの目隠しも z=2 になって不変条件を崩す。
    // 他スライドは keepPrivacyOnTop の対象外なので、そのスライド自身の層より前面へ置き直しておく
    for (const slide of state().project.slides) {
      if (slide.id === state().currentSlideId) continue;
      const top = Math.max(...slide.layers.filter((l) => l.group_id !== "privacy").map((l) => l.transform.z_index));
      state().patchLayer(mask, (l) => ({ ...l, transform: { ...l.transform, z_index: top + 1 } }), slide.id);
    }
    await flushWrites();
    return { secret, normal, mask };
  };
  const currentSlideLayers = () =>
    state().project.slides.find((s) => s.id === state().currentSlideId)!.layers;
  /** 全スライド(ストアとエンジン)で privacy 層の z が全非 privacy 層の z より大きく、描画順も最後 */
  const expectMaskOnTop = async (mask: string) => {
    await flushWrites();
    for (const project of [state().project, await engine()]) {
      for (const slide of project.slides) {
        const maskLayer = slide.layers.find((l) => l.id === mask);
        if (!maskLayer) continue;
        for (const l of slide.layers) {
          if (l.group_id !== "privacy") expect(l.transform.z_index).toBeLessThan(maskLayer.transform.z_index);
        }
        expect(sortByZ(slide.layers).at(-1)!.id).toBe(mask);
        const { stack } = resolveOverlays(project, slide, state().subtitle, true);
        expect(stack.at(-1)!.layer.id).toBe(mask);
      }
    }
  };

  it("秘密 z=0 / 通常 z=1 / 目隠し z=2 で秘密を 1 段前面へ移動しても目隠しより背面(z と描画順)", async () => {
    const { secret, normal, mask } = await lowMaskSlide();
    state().moveLayer(secret, 1);
    const z = (id: string) => currentSlideLayers().find((l) => l.id === id)!.transform.z_index;
    expect(z(secret)).toBeGreaterThan(z(normal));
    expect(z(secret)).toBeLessThan(z(mask));
    await expectMaskOnTop(mask);
    // 目隠しとは入れ替えない
    state().moveLayer(secret, 1);
    expect(z(secret)).toBeLessThan(z(mask));
    await expectMaskOnTop(mask);
  });

  it("通常 z=1 / 目隠し z=2 で画面キャプチャを追加しても目隠しより背面(z と描画順)", async () => {
    const { mask } = await lowMaskSlide();
    await state().addLayer("screen");
    const screen = state().selectedLayerId!;
    const z = (id: string) => currentSlideLayers().find((l) => l.id === id)!.transform.z_index;
    expect(z(screen)).toBeLessThan(z(mask));
    await expectMaskOnTop(mask);
  });

  it("非 privacy z=11 / 目隠し z=2 でも描画順は目隠しが最後(ぼかしだけの層はバンドに含めない)", () => {
    const card = (id: string, z_index: number, group_id: string | null, blur_radius = 0): Layer => ({
      id,
      name: id,
      group_id,
      kind: { kind: "color_card", color: "#000000" },
      transform: defaultTransform({ z_index, blur_radius }),
    });
    const layers = [card("mask", 2, "privacy"), card("plain", 11, null), card("blur", 5, null, 3), card("mask-low", -100, "privacy")];
    expect([...layers].sort(compareDrawOrder).map((l) => l.id)).toEqual(["blur", "plain", "mask-low", "mask"]);
    expect(sortByZ(layers).map((l) => l.id)).toEqual(["blur", "plain", "mask-low", "mask"]);
    const { project } = state();
    const slide = { ...project.slides[0]!, layers };
    const { stack } = resolveOverlays(project, slide, state().subtitle, true);
    expect(stack.at(-1)!.layer.id).toBe("mask");
  });

  it("同じ ID の目隠しの色が #000000 <-> #00000000 に変わっても、遷移中は不透明側の色を保つ", () => {
    const mask = (color: string): Layer => ({
      id: "mask",
      name: "mask",
      group_id: "privacy",
      kind: { kind: "color_card", color },
      transform: defaultTransform({ z_index: 10 }),
    });
    const base = state().project.slides[0]!;
    const colorAt = (fromColor: string, toColor: string, elapsed: number, rustParity = false, groupId = "privacy") => {
      const from = { ...base, id: "from", layers: [{ ...mask(fromColor), group_id: groupId }] };
      const to = {
        ...base,
        id: "to",
        transition: { duration_ms: 500, easing: "linear" as const },
        layers: [{ ...mask(toColor), group_id: groupId }],
      };
      const kind = sampleTransition(from, to, elapsed, rustParity).slide.layers[0]!.kind;
      return kind.kind === "color_card" ? kind.color : null;
    };
    for (const rustParity of [false, true]) {
      for (const elapsed of [1, 250, 400, 499]) {
        expect(colorAt("#000000", "#00000000", elapsed, rustParity)).toBe("#000000");
        expect(colorAt("#00000000", "#000000", elapsed, rustParity)).toBe("#000000");
      }
    }
    // 同じアルファなら from を保つ
    expect(colorAt("#ff0000", "#00ff00", 400)).toBe("#ff0000");
    // 端点は従来どおり
    expect(colorAt("#000000", "#00000000", 0)).toBe("#000000");
    expect(colorAt("#000000", "#00000000", 500)).toBe("#00000000");
    // 目隠し以外は従来どおり途中で to の色に切り替わる
    expect(colorAt("#000000", "#00000000", 250, false, "other")).toBe("#00000000");
  });

  it("#0000 -> #000000 の目隠しは遷移中も不透明な #000000 を保つ(#RGBA を 2 倍展開)", () => {
    const base = state().project.slides[0]!;
    const mask = (color: string): Layer => ({
      id: "mask",
      name: "mask",
      group_id: "privacy",
      kind: { kind: "color_card", color },
      transform: defaultTransform({ z_index: 10 }),
    });
    const colorAt = (fromColor: string, toColor: string, elapsed: number, rustParity: boolean) => {
      const from = { ...base, id: "from", layers: [mask(fromColor)] };
      const to = {
        ...base,
        id: "to",
        transition: { duration_ms: 500, easing: "linear" as const },
        layers: [mask(toColor)],
      };
      const kind = sampleTransition(from, to, elapsed, rustParity).slide.layers[0]!.kind;
      return kind.kind === "color_card" ? kind.color : null;
    };
    for (const rustParity of [false, true]) {
      for (const elapsed of [1, 250, 400, 499]) {
        expect(colorAt("#0000", "#000000", elapsed, rustParity)).toBe("#000000");
        expect(colorAt("#000000", "#0000", elapsed, rustParity)).toBe("#000000");
      }
    }
    expect(colorAt("#0000", "#000000", 0, false)).toBe("#0000");
    expect(colorAt("#0000", "#000000", 500, false)).toBe("#000000");
  });

  it("transparent / rgba(0,0,0,0) <-> #000 の目隠しは遷移中も #000 を保つ(解釈できる透明は 0 扱い)", () => {
    const base = state().project.slides[0]!;
    const mask = (color: string): Layer => ({
      id: "mask",
      name: "mask",
      group_id: "privacy",
      kind: { kind: "color_card", color },
      transform: defaultTransform({ z_index: 10 }),
    });
    const colorAt = (fromColor: string, toColor: string, elapsed: number, rustParity: boolean) => {
      const from = { ...base, id: "from", layers: [mask(fromColor)] };
      const to = {
        ...base,
        id: "to",
        transition: { duration_ms: 500, easing: "linear" as const },
        layers: [mask(toColor)],
      };
      const kind = sampleTransition(from, to, elapsed, rustParity).slide.layers[0]!.kind;
      return kind.kind === "color_card" ? kind.color : null;
    };
    for (const rustParity of [false, true]) {
      for (const clear of ["transparent", "TRANSPARENT", "rgba(0,0,0,0)", "rgb(0 0 0 / 0%)"]) {
        for (const elapsed of [1, 250, 499]) {
          expect(colorAt(clear, "#000", elapsed, rustParity)).toBe("#000");
          expect(colorAt("#000", clear, elapsed, rustParity)).toBe("#000");
        }
      }
    }
  });

  it("同じ ID の目隠しが transparent -> black でも 500ms 遷移の途中は透明にならず、両方 alpha 0 なら #000000", () => {
    // flat-core の privacy_mask_transparent_to_black_stays_opaque_during_transition と同じ入力・期待値
    const base = state().project.slides[0]!;
    const mask = (color: string): Layer => ({
      id: "mask",
      name: "mask",
      group_id: "privacy",
      kind: { kind: "color_card", color },
      transform: defaultTransform({ z_index: 10 }),
    });
    const colorAt = (fromColor: string, toColor: string, elapsed: number, rustParity = false) => {
      const from = { ...base, id: "from", layers: [mask(fromColor)] };
      const to = {
        ...base,
        id: "to",
        transition: { duration_ms: 500, easing: "linear" as const },
        layers: [mask(toColor)],
      };
      const kind = sampleTransition(from, to, elapsed, rustParity).slide.layers[0]!.kind;
      return kind.kind === "color_card" ? kind.color : null;
    };
    for (const rustParity of [false, true]) {
      for (const elapsed of [1, 250, 499]) {
        const mid = colorAt("transparent", "black", elapsed, rustParity)!;
        expect(mid).toBe("#000000");
        expect(colorAlpha(mid)).toBe(255);
        expect(colorAt("black", "transparent", elapsed, rustParity)).toBe("#000000");
        // 両方 alpha 0(未知の文字列)でも不透明な #000000
        expect(colorAt("transparent", "foo", elapsed, rustParity)).toBe("#000000");
        expect(colorAt("foo", "transparent", elapsed, rustParity)).toBe("#000000");
        // 片側が不透明なら従来どおりアルファの高い方
        expect(colorAt("transparent", "#ff0000", elapsed, rustParity)).toBe("#ff0000");
      }
    }
    // 端点は従来どおり from / to そのもの
    expect(colorAt("transparent", "black", 0)).toBe("transparent");
    expect(colorAt("transparent", "black", 500)).toBe("black");
    expect(colorAt("transparent", "foo", 0)).toBe("transparent");
    expect(colorAt("transparent", "foo", 500)).toBe("foo");
  });

  it("同じ ID で kind が違う目隠しは、遷移中(進捗 0.6 など)も目隠し側の kind を保つ", () => {
    const base = state().project.slides[0]!;
    const card: Layer = {
      id: "mask",
      name: "mask",
      group_id: "privacy",
      kind: { kind: "color_card", color: "#262d3a" },
      transform: defaultTransform({ z_index: 10 }),
    };
    const emptyText = (group_id: string | null): Layer => ({
      ...card,
      group_id,
      kind: { kind: "text", text: "", font_size: 32, color: "#ffffff" },
    });
    const slides = (from: Layer, to: Layer) => ({
      from: { ...base, id: "from", layers: [from] },
      to: { ...base, id: "to", transition: { duration_ms: 1_000, easing: "linear" as const }, layers: [to] },
    });
    const kindAt = (from: Layer, to: Layer, t: number) => {
      const pair = slides(from, to);
      return interpolateSlides(pair.from, pair.to, t).layers[0]!.kind.kind;
    };
    // from が privacy: ColorCard -> 空 Text
    for (const t of [0.1, 0.5, 0.6, 0.99]) expect(kindAt(card, emptyText(null), t)).toBe("color_card");
    // to が privacy: 空 Text -> ColorCard
    for (const t of [0.1, 0.4, 0.6, 0.99]) expect(kindAt(emptyText(null), card, t)).toBe("color_card");
    // 両方 privacy なら遮蔽力の強い側(同等なら from 側)。空 Text -> ColorCard は ColorCard(flat-core と同じ)
    expect(kindAt(card, emptyText("privacy"), 0.6)).toBe("color_card");
    for (const t of [0.1, 0.6, 0.99]) expect(kindAt(emptyText("privacy"), card, t)).toBe("color_card");
    // sampleTransition(Spring の飽和を含む)でも保つ
    const spring = slides(card, emptyText(null)) as { from: typeof base; to: typeof base };
    spring.to.transition = { duration_ms: 1_000, easing: "spring" as const };
    for (const rustParity of [false, true]) {
      expect(sampleTransition(spring.from, spring.to, 250, rustParity).slide.layers[0]!.kind.kind).toBe("color_card");
    }
    // 端点は従来どおり
    expect(kindAt(card, emptyText(null), 0)).toBe("color_card");
    expect(kindAt(card, emptyText(null), 1)).toBe("text");
    // 目隠し以外は従来どおり途中で to の kind に切り替わる
    expect(kindAt({ ...card, group_id: null }, emptyText(null), 0.6)).toBe("text");
  });

  it("colorAlpha は flat-core の color_alpha と同じ解釈(解釈できない色は 0)", () => {
    // crates/flat-core/src/lib.rs の color_alpha_cases_match_ts_color_alpha と同じ入力・期待値
    const cases: [string, number][] = [
      ["#000", 255],
      ["#000000", 255],
      ["#00000000", 0],
      [" #12345678 ", 0x78],
      ["##123456aB", 0xab],
      ["#123456+f", 0],
      ["#123456zz", 0],
      ["#123456-f", 0],
      ["#abc", 255],
      ["#0000", 0],
      ["#1234", 0x44],
      ["#abcD", 0xdd],
      ["#ABCF", 255],
      [" ##000f ", 255],
      ["#000z", 0],
      ["#+000", 0],
      ["#12345", 0],
      ["#日本ff", 0],
      ["\u3000#00000000\u3000", 0],
      ["\ufeff#00000000", 0],
      ["transparent", 0],
      ["", 0],
      ["TRANSPARENT", 0],
      [" Transparent\t", 0],
      ["transparent!", 0],
      ["#", 0],
      ["000000", 0],
      ["#１２３", 0],
      ["rgb(0, 0, 0)", 255],
      ["RGB(0 0 0)", 255],
      ["rgba(0,0,0)", 255],
      ["rgba(0,0,0,0)", 0],
      ["rgba(0, 0, 0, 0.5)", 128],
      ["rgba(0,0,0,.5)", 128],
      ["rgba(0,0,0,1)", 255],
      ["rgba(0,0,0,2)", 255],
      ["rgba(0,0,0,-1)", 0],
      ["rgba(0,0,0,1e-1)", 26],
      ["rgb(0 0 0 / 0.25)", 64],
      ["rgb(0 0 0 / 50%)", 127],
      ["rgba(10%, 20%, 30%, 40%)", 102],
      ["rgb(0 0 0 / 150%)", 255],
      ["rgb(0 0 0 / -5%)", 0],
      [" rgba( 0 , 0 , 0 , 0 ) ", 0],
      ["rgb(0,0)", 0],
      ["rgb(0,0,0,0,0)", 0],
      ["rgb(0 0 0 0)", 0],
      ["rgba(0,0,0 / 0)", 0],
      ["rgb(a,b,c)", 0],
      ["rgb(0,0,0", 0],
      ["rgba(0,0,0,)", 0],
      ["rgb(0 0 0 / )", 0],
      ["rgba(0,0,0,0.5x)", 0],
      ["rgba(0,0,0,inf)", 0],
      ["rgba(0,0,0,NaN)", 0],
      ["rgba(0,0,0,0 %)", 0],
      ["rgb (0,0,0)", 0],
      ["red", 0],
      ["black", 0],
      ["hsl(0, 0%, 0%)", 0],
      ["\ufefftransparent", 0],
    ];
    for (const [value, alpha] of cases) expect([value, colorAlpha(value)]).toEqual([value, alpha]);
  });

  /** 描画命令を順に記録する Canvas の代役 */
  const recordingContext = () => {
    const calls: { name: string; args: unknown[]; fill: unknown }[] = [];
    const values: Record<string, unknown> = {};
    const ctx = new Proxy(values, {
      get: (target, name: string) =>
        name in target
          ? target[name]
          : (...args: unknown[]) => {
              calls.push({ name, args, fill: target.fillStyle });
              return name === "measureText" ? { width: 10 } : { addColorStop: () => {} };
            },
    }) as unknown as CanvasRenderingContext2D;
    return { ctx, calls };
  };

  it("mirrors and keys the offscreen layer only, leaving privacy masks intact", () => {
    const { project, subtitle } = state();
    const main = recordingContext();
    const off = recordingContext();
    const data = new Uint8ClampedArray([0, 255, 0, 255, 255, 0, 0, 255]);
    const read = vi.fn(() => ({ data }));
    Object.assign(off.ctx, { getImageData: read });
    const context = vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue(off.ctx);
    const layer: Layer = {
      id: "card", name: "Card", group_id: null,
      kind: { kind: "color_card", color: "#00ff00" },
      transform: defaultTransform({ width: 2, height: 1 }),
      filters: [
        { id: "flip", enabled: true, kind: { type: "flip", horizontal: true, vertical: false } },
        { id: "key", enabled: true, kind: filterDefaults.chroma_key },
      ],
    };
    const draw = () => composeProgram(main.ctx, {
      project, slide: { ...project.slides[0]!, layers: [layer] },
      subtitle, subtitleEnabled: false, vertical: false, time: 0,
    });
    try {
      draw();
      expect(off.calls.find((c) => c.name === "scale")?.args).toEqual([-1, 1]);
      expect(off.calls.some((c) => c.name === "putImageData")).toBe(true);
      expect(main.calls.some((c) => c.name === "drawImage")).toBe(true);
      expect(Array.from(data)).toEqual([0, 255, 0, 0, 255, 0, 0, 255]);
      layer.group_id = "privacy";
      draw();
      layer.group_id = null;
      layer.transform.blur_radius = 5;
      draw();
      expect(read).toHaveBeenCalledTimes(1);
    } finally {
      context.mockRestore();
    }
  });

  const coverSubtitleArea = async () => {
    await state().addLayer("privacy");
    const id = state().selectedLayerId!;
    state().patchLayer(id, (l) => ({
      ...l,
      transform: { ...l.transform, x: 300, y: 850, width: 1300, height: 200 },
    }));
    await state().pushSubtitle({ speaker: "", text: "秘密の字幕", translation: "" });
    return id;
  };

  const resolveCurrent = () =>
    resolveOverlays(state().project, state().project.slides[0]!, state().subtitle, true);

  it("字幕の位置に置いた目隠しは、ライブ字幕より前面に描かれる", async () => {
    const id = await coverSubtitleArea();
    const { stack } = resolveCurrent();
    const subtitle = stack.findIndex((item) => item.type === "subtitle");
    expect(subtitle).toBeGreaterThanOrEqual(0);
    expect(subtitle).toBeLessThan(stack.findIndex((item) => item.key === id));
    expect(stack[subtitle]!.layer.transform.z_index).toBe(1000);

    const { ctx, calls } = recordingContext();
    const { project, subtitle: live } = state();
    composeProgram(ctx, {
      project,
      slide: project.slides[0]!,
      subtitle: live,
      subtitleEnabled: true,
      vertical: false,
      time: 0,
    });
    const text = calls.findIndex((c) => c.name === "fillText" && c.args[0] === "秘密の字幕");
    const mask = calls.findIndex((c) => c.name === "fillRect" && c.fill === "#262d3a");
    expect(text).toBeGreaterThanOrEqual(0);
    expect(mask).toBeGreaterThan(text);
  });

  it("Rust の映像に重ねるときは、目隠しの矩形をくり抜いて字幕を描く", async () => {
    await coverSubtitleArea();
    const { ctx, calls } = recordingContext();
    drawOverlaysOnRendered(ctx, resolveCurrent().stack, state().project, false);
    const hole = calls.findIndex((c) => c.name === "rect" && c.args.join() === "300,850,1300,200");
    const clip = calls.findIndex((c, i) => i > hole && c.name === "clip" && c.args[0] === "evenodd");
    const text = calls.findIndex((c) => c.name === "fillText" && c.args[0] === "秘密の字幕");
    expect(hole).toBeGreaterThanOrEqual(0);
    expect(clip).toBeGreaterThan(hole);
    expect(text).toBeGreaterThan(clip);
  });

  it("生成オーバーレイの z は engine.rs と同じく目隠し・ぼかしの 1 段下", async () => {
    await useGameStream();
    await state().pushSubtitle({ speaker: "", text: "live", translation: "" });
    const z = () => resolveCurrent().stack.find((i) => i.type === "subtitle")!.layer.transform.z_index;
    expect(z()).toBe(1000);
    state().patchLayer("camera", (l) => ({ ...l, transform: { ...l.transform, blur_radius: 12 } }));
    expect(z()).toBe(9);
    state().patchLayer("camera", (l) => ({ ...l, transform: { ...l.transform, visible: false } }));
    expect(z()).toBe(1000);
  });

  it("移動の確定は snap_layer_rect を通る", async () => {
    await useGameStream();
    const snap = vi.spyOn(api, "snapLayerRect");
    await state().commitRect("camera", { x: 6, y: 300, width: 420, height: 280 }, true);
    await flushWrites();
    expect(snap).toHaveBeenCalledWith({ x: 6, y: 300, width: 420, height: 280 }, false, 14);
    const camera = (await engine()).slides[0]!.layers.find((l) => l.id === "camera")!;
    expect(camera.transform).toMatchObject({ x: 0, y: 300 });
  });

  describe("スナップ付き移動の応答待ち中の状態変化(古い応答は捨てる)", () => {
    beforeEach(useGameStream);

    const deferred = <T,>() => {
      let resolve!: (value: T) => void;
      const promise = new Promise<T>((r) => (resolve = r));
      return { promise, resolve };
    };
    const rect = { x: 6, y: 300, width: 420, height: 280 };
    const cameraOf = (project: { slides: { id: string; layers: Layer[] }[] }, slideId: string) =>
      project.slides.find((s) => s.id === slideId)?.layers.find((l) => l.id === "camera");
    /** snapLayerRect を遅延させ、resolve で本物の結果を返す */
    const delaySnap = async () => {
      const real = await api.snapLayerRect(rect, false, 14);
      const d = deferred<typeof real>();
      vi.spyOn(api, "snapLayerRect").mockImplementationOnce(() => d.promise);
      return () => d.resolve(real);
    };

    it("A で移動中に B へ切り替えると、古い応答が解決しても A と B の状態は変わらない", async () => {
      if (state().project.slides.length < 2) await state().addSlide();
      const [a, b] = state().project.slides.map((s) => s.id);
      await state().selectSlide(a!);
      await flushWrites();
      // 複製したスライドなので A と B に同じ ID の camera がある
      expect(cameraOf(state().project, b!)).toBeDefined();
      const before = structuredClone(state().project.slides);
      const resolve = await delaySnap();
      const moving = state().commitRect("camera", rect, true);
      await state().selectSlide(b!);
      resolve();
      await moving;
      await flushWrites();
      for (const project of [state().project, await engine()]) {
        expect(cameraOf(project, a!)).toEqual(cameraOf({ slides: before }, a!));
        expect(cameraOf(project, b!)).toEqual(cameraOf({ slides: before }, b!));
      }
    });

    it("同じ層への新しい移動は、後から解決した古い応答に上書きされない", async () => {
      const slideId = state().currentSlideId;
      const resolve = await delaySnap();
      const moving = state().commitRect("camera", rect, true);
      await state().commitRect("camera", { x: 700, y: 100, width: 420, height: 280 }, false);
      resolve();
      await moving;
      await flushWrites();
      for (const project of [state().project, await engine()]) {
        expect(cameraOf(project, slideId)!.transform).toMatchObject({ x: 700, y: 100 });
      }
    });

    it("スナップ応答待ち中に直接移動(矢印キー・インスペクタ)が入ったら、スナップ結果ではなく直接の値を残す", async () => {
      const slideId = state().currentSlideId;
      const resolve = await delaySnap();
      const moving = state().commitRect("camera", rect, true);
      state().patchLayer("camera", (l) => ({ ...l, transform: { ...l.transform, x: 777, y: 123 } }));
      resolve();
      await moving;
      await flushWrites();
      for (const project of [state().project, await engine()]) {
        expect(cameraOf(project, slideId)!.transform).toMatchObject({ x: 777, y: 123 });
      }
    });

    it("移動中にプロジェクトを読み込むと、古い応答は新しいプロジェクトを変えない", async () => {
      const resolve = await delaySnap();
      const moving = state().commitRect("camera", rect, true);
      await state().applyPreset("game_stream");
      const before = structuredClone(state().project.slides);
      resolve();
      await moving;
      await flushWrites();
      expect(state().project.slides).toEqual(before);
      expect((await engine()).slides).toEqual(before);
    });
  });

  describe("別プロジェクトの読込で削除の「元に戻す」を無効にする", () => {
    const hasLayer = (project: { slides: { layers: Layer[] }[] }, id: string) =>
      project.slides.some((s) => s.layers.some((l) => l.id === id));
    /** テキストを追加して削除し、その「元に戻す」を返す */
    const deleteText = async () => {
      await state().addLayer("text");
      const id = state().selectedLayerId!;
      await state().deleteLayer(id);
      const undo = state().toasts.filter((t) => t.action?.label === "元に戻す").at(-1)!;
      expect(undo.message).toContain("テキスト");
      return { id, undo };
    };
    const expectUndoCleared = async (id: string, undo: { id: number; action?: { run: () => void } }) => {
      expect(state().toasts.some((t) => t.id === undo.id)).toBe(false);
      undo.action!.run();
      await flushWrites();
      expect(hasLayer(state().project, id)).toBe(false);
      expect(hasLayer(await engine(), id)).toBe(false);
    };

    it("applyPreset(同じスライド ID のプリセット)後に旧プロジェクトの削除を戻しても混入しない", async () => {
      await useGameStream();
      const { id, undo } = await deleteText();
      await state().applyPreset("game_stream");
      await expectUndoCleared(id, undo);
    });

    it("importJson 後に旧プロジェクトの削除を戻しても混入しない", async () => {
      const json = (await state().exportJson())!;
      const { id, undo } = await deleteText();
      expect(await state().importJson(json)).toBeNull();
      await expectUndoCleared(id, undo);
    });

    it("プリセットの「元に戻す」(importJson)後も、プリセット側で削除した層は戻らない", async () => {
      await state().applyPreset("talk_camera");
      const presetUndo = state().toasts.find((t) => t.message === "プリセットを切り替えました")!;
      const { id, undo } = await deleteText();
      presetUndo.action!.run();
      await vi.waitFor(() => expect(state().project.name).toBe("Flat Stream"));
      await expectUndoCleared(id, undo);
    });

    it("init で読み直した後も旧状態の削除を戻さない", async () => {
      const { id, undo } = await deleteText();
      await state().init();
      await expectUndoCleared(id, undo);
    });

    it("deleteLayer の書き込み待ち中に別プロジェクトを読み込むと、元に戻すを登録しない", async () => {
      await state().addLayer("text");
      const id = state().selectedLayerId!;
      let release!: () => void;
      const gate = new Promise<void>((r) => (release = r));
      const real = api.deleteLayer.bind(api);
      vi.spyOn(api, "deleteLayer").mockImplementationOnce(async (...args) => {
        await gate;
        return real(...args);
      });
      const deleting = state().deleteLayer(id);
      await state().init();
      const before = structuredClone(state().project);
      const toastsBefore = state().toasts.length;
      release();
      await deleting;
      await flushWrites();
      expect(state().toasts.filter((t) => t.action?.label === "元に戻す")).toHaveLength(0);
      expect(state().toasts).toHaveLength(toastsBefore);
      expect(state().project).toEqual(before);
    });

    it("音声ソースの削除も、別プロジェクトの読込後は戻さない", async () => {
      await state().addAudio("BGM", "virtual");
      const id = state().project.audio_sources.at(-1)!.id;
      await state().removeAudio(id);
      const undo = state().toasts.filter((t) => t.action?.label === "元に戻す").at(-1)!;
      await state().applyPreset("game_stream");
      expect(state().toasts.some((t) => t.id === undo.id)).toBe(false);
      undo.action!.run();
      await flushWrites();
      expect(state().project.audio_sources.some((s) => s.id === id)).toBe(false);
      expect((await engine()).audio_sources.some((s) => s.id === id)).toBe(false);
    });

    /** importProjectJson の完了を止め、その間に積んだ旧プロジェクトの書き込みが切替後に流れる状況を作る */
    const gateImport = () => {
      let release!: () => void;
      const gate = new Promise<void>((r) => (release = r));
      const real = api.importProjectJson.bind(api);
      vi.spyOn(api, "importProjectJson").mockImplementationOnce(async (...args) => {
        await gate;
        return real(...args);
      });
      return () => release();
    };

    it("JSON 読込と deleteLayer を並行実行しても、新プロジェクトの目隠しは消えず Undo も登録しない", async () => {
      await state().addLayer("privacy");
      const id = state().selectedLayerId!;
      const json = (await state().exportJson())!;
      const deleteSpy = vi.spyOn(api, "deleteLayer");
      const release = gateImport();
      const importing = state().importJson(json);
      const deleting = state().deleteLayer(id);
      release();
      expect(await importing).toBeNull();
      await deleting;
      await flushWrites();
      expect(deleteSpy).not.toHaveBeenCalled();
      const project = await engine();
      expect(project.slides.every((s) => s.layers.some((l) => l.id === id))).toBe(true);
      expect(state().project.slides.every((s) => s.layers.some((l) => l.id === id))).toBe(true);
      expect(state().toasts.filter((t) => t.action?.label === "元に戻す")).toHaveLength(0);
    });

    it("JSON 読込と removeAudio(\"mic\") を並行実行しても、新プロジェクトのマイクは消えず Undo も登録しない", async () => {
      expect(state().project.audio_sources.some((s) => s.id === "mic")).toBe(true);
      const json = (await state().exportJson())!;
      const removeSpy = vi.spyOn(api, "removeAudioSource");
      const release = gateImport();
      const importing = state().importJson(json);
      const removing = state().removeAudio("mic");
      release();
      expect(await importing).toBeNull();
      await removing;
      await flushWrites();
      expect(removeSpy).not.toHaveBeenCalled();
      expect((await engine()).audio_sources.some((s) => s.id === "mic")).toBe(true);
      expect(state().project.audio_sources.some((s) => s.id === "mic")).toBe(true);
      expect(state().toasts.filter((t) => t.action?.label === "元に戻す")).toHaveLength(0);
    });
  });

  it("書き込みに失敗したらエンジンの状態に戻す", async () => {
    vi.spyOn(api, "updateAudioSource").mockRejectedValue("boom");
    state().patchAudio("mic", { muted: true });
    await flushWrites();
    expect(state().project.audio_sources[0]!.muted).toBe(false);
    expect(state().toasts.at(-1)!.message).toContain("boom");
  });

  it("話題の完了状態は JSON を往復しても残る", async () => {
    await state().addTopic("オープニング");
    const id = state().project.topics[0]!.id;
    await state().toggleActiveTopic(id);
    expect(state().activeTopicId).toBe(id);
    await state().toggleTopicDone(id);
    expect(state().activeTopicId).toBeNull();
    const json = (await state().exportJson())!;
    await state().applyPreset("talk_camera");
    expect(await state().importJson(json)).toBeNull();
    expect(state().completedTopicIds).toEqual([id]);
    expect(await state().importJson("{")).toMatch(/serialize/);
    expect(state().project.name).toBe("Flat Stream");
  });

  it("配信キーはプロジェクトに保存しない", async () => {
    const failure = await state().startStreaming("rtmp://example.com/live/secret-key", { fps: 30 });
    expect(failure).toBeNull();
    expect(state().output?.streaming.live).toBe(true);
    expect(await state().exportJson()).not.toContain("secret-key");
    await state().stopStreaming();
    expect(state().output?.streaming.live).toBe(false);
  });

  it("画角の切替が dual_canvas に反映される", async () => {
    state().setViewMode("dual");
    await flushWrites();
    expect((await engine()).dual_canvas.portrait.enabled).toBe(true);
    state().setViewMode("landscape");
    await flushWrites();
    expect((await engine()).dual_canvas.portrait.enabled).toBe(false);
  });

  const withSubtitleLayer = (patch: (l: Layer) => Layer) => {
    const project = state().project;
    const slide = project.slides[0]!;
    const layer: Layer = patch({
      id: "sub-layer",
      name: "字幕",
      group_id: null,
      kind: { kind: "subtitle_overlay", text: "", language: "ja" },
      transform: { ...slide.layers[0]!.transform, x: 300, y: 800, width: 1000, height: 200, z_index: 50 },
    });
    return { project, slide: { ...slide, layers: [...slide.layers, layer] } };
  };

  it("非表示の字幕レイヤーがあれば、ライブ字幕のフォールバック生成をしない", async () => {
    await useGameStream();
    await state().pushSubtitle({ speaker: "", text: "SECRET", translation: "" });
    const { project, slide } = withSubtitleLayer((l) => ({
      ...l,
      transform: { ...l.transform, visible: false },
    }));
    const { overlays, stack } = resolveOverlays(project, slide, state().subtitle, true);
    expect(overlays.some((o) => o.type === "subtitle")).toBe(false);
    expect(stack.some((i) => i.type === "subtitle")).toBe(false);
  });

  it("字幕レイヤーが無い時はライブ字幕をフォールバック生成する", async () => {
    await state().pushSubtitle({ speaker: "", text: "SECRET", translation: "" });
    const { stack } = resolveOverlays(state().project, state().project.slides[0]!, state().subtitle, true);
    expect(stack.some((i) => i.type === "subtitle")).toBe(true);
  });

  it("オーバーレイにも crop のクリップと blur を適用する", async () => {
    await useGameStream();
    await state().pushSubtitle({ speaker: "", text: "切り抜き", translation: "" });
    const { project, slide } = withSubtitleLayer((l) => ({
      ...l,
      transform: { ...l.transform, crop: { left: 0.9, top: 0, right: 0, bottom: 0 }, blur_radius: 10 },
    }));
    const { stack } = resolveOverlays(project, slide, state().subtitle, true);
    const { ctx, calls } = recordingContext();
    drawOverlays(ctx, stack.filter((i) => i.type === "subtitle"), project, false, false);
    const t = slide.layers.at(-1)!.transform;
    const clip = calls.findIndex((c) => c.name === "clip");
    expect(clip).toBeGreaterThan(0);
    const rect = calls[clip - 1]!;
    expect(rect.name).toBe("rect");
    const { scale, offsetX } = viewTransform(project, false);
    expect(rect.args[0]).toBeCloseTo(offsetX + (t.x + t.width * 0.9) * scale);
    expect(rect.args[2]).toBeCloseTo(t.width * 0.1 * scale);
    const text = calls.findIndex((c) => c.name === "fillText" && c.args[0] === "切り抜き");
    expect(text).toBeGreaterThan(clip);
    expect((ctx as unknown as { filter: string }).filter).toMatch(/^blur\(/);
  });

  const importWithMaxZ = async (z: number) => {
    const data = JSON.parse((await state().exportJson())!);
    data.slides[0].layers[0].transform.z_index = z;
    expect(await state().importJson(JSON.stringify(data))).toBeNull();
  };

  it("既存レイヤーが目隠しの固定 z を超えていても、目隠しは最前面になる", async () => {
    await useGameStream();
    await importWithMaxZ(100001);
    await state().addLayer("privacy");
    const id = state().selectedLayerId!;
    for (const slide of state().project.slides) {
      const mask = slide.layers.find((l) => l.id === id)!;
      expect(mask.transform.z_index).toBe(100002);
      expect(Math.max(...slide.layers.map((l) => l.transform.z_index))).toBe(100002);
    }
  });

  it("目隠しの z は i32 上限でクランプされる", async () => {
    await useGameStream();
    await importWithMaxZ(2147483647);
    await state().addLayer("privacy");
    const id = state().selectedLayerId!;
    const mask = state().project.slides[0]!.layers.find((l) => l.id === id)!;
    expect(mask.transform.z_index).toBe(2147483647);
  });

  it("Magic Move 中、z が i32 上限で並んでも目隠しは消えていくレイヤーより前面に描かれる", () => {
    const { project, subtitle } = state();
    const slide = project.slides[0]!;
    const card = (id: string, group_id: string | null, blur_radius = 0): Layer => ({
      id,
      name: id,
      group_id,
      kind: { kind: "color_card", color: "#262d3a" },
      transform: defaultTransform({ z_index: 2147483647, blur_radius }),
    });
    const mask = card("mask", "privacy");
    const blur = card("blur", null, 12);
    const from = { ...slide, layers: [card("secret", null), mask, blur] };
    const to = {
      ...slide,
      id: "next",
      layers: [mask, blur],
      transition: { duration_ms: 1000, easing: "linear" as const },
    };
    for (const t of [0.1, 0.5, 0.9]) {
      const layers = resolveOverlays(project, interpolateSlides(from, to, t), subtitle, false).stack.filter(
        (item) => item.type === "layer",
      );
      // 同じ z では 通常 < ぼかし < privacy 目隠し(目隠しが最前面)
      expect(layers.map((item) => item.key)).toEqual(["secret", "blur", "mask"]);
      expect(layers.every((item) => item.layer.transform.z_index === 2147483647)).toBe(true);
    }
  });

  it("画面外に出た字幕は、crop を元の矩形に適用してから画面と交差させるので描かれない", async () => {
    await useGameStream();
    await state().pushSubtitle({ speaker: "", text: "画面外", translation: "" });
    const { project, slide } = withSubtitleLayer((l) => ({
      ...l,
      transform: { ...l.transform, x: -600, width: 1000, crop: { left: 0, top: 0, right: 0.4, bottom: 0 } },
    }));
    const { stack } = resolveOverlays(project, slide, state().subtitle, true);
    const subtitles = stack.filter((i) => i.type === "subtitle");
    expect(subtitles).toHaveLength(1);
    const { ctx, calls } = recordingContext();
    drawOverlays(ctx, subtitles, project, false, false);
    expect(calls.some((c) => c.name === "fillText")).toBe(false);
    expect(calls.some((c) => c.name === "fill")).toBe(false);
  });

  it("一部が画面外の字幕は、crop 後の矩形と画面の交差でクリップし、内容は元の矩形に配置する", async () => {
    await useGameStream();
    await state().pushSubtitle({ speaker: "", text: "半分", translation: "" });
    const { project, slide } = withSubtitleLayer((l) => ({
      ...l,
      transform: { ...l.transform, x: -200, width: 1000, crop: { left: 0, top: 0, right: 0.4, bottom: 0 } },
    }));
    const { stack } = resolveOverlays(project, slide, state().subtitle, true);
    const { ctx, calls } = recordingContext();
    drawOverlays(ctx, stack.filter((i) => i.type === "subtitle"), project, false, false);
    const t = slide.layers.at(-1)!.transform;
    const { scale, offsetX, offsetY } = viewTransform(project, false);
    const clip = calls.findIndex((c) => c.name === "clip");
    const rect = calls[clip - 1]!;
    expect(rect.name).toBe("rect");
    // crop 後の右端 = x + width * 0.6 = 400、左端は画面端 0
    expect(rect.args[0]).toBeCloseTo(Math.max(0, offsetX + t.x * scale));
    expect(rect.args[2]).toBeCloseTo(offsetX + (t.x + t.width * 0.6) * scale - Math.max(0, offsetX + t.x * scale));
    const box = calls.find((c) => c.name === "roundRect")!;
    expect(box.args.slice(0, 4)).toEqual([
      offsetX + t.x * scale,
      offsetY + t.y * scale,
      t.width * scale,
      t.height * scale,
    ]);
    expect(calls.findIndex((c) => c.name === "fillText" && c.args[0] === "半分")).toBeGreaterThan(clip);
  });

  it("高さ 1e20 の目隠しでも斜線ループが有限回で終わる", { timeout: 2000 }, () => {
    const { project, subtitle } = state();
    const slide = project.slides[0]!;
    const mask: Layer = {
      id: "huge-mask",
      name: "目隠し",
      group_id: "privacy",
      kind: { kind: "color_card", color: "#262d3a" },
      transform: defaultTransform({ x: 0, y: 0, width: 540, height: 1e20, z_index: 10 }),
    };
    const { ctx, calls } = recordingContext();
    composeProgram(ctx, {
      project,
      slide: { ...slide, layers: [mask] },
      subtitle,
      subtitleEnabled: false,
      vertical: false,
      time: 0,
    });
    const lines = calls.filter((c) => c.name === "lineTo");
    expect(lines.length).toBeGreaterThan(0);
    expect(lines.length).toBeLessThan(10_000);
    expect(calls.some((c) => c.name === "fillText" && c.args[0] === "非公開")).toBe(true);
  });

  it("極端な座標・サイズは ±COORD_LIMIT にクランプされる(Rust と同じ値)", () => {
    expect(COORD_LIMIT).toBe(1_000_000);
    const t = sanitizeTransform(defaultTransform({ x: -1e30, y: 1e30, width: 1e20, height: Number.MAX_VALUE }));
    expect([t.x, t.y, t.width, t.height]).toEqual([-COORD_LIMIT, COORD_LIMIT, COORD_LIMIT, COORD_LIMIT]);
    const normal = defaultTransform({ x: -600, y: 900, width: 1000, height: 120 });
    expect(sanitizeTransform(normal)).toEqual(normal);
  });

  it("10 秒の遷移の 5 秒時点で、出現・退場する目隠しは本来の opacity のまま(透けない)", () => {
    const card = (id: string, opacity: number, privacy: boolean): Layer => ({
      id,
      name: id,
      group_id: privacy ? "privacy" : null,
      kind: { kind: "color_card", color: "#262d3a" },
      transform: defaultTransform({ opacity, z_index: 10 }),
    });
    const base = state().project.slides[0]!;
    const from = { ...base, id: "from", layers: [card("old-secret", 1, false), card("old-mask", 0.9, true)] };
    const to = {
      ...base,
      id: "to",
      transition: { duration_ms: 10_000, easing: "linear" as const },
      layers: [card("new-secret", 1, false), card("new-mask", 1, true), card("new-mask-dim", 0.8, true)],
    };
    const opacityOf = (slide: { layers: Layer[] }, id: string) => {
      const layer = slide.layers.find((l) => l.id === id)!;
      expect(layer.transform.visible).toBe(true);
      return layer.transform.opacity;
    };
    // ブラウザ描画(イージング 1 回)と Tauri 一致モード(rustParity)の両方
    for (const rustParity of [false, true]) {
      const { slide, interpolating } = sampleTransition(from, to, 5_000, rustParity);
      expect(interpolating).toBe(true);
      expect(opacityOf(slide, "new-mask")).toBe(1);
      expect(opacityOf(slide, "new-mask-dim")).toBe(0.8);
      expect(opacityOf(slide, "old-mask")).toBe(0.9);
      expect(opacityOf(slide, "new-secret")).toBeCloseTo(0.5);
      expect(opacityOf(slide, "old-secret")).toBeCloseTo(0.5);
    }
    // 開始直後でも目隠しは本来の opacity
    expect(opacityOf(interpolateSlides(from, to, 0.001), "new-mask")).toBe(1);

    // ストアの displaySlide(プレビューが使う補間結果)でもフェードが再適用されない
    const project = { ...state().project, slides: [to] };
    const shown = displaySlide({ ...state(), project, currentSlideId: "to", transition: { from, startedAt: 1_000 } }, 6_000)!;
    expect(shown.interpolating).toBe(true);
    expect(opacityOf(shown.slide, "new-mask")).toBe(1);
    expect(opacityOf(shown.slide, "old-mask")).toBe(0.9);
  });

  it("同じ ID の目隠しが opacity 1 -> 0 へ遷移しても、途中は max(from, to) の opacity を保つ", () => {
    const mask = (opacity: number, groupId: string | null): Layer => ({
      id: "mask",
      name: "mask",
      group_id: groupId,
      kind: { kind: "color_card", color: "#262d3a" },
      transform: defaultTransform({ opacity, z_index: 10 }),
    });
    const base = state().project.slides[0]!;
    const transition = { duration_ms: 1_000, easing: "linear" as const };
    const opacityAt = (groupId: string | null, t: number) => {
      const from = { ...base, id: "from", layers: [mask(1, groupId)] };
      const to = { ...base, id: "to", transition, layers: [mask(0, groupId)] };
      return interpolateSlides(from, to, t).layers.find((l) => l.id === "mask")!.transform.opacity;
    };
    for (const t of [0.001, 0.25, 0.5, 0.75, 0.999]) expect(opacityAt("privacy", t)).toBe(1);
    // 両端は通常どおり
    expect(opacityAt("privacy", 0)).toBe(1);
    expect(opacityAt("privacy", 1)).toBe(0);
    // 目隠し以外は従来どおり補間する
    expect(opacityAt(null, 0.5)).toBeCloseTo(0.5);
  });

  it("Spring は 250ms(0.25)で ease が 1 に達するが、同じ ID の目隠し 1 -> 0 は不透明のまま", () => {
    // 1 - e^-1.5 cos(2) ≈ 1.093 でオーバーシュートし、ease は 1 にクランプされる
    expect(1 - Math.exp(-6 * 0.25) * Math.cos(8 * 0.25)).toBeGreaterThan(1);
    expect(ease("spring", 0.25)).toBeGreaterThanOrEqual(1);
    const mask = (opacity: number): Layer => ({
      id: "mask",
      name: "mask",
      group_id: "privacy",
      kind: { kind: "color_card", color: "#262d3a" },
      transform: defaultTransform({ opacity, z_index: 10 }),
    });
    const base = state().project.slides[0]!;
    const from = { ...base, id: "from", layers: [mask(1)] };
    const to = { ...base, id: "to", transition: { duration_ms: 1_000, easing: "spring" as const }, layers: [mask(0)] };
    for (const rustParity of [false, true]) {
      const { slide, interpolating } = sampleTransition(from, to, 250, rustParity);
      expect(interpolating).toBe(true);
      expect(slide.layers.find((l) => l.id === "mask")!.transform.opacity).toBe(1);
    }
  });

  it("Spring が 250ms で飽和しても、同じ ID の目隠し visible true -> false は遷移中 visible のまま", () => {
    // Spring は eased が早く 1 に達し to がそのまま返るので、visible が to の false になって目隠しが消える
    expect(ease("spring", 0.25)).toBeGreaterThanOrEqual(1);
    const mask = (visible: boolean): Layer => ({
      id: "mask",
      name: "mask",
      group_id: "privacy",
      kind: { kind: "color_card", color: "#262d3a" },
      transform: defaultTransform({ opacity: 1, z_index: 10, visible }),
    });
    const base = state().project.slides[0]!;
    const from = { ...base, id: "from", layers: [mask(true)] };
    const to = { ...base, id: "to", transition: { duration_ms: 1_000, easing: "spring" as const }, layers: [mask(false)] };
    for (const rustParity of [false, true]) {
      const { slide, interpolating } = sampleTransition(from, to, 250, rustParity);
      expect(interpolating).toBe(true);
      const layer = slide.layers.find((l) => l.id === "mask")!;
      expect(layer.transform.visible).toBe(true);
      expect(layer.transform.opacity).toBe(1);
    }
    // 遷移完了では to の visible
    expect(sampleTransition(from, to, 1_000).slide.layers[0]!.transform.visible).toBe(false);
  });

  it("目隠しの z_index 11 -> 0 は、遷移中は退場する秘密レイヤー(z=10)より下に潜らない", () => {
    // 補間すると 500ms で z が 6 前後になり、退場中の秘密の下に隠れて秘密が見える
    const mask = (z: number): Layer => ({
      id: "mask",
      name: "mask",
      group_id: "privacy",
      kind: { kind: "color_card", color: "#262d3a" },
      transform: defaultTransform({ opacity: 1, z_index: z }),
    });
    const secret: Layer = {
      id: "secret",
      name: "secret",
      group_id: null,
      kind: { kind: "color_card", color: "#ff0000" },
      transform: defaultTransform({ opacity: 1, z_index: 10 }),
    };
    const base = state().project.slides[0]!;
    const from = { ...base, id: "from", layers: [secret, mask(11)] };
    const to = { ...base, id: "to", transition: { duration_ms: 1_000, easing: "linear" as const }, layers: [mask(0)] };
    const mid = sampleTransition(from, to, 500).slide;
    const z = (id: string) => mid.layers.find((l) => l.id === id)!.transform.z_index;
    expect(z("mask")).toBe(11);
    expect(z("mask")).toBeGreaterThanOrEqual(z("secret"));
    // 完了時は to の z_index
    expect(sampleTransition(from, to, 1_000).slide.layers[0]!.transform.z_index).toBe(0);
  });

  it("同じ ID で privacy -> 別グループ(と逆方向)でも、遷移中は opacity と privacy グループを保つ", () => {
    const mask = (opacity: number, groupId: string): Layer => ({
      id: "mask",
      name: "mask",
      group_id: groupId,
      kind: { kind: "color_card", color: "#262d3a" },
      transform: defaultTransform({ opacity, z_index: 10 }),
    });
    const base = state().project.slides[0]!;
    const transition = { duration_ms: 1_000, easing: "linear" as const };
    const at = (fromGroup: string, toGroup: string, t: number) => {
      const from = { ...base, id: "from", layers: [mask(1, fromGroup)] };
      const to = { ...base, id: "to", transition, layers: [mask(0, toGroup)] };
      return interpolateSlides(from, to, t).layers.find((l) => l.id === "mask")!;
    };
    const mid = at("privacy", "other", 0.5);
    expect(mid.transform.opacity).toBe(1);
    expect(mid.group_id).toBe("privacy");
    expect(privacyPriority(mid)).toBe(2);
    // 完了時は to をそのまま返す
    expect(at("privacy", "other", 1)).toMatchObject({ group_id: "other", transform: { opacity: 0 } });
    // other -> privacy
    expect(at("other", "privacy", 0.5)).toMatchObject({ group_id: "privacy", transform: { opacity: 1 } });
  });

  it("同じ ID の目隠しが x=0 -> x=800 に動く遷移の途中は、両端を覆う外接矩形で crop 0(元の位置の秘密を露出しない)", () => {
    const mask = (x: number, crop: number): Layer => ({
      id: "mask",
      name: "mask",
      group_id: "privacy",
      kind: { kind: "color_card", color: "#262d3a" },
      transform: defaultTransform({ x, y: 10, width: 200, height: 100, z_index: 10, crop: { left: crop, top: crop, right: crop, bottom: crop } }),
    });
    const secret: Layer = {
      id: "secret",
      name: "secret",
      group_id: null,
      kind: { kind: "color_card", color: "#ff0000" },
      transform: defaultTransform({ x: 0, y: 10, width: 200, height: 100, z_index: 0 }),
    };
    const base = state().project.slides[0]!;
    const from = { ...base, id: "from", layers: [secret, mask(0, 0.1)] };
    const to = { ...base, id: "to", transition: { duration_ms: 1_000, easing: "linear" as const }, layers: [secret, mask(800, 0.2)] };
    const mid = interpolateSlides(from, to, 0.5).layers.find((l) => l.id === "mask")!.transform;
    expect(mid.x).toBeLessThanOrEqual(0);
    expect(mid.x + mid.width).toBeGreaterThanOrEqual(200);
    expect(mid).toMatchObject({ x: 0, width: 1000, y: 10, height: 100 });
    expect(mid.crop).toEqual({ left: 0, top: 0, right: 0, bottom: 0 });
    // 端点は従来どおり
    expect(interpolateSlides(from, to, 1).layers.find((l) => l.id === "mask")!.transform.x).toBe(800);
  });

  it("blur 付きの巨大レイヤーでも scratch canvas はキャンバス + 4*blur 四方に収まる", () => {
    const { project, subtitle } = state();
    const slide = project.slides[0]!;
    const sizes: [number, number][] = [];
    const offscreen = recordingContext();
    vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockImplementation(function (this: HTMLCanvasElement) {
      sizes.push([this.width, this.height]);
      return offscreen.ctx;
    } as unknown as HTMLCanvasElement["getContext"]);
    const { spec, scale } = viewTransform(project, false);
    expect([spec.width, spec.height]).toEqual([1920, 1080]);
    const blurRadius = 20;
    const blur = blurRadius * scale * 0.5;
    const layer = (x: number, y: number, width: number, height: number): Layer => ({
      id: "huge",
      name: "巨大",
      group_id: "privacy",
      kind: { kind: "color_card", color: "#262d3a" },
      transform: defaultTransform({ x, y, width, height, blur_radius: blurRadius, z_index: 10 }),
    });
    const draw = (l: Layer) => {
      const main = recordingContext();
      composeProgram(main.ctx, {
        project,
        slide: { ...slide, layers: [l] },
        subtitle,
        subtitleEnabled: false,
        vertical: false,
        time: 0,
      });
      return main.calls.filter((c) => c.name === "drawImage");
    };

    // 幅・高さ 16384 超の巨大レイヤー(左上が画面外)
    const draws = draw(layer(-50_000, -30_000, 200_000, 100_000));
    expect(sizes).toHaveLength(1);
    const [w, h] = sizes[0]!;
    expect(w).toBeLessThanOrEqual(1920 + 4 * blur);
    expect(h).toBeLessThanOrEqual(1080 + 4 * blur);
    expect(w).toBeGreaterThanOrEqual(1920);
    expect(h).toBeGreaterThanOrEqual(1080);
    // 交差矩形の左上(キャンバスを 2*blur 広げた位置)に描く
    expect(draws).toHaveLength(1);
    expect(draws[0]!.args[1]).toBeCloseTo(-2 * blur);
    expect(draws[0]!.args[2]).toBeCloseTo(-2 * blur);

    // 小さなレイヤーはレイヤー自身の大きさのまま、元の位置に描く
    sizes.length = 0;
    const small = draw(layer(100, 50, 300, 200));
    expect(sizes).toEqual([[Math.round(300 * scale), Math.round(200 * scale)]]);
    expect(small[0]!.args[1]).toBeCloseTo(100 * scale);
    expect(small[0]!.args[2]).toBeCloseTo(50 * scale);

    // 可視領域(+2*blur)と交差しないレイヤーは scratch を確保せず何も描かない
    sizes.length = 0;
    expect(draw(layer(-100_000, 0, 1000, 1000))).toHaveLength(0);
    expect(sizes).toHaveLength(0);
  });

  it("元 1x1 → 出力 1920x1080(cover)で blur_radius 512 でも、作業 canvas はキャンバス + 512 に収まる", () => {
    expect(MAX_BLUR_RADIUS).toBe(256);
    const { scale, offsetX, offsetY } = canvasMapping(1, 1, 1920, 1080, true);
    expect(scale).toBe(1920);
    // 出力座標系で頭打ち(旧実装は 512 * 1920 * 0.5 = 491520)
    const blur = outputBlurRadius(512, scale);
    expect(blur).toBe(MAX_BLUR_RADIUS);
    const canvas = { x: 0, y: 0, width: 1920, height: 1080 };
    // 元キャンバス全面を覆う巨大レイヤー(旧実装は 1968000x1967160 の作業 canvas になった)
    const r = { x: offsetX - 1000 * scale, y: offsetY - 1000 * scale, width: 2001 * scale, height: 2001 * scale };
    const area = blurWorkArea(r, canvas, blur)!;
    expect(area.width).toBeLessThanOrEqual(1920 + 512);
    expect(area.height).toBeLessThanOrEqual(1080 + 512);
    expect(area.width).toBeGreaterThanOrEqual(1920);
    expect(area.height).toBeGreaterThanOrEqual(1080);

    // composeProgram 経由でも scratch canvas は同じ上限に収まる
    const sizes: [number, number][] = [];
    const offscreen = recordingContext();
    vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockImplementation(function (this: HTMLCanvasElement) {
      sizes.push([this.width, this.height]);
      return offscreen.ctx;
    } as unknown as HTMLCanvasElement["getContext"]);
    const { project, subtitle } = state();
    const tiny = {
      ...project,
      canvas_width: 1,
      canvas_height: 1,
      dual_canvas: {
        ...project.dual_canvas,
        auto_reframe: true,
        landscape: { ...project.dual_canvas.landscape, width: 1920, height: 1080 },
      },
    };
    const slide = project.slides[0]!;
    const huge: Layer = {
      id: "huge",
      name: "巨大",
      group_id: null,
      kind: { kind: "color_card", color: "#262d3a" },
      transform: defaultTransform({ x: -1000, y: -1000, width: 2001, height: 2001, blur_radius: 512, z_index: 10 }),
    };
    const main = recordingContext();
    composeProgram(main.ctx, {
      project: tiny,
      slide: { ...slide, layers: [huge] },
      subtitle,
      subtitleEnabled: false,
      vertical: false,
      time: 0,
    });
    expect(viewTransform(tiny, false).scale).toBe(1920);
    expect(sizes).toHaveLength(1);
    const [w, h] = sizes[0]!;
    expect(w).toBeLessThanOrEqual(1920 + 512);
    expect(h).toBeLessThanOrEqual(1080 + 512);
    expect((main.ctx as unknown as { filter: string }).filter).toBe(`blur(${MAX_BLUR_RADIUS}px)`);
  });
});

const idleChat: ChatStatus = {
  connected: false,
  platform: "twitch",
  target: "flat",
  receivedCount: 0,
  lastError: null,
};

/** エンジン側でコメントや字幕が増える Tauri を、ブラウザエンジンで模す */
const liveEngine = async (patch: Partial<StudioApi> = {}) => {
  const inner = createBrowserApi();
  const fake: StudioApi = { ...inner, backend: "tauri", ...patch };
  await resetStudio(fake);
  return { inner, fake };
};

const subtitle = (id: string, text: string) => ({
  id,
  start_ms: 0,
  end_ms: 3000,
  text,
  language: "ja",
  translation: null,
  speaker: "配信者",
});

const chatComment = (id: string) => ({
  id,
  author: "viewer",
  message: id,
  platform: "twitch",
  timestamp_ms: 1,
  pinned: false,
});

const whisperCli = {
  mode: "cli" as const,
  modelPath: "/models/ggml-base.bin",
  language: "ja",
  segmentSeconds: 3,
  vadThresholdDb: -45,
};

const deferred = <T>() => {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((done) => (resolve = done));
  return { promise, resolve };
};

describe("ライブチャット", () => {
  it("接続と切断で状態が更新される", async () => {
    expect(await state().connectChat({ platform: "twitch", target: " #Flat_Stream " })).toBeNull();
    expect(state().chatStatus).toMatchObject({
      connected: true,
      platform: "twitch",
      target: "flat_stream",
      receivedCount: 0,
      lastError: null,
    });
    expect(needsLivePolling(state())).toBe(true);
    await state().disconnectChat();
    expect(state().chatStatus?.connected).toBe(false);
    expect(needsLivePolling(state())).toBe(false);
    expect(state().pending.chat).toBe(false);
  });

  it.each([
    [{ platform: "twitch" as const, target: "   " }, "Invalid Twitch channel"],
    [{ platform: "twitch" as const, target: "two words" }, "Invalid Twitch channel"],
    [{ platform: "twitch" as const, target: "a\nb" }, "Invalid chat target"],
    [{ platform: "youtube" as const, target: "abc123", apiKey: " " }, "A valid YouTube API key is required"],
    [{ platform: "youtube" as const, target: "", apiKey: "key" }, "Invalid YouTube video or chat ID"],
  ])("入力 %o はエラーになり、接続しない", async (config, message) => {
    expect(await state().connectChat(config)).toBe(message);
    expect(state().chatStatus?.connected).toBe(false);
    expect(needsLivePolling(state())).toBe(false);
    expect(state().pending.chat).toBe(false);
  });

  it("接続完了前に返る応答は試行中として扱い、エラーが届いたら終える", async () => {
    let status = idleChat;
    await liveEngine({
      connectChat: async () => idleChat,
      getChatStatus: async () => status,
    });
    await state().connectChat({ platform: "twitch", target: "flat" });
    expect(needsLivePolling(state())).toBe(true);
    await state().pollLive();
    expect(state().chatConnecting).toBe(true);
    status = { ...idleChat, lastError: "Twitch connection refused" };
    await state().pollLive();
    expect(state().chatConnecting).toBe(false);
    expect(state().chatStatus?.lastError).toBe("Twitch connection refused");
    expect(needsLivePolling(state())).toBe(false);
  });

  it("取り込みは新着だけを足し、画面のピン留めを巻き戻さない", async () => {
    const { inner } = await liveEngine();
    await inner.addComment(chatComment("chat-1"));
    await state().pollLive();
    // 画面だけピン留め済み(エンジンへの書き込みが未反映の状態)
    useStudio.setState((s) => ({
      project: { ...s.project, comments: s.project.comments.map((c) => ({ ...c, pinned: true })) },
    }));
    await inner.addComment(chatComment("chat-2"));
    await state().pollLive();
    await state().pollLive();
    const chat = state().project.comments.filter((c) => c.id.startsWith("chat-"));
    expect(chat.map((c) => [c.id, c.pinned])).toEqual([
      ["chat-1", true],
      ["chat-2", false],
    ]);
  });

  it("切断より前に始めた状態取得で、接続中へ戻さない", async () => {
    const stale = deferred<ChatStatus>();
    const { fake } = await liveEngine();
    await state().connectChat({ platform: "twitch", target: "flat" });
    const connected = state().chatStatus!;
    fake.getChatStatus = () => stale.promise;
    const polling = state().pollLive();
    await state().disconnectChat();
    stale.resolve(connected);
    await polling;
    expect(state().chatStatus?.connected).toBe(false);
  });

  it("取得中にプロジェクトが切り替わった応答は捨てる", async () => {
    const stale = deferred<ChatStatus>();
    const { fake, inner } = await liveEngine();
    await state().refreshChat();
    fake.getChatStatus = () => stale.promise;
    const polling = state().pollLive();
    await state().applyPreset("talk_camera");
    await inner.addComment(chatComment("late"));
    stale.resolve({ ...idleChat, connected: true, receivedCount: 9 });
    await polling;
    expect(state().chatStatus?.receivedCount).toBe(0);
    expect(state().project.comments.map((c) => c.id)).not.toContain("late");
  });
});

describe("自動字幕", () => {
  it("開始と停止で状態が更新される", async () => {
    expect(await state().startWhisper(whisperCli)).toBeNull();
    expect(state().whisperStatus).toMatchObject({ running: true, mode: "cli", language: "ja" });
    expect(needsLivePolling(state())).toBe(true);
    await state().stopWhisper();
    expect(state().whisperStatus?.running).toBe(false);
    expect(needsLivePolling(state())).toBe(false);
  });

  it.each<[WhisperConfig, string]>([
    [{ ...whisperCli, modelPath: "  " }, "Whisper requires an existing model file"],
    [{ ...whisperCli, language: "j" }, "Invalid Whisper language"],
    ...[
      "http://example.com:8080/inference",
      "https://127.0.0.1:8080/inference",
      "http://127.0.0.1/inference",
      "http://127.0.0.1:0/inference",
      "http://localhost:70000/inference",
      "http://127.0.0.1:8080@evil.test/",
    ].map(
      (serverUrl): [WhisperConfig, string] => [
        { ...whisperCli, mode: "server", serverUrl },
        "Whisper requires a loopback HTTP URL with a port",
      ],
    ),
  ])("設定 %o は拒否する", async (config, message) => {
    expect(await state().startWhisper(config)).toBe(message);
    expect(state().whisperStatus?.running).toBe(false);
    expect(state().pending.whisper).toBe(false);
  });

  it("ループバックのサーバー URL は受け付ける", async () => {
    const config = { ...whisperCli, mode: "server" as const };
    expect(await state().startWhisper({ ...config, serverUrl: "http://localhost:9000" })).toBeNull();
    expect(state().whisperStatus?.mode).toBe("server");
  });

  it("文字起こしされた字幕を表示し、消去した分は再表示しない", async () => {
    const { inner } = await liveEngine();
    await state().startWhisper(whisperCli);
    await inner.pushSubtitle(subtitle("whisper-1", "一本目"));
    await state().pollLive();
    expect(state().subtitle).toMatchObject({ state: "live", entry: { text: "一本目" } });

    // 画面がまだ取り込んでいない分があるまま消去する
    await inner.pushSubtitle(subtitle("whisper-2", "二本目"));
    await state().clearSubtitle();
    await state().pollLive();
    expect(state().subtitle.state).toBe("cleared");

    await inner.pushSubtitle(subtitle("whisper-3", "三本目"));
    await state().pollLive();
    expect(state().subtitle).toMatchObject({ state: "live", entry: { id: "whisper-3" } });
    expect(state().project.subtitles.map((s) => s.id)).toEqual(["whisper-1", "whisper-2", "whisper-3"]);
  });

  it("消去より前に積んだ取り込みは、表示を戻さない", async () => {
    const { inner } = await liveEngine();
    await state().startWhisper(whisperCli);
    await inner.pushSubtitle(subtitle("whisper-1", "消される字幕"));
    const polling = state().pollLive();
    const clearing = state().clearSubtitle();
    await Promise.all([polling, clearing]);
    expect(state().subtitle.state).toBe("cleared");
  });

  it("停止の直前に確定した字幕を取りこぼさない", async () => {
    const { inner } = await liveEngine();
    await state().startWhisper(whisperCli);
    await inner.pushSubtitle(subtitle("whisper-last", "締めの一言"));
    await state().stopWhisper();
    expect(state().subtitle).toMatchObject({ state: "live", entry: { id: "whisper-last" } });
  });

  it("消去時の取り込みに失敗しても、エンジンの字幕は消去する", async () => {
    const { inner, fake } = await liveEngine();
    await state().startWhisper(whisperCli);
    await inner.pushSubtitle(subtitle("w1", "一本目"));
    await state().pollLive();
    const clear = vi.spyOn(fake, "clearSubtitle");
    vi.spyOn(fake, "getProject").mockRejectedValue("boom");
    await state().clearSubtitle();
    expect(clear).toHaveBeenCalledTimes(1);
    expect(state().subtitle.state).toBe("cleared");
  });

  it("消去の処理中に確定した字幕は、次の取り込みで復活しない", async () => {
    const { inner, fake } = await liveEngine();
    await state().startWhisper(whisperCli);
    fake.clearSubtitle = async () => {
      await inner.pushSubtitle(subtitle("w-mid", "消去中に確定"));
      await inner.clearSubtitle();
    };
    await state().clearSubtitle();
    await state().pollLive();
    expect(state().subtitle.state).toBe("cleared");
    expect(state().project.subtitles.map((s) => s.id)).toContain("w-mid");
  });

  it("停止時の取り込みに失敗しても表示は停止の応答で揃い、取り込みは次の周期で再試行してから止める", async () => {
    const { inner, fake } = await liveEngine();
    await state().startWhisper(whisperCli);
    await inner.pushSubtitle(subtitle("w2", "締めの一言"));
    vi.spyOn(fake, "getProject").mockRejectedValueOnce("boom");
    await state().stopWhisper();
    expect(state().whisperStatus?.running).toBe(false);
    // 表示中の字幕は停止の応答(liveSubtitle)で履歴にも入る
    expect(state().subtitle).toMatchObject({ state: "live", entry: { id: "w2" } });
    expect(state().project.subtitles.map((s) => s.id)).toContain("w2");
    expect(needsLivePolling(state())).toBe(true);
    await state().pollLive();
    expect(state().subtitle).toMatchObject({ state: "live", entry: { id: "w2" } });
    expect(needsLivePolling(state())).toBe(false);
  });

  it("ブラウザエンジンの liveSubtitle は engine.rs と同じく遷移する", async () => {
    const live = async () => (await api.getWhisperStatus()).liveSubtitle;
    expect(await live()).toEqual({ state: "slide" });
    await api.pushSubtitle(subtitle("s1", "一本目"));
    expect(await live()).toMatchObject({ state: "live", entry: { id: "s1" } });
    expect((await api.startWhisperSubtitles(whisperCli)).liveSubtitle).toMatchObject({
      state: "live",
      entry: { id: "s1" },
    });
    await api.clearSubtitle();
    expect(await live()).toEqual({ state: "cleared" });
    expect((await api.stopWhisperSubtitles()).liveSubtitle).toEqual({ state: "cleared" });
    // 読込時は最後の字幕(無ければ slide)
    const json = await api.exportProjectJson();
    await api.applyPreset("talk_camera");
    expect(await live()).toEqual({ state: "slide" });
    await api.importProjectJson(json);
    expect(await live()).toMatchObject({ state: "live", entry: { id: "s1" } });
  });

  describe("消去と取り込みの競合(回帰)", () => {
    it("#1 probe missing snapshot: getProject が失敗し続けても、消去後の新着は表示して履歴にも入れる", async () => {
      const { inner, fake } = await liveEngine();
      await state().startWhisper(whisperCli);
      await inner.pushSubtitle(subtitle("w1", "消去前の字幕"));
      vi.spyOn(fake, "getProject").mockRejectedValue("boom");
      await state().clearSubtitle();
      await state().pollLive();
      // 消去前の字幕は復活しない
      expect(state().subtitle.state).toBe("cleared");
      await inner.pushSubtitle(subtitle("w2", "消去後の字幕"));
      await state().pollLive();
      expect(state().subtitle).toMatchObject({ state: "live", entry: { id: "w2" } });
      expect(state().project.subtitles.map((s) => s.id)).toContain("w2");
      // 履歴の取り込みは失敗したままなので、再試行を続ける
      expect(needsLivePolling(state())).toBe(true);
    });

    it("#2 自動停止の検知と消去が競合しても、消去前の字幕は復活せず取り込みは止まる", async () => {
      const { inner } = await liveEngine();
      await state().startWhisper(whisperCli);
      await inner.pushSubtitle(subtitle("w1", "消去前の字幕"));
      await inner.stopWhisperSubtitles();
      await Promise.all([state().pollLive(), state().clearSubtitle()]);
      expect(state().whisperStatus?.running).toBe(false);
      expect(state().subtitle.state).toBe("cleared");
      expect(state().project.subtitles.map((s) => s.id)).toContain("w1");
      expect(needsLivePolling(state())).toBe(false);
    });

    it("#3 probe mid clear: 消去の応答直前に確定した字幕は、履歴に入っても表示しない", async () => {
      const { inner, fake } = await liveEngine();
      await state().startWhisper(whisperCli);
      const gate = deferred<void>();
      fake.clearSubtitle = async () => {
        await gate.promise;
        await inner.pushSubtitle(subtitle("w1", "消去直前に確定"));
        await inner.clearSubtitle();
      };
      const getWhisperStatus = vi.spyOn(fake, "getWhisperStatus");
      const clearing = state().clearSubtitle();
      // 消去の送信中に始めた状態取得は、エンジンが消去前の字幕を返しても表示しない
      await inner.pushSubtitle(subtitle("w0", "消去前に確定"));
      const polling = state().pollLive();
      await vi.waitFor(() => expect(getWhisperStatus).toHaveBeenCalled());
      await new Promise((resolve) => setTimeout(resolve, 0));
      const during = state().subtitle.state;
      gate.resolve();
      await Promise.all([clearing, polling]);
      expect(during).toBe("cleared");
      await state().pollLive();
      expect(state().subtitle.state).toBe("cleared");
      expect(state().project.subtitles.map((s) => s.id)).toEqual(expect.arrayContaining(["w0", "w1"]));
    });

    it("#4 消去より前に始めた手動字幕の応答で、消去を上書きしない", async () => {
      await Promise.all([
        state().pushSubtitle({ speaker: "", text: "manual", translation: "" }),
        state().clearSubtitle(),
      ]);
      expect(state().subtitle.state).toBe("cleared");
      expect((await engine()).subtitles.map((s) => s.text)).toContain("manual");
    });

    it("#4b 消去の開始後に応答した手動字幕は、消去を上書きしない", async () => {
      const { inner, fake } = await liveEngine();
      const gate = deferred<void>();
      fake.pushSubtitle = async (entry) => {
        await gate.promise;
        return inner.pushSubtitle(entry);
      };
      const pushing = state().pushSubtitle({ speaker: "", text: "manual", translation: "" });
      const clearing = state().clearSubtitle();
      expect(state().subtitle.state).toBe("cleared");
      gate.resolve();
      expect(await pushing).toBe(true);
      await clearing;
      expect(state().subtitle.state).toBe("cleared");
      expect(state().project.subtitles.map((s) => s.text)).toContain("manual");
      await state().pollLive();
      expect(state().subtitle.state).toBe("cleared");
    });

    it("#4c 消去より前に取得を始めた状態(消去前の live)で、消去を上書きしない", async () => {
      const { inner, fake } = await liveEngine();
      await state().startWhisper(whisperCli);
      await inner.pushSubtitle(subtitle("w1", "消去前の字幕"));
      const gate = deferred<void>();
      fake.getWhisperStatus = () => {
        // エンジンは呼ばれた時点の状態を返し、応答だけが遅れる
        const snap = inner.getWhisperStatus();
        return gate.promise.then(() => snap);
      };
      const polling = state().pollLive();
      await state().clearSubtitle();
      gate.resolve();
      await polling;
      expect(state().subtitle.state).toBe("cleared");
      expect(state().whisperStatus?.liveSubtitle).toMatchObject({ state: "live", entry: { id: "w1" } });
    });

    it("#5 チャット状態の取得が失敗し続けても、自動字幕の状態と字幕表示は反映する", async () => {
      const { inner, fake } = await liveEngine();
      await state().startWhisper(whisperCli);
      fake.getChatStatus = () => Promise.reject("chat down");
      const getProject = vi.spyOn(fake, "getProject");
      await inner.pushSubtitle(subtitle("w1", "新着"));
      await inner.stopWhisperSubtitles();
      await state().pollLive();
      expect(state().whisperStatus?.running).toBe(false);
      expect(getProject).toHaveBeenCalled();
      expect(state().subtitle).toMatchObject({ state: "live", entry: { id: "w1" } });

      // getProject も失敗していても、liveSubtitle だけで表示と履歴を揃える
      getProject.mockRejectedValue("boom");
      await inner.pushSubtitle(subtitle("w2", "次の字幕"));
      await state().pollLive();
      expect(state().subtitle).toMatchObject({ state: "live", entry: { id: "w2" } });
      expect(state().project.subtitles.map((s) => s.id)).toContain("w2");
    });

    it("#6 後から始めた pollLive が先に返っても、遅れて届いた古い応答で字幕を巻き戻さない", async () => {
      const { inner, fake } = await liveEngine();
      await state().startWhisper(whisperCli);
      await inner.pushSubtitle(subtitle("A", "一本目"));
      const gate = deferred<void>();
      let calls = 0;
      fake.getWhisperStatus = () => {
        // エンジンは呼ばれた時点の状態を返し、最初の応答だけが遅れる
        const snap = inner.getWhisperStatus();
        return calls++ === 0 ? gate.promise.then(() => snap) : snap;
      };
      const older = state().pollLive();
      await inner.pushSubtitle(subtitle("B", "二本目"));
      await state().pollLive();
      expect(state().subtitle).toMatchObject({ state: "live", entry: { id: "B" } });
      gate.resolve();
      await older;
      expect(state().subtitle).toMatchObject({ state: "live", entry: { id: "B" } });
    });

    it("#7 最初の取り込み前に続けて確定した字幕 A, B は、履歴で [B, A] に逆転しない", async () => {
      const { inner } = await liveEngine();
      await state().startWhisper(whisperCli);
      await inner.pushSubtitle(subtitle("A", "一本目"));
      await inner.pushSubtitle(subtitle("B", "二本目"));
      await state().pollLive();
      expect(state().subtitle).toMatchObject({ state: "live", entry: { id: "B" } });
      const ids = state().project.subtitles.map((s) => s.id);
      expect(ids.filter((id) => id === "A" || id === "B")).toEqual(["A", "B"]);
      expect(ids).toEqual((await inner.getProject()).subtitles.map((s) => s.id));
    });

    it("#8 消去の送信中に新着が届き自動字幕が止まっても、消去の完了後にもう一度取り込んで表示を揃える", async () => {
      const { inner, fake } = await liveEngine();
      await state().startWhisper(whisperCli);
      await inner.pushSubtitle(subtitle("A", "消去前の字幕"));
      await state().pollLive();
      const gate = deferred<void>();
      const engineCleared = deferred<void>();
      fake.clearSubtitle = async () => {
        // エンジンは消去を済ませたが、応答が届く前に新着と停止が起きる
        await inner.clearSubtitle();
        engineCleared.resolve();
        await gate.promise;
      };
      const getWhisperStatus = vi.spyOn(fake, "getWhisperStatus");
      const clearing = state().clearSubtitle();
      await engineCleared.promise;
      await inner.pushSubtitle(subtitle("B", "消去後の新着"));
      await inner.stopWhisperSubtitles();
      const polling = state().pollLive();
      await vi.waitFor(() => expect(getWhisperStatus).toHaveBeenCalled());
      gate.resolve();
      await Promise.all([clearing, polling]);
      expect(state().whisperStatus?.running).toBe(false);
      // 送信中に取った liveSubtitle は捨てたので、取り込みを続けて次の周期で揃える
      expect(needsLivePolling(state())).toBe(true);
      await state().pollLive();
      expect(state().subtitle).toMatchObject({ state: "live", entry: { id: "B" } });
      expect(needsLivePolling(state())).toBe(false);
    });

    it("#9 自動字幕の停止後に消去が失敗したら、表示を消去前に戻す", async () => {
      const { inner, fake } = await liveEngine();
      await state().startWhisper(whisperCli);
      await inner.pushSubtitle(subtitle("A", "残る字幕"));
      await state().stopWhisper();
      expect(state().subtitle).toMatchObject({ state: "live", entry: { id: "A" } });
      fake.clearSubtitle = () => Promise.reject("boom");
      await state().clearSubtitle();
      expect(state().subtitle).toMatchObject({ state: "live", entry: { id: "A" } });
      expect((await inner.getWhisperStatus()).liveSubtitle).toMatchObject({ state: "live", entry: { id: "A" } });
      expect(needsLivePolling(state())).toBe(false);
    });

    it("#10 同時に 2 回消去してどちらも失敗しても、表示は消去前の live(A) のまま", async () => {
      const { inner, fake } = await liveEngine();
      await state().startWhisper(whisperCli);
      await inner.pushSubtitle(subtitle("A", "残る字幕"));
      await state().stopWhisper();
      expect(state().subtitle).toMatchObject({ state: "live", entry: { id: "A" } });
      fake.clearSubtitle = () => Promise.reject("boom");
      await Promise.all([state().clearSubtitle(), state().clearSubtitle()]);
      expect(state().subtitle).toMatchObject({ state: "live", entry: { id: "A" } });
      expect((await inner.getWhisperStatus()).liveSubtitle).toMatchObject({ state: "live", entry: { id: "A" } });
    });

    it("#11 取得の開始直後に始めた消去が失敗しても、取り込みを続けて次の周期で live(B) に揃える", async () => {
      const { inner, fake } = await liveEngine();
      await state().startWhisper(whisperCli);
      await inner.pushSubtitle(subtitle("A", "一本目"));
      await state().pollLive();
      expect(state().subtitle).toMatchObject({ state: "live", entry: { id: "A" } });
      await inner.pushSubtitle(subtitle("B", "二本目"));
      await inner.stopWhisperSubtitles();
      fake.clearSubtitle = () => Promise.reject("boom");
      // pollLive が先に印を取り、その後の消去で印が古くなる
      await Promise.all([state().pollLive(), state().clearSubtitle()]);
      expect(state().whisperStatus?.running).toBe(false);
      expect(needsLivePolling(state())).toBe(true);
      await state().pollLive();
      expect(state().subtitle).toMatchObject({ state: "live", entry: { id: "B" } });
      expect(needsLivePolling(state())).toBe(false);
    });
  });

  it("話者は JSON を往復しても残る", async () => {
    await api.pushSubtitle(subtitle("s1", "こんにちは"));
    const restored = parseProject(await api.exportProjectJson());
    expect(restored.subtitles[0]!.speaker).toBe("配信者");
  });
});

describe("音声入力の検出", () => {
  it("アプリ・マイク・システム音声を一覧する", async () => {
    useStudio.setState({ audioTargets: [] });
    await state().refreshAudioTargets();
    expect(state().audioTargets.map((t) => [t.name, t.kind])).toEqual([
      ["Discord", "application"],
      ["Game Audio", "system_audio"],
      ["USB Mic", "microphone"],
    ]);
    expect(state().pending.targets).toBe(false);
  });

  it("検出に失敗しても起動し、通知する", async () => {
    await resetStudio({
      ...createBrowserApi(),
      listAudioTargets: () => Promise.reject("pactl not found"),
      getChatStatus: () => Promise.reject("x"),
      getWhisperStatus: () => Promise.reject("y"),
    });
    expect(state().status).toBe("ready");
    expect(state().audioTargets).toEqual([]);
    expect(state().toasts.at(-1)?.message).toContain("pactl not found");
  });

  it("割り当ては指定・アプリ名・種類をエンジンに反映し、解除もできる", async () => {
    const [discord, , mic] = state().audioTargets;
    await state().addAudio("BGM", "virtual");
    const id = state().project.audio_sources.at(-1)!.id;
    const saved = async () => (await engine()).audio_sources.find((s) => s.id === id)!;

    state().bindAudioTarget(id, discord!);
    await flushWrites();
    expect(await saved()).toMatchObject({
      kind: "application",
      app_name: "Discord",
      device_spec: "virtual:discord",
    });
    state().bindAudioTarget(id, mic!);
    await flushWrites();
    expect(await saved()).toMatchObject({ kind: "microphone", app_name: null, device_spec: "virtual:usb-mic" });

    state().bindAudioTarget(id, null);
    await flushWrites();
    expect(await saved()).not.toHaveProperty("device_spec");
    expect((await saved()).app_name).toBeNull();
  });

  it("検出した入力を新しいトラックとして追加し、JSON を往復できる", async () => {
    const count = state().project.audio_sources.length;
    await state().addAudioSourceFromTarget(state().audioTargets[0]!);
    expect(state().project.audio_sources).toHaveLength(count + 1);
    const added = parseProject(await api.exportProjectJson()).audio_sources.at(-1)!;
    expect(added).toMatchObject({
      name: "Discord",
      kind: "application",
      app_name: "Discord",
      device_spec: "virtual:discord",
    });
  });

  it("device_spec は制御文字と前後の空白を除き、空なら項目ごと落とす", async () => {
    state().patchAudio("mic", { device_spec: " pulse:mic\u0007 " });
    await flushWrites();
    expect((await engine()).audio_sources[0]!.device_spec).toBe("pulse:mic");
    state().patchAudio("mic", { device_spec: "  " });
    await flushWrites();
    expect((await engine()).audio_sources[0]).not.toHaveProperty("device_spec");
  });
});

it("映像入力の候補を読み込み、新しいソースをプロジェクトに保存する", async () => {
  expect(state().videoTargets).toEqual(await api.listVideoTargets());
  for (const kind of ["window", "image", "media", "browser"] as const) {
    await state().addLayer(kind);
    const id = state().selectedLayerId!;
    expect((await engine()).slides[0]!.layers.find((l) => l.id === id)?.kind.kind).toBe(kind);
  }
  state().patchLayer(state().selectedLayerId!, (layer) => ({
    ...layer, kind: { kind: "browser", url: "file://test", width: 20, height: 4000, fps: 0, css: "" },
  }));
  await flushWrites();
  const layer = (await engine()).slides[0]!.layers.find((l) => l.id === state().selectedLayerId);
  expect(layer?.kind).toMatchObject({ url: "", width: 64, height: 3840, fps: 1 });
});

it("samples Program independently and keeps coalesced edits on their side of the take", async () => {
  await useGameStream();
  const cameraX = (now?: number) =>
    programSlide(state(), now)!.slide.layers.find((l) => l.id === "camera")!.transform.x;
  const move = (x: number) => state().patchLayer("camera", (l) => ({
    ...l, transform: { ...l.transform, x },
  }));
  const start = cameraX();
  await state().toggleStudioMode();
  move(200);
  expect(cameraX()).toBe(start);
  const take = state().transitionToProgram({ duration_ms: 1000, easing: "linear" });
  move(400);
  await take;
  await flushWrites();
  const { startedAt } = state().programTransition!;
  expect(cameraX(startedAt + 500)).toBeCloseTo((start + 200) / 2);
  expect(cameraX(startedAt + 1000)).toBeCloseTo(200);
  await state().transitionToProgram({ duration_ms: 0 });
  expect(state().programTransition).toBeNull();
  expect(cameraX()).toBe(400);
  await state().applyPreset("talk_camera");
  expect(programSlide(state())!.slide).toEqual(state().project.slides[0]);
  await state().toggleStudioMode();
  expect(programSlide(state())).toEqual(displaySlide(state()));
});

it("compares frozen saved content independently of names, progress and serialization defaults", async () => {
  await useGameStream();
  await state().toggleStudioMode();
  const mode = state().studioMode;
  const saved = mode.programSlide!;
  const layer = saved.layers[0]!;
  const preview = structuredClone(saved);
  preview.name = "Renamed";
  preview.transition.kind = "magic_move";
  preview.transition.fade_color = [0, 0, 0];
  preview.layers[0] = { ...layer, filters: [], transform: Object.fromEntries(
    Object.entries(layer.transform).reverse(),
  ) as typeof layer.transform };
  Object.freeze(preview.layers);
  Object.freeze(preview.transition);
  Object.freeze(preview);
  Object.freeze(saved);
  expect(studioStatus(preview, { ...mode, transitioning: true })).toBe("同期済み");
  expect(studioStatus({ ...preview, id: "other" }, mode)).toBe("別シーン選択中");
  for (const patch of [
    { background: "#abcdef" },
    { layers: [...preview.layers].reverse() },
    { layers: [{ ...layer, transform: { ...layer.transform, x: layer.transform.x + 1 } }, ...preview.layers.slice(1)] },
    { transition: { ...preview.transition, duration_ms: 1234 } },
    { transition: { ...preview.transition, kind: "cut" as const } },
    { transition: { ...preview.transition, fade_color: [1, 2, 3] as [number, number, number] } },
  ]) {
    expect(studioStatus({ ...preview, ...patch }, mode)).toBe("未送出の変更あり");
  }
  expect(studioStatus(null, mode)).toBeNull();
  expect(studioStatus(preview, { ...mode, enabled: false })).toBeNull();
  expect(studioStatus(preview, { ...mode, programSlide: null })).toBeNull();
});

it("samples the one-shot Fade across queued edits and reconciles the completed swap", async () => {
  vi.useFakeTimers();
  try {
    const [a, b] = state().project.slides;
    await state().toggleStudioMode();
    await state().selectSlide(b!.id);
    state().updateTransition({ kind: "cut", easing: "linear", duration_ms: 900 });
    const take = state().transitionToProgram({ ...QUICK_FADE, swap: true });
    state().updateTransition({ duration_ms: 700 });
    await take;
    await flushWrites();
    const { startedAt, timing } = state().programTransition!;
    expect(timing).toMatchObject({ ...QUICK_FADE, easing: "linear" });
    expect(programSlide(state(), startedAt + 150)).toMatchObject({ blend: { progress: 0.5 } });
    expect(state().studioMode.programSlide!.transition).toMatchObject({ kind: "cut", duration_ms: 900 });
    expect((await engine()).slides[1]!.transition.duration_ms).toBe(700);
    await vi.advanceTimersByTimeAsync(299);
    expect(state().currentSlideId).toBe(b!.id);
    await vi.advanceTimersByTimeAsync(1);
    await flushWrites();
    expect(state()).toMatchObject({ currentSlideId: a!.id, selectedLayerId: null, transition: null, programTransition: null });
    await state().transitionToProgram({ duration_ms: 0, swap: true });
    expect(state().currentSlideId).toBe(b!.id);
  } finally {
    vi.useRealTimers();
  }
});

it.each(["instant", "animated", "replace", "supersede"])("ignores stale swap selection after %s", async scenario => {
  vi.useFakeTimers();
  try {
    const [, b, c] = state().project.slides;
    await state().toggleStudioMode();
    await state().selectSlide(b!.id);
    const gate = deferred<void>();
    const entered = deferred<void>();
    const delay = async <T,>(value: T) => {
      entered.resolve();
      await gate.promise;
      return value;
    };
    if (scenario === "instant") {
      const original = api.transitionToProgram;
      vi.spyOn(api, "transitionToProgram").mockImplementationOnce(async (...args) => delay(await original(...args)));
    } else if (scenario === "animated") {
      const original = api.getStudioMode;
      vi.spyOn(api, "getStudioMode").mockImplementationOnce(async () => delay(await original()));
    }
    const take = state().transitionToProgram({ duration_ms: scenario === "instant" ? 0 : 300, kind: "fade", swap: true });
    if (scenario !== "instant") await take;
    if (scenario === "replace") {
      await state().applyPreset("talk_camera");
    } else if (scenario === "supersede") {
      await state().transitionToProgram({ duration_ms: 0 });
    } else {
      if (scenario === "animated") await vi.advanceTimersByTimeAsync(300);
      await entered.promise;
      const select = state().selectSlide(c!.id);
      gate.resolve();
      await Promise.all([take, select]);
    }
    await vi.advanceTimersByTimeAsync(300);
    await flushWrites();
    const expected = scenario === "replace" ? state().project.slides[0] : scenario === "supersede" ? b : c;
    expect(state().currentSlideId).toBe(expected!.id);
    expect(state().studioMode.programSlideId).toBe(scenario === "replace" ? expected!.id : b!.id);
    expect(state().programTransition).toBeNull();
  } finally {
    vi.useRealTimers();
  }
});

describe("Studio swap completion", () => {
  async function startFade(preview = state().project.slides[1]!.id) {
    const previous = state().project.slides[0]!.id;
    await state().toggleStudioMode();
    await state().selectSlide(preview);
    await state().transitionToProgram({ ...QUICK_FADE, swap: true });
    return { previous, preview };
  }

  async function delaySwapResponse(gate: ReturnType<typeof deferred<void>>, previous: string, preview: string) {
    const read = api.getStudioMode;
    const entered = deferred<void>();
    vi.spyOn(api, "getStudioMode").mockImplementationOnce(async () => {
      const mode = await read();
      entered.resolve();
      await gate.promise;
      return mode;
    });
    await vi.advanceTimersByTimeAsync(300);
    await entered.promise;
    expect(await read()).toMatchObject({ selectedSlideId: previous, programSlideId: preview, transitioning: false });
    expect(state().currentSlideId).toBe(preview);
  }

  it.each([false, true])("keeps Cut ahead of a later selection during a Fade swap (failed undo: %s)", async (undoFails) => {
    vi.useFakeTimers();
    try {
      const [a, , c] = state().project.slides;
      if (undoFails) await state().renameSlide(a!.id, "Renamed");
      const { preview } = await startFade();
      const next = c!.id;
      const replace = vi.spyOn(api, "replaceSlides");
      if (undoFails) replace.mockRejectedValueOnce(new Error("Undo failed"));

      const undo = undoFails ? state().undo() : undefined;
      await Promise.all([state().transitionToProgram({ duration_ms: 0 }), state().selectSlide(next)]);
      await undo;

      if (undoFails) expect(replace).toHaveBeenCalledWith(expect.any(Array), a!.id);
      expect(state()).toMatchObject({ currentSlideId: next, studioMode: { programSlideId: preview } });
      expect(await api.getStudioMode()).toMatchObject({ selectedSlideId: next, programSlideId: preview });
    } finally {
      vi.useRealTimers();
    }
  });

  it("keeps a queued Preview selection through a wait-only macro after a Cut swap", async () => {
    const [a, b, c] = state().project.slides;
    const waitId = "preview-wait";
    await state().upsertStudioMacro({ id: waitId, name: "Wait", steps: [{ type: "delay", ms: 10 }] });
    await state().toggleStudioMode();
    await state().selectSlide(b!.id);
    expect(state().studioMode.programSlideId).toBe(a!.id);

    await Promise.all([
      state().transitionToProgram({ duration_ms: 0, swap: true }),
      state().runStudioMacro(waitId),
      state().selectSlide(c!.id),
    ]);

    expect(await api.getStudioMode()).toMatchObject({ selectedSlideId: c!.id, programSlideId: b!.id });
    expect(state().currentSlideId).toBe(c!.id);

    await state().transitionToProgram({ duration_ms: 0 });
    expect(state().studioMode.programSlideId).toBe(c!.id);
    expect(await api.getStudioMode()).toMatchObject({ selectedSlideId: c!.id, programSlideId: c!.id });
  });

  it("runs and syncs a slide-switch macro when its initial Studio Mode read fails", async () => {
    const [, b, c] = state().project.slides;
    const macroId = "preview-next";
    await state().upsertStudioMacro({
      id: macroId,
      name: "Select next Preview",
      steps: [{ type: "switch_slide", slide_id: c!.id }],
    });
    await state().toggleStudioMode();
    await state().selectSlide(b!.id);
    vi.spyOn(api, "getStudioMode").mockRejectedValueOnce(new Error("Studio Mode unavailable"));

    expect(await state().runStudioMacro(macroId)).toBe(1);
    expect(state().currentSlideId).toBe(c!.id);
    expect(await api.getStudioMode()).toMatchObject({ selectedSlideId: c!.id });
  });

  it("settles a 300 ms Fade swap while a 1200 ms wait-only macro is still running", async () => {
    vi.useFakeTimers();
    try {
      const macroId = "long-preview-wait";
      await state().upsertStudioMacro({ id: macroId, name: "Wait", steps: [{ type: "delay", ms: 1200 }] });
      const { previous, preview } = await startFade();
      expect(state()).toMatchObject({ currentSlideId: preview, studioMode: { transitioning: true } });

      const macro = state().runStudioMacro(macroId);
      try {
        await vi.advanceTimersByTimeAsync(800);
        expect(await api.getStudioMode()).toMatchObject({ selectedSlideId: previous, transitioning: false });
        expect(state()).toMatchObject({ currentSlideId: previous, studioMode: { transitioning: false } });
      } finally {
        await vi.advanceTimersByTimeAsync(400);
        await macro;
      }
    } finally {
      vi.useRealTimers();
    }
  });

  it("settles a Fade swap when it finishes during a wait-only macro's initial Studio Mode read", async () => {
    vi.useFakeTimers();
    try {
      const macroId = "long-preview-wait";
      await state().upsertStudioMacro({ id: macroId, name: "Wait", steps: [{ type: "delay", ms: 1200 }] });
      const { previous, preview } = await startFade();
      expect(state()).toMatchObject({ currentSlideId: preview, studioMode: { transitioning: true } });

      await vi.advanceTimersByTimeAsync(285);
      const read = api.getStudioMode;
      vi.spyOn(api, "getStudioMode").mockImplementationOnce(async () => {
        const mode = await read();
        await new Promise<void>(resolve => setTimeout(resolve, 40));
        return mode;
      });
      const macro = state().runStudioMacro(macroId);
      try {
        await vi.advanceTimersByTimeAsync(800 - 285);
        expect(await api.getStudioMode()).toMatchObject({ selectedSlideId: previous, transitioning: false });
        expect(state()).toMatchObject({ currentSlideId: previous, studioMode: { transitioning: false } });
      } finally {
        await vi.advanceTimersByTimeAsync(285 + 40 + 1200 - 800);
        await macro;
      }
    } finally {
      vi.useRealTimers();
    }
  });

  it("keeps a queued Preview selection through a 400 ms wait macro during a 300 ms Fade swap", async () => {
    vi.useFakeTimers();
    try {
      const [a, b, c] = state().project.slides;
      const macroId = "preview-wait";
      await state().upsertStudioMacro({ id: macroId, name: "Wait", steps: [{ type: "delay", ms: 400 }] });
      await state().toggleStudioMode();
      await state().selectSlide(b!.id);

      const operations = Promise.all([
        state().transitionToProgram({ kind: "fade", duration_ms: 300, swap: true }),
        state().runStudioMacro(macroId),
        state().selectSlide(c!.id),
      ]);
      await vi.advanceTimersByTimeAsync(300);
      expect(await api.getStudioMode()).toMatchObject({ selectedSlideId: a!.id, programSlideId: b!.id });
      await vi.advanceTimersByTimeAsync(100);
      await operations;

      expect(state().currentSlideId).toBe(c!.id);
      expect(await api.getStudioMode()).toMatchObject({ selectedSlideId: c!.id, programSlideId: b!.id });

      await state().transitionToProgram({ duration_ms: 0 });
      expect(state().studioMode.programSlideId).toBe(c!.id);
      expect(await api.getStudioMode()).toMatchObject({ selectedSlideId: c!.id, programSlideId: c!.id });
    } finally {
      vi.useRealTimers();
    }
  });

  it("keeps a queued Preview selection ahead of a slide-switch macro refresh", async () => {
    const [a, b, c] = state().project.slides;
    const macroId = "preview-next";
    await state().upsertStudioMacro({
      id: macroId,
      name: "Select next Preview",
      steps: [{ type: "switch_slide", slide_id: b!.id }],
    });
    expect(state().currentSlideId).toBe(a!.id);

    const [steps] = await Promise.all([state().runStudioMacro(macroId), state().selectSlide(c!.id)]);

    expect(steps).toBe(1);
    expect(state().currentSlideId).toBe(c!.id);
    expect(await api.getStudioMode()).toMatchObject({ selectedSlideId: c!.id });
  });

  it("keeps the macro-selected Preview through a wait-only macro between Cuts during a Fade swap", async () => {
    vi.useFakeTimers();
    try {
      const next = state().project.slides[2]!.id;
      const macroId = "preview-next";
      await state().upsertStudioMacro({
        id: macroId,
        name: "Select next Preview",
        steps: [{ type: "switch_slide", slide_id: next }],
      });
      const waitId = "preview-wait";
      await state().upsertStudioMacro({
        id: waitId,
        name: "Wait",
        steps: [{ type: "delay", ms: 10 }],
      });
      const { preview } = await startFade();
      expect(state().studioMode.transitioning).toBe(true);

      await Promise.all([state().runStudioMacro(macroId), state().transitionToProgram({ duration_ms: 0 })]);
      expect(state()).toMatchObject({ currentSlideId: next, studioMode: { programSlideId: preview } });
      const afterFirstCut = await api.getStudioMode();

      const wait = state().runStudioMacro(waitId);
      await vi.advanceTimersByTimeAsync(10);
      await wait;
      expect(state().currentSlideId).toBe(next);
      expect(afterFirstCut).toMatchObject({ selectedSlideId: next, programSlideId: preview });

      await state().transitionToProgram({ duration_ms: 0 });
      expect(state()).toMatchObject({ currentSlideId: next, studioMode: { programSlideId: next } });
      expect(await api.getStudioMode()).toMatchObject({ selectedSlideId: next, programSlideId: next });
    } finally {
      vi.useRealTimers();
    }
  });

  it("shows the engine's selected slide when leaving Studio Mode during a delayed swap response", async () => {
    vi.useFakeTimers();
    const gate = deferred<void>();
    try {
      const { previous, preview } = await startFade();
      await state().addLayer("text");
      expect(state().selectedLayerId).not.toBeNull();
      await delaySwapResponse(gate, previous, preview);

      const exit = state().toggleStudioMode();
      gate.resolve();
      await exit;

      expect(await api.getStudioMode()).toMatchObject({ enabled: false, selectedSlideId: previous });
      expect(state().studioMode.enabled).toBe(false);
      expect(state()).toMatchObject({ currentSlideId: previous, selectedLayerId: null, transition: null, programTransition: null });
      expect(programSlide(state())?.slide.id).toBe(previous);
    } finally {
      gate.resolve();
      vi.useRealTimers();
    }
  });

  it("reconciles a completed swap when leaving Studio Mode fails before it applies", async () => {
    vi.useFakeTimers();
    const swapResponse = deferred<void>();
    const exitResponse = deferred<void>();
    const exitEntered = deferred<void>();
    try {
      const { previous, preview } = await startFade();
      await delaySwapResponse(swapResponse, previous, preview);
      const setMode = vi.spyOn(api, "setStudioMode").mockImplementationOnce(async () => {
        exitEntered.resolve();
        await exitResponse.promise;
        throw new Error("Studio Mode exit failed");
      });

      const exit = state().toggleStudioMode();
      swapResponse.resolve();
      await exitEntered.promise;
      expect(setMode).toHaveBeenCalledWith(false);
      expect(state().currentSlideId).toBe(preview);
      exitResponse.resolve();
      await exit;

      const mode = await api.getStudioMode();
      expect(mode).toMatchObject({ enabled: true, selectedSlideId: previous, programSlideId: preview });
      const displayedPreview = state().currentSlideId;
      const displayedMode = state().studioMode;
      await state().transitionToProgram({ duration_ms: 0 });

      expect((await api.getStudioMode()).programSlideId).toBe(displayedPreview);
      expect(displayedPreview).toBe(previous);
      expect(displayedMode).toEqual(mode);
    } finally {
      swapResponse.resolve();
      exitResponse.resolve();
      vi.useRealTimers();
    }
  });

  it("reconciles an in-flight Fade swap after leaving Studio Mode fails", async () => {
    vi.useFakeTimers();
    try {
      const { previous, preview } = await startFade();
      const setMode = vi.spyOn(api, "setStudioMode").mockRejectedValueOnce(new Error("Studio Mode exit failed"));

      expect(state().studioMode.transitioning).toBe(true);
      await state().toggleStudioMode();
      expect(setMode).toHaveBeenCalledWith(false);
      expect(state()).toMatchObject({ currentSlideId: preview, studioMode: { enabled: true, transitioning: true } });

      await vi.advanceTimersByTimeAsync(350);
      await flushWrites();
      expect(await api.getStudioMode()).toMatchObject({ selectedSlideId: previous, transitioning: false });
      expect(state()).toMatchObject({ currentSlideId: previous, programTransition: null });
    } finally {
      vi.useRealTimers();
    }
  });

  it.each(["reselecting Preview", "selecting another slide"])("reconciles an in-flight Fade swap after %s fails", async (selection) => {
    vi.useFakeTimers();
    try {
      const { previous, preview } = await startFade();
      const target = selection === "reselecting Preview" ? preview : state().project.slides[2]!.id;
      const select = vi.spyOn(api, "selectSlide").mockRejectedValueOnce(new Error("Slide selection failed"));

      expect(state().studioMode.transitioning).toBe(true);
      await state().selectSlide(target);
      expect(select).toHaveBeenCalledWith(target);

      await vi.advanceTimersByTimeAsync(350);
      await flushWrites();
      expect(await api.getStudioMode()).toMatchObject({ selectedSlideId: previous, programSlideId: preview, transitioning: false });
      expect(state()).toMatchObject({ currentSlideId: previous, programTransition: null });

      await state().transitionToProgram({ duration_ms: 0 });
      expect(state().studioMode.programSlideId).toBe(previous);
      expect(await api.getStudioMode()).toMatchObject({ selectedSlideId: previous, programSlideId: previous });
    } finally {
      vi.useRealTimers();
    }
  });

  it("keeps the displayed Preview for the next Cut when deleting the swapped-to slide", async () => {
    vi.useFakeTimers();
    const gate = deferred<void>();
    try {
      const [a, c, b] = state().project.slides;
      const { previous, preview } = await startFade(b!.id);
      await delaySwapResponse(gate, previous, preview);

      const deletion = state().deleteSlide(a!.id);
      gate.resolve();
      await deletion;

      expect((await engine()).slides.map(slide => slide.id)).toEqual([c!.id, preview]);
      expect(state().currentSlideId).toBe(preview);
      expect((await api.getStudioMode()).selectedSlideId).toBe(preview);
      await state().transitionToProgram({ duration_ms: 0 });
      expect(state().studioMode.programSlideId).toBe(preview);
      expect(await api.getStudioMode()).toMatchObject({ selectedSlideId: preview, programSlideId: preview });
    } finally {
      gate.resolve();
      vi.useRealTimers();
    }
  });

  it("keeps selection aligned when deleting the swapped-to slide during Studio Mode exit", async () => {
    vi.useFakeTimers();
    const swapResponse = deferred<void>();
    const exitResponse = deferred<void>();
    const exitEntered = deferred<void>();
    try {
      const [a, c, b] = state().project.slides;
      const { previous, preview } = await startFade(b!.id);
      await delaySwapResponse(swapResponse, previous, preview);
      const setMode = api.setStudioMode;
      vi.spyOn(api, "setStudioMode").mockImplementationOnce(async enabled => {
        const mode = await setMode(enabled);
        exitEntered.resolve();
        await exitResponse.promise;
        return mode;
      });

      const exit = state().toggleStudioMode();
      swapResponse.resolve();
      await exitEntered.promise;
      expect(await api.getStudioMode()).toMatchObject({ enabled: false, selectedSlideId: a!.id });
      expect(state()).toMatchObject({ currentSlideId: b!.id, pending: { studio: true } });
      const deletion = state().deleteSlide(a!.id);
      exitResponse.resolve();
      await Promise.all([exit, deletion]);

      expect((await engine()).slides.map(slide => slide.id)).toEqual([c!.id, b!.id]);
      expect(state().studioMode.enabled).toBe(false);
      expect((await api.getStudioMode()).selectedSlideId).toBe(state().currentSlideId);
    } finally {
      swapResponse.resolve();
      exitResponse.resolve();
      vi.useRealTimers();
    }
  });

  it("Cuts the displayed Preview while the engine's completed swap response is delayed", async () => {
    vi.useFakeTimers();
    const gate = deferred<void>();
    try {
      const { previous, preview } = await startFade();
      const read = api.getStudioMode;
      vi.spyOn(api, "getStudioMode").mockImplementationOnce(async () => {
        const mode = await read();
        await gate.promise;
        return mode;
      });
      await vi.advanceTimersByTimeAsync(300);
      expect((await read()).selectedSlideId).toBe(previous);
      expect(state().currentSlideId).toBe(preview);
      const cut = state().transitionToProgram({ duration_ms: 0 });
      gate.resolve();
      await cut;
      expect(state().currentSlideId).toBe(preview);
      expect(state().studioMode.programSlideId).toBe(preview);
      expect(await read()).toMatchObject({ selectedSlideId: preview, programSlideId: preview });
    } finally {
      gate.resolve();
      vi.useRealTimers();
    }
  });

  it("reconciles a lost swap response before the next Cut", async () => {
    vi.useFakeTimers();
    try {
      const { previous } = await startFade();
      const read = api.getStudioMode;
      vi.spyOn(api, "getStudioMode").mockImplementationOnce(async () => {
        await read();
        throw new Error("lost response");
      });
      await vi.advanceTimersByTimeAsync(300);
      expect((await read()).selectedSlideId).toBe(previous);
      await vi.advanceTimersByTimeAsync(100);
      await flushWrites();
      expect(state().currentSlideId).toBe(previous);
      await state().transitionToProgram({ duration_ms: 0 });
      expect(state().studioMode.programSlideId).toBe(previous);
    } finally {
      vi.useRealTimers();
    }
  });

  it.each([false, true])("reconciles the Fade swap after Cut's internal selection fails (recovery read fails: %s)", async (readFails) => {
    vi.useFakeTimers();
    try {
      const { previous, preview } = await startFade();
      const select = vi.spyOn(api, "selectSlide").mockRejectedValueOnce(new Error("Preview selection failed"));
      const take = vi.spyOn(api, "transitionToProgram");
      if (readFails) vi.spyOn(api, "getStudioMode").mockRejectedValueOnce(new Error("State read failed"));

      await state().transitionToProgram({ duration_ms: 0 });
      expect(select).toHaveBeenCalledWith(preview);
      expect(take).not.toHaveBeenCalled();
      expect(state()).toMatchObject({ currentSlideId: preview, studioMode: { transitioning: true } });

      await vi.advanceTimersByTimeAsync(350);
      await flushWrites();
      const mode = await api.getStudioMode();
      expect(mode).toMatchObject({ selectedSlideId: previous, programSlideId: preview, transitioning: false });
      expect(state()).toMatchObject({ currentSlideId: mode.selectedSlideId, studioMode: mode, programTransition: null });

      const displayedPreview = state().currentSlideId;
      await state().transitionToProgram({ duration_ms: 0 });
      expect(state().studioMode.programSlideId).toBe(displayedPreview);
      expect(await api.getStudioMode()).toMatchObject({ selectedSlideId: displayedPreview, programSlideId: displayedPreview });
    } finally {
      vi.useRealTimers();
    }
  });

  it.each(["undo", "replay"])("reconciles an in-flight Fade swap after %s rejects", async (operation) => {
    vi.useFakeTimers();
    try {
      const { previous, preview } = await startFade(state().project.slides[2]!.id);
      const active = state().programTransition;
      if (operation === "undo") {
        await state().renameSlide(preview, "Renamed");
        vi.spyOn(api, "replaceSlides").mockRejectedValueOnce(new Error("Undo failed"));
        await state().undo();
      } else {
        vi.spyOn(api, "selectSlide").mockRejectedValueOnce(new Error("Replay selection failed"));
        await state().replayTransition();
      }
      expect(state().programTransition).toBe(active);
      expect(state().currentSlideId).toBe(preview);

      await vi.advanceTimersByTimeAsync(350);
      await flushWrites();
      expect(await api.getStudioMode()).toMatchObject({ selectedSlideId: previous, programSlideId: preview });
      expect(state()).toMatchObject({ currentSlideId: previous, programTransition: null });
    } finally {
      vi.useRealTimers();
    }
  });

  it.each(["undo", "redo", "replayTransition"] as const)("Cuts the recovered Preview when %s rejects during a Fade swap", async (operation) => {
    vi.useFakeTimers();
    try {
      const [a, b] = state().project.slides;
      if (operation !== "replayTransition") await state().renameSlide(a!.id, "Renamed");
      if (operation === "redo") await state().undo();
      const { preview } = await startFade(b!.id);
      const failure = new Error("Selection write failed");
      const replace = vi.spyOn(api, "replaceSlides");
      const select = vi.spyOn(api, "selectSlide");
      if (operation === "replayTransition") select.mockRejectedValueOnce(failure);
      else replace.mockRejectedValueOnce(failure);

      await Promise.all([state()[operation](), state().transitionToProgram({ duration_ms: 0 })]);
      await vi.advanceTimersByTimeAsync(400);
      await flushWrites();

      if (operation === "replayTransition") expect(select).toHaveBeenNthCalledWith(1, a!.id);
      else expect(replace).toHaveBeenCalledWith(expect.any(Array), a!.id);
      expect(state()).toMatchObject({ currentSlideId: preview, programTransition: null });
      expect(await api.getStudioMode()).toMatchObject({ selectedSlideId: preview, programSlideId: preview, transitioning: false });

      await state().transitionToProgram({ duration_ms: 0 });
      expect(state().currentSlideId).toBe(preview);
      expect(await api.getStudioMode()).toMatchObject({ selectedSlideId: preview, programSlideId: preview });
    } finally {
      vi.useRealTimers();
    }
  });

  it("reasserts Preview before Cut when undo and its selection read both fail without a swap", async () => {
    const [a, b] = state().project.slides;
    await state().renameSlide(a!.id, "Renamed");
    await state().toggleStudioMode();
    await state().selectSlide(b!.id);
    vi.spyOn(api, "replaceSlides").mockRejectedValueOnce(new Error("Undo failed"));
    vi.spyOn(api, "getStudioMode").mockRejectedValueOnce(new Error("State read failed"));

    await Promise.all([state().undo(), state().transitionToProgram({ duration_ms: 0 })]);

    expect(state().currentSlideId).toBe(a!.id);
    expect(await api.getStudioMode()).toMatchObject({ selectedSlideId: a!.id, programSlideId: a!.id });
  });

  it("reconciles a lost Cut+swap command response before sending the next Cut", async () => {
    const [a, b] = state().project.slides;
    await state().toggleStudioMode();
    await state().selectSlide(b!.id);
    const take = api.transitionToProgram;
    vi.spyOn(api, "transitionToProgram").mockImplementationOnce(async (...args) => {
      await take(...args);
      throw new Error("lost response");
    });

    await state().transitionToProgram({ duration_ms: 0, swap: true });

    const mode = await api.getStudioMode();
    expect(mode).toMatchObject({ enabled: true, selectedSlideId: a!.id, programSlideId: b!.id });
    const displayedPreview = state().currentSlideId;
    const displayedMode = state().studioMode;
    await state().transitionToProgram({ duration_ms: 0 });

    expect((await api.getStudioMode()).programSlideId).toBe(displayedPreview);
    expect(displayedPreview).toBe(mode.selectedSlideId);
    expect(displayedMode).toEqual(mode);
  });

  it("keeps a pending swap when renaming Preview", async () => {
    vi.useFakeTimers();
    try {
      const { previous, preview } = await startFade();
      await state().renameSlide(preview, "Renamed");
      expect(state().currentSlideId).toBe(preview);
      await vi.advanceTimersByTimeAsync(300);
      await flushWrites();
      expect(state().currentSlideId).toBe(previous);
      expect(await api.getStudioMode()).toMatchObject({ selectedSlideId: previous, programSlideId: preview });
      expect((await engine()).slides.find(s => s.id === preview)?.name).toBe("Renamed");
    } finally {
      vi.useRealTimers();
    }
  });
});
