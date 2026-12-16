import { Plus, Trash2, Volume2, VolumeX } from "lucide-react";
import { useState, type FormEvent } from "react";
import { formatDb } from "../lib/format";
import { clamp } from "../lib/scene";
import type {
  AudioSourceConfig,
  AudioSourceKind,
  BusName,
  DspPreset,
  MeterReading,
} from "../lib/types";
import { useStudio } from "../store/studio";
import { Segmented } from "./ui";

const BUSES: { bus: BusName; label: string; en: string; on: string }[] = [
  { bus: "monitor", label: "自分", en: "Monitor", on: "border-mon bg-mon/18 text-mon" },
  { bus: "stream", label: "配信", en: "Stream", on: "border-live bg-live/18 text-live" },
  { bus: "record", label: "録画", en: "Record", on: "border-rcd bg-rcd/18 text-rcd" },
];

const DSP: { value: DspPreset; label: string }[] = [
  { value: "off", label: "Off" },
  { value: "talk", label: "雑談" },
  { value: "game", label: "ゲーム" },
  { value: "music", label: "歌・音楽" },
];

const KINDS: { value: AudioSourceKind; label: string; name: string }[] = [
  { value: "microphone", label: "マイク", name: "マイク" },
  { value: "application", label: "アプリ音声（ゲーム・Discord）", name: "Discord 通話" },
  { value: "system_audio", label: "システム音声", name: "デスクトップ音声" },
  { value: "virtual", label: "仮想（BGM など）", name: "BGM" },
];

const percent = (db: number) => clamp(((db + 60) / 60) * 100, 0, 100);

function Meter({ label, reading }: { label: string; reading: MeterReading | undefined }) {
  const rms = reading?.rms_db ?? -96;
  const peak = reading?.peak_db ?? -96;
  return (
    <div className="flex items-center gap-2">
      <div
        role="meter"
        aria-label={label}
        aria-valuemin={-60}
        aria-valuemax={0}
        aria-valuenow={Math.round(clamp(peak, -60, 0))}
        aria-valuetext={`${formatDb(peak)} dB`}
        className="relative h-1.5 flex-1 overflow-hidden bg-obsidian"
      >
        {/* -12 dB と -3 dB で色が変わる固定目盛りを、右側から覆って量を表す */}
        <div className="absolute inset-0 bg-[linear-gradient(90deg,var(--color-rcd)_0_80%,var(--color-warn)_80%_95%,var(--color-rec)_95%)]" />
        <div className="absolute inset-y-0 right-0 bg-obsidian" style={{ left: `${percent(rms)}%` }} />
        <div className="absolute inset-y-0 w-px bg-ink" style={{ left: `${percent(peak)}%` }} />
      </div>
      <span className="num w-11 text-right text-[10px] text-muted">{formatDb(peak)}</span>
    </div>
  );
}

function Channel({ source }: { source: AudioSourceConfig }) {
  const reading = useStudio((s) => s.meters?.sources[source.id]);
  const { patchAudio, removeAudio } = useStudio.getState();
  return (
    <li className="section" aria-label={source.name}>
      <div className="mb-1.5 flex items-center gap-1">
        <h3 className="min-w-0 flex-1 truncate font-medium" title={source.name}>
          {source.name}
        </h3>
        <button
          type="button"
          className="btn btn-quiet btn-icon"
          aria-label={`${source.name} をミュート`}
          aria-pressed={source.muted}
          onClick={() => patchAudio(source.id, { muted: !source.muted })}
        >
          {source.muted ? <VolumeX size={15} className="text-rec" /> : <Volume2 size={15} />}
        </button>
        <button
          type="button"
          className="btn btn-quiet btn-icon"
          aria-label={`${source.name} を削除`}
          onClick={() => void removeAudio(source.id)}
        >
          <Trash2 size={14} />
        </button>
      </div>
      <div className="grid grid-cols-3 gap-1.5">
        {BUSES.map(({ bus, label, en, on }) => (
          <button
            key={bus}
            type="button"
            aria-pressed={source.buses[bus]}
            aria-label={`${source.name} を${label}（${en}）へ送る`}
            onClick={() =>
              patchAudio(source.id, { buses: { ...source.buses, [bus]: !source.buses[bus] } })
            }
            className={`rounded-md border py-1 font-medium ${
              source.buses[bus] ? on : "border-line text-faint hover:bg-hover"
            }`}
          >
            {label}
          </button>
        ))}
      </div>
      <div className="mt-2">
        <Meter label={`${source.name} のレベル`} reading={reading} />
      </div>
      <div className="flex items-center gap-2">
        <input
          type="range"
          min={-60}
          max={12}
          step={0.5}
          value={clamp(source.gain_db, -60, 12)}
          aria-label={`${source.name} の音量`}
          aria-valuetext={`${formatDb(source.gain_db)} dB`}
          onChange={(event) => patchAudio(source.id, { gain_db: Number(event.target.value) })}
          onDoubleClick={() => patchAudio(source.id, { gain_db: 0 })}
        />
        <span className="num w-14 flex-none text-right text-[11px]">
          {formatDb(source.gain_db)} dB
        </span>
      </div>
      <div className="mt-1 flex items-center gap-2">
        <span className="text-[11px] text-muted">音作り</span>
        <Segmented
          label={`${source.name} の DSP プリセット`}
          value={source.dsp_preset}
          options={DSP}
          onChange={(dsp_preset) => patchAudio(source.id, { dsp_preset })}
        />
      </div>
    </li>
  );
}

export function AudioMatrix() {
  const sources = useStudio((s) => s.project.audio_sources);
  const meters = useStudio((s) => s.meters);
  const [kind, setKind] = useState<AudioSourceKind>("application");
  const [name, setName] = useState("");

  const add = (event: FormEvent) => {
    event.preventDefault();
    const fallback = KINDS.find((k) => k.value === kind)!.name;
    void useStudio.getState().addAudio(name.trim() || fallback, kind);
    setName("");
  };

  return (
    <div>
      <div className="section space-y-1.5">
        <h3 className="heading">3 バス出力</h3>
        {BUSES.map(({ bus, label, en, on }) => (
          <div key={bus} className="flex items-center gap-2">
            <span className={`w-20 flex-none text-[11px] ${on.split(" ").at(-1)}`}>
              {label} <span className="text-faint">{en}</span>
            </span>
            <div className="flex-1">
              <Meter label={`${label}バスのレベル`} reading={meters?.[bus]} />
            </div>
          </div>
        ))}
      </div>
      {sources.length ? (
        <ul>
          {sources.map((source) => (
            <Channel key={source.id} source={source} />
          ))}
        </ul>
      ) : (
        <p className="section text-muted">音声ソースがありません。下から追加します。</p>
      )}
      <form className="section space-y-2" onSubmit={add}>
        <h3 className="heading">ソースを追加</h3>
        <select
          className="field"
          aria-label="ソースの種類"
          value={kind}
          onChange={(event) => setKind(event.target.value as AudioSourceKind)}
        >
          {KINDS.map((k) => (
            <option key={k.value} value={k.value}>
              {k.label}
            </option>
          ))}
        </select>
        <div className="flex gap-2">
          <input
            className="field"
            aria-label="ソース名"
            placeholder={KINDS.find((k) => k.value === kind)!.name}
            value={name}
            onChange={(event) => setName(event.target.value)}
          />
          <button type="submit" className="btn">
            <Plus size={14} />
            追加
          </button>
        </div>
      </form>
    </div>
  );
}
