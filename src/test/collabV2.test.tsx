// A2 (URL Collab v2) 受け入れテスト。/tmp/a2_spec.md §6・§7.3 のみから書いた独立テスト。
// 実装が入るまでは失敗する。`src/test/collab.test.tsx` は変更しない。
import { act, cleanup, fireEvent, render, renderHook, screen, waitFor } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import App from "../App";
import { createBrowserApi } from "../lib/browserEngine";
import { serializeProject } from "../lib/projectJson";
import { createTauriApi, type StudioApi } from "../lib/studioApi";
import type { GuestAudioStatus, GuestMixSettings, SignalRoom, SignalingStatus } from "../lib/types";
import {
  buildSignalInviteUrl, createGuestAudioBridge, encodePcmF32, fetchSignal, getGuestVideo, parseSignalParams,
  registerGuestVideo,
} from "../lib/webrtcGuest";
import {
  DEFAULT_GUEST_MIX, disconnectGuest, disconnectGuests, setGuestMix, startGuest, startSignalRoom, useGuestCall,
  useGuestMix,
} from "../store/guests";
import { currentSlide, resetStudio, useStudio } from "../store/studio";

const state = useStudio.getState;
const button = (name: string) => screen.getByRole("button", { name });
const field = (name: string) => screen.getByRole("textbox", { name });

const TOKEN = "A".repeat(20) + "b".repeat(20) + "-_9";
const SIGNAL = "http://127.0.0.1:49152";
const BUSES_ALL = { monitor: true, stream: true, record: true };

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
  disconnectGuests();
  history.replaceState(null, "", "/");
  localStorage.clear();
  registerGuestVideo("room1", null);
});

// ---------------------------------------------------------------------------------------------
// 共通フィクスチャ
// ---------------------------------------------------------------------------------------------

function media() {
  const audio = { enabled: true, stop: vi.fn() };
  const video = { enabled: true, muted: false, readyState: "live", stop: vi.fn() };
  const stream = { getTracks: () => [audio, video], getAudioTracks: () => [audio], getVideoTracks: () => [video] } as unknown as MediaStream;
  return { stream, audio, video };
}

class Peer {
  static last: Peer;
  constructor() { Peer.last = this; }
  connectionState = "new";
  iceGatheringState = "complete";
  ontrack?: (event: object) => void;
  onconnectionstatechange?: () => void;
  localDescription?: RTCSessionDescriptionInit;
  addTransceiver = vi.fn();
  addTrack = vi.fn();
  createOffer = async () => ({ type: "offer", sdp: "offer" });
  createAnswer = async () => ({ type: "answer", sdp: "answer" });
  setLocalDescription = async (desc: RTCSessionDescriptionInit) => { this.localDescription = desc; };
  setRemoteDescription = vi.fn(async (_desc: RTCSessionDescriptionInit) => {});
  close = vi.fn();
}

class FakeAudioContext {
  static instances: FakeAudioContext[] = [];
  static rate = 48000;
  sampleRate = FakeAudioContext.rate;
  destination = {};
  source = { connect: vi.fn(), disconnect: vi.fn() };
  gain = { gain: { value: 1 }, connect: vi.fn(), disconnect: vi.fn() };
  processor = { connect: vi.fn(), disconnect: vi.fn(), onaudioprocess: null as null | ((event: unknown) => void) };
  close = vi.fn(async () => {});
  createMediaStreamSource = vi.fn(() => this.source);
  createScriptProcessor = vi.fn((_size?: number, _inputs?: number, _outputs?: number) => this.processor);
  createGain = vi.fn(() => this.gain);
  constructor(public options?: unknown) { FakeAudioContext.instances.push(this); }
}

function installAudio(ctor: unknown = FakeAudioContext) {
  FakeAudioContext.instances = [];
  FakeAudioContext.rate = 48000;
  vi.stubGlobal("AudioContext", ctor);
}

function emit(ctx: FakeAudioContext, value: number, channels = 2, frames = 2048) {
  const data = Array.from({ length: channels }, () => new Float32Array(frames).fill(value));
  ctx.processor.onaudioprocess?.({
    inputBuffer: { numberOfChannels: channels, length: frames, sampleRate: ctx.sampleRate, getChannelData: (c: number) => data[c]! },
  });
}

function bytesOf(b64: string): Uint8Array {
  const raw = atob(b64);
  return Uint8Array.from(raw, (ch) => ch.charCodeAt(0));
}

function floatsOf(b64: string): number[] {
  const bytes = bytesOf(b64);
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  return Array.from({ length: bytes.byteLength / 4 }, (_, i) => view.getFloat32(i * 4, true));
}

const flush = () => new Promise<void>((resolve) => { setTimeout(resolve, 0); });

const signalStatus = (running: boolean): SignalingStatus => ({
  running, port: running ? 49152 : null, address: running ? "127.0.0.1:49152" : null,
  allowLan: false, rooms: 0, connections: 0, lastError: null,
});
const signalRoom = (roomId: string, relayUrl: string | null = null): SignalRoom => ({
  roomId, roomToken: TOKEN, transport: "local", signalUrl: relayUrl ?? SIGNAL, expiresAtMs: 1766200000000,
});
const audioStatus = (roomId: string): GuestAudioStatus => ({
  roomId, sourceId: `guest:${roomId}`, bufferedMs: 96, droppedFrames: 0, underruns: 0, muted: false,
});

function signalingMocks(over: Record<string, unknown> = {}) {
  let running = false;
  return {
    getSignalingStatus: vi.fn(async () => signalStatus(running)),
    startSignaling: vi.fn(async (_port: number, _allowLan: boolean) => { running = true; return signalStatus(true); }),
    stopSignaling: vi.fn(async () => { running = false; return signalStatus(false); }),
    createSignalRoom: vi.fn(async (roomId: string, relayUrl: string | null) => signalRoom(roomId, relayUrl)),
    closeSignalRoom: vi.fn(async (_roomId: string) => true),
    publishSignalOffer: vi.fn(async (_roomId: string, _sdp: string) => null),
    pollSignalAnswer: vi.fn(async (_roomId: string) => null as string | null),
    pushGuestAudioPcm: vi.fn(async (roomId: string, _pcm: string, _rate: number, _channels: number) => audioStatus(roomId)),
    setGuestAudioMix: vi.fn(async (_roomId: string, mix: GuestMixSettings) => mix),
    stopGuestAudio: vi.fn(async (_roomId: string) => true),
    ...over,
  };
}

type Mocks = ReturnType<typeof signalingMocks>;

async function desktop(over: Record<string, unknown> = {}): Promise<Mocks> {
  vi.stubGlobal("RTCPeerConnection", Peer);
  vi.spyOn(HTMLMediaElement.prototype, "play").mockResolvedValue();
  const mocks = signalingMocks(over);
  await resetStudio({ ...createBrowserApi(), backend: "tauri", ...mocks } as unknown as StudioApi);
  return mocks;
}

function guestRooms(): string[] {
  return currentSlide(state())!.layers
    .map((layer) => layer.kind)
    .flatMap((kind) => (kind.kind === "guest" ? [kind.room_id] : []));
}

