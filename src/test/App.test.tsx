import { readdirSync, readFileSync } from "node:fs";
import { act, fireEvent, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";
import App from "../App";
import { createBrowserApi } from "../lib/browserEngine";
import { flushWrites, resetStudio, useStudio } from "../store/studio";

const setup = async (preset?: "game_stream") => {
  if (preset) {
    const api = createBrowserApi();
    await api.applyPreset(preset);
    await resetStudio(api);
  }
  const user = userEvent.setup();
  render(<App />);
  await screen.findByRole("button", { name: "ゲーム配信" });
  return user;
};
const overlays = (view = "横 16:9") => screen.getByRole("list", { name: `${view} のオーバーレイ` });

beforeEach(async () => {
  await resetStudio(createBrowserApi());
});

describe("flat-stream Studio", () => {
  it("プロジェクト操作と出力操作を分け、選択中のスライドに編集操作をまとめる", async () => {
    await setup();
    const project = within(screen.getByRole("group", { name: "プロジェクト操作" }));
    for (const name of ["コレクション", "設定", "保存", "読込"]) {
      expect(project.getByRole("button", { name })).toHaveAttribute("title", name);
    }
    const output = within(screen.getByRole("group", { name: "出力操作" }));
    expect(output.getByRole("button", { name: "リプレイを保存" }))
      .toHaveAttribute("title", "直近リプレイを書き出し");
    const slide = within(screen.getByRole("group", { name: /^選択中のスライド:/ }));
    expect(slide.getByRole("button", { name: "スライド名を変更" })).toBeEnabled();
    expect(slide.getByRole("button", { name: "スライドを複製" })).toBeEnabled();
  });

  it("プリセットを切り替える", async () => {
    const user = await setup();
    await user.click(screen.getByRole("button", { name: "雑談・カメラ" }));
    expect(await screen.findByRole("button", { name: "スライド 1: Talk" })).toBeInTheDocument();
    expect(within(overlays()).getByText(/Welcome to the stream/)).toBeInTheDocument();
  });

  it("コメントを擬似受信してピン留めするとキャンバスに載る", async () => {
    const user = await setup();
    await user.click(screen.getByRole("tab", { name: "コックピット" }));
    await user.click(screen.getByRole("button", { name: "コメント擬似受信" }));
    await user.click(await screen.findByRole("button", { name: "みなと のコメントを画面にピン留め" }));
    expect(within(overlays()).getByText(/みなと: 今の切り返し/)).toBeInTheDocument();
    expect(within(overlays()).queryByText(/Nice play/)).not.toBeInTheDocument();
  });

  it("字幕を原文と翻訳で重ね、OFF で隠す", async () => {
    const user = await setup();
    await user.click(screen.getByRole("tab", { name: "コックピット" }));
    await user.type(screen.getByLabelText("原文"), "勝ちました");
    await user.type(screen.getByLabelText("翻訳"), "We won");
    await user.click(screen.getByRole("button", { name: "字幕を表示" }));
    expect(await within(overlays()).findByText("字幕 勝ちました / We won")).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "AI字幕 ON" }));
    expect(within(overlays()).queryByText(/勝ちました/)).not.toBeInTheDocument();
  });

  it("音声マトリクスで配信だけを切る", async () => {
    const user = await setup();
    await user.click(screen.getByRole("tab", { name: "音声" }));
    const toggle = screen.getByRole("button", { name: "Microphone を配信（Stream）へ送る" });
    expect(toggle).toHaveAttribute("aria-pressed", "true");
    await user.click(toggle);
    expect(toggle).toHaveAttribute("aria-pressed", "false");
    await flushWrites();
    const saved = await useStudio.getState().api.getAudioState();
    expect(saved[0]!.buses).toEqual({ monitor: true, stream: false, record: true });
  });

  it("スライドをクリックして切り替える", async () => {
    const user = await setup();
    const second = screen.getByRole("button", { name: "スライド 2: 待機中" });
    await user.click(second);
    expect(second).toHaveAttribute("aria-pressed", "true");
    await user.click(screen.getByRole("button", { name: "Linear" }));
    expect(useStudio.getState().project.slides[1]!.transition.easing).toBe("linear");
  });

  it("プレビューと出力の区別を示し、画角に合わせて解像度を切り替える", async () => {
    const user = await setup();
    const summary = within(screen.getByRole("region", { name: "キャンバス全体の設定" }));
    const { landscape, portrait } = useStudio.getState().project.dual_canvas;
    const horizontal = `${landscape.width} × ${landscape.height} px`;
    const vertical = `${portrait.width} × ${portrait.height} px`;
    expect(summary.getByText(horizontal)).toBeVisible();
    expect(summary.queryByText(vertical)).toBeNull();
    expect(within(screen.getByLabelText("キャンバス")).getByText("プレビュー")).toBeVisible();
    expect(screen.getByLabelText("出力ステータス")).toHaveTextContent("出力 AUTO 60 fps");
    await user.click(screen.getByRole("button", { name: "縦 9:16" }));
    expect(summary.getByText(vertical)).toBeVisible();
    expect(summary.queryByText(horizontal)).toBeNull();
    await user.click(screen.getByRole("button", { name: "デュアル" }));
    expect(summary.getByText(horizontal)).toBeVisible();
    expect(summary.getByText(vertical)).toBeVisible();
  });

  it("デュアルプレビューは 2 枚並ぶ", async () => {
    const user = await setup();
    await user.click(screen.getByRole("button", { name: "デュアル" }));
    expect(overlays("横 16:9")).toBeInTheDocument();
    expect(overlays("縦 9:16")).toBeInTheDocument();
  });

  it("レイヤーを選んで座標を編集し、矢印キーで動かす", async () => {
    const user = await setup("game_stream");
    await user.click(screen.getByRole("button", { name: "Camera" }));
    const x = screen.getByLabelText("X");
    await user.clear(x);
    await user.type(x, "200{Enter}");
    const camera = () =>
      useStudio.getState().project.slides[0]!.layers.find((l) => l.id === "camera")!.transform;
    expect(camera().x).toBe(200);
    await user.type(x, "abc{Enter}");
    expect(camera().x).toBe(200);
    fireEvent.keyDown(screen.getByRole("application"), { key: "ArrowRight", shiftKey: true });
    expect(camera().x).toBe(210);
    expect(screen.getByTestId("selection-box")).toBeInTheDocument();
  });

  it("ドラッグ中にスライドが切り替わっても、切替先の同じ ID の層を上書きしない", async () => {
    const user = await setup("game_stream");
    await user.click(screen.getByRole("button", { name: "Camera" }));
    const [a, b] = useStudio.getState().project.slides.map((s) => s.id);
    const cameraOf = (id: string) =>
      useStudio.getState().project.slides.find((s) => s.id === id)!.layers.find((l) => l.id === "camera")!
        .transform;
    expect(cameraOf(b!)).toBeDefined();
    const before = structuredClone(cameraOf(b!));
    const canvas = screen.getByRole("application");
    // jsdom は寸法 0 なので、キャンバス座標 1:1 に近い寸法を与える
    canvas.getBoundingClientRect = () =>
      ({ left: 0, top: 0, width: 960, height: 540, right: 960, bottom: 540, x: 0, y: 0 }) as DOMRect;
    const handle = canvas.querySelector<HTMLElement>("[data-handle]")!;
    const pointer = (type: "pointerDown" | "pointerMove" | "pointerUp", target: Element, clientX: number) => {
      fireEvent[type](target, { button: 0, pointerId: 1, clientX, clientY: 100 });
    };
    pointer("pointerDown", handle, 100);
    pointer("pointerMove", canvas, 300);
    expect(cameraOf(a!)).not.toEqual(before);
    // 遷移再生などでスライドが B に切り替わる
    await useStudio.getState().selectSlide(b!);
    pointer("pointerMove", canvas, 500);
    pointer("pointerUp", canvas, 500);
    await flushWrites();
    expect(cameraOf(b!)).toEqual(before);
  });

  it("録画ボタンと配信モーダルの入力検証", async () => {
    const user = await setup();
    await user.click(screen.getByRole("button", { name: "録画を開始" }));
    expect(await screen.findByRole("button", { name: "録画を停止" })).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "GO LIVE" }));
    const dialog = screen.getByRole("dialog", { name: "配信を開始" });
    await user.click(within(dialog).getByRole("button", { name: "配信を開始する" }));
    expect(within(dialog).getByRole("alert")).toHaveTextContent("ストリームキー");
    await user.type(within(dialog).getByLabelText(/ストリームキー/), "abc");
    await user.click(within(dialog).getByRole("button", { name: "配信を開始する" }));
    const live = await screen.findByRole("button", { name: /^LIVE/ });
    await user.click(live);
    expect(useStudio.getState().output?.streaming.live).toBe(true);
    await user.click(screen.getByRole("button", { name: "停止を確定" }));
    expect(await screen.findByRole("button", { name: "GO LIVE" })).toBeInTheDocument();
  });

  it("壊れた JSON はモーダル内にエラーを出し、入力を保つ", async () => {
    const user = await setup();
    await user.click(screen.getByRole("button", { name: "読込" }));
    const dialog = screen.getByRole("dialog");
    const input = within(dialog).getByLabelText("または JSON を貼り付ける");
    fireEvent.change(input, { target: { value: "{oops" } });
    await user.click(within(dialog).getByRole("button", { name: "読み込む" }));
    expect(await within(dialog).findByRole("alert")).toHaveTextContent("読み込めませんでした");
    expect(input).toHaveValue("{oops");
    await user.keyboard("{Escape}");
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  });

  it("型違いの JSON を読み込んでも画面は落ちず、ステータスバーは元のまま", async () => {
    const user = await setup();
    await user.click(screen.getByRole("button", { name: "読込" }));
    const dialog = screen.getByRole("dialog");
    const input = within(dialog).getByLabelText("または JSON を貼り付ける");
    fireEvent.change(input, { target: { value: '{"output":{"fps":{"bad":true}}}' } });
    await user.click(within(dialog).getByRole("button", { name: "読み込む" }));
    expect(await within(dialog).findByRole("alert")).toHaveTextContent("output.fps");
    expect(screen.getByText("60 fps · 6000 kbps")).toBeInTheDocument();
  });

  it("ネイティブダイアログと em ダッシュを使わない", () => {
    const files = readdirSync("src", { recursive: true, encoding: "utf8" }).filter(
      (file) => /\.(tsx?|css)$/.test(file) && !file.startsWith("test"),
    );
    expect(files.length).toBeGreaterThan(10);
    for (const file of files) {
      const source = readFileSync(`src/${file}`, "utf8");
      expect(source, file).not.toMatch(/\b(?:window\.)?(?:alert|confirm|prompt)\(/);
      expect(source, file).not.toContain("—");
    }
  });
});

