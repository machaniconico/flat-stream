import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, it, vi } from "vitest";
import App from "../App";
import { AudioMatrix } from "../components/AudioMatrix";
import { Inspector } from "../components/Inspector";
import { SlideBar } from "../components/SlideBar";
import { createBrowserApi } from "../lib/browserEngine";
import { deleteCollection, duplicateCollection, listCollections, loadCollection, saveCollection } from "../lib/collections";
import { DEFAULT_HOTKEYS, formatEventCombo, isEditableTarget, loadHotkeys, saveHotkeys } from "../lib/hotkeys";
import { parseProject } from "../lib/projectJson";
import { currentSlide, flushWrites, resetStudio, useStudio } from "../store/studio";

const state = useStudio.getState;
const slide = () => currentSlide(state())!;
const selected = () => slide().layers.find((l) => l.id === state().selectedLayerId)!;
const button = (name: string) => screen.getByRole("button", { name });

beforeEach(async () => {
  localStorage.clear();
  await resetStudio(createBrowserApi());
});

it("sanitizes advanced audio and omits neutral fields", () => {
  const source = { id: "mic", name: "mic", balance: -4, sync_offset_ms: 5555,
    mono_downmix: true, eq_low_db: 14, eq_mid_db: -20, eq_high_db: 0 };
  const parsed = parseProject(JSON.stringify({ audio_sources: [source] })).audio_sources[0];
  expect(parsed).toMatchObject({ balance: -1, sync_offset_ms: 2000, mono_downmix: true, eq_low_db: 12, eq_mid_db: -12 });
  expect(parsed).not.toHaveProperty("eq_high_db");
});

it("adjusts DSP and resets only EQ", async () => {
  render(<AudioMatrix />);
  const channel = within(screen.getByRole("listitem", { name: state().project.audio_sources[0]!.name }));
  fireEvent.click(channel.getByRole("button", { name: "詳細 DSP / 同期" }));
  const offset = channel.getByLabelText("同期オフセット (ms)");
  fireEvent.change(offset, { target: { value: "150" } });
  fireEvent.blur(offset);
  fireEvent.change(channel.getByLabelText("Low 120 Hz"), { target: { value: "4" } });
  fireEvent.change(channel.getByLabelText("L/R バランス"), { target: { value: "0.6" } });
  fireEvent.click(channel.getByLabelText("モノラルにダウンミックス"));
  await flushWrites();
  expect((await state().api.getProject()).audio_sources[0]).toMatchObject({
    sync_offset_ms: 150, balance: 0.6, mono_downmix: true, eq_low_db: 4,
  });
  fireEvent.click(channel.getByRole("button", { name: "EQ をリセット" }));
  expect(state().project.audio_sources[0]).not.toHaveProperty("eq_low_db");
  expect(state().project.audio_sources[0]?.balance).toBe(0.6);
});

it("duplicates layers, groups drag history, preserves unrelated state and clears redo on edits", async () => {
  await state().addLayer("text");
  const original = selected();
  await state().duplicateLayer(original.id);
  const copy = selected();
  expect(copy.id).not.toBe(original.id);
  expect(copy.transform).toMatchObject({ x: original.transform.x + 24, y: original.transform.y + 24 });
  const group = Symbol();
  for (const x of [31, 42, 53]) {
    state().patchLayer(copy.id, (l) => ({ ...l, transform: { ...l.transform, x } }), undefined, group);
  }
  state().patchAudio("mic", { balance: -0.4 });
  await state().undo();
  expect(selected()).toEqual(copy);
  await state().undo();
  expect(selected()).toEqual(original);
  expect(slide().layers).not.toContainEqual(copy);
  await state().redo();
  expect(selected()).toEqual(copy);
  expect((await state().api.getProject()).slides).toEqual(state().project.slides);
  expect(state().project.audio_sources[0]?.balance).toBe(-0.4);
  await state().deleteLayer(copy.id);
  expect(state().canRedo).toBe(false);
  await state().undo();
  expect(selected()).toEqual(copy);
});

it("bounds history at 50, resets on import and does not switch while live", async () => {
  const id = slide().id;
  for (let i = 0; i < 52; i++) await state().renameSlide(id, String(i));
  for (let i = 0; i < 50; i++) await state().undo();
  expect(slide().name).toBe("1");
  expect(state().canUndo).toBe(false);
  await state().toggleRecording();
  await state().redo();
  expect(slide().name).toBe("1");
  await state().toggleRecording();
  await state().importJson(JSON.stringify(state().project));
  expect(state().canRedo).toBe(false);
});

