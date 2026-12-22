import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { StatusBar } from "../components/StatusBar";
import { createBrowserApi } from "../lib/browserEngine";
import type { StudioApi } from "../lib/studioApi";
import type { OutputStatus, StreamTargetStatus } from "../lib/types";
import { resetStudio, useStudio } from "../store/studio";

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

function target(id: string, patch: Partial<StreamTargetStatus> = {}): StreamTargetStatus {
  return {
    id,
    name: id,
    platform: "custom",
    orientation: "landscape",
    endpoint: "rtmp://127.0.0.1/live",
    width: 320,
    height: 180,
    video_bitrate_kbps: 3000,
    live: true,
    frames_written: 45,
    dropped_frames: 0,
    elapsed_ms: 1000,
    last_error: null,
    ...patch,
  };
}

/** 旧形のリテラル(再接続系の新フィールドを持たない) */
function legacyTarget(id: string, patch: Partial<StreamTargetStatus> = {}): StreamTargetStatus {
  const legacy = target(id, patch);
  expect(legacy).not.toHaveProperty("reconnecting");
  expect(legacy).not.toHaveProperty("reconnect_attempts");
  expect(legacy).not.toHaveProperty("next_retry_in_ms");
  return legacy;
}

/** frames は配信の送出フレーム、dropped は集約のドロップ数。total = frames + dropped */
async function renderBar(
  targets: StreamTargetStatus[],
  frames = 90,
  dropped = 0,
): Promise<HTMLElement> {
  const base = await api.getOutputStats();
  const output: OutputStatus = {
    ...base,
    recording: { ...base.recording, live: false, video_frames: 0, dropped_frames: 0 },
    streaming: {
      ...base.streaming,
      live: targets.some((t) => t.live || t.reconnecting),
      video_frames: frames,
      dropped_frames: dropped,
      elapsed_ms: 1000,
    },
    streamTargets: targets,
  };
  useStudio.setState({ output });
  render(<StatusBar />);
  return screen.getByRole("contentinfo", { name: "出力ステータス" });
}

const reconnectingTarget = (id: string, patch: Partial<StreamTargetStatus> = {}) =>
  target(id, {
    live: false,
    reconnecting: true,
    reconnect_attempts: 1,
    next_retry_in_ms: 1000,
    last_error: "Write failed",
    ...patch,
  });

// ---------------------------------------------------------------------------
// StatusBar: 再接続・ドロップ率警告
// ---------------------------------------------------------------------------

describe("E2 StatusBar 配信安定化", () => {
  it("StatusBar が再接続中のターゲット数を表示する", async () => {
    const bar = await renderBar([target("t1"), reconnectingTarget("t2")]);
    expect(bar).toHaveTextContent("再接続中 1");
    cleanup();

    const idle = await renderBar([target("t1"), target("t2")]);
    expect(idle).not.toHaveTextContent("再接続中");
  });

  it("再接続中のターゲットを配信エラーに数えない", async () => {
    const bar = await renderBar([
      target("t1"),
      reconnectingTarget("t2"),
      target("t3", {
        live: false,
        reconnecting: false,
        reconnect_attempts: 5,
        next_retry_in_ms: null,
        last_error: "Write failed",
      }),
    ]);
    expect(bar).toHaveTextContent("配信エラー 1");
    expect(bar).not.toHaveTextContent("配信エラー 2");
    expect(bar).toHaveTextContent("再接続中 1");
  });

  it("新フィールドのない旧ステータスでも従来表示になる", async () => {
    const bar = await renderBar([
      legacyTarget("t1"),
      legacyTarget("t2", { live: false, last_error: "Connection failed" }),
      legacyTarget("t3"),
    ]);
    expect(bar).toHaveTextContent(/LIVE\s+2\/3/);
    expect(bar).toHaveTextContent("配信エラー 1");
    expect(bar).not.toHaveTextContent("再接続中");
  });

  it("ドロップ率 5% ちょうどで警告し 5% 未満では出さない", async () => {
    // 5 / (95 + 5) = 5.0%
    const atThreshold = await renderBar([target("t1")], 95, 5);
    expect(atThreshold).toHaveTextContent("ドロップ率警告");
    cleanup();

    // 4 / (96 + 4) = 4.0%
    const below = await renderBar([target("t1")], 96, 4);
    expect(below).not.toHaveTextContent("ドロップ率警告");
  });

  it("フレーム数が 100 未満のときは警告しない", async () => {
    // 9 / (81 + 9) = 10% だが total が 90 で下限 100 未満
    const bar = await renderBar([target("t1")], 81, 9);
    expect(bar).not.toHaveTextContent("ドロップ率警告");
  });

  it("DROP 表示の文言は警告時も変わらない", async () => {
    // 20 / (90 + 20) = 18.2%
    const bar = await renderBar([target("t1"), target("t2")], 90, 20);
    expect(bar).toHaveTextContent("ドロップ率警告");
    expect(bar).toHaveTextContent(/DROP 20 \(18\.2%\)/);
  });
});