describe("ライブ機能の操作", () => {
  const openCockpit = async () => {
    const user = await setup();
    await user.click(screen.getByRole("tab", { name: "コックピット" }));
    return user;
  };

  it("チャットに接続して切断し、手入力と擬似受信は使い続けられる", async () => {
    const user = await openCockpit();
    await user.click(screen.getByRole("button", { name: "ライブチャット" }));
    const channel = screen.getByLabelText("チャンネル名");
    expect(screen.queryByLabelText("YouTube API キー")).not.toBeInTheDocument();
    await user.type(channel, "flat_stream{Enter}");
    expect(await screen.findByText("接続中: #flat_stream (0件)")).toBeInTheDocument();
    expect(channel).toHaveAttribute("readonly");
    // 接続中の Enter で切断しない
    await user.type(channel, "{Enter}");
    expect(useStudio.getState().chatStatus?.connected).toBe(true);

    await user.click(screen.getByRole("button", { name: "コメント擬似受信" }));
    expect(await screen.findByText(/今の切り返し/)).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "チャットを切断" }));
    expect(await screen.findByText("未接続")).toBeInTheDocument();
  });

  it("YouTube はキーを必須にし、検証エラーを閉じても見せる", async () => {
    const user = await openCockpit();
    const toggle = screen.getByRole("button", { name: "ライブチャット" });
    await user.click(toggle);
    await user.click(screen.getByRole("button", { name: "YouTube" }));
    const connect = screen.getByRole("button", { name: "チャットに接続" });
    await user.type(screen.getByLabelText("動画 ID または Chat ID"), "bad id");
    expect(connect).toBeDisabled();
    await user.type(screen.getByLabelText("YouTube API キー"), "secret-key");
    expect(screen.getByLabelText("YouTube API キー")).toHaveAttribute("type", "password");
    await user.click(connect);
    expect(await screen.findByRole("alert")).toHaveTextContent("Invalid YouTube video or chat ID");
    expect(screen.getByLabelText("動画 ID または Chat ID")).toHaveAttribute("aria-invalid", "true");
    await user.click(toggle);
    expect(toggle).toHaveAttribute("aria-expanded", "false");
    expect(screen.getByRole("alert")).toBeInTheDocument();
    expect(JSON.stringify(useStudio.getState().project)).not.toContain("secret-key");
  });

  it("自動字幕を開始して停止し、手入力の字幕も使える", async () => {
    const user = await openCockpit();
    await user.click(screen.getByRole("button", { name: "自動字幕 (Whisper)" }));
    expect(screen.getByText("cli未検出")).toBeInTheDocument();
    const start = screen.getByRole("button", { name: "自動字幕を開始" });
    expect(start).toBeDisabled();
    await user.click(screen.getByRole("button", { name: "Server" }));
    expect(screen.getByLabelText("Whisper サーバー URL")).toHaveValue("http://127.0.0.1:8080/inference");
    await user.selectOptions(screen.getByLabelText("言語"), "auto");
    await user.click(start);
    expect(await screen.findByText("稼働中")).toBeInTheDocument();
    expect(useStudio.getState().whisperStatus).toMatchObject({ mode: "server", language: "auto" });
    await user.click(screen.getByRole("button", { name: "自動字幕を停止" }));
    expect(await screen.findByText("停止中")).toBeInTheDocument();

    await user.type(screen.getByLabelText("原文"), "手入力も動く");
    await user.click(screen.getByRole("button", { name: "字幕を表示" }));
    expect(await within(overlays()).findByText(/手入力も動く/)).toBeInTheDocument();
  });

  it("検出した入力を追加し、既存トラックに割り当て直す", async () => {
    const user = await setup();
    await user.click(screen.getByRole("tab", { name: "音声" }));
    expect(screen.getByRole("button", { name: "再検出" })).toBeEnabled();
    const add = screen.getByRole("button", { name: "検出した入力を追加" });
    expect(add).toBeDisabled();
    await user.selectOptions(screen.getByLabelText("検出した入力"), "virtual:discord");
    await user.click(add);
    expect(await screen.findByLabelText("Discord の入力")).toHaveValue("virtual:discord");

    const mic = screen.getByLabelText("Microphone の入力");
    await user.selectOptions(mic, "virtual:usb-mic");
    expect(mic).toHaveValue("virtual:usb-mic");
    await flushWrites();
    expect((await useStudio.getState().api.getAudioState())[0]!.device_spec).toBe("virtual:usb-mic");
  });

  it("未検出の指定を表示し、PC 全体を取り込むアプリ指定は警告する", async () => {
    const user = await setup();
    await user.click(screen.getByRole("tab", { name: "音声" }));
    act(() => {
      useStudio.getState().patchAudio("mic", {
        kind: "application",
        app_name: "Discord",
        device_spec: "pulse:sink-input:21",
      });
    });
    expect(screen.getByRole("option", { name: "未検出: Discord" })).toBeInTheDocument();
    expect(screen.getByText(/PC 全体の再生音が入ります/)).toBeInTheDocument();
  });

  it("Tauri では接続中だけ取り込みを回し、切断で止める", async () => {
    const inner = createBrowserApi();
    const getChatStatus = vi.fn(inner.getChatStatus);
    await resetStudio({ ...inner, backend: "tauri", getChatStatus });
    const user = await openCockpit();
    await user.click(screen.getByRole("button", { name: "ライブチャット" }));
    await user.type(screen.getByLabelText("チャンネル名"), "flat{Enter}");
    await screen.findByText("接続中: #flat (0件)");
    await inner.addComment({
      id: "from-engine",
      author: "viewer",
      message: "エンジン側の新着",
      platform: "twitch",
      timestamp_ms: 1,
      pinned: false,
    });
    expect(await screen.findByText("エンジン側の新着", {}, { timeout: 2500 })).toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: "チャットを切断" }));
    await screen.findByText("未接続");
    const calls = getChatStatus.mock.calls.length;
    await new Promise((resolve) => setTimeout(resolve, 1200));
    expect(getChatStatus.mock.calls.length).toBe(calls);
  });
});

