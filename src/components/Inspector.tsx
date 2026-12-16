import { Frame, MousePointerClick, ShieldCheck } from "lucide-react";
import { isPrivacyLayer, needsNonAsciiGlyphs } from "../lib/scene";
import type { Layer, LayerKind, Transform } from "../lib/types";
import { currentSlide, useStudio } from "../store/studio";
import { NumberField, Slider } from "./ui";

const KIND_LABEL: Record<LayerKind["kind"], string> = {
  screen: "画面キャプチャ",
  window: "ウィンドウ",
  camera: "カメラ",
  image: "画像",
  text: "テキスト",
  color_card: "カラーカード",
  comment_pin: "コメントピン",
  subtitle_overlay: "字幕",
};

const hexColor = (value: string) => (/^#[0-9a-f]{6}$/i.test(value) ? value : "#000000");

function ColorInput({ value, onChange }: { value: string; onChange: (value: string) => void }) {
  return (
    <label className="flex items-center gap-2">
      <span className="label !mb-0">色</span>
      <input
        type="color"
        value={hexColor(value)}
        onChange={(event) => onChange(event.target.value)}
        className="h-7 w-10 cursor-pointer rounded-md border border-line bg-obsidian"
      />
      <span className="num text-[11px] text-muted">{value}</span>
    </label>
  );
}

function KindEditor({ layer }: { layer: Layer }) {
  const comments = useStudio((s) => s.project.comments);
  const backend = useStudio((s) => s.api.backend);
  const setKind = (kind: LayerKind) =>
    useStudio.getState().patchLayer(layer.id, (l) => ({ ...l, kind }));
  const { kind } = layer;

  switch (kind.kind) {
    case "screen":
    case "camera": {
      const value = kind.kind === "screen" ? kind.source_id : kind.device_id;
      return (
        <label className="block">
          <span className="label">ソース</span>
          <select
            className="field"
            value={value}
            onChange={(event) =>
              setKind(
                kind.kind === "screen"
                  ? { ...kind, source_id: event.target.value }
                  : { ...kind, device_id: event.target.value },
              )
            }
          >
            {Array.from(new Set(["screen-0", "camera-0", "color-bars", value])).map((id) => (
              <option key={id} value={id}>
                {id}
              </option>
            ))}
          </select>
        </label>
      );
    }
    case "window":
      return (
        <label className="block">
          <span className="label">ウィンドウタイトル</span>
          <input
            className="field"
            value={kind.title}
            onChange={(event) => setKind({ ...kind, title: event.target.value })}
          />
        </label>
      );
    case "image":
      return (
        <label className="block">
          <span className="label">画像パス</span>
          <input
            className="field"
            value={kind.path}
            onChange={(event) => setKind({ ...kind, path: event.target.value })}
          />
        </label>
      );
    case "text":
      return (
        <div className="space-y-2">
          <label className="block">
            <span className="label">テキスト</span>
            <textarea
              className="field"
              rows={2}
              value={kind.text}
              onChange={(event) => setKind({ ...kind, text: event.target.value })}
            />
          </label>
          {backend === "tauri" && needsNonAsciiGlyphs(kind.text) && (
            <p role="status" className="text-[11px] text-warn">
              出力では日本語が □ になります。
            </p>
          )}
          <div className="grid grid-cols-2 items-end gap-2">
            <NumberField
              label="文字サイズ"
              value={kind.font_size}
              min={1}
              max={1024}
              onCommit={(font_size) => setKind({ ...kind, font_size })}
            />
            <ColorInput value={kind.color} onChange={(color) => setKind({ ...kind, color })} />
          </div>
        </div>
      );
    case "color_card":
      return <ColorInput value={kind.color} onChange={(color) => setKind({ ...kind, color })} />;
    case "comment_pin":
      return (
        <label className="block">
          <span className="label">表示するコメント（ピン留め中のみ画面に出ます）</span>
          <select
            className="field"
            value={kind.comment_id}
            onChange={(event) => {
              const comment = comments.find((c) => c.id === event.target.value);
              if (!comment) return;
              const { id: comment_id, author, message } = comment;
              setKind({ kind: "comment_pin", comment_id, author, message });
            }}
          >
            {!comments.some((c) => c.id === kind.comment_id) && (
              <option value={kind.comment_id}>{kind.message}</option>
            )}
            {comments.map((c) => (
              <option key={c.id} value={c.id}>
                {c.author}: {c.message}
              </option>
            ))}
          </select>
        </label>
      );
    case "subtitle_overlay":
      return (
        <label className="block">
          <span className="label">待機中の字幕（ライブ字幕が優先されます）</span>
          <textarea
            className="field"
            rows={2}
            value={kind.text}
            onChange={(event) => setKind({ ...kind, text: event.target.value })}
          />
        </label>
      );
  }
}

function LayerForm({ layer }: { layer: Layer }) {
  const patch = (value: Partial<Transform>) =>
    useStudio.getState().patchLayer(layer.id, (l) => ({
      ...l,
      transform: { ...l.transform, ...value },
    }));
  const t = layer.transform;
  const privacy = isPrivacyLayer(layer);

  return (
    <div>
      <div className="section space-y-2">
        <label className="block">
          <span className="label">{KIND_LABEL[layer.kind.kind]} の名前</span>
          <input
            className="field"
            value={layer.name}
            onChange={(event) =>
              useStudio
                .getState()
                .patchLayer(layer.id, (l) => ({ ...l, name: event.target.value }))
            }
          />
        </label>
        {privacy && (
          <p className="flex gap-2 rounded-md border border-warn/35 p-2 text-[11px] text-warn">
            <ShieldCheck size={14} className="mt-0.5 flex-none" />
            不透明のまま全スライドの最前面を覆います。位置とサイズは全スライド共通です。
          </p>
        )}
      </div>
      <div className="section">
        <h3 className="heading mb-2">位置とサイズ</h3>
        <div className="grid grid-cols-2 gap-2">
          <NumberField label="X" value={t.x} disabled={t.locked} onCommit={(x) => patch({ x })} />
          <NumberField label="Y" value={t.y} disabled={t.locked} onCommit={(y) => patch({ y })} />
          <NumberField label="幅" value={t.width} min={1} disabled={t.locked} onCommit={(width) => patch({ width })} />
          <NumberField label="高さ" value={t.height} min={1} disabled={t.locked} onCommit={(height) => patch({ height })} />
        </div>
      </div>
      {!privacy && (
        <>
          <div className="section space-y-2">
            <h3 className="heading">見た目</h3>
            <Slider
              label="不透明度"
              value={Math.round(t.opacity * 100)}
              min={0}
              max={100}
              display={`${Math.round(t.opacity * 100)}%`}
              onChange={(value) => patch({ opacity: value / 100 })}
            />
            <Slider
              label="角丸"
              value={t.corner_radius}
              min={0}
              max={200}
              display={`${Math.round(t.corner_radius)} px`}
              onChange={(corner_radius) => patch({ corner_radius })}
            />
            <Slider
              label="ぼかし（このレイヤーの中身）"
              value={t.blur_radius}
              min={0}
              max={128}
              display={`${Math.round(t.blur_radius)} px`}
              onChange={(blur_radius) => patch({ blur_radius })}
            />
          </div>
          <div className="section">
            <h3 className="heading mb-2">クロップ</h3>
            <div className="grid grid-cols-2 gap-x-3 gap-y-2">
              {(
                [
                  ["left", "左"],
                  ["right", "右"],
                  ["top", "上"],
                  ["bottom", "下"],
                ] as const
              ).map(([side, label]) => (
                <Slider
                  key={side}
                  label={label}
                  value={Math.round(t.crop[side] * 100)}
                  min={0}
                  max={90}
                  display={`${Math.round(t.crop[side] * 100)}%`}
                  onChange={(value) => patch({ crop: { ...t.crop, [side]: value / 100 } })}
                />
              ))}
            </div>
          </div>
          <div className="section">
            <h3 className="heading mb-2">内容</h3>
            <KindEditor layer={layer} />
          </div>
        </>
      )}
    </div>
  );
}

export function Inspector() {
  const layer = useStudio((s) =>
    currentSlide(s)?.layers.find((l) => l.id === s.selectedLayerId),
  );
  const autoReframe = useStudio((s) => s.project.dual_canvas.auto_reframe);
  if (layer) return <LayerForm key={layer.id} layer={layer} />;
  return (
    <div>
      <section aria-labelledby="inspector-layer" className="p-3">
        <h3 id="inspector-layer" className="heading mb-2">
          レイヤー
        </h3>
        <div className="flex flex-col items-center gap-2 rounded-md border border-dashed border-line-strong px-3 py-5 text-center text-muted">
          <MousePointerClick size={18} aria-hidden />
          <p>キャンバスかレイヤー一覧でレイヤーを選ぶと、座標や見た目を編集できます。</p>
        </div>
      </section>
      <section aria-labelledby="inspector-canvas" className="border-t-8 border-obsidian">
        <h3
          id="inspector-canvas"
          className="flex items-center gap-2 border-b border-line bg-raised px-3 py-2 text-[12px] font-semibold text-ink"
        >
          <Frame size={14} aria-hidden />
          キャンバス全体の設定
        </h3>
        <div className="section">
          <h4 className="heading mb-2">縦 9:16 の作り方</h4>
          <label className="flex items-start gap-2">
            <input
              type="checkbox"
              className="mt-[3px] flex-none"
              checked={autoReframe}
              onChange={(event) => useStudio.getState().setAutoReframe(event.target.checked)}
            />
            <span>自動リフレーム（中央を切り抜いて全面表示）</span>
          </label>
        </div>
      </section>
    </div>
  );
}
