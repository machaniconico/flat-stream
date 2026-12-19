import { codecError } from "../lib/codecs";
import { composeProgram } from "../lib/compositor";
import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, it, vi } from "vitest";
import { SettingsModal } from "../components/SettingsModal";
import { SlideBar } from "../components/SlideBar";
import { createBrowserApi } from "../lib/browserEngine";
import { parseProject, serializeProject } from "../lib/projectJson";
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
  }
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
