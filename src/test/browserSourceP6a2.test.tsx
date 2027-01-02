import { createHash } from "node:crypto";
import { readFileSync, readdirSync } from "node:fs";
import { join, relative, resolve } from "node:path";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { AudioMatrix } from "../components/AudioMatrix";
import { Inspector } from "../components/Inspector";
import { createBrowserApi } from "../lib/browserEngine";
import { parseProject, serializeProject } from "../lib/projectJson";
import { defaultTransform } from "../lib/scene";
import { createTauriApi, type StudioApi } from "../lib/studioApi";
import { resetStudio, useStudio } from "../store/studio";

const A = "css-preview";
const B = "css-program";
const LAYER = "shared-browser";
const CSS = "\uFEFF a{opacity:.5}\r\n ";
const LOCALHOST = "http://localhost:31415/";

type Routing = "disabled" | "monitor" | "stream" | "record";
type BrowserAudioStatus = {
  routing: Routing;
  muted: boolean;
  state: "disabled" | "muted" | "silent" | "unavailable" | "starved" | "waiting" | "active";
};
type BrowserAudioApi = {
  getBrowserAudioStatus: (slideId: string, layerId: string) => Promise<BrowserAudioStatus>;
  setBrowserAudioMuted: (slideId: string, layerId: string, muted: boolean) => Promise<void>;
};

function hasBrowserAudioApi(api: StudioApi): api is StudioApi & BrowserAudioApi {
  return "getBrowserAudioStatus" in api && typeof api.getBrowserAudioStatus === "function"
    && "setBrowserAudioMuted" in api && typeof api.setBrowserAudioMuted === "function";
}

function browserAudioApi(api: StudioApi): StudioApi & BrowserAudioApi {
  if (!hasBrowserAudioApi(api)) throw new Error("Browser audio commands are missing");
  return api;
}

function savedProject(url = "https://example.com", css = CSS) {
  return parseProject(JSON.stringify({
    slides: [A, B].map((id, index) => ({
      id,
      name: index === 0 ? "Preview slide" : "Program slide",
      layers: [{
        id: LAYER,
        name: index === 0 ? "Preview browser" : "Program browser",
        kind: { kind: "browser", url, css, width: 64, height: 64, fps: 30 },
        transform: defaultTransform(),
      }],
    })),
    audio_sources: [{
      id: "desk-input", name: "Desk input", kind: { kind: "device", device_id: "desk-device" },
    }],
  }));
}

function initialize(api: StudioApi, project = savedProject()) {
  resetStudio(api);
  useStudio.setState({ project });
  selectBinding(A);
}

function selectBinding(slideId: string) {
  useStudio.getState().selectSlide(slideId);
  useStudio.getState().selectLayer(LAYER);
}

function storedKind(slideId: string) {
  const layer = useStudio.getState().project.slides.find((slide) => slide.id === slideId)
    ?.layers.find(({ id }) => id === LAYER);
  if (layer?.kind.kind !== "browser") throw new Error("Expected selected Browser layer");
  return layer.kind;
}

function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((done) => { resolve = done; });
  return { promise, resolve };
}

function inspector() {
  return <Inspector />;
}

function routingSelect(scope: HTMLElement) {
  return within(scope).getByRole("combobox", { name: /音声ルーティング/ });
}

function muteButton(scope: HTMLElement) {
  return within(scope).getByRole("button", { name: /ミュート/ });
}

afterEach(() => {
  cleanup();
  resetStudio(createBrowserApi());
  vi.restoreAllMocks();
});

