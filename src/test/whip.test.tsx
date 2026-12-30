import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { useState } from "react";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { StreamModal } from "../components/Modals";
import { StatusBar } from "../components/StatusBar";
import { createBrowserApi } from "../lib/browserEngine";
import { buildDiagnosticBundle, type DiagnosticBundleInput } from "../lib/diagnostics";
import { parseProject, serializeProject } from "../lib/projectJson";
import { createTauriApi } from "../lib/studioApi";
import { validStreamUrl } from "../lib/streamUrl";
import type { OutputStats, OutputStatus, StreamTarget, StreamTargetRequest, StreamTargetStatus } from "../lib/types";
import { installWhipMediaBridge, type WhipMediaControl } from "../lib/whipMedia";
import { hasWhipScheme, normalizeWhipEndpoint, validateWhipBearer } from "../lib/whipUrl";
import { resetStudio, useStudio } from "../store/studio";

const tauri = vi.hoisted(() => ({ invoke: vi.fn(), listen: vi.fn() }));
vi.mock("@tauri-apps/api/core", async (importOriginal) => ({
  ...await importOriginal<typeof import("@tauri-apps/api/core")>(), invoke: tauri.invoke,
}));
vi.mock("@tauri-apps/api/event", async (importOriginal) => ({
  ...await importOriginal<typeof import("@tauri-apps/api/event")>(), listen: tauri.listen,
}));

const TOKEN = "UiS7-bearer.+/=";
const ENCODED_TOKEN = encodeURIComponent(TOKEN);
const OTHER_TOKEN = "UiS7-disabled-key";
const RESOURCE = "UiS7-opaque-resource";
const ENCODED_RESOURCE = "%55iS7-opaque-resource";
const LOCATION = `../whip/resource/${ENCODED_RESOURCE}?opaque=UiS7-query-secret`;
const TAGGED = "whips://ingest.example.test/v1/publish";
const RAW = " HTTPS://INGEST.Example.Test/v1/publish ";
const LEGACY = "rtmps://legacy.example.test/live/control";
const INVALID_ENDPOINT = "Invalid WHIP endpoint URL";
const INVALID_BEARER = "Invalid WHIP Bearer token";
const UNAVAILABLE = "WHIP output is unavailable";
const SAFE_FAILURE = "WHIP media transport failed";
const SAFE_EXPORT = "Could not export a safe diagnostic bundle";
const AVAILABILITY = "WHIP を使用するには、WebRTC に対応したデスクトップ環境が必要です。";
const SERVER = "WHIP エンドポイント URL";
const BEARER = "Bearer トークン（任意・保存しません）";
const HINT = "HTTPS を使用してください。HTTP はループバックのみ使用できます。";
const SHOW = "Bearer トークンを表示";
const HIDE = "Bearer トークンを隠す";
const CUSTOM = "カスタム RTMP/RTMPS/SRT/WHIP";
const state = useStudio.getState;
const FIXED_TIME = 1_700_000_000_000;
const FIXTURES = {
  "rust-core.json": "67d323ecdfc581dded765cf729b3c9df0f3aeb2bab44e66502b2f0bcdb58468c",
  "stream-health-diagnostic-v1.json": "cc054984b7ffe378e85e8685f31fd4b7c3d2edc69840752416f1dea38097b9f5",
};

let browser: ReturnType<typeof createBrowserApi>;
let idle: OutputStatus;

beforeEach(async () => {
  localStorage.clear();
  sessionStorage.clear();
  tauri.invoke.mockReset().mockResolvedValue(null);
  tauri.listen.mockReset();
  browser = createBrowserApi({ now: () => FIXED_TIME });
  idle = await browser.getOutputStats();
  await resetStudio(browser);
});

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

function noLeaks(value: unknown, secrets: readonly string[]) {
  const text = typeof value === "string" ? value : JSON.stringify(value) ?? "";
  for (const secret of secrets) {
    expect(text, "synthetic WHIP data leaked").not.toContain(secret);
    expect(text, "encoded synthetic WHIP data leaked").not.toContain(encodeURIComponent(secret));
  }
}

function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((complete) => { resolve = complete; });
  return { promise, resolve };
}

function definition(id: string, url_base: string, enabled = true): StreamTarget {
  return { id, name: `Destination ${id}`, platform: "custom", orientation: "landscape", enabled, url_base };
}

function request(id: string, url: string, stream_key?: string): StreamTargetRequest {
  return { id, name: `Destination ${id}`, platform: "custom", orientation: "landscape", enabled: true, url, stream_key };
}

function statusRow(id: string, name: string, patch: Partial<StreamTargetStatus> = {}): StreamTargetStatus {
  return {
    id, name, platform: "custom", orientation: "landscape", endpoint: "whips://[REDACTED]",
    width: 160, height: 90, frames_written: 90, dropped_frames: 5, elapsed_ms: 1000,
    video_bitrate_kbps: 2000, live: true, last_error: null, ...patch,
  };
}

async function capability(available: boolean | undefined) {
  const caps = await browser.getSystemCapabilities();
  act(() => useStudio.setState({
    capabilities: { ...caps, whipAvailable: available, streamingAvailable: false, ffmpegAvailable: false },
  }));
}

function ModalHarness() {
  const [open, setOpen] = useState(false);
  return <>
    <button onClick={() => setOpen(true)}>GO LIVE</button>
    {open && <StreamModal onClose={() => setOpen(false)} />}
  </>;
}

const opener = () => screen.getByRole("button", { name: "GO LIVE" });
const dialog = () => screen.getByRole("dialog", { name: "配信を開始" });
const modal = () => within(dialog());
const field = (label: string, inside = modal()) => inside.getByLabelText<HTMLInputElement>(label, { selector: "input" });
const button = (name: string) => modal().getByRole("button", { name });
const submit = () => button("配信を開始する");
const change = (input: HTMLInputElement, value: string) => fireEvent.change(input, { target: { value } });
const mode = (name: "単一配信" | "同時配信") =>
  modal().queryByRole("radio", { name }) ?? modal().queryByRole("tab", { name }) ?? button(name);
const liveStats = (): OutputStats => ({
  ...idle.streaming, live: true, started_at_ms: FIXED_TIME, video_frames: 90,
  actual_fps: 30, actual_bitrate_kbps: 2000, dropped_frames: 5,
});

async function openWhip() {
  const user = userEvent.setup();
  render(<ModalHarness />);
  await user.click(opener());
  await user.click(button("WHIP"));
  return user;
}

