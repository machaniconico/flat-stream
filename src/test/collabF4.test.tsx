// F4 受け入れテスト TS-01〜TS-35(SPEC §9.3)。SPEC のみから書いた独立テスト。
import { act, cleanup, fireEvent, render, renderHook, screen, waitFor, within } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import App from "../App";
import { createBrowserApi } from "../lib/browserEngine";
import { parseIceServers } from "../lib/iceServers";
import { serializeProject } from "../lib/projectJson";
import { qrPath } from "../lib/qr";
import type { StudioApi } from "../lib/studioApi";
import type { IceServerConfig, SignalRoom, SignalingStatus } from "../lib/types";
import {
  buildGuestInviteUrl, buildSignalInviteUrl, fetchSignalOffer, getGuestVideo, GuestPeerSession,
  guestMediaConstraints, parseGuestJoinParams,
} from "../lib/webrtcGuest";
import {
  clearIceServers, disconnectGuest, disconnectGuests, setGuestOptions, setIceServers, startGuest,
  startSignalRoom, useGuestCall, useIceServers,
} from "../store/guests";
import { currentSlide, resetStudio, useStudio } from "../store/studio";
import iceFixture from "./fixtures/ice-servers.json";

const state = useStudio.getState;
const button = (name: string | RegExp) => screen.getByRole("button", { name });
const field = (name: string) => screen.getByRole("textbox", { name });

const TOKEN = "A".repeat(20) + "b".repeat(20) + "-_9";
const SIGNAL = "http://127.0.0.1:49152";
const HTTPS_SIGNAL = "https://signal.example";
const PAGE = "https://page.example/app";
const USER = "CANARY-USER-4d2e";
const PASS = "CANARY-PASS-8a6f";
const ICE: IceServerConfig[] = [
  { urls: ["stun:stun.example.com:3478"] },
  { urls: ["turn:turn.example.com:3478?transport=udp"], username: USER, credential: PASS },
];
const INPUT_ERROR = "STUN / TURN の設定を確認してください。";
const CONSENT = "このリレーに STUN / TURN の認証情報を預ける";
const HOST_ONLY = "STUN / TURN は配信者側だけに適用されます。";
const PERMISSION = "カメラの権限を確認してください。";
const START_SIGNAL = "シグナリング起動 / ルーム作成";

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
  disconnectGuests();
  clearIceServers();
  Reflect.deleteProperty(navigator, "wakeLock");
  history.replaceState(null, "", "/");
  localStorage.clear();
  sessionStorage.clear();
});

// ---------------------------------------------------------------------------------------------
// フィクスチャ
// ---------------------------------------------------------------------------------------------

type Track = { kind: string; enabled: boolean; muted: boolean; readyState: string; stop: ReturnType<typeof vi.fn> };
const track = (kind: string): Track => ({ kind, enabled: true, muted: false, readyState: "live", stop: vi.fn() });

class FakeStream {
  constructor(public tracks: Track[] = []) {}
  getTracks() { return [...this.tracks]; }
  getVideoTracks() { return this.tracks.filter((t) => t.kind === "video"); }
  getAudioTracks() { return this.tracks.filter((t) => t.kind === "audio"); }
  addTrack(t: Track) { this.tracks.push(t); }
  removeTrack(t: Track) { this.tracks = this.tracks.filter((other) => other !== t); }
}

function media(withAudio = true) {
  const video = track("video");
  const audio = track("audio");
  const stream = new FakeStream(withAudio ? [audio, video] : [video]) as unknown as MediaStream;
  return { stream, video, audio };
}

type Sender = {
  track: Track;
  replaceTrack: ReturnType<typeof vi.fn>;
  getParameters: () => { encodings: object[] };
  setParameters: ReturnType<typeof vi.fn>;
};

class Peer {
  static instances: Peer[] = [];
  static args: unknown[][] = [];
  static last: Peer;
  static reset() { Peer.instances = []; Peer.args = []; }
  constructor(...args: unknown[]) {
    Peer.last = this;
    Peer.instances.push(this);
    Peer.args.push(args);
  }
  connectionState = "new";
  iceGatheringState = "complete";
  ontrack?: (event: object) => void;
  onconnectionstatechange?: () => void;
  onicegatheringstatechange?: () => void;
  localDescription?: RTCSessionDescriptionInit;
  senders: Sender[] = [];
  addTransceiver = vi.fn();
  addTrack = vi.fn((t: Track, _stream?: unknown) => {
    const sender: Sender = {
      track: t,
      replaceTrack: vi.fn(async (next: Track) => { sender.track = next; }),
      getParameters: () => ({ encodings: [{}] }),
      setParameters: vi.fn(async () => {}),
    };
    this.senders.push(sender);
    return sender;
  });
  createOffer = async () => ({ type: "offer", sdp: "offer" });
  createAnswer = async () => ({ type: "answer", sdp: "answer" });
  setLocalDescription = async (desc: RTCSessionDescriptionInit) => { this.localDescription = desc; };
  setRemoteDescription = vi.fn(async (_desc: RTCSessionDescriptionInit) => {});
  close = vi.fn();
}

function installWebRtc(peer: unknown = Peer) {
  Peer.reset();
  vi.stubGlobal("RTCPeerConnection", peer);
  vi.stubGlobal("MediaStream", FakeStream);
  vi.spyOn(HTMLMediaElement.prototype, "play").mockResolvedValue();
}

function connect(peer: Peer) {
  const remote = media();
  act(() => {
    peer.ontrack?.({ streams: [remote.stream], track: remote.video });
    peer.connectionState = "connected";
    peer.onconnectionstatechange?.();
  });
  return remote;
}

const signalStatus = (running: boolean): SignalingStatus => ({
  running, port: running ? 49152 : null, address: running ? "127.0.0.1:49152" : null,
  allowLan: false, rooms: 0, connections: 0, lastError: null,
});

type RoomShape = { signalUrl?: string; transport?: "local" | "relay"; ttl?: number };