it("duplicates slides with Magic Move IDs and supports inline rename, deletion and undo", async () => {
  const base = slide();
  const view = render(<SlideBar />);
  fireEvent.click(button("スライドを複製"));
  expect(slide().id).not.toBe(base.id);
  expect(slide().layers).toEqual(base.layers);
  fireEvent.click(button("スライド名を変更"));
  const input = screen.getByLabelText("スライド名");
  fireEvent.change(input, { target: { value: "  Intro " } });
  fireEvent.keyDown(input, { key: "Enter" });
  view.unmount();
  await flushWrites();
  expect(slide().name).toBe("Intro");
  expect((await state().api.getProject()).slides.at(-1)?.name).toBe("Intro");
  await state().deleteSlide(slide().id);
  await state().undo();
  expect(slide().name).toBe("Intro");
  await state().undo();
  expect(slide().name).toBe(base.name + " のコピー");
  await state().undo();
  expect(slide()).toEqual(base);
});

it("applies all five transform presets and undoes a reorder as one operation", async () => {
  await state().addLayer("screen");
  await state().addLayer("text");
  const before = slide();
  state().moveLayer(selected().id, -1);
  expect(slide()).not.toEqual(before);
  await state().undo();
  expect(slide()).toEqual(before);
  state().patchLayer(selected().id, (l) => ({ ...l, transform: { ...l.transform, width: 200, height: 200, rotation: 90 } }));
  render(<Inspector />);
  fireEvent.click(button("回転リセット"));
  fireEvent.click(button("水平中央"));
  fireEvent.click(button("垂直中央"));
  expect(selected().transform).toMatchObject({ rotation: 0, x: 860, y: 440 });
  fireEvent.click(button("画面にフィット"));
  expect(selected().transform).toMatchObject({ x: 420, y: 0, width: 1080, height: 1080 });
  fireEvent.click(button("引き伸ばし"));
  expect(selected().transform).toMatchObject({ x: 0, y: 0, width: 1920, height: 1080 });
});

it("normalizes hotkeys, ignores editable targets and falls back when storage fails", () => {
  expect(formatEventCombo(new KeyboardEvent("keydown", { key: "z", ctrlKey: true, shiftKey: true }))).toBe("Ctrl+Shift+Z");
  for (const tag of ["input", "textarea", "select"]) expect(isEditableTarget(document.createElement(tag))).toBe(true);
  const storage = vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => { throw new Error("blocked"); });
  try {
    expect(saveHotkeys({ ...DEFAULT_HOTKEYS, redo: "" })).toBe(false);
    expect(loadHotkeys().redo).toBe("");
    expect(saveCollection("temp", JSON.stringify(state().project))).toBe(false);
    expect(listCollections()).toContain("temp");
  } finally {
    storage.mockRestore();
    saveHotkeys(DEFAULT_HOTKEYS);
    deleteCollection("temp");
  }
});

it.each(["Enter", " ", "Tab"])("rejects unmodified %j without replacing the binding", async (key) => {
  const user = userEvent.setup();
  render(<App />);
  fireEvent.click(button("設定"));
  fireEvent.click(button("ホットキー"));
  const binding = button("録画を開始・停止 のキー Ctrl+Alt+R");
  await user.click(binding);
  if (key === "Tab") {
    await user.tab();
    expect(button("録画を開始・停止 をクリア")).toHaveFocus();
  } else {
    fireEvent.keyDown(binding, { key });
  }
  expect(screen.getByRole("alert")).toHaveTextContent(
    "Enter / Space / Tab は修飾キー（Ctrl / Alt / Meta）と組み合わせてください",
  );
  expect(binding).toHaveAccessibleName("録画を開始・停止 のキー Ctrl+Alt+R");
});

it("sanitizes reserved keys while preserving modified and cleared bindings", () => {
  saveHotkeys({ ...DEFAULT_HOTKEYS, undo: "Enter", redo: "Space", slide_1: "Tab",
    slide_2: "Shift+Tab", slide_3: "Alt+Space", slide_4: "Meta+Enter", slide_5: "" });
  expect(loadHotkeys()).toEqual({ ...DEFAULT_HOTKEYS, slide_3: "Alt+Space", slide_4: "Meta+Enter", slide_5: "" });
});

