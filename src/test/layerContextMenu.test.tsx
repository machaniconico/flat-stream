import { act, createEvent, fireEvent, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, it, vi } from "vitest";
import { LayerPanel } from "../components/LayerPanel";
import { createBrowserApi } from "../lib/browserEngine";
import { isPrivacyLayer, sortByZ } from "../lib/scene";
import { currentSlide, flushWrites, resetStudio, useStudio } from "../store/studio";

const state = useStudio.getState;
const layers = () => currentSlide(state())!.layers;
const row = (name: string) => screen.getByRole("button", { name });
const menu = () => screen.getByRole("menu");
const item = (name: string) => within(menu()).getByRole("menuitem", { name });
const openMenu = (name = "Camera") => fireEvent.contextMenu(row(name), { clientX: 80, clientY: 100 });
const expectClosed = () => expect(screen.queryByRole("menu")).not.toBeInTheDocument();

beforeEach(async () => {
  const api = createBrowserApi();
  await api.applyPreset("game_stream");
  await resetStudio(api);
});

it("行の右クリックで標準メニューを抑止し、選択したレイヤーのメニューを開く", () => {
  const { container } = render(<LayerPanel />);
  fireEvent.click(row("Game Screen"));
  const lockButton = screen.getByRole("button", { name: "Camera をロックする" });
  const event = createEvent.contextMenu(lockButton, { clientX: 80, clientY: 100 });
  fireEvent(lockButton, event);

  expect(event.defaultPrevented).toBe(true);
  expect(state().selectedLayerId).toBe("camera");
  expect(row("Camera")).toHaveAttribute("aria-pressed", "true");
  expect(row("Camera")).toHaveAttribute("aria-expanded", "true");
  expect(row("Game Screen")).toHaveAttribute("aria-pressed", "false");
  expect(menu()).toHaveAccessibleName("Camera");
  expect(within(menu()).getByTitle("Camera")).toHaveClass("truncate");
  expect(menu().parentElement).toBe(document.body);
  expect(container).not.toContainElement(menu());
  expect(menu()).toHaveStyle({ left: "80px", top: "100px" });
  expect(within(menu()).getAllByRole("separator")).toHaveLength(2);
  expect(within(menu()).getAllByRole("menuitem").map((button) => button.textContent)).toEqual([
    "非表示にする", "ロック", "前面へ移動", "背面へ移動", "複製", "削除",
  ]);
  expect(item("削除")).toHaveClass("text-rec");
  expect(item("非表示にする")).toHaveFocus();
});

it("右下にはみ出すメニューをビューポート内に収める", () => {
  vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockReturnValue(new DOMRect(0, 0, 192, 250));
  render(<LayerPanel />);
  fireEvent.contextMenu(row("Camera"), { clientX: window.innerWidth - 1, clientY: window.innerHeight - 1 });
  expect(menu()).toHaveStyle({
    left: `${window.innerWidth - 192 - 8}px`,
    top: `${window.innerHeight - 250 - 8}px`,
  });
  fireEvent.contextMenu(row("Camera"), { clientX: 0, clientY: 0 });
  expect(menu()).toHaveStyle({ left: "8px", top: "8px" });
});

it("カスタムメニュー内の右クリックで標準メニューを抑止する", () => {
  render(<LayerPanel />);
  openMenu();
  const target = item("複製");
  const event = createEvent.contextMenu(target);
  fireEvent(target, event);

  expect(event.defaultPrevented).toBe(true);
  expect(menu()).toHaveAccessibleName("Camera");
});

it("見出しや区切り線をクリックした後も矢印、Tab、Escape を使える", async () => {
  const user = userEvent.setup();
  render(<LayerPanel />);
  openMenu();

  await user.click(within(menu()).getByTitle("Camera"));
  expect(menu()).toHaveFocus();
  await user.keyboard("{ArrowDown}");
  expect(item("非表示にする")).toHaveFocus();

  await user.click(within(menu()).getAllByRole("separator")[0]!);
  expect(menu()).toHaveFocus();
  await user.tab();
  expectClosed();
  expect(row("Camera を非表示にする")).toHaveFocus();

  openMenu();
  await user.click(within(menu()).getByTitle("Camera"));
  await user.keyboard("{Escape}");
  expectClosed();
  expect(row("Camera")).toHaveFocus();
});