async function desktop(over: Record<string, unknown> = {}, shape: RoomShape = {}) {
  installWebRtc();
  let running = false;
  const mocks = {
    getSignalingStatus: vi.fn(async () => signalStatus(running)),
    startSignaling: vi.fn(async (_port: number, _allowLan: boolean) => { running = true; return signalStatus(true); }),
    stopSignaling: vi.fn(async () => { running = false; return signalStatus(false); }),
    createSignalRoom: vi.fn(async (roomId: string, relayUrl: string | null): Promise<SignalRoom> => ({
      roomId, roomToken: TOKEN,
      transport: shape.transport ?? "local",
      signalUrl: shape.signalUrl ?? relayUrl ?? SIGNAL,
      expiresAtMs: Date.now() + (shape.ttl ?? 600_000),
    })),
    closeSignalRoom: vi.fn(async (_roomId: string) => true),
    publishSignalOffer: vi.fn(async (_roomId: string, _sdp: string) => null),
    pollSignalAnswer: vi.fn(async (_roomId: string) => null as string | null),
    setSignalRoomIce: vi.fn(async (_roomId: string, _ice: IceServerConfig[], _allow: boolean) => null),
    ...over,
  };
  await resetStudio({ ...createBrowserApi(), backend: "tauri", ...mocks } as unknown as StudioApi);
  return mocks;
}

const callOf = (room: string) => renderHook(() => useGuestCall(room)).result.current;
const iceState = () => renderHook(() => useIceServers()).result.current;

const hash = (signal = SIGNAL) => `#signal=${encodeURIComponent(signal)}&token=${TOKEN}`;

function offerFetch(iceServers?: unknown) {
  const fetchMock = vi.fn(async (_url: unknown, init?: RequestInit) =>
    (init?.method ?? "GET") === "POST"
      ? new Response(JSON.stringify({ ok: true, revision: 1 }), { status: 200 })
      : new Response(JSON.stringify({ sdp: "offer", revision: 1, ...(iceServers === undefined ? {} : { iceServers }) }), { status: 200 }));
  vi.stubGlobal("fetch", fetchMock);
  return fetchMock;
}

function setMediaDevices(getUserMedia: unknown) {
  Object.defineProperty(navigator, "mediaDevices", { configurable: true, value: { getUserMedia } });
}

/** 呼ばれるたびに新しい track を返す getUserMedia。 */
function cameraDevices() {
  const made: ReturnType<typeof media>[] = [];
  const getUserMedia = vi.fn(async (constraints: MediaStreamConstraints) => {
    const next = media(Boolean(constraints.audio));
    made.push(next);
    return next.stream;
  });
  setMediaDevices(getUserMedia);
  return { getUserMedia, made };
}

function cameraPage() {
  installWebRtc();
  history.replaceState(null, "", `/?guest=cam&name=Phone&mode=camera${hash()}`);
  return offerFetch();
}

const START_CAMERA = "カメラを開始";
const TO_FRONT = "前面カメラに切り替え";
const TO_BACK = "背面カメラに切り替え";

async function connectCamera() {
  fireEvent.click(button(START_CAMERA));
  await waitFor(() => expect(Peer.last?.setRemoteDescription).toHaveBeenCalled());
  connect(Peer.last);
  await screen.findByRole("button", { name: TO_FRONT });
}

async function connectedCamera() {
  const fetchMock = cameraPage();
  const devices = cameraDevices();
  render(<App />);
  await connectCamera();
  return { ...devices, fetchMock, peer: Peer.last };
}

/** ホスト側の映像 upload を動かすためのセットアップ。 */
async function uploadRoom(setGuestFrame: (room: string, jpeg: string | null) => Promise<unknown>) {
  installWebRtc();
  await resetStudio({ ...createBrowserApi(), setGuestFrame } as unknown as StudioApi);
  await state().addLayer("guest");
  const kind = currentSlide(state())!.layers.find((l) => l.kind.kind === "guest")!.kind;
  if (kind.kind !== "guest") throw Error("missing guest");
  const canvases: HTMLCanvasElement[] = [];
  const ctx = { drawImage: vi.fn(), fillRect: vi.fn() };
  vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockImplementation(function (this: HTMLCanvasElement) {
    canvases.push(this);
    return ctx as unknown as CanvasRenderingContext2D;
  } as never);
  const toDataURL = vi.spyOn(HTMLCanvasElement.prototype, "toDataURL").mockReturnValue("data:image/jpeg;base64,frame");
  vi.useFakeTimers();
  return { room: kind.room_id, ctx, canvases, toDataURL };
}

async function startUpload(room: string) {
  await startGuest(room);
  connect(Peer.last);
  const video = getGuestVideo(room)!;
  Object.defineProperties(video, {
    readyState: { configurable: true, value: 2 },
    videoWidth: { configurable: true, value: 1280 },
    videoHeight: { configurable: true, value: 720 },
  });
}

const tick = (ms: number) => act(async () => { await vi.advanceTimersByTimeAsync(ms); });

/** 公開参加ページを設定し、ルームを作成した配信者画面。 */
async function hostWithRoom(options: RoomShape & { page?: string | null } = {}) {
  const writeText = vi.fn().mockResolvedValue(undefined);
  Object.defineProperty(navigator, "clipboard", { configurable: true, value: { writeText } });
  const mocks = await desktop({}, { signalUrl: HTTPS_SIGNAL, ...options });
  render(<App />);
  fireEvent.click(button("ゲスト"));
  fireEvent.change(field("ゲスト名"), { target: { value: "Alice" } });
  const room = (field("ルーム ID") as HTMLInputElement).value;
  const page = options.page === undefined ? PAGE : options.page;
  if (page !== null) {
    fireEvent.change(field("相手が開ける Flat Stream の公開 URL"), { target: { value: page } });
    fireEvent.click(button("招待 URL を生成"));
  }
  fireEvent.click(button(START_SIGNAL));
  await screen.findByText("••••••••" + TOKEN.slice(-4));
  return { mocks, room, writeText };
}

async function copiedInviteUrl(writeText: ReturnType<typeof vi.fn>) {
  const copy = screen.getAllByRole("button").find((b) => /トークン付き/.test(b.getAttribute("aria-label") ?? b.textContent ?? ""));
  fireEvent.click(copy!);
  await waitFor(() => expect(writeText).toHaveBeenCalled());
  return String(writeText.mock.calls.at(-1)![0]);
}

const qrSvgs = (url: string) => {
  const { path } = qrPath(url);
  return [...document.querySelectorAll("svg")].filter((svg) =>
    [...svg.querySelectorAll("path")].some((p) => p.getAttribute("d") === path));
};

