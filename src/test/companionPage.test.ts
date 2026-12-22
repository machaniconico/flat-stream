// @vitest-environment node
// F3 Companion Deck モバイル画面の独立受け入れテスト(SPEC §8.6)。
// deck.{html,css,js} を毎回新しい JSDOM に読み込み、時計と fetch を差し替えて実行する。
import { readFileSync } from "node:fs";
// @ts-expect-error jsdom は型定義を同梱していない
import { JSDOM } from "jsdom";
import { afterEach, describe, expect, it, vi } from "vitest";

const read = (name: string) => readFileSync(`${process.cwd()}/src-tauri/src/companion/${name}`, "utf8");

const TOKEN = "A1b2C3d4E5f6G7h8I9j0K1l2M3n4O5p6Q7r8S9t0-_x";
const TOKEN2 = "Z9y8X7w6V5u4T3s2R1q0P9o8N7m6L5k4J3i2H1g0_-z";
const ORIGIN = "http://127.0.0.1:4466";
const RESCAN = "PC の QR コードをもう一度読み取ってください";
const DISCONNECTED = "接続が切れました";
const NOT_PERMITTED = "PC の設定で許可すると使えます";
const OUTPUT_BUTTON = /(録画|配信)を(開始|停止)/;

type Win = any;
type Mode = "ok" | "fail" | "unauthorized" | "hang";

interface Call {
  method: string;
  path: string;
  headers: Record<string, string>;
  body: string;
  at: number;
}

function deckState(outputControl = false, name = "本編") {
  return {
    revision: 1,
    permissions: { outputControl },
    slides: { activeId: "s1", items: [{ id: "s1", name: "オープニング" }, { id: "s2", name }] },
    audio: [{ id: "mic", name: "マイク", muted: false }],
    soundboard: [{ id: "p1", name: "拍手" }],
    output: {
      recording: { live: false, paused: false, elapsedMs: 0, droppedFrames: 0, dropRatePercent: 0 },
      streaming: { live: false, startable: true, elapsedMs: 0, droppedFrames: 0, dropRatePercent: 0 },
    },
    chat: [{ id: "c1", author: "視聴者A", message: "こんにちは", platform: "youtube", timestampMs: 0, pinned: false }],
    truncated: false,
  };
}

function createClock() {
  let now = 1_000_000;
  let nextId = 1;
  const timers = new Map<number, { at: number; every: number | null; run: () => void }>();
  const flush = async () => {
    for (let i = 0; i < 4; i += 1) await new Promise((resolve) => setTimeout(resolve, 0));
  };
  const add = (every: boolean) => (fn: (...args: unknown[]) => void, ms = 0, ...args: unknown[]) => {
    const id = nextId++;
    const delay = Math.max(1, Number(ms) || 0);
    timers.set(id, { at: now + delay, every: every ? delay : null, run: () => fn(...args) });
    return id;
  };
  return {
    now: () => now,
    flush,
    setTimeout: add(false),
    setInterval: add(true),
    clear: (id: number) => {
      timers.delete(id);
    },
    async advance(ms: number) {
      const target = now + ms;
      await flush();
      for (;;) {
        const due = [...timers.entries()]
          .filter(([, timer]) => timer.at <= target)
          .sort((a, b) => a[1].at - b[1].at || a[0] - b[0])[0];
        if (!due) break;
        const [id, timer] = due;
        now = timer.at;
        if (timer.every === null) timers.delete(id);
        else timer.at = now + timer.every;
        timer.run();
        await flush();
      }
      now = target;
      await flush();
    },
  };
}

