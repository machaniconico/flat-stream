import { act, fireEvent, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, it, vi } from "vitest";
import { LayerPanel } from "../components/LayerPanel";
import { createBrowserApi } from "../lib/browserEngine";
import type { VideoCaptureTarget } from "../lib/types";
import { currentSlide, resetStudio, useStudio } from "../store/studio";

const editor: VideoCaptureTarget = {
  id: "editor", kind: "window", sourceSpec: "window-42", name: "  Code Editor  ", width: 1920, height: 1080,
};
const chat: VideoCaptureTarget = {
  id: "chat", kind: "window", sourceSpec: "window-51", name: "チャット",
};
const targets: VideoCaptureTarget[] = [
  editor,
  { id: "screen", kind: "screen", sourceSpec: "screen-0", name: "外部ディスプレイ" },
  chat,
  { id: "camera", kind: "camera", sourceSpec: "camera-0", name: "配信用カメラ" },
];

const state = useStudio.getState;
const layers = () => currentSlide(state())!.layers;
const dialog = () => within(screen.getByRole("dialog", { name: "ウィンドウを選択" }));
const search = () => dialog().getByRole("searchbox", { name: "ウィンドウを検索" });
const confirm = () => dialog().getByRole("button", { name: "追加" });

beforeEach(async () => {
  await resetStudio(createBrowserApi());
  vi.spyOn(state().api, "listVideoTargets").mockResolvedValue(targets);
});

async function openPicker() {
  const user = userEvent.setup();
  render(<LayerPanel />);
  const trigger = screen.getByRole("button", { name: "ウィンドウ" });
  await user.click(trigger);
  return { user, trigger };
}

it("開くと映像入力を検出し、ウィンドウのタイトルと利用可能な解像度を表示する", async () => {
  const refresh = vi.spyOn(state(), "refreshVideoTargets");
  const before = layers().length;
  await openPicker();
  expect(refresh).toHaveBeenCalledTimes(1);
  expect(layers()).toHaveLength(before);
  expect(search()).toHaveFocus();
  expect(confirm()).toBeDisabled();
  const list = within(dialog().getByRole("listbox", { name: "開いているウィンドウ" }));
  expect(list.getAllByRole("option")).toHaveLength(2);
  const option = list.getByRole("option", { name: /Code Editor/ });
  expect(within(option).getByTitle("Code Editor")).toHaveClass("truncate");
  expect(within(option).getByText("1920×1080")).toHaveClass("num");
  expect(list.getByRole("option", { name: "チャット" })).toBeVisible();
});

it("大文字小文字を区別せず検索し、一致する候補がなければ追加できない", async () => {
  const { user } = await openPicker();
  await user.click(dialog().getByRole("option", { name: "チャット" }));
  await user.type(search(), "eDItOr");
  expect(dialog().getAllByRole("option")).toHaveLength(1);
  expect(dialog().getByRole("option", { name: /Code Editor/ })).toBeVisible();
  expect(confirm()).toBeDisabled();
  await user.type(search(), "xxx");
  expect(dialog().queryByRole("option")).not.toBeInTheDocument();
  expect(dialog().getByRole("status")).toHaveTextContent("検索に一致するウィンドウがありません");
});

it("選んだウィンドウの名前、ソース ID、タイトルでレイヤーを追加する", async () => {
  const before = layers().length;
  const { user } = await openPicker();
  const option = dialog().getByRole("option", { name: /Code Editor/ });
  await user.click(option);
  expect(option).toHaveAttribute("aria-selected", "true");
  expect(option).toHaveClass("selected-row");
  expect(layers()).toHaveLength(before);
  await user.click(confirm());
  expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  expect(layers()).toHaveLength(before + 1);
  expect(layers().at(-1)).toMatchObject({
    name: "Code Editor",
    kind: { kind: "window", source_id: editor.sourceSpec, title: editor.name },
  });
});

it("ダブルクリックしたウィンドウを一度だけ追加する", async () => {
  const before = layers().length;
  const { user } = await openPicker();
  await user.dblClick(dialog().getByRole("option", { name: "チャット" }));
  expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  expect(layers()).toHaveLength(before + 1);
  expect(layers().at(-1)?.kind).toMatchObject({ kind: "window", source_id: chat.sourceSpec });
});

