// @vitest-environment node
// F4 契約テスト CT-01〜CT-02(SPEC §9.4)。
import { readFileSync } from "node:fs";
import { expect, it, vi } from "vitest";
import { createTauriApi } from "../lib/studioApi";
import { GUEST_FRAME_MAX_BASE64, GUEST_QUALITY } from "../lib/webrtcGuest";

const read = (path: string) => readFileSync(`${process.cwd()}/${path}`, "utf8");

it("ICE コマンドの登録と引数名が一致する", async () => {
  const handler = read("src-tauri/src/lib.rs").match(/tauri::generate_handler!\[([\s\S]*?)\]/)?.[1];
  expect(handler).toMatch(/\bcommands::set_signal_room_ice\b/);

  const signature = read("src-tauri/src/commands.rs")
    .match(/#\[tauri::command\]\s*pub (?:async )?fn set_signal_room_ice\(([^)]*)\)/)?.[1];
  const parameters = signature?.split(",").map((part) => part.trim()).filter(Boolean)
    .map((part) => part.split(":")[0]!.trim());
  expect(parameters).toEqual(["studio", "room_id", "ice_servers", "allow_relay"]);

  const invoke = vi.fn().mockResolvedValue(null);
  const api = createTauriApi(invoke);
  const servers = [{ urls: ["turn:turn.example.com"], username: "u", credential: "p" }];
  await api.setSignalRoomIce!("room-a", servers, true);
  expect(invoke.mock.calls).toStrictEqual([
    ["set_signal_room_ice", { roomId: "room-a", iceServers: servers, allowRelay: true }],
  ]);
});

it("フレーム上限が Rust と TypeScript で一致する", () => {
  const constant = (path: string, name: string) => {
    const found = read(path).match(new RegExp(`pub const ${name}: \\w+ = ([\\d_]+);`))?.[1];
    expect(found, name).toBeDefined();
    return Number(found!.replaceAll("_", ""));
  };
  const base64 = constant("src-tauri/src/engine/guest.rs", "MAX_GUEST_FRAME_BASE64");
  const width = constant("crates/flat-render/src/frame.rs", "GUEST_FRAME_MAX_WIDTH");
  const height = constant("crates/flat-render/src/frame.rs", "GUEST_FRAME_MAX_HEIGHT");
  expect([base64, width, height]).toEqual([4_000_000, 1920, 1080]);
  expect(GUEST_FRAME_MAX_BASE64).toBe(base64);

  // プロファイルの内部キー名には依存せず、数値の集合で照合する。
  const numbers = (value: unknown): number[] =>
    typeof value === "number" ? [value]
      : value && typeof value === "object" ? Object.values(value).flatMap(numbers) : [];
  expect(numbers(GUEST_QUALITY.fullhd)).toEqual(expect.arrayContaining([width, height]));
});
