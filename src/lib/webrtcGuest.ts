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
