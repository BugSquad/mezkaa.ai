import { useEffect, useLayoutEffect, useRef, useState } from "react";

// Pointer movement (px) before a press on a card becomes a drag; less is a click.
const DRAG_THRESHOLD = 5;
// How long a released card takes to settle into its place.
const LAND_MS = 200;

/** The Board's pointer drag, shared (spec §7). Cards carry `data-card-key`, columns `data-col-key`. */
export interface CardDragOptions<C> {
  /** The column a `data-col-key` names, or undefined when it is no drop target. */
  columnOf(key: string): C | undefined;
  /** Carries out a drop of card `cardKey` on `col`. Resolves true when a reload follows (the
   *  ghost then lands at the next `settle()`), false when nothing moved (it lands at once). */
  drop(cardKey: string, col: C): Promise<boolean>;
}
export interface CardDrag {
  /** The card being dragged, and the column key under the pointer (for `dragging` and `drop-target`). */
  dragKey: string | null;
  overKey: string | null;
  /** A card's onPointerDown; `can` false (or a press on a button, or a ghost still landing) starts nothing. */
  onPress(e: React.PointerEvent<HTMLElement>, cardKey: string, can: boolean): void;
  /** True right after a drag ended: the card's click must be ignored. */
  clickSuppressed(): boolean;
  /** Call once the data a drop changed is on screen: lands a waiting ghost (else does nothing). */
  settle(): void;
}

interface Press { key: string; el: HTMLElement; x: number; y: number; dragging: boolean; left: number; top: number }