it("レイヤーの追加が完了するまで二重追加を防ぐ", async () => {
  const api = state().api;
  const persist = api.addLayer.bind(api);
  let finish!: () => void;
  const pending = new Promise<void>((resolve) => { finish = resolve; });
  const add = vi.spyOn(api, "addLayer").mockImplementation(async (slideId, layer) => {
    await pending;
    return persist(slideId, layer);
  });
  const { user } = await openPicker();
  const option = dialog().getByRole("option", { name: /Code Editor/ });
  await user.click(option);
  await user.click(confirm());
  expect(dialog().getByRole("button", { name: "追加中…" })).toBeDisabled();
  expect(dialog().getByRole("button", { name: "未指定のまま追加" })).toBeDisabled();
  await user.dblClick(option);
  expect(add).toHaveBeenCalledTimes(1);
  await act(() => finish());
  expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
});

it("検索欄から矢印キーで選択を移動し、Enter で追加する", async () => {
  const { user } = await openPicker();
  await user.keyboard("{ArrowDown}{ArrowDown}{ArrowUp}");
  expect(dialog().getByRole("listbox")).toHaveFocus();
  expect(dialog().getByRole("option", { selected: true })).toHaveTextContent("Code Editor");
  await user.keyboard("{Enter}");
  expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  expect(layers().at(-1)?.kind).toMatchObject({ kind: "window", source_id: editor.sourceSpec });
});

it("再検出中はボタンを無効にし、検出後は閉じたウィンドウを追加できない", async () => {
  const { user } = await openPicker();
  await user.click(dialog().getByRole("option", { name: /Code Editor/ }));
  let finish!: (targets: VideoCaptureTarget[]) => void;
  const detect = vi.mocked(state().api.listVideoTargets);
  detect.mockReturnValueOnce(new Promise((resolve) => { finish = resolve; }));
  await user.click(dialog().getByRole("button", { name: "再検出" }));
  expect(detect).toHaveBeenCalledTimes(2);
  expect(search()).toHaveFocus();
  expect(dialog().getByRole("button", { name: "検出中…" })).toBeDisabled();
  expect(dialog().getByRole("status")).toHaveTextContent("検出中");
  await act(() => finish([chat]));
  expect(dialog().getByRole("button", { name: "再検出" })).toBeEnabled();
  expect(dialog().queryByRole("option", { name: /Code Editor/ })).not.toBeInTheDocument();
  expect(confirm()).toBeDisabled();
});

it("ウィンドウが見つからなければ未指定のレイヤーを追加できる", async () => {
  vi.mocked(state().api.listVideoTargets).mockResolvedValue([]);
  const { user } = await openPicker();
  expect(dialog().getByRole("status")).toHaveTextContent("開いているウィンドウが見つかりません");
  expect(confirm()).toBeDisabled();
  await user.click(dialog().getByRole("button", { name: "未指定のまま追加" }));
  expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  expect(layers().at(-1)).toMatchObject({
    name: "ウィンドウ",
    kind: { kind: "window", source_id: "", title: "" },
  });
});

it.each([{ isComposing: true }, { keyCode: 229 }])(
  "IME 変換中の Escape (%j) では閉じず、通常の Escape で閉じる",
  async (imeEvent) => {
    const { user } = await openPicker();
    const input = search();
    expect(input).toHaveFocus();

    fireEvent.keyDown(input, { key: "Escape", ...imeEvent });
    expect(screen.getByRole("dialog", { name: "ウィンドウを選択" })).toBeVisible();
    expect(input).toHaveFocus();

    await user.keyboard("{Escape}");
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  },
);

it.each(["キャンセル", "Escape"])("%s でレイヤーを追加せず閉じ、開始ボタンにフォーカスを戻す", async (dismiss) => {
  const before = layers().length;
  const { user, trigger } = await openPicker();
  await user.click(dialog().getByRole("option", { name: /Code Editor/ }));
  if (dismiss === "Escape") await user.keyboard("{Escape}");
  else await user.click(dialog().getByRole("button", { name: dismiss }));
  expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  expect(trigger).toHaveFocus();
  expect(layers()).toHaveLength(before);
});