it("browser_inspector_and_matrix_share_routing_and_mute_state", async () => {
  const project = savedProject();
  const browser = createBrowserApi();

  const getBrowserAudioStatus = vi.fn<BrowserAudioApi["getBrowserAudioStatus"]>();
  const muted = new Map<string, boolean>();
  const api: StudioApi & BrowserAudioApi = {
    ...browser,
    getBrowserAudioStatus: getBrowserAudioStatus.mockImplementation(async (slideId) => {
      const routing: Routing = storedKind(slideId).audio_routing ?? "disabled";
      const isMuted = muted.get(slideId) ?? false;
      return { routing, muted: isMuted, state: routing === "disabled" ? "disabled" : isMuted ? "muted" : "active" };
    }),
    setBrowserAudioMuted: vi.fn<BrowserAudioApi["setBrowserAudioMuted"]>(async (slideId, _layerId, value) => {
      muted.set(slideId, value);
    }),
  };
  initialize(api, project);
  const updates = vi.fn();
  const unsubscribe = useStudio.subscribe((current, previous) => {
    if (current.project !== previous.project) updates(current.project);
  });
  try {
    render(<><section aria-label="Inspector test">{inspector()}</section>
      <section aria-label="Matrix test"><AudioMatrix /></section></>);
    const panel = screen.getByRole("region", { name: "Inspector test" });
    const matrix = screen.getByRole("region", { name: "Matrix test" });
    const previewRow = within(matrix).getByRole("row", { name: /Preview browser/ });
    const programRow = within(matrix).getByRole("row", { name: /Program browser/ });
    expect(within(matrix).getByText("Desk input")).toBeInTheDocument();
    for (const label of [/モニター/, /配信/, /録画/]) {
      expect(within(matrix).getByRole("meter", { name: label })).toBeInTheDocument();
    }

    const selection = routingSelect(panel);
    expect(within(selection).getAllByRole("option").map((option) => option.textContent))
      .toEqual(["無効", "モニター", "配信", "録画"]);
    for (const routing of ["monitor", "stream", "record"] as const) {
      updates.mockClear();
      const editor = routing === "stream" ? routingSelect(previewRow) : selection;
      fireEvent.change(editor, { target: { value: routing } });
      await waitFor(() => expect(selection).toHaveValue(routing));
      expect(routingSelect(previewRow)).toHaveValue(routing);
      expect(routingSelect(programRow)).toHaveValue("disabled");
      expect(storedKind(A).audio_routing).toBe(routing);
      expect(storedKind(A).css).toBe(CSS);
      expect(updates).toHaveBeenCalledTimes(1);
    }
    const previewMute = muteButton(previewRow);
    expect(previewMute).toHaveAttribute("aria-pressed", "false");
    fireEvent.click(previewMute);
    await waitFor(() => expect(muteButton(panel)).toHaveAttribute("aria-pressed", "true"));
    expect(previewMute).toHaveAttribute("aria-pressed", "true");
    expect(muteButton(programRow)).toHaveAttribute("aria-pressed", "false");
    expect(api.setBrowserAudioMuted).toHaveBeenCalledExactlyOnceWith(A, LAYER, true);
    expect(selection).toHaveValue("record");
    expect(within(previewRow).getByRole("status")).toBeInTheDocument();
  } finally {
    unsubscribe();
  }

  const roundTrip = parseProject(serializeProject(useStudio.getState().project));
  await browser.importProjectJson(serializeProject(roundTrip));
  const browserAudio = browserAudioApi(browser);
  await expect(browserAudio.getBrowserAudioStatus(A, LAYER)).resolves.toEqual({
    routing: "record", muted: false, state: "unavailable",
  });
  await expect(browserAudio.getBrowserAudioStatus(B, LAYER)).resolves.toEqual({
    routing: "disabled", muted: false, state: "disabled",
  });
  await expect(browserAudio.setBrowserAudioMuted(A, LAYER, true)).rejects.toThrow("unavailable");

  const invoke = vi.fn().mockResolvedValue(null);
  const tauri = browserAudioApi(createTauriApi(invoke));
  await expect(tauri.getBrowserAudioStatus(A, LAYER)).resolves.toBeNull();
  await expect(tauri.setBrowserAudioMuted(A, LAYER, true)).resolves.toBeNull();
  expect(invoke.mock.calls).toEqual([
    ["get_browser_audio_status", { request: { slideId: A, layerId: LAYER } }],
    ["set_browser_audio_muted", { request: { slideId: A, layerId: LAYER, muted: true } }],
  ]);
});

