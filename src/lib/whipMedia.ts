import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

export interface WhipPeerConfig {
  width: number; height: number; fps: number; videoCodec: "h264" | "av1";
  videoBitrateKbps: number; audioBitrateKbps: number; sampleRate: number; audioChannels: 2;
}
export interface WhipPeerIceServer { urls: string; username?: string; credential?: string }
export type WhipMediaControl = { id: string } & (
  | { kind: "open"; config: WhipPeerConfig; iceServers: WhipPeerIceServer[] }
  | { kind: "answer"; sdp: string; iceServers: WhipPeerIceServer[] }
  | { kind: "stop" }
);
export interface WhipPeerStats {
  videoFramesSent: number; audioBlocksSent: number; videoBytesSent: number;
  audioBytesSent: number; encodeDroppedFrames: number; transportDroppedFrames: number;
  freshRemoteReport?: boolean;
  rttMs?: number; packetLossPct?: number; // include only for a fresh remote report
}
export type WhipMediaReport = { id: string } & (
  | { kind: "offer"; sdp: string }
  | { kind: "connected" }
  | { kind: "sample"; stats: WhipPeerStats }
  | { kind: "failed"; code: "unsupported_codec" | "invalid_answer" | "media_failed" }
  | { kind: "stopped" }
);

type Open = Extract<WhipMediaControl, {kind: "open"}>;
type Failure = Extract<WhipMediaReport, {kind: "failed"}>["code"];

function codecs(kind: string, codec: string) {
  return RTCRtpSender.getCapabilities(kind)?.codecs.filter(c =>
    c.mimeType.toLowerCase() === kind + "/" + codec) ?? [];
}

function checkedSdp(raw: string, config: WhipPeerConfig, streamId?: string) {
  const [header, ...sections] = raw.split(/^m=/m);
  const mids = header?.match(/^a=group:BUNDLE (.+)$/m)?.[1]?.trim().split(/\s+/);
  if (sections.length !== 2 || mids?.length !== 2) throw new Error();
  const kinds = new Set<string>();
  const seen = new Set<string>();
  const result = sections.map(section => {
    const [kind, port, , ...payloads] = section.split(/\r?\n/)[0]!.split(" ");
    const mid = section.match(/^a=mid:(\S+)/m)?.[1];
    if (!kind || !["audio", "video"].includes(kind) || !Number(port) || !mid || !mids.includes(mid)
      || !/^a=rtcp-mux$/m.test(section) || !(streamId ? /^a=sendonly$/m : /^a=recvonly$/m).test(section)) throw new Error();
    kinds.add(kind);
    seen.add(mid);
    const codec = kind === "video" ? config.videoCodec : "opus";
    if (!payloads.some(pt => /^\d+$/.test(pt) && new RegExp("^a=rtpmap:" + pt + " " + codec + "/", "im").test(section))) throw new Error();
    if (streamId && section.match(/^a=msid:(\S+)/m)?.[1] !== streamId) throw new Error();
    return streamId && !/^a=rtcp-mux-only$/m.test(section)
      ? section.replace(/^a=rtcp-mux$/m, "a=rtcp-mux\r\na=rtcp-mux-only") : section;
  });
  if (kinds.size !== 2 || seen.size !== 2) throw new Error();
  return [header, ...result].join("m=");
}

