// @vitest-environment node
// F2 (S7) 受け入れテスト: Rust と FE の契約(AC-97〜AC-99)。
import { readdirSync, readFileSync } from "node:fs";
import { describe, expect, it, vi } from "vitest";
import { createBrowserApi } from "../lib/browserEngine";
import { filterDefaults } from "../lib/scene";
import { createTauriApi } from "../lib/studioApi";

const read = (path: string) => readFileSync(`${process.cwd()}/${path}`, "utf8");
const camel = (value: string) => value.replace(/_(\w)/g, (_, c: string) => c.toUpperCase());

// モジュール分割に依存しないよう、ディレクトリ内の Rust ソースをまとめて読む
const rustSources = (dir: string): string =>
  readdirSync(`${process.cwd()}/${dir}`, { recursive: true, encoding: "utf8" })
    .filter((file) => file.endsWith(".rs"))
    .map((file) => read(`${dir}/${file}`))
    .join("\n");

function rustStruct(source: string, name: string): string[] {
  const match = source.match(new RegExp(`((?:#\\[[^\\n]*\\]\\s*)*)pub struct ${name}\\s*\\{([\\s\\S]*?)\\n\\}`));
  expect(match, `struct ${name}`).not.toBeNull();
  expect(match![1], name).toContain("rename_all = \"camelCase\"");
  return [...match![2]!.matchAll(/^\s*(?:pub )?(\w+)\s*:/gm)].map((m) => camel(m[1]!));
}

function tsInterface(name: string): string[] {
  const match = read("src/lib/types.ts").match(
    new RegExp(`(?:interface ${name}\\b[^{]*|type ${name}\\s*=\\s*)\\{([\\s\\S]*?)\\n\\}`),
  );
  expect(match, `TS ${name}`).not.toBeNull();
  return [...match![1]!.matchAll(/(?:^|;)\s*(\w+)\??\s*:/gm)].map((m) => m[1]!);
}

describe("F2 契約", () => {
  it("テクスチャ共有の 3 コマンドが登録され、引数名が一致する", async () => {
    const registered = [...read("src-tauri/src/lib.rs").matchAll(/commands::(\w+)/g)].map((m) => m[1]!);
    const commands = read("src-tauri/src/commands.rs");
    const parameters = (command: string) => {
      const match = commands.match(
        new RegExp(`#\\[tauri::command(?:\\([^)]*\\))?\\]\\s*pub (?:async )?fn ${command}\\(([\\s\\S]*?)\\)\\s*(?:->|\\{)`),
      );
      expect(match, command).not.toBeNull();
      return match![1]!
        .split(/,(?![^<]*>)/)
        .map((part) => part.trim())
        .filter(Boolean)
        .map((part) => part.split(":")[0]!.trim())
        .filter((name) => name !== "studio")
        .map(camel);
    };

    const invoke = vi.fn().mockResolvedValue(null);
    const api = createTauriApi(invoke);
    await api.getTextureShareCapability();
    await api.startTextureShare("Flat Stream");
    await api.startTextureShare(null);
    await api.stopTextureShare();

    expect(invoke.mock.calls.map((call) => call[0])).toEqual([
      "get_texture_share_capability",
      "start_texture_share",
      "start_texture_share",
      "stop_texture_share",
    ]);
    expect(invoke.mock.calls[1]![1]).toEqual({ name: "Flat Stream" });
    expect(invoke.mock.calls[2]![1]).toEqual({ name: null });
    for (const [command, args] of invoke.mock.calls as [string, object?][]) {
      expect(registered, command).toContain(command);
      expect(Object.keys(args ?? {}), command).toEqual(parameters(command));
    }
  });

  it("OutputStatus と TextureShareCapability のキーが Rust の serde 名と一致する", async () => {
    const tauri = rustSources("src-tauri/src");
    const status = rustStruct(tauri, "OutputStatus");
    const typed = read("src/lib/types.ts");
    for (const key of ["textureShareLive", "textureShareName"]) {
      expect(status).toContain(key);
      expect(typed).toMatch(new RegExp(`\\b${key}\\?\\s*:`));
    }

    const capability = rustStruct(
      `${rustSources("crates/flat-capture/src")}\n${tauri}`,
      "TextureShareCapability",
    ).sort();
    expect(capability).toEqual(
      ["backend", "defaultName", "inputAvailable", "outputAvailable", "setupHint"],
    );
    expect(tsInterface("TextureShareCapability").sort()).toEqual(capability);
    expect(Object.keys(await createBrowserApi().getTextureShareCapability()).sort()).toEqual(capability);
  });

  it("background_removal の既定値が Rust と FE で一致する", () => {
    const model = rustSources("crates/flat-core/src");
    const variant = model.match(/\n\s*BackgroundRemoval\s*\{([\s\S]*?)\n\s*\},/);
    expect(variant, "BackgroundRemoval").not.toBeNull();

    const value = (body: string): string | number => {
      const text = body.match(/"([^"]*)"/);
      if (text) return text[1]!;
      const constant = model.match(new RegExp(`const ${body.trim()}\\s*:[^=]*=\\s*([^;]+);`));
      return parseFloat(constant ? constant[1]! : body);
    };
    const rust: Record<string, string | number> = {};
    for (const [, fn, field] of variant![1]!.matchAll(
      /#\[serde\(default(?:\s*=\s*"(\w+)")?\)\]\s*(\w+)\s*:/g,
    )) {
      if (fn) {
        const body = model.match(new RegExp(`fn ${fn}\\(\\)[^{]*\\{\\s*([^}]*?)\\s*\\}`));
        expect(body, fn).not.toBeNull();
        rust[field!] = value(body![1]!);
      } else {
        expect(field, "引数なしの default は mode のみ").toBe("mode");
        const fallback = model.match(/enum BackgroundMode\s*\{[\s\S]*?#\[default\]\s*(\w+)/);
        rust[field!] = fallback![1]!.toLowerCase();
      }
    }

    const expected = {
      mode: "transparent",
      strength: 1,
      edge_feather: 0.25,
      temporal_smoothing: 0.5,
      background_blur: 0.5,
      background_color: "#00b140",
    };
    expect(rust).toEqual(expected);
    expect(filterDefaults.background_removal).toEqual({ type: "background_removal", ...expected });
  });
});
