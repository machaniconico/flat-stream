import { Video } from "lucide-react";
import { useEffect, useId, useRef, useState } from "react";
import type { AudioCaptureTarget, VideoCaptureTarget } from "../lib/types";
import { getProjectEpoch, useStudio } from "../store/studio";
import { TargetOptions } from "./AudioMatrix";
import { Modal } from "./ui";

const normalize = (name: string) => name.normalize("NFKC").toLowerCase().replace(/\s+/gu, "");
const model = (name: string) => normalize(name).replace(/-video$/, "");

export function suggestedAudio(video: VideoCaptureTarget | undefined, videos: VideoCaptureTarget[], audio: AudioCaptureTarget[]) {
  if (!video?.sourceSpec.startsWith("dshow:video=") || video.ambiguous) return;
  const key = model(video.name);
  if (!key || videos.filter((v) => model(v.name) === key).length !== 1) return;
  const matches = audio.filter((a) => {
    if (a.backend !== "dshow") return false;
    const name = normalize(a.name);
    return name === key + "-audio" || name.endsWith("(" + key + "-audio)");
  });
  if (matches.length === 1 && !matches[0]!.ambiguous) return matches[0];
}

export function CameraPickerModal({ onClose }: { onClose: () => void }) {
  const epoch = useStudio(getProjectEpoch);
  const initialEpoch = useRef(epoch);
  const audioSelect = useRef<HTMLSelectElement>(null);
  const list = useRef<HTMLUListElement>(null);
  const id = useId();
  const [videos, setVideos] = useState<VideoCaptureTarget[]>();
  const [audio, setAudio] = useState<AudioCaptureTarget[]>();
  const [videoId, setVideoId] = useState("");
  const [spec, setSpec] = useState("");
  const [scanning, setScanning] = useState(true);
  const scanId = useRef(0);
  const [error, setError] = useState<"video" | "audio">();
  const [saving, setSaving] = useState(false);
  const busy = useRef(false);
  const saved = error === "audio";
  const cameras = videos ?? [];
  const index = cameras.findIndex((v) => v.id === videoId);
  const selected = cameras[index];
  const track = audio?.find((a) => a.deviceSpec === spec);
  const suggestion = suggestedAudio(selected, cameras, audio ?? []);
  const reused = useStudio((s) => !!track && s.project.audio_sources.some((a) => a.device_spec === track.deviceSpec));

  async function scan() {
    const request = ++scanId.current;
    setScanning(true);
    setError(undefined);
    const studio = useStudio.getState();
    const [videoTargets, audioTargets] = await Promise.all([studio.refreshVideoTargets(), studio.refreshAudioTargets()]);
    if (request !== scanId.current || initialEpoch.current !== getProjectEpoch()) return;
    const found = videoTargets?.filter((v) => v.kind === "camera");
    setVideos(found);
    setAudio(audioTargets);
    setVideoId((old) => found?.some((v) => v.id === old) ? old : "");
    setSpec((old) => audioTargets?.some((a) => a.deviceSpec === old) ? old : "");
    setScanning(false);
  }

  useEffect(() => {
    void scan();
    return () => { scanId.current++; };
  }, []);
  useEffect(() => {
    if (initialEpoch.current !== epoch) onClose();
  }, [epoch, onClose]);

  async function add() {
    if (!selected || busy.current || scanning || epoch !== getProjectEpoch()) return;
    busy.current = true;
    list.current?.focus();
    setSaving(true);
    try {
      const studio = useStudio.getState();
      if (!saved && !await studio.addLayer("camera", selected)) {
        setError("video");
        return;
      }
      if (!list.current || epoch !== getProjectEpoch()) return;
      if (track && !await studio.addAudioSourceFromTarget(track)) {
        setError("audio");
        return;
      }
      onClose();
    } finally {
      busy.current = false;
      setSaving(false);
    }
  }

  const videoStatus = scanning ? "映像・音声入力を検出中…"
    : !videos ? "映像入力の検出に失敗しました。再検出してください。"
    : !videos.length ? "映像入力が見つかりません。"
    : error === "video" ? "映像の追加に失敗しました。もう一度お試しください。"
    : videos.every((v) => v.sourceSpec === "camera-0") ? "追加の映像機器が見つかりません。" : "";
  const audioStatus = scanning ? "" : !audio ? "音声入力の検出に失敗しました。映像のみ追加できます。"
    : !audio.length ? "音声入力が見つかりません。映像のみ追加できます。"
    : error === "audio" ? "映像を追加済みです。音声の追加に失敗しました。"
    : reused ? "追加済みの音声トラックをそのまま使用します。" : "";
  const locked = saving || saved || scanning;

  return (
    <Modal title="カメラ・キャプチャーボードを選択" onClose={() => { if (!busy.current) onClose(); }}>
      <div className="min-w-0 space-y-3">
        <div>
          <span className="label" id={id}>映像入力</span>
          <ul ref={list} role="listbox" tabIndex={0} data-autofocus aria-labelledby={id}
            aria-activedescendant={selected ? id + index : undefined} aria-busy={scanning}
            aria-disabled={locked} aria-invalid={error === "video"} aria-describedby={id + "-video"}
            className="max-h-[min(16rem,36vh)] space-y-0.5 overflow-y-auto rounded-md border border-line bg-obsidian p-1"
            onKeyDown={(e) => {
              if (e.nativeEvent.isComposing || e.keyCode === 229 || saving || scanning) return;
              if (e.key === "Enter") {
                e.preventDefault();
                void add();
              }
              if (saved || !cameras.length || !["ArrowDown", "ArrowUp", "Home", "End"].includes(e.key)) return;
              e.preventDefault();
              const last = cameras.length - 1;
              const next = e.key === "Home" ? 0 : e.key === "End" ? last
                : e.key === "ArrowDown" ? Math.min(index + 1, last) : index < 0 ? last : Math.max(index - 1, 0);
              setVideoId(cameras[next]!.id);
              list.current?.children[next]?.scrollIntoView?.({ block: "nearest" });
            }}>
            {cameras.map((camera, i) => (
              <li key={camera.id} id={id + i} role="option" aria-selected={index === i}
                className={`flex min-h-9 items-center gap-2 rounded-md border px-2 py-1 pointer-coarse:min-h-11 ${locked ? "" : "cursor-pointer hover:bg-hover"} ${index === i ? "selected-row" : "border-transparent"}`}
                onClick={() => {
                  if (locked) return;
                  setVideoId(camera.id);
                  list.current?.focus();
                }}>
                <Video size={16} className="flex-none text-muted" aria-hidden />
                <span className="min-w-0 [overflow-wrap:anywhere]">{camera.name}
                  {camera.ambiguous && <small className="block text-muted">{camera.sourceSpec}</small>}
                </span>
              </li>
            ))}
          </ul>
          <p id={id + "-video"} role="status" className={error === "video" || (!scanning && !videos) ? "text-warn" : "text-muted"}>{videoStatus}</p>
        </div>
        <div>
          <label className="block">
            <span className="label">音声入力（任意）</span>
            <select ref={audioSelect} className="field min-w-0 max-w-full pointer-coarse:min-h-11" value={spec}
              disabled={locked || !audio?.length} aria-invalid={saved} aria-describedby={id + "-audio"} aria-busy={scanning}
              onChange={(e) => setSpec(e.target.value)}>
              <option value="">音声なし</option>
              <TargetOptions targets={audio ?? []} />
            </select>
          </label>
          {suggestion && !locked && suggestion !== track && (
            <button type="button" className="btn btn-quiet mt-1 max-w-full !whitespace-normal text-left pointer-coarse:min-h-11"
              onClick={() => {
                setSpec(suggestion.deviceSpec);
                audioSelect.current?.focus();
              }}>
              <span className="min-w-0 [overflow-wrap:anywhere]">候補　{suggestion.name}</span>
            </button>
          )}
          <p id={id + "-audio"} role="status" className={saved || !audio ? "text-warn" : "text-muted"}>{audioStatus}</p>
        </div>
        <div className="flex flex-wrap items-center justify-end gap-2">
          {!saved && <button type="button" className="btn mr-auto pointer-coarse:min-h-11" disabled={saving}
            onClick={() => { list.current?.focus(); void scan(); }}>再検出</button>}
          <button type="button" className="btn pointer-coarse:min-h-11" disabled={saving} onClick={onClose}>
            {saved ? "完了" : "キャンセル"}
          </button>
          <button type="button" className="btn btn-primary pointer-coarse:min-h-11"
            disabled={saving || scanning || !selected} onClick={() => void add()}>
            {saving ? "追加中…" : saved ? "音声のみ再試行" : "追加"}
          </button>
        </div>
      </div>
    </Modal>
  );
}
