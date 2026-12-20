import { cleanGuestName, cleanRoomId, validBrowserUrl } from "./scene";

export function createRoomId() {
  return "room-" + Array.from(crypto.getRandomValues(new Uint8Array(12)),
    (n) => n.toString(16).padStart(2, "0")).join("");
}

export function buildGuestInviteUrl(roomId: string, guestName: string, baseUrl = globalThis.location?.href) {
  if (!roomId || roomId !== cleanRoomId(roomId)) throw Error("ルーム ID が無効です。");
  if (!baseUrl || !validBrowserUrl(baseUrl)) throw Error("参加ページの HTTP(S) URL を指定してください。");
  const url = new URL(baseUrl);
  if (url.username || url.password) throw Error("認証情報を含む URL は使えません。");
  url.search = new URLSearchParams({ guest: roomId, name: cleanGuestName(guestName) }).toString();
  url.hash = "";
  return url.href;
}

export function parseGuestJoinParams(search: string) {
  const params = new URLSearchParams(search);
  const roomId = params.get("guest");
  if (!roomId || roomId !== cleanRoomId(roomId) || params.getAll("guest").length !== 1) return null;
  return { roomId, guestName: cleanGuestName(params.get("name") ?? "") };
}

const videos = new Map<string, HTMLVideoElement>();
export function registerGuestVideo(roomId: string, video: HTMLVideoElement | null) {
  if (video) videos.set(roomId, video);
  else videos.delete(roomId);
}
export const getGuestVideo = (roomId: string) => videos.get(roomId);

export function guestVideoAvailable(video: HTMLVideoElement) {
  const stream = video.srcObject as MediaStream | null;
  return !video.ended && (!stream || stream.getVideoTracks().some((track) => track.readyState !== "ended" && !track.muted));
}

// Fit the entire camera frame, including portrait phones, into the output rectangle.
export function drawGuestVideo(ctx: CanvasRenderingContext2D, video: HTMLVideoElement,
  x: number, y: number, width: number, height: number) {
  const scale = Math.min(width / video.videoWidth, height / video.videoHeight);
  const w = video.videoWidth * scale;
  const h = video.videoHeight * scale;
  ctx.fillStyle = "#000";
  ctx.fillRect(x, y, width, height);
  ctx.drawImage(video, x + (width - w) / 2, y + (height - h) / 2, w, h);
}

// Textarea paste normalizes line breaks. Restore SDP's CRLF before parsing.
function pastedSdp(value: string) {
  const trimmed = value.trim();
  return value.includes("\n") ? trimmed.replace(/\r?\n/g, "\r\n") + "\r\n" : trimmed;
}

// Manual signalling exchanges a single SDP per side, including gathered ICE candidates.
export class GuestPeerSession {
  private peer?: RTCPeerConnection;
  private remote: MediaStream | null = null;
  private cancelGather?: () => void;
  private closed = false;

  constructor(private local?: MediaStream, private changed?: () => void) {}

  getState() { return this.peer?.connectionState ?? (this.closed ? "closed" : "new"); }
  getRemoteStream() { return this.remote; }

  private open() {
    if (typeof RTCPeerConnection === "undefined") throw Error("この環境では WebRTC (RTCPeerConnection) を利用できません。");
    if (this.peer || this.closed) throw Error("新しいセッションで再試行してください。");
    const pc = new RTCPeerConnection();
    this.peer = pc;
    pc.onconnectionstatechange = () => this.changed?.();
    pc.ontrack = ({ track, streams }) => {
      if (this.closed) return;
      this.remote ??= streams[0] ?? new MediaStream();
      if (!this.remote.getTracks().includes(track)) this.remote.addTrack(track);
      this.changed?.();
    };
    if (this.local) for (const track of this.local.getTracks()) pc.addTrack(track, this.local);
    return pc;
  }

