import { useEffect, useLayoutEffect, useRef, type RefObject } from "react";
import { Volume2, VolumeX } from "lucide-react";
import { formatDb } from "../lib/format";
import { clamp } from "../lib/scene";
import type { AudioSourceConfig, AudioPluginSlot, AudioPluginSlotStatus } from "../lib/types";
import { useStudio } from "../store/studio";
import { Meter } from "./AudioMatrix";

const openAudio = () => useStudio.getState().setTab("audio");

function PluginFault({ source, slot, status, mute }: {
  source: AudioSourceConfig;
  slot: AudioPluginSlot;
  status: AudioPluginSlotStatus;
  mute: RefObject<HTMLButtonElement | null>;
}) {
  const pending = useStudio((s) => s.pluginPending);
  const error = useStudio((s) => s.pluginError);
  const control = useRef<HTMLButtonElement>(null);
  const unavailable = !!pending || !status.canRestart;
  const repeated = source.plugin_chain?.some((s) => s.id !== slot.id && s.name === slot.name);
  const suffix = repeated ? ` (${slot.id})` : "";
  useLayoutEffect(() => {
    const button = control.current;
    return () => {
      if (button === document.activeElement) mute.current?.focus();
    };
  }, [mute]);
  return (
    <div className="flex min-w-0 flex-wrap items-center gap-1 py-1 text-xs">
      <span className="min-w-0 font-medium [overflow-wrap:anywhere]">{slot.name}</span>
      <span className="text-warn">プラグイン応答停止（バイパス中）</span>
      <button
        ref={control}
        type="button"
        className="btn shrink-0 aria-disabled:cursor-not-allowed aria-disabled:text-faint"
        aria-label={`${source.name} / ${slot.name}${suffix} のプラグインホストを再起動`}
        aria-disabled={unavailable}
        onClick={() => {
          if (!unavailable) void useStudio.getState().restartPlugin(source.id, slot.id);
        }}
      >再起動</button>
      {error?.sourceId === source.id && error.slotId === slot.id && (
        <span className="text-warn">プラグインホストを再起動できませんでした</span>
      )}
    </div>
  );
}

function MixerChannel({ source }: { source: AudioSourceConfig }) {
  const mute = useRef<HTMLButtonElement>(null);
  const plugins = useStudio((s) => s.pluginStatus);
  const reading = useStudio((s) => s.meters?.sources[source.id]);
  const { patchAudio } = useStudio.getState();
  const label = `ミキサー: ${source.name}`;
  const offset = source.sync_offset_ms ?? 0;
  const eqActive = [source.eq_low_db, source.eq_mid_db, source.eq_high_db].some((db) => (db ?? 0) !== 0);
  const badgeText = [offset > 0 && `${offset} ms`, eqActive && "EQ"].filter(Boolean).join(" · ");
  const gain = `${formatDb(source.gain_db)} dB`;

  return (
    <li className="flex items-center gap-2 border-b border-line px-3 py-1 last:border-b-0">
      <button
        type="button"
        ref={mute}
        className="btn btn-quiet btn-icon"
        aria-label={`${label} をミュート`}
        aria-pressed={source.muted}
        onClick={() => patchAudio(source.id, { muted: !source.muted })}
      >
        {source.muted ? <VolumeX size={15} className="text-rec" aria-hidden /> : <Volume2 size={15} aria-hidden />}
      </button>
      <div className="min-w-0 flex-1">
        <div className="flex items-center gap-2">
          <span className="min-w-0 flex-1 truncate text-xs font-medium" title={source.name}>{source.name}</span>
          {badgeText && (
            <span data-testid={`dock-dsp-badge-${source.id}`} aria-label={`${source.name} の補正: ${badgeText}`}
              className="num flex-none rounded border border-line bg-raised px-1 text-[10px] text-muted">
              {badgeText}
            </span>
          )}
          <div className={badgeText ? "w-2/5 min-w-0" : "w-3/5 min-w-0"}>
            <Meter label={`${label} のレベル`} reading={reading} />
          </div>
        </div>
        <div className="flex items-center gap-2">
          <input
            type="range"
            className="h-6 min-w-0 flex-1"
            min={-60}
            max={12}
            step={0.5}
            value={clamp(source.gain_db, -60, 12)}
            aria-label={`${label} の音量`}
            aria-valuetext={gain}
            title="ダブルクリックで 0 dB に戻す"
            onChange={(event) => patchAudio(source.id, { gain_db: event.currentTarget.valueAsNumber })}
            onDoubleClick={() => patchAudio(source.id, { gain_db: 0 })}
          />
          <span className="num w-14 flex-none text-right text-[11px]">{gain}</span>
        </div>
        {source.plugin_chain?.length ? (
          <div aria-live="polite">
            {source.plugin_chain.map((slot) => {
              const row = plugins?.slots.find((s) => s.sourceId === source.id && s.slotId === slot.id);
              if (!slot.enabled || !row || (row.state !== "bypassed_timeout" && row.state !== "bypassed_crashed")) return null;
              return <PluginFault key={slot.id} source={source} slot={slot} status={row} mute={mute} />;
            })}
          </div>
        ) : null}
      </div>
    </li>
  );
}

export function AudioDock() {
  useEffect(() => useStudio.getState().watchPlugins(), []);
  const sources = useStudio((s) => s.project.audio_sources);
  const audioActive = useStudio((s) => s.tab === "audio");

  return (
    <section
      aria-label="音声ミキサー"
      className="min-w-0 flex-none border-t border-line bg-panel min-[1280px]:w-[320px] min-[1280px]:border-t-0 min-[1280px]:border-l"
    >
      <header className="flex items-center justify-between gap-2 border-b border-line px-3 py-1.5">
        <h2 className="heading">音声ミキサー</h2>
        <button type="button" className="btn btn-quiet text-[11px]" aria-pressed={audioActive} onClick={openAudio}>
          詳細
        </button>
      </header>
      {sources.length ? (
        <ul className="max-h-[116px] overflow-y-auto">
          {sources.map((source) => <MixerChannel key={source.id} source={source} />)}
        </ul>
      ) : (
        <div className="flex flex-wrap items-center justify-between gap-2 px-3 py-2">
          <p className="text-xs text-muted">音声ソースがありません。</p>
          <button type="button" className="btn text-[11px]" onClick={openAudio}>音声設定を開く</button>
        </div>
      )}
    </section>
  );
}