it("normalizes pasted WHIP endpoints only through the explicit WHIP helper", async () => {
  const maxHost = ["a".repeat(63), "b".repeat(63), "c".repeat(63), "d".repeat(61)].join(".");
  const good = [
    [RAW, TAGGED],
    ["\uFEFF\u3000HTTp://LOCALHOST:08080/take/ ", "whip://localhost:8080/take/"],
    ["http://127.0.0.1", "whip://127.0.0.1/"],
    ["http://[::1]:65535/", "whip://[::1]:65535/"],
    [" WhIP://LOCALHOST:80/a//B/%41/ ", "whip://localhost:80/a//B/%41/"],
    ["WhIpS://EXAMPLE.test:00443", "whips://example.test:443/"],
    ["whips://192.0.2.7/live", "whips://192.0.2.7/live"],
    ["https://[0:0:0:0:0:FFFF:192.0.2.1]", "whips://[::ffff:c000:201]/"],
    ["whips://[1:0:0:2:0:0:3:4]", "whips://[1::2:0:0:3:4]/"],
    ["whips://[1:2:3:4:5:6:0:8]", "whips://[1:2:3:4:5:6:0:8]/"],
    [`whips://${maxHost}/a!$&'()*+,;=:@~_-.`, `whips://${maxHost}/a!$&'()*+,;=:@~_-.`],
  ] as const;
  for (const [input, url] of good) {
    expect(normalizeWhipEndpoint(input), input).toStrictEqual({ ok: true, url });
    expect(validStreamUrl(url), url).toBe(true);
  }
  expect(hasWhipScheme(" \uFEFFwHiPs://bad_host?")).toBe(true);
  expect(hasWhipScheme("https://example.com/x")).toBe(false);
  const forbiddenLoopback = [
    "127.0.0.2", "127.1", "2130706433", "0177.0.0.1", "0x7f000001",
    "[0:0:0:0:0:0:0:1]", "[::ffff:127.0.0.1]", "localhost.example.test", "example.test", "localhost.",
  ];
  const bad = [
    ...forbiddenLoopback.flatMap((host) => [`whip://${host}/x`, `http://${host}/x`]),
    "https://", "whips:/example.com/x", "http:example.com/x", "https:///example.com/x",
    "//example.com/x", "file://example.com/x", LEGACY, "srt://example.test:9000",
    "whips://-a.test/x", "whips://a-.test/x", "whips://a_b.test/x", "whips://a..test/x",
    "whips://example.test./x", "whips://127.1/x", "whips://0177.0.0.1/x", "whips://2130706433/x",
    "whips://0x7f000001/x", "whips://a.123/x", "whips://a.0x/x", "whips://a.0xF/x",
    `whips://${maxHost}e/x`, `whips://${"a".repeat(64)}.test/x`,
    "whips://::1/x", "whips://[::1%25eth0]/x", "whips://[:::1]/x",
    "whips://example.test:0/x", "whips://example.test:65536/x", "whips://example.test:+80/x",
    "whips://example.test:0x50/x", "whips://example.test:８０/x", "whips://example.test:/x",
    "https://user:pass@example.com/x", "whips://@example.com/x", "whips://user@@example.com/x",
    "https://example.com/x?secret=1", "whips://example.com/x?", "https://example.com/x#frag", "whips://example.com/x#",
    "whips://example.com/a b", "whips://example.com/a\tb", "whips://example.com/a\rb",
    "whips://example.com/a\u0000b", "whips://example.com/a\u007Fb", "whips://example.com/a\u0085b",
    "whips://example.com/a\\b", "whips://example.com/雪", "whips://éxample.com/x",
    "whips://example.com/a%2", "whips://example.com/a%GG", "whips://example.com/a%00",
    "whips://example.com/a%7F", "whips://example.com/a%5c", "whips://example.com/a%2f",
    "whips://example.com/a/./b", "whips://example.com/a/../b", "whips://example.com/a/%2e/b",
    "whips://example.com/a/.%2E/b", "whips://example.com/a|b", "\u0085whips://example.com/x",
  ];
  for (const input of bad) {
    expect(normalizeWhipEndpoint(input), input).toStrictEqual({ ok: false, field: "server", message: INVALID_ENDPOINT });
    if (hasWhipScheme(input)) expect(validStreamUrl(input), input).toBe(false);
  }
  for (const input of ["https://example.com/x", "http://localhost/x"]) {
    expect(validStreamUrl(input)).toBe(false);
    await expect(browser.startStreaming(input)).rejects.toThrow("Invalid RTMP or SRT URL");
  }
});

it("keeps WHIP credentials and URL suffix secrets out of project JSON", async () => {
  const fixtureBytes = () => Object.entries(FIXTURES).map(([path, hash]) => {
    const bytes = readFileSync(`${process.cwd()}/src/test/fixtures/${path}`);
    expect(createHash("sha256").update(bytes).digest("hex")).toBe(hash);
    return bytes;
  });
  const before = fixtureBytes();
  const project = JSON.parse(serializeProject(await browser.getProject()));
  project.output.rtmp_url = "WhIpS://UiS7-user:UiS7-password@EXAMPLE.TEST:00443/api/a/?auth=UiS7-query-secret#UiS7-fragment";
  project.stream_targets = [
    {
      ...definition("one", "whip://UiS7-other@LOCALHOST:08080/a//B?x=UiS7-second-query#UiS7-second-fragment"),
      stream_key: TOKEN,
    },
    { ...definition("bad", "whip://127.1/x"), stream_key: OTHER_TOKEN },
  ];
  const input = JSON.stringify(project);
  const imported = parseProject(input);
  const expected = "whips://example.test:443/api/a/";
  const check = (text: string) => {
    const value = JSON.parse(text);
    expect(value.output.rtmp_url).toBe(expected);
    expect(value.stream_targets.map((row: StreamTarget) => row.url_base)).toEqual(["whip://localhost:8080/a//B", ""]);
    for (const row of value.stream_targets) expect(row).not.toHaveProperty("stream_key");
    noLeaks(text, [TOKEN, OTHER_TOKEN, "UiS7-user", "UiS7-password", "UiS7-other", "UiS7-query-secret", "UiS7-fragment", "UiS7-second-query", "UiS7-second-fragment"]);
    expect(text).not.toMatch(/"bearer(?:_token|Token)?"\s*:/);
  };
  check(serializeProject(imported));
  check(serializeProject(project));
  await browser.importProjectJson(input);
  check(await browser.exportProjectJson());
  expect((await browser.getProject()).output.rtmp_url).toBe(expected);
  project.output.rtmp_url = "whip://127.1/x";
  expect(JSON.parse(serializeProject(parseProject(JSON.stringify(project)))).output.rtmp_url).toBeNull();
  expect(fixtureBytes()).toEqual(before);
});

