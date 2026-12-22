// F3 Companion Deck デスクトップ設定 UI の独立受け入れテスト(SPEC §8.7 種別 D)。
import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";
import App from "../App";
import { createBrowserApi } from "../lib/browserEngine";
import { resetStudio } from "../store/studio";

interface DeckStatus {
  running: boolean;
  port: number | null;
  address: string | null;
  allowLan: boolean;
  allowOutputControl: boolean;
  clientActive: boolean;
  revision: number;
  lastRecordingPath: string | null;
  lastError: string | null;
}

const TOKEN = "A1b2C3d4E5f6G7h8I9j0K1l2M3n4O5p6Q7r8S9t0-_x";
const PORT_KEY = "flat-stream.companionDeck.port";
const LAN_WARNING =
  "通信は暗号化されません。同じネットワークにいる人に操作を乗っ取られる可能性があります。自宅など信頼できるネットワークでのみ使ってください。";
const QR_WARNING = "QR コードにはトークンが含まれます。配信画面に映さないでください。";
const QR_NAME = "スマホ接続用 QR コード";

const stopped: DeckStatus = {
  running: false,
  port: null,
  address: null,
  allowLan: false,
  allowOutputControl: false,
  clientActive: false,
  revision: 0,
  lastRecordingPath: null,
  lastError: null,
};

function deckApi() {
  let current: DeckStatus = stopped;
  const urlOf = () => `http://${current.address}/#token=${TOKEN}`;
  const start = vi.fn(async (port: number, allowLan: boolean, allowOutputControl: boolean): Promise<DeckStatus> => {
    current = {
      ...stopped,
      running: true,
      port,
      address: `${allowLan ? "192.168.1.20" : "127.0.0.1"}:${port}`,
      allowLan,
      allowOutputControl,
    };
    return current;
  });
  const stop = vi.fn(async (): Promise<DeckStatus> => {
    current = stopped;
    return current;
  });
  const status = vi.fn(async (): Promise<DeckStatus> => current);
  const rotate = vi.fn(async (): Promise<DeckStatus> => current);
  const access = vi.fn(async (): Promise<{ url: string }> => ({ url: urlOf() }));
  const api = {
    ...createBrowserApi(),
    backend: "tauri" as const,
    startCompanionDeck: start,
    stopCompanionDeck: stop,
    getCompanionDeckStatus: status,
    rotateCompanionDeckToken: rotate,
    getCompanionDeckAccess: access,
  };
  return {
    api,
    start,
    stop,
    status,
    rotate,
    access,
    urlOf,
    set(patch: Partial<DeckStatus>) {
      current = { ...current, ...patch };
    },
  };
}

async function openSettings(api: Parameters<typeof resetStudio>[0]) {
  await resetStudio(api);
  const user = userEvent.setup();
  const view = render(<App />);
  await screen.findByRole("button", { name: "ゲーム配信" });
  await user.click(screen.getByRole("button", { name: "設定" }));
  const dialog = within(screen.getByRole("dialog", { name: "設定" }));
  return { user, view, dialog };
}

async function openDeck(api: Parameters<typeof resetStudio>[0]) {
  const opened = await openSettings(api);
  await opened.user.click(opened.dialog.getByRole("button", { name: "スマホ操作" }));
  await opened.dialog.findByRole("region", { name: "スマホ操作" });
  return opened;
}

const section = () => screen.getByRole("region", { name: "スマホ操作" });
const inSection = () => within(section());
const portInput = () => inSection().getByLabelText(/ポート/, { selector: "input" }) as HTMLInputElement;
const lanSwitch = () => inSection().getByRole("switch", { name: /同じネットワークに公開/ });
const outputSwitch = () => inSection().getByRole("switch", { name: /録画・配信の操作を許可/ });
const startButton = () => inSection().getByRole("button", { name: /起動|開始/ });
const stopButton = () => inSection().getByRole("button", { name: /停止/ });
const qrButton = () => inSection().getByRole("button", { name: /QR/ });
const qrImage = () => screen.queryByRole("img", { name: QR_NAME });
const copyButton = () => inSection().getByRole("button", { name: /コピー/ });
const regenerateButton = () => inSection().getByRole("button", { name: /再生成/ });
const isDisabled = (element: Element) =>
  element.matches(":disabled") || element.getAttribute("aria-disabled") === "true";
