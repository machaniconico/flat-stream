import { useState } from "react";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { StreamModal } from "../components/Modals";
import { createBrowserApi } from "../lib/browserEngine";
import { buildDiagnosticBundle, type DiagnosticBundleInput } from "../lib/diagnostics";
import { serializeProject } from "../lib/projectJson";
import { buildSrtUrl, type SrtUrlOptions } from "../lib/srtUrl";
import { streamError } from "../lib/streamPlatforms";
import type { StreamTarget } from "../lib/types";
import { resetStudio, useStudio } from "../store/studio";

const BASE = "srt://browser-s7.example:9000";
const RAW_PASS = "BrowserS7+quoted%22with%5cslash";
const PASS = 'BrowserS7 quoted"with\\slash';
const RAW_ID = "%23%21%3a%3ar%3dBrowserS7%26m%3dpublish";
const STREAM_ID = "#!::r=BrowserS7&m=publish";
const PASTED = `${BASE}/private-route?passphrase=${RAW_PASS}&streamid=${RAW_ID}`;
const CONTROL = "rtmps://control.example/live/key?x=%2f";
const ADVISORY = "SRT 出力を使用するには、デスクトップ版と libsrt に対応した FFmpeg が必要です。";
const SERVER = "サーバー URL";
const LATENCY = "レイテンシ (ms)";
const STREAM_ID_LABEL = "Stream ID（任意・保存しません）";
const PASS_LABEL = "パスフレーズ（任意・10〜79文字・保存しません）";
const BYTE_HINT = "長さは UTF-8 のバイト数で判定します。";
const OVERRIDE_HINT = "入力を変更すると URL のレイテンシを上書きします。";
const STRUCTURE = "srt:// で始まる有効な URL を入力してください";
const QUERY = "SRT URL の接続オプションを確認してください。";
const INVALID_LATENCY = "レイテンシは 20〜8000 ms の整数で入力してください。";
const INVALID_ID = "Stream ID に使用できない文字が含まれています。";
const INVALID_PASS = "パスフレーズは UTF-8 で 10〜79 バイトで入力してください。制御文字は使用できません。";
const REQUIRED_PASS = "pbkeylen が 16、24、32 の場合はパスフレーズを入力してください。";
const FALLBACK = "配信処理に失敗しました。接続先と認証情報を確認してください。";
const SAFE_EXPORT_ERROR = "Could not export a safe diagnostic bundle";

let api: ReturnType<typeof createBrowserApi>;

beforeEach(() => {
  localStorage.clear();
  sessionStorage.clear();
  api = createBrowserApi();
});

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

function percent(value: string) {
  return Array.from(new TextEncoder().encode(value), (byte) => {
    const char = String.fromCharCode(byte);
    return /^[A-Za-z0-9._~-]$/.test(char) ? char : `%${byte.toString(16).toUpperCase().padStart(2, "0")}`;
  }).join("");
}

function noLeaks(surface: string, extra: string[] = []) {
  for (const secret of [RAW_PASS, PASS, RAW_ID, STREAM_ID, PASTED, ...extra]) {
    if (!secret) continue;
    const encoded = percent(secret);
    for (const variant of new Set([
      secret, JSON.stringify(secret).slice(1, -1), encoded,
      encoded.replace(/%[\dA-F]{2}/g, (escape) => escape.toLowerCase()),
    ])) {
      expect(surface.includes(variant), "synthetic SRT credential leaked").toBe(false);
    }
  }
}

function buildOk(base: string, expected: string, options?: SrtUrlOptions) {
  expect(buildSrtUrl(base, options)).toStrictEqual({ ok: true, url: expected });
}

function buildError(
  url: string, field: "server" | "latency" | "streamid" | "passphrase", message: string,
  options?: SrtUrlOptions, extra: string[] = [],
) {
  const failure = buildSrtUrl(url, options);
  noLeaks(JSON.stringify(failure), extra);
  if (!failure.ok) noLeaks(failure.message, extra);
  expect(failure).toStrictEqual({ ok: false, field, message });
}