function expand(value: unknown): unknown {
  if (Array.isArray(value)) return value.map(expand);
  if (!value || typeof value !== "object") return value;
  const parts = (value as { $cat?: [string, number][] }).$cat;
  if (parts) return parts.map(([piece, count]) => piece.repeat(count)).join("");
  return Object.fromEntries(Object.entries(value).map(([k, v]) => [k, expand(v)]));
}

// ---------------------------------------------------------------------------------------------
// TS-01〜TS-14: ICE
// ---------------------------------------------------------------------------------------------

it("ICE 共通 fixture の合否が Rust と一致する", () => {
  const cases = iceFixture.cases as { name: string; valid: boolean; value: unknown }[];
  expect(cases.length).toBeGreaterThanOrEqual(100);
  for (const { name, valid, value } of cases) {
    const input = expand(value);
    if (valid) {
      expect(parseIceServers(input), name).toEqual(input);
      continue;
    }
    let message = "";
    expect(() => {
      try { parseIceServers(input); } catch (error) { message = (error as Error).message; throw error; }
    }, name).toThrow();
    expect(message, name).not.toBe("");
    // 固定文言なので、入力の文字列は混ざらない。
    const strings: string[] = [];
    JSON.stringify(input, (_key, v) => { if (typeof v === "string" && v.length >= 4) strings.push(v); return v; });
    for (const secret of strings) expect(message, name).not.toContain(secret);
  }
  const messages = [[{ urls: ["turn:a.example"], username: USER }], PASS].map((input) => {
    try { parseIceServers(input); return ""; } catch (error) { return (error as Error).message; }
  });
  expect(messages[0]).toBe(messages[1]);
});

it("ICE が空なら RTCPeerConnection を引数なしで作る", async () => {
  installWebRtc();
  await new GuestPeerSession().createOfferSdp();
  await new GuestPeerSession().createOfferSdp([]);
  await new GuestPeerSession().acceptOfferAndCreateAnswer("offer");
  await new GuestPeerSession().acceptOfferAndCreateAnswer("offer", []);
  expect(Peer.args.map((args) => args.length)).toEqual([0, 0, 0, 0]);
  await new GuestPeerSession().createOfferSdp(ICE);
  expect(Peer.args.at(-1)).toEqual([{ iceServers: ICE }]);
});

it("Host と Guest が同じ ICE を RTCPeerConnection に渡す", async () => {
  const mocks = await desktop();
  setIceServers(ICE);
  await startSignalRoom("room-a");
  const hostArgs = Peer.args.at(-1);
  expect(hostArgs).toEqual([{ iceServers: ICE }]);
  const shared = mocks.setSignalRoomIce.mock.calls[0]![1];
  disconnectGuests();
  clearIceServers();

  installWebRtc();
  setMediaDevices(vi.fn().mockResolvedValue(media().stream));
  history.replaceState(null, "", `/?guest=test&name=Alice${hash()}`);
  offerFetch(shared);
  await resetStudio(createBrowserApi());
  render(<App />);
  fireEvent.click(button("カメラとマイクを有効にして参加"));
  await screen.findByText("接続を確認中…");
  expect(Peer.args).toEqual([hostArgs]);
});

it("ルーム作成・ICE 設定・Offer 公開をこの順で行う", async () => {
  const log: unknown[][] = [];
  class Logged extends Peer {
    createOffer = async () => { log.push(["createOffer", ...Peer.args.at(-1)!]); return { type: "offer", sdp: "offer" }; };
  }
  const mocks = await desktop();
  vi.stubGlobal("RTCPeerConnection", Logged);
  const real = mocks.createSignalRoom.getMockImplementation()!;
  mocks.createSignalRoom.mockImplementation(async (id, relay) => { log.push(["create", id, relay]); return real(id, relay); });
  mocks.setSignalRoomIce.mockImplementation(async (...args) => { log.push(["ice", ...args]); return null; });
  mocks.publishSignalOffer.mockImplementation(async (...args) => { log.push(["publish", ...args]); return null; });
  mocks.pollSignalAnswer.mockImplementation(async (id) => { log.push(["poll", id]); return null; });
  setIceServers(ICE);
  vi.useFakeTimers();
  await startSignalRoom("room-a");
  await tick(999);
  expect(log.filter(([name]) => name === "poll")).toHaveLength(0);
  await tick(1);
  expect(log).toStrictEqual([
    ["create", "room-a", null],
    ["ice", "room-a", ICE, false],
    ["createOffer", { iceServers: ICE }],
    ["publish", "room-a", "offer"],
    ["poll", "room-a"],
  ]);
});

it("ICE が空なら追加コマンドを呼ばない", async () => {
  const mocks = await desktop();
  await startSignalRoom("room-a");
  setIceServers([]);
  await startSignalRoom("room-b");
  expect(mocks.setSignalRoomIce).toHaveBeenCalledTimes(0);
  expect(mocks.publishSignalOffer.mock.calls).toEqual([["room-a", "offer"], ["room-b", "offer"]]);
  expect(Peer.args.map((args) => args.length)).toEqual([0, 0]);
});

it("ICE 設定に失敗したら公開せずルームを閉じる", async () => {
  const mocks = await desktop({
    setSignalRoomIce: vi.fn(async () => { throw new Error(`boom ${PASS}`); }),
  });
  const disconnect = vi.spyOn(GuestPeerSession.prototype, "disconnect");
  setIceServers(ICE);
  vi.useFakeTimers();
  await startSignalRoom("room-a");
  await tick(2000);
  expect(mocks.setSignalRoomIce).toHaveBeenCalledOnce();
  expect(mocks.publishSignalOffer).toHaveBeenCalledTimes(0);
  expect(mocks.closeSignalRoom.mock.calls).toEqual([["room-a"]]);
  expect(mocks.pollSignalAnswer).toHaveBeenCalledTimes(0);
  expect(disconnect).toHaveBeenCalled();
  for (const peer of Peer.instances) expect(peer.close).toHaveBeenCalled();
  expect(callOf("room-a")?.error ?? "").not.toContain(PASS);
});

