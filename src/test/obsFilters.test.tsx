import { fireEvent, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it } from "vitest";
import { AudioMatrix } from "../components/AudioMatrix";
import { Inspector } from "../components/Inspector";
import { SettingsModal } from "../components/SettingsModal";
import { createBrowserApi } from "../lib/browserEngine";
import { backgroundMattes, filterPixels, sourceWindow } from "../lib/filters";
import { textureSettings } from "../lib/localSettings";
import { parseProject } from "../lib/projectJson";
import { filterDefaults } from "../lib/scene";
import type { LayerFilter, LayerFilterKind } from "../lib/types";
import { currentSlide, flushWrites, resetStudio, useStudio } from "../store/studio";

function pixels(values: number[], width: number, ...kinds: LayerFilterKind[]) {
  const data = new Uint8ClampedArray(values);
  filterPixels(data, width, kinds.map((kind, i) => ({ id: String(i), enabled: true, kind })));
  return Array.from(data);
}

it("ルマキーは両端の輝度で元のアルファを滑らかに下げる", () => {
  const row = [0, 64, 128, 191, 255].flatMap((x) => [x, x, x, 180]);
  const result = pixels(row, 5, { type: "luma_key", luma_min: 0.2, luma_max: 0.8,
    luma_min_smooth: 0.1, luma_max_smooth: 0.1 });
  expect(result.filter((_, i) => i % 4 === 3)).toEqual([0, 93, 180, 93, 0]);
  expect(pixels(row, 5, filterDefaults.luma_key)).toEqual(row);
});

it("カラーキーはRGB距離に応じて半透明にする", () => {
  const row = [0, 51, 255].flatMap((x) => [x, x, x, 100]);
  const result = pixels(row, 3, { type: "color_key", key_color: [0, 0, 0], similarity: 0.1, smoothness: 0.2 });
  expect([result[3], result[7], result[11]]).toEqual([0, 50, 100]);
});

it("グレーディングは指定した割合で混ぜ、アルファを保つ", () => {
  expect(pixels([255, 0, 0, 77], 1, { type: "color_grade", preset: "mono", intensity: 0.5 }))
    .toEqual([155, 27, 27, 77]);
});

it("スクロールは両軸を折り返し、後続のCanvas反転を考慮する", () => {
  const row = Array.from({ length: 24 }, (_, i) => i);
  const scroll = { ...filterDefaults.scroll, offset_x: -0.33, offset_y: 0.5 };
  expect(pixels(row, 3, scroll).slice(0, 12)).toEqual([16,17,18,19,20,21,22,23,12,13,14,15]);
  expect(pixels(row, 3, scroll, { ...filterDefaults.flip, horizontal: true }).slice(0, 4)).toEqual([20,21,22,23]);
});

function redForegroundMattes(data: Uint8ClampedArray, filters: LayerFilter[]) {
  return backgroundMattes("cam", data, 8, 2, filters, 1, new Map(), (rgba, _w, _h, matte) => {
    for (let i = 0; i < matte.length; i++) matte[i] = rgba[4 * i]! > rgba[4 * i + 1]! ? 255 : 0;
  });
}

it("フル幅レイヤーでスクロール後の背景透過マットがずれない", () => {
  const red = [200, 10, 10, 255];
  const row = Array.from({ length: 8 }, (_, x) => x < 4 ? red : [10, 200, 10, 255]).flat();
  const data = new Uint8ClampedArray([...row, ...row]);
  const filters = [
    { id: "s", enabled: true, kind: { ...filterDefaults.scroll, offset_x: 0.25 } },
    { id: "bg", enabled: true, kind: { ...filterDefaults.background_removal,
      edge_feather: 0, temporal_smoothing: 0, background_color: "#00ff00" } },
  ];
  const mattes = redForegroundMattes(data, filters);
  filterPixels(data, 8, filters, undefined, mattes);
  for (let y = 0; y < 2; y++) {
    for (let x = 0; x < 8; x++) {
      const i = 4 * (y * 8 + x);
      if (x >= 2 && x < 6) expect(Array.from(data.slice(i, i + 4))).toEqual(red);
      else expect(data[i + 3]).toBe(0);
    }
  }
});

