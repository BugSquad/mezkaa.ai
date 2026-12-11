import { useEffect, useRef, useState } from "react";
import { clampScroll, edgeScroll, slotAt } from "./columnOrder";

// Pointer movement (px) before a press on a handle becomes a drag.
const DRAG_THRESHOLD = 5;

export interface ColumnDragOptions {
  /** The dragged column was released over the board at gap `slot` of the board columns. */
  drop(dragged: string, slot: number): void;
}
export interface ColumnDrag {
  dragKey: string | null;
  /** The gap (0..=board columns) the column would land in, while dragging. */
  slot: number | null;
  onHandlePress(e: React.PointerEvent<HTMLElement>, key: string): void;
}

interface Press { key: string; x: number; y: number; scroll0: number; maxScroll: number; dragging: boolean }

const boardCols = () => Array.from(document.querySelectorAll<HTMLElement>(".kanban-col[data-board-col]"));
const draggedEl = (key: string) => boardCols().find((c) => c.dataset.colKey === key) ?? null;

/** The Board's column drag by pointer events, as `useCardDrag` does (no HTML5 drag: see there). */
export function useColumnDrag(opts: ColumnDragOptions): ColumnDrag {
  const [dragKey, setDragKey] = useState<string | null>(null);
  const [slot, setSlot] = useState<number | null>(null);
  const press = useRef<Press | null>(null);
  const lastX = useRef(0);
  const slotRef = useRef<number | null>(null);
  const raf = useRef(0);
  const latest = useRef(opts);
  latest.current = opts;

  useEffect(() => {
    function scroller(): HTMLElement | null {
      return document.querySelector<HTMLElement>(".kanban");
    }
    function frame() {
      const p = press.current;
      if (!p || !p.dragging) return;
      const sc = scroller();
      const el = draggedEl(p.key);
      if (sc) {
        const r = sc.getBoundingClientRect();
        sc.scrollLeft = clampScroll(sc.scrollLeft, edgeScroll(lastX.current, r.left, r.right), p.maxScroll);
      }
      if (el) {
        const dx = lastX.current - p.x + (sc ? sc.scrollLeft - p.scroll0 : 0);
        el.style.transform = `translateX(${dx}px)`;
        const cols = boardCols();
        const d = cols.indexOf(el);
        const centers = cols.filter((c) => c !== el).map((c) => {
          const r = c.getBoundingClientRect();
          return r.left + r.width / 2;
        });
        const s = slotAt(centers, lastX.current);
        const gap = s <= d ? s : s + 1;
        if (slotRef.current !== gap) { slotRef.current = gap; setSlot(gap); }
      }
      raf.current = requestAnimationFrame(frame);
    }
    function clear(key: string) {
      cancelAnimationFrame(raf.current);
      const el = draggedEl(key);
      if (el) el.style.transform = "";
      document.body.classList.remove("card-dragging");
      slotRef.current = null;
      setSlot(null);
      setDragKey(null);
    }
    function overBoard(x: number, y: number): boolean {
      const sc = scroller();
      if (!sc) return false;
      const r = sc.getBoundingClientRect();
      return x >= r.left && x <= r.right && y >= r.top && y <= r.bottom;
    }
    function end(e: PointerEvent | null, drop: boolean) {
      const p = press.current;
      press.current = null;
      if (!p || !p.dragging) return;
      const s = slotRef.current;
      clear(p.key);
      if (drop && e && s != null && overBoard(e.clientX, e.clientY)) latest.current.drop(p.key, s);
    }
    function onMove(e: PointerEvent) {
      const p = press.current;
      if (!p) return;
      if (e.buttons === 0) { end(null, false); return; }
      lastX.current = e.clientX;
      if (!p.dragging) {
        if (Math.hypot(e.clientX - p.x, e.clientY - p.y) < DRAG_THRESHOLD) return;
        p.dragging = true;
        const sc = scroller();
        p.scroll0 = sc?.scrollLeft ?? 0;
        // Before any transform: the dragged column's transform would grow the scrollable width.
        p.maxScroll = sc ? sc.scrollWidth - sc.clientWidth : 0;
        document.body.classList.add("card-dragging");
        setDragKey(p.key);
        raf.current = requestAnimationFrame(frame);
      }
    }
    const up = (e: PointerEvent) => end(e, true);
    const cancel = () => end(null, false);
    const key = (e: KeyboardEvent) => { if (e.key === "Escape") end(null, false); };
    window.addEventListener("pointermove", onMove);
    window.addEventListener("pointerup", up);
    window.addEventListener("pointercancel", cancel);
    window.addEventListener("keydown", key);
    return () => {
      window.removeEventListener("pointermove", onMove);
      window.removeEventListener("pointerup", up);
      window.removeEventListener("pointercancel", cancel);
      window.removeEventListener("keydown", key);
      cancelAnimationFrame(raf.current);
      document.body.classList.remove("card-dragging");
    };
  }, []);

  function onHandlePress(e: React.PointerEvent<HTMLElement>, key: string) {
    if (e.button !== 0) return;
    e.preventDefault();
    lastX.current = e.clientX;
    press.current = { key, x: e.clientX, y: e.clientY, scroll0: 0, maxScroll: 0, dragging: false };
  }

  return { dragKey, slot, onHandlePress };
}