async function addGuests(count: number): Promise<string[]> {
  for (let i = 0; i < count; i += 1) await state().addLayer("guest");
  return guestRooms();
}

function connect(peer: Peer) {
  const remote = media();
  act(() => {
    peer.ontrack!({ streams: [remote.stream], track: remote.video });
    peer.connectionState = "connected";
    peer.onconnectionstatechange!();
  });
  return remote;
}

const lastArgs = (mock: { mock: { calls: unknown[][] } }) => mock.mock.calls.at(-1)!;

// ---------------------------------------------------------------------------------------------
// §5 / §6.1 API 層
// ---------------------------------------------------------------------------------------------

it("maps collab v2 commands to snake_case invokes with camelCase args", async () => {
  const invoke = vi.fn(async (..._args: unknown[]) => null);
  const api = createTauriApi(invoke as never);
  const mix: GuestMixSettings = { muted: false, gainDb: -6, buses: BUSES_ALL, recordTracks: 3 };
  const cases: Array<[() => Promise<unknown>, string, string[]]> = [
    [() => api.startSignaling!(0, false), "start_signaling", ["allowLan", "port"]],
    [() => api.stopSignaling!(), "stop_signaling", []],
    [() => api.getSignalingStatus!(), "get_signaling_status", []],
    [() => api.createSignalRoom!("room-a", null), "create_signal_room", ["relayUrl", "roomId"]],
    [() => api.closeSignalRoom!("room-a"), "close_signal_room", ["roomId"]],
    [() => api.publishSignalOffer!("room-a", "v=0"), "publish_signal_offer", ["roomId", "sdp"]],
    [() => api.pollSignalAnswer!("room-a"), "poll_signal_answer", ["roomId"]],
    [() => api.pushGuestAudioPcm!("room-a", "AAAA", 48000, 2), "push_guest_audio_pcm", ["channels", "pcmBase64", "roomId", "sampleRate"]],
    [() => api.setGuestAudioMix!("room-a", mix), "set_guest_audio_mix", ["mix", "roomId"]],
    [() => api.stopGuestAudio!("room-a"), "stop_guest_audio", ["roomId"]],
  ];
  for (const [call, command, keys] of cases) {
    invoke.mockClear();
    await call();
    expect(invoke).toHaveBeenCalledOnce();
    const [name, args] = invoke.mock.calls[0]!;
    expect(name).toBe(command);
    expect(Object.keys((args as Record<string, unknown> | undefined) ?? {}).sort()).toEqual(keys);
  }
  invoke.mockClear();
  await api.startSignaling!(4000, true);
  expect(invoke.mock.calls[0]![1]).toEqual({ port: 4000, allowLan: true });
  invoke.mockClear();
  await api.createSignalRoom!("room-a", "https://relay.example");
  expect(invoke.mock.calls[0]![1]).toEqual({ roomId: "room-a", relayUrl: "https://relay.example" });
  invoke.mockClear();
  await api.pushGuestAudioPcm!("room-a", "AAAA", 44100, 1);
  expect(invoke.mock.calls[0]![1]).toEqual({ roomId: "room-a", pcmBase64: "AAAA", sampleRate: 44100, channels: 1 });
  invoke.mockClear();
  await api.setGuestAudioMix!("room-a", mix);
  expect(invoke.mock.calls[0]![1]).toEqual({ roomId: "room-a", mix });
});

it("browser backend omits signaling and guest audio commands", () => {
  const api = createBrowserApi() as unknown as Record<string, unknown>;
  for (const name of [
    "startSignaling", "stopSignaling", "getSignalingStatus", "createSignalRoom", "closeSignalRoom",
    "publishSignalOffer", "pollSignalAnswer", "pushGuestAudioPcm", "setGuestAudioMix", "stopGuestAudio",
  ]) {
    expect(api[name], name).toBeUndefined();
  }
});

it("accepts the documented Rust payloads for collab v2 types", () => {
  const rustStatus = `{"running":true,"port":49152,"address":"127.0.0.1:49152","allowLan":false,"rooms":1,"connections":0,"lastError":null}`;
  const rustRoom = `{"roomId":"room-ab12","roomToken":"${TOKEN}","transport":"local","signalUrl":"http://127.0.0.1:49152","expiresAtMs":1766200000000}`;
  const rustAudio = `{"roomId":"room-ab12","sourceId":"guest:room-ab12","bufferedMs":96,"droppedFrames":0,"underruns":0,"muted":false}`;
  const rustMix = `{"muted":false,"gainDb":0,"buses":{"monitor":true,"stream":true,"record":true},"recordTracks":1}`;

  const status: SignalingStatus = JSON.parse(rustStatus);
  const room: SignalRoom = JSON.parse(rustRoom);
  const audio: GuestAudioStatus = JSON.parse(rustAudio);
  const mix: GuestMixSettings = JSON.parse(rustMix);
  for (const [value, raw] of [[status, rustStatus], [room, rustRoom], [audio, rustAudio], [mix, rustMix]] as const) {
    expect(JSON.parse(JSON.stringify(value))).toEqual(JSON.parse(raw));
  }
  // 型どおりのリテラルも同じ形になる(フィールド名の確定)。
  expect(signalStatus(true)).toEqual({ ...status, rooms: 0 });
  expect(room.transport).toBe("local");
  expect(audio.sourceId).toBe("guest:room-ab12");
  expect(mix.buses).toEqual(BUSES_ALL);
  expect(DEFAULT_GUEST_MIX).toMatchObject({ gainDb: 0, buses: BUSES_ALL, recordTracks: 1 });
  const { result } = renderHook(() => useGuestMix("never-seen"));
  expect(result.current).toEqual({ gainDb: 0, buses: BUSES_ALL, recordTracks: 1 });
});

// ---------------------------------------------------------------------------------------------
// §6.2 webrtcGuest.ts
// ---------------------------------------------------------------------------------------------

it("builds and parses signal invite fragments without putting the token in the query", () => {
  const raw = buildSignalInviteUrl("room-a", "Alice", "https://demo.test/app?x=1#old", SIGNAL, TOKEN);
  const url = new URL(raw);
  expect(url.origin + url.pathname).toBe("https://demo.test/app");
  expect(url.searchParams.get("guest")).toBe("room-a");
  expect(url.searchParams.get("name")).toBe("Alice");
  expect(url.search).not.toContain(TOKEN);
  expect(url.search).not.toContain("token");
  expect(url.hash).toBe(`#signal=${encodeURIComponent(SIGNAL)}&token=${TOKEN}`);
  expect(parseSignalParams(url.hash)).toEqual({ signalUrl: SIGNAL, token: TOKEN });
  expect(parseSignalParams(`#signal=${encodeURIComponent("https://relay.example/base")}&token=${TOKEN}`))
    .toEqual({ signalUrl: "https://relay.example/base", token: TOKEN });
  for (const loopback of ["http://localhost:8080", "http://[::1]:9000", "http://127.0.0.1:1"]) {
    expect(parseSignalParams(`#signal=${encodeURIComponent(loopback)}&token=${TOKEN}`)).toEqual({ signalUrl: loopback, token: TOKEN });
  }
});

