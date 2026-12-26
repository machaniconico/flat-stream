import {
  AppWindow,
  Camera,
  Copy,
  ChevronDown,
  ChevronUp,
  Eye,
  EyeOff,
  Film,
  Globe,
  Image,
  Lock,
  LockOpen,
  Monitor,
  Palette,
  ShieldCheck,
  Timer,
  Trash2,
  Type,
  UserRoundPlus,
  type LucideIcon,
} from "lucide-react";
import {
  useCallback,
  useEffect,
  useRef,
  useState,
} from "react";
import { isPrivacyLayer, sortByZ } from "../lib/scene";
import type { Layer } from "../lib/types";
import { currentSlide, useStudio, type NewLayerType } from "../store/studio";
import { LayerContextMenu, layerIcon, layerMoveFlags, toggleLayerTransform, type MenuAnchor } from "./LayerContextMenu";
import { CameraPickerModal } from "./CameraPickerModal";
import { WindowPickerModal } from "./WindowPickerModal";

const ADD: { type: NewLayerType; label: string; Icon: LucideIcon }[] = [
  { type: "screen", label: "画面", Icon: Monitor },
  { type: "window", label: "ウィンドウ", Icon: AppWindow },
  { type: "camera", label: "カメラ", Icon: Camera },
  { type: "image", label: "画像", Icon: Image },
  { type: "media", label: "メディア", Icon: Film },
  { type: "browser", label: "ブラウザ", Icon: Globe },
  { type: "text", label: "テキスト", Icon: Type },
  { type: "color_card", label: "カラー", Icon: Palette },
  { type: "widget", label: "ウィジェット", Icon: Timer },
  { type: "guest", label: "ゲスト", Icon: UserRoundPlus },
];

function Row({ layer, selected, menuOpen, onOpenMenu }: {
  layer: Layer;
  selected: boolean;
  menuOpen: boolean;
  onOpenMenu: (anchor: MenuAnchor) => void;
}) {
  const { selectLayer, moveLayer, deleteLayer } = useStudio.getState();
  const rowButton = useRef<HTMLButtonElement>(null);
  const Icon = layerIcon(layer);
  const { visible, locked } = layer.transform;
  return (
    <li
      className={`rounded-md border ${selected ? "selected-row" : "border-transparent"}`}
      onContextMenu={(event) => {
        event.preventDefault();
        if (rowButton.current) {
          onOpenMenu({ x: event.clientX, y: event.clientY, returnFocusTo: rowButton.current });
        }
      }}
    >
      <div className="flex items-center">
        <button
          ref={rowButton}
          type="button"
          aria-pressed={selected}
          aria-haspopup="menu"
          aria-expanded={menuOpen}
          onClick={() => selectLayer(layer.id)}
          onKeyDown={(event) => {
            if (event.key !== "ContextMenu" && !(event.shiftKey && event.key === "F10")) return;
            event.preventDefault();
            const { left, bottom } = event.currentTarget.getBoundingClientRect();
            onOpenMenu({ x: left, y: bottom, returnFocusTo: event.currentTarget });
          }}
          className="flex min-h-8 min-w-0 flex-1 items-center gap-1.5 rounded-md px-1.5 text-left hover:bg-hover"
        >
          <Icon size={14} className="flex-none text-muted" aria-hidden />
          <span className={`truncate ${visible ? "" : "text-faint line-through"}`} title={layer.name}>
            {layer.name}
          </span>
        </button>
        <button
          type="button"
          className="btn btn-quiet btn-icon min-h-8 min-w-8 pointer-coarse:min-h-11 pointer-coarse:min-w-11"
          aria-label={`${layer.name} を${visible ? "非表示にする" : "表示する"}`}
          onClick={() => toggleLayerTransform(layer.id, "visible")}
        >
          {visible ? <Eye size={16} /> : <EyeOff size={16} className="text-faint" />}
        </button>
        <button
          type="button"
          className="btn btn-quiet btn-icon min-h-8 min-w-8 pointer-coarse:min-h-11 pointer-coarse:min-w-11"
          aria-label={`${layer.name} を${locked ? "ロック解除する" : "ロックする"}`}
          aria-pressed={locked}
          onClick={() => toggleLayerTransform(layer.id, "locked")}
        >
          {locked ? <Lock size={16} className="text-select" /> : <LockOpen size={16} className="text-faint" />}
        </button>
      </div>
      {selected && (
        <div className="flex justify-end px-1 pb-1">
          <button
            type="button"
            className="btn btn-quiet btn-icon"
            aria-label={`${layer.name} を前面へ`}
            disabled={isPrivacyLayer(layer)}
            onClick={() => moveLayer(layer.id, 1)}
          >
            <ChevronUp size={14} />
          </button>
          <button
            type="button"
            className="btn btn-quiet btn-icon"
            aria-label={`${layer.name} を背面へ`}
            disabled={isPrivacyLayer(layer)}
            onClick={() => moveLayer(layer.id, -1)}
          >
            <ChevronDown size={14} />
          </button>
          <button type="button" className="btn btn-quiet btn-icon" title="ソースを複製"
            aria-label={`${layer.name} を複製`} onClick={() => void useStudio.getState().duplicateLayer(layer.id)}>
            <Copy size={14} />
          </button>
          <button
            type="button"
            className="btn btn-quiet btn-icon"
            aria-label={`${layer.name} を削除`}
            onClick={() => void deleteLayer(layer.id)}
          >
            <Trash2 size={14} />
          </button>
        </div>
      )}
    </li>
  );
}

