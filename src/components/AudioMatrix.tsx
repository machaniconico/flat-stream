import { PluginChain, PluginPanel, usePluginCatalog, type Discovery } from "./AudioPluginChain";
import { Plus, RefreshCw, Trash2, Volume2, VolumeX } from "lucide-react";
import { useState, type FormEvent } from "react";
import { formatDb } from "../lib/format";
import { clamp } from "../lib/scene";
import type {
  AudioCaptureTarget,
  AudioSourceConfig,
  AudioSourceKind,
  AudioTargetKind,
  BusName,
  DspPreset,
  MeterReading,
} from "../lib/types";
import { BrowserAudio } from "./BrowserAudio";
import { getProjectEpoch, useStudio } from "../store/studio";
import { Disclosure, NumberField, RecordingTracks, Segmented, Slider } from "./ui";

const BUSES: { bus: BusName; label: string; en: string; tone: string }[] = [
  { bus: "monitor", label: "自分", en: "Monitor", tone: "text-mon" },
  { bus: "stream", label: "配信", en: "Stream", tone: "text-live" },
  { bus: "record", label: "録画", en: "Record", tone: "text-rcd" },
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

const TARGET_GROUPS: { kind: AudioTargetKind; label: string }[] = [
  { kind: "application", label: "アプリ" },
  { kind: "microphone", label: "マイク" },
  { kind: "system_audio", label: "システム音声" },
];

export function TargetOptions({ targets }: { targets: AudioCaptureTarget[] }) {
  return TARGET_GROUPS.map(({ kind, label }) => {
    const group = targets.filter((target) => target.kind === kind);
    return group.length ? (
      <optgroup key={kind} label={label}>
        {group.map((target) => (
          <option key={target.deviceSpec} value={target.deviceSpec}>
            {target.name}{target.ambiguous ? " (" + target.deviceSpec.replace(/^dshow:audio=/, "") + ")" : ""}
          </option>
        ))}
      </optgroup>
    ) : null;
  });
}

function InputBinding({ source }: { source: AudioSourceConfig }) {
  const targets = useStudio((s) => s.audioTargets);
  const spec = source.device_spec ?? "";
  const nativeAudio = useStudio((s) => s.capabilities?.nativeAudio);
  const appStream = source.kind === "application" && /^(pipewire:|wasapi:)/.test(spec);
  const isolated = appStream && nativeAudio?.available && nativeAudio.perApp;
  const wasapi = appStream && spec.startsWith("wasapi:");
  const wasapiFallback = "PC 全体の再生音が入るか、利用できない環境では無音になります。";
  const desktopMix = source.kind === "application" && /^(pipewire:|pulse:sink-input:)/.test(spec);
  const missing = spec !== "" && !targets.some((target) => target.deviceSpec === spec);
  return (
    <>
      <div className="mb-2 flex items-center gap-2">
        <span aria-hidden="true" className="flex-none text-[11px] text-muted">
          入力
        </span>
        <select
          className="field !min-h-[32px] text-[12px]"
          aria-label={`${source.name} の入力`}
          title={spec || undefined}
          value={spec}
          onChange={(event) =>
            useStudio
              .getState()
              .bindAudioTarget(
                source.id,
                targets.find((target) => target.deviceSpec === event.target.value) ?? null,
              )
          }
        >
          <option value="">{source.app_name ? `未指定（${source.app_name}）` : "未指定"}</option>
          {missing && <option value={spec}>未検出: {source.app_name ?? spec}</option>}
          <TargetOptions targets={targets} />
        </select>
      </div>
      {isolated ? (
        <p className="-mt-1 mb-2 text-xs text-muted">
          <span className="block text-rcd">アプリ別音声分離（ネイティブ）</span>
          {wasapi ? `フォールバック時は ${wasapiFallback}` : "フォールバック時は PC 全体の再生音が入ります。"}
        </p>
      ) : wasapi ? (
        <p className="-mt-1 mb-2 text-xs text-warn">
          この環境ではアプリ別に分離できません。{wasapiFallback}
        </p>
      ) : desktopMix && (
        <p className="-mt-1 mb-2 text-xs text-warn">
          このアプリだけではなく、PC 全体の再生音が入ります。
        </p>
      )}
    </>
  );
}

function Detection() {
  const targets = useStudio((s) => s.audioTargets);
  const scanning = useStudio((s) => s.pending.targets);
  const [picked, setPicked] = useState("");
  // 再検出で消えた選択は持ち越さない
  const selected = targets.find((target) => target.deviceSpec === picked);

  const add = (event: FormEvent) => {
    event.preventDefault();
    if (!selected) return;
    void useStudio.getState().addAudioSourceFromTarget(selected);
    setPicked("");
  };

  return (
    <div className="border-t border-line pt-2">
      <div className="mb-1.5 flex items-center justify-between gap-2">
        <h3 className="heading">
          デバイス / アプリ検出
          <span role="status" className="num ml-2 font-normal text-faint">
            {scanning ? "検出中" : `${targets.length} 件`}
          </span>
        </h3>
        <button
          type="button"
          className="btn btn-quiet !min-h-[26px] !px-2"
          disabled={scanning}
          onClick={() => void useStudio.getState().refreshAudioTargets()}
        >
          <RefreshCw size={13} aria-hidden="true" className={scanning ? "animate-spin" : ""} />
          再検出
        </button>
      </div>
      <form className="flex gap-2" onSubmit={add}>
        <select
          className="field"
          aria-label="検出した入力"
          value={selected ? picked : ""}
          disabled={!targets.length}
          onChange={(event) => setPicked(event.target.value)}
        >
          <option value="">{targets.length ? "追加する入力を選ぶ" : "検出できる入力がありません"}</option>
          <TargetOptions targets={targets} />
        </select>
        <button type="submit" className="btn" aria-label="検出した入力を追加" disabled={!selected}>
          <Plus size={14} aria-hidden="true" />
          追加
        </button>
      </form>
    </div>
  );
}

const percent = (db: number) => clamp(((db + 60) / 60) * 100, 0, 100);

export function Meter({ label, reading }: { label: string; reading: MeterReading | undefined }) {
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

const EQ_BANDS = [["eq_low_db", "Low 120 Hz"], ["eq_mid_db", "Mid 1 kHz"], ["eq_high_db", "High 8 kHz"]] as const;
const EQ_PRESETS = [
  ["フラット", { eq_low_db: 0, eq_mid_db: 0, eq_high_db: 0 }],
  ["声くっきり", { eq_low_db: -2, eq_mid_db: 3, eq_high_db: 2 }],
  ["ラジオ風", { eq_low_db: 4, eq_mid_db: -1, eq_high_db: 1 }],
  ["低音カット", { eq_low_db: -6, eq_mid_db: 1, eq_high_db: 1 }],
] as const;

function AdvancedAudio({ source }: { source: AudioSourceConfig }) {
  const patch = (changes: Partial<AudioSourceConfig>) => useStudio.getState().patchAudio(source.id, changes);
  const activePreset = EQ_PRESETS.find(([, gains]) =>
    EQ_BANDS.every(([key]) => Math.abs((source[key] ?? 0) - gains[key]) < 1e-4));
  const pan = source.balance ?? 0;
  const offset = source.sync_offset_ms ?? 0;
  const threshold = source.expander_threshold_db ?? -80;
  const ratio = source.expander_ratio ?? 1;
  const suppression = source.noise_suppression ?? 0;
  return (
    <Disclosure title="詳細 DSP / 同期" status={<span className="num text-muted">{offset} ms</span>}>
      <div className="space-y-2">
        <RecordingTracks mask={source.record_tracks} onChange={(record_tracks) => patch({ record_tracks })} />
        <NumberField integer label="同期オフセット (ms)" value={offset} min={0} max={2000}
          valueText={`${offset} ms`} onCommit={(ms) => patch({ sync_offset_ms: ms })} />
        <Slider label="L/R バランス" min={-1} max={1} step={0.01} value={pan}
          display={pan ? `${pan < 0 ? "L" : "R"} ${Math.round(Math.abs(pan) * 100)}%` : "中央"}
          onChange={(balance) => patch({ balance })} />
        <label className="flex items-center gap-2">
          <input type="checkbox" checked={source.mono_downmix ?? false}
            onChange={(e) => patch({ mono_downmix: e.target.checked })} />
          モノラルにダウンミックス
        </label>
        {source.kind !== "microphone" && (
          <div className="space-y-1 border-t border-line pt-2">
            <label className="flex min-h-8 items-center gap-2">
              <input type="checkbox" checked={source.ducking_enabled ?? false}
                onChange={(e) => patch({ ducking_enabled: e.target.checked })} />
              マイク発言時に自動ダッキング
            </label>
            {source.ducking_enabled && (
              <Slider label="ダッキング減衰量" min={-30} max={0} value={source.ducking_amount_db ?? -12}
                display={`${source.ducking_amount_db ?? -12} dB`}
                onChange={(ducking_amount_db) => patch({ ducking_amount_db })} />
            )}
          </div>
        )}
        <h4 className="heading border-t border-line pt-2">入力フィルター</h4>
        <Slider label="ゲイン" min={-30} max={30} step={0.5} value={source.pre_gain_db ?? 0}
          display={`${(source.pre_gain_db ?? 0).toFixed(1)} dB`} onChange={(pre_gain_db) => patch({ pre_gain_db })} />
        <label className="flex min-h-7 items-center gap-2">
          <input type="checkbox" checked={source.invert_polarity ?? false}
            onChange={(e) => patch({ invert_polarity: e.target.checked })} />
          極性反転
        </label>
        {([["high_pass_hz", "ハイパス", 20, 500, 5], ["low_pass_hz", "ローパス", 1000, 20000, 100]] as const)
          .map(([key, label, min, max, step]) => {
            const hz = source[key] ?? 0;
            return <Slider key={key} label={label} min={min - step} max={max} step={step} value={hz || min - step}
              display={hz ? `${hz} Hz` : "OFF"}
              onChange={(value) => patch({ [key]: value < min ? 0 : value })} />;
          })}
        <Slider label="ノイズ抑制" prefix="AI" min={0} max={1} step={0.01} value={suppression}
          display={suppression ? `${Math.round(suppression * 100)}%` : "OFF"}
          onChange={(noise_suppression) => patch({ noise_suppression })} />
        <h4 className="heading border-t border-line pt-2">エキスパンダー</h4>
        <Slider label="エキスパンダーの閾値" min={-80} max={0} value={threshold}
          display={threshold === -80 ? "OFF" : `${threshold} dB`}
          onChange={(expander_threshold_db) => patch({ expander_threshold_db })} />
        <Slider label="エキスパンダーの比率" min={1} max={10} step={0.1} value={ratio}
          display={ratio === 1 ? "OFF" : `${ratio.toFixed(1)}:1`}
          onChange={(expander_ratio) => patch({ expander_ratio })} />
        <div className="flex items-center justify-between border-t border-line pt-2">
          <h4 className="heading">3 バンド EQ</h4>
          {!activePreset && <span className="text-[11px] text-muted">カスタム</span>}
        </div>
        <div role="group" aria-label="EQ プリセット" className="grid grid-cols-2 gap-1">
          {EQ_PRESETS.map(([name, gains]) => (
            <button key={name} type="button" className="btn btn-quiet min-w-0 aria-pressed:bg-raised"
              aria-pressed={activePreset?.[0] === name} onClick={() => patch(gains)}>
              {name}
            </button>
          ))}
        </div>
        {EQ_BANDS
          .map(([key, label]) => (
            <Slider key={key} label={label} min={-12} max={12} step={0.5} value={source[key] ?? 0}
              display={`${formatDb(source[key] ?? 0)} dB`} onChange={(db) => patch({ [key]: db })} />
          ))}
      </div>
    </Disclosure>
  );
}

function Channel({ source, discovery }: { source: AudioSourceConfig; discovery: Discovery }) {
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
      <InputBinding source={source} />
      <div className="grid grid-cols-3 gap-1.5">
        {BUSES.map(({ bus, label, en }) => (
          <button
            key={bus}
            type="button"
            aria-pressed={source.buses[bus]}
            aria-label={`${source.name} を${label}（${en}）へ送る`}
            onClick={() =>
              patchAudio(source.id, { buses: { ...source.buses, [bus]: !source.buses[bus] } })
            }
            className="selectable rounded-md border py-1"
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
      <PluginChain source={source} discovery={discovery} />
      <div className="mt-2"><AdvancedAudio source={source} /></div>
    </li>
  );
}

function StreamLoudness() {
  const target = useStudio((s) => s.project.output.loudness_target_lufs);
  const setTarget = useStudio((s) => s.setLoudnessTarget);
  const levels = Array.from({ length: 16 }, (_, i) => -9 - i);
  if (target != null && !levels.includes(target)) levels.push(target);
  return (
    <div className="flex flex-wrap items-center justify-between gap-1 border-t border-line pt-2">
      <label className="flex min-h-8 items-center gap-2">
        <input type="checkbox" checked={target != null}
          onChange={(e) => setTarget(e.target.checked ? -14 : null)} />
        <span><span className="text-live">配信</span> 自動ラウドネス補正</span>
      </label>
      <select aria-label="配信の目標ラウドネス" className="field num !min-h-[32px] !w-auto text-xs"
        disabled={target == null} value={target ?? -14}
        onChange={(e) => setTarget(Number(e.target.value))}>
        {levels.map((level) => <option key={level} value={level}>{level} LUFS</option>)}
      </select>
    </div>
  );
}

export function AudioMatrix() {
  const discovery = usePluginCatalog();
  const epoch = useStudio(getProjectEpoch);
  const slides = useStudio(s => s.project.slides);
  const browsers = slides.flatMap(slide => slide.layers.filter(l => l.kind.kind === "browser")
    .map(layer => <tr key={JSON.stringify([epoch, slide.id, layer.id])} className="border-t border-line">
      <th scope="row" className="w-1/3 break-words pr-2 text-left font-medium">
        {layer.name}<span className="block text-xs text-muted">{slide.name}</span>
      </th>
      <td className="py-2"><BrowserAudio slide={slide.id} layer={layer.id} /></td>
    </tr>));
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
        {BUSES.map(({ bus, label, en, tone }) => (
          <div key={bus} className="flex items-center gap-2">
            <span className={`w-20 flex-none text-[11px] ${tone}`}>
              {label} <span className="text-faint">{en}</span>
            </span>
            <div className="flex-1">
              <Meter label={bus === "monitor" ? "自分バスのレベル（モニター）" : `${label}バスのレベル`} reading={meters?.[bus]} />
            </div>
          </div>
        ))}
        <StreamLoudness />
        <Detection />
        <PluginPanel discovery={discovery} />
      </div>
      {browsers.length > 0 && <div className="section">
        <table className="w-full table-fixed">
          <caption className="heading pb-2 text-left">ブラウザ音声</caption>
          <tbody>{browsers}</tbody>
        </table>
      </div>}
      {sources.length ? (
        <ul>
          {sources.map((source) => (
            <Channel key={source.id} source={source} discovery={discovery} />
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