it.each([
  ["非表示にする", "表示する", "visible", false],
  ["ロック", "ロック解除", "locked", true],
] as const)("%s と %s を対象レイヤーに適用する", async (label, reverseLabel, field, value) => {
  render(<LayerPanel />);
  const camera = () => layers().find((layer) => layer.id === "camera")!;
  const initial = camera().transform[field];
  const other = layers().find((layer) => layer.id === "screen");

  openMenu();
  fireEvent.click(item(label));
  expectClosed();
  expect(camera().transform[field]).toBe(value);
  expect(row("Camera")).toHaveFocus();

  openMenu();
  fireEvent.click(item(reverseLabel));
  expectClosed();
  expect(camera().transform[field]).toBe(initial);
  expect(layers().find((layer) => layer.id === "screen")).toEqual(other);
  await act(flushWrites);
});

it("前面または背面へ 1 段階移動する", async () => {
  render(<LayerPanel />);
  const order = () => sortByZ(layers()).map((layer) => layer.id);
  const initial = order();

  openMenu();
  fireEvent.click(item("前面へ移動"));
  expectClosed();
  expect(order()).toEqual(["screen", "comment-pin", "camera", "topic-bar"]);

  openMenu();
  fireEvent.click(item("背面へ移動"));
  expectClosed();
  expect(order()).toEqual(initial);
  await act(flushWrites);
});

it("対象レイヤーを複製してからコピーだけを削除する", async () => {
  render(<LayerPanel />);
  openMenu();
  await act(async () => {
    fireEvent.click(item("複製"));
    await flushWrites();
  });
  expectClosed();
  expect(row("Camera のコピー")).toBeInTheDocument();
  const copy = layers().find((layer) => layer.name === "Camera のコピー")!;
  expect(copy.id).not.toBe("camera");

  openMenu(copy.name);
  await act(async () => {
    fireEvent.click(item("削除"));
    await flushWrites();
  });
  expectClosed();
  expect(screen.queryByRole("button", { name: copy.name })).not.toBeInTheDocument();
  expect(row("Camera")).toBeInTheDocument();
});

it.each([
  ["Camera", "Game Screen"],
  ["Game Screen", "Camera"],
])("%s の削除後に隣の行 %s にフォーカスを移す", async (name, adjacentName) => {
  const user = userEvent.setup();
  render(<LayerPanel />);
  openMenu(name);

  await user.keyboard("{End}{Enter}");
  expectClosed();
  expect(screen.queryByRole("button", { name })).not.toBeInTheDocument();
  expect(row(adjacentName)).toHaveFocus();
  await act(flushWrites);
});

it("最後のレイヤーを削除した後に最初の追加ボタンにフォーカスを移す", async () => {
  for (const layer of layers()) {
    if (layer.id !== "camera") await state().deleteLayer(layer.id);
  }
  const user = userEvent.setup();
  render(<LayerPanel />);
  openMenu();

  await user.click(item("削除"));
  expectClosed();
  expect(screen.queryByRole("list")).not.toBeInTheDocument();
  expect(row("画面")).toHaveFocus();
  await act(flushWrites);
});

it("目隠し、最前面、最背面の移動制限を表示し、無効な操作を実行しない", async () => {
  await state().addLayer("privacy");
  const privacy = layers().find(isPrivacyLayer)!;
  render(<LayerPanel />);
  const initial = sortByZ(layers()).map((layer) => layer.id);

  for (const [name, forwardDisabled, backwardDisabled] of [
    [privacy.name, true, true],
    ["Topic", true, false],
    ["Game Screen", false, true],
    ["Camera", false, false],
  ] as const) {
    openMenu(name);
    for (const [label, disabled] of [["前面へ移動", forwardDisabled], ["背面へ移動", backwardDisabled]] as const) {
      const button = item(label);
      if (disabled) {
        expect(button).toBeDisabled();
        fireEvent.click(button);
        expect(menu()).toBeInTheDocument();
      } else {
        expect(button).toBeEnabled();
      }
    }
  }
  expect(sortByZ(layers()).map((layer) => layer.id)).toEqual(initial);
});

