import { fireEvent, render, screen } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { Inspector } from "../components/Inspector";
import { LayerPanel } from "../components/LayerPanel";
import { createBrowserApi } from "../lib/browserEngine";
import { composeProgram } from "../lib/compositor";
import { parseProject, serializeProject } from "../lib/projectJson";
import { defaultWidget, formatWidgetClock } from "../lib/scene";
import { currentSlide, resetStudio, useStudio } from "../store/studio";

const state = useStudio.getState;
const selected = () => currentSlide(state())!.layers.find((l) => l.id === state().selectedLayerId)!.kind;
const click = (name: string) => fireEvent.click(screen.getByRole("button", { name }));
const change = (label: string, value: string) => fireEvent.change(screen.getByLabelText(label), { target: { value } });
const roundTrip = () => {
  const project = parseProject(serializeProject(state().project));
  const layer = project.slides.flatMap((slide) => slide.layers).find((l) => l.id === state().selectedLayerId);
  expect(layer?.kind).toEqual(selected());
};

afterEach(() => { vi.restoreAllMocks(); });

it("adds a widget, edits colors and duration, pauses, resumes and switches modes", async () => {
  await resetStudio(createBrowserApi());
  render(<><LayerPanel /><Inspector /></>);
  click("ウィジェット");
  await screen.findByLabelText("ウィジェットの種別");
  expect(selected()).toEqual(defaultWidget());
  const duration = "カウントダウン時間（秒）";
  change(duration, "90");
  fireEvent.blur(screen.getByLabelText(duration));
  change("背景色", "#010203");
  expect(selected()).toMatchObject({ duration_sec: 90, bg_color: [1, 2, 3, 224] });
  const now = vi.spyOn(Date, "now").mockReturnValue(10000);
  click("開始");
  expect(selected()).toMatchObject({ running: true, started_at_ms: 10000 });
  roundTrip();
  now.mockReturnValue(11750);
  click("一時停止");
  expect(selected()).toMatchObject({ running: false, elapsed_ms: 1750 });
  now.mockReturnValue(14000);
  click("開始");
  now.mockReturnValue(14250);
  click("一時停止");
  expect(selected()).toMatchObject({ elapsed_ms: 2000 });
  click("リセット");
  expect(selected()).toMatchObject({ running: false, elapsed_ms: 0 });
  change("ウィジェットの種別", "stopwatch");
  expect(selected()).toMatchObject({ widget_kind: "stopwatch", label: "経過時間" });
  expect(screen.queryByLabelText(duration)).toBeNull();
  click("開始");
  roundTrip();
  change("ウィジェットの種別", "chat_alert");
  expect(selected()).toMatchObject({ widget_kind: "chat_alert", running: false, label: "NEW COMMENT" });
  expect(screen.queryByRole("button", { name: "開始" })).toBeNull();
  change("見出しラベル", "お知らせ");
  roundTrip();
  change("ウィジェットの種別", "countdown");
  expect(selected()).toMatchObject({ label: "お知らせ", duration_sec: 90, widget_kind: "countdown" });
  roundTrip();
});

it("keeps full seconds until expiry, handles future starts and limits elapsed time", () => {
  const clock = { ...defaultWidget(), running: true, started_at_ms: 5000 };
  expect(formatWidgetClock(clock, 4000)).toBe("05:00");
  expect(formatWidgetClock(clock, 5999)).toBe("05:00");
  expect(formatWidgetClock(clock, 306000)).toBe("00:00");
  expect(formatWidgetClock({ ...clock, running: false, elapsed_ms: 60000 }, 306000)).toBe("04:00");
  expect(formatWidgetClock({ ...clock, widget_kind: "stopwatch" }, 3606000)).toBe("01:00:01");
  expect(formatWidgetClock({ ...clock, widget_kind: "stopwatch" }, 1e10)).toBe("24:00:00");
});

const parse = (fields: object) => parseProject(JSON.stringify({
  slides: [{ id: "s", name: "S", layers: [{ id: "w", name: "W", kind: { kind: "widget", ...fields } }] }],
}));

it("validates widget defaults, bounds and RGBA channels", () => {
  const kind = (fields: object) => parse(fields).slides[0]!.layers[0]!.kind;
  expect(kind({})).toEqual(defaultWidget());
  expect(kind({ duration_sec: 0 })).toMatchObject({ duration_sec: 1 });
  expect(kind({ duration_sec: 90000, elapsed_ms: 90000000 })).toMatchObject({ duration_sec: 86400, elapsed_ms: 86400000 });
  expect(() => kind({ accent_color: [0, 0, 0, 256] })).toThrow();
  expect(() => kind({ widget_kind: "unknown" })).toThrow();
});

it("shows samples only in preview and uses the latest unpinned comment in program", () => {
  const project = parse({ widget_kind: "chat_alert", label: "NEW COMMENT" });
  const ctx = { save: vi.fn(), restore: vi.fn(), beginPath: vi.fn(), roundRect: vi.fn(), clip: vi.fn(),
    fill: vi.fn(), fillText: vi.fn(), fillRect: vi.fn(), measureText: () => ({ width: 30 }) };
  const draw = (preview: boolean, vertical: boolean) => {
    ctx.fillText.mockClear();
    composeProgram(ctx as unknown as CanvasRenderingContext2D, {
      project, slide: project.slides[0]!, time: 0, vertical, preview, subtitle: { state: "slide" }, subtitleEnabled: false,
    });
    return ctx.fillText.mock.calls.map(([text]) => text);
  };
  expect(draw(false, false)).toEqual([]);
  expect(draw(true, true)).toContain("視聴者（見本）");
  const comment = { id: "1", author: "A", message: "こんにちは", pinned: false, platform: "demo", timestamp_ms: 1 };
  project.comments.push(comment, { ...comment, id: "2", author: "B", message: "こんばんは" });
  for (const vertical of [true, false]) expect(draw(false, vertical)).toEqual(["NEW COMMENT", "B", "こんばんは"]);
});