it("縦スクロールと左右反転後の背景透過マットがずれない", () => {
  const red = [200, 10, 10, 255];
  const rows = Array.from({ length: 2 }, (_, y) =>
    Array.from({ length: 8 }, (_, x) => y === 0 && x < 4 ? red : [10, 200, 10, 255]));
  const filters = [
    { id: "s", enabled: true, kind: { ...filterDefaults.scroll, offset_y: 0.5 } },
    { id: "f", enabled: true, kind: { ...filterDefaults.flip, horizontal: true } },
    { id: "bg", enabled: true, kind: { ...filterDefaults.background_removal,
      edge_feather: 0, temporal_smoothing: 0, background_color: "#00ff00" } },
  ];
  const region = sourceWindow({ x: 0, y: 0, width: 8, height: 2 }, 8, 2, filters);
  // マットには元画像を渡し、表示用の画像だけ Canvas 描画時に左右反転する。
  const mattes = redForegroundMattes(new Uint8ClampedArray(rows.flat(2)), filters);
  const painted = rows.flatMap(row => region.signX < 0 ? row.slice().reverse() : row);
  const data = new Uint8ClampedArray(painted.flat());
  filterPixels(data, 8, filters, region, mattes);
  for (let y = 0; y < 2; y++) {
    for (let x = 0; x < 8; x++) {
      const i = 4 * (y * 8 + x);
      if (y === 1 && x >= 4) expect(Array.from(data.slice(i, i + 4))).toEqual(red);
      else expect(data[i + 3]).toBe(0);
    }
  }
});

it("ビネットは中心とアルファを保つ", () => {
  const result = pixels(Array(25).fill([100, 100, 100, 80]).flat(), 5,
    { type: "vignette", strength: 1, softness: 0.4 });
  expect(result.slice(0, 4)).toEqual([0, 0, 0, 80]);
  expect(result.slice(8, 12)).toEqual([50, 50, 50, 80]);
  expect(result.slice(48, 52)).toEqual([100, 100, 100, 80]);
});

const state = useStudio.getState;
const change = (control: HTMLElement, value: string) => fireEvent.change(control, { target: { value } });

it("外部連携では保存の代わりに閉じるを表示し、不正な送信者名をエラー色で示す", async () => {
  await resetStudio(createBrowserApi());
  render(<SettingsModal onClose={() => {}} />);
  const dialog = within(screen.getByRole("dialog"));
  await userEvent.setup().click(dialog.getByRole("button", { name: "外部連携" }));
  expect(dialog.getByText("閉じる", { selector: "button" })).toBeVisible();
  expect(dialog.queryByRole("button", { name: "設定を保存" })).not.toBeInTheDocument();
  const input = dialog.getByRole("textbox", { name: "送信者名" });
  change(input, "../cam");
  const message = "半角英数字を含む64文字以内で入力してください（途中空白・-・_ 可）。";
  expect(input).toHaveAccessibleDescription(message);
  expect(dialog.getByText(message)).toHaveClass("text-rec");
});

it("外部連携で送信者名の編集直後にEscapeを押すとフォーカスを失う前に保存される", async () => {
  await resetStudio(createBrowserApi());
  const previous = textureSettings.read();
  let savedAtClose: unknown;
  render(<SettingsModal onClose={() => { savedAtClose = textureSettings.read(); }} />);
  const dialog = within(screen.getByRole("dialog"));
  const user = userEvent.setup();
  await user.click(dialog.getByRole("button", { name: "外部連携" }));
  const input = dialog.getByRole("textbox", { name: "送信者名" });
  await user.click(input);
  try {
    change(input, "Studio Cam_2");
    await user.keyboard("{Escape}");
    expect(savedAtClose).toBe("Studio Cam_2");
  } finally {
    textureSettings.write(previous);
  }
});

it("Inspector で5種類を追加・編集してJSONに保存できる", async () => {
  await resetStudio(createBrowserApi());
  await state().addLayer("text");
  const id = state().selectedLayerId;
  render(<Inspector />);
  const panel = within(screen.getByRole("region", { name: "フィルタ" }));
  for (const name of ["ルマキー", "カラーキー", "カラーグレーディング", "スクロール", "ビネット"]) {
    fireEvent.click(panel.getByRole("button", { name }));
  }
  change(panel.getByLabelText("輝度の下限"), "0.3");
  change(panel.getByLabelText("キー色"), "#112233");
  change(panel.getByRole("combobox", { name: "色調プリセット" }), "cinema");
  change(panel.getByLabelText("水平オフセット"), "-0.2");
  change(panel.getByLabelText("柔らかさ"), "0.7");
  await flushWrites();
  const project = parseProject(JSON.stringify(await state().api.getProject()));
  const layer = project.slides.find((s) => s.id === currentSlide(state())!.id)!.layers.find((l) => l.id === id)!;
  expect(layer.filters?.map((f) => f.kind)).toMatchObject([
    { type: "luma_key", luma_min: 0.3 }, { type: "color_key", key_color: [17, 34, 51] },
    { type: "color_grade", preset: "cinema" }, { type: "scroll", offset_x: -0.2 },
    { type: "vignette", softness: 0.7 },
  ]);
});

