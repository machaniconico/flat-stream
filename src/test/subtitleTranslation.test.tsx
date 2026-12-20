import { act, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it, vi } from "vitest";
import { Cockpit } from "../components/Cockpit";
import { createBrowserApi, type ClipSink } from "../lib/browserEngine";
import { drawOverlays } from "../lib/compositor";
import { resolveOverlays } from "../lib/scene";
import { serializeProject } from "../lib/projectJson";
import { resetStudio, useStudio } from "../store/studio";

it("switches providers, validates the endpoint and sends credentials only to Whisper", async () => {
  const api = createBrowserApi();
  await resetStudio(api);
  const start = vi.spyOn(api, "startWhisperSubtitles");
  const user = userEvent.setup();
  render(<Cockpit />);
  await user.click(screen.getByRole("button", { name: "自動字幕 (Whisper)" }));
  await user.click(screen.getByRole("button", { name: "Server" }));
  expect(screen.getByRole("group", { name: "翻訳設定" })).toBeVisible();
  const provider = screen.getByLabelText("リアルタイム翻訳");
  const submit = screen.getByRole("button", { name: "自動字幕を開始" });
  expect(provider).toHaveValue("off");
  expect(screen.queryByLabelText("翻訳先言語")).toBeNull();
  await user.selectOptions(provider, "open_ai_compatible");
  const endpoint = screen.getByLabelText("翻訳エンドポイント URL");
  expect(endpoint).toHaveValue("http://127.0.0.1:11434/v1/chat/completions");
  expect(screen.getByLabelText("モデル名")).toHaveValue("llama3.2");
  await user.clear(endpoint);
  await user.type(endpoint, "http://example.com");
  expect(endpoint).toHaveAttribute("aria-invalid", "true");
  expect(screen.getByRole("alert")).toHaveTextContent("HTTPS");
  expect(submit).toBeDisabled();
  await user.clear(endpoint);
  await user.type(endpoint, "http://localhost:1234/v1/chat/completions");
  await user.selectOptions(screen.getByLabelText("翻訳先言語"), "fr");
  const key = screen.getByLabelText(/翻訳 API キー/);
  expect(key).toHaveAttribute("type", "password");
  await user.type(key, "private-token");
  expect(key).not.toHaveAttribute("value");
  await user.click(submit);
  expect(start).toHaveBeenCalledWith(expect.objectContaining({
    translation: {
      provider: "open_ai_compatible", targetLanguage: "fr", model: "llama3.2",
      endpointUrl: "http://localhost:1234/v1/chat/completions", apiKey: "private-token", timeoutMs: 5000,
    },
  }));
  expect(provider).toBeDisabled();
  expect(await api.getWhisperStatus()).toMatchObject({ translationTargetLanguage: "fr" });
  expect(JSON.stringify(await api.getWhisperStatus())).not.toContain("private-token");
  expect(serializeProject(await api.getProject())).not.toContain("private-token");
  expect(JSON.stringify([localStorage, sessionStorage])).not.toContain("private-token");
  await user.click(screen.getByRole("button", { name: "自動字幕を停止" }));
  await user.selectOptions(provider, "deep_l");
  expect(screen.queryByLabelText("モデル名")).toBeNull();
  expect(endpoint).toHaveValue("https://api-free.deepl.com/v2/translate");
  expect(screen.getByLabelText("翻訳 API キー")).toHaveValue("");
  const keyHint = "DeepL で開始するには API キーが必要です。";
  expect(screen.getByText(keyHint)).toBeVisible();
  expect(screen.getByLabelText("翻訳 API キー")).toHaveAccessibleDescription(expect.stringContaining(keyHint));
  expect(submit).toBeDisabled();
  await user.type(screen.getByLabelText("翻訳 API キー"), "deepl-token");
  expect(screen.queryByText(keyHint)).toBeNull();
  expect(submit).toBeEnabled();
  await user.click(screen.getByRole("button", { name: "自動字幕を開始" }));
  expect(start).toHaveBeenLastCalledWith(expect.objectContaining({
    translation: expect.objectContaining({ provider: "deep_l", targetLanguage: "fr", apiKey: "deepl-token" }),
  }));
});

it("shows the live pair and reports a translation failure without hiding the original", async () => {
  const api = createBrowserApi();
  await resetStudio(api);
  render(<Cockpit />);
  await act(async () => {
    await useStudio.getState().pushSubtitle({ speaker: "", text: "こんにちは🌏", translation: "Hello 🌏" });
    useStudio.setState({ whisperStatus: { ...await api.getWhisperStatus(), lastTranslation: "Hello 🌏" } });
  });
  expect(screen.getByText("表示中: こんにちは🌏 / Hello 🌏")).toBeVisible();
  const { project, subtitle } = useStudio.getState();
  const { overlays } = resolveOverlays(project, project.slides[0]!, subtitle, true);
  const fillText = vi.fn();
  const ctx = new Proxy({ fillText, measureText: () => ({ width: 80 }) }, {
    get: (target, name) => Reflect.get(target, name) ?? (() => {}),
  }) as unknown as CanvasRenderingContext2D;
  drawOverlays(ctx, overlays.filter((o) => o.type === "subtitle"), project, false, false);
  expect(fillText.mock.calls.map(([text]) => text)).toEqual(["こんにちは🌏", "Hello 🌏"]);
  expect(screen.getByText("直近の翻訳: Hello 🌏")).toBeVisible();
  await act(async () => {
    await useStudio.getState().pushSubtitle({ speaker: "", text: "次の字幕", translation: "" });
    useStudio.setState({ whisperStatus: { ...await api.getWhisperStatus(), translationError: "Translation request failed" } });
  });
  expect(screen.getByRole("alert")).toHaveTextContent("Translation request failed");
  expect(screen.getByText("表示中: 次の字幕")).toBeVisible();
});

it("preserves both lines in browser clip history", async () => {
  let now = 10000;
  const encode = vi.fn<ClipSink["export"]>(async () => ({
    width: 270, height: 480, frameCount: 10, durationMs: 1000,
  }));
  const api = createBrowserApi({ now: () => now, clip: { export: encode } });
  await api.startReplayBuffer();
  await api.pushSubtitle({
    id: "pair", text: "こんにちは", translation: "Hello", language: "ja", speaker: null, start_ms: 0, end_ms: 0,
  });
  now += 1000;
  await api.addHighlightMarker({ id: "mark", timestamp_ms: 0, label: "字幕", duration_ms: 1000 });
  await api.exportHighlightClip("pair.mp4", true, "mark", true);
  expect(encode.mock.calls[0]?.[0].subtitleHistory?.[0]?.text).toBe("こんにちは\nHello");
});
