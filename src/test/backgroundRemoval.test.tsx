// F2 (S7) 受け入れテスト: 背景透過フィルタの FE 契約(AC-81〜AC-89)。
// SPEC が固定していない形は次のように定める:
//   proxySize(w, h) => [pw, ph] / heuristicMatte(rgba, w, h) => matte
//   emaStep(state: Uint16Array, raw, q) => 出力 / featherMatte(matte, w, h, r) => matte
//   backgroundMattes(layerId, proxy, pw, ph, filters, tick, states: Map, segment?)
//     => filterPixels の第 5 引数(中身は不透明)。segment(rgba, w, h, matte) は失敗時に throw する。
import { fireEvent, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import { Inspector } from "../components/Inspector";
import { createBrowserApi } from "../lib/browserEngine";
import { effectiveFilters } from "../lib/compositor";
import {
  backgroundMattes, emaStep, featherMatte, featherRadius, filterPixels,
  heuristicMatte, proxySize, smoothingQ,
} from "../lib/filters";
import { presetProject } from "../lib/presets";
import { parseProject, serializeProject } from "../lib/projectJson";
import type { LayerFilter } from "../lib/types";
import { currentSlide, flushWrites, resetStudio, useStudio } from "../store/studio";

type Raw = Record<string, unknown>;

const defaults = {
  mode: "transparent",
  strength: 1,
  edge_feather: 0.25,
  temporal_smoothing: 0.5,
  background_blur: 0.5,
  background_color: "#00b140",
};

function projectJson(filters: string): string {
  const project = JSON.parse(serializeProject(presetProject("game_stream")));
  project.slides[0].layers[0].filters = "__FILTERS__";
  return JSON.stringify(project).replace("\"__FILTERS__\"", filters);
}

const savedFilter = (filters: string): Raw => {
  const project = parseProject(projectJson(filters));
  return JSON.parse(serializeProject(project)).slides[0].layers[0].filters[0].kind as Raw;
};

const load = (fields: string): Raw =>
  savedFilter(`[{"id":"bg","kind":{"type":"background_removal"${fields ? `,${fields}` : ""}}}]`);

const filterJson = (patch: Raw = {}) =>
  JSON.stringify([{ id: "bg", enabled: true, kind: { type: "background_removal", ...defaults, ...patch } }]);

const removal = (patch: Raw = {}): LayerFilter =>
  parseProject(projectJson(filterJson({ edge_feather: 0, temporal_smoothing: 0, ...patch })))
    .slides[0]!.layers[0]!.filters![0]!;

const solid = (count: number, rgba: number[]) =>
  Uint8ClampedArray.from({ length: count * 4 }, (_, i) => rgba[i % 4]!);

function block(): Uint8ClampedArray {
  const data = solid(64, [10, 20, 30, 255]);
  for (let y = 2; y < 6; y++) {
    for (let x = 2; x < 6; x++) data.set([200, 200, 200, 255], (y * 8 + x) * 4);
  }
  return data;
}

const state = () => useStudio.getState();
const selectedLayer = () => currentSlide(state())!.layers.find((layer) => layer.id === state().selectedLayerId)!;
const panel = () => screen.getByRole("region", { name: "フィルタ" });

async function addLayerAndRender(type: "screen" | "privacy") {
  await resetStudio(createBrowserApi());
  await state().addLayer(type);
  render(<Inspector />);
  return userEvent.setup();
}

async function addRemoval() {
  const user = await addLayerAndRender("screen");
  await user.click(within(panel()).getByRole("button", { name: /背景透過/ }));
  return user;
}

const savedRemoval = async (): Promise<Raw> => {
  await flushWrites();
  const project = JSON.parse(await state().api.exportProjectJson());
  for (const slide of project.slides) {
    for (const layer of slide.layers) {
      for (const filter of layer.filters ?? []) {
        if (filter.kind.type === "background_removal") return filter.kind;
      }
    }
  }
  throw new Error("background_removal is not saved");
};

describe("背景透過", () => {
  it("背景透過フィルタは既定値と境界で Rust と同じ正規化をする", () => {
    expect(load("")).toMatchObject(defaults);

    const cases: [string, number, number, number][] = [
      ["strength", 0, 1, 1],
      ["edge_feather", 0, 1, 0.25],
      ["temporal_smoothing", 0, 0.95, 0.5],
      ["background_blur", 0, 1, 0.5],
    ];
    for (const [key, min, max, fallback] of cases) {
      expect(load(`"${key}":-3`)[key], key).toBeCloseTo(min, 6);
      expect(load(`"${key}":7`)[key], key).toBeCloseTo(max, 6);
      // f32 に収まらない値は既定値に戻る
      expect(load(`"${key}":1e39`)[key], key).toBeCloseTo(fallback, 6);
    }

    for (const color of ["#oops", "#1234567", "", "#12345", "123456", "#gggggg"]) {
      expect(load(`"mode":"color","background_color":"${color}"`).background_color, color).toBe("#00b140");
    }
    for (const color of ["#112233", "#AbCdEf"]) {
      const chroma = savedFilter(`[{"id":"k","kind":{"type":"chroma_key","key_color":"${color}"}}]`);
      expect(load(`"background_color":"${color}"`).background_color, color).toBe(chroma.key_color);
    }

    expect(load("\"mode\":\"blur\"").mode).toBe("blur");
    expect(() => load("\"mode\":\"replace\"")).toThrow();
  });

  it("heuristicMatte・emaStep・featherMatte は Rust と同じ参照値を返す", () => {
    expect([...proxySize(8, 8)]).toEqual([8, 8]);
    expect([...proxySize(1920, 1080)]).toEqual([256, 144]);

    const matte = heuristicMatte(block(), 8, 8);
    const expected = Array.from({ length: 64 }, (_, i) => {
      const x = i % 8;
      const y = Math.floor(i / 8);
      const inside = x >= 2 && x < 6 && y >= 2 && y < 6;
      const corner = (x === 2 || x === 5) && (y === 2 || y === 5);
      return inside && !corner ? 255 : 0;
    });
    expect(Array.from(matte)).toEqual(expected);

    expect(smoothingQ(0)).toBe(0);
    expect(smoothingQ(0.5)).toBe(128);
    const ema = new Uint16Array(1);
    expect(Array.from(emaStep(ema, Uint8Array.of(0), 128))).toEqual([0]);
    expect([1, 2, 3].map(() => emaStep(ema, Uint8Array.of(255), 128)[0])).toEqual([128, 191, 223]);

    expect(featherRadius(0, 256, 144)).toBe(0);
    expect(featherRadius(1, 256, 256)).toBe(8);
    const edge = Uint8Array.of(0, 0, 0, 0, 255, 255, 255, 255);
    expect(Array.from(featherMatte(edge, 8, 1, 1))).toEqual([0, 0, 0, 0, 85, 170, 255, 255]);
    expect(Array.from(featherMatte(edge, 8, 1, 0))).toEqual(Array.from(edge));
  });

  it("透過・単色・ぼかしの合成はアルファを増やさず、文脈なしでは恒等になる", () => {
    const source = () => {
      const data = block();
      for (let i = 3; i < data.length; i += 4) data[i] = 200;
      return data;
    };
    // 左半分を背景、右半分を前景にする
    const half = (_: Uint8ClampedArray, w: number, _h: number, matte: Uint8Array) => {
      for (let i = 0; i < matte.length; i++) matte[i] = i % w < w / 2 ? 0 : 255;
    };

    for (const mode of ["transparent", "color", "blur"] as const) {
      const filters = [removal({ mode, background_color: "#ff0000" })];
      const untouched = source();
      filterPixels(untouched, 8, filters);
      expect(Array.from(untouched), `${mode} without context`).toEqual(Array.from(source()));

      const data = source();
      const context = backgroundMattes("l", source(), 8, 8, filters, 1, new Map(), half);
      filterPixels(data, 8, filters, undefined, context);
      const before = source();
      for (let i = 0; i < data.length; i += 4) {
        const background = (i / 4) % 8 < 4;
        expect(data[i + 3]!, mode).toBeLessThanOrEqual(before[i + 3]!);
        if (!background) {
          expect(Array.from(data.slice(i, i + 4)), mode).toEqual(Array.from(before.slice(i, i + 4)));
        } else if (mode === "transparent") {
          expect(data[i + 3]).toBe(0);
          expect(Array.from(data.slice(i, i + 3))).toEqual(Array.from(before.slice(i, i + 3)));
        } else {
          expect(data[i + 3]).toBe(200);
          if (mode === "color") expect(Array.from(data.slice(i, i + 3))).toEqual([255, 0, 0]);
        }
      }
    }
  });

  it("同じ tick と入力ではマットを再計算せず、失敗時は背景を素通ししない", () => {
    const filters = [removal()];
    const states = new Map();
    const segment = vi.fn((_: Uint8ClampedArray, _w: number, _h: number, matte: Uint8Array) => {
      matte.fill(255);
    });
    backgroundMattes("l", block(), 8, 8, filters, 1, states, segment);
    backgroundMattes("l", block(), 8, 8, filters, 1, states, segment);
    backgroundMattes("l", block(), 8, 8, filters, 2, states, segment);
    expect(segment).toHaveBeenCalledTimes(1);
    backgroundMattes("l", solid(64, [1, 2, 3, 255]), 8, 8, filters, 3, states, segment);
    expect(segment).toHaveBeenCalledTimes(2);

    const failing = () => {
      throw new Error("segmenter failed");
    };
    const data = block();
    const context = backgroundMattes("fresh", block(), 8, 8, filters, 1, new Map(), failing);
    filterPixels(data, 8, filters, undefined, context);
    for (let i = 3; i < data.length; i += 4) expect(data[i]).toBe(0);

    // 前回のマットがあれば保持する
    const kept = solid(64, [9, 9, 9, 255]);
    const retained = backgroundMattes("l", solid(64, [9, 9, 9, 255]), 8, 8, filters, 4, states, failing);
    filterPixels(kept, 8, filters, undefined, retained);
    for (let i = 3; i < kept.length; i += 4) expect(kept[i]).toBe(255);
  });

  it("Inspector で背景透過を追加し、モード・強度・フェザーを編集して JSON に保存できる", async () => {
    const user = await addRemoval();
    const group = () => within(panel()).getByRole("group", { name: /^\d+\. 背景透過$/ });
    expect(await savedRemoval()).toMatchObject(defaults);

    await user.selectOptions(within(group()).getByLabelText(/モード/), "color");
    for (const [label, value] of [[/強度/, "0.5"], [/エッジフェザー/, "0.75"]] as const) {
      const input = within(group()).getByLabelText(label) as HTMLInputElement;
      // 範囲入力の目盛りが百分率の場合にも対応する
      const scaled = Number(input.max) > 1 ? String(Number(value) * 100) : value;
      fireEvent.change(input, { target: { value: scaled } });
      fireEvent.blur(input);
    }
    expect(within(group()).getByLabelText(/時間平滑化/)).toBeInTheDocument();
    expect(await savedRemoval()).toMatchObject({ mode: "color", strength: 0.5, edge_feather: 0.75 });

    const json = await state().api.exportProjectJson();
    expect(serializeProject(parseProject(json))).toContain("background_removal");
  });

  it("モードに応じてぼかし量と背景色の入力だけを表示する", async () => {
    const user = await addRemoval();
    const visible = () => [
      within(panel()).queryByLabelText(/ぼかし量/) !== null,
      within(panel()).queryByLabelText(/背景色/) !== null,
    ];
    const mode = () => within(panel()).getByLabelText(/モード/);
    expect(visible()).toEqual([false, false]);
    await user.selectOptions(mode(), "blur");
    expect(visible()).toEqual([true, false]);
    await user.selectOptions(mode(), "color");
    expect(visible()).toEqual([false, true]);
    await user.selectOptions(mode(), "transparent");
    expect(visible()).toEqual([false, false]);
  });

  it("目隠しレイヤーでは背景透過を追加できず、effectiveFilters は空を返す", async () => {
    await addLayerAndRender("privacy");
    expect(screen.queryByRole("button", { name: /背景透過/ })).not.toBeInTheDocument();

    const filters = [removal()];
    const privacy = { ...selectedLayer(), filters };
    expect(effectiveFilters(privacy)).toEqual([]);
    expect(privacy.filters).toHaveLength(1);

    await state().addLayer("screen");
    const plain = { ...selectedLayer(), filters };
    expect(effectiveFilters(plain)).toEqual(filters);
    const blurred = { ...plain, transform: { ...plain.transform, blur_radius: 8 } };
    expect(effectiveFilters(blurred)).toEqual([]);
  });

  it("内蔵の簡易推定であることを status として表示する", async () => {
    await addRemoval();
    const messages = within(panel()).getAllByRole("status").map((node) => node.textContent);
    expect(messages).toContain("内蔵の簡易推定です。背景が単色に近い環境で使えます。");
  });

  it("ブラウザ版エンジンは背景透過付きプロジェクトを書き出して再読込できる", async () => {
    const api = createBrowserApi();
    const input = projectJson(filterJson({ mode: "blur", strength: 0.75 }));
    await api.importProjectJson(input);
    const exported = await api.exportProjectJson();
    expect(exported).toContain("background_removal");
    await api.importProjectJson(exported);
    expect(JSON.parse(await api.exportProjectJson())).toEqual(JSON.parse(exported));
    const project = await api.getProject();
    expect(JSON.stringify(project)).toContain("background_removal");
  });
});
