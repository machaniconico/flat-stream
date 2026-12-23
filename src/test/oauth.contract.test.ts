// @vitest-environment node
// F1 OAuth の IPC・ソース契約(SPEC §7.3 AC-102〜AC-106)。
import { existsSync, readdirSync, readFileSync } from "node:fs";
import { describe, expect, it, vi } from "vitest";
import { createBrowserApi } from "../lib/browserEngine";
import { createTauriApi } from "../lib/studioApi";
import fixture from "./fixtures/rust-core.json";

const read = (path: string) => readFileSync(`${process.cwd()}/${path}`, "utf8");
const camel = (value: string) => value.replace(/_(\w)/g, (_, c: string) => c.toUpperCase());

const METHODS = [
  "getOauthStatus",
  "setOauthClient",
  "beginOauthLogin",
  "cancelOauthLogin",
  "logoutOauth",
  "fetchOauthStreamKey",
  "connectChatWithOauth",
] as const;

const oauthSources = (): string[] => {
  const files = ["src-tauri/src/oauth.rs"];
  const dir = `${process.cwd()}/src-tauri/src/oauth`;
  if (existsSync(dir)) {
    for (const file of readdirSync(dir, { recursive: true, encoding: "utf8" })) {
      if (file.endsWith(".rs")) files.push(`src-tauri/src/oauth/${file}`);
    }
  }
  return files.map(read);
};

describe("OAuth 契約", () => {
  it("OAuth コマンド 7 件が登録され引数名が一致する", async () => {
    const table: [command: string, args: string[]][] = [
      ["get_oauth_status", []],
      ["set_oauth_client", ["config"]],
      ["begin_oauth_login", ["provider"]],
      ["cancel_oauth_login", []],
      ["logout_oauth", ["provider"]],
      ["fetch_oauth_stream_key", ["provider", "streamId"]],
      ["connect_chat_with_oauth", ["provider"]],
    ];
    const registered = [...read("src-tauri/src/lib.rs").matchAll(/commands::(\w+)/g)].map((m) => m[1]!);
    const source = read("src-tauri/src/commands.rs");
    const parameters = new Map<string, string[]>();
    for (const match of source.matchAll(
      /#\[tauri::command(?:\([^)]*\))?\]\s*pub (?:async )?fn (\w+)\(([\s\S]*?)\)\s*(?:->|\{)/g,
    )) {
      const names = match[2]!
        .split(/,(?![^<]*>)/)
        .map((part) => part.trim())
        .filter(Boolean)
        .map((part) => part.split(":")[0]!.trim())
        .filter((name) => name !== "studio")
        .map(camel);
      parameters.set(match[1]!, names);
    }
    for (const [command, args] of table) {
      expect(registered, command).toContain(command);
      expect([...(parameters.get(command) ?? ["<未定義>"])].sort(), command).toEqual([...args].sort());
    }

    const invoke = vi.fn().mockResolvedValue(null);
    const api = createTauriApi(invoke) as unknown as Record<string, (...a: unknown[]) => Promise<unknown>>;
    const config = { provider: "youtube", clientId: "id" };
    await api.getOauthStatus!();
    await api.setOauthClient!(config);
    await api.beginOauthLogin!("youtube");
    await api.cancelOauthLogin!();
    await api.logoutOauth!("twitch");
    await api.fetchOauthStreamKey!("twitch");
    await api.fetchOauthStreamKey!("youtube", "s2");
    await api.connectChatWithOauth!("youtube");

    const calls = invoke.mock.calls as [string, object?][];
    expect(calls.map(([command, args]) => [command, args ?? {}])).toEqual([
      ["get_oauth_status", {}],
      ["set_oauth_client", { config }],
      ["begin_oauth_login", { provider: "youtube" }],
      ["cancel_oauth_login", {}],
      ["logout_oauth", { provider: "twitch" }],
      ["fetch_oauth_stream_key", { provider: "twitch", streamId: null }],
      ["fetch_oauth_stream_key", { provider: "youtube", streamId: "s2" }],
      ["connect_chat_with_oauth", { provider: "youtube" }],
    ]);
    expect(calls[5]![1]).toStrictEqual({ provider: "twitch", streamId: null });
  });

  it("OAuth 関連ソースに println / eprintln / dbg がない", () => {
    for (const source of oauthSources()) {
      expect(source).not.toMatch(/\b(?:e?print(?:ln)?|dbg)!/);
    }
  });

  it("秘密を持つ型が Debug を derive していない", () => {
    const sources = oauthSources();
    for (const name of ["OAuthClientRequest", "OAuthStreamKey"]) {
      const pattern = new RegExp(`\\bstruct ${name}\\b`);
      const source = sources.find((text) => pattern.test(text));
      expect(source, name).toBeDefined();
      const before = source!.slice(0, source!.search(pattern));
      const attributes = before.slice(Math.max(before.lastIndexOf("}"), before.lastIndexOf(";")) + 1);
      expect(attributes, name).toContain("#[");
      expect(attributes, name).not.toMatch(/derive\([^)]*\bDebug\b/);
    }
  });

  it("ブラウザ版 API は OAuth メソッドを持たない", () => {
    const api = createBrowserApi() as unknown as Record<string, unknown>;
    for (const method of METHODS) expect(api[method], method).toBeUndefined();
  });

  it("プリセット fixture に OAuth 関連キーがない", () => {
    const keys: string[] = [];
    const walk = (value: unknown) => {
      if (!value || typeof value !== "object") return;
      for (const [key, child] of Object.entries(value)) {
        keys.push(key);
        walk(child);
      }
    };
    walk(fixture);
    expect(keys.length).toBeGreaterThan(0);
    expect(keys.filter((key) => /oauth|token/i.test(key))).toEqual([]);
  });
});