it("invalid_css_is_announced_and_never_committed", async () => {
  initialize(createBrowserApi());
  render(inspector());
  const field = screen.getByRole("textbox", { name: /CSS/i });
  const commit = (css: string) => {
    field.focus();
    fireEvent.change(field, { target: { value: css } });
    fireEvent.blur(field);
  };
  let fixedError: string | undefined;
  for (const invalid of ["private-marker\0", "\uD800", `a${"é".repeat(32_768)}`]) {
    commit(invalid);
    const alert = await screen.findByRole("alert");
    const text = alert.textContent?.trim();
    expect(text).toBeTruthy();
    fixedError ??= text;
    expect(text).toBe(fixedError);
    expect(text).not.toContain("private-marker");
    expect(field).toHaveAccessibleDescription(text);
    expect(field).toHaveValue(invalid);
    expect(storedKind(A).css).toBe(CSS);
  }
  for (const valid of ["é".repeat(32_768), ""]) {
    commit(valid);
    expect(storedKind(A).css ?? "").toBe(valid);
    expect(screen.queryByRole("alert")).toBeNull();
  }
});

function dialogHarness() {
  const ticket = deferred<Awaited<ReturnType<StudioApi["beginBrowserSourceRegistration"]>>>();
  const browser = createBrowserApi();
  const request = vi.fn().mockReturnValue(ticket.promise);
  const approve = vi.fn<StudioApi["approveBrowserLocalhost"]>().mockResolvedValue(undefined);
  const api = { ...browser, beginBrowserSourceRegistration: request, approveBrowserLocalhost: approve };
  initialize(api, savedProject(LOCALHOST));
  render(inspector());
  const trigger = screen.getByRole("button", { name: /localhost.*接続確認/ });
  return { approve, request, ticket, trigger };
}

function activateWithKeyboard(button: HTMLElement) {
  button.focus();
  fireEvent.keyDown(button, { key: "Enter", code: "Enter" });
  // jsdom does not dispatch the native keyboard-generated button click.
  fireEvent.click(button, { detail: 0 });
  fireEvent.keyUp(button, { key: "Enter", code: "Enter" });
}

it("localhost_dialog_focuses_cancel_and_restores_trigger_on_escape", async () => {
  for (const action of ["Escape", "cancel"]) {
    const { approve, request, ticket, trigger } = dialogHarness();
    activateWithKeyboard(trigger);
    expect(request).toHaveBeenCalledTimes(1);
    expect(screen.queryByRole("dialog")).toBeNull();
    await act(async () => ticket.resolve(101));
    const dialog = await screen.findByRole("dialog", { name: "localhost への接続確認" });
    expect(dialog).toHaveAttribute("aria-modal", "false");
    expect(dialog).toHaveAccessibleDescription();
    const cancel = within(dialog).getByRole("button", { name: "キャンセル" });
    await waitFor(() => expect(cancel).toHaveFocus());
    if (action === "Escape") {
      const event = new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true });
      fireEvent(cancel, event);
      expect(event.defaultPrevented).toBe(true);
    } else {
      fireEvent.click(cancel);
    }
    await waitFor(() => expect(dialog).not.toBeInTheDocument());
    expect(trigger).toHaveFocus();
    expect(approve).not.toHaveBeenCalled();
    cleanup();
  }
});

