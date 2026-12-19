// @vitest-environment node
import { beforeEach, describe, expect, it } from "vitest";
import { createBrowserApi } from "../lib/browserEngine";
import { emptyProject } from "../lib/presets";
import { parseProject, serializeProject } from "../lib/projectJson";
import {
  MAX_STREAM_TARGETS,
  STREAM_PLATFORMS,
  streamUrlBaseForStorage,
  validStreamTargetId,
} from "../lib/streamPlatforms";
import type { StreamOrientation, StreamPlatform, StreamTargetRequest } from "../lib/types";
import type { StudioApi } from "../lib/studioApi";

// 仕様書(A1)のエラー文言。id 以外の入力値を含めない。
const E1 = "At least one stream target is required";
const E2 = "At least one enabled stream target is required";
const E3 = "At most 4 stream targets are supported";
const E4 = "Stream target id must be 1-64 characters of A-Z, a-z, 0-9, '-' or '_'";
const E13 = "Output is already running";
const E5 = (id: string) => `Duplicate stream target id '${id}'`;
const E7 = (id: string) => `Stream target '${id}' requires a stream URL`;
const E8 = (id: string) => `Stream target '${id}' requires a stream key`;
const E9 = (id: string) => `Stream target '${id}' has an invalid stream URL`;
const E10 = (id: string, platform: StreamPlatform, orientation: StreamOrientation) =>
  `Stream target '${id}': ${platform} does not support ${orientation} output`;
const E15 = (id: string) => `Unknown stream target '${id}'`;

/** 拒否理由を Error / 文字列のどちらでも文字列に揃える */
async function rejection(promise: Promise<unknown>): Promise<string> {
  try {
    await promise;
  } catch (e) {
    return e instanceof Error ? e.message : String(e);
  }
  throw new Error("promise was expected to reject");
}

function req(
  n: number,
  orientation: StreamOrientation = "landscape",
  patch: Partial<StreamTargetRequest> = {},
): StreamTargetRequest {
  return {
    id: `t${n}`,
    platform: "custom",
    name: `Target ${n}`,
    orientation,
    enabled: true,
    url_base: "rtmp://127.0.0.1/live",
    stream_key: `KEY_t${n}`,
    ...patch,
  };
}

let api: StudioApi;

beforeEach(() => {
  api = createBrowserApi();
});

