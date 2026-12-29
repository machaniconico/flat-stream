import { act, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, expect, it, vi } from "vitest";
import { Cockpit } from "../components/Cockpit";
import { Inspector } from "../components/Inspector";
import { createBrowserApi } from "../lib/browserEngine";
import { composeProgram, drawOverlaysOnRendered } from "../lib/compositor";
import { starterProject } from "../lib/presets";
import { serializeProject } from "../lib/projectJson";
import { defaultTransform, resolveOverlays } from "../lib/scene";
import { createTauriApi, type StudioApi } from "../lib/studioApi";
import type { LiveSubtitleState } from "../lib/types";
import { resetStudio, useStudio } from "../store/studio";

afterEach(() => {
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

it("captions_theme4_cockpit_model_lifecycle_populates_and_clears_whisper_start_path", async () => {
  const browser = createBrowserApi();
  let whisper = { ...(await browser.getWhisperStatus()), cliAvailable: true };
  const tinyPath = "/managed/models/ggml-tiny.bin";
  const basePath = "/managed/models/ggml-base.bin";
  let tiny = {
    id: "tiny", label: "軽量・高速", fileName: "ggml-tiny.bin", sizeBytes: 77_691_713,
    installed: false, modelPath: null as string | null, installedBytes: null as number | null,
    downloading: false, downloadedBytes: 0, totalBytes: null as number | null,
  };
  let base: typeof tiny = {
    ...tiny, id: "base", label: "速度と精度のバランス", fileName: "ggml-base.bin",
    sizeBytes: 147_951_465, installed: true, modelPath: basePath, installedBytes: 147_951_465,
  };
  let finishDownload!: () => void;
  const completion = new Promise<void>((resolve) => { finishDownload = resolve; });
  const download = vi.fn(async (_id: string) => {
    tiny = { ...tiny, downloading: true, downloadedBytes: 1_048_576, totalBytes: 2_097_152 };
    await completion;
    tiny = {
      ...tiny, downloading: false, installed: true, modelPath: tinyPath,
      installedBytes: tiny.sizeBytes, downloadedBytes: 0, totalBytes: null,
    };
    return tiny;
  }).mockRejectedValueOnce(new Error("モデルの取得に失敗しました"));
  const deleteModel = vi.fn(async (_id: string) => {
    base = { ...base, installed: false, modelPath: null, installedBytes: null };
    return base;
  });
  const start = vi.fn<StudioApi["startWhisperSubtitles"]>(async (config) => {
    whisper = { ...whisper, running: true, mode: config.mode };
    return whisper;
  });
  const tauri = createTauriApi(async <T,>(command: string, args?: Record<string, unknown>) => {
    switch (command) {
      case "list_whisper_models": return [tiny, base] as T;
      case "download_whisper_model": return await download(String(args?.modelId)) as T;
      case "delete_whisper_model": return await deleteModel(String(args?.modelId)) as T;
      default: throw new Error(`Unexpected model command: ${command}`);
    }
  });
  const api: StudioApi = {
    ...browser,
    backend: "tauri",
    getSystemCapabilities: async () => ({ ...await browser.getSystemCapabilities(), whisperCliAvailable: true }),
    getWhisperStatus: async () => whisper,
    startWhisperSubtitles: start,
    stopWhisperSubtitles: async () => {
      whisper = { ...whisper, running: false };
      return whisper;
    },
    listWhisperModels: tauri.listWhisperModels,
    downloadWhisperModel: tauri.downloadWhisperModel,
    deleteWhisperModel: tauri.deleteWhisperModel,
  };
  await resetStudio(api);
  const user = userEvent.setup();
  render(<Cockpit />);

  const disclosure = screen.getByRole("button", { name: "自動字幕 (Whisper)" });
  if (disclosure.getAttribute("aria-expanded") === "false") await user.click(disclosure);
  const tinyRow = within(await screen.findByRole("listitem", { name: "Whisper モデル tiny" }));
  const baseRow = within(screen.getByRole("listitem", { name: "Whisper モデル base" }));
  const path = screen.getByRole("textbox", { name: "モデルファイルのパス" });
  expect(tinyRow.getByText("未導入")).toBeVisible();
  expect(baseRow.getByText("導入済み")).toBeVisible();
  expect(path).toHaveValue("");

  await user.click(tinyRow.getByRole("button", { name: "ワンクリック DL" }));
  expect(await screen.findByRole("alert")).toHaveTextContent("モデルの取得に失敗しました");
  expect(tinyRow.getByText("未導入")).toBeVisible();
  expect(path).toHaveValue("");

  await user.click(tinyRow.getByRole("button", { name: "ワンクリック DL" }));
  try {
    await waitFor(() => {
      const progress = tinyRow.queryByRole("progressbar");
      if (progress) {
        const value = progress.getAttribute("aria-valuenow") ?? progress.getAttribute("value");
        expect(Number(value)).toBeGreaterThan(0);
      } else {
        expect(tinyRow.getByText(/50\s*[%％]|1(?:[.,]\d+)?\s*(?:MiB|MB)|1[,.\s]?048[,.\s]?576/)).toBeVisible();
      }
    }, { timeout: 4_000 });
    expect(tinyRow.queryByText("導入済み")).not.toBeInTheDocument();
    expect(path).toHaveValue("");
  } finally {
    await act(async () => finishDownload());
  }

  expect(await tinyRow.findByText("導入済み")).toBeVisible();
  expect(download.mock.calls).toEqual([["tiny"], ["tiny"]]);
  expect(path).toHaveValue(tinyPath);
  expect(screen.queryByRole("alert")).not.toBeInTheDocument();
  await user.click(screen.getByRole("button", { name: "自動字幕を開始" }));
  expect(start).toHaveBeenCalledWith(expect.objectContaining({ mode: "cli", modelPath: tinyPath }));
  await user.click(await screen.findByRole("button", { name: "自動字幕を停止" }));

  await user.click(baseRow.getByRole("button", { name: "適用" }));
  expect(path).toHaveValue(basePath);
  await user.click(baseRow.getByRole("button", { name: "削除" }));
  expect(deleteModel).toHaveBeenCalledWith("base");
  expect(await baseRow.findByText("未導入")).toBeVisible();
  expect(path).toHaveValue("");
  expect(screen.getByRole("button", { name: "自動字幕を開始" })).toBeDisabled();
}, 10_000);

type Rectangle = [x: number, y: number, width: number, height: number];
type Paint =
  | { kind: "box"; color: string; rect: Rectangle }
  | { kind: "fill" | "stroke"; color: string; text: string; x: number; y: number };

function recordCanvas(width: number, height: number) {
  const paints: Paint[] = [];
  let path: Rectangle[] = [];
  const methods = {
    canvas: { width, height },
    fillStyle: "",
    strokeStyle: "",
    beginPath: () => { path = []; },
    rect: (x: number, y: number, w: number, h: number) => { path.push([x, y, w, h]); },
    roundRect: (x: number, y: number, w: number, h: number) => { path.push([x, y, w, h]); },
    measureText: (text: string) => ({ width: Array.from(text).length * 10 }),
    fillRect: (x: number, y: number, w: number, h: number) => {
      paints.push({ kind: "box", color: methods.fillStyle, rect: [x, y, w, h] });
    },
    fill: () => {
      for (const rect of path) paints.push({ kind: "box", color: methods.fillStyle, rect });
    },
    fillText: (text: string, x: number, y: number) => {
      paints.push({ kind: "fill", color: methods.fillStyle, text, x, y });
    },
    strokeText: (text: string, x: number, y: number) => {
      paints.push({ kind: "stroke", color: methods.strokeStyle, text, x, y });
    },
  };
  const ctx = new Proxy(methods, {
    get: (target, property) => Reflect.has(target, property) ? Reflect.get(target, property) : () => {},
  }) as unknown as CanvasRenderingContext2D;
  return { ctx, paints };
}

it("captions_theme4_subtitle_style_selectors_sync_and_render_canvas_treatments", async () => {
  const api = createBrowserApi();
  const project = starterProject();
  const initial = project.slides[0]!;
  const [left, top, width, height] = [60, 55, 280, 100] as const;
  const primary = "字幕";
  const translation = "A longer translation";
  project.canvas_width = 400;
  project.canvas_height = 225;
  project.dual_canvas.landscape = { ...project.dual_canvas.landscape, width: 400, height: 225 };
  initial.layers = [{
    id: "caption", name: "字幕", group_id: null,
    transform: defaultTransform({ x: left, y: top, width, height }),
    kind: { kind: "subtitle_overlay", text: primary, language: "ja" },
  }];
  await api.importProjectJson(serializeProject(project));
  await resetStudio(api);
  useStudio.getState().selectLayer("caption");
  const setStyle = vi.spyOn(api, "setSubtitleStyle");
  const user = userEvent.setup();
  render(<><Cockpit /><section aria-label="Inspector"><Inspector /></section></>);

  const cockpit = within(screen.getByRole("region", { name: "AI字幕" }))
    .getByRole("combobox", { name: "字幕スタイル" });
  const inspector = within(screen.getByRole("region", { name: "Inspector" }))
    .getByRole("combobox", { name: "字幕スタイル" });
  for (const selector of [cockpit, inspector]) {
    expect(selector).toHaveValue("classic");
    expect(within(selector).getAllByRole("option").map((option) => option.textContent)).toEqual([
      "クラシック", "アウトライン", "YouTube", "シネマ",
    ]);
  }
  await user.selectOptions(cockpit, "outline");
  await waitFor(() => expect(inspector).toHaveValue("outline"));
  await user.selectOptions(inspector, "youtube");
  await waitFor(() => expect(cockpit).toHaveValue("youtube"));
  await user.selectOptions(cockpit, "cinema");
  await waitFor(() => expect(inspector).toHaveValue("cinema"));
  await user.selectOptions(inspector, "classic");
  await waitFor(() => expect(cockpit).toHaveValue("classic"));
  expect(setStyle.mock.calls).toEqual([["outline"], ["youtube"], ["cinema"], ["classic"]]);
  expect(JSON.parse(serializeProject(await api.getProject()))).not.toHaveProperty("subtitle_style");
  expect(JSON.parse(serializeProject(useStudio.getState().project))).not.toHaveProperty("subtitle_style");

  const subtitle: LiveSubtitleState = {
    state: "live",
    entry: { id: "live", text: primary, translation, language: "ja", start_ms: 10, end_ms: 4_010 },
  };
  const styles = ["classic", "outline", "youtube", "cinema"] as const;
  const treatments = styles.map((subtitle_style) => {
    const styled = { ...project, subtitle_style };
    const { ctx, paints } = recordCanvas(400, 225);
    composeProgram(ctx, { project: styled, slide: initial, subtitle, subtitleEnabled: true, vertical: false, time: 0 });
    const boxes = paints.filter((paint) => paint.kind === "box")
      .filter((box) => box.color !== initial.background);
    const text = paints.filter((paint) => paint.kind !== "box");
    expect(text.filter((paint) => paint.kind === "fill").map((paint) => paint.text)).toEqual([primary, translation]);

    const { stack } = resolveOverlays(styled, initial, subtitle, true);
    const native = recordCanvas(400, 225);
    drawOverlaysOnRendered(native.ctx, stack, styled, false);
    if (subtitle_style === "classic") {
      expect(native.paints.filter((paint) => paint.kind === "fill")).toHaveLength(2);
    } else {
      expect(native.paints).toEqual([]);
    }
    return { boxes, text };
  });
  const [classic, outline, youtube, cinema] = treatments;
  expect(classic!.boxes).toEqual([{ kind: "box", color: "#10141b", rect: [left, top, width, height] }]);
  expect(outline!.boxes).toEqual([]);
  for (const line of [primary, translation]) {
    const stroke = outline!.text.findIndex((paint) => paint.kind === "stroke" && paint.text === line);
    const fill = outline!.text.findIndex((paint) => paint.kind === "fill" && paint.text === line);
    expect(stroke).toBeGreaterThanOrEqual(0);
    expect(stroke).toBeLessThan(fill);
  }
  expect(outline!.text.find((paint) => paint.text === translation && paint.kind === "fill")?.color).toBe("#8fdcec");
  expect(youtube!.boxes).toHaveLength(2);
  const [short, long] = youtube!.boxes;
  expect(short!.rect[2]).toBeLessThan(long!.rect[2]);
  for (const { rect: [x, y, w, h] } of youtube!.boxes) {
    expect(x).toBeGreaterThan(left);
    expect(x + w).toBeLessThan(left + width);
    expect(y).toBeGreaterThanOrEqual(top);
    expect(y + h).toBeLessThanOrEqual(top + height);
  }
  expect(cinema!.boxes).toHaveLength(1);
  const [x, y, w, h] = cinema!.boxes[0]!.rect;
  expect([x, w, y + h]).toEqual([left, width, top + height]);
  expect(y).toBeGreaterThan(top);
  expect(new Set(treatments.map((paint) => JSON.stringify(paint))).size).toBe(styles.length);
});

function readBlobBytes(blob: Blob): Promise<Uint8Array> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => resolve(new Uint8Array(reader.result as ArrayBuffer));
    reader.onerror = () => reject(reader.error);
    reader.readAsArrayBuffer(blob);
  });
}