function createServer(clock: ReturnType<typeof createClock>) {
  const server = {
    state: deckState(),
    stateMode: "ok" as Mode,
    actionMode: "ok" as Mode,
    calls: [] as Call[],
    inFlight: 0,
    maxInFlight: 0,
    pending: [] as Array<() => void>,
    stateCalls: (): Call[] => server.calls.filter((call) => call.path === "/api/state"),
    posts: (): Call[] => server.calls.filter((call) => call.method === "POST"),
    release(): void {
      for (const done of server.pending.splice(0)) done();
    },
    fetch(input: any, init: any = {}): Promise<Response> {
      const url = typeof input === "string" ? input : String(input.url ?? input);
      const headers: Record<string, string> = {};
      new Headers(init.headers ?? {}).forEach((value, key) => {
        headers[key.toLowerCase()] = value;
      });
      const call: Call = {
        method: String(init.method ?? "GET").toUpperCase(),
        path: new URL(url, `${ORIGIN}/`).pathname,
        headers,
        body: String(init.body ?? ""),
        at: clock.now(),
      };
      server.calls.push(call);
      const isState = call.path === "/api/state";
      const mode = isState ? server.stateMode : server.actionMode;
      const reply = () =>
        new Response(JSON.stringify(isState ? server.state : { ok: true, revision: 2 }), {
          status: 200,
          headers: { "Content-Type": "application/json" },
        });
      if (mode === "fail") return Promise.reject(new TypeError("Failed to fetch"));
      if (mode === "unauthorized") {
        return Promise.resolve(new Response(JSON.stringify({ error: "unauthorized" }), { status: 401 }));
      }
      if (mode === "ok") return Promise.resolve(reply());
      if (isState) {
        server.inFlight += 1;
        server.maxInFlight = Math.max(server.maxInFlight, server.inFlight);
      }
      return new Promise<Response>((resolve, reject) => {
        let settled = false;
        const settle = (finish: () => void) => {
          if (settled) return;
          settled = true;
          if (isState) server.inFlight -= 1;
          finish();
        };
        init.signal?.addEventListener("abort", () => settle(() => reject(new Error("aborted"))));
        server.pending.push(() => settle(() => resolve(reply())));
      });
    },
  };
  return server;
}

const opened: Win[] = [];

afterEach(() => {
  for (const win of opened.splice(0)) win.close();
});

function polyfillDialog(win: Win) {
  const proto = win.HTMLDialogElement.prototype;
  const open = function (this: any) {
    this.setAttribute("open", "");
    const target = this.querySelector("[autofocus]") ?? this.querySelector("button, input, [tabindex]");
    target?.focus();
  };
  proto.show = open;
  proto.showModal = open;
  proto.close = function (this: any, value?: string) {
    if (!this.hasAttribute("open")) return;
    this.removeAttribute("open");
    if (value !== undefined) this.returnValue = value;
    this.dispatchEvent(new win.Event("close"));
  };
  win.addEventListener("submit", (event: any) => {
    const form = event.target;
    const method = event.submitter?.getAttribute("formmethod") ?? form.getAttribute("method");
    if (event.defaultPrevented || method?.toLowerCase() !== "dialog") return;
    event.preventDefault();
    form.closest("dialog")?.close(event.submitter?.value ?? "");
  });
}

async function openDeck(options: { hash?: string; setup?: (server: ReturnType<typeof createServer>) => void } = {}) {
  const clock = createClock();
  const server = createServer(clock);
  options.setup?.(server);
  const dom = new JSDOM(read("deck.html"), {
    url: `${ORIGIN}/${options.hash ?? `#token=${TOKEN}`}`,
    runScripts: "outside-only",
  });
  const win: Win = dom.window;
  opened.push(win);
  const style = win.document.createElement("style");
  style.textContent = read("deck.css");
  win.document.head.appendChild(style);

  win.fetch = server.fetch;
  win.Headers = Headers;
  win.Response = Response;
  win.setTimeout = clock.setTimeout;
  win.setInterval = clock.setInterval;
  win.clearTimeout = clock.clear;
  win.clearInterval = clock.clear;
  win.requestAnimationFrame = (fn: (time: number) => void) => clock.setTimeout(() => fn(clock.now()), 16);
  win.cancelAnimationFrame = clock.clear;
  win.Date.now = clock.now;
  Object.defineProperty(win.performance, "now", { configurable: true, value: clock.now });
  let hidden = false;
  Object.defineProperty(win.document, "hidden", { configurable: true, get: () => hidden });
  Object.defineProperty(win.document, "visibilityState", {
    configurable: true,
    get: () => (hidden ? "hidden" : "visible"),
  });
  polyfillDialog(win);
  const replaceState = vi.spyOn(win.history, "replaceState");

  win.eval(read("deck.js"));
  await clock.advance(50);

  const doc = win.document;
  const shown = (element: any) => {
    for (let node = element; node && node.nodeType === 1; node = node.parentElement) {
      if (node.hasAttribute("hidden")) return false;
      if (node.tagName === "DIALOG" && !node.hasAttribute("open")) return false;
      if (["SCRIPT", "STYLE", "TEMPLATE", "NOSCRIPT"].includes(node.tagName)) return false;
      const computed = win.getComputedStyle(node);
      if (computed.display === "none" || computed.visibility === "hidden") return false;
    }
    return true;
  };
  const visibleText = () => {
    const walker = doc.createTreeWalker(doc.body, 4);
    let text = "";
    for (let node = walker.nextNode(); node; node = walker.nextNode()) {
      if (shown(node.parentElement)) text += node.textContent;
    }
    return text;
  };
  const nameOf = (element: any): string =>
    (element.getAttribute("aria-label") || element.textContent || element.value || "").trim();
  const controls = (): any[] =>
    [...doc.querySelectorAll("button, input, select, textarea, [role='button'], [role='switch']")].filter(shown);
  const buttons = (pattern: RegExp) => controls().filter((element) => pattern.test(nameOf(element)));

  return {
    win,
    doc,
    clock,
    server,
    replaceState,
    visibleText,
    normalizedText: () => visibleText().replace(/\s+/g, ""),
    nameOf,
    controls,
    buttons,
    button(pattern: RegExp) {
      const found = buttons(pattern)[0];
      expect(found, `ボタン ${pattern} がある`).toBeDefined();
      return found;
    },
    dialog: (): any => [...doc.querySelectorAll("dialog")].find((element: any) => element.hasAttribute("open")),
    async setHidden(value: boolean) {
      hidden = value;
      doc.dispatchEvent(new win.Event("visibilitychange"));
      await clock.flush();
    },
    async setHash(hash: string) {
      win.location.hash = hash;
      await new Promise((resolve) => setTimeout(resolve, 20));
      await clock.flush();
    },
  };
}

