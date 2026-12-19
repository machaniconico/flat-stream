import { act, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { CollectionsModal } from "../components/CollectionsModal";
import { createBrowserApi } from "../lib/browserEngine";
import { MAX_OBS_BYTES, parseObsSceneCollection } from "../lib/obsImport";
import { parseProject, serializeProject } from "../lib/projectJson";
import { resetStudio, useStudio } from "../store/studio";
import sample from "./fixtures/obs-collection.json";

const collection = JSON.stringify(sample);
const simple = JSON.stringify({ name: "配信", sources: [{ id: "scene", name: "開始" }] });
const state = useStudio.getState;

describe("OBS シーンコレクション", () => {
  it("7 種を変換し、UUID を優先して別シーンの同じソースと対応させる", () => {
    const { project, report } = parseObsSceneCollection(collection);
    expect(report).toMatchObject({
      imported_slides: 2, imported_layers: 9, unsupported_sources: ["音声 (wasapi_input_capture)"],
    });
    expect(report.warnings).toHaveLength(2);
    expect(project.slides.map(s => s.name)).toEqual(["本番", "待機"]);
    const layers = project.slides[0]!.layers;
    expect(layers.map(l => l.kind.kind)).toEqual(["screen", "window", "camera", "image", "text", "media", "browser"]);
    expect(layers[0]!.transform).toMatchObject({
      x: -10, y: 50, width: 960, height: 270, rotation: 15, visible: false, locked: true,
      crop: { left: 0.1, right: 0.2, top: 0.1, bottom: 0.2 },
    });
    expect(layers[1]!.transform).toMatchObject({ width: 800, height: 450 });
    expect(layers[3]!.kind).toMatchObject({ path: "bg.png" });
    expect(layers[4]!.kind).toMatchObject({ text: "こんにちは" });
    expect(layers[5]!.kind).toMatchObject({ path: "clip.mp4" });
    expect(layers[6]!.kind).toMatchObject({ url: "https://example.org" });
    const repeated = project.slides[1]!.layers;
    expect(repeated[0]!.id).toBe(layers[4]!.id);
    expect(repeated[1]!.id).not.toBe(layers[4]!.id);
    expect(parseProject(serializeProject(project)).slides).toEqual(project.slides);
  });

  it("不正な入力と UTF-8 での上限超過を拒否する", () => {
    expect(() => parseObsSceneCollection("{")).toThrow("不正");
    expect(() => parseObsSceneCollection('{"sources":[]}')).toThrow("シーン");
    expect(() => parseObsSceneCollection("あ".repeat(Math.ceil(MAX_OBS_BYTES / 3)))).toThrow("10 MiB");
  });

  it("極端な値とブラウザ URL を補正する", () => {
    const { project } = parseObsSceneCollection(JSON.stringify({ sources: [
      { id: "scene", name: "先頭", settings: { items: [{ name: "web", pos: { x: 1e30 }, scale: { x: 1e20 } }] } },
      { id: "browser_source", name: "web", settings: { url: "javascript:bad", width: 9999999 } },
    ] }));
    expect(project.slides[0]!.layers[0]).toMatchObject({
      transform: { x: 1000000, width: 1000000 }, kind: { url: "", width: 3840 },
    });
  });
});

describe("CollectionsModal の OBS 読み込み", () => {
  beforeEach(async () => { await resetStudio(createBrowserApi()); });

  const input = () => screen.getByLabelText("OBS シーンコレクション JSON");
  const button = () => screen.getByRole("button", { name: "OBS JSON を読み込む" });
  const upload = (json: string) => userEvent.upload(input(), new File([json], "scenes.json", { type: "application/json" }));

  it("選択ボタンから読み込み、編集履歴を消してトーストから復元できる", async () => {
    await state().addSlide();
    expect(state().canUndo).toBe(true);
    const previous = state().project;
    const close = vi.fn();
    render(<CollectionsModal onClose={close} />);
    expect(input()).toHaveAttribute("accept", ".json");
    const click = vi.spyOn(input(), "click");
    await userEvent.click(button());
    expect(click).toHaveBeenCalledOnce();
    await upload(simple);
    await waitFor(() => expect(close).toHaveBeenCalledOnce());
    expect(state().project.name).toBe("配信");
    expect(state().canUndo).toBe(false);
    const undo = state().toasts.at(-1)?.action;
    expect(undo?.label).toBe("元に戻す");
    await act(async () => undo!.run());
    await waitFor(() => expect(state().project.slides).toEqual(previous.slides));
  });

  it("未対応と参照切れを通知し、本番を選択する", async () => {
    render(<CollectionsModal onClose={vi.fn()} />);
    await upload(collection);
    const alert = await screen.findByRole("alert");
    expect(alert).toHaveTextContent("未対応のソース「音声」");
    expect(alert).toHaveTextContent("削除済み");
    expect(alert).toHaveFocus();
    expect(screen.getByRole("status")).toHaveTextContent("2 シーン、9 レイヤー");
    expect(state().currentSlideId).toBe(state().project.slides[0]!.id);
    expect(state().project.slides[0]!.name).toBe("本番");
  });

  it.each(["recording", "streaming", "camera", "replay"])("%s 中は UI とエンジンが拒否する", async mode => {
    const { api } = state();
    if (mode === "recording") await api.startRecording(null);
    if (mode === "streaming") await api.startStreaming("rtmp://example.org/live/key");
    if (mode === "camera") await api.startVirtualCamera(null);
    if (mode === "replay") await api.startReplayBuffer();
    useStudio.setState({ output: await api.getOutputStats() });
    render(<CollectionsModal onClose={vi.fn()} />);
    expect(button()).toBeDisabled();
    expect(input()).toBeDisabled();
    await expect(api.importObsCollection(simple)).rejects.toContain("Stop recording");
    await expect(state().importObsCollection(simple)).rejects.toThrow("停止");
  });

  it("不正な JSON では現在のプロジェクトを保持し、再試行できる", async () => {
    const previous = state().project;
    const close = vi.fn();
    render(<CollectionsModal onClose={close} />);
    await upload("{");
    expect(await screen.findByRole("alert")).toHaveTextContent("OBS JSON が不正");
    expect(state().project).toBe(previous);
    expect(close).not.toHaveBeenCalled();
    await upload(simple);
    await waitFor(() => expect(close).toHaveBeenCalledOnce());
  });
});