  private async describe(pc: RTCPeerConnection, description: RTCSessionDescriptionInit) {
    await pc.setLocalDescription(description);
    if (!this.closed && pc.iceGatheringState && pc.iceGatheringState !== "complete") {
      await new Promise<void>((resolve, reject) => {
        const finish = (message?: string) => {
          clearTimeout(timer);
          pc.onicegatheringstatechange = null;
          this.cancelGather = undefined;
          if (message) reject(Error(message));
          else resolve();
        };
        const timer = setTimeout(() => finish("接続情報の取得がタイムアウトしました。再試行してください。"), 15000);
        this.cancelGather = () => finish("切断しました。");
        pc.onicegatheringstatechange = () => {
          if (pc.iceGatheringState === "complete") finish();
        };
      });
    }
    const sdp = pc.localDescription?.sdp ?? description.sdp;
    if (this.closed || !sdp) throw Error("接続情報を生成できませんでした。");
    return sdp;
  }

  async createOfferSdp() {
    const pc = this.open();
    if (!this.local) {
      pc.addTransceiver("video", { direction: "recvonly" });
      pc.addTransceiver("audio", { direction: "recvonly" });
    }
    return this.describe(pc, await pc.createOffer());
  }

  async acceptAnswerSdp(sdp: string) {
    if (!this.peer || !sdp.trim()) throw Error("Offer を作成し、Answer を入力してください。");
    await this.peer.setRemoteDescription({ type: "answer", sdp: pastedSdp(sdp) });
  }

  async acceptOfferAndCreateAnswer(sdp: string) {
    if (!sdp.trim()) throw Error("Offer を入力してください。");
    const pc = this.open();
    await pc.setRemoteDescription({ type: "offer", sdp: pastedSdp(sdp) });
    return this.describe(pc, await pc.createAnswer());
  }

  disconnect() {
    if (this.closed) return;
    this.closed = true;
    this.cancelGather?.();
    const pc = this.peer;
    if (pc) pc.ontrack = pc.onconnectionstatechange = null;
    const tracks = new Set([...(this.local?.getTracks() ?? []), ...(this.remote?.getTracks() ?? [])]);
    for (const endpoint of [...(pc?.getSenders?.() ?? []), ...(pc?.getReceivers?.() ?? [])]) {
      if (endpoint.track) tracks.add(endpoint.track);
    }
    tracks.forEach((track) => track.stop());
    pc?.close();
    this.peer = undefined;
    this.local = undefined;
    this.remote = null;
  }
}

// A packaged webview origin cannot be opened by another device.
const pageKey = "flat-stream.guestPage";
function publishedPage() {
  try { return globalThis.localStorage?.getItem(pageKey); }
  catch { return null; }
}
export function defaultInvite(room: string, name: string, desktop: boolean, existing = "") {
  const page = existing || publishedPage() || (desktop ? "" : globalThis.location?.href);
  if (!page) return "";
  try { return buildGuestInviteUrl(room, name, page); }
  catch { return ""; }
}

export function rememberGuestPage(url: string) {
  const page = new URL(url);
  try { localStorage.setItem(pageKey, page.origin + page.pathname); }
  catch { /* The generated URL remains available on this layer. */ }
}

export const GUEST_AUDIO_CHUNK_FRAMES = 2048;
export const GUEST_AUDIO_MAX_QUEUE = 8;
export const SIGNAL_POLL_MS = 1000;
export const SIGNAL_JOIN_TIMEOUT_MS = 60_000;

export function buildSignalInviteUrl(roomId: string, guestName: string, baseUrl: string, signalUrl: string, token: string) {
  return buildGuestInviteUrl(roomId, guestName, baseUrl) + "#signal=" + encodeURIComponent(signalUrl) + "&token=" + token;
}

