import { cleanup, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { StatusBar } from "../components/StatusBar";
import { StreamModal } from "../components/Modals";
import { TopBar } from "../components/TopBar";
import { createBrowserApi } from "../lib/browserEngine";
import { serializeProject } from "../lib/projectJson";
import type { StudioApi } from "../lib/studioApi";
import type {
  OutputStatus,
  StreamPlatform,
  StreamTarget,
  StreamTargetRequest,
} from "../lib/types";
import { resetStudio, useStudio } from "../store/studio";

const state = () => useStudio.getState();

let api: StudioApi;

beforeEach(async () => {
  localStorage.clear();
  sessionStorage.clear();
  api = createBrowserApi();
  await resetStudio(api);
});

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

// ---------------------------------------------------------------------------
// ヘルパー
// ---------------------------------------------------------------------------

function def(n: number, patch: Partial<StreamTarget> = {}): StreamTarget {
  return {
    id: `t${n}`,
    platform: "custom",
    name: `Target ${n}`,
    url_base: "rtmp://127.0.0.1/live",
    orientation: "landscape",
    enabled: true,
    ...patch,
  };
}

function request(n: number, patch: Partial<StreamTargetRequest> = {}): StreamTargetRequest {
  return {
    id: `t${n}`,
    platform: "custom",
    name: `Target ${n}`,
    orientation: "landscape",
    enabled: true,
    url_base: "rtmp://127.0.0.1/live",
    stream_key: `KEY_t${n}`,
    ...patch,
  };
}

/** 定義を保存し、その一覧をモーダルが同時配信モードで開くようにする */
async function seed(targets: StreamTarget[], secrets: Record<string, string> = {}) {
  expect(await state().saveStreamTargets(targets)).toBeNull();
  for (const [id, key] of Object.entries(secrets)) state().setStreamSecret(id, key);
}

function openModal() {
  const user = userEvent.setup();
  const onClose = vi.fn();
  render(<StreamModal onClose={onClose} />);
  return { user, onClose };
}

const targetList = () => screen.getByRole("list", { name: "配信ターゲット" });
const rowOf = (n: number) => within(targetList()).getByRole("group", { name: `ターゲット ${n}` });
const startButton = () => screen.getByRole("button", { name: "同時配信を開始する" });
const keyField = (row: HTMLElement) => within(row).getByLabelText(/^ストリームキー/) as HTMLInputElement;
const urlField = (row: HTMLElement) => within(row).getByLabelText("サーバー URL") as HTMLInputElement;
const nameField = (row: HTMLElement) => within(row).getByLabelText("名前") as HTMLInputElement;
const bitrateField = (row: HTMLElement) => within(row).getByLabelText(/^映像ビットレート/) as HTMLInputElement;
const platformField = (row: HTMLElement) => within(row).getByLabelText("プラットフォーム") as HTMLSelectElement;
const enabledField = (row: HTMLElement) => within(row).getByRole("checkbox", { name: "有効" }) as HTMLInputElement;

/** 選択肢は select の option か radio のどちらでもよい */
function orientationChoice(row: HTMLElement, label: RegExp): HTMLElement {
  return (
    within(row).queryByRole("option", { name: label }) ??
    within(row).queryByRole("radio", { name: label }) ??
    within(row).getByRole("button", { name: label })
  );
}

function isPortraitSelected(row: HTMLElement): boolean {
  const combo = within(row).queryByRole("combobox", { name: "向き" });
  if (combo) return (combo as HTMLSelectElement).value === "portrait";
  const radio = within(row).getByRole("radio", { name: /縦/ });
  return (radio as HTMLInputElement).checked || radio.getAttribute("aria-checked") === "true";
}

function modeControl(name: "単一配信" | "同時配信"): HTMLElement {
  return (
    screen.queryByRole("radio", { name }) ??
    screen.queryByRole("tab", { name }) ??
    screen.getByRole("button", { name })
  );
}

async function selectPlatform(user: ReturnType<typeof userEvent.setup>, row: HTMLElement, id: StreamPlatform) {
  await user.selectOptions(platformField(row), id);
}

async function pollTwice() {
  await state().pollOutput();
  await state().pollOutput();
}

function storedText(): string {
  const parts: string[] = [];
  for (const storage of [localStorage, sessionStorage]) {
    for (let i = 0; i < storage.length; i += 1) {
      const key = storage.key(i)!;
      parts.push(key, storage.getItem(key) ?? "");
    }
  }
  return parts.join("\n");
}

async function tabTo(user: ReturnType<typeof userEvent.setup>, element: HTMLElement, max = 120) {
  for (let i = 0; i < max; i += 1) {
    if (document.activeElement === element) return;
    await user.tab();
  }
  throw new Error("キーボードの Tab だけでは要素に到達できません");
}

// ---------------------------------------------------------------------------
// StreamModal
// ---------------------------------------------------------------------------

describe("A1 同時配信 UI", () => {
  it("単一配信モードは既存のフォームと送信経路を維持する", async () => {
    const startSingle = vi.spyOn(api, "startStreaming");
    const startMulti = vi.spyOn(api, "startMultiStream");
    const { user } = openModal();

    // 既定は単一配信。既存のフォーム要素が揃っている
    expect(document.querySelector("#stream-server")).not.toBeNull();
    expect(document.querySelector("#stream-key")).not.toBeNull();
    expect(document.querySelector("#stream-bitrate")).not.toBeNull();
    expect(document.querySelector("#stream-fps")).not.toBeNull();
    expect(screen.queryByRole("list", { name: "配信ターゲット" })).toBeNull();
    expect(screen.getByRole("button", { name: "配信を開始する" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "やめる" })).toBeInTheDocument();

    const server = document.querySelector<HTMLInputElement>("#stream-server")!;
    const key = document.querySelector<HTMLInputElement>("#stream-key")!;
    await user.clear(server);
    await user.type(server, "rtmp://127.0.0.1/live");
    await user.clear(key);
    await user.type(key, "singlekey");
    await user.click(screen.getByRole("button", { name: "配信を開始する" }));

    await waitFor(() => expect(startSingle).toHaveBeenCalled());
    const url = startSingle.mock.calls[0]![0] as string;
    expect(url.startsWith("rtmp://127.0.0.1/live")).toBe(true);
    expect(startMulti).not.toHaveBeenCalled();
    await state().stopStreaming();
  });

  it("同時配信モードでプリセットを選ぶと URL と向きが既定値になる", async () => {
    await seed([def(1)]);
    const { user } = openModal();
    const row = rowOf(1);
    expect(platformField(row).options).toHaveLength(11);

    await selectPlatform(user, row, "youtube_shorts");
    expect(urlField(row).value).toBe("rtmp://a.rtmp.youtube.com/live2");
    expect(isPortraitSelected(row)).toBe(true);

    await selectPlatform(user, row, "twitch");
    expect(urlField(row).value).toBe("rtmp://live.twitch.tv/app");
    expect(isPortraitSelected(row)).toBe(false);

    // URL が空のプリセットは空欄
    await selectPlatform(user, row, "tiktok");
    expect(urlField(row).value).toBe("");
    expect(isPortraitSelected(row)).toBe(true);
  });

  it("ターゲットを 4 件まで追加でき、4 件で追加ボタンが無効になる", async () => {
    await seed([def(1)]);
    const { user } = openModal();
    const add = () => screen.getByRole("button", { name: "ターゲットを追加" });

    for (let expected = 2; expected <= 4; expected += 1) {
      expect(add()).toBeEnabled();
      await user.click(add());
      await waitFor(() => expect(within(targetList()).getAllByRole("group")).toHaveLength(expected));
    }
    expect(add()).toBeDisabled();
    expect(screen.getByText("同時配信は最大 4 件までです")).toBeInTheDocument();
  });

  it("ターゲットを削除すると一覧とキーの記憶から消える", async () => {
    await seed([def(1), def(2)], { t1: "SECRET_ONE", t2: "SECRET_TWO" });
    const { user } = openModal();
    expect(within(targetList()).getAllByRole("group")).toHaveLength(2);

    await user.click(screen.getByRole("button", { name: "Target 1 を削除" }));
    await waitFor(() => expect(within(targetList()).getAllByRole("group")).toHaveLength(1));
    expect(screen.queryByRole("button", { name: "Target 1 を削除" })).toBeNull();
    expect(screen.getByRole("button", { name: "Target 2 を削除" })).toBeInTheDocument();
    expect(state().streamSecrets).not.toHaveProperty("t1");
    expect(state().streamSecrets.t2).toBe("SECRET_TWO");
    expect(JSON.stringify(state().streamSecrets)).not.toContain("SECRET_ONE");
  });

  it("向きはプリセットが許可する選択肢だけ選べる", async () => {
    await seed([def(1)]);
    const { user } = openModal();
    const row = rowOf(1);

    await selectPlatform(user, row, "twitch");
    expect(orientationChoice(row, /縦/)).toBeDisabled();
    expect(orientationChoice(row, /横/)).toBeEnabled();

    await selectPlatform(user, row, "youtube_shorts");
    expect(orientationChoice(row, /横/)).toBeDisabled();
    expect(orientationChoice(row, /縦/)).toBeEnabled();

    await selectPlatform(user, row, "twitcasting");
    expect(orientationChoice(row, /縦/)).toBeEnabled();
    expect(orientationChoice(row, /横/)).toBeEnabled();
  });

  it("ストリームキー欄は password で、表示切替ができる", async () => {
    await seed([def(1, { platform: "youtube", url_base: "rtmp://a.rtmp.youtube.com/live2" })]);
    const { user } = openModal();
    const row = rowOf(1);
    const field = keyField(row);

    expect(field.type).toBe("password");
    expect(field).toHaveAttribute("autocomplete", "off");
    await user.type(field, "PASSWORD_FIELD_KEY");
    expect(state().streamSecrets.t1).toBe("PASSWORD_FIELD_KEY");

    await user.click(within(row).getByRole("button", { name: "キーを表示" }));
    expect(keyField(row).type).toBe("text");
    expect(within(row).queryByRole("button", { name: "キーを表示" })).toBeNull();

    await user.click(within(row).getByRole("button", { name: "キーを隠す" }));
    expect(keyField(row).type).toBe("password");
    expect(within(row).getByRole("button", { name: "キーを表示" })).toBeInTheDocument();

    // キーの値を title / aria-label / ツールチップ系の属性に出さない
    for (const element of Array.from(document.querySelectorAll("[title],[aria-label],[aria-description],[data-key]"))) {
      for (const attribute of ["title", "aria-label", "aria-description", "data-key"]) {
        expect(element.getAttribute(attribute) ?? "").not.toContain("PASSWORD_FIELD_KEY");
      }
    }
  });

  it("キー未入力の有効ターゲットがあると開始せずエラーを表示する", async () => {
    await seed([def(1, { platform: "youtube", url_base: "rtmp://a.rtmp.youtube.com/live2" })]);
    const startMulti = vi.spyOn(api, "startMultiStream");
    const { user } = openModal();

    await user.click(startButton());
    const alert = await screen.findByRole("alert");
    expect(alert).toHaveTextContent("ストリームキーを入力してください");
    expect(startMulti).not.toHaveBeenCalled();
    expect((await api.getOutputStats()).streamTargets ?? []).toEqual([]);
  });

  it("同時配信を開始すると startMultiStream に鍵付きリクエストが渡る", async () => {
    await seed(
      [
        def(1, { platform: "youtube_shorts", orientation: "portrait", url_base: "rtmp://a.rtmp.youtube.com/live2" }),
        def(2, { enabled: false }),
      ],
      { t1: "REQUEST_KEY_1", t2: "REQUEST_KEY_2" },
    );
    const startMulti = vi.spyOn(api, "startMultiStream");
    // 実 URL を指すと接続を試みるため、ローカル宛てに差し替えて開始する
    const { user } = openModal();
    const row = rowOf(1);
    await user.clear(urlField(row));
    await user.type(urlField(row), "rtmp://127.0.0.1/live");
    await user.type(bitrateField(row), "2500");
    expect(enabledField(rowOf(2)).checked).toBe(false);

    await user.click(startButton());
    await waitFor(() => expect(startMulti).toHaveBeenCalledTimes(1));

    const sent = startMulti.mock.calls[0]![0];
    expect(sent).toHaveLength(2);
    expect(sent[0]).toMatchObject({
      id: "t1",
      platform: "youtube_shorts",
      orientation: "portrait",
      enabled: true,
      url_base: "rtmp://127.0.0.1/live",
      stream_key: "REQUEST_KEY_1",
      video_bitrate_kbps: 2500,
    });
    expect(sent[1]).toMatchObject({ id: "t2", enabled: false });
    await state().stopStreaming();
  });

  it("開始後もプロジェクト JSON と localStorage にキーが残らない", async () => {
    await seed([def(1), def(2, { orientation: "portrait" })], { t1: "LEAK_CHECK_ONE", t2: "LEAK_CHECK_TWO" });
    const { user } = openModal();
    await user.click(startButton());
    await waitFor(() => expect((state().output?.streamTargets ?? []).length).toBe(2));
    await pollTwice();

    const haystacks = [
      serializeProject(state().project),
      JSON.stringify(state().project),
      storedText(),
      JSON.stringify(state().toasts),
      JSON.stringify(state().output),
      document.body.innerHTML.replace(/value="[^"]*"/g, ""),
    ];
    for (const secret of ["LEAK_CHECK_ONE", "LEAK_CHECK_TWO"]) {
      for (const text of haystacks) expect(text).not.toContain(secret);
      // メモリ上にだけ存在する
    }
    expect(state().streamSecrets).toEqual({ t1: "LEAK_CHECK_ONE", t2: "LEAK_CHECK_TWO" });
    expect(state().project.stream_targets?.map((t) => t.id)).toEqual(["t1", "t2"]);
    for (const target of state().project.stream_targets ?? []) {
      expect(target).not.toHaveProperty("stream_key");
      expect(target).not.toHaveProperty("url");
    }
    await state().stopStreaming();
  });

  it("ターゲットごとに LIVE・フレーム数・ドロップ数を表示する", async () => {
    await seed([def(1), def(2, { orientation: "portrait" })], { t1: "K1", t2: "K2" });
    const { user } = openModal();
    await user.click(startButton());
    await waitFor(() => expect(within(rowOf(1)).getByText("LIVE")).toBeInTheDocument());
    await pollTwice();

    for (const n of [1, 2]) {
      const row = rowOf(n);
      expect(within(row).getByText("LIVE")).toBeInTheDocument();
      expect(within(row).getByText(/\d+ フレーム · DROP \d+/)).toBeInTheDocument();
      expect(within(row).getByText(/rtmp:\/\/127\.0\.0\.1\/live/)).toBeInTheDocument();
      expect(within(row).queryByRole("alert")).toBeNull();
    }
    await state().stopStreaming();
  });

  it("失敗したターゲットだけエラーを role=alert で表示し他は LIVE のまま", async () => {
    await seed(
      [def(1), def(2, { url_base: "rtmp://bad.invalid/live", orientation: "portrait" }), def(3)],
      { t1: "K1", t2: "K2", t3: "K3" },
    );
    const { user } = openModal();
    await user.click(startButton());
    await waitFor(() => expect(within(rowOf(1)).getByText("LIVE")).toBeInTheDocument());
    await pollTwice();

    await waitFor(() => expect(within(rowOf(2)).getByRole("alert")).toHaveTextContent("Connection failed"));
    expect(within(rowOf(2)).getByText("エラー")).toBeInTheDocument();
    expect(within(rowOf(2)).queryByText("LIVE")).toBeNull();
    for (const n of [1, 3]) {
      expect(within(rowOf(n)).getByText("LIVE")).toBeInTheDocument();
      expect(within(rowOf(n)).queryByRole("alert")).toBeNull();
    }
    await state().stopStreaming();
  });

  it("個別停止は対象ターゲットだけを止める", async () => {
    await seed([def(1), def(2, { orientation: "portrait" })], { t1: "K1", t2: "K2" });
    const stopTarget = vi.spyOn(api, "stopStreamTarget");
    const { user } = openModal();
    await user.click(startButton());
    await waitFor(() => expect(within(rowOf(2)).getByText("LIVE")).toBeInTheDocument());

    await user.click(within(rowOf(1)).getByRole("button", { name: "このターゲットを停止" }));
    await waitFor(() => expect(stopTarget).toHaveBeenCalledWith("t1"));
    await waitFor(() => expect((state().output?.streamTargets ?? []).map((s) => s.id)).toEqual(["t2"]));
    expect(within(rowOf(1)).queryByText("LIVE")).toBeNull();
    expect(within(rowOf(2)).getByText("LIVE")).toBeInTheDocument();
    expect(state().output?.streaming.live).toBe(true);
    await state().stopStreaming();
  });

  it("すべての配信を停止で全ターゲットが止まる", async () => {
    await seed([def(1), def(2, { orientation: "portrait" })], { t1: "K1", t2: "K2" });
    const stopAll = vi.spyOn(api, "stopStreaming");
    const { user } = openModal();
    await user.click(startButton());
    await waitFor(() => expect(within(rowOf(1)).getByText("LIVE")).toBeInTheDocument());
    expect(nameField(rowOf(1))).toBeDisabled();

    await user.click(screen.getByRole("button", { name: "すべての配信を停止" }));
    await waitFor(() => expect(stopAll).toHaveBeenCalled());
    await waitFor(() => expect(state().output?.streamTargets ?? []).toEqual([]));
    expect(state().output?.streaming.live).toBe(false);
    await waitFor(() => expect(nameField(rowOf(1))).toBeEnabled());
    expect(urlField(rowOf(1))).toBeEnabled();
    expect(keyField(rowOf(1))).toBeEnabled();
    expect(within(rowOf(1)).queryByText("LIVE")).toBeNull();
  });

  it("配信中は設定欄が無効になる", async () => {
    await seed([def(1), def(2)], { t1: "K1", t2: "K2" });
    const { user } = openModal();
    await user.click(startButton());
    await waitFor(() => expect(within(rowOf(1)).getByText("LIVE")).toBeInTheDocument());

    for (const n of [1, 2]) {
      const row = rowOf(n);
      expect(platformField(row)).toBeDisabled();
      expect(nameField(row)).toBeDisabled();
      expect(urlField(row)).toBeDisabled();
      expect(keyField(row)).toBeDisabled();
      expect(bitrateField(row)).toBeDisabled();
      expect(enabledField(row)).toBeDisabled();
      expect(within(row).getByRole("button", { name: `Target ${n} を削除` })).toBeDisabled();
      expect(within(row).getByRole("button", { name: "このターゲットを停止" })).toBeEnabled();
    }
    expect(screen.getByRole("button", { name: "ターゲットを追加" })).toBeDisabled();
    expect(screen.getByRole("button", { name: "すべての配信を停止" })).toBeEnabled();
    // 状態の更新領域は polite
    expect(document.querySelector('[aria-live="polite"]')).not.toBeNull();
    await state().stopStreaming();
  });

  it("キーボードだけで追加・入力・開始ができる", async () => {
    await seed([def(1)]);
    const startMulti = vi.spyOn(api, "startMultiStream");
    const { user } = openModal();
    expect(modeControl("同時配信")).toBeInTheDocument();

    // 追加ボタンへ Tab で移動し Enter で押す
    await tabTo(user, screen.getByRole("button", { name: "ターゲットを追加" }));
    await user.keyboard("{Enter}");
    await waitFor(() => expect(within(targetList()).getAllByRole("group")).toHaveLength(2));

    // 2 件目の URL 欄へ Tab で移動して入力する
    const second = within(targetList()).getAllByRole("group")[1]!;
    const url = within(second).getByLabelText("サーバー URL") as HTMLInputElement;
    await tabTo(user, url);
    await user.keyboard("{Control>}a{/Control}");
    await user.keyboard("rtmp://127.0.0.1/live");
    expect(url.value).toBe("rtmp://127.0.0.1/live");

    // 開始ボタンへ Tab で移動し Space で押す
    await tabTo(user, startButton());
    await user.keyboard(" ");
    await waitFor(() => expect(startMulti).toHaveBeenCalledTimes(1));
    expect(startMulti.mock.calls[0]![0]).toHaveLength(2);
    expect(startMulti.mock.calls[0]![0][1]!.url_base).toBe("rtmp://127.0.0.1/live");
    await state().stopStreaming();
  });
});

// ---------------------------------------------------------------------------
// TopBar / StatusBar
// ---------------------------------------------------------------------------

async function startLive(targets: StreamTarget[]) {
  const secrets = Object.fromEntries(targets.map((t) => [t.id, `KEY_${t.id}`]));
  await seed(targets, secrets);
  const requests = targets.map((t) => ({
    id: t.id,
    platform: t.platform,
    name: t.name,
    orientation: t.orientation,
    enabled: t.enabled,
    url_base: t.url_base,
    stream_key: secrets[t.id],
  }));
  expect(await state().startMultiStream(requests)).toBeNull();
  await pollTwice();
}

describe("A1 TopBar / StatusBar", () => {
  it("TopBar が LIVE と live/total 件数を表示し、件数からモーダルを開ける", async () => {
    await startLive([def(1), def(2, { orientation: "portrait" }), def(3, { url_base: "rtmp://bad.invalid/live" })]);
    const user = userEvent.setup();
    render(<TopBar />);

    const count = await screen.findByRole("button", { name: "配信ターゲットの状態を表示" });
    expect(count).toHaveTextContent("2/3");
    expect(document.querySelector("header")).toHaveTextContent(/LIVE\s+\d{2}:\d{2}/);

    await user.click(count);
    const list = await screen.findByRole("list", { name: "配信ターゲット" });
    expect(within(list).getAllByRole("group")).toHaveLength(3);
    await state().stopStreaming();
  });

  it("TopBar の停止確定で全ターゲットが止まる", async () => {
    await startLive([def(1), def(2, { orientation: "portrait" })]);
    const stopAll = vi.spyOn(api, "stopStreaming");
    const user = userEvent.setup();
    render(<TopBar />);

    const liveButton = () =>
      screen
        .getAllByRole("button")
        .find((button) => /^LIVE\b/.test(button.textContent ?? "") && !button.getAttribute("aria-label"))!;
    await user.click(liveButton());
    // 2 段階: 1 回目は確認表示だけで止めない
    expect(stopAll).not.toHaveBeenCalled();
    const confirm = await screen.findByRole("button", { name: /停止を確定/ });
    await user.click(confirm);

    await waitFor(() => expect(stopAll).toHaveBeenCalledTimes(1));
    await waitFor(() => expect(state().output?.streamTargets ?? []).toEqual([]));
    expect(state().output?.streaming.live).toBe(false);
  });

  it("StatusBar が LIVE n/m とエラー件数を文字で表示する", async () => {
    await startLive([def(1), def(2, { url_base: "rtmp://bad.invalid/live" }), def(3)]);
    render(<StatusBar />);
    const bar = screen.getByRole("contentinfo", { name: "出力ステータス" });
    await waitFor(() => expect(bar).toHaveTextContent(/LIVE\s+2\/3/));
    expect(bar).toHaveTextContent("配信エラー 1");
    await state().stopStreaming();
  });

  it("StatusBar の DROP は集約値を二重計上しない", async () => {
    const base = await api.getOutputStats();
    const target = (id: string) => ({
      id,
      name: id,
      platform: "custom" as const,
      orientation: "landscape" as const,
      endpoint: "rtmp://127.0.0.1/live",
      width: 320,
      height: 180,
      video_bitrate_kbps: 3000,
      live: true,
      frames_written: 45,
      dropped_frames: 10,
      elapsed_ms: 1000,
      last_error: null,
    });
    const output: OutputStatus = {
      ...base,
      recording: { ...base.recording, live: false, video_frames: 0, dropped_frames: 0 },
      streaming: { ...base.streaming, live: true, video_frames: 90, dropped_frames: 20, elapsed_ms: 1000 },
      streamTargets: [target("t1"), target("t2")],
    };
    useStudio.setState({ output });
    render(<StatusBar />);
    const bar = screen.getByRole("contentinfo", { name: "出力ステータス" });
    // streaming の集約値 20 だけで算出する(ターゲット合計 20 を足して 40 にしない)
    // 20 / (90 + 20) = 18.2%
    expect(bar).toHaveTextContent(/DROP 20 \(18\.2%\)/);
    expect(bar).not.toHaveTextContent(/DROP 40/);
  });
});

// ---------------------------------------------------------------------------
// ストア
// ---------------------------------------------------------------------------

describe("A1 ストア", () => {
  it("startMultiStream は定義を保存しキーを project に入れない", async () => {
    const setTargets = vi.spyOn(api, "setStreamTargets");
    const startMulti = vi.spyOn(api, "startMultiStream");
    state().setStreamSecret("t1", "STORE_SECRET_1");
    state().setStreamSecret("t2", "STORE_SECRET_2");

    const error = await state().startMultiStream([
      request(1, { stream_key: "STORE_SECRET_1" }),
      request(2, { orientation: "portrait", stream_key: "STORE_SECRET_2" }),
    ]);
    expect(error).toBeNull();

    expect(setTargets).toHaveBeenCalledTimes(1);
    expect(startMulti).toHaveBeenCalledTimes(1);
    expect(setTargets.mock.invocationCallOrder[0]!).toBeLessThan(startMulti.mock.invocationCallOrder[0]!);

    // 保存する定義にキーは無い
    const saved = setTargets.mock.calls[0]![0];
    expect(saved.map((t) => t.id)).toEqual(["t1", "t2"]);
    expect(JSON.stringify(saved)).not.toContain("STORE_SECRET");
    for (const target of saved) expect(target).not.toHaveProperty("stream_key");
    // 開始リクエストにはキーがある
    expect(startMulti.mock.calls[0]![0][0]!.stream_key).toBe("STORE_SECRET_1");

    expect(state().project.stream_targets?.map((t) => t.id)).toEqual(["t1", "t2"]);
    expect(serializeProject(state().project)).not.toContain("STORE_SECRET");
    expect(JSON.stringify(state().project)).not.toContain("STORE_SECRET");
    expect(storedText()).not.toContain("STORE_SECRET");
    await state().stopStreaming();
  });

  it("ターゲットの last_error が新たに付いたとき一度だけ通知する", async () => {
    await seed([def(1), def(2, { url_base: "rtmp://bad.invalid/live" })], { t1: "K1", t2: "K2" });
    expect(
      await state().startMultiStream([request(1), request(2, { url_base: "rtmp://bad.invalid/live" })]),
    ).toBeNull();

    for (let i = 0; i < 4; i += 1) await state().pollOutput();
    const notices = state().toasts.filter(
      (toast) => toast.tone === "error" && toast.message === "「Target 2」の配信が中断しました: Connection failed",
    );
    expect(notices).toHaveLength(1);
    expect(state().toasts.some((toast) => toast.message.includes("「Target 1」"))).toBe(false);
    expect(state().toasts.every((toast) => !toast.message.includes("KEY_t"))).toBe(true);
    await state().stopStreaming();
  });

  it("プロジェクト差し替えで記憶中のキーを消す", async () => {
    state().setStreamSecret("t1", "REPLACE_SECRET");
    expect(state().streamSecrets).toEqual({ t1: "REPLACE_SECRET" });

    await state().applyPreset("tech_presentation");
    expect(state().project.name).toBe("Tech Presentation");
    expect(state().streamSecrets).toEqual({});

    // JSON 読み込みによる差し替えでも消える
    state().setStreamSecret("t2", "REPLACE_SECRET_2");
    expect(await state().importJson(serializeProject(state().project))).toBeNull();
    expect(state().streamSecrets).toEqual({});
  });
});