it("ICE 設定中の切断後に Offer を公開しない", async () => {
  let release!: (value: null) => void;
  const mocks = await desktop({
    setSignalRoomIce: vi.fn(() => new Promise<null>((resolve) => { release = resolve; })),
  });
  setIceServers(ICE);
  const pending = startSignalRoom("room-a");
  await waitFor(() => expect(mocks.setSignalRoomIce).toHaveBeenCalledOnce());
  disconnectGuest("room-a");
  release(null);
  await pending;
  await new Promise((resolve) => setTimeout(resolve, 0));
  expect(mocks.publishSignalOffer).toHaveBeenCalledTimes(0);
  expect(callOf("room-a")).toBeUndefined();
  for (const peer of Peer.instances) expect(peer.close).toHaveBeenCalled();
});

async function relayFromUi(consent: boolean) {
  const mocks = await desktop({}, { transport: "relay" });
  setIceServers(ICE);
  render(<App />);
  fireEvent.click(button("ゲスト"));
  fireEvent.change(field("外部リレー URL(任意)"), { target: { value: "https://relay.example/base" } });
  const box = screen.getByRole("checkbox", { name: CONSENT });
  expect(box).not.toBeChecked();
  if (consent) fireEvent.click(box);
  fireEvent.click(button(START_SIGNAL));
  await waitFor(() => expect(mocks.publishSignalOffer).toHaveBeenCalledOnce());
  return mocks;
}

it("同意のないリレーへ ICE を渡さない", async () => {
  const mocks = await relayFromUi(false);
  expect(mocks.setSignalRoomIce).toHaveBeenCalledTimes(0);
  expect(Peer.args.at(-1)).toEqual([{ iceServers: ICE }]);
  expect(await screen.findByText(HOST_ONLY)).toBeInTheDocument();
});

it("同意済みリレーには allowRelay を渡す", async () => {
  const mocks = await relayFromUi(true);
  expect(mocks.setSignalRoomIce).toHaveBeenCalledOnce();
  expect(mocks.setSignalRoomIce.mock.calls[0]!.slice(1)).toEqual([ICE, true]);
  expect(screen.queryByText(HOST_ONLY)).not.toBeInTheDocument();
});

it("ゲストの通信は ICE ありでも GET と POST の 2 回", async () => {
  installWebRtc();
  setMediaDevices(vi.fn().mockResolvedValue(media().stream));
  history.replaceState(null, "", `/?guest=test&name=Alice${hash()}`);
  const fetchMock = offerFetch(ICE);
  render(<App />);
  fireEvent.click(button("カメラとマイクを有効にして参加"));
  await screen.findByText("接続を確認中…");
  expect(Peer.args).toEqual([[{ iceServers: ICE }]]);
  expect(fetchMock.mock.calls.map(([url, init]) => [String(url), init?.method ?? "GET"])).toEqual([
    [`${SIGNAL}/signal/test/offer`, "GET"],
    [`${SIGNAL}/signal/test/answer`, "POST"],
  ]);
  expect(JSON.parse(String(fetchMock.mock.calls[1]![1]?.body))).toEqual({ sdp: "answer" });
});

it("不正な ICE を受けたゲストは接続を作らない", async () => {
  installWebRtc();
  const bad = [{ urls: ["turn:turn.example.com"], username: USER, credential: PASS, extra: 1 }];
  const fetchMock = offerFetch(bad);
  await expect(fetchSignalOffer(SIGNAL, "test", TOKEN)).rejects.toThrow(/^signal:ice$/);
  fetchMock.mockClear();

  const local = media();
  setMediaDevices(vi.fn().mockResolvedValue(local.stream));
  history.replaceState(null, "", `/?guest=test&name=Alice${hash()}`);
  render(<App />);
  fireEvent.click(button("カメラとマイクを有効にして参加"));
  const alert = await screen.findByRole("alert");
  expect(alert.textContent).not.toBe("");
  expect(Peer.instances).toHaveLength(0);
  await waitFor(() => expect(local.video.stop).toHaveBeenCalled());
  expect(local.audio.stop).toHaveBeenCalled();
  expect(fetchMock.mock.calls.filter(([, init]) => init?.method === "POST")).toHaveLength(0);
  for (const secret of [USER, PASS, TOKEN, "signal:ice"]) expect(document.body.textContent).not.toContain(secret);
});

it("ICE の秘密が保存先・URL・DOM・通知に出ない", async () => {
  const logs = (["log", "info", "warn", "error", "debug"] as const).map((level) => vi.spyOn(console, level));
  const { room, writeText, mocks } = await hostWithRoom();
  act(() => setIceServers(ICE));
  fireEvent.click(button(START_SIGNAL));
  await waitFor(() => expect(mocks.setSignalRoomIce).toHaveBeenCalledOnce());
  await copiedInviteUrl(writeText);
  mocks.setSignalRoomIce.mockRejectedValueOnce(new Error(`${USER} ${PASS}`));
  await act(async () => { await startSignalRoom(room); });
  expect(() => setIceServers([{ urls: ["turn:a.example"], username: USER, credential: `${PASS}\n` }])).not.toThrow(PASS);

  const surfaces = [
    JSON.stringify(Object.entries(localStorage)),
    JSON.stringify(Object.entries(sessionStorage)),
    serializeProject(state().project),
    JSON.stringify(state()),
    location.href,
    document.body.innerHTML,
    document.body.textContent ?? "",
    JSON.stringify(writeText.mock.calls),
    callOf(room)?.error ?? "",
    logs.flatMap((spy) => spy.mock.calls).map((call) => call.map(String).join(" ")).join("\n"),
  ];
  for (const [index, surface] of surfaces.entries()) {
    expect(surface, `surface ${index}`).not.toContain(USER);
    expect(surface, `surface ${index}`).not.toContain(PASS);
  }
});

it("手動 Offer に ICE の秘密を混ぜない", async () => {
  const writeText = vi.fn().mockResolvedValue(undefined);
  Object.defineProperty(navigator, "clipboard", { configurable: true, value: { writeText } });
  const mocks = await desktop();
  setIceServers(ICE);
  render(<App />);
  fireEvent.click(button("ゲスト"));
  fireEvent.click(button("招待 URL をコピー"));
  await screen.findByText("招待 URL をコピーしました。");
  fireEvent.click(button("Offer 作成"));
  await screen.findByText("Answer 待ち");
  expect(Peer.args.at(-1)).toEqual([{ iceServers: ICE }]);
  expect(mocks.setSignalRoomIce).toHaveBeenCalledTimes(0);
  const outputs = [(field("Offer") as HTMLTextAreaElement).value, String(writeText.mock.calls.at(-1)![0])];
  expect(outputs[0]).toBe("offer");
  for (const output of outputs) {
    for (const secret of [USER, PASS, "turn.example.com"]) expect(output).not.toContain(secret);
  }
});

