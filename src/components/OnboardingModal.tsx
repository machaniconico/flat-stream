import { useEffect, useRef, useState } from "react";
import { PRESETS } from "../lib/studioPresets";
import { isOnAir, useStudio } from "../store/studio";
import { EngineSummary } from "./EngineSummary";
import { OptimizationPanel } from "./SettingsModal";
import { Modal, Segmented } from "./ui";

const steps = ["配信スタイル", "PC 診断", "入力と基盤"];

export function OnboardingModal({ onClose }: { onClose: () => void }) {
  const name = useStudio((s) => s.project.name);
  const current = PRESETS.find((p) => p.name === name);
  const [style, setStyle] = useState(current);
  const [step, setStep] = useState(0);
  const [error, setError] = useState(false);
  const [applyingPreset, setApplyingPreset] = useState(false);
  const heading = useRef<HTMLHeadingElement>(null);
  const pending = useStudio((s) => s.pending);
  const active = useStudio((s) => isOnAir(s.output));
  const locked = active || pending.recording || pending.streaming || pending.virtualCamera || pending.replay;
  const detecting = pending.targets || pending.videoTargets;
  const busy = applyingPreset || pending.project || (step === 2 && detecting);
  const change = style && current !== style;

  useEffect(() => {
    heading.current?.focus();
  }, [step]);

  async function next() {
    setError(false);
    if (step === 0 && change) {
      if (locked || busy) return;
      setApplyingPreset(true);
      try {
        if (!await useStudio.getState().applyPreset(style.value)) {
          setError(true);
          return;
        }
      } finally {
        setApplyingPreset(false);
      }
    }
    setStep(step + 1);
  }

  return (
    <Modal title="クイックセットアップ" onClose={() => !busy && onClose()}>
      <ol aria-label="セットアップの進行状況" className="flex flex-wrap gap-x-4 gap-y-1 border-b border-line pb-3 text-muted">
        {steps.map((label, index) => (
          <li key={label} aria-current={index === step ? "step" : undefined}
            className={index === step ? "font-semibold text-select" : undefined}>
            <span className="num mr-1">{index + 1}</span>{label}
          </li>
        ))}
      </ol>
      <h3 ref={heading} tabIndex={-1} className="my-3 text-sm font-semibold">
        {["配信スタイルを選ぶ", "PC スペックを診断して出力を調整", "入力デバイスとエンジン基盤を確認"][step]}
      </h3>
      <p role="status" className={locked ? "mb-3 text-warn" : undefined}>
        {locked && "設定を変更するには録画・配信・仮想カメラ・リプレイを停止してください。"}
      </p>
      {step === 0 && <div className="space-y-3 leading-relaxed [&_.seg]:flex-wrap">
        <Segmented label="配信スタイル" options={PRESETS} value={style?.value ?? null} disabled={locked || busy}
          onChange={(value) => {
            setStyle(PRESETS.find((p) => p.value === value));
            setError(false);
          }} />
        {change && !locked
          ? <p className="wrap-anywhere text-warn">適用すると現在のプロジェクト「{name}」を「{style.label}」の初期構成で置き換えます。</p>
          : <p className="text-muted">現在の編集内容を保ったまま、約60秒で出力設定と入力デバイスを確認できます。</p>}
        {error && <p role="alert" className="text-rec">プリセットを適用できませんでした。もう一度お試しください。</p>}
      </div>}
      {step === 1 && <OptimizationPanel active={locked} fixedGoal={style?.goal ?? "auto"} />}
      <DeviceCheck visible={step === 2} detecting={detecting} />
      <div className="mt-4 flex flex-wrap items-center justify-end gap-2 border-t border-line pt-3">
        {step > 0 && <button className="btn mr-auto" disabled={busy} onClick={() => setStep(step - 1)}>戻る</button>}
        {step < 2 && <button className="btn btn-quiet" disabled={busy} onClick={onClose}>スキップ</button>}
        {step === 2 ? <button className="btn btn-primary" disabled={busy} onClick={onClose}>完了してスタジオへ</button>
          : <button className="btn btn-primary" disabled={busy || (step === 0 && change && locked)} onClick={next}>
            {busy ? "適用中…" : step === 0 && change ? "適用して次へ" : "次へ"}
          </button>}
      </div>
    </Modal>
  );
}

function DeviceCheck({ visible, detecting }: { visible: boolean; detecting: boolean }) {
  const video = useStudio((s) => s.videoTargets.length);
  const audio = useStudio((s) => s.audioTargets.length);
  const capabilities = useStudio((s) => s.capabilities);
  return <>
    <div className="flex flex-wrap items-center justify-between gap-2">
      <p role="status" className="num">{visible && `映像ソース ${video} 件　音声ソース ${audio} 件`}</p>
      {visible && <button className="btn" disabled={detecting} onClick={() => {
        const { refreshAudioTargets, refreshVideoTargets } = useStudio.getState();
        void Promise.all([refreshAudioTargets(), refreshVideoTargets()]);
      }}>{detecting ? "検出中…" : "再検出"}</button>}
    </div>
    {visible && <>
      {(!video || !audio) && !detecting && <p className="mt-2 text-muted">入力が見つからない場合は、接続とアクセス権を確認して再検出してください。</p>}
      {capabilities ? <EngineSummary /> : <p className="mt-3 text-muted">エンジン基盤は未確認です。</p>}
    </>}
  </>;
}
