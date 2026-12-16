import { readdirSync, readFileSync } from "node:fs";
import { fireEvent, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it } from "vitest";
import App from "../App";
import { createBrowserApi } from "../lib/browserEngine";
import { flushWrites, resetStudio, useStudio } from "../store/studio";

const setup = async () => {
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
    const second = screen.getByRole("button", { name: "スライド 2: Focus" });
    await user.click(second);
    expect(second).toHaveAttribute("aria-pressed", "true");
    await user.click(screen.getByRole("button", { name: "Linear" }));
    expect(useStudio.getState().project.slides[1]!.transition.easing).toBe("linear");
  });

  it("デュアルプレビューは 2 枚並ぶ", async () => {
    const user = await setup();
    await user.click(screen.getByRole("button", { name: "デュアル" }));
    expect(overlays("横 16:9")).toBeInTheDocument();
    expect(overlays("縦 9:16")).toBeInTheDocument();
  });

  it("レイヤーを選んで座標を編集し、矢印キーで動かす", async () => {
    const user = await setup();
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
    const user = await setup();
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
