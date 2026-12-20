import { create } from "zustand";
import {
  buildSignalInviteUrl, createGuestAudioBridge, defaultInvite, drawGuestVideo, GuestPeerSession,
  guestVideoAvailable, registerGuestVideo, SIGNAL_POLL_MS,
} from "../lib/webrtcGuest";
import type { GuestMixSettings, LayerKind } from "../lib/types";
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
  signal?: { token: string; signalUrl: string; inviteUrl: string; transport: "local" | "relay"; expiresAtMs: number; phase: string };
  stopSignal?: () => void;
  stopAudio?: () => void;
  muteAudio?: (muted: boolean) => void;
};

export const MAX_GUESTS = 4;
type Mix = Omit<GuestMixSettings, "muted">;
const defaultMix: Mix = { gainDb: 0, buses: { monitor: true, stream: true, record: true }, recordTracks: 1 };
export const DEFAULT_GUEST_MIX: GuestMixSettings = { ...defaultMix, muted: false };
const mixes = create<Map<string, Mix>>(() => new Map());
export const useGuestMix = (id: string) => mixes((map) => map.get(id) ?? defaultMix);

export function setGuestMix(id: string, patch: Partial<Mix>) {
  const map = new Map(mixes.getState());
  const mix = { ...(map.get(id) ?? defaultMix), ...patch };
  mix.gainDb = Number.isFinite(mix.gainDb) ? Math.max(-60, Math.min(12, mix.gainDb)) : 0;
  mix.recordTracks &= 63;
  mixes.setState(map.set(id, mix), true);
  const guest = guestSettings(id);
  if (guest) syncAudio(current(id), guest);
}

const calls = create<{ rooms: Map<string, Call> }>(() => ({ rooms: new Map() }));
export const useGuestCall = (id: string) => calls((s) => s.rooms.get(id));
const current = (id: string) => calls.getState().rooms.get(id);

function update(id: string, call: Call | undefined) {
  const rooms = new Map(calls.getState().rooms);
  if (call) rooms.set(id, call);
  else rooms.delete(id);
  calls.setState({ rooms });
}

// A delayed close must finish before the same id is allocated a new token.
const closing = new Map<string, Promise<void>>();
function closeRoom(id: string) {
  const request = useStudio.getState().api.closeSignalRoom?.(id);
  if (!request) return;
  const pending = request.then(() => {}, () => {}).finally(() => {
    if (closing.get(id) === pending) closing.delete(id);
  });
  closing.set(id, pending);
}

export function disconnectGuest(id: string) {
  const call = current(id);
  if (!call) return;
  update(id, undefined);
  call.stopSignal?.();
  if (call.signal) closeRoom(id);
  detachVideo(id, call);
  call.peer.disconnect();
}

function detachVideo(id: string, call: Call) {
  call.stopUpload?.();
  call.stopAudio?.();
  void useStudio.getState().api.stopGuestAudio?.(id).catch(() => {});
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

function syncAudio(call: Call | undefined, guest: Guest) {
  const id = guest.room_id;
  const mix = mixes.getState().get(id) ?? defaultMix;
  const muted = !guest.audio_enabled || guest.muted;
  if (call?.video) {
    call.video.muted = muted || !mix.buses.monitor;
    const stream = call.video.srcObject as MediaStream;
    for (const track of stream.getAudioTracks()) track.enabled = !muted;
    call.muteAudio?.(muted);
  }
  void useStudio.getState().api.setGuestAudioMix?.(id, { ...mix, muted }).catch(() => {});
}

// Selection changes unmount the inspector. The room survives until its last layer is removed.
useStudio.subscribe((state, prev) => {
  if (state.project.slides === prev.project.slides && state.currentSlideId === prev.currentSlideId) return;
  const map = new Map(mixes.getState());
  for (const id of map.keys()) if (!guestSettings(id)) map.delete(id);
  if (map.size !== mixes.getState().size) mixes.setState(map, true);
  for (const [id, call] of calls.getState().rooms) {
    const guest = guestSettings(id);
    if (!guest) disconnectGuest(id);
    else if (call.video) syncAudio(call, guest);
  }
});

function beginCall(id: string) {
  if (!current(id) && calls.getState().rooms.size >= MAX_GUESTS) {
    useStudio.getState().notify("error", "同時接続は 4 人までです。");
    return;
  }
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
      const push = useStudio.getState().api.pushGuestAudioPcm;
      let pending: Promise<unknown> | undefined;
      const bridge = push && createGuestAudioBridge(stream, (...args) => {
        pending = push(id, ...args).finally(() => { pending = undefined; });
        return pending;
      }, () =>
        useStudio.getState().notify("error", "ゲスト音声をミキサーへ送れません。切断して再接続してください。"));
      const stopAudio = () => {
        bridge?.stop();
        // An in-flight push can register a source again after stopGuestAudio.
        if (pending) void pending.then(() => {
          if (!current(id)?.video) void useStudio.getState().api.stopGuestAudio?.(id).catch(() => {});
        }, () => {});
      };
      const connected = { ...call, video, stopAudio, muteAudio: bridge?.setMuted };
      syncAudio(connected, guest);
      registerGuestVideo(id, video);
      update(id, { ...connected, stopUpload: upload(id, video), status: "接続中" });
      void video.play().catch(() => {
        const next = current(id);
        if (next?.video === video) update(id, { ...next, error: "再生ボタンを押してください。" });
      });
    } else if (status === "disconnected") {
      detachVideo(id, call);
      update(id, { ...call, video: undefined, stopUpload: undefined, stopAudio: undefined, muteAudio: undefined, status: "再接続待ち" });
    } else if (status === "connected") {
      if (call.video && guest) syncAudio(call, guest);
      update(id, { ...call, status: "接続中" });
    }
  });
  return peer;
}

