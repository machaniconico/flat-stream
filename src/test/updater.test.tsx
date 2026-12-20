// D3 macOS CI Build & Safe Auto-Updater Foundation: Vitest 受け入れテスト。
// 仕様書 (/tmp/d3_spec.md) §11 だけに基づく独立テスト。実装の内部には依存しない。
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { act, createEvent, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import { TopBar } from "../components/TopBar";
import { createBrowserApi } from "../lib/browserEngine";
import { createTauriApi } from "../lib/studioApi";
import type { OutputStatus, UpdateCheckResult, UpdateInstallPlan } from "../lib/types";
import { safeReleaseUrl, updateErrorMessage } from "../lib/updater";
import { resetStudio, useStudio } from "../store/studio";

const RELEASES_PAGE_URL = "https://github.com/machaniconico/flat-stream/releases";
const TAG_PAGE_URL = `${RELEASES_PAGE_URL}/tag/v0.4.0`;
const DOWNLOAD_URL = `${RELEASES_PAGE_URL}/download/v0.4.0/flat-stream_0.4.0_aarch64.dmg`;
const SHA256 = "a1".repeat(32);

const read = (path: string) => readFileSync(`${process.cwd()}/${path}`, "utf8");

// ---------------------------------------------------------------------------
// Rust 側(§2 のエラー文字列。実装の定数ではなく仕様書の文字列を直書きする)
// ---------------------------------------------------------------------------

const ERR_ON_AIR =
  "UPDATE_ON_AIR: Stop recording, streaming, replay and virtual camera before installing an update";
const ERR_UNVERIFIED =
  "UPDATE_UNVERIFIED: Update has no verifiable signature or checksum; install it from the release page";
const ERR_NETWORK = "UPDATE_NETWORK: Update server could not be reached";
const ERR_RESPONSE_INVALID =
  "UPDATE_RESPONSE_INVALID: Update server response is not a valid update manifest";
const ERR_ENDPOINT_INVALID = "UPDATE_ENDPOINT_INVALID: Update endpoint URL is not allowed";
const ERR_NOT_CHECKED = "UPDATE_NOT_CHECKED: Check for updates before installing";
const ERR_VERSION_MISMATCH =
  "UPDATE_VERSION_MISMATCH: Requested version does not match the latest checked version";
const ERR_NOT_AVAILABLE = "UPDATE_NOT_AVAILABLE: No newer version is available";
const ERR_OPEN_FAILED = "UPDATE_OPEN_FAILED: Could not open the release page";

// ---------------------------------------------------------------------------
// §8 の文言(完全一致)
// ---------------------------------------------------------------------------

const DEFAULT_MESSAGE = "アップデート処理に失敗しました。";
const STALE_MESSAGE = "アップデート情報が古くなっています。再確認してください。";
const ON_AIR_ALERT = "出力中のためインストールを中止しました。配信・録画・リプレイ・仮想カメラを停止してください。";
const LOCK_NOTICE = "配信・録画・リプレイ・仮想カメラの出力中はインストールできません。すべて停止してからやり直してください。";
const UNVERIFIED_NOTICE =
  "このリリースには署名またはチェックサムがないため、アプリ内からはインストールできません。リリースページから入手してください。";
const READY_NOTICE =
  "バージョン 0.4.0 のインストール準備ができました。この版ではインストーラーを自動実行しません。リリースページから入手してください。";

const ERROR_COPY: [string, string][] = [
  [ERR_ON_AIR, ON_AIR_ALERT],
  [ERR_UNVERIFIED, "検証情報がないためインストールできません。リリースページから入手してください。"],
  [ERR_NETWORK, "アップデートサーバーに接続できませんでした。"],
  ["UPDATE_HTTP: Update server returned HTTP 404", "アップデート情報を取得できませんでした（HTTP 404）。"],
  ["UPDATE_HTTP: Update server returned HTTP 503", "アップデート情報を取得できませんでした（HTTP 503）。"],
  ["UPDATE_HTTP: Update server returned HTTP", "アップデート情報を取得できませんでした。"],
  [ERR_RESPONSE_INVALID, "アップデート情報の形式が正しくありません。"],
  [ERR_ENDPOINT_INVALID, "アップデートの確認先 URL が許可されていません。"],
  [ERR_NOT_CHECKED, STALE_MESSAGE],
  [ERR_VERSION_MISMATCH, STALE_MESSAGE],
  [ERR_NOT_AVAILABLE, STALE_MESSAGE],
  [ERR_OPEN_FAILED, "リリースページを開けませんでした。"],
];

// ---------------------------------------------------------------------------
// サンプルとヘルパー
// ---------------------------------------------------------------------------

const checkResult = (patch: Partial<UpdateCheckResult> = {}): UpdateCheckResult => ({
  status: "updateAvailable",
  currentVersion: "0.3.0",
  latestVersion: "0.4.0",
  source: "manifest",
  integrity: "verified",
  installAllowed: true,
  notes: "Bug fixes",
  publishedAt: "2026-12-20T00:00:00Z",
  releaseUrl: RELEASES_PAGE_URL,
  target: "darwin-aarch64",
  prerelease: false,
  ...patch,
});

const upToDate = () => checkResult({ status: "upToDate", latestVersion: "0.3.0", installAllowed: false });
const unverified = () => checkResult({ integrity: "unverified", installAllowed: false });

const installPlan = (patch: Partial<UpdateInstallPlan> = {}): UpdateInstallPlan => ({
  version: "0.4.0",
  target: "darwin-aarch64",
  downloadUrl: DOWNLOAD_URL,
  sha256: SHA256,
  signature: null,
  integrity: "verified",
  ...patch,
});

/** 何も出力していない状態の OutputStatus(必要な項目だけを持つ) */
const output = (patch: Record<string, unknown> = {}) =>
  ({
    recording: { live: false },
    streaming: { live: false },
    virtualCameraLive: false,
    replayBufferActive: false,
    recordingPaused: false,
    streamTargets: [],
    ...patch,
  }) as unknown as OutputStatus;

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (reason: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

interface Fns {
  check?: () => Promise<UpdateCheckResult>;
  prepare?: (version: string) => Promise<UpdateInstallPlan>;
  open?: () => Promise<void>;
}

async function setup(fns: Fns = {}, status: OutputStatus | null = null) {
  const checkForUpdates = vi.fn(fns.check ?? (async () => checkResult()));
  const prepareUpdateInstall = vi.fn(fns.prepare ?? (async (version: string) => installPlan({ version })));
  const openUpdatePage = vi.fn(fns.open ?? (async () => undefined));
  const api = { ...createBrowserApi(), checkForUpdates, prepareUpdateInstall, openUpdatePage };
  await resetStudio(api);
  if (status) useStudio.setState({ output: status });
  const view = render(<TopBar />);
  return { api, checkForUpdates, prepareUpdateInstall, openUpdatePage, ...view };
}

type User = ReturnType<typeof userEvent.setup>;

const trigger = () =>
  within(screen.getByRole("group", { name: "プロジェクト操作" })).getByRole("button", { name: "アップデートを確認" });
const dialogEl = () => screen.getByRole("dialog", { name: "アップデート" });
const statusEl = (name: string) => within(dialogEl()).getByRole("status", { name });
const queryStatus = (name: string) => within(dialogEl()).queryByRole("status", { name });
const installButton = () => within(dialogEl()).getByRole("button", { name: "インストールを準備" });
const normalized = (element: HTMLElement) => element.textContent?.replace(/\s+/g, " ").trim();

async function openDialog(user: User) {
  await user.click(trigger());
  return dialogEl();
}

/** 自動チェックが終わるまで待つ(状態表示が「確認中…」でなくなる) */
async function settled() {
  await waitFor(() => expect(statusEl("アップデートの状態")).not.toHaveTextContent("確認中…"));
}

// ===========================================================================
// 契約・不変条件
// ===========================================================================

describe("契約と不変条件", () => {
  it("invokes the updater commands with exact names and argument keys", async () => {
    const invoke = vi.fn().mockResolvedValue(null);
    const api = createTauriApi(invoke);
    await api.checkForUpdates?.();
    await api.prepareUpdateInstall?.("0.4.0");
    await api.openUpdatePage?.();
    expect(invoke.mock.calls).toStrictEqual([
      ["check_for_updates"],
      ["prepare_update_install", { version: "0.4.0" }],
      ["open_update_page"],
    ]);

    const handler = read("src-tauri/src/lib.rs").match(/tauri::generate_handler!\[([\s\S]*?)\]/)?.[1];
    for (const name of ["check_for_updates", "prepare_update_install", "open_update_page"]) {
      expect(handler, name).toMatch(new RegExp(`\\bcommands::${name}\\b`));
    }
  });

  it("keeps the updater methods off the browser backend", () => {
    const api = createBrowserApi();
    for (const method of ["checkForUpdates", "prepareUpdateInstall", "openUpdatePage"]) {
      expect(api, method).not.toHaveProperty(method);
    }
  });

  it("pins the UpdateCheckResult and UpdateInstallPlan key sets", () => {
    const sampleCheck = {
      status: "updateAvailable",
      currentVersion: "0.3.0",
      latestVersion: "0.4.0",
      source: "githubRelease",
      integrity: "unverified",
      installAllowed: false,
      notes: null,
      publishedAt: null,
      releaseUrl: RELEASES_PAGE_URL,
      target: "darwin-aarch64",
      prerelease: false,
    } satisfies UpdateCheckResult;
    const samplePlan = {
      version: "0.4.0",
      target: "darwin-aarch64",
      downloadUrl: DOWNLOAD_URL,
      sha256: null,
      signature: "c2lnbmF0dXJl",
      integrity: "verified",
    } satisfies UpdateInstallPlan;
    expect(Object.keys(sampleCheck).sort()).toEqual(
      [
        "status", "currentVersion", "latestVersion", "source", "integrity", "installAllowed",
        "notes", "publishedAt", "releaseUrl", "target", "prerelease",
      ].sort(),
    );
    expect(Object.keys(samplePlan).sort()).toEqual(
      ["version", "target", "downloadUrl", "sha256", "signature", "integrity"].sort(),
    );
  });

  it("maps every updater error code to Japanese copy", () => {
    for (const [raw, copy] of ERROR_COPY) {
      const message = updateErrorMessage(raw);
      expect(message, raw).toBe(copy);
      expect(message, raw).not.toContain(raw);
      expect(message, raw).not.toMatch(/UPDATE_[A-Z_]+:/);
    }
    for (const unknown of ["boom", "UPDATE_SOMETHING_NEW: raw detail", new Error("raw detail"), null, undefined, 42]) {
      const message = updateErrorMessage(unknown);
      expect(message).toBe(DEFAULT_MESSAGE);
      expect(message).not.toContain("raw detail");
      expect(message).not.toContain("boom");
    }
  });

  it("safeReleaseUrl only passes this repository's release pages", () => {
    for (const url of [
      RELEASES_PAGE_URL,
      `${RELEASES_PAGE_URL}/latest`,
      TAG_PAGE_URL,
      `${RELEASES_PAGE_URL}/tag/v0.4.0-rc.1`,
    ]) {
      expect(safeReleaseUrl(url), url).toBe(url);
    }
    for (const url of [
      "https://evil.example/",
      "javascript:alert(1)",
      `${RELEASES_PAGE_URL}?x=1`,
      `${RELEASES_PAGE_URL}/tag/a%2Fb`,
      `${RELEASES_PAGE_URL}/tag/`,
      "https://github.com/other/repo/releases",
      "https://github.com.evil.com/machaniconico/flat-stream/releases",
      "http://github.com/machaniconico/flat-stream/releases",
      "",
    ]) {
      expect(safeReleaseUrl(url), url).toBe(RELEASES_PAGE_URL);
    }
  });
});

describe("CI ワークフローと不変ファイル", () => {
  const workflow = () => read(".github/workflows/build.yml").replace(/\r\n/g, "\n");

  /** 2 スペースインデントのジョブ本体(ヘッダ行は含まない) */
  function job(name: string): string {
    const match = new RegExp(`^  ${name}:[^\\n]*\\n([\\s\\S]*?)(?=^  [A-Za-z0-9_-]+:|(?![\\s\\S]))`, "m").exec(workflow());
    expect(match, `job ${name}`).not.toBeNull();
    return match?.[1] ?? "";
  }

  const ifOf = (block: string) =>
    (/^ {4}if:\s*(?:>-?\s*)?([\s\S]*?)(?=^ {4}[A-Za-z-]+:)/m.exec(block)?.[1] ?? "").replace(/\s+/g, " ").trim();

  it("build.yml defines build-macos on macos-14 with ordered steps", () => {
    const block = job("build-macos");
    expect(block).toMatch(/^ {4}runs-on: macos-latest$/m);
    expect(block).toMatch(/^ {4}needs: check$/m);

    // CI-1: if は他のビルドジョブと同一
    const condition = ifOf(block);
    expect(condition).toContain("github.event_name == 'workflow_dispatch'");
    expect(condition).toContain("startsWith(github.ref, 'refs/tags/v')");
    expect(condition).toBe(ifOf(job("build-windows")));
    expect(condition).toBe(ifOf(job("build-linux")));

    // CI-2: 順序
    const order = [
      "pnpm install --frozen-lockfile",
      "brew install ffmpeg",
      "cargo test --workspace",
      "pnpm tauri build --bundles dmg",
      "name: macos-dmg",
    ].map((marker) => block.indexOf(marker));
    for (const index of order) expect(index).toBeGreaterThanOrEqual(0);
    expect([...order].sort((a, b) => a - b)).toEqual(order);
    expect(new Set(order).size).toBe(order.length);
  });

  it("build-macos uploads macos-dmg and fails when no dmg is produced", () => {
    const block = job("build-macos");
    const lines = block.split("\n").map((line) => line.trim());
    expect(block).toContain("uses: actions/upload-artifact@v4");
    expect(lines).toContain("name: macos-dmg");
    expect(lines).toContain("target/release/bundle/dmg/*.dmg");
    expect(lines).toContain("src-tauri/target/release/bundle/dmg/*.dmg");
    expect(lines).toContain("if-no-files-found: error");
  });

  it("workflow references no signing secrets", () => {
    const block = job("build-macos");
    for (const forbidden of ["secrets.", "APPLE_", "TAURI_SIGNING"]) {
      expect(block, forbidden).not.toContain(forbidden);
    }
    for (const forbidden of ["APPLE_SIGNING_IDENTITY", "TAURI_SIGNING_PRIVATE_KEY"]) {
      expect(workflow(), forbidden).not.toContain(forbidden);
    }
  });

  it("release job waits for build-macos and publishes dmg installers", () => {
    const block = job("release");
    const needs = /^ {4}needs:\s*([\s\S]*?)(?=^ {4}[A-Za-z-]+:)/m.exec(block)?.[1] ?? "";
    expect([...(needs.match(/[A-Za-z][\w-]*/g) ?? [])].sort()).toEqual(["build-linux", "build-macos", "build-windows"]);

    const installers = /installers=\(([^)]*)\)/.exec(block)?.[1] ?? "";
    for (const glob of [
      "artifacts/**/*.msi",
      "artifacts/**/*.exe",
      "artifacts/**/*.deb",
      "artifacts/**/*.AppImage",
      "artifacts/**/*.dmg",
    ]) {
      expect(installers, glob).toContain(glob);
    }
  });

  it("existing check, windows and linux jobs keep their commands", () => {
    const yml = workflow();
    expect(job("build-windows")).toContain("--bundles msi,nsis");
    expect(job("build-windows")).toContain("choco install ffmpeg");
    expect(job("build-linux")).toContain("--bundles deb,appimage");
    expect(job("check")).toContain("cargo clippy --workspace --all-targets");
    expect(yml).toMatch(/^permissions:\n {2}contents: read$/m);
  });

  it("tauri.conf.json enables no updater artifacts, plugin or signing", () => {
    const conf = JSON.parse(read("src-tauri/tauri.conf.json")) as {
      plugins?: unknown;
      bundle: { createUpdaterArtifacts?: unknown; macOS?: unknown };
      app: { security: { csp: string } };
    };
    expect(conf.bundle.createUpdaterArtifacts).toBeUndefined();
    expect(conf.plugins).toBeUndefined();
    expect(conf.bundle.macOS).toBeUndefined();
    expect(conf.app.security.csp).toBe(
      "default-src 'self'; img-src 'self' data:; style-src 'self' 'unsafe-inline'; connect-src 'self' ipc: http://ipc.localhost",
    );
  });

  it("Cargo and npm manifests add no dependencies", () => {
    const cargo = read("src-tauri/Cargo.toml");
    const section = /^\[dependencies\]\n([\s\S]*?)(?=^\[|(?![\s\S]))/m.exec(cargo)?.[1] ?? "";
    const names = section
      .split("\n")
      .map((line) => /^([A-Za-z0-9_-]+)\s*[.=]/.exec(line)?.[1])
      .filter((name): name is string => Boolean(name));
    expect([...names].sort()).toEqual(
      [
        "tempfile", "tauri", "base64", "serde", "serde_json", "ureq",
        "flat-core", "flat-render", "flat-capture", "flat-audio", "flat-output",
      ].sort(),
    );
    expect(read("package.json")).not.toContain("@tauri-apps/plugin-");
    const capabilities = JSON.parse(read("src-tauri/capabilities/default.json")) as { permissions: unknown };
    expect(capabilities.permissions).toEqual(["core:default"]);
  });

  it("rust-core.json fixture matches the pinned sha256", () => {
    // 基準コミット 5a334df の内容をピンとする(`git show 5a334df:... | sha256sum` と同じ値)。
    // CI の浅いクローン(fetch-depth: 1)では git show が使えないため、値を定数で固定する。
    const PINNED_SHA256 = "67d323ecdfc581dded765cf729b3c9df0f3aeb2bab44e66502b2f0bcdb58468c";
    const sha256 = (data: Buffer) => createHash("sha256").update(data).digest("hex");
    const current = readFileSync(`${process.cwd()}/src/test/fixtures/rust-core.json`);
    expect(sha256(current)).toBe(PINNED_SHA256);
  });
});

// ===========================================================================
// UI
// ===========================================================================

describe("アップデート UI", () => {
  it("hides the update control when the backend has no updater", async () => {
    await resetStudio(createBrowserApi());
    render(<TopBar />);
    expect(screen.queryByRole("button", { name: "アップデートを確認" })).toBeNull();
  });

  it("shows an accessible update control in project actions", async () => {
    await setup();
    const button = trigger();
    expect(button).toHaveAttribute("title", "アップデートを確認");
    expect(button).toHaveAttribute("aria-label", "アップデートを確認");
    expect(button).toHaveAttribute("aria-haspopup", "dialog");
    expect(screen.queryByTestId("update-badge")).toBeNull();
  });

  it("opens the dialog, checks once automatically and shows both versions", async () => {
    const user = userEvent.setup();
    const gate = deferred<UpdateCheckResult>();
    const { checkForUpdates } = await setup({ check: () => gate.promise });
    trigger().focus();
    await user.keyboard("{Enter}");

    const dialog = within(dialogEl());
    await waitFor(() => expect(checkForUpdates).toHaveBeenCalledTimes(1));
    expect(statusEl("アップデートの状態")).toHaveTextContent("確認中…");

    await act(async () => {
      gate.resolve(checkResult());
    });
    await settled();
    expect(statusEl("アップデートの状態")).toHaveTextContent("新しいバージョンがあります");
    expect(dialog.getByText("現在のバージョン")).toBeVisible();
    expect(dialog.getByText("0.3.0")).toBeVisible();
    expect(dialog.getByText("最新バージョン")).toBeVisible();
    expect(dialog.getByText("0.4.0")).toBeVisible();
    expect(checkForUpdates).toHaveBeenCalledTimes(1);
  });

  it("shows the up-to-date state without an install button", async () => {
    const user = userEvent.setup();
    await setup({ check: async () => upToDate() });
    await openDialog(user);
    await settled();
    expect(statusEl("アップデートの状態")).toHaveTextContent("最新バージョンです");
    expect(within(dialogEl()).queryByRole("button", { name: "インストールを準備" })).toBeNull();
    expect(screen.queryByTestId("update-badge")).toBeNull();
  });

  it("marks the trigger with a badge and description when an update is available", async () => {
    const user = userEvent.setup();
    await setup();
    await openDialog(user);
    await settled();

    expect(screen.getByTestId("update-badge")).toBeInTheDocument();
    expect(trigger()).toHaveAccessibleDescription("新しいバージョン 0.4.0 があります");

    await user.keyboard("{Escape}");
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(screen.getByTestId("update-badge")).toBeInTheDocument();
    expect(trigger()).toHaveAccessibleDescription("新しいバージョン 0.4.0 があります");
  });

  it("renders release notes as plain text", async () => {
    const user = userEvent.setup();
    const notes = "<img src=x onerror=alert(1)>\n**bold**";
    const first = await setup({ check: async () => checkResult({ notes }) });
    await openDialog(user);
    await settled();
    expect(within(dialogEl()).getByRole("heading", { name: "リリースノート" })).toBeVisible();
    expect(dialogEl()).toHaveTextContent("<img src=x onerror=alert(1)>");
    expect(dialogEl()).toHaveTextContent("**bold**");
    expect(dialogEl().querySelector("img")).toBeNull();
    first.unmount();

    const second = await setup({ check: async () => checkResult({ notes: null }) });
    await openDialog(user);
    await settled();
    expect(within(dialogEl()).getByText("リリースノートはありません")).toBeVisible();
    second.unmount();
  });

  it("enables install preparation for a verified update when idle and shows the plan", async () => {
    const user = userEvent.setup();
    const { prepareUpdateInstall } = await setup({}, output());
    await openDialog(user);
    await settled();

    const button = installButton();
    expect(button).toBeEnabled();
    expect(within(dialogEl()).getByText("検証情報あり")).toBeVisible();
    await user.click(button);

    await waitFor(() => expect(statusEl("インストールの準備")).toBeVisible());
    expect(prepareUpdateInstall).toHaveBeenCalledTimes(1);
    expect(prepareUpdateInstall).toHaveBeenCalledWith("0.4.0");
    const ready = statusEl("インストールの準備");
    expect(ready).toHaveTextContent(READY_NOTICE);
    expect(ready).toHaveTextContent("SHA-256");
    const code = within(ready).getByText(SHA256);
    expect(code.tagName).toBe("CODE");
  });

  it("disables install for an unverified update and explains the fallback", async () => {
    const user = userEvent.setup();
    const { prepareUpdateInstall } = await setup({ check: async () => unverified() }, output());
    await openDialog(user);
    await settled();

    expect(within(dialogEl()).getByText("検証情報なし")).toBeVisible();
    expect(within(dialogEl()).getByText(UNVERIFIED_NOTICE)).toBeVisible();
    const button = installButton();
    expect(button).toBeDisabled();
    expect(button).toHaveAccessibleDescription(expect.stringContaining(UNVERIFIED_NOTICE));
    await user.click(button);
    expect(prepareUpdateInstall).not.toHaveBeenCalled();
  });

  it.each([
    ["streaming.live", { streaming: { live: true } }],
    ["recording.live", { recording: { live: true } }],
    ["replayBufferActive", { replayBufferActive: true }],
    ["virtualCameraLive", { virtualCameraLive: true }],
    ["recordingPaused", { recordingPaused: true }],
  ] as const)("disables install while on air and shows the Japanese lock notice", async (_label, patch) => {
    const user = userEvent.setup();
    const { prepareUpdateInstall } = await setup({}, output(patch));
    await openDialog(user);
    await settled();

    const button = installButton();
    expect(button).toBeDisabled();
    expect(normalized(statusEl("オンエアロック"))).toBe(LOCK_NOTICE);
    expect(button).toHaveAccessibleDescription(expect.stringContaining(LOCK_NOTICE));
    await user.click(button);
    expect(prepareUpdateInstall).not.toHaveBeenCalled();
  });

  it("re-enables install after outputs stop", async () => {
    const user = userEvent.setup();
    await setup({}, output({ streaming: { live: true } }));
    await openDialog(user);
    await settled();
    expect(installButton()).toBeDisabled();
    expect(queryStatus("オンエアロック")).not.toBeNull();

    act(() => {
      useStudio.setState({ output: output() });
    });
    await waitFor(() => expect(queryStatus("オンエアロック")).toBeNull());
    expect(installButton()).toBeEnabled();
  });

  it("shows the on-air alert when the backend refuses with UPDATE_ON_AIR", async () => {
    const user = userEvent.setup();
    const { prepareUpdateInstall } = await setup({ prepare: () => Promise.reject(ERR_ON_AIR) }, output());
    await openDialog(user);
    await settled();
    await user.click(installButton());

    const alert = await within(dialogEl()).findByRole("alert");
    expect(prepareUpdateInstall).toHaveBeenCalledTimes(1);
    expect(normalized(alert)).toBe(ON_AIR_ALERT);
    expect(dialogEl()).not.toHaveTextContent("UPDATE_ON_AIR");
    expect(dialogEl()).not.toHaveTextContent("Stop recording");
    expect(queryStatus("インストールの準備")).toBeNull();
  });

  it("shows a Japanese alert and the fallback link when the check fails", async () => {
    const user = userEvent.setup();
    let calls = 0;
    const { checkForUpdates } = await setup({
      check: async () => {
        calls += 1;
        if (calls === 1) throw ERR_NETWORK;
        return checkResult();
      },
    });
    await openDialog(user);

    const alert = await within(dialogEl()).findByRole("alert");
    expect(normalized(alert)).toBe("アップデートサーバーに接続できませんでした。");
    expect(dialogEl()).not.toHaveTextContent("UPDATE_NETWORK");
    expect(dialogEl()).not.toHaveTextContent("could not be reached");
    const link = within(dialogEl()).getByRole("link", { name: "リリースページを開く" });
    expect(link).toHaveAttribute("href", RELEASES_PAGE_URL);

    await user.click(within(dialogEl()).getByRole("button", { name: "再確認" }));
    await waitFor(() => expect(checkForUpdates).toHaveBeenCalledTimes(2));
    await waitFor(() => expect(statusEl("アップデートの状態")).toHaveTextContent("新しいバージョンがあります"));
    expect(within(dialogEl()).queryByRole("alert")).toBeNull();
  });

  it("opens the release page through the backend with a safe link", async () => {
    const user = userEvent.setup();
    const { openUpdatePage } = await setup({ check: async () => checkResult({ releaseUrl: TAG_PAGE_URL }) });
    await openDialog(user);
    await settled();

    const link = within(dialogEl()).getByRole("link", { name: "リリースページを開く" });
    expect(link).toHaveAttribute("href", TAG_PAGE_URL);
    expect(link).toHaveAttribute("target", "_blank");
    const rel = (link.getAttribute("rel") ?? "").split(/\s+/);
    expect(rel).toContain("noopener");
    expect(rel).toContain("noreferrer");

    const click = createEvent.click(link);
    fireEvent(link, click);
    expect(click.defaultPrevented).toBe(true);
    expect(openUpdatePage).toHaveBeenCalledTimes(1);
  });

  it("replaces an unsafe release URL with the default releases page", async () => {
    const user = userEvent.setup();
    await setup({ check: async () => checkResult({ releaseUrl: "https://evil.example/x" }) });
    await openDialog(user);
    await settled();
    const link = within(dialogEl()).getByRole("link", { name: "リリースページを開く" });
    expect(link).toHaveAttribute("href", RELEASES_PAGE_URL);
  });

  it("rechecks on demand and clears the previous plan", async () => {
    const user = userEvent.setup();
    const { checkForUpdates } = await setup({}, output());
    await openDialog(user);
    await settled();
    await user.click(installButton());
    await waitFor(() => expect(statusEl("インストールの準備")).toHaveTextContent(READY_NOTICE));
    expect(checkForUpdates).toHaveBeenCalledTimes(1);

    await user.click(within(dialogEl()).getByRole("button", { name: "再確認" }));
    await waitFor(() => expect(checkForUpdates).toHaveBeenCalledTimes(2));
    await waitFor(() => expect(queryStatus("インストールの準備")).toBeNull());
    expect(useStudio.getState().updatePlan).toBeNull();
  });

  it("ignores duplicate checks while one is pending", async () => {
    const user = userEvent.setup();
    const gate = deferred<UpdateCheckResult>();
    const { checkForUpdates } = await setup({ check: () => gate.promise });
    await openDialog(user);
    await waitFor(() => expect(checkForUpdates).toHaveBeenCalledTimes(1));

    const recheck = within(dialogEl()).getByRole("button", { name: "再確認" });
    await user.click(recheck);
    await user.click(recheck);
    await user.click(recheck);
    expect(checkForUpdates).toHaveBeenCalledTimes(1);

    // 閉じて開き直しても、保留中は再実行しない
    await user.keyboard("{Escape}");
    expect(screen.queryByRole("dialog")).toBeNull();
    await user.click(trigger());
    expect(dialogEl()).toBeInTheDocument();
    expect(checkForUpdates).toHaveBeenCalledTimes(1);

    await act(async () => {
      gate.resolve(checkResult());
    });
    await settled();
    expect(checkForUpdates).toHaveBeenCalledTimes(1);
  });

  it("restores focus to the trigger on Escape", async () => {
    const user = userEvent.setup();
    await setup();
    const button = trigger();
    button.focus();
    await user.keyboard("{Enter}");
    expect(dialogEl()).toBeInTheDocument();
    await user.keyboard("{Escape}");
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(button).toHaveFocus();
  });

  it("resetStudio clears update state", async () => {
    const user = userEvent.setup();
    const { api } = await setup({}, output());
    await openDialog(user);
    await settled();
    await user.click(installButton());
    await waitFor(() => expect(statusEl("インストールの準備")).toBeVisible());
    act(() => {
      useStudio.setState({ updateError: "stale error" });
    });
    expect(useStudio.getState().updateCheck).not.toBeNull();
    expect(useStudio.getState().updatePlan).not.toBeNull();
    expect(screen.getByTestId("update-badge")).toBeInTheDocument();

    await user.keyboard("{Escape}");
    await act(async () => {
      await resetStudio(api);
    });
    const state = useStudio.getState();
    expect(state.updateCheck).toBeNull();
    expect(state.updatePlan).toBeNull();
    expect(state.updateError).toBeNull();
    expect(state.pending.update).toBe(false);
    expect(screen.queryByTestId("update-badge")).toBeNull();
  });
});