describe("SettingsModal / StatusBar", () => {
  it("録画中に設定を開くと最初のカテゴリにフォーカスが移る", async () => {
    const user = await setup();
    await user.click(screen.getByRole("button", { name: "録画を開始" }));
    await screen.findByRole("button", { name: "録画を停止" });
    await user.click(screen.getByRole("button", { name: "設定" }));

    const dialog = within(screen.getByRole("dialog", { name: "設定" }));
    expect(dialog.getByLabelText("録画形式")).toBeDisabled();
    expect(dialog.getByRole("button", { name: "出力" })).toHaveFocus();
  });

  it("各カテゴリの変更をまとめて保存し、設定を出力に反映する", async () => {
    const user = await setup();
    await user.click(screen.getByRole("button", { name: "設定" }));
    const dialog = within(screen.getByRole("dialog", { name: "設定" }));
    await user.selectOptions(dialog.getByLabelText("録画形式"), "mkv");
    expect(dialog.getByLabelText("録画先")).toHaveValue("recording.mkv");
    await user.selectOptions(dialog.getByLabelText("映像エンコーダー"), "x264");
    await user.click(dialog.getByRole("button", { name: "映像" }));
    await user.selectOptions(dialog.getByLabelText("キャンバス解像度"), "1280x720");
    await user.selectOptions(dialog.getByLabelText("フレームレート (FPS)"), "24");
    await user.click(dialog.getByRole("button", { name: "リプレイ" }));
    const duration = dialog.getByLabelText("リプレイ保存時間 (秒)");
    await user.clear(duration);
    await user.type(duration, "45");
    await user.click(dialog.getByRole("button", { name: "一般" }));
    await user.click(dialog.getByRole("checkbox"));
    await user.click(dialog.getByRole("button", { name: "設定を保存" }));
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
    const project = await useStudio.getState().api.getProject();
    expect(project.output).toMatchObject({ record_format: "mkv", encoder: "x264", fps: 24, replay_buffer_seconds: 45 });
    expect(project.dual_canvas).toMatchObject({ landscape: { width: 1280, height: 720 }, auto_reframe: false });
    expect(screen.getByLabelText("出力ステータス")).toHaveTextContent("24 fps · 6000 kbps");
    const summary = within(screen.getByRole("region", { name: "キャンバス全体の設定" }));
    expect(summary.getByText("1280 × 720 px")).toBeVisible();
    expect(summary.getByText("24 fps")).toBeVisible();
  });

  it("リプレイと録画の状態を表示し、SRT はキーなしで開始できる", async () => {
    const user = await setup();
    const status = screen.getByLabelText("出力ステータス");
    await user.click(screen.getByRole("button", { name: "リプレイ" }));
    expect(screen.getByRole("button", { name: "リプレイ" })).toHaveAttribute("aria-pressed", "true");
    await user.click(screen.getByRole("button", { name: "録画を開始" }));
    await user.click(screen.getByRole("button", { name: "録画を一時停止" }));
    expect(status).toHaveTextContent("PAUSED");
    await user.click(screen.getByRole("button", { name: "録画を再開" }));
    expect(status).toHaveTextContent("REC");
    await user.click(screen.getByRole("button", { name: "GO LIVE" }));
    await user.click(screen.getByRole("button", { name: "SRT" }));
    expect(screen.queryByLabelText(/ストリームキー/)).not.toBeInTheDocument();
    fireEvent.change(screen.getByLabelText("サーバー URL"), { target: { value: "srt://localhost:9000" } });
    await user.click(screen.getByRole("button", { name: "配信を開始する" }));
    expect(status).toHaveTextContent("LIVE");
    expect(status).toHaveTextContent("DROP 0 (0.0%)");
  });
});