export async function startGuest(id: string) {
  const peer = beginCall(id);
  if (!peer) return;
  await createOffer(id, peer);
}

async function createOffer(id: string, peer: GuestPeerSession) {
  update(id, { ...current(id), peer, busy: true, status: "Offer 作成中…" });
  try {
    const offer = await peer.createOfferSdp();
    if (current(id)?.peer === peer) update(id, { ...current(id), peer, offer, busy: false, status: "Answer 待ち" });
  } catch {
    peer.disconnect();
    if (current(id)?.peer === peer) update(id, { ...current(id), peer, busy: false, status: "作成失敗",
      error: "Offer を作成できません。WebRTC 対応環境で再試行してください。" });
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
    call.stopSignal?.();
    if (next?.peer === call.peer) update(id, { ...next, busy: false, applied: true,
      status: call.peer.getState() === "connected" ? "接続中" : "接続を確認中…" });
  } catch {
    if (current(id)?.peer === call.peer) update(id, { ...call, error: "Answer の全文を確認して再適用してください。" });
  }
}

// Share an in-flight loopback start when several invitations are created together.
let starting: Promise<void> | undefined;
async function ensureLocalServer() {
  const api = useStudio.getState().api;
  if (!(await api.getSignalingStatus?.())?.running) await api.startSignaling!(0, false);
}

export async function startSignalRoom(id: string, relayUrl?: string) {
  const api = useStudio.getState().api;
  const peer = beginCall(id);
  if (!peer) return;
  if (!api.createSignalRoom) {
    update(id, { peer, status: "作成失敗", error: "自動シグナリングはデスクトップ版で利用できます。" });
    return;
  }
  const guest = guestSettings(id);
  const name = guest?.guest_name ?? "";
  const desktop = api.backend === "tauri";
  let base = defaultInvite(id, name, desktop, guest?.invite_url);
  if (!base && typeof window !== "undefined") {
    base = defaultInvite(id, name, desktop, window.location.href);
  }
  if (!base || new URL(base).hostname === "tauri.localhost") {
    update(id, { peer, status: "作成失敗", error: "ゲスト参加ページの URL を設定してから再試行してください。" });
    return;
  }
  update(id, { peer, busy: true, status: "ルーム作成中…" });
  const active = () => current(id)?.peer === peer;
  try {
    if (!relayUrl) {
      starting ??= ensureLocalServer().finally(() => { starting = undefined; });
      await starting;
    }
    if (closing.has(id)) await closing.get(id);
    if (!active()) return;
    const room = await api.createSignalRoom(id, relayUrl ?? null);
    if (!active()) {
      if (!current(id)) closeRoom(id);
      return;
    }
    const signal = { token: room.roomToken, signalUrl: room.signalUrl, transport: room.transport,
      expiresAtMs: room.expiresAtMs, phase: "作成中", inviteUrl: "" };
    update(id, { ...current(id)!, signal });
    const inviteUrl = buildSignalInviteUrl(id, name, base, room.signalUrl, room.roomToken);
    await createOffer(id, peer);
    if (!active()) return;
    const offer = current(id)?.offer;
    if (!offer) {
      closeRoom(id);
      update(id, { ...current(id)!, signal: undefined });
      return;
    }
    update(id, { ...current(id)!, busy: true, status: "Offer 公開中…" });
    await api.publishSignalOffer!(id, offer);
    if (!active()) return;
    let cancelled = false;
    let timer: ReturnType<typeof setTimeout>;
    function stopSignal() {
      cancelled = true;
      clearTimeout(timer);
    }
    async function poll() {
      if (cancelled || !active()) return;
      try {
        const answer = await api.pollSignalAnswer!(id);
        if (cancelled || !active()) return;
        if (answer === null) timer = setTimeout(poll, SIGNAL_POLL_MS);
        else {
          stopSignal();
          editAnswer(id, answer);
          await applyAnswer(id);
        }
      } catch {
        if (!cancelled && active()) update(id, { ...current(id)!, status: "接続待機終了",
          error: "ルームの有効期限が切れました。再作成してください。" });
      }
    }
    timer = setTimeout(poll, SIGNAL_POLL_MS);
    update(id, { ...current(id)!, busy: false, status: "Answer 待ち",
      signal: { ...signal, inviteUrl, phase: "Answer 待ち" }, stopSignal });
  } catch {
    if (!active()) return;
    if (current(id)?.signal) closeRoom(id);
    update(id, { ...current(id)!, signal: undefined, busy: false, status: "作成失敗",
      error: "ルームを作成できません。参加ページとリレー URL を確認してください。" });
  }
}