export function parseSignalParams(hash: string) {
  const params = new URLSearchParams(hash.replace(/^#/, ""));
  const signals = params.getAll("signal");
  const tokens = params.getAll("token");
  const signalUrl = signals[0];
  const token = tokens[0];
  if (signals.length !== 1 || tokens.length !== 1 || !signalUrl || !token || !/^[A-Za-z0-9_-]{43}$/.test(token)) return null;
  if (!/^https?:\/\//i.test(signalUrl) || /[?#@\\\s]/.test(signalUrl)) return null;
  try {
    const url = new URL(signalUrl);
    if (url.protocol === "http:" && !["localhost", "[::1]", "127.0.0.1"].includes(url.hostname)) return null;
    return { signalUrl, token };
  } catch { return null; }
}

export async function fetchSignal(signalUrl: string, roomId: string, token: string, kind: "offer" | "answer",
  sdp?: string): Promise<string | null> {
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), 5000);
  let failure = "signal:network";
  try {
    const headers = new Headers({ "X-Room-Token": token });
    if (sdp !== undefined) headers.set("Content-Type", "application/json");
    const response = await fetch(signalUrl.replace(/\/+$/, "") + "/signal/" + roomId + "/" + kind, {
      headers, method: sdp === undefined ? "GET" : "POST", body: sdp === undefined ? undefined : JSON.stringify({ sdp }),
      signal: controller.signal, cache: "no-store", credentials: "omit", redirect: "error", referrerPolicy: "no-referrer",
    });
    if (response.status === 204) return null;
    if (response.status === 200) {
      if (sdp !== undefined) return null;
      const body = await response.json();
      if (typeof body?.sdp === "string") return body.sdp;
    } else failure = "signal:" + response.status;
  } catch { /* Never propagate response text or transport diagnostics. */ }
  finally { clearTimeout(timer); }
  throw Error(failure);
}

export function encodePcmF32(left: Float32Array, right?: Float32Array) {
  const bytes = new Uint8Array(left.length * (right ? 8 : 4));
  const view = new DataView(bytes.buffer);
  let offset = 0;
  for (let i = 0; i < left.length; i++) {
    view.setFloat32(offset, left[i]!, true);
    offset += 4;
    if (right) {
      view.setFloat32(offset, right[i]!, true);
      offset += 4;
    }
  }
  let binary = "";
  for (let i = 0; i < bytes.length; i += 8192) binary += String.fromCharCode(...bytes.subarray(i, i + 8192));
  return btoa(binary);
}

export function createGuestAudioBridge(stream: MediaStream,
  send: (pcmBase64: string, sampleRate: number, channels: number) => Promise<unknown>, onError?: () => void) {
  let ctx: AudioContext | undefined;
  let processor: ScriptProcessorNode | undefined;
  const nodes: AudioNode[] = [];
  const queue: [string, number, number][] = [];
  let stopped = false;
  let muted = false;
  let sending = false;
  function stop() {
    if (stopped) return;
    stopped = true;
    queue.length = 0;
    if (processor) processor.onaudioprocess = null;
    for (const node of nodes) {
      try { node.disconnect(); } catch { /* Partially constructed graph. */ }
    }
    try { void ctx?.close().catch(() => {}); } catch { /* Already closed. */ }
  }
  async function drain() {
    if (sending) return;
    sending = true;
    try {
      while (queue.length) await send(...queue.shift()!);
    } catch {
      if (!stopped) {
        stop();
        onError?.();
      }
    } finally { sending = false; }
  }
  try {
    const Context = globalThis.AudioContext ?? (globalThis as { webkitAudioContext?: typeof AudioContext }).webkitAudioContext;
    if (!Context || !stream.getAudioTracks().length) return null;
    try { ctx = new Context({ sampleRate: 48000 }); }
    catch { ctx = new Context(); }
    const rate = ctx.sampleRate;
    const source = ctx.createMediaStreamSource(stream);
    nodes.push(source);
    processor = ctx.createScriptProcessor(GUEST_AUDIO_CHUNK_FRAMES, 2, 2);
    nodes.push(processor);
    const gain = ctx.createGain();
    nodes.push(gain);
    gain.gain.value = 0;
    processor.onaudioprocess = ({ inputBuffer }) => {
      if (muted || stopped || !inputBuffer.numberOfChannels) return;
      const right = inputBuffer.numberOfChannels > 1 ? inputBuffer.getChannelData(1) : undefined;
      if (queue.length >= GUEST_AUDIO_MAX_QUEUE) queue.shift();
      queue.push([encodePcmF32(inputBuffer.getChannelData(0), right), rate, right ? 2 : 1]);
      void drain();
    };
    source.connect(processor);
    processor.connect(gain);
    gain.connect(ctx.destination);
    if (ctx.state === "suspended") void ctx.resume().catch(() => {});
    return { stop, setMuted(value: boolean) {
      muted = value;
      if (muted) queue.length = 0;
    } };
  } catch {
    stop();
    return null;
  }
}