export function LayerPanel() {
  const slide = useStudio((s) => currentSlide(s));
  const selectedId = useStudio((s) => s.selectedLayerId);
  const layers = slide ? sortByZ(slide.layers).reverse() : [];
  const [menu, setMenu] = useState<(MenuAnchor & { layerId: string; slideId: string }) | null>(null);
  const desktop = useStudio((s) => s.api.backend === "tauri");
  const [cameraPickerOpen, setCameraPickerOpen] = useState(false);
  const [windowPickerOpen, setWindowPickerOpen] = useState(false);
  const firstAddButton = useRef<HTMLButtonElement>(null);
  const closeMenu = useCallback(() => setMenu(null), []);
  const menuIndex = menu && menu.slideId === slide?.id
    ? layers.findIndex((layer) => layer.id === menu.layerId)
    : -1;
  const menuLayer = layers[menuIndex];

  useEffect(() => {
    if (menu && !menuLayer) closeMenu();
  }, [menu, menuLayer, closeMenu]);

  return (
    <>
      <aside
        aria-label="ソース"
        className="flex min-h-0 w-56 flex-none flex-col overflow-y-auto border-r border-line bg-panel max-[1023px]:w-full max-[1023px]:border-r-0 max-[1023px]:border-t"
      >
        <div className="section">
          <h2 className="heading mb-2">ソースを追加</h2>
          <div className="grid grid-cols-2 gap-1.5">
            {ADD.map(({ type, label, Icon }, index) => (
              <button
                key={type}
                ref={index === 0 ? firstAddButton : undefined}
                type="button"
                title={type === "guest" ? "URL コラボ" : undefined}
                className={`btn !justify-start !px-2 pointer-coarse:min-h-11 ${type === "guest" || type === "widget" ? "col-span-2" : ""}`}
                aria-haspopup={type === "window" || (desktop && type === "camera") ? "dialog" : undefined}
                onClick={() => {
                  if (type === "window") setWindowPickerOpen(true);
                  else if (desktop && type === "camera") setCameraPickerOpen(true);
                  else void useStudio.getState().addLayer(type);
                }}
              >
                <Icon size={14} className="text-muted" aria-hidden />
                {label}{type === "guest" && <span aria-hidden className="ml-auto text-muted">URL コラボ</span>}
              </button>
            ))}
          </div>
        </div>
        <div className="section">
          <h2 className="heading mb-2">プライバシー保護</h2>
          <button type="button" className="btn w-full justify-start px-2"
            title="不透明な目隠しを全スライドに追加"
            onClick={() => void useStudio.getState().addLayer("privacy")}>
            <ShieldCheck size={14} className="text-warn" />
            目隠し
          </button>
        </div>
        <div className="min-h-24 flex-1 overflow-y-auto p-2">
          <h2 className="heading px-1.5 pb-1">ソース一覧</h2>
          {slide && layers.length ? (
            <ul className="space-y-0.5">
              {layers.map((layer) => (
                <Row
                  key={layer.id}
                  layer={layer}
                  selected={layer.id === selectedId}
                  menuOpen={layer.id === menuLayer?.id}
                  onOpenMenu={(anchor) => {
                    useStudio.getState().selectLayer(layer.id);
                    setMenu({ ...anchor, layerId: layer.id, slideId: slide.id });
                  }}
                />
              ))}
            </ul>
          ) : (
            <p className="px-1.5 text-muted">ソースがありません。上のボタンから追加します。</p>
          )}
        </div>
      </aside>
      {cameraPickerOpen && <CameraPickerModal onClose={() => setCameraPickerOpen(false)} />}
      {windowPickerOpen && <WindowPickerModal onClose={() => setWindowPickerOpen(false)} />}
      {menu && menuLayer && (
        <LayerContextMenu
          layer={menuLayer}
          anchor={menu}
          {...layerMoveFlags(layers, menuIndex)}
          onClose={closeMenu}
          onDelete={() => {
            const row = menu.returnFocusTo.closest("li");
            const adjacentRow = row?.nextElementSibling ?? row?.previousElementSibling;
            const target = adjacentRow?.querySelector<HTMLButtonElement>('button[aria-haspopup="menu"]')
              ?? firstAddButton.current;
            closeMenu();
            void useStudio.getState().deleteLayer(menuLayer.id);
            target?.focus();
          }}
        />
      )}
    </>
  );
}