export function useCardDrag<C>(opts: CardDragOptions<C>): CardDrag {
  // Dragging uses pointer events, not HTML5 drag-and-drop: tauri.conf.json does
  // not set dragDropEnabled, so the window's native file-drop handling is on and
  // swallows HTML drag events in the webview.
  //
  // What the user sees: a copy of the card (the "ghost") follows the pointer,
  // the card's own place stays as a faint outline, and on release the ghost
  // flies to wherever the card really is once the data is reloaded: its new
  // column after a move, its old place after a refused move or a drop on nothing.
  const [dragKey, setDragKey] = useState<string | null>(null);
  const [overKey, setOverKey] = useState<string | null>(null);
  const press = useRef<Press | null>(null);
  const ghost = useRef<{ el: HTMLElement; key: string } | null>(null);
  const suppressClick = useRef(false);
  // A drop was sent: the next settle() lets the ghost land.
  const landAfterLoad = useRef(false);
  // A drop is awaiting its answer, and whether a settle() came meanwhile: a caller whose
  // drop updates its data before resolving settles before the answer arrives.
  const dropInFlight = useRef(false);
  const settledInFlight = useRef(false);
  const [landTick, setLandTick] = useState(0);

  function settle() {
    if (!landAfterLoad.current) {
      if (dropInFlight.current) settledInFlight.current = true;
      return;
    }
    landAfterLoad.current = false;
    setLandTick((t) => t + 1);
  }

  // Ends a drag for the eye: the ghost flies onto the card and goes away.
  function land() {
    const g = ghost.current;
    if (!g) { setDragKey(null); return; }
    const finish = () => {
      g.el.remove();
      if (ghost.current === g) { ghost.current = null; setDragKey(null); }
    };
    const card = Array.from(document.querySelectorAll<HTMLElement>("[data-card-key]"))
      .find((c) => c.dataset.cardKey === g.key);
    if (!card || window.matchMedia("(prefers-reduced-motion: reduce)").matches) { finish(); return; }
    card.scrollIntoView({ block: "nearest", inline: "nearest" });
    const r = card.getBoundingClientRect();
    let over = false;
    const once = () => { if (!over) { over = true; finish(); } };
    g.el.addEventListener("transitionend", once, { once: true });
    window.setTimeout(once, LAND_MS + 120);
    g.el.style.transition = `transform ${LAND_MS}ms cubic-bezier(0.2, 0.8, 0.2, 1), box-shadow ${LAND_MS}ms`;
    g.el.classList.add("landing");
    g.el.style.transform = `translate(${r.left}px, ${r.top}px) rotate(0deg)`;
  }

  // Runs after the reloaded data is on screen, so the card is measured where it now is.
  useLayoutEffect(() => {
    if (landTick > 0) land();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [landTick]);

  const latest = useRef({ opts, land });
  latest.current = { opts, land };

  useEffect(() => {
    function colAt(x: number, y: number): { key: string; col: C } | undefined {
      const el = document.elementFromPoint(x, y)?.closest("[data-col-key]");
      const key = el?.getAttribute("data-col-key");
      if (key == null) return undefined;
      const col = latest.current.opts.columnOf(key);
      return col !== undefined ? { key, col } : undefined;
    }
    function begin(p: Press) {
      const r = p.el.getBoundingClientRect();
      p.left = r.left;
      p.top = r.top;
      const el = p.el.cloneNode(true) as HTMLElement;
      el.removeAttribute("data-card-key");
      el.classList.remove("active", "dragging");
      el.classList.add("kanban-ghost");
      el.style.width = `${r.width}px`;
      el.style.height = `${r.height}px`;
      document.body.appendChild(el);
      ghost.current = { el, key: p.key };
    }
    function onMoveEv(e: PointerEvent) {
      const p = press.current;
      if (!p) return;
      // No button is down: the release happened where no pointerup reached
      // us (outside the window). End the drag with no move, as a cancel does.
      if (e.buttons === 0) {
        end(e, false);
        return;
      }
      if (!p.dragging) {
        if (Math.hypot(e.clientX - p.x, e.clientY - p.y) < DRAG_THRESHOLD) return;
        p.dragging = true;
        begin(p);
        setDragKey(p.key);
        document.body.classList.add("card-dragging");
      }
      const g = ghost.current;
      if (g) g.el.style.transform = `translate(${p.left + e.clientX - p.x}px, ${p.top + e.clientY - p.y}px) rotate(2deg)`;
      setOverKey(colAt(e.clientX, e.clientY)?.key ?? null);
    }
    function end(e: PointerEvent, drop: boolean) {
      const p = press.current;
      press.current = null;
      if (!p || !p.dragging) return;
      suppressClick.current = true;
      setTimeout(() => { suppressClick.current = false; }, 0);
      document.body.classList.remove("card-dragging");
      setOverKey(null);
      const hit = drop ? colAt(e.clientX, e.clientY) : undefined;
      if (!hit) { latest.current.land(); return; }
      // The reload after the move lands the copy. The timer, started now, covers
      // a move that is slow to answer and a reload that never reports back.
      const g = ghost.current;
      const giveUp = window.setTimeout(() => { if (ghost.current === g) latest.current.land(); }, 2000);
      dropInFlight.current = true;
      settledInFlight.current = false;
      void latest.current.opts.drop(p.key, hit.col).then((reloading) => {
        const settledAlready = settledInFlight.current;
        dropInFlight.current = false;
        settledInFlight.current = false;
        if (reloading && settledAlready) { window.clearTimeout(giveUp); latest.current.land(); return; }
        if (reloading) { landAfterLoad.current = true; return; }
        // Nothing was moved: back to its place at once.
        window.clearTimeout(giveUp);
        latest.current.land();
      });
    }
    const up = (e: PointerEvent) => end(e, true);
    const cancel = (e: PointerEvent) => end(e, false);
    window.addEventListener("pointermove", onMoveEv);
    window.addEventListener("pointerup", up);
    window.addEventListener("pointercancel", cancel);
    return () => {
      window.removeEventListener("pointermove", onMoveEv);
      window.removeEventListener("pointerup", up);
      window.removeEventListener("pointercancel", cancel);
      document.body.classList.remove("card-dragging");
      ghost.current?.el.remove();
      ghost.current = null;
    };
  }, []);

  function onPress(e: React.PointerEvent<HTMLElement>, cardKey: string, can: boolean) {
    // One drag at a time: the last card is still landing.
    if (e.button !== 0 || !can || ghost.current) return;
    if ((e.target as HTMLElement).closest("button")) return;
    press.current = { key: cardKey, el: e.currentTarget, x: e.clientX, y: e.clientY, dragging: false, left: 0, top: 0 };
  }

  return { dragKey, overKey, onPress, clickSuppressed: () => suppressClick.current, settle };
}
