import { CanvasStage } from "../components/CanvasStage";
import { codecError } from "../lib/codecs";
import { composeProgram } from "../lib/compositor";
import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, it, vi } from "vitest";
import { SettingsModal } from "../components/SettingsModal";
import { SlideBar } from "../components/SlideBar";
import { createBrowserApi } from "../lib/browserEngine";
import { parseProject, serializeProject } from "../lib/projectJson";
import { emptyProject, slide } from "../lib/presets";
import fixture from "./fixtures/transition-parity.json";
import { sampleTransition } from "../lib/scene";
import { AUDIO_CODECS, TRANSITION_KINDS, VIDEO_CODECS } from "../lib/types";
import { currentSlide, flushWrites, resetStudio, useStudio } from "../store/studio";

beforeEach(async () => {
  await resetStudio(createBrowserApi());
});

it("スライドで全遷移とフェード色を選択して保存できる", async () => {
  render(<SlideBar />);
  const picker = screen.getByLabelText("トランジション種別");
  expect(picker).toHaveValue("magic_move");
  for (const kind of TRANSITION_KINDS) {
    fireEvent.change(picker, { target: { value: kind } });
    expect(currentSlide(useStudio.getState())?.transition.kind).toBe(kind);
    expect(!!screen.queryByRole("slider", { name: /遷移時間/ })).toBe(kind !== "cut");
    expect(!!screen.queryByLabelText("フェード色")).toBe(kind === "fade_to_color");
    expect(!!screen.queryByLabelText("イージング")).toBe(kind !== "cut");
  }
  fireEvent.change(picker, { target: { value: "fade_to_color" } });
  fireEvent.change(screen.getByLabelText("フェード色"), { target: { value: "#01abff" } });
  await flushWrites();
  expect(currentSlide(useStudio.getState())?.transition.fade_color).toEqual([1, 171, 255]);
});

it("出力設定で全映像・音声形式を選択し、Apple Lossless を保存できる", async () => {
  const user = userEvent.setup();
  const close = vi.fn();
  render(<SettingsModal onClose={close} />);
  const video = screen.getByLabelText("映像コーデック");
  const audio = screen.getByLabelText("音声コーデック");
  expect(video).toHaveValue("h264");
  expect(audio).toHaveValue("aac");
  for (const key of VIDEO_CODECS) await user.selectOptions(video, key);
  for (const key of AUDIO_CODECS) await user.selectOptions(audio, key);
  expect(screen.getByRole("status")).toHaveTextContent("MKV");
  await user.selectOptions(video, "h265");
  await user.selectOptions(audio, screen.getByRole("option", { name: /Apple Lossless .*ALAC/ }));
  await user.click(screen.getByRole("button", { name: "設定を保存" }));
  await waitFor(() => expect(close).toHaveBeenCalled());
  expect(useStudio.getState().project.output).toMatchObject({ video_codec: "h265", audio_codec: "alac" });
  await expect(useStudio.getState().api.startStreaming("rtmp://localhost/live/test")).rejects.toMatch(/AAC/);
});

it("既定値は省略し、全種類のプロジェクト JSON を往復する", () => {
  const project = structuredClone(useStudio.getState().project);
  const slide = project.slides[0]!;
  for (const kind of TRANSITION_KINDS) {
    slide.transition.kind = kind;
    slide.transition.fade_color = [255, 0, 8];
    const restored = parseProject(serializeProject(project)).slides[0]!.transition;
    expect(restored.kind ?? "magic_move").toBe(kind);
    expect(restored.fade_color).toEqual([255, 0, 8]);
  }
  for (const video of VIDEO_CODECS) for (const audio of AUDIO_CODECS) {
    project.output.video_codec = video;
    project.output.audio_codec = audio;
    const restored = parseProject(serializeProject(project)).output;
    expect(restored.video_codec).toBe(video === "h264" ? undefined : video);
    expect(restored.audio_codec).toBe(audio === "aac" ? undefined : audio);
  }
  slide.transition.fade_color = [256, 0, 0];
  expect(() => parseProject(serializeProject(project))).toThrow(/fade_color/);
});

it("カットは即時、他の映像合成は元のシーンと進捗を保持する", () => {
  const [from, to] = useStudio.getState().project.slides;
  for (const kind of TRANSITION_KINDS.slice(1)) {
    const target = { ...to!, transition: { ...to!.transition, kind, duration_ms: 1000, easing: "linear" as const } };
    const frame = sampleTransition(from!, target, 250);
    expect(frame.slide).toBe(target);
    expect(frame.interpolating).toBe(kind !== "cut");
    if (kind !== "cut") expect(frame.blend).toEqual({ from, progress: 0.25 });
  }
});

