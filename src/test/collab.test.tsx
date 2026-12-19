import { disconnectGuest, startGuest } from "../store/guests";
import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import App from "../App";
import { createBrowserApi } from "../lib/browserEngine";
import { composeProgram } from "../lib/compositor";
import { parseProject, serializeProject } from "../lib/projectJson";
import {
  buildGuestInviteUrl, createRoomId, getGuestVideo, GuestPeerSession, parseGuestJoinParams, registerGuestVideo,
} from "../lib/webrtcGuest";
import { currentSlide, resetStudio, useStudio } from "../store/studio";
import fixture from "./fixtures/rust-core.json";

const state = useStudio.getState;
const button = (name: string) => screen.getByRole("button", { name });
const field = (name: string) => screen.getByRole("textbox", { name });
const parse = (data: object) => parseProject(JSON.stringify({
  slides: [{ id: "s", name: "S", layers: [{ id: "g", name: "G",
    kind: { kind: "guest", room_id: "room1", guest_name: "Bob", ...data } }] }],
}));

afterEach(() => {
  vi.unstubAllGlobals();
  history.replaceState(null, "", "/");
  registerGuestVideo("room1", null);
});

it("round trips Rust defaults, preserves old presets and bounds guest data by code point", () => {
  for (const preset of Object.values(fixture.presets)) {
    expect(JSON.parse(serializeProject(parseProject(JSON.stringify(preset))))).toEqual(preset);
  }
  const project = parse({ room_id: "あ///", guest_name: "\u0085\n" + "😀".repeat(82), invite_url: "java\tscript:alert(1)" });
  expect(project.slides[0]!.layers[0]!.kind).toEqual({
    kind: "guest", room_id: "room", guest_name: "😀".repeat(80), invite_url: "", audio_enabled: true, muted: false,
  });
  expect(parseProject(serializeProject(project))).toEqual(project);
  expect(parse({ room_id: "a-_!".repeat(32), invite_url: "https://a\tb", muted: true, audio_enabled: false })
    .slides[0]!.layers[0]!.kind).toMatchObject({
      room_id: "a-_".repeat(21) + "a", invite_url: "https://ab", muted: true, audio_enabled: false,
    });
  expect(() => parse({ muted: 1 })).toThrow();
});

it("generates distinct rooms and encodes names without leaking the host query or fragment", () => {
  const id = createRoomId();
  expect(id).toMatch(/^room-[a-z0-9]+$/);
  expect(id).not.toBe(createRoomId());
  const url = new URL(buildGuestInviteUrl(id, "A+ B&猫\n", "https://demo.test/app?token=x#secret"));
  expect(url.pathname).toBe("/app");
  expect(url.hash).toBe("");
  expect([...url.searchParams.keys()]).toEqual(["guest", "name"]);
  expect(parseGuestJoinParams(url.search)).toEqual({ roomId: id, guestName: "A+ B&猫" });
  expect(parseGuestJoinParams("guest=" + "_".repeat(64))).toEqual({ roomId: "_".repeat(64), guestName: "" });
  for (const search of ["", "guest=", "guest=x/y", "guest=one&guest=two", "guest=" + "a".repeat(65)]) {
    expect(parseGuestJoinParams(search)).toBeNull();
  }
  for (const base of ["javascript:alert(1)", "data:text/html,x", "file:///tmp", "https://a:b@example.org", "https://"]) {
    expect(() => buildGuestInviteUrl(id, "", base)).toThrow();
  }
  expect(() => buildGuestInviteUrl("", "X", "https://demo.test")).toThrow();
});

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
  setRemoteDescription = vi.fn(async ({ sdp }: RTCSessionDescriptionInit) => {
    if (sdp === "bad") throw Error("Invalid SDP");
  });
  close = vi.fn();
}