function target(url: string): StreamTarget {
  return { id: "srt-s7", name: "SRT", url_base: url, enabled: true, platform: "custom", orientation: "landscape" };
}

const dialog = () => within(screen.getByRole("dialog", { name: "配信を開始" }));
const field = (name: string) => dialog().getByLabelText<HTMLInputElement>(name, { selector: "input" });
const start = () => dialog().getByRole("button", { name: "配信を開始する" });
const service = (name: string) => dialog().getByRole("button", { name });
const change = (name: string, value: string) => fireEvent.change(field(name), { target: { value } });

function mode(name: "単一配信" | "同時配信") {
  return dialog().queryByRole("radio", { name }) ?? dialog().queryByRole("tab", { name }) ?? service(name);
}

function ModalHarness() {
  const [open, setOpen] = useState(false);
  return <>
    <button onClick={() => setOpen(true)}>GO LIVE</button>
    {open && <StreamModal onClose={() => setOpen(false)} />}
  </>;
}

const opener = () => screen.getByRole("button", { name: "GO LIVE" });

async function openSrt(saved?: string, beforeOpen?: () => void) {
  if (saved !== undefined) {
    const { output } = await api.getProject();
    await api.updateOutputConfig({ ...output, rtmp_url: saved });
  }
  await resetStudio(api);
  beforeOpen?.();
  const user = userEvent.setup();
  render(<ModalHarness />);
  await user.click(opener());
  if (saved === undefined) await user.click(service("SRT"));
  return user;
}

it("srt_build_preserves_existing_query_and_uses_default_latency", () => {
  const query = `mode=caller&mode=caller&&x=%2f&peerlatency=22&X=opaque=part&bare&passphrase=${RAW_PASS}`;
  buildOk(` \tSrT://[::1]:9000/Path?${query}\n`, `SrT://[::1]:9000/Path?${query}&latency=120000`);
  buildOk(`${BASE}?${query}&`, `${BASE}?${query}&latency=120000`, {});
  buildOk(`${BASE}?`, `${BASE}?latency=120000`);
  buildOk(`${BASE}?&&`, `${BASE}?&&latency=120000`);
  buildOk(BASE, `${BASE}?latency=120000`);
  const original = `${BASE}?x=%2f&latency=120001&latency=0120001&opaque&opaque=&`;
  buildOk(original, original);
});

it("srt_build_overrides_only_explicit_fields_and_encodes_utf8", () => {
  const id = "#!::a+b &/=%é";
  const encodedId = "%23%21%3A%3Aa%2Bb%20%26%2F%3D%25%C3%A9";
  const pass = " éé +&=%#! ";
  const encodedPass = "%20%C3%A9%C3%A9%20%2B%26%3D%25%23%21%20";
  const existing = `${BASE}?transtype=file&latency=20001&&x=%2f&streamid=${RAW_ID}&latency=020001&passphrase=${RAW_PASS}&streamid=%23%21%3A%3Ar%3DBrowserS7%26m%3Dpublish&opaque=a=b&`;
  buildOk(existing, `${BASE}?transtype=file&latency=20000&&x=%2f&streamid=${encodedId}&passphrase=${encodedPass}&opaque=a=b&`, {
    latencyMs: 20, streamId: id, passphrase: pass,
  });
  buildOk(`${BASE}?pbkeylen=32&x=%2f&`, `${BASE}?pbkeylen=32&x=%2f&latency=8000000&streamid=${encodedId}&passphrase=${encodedPass}`, {
    latencyMs: 8000, streamId: id, passphrase: pass,
  });
  buildOk(PASTED, `${PASTED}&latency=120000`, { streamId: "", passphrase: "" });
  const repeated = `${BASE}?passphrase=${RAW_PASS}&&passphrase=BrowserS7%20quoted%22with%5Cslash`;
  buildOk(repeated, `${BASE}?passphrase=${encodedPass}&&latency=120000`, { passphrase: pass });
});

