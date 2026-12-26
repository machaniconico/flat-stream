// Run in a browser against pnpm dev with
// (await import("/src/test/transitionCanvas.ts")).checkTransitionPixels()
import { composeProgram } from "../lib/compositor";
import { emptyProject, slide } from "../lib/presets";
import { defaultTransform } from "../lib/scene";
import type { Layer, TransitionKind } from "../lib/types";
import fixture from "./fixtures/transition-parity.json";

const { width, height, progress, samples } = fixture;

// Encode (x, y, scene) in RGB, matching flat-render/tests/transitions.rs.
function pattern(incoming: boolean) {
  const layers = Array.from({ length: width * height }, (_, i): Layer => {
    const x = i % width, y = Math.floor(i / width);
    const color = incoming ? `rgb(${192 - 3 * x},${192 - 4 * y},200)` : `rgb(${3 * x},${4 * y},0)`;
    return {
      id: String(i), name: String(i), group_id: null,
      kind: { kind: "color_card", color },
      transform: defaultTransform({ x, y, width: 1, height: 1 }),
    };
  });
  return slide(incoming ? "b" : "a", "pattern", "#000", layers);
}

export function checkTransitionPixels() {
  const project = emptyProject();
  project.canvas_width = width;
  project.canvas_height = height;
  Object.assign(project.dual_canvas.landscape, { width, height });
  const canvas = document.createElement("canvas");
  Object.assign(canvas, { width, height });
  const ctx = canvas.getContext("2d", { willReadFrequently: true })!;
  const from = pattern(false), to = pattern(true);
  const failures: string[] = [];
  let checks = 0;
  for (const [name, points] of Object.entries(samples)) {
    to.transition.kind = name as TransitionKind;
    for (const [i, p] of progress.entries()) {
      ctx.clearRect(0, 0, width, height);
      composeProgram(ctx, {
        project, slide: to, blend: { from, progress: p }, vertical: false,
        time: 0, subtitle: { state: "slide" }, subtitleEnabled: false,
      });
      if (!ctx.imageSmoothingEnabled || ctx.globalAlpha !== 1 || ctx.globalCompositeOperation !== "source-over")
        throw Error(`Canvas state leaked after ${name}`);
      const pixels = ctx.getImageData(0, 0, width, height).data;
      for (const point of points) {
        const [x, y, ...colors] = point as [number, number, ...number[][]];
        const offset = 4 * (y * width + x);
        const actual = pixels.slice(offset, offset + 4);
        const expected = [...colors[i]!, 255];
        const tolerance = p === 0 || p === 1 ? 0 : 2;
        if (actual.some((channel, c) => Math.abs(channel - expected[c]!) > tolerance))
          failures.push(`${name} ${p} (${x},${y}) expected ${expected}, got ${actual}`);
        checks++;
      }
    }
  }
  // Leave the previous frame in place to detect accidental source-over blending.
  const red = slide("red", "A", "#ff0000", []);
  const blue = slide("blue", "B", "#0000ff55", []);
  for (const kind of ["zoom_in", "zoom_out", "cross_zoom", "pixelate", "flash"] as const) {
    blue.transition.kind = kind;
    composeProgram(ctx, {
      project, slide: blue, blend: { from: red, progress: 0.5 }, vertical: false,
      time: 0, subtitle: { state: "slide" }, subtitleEnabled: false,
    });
    const [r, g, b, a] = ctx.getImageData(0, 0, 1, 1).data;
    const actual = [r! * a! / 255, g! * a! / 255, b! * a! / 255, a!];
    const expected = kind === "flash" ? [165.75, 76.5, 106.25, 195.5] : [127.5, 0, 42.5, 170];
    if (actual.some((v, i) => Math.abs(v - expected[i]!) > 2))
      failures.push(`${kind} premultiplied RGBA expected ${expected}, got ${actual}`);
    checks++;
  }
  if (failures.length) throw Error(failures.join("\n"));
  return checks;
}
