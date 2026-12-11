import type { ViewColumn } from "../types";

/** Pure rules of the Board's column drag. */

/** The order after dragging `dragged` into gap `slot` (gap i is before ids[i]; ids.length is the end),
 *  or null when the order would not change or `dragged` is unknown. */
export function moveColumn(ids: string[], dragged: string, slot: number): string[] | null {
  const from = ids.indexOf(dragged);
  if (from < 0) return null;
  if (slot === from || slot === from + 1) return null;
  const rest = ids.filter((id) => id !== dragged);
  const at = slot > from ? slot - 1 : slot;
  return [...rest.slice(0, at), dragged, ...rest.slice(at)];
}

/** The number of column centers (screen order) left of `x`. */
export function slotAt(centers: number[], x: number): number {
  return centers.filter((c) => c < x).length;
}

const EDGE = 40;
const STEP = 12;

/** Pixels to scroll the board this frame: toward an edge the pointer rests near. */
export function edgeScroll(x: number, left: number, right: number): number {
  if (x < left + EDGE) return -STEP;
  if (x > right - EDGE) return STEP;
  return 0;
}

/** `current + step` kept within [0, max]. */
export function clampScroll(current: number, step: number, max: number): number {
  return Math.min(Math.max(current + step, 0), Math.max(max, 0));
}

/** `columns` with the board columns put in `ids` order, each non-board column keeping its place.
 *  Ids not among the board columns are ignored; board columns missing from `ids` keep their relative order after. */
export function applyOrder(columns: ViewColumn[], ids: string[]): ViewColumn[] {
  const board = columns.filter((c) => c.kind === "board");
  const rank = (c: ViewColumn) => { const i = ids.indexOf(c.key); return i < 0 ? ids.length : i; };
  const sorted = board.map((c, i) => ({ c, i })).sort((a, b) => rank(a.c) - rank(b.c) || a.i - b.i).map((x) => x.c);
  let n = 0;
  return columns.map((c) => (c.kind === "board" ? sorted[n++] : c));
}
