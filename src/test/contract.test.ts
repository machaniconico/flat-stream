// @vitest-environment node
// TS 側の写しが Rust 側とずれていないことを確認する。
// fixtures/rust-core.json は flat-core の実出力(プリセット・Magic Move・スナップ)。
import { readFileSync } from "node:fs";
import { describe, expect, it, vi } from "vitest";
import { presetProject } from "../lib/presets";
import { parseProject, serializeProject } from "../lib/projectJson";
import { sampleTransition, snapRectToCanvas } from "../lib/scene";
import { createTauriApi } from "../lib/studioApi";
import type { PresetKind, Project, Rect, Slide, SnapResult } from "../lib/types";
import fixture from "./fixtures/rust-core.json";

const read = (path: string) => readFileSync(`${process.cwd()}/${path}`, "utf8");
const camel = (value: string) => value.replace(/_(\w)/g, (_, c: string) => c.toUpperCase());
const presets = fixture.presets as unknown as Record<PresetKind, Project>;

const expectClose = (actual: unknown, expected: unknown, path = "$") => {
  if (typeof expected === "number") {
    // Rust は f32
    expect(actual as number, path).toBeCloseTo(expected, 2);
  } else if (expected && typeof expected === "object") {
    expect(Object.keys(actual as object).sort(), path).toEqual(Object.keys(expected).sort());
    for (const [key, value] of Object.entries(expected)) {
      expectClose((actual as Record<string, unknown>)[key], value, `${path}.${key}`);
    }
  } else {
    expect(actual, path).toEqual(expected);
  }
};

describe("Tauri IPC 契約", () => {
  const commandsSource = read("src-tauri/src/commands.rs");
  const registered = [...read("src-tauri/src/lib.rs").matchAll(/commands::(\w+)/g)].map((m) => m[1]!);
  const parameters = new Map<string, string[]>();
  const browserKeys = new Map<string, string[]>([
    ["get_browser_source_status", ["slideId", "layerId"]],
    ["refresh_browser_source", ["slideId", "layerId"]],
    ["begin_browser_source_registration", ["slideId", "layerId", "kind"]],
    ["approve_browser_localhost", ["slideId", "layerId", "ticket"]],
    ["register_browser_local_html", ["slideId", "layerId", "ticket", "html"]],
  ]);
  for (const match of commandsSource.matchAll(
    /#\[tauri::command(?:\([^)]*\))?\]\s*pub (?:async )?fn (\w+)\(([\s\S]*?)\)\s*(?:->|\{)/g,
  )) {
    const names = match[2]!
      .split(/,(?![^<]*>)/)
      .map((part) => part.trim())
      .filter(Boolean)
      .map((part) => part.split(":")[0]!.trim())
      .filter((name) => name !== "studio" && name !== "webview")
      .map(camel);
    const keys = browserKeys.get(match[1]!);
    if (keys) expect(names, match[1]).toStrictEqual(["request"]);
    parameters.set(match[1]!, keys ?? names);
  }

  it("全コマンドを正しい名前と引数名で invoke する", async () => {
    const invoke = vi.fn().mockResolvedValue(null);
    const api = createTauriApi(invoke) as unknown as Record<string, (...a: unknown[]) => unknown>;
    const methods = Object.keys(api).filter((key) => key !== "backend");
    for (const method of methods) await api[method]!(1, 2, 3);

    const called = invoke.mock.calls.map((call) => call[0] as string);
    expect([...called].sort()).toEqual([...registered].sort());
    expect(registered.length).toBeGreaterThanOrEqual(44);
    for (const command of ["get_discovered_audio_plugins", "scan_audio_plugins"]) {
      expect(parameters.get(command)).toStrictEqual([]);
      expect(invoke.mock.calls.filter(([name]) => name === command)).toStrictEqual([[command]]);
    }
    expect(called).toContain("list_video_targets");
    expect(called).toContain("list_system_fonts");
    expect(called).toEqual(expect.arrayContaining(["get_studio_mode", "set_studio_mode", "transition_to_program"]));
    for (const [command, args] of invoke.mock.calls as [string, object?][]) {
      expect(Object.keys(args ?? {}).sort(), command).toEqual([...parameters.get(command)!].sort());
    }
    // メソッド名はコマンド名の camelCase
    expect(methods.sort()).toEqual(registered.map(camel).sort());
  });
});

