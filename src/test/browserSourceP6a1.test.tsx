import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { Inspector } from "../components/Inspector";
import { createBrowserApi } from "../lib/browserEngine";
import { parseProject, serializeProject } from "../lib/projectJson";
import { defaultTransform, sanitizeLayer } from "../lib/scene";
import { createTauriApi, type StudioApi } from "../lib/studioApi";
import { resetStudio, useStudio } from "../store/studio";

const A = "p6a1-scene-a";
const B = "p6a1-scene-b";
const LAYER = "p6a1-layer";
const MAX_HTML = 1_048_576;
const MAX_TICKET = 9_007_199_254_740_991;
const URL = "https://p6a1-private-host.example/p6a1-private-path?p6a1-private-key=p6a1-private-value#p6a1-private-fragment";
const LOCALHOST = "http://localhost:8080/overlay?q=1#start";
const CSS = "body { --p6a1-private-css: 1; }";
const FILENAME = "p6a1-private-file.HTML";
const TITLE = "p6a1-private-document-title";
const HTML = `<!doctype html><title>${TITLE}</title><p>本文</p>`;
const PRIVATE_ERROR = 'p6a1-private-error-"\\';
const PRIVATE_STATUS = "p6a1-private-status";
const CONTENT_MARKERS = [
  "p6a1-private-host", "p6a1-private-path", "p6a1-private-key", "p6a1-private-value",
  "p6a1-private-fragment", FILENAME, TITLE, "p6a1-private-css", PRIVATE_ERROR, PRIVATE_STATUS,
];

const READY = { state: "ready", reason: null } as const;
const STARTING = { state: "starting", reason: null } as const;
const RESTARTING = { state: "restarting", reason: "timeout" } as const;
const APPROVAL = { state: "blocked", reason: "localhost_approval_required" } as const;
const HTML_REQUIRED = { state: "unconfigured", reason: "local_html_required" } as const;
const UNAVAILABLE = { state: "unavailable", reason: "browser_only" } as const;

const sparse = {
  kind: "browser", url: "https://example.org/overlay?k=v#f", width: 96, height: 80,
  css: "body { color: red; }", fps: 24,
} as const;
const explicitDefaults = {
  shutdown_when_hidden: false, refresh_on_activate: false, audio_routing: "disabled", local_html: false,
} as const;
const nondefaults = {
  shutdown_when_hidden: true, refresh_on_activate: true, audio_routing: "monitor", local_html: true,
} as const;

type Project = ReturnType<typeof parseProject>;
type Layer = Project["slides"][number]["layers"][number];
type Status = Awaited<ReturnType<StudioApi["getBrowserSourceStatus"]>>;

const transform = defaultTransform({ width: 96, height: 80 });

async function projectJson(kind: object, second = kind) {
  const api = createBrowserApi();
  const seed = JSON.parse(await api.exportProjectJson());
  return {
    ...seed,
    slides: [
      { id: A, name: "Preview A", layers: [{ id: LAYER, name: "Overlay A", transform, kind }] },
      { id: B, name: "Preview B", layers: [{ id: LAYER, name: "Overlay B", transform, kind: second }] },
    ],
  };
}

function firstLayer(project: Project): Layer {
  const layer = project.slides[0]?.layers[0];
  if (!layer) throw new Error("Expected a layer on the first slide");
  return layer;
}

function browserKind(project: Project) {
  return firstLayer(project).kind;
}

function withoutPrivateText(text: string, markers: readonly string[] = CONTENT_MARKERS) {
  const lower = text.toLowerCase();
  for (const marker of markers) {
    const escaped = JSON.stringify(marker).slice(1, -1);
    const percent = Array.from(new TextEncoder().encode(marker), n => `%${n.toString(16).padStart(2, "0")}`).join("");
    const unicode = marker.split("").map(c => `\\u${c.charCodeAt(0).toString(16).padStart(4, "0")}`).join("");
    for (const form of [marker, escaped, percent, unicode]) {
      expect(lower).not.toContain(form.toLowerCase());
    }
  }
}

function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>(done => { resolve = done; });
  return { promise, resolve };
}

async function flush(run: () => void = () => {}) {
  await act(async () => { run(); });
}

function tick(ms: number) {
  return act(async () => { await vi.advanceTimersByTimeAsync(ms); });
}