it("srt_build_rejects_invalid_base_and_options_without_echo", () => {
  const withCredentials = `passphrase=${RAW_PASS}&streamid=${RAW_ID}`;
  for (const authority of ["https://example.test", "rtmps://example.test/live", "srt://", "srt://[::1", "srt://host:0", "srt://host:65536", "srt://user@host", "srt://host space", "srt://host/\ud800"]) {
    buildError(`${authority}?${withCredentials}`, "server", STRUCTURE, { latencyMs: -1 });
  }
  buildError(`${PASTED}#frag`, "server", STRUCTURE);
  for (const query of ["=private", "MODE=caller", "%6Dode=caller", "PASSphrase=private", "payload_size=187", "pkt_size=188&payload_size=1456", "mode=caller&mode=listener", "latency=20000&latency=20001", "latency=", "streamid", "transtype=Live", "latency=%320000", "opaque=a&opaque=b"]) {
    buildError(`${BASE}?${withCredentials}&${query}`, "server", QUERY, { latencyMs: 20, streamId: STREAM_ID, passphrase: PASS });
  }
  for (const [key, raw, decoded] of [
    ["passphrase", "PastedS7%q0invalid", "PastedS7%q0invalid"],
    ["passphrase", "PastedS7%FFinvalid", "PastedS7�invalid"],
    ["passphrase", "PastedS7%00invalid", "PastedS7\0invalid"],
    ["streamid", "PastedS7%", "PastedS7%"],
    ["streamid", "PastedS7%C3%28invalid", "PastedS7�(invalid"],
    ["streamid", "PastedS7%0Dinvalid", "PastedS7\rinvalid"],
  ] as const) {
    buildError(`${BASE}?${key}=${raw}&${withCredentials}`, "server", QUERY, { streamId: STREAM_ID, passphrase: PASS }, [raw, decoded]);
  }
  const conflicting = "DistinctS7%2Bsecret%22";
  buildError(`${PASTED}&passphrase=${conflicting}`, "server", QUERY, { passphrase: PASS }, [conflicting, 'DistinctS7+secret"']);
  for (const latencyMs of [-1, 19, 8001, 20.5, NaN, Infinity, -Infinity]) {
    buildError(PASTED, "latency", INVALID_LATENCY, { latencyMs, streamId: "S7\0invalid" }, ["S7\0invalid"]);
  }
  for (const streamId of ["S7\nprivate", "S7\u0085private", "S7\ud800private", "S7\udfffprivate"]) {
    buildError(PASTED, "streamid", INVALID_ID, { streamId, passphrase: "S7-short!" }, [streamId, "S7-short!"]);
  }
  for (const passphrase of ["S7-short!", "界".repeat(3), "x".repeat(80), "S7\0private", "S7\ud800private"]) {
    buildError(PASTED, "passphrase", INVALID_PASS, { passphrase }, [passphrase]);
  }
  for (const keylen of [16, 24, 32]) {
    const base = `${BASE}?streamid=${RAW_ID}&pbkeylen=${keylen}`;
    buildError(base, "passphrase", REQUIRED_PASS, { passphrase: "" });
    buildOk(base, `${base}&latency=120000&passphrase=S7tenbytes`, { passphrase: "S7tenbytes" });
  }
  for (const passphrase of ["é".repeat(5), `${"界".repeat(26)}a`]) {
    for (const base of [BASE, `${BASE}?pbkeylen=0`]) {
      const separator = base === BASE ? "?" : "&";
      buildOk(base, `${base}${separator}latency=120000&passphrase=${percent(passphrase)}`, { passphrase });
    }
  }
  buildOk(`${BASE}?pbkeylen=0`, `${BASE}?pbkeylen=0&latency=120000`);
});