it("negotiates manual Offer/Answer and stops local and remote tracks once", async () => {
  vi.stubGlobal("RTCPeerConnection", Peer);
  const host = new GuestPeerSession();
  const local = media();
  const remote = media();
  const guest = new GuestPeerSession(local.stream);
  const offer = await host.createOfferSdp();
  const receiver = Peer.last;
  expect(receiver.addTransceiver).toHaveBeenCalledTimes(2);
  const answer = await guest.acceptOfferAndCreateAnswer(offer);
  expect(Peer.last.addTrack).toHaveBeenCalledTimes(2);
  expect(Peer.last.setRemoteDescription).toHaveBeenCalledWith({ type: "offer", sdp: "offer" });
  await host.acceptAnswerSdp(answer);
  expect(receiver.setRemoteDescription).toHaveBeenCalledWith({ type: "answer", sdp: "answer" });
  receiver.ontrack!({ streams: [remote.stream], track: remote.video });
  expect(host.getRemoteStream()).toBe(remote.stream);
  host.disconnect();
  guest.disconnect();
  host.disconnect();
  for (const track of [local.audio, local.video, remote.audio, remote.video]) expect(track.stop).toHaveBeenCalledOnce();
  expect(host.getState()).toBe("closed");
  expect(host.getRemoteStream()).toBeNull();
  expect(receiver.close).toHaveBeenCalledOnce();
  expect(Peer.last.close).toHaveBeenCalledOnce();
});

it("trims pasted Offer and Answer before restoring SDP line endings", async () => {
  vi.stubGlobal("RTCPeerConnection", Peer);
  const host = new GuestPeerSession();
  await host.createOfferSdp();
  const pasted = "  \r\n\n   v=0\ns=test\r\n  \t";
  await host.acceptAnswerSdp(pasted);
  expect(Peer.last.setRemoteDescription).toHaveBeenCalledWith({ type: "answer", sdp: "v=0\r\ns=test\r\n" });
  const guest = new GuestPeerSession();
  await guest.acceptOfferAndCreateAnswer(pasted);
  expect(Peer.last.setRemoteDescription).toHaveBeenCalledWith({ type: "offer", sdp: "v=0\r\ns=test\r\n" });
  host.disconnect();
  guest.disconnect();
});

it("reports missing WebRTC and permits cleanup", async () => {
  vi.stubGlobal("RTCPeerConnection", undefined);
  const peer = new GuestPeerSession();
  await expect(peer.createOfferSdp()).rejects.toThrow("RTCPeerConnection");
  await expect(peer.acceptOfferAndCreateAnswer("offer")).rejects.toThrow("RTCPeerConnection");
  peer.disconnect();
});

it("renders a waiting card until a video is ready", () => {
  const project = parse({});
  const ctx = { save: vi.fn(), restore: vi.fn(), beginPath: vi.fn(), roundRect: vi.fn(), clip: vi.fn(),
    fillText: vi.fn(), fillRect: vi.fn(), drawImage: vi.fn(), measureText: () => ({ width: 30 }) };
  const draw = () => composeProgram(ctx as unknown as CanvasRenderingContext2D, {
    project, slide: project.slides[0]!, time: 0, vertical: false, subtitle: { state: "slide" }, subtitleEnabled: false,
  });
  draw();
  expect(ctx.fillText.mock.calls.map(([text]) => text)).toEqual(["GUEST / room1", "Bob", "接続待機中"]);
  const video = document.createElement("video");
  Object.defineProperties(video, { readyState: { value: 2 }, videoWidth: { value: 360 }, videoHeight: { value: 640 } });
  registerGuestVideo("room1", video);
  draw();
  expect(ctx.drawImage.mock.calls[0]![0]).toBe(video);
  const remote = media();
  video.srcObject = remote.stream;
  remote.video.muted = true;
  draw();
  expect(ctx.drawImage).toHaveBeenCalledOnce();
  expect(ctx.fillText.mock.calls.at(-1)?.[0]).toBe("接続待機中");
  remote.video.muted = false;
  draw();
  expect(ctx.drawImage).toHaveBeenCalledTimes(2);
});