it("supports default history aliases and honors explicit bindings and cleared shortcuts", async () => {
  const original = slide().name;
  await state().renameSlide(slide().id, "Edited");
  render(<App />);
  const press = async (event: KeyboardEventInit) => {
    await act(async () => {
      fireEvent.keyDown(window, event);
      await flushWrites();
    });
  };
  const undo = { key: "z", metaKey: true };
  for (const redo of [{ ...undo, shiftKey: true }, { key: "y", ctrlKey: true }, { key: "y", metaKey: true }]) {
    await press(undo);
    expect(slide().name).toBe(original);
    await press(redo);
    expect(slide().name).toBe("Edited");
  }

  saveHotkeys({ ...DEFAULT_HOTKEYS, toggle_studio_mode: "Meta+Z" });
  await press(undo);
  expect(state().studioMode.enabled).toBe(true);
  expect(slide().name).toBe("Edited");
  saveHotkeys({ ...DEFAULT_HOTKEYS, undo: "", redo: "F8" });
  await press(undo);
  expect(slide().name).toBe("Edited");
  await act(async () => { await state().undo(); });
  await press({ key: "y", ctrlKey: true });
  expect(slide().name).toBe(original);
});

it("explains blocked history on air for buttons and keyboard shortcuts", async () => {
  await state().renameSlide(slide().id, "Live");
  await state().toggleRecording();
  render(<App />);
  expect(button("編集を元に戻す")).toBeDisabled();
  expect(button("編集を元に戻す")).toHaveAttribute("title", "録画・配信・リプレイ中は元に戻すを使えません");
  expect(button("編集をやり直す")).toHaveAttribute("title", "録画・配信・リプレイ中はやり直すを使えません");
  for (const shiftKey of [false, true]) {
    fireEvent.keyDown(window, { key: "z", metaKey: true, shiftKey });
    expect(screen.getByText("録画・配信・リプレイ中は元に戻す／やり直すを使えません")).toBeVisible();
    fireEvent.click(button("通知を閉じる"));
  }
  expect(slide().name).toBe("Live");
  await act(async () => { await state().toggleRecording(); });
  expect(button("編集を元に戻す")).toHaveAttribute("title", "元に戻す Ctrl+Z");
});

it("records, clears and resets hotkeys without firing actions in the modal or editable controls", async () => {
  render(<App />);
  fireEvent.click(button("設定"));
  fireEvent.click(button("ホットキー"));
  fireEvent.click(button("録画を開始・停止 のキー Ctrl+Alt+R"));
  fireEvent.keyDown(window, { key: "z", ctrlKey: true });
  expect(screen.getByRole("alert")).toHaveTextContent("使用中");
  fireEvent.keyDown(window, { key: "F8" });
  fireEvent.click(button("録画を開始・停止 をクリア"));
  expect(button("録画を開始・停止 のキー 未設定")).toBeEnabled();
  fireEvent.click(button("すべて初期化"));
  fireEvent.click(button("マイクのミュート切替 のキー Ctrl+Alt+U"));
  fireEvent.keyDown(window, { key: "F9" });
  fireEvent.click(button("設定を保存"));
  expect(loadHotkeys().toggle_mic_mute).toBe("F9");
  const muted = state().project.audio_sources[0]?.muted;
  fireEvent.click(button("スライド名を変更"));
  fireEvent.keyDown(screen.getByLabelText("スライド名"), { key: "F9" });
  expect(state().project.audio_sources[0]?.muted).toBe(muted);
  fireEvent.keyDown(window, { key: "F9" });
  expect(state().project.audio_sources[0]?.muted).toBe(!muted);
  fireEvent.keyDown(window, { key: "2", altKey: true });
  expect(slide().id).toBe(state().project.slides[1]?.id);
  await act(async () => { await flushWrites(); });
});