it("映像ソースの種類で候補を絞り、再検出しても手動 ID を保持する", async () => {
  const user = await setup();
  const refresh = vi.spyOn(useStudio.getState().api, "listVideoTargets");
  await user.click(screen.getByRole("button", { name: "画面" }));
  const picker = screen.getByRole("combobox", { name: "ソース" });
  expect(within(picker).queryByText("仮想カメラ")).toBeNull();
  await user.selectOptions(picker, "color-bars");
  const input = screen.getByLabelText("ソース ID");
  expect(input).toHaveValue("color-bars");
  fireEvent.change(input, { target: { value: "x11grab::2" } });
  await user.click(screen.getByRole("button", { name: "再検出" }));
  expect(refresh).toHaveBeenCalled();
  expect(picker).toHaveValue("x11grab::2");
  await user.click(screen.getByRole("button", { name: "ウィンドウ" }));
  await user.click(within(screen.getByRole("dialog")).getByRole("button", { name: "未指定のまま追加" }));
  await user.selectOptions(screen.getByRole("combobox", { name: "ソース" }), "window-0");
  expect(screen.getByLabelText("ウィンドウタイトル")).toHaveValue("仮想ウィンドウ");
});

it("メディアの再生設定とブラウザの URL・CSS を編集する", async () => {
  const user = await setup();
  await user.click(screen.getByRole("button", { name: "メディア" }));
  fireEvent.change(screen.getByLabelText("ファイルパス"), { target: { value: "my video.mp4" } });
  await user.click(screen.getByRole("button", { name: "一時停止" }));
  await user.click(screen.getByLabelText("ループ"));
  await user.click(screen.getByLabelText("ミュート"));
  fireEvent.change(screen.getByLabelText("音量"), { target: { value: "180" } });
  await user.click(screen.getByRole("button", { name: "ブラウザ" }));
  const url = screen.getByLabelText("URL");
  fireEvent.change(url, { target: { value: "file:///tmp/test" } });
  expect(url).toHaveAttribute("aria-invalid", "true");
  expect(screen.getByText(/変更は未保存/)).toBeVisible();
  fireEvent.change(url, { target: { value: "https://example.org" } });
  expect(url).toHaveAttribute("aria-invalid", "false");
  fireEvent.change(screen.getByLabelText("カスタム CSS"), { target: { value: "body {}" } });
  const fps = screen.getByLabelText("FPS");
  fireEvent.change(fps, { target: { value: "100" } });
  fireEvent.blur(fps);
  await flushWrites();
  const layers = (await useStudio.getState().api.getProject()).slides[0]!.layers;
  expect(layers.find((l) => l.kind.kind === "media")?.kind).toMatchObject({
    path: "my video.mp4", playing: false, looping: false, muted: true, volume: 1.8,
  });
  expect(layers.find((l) => l.kind.kind === "browser")?.kind).toMatchObject({
    url: "https://example.org", css: "body {}", fps: 60,
  });
});