it("ICE 収集の時間切れは候補がある時だけ続行する", async () => {
  const gathering = (sdp: string) => class extends Peer {
    iceGatheringState = "gathering";
    createOffer = async () => ({ type: "offer", sdp });
  };
  const attempt = async (sdp: string, ice?: IceServerConfig[]) => {
    installWebRtc(gathering(sdp));
    const session = new GuestPeerSession();
    const result = session.createOfferSdp(ice).then((value) => ({ value }), (error: Error) => ({ error }));
    let settled = false;
    void result.then(() => { settled = true; });
    await vi.advanceTimersByTimeAsync(14_999);
    expect(settled).toBe(false);
    await vi.advanceTimersByTimeAsync(2);
    const outcome = await result;
    session.disconnect();
    return outcome;
  };
  vi.useFakeTimers();
  const candidate = "v=0\r\na=candidate:1 1 udp 1 192.0.2.1 9 typ host\r\n";
  expect(await attempt(candidate, ICE)).toEqual({ value: candidate });
  expect(await attempt("v=0\r\n", ICE)).toHaveProperty("error");
  expect(await attempt(candidate)).toHaveProperty("error");
  expect(await attempt(candidate, [])).toHaveProperty("error");
});

// ---------------------------------------------------------------------------------------------
// TS-15〜TS-21: 画質
// ---------------------------------------------------------------------------------------------

it("画質の既定は従来の URL と取得条件を保つ", async () => {
  const plain = buildGuestInviteUrl("room-a", "Alice", PAGE);
  expect([...new URL(plain).searchParams.keys()]).toEqual(["guest", "name"]);
  expect(buildGuestInviteUrl("room-a", "Alice", PAGE, { quality: "standard", cameraOnly: false })).toBe(plain);
  expect(buildSignalInviteUrl("room-a", "Alice", PAGE, HTTPS_SIGNAL, TOKEN, { quality: "standard" }))
    .toBe(buildSignalInviteUrl("room-a", "Alice", PAGE, HTTPS_SIGNAL, TOKEN));
  const fancy = new URL(buildGuestInviteUrl("room-a", "Alice", PAGE, { quality: "fullhd", cameraOnly: true }));
  expect(fancy.searchParams.get("quality")).toBe("fullhd");
  expect(fancy.searchParams.get("mode")).toBe("camera");
  expect(guestMediaConstraints({})).toEqual({ video: true, audio: true });

  installWebRtc();
  const getUserMedia = vi.fn().mockResolvedValue(media().stream);
  setMediaDevices(getUserMedia);
  history.replaceState(null, "", "/?guest=test&name=Alice");
  render(<App />);
  fireEvent.change(field("Offer を貼り付け"), { target: { value: "offer" } });
  fireEvent.click(button("カメラとマイクを有効にして Answer 作成"));
  await screen.findByLabelText("Answer");
  expect(getUserMedia.mock.calls).toStrictEqual([[{ video: true, audio: true }]]);
});

it("HD と FullHD の canvas と間隔", async () => {
  for (const [quality, width, height, jpeg] of [["hd", 1280, 720, 0.82], ["fullhd", 1920, 1080, 0.8]] as const) {
    const setGuestFrame = vi.fn(async (_room: string, _jpeg: string | null) => {});
    const { room, ctx, canvases, toDataURL } = await uploadRoom(setGuestFrame);
    setGuestOptions(room, { quality });
    await startUpload(room);
    await tick(32);
    expect(setGuestFrame, quality).toHaveBeenCalledTimes(0);
    await tick(1);
    expect(setGuestFrame, quality).toHaveBeenCalledTimes(1);
    await tick(66);
    expect(setGuestFrame, quality).toHaveBeenCalledTimes(3);
    expect([canvases.at(-1)!.width, canvases.at(-1)!.height]).toEqual([width, height]);
    expect(ctx.fillRect).toHaveBeenCalledWith(0, 0, width, height);
    expect(toDataURL).toHaveBeenLastCalledWith("image/jpeg", jpeg);
    disconnectGuest(room);
    vi.useRealTimers();
    vi.restoreAllMocks();
  }
});

it("送信待ち中はフレームを溜めない", async () => {
  let release!: () => void;
  const setGuestFrame = vi.fn((_room: string, jpeg: string | null) =>
    jpeg === null ? Promise.resolve() : new Promise<void>((resolve) => { release = resolve; }));
  const { room } = await uploadRoom(setGuestFrame);
  setGuestOptions(room, { quality: "hd" });
  await startUpload(room);
  await tick(330);
  expect(setGuestFrame.mock.calls).toEqual([[room, "frame"]]);
  // 停止後は新しいフレームを送らず、in-flight の完了後に null を 1 回だけ送る。
  disconnectGuest(room);
  release();
  await tick(330);
  expect(setGuestFrame.mock.calls).toEqual([[room, "frame"], [room, null]]);
});

it("上限超過フレームは再圧縮し、だめなら捨てて継続する", async () => {
  const setGuestFrame = vi.fn(async (_room: string, _jpeg: string | null) => {});
  const { room, toDataURL } = await uploadRoom(setGuestFrame);
  const big = "a".repeat(4_000_001);
  const exact = "b".repeat(4_000_000);
  let encode: (quality: number) => string = (q) => (q > 0.7 ? big : "small");
  toDataURL.mockImplementation((_type?: string, q?: unknown) => `data:image/jpeg;base64,${encode(q as number)}`);
  await startUpload(room);
  const sent = () => setGuestFrame.mock.calls.map(([, jpeg]) => jpeg).filter((jpeg) => jpeg !== null);

  await tick(66);
  expect(toDataURL.mock.calls.map((call) => call[1])).toEqual([0.82, 0.6]);
  expect(sent()).toEqual(["small"]);

  encode = () => big;
  toDataURL.mockClear();
  await tick(66);
  expect(toDataURL.mock.calls.map((call) => call[1])).toEqual([0.82, 0.6]);
  expect(sent()).toEqual(["small"]);

  encode = () => exact;
  toDataURL.mockClear();
  await tick(66);
  expect(toDataURL.mock.calls.map((call) => call[1])).toEqual([0.82]);
  expect(sent()).toHaveLength(2);
  expect(sent()[1]).toBe(exact);
  expect(callOf(room)?.error).toBeFalsy();
});