it("Canvas でシーン全体を合成し、スライドだけが元の画面を押し出す", () => {
  const project = structuredClone(useStudio.getState().project);
  project.comments = [];
  project.subtitles = [];
  const { width, height } = project.dual_canvas.landscape;
  const from = { ...project.slides[0]!, layers: [], background: "#ff0000" };
  const off = { setTransform: vi.fn(), clearRect: vi.fn(), fillRect: vi.fn(), fillStyle: "" };
  vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue(off as unknown as CanvasRenderingContext2D);
  const paint = (kind: typeof TRANSITION_KINDS[number]) => {
    const calls: unknown[][] = [];
    const ctx = {
      canvas: { width, height }, save: vi.fn(), restore: vi.fn(), globalAlpha: 1, fillStyle: "",
      fillRect() { calls.push([this.fillStyle, this.globalAlpha]); },
      drawImage(_: unknown, x: number, y: number) { calls.push([off.fillStyle, this.globalAlpha, x, y]); },
    };
    const slide = { ...from, background: "#0000ff", transition: { ...from.transition, kind } };
    composeProgram(ctx as unknown as CanvasRenderingContext2D, {
      project, slide, blend: { from, progress: 0.5 }, time: 0,
      vertical: false, subtitle: { state: "slide" }, subtitleEnabled: false,
    });
    return calls;
  };
  expect(paint("cut")).toEqual([["#0000ff", 1]]);
  expect(paint("fade")).toEqual([["#ff0000", 1], ["#0000ff", 0.5, 0, 0]]);
  expect(paint("fade_to_color").at(-1)).toEqual(["rgb(0,0,0)", 1]);
  for (const [edge, x, y] of [
    ["left", width / 2, 0], ["right", -width / 2, 0], ["up", 0, height / 2], ["down", 0, -height / 2],
  ] as const) {
    const incoming = ["#0000ff", 1, -x || 0, -y || 0];
    expect(paint(`swipe_${edge}`)).toEqual([["#ff0000", 1], incoming]);
    expect(paint(`slide_${edge}`)).toEqual([["#ff0000", 1, x, y], incoming]);
  }
});

it("SRT は H.264 / H.265 と AAC / Opus の組み合わせだけを許可する", () => {
  const { output } = useStudio.getState().project;
  for (const video_codec of VIDEO_CODECS) for (const audio_codec of AUDIO_CODECS) {
    const error = codecError({ ...output, video_codec, audio_codec }, "srt://localhost:9000");
    if (["h264", "h265"].includes(video_codec) && ["aac", "opus"].includes(audio_codec))
      expect(error).toBeUndefined();
    else expect(error).toMatch(/SRT \(MPEG-TS\)/);
  }
});

it("映像コーデックごとに未対応のエンコーダーを無効化し、非対応になった選択を自動に戻す", async () => {
  const capabilities = await useStudio.getState().api.getSystemCapabilities();
  useStudio.setState({ capabilities: {
    ...capabilities, availableEncoders: ["nvenc", "x264"],
    encodersByCodec: { ...capabilities.encodersByCodec, h264: ["nvenc", "x264"], av1: ["qsv"] },
  } });
  render(<SettingsModal onClose={vi.fn()} />);
  const encoder = screen.getByLabelText("映像エンコーダー");
  const nvenc = screen.getByRole("option", { name: "NVENC" });
  expect(nvenc).toBeEnabled();
  fireEvent.change(encoder, { target: { value: "nvenc" } });
  fireEvent.change(screen.getByLabelText("映像コーデック"), { target: { value: "av1" } });
  expect(encoder).toHaveValue("auto");
  expect(nvenc).toBeDisabled();
  expect(screen.getByRole("option", { name: "QSV" })).toBeEnabled();
  expect(screen.getByRole("option", { name: /ソフトウェア/ })).toBeDisabled();
});

it("録画形式の非互換を一つの警告で伝え、修正すると解除する", () => {
  render(<SettingsModal onClose={vi.fn()} />);
  const format = screen.getByLabelText("録画形式");
  const video = screen.getByLabelText("映像コーデック");
  const audio = screen.getByLabelText("音声コーデック");
  fireEvent.change(format, { target: { value: "mp4" } });
  fireEvent.change(video, { target: { value: "vp9" } });
  fireEvent.click(screen.getByRole("button", { name: "設定を保存" }));
  expect(screen.getByRole("alert")).toHaveTextContent("MP4");
  for (const field of [format, video, audio]) expect(field).toBeInvalid();
  fireEvent.change(format, { target: { value: "mkv" } });
  expect(screen.queryByRole("alert")).toBeNull();
  for (const field of [format, video, audio]) expect(field).toBeValid();
});

const effects = Object.keys(fixture.samples) as (keyof typeof fixture.samples)[];