it("invokes single WHIP and multi WHIP without altering legacy command payloads", async () => {
  const api = createTauriApi(tauri.invoke);
  const targets = [request("whip", TAGGED, TOKEN), request("legacy", LEGACY)];
  await api.startStreaming(LEGACY);
  await api.startWhipStreaming(TAGGED, TOKEN);
  await api.startWhipStreaming(TAGGED);
  await api.startWhipStreaming(null);
  await api.startMultiStream(targets);
  await api.stopStreaming();
  expect(tauri.invoke.mock.calls).toStrictEqual([
    ["start_streaming", { url: LEGACY }],
    ["start_whip_streaming", { url: TAGGED, bearerToken: TOKEN }],
    ["start_whip_streaming", { url: TAGGED, bearerToken: null }],
    ["start_whip_streaming", { url: null, bearerToken: null }],
    ["start_multi_stream", { targets }],
    ["stop_streaming"],
  ]);
  const args = tauri.invoke.mock.calls[4]![1].targets as StreamTargetRequest[];
  expect(args[0]?.stream_key).toBe(TOKEN);
  expect(new URL(args[0]!.url!).username).toBe("");
  noLeaks(args[0]!.url, [TOKEN]);
  const read = (path: string) => readFileSync(`${process.cwd()}/src-tauri/src/${path}`, "utf8");
  const handlers = read("lib.rs").match(/(?:tauri::)?generate_handler!\s*\[([\s\S]*?)\]/g) ?? [];
  expect(handlers.join("\n")).toMatch(/\bcommands::start_whip_streaming\b/);
  const parameters = new Map<string, string[]>();
  for (const match of read("commands.rs").matchAll(
    /#\[tauri::command(?:\([^)]*\))?\]\s*pub (?:async )?fn (\w+)\(([\s\S]*?)\)\s*(?:->|\{)/g,
  )) {
    parameters.set(match[1]!, match[2]!.split(/,(?![^<]*>)/).map((part) => part.trim())
      .filter(Boolean).map((part) => part.split(":")[0]!.trim()));
  }
  expect(parameters.get("start_streaming")).toEqual(["studio", "url"]);
  expect(parameters.get("start_whip_streaming")).toEqual(["studio", "url", "bearer_token"]);
  expect(parameters.get("start_multi_stream")).toEqual(["studio", "targets"]);
  expect(parameters.get("stop_streaming")).toEqual(["studio"]);
});

it("browser recognizes tagged WHIP but reports it unavailable without changing output", async () => {
  expect((await browser.getSystemCapabilities()).whipAvailable).toBe(false);
  const before = await browser.getOutputStats();
  const project = await browser.exportProjectJson();
  for (const tagged of [TAGGED, "whip://127.0.0.1:8080/publish"]) {
    expect(validStreamUrl(tagged)).toBe(true);
    await expect(browser.startWhipStreaming(tagged, TOKEN)).rejects.toThrow(UNAVAILABLE);
    await expect(browser.startStreaming(tagged)).rejects.toThrow(UNAVAILABLE);
    await expect(browser.startMultiStream([request("legacy", LEGACY), request("whip", tagged, TOKEN)]))
      .rejects.toThrow(UNAVAILABLE);
    expect(await browser.getOutputStats()).toStrictEqual(before);
    expect(await browser.exportProjectJson()).toBe(project);
  }
  expect(before.streamTargets).toEqual([]);
  await expect(browser.startStreaming("https://example.com/x")).rejects.toThrow(/Invalid RTMP/);
  await expect(browser.startStreaming("whip://example.com/x")).rejects.toThrow(/Invalid.*URL/);
  expect(await browser.getOutputStats()).toStrictEqual(before);
});