it("不正または重複した quality と mode は既定へ戻す", () => {
  const parse = (query: string) => {
    const result = parseGuestJoinParams(`guest=r1&name=A${query}`)!;
    expect(result.roomId).toBe("r1");
    return [result.quality ?? "standard", result.cameraOnly ?? false];
  };
  expect(parse("&quality=hd&mode=camera")).toEqual(["hd", true]);
  expect(parse("&quality=fullhd")).toEqual(["fullhd", false]);
  for (const query of [
    "&quality=4k&mode=screen", "&quality=&mode=", "&quality=HD&mode=Camera", "&quality=FullHD&mode=CAMERA",
    "&quality=hd&quality=hd&mode=camera&mode=camera", "&quality=hd&quality=fullhd&mode=x&mode=camera",
    "&quality=hd%20&mode=camera%00",
  ]) {
    expect(parse(query), query).toEqual(["standard", false]);
  }
});

it("接続中の画質変更は現在の送信に影響しない", async () => {
  const setGuestFrame = vi.fn(async (_room: string, _jpeg: string | null) => {});
  const { room, ctx, canvases } = await uploadRoom(setGuestFrame);
  await startUpload(room);
  await tick(66);
  expect(ctx.fillRect).toHaveBeenLastCalledWith(0, 0, 640, 360);
  act(() => setGuestOptions(room, { quality: "hd" }));
  setGuestFrame.mockClear();
  await tick(132);
  expect(setGuestFrame).toHaveBeenCalledTimes(2);
  expect(ctx.fillRect).toHaveBeenLastCalledWith(0, 0, 640, 360);
  expect([canvases.at(-1)!.width, canvases.at(-1)!.height]).toEqual([640, 360]);

  disconnectGuest(room);
  await tick(0);
  await startUpload(room);
  await tick(33);
  expect(ctx.fillRect).toHaveBeenLastCalledWith(0, 0, 1280, 720);
  disconnectGuest(room);
});

it("bitrate 設定が未対応でも接続する", async () => {
  const setParameters = vi.fn(async (_params: unknown) => { throw new Error("unsupported"); });
  class Rejecting extends Peer {
    getSenders = () => this.senders;
    addTrack = vi.fn((t: Track, _stream?: unknown) => {
      const sender: Sender = { track: t, replaceTrack: vi.fn(), getParameters: () => ({ encodings: [{}] }), setParameters };
      this.senders.push(sender);
      return sender;
    });
  }
  class Missing extends Peer {
    addTrack = vi.fn((_t: Track, _stream?: unknown) => undefined as unknown as Sender);
  }
  for (const Variant of [Missing, Rejecting]) {
    installWebRtc(Variant);
    const getUserMedia = vi.fn().mockResolvedValue(media().stream);
    setMediaDevices(getUserMedia);
    history.replaceState(null, "", "/?guest=test&name=Alice&quality=hd");
    render(<App />);
    fireEvent.change(field("Offer を貼り付け"), { target: { value: "offer" } });
    fireEvent.click(button("カメラとマイクを有効にして Answer 作成"));
    expect(await screen.findByLabelText("Answer")).toHaveValue("answer");
    expect(getUserMedia.mock.calls[0]![0]).toMatchObject({
      video: { width: { ideal: 1280 }, height: { ideal: 720 }, frameRate: { ideal: 30 } },
    });
    connect(Peer.last);
    if (Variant === Rejecting) {
      await waitFor(() => expect(setParameters).toHaveBeenCalled());
      expect(setParameters.mock.calls[0]![0]).toMatchObject({ encodings: [{ maxBitrate: 4_000_000 }] });
    }
    await act(async () => { await new Promise((resolve) => setTimeout(resolve, 0)); });
    expect(Peer.last.close).not.toHaveBeenCalled();
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
    cleanup();
  }
});

// ---------------------------------------------------------------------------------------------
// TS-22〜TS-30: スマホカメラ
// ---------------------------------------------------------------------------------------------

it("カメラモードは音声なし・背面優先で取得する", async () => {
  cameraPage();
  const { getUserMedia } = cameraDevices();
  render(<App />);
  expect(screen.getByRole("heading", { name: "スマホカメラ" })).toBeInTheDocument();
  expect(getUserMedia).not.toHaveBeenCalled();
  await connectCamera();
  expect(getUserMedia).toHaveBeenCalledOnce();
  expect(getUserMedia.mock.calls[0]![0]).toMatchObject({ audio: false, video: { facingMode: { ideal: "environment" } } });
  expect(guestMediaConstraints({ cameraOnly: true })).toMatchObject({
    audio: false, video: { facingMode: { ideal: "environment" } },
  });
  expect(button("切断")).toBeInTheDocument();
});

it("マイクを選んだ時だけ音声を要求する", async () => {
  cameraPage();
  const { getUserMedia } = cameraDevices();
  render(<App />);
  const mic = screen.getByRole("checkbox", { name: "マイクも使う" });
  expect(mic).not.toBeChecked();
  fireEvent.click(mic);
  await connectCamera();
  expect(getUserMedia.mock.calls[0]![0].audio).toBe(true);
  expect(Peer.last.addTrack).toHaveBeenCalledTimes(2);
});