const refresh = () => screen.getByRole<HTMLButtonElement>("button", { name: "再読み込み" });
const approve = () => screen.getByRole<HTMLButtonElement>("button", { name: "localhost を許可" });
const chooseHtml = () => screen.getByRole<HTMLButtonElement>("button", { name: "HTML ファイルを選択" });

function fileInput(container: HTMLElement) {
  const input = container.querySelector<HTMLInputElement>('input[type="file"]');
  expect(input).toBeInstanceOf(HTMLInputElement);
  return input!;
}

function commandCode(error: unknown) {
  return error instanceof Error ? error.message : error;
}

async function rejects(promise: Promise<unknown>, code: string) {
  const result = await promise.then(value => ({ value }), error => ({ error: commandCode(error) }));
  expect(result).toEqual({ error: code });
}

async function load(api: StudioApi, json: object) {
  await api.importProjectJson(JSON.stringify(json));
  await resetStudio(api);
  await select(A);
}

function select(slideId: string) {
  return act(async () => {
    await useStudio.getState().selectSlide(slideId);
    useStudio.setState({ selectedLayerId: LAYER });
  });
}

function desktop(status: (slide: string) => Status | Promise<Status>) {
  const statusReply = vi.fn(status);
  const refreshReply = vi.fn(async () => null);
  const beginReply = vi.fn(async (_slideId: string, _layerId: string, _kind: string) => ({ ticket: 1 }));
  const approveReply = vi.fn(async () => null);
  const htmlReply = vi.fn(async () => null);
  const invoke = vi.fn((command: string, args?: Record<string, unknown>): Promise<unknown> => {
    const binding = [String(args?.slideId), String(args?.layerId)] as const;
    switch (command) {
      case "get_browser_source_status": return Promise.resolve(statusReply(binding[0]));
      case "refresh_browser_source": return refreshReply();
      case "begin_browser_source_registration": return beginReply(...binding, String(args?.kind));
      case "approve_browser_localhost": return approveReply();
      case "register_browser_local_html": return htmlReply();
      default: return Promise.reject(new Error(`unexpected IPC: ${command}`));
    }
  });
  const commands = createTauriApi(invoke as Parameters<typeof createTauriApi>[0]);
  const api: StudioApi = {
    ...createBrowserApi(),
    backend: "tauri",
    getBrowserSourceStatus: commands.getBrowserSourceStatus,
    refreshBrowserSource: commands.refreshBrowserSource,
    beginBrowserSourceRegistration: commands.beginBrowserSourceRegistration,
    approveBrowserLocalhost: commands.approveBrowserLocalhost,
    registerBrowserLocalHtml: commands.registerBrowserLocalHtml,
  };
  const calls = (command: string) => invoke.mock.calls.filter(([name]) => name === command);
  return { api, calls, invoke, refreshReply, statusReply, beginReply };
}

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

