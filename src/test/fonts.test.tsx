import { fireEvent, render, screen } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import { Inspector } from "../components/Inspector";
import { createBrowserApi } from "../lib/browserEngine";
import { composeProgram, FONT_STACK } from "../lib/compositor";
import { parseProject, serializeProject } from "../lib/projectJson";
import { currentSlide, resetStudio, useStudio } from "../store/studio";

const projectWith = (font_family: unknown) => parseProject(JSON.stringify({
  slides: [{ id: "s", name: "Slide", layers: [{ id: "t", name: "Text",
    kind: { kind: "text", text: "配信", font_family } }] }],
}));
const state = useStudio.getState;

it("round trips 128 Unicode scalars, strips Cc, trims twice and omits defaults", () => {
  for (const name of [undefined, null, "　\u0085\n"]) {
    expect(serializeProject(projectWith(name))).not.toContain("font_family");
  }
  for (const name of [42, {}, false, [], "\ud800"]) expect(() => projectWith(name)).toThrow();
  for (const [name, result] of [
    ["  A\u007f" + "𠮷".repeat(126) + " Z", "A" + "𠮷".repeat(126)],
    ["𠮷".repeat(129), "𠮷".repeat(128)], ["\ufeff字", "\ufeff字"],
  ]) {
    const restored = parseProject(serializeProject(projectWith(name)));
    expect(restored.slides[0]!.layers[0]!.kind).toMatchObject({ font_family: result });
  }
});

it("keeps saved and recommended options during loading and caches the system list", async () => {
  const api = createBrowserApi();
  let resolve!: (fonts: string[]) => void;
  const list = vi.spyOn(api, "listSystemFonts").mockReturnValue(new Promise((r) => { resolve = r; }));
  await resetStudio(api);
  await state().addLayer("text");
  const id = state().selectedLayerId!;
  state().patchLayer(id, (layer) => ({ ...layer, kind: { kind: "text", text: "字", font_family: "Saved", font_size: 32, color: "#ffffff" } }));
  const view = render(<Inspector />);
  const select = () => screen.getByRole("combobox", { name: "フォント" });
  expect(select()).toHaveValue("Saved");
  expect(list).not.toHaveBeenCalled();
  fireEvent.click(screen.getByRole("button", { name: "システムフォントを表示" }));
  expect(select()).toBeEnabled();
  fireEvent.change(select(), { target: { value: "Yu Gothic" } });
  expect(select()).toHaveValue("Yu Gothic");
  resolve(["Local Font"]);
  await screen.findByRole("option", { name: "Local Font" });
  fireEvent.change(select(), { target: { value: "Local Font" } });
  expect(currentSlide(state())!.layers.find((l) => l.id === id)!.kind).toMatchObject({ font_family: "Local Font" });
  view.unmount();
  render(<Inspector />);
  await screen.findByRole("option", { name: "Local Font" });
  expect(list).toHaveBeenCalledTimes(1);
  fireEvent.change(select(), { target: { value: "" } });
  expect(currentSlide(state())!.layers.find((l) => l.id === id)!.kind).not.toHaveProperty("font_family");
});

it("keeps the selected name inside a single CSS string on the canvas", () => {
  const project = projectWith("Saved");
  const slide = project.slides[0]!;
  const kind = slide.layers[0]!.kind;
  if (kind.kind !== "text") throw Error();
  kind.font_family = "A'\\,B;\"\n";
  const fonts: string[] = [];
  const ctx = { font: "", save: vi.fn(), restore: vi.fn(), beginPath: vi.fn(), roundRect: vi.fn(),
    clip: vi.fn(), fillRect: vi.fn(), fillText: () => fonts.push(ctx.font) };
  composeProgram(ctx as unknown as CanvasRenderingContext2D, {
    project, slide, time: 0, vertical: false, subtitle: { state: "slide" }, subtitleEnabled: false,
  });
  expect(fonts[0]).toContain("'A\\27 \\5c ,B;\\22 \\a ', " + FONT_STACK);
});

it.each(["empty", "denied"])("keeps recommendations selectable when the browser list is %s", async (mode) => {
  const api = createBrowserApi();
  if (mode === "denied") vi.spyOn(api, "listSystemFonts").mockRejectedValue(new Error("denied"));
  await resetStudio(api);
  await state().addLayer("text");
  render(<Inspector />);
  fireEvent.click(screen.getByRole("button", { name: "システムフォントを表示" }));
  await screen.findByText(mode === "empty" ? /一覧はありません/ : /一覧を取得できません/);
  const select = screen.getByRole("combobox", { name: "フォント" });
  fireEvent.change(select, { target: { value: "Meiryo" } });
  expect(select).toHaveValue("Meiryo");
});
