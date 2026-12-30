import { hasWhipScheme, normalizeWhipEndpoint, validateWhipBearer, bearerLabel, whipUnavailable, type WhipInputFailure } from "../lib/whipUrl";
import { getProjectEpoch } from "../store/studio";
import { buildSrtUrl, type BuildSrtUrlResult } from "../lib/srtUrl";
import { Copy, Download, Eye, EyeOff } from "lucide-react";
import { useEffect, useState, type FormEvent } from "react";
import { validStreamUrl } from "../lib/streamUrl";
import { serverInputType } from "../lib/streamPlatforms";
import { platformGuides } from "../lib/platformGuides";
import { PlatformGuide } from "./PlatformGuide";
import { downloadBlob } from "../lib/clipBuffer";
import { isOnAir, useStudio } from "../store/studio";
import { PrivateInput } from "./PrivateInput";
import { MultiStreamForm } from "./MultiStreamForm";
import { Modal, Segmented } from "./ui";

export function ExportModal({ onClose }: { onClose: () => void }) {
  const name = useStudio((s) => s.project.name);
  const [json, setJson] = useState<string | null>(null);
  const [status, setStatus] = useState("");

  useEffect(() => {
    void useStudio.getState().exportJson().then(setJson);
  }, []);

  const copy = async () => {
    try {
      await navigator.clipboard.writeText(json!);
      setStatus("コピーしました");
    } catch {
      setStatus("コピーできませんでした。本文を選択してコピーしてください");
    }
  };

  return (
    <Modal title="プロジェクトを JSON で保存" onClose={onClose}>
      <textarea
        className="field num h-64 text-[11px]"
        aria-label="書き出された JSON"
        readOnly
        value={json ?? "書き出し中..."}
        onFocus={(event) => event.target.select()}
      />
      <div className="mt-3 flex items-center justify-end gap-2">
        <span role="status" className="mr-auto text-[11px] text-muted">
          {status}
        </span>
        <button type="button" className="btn" disabled={!json} onClick={() => void copy()}>
          <Copy size={14} />
          コピー
        </button>
        <button
          type="button"
          className="btn btn-primary"
          disabled={!json}
          onClick={() => {
            const file = `${name.replace(/[^\p{L}\p{N}_-]+/gu, "-") || "project"}.json`;
            downloadBlob(new Blob([json!], { type: "application/json" }), file);
            setStatus(`${file} をダウンロードしました`);
          }}
        >
          <Download size={14} />
          ファイルに保存
        </button>
      </div>
    </Modal>
  );
}

export function ImportModal({ onClose }: { onClose: () => void }) {
  const [json, setJson] = useState("");
  const [error, setError] = useState<string | null>(null);
  const busy = useStudio((s) => s.pending.project);

  const submit = async (event: FormEvent) => {
    event.preventDefault();
    const failure = await useStudio.getState().importJson(json);
    if (failure) setError(failure);
    else onClose();
  };

  return (
    <Modal title="JSON プロジェクトを読み込む" onClose={onClose}>
      <form onSubmit={(event) => void submit(event)}>
        <label className="label" htmlFor="import-file">
          ファイルを選ぶ
        </label>
        <input
          id="import-file"
          type="file"
          accept=".json,application/json"
          className="field"
          onChange={(event) => {
            const file = event.target.files?.[0];
            if (!file) return;
            setError(null);
            file
              .text()
              .then(setJson)
              .catch((reason) => setError(String(reason)));
          }}
        />
        <label className="label mt-3" htmlFor="import-text">
          または JSON を貼り付ける
        </label>
        <textarea
          id="import-text"
          className="field num h-48 text-[11px]"
          value={json}
          aria-invalid={error !== null}
          aria-describedby={error ? "import-error" : undefined}
          onChange={(event) => {
            setJson(event.target.value);
            setError(null);
          }}
        />
        {error && (
          <p id="import-error" role="alert" className="mt-2 text-rec">
            読み込めませんでした: {error}
          </p>
        )}
        <p className="mt-2 text-[11px] text-muted">読み込むと現在のプロジェクトは置き換わります。</p>
        <div className="mt-3 flex justify-end gap-2">
          <button type="button" className="btn" onClick={onClose}>
            やめる
          </button>
          <button type="submit" className="btn btn-primary" disabled={!json.trim() || busy}>
            読み込む
          </button>
        </div>
      </form>
    </Modal>
  );
}

