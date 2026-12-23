// F2 (S7) 受け入れテスト: テクスチャ共有の FE 契約(AC-90〜AC-96)。
import { fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { Inspector } from "../components/Inspector";
import { SettingsModal } from "../components/SettingsModal";
import { TopBar } from "../components/TopBar";
import { createBrowserApi } from "../lib/browserEngine";
import type { StudioApi } from "../lib/studioApi";
import type { TextureShareCapability, VideoCaptureTarget } from "../lib/types";
import { currentSlide, isOnAir, resetStudio, useStudio } from "../store/studio";

const state = () => useStudio.getState();

const ready: TextureShareCapability = {
  backend: "spout",
  inputAvailable: true,
  outputAvailable: true,
  defaultName: "Flat Stream",
  setupHint: null,
};

function desktop(capability: TextureShareCapability, overrides: Partial<StudioApi> = {}): StudioApi {
  const base = createBrowserApi();
  let live: string | null = null;
  const stats = base.getOutputStats.bind(base);
  return Object.assign(base, {
    backend: "tauri" as const,
    getTextureShareCapability: vi.fn(async () => capability),
    startTextureShare: vi.fn(async (name: string | null) => {
      live = name ?? capability.defaultName;
    }),
    stopTextureShare: vi.fn(async () => {
      live = null;
    }),
    getOutputStats: async () => ({
      ...(await stats()),
      textureShareLive: live !== null,
      textureShareName: live,
    }),
    ...overrides,
  });
}

const toggle = () => screen.getByRole("button", { name: "テクスチャ共有" });
const queryToggle = () => screen.queryByRole("button", { name: "テクスチャ共有" });

async function renderTopBar(api: StudioApi) {
  await resetStudio(api);
  return render(<TopBar />);
}

describe("テクスチャ共有", () => {
  beforeEach(() => localStorage.clear());

  it("テクスチャ共有トグルは開始と停止を切り替え、pending 中は二重実行しない", async () => {
    let release = () => {};
    const api = desktop(ready);
    const start = api.startTextureShare as ReturnType<typeof vi.fn>;
    const original = start.getMockImplementation()! as (name: string | null) => Promise<void>;
    start.mockImplementation(async (name: string | null) => {
      await new Promise<void>((resolve) => {
        release = resolve;
      });
      await original(name);
    });
    await renderTopBar(api);
    const user = userEvent.setup();
    await screen.findByRole("button", { name: "テクスチャ共有" });
    expect(toggle()).toHaveTextContent("Spout");
    expect(toggle()).toHaveAttribute("aria-pressed", "false");

    await user.click(toggle());
    expect(toggle()).toHaveAttribute("aria-busy", "true");
    fireEvent.click(toggle());
    void state().toggleTextureShare();
    expect(start).toHaveBeenCalledTimes(1);
    release();

    await waitFor(() => expect(toggle()).toHaveAttribute("aria-pressed", "true"));
    await waitFor(() => expect(toggle()).not.toHaveAttribute("aria-busy", "true"));
    await user.click(toggle());
    await waitFor(() => expect(toggle()).toHaveAttribute("aria-pressed", "false"));
    expect(api.stopTextureShare).toHaveBeenCalledTimes(1);
  });

  it("非対応のデスクトップではトグルを出さず、ブラウザ版はデモ表示になる", async () => {
    const unsupported: TextureShareCapability = {
      ...ready, backend: null, inputAvailable: false, outputAvailable: false, setupHint: "非対応の OS です。",
    };
    const api = desktop(unsupported);
    const view = await renderTopBar(api);
    await waitFor(() => expect(state().textureShareCapability).toEqual(unsupported));
    expect(queryToggle()).not.toBeInTheDocument();
    view.unmount();

    const browser = createBrowserApi();
    expect(await browser.getTextureShareCapability()).toEqual({
      backend: null,
      inputAvailable: false,
      outputAvailable: false,
      defaultName: "Flat Stream",
      setupHint: "デスクトップ版で利用できます。",
    });
    await renderTopBar(browser);
    expect(await screen.findByRole("button", { name: "テクスチャ共有" })).toHaveTextContent("デモ");

    await browser.startTextureShare(null);
    await expect(browser.startTextureShare("Other")).rejects.toThrow("Texture share is already running");
    await browser.stopTextureShare();
    await browser.stopTextureShare();
  });

  it("出力が使えないときはボタンを無効にし、理由を aria-describedby で伝える", async () => {
    const hint = "Syphon.framework が見つかりません。";
    await renderTopBar(desktop({ ...ready, backend: "syphon", outputAvailable: false, setupHint: hint }));
    const button = await screen.findByRole("button", { name: "テクスチャ共有" });
    expect(button).toHaveTextContent("Syphon");
    expect(button).toBeDisabled();
    expect(button).toHaveAccessibleDescription(hint);
    expect(button.getAttribute("aria-describedby")).toBeTruthy();
  });

  it("開始に失敗したらエラーを通知し OFF のままにする", async () => {
    const api = desktop(ready, {
      startTextureShare: vi.fn(async () => {
        throw "Spout の開始に失敗しました";
      }),
    });
    await renderTopBar(api);
    const user = userEvent.setup();
    await user.click(await screen.findByRole("button", { name: "テクスチャ共有" }));
    await waitFor(() =>
      expect(state().toasts).toContainEqual(expect.objectContaining({
        tone: "error",
        message: expect.stringContaining("Spout の開始に失敗しました"),
      })),
    );
    expect(toggle()).toHaveAttribute("aria-pressed", "false");
    expect(toggle()).not.toHaveAttribute("aria-busy", "true");
    expect(isOnAir(state().output)).toBe(false);
  });

  it("送信者名は検証され、正しい名前だけが localSettings に保存される", async () => {
    await resetStudio(desktop(ready));
    render(<SettingsModal onClose={() => {}} />);
    const user = userEvent.setup();
    const find = () => screen.queryByRole("region", { name: "テクスチャ共有" });
    // どのタブに置くかは SPEC が固定しないため、順に開いて探す
    for (const tab of ["出力", "映像", "一般", "外部連携"]) {
      if (find()) break;
      const control = screen.queryByRole("tab", { name: tab }) ?? screen.queryByRole("button", { name: tab });
      if (control) await user.click(control);
    }
    const section = screen.getByRole("region", { name: "テクスチャ共有" });
    const input = within(section).getByRole("textbox") as HTMLInputElement;
    const stored = () => Object.keys(localStorage).map((key) => localStorage.getItem(key)!).join("\n");
    const submit = async (value: string) => {
      fireEvent.change(input, { target: { value } });
      fireEvent.blur(input);
      const save = within(section).queryByRole("button", { name: /保存|適用/ });
      if (save && !(save as HTMLButtonElement).disabled) await user.click(save);
    };

    await submit("My Feed_1");
    await waitFor(() => expect(stored()).toContain("My Feed_1"));

    for (const invalid of ["", " padded ", "../cam", "a;b", "___", "日本語", "a".repeat(65)]) {
      await submit(invalid);
      expect(input, JSON.stringify(invalid)).toHaveAttribute("aria-invalid", "true");
      expect(input, JSON.stringify(invalid)).toHaveAccessibleDescription();
      expect(stored(), JSON.stringify(invalid)).toContain("My Feed_1");
    }

    await submit("a".repeat(64));
    await waitFor(() => expect(stored()).toContain("a".repeat(64)));
    expect(input).not.toHaveAttribute("aria-invalid", "true");
  });

  it("spout: と syphon: のターゲットが画面レイヤーのソース選択に出て、選ぶと source_id に入る", async () => {
    const targets = ["spout", "syphon"].map((prefix): VideoCaptureTarget => {
      const label = prefix === "spout" ? "Spout" : "Syphon";
      return {
        id: `${prefix}:Other App`,
        name: `${label}: Other App`,
        sourceSpec: `${prefix}:Other App`,
        kind: "screen",
      };
    });
    await resetStudio(desktop(ready, { listVideoTargets: async () => targets }));
    await state().addLayer("screen");
    await state().refreshVideoTargets();
    render(<Inspector />);
    const user = userEvent.setup();
    const sourceId = () => {
      const layer = currentSlide(state())!.layers.find((l) => l.id === state().selectedLayerId)!;
      return (layer.kind as { source_id: string }).source_id;
    };
    const select = () => screen.getByRole("combobox", { name: /ソース/ });
    for (const target of targets) {
      expect(await within(select()).findByRole("option", { name: target.name })).toHaveValue(target.sourceSpec);
    }
    for (const target of targets) {
      await user.selectOptions(select(), target.sourceSpec);
      await waitFor(() => expect(sourceId()).toBe(target.sourceSpec));
    }
  });

  it("テクスチャ共有中は isOnAir が真になる", async () => {
    await resetStudio(desktop(ready));
    expect(isOnAir(state().output)).toBe(false);
    await state().toggleTextureShare("Flat Stream");
    await state().pollOutput();
    expect(state().output?.textureShareLive).toBe(true);
    expect(isOnAir(state().output)).toBe(true);
    await state().toggleTextureShare();
    await state().pollOutput();
    expect(isOnAir(state().output)).toBe(false);
  });
});