describe("flat-core との一致", () => {
  it.each(Object.keys(presets) as PresetKind[])("プリセット %s", (kind) => {
    expectClose(JSON.parse(serializeProject(presetProject(kind))), presets[kind]);
  });

  it("Rust の to_json をブラウザ版が読み込める", () => {
    for (const project of Object.values(presets)) {
      expectClose(JSON.parse(serializeProject(parseProject(JSON.stringify(project)))), project);
    }
  });

  it.each([
    ["p4", "veryfast"],
    ["bogus", "veryfast"],
    ["FaStEr", "faster"],
    ["VERYSLOW", "veryslow"],
  ])("エンコーダープリセット %s を %s にサニタイズする", (preset, expected) => {
    const project = parseProject(JSON.stringify({ output: { encoder_preset: preset } }));
    expect(project.output.encoder_preset).toBe(expected);
  });

  it("Magic Move の補間", () => {
    for (const sample of fixture.samples) {
      const [from, to] = presets[sample.preset as PresetKind].slides as [Slide, Slide];
      const { slide } = sampleTransition(from, to, sample.elapsed, true);
      const expected = sample.slide as unknown as Slide;
      expect(slide.layers.map((l) => l.id)).toEqual(expected.layers.map((l) => l.id));
      slide.layers.forEach((layer, index) => {
        expectClose(layer.transform, expected.layers[index]!.transform, `${sample.preset}@${sample.elapsed}`);
        expect(layer.kind).toEqual(expected.layers[index]!.kind);
      });
    }
  });

  it("スナップ", () => {
    for (const { rect, result } of fixture.snaps as { rect: Rect; result: SnapResult }[]) {
      expectClose(snapRectToCanvas(rect, 1920, 1080, 14), result);
    }
  });
});

it("filter stacks round-trip with Rust defaults and bounds, omitting empty stacks", () => {
  const parse = (filters: unknown) => parseProject(JSON.stringify({
    slides: [{ id: "s", name: "S", layers: [{ id: "a", name: "A", kind: { kind: "camera" }, filters }] }],
  })).slides[0]!.layers[0]!;
  expect(parse([])).not.toHaveProperty("filters");
  const layer = parse([
    { id: "k", kind: { type: "chroma_key", key_color: "#oops", smoothness: -1, spill: 5 } },
    { id: "c", enabled: false, kind: { type: "color_correction", brightness: 2, contrast: -3, saturation: 4, gamma: 0 } },
    { id: "s", kind: { type: "sharpen", amount: 5 } },
    { id: "f", kind: { type: "flip", horizontal: true } },
  ]);
  expect(layer.filters).toEqual([
    { id: "k", enabled: true, kind: { type: "chroma_key", key_color: "#00b140", similarity: 0.35, smoothness: 0, spill: 1 } },
    { id: "c", enabled: false, kind: { type: "color_correction", brightness: 1, contrast: -1, saturation: 1, gamma: 0.1 } },
    { id: "s", enabled: true, kind: { type: "sharpen", amount: 2 } },
    { id: "f", enabled: true, kind: { type: "flip", horizontal: true, vertical: false } },
  ]);
  expect(parse(layer.filters)).toEqual(layer);
  expect(() => parse([{ id: "x", kind: { type: "unknown" } }])).toThrow();
  expect(() => parse([{ id: "x", kind: { type: "flip", horizontal: 1 } }])).toThrow();
});

describe("配信コマンドの契約", () => {
  const handler = read("src-tauri/src/lib.rs").match(/tauri::generate_handler!\[([\s\S]*?)\]/)?.[1];
  const commands = read("src-tauri/src/commands.rs");

  function expectCommand(name: string, args: string[]) {
    expect(handler).toMatch(new RegExp("\\bcommands::" + name + "\\b"));
    const signature = new RegExp("#\\[tauri::command\\]\\s*pub (?:async )?fn " + name + "\\(([^)]*)\\)");
    const parameters = commands.match(signature)?.[1]?.split(",")
      .map((part) => part.split(":")[0]!.trim())
      .filter((arg) => arg && arg !== "studio");
    expect(parameters, name).toEqual(args);
  }

  it("start_multi_stream / stop_stream_target / set_stream_targets が登録され引数名が一致する", async () => {
    expectCommand("start_multi_stream", ["targets"]);
    expectCommand("stop_stream_target", ["id"]);
    expectCommand("set_stream_targets", ["targets"]);

    const invoke = vi.fn().mockResolvedValue(null);
    const api = createTauriApi(invoke);
    const target = {
      id: "main", platform: "custom", name: "Main", url_base: "rtmp://example.test/live",
      orientation: "landscape", enabled: true,
    } as const;
    const requests = [{ ...target, stream_key: "test-key" }];
    await api.startMultiStream(requests);
    await api.stopStreamTarget(target.id);
    await api.setStreamTargets([target]);
    expect(invoke.mock.calls).toStrictEqual([
      ["start_multi_stream", { targets: requests }],
      ["stop_stream_target", { id: target.id }],
      ["set_stream_targets", { targets: [target] }],
    ]);
  });

  it("start_streaming と stop_streaming のコマンド契約が変わっていない", async () => {
    expectCommand("start_streaming", ["url"]);
    expectCommand("stop_streaming", []);

    const invoke = vi.fn().mockResolvedValue(null);
    const api = createTauriApi(invoke);
    const url = "rtmp://example.test/live/test-key";
    await api.startStreaming(url);
    await api.stopStreaming();
    expect(invoke.mock.calls).toStrictEqual([["start_streaming", { url }], ["stop_streaming"]]);
  });
});