it("captions_theme4_browser_export_downloads_rebased_srt_and_vtt_and_alerts_on_empty_history", async () => {
  let now = 1_796_000_000_000;
  const api = createBrowserApi({ now: () => now });
  await resetStudio(api);
  const createObjectURL = vi.fn((_blob: Blob) => "blob:captions-theme4");
  vi.stubGlobal("URL", class extends URL {
    static createObjectURL = createObjectURL;
    static revokeObjectURL = vi.fn();
  });
  const filenames: string[] = [];
  vi.spyOn(HTMLAnchorElement.prototype, "click").mockImplementation(function (this: HTMLAnchorElement) {
    filenames.push(this.download);
  });

  const user = userEvent.setup();
  render(<Cockpit />);
  const captions = within(screen.getByRole("region", { name: "AI字幕" }));
  const srt = captions.getByRole("button", { name: "SRT 書き出し" });
  const vtt = captions.getByRole("button", { name: "VTT 書き出し" });
  for (const button of [srt, vtt]) {
    await user.click(button);
    expect(await captions.findByRole("alert")).toHaveTextContent(/\S/);
    expect(createObjectURL).not.toHaveBeenCalled();
    expect(filenames).toEqual([]);
  }

  await act(async () => {
    expect(await useStudio.getState().pushSubtitle({ speaker: "", text: "こんにちは & <猫>", translation: "Hello --> cat" })).toBe(true);
    now += 735;
    expect(await useStudio.getState().pushSubtitle({ speaker: "", text: "またね", translation: "See you" })).toBe(true);
  });
  // Keep the second cue's push and clear in the same millisecond.
  await user.click(captions.getByRole("button", { name: "字幕をクリア" }));
  await user.click(srt);
  await waitFor(() => expect(filenames).toHaveLength(1));
  await user.click(vtt);
  await waitFor(() => expect(filenames).toHaveLength(2));
  expect(captions.queryByRole("alert")).not.toBeInTheDocument();
  expect(filenames[0]).toMatch(/^subtitles[^/\\]*\.srt$/);
  expect(filenames[1]).toMatch(/^subtitles[^/\\]*\.vtt$/);
  const blobs = createObjectURL.mock.calls.map(([blob]) => blob);
  expect(blobs.map((blob) => blob.type)).toEqual(["application/x-subrip;charset=utf-8", "text/vtt;charset=utf-8"]);

  const encoder = new TextEncoder();
  expect(await readBlobBytes(blobs[0]!)).toEqual(encoder.encode(
    "1\n00:00:00,000 --> 00:00:00,735\nこんにちは & <猫>\nHello --> cat\n\n" +
    "2\n00:00:00,735 --> 00:00:00,835\nまたね\nSee you\n\n",
  ));
  expect(await readBlobBytes(blobs[1]!)).toEqual(encoder.encode(
    "WEBVTT\n\n00:00:00.000 --> 00:00:00.735\nこんにちは &amp; &lt;猫&gt;\nHello --&gt; cat\n\n" +
    "00:00:00.735 --> 00:00:00.835\nまたね\nSee you\n\n",
  ));
});