const SERVERS = {
  whip: "",
  youtube: "rtmp://a.rtmp.youtube.com/live2",
  twitch: "rtmp://live.twitch.tv/app",
  custom: "",
  srt: "srt://",
} as const;

type SrtFailure = WhipInputFailure | Extract<BuildSrtUrlResult, { ok: false }>;

function SrtCredential({ field, value, onChange, error }: {
  field: "streamid" | "passphrase";
  value: string;
  onChange: (value: string) => void;
  error: SrtFailure | null;
}) {
  const [revealed, setRevealed] = useState(false);
  const pass = field === "passphrase";
  const name = pass ? "パスフレーズ" : "Stream ID";
  const Icon = revealed ? EyeOff : Eye;
  const id = "stream-" + field;
  const invalid = error?.field === field;
  return (
    <div>
      <label className="label" htmlFor={id}>
        {pass ? "パスフレーズ（任意・10〜79文字・保存しません）" : "Stream ID（任意・保存しません）"}
      </label>
      <div className="flex gap-2">
        <PrivateInput id={id} className="field num min-w-0" type={revealed ? "text" : "password"}
          value={value} onChange={event => onChange(event.target.value)}
          aria-invalid={invalid}
          aria-describedby={[pass && "stream-byte-hint", invalid && "stream-error"].filter(Boolean).join(" ") || undefined} />
        <button type="button" className="btn btn-icon" aria-label={name + (revealed ? " を隠す" : " を表示")}
          onClick={() => setRevealed(!revealed)}>
          <Icon size={14} aria-hidden="true" />
        </button>
      </div>
      {pass && <p id="stream-byte-hint" className="mt-1 text-[11px] text-muted">長さは UTF-8 のバイト数で判定します。</p>}
      {invalid && <p id="stream-error" className="text-rec" role="alert">{error.message}</p>}
    </div>
  );
}

export function StreamModal({ onClose }: { onClose: () => void }) {
  const epoch = useStudio(getProjectEpoch);
  return <StreamDraft key={epoch} onClose={onClose} />;
}