it("srt_modal_warns_only_when_capability_is_known_unavailable", async () => {
  const caps = await api.getSystemCapabilities();
  expect(caps.srtAvailable).toBe(false);
  const capabilitiesRequest = vi.spyOn(api, "getSystemCapabilities");
  const user = await openSrt(undefined, () => capabilitiesRequest.mockClear());
  const setCapabilities = (value: typeof caps | null) => act(() => useStudio.setState({ capabilities: value }));
  setCapabilities(null);
  expect(dialog().queryByText(ADVISORY)).not.toBeInTheDocument();
  setCapabilities({ ...caps, srtAvailable: true });
  expect(dialog().queryByText(ADVISORY)).not.toBeInTheDocument();
  setCapabilities(caps);
  expect(dialog().getByRole("alert")).toHaveTextContent(ADVISORY);
  await user.click(service("YouTube"));
  expect(dialog().queryByText(ADVISORY)).not.toBeInTheDocument();
  await user.click(service("SRT"));
  expect(dialog().getByRole("alert").textContent).toBe(ADVISORY);
  change(SERVER, BASE);
  expect(start()).toBeEnabled();
  const publish = api.startStreaming.bind(api);
  let release!: () => void;
  const pending = new Promise<void>((resolve) => { release = resolve; });
  const launch = vi.spyOn(api, "startStreaming").mockImplementationOnce(async (...args) => {
    await pending;
    return publish(...args);
  });
  await user.click(start());
  await waitFor(() => expect(start()).toBeDisabled());
  expect(dialog().getByRole("alert").textContent).toBe(ADVISORY);
  await user.click(start());
  expect(launch).toHaveBeenCalledTimes(1);
  release();
  await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
  expect((await api.getOutputStats()).streaming.live).toBe(true);
  expect(capabilitiesRequest).not.toHaveBeenCalled();
  await useStudio.getState().stopStreaming();
});

async function tabTo(user: ReturnType<typeof userEvent.setup>, element: HTMLElement) {
  for (let attempt = 0; attempt < 40 && document.activeElement !== element; attempt++) await user.tab();
  expect(element).toHaveFocus();
}