const bodyText = () => document.body.textContent ?? "";
const squash = (text: string) => text.replace(/\s+/g, "");
const sleep = (ms: number) => act(() => new Promise<void>((resolve) => setTimeout(resolve, ms)));

async function startDeck(user: ReturnType<typeof userEvent.setup>, lan = false) {
  if (lan) await user.click(lanSwitch());
  await user.click(startButton());
  await waitFor(() => expect(inSection().getByRole("status").textContent).toContain("待受中"));
}

/** 再生成の確認を window.confirm と画面内確認のどちらでも操作する。 */
async function regenerate(user: ReturnType<typeof userEvent.setup>, accept: boolean) {
  const confirm = vi.spyOn(window, "confirm").mockReturnValue(accept);
  const before = new Set(screen.queryAllByRole("button"));
  const trigger = regenerateButton();
  await user.click(trigger);
  if (confirm.mock.calls.length > 0) {
    expect(String(confirm.mock.calls[0]![0])).toContain("接続中のスマホは切断されます");
    confirm.mockRestore();
    return;
  }
  confirm.mockRestore();
  await waitFor(() => expect(bodyText()).toContain("接続中のスマホは切断されます"));
  const added = screen.queryAllByRole("button").filter((button) => !before.has(button));
  if (accept) {
    const ok = added.find((button) => !/キャンセル/.test(button.textContent ?? "")) ?? trigger;
    await user.dblClick(ok);
  } else {
    await user.click(screen.getByRole("button", { name: "キャンセル" }));
  }
}

function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((done) => {
    resolve = done;
  });
  return { promise, resolve };
}

beforeEach(() => {
  localStorage.clear();
  sessionStorage.clear();
});

