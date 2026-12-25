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
  MessageSquare,
  Monitor,
  Palette,
  ShieldCheck,
  Subtitles,
  Timer,
  Trash2,
  Type,
  UserRoundPlus,
  type LucideIcon,
} from "lucide-react";
import {
  Fragment,
  useCallback,
  useEffect,
  useId,
  useLayoutEffect,
  useRef,
  useState,
  type KeyboardEvent,
} from "react";
import { createPortal } from "react-dom";
import { isPrivacyLayer, sortByZ } from "../lib/scene";
import type { Layer, LayerKindName } from "../lib/types";
import { currentSlide, useStudio, type NewLayerType } from "../store/studio";
import { WindowPickerModal } from "./WindowPickerModal";

const ICONS: Record<LayerKindName, LucideIcon> = {
  screen: Monitor,
  window: AppWindow,
  camera: Camera,
  guest: UserRoundPlus,
  image: Image,
  media: Film,
  browser: Globe,
  text: Type,
  color_card: Palette,
  widget: Timer,
  comment_pin: MessageSquare,
  subtitle_overlay: Subtitles,
};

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

function layerIcon(layer: Layer) {
  return isPrivacyLayer(layer) ? ShieldCheck : ICONS[layer.kind.kind];
}

function toggleLayerTransform(id: string, key: "visible" | "locked") {
  useStudio.getState().patchLayer(id, (layer) => ({
    ...layer,
    transform: { ...layer.transform, [key]: !layer.transform[key] },
  }));
}

type MenuAnchor = {
  x: number;
  y: number;
  rowButton: HTMLButtonElement;
};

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
          onOpenMenu({ x: event.clientX, y: event.clientY, rowButton: rowButton.current });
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
            onOpenMenu({ x: left, y: bottom, rowButton: event.currentTarget });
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
          <button type="button" className="btn btn-quiet btn-icon" title="レイヤーを複製"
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

function enabledMenuItems(menu: HTMLElement) {
  return Array.from(menu.querySelectorAll<HTMLButtonElement>('button[role="menuitem"]:enabled'));
}

