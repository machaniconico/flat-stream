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
  youtube: "rtmp://a.rtmp.youtube.com/live2",
  twitch: "rtmp://live.twitch.tv/app",
  custom: "",
  srt: "srt://",
} as const;

export function StreamModal({ onClose }: { onClose: () => void }) {
  const output = useStudio((s) => s.project.output);
  const busy = useStudio((s) => s.pending.streaming);
  const onAir = useStudio((s) => isOnAir(s.output));
  const session = useStudio((s) => Boolean(s.output?.streamTargets?.length));
  const [mode, setMode] = useState<"single" | "multi">(() =>
    session || useStudio.getState().project.stream_targets?.length ? "multi" : "single");
  const [service, setService] = useState<keyof typeof SERVERS>(output.rtmp_url?.startsWith("srt://") ? "srt" : output.rtmp_url ? "custom" : "youtube");
  const [server, setServer] = useState<string>(output.rtmp_url ?? SERVERS.youtube);
  const [key, setKey] = useState("");
  const [reveal, setReveal] = useState(false);
  const [bitrate, setBitrate] = useState(String(output.video_bitrate_kbps));
  const [fps, setFps] = useState(output.fps);
  const kbps = Math.round(Number(bitrate));
  const video_bitrate_kbps = Number.isFinite(kbps) && kbps > 0 ? Math.min(200000, Math.max(100, kbps)) : 6000;
  const [guide] = platformGuides({ ...output, video_bitrate_kbps }, [], server);
  const [error, setError] = useState<string | null>(null);

  const submit = async (event: FormEvent) => {
    event.preventDefault();
    const base = server.trim();
    if (!validStreamUrl(base) || (service === "srt") !== /^srt:/i.test(base)) {
      setError(service === "srt" ? "srt:// で始まる有効な URL を入力してください" : "サーバー URL は rtmp:// または rtmps:// で始めてください");
      return;
    }
    if (service !== "custom" && service !== "srt" && !key.trim()) {
      setError("ストリームキーを入力してください");
      return;
    }
    const url = service !== "srt" && key.trim() ? `${base.replace(/\/+$/, "")}/${key.trim()}` : base;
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
        <Segmented label="配信モード" value={mode} disabled={busy || session} onChange={setMode}
          options={[{ value: "single", label: "単一配信" }, { value: "multi", label: "同時配信" }]} />
      </div>
      {mode === "multi" ? <MultiStreamForm onClose={onClose} /> :
      <form onSubmit={(event) => void submit(event)} className="space-y-3">
        <Segmented
          label="配信先"
          value={service}
          options={[
            { value: "youtube", label: "YouTube" },
            { value: "twitch", label: "Twitch" },
            { value: "srt", label: "SRT" },
            { value: "custom", label: "その他の RTMP" },
          ]}
          onChange={(next) => {
            setKey("");
            setService(next);
            setServer(SERVERS[next]);
            setError(null);
          }}
        />
        <div>
          <label className="label" htmlFor="stream-server">
            サーバー URL
          </label>
          <PrivateInput
            id="stream-server" type={serverInputType(server)}
            className="field num"
            value={server}
            placeholder={service === "srt" ? "srt://example.com:9000" : "rtmp://example.com/live"}
            onChange={(event) => {
              setServer(event.target.value);
              setError(null);
            }}
          />
        </div>
        {service !== "srt" && <div>
          <label className="label" htmlFor="stream-key">
            ストリームキー（プロジェクトには保存しません）
          </label>
          <div className="flex gap-2">
            <PrivateInput
              id="stream-key"
              className="field num"
              type={reveal ? "text" : "password"}
              autoComplete="off"
              data-autofocus
              value={key}
              onChange={(event) => {
                setKey(event.target.value);
                setError(null);
              }}
            />
            <button
              type="button"
              className="btn btn-icon"
              aria-label={reveal ? "キーを隠す" : "キーを表示"}
              onClick={() => setReveal(!reveal)}
            >
              {reveal ? <EyeOff size={14} /> : <Eye size={14} />}
            </button>
          </div>
        </div>}
        <div className="grid grid-cols-2 gap-3">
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
              {Array.from(new Set([30, 60, output.fps])).map((value) => (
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
        <div className="flex justify-end gap-2">
          <button type="button" className="btn" onClick={onClose}>
            やめる
          </button>
          <button type="submit" className="btn !border-live !bg-live !text-obsidian" disabled={busy}>
            {busy ? "接続中..." : "配信を開始する"}
          </button>
        </div>
      </form>}
    </Modal>
  );
}