function StreamDraft({ onClose }: { onClose: () => void }) {
  const output = useStudio((s) => s.project.output);
  const busy = useStudio((s) => s.pending.streaming);
  const onAir = useStudio((s) => isOnAir(s.output));
  const session = useStudio((s) => Boolean(s.output?.streamTargets?.length));
  const [mode, setMode] = useState<"single" | "multi">(() =>
    session || useStudio.getState().project.stream_targets?.length ? "multi" : "single");
  const [service, setService] = useState<keyof typeof SERVERS>(hasWhipScheme(output.rtmp_url ?? "") ? "whip" : /^srt:\/\//i.test(output.rtmp_url?.trim() ?? "") ? "srt" : output.rtmp_url ? "custom" : "youtube");
  const [server, setServer] = useState<string>(output.rtmp_url ?? SERVERS.youtube);
  const [key, setKey] = useState("");
  const [reveal, setReveal] = useState(false);
  const [bitrate, setBitrate] = useState(String(output.video_bitrate_kbps));
  const [selectedFps, setFps] = useState(output.fps);
  function frameRates(destination: keyof typeof SERVERS) {
    return new Set(destination === "srt" ? [24, 30, 60, output.fps] : [30, 60, output.fps]);
  }
  const fpsOptions = frameRates(service);
  const fps = fpsOptions.has(selectedFps) ? selectedFps : output.fps;
  const whip = service === "whip";
  const srtConnecting = service === "srt" && busy;
  const kbps = Math.round(Number(bitrate));
  const video_bitrate_kbps = Number.isFinite(kbps) && kbps > 0 ? Math.min(200000, Math.max(100, kbps)) : 6000;
  const [guide] = platformGuides({ ...output, video_bitrate_kbps }, [], server);
  const [error, setError] = useState<string | null>(null);

  const capabilities = useStudio((s) => s.capabilities);
  const unavailable = whip && capabilities?.whipAvailable === false;
  const [latency, setLatency] = useState<string | null>(null);
  const [streamId, setStreamId] = useState("");
  const [passphrase, setPassphrase] = useState("");
  const [invalid, setInvalid] = useState<SrtFailure | null>(null);
  useEffect(() => {
    if (invalid) document.getElementById("stream-" + invalid.field)?.focus();
  }, [invalid]);

  function clearError() {
    setError(null);
    setInvalid(null);
  }

  function resetDraft() {
    clearError();
    setLatency(null);
    setStreamId("");
    setPassphrase("");
    setReveal(false);
    setKey("");
    if (service === "srt") setServer(SERVERS.srt);
  }

  const submit = async (event: FormEvent) => {
    event.preventDefault();
    if (busy || unavailable) return;
    clearError();
    if (whip) {
      setReveal(false);
      const endpoint = normalizeWhipEndpoint(server);
      if (!endpoint.ok) return setInvalid(endpoint);
      const token = validateWhipBearer(key, endpoint.url);
      if (!token.ok) return setInvalid(token);
      const failure = await useStudio.getState().startWhipStreaming(endpoint.url, { fps, video_bitrate_kbps }, token.bearerToken);
      if (failure !== null) setError(failure || "[REDACTED]");
      else { resetDraft(); onClose(); }
      return;
    }
    const base = server.trim();
    let url = base;
    if (service === "srt") {
      const ms = latency?.trim();
      const result = buildSrtUrl(base, {
        latencyMs: !ms ? undefined : /^\d+$/.test(ms) ? Number(ms) : NaN,
        streamId, passphrase,
      });
      if (!result.ok) return setInvalid(result);
      url = result.url;
    } else {
      if (!validStreamUrl(base) || hasWhipScheme(base) || /^srt:/i.test(base)) {
        return setError("サーバー URL は rtmp:// または rtmps:// で始めてください");
      }
      if (service !== "custom" && !key.trim()) return setError("ストリームキーを入力してください");
      if (key.trim()) url = `${base.replace(/\/+$/, "")}/${key.trim()}`;
    }
    const failure = await useStudio.getState().startStreaming(url, {
      fps,
      video_bitrate_kbps,
    });
    if (failure) setError(failure);
    else onClose();
  };

  return (
    <Modal title={session ? "同時配信の状態" : "配信を開始"} onClose={onClose}>
      <div className="mb-3">
        <Segmented label="配信モード" value={mode} disabled={busy || session} onChange={next => {
          if (service === "srt" || whip) resetDraft();
          else clearError();
          setMode(next);
        }}
          options={[{ value: "single", label: "単一配信" }, { value: "multi", label: "同時配信" }]} />
      </div>
      {mode === "multi" ? <MultiStreamForm onClose={onClose} /> :
      <form onSubmit={(event) => void submit(event)} className="space-y-3">
        <Segmented
          label="配信先" disabled={whip && busy}
          value={service}
          options={[
            { value: "youtube", label: "YouTube" },
            { value: "twitch", label: "Twitch" },
            { value: "srt", label: "SRT" },
            { value: "whip", label: "WHIP" },
            { value: "custom", label: "その他の RTMP" },
          ]}
          onChange={(next) => {
            resetDraft();
            setFps(frameRates(next).has(fps) ? fps : output.fps);
            setService(next);
            setServer(SERVERS[next]);
          }}
        />
        <div>
          <label className="label" htmlFor="stream-server">
            {whip ? "WHIP エンドポイント URL" : "サーバー URL"}
          </label>
          <PrivateInput
            id="stream-server" type={serverInputType(server)}
            className="field num"
            aria-invalid={invalid?.field === "server"}
            aria-describedby={[whip && "whip-endpoint-hint", invalid?.field === "server" && "stream-error"].filter(Boolean).join(" ") || undefined}
            value={server}
            placeholder={whip ? "https://example.com/whip" : service === "srt" ? "srt://example.com:9000" : "rtmp://example.com/live"}
            onChange={(event) => {
              setServer(event.target.value);
              clearError();
            }}
          />
          {whip && <p id="whip-endpoint-hint" className="mt-1 text-xs text-muted">HTTPS を使用してください。HTTP はループバックのみ使用できます。</p>}
          {invalid?.field === "server" && <p id="stream-error" role="alert" className="text-rec">{invalid.message}</p>}
        </div>
        {service === "srt" && <>
          <div>
            <label className="label" htmlFor="stream-latency">レイテンシ (ms)</label>
            <input id="stream-latency" inputMode="numeric" className="field num" value={latency ?? "120"}
              aria-invalid={invalid?.field === "latency"}
              aria-describedby={invalid?.field === "latency" ? "stream-range stream-error" : "stream-range"}
              onChange={event => { setLatency(event.target.value); clearError(); }} />
            <div id="stream-range" className="mt-1 text-[11px] text-muted">
              20〜8000 ms
              {latency === null && server.includes("?") && /(?:^|&)latency(?:=|&|$)/.test(server.slice(server.indexOf("?") + 1)) &&
                <p>入力を変更すると URL のレイテンシを上書きします。</p>}
            </div>
            {invalid?.field === "latency" && <p id="stream-error" role="alert" className="text-rec">{invalid.message}</p>}
          </div>
          <SrtCredential field="streamid" value={streamId} error={invalid}
            onChange={value => { setStreamId(value); clearError(); }} />
          <SrtCredential field="passphrase" value={passphrase} error={invalid}
            onChange={value => { setPassphrase(value); clearError(); }} />
          {capabilities?.srtAvailable === false && (
            <p role="alert" className="text-rec">SRT 出力を使用するには、デスクトップ版と libsrt に対応した FFmpeg が必要です。</p>
          )}
        </>}
        {service !== "srt" && <div>
          <label className="label" htmlFor={whip ? "stream-bearer" : "stream-key"}>
            {whip ? bearerLabel : "ストリームキー（プロジェクトには保存しません）"}
          </label>
          <div className="flex gap-2">
            <PrivateInput
              id={whip ? "stream-bearer" : "stream-key"}
              aria-invalid={invalid?.field === "bearer"}
              aria-describedby={invalid?.field === "bearer" ? "stream-error" : undefined}
              className="field num min-w-0"
              type={reveal ? "text" : "password"}
              autoComplete="off"
              data-autofocus
              value={key}
              onChange={(event) => {
                setKey(event.target.value);
                clearError();
              }}
            />
            <button
              type="button"
              className="btn btn-icon !min-h-11 !min-w-11 focus-visible:ring-2 focus-visible:ring-select"
              aria-controls={whip ? "stream-bearer" : "stream-key"}
              disabled={busy}
              aria-label={whip ? (reveal ? "Bearer トークンを隠す" : "Bearer トークンを表示") : reveal ? "キーを隠す" : "キーを表示"}
              onClick={() => setReveal(!reveal)}
            >
              {reveal ? <EyeOff aria-hidden size={14} /> : <Eye aria-hidden size={14} />}
            </button>
          </div>
          {invalid?.field === "bearer" && <p id="stream-error" role="alert" className="text-rec">{invalid.message}</p>}
          {unavailable && <p role="alert" className="text-rec">{whipUnavailable}</p>}
        </div>}
        <div className="grid grid-cols-2 gap-3 max-[360px]:grid-cols-1">
          <div>
            <label className="label" htmlFor="stream-bitrate">
              映像ビットレート kbps
            </label>
            <input
              id="stream-bitrate" aria-describedby={guide ? "stream-guide" : undefined}
              className="field num"
              inputMode="numeric"
              value={bitrate}
              disabled={onAir}
              onChange={(event) => setBitrate(event.target.value)}
            />
          </div>
          <div>
            <label className="label" htmlFor="stream-fps">
              フレームレート
            </label>
            <select
              id="stream-fps"
              className="field num"
              value={fps}
              disabled={onAir}
              onChange={(event) => setFps(Number(event.target.value))}
            >
              {Array.from(fpsOptions).map((value) => (
                <option key={value} value={value}>
                  {value} fps
                </option>
              ))}
            </select>
          </div>
        </div>
        {guide && <PlatformGuide guide={guide} id="stream-guide" />}
        {onAir && <p className="text-[11px] text-muted">録画・仮想カメラ・リプレイ中は映像設定を変更できません。</p>}
        {error && (
          <p role="alert" className="text-rec">
            {error}
          </p>
        )}
        <div className="flex flex-wrap items-center justify-end gap-2">
          <button type="button" className="btn" onClick={onClose}>
            やめる
          </button>
          <span role="status" id="stream-status" className={whip ? "text-xs" : "sr-only"}>{(whip && busy) || srtConnecting ? "接続中..." : ""}</span>
          <button type="submit" aria-busy={busy} aria-describedby={srtConnecting ? "stream-status" : undefined}
            className="btn !border-live !bg-live !text-obsidian" disabled={busy || unavailable}>
            {srtConnecting && <span className="sr-only">配信を開始する</span>}
            <span aria-hidden={srtConnecting}>{busy && !whip ? "接続中..." : "配信を開始する"}</span>
          </button>
        </div>
      </form>}
    </Modal>
  );
}