it("rejects malformed signal params and non-loopback http signal urls", () => {
  const sig = encodeURIComponent(SIGNAL);
  const good = `#signal=${sig}&token=${TOKEN}`;
  expect(parseSignalParams(good)).not.toBeNull();
  const enc = encodeURIComponent;
  const bad: Record<string, string> = {
    empty: "",
    "only hash": "#",
    "missing token": `#signal=${sig}`,
    "missing signal": `#token=${TOKEN}`,
    "short token": `#signal=${sig}&token=${TOKEN.slice(1)}`,
    "long token": `#signal=${sig}&token=${TOKEN}x`,
    "bad token chars": `#signal=${sig}&token=${"!".repeat(43)}`,
    "plus in token": `#signal=${sig}&token=${"+".repeat(43)}`,
    "http remote host": `#signal=${enc("http://example.com")}&token=${TOKEN}`,
    "http lan": `#signal=${enc("http://192.168.0.2:8000")}&token=${TOKEN}`,
    "wrong scheme": `#signal=${enc("ftp://relay.example")}&token=${TOKEN}`,
    "javascript scheme": `#signal=${enc("javascript:alert(1)")}&token=${TOKEN}`,
    "userinfo": `#signal=${enc("https://user:pw@relay.example")}&token=${TOKEN}`,
    "userinfo no password": `#signal=${enc("https://user@relay.example")}&token=${TOKEN}`,
    "query": `#signal=${enc("https://relay.example/?a=1")}&token=${TOKEN}`,
    "fragment": `#signal=${enc("https://relay.example/#f")}&token=${TOKEN}`,
    "duplicate signal": `#signal=${sig}&signal=${sig}&token=${TOKEN}`,
    "duplicate token": `#signal=${sig}&token=${TOKEN}&token=${TOKEN}`,
    "not a url": `#signal=${enc("not a url")}&token=${TOKEN}`,
  };
  for (const [label, hash] of Object.entries(bad)) expect(parseSignalParams(hash), label).toBeNull();
});

it("sends signal requests with token header and hardened fetch options", async () => {
  const fetchMock = vi.fn(async (_url: unknown, init?: RequestInit) =>
    (init?.method ?? "GET") === "POST"
      ? new Response(JSON.stringify({ ok: true, revision: 1 }), { status: 200 })
      : new Response(JSON.stringify({ sdp: "v=0 remote", revision: 1 }), { status: 200 }));
  vi.stubGlobal("fetch", fetchMock);

  expect(await fetchSignal(SIGNAL, "room-a", TOKEN, "offer")).toBe("v=0 remote");
  const [getUrl, getInit] = fetchMock.mock.calls[0]!;
  expect(String(getUrl)).toBe(`${SIGNAL}/signal/room-a/offer`);
  expect(getInit?.method ?? "GET").toBe("GET");
  expect(new Headers(getInit?.headers).get("X-Room-Token")).toBe(TOKEN);
  expect(getInit).toMatchObject({ cache: "no-store", credentials: "omit", redirect: "error", referrerPolicy: "no-referrer" });
  expect(getInit?.signal).toBeInstanceOf(AbortSignal);

  expect(await fetchSignal(SIGNAL, "room-a", TOKEN, "answer", "v=0 answer")).toBe(null);
  const [postUrl, postInit] = fetchMock.mock.calls[1]!;
  expect(String(postUrl)).toBe(`${SIGNAL}/signal/room-a/answer`);
  expect(postInit?.method).toBe("POST");
  const headers = new Headers(postInit?.headers);
  expect(headers.get("X-Room-Token")).toBe(TOKEN);
  expect(headers.get("Content-Type")).toContain("application/json");
  expect(JSON.parse(String(postInit?.body))).toEqual({ sdp: "v=0 answer" });
  expect(postInit).toMatchObject({ cache: "no-store", credentials: "omit", redirect: "error", referrerPolicy: "no-referrer" });
  expect(postInit?.signal).toBeInstanceOf(AbortSignal);

  fetchMock.mockImplementation(async () => new Response(null, { status: 204 }));
  expect(await fetchSignal(SIGNAL, "room-a", TOKEN, "offer")).toBeNull();
  expect(await fetchSignal("https://relay.example/base", "room-a", TOKEN, "offer")).toBeNull();
  expect(String(lastArgs(fetchMock)[0])).toBe("https://relay.example/base/signal/room-a/offer");
});

it("maps signal failures to token-free errors", async () => {
  const fetchMock = vi.fn();
  vi.stubGlobal("fetch", fetchMock);
  for (const status of [401, 404, 409, 500]) {
    fetchMock.mockResolvedValueOnce(new Response(JSON.stringify({ error: `leak ${TOKEN}` }), { status }));
    const error = await fetchSignal(SIGNAL, "room-a", TOKEN, "offer").then(() => null, (e: Error) => e);
    expect(error, String(status)).toBeInstanceOf(Error);
    expect(error!.message).toBe(`signal:${status}`);
    expect(error!.message).not.toContain(TOKEN);
  }
  fetchMock.mockRejectedValueOnce(new TypeError(`Failed to fetch ${SIGNAL} ${TOKEN}`));
  const network = await fetchSignal(SIGNAL, "room-a", TOKEN, "answer", "v=0").then(() => null, (e: Error) => e);
  expect(network!.message).toBe("signal:network");
  expect(network!.message).not.toContain(TOKEN);

  // 5 秒で abort され、ネットワーク失敗として扱う。
  vi.useFakeTimers();
  fetchMock.mockImplementationOnce((_url: unknown, init?: RequestInit) => new Promise((_, reject) => {
    init?.signal?.addEventListener("abort", () => reject(new DOMException(`aborted ${TOKEN}`, "AbortError")));
  }));
  const pending = fetchSignal(SIGNAL, "room-a", TOKEN, "offer").then(() => null, (e: Error) => e);
  await vi.advanceTimersByTimeAsync(5001);
  const timeout = await pending;
  expect(timeout!.message).toBe("signal:network");
});

it("encodes interleaved little-endian f32 pcm as base64", () => {
  const stereo = encodePcmF32(new Float32Array([1, 2]), new Float32Array([3, 4]));
  expect(floatsOf(stereo)).toEqual([1, 3, 2, 4]);
  expect(bytesOf(stereo).byteLength).toBe(16);
  expect(Array.from(bytesOf(encodePcmF32(new Float32Array([1]))))).toEqual([0x00, 0x00, 0x80, 0x3f]);
  const mono = encodePcmF32(new Float32Array([0.5, -0.25, 0]));
  expect(floatsOf(mono)).toEqual([0.5, -0.25, 0]);
  expect(bytesOf(mono).byteLength).toBe(12);
  expect(encodePcmF32(new Float32Array(0))).toBe("");
});

