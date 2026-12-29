import { describe, expect, it, vi } from "vitest";
import { createBrowserApi, type ClipSink } from "../lib/browserEngine";
import * as projectJson from "../lib/projectJson";
import {
  canvasSizeSupported,
  clampCanvasSize,
  MAX_CANVAS_LONG_SIDE,
  MAX_CANVAS_SHORT_SIDE,
  parseProject,
} from "../lib/projectJson";
import { defaultTransform, filterDefaults, interpolateSlides, PRIVACY_GROUP, resolveOverlays, snapRectToCanvas } from "../lib/scene";
import { hitTest, MIN_LAYER_SIZE, resizeRect } from "../lib/interaction";
import { defaultDirector, presetProject, starterProject } from "../lib/presets";

const clock = () => {
  let at = 1_000_000;
  return { now: () => at, advance: (ms: number) => (at += ms) };
};

describe("ブラウザ版エンジン", () => {
  it("starts with three empty scenes and default audio", async () => {
    const project = await createBrowserApi().getProject();
    expect(project).toEqual(starterProject());
    expect(project.name).toBe("Flat Stream");
    expect(project.slides.map((slide) => [slide.id, slide.layers])).toEqual([
      ["scene-main", []],
      ["scene-standby", []],
      ["scene-ending", []],
    ]);
    expect(project.audio_sources.map((source) => source.kind)).toEqual(["microphone", "system_audio"]);
    expect(project.comments).toEqual([]);
  });

  it.each([
    { hardwareConcurrency: 12, deviceMemory: 8, tier: "high", fps: 60 },
    { hardwareConcurrency: 11, deviceMemory: 8, tier: "standard", fps: 30 },
    { hardwareConcurrency: 12, deviceMemory: 4, tier: "light", fps: 30 },
  ])("$hardwareConcurrency コア・メモリ推定 $deviceMemory GB は $tier と判定する", async ({
    hardwareConcurrency, deviceMemory, tier, fps,
  }) => {
    vi.stubGlobal("navigator", { hardwareConcurrency, deviceMemory });
    try {
      await expect(createBrowserApi().diagnoseAndOptimizeOutput()).resolves.toMatchObject({
        specs: { cpuCores: hardwareConcurrency, totalMemoryMb: deviceMemory * 1024, tier },
        recommended: { fps },
      });
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it("先頭に空白がある SRT URL と stream_key の併用を E6 で拒否する", async () => {
    const api = createBrowserApi();
    await expect(api.startMultiStream([{
      id: "srt", platform: "custom", name: "SRT", orientation: "landscape", enabled: true,
      url_base: " srt://h:9000", stream_key: "key",
    }])).rejects.toBe("Stream target 'srt' must use either url or url_base with stream_key");
  });

  it("録画・配信中はプロジェクトと出力設定を変更できない", async () => {
    const api = createBrowserApi();
    await api.startRecording("a.mp4");
    await expect(api.applyPreset("talk_camera")).rejects.toMatch(/Stop recording/);
    await expect(api.importProjectJson("{}")).rejects.toMatch(/Stop recording/);
    const { output } = await api.getProject();
    await expect(api.updateOutputConfig(output)).rejects.toMatch(/Stop recording/);
    await api.stopRecording();
    await expect(api.applyPreset("talk_camera")).resolves.toMatchObject({ name: "Talk Camera" });
  });

  it("updateDualCanvas / updateOutputConfig は 8192x4320 を projectJson と同じく出力上限へ丸めて保存する", async () => {
    const api = createBrowserApi();
    const expected = clampCanvasSize(8192, 4320);
    expect(expected).toEqual([7680, 4320]);
    const [width, height] = expected;
    const { dual_canvas, output } = await api.getProject();

    const dual = await api.updateDualCanvas({
      ...dual_canvas,
      landscape: { ...dual_canvas.landscape, width: 8192, height: 4320 },
      portrait: { ...dual_canvas.portrait, width: 4320, height: 8192 },
    });
    expect(dual.landscape).toMatchObject({ width, height });
    expect(dual.portrait).toMatchObject({ width: height, height: width });
    const out = await api.updateOutputConfig({ ...output, width: 8192, height: 4320 });
    expect(out).toMatchObject({ width, height });

    // 保存値もクランプ済み(JSON の読み込みと同じ結果)
    const saved = await api.getProject();
    expect(saved.dual_canvas.landscape).toMatchObject({ width, height });
    expect(saved.dual_canvas.portrait).toMatchObject({ width: height, height: width });
    expect(saved.output).toMatchObject({ width, height });
    const parsed = parseProject(JSON.stringify(saved));
    expect(parsed.dual_canvas).toEqual(saved.dual_canvas);
    expect([parsed.output.width, parsed.output.height]).toEqual([width, height]);
  });

  it("録画時間は時計に追従し、停止後は固定される", async () => {
    const time = clock();
    const api = createBrowserApi({ now: time.now });
    await api.startRecording("a.mp4");
    time.advance(2500);
    expect((await api.getOutputStats()).recording).toMatchObject({ elapsed_ms: 2500, live: true });
    const stopped = await api.stopRecording();
    time.advance(5000);
    expect(stopped.elapsed_ms).toBe(2500);
    expect((await api.getOutputStats()).highlightSeconds).toBe(2.5);
  });

  it("不正な出力先を拒否する", async () => {
    const api = createBrowserApi();
    await expect(api.startRecording("a.mkv")).rejects.toMatch(/\.mp4/);
    await expect(api.startStreaming(null)).rejects.toMatch(/RTMP URL is required/);
    await expect(api.startStreaming("https://example.com/x")).rejects.toMatch(/Invalid RTMP/);
  });

  it("ハイライト書き出しはバッファとマーカーを要求する", async () => {
    const time = clock();
    const clip: ClipSink = {
      export: vi.fn().mockResolvedValue({ width: 270, height: 480, frameCount: 20, durationMs: 2000 }),
    };
    const api = createBrowserApi({ now: time.now, clip });
    await expect(api.exportHighlightClip("c.mp4", true, null)).rejects.toMatch(/no captured frames/);
    await api.addHighlightMarker({ id: "early", timestamp_ms: 0, label: "", duration_ms: 1000 });
    await api.startRecording("a.mp4");
    time.advance(3000);
    await api.addHighlightMarker({ id: "m", timestamp_ms: 0, label: "", duration_ms: 2000 });
    time.advance(1000);
    await expect(api.exportHighlightClip("c.mp4", true, "early")).rejects.toMatch(/no longer available/);
    const info = await api.exportHighlightClip("c.mp4", true, "m");
    expect(info).toMatchObject({ path: "c.webm", orientation: "portrait", duration_ms: 2000 });
    expect(clip.export).toHaveBeenCalledWith({
      path: "c.webm",
      vertical: true,
      endAt: time.now() - 1000,
      durationMs: 2000,
    });
  });

  it("チャット閾値が 0 や NaN でも最初のコメントまでハイライトを作らない", async () => {
    const parseDirector = vi.spyOn(projectJson, "parseDirector");
    for (const chat_rate_per_min of [0, Number.NaN]) {
      const time = clock();
      const api = createBrowserApi({ now: time.now });
      const director = defaultDirector();
      Object.assign(director.auto_highlight, { enabled: true, audio_peak_db: 0, chat_rate_per_min });
      // Feed the detector a config that bypasses input normalization.
      parseDirector.mockReturnValueOnce(director);
      await api.updateDirector!(director);
      await api.startReplayBuffer();
      time.advance(1000);

      await api.getOutputStats();
      expect((await api.getProject()).highlights).toHaveLength(0);

      await api.simulateComment();
      await api.getOutputStats();
      expect((await api.getProject()).highlights).toMatchObject([{ label: "Chat surge" }]);
    }
  });

  it("3 バスは独立してメーターに反映される", async () => {
    const api = createBrowserApi({ now: () => 12_345 });
    const [mic, desktop] = await api.getAudioState();
    await api.updateAudioSource({ ...mic!, buses: { monitor: false, stream: true, record: false } });
    await api.updateAudioSource({ ...desktop!, buses: { monitor: false, stream: true, record: true } });
    const meters = await api.pollAudioMeters();
    expect(meters.monitor.peak_db).toBe(-96);
    expect(meters.record.peak_db).toBeCloseTo(meters.sources["desktop-audio"]!.peak_db);
    expect(meters.stream.peak_db).toBeGreaterThanOrEqual(meters.record.peak_db);
  });

  it("未知の ID と重複 ID は文字列で reject する", async () => {
    const api = createBrowserApi();
    await expect(api.pinComment("nope", true)).rejects.toBe("Unknown comment 'nope'");
    await expect(api.removeAudioSource("nope")).rejects.toBe("Unknown audio source 'nope'");
    const slide = (await api.getProject()).slides[0]!;
    await expect(api.addSlide(slide)).rejects.toBe("Duplicate slide 'scene-main'");
  });

  it("レイヤーの追加・更新とスライドの追加で重複するフィルター ID を拒否する", async () => {
    const api = createBrowserApi();
    const project = await api.applyPreset("game_stream");
    const slide = project.slides[0]!;
    const layer = slide.layers[0]!;
    const filters = [
      { id: "duplicate", enabled: true, kind: filterDefaults.sharpen },
      { id: "duplicate", enabled: false, kind: filterDefaults.flip },
    ];
    const newLayer = { ...layer, id: "new-layer", filters };
    const newSlide = { ...slide, id: "new-slide", layers: [newLayer] };
    const message = "invalid project: Duplicate filter id 'duplicate' in layer 'new-layer'";

    await expect(api.addLayer(slide.id, newLayer)).rejects.toBe(message);
    await expect(api.updateLayer(slide.id, { ...layer, filters })).rejects.toBe(
      `invalid project: Duplicate filter id 'duplicate' in layer '${layer.id}'`,
    );
    await expect(api.addSlide(newSlide)).rejects.toBe(message);
    expect(() => parseProject(JSON.stringify({ ...project, slides: [newSlide] }))).toThrow(message);
    expect(await api.getProject()).toEqual(project);
  });

  it.each([
    ["壊れた JSON", "{", /serialize/],
    ["配列", "[]", /must be an object/],
    ["slides の型違い", '{"slides":1}', /slides must be an array/],
    ["null のスライド", '{"slides":[null]}', /must be an object/],
    [
      "未知のレイヤー種別",
      '{"slides":[{"id":"a","name":"a","layers":[{"id":"l","name":"l","kind":{"kind":"x"}}]}]}',
      /not a known value/,
    ],
    ["重複スライド", '{"slides":[{"id":"a","name":"a"},{"id":"a","name":"b"}]}', /Duplicate slide/],
  ])("読み込みを拒否する: %s", (_, json, message) => {
    expect(() => parseProject(json)).toThrow(message);
  });

  it.each([
    ["fps がオブジェクト", '{"output":{"fps":{"bad":true}}}', /output\.fps must be a number/],
    ["fps が文字列", '{"output":{"fps":"60"}}', /output\.fps must be a number/],
    ["fps が null", '{"output":{"fps":null}}', /output\.fps must be a number/],
    ["fps が小数", '{"output":{"fps":29.97}}', /output\.fps must be an integer/],
    ["bitrate が配列", '{"output":{"video_bitrate_kbps":[6000]}}', /video_bitrate_kbps must be a number/],
    ["幅が負数", '{"output":{"width":-1}}', /output\.width must be an integer/],
    ["チャンネル数が u16 超過", '{"output":{"audio_channels":65536}}', /audio_channels must be an integer/],
    ["encoder がオブジェクト", '{"output":{"encoder":{}}}', /output\.encoder is not a known value/],
    ["record_enabled が文字列", '{"output":{"record_enabled":"no"}}', /record_enabled must be a boolean/],
    ["record_path が数値", '{"output":{"record_path":1}}', /record_path must be a string/],
    ["rtmp_url が配列", '{"output":{"rtmp_url":[]}}', /rtmp_url must be a string/],
    ["output が配列", '{"output":[]}', /output must be an object/],
    ["キャンバス fps がオブジェクト", '{"dual_canvas":{"landscape":{"fps":{}}}}', /landscape\.fps must be a number/],
    ["コメント時刻が負数", '{"comments":[{"id":"c","timestamp_ms":-1}]}', /timestamp_ms must be an integer/],
  ])("Rust と同じく型違いを拒否する: %s", (_, json, message) => {
    expect(() => parseProject(json)).toThrow(message);
  });

  it("出力設定は Rust と同じ範囲に丸め、未知の項目は捨てる", () => {
    const { output } = parseProject('{"output":{"fps":1000,"video_bitrate_kbps":1,"stream_key":"secret"}}');
    expect(output).toEqual({ ...presetProject("game_stream").output, fps: 240, video_bitrate_kbps: 100 });
  });

  it("出力・キャンバスの解像度上限は flat-core / flat-render と同じ(長辺 7680・短辺 4320、向き不問)", () => {
    expect([MAX_CANVAS_LONG_SIDE, MAX_CANVAS_SHORT_SIDE]).toEqual([7680, 4320]);
    for (const [w, h] of [[8192, 4320], [4320, 8192], [7681, 1], [1, 7681], [4321, 4321], [0, 1]] as const) {
      expect(canvasSizeSupported(w, h), `${w}x${h}`).toBe(false);
    }
    for (const [w, h] of [[7680, 4320], [4320, 7680], [1, 1], [7680, 1]] as const) {
      expect(canvasSizeSupported(w, h), `${w}x${h}`).toBe(true);
    }
    // flat-core の clamp_canvas_size と同じ丸め(Rust 側テストと同じ表)
    const cases: [[number, number], [number, number]][] = [
      [[8192, 4320], [7680, 4320]],
      [[4320, 8192], [4320, 7680]],
      [[7681, 1], [7680, 1]],
      [[16384, 16384], [7680, 4320]],
      [[4321, 4321], [4321, 4320]],
      [[7680, 4320], [7680, 4320]],
      [[4320, 7680], [4320, 7680]],
    ];
    for (const [[w, h], expected] of cases) {
      expect(clampCanvasSize(w, h)).toEqual(expected);
      const size = JSON.stringify({ width: w, height: h, fps: 30, enabled: true });
      const project = parseProject(
        `{"canvas_width":${w},"canvas_height":${h},"output":{"width":${w},"height":${h}},` +
          `"dual_canvas":{"landscape":${size},"portrait":${size}}}`,
      );
      expect([project.canvas_width, project.canvas_height]).toEqual(expected);
      expect([project.output.width, project.output.height]).toEqual(expected);
      expect([project.dual_canvas.landscape.width, project.dual_canvas.landscape.height]).toEqual(expected);
      expect([project.dual_canvas.portrait.width, project.dual_canvas.portrait.height]).toEqual(expected);
      expect(canvasSizeSupported(...expected)).toBe(true);
    }
    // 0 は従来どおり既定値
    const zero = parseProject('{"canvas_width":0,"canvas_height":0}');
    expect([zero.canvas_width, zero.canvas_height]).toEqual([1920, 1080]);
  });

  it("型違いの読み込みは現在のプロジェクトを変えない", async () => {
    const api = createBrowserApi();
    const before = await api.getProject();
    await expect(api.importProjectJson('{"output":{"fps":{"bad":true}}}')).rejects.toMatch(/output\.fps/);
    expect(await api.getProject()).toEqual(before);
  });

  it("省略項目は Rust の serde default と同じ値になる", () => {
    const project = parseProject('{"name":"  ","slides":[{"id":"a","name":"日本語🎮"}]}');
    expect(project.name).toBe("Untitled");
    expect(project.slides[0]).toMatchObject({
      name: "日本語🎮",
      background: "#101014",
      transition: { duration_ms: 450, easing: "ease_in_out" },
    });
  });
});

describe("オーバーレイと編集操作", () => {
  const project = presetProject("game_stream");
  const slide = project.slides[0]!;
  const entry = { id: "s", start_ms: 0, end_ms: 1, text: "こんにちは", language: "ja", translation: "Hello" };

  it("字幕レイヤーが無ければ画面下部に生成し、OFF と消去で隠す", () => {
    const shown = resolveOverlays(project, slide, { state: "live", entry }, true).overlays;
    expect(shown.find((o) => o.type === "subtitle")).toMatchObject({
      text: "こんにちは",
      translation: "Hello",
    });
    for (const [subtitle, enabled] of [
      [{ state: "live", entry }, false],
      [{ state: "cleared" }, true],
    ] as const) {
      const hidden = resolveOverlays(project, slide, subtitle, enabled).overlays;
      expect(hidden.some((o) => o.type === "subtitle")).toBe(false);
    }
  });

  it("非表示の Pinned Comment は、固定中でも別の位置に自動生成しない", () => {
    const hidden = {
      ...slide,
      layers: slide.layers.map((l) =>
        l.kind.kind === "comment_pin" ? { ...l, transform: { ...l.transform, visible: false } } : l,
      ),
    };
    expect(project.comments[0]!.pinned).toBe(true);
    expect(resolveOverlays(project, hidden, { state: "slide" }, true).overlays).toHaveLength(0);
  });

  it("コメントレイヤーに紐付かない固定コメントは engine.rs と同じく自動生成する", () => {
    const other = { ...project.comments[0]!, id: "other" };
    const { overlays } = resolveOverlays({ ...project, comments: [other] }, slide, { state: "slide" }, true);
    // 紐付け先が無いコメントピンレイヤーは保持している文言で出し、other は別枠に出す
    expect(overlays.map((o) => o.key)).toEqual(["comment-pin", "pin-other"]);
  });

  it("ピンを外したコメントレイヤーは表示しない", () => {
    const unpinned = { ...project, comments: project.comments.map((c) => ({ ...c, pinned: false })) };
    expect(resolveOverlays(unpinned, slide, { state: "slide" }, true).overlays).toHaveLength(0);
  });

  it("前面のレイヤーを掴み、非表示は無視する", () => {
    expect(hitTest(slide.layers, { x: 1500, y: 800 })?.id).toBe("camera");
    const hidden = slide.layers.map((l) =>
      l.id === "camera" ? { ...l, transform: { ...l.transform, visible: false } } : l,
    );
    expect(hitTest(hidden, { x: 1500, y: 800 })?.id).toBe("screen");
    expect(hitTest(slide.layers, { x: -10, y: -10 })).toBeUndefined();
  });

  it("リサイズは対角を固定し、最小サイズと吸着を守る", () => {
    const origin = { x: 100, y: 100, width: 400, height: 300 };
    expect(resizeRect(origin, "nw", 900, 900, 1920, 1080, 0).rect).toEqual({
      x: 500 - MIN_LAYER_SIZE,
      y: 400 - MIN_LAYER_SIZE,
      width: MIN_LAYER_SIZE,
      height: MIN_LAYER_SIZE,
    });
    const snapped = resizeRect(origin, "se", 455, 0, 1920, 1080, 14);
    expect(snapped).toMatchObject({ guide_x: 960, rect: { width: 860 } });
    expect(snapRectToCanvas(origin, 1920, 1080, 0)).toMatchObject({ snapped_x: false, x: 100 });
  });

  it("同じ最大 z でぼかし付きの秘密レイヤーがフェードアウトしても、目隠しが最前面に残る", () => {
    const maxZ = 2147483647;
    const secret = {
      id: "secret",
      name: "Secret",
      group_id: null,
      kind: { kind: "color_card" as const, color: "#ff0000" },
      transform: defaultTransform({ z_index: maxZ, blur_radius: 1 }),
    };
    const mask = {
      id: "mask",
      name: "Mask",
      group_id: PRIVACY_GROUP,
      kind: { kind: "color_card" as const, color: "#262d3a" },
      transform: defaultTransform({ z_index: maxZ }),
    };
    const from = { ...slide, id: "a", layers: [secret, mask] };
    const to = {
      ...slide,
      id: "b",
      layers: [mask],
      transition: { easing: "linear" as const, duration_ms: 1000 },
    };
    const mid = interpolateSlides(from, to, 0.5);
    expect(mid.layers.every((l) => l.transform.z_index === maxZ)).toBe(true);
    const { stack } = resolveOverlays(project, mid, { state: "slide" }, true);
    expect(stack.filter((item) => item.type === "layer").map((item) => item.key)).toEqual(["secret", "mask"]);
    expect(stack.at(-1)!.key).toBe("mask");
    // 入力順が逆でも目隠しが最前面
    const reversed = resolveOverlays(project, { ...from, layers: [mask, secret] }, { state: "slide" }, true);
    expect(reversed.stack.at(-1)!.key).toBe("mask");
  });
});

describe("出力制御", () => {
  it("一時停止中は録画だけを止め、再開後も停止時間を除外する", async () => {
    const time = clock();
    const api = createBrowserApi({ now: time.now });
    await expect(api.pauseRecording()).rejects.toMatch(/not running/);
    await api.startRecording("test.mp4");
    await api.startStreaming("srt://[::1]:9000?mode=caller");
    time.advance(1000);
    await api.pauseRecording();
    const paused = await api.getOutputStats();
    time.advance(3000);
    const next = await api.getOutputStats();
    expect(next.recordingPaused).toBe(true);
    expect(next.recording).toEqual(paused.recording);
    expect(next.streaming.elapsed_ms).toBe(4000);
    expect(next.highlightSeconds).toBe(4);
    await api.resumeRecording();
    time.advance(500);
    expect((await api.stopRecording()).elapsed_ms).toBe(1500);
    expect((await api.getOutputStats()).recordingPaused).toBe(false);
  });

  it("単独リプレイは保存時間を守り、停止後も書き出せる", async () => {
    const time = clock();
    const clip = { export: vi.fn().mockResolvedValue({ width: 160, height: 90, frameCount: 50, durationMs: 5000 }) };
    const api = createBrowserApi({ now: time.now, clip });
    const { output } = await api.getProject();
    const saved = await api.updateOutputConfig({ ...output, replay_buffer_seconds: 1,
      encoder_preset: " ", keyframe_interval_secs: 99, record_format: "mkv" });
    expect(saved).toMatchObject({ replay_buffer_seconds: 5, encoder_preset: "veryfast", keyframe_interval_secs: 10 });
    await api.startReplayBuffer();
    time.advance(6500);
    expect(await api.getOutputStats()).toMatchObject({ replayBufferActive: true, highlightSeconds: 5 });
    await expect(api.updateOutputConfig(output)).rejects.toMatch(/Stop recording/);
    await api.stopReplayBuffer();
    await api.exportHighlightClip("instant.mp4", false, null);
    expect(clip.export).toHaveBeenCalledWith(expect.objectContaining({ durationMs: 5000 }));
    await api.startRecording("movie.mkv");
    expect((await api.getOutputStats()).replayBufferActive).toBe(false);
  });

  it.each(["srt://", "srt://:1234", "srt://bad host", "srt://example:0", "srt://host:65536", "srt://host:abc"])(
    "不正な SRT URL を拒否する %s", async (url) => {
      await expect(createBrowserApi().startStreaming(url)).rejects.toMatch(/Invalid/);
    },
  );
});

it("映像候補はコピーを返し、メディアとブラウザの既定値を補う", async () => {
  const api = createBrowserApi();
  const targets = await api.listVideoTargets();
  expect(targets.map((t) => t.sourceSpec)).toEqual(expect.arrayContaining(["screen-0", "camera-0", "color-bars"]));
  targets.length = 0;
  expect((await api.listVideoTargets()).some((t) => t.kind === "window")).toBe(true);
  const project = await api.importProjectJson(JSON.stringify({
    slides: [{ id: "slide", name: "test", layers: [
      { id: "m", name: "clip", kind: { kind: "media", path: "a\nb", volume: 9 } },
      { id: "b", name: "web", kind: { kind: "browser", url: "https://ex\tample.org" } },
    ] }],
  }));
  expect(project.slides[0]!.layers.map((l) => l.kind)).toEqual([
    { kind: "media", path: "ab", playing: true, looping: true, volume: 2, muted: false },
    { kind: "browser", url: "https://example.org", width: 1280, height: 720, fps: 30, css: "" },
  ]);
  expect((await api.getOutputStats()).capture.media).toEqual({ m: "virtual" });
});

it("isolates Program through edits, selection and deletion, then resets it on project replacement", async () => {
  const time = clock();
  const api = createBrowserApi(time);
  const original = await api.applyPreset("game_stream");
  const first = original.slides[0]!;
  const second = original.slides[1]!;
  expect((await api.getStudioMode()).enabled).toBe(false);
  const snapshot = await api.setStudioMode(true);
  expect(snapshot.programSlide).toEqual(first);
  snapshot.programSlide!.layers.length = 0;
  await api.deleteLayer(first.id, first.layers[0]!.id);
  await api.selectSlide(second.id);
  await api.deleteSlide(first.id);
  expect((await api.getStudioMode()).programSlide).toEqual(first);
  expect(await api.transitionToProgram(500, "linear")).toMatchObject({
    programSlide: second, programSlideId: second.id, transitioning: true,
  });
  time.advance(500);
  expect((await api.getStudioMode()).transitioning).toBe(false);
  await api.deleteLayer(second.id, second.layers[0]!.id);
  expect((await api.getStudioMode()).programSlide).toEqual(second);
  const cut = await api.transitionToProgram(0);
  expect(cut.transitioning).toBe(false);
  expect(cut.programSlide!.layers).toEqual(second.layers.slice(1));
  const next = await api.applyPreset("talk_camera");
  expect((await api.getStudioMode()).programSlide).toEqual(next.slides[0]);
  await api.importProjectJson(JSON.stringify(original));
  expect((await api.getStudioMode()).programSlide).toEqual(first);
  expect(await api.setStudioMode(false)).toEqual({
    enabled: false, selectedSlideId: first.id, programSlideId: "", programSlide: null, transitioning: false,
  });
});

it("commits the saved Cut snapshot before a one-shot Fade swaps Preview at 300ms", async () => {
  const time = clock();
  const api = createBrowserApi(time);
  const [a, b] = (await api.getProject()).slides;
  await api.setStudioMode(true);
  await api.selectSlide(b!.id);
  const saved = { ...b!.transition, kind: "cut" as const };
  await api.updateTransition(b!.id, saved);
  const taken = await api.transitionToProgram(300, undefined, "fade", true);
  expect(taken.programSlide!.transition).toEqual(saved);
  await api.updateTransition(b!.id, { ...saved, duration_ms: 99 });
  expect(taken.programSlide!.transition).toEqual(saved);
  time.advance(299);
  expect(await api.getStudioMode()).toMatchObject({
    programSlideId: b!.id, selectedSlideId: b!.id, transitioning: true,
  });
  time.advance(1);
  expect(await api.getStudioMode()).toMatchObject({
    programSlide: taken.programSlide, selectedSlideId: a!.id, transitioning: false,
  });
  expect(await api.transitionToProgram(0, undefined, undefined, true)).toMatchObject({
    programSlideId: a!.id, selectedSlideId: b!.id, transitioning: false,
  });
});

it.each(["omit", "false", "same", "delete", "reselect", "select", "supersede"])("handles swap case %s", async scenario => {
  const time = clock();
  const api = createBrowserApi(time);
  const [a, b, c] = (await api.getProject()).slides;
  await api.setStudioMode(true);
  await api.selectSlide(b!.id);
  if (scenario === "omit") await api.transitionToProgram(300, "linear");
  else await api.transitionToProgram(300, "linear", "fade", scenario !== "false");
  if (scenario === "delete") await api.deleteSlide(a!.id);
  if (scenario === "reselect") await api.selectSlide(b!.id);
  if (scenario === "select" || scenario === "supersede") await api.selectSlide(c!.id);
  if (scenario === "same" || scenario === "supersede") await api.transitionToProgram(300, "linear", "fade", true);
  time.advance(300);
  expect(await api.getStudioMode()).toMatchObject({
    selectedSlideId: scenario === "select" ? c!.id : b!.id,
    programSlideId: scenario === "supersede" ? c!.id : b!.id,
    transitioning: false,
  });
});