it("カメラ切替は replaceTrack を使い再接続しない", async () => {
  const { getUserMedia, made, fetchMock, peer } = await connectedCamera();
  const sender = peer.senders.find((s) => s.track.kind === "video")!;
  const first = made[0]!.video;
  const fetches = fetchMock.mock.calls.length;
  fireEvent.click(button(TO_FRONT));
  await screen.findByRole("button", { name: TO_BACK });
  expect(getUserMedia).toHaveBeenCalledTimes(2);
  expect(getUserMedia.mock.calls[1]![0]).toMatchObject({ video: { facingMode: { ideal: "user" } } });
  expect(first.stop).toHaveBeenCalledOnce();
  expect(first.stop.mock.invocationCallOrder[0]!).toBeLessThan(getUserMedia.mock.invocationCallOrder[1]!);
  expect(sender.replaceTrack.mock.calls).toEqual([[made[1]!.video]]);
  expect(Peer.instances).toHaveLength(1);
  expect(peer.close).not.toHaveBeenCalled();
  expect(fetchMock.mock.calls).toHaveLength(fetches);
});

it("カメラ切替に失敗したら元の向きへ戻る", async () => {
  {
    const { getUserMedia, made, peer } = await connectedCamera();
    const sender = peer.senders.find((s) => s.track.kind === "video")!;
    getUserMedia.mockRejectedValueOnce(new Error("no front camera"));
    fireEvent.click(button(TO_FRONT));
    await waitFor(() => expect(sender.replaceTrack).toHaveBeenCalledOnce());
    expect(getUserMedia).toHaveBeenCalledTimes(3);
    expect(getUserMedia.mock.calls[2]![0]).toMatchObject({ video: { facingMode: { ideal: "environment" } } });
    expect(sender.replaceTrack.mock.calls[0]![0]).toBe(made.at(-1)!.video);
    expect(await screen.findByRole("button", { name: TO_FRONT })).toBeEnabled();
    expect(peer.close).not.toHaveBeenCalled();
    cleanup();
    disconnectGuests();
  }
  const { getUserMedia, made, peer } = await connectedCamera();
  getUserMedia.mockRejectedValue(new Error("camera gone"));
  fireEvent.click(button(TO_FRONT));
  await waitFor(() => expect(peer.close).toHaveBeenCalled());
  expect(getUserMedia).toHaveBeenCalledTimes(3);
  expect(made[0]!.video.stop).toHaveBeenCalled();
  expect(screen.queryByRole("button", { name: TO_BACK })).not.toBeInTheDocument();
});

async function pendingSwitch() {
  const context = await connectedCamera();
  let grant!: (stream: MediaStream) => void;
  context.getUserMedia.mockImplementationOnce(() => new Promise<MediaStream>((resolve) => { grant = resolve; }));
  const toggle = button(TO_FRONT);
  fireEvent.click(toggle);
  await waitFor(() => expect(context.getUserMedia).toHaveBeenCalledTimes(2));
  return { ...context, toggle, grant: (stream: MediaStream) => grant(stream) };
}

it("カメラ切替の連打は 1 回だけ実行する", async () => {
  const { getUserMedia, toggle, grant, peer } = await pendingSwitch();
  expect(toggle).toBeDisabled();
  fireEvent.click(toggle);
  fireEvent.click(toggle);
  expect(getUserMedia).toHaveBeenCalledTimes(2);
  await act(async () => grant(media(false).stream));
  expect(await screen.findByRole("button", { name: TO_BACK })).toBeEnabled();
  expect(getUserMedia).toHaveBeenCalledTimes(2);
  expect(peer.senders.find((s) => s.track.kind === "video")!.replaceTrack).toHaveBeenCalledOnce();
});

it("切替中に切断すると遅れて届いた track を止める", async () => {
  for (const leave of ["button", "unmount", "pagehide"]) {
    const { grant, peer } = await pendingSwitch();
    const sender = peer.senders.find((s) => s.track.kind === "video")!;
    if (leave === "button") fireEvent.click(button("切断"));
    else if (leave === "unmount") cleanup();
    else act(() => { window.dispatchEvent(new Event("pagehide")); });
    const late = media(false);
    await act(async () => grant(late.stream));
    expect(late.video.stop, leave).toHaveBeenCalled();
    expect(sender.replaceTrack, leave).toHaveBeenCalledTimes(0);
    cleanup();
    disconnectGuests();
  }
});

