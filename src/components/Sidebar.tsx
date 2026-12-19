import { AudioLines, RadioTower, SlidersHorizontal } from "lucide-react";
import type { KeyboardEvent } from "react";
import { useStudio, type SidebarTab } from "../store/studio";
import { AudioMatrix } from "./AudioMatrix";
import { Cockpit } from "./Cockpit";
import { Inspector } from "./Inspector";

const TABS: { id: SidebarTab; label: string; Icon: typeof AudioLines }[] = [
  { id: "inspector", label: "インスペクタ", Icon: SlidersHorizontal },
  { id: "audio", label: "音声", Icon: AudioLines },
  { id: "cockpit", label: "コックピット", Icon: RadioTower },
];

export function Sidebar() {
  const tab = useStudio((s) => s.tab);
  const setTab = useStudio((s) => s.setTab);

  const onKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    const step = event.key === "ArrowRight" ? 1 : event.key === "ArrowLeft" ? -1 : 0;
    if (!step) return;
    event.preventDefault();
    const index = TABS.findIndex((t) => t.id === tab);
    const next = TABS[(index + step + TABS.length) % TABS.length]!;
    setTab(next.id);
    event.currentTarget.querySelector<HTMLElement>(`#tab-${next.id}`)?.focus();
  };

  return (
    <aside
      aria-label="詳細パネル"
      className="flex min-h-0 w-[340px] flex-none flex-col border-l border-line bg-panel max-[1023px]:w-full max-[1023px]:border-l-0 max-[1023px]:border-t"
    >
      <div role="tablist" aria-label="詳細パネル" className="flex border-b border-line" onKeyDown={onKeyDown}>
        {TABS.map(({ id, label, Icon }) => (
          <button
            key={id}
            id={`tab-${id}`}
            type="button"
            role="tab"
            aria-selected={tab === id}
            aria-controls="sidebar-panel"
            tabIndex={tab === id ? 0 : -1}
            onClick={() => setTab(id)}
            className={`flex min-h-10 flex-1 items-center justify-center gap-1.5 border-b-2 ${
              tab === id
                ? "border-select font-semibold text-select"
                : "border-transparent text-muted hover:text-ink"
            }`}
          >
            <Icon size={14} aria-hidden />
            {label}
          </button>
        ))}
      </div>
      <div
        id="sidebar-panel"
        role="tabpanel"
        aria-labelledby={`tab-${tab}`}
        className="min-h-0 flex-1 overflow-y-auto"
      >
        {tab === "inspector" ? <Inspector /> : tab === "audio" ? <AudioMatrix /> : <Cockpit />}
      </div>
    </aside>
  );
}