it("フィルタを追加・調整・並べ替え・無効化・削除できる", async () => {
  const user = await setup("game_stream");
  await user.click(screen.getByRole("button", { name: "Camera" }));
  const panel = within(screen.getByRole("region", { name: "フィルタ" }));
  const press = (name: string) => user.click(panel.getByRole("button", { name }));
  const camera = () => useStudio.getState().project.slides[0]!.layers.find((l) => l.id === "camera")!;
  await press("クロマキー");
  fireEvent.change(panel.getByLabelText("キー色"), { target: { value: "#112233" } });
  fireEvent.change(panel.getByLabelText("類似度"), { target: { value: "0.62" } });
  const toggle = panel.getByRole("checkbox", { name: "クロマキーを有効にする" });
  toggle.focus();
  await user.keyboard(" ");
  expect(toggle).not.toBeChecked();
  expect(camera().filters?.[0]).toMatchObject({ enabled: false, kind: { key_color: "#112233", similarity: 0.62 } });
  await press("反転");
  await user.click(panel.getByLabelText("左右反転"));
  await press("反転を上へ");
  expect(camera().filters?.[0]?.kind).toEqual({ type: "flip", horizontal: true, vertical: false });
  expect(panel.getByRole("button", { name: "反転を上へ" })).toBeDisabled();
  await press("色調補正");
  await press("シャープ");
  expect(panel.getByLabelText("ガンマ")).toHaveValue("1");
  expect(panel.getByLabelText("強さ")).toHaveValue("0.5");
  for (const name of ["クロマキー", "反転", "色調補正", "シャープ"]) await press(name + "を削除");
  expect(camera()).not.toHaveProperty("filters");
});

