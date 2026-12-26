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
  useEffect,
  useId,
  useLayoutEffect,
  useRef,
  type KeyboardEvent,
} from "react";
import { createPortal } from "react-dom";
import { isPrivacyLayer } from "../lib/scene";
import type { Layer, LayerKindName } from "../lib/types";
import { useStudio } from "../store/studio";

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

export function layerIcon(layer: Layer) {
  return isPrivacyLayer(layer) ? ShieldCheck : ICONS[layer.kind.kind];
}

export function toggleLayerTransform(id: string, key: "visible" | "locked") {
  useStudio.getState().patchLayer(id, (layer) => ({
    ...layer,
    transform: { ...layer.transform, [key]: !layer.transform[key] },
  }));
}

export type MenuAnchor = {
  x: number;
  y: number;
  returnFocusTo: HTMLElement;
};

// Layer lists are ordered from front to back.
export function layerMoveFlags(layers: Layer[], index: number) {
  const layer = layers[index];
  const front = layers[index - 1];
  const movable = !!layer && !isPrivacyLayer(layer);
  return {
    canMoveForward: movable && !!front && !isPrivacyLayer(front),
    canMoveBackward: movable && index < layers.length - 1,
  };
}

function enabledMenuItems(menu: HTMLElement) {
  return Array.from(menu.querySelectorAll<HTMLButtonElement>('button[role="menuitem"]:enabled'));
}

export function LayerContextMenu({ layer, anchor, canMoveForward, canMoveBackward, onClose, onDelete }: {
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
    const { returnFocusTo } = anchor;
    const panel = returnFocusTo.closest("aside");
    const onPointerDown = (event: PointerEvent) => {
      if (event.target instanceof Node && !menu.current?.contains(event.target)) onClose();
    };
    const dismiss = () => {
      if (menu.current?.contains(document.activeElement)) {
        returnFocusTo.focus({ preventScroll: true });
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
  }, [anchor.returnFocusTo, onClose]);

  const closeAndRestoreFocus = () => {
    onClose();
    anchor.returnFocusTo.focus({ preventScroll: true });
  };
  const onKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    if (event.key === "Tab" || event.key === "Escape") {
      // Tab continues from the trigger in the normal tab order.
      if (event.key === "Escape") event.preventDefault();
      closeAndRestoreFocus();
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
              if (key !== "delete") closeAndRestoreFocus();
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
