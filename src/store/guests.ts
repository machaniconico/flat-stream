import { create } from "zustand";
import { drawGuestVideo, GuestPeerSession, guestVideoAvailable, registerGuestVideo } from "../lib/webrtcGuest";
import type { LayerKind } from "../lib/types";
import { currentSlide, useStudio } from "./studio";

export type Guest = Extract<LayerKind, { kind: "guest" }>;
type Call = {
  peer: GuestPeerSession;
  status: string;
  offer?: string;
  answer?: string;
  error?: string;
  busy?: boolean;
  applied?: boolean;
  video?: HTMLVideoElement;
  stopUpload?: () => void;
};

const calls = create<{ rooms: Map<string, Call> }>(() => ({ rooms: new Map() }));
export const useGuestCall = (id: string) => calls((s) => s.rooms.get(id));
const current = (id: string) => calls.getState().rooms.get(id);

function update(id: string, call: Call | undefined) {
  const rooms = new Map(calls.getState().rooms);
  if (call) rooms.set(id, call);
  else rooms.delete(id);
  calls.setState({ rooms });
}

export function disconnectGuest(id: string) {
  const call = current(id);
  if (!call) return;
  update(id, undefined);
  detachVideo(id, call);
  call.peer.disconnect();
}

function detachVideo(id: string, call: Call) {
  call.stopUpload?.();
  registerGuestVideo(id, null);
  if (call.video) call.video.srcObject = null;
}

export function disconnectGuests() {
  for (const id of calls.getState().rooms.keys()) disconnectGuest(id);
}

// Keep only one frame in flight. Clear after any outstanding upload finishes.
function upload(id: string, video: HTMLVideoElement) {
  const send = useStudio.getState().api.setGuestFrame;
  if (!send) return;
  const canvas = document.createElement("canvas");
  canvas.width = 640;
  canvas.height = 360;
  const ctx = canvas.getContext("2d");
  let pending: Promise<void> | undefined;
  let waiting = false;
  const timer = setInterval(() => {
    if (pending) return;
    const available = guestVideoAvailable(video);
    if (!available && waiting) return;
    let jpeg: string | null = null;
    if (available) {
      if (!ctx || video.readyState < 2 || !video.videoWidth || !video.videoHeight) return;
      drawGuestVideo(ctx, video, 0, 0, canvas.width, canvas.height);
      jpeg = canvas.toDataURL("image/jpeg", 0.82).split(",")[1]!;
    }
    waiting = !available;
    pending = send(id, jpeg)
      .catch(() => {
        clearInterval(timer);
        useStudio.getState().notify("error", "ゲスト映像を出力できません。切断して再接続してください。");
      }).finally(() => { pending = undefined; });
  }, 66);
  return () => {
    clearInterval(timer);
    void Promise.resolve(pending).then(() => send(id, null)).catch(() => {});
  };
}

function guestSettings(id: string) {
  const state = useStudio.getState();
  const find = (layers: typeof state.project.slides[number]["layers"]) =>
    layers.map((l) => l.kind).find((k): k is Guest => k.kind === "guest" && k.room_id === id);
  return find(currentSlide(state)?.layers ?? []) ?? find(state.project.slides.flatMap((s) => s.layers));
}

function syncAudio(video: HTMLVideoElement, guest: Guest) {
  video.muted = !guest.audio_enabled || guest.muted;
  const stream = video.srcObject as MediaStream;
  for (const track of stream.getAudioTracks()) track.enabled = !video.muted;
}

// Selection changes unmount the inspector. The room survives until its last layer is removed.
useStudio.subscribe((state, prev) => {
  if (state.project.slides === prev.project.slides && state.currentSlideId === prev.currentSlideId) return;
  for (const [id, call] of calls.getState().rooms) {
    const guest = guestSettings(id);
    if (!guest) disconnectGuest(id);
    else if (call.video) syncAudio(call.video, guest);
  }
});

export async function startGuest(id: string) {
  disconnectGuest(id);
  const peer = new GuestPeerSession(undefined, () => {
    const call = current(id);
    if (call?.peer !== peer) return;
    const status = peer.getState();
    if (status === "failed" || status === "closed") {
      disconnectGuest(id);
      useStudio.getState().notify("error", "ゲスト接続が終了しました。Offer を再作成してください。");
      return;
    }
    const stream = peer.getRemoteStream();
    const guest = guestSettings(id);
    if (status === "connected" && stream && guest && !call.video) {
      const video = document.createElement("video");
      video.playsInline = true;
      video.srcObject = stream;
      syncAudio(video, guest);
      registerGuestVideo(id, video);
      update(id, { ...call, video, stopUpload: upload(id, video), status: "接続中" });
      void video.play().catch(() => {
        const next = current(id);
        if (next?.video === video) update(id, { ...next, error: "再生ボタンを押してください。" });
      });
    } else if (status === "disconnected") {
      detachVideo(id, call);
      update(id, { ...call, video: undefined, stopUpload: undefined, status: "再接続待ち" });
    } else if (status === "connected") {
      if (call.video && guest) syncAudio(call.video, guest);
      update(id, { ...call, status: "接続中" });
    }
  });
  update(id, { peer, busy: true, status: "Offer 作成中…" });
  try {
    const offer = await peer.createOfferSdp();
    if (current(id)?.peer === peer) update(id, { peer, offer, status: "Answer 待ち" });
  } catch (error) {
    peer.disconnect();
    if (current(id)?.peer === peer) update(id, { peer, status: "作成失敗", error: String(error) });
  }
}

export function editAnswer(id: string, answer: string) {
  const call = current(id);
  if (call) update(id, { ...call, answer, error: undefined });
}

export async function applyAnswer(id: string) {
  const call = current(id);
  if (!call?.answer || call.busy) return;
  update(id, { ...call, busy: true, status: "Answer 適用中…" });
  try {
    await call.peer.acceptAnswerSdp(call.answer);
    const next = current(id);
    if (next?.peer === call.peer) update(id, { ...next, busy: false, applied: true,
      status: call.peer.getState() === "connected" ? "接続中" : "接続を確認中…" });
  } catch {
    if (current(id)?.peer === call.peer) update(id, { ...call, error: "Answer の全文を確認して再適用してください。" });
  }
}