it("browser_project_json_matches_rust_sparse_defaults_and_strict_import", async () => {
  const legacy = await projectJson(sparse);
  const original = parseProject(JSON.stringify(legacy));
  const withDefaults = parseProject(JSON.stringify(await projectJson({ ...sparse, ...explicitDefaults }, sparse)));
  expect(browserKind(original)).toStrictEqual(sparse);
  expect(browserKind(withDefaults)).toStrictEqual(sparse);
  expect(JSON.parse(serializeProject(withDefaults))).toStrictEqual(JSON.parse(serializeProject(original)));
  const top = JSON.parse(serializeProject(original));
  expect(top).not.toHaveProperty("schema_version");
  expect(top).not.toHaveProperty("version");

  for (const audio_routing of ["monitor", "stream", "record"] as const) {
    const vector = { ...sparse, ...nondefaults, audio_routing };
    const parsed = parseProject(JSON.stringify(await projectJson(vector, sparse)));
    const before = structuredClone(parsed);
    const exported = serializeProject(parsed);
    expect(parsed).toStrictEqual(before);
    expect(JSON.parse(exported).slides[0].layers[0].kind).toStrictEqual(vector);
    expect(browserKind(parseProject(exported))).toStrictEqual(vector);
  }

  const manuallySetDefaults = structuredClone(original);
  Object.assign(browserKind(manuallySetDefaults), explicitDefaults);
  const before = structuredClone(manuallySetDefaults);
  expect(JSON.parse(serializeProject(manuallySetDefaults))).toStrictEqual(top);
  expect(manuallySetDefaults).toStrictEqual(before);

  const layer = firstLayer(original);
  for (const [field, values] of Object.entries({
    shutdown_when_hidden: [null, 0, "true", [], { input: PRIVATE_ERROR }, PRIVATE_ERROR],
    refresh_on_activate: [null, 0, "true", [], { input: PRIVATE_ERROR }, PRIVATE_ERROR],
    local_html: [null, 0, "true", [], { input: PRIVATE_ERROR }, PRIVATE_ERROR],
    audio_routing: [null, false, "MONITOR", {}, PRIVATE_ERROR],
  })) {
    for (const value of values) {
      const kind = { ...sparse, [field]: value };
      const invalid = JSON.stringify(await projectJson(kind, sparse));
      expect(() => parseProject(invalid)).toThrow();
      try {
        parseProject(invalid);
      } catch (error) {
        withoutPrivateText(String(commandCode(error)), [PRIVATE_ERROR]);
      }
      const direct = { ...layer, kind } as Layer;
      expect(sanitizeLayer(direct).kind).toStrictEqual(sparse);
    }
  }

  for (const [edits, expected] of [
    [{ url: "https://ex\tample.org", width: 20, height: 4000, fps: 0 },
      { url: "https://example.org", width: 64, height: 3840, fps: 1 }],
    [{ url: "file://test", width: 64, height: 3840, fps: 60 },
      { url: "", width: 64, height: 3840, fps: 60 }],
    [{ url: "http://example.org", width: 3840, height: 64, fps: 1 },
      { url: "http://example.org", width: 3840, height: 64, fps: 1 }],
    [{ url: "", width: 95.6, height: 80.2, fps: 23.7 },
      { url: "", width: 96, height: 80, fps: 24 }],
    [{ width: 3841, height: 63, fps: 61 }, { width: 3840, height: 64, fps: 60 }],
  ] as const) {
    expect(sanitizeLayer({ ...layer, kind: { ...sparse, ...edits } }).kind)
      .toStrictEqual({ ...sparse, ...expected });
  }
  for (const field of ["width", "height", "fps"]) {
    const invalid = await projectJson({ ...sparse, [field]: 80.5 }, sparse);
    expect(() => parseProject(JSON.stringify(invalid))).toThrow();
  }
});

it("browser_source_tauri_invokes_map_exact_names_and_camel_case_args", async () => {
  const invoke = vi.fn()
    .mockResolvedValueOnce(READY)
    .mockResolvedValueOnce(null)
    .mockResolvedValueOnce({ ticket: MAX_TICKET })
    .mockResolvedValueOnce(null)
    .mockResolvedValueOnce(null)
    .mockRejectedValueOnce("stale_registration");
  const api = createTauriApi(invoke);
  const binding = { slideId: A, layerId: LAYER };
  expect(await api.getBrowserSourceStatus(A, LAYER)).toStrictEqual(READY);
  expect(await api.refreshBrowserSource(A, LAYER)).toBeNull();
  expect(await api.beginBrowserSourceRegistration(A, LAYER, "localhost")).toStrictEqual({ ticket: MAX_TICKET });
  expect(await api.approveBrowserLocalhost(A, LAYER, MAX_TICKET)).toBeNull();
  expect(await api.registerBrowserLocalHtml(A, LAYER, 1, HTML)).toBeNull();
  await rejects(api.registerBrowserLocalHtml(A, LAYER, 1, HTML), "stale_registration");
  expect(invoke.mock.calls).toStrictEqual([
    ["get_browser_source_status", binding],
    ["refresh_browser_source", binding],
    ["begin_browser_source_registration", { ...binding, kind: "localhost" }],
    ["approve_browser_localhost", { ...binding, ticket: MAX_TICKET }],
    ["register_browser_local_html", { ...binding, ticket: 1, html: HTML }],
    ["register_browser_local_html", { ...binding, ticket: 1, html: HTML }],
  ]);
  withoutPrivateText(JSON.stringify(invoke.mock.calls), [FILENAME]);
});