function makePeer(open: Open, audio: AudioContext, send: (report: WhipMediaReport) => void) {
  const { id, config, iceServers } = open;
  const pc = new RTCPeerConnection({ bundlePolicy: "max-bundle", rtcpMuxPolicy: "require", iceServers });
  const canvas = document.createElement("canvas");
  canvas.width = config.width;
  canvas.height = config.height;
  const ctx = canvas.getContext("2d")!;
  const video = canvas.captureStream(0).getVideoTracks()[0] as CanvasCaptureMediaStreamTrack;
  const sink = audio.createMediaStreamDestination();
  const sound = sink.stream.getAudioTracks()[0]!;
  const stream = new MediaStream([video, sound]);
  const sources = new Set<AudioBufferSourceNode>();
  const timers = new Set<number>();
  let closed = false, pulling = false, sampling = false, live = false, answered = false, offered = false;
  let nextAudio = 0, audioBlocksSent = 0, lastReport = -1, remoteId = "";
  let disconnect: number | undefined;
  let videoSender: RTCRtpSender, audioSender: RTCRtpSender;
  function close() {
    if (closed) return;
    closed = true;
    timers.forEach(t => window.clearInterval(t));
    window.clearTimeout(disconnect);
    pc.onconnectionstatechange = null;
    pc.onicegatheringstatechange = null;
    sources.forEach(s => { s.stop(); s.disconnect(); });
    sink.disconnect();
    stream.getTracks().forEach(t => t.stop());
    pc.close();
  }
  function fail(code: Failure) {
    if (closed) return;
    close();
    send({ id, kind: "failed", code });
  }
  function schedule(data: DataView, offset: number, frames: number) {
    const start = Math.max(audio.currentTime, nextAudio);
    const count = Math.min(frames, Math.floor((audio.currentTime + 0.1 - start) * config.sampleRate));
    if (count <= 0) return;
    const buffer = audio.createBuffer(2, count, config.sampleRate);
    for (let channel = 0; channel < 2; channel++) {
      const samples = buffer.getChannelData(channel);
      for (let i = 0; i < count; i++) samples[i] = data.getFloat32(offset + (2 * i + channel) * 4, true);
    }
    const node = audio.createBufferSource();
    node.buffer = buffer;
    node.connect(sink);
    node.onended = () => { sources.delete(node); node.disconnect(); };
    sources.add(node);
    node.start(start);
    nextAudio = start + buffer.duration;
    audioBlocksSent++;
  }
  async function pull() {
    if (pulling || closed) return;
    pulling = true;
    try {
      const bytes = await invoke<ArrayBuffer>("whip_media_pull", { id });
      if (closed || !bytes.byteLength) return;
      const view = new DataView(bytes);
      const rgba = view.getUint32(0, true), count = view.getUint32(4, true);
      if (rgba !== config.width * config.height * 4 || count % 2 || 8 + rgba + count * 4 !== bytes.byteLength) throw new Error();
      ctx.putImageData(new ImageData(new Uint8ClampedArray(bytes, 8, rgba), config.width, config.height), 0, 0);
      video.requestFrame();
      schedule(view, 8 + rgba, count / 2);
    } catch { fail("media_failed"); }
    finally { pulling = false; }
  }
  async function sample() {
    if (sampling || closed) return;
    sampling = true;
    try {
      const [videos, sounds] = await Promise.all([videoSender.getStats(), audioSender.getStats()]);
      if (closed) return;
      const outbound = (reports: RTCStatsReport, kind: string) => [...reports.values()].find(r =>
        r.type === "outbound-rtp" && (r.kind ?? r.mediaType) === kind && !/\/(?:rtx|red|ulpfec|flexfec)/i.test(reports.get(r.codecId)?.mimeType ?? ""));
      const v = outbound(videos, "video"), a = outbound(sounds, "audio");
      if (!v) return;
      const stats: WhipPeerStats = { videoFramesSent: v.framesSent ?? 0, videoBytesSent: v.bytesSent ?? 0,
        audioBytesSent: a?.bytesSent ?? 0, audioBlocksSent, encodeDroppedFrames: 0, transportDroppedFrames: 0 };
      const remote = [...videos.values()].find(r => r.type === "remote-inbound-rtp" &&
        (r.kind ?? r.mediaType ?? "video") === "video" && (r.id === v.remoteId || r.localId === v.id));
      if (remote && (remote.id !== remoteId || remote.timestamp > lastReport)) {
        stats.freshRemoteReport = true;
        remoteId = remote.id;
        lastReport = remote.timestamp;
        if (Number.isFinite(remote.roundTripTime) && remote.roundTripTime >= 0) stats.rttMs = remote.roundTripTime * 1000;
        if (Number.isFinite(remote.fractionLost) && remote.fractionLost >= 0 && remote.fractionLost <= 1) stats.packetLossPct = remote.fractionLost * 100;
      }
      send({ id, kind: "sample", stats });
    } catch { fail("media_failed"); }
    finally { sampling = false; }
  }
  function changed() {
    if (closed) return;
    if (["failed", "closed"].includes(pc.connectionState)) return fail("media_failed");
    if (pc.connectionState === "disconnected") {
      disconnect ??= window.setTimeout(() => fail("media_failed"), 3000);
      return;
    }
    window.clearTimeout(disconnect);
    disconnect = undefined;
    if (pc.connectionState !== "connected" || !answered || live) return;
    live = true;
    send({ id, kind: "connected" });
    timers.add(window.setInterval(pull, 1000 / config.fps));
    timers.add(window.setInterval(sample, 1000));
  }
  pc.onconnectionstatechange = changed;
  async function start() {
    try {
      for (const track of [video, sound]) {
        const options = codecs(track.kind, track === video ? config.videoCodec : "opus");
        if (!options.length) return fail("unsupported_codec");
        const transceiver = pc.addTransceiver(track, { direction: "sendonly", streams: [stream] });
        transceiver.setCodecPreferences(options);
        const sender = transceiver.sender;
        const params = sender.getParameters();
        if (track === video) videoSender = sender;
        else audioSender = sender;
        params.encodings = [{ ...params.encodings[0], maxBitrate: 1000 * (track === video ? config.videoBitrateKbps : config.audioBitrateKbps),
          ...(track === video && { maxFramerate: config.fps }) }];
        await sender.setParameters(params);
        if (closed) return;
      }
      const offer = await pc.createOffer();
      if (closed) return;
      await pc.setLocalDescription({ type: "offer", sdp: checkedSdp(offer.sdp ?? "", config, stream.id) });
      function gathered() {
        if (closed || offered || pc.iceGatheringState !== "complete") return;
        try {
          const sdp = checkedSdp(pc.localDescription?.sdp ?? "", config, stream.id);
          offered = true;
          send({ id, kind: "offer", sdp });
        } catch { fail("media_failed"); }
      }
      pc.onicegatheringstatechange = gathered;
      gathered();
    } catch { fail("media_failed"); }
  }
  async function answer(sdp: string, extra: WhipPeerIceServer[]) {
    if (closed || !offered || answered) return;
    offered = false;
    try {
      if (extra.length) {
        const merged = new Map([...iceServers, ...extra].map(s => [JSON.stringify([s.urls, s.username, s.credential]), s]));
        pc.setConfiguration({ ...pc.getConfiguration(), iceServers: [...merged.values()] });
      }
      await pc.setRemoteDescription({ type: "answer", sdp: checkedSdp(sdp, config) });
      answered = true;
      changed();
    } catch { fail("invalid_answer"); }
  }
  return { close, start, answer };
}