it("スタジオモードではプレビューだけを操作し、送出とカットで番組を更新する", async () => {
  const user = await setup("game_stream");
  const toggle = screen.getByRole("button", { name: "スタジオモード" });
  await user.click(toggle);
  expect(toggle).toHaveAttribute("aria-pressed", "true");
  expect(screen.getByText("PREVIEW")).toBeVisible();
  expect(screen.getByText("PROGRAM")).toBeVisible();
  const preview = screen.getByRole("application", { name: /PREVIEW/ });
  const program = screen.getByRole("img", { name: /PROGRAM/ });
  const cameraX = () => useStudio.getState().studioMode.programSlide!.layers
    .find((l) => l.id === "camera")!.transform.x;
  const before = cameraX();
  await user.click(screen.getByRole("button", { name: "Camera" }));
  fireEvent.keyDown(program, { key: "ArrowRight" });
  fireEvent.keyDown(preview, { key: "ArrowRight" });
  expect(cameraX()).toBe(before);
  expect(screen.getAllByTestId("selection-box")).toHaveLength(1);
  await user.click(screen.getByRole("button", { name: "送出" }));
  expect(cameraX()).toBe(before + 1);
  fireEvent.keyDown(preview, { key: "ArrowRight" });
  await user.click(screen.getByRole("button", { name: /カット/ }));
  expect(cameraX()).toBe(before + 2);
  expect(useStudio.getState().programTransition).toBeNull();
  await user.click(toggle);
  expect(toggle).toHaveAttribute("aria-pressed", "false");
  expect(screen.queryByText("PROGRAM")).toBeNull();
});