function canvasText() {
  const fillText = vi.fn();
  const strokeText = vi.fn();
  const gradient = { addColorStop: vi.fn() };
  const context = {
    fillText, strokeText, createLinearGradient: () => gradient, createRadialGradient: () => gradient,
    measureText: (text: string) => ({ width: text.length * 8, actualBoundingBoxAscent: 8, actualBoundingBoxDescent: 2 }),
    getImageData: () => ({ data: new Uint8ClampedArray(96 * 80 * 4), width: 96, height: 80 }),
  };
  vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockImplementation(function (this: HTMLCanvasElement) {
    return new Proxy({ ...context, canvas: this }, {
      get(target, key) {
        if (typeof key === "string" && !(key in target)) return () => {};
        return Reflect.get(target, key);
      },
    }) as unknown as CanvasRenderingContext2D;
  });
  vi.spyOn(HTMLCanvasElement.prototype, "toDataURL").mockReturnValue("data:image/png;base64,");
  return {
    read: () => [...fillText.mock.calls, ...strokeText.mock.calls].map(([text]) => String(text)),
    clear: () => { fillText.mockClear(); strokeText.mockClear(); },
  };
}

function assertNoContentElements(container: HTMLElement) {
  expect(container.querySelector("iframe, frame, object, embed")).toBeNull();
  for (const node of container.querySelectorAll("[src], [srcset], [poster], link[href]")) {
    for (const attr of ["src", "srcset", "poster", "href"]) {
      expect(node.getAttribute(attr) ?? "").not.toMatch(/(?:https?:)?\/\//i);
    }
  }
}

it("browser_backend_stays_unavailable_without_loading_content", async () => {
  const fetch = vi.fn(() => Promise.reject(new Error("unexpected fetch")));
  vi.stubGlobal("fetch", fetch);
  const xhr = vi.spyOn(XMLHttpRequest.prototype, "open");
  const canvas = canvasText();
  const api = createBrowserApi();
  await load(api, await projectJson({ ...sparse, url: URL, css: CSS, local_html: true }));
  const before = JSON.parse(await api.exportProjectJson());
  expect(await api.getBrowserSourceStatus(A, LAYER)).toStrictEqual(UNAVAILABLE);
  await rejects(api.getBrowserSourceStatus(A, "absent"), "not_found");
  await rejects(api.getBrowserSourceStatus("absent", LAYER), "not_found");
  for (const action of [
    () => api.refreshBrowserSource(A, LAYER),
    () => api.beginBrowserSourceRegistration(A, LAYER, "local_html"),
    () => api.approveBrowserLocalhost(A, LAYER, 1),
    () => api.registerBrowserLocalHtml(A, LAYER, 1, HTML),
  ]) await rejects(action(), "unavailable");

  const view = render(<Inspector />);
  await flush();
  expect(refresh()).toBeDisabled();
  expect(chooseHtml()).toBeDisabled();
  for (const button of screen.queryAllByRole("button", { name: "localhost を許可" })) {
    expect(button).toBeDisabled();
  }
  expect(view.container.textContent).toMatch(/デスクトップ/);
  await api.renderPreviewFrame(false);
  expect(canvas.read()).toEqual(expect.arrayContaining(["96x80 / 24 FPS"]));
  withoutPrivateText(canvas.read().join(" "));
  assertNoContentElements(view.container);
  expect(fetch).not.toHaveBeenCalled();
  expect(xhr).not.toHaveBeenCalled();
  expect(JSON.parse(await api.exportProjectJson())).toStrictEqual(before);
  expect(JSON.parse(await api.exportDiagnosticBundle())).not.toHaveProperty("browser_sources");
});

it("browser_inspector_refreshes_only_current_selection_and_ignores_stale_status", async () => {
  vi.useFakeTimers();
  let state: Status = READY;
  const host = desktop(() => state);
  await load(host.api, await projectJson({ ...sparse, url: URL }, { ...sparse, url: LOCALHOST }));
  const view = render(<Inspector />);
  const statusCalls = () => host.calls("get_browser_source_status");
  await flush();
  expect(statusCalls()).toEqual([["get_browser_source_status", { slideId: A, layerId: LAYER }]]);
  expect(refresh()).toBeEnabled();

  const refreshGate = deferred<null>();
  host.refreshReply.mockReturnValueOnce(refreshGate.promise);
  await flush(() => {
    fireEvent.click(refresh());
    fireEvent.click(refresh());
  });
  expect(host.calls("refresh_browser_source")).toEqual([
    ["refresh_browser_source", { slideId: A, layerId: LAYER }],
  ]);
  expect(refresh()).toBeDisabled();
  state = STARTING;
  await flush(() => refreshGate.resolve(null));
  expect(statusCalls()).toHaveLength(2);
  const startingText = view.container.textContent;
  state = READY;
  await tick(499);
  expect(statusCalls()).toHaveLength(2);
  await tick(1);
  expect(statusCalls()).toHaveLength(3);
  expect(view.container.textContent).not.toBe(startingText);

  const oldSelection = deferred<Status>();
  host.statusReply.mockReturnValueOnce(oldSelection.promise);
  await tick(500);
  expect(statusCalls()).toHaveLength(4);
  await tick(1_500);
  expect(statusCalls()).toHaveLength(4);
  state = APPROVAL;
  await select(B);
  expect(statusCalls().at(-1)).toEqual(["get_browser_source_status", { slideId: B, layerId: LAYER }]);
  expect(approve()).toBeEnabled();
  await flush(() => oldSelection.resolve(READY));
  expect(approve()).toBeEnabled();
  expect(refresh()).toBeDisabled();

  const oldProject = deferred<Status>();
  host.statusReply.mockReturnValueOnce(oldProject.promise);
  await tick(500);
  const beforeReplacement = statusCalls().length;
  const replacement = await projectJson({ ...sparse, url: LOCALHOST });
  state = UNAVAILABLE;
  await act(async () => {
    await useStudio.getState().importJson(JSON.stringify(replacement));
    await useStudio.getState().selectSlide(B);
    useStudio.setState({ selectedLayerId: LAYER });
  });
  expect(statusCalls()).toHaveLength(beforeReplacement + 1);
  expect(statusCalls().at(-1)).toEqual(["get_browser_source_status", { slideId: B, layerId: LAYER }]);
  const replacementText = view.container.textContent;
  await flush(() => oldProject.resolve(RESTARTING));
  expect(view.container.textContent).toBe(replacementText);
  expect(refresh()).toBeDisabled();

  host.statusReply.mockRejectedValueOnce(new Error(PRIVATE_ERROR));
  await tick(500);
  withoutPrivateText(view.container.textContent ?? "");
  host.statusReply.mockResolvedValueOnce({ state: PRIVATE_STATUS, reason: PRIVATE_ERROR } as unknown as Status);
  await tick(500);
  withoutPrivateText(view.container.textContent ?? "");
  expect(refresh()).toBeDisabled();

  const afterUnmount = deferred<Status>();
  host.statusReply.mockReturnValueOnce(afterUnmount.promise);
  await tick(500);
  const beforeUnmount = statusCalls().length;
  view.unmount();
  await flush(() => afterUnmount.resolve(READY));
  await tick(2_000);
  expect(statusCalls()).toHaveLength(beforeUnmount);
});

function htmlFile(contents: string | Uint8Array<ArrayBuffer>, name = FILENAME) {
  return new File([contents], name, { type: "text/html" });
}

it("browser_localhost_and_local_html_require_explicit_user_actions", async () => {
  vi.useFakeTimers();
  const host = desktop(slide => slide === A ? APPROVAL : HTML_REQUIRED);
  host.beginReply.mockImplementation(async () => ({ ticket: host.beginReply.mock.calls.length }));
  await load(host.api, await projectJson(
    { ...sparse, url: LOCALHOST }, { ...sparse, url: URL },
  ));
  const view = render(<Inspector />);
  const confirm = vi.spyOn(window, "confirm").mockReturnValue(false);
  const approvals = () => host.calls("approve_browser_localhost");
  const registrations = () => host.calls("register_browser_local_html");
  const begins = () => host.calls("begin_browser_source_registration");
  await flush();

  await flush(() => fireEvent.click(approve()));
  expect(begins()).toEqual([
    ["begin_browser_source_registration", { slideId: A, layerId: LAYER, kind: "localhost" }],
  ]);
  expect(approvals()).toHaveLength(0);
  const cancel = screen.queryByRole("button", { name: /キャンセル/ });
  if (cancel) await flush(() => fireEvent.click(cancel));
  else expect(confirm).toHaveBeenCalledTimes(1);
  expect(approvals()).toHaveLength(0);

  confirm.mockReturnValue(true);
  await flush(() => fireEvent.click(approve()));
  const dialog = screen.queryByRole("dialog");
  if (dialog) {
    expect(approvals()).toHaveLength(0);
    const confirmButton = Array.from(dialog.querySelectorAll("button"))
      .find(button => /^(?:許可|localhost を許可|確認)$/.test(button.textContent?.trim() ?? ""));
    expect(confirmButton).toBeDefined();
    await flush(() => fireEvent.click(confirmButton!));
  } else {
    expect(confirm).toHaveBeenCalledTimes(2);
  }
  expect(begins()).toHaveLength(2);
  expect(approvals()).toEqual([
    ["approve_browser_localhost", { slideId: A, layerId: LAYER, ticket: 2 }],
  ]);

  await select(B);
  expect(screen.queryByRole("button", { name: "HTML ファイルを選択" }) ?? null)
    .toSatisfy((button: HTMLButtonElement | null) => button === null || button.disabled);
  await flush(() => fireEvent.click(screen.getByLabelText("ローカル HTML を使用")));
  expect(useStudio.getState().project?.slides[1]?.layers[0]?.kind).toMatchObject({ local_html: true, url: URL });
  expect(chooseHtml()).toBeEnabled();

  async function startSelection() {
    const before = begins().length;
    await flush(() => fireEvent.click(chooseHtml()));
    expect(begins().slice(before)).toEqual([
      ["begin_browser_source_registration", { slideId: B, layerId: LAYER, kind: "local_html" }],
    ]);
    return fileInput(view.container);
  }

  let input = await startSelection();
  await flush(() => fireEvent(input, new Event("cancel", { bubbles: true })));
  expect(registrations()).toHaveLength(0);
  for (const invalid of [
    htmlFile(HTML, "p6a1-private-file.html.txt"),
    htmlFile(""),
    htmlFile("x".repeat(MAX_HTML + 1)),
    htmlFile(new Uint8Array([0xc3, 0x28])),
    htmlFile("a\0b"),
  ]) {
    input = await startSelection();
    await flush(() => fireEvent.change(input, { target: { files: [invalid] } }));
    expect(registrations()).toHaveLength(0);
  }

  input = await startSelection();
  const valid = htmlFile(HTML);
  const htmlTicket = begins().length;
  await flush(() => fireEvent.change(input, { target: { files: [valid] } }));
  expect(registrations()).toEqual([
    ["register_browser_local_html", { slideId: B, layerId: LAYER, ticket: htmlTicket, html: HTML }],
  ]);
  withoutPrivateText(JSON.stringify(host.invoke.mock.calls), [FILENAME]);

  input = await startSelection();
  await select(A);
  await flush(() => fireEvent.change(input, { target: { files: [valid] } }));
  expect(registrations()).toHaveLength(1);
  withoutPrivateText(view.container.textContent ?? "");
});

it("browser_output_placeholder_never_uses_source_labels", async () => {
  vi.useFakeTimers();
  const canvas = canvasText();
  const host = desktop(() => READY);
  await load(host.api, await projectJson({ ...sparse, url: URL, css: CSS, local_html: true }));
  const view = render(<Inspector />);
  await flush();
  expect(screen.getByDisplayValue(URL)).toBeInTheDocument();
  expect(screen.getByDisplayValue(CSS)).toBeInTheDocument();

  host.statusReply.mockResolvedValueOnce({ state: PRIVATE_STATUS, reason: TITLE } as unknown as Status);
  await tick(500);
  withoutPrivateText(view.container.textContent ?? "");
  host.statusReply.mockResolvedValueOnce(READY);
  await tick(500);
  host.refreshReply.mockRejectedValueOnce(new Error(`${PRIVATE_ERROR} ${URL} ${FILENAME} ${TITLE}`));
  await flush(() => fireEvent.click(refresh()));
  withoutPrivateText(view.container.textContent ?? "");

  const web = createBrowserApi();
  await web.importProjectJson(JSON.stringify(await projectJson({ ...sparse, url: URL, css: CSS })));
  await web.renderPreviewFrame(false);
  const drawn = canvas.read();
  expect(drawn).toContain("96x80 / 24 FPS");
  const titles = drawn.filter(text => text !== "96x80 / 24 FPS");
  expect(titles.some(text => /browser|ブラウザ/i.test(text))).toBe(true);
  withoutPrivateText(drawn.join(" "));
  canvas.clear();
  await web.importProjectJson(JSON.stringify(await projectJson({
    ...sparse, url: "https://different.example/a", css: "p { color: green; }", local_html: true,
  })));
  await web.renderPreviewFrame(false);
  expect(canvas.read()).toEqual(drawn);
  assertNoContentElements(view.container);
  expect(screen.getByDisplayValue(URL)).toBeInTheDocument();
  expect(screen.getByDisplayValue(CSS)).toBeInTheDocument();
});
