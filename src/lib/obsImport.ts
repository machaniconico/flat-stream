// crates/flat-core/src/obs_import.rs のブラウザ版
import { emptyProject, slide } from "./presets";
import { defaultTransform, sanitizeLayer } from "./scene";
import type { LayerKind, ObsImportReport, ObsImportResult } from "./types";

export const MAX_OBS_BYTES = 10 * 1024 * 1024;
type Fields = Record<string, unknown>;
const fields = (v: unknown): Fields => v && typeof v === "object" ? v as Fields : {};
const str = (v: unknown) => typeof v === "string" ? v : "";
const num = (v: unknown, fallback = 0) => typeof v === "number" ? Math.fround(v) : fallback;

function sourceKind(id: string, s: Fields): LayerKind | null {
  switch (id) {
    case "monitor_capture": case "display_capture": case "xshm_input": case "pipewire-desktop-capture-source":
      return { kind: "screen", source_id: "" };
    case "window_capture": case "xcomposite_input": case "pipewire-window-capture-source": case "game_capture":
      return { kind: "window", source_id: "", title: str(s.window) };
    case "dshow_input": case "v4l2_input": case "av_capture_input": case "macos-avcapture":
      return { kind: "camera", device_id: "" };
    case "image_source":
      return { kind: "image", path: str(s.file) };
    case "text_gdiplus": case "text_gdiplus_v2": case "text_gdiplus_v3": case "text_ft2_source": case "text_ft2_source_v2":
      return { kind: "text", text: str(s.text), font_size: 32, color: "#f5f5f7" };
    case "ffmpeg_source": case "vlc_source":
      return { kind: "media", path: str(s.local_file) || str(s.input), looping: s.looping !== false,
        playing: true, volume: 1, muted: false };
    case "browser_source":
      return { kind: "browser", url: str(s.url), width: Math.trunc(num(s.width, 1280)),
        height: Math.trunc(num(s.height, 720)), css: "", fps: 30 };
    default:
      return null;
  }
}

function transform(item: Fields, settings: Fields, z: number) {
  const axis = (key: string, dimension: string, fallback: number) => {
    const bounds = num(fields(item.bounds)[key]);
    const native = num(settings[dimension]);
    const base = native > 0 ? native : bounds > 0 ? bounds : fallback;
    const size = bounds > 0 ? bounds : Math.fround(base * Math.abs(num(fields(item.scale)[key], 1)));
    return { base, size };
  };
  const defaults = defaultTransform();
  const w = axis("x", "width", defaults.width);
  const h = axis("y", "height", defaults.height);
  const pos = fields(item.pos);
  return {
    ...defaults, x: num(pos.x), y: num(pos.y), width: w.size, height: h.size,
    rotation: num(item.rot), z_index: z, visible: item.visible !== false, locked: item.locked === true,
    crop: {
      left: num(item.crop_left) / w.base, right: num(item.crop_right) / w.base,
      top: num(item.crop_top) / h.base, bottom: num(item.crop_bottom) / h.base,
    },
  };
}

export function parseObsSceneCollection(json: string): ObsImportResult {
  const encoder = new TextEncoder();
  if (json.length > MAX_OBS_BYTES || encoder.encode(json).length > MAX_OBS_BYTES) {
    throw new Error("OBS JSON は 10 MiB 以下にしてください。");
  }
  let root: Fields;
  try {
    root = fields(JSON.parse(json));
  } catch {
    throw new Error("OBS JSON が不正です。");
  }
  if (!Array.isArray(root.sources)) throw new Error("OBS JSON に sources 配列がありません。");
  const sources: unknown[] = root.sources;
  const names = new Map<string, number>();
  const uuids = new Map<string, number>();
  sources.forEach((raw, i) => {
    const source = fields(raw);
    if (str(source.name)) names.set(str(source.name), i);
    if (str(source.uuid)) uuids.set(str(source.uuid), i);
  });
  const project = emptyProject(str(root.name).trim() ? str(root.name) : undefined);
  const report: ObsImportReport = { imported_slides: 0, imported_layers: 0, warnings: [], unsupported_sources: [] };
  const unsupported = new Set<number>();
  let budget = MAX_OBS_BYTES * 4;
  const sizes = new Map<number, number>();
  sources.forEach((rawScene, i) => {
    const scene = fields(rawScene);
    if (scene.id !== "scene") return;
    const next = slide(`obs-scene-${i}`, str(scene.name), "#101014", []);
    project.slides.push(next);
    const items = fields(scene.settings).items;
    if (!Array.isArray(items)) return;
    const occurrences = new Map<number, number>();
    items.forEach((raw, z) => {
      budget -= 512;
      if (budget < 0) throw new Error("OBS の展開後のデータが大きすぎます。");
      const item = fields(raw);
      const name = str(item.name);
      const uuid = str(item.source_uuid);
      const index = uuids.get(uuid) ?? names.get(name);
      if (index === undefined) {
        report.warnings.push(`参照先が見つかりません。「${name || uuid}」をスキップしました。`);
        return;
      }
      const source = fields(sources[index]);
      const label = str(source.name);
      const settings = fields(source.settings);
      if (!sizes.has(index)) {
        const data = ["window", "file", "text", "local_file", "input", "url"].map(k => str(settings[k]));
        sizes.set(index, encoder.encode(label + data.join("")).length);
      }
      budget -= sizes.get(index)!;
      if (budget < 0) throw new Error("OBS の展開後のデータが大きすぎます。");
      const kind = sourceKind(str(source.id), settings);
      if (!kind) {
        if (!unsupported.has(index)) {
          unsupported.add(index);
          report.unsupported_sources.push(`${label} (${str(source.id)})`);
          report.warnings.push(`未対応のソース「${label}」(${str(source.id)}) をスキップしました。`);
        }
        return;
      }
      const count = occurrences.get(index) ?? 0;
      occurrences.set(index, count + 1);
      next.layers.push(sanitizeLayer({
        id: `obs-layer-${index}-${count}`, name: label, group_id: null, kind, transform: transform(item, settings, z),
      }));
      report.imported_layers++;
    });
  });
  report.imported_slides = project.slides.length;
  if (!report.imported_slides) throw new Error("OBS JSON にシーンがありません。");
  const current = project.slides.findIndex(s => s.name === root.current_scene);
  if (current > 0) project.slides.unshift(project.slides.splice(current, 1)[0]!);
  return { project, report };
}