it("shows a masked accessible Bearer control and submits a normalized WHIP URL", async () => {
  await capability(true);
  const launch = vi.spyOn(browser, "startWhipStreaming").mockResolvedValue(liveStats());
  const legacy = vi.spyOn(browser, "startStreaming");
  const user = await openWhip();
  const server = field(SERVER);
  const bearer = field(BEARER);
  expect(server).toHaveAttribute("id", "stream-server");
  expect(server).toHaveAttribute("placeholder", "https://example.com/whip");
  expect(server).toHaveAccessibleDescription(HINT);
  expect(modal().getByText(HINT)).toHaveAttribute("id", "whip-endpoint-hint");
  expect(bearer).toHaveAttribute("id", "stream-bearer");
  expect(bearer).toHaveAttribute("type", "password");
  expect(bearer).toHaveAttribute("autocomplete", "off");
  expect(bearer).toHaveAttribute("spellcheck", "false");
  expect(modal().queryByLabelText(/ストリームキー|レイテンシ|Stream ID|パスフレーズ/)).not.toBeInTheDocument();
  expect(server.compareDocumentPosition(bearer) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  await user.click(bearer);
  await user.paste(TOKEN);
  expect(bearer).toHaveValue(TOKEN);
  await user.tab();
  expect(button(SHOW)).toHaveFocus();
  expect(button(SHOW)).toHaveAttribute("type", "button");
  expect(button(SHOW)).toHaveAttribute("aria-controls", "stream-bearer");
  await user.keyboard("{Enter}");
  expect(button(HIDE)).toHaveFocus();
  expect(bearer).toHaveAttribute("type", "text");
  await user.keyboard(" ");
  expect(bearer).toHaveAttribute("type", "password");
  expect(launch).not.toHaveBeenCalled();
  change(server, RAW);
  await user.click(submit());
  await waitFor(() => expect(screen.queryByRole("dialog", { name: "配信を開始" })).not.toBeInTheDocument());
  expect(launch.mock.calls).toStrictEqual([[TAGGED, TOKEN]]);
  expect(legacy).not.toHaveBeenCalled();
  noLeaks(await browser.exportProjectJson(), [TOKEN]);
});

it("focuses WHIP validation errors and blocks the unavailable form", async () => {
  await capability(true);
  const launch = vi.spyOn(browser, "startWhipStreaming").mockResolvedValue(liveStats());
  const user = await openWhip();
  const server = field(SERVER);
  const token = field(BEARER);
  const invalid = async (input: HTMLInputElement, message: string) => {
    await user.click(submit());
    expect(input).toHaveFocus();
    expect(input).toHaveAttribute("aria-invalid", "true");
    expect(input).toHaveAccessibleDescription(expect.stringContaining(message));
    expect(modal().getByRole("alert")).toHaveTextContent(message);
    expect(launch).not.toHaveBeenCalled();
  };
  change(server, "http://remote.example.test/whip");
  await invalid(server, INVALID_ENDPOINT);
  change(server, RAW);
  change(token, "Bearer pasted-prefix");
  await invalid(token, INVALID_BEARER);
  const collision = "UiS7collision";
  const reflected = `whips://ingest.example.test/%2555iS7collision`;
  expect(validateWhipBearer(collision, reflected)).toStrictEqual({ ok: false, field: "bearer", message: INVALID_BEARER });
  for (const invalidToken of ["a\rb", "abc def", "é", "abc=def", "x".repeat(4097)]) {
    expect(validateWhipBearer(invalidToken)).toStrictEqual({ ok: false, field: "bearer", message: INVALID_BEARER });
  }
  expect(validateWhipBearer(" \t ")).toStrictEqual({ ok: true });
  expect(validateWhipBearer(` \t${TOKEN}\t `, TAGGED)).toStrictEqual({ ok: true, bearerToken: TOKEN });
  change(server, reflected);
  change(token, collision);
  await invalid(token, INVALID_BEARER);
  change(server, RAW);
  change(token, TOKEN);
  await capability(false);
  expect(modal().getByRole("alert")).toHaveTextContent(AVAILABILITY);
  expect(submit()).toBeDisabled();
  await user.click(submit());
  expect(launch).not.toHaveBeenCalled();
  await capability(undefined);
  expect(submit()).toBeEnabled();
  await user.click(submit());
  await waitFor(() => expect(launch).toHaveBeenCalledExactlyOnceWith(TAGGED, TOKEN));
});

it("announces a pending WHIP submission and prevents duplicate starts", async () => {
  await capability(true);
  const pending = deferred<OutputStats>();
  const launch = vi.spyOn(browser, "startWhipStreaming").mockReturnValue(pending.promise);
  const user = await openWhip();
  change(field(SERVER), RAW);
  change(field(BEARER), TOKEN);
  await user.click(submit());
  await waitFor(() => expect(launch).toHaveBeenCalledTimes(1));
  expect(submit()).toHaveAccessibleName("配信を開始する");
  expect(submit()).toBeDisabled();
  expect(submit().closest('[aria-busy="true"]')).not.toBeNull();
  const progress = modal().getByText("接続中...");
  expect(progress.closest('[aria-live="polite"], [role="status"]')).not.toBeNull();
  noLeaks(progress.textContent, [TOKEN, ENCODED_TOKEN]);
  await user.click(submit());
  const form = submit().closest("form");
  if (form) fireEvent.submit(form);
  await user.keyboard("{Enter}");
  expect(launch.mock.calls).toStrictEqual([[TAGGED, TOKEN]]);
  await act(async () => pending.resolve(liveStats()));
  await waitFor(() => expect(screen.queryByRole("dialog", { name: "配信を開始" })).not.toBeInTheDocument());
});

it("resets WHIP token drafts across exit paths and remasks failed submissions", async () => {
  await capability(true);
  const rejection = `Authorization: Bearer ${TOKEN}\nLocation: ${LOCATION}\nencoded=${ENCODED_TOKEN}`;
  const launch = vi.spyOn(browser, "startWhipStreaming").mockRejectedValueOnce(rejection).mockResolvedValue(liveStats());
  const user = await openWhip();
  const fillAndReveal = async () => {
    change(field(SERVER), RAW);
    change(field(BEARER), TOKEN);
    await user.click(field(BEARER));
    await user.tab();
    expect(button(SHOW)).toHaveFocus();
    await user.keyboard("{Enter}");
    expect(field(BEARER)).toHaveAttribute("type", "text");
  };
  const cleared = () => {
    expect(field(BEARER)).toHaveValue("");
    expect(field(BEARER)).toHaveAttribute("type", "password");
  };
  await fillAndReveal();
  await user.click(button("YouTube"));
  expect(modal().queryByLabelText(BEARER)).not.toBeInTheDocument();
  await user.click(button("WHIP"));
  cleared();
  await fillAndReveal();
  await user.click(mode("同時配信"));
  await user.click(mode("単一配信"));
  if (!modal().queryByLabelText(BEARER)) await user.click(button("WHIP"));
  cleared();
  await fillAndReveal();
  await user.keyboard(" ");
  expect(field(BEARER)).toHaveAttribute("type", "password");
  await user.keyboard("{Escape}");
  expect(screen.queryByRole("dialog", { name: "配信を開始" })).not.toBeInTheDocument();
  expect(opener()).toHaveFocus();
  await user.click(opener());
  await user.click(button("WHIP"));
  cleared();

  await fillAndReveal();
  await user.click(submit());
  const alert = await modal().findByRole("alert");
  expect(alert).toHaveTextContent(SAFE_FAILURE);
  expect(field(SERVER)).toHaveValue(RAW);
  expect(field(BEARER)).toHaveValue(TOKEN);
  expect(field(BEARER)).toHaveAttribute("type", "password");
  noLeaks(alert.outerHTML, [TOKEN, ENCODED_TOKEN, LOCATION, ENCODED_RESOURCE, RESOURCE, "UiS7-query-secret"]);
  expect(launch).toHaveBeenCalledTimes(1);
  await user.click(submit());
  await waitFor(() => expect(screen.queryByRole("dialog", { name: "配信を開始" })).not.toBeInTheDocument());
  expect(opener()).toHaveFocus();
  await user.click(opener());
  await user.click(button("WHIP"));
  cleared();
  await fillAndReveal();
  await act(async () => { await state().applyPreset("tech_presentation"); });
  if (!screen.queryByRole("dialog", { name: "配信を開始" })) await user.click(opener());
  if (!modal().queryByLabelText(BEARER)) await user.click(button("WHIP"));
  cleared();
});

it("uses the transient Bearer field on a custom WHIP multi target", async () => {
  await capability(true);
  expect(await state().saveStreamTargets([definition("first", "rtmp://legacy.example.test/live")])).toBeNull();
  const persist = vi.spyOn(browser, "setStreamTargets");
  const launch = vi.spyOn(browser, "startMultiStream").mockImplementation(async (targets) =>
    targets.filter((row) => row.enabled).map((row) => statusRow(row.id, row.name)));
  const user = userEvent.setup();
  render(<ModalHarness />);
  await user.click(opener());
  const rows = () => within(modal().getByRole("list", { name: "配信ターゲット" })).getAllByRole("group");
  if (!modal().queryByRole("list", { name: "配信ターゲット" })) await user.click(mode("同時配信"));
  const first = within(rows()[0]!);
  const platform = first.getByLabelText("プラットフォーム");
  expect(first.getByRole("option", { name: CUSTOM })).toBeInTheDocument();
  await user.selectOptions(platform, "custom");
  const urlInput = (group: ReturnType<typeof within>) =>
    (group.queryByLabelText(SERVER) as HTMLInputElement | null) ?? field("サーバー URL", group);
  change(urlInput(first), "WhIpS://INGEST.example.test/v1/publish/");
  expect(field(BEARER, first)).toHaveAttribute("type", "password");
  expect(first.queryByLabelText(/ストリームキー/)).not.toBeInTheDocument();
  change(field(BEARER, first), TOKEN);

  await user.click(button("ターゲットを追加"));
  const sibling = within(rows()[1]!);
  await user.selectOptions(sibling.getByLabelText("プラットフォーム"), "custom");
  change(urlInput(sibling), "rtmp://legacy.example.test/live");
  change(sibling.getByLabelText<HTMLInputElement>(/^ストリームキー/), "LegacyS7-key");
  expect(sibling.queryByLabelText(BEARER)).not.toBeInTheDocument();

  await user.click(button("ターゲットを追加"));
  const disabled = within(rows()[2]!);
  await user.selectOptions(disabled.getByLabelText("プラットフォーム"), "custom");
  change(urlInput(disabled), "whips://disabled.example.test/send");
  change(field(BEARER, disabled), OTHER_TOKEN);
  await user.click(disabled.getByRole("checkbox", { name: "有効" }));

  const reflected = "whips://ingest.example.test/%2555iS7collision";
  change(urlInput(first), reflected);
  change(field(BEARER, first), "UiS7collision");
  expect(validateWhipBearer("UiS7collision", reflected)).toStrictEqual({ ok: false, field: "bearer", message: INVALID_BEARER });
  await user.click(button("同時配信を開始する"));
  expect(field(BEARER, first)).toHaveFocus();
  expect(field(BEARER, first)).toHaveAttribute("aria-invalid", "true");
  expect(first.getByRole("alert")).toHaveTextContent(INVALID_BEARER);
  expect(persist).not.toHaveBeenCalled();
  expect(launch).not.toHaveBeenCalled();

  change(urlInput(first), "WhIpS://INGEST.example.test/v1/publish/");
  change(field(BEARER, first), TOKEN);
  await capability(false);
  expect(modal().getByRole("alert")).toHaveTextContent(AVAILABILITY);
  expect(button("同時配信を開始する")).toBeDisabled();
  await capability(true);
  await user.click(button("同時配信を開始する"));
  await waitFor(() => expect(launch).toHaveBeenCalledTimes(1));
  expect(persist).toHaveBeenCalledTimes(1);
  const [definitions] = persist.mock.calls[0]!;
  const [requests] = launch.mock.calls[0]!;
  expect(definitions.map((row) => row.url_base)).toEqual([
    "whips://ingest.example.test/v1/publish/", "rtmp://legacy.example.test/live", "whips://disabled.example.test/send",
  ]);
  expect(definitions.map((row) => row.enabled)).toEqual([true, true, false]);
  for (const row of definitions) expect(row).not.toHaveProperty("stream_key");
  noLeaks(definitions, [TOKEN, OTHER_TOKEN, "LegacyS7-key"]);
  const whip = requests.find((row) => row.id === definitions[0]!.id)!;
  expect(whip.enabled).toBe(true);
  expect(whip.url ?? whip.url_base).toBe("whips://ingest.example.test/v1/publish/");
  expect([whip.url, whip.url_base].filter(Boolean)).toHaveLength(1);
  expect(whip.stream_key).toBe(TOKEN);
  const legacy = requests.find((row) => row.id === definitions[1]!.id)!;
  if (legacy.url) expect(legacy.url).toBe("rtmp://legacy.example.test/live/LegacyS7-key");
  else expect(legacy).toMatchObject({ url_base: "rtmp://legacy.example.test/live", stream_key: "LegacyS7-key" });
  const off = requests.find((row) => row.id === definitions[2]!.id);
  if (off) expect(off.enabled).toBe(false);
  expect(off?.stream_key).toBeUndefined();
  noLeaks(requests, [OTHER_TOKEN]);
  expect(persist.mock.invocationCallOrder[0]!).toBeLessThan(launch.mock.invocationCallOrder[0]!);
});

it("renders WHIP health gauges for single output and named target rows", async () => {
  const poll = vi.spyOn(browser, "getOutputStats");
  const accept = async (streaming: Partial<OutputStats>, targets: StreamTargetStatus[] = []) => {
    poll.mockResolvedValueOnce({
      ...idle, singleStreamLive: targets.length === 0, streamTargets: targets,
      streaming: { ...liveStats(), ...streaming },
    });
    await act(async () => { await state().pollOutput(); });
  };
  const user = userEvent.setup();
  render(<StatusBar />);
  await accept({ rtt_ms: 12.34, packet_loss_pct: 0 });
  await user.click(screen.getByRole("button", { name: "配信ヘルスを開く" }));
  const health = () => within(screen.getByRole("dialog", { name: "配信ヘルス" }));
  expect(health().getByText("RTT 12.3 ms")).toBeVisible();
  expect(health().getByText("Packet Loss 0.0%")).toBeVisible();
  expect(health().getByRole("status", { name: "配信状態" })).toHaveTextContent("正常");
  expect(health().getByRole("table", { name: "配信ドロップ内訳" })).toBeVisible();
  expect(health().getByRole("button", { name: "診断 JSON をコピー" })).toBeVisible();
  expect(health().getByRole("button", { name: "診断 JSON をダウンロード" })).toBeVisible();

  await accept({ rtt_ms: 99, packet_loss_pct: 99 }, [
    statusRow("second", "Zeta source", { rtt_ms: 0, packet_loss_pct: 25.04 }),
    statusRow("first", "Alpha source", { rtt_ms: 12.34, packet_loss_pct: 0 }),
  ]);
  const zeta = health().getByText("Zeta source");
  const alpha = health().getByText("Alpha source");
  expect(zeta.compareDocumentPosition(alpha) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  const rowFor = (name: HTMLElement) => {
    const row = name.closest<HTMLElement>("tr, li, [role='row'], [role='listitem'], [role='group']");
    expect(row).not.toBeNull();
    return within(row!);
  };
  expect(rowFor(zeta).getByText("RTT 0.0 ms")).toBeVisible();
  expect(rowFor(zeta).getByText("Packet Loss 25.0%")).toBeVisible();
  expect(rowFor(alpha).getByText("RTT 12.3 ms")).toBeVisible();
  expect(rowFor(alpha).getByText("Packet Loss 0.0%")).toBeVisible();
  expect(health().queryByText("RTT 99.0 ms")).not.toBeInTheDocument();
  expect(health().queryByText("Packet Loss 99.0%")).not.toBeInTheDocument();
  expect(health().getAllByText(/^RTT /)).toHaveLength(2);
  expect(health().getAllByText(/^Packet Loss /)).toHaveLength(2);

  for (const value of [null, undefined, NaN, Infinity, -1, 101]) {
    await accept({ rtt_ms: 0, packet_loss_pct: value });
    expect(health().getByText("RTT 0.0 ms")).toBeVisible();
    expect(health().queryByText(/^Packet Loss /)).not.toBeInTheDocument();
  }
  for (const value of [null, undefined, NaN, Infinity, -1]) {
    await accept({ rtt_ms: value, packet_loss_pct: 100 });
    expect(health().queryByText(/^RTT /)).not.toBeInTheDocument();
    expect(health().getByText("Packet Loss 100.0%")).toBeVisible();
  }
});

const BRIDGE_SDP = [
  "v=0", "o=- 1 1 IN IP4 127.0.0.1", "s=-", "t=0 0", "a=group:BUNDLE 0 1",
  "m=video 9 UDP/TLS/RTP/SAVPF 102", "c=IN IP4 0.0.0.0", "a=mid:0", "a=sendonly",
  "a=rtcp-mux", "a=msid:s7-stream s7-video", "a=rtpmap:102 H264/90000",
  "m=audio 9 UDP/TLS/RTP/SAVPF 111", "c=IN IP4 0.0.0.0", "a=mid:1", "a=sendonly",
  "a=rtcp-mux", "a=msid:s7-stream s7-audio", "a=rtpmap:111 opus/48000/2", "",
].join("\r\n");
const ANSWER_SDP = BRIDGE_SDP.replaceAll("a=sendonly", "a=recvonly").replaceAll("a=rtcp-mux\r\n", "a=rtcp-mux\r\na=rtcp-mux-only\r\n");

class FakeTrack {
  stop = vi.fn();
  requestFrame = vi.fn();
  constructor(readonly kind: "video" | "audio") {}
}

class FakeStream {
  readonly id = "s7-stream";
  tracks: FakeTrack[];
  constructor(tracks: FakeTrack[] = []) { this.tracks = [...tracks]; }
  addTrack(track: FakeTrack) { this.tracks.push(track); }
  getTracks() { return this.tracks; }
  getAudioTracks() { return this.tracks.filter((track) => track.kind === "audio"); }
  getVideoTracks() { return this.tracks.filter((track) => track.kind === "video"); }
}

class FakeAudioContext {
  state = "running";
  sampleRate = 48000;
  currentTime = 1;
  resume = vi.fn(async () => { this.state = "running"; });
  close = vi.fn(async () => { this.state = "closed"; });
  destination = { hardware: true };
  readonly audio = new FakeTrack("audio");
  readonly sink = { stream: new FakeStream([this.audio]), disconnect: vi.fn() };
  readonly sources: Array<{ connect: ReturnType<typeof vi.fn>; disconnect: ReturnType<typeof vi.fn>; stop: ReturnType<typeof vi.fn>; start: ReturnType<typeof vi.fn>; buffer?: unknown }> = [];
  readonly buffers: Float32Array[][] = [];
  createMediaStreamDestination = vi.fn(() => this.sink);
  createBuffer = vi.fn((channels: number, frames: number, rate: number) => {
    const data = Array.from({ length: channels }, () => new Float32Array(frames));
    this.buffers.push(data);
    return {
      length: frames, sampleRate: rate, duration: frames / rate, numberOfChannels: channels,
      getChannelData: (i: number) => data[i]!,
      copyToChannel: (values: Float32Array, i: number) => data[i]!.set(values),
    };
  });
  createBufferSource = vi.fn(() => {
    const source = { connect: vi.fn(), disconnect: vi.fn(), start: vi.fn(), stop: vi.fn() };
    this.sources.push(source);
    return source;
  });
}

class FakePeer extends EventTarget {
  connectionState: RTCPeerConnectionState = "new";
  iceConnectionState: RTCIceConnectionState = "new";
  iceGatheringState = "complete";
  signalingState = "stable";
  localDescription: RTCSessionDescriptionInit | null = null;
  remoteDescription: RTCSessionDescriptionInit | null = null;
  onconnectionstatechange: (() => void) | null = null;
  oniceconnectionstatechange: (() => void) | null = null;
  readonly senders: Array<ReturnType<FakePeer["makeSender"]>> = [];
  constructor(public config: RTCConfiguration) { super(); }
  getConfiguration = () => this.config;
  setConfiguration = (config: RTCConfiguration) => { this.config = config; };
  makeSender(track: FakeTrack) {
    return {
      track, setParameters: vi.fn(async (_: RTCRtpSendParameters) => undefined),
      getParameters: () => ({ encodings: [{}] }),
      getStats: vi.fn(async () => new Map()),
    };
  }
  addTransceiver = vi.fn((track: FakeTrack, init: RTCRtpTransceiverInit) => {
    const sender = this.makeSender(track);
    this.senders.push(sender);
    return { sender, direction: init.direction, setCodecPreferences: vi.fn() };
  });
  getSenders = () => this.senders;
  createOffer = vi.fn(async () => ({ type: "offer" as const, sdp: BRIDGE_SDP }));
  setLocalDescription = vi.fn(async (description: RTCSessionDescriptionInit) => { this.localDescription = description; });
  setRemoteDescription = vi.fn(async (description: RTCSessionDescriptionInit) => { this.remoteDescription = description; });
  close = vi.fn(() => { this.connectionState = "closed"; });
  connect() {
    this.connectionState = "connected";
    this.iceConnectionState = "connected";
    this.dispatchEvent(new Event("connectionstatechange"));
    this.dispatchEvent(new Event("iceconnectionstatechange"));
    this.onconnectionstatechange?.();
    this.oniceconnectionstatechange?.();
  }
}

function mediaPacket(rgba: number[], pcm: number[]) {
  const bytes = new ArrayBuffer(8 + rgba.length + pcm.length * 4);
  const view = new DataView(bytes);
  view.setUint32(0, rgba.length, true);
  view.setUint32(4, pcm.length, true);
  new Uint8Array(bytes, 8, rgba.length).set(rgba);
  pcm.forEach((value, index) => view.setFloat32(8 + rgba.length + 4 * index, value, true));
  return bytes;
}

it("desktop WHIP bridge applies only current generation commands and bounded media pulls", async () => {
  vi.useFakeTimers();
  const peers: FakePeer[] = [];
  const audio: FakeAudioContext[] = [];
  const canvases: Array<{ canvas: HTMLCanvasElement; video: FakeTrack; draw: ReturnType<typeof vi.fn> }> = [];
  vi.stubGlobal("RTCPeerConnection", class extends FakePeer {
    constructor(config: RTCConfiguration) { super(config); peers.push(this); }
  });
  vi.stubGlobal("RTCRtpSender", class {
    static getCapabilities(kind: string) {
      return { codecs: kind === "video"
        ? [{ mimeType: "video/H264", clockRate: 90000 }, { mimeType: "video/AV1", clockRate: 90000 }]
        : [{ mimeType: "audio/opus", clockRate: 48000, channels: 2 }], headerExtensions: [] };
    }
  });
  vi.stubGlobal("MediaStream", FakeStream);
  vi.stubGlobal("CanvasCaptureMediaStreamTrack", FakeTrack);
  vi.stubGlobal("AudioContext", class extends FakeAudioContext {
    constructor() { super(); audio.push(this); }
  });
  vi.stubGlobal("ImageData", class {
    constructor(readonly data: Uint8ClampedArray, readonly width: number, readonly height: number) {}
  });
  const create = document.createElement.bind(document);
  vi.spyOn(document, "createElement").mockImplementation(((tag: string, options?: ElementCreationOptions) => {
    const element = create(tag, options);
    if (element instanceof HTMLCanvasElement) {
      const video = new FakeTrack("video");
      const draw = vi.fn();
      const stream = new FakeStream([video]);
      Object.defineProperties(element, {
        getContext: { value: vi.fn(() => ({ putImageData: draw, createImageData: (w: number, h: number) => ({ data: new Uint8ClampedArray(w * h * 4) }) })) },
        captureStream: { value: vi.fn(() => stream) },
      });
      canvases.push({ canvas: element, video, draw });
    }
    return element;
  }) as typeof document.createElement);

  let handler: ((event: { event: string; id: number; payload: WhipMediaControl }) => void) | undefined;
  const unlisten = vi.fn();
  tauri.listen.mockImplementation(async (event, receive) => {
    expect(event).toBe("whip-media-control");
    handler = receive;
    return unlisten;
  });
  const pulls: Array<{ id: string; response: ReturnType<typeof deferred<ArrayBuffer>> }> = [];
  tauri.invoke.mockImplementation(async (name: string, args?: { id: string }) => {
    if (name !== "whip_media_pull") return undefined;
    const response = deferred<ArrayBuffer>();
    pulls.push({ id: args!.id, response });
    return response.promise;
  });
  const dispose = await installWhipMediaBridge();
  const dispatch = async (payload: WhipMediaControl) => {
    expect(handler).toBeDefined();
    handler!({ event: "whip-media-control", id: 1, payload });
    await vi.advanceTimersByTimeAsync(0);
  };
  const reports = () => tauri.invoke.mock.calls
    .filter(([name]) => name === "whip_media_report").map(([, args]) => args.report);
  const config = {
    width: 2, height: 1, fps: 20, videoCodec: "h264", videoBitrateKbps: 2000,
    audioBitrateKbps: 128, sampleRate: 48000, audioChannels: 2,
  } as const;
  const iceServers = [{ urls: "stun:options.example.test" }];
  let current: FakePeer | undefined;
  try {
    expect(tauri.listen).toHaveBeenCalledTimes(1);
    expect(tauri.invoke).toHaveBeenCalledWith("whip_media_ready", { available: true });
    await dispatch({ id: "41", kind: "open", config, iceServers });
    const peer = peers.find((candidate) => candidate.createOffer.mock.calls.length > 0)!;
    expect(peer).toBeDefined();
    expect(peer.config.bundlePolicy).toBe("max-bundle");
    expect(peer.config.iceServers).toEqual(iceServers);
    expect(peer.addTransceiver).toHaveBeenCalledTimes(2);
    const transceivers = peer.addTransceiver.mock.calls;
    expect(transceivers.map(([track]) => track.kind).sort()).toEqual(["audio", "video"]);
    for (const [index, [track]] of transceivers.entries()) {
      const transceiver = peer.addTransceiver.mock.results[index]!.value;
      expect(transceiver.setCodecPreferences).toHaveBeenCalledWith(expect.arrayContaining([
        expect.objectContaining({ mimeType: track.kind === "video" ? "video/H264" : "audio/opus" }),
      ]));
    }
    const stream = transceivers[0]![1].streams?.[0];
    expect(stream).toBeDefined();
    for (const [track, init] of transceivers) {
      expect(init.direction).toBe("sendonly");
      expect(init.streams?.[0]).toBe(stream);
      if (track.kind === "video") {
        const sender = peer.senders.find((candidate) => candidate.track === track)!;
        expect(sender.setParameters).toHaveBeenCalledWith(expect.objectContaining({
          encodings: [expect.objectContaining({ maxBitrate: 2_000_000, maxFramerate: 20 })],
        }));
      }
    }
    const video = transceivers.find(([track]) => track.kind === "video")![0];
    const canvas = canvases.find((candidate) => candidate.video === video)!;
    const offer = reports().find((report) => report.kind === "offer" && report.id === "41");
    expect(offer).toBeDefined();
    expect(offer.sdp.match(/a=rtcp-mux-only/g)).toHaveLength(2);
    expect(peer.setRemoteDescription).not.toHaveBeenCalled();
    await dispatch({ id: "40", kind: "answer", sdp: ANSWER_SDP, iceServers: [] });
    expect(peer.setRemoteDescription).not.toHaveBeenCalled();
    await dispatch({ id: "41", kind: "answer", sdp: ANSWER_SDP, iceServers: [] });
    expect(peer.setRemoteDescription).toHaveBeenCalledExactlyOnceWith({ type: "answer", sdp: ANSWER_SDP });
    expect(reports().some((report) => report.kind === "connected" && report.id === "41")).toBe(false);
    peer.connect();
    await vi.advanceTimersByTimeAsync(60);
    expect(reports().filter((report) => report.id === "41").map((report) => report.kind).slice(0, 2)).toEqual(["offer", "connected"]);
    const activePull = pulls.find((pull) => pull.id === "41")!;
    expect(activePull).toBeDefined();
    await vi.advanceTimersByTimeAsync(150);
    expect(pulls.filter((pull) => pull.id === "41")).toHaveLength(1);
    const pixels = [1, 2, 3, 255, 4, 5, 6, 255];
    activePull.response.resolve(mediaPacket(pixels, [0.25, -0.5, 0.75, -1]));
    await vi.advanceTimersByTimeAsync(60);
    expect(canvas.draw).toHaveBeenCalledTimes(1);
    expect(Array.from(canvas.draw.mock.calls[0]![0].data)).toEqual(pixels);
    expect(video.requestFrame).toHaveBeenCalledTimes(1);
    const mediaAudio = audio.find((context) => context.buffers.length > 0)!;
    expect(mediaAudio).toBeDefined();
    expect(mediaAudio.buffers[0]!.map((channel) => Array.from(channel))).toEqual([[0.25, 0.75], [-0.5, -1]]);
    expect(mediaAudio.sources[0]!.connect).toHaveBeenCalledWith(mediaAudio.sink);
    expect(mediaAudio.sources[0]!.connect).not.toHaveBeenCalledWith(mediaAudio.destination);

    const late = pulls.filter((pull) => pull.id === "41")[1]!;
    expect(late).toBeDefined();
    await dispatch({ id: "41", kind: "stop" });
    expect(peer.close).toHaveBeenCalledTimes(1);
    for (const [track] of transceivers) expect(track.stop).toHaveBeenCalled();
    expect(mediaAudio.sink.disconnect).toHaveBeenCalled();
    expect(reports()).toContainEqual({ id: "41", kind: "stopped" });
    const totalPeers = peers.length;
    const totalPulls = pulls.length;
    late.response.resolve(mediaPacket(pixels, [1, -1]));
    await dispatch({ id: "41", kind: "answer", sdp: ANSWER_SDP, iceServers: [] });
    await vi.advanceTimersByTimeAsync(150);
    expect(peers).toHaveLength(totalPeers);
    expect(pulls).toHaveLength(totalPulls);
    expect(canvas.draw).toHaveBeenCalledTimes(1);
    await dispatch({ id: "42", kind: "open", config, iceServers });
    current = peers[totalPeers];
    expect(current).toBeDefined();
    expect(current!.addTransceiver).toHaveBeenCalledTimes(2);
    expect(reports()).toContainEqual(expect.objectContaining({ id: "42", kind: "offer" }));
    expect(current!.close).not.toHaveBeenCalled();
    const calls = tauri.invoke.mock.calls;
    for (const [name, payload] of calls) {
      expect(["whip_media_ready", "whip_media_report", "whip_media_pull"]).toContain(name);
      noLeaks(payload, [TAGGED, TOKEN, RESOURCE, LOCATION]);
      expect(JSON.stringify(payload)).not.toMatch(/"bearer(?:Token)?"|"endpoint"|"location"|https?:\/\//i);
    }
  } finally {
    dispose();
  }
  expect(unlisten).toHaveBeenCalledExactlyOnceWith();
  expect(current!.close).toHaveBeenCalledTimes(1);
  for (const [track] of current!.addTransceiver.mock.calls) expect(track.stop).toHaveBeenCalled();
});

it("browser diagnostic redaction masks WHIP URL and Location spellings", async () => {
  const single = `whips://UiS7-user:UiS7-password@private.example.test/UiS7-endpoint?opaque=UiS7-endpoint-query#UiS7-fragment`;
  const absolute = `https://private.example.test/whip/resource/${RESOURCE}?opaque=UiS7-query-secret`;
  const rejection = [
    `aUtHoRiZaTiOn: Bearer ${TOKEN}`, `Location: ${LOCATION}`, `location=${absolute}`,
    `unlabelled /whip/resource/${RESOURCE}`, `encoded ${ENCODED_TOKEN} ${ENCODED_RESOURCE}`,
    'Link: <turn:relay.example.test>; rel=ice-server; credential="UiS7-turn-secret"',
  ].join("\n");
  const needles = [
    TOKEN, ENCODED_TOKEN, RESOURCE, ENCODED_RESOURCE, LOCATION, absolute, single, "UiS7-user",
    "UiS7-password", "UiS7-endpoint", "UiS7-endpoint-query", "UiS7-fragment", "UiS7-query-secret", "UiS7-turn-secret",
  ];
  const project = await browser.getProject();
  const input: DiagnosticBundleInput = {
    mode: "browser", os: "browser", exportedAtMs: FIXED_TIME,
    outputSettings: { ...project.output, rtmp_url: single },
    outputStatus: {
      ...idle, streaming: { ...liveStats(), rtt_ms: 0, packet_loss_pct: 25 },
      streamingErrorCode: "connection_failed", streamingError: rejection,
      streamTargets: [statusRow("target", "Private row", { endpoint: single, last_error: rejection, rtt_ms: 12, packet_loss_pct: 0 })],
    },
    capabilities: { ...await browser.getSystemCapabilities(), whipAvailable: false },
    singleStreamUrl: single, streamTargetUrls: [single], secretCandidates: [TOKEN, LOCATION],
  };
  const safe = buildDiagnosticBundle(input);
  noLeaks(safe, needles);
  const bundle = JSON.parse(safe);
  const golden = JSON.parse(readFileSync(`${process.cwd()}/src/test/fixtures/stream-health-diagnostic-v1.json`, "utf8"));
  expect(bundle.schema_version).toBe(1);
  expect(bundle.output_settings.endpoint).toBe("whips://[REDACTED]");
  expect(bundle.output_status.single_stream_endpoint).toBe("whips://[REDACTED]");
  expect(bundle.stream_targets[0].endpoint).toBe("whips://[REDACTED]");
  expect(bundle.output_status.streaming_error).toEqual({ code: "connection_failed", message: "Connection failed" });
  expect(Object.keys(bundle.capabilities).sort()).toEqual(Object.keys(golden.capabilities).sort());
  expect(Object.keys(bundle.output_status.streaming).sort()).toEqual(Object.keys(golden.output_status.streaming).sort());
  expect(() => buildDiagnosticBundle({ ...input, secretCandidates: ["Flat Stream", TOKEN] })).toThrow(SAFE_EXPORT);

  vi.spyOn(browser, "startWhipStreaming").mockRejectedValueOnce(rejection);
  const failure = await state().startWhipStreaming(TAGGED, { fps: 20, video_bitrate_kbps: 2000 }, TOKEN);
  expect(failure).toBe(SAFE_FAILURE);
  noLeaks([failure, state().toasts, state().output], needles);
});