const tokenOf = (call: Call) => call.headers["x-deck-token"] ?? call.headers.authorization?.replace(/^bearer\s+/i, "");
const squash = (text: string) => text.replace(/\s+/g, "");

describe("F3 Companion Deck モバイル画面", () => {
  it("fragment のトークンを読み取り履歴から除去する", async () => {
    const deck = await openDeck();
    expect(deck.replaceState).toHaveBeenCalled();
    expect(deck.win.location.hash).toBe("");
    expect(deck.win.location.href).not.toContain(TOKEN);
    expect(deck.server.stateCalls().length).toBeGreaterThan(0);
    expect(tokenOf(deck.server.stateCalls()[0]!)).toBe(TOKEN);
    expect(deck.server.calls.every((call) => !call.path.includes(TOKEN))).toBe(true);

    for (const bad of ["short", `${TOKEN}A`, `${TOKEN.slice(0, 42)}!`, ""]) {
      const invalid = await openDeck({ hash: `#token=${bad}` });
      await invalid.clock.advance(5000);
      expect(invalid.win.location.hash, bad).toBe("");
      expect(invalid.server.calls, bad).toHaveLength(0);
      expect(invalid.normalizedText(), bad).toContain(squash(RESCAN));
    }
  });

  it("トークンを保存領域や DOM に残さない", async () => {
    const deck = await openDeck();
    deck.button(/本編/).click();
    await deck.clock.advance(3000);
    const dump = (storage: any) =>
      Array.from({ length: storage.length }, (_, index) => {
        const key = storage.key(index);
        return `${key}=${storage.getItem(key)}`;
      }).join("\n");
    expect(dump(deck.win.localStorage)).not.toContain(TOKEN);
    expect(dump(deck.win.sessionStorage)).not.toContain(TOKEN);
    expect(deck.doc.cookie).not.toContain(TOKEN);
    expect(deck.doc.documentElement.outerHTML).not.toContain(TOKEN);
    expect(JSON.stringify(deck.win.history.state ?? null)).not.toContain(TOKEN);
    expect(deck.win.location.href).not.toContain(TOKEN);
    const fields = [...deck.doc.querySelectorAll("input, textarea")].map((element: any) => element.value);
    expect(fields.join("\n")).not.toContain(TOKEN);
  });

  it("401 でポーリングを止めて再読み取りを案内する", async () => {
    const deck = await openDeck();
    expect(deck.normalizedText()).not.toContain(squash(RESCAN));
    deck.server.stateMode = "unauthorized";
    await deck.clock.advance(1500);
    expect(deck.normalizedText()).toContain(squash(RESCAN));
    const count = deck.server.calls.length;
    deck.server.stateMode = "ok";
    await deck.clock.advance(30_000);
    expect(deck.server.calls).toHaveLength(count);
    await deck.setHidden(true);
    await deck.setHidden(false);
    await deck.clock.advance(5000);
    expect(deck.server.calls).toHaveLength(count);
  });

  it("hashchange で新しいトークンに切り替える", async () => {
    const deck = await openDeck();
    deck.server.stateMode = "unauthorized";
    await deck.clock.advance(1500);
    const count = deck.server.calls.length;
    deck.server.stateMode = "ok";
    await deck.setHash(`#token=${TOKEN2}`);
    await deck.clock.advance(2500);
    const resumed = deck.server.calls.slice(count);
    expect(resumed.length).toBeGreaterThan(0);
    expect(resumed.every((call) => tokenOf(call) === TOKEN2)).toBe(true);
    expect(deck.win.location.hash).toBe("");
    expect(deck.normalizedText()).not.toContain(squash(RESCAN));

    // 稼働中の切り替えでもポーリングは 1 系統のまま。
    await deck.setHash(`#token=${TOKEN}`);
    await deck.clock.advance(1500);
    const before = deck.server.calls.length;
    await deck.clock.advance(5000);
    const after = deck.server.calls.slice(before);
    expect(after.length).toBeGreaterThanOrEqual(4);
    expect(after.length).toBeLessThanOrEqual(6);
    expect(after.every((call) => tokenOf(call) === TOKEN)).toBe(true);
  });

  it("ポーリングは重複せず失敗時に間隔を延ばす", async () => {
    const slow = await openDeck({ setup: (server) => (server.stateMode = "hang") });
    await slow.clock.advance(20_000);
    expect(slow.server.stateCalls().length).toBeGreaterThan(0);
    expect(slow.server.maxInFlight).toBe(1);

    const deck = await openDeck({ setup: (server) => (server.stateMode = "fail") });
    await deck.clock.advance(20_000);
    const gaps = () => {
      const times = deck.server.stateCalls().map((call) => call.at);
      return times.slice(1).map((time, index) => time - times[index]!);
    };
    const expected = [1000, 2000, 4000, 5000, 5000];
    expect(gaps().length).toBeGreaterThanOrEqual(expected.length);
    expected.forEach((gap, index) => expect(Math.abs(gaps()[index]! - gap), `${gaps()}`).toBeLessThanOrEqual(50));

    deck.server.stateMode = "ok";
    const failed = deck.server.stateCalls().length;
    await deck.clock.advance(10_000);
    const recovered = gaps().slice(failed);
    expect(recovered.length).toBeGreaterThanOrEqual(3);
    for (const gap of recovered) expect(Math.abs(gap - 1000), `${recovered}`).toBeLessThanOrEqual(50);
  });

  it("非表示中はポーリングを停止する", async () => {
    const deck = await openDeck();
    await deck.clock.advance(2000);
    await deck.setHidden(true);
    const count = deck.server.calls.length;
    await deck.clock.advance(30_000);
    expect(deck.server.calls).toHaveLength(count);
    await deck.setHidden(false);
    await deck.clock.advance(1100);
    expect(deck.server.calls.length).toBeGreaterThan(count);
    const resumed = deck.server.calls.length;
    await deck.clock.advance(3000);
    expect(deck.server.calls.length - resumed).toBeGreaterThanOrEqual(2);
    expect(deck.server.calls.length - resumed).toBeLessThanOrEqual(4);
  });

  it("チャットと名前の HTML を文字として表示する", async () => {
    const payload = '<img src=x onerror="window.__xss=1">';
    const deck = await openDeck({
      setup: (server) => {
        const state = deckState(true, `slide${payload}`);
        state.audio[0]!.name = `audio${payload}`;
        state.soundboard[0]!.name = `pad${payload}`;
        state.chat[0]!.author = `author${payload}`;
        state.chat[0]!.message = `message${payload}`;
        server.state = state;
      },
    });
    await deck.clock.advance(1500);
    const text = deck.doc.body.textContent;
    for (const prefix of ["slide", "audio", "pad", "author", "message"]) {
      expect(text, prefix).toContain(`${prefix}${payload}`);
    }
    expect(deck.doc.querySelectorAll("[onerror]")).toHaveLength(0);
    expect(deck.doc.querySelectorAll("img[src='x']")).toHaveLength(0);
    expect(deck.win.__xss).toBeUndefined();
    const source = `${read("deck.js")}\n${read("deck.html")}`;
    expect(source).not.toMatch(/innerHTML|insertAdjacentHTML|document\s*\.\s*write|\beval\s*\(/);
  });

  it("出力操作は許可がなければ表示しない", async () => {
    const deck = await openDeck();
    await deck.clock.advance(1500);
    expect(deck.buttons(OUTPUT_BUTTON)).toHaveLength(0);
    expect(deck.normalizedText()).toContain(squash(NOT_PERMITTED));

    const allowed = await openDeck({ setup: (server) => (server.state = deckState(true)) });
    expect(allowed.buttons(/録画を開始/).length).toBeGreaterThan(0);
    expect(allowed.normalizedText()).not.toContain(squash(NOT_PERMITTED));
  });

  it("出力操作は確認後に一度だけ送信する", async () => {
    const deck = await openDeck({ setup: (server) => (server.state = deckState(true)) });
    deck.button(/録画を開始/).click();
    await deck.clock.flush();
    let dialog = deck.dialog();
    expect(dialog, "確認ダイアログ").toBeDefined();
    expect(dialog.textContent).toContain("録画を開始");
    const cancel = [...dialog.querySelectorAll("button")].find((b: any) => deck.nameOf(b) === "キャンセル") as any;
    expect(cancel).toBeDefined();
    expect(deck.doc.activeElement).toBe(cancel);
    cancel.click();
    await deck.clock.advance(2000);
    expect(deck.dialog()).toBeUndefined();
    expect(deck.server.posts()).toHaveLength(0);

    deck.server.actionMode = "hang";
    deck.button(/録画を開始/).click();
    await deck.clock.flush();
    dialog = deck.dialog();
    const confirm = [...dialog.querySelectorAll("button")].find((b: any) => deck.nameOf(b) !== "キャンセル") as any;
    expect(confirm).toBeDefined();
    confirm.click();
    confirm.click();
    confirm.click();
    await deck.clock.flush();
    for (const again of deck.buttons(/録画を開始/)) again.click();
    await deck.clock.flush();
    const second = deck.dialog();
    if (second) {
      for (const b of second.querySelectorAll("button")) {
        if (deck.nameOf(b) !== "キャンセル") (b as any).click();
      }
    }
    await deck.clock.advance(1500);
    expect(deck.server.posts()).toHaveLength(1);
    const post = deck.server.posts()[0]!;
    expect(post.path).toBe("/api/action");
    expect(tokenOf(post)).toBe(TOKEN);
    expect(post.headers["content-type"]).toContain("application/json");
    expect(JSON.parse(post.body)).toEqual({ type: "start_recording", confirm: true });

    const polled = deck.server.stateCalls().length;
    deck.server.release();
    await deck.clock.flush();
    expect(deck.server.stateCalls().length).toBeGreaterThanOrEqual(polled);
    await deck.clock.advance(3000);
    expect(deck.server.posts()).toHaveLength(1);
  });

  it("切断中は操作を無効化し自動再送しない", async () => {
    const deck = await openDeck({ setup: (server) => (server.state = deckState(true)) });
    deck.server.actionMode = "fail";
    deck.server.stateMode = "fail";
    deck.button(/本編/).click();
    await deck.clock.advance(1500);
    expect(deck.server.posts()).toHaveLength(1);
    expect(deck.normalizedText()).toContain(squash(DISCONNECTED));
    expect(deck.visibleText()).toContain("本編");
    expect(deck.visibleText()).toContain("こんにちは");
    const controls = deck.controls();
    expect(controls.length).toBeGreaterThan(0);
    for (const control of controls) {
      const disabled = control.matches(":disabled") || control.closest("[aria-disabled='true'], [inert]") !== null;
      expect(disabled, `${deck.nameOf(control)} は無効`).toBe(true);
      control.click();
    }
    await deck.clock.advance(30_000);
    expect(deck.server.posts()).toHaveLength(1);

    deck.server.actionMode = "ok";
    deck.server.stateMode = "ok";
    await deck.clock.advance(10_000);
    expect(deck.server.posts()).toHaveLength(1);
    expect(deck.normalizedText()).not.toContain(squash(DISCONNECTED));
    expect(deck.button(/本編/).matches(":disabled")).toBe(false);
  });
});