it("選択欄をキーボードでフォーカスでき、5分類に全27種が一度ずつ並ぶ", async () => {
  const user = userEvent.setup();
  const project = structuredClone(useStudio.getState().project);
  project.slides = [project.slides[0]!];
  useStudio.setState({ project, currentSlideId: project.slides[0]!.id });
  render(<SlideBar />);
  const picker = screen.getByRole("combobox", { name: "トランジション種別" });
  screen.getByLabelText("スライドを複製").focus();
  await user.tab();
  expect(picker).toHaveFocus();
  const groups = Array.from(picker.querySelectorAll("optgroup"));
  expect(groups.map(g => [g.label, g.children.length])).toEqual([
    ["基本", 4], ["スワイプ・スライド", 8], ["ズーム", 3], ["シェイプ・ワイプ", 9], ["エフェクト", 3],
  ]);
  const values = Array.from(picker.querySelectorAll("option"), o => o.value);
  expect(new Set(values).size).toBe(27);
  expect(values.sort()).toEqual([...TRANSITION_KINDS].sort());
  expect(TRANSITION_KINDS[0]).toBe("magic_move");
  expect(TRANSITION_KINDS.at(-1)).toBe("fade_to_color");
  expect(effects).toHaveLength(15);
  for (const [index, kind] of ["fade_to_color", "swipe_left", "cross_zoom", "clock_wipe", "glitch"].entries()) {
    expect(groups[index]!.querySelector(`option[value="${kind}"]`)).toBeTruthy();
    await user.selectOptions(picker, kind!);
    expect(picker).toHaveValue(kind);
  }
  expect(screen.getByRole("button", { name: "遷移を再生" })).toBeDisabled();
  await flushWrites();
});

it("旧形式の既定値を保ち、未知の種別を拒否する", () => {
  const raw = JSON.parse(serializeProject(useStudio.getState().project));
  raw.slides[0].transition = {};
  const restored = parseProject(JSON.stringify(raw)).slides[0]!.transition;
  expect(restored.kind ?? "magic_move").toBe("magic_move");
  expect(restored).toEqual({ duration_ms: 450, easing: "ease_in_out" });
  raw.slides[0].transition.kind = "unknown";
  expect(() => parseProject(JSON.stringify(raw))).toThrow(/transition.kind/);
});

it("Spring が途中で 1 に達しても時間まで遷移を維持し、0 ms は即時に切り替える", () => {
  const [a, b] = useStudio.getState().project.slides;
  for (const kind of effects) {
    const target = { ...b!, transition: { kind, duration_ms: 1000, easing: "spring" as const } };
    expect(sampleTransition(a!, target, 250)).toMatchObject({ interpolating: true, blend: { progress: 1 } });
    expect(sampleTransition(a!, target, 800).blend!.progress).toBeLessThan(1);
    target.transition.duration_ms = 0;
    expect(sampleTransition(a!, target, 0)).toEqual({ slide: target, interpolating: false });
  }
});