describe("F3 Companion Deck 設定", () => {
  it("既定値は LAN 公開と出力操作がオフ", async () => {
    const deck = deckApi();
    const { user } = await openDeck(deck.api);
    expect(portInput().value).toBe("4466");
    expect(lanSwitch()).not.toBeChecked();
    expect(outputSwitch()).not.toBeChecked();
    expect(inSection().getByRole("status")).toHaveTextContent("停止中");
    expect(inSection().getByRole("status")).toHaveAttribute("aria-atomic", "true");
    await user.click(startButton());
    await waitFor(() => expect(deck.start).toHaveBeenCalledTimes(1));
    expect(deck.start).toHaveBeenCalledWith(4466, false, false);
    await waitFor(() => expect(inSection().getByRole("status")).toHaveTextContent("待受中"));
    deck.set({ clientActive: true });
    await waitFor(() => expect(inSection().getByRole("status")).toHaveTextContent("スマホ接続中"), { timeout: 3000 });
  });

  it("不正なポートでは起動できない", async () => {
    const deck = deckApi();
    const { user } = await openDeck(deck.api);
    for (const value of ["", "1023", "65536", "4466.5", "0", "-1"]) {
      fireEvent.change(portInput(), { target: { value } });
      await user.click(startButton());
      expect(deck.start, `"${value}"`).not.toHaveBeenCalled();
    }
    for (const value of [1024, 65535]) {
      fireEvent.change(portInput(), { target: { value: String(value) } });
      await user.click(startButton());
      await waitFor(() => expect(deck.start).toHaveBeenLastCalledWith(value, false, false));
      await waitFor(() => expect(inSection().getByRole("status")).toHaveTextContent("待受中"));
      await user.click(stopButton());
      await waitFor(() => expect(inSection().getByRole("status")).toHaveTextContent("停止中"));
    }
    expect(deck.start).toHaveBeenCalledTimes(2);
  });

  it("LAN 公開時に注意書きを表示する", async () => {
    const deck = deckApi();
    const { user } = await openDeck(deck.api);
    const warned = () => squash(section().textContent ?? "").includes(squash(LAN_WARNING));
    expect(warned()).toBe(false);
    await user.click(lanSwitch());
    expect(lanSwitch()).toBeChecked();
    expect(warned()).toBe(true);
    await user.click(lanSwitch());
    expect(warned()).toBe(false);
    await startDeck(user, true);
    expect(warned()).toBe(true);
  });

  it("稼働中は設定を変更できない", async () => {
    const deck = deckApi();
    const { user } = await openDeck(deck.api);
    expect(section()).not.toHaveTextContent("変更するには停止してください");
    await startDeck(user);
    expect(isDisabled(portInput())).toBe(true);
    expect(isDisabled(lanSwitch())).toBe(true);
    expect(isDisabled(outputSwitch())).toBe(true);
    expect(section()).toHaveTextContent("変更するには停止してください");
    await user.click(stopButton());
    await waitFor(() => expect(isDisabled(portInput())).toBe(false));
    expect(isDisabled(lanSwitch())).toBe(false);
    expect(isDisabled(outputSwitch())).toBe(false);
    expect(deck.stop).toHaveBeenCalledTimes(1);

    const pending = deferred<DeckStatus>();
    deck.start.mockImplementationOnce(() => pending.promise);
    const button = startButton();
    await user.click(button);
    expect(isDisabled(button)).toBe(true);
    await user.click(button);
    expect(deck.start).toHaveBeenCalledTimes(2);
    await act(async () => pending.resolve(stopped));
  });

  it("ポートだけを localStorage に保存する", async () => {
    const deck = deckApi();
    const { user } = await openDeck(deck.api);
    const snapshot = () =>
      new Map(Array.from({ length: localStorage.length }, (_, i) => [localStorage.key(i)!, localStorage.getItem(localStorage.key(i)!)!]));
    const before = snapshot();
    fireEvent.change(portInput(), { target: { value: "5000" } });
    await user.click(outputSwitch());
    await startDeck(user, true);
    await user.click(qrButton());
    await waitFor(() => expect(qrImage()).toBeInTheDocument());
    await user.click(copyButton());
    const after = snapshot();
    const changed = [...after].filter(([key, value]) => before.get(key) !== value).map(([key]) => key);
    expect(changed.filter((key) => key !== PORT_KEY)).toEqual([]);
    expect(after.get(PORT_KEY)).toContain("5000");
    const companionKeys = [...after.keys()].filter((key) => /companion|deck/i.test(key));
    expect(companionKeys).toEqual([PORT_KEY]);
    expect(JSON.stringify([...after])).not.toContain(TOKEN);
    expect(JSON.stringify({ ...sessionStorage })).not.toContain(TOKEN);
    expect(sessionStorage.length).toBe(0);
    expect(document.cookie).not.toContain(TOKEN);
  });

  it("アクセス情報は明示操作まで取得しない", async () => {
    const deck = deckApi();
    const { user } = await openDeck(deck.api);
    await startDeck(user, true);
    await sleep(2200);
    expect(deck.status).toHaveBeenCalled();
    expect(deck.access).not.toHaveBeenCalled();
    await user.click(qrButton());
    await waitFor(() => expect(deck.access).toHaveBeenCalledTimes(1));
  });

  it("QR は既定で非表示で表示中も DOM にトークンを出さない", async () => {
    const deck = deckApi();
    const { user } = await openDeck(deck.api);
    await startDeck(user, true);
    expect(qrImage()).not.toBeInTheDocument();
    expect(qrButton()).toHaveAttribute("aria-expanded", "false");
    expect(qrButton()).toHaveAttribute("aria-controls");
    await user.click(qrButton());
    await waitFor(() => expect(qrImage()).toBeInTheDocument());
    const button = qrButton();
    expect(button).toHaveAttribute("aria-expanded", "true");
    const controlled = document.getElementById(button.getAttribute("aria-controls")!);
    expect(controlled).not.toBeNull();
    expect(controlled!.contains(qrImage())).toBe(true);
    expect(qrImage()!.tagName.toLowerCase()).toBe("svg");
    expect(qrImage()!.querySelector("path")?.getAttribute("d")?.length ?? 0).toBeGreaterThan(100);
    expect(squash(bodyText())).toContain(squash(QR_WARNING));
    expect(section()).toHaveTextContent("192.168.1.20:4466");

    const exposed = [bodyText()];
    for (const element of document.querySelectorAll("*")) {
      for (const attribute of element.attributes) exposed.push(attribute.value);
      if (element instanceof HTMLInputElement) exposed.push(element.value);
    }
    const all = exposed.join("\n");
    expect(all).not.toContain(TOKEN);
    expect(all).not.toContain(deck.urlOf());
    expect(all).not.toContain("#token=");

    await user.click(qrButton());
    expect(qrImage()).not.toBeInTheDocument();
    expect(qrButton()).toHaveAttribute("aria-expanded", "false");
  });

  it("loopback では QR を出さず案内を表示する", async () => {
    const deck = deckApi();
    const { user } = await openDeck(deck.api);
    await startDeck(user);
    expect(section()).toHaveTextContent("この PC のブラウザーからのみ開けます");
    const button = inSection().queryByRole("button", { name: /QR/ });
    if (button) await user.click(button);
    await sleep(50);
    expect(qrImage()).not.toBeInTheDocument();
  });

  it("停止・再生成・unmount で QR を破棄する", async () => {
    const deck = deckApi();
    const { user, view, dialog } = await openDeck(deck.api);
    const show = async () => {
      await user.click(qrButton());
      await waitFor(() => expect(qrImage()).toBeInTheDocument());
    };
    const switchTab = async () => {
      await user.click(dialog.getByRole("button", { name: "外部連携" }));
      expect(qrImage()).not.toBeInTheDocument();
      await user.click(dialog.getByRole("button", { name: "スマホ操作" }));
      await dialog.findByRole("region", { name: "スマホ操作" });
    };

    await startDeck(user, true);
    await show();
    await user.click(stopButton());
    await waitFor(() => expect(qrImage()).not.toBeInTheDocument());

    await waitFor(() => expect(isDisabled(startButton())).toBe(false));
    await user.click(startButton());
    await waitFor(() => expect(inSection().getByRole("status")).toHaveTextContent("待受中"));
    await show();
    await regenerate(user, true);
    await waitFor(() => expect(qrImage()).not.toBeInTheDocument());

    await show();
    await switchTab();
    expect(qrImage()).not.toBeInTheDocument();
    await waitFor(() => expect(qrButton()).toHaveAttribute("aria-expanded", "false"));

    // 破棄後に届いた古い応答は表示しない。
    const lateTab = deferred<{ url: string }>();
    deck.access.mockImplementationOnce(() => lateTab.promise);
    await user.click(qrButton());
    await switchTab();
    await act(async () => lateTab.resolve({ url: deck.urlOf() }));
    expect(qrImage()).not.toBeInTheDocument();

    const lateRotate = deferred<{ url: string }>();
    deck.access.mockImplementationOnce(() => lateRotate.promise);
    await user.click(qrButton());
    await regenerate(user, true);
    await act(async () => lateRotate.resolve({ url: deck.urlOf() }));
    await sleep(50);
    expect(qrImage()).not.toBeInTheDocument();

    const lateStop = deferred<{ url: string }>();
    deck.access.mockImplementationOnce(() => lateStop.promise);
    if (qrButton().getAttribute("aria-expanded") === "true") await user.click(qrButton());
    const url = deck.urlOf();
    await user.click(qrButton());
    await user.click(stopButton());
    await waitFor(() => expect(inSection().getByRole("status")).toHaveTextContent("停止中"));
    await act(async () => lateStop.resolve({ url }));
    expect(qrImage()).not.toBeInTheDocument();

    await waitFor(() => expect(isDisabled(startButton())).toBe(false));
    await user.click(startButton());
    await waitFor(() => expect(inSection().getByRole("status")).toHaveTextContent("待受中"));
    expect(qrImage()).not.toBeInTheDocument();
    await show();
    view.unmount();
    expect(qrImage()).not.toBeInTheDocument();
    expect(document.body.innerHTML).not.toContain(TOKEN);
  });

  it("トークン再生成は確認後に一度だけ実行する", async () => {
    const deck = deckApi();
    const { user } = await openDeck(deck.api);
    await startDeck(user, true);
    await regenerate(user, false);
    await sleep(50);
    expect(deck.rotate).not.toHaveBeenCalled();
    await regenerate(user, true);
    await waitFor(() => expect(deck.rotate).toHaveBeenCalledTimes(1));
    await sleep(50);
    expect(deck.rotate).toHaveBeenCalledTimes(1);
  });

  it("URL コピーの成功と失敗を通知する", async () => {
    const deck = deckApi();
    const { user } = await openDeck(deck.api);
    await startDeck(user, true);
    const write = vi.spyOn(navigator.clipboard, "writeText").mockResolvedValue(undefined);
    await user.click(copyButton());
    await waitFor(() => expect(write).toHaveBeenCalledWith(deck.urlOf()));
    expect(deck.access).toHaveBeenCalledTimes(1);
    await waitFor(() => expect(bodyText()).toMatch(/コピーしました/));
    expect(bodyText()).not.toContain(TOKEN);

    write.mockRejectedValue(new Error(`denied ${deck.urlOf()}`));
    await user.click(copyButton());
    await waitFor(() => expect(bodyText()).toMatch(/コピー(でき(ません|なかった)|に失敗)/));
    expect(write).toHaveBeenCalledTimes(2);
    expect(bodyText()).not.toContain(TOKEN);
    expect(document.body.innerHTML).not.toContain(TOKEN);
  });

  it("秘密を含むエラーを固定文言に置き換える", async () => {
    const deck = deckApi();
    const canary = `CANARY-SECRET http://192.168.1.20:4466/#token=${TOKEN}`;
    const { user } = await openDeck(deck.api);
    const assertHidden = async () => {
      const alert = await inSection().findByRole("alert");
      expect(alert.textContent?.trim()).toBeTruthy();
      expect(document.body.innerHTML).not.toContain("CANARY");
      expect(document.body.innerHTML).not.toContain(TOKEN);
    };
    deck.start.mockRejectedValueOnce(new Error(canary));
    await user.click(startButton());
    await assertHidden();

    deck.start.mockRejectedValueOnce(canary);
    await user.click(startButton());
    await assertHidden();

    await waitFor(() => expect(isDisabled(startButton())).toBe(false));
    await startDeck(user, true);
    deck.access.mockRejectedValueOnce(canary);
    await user.click(qrButton());
    await assertHidden();
    expect(qrImage()).not.toBeInTheDocument();

    deck.stop.mockRejectedValueOnce(canary);
    await user.click(stopButton());
    await assertHidden();
  });

  it("非対応環境では利用不可を案内する", async () => {
    await openDeck(createBrowserApi());
    expect(section()).toHaveTextContent("デスクトップ版でのみ利用できます");
    expect(inSection().queryByRole("button", { name: /起動|開始|停止|QR|コピー|再生成/ })).not.toBeInTheDocument();
    expect(inSection().queryByRole("switch")).not.toBeInTheDocument();
  });
});