it("audio bridge returns null without AudioContext and never throws in jsdom", () => {
  const send = vi.fn(async () => {});
  // jsdom には AudioContext がない。
  vi.stubGlobal("AudioContext", undefined);
  vi.stubGlobal("webkitAudioContext", undefined);
  expect(() => createGuestAudioBridge(media().stream, send)).not.toThrow();
  expect(createGuestAudioBridge(media().stream, send)).toBeNull();

  // 音声トラックなし。
  installAudio();
  const silent = { getAudioTracks: () => [], getTracks: () => [], getVideoTracks: () => [] } as unknown as MediaStream;
  expect(createGuestAudioBridge(silent, send)).toBeNull();

  // 生成時に例外。
  installAudio(class Broken { constructor() { throw new Error("denied"); } });
  expect(createGuestAudioBridge(media().stream, send)).toBeNull();

  // 48kHz 指定で失敗したら、引数なしで再試行する。
  installAudio(class Picky extends FakeAudioContext {
    constructor(options?: unknown) {
      if (options) throw new Error("sampleRate unsupported");
      super(options);
    }
  });
  const bridge = createGuestAudioBridge(media().stream, send);
  expect(bridge).not.toBeNull();
  expect(FakeAudioContext.instances).toHaveLength(1);
  expect(FakeAudioContext.instances[0]!.options).toBeUndefined();
  bridge!.stop();

  // webkitAudioContext だけがある環境。
  vi.stubGlobal("AudioContext", undefined);
  FakeAudioContext.instances = [];
  vi.stubGlobal("webkitAudioContext", FakeAudioContext);
  const legacy = createGuestAudioBridge(media().stream, send);
  expect(legacy).not.toBeNull();
  legacy!.stop();

  // 通常のグラフ。
  installAudio();
  const real = createGuestAudioBridge(media().stream, send);
  expect(real).not.toBeNull();
  const ctx = FakeAudioContext.instances[0]!;
  expect(ctx.options).toEqual({ sampleRate: 48000 });
  expect(ctx.createMediaStreamSource).toHaveBeenCalledOnce();
  expect(ctx.createScriptProcessor).toHaveBeenCalledWith(2048, 2, 2);
  expect(ctx.createGain).toHaveBeenCalledOnce();
  expect(ctx.gain.gain.value).toBe(0);
  expect(ctx.processor.connect).toHaveBeenCalled();
  real!.stop();
});

it("audio bridge sends ordered chunks and drops the oldest beyond eight", async () => {
  installAudio();
  const gates: Array<() => void> = [];
  const send = vi.fn((_pcm: string, _rate: number, _channels: number) => new Promise<void>((resolve) => { gates.push(resolve); }));
  const bridge = createGuestAudioBridge(media().stream, send)!;
  const ctx = FakeAudioContext.instances[0]!;
  for (let i = 0; i < 12; i += 1) emit(ctx, i / 16);
  for (let round = 0; round < 24; round += 1) {
    gates.splice(0).forEach((open) => open());
    await flush();
  }
  const sent = send.mock.calls.map(([pcm]) => floatsOf(pcm)[0]!);
  const ids = sent.map((value) => Math.round(value * 16));
  expect(ids).toEqual([...ids].sort((a, b) => a - b));
  expect(new Set(ids).size).toBe(ids.length);
  expect(ids.at(-1)).toBe(11);
  for (const id of [4, 5, 6, 7, 8, 9, 10, 11]) expect(ids, `chunk ${id}`).toContain(id);
  for (const id of [1, 2, 3]) expect(ids, `chunk ${id} is older than the queue limit`).not.toContain(id);
  expect(ids.length).toBeLessThanOrEqual(9);
  // 実際の ctx.sampleRate と入力チャンネル数で送る。
  expect(send.mock.calls[0]!.slice(1)).toEqual([48000, 2]);
  expect(floatsOf(send.mock.calls[0]![0])).toHaveLength(2048 * 2);
  bridge.stop();

  installAudio();
  FakeAudioContext.rate = 44100;
  const monoSend = vi.fn(async (_pcm: string, _rate: number, _channels: number) => {});
  const monoBridge = createGuestAudioBridge(media().stream, monoSend)!;
  emit(FakeAudioContext.instances[0]!, 0.5, 1);
  await flush();
  expect(monoSend).toHaveBeenCalledOnce();
  expect(monoSend.mock.calls[0]!.slice(1)).toEqual([44100, 1]);
  expect(floatsOf(monoSend.mock.calls[0]![0])).toHaveLength(2048);
  monoBridge.stop();
});

it("audio bridge stops after a failed push and reports once", async () => {
  installAudio();
  const send = vi.fn(async (_pcm: string, _rate: number, _channels: number) => { throw new Error(`boom ${TOKEN}`); });
  const onError = vi.fn();
  const bridge = createGuestAudioBridge(media().stream, send, onError)!;
  const ctx = FakeAudioContext.instances[0]!;
  emit(ctx, 0.25);
  await flush();
  expect(send).toHaveBeenCalledOnce();
  expect(onError).toHaveBeenCalledOnce();
  expect(onError.mock.calls[0]!.join("")).not.toContain(TOKEN);
  emit(ctx, 0.25);
  emit(ctx, 0.25);
  await flush();
  expect(send).toHaveBeenCalledOnce();
  expect(onError).toHaveBeenCalledOnce();
  expect(() => bridge.stop()).not.toThrow();
});

it("audio bridge is silent while muted and stop is idempotent", async () => {
  installAudio();
  const send = vi.fn(async (_pcm: string, _rate: number, _channels: number) => {});
  const bridge = createGuestAudioBridge(media().stream, send)!;
  const ctx = FakeAudioContext.instances[0]!;
  bridge.setMuted(true);
  for (let i = 0; i < 3; i += 1) emit(ctx, 0.5);
  await flush();
  expect(send).not.toHaveBeenCalled();
  bridge.setMuted(false);
  emit(ctx, 0.5);
  await flush();
  expect(send).toHaveBeenCalledOnce();

  // 送信中にミュートすると、待ち行列は消える。
  const gates: Array<() => void> = [];
  const slow = vi.fn((_pcm: string, _rate: number, _channels: number) => new Promise<void>((resolve) => { gates.push(resolve); }));
  installAudio();
  const queued = createGuestAudioBridge(media().stream, slow)!;
  const queuedCtx = FakeAudioContext.instances[0]!;
  for (let i = 0; i < 4; i += 1) emit(queuedCtx, 0.5);
  queued.setMuted(true);
  for (let round = 0; round < 6; round += 1) {
    gates.splice(0).forEach((open) => open());
    await flush();
  }
  expect(slow.mock.calls.length).toBeLessThanOrEqual(1);
  queued.stop();

  bridge.stop();
  expect(() => bridge.stop()).not.toThrow();
  expect(ctx.close).toHaveBeenCalledOnce();
  expect(ctx.processor.disconnect).toHaveBeenCalled();
  emit(ctx, 0.5);
  await flush();
  expect(send).toHaveBeenCalledOnce();
});

// ---------------------------------------------------------------------------------------------
// §6.3 store/guests.ts
// ---------------------------------------------------------------------------------------------

