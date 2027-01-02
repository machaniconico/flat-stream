import { useEffect, useRef, useState } from "react";
import { browserUnavailable } from "../lib/browserEngine";
import type { BrowserAudioStatus } from "../lib/studioApi";
import { getProjectEpoch, useStudio } from "../store/studio";

const routes = { disabled: "無効", monitor: "モニター", stream: "配信", record: "録画" };
const states = {
  disabled: "音声は無効です", muted: "ミュート中", unavailable: "音声を利用できません",
  active: "音声入力中", waiting: "音声入力待ち", silent: "出力対象外", starved: "音声が途切れています",
};
const changed = new EventTarget();

export function BrowserAudio({ slide, layer }: { slide: string; layer: string }) {
  const api = useStudio(s => s.api);
  const epoch = useStudio(getProjectEpoch);
  const kind = useStudio(s => s.project.slides.find(v => v.id === slide)?.layers.find(l => l.id === layer)?.kind);
  const routing = kind?.kind === "browser" ? kind.audio_routing ?? "disabled" : "disabled";
  const key = JSON.stringify([epoch, slide, layer]);
  const [status, setStatus] = useState<BrowserAudioStatus>();
  const [error, setError] = useState(false);
  const [pending, setPending] = useState(false);
  const current = useRef("");
  useEffect(() => {
    current.current = key;
    let seq = 0;
    let timer: ReturnType<typeof setTimeout>;
    const read = async () => {
      const request = ++seq;
      clearTimeout(timer);
      try {
        const next = await api.getBrowserAudioStatus(slide, layer);
        if (Object.keys(next).length !== 3 || typeof next.muted !== "boolean" ||
            typeof next.routing !== "string" || !Object.hasOwn(routes, next.routing) ||
            typeof next.state !== "string" || !Object.hasOwn(states, next.state)) throw Error();
        if (seq === request) { setStatus(next); setError(false); }
      } catch {
        if (seq === request) setError(true);
      } finally {
        if (seq === request) timer = setTimeout(read, 500);
      }
    };
    changed.addEventListener(key, read);
    void read();
    return () => {
      current.current = "";
      ++seq;
      clearTimeout(timer);
      changed.removeEventListener(key, read);
    };
  }, [api, key, layer, slide, routing]);
  const toggle = async () => {
    setPending(true);
    try {
      await api.setBrowserAudioMuted(slide, layer, !status?.muted);
      if (current.current === key) changed.dispatchEvent(new Event(key));
    } catch {
      if (current.current === key) setError(true);
    } finally {
      if (current.current === key) setPending(false);
    }
  };
  return <div className="space-y-1 text-xs">
    <div className="flex flex-wrap items-end gap-2">
      <label className="min-w-0 flex-1">
        <span className="label">音声ルーティング</span>
        <select className="field" value={routing} onChange={event => {
          const audio_routing = event.currentTarget.value as BrowserAudioStatus["routing"];
          useStudio.getState().patchLayer(layer, item => item.kind.kind === "browser"
            ? { ...item, kind: { ...item.kind, audio_routing } } : item, slide);
        }}>
          {Object.entries(routes).map(([value, label]) => <option key={value} value={value}>{label}</option>)}
        </select>
      </label>
      <button type="button" className="btn selectable" aria-pressed={status?.muted ?? false}
        disabled={pending || api.setBrowserAudioMuted === browserUnavailable || !status}
        onClick={() => void toggle()}>ミュート</button>
    </div>
    <p role="status" className="text-muted">{error ? "音声の状態を確認できません" :
      pending ? "変更中…" : status ? states[status.state] : "音声を確認中…"}</p>
  </div>;
}