it("invites, recovers from invalid answers, keeps the peer across tabs and releases it on deletion", async () => {
  vi.stubGlobal("RTCPeerConnection", Peer);
  vi.spyOn(HTMLMediaElement.prototype, "play").mockResolvedValue();
  const writeText = vi.fn().mockResolvedValue(undefined);
  Object.defineProperty(navigator, "clipboard", { configurable: true, value: { writeText } });
  await resetStudio(createBrowserApi());
  render(<App />);
  fireEvent.click(button("ゲスト"));
  fireEvent.change(field("ゲスト名"), { target: { value: "Alice" } });
  const room = (field("ルーム ID") as HTMLInputElement).value;
  fireEvent.click(button("招待 URL をコピー"));
  await screen.findByText("招待 URL をコピーしました。");
  expect(writeText).toHaveBeenCalledWith(buildGuestInviteUrl(room, "Alice"));
  fireEvent.click(button("Offer 作成"));
  await screen.findByText("Answer 待ち");
  const cockpit = () => fireEvent.click(screen.getByRole("tab", { name: "コックピット" }));
  cockpit();
  fireEvent.click(screen.getByRole("tab", { name: "インスペクタ" }));
  expect(field("Offer")).toHaveValue("offer");
  const apply = (value: string) => {
    fireEvent.change(field("Answer を貼り付け"), { target: { value } });
    fireEvent.click(button("Answer を適用"));
  };
  apply("bad");
  await screen.findByText(/Answer の全文/);
  expect(field("Answer を貼り付け")).toHaveValue("bad");
  apply("answer");
  await screen.findByText("接続を確認中…");
  const remote = media();
  act(() => {
    Peer.last.ontrack!({ streams: [remote.stream], track: remote.video });
    Peer.last.connectionState = "connected";
    Peer.last.onconnectionstatechange!();
  });
  expect(getGuestVideo(room)?.srcObject).toBe(remote.stream);
  cockpit();
  fireEvent.click(button("Alice のミュート"));
  expect(remote.audio.enabled).toBe(false);
  expect(getGuestVideo(room)?.muted).toBe(true);
  fireEvent.click(button("Alice のレイヤーを削除して切断"));
  await waitFor(() => expect(Peer.last.close).toHaveBeenCalledOnce());
  expect(getGuestVideo(room)).toBeUndefined();
  expect(currentSlide(state())!.layers.some((l) => l.kind.kind === "guest")).toBe(false);
  fireEvent.click(button("ゲストを招待"));
  const next = new URL((field("招待 URL") as HTMLTextAreaElement).value);
  expect(next.searchParams.get("guest")).toMatch(/^room-/);
  expect(next.searchParams.get("guest")).not.toBe(room);
});

it("only requests media after the invited user chooses to answer, and releases it on disconnect", async () => {
  vi.stubGlobal("RTCPeerConnection", Peer);
  const local = media();
  const getUserMedia = vi.fn().mockResolvedValue(local.stream);
  Object.defineProperty(navigator, "mediaDevices", { configurable: true, value: { getUserMedia } });
  history.replaceState(null, "", "/?guest=test&name=Alice");
  render(<App />);
  expect(getUserMedia).not.toHaveBeenCalled();
  fireEvent.change(field("Offer を貼り付け"), { target: { value: "offer" } });
  fireEvent.click(button("カメラとマイクを有効にして Answer 作成"));
  expect(await screen.findByLabelText("Answer")).toHaveValue("answer");
  fireEvent.click(button("切断"));
  expect(local.video.stop).toHaveBeenCalledOnce();
  expect(local.audio.stop).toHaveBeenCalledOnce();
});

it("waits for gathered ICE candidates and cancels a pending exchange", async () => {
  class Gathering extends Peer {
    iceGatheringState = "gathering";
    onicegatheringstatechange?: () => void;
  }
  vi.stubGlobal("RTCPeerConnection", Gathering);
  const host = new GuestPeerSession();
  const offer = host.createOfferSdp();
  const pc = Peer.last as Gathering;
  await waitFor(() => expect(pc.onicegatheringstatechange).toBeTypeOf("function"));
  pc.localDescription = { type: "offer", sdp: "with-candidates" };
  pc.iceGatheringState = "complete";
  pc.onicegatheringstatechange!();
  expect(await offer).toBe("with-candidates");
  host.disconnect();
  const next = new GuestPeerSession();
  const pending = next.createOfferSdp();
  await waitFor(() => expect((Peer.last as Gathering).onicegatheringstatechange).toBeTypeOf("function"));
  next.disconnect();
  await expect(pending).rejects.toThrow("切断");
  expect(Peer.last.close).toHaveBeenCalledOnce();
});