it("keeps the manual sdp flow unchanged when signaling commands are absent", async () => {
  vi.stubGlobal("RTCPeerConnection", Peer);
  for (const api of [createBrowserApi(), { ...createBrowserApi(), backend: "tauri" as const }]) {
    await resetStudio(api);
    render(<App />);
    fireEvent.click(button("ゲスト"));
    expect(button("招待 URL をコピー").compareDocumentPosition(button("Offer 作成")) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    expect(screen.queryByRole("button", { name: "シグナリング起動 / ルーム作成" })).not.toBeInTheDocument();
    expect(screen.queryByLabelText("外部リレー URL(任意)")).not.toBeInTheDocument();
    expect(screen.queryByText("ルームトークン")).not.toBeInTheDocument();
    cleanup();
  }
  await resetStudio(createBrowserApi());
  render(<App />);
  fireEvent.click(button("ゲスト"));
  expect(screen.queryByLabelText(/Monitor バス/)).not.toBeInTheDocument();
  fireEvent.click(button("Offer 作成"));
  await screen.findByText("Answer 待ち");
  expect(field("Offer")).toHaveValue("offer");
  expect(field("Answer を貼り付け")).toBeInTheDocument();
  expect(button("Answer を適用")).toBeInTheDocument();
});

it("starts signaling, creates a room, publishes the offer and applies the polled answer", async () => {
  const mocks = await desktop();
  vi.useFakeTimers();
  await startSignalRoom("room-a");
  expect(mocks.startSignaling).toHaveBeenCalledWith(0, false);
  expect(mocks.createSignalRoom).toHaveBeenCalledWith("room-a", null);
  expect(mocks.publishSignalOffer).toHaveBeenCalledWith("room-a", "offer");
  const order = (mock: { mock: { invocationCallOrder: number[] } }) => mock.mock.invocationCallOrder[0]!;
  expect(order(mocks.startSignaling)).toBeLessThan(order(mocks.createSignalRoom));
  expect(order(mocks.createSignalRoom)).toBeLessThan(order(mocks.publishSignalOffer));
  const peer = Peer.last;

  // 1 秒ごとにポーリングし、answer が来たら適用して止まる。
  mocks.pollSignalAnswer.mockClear();
  await vi.advanceTimersByTimeAsync(1000);
  expect(mocks.pollSignalAnswer).toHaveBeenCalledWith("room-a");
  expect(peer.setRemoteDescription).not.toHaveBeenCalled();
  mocks.pollSignalAnswer.mockResolvedValue("answer");
  await vi.advanceTimersByTimeAsync(1000);
  expect(peer.setRemoteDescription).toHaveBeenCalledWith({ type: "answer", sdp: "answer" });
  const settled = mocks.pollSignalAnswer.mock.calls.length;
  await vi.advanceTimersByTimeAsync(5000);
  expect(mocks.pollSignalAnswer.mock.calls.length).toBe(settled);
  const { result } = renderHook(() => useGuestCall("room-a"));
  expect(result.current?.status).toBe("接続を確認中…");

  // サーバーが既に動いていれば再起動しない。
  mocks.startSignaling.mockClear();
  await startSignalRoom("room-b");
  expect(mocks.startSignaling).not.toHaveBeenCalled();
  expect(mocks.createSignalRoom).toHaveBeenLastCalledWith("room-b", null);
});

it("passes a relay url through without starting the local server", async () => {
  const mocks = await desktop();
  vi.useFakeTimers();
  await startSignalRoom("room-a", "https://relay.example/base");
  expect(mocks.startSignaling).not.toHaveBeenCalled();
  expect(mocks.createSignalRoom).toHaveBeenCalledWith("room-a", "https://relay.example/base");
  expect(mocks.publishSignalOffer).toHaveBeenCalledWith("room-a", "offer");
});

it("masks the room token until revealed and copies the full invite url", async () => {
  const writeText = vi.fn().mockResolvedValue(undefined);
  Object.defineProperty(navigator, "clipboard", { configurable: true, value: { writeText } });
  const mocks = await desktop();
  render(<App />);
  fireEvent.click(button("ゲスト"));
  fireEvent.change(field("ゲスト名"), { target: { value: "Alice" } });
  const room = (field("ルーム ID") as HTMLInputElement).value;
  const relay = field("外部リレー URL(任意)");
  expect(relay).toHaveAttribute("type", "url");
  // 手動 UI はシグナリング UI の下に残る。
  expect(button("シグナリング起動 / ルーム作成").compareDocumentPosition(button("Offer 作成")) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();

  fireEvent.click(button("シグナリング起動 / ルーム作成"));
  await screen.findByText("••••••••" + TOKEN.slice(-4));
  expect(mocks.createSignalRoom).toHaveBeenCalledWith(room, null);
  expect(screen.getByText("ルームトークン")).toBeInTheDocument();
  expect(screen.getAllByText("ルーム ID").length).toBeGreaterThan(0);
  expect(document.body.textContent).not.toContain(TOKEN);
  const shown = screen.getByLabelText("招待 URL(トークン付き)") as HTMLTextAreaElement | HTMLInputElement;
  expect(shown.value).toContain("••••");
  expect(shown.value).not.toContain(TOKEN);

  const toggle = button("トークンを表示");
  expect(toggle).toHaveAttribute("aria-pressed", "false");
  fireEvent.click(toggle);
  expect(toggle).toHaveAttribute("aria-pressed", "true");
  expect(screen.getByText(TOKEN)).toBeInTheDocument();

  const copy = screen.getAllByRole("button").find((b) => /トークン付き/.test(b.getAttribute("aria-label") ?? b.textContent ?? ""));
  expect(copy).toBeDefined();
  fireEvent.click(copy!);
  await waitFor(() => expect(writeText).toHaveBeenCalled());
  const copied = new URL(String(lastArgs(writeText)[0]));
  expect(copied.searchParams.get("guest")).toBe(room);
  expect(copied.search).not.toContain(TOKEN);
  expect(copied.hash).toBe(`#signal=${encodeURIComponent(SIGNAL)}&token=${TOKEN}`);
  expect(screen.getByText("デスクトップ音声を配信に含める場合は Monitor をオフにしてください(二重音声防止)。")).toBeInTheDocument();
  expect(button("Offer 作成")).toBeInTheDocument();

  // 外部リレー URL は入力値のまま渡す。
  fireEvent.change(relay, { target: { value: "https://relay.example/x" } });
  mocks.startSignaling.mockClear();
  fireEvent.click(button("シグナリング起動 / ルーム作成"));
  await waitFor(() => expect(mocks.createSignalRoom).toHaveBeenLastCalledWith(room, "https://relay.example/x"));
  expect(mocks.startSignaling).not.toHaveBeenCalled();
});

it("never stores the room token in the project, invite_url or localStorage", async () => {
  const writeText = vi.fn().mockResolvedValue(undefined);
  Object.defineProperty(navigator, "clipboard", { configurable: true, value: { writeText } });
  await desktop();
  render(<App />);
  fireEvent.click(button("ゲスト"));
  fireEvent.click(button("シグナリング起動 / ルーム作成"));
  await screen.findByText("••••••••" + TOKEN.slice(-4));
  fireEvent.click(button("トークンを表示"));
  const copy = screen.getAllByRole("button").find((b) => /トークン付き/.test(b.getAttribute("aria-label") ?? b.textContent ?? ""));
  fireEvent.click(copy!);
  await waitFor(() => expect(writeText).toHaveBeenCalled());

  const guests = currentSlide(state())!.layers.flatMap((l) => (l.kind.kind === "guest" ? [l.kind] : []));
  expect(guests).toHaveLength(1);
  expect(guests[0]!.invite_url).not.toContain(TOKEN);
  expect(guests[0]!.invite_url).not.toContain("#signal");
  expect(serializeProject(state().project)).not.toContain(TOKEN);
  expect(JSON.stringify(state().project)).not.toContain(TOKEN);
  expect(JSON.stringify(Object.entries(localStorage))).not.toContain(TOKEN);
  expect(JSON.stringify(Object.entries(sessionStorage))).not.toContain(TOKEN);
  expect(location.href).not.toContain(TOKEN);
});

it("shows fixed messages for signaling failures and room expiry", async () => {
  const secret = `api-secret ${TOKEN} v=0`;

  // createSignalRoom がない(ブラウザ版)。
  await resetStudio(createBrowserApi());
  vi.stubGlobal("RTCPeerConnection", Peer);
  await startSignalRoom("room-a");
  expect(renderHook(() => useGuestCall("room-a")).result.current?.error)
    .toBe("自動シグナリングはデスクトップ版で利用できます。");

  // ポーリングの失敗は有効期限切れとして出す。
  const expired = await desktop({ pollSignalAnswer: vi.fn(async () => { throw new Error(secret); }) });
  vi.useFakeTimers();
  await startSignalRoom("room-b");
  await vi.advanceTimersByTimeAsync(1500);
  expect(expired.pollSignalAnswer).toHaveBeenCalled();
  const { result } = renderHook(() => useGuestCall("room-b"));
  expect(result.current?.error).toBe("ルームの有効期限が切れました。再作成してください。");
  expect(result.current?.error).not.toContain(TOKEN);
  const calls = expired.pollSignalAnswer.mock.calls.length;
  await vi.advanceTimersByTimeAsync(5000);
  expect(expired.pollSignalAnswer.mock.calls.length).toBe(calls);
  vi.useRealTimers();
  disconnectGuests();

  // 作成・公開の失敗は API の文字列をそのまま出さない。
  const failing = await desktop({
    createSignalRoom: vi.fn(async () => { throw new Error(secret); }),
    publishSignalOffer: vi.fn(async () => { throw new Error(secret); }),
  });
  render(<App />);
  await startSignalRoom("room-c");
  expect(failing.publishSignalOffer).not.toHaveBeenCalled();
  expect(document.body.textContent).not.toContain("api-secret");
  const failedCreate = renderHook(() => useGuestCall("room-c")).result.current?.error;
  if (failedCreate !== undefined) {
    expect(failedCreate).not.toContain("api-secret");
    expect(failedCreate).not.toContain(TOKEN);
  }
  cleanup();
  disconnectGuests();

  const publishFails = await desktop({ publishSignalOffer: vi.fn(async () => { throw new Error(secret); }) });
  render(<App />);
  await startSignalRoom("room-d");
  expect(publishFails.publishSignalOffer).toHaveBeenCalled();
  expect(document.body.textContent).not.toContain("api-secret");
  const publishError = renderHook(() => useGuestCall("room-d")).result.current?.error;
  expect(publishError).toBeTruthy();
  expect(publishError).not.toContain("api-secret");
  expect(publishError).not.toContain(TOKEN);
});

it("runs four rooms at once and refuses a fifth with a notice", async () => {
  const mocks = await desktop();
  vi.useFakeTimers();
  render(<App />);
  const rooms = ["room-1", "room-2", "room-3", "room-4"];
  for (const room of rooms) await startSignalRoom(room);
  expect(mocks.createSignalRoom).toHaveBeenCalledTimes(4);
  expect(mocks.startSignaling).toHaveBeenCalledTimes(1);
  for (const room of rooms) {
    expect(renderHook(() => useGuestCall(room)).result.current).toBeDefined();
  }

  await startSignalRoom("room-5");
  expect(screen.getByText("同時接続は 4 人までです。")).toBeInTheDocument();
  expect(mocks.createSignalRoom).toHaveBeenCalledTimes(4);
  expect(mocks.publishSignalOffer).toHaveBeenCalledTimes(4);
  expect(renderHook(() => useGuestCall("room-5")).result.current).toBeUndefined();

  // v1 の手動開始も同じ上限を受ける。
  await startGuest("room-6");
  expect(renderHook(() => useGuestCall("room-6")).result.current).toBeUndefined();

  // 既存 room の再開始は新規ではないので受け付ける。
  await startSignalRoom("room-2");
  expect(mocks.createSignalRoom).toHaveBeenCalledTimes(5);
  expect(mocks.createSignalRoom).toHaveBeenLastCalledWith("room-2", null);

  // 1 つ切断すれば、5 人目を受け付ける。
  disconnectGuest("room-1");
  await startSignalRoom("room-5");
  expect(renderHook(() => useGuestCall("room-5")).result.current).toBeDefined();
});

it("disconnecting one guest closes only its room, polling and audio", async () => {
  installAudio();
  const mocks = await desktop();
  const [a, b] = await addGuests(2) as [string, string];
  vi.useFakeTimers();
  await startSignalRoom(a);
  const peerA = Peer.last;
  await startSignalRoom(b);
  const peerB = Peer.last;
  connect(peerA);
  connect(peerB);
  expect(FakeAudioContext.instances).toHaveLength(2);
  const [ctxA, ctxB] = FakeAudioContext.instances as [FakeAudioContext, FakeAudioContext];

  disconnectGuest(a);
  expect(mocks.closeSignalRoom.mock.calls).toEqual([[a]]);
  expect(mocks.stopGuestAudio.mock.calls).toEqual([[a]]);
  expect(ctxA.close).toHaveBeenCalledOnce();
  expect(ctxB.close).not.toHaveBeenCalled();
  expect(peerA.close).toHaveBeenCalledOnce();
  expect(peerB.close).not.toHaveBeenCalled();
  expect(renderHook(() => useGuestCall(a)).result.current).toBeUndefined();
  expect(renderHook(() => useGuestCall(b)).result.current).toBeDefined();

  mocks.pollSignalAnswer.mockClear();
  await vi.advanceTimersByTimeAsync(2500);
  expect(mocks.pollSignalAnswer.mock.calls.length).toBeGreaterThan(0);
  expect(mocks.pollSignalAnswer.mock.calls.every(([room]) => room === b)).toBe(true);

  // 残った room の音声は動き続ける。
  mocks.pushGuestAudioPcm.mockClear();
  emit(ctxB, 0.25);
  await vi.advanceTimersByTimeAsync(10);
  expect(mocks.pushGuestAudioPcm).toHaveBeenCalledOnce();
  expect(lastArgs(mocks.pushGuestAudioPcm)[0]).toBe(b);
  emit(ctxA, 0.25);
  await vi.advanceTimersByTimeAsync(10);
  expect(mocks.pushGuestAudioPcm).toHaveBeenCalledOnce();
});

it("starts the audio bridge on connect and pushes pcm for that room only", async () => {
  installAudio();
  const mocks = await desktop();
  const [a, b] = await addGuests(2) as [string, string];
  await startSignalRoom(a);
  await startSignalRoom(b);
  expect(FakeAudioContext.instances).toHaveLength(0);
  connect(Peer.last);
  expect(FakeAudioContext.instances).toHaveLength(1);
  emit(FakeAudioContext.instances[0]!, 0.25);
  await waitFor(() => expect(mocks.pushGuestAudioPcm).toHaveBeenCalled());
  const [room, pcm, rate, channels] = lastArgs(mocks.pushGuestAudioPcm) as [string, string, number, number];
  expect(room).toBe(b);
  expect(rate).toBe(48000);
  expect(channels).toBe(2);
  expect(floatsOf(pcm)[0]).toBe(0.25);
  expect(mocks.pushGuestAudioPcm.mock.calls.every(([r]) => r === b)).toBe(true);
  expect(mocks.setGuestAudioMix).toHaveBeenCalledWith(b, { muted: false, gainDb: 0, buses: BUSES_ALL, recordTracks: 1 });

  // pushGuestAudioPcm がなければブリッジは作らない。
  cleanup();
  disconnectGuests();
  installAudio();
  const { pushGuestAudioPcm: _unused, ...withoutPush } = signalingMocks();
  vi.stubGlobal("RTCPeerConnection", Peer);
  await resetStudio({ ...createBrowserApi(), backend: "tauri", ...withoutPush } as unknown as StudioApi);
  const [only] = await addGuests(1) as [string];
  await startSignalRoom(only);
  connect(Peer.last);
  expect(FakeAudioContext.instances).toHaveLength(0);
});

async function connectedAlice() {
  installAudio();
  const mocks = await desktop();
  render(<App />);
  fireEvent.click(button("ゲスト"));
  fireEvent.change(field("ゲスト名"), { target: { value: "Alice" } });
  const room = (field("ルーム ID") as HTMLInputElement).value;
  await startSignalRoom(room);
  const remote = connect(Peer.last);
  mocks.setGuestAudioMix.mockClear();
  return { mocks, room, remote };
}

it("bus toggles update routing and send the effective mute", async () => {
  const { mocks, room, remote } = await connectedAlice();
  const monitor = screen.getByLabelText("Alice Monitor バス");
  const stream = screen.getByLabelText("Alice Stream バス");
  const archive = screen.getByLabelText("Alice Archive バス");
  for (const toggle of [monitor, stream, archive]) expect(toggle).toHaveAttribute("aria-pressed", "true");

  fireEvent.click(monitor);
  expect(monitor).toHaveAttribute("aria-pressed", "false");
  expect(lastArgs(mocks.setGuestAudioMix)).toEqual([room, { muted: false, gainDb: 0, buses: { monitor: false, stream: true, record: true }, recordTracks: 1 }]);
  fireEvent.click(archive);
  expect(lastArgs(mocks.setGuestAudioMix)[1]).toMatchObject({ muted: false, buses: { monitor: false, stream: true, record: false } });
  fireEvent.click(stream);
  expect(lastArgs(mocks.setGuestAudioMix)[1]).toMatchObject({ buses: { monitor: false, stream: false, record: false } });
  expect(renderHook(() => useGuestMix(room)).result.current.buses).toEqual({ monitor: false, stream: false, record: false });
  fireEvent.click(monitor);
  fireEvent.click(stream);
  fireEvent.click(archive);

  // 実効ミュートは `!audio_enabled || muted`。
  fireEvent.click(screen.getByRole("button", { name: "Alice のミュート" }));
  expect(remote.audio.enabled).toBe(false);
  expect(lastArgs(mocks.setGuestAudioMix)).toEqual([room, { muted: true, gainDb: 0, buses: BUSES_ALL, recordTracks: 1 }]);
  fireEvent.click(screen.getByRole("button", { name: "Alice のミュート" }));
  expect(lastArgs(mocks.setGuestAudioMix)[1]).toMatchObject({ muted: false });
});

it("monitor off mutes local playback but keeps capture tracks enabled", async () => {
  const { room, remote } = await connectedAlice();
  const video = getGuestVideo(room)!;
  expect(video.muted).toBe(false);
  expect(remote.audio.enabled).toBe(true);

  fireEvent.click(screen.getByLabelText("Alice Monitor バス"));
  expect(video.muted).toBe(true);
  expect(remote.audio.enabled).toBe(true);

  fireEvent.click(screen.getByLabelText("Alice Monitor バス"));
  expect(video.muted).toBe(false);
  expect(remote.audio.enabled).toBe(true);

  // ミュートは再生もキャプチャも止める。
  fireEvent.click(screen.getByRole("button", { name: "Alice のミュート" }));
  expect(video.muted).toBe(true);
  expect(remote.audio.enabled).toBe(false);
});

it("gain slider and record tracks send sanitized mix settings", async () => {
  const { mocks, room } = await connectedAlice();
  const slider = screen.getByLabelText("Alice の音量 (dB)") as HTMLInputElement;
  expect(slider).toHaveAttribute("type", "range");
  expect(slider).toHaveAttribute("min", "-60");
  expect(slider).toHaveAttribute("max", "12");
  expect(slider).toHaveAttribute("step", "0.5");

  fireEvent.change(slider, { target: { value: "-12.5" } });
  expect(lastArgs(mocks.setGuestAudioMix)[1]).toMatchObject({ gainDb: -12.5 });
  expect(Number(slider.value)).toBe(-12.5);

  const gain = () => renderHook(() => useGuestMix(room)).result.current.gainDb;
  const tracks = () => renderHook(() => useGuestMix(room)).result.current.recordTracks;
  act(() => setGuestMix(room, { gainDb: -100 }));
  expect(gain()).toBe(-60);
  act(() => setGuestMix(room, { gainDb: 99 }));
  expect(gain()).toBe(12);
  act(() => setGuestMix(room, { gainDb: Number.NaN }));
  expect(gain()).toBe(0);
  act(() => setGuestMix(room, { gainDb: 3.26 }));
  expect(gain()).toBeGreaterThanOrEqual(3);
  expect(gain()).toBeLessThanOrEqual(3.5);

  act(() => setGuestMix(room, { recordTracks: 0b100010 }));
  expect(tracks()).toBe(0b100010);
  expect(lastArgs(mocks.setGuestAudioMix)[1]).toMatchObject({ recordTracks: 0b100010 });
  act(() => setGuestMix(room, { recordTracks: 0xff }));
  expect(tracks()).toBe(63);
  act(() => setGuestMix(room, { recordTracks: -5 }));
  expect(tracks()).toBeGreaterThanOrEqual(0);
  expect(tracks()).toBeLessThanOrEqual(63);
  act(() => setGuestMix(room, { recordTracks: 1.7 }));
  expect(Number.isInteger(tracks())).toBe(true);
  const sent = lastArgs(mocks.setGuestAudioMix)[1] as GuestMixSettings;
  expect(sent.recordTracks).toBe(tracks());
  expect(Number.isFinite(sent.gainDb)).toBe(true);
});

// ---------------------------------------------------------------------------------------------
// §6.4 ゲスト側ページ
// ---------------------------------------------------------------------------------------------

const hash = (token = TOKEN, signal = SIGNAL) => `#signal=${encodeURIComponent(signal)}&token=${token}`;

function guestPage(location_: string) {
  vi.stubGlobal("RTCPeerConnection", Peer);
  const local = media();
  const getUserMedia = vi.fn().mockResolvedValue(local.stream);
  Object.defineProperty(navigator, "mediaDevices", { configurable: true, value: { getUserMedia } });
  history.replaceState(null, "", location_);
  return { local, getUserMedia };
}

it("guest page joins automatically from the fragment and clears it", async () => {
  const { getUserMedia } = guestPage(`/?guest=test&name=Alice${hash()}`);
  const fetchMock = vi.fn(async (_url: unknown, init?: RequestInit) =>
    (init?.method ?? "GET") === "POST"
      ? new Response(JSON.stringify({ ok: true, revision: 1 }), { status: 200 })
      : new Response(JSON.stringify({ sdp: "offer", revision: 1 }), { status: 200 }));
  vi.stubGlobal("fetch", fetchMock);
  render(<App />);
  // フラグメント(トークン)はマウント直後に履歴から消える。
  expect(location.hash).toBe("");
  expect(location.href).not.toContain(TOKEN);
  expect(location.search).toBe("?guest=test&name=Alice");
  expect(getUserMedia).not.toHaveBeenCalled();
  expect(fetchMock).not.toHaveBeenCalled();
  expect(screen.queryByRole("button", { name: "カメラとマイクを有効にして Answer 作成" })).not.toBeInTheDocument();

  fireEvent.click(button("カメラとマイクを有効にして参加"));
  await screen.findByText("接続を確認中…");
  expect(getUserMedia).toHaveBeenCalledOnce();
  expect(fetchMock.mock.calls.map(([url, init]) => [String(url), init?.method ?? "GET"])).toEqual([
    [`${SIGNAL}/signal/test/offer`, "GET"],
    [`${SIGNAL}/signal/test/answer`, "POST"],
  ]);
  for (const [, init] of fetchMock.mock.calls) {
    expect(new Headers(init?.headers).get("X-Room-Token")).toBe(TOKEN);
    expect(init).toMatchObject({ cache: "no-store", credentials: "omit", redirect: "error", referrerPolicy: "no-referrer" });
  }
  expect(JSON.parse(String(fetchMock.mock.calls[1]![1]?.body))).toEqual({ sdp: "answer" });
  expect(Peer.last.setRemoteDescription).toHaveBeenCalledWith({ type: "offer", sdp: "offer" });
  expect(document.body.textContent).not.toContain(TOKEN);
  expect(screen.getByText("手動で接続")).toBeInTheDocument();
});

it("guest page maps 401, 404 and network failures and keeps the manual fallback", async () => {
  const cases: Array<[string, () => Promise<Response>, string]> = [
    ["401", async () => new Response("{}", { status: 401 }), "招待リンクが無効です。"],
    ["404", async () => new Response("{}", { status: 404 }), "ルームの有効期限が切れました。"],
    ["500", async () => new Response("{}", { status: 500 }), "シグナリングに接続できません。手動接続をお試しください。"],
    ["network", async () => { throw new TypeError(`Failed to fetch ${TOKEN}`); }, "シグナリングに接続できません。手動接続をお試しください。"],
  ];
  for (const [label, respond, message] of cases) {
    const { local } = guestPage(`/?guest=test&name=Alice${hash()}`);
    vi.stubGlobal("fetch", vi.fn(respond));
    render(<App />);
    fireEvent.click(button("カメラとマイクを有効にして参加"));
    expect(await screen.findByText(message), label).toBeInTheDocument();
    expect(document.body.textContent, label).not.toContain(TOKEN);
    // v1 の手動接続は残り、メディアも解放される。
    expect(screen.getByText("手動で接続"), label).toBeInTheDocument();
    expect(screen.getByLabelText("Offer を貼り付け"), label).toBeInTheDocument();
    await waitFor(() => expect(local.video.stop, label).toHaveBeenCalled());
    cleanup();
    vi.unstubAllGlobals();
  }

  // 60 秒待っても offer が公開されなければ、同じ固定文言になる。
  guestPage(`/?guest=test&name=Alice${hash()}`);
  const fetchMock = vi.fn(async () => new Response(null, { status: 204 }));
  vi.stubGlobal("fetch", fetchMock);
  vi.useFakeTimers();
  render(<App />);
  fireEvent.click(button("カメラとマイクを有効にして参加"));
  await vi.advanceTimersByTimeAsync(2000);
  expect(fetchMock.mock.calls.length).toBeGreaterThanOrEqual(2);
  await vi.advanceTimersByTimeAsync(61_000);
  expect(screen.getByText("シグナリングに接続できません。手動接続をお試しください。")).toBeInTheDocument();
  expect(screen.getByLabelText("Offer を貼り付け")).toBeInTheDocument();
});

it("guest page without signal params renders the v1 manual ui", async () => {
  for (const url of [
    "/?guest=test&name=Alice",
    `/?guest=test&name=Alice#signal=${encodeURIComponent(SIGNAL)}&token=short`,
    `/?guest=test&name=Alice#signal=${encodeURIComponent("http://example.com")}&token=${TOKEN}`,
  ]) {
    const { getUserMedia } = guestPage(url);
    const fetchMock = vi.fn();
    vi.stubGlobal("fetch", fetchMock);
    render(<App />);
    expect(field("Offer を貼り付け"), url).toBeInTheDocument();
    expect(button("カメラとマイクを有効にして Answer 作成"), url).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "カメラとマイクを有効にして参加" }), url).not.toBeInTheDocument();
    expect(screen.queryByText("手動で接続"), url).not.toBeInTheDocument();
    expect(getUserMedia).not.toHaveBeenCalled();
    expect(fetchMock).not.toHaveBeenCalled();
    cleanup();
    vi.unstubAllGlobals();
  }

  // v1 の流れは従来どおり動く。
  const { getUserMedia } = guestPage("/?guest=test&name=Alice");
  render(<App />);
  expect(getUserMedia).not.toHaveBeenCalled();
  fireEvent.change(field("Offer を貼り付け"), { target: { value: "offer" } });
  fireEvent.click(button("カメラとマイクを有効にして Answer 作成"));
  expect(await screen.findByLabelText("Answer")).toHaveValue("answer");
});