it("別の行の右クリックで対象を切り替え、Escape でその行にフォーカスを戻す", async () => {
  const user = userEvent.setup();
  render(<LayerPanel />);
  openMenu();
  const deleteItem = item("削除");
  deleteItem.focus();

  openMenu("Game Screen");
  expect(screen.getAllByRole("menu")).toHaveLength(1);
  expect(menu()).toHaveAccessibleName("Game Screen");
  expect(state().selectedLayerId).toBe("screen");
  expect(row("Camera")).toHaveAttribute("aria-expanded", "false");
  expect(item("非表示にする")).toHaveFocus();
  await user.keyboard("{Escape}");

  expectClosed();
  expect(row("Game Screen")).toHaveFocus();
  expect(row("Game Screen")).toHaveAttribute("aria-expanded", "false");
});

it("メニュー内の pointerdown では維持し、外側では行にフォーカスを戻さず閉じる", async () => {
  const user = userEvent.setup();
  render(<LayerPanel />);
  openMenu();
  const restoreFocus = vi.spyOn(row("Camera"), "focus");
  fireEvent.pointerDown(item("複製"));
  expect(menu()).toBeInTheDocument();
  const outside = row("Game Screen");
  await user.click(outside);
  expectClosed();
  expect(restoreFocus).not.toHaveBeenCalled();
  expect(outside).toHaveFocus();
});

it.each(["resize", "blur", "scroll"])("%s でメニューを閉じ、行にフォーカスを戻す", (event) => {
  render(<LayerPanel />);
  openMenu();
  if (event === "scroll") {
    fireEvent.scroll(screen.getByRole("list").parentElement!);
  } else {
    fireEvent(window, new Event(event));
  }
  expectClosed();
  expect(row("Camera")).toHaveFocus();
});

it("メニュー外にフォーカスがある場合は resize でもそのままにする", () => {
  render(<LayerPanel />);
  openMenu();
  const outside = row("Game Screen");
  outside.focus();

  fireEvent(window, new Event("resize"));
  expectClosed();
  expect(outside).toHaveFocus();
});

it("対象レイヤーが外部で削除されたときに閉じる", async () => {
  render(<LayerPanel />);
  openMenu();
  await act(() => state().deleteLayer("camera"));
  expectClosed();
});

it("同じ ID のレイヤーを持つ別のスライドへ切り替えたときに閉じる", async () => {
  render(<LayerPanel />);
  openMenu();
  await act(() => state().selectSlide("game-focus"));
  expect(row("Camera")).toBeInTheDocument();
  expectClosed();
});

it("矢印で無効な項目を飛ばして循環し、Home と End で両端に移動する", async () => {
  const user = userEvent.setup();
  render(<LayerPanel />);
  openMenu("Topic");

  for (const [key, label] of [
    ["ArrowDown", "ロック"],
    ["ArrowDown", "背面へ移動"],
    ["ArrowUp", "ロック"],
    ["End", "削除"],
    ["ArrowDown", "非表示にする"],
    ["ArrowUp", "削除"],
    ["Home", "非表示にする"],
  ] as const) {
    await user.keyboard(`{${key}}`);
    expect(item(label)).toHaveFocus();
  }
  await user.keyboard("{Enter}");
  expectClosed();
  expect(layers().find((layer) => layer.id === "topic-bar")?.transform.visible).toBe(false);
  await act(flushWrites);
});

it("Shift+F10 で開き、Tab で閉じて行の次のボタンへ進む", async () => {
  const user = userEvent.setup();
  render(<LayerPanel />);
  row("Camera").focus();
  await user.keyboard("{Shift>}{F10}{/Shift}");
  expect(menu()).toHaveAccessibleName("Camera");
  expect(item("非表示にする")).toHaveFocus();

  await user.tab();
  expectClosed();
  expect(screen.getByRole("button", { name: "Camera を非表示にする" })).toHaveFocus();
});