it("stops late media after cancelling the browser permission prompt", async () => {
  vi.stubGlobal("RTCPeerConnection", Peer);
  const local = media();
  let grant!: (stream: MediaStream) => void;
  const getUserMedia = () => new Promise<MediaStream>((resolve) => { grant = resolve; });
  Object.defineProperty(navigator, "mediaDevices", { configurable: true, value: { getUserMedia } });
  history.replaceState(null, "", "/?guest=cancel");
  render(<App />);
  fireEvent.change(field("Offer を貼り付け"), { target: { value: "offer" } });
  fireEvent.click(button("カメラとマイクを有効にして Answer 作成"));
  fireEvent.click(button("切断"));
  await act(async () => grant(local.stream));
  expect(local.video.stop).toHaveBeenCalledOnce();
  expect(local.audio.stop).toHaveBeenCalledOnce();
  expect(screen.queryByLabelText("Answer")).not.toBeInTheDocument();
});

it("rejects unsafe published pages, remembers a valid page and selects text on copy failure", async () => {
  localStorage.clear();
  Object.defineProperty(navigator, "clipboard", { configurable: true, value: undefined });
  await resetStudio({ ...createBrowserApi(), backend: "tauri" });
  render(<App />);
  fireEvent.click(button("ゲスト"));
  const page = field("相手が開ける Flat Stream の公開 URL");
  fireEvent.change(page, { target: { value: "javascript:alert(1)" } });
  fireEvent.click(button("招待 URL を生成"));
  expect(page).toHaveAttribute("aria-invalid", "true");
  expect(screen.queryByLabelText("招待 URL")).not.toBeInTheDocument();
  fireEvent.change(page, { target: { value: "https://live.example/app?token=x" } });
  fireEvent.click(button("招待 URL を生成"));
  const link = field("招待 URL") as HTMLTextAreaElement;
  expect(link.value).toMatch(/^https:\/\/live\.example\/app\?guest=/);
  fireEvent.click(button("招待 URL をコピー"));
  await screen.findByText(/手動でコピー/);
  expect(link).toHaveFocus();
  expect(link.selectionEnd - link.selectionStart).toBe(link.value.length);
  const first = link.value;
  fireEvent.click(button("ゲスト"));
  const next = (field("招待 URL") as HTMLTextAreaElement).value;
  expect(next).toMatch(/^https:\/\/live\.example\/app\?guest=/);
  expect(next).not.toBe(first);
  localStorage.clear();
});

it("letterboxes phone frames and clears native output once per interruption", async () => {
  vi.stubGlobal("RTCPeerConnection", Peer);
  const setGuestFrame = vi.fn(async (_room: string, _jpeg: string | null) => {});
  await resetStudio({ ...createBrowserApi(), setGuestFrame });
  await state().addLayer("guest");
  const guest = currentSlide(state())!.layers.find((layer) => layer.kind.kind === "guest")!.kind;
  if (guest.kind !== "guest") throw Error("missing guest");
  const room = guest.room_id;
  const remote = media();
  const ctx = { drawImage: vi.fn(), fillRect: vi.fn() };
  vi.spyOn(HTMLMediaElement.prototype, "play").mockResolvedValue();
  vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue(ctx as unknown as CanvasRenderingContext2D);
  vi.spyOn(HTMLCanvasElement.prototype, "toDataURL").mockReturnValue("data:image/jpeg;base64,frame");
  vi.useFakeTimers();
  try {
    await startGuest(room);
    Peer.last.connectionState = "connected";
    Peer.last.ontrack!({ streams: [remote.stream], track: remote.video });
    const video = getGuestVideo(room)!;
    Object.defineProperties(video, { readyState: { value: 2 }, videoWidth: { value: 360 }, videoHeight: { value: 640 } });
    await vi.advanceTimersByTimeAsync(66);
    expect(ctx.fillRect).toHaveBeenCalledWith(0, 0, 640, 360);
    expect(ctx.drawImage).toHaveBeenCalledWith(video, 218.75, 0, 202.5, 360);
    remote.video.muted = true;
    await vi.advanceTimersByTimeAsync(198);
    remote.video.muted = false;
    await vi.advanceTimersByTimeAsync(66);
    remote.video.readyState = "ended";
    await vi.advanceTimersByTimeAsync(198);
    expect(setGuestFrame.mock.calls).toEqual([[room, "frame"], [room, null], [room, "frame"], [room, null]]);
    expect(ctx.drawImage).toHaveBeenCalledTimes(2);
  } finally {
    disconnectGuest(room);
    vi.useRealTimers();
    vi.restoreAllMocks();
  }
});