it("全15種の描画で座標・マスク・混合・端点と作業面の復元を検証する", () => {
  const project = emptyProject();
  const from = slide("a", "A", "#f00", []);
  const to = slide("b", "B", "#00f", []);
  const calls: string[] = [];
  const geometry = new Map<string, number[][]>();
  const alphas: number[] = [];
  let flashAlpha = 0;
  const record = (name: string) => (...args: unknown[]) => {
    if (args.some(n => typeof n === "number" && !Number.isFinite(n))) throw Error(name);
    const entries = geometry.get(name) ?? [];
    entries.push(args.filter((arg): arg is number => typeof arg === "number"));
    geometry.set(name, entries);
    calls.push(name);
  };
  const context = {
    canvas: document.createElement("canvas"),
    globalAlpha: 1,
    save() { alphas.push(this.globalAlpha); },
    restore() { this.globalAlpha = alphas.pop()!; },
    setTransform: record("transform"), clearRect: record("clear"), drawImage: record("image"),
    beginPath: record("begin"), closePath: record("close"), clip: record("clip"),
    moveTo: record("move"), lineTo: record("line"), rect: record("rect"), arc: record("arc"),
    fillStyle: "",
    fillRect() {
      if (this.fillStyle === "#fff") flashAlpha = this.globalAlpha;
      calls.push(this.fillStyle);
    },
  };
  const ctx = context as unknown as CanvasRenderingContext2D;
  const getContext = vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue(ctx);
  const draw = (progress: number) => {
    calls.length = 0;
    geometry.clear();
    composeProgram(ctx, {
      project, slide: to, blend: { from, progress }, vertical: false, time: 0,
      subtitle: { state: "slide" }, subtitleEnabled: false,
    });
    expect(alphas).toHaveLength(0);
    expect(ctx.globalAlpha).toBe(1);
    return calls.filter(op => op !== "clear");
  };
  for (const kind of effects) {
    to.transition.kind = kind;
    for (const [width, height] of [[1, 1], [1, 17], [23, 1], [65, 49]] as const) {
      Object.assign(ctx.canvas, { width, height });
      for (const t of [NaN, -Infinity, -0.1, 0]) expect(draw(t)).toEqual(["#f00"]);
      for (const t of [Infinity, 1.1, 1]) expect(draw(t)).toEqual(["#00f"]);
      for (const t of fixture.progress.slice(1, -1)) {
        draw(t);
        expect(calls).toContain("#f00");
        expect(calls).toContain("#00f");
        expect(calls.at(-1)).toBe("image");
        expect(calls.includes("clip")).toBe(kind.endsWith("_wipe") || /^(iris|barn_door|blinds)_/.test(kind));
        expect(calls.includes("#fff")).toBe(kind === "flash");
        if (width !== 65) continue;
        const images = geometry.get("image")!;
        const rects = geometry.get("rect");
        const arc = geometry.get("arc")?.[0];
        const q = 1 - Math.abs(2 * t - 1);
        switch (kind) {
          case "zoom_in": case "zoom_out": case "cross_zoom":
            expect(images[0]![2]).toBeCloseTo(width * (kind === "zoom_out" ? 1 : 1 + 0.6 * t));
            expect(images[1]![2]).toBeCloseTo(width * (kind === "zoom_in" ? 1 : 1 + 0.6 * (1 - t)));
            break;
          case "iris_open": case "iris_close":
            expect(arc![2]).toBeCloseTo(Math.hypot(width, height) / 2 * (kind === "iris_open" ? t : 1 - t));
            expect(!!rects).toBe(kind === "iris_close");
            break;
          case "diamond_wipe":
            expect(geometry.get("move")![0]).toEqual([width / 2, height * (0.5 - t)]);
            break;
          case "diagonal_wipe":
            expect(geometry.get("line")).toEqual([[2 * width * t, 0], [0, 2 * height * t]]);
            break;
          case "clock_wipe":
            expect(arc![4]).toBeCloseTo(2 * Math.PI * t - Math.PI / 2);
            break;
          case "barn_door_open":
            expect(rects).toEqual([[width * (1 - t) / 2, 0, width * t, height]]);
            break;
          case "barn_door_close":
            expect(rects).toHaveLength(2);
            expect(rects![1]![0]).toBe(width * (1 - t / 2));
            break;
          case "blinds_horizontal": case "blinds_vertical":
            expect(rects).toHaveLength(8);
            expect(rects![0]).toEqual(kind === "blinds_horizontal"
              ? [0, 0, width, Math.round(6 * t)] : [0, 0, 8 * t, height]);
            break;
          case "pixelate":
            expect(images[0]![2]).toBe(Math.ceil(width / (1 + (height / 24 - 1) * q)));
            break;
          case "glitch":
            expect(images).toHaveLength(17);
            expect(images.some(args => args[4] === Math.round(width * 0.06 * q))).toBe(true);
            break;
          case "flash":
            expect(flashAlpha).toBeCloseTo(0.3 * q * q);
            break;
        }
      }
    }
    getContext.mockReturnValueOnce(null);
    expect(draw(0.5)).toEqual(["#00f"]);
    getContext.mockReturnValueOnce(ctx).mockReturnValueOnce(null);
    expect(draw(0.5)).toEqual(["#00f"]);
    for (const width of [0, 7681]) {
      ctx.canvas.width = width;
      expect(draw(0.5)).toEqual([]);
    }
  }
});

it("視差効果を減らす設定では Web プレビューに完了画を表示する", () => {
  const project = emptyProject();
  const from = slide("a", "A", "#f00", []);
  const to = slide("b", "B", "#00f", [], 2000);
  to.transition.kind = "glitch";
  project.slides = [from, to];
  useStudio.setState({ project, currentSlideId: to.id, transition: { from, startedAt: performance.now() } });
  const fills: string[] = [];
  vi.stubGlobal("matchMedia", (query: string) => ({ matches: query.includes("prefers-reduced-motion") }));
  const raf = vi.spyOn(window, "requestAnimationFrame").mockReturnValue(1);
  vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockImplementation(function (this: HTMLCanvasElement) {
    const ctx = { canvas: this, setTransform: vi.fn(), fillStyle: "", fillRect() { fills.push(this.fillStyle); } };
    return ctx as unknown as CanvasRenderingContext2D;
  });
  try {
    render(<CanvasStage />);
    for (const [paint] of [...raf.mock.calls]) paint(performance.now() + 100);
    expect(fills).toContain("#00f");
    expect(fills).not.toContain("#f00");
  } finally {
    vi.unstubAllGlobals();
  }
});