describe("A1 multi stream engine (browser)", () => {
  it("11 種のプリセットが仕様表の URL・向きと一致する", () => {
    expect(MAX_STREAM_TARGETS).toBe(4);
    const table: [string, string, readonly string[]][] = [
      ["youtube", "rtmp://a.rtmp.youtube.com/live2", ["landscape"]],
      ["youtube_shorts", "rtmp://a.rtmp.youtube.com/live2", ["portrait"]],
      ["twitch", "rtmp://live.twitch.tv/app", ["landscape"]],
      ["tiktok", "", ["portrait"]],
      ["kick", "", ["landscape"]],
      ["niconico", "", ["landscape"]],
      ["twitcasting", "", ["landscape", "portrait"]],
      ["x", "", ["landscape"]],
      ["facebook", "rtmps://live-api-s.facebook.com:443/rtmp", ["landscape"]],
      ["bilibili", "", ["landscape"]],
      ["custom", "", ["landscape", "portrait"]],
    ];
    expect(STREAM_PLATFORMS.map((p) => p.id)).toEqual(table.map(([id]) => id));
    for (const [index, [id, urlBase, orientations]] of table.entries()) {
      const preset = STREAM_PLATFORMS[index]!;
      expect(preset.id).toBe(id);
      expect(preset.urlBase).toBe(urlBase);
      expect([...preset.orientations]).toEqual(orientations);
      expect(preset.keyRequired).toBe(id !== "custom");
      expect(preset.label.length).toBeGreaterThan(0);
    }
    const labels = Object.fromEntries(STREAM_PLATFORMS.map((p) => [p.id, p.label]));
    expect(labels.youtube).toBe("YouTube Live");
    expect(labels.youtube_shorts).toBe("YouTube Shorts Live");
    expect(labels.tiktok).toBe("TikTok LIVE");
    expect(labels.niconico).toBe("ニコニコ生放送");
    expect(labels.twitcasting).toBe("ツイキャス");
    expect(labels.facebook).toBe("Facebook Live");
    expect(labels.custom).toBe("カスタム RTMP/RTMPS/SRT");
  });

  it("streamUrlBaseForStorage がキー・クエリ・認証情報を落とす", () => {
    const table: [string, string][] = [
      ["rtmp://a.rtmp.youtube.com/live2/abcd-1234", "rtmp://a.rtmp.youtube.com/live2"],
      ["rtmps://live-api-s.facebook.com:443/rtmp/", "rtmps://live-api-s.facebook.com:443/rtmp"],
      ["rtmp://user:pw@host/app/key?token=1", "rtmp://host/app"],
      ["srt://relay.example:9000?streamid=abc&passphrase=secret", "srt://relay.example:9000"],
      ["https://example.com/x", ""],
      ["", ""],
    ];
    for (const [input, output] of table) {
      expect(streamUrlBaseForStorage(input), input).toBe(output);
      // 冪等
      expect(streamUrlBaseForStorage(output), `idempotent ${output}`).toBe(output);
    }
    // 前後の空白は trim、スキームは小文字化、# 以降は捨てる
    expect(streamUrlBaseForStorage("  RTMP://host.example/app/key#frag  ")).toBe("rtmp://host.example/app");
    expect(streamUrlBaseForStorage("rtmp://host")).toBe("rtmp://host");
    expect(streamUrlBaseForStorage("rtmp://host:0/app")).toBe("");
    expect(streamUrlBaseForStorage("rtmp://host:65536/app")).toBe("");
    expect(streamUrlBaseForStorage("rtmp:///app")).toBe("");
    expect(streamUrlBaseForStorage("rtmp://ho st/app")).toBe("");
  });

  it("横と縦のターゲットを同時に開始し個別ステータスを返す", async () => {
    const dual = (await api.getProject()).dual_canvas;
    const started = await api.startMultiStream([
      req(1, "landscape"),
      req(2, "landscape"),
      req(3, "portrait"),
      req(4, "portrait"),
    ]);
    expect(started.map((s) => s.id).sort()).toEqual(["t1", "t2", "t3", "t4"]);
    for (const status of started) {
      expect(status.live).toBe(true);
      expect(status.last_error).toBeNull();
      expect(status.endpoint).toBe("rtmp://127.0.0.1/live");
      const landscape = status.orientation === "landscape";
      const expected = landscape ? dual.landscape : dual.portrait;
      expect([status.width, status.height]).toEqual([expected.width, expected.height]);
    }
    const output = await api.getOutputStats();
    expect(output.streaming.live).toBe(true);
    expect((output.streamTargets ?? []).map((s) => s.id).sort()).toEqual(["t1", "t2", "t3", "t4"]);
    await api.stopStreaming();
  });

  it("空・有効 0 件・5 件以上・重複 ID を Rust と同じ文言で拒否する", async () => {
    expect(await rejection(api.startMultiStream([]))).toBe(E1);
    expect(
      await rejection(
        api.startMultiStream([req(1, "landscape", { enabled: false }), req(2, "portrait", { enabled: false })]),
      ),
    ).toBe(E2);
    expect(await rejection(api.startMultiStream([1, 2, 3, 4, 5].map((n) => req(n))))).toBe(E3);
    const withDisabled = [1, 2, 3, 4, 5].map((n) => req(n, "landscape", { enabled: n !== 5 }));
    expect(await rejection(api.startMultiStream(withDisabled))).toBe(E3);
    expect(await rejection(api.startMultiStream([req(1), req(2, "portrait", { id: "t1" })]))).toBe(E5("t1"));
    expect(
      await rejection(api.startMultiStream([req(1), req(2, "portrait", { id: "t1", enabled: false })])),
    ).toBe(E5("t1"));
    expect(await rejection(api.startMultiStream([req(1, "landscape", { id: "bad id" })]))).toBe(E4);
    expect(validStreamTargetId("a")).toBe(true);
    expect(validStreamTargetId("a".repeat(64))).toBe(true);
    expect(validStreamTargetId("a".repeat(65))).toBe(false);
    expect(validStreamTargetId("")).toBe(false);
    expect(validStreamTargetId("a/b")).toBe(false);
    expect(validStreamTargetId("あ")).toBe(false);
    // 拒否された呼び出しは何も開始しない
    const output = await api.getOutputStats();
    expect(output.streamTargets ?? []).toEqual([]);
    expect(output.streaming.live).toBe(false);
  });

  it("不正 URL とキー未入力を入力値を含まない文言で拒否する", async () => {
    const noUrl = req(1, "landscape", { url_base: undefined, stream_key: undefined });
    expect(await rejection(api.startMultiStream([noUrl]))).toBe(E7("t1"));
    expect(
      await rejection(api.startMultiStream([req(1, "landscape", { url_base: "", stream_key: undefined })])),
    ).toBe(E7("t1"));

    for (const platform of ["youtube", "twitch", "facebook"] as const) {
      const missing = req(1, "landscape", { platform, stream_key: "" });
      expect(await rejection(api.startMultiStream([missing])), platform).toBe(E8("t1"));
    }

    const invalid = [
      "http://example.com/x",
      "rtmp:///app",
      "rtmp://host.example:0/app",
      "rtmp://host.example/app#frag",
      "rtmp://host.example/app key",
    ];
    for (const url of invalid) {
      const message = await rejection(
        api.startMultiStream([req(1, "landscape", { url_base: undefined, stream_key: undefined, url })]),
      );
      expect(message, url).toBe(E9("t1"));
      expect(message).not.toContain("example");
      expect(message).not.toContain("frag");
    }

    // custom の rtmp://127.0.0.1/live はキー無しで開始できる
    const ok = await api.startMultiStream([req(1, "landscape", { stream_key: undefined })]);
    expect(ok[0]!.live).toBe(true);
    await api.stopStreaming();
  });

  it("プラットフォームが対応しない向きを拒否する", async () => {
    expect(
      await rejection(api.startMultiStream([req(1, "portrait", { platform: "twitch" })])),
    ).toBe(E10("t1", "twitch", "portrait"));
    expect(
      await rejection(api.startMultiStream([req(1, "landscape", { platform: "youtube_shorts" })])),
    ).toBe(E10("t1", "youtube_shorts", "landscape"));

    const started = await api.startMultiStream([
      req(1, "landscape", { platform: "twitcasting" }),
      req(2, "portrait", { platform: "twitcasting" }),
      req(3, "landscape", { platform: "custom" }),
      req(4, "portrait", { platform: "custom" }),
    ]);
    expect(started).toHaveLength(4);
    await api.stopStreaming();
  });

  it("配信中の二重起動と単一配信との同時起動を拒否する", async () => {
    await api.startMultiStream([req(1), req(2, "portrait")]);
    expect(await rejection(api.startMultiStream([req(3)]))).toBe(E13);
    expect(await rejection(api.startStreaming("rtmp://127.0.0.1/live/single"))).toBe(E13);
    const output = await api.getOutputStats();
    expect((output.streamTargets ?? []).map((s) => s.id).sort()).toEqual(["t1", "t2"]);
    await api.stopStreaming();

    // 単一配信が live のときはマルチを拒否
    await api.startStreaming("rtmp://127.0.0.1/live/single");
    expect(await rejection(api.startMultiStream([req(1)]))).toBe(E13);
    expect((await api.getOutputStats()).streamTargets ?? []).toEqual([]);
    await api.stopStreaming();
  });

  it(".invalid ホストのターゲットだけが失敗し他は LIVE を維持する", async () => {
    await api.startMultiStream([
      req(1),
      req(2, "portrait", { url_base: "rtmp://bad.invalid/live" }),
      req(3, "landscape"),
    ]);
    // 最初の統計更新で失敗が反映される
    const first = await api.getOutputStats();
    const second = await api.getOutputStats();
    for (const output of [first, second]) {
      const byId = new Map((output.streamTargets ?? []).map((s) => [s.id, s]));
      expect(byId.get("t2")?.live).toBe(false);
      expect(byId.get("t2")?.last_error).toBe("Connection failed");
      expect(byId.get("t1")?.live).toBe(true);
      expect(byId.get("t1")?.last_error).toBeNull();
      expect(byId.get("t3")?.live).toBe(true);
      expect(output.streaming.live).toBe(true);
    }
    await api.stopStreaming();
  });

  it("stopStreamTarget は対象だけを止め、最後の 1 件で idle に戻る", async () => {
    await api.startMultiStream([req(1), req(2, "portrait")]);
    expect(await rejection(api.stopStreamTarget("nope"))).toBe(E15("nope"));

    const stopped = await api.stopStreamTarget("t1");
    expect(stopped.id).toBe("t1");
    expect(stopped.live).toBe(false);
    const afterFirst = await api.getOutputStats();
    expect((afterFirst.streamTargets ?? []).map((s) => s.id)).toEqual(["t2"]);
    expect(afterFirst.streaming.live).toBe(true);
    // 停止済み id の再指定も不明扱い
    expect(await rejection(api.stopStreamTarget("t1"))).toBe(E15("t1"));

    await api.stopStreamTarget("t2");
    const idle = await api.getOutputStats();
    expect(idle.streamTargets ?? []).toEqual([]);
    expect(idle.streaming.live).toBe(false);
    // idle に戻れば再開始できる
    const again = await api.startMultiStream([req(5)]);
    expect(again[0]!.live).toBe(true);
    await api.stopStreaming();
  });

  it("stopStreaming は全ターゲットを止めて streamTargets を空にする", async () => {
    await api.startMultiStream([req(1), req(2, "portrait"), req(3)]);
    await api.getOutputStats();
    const stats = await api.stopStreaming();
    expect(stats).toBeTruthy();
    expect(typeof stats.video_frames).toBe("number");
    expect(stats.live).toBe(false);
    const output = await api.getOutputStats();
    expect(output.streamTargets ?? []).toEqual([]);
    expect(output.streaming.live).toBe(false);
  });

  it("集約 streaming 統計が live ターゲットを反映する", async () => {
    await api.startMultiStream([req(1), req(2, "portrait"), req(3, "landscape", { url_base: "rtmp://x.invalid/live" })]);
    await api.getOutputStats();
    const output = await api.getOutputStats();
    const targets = output.streamTargets ?? [];
    expect(targets).toHaveLength(3);
    expect(targets.filter((s) => s.live)).toHaveLength(2);
    // any
    expect(output.streaming.live).toBe(true);
    // 合計
    expect(output.streaming.video_frames).toBe(targets.reduce((sum, s) => sum + s.frames_written, 0));
    expect(output.streaming.dropped_frames).toBe(targets.reduce((sum, s) => sum + s.dropped_frames, 0));
    // max
    expect(output.streaming.elapsed_ms).toBe(Math.max(...targets.map((s) => s.elapsed_ms)));
    expect(output.streamingError ?? null).toBeNull();
    await api.stopStreaming();

    // 全滅
    await api.startMultiStream([
      req(1, "landscape", { url_base: "rtmp://a.invalid/live" }),
      req(2, "portrait", { url_base: "rtmp://b.invalid/live" }),
    ]);
    await api.getOutputStats();
    const dead = await api.getOutputStats();
    expect((dead.streamTargets ?? []).every((s) => !s.live && s.last_error)).toBe(true);
    expect(dead.streaming.live).toBe(false);
    expect(dead.streamingError).toBe("All stream targets failed");
    await api.stopStreaming();
  });

  it("ステータスとエラーにストリームキーが含まれない", async () => {
    const secrets = ["SECRETKEY_A", "SECRETKEY_B", "SECRETKEY_C", "SECRETKEY_D"];
    const messages: string[] = [];

    messages.push(
      await rejection(
        api.startMultiStream([
          req(1, "landscape", { url_base: undefined, stream_key: undefined, url: "rtmp://user:pw@host:0/app/SECRETKEY_A?token=SECRETKEY_B" }),
        ]),
      ),
    );
    messages.push(
      await rejection(
        api.startMultiStream([req(1, "landscape", { platform: "twitch", stream_key: "" }), req(2, "portrait", { stream_key: "SECRETKEY_C" })]),
      ),
    );
    messages.push(await rejection(api.startMultiStream([req(1, "portrait", { platform: "twitch", stream_key: "SECRETKEY_D" })])));

    await api.startMultiStream([
      req(1, "landscape", { url_base: "rtmp://bad.invalid/live", stream_key: "SECRETKEY_A" }),
      req(2, "portrait", { stream_key: "SECRETKEY_B" }),
      req(3, "landscape", { url_base: undefined, stream_key: undefined, url: "srt://relay.example:9000?streamid=SECRETKEY_C&passphrase=SECRETKEY_D" }),
    ]);
    await api.getOutputStats();
    const output = await api.getOutputStats();
    const rendered = JSON.stringify(output);
    messages.push(
      await rejection(api.startMultiStream([req(9, "landscape", { stream_key: "SECRETKEY_A" })])),
    );
    messages.push(await rejection(api.stopStreamTarget("SECRETKEY_B")));
    const stopped = await api.stopStreaming();
    messages.push(JSON.stringify(stopped));

    for (const secret of secrets) {
      expect(rendered, secret).not.toContain(secret);
      for (const message of messages) {
        expect(message, `${secret} in ${message}`).not.toContain(secret);
      }
    }
    expect(rendered).not.toContain("passphrase");
    expect(rendered).not.toContain("streamid");
    expect(rendered).not.toContain("user:pw");
    const endpoints = (output.streamTargets ?? []).map((s) => s.endpoint);
    expect(endpoints).toContain("srt://relay.example:9000");
    expect(endpoints).toContain("rtmp://127.0.0.1/live");
  });

  it("stream_targets を許可キーだけで読み込み stream_key を捨てる", () => {
    const base = JSON.parse(serializeProject(emptyProject()));
    base.stream_targets = [
      {
        id: "main",
        platform: "youtube",
        name: "メイン\u0007配信",
        url_base: "rtmp://user:pw@a.rtmp.youtube.com/live2/LEAKED_KEY?token=LEAKED_TOKEN",
        orientation: "landscape",
        enabled: true,
        video_bitrate_kbps: 5000,
        stream_key: "LEAKED_STREAM_KEY",
        url: "rtmp://a.rtmp.youtube.com/live2/LEAKED_URL_TAIL",
        key: "LEAKED_KEY_FIELD",
        extra: "LEAKED_EXTRA",
      },
      {
        id: "bad-platform",
        platform: "unknown_platform",
        name: "x",
        url_base: "",
        orientation: "portrait",
        enabled: false,
      },
      {
        id: "wrong-orientation",
        platform: "twitch",
        name: "y",
        url_base: "rtmp://live.twitch.tv/app",
        orientation: "portrait",
        enabled: true,
      },
    ];
    const project = parseProject(JSON.stringify(base));
    const targets = project.stream_targets ?? [];
    expect(targets.map((t) => t.id)).toEqual(["main", "bad-platform", "wrong-orientation"]);
    expect(targets[0]!.url_base).toBe("rtmp://a.rtmp.youtube.com/live2");
    expect(targets[0]!.name).not.toContain("\u0007");
    expect(targets[0]!.video_bitrate_kbps).toBe(5000);
    expect(targets[1]!.platform).toBe("custom");
    expect(targets[2]!.orientation).toBe("landscape");

    const out = serializeProject(project);
    for (const leaked of ["LEAKED", "stream_key", "\"url\"", "\"key\"", "extra", "user:pw"]) {
      expect(out, leaked).not.toContain(leaked);
    }
    const reparsed = JSON.parse(out);
    expect(Object.keys(reparsed.stream_targets[0]).sort()).toEqual(
      ["enabled", "id", "name", "orientation", "platform", "url_base", "video_bitrate_kbps"].sort(),
    );
  });

  it("空の stream_targets は書き出さない", () => {
    const base = JSON.parse(serializeProject(emptyProject()));
    base.stream_targets = [];
    const project = parseProject(JSON.stringify(base));
    const out = serializeProject(project);
    expect(out).not.toContain("stream_targets");
    expect(JSON.parse(out)).not.toHaveProperty("stream_targets");

    // 無指定でも同じ
    delete base.stream_targets;
    expect(serializeProject(parseProject(JSON.stringify(base)))).not.toContain("stream_targets");

    // 書き出し位置は macros の直後
    base.stream_targets = [
      { id: "a", platform: "custom", name: "A", url_base: "rtmp://h/app", orientation: "landscape", enabled: true },
    ];
    const keys = Object.keys(JSON.parse(serializeProject(parseProject(JSON.stringify(base)))));
    const macros = keys.indexOf("macros");
    if (macros >= 0) {
      expect(keys.indexOf("stream_targets")).toBe(macros + 1);
    } else {
      expect(keys).toContain("stream_targets");
    }
  });

  it("5 件目以降と重複 ID を読み込み時に落とす", () => {
    const base = JSON.parse(serializeProject(emptyProject()));
    const target = (id: string, name: string) => ({
      id,
      platform: "custom",
      name,
      url_base: "rtmp://h/app",
      orientation: "landscape",
      enabled: true,
    });
    base.stream_targets = [
      target("a", "first-a"),
      target("a", "dup-a"),
      target("bad id", "invalid"),
      target("b", "b"),
      target("c", "c"),
      target("d", "d"),
      target("e", "e"),
      target("f", "f"),
    ];
    const targets = parseProject(JSON.stringify(base)).stream_targets ?? [];
    expect(targets.length).toBeLessThanOrEqual(MAX_STREAM_TARGETS);
    expect(new Set(targets.map((t) => t.id)).size).toBe(targets.length);
    expect(targets.map((t) => t.id)).toEqual(["a", "b", "c", "d"]);
    expect(targets[0]!.name).toBe("first-a");
  });
});