it("送出状態を表示し、スペースで選んだ入れ替えを次の送出に反映する", async () => {
  const user = await setup("game_stream");
  const toggle = screen.getByRole("button", { name: "スタジオモード" });
  await user.click(toggle);
  const swap = screen.getByRole("checkbox", { name: "送出後に入れ替え" });
  expect(swap).not.toBeChecked();
  expect(screen.getByText("同期済み")).toHaveAttribute("aria-live", "polite");
  const state = useStudio.getState;
  const first = state().currentSlideId;
  const take = vi.spyOn(state().api, "transitionToProgram");
  act(() => state().updateTransition({ kind: "cut" }));
  expect(screen.getByText("未送出の変更あり")).toBeVisible();
  await user.click(screen.getByRole("button", { name: "送出" }));
  expect(take).toHaveBeenLastCalledWith(undefined, undefined, undefined, false);
  expect(screen.getByText("同期済み")).toBeVisible();
  swap.focus();
  await user.keyboard(" ");
  expect(swap).toBeChecked();
  await act(async () => state().selectSlide(state().project.slides[1]!.id));
  expect(screen.getByText("別シーン選択中")).toBeVisible();
  await user.click(screen.getByRole("button", { name: "フェード 300ms" }));
  expect(take).toHaveBeenLastCalledWith(300, undefined, "fade", true);
  expect(screen.getByText("同期済み")).toBeVisible();
  expect(await screen.findByText("別シーン選択中")).toBeVisible();
  expect(state().currentSlideId).toBe(first);
  await user.click(screen.getByRole("button", { name: /カット/ }));
  expect(take).toHaveBeenLastCalledWith(0, undefined, undefined, true);
  expect(state().studioMode.programSlideId).toBe(first);
  expect(state().currentSlideId).toBe(state().project.slides[1]!.id);
  await user.click(toggle);
  expect(screen.queryByText("別シーン選択中")).toBeNull();
});