it("blocks on-air collection switches and restores unsaved edits from the switch toast", async () => {
  const json = (await state().exportJson())!;
  saveCollection("Show", json);
  duplicateCollection("Show");
  deleteCollection("Show");
  expect(listCollections()).toEqual(["Show のコピー"]);
  expect(loadCollection("Show のコピー")).toBe(json);
  const savedName = slide().name;
  await state().renameSlide(slide().id, "Unsaved");
  const previous = JSON.parse((await state().exportJson())!);
  await state().toggleRecording();
  render(<App />);
  fireEvent.click(button("コレクション"));
  expect(button("Show のコピー に切り替え")).toBeDisabled();
  await act(async () => { await state().toggleRecording(); });
  fireEvent.click(button("Show のコピー に切り替え"));
  await screen.findByText("「Show のコピー」に切り替えました");
  expect(screen.queryByRole("dialog")).toBeNull();
  expect(slide().name).toBe(savedName);
  fireEvent.click(button("元に戻す"));
  await waitFor(() => expect(slide().name).toBe("Unsaved"));
  expect(JSON.parse((await state().exportJson())!)).toEqual(previous);
});

it("keeps the current project when a recovery snapshot cannot be exported", async () => {
  saveCollection("Show", (await state().exportJson())!);
  await state().renameSlide(slide().id, "Unsaved");
  vi.spyOn(state().api, "exportProjectJson").mockRejectedValueOnce(new Error("offline"));
  render(<App />);
  fireEvent.click(button("コレクション"));
  fireEvent.click(button("Show に切り替え"));
  expect(await within(screen.getByRole("dialog")).findByRole("alert")).toHaveTextContent("切り替えを中止しました");
  expect(slide().name).toBe("Unsaved");
  expect(screen.queryByText("「Show」に切り替えました")).toBeNull();
});

it("undoes adding the first slide in an empty project", async () => {
  await state().importJson('{"slides":[]}');
  await state().addSlide();
  await state().undo();
  expect((await state().api.getProject()).slides).toEqual([]);
  expect(state().canRedo).toBe(true);
  await state().redo();
  expect((await state().api.getProject()).slides).toHaveLength(1);
});

it("routes keyboard history, recording, pause, studio and cut through the existing studio actions", async () => {
  render(<App />);
  const press = async (key: string, altKey = true, shiftKey = false) => {
    await act(async () => {
      fireEvent.keyDown(window, { ctrlKey: true, altKey, shiftKey, key });
      await flushWrites();
    });
  };
  expect(button("編集を元に戻す")).toBeDisabled();
  const before = state().project.slides.length;
  fireEvent.click(button("スライドを複製"));
  await press("z", false);
  expect(state().project.slides).toHaveLength(before);
  await press("z", false, true);
  expect(state().project.slides).toHaveLength(before + 1);
  await press("m");
  expect(state().studioMode.enabled).toBe(true);
  fireEvent.keyDown(window, { altKey: true, key: "1" });
  await press("Enter", false, true);
  expect(state().studioMode.programSlideId).toBe(slide().id);
  expect(state().studioMode.transitioning).toBe(false);
  await press("r");
  expect(state().output?.recording.live).toBe(true);
  await press("p");
  expect(state().output?.recordingPaused).toBe(true);
  await press("p");
  expect(state().output?.recordingPaused).toBe(false);
  await press("r");
  expect(state().output?.recording.live).toBe(false);
});

it("binds Quick Fade and applies the same swap preference and keyboard guards to studio takes", async () => {
  await state().toggleStudioMode();
  state().setSwapAfterTransition(true);
  render(<App />);
  const take = vi.spyOn(state().api, "transitionToProgram");
  expect(DEFAULT_HOTKEYS.studio_fade).toBe("");
  fireEvent.click(button("設定"));
  fireEvent.click(button("ホットキー"));
  fireEvent.click(button("クイックフェード のキー 未設定"));
  fireEvent.keyDown(window, { key: "F8" });
  fireEvent.click(button("設定を保存"));
  expect(loadHotkeys().studio_fade).toBe("F8");
  fireEvent.click(button("設定"));
  fireEvent.keyDown(window, { key: "F8" });
  fireEvent.click(button("設定を保存"));
  fireEvent.click(button("スライド名を変更"));
  fireEvent.keyDown(screen.getByLabelText("スライド名"), { key: "F8" });
  await act(async () => { await flushWrites(); });
  expect(take).not.toHaveBeenCalled();
  for (const event of [{ key: "F8" }, { key: "Enter", ctrlKey: true }, { key: "Enter", ctrlKey: true, shiftKey: true }]) {
    await act(async () => {
      fireEvent.keyDown(window, event);
      await flushWrites();
    });
  }
  expect(take.mock.calls).toEqual([
    [300, undefined, "fade", true],
    [undefined, undefined, undefined, true],
    [0, undefined, undefined, true],
  ]);
});