it("fixtures/rust-core.json のプリセットに stream_targets が存在しない", () => {
  expect(Object.keys(fixture.presets).length).toBeGreaterThan(0);
  for (const [kind, project] of Object.entries(fixture.presets)) {
    expect(project, kind).not.toHaveProperty("stream_targets");
  }
});

it("serializes take overrides and leaves legacy IPC payloads unchanged", async () => {
  const invoke = vi.fn().mockResolvedValue(null);
  const api = createTauriApi(invoke);
  await api.transitionToProgram(300, "linear", "fade", false);
  await api.transitionToProgram(500, "spring");
  expect(JSON.parse(JSON.stringify(invoke.mock.calls))).toEqual([
    ["transition_to_program", { durationMs: 300, easing: "linear", kind: "fade", swap: false }],
    ["transition_to_program", { durationMs: 500, easing: "spring" }],
  ]);
});

it("stream health commands use exact retry arguments and zero argument export", async () => {
  const handler = read("src-tauri/src/lib.rs").match(/tauri::generate_handler!\[([\s\S]*?)\]/)?.[1];
  const commands = read("src-tauri/src/commands.rs");
  for (const [command, expected] of [
    ["retry_stream_reconnect", ["target_id"]],
    ["export_diagnostic_bundle", []],
  ] as const) {
    expect(handler).toMatch(new RegExp(`\\bcommands::${command}\\b`));
    const signature = commands.match(new RegExp(
      `#\\[tauri::command\\]\\s*pub async fn ${command}\\(([\\s\\S]*?)\\)\\s*->`,
    ))?.[1];
    expect(signature).toBeDefined();
    expect(signature).not.toMatch(/AppHandle/);
    const names = signature!.split(",").map((part) => part.split(":")[0]!.trim()).filter(Boolean);
    expect(names).toContain("studio");
    expect(names.filter((name) => name !== "studio")).toEqual(expected);
  }

  const status = { reconnecting: true, nextRetryInMs: 0 };
  const diagnostic = '{"schema_version":1}\n';
  const invoke = vi.fn()
    .mockResolvedValueOnce(status)
    .mockResolvedValueOnce(status)
    .mockResolvedValueOnce(status)
    .mockResolvedValueOnce(diagnostic);
  const api = createTauriApi(invoke);
  expect(Object.keys(api)).toEqual(expect.arrayContaining(["retryStreamReconnect", "exportDiagnosticBundle"]));
  expect(await api.retryStreamReconnect()).toBe(status);
  expect(await api.retryStreamReconnect(null)).toBe(status);
  expect(await api.retryStreamReconnect("t2")).toBe(status);
  expect(await Reflect.apply(api.exportDiagnosticBundle, api, [1, 2, 3])).toBe(diagnostic);
  expect(invoke.mock.calls).toEqual([
    ["retry_stream_reconnect", { targetId: null }],
    ["retry_stream_reconnect", { targetId: null }],
    ["retry_stream_reconnect", { targetId: "t2" }],
    ["export_diagnostic_bundle"],
  ]);
});

it("keeps the rust core contract fixture byte identical", async () => {
  const { createHash } = await import("node:crypto");
  const bytes = readFileSync(`${process.cwd()}/src/test/fixtures/rust-core.json`);
  expect(createHash("sha256").update(bytes).digest("hex"))
    .toBe("67d323ecdfc581dded765cf729b3c9df0f3aeb2bab44e66502b2f0bcdb58468c");
});
