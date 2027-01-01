import { ChevronRight, X } from "lucide-react";
import { suspendPreview } from "./usePreviewSurface";
import { useEffect, useLayoutEffect, useId, useRef, useState, type ReactNode } from "react";

export function Segmented<T extends string>({
  label,
  value,
  options,
  onChange,
  disabled,
  focusFirst,
}: {
  label: string;
  value: T | null;
  options: { value: T; label: string }[];
  onChange: (value: T) => void;
  disabled?: boolean;
  focusFirst?: boolean;
}) {
  return (
    <div className="seg" role="group" aria-label={label}>
      {options.map((option, index) => (
        <button
          key={option.value}
          type="button"
          aria-pressed={value === option.value}
          disabled={disabled}
          data-autofocus={focusFirst && index === 0 ? true : undefined}
          onClick={() => onChange(option.value)}
        >
          {option.label}
        </button>
      ))}
    </div>
  );
}

export function RecordingTracks({ mask = 1, onChange, output = false }: {
  mask?: number;
  onChange: (mask: number) => void;
  output?: boolean;
}) {
  return (
    <fieldset className="col-span-full min-w-0">
      <legend className="label">{output ? "録画オーディオトラック（マルチトラック録画）" : "録画トラック"}</legend>
      <div className="grid grid-cols-6 gap-2 pointer-coarse:grid-cols-3 max-[480px]:grid-cols-3">
        {[1, 2, 3, 4, 5, 6].map((track) => {
          const bit = 1 << (track - 1);
          const required = output && mask === bit;
          return (
            <button key={track} type="button" aria-label={`Track ${track}`}
              aria-pressed={Boolean(mask & bit)} aria-disabled={required}
              className="btn min-h-[28px] px-0 aria-pressed:underline pointer-coarse:min-h-11"
              onClick={() => { if (!required) onChange(mask ^ bit); }}>
              {output ? `Track ${track}` : track}
            </button>
          );
        })}
      </div>
      <p className="mt-1 text-xs text-muted">{output ? "1つ以上選択してください。" :
        mask ? "録画バスと出力設定で有効なトラックに送ります。" : "この音源は録画されません。"}</p>
    </fieldset>
  );
}

const PILL_DOT = {
  idle: "bg-faint",
  wait: "bg-select",
  on: "bg-mon",
  warn: "bg-warn",
} as const;

/** 色だけに頼らないよう、点と必ず文言を組にする */
export function StatusPill({ tone, children }: { tone: keyof typeof PILL_DOT; children: string }) {
  return (
    <span className="flex min-w-0 items-center gap-1.5 text-[11px] text-muted" title={children}>
      <span aria-hidden="true" className={`size-1.5 flex-none rounded-full ${PILL_DOT[tone]}`} />
      <span className="num min-w-0 [overflow-wrap:anywhere]">{children}</span>
    </span>
  );
}

/** 閉じている間も中身は保持する(入力途中の値を失わない) */
export function Disclosure({
  title,
  status,
  children,
  notice,
  defaultOpen = false,
  unmountOnClose = false,
  accessibleName,
  triggerRef,
}: {
  title: string;
  status: ReactNode;
  children: ReactNode;
  /** 閉じていても見せる内容(エラーや直近の結果) */
  notice?: ReactNode;
  defaultOpen?: boolean;
  unmountOnClose?: boolean;
  accessibleName?: string;
  triggerRef?: React.RefObject<HTMLButtonElement | null>;
}) {
  const [open, setOpen] = useState(defaultOpen);
  const id = useId();
  return (
    <div className="rounded-md border border-line">
      <div className="flex items-center gap-2 pr-2">
        <button
          type="button"
          id={accessibleName ? `${id}-trigger` : undefined}
          ref={triggerRef}
          aria-label={accessibleName}
          aria-expanded={open}
          aria-controls={id}
          onClick={(event) => {
            if (accessibleName && open && document.getElementById(id)?.contains(document.activeElement)) {
              event.currentTarget.focus();
            }
            setOpen(!open);
          }}
          className="flex min-h-[30px] flex-none items-center gap-1 rounded-md pr-2 pl-1.5 font-medium hover:bg-raised"
        >
          <ChevronRight
            size={13}
            aria-hidden="true"
            className={`text-faint transition-transform duration-150 ${open ? "rotate-90" : ""}`}
          />
          {title}
        </button>
        <div className="flex min-w-0 flex-1 justify-end">{status}</div>
      </div>
      {notice}
      <div id={id} role={accessibleName ? "region" : undefined}
        aria-labelledby={accessibleName ? `${id}-trigger` : undefined} hidden={!open} className="border-t border-line p-2">
        {(open || !unmountOnClose) && children}
      </div>
    </div>
  );
}

