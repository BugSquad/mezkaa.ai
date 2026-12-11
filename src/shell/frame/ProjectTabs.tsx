import { useEffect, useRef, useState } from "react";
import type { TabId } from "./tabs";
import type { Dot } from "./strip";
import { dropIndex, shiftFor } from "./tabDrag";

// Pointer movement (px) before a press on a tab becomes a drag; less is a click.
const DRAG_THRESHOLD = 5;
const TAB_GAP = 2;

interface ProjectTabsProps {
  projects: { id: number; name: string }[];
  open: number[];
  active: TabId;
  dots: Record<number, { tone: Dot; title: string }>;
  onActivate: (id: TabId) => void;
  onHide: (id: number) => void;
  onOpen: (id: number) => void;
  onMove: (id: number, toIndex: number) => void;
}

interface Press {
  id: number;
  from: number;
  startX: number;
  centers: number[];
  width: number;
  dragging: boolean;
}

interface DragView {
  id: number;
  from: number;
  to: number;
  dx: number;
  shift: number;
}

const FALLBACK = { tone: "grey" as Dot, title: "Idle" };

export default function ProjectTabs({ projects, open, active, dots, onActivate, onHide, onOpen, onMove }: ProjectTabsProps) {
  const [menu, setMenu] = useState(false);
  const [drag, setDrag] = useState<DragView | null>(null);
  const press = useRef<Press | null>(null);
  const scrollRef = useRef<HTMLDivElement>(null);
  const plusRef = useRef<HTMLDivElement>(null);

  const byId = new Map(projects.map((p) => [p.id, p]));
  const shown = open.filter((id) => byId.has(id));
  const hidden = projects.filter((p) => !open.includes(p.id));
  const hiddenRed = hidden.some((p) => dots[p.id]?.tone === "red");
  const dotOf = (id: number) => dots[id] ?? FALLBACK;

  // Scroll the active tab into view when it becomes active.
  useEffect(() => {
    if (typeof active !== "number") return;
    const el = scrollRef.current?.querySelector(`[data-tab-id="${active}"]`);
    if (el && typeof (el as HTMLElement).scrollIntoView === "function") {
      (el as HTMLElement).scrollIntoView({ block: "nearest", inline: "nearest" });
    }
  }, [active]);

  // The menu closes on Escape and on a press outside it.
  useEffect(() => {
    if (!menu) return;
    const key = (e: KeyboardEvent) => { if (e.key === "Escape") setMenu(false); };
    const down = (e: PointerEvent) => {
      if (plusRef.current && !plusRef.current.contains(e.target as Node)) setMenu(false);
    };
    document.addEventListener("keydown", key);
    document.addEventListener("pointerdown", down);
    return () => {
      document.removeEventListener("keydown", key);
      document.removeEventListener("pointerdown", down);
    };
  }, [menu]);

  function cancelDrag() {
    press.current = null;
    setDrag(null);
  }

  // Escape mid-press cancels the drag.
  useEffect(() => {
    const key = (e: KeyboardEvent) => { if (e.key === "Escape" && press.current) cancelDrag(); };
    window.addEventListener("keydown", key);
    return () => window.removeEventListener("keydown", key);
  }, []);

  function onTabDown(e: React.PointerEvent<HTMLDivElement>, id: number, from: number) {
    if (e.button !== 0) return;
    if ((e.target as HTMLElement).closest(".tabs-x")) return;
    const row = scrollRef.current;
    if (!row) return;
    const els = Array.from(row.querySelectorAll<HTMLElement>("[data-tab-id]"));
    const rects = els.map((el) => el.getBoundingClientRect());
    press.current = {
      id,
      from,
      startX: e.clientX,
      centers: rects.map((r) => r.left + r.width / 2),
      width: (rects[from]?.width ?? 0) + TAB_GAP,
      dragging: false,
    };
    e.currentTarget.setPointerCapture?.(e.pointerId);
  }

  function onTabMove(e: React.PointerEvent<HTMLDivElement>) {
    const p = press.current;
    if (!p) return;
    // No button down: the release happened where no pointerup reached us.
    if (e.buttons === 0) {
      cancelDrag();
      return;
    }
    const dx = e.clientX - p.startX;
    if (!p.dragging) {
      if (Math.abs(dx) < DRAG_THRESHOLD) return;
      p.dragging = true;
    }
    setDrag({ id: p.id, from: p.from, to: dropIndex(p.centers, p.from, dx), dx, shift: p.width });
  }

  function onTabUp(e: React.PointerEvent<HTMLDivElement>) {
    const p = press.current;
    press.current = null;
    if (!p) return;
    if (!p.dragging) {
      onActivate(p.id);
      return;
    }
    const to = dropIndex(p.centers, p.from, e.clientX - p.startX);
    setDrag(null);
    if (to !== p.from) onMove(p.id, to);
  }

  function onTabLost() {
    // Capture lost without a pointerup (pointerup clears the press first).
    if (press.current) cancelDrag();
  }

  return (
    <div className="tabs-row" role="tablist">
      <div
        className={`tabs-tab tabs-pin${active === "all" ? " on" : ""}`}
        role="tab"
        aria-selected={active === "all"}
        tabIndex={0}
        title="Pinned"
        onClick={() => onActivate("all")}
        onKeyDown={(e) => { if (e.key === "Enter" || e.key === " ") { e.preventDefault(); onActivate("all"); } }}
      >
        📌 All
      </div>
      <div className="tabs-scroll" ref={scrollRef}>
        {shown.map((id, i) => {
          const name = byId.get(id)!.name;
          const d = dotOf(id);
          const isDragged = drag?.id === id;
          let transform: string | undefined;
          if (drag) {
            if (isDragged) transform = `translateX(${drag.dx}px)`;
            else {
              const s = shiftFor(i, drag.from, drag.to, drag.shift);
              if (s !== 0) transform = `translateX(${s}px)`;
            }
          }
          return (
            <div
              key={id}
              data-tab-id={id}
              className={`tabs-tab${active === id ? " on" : ""}${isDragged ? " dragging" : ""}`}
              role="tab"
              aria-selected={active === id}
              tabIndex={0}
              title={name}
              style={transform ? { transform } : undefined}
              onPointerDown={(e) => onTabDown(e, id, i)}
              onPointerMove={onTabMove}
              onPointerUp={onTabUp}
              onPointerCancel={cancelDrag}
              onLostPointerCapture={onTabLost}
              onKeyDown={(e) => { if (e.target === e.currentTarget && (e.key === "Enter" || e.key === " ")) { e.preventDefault(); onActivate(id); } }}
            >
              <span className={`tabs-dot ${d.tone}`} title={d.title} />
              <span className="tabs-name">{name}</span>
              <button
                className="tabs-x"
                aria-label={`Hide ${name}`}
                onPointerDown={(e) => e.stopPropagation()}
                onClick={(e) => { e.stopPropagation(); onHide(id); }}
              >
                ✕
              </button>
            </div>
          );
        })}
      </div>
      <div className="tabs-plus-wrap" ref={plusRef}>
        <button className="tabs-plus" aria-label="Open a project tab" onClick={() => setMenu((m) => !m)}>
          ＋{hiddenRed && <span className="tabs-dot red tabs-plus-dot" />}
        </button>
        {menu && (
          <div className="tabs-menu" role="menu">
            {hidden.length === 0 ? (
              <div className="tabs-menu-empty">All projects are open</div>
            ) : (
              hidden.map((p) => (
                <button
                  key={p.id}
                  className="tabs-menu-item"
                  role="menuitem"
                  onClick={() => { setMenu(false); onOpen(p.id); }}
                >
                  <span className={`tabs-dot ${dotOf(p.id).tone}`} title={dotOf(p.id).title} />
                  <span className="tabs-name">{p.name}</span>
                </button>
              ))
            )}
          </div>
        )}
      </div>
    </div>
  );
}