it("localhost_dialog_does_not_steal_focus_after_binding_change", async () => {
  for (const initiallyOpen of [false, true]) {
    const { approve, ticket, trigger } = dialogHarness();
    activateWithKeyboard(trigger);
    if (initiallyOpen) {
      await act(async () => ticket.resolve(102));
      expect(await screen.findByRole("dialog")).toBeInTheDocument();
    }
    act(() => selectBinding(B));
    const field = screen.getByRole("textbox", { name: /CSS/i });
    field.focus();
    if (!initiallyOpen) await act(async () => ticket.resolve(103));
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(field).toHaveFocus();
    expect(approve).not.toHaveBeenCalled();
    cleanup();
  }

  const { approve, ticket, trigger } = dialogHarness();
  activateWithKeyboard(trigger);
  await act(async () => ticket.resolve(104));
  const dialog = await screen.findByRole("dialog");
  // Disable the trigger while the dialog is open, keeping the binding and inspector.
  if (!(trigger instanceof HTMLButtonElement)) throw new Error("Expected a dialog trigger button");
  trigger.disabled = true;
  fireEvent.keyDown(within(dialog).getByRole("button", { name: "キャンセル" }), { key: "Escape" });
  await waitFor(() => expect(dialog).not.toBeInTheDocument());
  expect(document.activeElement).toHaveAttribute("tabindex", "-1");
  expect(document.activeElement).not.toBe(trigger);
  expect(approve).not.toHaveBeenCalled();
});