it("AudioMatrix の詳細で入力フィルターを設定しキーボードで極性を切り替える", async () => {
  await resetStudio(createBrowserApi());
  const user = userEvent.setup();
  render(<AudioMatrix />);
  const panel = within(screen.getByRole("listitem", { name: state().project.audio_sources[0]!.name }));
  fireEvent.click(panel.getByRole("button", { name: "詳細 DSP / 同期" }));
  panel.getByLabelText("極性反転").focus();
  await user.keyboard(" ");
  for (const [label, value] of Object.entries({
    "ゲイン": "6", "ハイパス": "80", "ローパス": "8000",
    "エキスパンダーの閾値": "-30", "エキスパンダーの比率": "3", "ノイズ抑制": "0.6",
  })) change(panel.getByLabelText(label), value);
  await flushWrites();
  expect(parseProject(JSON.stringify(await state().api.getProject())).audio_sources[0]).toMatchObject({
    pre_gain_db: 6, invert_polarity: true, high_pass_hz: 80, low_pass_hz: 8000,
    expander_threshold_db: -30, expander_ratio: 3, noise_suppression: 0.6,
  });
});

it("既定値を省き音声パラメータを安全範囲に収める", () => {
  const source = (values: object) => parseProject(JSON.stringify({ audio_sources: [{ id: "a", name: "A", ...values }] })).audio_sources[0];
  expect(source({ pre_gain_db: 0, invert_polarity: false, high_pass_hz: 0, low_pass_hz: 0,
    expander_threshold_db: -80, expander_ratio: 1, noise_suppression: 0 })).toEqual(source({}));
  expect(source({ high_pass_hz: 1, low_pass_hz: 30000, pre_gain_db: -50, expander_ratio: 20, noise_suppression: 3 }))
    .toMatchObject({ high_pass_hz: 20, low_pass_hz: 20000, pre_gain_db: -30, expander_ratio: 10, noise_suppression: 1 });
});

it("画面外の部分を含むレイヤーのスクロールとビネットは全体座標を使う", () => {
  const filters = [
    { id: "v", enabled: true, kind: { ...filterDefaults.vignette, softness: 0.9 } },
    { id: "s", enabled: true, kind: { ...filterDefaults.scroll, offset_x: 0.4 } },
  ];
  const region = sourceWindow({ x: -1, y: 0, width: 5, height: 1 }, 3, 1, filters);
  expect(region.x).toBe(4);
  const row = [10, 20, 30, 40, 50].flatMap((v) => [v, v, v, 255]);
  const full = new Uint8ClampedArray(row);
  const part = new Uint8ClampedArray([...row.slice(16), ...row.slice(0, 8)]);
  filterPixels(full, 5, filters);
  filterPixels(part, 3, filters, region);
  expect(part).toEqual(full.slice(4, 16));
});

it("目隠しを選択した場合はキー合成を追加できない", async () => {
  await resetStudio(createBrowserApi());
  await state().addLayer("privacy");
  render(<Inspector />);
  expect(screen.queryByRole("region", { name: "フィルタ" })).not.toBeInTheDocument();
  expect(screen.queryByRole("button", { name: "カラーキー" })).not.toBeInTheDocument();
});

it("不正なRGB配列と未知の色調を読み込まない", async () => {
  await resetStudio(createBrowserApi());
  const project = structuredClone(state().project);
  const layer = project.slides[0]!.layers[0]!;
  layer.filters = [{ id: "k", enabled: true, kind: { ...filterDefaults.color_key, key_color: [256, 0, 0] } }];
  expect(() => parseProject(JSON.stringify(project))).toThrow(/key_color/);
  layer.filters = [{ id: "g", enabled: true, kind: filterDefaults.color_grade }];
  expect(() => parseProject(JSON.stringify(project).replace('"sepia"', '"unknown"'))).toThrow(/preset/);
});