function LayerContextMenu({ layer, anchor, canMoveForward, canMoveBackward, onClose, onDelete }: {
  layer: Layer;
  anchor: MenuAnchor;
  canMoveForward: boolean;
  canMoveBackward: boolean;
  onClose: () => void;
  onDelete: () => void;
}) {
  const menu = useRef<HTMLDivElement>(null);
  const labelId = useId();

  useLayoutEffect(() => {
    const element = menu.current;
    if (!element) return;
    const { width, height } = element.getBoundingClientRect();
    const inset = 8;
    element.style.left = `${Math.max(inset, Math.min(anchor.x, window.innerWidth - width - inset))}px`;
    element.style.top = `${Math.max(inset, Math.min(anchor.y, window.innerHeight - height - inset))}px`;
    element.scrollTop = 0;
    enabledMenuItems(element)[0]?.focus({ preventScroll: true });
  }, [anchor]);

  useEffect(() => {
    const rowButton = anchor.rowButton;
    const panel = rowButton.closest("aside");
    const onPointerDown = (event: PointerEvent) => {
      if (event.target instanceof Node && !menu.current?.contains(event.target)) onClose();
    };
    const dismiss = () => {
      if (menu.current?.contains(document.activeElement)) {
        rowButton.focus({ preventScroll: true });
      }
      onClose();
    };
    document.addEventListener("pointerdown", onPointerDown, true);
    window.addEventListener("resize", dismiss);
    window.addEventListener("blur", dismiss);
    panel?.addEventListener("scroll", dismiss, true);
    return () => {
      document.removeEventListener("pointerdown", onPointerDown, true);
      window.removeEventListener("resize", dismiss);
      window.removeEventListener("blur", dismiss);
      panel?.removeEventListener("scroll", dismiss, true);
    };
  }, [anchor.rowButton, onClose]);

  const returnToRow = () => {
    onClose();
    anchor.rowButton.focus({ preventScroll: true });
  };
  const onKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    if (event.key === "Tab" || event.key === "Escape") {
      // Tab continues from the row in the normal tab order.
      if (event.key === "Escape") event.preventDefault();
      returnToRow();
      return;
    }

    const items = enabledMenuItems(event.currentTarget);
    const index = items.findIndex((item) => item === document.activeElement);
    let next: number;
    switch (event.key) {
      case "Home": next = 0; break;
      case "End": next = items.length - 1; break;
      case "ArrowDown": next = (index + 1) % items.length; break;
      case "ArrowUp": next = (Math.max(index, 0) - 1 + items.length) % items.length; break;
      default: return;
    }
    event.preventDefault();
    items[next]?.focus();
  };

  const Icon = layerIcon(layer);
  const { id, name, transform: { visible, locked } } = layer;
  const { moveLayer, duplicateLayer } = useStudio.getState();
  const items = [
    {
      key: "visibility",
      label: visible ? "非表示にする" : "表示する",
      Icon: visible ? EyeOff : Eye,
      run: () => toggleLayerTransform(id, "visible"),
    },
    {
      key: "lock",
      label: locked ? "ロック解除" : "ロック",
      Icon: locked ? LockOpen : Lock,
      run: () => toggleLayerTransform(id, "locked"),
    },
    {
      key: "forward",
      label: "前面へ移動",
      Icon: ChevronUp,
      disabled: !canMoveForward,
      separatorBefore: true,
      run: () => moveLayer(id, 1),
    },
    { key: "backward", label: "背面へ移動", Icon: ChevronDown, disabled: !canMoveBackward, run: () => moveLayer(id, -1) },
    { key: "duplicate", label: "複製", Icon: Copy, run: () => void duplicateLayer(id) },
    { key: "delete", label: "削除", Icon: Trash2, destructive: true, separatorBefore: true, run: onDelete },
  ];

  return createPortal(
    <div
      ref={menu}
      role="menu"
      tabIndex={-1}
      aria-labelledby={labelId}
      onKeyDown={onKeyDown}
      onContextMenu={(event) => event.preventDefault()}
      className="layer-context-menu"
    >
      <div className="flex items-center gap-2 border-b border-line px-2 pb-1.5 pt-1 text-muted">
        <Icon size={14} className="flex-none" aria-hidden />
        <span id={labelId} className="truncate font-medium" title={name}>{name}</span>
      </div>
      {items.map(({ key, label, Icon, run, disabled, destructive, separatorBefore }) => (
        <Fragment key={key}>
          {separatorBefore && <div role="separator" className="my-1 border-t border-line-strong" />}
          <button
            type="button"
            role="menuitem"
            tabIndex={-1}
            disabled={disabled}
            className={`layer-context-menu-item ${destructive ? "text-rec" : ""}`}
            onClick={() => {
              if (key !== "delete") returnToRow();
              run();
            }}
          >
            <Icon size={14} className="flex-none" aria-hidden />
            {label}
          </button>
        </Fragment>
      ))}
    </div>,
    document.body,
  );
}

export function LayerPanel() {
  const slide = useStudio((s) => currentSlide(s));
  const selectedId = useStudio((s) => s.selectedLayerId);
  const layers = slide ? sortByZ(slide.layers).reverse() : [];
  const [menu, setMenu] = useState<(MenuAnchor & { layerId: string; slideId: string }) | null>(null);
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
        aria-label="レイヤー"
        className="flex min-h-0 w-56 flex-none flex-col overflow-y-auto border-r border-line bg-panel max-[1023px]:w-full max-[1023px]:border-r-0 max-[1023px]:border-t"
      >
        <div className="section">
          <h2 className="heading mb-2">レイヤーを追加</h2>
          <div className="grid grid-cols-2 gap-1.5">
            {ADD.map(({ type, label, Icon }, index) => (
              <button
                key={type}
                ref={index === 0 ? firstAddButton : undefined}
                type="button"
                title={type === "guest" ? "URL コラボ" : undefined}
                className={`btn !justify-start !px-2 pointer-coarse:min-h-11 ${type === "guest" || type === "widget" ? "col-span-2" : ""}`}
                aria-haspopup={type === "window" ? "dialog" : undefined}
                onClick={() => {
                  if (type === "window") setWindowPickerOpen(true);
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
          <h2 className="heading px-1.5 pb-1">レイヤー一覧</h2>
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
            <p className="px-1.5 text-muted">レイヤーがありません。上のボタンから追加します。</p>
          )}
        </div>
      </aside>
      {windowPickerOpen && <WindowPickerModal onClose={() => setWindowPickerOpen(false)} />}
      {menu && menuLayer && (
        <LayerContextMenu
          layer={menuLayer}
          anchor={menu}
          canMoveForward={!isPrivacyLayer(menuLayer) && menuIndex > 0 && !isPrivacyLayer(layers[menuIndex - 1]!)}
          canMoveBackward={!isPrivacyLayer(menuLayer) && menuIndex < layers.length - 1}
          onClose={closeMenu}
          onDelete={() => {
            const row = menu.rowButton.closest("li");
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