it("前面カメラはプレビューだけ反転する", async () => {
  const { made, peer } = await connectedCamera();
  const mirrored = () => {
    const video = document.querySelector("video")!;
    return /(^|\s)-scale-x-100(\s|$)|scale-x-\[-1\]|mirror/.test(video.className)
      || /scaleX\(-1\)|scale\(-1/.test(video.style.transform) || /^-1\b/.test(video.style.scale);
  };
  expect(mirrored()).toBe(false);
  fireEvent.click(button(TO_FRONT));
  await screen.findByRole("button", { name: TO_BACK });
  expect(mirrored()).toBe(true);
  // 送信は getUserMedia の track そのもの(canvas で反転しない)。
  expect(peer.senders.find((s) => s.track.kind === "video")!.track).toBe(made.at(-1)!.video);
  fireEvent.click(button(TO_BACK));
  await screen.findByRole("button", { name: TO_FRONT });
  expect(mirrored()).toBe(false);
});

it("Wake Lock を切断時に解放する", async () => {
  for (const support of ["ok", "missing", "rejected"]) {
    const release = vi.fn(async () => {});
    const request = vi.fn(async (_type: string) => {
      if (support === "rejected") throw new Error("denied");
      return { release, released: false, addEventListener: vi.fn(), removeEventListener: vi.fn() };
    });
    if (support === "missing") Reflect.deleteProperty(navigator, "wakeLock");
    else Object.defineProperty(navigator, "wakeLock", { configurable: true, value: { request } });
    const { made, peer } = await connectedCamera();
    expect(button(TO_FRONT), support).toBeEnabled();
    if (support !== "missing") await waitFor(() => expect(request).toHaveBeenCalledWith("screen"));
    expect(peer.close, support).not.toHaveBeenCalled();
    expect(made[0]!.video.stop, support).not.toHaveBeenCalled();
    await act(async () => { fireEvent.click(button("切断")); });
    if (support === "ok") {
      expect(request).toHaveBeenCalledOnce();
      expect(release).toHaveBeenCalledOnce();
    }
    cleanup();
    disconnectGuests();
  }
});

it("カメラ権限の拒否後に再試行できる", async () => {
  const fetchMock = cameraPage();
  const { getUserMedia, made } = cameraDevices();
  getUserMedia.mockRejectedValueOnce(new DOMException("denied", "NotAllowedError"));
  render(<App />);
  fireEvent.click(button(START_CAMERA));
  expect(await screen.findByRole("alert")).toHaveTextContent(PERMISSION);
  expect(button(START_CAMERA)).toBeEnabled();
  expect(made).toHaveLength(0);
  expect(fetchMock.mock.calls.filter(([, init]) => init?.method === "POST")).toHaveLength(0);
  await connectCamera();
  expect(getUserMedia).toHaveBeenCalledTimes(2);
  expect(screen.queryByText(PERMISSION)).not.toBeInTheDocument();
  fireEvent.click(button("切断"));
  expect(made).toHaveLength(1);
  expect(made[0]!.video.stop).toHaveBeenCalled();
});

// ---------------------------------------------------------------------------------------------
// TS-31〜TS-35: QR と ICE 入力
// ---------------------------------------------------------------------------------------------

it("QR は既定で非表示、操作で表示と消去ができる", async () => {
  const { writeText } = await hostWithRoom();
  const url = await copiedInviteUrl(writeText);
  const toggle = button("QR コードを表示");
  expect(toggle).toHaveAttribute("aria-expanded", "false");
  expect(qrSvgs(url)).toHaveLength(0);
  fireEvent.click(toggle);
  const hide = button("QR コードを隠す");
  expect(hide).toHaveAttribute("aria-expanded", "true");
  expect(qrSvgs(url)).toHaveLength(1);
  const { size } = qrPath(url);
  expect(qrSvgs(url)[0]!.getAttribute("viewBox")).toBe(`0 0 ${size} ${size}`);
  fireEvent.click(hide);
  expect(button("QR コードを表示")).toHaveAttribute("aria-expanded", "false");
  expect(qrSvgs(url)).toHaveLength(0);
});

it("QR の DOM に URL とトークンを出さない", async () => {
  const { writeText } = await hostWithRoom();
  const url = await copiedInviteUrl(writeText);
  fireEvent.click(button("QR コードを表示"));
  expect(qrSvgs(url)).toHaveLength(1);
  const attributes = [...document.querySelectorAll("*")].flatMap((el) => [...el.attributes].map((a) => a.value));
  const surfaces = [document.body.innerHTML, document.body.textContent ?? "", ...attributes];
  for (const secret of [TOKEN, url, url.replaceAll("&", "&amp;")]) {
    for (const surface of surfaces) expect(surface).not.toContain(secret);
  }
});

it("QR は切断・再作成・接続完了・失効で消える", async () => {
  for (const cause of ["disconnect", "recreate", "connected", "expired"]) {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const { room, writeText, mocks } = await hostWithRoom({ ttl: 60_000 });
    const url = await copiedInviteUrl(writeText);
    fireEvent.click(button("QR コードを表示"));
    expect(qrSvgs(url), cause).toHaveLength(1);
    if (cause === "disconnect") act(() => disconnectGuest(room));
    if (cause === "recreate") {
      // 同じトークンだと同じ QR になるので、描画の有無は旧 path で確認する。
      mocks.createSignalRoom.mockImplementationOnce(async (roomId: string) => ({
        roomId, roomToken: "z".repeat(43), transport: "local", signalUrl: HTTPS_SIGNAL, expiresAtMs: Date.now() + 60_000,
      }));
      await act(async () => { await startSignalRoom(room); });
    }
    if (cause === "connected") connect(Peer.last);
    if (cause === "expired") {
      await tick(30_000);
      expect(qrSvgs(url), "not yet expired").toHaveLength(1);
      await tick(30_001);
    }
    await waitFor(() => expect(qrSvgs(url), cause).toHaveLength(0));
    expect(screen.queryByRole("button", { name: "QR コードを隠す" }), cause).not.toBeInTheDocument();
    cleanup();
    disconnectGuests();
    localStorage.clear();
    vi.useRealTimers();
    vi.restoreAllMocks();
  }
});

it("HTTPS でない接続先では QR を無効にする", async () => {
  const reasons = () => (document.body.textContent?.match(/HTTPS/g) ?? []).length;
  const check = async (page: string, signalUrl: string) => {
    await hostWithRoom({ page, signalUrl });
    const toggle = button("QR コードを表示") as HTMLButtonElement;
    const result = { disabled: toggle.disabled, reasons: reasons() };
    cleanup();
    disconnectGuests();
    localStorage.clear();
    return result;
  };
  const good = await check(PAGE, HTTPS_SIGNAL);
  expect(good.disabled).toBe(false);
  for (const [page, signalUrl] of [["http://192.168.0.5:1420/", HTTPS_SIGNAL], [PAGE, SIGNAL]] as const) {
    const bad = await check(page, signalUrl);
    expect(bad.disabled, `${page} ${signalUrl}`).toBe(true);
    expect(bad.reasons, `${page} ${signalUrl}`).toBeGreaterThan(good.reasons);
  }
});

it("ICE 入力値を消去できる", async () => {
  await desktop();
  setIceServers(ICE);
  render(<App />);
  fireEvent.click(button("ゲスト"));
  fireEvent.click(screen.getByText("STUN / TURN 設定"));
  const clear = button("設定を消去");
  let panel: HTMLElement = clear.parentElement!;
  while (!panel.querySelector('input[type="password"]')) panel = panel.parentElement!;
  const inputs = () => [...panel.querySelectorAll<HTMLInputElement>('input:not([type="checkbox"]), textarea')];
  fireEvent.change(within(panel).getAllByLabelText(/URL/)[0]!, { target: { value: "turn:typed.example" } });
  fireEvent.change(within(panel).getAllByLabelText(/ユーザー名/)[0]!, { target: { value: "typed-user" } });
  const password = within(panel).getAllByLabelText(/パスワード/, { selector: "input" })[0]!;
  expect(password).toHaveAttribute("type", "password");
  fireEvent.change(password, { target: { value: "typed-pass" } });
  expect(inputs().some((input) => input.value !== "")).toBe(true);

  fireEvent.click(clear);
  expect(iceState()).toEqual([]);
  expect(inputs().length).toBeGreaterThan(0);
  for (const input of inputs()) expect(input.value).toBe("");
  expect(screen.queryByText(INPUT_ERROR)).not.toBeInTheDocument();
  await act(async () => { await startGuest("room-a"); });
  expect(Peer.args.at(-1)).toEqual([]);
});
