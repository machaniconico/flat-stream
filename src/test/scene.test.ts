import { filterPixels } from "../lib/filters";
import { describe, expect, it } from "vitest";
import { defaultTransform, filterDefaults, sanitizeLayer, interpolateSlides, PRIVACY_GROUP, sampleTransition } from "../lib/scene";
import type { Layer, Slide } from "../lib/types";

// flat-core の lib.rs tests(privacy_mask_*_mid_transition)と同じ入力・期待値
const mask = (x: number, width: number, corner_radius: number, patch: Partial<Layer["transform"]> = {}): Layer => ({
  id: "mask",
  name: "Mask",
  group_id: PRIVACY_GROUP,
  kind: { kind: "color_card", color: "#262d3a" },
  transform: defaultTransform({ x, y: 0, width, height: 100, corner_radius, ...patch }),
});

const slide = (id: string, layers: Layer[]): Slide => ({
  id,
  name: id,
  background: "#000000",
  layers,
  transition: { duration_ms: 1_000, easing: "linear" },
});

const at = (from: Layer, to: Layer, t: number) => interpolateSlides(slide("a", [from]), slide("b", [to]), t).layers;

it("Spring の 100ms/1000ms は生の進捗 0.1 と同じ位置になる", () => {
  const card = (x: number): Layer => ({ ...mask(x, 100, 0), group_id: null });
  const from = slide("a", [card(0)]);
  const to = slide("b", [card(100)]);
  to.transition.easing = "spring";
  const expected = interpolateSlides(from, to, 0.1);
  for (const rustParity of [undefined, true]) {
    const sampled = sampleTransition(from, to, 100, rustParity);
    expect(sampled).toEqual({ slide: expected, interpolating: true });
    expect(sampled.slide.layers[0]!.transform.x).toBeCloseTo(61.7639, 3);
  }
});