export async function installWhipMediaBridge(): Promise<() => void> {
  const peers = new Map<string, ReturnType<typeof makePeer>>();
  let audio: AudioContext | undefined;
  let disposed = false;
  // Concurrent retries may complete OPTIONS in a different order from allocation.
  const retired = new Set<string>();
  const send = (report: WhipMediaReport) => {
    void invoke("whip_media_report", { report }).catch(() => peers.get(report.id)?.close());
  };
  const off = await listen<WhipMediaControl>("whip-media-control", ({ payload }) => {
    const { id } = payload;
    if (disposed || !/^[1-9]\d*$/.test(id)) return;
    if (payload.kind === "open") {
      if (retired.has(id) || peers.has(id) || !audio) return;
      try {
        const peer = makePeer(payload, audio, send);
        peers.set(id, peer);
        void peer.start();
      } catch { send({ id, kind: "failed", code: "media_failed" }); }
    } else if (payload.kind === "answer") {
      void peers.get(id)?.answer(payload.sdp, payload.iceServers);
    } else {
      peers.get(id)?.close();
      peers.delete(id);
      retired.add(id);
      send({ id, kind: "stopped" });
    }
  }, { target: { kind: "WebviewWindow", label: "main" } });
  let published: boolean | undefined;
  const ready = async () => {
    if (disposed) return;
    const available = audio?.state === "running";
    if (available === published) return;
    published = available;
    await invoke("whip_media_ready", { available }).catch(() => { published = undefined; });
    window.dispatchEvent(new Event("whip-availability"));
  };
  const resume = (e: Event) => {
    if (e.isTrusted && audio?.state === "suspended") void audio.resume().then(ready, ready);
  };
  try {
    const probe = new RTCPeerConnection({ bundlePolicy: "max-bundle" });
    const canvas = document.createElement("canvas");
    const track = canvas.captureStream(0).getVideoTracks()[0] as CanvasCaptureMediaStreamTrack;
    const context = new AudioContext({ sampleRate: 48000 });
    const sink = context.createMediaStreamDestination();
    try {
      const tx = probe.addTransceiver(track, { direction: "sendonly" });
      if (!tx.setCodecPreferences || !track.requestFrame || !canvas.getContext("2d") || !codecs("audio", "opus").length ||
        !(codecs("video", "h264").length || codecs("video", "av1").length)) throw new Error();
      audio = context;
      audio.onstatechange = ready;
      document.addEventListener("pointerdown", resume);
      document.addEventListener("keydown", resume);
    } finally {
      track.stop();
      sink.stream.getTracks().forEach(t => t.stop());
      sink.disconnect();
      probe.close();
      if (!audio) void context.close();
    }
  } catch { audio = undefined; }
  await ready();
  return () => {
    disposed = true;
    off();
    document.removeEventListener("pointerdown", resume);
    document.removeEventListener("keydown", resume);
    peers.forEach(p => p.close());
    peers.clear();
    void audio?.close();
    void invoke("whip_media_ready", { available: false }).catch(() => {});
  };
}