it("srt_modal_masks_secrets_and_supports_keyboard_reveal", async () => {
  const saved = BASE.replace("srt://", "SrT://");
  const user = await openSrt(saved);
  const startStreaming = vi.spyOn(api, "startStreaming");
  const fields = [SERVER, LATENCY, STREAM_ID_LABEL, PASS_LABEL];
  for (let index = 1; index < fields.length; index++) {
    expect(field(fields[index - 1]!).compareDocumentPosition(field(fields[index]!)) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  }
  expect(field(SERVER)).toHaveValue(saved);
  expect(field(LATENCY)).toHaveValue("120");
  expect(field(LATENCY)).toHaveAttribute("inputmode", "numeric");
  expect(field(LATENCY)).toHaveAccessibleDescription(/20.*8000/);
  expect(field(PASS_LABEL)).toHaveAccessibleDescription(BYTE_HINT);
  expect(field(PASS_LABEL)).not.toHaveAttribute("maxlength");
  expect(dialog().queryByLabelText(/ストリームキー/)).not.toBeInTheDocument();
  const credentials = [[STREAM_ID_LABEL, "Stream ID", STREAM_ID], [PASS_LABEL, "パスフレーズ", PASS]] as const;
  for (const [label] of credentials) expect(field(label)).toHaveAttribute("type", "password");
  change(SERVER, PASTED);
  expect(field(SERVER)).toHaveAttribute("type", "password");
  expect(field(SERVER).getAttribute("value") ?? "").not.toContain(RAW_PASS);
  for (const [label, name, value] of credentials) {
    const input = field(label);
    await user.type(input, value);
    expect(input).toHaveValue(value);
    expect(input.getAttribute("value") ?? "").not.toContain(value);
    expect(input).toHaveAttribute("autocomplete", "off");
    expect(input).toHaveAttribute("spellcheck", "false");
    const reveal = service(`${name} を表示`);
    expect(reveal).toHaveAttribute("type", "button");
    await tabTo(user, reveal);
    await user.keyboard(name === "Stream ID" ? "{Enter}" : " ");
    expect(service(`${name} を隠す`)).toHaveFocus();
    expect(input).toHaveAttribute("type", "text");
    const other = label === STREAM_ID_LABEL ? PASS_LABEL : STREAM_ID_LABEL;
    expect(field(other)).toHaveAttribute("type", "password");
    await user.keyboard("{Enter}");
    expect(service(`${name} を表示`)).toHaveFocus();
    expect(input).toHaveAttribute("type", "password");
  }
  expect(startStreaming).not.toHaveBeenCalled();
  const fill = async () => {
    change(SERVER, PASTED);
    change(LATENCY, "321");
    for (const [label, name, value] of credentials) {
      await user.type(field(label), value);
      await user.click(service(`${name} を表示`));
    }
  };
  const resetFields = () => {
    expect(field(LATENCY)).toHaveValue("120");
    noLeaks(field(SERVER).value);
    for (const [label, name] of credentials) {
      expect(field(label)).toHaveValue("");
      expect(field(label)).toHaveAttribute("type", "password");
      expect(service(`${name} を表示`)).toBeVisible();
    }
  };
  await user.click(service("YouTube"));
  await user.click(service("SRT"));
  resetFields();
  await fill();
  await user.click(mode("同時配信"));
  await user.click(mode("単一配信"));
  await user.click(service("SRT"));
  resetFields();
  await fill();
  await user.keyboard("{Escape}");
  expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  expect(opener()).toHaveFocus();
  await user.click(opener());
  resetFields();
  expect(field(SERVER)).toHaveValue(saved);
});

it("srt_modal_validates_fields_before_start_and_keeps_safe_errors", async () => {
  const user = await openSrt();
  act(() => useStudio.setState({ capabilities: null }));
  const launch = vi.spyOn(api, "startStreaming");
  change(SERVER, PASTED);
  const invalid = async (name: string, message: string, value: string, extra: string[] = []) => {
    await user.click(start());
    const alert = dialog().getByRole("alert");
    noLeaks(alert.textContent ?? "", extra);
    noLeaks(alert.outerHTML, extra);
    expect(alert.textContent).toBe(message);
    expect(field(name)).toHaveAttribute("aria-invalid", "true");
    expect(field(name)).toHaveAccessibleDescription(expect.stringContaining(message));
    expect(field(name)).toHaveFocus();
    expect(field(name)).toHaveValue(value);
    expect(launch).not.toHaveBeenCalled();
  };
  for (const latency of ["19", "120.5", "+120", "1e2", "８０", "8001"]) {
    change(LATENCY, latency);
    await invalid(LATENCY, INVALID_LATENCY, latency);
  }
  change(LATENCY, " 120 ");
  expect(dialog().queryByRole("alert")).not.toBeInTheDocument();
  const badBase = `${PASTED}&MODE=caller`;
  change(SERVER, badBase);
  await invalid(SERVER, QUERY, badBase);
  change(SERVER, PASTED);
  expect(dialog().queryByRole("alert")).not.toBeInTheDocument();
  change(PASS_LABEL, 'S7"short');
  await invalid(PASS_LABEL, INVALID_PASS, 'S7"short', ['S7"short']);
  expect(field(PASS_LABEL)).toHaveAccessibleDescription(expect.stringContaining(BYTE_HINT));
  await user.click(service("YouTube"));
  expect(dialog().queryByRole("alert")).not.toBeInTheDocument();
  await user.click(service("SRT"));
  change(SERVER, PASTED);
  launch.mockRejectedValueOnce(new Error(`streamid: '${STREAM_ID}' ${PASS}`));
  await user.click(start());
  await waitFor(() => expect(dialog().getByRole("alert")).toHaveTextContent(FALLBACK));
  const alert = dialog().getByRole("alert");
  noLeaks(alert.outerHTML);
  noLeaks(JSON.stringify(await api.getOutputStats()));
  expect(alert.textContent).toBe(FALLBACK);
  expect(launch).toHaveBeenCalledTimes(1);
  await user.click(service("YouTube"));
  expect(dialog().queryByRole("alert")).not.toBeInTheDocument();
});

it("srt_modal_submits_only_runtime_credentials_and_preserves_settings", async () => {
  const saved = `${PASTED}&latency=120001&x=%2f`;
  const user = await openSrt(saved);
  const launch = vi.spyOn(useStudio.getState(), "startStreaming");
  const expectedSettings = { fps: 24, video_bitrate_kbps: 4800 };
  const structuredId = "#!::a+b &/=é";
  const structuredPass = 'S7 secret+"\\é';
  for (const edited of [false, true]) {
    if (edited) {
      await user.click(opener());
      await user.click(service("SRT"));
      change(SERVER, saved);
    }
    expect(dialog().getByText(OVERRIDE_HINT)).toBeVisible();
    if (edited) {
      await user.clear(field(LATENCY));
      await user.type(field(LATENCY), "120");
      expect(dialog().queryByText(OVERRIDE_HINT)).not.toBeInTheDocument();
    }
    await user.type(field(STREAM_ID_LABEL), structuredId);
    await user.type(field(PASS_LABEL), structuredPass);
    const fps = document.querySelector<HTMLInputElement>("#stream-fps")!;
    const bitrate = document.querySelector<HTMLInputElement>("#stream-bitrate")!;
    fireEvent.change(fps, { target: { value: "24" } });
    fireEvent.change(bitrate, { target: { value: "4800" } });
    expect(dialog().queryByLabelText(/ストリームキー/)).not.toBeInTheDocument();
    await user.click(start());
    await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
    expect(launch).toHaveBeenCalledTimes(1);
    const expected = `${BASE}/private-route?passphrase=S7%20secret%2B%22%5C%C3%A9&streamid=%23%21%3A%3Aa%2Bb%20%26%2F%3D%C3%A9&latency=${edited ? 120000 : 120001}&x=%2f`;
    expect(launch).toHaveBeenCalledWith(expected, expectedSettings);
    noLeaks(JSON.stringify(launch.mock.calls[0]?.[1]), [structuredId, structuredPass]);
    const exported = await api.exportProjectJson();
    noLeaks(exported, [structuredId, structuredPass, "passphrase", "streamid", "private-route"]);
    expect(JSON.parse(exported).output).toMatchObject(expectedSettings);
    await useStudio.getState().stopStreaming();
    launch.mockClear();
  }
});

it("srt_browser_project_and_diagnostics_exports_exclude_credentials", async () => {
  const legacy = `  ${PASTED.replace("srt://browser-s7.example", "SrT://[::1]")}  `;
  const pasted = PASTED.replace("srt://", "srt://BrowserS7User:BrowserS7%22Userinfo@");
  const project = await api.getProject();
  project.output.rtmp_url = legacy;
  project.stream_targets = [target(pasted)];
  const original = structuredClone(project);
  const checkExport = (raw: string) => {
    noLeaks(raw, ["passphrase", "streamid", "private-route", "BrowserS7User", "BrowserS7%22Userinfo", 'BrowserS7"Userinfo']);
    const json = JSON.parse(raw);
    expect(json.output.rtmp_url).toBe("srt://[::1]:9000");
    expect(json.stream_targets[0].url_base).toBe(BASE);
  };
  checkExport(serializeProject(project));
  expect(project).toEqual(original);
  const legacyJson = JSON.parse(serializeProject(await api.getProject()));
  legacyJson.output.rtmp_url = legacy;
  legacyJson.stream_targets = [target(pasted)];
  await api.importProjectJson(JSON.stringify(legacyJson));
  checkExport(await api.exportProjectJson());
  expect((await api.getProject()).output.rtmp_url?.trim()).toBe(legacy.trim());
  for (const control of [CONTROL, "RTMP://control.example/live/ControlKey?x=%2F"]) {
    const withControl = { ...project, output: { ...project.output, rtmp_url: control } };
    expect(JSON.parse(serializeProject(withControl)).output.rtmp_url).toBe(control);
  }
  const unusable = { ...project, output: { ...project.output, rtmp_url: `SRT://?passphrase=${RAW_PASS}` } };
  const empty = serializeProject(unusable);
  noLeaks(empty);
  expect(JSON.parse(empty).output.rtmp_url).toBeNull();

  const detached = 'Detached S7 "quoted" \\ tail';
  const caps = await api.getSystemCapabilities();
  const diagnostics: DiagnosticBundleInput = {
    mode: "browser", os: "browser", exportedAtMs: 1_700_000_000_000,
    outputSettings: project.output,
    outputStatus: {
      ...await api.getOutputStats(), streamingErrorCode: "connection_failed",
      streamingError: `'PASSphrase': ${JSON.stringify(detached)} ${PASS} ${STREAM_ID}`,
    },
    capabilities: { ...caps, srtAvailable: true },
    singleStreamUrl: PASTED, streamTargetUrls: [PASTED], secretCandidates: [],
  };
  const raw = buildDiagnosticBundle(diagnostics);
  noLeaks(raw, [detached, "browser-s7.example", "private-route"]);
  const bundle = JSON.parse(raw);
  expect(bundle.schema_version).toBe(1);
  expect(bundle.output_settings.endpoint).toBe("srt://[REDACTED]");
  expect(bundle.output_status.single_stream_endpoint).toBe("srt://[REDACTED]");
  expect(bundle.output_status.streaming_error).toEqual({ code: "connection_failed", message: "Connection failed" });
  expect(Object.keys(bundle.capabilities).sort()).toEqual([
    "available_encoders", "ffmpeg_available", "ffprobe_available", "native_audio", "native_capture",
    "recording_available", "streaming_available",
  ]);
  const collision = `${BASE}?passphrase=Flat+Stream`;
  let error: unknown;
  try {
    buildDiagnosticBundle({ ...diagnostics, singleStreamUrl: collision });
  } catch (cause) {
    error = cause;
  }
  expect(error).toBeInstanceOf(Error);
  if (error instanceof Error) {
    for (const surface of [error.message, String(error), JSON.stringify(error), error.stack ?? ""]) {
      noLeaks(surface, [collision, "Flat+Stream", "Flat Stream"]);
    }
    expect(error.message).toBe(SAFE_EXPORT_ERROR);
  }
});

it("srt_stream_error_hides_labeled_and_bare_credential_forms", () => {
  const detached = 'S7 labeled "credential" \\tail';
  const label = `FFmpeg reported 'PASSphrase': ${JSON.stringify(detached)}`;
  const labeled = streamError(new Error(label));
  noLeaks(labeled, [detached]);
  expect(labeled).toBe(FALLBACK);
  const encoded = [PASS, STREAM_ID].flatMap((secret) => [
    percent(secret), percent(secret).replace(/%[\dA-F]{2}/g, (escape) => escape.toLowerCase()),
    JSON.stringify(secret).slice(1, -1), secret,
  ]);
  for (const request of [{ url: PASTED }, { url_base: `  ${PASTED.replace("srt://", "SrT://")}  ` }]) {
    for (const form of [RAW_PASS, RAW_ID, ...encoded, PASTED]) {
      const error = streamError(`FFmpeg reported ${form}`, [request]);
      noLeaks(error);
      expect(error).toBe(FALLBACK);
    }
  }
  const malformed = "MalformedS7pass%Q1";
  const error = streamError(`FFmpeg reported ${malformed}`, [{ url: `${BASE}?passphrase=${malformed}` }]);
  noLeaks(error, [malformed]);
  expect(error).toBe(FALLBACK);
  const unrelated = "Connection closed by peer";
  expect(streamError(new Error(unrelated), [{ url: PASTED }])).toBe(unrelated);
  const caseSensitive = `FFmpeg reported ${percent(PASS).replace("BrowserS7", "browserS7")}`;
  expect(streamError(caseSensitive, [{ url: PASTED }])).toBe(caseSensitive);
});