describe("magic move の目隠し(同じ ID で形が変わる遷移)", () => {
  it("角丸 0 -> 50 + 移動でも、遷移中は元の (0,0)-(100,100) を角丸 0 で覆うレイヤーが残る", () => {
    const layers = at(mask(0, 100, 0), mask(200, 100, 50), 0.5);
    expect(layers).toHaveLength(3);
    expect(layers.map((l) => l.id)).toEqual(["mask", "magic-from-mask", "magic-to-mask"]);
    expect(layers.every((l) => l.group_id === PRIVACY_GROUP && l.transform.z_index === 0)).toBe(true);
    const rect = (l: Layer) => {
      const { x, y, width, height, corner_radius } = l.transform;
      return { x, y, width, height, corner_radius };
    };
    expect(layers.map(rect)).toContainEqual({ x: 0, y: 0, width: 100, height: 100, corner_radius: 0 });
    expect(layers.map(rect)).toContainEqual({ x: 200, y: 0, width: 100, height: 100, corner_radius: 50 });
    expect(rect(layers.find((l) => l.id === "magic-from-mask")!)).toEqual({ x: 0, y: 0, width: 100, height: 100, corner_radius: 0 });
    expect(rect(layers.find((l) => l.id === "magic-to-mask")!)).toEqual({ x: 200, y: 0, width: 100, height: 100, corner_radius: 50 });
    // 端点は従来どおり 1 枚
    expect(at(mask(0, 100, 0), mask(200, 100, 50), 1)).toHaveLength(1);
  });

  it("x=-999900 / width=1000000 -> x=200 / width=100 でも遷移元と遷移先の両方がクランプされずに覆われる", () => {
    const layers = at(mask(-999_900, 1_000_000, 0), mask(200, 100, 0), 0.5);
    expect(layers).toHaveLength(3);
    expect(layers.map((l) => l.id)).toEqual(["mask", "magic-from-mask", "magic-to-mask"]);
    expect(layers.every((l) => l.group_id === PRIVACY_GROUP && l.transform.z_index === 0)).toBe(true);
    // 網羅は外接矩形(元の ID)ではなく両端の 2 枚で保証する
    const covers = (left: number, right: number) =>
      layers.some(
        ({ id, group_id, transform: t }) =>
          id !== "mask" &&
          group_id === PRIVACY_GROUP && t.visible && t.opacity === 1 && t.x <= left && t.x + t.width >= right,
      );
    expect(covers(0, 100)).toBe(true);
    expect(covers(200, 300)).toBe(true);
    expect(layers.find((l) => l.id === "magic-from-mask")!.transform).toMatchObject({ x: -999_900, width: 1_000_000 });
    expect(layers.find((l) => l.id === "magic-to-mask")!.transform).toMatchObject({ x: 200, width: 100 });
  });

  it("秘密と目隠しを共に x=-999900 / width=1000000 -> x=200 / width=100 で 50% 補間しても union が幅を保ち x=100..200 を覆う", () => {
    const secret = (x: number, width: number): Layer => ({
      ...mask(x, width, 0),
      id: "secret",
      group_id: null,
      kind: { kind: "color_card", color: "#ff0000" },
    });
    const layers = interpolateSlides(
      slide("a", [secret(-999_900, 1_000_000), mask(-999_900, 1_000_000, 0)]),
      slide("b", [secret(200, 100), mask(200, 100, 0)]),
      0.5,
    ).layers;
    const s = layers.find((l) => l.id === "secret")!.transform;
    expect(s.x + s.width).toBeGreaterThanOrEqual(200);
    const union = layers.find((l) => l.id === "mask")!;
    const u = union.transform;
    expect(union.group_id).toBe(PRIVACY_GROUP);
    expect(u).toMatchObject({ visible: true, opacity: 1, x: -999_900, width: 1_000_200 });
    expect(u.x <= 100 && u.x + u.width >= 200).toBe(true);
    // 秘密の右端まで union 1 枚で覆う
    expect(u.x <= s.x && u.x + u.width >= s.x + s.width).toBe(true);
    expect(
      layers.some((l) => l.group_id === PRIVACY_GROUP && l.transform.x <= 100 && l.transform.x + l.transform.width >= 200),
    ).toBe(true);
  });

  it("両側 privacy で 空 Text -> 不透明 ColorCard なら magic-to- と union は to の ColorCard を保つ", () => {
    const fromMask: Layer = { ...mask(0, 100, 0), kind: { kind: "text", text: "", font_size: 32, color: "#ffffff" } };
    const toMask = mask(200, 100, 0);
    const card = { kind: "color_card", color: "#262d3a" };
    for (const t of [0.01, 0.5, 0.99]) {
      const layers = at(fromMask, toMask, t);
      expect(layers.map((l) => l.id)).toEqual(["mask", "magic-from-mask", "magic-to-mask"]);
      const toSide = layers.find((l) => l.id === "magic-to-mask")!;
      expect(toSide.kind).toEqual(card);
      expect(toSide.group_id).toBe(PRIVACY_GROUP);
      expect(toSide.transform).toMatchObject({ x: 200, width: 100, visible: true, opacity: 1 });
      expect(layers.find((l) => l.id === "mask")!.kind).toEqual(card);
      expect(layers.find((l) => l.id === "magic-from-mask")!.kind).toEqual(fromMask.kind);
    }
    // 同じ形(1 枚)でも union は ColorCard
    const single = at(fromMask, mask(0, 100, 0), 0.99);
    expect(single).toHaveLength(1);
    expect(single[0]!.kind).toEqual(card);
    // 逆向き(ColorCard -> 空 Text)は従来どおり from の ColorCard を保つ
    const reverse = at(toMask, fromMask, 0.99);
    expect(reverse.find((l) => l.id === "mask")!.kind).toEqual(card);
    expect(reverse.find((l) => l.id === "magic-from-mask")!.kind).toEqual(card);
  });

  it("位置・サイズ・角丸・crop が同じなら opacity が変わっても 1 枚のまま", () => {
    const layers = at(mask(10, 100, 8), mask(10, 100, 8, { opacity: 0, z_index: 5 }), 0.5);
    expect(layers).toHaveLength(1);
    expect(layers[0]!.id).toBe("mask");
    expect(layers[0]!.transform).toMatchObject({ x: 10, width: 100, corner_radius: 8, opacity: 1, z_index: 5 });
  });

  it("同じ形の目隠しは遷移中に小さい方の blur_radius を保つ", () => {
    const from = mask(10, 100, 8);
    const to = mask(10, 100, 8, { blur_radius: 80 });
    for (const t of [0.01, 0.5, 0.99]) {
      const layers = at(from, to, t);
      expect(layers).toHaveLength(1);
      expect(layers[0]!.transform.blur_radius).toBe(0);
    }
    expect(at(from, to, 1)[0]!.transform.blur_radius).toBe(80);
  });

  it("字幕を OFF にできる場合も ColorCard が遷移中の目隠しを担う", () => {
    const from: Layer = {
      ...mask(0, 100, 0),
      kind: { kind: "subtitle_overlay", text: "Captions can be switched off", language: "en" },
    };
    for (const x of [0, 200]) {
      const to = mask(x, 100, 0);
      const layers = at(from, to, 0.5);
      expect(layers[0]!.kind).toEqual(to.kind);
      if (x > 0) expect(layers[2]).toMatchObject({ id: "magic-to-mask", kind: to.kind });
    }
  });
});

it("sanitizes nonfinite filter values and switches stacks with Magic Move content", () => {
  const base = { ...mask(0, 100, 0), group_id: null };
  const from = sanitizeLayer({ ...base, filters: [
    { id: "s", enabled: true, kind: { type: "sharpen", amount: NaN } },
    { id: "c", enabled: false, kind: { ...filterDefaults.color_correction, gamma: Infinity } },
  ] });
  expect(from.filters?.map((f) => f.kind)).toEqual([filterDefaults.sharpen, filterDefaults.color_correction]);
  expect(at(from, base, 0.49)[0]?.filters).toEqual(from.filters);
  expect(at(from, base, 0.5)[0]).not.toHaveProperty("filters");
  expect(at(base, from, 0.5)[0]?.filters).toEqual(from.filters);
});

it("applies ordered Canvas filters to RGBA without overwriting alpha", () => {
  const pixels = new Uint8ClampedArray([0, 255, 0, 255, 255, 0, 0, 91]);
  filterPixels(pixels, 2, [
    { id: "k", enabled: true, kind: filterDefaults.chroma_key },
    { id: "c", enabled: true, kind: { ...filterDefaults.color_correction, saturation: -1 } },
    { id: "s", enabled: false, kind: filterDefaults.sharpen },
  ]);
  expect(Array.from(pixels)).toEqual([182, 182, 182, 0, 54, 54, 54, 91]);
  filterPixels(pixels, 2, [{ id: "s", enabled: true, kind: filterDefaults.sharpen }]);
  expect(Array.from(pixels)).toEqual([246, 246, 246, 0, 0, 0, 0, 91]);
});