// Byte-for-byte baseline from the 27815ee Git blobs, including the frozen 6A-1 suites.
const PROTECTED_SHA256 = {
  "Cargo.lock": "f405c17ab4fba74fb375e2098cba6a169d2012740447628a093715b5a79c5a71",
  "Cargo.toml": "f27863f4017eba8217974f469bbf147639523475fa0d7c4a96469c2cf54db85b",
  "crates/flat-audio/Cargo.toml": "a1ae7a2922cadca6b19aa0ea383057d9832b6117b5685752b2f137ed1c30e955",
  "crates/flat-capture/Cargo.toml": "efa50f654cae214266985a88afd0d5985426cc092fb9644cca1c1b6afe8c5126",
  "crates/flat-capture/tests/browser_host_p6a1_acceptance.rs": "33236f4957ab51cfe68e01a6ac2c817d1dac21acf4fb3221b47737ef65fbe314",
  "crates/flat-core/Cargo.toml": "87560d4c8b2b1096694f934c950ba533ee0751634f762859046bd57a2f59f9d5",
  "crates/flat-core/tests/browser_source_p6a1_acceptance.rs": "0c39fdfd04a40ebff1af9e2432676d1c6a51d7ea559b6bcec0e1d90e659df8ba",
  "crates/flat-output/Cargo.toml": "63b5cac638a90dde615c7e51c024ae4b154fc9844a570f734caf0b3ab2420a10",
  "crates/flat-render/Cargo.toml": "ce491d6a5a933edef07a3a86f1e931179f57d8e5f5653ea0b13d654921c53ac4",
  "crates/flat-render/tests/browser_source_p6a1_acceptance.rs": "71d53b02f035021cd97d755982a33f02627d7a7d24d412a0ef38a3a37ec373e8",
  "package.json": "eb8673b3a8011727eb7964d059952c93ecff210c5e43c3f9b9adda833012314e",
  "patches/wry/.cargo-ok": "afbf9d0f3560b0fd7795e81c42a0a79ee6b6fc67e064f77826aee642cad28d91",
  "patches/wry/.cargo/config.toml": "0c9559057a73238c99857c7bc3b58243306ebcfe3dcc4c90027da2502186eb11",
  "patches/wry/.cargo_vcs_info.json": "eea24d7ba88cadd6bbb5bc427c7aeca758d318eaf24057ed7c8ba67892e926bb",
  "patches/wry/.gitignore": "dadf1c3dd73d49c9bce82d54a2a141e2712ab11df1d97b0d6ae99bb591ff440c",
  "patches/wry/.license_template": "9aca48869404894538e54a881bcc2ece2142a709b665ced1fd2d284ae7c44595",
  "patches/wry/CHANGELOG.md": "6a4c7445bdb32abeca99099f4c8954792d7042857fb60f096185fc038355a7c2",
  "patches/wry/Cargo.lock": "db43c81b8390067ab623d10af87f62078d345c15e96979c098df6f49fd8fd8cf",
  "patches/wry/Cargo.toml": "6cf3440d66f76beb07d799b671f731939e7b1af751b1c8f38527329eb621c222",
  "patches/wry/Cargo.toml.orig": "4d26a854a03d6a74e6f91a9cb35f6925eb9631ce70e8a85e70519d39518dd67e",
  "patches/wry/LICENSE-APACHE": "a60eea817514531668d7e00765731449fe14d059d3249e0bc93b36de45f759f2",
  "patches/wry/LICENSE-MIT": "ef88893533af22ffbb68ceef0724ba1389518df26165a34f3c99ad30b884df4f",
  "patches/wry/LICENSE.spdx": "26235c41e314fb0da35b33b2bb5bcbc4dd523839f8eeca52efcd43586f441fb5",
  "patches/wry/MOBILE.md": "7e4311eb2128c6605b51b3f4c3578f8e49c2595ada41986a8bc09bf20950fd08",
  "patches/wry/README.md": "cfa18c4d0e5a72d02b71e28c381de76d870d2adac8acf7b077071a5431ee536d",
  "patches/wry/SECURITY.md": "84ed305e72c0348770feb82dacd98478ad7fc024eedd29e9e9794025f8e04bfe",
  "patches/wry/build.rs": "689c618b57d95f2d9e4578744c8126615d93c5624d9b3747af20650e577ccb1b",
  "patches/wry/examples/async_custom_protocol.rs": "69304ca4cf9cf6e7ea513c62e14f2af06272c95fef76e920ecd0eff946239b27",
  "patches/wry/examples/cookies.rs": "ef2f4464f9fa5c536e17f3f9ff46f557e99ad6e3aa5e46e37d53ae96f50a412f",
  "patches/wry/examples/custom_protocol.rs": "6b45e6ad1ba7b9b86a679065fd58a9339daa2a1d85760a95ad1cb8f52d80ed37",
  "patches/wry/examples/custom_protocol/index.html": "86a935667a25d8cc7d4ccbff68b6067c702efc6bc435dc62ce46a498a87678e7",
  "patches/wry/examples/custom_protocol/script.js": "6e08b96e8e1e0a3acb924a4ea63d45f45544ed82b253b8b9e33aace1e323656e",
  "patches/wry/examples/custom_protocol/subpage.html": "39a21e00664d114f7d6a0c841be473deb0c5e142712decb711377e86c48afd51",
  "patches/wry/examples/custom_protocol/wasm.wasm": "2cb1a33779de77d7cc016d934f91262b0984ec695e1f8dda9ba3c33725f5ef1b",
  "patches/wry/examples/custom_titlebar.rs": "2cea5714dfcaefee33b1f189fe0f0caa5b8d646285ee1842e5be5691ac8806ba",
  "patches/wry/examples/gtk_multiwebview.rs": "6f5f4b388e645db45a18f7ed9266b3bcf52a8fa083dbcd9e21b60ac36d35d806",
  "patches/wry/examples/gtk_opengl.rs": "749fd3f3c1e9e8e2f36f23f056e0b54efc4341e4e9b0a424806dc37d57936c03",
  "patches/wry/examples/multiwebview.rs": "ed7084e36721efa615a33533d454788896f98118f6019805333e865fa473ee81",
  "patches/wry/examples/multiwindow.rs": "2bfdf4f95794af2de5929b78b464b4d08062bb3a10200ab5d945fee0e1ff2c44",
  "patches/wry/examples/permission_handler.rs": "4ce919e92462170937ef0b1f20f18e7e91f68c85160aad021b1449e00f19fc25",
  "patches/wry/examples/reparent.rs": "9ad2e4b46eeab665bee9cfb19f8407f5f5fd7cce34cb010d56e043ff36c6a534",
  "patches/wry/examples/simple.rs": "dd060533de836fae76add7185a6c41a7577271aed7cb38e6e55d612512a75c09",
  "patches/wry/examples/streaming.rs": "2b7ba171bda541166aab6926601904cc49a43c63f894165e619249e501e8d122",
  "patches/wry/examples/streaming/index.html": "7eb6977535c62e269b91f85ea6fd5e2ac0da4e8afd33d925e6ffeebe2f1b31d3",
  "patches/wry/examples/transparent.rs": "0f1f428e5ae771725b886108fa595892b5d3303146d761e86c31d700920eee08",
  "patches/wry/examples/wgpu.rs": "af20bbceb87b097d66388895575322f6d709f7e0388cbd4c59cd6d61f5157a40",
  "patches/wry/examples/window_border.rs": "3caaf470a8872c6bb3c3b37275f20a661df40f27873f59c0dfa4836331abe5e9",
  "patches/wry/examples/winit.rs": "fd1263474c2dd3057beeab2d3e582f6d35df8b049c37655d86a4ddba5c4b94cd",
  "patches/wry/renovate.json": "32cf3c60bb8d28e5bb05d6564f413edcf8440261de9c6d9e2882f948a61a26a2",
  "patches/wry/rustfmt.toml": "355f303583e15d1518e0c89eeaf2a4034bcc7c2a292087dfc17d00dc8173a5fd",
  "patches/wry/src/android/binding.rs": "eff325977f9eec88ba41ae0d44273889371caabad2f338743b7228a227abb78d",
  "patches/wry/src/android/kotlin/Ipc.kt": "02502f453b8b3749a4375d587c62837c1ce7f38bba8e259b9417dda8b23c258e",
  "patches/wry/src/android/kotlin/Logger.kt": "6ef1209ea4a45ef236fd4e2b0d1c2b086bc99ddb31a4e1d9da171f45c06a51fe",
  "patches/wry/src/android/kotlin/PermissionHelper.kt": "15fbd8ac2606c9f930cfd047a1074cedec286b7257e2a644e5caa45fdcab74e4",
  "patches/wry/src/android/kotlin/Rust.kt": "2e3def5431e17a650c6813068e65efb755d92c7dc9fb18119e0d177aad1bc833",
  "patches/wry/src/android/kotlin/RustWebChromeClient.kt": "5e225fc1a85e769e4a666b7cd47946356e742190060803ecb31a12a68bf1ce06",
  "patches/wry/src/android/kotlin/RustWebView.kt": "47fd957ed1c1d3f9e2ccb33b07499217710ada99bfc0bc6e9d0acb8535ec408b",
  "patches/wry/src/android/kotlin/RustWebViewClient.kt": "72dd71d85fbed910a7273f12316b58260bd3c4e15619cfa5d2b2e65c3301c477",
  "patches/wry/src/android/kotlin/WryActivity.kt": "89d95df3757008680ed0371ad0479c9246e6210699a62964201b80c63e36171a",
  "patches/wry/src/android/kotlin/proguard-wry.pro": "4c56b98a0e741bb964b3daad163cfd80e713e7076f4ac6851e0a276c815d1887",
  "patches/wry/src/android/main_pipe.rs": "6997df01a12a36d6eace24cc447ca3b9586f65c8da868018b847571876aad10c",
  "patches/wry/src/android/mod.rs": "85efbb8eafb912b90f59858e46753205f05e4dc4eee97c6d3b45d0806457b39d",
  "patches/wry/src/custom_protocol_workaround.rs": "935978a09fb1cef8ce8f02983289314cac0e6b0cb939368f354f9a7369baf5ff",
  "patches/wry/src/error.rs": "249043dca8048eac1e16dcd4eaea4382023c7914aa74c28397a453927e254965",
  "patches/wry/src/inject_initialization_scripts.rs": "841aa0089a7eac7734db8578910648beae018e0a4e2919a823d5ffdd12d2e587",
  "patches/wry/src/lib.rs": "b2932963db1e72ba871953969b73f614a448c40a1acf5f45ef462ab77224c538",
  "patches/wry/src/permissions.rs": "4d933418850508a0423cdbe45fd091d0f8eeb3ccab06c9ee70dbf354032552ea",
  "patches/wry/src/proxy.rs": "c72606d68787704fa91088d81f6b495fc05ce92ba77845339819b4d0c004a8f0",
  "patches/wry/src/util.rs": "5f1b64eab6c81dea1c6ce7f955d2a7888b368ef9fcbe574bb1187e4046135e98",
  "patches/wry/src/web_context.rs": "dd9912d669f3a5de10aeda7b8e1361751a1137a602385d31964439f101773aac",
  "patches/wry/src/webkitgtk/drag_drop.rs": "e3e52b6c32543c7e415244766a4a9da1decb028b50ccaaf3d981f8566acc8ed8",
  "patches/wry/src/webkitgtk/mod.rs": "a2b2640f34d99fdec40127a8f6f6386e1efd0bae8be772fadf749446d0ffd172",
  "patches/wry/src/webkitgtk/synthetic_mouse_events.rs": "e928ecad26924d354db0bd769d3d525da36cde17ed6cee95ca78029d9ee54c8d",
  "patches/wry/src/webkitgtk/web_context.rs": "c501dfc6be57498ffb9679f9d381a9aff3c2833d3f6b8a6d5349b338c2ae4cf0",
  "patches/wry/src/webview2/composition.rs": "d17c12d8a16ca8839ace62074fe07b3f56831c5923dba29a4cea8dbd151f31a8",
  "patches/wry/src/webview2/drag_drop.rs": "738203dca40ed827a8f66991a9fe679e12dd9a169b4e57a798da5edc5399f10e",
  "patches/wry/src/webview2/mod.rs": "702bdf9328c8123759b932ae9474d77756edbe6987108d73300d5fd71499adfe",
  "patches/wry/src/webview2/util.rs": "f29ff3886dcf73982079e5bc56a6c2e3aa9788f5859834df6a7703ad9bcc7c21",
  "patches/wry/src/wkwebview/class/document_title_changed_observer.rs": "1a549cb2ef34ed21b0c43b30b96494ebd270225df4fe46c256f1cdcccff15c28",
  "patches/wry/src/wkwebview/class/mod.rs": "f20048d06e0098d25eee0c549eb7fe26b20d041ada2fe1daf7771125fd44a7b8",
  "patches/wry/src/wkwebview/class/url_scheme_handler.rs": "cf844d0f14b676e59da898a68ec7098cdce5bd145993b8e16d4e6fe53e76d2cf",
  "patches/wry/src/wkwebview/class/wry_download_delegate.rs": "4bccb4cbd037a5b704c1ce6633ef64614cf9340cb930285bccc63a6846dfe8dd",
  "patches/wry/src/wkwebview/class/wry_navigation_delegate.rs": "910165f5234cef00bf32f2164423998473644d1e9af2d2624452af08cc5a6803",
  "patches/wry/src/wkwebview/class/wry_web_view.rs": "22ce804dfaf482a3d1ff8d54b6b253206e4b2fac4547177971fb042eeeb1e24d",
  "patches/wry/src/wkwebview/class/wry_web_view_delegate.rs": "c9b134859f730a9f7bf40657dd7ef021825b21dbb545f5add2be6341236dfc9b",
  "patches/wry/src/wkwebview/class/wry_web_view_parent.rs": "bf92ae18560a56ee0821f4d74da543ac499f91b4fcaefa076225ed317437085a",
  "patches/wry/src/wkwebview/class/wry_web_view_ui_delegate.rs": "763a973bee9d1f0004eb1d096556acc9e8ee1114975620f5d0660724c70fb7e1",
  "patches/wry/src/wkwebview/download.rs": "0d6ed2562fbf1fec2afe1a474a5a45c0bb4cbbdcecdb491a88efed5409a1f6d9",
  "patches/wry/src/wkwebview/drag_drop.rs": "d0ab5dea78c705133f17137fe570161abd45d978f0d3d9b1ed4ba0c191845cc0",
  "patches/wry/src/wkwebview/ios/WKWebView.rs": "6948d0428e07f94c3a54192a450f64cea4b4d145adbf14cf4c918f1dc65c96cc",
  "patches/wry/src/wkwebview/ios/mod.rs": "03823ce7c572f1ed345ae4ef6ec63e8ce4df1f0a7d3ad0efebb36dd6a7c18dd1",
  "patches/wry/src/wkwebview/mod.rs": "4924238c832e40ed132c8a04e5aeccf21fc2b6fcd2ea578a3126de6a1a5b0b42",
  "patches/wry/src/wkwebview/navigation.rs": "d8b300068ab5f3772ba61a2c3886693dfe022c5b547fae214b29c993e91eb153",
  "patches/wry/src/wkwebview/proxy.rs": "af9b9ef830b2528d0be667ce899fd33997a615002f2904dafe90d3195ed821b9",
  "patches/wry/src/wkwebview/synthetic_mouse_events.rs": "1a59d449b985266c58a296cb2bf40fb40fb1e37e27ccae40042253d7faad432b",
  "patches/wry/src/wkwebview/util.rs": "c7be7b4421d3d4ba06a61d39f4efc3ada0eb3e2d691078aa842c3ae76f95e755",
  "pnpm-lock.yaml": "a6c2986e56f67cdd3909429eb7843b1a30a3a4e8edaeb3e79f1bebbef9833751",
  "src-tauri/Cargo.toml": "f1bf419d765d5446d2ee7fed7c424ca4196c648fe6783b38a92bbfa5718e6efa",
  "src-tauri/capabilities/default.json": "0eea35a3b06b4496261d2a7c32e46efad76ae0d187e7bae1ffe4027fc734648e",
  "src-tauri/tauri.conf.json": "4b807998fa1ab83e21fa5ff3b6268b5d90e22f0f813e34578be7f21c880c8820",
  "src-tauri/tests/browser_source_p6a1_acceptance.rs": "89748ae49bca170638cba2219b79dfc08178bf97155ece3f1da505827535b4b1",
  "src/test/browserSourceP6a1.test.tsx": "cfddda8c9985e2b910e2c86d41a7c053e3bd935abd95e27c6db1dbafffd3923f",
  "src/test/contract.test.ts": "51779931d27cf5ebcff946beea1148125043d3609ac9626771f3b27ab60bbf79",
  "src/test/fixtures/rust-core.json": "67d323ecdfc581dded765cf729b3c9df0f3aeb2bab44e66502b2f0bcdb58468c",
  "src/test/updater.test.tsx": "69522ad461a117ce3356a2341938e2188cbae8ef3ecd3fb0922a175ca8ff1ef7",
} as const;

it("p6a2_protected_baseline_matches_27815ee", () => {
  const root = resolve(process.cwd());
  for (const [path, expected] of Object.entries(PROTECTED_SHA256)) {
    const bytes = readFileSync(join(root, path));
    expect(createHash("sha256").update(bytes).digest("hex"), path).toBe(expected);
  }
  const patches = "patches/wry/";
  const entries = readdirSync(join(root, patches), { recursive: true, withFileTypes: true });
  const actualPatchFiles = entries.filter((entry) => !entry.isDirectory()).map((entry) => {
    return relative(root, join(entry.parentPath, entry.name)).replaceAll("\\", "/");
  });
  expect(actualPatchFiles.sort()).toEqual(Object.keys(PROTECTED_SHA256).filter((path) => path.startsWith(patches)).sort());
  const capabilities: unknown = JSON.parse(readFileSync(join(root, "src-tauri/capabilities/default.json"), "utf8"));
  expect(capabilities).toMatchObject({ permissions: ["core:default"] });
});