/** Enter か blur で確定。不正値は元に戻す */
export function NumberField({
  label,
  value,
  onCommit,
  min = -100000,
  max = 100000,
  disabled,
  id: suppliedId,
  integer,
  valueText,
  automatic,
  onClear,
  invalid,
  describedBy,
}: {
  label: string;
  value: number | undefined;
  id?: string;
  integer?: boolean;
  valueText?: string;
  automatic?: number;
  onClear?: () => void;
  invalid?: boolean;
  describedBy?: string;
  onCommit: (value: number) => void;
  min?: number;
  max?: number;
  disabled?: boolean;
}) {
  const [draft, setDraft] = useState<string | null>(null);
  const fallbackId = useId();
  const id = suppliedId ?? fallbackId;
  const commit = () => {
    if (draft === null) return;
    const text = draft.trim();
    const next = Number(text);
    if (!text) onClear?.();
    else if (integer ? /^-?\d+$/.test(text) : Number.isFinite(next)) {
      onCommit(Math.min(max, Math.max(min, next)));
    }
    setDraft(null);
  };
  return (
    <div className="min-w-0">
      <label className="label" htmlFor={id}>
        {label}
      </label>
      <input
        id={id}
        className="field num"
        aria-valuetext={valueText}
        inputMode={integer ? "numeric" : "decimal"}
        aria-invalid={invalid}
        aria-describedby={describedBy}
        placeholder={automatic === undefined ? undefined : disabled ? "指定不可" : `自動 (${automatic})`}
        disabled={disabled}
        value={draft ?? (value === undefined ? "" : String(Math.round(value * 10) / 10))}
        onChange={(event) => setDraft(event.target.value)}
        onBlur={commit}
        onKeyDown={(event) => {
          if (event.key === "Enter") commit();
          if (event.key === "Escape") {
            if (integer && draft !== null) event.stopPropagation();
            setDraft(null);
          }
        }}
      />
    </div>
  );
}

export function Slider({
  prefix,
  label,
  value,
  min,
  max,
  step = 1,
  display,
  onChange,
}: {
  prefix?: string;
  label: string;
  value: number;
  min: number;
  max: number;
  step?: number;
  display: string;
  onChange: (value: number) => void;
}) {
  const id = useId();
  return (
    <div>
      <div className="flex items-baseline justify-between">
        <span className="label">
          {prefix && `${prefix} `}<label htmlFor={id}>{label}</label>
        </span>
        <span className="num text-[11px] text-muted">{display}</span>
      </div>
      <input
        id={id}
        type="range"
        aria-label={prefix ? `${prefix} ${label}` : undefined}
        min={min}
        max={max}
        step={step}
        value={value}
        aria-valuetext={display}
        onChange={(event) => onChange(Number(event.target.value))}
      />
    </div>
  );
}

export function Modal({
  title,
  onClose,
  children,
  fixedControls = false,
}: {
  title: string;
  onClose: () => void;
  children: ReactNode;
  fixedControls?: boolean | "compact";
}) {
  const ref = useRef<HTMLDivElement>(null);
  useLayoutEffect(suspendPreview, []);
  const titleId = useId();
  const close = useRef(onClose);
  close.current = onClose;

  useEffect(() => {
    const previous = document.activeElement as HTMLElement | null;
    const panel = ref.current!;
    const focusable = () =>
      Array.from(
        panel.querySelectorAll<HTMLElement>(
          "button:not(:disabled), input:not(:disabled), select:not(:disabled), textarea:not(:disabled), [tabindex='0']:not(:disabled)",
        ),
      );
    (panel.querySelector<HTMLElement>("[data-autofocus]") ?? focusable()[0])?.focus();
    const onKey = (event: KeyboardEvent) => {
      if (event.isComposing || event.keyCode === 229) return;
      if (event.key === "Escape") close.current();
      if (event.key !== "Tab") return;
      const items = focusable();
      const first = items[0];
      const last = items.at(-1);
      if (event.shiftKey && document.activeElement === first) {
        event.preventDefault();
        last?.focus();
      } else if (!event.shiftKey && document.activeElement === last) {
        event.preventDefault();
        first?.focus();
      }
    };
    document.addEventListener("keydown", onKey);
    return () => {
      document.removeEventListener("keydown", onKey);
      previous?.focus();
    };
  }, []);

  return (
    <div
      className="fixed inset-0 z-40 grid place-items-center bg-black/65 p-4"
      onPointerDown={(event) => event.target === event.currentTarget && onClose()}
    >
      <div
        ref={ref}
        role="dialog"
        aria-modal="true"
        aria-labelledby={titleId}
        className="enter flex min-w-0 max-h-[90vh] w-full max-w-lg flex-col rounded-lg border border-line-strong bg-panel shadow-2xl shadow-black/60"
      >
        <header className="flex items-center justify-between border-b border-line px-4 py-2.5">
          <h2 id={titleId} className="text-sm font-semibold">
            {title}
          </h2>
          <button type="button" className="btn btn-quiet btn-icon pointer-coarse:min-h-11 pointer-coarse:min-w-11" aria-label="閉じる" onClick={onClose}>
            <X size={16} />
          </button>
        </header>
        <div className={fixedControls
          ? `flex min-h-0 flex-col p-4 ${fixedControls === "compact" ? "max-sm:p-2" : "h-[min(90vh,60rem)]"}`
          : "overflow-y-auto p-4"}>
          {children}
        </div>
      </div>
    </div>
  );
}
